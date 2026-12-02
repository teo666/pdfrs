// Renders pages across a small pool of workers - each with its own instance
// of the wasm module, all instantiated from the same precompiled binaries
// (see create-pdfrs-worker.ts) - instead of one page at a time on a single
// worker.
//
// The pool is persistent at module scope: workers are created lazily (up to
// the largest pool size any call has asked for) and never torn down, so a
// second call pays no worker/wasm startup cost if the pool is already warm -
// unlike an earlier version of this file, which spun up and `terminate()`d a
// fresh set of workers on every single call.
//
// Each worker also *holds* the documents it renders: a document's bytes are
// sent to a worker once, the first time that worker gets one of its pages,
// and every later page names it by a number instead. Sending the bytes
// means a structured clone, done synchronously on the main thread - for a
// 40 MB scan, ~10 ms of frozen UI per page, which a whole document's worth
// of thumbnails turns into seconds. Holding them costs a copy per worker,
// so each keeps only its last few documents, and lets them all go once the
// pool has had nothing to do for a while.
//
// A worker also reads each document it holds only once (a `PreviewDocument`,
// see pdfrs.worker.ts): a page then costs drawing it, not copying and
// parsing the whole file again.
//
// For a big file, though, every extra worker that holds it is one more copy
// made on the main thread and one more reading of the whole file, before
// that worker draws anything: with a 44 MB book and 8 workers, the first
// thumbnail came after 250 ms in Firefox instead of 40 with one worker, and
// 24 thumbnails took twice as long; a 104 MB file took 830 MB of copies. So
// a document starts with only as many workers as COPY_BUDGET allows (see
// copiesAllowed): every worker for small files, two for the big ones. Then,
// while its queue stays long (the app's background pass over a whole
// document), it gets one more worker at a time, up to RAMP_MEMORY of copies:
// by then there's enough work left to pay for the copy (see copiesNow).
// Measured with www/e2e/pool-policy-bench.mjs: same first screen, the
// background pass ~40% faster on a 44 MB book (5 copies), ~27% on a 104 MB
// file (3 copies); small files unchanged.
import { createPdfrsWorker } from "./create-pdfrs-worker";
import type { WorkerRequest, WorkerResponse } from "./worker-protocol";
import type { CropRect } from "../pdf-model/types";
import type { TextRun } from "../pdf-model/text-search";

declare global {
  interface Window {
    // Exposed purely so the e2e smoke test can assert the pool actually ran
    // with more than one worker, without relying on timing.
    __pdfrsLastPreviewPoolSize?: number;
    // How many times a document's bytes were sent to a pool worker, for the
    // tests: once per worker per document, not once per page.
    __pdfrsPreviewBytesSent?: number;
    // For the tests: replaces COPY_BUDGET, to see the limit at work on small files.
    __pdfrsPreviewCopyBudget?: number;
    // For the benchmark: how many workers may hold a document. See PoolPolicy.
    __pdfrsPoolPolicy?: PoolPolicy;
    // For the tests and the benchmark: copies of each document made so far, by key.
    __pdfrsPoolCopies?: Record<number, number>;
  }
}

interface RenderJob {
  bytes: Uint8Array;
  page: number;
  scale: number;
  /**
   * A PNG (thumbnails, cached compactly), an ImageBitmap (a page shown big,
   * see renderPageBitmapOnPool) or where the content is (contentBoundsOnPool).
   */
  kind: "png" | "bitmap" | "bounds" | "text";
  resolve: (result: unknown) => void;
  reject: (err: Error) => void;
}

const MAX_POOL_SIZE = 8;
/**
 * Bytes of a document the pool may copy to its workers in all, with at
 * least MIN_COPIES: a file up to 12 MB goes to all 8 workers, a 24 MB one
 * to 4, anything above 48 MB to 2. Measured with PDFRS_COPY_BUDGET:
 * - a 44 MB book, 24 thumbnails: 117-126 ms with 2 workers, 174-188 with 1,
 *   143-145 with 4, 204-391 with 8 (Chromium and Firefox alike);
 * - a 104 MB file of 10,000 pages, 24 thumbnails then 200: 127 + 469 ms with
 *   2 workers, 135 + 950 with 1, 456 + 262 with 4, 930 + 188 with 8.
 */
const COPY_BUDGET = 96_000_000;
/** Copies of a document that are worth it however big it is: one worker alone draws too slowly. */
const MIN_COPIES = 2;
/**
 * Bytes of a document its workers may hold in all once the ramp has grown
 * (see copiesNow): 400 MB lets a 44 MB book reach 8 copies (it stopped at 5
 * in the measurements, its queue drained first), a 104 MB file 3.
 */
