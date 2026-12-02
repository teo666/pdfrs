# Piano 3 — Ritaglio della pagina (TODO 14) e moduli AcroForm (TODO 15)

Il calcolo automatico dei margini bianchi usa `PreviewDocument` di hayro, che resta il renderer (deciso nel piano 0).

---

## Parte 1 — Ritaglio della pagina (CropBox)

**Obiettivo.** Ritagliare a mano con un riquadro trascinabile; togliere i margini bianchi in automatico; su una pagina, sulle selezionate o su tutte. Annullabile e azzerabile. Anteprime, `page_sizes`, n-up, libretto e timbri seguono il nuovo riquadro.

**Stato attuale**
- `get_visible_box` (`src/operations/nup.rs:581`) dà CropBox∩MediaBox (MediaBox se non si toccano); `get_page_box` a `nup.rs:540`.
- Usano già la parte visibile: timbri (`stamp.rs:148`), immagini (`images.rs:297`), `page_sizes` (`watermark.rs:398-420`, in `lib.rs:146`). N-up, libretto, timbri, filigrane e immagini seguono quindi un ritaglio già nel file, senza modifiche.
- hayro disegna solo la CropBox (`hayro-syntax-0.9.0/src/page.rs:214`): dopo il ritaglio le anteprime escono già ritagliate.
- Nessuna operazione scrive la CropBox. `/CropBox` si eredita da `/Pages` (`get_inherited_attribute`, `nup.rs:530`).
- Nel modello le modifiche immediate seguono uno schema fisso (snapshot, nuovi byte, cache per pagina, `recordSnapshot`): `addWatermark` (`PdfDocument.ts:1246`), `moveImage` (`:1360`). La rotazione è in sospeso (`:724`) e si applica in `computeCommittedBytes` (`:1889`).
- Nell'app `ImageLayer.vue` ha già le maniglie (`resizeBox`, `unrotate` da `src/lib/box.ts:39,101`); i livelli stanno nel div ruotato di `PageViewer.vue:587-608`.

**Scelte di design**
1. **Ritaglio immediato, non in sospeso.** Una CropBox in sospeso falserebbe le operazioni immediate: numeri di pagina e filigrane piazzati sulla pagina intera e poi tagliati; anteprime da mascherare in CSS; frazioni di annotazioni e immagini che cambiano riferimento solo al commit. Immediato: `page_sizes` e anteprime subito giuste, annullamento dallo snapshot dei byte, si ridisegnano solo le pagine toccate. Costo: le annotazioni in sospeso delle pagine ritagliate vanno riportate al nuovo riferimento.
2. **API in frazioni**, nel riferimento di `annotate`/`move_images` (parte visibile, `/Rotate` applicato, rotazione in sospeso no, origine in alto a sinistra). Il motore converte con la `/Rotate` della pagina: il riquadro del div ruotato corrisponde senza conti nell'app.
3. **Il ritaglio solo stringe.** Per allargare c'è «Ripristina», che scrive `CropBox = MediaBox` (togliere la chiave non basta: si erediterebbe da `/Pages`). BleedBox, TrimBox e ArtBox restano.
4. **Margini bianchi dal raster, non dal content stream.** Funziona sulle scansioni, ignora fondi bianchi, testo OCR invisibile e tracciati fuori dal clip, vede le annotazioni. Dal content stream servirebbe un `Device` hayro su misura e sovrastimerebbe. Con hayro: in `PreviewDocument` (`preview.rs:59` `draw`), così i worker che tengono il documento non lo ricevono di nuovo; build `full`.
5. **Più pagine**: «stesso riquadro per tutte», attivo di default con più pagine (unione dei riquadri), per libri e libretti. Spento: riquadro pagina per pagina.

**Passi**

*Motore*
1. `src/operations/crop.rs`: `crop(doc, &[PageCrop { page, box: Option<FracBox> }])`. `None` azzera; converte con `get_visible_box` e `/Rotate` (0/90/180/270); interseca con la MediaBox; rifiuta un lato sotto i 3 pt.
2. `page_boxes(doc)` → `[{ media:{w,h}, crop:{x,y,w,h} | null }]` in frazioni della MediaBox mostrata: dice all'app se una pagina è ritagliata e serve a riportare le annotazioni dopo un azzeramento.
3. `PreviewDocument::content_bounds(page, opts)`: disegna a circa 800 px sul lato lungo con `RenderContent::all()`; scuro = un canale sotto `threshold` (default 245); una riga o colonna conta con almeno lo 0,2% di pixel scuri (ignora la polvere delle scansioni); frazioni o `null` per una pagina bianca.
4. `lib.rs`: `crop_pages(file, crops)` e `page_boxes(file)` nella build core; `content_bounds` nella `full` e nel worker del pool (messaggio `bounds` in `preview-worker-pool.ts`).
5. `docs/api.md`, `docs/architecture.md`, `TODO.md`.

