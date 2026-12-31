use super::*;

pub(super) fn matches(job: &Value, q: &str, payload: bool) -> bool {
    ["id", "name", "groupId", "failedReason"].iter().any(|k| {
        job[k]
            .as_str()
            .is_some_and(|s| s.to_lowercase().contains(q))
    }) || payload
        && ["data", "returnValue"].iter().any(|k| {
            job.get(k)
                .is_some_and(|v| v.to_string().to_lowercase().contains(q))
        })
}

struct Round {
    rows: Vec<Value>,
    scanned: usize,
    capped: bool,
}

/// Share a bounded budget between states, then interleave each state’s
/// matches. Exhausted states give up their share to the next round.
async fn across(
    e: &Entry,
    statuses: &[&str],
    max: usize,
    limit: usize,
    first: Option<Value>,
    select: impl Fn(&Value, &str) -> Option<Value>,
) -> Result<Round> {
    let mut seen = HashSet::new();
    let mut rows = Vec::new();
    if let Some(job) = first {
        seen.insert(job["job"]["id"].clone());
        rows.push(job);
    }
    let mut active: Vec<_> = statuses.iter().map(|s| (*s, 0)).collect();
    let mut scanned = 0;
    while scanned < max && rows.len() < limit && !active.is_empty() {
        let mut remaining = Vec::new();
        let mut matches = Vec::new();
        let count = active.len();
        for (index, (status, start)) in active.into_iter().enumerate() {
            if scanned >= max {
                remaining.push((status, start));
                continue;
            }
            let size = ((max - scanned) / (count - index)).clamp(1, 100);
            let jobs = page(e, status, start, size).await?;
            scanned += jobs.len();
            if jobs.len() == size {
                remaining.push((status, start + size));
            }
            let mut group = Vec::new();
            for job in jobs {
                if !seen.contains(&job["id"])
                    && let Some(result) = select(&job, status)
                {
                    seen.insert(job["id"].clone());
                    group.push(result);
                }
            }
            if !group.is_empty() {
                matches.push(group.into_iter());
            }
        }
        loop {
            let before = rows.len();
            for group in &mut matches {
                if let Some(row) = group.next() {
                    rows.push(row);
                }
                if rows.len() == limit {
                    break;
                }
            }
            if rows.len() >= limit || before == rows.len() {
                break;
            }
        }
        active = remaining;
    }
    Ok(Round {
        rows,
        scanned,
        capped: scanned >= max && !active.is_empty(),
    })
}

pub(super) async fn group(e: &Entry, group: &str, max: usize) -> Result<list::Scan> {
    let order = [
        "waiting",
        "waiting-children",
        "active",
        "completed",
        "failed",
        "delayed",
        "paused",
        "prioritized",
    ];
    let scan = across(e, &order, max, usize::MAX, None, |job, _| {
        (job["groupId"] == group).then(|| job.clone())
    })
    .await?;
    Ok(list::Scan {
        jobs: scan.rows,
        scanned: scan.scanned,
        capped: scan.capped,
    })
}

async fn lookup(
    d: &Dashboard,
    e: &Entry,
    query: &str,
    states: Option<&[&str]>,
    limit: usize,
    max: usize,
) -> Result<Round> {
    let lowered = query.to_lowercase();
    let selected = states.unwrap_or(&STATUSES);
    let mut first = None;
    if !d.hide_job_ids()
        && let Some(raw) = read(e, query).await?
    {
        let state = status(e, query).await?;
        if state.map_or(states.is_none(), |s| selected.contains(&s)) {
            let job = d.present_job(raw);
            if matches(&job, &lowered, true) {
                first = Some(json!({"job":job,"status":state}));
            }
        }
    }
    across(e, selected, max, limit, first, |raw, state| {
        let job = d.present_job(raw.clone());
        matches(&job, &lowered, true).then(|| json!({"job":job,"status":state}))
    })
    .await
}

pub(super) async fn search(d: &Dashboard, e: &Entry, input: &Value) -> Result<Value> {
    let q = query(input)?;
    let max = budget(d, input, "maxScanned", 500)?;
    let limit = integer(input, "limit", 1, 50, Some(25))? as usize;
    let states = if let Some(states) = input.get("statuses") {
        let states = states
            .as_array()
            .filter(|s| s.len() <= 8)
            .ok_or_else(|| invalid("statuses"))?;
        let mut selected = Vec::new();
        for state in states {
            let state = state
                .as_str()
                .filter(|s| STATUSES.contains(s))
                .ok_or_else(|| invalid("statuses"))?;
            if !selected.contains(&state) {
                selected.push(state);
            }
        }
        Some(selected)
    } else {
        None
    };
    let round = lookup(d, e, q, states.as_deref(), limit, max).await?;
    let full = round.rows.len() >= limit;
    Ok(
        json!({"results":round.rows,"scanned":round.scanned,"partial":round.capped||full,"scanLimitReached":round.capped,"resultLimitReached":full}),
    )
}

pub(super) async fn find(d: &Dashboard, input: &Value) -> Result<Value> {
    if d.hide_job_ids() {
        return Err(Error::forbidden(
            "Finding jobs is disabled when job identifiers are redacted",
        ));
    }
    let q = query(input)?;
    let limit = integer(input, "limit", 1, 50, Some(20))? as usize;
    let budget = d.max_scanned.clamp(25, 5000);
    let entries: Vec<_> = d.entries().collect();
    let n = entries.len().max(1);
    let mut scanned = 0;
    let mut partial = false;
    let mut ranked = Vec::new();
    for (index, batch) in entries.chunks(4).enumerate() {
        let searches = batch.iter().enumerate().map(|(i, e)| {
            let max = budget / n + usize::from(index * 4 + i < budget % n);
            lookup(d, e, q, None, limit, max)
        });
        let rounds = futures::future::try_join_all(searches).await?;
        for (e, r) in batch.iter().zip(rounds) {
            scanned += r.scanned;
            partial |= r.capped || r.rows.len() >= limit;
            for (rank, mut item) in r.rows.into_iter().enumerate() {
                item["queueName"] = json!(e.queue.name());
                item["queueDisplayName"] = json!(e.display_name);
                ranked.push((item["job"]["id"] != q, rank, item));
            }
        }
    }
    ranked.sort_by_key(|(other, rank, _)| (*other, *rank));
    partial |= ranked.len() > limit;
    let results: Vec<_> = ranked.into_iter().take(limit).map(|(_, _, v)| v).collect();
    Ok(json!({"results":results,"scanned":scanned,"partial":partial}))
}
