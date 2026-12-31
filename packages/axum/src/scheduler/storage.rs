//! Scheduler storage for both npm BullMQ generations.
//! The Rust driver currently drops keepLogs, telemetry, lifo and other
//! options when packing templates. Invoke the same atomic BullMQ script as
//! the JS adapter so an edit cannot silently clear options. See vendor.mjs.
use crate::{Entry, Error, Result};
use chrono::Utc;
use md5::{Digest, Md5};
use serde_json::{Value, json};
use std::collections::HashMap;

type Fields = HashMap<String, String>;

const OPTIONS: [(&str, &str); 6] = [
    ("de", "deduplication"),
    ("fpof", "failParentOnFailure"),
    ("cpof", "continueParentOnFailure"),
    ("idof", "ignoreDependencyOnFailure"),
    ("kl", "keepLogs"),
    ("rdof", "removeDependencyOnFailure"),
];

fn encode(mut opts: Value) -> Value {
    let Some(options) = opts.as_object_mut() else {
        return json!({});
    };
    for (short, long) in OPTIONS {
        if let Some(v) = options.remove(long) {
            options.insert(short.into(), v);
        }
    }
    if let Some(telemetry) = options.remove("telemetry") {
        for (short, long) in [("tm", "metadata"), ("omc", "omitContext")] {
            if let Some(v) = telemetry.get(long) {
                options.insert(short.into(), v.clone());
            }
        }
    }
    opts
}

fn decode(mut opts: Value) -> Value {
    if let Some(options) = opts.as_object_mut() {
        for (short, long) in OPTIONS {
            if let Some(v) = options.remove(short) {
                options.insert(long.into(), v);
            }
        }
        for (short, long) in [("tm", "metadata"), ("omc", "omitContext")] {
            if let Some(v) = options.remove(short) {
                let telemetry = options.entry("telemetry").or_insert(json!({}));
                if !telemetry.is_object() {
                    *telemetry = json!({});
                }
                telemetry[long] = v;
            }
        }
    }
    opts
}

fn parsed(text: &str) -> Result<Value> {
    serde_json::from_str(text).map_err(|_| Error::internal("Invalid scheduler metadata"))
}

fn scheduler(key: &str, score: u64, fields: Fields) -> Result<Option<Value>> {
    if fields.is_empty() {
        // BullMQ 5 stores some legacy repeatables entirely in the key.
        if !key.contains(':') {
            return Ok(None);
        }
        let mut parts = key.splitn(5, ':');
        let name = parts.next().unwrap_or_default();
        let id = parts.next().filter(|v| !v.is_empty());
        let end = parts
            .next()
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|v| *v != 0);
        let tz = parts.next().filter(|v| !v.is_empty());
        let pattern = parts.next().filter(|v| !v.is_empty());
        return Ok(Some(
            json!({"key":key,"name":name,"next":score,"id":id,"endDate":end,"tz":tz,"pattern":pattern}),
        ));
    }
    let mut record = json!({"key":key,"next":score});
    for name in ["name", "pattern", "tz"] {
        if let Some(v) = fields.get(name).filter(|v| !v.is_empty()) {
            record[name] = json!(v);
        }
    }
    for name in ["ic", "limit", "startDate", "endDate", "every", "offset"] {
        if let Some(v) = fields.get(name).filter(|v| !v.is_empty()) {
            let field = if name == "ic" { "iterationCount" } else { name };
            record[field] = json!(v.split('.').next().and_then(|n| n.parse::<i64>().ok()));
        }
    }
    if let Some(data) = fields.get("data").filter(|s| !s.is_empty()) {
        record["template"]["data"] = parsed(data)?;
    }
    if let Some(opts) = fields.get("opts").filter(|s| !s.is_empty()) {
        record["template"]["opts"] = decode(parsed(opts)?);
    }
    Ok(Some(record))
}

pub(super) async fn list(e: &Entry) -> Result<Vec<Value>> {
    let conn = e.queue.connection();
    let repeat = e.queue.keys().repeat();
    let entries: Vec<(String, f64)> = conn
        .cmd(
            redis::cmd("ZREVRANGE")
                .arg(&repeat)
                .arg(0)
                .arg(-1)
                .arg("WITHSCORES"),
        )
        .await?;
    let mut result = Vec::with_capacity(entries.len());
    for batch in entries.chunks(100) {
        let mut pipe = redis::pipe();
        for (key, _) in batch {
            pipe.cmd("HGETALL").arg(format!("{repeat}:{key}"));
        }
        let rows: Vec<Fields> = conn.pipe(&pipe).await?;
        for ((key, score), fields) in batch.iter().zip(rows) {
            result.extend(scheduler(key, *score as u64, fields)?);
        }
    }
    Ok(result)
}

pub(super) async fn current(e: &Entry, key: &str) -> Result<Option<Value>> {
    let mut pipe = redis::pipe();
    let repeat = e.queue.keys().repeat();
    pipe.atomic()
        .cmd("ZSCORE")
        .arg(&repeat)
        .arg(key)
        .cmd("HGETALL")
        .arg(format!("{repeat}:{key}"));
    let (score, fields): (Option<f64>, Fields) = e.queue.connection().pipe(&pipe).await?;
    match score {
        Some(next) => scheduler(key, next as u64, fields),
        None => Ok(None),
    }
}

