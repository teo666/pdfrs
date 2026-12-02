// Every call below goes through a Web Worker (see pdfrs-worker-client.ts /
// pdfrs.worker.ts in packages/pdfrs-editor), not the wasm package directly - the actual CPU
// work happens off this thread, so the UI never freezes while it runs. The
// heartbeat counter further down is the visible proof of that.
import {
  annotate_pdf,
  booklet_pdf,
  compose_pdf,
  decrypt_pdf,
  encrypt_pdf,
  fill_form,
  flatten_form,
  merge_pdfs,
  nup_pdf,
  page_count,
  read_form,
  render_page_preview,
  rotate_pages,
  split_pdf,
  type Annotation,
  type BookletOptions,
  type NUpOptions,
  type PageSize,
  type Orientation,
  type FlowDirection,
  type BindingEdge,
  type DuplexMode,
} from "pdfrs-editor/operations";
import type { FieldValue, FormField } from "pdfrs-editor";
import { bytesToObjectUrl, downloadBytes, fileToUint8Array, setupFileInput } from "./pdf-io";
import { parseLayout, parseRanges, parseRotations } from "./parsers";
import { renderPagesInParallel } from "pdfrs-editor";
import { hasTransparency, imageToRgba, type DecodedImage } from "./image-io";
// Side-effect import: registers <pdf-editor-app> (and the components it uses
// internally) for the "Editor" tab. See src/webcomponents/index.ts.
import "./webcomponents";

// Above this many pages, Preview spreads rendering across a pool of workers
// (see preview-worker-pool.ts in packages/pdfrs-editor) instead of one page at a time on the single
// shared worker - each pool worker carries its own copy of the wasm module,
// so it's only worth it once there's enough pages to amortize that cost.
const PARALLEL_PREVIEW_THRESHOLD = 6;

function byId<T extends HTMLElement>(id: string): T {
  const el = document.getElementById(id);
  if (!el) throw new Error(`Elemento #${id} non trovato`);
  return el as T;
}

// Tab navigation: only one panel visible at a time, switched entirely via
// JS (no URL/route change) - all panels stay on the same page, just
// hidden/shown, so nothing here needs its own route.
{
  const tabs = Array.from(document.querySelectorAll<HTMLButtonElement>("#tabs .tab"));
  const panels = tabs.map((tab) => byId<HTMLElement>(tab.dataset.target ?? ""));

  function activate(index: number) {
    tabs.forEach((tab, i) => tab.classList.toggle("tab--active", i === index));
    panels.forEach((panel, i) => {
      panel.hidden = i !== index;
    });
  }

  tabs.forEach((tab, index) => tab.addEventListener("click", () => activate(index)));
  activate(0);
}

// Ticks every animation frame purely to prove the main thread stays
// responsive while a wasm call is in flight on the worker: if this counter
// froze during an operation, the UI would be blocked.
{
  const counter = byId<HTMLElement>("heartbeat-count");
  let ticks = 0;
  const tick = () => {
    ticks += 1;
    counter.textContent = String(ticks);
    requestAnimationFrame(tick);
  };
  requestAnimationFrame(tick);
}

function setStatus(el: HTMLElement, message: string, kind: "ok" | "error" | "" = "") {
  el.textContent = message;
  el.className = `status ${kind ? `status--${kind}` : ""}`.trim();
}

async function runWithStatus(statusEl: HTMLElement, action: () => Promise<void>) {
  setStatus(statusEl, "In corso…");
  try {
    await action();
  } catch (err) {
    setStatus(statusEl, `Errore: ${err instanceof Error ? err.message : String(err)}`, "error");
  }
}

/** Wires a multi-file panel (merge/compose): dropzone + input accumulate files, shown as an indexed list. */
function setupMultiFilePanel(prefix: string): { getFiles: () => File[] } {
  const drop = byId<HTMLElement>(`${prefix}-drop`);
  const input = byId<HTMLInputElement>(`${prefix}-input`);
  const list = byId<HTMLUListElement>(`${prefix}-filelist`);
  const clearBtn = byId<HTMLButtonElement>(`${prefix}-clear`);

  let files: File[] = [];

  function render() {
    list.innerHTML = "";
    files.forEach((file, index) => {
      const li = document.createElement("li");
      li.textContent = `[${index}] ${file.name}`;
      list.appendChild(li);
    });
  }

  setupFileInput(drop, input, (dropped) => {
    files = [...files, ...dropped];
    render();
  });

  clearBtn.addEventListener("click", () => {
    files = [];
    render();
  });

  return { getFiles: () => files };
}

/** Wires a single-file panel: dropzone + input keep only the latest file. */
function setupSingleFilePanel(prefix: string): { getFile: () => File | null } {
  const drop = byId<HTMLElement>(`${prefix}-drop`);
  const input = byId<HTMLInputElement>(`${prefix}-input`);
  const filenameEl = byId<HTMLElement>(`${prefix}-filename`);

  let file: File | null = null;

  setupFileInput(drop, input, (dropped) => {
    file = dropped[0] ?? null;
    filenameEl.textContent = file ? file.name : "Nessun file selezionato";
  });

  return { getFile: () => file };
}

