// Entry point for www/model-test.html: exposes the pure pdf-model classes on
// `window` purely so www/e2e/pdf-model.mjs can drive them from Playwright's
// `page.evaluate`. Not part of the demo UI (index.html) - PdfDocument/PdfEditor
// don't touch the DOM themselves, this file is the only DOM-adjacent bit,
// and only for test wiring.
import {
  PdfDocument,
  PdfEditor,
  alignPages,
  compareDocuments,
  diffPages,
  diffPixels,
  findInPage,
  readPageText,
  renderPagesInParallel,
} from "pdfrs-editor";
import { read_outline, write_outline } from "pdfrs-editor/operations";

declare global {
  interface Window {
    __pdfModel: {
      PdfDocument: typeof PdfDocument;
      PdfEditor: typeof PdfEditor;
      // Raw operations a test needs to build a fixture or look into a result.
      read_outline: typeof read_outline;
      write_outline: typeof write_outline;
      // Comparing two documents, and its pure parts.
      compareDocuments: typeof compareDocuments;
      diffPages: typeof diffPages;
      alignPages: typeof alignPages;
      diffPixels: typeof diffPixels;
      // Text search as pure functions, tested on made-up glyphs.
      findInPage: typeof findInPage;
      readPageText: typeof readPageText;
      // The preview pool, for e2e/preview-bench.mjs.
      renderPagesInParallel: typeof renderPagesInParallel;
    };
  }
}

window.__pdfModel = {
  PdfDocument,
  PdfEditor,
  compareDocuments,
  diffPages,
  alignPages,
  diffPixels,
  findInPage,
  readPageText,
  read_outline,
  write_outline,
  renderPagesInParallel,
};
