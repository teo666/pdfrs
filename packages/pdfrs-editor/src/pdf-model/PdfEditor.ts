import {
  compress_images,
  decrypt_pdf,
  encrypt_pdf,
  merge_pdfs,
  optimize_pdf,
  read_permissions,
  restore_encryption,
  split_pdf,
  write_outline,
} from "../worker/pdfrs-worker-client";
import { PdfDocument, type DocumentMemory } from "./PdfDocument";
import { engineMemory, releaseEngineMemory } from "../worker/engine-memory";

/** What the editor holds in memory, in bytes (see `PdfEditor.memoryUsage`): its documents' parts, and the engine's workers. */
export interface EditorMemory extends DocumentMemory {
  /** The wasm memory of the engine's workers. */
  engine: number;
  /** How many workers are running. */
  workers: number;
}
import type {
  CompressionLevel,
  CompressResult,
  DocumentId,
  ImagePageOptions,
  LightenOptions,
  LightenResult,
  OutlineEntry,
  PageId,
  ProtectOptions,
} from "./types";

/**
 * Manages a collection of `PdfDocument`s and the operations that span more
 * than one of them (merge, split) - operations that don't belong inside a
 * single document's identity, since they inherently consume or produce
 * several documents at once.
 */
export class PdfEditor {
  private readonly documents = new Map<DocumentId, PdfDocument>();
  private nextId = 1;

  async addDocument(bytes: Uint8Array): Promise<DocumentId> {
    return this.register(await PdfDocument.open(bytes));
  }

  /** Converts a JPEG to a one-page document and registers it - from here on it's just another managed document, mergeable with any other. */
  async addImage(bytes: Uint8Array, options: ImagePageOptions = {}): Promise<DocumentId> {
    return this.register(await PdfDocument.fromImage(bytes, options));
  }

  private register(doc: PdfDocument): DocumentId {
    const id = this.nextId++;
    this.documents.set(id, doc);
    return id;
  }

  /**
   * What every open document holds in memory (see `PdfDocument
   * .memoryUsage`), added up with a buffer shared between documents counted
   * once, and the engine's workers (`engineMemory`).
   */
  memoryUsage(): EditorMemory {
    const seen = new Set<object>();
    const total: EditorMemory = { document: 0, history: 0, previews: 0, pageImages: 0, images: 0, engine: 0, workers: 0 };
    for (const doc of this.documents.values()) {
      const usage = doc.memoryUsage(seen);
      total.document += usage.document;
      total.history += usage.history;
      total.previews += usage.previews;
      total.pageImages += usage.pageImages;
      total.images += usage.images;
    }
    const engine = engineMemory();
    total.engine = engine.wasmBytes;
    total.workers = engine.workers;
    return total;
  }

  /**
   * Gives back what can be had again: every document's undo history and
   * pages shown big (`PdfDocument.releaseMemory`), and the idle workers'
   * memory (`releaseEngineMemory`). Returns how many bytes that was.
   */
  releaseMemory(): number {
    let freed = 0;
    for (const doc of this.documents.values()) freed += doc.releaseMemory();
    return freed + releaseEngineMemory();
  }

  getDocument(id: DocumentId): PdfDocument {
    const doc = this.documents.get(id);
    if (!doc) throw new Error(`nessun documento con id ${id}`);
    return doc;
  }

  removeDocument(id: DocumentId): void {
    this.documents.delete(id);
  }

  listDocuments(): { id: DocumentId; pageCount: number }[] {
    return Array.from(this.documents.entries()).map(([id, doc]) => ({ id, pageCount: doc.getPageCount() }));
  }

