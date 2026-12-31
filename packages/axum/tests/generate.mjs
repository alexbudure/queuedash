// Regenerate from the built API. No JS or TypeScript is required by Cargo.
import { readFile, writeFile } from "node:fs/promises";
import { createRequire } from "node:module";

import { appRouter } from "../../api/dist/main.mjs";
const require = createRequire(
  new URL("../../api/package.json", import.meta.url),
);
const { z } = require("zod");
const client = JSON.parse(
  await readFile(new URL("../../client/package.json", import.meta.url)),
);
const ui = JSON.parse(
  await readFile(new URL("../../ui/package.json", import.meta.url)),
);
const lib = await readFile(new URL("../src/lib.rs", import.meta.url), "utf8");
if (
  client.version !== ui.version ||
  !lib.includes('pub const UI_VERSION: &str = "' + client.version + '";')
)
  throw new Error("Review the client protocol and update UI_VERSION");
const manifest = {};
for (const [path, procedure] of Object.entries(appRouter._def.procedures)) {
  const { inputs, type } = procedure._def;
  if (inputs.length > 1) throw new Error(path);
  const schema = inputs.length
    ? z.toJSONSchema(inputs[0], { io: "input", unrepresentable: "any" })
    : null;
  if (schema) delete schema.$schema;
  manifest[path] = { type, schema };
}
const out = (file, data) =>
  writeFile(new URL("../src/" + file, import.meta.url), data);
await out("procedures.json", JSON.stringify(manifest, null, 2) + "\n");
const favicon = await readFile(
  new URL("../../api/src/server-adapters/favicon.ts", import.meta.url),
  "utf8",
);
await out(
  "favicon.txt",
  JSON.parse(favicon.split("QUEUEDASH_FAVICON =")[1].trim().replace(/;$/, "")) +
    "\n",
);
