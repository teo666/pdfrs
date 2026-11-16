// pdfrs against pdf.js on the same PDF, in the same browser. A measurement,
// not a check:
//
//   node e2e/pdfjs-compare-bench.mjs [--firefox] [--gpu] path/to/pdfjs-dist path/to/file.pdf [pages]
//
// Chromium by default; --firefox runs Playwright's Firefox
// (`playwright install firefox` once). Headless Chromium draws in software
// (SwiftShader); --gpu opens real browser windows, which use the GPU. The
// WebGL renderer printed with the results says which one ran.
//
// `path/to/pdfjs-dist` is an unpacked pdfjs-dist package (for example
// `npm pack pdfjs-dist@6.3.289 && tar xzf pdfjs-dist-*.tgz`, then the
// `package` folder): pdf.js is not a dependency of this repository.
//
// Both engines start cold on the same bytes, and each case is the time a user
// waits:
// - open: pdfrs, the editor model reading the whole file (PdfDocument.open,
//   paid on top of the thumbnails); pdf.js, getDocument (its only reading);
// - first: from the bytes to the first thumbnail ready;
// - thumbnails: the first `pages` pages (default 24) at the thumbnail scale,
//   pdfrs through the app's worker pool (renderPagesInParallel) and as
//   ready-to-show bitmaps (the PNG decoded), pdf.js drawn into canvases;
// - big page: page 1 at the scale of the page viewer; for pdfrs also through
//   the editor model, as a PNG (getPreview) and as a bitmap (getPageImage).
// pdf.js runs twice: one page after the other (the way the extension that
// started this does it) and all pages requested at once.
// Starts its own Vite dev server on port 5191, like preview-bench.mjs.
import { chromium, firefox } from "playwright";
import { spawn } from "node:child_process";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const args = process.argv.slice(2);
const flag = (name) => (args[0] === name ? (args.shift(), true) : false);
const engine = flag("--firefox") ? firefox : chromium;
const headless = !flag("--gpu");
const pdfjsRoot = args[0] && path.resolve(args[0]);
const file = args[1] && path.resolve(args[1]);
if (!pdfjsRoot || !file) {
  console.error("usage: node e2e/pdfjs-compare-bench.mjs [--firefox] [--gpu] path/to/pdfjs-dist path/to/file.pdf [pages]");
  process.exit(1);
}
const pages = Number(args[2] ?? 24);
const THUMB = 0.4;
const BIG = 1.5;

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

const types = { ".mjs": "text/javascript", ".js": "text/javascript", ".wasm": "application/wasm" };

