// Where two renders of a page differ: the changed pixels gathered into a few
// rectangles. Pure functions over RGBA pixels.

import type { CropRect } from "../pdf-model/types";

/** RGBA pixels, four bytes each, rows from the top. */
export interface Pixels {
  width: number;
  height: number;
  data: Uint8ClampedArray | Uint8Array;
}

export interface RasterDiffOptions {
  /** A pixel changed when a channel moved by more than this (0-255). Default 40: anti-aliasing stays under it. */
  threshold?: number;
  /** Cells this many pixels a side. Default 8. */
  cell?: number;
  /** A cell changed with at least this many changed pixels. Default 3. */
  minPixels?: number;
}

/** The changed areas, as fractions of the page, and the share of cells changed. */
export interface RasterDiff {
  boxes: CropRect[];
  changedRatio: number;
}

/**
 * The rectangles where `a` and `b` (the same size) differ: pixels beyond the
 * threshold, counted per cell; changed cells grown by one cell so nearby
 * changes merge; then each group of touching cells is one rectangle.
 */
export function diffPixels(a: Pixels, b: Pixels, options: RasterDiffOptions = {}): RasterDiff {
  if (a.width !== b.width || a.height !== b.height) throw new Error("le due pagine non hanno la stessa misura");
  const threshold = options.threshold ?? 40;
  const size = Math.max(1, options.cell ?? 8);
  const minPixels = options.minPixels ?? 3;
  const columns = Math.ceil(a.width / size);
  const rows = Math.ceil(a.height / size);
  const counts = new Uint32Array(columns * rows);
  for (let y = 0; y < a.height; y++) {
    for (let x = 0; x < a.width; x++) {
      const at = (y * a.width + x) * 4;
      if (
        Math.abs(a.data[at]! - b.data[at]!) > threshold ||
        Math.abs(a.data[at + 1]! - b.data[at + 1]!) > threshold ||
        Math.abs(a.data[at + 2]! - b.data[at + 2]!) > threshold
      ) {
        counts[Math.floor(y / size) * columns + Math.floor(x / size)]! += 1;
      }
    }
  }
  const changed = new Uint8Array(columns * rows);
  let changedCells = 0;
  for (let k = 0; k < counts.length; k++) {
    if (counts[k]! >= minPixels) {
      changed[k] = 1;
      changedCells++;
    }
  }
  // Grown by one cell.
  const grown = new Uint8Array(columns * rows);
  for (let r = 0; r < rows; r++) {
    for (let c = 0; c < columns; c++) {
      if (!changed[r * columns + c]) continue;
      for (let dr = -1; dr <= 1; dr++) {
        for (let dc = -1; dc <= 1; dc++) {
          const rr = r + dr;
          const cc = c + dc;
          if (rr >= 0 && rr < rows && cc >= 0 && cc < columns) grown[rr * columns + cc] = 1;
        }
      }
    }
  }
  // Groups of touching cells, one rectangle each.
  const seen = new Uint8Array(columns * rows);
  const boxes: CropRect[] = [];
  for (let start = 0; start < grown.length; start++) {
    if (!grown[start] || seen[start]) continue;
    let [c0, r0, c1, r1] = [start % columns, Math.floor(start / columns), start % columns, Math.floor(start / columns)];
    const stack = [start];
    seen[start] = 1;
    while (stack.length) {
      const k = stack.pop()!;
      const c = k % columns;
      const r = Math.floor(k / columns);
      c0 = Math.min(c0, c);
      c1 = Math.max(c1, c);
      r0 = Math.min(r0, r);
      r1 = Math.max(r1, r);
      for (const [dc, dr] of [[1, 0], [-1, 0], [0, 1], [0, -1]] as const) {
        const cc = c + dc;
        const rr = r + dr;
        if (cc < 0 || cc >= columns || rr < 0 || rr >= rows) continue;
        const next = rr * columns + cc;
        if (grown[next] && !seen[next]) {
          seen[next] = 1;
          stack.push(next);
        }
      }
    }
    const x0 = (c0 * size) / a.width;
    const y0 = (r0 * size) / a.height;
    boxes.push({
      x: x0,
      y: y0,
      width: Math.min(1, ((c1 + 1) * size) / a.width) - x0,
      height: Math.min(1, ((r1 + 1) * size) / a.height) - y0,
    });
  }
  return { boxes, changedRatio: counts.length ? changedCells / counts.length : 0 };
}
