import {
  annotate_pdf,
  blank_page_pdf,
  compose_pdf,
  decrypt_pdf,
  encrypt_pdf,
  extract_image,
  fill_form,
  flatten_form,
  image_to_pdf,
  is_password_protected,
  list_images,
  merge_pdfs,
  move_images,
  page_count,
  page_labels_pdf,
  page_sizes,
  crop_pages,
  redact_pdf,
  page_boxes,
  read_form,
  read_metadata,
  read_outline,
  read_permissions,
  remove_images,
  replace_image,
  restore_encryption,
  rotate_pages,
  watermark_image_pdf,
  watermark_pdf,
  write_metadata,
  write_outline,
} from "../worker/pdfrs-worker-client";
import {
  contentBoundsOnPool,
  pageTextOnPool,
  renderPageBitmapOnPool,
  renderPageOnPool,
  renderPagesInParallel,
} from "../worker/preview-worker-pool";
import {
  indentEntry,
  mergeIncoming,
  type Moved,
  moveEntry,
  outdentEntry,
  placeForPage,
  removeEntry,
  renameEntry,
} from "./outline-edit";
import type { TextContent } from "../text/layout";
import { findInPage, readPageText, type PageText, type SearchMatch, type SearchOptions } from "./text-search";
import type {
  CropRect,
  RedactionMark,
  RedactOptions,
  RedactReport,
  CropToContentOptions,
  PageBoxes,
  AnnotationId,
  AssetId,
  ExtractedImage,
  FieldValue,
  FormField,
  HistoryAction,
  ImageBox,
  HistoryEntry,
  ImageAsset,
  PageAnnotation,
  ImagePageOptions,
  MetadataField,
  MetadataPatch,
  OutlineEntry,
  PageId,
  PageInfo,
  PageImage,
  PagePreview,
  PageRange,
  PdfForm,
  PdfImages,
  PdfMetadata,
  ImageWatermarkOptions,
  PageLabelsOptions,
  PdfPermissions,
  WatermarkOptions,
} from "./types";

export interface GetPreviewsOptions {
  /** 1-indexed, inclusive window over the current *display order* (positions, not original page ids). Defaults to the whole document - set it to render only a window of a large document. */
  range?: PageRange;
  /** Fires after each page finishes (cache hits count as instantly "done" too), so callers can show real progress. */
  onProgress?: (done: number, total: number) => void;
  /** Fires with each page's preview as soon as it's available (cache hits first, then renders in completion order), so a UI can show thumbnails progressively instead of waiting for the whole batch. */
  onPreview?: (preview: PagePreview) => void;
}

/** How many undo steps are kept. Snapshots are cheap (see `DocumentSnapshot`) but each one pins a baseline `bytes` buffer, so the stack is bounded rather than unlimited. */
const MAX_HISTORY = 50;

/**
 * Numbers every state a document is in (see `PdfDocument.revision`): unique
 * across documents, so a state is never mistaken for another one.
 */
let nextRevision = 1;

interface PendingRotation {
  page: number;
  degrees: number;
}

/**
 * A full copy of everything mutable in a `PdfDocument`, i.e. everything
 * `undo()` has to be able to put back.
 *
 * It snapshots the *whole* state, not just the pending edits: `bytes` and
 * `pageCount` are in here too, so `commit()`/`encrypt()`/`decrypt()` - the
 * operations that rewrite the baseline - are undoable as well, and undoing
 * one is a pure reference swap with no wasm call. That's affordable because
 * only the containers are copied, never the bytes: PDF buffers and rendered
 * PNGs are never mutated in place (every operation produces a *new*
 * `Uint8Array`), so a snapshot holding the old ones costs one reference
 * each. Keeping `previewCache` along with the baseline it belongs to is what
 * makes an undone commit re-render instantly instead of re-rasterising every
 * page.
 */
interface DocumentSnapshot {
  /** What the user did to get *into* this state - the timeline is a list of these, not of the actions leading out of them. */
  label: string;
  action: HistoryAction;
  /** Which state this is, for `hasUnsavedChanges` (see `PdfDocument.revision`). */
  revision: number;
  bytes: Uint8Array;
  pageCount: number;
  rotations: Map<PageId, number>;
  deletions: Set<PageId>;
  order: PageId[];
  previewCache: Map<string, Uint8Array>;
  pendingMetadata: Map<MetadataField, string | null>;
  baselineMetadata: PdfMetadata | null;
  pendingFieldValues: Map<string, FieldValue>;
  annotations: Map<AnnotationId, PageAnnotation>;
  removedImages: Set<string>;
  baselineImages: PdfImages | null;
  photos: Map<PageId, PhotoSource>;
  appliedPageCount: number;
  replacedFrom: Map<PageId, PageId>;
  baselineOutline: OutlineEntry[] | null;
  pendingOutline: OutlineEntry[] | null;
  restrictionsDropped: boolean;
  restrictionsDropApplied: boolean;
  redactions: Map<number, RedactionMark>;
}

/** The JPEG a page was made from, and the page it was put on: kept so the page can be made again on another one. */
/** What a document holds in memory, in bytes (see `PdfDocument.memoryUsage`). */
export interface DocumentMemory {
  document: number;
  history: number;
  previews: number;
  pageImages: number;
  images: number;
}

export interface PhotoSource {
  jpeg: Uint8Array;
  options: ImagePageOptions;
}

const samePageOptions = (a: ImagePageOptions, b: ImagePageOptions) =>
  (a.pageSize ?? "native") === (b.pageSize ?? "native") &&
  (a.orientation ?? "auto") === (b.orientation ?? "auto") &&
  (a.margin ?? 0) === (b.margin ?? 0);

/**
 * Outline entries with their pages renumbered by `pages` (old → new). An
 * entry whose page isn't in the map goes, and its children move up a level
 * into its place; one that points nowhere stays as it is.
 */
export function remapOutline(entries: OutlineEntry[], pages: Map<PageId, number>): OutlineEntry[] {
  const result: OutlineEntry[] = [];
  // Levels of the entries dropped above the current one.
  const dropped: number[] = [];
  for (const entry of entries) {
    while (dropped.length > 0 && dropped[dropped.length - 1]! >= entry.level) dropped.pop();
    const page = entry.page ?? null;
    if (page !== null && !pages.has(page)) {
      dropped.push(entry.level);
      continue;
    }
    result.push({
      ...entry,
      level: Math.max(1, entry.level - dropped.length),
      page: page === null ? null : pages.get(page)!,
    });
  }
  return result;
}

/** Thrown when applying (or exporting) would leave no page: every page is marked for deletion. */
export class EmptyDocumentError extends Error {
  constructor() {
    super("il documento risulterebbe vuoto: annulla almeno un'eliminazione prima di confermare");
    this.name = "EmptyDocumentError";
  }
}

const PAGE_NAMES: Record<NonNullable<ImagePageOptions["pageSize"]>, string> = {
  a4: "su A4",
  letter: "su Letter",
  native: "a dimensione reale",
};

/** Italian labels for the history entries, so a step reads "Modifica metadati (titolo)". */
const METADATA_LABELS: Record<MetadataField, string> = {
  title: "titolo",
  author: "autore",
  subject: "oggetto",
  keywords: "parole chiave",
  creator: "creatore",
  producer: "producer",
  creationDate: "data creazione",
  modDate: "data modifica",
};

const METADATA_FIELDS = Object.keys(METADATA_LABELS) as MetadataField[];

/** Pages kept drawn as bitmaps by `getPageImage`: each is 4-30 MB of pixels. */
const IMAGE_CACHE_SIZE = 6;

function cacheKey(id: PageId, scale: number): string {
  return `${id}:${scale}`;
}

function assertText(text: TextContent): void {
  if (!text.text.trim()) throw new Error("il testo è vuoto");
  if (!["helvetica", "times", "courier"].includes(text.font)) throw new Error(`font sconosciuto: ${text.font}`);
}

function assertBox(box: { x: number; y: number; width: number; rotation: number; height?: number | null }): void {
  const heightOk = box.height == null || (Number.isFinite(box.height) && box.height > 0);
  if (![box.x, box.y, box.width, box.rotation].every(Number.isFinite) || box.width <= 0 || !heightOk) {
    throw new Error(`posizione non valida: x=${box.x}, y=${box.y}, larghezza=${box.width}, rotazione=${box.rotation}`);
  }
}

/** Same value, whatever the shape (arrays compared item by item). */
function sameFieldValue(a: FieldValue, b: FieldValue): boolean {
  return JSON.stringify(a) === JSON.stringify(b);
}

/**
 * `value` as the engine will write it for `field` - a check box's `true` as
 * its on state, an empty text as `null`, a list's choices as an array when
 * it takes several - or an error for a value the field can't take, as
 * `fill_form` would refuse it at commit time.
 */
function fieldValueFor(field: FormField, value: FieldValue): FieldValue {
  const wrong = () => new Error(`valore non valido per il campo «${field.name}»: ${JSON.stringify(value)}`);
  const states = field.widgets.map((widget) => widget.onState).filter((state): state is string => state !== null);
  switch (field.kind) {
    case "text":
      if (value === null || value === "") return null;
      if (typeof value !== "string") throw wrong();
      if (field.maxLen !== null && [...value].length > field.maxLen) {
        throw new Error(`il campo «${field.name}» accetta al massimo ${field.maxLen} caratteri`);
      }
      return value;
    case "checkbox":
    case "radio":
      if (value === null || value === false || value === "Off") return null;
      if (value === true && field.kind === "checkbox") return states[0] ?? "Yes";
      if (typeof value === "string" && states.includes(value)) return value;
      throw wrong();
    case "combo":
    case "list": {
      const chosen = value === null || value === "" ? [] : typeof value === "string" ? [value] : value;
      if (!Array.isArray(chosen) || chosen.some((item) => typeof item !== "string")) throw wrong();
      if (chosen.length > 1 && !field.multiSelect) throw new Error(`il campo «${field.name}» accetta una sola scelta`);
      const free = field.kind === "combo" && field.editable;
      const missing = chosen.find((item) => !field.options.some((option) => option.export === item));
      if (!free && field.options.length > 0 && missing !== undefined) {
        throw new Error(`il campo «${field.name}» non ha la scelta «${missing}»`);
      }
      return field.multiSelect ? chosen : (chosen[0] ?? null);
    }
    default:
      throw new Error(`il campo «${field.name}» non si compila (${field.kind})`);
  }
}

function capitalize(word: string): string {
  return word.charAt(0).toUpperCase() + word.slice(1);
}

/** An angle in degrees brought into (-180, 180], so equal turns compare equal. */
function normalizeAngle(degrees: number): number {
  const turned = ((degrees % 360) + 360) % 360;
  return turned > 180 ? turned - 360 : turned;
}

function identityOrder(pageCount: number): PageId[] {
  return Array.from({ length: pageCount }, (_, index) => index + 1);
}

/**
 * Models one loaded PDF and the page-level edits the user hasn't confirmed
 * yet (rotate, delete, reorder). Pure logic - no DOM, no framework - meant to
 * be wrapped by whatever frontend renders it.
 *
 * Every mutating page method (rotatePage, deletePage, movePage, ...) only
 * updates this object's in-memory bookkeeping; nothing is sent to the wasm
 * module until `commit()` (or `exportBytes()`, which is the same computation
 * without mutating this instance).
 */
export class PdfDocument {
  private bytes: Uint8Array;
  private pageCount: number;
  private readonly rotations = new Map<PageId, number>();
  private readonly deletions = new Set<PageId>();
  // Keyed by `${page}:${scale}`. Rendered PNGs depend only on the current
  // baseline bytes, never on pending rotations/deletions (getPreview always
  // renders the baseline as-is - see its doc comment), so rotatePage/
  // deletePage/restorePage/resetRotation never need to touch this cache;
  // only a change to `bytes` itself (commit/encrypt/decrypt) invalidates it.
  private readonly previewCache = new Map<string, Uint8Array>();
  // Pages drawn as bitmaps (`getPageImage`), most recently used last, each
  // with the baseline it was drawn from: any other baseline makes it stale.
  // Not in the snapshots - too heavy to keep a history of - so an undo draws
  // the page on show again.
  private readonly imageCache = new Map<string, { bytes: Uint8Array; image: Promise<ImageBitmap>; size?: number }>();
  // Each page's text as read (`getPageText`), with the baseline it was read
  // from: any other baseline makes it stale. Not in the snapshots: it's
  // read again when asked, as the previews are.
  private readonly textCache = new Map<PageId, { bytes: Uint8Array; text: Promise<PageText> }>();
  // The current display/output order, as a permutation of the original page
  // ids (e.g. [3, 1, 2] means "page 3 first, then 1, then 2"). Reordering
  // never touches `bytes`/the cache - it's bookkeeping only, applied for
  // real by `computeCommittedBytes()` via `compose_pdf`'s arbitrary layout.
  // Reset to identity ([1, 2, ..., pageCount]) whenever the baseline changes.
  private order: PageId[];
  // Snapshots of past states, oldest first; `redoStack` holds the states
  // undone away from, newest last. Any fresh mutation clears the redo stack
  // (standard semantics: acting after an undo drops the future).
  // Pending metadata edits, same idea as `rotations`/`deletions`: a field
  // present here overrides the baseline, `null` means "delete this key".
  private readonly pendingMetadata = new Map<MetadataField, string | null>();
  /** Form values set and not applied yet, by full field name, as `fill_form` takes them (see `setFieldValue`). */
  private readonly pendingFieldValues = new Map<string, FieldValue>();
  /** The baseline's form, read once per baseline: keyed by the bytes, so any change to them reads it again. */
  private formCache: { bytes: Uint8Array; form: Promise<PdfForm> } | null = null;
  /** The last form read, for the pages a pending value shows on (see `pagesWithFieldEdits`). */
  private lastForm: PdfForm | null = null;
  // Images placed on pages and not applied yet (see PageAnnotation), part of
  // the undoable state. The images themselves live in `assets`, which only
  // ever grows: an asset is immutable, so snapshots can share it, and one no
  // annotation refers to is simply never written into the file.
  private readonly annotationsById = new Map<AnnotationId, PageAnnotation>();
  private readonly assets = new Map<AssetId, ImageAsset>();
  private readonly assetNouns = new Map<AssetId, string>();
  private nextAssetId = 1;
  // Not restored by undo, so an id is never handed out twice.
  private nextAnnotationId = 1;
  private nextGroupId = 1;
  // What the baseline's /Info holds, read lazily on the first getMetadata()
  // call and cached like the previews are - `null` means "not read yet".
  // Invalidated wherever `previewCache` is, since it depends on exactly the
  // same thing: the baseline bytes.
  private baselineMetadata: PdfMetadata | null = null;
  // The images the baseline holds and where they're drawn: read lazily and
  // cached like the metadata (`null` = not read yet), invalidated wherever
  // the baseline bytes change.
  private baselineImages: PdfImages | null = null;
  // The baseline's outline, its pages as page ids: read lazily and cached
  // like the metadata (`null` = not read yet). Page operations that rebuild
  // the file (compose, merge) drop the outline; it's written back from this.
  private baselineOutline: OutlineEntry[] | null = null;
  /** The outline as edited (page ids), when it has been: null means as in the file. */
  private pendingOutline: OutlineEntry[] | null = null;
  /** A branch was opened or closed: the outline is written with the next commit, though that alone isn't a pending change. */
  private outlineOpenChanged = false;
  // Image draws to take away (placement ids from `getImages`), not applied
  // yet: part of the undoable state, like the annotations.
  private readonly removedImages = new Set<string>();
  // Areas marked to be redacted, not applied yet: part of the undoable
  // state, like the annotations. Applied by `applyRedactions`, or by the
  // commit and the export, so a file is never written with marks left.
  private readonly redactions = new Map<number, RedactionMark>();
  private nextRedactionId = 1;
  // Pages made from a JPEG (opened as one, or inserted), with the photo and
  // the page it's on, so `setPhotoPage` can put it on another. Part of the
  // undoable state. Dropped for a page once it's changed in a way a new
  // page couldn't carry (see `commit`).
  private readonly photos = new Map<PageId, PhotoSource>();
  // How many pages the document had when last applied (or opened): ids up
  // to it are the pages it had then, numbered as they were (see
  // `PageInfo.originalNumber`); ids past it were added since.
  private appliedPageCount: number;
  // A photo page put on another page (`setPhotoPage`) → the page it replaced.
  private readonly replacedFrom = new Map<PageId, PageId>();
  private undoStack: DocumentSnapshot[] = [];
  private redoStack: DocumentSnapshot[] = [];
  // Describes how the *current* state was reached; moves onto a snapshot as
  // soon as that state becomes a past (or future) one.
  private currentLabel = "Documento aperto";
  private currentAction: HistoryAction = { type: "open", params: {} };
  // Which state the document is in: a new number at every history step,
  // the old one back with an undo. What was saved is a set of these
  // (`markSaved`): a state is saved when `exportBytes()` would write the
  // same as what was saved then, whatever path led back to it.
  private revision = nextRevision++;
  private readonly savedRevisions = new Set<number>([this.revision]);

