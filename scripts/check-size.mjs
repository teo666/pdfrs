// How big the wasm binaries are, against size-budget.json: a Markdown table
// (raw and gzip -9, for the CI job summary) on stdout, and a non-zero exit if
// one is over its budget. Run after ./scripts/build-npm-package.sh:
//
//   node scripts/check-size.mjs
//
// The budgets started about 5% above the sizes of December 2026 (core 1.21
// MB, full 4.87 MB). Raise one on purpose, in the commit that makes the
// binary bigger, saying why.
import { readFileSync } from "node:fs";
import { gzipSync } from "node:zlib";
import { fileURLToPath } from "node:url";
import { join } from "node:path";

const root = join(fileURLToPath(new URL(".", import.meta.url)), "..");
const budget = JSON.parse(readFileSync(join(root, "size-budget.json"), "utf8"));
const mb = (bytes) => `${(bytes / 1_000_000).toFixed(2)} MB`;

let over = false;
console.log("| File | Size | gzip -9 | Budget |");
console.log("| --- | --- | --- | --- |");
for (const [file, limit] of Object.entries(budget)) {
  const bytes = readFileSync(join(root, file));
  const gzip = gzipSync(bytes, { level: 9 }).length;
  const fits = bytes.length <= limit;
  if (!fits) over = true;
  console.log(`| ${file} | ${mb(bytes.length)} | ${mb(gzip)} | ${mb(limit)} ${fits ? "" : "**over**"} |`);
}
if (over) {
  console.error("A wasm binary is over its budget in size-budget.json.");
  process.exit(1);
}
