# Piano 2 — Testo con posizione, cerca e seleziona, oscuramento vero

Tre parti con una base comune. **Deciso (piano 0): resta hayro.** Il testo per l'interfaccia viene da un `TextDevice` hayro in `PreviewDocument`; l'oscuramento usa l'interprete geometrico in Rust (`text_walk.rs`). I passaggi «con pdf.js» qui sotto non valgono più: restano come memoria delle alternative.

## Decisione preliminare: testo in Rust o con pdf.js

**Cosa c'è già**
- **hayro-interpret 0.9** ha un `Device`: `draw_glyph_run` (`hayro-interpret-0.9.0/src/device.rs:29`) riceve ogni glifo con la sua trasformazione e lo Unicode (`Glyph::as_unicode`, `font/mod.rs:55`: ToUnicode, poi Adobe Glyph List, poi nomi `uniXXXX`). Riceve anche il testo invisibile (`interpret/text.rs:123`, l'OCR). `Context::new`, `interpret_page` e `InterpreterCache` sono pubblici.
- **Limiti di hayro**: ascent/descent non esposti (`Font` è `pub(crate)`); `as_unicode` è «sperimentale»; nel branch `feat/pdfjs-render` `hayro-interpret` è senza `embed-fonts`, quindi un font standard non incorporato non si risolve e quel testo si perde (rimetterlo costa circa 240 KB); senza `embed-cmaps` mancano le CMap CJK.
- **lopdf** non legge le larghezze dei glifi, preferisce `/Encoding` a `/ToUnicode` (`lopdf-0.47.0/src/object.rs:408-420`), e `Identity-H` dà errore.
- **pdf.js** (6.3.289 nel branch) ha `getTextContent` e `TextLayer` pronti, con cmaps e font già portati da `pdfjsAssets()`. Limite: dà blocchi di testo, non glifi; il riquadro di un'occorrenza si ricava dividendo il blocco in parti uguali.
- **Nessuno dei due dà le posizioni in byte nel content stream**, che servono per oscurare. Quindi un interprete del testo in Rust, basato su `content_scan`, serve **comunque** (codici, larghezze, riquadri; lo Unicode è un di più).

**Raccomandazione**
1. Decidere prima su pdf.js (piano 0); raccomandato restare su hayro.
2. Con pdf.js: il testo per l'interfaccia (ricerca, selezione) viene da pdf.js; il Rust ha solo l'interprete geometrico per l'oscuramento.
3. Con hayro: il testo per l'interfaccia viene da un `TextDevice` hayro dentro `PreviewDocument` (build `full`, che ha `embed-fonts`).
4. In tutti e due i casi `pdfrs-editor` espone la stessa interfaccia `PageText`: la fonte si può cambiare dopo senza toccare l'app.
5. Il possibile disaccordo tra riquadri di pdf.js e del Rust si copre con un margine sulle aree da oscurare e una **ricerca ripetuta in automatico dopo l'oscuramento**.

---

## Parte 1 — Base: estrazione del testo con posizione

**Obiettivo.** Per ogni pagina, glifi o parole con il loro riquadro, nel riferimento delle immagini: frazioni della pagina mostrata (CropBox∩MediaBox, `/Rotate` applicato, origine in alto a sinistra). Devono valere `cm`, le Form annidate e Tz/Ts/Tc/Tw.

**Stato attuale**
- `content_scan.rs:23-28`: stringhe e array diventano `Operand::Other` (righe 105-141); il contenuto di `Tj`/`TJ` non si legge.
- `images.rs:179` (`walk`): segue `q`/`Q`/`cm` e le Form con `/Matrix`, `/Resources` ereditate e protezione dai cicli. `images.rs:287-321` (`Display`): da punti a frazioni, senza l'inversa.
- `stamp.rs:421` (`materialize_inherited_resources`): copia sulla pagina le risorse ereditate.
- `text_metrics.rs`: larghezze AFM di 6 font in WinAnsi; mancano Courier (fisso 600), Symbol, ZapfDingbats.
- Nel modello niente sul testo (`text/layout.ts` riguarda le annotazioni di testo).

**Scelte di design**
- `Operand` guadagna `String(Vec<u8>)` (letterale decodificata o esadecimale) e `Array(Vec<(Operand, Range<usize>)>)`: ogni elemento di `TJ` tiene il suo intervallo di byte. Chi oggi fa `match` cade già in `_`.
- `geometry.rs`: `Display` presa da `images.rs`, la sua inversa e le funzioni sulle matrici.
- `text_walk.rs`, interprete dello stato di testo:
  - BT/ET, Tf, Tc, Tw, Tz, TL, Ts, Tr, Tm, Td, TD, T*, `'`, `"`, Tj, TJ;
  - `FontInfo`: divisione in codici (1 byte; Type0 `Identity-H/V`; CMap incorporata con `codespacerange`), larghezze (`/Widths`+`/FirstChar`+`/MissingWidth`, `/W`+`/DW`, AFM dei 14 standard per nome del glifo), FontMatrix per Type3, Ascent/Descent dal FontDescriptor (ripiego −0,2/0,8 em), Unicode da ToUnicode;
  - per glifo: `{ source (Page|Form), opIndex, elementIndex, byteRange, code, box[4 angoli], unicode? }`.
- Tabelle AFM rigenerate per nome del glifo dalla stessa fonte di `text_metrics.rs`.

**Passi**
- *Motore*: PR1 `content_scan` con stringhe e array + `geometry.rs`, senza cambi di comportamento (S). PR2 `text_walk.rs` + binding `page_text(bytes, page)` nella build core, per i test e come ripiego (M/L). Con hayro: un `TextDevice` in `PreviewDocument::page_text`.
- *pdfrs-editor*: tipo `PageText = { items: { text, box: {x,y,width,height}, angle, fontHeight }[] }`; `PdfDocument.getPageText(page)` con cache per baseline (svuotata dove oggi si svuota `baselineImages`); con pdf.js, `getTextContent(bytes, page)` in `render/pdfjs-renderer.ts` riusa `documentFor(bytes)`, e il viewport dà CropBox e rotazione.
- *www*: pannello «Testo» con i riquadri sopra l'anteprima.

**Test.** Rust: `Tj`/`TJ` con crenatura, `'`/`"`, Tz/Ts; Form disegnata due volte con `/Matrix`; pagina `/Rotate 90` con CropBox (confronto con le posizioni di `stamp`, come `images.rs:814`); Type0 `Identity-H` con ToUnicode; testo invisibile (Tr 3). e2e: riquadri del Rust e di pdf.js coincidono entro 1 pt sui fixture.

**Rischi.** CMap CJK predefinite (codici non divisibili: segnalarlo); scrittura verticale; font senza `/Widths` e non standard.

**Dimensione.** M-L, due PR.

---

## Parte 2 — Cerca nel testo, seleziona e copia

**Obiettivo.** Barra di ricerca (⌘F / Ctrl+F) con conteggio, Invio / ⇧Invio, maiuscole e parola intera. Occorrenze evidenziate nel visualizzatore e nelle miniature. Testo selezionabile e copiabile nel visualizzatore.

**Stato attuale**
- `PageViewer.vue:380`: con Ctrl/Cmd gestisce solo z/y; Esc e frecce a 373-416.
- `PageViewer.vue:576-608`: `<img>`, `AnnotationLayer`, `ImageLayer` nel div ruotato e in scala, in frazioni.
- `PageCard.vue:138`: le miniature hanno già un livello sopra (`ImageLayer`), da imitare.
- `ToolRail.vue:11`, `ToolId` in `stores/editor.ts:115`, `toggleTool` a `:1015`.

**Scelte di design**
- Ricerca nel modello: `PdfDocument.searchText(query, { caseSensitive, wholeWord }) → SearchMatch[] { page, rects[], snippet }`.
- Normalizzazione: NFKC, legature, spazi, accenti a scelta, a capo con trattino unito. Un'occorrenza su più blocchi o righe dà più rettangoli.
- Con pdf.js il riquadro di una sottostringa è proporzionale nel blocco; il Rust darebbe i glifi esatti.
- Selezione: `TextLayer` di pdf.js con il CSS `.textLayer`; con hayro, span costruiti da `PageText` allargati con `scaleX`.
- Il livello di selezione è attivo solo senza strumenti interattivi aperti (firma, immagini).
- Le pagine da eliminare compaiono tra i risultati, in grigio.

**Passi**
- *pdfrs-editor*: `searchText`; `renderTextLayer(container, page, scale)` nel renderer; test della normalizzazione.
- *App*: stato `search` nello store (query, risultati, corrente) e `focusMatch` che apre il visualizzatore alla pagina; `SearchBar.vue`, `SearchHighlights.vue` (in `PageViewer` sotto `AnnotationLayer` e in `PageCard`), `TextSelectLayer.vue`; scorciatoie ⌘F, F3, Esc; i18n nelle 5 lingue.
- *www*: campo «Cerca» nel pannello «Testo».

**Test.** Unit: normalizzazione, occorrenze su due righe. e2e: ⌘F e un termine noto danno il conteggio giusto; «avanti» cambia pagina; riquadri visibili; selezione e ⌘C negli appunti (permessi del clipboard in Playwright); pagina ruotata in sospeso.

**Domande aperte.** Evidenziazioni approssimate su testo molto crenato. Estrarre il testo di 500 pagine: indice incrementale con avanzamento visibile. Ricerca su tutto il documento o solo sulle pagine visibili?

**Dimensione.** M, due PR: ricerca ed evidenziazioni (M); selezione (S/M).

---

## Parte 3 — Oscuramento vero

**Obiettivo.** Da aree in frazioni (disegnate, o «oscura tutte le occorrenze») il motore toglie testo, immagini e tracciati sotto le aree e disegna un rettangolo pieno. Pulisce annotazioni, metadati, XMP, `/Thumb`. Nel file salvato non resta nessuna revisione precedente.

**Stato attuale riutilizzabile**
- `content_scan::scan/cut/replace/set_page_content` (`content_scan.rs:296, 329, 345, 375`): modifiche byte per byte, uno stream nuovo per pagina.
- `images.rs:179` `walk` dà la matrice di ogni immagine; `images.rs:500` `remove` chiude con `prune_objects`.
- `images.rs:633` rifiuta le Form condivise: qui invece vanno copiate.
- `image_edit.rs`/`image_extract.rs` (`Collector`/`Grabber`, decodifica con hayro) per riscrivere i pixel; `FULL_METHODS` (`pdfrs.worker.ts:68`) le manda già al wasm `full`.
- Revisioni incrementali: lopdf unisce la catena `/Prev` (vince la più recente, `reader.rs:1481-1504`) e salva un file nuovo senza `/Prev`; gli oggetti non più referenziati restano finché non si chiama `prune_objects`.

**Motore: `redact.rs`**
`redact_pdf(bytes, areas[{page,x,y,width,height}], { fill, annotations, scrub }) → { bytes, report }`.
1. **Testo**: un glifo si toglie se il suo riquadro copre l'area per almeno ⅓ della sua larghezza. Le operazioni toccate diventano `TJ`: i glifi rimasti in esadecimale con gli stessi codici, ogni glifo tolto un numero pari al suo avanzamento `−(w0·Tfs+Tc+Tw)/Tfs·1000`, così il resto della riga non si muove. `'` → `T*`+`TJ`; `"` → `aw Tw ac Tc T*`+`TJ`. Vale anche per il testo invisibile. Un `BDC` con `/ActualText`, `/Alt` o `/E` che contiene glifi tolti si neutralizza (anche da `/Properties`).
2. **Form**: copia su scrittura. Se condivisa o disegnata più volte, si clona per la pagina e si aggiorna il nome nelle risorse (dopo averle copiate come `stamp.rs:421`).
3. **Immagini**: pixel coperti riscritti (decodifica, riempimento, Flate, `SMask` compresa); immagine coperta tutta → immagine piccola piena; **il `Do` non si taglia mai** (gli id `f…#n` restano stabili e le rimozioni in sospeso valgono); un'immagine usata altrove prende un oggetto nuovo; un'immagine inline diventa un XObject; via `/Metadata` e `/Alternates`.
4. **Tracciati e `sh`**: tagliati (costruzione + pittura) se il riquadro è tutto dentro l'area; quelli coperti in parte restano e si contano nel report.
5. **Rettangolo pieno**: `q … re f Q`, avvolgendo il contenuto come `stamp`.
6. **Annotazioni**: via ogni `/Annots` il cui `/Rect` tocca l'area, con le `Popup`; un campo modulo senza più widget esce da `/AcroForm /Fields`.
7. **`scrub`**: XMP di catalogo e pagine, `/PieceInfo`, `/Thumb`. Il dizionario Info lo pulisce il modello.
8. `prune_objects()`. Report per pagina: glifi tolti, immagini riscritte, tracciati tolti o lasciati, avvisi.

**Limiti onesti** — `report.warnings[{page, kind}]`, tradotti nell'app: `type3` (riquadro approssimato), `pattern` (contenuto di un pattern non visitato), `clipText` (Tr 7), `unknownCMap` (si toglie tutta l'operazione se tocca l'area), `vertical`, `formDepth`, `imageDecode` (immagine sostituita tutta), `partialPaths`, `structTree` (`/Alt` nell'albero di struttura, fase 2).

