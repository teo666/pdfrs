# Sviluppo e test

## Crate Rust

```bash
# test nativi sulle funzioni pure in src/operations/ (veloci, nessuna build wasm)
cargo test

# verifica che compili per il target wasm
cargo check --target wasm32-unknown-unknown

# build "core" in pkg/ (merge/split/rotate/compose/encrypt/decrypt, ~1,2MB - usato da www/, o da un frontend esterno)
wasm-pack build --target web --out-dir pkg --no-default-features --features console_error_panic_hook

# build "full" in pkg-full/ (tutto, incluse preview/import immagini, ~5,9MB)
wasm-pack build --target web --out-dir pkg-full
```

Vedi docs/architecture.md ("Build \"core\" e \"full\"") per il perché dello split: entrambe le feature `preview`/`image-import` sono nel `default`, quindi vanno esplicitamente disattivate per ottenere il binario piccolo - un `wasm-pack build --target web` senza flag produce comunque il binario "full" completo.

`wasm-pack test --headless --firefox` (o `--chrome`) esegue i test in `tests/web.rs` in un vero browser, ma richiede `geckodriver`/`chromedriver` installati — non presenti in tutti gli ambienti di sviluppo. (Nota: la funzione di start del crate si chiama `start`, non `main`, proprio perché wasm-bindgen rifiuta di linkare l'harness di test quando entrambi esportano un `main` — "the name `main` is exported by multiple crates in this build".) Se disponibili, è il modo per validare i binding `#[wasm_bindgen]` end-to-end lato Rust; altrimenti la pagina di test in `www/` (sotto) copre lo stesso confine JS↔wasm.

### CI e controlli prima di una PR

`.github/workflows/ci.yml` gira a ogni PR e a ogni push su main, con la versione di Rust di `rust-toolchain.toml` (1.98.0). Gli stessi controlli in locale:

```bash
cargo fmt --check                                   # rustfmt.toml: righe fino a 120 caratteri
cargo clippy --all-targets -- -D warnings           # anche con --target wasm32-unknown-unknown
cargo test
./scripts/build-npm-package.sh && node scripts/check-size.mjs   # wasm contro size-budget.json
(cd www && pnpm test:model && pnpm test:e2e && pnpm test:editor)
```

In CI ci sono anche i test di `tests/web.rs` in Chrome e Firefox (`wasm-pack test --headless`), e quelli di `www/` girano in Chromium e in Firefox. In locale si sceglie il browser con `PW_BROWSER=firefox pnpm test:model` (anche `webkit`), dopo `pnpm exec playwright install firefox`. `scripts/check-size.mjs` scrive la tabella delle dimensioni (grezze e gzip) nel riepilogo della job e fallisce se un binario supera il suo limite in `size-budget.json`: un limite si alza apposta, nel commit che fa crescere il binario, dicendo perché.

### Pubblicare `pdfrs.js` su npm

La versione è quella di `Cargo.toml`: `./scripts/build-npm-package.sh` la copia in `pkg-npm/package.json`, insieme a descrizione, licenza e repository. Il README mostrato su npm è `scripts/npm-package/README.md`, in inglese; le licenze sono `LICENSE-MIT` e `LICENSE-APACHE`.

```bash
# 1. alza "version" in Cargo.toml, scrivi la sezione in CHANGELOG.md, poi:
./scripts/build-npm-package.sh
cd pkg-npm
npm publish --dry-run   # controlla file e dimensioni senza pubblicare
npm login               # una volta per macchina
npm publish
```

`pdfrs-editor` non è pubblicato: è `private` e usa `pdfrs.js` tramite `link:`.

### Fixture PDF (e JPEG)

I PDF usati nei test (`tests/fixtures/*.pdf`) — e da poco anche un JPEG di prova, `tests/fixtures/photo.jpg` (un gradiente generato al volo, non una foto vera, ma sufficiente per testare l'import immagini) — sono generati da un example dedicato:

```bash
cargo run --example gen_fixtures
```

Rilancialo se cambi la struttura dei PDF di prova (es. servono più pagine, font diversi, ecc.) o le dimensioni del JPEG di test.

### WebAssembly SIMD

`.cargo/config.toml` compila ogni build wasm32 con `-C target-feature=+simd128`.
- Il rasterizzatore di hayro (vello_cpu, tramite fearless_simd) ha un percorso `simd128` che si compila solo con questa feature.
- Con la feature una miniatura si disegna circa 4 volte più in fretta: libro da 44 MB, da ~21 a ~5 ms a pagina nel wasm. Il binario `full` passa da 6,2 a 4,9 MB.
- La regola vale per lo script di build, per i test wasm e per la CI dell'app, che compila il motore con lo stesso script.
- Serve un browser con SIMD wasm: Chrome/Edge 91, Firefox 89, Safari 16.4 e successivi.

Le miniature non usano `Pixmap::into_png` di hayro, ma `preview::encode_with`:
- RGB senza alfa, perché la pagina è disegnata su bianco opaco;
- zlib livello 3 con filtro Sub. Rispetto al default (livello 6, filtro adattivo) la codifica è circa il 40% più veloce, con PNG più grandi del 5–15%.

Il bench `preview::tests::bench` misura disegno e codifica separatamente.

### Preview PDF → PNG (`examples/render_preview.rs`)

Renderizza ogni pagina di un PDF in PNG usando `hayro` (lo stesso motore dietro `operations::preview::render_page_preview`), utile per controllare la fedeltà del rendering senza passare da wasm/browser:

```bash
cargo run --example render_preview [percorso/al/file.pdf]   # default: tests/fixtures/two_pages.pdf
```

## Pagina di test TypeScript (`www/`)

Piccolo progetto Vite + TypeScript puro (nessun framework), con un pannello per ciascuna operazione esposta dal wasm. Non dipende direttamente dal wasm, ma da **`pdfrs-editor`** (`"pdfrs-editor": "link:../packages/pdfrs-editor"`), lo stesso pacchetto usato dall'app Vue (repo `pdfrs-app`). Vedi "Pacchetto `pdfrs-editor`" più sotto.

## Pacchetto `pdfrs-editor` (`packages/pdfrs-editor/`)

Il codice TypeScript indipendente dal framework sta tutto qui, così `www/` e `pdfrs-app` ne usano una sola copia:

- il modello `PdfDocument` / `PdfEditor` (`src/pdf-model/`);
- il worker e il suo client (`src/worker/`);
- il pool di worker per le anteprime.

Il pacchetto viene distribuito come sorgente TypeScript, senza un passo di build: `exports` punta ai `.ts` e il bundler del consumatore (Vite) li compila. Ha due punti d'ingresso:

- `pdfrs-editor`: modello, tipi, `renderPagesInParallel`;
- `pdfrs-editor/operations`: le operazioni di basso livello (`merge_pdfs`, `nup_pdf`, ...), sempre eseguite nel worker.

Il pacchetto usa il wasm tramite `"pdfrs.js": "link:../../pkg-npm"`, cioè la cartella prodotta da `./scripts/build-npm-package.sh`, con i sottopercorsi `pdfrs.js/core` e `pdfrs.js/full`. Il ciclo di sviluppo diventa:

```bash
./scripts/build-npm-package.sh          # dopo ogni modifica al Rust: rigenera pkg/, pkg-full/ e pkg-npm/
(cd packages/pdfrs-editor && pnpm install)   # solo la prima volta
```

Tutti i collegamenti usano `link:`, cioè symlink veri: pnpm non copia nulla in `node_modules/.pnpm/`. In più Vite serve come sorgente i pacchetti collegati che stanno fuori da `node_modules`, senza pre-bundling. Quindi dopo una nuova build del wasm **non serve `pnpm install`**: basta ricaricare la pagina.

Anche i `.wasm` vengono letti dallo stesso pacchetto della glue JS: `pkg-npm/package.json` esporta `./core/pdfrs_bg.wasm` e `./full/pdfrs_bg.wasm`, e `create-pdfrs-worker.ts` li importa con `?url`. Glue e binario arrivano così sempre dalla stessa build. Se fossero di due build diverse, l'avvio fallirebbe con "import object field … is not a Function", perché wasm-bindgen mette un hash nei nomi degli import.

### Il modulo wasm gira in un Web Worker, non sul thread principale

Le funzioni `async`/`Promise` di per sé **non bastano** a evitare che la UI si blocchi: il lavoro (parsing, merge, rendering) è comunque CPU-bound e, se chiamato direttamente, gira sullo stesso thread che disegna la pagina — la Promise si risolve solo a lavoro finito, ma nel frattempo il browser resta fermo se il PDF è grande.

Per questo `www/src/main.ts` non importa mai `"pdfrs"` direttamente. La catena è:

- `packages/pdfrs-editor/src/worker/pdfrs.worker.ts` — gira **dentro un Web Worker**, importa il pacchetto wasm vero (`"pdfrs"`), inizializza il modulo (vedi sotto) e risponde ai messaggi `{ id, method, args }` eseguendo la funzione corrispondente.
- `packages/pdfrs-editor/src/worker/pdfrs-worker-client.ts` — lato thread principale, espone le stesse firme (`merge_pdfs`, `split_pdf`, ...) ma ogni chiamata è in realtà un giro di `postMessage` verso il worker, incapsulato in una `Promise` tramite una mappa `id -> {resolve, reject}`. I call site (`main.ts`) non sanno che c'è un worker di mezzo.
- `packages/pdfrs-editor/src/worker/worker-protocol.ts` — le forme dei messaggi (`WorkerRequest`/`WorkerResponse`/`WorkerInitMessage`) condivise tra le parti, così non possono disallinearsi.
- `packages/pdfrs-editor/src/worker/create-pdfrs-worker.ts` — punto unico di creazione per **ogni** istanza di `pdfrs.worker.ts` nell'app (sia il worker singolo condiviso di `pdfrs-worker-client.ts`, sia ciascuno del pool descritto sotto). Vedi "Modulo wasm compilato una volta" più sotto.

**Prova visibile che funziona**: in cima alla pagina c'è un contatore ("UI thread libero — tick: N") che incrementa a ogni `requestAnimationFrame`. Se il thread principale fosse bloccato da una chiamata wasm, si fermerebbe; nello smoke test (`www/e2e/smoke.mjs`) questo è verificato esplicitamente confrontando il valore del contatore prima e dopo un'operazione.

### Modulo wasm compilato una volta, condiviso tra tutti i worker

Ogni worker (singolo o del pool) userebbe, se lasciato al comportamento di default di wasm-bindgen, il proprio `fetch` + `WebAssembly.compile` del binario — ripetuto per ogni worker creato. `create-pdfrs-worker.ts` centralizza questo: la prima volta che un worker viene creato, compila il binario una sola volta (`WebAssembly.compileStreaming`, con fallback a `fetch` + `WebAssembly.compile` se lo streaming non è disponibile) e tiene il risultato come una `Promise<WebAssembly.Module>` a livello di modulo. Ogni worker successivo riceve lo stesso `WebAssembly.Module` già compilato via `postMessage` (i moduli wasm sono clonabili in structured clone), e deve solo instanziarlo (`init({ module_or_path: module })`), non ricompilarlo da zero.

Lo stesso vale per la build "full" (~4,6MB) nei worker del pool delle anteprime. Questi la useranno di sicuro, quindi vengono creati con `createPdfrsWorker({ withFull: true })` e ricevono nello stesso messaggio di init anche il binario full già compilato (`fullModule`). Il worker condiviso, che le anteprime le fa solo di rado, la carica invece da solo la prima volta che gli serve. Prima, ogni worker del pool scaricava e compilava per conto suo una copia della build full.

Lato worker (`pdfrs.worker.ts`), l'inizializzazione non parte più eagerly a livello di modulo: il worker aspetta il primo `WorkerInitMessage` (`{type: "wasm-module", module}` nel percorso normale, `{type: "wasm-init-fallback"}` se la compilazione condivisa fallisce per qualche motivo, nel qual caso il worker si auto-inizializza con `init()` come prima) prima di processare qualunque `WorkerRequest`.

### Preview su documenti grandi: pool di worker persistente con coda dinamica

Un solo worker rende le pagine una alla volta — non blocca la UI, ma per un documento con molte pagine il rendering totale resta comunque lento in wall-clock, perché una sola pagina alla volta gira su un solo core. `packages/pdfrs-editor/src/worker/preview-worker-pool.ts` risolve questo caso specifico: `PdfDocument` lo usa per ogni anteprima (anche per una sola pagina, vedi sotto i documenti tenuti dai worker; il pannello Preview di `main.ts` lo usa invece sopra la sua `PARALLEL_PREVIEW_THRESHOLD`, 6 pagine), e il rendering si distribuisce su un piccolo pool di worker (dimensione tipica `Math.min(navigator.hardwareConcurrency, pageCount, 8)`, tutti creati tramite `createPdfrsWorker()` e quindi tutti a condividere lo stesso modulo wasm già compilato) e le pagine vengono assegnate da una **coda condivisa**: ogni worker libero prende la pagina successiva, invece di ricevere in anticipo un blocco fisso di pagine. Questo evita che un worker resti bloccato su un blocco di pagine pesanti mentre un altro, con pagine leggere, ha già finito ed è inattivo — il bilanciamento del carico è automatico.

Conseguenze pratiche di questo design:

- **`onPage` completa fuori ordine**: le pagine finiscono nell'ordine in cui i worker le processano, non nell'ordine 1, 2, 3... Per questo il pannello Preview crea prima una card segnaposto per ogni pagina (`cardImages: Map<number, HTMLImageElement>` in `main.ts`) e riempie l'immagine giusta quando arriva, invece di fare `appendChild` man mano — se aggiungi un altro consumatore di `renderPagesInParallel`, tienilo a mente.
- **Ciclo di vita — persistente, non ricreato per chiamata**: il pool vive a livello di modulo (array `workers`/`idleWorkers` in `preview-worker-pool.ts`) e cresce solo verso l'alto (`ensurePoolSize`), non viene mai smontato tra una chiamata a `renderPagesInParallel` e la successiva. Una seconda preview su un documento grande non ripaga il costo di avvio worker/wasm se il pool è già caldo dalla prima. La coda (`queue`) è anch'essa condivisa tra chiamate diverse, non ricreata ogni volta.
- **Dispatcher**: `pump()` assegna job in coda a ogni worker che si libera (chiamato sia subito dopo aver accodato nuovi job, sia da dentro il completamento di ogni job, per continuare a svuotare la coda). Un dettaglio facile da sbagliare: accodare i job e poi aspettare la loro `Promise.all` **prima** di chiamare `pump()` produce un deadlock — nulla viene mai assegnato ai worker se `pump()` non viene invocato esplicitamente subito dopo l'accodamento.
- **Documenti tenuti dai worker**: i byte di un documento arrivano a un worker del pool una volta sola, la prima volta che gli tocca una sua pagina; le pagine successive lo nominano con una chiave numerica (`render_held_page`). Spedire i byte è un clone strutturato fatto in modo sincrono sul main thread: con una scansione da 40 MB sono circa 10 ms di UI ferma per pagina, che un documento intero di miniature trasforma in secondi. Il documento è identificato dall'identità del `Uint8Array` (una `WeakMap`), quindi un buffer già passato a `renderPagesInParallel` non va modificato sul posto — `PdfDocument` non lo fa mai, una nuova baseline è un nuovo buffer. Il main thread decide cosa tiene ogni worker (al più 2 documenti, il meno usato di recente esce, comunicato nella richiesta stessa con `release`), `pump()` preferisce un worker libero che ha già il documento, e dopo 20 s senza lavoro tutti i worker lasciano andare tutto. `window.__pdfrsPreviewBytesSent` conta gli invii, per i test.
- **Quante copie di un documento**: ogni copia ai worker costa memoria e un clone sul main thread, che con un file grande ritarda la prima miniatura (libro da 44 MB con 8 worker: prima miniatura dopo 250 ms invece di 40 con uno, in Firefox). Quindi un documento **parte** con tante copie quante ne stanno in `COPY_BUDGET` (96 MB), almeno `MIN_COPIES` (2): tutti i worker per i file piccoli, due per quelli grandi. Poi, finché la sua coda resta lunga (almeno `RAMP_BACKLOG` lavori per worker che lo tiene, come nel passaggio in secondo piano dell'app su tutto il documento) e ogni worker che lo tiene ha finito una pagina dall'ultima copia, prende **un worker in più alla volta**, fino a `RAMP_MEMORY` (400 MB) di copie in tutto. A quel punto il lavoro rimasto ripaga la copia. Tornando a un documento dopo che i worker l'hanno lasciato andare, la rampa riparte. Misurato con `www/e2e/pool-policy-bench.mjs`: stesso primo schermo, passaggio in secondo piano circa −40% sul libro da 44 MB (5 copie), −27% sul file da 104 MB (3 copie), file piccoli invariati. Il test `pdf-model.mjs` controlla tetto e rampa con `window.__pdfrsPreviewCopyBudget` e `window.__pdfrsPoolCopies`.
- **Confrontare le politiche del pool**: `node e2e/pool-policy-bench.mjs [--firefox] file.pdf [...]` (da `www/`) prova su file veri «solo budget», 1/2/4/8 worker fissi e le rampe, impostate con `window.__pdfrsPoolPolicy`; `POLICIES=budget,ramp` ne fa girare solo alcune. È una misura, non un controllo.
- **Verifica nello smoke test**: `tests/fixtures/ten_pages.pdf` (10 pagine, sopra soglia) esercita il pool; `preview-worker-pool.ts` espone `window.__pdfrsLastPreviewPoolSize` proprio per permettere allo smoke test di verificare concretamente che siano stati usati più worker (`previewPoolSize > 1`), invece di dedurlo indirettamente dai tempi.

### Trabocchetto da evitare — `Transferable` e buffer riusati

Per default `postMessage(dato)` fa una **structured clone**: copia il dato (ricorsivamente) e manda la copia all'altro thread. Va benissimo per un `Uint8Array` di poche decine di KB come i nostri PDF di test, ma per un file grande vorresti evitare di duplicarlo in memoria solo per passarlo da un thread all'altro. Per questo `postMessage` accetta un secondo argomento:

```ts
worker.postMessage(messaggio, { transfer: [buffer] });
```

Invece di copiare, il motore **sposta la proprietà** del buffer da un thread all'altro — zero-copy, istantaneo anche per file enormi. `ArrayBuffer`, `MessagePort` e `ImageBitmap` sono `Transferable`.

Il prezzo: il trasferimento non è un prestito, è un trasloco. Una volta trasferito, il buffer **originale lato mittente diventa "detached"** — `byteLength` torna a 0, ogni tentativo di rileggerlo o ritrasferirlo fallisce, e non è recuperabile.

**L'errore che abbiamo effettivamente preso** durante l'implementazione: la prima versione di `pdfrs-worker-client.ts` trasferiva sempre i buffer degli argomenti (`worker.postMessage(request, { transfer: collectTransferables(args) })`). Il pannello Preview riusa però lo stesso `Uint8Array` per più chiamate:

```ts
const bytes = await fileToUint8Array(file);
const count = await page_count(bytes);                         // chiamata 1: usa bytes
for (let page = 1; page <= count; page++) {
  const png = await render_page_preview(bytes, page, 0.4);     // chiamate 2, 3, ...: riusano bytes
}
```

Alla prima chiamata (`page_count`) il buffer veniva spostato nel worker e detachato lato main thread. Alla seconda (`render_page_preview`), `bytes` era ancora un `Uint8Array` "vivo" per TypeScript, ma il suo `.buffer` era già morto:

```
Failed to execute 'postMessage' on 'Worker': An ArrayBuffer is detached and could not be cloned.
```

**La regola pratica, applicata in questo progetto**: trasferisci solo ciò che non ti serve più dopo averlo mandato.

- *Risultati* dal worker verso il thread principale: sicuro trasferirli (`pdfrs.worker.ts`, `self.postMessage(response, { transfer: collectTransferables(result) })`) — ogni risultato è generato una volta sola e usato una volta sola.
- *Richieste* dal thread principale verso il worker: **non** vengono trasferite in questo progetto, solo clonate (`pdfrs-worker-client.ts`, `worker.postMessage(request)` senza `transfer`) — un chiamante potrebbe riusare lo stesso buffer per più operazioni, come fa Preview.

Se in futuro serve ottimizzare per PDF di ingresso molto grandi, la via corretta **non** è tornare al transfer diretto degli argomenti, ma clonare il buffer lato chiamante prima di trasferirlo quando sai che ti servirà ancora (`bytes.slice()` crea una copia indipendente da passare in transfer, lasciando l'originale intatto) — così si guadagna la velocità dello zero-copy senza il rischio del detach a sorpresa.

Dopo una nuova build del wasm (`./scripts/build-npm-package.sh`) non serve `pnpm install`: il motivo è spiegato in "Pacchetto `pdfrs-editor`" qui sopra.

```bash
cd www
pnpm install        # solo la prima volta
pnpm dev            # http://localhost:5173, pagina interattiva
pnpm run build      # build di produzione (verifica tipi + bundle Vite)
pnpm test:e2e       # smoke test end-to-end automatico
```

### Uso interattivo

I 7 pannelli (Preview, Merge, Split, Rotate, Compose, Encrypt, Decrypt) stanno tutti sulla stessa pagina, con una sidebar a sinistra che ne mostra uno alla volta — il cambio è puro JS (`panel.hidden = true/false` in `main.ts`), **nessun cambio di URL/route**. L'indicatore heartbeat resta sempre visibile in cima, indipendentemente dal pannello attivo.

Il pannello **Preview** è diverso dagli altri: appena rilasci/selezioni un PDF, renderizza subito una card con l'immagine di ogni pagina (nessun pulsante "Esegui" — è pensato per un feedback immediato). Gli altri pannelli (Merge, Split, Rotate, Compose, Encrypt, Decrypt) hanno invece:

- una **dropzone** che accetta drag & drop di PDF (oltre al click per aprire il file picker);
- campi testo per i parametri (es. range pagine `1-2,3-4`, rotazioni `1:90,2:180`, layout `0:1,1:1,0:2`);
- un pulsante "Esegui" che chiama la funzione wasm corrispondente e scarica il PDF risultante;
- un'area di stato che mostra l'esito o l'errore (utile per verificare che gli errori Rust arrivino come messaggi leggibili, non come crash).

Usa i PDF già presenti in `tests/fixtures/` (`one_page.pdf`, `two_pages.pdf`, `four_pages.pdf`, `ten_pages.pdf`, `many_pages.pdf`) per provare rapidamente ogni pannello — `ten_pages.pdf` supera `PARALLEL_PREVIEW_THRESHOLD` ed è utile per vedere il pool di worker in azione nel pannello Preview; `many_pages.pdf` (30 pagine) supera `VIRTUAL_SCROLL_THRESHOLD` ed è utile per vedere lo scroll virtuale in azione nell'editor.

### Smoke test end-to-end (`www/e2e/smoke.mjs`)

`pnpm test:e2e` avvia da solo un server Vite su una porta dedicata, pilota un vero Chromium headless via Playwright ed esercita tutti i pannelli attraverso la UI reale (non chiamando le funzioni wasm direttamente): il contatore heartbeat (verifica che non si fermi durante un'operazione), preview (conta le card generate), merge, split, rotate, compose, encrypt, e decrypt sia con password corretta che sbagliata. È l'unico test che valida realmente il confine JS↔worker↔wasm (init del modulo nel worker, `postMessage`, serializzazione `JsValue`, download dei risultati) in questo ambiente, dato che `wasm-pack test --headless` non è eseguibile senza `geckodriver`/`chromedriver`.

Se aggiungi un pannello o un'operazione, aggiungi anche il relativo scenario in `smoke.mjs` — non lasciarlo solo come verifica manuale. Dato che i pannelli inattivi sono `hidden`, ricordati di passare alla tab giusta prima di interagirci (`switchTab("panel-<nome>")` in cima allo scenario) — `page.click`/`page.fill` falliscono su un elemento nascosto (Playwright richiede visibilità), mentre `page.setInputFiles` funziona comunque anche se il pannello non è attivo.

### Annotazioni: immagini sulle pagine (`src/operations/stamp.rs`, pannello "Annota")

Il modello è a due livelli: un **asset** è un'immagine caricata una volta, un'**annotazione** è una sua comparsa su una pagina. È la separazione che rende gratuito il caso "la stessa firma su ogni pagina": si costruisce un XObject per asset e lo si registra nelle `/Resources` di ogni pagina che lo usa, quindi cinquanta annotazioni della stessa immagine sono **uno** stream, non cinquanta. Le annotazioni vengono inoltre raggruppate per pagina e applicate insieme, perché `change_page_content` decodifica e ricodifica l'intero content stream: farlo una volta per annotazione significherebbe N cicli completi sulla stessa pagina.

Una conseguenza da conoscere: molti PDF (comprese le fixture di questo repo) condividono **un solo** dizionario `/Resources` fra tutte le pagine. Registrare l'immagine per una pagina la rende quindi *visibile* anche alle altre — ma non disegnata, perché a decidere cosa si vede sono gli operatori `Do` nel content stream. Isolare le risorse per pagina significherebbe duplicare font e risorse a ogni annotazione, un costo reale su documenti veri, per un problema che non produce alcuna differenza visibile. (Diverso il caso delle risorse **ereditate**, sotto, dove non intervenire romperebbe la pagina.)

Tre cose non ovvie, tutte scoperte leggendo il sorgente di lopdf o misurando:

**La decodifica del PNG sta nel browser, non in Rust.** La canvas ha già un decoder, e `getImageData` restituisce alpha **non premoltiplicato** — esattamente la forma che vuole una `/SMask` PDF. Facendola lì, `annotate_pdf` non dipende dal crate `image` e resta nella build **core** invece che nella "full" da 4,3MB. (Il pannello scarica comunque la full, perché mostra le anteprime: il vantaggio è per chi usa la libreria headless.) `www/src/image-io.ts` ridimensiona anche l'immagine a `maxSize` (default 1000px sul lato lungo, parametro della funzione): una firma non ha bisogno di più, e un PNG da 4000×3000 sarebbero 48MB di RGBA grezzo da trasferire e comprimere.

**Il trabocchetto delle `/Resources` ereditate.** `Document::insert_image` di lopdf farebbe quasi tutto (registra l'XObject, accoda `q/cm/Do/Q`, gestisce `/Contents` sia stream sia array), ma passa da `get_or_create_resources`, che guarda **solo** se la pagina ha un `/Resources` proprio. Una pagina che le eredita dal nodo `/Pages` — caso legale e frequente — si ritrova un `/Resources` **vuoto** appiccicato sopra: smette di ereditare, e i font del suo contenuto spariscono. La pagina si aprirebbe senza testo. Quindi prima di stampare, se la pagina non ha un `/Resources` proprio, si risolve quello ereditato con `Document::get_page_resources` (che risale `/Parent` con protezione dai cicli) e lo si **clona** sulla pagina — clonare e non referenziare, perché quel dizionario è condiviso con le altre pagine e l'XObject della firma finirebbe anche sulle loro.

**Il renderer applica `/Rotate`, lopdf lo ignora.** Misurato: la stessa pagina rende 595×842 senza rotazione e 842×595 con `/Rotate 90`; in lopdf la stringa `Rotate` non compare proprio. Quindi il riquadro che l'utente trascina vive nello spazio **visualizzato**, mentre la `cm` va scritta in quello della **pagina**: `stamp_matrix` compone due matrici (unità → rettangolo nello spazio visualizzato, poi visualizzato → pagina) e per 90/270 la rotazione entra nella matrice, il che è anche ciò che fa apparire la firma dritta invece che coricata. I test in `render_tests` (dietro la feature `preview`) renderizzano davvero la pagina annotata e controllano **dove finiscono i pixel**, per tutti e quattro i valori di `/Rotate` e per due immagini su due pagine diverse — è l'unico modo di accorgersi di un segno sbagliato o di annotazioni che si scambiano pagina; una verifica solo algebrica passerebbe lo stesso.

**Il contenuto esistente va avvolto in `q`/`Q`.** Un content stream non è tenuto a lasciare lo stato grafico come l'ha trovato, e molti PDF reali finiscono con una trasformazione ancora attiva — `1 0 0 -1 0 H cm`, il ribaltamento che permette a un generatore di lavorare con la y verso il basso, è il caso classico. La `q`/`Q` attorno al *proprio* disegno non basta: ripristina lo stato com'era quando si è iniziato, non l'identità. Senza bracchettare anche il contenuto originale, l'immagine esce specchiata, ruotata o altrove — con quel `cm` esce capovolta di sotto, ed è un bug che non si vede su una pagina di prova pulita. Il test `survives_a_page_that_leaves_a_transform_in_effect` costruisce apposta una pagina con quello stato sbilanciato.

Nota anche sull'immagine di prova: i test di orientamento usano un marcatore **asimmetrico** (banda rossa in alto, banda blu a sinistra), non un quadrato a tinta unita. Un quadrato uniforme dice dove finisce l'immagine ma non come è orientata, quindi lascerebbe passare esattamente questo genere di errore.

**La rotazione dell'annotazione** è semplicemente un fattore in più nella stessa composizione: l'unit square viene portato sull'origine, scalato, ruotato e infine spostato dove va il centro del rettangolo — così ruotare non sposta l'immagine. Il campo `rotation` promette gradi **orari come li vede chi guarda**, ma la matrice `[cos, sin, -sin, cos]` gira in senso *antiorario* nello spazio usato qui (dove la y cresce verso l'alto, come nella pagina finita), quindi l'angolo va negato. Quale sia il verso giusto non è una cosa da dedurre e sperare: `the_image_turns_clockwise_as_the_reader_sees_it` renderizza la pagina e guarda dove finisce la banda rossa del marcatore — e infatti alla prima stesura il segno era invertito, ed è stato il test ad accorgersene.

Lato interfaccia, due conseguenze meno ovvie della rotazione:

- **Il ridimensionamento va riportato nel sistema del box.** Su un riquadro ruotato lo spostamento del puntatore non è più una variazione di larghezza: serve la sua componente lungo l'asse x locale (`dx·cos θ + dy·sin θ`). Senza, trascinando l'angolo di un'immagine inclinata di 45° la si vede crescere di traverso rispetto al mouse.
- **Ai bordi si vincola il centro, non l'angolo.** Un rettangolo ruotato ha un ingombro diverso, e vincolare gli angoli farebbe "saltare" l'immagine dentro la pagina mentre la si ruota vicino a un bordo. Tenendo dentro il solo centro, l'annotazione resta sempre in parte visibile e la rotazione non sposta mai nulla di sorpresa.

Nota sulla compressione: `save()` non chiama `Document::compress()`, quindi i due stream (RGB e maschera) vengono compressi esplicitamente con `Stream::compress()`, altrimenti il PDF porterebbe megabyte di pixel grezzi. Non c'è rischio di doppia compressione: `compress()` è un no-op se `/Filter` è già presente.

**Nel pannello**, un'immagine si porta sulla pagina trascinandola dalla palette, oppure cliccandola (la mette al centro, ed è il percorso raggiungibile da tastiera). Il drag usa il DnD nativo HTML5, sicuro qui perché questo pannello non ha il riordino delle pagine con cui collide nell'editor; come nell'editor, però, l'id dell'elemento trascinato è tenuto in una variabile e **non** letto dal `dataTransfer`, che il browser riempie con la propria rappresentazione dell'immagine trascinata. Lo smoke test non pilota il drag con il mouse — `dragTo` di Playwright sposta il puntatore sul bersaglio *prima* che il drag inizi, così la sorgente diventa l'immagine della pagina, e i mouse event sintetici non generano affatto eventi drag — ma dispatcha `DragEvent` sintetici, che esercitano comunque la logica di drop del pannello.

### Contenuto delle pagine letto come byte (`src/operations/content_scan.rs`)

`Content::decode` + `encode` di lopdf **perde dati**: le immagini inline (`BI … ID <dati> EI`) con un filtro vengono saltate in lettura, e quelle che sopravvivono vengono riscritte in una sintassi che nessun lettore accetta. Per questo nessuna operazione che modifica una pagina scritta da altri deve ricodificarne il contenuto:

- **`content_scan::scan`** restituisce le operazioni con l'**intervallo di byte** esatto di ciascuna. Conosce quanto basta della sintassi per non scambiare dati per operatori: stringhe con escape e parentesi annidate, stringhe esadecimali, commenti, array e dizionari, e i dati binari delle immagini inline (`EI` preceduto e seguito da spazio, o `/L`/`/Length` se c'è).
- **`content_scan::cut`** toglie degli intervalli; il resto resta byte per byte com'era.
- **`content_scan::set_page_content`** dà alla pagina uno stream **nuovo e suo**. Mai `change_page_content`, che riscrive lo stream sul posto: se è condiviso tra pagine, le cambierebbe tutte.
- `stamp::annotate` (firme, immagini, testo) e `nup`/`booklet` avvolgono i byte originali in `q … Q` invece di ricodificarli (prima corrompevano le pagine con immagini inline).

### Immagini già nel PDF (`src/operations/images.rs`, `image_extract.rs`)

- **`images::list`** segue `q`/`Q`/`cm` fino a ogni `Do` di un'immagine o a ogni `BI`, entrando nei Form XObject con la loro `/Matrix` e le loro risorse (profondità massima 12, anti-ciclo). Le posizioni sono in frazioni della pagina **mostrata**, lo stesso riferimento delle anteprime: CropBox∩MediaBox, `/Rotate` applicato, origine in alto a sinistra. Il ritaglio (clip) non è considerato.
- **Id di una posizione**: `p<pagina>#<n>` per l'n-esima immagine disegnata dal contenuto della pagina, `f<oggetto>_<gen>#<n>` per una disegnata da un Form, uguale su tutte le pagine che disegnano quel Form (`sharedPages`): toglierla lì la toglie ovunque.
- **`images::remove`** ritaglia i byte di quelle operazioni. Il contenuto di pagina diventa uno stream nuovo; un Form è riscritto sul posto. Un'immagine che nessuno disegna più viene eliminata (`delete_object` toglie anche i riferimenti dalle risorse, poi `prune_objects`), quindi il file si alleggerisce davvero.
- **`image_extract::extract`** (build completa): un JPEG semplice (un solo filtro DCT, RGB o grigio, 8 bit, senza maschera) torna così com'è; tutto il resto passa da un `Device` di hayro che intercetta `draw_image` e decodifica con `RasterImage::with_rgba` (ogni formato, spazi colore, SMask) → PNG.
- **`image_edit::replace` e `image_edit::compress`** (build completa) riscrivono l'oggetto immagine **mantenendone l'id**: chi lo disegna (pagine, Form, pattern) mostra la nuova, e i contenuti delle pagine non cambiano.
  - La sostituzione adatta la figura alle proporzioni della vecchia con margini trasparenti, invece di toccare le `cm`: funziona anche per un'immagine disegnata da un Form o in più pagine.
  - La compressione decodifica con lo stesso `Device` di hayro dell'estrazione (`Collector`: tutte le immagini cercate, una volta ciascuna). Ricalcola la dimensione necessaria dalla posizione più grande in cui l'immagine compare e tiene il risultato solo se è almeno il 10% più leggero.
  - L'encoder JPEG del crate `image` può produrre un JPEG a 3 componenti anche da un'immagine grigia: lo spazio colore si decide leggendo il JPEG prodotto (`jpeg_components`), non da cosa si è chiesto.
- **Nel modello** la sostituzione (`replaceImage`) cambia subito il documento di base, come `setPhotoPage`: un passo annullabile della cronologia, con le anteprime rifatte solo per le pagine che disegnano l'immagine. La compressione è `PdfEditor.compressDocument`: una copia nuova, come `protectDocument`, e nessuna copia se niente si alleggerisce.
- **Nel modello** le rimozioni sono una modifica in sospeso (`removeImages`/`restoreImages`, nello snapshot dell'annullamento) applicata per prima, prima delle annotazioni, in `computeCommittedBytes` ed `exportPages`. `insertPages` unisce i file e rinumera gli oggetti, quindi gli id dei Form in sospeso vengono rimappati (stessa pagina, stessa posizione nell'ordine di disegno).

### Alleggerire senza perdita (`src/operations/optimize.rs`)

`optimize_pdf` è nella build "core": non decodifica immagini né disegna pagine.
- **Filtri**: si decodificano solo i filtri vecchi in testa alla catena (ASCIIHex, ASCII85, LZW, RunLength). Quello che resta (DCT, JPX, JBIG2, CCITT, Flate) non si tocca. Il nuovo stream si tiene solo se è più piccolo.
- **Compressione**: come `Document::compress`, ma lo stream XMP resta senza filtro (PDF/A lo vuole così).
- **Duplicati**: un'impronta (`DefaultHasher`) del dizionario in forma canonica (chiavi ordinate, senza `/Length`) e dei byte dello stream, poi un confronto completo dentro ogni gruppo: due oggetti con la stessa impronta e contenuto diverso restano distinti. Si tiene quello con l'id più basso, si riscrivono i riferimenti con `traverse_objects` e si ripete finché cambia qualcosa (massimo 5 giri): un font diventa identico a un altro solo dopo che i loro file sono stati uniti. Solo stream (non `ObjStm`/`XRef`, non nella struttura), `Font`, `FontDescriptor`, `Encoding`, `ExtGState` e spazi colore indiretti. Un contenuto di pagina può finire condiviso tra più pagine: `content_scan::set_page_content` dà già a ogni pagina modificata uno stream nuovo.
- **Salvataggio**: `save_with_options` con object stream e xref stream, livello 9. Un PDF/A-1 (dichiarato nell'XMP) si salva alla vecchia maniera.
- **Cifratura**: un file con limitazioni si apre senza password e si scrive in chiaro (`encrypted` nel report). Il modello rimette le limitazioni con `restore_encryption`; un documento cifrato si salva senza object stream (`lopdf`, `writer.rs`).
- **Nel modello** `PdfEditor.lightenDocument(id, { images, removeXmp })` è una copia nuova, come `compressDocument`: `exportBytes()`, poi `compress_images` se `images` è un livello, poi sempre `optimize_pdf`. Se il documento tiene le sue limitazioni (`getRestrictions().kept`), il risultato si cifra di nuovo con `restore_encryption` contro i byte esportati, già cifrati come l'originale. Nessuna copia se non è più leggera. `compressDocument` è lo stesso percorso con le sole immagini: prima la copia perdeva le limitazioni.

Il bench `optimize::tests::bench` stampa i byte dopo ogni passo su un file a scelta:

```bash
PDFRS_BENCH_PDF=path/to/file.pdf cargo test --release --lib optimize::tests::bench -- --ignored --nocapture
```

Misurato (build nativa, `--release`; «doppio» = il file unito a sé stesso con `merge_pdfs`):

| file | prima | dopo |
| --- | --- | --- |
| libro da 44 MB | 43,7 MB | 42,5 MB (39,2 con `maxCompression`) |
| libro doppio | 86,6 MB | 43,0 MB |
| schema KiCad, 1 pagina | 577 KB | 182 KB |
| datasheet, 21 pagine | 1,32 MB | 1,29 MB |
| datasheet doppio, 42 pagine | 2,63 MB | 1,29 MB |
| bolletta, 7 pagine | 406 KB | 387 KB |
| bolletta doppia | 810 KB | 435 KB |

Su questi file le anteprime delle prime 10 pagine (o tutte, se sono meno) sono identiche byte per byte prima e dopo, anche con `maxCompression`.

### Pagine nate da una foto (`PdfDocument.setPhotoPage`)

Una pagina creata da un JPEG (`PdfDocument.fromImage`, `insertImage`) ricorda la foto e le opzioni di pagina (`photoPages()`), nello stato annullabile. `setPhotoPage(page, options)` la rifà da capo con `image_to_pdf` su un'altra pagina (A4, Letter, dimensione reale): la nuova pagina viene aggiunta alla baseline come in `insertPages` e prende il **posto** della vecchia nell'ordine, con le sue rotazioni, eliminazioni e annotazioni in sospeso. Ha un id nuovo, che il metodo restituisce. La vecchia resta nella baseline, fuori dall'ordine, e il commit successivo la scarta. Per questo `getImages` filtra le pagine fuori dall'ordine.

- **Quando la foto si perde**: al commit, per le pagine con rotazioni, annotazioni o immagini rimosse, che vengono scritte nella pagina e che una pagina rifatta perderebbe. Unione, estrazione e spostamento di pagine portano la foto con sé solo per le pagine invariate (stessa regola del riuso delle anteprime, `changedPages`).
- **`PageInfo.originalNumber`**: il numero della pagina nel documento all'ultimo commit (o all'apertura), quello che l'app mostra come «era 4». Prima l'app confrontava l'id con la posizione, che dava risultati sbagliati per le pagine inserite e per quelle rifatte: una pagina rifatta eredita il numero di quella che sostituisce, una pagina inserita non ne ha (`null`).

### Indice del PDF (`src/operations/outline.rs`)

- **Lettura** (`read_outline`): un lettore nostro invece di `lopdf::get_toc`, che salta le voci con destinazione non risolvibile e si ferma al primo errore. Percorre `/Outlines` → `/First`/`/Next` (anti-ciclo, profondità massima) e restituisce voci piatte `{ title, level, page?, top?, open }`. Le destinazioni possono essere `/Dest` (array, nome, stringa) o `/A` con `GoTo`; i nomi si risolvono con `/Dests` del catalogo o con l'albero `/Names` → `/Dests`. Una voce che non porta a una pagina del documento resta, senza `page`.
- **Scrittura** (`write_outline`): ricostruisce l'albero dalle voci piatte, con `/Count` positivo per i rami aperti e negativo per quelli chiusi e destinazioni `/XYZ` (se c'è `top`) o `/Fit`. Una lista vuota toglie l'indice.
- **Perché il modello lo riscrive**: `compose` e `merge` tolgono `/Outlines`. `PdfDocument` legge l'indice della baseline solo quando serve e lo riscrive, rimappato con `remapOutline`, dopo ogni `compose` (`computeCommittedBytes`, `exportPages`) e dopo ogni `merge_pdfs` (`insertPages`, `setPhotoPage`). Le voci di pagine che non ci sono più vengono tolte e i loro figli risalgono di un livello. `PdfEditor.mergeDocuments` scrive un ramo per documento (`titles`), con dentro l'indice di ciascuno (`getOutlineAsShown`). N per foglio e libretto restano senza indice.
- **Modifiche all'indice**:
  - Le modifiche (`addOutlineEntry` e le altre, in `outline-edit.ts` come funzioni pure su una lista piatta) vanno in `pendingOutline`, che entra negli snapshot e in `hasPendingChanges`. Al commit l'indice si scrive anche quando l'ordine delle pagine non cambia.
  - Aprire o chiudere un ramo (`setOutlineOpen`) cambia la lista corrente al suo posto, senza passo di cronologia: alza solo `outlineOpenChanged`, così il commit successivo scrive l'indice e il ramo non si richiude.
  - `insertPages` legge l'indice dei byte che inserisce e lo fonde con `mergeIncoming`. Le pagine spostate da `transferPages` portano così le loro voci, che `exportPages` ha scritto.

### Modello logico del PDF: `PdfDocument` / `PdfEditor` (`packages/pdfrs-editor/src/pdf-model/`)

Sopra le funzioni stateless viste finora c'è un livello di modello puro (nessun DOM, nessun riferimento a `window`/`document`), pensato per essere riusato da un front qualsiasi — anche il futuro front Vue in repo separata:

- **`PdfDocument`** (`src/pdf-model/PdfDocument.ts`) — modella *un* PDF caricato e le modifiche pagina-per-pagina non ancora confermate. `PdfDocument.open(bytes)` (async, unico modo di costruirne uno) chiama solo `page_count` — **mai** una preview in automatico. `rotatePage(id, degrees)`/`deletePage(id)`/`restorePage(id)`/`resetRotation(id)` (e le versioni di gruppo `rotatePages`/`deletePages`/`restorePages`/`resetRotations`, un passo di cronologia per tutte le pagine) aggiornano solo lo stato in memoria (una `Map`/`Set` di modifiche pendenti), nessuna chiamata wasm. `getPreview(id)`/`getPreviews()` renderizzano su richiesta esplicita (entrambi passano dal pool con `renderPagesInParallel`, la stessa logica prima duplicata nel pannello Preview di `main.ts`). `commit()` applica le modifiche pendenti (muta l'istanza, azzera lo stato pendente); `exportBytes()` fa lo stesso calcolo senza mutare, per un'anteprima del risultato finale prima di confermare.
- **`PdfEditor`** (`src/pdf-model/PdfEditor.ts`) — registro di più `PdfDocument`, con le operazioni che intrinsecamente coinvolgono più documenti (`mergeDocuments`, `splitDocument`), che non avrebbe senso modellare dentro un singolo documento. Anche la protezione con password produce nuovi documenti: `protectDocument(id, password)` registra una copia cifrata (AES-256) del documento così com'è ora, `unlockDocument(id, password)` una copia in chiaro (va bene la password di apertura o quella del proprietario; una sbagliata lancia `WrongPasswordError`). Un PDF che richiede la password per essere aperto — da file o creato così — è un `PdfDocument` *bloccato* (`isLocked()`): zero pagine, e `getBytes()`/`exportBytes()` restituiscono il file cifrato com'è. `open()` lo riconosce chiamando `is_password_protected` solo quando `page_count` dà 0, così un PDF normale non viene letto due volte. (I vecchi `PdfDocument.encrypt()`/`decrypt()`, che cifrano la baseline sul posto, lasciano un documento non più modificabile né renderizzabile: per un editor servono le copie.)

**Import di immagini**: `PdfDocument.fromImage(bytes, options)` è una **seconda factory statica** (non una sottoclasse) — converte un JPEG in PDF via `image_to_pdf` e apre il risultato come `PdfDocument` qualunque. Deliberatamente non una gerarchia di classi: una volta convertita l'immagine, non c'è nessun comportamento diverso da un `PdfDocument` aperto da un PDF vero (stesso rotate/delete/preview/commit) — l'unica cosa che cambia è *come nasce* l'istanza, e quando l'unica differenza è la costruzione, è il lavoro di una factory, non di una sottoclasse (che tra l'altro avrebbe richiesto indebolire il costruttore privato di `PdfDocument`). `PdfEditor.addImage(bytes, options)` è l'equivalente lato editor di `addDocument()`. Il vantaggio pratico: `mergeDocuments()` non sa né deve sapere se un documento viene da un PDF o da un'immagine — è la stessa identica classe.

**Il punto delicato di `commit()`**: le rotazioni pendenti sono tracciate per `id` di pagina originale, ma se nel frattempo altre pagine sono state eliminate, la posizione finale di una pagina superstite cambia. `commit()`/`exportBytes()` rimappano quindi ogni rotazione pendente dalla vecchia `id` alla **nuova posizione** (l'indice della pagina superstite dopo `compose_pdf`), prima di chiamare `rotate_pages`. Se elimini pagina 2 e vuoi ruotare l'originale pagina 3 di un documento di 4 pagine, dopo il commit la rotazione deve finire sulla pagina in posizione 2 (non 3) del documento risultante da 3 pagine.

**Undo/redo (`undo()`/`redo()`/`canUndo()`/`canRedo()`/`clearHistory()`)**: la cronologia vive in `PdfDocument`, non in `PdfEditor`, perché è lì che vive tutto lo stato mutabile. Ogni metodo che cambia qualcosa spinge prima uno snapshot su uno stack (`MAX_HISTORY = 50` passi, poi si scarta il più vecchio), e una nuova azione dopo un `undo()` svuota lo stack di redo (semantica standard).

Due scelte non ovvie:

- **Lo snapshot è dello stato *completo*, non solo di quello pendente** — include `bytes`, `pageCount` e la cache delle preview, non solo `rotations`/`deletions`/`order`. Costa pochissimo perché si copiano solo i *contenitori*: i buffer PDF e i PNG non vengono mai mutati in place (ogni operazione produce un `Uint8Array` nuovo), quindi lo snapshot ne tiene un riferimento a testa. In cambio sono annullabili anche `commit()`, `encrypt()` e `decrypt()` — proprio le operazioni dove un errore costerebbe di più — e annullarle è una pura sostituzione di riferimenti: nessuna chiamata wasm, e nessun ri-rendering, dato che la cache delle preview torna indietro insieme alla baseline a cui apparteneva.
- **Lo snapshot si registra solo se la mutazione cambia davvero qualcosa** — ogni `pushUndo()` sta *dopo* le validazioni e gli early-return già presenti (`restorePage` su una pagina non eliminata, `movePage` verso la posizione in cui la pagina già si trova, `rotatePage(id, 360)`, un `commit()` senza modifiche pendenti…). Altrimenti la cronologia si riempirebbe di passi invisibili e un `undo()` non sembrerebbe fare nulla. Per le operazioni async (`commit`/`encrypt`/`decrypt`) lo stato "prima" è catturato in anticipo ma registrato solo a chiamata wasm riuscita, così un'operazione fallita non lascia un passo fantasma.

**Metadati (`getMetadata()` / `setMetadata(patch)`)**: i metadati `/Info` sono modifiche **pendenti** come rotazioni ed eliminazioni — si accumulano in memoria e si applicano su `commit()`, quindi entrano gratis nella cronologia undo/redo. La patch è a tre stati per campo (assente = non toccare, stringa = imposta, `null` = cancella), l'unica forma che distingue "svuota l'autore" da "non parlare dell'autore".

La lettura è **lazy e cachata**: `open()` fa deliberatamente la sola chiamata `page_count` e non renderizza nulla in automatico, quindi leggere `/Info` all'apertura spenderebbe un secondo round-trip wasm per documento su un dato che la maggior parte delle sessioni non guarda mai. `getMetadata()` legge la baseline alla prima chiamata e la cachea; la cache si invalida esattamente dove si invalida quella delle preview (`commit`/`encrypt`/`decrypt`), perché dipende dalla stessa identica cosa: i byte della baseline. Entrambe viaggiano dentro `DocumentSnapshot`, così annullare un commit riporta i metadati giusti senza rileggerli.

`setMetadata()` è **async** dove `rotatePage`/`deletePage` sono sincroni, per una ragione reale: decidere se una modifica cambia davvero qualcosa richiede di sapere cosa il documento già dice, e quello sta nel PDF. Legge la baseline da sé invece di pretendere che il chiamante abbia chiamato prima `getMetadata()` — dopo un `commit()` quella cache è azzerata, e quel requisito sarebbe stato una trappola.

**Trabocchetto risolto qui**: `compose_pdf` (e `merge_pdfs`) costruiscono un `Document` nuovo di zecca e vi riportano solo `/Root` — mai `/Info`. Quindi un commit che passa da `compose_pdf` (cioè con un'eliminazione o un riordino) **cancellava i metadati come effetto collaterale**. `computeCommittedBytes()` ora, quando la sequenza delle pagine cambia, riscrive l'intera baseline dei metadati sopra le modifiche pendenti, non solo le modifiche.

**Timeline navigabile (`history()` / `goToHistoryIndex(index)`)**: ogni snapshot porta con sé un'etichetta che descrive *come si è arrivati a quello stato* ("Elimina pagina 2", "Applica modifiche (3 pagine)"), non l'azione che ne esce — così la lista è semplicemente `[stati passati…, stato corrente, stati annullati…]`, con lo stato iniziale sempre all'indice 0 ("Documento aperto"). `history()` la restituisce in ordine cronologico con `current: true` su una sola voce; l'etichetta dello stato corrente vive in un campo a parte (`currentLabel`) finché quello stato non diventa passato o futuro. `goToHistoryIndex(index)` salta a qualunque voce **rigiocando `undo()`/`redo()`** finché non ci arriva, invece di avere una propria logica di ripristino: un percorso di codice solo, niente da tenere allineato. Nell'editor questo è il riquadro "Cronologia modifiche (debug)" sotto la toolbar — una riga per passo, quella corrente evidenziata, quelle annullate in grigio, e un click salta direttamente a quello stato per quanti passi siano.

Merge e split restano **fuori** da questa cronologia: creano documenti *nuovi* invece di mutarne uno, quindi non c'è uno stato precedente da ripristinare dentro un singolo `PdfDocument` — annullare un merge sarebbe un'operazione a livello di `PdfEditor` (rimuovere il documento risultante), che è un'altra cosa.

Nota correlata: `hasPendingChanges()` conta anche un **riordino** pendente, non solo rotazioni/eliminazioni. Senza, un documento con le sole pagine riordinate risulterebbe "pulito" e `exportBytes()` restituirebbe la baseline non riordinata.

**Memoria (`PdfEditor.memoryUsage()` / `releaseMemory()`)**: un conto fatto dal modello, non dal browser (`performance.memory` c'è solo in Chromium e non vede worker e wasm; `measureUserAgentSpecificMemory` vuole il sito cross-origin isolated). Per documento (`PdfDocument.memoryUsage`): il file, la cronologia (ogni modifica applicata subito tiene il file intero com'era, con le sue miniature), le miniature PNG, le pagine grandi come bitmap (larghezza × altezza × 4), le immagini in attesa di essere messe o diventare pagine; un buffer condiviso tra stati o documenti si conta una volta. Per il motore (`engineMemory`): ogni worker riporta con ogni risposta quanto è grande la sua memoria wasm (`WorkerResponse.wasmBytes`), che cresce e non si restringe mai finché il worker vive; pool e client tengono l'ultimo valore. `releaseMemory` svuota la cronologia di ogni documento (i passi vanno persi; lo stato attuale e le modifiche in sospeso restano), chiude le pagine grandi, e ferma i worker inattivi (`stopIdleWorkers`, `restartIdleWorker`): ripartono da soli alla prossima richiesta.

**Duplicare pagine (`duplicatePages(ids)`)**: una pagina o un blocco di pagine una dopo l'altra nell'ordine mostrato; le copie vanno subito dopo il blocco (3-5 diventano 3 4 5 3 4 5). Le pagine della baseline si copiano con `compose_pdf`, che non si porta dietro l'indice (le copie non duplicano i segnalibri), e si inseriscono con `insertPages`, un solo passo di cronologia. Poi ogni copia prende quello che è in sospeso sulla sua pagina: la rotazione e le annotazioni (una copia di una firma messa su tutte le pagine diventa una firma a sé, `group: null`); il segno «da eliminare» no. Pagine non consecutive: errore.

**Testo e ricerca (`getPageText(id)` / `searchText(query, options)`)**: il motore dà i glifi di una pagina (`PreviewDocument.page_text`, un `Device` di hayro che raccoglie quello che disegnerebbe), ognuno con il suo Unicode e il riquadro in frazioni della pagina come si vede. `text-search.ts`, funzioni pure, li rimette insieme come li copierebbe un lettore: un a capo quando il glifo dopo è su un'altra riga (il centro spostato di più di mezza altezza), uno spazio quando c'è un vuoto più largo di un quinto dell'altezza e non c'è già un glifo di spazio; `glyphOf` dice da quale glifo viene ogni carattere. La ricerca confronta testo e query piegati allo stesso modo (forme di compatibilità come le legature, maiuscole e accenti se non richiesti, spazi e a capo come uno spazio, una parola spezzata da un trattino a fine riga riunita) e restituisce per ogni occorrenza i riquadri dei glifi, uno per riga, e il testo intorno. `getPageText` legge nel pool, una volta per pagina e baseline; `searchText` va a gruppi di 8 pagine, con `onPage` per l'avanzamento e `signal` per fermarla. Le pagine segnate da eliminare sono comprese: l'app le mostra in grigio.

**Oscurare (`addRedaction` / `markMatches` / `removeRedaction` / `applyRedactions`)**: i segni sono modifiche in sospeso e annullabili, come le annotazioni, così si controllano prima di distruggere qualcosa; `markMatches` segna in un passo tutte le occorrenze di una ricerca, con un margine. `applyRedactions` li applica subito (`redact_pdf` nel motore, build `full`) come un solo passo annullabile, e restituisce il rapporto; rifare la ricerca dopo mostra cosa è rimasto. I segni non applicati si applicano comunque in `editedBaseline`, quindi al commit e all'esportazione: un file non si scrive mai con quello che coprono ancora dentro. Vanno dopo le rimozioni di immagini (gli id sono di quella baseline) e prima delle annotazioni (aggiunte dall'utente sopra). La cronologia tiene in memoria il file com'era, mai su disco.

**Confrontare due versioni (`compareDocuments(a, b)` / `diffPages(a, page, b, page)`)**, in `src/compare/`, sulle baseline dei due documenti. Ogni pagina disegnata a scala 0,15 diventa un'impronta: grigi 32×32 e un hash del PNG («identica»). `align.ts` le allinea con Needleman-Wunsch (una coppia costa quanto le impronte sono diverse, una pagina senza coppia `GAP_COST`): così una pagina cambiata resta in coppia con la sua versione vecchia invece di risultare tolta e aggiunta, come farebbe una sottosequenza comune. Oltre un milione di celle si accoppia per posizione. `diff-raster.ts` (funzione pura) trova dove una coppia cambia: pixel con un canale spostato di più di 40, contati in celle di 8 pixel, celle cambiate allargate di una e raggruppate in rettangoli. `diffPages` disegna le due pagine con il pool (bitmap) e le confronta; pagine di misura diversa si segnalano e basta. Le differenze del testo verranno con `getPageText`.

**Moduli (`getForm()` / `setFieldValue(name, value)` / `flattenForm(names?)`)**: il motore legge il modulo con `read_form` (una volta per baseline: la cache è legata ai byte, quindi ogni operazione che li cambia la fa rileggere, senza doverla azzerare a mano) e lo compila con `fill_form`. I valori sono modifiche **pendenti**, come i metadati: stanno in `pendingFieldValues` (nello snapshot, quindi annullabili), chiave il nome completo del campo, che resta stabile anche quando un commit rinumera gli oggetti. `setFieldValue` controlla il valore come farà il motore (sola lettura, opzioni, `maxLen`, stati delle caselle) e lo normalizza (`true` di una casella diventa il suo stato acceso); rimettere il valore del file toglie la modifica pendente. Modifiche consecutive allo stesso campo sono **un solo passo** di cronologia: se l'ultimo passo è `fillField` dello stesso campo e non c'è niente da rifare, si aggiorna quello (con una nuova `revision`, quindi «non salvato»). `computeCommittedBytes` (e `exportPages`, attraverso `editedBaseline`) applica `fill_form` per primo: aggiunge oggetti senza rinumerare, quindi rimozioni di immagini e annotazioni dopo trovano ancora i loro. `insertPages` non tocca i valori pendenti: `merge_pdfs` rinomina solo i campi in arrivo che si scontrano (`nome_2`). `flattenForm` è immediata come la filigrana: applica i valori pendenti dei campi appiattiti e chiama `flatten_form`. `canFillForm()` è falso su un file con restrizioni che non permettono né di compilare né di annotare; `setFieldValue` allora rifiuta.

**Salvato o no (`hasUnsavedChanges()` / `markSaved()`)**: `hasPendingChanges()` non basta a dire «non salvato», perché non vede le modifiche già scritte nella baseline (una filigrana, un'immagine spostata, pagine inserite) e torna `false` dopo un commit. Ogni stato ha quindi un numero, `revision`: uno nuovo a ogni passo di cronologia (`recordSnapshot`), salvato nello snapshot e rimesso da `undo()`/`redo()`. `markSaved()` ricorda il numero dello stato che `exportBytes()` ha appena scritto, e `hasUnsavedChanges()` dice se lo stato corrente è un altro. Il documento appena aperto è salvato; tornare indietro fino allo stato salvato lo rende di nuovo salvato; un commit di uno stato salvato resta salvato, perché `exportBytes()` scrive gli stessi byte prima e dopo. Conta solo l'ultimo salvataggio: uno stato salvato prima non lo è più. Aprire o chiudere un ramo dell'indice non è un passo e non cambia ciò che si scarica senza altre modifiche, quindi non tocca lo stato. L'app lo usa per l'indicatore «non salvato» e l'avviso alla chiusura (piano 1, `docs/piani/01-app-del-sistema.md`).

**Cache delle preview**: `getPreview`/`getPreviews` tengono una `Map<string, Uint8Array>` interna, chiave `${id}:${scale}`. Le renderizzazioni sono cachate perché dipendono solo dai byte della baseline corrente, **mai** dalle modifiche pendenti — `getPreview` renderizza sempre la pagina così com'è nella baseline (vedi sopra), quindi `rotatePage`/`deletePage`/`restorePage`/`resetRotation` non devono invalidare nulla: la stessa card resta valida, cambiano solo i metadati (`pendingRotation`/`markedForDeletion`) che vengono ricalcolati al volo a ogni chiamata, indipendentemente dalla cache. Solo un cambio della baseline stessa la invalida (`this.previewCache.clear()` in `commit()`, `encrypt()`, `decrypt()`). `getPreviews()` riusa quello che è già in cache e chiede al worker/pool solo le pagine effettivamente mancanti (`renderPagesInParallel` accetta un elenco di numeri di pagina arbitrario, non necessariamente contiguo, proprio per questo).

**Perché non una cache globale**: la cache è per-istanza, non condivisa tra `PdfDocument` diversi. Un tentativo di cache globale keyed per contenuto richiederebbe un hash semantico del content stream risolto di ogni pagina (indipendente dalla rinumerazione degli oggetti che `compose_pdf`/`merge_pdfs` fanno), più una strategia di eviction per non crescere all'infinito — complessità reale per un beneficio limitato a pochi casi. Invece, dove serve davvero (il merge, sotto), `mergeDocuments()` **trasferisce miratamente** le entry già calcolate invece di condividerle globalmente: `PdfDocument` espone due metodi `@internal` non pensati per uso generico — `cachedEntriesForPage(id)` (legge tutte le entry cachate per una pagina, a qualunque scala) e `primeCache(id, scale, png)` (ne inserisce una) — usati solo da `PdfEditor.mergeDocuments()`, che sa già esattamente quale pagina del risultato corrisponde a quale (documento sorgente, pagina originale) dato che `merge_pdfs` concatena le pagine di ogni sorgente in ordine. Verificato con la stessa prova di uguaglianza di **riferimento** usata altrove (`mergedPreviews[0].png === aPreviews[0].png`): se il trasferimento non fosse avvenuto, il rendering sarebbe stato rifatto da capo e avrebbe prodotto un `Uint8Array` diverso, anche a parità di contenuto.

**`getPreviews(scale, options)`** accetta anche due opzioni, entrambe pensate per i documenti grandi:

- **`onProgress?: (done: number, total: number) => void`** — chiamato dopo ogni pagina completata (anche le cache hit contano come "fatte" all'istante, così una barra di avanzamento riflette davvero quante pagine sono pronte, non solo quelle effettivamente renderizzate). Con più worker le pagine completano fuori ordine, quindi `done` avanza a scatti non uniformi — non un progresso lineare nel tempo, ma comunque un conteggio reale, non simulato.
- **`range?: { start, end }`** (1-indicizzato, inclusivo) — renderizza solo una finestra del documento invece di tutte le pagine. Si appoggia alla stessa cache e alla stessa logica "solo le mancanti" di sopra: chiedere due finestre che si sovrappongono non rirenderizza le pagine già viste. Un range che esce dai limiti del documento fa fallire la chiamata esplicitamente invece di essere silenziosamente troncato.

Nell'editor la barra di avanzamento **non** è un `<progress>` in fondo alla pagina, ma un riempimento verde sulla pill del documento nella doclist, subito sotto l'area di drag & drop (`<pdf-editor-app>`): `<pdf-document-view>` non mostra nulla da sé, dispatcha solo un evento `preview-progress` `{ done, total }` a ogni tick di `onProgress` (in `refresh()`); `<pdf-editor-app>` lo intercetta e aggiorna la larghezza (`%`) di un `div.fill` posizionato dietro checkbox/etichetta nel `<li>` corrispondente al documento attivo. A rendering completato (`done === total`), la pill resta riempita al 100% e prende un bordo verde (`.render-done`) — non sparisce, è il feedback di completezza richiesto. Quel bordo/riempimento resta finché non parte un nuovo rendering sullo stesso documento (es. dopo un altro `commit()`), che lo azzera e lo ricostruisce da capo.

**Punto delicato**: `document-committed` (dispatchato da `<pdf-document-view>` dopo il proprio `refresh()` interno al commit) fa ricostruire l'intera doclist (`renderDocList()`, nuovi `<li>` da zero) — il che perderebbe subito lo stato "completato" appena raggiunto. Il gestore di quell'evento in `<pdf-editor-app>` quindi marca esplicitamente come "done" la pill del documento attivo subito dopo la ricostruzione, invece di aspettarsi che sopravviva alla ricostruzione da sola — **tranne** sopra `VIRTUAL_SCROLL_THRESHOLD` (vedi sotto), dove quella pill non va mai marcata "done".

**Undo/redo nella UI**: i pulsanti "Annulla"/"Ripeti" nella toolbar di `<pdf-document-view>` rispecchiano `canUndo()`/`canRedo()` (disabilitati quando non c'è niente da fare), e le scorciatoie `Cmd/Ctrl+Z` / `Cmd+Shift+Z` / `Ctrl+Y` sono registrate su `window`, non sullo shadow root: con il focus sul body — il caso normale mentre si guarda la griglia — l'evento da tastiera non arriverebbe mai al sottoalbero del componente. Il listener ignora gli eventi originati da un campo editabile e viene rimosso in `disconnectedCallback`. A differenza di rotate/delete (che aggiornano la singola card), un passo di cronologia richiede un `refresh()` completo: può essere un riordino o un commit annullato, che cambiano tutta la griglia e il numero di pagine. Il re-render è comunque istantaneo perché la cache delle preview torna indietro con lo snapshot; se il numero di pagine è cambiato viene rilanciato `document-committed`, così la doclist esterna si ridisegna con il conteggio giusto.

**Pannello metadati**: un secondo `<details>` in `<pdf-document-view>`, sopra la cronologia. I valori si caricano all'**apertura** del pannello (evento `toggle`), non a ogni `refresh()` — è ciò che rende utile la lettura lazy del modello: chi non lo apre non paga mai la chiamata wasm. Le modifiche arrivano al modello su `change`, **non** su `input`: altrimenti ogni tasto premuto diventerebbe un passo di cronologia, mentre ogni altra modifica dell'editor è un passo per azione deliberata. Un campo svuotato significa "cancella la chiave", non "salva una stringa vuota" (l'intento di gran lunga più comune, anche se il PDF saprebbe distinguerli). I campi con una modifica non confermata prendono un bordo blu, così si vede cosa scriverebbe "Conferma modifiche". Dopo un undo/redo o un salto nella cronologia il pannello si risincronizza da solo, **saltando il campo che ha il focus** per non sfilare il testo da sotto le dita di chi sta scrivendo.

### Scroll virtuale nell'editor sopra soglia (`VIRTUAL_SCROLL_THRESHOLD`)

`refresh()` in `<pdf-document-view>` sceglie tra due strategie in base a `doc.getPageCount()`:

- **Sotto `VIRTUAL_SCROLL_THRESHOLD`** (24 pagine) — invariato: `getPreviews()` eager su tutte le pagine, con `onProgress` che alimenta la pill come descritto sopra.
- **Sopra soglia** (`refreshVirtual()`) — crea subito una `<pdf-page-card>` segnaposto per ogni pagina (`card.data = info`, solo metadati `PageInfo`, nessun `png` — vedi sotto), poi osserva ogni card con un `IntersectionObserver` (`rootMargin: "600px 0px"`, per precaricare un po' prima che la card sia davvero visibile). Quando una o più card entrano in vista, le loro posizioni finiscono in un batch (`pendingPositions`, svuotato al prossimo microtask con `queueMicrotask` — così più card che entrano in vista nello stesso frame diventano una sola raffica di chiamate, non una per card) raggruppato in run contigue (gap massimo `MAX_RANGE_GAP` = 3 posizioni: uno scroll che salta da pagina 1 a pagina 100 diventa due chiamate separate, non una che renderizza anche le 98 pagine di mezzo). Ogni run diventa una chiamata `getPreviews(scale, { range })`, che riusa la cache e la logica "solo le mancanti" già esistenti — per questo scorrere avanti e indietro non rirenderizza nulla di già visto. Una volta che una card riceve il suo PNG, viene tolta dall'observer (`unobserve`).
- **Niente evento `preview-progress` nel percorso virtuale**: questo documento non è mai stato pensato per "finire di renderizzare tutto insieme", quindi non emette mai quell'evento — la pill del documento in `<pdf-editor-app>` resta quindi neutra (nessun riempimento, nessun bordo verde), invece di mostrare un falso 100%. `<pdf-editor-app>` rinforza esplicitamente questo comportamento: il gestore di `document-committed` controlla `pageCount > VIRTUAL_SCROLL_THRESHOLD` prima di marcare una pill "done", proprio per non farlo per errore dopo un commit su un documento grande.
- **`disconnectedCallback()`** disconnette l'`IntersectionObserver` quando il componente viene rimosso, e `refresh()` disconnette sempre quello (eventuale) del giro precedente prima di procedere — altrimenti un observer vecchio continuerebbe a osservare card ormai sostituite.

**Card segnaposto senza PNG**: `<pdf-page-card>` accetta ora `card.data` di tipo `PagePreview | PageInfo` (rinominato da `card.preview`, che accettava solo `PagePreview`) — se l'oggetto ha un campo `png` mostra l'immagine come sempre, altrimenti mostra un rettangolo grigio pulsante (`.thumb--pending`) al suo posto. Rotazione/eliminazione funzionano comunque su una card ancora senza immagine, perché quelle azioni dipendono solo dall'`id` della pagina, mai dal suo bitmap.

**Verifica** (`www/e2e/editor.mjs`): usa `many_pages.pdf` (30 pagine, sopra soglia) con un viewport ridotto ad hoc (`page.setViewportSize({width: 380, height: 320})`, poi ripristinato) per rendere l'ultima pagina genuinamente fuori vista — verifica che tutte le 30 card segnaposto esistano subito, che l'ultima pagina non abbia ancora un PNG prima dello scroll, che `scrollIntoView()` su quella card ne causi il rendering, e che la pill del documento resti neutra (nessun riempimento, nessun bordo) per tutta la durata.

Lo stesso pattern è integrato anche nel pannello **Preview** del banco di prova a basso livello (`main.ts`), che non passa da `PdfDocument` ma chiama `page_count`/`render_page_preview`/`renderPagesInParallel` direttamente: un `<progress id="preview-progress">` si riempie a ogni pagina completata (nel ramo sequenziale come in quello col pool) e lo stato testuale mostra "Rendering anteprime… (n/m)" finché non è finito.

**Trabocchetto incontrato integrandolo**: `smoke.mjs` aveva un helper `waitForSettledStatus` che considerava "impostato" qualsiasi testo diverso da `"In corso…"` — con gli stati intermedi "Rendering anteprime… (n/m)" questo faceva risultare il test "concluso" alla prima pagina renderizzata, non a rendering finito. Corretto controllando esplicitamente che il testo inizi per `"Fatto"` o `"Errore"` (gli unici stati davvero terminali), non un generico "non è più In corso…". Tienilo a mente se aggiungi un altro pannello con stati di stato intermedi.

**Verifica** (`www/e2e/pdf-model.mjs`, `pnpm test:model`): stesso pattern di `smoke.mjs` (avvia Vite da solo, Chromium headless via Playwright), ma pilota le classi direttamente tramite una paginetta di solo test (`www/model-test.html` + `src/model-test-entry.ts`, che espone `window.__pdfModel = { PdfDocument, PdfEditor }`) invece che attraverso `index.html` — queste classi non hanno una UI propria. Copre, tra gli altri, il caso della rimappatura sopra: elimina una pagina, ruota un'altra, fa il commit, e verifica **concretamente** (non solo "non è andato in errore") che la rotazione sia finita sulla pagina giusta confrontando le dimensioni (larghezza/altezza) del PNG renderizzato prima e dopo — se `hayro` rispetta `/Rotate` (lo fa), una pagina ruotata di 90° ha dimensioni invertite rispetto all'originale. Copre anche la cache: la prova che una preview viene **davvero** servita dalla cache (non solo che il contenuto sembra uguale) è l'uguaglianza di **riferimento** dello stesso `Uint8Array` tra due chiamate (`first.png === second.png` dentro `page.evaluate`) — un rendering rifatto da capo produrrebbe sempre un nuovo `Uint8Array`, anche a parità di contenuto. E copre l'import immagini: `PdfEditor.addImage()` seguito da `mergeDocuments()` con un PDF vero, poi un `getPreview()` sul risultato — la prova che l'unione ha prodotto un documento *renderizzabile* (non solo strutturalmente valido), cioè che `Document::compress()` non ha corrotto il JPEG incorporato.

**Collegato anche alla UI**: la dropzone di `<pdf-editor-app>` accetta ora sia PDF che JPEG (`accept="application/pdf,image/jpeg"`; filtro lato JS in `pdf-io.ts`, `isPdf`/`isJpeg`, passato come parametro opzionale a `setupFileInput` — che di default resta PDF-only per gli altri pannelli). In `addFiles()`, un file JPEG passa da `editor.addImage()` invece che `editor.addDocument()`; da lì in poi appare nella lista documenti come un PDF qualunque (checkbox per il merge incluso) — non serve nessuna UI speciale per "unire immagini e PDF insieme", è la stessa lista, la stessa checkbox, lo stesso pulsante "Unisci i documenti selezionati".

Non collegato inizialmente a `main.ts`/`index.html` — quel collegamento visivo è la tab **Editor** descritta subito sotto.

### Editor visivo con Web Components (`src/webcomponents/`, tab "Editor")

Sopra `PdfDocument`/`PdfEditor` c'è un esempio con **Web Component nativi** (Custom Elements + Shadow DOM, nessun framework) che li wrappa visivamente — un'anteprima concreta di come un frontend reale (il futuro front Vue) potrebbe farlo, dato che i custom element si usano da qualunque framework, Vue incluso.

- **`<pdf-editor-app>`** (`pdf-editor-app.ts`) — crea e possiede una `PdfEditor`. Dropzone per aprire uno o più PDF, lista dei documenti aperti (con checkbox per selezionarli e unirli via `mergeDocuments`), e il documento attivo mostrato tramite `<pdf-document-view>`.
- **`<pdf-document-view>`** (`pdf-document-view.ts`) — wrappa un singolo `PdfDocument`: renderizza `getPreviews()` come una griglia di `<pdf-page-card>`, gestisce gli eventi `page-action` che risalgono da esse chiamando `rotatePage`/`deletePage`/`restorePage` sul documento, ed espone i pulsanti "Conferma modifiche" (`commit()`), "Scarica anteprima risultato" (`exportBytes()`) e "Scarica documento" (`getBytes()`).
- **`<pdf-page-card>`** (`pdf-page-card.ts`) — una singola card pagina: mostra il PNG, applica la rotazione pendente **via CSS** (`transform: rotate(...)`) invece di richiederla di nuovo al modello — coerente con la scelta di design di `PdfDocument.getPreview()` (vedi sopra: la preview non riflette le modifiche pendenti nel bitmap, solo nei metadati) — e mostra un overlay per le pagine marcate per l'eliminazione. Non tocca mai `PdfDocument` direttamente: dispatcha eventi `page-action` e `page-reorder` (`bubbles: true, composed: true` per attraversare i confini di ogni shadow root) e lascia che sia `<pdf-document-view>` a decidere cosa fare.

**Punto pratico**: ruotare/eliminare/riordinare una pagina nell'editor non fa **nessuna** chiamata wasm — sono mutazioni locali su `PdfDocument` (`Map`/`Set`/array in memoria), quindi la card si aggiorna all'istante (il riordino richiama `refresh()`, ma essendo tutte le pagine già in cache è comunque praticamente istantaneo, non un vero re-render). Solo `commit()` (via `compose_pdf`/`rotate_pages`) e l'apertura iniziale (`page_count` + `getPreviews()`) toccano davvero il worker/wasm.

**Riordino via drag & drop**: `<pdf-page-card>` è draggable con la API HTML5 Drag and Drop nativa (`dragstart`/`dragover`/`drop`), non con gestione manuale dei puntatori. Il `draggable="true"` viene impostato in `connectedCallback()`, **non nel costruttore** — lo spec dei Custom Element vieta esplicitamente di impostare attributi nel costruttore (side effect osservabile prima che l'elemento sia collegato al documento); farlo lì fa fallire `document.createElement` con `"The result must not have attributes"` per **ogni** istanza creata dopo la prima, un errore facile da non collegare alla causa vera.

Il riordino si applica **live durante il drag**, non solo al rilascio: ogni card in hover dispatcha `page-drag-over` con `{draggedId, targetId}` (non `page-reorder` al `drop` come nella prima versione), e `<pdf-document-view>` chiama subito `doc.movePage()` — la logica di riordino vera vive in `PdfDocument` (campo `order`, permutazione dei numeri di pagina originali), non nel componente. Una nota tecnica sulla API nativa: `dataTransfer.getData()` è leggibile solo durante `dragstart`/`drop`, **non** durante `dragover` (restrizione di sicurezza del browser) — quindi l'id della pagina trascinata è tenuto in una variabile a livello di modulo (`activeDragId` in `pdf-page-card.ts`, valida perché può esserci un solo drag attivo alla volta), non letto dal `dataTransfer` a ogni `dragover`.

Lo spostamento visibile delle card mentre trascini usa la tecnica **FLIP** (First / Last / Invert / Play, in `handlePageDragOver`): prima di riordinare, registra la posizione (`getBoundingClientRect()`) di ogni card; riordina i nodi DOM veri (`grid.appendChild` su un nodo già presente lo sposta, non lo duplica) per riflettere il nuovo ordine del modello; poi, per ogni card la cui posizione è cambiata, la salta istantaneamente indietro alla posizione di partenza via `transform` (con `transition: none`) e, al frame successivo, rimuove il transform lasciando che la `transition` la porti fluidamente alla posizione reale — è quello che dà l'effetto "le altre pagine si spostano per farti spazio" invece di uno scatto secco solo al rilascio.

Registrati una sola volta con un side-effect import (`import "./webcomponents"` in `main.ts`) prima che i tag vengano usati nel markup di `index.html` (tab "Editor" → `<pdf-editor-app></pdf-editor-app>`).

**Verifica** (`www/e2e/editor.mjs`, `pnpm test:editor`): stesso pattern delle altre suite, ma attraversa gli shadow root reali (`el.shadowRoot.querySelector(...)`) invece del DOM normale. Copre il flusso completo: apertura di due documenti, drag & drop reale tramite `locator.dragTo()` di Playwright (non un evento sintetico — un vero `DataTransfer`), rotazione + eliminazione (verificate come stato locale, non come chiamate), commit (il conteggio pagine scende), merge dei due documenti — con la rotazione committata sulla prima pagina ancora visibile nel documento unito finale, prova che sopravvive all'intera pipeline (rotate pendente → commit → merge) — l'import di un JPEG unito a un PDF vero (una pagina in più nella griglia, renderizzata correttamente) — e infine la barra di avanzamento sulla pill: apre `ten_pages.pdf` e verifica che il riempimento della pill cresca durante il rendering (`0% < width < 100%`) e che finisca marcata "done" (riempimento al 100% + `.render-done`) una volta completato. Il test del riordino a livello di modello (rimappatura della rotazione sulla pagina spostata dopo `commit()`) vive invece in `pdf-model.mjs`, più mirato e senza bisogno di un vero drag.

### Nota su Vite e i pacchetti collegati

`www/vite.config.ts` imposta `server.fs.allow: [".."]`. Senza questa opzione, Vite risponde `403` quando la pagina prova a caricare i sorgenti di `../packages/pdfrs-editor` o i file di `../pkg-npm`, perché stanno fuori dalla root del progetto `www/`.

## Package manager

Il progetto usa **pnpm** (non npm né yarn), sia per `www/` sia per `packages/pdfrs-editor/`: `pnpm install` per installare, `pnpm add -D <pacchetto>@latest` per aggiornare. Ogni cartella ha il suo lockfile.