// --- Preview: drop a PDF, render one thumbnail card per page ---
{
  const status = byId<HTMLElement>("preview-status");
  const progress = byId<HTMLProgressElement>("preview-progress");
  const grid = byId<HTMLElement>("preview-grid");
  const drop = byId<HTMLElement>("preview-drop");
  const input = byId<HTMLInputElement>("preview-input");

  setupFileInput(drop, input, (files) => {
    const file = files[0];
    if (!file) return;

    void runWithStatus(status, async () => {
      grid.innerHTML = "";

      const bytes = await fileToUint8Array(file);
      const count = await page_count(bytes);

      // One placeholder card per page, created up front: when rendering runs
      // on a worker pool, pages complete out of order, so each card needs a
      // fixed slot to be filled into rather than being appended as it arrives.
      const cardImages = new Map<number, HTMLImageElement>();
      for (let page = 1; page <= count; page++) {
        const card = document.createElement("div");
        card.className = "preview-card";

        const img = document.createElement("img");
        img.alt = `Pagina ${page}`;

        const label = document.createElement("span");
        label.textContent = `Pagina ${page}`;

        card.append(img, label);
        grid.appendChild(card);
        cardImages.set(page, img);
      }

      let done = 0;
      progress.value = 0;
      progress.max = count;
      progress.hidden = false;

      const fillCard = (page: number, png: Uint8Array) => {
        const img = cardImages.get(page);
        if (img) img.src = bytesToObjectUrl(png, "image/png");
        done += 1;
        progress.value = done;
        setStatus(status, `Rendering anteprime… (${done}/${count})`);
      };

      try {
        if (count > PARALLEL_PREVIEW_THRESHOLD) {
          const allPages = Array.from({ length: count }, (_, index) => index + 1);
          await renderPagesInParallel(bytes, allPages, 0.4, fillCard);
        } else {
          for (let page = 1; page <= count; page++) {
            fillCard(page, await render_page_preview(bytes, page, 0.4));
          }
        }
      } finally {
        progress.hidden = true;
      }

      setStatus(status, `Fatto: ${count} pagine renderizzate`, "ok");
    });
  });
}

// --- Merge ---
{
  const status = byId<HTMLElement>("merge-status");
  const { getFiles } = setupMultiFilePanel("merge");

  byId<HTMLButtonElement>("merge-run").addEventListener("click", () =>
    runWithStatus(status, async () => {
      const files = getFiles();
      if (files.length === 0) throw new Error("aggiungi almeno un PDF");

      const buffers = await Promise.all(files.map(fileToUint8Array));
      const merged = await merge_pdfs(buffers);
      downloadBytes(merged, "merged.pdf");
      setStatus(status, `Fatto: ${files.length} file uniti in merged.pdf`, "ok");
    }),
  );
}

// --- Split ---
{
  const status = byId<HTMLElement>("split-status");
  const { getFile } = setupSingleFilePanel("split");
  const rangesInput = byId<HTMLInputElement>("split-ranges");

  byId<HTMLButtonElement>("split-run").addEventListener("click", () =>
    runWithStatus(status, async () => {
      const file = getFile();
      if (!file) throw new Error("seleziona un PDF");

      const ranges = parseRanges(rangesInput.value);
      if (ranges.length === 0) throw new Error("inserisci almeno un range, es. 1-2");

      const bytes = await fileToUint8Array(file);
      const parts = (await split_pdf(bytes, ranges)) as Uint8Array[];
      parts.forEach((part, index) => downloadBytes(part, `split-${index + 1}.pdf`));
      setStatus(status, `Fatto: ${parts.length} file generati`, "ok");
    }),
  );
}

// --- Rotate ---
{
  const status = byId<HTMLElement>("rotate-status");
  const { getFile } = setupSingleFilePanel("rotate");
  const rotationsInput = byId<HTMLInputElement>("rotate-rotations");

  byId<HTMLButtonElement>("rotate-run").addEventListener("click", () =>
    runWithStatus(status, async () => {
      const file = getFile();
      if (!file) throw new Error("seleziona un PDF");

      const rotations = parseRotations(rotationsInput.value);
      if (rotations.length === 0) throw new Error("inserisci almeno una rotazione, es. 1:90");

      const bytes = await fileToUint8Array(file);
      const rotated = await rotate_pages(bytes, rotations);
      downloadBytes(rotated, "rotated.pdf");
      setStatus(status, "Fatto: rotated.pdf", "ok");
    }),
  );
}

// --- Compose ---
{
  const status = byId<HTMLElement>("compose-status");
  const { getFiles } = setupMultiFilePanel("compose");
  const layoutInput = byId<HTMLInputElement>("compose-layout");

  byId<HTMLButtonElement>("compose-run").addEventListener("click", () =>
    runWithStatus(status, async () => {
      const files = getFiles();
      if (files.length === 0) throw new Error("aggiungi almeno un PDF sorgente");

      const layout = parseLayout(layoutInput.value);
      if (layout.length === 0) throw new Error("inserisci almeno una voce di layout, es. 0:1");

      const buffers = await Promise.all(files.map(fileToUint8Array));
      const composed = await compose_pdf(buffers, layout);
      downloadBytes(composed, "composed.pdf");
      setStatus(status, "Fatto: composed.pdf", "ok");
    }),
  );
}

