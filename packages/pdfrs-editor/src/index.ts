// Public entry point of pdfrs-editor: the framework-agnostic document model
// (PdfDocument/PdfEditor) plus the worker-backed low-level operations, ready
// to be wrapped by any UI (the web components in www/, the Vue app, ...).
//
// Everything here runs the wasm module off the main thread: the model never
// calls "pdfrs.js" directly, only through pdfrs-worker-client.ts.
export { EmptyDocumentError, PdfDocument, type DocumentMemory, type GetPreviewsOptions } from "./pdf-model/PdfDocument";
export { PdfEditor, WrongPasswordError, type EditorMemory } from "./pdf-model/PdfEditor";
export { engineMemory, releaseEngineMemory } from "./worker/engine-memory";
export type * from "./pdf-model/types";
export { compareDocuments, diffPages, type ComparedPair, type PageDiff } from "./compare/compare";
export { alignPages, fingerprintDistance, type AlignedPair } from "./compare/align";
export { diffPixels, type Pixels, type RasterDiff, type RasterDiffOptions } from "./compare/diff-raster";
export {
  findInPage,
  readPageText,
  boxesOf,
  type PageText,
  type SearchMatch,
  type SearchOptions,
  type TextGlyph,
  type TextRun,
} from "./pdf-model/text-search";

// The low-level operations (merge_pdfs, nup_pdf, ...) live in the
// "pdfrs-editor/operations" subpath; only their option types are re-exported here.
export type {
  Annotation,
  BindingEdge,
  BookletOptions,
  DuplexMode,
  FlowDirection,
  NUpOptions,
  Orientation,
  PageSize,
} from "./worker/pdfrs-worker-client";
export { renderPagesInParallel } from "./worker/preview-worker-pool";

// Text annotations: the engine's layout, mirrored, so a UI can draw the box.
export {
  CSS_FONT,
  isWinAnsi,
  layoutText,
  lineOrigin,
  LINE_HEIGHT,
  PAD,
  type StandardFont,
  type TextAlign,
  type TextContent,
  type TextLayout,
  type TextStyle,
} from "./text/layout";