  /**
   * Concatenates the given documents' pages, in order, into a new managed
   * document. Uses each source document's last *committed* baseline
   * (`getBytes()`) - commit pending rotations/deletions on a source first if
   * they should be reflected in the merge.
   *
   * Carries over already-rendered previews from the sources into the new
   * document's cache: `merge_pdfs` places source N's pages 1..count right
   * after source N-1's, in order, so which final page number corresponds to
   * which (source, original page) is known here without asking anything -
   * a page that was already previewed doesn't need rendering again just
   * because it now lives in a different document.
   */
  async mergeDocuments(
    ids: DocumentId[],
    options: { applyPending?: boolean; titles?: string[] } = {},
  ): Promise<DocumentId> {
    const sources = ids.map((id) => this.getDocument(id));
    if (options.applyPending) return this.mergeAsShown(sources, options.titles);

    let merged = await merge_pdfs(sources.map((doc) => doc.getBytes()));
    merged = await withBranches(
      merged,
      await Promise.all(
        sources.map(async (doc) => ({ pages: doc.getPageCount(), outline: await doc.getOutline() })),
      ),
      options.titles,
    );
    const mergedId = await this.addDocument(merged);
    const mergedDoc = this.getDocument(mergedId);

    let offset = 0;
    for (const source of sources) {
      for (let page = 1; page <= source.getPageCount(); page++) {
        for (const [scale, png] of source.cachedEntriesForPage(page)) {
          mergedDoc.primeCache(offset + page, scale, png);
        }
        const photo = source.photoSource(page);
        if (photo) mergedDoc.adoptPhoto(offset + page, photo);
      }
      offset += source.getPageCount();
    }

    return mergedId;
  }

  /**
   * `mergeDocuments` with `applyPending`: each source as it currently looks
   * (`exportBytes()`: order, rotations and deletions applied). Previews carry
   * over for the pages that come out unchanged - same picture, no rotation.
   */
  private async mergeAsShown(sources: PdfDocument[], titles?: string[]): Promise<DocumentId> {
    let merged = await merge_pdfs(await Promise.all(sources.map((doc) => doc.exportBytes())));
    merged = await withBranches(
      merged,
      await Promise.all(
        sources.map(async (doc) => ({
          pages: doc.pages().filter((page) => !page.markedForDeletion).length,
          outline: await doc.getOutlineAsShown(),
        })),
      ),
      titles,
    );
    const mergedId = await this.addDocument(merged);
    const mergedDoc = this.getDocument(mergedId);

    let position = 0;
    for (const source of sources) {
      const changed = changedPages(source);
      for (const page of source.pages()) {
        if (page.markedForDeletion) continue;
        position += 1;
        if (changed.has(page.id)) continue;
        for (const [scale, png] of source.cachedEntriesForPage(page.id)) {
          mergedDoc.primeCache(position, scale, png);
        }
        // A photo page that comes out as its photo alone can still change page there.
        const photo = source.photoSource(page.id);
        if (photo) mergedDoc.adoptPhoto(position, photo);
      }
    }

    return mergedId;
  }

  /**
   * Copies pages from one document into another (see
   * `PdfDocument.insertPages`), as they look in the source: in the order
   * given, pending rotations applied. With `move`, they're then marked for
   * deletion in the source - an ordinary pending edit there, undoable on its
   * own. Previews of unrotated pages travel along.
   */
  async transferPages(
    fromId: DocumentId,
    pageIds: PageId[],
    toId: DocumentId,
    options: { at?: number; move?: boolean } = {},
  ): Promise<PageId[]> {
    if (fromId === toId) throw new Error("origine e destinazione sono lo stesso documento");
    const source = this.getDocument(fromId);
    const target = this.getDocument(toId);
    const pages = [...new Set(pageIds)];
    const bytes = await source.exportPages(pages);
    const count = pages.length === 1 ? "1 pagina" : `${pages.length} pagine`;
    const inserted = await target.insertPages(bytes, options.at, `Inserisci ${count} da un altro documento`, {
      type: "insertFromDocument",
      params: { count: pages.length },
    });

    const changed = changedPages(source);
    pages.forEach((page, index) => {
      const newId = inserted[index];
      if (newId === undefined || changed.has(page)) return;
      for (const [scale, png] of source.cachedEntriesForPage(page)) target.primeCache(newId, scale, png);
      const photo = source.photoSource(page);
      if (photo) target.adoptPhoto(newId, photo);
    });

    if (options.move) source.deletePages(pages);
    return inserted;
  }

