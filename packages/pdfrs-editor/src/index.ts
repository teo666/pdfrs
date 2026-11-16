// Public entry point of pdfrs-editor: the framework-agnostic document model
// (PdfDocument/PdfEditor) plus the worker-backed low-level operations, ready
// to be wrapped by any UI (the web components in www/, the Vue app, ...).
//
// Everything here runs the wasm module off the main thread: the model never
// calls "pdfrs.js" directly, only through pdfrs-worker-client.ts.
export { EmptyDocumentError, PdfDocument, type GetPreviewsOptions } from "./pdf-model/PdfDocument";
export { PdfEditor, WrongPasswordError } from "./pdf-model/PdfEditor";
export type * from "./pdf-model/types";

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
// Page rendering, with pdf.js: what the model's previews use, for a UI that
// draws pages of bytes it holds itself.
export {
  configureRenderer,
  releaseRenderer,
  renderBitmap,
  renderPages,
  renderPng,
  type RendererOptions,
} from "./render/pdfjs-renderer";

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
