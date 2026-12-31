use super::*;
use crate::Auth;
use bullmq::{Queue, QueueOptions, options::RedisConnectionOptions};
use sha2::{Digest, Sha256};

#[test]
fn interval_and_pattern_are_exclusive() {
    let input = json!({"jobName":"  send  ","data":{},"pattern":"  5 * * * *  ","tz":" UTC "});
    let (opts, template) = schedule(&input, true).unwrap();
    assert_eq!(template["name"], "send");
    assert_eq!(opts, json!({"pattern":"5 * * * *","tz":"UTC"}));
    for opts in [
        json!({}),
        json!({"pattern":"*/5 * * * *","every":15}),
        json!({"pattern":"  "}),
        json!({"every":-1}),
    ] {
        assert!(schedule(&json!({"template":template,"opts":opts}), false).is_err());
    }
}

#[test]
fn dates_and_nested_template_keys_are_checked() {
    assert_eq!(
        date(&json!("2026-01-01T12:34:56.789+02:00")).unwrap(),
        date(&json!("2026-01-01T10:34:56.789Z")).unwrap()
    );
    assert!(date(&json!("not a date")).is_err());
    let bad = json!({"template":{"data":{},"opts":{"backoff":[{"__proto__":{"x":1}}]}},"opts":{"every":30000}});
    assert!(schedule(&bad, false).is_err());
}

#[tokio::test]
#[ignore = "requires a disposable TEST_REDIS_URL"]
async fn scheduler_roundtrip_preserves_options_and_restricts_mutations() -> Result<()> {
    let name = format!("qd-scheduler-{}", Uuid::new_v4());
    let redis =
        RedisConnectionOptions::new().url(std::env::var("TEST_REDIS_URL").expect("TEST_REDIS_URL"));
    let queue = Queue::with_options(&name, QueueOptions::new().connection(redis)).await?;
    let d = Dashboard::new("/q", Auth::public())?.queue(Entry::new(queue, "Scheduled"))?;
    let e = d.find(&name)?;
    let base = json!({"queueName":name});
    let input = json!({"queueName":name,"jobName":"send","data":{"token":"secret"},"every":60_000});
    let (a, b) = tokio::try_join!(call(&d, "add", &input), call(&d, "add", &input))?;
    assert_eq!(a, b);
    let initial = call(&d, "list", &base).await?;
    assert_eq!(initial.as_array().unwrap().len(), 2);
    assert_ne!(initial[0]["key"], initial[1]["key"]);
    let key = initial[0]["key"].as_str().unwrap();
    assert!(Uuid::parse_str(key.strip_prefix("scheduler-").unwrap()).is_ok());
    let update = json!({"queueName":name,"key":key,
        "template":{"name":"later","data":{"phone":"123"},"opts":{"attempts":2,"lifo":true,"keepLogs":10,"stackTraceLimit":4,"telemetry":{"metadata":"trace","omitContext":false}}},
        "opts":{"pattern":"0 0 * * *","limit":5,"tz":"America/Toronto"}});
    call(&d, "update", &update).await?;
    let current = storage::current(e, key).await?.unwrap();
    assert_eq!(current["name"], "later");
    assert_eq!(current["template"]["opts"], update["template"]["opts"]);
    assert_eq!(current["template"]["data"], update["template"]["data"]);
    assert_eq!(current["tz"], "America/Toronto");
    assert_eq!(current["limit"], 5);
    let masked = d
        .clone()
        .privacy(json!({"expose":{"schedulerData":false}}))?;
    assert_eq!(
        call(&masked, "update", &update).await.unwrap_err().status,
        400
    );
    assert!(
        !call(&masked, "list", &base)
            .await?
            .to_string()
            .contains("secret")
    );
    let readonly = d.clone().access(json!({"default":"read-only"}))?;
    assert_eq!(
        call(&readonly, "add", &input).await.unwrap_err().status,
        403
    );
    let lockkey = e.queue.keys().job_key(&format!(
        "queuedash:scheduler-lock:{:x}",
        Sha256::digest(key.as_bytes())
    ));
    let before = lock::run(e, key, async {
        let held: bool = e
            .queue
            .connection()
            .cmd(redis::cmd("EXISTS").arg(&lockkey))
            .await?;
        assert!(held);
        storage::current(e, key).await
    })
    .await?;
    assert_eq!(before, Some(current));
    let held: bool = e
        .queue
        .connection()
        .cmd(redis::cmd("EXISTS").arg(&lockkey))
        .await?;
    assert!(!held);
    // Simulate an expired lease taken by a second dashboard. The original
    // owner must report the loss and leave the replacement token intact.
    let lost = lock::run(e, key, async {
        let _: () = e
            .queue
            .connection()
            .cmd(
                redis::cmd("SET")
                    .arg(&lockkey)
                    .arg("next")
                    .arg("PX")
                    .arg(30000),
            )
            .await?;
        Ok(())
    })
    .await
    .unwrap_err();
    assert_eq!(lost.message, "Lost the job scheduler mutation lock");
    let next: String = e
        .queue
        .connection()
        .cmd(redis::cmd("GET").arg(&lockkey))
        .await?;
    assert_eq!(next, "next");
    let _: i64 = e
        .queue
        .connection()
        .cmd(redis::cmd("DEL").arg(&lockkey))
        .await?;
    let removals =
        json!({"queueName":name,"jobSchedulerIds":[key,key,"unknown",initial[1]["key"]]});
    assert_eq!(
        call(&d, "bulkRemove", &removals)
            .await?
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(
        call(&d, "bulkRemove", &removals).await.unwrap_err().status,
        404
    );
    assert_eq!(call(&d, "update", &update).await.unwrap_err().status, 404);
    assert_eq!(call(&d, "list", &base).await?, json!([]));
    let legacy = "send:twice::UTC:0 * * * *";
    let _: i64 = e
        .queue
        .connection()
        .cmd(
            redis::cmd("ZADD")
                .arg(e.queue.keys().repeat())
                .arg(1234)
                .arg(legacy),
        )
        .await?;
    let mut change = update.clone();
    change["key"] = json!(legacy);
    assert_eq!(
        call(&d, "update", &change).await.unwrap_err().message,
        LEGACY
    );
    call(
        &d,
        "remove",
        &json!({"queueName":name,"jobSchedulerId":legacy}),
    )
    .await?;
    assert_eq!(call(&d, "list", &base).await?, json!([]));
    e.queue.obliterate(true, 100).await?;
    Ok(())
}
