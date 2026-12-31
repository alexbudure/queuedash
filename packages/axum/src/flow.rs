//! BullMQ flow links and breadth-first expansion. Resolve references against
//! the visible registry before reading a referenced job or its dependencies.
use crate::{Dashboard, Entry, Error, Result, job};
use chrono::{DateTime, Utc};
use futures::future::try_join_all;
use serde_json::{Value, json};
use std::collections::HashSet;

const DEFAULT_LIMIT: usize = 50;
const MAX_CHILDREN: usize = 1000;
const MAX_JOBS: usize = 1000;
const MAX_DEPTH: usize = 8;
const MAX_ANCESTORS: usize = 25;
const CONCURRENCY: usize = 25;

#[derive(Clone)]
struct Location<'a> {
    entry: &'a Entry,
    id: String,
}

impl Location<'_> {
    fn key(&self) -> String {
        self.entry.queue.keys().job_key(&self.id)
    }
}

fn locate<'a>(d: &'a Dashboard, key: &str) -> Option<Location<'a>> {
    d.entries()
        .filter_map(|entry| {
            let prefix = entry.queue.keys().key_prefix();
            key.strip_prefix(&prefix).map(|id| Location {
                entry,
                id: id.to_owned(),
            })
        })
        .min_by_key(|location| location.id.len())
}

struct Parent {
    key: String,
    handled: bool,
}

fn parent_ref(raw: &str) -> Option<Parent> {
    let parent: Value = serde_json::from_str(raw).ok()?;
    let queue = parent["queueKey"].as_str().filter(|s| !s.is_empty())?;
    let id = parent["id"].as_str().filter(|s| !s.is_empty())?;
    let handled = ["fpof", "idof", "rdof", "cpof"]
        .iter()
        .any(|flag| parent[flag] == true);
    Some(Parent {
        key: format!("{queue}:{id}"),
        handled,
    })
}

async fn parent(job: &Location<'_>) -> Result<Option<Parent>> {
    // A lookup may name an internal queue key such as "wait".
    let raw: redis::RedisResult<(Option<String>, Option<String>)> = redis::cmd("HMGET")
        .arg(job.key())
        .arg("timestamp")
        .arg("parent")
        .query_async(&mut job.entry.queue.connection().connection())
        .await;
    match raw {
        Ok((Some(time), Some(parent))) if time.parse::<u64>().is_ok() => Ok(parent_ref(&parent)),
        Ok(_) => Ok(None),
        Err(err) if err.code() == Some("WRONGTYPE") => Ok(None),
        Err(err) => Err(err.into()),
    }
}

fn millis(value: &Value) -> Option<i64> {
    value.as_i64().or_else(|| {
        DateTime::parse_from_rfc3339(value.as_str()?)
            .ok()
            .map(|v| v.timestamp_millis())
    })
}

async fn load(d: &Dashboard, location: &Location<'_>) -> Result<Value> {
    let Location { entry, id } = location;
    let (raw, state) = tokio::try_join!(job::read(entry, id), async {
        Ok::<_, Error>(entry.queue.get_job_state(id).await?)
    })?;
    let status = match state.as_str() {
        _ if raw.is_none() => "removed",
        "wait" => "waiting",
        status => status,
    };
    let mut raw = raw.unwrap_or_else(|| json!({"name":"","id":id, "opts":{}}));
    let mut result = json!({
        "queueName":entry.queue.name(), "id":id, "status":status,
        "createdAt":millis(&raw["createdAt"]), "processedAt":millis(&raw["processedAt"]),
        "finishedAt":millis(&raw["finishedAt"]), "attemptsMade":raw["attemptsMade"].as_u64().unwrap_or(0),
        "childCount":0, "children":[], "hiddenChildren":0, "unloadedChildren":0, "blocksParent":false
    });
    raw["data"] = json!({});
    raw["returnValue"] = Value::Null;
    let shown = if status == "removed" {
        raw
    } else {
        d.present_job(raw)
    };
    result["name"] = shown["name"].clone();
    result["attempts"] = shown["opts"]["attempts"]
        .as_number()
        .cloned()
        .map(Value::Number)
        .unwrap_or_default();
    result["failedReason"] = json!(
        shown["failedReason"]
            .as_str()
            .map(|reason| reason.lines().next().unwrap_or(""))
    );
    Ok(result)
}

struct Page {
    total: usize,
    // Whether the child remains in the pending set matters after failure.
    keys: Vec<(String, bool)>,
}