**Modello: i segni in sospeso, l'applicazione immediata e annullabile**
- `addRedaction`, `removeRedaction`, `redactions()`, `markMatches(matches)`: in sospeso, come le annotazioni, ognuna un passo di cronologia.
- `applyRedactions()`: immediata, un passo annullabile, come `moveImage` (`PdfDocument.ts:1360`). Svuota anteprime e cache del testo delle pagine toccate, poi **ripete la ricerca** sui byte nuovi per verificare.
- `commit()` ed `exportBytes()` (`PdfDocument.ts:1803`, `1846`) applicano i segni rimasti prima delle annotazioni: non si scarica mai un file con segni non applicati.
- Metadati e indice si puliscono dal modello (`setMetadata`, `removeOutlineEntry`), altrimenti `computeCommittedBytes` li riscrive.
- «Oscura tutte le occorrenze» propone anche metadati, titoli dell'indice, contenuti delle annotazioni e valori dei campi che contengono il termine.

**Passi**
- *Motore*: PR testo, tracciati, rettangolo, annotazioni, prune (L); PR immagini (M); PR scrub e `/ActualText` + binding `redact_pdf` (in `FULL_METHODS`) + `docs/api.md` (M).
- *pdfrs-editor*: segni, `applyRedactions`, passo nel commit, tipi del report.
- *www*: pannello «Oscura»: disegna, applica, esporta.
- *App*: strumento «Oscura» nel `ToolRail` con i rettangoli in `PageViewer` e l'elenco dei segni; «Oscura tutte» dalla `SearchBar`; conferma «nel file salvato non si potrà recuperare»; risultato con avvisi e verifica «0 occorrenze rimaste»; i18n nelle 5 lingue.