  /**
   * Copies some pages of a document, in the order given and with their
   * pending rotations applied, into a new managed document (see
   * `PdfDocument.exportPages`). The source document is not modified.
   *
   * Previews already rendered for pages that come out unchanged (no pending
   * rotation) are carried over, like `mergeDocuments` does.
   */
  async extractPages(id: DocumentId, pageIds: PageId[]): Promise<DocumentId> {
    const source = this.getDocument(id);
    const extractedId = await this.addDocument(await source.exportPages(pageIds));
    const extracted = this.getDocument(extractedId);

    const changed = changedPages(source);
    [...new Set(pageIds)].forEach((page, index) => {
      if (changed.has(page)) return;
      for (const [scale, png] of source.cachedEntriesForPage(page)) {
        extracted.primeCache(index + 1, scale, png);
      }
      const photo = source.photoSource(page);
      if (photo) extracted.adoptPhoto(index + 1, photo);
    });

    return extractedId;
  }

  /**
   * Splits a document into several new managed documents, one per page
   * range. Uses the source document's last *committed* baseline
   * (`getBytes()`) - commit pending rotations/deletions first if they should
   * be reflected in the split.
   */
  async splitDocument(id: DocumentId, ranges: { start: number; end: number }[]): Promise<DocumentId[]> {
    const parts = await split_pdf(this.getDocument(id).getBytes(), ranges);
    const ids: DocumentId[] = [];
    for (const part of parts) {
      ids.push(await this.addDocument(part));
    }
    return ids;
  }

  /**
   * A password-protected copy of a document, as it looks now (pending edits
   * applied), registered as a new document - locked, see
   * `PdfDocument.isLocked`. The source stays as it is. AES-256; `password`
   * opens the copy. `options.permissions` restricts what that password
   * allows (see `PdfPermissions`); restrictions need `options.ownerPassword`,
   * different from `password`, which opens it with everything allowed.
   * Without restrictions the owner password is the same one unless given.
   * (A string as third argument is the owner password, as before.)
   */
  async protectDocument(id: DocumentId, password: string, options: ProtectOptions | string = {}): Promise<DocumentId> {
    const { ownerPassword = password, permissions } = typeof options === "string" ? { ownerPassword: options } : options;
    const source = this.getDocument(id);
    if (source.isLocked()) throw new Error("il documento è già protetto da password");
    if (!password) throw new Error("serve una password");
    const restricted = Object.values(permissions ?? {}).some((allowed) => allowed === false);
    if (restricted && (!ownerPassword || ownerPassword === password)) {
      throw new Error("per le limitazioni serve una seconda password, diversa da quella di apertura");
    }
    return this.addDocument(await encrypt_pdf(await source.exportBytes(), ownerPassword, password, { permissions }));
  }

  /**
   * A lighter copy of a document - as it appears, pending edits included -
   * with its images recompressed for `level`, registered as a new document.
   * When no image comes out lighter, nothing is registered (`id: null`).
   * The images alone: `lightenDocument` does the rest too.
   */
  async compressDocument(id: DocumentId, level: CompressionLevel = "balanced"): Promise<CompressResult> {
    const result = await this.lighten(id, { images: level, lossless: false, removeXmp: false });
    return {
      id: result.id,
      bytesBefore: result.bytesBefore,
      bytesAfter: result.bytesAfter,
      considered: result.images?.considered ?? 0,
      recompressed: result.id === null ? 0 : (result.images?.recompressed ?? 0),
    };
  }

  /**
   * A lighter copy of a document - as it appears, pending edits included -
   * registered as a new document: first its images recompressed when
   * `options.images` names a level, then always the lossless pass of
   * `optimize_pdf` (thumbnails and private data dropped, identical fonts,
   * images and contents stored once, everything deflated, object streams).
   * When the copy wouldn't be lighter, nothing is registered (`id: null`).
   * A file with restrictions keeps them in the copy. The source stays as it is.
   */
  async lightenDocument(id: DocumentId, options: LightenOptions = {}): Promise<LightenResult> {
    return this.lighten(id, { images: options.images ?? null, lossless: true, removeXmp: options.removeXmp ?? false });
  }

