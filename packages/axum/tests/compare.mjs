// Run after building @queuedash/api and cargo build --examples.
// Only writes to a fresh loopback Redis started and stopped by this process.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { readFile } from "node:fs/promises";
import { createRequire } from "node:module";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";

import {
  appRouter,
  createQueuedashFetchHandler,
} from "../../api/dist/main.mjs";
import { withRedis } from "./redis.mjs";

const require = createRequire(
  new URL("../../api/package.json", import.meta.url),
);
const Redis = require("ioredis");
const { Queue, FlowProducer, Worker } = require(
  process.env.BULLMQ_MAJOR === "5" ? "bullmq-v5" : "bullmq",
);
const manifest = JSON.parse(
  await readFile(new URL("../src/procedures.json", import.meta.url)),
);
assert.deepEqual(
  Object.keys(appRouter._def.procedures).sort(),
  Object.keys(manifest).sort(),
);
await withRedis(async ({ port, url }) => {
  const children = [];
  const closers = [];
  const seen = new Set();
  let failed = 0;
  let count = 0;
  function equal(label, left, right) {
    count++;
    if (isDeepStrictEqual(left, right)) return;
    failed++;
    let n = 0;
    function diff(path, a, b) {
      if (isDeepStrictEqual(a, b) || n >= 5) return;
      if (
        a &&
        b &&
        typeof a === "object" &&
        typeof b === "object" &&
        Array.isArray(a) === Array.isArray(b)
      ) {
        for (const key of new Set([...Object.keys(a), ...Object.keys(b)]))
          diff(path + "." + key, a[key], b[key]);
      } else {
        n++;
        console.error(
          path,
          JSON.stringify(a)?.slice(0, 200),
          "vs",
          JSON.stringify(b)?.slice(0, 200),
        );
      }
    }
    diff(label, left, right);
  }
  const timeout = setTimeout(() => {
    for (const child of children) child.kill();
    throw new Error("conformance timed out");
  }, 90000);
  try {
    const binary =
      process.env.QUEUEDASH_EXAMPLE ??
      fileURLToPath(
        new URL("../target/debug/examples/conformance", import.meta.url),
      );
    const rust = spawn(binary, [], {
      env: { ...process.env, TEST_REDIS_URL: url + "/1" },
      stdio: ["ignore", "pipe", "inherit"],
    });
    children.push(rust);
    const [origin] = await once(
      createInterface({ input: rust.stdout }),
      "line",
    );
    const base = "/admin/queues";
    const auth = {
      username: "test",
      password: "test:pass",
      session: { secret: "conformance-only" },
    };
    const basic = "Basic " + Buffer.from("test:test:pass").toString("base64");
    const stamp = Date.now() - 90000;
    async function fixture(db) {
      const connection = { host: "127.0.0.1", port, db };
      const queues = ["alpha", "child", "hidden"].map((name) => ({
        queue: new Queue(name, { connection, skipMetasUpdate: true }),
        type: "bullmq",
        displayName: "Test " + name,
      }));
      const q = queues[0].queue;
      const producer = new FlowProducer({ connection });
      closers.push(
        ...queues.map(
          ({ queue }) =>
            () =>
              queue.close(),
        ),
        () => producer.close(),
      );
      if (db === 0) {
        // Make actual completed/failed records once. Copy their timestamps and
        // stack traces unchanged to the other database before either router runs.
        for (const id of [
          "done",
          "failed-1",
          "failed-2",
          "failed-3",
          "failed-4",
        ]) {
          await q.add(
            "process",
            { id },
            { jobId: id, timestamp: stamp - 5000 },
          );
        }
        const worker = new Worker(
          "alpha",
          async (job) => {
            if (job.id === "done") return { ok: true };
            throw new Error("Unable to process invoice 123");
          },
          { connection },
        );
        await new Promise((resolve, reject) => {
          worker.on("error", reject);
          worker.on("failed", (job) => {
            if (job.id === "failed-4") resolve();
          });
        });
        await worker.close();
        const redis = new Redis(connection);
        closers.push(() => redis.quit());
        for (const key of await redis.keys("bull:alpha:*"))
          await redis.copy(key, key, "DB", 1, "REPLACE");
      }
      const data = {
        text: "needle",
        password: "secret-for-test",
        nested: { token: "token-value" },
      };
      const job = await q.add("send", data, {
        jobId: "one",
        timestamp: stamp,
        attempts: 3,
      });
      await job.log("started");
      await job.updateProgress({ done: 3 });
      for (const id of ["two", "three", "four", "five", "six"]) {
        await q.add(
          "run",
          { id },
          { jobId: id, timestamp: stamp + 1000, delay: 600000 },
        );
      }
      await q.add(
        "priority",
        { x: 1 },
        { priority: 2, jobId: "urgent", timestamp: stamp + 2200 },
      );
      await q.add(
        "dedup",
        {},
        {
          deduplication: { id: "dedup-key" },
          jobId: "unique",
          timestamp: stamp + 3000,
        },
      );
      await producer.add({
        name: "parent",
        queueName: "alpha",
        data,
        opts: { jobId: "parent", timestamp: stamp },
        children: [
          {
            name: "kid",
            queueName: "child",
            data,
            opts: { jobId: "kid", timestamp: stamp },
          },
          {
            name: "private",
            queueName: "hidden",
            data,
            opts: { jobId: "private", timestamp: stamp },
          },
        ],
      });
      return { queues, q };
    }
    const a = await fixture(0),
      b = await fixture(1);
    const ctx = { queues: a.queues };
    const handlers = {
      [base]: createQueuedashFetchHandler({ baseUrl: base, auth, ctx }),
      "/basic": createQueuedashFetchHandler({
        baseUrl: "/basic",
        auth: { ...auth, mode: "basic" },
        ctx,
      }),
      "/private": createQueuedashFetchHandler({
        baseUrl: "/private",
        ctx: {
          ...ctx,
          access: {
            default: "read-only",
            rules: [{ queues: ["hidden"], mode: "hidden" }],
          },
          privacy: { redact: true, expose: { logs: false } },
        },
      }),
    };
    const send = (prefix, path, init) =>
      Promise.all([
        handlers[prefix](new Request(origin + prefix + path, init)),
        fetch(origin + prefix + path, init),
      ]);
    const login = await send(base, "/auth/login", {
      method: "POST",
      headers: { authorization: basic },
    });
    const cookies = login.map((r) => r.headers.get("set-cookie"));
    equal("login", login[0].status, login[1].status);
    equal(
      "cookie flags",
      cookies[0].split(";").slice(1),
      cookies[1].split(";").slice(1),
    );
    const cookie = cookies[0].split(";")[0];
    assert.equal(login[0].status, 204);
    const invalid = cookie.slice(0, -4) + "fake";
    assert.equal(
      (
        await handlers[base](
          new Request(origin + base + "/auth/session", {
            headers: { cookie: cookies[1].split(";")[0] },
          }),
        )
      ).status,
      204,
    );
    assert.equal(
      (await fetch(origin + base + "/auth/session", { headers: { cookie } }))
        .status,
      204,
    );
    for (const [prefix, path, init] of [
      [base, "/auth/session", {}],
      [base, "/auth/session", { headers: { cookie: invalid } }],
      [
        base,
        "/auth/login",
        {
          method: "POST",
          headers: {
            authorization:
              "Basic " + Buffer.from("test:bad").toString("base64"),
          },
        },
      ],
      [
        base,
        "/trpc/queue.pauseAll",
        {
          method: "POST",
          headers: { cookie: invalid, "content-type": "application/json" },
          body: "null",
        },
      ],
      [base, "/auth/login", { method: "POST" }],
      [base, "/auth/logout", { method: "POST" }],
      [base, "/auth/unknown", {}],
      [base, "/trpc/queue.list", {}],
      ["/basic", "/", {}],
      ["/basic", "/trpc/queue.list", { headers: { authorization: basic } }],
      [
        base,
        "/trpc/queue.pauseAll",
        { method: "POST", headers: { cookie, "content-type": "text/plain" } },
      ],
      [base, "/trpc/queue.pause", { headers: { cookie } }],
      [base, "/trpc/unknown", { headers: { cookie } }],
      [
        base,
        "/trpc/queue.list,job.byId?batch=1&input=%7B%7D",
        { headers: { cookie } },
      ],
      [base, "/trpc/queue.list,queue.pause?batch=1", { headers: { cookie } }],
      [base, "/trpc/queue.list", { method: "HEAD", headers: { cookie } }],
    ]) {
      const pair = await send(prefix, path, init);
      const results = await Promise.all(
        pair.map(async (r) => [
          r.status,
          r.headers.get("cache-control"),
          r.headers.get("www-authenticate"),
          r.headers.get("set-cookie"),
          r.headers.get("content-type")?.includes("json") && r.status !== 204
            ? await r.json()
            : await r.text(),
        ]),
      );
      equal(path, ...results);
    }
    const normalize = (v) =>
      JSON.parse(
        JSON.stringify(v, (k, x) => {
          if (x == null) return x;
          if (
            [
              "now",
              "timestamp",
              "createdAt",
              "updatedAt",
              "runAt",
              "next",
              "processedOn",
              "finishedOn",
            ].includes(k) &&
            typeof x === "number" &&
            x > stamp + 60000
          )
            return "clock";
          if (
            typeof x === "string" &&
            /^\d{4}-\d\d-\d\dT/.test(x) &&
            Date.parse(x) > stamp + 60000
          )
            return "clock";
          return x;
        }),
      );
    async function call(name, fields = {}, prefix = base) {
      const { type, schema } = manifest[name];
      const input = schema
        ? {
            ...(schema.properties.queueName ? { queueName: "alpha" } : {}),
            ...fields,
          }
        : undefined;
      const method = type === "query" ? "GET" : "POST";
      const headers = { cookie, "content-type": "application/json" };
      const path =
        "/trpc/" +
        name +
        (method === "GET" && input
          ? "?input=" + encodeURIComponent(JSON.stringify(input))
          : "");
      const pair = await send(prefix, path, {
        method,
        headers,
        body: method === "POST" ? JSON.stringify(input ?? null) : undefined,
      });
      const result = await Promise.all(
        pair.map(async (r) => [
          r.status,
          r.headers.get("cache-control"),
          normalize(await r.json()),
        ]),
      );
      for (const row of result) {
        if (name === "queue.byName" && row[2].result?.data?.client) {
          const client = row[2].result.data.client;
          for (const k of Object.keys(client))
            if (
              k.toLowerCase().includes("memory") ||
              k.toLowerCase().includes("uptime")
            )
              delete client[k];
        }
      }
      equal(name + " " + JSON.stringify(fields), ...result);
      if (prefix === base) {
        const expected =
          name === "job.discard" || fields.limit === 0
            ? 400
            : (name === "job.logs" &&
                  (fields.queueName === "hidden" ||
                    fields.jobId === "absent")) ||
                fields.queueName === "unknown" ||
                fields.jobId === "missing" ||
                (name === "scheduler.bulkRemove" &&
                  fields.jobSchedulerIds[0] === "absent")
              ? 404
              : 200;
        assert.equal(
          result[0][0],
          expected,
          name + " " + JSON.stringify(fields),
        );
      }
      if (prefix === base) seen.add(name);
      return result;
    }

    const reads = [
      ["settings.get"],
      ["queue.list"],
      ["queue.byName"],
      ["queue.metrics", { type: "completed", start: 0, end: 5 }],
      ["queue.groups"],
      ["queue.workers"],
      ["queue.limits"],
      ["job.byId", { jobId: "one" }],
      ["job.byId", { jobId: "absent" }],
      ["job.byId", { jobId: "two" }],
      ["job.logs", { jobId: "one" }],
      ["job.search", { query: "needle" }],
      ["job.types", { minutes: 60 }],
      ["job.runTimes", { minutes: 60 }],
      [
        "job.list",
        { status: "delayed", limit: 20, query: "run", sort: "newest" },
      ],
      [
        "job.list",
        { status: "failed", limit: 20, query: "invoice", searchInData: false },
      ],
      ["job.list", { status: "delayed", limit: 20, name: "run" }],
      ["job.logs", { jobId: "one", queueName: "hidden" }],
      ["job.errorGroups"],
      ["job.byId", { jobId: "done" }],
      ["job.byId", { jobId: "failed-1" }],
      ["job.list", { status: "failed", query: "invoice", limit: 20 }],
      ["job.list", { status: "waiting", limit: 0 }],
      ["job.list", { status: "waiting", limit: 20, sort: "oldest" }],
      ["job.search", { query: "secret-for-test" }],
      ["job.logs", { jobId: "absent" }],
      ["job.byId", { queueName: "unknown", jobId: "none" }],
      ["job.find", { query: "needle" }],
      ["flow.links", { jobId: "parent" }],
      ["flow.tree", { jobId: "kid", queueName: "child" }],
      ["scheduler.list"],
      ...[
        "waiting",
        "waiting-children",
        "prioritized",
        "delayed",
        "failed",
        "completed",
        "active",
        "paused",
      ].map((status) => ["job.list", { status, limit: 20 }]),
    ];
    for (const [name, input] of reads) await call(name, input);
    for (const [name, input] of [
      ...reads,
      ["queue.byName", { queueName: "hidden" }],
      ["queue.pause"],
      ["job.updateData", { jobId: "one", data: {} }],
      ["queue.pauseAll"],
    ])
      await call(name, input, "/private");
    // Review capability rejections separately. A supported action unexpectedly
    // failing on both servers must not count as a successful comparison.
    const writes = [
      ["queue.pause"],
      ["queue.addJob", { name: "parked", data: { duringPause: true } }],
      ["queue.list"],
      ["queue.byName"],
      ["job.list", { status: "paused", limit: 20 }],
      ["queue.resume"],
      ["queue.pauseAll"],
      ["queue.resumeAll"],
      ["queue.setConcurrency", { concurrency: 3 }],
      ["queue.setRateLimit", { limit: { max: 4, duration: 10000 } }],
      ["queue.limits"],
      ["queue.clearRateLimit"],
      ["queue.setRateLimit", { limit: null }],
      ["queue.setConcurrency", { concurrency: null }],
      ["queue.pause"],
      [
        "queue.addJob",
        {
          name: "special",
          data: { nested: { x: "saved" } },
          opts: {
            attempts: 2,
            backoff: { type: "fixed", delay: 100, jitter: 0.25 },
            keepLogs: 12,
            stackTraceLimit: 3,
            sizeLimit: 1024,
            lifo: false,
          },
        },
      ],
      [
        "queue.addJob",
        { name: "made", data: { a: 1 }, opts: { attempts: 4, priority: 5 } },
      ],
      ["job.updateData", { jobId: "one", data: { updated: true } }],
      ["job.byId", { jobId: "one" }],
      ["job.changePriority", { jobId: "one", priority: 3 }],
      ["job.changeDelay", { jobId: "two", runAt: stamp + 800000 }],
      ["job.promote", { jobId: "two" }],
      ["job.removeDeduplication", { jobId: "unique" }],
      ["job.discard", { jobId: "one" }],
      ["job.rerun", { jobId: "one" }],
      ["job.retry", { jobId: "failed-1" }],
      ["job.byId", { jobId: "failed-1" }],
      [
        "job.updateData",
        { jobId: "failed-2", data: { again: true }, retry: true },
      ],
      ["job.bulkRetry", { jobIds: ["failed-3", "absent"] }],
      ["job.bulkRetryByFilter", { status: "failed" }],
      ["job.retry", { jobId: "missing" }],
      ["job.bulkRetry", { jobIds: ["absent"] }],
      ["job.bulkRetryByFilter", { status: "failed" }],
      ["job.remove", { jobId: "three" }],
      ["job.bulkRemove", { jobIds: ["four", "five"] }],
      ["job.bulkRemoveByFilter", { status: "delayed", query: "six" }],
      ["job.bulkRemoveByGroup", { groupId: "absent" }],
      ["job.bulkPromoteByFilter", { status: "delayed" }],
      ["queue.clean", { status: "completed" }],
      ["job.list", { status: "waiting", limit: 20 }],
      ["job.list", { status: "paused", limit: 20 }],
      ["job.search", { query: "saved" }],
      ["job.find", { query: "special" }],
      ["queue.byName"],
      ["queue.resume"],
    ];
    for (const [name, input] of writes) await call(name, input);
    const special = (await a.q.getWaiting()).find((j) => j.name === "special");
    assert.ok(special, "expected an enqueued job with custom options");
    await call("job.byId", { jobId: special.id });
    await call("job.rerun", { jobId: special.id });
    const inspect = async (q) => {
      const jobs = await q.getJobs([
        "waiting",
        "prioritized",
        "delayed",
        "failed",
        "completed",
        "waiting-children",
      ]);
      return Promise.all(
        jobs.map(async (j) => ({
          id: j.id,
          name: j.name,
          data: j.data,
          priority: j.priority,
          state: await j.getState(),
        })),
      );
    };
    equal(
      "job data and state after edits",
      await inspect(a.q),
      await inspect(b.q),
    );
    const opts = { every: 60000 };
    const template = { name: "scheduled", data: { a: 1 } };
    await a.q.upsertJobScheduler("removable", opts, template);
    const client = new Redis(url);
    closers.push(() => client.quit());
    for (const key of await client.keys("bull:alpha:repeat*"))
      await client.copy(key, key, "DB", 1, "REPLACE");
    await client.copy(
      "bull:alpha:delayed",
      "bull:alpha:delayed",
      "DB",
      1,
      "REPLACE",
    );
    await call("scheduler.list");
    await call("scheduler.bulkRemove", { jobSchedulerIds: ["removable"] });
    await call("queue.addJobScheduler", { opts, template });
    await call("scheduler.add", { jobName: "second", every: 60000, data: {} });
    for (const { q } of [a, b]) {
      const jobs = await q.getJobSchedulers();
      assert.equal(jobs.length, 2);
      await q.upsertJobScheduler("stable", opts, template);
    }
    await call("scheduler.update", {
      key: "stable",
      opts: { every: 120000 },
      template,
    });
    const stored = async (q) =>
      (await q.getJobSchedulers())
        .map((row) => {
          const { key, next, offset, ...attrs } = row;
          assert.ok(Number.isFinite(next));
          if (attrs.pattern) return { ...attrs, next };
          return attrs;
        })
        .sort((x, y) => x.name.localeCompare(y.name));
    equal(
      "stored interval, templates and options",
      await stored(a.q),
      await stored(b.q),
    );
    await call("scheduler.update", {
      key: "stable",
      opts: { pattern: "17 14 * * 1-5", tz: "America/Toronto", limit: 8 },
      template: {
        name: "weekdays",
        data: { category: "cron" },
        opts: { attempts: 3 },
      },
    });
    equal(
      "stored cron expression, timezone and next run",
      await stored(a.q),
      await stored(b.q),
    );
    await call("scheduler.remove", { jobSchedulerId: "stable" });
    await call("scheduler.bulkRemove", { jobSchedulerIds: ["absent"] });
    for (const { q } of [a, b])
      for (const { key } of await q.getJobSchedulers())
        await q.removeJobScheduler(key);
    await call("queue.empty");
    await call("job.byId", { jobId: "one" });
    equal(
      "remaining Redis counts",
      await a.q.getJobCounts(),
      await b.q.getJobCounts(),
    );
    assert.equal(seen.size, 48);
    console.log(
      seen.size +
        " procedures, " +
        count +
        " comparisons, " +
        failed +
        " differences",
    );
    if (failed) process.exitCode = 1;
  } finally {
    clearTimeout(timeout);
    await Promise.allSettled(closers.map((stop) => stop()));
    for (const child of children.reverse()) child.kill();
  }
});
