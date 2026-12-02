# Piano 4 — «Ottimizza il file» e «Confronta due versioni»

Basato su pdfrs, pdfrs-app e lopdf 0.47.0 (la versione in `Cargo.lock`). Il confronto usa il pool delle anteprime di hayro, che resta il renderer (deciso nel piano 0).

---

## Parte 1 — Ottimizza il file

### Obiettivo
Una copia più leggera senza perdere qualità. Un solo pannello «Alleggerisci»: un livello «senza perdita» più i tre livelli per le immagini che esistono già. Mostra la dimensione prima e dopo.

### Stato attuale
- `src/lib.rs:18-22`: `save()` usa `save_to`: xref classico, niente object stream, niente compressione. Lo usano quasi tutte le operazioni.
- Comprimono solo alcune:
  - `merge.rs:93-94`: `renumber_objects()` e `compress()`, **non** `prune_objects()`. Dopo un merge restano i cataloghi vecchi e i font duplicati.
  - `compose.rs:111-114`: prune, renumber, compress.
  - `booklet.rs:304-305`: renumber, compress.
- `image_edit.rs:208-271`: `compress()` fa prune e `save_to` (`:265-269`); livelli a `:153-181`. Anche `image.rs:153` chiama `save_to`.
- lopdf 0.47:
  - `processor.rs:22` `Document::compress()`: Flate 9 solo sugli stream senza `/Filter` e con `allows_compression`, se ci guadagna (`object.rs:814`).
  - `processor.rs:68` `prune_objects()`: toglie ciò che il trailer non raggiunge.
  - `writer.rs:35` `save_with_options(SaveOptions { use_object_streams, use_xref_streams, .. })`; `save_modern` a `:71`.
  - `writer.rs:182`: un documento cifrato si salva **senza** object stream.
- Modello: `PdfEditor.ts:249-262` (`compressDocument`) fa `exportBytes` → `compress_images` → `addDocument`. Un file con limitazioni esce da `exportBytes` ricifrato (`PdfDocument.ts:395`), ma il motore lo decifra e lo salva in chiaro: **la copia perde le limitazioni**. Gap già esistente, da verificare.
- Nessun codice gestisce firme digitali, `/Thumb`, `/PieceInfo` o XMP.
- App: compressione in `ImagesTool.vue:167-205`, store `compressImages` (`editor.ts:1430`), testi `i18n/locales/it/tools.ts:384`, strumenti in `ToolRail.vue:17-22`, `ToolPanel.vue:51-57`, `ToolId` (`editor.ts:115`).

### Scelte di design
1. **Nuovo `src/operations/optimize.rs`, nella build `core`** (non serve hayro). In ordine:
   1. Rilevare le firme (`/AcroForm /SigFlags`, campi `/FT /Sig` con `/V`): non si blocca, lo si dice nel report.
   2. Togliere `/Thumb` dalle pagine e `/PieceInfo` da catalogo, pagine e Form XObject. L'XMP (`/Metadata`) **solo su opzione**, spenta di default (serve ai PDF/A).
   3. Filtri senza perdita: ASCIIHex, ASCII85, LZW, RunLength → Flate. Non si toccano DCT, JPX, JBIG2, CCITT. Opzione «massima»: ricomprimere a livello 9 i Flate senza `DecodeParms` se si guadagna almeno il 5%.
   4. `doc.compress()`.
   5. Duplicati: hash (`DefaultHasher`, confronto dei byte se collide) di stream, `Font`, `FontDescriptor`, `Encoding`, `ExtGState`, color space; ripetere finché cambia qualcosa (max 5 giri), riscrivendo i riferimenti con `traverse_objects`. Whitelist: mai `Page`, `Pages`, `Catalog`, `Annot`, `StructElem`, campi modulo.
   6. `prune_objects()` e `renumber_objects()`.
   7. Salvataggio con object stream e xref stream.
   - Report: `bytesBefore`, `bytesAfter`, `removed`, `deduplicated`, `recompressed`, `signed`, `encrypted`, `fullFonts`.
