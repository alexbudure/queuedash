//! BullMQ schedulers. Validate before mutation and keep the update existence
//! check inside the same Redis lease as the upsert.
mod lock;
mod storage;

use crate::{Dashboard, Entry, Error, Result};
use chrono::{DateTime, NaiveDate, NaiveDateTime};
use futures::future::join_all;
use serde_json::{Value, json};
use std::collections::HashSet;
use uuid::Uuid;

const BULK: usize = 25;
const ONE_SCHEDULE: &str = "You must provide exactly one of `pattern` or `every`";
const LEGACY: &str =
    "Legacy BullMQ repeatable jobs cannot be updated; remove and recreate this schedule instead";

fn date(value: &Value) -> Result<i64> {
    if let Some(ts) = value
        .as_f64()
        .filter(|ts| ts.abs() <= 8_640_000_000_000_000.0)
    {
        return Ok(ts as i64);
    }
    if let Some(text) = value.as_str().map(str::trim) {
        if let Ok(dt) =
            DateTime::parse_from_rfc3339(text).or_else(|_| DateTime::parse_from_rfc2822(text))
        {
            return Ok(dt.timestamp_millis());
        }
        if let Ok(dt) = text.parse::<NaiveDateTime>() {
            return Ok(dt.and_utc().timestamp_millis());
        }
        if let Ok(day) = text.parse::<NaiveDate>() {
            return Ok(day
                .and_time(chrono::NaiveTime::MIN)
                .and_utc()
                .timestamp_millis());
        }
    }
    Err(Error::bad("Invalid scheduler date"))
}

fn contains_prototype(v: &Value) -> bool {
    match v {
        Value::Object(obj) => obj.contains_key("__proto__") || obj.values().any(contains_prototype),
        Value::Array(items) => items.iter().any(contains_prototype),
        _ => false,
    }
}

fn schedule(input: &Value, simple: bool) -> Result<(Value, Value)> {
    let (mut opts, mut template) = if simple {
        let mut opts = json!({});
        for k in ["every", "pattern", "tz"] {
            if let Some(value) = input.get(k) {
                opts[k] = value.clone();
            }
        }
        (opts, json!({"name":input["jobName"],"data":input["data"]}))
    } else {
        (input["opts"].clone(), input["template"].clone())
    };
    if opts.get("pattern").is_some() == opts.get("every").is_some() {
        return Err(Error::bad(ONE_SCHEDULE));
    }
    if opts
        .get("every")
        .is_some_and(|v| !v.as_f64().is_some_and(|n| n > 0.))
    {
        return Err(Error::bad("Invalid scheduler interval"));
    }
    if !template["data"].is_object() {
        return Err(Error::bad("Invalid scheduler template"));
    }
    for (obj, key) in [(&mut template, "name"), (&mut opts, "pattern")] {
        trim(obj, key)?;
    }
    trim(&mut opts, "tz")?;
    for key in ["startDate", "endDate"] {
        if let Some(value) = opts.get_mut(key) {
            *value = json!(date(value)?);
        }
    }
    if contains_prototype(&template["opts"]) {
        return Err(Error::bad("Job options cannot contain a \"__proto__\" key"));
    }
    Ok((opts, template))
}

fn trim(obj: &mut Value, key: &str) -> Result<()> {
    if let Some(value) = obj.get_mut(key) {
        let text = value
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| Error::bad(format!("Invalid scheduler {key}")))?;
        *value = json!(text);
    }
    Ok(())
}

async fn update(e: &Entry, key: &str, opts: Value, template: &Value) -> Result<()> {
    let current = storage::current(e, key)
        .await?
        .ok_or_else(|| Error::missing("Job scheduler not found"))?;
    if current.get("id").is_some() {
        return Err(Error::bad(LEGACY));
    }
    storage::upsert(e, key, opts, template).await
}

async fn remove(e: &Entry, key: &str) -> Result<()> {
    lock::run(e, key, storage::remove(e, key)).await
}

pub(crate) async fn call(d: &Dashboard, op: &str, input: &Value) -> Result<Value> {
    let e = d.entry(input)?;
    match op {
        "list" => {
            return Ok(Value::Array(
                storage::list(e)
                    .await?
                    .into_iter()
                    .map(|v| d.present_scheduler(v))
                    .collect(),
            ));
        }
        "add" | "addJobScheduler" => {
            let (opts, template) = schedule(input, op == "add")?;
            d.require(e, "scheduler.add")?;
            let key = format!("scheduler-{}", Uuid::new_v4());
            storage::upsert(e, &key, opts, &template).await?;
            if op == "addJobScheduler" {
                return Ok(json!({"name":e.queue.name()}));
            }
        }
        "update" => {
            let (opts, template) = schedule(input, false)?;
            d.require(e, "scheduler.update")?;
            if !d.expose("schedulerData") || d.redacts() {
                return Err(Error::bad(
                    "Scheduler editing is disabled when template data is hidden or redacted",
                ));
            }
            let key = input["key"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or_else(|| Error::bad("Invalid scheduler key"))?;
            lock::run(e, key, update(e, key, opts, &template)).await?;
        }
        "remove" => {
            d.require(e, "scheduler.remove")?;
            let key = input["jobSchedulerId"]
                .as_str()
                .ok_or_else(|| Error::bad("Invalid scheduler key"))?;
            remove(e, key).await?;
        }
        "bulkRemove" => {
            d.require(e, "scheduler.remove")?;
            let ids = input["jobSchedulerIds"]
                .as_array()
                .ok_or_else(|| Error::bad("Invalid scheduler IDs"))?;
            let requested: HashSet<_> = ids
                .iter()
                .map(Value::as_str)
                .collect::<Option<_>>()
                .ok_or_else(|| Error::bad("Invalid scheduler IDs"))?;
            let selected: Vec<_> = storage::list(e)
                .await?
                .into_iter()
                .filter(|s| s["key"].as_str().is_some_and(|key| requested.contains(key)))
                .collect();
            if selected.is_empty() {
                return Err(Error::missing("No schedulers found with provided IDs"));
            }
            for batch in selected.chunks(BULK) {
                let results = join_all(
                    batch
                        .iter()
                        .map(|s| remove(e, s["key"].as_str().expect("checked scheduler key"))),
                )
                .await;
                for result in results {
                    result?;
                }
            }
            return Ok(Value::Array(
                selected
                    .into_iter()
                    .map(|v| d.present_scheduler(v))
                    .collect(),
            ));
        }
        _ => return Err(Error::missing("Unknown scheduler procedure")),
    }
    Ok(json!({"success":true}))
}

#[cfg(test)]
mod tests;
