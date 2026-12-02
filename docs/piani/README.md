# Piani di lavoro

Piani scritti il 2 dicembre 2026, uno per area, per pdfrs e pdfrs-app. Ogni piano dice cosa c'è oggi (con `file:riga`), le scelte con una raccomandazione, i passi per repo, i test, le domande aperte e la dimensione (S/M/L) con la divisione in PR. I numeri di riga invecchiano: rileggere il codice prima di implementare.

| # | Piano | Repo | Dimensione |
|---|---|---|---|
| 0 | [Branch non mergiati e la scelta pdf.js / hayro](00-branch-e-pdfjs.md) | tutti e due | — |
| 1 | [pdfrs come un'app del sistema: Apri con, Salva, Condividi](01-app-del-sistema.md) | editor S, app M | M |
| 2 | [Testo con posizione, cerca e seleziona, oscuramento vero](02-testo-cerca-oscura.md) | motore, editor, app | L |
| 3 | [Ritaglio della pagina e moduli AcroForm](03-ritaglio-e-moduli.md) | motore, editor, app | M + L |
| 4 | [Ottimizza il file e confronta due versioni](04-ottimizza-e-confronta.md) | motore, editor, app | M + L |
| 5 | [Qualità: refactor, manopola firme, e2e multi-browser, CI, dimensioni](05-qualita-e-ci.md) | tutti e due | L |

## Decisioni

- **Deciso (2 dicembre 2026): le pagine le disegna ancora hayro**, non pdf.js. pdf.js è più veloce solo sulla pagina grande, alla pari sulle miniature, e costa circa 4,6 MB in più (piano 0). Il testo per cerca, selezione e oscuramento viene dal motore Rust (piano 2); i margini bianchi del ritaglio da `PreviewDocument` (piano 3).
- **Deciso: i video promozionali** (`store/*.mp4`, 3,3 MB l'uno) stanno in git, come le immagini di `store/` (teo666/pdfrs-app#16).

Le altre domande aperte stanno in fondo a ogni piano e si possono decidere quando si arriva lì.

## Stato (2 dicembre 2026)

Tutto fatto, in due catene di PR (stacked), da verificare e mergiare in ordine: ognuna ha come base la precedente, la prima `main`. La CI e2e dell'app compila il motore dal branch di pdfrs con lo stesso nome, o dal primo che trova scendendo la catena.

| Passo | pdfrs | pdfrs-app |
|---|---|---|
| Piani, pulizia | #23 | #16 (video), #17 (griglia virtualizzata) |
| 2. Anteprime con hayro | #24, #25 | #18 |
| 3. CI del motore | #26, #27, #28 | — |
| 4. e2e in CI, manopola | #34 (www su Firefox) | #19, #20, #37 (tre browser, dimensioni) |
| 5. Store e visualizzatore divisi | — | #21-#27 |
| 6. Apri con e Salva | #29 | #28 |
| 7. Ritaglio | #30 | #29 |
| 8. Testo, cerca e seleziona | #31 | #30 |
| 9. Oscuramento | #32 | #31 |
| 10. Ottimizza | #35, #36 | #33 |
| 11. Moduli | #37, #38, #39 | #34 |
| 12. Confronta | #33 | #32 |
| Correzione: ultime pagine eliminate | #40 | — |

Quello che è rimasto fuori è nel TODO, sezione «Rimasto fuori».

## Ordine di lavoro proposto

Prima si sistemano le basi, poi le funzioni. Il refactor dello store va prima delle funzioni nuove: quasi tutte toccano `stores/editor.ts` e `PageViewer.vue`.

1. **Pulizia** (piano 0, passo 0, fatta il 2 dicembre): worktree, branch già mergiati, archivi. Commit di `store/promo-video`, merge di `perf/virtual-grid`.
2. **Anteprime con hayro** (piano 0, «Se resta hayro»; in PR: teo666/pdfrs#24, #25, teo666/pdfrs-app#18, manca la release): PR di `exp/pool-ramp`; la pagina grande come ImageBitmap (`getPageImage` da `perf/preview-copy-budget`, `perf/viewer-bitmap` nell'app), rimisurata con `preview-bench.mjs`; release del motore e `pdfrs.ref` nell'app.
3. **CI del motore** (piano 5, punto 4 e 5; in PR: teo666/pdfrs#26, #27, #28): `cargo fmt`, `rust-toolchain.toml` e clippy, `ci.yml` con il controllo delle dimensioni. Dopo il punto 2, così il `cargo fmt` non va in conflitto con `getPageImage` ripreso.
4. **e2e dell'app in CI** su Chromium (piano 5, punto 3; in PR: teo666/pdfrs-app#19) e **manopola delle firme** (piano 5, punto 2, TODO 16). Poi Firefox e WebKit (TODO 17), anche in parallelo con il resto.
5. **Divisione di store e visualizzatore** (piano 5, punto 1): 7 + 2 PR piccole.
6. **Apri con e Salva** (piano 1).
7. **Ritaglio della pagina** (piano 3, parte 1, TODO 14).
8. **Testo, cerca e seleziona** (piano 2, parti 1 e 2).
9. **Oscuramento vero** (piano 2, parte 3).
10. **Ottimizza il file** (piano 4, parte 1).
11. **Moduli AcroForm** (piano 3, parte 2, TODO 15).
12. **Confronta due versioni** (piano 4, parte 2), che diventa più utile quando c'è il testo.

Ogni passo è una o più PR per repo; nel TODO si spunta quando entra.
