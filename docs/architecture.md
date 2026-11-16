# Architettura

## Panoramica

`pdfrs` è una crate Rust compilata in WebAssembly (`wasm32-unknown-unknown`, target `web` di `wasm-bindgen`/`wasm-pack`) che espone operazioni di manipolazione PDF come funzioni `async` chiamabili da JavaScript/TypeScript, Le pagine non le disegna il motore ma pdf.js, in `pdfrs-editor` (vedi sotto).

## Libreria PDF: `lopdf`

Scelto **`lopdf`** per manipolare i documenti:

- **Pure Rust**, zero dipendenze C/di sistema → compila pulito su `wasm32-unknown-unknown`, a differenza di `pdfium-render`/`mupdf-rs` (richiedono binari C/Emscripten) o dei rasterizzatori pure-Rust (orientati al rendering, non alla manipolazione strutturale).
- Copre esattamente le operazioni richieste: `delete_pages`/`page_iter`/`get_pages` per split e riordino, editing diretto della entry `/Rotate` nel dizionario pagina per la rotazione, combinazione di più `Document` per il merge, `encrypt()`/`decrypt()`/`EncryptionState` (AES-256) per cifratura/decifratura.

In `Cargo.toml` la dipendenza è dichiarata con `default-features = false` e feature `wasm_js`:

```toml
lopdf = { version = "0.44", default-features = false, features = ["wasm_js"] }
```

- `default-features = false` disattiva `rayon` (thread pool nativo, non disponibile su `wasm32-unknown-unknown` senza plumbing aggiuntivo) e `chrono-clock` (legge il fuso orario di sistema, non significativo in una sandbox wasm).
- `wasm_js` seleziona il backend `wasm_js` di `getrandom`, necessario dalla 0.36 di `lopdf` in poi per compilare su `wasm32-unknown-unknown` (usato per la generazione di chiavi in fase di cifratura).

## Rendering delle pagine: pdf.js, in `pdfrs-editor`

Il motore Rust **non disegna le pagine**. Miniature e visualizzatore li disegna **pdf.js** (`pdfjs-dist`, la versione è fissata in `packages/pdfrs-editor/package.json`), da `packages/pdfrs-editor/src/render/pdfjs-renderer.ts`. Fino alla 0.3 lo faceva `hayro` in wasm. Il confronto con pdf.js (Chromium e Firefox, con e senza GPU) dava risultati alla pari sulle miniature, ma pdf.js è 2–4 volte più veloce sulla pagina grande: decodifica i JPEG col browser e compone sul canvas, mentre hayro faceva tutto in software.

- pdf.js legge ogni documento nel **suo worker** (un `PDFWorker` condiviso) e **disegna sul thread principale**, il modo ufficiale. Le rese vanno in coda, 8 alla volta, e tra una e l'altra il thread respira (`MessageChannel`, non `setTimeout`, che dopo qualche annidamento aspetta 4 ms).
- Un documento è riconosciuto dall'identità dei suoi byte, come nel resto del modello. pdf.js riceve una **copia**, perché trasferisce il buffer che gli si passa. Restano aperti 3 documenti, e dopo 20 s senza lavoro si chiudono tutti.
- Le miniature sono PNG (`OffscreenCanvas.convertToBlob`), compatte in cache e nelle istantanee della cronologia. La pagina grande è un `ImageBitmap` (`getPageImage`), senza PNG in mezzo.
- I file di dati di pdf.js (`wasm/`, `cmaps/`, `standard_fonts/`, `iccs/`) li serve e li copia il plugin Vite `pdfrs-editor/vite-plugin` (`pdfjsAssets()`) sotto `pdfjs/`. `useWorkerFetch` è forzato a `true`: con un URL `chrome-extension://` pdf.js lo spegnerebbe da solo, e con lui wasm e profili colore.
- pdf.js 6 non usa `eval` né `new Function`, quindi la CSP dell'estensione (`script-src 'self' 'wasm-unsafe-eval'`) basta.
- Le prove sui pixel (dove finiscono filigrane, numeri, firme, immagini spostate, che N per foglio e libretto mostrino solo la CropBox) sono in `www/e2e/render-checks.mjs`: il PDF lo fa il motore wasm, lo disegna pdf.js.

Di hayro resta solo l'**interprete** (`hayro-interpret`), per le immagini già nel PDF (`image_extract.rs`, `image_edit.rs`): trova dove sono disegnate e le decodifica in ogni formato (Flate, JPEG, JPEG 2000, JBIG2, CCITT, con spazi colore e maschere). Il rasterizzatore e i font incorporati non ci sono più.

## Import di immagini raster: `image_to_pdf`

`operations::image::image_to_pdf` converte un **JPEG** in un PDF di una pagina, in modo che possa essere combinato con PDF veri usando `merge_pdfs`/`compose_pdf` esistenti, senza nessuna logica di combinazione nuova — una volta convertita, è un PDF come un altro per il resto della pipeline.