// A fresh page per run, so that no engine finds the other's work (or its own
// earlier run) already done.
async function fresh(browser, pdf) {
  const page = await browser.newPage();
  page.on("pageerror", (err) => console.error("pageerror:", err.message));
  await page.route("**/bench.pdf", (route) => route.fulfill({ body: pdf, contentType: "application/pdf" }));
  await page.route("**/__pdfjs/**", async (route) => {
    const rel = decodeURIComponent(new URL(route.request().url()).pathname.replace(/^\/__pdfjs\//, ""));
    const body = await readFile(path.join(pdfjsRoot, rel));
    route.fulfill({ body, contentType: types[path.extname(rel)] ?? "application/octet-stream" });
  });
  // PDFRS_COPY_BUDGET (bytes): how much of a document the preview pool may
  // copy to its workers, in place of its own threshold - to try others.
  if (process.env.PDFRS_COPY_BUDGET) {
    await page.addInitScript((budget) => (window.__pdfrsPreviewCopyBudget = budget), Number(process.env.PDFRS_COPY_BUDGET));
  }
  await page.goto(baseUrl, { waitUntil: "networkidle" });
  await page.waitForFunction(() => Boolean(window.__pdfModel));
  return page;
}

async function runPdfrs(browser, pdf, workers) {
  const page = await fresh(browser, pdf);
  const result = await page.evaluate(
    async ({ pages, THUMB, BIG, workers }) => {
      const { PdfDocument, renderPagesInParallel } = window.__pdfModel;
      const bytes = new Uint8Array(await (await fetch("/bench.pdf")).arrayBuffer());
      const count = (await PdfDocument.open(bytes.slice())).getPageCount();
      // What the editor itself pays to open the file (lopdf reading it all),
      // on top of the thumbnails; the first open above compiled the wasm.
      const openStart = performance.now();
      await PdfDocument.open(bytes.slice());
      const open = performance.now() - openStart;
      const list = Array.from({ length: Math.min(pages, count) }, (_, i) => i + 1);
      const show = (png) => createImageBitmap(new Blob([png], { type: "image/png" }));

      // Workers started and the wasm compiled on another document: the app
      // does this once, at start-up, before any file is opened.
      await renderPagesInParallel(bytes.slice(), [1], 0.1, () => {}, workers);

      const start = performance.now();
      let first;
      const shown = [];
      await renderPagesInParallel(bytes, list, THUMB, (_, png) => {
        shown.push(show(png).then((bitmap) => {
          first ??= performance.now() - start;
          bitmap.close();
        }));
      }, workers);
      await Promise.all(shown);
      const thumbs = performance.now() - start;

      const bigStart = performance.now();
      let big;
      await renderPagesInParallel(bytes, [1], BIG, (_, png) => { big = png; }, workers);
      (await show(big)).close();
      return { count, n: list.length, open, first, thumbs, big: performance.now() - bigStart, pool: window.__pdfrsLastPreviewPoolSize };
    },
    { pages, THUMB, BIG, workers },
  );
  await page.close();
  return result;
}

// The big page through the editor model, cold (a fresh page, a document
// the workers don't hold yet, read on a first small page): as a PNG decoded
// for showing (getPreview), or as an ImageBitmap from raw pixels
// (getPageImage), what the app's page viewer uses.
async function runPdfrsBig(browser, pdf, as) {
  const page = await fresh(browser, pdf);
  const ms = await page.evaluate(
    async ({ BIG, as }) => {
      const { PdfDocument } = window.__pdfModel;
      const bytes = new Uint8Array(await (await fetch("/bench.pdf")).arrayBuffer());
      const doc = await PdfDocument.open(bytes);
      await doc.getPreview(2, 0.1);
      const start = performance.now();
      if (as === "bitmap") await doc.getPageImage(1, BIG);
      else (await createImageBitmap(new Blob([(await doc.getPreview(1, BIG)).png], { type: "image/png" }))).close();
      return performance.now() - start;
    },
    { BIG, as },
  );
  await page.close();
  return ms;
}

async function runPdfjs(browser, pdf, sequential) {
  const page = await fresh(browser, pdf);
  const result = await page.evaluate(
    async ({ pages, THUMB, BIG, sequential }) => {
      const pdfjs = await import("/__pdfjs/build/pdf.mjs");
      pdfjs.GlobalWorkerOptions.workerSrc = "/__pdfjs/build/pdf.worker.mjs";
      const bytes = new Uint8Array(await (await fetch("/bench.pdf")).arrayBuffer());
      const options = {
        wasmUrl: "/__pdfjs/wasm/",
        cMapUrl: "/__pdfjs/cmaps/",
        cMapPacked: true,
        standardFontDataUrl: "/__pdfjs/standard_fonts/",
        iccUrl: "/__pdfjs/iccs/",
      };

      // Worker started and its code compiled on a throwaway document, as for
      // pdfrs: a viewer pays this once.
      const warm = pdfjs.getDocument({ ...options, data: bytes.slice() });
      await warm.promise;
      await warm.destroy();

      const draw = async (doc, n, scale) => {
        const p = await doc.getPage(n);
        const viewport = p.getViewport({ scale });
        const canvas = document.createElement("canvas");
        canvas.width = Math.ceil(viewport.width);
        canvas.height = Math.ceil(viewport.height);
        await p.render({ canvas, viewport }).promise;
        p.cleanup();
      };

      const start = performance.now();
      const task = pdfjs.getDocument({ ...options, data: bytes });
      const doc = await task.promise;
      const open = performance.now() - start;
      const list = Array.from({ length: Math.min(pages, doc.numPages) }, (_, i) => i + 1);
      let first;
      const timed = (n) => draw(doc, n, THUMB).then(() => { first ??= performance.now() - start; });
      if (sequential) for (const n of list) await timed(n);
      else await Promise.all(list.map(timed));
      const thumbs = performance.now() - start;

      const bigStart = performance.now();
      await draw(doc, 1, BIG);
      const big = performance.now() - bigStart;
      const count = doc.numPages;
      await task.destroy();
      return { count, n: list.length, open, first, thumbs, big };
    },
    { pages, THUMB, BIG, sequential },
  );
  await page.close();
  return result;
}

try {
  await waitForServer(baseUrl, 20_000);
  const browser = await engine.launch({ headless });
  const probe = await browser.newPage();
  const renderer = await probe.evaluate(() => {
    const gl = document.createElement("canvas").getContext("webgl");
    const info = gl?.getExtension("WEBGL_debug_renderer_info");
    return gl ? gl.getParameter(info ? info.UNMASKED_RENDERER_WEBGL : gl.RENDERER) : "no WebGL";
  });
  await probe.close();
  const pdf = await readFile(file);
  const rows = [
    ["pdfrs, app pool", await runPdfrs(browser, pdf, undefined)],
    ["pdfrs, 1 worker", await runPdfrs(browser, pdf, 1)],
    ["pdf.js, one by one", await runPdfjs(browser, pdf, true)],
    ["pdf.js, all at once", await runPdfjs(browser, pdf, false)],
  ];
  const bigPng = await runPdfrsBig(browser, pdf, "png");
  const bigBitmap = await runPdfrsBig(browser, pdf, "bitmap");
  const { count, n } = rows[0][1];
  console.log(`${engine.name()}${headless ? "" : " (windows)"}, GPU: ${renderer}`);
  console.log(`${path.basename(file)}: ${(pdf.length / 1e6).toFixed(1)} MB, ${count} pages; ${n} thumbnails at ${THUMB}, page 1 at ${BIG}`);
  console.log("                        open    first   thumbnails   per page   big page");
  for (const [name, r] of rows) {
    const extra = r.pool ? ` (${r.pool} workers)` : "";
    console.log(
      `  ${name.padEnd(20)} ${String(Math.round(r.open)).padStart(5)} ms ${String(Math.round(r.first)).padStart(5)} ms ${String(Math.round(r.thumbs)).padStart(8)} ms ${(r.thumbs / r.n).toFixed(1).padStart(7)} ms ${String(Math.round(r.big)).padStart(7)} ms${extra}`,
    );
  }
  console.log(`  pdfrs big page, editor model: as PNG ${Math.round(bigPng)} ms, as bitmap ${Math.round(bigBitmap)} ms`);
  await browser.close();
} finally {
  vite.kill();
}