  private async lighten(
    id: DocumentId,
    steps: { images: CompressionLevel | null; lossless: boolean; removeXmp: boolean },
  ): Promise<LightenResult> {
    const source = this.getDocument(id);
    if (source.isLocked()) throw new Error("il documento è protetto da password: va prima sbloccato");
    const bytes = await source.exportBytes();
    let current = bytes;
    const result: LightenResult = {
      id: null,
      bytesBefore: bytes.length,
      bytesAfter: bytes.length,
      images: null,
      removed: 0,
      deduplicated: 0,
      recompressed: 0,
      fullFonts: 0,
      fullFontBytes: 0,
      signed: false,
      restrictionsKept: false,
    };

    if (steps.images) {
      const images = await compress_images(current, { level: steps.images });
      result.images = {
        considered: images.considered,
        recompressed: images.recompressed,
        bytesBefore: images.bytesBefore,
        bytesAfter: images.bytesAfter,
      };
      if (images.recompressed > 0) current = images.bytes;
    }
    if (steps.lossless) {
      const { bytes: optimized, removed, deduplicated, recompressed, fullFonts, fullFontBytes, signed } =
        await optimize_pdf(current, { removeXmp: steps.removeXmp });
      current = optimized;
      Object.assign(result, { removed, deduplicated, recompressed, fullFonts, fullFontBytes, signed });
    }
    if (current === bytes) return result;

    // The engine writes its result unencrypted: a file that keeps its
    // restrictions gets them back, encrypted as what it exports is.
    const kept = (await source.getRestrictions())?.kept === true;
    if (kept) current = await restore_encryption(bytes, current);
    if (current.length >= bytes.length) return result;
    result.id = await this.addDocument(current);
    result.bytesAfter = current.length;
    result.restrictionsKept = kept;
    return result;
  }

  /**
   * A readable copy of a locked document, without the password, registered
   * as a new document. Either the password to open it or the owner's will
   * do. A wrong one throws an error saying so.
   */
  async unlockDocument(id: DocumentId, password: string): Promise<DocumentId> {
    const source = this.getDocument(id);
    let bytes: Uint8Array;
    try {
      bytes = await decrypt_pdf(source.getBytes(), password);
    } catch (err) {
      if (err instanceof Error && /invalid password/i.test(err.message)) throw new WrongPasswordError();
      throw err;
    }
    const copy = await this.addDocument(bytes);
    this.getDocument(copy).inheritPermissions(await read_permissions(source.getBytes()));
    return copy;
  }
}

/** Thrown by `PdfEditor.unlockDocument` when the password doesn't open the document. */
export class WrongPasswordError extends Error {
  constructor() {
    super("password errata");
    this.name = "WrongPasswordError";
  }
}

/**
 * A merged document's outline: one entry per source, named after it
 * (`titles`, else "Documento n"), leading to its first page, with the
 * source's own outline inside - so the outline is also a map of the merge.
 * `parts` gives each source's page count and outline (page numbers within
 * it), in merge order.
 */
async function withBranches(
  merged: Uint8Array,
  parts: { pages: number; outline: OutlineEntry[] }[],
  titles: string[] = [],
): Promise<Uint8Array> {
  const entries: OutlineEntry[] = [];
  let offset = 0;
  parts.forEach((part, index) => {
    entries.push({
      title: titles[index] ?? `Documento ${index + 1}`,
      level: 1,
      page: part.pages > 0 ? offset + 1 : null,
      open: true,
    });
    for (const entry of part.outline) {
      entries.push({ ...entry, level: entry.level + 1, page: entry.page == null ? null : offset + entry.page });
    }
    offset += part.pages;
  });
  return write_outline(merged, entries);
}

/** Pages whose exported picture differs from their cached preview: rotated or annotated. */
function changedPages(doc: PdfDocument): Set<PageId> {
  const changed = doc.pagesWithAnnotations();
  for (const page of doc.pagesWithImageRemovals()) changed.add(page);
  for (const page of doc.pagesWithFieldEdits()) changed.add(page);
  for (const page of doc.pages()) if (page.pendingRotation !== 0) changed.add(page.id);
  return changed;
}
