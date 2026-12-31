use super::*;
use std::{
    collections::VecDeque,
    sync::Mutex,
    time::{Duration, Instant},
};

/// Bound memory separately for each live dashboard. Never store job payloads
/// in pagination snapshots, only the order of ids from the first page.
pub(super) struct Timed<T, const N: usize, const SECONDS: u64> {
    entries: Mutex<VecDeque<(String, Instant, Arc<T>)>>,
}
impl<T, const N: usize, const SECONDS: u64> Default for Timed<T, N, SECONDS> {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
        }
    }
}
impl<T, const N: usize, const SECONDS: u64> Timed<T, N, SECONDS> {
    pub(super) fn load(&self, key: &str) -> Option<Arc<T>> {
        let entries = self.entries.lock().ok()?;
        entries
            .iter()
            .find(|(k, time, _)| k == key && time.elapsed() < Duration::from_secs(SECONDS))
            .map(|(_, _, v)| Arc::clone(v))
    }
    pub(super) fn save(&self, key: String, value: T) -> Arc<T> {
        let value = Arc::new(value);
        if let Ok(mut entries) = self.entries.lock() {
            entries.retain(|(k, _, _)| k != &key);
            if entries.len() >= N {
                entries.pop_front();
            }
            entries.push_back((key, Instant::now(), value.clone()));
        }
        value
    }
}
#[derive(Clone, Default)]
pub(crate) struct Cache {
    lists: Arc<Timed<Snapshot, 32, 60>>,
    pub(super) reports: Arc<Timed<analysis::Sample, 48, 10>>,
}
struct Snapshot {
    ids: Vec<String>,
    scanned: usize,
    capped: bool,
}

#[derive(Default, Clone, Copy)]
pub(super) struct Range {
    from: Option<i64>,
    to: Option<i64>,
}

impl Range {
    pub(super) fn new(input: &Value, now: i64) -> Result<Self> {
        let bound = |name: &str, relative: &str| -> Result<Option<i64>> {
            let ms = input
                .get(name)
                .map(|_| integer(input, name, 0, SAFE_INTEGER, None))
                .transpose()?;
            let year = 366 * 86_400_000;
            let offset = input
                .get(relative)
                .map(|_| integer(input, relative, -year, year, None))
                .transpose()?;
            Ok(offset.map(|delta| (now + delta).max(0)).or(ms))
        };
        Ok(Self {
            from: bound("from", "fromOffset")?,
            to: bound("to", "toOffset")?,
        })
    }

    fn set(self) -> bool {
        self.from.is_some() || self.to.is_some()
    }

    pub(super) fn includes(self, job: &Value, status: &str) -> bool {
        if !self.set() {
            return true;
        }
        let created = millis(job, "createdAt").unwrap_or_default();
        let at = match status {
            "completed" | "failed" => millis(job, "finishedAt")
                .or_else(|| millis(job, "processedAt"))
                .unwrap_or(created),
            "delayed" => millis(job, "runAt").unwrap_or_else(|| {
                created.saturating_add(job["opts"]["delay"].as_i64().unwrap_or_default())
            }),
            _ => created,
        };
        self.from.is_none_or(|start| at >= start) && self.to.is_none_or(|end| at <= end)
    }

    /// The finish-time index gives an exact rank window without a linear scan.
    async fn window(self, e: &Entry, status: &str) -> Result<Option<(usize, usize)>> {
        if !self.set() || !matches!(status, "completed" | "failed") {
            return Ok(None);
        }
        let key = e.queue.keys().job_key(status);
        let low = self.from.map_or_else(|| "-inf".into(), |n| n.to_string());
        let high = self.to.map_or_else(|| "+inf".into(), |n| n.to_string());
        let mut pipe = redis::pipe();
        pipe.atomic()
            .cmd("ZCOUNT")
            .arg(&key)
            .arg(format!("({high}"))
            .arg("+inf")
            .cmd("ZCOUNT")
            .arg(key)
            .arg(low)
            .arg(high);
        Ok(Some(e.queue.connection().pipe(&pipe).await?))
    }
}

