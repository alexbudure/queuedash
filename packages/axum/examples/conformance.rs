//! Loopback fixture for tests/compare.mjs. Requires the isolated test Redis.
use queuedash_axum::{
    Auth, Dashboard, Entry,
    bullmq::{Queue, QueueOptions, options::RedisConnectionOptions},
};
use serde_json::json;
use std::{env, sync::Arc};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let url = env::var("TEST_REDIS_URL")?;
    assert!(url.starts_with("redis://127.0.0.1:"));
    let mut app = axum::Router::new();
    let mut entries = vec![];
    for name in ["alpha", "child", "hidden"] {
        let options = QueueOptions::new().connection(RedisConnectionOptions::new().url(&url));
        let q = Queue::with_options(name, options).await?;
        let entry = Entry::new(Arc::new(q), format!("Test {name}"));
        entries.push(if env::var("BULLMQ_MAJOR").as_deref() == Ok("5") {
            entry.bullmq_v5()
        } else {
            entry
        });
    }
    for (base, auth) in [
        (
            "/admin/queues",
            Auth::session("test", "test:pass", Some("conformance-only"))?,
        ),
        ("/basic", Auth::basic("test", "test:pass")?),
        ("/private", Auth::public()),
    ] {
        let mut d = Dashboard::new(base, auth)?;
        for e in &entries {
            d = d.queue(e.clone())?
        }
        if base == "/private" {
            d = d
                .access(
                    json!({"default":"read-only","rules":[{"queues":["hidden"],"mode":"hidden"}]}),
                )?
                .privacy(json!({"redact":true,"expose":{"logs":false}}))?;
        }
        if let Ok(assets) = env::var("TEST_ASSETS") {
            d = d.asset_base_url(&assets)
        }
        app = app.merge(d.router());
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    println!("http://{}", listener.local_addr()?);
    axum::serve(listener, app).await?;
    Ok(())
}
