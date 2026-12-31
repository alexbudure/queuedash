//! Like the web router, cache only numerical samples and visible failure
//! signatures, not complete jobs. Every poll cuts a fresh window from them.
use super::*;

struct Event {
    at: i64,
    ms: Option<i64>,
    failed: bool,
    name: String,
    failure: Option<Value>,
}
#[derive(Default)]
pub(super) struct Sample {
    events: Vec<Event>,
    scanned: usize,
    capped: bool,
}

async fn sample(d: &Dashboard, e: &Entry, op: &str) -> Result<Arc<Sample>> {
    let max = (if op == "errorGroups" { 5000 } else { 2000 }).min(d.max_scanned.clamp(25, 5000));
    let key = json!([op, e.queue.name(), max, d.privacy]).to_string();
    if let Some(kept) = d.cache.reports.load(&key) {
        return Ok(kept);
    }
    let mut sample = Sample::default();
    let statuses: &[&str] = match op {
        "types" => &["completed", "failed"],
        "errorGroups" => &["failed"],
        _ => &["completed"],
    };
    for &status in statuses {
        let input = json!({"status":status});
        let scan = list::Filter::new(d, e, &input, max)
            .await?
            .scan(d, e)
            .await?;
        sample.scanned += scan.scanned;
        sample.capped |= scan.capped;
        for job in scan.jobs {
            let finished = millis(&job, "finishedAt");
            let started = millis(&job, "processedAt");
            let ms = finished
                .zip(started)
                .map(|(end, start)| end - start)
                .filter(|ms| *ms >= 0);
            let failed = status == "failed";
            let mut at = finished.or(started);
            let mut name = String::new();
            let mut failure = None;
            match op {
                "errorGroups" => {
                    at = at.or_else(|| millis(&job, "createdAt"));
                    failure = failure::signature(&d.present_job(job));
                    if failure.is_none() {
                        continue;
                    }
                }
                "types" => name = string(&job, "rawName")?.to_owned(),
                _ if ms.is_none() => continue,
                _ => {}
            }
            if let Some(at) = at {
                sample.events.push(Event {
                    at,
                    ms,
                    failed,
                    name,
                    failure,
                });
            }
        }
    }
    Ok(d.cache.reports.save(key, sample))
}

fn percentile(sorted: &[i64], n: usize) -> Option<i64> {
    sorted
        .get((n * sorted.len()).div_ceil(100).saturating_sub(1))
        .copied()
}

fn times(scan: &Sample, now: i64, minutes: i64) -> Value {
    let end = now / 60000 * 60000;
    let width = minutes * 60000;
    let start = end - width;
    let mut runs = Vec::new();
    let mut slices: [Vec<i64>; 20] = Default::default();
    for event in &scan.events {
        if (start..=end).contains(&event.at)
            && let Some(ms) = event.ms
        {
            runs.push(ms);
            let index = ((event.at - start) * 20 / width).min(19) as usize;
            slices[index].push(ms);
        }
    }
    runs.sort_unstable();
    let buckets = slices.map(|mut values| {
        values.sort_unstable();
        percentile(&values, 50)
    });
    json!({"count":runs.len(),"p50":percentile(&runs,50),"p95":percentile(&runs,95),"buckets":buckets,"minutes":minutes})
}

#[derive(Default)]
struct Counts {
    completed: usize,
    failed: usize,
    last: i64,
    runs: Vec<i64>,
}

fn types(scan: &Sample, now: i64, minutes: i64) -> Value {
    let mut grouped = HashMap::<&str, Counts>::new();
    for event in &scan.events {
        if !(now - minutes * 60_000..=now).contains(&event.at) {
            continue;
        }
        let t = grouped.entry(&event.name).or_default();
        t.last = t.last.max(event.at);
        if event.failed {
            t.failed += 1;
        } else {
            t.completed += 1;
            if let Some(ms) = event.ms {
                t.runs.push(ms);
            }
        }
    }
    let mut rows: Vec<_> = grouped.into_iter().collect();
    rows.sort_by(|(name, a), (other, b)| {
        (b.completed + b.failed)
            .cmp(&(a.completed + a.failed))
            .then_with(|| name.to_lowercase().cmp(&other.to_lowercase()))
            .then_with(|| other.cmp(name))
    });
    let types:Vec<_>=rows.into_iter().map(|(name,mut t)|{
        t.runs.sort_unstable();
        json!({"name":name,"completed":t.completed,"failed":t.failed,"failureRate":t.failed as f64/(t.completed+t.failed)as f64,
            "p50":percentile(&t.runs,50),"p95":percentile(&t.runs,95),"lastFinishedAt":t.last})
    }).collect();
    json!({"minutes":minutes,"types":types})
}

