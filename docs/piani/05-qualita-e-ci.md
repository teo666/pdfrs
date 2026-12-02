# Piano 5 — Qualità: refactor, manopola delle firme, e2e multi-browser, CI, dimensioni

`APP` = `pdfrs-app`, `ENG` = `pdfrs`.

Cinque cose da sapere prima:
- **La CI dell'app non lancia nessun e2e.** `pages.yml` e `release.yml` fanno solo `pnpm test:unit --run`.
- **`playwright.config.ts:46-63` dichiara già `firefox` e `webkit`**, ma sulla macchina c'è solo `chromium-1208`.
- **`cargo fmt --check` in pdfrs oggi fallisce**: 437 differenze in circa 20 file (in testa `stamp.rs`, `images.rs`, `image_edit.rs`, `watermark.rs`).
- **Dimensioni**: wasm `core` 1,21 MB (497 KB gzip), `full` 4,87 MB (1,96 MB gzip), JS dell'app un solo chunk da 555 KB (168 KB gzip), `dist/` 6,8 MB, zip dell'estensione 2,67 MB.
- **Modifiche non committate in entrambi i repo** (vedi piano 0): chiuderle prima di aprire branch.

---

## 1. Dividere `editor.ts` e `PageViewer.vue`

### Obiettivo
File sotto le 300–400 righe, comportamento identico. L'API pubblica dello store resta uguale: 28 file usano `useEditorStore`.

### Stato attuale: `src/stores/editor.ts` (1790 righe)
Un solo setup store (`:316`) che restituisce circa 95 chiavi (`:1691-1789`).

| Area | Righe |
|---|---|
| Tipi e costanti | 45-314 (ImagePage, preferenze in localStorage, ToolId, DocumentState, DocumentInternals) |
| Nucleo dei documenti | 317-332, 400-472 (`urlFor`, `sync`), 786-941 (`register`, `openFiles`, `rename`, `select`, `close`, `edit`, `runBusy`, `commit`), 1476-1479, 1687-1689 |
| Dati del PDF | 474-541 (struttura, permessi), 591-709 (immagini del PDF), 711-740 (proprietà) |
| Pagine e selezione | 543-589 (`revealPage`, pagine foto), 905-923, 1112-1194 (inserimenti, filigrane, etichette), 1225-1285 |
| Libreria e annotazioni | 334-338, 389-393, 758-784 (`syncAnnotations`), 943-1010, 1031-1073 |
| Operazioni tra documenti | 343-344, 1014-1029, 1075-1110 (merge), 1201-1223 (`transferPages`), 1287-1386 (impose, split, extract), 1388-1474 (protect, compress, unlock) |
| Miniature e render | 367-384 (scala), 742-756 (`dropPreviews`), 1481-1655 (coda e background), 1674-1685 (`renderPage`) |
| Visualizzatore e strumenti | 386-398, 1014-1021, 1657-1672 |

La cronologia sono tre righe (912-915): va con le pagine. Il nodo è `sync()` (`:431-472`), che chiama `syncAnnotations`, `syncPhotoPages`, `dropPreviews`, `scheduleBackground` e i quattro `refresh*`. Dipendenze incrociate: `select` azzera `viewerPageId`; `close` tocca `mergePicks`; `impose`, `split` e `protect` chiudono `activeTool`.

