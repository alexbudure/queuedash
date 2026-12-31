#!/usr/bin/env node
// From the repository root, with Redis, Rust, pnpm and Node 22 available:
//   pnpm install --frozen-lockfile
//   pnpm --filter '@queuedash/client...' build
//   cargo build --locked --manifest-path packages/axum/Cargo.toml --example conformance
//   browser=$(mktemp -d)
//   npm install --prefix "$browser" playwright@1.66.1
//   "$browser/node_modules/.bin/playwright" install chromium
//   NODE_PATH="$browser/node_modules" node packages/axum/tests/browser.mjs
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, readFile, readdir, rm } from "node:fs/promises";
import { createServer } from "node:http";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const { chromium } = createRequire(import.meta.url)("playwright");
const { Queue } = createRequire(
  new URL("../../api/package.json", import.meta.url),
)("bullmq");
const client = await readFile(
  new URL("../../client/dist/main.mjs", import.meta.url),
);
const { version } = JSON.parse(
  await readFile(new URL("../../client/package.json", import.meta.url)),
);
const ui = new URL("../../ui/dist/", import.meta.url);
const files = new Map([
  [
    "/@queuedash/client@" + version + "/dist/main.mjs",
    ["text/javascript", client],
  ],
  [
    "/@queuedash/ui@" + version + "/dist/styles.css",
    ["text/css", await readFile(new URL("styles.css", ui))],
  ],
]);
for (const font of await readdir(new URL("fonts/", ui))) {
  if (font.endsWith(".woff2"))
    files.set("/@queuedash/ui@" + version + "/dist/fonts/" + font, [
      "font/woff2",
      await readFile(new URL("fonts/" + font, ui)),
    ]);
}
const assets = createServer((req, res) => {
  const file = files.get(req.url);
  if (!file) {
    res.writeHead(404).end();
    return;
  }
  res
    .writeHead(200, {
      "Content-Type": file[0],
      "Access-Control-Allow-Origin": "*",
    })
    .end(file[1]);
});
const host = "127.0.0.1";
const dir = await mkdtemp(join(tmpdir(), "queuedash-browser-"));
const children = [];
let browser, queue;
async function start(cmd, args, env, ready) {
  const child = spawn(cmd, args, { env, stdio: ["ignore", "pipe", "inherit"] });
  children.push(child);
  const timer = setTimeout(() => child.kill(), 15000);
  try {
    const lines = createInterface({ input: child.stdout });
    for await (const line of lines) if (ready.test(line)) return line;
    throw new Error(cmd + " exited before becoming ready");
  } finally {
    clearTimeout(timer);
  }
}
try {
  assets.listen(0, host);
  await once(assets, "listening");
  const assetOrigin = "http://" + host + ":" + assets.address().port;
  const reservation = createServer().listen(0, host);
  await once(reservation, "listening");
  const port = reservation.address().port;
  reservation.close();
  await once(reservation, "close");
  await start(
    "redis-server",
    [
      "--dir",
      dir,
      "--bind",
      host,
      "--port",
      String(port),
      "--save",
      "",
      "--appendonly",
      "no",
    ],
    process.env,
    /Ready to accept connections/,
  );
  const binary =
    process.env.QUEUEDASH_EXAMPLE ??
    fileURLToPath(
      new URL("../target/debug/examples/conformance", import.meta.url),
    );
  const origin = await start(
    binary,
    [],
    {
      ...process.env,
      TEST_REDIS_URL: "redis://" + host + ":" + port,
      TEST_ASSETS: assetOrigin,
    },
    /^http:\/\/127\.0\.0\.1:\d+$/,
  );
  queue = new Queue("alpha", { connection: { host, port } });
  await queue.add(
    "browser-job",
    { value: "browser-content" },
    { jobId: "smoke" },
  );
  browser = await chromium.launch({
    executablePath: process.env.CHROMIUM_PATH,
  });
  const page = await browser.newPage({
    viewport: { width: 1440, height: 900 },
  });
  page.setDefaultTimeout(8000);
  const failures = [];
  page.on("pageerror", (err) => failures.push(err.message));
  page.on("response", (res) => {
    if (
      (res.url().startsWith(origin + "/admin/queues/trpc/") ||
        res.url().startsWith(assetOrigin + "/")) &&
      !res.ok()
    )
      failures.push(res.status() + " " + res.url());
  });
  await page.route("**/*", (route) =>
    [origin, assetOrigin].includes(new URL(route.request().url()).origin)
      ? route.continue()
      : route.abort(),
  );
  const button = (name) => page.getByRole("button", { name, exact: true });
  await page.goto(origin + "/admin/queues/");
  await page.getByLabel("Username", { exact: true }).fill("test");
  await page.locator("input[name=password]").fill("test:pass");
  await button("Sign in").click();
  await page
    .getByRole("link", { name: "Test alpha", exact: true })
    .first()
    .click();
  await page.locator('button[aria-label="Waiting, 1"]').click();
  await page
    .getByText("browser-job", { exact: true })
    .filter({ visible: true })
    .first()
    .waitFor();
  await button("Pause").click();
  await button("Resume").waitFor();
  assert.equal(await queue.isPaused(), true);
  await button("Resume").click();
  await button("Pause").waitFor();
  assert.equal(await queue.isPaused(), false);
  await button("Sign out").click();
  await button("Sign in").waitFor();
  await page.reload();
  await button("Sign in").waitFor();
  assert.deepEqual(failures, []);
  console.log(
    "Browser passed: login, job list, pause/resume, logout and reload",
  );
} catch (error) {
  if (browser) {
    const page = browser.contexts()[0]?.pages()[0];
    if (page)
      console.error(
        await page
          .locator("body")
          .ariaSnapshot()
          .catch(() => null),
      );
  }
  throw error;
} finally {
  await browser?.close();
  await queue?.close();
  assets.close();
  for (const child of children.reverse()) {
    if (child.exitCode === null && child.signalCode === null && child.kill())
      await once(child, "exit");
  }
  await rm(dir, { recursive: true, force: true });
}
