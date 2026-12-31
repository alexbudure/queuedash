//! BullMQ queue procedures. Job state changes go through the official driver.
use crate::{Dashboard, Entry, Error, Result, UI_VERSION};
use bullmq::{JobOptions, Metrics, Queue};
use futures::future::{join_all, try_join_all};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    time::{SystemTime, UNIX_EPOCH},
};

mod health;

const CLEANABLE: [&str; 7] = [
    "waiting",
    "active",
    "completed",
    "failed",
    "delayed",
    "paused",
    "prioritized",
];
const MANUAL_OPTIONS: [&str; 10] = [
    "attempts",
    "backoff",
    "delay",
    "keepLogs",
    "lifo",
    "priority",
    "removeOnComplete",
    "removeOnFail",
    "sizeLimit",
    "stackTraceLimit",
];
const MAX_LIMIT: u64 = 1_000_000;
const MAX_DURATION: u64 = 86_400_000;
const WINDOW: u64 = 80_640;

pub(crate) fn settings(d: &Dashboard) -> Value {
    let default = d.access["default"].as_str().unwrap_or("full");
    let rules: Vec<_> = d
        .entries()
        .filter_map(|e| {
            let p = d.access_for(e);
            let mode = &p["mode"];
            let deny = if mode == "full" {
                p["deniedActions"].clone()
            } else {
                json!([])
            };
            if mode == default && deny.as_array().is_none_or(Vec::is_empty) {
                return None;
            }
            Some(json!({"queues":[e.queue.name()],"mode":mode,"deny":deny}))
        })
        .collect();
    let mut expose = json!({});
    for key in [
        "jobData",
        "jobOptions",
        "logs",
        "returnValues",
        "schedulerData",
        "stacktraces",
    ] {
        expose[key] = d.expose(key).into();
    }
    json!({"version":UI_VERSION,"access":{"default":default,"rules":rules},
        "privacy":{"redactionEnabled":d.redacts(),"expose":expose},
        "search":{"maxScanned":d.max_scanned.clamp(25,5000)},
        "discovery":d.discovery_status})
}

fn supports(d: &Dashboard) -> Value {
    json!({"addJobOptions":true, "jobNames":true, "addJobOptionKeys":MANUAL_OPTIONS,
        "pause":true,"resume":true,"clean":{"supportedStatuses":CLEANABLE},
        "discard":false,"retry":true,"promote":true,"logs":!d.hide_job_ids(),
        "schedulers":true,"schedulerUpdate":d.expose("schedulerData")&&!d.redacts(),
        "flows":!d.hide_job_ids(),"priorities":true,"empty":true,"metrics":true,
        "statuses":["waiting","waiting-children","active","completed","failed","delayed","paused","prioritized"],
        "groups":false,"workers":true,"updateData":d.expose("jobData")&&!d.redacts(),
        "changeDelay":true,"changePriority":true,"deduplication":true,
        "concurrencyLimit":true,"rateLimit":true})
}

fn info(response: &str) -> Value {
    let fields: HashMap<_, _> = response
        .lines()
        .map(str::trim)
        .filter(|s| !s.starts_with(['#', ':']))
        .filter_map(|s| s.split_once(':'))
        .collect();
    let num = |key: &str| fields.get(key).and_then(|n| n.parse::<u64>().ok());
    let memory = num("used_memory")
        .zip(num("total_system_memory"))
        .map(|(used, total)| used as f64 / total as f64);
    let mut client = json!({"usedMemoryPercentage":memory,"uptimeInSeconds":num("uptime_in_seconds"),
        "connectedClients":num("connected_clients"),"blockedClients":num("blocked_clients"),
        "maxClients":num("maxclients").unwrap_or(0)});
    for (key, field) in [
        ("usedMemoryHuman", "used_memory_human"),
        ("totalMemoryHuman", "total_system_memory_human"),
        ("version", "redis_version"),
    ] {
        if let Some(v) = fields.get(field) {
            client[key] = (*v).into();
        }
    }
    client
}

