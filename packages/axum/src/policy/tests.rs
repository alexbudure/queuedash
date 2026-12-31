use super::*;
use crate::Auth;

fn dashboard(privacy: Value) -> Dashboard {
    let mut d = Dashboard::new("/q", Auth::public()).unwrap();
    d.privacy = privacy;
    d
}

#[test]
fn anchored_policy_globs_and_accumulated_denials() {
    for (pattern, name, matched) in [
        ("a.b", "axb", false),
        ("*x", "xx", true),
        ("a*b*b", "ab", false),
        ("a*b*b", "abb", true),
        ("order.*", "order.X", true),
        ("order.*", "order.", true),
        ("a+?", "aa", false),
        ("*", "日本", true),
    ] {
        assert_eq!(matches_queue(name, pattern), matched);
    }
    let access = json!({"default":"hidden","rules":[
        {"queues":["ops.*"],"mode":"read-only","deny":["queue.empty"]},
        {"queues":["ops.in*"],"mode":"full","deny":["queue.pause"]}
    ]});
    let rules = Policy::resolve("ops.incoming", &access, &Value::Null);
    assert_eq!(rules.mode, "full");
    assert!(!rules.allows("queue.empty"));
    assert!(!rules.allows("queue.pause"));
    assert!(rules.allows("queue.resume"));
    assert_eq!(
        rules.json()["deniedActions"],
        json!(["queue.pause", "queue.empty"])
    );
    assert_eq!(
        Policy::resolve("ops.out", &access, &Value::Null).mode,
        "read-only"
    );
    assert_eq!(
        Policy::resolve("other", &access, &Value::Null).mode,
        "hidden"
    );
}

#[test]
fn guards_identifiers_and_references_without_breaking_row_keys() {
    let d = dashboard(json!({"redact":{"paths":["id","key","*.id"]}}));
    let parent = d.present_job(json!({"id":"parent-42","name":"parent-42","opts":{}}));
    let child = d.present_job(json!({"id":"child-42","name":"send","groupId":"customer",
        "deduplicationId":"secret-id","opts":{"group":{"id":"customer"},"parent":{"id":"parent-42"},
        "jobId":"child-42","repeat":{"jobId":"child-42","key":"child-42"}}}));
    assert_eq!(parent["name"], "[REDACTED]");
    assert_eq!(parent["id"], child["opts"]["parent"]["id"]);
    assert_ne!(parent["id"], child["id"]);
    assert_eq!(child["opts"]["jobId"], child["id"]);
    assert_eq!(child["opts"]["repeat"]["key"], child["id"]);
    assert!(child.get("deduplicationId").is_none());
    assert!(!child.to_string().contains("customer"));
    assert!(!child.to_string().contains("-42"));
    let access = Policy::resolve("a", &Value::Null, &d.privacy);
    assert!(!access.allows("job.retry"));
    assert!(!access.allows("scheduler.remove"));
    assert!(access.allows("job.add"));
    assert!(access.allows("queue.resume"));
}

#[test]
fn exposure_before_redaction() {
    let d = dashboard(
        json!({"expose":{"jobData":false,"returnValues":false,"schedulerData":false,"stacktraces":false}}),
    );
    let job = d.present_job(
        json!({"id":"id","opts":{"stacktraces":["private"],"attempts":3},
        "failedReason":"bad\r\nprivate","stacktrace":["private"],"data":{"raw":"private"},
        "returnValue":"private","progress":{"note":"private"}}),
    );
    assert_eq!(
        job,
        json!({"id":"id","opts":{"attempts":3},"failedReason":"bad","data":{}})
    );
    assert_eq!(
        d.present_job(json!({"id":"a","progress":42}))["progress"],
        42
    );
    let s = d.present_scheduler(
        json!({"key":"keep","template":{"name":"test","data":{"secret":1},"opts":{"attempts":1}}}),
    );
    assert_eq!(s, json!({"key":"keep","template":{"name":"test"}}));
}

