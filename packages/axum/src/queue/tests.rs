use super::*;
use bullmq::MetricsMeta;

#[test]
fn pending_minute_and_idle_gap_are_counted() {
    let m = Metrics {
        meta: MetricsMeta {
            count: 35,
            prev_ts: 60_000,
            prev_count: 32,
        },
        data: vec![4, 5, 6],
        count: 3,
    };
    let stats = summarize(&m, 0, 3, 3, 0);
    assert_eq!(
        stats,
        json!({"data":[0,0,3],"previousCount":15,"count":3,"coveredMinutes":3,
            "meta":{"count":35,"prevTS":60000,"prevCount":32}})
    );
    assert_eq!(summarize(&m, 1, 4, 3, 0)["previousCount"], Value::Null);
    assert_eq!(summarize(&m, 5, 9, 3, 0)["coveredMinutes"], 1);
    assert_eq!(summarize(&m, 0, 3, 0, 0)["data"], json!([3, 4, 5]));
    assert_eq!(
        summarize(&Metrics::default(), 0, 3, 3, 0)["coveredMinutes"],
        0
    );
}

#[test]
fn window_and_option_validation_precede_driver_calls() {
    for v in [
        json!({"type":"other","start":0,"end":20}),
        json!({"type":"failed","start":5,"end":5}),
        json!({"type":"failed","start":0,"end":80641}),
    ] {
        assert!(metrics_window(&v).is_err());
    }
    assert!(metrics_window(&json!({"type":"completed","start":0,"end":80640})).is_ok());
    for v in [
        json!({"jobId":"wait"}),
        json!({"backoff":{"__proto__":{"jobId":"wait"}}}),
        json!({"priority":-1}),
        json!(null),
    ] {
        assert!(options(&v).is_err());
    }
    let opts =
        options(&json!({"backoff":1000,"attempts":2,"removeOnComplete":true,"delay":25})).unwrap();
    assert_eq!(opts.attempts, Some(2));
    assert_eq!(opts.delay, Some(25));
    assert!(matches!(
        opts.backoff,
        Some(bullmq::types::BackoffStrategy::Fixed(1000))
    ));
    assert!(bounded(&json!(0), MAX_LIMIT).is_err());
    assert!(bounded(&json!(MAX_DURATION + 1), MAX_DURATION).is_err());
}

#[test]
fn info_allows_missing_fields_and_acl_limited_servers() {
    let panel =
        info("# Server\r\nredis_version:7.2.1\r\nused_memory:125\r\ntotal_system_memory:500\r\n");
    assert_eq!(panel["maxClients"], 0);
    assert_eq!(panel["version"], "7.2.1");
    assert_eq!(panel["usedMemoryPercentage"], 0.25);
    assert!(panel.get("usedMemoryHuman").is_none());
}