async fn by_name(d: &Dashboard, e: &Entry) -> Result<Value> {
    let q = &e.queue;
    // A Redis ACL may deny INFO. Only the server panel depends on it.
    let mut command = redis::cmd("INFO");
    let (counts, paused, server) = tokio::join!(
        q.get_job_counts(),
        q.is_paused(),
        q.connection().cmd::<String>(&mut command)
    );
    let counts = counts?;
    Ok(
        json!({"name":q.name(),"displayName":e.display_name,"type":"bullmq","paused":paused?,
        "supports":supports(d),"access":d.access_for(e),
        "counts":{"active":counts.active,"waiting":counts.waiting,"completed":counts.completed,
            "delayed":counts.delayed,"failed":counts.failed,"paused":counts.paused,
            "prioritized":counts.prioritized,"waiting-children":counts.waiting_children},
        "client":server.ok().map(|s|info(&s))}),
    )
}

async fn list(d: &Dashboard) -> Value {
    let rows = join_all(d.entries().map(|e| async move {
        let health = health::read(&e.queue).await;
        json!({"name":e.queue.name(),"displayName":e.display_name,
            "paused":health.map(|(paused,_)|paused),"failedCount":health.map(|(_,n)|n),
            "supports":{"pause":true,"resume":true},"access":d.access_for(e)})
    }))
    .await;
    Value::Array(rows)
}

// BullMQ's get_workers returns [] both on ACL refusal and for zero workers.
// Preserve the adapter's distinction between "unknown" (null) and "none".
async fn workers(d: &Dashboard, q: &Queue) -> Result<Value> {
    let Ok(list) = q
        .connection()
        .cmd::<String>(redis::cmd("CLIENT").arg("LIST"))
        .await
    else {
        return Ok(Value::Null);
    };
    let unnamed = q.keys().client_name("");
    let prefix = q.keys().client_name(":w:");
    let mut workers = Vec::new();
    for row in list.lines() {
        let fields: HashMap<_, _> = row
            .split_ascii_whitespace()
            .filter_map(|f| f.split_once('='))
            .collect();
        let Some(raw) = fields.get("name") else {
            continue;
        };
        if *raw != unnamed && !raw.starts_with(&prefix) {
            continue;
        }
        let Some(id) = fields.get("id").filter(|s| !s.is_empty()) else {
            return Ok(Value::Null);
        };
        let mut worker = json!({"id":id});
        if let Some(name) = raw.strip_prefix(&prefix).filter(|n| !n.is_empty()) {
            worker["name"] = name.into();
        }
        for (key, field) in [("ageSeconds", "age"), ("idleSeconds", "idle")] {
            if let Some(n) = fields.get(field).and_then(|s| s.parse::<u64>().ok()) {
                worker[key] = n.into();
            }
        }
        workers.push(worker);
    }
    let mut output = d.redact(Value::Array(workers.clone()));
    for (index, raw) in workers.iter().enumerate() {
        if !d.redacts_path(&[&index.to_string(), "id"]) && output[index].is_object() {
            output[index]["id"] = raw["id"].clone();
        }
    }
    Ok(output)
}

fn metrics_window(input: &Value) -> Result<(&str, u64, u64)> {
    let kind = match input["type"].as_str() {
        Some(kind @ ("completed" | "failed")) => kind,
        _ => return Err(Error::bad("Invalid metric type")),
    };
    match (input["start"].as_u64(), input["end"].as_u64()) {
        (Some(start), Some(end))
            if end <= 9_007_199_254_740_991 && start < end && end - start <= WINDOW =>
        {
            Ok((kind, start, end))
        }
        _ => Err(Error::bad(format!(
            "A metrics window needs start < end and at most {WINDOW} minutes"
        ))),
    }
}

