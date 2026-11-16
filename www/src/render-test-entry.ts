// Entry point for www/render-test.html: exposes the wasm engine's operations,
// the pdf.js renderer and a few pixel helpers on `window`, purely so
// www/e2e/render-checks.mjs can build a PDF, render a page and look at where
// the ink landed from Playwright's `page.evaluate`. Not part of the demo UI.
import { renderPng } from "pdfrs-editor";
import {
  annotate_pdf,
  booklet_pdf,
  compress_images,
  encrypt_pdf,
  list_images,
  move_images,
  nup_pdf,
  page_labels_pdf,
  replace_image,
  restore_encryption,
  rotate_pages,
  watermark_image_pdf,
  watermark_pdf,
} from "pdfrs-editor/operations";

/** Accepts a pixel by its colour. */
type Pick = (r: number, g: number, b: number) => boolean;

/** A decoded PNG: RGBA8, row-major. */
interface Pixels {
  width: number;
  height: number;
  data: Uint8ClampedArray;
}

async function decode(png: Uint8Array): Promise<Pixels> {
  const bitmap = await createImageBitmap(new Blob([png as BlobPart], { type: "image/png" }));
  const canvas = new OffscreenCanvas(bitmap.width, bitmap.height);
  const context = canvas.getContext("2d")!;
  context.drawImage(bitmap, 0, 0);
  bitmap.close();
  const { data } = context.getImageData(0, 0, canvas.width, canvas.height);
  return { width: canvas.width, height: canvas.height, data };
}

/**
 * The box around the pixels `pick` accepts, in fractions of the image
 * ([left, top, right, bottom]), and how many there are; `null` when none.
 */
async function bounds(png: Uint8Array, pick: Pick): Promise<{ box: [number, number, number, number]; count: number } | null> {
  const { width, height, data } = await decode(png);
  let [left, top, right, bottom, count] = [Infinity, Infinity, -1, -1, 0];
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const i = (y * width + x) * 4;
      if (pick(data[i], data[i + 1], data[i + 2])) {
        left = Math.min(left, x);
        right = Math.max(right, x);
        top = Math.min(top, y);
        bottom = Math.max(bottom, y);
        count++;
      }
    }
  }
  if (count === 0) return null;
  return { box: [left / width, top / height, (right + 1) / width, (bottom + 1) / height], count };
}

/** Centre of mass of the pixels `pick` accepts, in fractions of the image (origin top-left); `null` when none. */
async function centroid(png: Uint8Array, pick: Pick): Promise<[number, number] | null> {
  const { width, height, data } = await decode(png);
  let [sumX, sumY, count] = [0, 0, 0];
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      const i = (y * width + x) * 4;
      if (pick(data[i], data[i + 1], data[i + 2])) {
        sumX += x;
        sumY += y;
        count++;
      }
    }
  }
  return count === 0 ? null : [sumX / count / width, sumY / count / height];
}

/** How many pixels `pick` accepts. */
async function count(png: Uint8Array, pick: Pick): Promise<number> {
  return (await bounds(png, pick))?.count ?? 0;
}

/** The pixel at (x, y), fractions of the image, as the Rust tests sampled it (truncated). */
async function pixelAt(png: Uint8Array, x: number, y: number): Promise<[number, number, number]> {
  const { width, height, data } = await decode(png);
  const i = (Math.floor(y * height) * width + Math.floor(x * width)) * 4;
  return [data[i], data[i + 1], data[i + 2]];
}

/** The rendered image's size in pixels. */
async function size(png: Uint8Array): Promise<[number, number]> {
  const { width, height } = await decode(png);
  return [width, height];
}

/** One of www/e2e/fixtures/render/*.pdf (written by `cargo run --example render_fixtures`). */
async function fixture(name: string): Promise<Uint8Array> {
  const response = await fetch(`/e2e/fixtures/render/${name}`);
  if (!response.ok) throw new Error(`fixture ${name}: HTTP ${response.status}`);
  return new Uint8Array(await response.arrayBuffer());
}

/** A `width`×`height` image of one colour, as a PNG file. */
async function solidPng(width: number, height: number, color: string): Promise<Uint8Array> {
  const canvas = new OffscreenCanvas(width, height);
  const context = canvas.getContext("2d")!;
  context.fillStyle = color;
  context.fillRect(0, 0, width, height);
  return new Uint8Array(await (await canvas.convertToBlob({ type: "image/png" })).arrayBuffer());
}

const render = {
  // Operations
  annotate_pdf,
  booklet_pdf,
  compress_images,
  encrypt_pdf,
  list_images,
  move_images,
  nup_pdf,
  page_labels_pdf,
  replace_image,
  restore_encryption,
  rotate_pages,
  watermark_image_pdf,
  watermark_pdf,
  // Rendering, and looking at the result
  renderPng,
  bounds,
  centroid,
  count,
  pixelAt,
  size,
  // Inputs
  fixture,
  solidPng,
};

declare global {
  interface Window {
    __render: typeof render;
  }
}

window.__render = render;