### Scelte
- **A. Più store Pinia**: cicli tra store, test da riscrivere, più `useXStore` nei componenti. Sconsigliata.
- **B (raccomandata). Uno store facciata composto da moduli.** `src/stores/editor/index.ts` (l'import `@/stores/editor` resta valido). La facciata chiama factory `createX(ctx)` e restituisce le stesse chiavi.
  - `ctx` condiviso: `editor`, `internals`, `documents`, `activeId`, `active`, `stateOf`, `report`, `notify`, `edit`, `runBusy`, `register`, `select`, `sync`.
  - **Regola contro i cicli**: i moduli importano solo `types.ts`, `preferences.ts`, `@/lib/*`, `@/i18n`, `pdfrs-editor`; mai un altro modulo né `index.ts`. Le chiamate tra aree passano da un oggetto `api` riempito dopo la creazione (`ctx.api.dropPreviews(...)`), così `sync` tiene lo stesso ordine. Eventualmente `import/no-cycle` in oxlint.
- File: `types.ts`, `preferences.ts` (45-110, 352-376, `perSheet`), `core.ts`, `previews.ts`, `pages.ts`, `annotations.ts`, `documentData.ts`, `derived.ts`, `viewer.ts`.

**`PageViewer.vue` (890 righe)** — da estrarre:
- `usePageRender(props)`: 181-311 e 428-446 (`shown`, `error`, `stage`, ResizeObserver, `box`, `zoom`, `neededScale`, token delle richieste, cache dei vicini).
- `usePendingPlacement`: 50-69 e 313-338.
- `ViewerHeader.vue`: 464-544. `PhotoPageBar.vue`: 621-686 + logica a 86-111. `AnnotationBar.vue`: 688-757. `PdfImageBar.vue`: 760-840, con `usePdfImageSelection` (113-179). `TextEditPanel.vue`: 844-866 e 340-370.
- Tastiera (374-426), Esc (418-426) e frecce (870-888) restano nel componente. Obiettivo: circa 300 righe.

### Passi (ogni PR mergiabile da sola)
1. **Rete di sicurezza**: test che fissa le chiavi pubbliche dello store (`Object.keys(store)` filtrato e ordinato contro una lista scritta a mano). S.
2. **Solo spostamento**: `editor.ts` → `editor/index.ts`, tipi e costanti in `types.ts` e `preferences.ts` con re-export. S.
3. **`core.ts` + `ctx` + `previews.ts`**: il passo delicato (`sync`, `dropPreviews`, watch su `previewScale`). M.
4. `annotations.ts`. S.
5. `documentData.ts`. S.
6. `pages.ts`. S.
7. `derived.ts` e `viewer.ts`: la facciata resta solo composizione. M.
8. PageViewer 1: `usePageRender`, `usePendingPlacement`. M.
9. PageViewer 2: i quattro componenti barra/pannello. M.

### Verifica
- Ogni PR: `pnpm test:unit --run`, `pnpm type-check`, `pnpm lint`, `pnpm test:e2e --project=chromium`.
- `editor-store.spec.ts` invariato (`vi.mock('pdfrs-editor')` vale per qualunque modulo).
- Gli e2e coprono il visualizzatore: frecce (`e2e/editor.spec.ts:279`), firma e manopola (`:451`), immagini spostate e ruotate (`:1291`, `:1357`), testo (`:984`).
- Nessun test cambia nei passi 2-9; il diff è quasi solo spostamenti (`git diff --color-moved`).

### Dimensione
L in totale: 7 PR per lo store, 2 per il visualizzatore.

---

## 2. TODO 16 — manopola di rotazione delle firme

### Obiettivo
La manopola di una firma segue la regola delle immagini del PDF: sopra il riquadro di norma, dentro i riquadri alti più di metà pagina, sotto quelli entro il 12% dall'alto.

### Stato attuale
- `AnnotationLayer.vue`: `:199-214` manopola fissa a `-top-7`; `:122-129` angolo sempre `+ 90`; `:215-220` etichetta dei gradi fissa a `-top-14`.
- `ImageLayer.vue`: `:62-69` `knobAt` (`height > 0.5` → dentro, `y < 0.12` → sotto); `:127-129` offset `±90`; `:259-282` markup con `flex-col-reverse` e `-bottom-10`; `:339-346` etichetta.

### Scelte
- **Niente composable**: la regola è una funzione pura in `src/lib/box.ts` (test in `box.spec.ts`): `knobPlacement({ y, height }): 'above' | 'inside' | 'below'`, `knobAngleOffset(at)`.
- Un piccolo `RotateKnob.vue` (props `at`, `label`, `value`, `title`; emette `pointerdown`, `dblclick`, data-attribute) al posto del markup duplicato.
- Per le firme l'altezza è `heightOf(annotation, boxOf(annotation))` (`AnnotationLayer.vue:48`).
- Limite comune, per dopo: la regola non tiene conto della rotazione in sospeso della pagina né della rotazione propria della firma.

### Passi
1. `knobPlacement` e `knobAngleOffset` in `lib/box.ts` con test; ImageLayer li usa (`:67-69`, `:129`).
2. `RotateKnob.vue` usato da ImageLayer, senza cambi di comportamento.
3. AnnotationLayer: `RotateKnob` con `at = knobPlacement({ y: box.y, height: heightOf(...) })`; offset `:126-127` → `knobAngleOffset(at)`; etichetta sotto quando la manopola è sotto.
4. e2e: firma in cima alla pagina → `[data-rotate]` sotto il riquadro e la firma ruota; firma alta → manopola dentro.

### Dimensione
S, una PR (o due con `RotateKnob` separato).

---

## 3. TODO 17 — e2e su Firefox e WebKit

### Obiettivo
Gli e2e dell'app su Chromium, Firefox e WebKit, in locale e in CI; quelli di `www/` almeno su Chromium e Firefox.

### Stato attuale
- Configurazione: i tre progetti ci sono (`playwright.config.ts:46-63`); `workers: 1` e `retries: 2` in CI (`:26-29`); in CI il webServer è `pnpm preview` su 4173, serve `dist/`.
- Solo Chromium, con motivo: `extension.spec.ts:15` (estensione), `website.spec.ts:20` (`context.serviceWorkers()` esiste solo su Chromium).
- `editor.spec.ts` (40 test, niente CDP), punti a rischio: `DataTransfer`/`DragEvent` sintetici (`:210-273`) e `dragTo` (`:286`), fragili su WebKit/Linux; `OffscreenCanvas.convertToBlob` (`:811`); il test da 900 pagine con 60 s (`:195`); `afterEach` che vieta ogni `console.error` (`:97`); `Desktop Safari` con `deviceScaleFactor` 2 (il visualizzatore disegna al doppio, `PageViewer.vue:219`).
- Requisiti: SIMD wasm (Firefox 89, Safari 16.4); module worker (`create-pdfrs-worker.ts:55`; Firefox 114, Safari 15); OffscreenCanvas 2D (`src/lib/images.ts:34,71,130`; Firefox 105, Safari 16.4); `requestIdleCallback` manca in WebKit ma c'è il fallback (`editor.ts:1535`). Playwright 1.65 li soddisfa.
- `www/`: `smoke.mjs:7,102`, `pdf-model.mjs:8,42`, `editor.mjs:10,44` importano `chromium` in modo fisso; `pool-policy-bench.mjs:23` sa già fare `--firefox`.

### Scelte
- **CI: matrice per browser**, `fail-fast: false`, nel container `mcr.microsoft.com/playwright:v1.65.0-noble` (browser e dipendenze già dentro); uno step controlla che la versione combaci con `@playwright/test`.
- **Motore compilato una volta**: una job `engine` carica `pkg-npm` come artifact; le job e2e lo scaricano e saltano Rust (input `build-wasm: false` in `.github/actions/engine`). Anche `e2e/big-pdf.ts:7` legge `../pdfrs/pkg-npm/core`.
- **Quando**: Chromium su ogni PR; Firefox e WebKit su PR, push su main e notturna. Se le PR diventano lente, Firefox e WebKit solo su main e notturna.

### Passi
1. In locale: `pnpm exec playwright install firefox webkit`; `--project=firefox`, poi `webkit`; ogni test rotto si corregge o diventa `test.fixme(browserName === 'webkit', '<motivo>')` con una issue (mai `skip` senza motivo); `test.slow()` sui pesanti; README.
2. Reporter in CI: `[['github'], ['html', { open: 'never' }]]`, report caricato solo se fallisce.
3. `.github/workflows/e2e.yml`: job `engine` + job `e2e` con matrice `[chromium, firefox, webkit]` (download, `pnpm install`, `pnpm build-only`, `pnpm test:e2e --project=$browser`); `concurrency` con cancel-in-progress.
4. `www/`: `PW_BROWSER` (o `--browser`) nei tre script; nella CI di pdfrs Chromium + Firefox; WebKit dopo.

### Verifica e dimensione
Tre run verdi di fila per browser; tempi annotati nella PR. L in totale: PR1 correzioni per i browser (M), PR2 workflow (S), PR3 `www` (S). Stime: engine 3–6 min a freddo, 2 a caldo; job e2e in parallelo, 8–15 min ciascuna.

---

## 4. CI per il repo pdfrs

### Obiettivo
Ogni PR controlla formattazione, lint, test nativi, le due build wasm, i test wasm-bindgen, il modello e `www/`.

### Stato attuale
- Niente `.github/`, `rust-toolchain.toml`, `rustfmt.toml`, `clippy.toml`.
- Comandi in `docs/development.md`; build completa `scripts/build-npm-package.sh`.
- `.cargo/config.toml` attiva `+simd128` per wasm32 (vale anche per `wasm-pack test`).
- `tests/web.rs`: 29 test, `cfg(target_arch = "wasm32")`, senza feature gate (va lanciato con le feature di default, `full`).
- `www/package.json`: `test:e2e`, `test:model`, `test:editor`; ognuno avvia il suo Vite ed esce ≠ 0 se fallisce (`smoke.mjs:438`).
- `packages/pdfrs-editor`: `type-check`, nessun test unitario.

### Scelte
- **Prima una PR solo `cargo fmt`**, meccanica; senza, `fmt --check` è rosso dal primo giorno.
- **`clippy -D warnings`**: misurare prima quanti avvisi ci sono; correggerli o partire senza `-D` e stringere dopo.
- **`rust-toolchain.toml`**: stable fissato, `rustfmt`, `clippy`, target `wasm32-unknown-unknown`. Stessa versione in locale, nella CI di pdfrs e nell'action dell'app.
- **Cache**: `Swatinem/rust-cache@v2` con chiave per job; `actions/setup-node` con `cache: pnpm` sui due lockfile; wasm-pack via `taiki-e/install-action`.

### Passi
1. PR `cargo fmt` (circa 20 file). S.
2. PR `rust-toolchain.toml` + correzioni di clippy. S/M.
3. `.github/workflows/ci.yml` su `push: main` e `pull_request`, con concurrency:

| Job | Contenuto |
|---|---|
| `rust` | `cargo fmt --check`; `cargo clippy --all-targets -- -D warnings`; `cargo test`; `cargo check --target wasm32-unknown-unknown` di default e `--no-default-features --features console_error_panic_hook` |
| `wasm-test` | `wasm-pack test --headless --chrome` e `--firefox` (browser e driver già su `ubuntu-latest`) |
| `wasm-build` | `./scripts/build-npm-package.sh`; `pkg-npm` come artifact; controllo delle dimensioni (punto 5) |
| `web` (needs `wasm-build`) | `pkg-npm`; `pnpm install --frozen-lockfile` in `packages/pdfrs-editor` e `www`; `pnpm type-check` (editor); `pnpm build` (www); `playwright install --with-deps chromium firefox`; `test:e2e`, `test:model`, `test:editor`; se fallisce, carica `www/e2e/*.png` |

4. Facoltativo: su push a main, `repository_dispatch` verso pdfrs-app per la sua matrice e2e col motore nuovo.

### Verifica e dimensione
Workflow verde; rompere di proposito una cosa per tipo su un branch di prova. M in totale: 3 PR (+1 facoltativa). Circa 8 min in parallelo.

---

## 5. Controllo delle dimensioni (breve)

| File | Grezzo | gzip -9 |
|---|---|---|
| wasm `core` | 1 208 789 B | 497 036 B |
| wasm `full` | 4 871 424 B | 1 959 924 B |
| `index-*.js` dell'app | 555 322 B | 168 231 B |
| CSS | 49 096 B | 9 305 B |
| worker | 28 749 B | 6 710 B |

- **pdfrs**: nella job `wasm-build` uno script scrive grezzo e gzip in `$GITHUB_STEP_SUMMARY` e fallisce oltre `size-budget.json` (inizio con circa 5% di margine: `core` 1,27 MB, `full` 5,1 MB).
- **App**: `scripts/check-size.mjs` dopo `pnpm build`, somma `dist/assets` per tipo (js, wasm, css) contro il budget. Uno script di 30 righe basta.
- Più avanti: commento sulla PR con la differenza rispetto a main; `twiggy top` in locale per capire una crescita.
- Il JS è un solo chunk da 555 KB: dividere gli strumenti in chunk caricati a richiesta è un lavoro a parte.
- S, una PR per repo. I budget si fissano dopo il passo 2 dell'ordine di lavoro (`getPageImage` aggiunge un po' al wasm `full`).

---

## Ordine consigliato
1. **pdfrs**: `cargo fmt` → `rust-toolchain.toml` e clippy → `ci.yml` con il controllo delle dimensioni.
2. **App**: TODO 16 (piccolo, indipendente, visibile).
3. **App**: e2e Chromium su ogni PR (oggi in CI non gira nessun e2e) → Firefox e WebKit in locale con le correzioni → matrice completa; in parallelo il budget delle dimensioni.
4. **App**: divisione dello store (7 PR), verificata dalla CI e2e.
5. **App**: divisione di `PageViewer` (2 PR), dopo TODO 16 e il passo 7 dello store.
