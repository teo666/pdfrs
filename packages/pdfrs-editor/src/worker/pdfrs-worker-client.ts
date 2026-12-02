// Main-thread client for pdfrs.worker.ts: exposes the exact same function
// signatures as the "pdfrs" wasm package, but every call is a postMessage
// round-trip to the worker instead of a direct call, wrapped back into a
// Promise so call sites don't need to know a worker is involved at all.
import { createPdfrsWorker } from "./create-pdfrs-worker";
import type {
  CompressionLevel,
  ExtractedImage,
  ImageBox,
  ImagePageOptions,
  ImageWatermarkOptions,
  OutlineEntry,
  PageDimensions,
  CropRect,
  RedactOptions,
  RedactReport,
  PageBoxes,
  PageLabelsOptions,
  FieldValue,
  PdfForm,
  PdfImages,
  PdfPermissions,
  WatermarkOptions,
} from "../pdf-model/types";
import type { TextStyle } from "../text/layout";
import type { WorkerRequest, WorkerResponse } from "./worker-protocol";

// Started on the first call, and again after `restartIdleWorker`.
let worker: Worker | null = null;
// How big its wasm memory was at its last answer.
let workerWasmBytes = 0;

let nextId = 1;
const pending = new Map<number, { resolve: (value: unknown) => void; reject: (err: Error) => void }>();

function theWorker(): Worker {
  if (!worker) {
    worker = createPdfrsWorker();
    worker.onmessage = onResponse;
  }
  return worker;
}

/** How big the wasm memory of the worker that does the edits is (0 when it isn't running). */
export function editWorkerMemory(): number {
  return worker ? workerWasmBytes : 0;
}

/**
 * Stops the worker that does the edits if it has nothing in hand, giving
 * its wasm memory back (it never shrinks otherwise); the next call starts
 * a fresh one. Returns whether it was stopped.
 */
export function restartIdleWorker(): boolean {
  if (!worker || pending.size > 0) return false;
  worker.terminate();
  worker = null;
  workerWasmBytes = 0;
  return true;
}

function onResponse(event: MessageEvent<WorkerResponse>) {
  const response = event.data;
  if (response.wasmBytes !== undefined) workerWasmBytes = response.wasmBytes;
  const entry = pending.get(response.id);
  if (!entry) return; // stale/unknown response id, ignore
  pending.delete(response.id);

  if (response.ok) entry.resolve(response.result);
  else entry.reject(new Error(response.error));
}

function call<T>(method: string, args: unknown[]): Promise<T> {
  const id = nextId++;
  return new Promise<T>((resolve, reject) => {
    pending.set(id, { resolve: resolve as (value: unknown) => void, reject });
    const request: WorkerRequest = { id, method, args };
    // Structured-clone (copy) the arguments rather than transferring them:
    // call sites often reuse the same source buffer across several calls
    // (e.g. the Preview panel calls page_count then render_page_preview once
    // per page, all with the same bytes) - transferring would detach it
    // after the first call and break every call after that.
    theWorker().postMessage(request);
  });
}

export function merge_pdfs(files: Uint8Array[]): Promise<Uint8Array> {
  return call("merge_pdfs", [files]);
}

export function split_pdf(file: Uint8Array, ranges: unknown): Promise<Uint8Array[]> {
  return call("split_pdf", [file, ranges]);
}

export function rotate_pages(file: Uint8Array, rotations: unknown): Promise<Uint8Array> {
  return call("rotate_pages", [file, rotations]);
}

export function compose_pdf(sources: Uint8Array[], layout: unknown): Promise<Uint8Array> {
  return call("compose_pdf", [sources, layout]);
}

/** One thing drawn on one page; `asset` indexes into the `assets` array passed alongside. */
export type Annotation = {
  page: number;
  /** Fractions (0..1) of the page as displayed, origin top-left. */
  x: number;
  y: number;
  width: number;
  /** Degrees, clockwise as the reader sees the page, about the image's own centre. Optional: absent means upright. */
  rotation?: number;
  /** Fraction of the displayed page's height. Absent: from `width` and the image's (or text's) proportions. */
  height?: number;
} & (
  | { kind: "image"; asset: number }
  | ({ kind: "text" } & Partial<TextStyle> & { text: string })
);

/**
 * Draws images onto pages, all in one pass.
 *
 * The pixel buffers travel as a top-level array of `Uint8Array` rather than
 * inside objects on purpose: `collectTransferables` recurses into arrays but
 * not into objects, so buffers nested in an options object would be copied
 * instead of transferred - a copy per image, of megabytes each.
 *
 * Note that transferring **neuters** the caller's buffers, so pass copies if
 * you intend to keep using them.
 */
export function annotate_pdf(
  file: Uint8Array,
  assets: Uint8Array[],
  assetsMeta: { width: number; height: number }[],
  annotations: Annotation[],
): Promise<Uint8Array> {
  return call("annotate_pdf", [file, assets, assetsMeta, annotations]);
}

/** Reads the `/Info` metadata. Only the keys actually present come back, so a document without metadata reads as `{}`. */
export function read_metadata(file: Uint8Array): Promise<Record<string, string>> {
  return call("read_metadata", [file]);
}