pub(super) fn check_group(d: &Dashboard, input: &Value) -> Result<()> {
    if input.get("groupId").is_some() {
        if string(input, "groupId")?.is_empty() {
            return Err(invalid("groupId"));
        }
        if d.hide_group_ids() {
            return Err(Error::forbidden(
                "Group filtering is disabled when group identifiers are redacted",
            ));
        }
    }
    Ok(())
}

pub(super) struct Filter<'a> {
    status: &'a str,
    group: Option<&'a str>,
    name: Option<&'a str>,
    error: Option<&'a str>,
    query: Option<String>,
    payload: bool,
    range: Range,
    max: usize,
    window: Option<(usize, usize)>,
}

impl<'a> Filter<'a> {
    pub(super) async fn new(
        d: &Dashboard,
        e: &Entry,
        input: &'a Value,
        max: usize,
    ) -> Result<Self> {
        let status = string(input, "status")?;
        if !STATUSES.contains(&status) {
            return Err(invalid("status"));
        }
        check_group(d, input)?;
        let group = input["groupId"].as_str();
        let name = input
            .get("name")
            .map(|_| string(input, "name"))
            .transpose()?;
        if name.is_some_and(|s| s.is_empty() || s.encode_utf16().count() > 200) {
            return Err(invalid("name"));
        }
        let error = input
            .get("error")
            .map(|_| string(input, "error"))
            .transpose()?;
        if error.is_some_and(|s| {
            s.len() != 16
                || !s
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        }) {
            return Err(invalid("error"));
        }
        let query = input
            .get("query")
            .map(|_| query(input).map(str::to_lowercase))
            .transpose()?;
        let payload = boolean(input, "searchInData", true)?;
        let range = Range::new(input, Utc::now().timestamp_millis())?;
        let window = range.window(e, status).await?;
        Ok(Self {
            status,
            group,
            name,
            error,
            query,
            payload,
            range,
            max,
            window,
        })
    }

    fn includes(&self, d: &Dashboard, job: &Value) -> bool {
        if self.group.is_some_and(|s| job["groupId"] != s)
            || self.name.is_some_and(|s| job["rawName"] != s)
            || !self.range.includes(job, self.status)
        {
            return false;
        }
        if self.query.is_none() && self.error.is_none() {
            return true;
        }
        let presented = d.present_job(job.clone());
        self.query
            .as_ref()
            .is_none_or(|q| search::matches(&presented, q, self.payload))
            && self.error.is_none_or(|hash| {
                failure::signature(&presented).is_some_and(|sig| sig["fingerprint"] == hash)
            })
    }

    pub(super) async fn scan(&self, d: &Dashboard, e: &Entry) -> Result<Scan> {
        let (start, count) = self.window.unwrap_or((0, usize::MAX));
        let mut scan = Scan::default();
        let mut seen = HashSet::new();
        let cap = self.max.min(count);
        while scan.scanned < cap {
            let size = (cap - scan.scanned).min(100);
            let mut rows = page(e, self.status, start + scan.scanned, size).await?;
            if self.range.set() && self.status == "delayed" {
                due(e, &mut rows).await?;
            }
            let read = rows.len();
            scan.scanned += read;
            for row in rows {
                if seen.insert(string(&row, "id")?.to_owned()) && self.includes(d, &row) {
                    scan.jobs.push(row);
                }
            }
            if read < size {
                break;
            }
        }
        scan.capped = scan.scanned >= cap && count > cap;
        Ok(scan)
    }
}

#[derive(Default)]
pub(super) struct Scan {
    pub jobs: Vec<Value>,
    pub scanned: usize,
    pub capped: bool,
}

fn reply(d: &Dashboard, rows: Vec<Value>, total: usize, end: usize, limit: usize) -> Value {
    let jobs: Vec<_> = rows.into_iter().map(|r| d.present_job(r)).collect();
    let mut result = json!({"jobs":jobs,"totalCount":total,"numOfPages":total.div_ceil(limit)});
    if end < total {
        result["nextCursor"] = json!(end);
    }
    result
}