const RAMP_MEMORY = 400_000_000;
/** A worker more only while the document has at least this many jobs waiting per worker holding it. */
const RAMP_BACKLOG = 2;
/** Documents each worker keeps, most recently used last. */
const HELD_PER_WORKER = 2;
/** With nothing to render for this long, the workers let go of every document. */
const RELEASE_AFTER_MS = 20_000;

/** The worker's method for each kind of job. */
const METHOD_OF: Record<RenderJob["kind"], string> = {
  png: "render_held_page",
  bitmap: "render_held_page_bitmap",
  bounds: "content_bounds_held",
  text: "page_text_held",
};

const workers: Worker[] = [];
const idleWorkers: Worker[] = [];
const queue: RenderJob[] = [];
/** What each worker holds, as the main thread decided it: the worker only ever does as told. */
const held = new Map<Worker, number[]>();
// How big each worker's wasm memory was at its last answer.
const wasmOf = new Map<Worker, number>();

// A document is known by its bytes' identity: the same Uint8Array is the same
// document. Callers must not change a buffer in place after rendering from
// it (PdfDocument never does: a new baseline is a new buffer).
const documentKeys = new WeakMap<Uint8Array, number>();
let nextKey = 1;
let releaseTimer: ReturnType<typeof setTimeout> | undefined;

function keyOf(bytes: Uint8Array): number {
  let key = documentKeys.get(bytes);
  if (key === undefined) {
    key = nextKey++;
    documentKeys.set(bytes, key);
  }
  return key;
}

/**
 * How many copies of a document the pool may make. The default is a `ramp`
 * from the budget (see the top of this file); the others are there for
 * www/e2e/pool-policy-bench.mjs, through `window.__pdfrsPoolPolicy`.
 * - `budget`: COPY_BUDGET with at least MIN_COPIES;
 * - `fixed`: always `copies`;
 * - `ramp`: `start` copies (or the budget's), then one more each time the
 *   document's queue is at least `backlog` jobs per holder and every holder
 *   has finished a page since the last copy - up to `memory` bytes of
 *   copies (and the pool).
 */
export type PoolPolicy =
  | { kind: "budget" }
  | { kind: "fixed"; copies: number }
  | { kind: "ramp"; start: number | "budget"; memory: number; backlog: number };

/** Each document's ramp: copies allowed now, and pages finished since the last one was added. */
const ramp = new Map<number, { allowed: number; doneSinceCopy: number }>();

function policy(): PoolPolicy {
  return window.__pdfrsPoolPolicy ?? { kind: "ramp", start: "budget", memory: RAMP_MEMORY, backlog: RAMP_BACKLOG };
}

/** The most copies a document may ever get under the current policy (for sizing the pool). */
function copiesCap(bytes: Uint8Array): number {
  const now = policy();
  if (now.kind === "fixed") return Math.max(1, Math.min(MAX_POOL_SIZE, now.copies));
  if (now.kind === "ramp") {
    // A test budget (window.__pdfrsPreviewCopyBudget) is a hard limit: no ramp past it.
    const memory = window.__pdfrsPreviewCopyBudget ?? now.memory;
    return Math.max(rampStart(now, bytes), Math.min(MAX_POOL_SIZE, Math.floor(memory / Math.max(1, bytes.byteLength))));
  }
  return copiesAllowed(bytes);
}

/** Where a ramp starts: a number, or what the budget policy would give (all workers for small files). */
function rampStart(now: { start: number | "budget" }, bytes: Uint8Array): number {
  return now.start === "budget" ? copiesAllowed(bytes) : now.start;
}

/** Copies allowed right now for `key` under the policy: for `ramp`, grows with the backlog. */
function copiesNow(bytes: Uint8Array, key: number): number {
  const now = policy();
  if (now.kind !== "ramp") return copiesCap(bytes);
  let state = ramp.get(key);
  if (!state) ramp.set(key, (state = { allowed: Math.min(rampStart(now, bytes), copiesCap(bytes)), doneSinceCopy: 0 }));
  const holders = holdersOf(key);
  if (holders >= state.allowed && state.allowed < copiesCap(bytes) && state.doneSinceCopy >= holders) {
    let waiting = 0;
    for (const job of queue) if (keyOf(job.bytes) === key) waiting += 1;
    if (waiting >= now.backlog * Math.max(1, holders)) {
      state.allowed += 1;
      state.doneSinceCopy = 0;
    }
  }
  return state.allowed;
}

/** How many workers may hold `bytes` at once: at least MIN_COPIES (one, with a test budget), at most the pool. */
function copiesAllowed(bytes: Uint8Array): number {
  const budget = window.__pdfrsPreviewCopyBudget;
  const fit = Math.floor((budget ?? COPY_BUDGET) / Math.max(1, bytes.byteLength));
  return Math.max(budget === undefined ? MIN_COPIES : 1, Math.min(MAX_POOL_SIZE, fit));
}