  /** Can't be read without a password: no pages until decrypted (see `isLocked`). */
  private readonly locked: boolean;

  /** The file as it was opened, for `getOriginalPermissions`. */
  private readonly openedWith: Uint8Array;
  /** `getOriginalPermissions`: read once, or handed over by `PdfEditor.unlockDocument`. */
  private originalPermissions: Promise<PdfPermissions | null> | null = null;
  /** The restrictions came from a locked original this copy was unlocked from: they're not kept. */
  private permissionsInherited = false;
  /** `dropRestrictions` was asked for (undoable)... */
  private restrictionsDropped = false;
  /** ...and a commit has written the file without them. */
  private restrictionsDropApplied = false;

  private constructor(bytes: Uint8Array, pageCount: number, locked = false) {
    this.bytes = bytes;
    this.openedWith = bytes;
    this.pageCount = pageCount;
    this.locked = locked;
    this.appliedPageCount = pageCount;
    this.order = identityOrder(pageCount);
  }

  /**
   * Opens a PDF. Only calls the cheap `page_count` - never renders a
   * preview eagerly, that stays behind an explicit `getPreview`/`getPreviews`
   * call.
   */
  static async open(bytes: Uint8Array): Promise<PdfDocument> {
    const count = await page_count(bytes);
    // A PDF that needs a password reads as having no pages: asked only
    // then, so an ordinary PDF isn't parsed twice.
    const locked = count === 0 && (await is_password_protected(bytes));
    return new PdfDocument(bytes, count, locked);
  }

  /**
   * True for a PDF that can't be read without its password: it has no pages
   * here, and its bytes (`getBytes`/`exportBytes`) are the encrypted file,
   * as it was opened. `PdfEditor.unlockDocument` makes a readable copy.
   */
  isLocked(): boolean {
    return this.locked;
  }

  /**
   * The restrictions of the file as it was opened - what its user password
   * allows (see `PdfPermissions`) - or `null` when it wasn't encrypted. For a
   * copy made by `PdfEditor.unlockDocument`, those of the locked original.
   * Read on the first call (it parses the file), then remembered. Whether the
   * document still keeps them is `getRestrictions`.
   */
  getOriginalPermissions(): Promise<PdfPermissions | null> {
    this.originalPermissions ??= read_permissions(this.openedWith);
    return this.originalPermissions;
  }

  /** For `PdfEditor.unlockDocument`: the restrictions of the locked file this one was decrypted from. */
  inheritPermissions(permissions: PdfPermissions | null): void {
    this.originalPermissions = Promise.resolve(permissions);
    this.permissionsInherited = true;
  }

  /**
   * A file opened without a password that has restrictions keeps them: what
   * it saves (`commit`, `exportBytes`) is encrypted again as the original
   * was - same owner password, same permissions - though the operations
   * underneath write it unencrypted. Not so for a copy unlocked from a file
   * with a password (that's what unlocking is for), nor after
   * `dropRestrictions`.
   */
  private async keepsRestrictions(): Promise<boolean> {
    if (this.locked || this.permissionsInherited || this.restrictionsDropped) return false;
    return (await this.getOriginalPermissions()) !== null;
  }

  /**
   * The restrictions of the file as it was opened (see
   * `getOriginalPermissions`), and whether what it saves keeps them; null
   * when it had none.
   */
  async getRestrictions(): Promise<{ permissions: PdfPermissions; kept: boolean } | null> {
    const permissions = await this.getOriginalPermissions();
    return permissions ? { permissions, kept: await this.keepsRestrictions() } : null;
  }

  /**
   * Lets the file go without its restrictions: from the next commit (or
   * download) on it's written unencrypted. A pending edit like the others,
   * undoable. Nothing to do for a file that doesn't keep any.
   */
  async dropRestrictions(): Promise<void> {
    if (!(await this.keepsRestrictions())) return;
    this.pushUndo("Togli le limitazioni del file", { type: "dropRestrictions", params: {} });
    this.restrictionsDropped = true;
  }

  /** The bytes as they leave the document: encrypted again when it keeps its restrictions, or without them once dropped. */
  private async finished(bytes: Uint8Array): Promise<Uint8Array> {
    if (await this.keepsRestrictions()) return restore_encryption(this.openedWith, bytes);
    if (this.restrictionsDropped && !this.restrictionsDropApplied) return decrypt_pdf(bytes, "");
    return bytes;
  }

  /**
   * Builds a one-page document from a JPEG (`options` picks the page size/
   * orientation - see `ImagePageOptions`). From here on it's a regular
   * `PdfDocument`: same rotate/delete/preview/commit, and indistinguishable
   * to `PdfEditor.mergeDocuments()` from a document opened from a real PDF -
   * that's what lets image pages and PDF pages be combined at all.
   */
  static async fromImage(bytes: Uint8Array, options: ImagePageOptions = {}): Promise<PdfDocument> {
    const pdfBytes = await image_to_pdf(bytes, options);
    const doc = await PdfDocument.open(pdfBytes);
    doc.photos.set(1, { jpeg: bytes, options: { ...options } });
    return doc;
  }

  // --- Pages made from a photo ---------------------------------------------

  /** The pages made from a JPEG, with the page options each is on now. */
  photoPages(): Map<PageId, ImagePageOptions> {
    return new Map([...this.photos].map(([page, photo]) => [page, { ...photo.options }]));
  }

  /** @internal What a page was made from, for `PdfEditor` to carry it into another document. */
  photoSource(page: PageId): PhotoSource | undefined {
    return this.photos.get(page);
  }

  /** @internal See `photoSource`: the page `page` here is that photo, as it is. */
  adoptPhoto(page: PageId, photo: PhotoSource): void {
    this.photos.set(page, photo);
  }

  /** Adds a page made from a JPEG (see `insertPages`), remembering the photo so its page can be changed later. */
  async insertImage(jpeg: Uint8Array, options: ImagePageOptions = {}, at?: number): Promise<PageId> {
    const pdf = await image_to_pdf(jpeg, options);
    const [page] = await this.insertPages(pdf, at, "Inserisci foto", { type: "insertPhoto", params: {} });
    if (page === undefined) throw new Error("la foto non ha prodotto alcuna pagina");
    this.photos.set(page, { jpeg, options: { ...options } });
    return page;
  }

  /**
   * Puts the photo page `page` on another page - A4, Letter, or the photo's
   * own size - by making it again from its JPEG. The new page takes the old
   * one's place in the order, and its pending rotation, deletion and
   * annotations; it has a new id, which is returned (the same id when
   * nothing changes). One undo step.
   */
  async setPhotoPage(page: PageId, options: ImagePageOptions): Promise<PageId> {
    const photo = this.photos.get(page);
    if (!photo) throw new Error(`la pagina ${page} non è una foto`);
    const position = this.order.indexOf(page);
    if (position === -1) throw new Error(`pagina ${page} inesistente`);
    if (samePageOptions(photo.options, options)) return page;

    const before = this.snapshot();
    const pdf = await image_to_pdf(photo.jpeg, options);
    // As in insertPages: merging keeps only /Root, so /Info is written back.
    const metadata = await this.ensureBaselineMetadata();
    let merged = await merge_pdfs([this.bytes, pdf]);
    if (Object.keys(metadata).length > 0) merged = await write_metadata(merged, { ...metadata });
    const replacement = this.pageCount + 1;
    // Merging drops the outline: written back, entries for the old page now on the new one.
    const outline = (await this.ensureBaselineOutline()).map((entry) =>
      entry.page === page ? { ...entry, page: replacement } : entry,
    );
    if (outline.length > 0) merged = await write_outline(merged, outline);
    const removals = this.removedImages.size > 0 ? await this.remapRemovals(merged) : null;

    this.bytes = merged;
    this.pageCount += 1;
    this.baselineImages = null;
    this.baselineOutline = outline;
    if (this.pendingOutline) {
      this.pendingOutline = this.pendingOutline.map((entry) =>
        entry.page === page ? { ...entry, page: replacement } : entry,
      );
    }
    // The old page stays in the baseline, out of the order: the next commit drops it.
    this.order[position] = replacement;
    const rotation = this.rotations.get(page);
    if (rotation !== undefined) {
      this.rotations.delete(page);
      this.rotations.set(replacement, rotation);
    }
    if (this.deletions.delete(page)) this.deletions.add(replacement);
    for (const [id, annotation] of this.annotationsById) {
      if (annotation.page === page) this.annotationsById.set(id, { ...annotation, page: replacement });
    }
    if (removals) {
      this.removedImages.clear();
      // Removals on the old page went with it: the new one is a fresh picture.
      for (const id of removals) if (!id.startsWith(`p${page}#`)) this.removedImages.add(id);
    }
    this.photos.delete(page);
    this.photos.set(replacement, { jpeg: photo.jpeg, options: { ...options } });
    this.replacedFrom.set(replacement, page);
    this.recordSnapshot(before, `Foto ${PAGE_NAMES[options.pageSize ?? "native"]} (pagina ${position + 1})`, {
      type: "photoPage",
      params: { page: position + 1, pageSize: options.pageSize ?? "native" },
    });
    return replacement;
  }

  getPageCount(): number {
    return this.pageCount;
  }

  /** The current committed baseline - does not reflect pending rotations/deletions. */
  getBytes(): Uint8Array {
    return this.bytes;
  }

  /** Includes a pending *reorder*, not just rotations/deletions - `movePage` alone still changes the output document. */
  hasPendingChanges(): boolean {
    return (
      this.rotations.size > 0 ||
      this.deletions.size > 0 ||
      this.pendingMetadata.size > 0 ||
      this.pendingFieldValues.size > 0 ||
      this.annotationsById.size > 0 ||
      this.removedImages.size > 0 ||
      this.redactions.size > 0 ||
      this.pendingOutline !== null ||
      (this.restrictionsDropped && !this.restrictionsDropApplied) ||
      this.hasPendingReorder()
    );
  }

  /**
   * Whether the document differs from what was last saved (`markSaved`) -
   * or, before any save, from the file as it was opened. Unlike
   * `hasPendingChanges()` it sees the edits already made to the baseline
   * (a watermark, an image moved, pages inserted) and stays false after a
   * commit of a saved state, since `exportBytes()` writes the same then.
   * Undoing back to a saved state makes it saved again.
   */
  hasUnsavedChanges(): boolean {
    return !this.savedRevisions.has(this.revision);
  }

  /**
   * Records that what `exportBytes()` gives now has been saved (written to
   * a file, downloaded): `hasUnsavedChanges()` is false until the next
   * edit. Only the latest save counts: going back to a state saved earlier
   * is unsaved again.
   */
  markSaved(): void {
    this.savedRevisions.clear();
    this.savedRevisions.add(this.revision);
  }

  private hasPendingReorder(): boolean {
    return this.order.some((id, index) => id !== index + 1);
  }

  canUndo(): boolean {
    return this.undoStack.length > 0;
  }

  canRedo(): boolean {
    return this.redoStack.length > 0;
  }

  /**
   * Reverts the last state-changing operation - including a `commit()`,
   * `encrypt()` or `decrypt()`, which is why this restores the baseline too
   * (see `DocumentSnapshot`). Synchronous and free: no wasm call, nothing
   * re-rendered, since the preview cache travels with the snapshot.
   *
   * Returns false (and does nothing) when there is nothing to undo.
   */
  undo(): boolean {
    const snapshot = this.undoStack.pop();
    if (!snapshot) return false;
    this.redoStack.push(this.snapshot());
    this.restore(snapshot);
    return true;
  }