pub(super) async fn list(d: &Dashboard, e: &Entry, input: &Value) -> Result<Value> {
    let cursor = integer(input, "cursor", 0, SAFE_INTEGER, Some(0))? as usize;
    let limit = integer(input, "limit", 1, 100, None)? as usize;
    let end = cursor + limit;
    let max = budget(d, input, "scanLimit", 5000)?;
    let sort = input
        .get("sort")
        .map_or(Ok("queue"), |_| string(input, "sort"))?;
    if !["queue", "oldest", "newest"].contains(&sort) {
        return Err(invalid("sort"));
    }
    let f = Filter::new(d, e, input, max).await?;
    let status = f.status;
    if sort == "queue"
        && f.group.is_none()
        && f.query.is_none()
        && f.name.is_none()
        && f.error.is_none()
    {
        if let Some((offset, count)) = f.window {
            let jobs = page(
                e,
                status,
                offset + cursor,
                limit.min(count.saturating_sub(cursor)),
            )
            .await?;
            return Ok(reply(d, jobs, count, end, limit));
        }
        if !f.range.set() {
            let mut jobs = page(e, status, cursor, limit).await?;
            if status == "delayed" {
                due(e, &mut jobs).await?;
            }
            let counts = e.queue.get_job_counts_by_types(&[status]).await?;
            let total = *counts.get(status).unwrap_or(&0) as usize;
            let read = jobs.len();
            let mut result = reply(d, jobs, total, end, limit);
            result["searchMeta"] = json!({"capped":false,"cursorAdvance":limit,"exhausted":read<limit,"scanned":cursor+read,"scanLimit":end});
            return Ok(result);
        }
    }
    if cursor >= max {
        let text = if max >= 1000 {
            format!("{},{:03}", max / 1000, max % 1000)
        } else {
            max.to_string()
        };
        return Err(Error::bad(format!(
            "Job pagination is limited to the first {text} jobs"
        )));
    }
    let end = end.min(max);
    let key = json!([
        e.queue.name(),
        status,
        sort,
        f.query,
        f.group,
        max,
        f.payload,
        f.error,
        f.name,
        input["from"],
        input["to"],
        input["fromOffset"],
        input["toOffset"],
        d.privacy
    ])
    .to_string();
    let cached = if cursor == 0 {
        None
    } else {
        d.cache.lists.load(&key)
    };
    let (snapshot, mut jobs, signature) = if let Some(snapshot) = cached {
        let ids = &snapshot.ids[cursor.min(snapshot.ids.len())..end.min(snapshot.ids.len())];
        let jobs = many(e, ids).await?;
        (snapshot, jobs, None)
    } else {
        let mut scan = f.scan(d, e).await?;
        if sort != "queue" {
            scan.jobs.sort_by(|a, b| {
                let order = a["createdAt"].as_str().cmp(&b["createdAt"].as_str());
                if sort == "oldest" {
                    order
                } else {
                    order.reverse()
                }
            });
        }
        let ids = scan
            .jobs
            .iter()
            .filter_map(|job| job["id"].as_str().map(str::to_owned))
            .collect();
        let snapshot = d.cache.lists.save(
            key,
            Snapshot {
                ids,
                scanned: scan.scanned,
                capped: scan.capped,
            },
        );
        let signature = f
            .error
            .and_then(|_| scan.jobs.first())
            .and_then(|row| failure::signature(&d.present_job(row.clone())))
            .unwrap_or_default();
        (
            snapshot,
            scan.jobs
                .into_iter()
                .skip(cursor)
                .take(end - cursor)
                .collect(),
            Some(signature),
        )
    };
    if status == "delayed" {
        due(e, &mut jobs).await?;
    }
    let mut result = reply(d, jobs, snapshot.ids.len(), end, limit);
    result["searchMeta"] =
        json!({"scanned":snapshot.scanned,"capped":snapshot.capped,"scanLimit":max});
    if let Some(sig) = signature {
        result["errorGroup"] = sig;
    }
    Ok(result)
}
