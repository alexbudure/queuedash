use super::*;

fn rerun_options(original: &Value) -> Value {
    // No scheduler, flow, deduplication or job identity belongs to a fresh run.
    let mut options = json!({});
    for key in [
        "attempts",
        "backoff",
        "keepLogs",
        "lifo",
        "priority",
        "removeOnComplete",
        "removeOnFail",
        "sizeLimit",
        "stackTraceLimit",
    ] {
        if let Some(value) = original.get(key) {
            options[key] = value.clone();
        }
    }
    options
}

async fn existing(e: &Entry, id: &str) -> Result<Value> {
    read(e, id)
        .await?
        .ok_or_else(|| Error::missing("Job not found"))
}

async fn change(e: &Entry, id: &str, action: &str, input: &Value) -> Result<()> {
    if action == "remove" {
        if !e.queue.remove(id).await? {
            return Err(Error::internal("Job is locked"));
        }
        return Ok(());
    }
    let mut job = e
        .queue
        .get_job(id)
        .await?
        .ok_or_else(|| Error::missing("Job not found"))?;
    match action {
        "promote" if e.bullmq_v5 => v5::promote(e, id).await?,
        "promote" => job.promote().await?,
        "changeDelay" => {
            let at = integer(input, "runAt", 0, SAFE_INTEGER, None)?;
            job.change_delay((at - Utc::now().timestamp_millis()).max(0) as u64)
                .await?;
        }
        "changePriority" => {
            let priority = integer(input, "priority", 0, 2_097_152, None)?;
            if e.bullmq_v5 {
                v5::change_priority(e, id, priority).await?;
            } else {
                job.change_priority(priority as u32, false).await?;
            }
        }
        "update" => {
            job.update_data(input["data"].clone()).await?;
        }
        "retry" => {}
        _ => return Err(invalid("action")),
    }
    if action == "retry" || (action == "update" && input["retry"] == true) {
        if e.bullmq_v5 {
            v5::retry(e, id, job.opts().lifo.unwrap_or(false)).await?;
        } else {
            job.retry("failed", None).await?;
        }
    }
    Ok(())
}

fn ids(input: &Value) -> Result<Vec<String>> {
    let items = input["jobIds"]
        .as_array()
        .filter(|a| a.len() <= 1000)
        .ok_or_else(|| invalid("jobIds"))?;
    let mut unique = HashSet::new();
    let mut ids = Vec::new();
    for item in items {
        let id = item.as_str().ok_or_else(|| invalid("jobIds"))?;
        if unique.insert(id) {
            ids.push(id.to_owned());
        }
    }
    Ok(ids)
}

async fn bulk(d: &Dashboard, e: &Entry, op: &str, input: &Value, action: &str) -> Result<Value> {
    let mut response = json!({});
    let ids = if matches!(op, "bulkRemove" | "bulkRetry") {
        ids(input)?
    } else {
        let max = budget(d, input, "maxScanned", 5000)?;
        let group = op == "bulkRemoveByGroup";
        let scan = if group {
            list::check_group(d, input)?;
            search::group(e, string(input, "groupId")?, max).await?
        } else {
            if action == "promote" && input["status"] != "delayed"
                || action == "retry" && input["status"] != "failed"
            {
                return Err(invalid("status"));
            }
            let filter = list::Filter::new(d, e, input, max).await?;
            filter.scan(d, e).await?
        };
        response =
            json!({"scanned":scan.scanned,"partial":scan.capped,"scanLimitReached":scan.capped});
        if !group {
            response["matched"] = json!(scan.jobs.len());
        }
        if group || action == "retry" {
            response["total"] = json!(scan.jobs.len());
        }
        scan.jobs
            .iter()
            .map(|r| string(r, "id").map(str::to_owned))
            .collect::<Result<Vec<_>>>()?
    };
    let mut succeeded = 0;
    for batch in ids.chunks(25) {
        let attempts = batch.iter().map(|id| async move {
            existing(e, id).await?;
            change(e, id, action, input).await
        });
        succeeded += futures::future::join_all(attempts)
            .await
            .into_iter()
            .filter(Result::is_ok)
            .count();
    }
    response["succeeded"] = json!(succeeded);
    response["failed"] = json!(ids.len() - succeeded);
    Ok(response)
}

