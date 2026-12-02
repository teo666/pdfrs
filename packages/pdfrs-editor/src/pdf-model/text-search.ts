// Searching a page's text: the glyphs the engine reads (PreviewDocument
// .page_text: what each glyph reads as and its box on the page as shown) put
// back together into lines and words, then matched against a query with the
// boxes of what matched. Pure functions, no wasm: tested on their own.

import type { CropRect } from "./types";

/** One glyph as the engine gives it: what it reads as, and its box (fractions of the page as shown). */
export interface TextGlyph {
  s: string;
  x: number;
  y: number;
  w: number;
  h: number;
}

/** The glyphs of one text-showing operation. */
export interface TextRun {
  glyphs: TextGlyph[];
}

/**
 * A page's text, read: `text` as a reader would copy it (spaces between
 * words, a line break between lines), and for each of its characters the
 * glyph it came from (-1 for a space or a break put in between).
 */
export interface PageText {
  text: string;
  glyphs: TextGlyph[];
  glyphOf: number[];
}

/** How to match a query. */
export interface SearchOptions {
  /** Upper and lower case differ. Default false. */
  caseSensitive?: boolean;
  /** Only whole words: not inside a longer one. Default false. */
  wholeWord?: boolean;
  /** Accents differ ("e" doesn't find "è"). Default false. */
  accentSensitive?: boolean;
}

/** A match on a page: its boxes (one per line it spans) and some text around it. */
export interface SearchMatch {
  page: number;
  rects: CropRect[];
  /** The text around it, with the match itself between `before` and `after`. */
  before: string;
  match: string;
  after: string;
}

/**
 * How `b` sits after `a` on a line, if it does: across the page shown (its
 * middle off `a`'s by less than half the height), or down or up it (text on
 * a page turned a quarter: its middle off `a`'s by less than half the
 * width). With the gap between them along the line, and the line's height.
 */
function onLine(a: TextGlyph, b: TextGlyph): { gap: number; size: number } | null {
  const across = Math.max(a.h, b.h);
  if (Math.abs(a.y + a.h / 2 - (b.y + b.h / 2)) < across / 2) return { gap: b.x - (a.x + a.w), size: across };
  const down = Math.max(a.w, b.w);
  if (Math.abs(a.x + a.w / 2 - (b.x + b.w / 2)) < down / 2) {
    return { gap: Math.max(b.y - (a.y + a.h), a.y - (b.y + b.h)), size: down };
  }
  return null;
}

/**
 * Puts the runs back together. Glyphs come in drawing order, which for
 * nearly every PDF is reading order; between two glyphs goes a line break
 * when the next one sits on another line (see `onLine`: across the page, or
 * down it on a page turned a quarter), or a space when there's a gap along
 * the line of more than a fifth of its height and no space glyph already.
 */
export function readPageText(runs: TextRun[]): PageText {
  const glyphs: TextGlyph[] = [];
  const glyphOf: number[] = [];
  let text = "";
  let previous: TextGlyph | null = null;
  for (const run of runs) {
    for (const glyph of run.glyphs) {
      if (previous) {
        const line = onLine(previous, glyph);
        const lastIsSpace = /\s$/.test(text);
        if (!line) {
          text += "\n";
          glyphOf.push(-1);
        } else if (!lastIsSpace && !/^\s/.test(glyph.s) && line.gap > line.size / 5) {
          text += " ";
          glyphOf.push(-1);
        }
      }
      const index = glyphs.push(glyph) - 1;
      // One entry per code unit, like the offsets into `text`.
      text += glyph.s;
      for (let k = 0; k < glyph.s.length; k++) glyphOf.push(index);
      previous = glyph;
    }
  }
  return { text, glyphs, glyphOf };
}

/**
 * The text as it's searched, character by character with where each came
 * from in `PageText.text`: compatibility forms unfolded (ligatures,
 * full-width letters), case and accents folded unless asked, any run of
 * spaces and breaks one space, and a word hyphenated at a line's end joined.
 */