  /** Re-applies the last undone operation. Returns false when there is nothing to redo. */
  redo(): boolean {
    const snapshot = this.redoStack.pop();
    if (!snapshot) return false;
    this.undoStack.push(this.snapshot());
    this.restore(snapshot);
    return true;
  }

  /**
   * The whole timeline in chronological order: past states first, then the
   * current one (`current: true`), then the states a `redo()` would move
   * forward into. Index 0 is always the document as it was opened.
   *
   * Meant for a history panel - each entry's `index` is exactly what
   * `goToHistoryIndex()` takes.
   */
  history(): HistoryEntry[] {
    // `redoStack` is a stack: its last element is the state nearest to the
    // present, so it reads backwards compared to the timeline.
    const steps = [
      ...this.undoStack.map(({ label, action }) => ({ label, action })),
      { label: this.currentLabel, action: this.currentAction },
      ...[...this.redoStack].reverse().map(({ label, action }) => ({ label, action })),
    ];
    const currentIndex = this.undoStack.length;
    return steps.map(({ label, action }, index) => ({
      index,
      label,
      action: { type: action.type, params: { ...action.params } },
      current: index === currentIndex,
    }));
  }

  /**
   * Jumps to any state in `history()`, backwards or forwards, by replaying
   * `undo()`/`redo()` until it gets there - so it goes through exactly the
   * same code path as stepping there by hand, no separate restore logic to
   * keep in sync. Returns false if the document was already at `index`.
   */
  goToHistoryIndex(index: number): boolean {
    const total = this.undoStack.length + 1 + this.redoStack.length;
    if (!Number.isInteger(index) || index < 0 || index >= total) {
      throw new Error(`passo di cronologia ${index} inesistente (la cronologia ne ha ${total})`);
    }
    let moved = false;
    while (this.undoStack.length > index && this.undo()) moved = true;
    while (this.undoStack.length < index && this.redo()) moved = true;
    return moved;
  }

  /**
   * How much memory this document holds, in bytes, by what it's for: the
   * file (`document`), the earlier and later states undo and redo keep
   * (`history`: every edit applied at once keeps the whole file as it was),
   * the thumbnails as PNG (`previews`), pages shown big as bitmaps
   * (`pageImages`), and pictures waiting to be placed or turned into pages
   * (`images`). A buffer shared between states is counted once; `seen`
   * carries that across documents (pass the same set to each). What the
   * workers hold is apart: see `engineMemory`.
   */
  memoryUsage(seen: Set<object> = new Set()): DocumentMemory {
    const count = (buffer: Uint8Array | undefined) => {
      if (!buffer || seen.has(buffer)) return 0;
      seen.add(buffer);
      return buffer.byteLength;
    };
    const usage: DocumentMemory = { document: 0, history: 0, previews: 0, pageImages: 0, images: 0 };
    usage.document = count(this.bytes);
    for (const png of this.previewCache.values()) usage.previews += count(png);
    for (const entry of this.imageCache.values()) usage.pageImages += entry.size ?? 0;
    for (const asset of this.assets.values()) usage.images += count(asset.pixels);
    for (const photo of this.photos.values()) usage.images += count(photo.jpeg);
    for (const state of [...this.undoStack, ...this.redoStack]) {
      usage.history += count(state.bytes);
      for (const png of state.previewCache.values()) usage.history += count(png);
    }
    return usage;
  }

  /**
   * Gives back what can be had again: the undo and redo history (it can't:
   * the steps go - the current state, pending edits and all, stays) and the
   * pages shown big (drawn again when shown). Returns how many bytes that
   * was, as `memoryUsage` counted them.
   */
  releaseMemory(): number {
    const before = this.memoryUsage();
    this.clearHistory();
    for (const key of [...this.imageCache.keys()]) this.dropImage(key);
    const after = this.memoryUsage();
    return before.history + before.pageImages - after.history - after.pageImages;
  }

  /** Drops the undo/redo history, keeping the current state - e.g. to release the baselines it pins. */
  clearHistory(): void {
    this.undoStack = [];
    this.redoStack = [];
  }

  private snapshot(): DocumentSnapshot {
    return {
      label: this.currentLabel,
      action: this.currentAction,
      revision: this.revision,
      bytes: this.bytes,
      pageCount: this.pageCount,
      rotations: new Map(this.rotations),
      deletions: new Set(this.deletions),
      order: [...this.order],
      previewCache: new Map(this.previewCache),
      pendingMetadata: new Map(this.pendingMetadata),
      baselineMetadata: this.baselineMetadata,
      pendingFieldValues: new Map(this.pendingFieldValues),
      annotations: new Map(this.annotationsById),
      removedImages: new Set(this.removedImages),
      baselineImages: this.baselineImages,
      photos: new Map(this.photos),
      appliedPageCount: this.appliedPageCount,
      replacedFrom: new Map(this.replacedFrom),
      baselineOutline: this.baselineOutline,
      pendingOutline: this.pendingOutline,
      restrictionsDropped: this.restrictionsDropped,
      restrictionsDropApplied: this.restrictionsDropApplied,
      redactions: new Map(this.redactions),
    };
  }

  /** `rotations`/`deletions`/`previewCache` are `readonly` fields, so they're refilled in place rather than reassigned. */
  private restore(snapshot: DocumentSnapshot): void {
    this.currentLabel = snapshot.label;
    this.currentAction = snapshot.action;
    this.revision = snapshot.revision;
    this.bytes = snapshot.bytes;
    this.pageCount = snapshot.pageCount;
    this.order = [...snapshot.order];

    this.rotations.clear();
    for (const [id, degrees] of snapshot.rotations) this.rotations.set(id, degrees);

    this.deletions.clear();
    for (const id of snapshot.deletions) this.deletions.add(id);

    this.previewCache.clear();
    for (const [key, png] of snapshot.previewCache) this.previewCache.set(key, png);

    this.pendingMetadata.clear();
    for (const [field, value] of snapshot.pendingMetadata) this.pendingMetadata.set(field, value);
    this.baselineMetadata = snapshot.baselineMetadata;

    this.pendingFieldValues.clear();
    for (const [name, value] of snapshot.pendingFieldValues) this.pendingFieldValues.set(name, value);

    this.annotationsById.clear();
    for (const [id, annotation] of snapshot.annotations) this.annotationsById.set(id, annotation);

    this.removedImages.clear();
    for (const id of snapshot.removedImages) this.removedImages.add(id);
    this.baselineImages = snapshot.baselineImages;

    this.photos.clear();
    for (const [page, photo] of snapshot.photos) this.photos.set(page, photo);
    this.appliedPageCount = snapshot.appliedPageCount;
    this.baselineOutline = snapshot.baselineOutline;
    this.pendingOutline = snapshot.pendingOutline;
    this.restrictionsDropped = snapshot.restrictionsDropped;
    this.restrictionsDropApplied = snapshot.restrictionsDropApplied;
    this.replacedFrom.clear();
    for (const [page, old] of snapshot.replacedFrom) this.replacedFrom.set(page, old);
    this.redactions.clear();
    for (const [id, mark] of snapshot.redactions) this.redactions.set(id, mark);
  }

  /**
   * Records the current state as an undo step. Called by every mutating
   * method *after* its validation and no-op early-returns, so the history
   * only ever contains steps that actually changed something - an undo
   * always visibly does something.
   */
  private pushUndo(label: string, action: HistoryAction): void {
    this.recordSnapshot(this.snapshot(), label, action);
  }

  /** `pushUndo()` for the async operations, which capture their "before" state up front and only commit it to the history once the wasm call has succeeded. */
  private recordSnapshot(snapshot: DocumentSnapshot, label: string, action: HistoryAction): void {
    this.currentLabel = label;
    this.currentAction = action;
    this.revision = nextRevision++;
    this.undoStack.push(snapshot);
    if (this.undoStack.length > MAX_HISTORY) this.undoStack.shift();
    this.redoStack = [];
  }

  /** Pages in their current display order (see `movePage`), not necessarily 1, 2, 3... */
  pages(): PageInfo[] {
    return this.allPageIds().map((id) => this.pageInfo(id));
  }

  /**
   * Moves page `id` to position `toIndex` (0-indexed) in the display order,
   * shifting the pages in between. Nothing is sent to wasm until
   * `commit()`/`exportBytes()` - like rotate/delete, this only updates
   * in-memory bookkeeping (`compose_pdf` already accepts an arbitrary page
   * order, so the reorder is just "free" input to the same commit path).
   */
  movePage(id: PageId, toIndex: number): void {
    this.assertValidPage(id);
    const fromIndex = this.order.indexOf(id);
    const clampedIndex = Math.max(0, Math.min(toIndex, this.order.length - 1));
    if (clampedIndex === fromIndex) return;
    this.pushUndo(`Sposta pagina ${id} in posizione ${clampedIndex + 1}`, {
      type: "movePage",
      params: { page: id, position: clampedIndex + 1 },
    });
    this.order.splice(fromIndex, 1);
    this.order.splice(clampedIndex, 0, id);
  }

  /**
   * Adds `degrees` (a multiple of 90, positive or negative) to `id`'s
   * pending rotation. Nothing is sent to wasm until `commit()`/`exportBytes()`.
   */
  rotatePage(id: PageId, degrees: number): void {
    this.assertValidPage(id);
    if (degrees % 90 !== 0) {
      throw new Error(`la rotazione deve essere un multiplo di 90, ricevuto ${degrees}`);
    }
    // A multiple of 360 leaves the pending rotation exactly as it was - not
    // a history step.
    if (degrees % 360 === 0) return;
    this.pushUndo(`Ruota pagina ${id} di ${degrees > 0 ? "+" : ""}${degrees}\u00b0`, {
      type: "rotatePage",
      params: { page: id, degrees },
    });
    const current = this.rotations.get(id) ?? 0;
    const next = ((current + degrees) % 360 + 360) % 360;
    if (next === 0) this.rotations.delete(id);
    else this.rotations.set(id, next);
  }

  resetRotation(id: PageId): void {
    this.assertValidPage(id);
    if (!this.rotations.has(id)) return;
    this.pushUndo(`Azzera rotazione pagina ${id}`, { type: "resetRotation", params: { page: id } });
    this.rotations.delete(id);
  }

  deletePage(id: PageId): void {
    this.assertValidPage(id);
    if (this.deletions.has(id)) return;
    this.pushUndo(`Elimina pagina ${id}`, { type: "deletePage", params: { page: id } });
    this.deletions.add(id);
  }

  restorePage(id: PageId): void {
    this.assertValidPage(id);
    if (!this.deletions.has(id)) return;
    this.pushUndo(`Ripristina pagina ${id}`, { type: "restorePage", params: { page: id } });
    this.deletions.delete(id);
  }

  /**
   * Group versions of the page edits above, for a multi-page selection: each
   * call is *one* undo step whatever the number of pages ("Ruota 12 pagine"),
   * not one per page. With a single page they behave exactly like the
   * single-page method (same history label). Duplicate ids are ignored.
   */
  rotatePages(ids: PageId[], degrees: number): void {
    const targets = this.distinctPages(ids);
    if (degrees % 90 !== 0) {
      throw new Error(`la rotazione deve essere un multiplo di 90, ricevuto ${degrees}`);
    }
    if (targets.length === 1) return this.rotatePage(targets[0] as PageId, degrees);
    if (targets.length === 0 || degrees % 360 === 0) return;
    this.pushUndo(`Ruota ${targets.length} pagine di ${degrees > 0 ? "+" : ""}${degrees}\u00b0`, {
      type: "rotatePages",
      params: { count: targets.length, degrees },
    });
    for (const id of targets) {
      const next = (((this.rotations.get(id) ?? 0) + degrees) % 360 + 360) % 360;
      if (next === 0) this.rotations.delete(id);
      else this.rotations.set(id, next);
    }
  }

  /** See `rotatePages`. Pages with no pending rotation are skipped; none left means no history step. */
  resetRotations(ids: PageId[]): void {
    const targets = this.distinctPages(ids).filter((id) => this.rotations.has(id));
    if (targets.length === 1) return this.resetRotation(targets[0] as PageId);
    if (targets.length === 0) return;
    this.pushUndo(`Azzera la rotazione di ${targets.length} pagine`, {
      type: "resetRotations",
      params: { count: targets.length },
    });
    for (const id of targets) this.rotations.delete(id);
  }

  /** See `rotatePages`. Pages already marked are skipped; nothing left to mark means no history step. */
  deletePages(ids: PageId[]): void {
    const targets = this.distinctPages(ids).filter((id) => !this.deletions.has(id));
    if (targets.length === 1) return this.deletePage(targets[0] as PageId);
    if (targets.length === 0) return;
    this.pushUndo(`Elimina ${targets.length} pagine`, { type: "deletePages", params: { count: targets.length } });
    for (const id of targets) this.deletions.add(id);
  }

  /** See `rotatePages`. Pages not marked for deletion are skipped. */
  restorePages(ids: PageId[]): void {
    const targets = this.distinctPages(ids).filter((id) => this.deletions.has(id));
    if (targets.length === 1) return this.restorePage(targets[0] as PageId);
    if (targets.length === 0) return;
    this.pushUndo(`Ripristina ${targets.length} pagine`, { type: "restorePages", params: { count: targets.length } });
    for (const id of targets) this.deletions.delete(id);
  }

  /**
   * Moves several pages as one block: they keep their relative display
   * order and land together at `toIndex`, an index into the order *without*
   * them (0 = in front of everything, the number of other pages = at the
   * end; clamped). The pages don't need to be contiguous beforehand.
   */
  movePages(ids: PageId[], toIndex: number): void {
    const moving = new Set(this.distinctPages(ids));
    if (moving.size === 0) return;
    const block = this.order.filter((id) => moving.has(id));
    const rest = this.order.filter((id) => !moving.has(id));
    const at = Math.max(0, Math.min(toIndex, rest.length));
    if (block.length === 1) return this.movePage(block[0] as PageId, at);
    const next = [...rest.slice(0, at), ...block, ...rest.slice(at)];
    if (next.every((id, index) => id === this.order[index])) return;
    this.pushUndo(`Sposta ${block.length} pagine in posizione ${at + 1}`, {
      type: "movePages",
      params: { count: block.length, position: at + 1 },
    });
    this.order = next;
  }