#[tokio::test]
#[ignore = "requires isolated TEST_REDIS_URL"]
async fn discovered_queues_follow_the_same_policy_and_keep_their_state()
-> std::result::Result<(), Box<dyn std::error::Error>> {
    use crate::{Auth, Discovery};
    use bullmq::{QueueOptions, options::RedisConnectionOptions};
    use std::sync::Arc;
    let url = std::env::var("TEST_REDIS_URL")?;
    let client = redis::Client::open(url.as_str())?;
    let prefix = format!("qd-test-{}", rand::random::<u64>());
    let mut handles = HashMap::new();
    for name in ["hidden", "mail", "orders", "static", "unknown"] {
        let opts = QueueOptions::new()
            .prefix(&prefix)
            .connection(RedisConnectionOptions::new().url(&url));
        let handle = Queue::with_options(name, opts).await?;
        handles.insert(name, Entry::new(handle, format!("{name} queue")));
    }
    let approved = handles.clone();
    let scan = Discovery::new(client, move |name| {
        if name == "unknown" {
            None
        } else {
            approved.get(name).cloned()
        }
    })
    .prefix(prefix);
    let d = Arc::new(
        Dashboard::new("/q", Auth::public())?
            .queue(Entry::new(handles["static"].queue.clone(), "Pinned"))?
            .access(json!({"rules":[
                {"queues":["hidden"],"mode":"hidden"},
                {"queues":["orders"],"mode":"read-only"}
            ]}))?
            .discovery(scan),
    );
    let discovery = d.discovery.as_ref().unwrap();
    let ready = discovery.snapshot(&d).await;
    let status = settings(&ready);
    assert_eq!(status["discovery"]["discoveredCount"], 2);
    assert_eq!(status["discovery"]["healthy"], true);
    assert_eq!(
        status["access"]["rules"],
        json!([{"queues":["orders"],"mode":"read-only","deny":[]}])
    );
    let queues = call(&ready, "list", &Value::Null).await?;
    assert_eq!(queues.as_array().unwrap().len(), 3);
    assert_eq!(queues[0]["displayName"], "Pinned");
    assert_eq!(queues[1]["name"], "mail");
    assert_eq!(queues[1]["failedCount"], 0);
    assert_eq!(queues[2]["name"], "orders");

    let mail = json!({"queueName":"mail"});
    let mut worker = redis::Client::open(url.as_str())?
        .get_multiplexed_async_connection()
        .await?;
    redis::cmd("CLIENT")
        .arg("SETNAME")
        .arg(handles["mail"].queue.keys().client_name(":w:sender"))
        .query_async::<()>(&mut worker)
        .await?;
    let workers = call(&ready, "workers", &mail).await?;
    assert_eq!(workers.as_array().unwrap().len(), 1);
    let row = &workers[0];
    assert_eq!(row["name"], "sender");
    assert!(row["id"].is_string() && row["ageSeconds"].is_number());
    assert!(row.get("addr").is_none());
    assert_eq!(
        call(&ready, "workers", &json!({"queueName":"orders"})).await?,
        json!([])
    );
    drop(worker);

    assert!(
        call(&ready, "pause", &json!({"queueName":"orders"}))
            .await
            .is_err()
    );
    assert!(
        call(&ready, "pause", &json!({"queueName":"hidden"}))
            .await
            .is_err()
    );
    assert!(
        call(&ready, "byName", &json!({"queueName":"unknown"}))
            .await
            .is_err()
    );
    assert_eq!(call(&ready, "pauseAll", &Value::Null).await?, "ok");
    assert!(handles["static"].queue.is_paused().await?);
    assert!(handles["mail"].queue.is_paused().await?);
    assert!(!handles["hidden"].queue.is_paused().await?);
    assert!(!handles["orders"].queue.is_paused().await?);
    assert_eq!(call(&ready, "resumeAll", &Value::Null).await?, "ok");
    assert!(!handles["mail"].queue.is_paused().await?);

    let job =
        json!({"queueName":"mail","data":{"order":42},"name":"  deliver   ","opts":{"attempts":2}});
    call(&ready, "addJob", &job).await?;
    let row = call(&ready, "byName", &mail).await?;
    assert_eq!(row["counts"]["waiting"], 1);
    assert_eq!(row["counts"]["paused"], 0);
    assert_eq!(
        handles["mail"].queue.get_waiting(0, 1).await?[0].name(),
        "deliver"
    );
    assert!(
        call(
            &ready,
            "addJob",
            &json!({"queueName":"mail","data":{},"opts":{"jobId":"wait"}})
        )
        .await
        .is_err()
    );
    assert!(
        call(
            &ready,
            "clean",
            &json!({"queueName":"mail","status":"waiting-children"})
        )
        .await
        .is_err()
    );

    call(
        &ready,
        "setConcurrency",
        &json!({"queueName":"mail","concurrency":3}),
    )
    .await?;
    call(
        &ready,
        "setRateLimit",
        &json!({"queueName":"mail","limit":{"max":2,"duration":1000}}),
    )
    .await?;
    assert_eq!(
        call(&ready, "limits", &mail).await?,
        json!({"concurrency":3,"rateLimit":{"max":2,"duration":1000},"rateLimitedForMs":0})
    );
    handles["mail"].queue.rate_limit(5000).await?;
    assert!(
        call(&ready, "limits", &mail).await?["rateLimitedForMs"]
            .as_u64()
            .unwrap()
            > 0
    );
    call(&ready, "clearRateLimit", &mail).await?;
    call(
        &ready,
        "setRateLimit",
        &json!({"queueName":"mail","limit":null}),
    )
    .await?;
    call(
        &ready,
        "setConcurrency",
        &json!({"queueName":"mail","concurrency":null}),
    )
    .await?;
    assert_eq!(
        call(&ready, "limits", &mail).await?,
        json!({"concurrency":null,"rateLimit":null,"rateLimitedForMs":0})
    );
    assert_eq!(
        call(
            &ready,
            "metrics",
            &json!({"queueName":"mail","type":"failed","start":0,"end":2})
        )
        .await?["data"],
        json!([0, 0])
    );
    assert_eq!(call(&ready, "groups", &mail).await?, json!([]));
    assert_eq!(call(&ready, "workers", &mail).await?, json!([]));
    call(&ready, "empty", &mail).await?;
    assert_eq!(call(&ready, "byName", &mail).await?["counts"]["waiting"], 0);
    for e in handles.values() {
        e.queue.obliterate(true, 100).await?;
    }
    Ok(())
}