#[test]
fn key_normalization_and_explicit_paths() {
    let d = dashboard(
        json!({"redact":{"includeDefaultKeys":false,"paths":["data.rows.*.token","stacktrace.0"],"keys":["userId"],"replacement":"***"}}),
    );
    let job=d.present_job(json!({"id":"token=important","name":"ok","stacktrace":["private","public"],
        "data":{"password":"ok","user_id":"private","rows":[{"token":"private","other":"public"}]}}));
    assert_eq!(job["id"], "token=important");
    assert_eq!(
        job["data"],
        json!({"password":"ok","user_id":"***","rows":[{"token":"***","other":"public"}]})
    );
    assert_eq!(job["stacktrace"], json!(["***", "public"]));
    assert_eq!(
        d.present_scheduler(json!({"key":"userId=opaque"}))["key"],
        "userId=opaque"
    );
}

#[test]
fn assignment_and_opaque_header_boundaries() {
    let d = dashboard(json!({"redact":true}));
    for (raw, expected) in [
        (
            "access_token=raw api-key:raw refresh.token='raw' headers.authorization=Bearer-raw\nvisible=value",
            "access_token=[REDACTED] api-key:[REDACTED] refresh.token=[REDACTED] headers.authorization=[REDACTED]\nvisible=value",
        ),
        ("Error: apiKey=abc", "Error: apiKey=[REDACTED]"),
        (
            "Authorization: Digest x=sensitive secret=foo\n other=sensitive\npublic=ok",
            "Authorization: [REDACTED]\npublic=ok",
        ),
        (
            "privateKey=-----BEGIN PRIVATE KEY-----\nSECRET\n-----END PRIVATE KEY-----\nvisible=yes",
            "privateKey=[REDACTED]\nvisible=yes",
        ),
        (
            "privateKey=-----BEGIN PRIVATE KEY-----\nSECRET",
            "privateKey=[REDACTED]",
        ),
        (
            "secret=this is all secret visible=value",
            "secret=[REDACTED] visible=value",
        ),
        ("token=(\"secret)leak\")", "token=[REDACTED]"),
        ("token=[(secret] leak)]", "token=[REDACTED]"),
        (
            "password=abc]def visible=yes",
            "password=[REDACTED] visible=yes",
        ),
        (
            "headers?.[\"authorization\"]=Bearer raw",
            "headers?.[\"authorization\"]=[REDACTED]",
        ),
        ("headers['token']=secret", "headers['token']=[REDACTED]"),
        (
            "login: password=correct horse battery staple",
            "login: password=[REDACTED]",
        ),
        ("token=Bearer \"complex value\"", "token=[REDACTED]"),
        ("\"token\": \"hunter2\"", "\"token\": [REDACTED]"),
        (
            r#"{"author\u0069zation":"Bearer secret", "visible":"yes""#,
            r#"{"author\u0069zation":[REDACTED]"#,
        ),
    ] {
        assert_eq!(d.redact_text(raw), expected, "{raw}");
    }
}

#[test]
fn encoded_and_embedded_json_are_redacted() {
    let d = dashboard(json!({"redact":true}));
    let input =
        json!({"token":"wrong","safe":"ok","nested":json!({"password":"wrong"}).to_string()})
            .to_string();
    let value: Value = serde_json::from_str(&d.redact_text(&input)).unwrap();
    assert_eq!(
        value,
        json!({"token":"[REDACTED]","safe":"ok","nested":json!({"password":"[REDACTED]"}).to_string()})
    );
    let mut escaped = input.clone();
    for _ in 0..8 {
        escaped = json!(escaped).to_string();
        assert!(
            !d.redact_text(&format!("response={escaped} suffix"))
                .contains("wrong")
        );
    }
    assert_eq!(d.redact_text(r#"request failed: {"headers":{"authorization":"Bearer x"},"apiKey":"x","visible":"yes"}"#),
        r#"request failed: {"headers":{"authorization":"[REDACTED]"},"apiKey":"[REDACTED]","visible":"yes"}"#);
    let malformed = "{".repeat(40_000);
    assert_eq!(d.redact_text(&malformed), malformed);
    let long_key = format!("{}password", "a.".repeat(2048));
    assert_eq!(
        d.redact_text(&format!("{long_key}=abc")),
        format!("{long_key}=[REDACTED]")
    );
}
