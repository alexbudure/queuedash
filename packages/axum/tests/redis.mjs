// Start an isolated, ephemeral server. Never use the application's Redis.
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { createInterface } from "node:readline";
import { pathToFileURL } from "node:url";

export async function withRedis(run) {
  const host = "127.0.0.1";
  const socket = createServer().listen(0, host);
  await once(socket, "listening");
  const { port } = socket.address();
  socket.close();
  await once(socket, "close");
  const dir = await mkdtemp(join(tmpdir(), "queuedash-test-"));
  const server = spawn(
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
    { stdio: ["ignore", "pipe", "inherit"] },
  );
  const timer = setTimeout(() => server.kill(), 15000);
  try {
    for await (const line of createInterface({ input: server.stdout })) {
      if (line.includes("Ready to accept connections")) {
        clearTimeout(timer);
        return await run({ port, url: "redis://" + host + ":" + port });
      }
    }
    throw new Error("Redis exited before becoming ready");
  } finally {
    clearTimeout(timer);
    if (server.exitCode === null && server.signalCode === null && server.kill())
      await once(server, "exit");
    await rm(dir, { recursive: true, force: true });
  }
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  await withRedis(async ({ url }) => {
    const tests = spawn(
      "cargo",
      ["test", "--locked", "--", "--ignored", "--test-threads=1"],
      { stdio: "inherit", env: { ...process.env, TEST_REDIS_URL: url } },
    );
    const [code] = await once(tests, "exit");
    process.exitCode = code ?? 1;
  });
}
