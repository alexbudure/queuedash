//! BullMQ jobs. Keep the producer's raw name and options for mutations. Match
//! free text and errors only on the representation the viewer can see.
use crate::{Dashboard, Entry, Error, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

mod analysis;
mod enqueue;
mod failure;
mod list;
mod mutate;
mod search;
pub(crate) mod v5;

pub(crate) use enqueue::enqueue;
pub(crate) use list::Cache;
const STATUSES: [&str; 8] = [
    "completed",
    "failed",
    "delayed",
    "active",
    "prioritized",
    "waiting",
    "waiting-children",
    "paused",
];
const SAFE_INTEGER: i64 = 9_007_199_254_740_991;

fn invalid(field: &str) -> Error {
    Error::bad(format!("Invalid {field}"))
}

fn string<'a>(v: &'a Value, field: &str) -> Result<&'a str> {
    v[field].as_str().ok_or_else(|| invalid(field))
}

fn query(input: &Value) -> Result<&str> {
    let text = string(input, "query")?.trim();
    if text.is_empty() || text.encode_utf16().count() > 200 {
        return Err(invalid("query"));
    }
    Ok(text)
}

fn integer(v: &Value, field: &str, min: i64, max: i64, default: Option<i64>) -> Result<i64> {
    let number = match v.get(field) {
        None => default,
        Some(x) => x.as_f64().filter(|n| n.fract() == 0.).map(|n| n as i64),
    };
    number
        .filter(|n| (min..=max).contains(n))
        .ok_or_else(|| invalid(field))
}

fn boolean(v: &Value, field: &str, default: bool) -> Result<bool> {
    v.get(field)
        .map_or(Ok(default), |x| x.as_bool().ok_or_else(|| invalid(field)))
}

fn budget(d: &Dashboard, input: &Value, field: &str, default: i64) -> Result<usize> {
    Ok((integer(input, field, 25, 5000, Some(default))? as usize)
        .min(d.max_scanned.clamp(25, 5000)))
}

fn date(ms: i64) -> Value {
    json!(
        DateTime::<Utc>::from_timestamp_millis(ms)
            .map(|d| d.to_rfc3339_opts(SecondsFormat::Millis, true))
    )
}
fn millis(job: &Value, key: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(job[key].as_str()?)
        .ok()
        .map(|d| d.timestamp_millis())
}

type Raw = HashMap<String, String>;

// Mirror BullMQ's public option names, including compressed properties that
// the native JobOptions type doesn't retain (e.g. telemetry and Pro groups).
fn options(mut opts: Value) -> Value {
    if !opts.is_object() {
        opts = json!({});
    }
    if let Some(map) = opts.as_object_mut() {
        map.entry("attempts").or_insert(json!(0));
        for (short, long) in [
            ("de", "deduplication"),
            ("fpof", "failParentOnFailure"),
            ("cpof", "continueParentOnFailure"),
            ("idof", "ignoreDependencyOnFailure"),
            ("kl", "keepLogs"),
            ("rdof", "removeDependencyOnFailure"),
        ] {
            if let Some(value) = map.remove(short) {
                map.insert(long.into(), value);
            }
        }
        for (short, long) in [("tm", "metadata"), ("omc", "omitContext")] {
            if let Some(value) = map.remove(short) {
                let telemetry = map.entry("telemetry").or_insert(json!({}));
                if telemetry.is_object() {
                    telemetry[long] = value;
                }
            }
        }
        if let Some(n) = map.get("backoff").and_then(Value::as_u64) {
            map.insert("backoff".into(), json!({"type":"fixed","delay":n}));
        }
    }
    opts
}

fn project(
    id: &str,
    raw: &Raw,
    job_name: Option<&(dyn Fn(&Value) -> String + Send + Sync)>,
) -> Option<Value> {
    let text = |k: &str| raw.get(k).filter(|v| !v.is_empty());
    let number = |k: &str| text(k).and_then(|v| v.parse::<i64>().ok());
    let decode = |k: &str| text(k).and_then(|v| serde_json::from_str::<Value>(v).ok());
    let when = |k: &str| number(k).filter(|n| *n != 0).map(date);
    let name = raw.get("name")?;
    let created = number("timestamp")?;
    let data = decode("data").unwrap_or_else(|| json!({}));
    let opts = options(decode("opts").unwrap_or_default());
    let display = if name == "__default__" {
        "Default".to_owned()
    } else {
        job_name.map_or_else(|| name.clone(), |f| f(&data))
    };
    let mut job = json!({
        "id":id,"name":display,"rawName":name,"data":data,"opts":opts,
        "createdAt":date(created),"processedAt":when("processedOn"),"finishedAt":when("finishedOn"),
        "retriedAt":null,"returnValue":decode("returnvalue"),"stacktrace":decode("stacktrace").unwrap_or_else(||json!([])),
        "progress":decode("progress").unwrap_or_else(||json!(0)),
        "attemptsMade":number("attemptsMade").or_else(||number("atm")).unwrap_or(0),
        "attemptsStarted":number("ats").unwrap_or(0),"stalledCounter":number("stc").unwrap_or(0),
        "priority":number("priority").unwrap_or(0)
    });
    for (key, field) in [
        ("failedReason", "failedReason"),
        ("pb", "processedBy"),
        ("deid", "deduplicationId"),
    ] {
        if let Some(value) = text(key) {
            job[field] = json!(value);
        }
    }
    if let Some(group) = opts.pointer("/group/id") {
        job["groupId"] = group.clone();
    }
    Some(job)
}

