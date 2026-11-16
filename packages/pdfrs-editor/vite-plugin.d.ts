// Types for vite-plugin.mjs. Returns a Vite plugin; typed loosely so this
// package doesn't depend on Vite's own types.
/** pdf.js's data files at `<base><dir>/` (default `pdfjs`): served while developing, emitted on build. */
// eslint-disable-next-line @typescript-eslint/no-explicit-any
export declare function pdfjsAssets(options?: { dir?: string }): any;