2. **Una sola pipeline nel modello**: `compress_images` (se scelto un livello), poi `optimize_pdf` (sempre). **Nuovo strumento «Alleggerisci»** nella barra a destra; in `ImagesTool` resta un rimando.
3. **Cifratura**: il motore lavora in chiaro; il modello rimette le limitazioni con `restore_encryption(openedWith, out)` quando `keepsRestrictions()`. Le object stream saltano (`writer.rs:182`): il report lo dice. Stesso fix per `compressDocument`. I file bloccati sono rifiutati come oggi.
4. **Sottoinsieme dei font: no.** Servirebbero parser e subsetter, raccolta dei glifi da content stream, Form, appearance e Type3, gestione di `/Differences` e `ToUnicode`; romperebbe i campi modulo. Quasi tutti i produttori incorporano già un sottoinsieme (`ABCDEF+`). Il report conta i font incorporati interi e i loro KB, per decidere coi numeri.
5. **Salvataggio di default**: ha senso che `save()` comprima sempre e salvi con object stream e xref stream, in un helper unico `utils::save_bytes` (usato anche da `image.rs:153` e `image_edit.rs:269`). **Solo dopo il bench**: ogni commit concatena più chiamate wasm e ognuna salva; misurare il commit sul libro da 44 MB. Versione del file 1.5.

### Passi
**Motore**
1. `optimize.rs` con `OptimizeOptions { removeXmp, maxCompression }` e `OptimizeReport`.
2. Binding `optimize_pdf(file, options) -> { bytes, ...report }` in `lib.rs`, vicino a `compress_images` (`:401`).
3. `docs/api.md`, `TODO.md`, `CHANGELOG.md`.
4. Bench nativo `#[ignore]` come `preview.rs:195`, con `PDFRS_BENCH_PDF`, che stampa i byte dopo ogni passo.

**pdfrs-editor**
1. `optimize_pdf` nel client e nel worker (non in `FULL_METHODS`, `pdfrs.worker.ts:68`).
2. `PdfEditor.lightenDocument(id, { images: CompressionLevel | null, removeXmp })`, che rimette le limitazioni; `compressDocument` diventa un wrapper.

**www**
- `www/e2e/optimize-bench.mjs` (come `preview-bench.mjs`): per file, byte e tempo con le opzioni accese una alla volta (solo object stream, + compressione, + duplicati, + strip, tutto, immagini + tutto).
- Correttezza: stesso `page_count`, e anteprime **identiche byte per byte** prima e dopo sulle prime N pagine.
- Corpus: un documento unito a sé stesso (dovrebbe quasi dimezzarsi), il libro da 44 MB, LM124, una scansione, un export Word, un file LaTeX, un vecchio Acrobat con `/Thumb`, un PDF/A.

**App**
1. `ToolId 'lighten'`, `LightenTool.vue`: «Senza perdita» + tre livelli, casella XMP, risultato prima → dopo, %, parte dovuta a immagini e struttura.
2. Avviso se `signed`.
3. Store: `lighten()` al posto di `compressImages`.
4. Traduzioni nelle 5 lingue.

### Test
- Rust: unendo due copie di `multi_page_document` resta un solo `Font`; orfani tolti; content stream non compresso → `FlateDecode`; `/Thumb` e `PieceInfo` tolti; XMP resta di default; JPEG identico byte per byte; stesso hash ma contenuto diverso → restano distinti; il file si riapre con le stesse pagine; limitazioni fanno il giro con `restore_encryption`; firmato → `signed: true`.
- `tests/web.rs`: il binding. `www/e2e/pdf-model.mjs`: `lightenDocument` (più piccolo, limitazioni mantenute).
- App: store (Vitest), `locales.spec.ts`, flusso del pannello in `e2e/editor.spec.ts`.

### Rischi e domande aperte
- Le firme digitali diventano non valide: succede già con ogni modifica, ma qui l'utente non se lo aspetta. Va detto chiaramente.
- I duplicati sono rischiosi: whitelist stretta di proposito.
- Costo in CPU di Flate 9 su stream grandi.
- Confermare il gap delle limitazioni perse in `compressDocument`.
- Salvataggio moderno di default: decidere dopo il bench.

### Dimensione: M (L con il salvataggio di default)
PR1 motore e binding (M) · PR2 bench e numeri nel TODO (S) · PR3 modello e fix delle limitazioni (S) · PR4 strumento nell'app (S/M) · PR5 facoltativa `save()` moderno (S).

---

## Parte 2 — Confronta due versioni

### Obiettivo
Scelti due documenti aperti, pagine affiancate e allineate, zone cambiate evidenziate. Per ogni pagina: uguale, modificata, aggiunta o tolta.