struct Group<'a> {
    sig: &'a Value,
    count: usize,
    first: i64,
    last: i64,
    hourly: [usize; 24],
}
fn failures(scan: &Sample, now: i64, range: &str) -> Value {
    const HOUR: i64 = 3_600_000;
    let since = match range {
        "1h" => now - HOUR,
        "24h" => now - HOUR * 24,
        "7d" => now - HOUR * 168,
        _ => i64::MIN,
    };
    let mut grouped: Vec<Group<'_>> = Vec::new();
    let mut keys = HashMap::new();
    let mut failed = 0;
    for event in &scan.events {
        let at = event.at;
        if at < since {
            continue;
        }
        let Some(sig) = event.failure.as_ref() else {
            continue;
        };
        failed += 1;
        let index = keys.entry(&sig["fingerprint"]).or_insert_with(|| {
            grouped.push(Group {
                sig,
                count: 0,
                first: at,
                last: at,
                hourly: [0; 24],
            });
            grouped.len() - 1
        });
        let g = &mut grouped[*index];
        g.count += 1;
        g.first = g.first.min(at);
        g.last = g.last.max(at);
        let ago = (now - at).div_euclid(HOUR);
        if (0..24).contains(&ago) {
            g.hourly[23 - ago as usize] += 1;
        }
    }
    grouped.sort_by_key(|g| std::cmp::Reverse((g.count, g.last)));
    let groups: Vec<_> = grouped
        .into_iter()
        .map(|g| {
            let mut value = g.sig.clone();
            value["count"] = json!(g.count);
            value["hourly"] = json!(g.hourly);
            value["firstSeen"] = json!(g.first);
            value["lastSeen"] = json!(g.last);
            value
        })
        .collect();
    json!({"groups":groups,"range":range,"failedInRange":failed,"oldestFailureAt":scan.events.iter().map(|e|e.at).min()})
}

pub(super) async fn report(d: &Dashboard, e: &Entry, op: &str, input: &Value) -> Result<Value> {
    let minutes = if op == "errorGroups" {
        0
    } else {
        integer(input, "minutes", 1, 7 * 24 * 60, None)?
    };
    let range = if op == "errorGroups" && input.get("range").is_some() {
        string(input, "range")?
    } else {
        "24h"
    };
    if !["1h", "24h", "7d", "all"].contains(&range) {
        return Err(invalid("range"));
    }
    let scan = sample(d, e, op).await?;
    let now = Utc::now().timestamp_millis();
    let mut result = match op {
        "runTimes" => times(&scan, now, minutes),
        "types" => types(&scan, now, minutes),
        _ => failures(&scan, now, range),
    };
    result["scanned"] = json!(scan.scanned);
    result["scanLimitReached"] = json!(scan.capped);
    result["now"] = json!(now);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn runtime_buckets_are_whole_minutes_with_inclusive_boundaries() {
        let sample = Sample {
            events: [(0, 20), (3000, 10), (60_000, 15), (60_001, 120)]
                .map(|(at, ms)| Event {
                    at,
                    ms: Some(ms),
                    name: "work".into(),
                    failed: false,
                    failure: None,
                })
                .into(),
            ..Default::default()
        };
        let result = times(&sample, 60_005, 1);
        assert_eq!(result["count"], 3);
        assert_eq!(result["p50"], 15);
        assert_eq!(result["p95"], 20);
        assert_eq!(result["buckets"][0], 20);
        assert_eq!(result["buckets"][1], 10);
        assert_eq!(result["buckets"][19], 15);
        assert!(result["buckets"][2].is_null());
        let typed = types(&sample, 60_005, 1);
        assert_eq!(typed["types"][0]["lastFinishedAt"], 60_001);
    }
}
