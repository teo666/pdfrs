# Piano 0 — Branch non mergiati e la scelta pdf.js / hayro

Stato al 2 dicembre 2026. Main non si muove dal 15/11 (pdfrs `4688691`, app `24c6d8b`): tutti i branch locali partono dalla punta di main. I conflitti sono stati provati con `git merge-tree --write-tree`, che non tocca nulla.

**Deciso il 2 dicembre 2026: si resta su hayro.** pdf.js è più veloce solo sulla pagina grande, alla pari sulle miniature, e costa circa 4,6 MB in più. Valgono quindi i passi «Se resta hayro» e il passo 3a qui sotto; `feat/pdfjs-render` si archivia. La sezione pdf.js resta come memoria del perché.

## Riepilogo

| Branch | Repo | Stato | Raccomandazione |
|---|---|---|---|
| `exp/pool-ramp` (+ modifiche non committate) | pdfrs | 1 commit, `51ff7d0`. **Non è su main**: lo contengono solo `exp/pool-ramp` e `perf/pool-copy-budget`. Si unisce a main senza conflitti | **Mergiare**, se hayro resta |
| `perf/pool-copy-budget` | pdfrs | Stesso commit di `exp/pool-ramp` | **Cancellare** |
| `perf/preview-copy-budget` | pdfrs | 1 commit di riferimento, non pubblicato. Senza conflitti con main, ma in conflitto con `pool-ramp` | **Archiviare** (tiene `pdfjs-compare-bench.mjs` e `getPageImage`) |
| `feat/pdfjs-render` | pdfrs | 1 commit, 61 file, motore 0.4.0. Senza conflitti con main | **Archiviare** (deciso: resta hayro) |
| `worktree-vscode-wasm-task` | pdfrs | Già in main (`1e17356`), worktree pulito | **Cancellare** (con il worktree) |
| `origin/codex/prepare-npm-package` | pdfrs | PR #4 chiusa, conflitti in 10 file, superato da `pdfrs.js` | **Archiviare**, spunta TODO 18 |
| `origin/worktree-undo-redo` | pdfrs | Già in main con lo squash di «Firma (#2)» | **Cancellare**, spunta TODO 19 |
| 7 remoti già mergiati (`docs/app-release`, `feat/image-watermark`, `feat/keep-restrictions`, `feat/page-numbers`, `feat/rotate-images`, `perf/thumbnail-encoding`, `release/0.3.0`) | pdfrs | Contenuto identico allo squash su main | **Cancellare** |
| `store/promo-video` (lavoro non committato) | app | 0 commit | **Committare** e aprire la PR |
| `feat/pdfjs-render` | app | 2 commit (contiene `viewer-bitmap`). Senza conflitti con main | Va insieme a quello di pdfrs |
| `perf/viewer-bitmap` | app | 1 commit, richiede `getPageImage` del motore | **Cancellare** con pdf.js, altrimenti archiviare |
| `perf/virtual-grid` | app | 1 commit. Senza conflitti con main; con `feat/pdfjs-render` conflitto in 3 file | **Mergiare**, prima di pdf.js |
| `docs/amo-listing` (locale e remoto) e 5 remoti già mergiati | app | Contenuto identico a main | **Cancellare** |
| Worktree `prunable` in `/private/tmp/...` | tutti e due | La cartella non esiste più | `git worktree prune` |

## I branch uno per uno

**`exp/pool-ramp`.** Due cose:
- **Il commit `51ff7d0`**: un tetto di copie per documento nel pool. Ogni documento va a tanti worker quante copie stanno in 96 MB, minimo 2. Sul PDF da 104 MB: 2 copie invece di 8, 24 miniature in 136 ms invece di 930.
- **Le modifiche non committate**: la policy «ramp». Il documento aggiunge un worker alla volta finché la coda resta lunga, fino a 400 MB di copie. Hook `__pdfrsPoolPolicy` e `__pdfrsPoolCopies`, test in `pdf-model.mjs`, `pool-policy-bench.mjs`. Passaggio in secondo piano circa −40% sul libro da 44 MB, circa −27% sul file da 104 MB, primo schermo uguale.

Cosa manca per la PR:
1. Committare; `editor.png` e `smoke.png` solo se i test li rigenerano davvero.
2. Rilanciare `pnpm test:model` e `pnpm test:e2e` in `www/`.
3. `docs/development.md`, sezione «pool di worker persistente»: oggi non dice niente né del tetto né della ramp. Lì va anche il comando del bench.
4. Una voce in TODO, da spuntare.
5. Tag del motore (`v0.3.1`) e `pdfrs.ref` nel `package.json` dell'app.

Con pdf.js questo file sparisce (conflitto modify/delete): basta archiviarlo.

**`perf/preview-copy-budget`.** Una prima versione del tetto, superata da `51ff7d0`. Ha in più `render_page_pixels`/`getPageImage` (la pagina come ImageBitmap disegnata da hayro) e `pdfjs-compare-bench.mjs`, il confronto da cui è nata l'idea di pdf.js. Se resta hayro, `getPageImage` è da riprendere insieme a `viewer-bitmap`.

**`codex/prepare-npm-package`.** Faceva un `packages/pdfrs` con semantic-release. Superato da `pdfrs.js` (`scripts/npm-package`, 0.3.0 pubblicata), tocca percorsi `www/src/...` che non esistono più.

**`worktree-undo-redo`.** I suoi 4 commit sono nel messaggio di squash di `6ce774e`. Tra quel commit e la punta del branch cambiano solo `.vscode/tasks.json` e TODO.

**`store/promo-video`.** Due script nuovi e il README aggiornato. I due `.mp4` pesano 3,3 MB l'uno. **Da decidere**: committarli (`store/` ha già 8 MB di PNG), oppure metterli negli asset della release e tenere in git solo lo script che li rigenera.

**`perf/virtual-grid`.** Vale ancora. Su main `PageGrid.vue` fa un `v-for` su tutte le pagine; ogni `PageCard` ha il suo IntersectionObserver e `content-visibility: auto`. Va bene per qualche migliaio di pagine, non per 10.000: lì il commit misura 450.000 nodi e circa 1000 ms al secondo di thread principale occupato; virtualizzata sono 35 schede, circa 120 ms al secondo e 60 fps. Con pdf.js conta ancora di più. Con `feat/pdfjs-render` va in conflitto in `stores/editor.ts`, `editor-store.spec.ts` ed `e2e/editor.spec.ts`: mergiarlo **prima**, poi riportare pdf.js sopra.

**`perf/viewer-bitmap`.** Su main il visualizzatore usa ancora `getPreview` → PNG → object URL, quindi è un miglioramento vero; ma non compila senza `getPageImage`. È già dentro `feat/pdfjs-render` dell'app.

## pdf.js o hayro per disegnare

Cosa fanno i due branch `feat/pdfjs-render`:
- **Motore 0.4.0**: toglie `render_page_preview`, `PreviewDocument`, la feature `preview` e il pool di worker. Di hayro resta `hayro-interpret`, per decodificare le immagini già nel PDF.
- **`pdfrs-editor`**: `render/pdfjs-renderer.ts` con pdfjs-dist 6.3.289. Un `PDFWorker` condiviso legge i documenti, si disegna sul thread principale 8 pagine alla volta, al massimo 3 documenti aperti. Il plugin `pdfjsAssets()` porta wasm, cmaps e font.
- **App**: miniature solo per le pagine visibili, niente passaggio in secondo piano.

**Pro**
- **Velocità, solo per la pagina grande**: 12–41 ms contro 90–150 di hayro (2-4 volte, `preview-bench.mjs`). Le miniature, cioè quasi tutto il disegno che fa l'app, sono **alla pari** (24 in 105–125 ms). I JPEG li decodifica il browser. Con hayro una parte del ritardo della pagina grande si toglie già con `getPageImage` + `viewer-bitmap` (niente PNG da codificare e decodificare); quanto, va rimisurato.
- **Fedeltà**: il renderer di Firefox, maturo; hayro si dichiara sperimentale. Ma nel repo non c'è nessun caso documentato di un PDF reale disegnato male da hayro.
- **Testo gratis**: `getTextContent` e il text layer danno il testo con le posizioni: la base di «cerca» e per scegliere cosa oscurare. L'oscuramento vero (togliere il contenuto dal file) resta lavoro del motore Rust.
- **Motore più leggero**: wasm `full` da 4,9 a 3,9 MB, −436 righe in `stamp.rs`, −272 in `preview.rs`.
- **Licenza** Apache-2.0; ACKNOWLEDGMENTS già aggiornato. **CSP**: pdf.js 6 non usa `eval`, basta `wasm-unsafe-eval`.

**Contro**
- **Peso**: `pdf.min.mjs` 0,46 MB, worker 1,27, `wasm/` 1,5, `cmaps/` 1,6, `standard_fonts/` 0,8. Circa +5,6 MB contro −1 MB del motore: estensione e precache offline crescono di **circa 4,6 MB netti**, o 2,2 MB senza cmaps e font in precache (punto 20 del TODO sul branch). Senza, offline, i PDF con font non incorporati o CJK si vedono male.
- **Thread**: si disegna sul thread principale invece che in 8 worker. Le pause tra un disegno e l'altro ci sono (`MessageChannel`), ma una pagina pesante può far scattare l'interfaccia.
- **Doppia lettura**: ogni documento lo leggono lopdf e pdf.js, una copia dei byte in più.
- **API npm**: `pdfrs.js` perde il rendering. Cambio incompatibile, già nel CHANGELOG 0.4.0.
- **Test**: i test di pixel passano da `cargo test` a `www/e2e/render-checks.mjs`, che non è tra gli script e non ha una CI.
- **AMO**: worker e wasm di pdf.js sono codice minificato di terzi; AMO li accetta se identici alla release ufficiale. In `store/amo.md` e nel `BUILD.md` dello zip del sorgente: versione esatta e link di pdfjs-dist. Revisione forse più lenta.
- **Estensione**: con URL `chrome-extension://`/`moz-extension://` il commit forza `useWorkerFetch`. Da provare su Firefox, dove oggi gli e2e non girano (TODO 17).

**Cosa manca per mergiarlo**
1. Decidere sulla precache di cmaps e font.
2. `test:render` in `www/package.json`, lanciato con gli altri test.
3. README dell'app: dice ancora «pool di Web Worker» (righe 37 e 80–81).
4. Rifare l'app sopra `virtual-grid`, risolvere i 3 conflitti.
5. Provare l'estensione su Chrome e Firefox, e offline.
6. Note per AMO.
7. Release del motore `v0.4.0` e `pdfrs.ref` dell'app a `v0.4.0`, nello stesso giro.

**Raccomandazione: restare su hayro**, salvo PDF reali che hayro disegna male. Sulle miniature pdf.js non guadagna niente, e la pagina grande si può accelerare anche con hayro. Il testo non sposta la scelta: per oscurare serve comunque un interprete del testo in Rust (piano 2), e lo Unicode per «cerca» lo dà il `Device` di hayro. L'unica cosa che con hayro costa davvero di più è il livello per selezionare e copiare il testo, che pdf.js dà pronto (`TextLayer`) e che con hayro va costruito con degli span (piano 2, parte 2). Contro questo: circa 4,6 MB netti in più, il disegno sul thread principale, la doppia lettura, l'API npm che si rompe, AMO più lento, e il lavoro su `pool-ramp` da buttare. **Decisione dell'utente.**

Se resta hayro:
1. PR di `exp/pool-ramp` (vedi sopra).
2. Riprendere `render_page_pixels`/`getPageImage` da `perf/preview-copy-budget` e, nell'app, `perf/viewer-bitmap`: la pagina grande come ImageBitmap. Rimisurare con `preview-bench.mjs`.
3. Archiviare i due `feat/pdfjs-render` (tag `archive/pdfjs-render`), tenendo `pdfjs-compare-bench.mjs` per riconfrontare in futuro.
4. Una raccolta di PDF difficili (font strani, trasparenze, pattern, scansioni JBIG2) da guardare a occhio con hayro: se emergono problemi di fedeltà seri, la scelta si riapre.

## Ordine dei passi

**Fatto il 2 dicembre 2026**: il passo 0 (pulizia, con i tag `archive/npm-package-pr4`, `archive/preview-copy-budget`, `archive/pdfjs-render`), il passo 1 (PR teo666/pdfrs-app#16) e l'archivio di `feat/pdfjs-render`. I branch remoti già mergiati erano già stati tolti da GitHub.

```sh
# 0. Pulizia sicura (tutti e due i repo)
cd ~/Documents/dev/pdfrs && git worktree prune
git worktree remove .claude/worktrees/vscode-wasm-task && git branch -d worktree-vscode-wasm-task
git push origin --delete docs/app-release feat/image-watermark feat/keep-restrictions \
  feat/page-numbers feat/rotate-images perf/thumbnail-encoding release/0.3.0 worktree-undo-redo
git tag archive/npm-package-pr4 origin/codex/prepare-npm-package
git tag archive/preview-copy-budget perf/preview-copy-budget
git push origin archive/npm-package-pr4 archive/preview-copy-budget
git push origin --delete codex/prepare-npm-package
git branch -D perf/preview-copy-budget perf/pool-copy-budget

cd ~/Documents/dev/pdfrs-app && git worktree prune
git branch -D docs/amo-listing
git push origin --delete docs/amo-listing feat/image-watermark feat/keep-restrictions \
  feat/page-numbers feat/rotate-images feat/store-listing

# 1. App: video promozionali (dopo aver deciso sugli mp4)
git add scripts/ store/README.md [store/*.mp4] && git commit && git push -u origin store/promo-video  # PR

# 2. App: griglia virtualizzata
git switch perf/virtual-grid && pnpm test:unit && pnpm test:e2e && git push -u origin perf/virtual-grid  # PR, merge

# 3a. Se resta hayro: pool-ramp (TODO e doc prima)
cd ~/Documents/dev/pdfrs && git switch exp/pool-ramp
git add packages/pdfrs-editor/src/worker/preview-worker-pool.ts www/e2e/pdf-model.mjs www/e2e/pool-policy-bench.mjs docs/development.md TODO.md
git commit && git push -u origin exp/pool-ramp   # PR; poi tag del motore e pdfrs.ref nell'app
git tag archive/pdfjs-render feat/pdfjs-render && git push origin archive/pdfjs-render   # in tutti e due i repo

# 3b. Se si passa a pdf.js
# prima committa il lavoro di pool-ramp sul branch, altrimenti il tag non lo contiene
git tag archive/pool-ramp exp/pool-ramp && git push origin archive/pool-ramp
git switch feat/pdfjs-render     # completa «cosa manca»
git push -u origin feat/pdfjs-render              # PR; release v0.4.0
cd ~/Documents/dev/pdfrs-app && git switch feat/pdfjs-render && git rebase main  # dopo il merge di virtual-grid
# README, pdfrs.ref a "v0.4.0", PR
git branch -D perf/viewer-bitmap                  # già dentro feat/pdfjs-render
```

Alla fine: spuntare i punti 18 e 19 del TODO. La cartella `.claude/` non tracciata in pdfrs: valutare se metterla in `.gitignore`.
