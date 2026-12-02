// Comparing two versions of a document: their pages lined up (which is
// which, which were added or removed) and, for a pair, where it changed.
// Works on each document's baseline (pending edits aside), through the
// preview pool. Pixels are read with OffscreenCanvas, so this runs in a
// browser.

import type { PdfDocument } from "../pdf-model/PdfDocument";
import type { CropRect, PageId } from "../pdf-model/types";
import { page_count } from "../worker/pdfrs-worker-client";
import { renderPageBitmapOnPool, renderPagesInParallel } from "../worker/preview-worker-pool";
import { alignPages, fingerprintDistance } from "./align";
import { diffPixels, type Pixels, type RasterDiffOptions } from "./diff-raster";

/** Thumbnails this small are enough to tell pages apart and pair them. */
const FINGERPRINT_SCALE = 0.15;
/** Each page as a grey picture this many pixels a side. */
const FINGERPRINT_SIDE = 32;
/** Pairs closer than this look the same at thumbnail size. */
const SAME_DISTANCE = 0.002;

/** A pair of pages, or a page on one side only. */
export interface ComparedPair {
  /** The page of the first document (by its id), absent when added in the second. */
  left?: PageId;
  /** The page of the second document, absent when removed from the first. */
  right?: PageId;
  /** `same`: identical, or no visible difference at thumbnail size. */
  status: "same" | "changed" | "added" | "removed";
  /** How different the pair looks at thumbnail size, 0 to 1. */
  distance: number;
}

/** Where a pair differs (see `diffPages`). */
export interface PageDiff {
  /** The changed areas, as fractions of the page as shown. */
  boxes: CropRect[];
  /** The share of the page that changed, 0 to 1. */
  changedRatio: number;
  /** The two pages aren't the same size: no pixel comparison. */
  sizeChanged: boolean;
}

interface Fingerprint {
  grey: Float32Array;
  hash: number;
}

function fnv1a(bytes: Uint8Array): number {
  let hash = 0x811c9dc5;
  for (let k = 0; k < bytes.length; k++) {
    hash ^= bytes[k]!;
    hash = Math.imul(hash, 0x01000193);
  }
  return hash >>> 0;
}

async function fingerprintOf(png: Uint8Array): Promise<Fingerprint> {
  const bitmap = await createImageBitmap(new Blob([png as Uint8Array<ArrayBuffer>], { type: "image/png" }));
  try {
    const canvas = new OffscreenCanvas(FINGERPRINT_SIDE, FINGERPRINT_SIDE);
    const context = canvas.getContext("2d")!;
    context.drawImage(bitmap, 0, 0, FINGERPRINT_SIDE, FINGERPRINT_SIDE);
    const data = context.getImageData(0, 0, FINGERPRINT_SIDE, FINGERPRINT_SIDE).data;
    const grey = new Float32Array(FINGERPRINT_SIDE * FINGERPRINT_SIDE);
    for (let k = 0; k < grey.length; k++) {
      grey[k] = (0.299 * data[k * 4]! + 0.587 * data[k * 4 + 1]! + 0.114 * data[k * 4 + 2]!) / 255;
    }
    return { grey, hash: fnv1a(png) };
  } finally {
    bitmap.close();
  }
}

/** Every page of a document's baseline, fingerprinted; `onPage` counts them. */
async function fingerprints(bytes: Uint8Array, onPage: () => void): Promise<Fingerprint[]> {
  const count = await page_count(bytes);
  const pngs: Uint8Array[] = new Array(count);
  const pages = Array.from({ length: count }, (_, k) => k + 1);
  await renderPagesInParallel(bytes, pages, FINGERPRINT_SCALE, (page, png) => {
    pngs[page - 1] = png;
    onPage();
  });
  return Promise.all(pngs.map(fingerprintOf));
}

/**
 * The pages of `a` and `b` lined up: pairs that look alike, pages added in
 * `b` or removed from `a`. Page ids are baseline page numbers (as in
 * `PdfDocument.pages()` before any pending reorder). `onProgress` counts the
 * thumbnails drawn, both documents together.
 */
export async function compareDocuments(
  a: PdfDocument,
  b: PdfDocument,
  options: { onProgress?: (done: number, total: number) => void } = {},
): Promise<ComparedPair[]> {
  const left = a.getBytes();
  const right = b.getBytes();
  const total = (await page_count(left)) + (await page_count(right));
  let done = 0;
  const tick = () => options.onProgress?.(++done, total);
  // One document after the other: the workers hold one at a time.
  const leftPrints = await fingerprints(left, tick);
  const rightPrints = await fingerprints(right, tick);
  const distance = (i: number, j: number) =>
    leftPrints[i]!.hash === rightPrints[j]!.hash ? 0 : fingerprintDistance(leftPrints[i]!.grey, rightPrints[j]!.grey);
  return alignPages(leftPrints.length, rightPrints.length, distance).map((pair) => {
    if (pair.left === undefined) return { right: pair.right! + 1, status: "added" as const, distance: 1 };
    if (pair.right === undefined) return { left: pair.left + 1, status: "removed" as const, distance: 1 };
    const same = leftPrints[pair.left]!.hash === rightPrints[pair.right]!.hash || pair.distance < SAME_DISTANCE;
    return { left: pair.left + 1, right: pair.right + 1, status: same ? ("same" as const) : ("changed" as const), distance: pair.distance };
  });
}

async function pixelsOf(bitmap: ImageBitmap): Promise<Pixels> {
  const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
  const context = canvas.getContext("2d")!;
  context.drawImage(bitmap, 0, 0);
  return { width: bitmap.width, height: bitmap.height, data: context.getImageData(0, 0, bitmap.width, bitmap.height).data };
}

/**
 * Where page `leftPage` of `a` and `rightPage` of `b` differ, drawn at
 * `scale` (1: one pixel a point): rectangles around the changed pixels.
 * Pages of different sizes are only reported as such.
 */
export async function diffPages(
  a: PdfDocument,
  leftPage: PageId,
  b: PdfDocument,
  rightPage: PageId,
  scale = 1,
  options: RasterDiffOptions = {},
): Promise<PageDiff> {
  const [one, two] = await Promise.all([
    renderPageBitmapOnPool(a.getBytes(), leftPage, scale),
    renderPageBitmapOnPool(b.getBytes(), rightPage, scale),
  ]);
  try {
    if (one.width !== two.width || one.height !== two.height) return { boxes: [], changedRatio: 1, sizeChanged: true };
    const result = diffPixels(await pixelsOf(one), await pixelsOf(two), options);
    return { ...result, sizeChanged: false };
  } finally {
    one.close();
    two.close();
  }
}