// A pending child comes first, then failed, ignored and completed children.
// HSCAN/SSCAN may return more than COUNT or repeat a key across pages.
async fn page(job: &Location<'_>, limit: usize) -> Result<Page> {
    let base = job.key();
    let conn = job.entry.queue.connection();
    let sets = [
        ("dependencies", "SCARD", "SSCAN"),
        ("unsuccessful", "ZCARD", "ZRANGE"),
        ("failed", "HLEN", "HSCAN"),
        ("processed", "HLEN", "HSCAN"),
    ];
    let mut pipe = redis::pipe();
    pipe.cmd("EXISTS").arg(&base);
    for (suffix, count, _) in sets {
        pipe.cmd(count).arg(format!("{base}:{suffix}"));
    }
    let (exists, pending, failed, ignored, processed): (bool, usize, usize, usize, usize) =
        conn.pipe(&pipe).await?;
    let mut out = Page {
        total: 0,
        keys: vec![],
    };
    if !exists {
        return Ok(out);
    }
    let mut seen = HashSet::new();
    for ((suffix, _, scan), count) in sets.into_iter().zip([pending, failed, ignored, processed]) {
        out.total += count;
        let key = format!("{base}:{suffix}");
        let mut cursor = 0_u64;
        while count != 0 && out.keys.len() < limit {
            let left = limit - out.keys.len();
            let (next, entries): (u64, Vec<String>) = if scan == "ZRANGE" {
                (
                    0,
                    conn.cmd(redis::cmd(scan).arg(&key).arg(0).arg(left - 1))
                        .await?,
                )
            } else {
                conn.cmd(
                    redis::cmd(scan)
                        .arg(&key)
                        .arg(cursor)
                        .arg("COUNT")
                        .arg(left.min(100)),
                )
                .await?
            };
            for value in entries
                .into_iter()
                .step_by(if scan == "HSCAN" { 2 } else { 1 })
            {
                if seen.insert(value.clone()) {
                    out.keys.push((value, suffix == "dependencies"));
                    if out.keys.len() == limit {
                        break;
                    }
                }
            }
            cursor = next;
            if next == 0 {
                break;
            }
        }
    }
    Ok(out)
}

struct Node<'a> {
    location: Location<'a>,
    value: Value,
    parent: usize,
}

struct Budget {
    remaining: usize,
    truncated: bool,
}

// Reserve the whole sibling batch before the first await. Otherwise an
// earlier empty sibling could change which children a later one can show.
async fn expand<'a>(
    d: &'a Dashboard,
    nodes: &mut Vec<Node<'a>>,
    batch: std::ops::Range<usize>,
    depth: usize,
    limits: &Value,
    budget: &mut Budget,
) -> Result<()> {
    let mut pages = Vec::with_capacity(batch.len());
    for index in batch {
        let node = &nodes[index];
        if node.value["status"] == "removed" {
            continue;
        }
        let location = &node.location;
        let key = format!("{}:{}", location.entry.queue.name(), location.id);
        let limit = if depth == MAX_DEPTH {
            0
        } else {
            limits[key].as_u64().map_or(DEFAULT_LIMIT, |n| n as usize)
        };
        let reserved = budget.remaining.min(limit);
        budget.remaining -= reserved;
        pages.push(async move {
            let page = page(location, reserved).await?;
            Ok::<_, Error>((index, limit, reserved, page))
        });
    }
    let mut visible = Vec::new();
    for (index, limit, reserved, Page { total, keys }) in try_join_all(pages).await? {
        budget.remaining += reserved - keys.len();
        let unloaded = total.saturating_sub(keys.len());
        budget.truncated |= reserved < limit && unloaded > 0;
        let node = &mut nodes[index];
        node.value["childCount"] = json!(total);
        node.value["unloadedChildren"] = json!(unloaded);
        let mut hidden = 0_usize;
        for (key, pending) in keys {
            if let Some(location) = locate(d, &key) {
                visible.push((location, pending, index));
            } else {
                hidden += 1;
            }
        }
        node.value["hiddenChildren"] = json!(hidden);
    }
    let mut children = Vec::with_capacity(visible.len());
    for chunk in visible.chunks(CONCURRENCY) {
        let mut reads = Vec::with_capacity(chunk.len());
        for (location, pending, parent) in chunk {
            reads.push(async move {
                let mut value = load(d, location).await?;
                value["blocksParent"] = json!(*pending && value["status"] == "failed");
                Ok::<_, Error>(Node {
                    location: location.clone(),
                    value,
                    parent: *parent,
                })
            });
        }
        children.extend(try_join_all(reads).await?);
    }
    children.sort_by(|a, b| {
        a.parent
            .cmp(&b.parent)
            .then_with(|| {
                a.value["createdAt"]
                    .as_i64()
                    .unwrap_or(0)
                    .cmp(&b.value["createdAt"].as_i64().unwrap_or(0))
            })
            .then_with(|| a.location.id.cmp(&b.location.id))
    });
    nodes.extend(children);
    Ok(())
}

