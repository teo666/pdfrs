// Vite plugin: pdf.js's data files where the renderer looks for them
// (render/pdfjs-renderer.ts, `configureRenderer`): `pdfjs/` next to the page,
// holding `wasm/` (JPEG 2000, JBIG2, colour management), `cmaps/` (text in
// CJK fonts), `standard_fonts/` (the 14 standard fonts when a PDF doesn't
// embed them) and `iccs/`, as pdfjs-dist ships them, plus pdf.js's licence.
// Served from the installed package while developing, emitted on build.
//
//   import { pdfjsAssets } from "pdfrs-editor/vite-plugin";
//   export default defineConfig({ plugins: [pdfjsAssets()] });
import { createRequire } from "node:module";
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import path from "node:path";

const require = createRequire(import.meta.url);
const root = path.dirname(require.resolve("pdfjs-dist/package.json"));
const FOLDERS = ["wasm", "cmaps", "standard_fonts", "iccs"];
// The scripting sandbox (PDF JavaScript) isn't used, and source maps aren't shipped.
const SKIP = /quickjs|\.map$/;
const TYPES = {
  ".wasm": "application/wasm",
  ".js": "text/javascript",
  ".mjs": "text/javascript",
  ".ttf": "font/ttf",
};

/** Every file to ship, as [path under `pdfjs/`, absolute source path]. */
function files() {
  const out = [["LICENSE", path.join(root, "LICENSE")]];
  for (const folder of FOLDERS) {
    for (const name of readdirSync(path.join(root, folder))) {
      const source = path.join(root, folder, name);
      if (!SKIP.test(name) && statSync(source).isFile()) out.push([`${folder}/${name}`, source]);
    }
  }
  return out;
}

/** @param {{ dir?: string }} [options] `dir`: the folder under the site's base (default `pdfjs`). */
export function pdfjsAssets({ dir = "pdfjs" } = {}) {
  let prefix = `/${dir}/`;
  return {
    name: "pdfrs-pdfjs-assets",
    configResolved(config) {
      // A relative base (an extension's "./") is "/" for the dev server.
      const base = config.base.startsWith("/") ? config.base : "/";
      prefix = `${base.replace(/\/$/, "")}/${dir}/`;
    },
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        const url = decodeURIComponent((req.url ?? "").split("?")[0]);
        if (!url.startsWith(prefix)) return next();
        const relative = url.slice(prefix.length);
        const [folder] = relative.split("/");
        const source = relative === "LICENSE" ? path.join(root, "LICENSE") : path.join(root, relative);
        if (
          (relative !== "LICENSE" && !FOLDERS.includes(folder)) ||
          relative.includes("..") ||
          SKIP.test(relative) ||
          !existsSync(source) ||
          !statSync(source).isFile()
        ) {
          return next();
        }
        res.setHeader("Content-Type", TYPES[path.extname(source)] ?? "application/octet-stream");
        res.end(readFileSync(source));
      });
    },
    generateBundle() {
      for (const [name, source] of files()) {
        this.emitFile({ type: "asset", fileName: `${dir}/${name}`, source: readFileSync(source) });
      }
    },
  };
}