**Test: il testo oscurato non deve essere più estraibile**
- Fixture Rust: Tj, TJ con crenatura, `'`/`"`; Type0 con ToUnicode; Form condivisa da 2 pagine (l'altra resta intatta); OCR invisibile sopra una scansione; immagine inline; pagina ruotata con CropBox; `BDC /ActualText`; **file con aggiornamento incrementale** con il segreto nella revisione vecchia.
- Controlli: (a) `text_walk` non trova il segreto; (b) nessuno stream decompresso e nessun byte del file lo contiene, in letterale, esadecimale o UTF-16; (c) i glifi rimasti non si muovono (tolleranza 1e-6); (d) pixel nell'area pieni, fuori invariati; (e) niente `/Prev` né oggetti orfani.
- e2e www: `getTextContent` di pdf.js sull'output non contiene il segreto; pixel nell'area neri. Facoltativo: `pdftotext`/`mutool` in uno script di sviluppo.
- e2e app: segna, applica, cerca → 0; scarica, riapri, cerca → 0; Annulla ripristina il testo.

**Domande aperte**
- Soglia di sovrapposizione: meglio togliere un glifo in più che uno in meno?
- Tracciati coperti in parte: tagliarli con un clip o lasciarli?
- Albero di struttura, `/Names /EmbeddedFiles`, JavaScript: pulirli di default?
- La cronologia tiene in memoria i byte originali (mai su disco): va detto all'utente.

**Dimensione.** L in tutto: tre PR motore (L, M, M), modello (M), app (M).