// Children always follow their parent in the arena. Move each payload once.
fn assemble(mut nodes: Vec<Node<'_>>) -> Value {
    for index in (1..nodes.len()).rev() {
        let node = &mut nodes[index];
        let parent = node.parent;
        node.value["children"].as_array_mut().unwrap().reverse();
        let child = node.value.take();
        nodes[parent].value["children"]
            .as_array_mut()
            .unwrap()
            .push(child);
    }
    nodes[0].value["children"].as_array_mut().unwrap().reverse();
    nodes[0].value.take()
}

async fn links(d: &Dashboard, job: Location<'_>) -> Result<Value> {
    let (value, reference) = tokio::try_join!(load(d, &job), parent(&job))?;
    if value["status"] == "removed" {
        return Ok(Value::Null);
    }
    let location = reference.as_ref().and_then(|p| locate(d, &p.key));
    let parent_hidden = reference.is_some() && location.is_none();
    let parent = match location {
        Some(p) => load(d, &p).await?,
        None => Value::Null,
    };
    let blocks = value["status"] == "failed"
        && reference.is_some_and(|p| !p.handled)
        && parent["status"] == "waiting-children";
    let mut nodes = vec![Node {
        location: job,
        value,
        parent: 0,
    }];
    let mut budget = Budget {
        remaining: DEFAULT_LIMIT,
        truncated: false,
    };
    expand(d, &mut nodes, 0..1, 0, &Value::Null, &mut budget).await?;
    Ok(
        json!({"now":Utc::now().timestamp_millis(),"job":assemble(nodes),"parent":parent,
              "parentHidden":parent_hidden,"blocksParent":blocks}),
    )
}

fn validate_limits(input: &Value) -> Result<()> {
    if let Some(limits) = input.get("childLimits") {
        let limits = limits
            .as_object()
            .ok_or_else(|| Error::bad("Invalid child limits"))?;
        if !limits.iter().all(|(key, count)| {
            key.encode_utf16().count() <= 512
                && count
                    .as_u64()
                    .is_some_and(|v| (1..=MAX_CHILDREN as u64).contains(&v))
        }) {
            return Err(Error::bad("Invalid child limits"));
        }
    }
    Ok(())
}

async fn tree<'a>(d: &'a Dashboard, mut root: Location<'a>, limits: &Value) -> Result<Value> {
    let mut hidden = false;
    for _ in 0..MAX_ANCESTORS {
        let Some(reference) = parent(&root).await? else {
            break;
        };
        let Some(location) = locate(d, &reference.key) else {
            hidden = true;
            break;
        };
        if job::read(location.entry, &location.id).await?.is_none() {
            break;
        }
        root = location;
    }
    let value = load(d, &root).await?;
    if value["status"] == "removed" {
        return Err(Error::missing("Job not found"));
    }
    let mut nodes = vec![Node {
        location: root,
        value,
        parent: 0,
    }];
    let mut budget = Budget {
        remaining: MAX_JOBS - 1,
        truncated: false,
    };
    let mut start = 0;
    for depth in 0..=MAX_DEPTH {
        let end = nodes.len();
        if start == end {
            break;
        }
        for first in (start..end).step_by(CONCURRENCY) {
            let batch = first..(first + CONCURRENCY).min(end);
            expand(d, &mut nodes, batch, depth, limits, &mut budget).await?;
        }
        start = end;
    }
    Ok(
        json!({"now":Utc::now().timestamp_millis(),"root":assemble(nodes),"parentHidden":hidden,
              "truncated":budget.truncated,"maxChildLimit":MAX_CHILDREN}),
    )
}

pub(crate) async fn call(d: &Dashboard, op: &str, input: &Value) -> Result<Value> {
    let id = input["jobId"]
        .as_str()
        .ok_or_else(|| Error::bad("Invalid jobId"))?
        .to_owned();
    if op == "tree" {
        validate_limits(input)?;
    }
    if d.hide_job_ids() {
        return Err(Error::forbidden(
            "Flows are unavailable when job identifiers are redacted",
        ));
    }
    let location = Location {
        entry: d.entry(input)?,
        id,
    };
    match op {
        "tree" => tree(d, location, &input["childLimits"]).await,
        "links" => links(d, location).await,
        _ => Err(Error::missing("Unknown flow procedure")),
    }
}

#[cfg(test)]
mod tests;
