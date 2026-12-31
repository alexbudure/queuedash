//! BullMQ 1.5.9's pack_job_opts discards log/stack limits, sizeLimit, jitter
//! and explicit zero or false flags. Use the matching upstream enqueue script
//! when needed. A second HSET would race with workers, removal and auto-cleanup.
//! The Lua sources are from BullMQ (MIT, see LICENSE-BullMQ and vendor.mjs).
use super::*;
use crate::queue;
use bullmq::{Job, JobOptions};

fn needs_script(opts: &Value) -> bool {
    opts.get("keepLogs").is_some()
        || opts.get("stackTraceLimit").is_some()
        || opts.get("sizeLimit").is_some()
        || opts["priority"] == 0
        || opts["delay"] == 0
        || opts["lifo"] == false
        || opts["backoff"].is_object()
}

fn pack(value: &Value) -> Result<Vec<u8>> {
    rmp_serde::to_vec_named(value).map_err(|_| invalid("job options"))
}

async fn scripted(e: &Entry, job: &Job, mut opts: Value) -> Result<String> {
    let k = e.queue.keys();
    let (lua, keys) = if job.delay() > 0 {
        (
            include_str!("addDelayedJob.lua"),
            vec![
                k.marker(),
                k.meta(),
                k.id(),
                k.delayed(),
                k.completed(),
                k.events(),
            ],
        )
    } else if job.priority() > 0 {
        (
            include_str!("addPrioritizedJob.lua"),
            vec![
                k.marker(),
                k.meta(),
                k.id(),
                k.prioritized(),
                k.delayed(),
                k.completed(),
                k.active(),
                k.events(),
                k.pc(),
            ],
        )
    } else {
        (
            if e.bullmq_v5 {
                include_str!("v5/addStandardJob.lua")
            } else {
                include_str!("addStandardJob.lua")
            },
            vec![
                k.wait(),
                k.paused(),
                k.meta(),
                k.id(),
                k.completed(),
                k.delayed(),
                k.active(),
                k.events(),
                k.marker(),
            ],
        )
    };
    if let Some(map) = opts.as_object_mut()
        && let Some(keep) = map.remove("keepLogs")
    {
        map.insert("kl".into(), keep);
    }
    // Manual jobs have no custom id, parent, repeat or deduplication keys.
    let args = json!([k.key_prefix(), "", job.name(), job.timestamp()]);
    let id: String = e
        .queue
        .connection()
        .cmd(
            redis::cmd("EVAL")
                .arg(lua)
                .arg(keys.len())
                .arg(keys)
                .arg(pack(&args)?)
                .arg(job.data().to_string())
                .arg(pack(&opts)?),
        )
        .await?;
    if id.starts_with('-') {
        return Err(Error::internal("Could not add job"));
    }
    Ok(id)
}

fn validate(opts: &Value, typed: &JobOptions, data: &Value) -> Result<()> {
    if typed.priority.is_some_and(|p| p > 2_097_152) {
        return Err(invalid("priority"));
    }
    if opts["backoff"]["jitter"]
        .as_f64()
        .is_some_and(|j| !(0.0..=1.0).contains(&j))
    {
        return Err(invalid("backoff jitter"));
    }
    if typed
        .size_limit
        .is_some_and(|n| n > 0 && data.to_string().len() > n)
    {
        return Err(Error::bad("Job data exceeds sizeLimit"));
    }
    Ok(())
}

pub(crate) async fn enqueue(
    e: &Entry,
    name: &str,
    data: &Value,
    requested: &Value,
) -> Result<Value> {
    let mut opts = e.default_job_options.clone();
    let object = requested
        .as_object()
        .ok_or_else(|| Error::bad("Job options must be an object"))?;
    opts.as_object_mut()
        .ok_or_else(|| invalid("default options"))?
        .extend(object.clone());
    let typed = queue::options(&opts)?;
    validate(&opts, &typed, data)?;
    // A v5 standard job must select :wait or :paused in the same Redis
    // operation that enqueues it. Delayed and prioritized jobs use sorted sets.
    let use_script = needs_script(&opts)
        || (e.bullmq_v5 && typed.delay.unwrap_or(0) == 0 && typed.priority.unwrap_or(0) == 0);
    let (id, job) = if use_script {
        let job = Job::new(name, data.clone(), Some(typed));
        let id = scripted(e, &job, options(opts.clone())).await?;
        (id, job)
    } else {
        let job = e.queue.add(name, data).options(typed).await?;
        (job.id().to_owned(), job)
    };
    // Both npm majors omit the unread stack on a newly enqueued job. Build the
    // result from the local object before a worker can claim or delete the job.
    let raw = job.to_redis_hash().into_iter().collect();
    let mut added = project(&id, &raw, e.job_name.as_deref())
        .ok_or_else(|| Error::internal("Could not format job"))?;
    if let Some(map) = added.as_object_mut() {
        map.remove("stacktrace");
    }
    if use_script {
        added["opts"] = options(opts);
    }
    Ok(added)
}
