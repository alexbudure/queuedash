// Regenerate with the workspace lockfile. See enqueue.rs and v5.rs for
// options and pause protocols that the Rust driver cannot represent.
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";

const require = createRequire(
  new URL("../../../api/package.json", import.meta.url),
);
const license = readFileSync(new URL("LICENSE-BullMQ", import.meta.url), "utf8");
for (const [pkg, version, name, keys] of [
  ["bullmq", "6.7.7", "addStandardJob", 9],
  ["bullmq", "6.7.7", "addPrioritizedJob", 9],
  ["bullmq", "6.7.7", "addDelayedJob", 6],
  ["bullmq-v5", "5.71.0", "addStandardJob", 9],
  ["bullmq-v5", "5.71.0", "pause", 7],
  ["bullmq-v5", "5.71.0", "changePriority", 7],
  ["bullmq-v5", "5.71.0", "promote", 9],
  ["bullmq-v5", "5.71.0", "reprocessJob", 8],
]) {
  if (
    require(pkg + "/package.json").version !== version ||
    readFileSync(require.resolve(pkg + "/LICENSE"), "utf8") !== license
  ) {
    throw new Error("Review BullMQ version and license before updating scripts");
  }
  const script = require(
    pkg + "/dist/cjs/scripts/" + name + "-" + keys + ".js",
  )[name];
  const dir = pkg === "bullmq-v5" ? "v5/" : "";
  writeFileSync(
    new URL(dir + name + ".lua", import.meta.url),
    script.content.replace(/[ \t]+$/gm, ""),
  );
}
