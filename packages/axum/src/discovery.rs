//! Optional Redis discovery for BullMQ. Discovery reads markers only. The host
//! supplies open queue handles, so observing a marker cannot create or modify a
//! queue or grant access to an unregistered tenant.
use crate::{Dashboard, Entry};
use chrono::Utc;
use serde_json::json;
use std::{
    collections::BTreeMap,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::Mutex, time::timeout};

type Resolve = dyn Fn(&str) -> Option<Entry> + Send + Sync;
type Entries = BTreeMap<String, Entry>;

/// A cached scan of BullMQ metadata markers, restricted by a host allowlist.
/// A queue is included when the resolver returns an entry with the requested
/// queue name and prefix. Use the resolver to filter names or map display names.
/// Static entries on the dashboard always take precedence.
pub struct Discovery {
    client: redis::Client,
    resolve: Arc<Resolve>,
    prefix: String,
    max: usize,
    interval: Duration,
    state: Mutex<State>,
}

#[derive(Default, Clone)]
struct Sweep {
    cursor: u64,
    candidates: Entries,
    overflow: bool,
}

#[derive(Default)]
struct State {
    queues: Entries,
    sweep: Sweep,
    truncated: bool,
    refreshing: bool,
    last_attempt: Option<i64>,
    last_success: Option<i64>,
    last_error: Option<i64>,
    last_refresh: Option<Instant>,
}

fn glob(prefix: &str) -> String {
    let mut escaped = String::new();
    for c in prefix.chars() {
        if matches!(c, '\\' | '*' | '?' | '[' | ']') {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped.push_str(":*:meta");
    escaped
}

fn queue_name<'a>(marker: &'a str, prefix: &str) -> Option<&'a str> {
    let name = marker
        .strip_prefix(prefix)?
        .strip_prefix(':')?
        .strip_suffix(":meta")?;
    (!name.is_empty() && !name.contains(':')).then_some(name)
}

impl Discovery {
    /// Use a client with SCAN access to the same Redis database as the queues.
    /// The resolver should be a short local lookup, with no I/O.
    pub fn new(
        client: redis::Client,
        resolve: impl Fn(&str) -> Option<Entry> + Send + Sync + 'static,
    ) -> Self {
        Self {
            client,
            resolve: Arc::new(resolve),
            prefix: "bull".into(),
            max: 100,
            interval: Duration::from_secs(30),
            state: Mutex::default(),
        }
    }
    /// Redis key prefix. Defaults to "bull".
    pub fn prefix(mut self, prefix: impl Into<String>) -> Self {
        self.prefix = prefix.into();
        self
    }
    /// Maximum number of discovered queues in addition to static queues.
    pub fn max_queues(mut self, max: usize) -> Self {
        self.max = max.clamp(1, 1000);
        self
    }
    /// Duration between attempts, including after an unsuccessful scan.
    pub fn refresh_interval_ms(mut self, interval: u64) -> Self {
        self.interval = Duration::from_millis(interval.max(5000));
        self
    }

    async fn scan(&self, d: &Dashboard, mut sweep: Sweep) -> redis::RedisResult<Sweep> {
        let mut conn = self.client.get_multiplexed_async_connection().await?;
        let pattern = glob(&self.prefix);
        for _ in 0..200 {
            let (next, keys): (u64, Vec<Vec<u8>>) = redis::cmd("SCAN")
                .arg(sweep.cursor)
                .arg("MATCH")
                .arg(&pattern)
                .arg("COUNT")
                .arg(1000)
                .query_async(&mut conn)
                .await?;
            for key in keys {
                let Ok(key) = std::str::from_utf8(&key) else {
                    continue;
                };
                let Some(name) = queue_name(key, &self.prefix) else {
                    continue;
                };
                if d.index.contains_key(name) || sweep.candidates.contains_key(name) {
                    continue;
                }
                let Some(entry) = (self.resolve)(name) else {
                    continue;
                };
                if entry.queue.name() != name
                    || entry.queue.keys().prefix() != self.prefix
                    || !d.visible(&entry)
                {
                    continue;
                }
                sweep.candidates.insert(name.to_owned(), entry);
                if sweep.candidates.len() > self.max {
                    sweep.candidates.pop_last();
                    sweep.overflow = true;
                }
            }
            sweep.cursor = next;
            if next == 0 {
                break;
            }
        }
        Ok(sweep)
    }