- **Nessuna ridecodifica dei pixel**: i byte JPEG vengono incorporati così come sono in uno `Stream` con `/Filter /DCTDecode` — si legge solo l'header (via il crate `image`, feature `jpeg` soltanto: `zune-jpeg`/`jpeg-encoder`, entrambi pure Rust) per ricavare dimensioni e spazio colore (`DeviceRGB`/`DeviceGray`; i JPEG CMYK vengono rifiutati esplicitamente, rari e con una insidia nota di inversione dati). Costo praticamente nullo in dimensione del bundle.
- **Dimensioni pagina**: `PageSize::Native` (default) — la pagina è grande esattamente quanto l'immagine (1px = 1pt); `A4`/`Letter` — l'immagine viene centrata e scalata per stare dentro la pagina (`fitted_size`, un semplice "contain": nessun ritaglio, nessuna distorsione dell'aspect ratio). `Orientation::Auto` (default per A4/Letter) sceglie ritratto/paesaggio in base all'aspect ratio dell'immagine.
- **Punto delicato — compressione doppia**: `merge_pdfs`/`compose_pdf`/`split_pdf` chiamano tutti `Document::compress()` alla fine. Uno stream già codificato `DCTDecode` **non va ricompresso con Flate sopra** — corromperebbe l'immagine. Lo stream dell'immagine viene creato con `allows_compression = false` (stesso accorgimento che lopdf raccomanda per gli stream dei font). Verificato concretamente: un test (`tests/web.rs`) unisce un PDF-da-immagine con un PDF vero via `merge_pdfs` (che chiama `compress()`) e controlla che lo stream JPEG sia rimasto identico byte per byte.

## Build "core" e "full": feature `image-import`

`image` e `hayro-interpret` sono dipendenze **opzionali**, dietro una feature:

```toml
[features]
default = ["console_error_panic_hook", "image-import"]
image-import = ["dep:image", "dep:hayro-interpret"]
```

È nel `default`, quindi un `cargo build`/`wasm-pack build` senza flag produce il binario pieno. In `src/operations/mod.rs` i moduli `image`, `image_extract` e `image_edit` sono dietro `#[cfg(feature = "image-import")]`, e così le loro funzioni `#[wasm_bindgen]` in `src/lib.rs`.

Due build wasm (dimensioni della 0.4.0, misurate):

- **core** (`--no-default-features --features console_error_panic_hook`): tutto tranne le funzioni sulle immagini. **~1,2 MB**.
- **full** (default): in più `image_to_pdf`, `extract_image`, `replace_image`, `compress_images`. **~3,9 MB** (4,9 MB con hayro, fino alla 0.3).

Il worker di `pdfrs-editor` importa core staticamente e full **dinamicamente**, la prima volta che serve una funzione sulle immagini: vedi la sezione sul worker in `docs/development.md`.

## Struttura della crate

```
src/
  lib.rs             # bindings #[wasm_bindgen] pubblici: decodifica input JS, chiama la logica pura, ri-serializza l'output
  error.rs            # PdfrsError (thiserror) + From<PdfrsError> for JsValue
  utils.rs            # panic hook per messaggi di errore leggibili in console
  operations/
    merge.rs           # merge_pdfs
    split.rs           # split_pdf (per range di pagine)
    rotate.rs          # rotate_pages
    compose.rs         # riordino/interleaving di pagine tra documenti diversi
    crypto.rs          # encrypt_pdf / decrypt_pdf
    image.rs           # image_to_pdf (JPEG -> PDF di una pagina)
```

Ogni modulo in `operations/` contiene funzioni Rust pure (`fn merge(docs: Vec<Document>) -> Result<Document, PdfrsError>`, ecc.), testabili con `cargo test` senza bisogno di una build wasm. `src/lib.rs` fa da adattatore verso JS: decodifica `Uint8Array`/`JsValue`, chiama la funzione pura corrispondente, e ri-serializza il risultato.

## Perché `async fn` anche per operazioni sincrone

Le operazioni sono CPU-bound (nessuna I/O reale), ma ogni binding pubblico è dichiarato `async fn` sotto `#[wasm_bindgen]`: wasm-bindgen genera automaticamente il wrapper JS che ritorna una `Promise`, così il frontend può scrivere `await pdfrs.merge_pdfs(...)` in modo idiomatico invece di gestire callback o valori sincroni. Gli errori (`PdfrsError`) si convertono in `JsValue`/`js_sys::Error`, quindi diventano rigetti di Promise (`try/catch` lato JS) invece di panic non gestiti.

## Nota tecnica: decifratura e password

`Document::load_mem` (senza password) su un PDF protetto da password non vuota **non fallisce con un errore**, ma restituisce un documento con `objects` vuoto: lopdf abbandona il parsing degli oggetti se l'autenticazione a password vuota fallisce e nessuna password è stata fornita al caricamento. Chiamare poi `.decrypt(password)` su quel documento "succede" senza errori ma non decripta nulla, perché non c'è nulla da decriptare.

Per questo `operations::crypto::load_decrypted` carica direttamente con la password:

```rust
Document::load_mem_with_options(bytes, LoadOptions::with_password(password))
```

A questo punto il documento è già decriptato (l'entry `/Encrypt` viene rimossa durante il caricamento stesso); non serve né è possibile chiamare `.decrypt()` in un secondo momento. Una password sbagliata fa fallire direttamente `load_mem_with_options` con un errore, che risale fino al frontend come Promise rigettata.

## wasm-pack e il pacchetto npm

`wasm-pack build --target web` genera `pkg/` (non versionato, in `.gitignore`) con `pdfrs.js`, `pdfrs_bg.wasm` e i tipi TypeScript (`pdfrs.d.ts`), pronti per essere importati come modulo ES: `import init, { merge_pdfs, ... } from "pdfrs"; await init();`. I frontend non lo importano direttamente: passano da `packages/pdfrs-editor`, che usa il pacchetto npm assemblato in `pkg-npm/` (`pdfrs.js/core`, `pdfrs.js/full`). Vedi [`development.md`](development.md).