// --- Encrypt ---
{
  const status = byId<HTMLElement>("encrypt-status");
  const { getFile } = setupSingleFilePanel("encrypt");
  const ownerInput = byId<HTMLInputElement>("encrypt-owner");
  const userInput = byId<HTMLInputElement>("encrypt-user");

  byId<HTMLButtonElement>("encrypt-run").addEventListener("click", () =>
    runWithStatus(status, async () => {
      const file = getFile();
      if (!file) throw new Error("seleziona un PDF");

      const bytes = await fileToUint8Array(file);
      const encrypted = await encrypt_pdf(bytes, ownerInput.value, userInput.value);
      downloadBytes(encrypted, "encrypted.pdf");
      setStatus(status, "Fatto: encrypted.pdf", "ok");
    }),
  );
}

// --- Decrypt ---
{
  const status = byId<HTMLElement>("decrypt-status");
  const { getFile } = setupSingleFilePanel("decrypt");
  const passwordInput = byId<HTMLInputElement>("decrypt-password");

  byId<HTMLButtonElement>("decrypt-run").addEventListener("click", () =>
    runWithStatus(status, async () => {
      const file = getFile();
      if (!file) throw new Error("seleziona un PDF");

      const bytes = await fileToUint8Array(file);
      const decrypted = await decrypt_pdf(bytes, passwordInput.value);
      downloadBytes(decrypted, "decrypted.pdf");
      setStatus(status, "Fatto: decrypted.pdf", "ok");
    }),
  );
}

// --- Moduli: the fields of a form as plain inputs; fill, or fill and flatten ---
{
  const status = byId<HTMLElement>("forms-status");
  const list = byId<HTMLElement>("forms-fields");
  const filenameEl = byId<HTMLElement>("forms-filename");
  let file: File | null = null;
  let bytes: Uint8Array | null = null;
  // Each fillable field and how to read its input back.
  let inputs: { field: FormField; read: () => FieldValue }[] = [];

  function control(field: FormField): { element: HTMLElement; read: () => FieldValue } | null {
    const value = field.value;
    if (field.kind === "text") {
      const input = document.createElement(field.multiline ? "textarea" : "input");
      if (input instanceof HTMLInputElement) input.type = field.password ? "password" : "text";
      input.value = typeof value === "string" ? value : "";
      if (field.maxLen !== null) input.maxLength = field.maxLen;
      return { element: input, read: () => input.value || null };
    }
    if (field.kind === "checkbox") {
      const input = document.createElement("input");
      input.type = "checkbox";
      input.checked = value !== null;
      return { element: input, read: () => input.checked };
    }
    if (field.kind === "radio" || field.kind === "combo" || field.kind === "list") {
      const select = document.createElement("select");
      select.multiple = field.multiSelect;
      const choices =
        field.kind === "radio"
          ? [...new Set(field.widgets.map((w) => w.onState ?? ""))].map((state) => ({ export: state, label: state }))
          : field.options;
      if (!field.multiSelect) select.add(new Option("(nessuno)", ""));
      const chosen = Array.isArray(value) ? value : value === null ? [] : [String(value)];
      for (const choice of choices) select.add(new Option(choice.label, choice.export, false, chosen.includes(choice.export)));
      return {
        element: select,
        read: () => {
          const picked = Array.from(select.selectedOptions).map((option) => option.value).filter(Boolean);
          return field.multiSelect ? picked : (picked[0] ?? null);
        },
      };
    }
    return null;
  }

  setupFileInput(byId<HTMLElement>("forms-drop"), byId<HTMLInputElement>("forms-input"), (dropped) =>
    runWithStatus(status, async () => {
      file = dropped[0] ?? null;
      filenameEl.textContent = file ? file.name : "Nessun file selezionato";
      list.innerHTML = "";
      inputs = [];
      if (!file) return;
      bytes = await fileToUint8Array(file);
      const form = await read_form(bytes);
      for (const field of form.fields) {
        const row = document.createElement("div");
        row.className = "row";
        const label = document.createElement("label");
        label.textContent = `${field.name} (${field.kind}${field.required ? ", obbligatorio" : ""})`;
        row.appendChild(label);
        const made = control(field);
        if (made) {
          made.element.dataset.field = field.name;
          if (field.readOnly) made.element.setAttribute("disabled", "");
          else inputs.push({ field, read: made.read });
          row.appendChild(made.element);
        } else {
          row.appendChild(document.createTextNode("non compilabile"));
        }
        list.appendChild(row);
      }
      const notes = [form.xfa !== "none" ? `XFA ${form.xfa}` : "", form.signed ? "firmato" : "", form.scripts ? "con script" : ""];
      const extra = notes.filter(Boolean).join(", ");
      setStatus(status, `Fatto: ${form.fields.length} campi${extra ? ` (${extra})` : ""}`, "ok");
    }),
  );

  async function filled(): Promise<Uint8Array> {
    if (!bytes || !file) throw new Error("seleziona un PDF con un modulo");
    const values: Record<string, FieldValue> = {};
    for (const { field, read } of inputs) {
      const value = read();
      if (JSON.stringify(value) !== JSON.stringify(field.value)) values[field.name] = value;
    }
    return fill_form(bytes, values);
  }

  const baseName = () => (file?.name ?? "modulo.pdf").replace(/\.pdf$/i, "");
  byId<HTMLButtonElement>("forms-fill").addEventListener("click", () =>
    runWithStatus(status, async () => {
      downloadBytes(await filled(), `${baseName()}-compilato.pdf`);
      setStatus(status, `Fatto: ${baseName()}-compilato.pdf`, "ok");
    }),
  );
  byId<HTMLButtonElement>("forms-flatten").addEventListener("click", () =>
    runWithStatus(status, async () => {
      downloadBytes(await flatten_form(await filled()), `${baseName()}-appiattito.pdf`);
      setStatus(status, `Fatto: ${baseName()}-appiattito.pdf`, "ok");
    }),
  );
}

