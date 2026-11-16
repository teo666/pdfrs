// Page rendering with pdf.js (Mozilla's renderer, the one Firefox uses):
// thumbnails as PNG, a page shown big as an ImageBitmap. The wasm engine only
// edits; drawing is pdf.js's job, measured 2-4x faster on a page shown big
// than the Rust renderer it replaces (www/e2e/preview-bench.mjs).
//
// pdf.js reads each document in its own worker (one PDFWorker shared by
// every document here) and draws on the main thread, the way it is meant
// to: draws are queued, a few at a time, so the interface keeps breathing.
//
// A document is known by its bytes' identity, as everywhere in the model: the
// same Uint8Array is the same document, and must not be changed in place
// after rendering from it (PdfDocument never does: a new baseline is a new
// buffer). pdf.js takes over (transfers) the buffer it is given, so it gets
// a copy, once per document; a few documents stay open, most recently used
// last, and all are let go after a while with nothing to draw.
import {
  getDocument,
  GlobalWorkerOptions,
  PDFWorker,
  type PDFDocumentLoadingTask,
  type PDFDocumentProxy,
} from "pdfjs-dist";
import pdfjsWorkerUrl from "pdfjs-dist/build/pdf.worker.min.mjs?url";

declare global {
  interface Window {
    // For the tests: how many times a document was opened by pdf.js (once
    // per baseline, not once per page).
    __pdfrsRendererOpened?: number;
  }
}

/** Documents kept open at once. */
const OPEN_DOCUMENTS = 3;
/** Draws on the main thread at the same time: pdf.js reads ahead in its worker meanwhile. 8 measured best (www/e2e/preview-bench.mjs: 24 thumbnails in ~105-125 ms against ~205-285 with 2). */
const CONCURRENT_DRAWS = 8;
/** With nothing to draw for this long, every document is let go. */
const RELEASE_AFTER_MS = 20_000;

export interface RendererOptions {
  /**
   * Where pdf.js finds its data files, with a trailing slash: `wasm/`,
   * `cmaps/`, `standard_fonts/` and `iccs/` under it, as `pdfjs-dist` ships
   * them (the `pdfjsAssets()` Vite plugin, `pdfrs-editor/vite-plugin`,
   * serves and emits them at `pdfjs/`). Default: `pdfjs/` next to the page.
   */
  assetsUrl?: string | URL;
}

let assetsBase: URL | undefined;

/** Sets where pdf.js finds its data files (see RendererOptions). Call it before the first render. */
export function configureRenderer(options: RendererOptions): void {
  if (options.assetsUrl !== undefined) assetsBase = new URL(options.assetsUrl, document.baseURI);
}

function assets(): URL {
  return (assetsBase ??= new URL("pdfjs/", document.baseURI));
}

let worker: PDFWorker | undefined;
function sharedWorker(): PDFWorker {
  if (!worker) {
    GlobalWorkerOptions.workerSrc = pdfjsWorkerUrl;
    worker = new PDFWorker();
  }
  return worker;
}

interface Open {
  task: PDFDocumentLoadingTask;
  document: Promise<PDFDocumentProxy>;
}

/** Open documents by bytes, most recently used last. */
const open = new Map<Uint8Array, Open>();
let releaseTimer: ReturnType<typeof setTimeout> | undefined;

function close(bytes: Uint8Array): void {
  const entry = open.get(bytes);
  open.delete(bytes);
  if (entry) void entry.task.destroy().catch(() => {});
}