  /**
   * Adds the pages of another PDF to this document, placed at `at` in the
   * display order (0 = in front, default: at the end). They join the
   * baseline - like a commit, it's one undo step that undo puts back
   * exactly - while the pending edits on the existing pages are kept: those
   * pages keep their ids, and so do their cached previews. The new pages get
   * the ids after the last one. Returns those ids, in order.
   */
  async insertPages(
    bytes: Uint8Array,
    at?: number,
    label?: string,
    action?: HistoryAction,
  ): Promise<PageId[]> {
    const before = this.snapshot();
    const added = await page_count(bytes);
    if (added === 0) return [];
    // Their outline comes along: the entries that point at one of them.
    const incoming = (await read_outline(bytes)).filter((entry) => entry.page != null);
    // merge_pdfs only carries /Root over: the document's own /Info would be
    // lost, so it's written back onto the merged result.
    const metadata = await this.ensureBaselineMetadata();
    let merged = await merge_pdfs([this.bytes, bytes]);
    if (Object.keys(metadata).length > 0) merged = await write_metadata(merged, { ...metadata });
    // So is the outline: the existing pages keep their numbers, so it goes
    // back as it was, with the entries of the new pages where they land.
    const ids = Array.from({ length: added }, (_, index) => this.pageCount + index + 1);
    const index = Math.max(0, Math.min(at ?? this.order.length, this.order.length));
    const order = [...this.order.slice(0, index), ...ids, ...this.order.slice(index)];
    const arriving = incoming.map((entry) => ({ ...entry, page: this.pageCount + (entry.page as number) }));
    const outline = mergeIncoming(await this.ensureBaselineOutline(), arriving, order);
    if (outline.length > 0) merged = await write_outline(merged, outline);

    // Merging renumbers the objects, so a pending removal inside a Form
    // (whose id names the Form's object) is carried over to its new id.
    const removals = this.removedImages.size > 0 ? await this.remapRemovals(merged) : null;

    this.bytes = merged;
    this.baselineImages = null;
    this.baselineOutline = outline;
    if (this.pendingOutline) this.pendingOutline = mergeIncoming(this.pendingOutline, arriving, order);
    if (removals) {
      this.removedImages.clear();
      for (const id of removals) this.removedImages.add(id);
    }
    this.pageCount += added;
    this.order.splice(index, 0, ...ids);
    this.recordSnapshot(
      before,
      label ?? `Inserisci ${added === 1 ? "1 pagina" : `${added} pagine`}`,
      action ?? { type: "insertPages", params: { count: added } },
    );
    return ids;
  }

  /**
   * Duplicates `ids` - one page, or a block of pages next to each other in
   * the order shown - and puts the copies right after the block: 3-5 become
   * 3 4 5 3 4 5. Each copy is the page as it's shown: its pending rotation
   * and the signatures, images and text placed on it come along (a copy of
   * a signature put on every page is a copy of its own, not one more of the
   * group); a mark for deletion doesn't. One undo step. Returns the copies'
   * ids, in order. Throws if the pages aren't next to each other.
   */
  async duplicatePages(ids: PageId[]): Promise<PageId[]> {
    const wanted = new Set(this.distinctPages(ids));
    if (wanted.size === 0) return [];
    const positions = this.order.map((id, index) => (wanted.has(id) ? index : -1)).filter((index) => index >= 0);
    const first = positions[0] as number;
    const last = positions[positions.length - 1] as number;
    if (last - first + 1 !== positions.length) throw new Error("si duplicano solo pagine una dopo l'altra");
    const block = this.order.slice(first, last + 1);
    // The pages as they are in the baseline: compose_pdf leaves the
    // outline behind, so the copies don't bring its entries twice.
    const copy = await compose_pdf(
      [this.bytes],
      block.map((id) => ({ source: 0, page: id })),
    );
    const label =
      block.length === 1 ? `Duplica la pagina ${first + 1}` : `Duplica le pagine ${first + 1}-${last + 1}`;
    const copies = await this.insertPages(copy, last + 1, label, {
      type: "duplicatePages",
      params: { count: block.length, position: first + 1 },
    });
    // What's pending on each page goes with its copy. Done after the step
    // is recorded: undo goes back to before the insert, and the state redo
    // brings back has them.
    block.forEach((id, index) => {
      const target = copies[index] as PageId;
      const degrees = this.rotations.get(id);
      if (degrees) this.rotations.set(target, degrees);
    });
    for (const annotation of [...this.annotationsById.values()]) {
      const index = block.indexOf(annotation.page);
      if (index === -1) continue;
      const id = this.nextAnnotationId++;
      this.annotationsById.set(id, { ...annotation, id, page: copies[index] as PageId, group: null });
    }
    return copies;
  }

  /**
   * A new PDF made of just these pages, in the order given, each with its
   * pending rotation and annotations applied - what "extract these pages"
   * should produce.
   * Pending deletions and the document's metadata are not involved, and this
   * document is left untouched.
   */
  async exportPages(ids: PageId[]): Promise<Uint8Array> {
    const pages = this.distinctPages(ids);
    if (pages.length === 0) throw new Error("nessuna pagina da esportare");
    let bytes = await compose_pdf(
      [await this.editedBaseline(new Set(pages))],
      pages.map((id) => ({ source: 0, page: id })),
    );
    // The outline entries of the pages exported, pointing at their new numbers.
    const outline = remapOutline(
      await this.currentOutline(),
      new Map(pages.map((id, index) => [id, index + 1])),
    );
    if (outline.length > 0) bytes = await write_outline(bytes, outline);
    const rotations: PendingRotation[] = [];
    pages.forEach((id, index) => {
      const degrees = this.rotations.get(id) ?? 0;
      if (degrees !== 0) rotations.push({ page: index + 1, degrees });
    });
    if (rotations.length > 0) bytes = await rotate_pages(bytes, rotations);
    return bytes;
  }

  // --- Annotations: images placed on pages ----------------------------------

  /** Registers an image for `addAnnotation`. The pixels are kept as they are: don't mutate them afterwards. */
  /**
   * Registers an image for `addAnnotation`. `noun` is how the history names
   * what's placed with it ("Aggiungi immagine a pagina 2"): an Italian noun
   * without article, "firma" by default. The pixels are kept as they are: don't
   * mutate them afterwards.
   */
  addAsset(asset: ImageAsset, noun = "firma"): AssetId {
    if (
      !Number.isInteger(asset.width) ||
      !Number.isInteger(asset.height) ||
      asset.width <= 0 ||
      asset.height <= 0 ||
      asset.pixels.length !== asset.width * asset.height * 4
    ) {
      throw new Error(`immagine non valida: ${asset.width}x${asset.height} con ${asset.pixels.length} byte`);
    }
    const id = this.nextAssetId++;
    this.assets.set(id, asset);
    this.assetNouns.set(id, noun);
    return id;
  }

  /** What the history calls an annotation: "testo", or its image's noun. */
  /** What an annotation is, for `HistoryAction`: text, or the image it shows (a signature unless registered as an image). */
  private kindOf(annotation: PageAnnotation): "text" | "signature" | "image" {
    if (annotation.text) return "text";
    const noun = annotation.asset === null ? undefined : this.assetNouns.get(annotation.asset);
    return noun === "immagine" ? "image" : "signature";
  }

  private nounOf(annotation: PageAnnotation): string {
    if (annotation.text) return "testo";
    return (annotation.asset !== null && this.assetNouns.get(annotation.asset)) || "firma";
  }

  /** The pending annotations, in the order they were added. */
  annotations(): PageAnnotation[] {
    return [...this.annotationsById.values()].map((annotation) => ({ ...annotation }));
  }

  /** Pages carrying at least one pending annotation. */
  pagesWithAnnotations(): Set<PageId> {
    return new Set([...this.annotationsById.values()].map((annotation) => annotation.page));
  }

  /** Places an image on a page, as a pending edit (one undo step). `rotation` defaults to 0. */
  addAnnotation(
    annotation: Omit<PageAnnotation, "id" | "rotation" | "height" | "group" | "linked" | "text" | "asset"> & {
      asset: AssetId;
      rotation?: number;
      height?: number | null;
    },
  ): AnnotationId {
    if (!this.assets.has(annotation.asset)) throw new Error(`immagine ${annotation.asset} non registrata`);
    return this.place({ ...annotation, text: null });
  }

  /**
   * Places real text on a page, as a pending edit (one undo step). Its box
   * works like an image's: `width` decides how big the text comes out (the
   * height follows from the laid out text unless `height` stretches it).
   */
  addTextAnnotation(
    annotation: Omit<PageAnnotation, "id" | "rotation" | "height" | "group" | "linked" | "asset" | "text"> & {
      text: TextContent;
      rotation?: number;
      height?: number | null;
    },
  ): AnnotationId {
    assertText(annotation.text);
    return this.place({ ...annotation, text: { ...annotation.text }, asset: null });
  }

  private place(
    annotation: Omit<PageAnnotation, "id" | "rotation" | "height" | "group" | "linked"> & {
      rotation?: number;
      height?: number | null;
    },
  ): AnnotationId {
    this.assertValidPage(annotation.page);
    const placed: Omit<PageAnnotation, "id"> = {
      ...annotation,
      rotation: normalizeAngle(annotation.rotation ?? 0),
      height: annotation.height ?? null,
      group: null,
      linked: false,
    };
    assertBox(placed);
    const id = this.nextAnnotationId++;
    this.pushUndo(`Aggiungi ${this.nounOf({ ...placed, id })} a pagina ${annotation.page}`, {
      type: "addAnnotation",
      params: { kind: this.kindOf({ ...placed, id }), page: annotation.page },
    });
    this.annotationsById.set(id, { ...placed, id });
    return id;
  }

  /**
   * Puts the same annotation on every page of the document (one undo step):
   * linked copies with the same image, position, size and angle - editing
   * any of them edits them all. Pages that already have a copy of the group
   * (linked or not) are skipped, so applying again only fills in pages added
   * since. On a copy that was unlinked, this links it back: it takes the
   * group's current position again. Returns the ids of the new copies.
   */
  applyAnnotationToAllPages(id: AnnotationId): AnnotationId[] {
    const source = this.annotationsById.get(id);
    if (!source) throw new Error(`firma ${id} inesistente`);
    const group = source.group ?? this.nextGroupId++;
    const inGroup = [...this.annotationsById.values()].filter((a) => a.group === group);
    const covered = new Set([...inGroup.map((a) => a.page), source.page]);
    const targets = this.order.filter((page) => !covered.has(page));
    const relinking = source.group !== null && !source.linked;
    if (targets.length === 0 && !relinking) return [];

    // Linking back takes the box the linked copies have now, if any are left.
    const reference = inGroup.find((a) => a.linked && a.id !== id) ?? source;
    const { x, y, width, rotation, height } = reference;
    this.pushUndo(
      relinking
        ? `${capitalize(this.nounOf(source))} di nuovo come le altre copie a pagina ${source.page}`
        : `${capitalize(this.nounOf(source))} su tutte le pagine (${covered.size + targets.length})`,
      relinking
        ? { type: "relinkAnnotation", params: { kind: this.kindOf(source), page: source.page } }
        : { type: "annotationOnAllPages", params: { kind: this.kindOf(source), count: covered.size + targets.length } },
    );
    const linked = { ...source, x, y, width, rotation, height, group, linked: true };
    this.annotationsById.set(id, linked);
    return targets.map((page) => {
      const copyId = this.nextAnnotationId++;
      this.annotationsById.set(copyId, { ...linked, id: copyId, page });
      return copyId;
    });
  }

  /**
   * Unlinks one copy from its group (one undo step): it keeps its place and
   * from now on is edited on its own; the other copies stay linked.
   */
  detachAnnotation(id: AnnotationId): void {
    const current = this.annotationsById.get(id);
    if (!current || !current.linked) return;
    this.pushUndo(`${capitalize(this.nounOf(current))} modificabile solo a pagina ${current.page}`, {
      type: "detachAnnotation",
      params: { kind: this.kindOf(current), page: current.page },
    });
    this.annotationsById.set(id, { ...current, linked: false });
  }

  /** The copies that move with `annotation`: its linked group, or just itself. */
  private groupMembers(annotation: PageAnnotation): PageAnnotation[] {
    if (annotation.group === null || !annotation.linked) return [annotation];
    return [...this.annotationsById.values()].filter((a) => a.group === annotation.group && a.linked);
  }

  /**
   * Moves, resizes and/or turns an annotation - and, if it's a linked copy,
   * all the linked copies alike (one undo step; nothing if nothing changes).
   */
  updateAnnotation(
    id: AnnotationId,
    patch: Partial<Pick<PageAnnotation, "x" | "y" | "width" | "rotation" | "height" | "text">>,
  ): void {
    const current = this.annotationsById.get(id);
    if (!current) throw new Error(`firma ${id} inesistente`);
    if (patch.text !== undefined && current.text === null) throw new Error("solo un testo può cambiare testo");
    const next = { ...current, ...patch };
    if (patch.text) next.text = { ...patch.text };
    next.rotation = normalizeAngle(next.rotation);
    assertBox(next);
    if (next.text) assertText(next.text);
    const textChanged = JSON.stringify(next.text) !== JSON.stringify(current.text);
    if (
      next.x === current.x &&
      next.y === current.y &&
      next.width === current.width &&
      next.rotation === current.rotation &&
      next.height === current.height &&
      !textChanged
    ) {
      return;
    }
    const [verb, type] = textChanged
      ? ["Modifica", "editAnnotation"]
      : next.rotation !== current.rotation
        ? ["Ruota", "rotateAnnotation"]
        : next.width !== current.width || next.height !== current.height
          ? ["Ridimensiona", "resizeAnnotation"]
          : ["Sposta", "moveAnnotation"];
    const members = this.groupMembers(current);
    this.pushUndo(
      members.length > 1
        ? `${verb} ${this.nounOf(current)} su ${members.length} pagine`
        : `${verb} ${this.nounOf(current)} a pagina ${current.page}`,
      { type, params: { kind: this.kindOf(current), page: current.page, pages: members.length } },
    );
    const { x, y, width, rotation, height, text } = next;
    for (const member of members) {
      this.annotationsById.set(member.id, { ...member, x, y, width, rotation, height, text });
    }
  }

