# QueueDash for Axum

Mount the QueueDash web client and its BullMQ API inside an Axum 0.8 application.
Rust handles HTTP, sessions and Redis. The browser loads the published QueueDash
client and stylesheet. Building and running the crate only requires Cargo and
the normal Rust toolchain.

## Mount the dashboard

Add a path dependency while working from a checkout. For a Git dependency,
pin the repository revision that contains the adapter.

```toml
[dependencies]
queuedash-axum = { path = "../queuedash/packages/axum" }
axum = "0.8"
```

Use an existing queue from the re-exported `queuedash_axum::bullmq` driver.
The dashboard accepts an owned queue or an `Arc<Queue>`.

```rust
use axum::Router;
use queuedash_axum::{Auth, Dashboard, Entry, Result, bullmq::Queue};
use std::sync::Arc;

fn app(queue: Arc<Queue>, password: &str, secret: &str) -> Result<Router> {
    let auth = Auth::session("admin", password, Some(secret))?.secure(true);
    let dashboard = Dashboard::new("/admin/queues", auth)?
        .queue(Entry::new(queue, "Background jobs"))?;
    Ok(Router::new().merge(dashboard.router()))
}
```

The router includes its mount path. Merge it at the root. The host owns the
listener, TLS, access middleware and shutdown. See the
[runnable example](examples/dashboard.rs) for connection setup.

- Choose `Auth::session`, `Auth::basic` or explicitly opt into `Auth::public()`.
  Only use public mode behind your own access controls. Use HTTPS, force
  `.secure(true)` behind a TLS proxy, and share a strong session secret across
  replicas and restarts. Without a configured secret the instance generates a key.
  The session lifetime defaults to 12 hours and can be set with `.ttl_seconds()`.
- Use `Entry::new(queue, label).bullmq_v5()` for queues operated by BullMQ 5.
  The default uses BullMQ 6 semantics. Version 5 moves waiting jobs to a separate
  list when paused. The adapter refuses a v5 rename if both lists contain jobs,
  since overwriting either would lose work. Use one protocol per queue.
- If producers use custom defaults, supply the same JSON options through
  `Entry::default_job_options`. The Rust driver has no getter for those values.
  Use `Entry::job_name` to customize job labels.
- Use `.access(...)?` and `.privacy(...)?` with the JSON settings from the
  [API guide](../api/README.md). For example, start with
  `.access(serde_json::json!({"default":"read-only"}))?`.
  The host must decide which authenticated principals can reach this router.
- Use `.lazy_queues(...)` with an async factory that returns a result containing
  a vector of entries to defer opening connections until the first authenticated
  RPC. Successful initialization is shared. A subsequent request can retry a
  failed or cancelled initialization.
- `Dashboard::discovery` takes a `Discovery::new(redis_client, resolver)`.
  The resolver maps an allowed name to an existing `Option<Entry>` with a
  matching prefix. Discovery scans metadata, caches matches, and gives static
  entries precedence. It never constructs connections from discovered names.
- `.ui(...)` sets client defaults. To serve assets locally, use
  `.asset_base_url(...)` with a trusted mirror of the versioned unpkg paths
  for `@queuedash/client` and `@queuedash/ui`, including the fonts.
  For a CSP nonce, add a per-request `queuedash_axum::Nonce` extension.

## Scope

The integration targets BullMQ and the bundled client protocol. It covers
queue controls, workers, metrics, jobs, logs, filters, bulk actions, schedulers,
flows, settings and permissions. Other queue backends have separate adapters.
Batches are limited to 64 operations and request bodies default to 2 MiB (configurable via `.max_body_bytes(...)`). Scans default
to 5,000 jobs and can be reduced with `.max_scanned(...)`. Backend failures are
sanitized before reaching the browser.

## Verify changes

From the repository root, install the locked JS dependencies and build the
reference implementation. Tests require Node 24 and a local `redis-server`
with the COPY command. Each integration suite creates a disposable instance
bound to loopback. No external Redis URL is needed.

```sh
pnpm install --frozen-lockfile --ignore-scripts
pnpm --filter @queuedash/api exec vite build
pnpm --filter @queuedash/ui run build
pnpm --filter @queuedash/client run build
cd packages/axum
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
node tests/redis.mjs
cargo build --locked --examples
NODE_ENV=production BULLMQ_MAJOR=5 node tests/compare.mjs
NODE_ENV=production BULLMQ_MAJOR=6 node tests/compare.mjs
```

The comparison suite sends requests to the Fetch handler and the Rust server
using separate databases. It checks session interoperability, response envelopes,
permissions, mutation results and persisted state. It ignores volatile clock,
memory and uptime values. [The browser test](tests/browser.mjs) runs the built
client against Rust in Chromium. See the [CI workflow](../../.github/workflows/axum.yml)
for the isolated Playwright install.

After changing upstream procedures, assets or BullMQ versions, run
`node tests/generate.mjs`, `node src/job/vendor.mjs` and
`node src/scheduler/vendor.mjs` here. Review generated changes along with the
Rust implementation. The scripts pin the upstream BullMQ Lua versions and
check their MIT licenses. Cargo embeds these files at compile time.