function searchable(text: string, options: SearchOptions): { chars: string[]; source: number[] } {
  const chars: string[] = [];
  const source: number[] = [];
  const original = [...text];
  let offset = 0;
  for (let i = 0; i < original.length; i++) {
    const char = original[i]!;
    const at = offset;
    offset += char.length;
    // "-" then a line break, between letters: a word cut in two.
    if (char === "-" && original[i + 1] === "\n" && /\p{L}/u.test(original[i - 1] ?? "") && /\p{L}/u.test(original[i + 2] ?? "")) {
      offset += 1;
      i += 1;
      continue;
    }
    if (/\s/.test(char)) {
      if (chars.length > 0 && chars[chars.length - 1] !== " ") {
        chars.push(" ");
        source.push(at);
      }
      continue;
    }
    let folded = char.normalize("NFKC");
    if (!options.caseSensitive) folded = folded.toLocaleLowerCase();
    if (!options.accentSensitive) folded = folded.normalize("NFD").replace(/\p{M}/gu, "");
    for (const part of folded) {
      chars.push(part);
      source.push(at);
    }
  }
  return { chars, source };
}

/** The query folded like the text (see `searchable`). */
function foldQuery(query: string, options: SearchOptions): string {
  return searchable(query.trim(), options).chars.join("");
}

const isWordChar = (char: string | undefined) => char !== undefined && /[\p{L}\p{N}]/u.test(char);

/**
 * Every match of `query` on a page read with `readPageText`, in reading
 * order, each with its boxes: the glyphs it covers, one box per line.
 */
export function findInPage(page: number, read: PageText, query: string, options: SearchOptions = {}): SearchMatch[] {
  const needle = foldQuery(query, options);
  if (!needle) return [];
  const { chars, source } = searchable(read.text, options);
  const haystack = chars.join("");
  // Each folded character is one code unit or more: map string offsets back.
  const unitToChar: number[] = [];
  chars.forEach((char, index) => {
    for (let k = 0; k < char.length; k++) unitToChar.push(index);
  });
  const matches: SearchMatch[] = [];
  let from = 0;
  for (;;) {
    const found = haystack.indexOf(needle, from);
    if (found === -1) break;
    from = found + Math.max(1, needle.length);
    const first = unitToChar[found]!;
    const last = unitToChar[found + needle.length - 1]!;
    if (options.wholeWord && (isWordChar(chars[first - 1]) || isWordChar(chars[last + 1]))) continue;
    const start = source[first]!;
    const end = (source[last + 1] ?? read.text.length) as number;
    matches.push({
      page,
      rects: boxesOf(read, start, end),
      before: read.text.slice(Math.max(0, start - 40), start).replace(/\s+/g, " ").trimStart(),
      match: read.text.slice(start, end).replace(/\s+/g, " "),
      after: read.text.slice(end, end + 40).replace(/\s+/g, " ").trimEnd(),
    });
  }
  return matches;
}

/** The boxes of the glyphs behind `text[start, end)`: consecutive glyphs on one line make one box. */
export function boxesOf(read: PageText, start: number, end: number): CropRect[] {
  const indices: number[] = [];
  for (let i = start; i < end; i++) {
    const glyph = read.glyphOf[i];
    if (glyph !== undefined && glyph >= 0 && indices[indices.length - 1] !== glyph) indices.push(glyph);
  }
  const rects: CropRect[] = [];
  let current: { x0: number; y0: number; x1: number; y1: number } | null = null;
  let previous: TextGlyph | null = null;
  const flush = () => {
    if (current) rects.push({ x: current.x0, y: current.y0, width: current.x1 - current.x0, height: current.y1 - current.y0 });
  };
  for (const index of indices) {
    const glyph = read.glyphs[index]!;
    const sameLine = previous !== null && onLine(previous, glyph) !== null;
    if (current && sameLine) {
      current = {
        x0: Math.min(current.x0, glyph.x),
        y0: Math.min(current.y0, glyph.y),
        x1: Math.max(current.x1, glyph.x + glyph.w),
        y1: Math.max(current.y1, glyph.y + glyph.h),
      };
    } else {
      flush();
      current = { x0: glyph.x, y0: glyph.y, x1: glyph.x + glyph.w, y1: glyph.y + glyph.h };
    }
    previous = glyph;
  }
  flush();
  return rects;
}