  /** Removes an annotation - with all its linked copies, if it's one (one undo step). */
  removeAnnotation(id: AnnotationId): void {
    const current = this.annotationsById.get(id);
    if (!current) return;
    const members = this.groupMembers(current);
    this.pushUndo(
      members.length > 1
        ? `Rimuovi ${this.nounOf(current)} da ${members.length} pagine`
        : `Rimuovi ${this.nounOf(current)} da pagina ${current.page}`,
      { type: "removeAnnotation", params: { kind: this.kindOf(current), page: current.page, pages: members.length } },
    );
    for (const member of members) this.annotationsById.delete(member.id);
  }

  /**
   * The baseline with the pending annotations drawn in (only those on
   * `pages`, if given). Without any, the baseline itself - no wasm call.
   */
  /**
   * The baseline with the pending edits that refer to its own page ids and
   * coordinates applied: form values first, then image removals, then annotations (`pages`
   * limits the annotations to those pages; removals elsewhere change
   * nothing the caller keeps).
   */
  private async editedBaseline(pages?: Set<PageId>): Promise<Uint8Array> {
    let bytes = this.bytes;
    // Form values first: they name fields, not pages, and fill_form adds
    // objects without renumbering, so what comes after still finds its own.
    if (this.pendingFieldValues.size > 0) bytes = await fill_form(bytes, Object.fromEntries(this.pendingFieldValues));
    if (this.removedImages.size > 0) bytes = await remove_images(bytes, [...this.removedImages]);
    // Marks not applied yet are applied here: nothing is written with what
    // they cover still in it. After the removals (their ids are of this
    // baseline's images), before the annotations (put on top by the user).
    if (this.redactions.size > 0) bytes = (await redact_pdf(bytes, this.redactionAreas())).bytes;
    return this.annotatedBaseline(bytes, pages);
  }

  // --- Forms (AcroForm) -------------------------------------------------------

  /** The baseline's form as the engine reads it, once per baseline. */
  private readBaselineForm(): Promise<PdfForm> {
    if (this.formCache?.bytes !== this.bytes) {
      const bytes = this.bytes;
      const form = read_form(bytes).then((read) => {
        this.lastForm = read;
        return read;
      });
      // A read that fails isn't kept: the next call tries again.
      form.catch(() => {
        if (this.formCache?.form === form) this.formCache = null;
      });
      this.formCache = { bytes, form };
    }
    return this.formCache.form;
  }

  /**
   * The document's form: its fields in tab order, each with its value as
   * it will be applied (pending edits included) and its widgets - boxes as
   * fractions of the page as shown, on the pages still in the document.
   * Read once per baseline, lazily, like `getImages`. A document without a
   * form has no fields; one with only XFA (`xfa: "dynamic"`) has none to fill.
   */
  async getForm(): Promise<PdfForm> {
    const baseline = await this.readBaselineForm();
    const shown = new Set(this.order);
    return {
      ...baseline,
      fields: baseline.fields.map((field) => ({
        ...field,
        value: this.pendingFieldValues.has(field.name) ? (this.pendingFieldValues.get(field.name) as FieldValue) : field.value,
        widgets: field.widgets.filter((widget) => shown.has(widget.page)),
      })),
    };
  }

  /** The fields with a value set and not applied yet. */
  pendingFieldNames(): Set<string> {
    return new Set(this.pendingFieldValues.keys());
  }

  /** Pages showing a field with a pending value: their previews still show the old one. */
  pagesWithFieldEdits(): Set<PageId> {
    const pages = new Set<PageId>();
    for (const field of this.lastForm?.fields ?? []) {
      if (!this.pendingFieldValues.has(field.name)) continue;
      for (const widget of field.widgets) pages.add(widget.page);
    }
    return pages;
  }

  /**
   * Whether the file lets its form be filled in: not when it has
   * restrictions (its own, kept, or those of the locked file it was
   * unlocked from) allowing neither form filling nor annotations.
   */
  async canFillForm(): Promise<boolean> {
    const permissions = await this.getOriginalPermissions();
    return !permissions || permissions.fillForms || permissions.annotate || this.restrictionsDropped;
  }

  /**
   * Sets a field's value (see `FieldValue`), as a pending edit applied by
   * `commit()`/`exportBytes()` with `fill_form`, which also draws the
   * field anew. Checked now as the engine will: an unknown or read-only
   * field, a push button or a signature, a choice the field doesn't have,
   * a text over its length, throw. Consecutive edits of the same field are
   * one undo step (a field typed into letter by letter, or set on each
   * change, undoes in one go); setting a field back to its value in the
   * file is no pending edit.
   */
  async setFieldValue(name: string, value: FieldValue): Promise<void> {
    if (!(await this.canFillForm())) throw new Error("il file non permette di compilare il modulo");
    const field = (await this.readBaselineForm()).fields.find((candidate) => candidate.name === name);
    if (!field) throw new Error(`il modulo non ha il campo «${name}»`);
    if (field.readOnly) throw new Error(`il campo «${name}» è in sola lettura`);
    const next = fieldValueFor(field, value);
    const current = this.pendingFieldValues.has(name) ? (this.pendingFieldValues.get(name) as FieldValue) : field.value;
    if (sameFieldValue(next, current)) return;

    const continuing =
      this.currentAction.type === "fillField" &&
      this.currentAction.params.name === name &&
      this.undoStack.length > 0 &&
      this.redoStack.length === 0;
    if (continuing) {
      // Same step, new state: not what was saved any more.
      this.revision = nextRevision++;
    } else {
      this.pushUndo(`Compila «${name}»`, { type: "fillField", params: { name } });
    }
    if (sameFieldValue(next, field.value)) this.pendingFieldValues.delete(name);
    else this.pendingFieldValues.set(name, next);
  }

  /** Drops a field's pending value (one undo step): it shows what the file has again. */
  resetFieldValue(name: string): void {
    if (!this.pendingFieldValues.has(name)) return;
    this.pushUndo(`Ripristina «${name}»`, { type: "resetField", params: { name } });
    this.pendingFieldValues.delete(name);
  }

  /**
   * Flattens the form - the fields named, all of them when absent - right
   * away, like a watermark: their pending values are applied, they are
   * drawn into their pages as they look, and they stop being fields (the
   * form goes when none is left). One undo step; the previews of their
   * pages are drawn again. The other fields' pending values stay pending.
   */
  async flattenForm(names?: string[]): Promise<void> {
    const form = await this.readBaselineForm();
    const targets = names ? [...new Set(names)] : form.fields.map((field) => field.name);
    const unknown = targets.find((name) => !form.fields.some((field) => field.name === name));
    if (unknown !== undefined) throw new Error(`il modulo non ha il campo «${unknown}»`);
    if (targets.length === 0) return;
    const wanted = new Set(targets);
    const pages = new Set(
      form.fields.filter((field) => wanted.has(field.name)).flatMap((field) => field.widgets.map((widget) => widget.page)),
    );

    const before = this.snapshot();
    const pending = targets.filter((name) => this.pendingFieldValues.has(name));
    let bytes = this.bytes;
    if (pending.length > 0) {
      const values = pending.map((name) => [name, this.pendingFieldValues.get(name) as FieldValue]);
      bytes = await fill_form(bytes, Object.fromEntries(values));
    }
    this.bytes = await flatten_form(bytes, names ? targets : null);
    for (const name of pending) this.pendingFieldValues.delete(name);
    this.baselineImages = null;
    for (const page of pages) {
      for (const cached of [...this.previewCache.keys()]) {
        if (cached.startsWith(`${page}:`)) this.previewCache.delete(cached);
      }
    }
    this.recordSnapshot(
      before,
      names ? `Appiattisci ${targets.length === 1 ? `«${targets[0]}»` : `${targets.length} campi`}` : "Appiattisci modulo",
      { type: "flattenForm", params: { count: targets.length } },
    );
  }

  // --- Images already in the PDF -------------------------------------------

  /**
   * The images the document holds and every place one is drawn, as the
   * baseline has them (pending removals are not taken out: see
   * `pendingImageRemovals`). Read the first time it's asked for and cached
   * until the baseline changes, like `getMetadata`.
   */
  async getImages(): Promise<PdfImages> {
    if (!this.baselineImages) this.baselineImages = await list_images(this.bytes);
    // A page replaced by `setPhotoPage` is still in the baseline, but not in the document.
    const shown = new Set(this.order);
    const placements = this.baselineImages.placements.filter((placement) => shown.has(placement.page));
    const drawn = new Set(placements.map((placement) => placement.image));
    return { images: this.baselineImages.images.filter((image) => drawn.has(image.key)), placements };
  }

  /** The placement ids waiting to be removed. */
  pendingImageRemovals(): Set<string> {
    return new Set(this.removedImages);
  }

  /** Pages a pending removal touches (a Form's on every page that draws it). */
  pagesWithImageRemovals(): Set<PageId> {
    const pages = new Set<PageId>();
    for (const placement of this.baselineImages?.placements ?? []) {
      if (this.removedImages.has(placement.id)) pages.add(placement.page);
    }
    return pages;
  }

  /**
   * Takes away the images drawn at `ids` (placement ids from `getImages`),
   * as a pending edit: one undo step, applied by `commit()`/`exportBytes()`.
   * An image nothing draws any more after that leaves the file.
   */
  removeImages(ids: string[]): void {
    const fresh = [...new Set(ids)].filter((id) => !this.removedImages.has(id));
    if (fresh.length === 0) return;
    this.pushUndo(this.removalLabel("Rimuovi", fresh), this.removalAction("removeImages", fresh));
    for (const id of fresh) this.removedImages.add(id);
  }

  /** Puts back images `removeImages` took away (one undo step). */
  restoreImages(ids: string[]): void {
    const removed = [...new Set(ids)].filter((id) => this.removedImages.has(id));
    if (removed.length === 0) return;
    this.pushUndo(this.removalLabel("Ripristina", removed), this.removalAction("restoreImages", removed));
    for (const id of removed) this.removedImages.delete(id);
  }

  /**
   * Puts the picture `file` (a JPEG or PNG file) in the place of the image
   * `key`, wherever the document draws it - every page, and every Form.
   * One of other proportions is fitted inside the old image's box, with
   * transparent margins: nothing else on the page moves.
   *
   * Applied to the baseline at once, like `setPhotoPage` (one undo step):
   * the image object keeps its id, so the pages, their pending edits and
   * the placement ids stay as they were.
   */
  async replaceImage(key: string, file: Uint8Array): Promise<void> {
    const pages = [
      ...new Set((await this.getImages()).placements.filter((p) => p.image === key).map((p) => p.page)),
    ];
    const before = this.snapshot();
    this.bytes = await replace_image(this.bytes, key, file);
    this.baselineImages = null;
    // Only the pages that draw it look different.
    for (const page of pages) {
      for (const cached of [...this.previewCache.keys()]) {
        if (cached.startsWith(`${page}:`)) this.previewCache.delete(cached);
      }
    }
    this.recordSnapshot(
      before,
      pages.length === 1 ? `Sostituisci immagine (pagina ${pages[0]})` : `Sostituisci immagine su ${pages.length} pagine`,
      { type: "replaceImage", params: { pages: pages.length, page: pages[0] ?? 0 } },
    );
  }

  /**
   * Draws a text watermark (see `WatermarkOptions`) on `pages` - every page
   * when absent - right away: like `replaceImage`, it changes the document
   * itself, as one undo step, and the previews of those pages are drawn
   * again, so they show it exactly as it comes out (under the content
   * included). Pending edits are kept.
   */
  async addWatermark(options: WatermarkOptions, pages?: PageId[]): Promise<void> {
    const targets = pages ? this.distinctPages(pages) : [...this.order];
    if (targets.length === 0) return;
    if (!options.text.trim()) throw new Error("il testo della filigrana è vuoto");
    const before = this.snapshot();
    this.bytes = await watermark_pdf(this.bytes, { ...options, pages: targets });
    for (const page of targets) {
      for (const cached of [...this.previewCache.keys()]) {
        if (cached.startsWith(`${page}:`)) this.previewCache.delete(cached);
      }
    }
    this.recordSnapshot(
      before,
      targets.length === 1 ? `Filigrana sulla pagina ${targets[0]}` : `Filigrana su ${targets.length} pagine`,
      { type: "watermark", params: { count: targets.length, page: targets[0] as PageId } },
    );
  }

  /**
   * The text of page `id` as it is in the current baseline (pending
   * rotations, deletions and annotations aside): what a reader would copy,
   * with the glyph and box behind every character (fractions of the page as
   * shown). Read on the pool, once per page and baseline.
   */
  async getPageText(id: PageId): Promise<PageText> {
    this.assertValidPage(id);
    let entry = this.textCache.get(id);
    if (entry?.bytes !== this.bytes) {
      const bytes = this.bytes;
      const created = { bytes, text: pageTextOnPool(bytes, id).then(readPageText) };
      created.text.catch(() => {
        if (this.textCache.get(id) === created) this.textCache.delete(id);
      });
      this.textCache.set(id, created);
      entry = created;
    }
    return entry.text;
  }

  /**
   * Every match of `query` in the document, pages in the order shown (pages
   * marked for deletion included: the app greys them), each with its boxes
   * (one per line it spans) and the text around it. `onPage` reports each
   * page as it's read, for a progress bar on a long document; `signal`
   * stops the search between pages (it rejects with an AbortError).
   */
  async searchText(
    query: string,
    options: SearchOptions & { onPage?: (done: number, total: number) => void; signal?: AbortSignal } = {},
  ): Promise<SearchMatch[]> {
    const pages = this.allPageIds();
    const matches: SearchMatch[] = [];
    if (!query.trim()) return matches;
    let done = 0;
    // A few pages at a time: the pool reads them in parallel, and a stop
    // takes effect soon.
    for (let i = 0; i < pages.length; i += 8) {
      options.signal?.throwIfAborted();
      const chunk = pages.slice(i, i + 8);
      const texts = await Promise.all(chunk.map((page) => this.getPageText(page)));
      chunk.forEach((page, index) => matches.push(...findInPage(page, texts[index]!, query, options)));
      done += chunk.length;
      options.onPage?.(done, pages.length);
    }
    return matches;
  }

