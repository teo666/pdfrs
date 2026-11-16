// Runs the wasm module off the main thread. All the CPU-bound work (parsing,
// merging, rasterizing...) happens here, so the page's UI never freezes while
// it's in progress - see pdfrs-worker-client.ts for the main-thread side.
import init, {
  annotate_pdf,
  blank_page_pdf,
  booklet_pdf,
  compose_pdf,
  decrypt_pdf,
  encrypt_pdf,
  is_password_protected,
  list_images,
  merge_pdfs,
  move_images,
  nup_pdf,
  page_count,
  page_labels_pdf,
  page_sizes,
  read_metadata,
  read_outline,
  read_permissions,
  remove_images,
  restore_encryption,
  rotate_pages,
  split_pdf,
  watermark_image_pdf,
  watermark_pdf,
  write_metadata,
  write_outline,
} from "pdfrs.js/core";
import { collectTransferables, type WorkerInitMessage, type WorkerRequest, type WorkerResponse } from "./worker-protocol";

// Only the "core" build's functions - merge/split/rotate/compose/encrypt/
// decrypt/page_count/nup/booklet... - are imported statically from
// "pdfrs.js/core". The "full" build (the image functions, which pull in the
// `image` crate and hayro's image decoding) is loaded lazily below, only the
// first time one of them is actually requested - see docs/development.md for
// the core/full wasm-pack build split this enables. Pages are drawn by pdf.js
// (render/pdfjs-renderer.ts), not here.
const coreMethods = {
  annotate_pdf,
  blank_page_pdf,
  booklet_pdf,
  compose_pdf,
  decrypt_pdf,
  encrypt_pdf,
  is_password_protected,
  list_images,
  merge_pdfs,
  move_images,
  nup_pdf,
  page_count,
  page_labels_pdf,
  page_sizes,
  read_metadata,
  read_outline,
  read_permissions,
  remove_images,
  restore_encryption,
  rotate_pages,
  split_pdf,
  watermark_image_pdf,
  watermark_pdf,
  write_metadata,
  write_outline,
} as const satisfies Record<string, (...args: never[]) => Promise<unknown>>;

const FULL_METHODS = new Set([
  "image_to_pdf",
  "extract_image",
  "replace_image",
  "compress_images",
]);

// Cached per worker instance: each worker that ends up needing the full
// build instantiates its own copy, the first time it's asked for. Workers
// created with `withFull` (see create-pdfrs-worker.ts) receive the binary
// already compiled in their init message, so they skip the fetch + compile;
// any other worker fetches it itself.
let fullModule: Promise<Record<string, (...args: unknown[]) => Promise<unknown>>> | null = null;
let precompiledFull: WebAssembly.Module | undefined;

function loadFull(): Promise<Record<string, (...args: unknown[]) => Promise<unknown>>> {
  if (!fullModule) {
    fullModule = import("pdfrs.js/full").then(async (mod) => {
      await mod.default(precompiledFull ? { module_or_path: precompiledFull } : undefined);
      return mod as unknown as Record<string, (...args: unknown[]) => Promise<unknown>>;
    });
  }
  return fullModule;
}

async function callMethod(method: string, args: unknown[]): Promise<unknown> {
  const table = FULL_METHODS.has(method)
    ? (await loadFull())
    : (coreMethods as Record<string, (...a: unknown[]) => Promise<unknown>>);
  const fn = table[method] as ((...a: unknown[]) => Promise<unknown>) | undefined;
  if (!fn) throw new Error(`Unknown method: ${method}`);
  return fn(...args);
}

// Settled by whichever init message arrives first (see create-pdfrs-worker.ts):
// `wasm-module` inits from an already-compiled module (no fetch/compile here),
// `wasm-init-fallback` falls back to the normal self-fetching `init()`. Every
// request handler below just `await`s this, whichever path filled it in -
// resolving a Promise with another Promise (what `init(...)` returns) makes
// the outer one adopt the inner one's eventual state, so a single await is
// enough even though `readyResolve` is called with a not-yet-settled Promise.
// This only gates the *core* module - the full module (if/when loaded) awaits
// its own init inside `loadFull()`, independently.
let readyResolve!: (value: unknown) => void;
const ready = new Promise<unknown>((resolve) => {
  readyResolve = resolve;
});

self.onmessage = async (event: MessageEvent<WorkerInitMessage | WorkerRequest>) => {
  const data = event.data;

  if ("type" in data) {
    if (data.type === "wasm-module") {
      precompiledFull = data.fullModule;
      readyResolve(init({ module_or_path: data.module }));
    } else {
      readyResolve(init());
    }
    return;
  }

  const { id, method, args } = data;

  try {
    await ready;
    const result = await callMethod(method, args);
    const response: WorkerResponse = { id, ok: true, result };
    self.postMessage(response, { transfer: collectTransferables(result) });
  } catch (err) {
    const response: WorkerResponse = { id, ok: false, error: err instanceof Error ? err.message : String(err) };
    self.postMessage(response);
  }
};