    fn materialize(&self, d: &Dashboard, s: &State) -> Arc<Dashboard> {
        let mut next = d.clone();
        for entry in s.queues.values() {
            if !next.index.contains_key(entry.queue.name()) && next.visible(entry) {
                next.insert(entry.clone())
                    .expect("unique discovered queue name");
            }
        }
        let mut status = json!({"type":"bullmq","prefix":self.prefix,"enabled":true,
            "discoveredCount":next.entries.len()-d.entries.len(),"truncated":s.truncated,
            "refreshIntervalMs":self.interval.as_millis() as u64,"maxQueues":self.max,
            "healthy":s.last_error.is_none() || s.last_success>=s.last_error});
        for (field, time) in [
            ("lastAttemptAt", s.last_attempt),
            ("lastSuccessfulRefreshAt", s.last_success),
            ("lastErrorAt", s.last_error),
        ] {
            if let Some(t) = time {
                status[field] = t.into();
            }
        }
        next.discovery_status = status;
        Arc::new(next)
    }

    async fn refresh(&self, d: &Dashboard, sweep: Sweep) -> Option<Sweep> {
        timeout(Duration::from_secs(5), self.scan(d, sweep))
            .await
            .ok()?
            .ok()
    }

    pub(crate) async fn snapshot(&self, d: &Arc<Dashboard>) -> Arc<Dashboard> {
        let mut s = self.state.lock().await;
        if s.refreshing || s.last_refresh.is_some_and(|t| t.elapsed() < self.interval) {
            return self.materialize(d, &s);
        }
        s.last_attempt = Some(Utc::now().timestamp_millis());
        let sweep = s.sweep.clone();
        // Only the initial request waits on discovery. Once a complete or
        // partial list exists, keep serving it during background refreshes.
        if s.last_success.is_some()
            && let Some(discovery) = d.discovery.clone()
        {
            let d = d.clone();
            s.refreshing = true;
            tokio::spawn(async move {
                let result = discovery.refresh(&d, sweep).await;
                discovery.state.lock().await.finish(result, discovery.max);
            });
        } else {
            let result = self.refresh(d, sweep).await;
            s.finish(result, self.max);
        }
        self.materialize(d, &s)
    }
}

impl State {
    fn finish(&mut self, result: Option<Sweep>, max: usize) {
        self.last_refresh = Some(Instant::now());
        self.refreshing = false;
        let now = Utc::now().timestamp_millis();
        let Some(sweep) = result else {
            self.last_error = Some(now);
            return;
        };
        self.last_success = Some(now);
        self.truncated = sweep.overflow || sweep.cursor != 0;
        if sweep.cursor == 0 {
            self.queues = sweep.candidates;
            self.sweep = Sweep::default();
        } else {
            // A partial sweep cannot prove that an existing queue disappeared.
            for (name, entry) in &sweep.candidates {
                if self.queues.len() >= max {
                    break;
                }
                self.queues.insert(name.clone(), entry.clone());
            }
            self.sweep = sweep;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn marker_and_prefix_are_exact() {
        assert_eq!(glob(r"q:[t]*?\"), r"q:\[t\]\*\?\\:*:meta");
        assert_eq!(queue_name("a:b:example:meta", "a:b"), Some("example"));
        for key in ["bb:demo:meta", "b::meta", "b:demo:job:meta", "b:demo:id"] {
            assert_eq!(queue_name(key, "b"), None);
        }
    }
    #[test]
    fn failed_sweeps_keep_the_cursor_and_prior_success() {
        let mut state = State::default();
        state.finish(
            Some(Sweep {
                cursor: 7,
                ..Sweep::default()
            }),
            10,
        );
        let last = state.last_success;
        assert!(state.truncated);
        state.finish(None, 10);
        assert_eq!(state.sweep.cursor, 7);
        assert_eq!(state.last_success, last);
        assert!(state.last_error.is_some());
        state.finish(Some(Sweep::default()), 10);
        assert!(!state.truncated);
        assert_eq!(state.sweep.cursor, 0);
    }
    #[test]
    fn settings_report_bounds_and_no_connection_details() {
        let client = redis::Client::open("redis://127.0.0.1:1").unwrap();
        let discovery = Discovery::new(client, |_| None)
            .max_queues(0)
            .refresh_interval_ms(10);
        let d = Dashboard::new("/queues", crate::Auth::public()).unwrap();
        let mut state = State::default();
        state.finish(None, 1);
        let current = discovery.materialize(&d, &state);
        let status = &current.discovery_status;
        assert_eq!(status["maxQueues"], 1);
        assert_eq!(status["refreshIntervalMs"], 5000);
        assert_eq!(status["healthy"], false);
        assert!(!status.to_string().contains("127.0.0.1"));
    }
}