pub(crate) async fn read(e: &Entry, id: &str) -> Result<Option<Value>> {
    if id.is_empty() {
        return Ok(None);
    }
    let result: std::result::Result<Raw, _> = redis::cmd("HGETALL")
        .arg(e.queue.keys().job_key(id))
        .query_async(&mut e.queue.connection().connection())
        .await;
    match result {
        Ok(raw) => Ok(project(id, &raw, e.job_name.as_deref())),
        // An exact search for e.g. "wait" can name a list, not a job.
        Err(err) if err.code() == Some("WRONGTYPE") => Ok(None),
        Err(err) => Err(err.into()),
    }
}

async fn many(e: &Entry, ids: &[String]) -> Result<Vec<Value>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut pipe = redis::pipe();
    for id in ids {
        pipe.cmd("HGETALL").arg(e.queue.keys().job_key(id));
    }
    let rows: Vec<Raw> = e.queue.connection().pipe(&pipe).await?;
    Ok(ids
        .iter()
        .zip(rows)
        .filter_map(|(id, row)| project(id, &row, e.job_name.as_deref()))
        .collect())
}

async fn page(e: &Entry, status: &str, start: usize, size: usize) -> Result<Vec<Value>> {
    if size == 0 {
        return Ok(Vec::new());
    }
    // BullMQ 5 also includes the paused list in a "waiting" query.
    // Use the literal Redis key for the narrower BullMQ 6 result.
    let kind = if status == "waiting" && !e.bullmq_v5 {
        "wait"
    } else {
        status
    };
    let ids = e
        .queue
        .get_ranges(&[kind], start as i64, (start + size - 1) as i64, false)
        .await?;
    many(e, &ids).await
}

pub(crate) async fn status(e: &Entry, id: &str) -> Result<Option<&'static str>> {
    Ok(match e.queue.get_job_state(id).await?.as_str() {
        "wait" => Some("waiting"),
        "unknown" => None,
        kind => Some(kind),
    })
}

async fn due(e: &Entry, jobs: &mut [Value]) -> Result<()> {
    if jobs.is_empty() {
        return Ok(());
    }
    let mut pipe = redis::pipe();
    let delayed = e.queue.keys().delayed();
    for job in jobs.iter() {
        pipe.cmd("ZSCORE").arg(&delayed).arg(string(job, "id")?);
    }
    let scores: Vec<Option<f64>> = e.queue.connection().pipe(&pipe).await?;
    for (job, score) in jobs.iter_mut().zip(scores) {
        job["runAt"] = score
            .map(|score| date((score / 4096.).floor() as i64))
            .unwrap_or_default();
    }
    Ok(())
}

async fn one(d: &Dashboard, e: &Entry, op: &str, input: &Value) -> Result<Value> {
    let id = string(input, "jobId")?;
    if d.hide_job_ids() {
        let what = if op == "logs" { "logs" } else { "lookup" };
        return Err(Error::forbidden(format!(
            "Job {what} {} disabled when job identifiers are redacted",
            if what == "logs" { "are" } else { "is" }
        )));
    }
    let Some(mut raw) = read(e, id).await? else {
        return if op == "logs" {
            Err(Error::missing("Job not found"))
        } else {
            Ok(Value::Null)
        };
    };
    if op == "logs" {
        if !d.expose("logs") {
            return Ok(Value::Null);
        }
        let (logs, _) = e.queue.get_job_logs(id, 0, -1, true).await?;
        return Ok(Value::Array(
            logs.iter().map(|line| json!(d.redact_text(line))).collect(),
        ));
    }
    let state = status(e, id).await?;
    if state == Some("delayed") {
        due(e, std::slice::from_mut(&mut raw)).await?;
    }
    let mut value = d.present_job(raw);
    value["status"] = json!(state);
    value["errorFingerprint"] = failure::signature(&value)
        .map(|x| x["fingerprint"].clone())
        .unwrap_or_default();
    Ok(value)
}

pub(crate) async fn call(d: &Dashboard, op: &str, input: &Value) -> Result<Value> {
    if op == "find" {
        return search::find(d, input).await;
    }
    let e = d.entry(input)?;
    match op {
        "byId" | "logs" => one(d, e, op, input).await,
        "list" => list::list(d, e, input).await,
        "search" => search::search(d, e, input).await,
        "types" | "runTimes" | "errorGroups" => analysis::report(d, e, op, input).await,
        _ => mutate::mutation(d, e, op, input).await,
    }
}

#[cfg(test)]
mod tests;