fn pack(v: &Value) -> Result<Vec<u8>> {
    rmp_serde::to_vec_named(v).map_err(|_| Error::bad("Invalid scheduler options"))
}

pub(super) async fn upsert(
    e: &Entry,
    key: &str,
    mut repeat: Value,
    template: &Value,
) -> Result<()> {
    let now = Utc::now().timestamp_millis() as u64;
    let immediately = repeat["immediately"] == true;
    let start = repeat["startDate"].as_u64();
    let end = repeat["endDate"].as_u64();
    if repeat["endDate"]
        .as_i64()
        .is_some_and(|end| end < now as i64)
    {
        return Err(Error::internal(
            "End date must be greater than current timestamp",
        ));
    }
    if immediately && start.is_some() {
        return Err(Error::internal(
            "Both .immediately and .startDate options are defined for this repeatable job",
        ));
    }
    let mut next = None;
    if let Some(pattern) = repeat["pattern"].as_str() {
        next = bullmq::job_scheduler::next_cron_millis(pattern, now, repeat["tz"].as_str(), start)?;
        if immediately {
            next = Some(now);
        }
        if next.is_none() || next.zip(end).is_some_and(|(time, limit)| time > limit) {
            return Ok(());
        }
    }
    let has_interval = repeat.get("every").is_some();
    if let Some(obj) = repeat.as_object_mut() {
        obj.remove("immediately");
        if !has_interval || obj.get("offset").and_then(Value::as_f64) == Some(0.) {
            obj.remove("offset");
        }
    }
    let name = template["name"].as_str().unwrap_or(key);
    let mut schedule = repeat.clone();
    schedule["name"] = json!(name);
    repeat["count"] = json!(1);
    let mut defaults = e.default_job_options.clone();
    if let Some(options) = template["opts"].as_object() {
        defaults
            .as_object_mut()
            .expect("validated defaults")
            .extend(options.clone());
    }
    let opts = encode(defaults);
    let mut delayed = opts.clone();
    delayed["repeat"] = repeat;
    delayed["timestamp"] = json!(now);
    delayed["repeatJobKey"] = json!(key);
    if let Some(time) = next {
        delayed["prevMillis"] = json!(time);
    }
    let keys = e.queue.keys();
    let result: redis::Value = e
        .queue
        .connection()
        .cmd(
            redis::cmd("EVAL")
                .arg(include_str!("addJobScheduler.lua"))
                .arg(11)
                .arg(keys.repeat())
                .arg(keys.delayed())
                .arg(keys.wait())
                .arg(keys.paused())
                .arg(keys.meta())
                .arg(keys.prioritized())
                .arg(keys.marker())
                .arg(keys.id())
                .arg(keys.events())
                .arg(keys.pc())
                .arg(keys.active())
                .arg(next.unwrap_or(0))
                .arg(pack(&schedule)?)
                .arg(key)
                .arg(template["data"].to_string())
                .arg(pack(&opts)?)
                .arg(pack(&delayed)?)
                .arg(now)
                .arg(keys.key_prefix())
                .arg(""),
        )
        .await?;
    match result {
        redis::Value::Array(_) => Ok(()),
        _ => Err(Error::internal("Could not schedule the next job")),
    }
}

pub(super) async fn remove(e: &Entry, key: &str) -> Result<()> {
    if let Some(legacy) = current(e, key)
        .await?
        .filter(|record| record.get("id").is_some())
    {
        // BullMQ 5's default repeatKeyHashAlgorithm names old delayed jobs.
        let namespace = Md5::digest(key.as_bytes());
        let name = legacy["name"].as_str().unwrap_or_default();
        let id = legacy["id"].as_str().unwrap_or_default();
        let checksum = Md5::digest(format!("{name}{id}{namespace:x}"));
        let keys = e.queue.keys();
        let _: i64 = e
            .queue
            .connection()
            .cmd(
                redis::cmd("EVAL")
                    .arg(include_str!("removeRepeatable.lua"))
                    .arg(3)
                    .arg(keys.repeat())
                    .arg(keys.delayed())
                    .arg(keys.events())
                    .arg(format!("repeat:{checksum:x}:"))
                    .arg(key)
                    .arg(key)
                    .arg(keys.key_prefix()),
            )
            .await?;
    } else {
        e.queue.remove_job_scheduler(key).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn template_options_keep_telemetry_and_false_flags() {
        assert_eq!(
            decode(json!({"telemetry":"invalid","tm":"ok"})),
            json!({"telemetry":{"metadata":"ok"}})
        );
        let original = json!({"priority":5,"lifo":true,"keepLogs":10,"failParentOnFailure":false,"telemetry":{"metadata":"abc","omitContext":false}});
        let encoded = encode(original.clone());
        assert_eq!(
            encoded,
            json!({"priority":5,"lifo":true,"kl":10,"fpof":false,"tm":"abc","omc":false})
        );
        assert_eq!(decode(encoded), original);
    }
    #[test]
    fn legacy_keys_keep_the_id_even_when_missing() {
        let legacy = scheduler("test:::UTC:*/30 * * * *", 1000, Fields::new())
            .unwrap()
            .unwrap();
        assert_eq!(
            legacy,
            json!({"key":"test:::UTC:*/30 * * * *","name":"test","next":1000,"id":null,"endDate":null,"tz":"UTC","pattern":"*/30 * * * *"})
        );
        assert!(scheduler("gone", 3, Fields::new()).unwrap().is_none());
    }
}