fn summarize(m: &Metrics, start: u64, end: u64, now_minutes: u64, first: u64) -> Value {
    let length = end - start;
    let meta = &m.meta;
    let idle = now_minutes.saturating_sub(meta.prev_ts / 60_000);
    let history = if meta.prev_ts == 0 {
        0
    } else {
        idle.saturating_add(1).saturating_add(m.count)
    };
    // The most recent minute has not rolled into the list yet. No activity
    // since prevTS is real zero, whereas a missing older window is unknown.
    let count_at = |ago: u64| match ago.cmp(&idle) {
        std::cmp::Ordering::Less => 0,
        std::cmp::Ordering::Equal => meta.count.saturating_sub(meta.prev_count),
        std::cmp::Ordering::Greater => (ago - idle - 1)
            .checked_sub(first)
            .and_then(|n| m.data.get(n as usize))
            .copied()
            .unwrap_or(0),
    };
    let data: Vec<_> = (start..end).map(count_at).collect();
    let previous =
        (history >= end + length).then(|| (end..end + length).map(count_at).sum::<u64>());
    json!({"data":data,"count":data.iter().sum::<u64>(),"previousCount":previous,
        "coveredMinutes":history.min(end).saturating_sub(start),
        "meta":{"count":meta.count,"prevTS":meta.prev_ts,"prevCount":meta.prev_count}})
}

async fn metrics(q: &Queue, input: &Value) -> Result<Value> {
    let (kind, start, end) = metrics_window(input)?;
    let minutes = || {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs()
            / 60
    };
    // Limit reads even when the caller requested a small window far in the past.
    let mut first = 0;
    if start > WINDOW {
        let last = q.get_metrics(kind, 0, 0).await?.meta.prev_ts / 60_000;
        first = start.saturating_sub(minutes().saturating_sub(last) + 1);
    }
    let last = (end + end - start - 2).min(first + 3 * WINDOW);
    let series = q.get_metrics(kind, first as i64, last as i64).await?;
    Ok(summarize(&series, start, end, minutes(), first))
}

async fn limits(q: &Queue) -> Result<Value> {
    let (concurrency, rate) =
        tokio::try_join!(q.get_global_concurrency(), q.get_global_rate_limit())?;
    let ttl = if let Some((max, _)) = rate {
        q.get_rate_limit_ttl(Some(max)).await?.max(0)
    } else {
        0
    };
    Ok(
        json!({"concurrency":concurrency,"rateLimit":rate.map(|(max,duration)|json!({"max":max,"duration":duration})),"rateLimitedForMs":ttl}),
    )
}

fn prototype(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.contains_key("__proto__") || map.values().any(prototype),
        Value::Array(list) => list.iter().any(prototype),
        _ => false,
    }
}

pub(crate) fn options(value: &Value) -> Result<JobOptions> {
    let Some(object) = value.as_object() else {
        return Err(Error::bad("Job options must be an object"));
    };
    if prototype(value) {
        return Err(Error::bad("Job options cannot contain a \"__proto__\" key"));
    }
    let mut unsupported: Vec<_> = object
        .keys()
        .filter(|k| !MANUAL_OPTIONS.contains(&k.as_str()))
        .cloned()
        .collect();
    if !unsupported.is_empty() {
        unsupported.sort();
        return Err(Error::bad(format!(
            "bullmq does not support these manual job options: {}",
            unsupported.join(", ")
        )));
    }
    let mut value = value.clone();
    if let Some(n) = value["backoff"].as_u64() {
        value["backoff"] = json!({"type":"fixed","delay":n});
    }
    serde_json::from_value(value).map_err(|_| Error::bad("Invalid job options"))
}