function documentFor(bytes: Uint8Array): Promise<PDFDocumentProxy> {
  let entry = open.get(bytes);
  if (entry) {
    open.delete(bytes);
  } else {
    const base = assets();
    const task = getDocument({
      // A copy: pdf.js transfers what it is given to its worker.
      data: bytes.slice(),
      worker: sharedWorker(),
      // Explicit: pdf.js would turn it off by itself for an extension's own
      // URLs (chrome-extension://...), and wasm and colour profiles with it.
      useWorkerFetch: true,
      wasmUrl: new URL("wasm/", base).href,
      cMapUrl: new URL("cmaps/", base).href,
      cMapPacked: true,
      standardFontDataUrl: new URL("standard_fonts/", base).href,
      iccUrl: new URL("iccs/", base).href,
    });
    entry = { task, document: task.promise };
    entry.document.catch(() => {
      if (open.get(bytes) === entry) open.delete(bytes);
    });
    window.__pdfrsRendererOpened = (window.__pdfrsRendererOpened ?? 0) + 1;
  }
  open.set(bytes, entry);
  for (const kept of [...open.keys()]) {
    if (open.size <= OPEN_DOCUMENTS) break;
    close(kept);
  }
  return entry.document;
}

/** Lets go of every open document (they are opened again when needed). */
export function releaseRenderer(): void {
  for (const bytes of [...open.keys()]) close(bytes);
}

// --- The queue of draws ------------------------------------------------------

let drawing = 0;
const waiting: Array<() => void> = [];

// A macrotask without setTimeout's 4 ms clamp on nested timers: events and
// paints still get their turn between two draws.
const channel = new MessageChannel();
const yielded: Array<() => void> = [];
channel.port1.onmessage = () => yielded.shift()?.();
function afterYield(callback: () => void): void {
  yielded.push(callback);
  channel.port2.postMessage(null);
}

async function turn<T>(draw: () => Promise<T>): Promise<T> {
  clearTimeout(releaseTimer);
  if (drawing >= CONCURRENT_DRAWS) await new Promise<void>((resolve) => waiting.push(resolve));
  drawing += 1;
  try {
    return await draw();
  } finally {
    drawing -= 1;
    const next = waiting.shift();
    // Let the main thread breathe (events, paints) before the next draw.
    if (next) afterYield(next);
    else if (drawing === 0) releaseTimer = setTimeout(releaseRenderer, RELEASE_AFTER_MS);
  }
}

/**
 * Draws `page` (1-indexed) of `bytes` at `scale` (pixels per point) on a
 * canvas of whole pixels, the size rounded down, onto white. pdf.js shows
 * the page as a reader would: its CropBox, turned by its /Rotate.
 */
async function draw(bytes: Uint8Array, page: number, scale: number): Promise<OffscreenCanvas> {
  const pdf = await documentFor(bytes);
  if (!Number.isInteger(page) || page < 1 || page > pdf.numPages) {
    throw new Error(`page ${page} not found (the document has ${pdf.numPages})`);
  }
  const proxy = await pdf.getPage(page);
  const viewport = proxy.getViewport({ scale });
  const canvas = new OffscreenCanvas(Math.max(1, Math.floor(viewport.width)), Math.max(1, Math.floor(viewport.height)));
  await proxy.render({ canvas: canvas as unknown as HTMLCanvasElement, viewport }).promise;
  proxy.cleanup();
  return canvas;
}

/** Renders `page` of `bytes` at `scale` to a PNG. */
export function renderPng(bytes: Uint8Array, page: number, scale: number): Promise<Uint8Array> {
  return turn(async () => {
    const canvas = await draw(bytes, page, scale);
    return new Uint8Array(await (await canvas.convertToBlob({ type: "image/png" })).arrayBuffer());
  });
}

/** Renders `page` of `bytes` at `scale` to an ImageBitmap, ready to draw: no PNG to encode and decode. */
export function renderBitmap(bytes: Uint8Array, page: number, scale: number): Promise<ImageBitmap> {
  return turn(async () => (await draw(bytes, page, scale)).transferToImageBitmap());
}

/**
 * Renders `pages` (any page numbers, in any order) of `bytes` to PNG at
 * `scale`. `onPage` fires as each one is ready, in whatever order they
 * finish: slot results by page, not by arrival.
 */
export async function renderPages(
  bytes: Uint8Array,
  pages: number[],
  scale: number,
  onPage: (page: number, png: Uint8Array) => void,
): Promise<void> {
  await Promise.all(pages.map((page) => renderPng(bytes, page, scale).then((png) => onPage(page, png))));
}
