// How long previews take on a real PDF, through the editor model as the app
// uses it (pages drawn by pdf.js, render/pdfjs-renderer.ts). A measurement,
// not a check:
//
//   node e2e/preview-bench.mjs [--firefox] path/to/file.pdf [pages]
//
// Starts its own Vite dev server on port 5191, and a fresh page per run:
// - first: from the bytes to the first thumbnail (PNG at 0.4), the file
//   opened by pdf.js on the way;
// - thumbnails: the first `pages` pages (default 24) at 0.4, all asked at once;
// - big page: page 1 at 1.5 as an ImageBitmap (getPageImage, the viewer's),
//   on a document pdf.js has already opened.
// Chromium by default; --firefox runs Playwright's Firefox
// (`playwright install firefox` once).
import { chromium, firefox } from "playwright";
import { spawn } from "node:child_process";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const args = process.argv.slice(2);
const engine = args[0] === "--firefox" ? (args.shift(), firefox) : chromium;
const file = args[0] && path.resolve(args[0]);
if (!file) {
  console.error("usage: node e2e/preview-bench.mjs [--firefox] path/to/file.pdf [pages]");
  process.exit(1);
}
const perRun = Number(args[1] ?? 24);

const wwwRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const port = 5191;
const baseUrl = `http://localhost:${port}/model-test.html`;
const vite = spawn(path.join(wwwRoot, "node_modules", ".bin", "vite"), ["--port", String(port), "--strictPort"], {
  cwd: wwwRoot,
  stdio: "ignore",
});

async function waitForServer(url, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    if (await fetch(url).then((res) => res.ok, () => false)) return;
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
  throw new Error(`Timed out waiting for dev server at ${url}`);
}

try {
  await waitForServer(baseUrl, 20_000);
  const browser = await engine.launch();
  const page = await browser.newPage();
  page.on("pageerror", (err) => console.error("pageerror:", err.message));
  const pdf = await readFile(file);
  await page.route("**/bench.pdf", (route) => route.fulfill({ body: pdf, contentType: "application/pdf" }));
  await page.goto(baseUrl, { waitUntil: "networkidle" });
  await page.waitForFunction(() => Boolean(window.__pdfModel));

  const result = await page.evaluate(async (perRun) => {
    const { PdfDocument } = window.__pdfModel;
    const bytes = new Uint8Array(await (await fetch("/bench.pdf")).arrayBuffer());

    // pdf.js's worker started and its code compiled on another copy: the
    // app pays this once, on the first file.
    const warm = await PdfDocument.open(bytes.slice());
    await warm.getPreview(1, 0.1);

    const doc = await PdfDocument.open(bytes);
    const count = doc.getPageCount();
    const start = performance.now();
    let first;
    await doc.getPreviews(0.4, {
      range: { start: 1, end: Math.min(perRun, count) },
      onPreview: () => (first ??= performance.now() - start),
    });
    const thumbs = performance.now() - start;

    const bigStart = performance.now();
    await doc.getPageImage(1, 1.5);
    const big = performance.now() - bigStart;
    return { count, n: Math.min(perRun, count), first, thumbs, big };
  }, perRun);

  const mb = (pdf.length / 1e6).toFixed(1);
  console.log(`${engine.name()}, ${path.basename(file)}: ${mb} MB, ${result.count} pages`);
  console.log(
    `  first ${Math.round(result.first)} ms, ${result.n} thumbnails ${Math.round(result.thumbs)} ms ` +
      `(${(result.thumbs / result.n).toFixed(1)} ms/page), big page ${Math.round(result.big)} ms`,
  );
  await browser.close();
} finally {
  vite.kill();
}
