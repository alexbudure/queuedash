//! Native BullMQ backend for the published QueueDash web client.
#![forbid(unsafe_code)]
mod auth;
mod discovery;
mod flow;
mod job;
mod policy;
mod queue;
mod rpc;
mod scheduler;
mod validation;
pub use auth::{Auth, Nonce};
use axum::{Router, routing::any};
pub use bullmq;
pub use discovery::Discovery;
use serde_json::{Value, json};
use std::{collections::HashMap, fmt, sync::Arc};

/// The protocol, JS bundle and stylesheet belong to the same release.
pub const UI_VERSION: &str = "4.3.1";

#[derive(Clone, Debug)]
pub struct Error {
    status: u16,
    pub(crate) message: String,
}
pub type Result<T> = std::result::Result<T, Error>;
impl Error {
    fn new(status: u16, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
    pub(crate) fn bad(m: impl Into<String>) -> Self {
        Self::new(400, m)
    }
    pub(crate) fn forbidden(m: impl Into<String>) -> Self {
        Self::new(403, m)
    }
    pub(crate) fn missing(m: impl Into<String>) -> Self {
        Self::new(404, m)
    }
    pub(crate) fn internal(m: impl Into<String>) -> Self {
        Self::new(500, m)
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Error {}
// Do not forward hostnames, credentials or Lua diagnostics to a browser.
impl From<bullmq::Error> for Error {
    fn from(_: bullmq::Error) -> Self {
        Self::internal("Queue operation failed")
    }
}
impl From<redis::RedisError> for Error {
    fn from(_: redis::RedisError) -> Self {
        Self::internal("Queue operation failed")
    }
}

type JobName = Arc<dyn Fn(&Value) -> String + Send + Sync>;

/// Registered queue. The dashboard reuses the application's connections.
#[derive(Clone)]
pub struct Entry {
    pub(crate) queue: Arc<bullmq::Queue>,
    pub(crate) display_name: String,
    pub(crate) job_name: Option<JobName>,
    pub(crate) default_job_options: Value,
    pub(crate) bullmq_v5: bool,
}
impl Entry {
    pub fn new(queue: impl Into<Arc<bullmq::Queue>>, display_name: impl Into<String>) -> Self {
        Self {
            queue: queue.into(),
            display_name: display_name.into(),
            job_name: None,
            default_job_options: json!({}),
            bullmq_v5: false,
        }
    }
    /// Use the separate paused list for a queue managed by BullMQ 5.
    /// All producers and workers for the queue must agree on the pause protocol.
    /// The default is BullMQ 6, which leaves paused jobs on the wait list.
    pub fn bullmq_v5(mut self) -> Self {
        self.bullmq_v5 = true;
        self
    }
    /// Supply the same defaults as the producer when using custom job options.
    /// The Rust BullMQ queue does not expose its defaults after construction.
    pub fn default_job_options(mut self, options: Value) -> Result<Self> {
        queue::options(&options)?;
        self.default_job_options = options;
        Ok(self)
    }
    pub fn job_name(mut self, f: impl Fn(&Value) -> String + Send + Sync + 'static) -> Self {
        self.job_name = Some(Arc::new(f));
        self
    }
}

type LoadEntries =
    dyn Fn() -> futures::future::BoxFuture<'static, Result<Vec<Entry>>> + Send + Sync;
struct LazyQueues {
    load: Box<LoadEntries>,
    ready: tokio::sync::OnceCell<Vec<Entry>>,
}

/// Configure once, then merge the returned router into the host application.
#[derive(Clone)]
pub struct Dashboard {
    base: String,
    auth: Auth,
    assets: String,
    entries: Vec<Entry>,
    index: HashMap<String, usize>,
    access: Value,
    privacy: Value,
    ui: Value,
    discovery: Option<Arc<Discovery>>,
    discovery_status: Value,
    lazy: Option<Arc<LazyQueues>>,
    max_body_bytes: usize,
    max_scanned: usize,
    cache: job::Cache,
}
impl Dashboard {
    /// `base` is the complete URL path shown to the browser, including a leading slash.
    pub fn new(base: &str, auth: Auth) -> Result<Self> {
        if !base.starts_with('/')
            || base.contains("//")
            || base.split('/').any(|part| matches!(part, "." | ".."))
            || !base
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/-_.~".contains(&b))
        {
            return Err(Error::bad("Invalid dashboard mount path"));
        }
        Ok(Self {
            base: base.trim_end_matches('/').into(),
            auth,
            assets: "https://unpkg.com".into(),
            entries: Vec::new(),
            index: HashMap::new(),
            access: Value::Null,
            privacy: Value::Null,
            ui: Value::Null,
            discovery: None,
            discovery_status: json!({"discoveredCount":0,"enabled":false,"healthy":true,"truncated":false,"prefix":"bull","refreshIntervalMs":30000,"maxQueues":100}),
            lazy: None,
            max_body_bytes: 2 * 1024 * 1024,
            max_scanned: 5000,
            cache: Default::default(),
        })
    }
    fn insert(&mut self, entry: Entry) -> Result<()> {
        let name = entry.queue.name().to_owned();
        if self.index.contains_key(&name) {
            return Err(Error::bad("Duplicate queue name"));
        }
        self.index.insert(name, self.entries.len());
        self.entries.push(entry);
        Ok(())
    }
    pub fn queue(mut self, entry: Entry) -> Result<Self> {
        self.insert(entry)?;
        Ok(self)
    }
    /// Obtain additional handles on the first authenticated RPC. Concurrent
    /// requests share initialization. Failures and cancellations are retryable.
    pub fn lazy_queues<F, Fut, E>(mut self, load: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = std::result::Result<Vec<Entry>, E>> + Send + 'static,
    {
        self.lazy = Some(Arc::new(LazyQueues {
            load: Box::new(move || {
                let entries = load();
                Box::pin(async move {
                    entries
                        .await
                        .map_err(|_| Error::new(503, "Queues unavailable"))
                })
            }),
            ready: Default::default(),
        }));
        self
    }
    async fn initialized(self: Arc<Self>) -> Result<Arc<Self>> {
        let Some(lazy) = &self.lazy else {
            return Ok(self);
        };
        let entries = lazy.ready.get_or_try_init(|| (lazy.load)()).await?;
        let mut snapshot = (*self).clone();
        for entry in entries {
            snapshot.insert(entry.clone())?;
        }
        Ok(Arc::new(snapshot))
    }
    /// Limit JSON request bodies before parsing. The default is 2 MiB.
    pub fn max_body_bytes(mut self, bytes: usize) -> Self {
        self.max_body_bytes = bytes;
        self
    }
    pub fn discovery(mut self, discovery: Discovery) -> Self {
        self.discovery = Some(Arc::new(discovery));
        self
    }
    pub fn max_scanned(mut self, limit: usize) -> Self {
        self.max_scanned = limit.clamp(25, 5000);
        self
    }
    pub fn asset_base_url(mut self, url: &str) -> Self {
        self.assets = url.trim_end_matches('/').into();
        self
    }
    pub fn ui(mut self, config: Value) -> Self {
        self.ui = config;
        self
    }
    pub fn access(mut self, config: Value) -> Result<Self> {
        validation::access(&config)?;
        self.access = config;
        Ok(self)
    }
    pub fn privacy(mut self, config: Value) -> Result<Self> {
        validation::privacy(&config)?;
        self.privacy = config;
        Ok(self)
    }
    fn entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|e| self.visible(e))
    }
    fn find(&self, name: &str) -> Result<&Entry> {
        self.index
            .get(name)
            .map(|i| &self.entries[*i])
            .filter(|e| self.visible(e))
            .ok_or_else(|| Error::missing(format!("Queue \"{name}\" not found")))
    }
    fn entry(&self, input: &Value) -> Result<&Entry> {
        self.find(
            input["queueName"]
                .as_str()
                .ok_or_else(|| Error::bad("Queue name required"))?,
        )
    }
    /// The host owns the listener, TLS and shutdown. Merge at the root to avoid double prefixing.
    pub fn router<S: Send + Sync + Clone + 'static>(self) -> Router<S> {
        let base = self.base.clone();
        let route = any(auth::serve);
        let router = if base.is_empty() {
            Router::new().fallback(route)
        } else {
            Router::new()
                .route(&base, route.clone())
                .route(&format!("{base}/"), route.clone())
                .route(&format!("{base}/{{*path}}"), route)
        };
        router.with_state(Arc::new(self))
    }
}