/** How many workers hold the document `key` (busy ones included). */
function holdersOf(key: number): number {
  let count = 0;
  for (const keys of held.values()) if (keys.includes(key)) count += 1;
  return count;
}

/** Grows the persistent pool up to `target` workers if it isn't there yet - never shrinks it. */
function ensurePoolSize(target: number): void {
  while (workers.length < target) {
    const worker = createPdfrsWorker({ withFull: true });
    workers.push(worker);
    idleWorkers.push(worker);
    held.set(worker, []);
  }
  window.__pdfrsLastPreviewPoolSize = workers.length;
}

/**
 * Hands out queued jobs to every currently-idle worker, preferring one that
 * already holds the job's document. A job goes to a worker that doesn't
 * only while its document has copies left (copiesAllowed); otherwise it
 * waits for a holder to be free, and the jobs behind it, of other
 * documents, can still go ahead.
 */
function pump(): void {
  let next = 0;
  while (idleWorkers.length > 0 && next < queue.length) {
    const job = queue[next] as RenderJob;
    const key = keyOf(job.bytes);
    let index = idleWorkers.findIndex((worker) => held.get(worker)?.includes(key));
    if (index === -1) {
      if (holdersOf(key) >= copiesNow(job.bytes, key)) {
        next += 1;
        continue;
      }
      index = idleWorkers.length - 1;
    }
    queue.splice(next, 1);
    const [worker] = idleWorkers.splice(index, 1);
    dispatch(worker as Worker, job, key);
  }
  clearTimeout(releaseTimer);
  if (queue.length === 0 && idleWorkers.length === workers.length) {
    releaseTimer = setTimeout(releaseAll, RELEASE_AFTER_MS);
  }
}

function dispatch(worker: Worker, job: RenderJob, key: number): void {
  const handleMessage = (event: MessageEvent<WorkerResponse>) => {
    worker.removeEventListener("message", handleMessage);
    idleWorkers.push(worker);

    const response = event.data;
    if (response.wasmBytes !== undefined) wasmOf.set(worker, response.wasmBytes);
    const counted = ramp.get(key);
    if (counted) counted.doneSinceCopy += 1;
    if (response.ok) {
      job.resolve(response.result);
    } else {
      // Whatever went wrong, don't count on the worker still holding it.
      held.set(worker, (held.get(worker) ?? []).filter((k) => k !== key));
      job.reject(new Error(response.error));
    }

    pump();
  };

  // Most recently used last; the oldest beyond the limit are let go.
  const keys = (held.get(worker) ?? []).filter((k) => k !== key);
  const sendBytes = keys.length === (held.get(worker) ?? []).length;
  keys.push(key);
  const release = keys.splice(0, Math.max(0, keys.length - HELD_PER_WORKER));
  held.set(worker, keys);

  worker.addEventListener("message", handleMessage);
  // `id` is meaningless here (unlike pdfrs-worker-client.ts's shared worker,
  // each pool worker only ever has one job in flight at a time, correlated
  // by this one-off `handleMessage` closure, not by matching ids).
  const request: WorkerRequest = {
    id: 0,
    method: METHOD_OF[job.kind],
    args: [key, job.page, job.scale],
    hold: sendBytes ? { key, bytes: job.bytes } : undefined,
    release,
  };
  if (sendBytes) {
    window.__pdfrsPreviewBytesSent = (window.__pdfrsPreviewBytesSent ?? 0) + 1;
    const copies = (window.__pdfrsPoolCopies ??= {});
    copies[key] = (copies[key] ?? 0) + 1;
  }
  // Copied, not transferred: the caller keeps using its buffer.
  worker.postMessage(request);
}

/** Every worker lets go of every document it holds (they're sent again if needed). */
function releaseAll(): void {
  // Coming back to a document after a while starts its ramp over.
  ramp.clear();
  for (const worker of workers) {
    const keys = held.get(worker) ?? [];
    if (!keys.length || !idleWorkers.includes(worker)) continue;
    held.set(worker, []);
    worker.postMessage({ type: "release", keys });
  }
}

/**
 * Renders `pages` (arbitrary page numbers, not necessarily contiguous or
 * sorted - e.g. only the ones missing from a cache) of `bytes` to PNG,
 * spread across the persistent pool of workers. Pages are handed out one at
 * a time from a shared queue - not pre-sliced into fixed per-worker chunks -
 * so a worker that finishes a cheap page immediately grabs the next one
 * instead of idling while another worker is stuck on a heavier page.
 *
 * `onPage` fires as soon as each page finishes, in whatever order workers
 * complete them (not necessarily the order of `pages`) - callers should slot
 * results into their UI keyed by `page`, not by arrival order.
 *
 * `bytes` is sent to each worker once and then held there (see the top of
 * this file), so it must not be changed in place afterwards: pass a new
 * buffer for new content.
 */