### Stato attuale
- `preview.rs:51` (`render_page`) dà PNG RGB; `draw` (`:59`) un Pixmap.
- Pool: `preview-worker-pool.ts:301` (`renderPagesInParallel`), `:339` (`renderPageOnPool`); byte qualsiasi, ogni worker tiene un documento.
- `PdfDocument.ts:231`: le anteprime disegnano il **baseline**, senza le modifiche in sospeso.
- Il visualizzatore (`PageViewer.vue:456`) è un `<dialog>` modale per un documento.
- La scelta di più documenti esiste già (`mergePicks`, `editor.ts:344`).
- Nessuna estrazione del testo.

### Scelte di design
1. **Vista a parte**: `CompareView.vue` prende il posto di `PageGrid` quando `store.compare = { left, right }`. Si entra dallo strumento «Confronta» (`ToolId 'compare'`), che sceglie il secondo documento e poi elenca le differenze.
2. **Allineamento**: tutte le pagine a scala 0,15 (prima tutto A, poi tutto B). Impronta: grigi 32×32 + hash del PNG per «identica». **Needleman-Wunsch** invece di un LCS puro (costo = distanza media, costo fisso per pagina aggiunta/tolta), così le pagine modificate restano in coppia. O(n·m): oltre circa 1000×1000 si accoppia per indice. Col testo l'allineamento diventerà più robusto.
3. **Differenze visive in JS, in un worker dedicato** (`compare.worker.ts`, `createImageBitmap` + `OffscreenCanvas`). Pixel cambiato se max|ΔRGB| > 40; celle 8×8, cambiata con ≥ 3 pixel; dilatazione di 1 cella; componenti connesse → rettangoli normalizzati 0–1. Scala 1,0, calcolo pigro solo per le righe visibili. Formati diversi → «formato cambiato», niente diff. `render_page_rgba` solo se il bench mostra che la decodifica PNG pesa.
4. **Differenze di testo**: dipendono dall'estrazione del testo (piano 2). Poi diff per parole (Myers) e riquadri sulle parole. Fuori dall'MVP.
5. **MVP**: byte del baseline (`getBytes()`), avviso se ci sono modifiche in sospeso; documenti bloccati rifiutati; coppie affiancate con rettangoli e badge di stato; riepilogo e differenza precedente/successiva. Fuori: sovrapposizione/lampeggio, sensibilità regolabile, export, testo.

### Passi
**pdfrs-editor** (`src/compare/`)
1. `fingerprint.ts`, `align.ts`: funzioni pure.
2. `diff-raster.ts` (pura), eseguita in `compare.worker.ts`.
3. `PdfEditor.compareDocuments(a, b, { onProgress })` → `{ pairs: [{ left?, right?, status, distance }] }`.
4. `diffPair(pair)` → `{ boxes, changedRatio }`.
5. Export da `index.ts`.

**Motore**: niente per l'MVP.

**www** — test in `e2e/pdf-model.mjs`, pagine rese distinte con `page_labels_pdf`: B = A senza pagina 3 → «tolta»; filigrana su una pagina → rettangoli solo lì; A contro A → nessuna differenza.

**App**
1. Store: `compare`, `startCompare`, `stopCompare`.
2. `CompareTool.vue`, `CompareView.vue` con scroll comune e rettangoli in overlay.
3. Tasti n/p ed Esc.
4. Traduzioni nelle 5 lingue.
5. Vitest dello store; Playwright: due file, confronto, N differenze.

### Test
- Allineamento: inserimento, cancellazione, scambio, pagine bianche ripetute.
- Diff: identico → 0; un riquadro → 1 rettangolo al posto giusto; antialiasing sotto soglia.
- Bench: impronte e tempo per coppia, libro da 44 MB contro una copia modificata.

### Rischi e domande aperte
- Pagine quasi uguali (modelli ripetuti, pagine bianche) possono allinearsi male.
- Testo spostato di 1 pt → tutta la pagina segnata: serve il testo.
- Memoria: 2×N render a scala 1 → cache LRU.
- Includere le modifiche in sospeso (render di `exportBytes` decifrato): dopo l'MVP.
- Due documenti nello stesso pool ripetono i trasferimenti (`copiesCap`).

### Dimensione: L in tutto, MVP M
PR1 modulo di confronto in pdfrs-editor, worker ed e2e (M) · PR2 vista e strumento nell'app (M) · dopo: sovrapposizione/lampeggio (S), differenze di testo (M), `render_page_rgba` (S).