pub(super) async fn mutation(d: &Dashboard, e: &Entry, op: &str, input: &Value) -> Result<Value> {
    let action = match op {
        "bulkPromoteByFilter" => "promote",
        "bulkRemove" | "bulkRemoveByFilter" | "bulkRemoveByGroup" => "remove",
        "bulkRetry" | "bulkRetryByFilter" => "retry",
        "updateData" => "update",
        "retry"
        | "discard"
        | "rerun"
        | "promote"
        | "remove"
        | "changeDelay"
        | "changePriority"
        | "removeDeduplication" => op,
        _ => return Err(Error::missing("Procedure not found")),
    };
    d.require(e, &format!("job.{action}"))?;
    if op.starts_with("bulk") {
        return bulk(d, e, op, input, action).await;
    }
    let id = string(input, "jobId")?;
    if op == "discard" {
        return Err(Error::bad("bullmq does not support discarding jobs"));
    }
    if op == "updateData" {
        if !input["data"].is_object() {
            return Err(invalid("data"));
        }
        if boolean(input, "retry", false)? {
            d.require(e, "job.retry")?;
        }
        if !d.expose("jobData") || d.redacts() {
            return Err(Error::bad(
                "Editing job data is disabled when job data is hidden or redacted",
            ));
        }
    }
    let before = existing(e, id).await?;
    match op {
        "rerun" => {
            let opts = rerun_options(&before["opts"]);
            let added = enqueue(e, string(&before, "rawName")?, &before["data"], &opts).await?;
            return Ok(d.present_job(added));
        }
        "promote" | "changeDelay" => {
            let state = status(e, id)
                .await?
                .ok_or_else(|| Error::bad("Could not verify that the job is delayed"))?;
            if state != "delayed" {
                let verb = if op == "promote" {
                    "promoted"
                } else {
                    "rescheduled"
                };
                return Err(Error::bad(format!(
                    "Only delayed jobs can be {verb}; job is currently {state}"
                )));
            }
        }
        "changePriority" => {
            let state = status(e, id)
                .await?
                .ok_or_else(|| Error::bad("Could not verify that the job hasn't started"))?;
            if !matches!(
                state,
                "waiting" | "prioritized" | "delayed" | "paused" | "waiting-children"
            ) {
                return Err(Error::bad(format!(
                    "Only jobs that haven't started can change priority; job is currently {state}"
                )));
            }
        }
        "removeDeduplication" => {
            let released = match before["deduplicationId"].as_str() {
                Some(key) => e.queue.remove_deduplication_key(key, id).await?,
                None => false,
            };
            return Ok(json!({"released":released}));
        }
        _ => {}
    }
    change(e, id, action, input).await?;
    if op == "remove" {
        return Ok(d.present_job(before));
    }
    let mut after = existing(e, id).await?;
    if op == "changeDelay" {
        due(e, std::slice::from_mut(&mut after)).await?;
    }
    Ok(d.present_job(after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_execution_options_survive_reruns() {
        let original = json!({"jobId":"fixed","priority":17,"parent":{"id":"p"},"delay":1000,"attempts":3,
            "repeat":{"every":10000},"deduplication":{"id":"one"},"removeOnComplete":true});
        assert_eq!(
            rerun_options(&original),
            json!({"priority":17,"attempts":3,"removeOnComplete":true})
        );
    }

    #[test]
    fn validate_entire_batch_and_deduplicate_before_dispatch() {
        assert_eq!(ids(&json!({"jobIds":["a","b","a"]})).unwrap(), ["a", "b"]);
        assert!(ids(&json!({"jobIds":["a",false]})).is_err());
        assert!(ids(&json!({"jobIds":vec!["a";1001]})).is_err());
    }
}
