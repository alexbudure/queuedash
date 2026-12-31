// Regenerate from the lockfile after installing the QueueDash workspace.
// The Rust driver currently drops several scheduler template options and
// does not expose the legacy repeatable job removal script.
import { readFileSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";

const require = createRequire(
  new URL("../../../api/package.json", import.meta.url),
);
const file = (name) => new URL(name, import.meta.url);
const license = readFileSync(require.resolve("bullmq/LICENSE"), "utf8");
for (const [pkg, version, name, keys] of [
  ["bullmq", "6.7.7", "addJobScheduler", 11],
  ["bullmq-v5", "5.71.0", "removeRepeatable", 3],
]) {
  if (
    require(pkg + "/package.json").version !== version ||
    readFileSync(require.resolve(pkg + "/LICENSE"), "utf8") !== license
  ) {
    throw new Error(
      "Review BullMQ version and license before updating scripts",
    );
  }
  const script = require(
    pkg + "/dist/cjs/scripts/" + name + "-" + keys + ".js",
  )[name];
  writeFileSync(file(name + ".lua"), script.content.replace(/[ \t]+$/gm, ""));
}
writeFileSync(file("LICENSE-BullMQ"), license);