  // --- Redaction ------------------------------------------------------------

  /** The areas marked to be redacted, not applied yet. */
  redactionMarks(): RedactionMark[] {
    return [...this.redactions.values()];
  }

  /**
   * Marks `rect` of page `id` (fractions of the page as shown, from the
   * top-left corner) to be redacted: pending and undoable, like an
   * annotation, so it can be checked before anything is destroyed. Applied
   * by `applyRedactions`, or by the next commit or export.
   */
  addRedaction(id: PageId, rect: CropRect): number {
    this.assertValidPage(id);
    const clamped = clampRect(rect);
    if (!clamped) throw new Error("area da oscurare vuota o fuori dalla pagina");
    this.pushUndo(`Segna da oscurare (pagina ${id})`, { type: "markRedaction", params: { page: id } });
    const mark = { id: this.nextRedactionId++, page: id, ...clamped };
    this.redactions.set(mark.id, mark);
    return mark.id;
  }

  /**
   * Marks each match of a search (`searchText`) - every box of it, with a
   * little room around - as one undo step. Resolves with how many areas.
   */
  markMatches(matches: { page: PageId; rects: CropRect[] }[], margin = 0.002): number {
    const rects = matches.flatMap((match) =>
      match.rects
        .map((rect) =>
          clampRect({ x: rect.x - margin, y: rect.y - margin, width: rect.width + 2 * margin, height: rect.height + 2 * margin }),
        )
        .filter((rect): rect is CropRect => rect !== null)
        .map((rect) => ({ page: match.page, rect })),
    );
    if (rects.length === 0) return 0;
    for (const { page } of rects) this.assertValidPage(page);
    this.pushUndo(`Segna da oscurare (${rects.length} aree)`, { type: "markRedaction", params: { count: rects.length } });
    for (const { page, rect } of rects) {
      const id = this.nextRedactionId++;
      this.redactions.set(id, { id, page, ...rect });
    }
    return rects.length;
  }

  /** Takes the mark `id` back. One undo step; nothing if there's no such mark. */
  removeRedaction(id: number): void {
    const mark = this.redactions.get(id);
    if (!mark) return;
    this.pushUndo(`Togli il segno da oscurare (pagina ${mark.page})`, { type: "unmarkRedaction", params: { page: mark.page } });
    this.redactions.delete(id);
  }

  /**
   * Redacts every marked area right away: what lies under it is taken out
   * of the file (text, images, paths, annotations) and the area filled.
   * One undo step - the history keeps the file as it was, in memory only.
   * Resolves with what was taken away and what couldn't be done exactly;
   * searching the text again (`searchText`) shows what's left.
   */
  async applyRedactions(options: RedactOptions = {}): Promise<RedactReport | null> {
    if (this.redactions.size === 0) return null;
    const before = this.snapshot();
    const pages = new Set([...this.redactions.values()].map((mark) => mark.page));
    const { bytes, ...report } = await redact_pdf(this.bytes, this.redactionAreas(), options);
    this.bytes = bytes;
    this.redactions.clear();
    for (const page of pages) {
      for (const cached of [...this.previewCache.keys()]) {
        if (cached.startsWith(`${page}:`)) this.previewCache.delete(cached);
      }
      // Made from a photo no more: making it again would bring it back.
      this.photos.delete(page);
    }
    this.baselineImages = null;
    this.baselineMetadata = null;
    this.recordSnapshot(before, pages.size === 1 ? `Oscura (pagina ${[...pages][0]})` : `Oscura (${pages.size} pagine)`, {
      type: "redact",
      params: { count: pages.size, page: [...pages][0] as PageId },
    });
    return report;
  }

  private redactionAreas(): { page: number; x: number; y: number; width: number; height: number }[] {
    return [...this.redactions.values()].map(({ page, x, y, width, height }) => ({ page, x, y, width, height }));
  }

  /**
   * Every page's MediaBox (in points, as shown) and the part of it shown,
   * by page id: what tells a cropped page (`crop` not null) from one shown
   * whole.
   */
  async getPageBoxes(): Promise<Map<PageId, PageBoxes>> {
    const boxes = await page_boxes(this.bytes);
    return new Map(boxes.map((box, index) => [index + 1, box]));
  }

  /**
   * Crops `pages` to `rect` - fractions of each page as it shows now (its
   * visible part, turned by its own `/Rotate` but not by a pending rotation),
   * from the top-left corner - right away, as one undo step, like a
   * watermark: the previews of those pages are drawn again and the pending
   * annotations on them keep their place on the paper. A crop only narrows
   * what shows; `resetCrop` shows the whole page again.
   */
  async cropPages(pages: PageId[], rect: CropRect): Promise<void> {
    const targets = this.distinctPages(pages);
    if (targets.length === 0) return;
    await this.applyCrops(
      targets.map((page) => ({ page, rect })),
      targets.length === 1 ? `Ritaglia la pagina ${targets[0]}` : `Ritaglia ${targets.length} pagine`,
      "crop",
    );
  }

  /**
   * Crops `pages` (every page when absent) to their content: the smallest
   * box around what isn't white, found on the page as drawn (so it works on
   * scans), with `padding` points around it. `uniform`: one box for all of
   * them, the union, so the pages stay one size (a book). Blank pages are
   * left alone. One undo step; resolves with how many pages were cropped.
   */
  async cropToContent(pages?: PageId[], options: CropToContentOptions = {}): Promise<number> {
    const targets = pages ? this.distinctPages(pages) : [...this.order];
    const padding = Math.max(0, options.padding ?? 0);
    const sizes = await page_sizes(this.bytes);
    const found = await Promise.all(targets.map((page) => contentBoundsOnPool(this.bytes, page)));
    const padded = new Map<PageId, CropRect>();
    targets.forEach((page, index) => {
      const bounds = found[index];
      const size = sizes[page - 1];
      if (!bounds || !size) return;
      const dx = padding / size.width;
      const dy = padding / size.height;
      const x = Math.max(0, bounds.x - dx);
      const y = Math.max(0, bounds.y - dy);
      padded.set(page, {
        x,
        y,
        width: Math.min(1, bounds.x + bounds.width + dx) - x,
        height: Math.min(1, bounds.y + bounds.height + dy) - y,
      });
    });
    if (padded.size === 0) return 0;
    let crops = [...padded].map(([page, rect]) => ({ page, rect }));
    if (options.uniform) {
      const rects = [...padded.values()];
      const left = Math.min(...rects.map((r) => r.x));
      const top = Math.min(...rects.map((r) => r.y));
      const right = Math.max(...rects.map((r) => r.x + r.width));
      const bottom = Math.max(...rects.map((r) => r.y + r.height));
      const union = { x: left, y: top, width: right - left, height: bottom - top };
      crops = crops.map(({ page }) => ({ page, rect: union }));
    }
    // Nothing to take away: a page whose content already fills it.
    crops = crops.filter(({ rect }) => rect.x > 1e-4 || rect.y > 1e-4 || rect.width < 1 - 1e-4 || rect.height < 1 - 1e-4);
    if (crops.length === 0) return 0;
    await this.applyCrops(
      crops,
      crops.length === 1 ? `Togli i margini (pagina ${crops[0]!.page})` : `Togli i margini (${crops.length} pagine)`,
      "cropToContent",
    );
    return crops.length;
  }

  /** Shows the whole page again on `pages` (every page when absent) that were cropped. One undo step, or none if none was. */
  async resetCrop(pages?: PageId[]): Promise<void> {
    const targets = pages ? this.distinctPages(pages) : [...this.order];
    const boxes = await this.getPageBoxes();
    const cropped = targets.filter((page) => boxes.get(page)?.crop);
    if (cropped.length === 0) return;
    await this.applyCrops(
      cropped.map((page) => ({ page, rect: null })),
      cropped.length === 1 ? `Pagina ${cropped[0]} intera` : `${cropped.length} pagine intere`,
      "resetCrop",
      boxes,
    );
  }

  /**
   * Writes the crops, moves the pending annotations of those pages into the
   * new frame (fractions of the part shown), and records one step. `boxes`:
   * the pages' boxes before, needed for a reset (read here if absent).
   */
  private async applyCrops(
    crops: { page: PageId; rect: CropRect | null }[],
    label: string,
    type: string,
    boxes?: Map<PageId, PageBoxes>,
  ): Promise<void> {
    const before = this.snapshot();
    const resets = crops.some(({ rect }) => rect === null);
    const previous = resets ? (boxes ?? (await this.getPageBoxes())) : undefined;
    this.bytes = await crop_pages(this.bytes, crops);

    // Old frame → new frame, per page: a crop maps the rect onto [0, 1]; a
    // reset maps [0, 1] back onto where the old crop sat in the whole page.
    const frames = new Map<PageId, { x: number; y: number; width: number; height: number }>();
    for (const { page, rect } of crops) {
      if (rect) {
        frames.set(page, { x: -rect.x / rect.width, y: -rect.y / rect.height, width: 1 / rect.width, height: 1 / rect.height });
      } else {
        const old = previous?.get(page)?.crop;
        if (old) frames.set(page, old);
      }
    }
    for (const [id, annotation] of this.annotationsById) {
      const frame = frames.get(annotation.page);
      if (!frame) continue;
      this.annotationsById.set(id, {
        ...annotation,
        x: frame.x + annotation.x * frame.width,
        y: frame.y + annotation.y * frame.height,
        width: annotation.width * frame.width,
        height: annotation.height === null ? null : annotation.height * frame.height,
      });
    }

    for (const { page } of crops) {
      // Made from a photo no more: making it again would lose the crop.
      this.photos.delete(page);
      for (const cached of [...this.previewCache.keys()]) {
        if (cached.startsWith(`${page}:`)) this.previewCache.delete(cached);
      }
    }
    // Image positions are fractions of the part shown: read them again.
    this.baselineImages = null;
    this.recordSnapshot(before, label, {
      type,
      params: { count: crops.length, page: crops[0]!.page as PageId },
    });
  }

  /**
   * An image (a logo, a stamp: RGBA, as `ImageAsset`) as a watermark on
   * `pages` - every page when absent - right away, like `addWatermark`:
   * one undo step, those pages' previews drawn again. Its transparency is
   * kept; one image object serves every page.
   */
  async addImageWatermark(image: ImageAsset, options: ImageWatermarkOptions, pages?: PageId[]): Promise<void> {
    const targets = pages ? this.distinctPages(pages) : [...this.order];
    if (targets.length === 0) return;
    const before = this.snapshot();
    this.bytes = await watermark_image_pdf(this.bytes, image.pixels, image.width, image.height, {
      ...options,
      pages: targets,
    });
    for (const page of targets) {
      for (const cached of [...this.previewCache.keys()]) {
        if (cached.startsWith(`${page}:`)) this.previewCache.delete(cached);
      }
    }
    this.recordSnapshot(
      before,
      targets.length === 1 ? `Filigrana sulla pagina ${targets[0]}` : `Filigrana su ${targets.length} pagine`,
      { type: "watermark", params: { count: targets.length, page: targets[0] as PageId } },
    );
  }

  /**
   * Page numbers, a header or a footer (see `PageLabelsOptions`) on `pages`
   * - every page shown when absent - right away, like `addWatermark`: one
   * undo step, those pages' previews drawn again. The numbers follow the
   * order the pages are *shown* in, pages marked for deletion left out:
   * `{n}` is a page's place among those labelled (plus `start` - 1),
   * `{total}` how many they are. Reordering afterwards doesn't renumber them.
   */
  async addPageLabels(options: PageLabelsOptions, pages?: PageId[]): Promise<void> {
    const chosen = pages ? new Set(this.distinctPages(pages)) : null;
    const targets = this.order.filter((id) => !this.deletions.has(id) && (!chosen || chosen.has(id)));
    if (targets.length === 0) return;
    if (!options.template.trim()) throw new Error("il testo dei numeri di pagina è vuoto");
    const start = options.start ?? 1;
    const total = targets.length + start - 1;
    const items = targets
      .map((page, index) => ({
        page,
        text: options.template.split("{n}").join(String(index + start)).split("{total}").join(String(total)),
      }))
      .slice(options.skipFirst ? 1 : 0);
    if (items.length === 0) return;
    const { template: _template, start: _start, skipFirst: _skip, ...style } = options;
    const before = this.snapshot();
    this.bytes = await page_labels_pdf(this.bytes, { ...style, items });
    for (const { page } of items) {
      for (const cached of [...this.previewCache.keys()]) {
        if (cached.startsWith(`${page}:`)) this.previewCache.delete(cached);
      }
    }
    this.recordSnapshot(
      before,
      items.length === 1 ? `Numero di pagina sulla pagina ${items[0]!.page}` : `Numeri di pagina su ${items.length} pagine`,
      { type: "pageLabels", params: { count: items.length, page: items[0]!.page } },
    );
  }

  /**
   * Inserts an empty page at `at` in the display order (default: at the
   * end), the size of the page shown just before it (the first page, when
   * it goes in front) - turned, if that page is. One undo step. Returns its id.
   */
  async insertBlankPage(at?: number): Promise<PageId> {
    const index = Math.max(0, Math.min(at ?? this.order.length, this.order.length));
    const neighbour = this.order[index - 1] ?? this.order[0];
    let width = 595.28;
    let height = 841.89;
    if (neighbour !== undefined) {
      const size = (await page_sizes(this.bytes))[neighbour - 1];
      if (size) ({ width, height } = size);
      if ((this.rotations.get(neighbour) ?? 0) % 180 !== 0) [width, height] = [height, width];
    }
    const [id] = await this.insertPages(
      await blank_page_pdf(width, height),
      index,
      `Inserisci pagina bianca in posizione ${index + 1}`,
      { type: "blankPage", params: { position: index + 1 } },
    );
    return id as PageId;
  }