async function renderResultPreviews(
  pdfBytes: Uint8Array,
  gridEl: HTMLElement,
  progressEl: HTMLProgressElement,
  _statusEl: HTMLElement,
  labelPrefix: string,
) {
  gridEl.innerHTML = "";
  const count = await page_count(pdfBytes);
  const cardImages = new Map<number, HTMLImageElement>();
  for (let page = 1; page <= count; page++) {
    const card = document.createElement("div");
    card.className = "preview-card";

    const img = document.createElement("img");
    img.alt = `${labelPrefix} ${page}`;

    const label = document.createElement("span");
    label.textContent = `${labelPrefix} ${page}`;

    card.append(img, label);
    gridEl.appendChild(card);
    cardImages.set(page, img);
  }

  let done = 0;
  progressEl.value = 0;
  progressEl.max = count;
  progressEl.hidden = false;

  const fillCard = (page: number, png: Uint8Array) => {
    const img = cardImages.get(page);
    if (img) img.src = bytesToObjectUrl(png, "image/png");
    done += 1;
    progressEl.value = done;
  };

  try {
    if (count > PARALLEL_PREVIEW_THRESHOLD) {
      const allPages = Array.from({ length: count }, (_, index) => index + 1);
      await renderPagesInParallel(pdfBytes, allPages, 0.4, fillCard);
    } else {
      for (let page = 1; page <= count; page++) {
        fillCard(page, await render_page_preview(pdfBytes, page, 0.4));
      }
    }
  } finally {
    progressEl.hidden = true;
  }
}

// --- Multipagina (N-up) ---
{
  const status = byId<HTMLElement>("nup-status");
  const progress = byId<HTMLProgressElement>("nup-progress");
  const grid = byId<HTMLElement>("nup-preview-grid");
  const { getFile } = setupSingleFilePanel("nup");

  const layoutSelect = byId<HTMLSelectElement>("nup-layout");
  const customGrid = byId<HTMLElement>("nup-custom-grid");
  const colsInput = byId<HTMLInputElement>("nup-cols");
  const rowsInput = byId<HTMLInputElement>("nup-rows");
  const pageSizeSelect = byId<HTMLSelectElement>("nup-pagesize");
  const orientationSelect = byId<HTMLSelectElement>("nup-orientation");
  const directionSelect = byId<HTMLSelectElement>("nup-direction");
  const marginInput = byId<HTMLInputElement>("nup-margin");
  const spacingInput = byId<HTMLInputElement>("nup-spacing");
  const bordersCheckbox = byId<HTMLInputElement>("nup-borders");
  const autorotateCheckbox = byId<HTMLInputElement>("nup-autorotate");

  layoutSelect.addEventListener("change", () => {
    customGrid.hidden = layoutSelect.value !== "custom";
  });

  byId<HTMLButtonElement>("nup-run").addEventListener("click", () =>
    runWithStatus(status, async () => {
      const file = getFile();
      if (!file) throw new Error("seleziona un PDF");

      const layoutVal = layoutSelect.value;
      const layout =
        layoutVal === "custom"
          ? { rows: Number(rowsInput.value) || 2, cols: Number(colsInput.value) || 2 }
          : (Number(layoutVal) as 1 | 2 | 4 | 6 | 8 | 9 | 16);

      const options: NUpOptions = {
        pageSize: pageSizeSelect.value as PageSize,
        orientation: orientationSelect.value as Orientation,
        layout,
        direction: directionSelect.value as FlowDirection,
        margin: Number(marginInput.value) || 0,
        spacing: Number(spacingInput.value) || 0,
        drawBorders: bordersCheckbox.checked,
        autoRotate: autorotateCheckbox.checked,
      };

      const bytes = await fileToUint8Array(file);
      const transformed = await nup_pdf(bytes, options);
      downloadBytes(transformed, "multipagina.pdf");

      setStatus(status, "Fatto: multipagina.pdf scaricato. Rendering anteprime…", "ok");
      await renderResultPreviews(transformed, grid, progress, status, "Foglio");
      setStatus(status, "Fatto: multipagina.pdf generato con successo!", "ok");
    }),
  );
}

