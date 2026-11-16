// Pixel checks: what a reader sees once the wasm engine has edited a page.
// Each check builds a PDF with the engine's operations (watermarks, page
// labels, annotations, image moves, N-up, booklets, image replacement and
// compression, encryption), renders a page with pdf.js and looks at where
// the ink landed. They replace the Rust tests that rendered with hayro (one
// check per Rust test, named after what it checks, with the same thresholds
// unless a comment says otherwise), driven from a real browser page
// (www/render-test.html, which exposes window.__render).
//
// The input PDFs the operations can't make themselves are in
// e2e/fixtures/render/, written by `cargo run --example render_fixtures`.
//
// Run with `node e2e/render-checks.mjs` (starts its own Vite dev server on port 5192).
import { chromium } from "playwright";
import { spawn } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const dirname = path.dirname(fileURLToPath(import.meta.url));
const wwwRoot = path.resolve(dirname, "..");
const port = 5192;
const baseUrl = `http://localhost:${port}/render-test.html`;

async function waitForServer(url, timeoutMs) {
  const deadline = Date.now() + timeoutMs;
  while (Date.now() < deadline) {
    try {
      const res = await fetch(url);
      if (res.ok) return;
    } catch {
      // server not up yet
    }
    await new Promise((resolve) => setTimeout(resolve, 300));
  }
  throw new Error(`Timed out waiting for dev server at ${url}`);
}

const viteBin = path.join(wwwRoot, "node_modules", ".bin", "vite");
const vite = spawn(viteBin, ["--port", String(port), "--strictPort"], {
  cwd: wwwRoot,
  stdio: "ignore",
});