/** Writes `/Info` metadata. `patch` is three-state per field: key absent = untouched, string = set, `null` = delete the key. */
export function write_metadata(file: Uint8Array, patch: Record<string, string | null>): Promise<Uint8Array> {
  return call("write_metadata", [file, patch]);
}

/** AES-256. `options.permissions`: what the user password allows (each one left out is allowed). */
export function encrypt_pdf(
  file: Uint8Array,
  ownerPassword: string,
  userPassword: string,
  options: { permissions?: Partial<PdfPermissions> } = {},
): Promise<Uint8Array> {
  return call("encrypt_pdf", [file, ownerPassword, userPassword, options]);
}

/** Draws a text watermark on `options.pages` (1-indexed; every page when absent). */
export function watermark_pdf(file: Uint8Array, options: WatermarkOptions & { pages?: number[] }): Promise<Uint8Array> {
  return call("watermark_pdf", [file, options]);
}

/** Writes `items[].text` on each page, at the same place (see `PageLabelsOptions` for the style). */
export function page_labels_pdf(
  file: Uint8Array,
  options: Omit<PageLabelsOptions, "template" | "start" | "skipFirst"> & { items: { page: number; text: string }[] },
): Promise<Uint8Array> {
  return call("page_labels_pdf", [file, options]);
}

/** An image (RGBA8, `width * height * 4` bytes) as a watermark on `options.pages` (1-indexed; every page when absent). */
export function watermark_image_pdf(
  file: Uint8Array,
  image: Uint8Array,
  width: number,
  height: number,
  options: ImageWatermarkOptions & { pages?: number[] },
): Promise<Uint8Array> {
  return call("watermark_image_pdf", [file, image, width, height, options]);
}

/** A PDF of one empty page, `width` by `height` points. */
export function blank_page_pdf(width: number, height: number): Promise<Uint8Array> {
  return call("blank_page_pdf", [width, height]);
}

/** Crops pages: `rect` as fractions of the page as shown now, `null` to show all of it again (see `crop_pages` in the engine). */
export function crop_pages(file: Uint8Array, crops: { page: number; rect: CropRect | null }[]): Promise<Uint8Array> {
  return call("crop_pages", [file, crops]);
}

/** Takes away what lies under `areas` and fills them (see `redact_pdf` in the engine). `full` build. */
export function redact_pdf(
  file: Uint8Array,
  areas: { page: number; x: number; y: number; width: number; height: number }[],
  options: RedactOptions = {},
): Promise<RedactReport & { bytes: Uint8Array }> {
  return call("redact_pdf", [file, areas, options]);
}

/** Every page's MediaBox and the part of it shown, in page order. */
export function page_boxes(file: Uint8Array): Promise<PageBoxes[]> {
  return call("page_boxes", [file]);
}

/** The form's fields (see `read_form` in the engine); `fields` empty without a form. */
export function read_form(file: Uint8Array): Promise<PdfForm> {
  return call("read_form", [file]);
}

/** Fills fields by full name, drawing their appearances; everything checked first (see `fill_form` in the engine). */
export function fill_form(file: Uint8Array, values: Record<string, FieldValue>): Promise<Uint8Array> {
  return call("fill_form", [file, values]);
}

/** Draws the fields named (all when absent) into their pages and drops them as fields. */
export function flatten_form(file: Uint8Array, names?: string[] | null): Promise<Uint8Array> {
  return call("flatten_form", [file, names ?? null]);
}

/** Every page's size as it's shown, in points, in page order. */
export function page_sizes(file: Uint8Array): Promise<PageDimensions[]> {
  return call("page_sizes", [file]);
}

/** `edited` encrypted as `original` is (same passwords and permissions), for a PDF with restrictions and no password to open it. */
export function restore_encryption(original: Uint8Array, edited: Uint8Array): Promise<Uint8Array> {
  return call("restore_encryption", [original, edited]);
}

/** What opening an encrypted PDF with its user password allows; `null` when it isn't encrypted. Needs no password. */
export function read_permissions(file: Uint8Array): Promise<PdfPermissions | null> {
  return call("read_permissions", [file]);
}

export function decrypt_pdf(file: Uint8Array, password: string): Promise<Uint8Array> {
  return call("decrypt_pdf", [file, password]);
}

/** The PDF's outline (bookmarks), flat, in reading order; `page` is a 1-based page number. Empty when there is none. */
export function read_outline(file: Uint8Array): Promise<OutlineEntry[]> {
  return call("read_outline", [file]);
}

/** Replaces the PDF's outline (`page` as 1-based page numbers); an empty list removes it. */
export function write_outline(file: Uint8Array, entries: OutlineEntry[]): Promise<Uint8Array> {
  return call("write_outline", [file, entries]);
}

/** The images already in the PDF and every place one is drawn (positions as fractions of the page shown). */
export function list_images(file: Uint8Array): Promise<PdfImages> {
  return call("list_images", [file]);
}