  /**
   * Moves and resizes the image drawn at `placement` (an id from
   * `getImages`) to `box`, in the frame of its placement (fractions of the
   * page as shown), and turns it by `rotation` degrees clockwise about the
   * box's centre. Right away, like `replaceImage`: one undo step, the
   * page's preview drawn again. The placement keeps its id, so a pending
   * removal still holds. Refused for an image in a Form other pages draw
   * too (`sharedPages`): it would move on all of them.
   */
  async moveImage(placement: string, box: ImageBox, rotation = 0): Promise<void> {
    const found = (await this.getImages()).placements.find((p) => p.id === placement);
    if (!found) throw new Error(`nessuna immagine disegnata in ${placement}`);
    if (found.sharedPages.length > 0) {
      throw new Error("l'immagine è in una parte comune ad altre pagine: spostarla la sposterebbe anche lì");
    }
    const before = this.snapshot();
    this.bytes = await move_images(this.bytes, [{ id: placement, ...box, rotation }]);
    this.baselineImages = null;
    for (const cached of [...this.previewCache.keys()]) {
      if (cached.startsWith(`${found.page}:`)) this.previewCache.delete(cached);
    }
    const resized = Math.abs(box.width - found.width) > 1e-6 || Math.abs(box.height - found.height) > 1e-6;
    const moved = Math.abs(box.x - found.x) > 1e-6 || Math.abs(box.y - found.y) > 1e-6;
    const [verb, type] =
      rotation !== 0 && !resized && !moved
        ? ["Ruota", "rotateImage"]
        : resized
          ? ["Ridimensiona", "resizeImage"]
          : ["Sposta", "moveImage"];
    this.recordSnapshot(before, `${verb} immagine (pagina ${found.page})`, { type, params: { page: found.page } });
  }

  /** "Rimuovi immagine (pagina 3)", "Rimuovi 2 immagini da 12 pagine"... */
  /** `removalLabel` as data: how many draws, on how many pages, and the page when it's one. */
  private removalAction(type: string, ids: string[]): HistoryAction {
    const wanted = new Set(ids);
    const pages = [
      ...new Set((this.baselineImages?.placements ?? []).filter((p) => wanted.has(p.id)).map((p) => p.page)),
    ];
    return { type, params: { count: ids.length, pages: pages.length, page: pages[0] ?? 0 } };
  }

  private removalLabel(verb: string, ids: string[]): string {
    const wanted = new Set(ids);
    const pages = new Set(
      (this.baselineImages?.placements ?? []).filter((p) => wanted.has(p.id)).map((p) => p.page),
    );
    const what = ids.length === 1 ? "immagine" : `${ids.length} immagini`;
    if (pages.size === 1) return `${verb} ${what} (pagina ${[...pages][0]})`;
    if (pages.size > 1) return `${verb} ${what} da ${pages.size} pagine`;
    return `${verb} ${what}`;
  }

  /**
   * An image of the baseline as a file of its own: the JPEG as stored when
   * it can be, otherwise a PNG. `maxSize` caps the longer side, for
   * thumbnails.
   */
  async extractImage(key: string, maxSize?: number): Promise<ExtractedImage> {
    return extract_image(this.bytes, key, maxSize);
  }

  /**
   * The pending removals' ids as they'll be in `next` - the same pages, with
   * more appended, after `merge_pdfs` renumbered every object. A page's own
   * draws keep their id; a Form's draw is found again by its page and its
   * place among that page's draws, which merging doesn't change.
   */
  private async remapRemovals(next: Uint8Array): Promise<string[]> {
    const before = (await this.getImages()).placements;
    const after = (await list_images(next)).placements;
    const byPage = (placements: PdfImages["placements"]) => {
      const pages = new Map<PageId, string[]>();
      for (const p of placements) pages.set(p.page, [...(pages.get(p.page) ?? []), p.id]);
      return pages;
    };
    const oldPages = byPage(before);
    const newPages = byPage(after);
    const remapped = new Set<string>();
    for (const id of this.removedImages) {
      for (const [page, ids] of oldPages) {
        const index = ids.indexOf(id);
        const moved = index === -1 ? undefined : newPages.get(page)?.[index];
        if (moved) {
          remapped.add(moved);
          break;
        }
      }
    }
    return [...remapped];
  }

  private async annotatedBaseline(base: Uint8Array, pages?: Set<PageId>): Promise<Uint8Array> {
    const annotations = [...this.annotationsById.values()].filter(
      (annotation) => !pages || pages.has(annotation.page),
    );
    if (annotations.length === 0) return base;

    // Each asset once, however many annotations use it.
    const used = [...new Set(annotations.flatMap((annotation) => (annotation.asset === null ? [] : [annotation.asset])))];
    const index = new Map(used.map((asset, position) => [asset, position]));
    const images = used.map((asset) => this.assets.get(asset) as ImageAsset);
    return annotate_pdf(
      base,
      images.map((image) => image.pixels),
      images.map(({ width, height }) => ({ width, height })),
      annotations.map(({ page, x, y, width, rotation, height, asset, text }) => ({
        page,
        x,
        y,
        width,
        rotation,
        ...(height === null ? {} : { height }),
        ...(text ? { kind: "text" as const, ...text } : { kind: "image" as const, asset: index.get(asset as AssetId) as number }),
      })),
    );
  }

  /**
   * The metadata as it would be after a commit: what the baseline holds, with
   * any pending edits laid over it (a field pending as `null` is reported as
   * absent, since that's what committing it would do).
   *
   * Async and lazy on purpose. `open()` deliberately makes only the one cheap
   * `page_count` call and never renders anything eagerly; reading /Info up
   * front would spend a second wasm round-trip per document on something most
   * sessions never look at. The baseline read is cached afterwards, and that
   * cache is invalidated exactly where `previewCache` is - both depend only
   * on the baseline bytes.
   */
  async getMetadata(): Promise<PdfMetadata> {
    const baseline = await this.ensureBaselineMetadata();

    const metadata: PdfMetadata = { ...baseline };
    for (const [field, value] of this.pendingMetadata) {
      if (value === null) delete metadata[field];
      else metadata[field] = value;
    }
    return metadata;
  }

  /** Which metadata fields currently carry an uncommitted edit - for a UI that wants to mark them. */
  pendingMetadataFields(): Set<MetadataField> {
    return new Set(this.pendingMetadata.keys());
  }

  /** Reads the baseline's /Info once and caches it; every later call is free until the baseline changes. */
  // --- Outline ---------------------------------------------------------------

  /** Reads the baseline's outline once; every later call is free until the baseline changes. */
  private async ensureBaselineOutline(): Promise<OutlineEntry[]> {
    if (!this.baselineOutline) this.baselineOutline = await read_outline(this.bytes);
    return this.baselineOutline;
  }

  /**
   * The document's outline (bookmarks), in reading order, each entry's
   * `page` a page id of this document (absent when it points elsewhere).
   * Read the first time it's asked for. Kept through page edits: applying
   * them, exporting pages and inserting some write it back where the
   * operations underneath would lose it.
   */
  async getOutline(): Promise<OutlineEntry[]> {
    return (await this.currentOutline()).map((entry) => ({ ...entry }));
  }

  /** The outline as edited, or as in the file. */
  private async currentOutline(): Promise<OutlineEntry[]> {
    return this.pendingOutline ?? (await this.ensureBaselineOutline());
  }

  /**
   * One undoable outline edit: `edit` gets the current outline and returns
   * the new one with how the history should call the step, or null when
   * there's nothing to do (no step then). Returns whether it did something.
   */
  private async editOutline(
    edit: (entries: OutlineEntry[]) => { entries: OutlineEntry[]; label: string; action: HistoryAction } | null,
  ): Promise<boolean> {
    const result = edit(await this.currentOutline());
    if (!result) return false;
    this.pushUndo(result.label, result.action);
    this.pendingOutline = result.entries;
    return true;
  }

  /**
   * Adds an outline entry pointing at `page`, placed after the branch of
   * the entry for the nearest page before it (at its level), or first.
   * Returns its index. A pending edit like the others: undoable, written by
   * `commit()`/`exportBytes()`.
   */
  async addOutlineEntry(title: string, page: PageId): Promise<number> {
    this.assertValidPage(page);
    const name = title.trim();
    if (!name) throw new Error("la voce dell'indice ha bisogno di un titolo");
    let index = 0;
    await this.editOutline((entries) => {
      const place = placeForPage(entries, page, this.order);
      index = place.index;
      const entry: OutlineEntry = { title: name, level: place.level, page, open: true };
      return {
        entries: [...entries.slice(0, index), entry, ...entries.slice(index)],
        label: `Aggiungi «${name}» all’indice`,
        action: { type: "outlineAdd", params: { title: name, page } },
      };
    });
    return index;
  }

  /** Renames the outline entry at `index` (in `getOutline()`). */
  async renameOutlineEntry(index: number, title: string): Promise<void> {
    const name = title.trim();
    if (!name) throw new Error("la voce dell'indice ha bisogno di un titolo");
    await this.editOutline((entries) => {
      const old = entries[index]?.title;
      if (old === name) return null;
      return {
        entries: renameEntry(entries, index, name),
        label: `Rinomina «${old}» in «${name}» nell’indice`,
        action: { type: "outlineRename", params: { from: old ?? "", title: name } },
      };
    });
  }

  /** Removes the outline entry at `index`, with the entries under it. */
  async removeOutlineEntry(index: number): Promise<void> {
    await this.editOutline((entries) => {
      const removed = removeEntry(entries, index);
      const title = entries[index]!.title;
      const count = entries.length - removed.length;
      return {
        entries: removed,
        label: `Elimina «${title}» dall’indice` + (count > 1 ? ` (${count} voci)` : ""),
        action: { type: "outlineRemove", params: { title, count } },
      };
    });
  }

  /**
   * Moves the outline entry at `index`, with the entries under it, before
   * its previous (`by` -1) or after its next (`by` 1) sibling. Returns its
   * index now, or null when it can't move that way.
   */
  async moveOutlineEntry(index: number, by: -1 | 1): Promise<number | null> {
    return this.moveInOutline(index, (entries) => moveEntry(entries, index, by), (title) => ({
      label: `Sposta «${title}» ${by < 0 ? "su" : "giù"} nell’indice`,
      action: { type: "outlineMove", params: { title, by } },
    }));
  }

  /** One level deeper: the entry at `index` goes under its previous sibling. Returns its index, or null when it has none. */
  async indentOutlineEntry(index: number): Promise<number | null> {
    return this.moveInOutline(index, (entries) => indentEntry(entries, index), (title) => ({
      label: `Rientra «${title}» nell’indice`,
      action: { type: "outlineIndent", params: { title } },
    }));
  }

  /** One level up: the entry at `index` becomes its parent's next sibling. Returns its index now, or null at the top level. */
  async outdentOutlineEntry(index: number): Promise<number | null> {
    return this.moveInOutline(index, (entries) => outdentEntry(entries, index), (title) => ({
      label: `Riduci il rientro di «${title}» nell’indice`,
      action: { type: "outlineOutdent", params: { title } },
    }));
  }

  private async moveInOutline(
    index: number,
    move: (entries: OutlineEntry[]) => Moved | null,
    describe: (title: string) => { label: string; action: HistoryAction },
  ): Promise<number | null> {
    let landed: number | null = null;
    await this.editOutline((entries) => {
      const moved = move(entries);
      if (!moved) return null;
      landed = moved.index;
      return { entries: moved.entries, ...describe(entries[index]!.title) };
    });
    return landed;
  }

  /**
   * Opens or closes the branch of the outline entry at `index`: how readers
   * show it when the file opens. Not an edit of its own - no history step,
   * nothing pending - but kept, and written into the file with the next
   * commit, so "Applica modifiche" doesn't close what was opened.
   */
  async setOutlineOpen(index: number, open: boolean): Promise<void> {
    const entries = await this.currentOutline();
    const entry = entries[index];
    if (!entry || entry.open === open) return;
    // Changed where it is: in the pending outline if there is one, or in the
    // baseline's own (snapshots share it, so undo doesn't close it again).
    entries[index] = { ...entry, open };
    this.outlineOpenChanged = true;
  }

  /**
   * The outline as the document looks now: pages numbered by their place
   * among the pages not marked for deletion, entries for those dropped
   * (their children move up a level). What `exportBytes()` would write.
   */
  async getOutlineAsShown(): Promise<OutlineEntry[]> {
    const shown = this.allPageIds().filter((id) => !this.deletions.has(id));
    return remapOutline(await this.currentOutline(), new Map(shown.map((id, index) => [id, index + 1])));
  }

  private async ensureBaselineMetadata(): Promise<PdfMetadata> {
    if (!this.baselineMetadata) {
      this.baselineMetadata = (await read_metadata(this.bytes)) as PdfMetadata;
    }
    return this.baselineMetadata;
  }

  /**
   * Queues a metadata edit. Nothing is sent to wasm until `commit()`/
   * `exportBytes()`, like every other page-level edit - which is also what
   * puts it in the undo history for free.
   *
   * Three-state per field: a field left out of `patch` is untouched, a string
   * sets it, `null` deletes the key.
   *
   * Async where `rotatePage`/`deletePage` are sync, for a real reason:
   * deciding whether an edit changes anything at all means knowing what the
   * document already says, and that lives in the PDF. It reads the baseline
   * itself rather than making callers remember to call `getMetadata()` first
   * - after a `commit()` the cached baseline is gone, and that requirement
   * would be a trap.
   */
  async setMetadata(patch: MetadataPatch): Promise<void> {
    const baseline = await this.ensureBaselineMetadata();
    const changed: MetadataField[] = [];
    // Compare against the *effective* value, so re-typing what's already
    // there - or clearing a field that was already absent - isn't an edit.
    for (const field of METADATA_FIELDS) {
      if (!(field in patch)) continue;
      const next = patch[field] ?? null;
      const current = this.pendingMetadata.has(field)
        ? (this.pendingMetadata.get(field) as string | null)
        : (baseline[field] ?? null);
      if (next !== current) changed.push(field);
    }

    if (changed.length === 0) return;

    this.pushUndo(`Modifica metadati (${changed.map((field) => METADATA_LABELS[field]).join(", ")})`, {
      type: "metadata",
      params: { fields: changed.join(",") },
    });

    for (const field of changed) {
      const next = patch[field] ?? null;
      // An edit that puts a field back to its baseline value is not a
      // pending change any more - drop it rather than writing a redundant
      // key at commit time.
      if ((baseline[field] ?? null) === next) this.pendingMetadata.delete(field);
      else this.pendingMetadata.set(field, next);
    }
  }