*pdfrs-editor*
1. `cropPages(ids, box | null)`, immediata: snapshot, `crop_pages`, cache delle pagine toccate, `baselineImages = null`. Ogni `PageAnnotation` di quelle pagine si riporta al nuovo riquadro (`x' = (x − bx)/bw`, `width' = width/bw`, e così y e height; per l'azzeramento coi riquadri in punti di `page_boxes` prima e dopo). Le pagine foto toccate escono da `photos`.
2. `cropToContent(ids, { padding, uniform })`: `content_bounds` sul pool, margine in punti, poi `cropPages`. Un solo passo di cronologia.
3. `resetCrop(ids)`, `getPageBoxes()`, tipi `CropBox`/`PageBoxes` in `types.ts`. Azioni di cronologia `crop`, `cropToContent`, `resetCrop`.

*www* — pannello di prova (frazioni a mano, «Togli margini», «Ripristina») ed e2e in `www/e2e/pdf-model.mjs`.

*App*
1. Strumento `crop` in `ToolRail.vue:11` e `ToolId` (`stores/editor.ts:115`); `CropTool.vue`: `ToolScope`; «Ritaglia a mano» (apre il visualizzatore in modalità ritaglio); «Togli i margini bianchi» con margine in mm e «stesso riquadro»; «Ripristina» solo se la pagina è ritagliata.
2. `CropLayer.vue` nel div ruotato di `PageViewer`: otto maniglie con `resizeBox`, senza manopola; fuori dal riquadro scurito con un `box-shadow` grande; frecce per spostare di poco, Invio applica, Esc annulla; «Applica a: questa / selezionate / tutte».
3. Store: `cropPages`, `cropToContent`, `resetCrop`; etichette in `lib/historyLabel.ts`; i18n nelle 5 lingue.

**Test**
- `examples/gen_fixtures.rs`: `margins.pdf` (rettangolo nero in posizione nota, una pagina `/Rotate 90`, una con CropBox ereditata da `/Pages`), `blank_page.pdf`.
- Rust: conversione per le 4 rotazioni; l'azzeramento scrive la MediaBox; riquadro dentro la MediaBox; `page_sizes` dopo il ritaglio; `nup`/`booklet`/`annotate` su pagina ritagliata (estendere `stamp.rs:891`); `content_bounds` entro 1 px, `null` sulla pagina bianca.
- Modello: annullamento, annotazioni riportate al nuovo riquadro, commit con rotazione in sospeso.
- App: `editor-store.spec.ts`; e2e che trascina una maniglia e controlla le proporzioni della miniatura.

**Domande aperte**
- Soglia regolabile per scansioni scure o ingiallite?
- Fogli affiancati con margini diversi: uniforme o per pagina?
- Anteprima del ritaglio automatico prima di applicarlo: raccomandato sì, i riquadri compaiono nel `CropLayer` e si possono correggere.

**Dimensione: M.** PR1 motore (`crop.rs`, `page_boxes`, `content_bounds`, fixture, test) · PR2 modello, www, e2e · PR3 app.

---

## Parte 2 — Moduli PDF (AcroForm)

**Obiettivo.** Elencare e compilare i campi: testo, casella, radio, menu, elenco (firme escluse). Valori in sospeso e annullabili; al commit si scrivono `/V`, `/AS` e gli appearance stream. Appiattire il modulo. Merge, split e compose non perdono né duplicano i campi.

**Stato attuale**
- Nessun riferimento ad `AcroForm` nel motore, né in lopdf 0.47.
- hayro disegna le annotazioni, widget compresi (`hayro-interpret-0.9.0/src/interpret/mod.rs:156-232`): usa `/AP /N` e sceglie lo stato con `/AS` o `Off` (`:236`), salta Hidden e NoView (`:173`). Non genera aspetti e ignora `NeedAppearances`: un campo senza `/AP` non si vede nell'anteprima.
- **merge** (`merge.rs:33-35`): tiene il Catalog del primo documento, quindi solo il suo `/AcroForm`; i widget degli altri si vedono ma non sono più campi. Due file con lo stesso nome di campo (lo stesso modulo due volte) diventerebbero un solo campo se si unissero le AcroForm senza rinominare.
- **compose** (`compose.rs:44-46`, `:107`): stesso comportamento; il commit lo usa per riordinare (`PdfDocument.ts:1889`). I campi delle pagine scartate restano in `/Fields`, che li tiene vivi, e `prune_objects` non li toglie.
- **split** (`split.rs:31-33`): `delete_pages` toglie anche i `/P` dei widget (lopdf `processor.rs:43`), ma `/Fields` punta ancora ai widget delle pagine tolte.
- **nup e booklet** non leggono `/Annots`: i campi e i loro valori scompaiono dal foglio.
- **Cifratura**: il documento si carica decifrato e si ricifra con `restore_encryption` (`PdfDocument.ts:395`): `/V` passa senza interventi. Il permesso `fillForms` esiste già (`PdfPermissions`).
- **Font**: `text.rs`/`text_metrics.rs` coprono Helvetica, Times, Courier in WinAnsi; niente ZapfDingbats. Le stringhe UTF-16/PDFDocEncoding sono in `metadata.rs:75-109`, da spostare in `utils.rs`.

**Scelte di design**
1. **Generare gli appearance stream, non affidarsi a `NeedAppearances`** (deprecato in PDF 2.0, ignorato da hayro e da molti lettori, Acrobat chiede di salvare all'apertura). Se il file l'ha a `true` lo si lascia, ma si generano comunque gli aspetti dei campi toccati e di quelli senza `/AP`.
2. **Chiave dei campi: il nome completo** (`/T` uniti da «.»), stabile dopo i commit che rinumerano gli oggetti. Un nome = un campo, anche con più widget; il valore vale per tutti.
3. **Font**: `/DA` (font, dimensione, colore) con ripiego su `/AcroForm /DA` e `/DR`. Font standard (`/Helv`, `/TiRo`, `/Cour`…) → `text_metrics`; font semplice non subset con `/Widths` → le sue larghezze; altrimenti (subset o composito) Helvetica aggiunta a `/DR` come `/PdfrsHelv`, solo nell'aspetto. Dimensione 0 = auto (si adatta, a capo nei multilinea). Fuori WinAnsi «?», come `text.rs`, con un avviso.
4. **Caselle e radio**: il valore è il nome dello stato ON (chiavi di `/AP /N`); `/V` sul campo, `/AS` su ogni widget; senza `/AP` un segno ZapfDingbats (larghezza fissa, basta un glifo).
5. **Menu ed elenco**: il menu si disegna come un campo testo; l'elenco disegna le righe visibili con evidenziate le scelte (prima versione).
6. **Valori in sospeso nel modello**, come i metadati: un passo di cronologia alla perdita del focus; modifiche consecutive allo stesso campo si uniscono.
7. **Appiattimento immediato**, come la filigrana: applica i valori in sospeso, disegna gli aspetti nel contenuto, toglie widget e AcroForm.
8. **Sola lettura e obbligatori**: sola lettura disabilitati (il motore rifiuta di scriverli); obbligatori con bordo rosso e conteggio dei mancanti, senza bloccare. `/AA` e i calcoli JavaScript non sono supportati: avvisare.
9. **XFA**: `read_form` dà `xfa: none | hybrid | dynamic`. Ibrido: la scrittura toglie `/XFA` (altrimenti i lettori XFA ignorerebbero i valori). Dinamico (nessun campo AcroForm): non supportato, solo un messaggio.
10. **Firme già apposte** (`/Sig` con `/V`): lopdf riscrive il file, quindi ogni modifica le invalida. Avviso esplicito.

**Passi**

*Motore*
1. `src/operations/forms.rs`, `read_form(doc)`: albero dei campi con eredità di `/FT`, `/Ff`, `/DA`, `/Q`, `/V`. Per campo: `{ name, kind, value, defaultValue, options[{export,label}], readOnly, required, multiline, password, comb, maxLen, multiSelect, editable, align, font{family,size,color}, widgets[] }`; widget `{ page, x, y, width, height, rotation (/MK /R), onState, hidden, bg, border }` in frazioni come `images.rs` (riuso del suo helper); widget nell'ordine di tabulazione (`/Annots`, o `/Tabs` R/C).
2. `forms_appearance.rs`: `/AP /N` per testo, menu, elenco (`/Tx BMC … EMC`, BBox del rettangolo, `/MK /R`, comb, maxLen, `/Q`); segno ZapfDingbats per caselle e radio senza `/AP`.
3. `fill_form(doc, values)`: `/V` (UTF-16 se serve) e `/AS`, rigenera gli aspetti, toglie `/XFA` se ibrido; errore per nome sconosciuto o sola lettura.
4. `flatten_form(doc, names?)`, come `stamp.rs`: l'aspetto diventa un Form XObject nelle risorse, `q cm /Fx Do Q` aggiunto al contenuto senza decodificarlo (`content_scan.rs`), matrice come hayro `mod.rs:192-224`; via widget e `/Fields`, e l'AcroForm se resta vuota.
5. `forms::carry_over` per merge e compose: unisce i `/Fields` di tutte le sorgenti; rinomina il `/T` di radice dei campi in conflitto nei documenti successivi (suffisso `_2`), così i nomi del primo e i valori in sospeso restano stabili; unisce `/DR` (vince il primo nome); OR di `NeedAppearances`. Per split e compose con pagine scartate: `prune_fields` (campi senza widget nelle pagine rimaste) prima di `prune_objects`.
6. nup e booklet appiattiscono i moduli di una copia della sorgente prima di comporre.
7. Binding in `lib.rs` (core): `read_form`, `fill_form`, `flatten_form`; `docs/api.md`.

*pdfrs-editor*
1. Tipi `FormField`, `FormWidget`, `FieldValue = string | string[] | boolean | null`.
2. `PdfDocument`: `getForm()` lazy con `baselineForm` (come `getImages`, `:1166`); `pendingFieldValues` nello snapshot; `setFieldValue(name, value)` (unisce, rifiuta la sola lettura); `resetFieldValue`, `pendingFieldNames()`, `hasPendingChanges` aggiornato.
3. `computeCommittedBytes`: `fill_form` come primo passo in `editedBaseline` (`:1152`), prima di annotazioni, compose, rotate e metadata; lo stesso in `exportPages`.
4. `flattenForm()` immediato con snapshot. `insertPages` (`:847`) mantiene i valori in sospeso grazie alla rinomina dei soli campi in arrivo. `baselineForm = null` dopo ogni cambio dei byte.
5. Permessi: senza `fillForms` né `annotate`, sui file con restrizioni ereditate, non si compila.

*www* — pannello con elenco campi, input semplici, «Applica», «Appiattisci»; e2e su `forms.pdf`.

*App*
1. `FormLayer.vue` nel div ruotato di `PageViewer`, accanto ad `AnnotationLayer`: per ogni widget `input`, `textarea`, `select`, `checkbox` o `radio` posizionato in %; corpo = `font.size × zoom`; **sfondo opaco** (`/MK /BG` o bianco), perché l'anteprima mostra l'aspetto vecchio fino al commit; `disabled`, `required` con bordo rosso, `type=password`, `maxlength`; comb con `letter-spacing`.
2. Tabulazione: `tabindex` nell'ordine del motore; Tab sull'ultimo campo porta alla pagina successiva con campi (`store.openViewer`), ⇧Tab indietro; radio dello stesso campo con lo stesso `name`.
3. `FormTool.vue` (strumento `form`): elenco dei campi con valore, obbligatori mancanti, campi in sospeso; clic → si va al widget; «Evidenzia campi», «Svuota», «Appiattisci modulo»; avvisi per XFA, firme e permessi (`PermissionsNote`). Badge «N campi» su `PageCard`.
4. Store: `setFieldValue`, `flattenForm`; `historyLabel`; i18n nelle 5 lingue.

**Test**
- `gen_fixtures.rs`, `forms.pdf`: testo semplice, multilinea, comb, `/DA` a dimensione auto; una casella e 3 radio; un menu e un elenco multiplo; un campo in sola lettura e uno obbligatorio; un campo con due widget su due pagine; una pagina ruotata di 90°; un campo senza `/AP`. Poi `forms_xfa_hybrid.pdf` e `forms_subset_font.pdf`.
- Rust: `read_form` con eredità e ordine di tabulazione; `fill_form` scrive `/V`, `/AS` e l'aspetto (il pixel dell'anteprima dentro il campo cambia); UTF-16; flatten (nessun widget, la pagina disegna uguale); lo stesso modulo unito due volte → due campi distinti; compose e split senza campi orfani; cifra → compila → `restore_encryption`.
- Modello: valori in sospeso, unione delle modifiche, annullamento, commit con riordino.
- App: store spec; e2e (compilare, Tab tra pagine, applicare, rileggere).

**Domande aperte**
- Font subset e caratteri fuori WinAnsi: ripiego visibile o rifiuto?
- Fedeltà degli aspetti di elenchi e comb rispetto ad Acrobat: quanto conta?
- Rinomina dei campi nel merge: in silenzio con un avviso (raccomandato) o chiedendo?
- Lo sfondo opaco copre bordi e decorazioni dell'aspetto originale fino all'applicazione.
- In futuro: rigenerare tutti gli aspetti anche senza modifiche?

**Dimensione: L.** PR1 `read_form`, fixture, test · PR2 `fill_form` con gli aspetti · PR3 `carry_over`/`prune_fields` in merge, compose, split, appiattimento in nup e booklet · PR4 `flatten_form` · PR5 modello e www · PR6 app (`FormLayer`, `FormTool`).