/** Takes away the images drawn at `placements` (ids from `list_images`); images nothing draws any more leave the file. */
/** Moves, resizes and turns images already in the PDF: each placement id to its new box, turned by `rotation` degrees clockwise about its centre. */
export function move_images(
  file: Uint8Array,
  moves: (ImageBox & { id: string; rotation?: number })[],
): Promise<Uint8Array> {
  return call("move_images", [file, moves]);
}

export function remove_images(file: Uint8Array, placements: string[]): Promise<Uint8Array> {
  return call("remove_images", [file, placements]);
}

/** One image of the PDF as a file (JPEG as stored, or PNG); `maxSize` caps the longer side, for thumbnails. Full build. */
export function extract_image(file: Uint8Array, key: string, maxSize?: number): Promise<ExtractedImage> {
  return call("extract_image", [file, key, maxSize]);
}

/**
 * Puts the picture `image` (a JPEG or PNG file) in the place of the image
 * `key`, wherever it is drawn; one of other proportions is fitted inside
 * the old box with transparent margins. Full build.
 */
export function replace_image(file: Uint8Array, key: string, image: Uint8Array): Promise<Uint8Array> {
  return call("replace_image", [file, key, image]);
}

/** What `compress_images` returns: the new PDF, and how its images went. */
export interface CompressImagesResult {
  bytes: Uint8Array;
  considered: number;
  recompressed: number;
  bytesBefore: number;
  bytesAfter: number;
}

/** Recompresses the PDF's images (as JPEG, scaled to what `level` needs where they're drawn). Full build. */
export function compress_images(file: Uint8Array, options: { level?: CompressionLevel } = {}): Promise<CompressImagesResult> {
  return call("compress_images", [file, options]);
}

/** What `optimize_pdf` may do besides the lossless pass; both off by default. */
export interface OptimizeOptions {
  /** Also drop the XMP metadata (a PDF/A needs it). */
  removeXmp?: boolean;
  /** Also deflate the Flate streams again at the highest level, keeping what comes out at least 5% smaller: slower. */
  maxCompression?: boolean;
}

/** What `optimize_pdf` returns: the lighter PDF, and what was done. */
export interface OptimizeResult {
  bytes: Uint8Array;
  bytesBefore: number;
  bytesAfter: number;
  /** Objects no longer in the file: unreachable ones, thumbnails, private application data, the XMP when asked. */
  removed: number;
  /** Objects identical to another one (fonts, images, page contents...), merged into it. */
  deduplicated: number;
  /** Streams given Flate in place of an old filter or none, or deflated again. */
  recompressed: number;
  /** Digitally signed: the copy's signatures are no longer valid. */
  signed: boolean;
  /** The input was encrypted (restrictions): the result is not, `restore_encryption` puts them back. */
  encrypted: boolean;
  /** Fonts embedded whole rather than as a subset, and their font files' bytes. */
  fullFonts: number;
  fullFontBytes: number;
}

/**
 * A lighter copy of a PDF that loses nothing: thumbnails and private data
 * dropped, old filters and unfiltered streams turned to Flate, identical
 * objects stored once, orphans gone, object streams. Written unencrypted;
 * refuses a PDF that needs a password.
 */
export function optimize_pdf(file: Uint8Array, options: OptimizeOptions = {}): Promise<OptimizeResult> {
  return call("optimize_pdf", [file, options]);
}

/** True when the PDF can't be opened without a password (it reads as having no pages until decrypted). */
export function is_password_protected(file: Uint8Array): Promise<boolean> {
  return call("is_password_protected", [file]);
}

export function page_count(file: Uint8Array): Promise<number> {
  return call("page_count", [file]);
}

export function render_page_preview(file: Uint8Array, page: number, scale: number): Promise<Uint8Array> {
  return call("render_page_preview", [file, page, scale]);
}

export function image_to_pdf(file: Uint8Array, options: ImagePageOptions = {}): Promise<Uint8Array> {
  return call("image_to_pdf", [file, options]);
}

export type PageSize = "a3" | "a4" | "a5" | "letter" | "legal" | "native";
export type Orientation = "portrait" | "landscape" | "auto";
export type FlowDirection = "horizontal" | "vertical";

export interface NUpOptions {
  pageSize?: PageSize;
  orientation?: Orientation;
  layout?: 1 | 2 | 4 | 6 | 8 | 9 | 16 | { rows: number; cols: number };
  direction?: FlowDirection;
  margin?: number;
  spacing?: number;
  drawBorders?: boolean;
  autoRotate?: boolean;
}

export function nup_pdf(file: Uint8Array, options: NUpOptions = {}): Promise<Uint8Array> {
  return call("nup_pdf", [file, options]);
}

export type BindingEdge = "left" | "right";
export type DuplexMode = "bothSides" | "frontOnly" | "backOnly";

export interface BookletOptions {
  pageSize?: PageSize;
  orientation?: Orientation;
  binding?: BindingEdge;
  duplex?: DuplexMode;
  margin?: number;
  gutter?: number;
  drawBorders?: boolean;
  drawFoldLine?: boolean;
  autoRotate?: boolean;
}

export function booklet_pdf(file: Uint8Array, options: BookletOptions = {}): Promise<Uint8Array> {
  return call("booklet_pdf", [file, options]);
}
