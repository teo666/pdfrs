// How many workers should hold a document? Compares the preview pool's
// policies (window.__pdfrsPoolPolicy, see preview-worker-pool.ts) on real
// files. A measurement, not a check:
//
//   node e2e/pool-policy-bench.mjs [--firefox] file.pdf [file.pdf ...]
//
// For each file and policy, on a fresh page (cold workers, nothing cached),
// what the app does:
// - first screen: 24 thumbnails asked at once (getPreviews, 0.4);
// - background: the next 200 pages, in 25 blocks of 8 one after the other
//   (the app's background pass, BACKGROUND_CHUNK);
// and meanwhile the longest main-thread stall, and how many copies of the
// file went to workers. Files are served over HTTP from Node (Playwright's
// route can't fulfil 100 MB). Vite on port 5195, files on 5196.
import { chromium, firefox } from "playwright";
import { spawn } from "node:child_process";
import { createReadStream, statSync } from "node:fs";
import { createServer } from "node:http";
import path from "node:path";
import { fileURLToPath } from "node:url";

const args = process.argv.slice(2);
const engine = args[0] === "--firefox" ? (args.shift(), firefox) : chromium;
const files = args.map((file) => path.resolve(file));
if (files.length === 0) {
  console.error("usage: node e2e/pool-policy-bench.mjs [--firefox] file.pdf [file.pdf ...]");
  process.exit(1);
}

const MB = 1_000_000;
const ALL_POLICIES = [
  ["budget only", { kind: "budget" }],
  ["1 worker", { kind: "fixed", copies: 1 }],
  ["2 workers", { kind: "fixed", copies: 2 }],
  ["4 workers", { kind: "fixed", copies: 4 }],
  ["8 workers", { kind: "fixed", copies: 8 }],
  ["ramp 2→, 400 MB", { kind: "ramp", start: 2, memory: 400 * MB, backlog: 2 }],
  ["budget→ramp (ships)", { kind: "ramp", start: "budget", memory: 400 * MB, backlog: 2 }],
];
// POLICIES=budget,ramp (prefixes of the names) to run only some.
const POLICIES = process.env.POLICIES
  ? ALL_POLICIES.filter(([name]) => process.env.POLICIES.split(",").some((p) => name.startsWith(p)))
  : ALL_POLICIES;

const wwwRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const vite = spawn(path.join(wwwRoot, "node_modules", ".bin", "vite"), ["--port", "5195", "--strictPort"], {
  cwd: wwwRoot,
  stdio: "ignore",
});
let served = files[0];
const server = createServer((req, res) => {
  res.writeHead(200, {
    "Content-Type": "application/pdf",
    "Content-Length": statSync(served).size,
    "Access-Control-Allow-Origin": "*",
  });
  createReadStream(served).pipe(res);
}).listen(5196);

async function waitForServer(url) {
  for (let i = 0; i < 100; i++) {
    if (await fetch(url).then((r) => r.ok, () => false)) return;
    await new Promise((r) => setTimeout(r, 300));
  }
  throw new Error(`no server at ${url}`);
}

try {
  await waitForServer("http://localhost:5195/model-test.html");
  const browser = await engine.launch();
  for (const file of files) {
    served = file;
    console.log(`\n${engine.name()}, ${path.basename(file)}: ${(statSync(file).size / MB).toFixed(1)} MB`);
    console.log("  policy              first 24   next 200 (8 at a time)   longest stall   copies");
    for (const [name, policyValue] of POLICIES) {
      const page = await browser.newPage();
      page.on("pageerror", (err) => console.error("pageerror:", err.message));
      await page.addInitScript((p) => (window.__pdfrsPoolPolicy = p), policyValue);
      await page.goto("http://localhost:5195/model-test.html", { waitUntil: "networkidle" });
      await page.waitForFunction(() => Boolean(window.__pdfModel));
      const r = await page.evaluate(async (fixture) => {
        const { PdfDocument } = window.__pdfModel;
        const bytes = new Uint8Array(await (await fetch("http://localhost:5196/file.pdf")).arrayBuffer());
        // The workers started and the wasm compiled on a small document first
        // (as many as the policy lets it use): the app pays that once.
        const small = await (await fetch(`/@fs${fixture}`)).arrayBuffer();
        await (await PdfDocument.open(new Uint8Array(small))).getPreviews(0.1);
        window.__pdfrsPoolCopies = {}; // only the file's own copies from here
        const doc = await PdfDocument.open(bytes);
        const count = doc.getPageCount();
        let stall = 0;
        let last = performance.now();
        const beat = setInterval(() => {
          const now = performance.now();
          stall = Math.max(stall, now - last);
          last = now;
        }, 5);
        const t0 = performance.now();
        await doc.getPreviews(0.4, { range: { start: 1, end: Math.min(24, count) } });
        const first = performance.now() - t0;
        const t1 = performance.now();
        for (let start = 25; start <= Math.min(224, count); start += 8) {
          await doc.getPreviews(0.4, { range: { start, end: Math.min(start + 7, count) } });
        }
        const rest = performance.now() - t1;
        clearInterval(beat);
        const copies = Object.values(window.__pdfrsPoolCopies ?? {});
        return { first, rest, stall, copies: copies.length ? Math.max(...copies) : 0 };
      }, path.resolve(wwwRoot, "../tests/fixtures/ten_pages.pdf"));
      console.log(
        `  ${name.padEnd(18)} ${String(Math.round(r.first)).padStart(6)} ms ${String(Math.round(r.rest)).padStart(10)} ms ${String(Math.round(r.stall)).padStart(18)} ms ${String(r.copies).padStart(8)}`,
      );
      await page.close();
    }
  }
  await browser.close();
} finally {
  server.close();
  vite.kill();
}
