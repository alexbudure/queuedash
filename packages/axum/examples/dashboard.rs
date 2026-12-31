//! Run with REDIS_URL, QUEUE_NAME, DASHBOARD_PASSWORD and SESSION_SECRET.
use queuedash_axum::{
    Auth, Dashboard, Entry,
    bullmq::{Queue, QueueOptions, options::RedisConnectionOptions},
};
use std::env;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let options =
        QueueOptions::new().connection(RedisConnectionOptions::new().url(env::var("REDIS_URL")?));
    let queue = Queue::with_options(&env::var("QUEUE_NAME")?, options).await?;
    let auth = Auth::session(
        "admin",
        &env::var("DASHBOARD_PASSWORD")?,
        Some(&env::var("SESSION_SECRET")?),
    )?
    .secure(true);
    let app = Dashboard::new("/admin/queues", auth)?
        .queue(Entry::new(queue, "Background jobs"))?
        .router();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:3000").await?;
    axum::serve(listener, app).await?;
    Ok(())
}