export async function renderPagesInParallel(
  bytes: Uint8Array,
  pages: number[],
  scale: number,
  onPage: (page: number, png: Uint8Array) => void,
  poolSizeHint = Math.min(navigator.hardwareConcurrency || 4, pages.length, MAX_POOL_SIZE),
): Promise<void> {
  // No more workers than may hold this document: the others would only wait.
  ensurePoolSize(Math.max(1, Math.min(poolSizeHint, copiesCap(bytes))));

  const jobsDone = Promise.all(
    pages.map(
      (page) =>
        new Promise<void>((resolve, reject) => {
          queue.push({
            bytes,
            page,
            scale,
            kind: "png",
            resolve: (png) => {
              onPage(page, png as Uint8Array);
              resolve();
            },
            reject,
          });
        }),
    ),
  );

  // Jobs only ever get handed to workers inside pump() - queuing them above
  // doesn't dispatch anything by itself, so this call is what actually starts
  // the work (and each dispatch()'s own completion re-calls pump() to keep
  // pulling from the queue as workers free up).
  pump();

  await jobsDone;
}

/** Renders a single page on the pool (and so from a document a worker may already hold). */
export async function renderPageOnPool(bytes: Uint8Array, page: number, scale: number): Promise<Uint8Array> {
  let result: Uint8Array | undefined;
  await renderPagesInParallel(bytes, [page], scale, (_, png) => (result = png));
  return result as Uint8Array;
}

/**
 * Renders a single page on the pool as an ImageBitmap, ready to draw: the
 * worker hands over raw pixels, with no PNG to encode there and decode again
 * here (on a scan, three quarters of the drawing time), and the bitmap comes
 * back transferred. For a page shown big (`PdfDocument.getPageImage`): it
 * goes ahead of the thumbnails already queued, since someone is looking at
 * it.
 */
export function renderPageBitmapOnPool(bytes: Uint8Array, page: number, scale: number): Promise<ImageBitmap> {
  // At least one worker, as for a single PNG (renderPageOnPool).
  ensurePoolSize(1);
  const done = new Promise<ImageBitmap>((resolve, reject) => {
    queue.unshift({ bytes, page, scale, kind: "bitmap", resolve: (bitmap) => resolve(bitmap as ImageBitmap), reject });
  });
  pump();
  return done;
}

/**
 * Where the content of `page` is, as fractions of the page as shown (see
 * `content_bounds` in the engine): `null` for a blank page. On the pool, so
 * from a document a worker already holds; queued like a thumbnail.
 */
export function contentBoundsOnPool(bytes: Uint8Array, page: number): Promise<CropRect | null> {
  ensurePoolSize(1);
  const done = new Promise<CropRect | null>((resolve, reject) => {
    queue.push({ bytes, page, scale: 0, kind: "bounds", resolve: (found) => resolve((found as CropRect | null) ?? null), reject });
  });
  pump();
  return done;
}

/**
 * The text of `page` with each glyph's box (see `page_text` in the engine),
 * on the pool, from a document a worker already holds; queued like a
 * thumbnail.
 */
export function pageTextOnPool(bytes: Uint8Array, page: number): Promise<TextRun[]> {
  ensurePoolSize(1);
  const done = new Promise<TextRun[]>((resolve, reject) => {
    queue.push({ bytes, page, scale: 0, kind: "text", resolve: (runs) => resolve((runs as TextRun[]) ?? []), reject });
  });
  pump();
  return done;
}

/** The preview workers running, and their wasm memory together (as of their last answers). */
export function poolMemory(): { workers: number; wasmBytes: number } {
  let wasmBytes = 0;
  for (const worker of workers) wasmBytes += wasmOf.get(worker) ?? 0;
  return { workers: workers.length, wasmBytes };
}

/**
 * Stops the preview workers that have nothing in hand, giving their wasm
 * memory back (it never shrinks otherwise): the documents they held are
 * sent again when needed, and the pool grows again as it does at the start.
 * Returns how many were stopped.
 */
export function stopIdleWorkers(): number {
  const stopping = idleWorkers.splice(0);
  for (const worker of stopping) {
    worker.terminate();
    workers.splice(workers.indexOf(worker), 1);
    held.delete(worker);
    wasmOf.delete(worker);
  }
  if (workers.length === 0) {
    clearTimeout(releaseTimer);
    ramp.clear();
  }
  window.__pdfrsLastPreviewPoolSize = workers.length;
  return stopping.length;
}