async function main() {
  await waitForServer(baseUrl, 20_000);

  const browser = await chromium.launch();
  const page = await browser.newPage();
  const consoleErrors = [];
  page.on("console", (msg) => {
    if (msg.type() === "error") consoleErrors.push(msg.text());
  });
  page.on("pageerror", (err) => consoleErrors.push(`pageerror: ${err.message}`));

  await page.goto(baseUrl, { waitUntil: "networkidle" });
  await page.waitForFunction(() => Boolean(window.__render));

  // Shared by the checks below, in the page: the options of the Rust tests'
  // helpers, as the operations take them (camelCase JSON).
  await page.evaluate(() => {
    const r = window.__render;
    window.__h = {
      // watermark.rs `options(text)`: Helvetica bold, red, opaque, fit, upright, centred, over.
      textWatermark: (text, more = {}) => ({
        text,
        font: "helvetica",
        bold: true,
        italic: false,
        color: "#ff0000",
        align: "center",
        opacity: 1,
        size: "fit",
        angle: 0,
        position: "center",
        layer: "over",
        ...more,
      }),
      // watermark.rs `image_options()`.
      imageWatermark: (more = {}) => ({ opacity: 1, size: "fit", angle: 0, position: "center", layer: "over", ...more }),
      // watermark.rs `red_image()`: 4 x 2, opaque red.
      redImage: () => new Uint8Array(new Array(8).fill([255, 0, 0, 255]).flat()),
      // stamp.rs `at(page, x, y, width, asset)` and `turned(..., rotation)`.
      at: (page, x, y, width, asset) => ({ page, x, y, width, rotation: 0, opacity: 1, layer: "over", kind: "image", asset }),
      turned: (page, x, y, width, asset, rotation) => ({ ...window.__h.at(page, x, y, width, asset), rotation }),
      // stamp.rs `text_at(...)`: red Helvetica bold, aligned left.
      textAt: (page, x, y, width, text) => ({
        page, x, y, width, rotation: 0, opacity: 1, layer: "over",
        kind: "text", text, font: "helvetica", bold: true, italic: false, color: "#ff0000", align: "left",
      }),
      // A `side`×`side` image of one opaque colour, RGBA.
      square: (rgba, side = 16) => new Uint8Array(new Array(side * side).fill(rgba).flat()),
      // stamp.rs `marker_image()`: a red band across the top quarter, a blue
      // band down the left quarter, transparent elsewhere; 40 x 40.
      marker: () => {
        const pixels = [];
        for (let y = 0; y < 40; y++) {
          for (let x = 0; x < 40; x++) {
            if (y < 10) pixels.push(220, 30, 30, 255);
            else if (x < 10) pixels.push(30, 60, 220, 255);
            else pixels.push(0, 0, 0, 0);
          }
        }
        return new Uint8Array(pixels);
      },
      // The Rust tests' colour picks.
      red: (r, g, b) => r > 150 && g < 100 && b < 100, // watermark.rs
      stampRed: (r, g, b) => r > 120 && g < 80 && b < 80, // stamp.rs red_centroid
      stampBlue: (r, g, b) => b > 120 && r < 80 && g < 80,
      markerRed: (r, g, b) => r > 150 && g < 90 && b < 90,
      markerBlue: (r, g, b) => b > 150 && r < 90 && g < 120,
      pureRed: (r, g, b) => r > 200 && g < 60 && b < 60, // images.rs, nup.rs
      pureBlue: (r, g, b) => b > 200 && r < 60 && g < 60,
      centre: ([left, top, right, bottom]) => [(left + right) / 2, (top + bottom) / 2],
      // Page 1 at 0.5, as the Rust tests rendered.
      page1: (bytes) => r.renderPng(bytes, 1, 0.5),
      // stamp.rs `marker_bands_of(rotation, placement)`: (red, blue) centroids
      // of the marker placed on the page turned by `rotation`.
      markerBands: async (rotation, placement) => {
        const h = window.__h;
        const name = rotation === 0 ? "one_page.pdf" : `one_page_rotate_${rotation}.pdf`;
        const bytes = await r.annotate_pdf(await r.fixture(name), [h.marker()], [{ width: 40, height: 40 }], [placement]);
        const png = await h.page1(bytes);
        return [await r.centroid(png, h.markerRed), await r.centroid(png, h.markerBlue)];
      },
    };
  });

  const results = {};

  // ===== watermark.rs render_tests =========================================

  // fits_the_page_in_the_middle
  results["text watermark: fit, centred, about 80% of the width"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const bytes = await r.watermark_pdf(await r.fixture("one_page.pdf"), h.textWatermark("BOZZA"));
    const found = await r.bounds(await h.page1(bytes), h.red);
    if (!found) return "the watermark should show";
    const [x, y] = h.centre(found.box);
    const width = found.box[2] - found.box[0];
    return (Math.abs(x - 0.5) < 0.03 && Math.abs(y - 0.5) < 0.03 && width > 0.65 && width <= 0.81) || { box: found.box };
  });

  // on_the_diagonal_it_stays_inside_the_page
  results["text watermark at 45 degrees stays inside the page, rising"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const bytes = await r.watermark_pdf(await r.fixture("one_page.pdf"), h.textWatermark("BOZZA", { angle: 45 }));
    const found = await r.bounds(await h.page1(bytes), h.red);
    if (!found) return "the watermark should show";
    const b = found.box;
    return (b[0] > 0.05 && b[1] > 0.05 && b[2] < 0.95 && b[3] < 0.95 && b[3] - b[1] > 0.3) || { box: b };
  });

  // at_the_top_and_at_the_bottom
  results["text watermark at the top and at the bottom"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const failures = [];
    for (const [position, from, to] of [["top", 0, 0.25], ["bottom", 0.75, 1]]) {
      const options = h.textWatermark("BOZZA", { position, size: 40 });
      const bytes = await r.watermark_pdf(await r.fixture("one_page.pdf"), options);
      const found = await r.bounds(await h.page1(bytes), h.red);
      const inside = (v) => v >= from && v < to;
      if (!found || !inside(found.box[1]) || !inside(found.box[3])) failures.push({ position, box: found?.box });
    }
    return failures.length === 0 || failures;
  });

  // see_through_with_a_low_opacity
  results["text watermark at 30% opacity is light red, no full red"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const bytes = await r.watermark_pdf(await r.fixture("one_page.pdf"), h.textWatermark("BOZZA", { opacity: 0.3 }));
    const png = await h.page1(bytes);
    const full = await r.bounds(png, h.red);
    // Red at 30% over white: (255, ~178, ~178).
    const pink = await r.bounds(png, (red, g, b) => red > 240 && g >= 150 && g < 215 && b >= 150 && b < 215);
    return (full === null && pink !== null) || { full, pink: pink?.box ?? null };
  });

  // under_the_content_a_filled_page_hides_it
  results["text watermark under a page painted over is hidden, over it shows"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const black = await r.fixture("black_page.pdf");
    const under = await r.watermark_pdf(black, h.textWatermark("BOZZA", { layer: "under" }));
    const over = await r.watermark_pdf(black, h.textWatermark("BOZZA"));
    const hidden = await r.bounds(await h.page1(under), h.red);
    const shown = await r.bounds(await h.page1(over), h.red);
    return (hidden === null && shown !== null) || { under: hidden, over: shown };
  });

  // upright_and_centred_on_a_turned_page
  results["text watermark upright and centred on a page turned by /Rotate 90"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const bytes = await r.watermark_pdf(await r.fixture("one_page_rotate_90.pdf"), h.textWatermark("BOZZA"));
    const found = await r.bounds(await h.page1(bytes), h.red);
    if (!found) return "the watermark should show";
    const b = found.box;
    const [x, y] = h.centre(b);
    // Vertically 0.035, not the Rust test's 0.03. The engine centres the line
    // box (ascender + descender), so capitals alone sit ~0.1 em above the
    // middle: on this landscape page that is already ~0.03 of its height.
    // pdf.js's Helvetica-Bold substitute draws the O's overshoot 2-3 px
    // higher than hayro did (same bottom, same sides), which tips the
    // centre from 0.471 (hayro) to 0.466.
    return (Math.abs(x - 0.5) < 0.03 && Math.abs(y - 0.5) < 0.035 && b[2] - b[0] > 3 * (b[3] - b[1])) || { box: b };
  });

  // centred_on_the_part_of_the_page_shown
  results["text watermark centred on the CropBox"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const bytes = await r.watermark_pdf(await r.fixture("crop_top_half.pdf"), h.textWatermark("BOZZA"));
    const found = await r.bounds(await h.page1(bytes), h.red);
    if (!found) return "the watermark should show";
    const [x, y] = h.centre(found.box);
    // Vertically 0.035, not 0.03: the same O overshoot as on the turned page
    // above (the shown part is as short, 421 points): 0.466 here, 0.471 with hayro.
    return (Math.abs(x - 0.5) < 0.03 && Math.abs(y - 0.5) < 0.035) || { box: found.box };
  });

  // labels_at_the_bottom_centre_and_the_top_right
  const labelled = (position, fixture) =>
    page.evaluate(
      async ([position, fixture]) => {
        const r = window.__render, h = window.__h;
        const options = {
          items: [{ page: 1, text: "Pagina 1 di 9" }],
          position,
          size: 14,
          font: "helvetica",
          bold: true,
          italic: false,
          color: "#ff0000",
          margin: 36,
        };
        const bytes = await r.page_labels_pdf(await r.fixture(fixture), options);
        return (await r.bounds(await h.page1(bytes), h.red))?.box ?? null;
      },
      [position, fixture],
    );
  {
    const bottom = await labelled("bottom-center", "one_page.pdf");
    const topRight = await labelled("top-right", "one_page.pdf");
    const okBottom =
      bottom !== null &&
      Math.abs((bottom[0] + bottom[2]) / 2 - 0.5) < 0.02 &&
      bottom[3] < 1 - 36 / 842 + 0.005 &&
      bottom[1] > 0.9;
    const okTopRight =
      topRight !== null &&
      topRight[2] < 1 - 36 / 595 + 0.005 &&
      topRight[2] > 0.85 &&
      topRight[1] > 36 / 842 - 0.005 &&
      topRight[3] < 0.1;
    results["page label at the bottom centre and at the top right, inside the margin"] =
      (okBottom && okTopRight) || { bottom, topRight };
  }

  // upright_at_the_bottom_of_a_turned_page
  {
    const b = await labelled("bottom-center", "one_page_rotate_90.pdf");
    results["page label upright at the bottom of a page turned by /Rotate 90"] =
      (b !== null && Math.abs((b[0] + b[2]) / 2 - 0.5) < 0.02 && b[1] > 0.85 && b[2] - b[0] > 3 * (b[3] - b[1])) || {
        box: b,
      };
  }

  // an_image_fits_the_page_in_the_middle_or_takes_its_share
  results["image watermark: fit is centred at 80% of the width, size 0.5 half of it"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const one = await r.fixture("one_page.pdf");
    const fit = await r.bounds(await h.page1(await r.watermark_image_pdf(one, h.redImage(), 4, 2, h.imageWatermark())), h.red);
    const half = await r.bounds(
      await h.page1(await r.watermark_image_pdf(one, h.redImage(), 4, 2, h.imageWatermark({ size: 0.5 }))),
      h.red,
    );
    if (!fit || !half) return { fit, half };
    const [x, y] = h.centre(fit.box);
    const ok =
      Math.abs(x - 0.5) < 0.02 &&
      Math.abs(y - 0.5) < 0.02 &&
      Math.abs(fit.box[2] - fit.box[0] - 0.8) < 0.02 &&
      Math.abs(half.box[2] - half.box[0] - 0.5) < 0.02;
    return ok || { fit: fit.box, half: half.box };
  });

  // an_image_see_through_and_under_the_content
  results["image watermark at 30% has no full red; under a page painted over it is hidden"] = await page.evaluate(
    async () => {
      const r = window.__render, h = window.__h;
      const faint = await r.watermark_image_pdf(await r.fixture("one_page.pdf"), h.redImage(), 4, 2, h.imageWatermark({ opacity: 0.3 }));
      const faintRed = await r.bounds(await h.page1(faint), h.red);
      const under = await r.watermark_image_pdf(await r.fixture("black_page.pdf"), h.redImage(), 4, 2, h.imageWatermark({ layer: "under" }));
      const shown = await r.bounds(await h.page1(under), h.red);
      // As in the Rust test: a renderer can leave a one-pixel seam of the
      // image's anti-aliased edge under the fill; anything wider would be
      // the image showing.
      const hidden = shown === null || shown.box[2] - shown.box[0] < 0.01 || shown.box[3] - shown.box[1] < 0.01;
      return (faintRed === null && hidden) || { faint: faintRed, under: shown };
    },
  );

  // ===== stamp.rs render_tests ==============================================

  // lands_where_it_was_placed_on_an_unrotated_page
  results["image annotation lands top-left where placed"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const bytes = await r.annotate_pdf(await r.fixture("one_page.pdf"), [h.square([255, 0, 0, 255])], [{ width: 16, height: 16 }], [
      h.at(1, 0.05, 0.05, 0.2, 0),
    ]);
    const c = await r.centroid(await h.page1(bytes), h.stampRed);
    return (c !== null && c[0] < 0.4 && c[1] < 0.4) || { centroid: c };
  });

  // text_lands_where_it_was_placed_upright_and_on_a_rotated_page
  results["text annotation lands bottom-right where placed, on an upright and a /Rotate 90 page"] = await page.evaluate(
    async () => {
      const r = window.__render, h = window.__h;
      const failures = [];
      for (const fixture of ["one_page.pdf", "one_page_rotate_90.pdf"]) {
        const bytes = await r.annotate_pdf(await r.fixture(fixture), [], [], [h.textAt(1, 0.55, 0.75, 0.4, "PDFRS")]);
        const c = await r.centroid(await h.page1(bytes), h.stampRed);
        if (!(c !== null && c[0] > 0.55 && c[1] > 0.7)) failures.push({ fixture, centroid: c });
      }
      return failures.length === 0 || failures;
    },
  );

  // lands_where_it_was_placed_on_rotated_pages
  results["image annotation lands top-left as displayed on /Rotate 90, 180, 270"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const failures = [];
    for (const rotation of [90, 180, 270]) {
      const bytes = await r.annotate_pdf(
        await r.fixture(`one_page_rotate_${rotation}.pdf`),
        [h.square([255, 0, 0, 255])],
        [{ width: 16, height: 16 }],
        [h.at(1, 0.05, 0.05, 0.2, 0)],
      );
      const c = await r.centroid(await h.page1(bytes), h.stampRed);
      if (!(c !== null && c[0] < 0.4 && c[1] < 0.4)) failures.push({ rotation, centroid: c });
    }
    return failures.length === 0 || failures;
  });

  // each_page_gets_its_own_annotation
  results["each page gets its own annotation, nothing leaks onto the other"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const bytes = await r.annotate_pdf(
      await r.fixture("two_pages.pdf"),
      [h.square([255, 0, 0, 255]), h.square([0, 0, 255, 255])],
      [{ width: 16, height: 16 }, { width: 16, height: 16 }],
      // Red top-left of page 1, blue bottom-right of page 2.
      [h.at(1, 0.05, 0.05, 0.2, 0), h.at(2, 0.7, 0.8, 0.2, 1)],
    );
    const page1 = await r.renderPng(bytes, 1, 0.5);
    const page2 = await r.renderPng(bytes, 2, 0.5);
    const red = await r.centroid(page1, h.stampRed);
    const blue = await r.centroid(page2, h.stampBlue);
    const blueOnPage1 = await r.count(page1, h.stampBlue);
    const ok = red !== null && red[0] < 0.4 && red[1] < 0.4 && blue !== null && blue[0] > 0.6 && blue[1] > 0.6 && blueOnPage1 === 0;
    return ok || { red, blue, blueOnPage1 };
  });

  // a_different_placement_lands_in_a_different_corner
  results["image annotation placed bottom-right lands bottom-right"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const bytes = await r.annotate_pdf(await r.fixture("one_page.pdf"), [h.square([255, 0, 0, 255])], [{ width: 16, height: 16 }], [
      h.at(1, 0.7, 0.8, 0.2, 0),
    ]);
    const c = await r.centroid(await h.page1(bytes), h.stampRed);
    return (c !== null && c[0] > 0.6 && c[1] > 0.6) || { centroid: c };
  });

  // the_image_is_not_flipped_or_mirrored_on_any_rotation
  results["annotation image not flipped or mirrored on /Rotate 0, 90, 180, 270"] = await page.evaluate(async () => {
    const h = window.__h;
    const failures = [];
    for (const rotation of [0, 90, 180, 270]) {
      const [red, blue] = await h.markerBands(rotation, h.at(1, 0.2, 0.2, 0.4, 0));
      // Red band above the blue one, blue left of the red one's centre.
      if (!(red && blue && red[1] < blue[1] && blue[0] < red[0])) failures.push({ rotation, red, blue });
    }
    return failures.length === 0 || failures;
  });

  // survives_a_page_that_leaves_a_transform_in_effect
  results["annotation unaffected by a transform the page's content leaves in effect"] = await page.evaluate(async () => {
    const h = window.__h, r = window.__render;
    const bands = async (fixture) => {
      const bytes = await r.annotate_pdf(await r.fixture(fixture), [h.marker()], [{ width: 40, height: 40 }], [
        h.at(1, 0.2, 0.2, 0.4, 0),
      ]);
      const png = await h.page1(bytes);
      return [await r.centroid(png, h.markerRed), await r.centroid(png, h.markerBlue)];
    };
    const clean = await bands("one_page.pdf");
    const dirty = await bands("dirty_transform.pdf");
    const near = (a, b) => a !== null && b !== null && Math.abs(a[0] - b[0]) < 0.01 && Math.abs(a[1] - b[1]) < 0.01;
    return (near(clean[0], dirty[0]) && near(clean[1], dirty[1])) || { clean, dirty };
  });

  // the_image_turns_clockwise_as_the_reader_sees_it
  results["annotation rotation turns clockwise as the reader sees it"] = await page.evaluate(async () => {
    const h = window.__h;
    const placement = (rotation) => h.turned(1, 0.3, 0.3, 0.4, 0, rotation);
    const [up] = await h.markerBands(0, placement(0));
    const [right] = await h.markerBands(0, placement(90));
    const [down] = await h.markerBands(0, placement(180));
    const [left] = await h.markerBands(0, placement(270));
    if (!up || !right || !down || !left) return { up, right, down, left };
    const ok =
      right[0] > up[0] && Math.abs(right[1] - up[1]) < 0.12 && // a quarter turn: the top band to the right
      down[1] > up[1] && Math.abs(down[0] - up[0]) < 0.12 && // half a turn: to the bottom
      left[0] < up[0] && Math.abs(left[1] - up[1]) < 0.12; // three quarters: to the left
    return ok || { up, right, down, left };
  });

  // annotation_rotation_composes_with_the_page_rotation
  results["annotation rotation composes with the page's /Rotate"] = await page.evaluate(async () => {
    const h = window.__h;
    const failures = [];
    for (const rotation of [0, 90, 180, 270]) {
      const [upright] = await h.markerBands(rotation, h.turned(1, 0.3, 0.3, 0.4, 0, 0));
      const [turned] = await h.markerBands(rotation, h.turned(1, 0.3, 0.3, 0.4, 0, 90));
      if (!(upright && turned && turned[0] > upright[0])) failures.push({ rotation, upright, turned });
    }
    return failures.length === 0 || failures;
  });

  // transparent_pixels_do_not_paint
  results["fully transparent annotation pixels paint nothing"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const bytes = await r.annotate_pdf(await r.fixture("one_page.pdf"), [h.square([255, 0, 0, 0])], [{ width: 16, height: 16 }], [
      h.at(1, 0.05, 0.05, 0.4, 0),
    ]);
    const red = await r.count(await h.page1(bytes), h.stampRed);
    return red === 0 || { red };
  });

  // on_a_cropped_page_the_stamp_lands_where_it_was_put_on_the_preview
  results["on a cropped page (upright and /Rotate 90) the annotation lands where it was put"] = await page.evaluate(
    async () => {
      const r = window.__render, h = window.__h;
      const failures = [];
      for (const rotation of [0, 90]) {
        const bytes = await r.annotate_pdf(
          await r.fixture(`crop_100_200_500_700_rotate_${rotation}.pdf`),
          [h.square([255, 0, 0, 255])],
          [{ width: 16, height: 16 }],
          [h.at(1, 0.5, 0.5, 0.2, 0)],
        );
        // The square's side is a fifth of the shown width; its height, as a
        // fraction, depends on the shown proportions (400x500, or 500x400 turned).
        const [shownWidth, shownHeight] = rotation === 90 ? [500, 400] : [400, 500];
        const expected = [0.6, 0.5 + ((0.2 * shownWidth) / shownHeight) / 2];
        const c = await r.centroid(await h.page1(bytes), h.stampRed);
        if (!(c && Math.abs(c[0] - expected[0]) < 0.02 && Math.abs(c[1] - expected[1]) < 0.02)) {
          failures.push({ rotation, expected, centroid: c });
        }
      }
      return failures.length === 0 || failures;
    },
  );

  // ===== images.rs move_render_tests ========================================

  // drawn_turned
  results["image turned 90 degrees in place stands up, centred where it was"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const bytes = await r.fixture("image_centred.pdf"); // 238 x 84.2 points, centred
    const before = (await r.list_images(bytes)).placements[0];
    const moved = await r.move_images(bytes, [
      { id: before.id, x: before.x, y: before.y, width: before.width, height: before.height, rotation: 90 },
    ]);
    const found = await r.bounds(await h.page1(moved), h.pureRed);
    if (!found) return "the image should show";
    const [left, top, right, bottom] = found.box;
    const near = (a, b) => Math.abs(a - b) < 0.01;
    // Standing up now: as wide as it was tall, centred where it was.
    const ok =
      near((left + right) / 2, 0.5) &&
      near((top + bottom) / 2, 0.5) &&
      near(right - left, 84.2 / 595) &&
      near(bottom - top, 238 / 842);
    return ok || { box: found.box };
  });

  // drawn_where_it_was_moved_and_nowhere_else
  results["image moved is drawn in its new box and nowhere else"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const moved = await r.move_images(await r.fixture("image_top_left.pdf"), [
      { id: "p1#0", x: 0.5, y: 0.7, width: 0.4, height: 0.2, rotation: 0 },
    ]);
    const found = await r.bounds(await h.page1(moved), h.pureRed);
    if (!found) return "the image should show";
    const [left, top, right, bottom] = found.box;
    const near = (a, b) => Math.abs(a - b) < 0.01;
    return (near(left, 0.5) && near(top, 0.7) && near(right, 0.9) && near(bottom, 0.9)) || { box: found.box };
  });

  // ===== nup.rs crop_box_tests ==============================================

  // a_native_one_up_sheet_is_the_crop_box
  results["native 1-up sheet is the CropBox: its size, nothing it hides"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const sheet = await r.nup_pdf(await r.fixture("crop_red_blue.pdf"), { layout: 1, pageSize: "native", margin: 0 });
    const png = await h.page1(sheet);
    // 400 x 500 points at 0.5.
    const [width, height] = await r.size(png);
    const red = await r.count(png, h.pureRed);
    const blue = await r.count(png, h.pureBlue);
    return (width === 200 && height === 250 && red === 0 && blue > 0) || { width, height, red, blue };
  });

  // an_n_up_sheet_shows_only_the_crop_box
  results["4-up sheet shows only the CropBox"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const sheet = await r.nup_pdf(await r.fixture("crop_red_blue.pdf"), { layout: 4 });
    const png = await h.page1(sheet);
    const red = await r.count(png, h.pureRed);
    const blue = await r.count(png, h.pureBlue);
    return (red === 0 && blue > 0) || { red, blue };
  });

  // a_booklet_shows_only_the_crop_box
  results["booklet shows only the CropBox"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const sheets = await r.booklet_pdf(await r.fixture("crop_red_blue.pdf"), {});
    // Page 1 of a one-page booklet is on the first side of the first sheet.
    const png = await h.page1(sheets);
    const red = await r.count(png, h.pureRed);
    const blue = await r.count(png, h.pureBlue);
    return (red === 0 && blue > 0) || { red, blue };
  });

  // ===== image_edit.rs ======================================================

  // a_picture_of_other_proportions_is_fitted_with_transparent_margins
  results["replacing a 2:1 image with a square one: picture in the middle, page through the margins"] =
    await page.evaluate(async () => {
      const r = window.__render;
      const bytes = await r.fixture("photo_2_to_1.pdf"); // drawn in (100, 100, 200, 100)
      const key = (await r.list_images(bytes)).images[0].key;
      const replaced = await r.replace_image(bytes, key, await r.solidPng(50, 50, "#0000ff"));
      const png = await r.renderPng(replaced, 1, 1.0);
      // The box spans x 100..300 of 595 points, y 842-200..842-100 from the top.
      const middleY = (842 - 150) / 842;
      const centre = await r.pixelAt(png, 200 / 595, middleY);
      const left = await r.pixelAt(png, 110 / 595, middleY);
      const ok = centre[2] > 200 && centre[0] < 60 && left[0] > 240 && left[1] > 240 && left[2] > 240;
      return ok || { centre, left };
    });

  // a_large_photo_drawn_small_is_scaled_down_and_recompressed
  results["a large photo drawn small, recompressed, is still the same picture where it was"] = await page.evaluate(
    async () => {
      const r = window.__render, h = window.__h;
      const result = await r.compress_images(await r.fixture("large_photo_drawn_small.pdf"), { level: "balanced" });
      const p = await r.pixelAt(await h.page1(result.bytes), 180 / 595, (842 - 560) / 842);
      return (result.recompressed === 1 && p[0] > 180 && p[1] < 160 && p[2] < 120) || { recompressed: result.recompressed, pixel: p };
    },
  );

  // ===== crypto.rs ==========================================================

  // an_edited_file_gets_its_restrictions_back_with_the_same_owner_password
  // (the render: a file with owner restrictions and an empty user password
  // opens and draws without a password, also once edited and re-encrypted).
  results["restricted file with an empty user password renders without a password"] = await page.evaluate(async () => {
    const r = window.__render, h = window.__h;
    const original = await r.encrypt_pdf(await r.fixture("two_pages.pdf"), "owner", "", {
      permissions: { print: false, copy: false },
    });
    const edited = await r.rotate_pages(original, [{ page: 1, degrees: 90 }]);
    const restored = await r.restore_encryption(original, edited);
    const ink = (png) => r.count(png, (red, g, b) => red < 100 && g < 100 && b < 100);
    const originalPng = await h.page1(original);
    const restoredPng = await h.page1(restored);
    const [width, height] = await r.size(restoredPng);
    const encrypted = /\/Encrypt\b/.test(new TextDecoder("latin1").decode(restored));
    // "Test page" drawn on both; the edit (a quarter turn) in the restored one.
    const checks = { encrypted, originalInk: await ink(originalPng), restoredInk: await ink(restoredPng), width, height };
    return (encrypted && checks.originalInk > 0 && checks.restoredInk > 0 && width > height) || checks;
  });

  results["no console/page errors"] = consoleErrors.length === 0;

  await browser.close();

  let ok = true;
  for (const [label, result] of Object.entries(results)) {
    // Only `true` passes: the checks return what they measured instead of
    // `false` when they fail, and that is printed.
    const passed = result === true;
    console.log(`${passed ? "PASS" : "FAIL"} - ${label}`);
    if (!passed && result !== false) console.log(`    ${typeof result === "string" ? result : JSON.stringify(result)}`);
    ok &&= passed;
  }
  if (consoleErrors.length > 0) {
    console.log("console errors:", consoleErrors);
  }

  return ok;
}

let ok = false;
try {
  ok = await main();
} finally {
  vite.kill();
}

console.log(ok ? "RENDER_CHECKS_OK" : "RENDER_CHECKS_FAILED");
process.exit(ok ? 0 : 1);
