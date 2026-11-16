# TODO

Idee di funzionalità discusse e non ancora implementate.

## Lista di lavoro

I punti decisi, nell'ordine in cui si fanno. Ogni PR spunta il suo.

1. [x] **Rilascio di `pdfrs.js` 0.3.0** — versione in `Cargo.toml`, `CHANGELOG.md`, pubblicazione su npm, tag `v0.3.0` con release su GitHub.
2. [x] **Prima release dell'app** — [`v0.1.0`](https://github.com/teo666/pdfrs-app/releases/tag/v0.1.0), motore `v0.3.0`: zip di Chrome, Firefox, web e sorgente. In pdfrs-app, `store/` ha schede, immagini e la guida per pubblicare negli store; l'invio lo fa l'utente dal suo account.
3. [x] **Pulizia** — tolti i branch già mergiati (restano `codex/prepare-npm-package`, con la PR #4 aperta, `worktree-undo-redo` e quello del worktree); in pdfrs-app le action sono alle ultime versioni, tutte su Node 24.
4. [x] **Togliere solo la rotazione** di una o più pagine: il badge «90° ×» della miniatura e del visualizzatore, e un pulsante nella barra delle pagine selezionate (`PdfDocument.resetRotations`, un solo passo di cronologia).
5. [x] **Filigrana di testo e pagine bianche** — `watermark_pdf` (sopra o sotto il contenuto, opacità con `/ExtGState`, dimensione adatta alla pagina o in punti, angolo, posizione, pagine scelte), `blank_page_pdf`, `page_sizes`; `annotate_pdf` guadagna `opacity` e `layer`. Nell'app lo strumento «Filigrana» (applicata subito, annullabile, con anteprima) e «Pagina bianca» nella barra del documento.
6. [x] **Indice, fase 2** — nel modello `addOutlineEntry`, `renameOutlineEntry`, `removeOutlineEntry`, `moveOutlineEntry`, `indent…`/`outdentOutlineEntry`: modifiche in sospeso, annullabili. `setOutlineOpen` vale anche dopo «Applica modifiche». Le pagine inserite o spostate da un altro documento portano le loro voci, e `outline.rs` tiene link URI, colore e stile. Nell'app, i comandi del pannello «Indice» e la tastiera (F2, Alt+frecce, Canc).
7. [x] **Permessi del PDF protetto** — `encrypt_pdf(…, { permissions })` e `read_permissions`. Nel pannello «Proteggi», sette caselle e la «password per togliere le limitazioni», obbligatoria e diversa da quella di apertura. Le limitazioni di un file aperto o sbloccato compaiono in «Proteggi» e «Proprietà».
8. [x] **Immagini, fase 3** — `move_images` sposta e ridimensiona un'immagine già nel PDF: avvolge il disegno in `q <delta> cm … Q`, così gli id restano gli stessi. Rifiuta le Form condivise tra pagine; `clipped` segnala quelle ritagliate. Nel modello `PdfDocument.moveImage` si applica subito ed è annullabile. Nel visualizzatore dell'app ci sono le maniglie sull'immagine selezionata: la scatola sposta, l'angolo ridimensiona, i lati allungano, Esc annulla.
9. [x] **Miniature più veloci da disegnare** — il guadagno grosso è il **SIMD wasm** (`.cargo/config.toml`, `+simd128`): il rasterizzatore di hayro ha un percorso SIMD che prima non si compilava. Nel wasm il disegno di una pagina scende da ~21 a ~5 ms. Nel pool con un worker una miniatura passa da ~30 a ~11 ms per il libro da 44 MB e da ~29 a ~5 ms per LM124; il wasm `full` passa da 6,2 a 4,9 MB. In più, la codifica PNG è nostra (RGB, zlib 3, filtro Sub): ~40% più veloce, PNG del 5–15% più grandi. Serve un browser con SIMD wasm (Chrome 91, Firefox 89, Safari 16.4).
10. [x] **Ruotare le immagini del PDF** — `move_images` accetta `rotation`: i gradi di cui girare l'immagine attorno al centro del riquadro, calcolati in punti. `list_images` dà la `rotation` attuale di ogni piazzamento. Nel visualizzatore c'è una manopola, come per le firme, con gli scatti sugli angoli retti (Maiusc: ogni 15°); il doppio clic raddrizza l'immagine. Sta sopra l'immagine, dentro quelle grandi e sotto quelle in cima alla pagina, per non finire sotto le barre.
11. [x] **Filigrana con un'immagine** — `watermark_image_pdf` usa la stessa geometria della filigrana di testo, ora condivisa (`placements`). La dimensione è «adatta alla pagina» o una quota della larghezza. Un solo oggetto immagine per tutte le pagine, con la sua trasparenza. Nel modello c'è `addImageWatermark`. Nello strumento «Filigrana» dell'app c'è la scelta «Testo | Immagine», con l'anteprima.
12. [x] **Permessi che restano dopo una modifica** — `restore_encryption` ricifra un file modificato come l'originale (stesso stato di cifratura di lopdf, `/ID` compreso), senza conoscere la password di proprietario. Il modello lo fa da solo, al commit e allo scaricamento, per i file che si aprono senza password; `dropRestrictions` le toglie, e si può annullare. Nell'app la nota di «Proteggi» e «Proprietà» dice che restano e ha «Togli le limitazioni».
13. [x] **Numeri di pagina e intestazioni** — `page_labels_pdf` scrive un testo breve per pagina, in uno dei sei punti. `PdfDocument.addPageLabels` compone «{n}» e «{total}» nell'ordine mostrato, senza le pagine da eliminare, con un numero di partenza e la possibilità di saltare la prima pagina. Si applica subito ed è annullabile. Nell'app c'è lo strumento «Numeri», con modelli pronti, testo libero con `{date}`, posizione e anteprima.
14. [ ] **Ritaglio della pagina** (CropBox) — togliere i margini bianchi o tenere solo una parte della pagina.
15. [ ] **Moduli PDF** — compilare i campi di un modulo (AcroForm).
16. [ ] **Manopola di rotazione delle firme** — in `AnnotationLayer` sta sempre sopra il riquadro: una firma in cima alla pagina la porta sotto le barre del visualizzatore. Stessa regola delle immagini del PDF (`ImageLayer`: sopra, dentro i riquadri grandi, sotto quelli in cima).
17. [ ] **e2e dell'app anche su Firefox e WebKit** in locale — Firefox di Playwright ora è installato, ma quasi tutti i test falliscono già all'apertura del file: con la finestra di scelta di Playwright il file non arriva all'app, anche sul sito pubblicato (con il trascinamento sì). Da capire in `pickFiles`; poi WebKit e la CI.
18. [ ] **PR #4 di pdfrs** (`codex/prepare-npm-package`) — superata dal pacchetto npm che c'è già: chiuderla.
19. [ ] **Branch `worktree-undo-redo`** su GitHub, senza PR — decidere se tenerlo.

20. [ ] **Anteprime con pdf.js** (branch `feat/pdfjs-render`, in prova) — pdf.js disegna miniature e visualizzatore, il motore perde hayro (0.4.0, wasm `full` da 4,9 a 3,9 MB); i test di pixel sono in `www/e2e/render-checks.mjs`. Da decidere: se togliere dalla precache del service worker cmaps e font standard (~2 MB, servono solo ad alcuni PDF).

## Altre idee

- [x] **Possibilità di mettere la firma** — apposizione di immagini PNG (con trasparenza) su pagine esistenti (`annotate_pdf`), con pannello nella pagina di test.
- [ ] **Simple pdf viewer**
- [x] **fascicolatura / booklet** — imposizione a libretto piegato al centro (saddle-stitch), riordino automatico a multipli di 4, supporto fronte/retro e direzione di rilegatura (`booklet_pdf`).
- [x] **pdf multipagina / N-up** — layout a griglia con $N$ pagine per foglio (1, 2, 4, 6, 8, 9, 16 o custom), margini, spacing, bordi, orientamento e auto-rotazione (`nup_pdf`).
- [x] **rimozione immagini (fase 1)** — elenco delle immagini già nel PDF con posizione, scarico (JPEG originale o PNG), rimozione in sospeso da una pagina o da tutte (`images.rs`, `image_extract.rs`, strumento «Immagini» dell'app).
- [x] **Immagini, fase 2** — sostituire un'immagine (ovunque sia disegnata, adattata nel riquadro con margini trasparenti: `replace_image`) e alleggerire il file ricomprimendo le immagini in una copia (`compress_images`, tre livelli). `image_edit.rs`; strumento «Immagini» dell'app.
- [ ] rimozione firma digitale
- [ ] creazione firma digitale

## Già nella libreria, da portare nell'app (pdfrs-app)

In ordine di priorità suggerito.

- [x] **Pannello "Proprietà": i metadati del documento** — titolo, autore, oggetto, parole chiave, creator, producer, date. Il motore li legge e scrive (`read_metadata`/`write_metadata`) e il modello li gestisce già come una modifica in sospeso (`PdfDocument.getMetadata()`/`setMetadata()`: lettura lazy, annullabili, applicati con il commit). Utile per correggere il titolo che i lettori PDF mostrano al posto del nome del file, o per togliere l'autore prima di condividere.
- [x] **Cronologia delle modifiche** — il modello tiene una cronologia con un'etichetta per ogni passo ("Conferma modifiche (12 pagine)", il nome dell'immagine inserita…) e può saltare a un punto preciso (`history()`, `goToHistoryIndex()`); l'app ha solo Annulla/Ripeti. Un pannello con l'elenco permetterebbe di tornare indietro di più passi in un clic e di vedere cosa si annulla.
- [x] **Pagina A4/Letter per i JPEG** — ogni foto aperta o inserita va sulla pagina e col margine predefiniti (A4, 1 cm, ricordati); nel visualizzatore si cambiano foto per foto (A4 / Letter / dimensione reale; margine nessuno / 0,5 / 1 / 2 cm) con «Usa per le prossime foto» (`setPhotoPage`, opzione `margin` di `image_to_pdf`).
- [x] **Indice del PDF (segnalibri)** — strumento «Indice» (albero, voce → vai alla miniatura); l'indice resta con eliminazioni, riordini, estrazioni, inserimenti e unioni (un ramo per documento). `outline.rs`, `remapOutline` nel modello.
- [x] **`stamp.rs` usa la MediaBox, le anteprime la CropBox** — firme, immagini e testo ora si posizionano sulla parte di pagina mostrata (CropBox∩MediaBox, `nup::get_visible_box`, la stessa di `images.rs`).
- [x] **N per foglio e libretto ignorano la CropBox** — ogni pagina diventa una Form con il `BBox` sulla parte mostrata (`create_page_form_xobject` usa `get_visible_box`): sul foglio arriva solo quella, e «formato originale» è quello della pagina mostrata.

## Ottimizzazioni future

- [x] **Documento già letto tenuto nel worker, lato Rust** — `PreviewDocument` (`src/operations/preview.rs`, esportato in wasm): legge il file una volta e tiene `Pdf` e `RenderCache`; il worker lo tiene al posto dei byte e lo libera (`free()`) quando il pool gli dice `release`. Misurato con `www/e2e/preview-bench.mjs` su un solo worker: libro da 44 MB da ~38 a ~31 ms per miniatura, 8 MB da ~24,5 a ~21, file piccoli invariati. Il resto è il disegno della pagina in sé.