async fn add(e: &Entry, input: &Value) -> Result<()> {
    let name = match input.get("name") {
        None => "Manual add",
        Some(v) => match v.as_str().map(str::trim) {
            Some("") => "Manual add",
            Some(s) if s.encode_utf16().count() <= 256 => s,
            _ => return Err(Error::bad("Invalid job name")),
        },
    };
    let mut data = input["data"]
        .as_object()
        .cloned()
        .ok_or_else(|| Error::bad("Job data must be an object"))?;
    data.remove("__proto__");
    crate::job::enqueue(
        e,
        name,
        &Value::Object(data),
        input.get("opts").unwrap_or(&json!({})),
    )
    .await?;
    Ok(())
}

fn bounded(value: &Value, max: u64) -> Result<u64> {
    value
        .as_u64()
        .filter(|n| (1..=max).contains(n))
        .ok_or_else(|| Error::bad(format!("Expected an integer between 1 and {max}")))
}

async fn set_paused(e: &Entry, paused: bool) -> Result<()> {
    if e.bullmq_v5 {
        return crate::job::v5::set_paused(e, paused).await;
    }
    if paused {
        e.queue.pause().await?;
    } else {
        e.queue.resume().await?;
    }
    Ok(())
}

async fn bulk(d: &Dashboard, pause: bool) -> Result<Value> {
    let action = if pause { "queue.pause" } else { "queue.resume" };
    let authorized: Vec<_> = d
        .entries()
        .filter(|e| d.require(e, action).is_ok())
        .collect();
    if authorized.is_empty() {
        return Err(Error::forbidden(if pause {
            "No queues allow pausing"
        } else {
            "No queues allow resuming"
        }));
    }
    try_join_all(authorized.into_iter().map(|e| set_paused(e, pause))).await?;
    Ok(json!("ok"))
}

pub(crate) async fn call(d: &Dashboard, op: &str, input: &Value) -> Result<Value> {
    match op {
        "list" => return Ok(list(d).await),
        "pauseAll" | "resumeAll" => return bulk(d, op == "pauseAll").await,
        "addJobScheduler" => return crate::scheduler::call(d, op, input).await,
        _ => {}
    }
    let e = d.entry(input)?;
    let q = &e.queue;
    match op {
        "byName" => return by_name(d, e).await,
        "groups" => return Ok(json!([])),
        "workers" => return workers(d, q).await,
        "metrics" => return metrics(q, input).await,
        "limits" => return limits(q).await,
        _ => {}
    }
    if op == "addJob" {
        d.require(e, "job.add")?;
    } else {
        d.require(e, &format!("queue.{op}"))?;
    }
    match op {
        "pause" | "resume" => set_paused(e, op == "pause").await?,
        "empty" => q.drain(true).await?,
        "clean" => {
            let status = input["status"].as_str().unwrap_or_default();
            if !CLEANABLE.contains(&status) {
                return Err(Error::bad(format!(
                    "bullmq does not support cleaning jobs with status \"{status}\""
                )));
            }
            q.clean(0, 0, status).await?;
        }
        "addJob" => add(e, input).await?,
        "setConcurrency" => {
            match input.get("concurrency") {
                Some(Value::Null) => q.remove_global_concurrency().await?,
                Some(n) => q.set_global_concurrency(bounded(n, MAX_LIMIT)?).await?,
                None => return Err(Error::bad("Missing concurrency")),
            }
            return Ok(json!({"success":true}));
        }
        "setRateLimit" => {
            match input.get("limit") {
                Some(Value::Null) => q.remove_global_rate_limit().await?,
                Some(limit) => {
                    q.set_global_rate_limit(
                        bounded(&limit["max"], MAX_LIMIT)?,
                        bounded(&limit["duration"], MAX_DURATION)?,
                    )
                    .await?
                }
                None => return Err(Error::bad("Missing limit")),
            }
            return Ok(json!({"success":true}));
        }
        "clearRateLimit" => {
            q.remove_rate_limit_key().await?;
            return Ok(json!({"success":true}));
        }
        _ => return Err(Error::missing("Unknown queue procedure")),
    }
    Ok(json!({"name":q.name()}))
}

#[cfg(test)]
mod tests;
