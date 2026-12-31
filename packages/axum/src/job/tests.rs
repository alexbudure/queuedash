use super::*;
use bullmq::{Queue, QueueOptions, options::RedisConnectionOptions};

#[test]
fn redis_hash_preserves_display_aliases_and_node_options() {
    let raw=Raw::from([
        ("name".into(),"send".into()),("timestamp".into(),"123".into()),
        ("data".into(),r#"{"subject":"News"}"#.into()),
        ("opts".into(),r#"{"fpof":true,"de":{"id":"unique"},"group":{"id":"acct"},"kl":8,"tm":"trace","omc":false}"#.into()),
        ("progress".into(),r#"{"progress":20}"#.into()),
        ("returnvalue".into(),"false".into()),
        ("pb".into(),"worker-1".into()),("stc".into(),"3".into()),
    ]);
    let name = |data: &Value| data["subject"].as_str().unwrap().to_owned();
    let job = project("7", &raw, Some(&name)).unwrap();
    assert_eq!(job["name"], "News");
    assert_eq!(job["rawName"], "send");
    assert_eq!(job["createdAt"], "1970-01-01T00:00:00.123Z");
    assert_eq!(job["progress"], json!({"progress":20}));
    assert_eq!(job["returnValue"], false);
    assert_eq!(job["groupId"], "acct");
    assert_eq!(job["processedBy"], "worker-1");
    assert_eq!(job["stalledCounter"], 3);
    assert_eq!(
        job["opts"],
        json!({"attempts":0,"failParentOnFailure":true,"deduplication":{"id":"unique"},"group":{"id":"acct"},"keepLogs":8,"telemetry":{"metadata":"trace","omitContext":false}})
    );
    assert!(project("meta", &Raw::new(), None).is_none());
}

#[test]
fn inclusive_ranges_select_the_clock_for_each_state() {
    let range = list::Range::new(&json!({"from":10,"fromOffset":-60,"toOffset":-40}), 100).unwrap();
    let job = json!({"createdAt":date(10),"processedAt":date(30),"finishedAt":date(40),"opts":{"delay":20},"runAt":date(60)});
    assert!(range.includes(&job, "completed"));
    assert!(range.includes(&job, "delayed"));
    assert!(!range.includes(&job, "waiting"));
    assert!(list::Range::new(&json!({"fromOffset":366*86_400_000_i64+1}), 100).is_err());
}

#[test]
fn match_visible_values_and_payload_keys_only() {
    let job = json!({"id":"test","name":"Alpha","data":{"order":37},"returnValue":{"ok":true},"processedBy":"worker1","opts":{"unseen":1}});
    assert!(search::matches(&job, "alpha", false));
    assert!(!search::matches(&job, "order", false));
    assert!(search::matches(&job, "order", true));
    assert!(search::matches(&job, "ok", true));
    for query in ["name", "worker1", "unseen"] {
        assert!(!search::matches(&job, query, true));
    }
}

#[test]
fn bounded_snapshot_cache_replaces_oldest_and_expires() {
    let cache = list::Timed::<u8, 2, 60>::default();
    cache.save("alpha".into(), 1);
    cache.save("beta".into(), 2);
    cache.save("alpha".into(), 3);
    cache.save("gamma".into(), 4);
    assert!(cache.load("beta").is_none());
    assert_eq!(*cache.load("alpha").unwrap(), 3);
    let expired = list::Timed::<u8, 1, 0>::default();
    expired.save("one".into(), 1);
    assert!(expired.load("one").is_none());
}

async fn dashboard() -> Result<Dashboard> {
    let redis =
        RedisConnectionOptions::new().url(std::env::var("TEST_REDIS_URL").expect("TEST_REDIS_URL"));
    let prefix = format!("qd-jobs-{}", uuid::Uuid::new_v4());
    let q =
        Queue::with_options("mail", QueueOptions::new().connection(redis).prefix(prefix)).await?;
    Dashboard::new("/q", crate::Auth::public())?.queue(Entry::new(q, "Mail queue"))
}

#[tokio::test]
#[ignore = "requires a disposable TEST_REDIS_URL"]
async fn paged_matches_keep_their_order_and_actions_reread_state() -> Result<()> {
    let d = dashboard().await?;
    let queue = &d.entries[0].queue;
    for id in ["one", "two", "three"] {
        queue.add("send", json!({"id":id})).job_id(id).await?;
    }
    let mut filter = json!({"queueName":"mail","status":"waiting","limit":1,"query":"send"});
    let first = call(&d, "list", &filter).await?;
    assert_eq!(first["totalCount"], 3);
    assert_eq!(first["jobs"][0]["id"], "three");
    queue.add("send", json!({})).job_id("four").await?;
    filter["cursor"] = first["nextCursor"].clone();
    let next = call(&d, "list", &filter).await?;
    assert_eq!(next["jobs"][0]["id"], "two");
    let removed = call(
        &d,
        "bulkRemove",
        &json!({"queueName":"mail","jobIds":["two","two","missing","meta"]}),
    )
    .await?;
    assert_eq!(removed, json!({"succeeded":1,"failed":2}));
    let skipped = call(&d, "list", &filter).await?;
    assert_eq!(skipped["jobs"], json!([]));
    assert_eq!(skipped["totalCount"], 3);
    let row = json!({"queueName":"mail","jobId":"three"});
    assert_eq!(call(&d, "byId", &row).await?["status"], "waiting");
    assert_eq!(call(&d, "promote", &row).await.unwrap_err().status, 400);
    assert_eq!(call(&d, "discard", &row).await.unwrap_err().status, 400);
    assert_eq!(
        call(&d, "byId", &json!({"queueName":"mail","jobId":"wait"})).await?,
        Value::Null
    );
    queue.obliterate(true, 100).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable TEST_REDIS_URL"]
async fn hidden_values_are_not_searchable_or_actionable() -> Result<()> {
    let d = dashboard().await?;
    let q = &d.entries[0].queue;
    q.add("send", json!({"password":"needle"}))
        .job_id("one")
        .await?;
    let redacted = d.clone().privacy(json!({"redact":true}))?;
    let query = json!({"queueName":"mail","query":"needle","status":"waiting"});
    let item = json!({"queueName":"mail","jobId":"one","data":{"edited":true}});
    for op in ["find", "search"] {
        assert_eq!(call(&redacted, op, &query).await?["results"], json!([]));
        assert_eq!(
            call(&d, op, &query).await?["results"][0]["job"]["id"],
            "one"
        );
    }
    assert_eq!(
        call(&redacted, "bulkRemoveByFilter", &query).await?["matched"],
        0
    );
    assert_eq!(
        call(&redacted, "updateData", &item)
            .await
            .unwrap_err()
            .status,
        400
    );
    assert_eq!(call(&d, "byId", &item).await?["data"]["password"], "needle");
    let read_only = d.clone().access(json!({"default":"read-only"}))?;
    assert_eq!(
        call(&read_only, "remove", &item).await.unwrap_err().status,
        403
    );
    assert_eq!(call(&d, "updateData", &item).await?["data"]["edited"], true);
    q.obliterate(true, 100).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable TEST_REDIS_URL"]
async fn delayed_jobs_move_under_driver_locks_and_reruns_have_fresh_ids() -> Result<()> {
    let d = dashboard().await?;
    let q = &d.entries[0].queue;
    q.add("send", json!({"payload":"original"}))
        .job_id("later")
        .delay(std::time::Duration::from_secs(90))
        .attempts(3)
        .await?;
    let at = Utc::now().timestamp_millis() + 120_000;
    let input = json!({"queueName":"mail","jobId":"later","runAt":at});
    let moved = call(&d, "changeDelay", &input).await?;
    let due = millis(&moved, "runAt").unwrap();
    assert!((due - at).abs() < 2000);
    let filter = json!({"queueName":"mail","status":"delayed","from":due,"to":due,"limit":20});
    assert_eq!(call(&d, "list", &filter).await?["totalCount"], 1);
    let fresh = call(&d, "rerun", &input).await?;
    assert_ne!(fresh["id"], "later");
    assert!(fresh.get("stacktrace").is_none());
    assert_eq!(fresh["opts"], json!({"attempts":3}));
    assert_eq!(fresh["data"], json!({"payload":"original"}));
    let change = json!({"queueName":"mail","jobId":fresh["id"],"priority":3});
    assert_eq!(call(&d, "changePriority", &change).await?["priority"], 3);
    let action = call(&d, "bulkPromoteByFilter", &filter).await?;
    assert_eq!(
        action,
        json!({"matched":1,"succeeded":1,"failed":0,"scanned":1,"partial":false,"scanLimitReached":false})
    );
    assert_eq!(call(&d, "byId", &input).await?["status"], "waiting");
    assert_eq!(
        call(&d, "removeDeduplication", &input).await?,
        json!({"released":false})
    );
    q.obliterate(true, 100).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable TEST_REDIS_URL"]
async fn failure_signatures_filter_the_same_rows_as_bulk_retries() -> Result<()> {
    let d = dashboard().await?;
    let q = &d.entries[0].queue;
    let now = Utc::now().timestamp_millis() - 10_000;
    // Seed the outcome atomically without starting a worker or racing a poll.
    let mut pipe = redis::pipe();
    pipe.atomic();
    for (id, reason, delta) in [
        ("one", "Order 1001 not found", 1),
        ("two", "Order 1002 not found", 2),
        ("other", "Unavailable", 3),
    ] {
        pipe.cmd("HSET")
            .arg(q.keys().job_key(id))
            .arg("name")
            .arg("send")
            .arg("timestamp")
            .arg(now)
            .arg("finishedOn")
            .arg(now + delta)
            .arg("failedReason")
            .arg(reason)
            .ignore();
        pipe.cmd("ZADD")
            .arg(q.keys().failed())
            .arg(now + delta)
            .arg(id)
            .ignore();
    }
    q.connection().pipe::<()>(&pipe).await?;
    let request = json!({"queueName":"mail","jobId":"one"});
    let failed = call(&d, "byId", &request).await?;
    let fingerprint = failed["errorFingerprint"].clone();
    let report = call(&d, "errorGroups", &request).await?;
    assert_eq!(report["failedInRange"], 3);
    assert_eq!(report["groups"][0]["count"], 2);
    assert_eq!(report["groups"][0]["fingerprint"], fingerprint);
    let range = json!({"queueName":"mail","status":"failed","limit":1,"from":now+1,"to":now+2});
    let page = call(&d, "list", &range).await?;
    assert_eq!(page["totalCount"], 2);
    assert_eq!(page["jobs"][0]["id"], "two");
    assert!(page.get("searchMeta").is_none());
    let group = json!({"queueName":"mail","status":"failed","limit":2,"error":fingerprint});
    let matching = call(&d, "list", &group).await?;
    assert_eq!(matching["totalCount"], 2);
    assert_eq!(matching["errorGroup"]["fingerprint"], fingerprint);
    let report = call(&d, "bulkRetryByFilter", &group).await?;
    assert_eq!(report["total"], 2);
    assert_eq!(report["succeeded"], 2);
    assert_eq!(call(&d, "byId", &request).await?["status"], "waiting");
    assert_eq!(q.get_failed_count().await?, 1);
    q.obliterate(true, 100).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable TEST_REDIS_URL"]
async fn manual_add_and_rerun_preserve_limits_and_jitter_in_redis() -> Result<()> {
    let mut d = dashboard().await?;
    d.entries[0].default_job_options = json!({"attempts":3,"keepLogs":1});
    let e = &d.entries[0];
    let q = &e.queue;
    let data = json!({"message":"ok"});
    for (priority, delay, state) in [
        (0, 0, "waiting"),
        (2, 0, "prioritized"),
        (1, 60000, "delayed"),
    ] {
        let opts = json!({
            "delay":delay,"priority":priority,"lifo":false,
            "backoff":{"type":"fixed","delay":1000,"jitter":0.25},
            "keepLogs":8,"sizeLimit":512,"stackTraceLimit":2
        });
        crate::queue::call(
            &d,
            "addJob",
            &json!({"queueName":"mail","name":"send","data":data,"opts":opts}),
        )
        .await?;
        let id: String = q
            .connection()
            .cmd(redis::cmd("GET").arg(q.keys().id()))
            .await?;
        let mut expected = opts;
        expected["attempts"] = json!(3);
        let input = json!({"queueName":"mail","jobId":id});
        let first = call(&d, "byId", &input).await?;
        assert_eq!(first["opts"], expected);
        assert_eq!(first["status"], state);
        let next = call(&d, "rerun", &input).await?;
        expected.as_object_mut().unwrap().remove("delay");
        assert_eq!(next["opts"], expected);
        assert_ne!(next["id"], id);
        let stored = read(e, next["id"].as_str().unwrap()).await?.unwrap();
        assert_eq!(stored["opts"], expected);
    }
    for opts in [
        json!({"sizeLimit":1}),
        json!({"priority":2097153}),
        json!({"backoff":{"type":"fixed","delay":100,"jitter":2}}),
    ] {
        assert!(enqueue(e, "send", &data, &opts).await.is_err());
    }
    assert_eq!(
        q.connection()
            .cmd::<u64>(redis::cmd("GET").arg(q.keys().id()))
            .await?,
        6
    );
    q.obliterate(true, 100).await?;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable TEST_REDIS_URL"]
async fn v5_pause_routes_adds_retries_promotions_and_priority_changes_atomically() -> Result<()> {
    let mut d = dashboard().await?;
    assert!(!d.entries[0].bullmq_v5);
    d.entries[0] = d.entries[0].clone().bullmq_v5();
    let e = &d.entries[0];
    let q = &e.queue;
    let queue = json!({"queueName":"mail"});
    let pending = json!({"queueName":"mail","jobId":"pending"});
    let delayed = json!({"queueName":"mail","jobId":"job-delayed"});
    let failed = json!({"queueName":"mail","jobId":"job-failed"});
    q.add("send", json!({})).job_id("pending").await?;
    q.add("later", json!({}))
        .delay(std::time::Duration::from_secs(60))
        .job_id("job-delayed")
        .await?;
    let now = Utc::now().timestamp_millis();
    q.connection()
        .pipe::<()>(
            redis::pipe()
                .atomic()
                .cmd("HSET")
                .arg(q.keys().job_key("job-failed"))
                .arg("name")
                .arg("retry")
                .arg("timestamp")
                .arg(now)
                .arg("failedReason")
                .arg("oops")
                .arg("finishedOn")
                .arg(now)
                .ignore()
                .cmd("ZADD")
                .arg(q.keys().failed())
                .arg(now)
                .arg("job-failed")
                .ignore(),
        )
        .await?;
    crate::queue::call(&d, "pauseAll", &json!({})).await?;
    assert!(q.is_paused().await?);
    assert_eq!(q.get_job_counts().await?.paused, 1);
    assert_eq!(call(&d, "byId", &pending).await?["status"], "waiting");
    let waiting = json!({"queueName":"mail","status":"waiting","limit":10});
    assert_eq!(
        call(&d, "list", &waiting).await?["jobs"][0]["id"],
        "pending"
    );
    crate::queue::call(
        &d,
        "addJob",
        &json!({"queueName":"mail","data":{},"name":"manual"}),
    )
    .await?;
    call(&d, "rerun", &pending).await?;
    call(&d, "promote", &delayed).await?;
    call(&d, "retry", &failed).await?;
    let counts = q.get_job_counts().await?;
    assert_eq!((counts.waiting, counts.paused), (0, 5));
    for priority in [3, 0] {
        call(
            &d,
            "changePriority",
            &json!({"queueName":"mail","jobId":"pending","priority":priority}),
        )
        .await?;
        let counts = q.get_job_counts().await?;
        assert_eq!(counts.waiting, 0);
        assert_eq!(counts.prioritized, u64::from(priority != 0));
        assert_eq!(counts.paused + counts.prioritized, 5);
    }
    crate::queue::call(&d, "resume", &queue).await?;
    let counts = q.get_job_counts().await?;
    assert_eq!((counts.waiting, counts.paused), (5, 0));
    crate::queue::call(&d, "pause", &queue).await?;
    // Simulate a producer still on v6. A blind RENAME would lose its job.
    q.add("other", json!({})).await?;
    assert!(
        crate::queue::call(&d, "resumeAll", &json!({}))
            .await
            .is_err()
    );
    let counts = q.get_job_counts().await?;
    assert_eq!((counts.waiting, counts.paused), (1, 5));
    q.resume().await?;
    assert_eq!(q.get_job_counts().await?.waiting, 6);
    q.obliterate(true, 100).await?;
    Ok(())
}