// --- Fascicolazione Libretto (Booklet) ---
{
  const status = byId<HTMLElement>("booklet-status");
  const progress = byId<HTMLProgressElement>("booklet-progress");
  const grid = byId<HTMLElement>("booklet-preview-grid");
  const { getFile } = setupSingleFilePanel("booklet");

  const pageSizeSelect = byId<HTMLSelectElement>("booklet-pagesize");
  const orientationSelect = byId<HTMLSelectElement>("booklet-orientation");
  const bindingSelect = byId<HTMLSelectElement>("booklet-binding");
  const duplexSelect = byId<HTMLSelectElement>("booklet-duplex");
  const marginInput = byId<HTMLInputElement>("booklet-margin");
  const gutterInput = byId<HTMLInputElement>("booklet-gutter");
  const foldlineCheckbox = byId<HTMLInputElement>("booklet-foldline");
  const bordersCheckbox = byId<HTMLInputElement>("booklet-borders");
  const autorotateCheckbox = byId<HTMLInputElement>("booklet-autorotate");

  byId<HTMLButtonElement>("booklet-run").addEventListener("click", () =>
    runWithStatus(status, async () => {
      const file = getFile();
      if (!file) throw new Error("seleziona un PDF");

      const options: BookletOptions = {
        pageSize: pageSizeSelect.value as PageSize,
        orientation: orientationSelect.value as Orientation,
        binding: bindingSelect.value as BindingEdge,
        duplex: duplexSelect.value as DuplexMode,
        margin: Number(marginInput.value) || 0,
        gutter: Number(gutterInput.value) || 0,
        drawFoldLine: foldlineCheckbox.checked,
        drawBorders: bordersCheckbox.checked,
        autoRotate: autorotateCheckbox.checked,
      };

      const bytes = await fileToUint8Array(file);
      const transformed = await booklet_pdf(bytes, options);
      downloadBytes(transformed, "libretto.pdf");

      setStatus(status, "Fatto: libretto.pdf scaricato. Rendering anteprime facciate…", "ok");
      await renderResultPreviews(transformed, grid, progress, status, "Facciata");
      setStatus(status, "Fatto: libretto.pdf generato con successo!", "ok");
    }),
  );
}

