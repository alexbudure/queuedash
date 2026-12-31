<p align="center">
  <a href="https://www.queuedash.com" target="_blank" rel="noopener">
    <picture>
      <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/hero-dark.png">
      <img src="assets/screenshots/hero-light.png" alt="Queuedash: see inside your job queues, right from your own server. A failed image job is open, with its error, the line of code that threw it, and each attempt.">
    </picture>
  </a>
</p>

<p align="center">
  <a aria-label="NPM version" href="https://www.npmjs.com/package/@queuedash/api">
    <img alt="NPM version" src="https://img.shields.io/npm/v/@queuedash/api.svg?style=flat-square">
  </a>
  <a aria-label="License" href="https://github.com/alexbudure/queuedash/blob/main/LICENSE.md">
    <img alt="MIT license" src="https://img.shields.io/npm/l/@queuedash/api.svg?style=flat-square">
  </a>
</p>

# Queuedash

Queuedash is a self-hosted dashboard for Bull, BullMQ, Bee-Queue, and GroupMQ.
Mount it in your Node.js app or run it with Docker.

[Quick start](#quick-start) · [Integrations](#integrations) · [Docker](#docker)

## What you can do

<table>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/overview-dark.png">
        <img src="assets/screenshots/overview-light.png" alt="The overview, listing every queue with its last hour as sparklines">
      </picture>
      <p>Compare backlogs and failures across queues.</p>
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/errors-dark.png">
        <img src="assets/screenshots/errors-light.png" alt="The Errors tab, grouping failed image jobs by their error and the code that threw it">
      </picture>
      <p>Group failures by error and the line that threw it.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/flow-dark.png">
        <img src="assets/screenshots/flow-light.png" alt="A flow's jobs on one timeline across four queues, with the thumbnail child that failed">
      </picture>
      <p>See which job is holding up a BullMQ flow.</p>
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/fix-dark.png">
        <img src="assets/screenshots/fix-light.png" alt="A failed email's data being edited, with the added userName line marked and Save and retry, in a flow its parent is waiting on">
      </picture>
      <p>Edit a failed job’s payload and retry it in place.</p>
    </td>
  </tr>
</table>

<details>
<summary>More screenshots</summary>

<table>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/search-dark.png">
        <img src="assets/screenshots/search-light.png" alt="Completed password-reset emails filtered to a half-hour window, with the date range picker open">
      </picture>
      <p>Filter jobs by text and date range.</p>
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/bulk-dark.png">
        <img src="assets/screenshots/bulk-light.png" alt="Four failed jobs selected, with Retry and Remove in the action bar">
      </picture>
      <p>Retry, promote, or remove matching jobs in bulk.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/queue-dark.png">
        <img src="assets/screenshots/queue-light.png" alt="The Image processing queue, with its success rate, throughput, failures, run times, and workers above its jobs">
      </picture>
      <p>Check throughput, run times, and worker counts.</p>
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/types-dark.png">
        <img src="assets/screenshots/types-light.png" alt="The Job types tab, listing each image job with its runs, failure rate, p50 and p95 run times, and last run">
      </picture>
      <p>Compare failure rates by job type.</p>
    </td>
  </tr>
  <tr>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/schedulers-dark.png">
        <img src="assets/screenshots/schedulers-light.png" alt="A BullMQ job scheduler open in the side panel">
      </picture>
      <p>Edit a BullMQ schedule and check its next run.</p>
    </td>
    <td width="50%" valign="top">
      <picture>
        <source media="(prefers-color-scheme: dark)" srcset="assets/screenshots/limits-dark.png">
        <img src="assets/screenshots/limits-light.png" alt="The Workers panel while the queue is rate limited, with its concurrency and rate limit">
      </picture>
      <p>Set concurrency and rate limits across BullMQ workers.</p>
    </td>
  </tr>
</table>

</details>

## Quick start

For an Express app that already uses BullMQ, install the server adapter.

```sh
npm install @queuedash/api
```

Use Node.js 22 or later. This example connects to an `emails` queue on local
Redis. If your app already creates the queue, pass that instance to `queues`.

```typescript
import { createQueuedashExpressMiddleware } from "@queuedash/api";
import { Queue } from "bullmq";
import express from "express";

const app = express();
const emails = new Queue("emails", {
  connection: { host: "localhost", port: 6379 },
});

app.use(
  "/queuedash",
  createQueuedashExpressMiddleware({
    ctx: {
      queues: [{ queue: emails, displayName: "Emails", type: "bullmq" }],
    },
  }),
);

app.listen(3000, "127.0.0.1");
```

Open [127.0.0.1:3000/queuedash](http://127.0.0.1:3000/queuedash).
The middleware serves both the dashboard and its API.

**The default configuration allows writes and has no login.** Before sharing
the dashboard, [configure authentication](#access-and-privacy) or put both
routes behind your existing auth middleware.

## Integrations

| Framework    | Use                                               | Example                                                       |
| ------------ | ------------------------------------------------- | ------------------------------------------------------------- |
| Rust / Axum  | `Dashboard::router()`                             | [Axum](./packages/axum/README.md)                             |
| Express      | `createQueuedashExpressMiddleware`                | [Express](./examples/with-express)                            |
| Fastify      | `fastifyQueuedashPlugin`                          | [Fastify](./examples/with-fastify)                            |
| Hono         | `createHonoAdapter`                               | [Hono](./examples/with-hono)                                  |
| Elysia / Bun | `queuedash`                                       | [Elysia](./examples/with-elysia-and-bun)                      |
| Fetch API    | `createQueuedashFetchHandler`                     | [Fetch and CSP](./packages/api/README.md#server-integrations) |
| Next.js      | `appRouter` + `<QueuedashApp />`                  | [Next.js App Router](./examples/with-next)                    |
| Docker       | `QUEUES_CONFIG_JSON` or `QUEUES_CONFIG_FILE_PATH` | [Docker](#docker)                                             |

To put the dashboard inside your own React or Next.js app, see
[`@queuedash/ui`](./packages/ui/README.md).

## Queue libraries

| Library   | Versions         | Discovery | Workers | Schedulers | Docker |
| --------- | ---------------- | --------- | ------- | ---------- | ------ |
| Bull      | 3, 4             | Yes       | Yes     | No         | Yes    |
| BullMQ    | 5.60 or newer, 6 | Yes       | Yes     | Yes        | Yes    |
| Bee-Queue | 1, 2             | No        | No      | No         | Yes    |
| GroupMQ   | 1                | No        | No      | No         | No     |

Keep the dashboard's BullMQ version at least as recent as your producers'.
Resuming a BullMQ 6 queue from BullMQ 5 can lose jobs added during the pause.
See the [version notes](./packages/api/README.md#install).

## Finding jobs

Press `/` to filter the current list or `⌘ K` to search across queues.
For an incident, select **Failed**, set the date range, then copy the URL to
share the filtered list. Dates refer to finish time for completed and failed
jobs, due time for delayed jobs, and creation time for everything else.

Text search scans up to 5,000 jobs by default. Set `ctx.search.maxScanned`
to lower the limit. Global search splits that budget across queues and looks
up exact IDs separately. [Bulk actions](./packages/api/README.md#bounded-filtering-and-bulk-actions)
on a filter also stop at the scan limit.

## Access and privacy

For a shared login, set `auth` on the adapter. This example also makes the
dashboard read-only and redacts common secrets and the `customer.ssn` field.

```typescript
createQueuedashExpressMiddleware({
  auth: {
    username: process.env.QUEUEDASH_AUTH_USERNAME!,
    password: process.env.QUEUEDASH_AUTH_PASSWORD!,
    session: { secret: process.env.QUEUEDASH_AUTH_SESSION_SECRET },
  },
  ctx: {
    queues: [{ queue: emails, displayName: "Emails", type: "bullmq" }],
    access: { default: "read-only" },
    privacy: { redact: { paths: ["data.customer.ssn"] } },
  },
});
```

Sessions last 12 hours by default. Set the same session secret on every
replica to keep sessions valid across restarts. If a proxy terminates HTTPS,
set `session.secure` to `true`. For individual accounts or SSO, use your own
authentication layer.

The server applies [access rules](./packages/api/README.md#queue-access) and
[redaction](./packages/api/README.md#privacy-and-redaction) before sending data
to the browser. Rules apply to everyone using that dashboard.

## Queue discovery

To list BullMQ queues automatically, pass this context to the adapter.

```typescript
const ctx = {
  discovery: {
    type: "bullmq" as const,
    connectionUrl: "redis://localhost:6379",
    prefix: "bull",
  },
};
```

Reuse the context so requests share Redis connections. Fastify closes them on
shutdown. With other adapters, call `await closeQueuedashContext(ctx)` when
your server stops. For Redis Cluster, list queues explicitly. You can combine
[discovery](./packages/api/README.md#redis-queue-discovery) and static queues.

## Docker

With Redis running on the Docker Desktop host, export
`QUEUEDASH_AUTH_PASSWORD` in your shell and run the following command.

```bash
docker run -p 127.0.0.1:3000:3000 \
  -e QUEUEDASH_AUTH_USERNAME='admin' \
  -e QUEUEDASH_AUTH_PASSWORD \
  -e QUEUES_CONFIG_JSON='{"queues":[{"name":"reports","displayName":"Reports","type":"bullmq","connectionUrl":"redis://host.docker.internal:6379"}]}' \
  ghcr.io/alexbudure/queuedash:latest
```

Open [127.0.0.1:3000](http://127.0.0.1:3000). For a file-based config, mount
the JSON file and set `QUEUES_CONFIG_FILE_PATH` to its path in the container
instead of passing `QUEUES_CONFIG_JSON`.

The image includes BullMQ 6, Bull, and Bee-Queue. BullMQ accepts
`connectionUrl` or `clusterNodes`. The top-level config also accepts `access`,
`privacy`, `search`, `discovery`, and `ui`.

| Environment variable                                 | Value                                       |
| ---------------------------------------------------- | ------------------------------------------- |
| `QUEUEDASH_AUTH_USERNAME`, `QUEUEDASH_AUTH_PASSWORD` | Set both to enable login                    |
| `QUEUEDASH_AUTH_MODE`                                | `session` (default) or `basic`              |
| `QUEUEDASH_AUTH_SESSION_SECRET`                      | Shared signing secret                       |
| `QUEUEDASH_AUTH_SESSION_TTL_SECONDS`                 | 60 to 2,592,000 seconds                     |
| `QUEUEDASH_AUTH_COOKIE_SECURE`                       | Set to `true` behind an HTTPS proxy         |
| `QUEUEDASH_TRUST_PROXY`                              | `true`, `false`, or 1–10 trusted proxy hops |

## Packages

- [queuedash-axum](./packages/axum/README.md) mounts the BullMQ dashboard in a Rust server.
- [@queuedash/api](./packages/api/README.md) covers server setup, queue adapters, and configuration.
- [@queuedash/ui](./packages/ui/README.md) exports the React dashboard.
- [@queuedash/client](./packages/client/README.md) is the browser bundle loaded by the server adapters.

For branding, themes, and refresh intervals, see [dashboard defaults](./packages/api/README.md#branding-and-dashboard-defaults).
If you're upgrading from v3, the old `QueueDash*` exports still work but are deprecated.
See the [changelog](./packages/api/CHANGELOG.md).

## Queuedash Pro

[Queuedash Pro](https://www.queuedash.com) adds alerts, longer history, and team access.

## Credits

Inspired by [bull-board](https://github.com/vcapretz/bull-board),
[bull-monitor](https://github.com/s-r-x/bull-monitor), and
[bull-arena](https://github.com/bee-queue/arena).
