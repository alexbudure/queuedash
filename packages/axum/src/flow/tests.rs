use super::*;
#[test]
fn parent_flags_determine_failure_handling() {
    assert!(parent_ref("{}").is_none());
    let mut parent = json!({"id":"42","queueKey":"bull:cart"});
    let reference = parent_ref(&parent.to_string()).unwrap();
    assert_eq!(reference.key, "bull:cart:42");
    assert!(!reference.handled);
    for flag in ["rdof", "idof", "cpof", "fpof"] {
        parent[flag] = json!(true);
        assert!(parent_ref(&parent.to_string()).unwrap().handled);
        parent[flag] = json!(false);
    }
}

#[test]
fn child_limits_match_ui_bounds() {
    for count in [json!(0), json!(-1), json!(1.5), json!(1001), json!("20")] {
        assert!(validate_limits(&json!({"childLimits":{"a:1":count}})).is_err());
    }
    assert!(validate_limits(&json!({"childLimits":{"a:1":1,"a:2":1000}})).is_ok());
    assert!(validate_limits(&json!({"childLimits":{("🎒".repeat(257)):1}})).is_err());
}

#[tokio::test]
#[ignore = "requires a disposable TEST_REDIS_URL"]
async fn a_flow_hides_unregistered_and_restricted_queues_before_reading() -> Result<()> {
    use bullmq::{
        FlowJob, FlowProducer, FlowProducerOptions, Queue, QueueOptions,
        options::RedisConnectionOptions,
    };
    let redis =
        RedisConnectionOptions::new().url(std::env::var("TEST_REDIS_URL").expect("TEST_REDIS_URL"));
    let prefix = format!("qd-flow-{}", uuid::Uuid::new_v4());
    let producer = FlowProducer::with_options(
        FlowProducerOptions::new()
            .connection(redis.clone())
            .prefix(&prefix),
    )
    .await?;
    let mut d = Dashboard::new("/q", crate::Auth::public())?;
    for name in ["orders", "mail", "hidden"] {
        let queue = Queue::with_options(
            name,
            QueueOptions::new()
                .connection(redis.clone())
                .prefix(&prefix),
        )
        .await?;
        d = d.queue(Entry::new(queue, name))?;
    }
    let flow = producer
        .add(
            FlowJob::new("finish", "orders", json!({}))?
                .add_child(
                    FlowJob::new("notification", "mail", json!({"password":"data"}))?
                        .add_child(FlowJob::new("render", "mail", json!({}))?),
                )
                .add_child(FlowJob::new("credit-check", "hidden", json!({}))?),
        )
        .await?;
    let leaf = &flow.children.as_ref().unwrap()[0]
        .children
        .as_ref()
        .unwrap()[0];
    let input = json!({"queueName":"mail","jobId":leaf.job.id()});
    let links = call(&d, "links", &input).await?;
    assert_eq!(links["parent"]["name"], "notification");
    assert_eq!(links["parent"]["status"], "waiting-children");
    let internal_key = json!({"queueName":"mail","jobId":"wait"});
    assert!(call(&d, "links", &internal_key).await?.is_null());
    assert_eq!(
        call(&d, "tree", &internal_key).await.unwrap_err().status,
        404
    );
    let policy = d
        .clone()
        .access(json!({"rules":[{"queues":["hidden"],"mode":"hidden"}]}))?;
    let tree = call(&policy, "tree", &input).await?;
    assert_eq!(tree["root"]["name"], "finish");
    assert_eq!(tree["root"]["hiddenChildren"], 1);
    assert_eq!(tree["root"]["childCount"], 2);
    assert_eq!(
        tree["root"]["children"][0]["children"][0]["status"],
        "waiting"
    );
    assert!(!tree.to_string().contains("credit-check"));
    assert!(!tree.to_string().contains("password"));
    let mut limited = input.clone();
    limited["childLimits"] = json!({(format!("orders:{}",flow.job.id())):1});
    let tree = call(&d, "tree", &limited).await?;
    assert_eq!(tree["root"]["unloadedChildren"], 1);
    assert_eq!(tree["truncated"], false);
    let masked = d.clone().privacy(json!({"redact":{"keys":["id"]}}))?;
    for method in ["links", "tree"] {
        assert_eq!(call(&masked, method, &input).await.unwrap_err().status, 403);
    }
    // Simulate a failed child still in its parent's pending set.
    let queue = &d.find("mail")?.queue;
    let mut pipe = redis::pipe();
    let key = queue.keys().job_key(leaf.job.id());
    pipe.atomic()
        .cmd("LREM")
        .arg(queue.keys().wait())
        .arg(0)
        .arg(leaf.job.id())
        .ignore()
        .cmd("ZADD")
        .arg(queue.keys().failed())
        .arg(1)
        .arg(leaf.job.id())
        .ignore()
        .cmd("HSET")
        .arg(&key)
        .arg("failedReason")
        .arg("bad input\ndetails")
        .ignore();
    let _: () = queue.connection().pipe(&pipe).await?;
    let links = call(&d, "links", &input).await?;
    assert_eq!(links["blocksParent"], true);
    assert_eq!(links["job"]["failedReason"], "bad input");
    let tree = call(&policy, "tree", &input).await?;
    assert_eq!(
        tree["root"]["children"][0]["children"][0]["blocksParent"],
        true
    );
    let _: i64 = queue.connection().cmd(redis::cmd("DEL").arg(key)).await?;
    let tree = call(
        &policy,
        "tree",
        &json!({"queueName":"orders","jobId":flow.job.id()}),
    )
    .await?;
    assert_eq!(
        tree["root"]["children"][0]["children"][0]["status"],
        "removed"
    );
    let gone = json!({"queueName":"mail","jobId":"removed"});
    assert!(call(&d, "links", &gone).await?.is_null());
    assert_eq!(call(&d, "tree", &gone).await.unwrap_err().status, 404);
    for e in d.entries() {
        e.queue.obliterate(true, 100).await?;
    }
    Ok(())
}