  /**
   * Renders `id` as it is in the current baseline (pending edits are not
   * applied - see `PagePreview`'s metadata instead). Cached by (id, scale):
   * calling this again for the same page/scale on an unchanged baseline
   * returns instantly, no wasm call.
   */
  async getPreview(id: PageId, scale = 0.4): Promise<PagePreview> {
    this.assertValidPage(id);
    const key = cacheKey(id, scale);
    let png = this.previewCache.get(key);
    if (!png) {
      png = await renderPageOnPool(this.bytes, id, scale);
      this.previewCache.set(key, png);
    }
    return { ...this.pageInfo(id), png };
  }

  /**
   * Renders `id`, as it is in the current baseline, to an ImageBitmap ready
   * to draw - for a page shown big, where a PNG would cost about as much to
   * encode and decode as the page to draw. Kept for the last few pages and
   * scales asked for (six), so going back to one is instant; the bitmap
   * belongs to that cache, which closes it when it lets it go: draw it at
   * once (`drawImage`), and don't close it yourself.
   */
  async getPageImage(id: PageId, scale = 1): Promise<PageImage> {
    this.assertValidPage(id);
    const key = cacheKey(id, scale);
    let entry = this.imageCache.get(key);
    if (entry?.bytes !== this.bytes) {
      if (entry) this.dropImage(key);
      const created: { bytes: Uint8Array; image: Promise<ImageBitmap>; size?: number } = {
        bytes: this.bytes,
        image: renderPageBitmapOnPool(this.bytes, id, scale),
      };
      created.image.then(
        (bitmap) => (created.size = bitmap.width * bitmap.height * 4),
        () => {},
      );
      created.image.catch(() => {
        if (this.imageCache.get(key) === created) this.imageCache.delete(key);
      });
      entry = created;
    } else {
      this.imageCache.delete(key);
    }
    this.imageCache.set(key, entry);
    for (const [cached, other] of [...this.imageCache]) {
      if (other.bytes !== this.bytes || this.imageCache.size > IMAGE_CACHE_SIZE) this.dropImage(cached);
    }
    const bitmap = await entry.image;
    return { ...this.pageInfo(id), bitmap, width: bitmap.width, height: bitmap.height };
  }

  private dropImage(key: string): void {
    const entry = this.imageCache.get(key);
    this.imageCache.delete(key);
    entry?.image.then(
      (bitmap) => bitmap.close(),
      () => {},
    );
  }

  /**
   * Renders every page (or just `options.range`, for a window of a large
   * document), reusing cached PNGs and only fetching the ones actually
   * missing - e.g. after a `rotatePage`/`deletePage` (which never invalidate
   * the cache, see above) a second call renders nothing new. Spreads
   * whatever *is* missing across the worker pool, which holds the document
   * (see preview-worker-pool.ts) so pages after the first don't resend it.
   * `options.onProgress`, if given, fires after each page finishes (in
   * whichever order the workers complete them, not necessarily page order).
   */
  async getPreviews(scale = 0.4, options: GetPreviewsOptions = {}): Promise<PagePreview[]> {
    const ids = options.range ? this.pageIdsInRange(options.range) : this.allPageIds();
    const indexOf = new Map(ids.map((id, index) => [id, index]));
    const previews = new Array<PagePreview>(ids.length);
    const missing: PageId[] = [];

    let done = 0;
    const total = ids.length;
    const reportProgress = () => options.onProgress?.(done, total);

    for (const id of ids) {
      const cached = this.previewCache.get(cacheKey(id, scale));
      if (cached) {
        const preview = { ...this.pageInfo(id), png: cached };
        previews[indexOf.get(id) as number] = preview;
        options.onPreview?.(preview);
        done += 1;
        reportProgress();
      } else {
        missing.push(id);
      }
    }

    if (missing.length === 0) return previews;

    const store = (page: number, png: Uint8Array) => {
      this.previewCache.set(cacheKey(page, scale), png);
      const preview = { ...this.pageInfo(page), png };
      previews[indexOf.get(page) as number] = preview;
      options.onPreview?.(preview);
      done += 1;
      reportProgress();
    };

    // Always on the pool, even for a page or two: its workers hold the
    // document, so a render doesn't send the whole file again.
    await renderPagesInParallel(this.bytes, missing, scale, store);

    return previews;
  }

  /**
   * @internal Used only by `PdfEditor.mergeDocuments()` to transplant already
   * -rendered previews from a source document into the merged result, so a
   * page that's pixel-identical to one already shown doesn't get re-rendered
   * just because it now lives at a different page number in a new document.
   * Not part of the public API - deliberately not a generic/global cache
   * (see docs/development.md for why), just this one targeted transfer.
   */
  cachedEntriesForPage(id: PageId): [scale: number, png: Uint8Array][] {
    const prefix = `${id}:`;
    const entries: [number, Uint8Array][] = [];
    for (const [key, png] of this.previewCache) {
      if (key.startsWith(prefix)) entries.push([Number(key.slice(prefix.length)), png]);
    }
    return entries;
  }

  /** @internal See `cachedEntriesForPage`. */
  primeCache(id: PageId, scale: number, png: Uint8Array): void {
    this.previewCache.set(cacheKey(id, scale), png);
  }

  /** Applies pending rotations/deletions, replacing this document's baseline and clearing pending state. */
  async commit(): Promise<void> {
    if (!this.hasPendingChanges()) return;
    const before = this.snapshot();
    const wasSaved = !this.hasUnsavedChanges();
    // A photo page keeps its photo through the commit only if it comes out
    // as its photo alone: rotations, annotations and removals get written
    // into the page, and making it again from the JPEG would lose them.
    const changed = new Set([
      ...this.pagesWithAnnotations(),
      ...this.pagesWithImageRemovals(),
      ...this.pagesWithFieldEdits(),
      ...this.rotations.keys(),
    ]);
    const photos = new Map<PageId, PhotoSource>();
    this.allPageIds()
      .filter((id) => !this.deletions.has(id))
      .forEach((id, index) => {
        const photo = this.photos.get(id);
        if (photo && !changed.has(id)) photos.set(index + 1, photo);
      });
    this.bytes = await this.computeCommittedBytes();
    this.photos.clear();
    for (const [page, photo] of photos) this.photos.set(page, photo);
    this.replacedFrom.clear();
    this.pageCount = this.order.length - this.deletions.size;
    this.appliedPageCount = this.pageCount;
    this.rotations.clear();
    this.deletions.clear();
    this.pendingMetadata.clear();
    this.pendingFieldValues.clear();
    this.annotationsById.clear();
    this.removedImages.clear();
    this.redactions.clear();
    this.previewCache.clear();
    this.baselineMetadata = null;
    this.baselineImages = null;
    this.baselineOutline = null;
    this.pendingOutline = null;
    this.outlineOpenChanged = false;
    if (this.restrictionsDropped) this.restrictionsDropApplied = true;
    this.order = identityOrder(this.pageCount);
    // Recorded only once the wasm work has succeeded, so a failed commit
    // leaves no phantom history step. `pushUndo()` would snapshot the
    // *new* state, hence the pre-computed `before`.
    this.recordSnapshot(before, `Applica modifiche (${this.pageCount} pagine)`, {
      type: "commit",
      params: { pages: this.pageCount },
    });
    // Applying writes into the baseline what `exportBytes()` already wrote:
    // a saved state stays saved.
    if (wasSaved) this.savedRevisions.add(this.revision);
  }

  /** Same computation as `commit()`, without mutating this document - a preview of the final result. */
  async exportBytes(): Promise<Uint8Array> {
    // Without pending edits the baseline may still have been changed in
    // place (a watermark, an image moved, pages inserted): written
    // unencrypted, it gets its restrictions back here.
    return this.hasPendingChanges() ? this.computeCommittedBytes() : this.finished(this.bytes);
  }

  /**
   * Immediate, whole-document operation - no pending state, nothing to
   * preview. `permissions`: what the user password allows (see
   * `PdfPermissions`; each one left out is allowed).
   */
  async encrypt(ownerPassword: string, userPassword: string, permissions?: Partial<PdfPermissions>): Promise<void> {
    const before = this.snapshot();
    this.bytes = await encrypt_pdf(this.bytes, ownerPassword, userPassword, { permissions });
    this.previewCache.clear();
    this.baselineMetadata = null;
    this.baselineImages = null;
    this.baselineOutline = null;
    this.pendingOutline = null;
    this.removedImages.clear();
    this.photos.clear();
    this.recordSnapshot(before, "Cifra documento", { type: "encrypt", params: {} });
  }

  /** Immediate, whole-document operation - no pending state, nothing to preview. */
  async decrypt(password: string): Promise<void> {
    const before = this.snapshot();
    this.bytes = await decrypt_pdf(this.bytes, password);
    this.pageCount = await page_count(this.bytes);
    this.appliedPageCount = this.pageCount;
    this.replacedFrom.clear();
    this.previewCache.clear();
    this.baselineMetadata = null;
    this.baselineImages = null;
    this.baselineOutline = null;
    this.pendingOutline = null;
    this.removedImages.clear();
    this.photos.clear();
    this.order = identityOrder(this.pageCount);
    this.recordSnapshot(before, "Decifra documento", { type: "decrypt", params: {} });
  }

  private async computeCommittedBytes(): Promise<Uint8Array> {
    const survivingIds = this.allPageIds().filter((id) => !this.deletions.has(id));
    if (survivingIds.length === 0) {
      throw new EmptyDocumentError();
    }

    // Annotations first, on the baseline their page ids and coordinates
    // refer to; the page-level steps below then carry them along.
    let bytes = await this.editedBaseline();

    // Skip compose_pdf entirely if nothing actually changed the page
    // sequence - no deletions *and* no reordering: the surviving ids run 1,
    // 2, 3... in order *and* are all of the baseline's pages. Without the
    // count, deleting only the last pages (or a photo page replaced at the
    // end) left them in the file: 1, 2, 3 of 5 still "runs in order".
    const baselinePages = await page_count(this.bytes);
    const isUnchangedOrder =
      survivingIds.length === baselinePages && survivingIds.every((id, index) => id === index + 1);
    if (!isUnchangedOrder) {
      const layout = survivingIds.map((id) => ({ source: 0, page: id }));
      bytes = await compose_pdf([bytes], layout);
      // compose_pdf leaves the outline behind: written back, following the pages.
      const outline = remapOutline(
        await this.currentOutline(),
        new Map(survivingIds.map((id, index) => [id, index + 1])),
      );
      if (outline.length > 0) bytes = await write_outline(bytes, outline);
    } else if (this.pendingOutline !== null || this.outlineOpenChanged) {
      // The same pages in the same places: the outline as edited, or with
      // its branches opened and closed, goes in as it is.
      bytes = await write_outline(bytes, await this.currentOutline());
    }

    // Rotations are keyed by the *new* position, not the original id: deleting
    // a page shifts every later surviving page's number down.
    const rotations: PendingRotation[] = [];
    survivingIds.forEach((id, index) => {
      const degrees = this.rotations.get(id) ?? 0;
      if (degrees !== 0) rotations.push({ page: index + 1, degrees });
    });

    if (rotations.length > 0) {
      bytes = await rotate_pages(bytes, rotations);
    }

    // Metadata goes last: it has to be written into the document that
    // actually ships, and it never interacts with the page-level steps above
    // (/Info lives in the trailer).
    //
    // `compose_pdf` builds a brand new document and only carries /Root over,
    // so a plain delete or reorder would otherwise silently drop the
    // document's title and author. When the page sequence changed, the whole
    // baseline is re-written on top of the pending edits, not just the edits.
    const rewritesDocument = !isUnchangedOrder;
    if (this.pendingMetadata.size > 0 || rewritesDocument) {
      const patch: Record<string, string | null> = {};
      if (rewritesDocument) {
        const baseline = this.baselineMetadata ?? ((await read_metadata(this.bytes)) as PdfMetadata);
        this.baselineMetadata = baseline;
        for (const field of METADATA_FIELDS) {
          const value = baseline[field];
          if (value !== undefined) patch[field] = value;
        }
      }
      for (const [field, value] of this.pendingMetadata) patch[field] = value;

      if (Object.keys(patch).length > 0) bytes = await write_metadata(bytes, patch);
    }

    return this.finished(bytes);
  }

  private pageInfo(id: PageId): PageInfo {
    return {
      id,
      pendingRotation: this.rotations.get(id) ?? 0,
      markedForDeletion: this.deletions.has(id),
      originalNumber: this.originalNumber(id),
    };
  }

  /** See `PageInfo.originalNumber`. */
  private originalNumber(id: PageId): PageId | null {
    let page = id;
    for (let hops = 0; this.replacedFrom.has(page) && hops < 1000; hops++) page = this.replacedFrom.get(page)!;
    return page <= this.appliedPageCount ? page : null;
  }

  private allPageIds(): PageId[] {
    return [...this.order];
  }

  /** `range` is a 1-indexed, inclusive window over the current *display order* (positions, not original page ids). */
  private pageIdsInRange(range: PageRange): PageId[] {
    this.assertValidPage(range.start);
    this.assertValidPage(range.end);
    if (range.start > range.end) {
      throw new Error(`range non valido: start (${range.start}) è maggiore di end (${range.end})`);
    }
    return this.order.slice(range.start - 1, range.end);
  }

  /** Validates every id and drops repeats, keeping the first occurrence's place. */
  private distinctPages(ids: PageId[]): PageId[] {
    ids.forEach((id) => this.assertValidPage(id));
    return [...new Set(ids)];
  }

  private assertValidPage(id: PageId): void {
    if (!Number.isInteger(id) || id < 1 || id > this.pageCount) {
      throw new Error(`pagina ${id} inesistente (il documento ne ha ${this.pageCount})`);
    }
  }
}

/** A rect kept within the page (fractions), or null when nothing of it is on it. */
function clampRect(rect: CropRect): CropRect | null {
  const x0 = Math.max(0, rect.x);
  const y0 = Math.max(0, rect.y);
  const x1 = Math.min(1, rect.x + rect.width);
  const y1 = Math.min(1, rect.y + rect.height);
  if (![x0, y0, x1, y1].every(Number.isFinite) || x1 - x0 <= 0 || y1 - y0 <= 0) return null;
  return { x: x0, y: y0, width: x1 - x0, height: y1 - y0 };
}