// --- Annota: place one or more images onto the pages of a PDF ---
//
// Two levels, and the split is what makes "the same signature on every page"
// cheap: an *asset* is an image loaded once, a *placement* is one appearance
// of it on one page. Ten placements of one asset become a single XObject in
// the output PDF, not ten copies.
//
// Images are decoded here in the browser (canvas) and only raw RGBA reaches
// wasm, which is what keeps `annotate_pdf` in the "core" build.
{
  const status = byId<HTMLElement>("annota-status");
  const pagesEl = byId<HTMLElement>("annota-pages");
  const paletteEl = byId<HTMLElement>("annota-palette");
  const stage = byId<HTMLElement>("annota-stage");
  const pageImg = byId<HTMLImageElement>("annota-page-img");
  const hint = byId<HTMLElement>("annota-hint");
  const allPagesButton = byId<HTMLButtonElement>("annota-all-pages");
  const deleteButton = byId<HTMLButtonElement>("annota-delete");

  interface Asset {
    id: number;
    name: string;
    objectUrl: string;
    image: DecodedImage;
  }

  /** One appearance of an asset on one page. Coordinates are fractions of the page as displayed. */
  interface Placement {
    id: number;
    assetId: number;
    page: number;
    x: number;
    y: number;
    width: number;
    /** Degrees, clockwise as seen on screen. x/y/width describe the *unrotated* rectangle, exactly as the wasm side expects. */
    rotation: number;
  }

  let pdfBytes: Uint8Array | null = null;
  let pdfName = "documento.pdf";
  let pageCount = 0;
  let currentPage: number | null = null;
  const assets: Asset[] = [];
  let placements: Placement[] = [];
  let selectedId: number | null = null;
  let nextId = 1;
  // Which palette image is being dragged. Kept here rather than read back out
  // of `dataTransfer` for the same reason the editor keeps `activeDragId` in a
  // module variable: the browser fills the drag payload with its own
  // representation of the dragged image, and custom data doesn't survive it.
  // Only one drag can be in flight at a time, so one variable is enough.
  let draggingAssetId: number | null = null;

  const assetById = (id: number) => assets.find((asset) => asset.id === id);
  const aspectRatio = (assetId: number) => {
    const asset = assetById(assetId);
    return asset ? asset.image.height / asset.image.width : 1;
  };

  function clamp(value: number, min: number, max: number): number {
    return Math.max(min, Math.min(max, value));
  }

  function syncToolbar(): void {
    const selected = placements.find((placement) => placement.id === selectedId);
    allPagesButton.disabled = !selected || pageCount < 2;
    deleteButton.disabled = !selected;
    hint.textContent = selected
      ? "Trascina per spostare, usa l'angolo per ridimensionare. Canc per eliminare."
      : assets.length === 0
        ? "Carica una o più immagini, poi trascinale sulla pagina."
        : "Trascina un'immagine dalla palette sulla pagina, o cliccala per metterla al centro.";
  }

  /** Page thumbnails carry a badge with how many annotations they hold. */
  function syncPageBadges(): void {
    for (const thumb of Array.from(pagesEl.querySelectorAll<HTMLElement>(".annota-thumb"))) {
      const page = Number(thumb.dataset.page);
      const count = placements.filter((placement) => placement.page === page).length;
      const badge = thumb.querySelector(".count") as HTMLElement;
      badge.textContent = count > 0 ? String(count) : "";
      badge.hidden = count === 0;
    }
  }

  /** Positions one existing box from its placement, without rebuilding it. */
  function styleBox(box: HTMLElement, placement: Placement): void {
    const stageWidth = pageImg.clientWidth;
    const stageHeight = pageImg.clientHeight;
    if (stageWidth === 0 || stageHeight === 0) return;
    const widthPx = placement.width * stageWidth;
    box.style.left = `${placement.x * 100}%`;
    box.style.top = `${placement.y * 100}%`;
    box.style.width = `${placement.width * 100}%`;
    box.style.height = `${((widthPx * aspectRatio(placement.assetId)) / stageHeight) * 100}%`;
    // Turned about its own centre, so left/top/width stay those of the
    // unrotated rectangle - which is what gets sent to wasm.
    box.style.transform = placement.rotation ? `rotate(${placement.rotation}deg)` : "";
    box.style.transformOrigin = "center";
  }

  /** Rebuilds the boxes for the current page. Cheap enough to redo wholesale on every change. */
  function renderPlacements(): void {
    for (const box of Array.from(stage.querySelectorAll(".annota-box"))) box.remove();
    if (currentPage === null) return;

    const stageWidth = pageImg.clientWidth;
    const stageHeight = pageImg.clientHeight;
    if (stageWidth === 0 || stageHeight === 0) return;

    for (const placement of placements.filter((item) => item.page === currentPage)) {
      const asset = assetById(placement.assetId);
      if (!asset) continue;

      const box = document.createElement("div");
      box.className = "annota-box";
      box.dataset.id = String(placement.id);
      if (placement.id === selectedId) box.classList.add("selected");
      // Keeps the browser's native drag (used by the palette) from starting here.
      box.draggable = false;

      styleBox(box, placement);

      const img = document.createElement("img");
      img.src = asset.objectUrl;
      img.draggable = false;
      const handle = document.createElement("div");
      handle.className = "annota-handle";
      const rotateGrip = document.createElement("div");
      rotateGrip.className = "annota-rotate";
      rotateGrip.title = "Trascina per ruotare (Shift: scatti di 15°, doppio click: azzera)";
      box.append(img, handle, rotateGrip);

      box.addEventListener("pointerdown", (event) => startGesture(event, placement.id, "move"));
      handle.addEventListener("pointerdown", (event) => startGesture(event, placement.id, "resize"));
      rotateGrip.addEventListener("pointerdown", (event) => startGesture(event, placement.id, "rotate"));
      rotateGrip.addEventListener("dblclick", (event) => {
        event.stopPropagation();
        placement.rotation = 0;
        renderPlacements();
      });

      stage.appendChild(box);
    }
  }

  function select(id: number | null): void {
    selectedId = id;
    renderPlacements();
    syncToolbar();
  }

  /**
   * Same as `select`, but only flips the CSS classes instead of rebuilding
   * the boxes. Used when a gesture is starting: rebuilding would detach the
   * very element the pointer was captured on, and the drag would never get
   * going.
   */
  function selectInPlace(id: number | null): void {
    selectedId = id;
    for (const box of Array.from(stage.querySelectorAll<HTMLElement>(".annota-box"))) {
      box.classList.toggle("selected", Number(box.dataset.id) === id);
    }
    syncToolbar();
  }

  /** One pointer gesture at a time: moving a box, or resizing it from its corner. */
  function startGesture(event: PointerEvent, placementId: number, mode: "move" | "resize" | "rotate"): void {
    event.preventDefault();
    event.stopPropagation();
    selectInPlace(placementId);

    const placement = placements.find((item) => item.id === placementId);
    if (!placement) return;

    const target = event.currentTarget as HTMLElement;
    // The box being dragged, which must stay in the DOM for the whole
    // gesture: re-rendering the boxes mid-drag would detach the very element
    // holding the pointer capture, so the drag would die after a few pixels
    // (and the next setPointerCapture would throw InvalidStateError).
    const box = target.closest(".annota-box") as HTMLElement | null;

    const stageWidth = pageImg.clientWidth;
    const stageHeight = pageImg.clientHeight;
    const startX = event.clientX;
    const startY = event.clientY;
    const start = { ...placement };
    const ratio = aspectRatio(placement.assetId);
    target.setPointerCapture(event.pointerId);

    // Centre of the box on screen, needed to measure a rotation.
    const rect = pageImg.getBoundingClientRect();
    const centre = {
      x: rect.left + (start.x + start.width / 2) * rect.width,
      y: rect.top + (start.y + (start.width * stageWidth * ratio) / stageHeight / 2) * rect.height,
    };
    const startAngle = Math.atan2(startY - centre.y, startX - centre.x);

    const onMove = (move: PointerEvent) => {
      const deltaX = (move.clientX - startX) / stageWidth;
      const deltaY = (move.clientY - startY) / stageHeight;

      if (mode === "move") {
        const heightFraction = (start.width * stageWidth * ratio) / stageHeight;
        // Only the centre is kept on the page: a turned image is allowed to
        // hang over an edge, rather than being shoved back in as it turns.
        placement.x = clamp(start.x + deltaX + start.width / 2, 0, 1) - start.width / 2;
        placement.y = clamp(start.y + deltaY + heightFraction / 2, 0, 1) - heightFraction / 2;
      } else if (mode === "resize") {
        // On a turned box the pointer's travel isn't a change of width any
        // more: only its component along the box's own x axis is. Without
        // this, dragging the corner of an image turned 45 degrees grows it
        // sideways relative to the mouse.
        const theta = (placement.rotation * Math.PI) / 180;
        const along = deltaX * Math.cos(theta) + (deltaY * stageHeight * Math.sin(theta)) / stageWidth;
        placement.width = Math.max(0.02, start.width + along);
      } else {
        const angle = Math.atan2(move.clientY - centre.y, move.clientX - centre.x);
        let degrees = start.rotation + ((angle - startAngle) * 180) / Math.PI;
        // Shift snaps to 15 degrees, which is how you get back to an exact
        // 0/45/90 by hand.
        if (move.shiftKey) degrees = Math.round(degrees / 15) * 15;
        placement.rotation = degrees;
      }
      // Restyle in place - see the comment on `box` above.
      if (box) styleBox(box, placement);
    };

    const onUp = () => {
      // The capture may already be gone if the element was replaced anyway.
      try {
        target.releasePointerCapture(event.pointerId);
      } catch {
        // nothing to release
      }
      target.removeEventListener("pointermove", onMove);
      target.removeEventListener("pointerup", onUp);
      target.removeEventListener("pointercancel", onUp);
    };

    target.addEventListener("pointermove", onMove);
    target.addEventListener("pointerup", onUp);
    target.addEventListener("pointercancel", onUp);
  }

  /**
   * Adds a placement of `assetId` on the current page, centred on
   * (`centreX`, `centreY`) in fractions of the page - or in the middle of it
   * when no point is given.
   */
  function place(assetId: number, centreX = 0.5, centreY = 0.5): void {
    if (currentPage === null) return;
    const rect = pageImg.getBoundingClientRect();
    const width = 0.25;
    const heightFraction = (width * rect.width * aspectRatio(assetId)) / rect.height;

    const placement: Placement = {
      id: nextId++,
      assetId,
      page: currentPage,
      // The centre is what's kept on the page (see the gesture handler), so a
      // rotated image can hang over an edge without being shoved back in.
      x: clamp(centreX, 0, 1) - width / 2,
      y: clamp(centreY, 0, 1) - heightFraction / 2,
      width,
      rotation: 0,
    };
    placements.push(placement);
    select(placement.id);
    syncPageBadges();
  }

  // Clicking the bare page clears the selection.
  stage.addEventListener("pointerdown", () => select(null));

  // --- Dropping an asset from the palette onto the page ---
  // Native HTML5 drag & drop is safe here: unlike the editor, this panel has
  // no page reordering to collide with.
  stage.addEventListener("dragover", (event) => {
    if (currentPage === null) return;
    event.preventDefault();
    (event as DragEvent).dataTransfer!.dropEffect = "copy";
  });

  stage.addEventListener("drop", (event) => {
    const dragEvent = event as DragEvent;
    dragEvent.preventDefault();
    if (currentPage === null) return;

    if (draggingAssetId === null) return;
    if (!assetById(draggingAssetId)) return;

    // The drop point becomes the centre of the box - that's where the cursor is.
    const rect = pageImg.getBoundingClientRect();
    place(draggingAssetId, (dragEvent.clientX - rect.left) / rect.width, (dragEvent.clientY - rect.top) / rect.height);
  });

  window.addEventListener("keydown", (event) => {
    if (event.key !== "Delete" && event.key !== "Backspace") return;
    if (selectedId === null) return;
    // Only when this panel is the visible one, and not while typing.
    if (byId<HTMLElement>("panel-annota").hidden) return;
    const target = event.target as HTMLElement | null;
    if (target && ["INPUT", "TEXTAREA", "SELECT"].includes(target.tagName)) return;
    event.preventDefault();
    removeSelected();
  });

  function removeSelected(): void {
    placements = placements.filter((placement) => placement.id !== selectedId);
    select(null);
    syncPageBadges();
  }

  deleteButton.addEventListener("click", () => removeSelected());

  allPagesButton.addEventListener("click", () => {
    const selected = placements.find((placement) => placement.id === selectedId);
    if (!selected) return;
    for (let page = 1; page <= pageCount; page++) {
      if (page === selected.page) continue;
      placements.push({ ...selected, id: nextId++, page });
    }
    syncPageBadges();
    setStatus(status, `Fatto: annotazione replicata su ${pageCount} pagine`, "ok");
  });

  async function selectPage(page: number): Promise<void> {
    if (!pdfBytes) return;
    currentPage = page;
    for (const thumb of Array.from(pagesEl.querySelectorAll(".annota-thumb"))) {
      thumb.classList.toggle("selected", Number((thumb as HTMLElement).dataset.page) === page);
    }
    // Rendered bigger than the thumbnails: this is the one you aim with. CSS
    // caps how tall it displays; the placements' percentages are read off the
    // displayed size, so the two stay consistent.
    const png = await render_page_preview(pdfBytes, page, 0.7);
    pageImg.src = bytesToObjectUrl(png, "image/png");
    stage.hidden = false;
    await pageImg.decode().catch(() => undefined);
    select(null);
  }

  setupFileInput(byId<HTMLElement>("annota-drop"), byId<HTMLInputElement>("annota-input"), (files) => {
    const file = files[0];
    if (!file) return;
    pdfName = file.name;
    byId<HTMLElement>("annota-filename").textContent = file.name;

    void runWithStatus(status, async () => {
      pagesEl.innerHTML = "";
      stage.hidden = true;
      currentPage = null;
      // A new document invalidates every placement: they point at page numbers.
      placements = [];
      selectedId = null;

      pdfBytes = await fileToUint8Array(file);
      pageCount = await page_count(pdfBytes);

      const thumbs = new Map<number, HTMLImageElement>();
      for (let page = 1; page <= pageCount; page++) {
        const button = document.createElement("button");
        button.type = "button";
        button.className = "annota-thumb";
        button.dataset.page = String(page);
        const img = document.createElement("img");
        const label = document.createElement("span");
        label.textContent = `Pagina ${page}`;
        const badge = document.createElement("span");
        badge.className = "count";
        badge.hidden = true;
        button.append(img, label, badge);
        button.addEventListener("click", () => void runWithStatus(status, () => selectPage(page)));
        pagesEl.appendChild(button);
        thumbs.set(page, img);
      }

      const fill = (page: number, png: Uint8Array) => {
        const img = thumbs.get(page);
        if (img) img.src = bytesToObjectUrl(png, "image/png");
      };

      const bytes = pdfBytes;
      if (pageCount > PARALLEL_PREVIEW_THRESHOLD) {
        await renderPagesInParallel(bytes, Array.from({ length: pageCount }, (_, index) => index + 1), 0.25, fill);
      } else {
        for (let page = 1; page <= pageCount; page++) fill(page, await render_page_preview(bytes, page, 0.25));
      }

      await selectPage(1);
      setStatus(status, `Fatto: ${pageCount} pagine, scegli quella da annotare`, "ok");
    });
  });

  setupFileInput(
    byId<HTMLElement>("annota-image-drop"),
    byId<HTMLInputElement>("annota-image-input"),
    (files) => {
      if (files.length === 0) return;
      void runWithStatus(status, async () => {
        let warned = false;
        for (const file of files) {
          const image = await imageToRgba(file);
          if (!hasTransparency(image)) warned = true;

          const asset: Asset = { id: nextId++, name: file.name, objectUrl: URL.createObjectURL(file), image };
          assets.push(asset);

          const card = document.createElement("div");
          card.className = "annota-asset";
          card.draggable = true;
          card.title = `${file.name} — trascinala sulla pagina`;
          const img = document.createElement("img");
          img.src = asset.objectUrl;
          img.draggable = false;
          const label = document.createElement("span");
          label.textContent = file.name;
          card.append(img, label);
          card.addEventListener("dragstart", (event) => {
            draggingAssetId = asset.id;
            // Some payload has to be set for a drag to start at all in some
            // browsers; what it holds doesn't matter, the id is read above.
            (event as DragEvent).dataTransfer?.setData("text/plain", asset.name);
          });
          card.addEventListener("dragend", () => {
            draggingAssetId = null;
          });
          // Clicking is the same thing without the drag: it drops the image in
          // the middle of the current page, from where it can be moved. Keeps
          // the panel usable without a pointer - and dragging is awkward to
          // drive from a test.
          card.addEventListener("click", () => {
            if (currentPage === null) {
              setStatus(status, "Scegli prima una pagina", "error");
              return;
            }
            place(asset.id);
          });
          paletteEl.appendChild(card);
        }

        syncToolbar();
        const warning = warned ? " (attenzione: un'immagine non ha trasparenza, coprirà il testo sotto)" : "";
        setStatus(status, `Fatto: ${files.length} immagini caricate, trascinale sulla pagina${warning}`, "ok");
      });
    },
    (file) => file.type === "image/png",
  );

  byId<HTMLButtonElement>("annota-run").addEventListener("click", () =>
    void runWithStatus(status, async () => {
      if (!pdfBytes) throw new Error("seleziona un PDF");
      if (placements.length === 0) throw new Error("trascina almeno un'immagine su una pagina");

      // Only the assets actually placed are sent, and each one once - the
      // wasm side turns each into a single shared XObject.
      const usedIds = Array.from(new Set(placements.map((placement) => placement.assetId)));
      const used = usedIds.map((id) => assetById(id)).filter((asset): asset is Asset => Boolean(asset));

      const annotations: Annotation[] = placements.map((placement) => ({
        page: placement.page,
        x: placement.x,
        y: placement.y,
        width: placement.width,
        rotation: placement.rotation,
        kind: "image",
        asset: usedIds.indexOf(placement.assetId),
      }));

      // Copies: the worker *transfers* these buffers and neuters ours, and
      // we want to stay able to apply again without reloading anything.
      const annotated = await annotate_pdf(
        new Uint8Array(pdfBytes),
        used.map((asset) => new Uint8Array(asset.image.pixels)),
        used.map((asset) => ({ width: asset.image.width, height: asset.image.height })),
        annotations,
      );

      downloadBytes(annotated, pdfName.replace(/\.pdf$/i, "") + "-annotato.pdf");
      setStatus(status, `Fatto: ${placements.length} annotazioni applicate`, "ok");
    }),
  );

  syncToolbar();
}
