# API esposta

Tutte le funzioni sono esportate dal pacchetto npm `pdfrs.js` (`pdfrs.js/core` e `pdfrs.js/full`, assemblato da `./scripts/build-npm-package.sh`) e sono `async`: ritornano una `Promise` che si risolve con i byte del PDF risultante, o viene rigettata con un `Error` leggibile in caso di problema (range di pagina invalido, password sbagliata, ecc.).

Prima di chiamarle va inizializzato il modulo wasm una sola volta:

```ts
import init, {
  merge_pdfs, split_pdf, rotate_pages, compose_pdf, encrypt_pdf, decrypt_pdf, read_permissions, restore_encryption,
  watermark_pdf, watermark_image_pdf, page_labels_pdf, blank_page_pdf, page_sizes, crop_pages, page_boxes,
  is_password_protected, page_count, read_metadata, write_metadata,
  read_outline, write_outline, list_images, move_images, remove_images, annotate_pdf, read_form, fill_form, flatten_form,
  nup_pdf, booklet_pdf, render_page_preview, PreviewDocument, image_to_pdf, extract_image,
} from "pdfrs.js/full"; // oppure "pdfrs.js/core", senza le tre funzioni della build "full"

await init();
```

Chiamarle così, direttamente sul thread principale, **blocca la UI** per la durata dell'operazione (sono `async` solo nel senso che ritornano una `Promise`, non nel senso che girano su un altro thread). Per non bloccare la pagina vanno eseguite dentro un **Web Worker** — vedi [`development.md`](development.md#il-modulo-wasm-gira-in-un-web-worker-non-sul-thread-principale) per il pattern completo (`www/src/pdfrs.worker.ts` + `www/src/pdfrs-worker-client.ts`), che espone queste stesse funzioni con le stesse firme ma passando da un worker.

## `merge_pdfs(files: Uint8Array[]): Promise<Uint8Array>`

Concatena le pagine di più PDF, nell'ordine dell'array, in un unico PDF.

I moduli (AcroForm) di tutti i file diventano uno: i campi di ognuno, le risorse insieme (`/DR`, vince il primo nome), `/NeedAppearances` se uno l'aveva. Un campo di radice con un nome già usato da un file precedente si rinomina con un suffisso (`nome_2`, `nome_3`…), così lo stesso modulo unito due volte resta due serie di campi e i nomi del primo file non cambiano. Con più moduli l'XFA si toglie (descriverebbe solo il primo).

```ts
const merged = await merge_pdfs([bytesA, bytesB]);
```

## `split_pdf(file: Uint8Array, ranges): Promise<Uint8Array[]>`

Divide un PDF in più PDF, uno per ogni range richiesto. `ranges` è un array di oggetti `{ start, end }`, **1-indicizzati e inclusivi**. Ogni parte tiene i campi del modulo che hanno un widget nelle sue pagine; gli altri escono dal file.

```ts
const parts = await split_pdf(bytes, [
  { start: 1, end: 2 },
  { start: 3, end: 4 },
]);
```

## `rotate_pages(file: Uint8Array, rotations): Promise<Uint8Array>`

Ruota singole pagine. `rotations` è un array di `{ page, degrees }`; `degrees` viene **sommato** alla rotazione corrente della pagina e deve essere un multiplo di 90 (anche negativo, es. `-90`).

```ts
const rotated = await rotate_pages(bytes, [{ page: 1, degrees: 90 }]);
```

## `compose_pdf(sources: Uint8Array[], layout): Promise<Uint8Array>`

Costruisce un nuovo PDF scegliendo pagine da più PDF sorgente, in qualsiasi ordine (riordino, interleaving, pagine ripetute). `layout` è un array di `{ source, page }`, dove `source` è l'indice del file dentro `sources` e `page` è il numero di pagina (1-indicizzato) in quel documento sorgente. I moduli si uniscono come in `merge_pdfs`; i campi senza widget nelle pagine scelte escono dal file.

```ts
// pagina 1 del secondo file, poi pagina 2 e pagina 1 del primo file
const composed = await compose_pdf([bytesA, bytesB], [
  { source: 1, page: 1 },
  { source: 0, page: 2 },
  { source: 0, page: 1 },
]);
```

## `watermark_pdf(file: Uint8Array, options): Promise<Uint8Array>`

Una filigrana di testo, per esempio «BOZZA», sulle pagine.

`options` è `{ text, font?, bold?, italic?, color?, align?, opacity?, size?, angle?, position?, layer?, pages? }`:
- `text`: una o più righe (`\n`), nei font standard, come per il testo di `annotate_pdf`.
- `color`: `#rrggbb`, grigio se manca.
- `opacity`: da 0 a 1, 0,3 se manca.
- `size`: un corpo in punti, uguale su tutte le pagine, oppure `"fit"` (il valore di default). Con `"fit"` la scritta è grande quanto basta a riempire l'80% di ogni pagina, all'angolo scelto.
- `angle`: gradi in senso antiorario come si vede la pagina. 45, il valore di default, sale da sinistra a destra; 0 è orizzontale.
- `position`: `"center"` (il valore di default), `"top"` o `"bottom"`, a un 5% dal bordo.
- `layer`: `"over"` (il valore di default) o `"under"`, come per `annotate_pdf`.
- `pages`: numeri di pagina da 1; tutte le pagine se manca.

Le posizioni sono riferite alla parte di pagina mostrata, con `/Rotate` applicata: la scritta viene dritta per chi legge anche su una pagina ruotata.

```ts
const marked = await watermark_pdf(bytes, { text: "RISERVATO", color: "#c0392b", opacity: 0.2, layer: "under" });
```

## `watermark_image_pdf(file: Uint8Array, image: Uint8Array, width: number, height: number, options): Promise<Uint8Array>`

Un'immagine come filigrana, per esempio un logo o un timbro. `image` è RGBA8 già decodificato (`width * height * 4` byte), come per `annotate_pdf`, e la trasparenza resta.

`options` sono le stesse di `watermark_pdf` senza il testo: `{ opacity?, size?, angle?, position?, layer?, pages? }`. Le differenze:
- `size`, se è un numero, è la quota della larghezza della pagina, da 0 a 1;
- l'angolo, se manca, vale 0 (immagine dritta).

Tutte le pagine usano un solo oggetto immagine.

```ts
const marked = await watermark_image_pdf(bytes, logo.pixels, logo.width, logo.height, { size: 0.3, opacity: 0.15, layer: "under" });
```

## `page_labels_pdf(file: Uint8Array, options): Promise<Uint8Array>`

Numeri di pagina, un'intestazione o un piè di pagina: un testo breve su ciascuna pagina indicata, nello stesso punto.

`options` è `{ items: [{ page, text }], position?, size?, font?, bold?, italic?, color?, margin? }`:
- `items` contiene il testo di ogni pagina già composto («Pagina 3 di 12»): la numerazione la decide chi chiama.
- `position` è uno fra `"top-left"`, `"top-center"`, `"top-right"`, `"bottom-left"`, `"bottom-center"` (il valore di default) e `"bottom-right"`.
- `size` è il corpo in punti, 10 se manca.
- `margin` è la distanza dai bordi in punti, 36 se manca.

Le posizioni sono riferite alla pagina come si vede, con CropBox e `/Rotate`, quindi su una pagina ruotata il testo resta dritto. È testo vero, nei font standard. I testi vuoti vengono saltati.

```ts
const labelled = await page_labels_pdf(bytes, {
  items: [1, 2, 3].map((page) => ({ page, text: `Pagina ${page} di 3` })),
  position: "bottom-right",
});
```

## `blank_page_pdf(width: number, height: number): Promise<Uint8Array>`

Un PDF di una sola pagina vuota, `width` × `height` punti, ciascuno da 1 a 14400. Si inserisce in un altro documento come un PDF qualsiasi.

## `page_sizes(file: Uint8Array): Promise<{ width, height }[]>`

La misura di ogni pagina come si vede, in punti e in ordine. È la parte mostrata, cioè la CropBox dentro la MediaBox, con i lati scambiati se `/Rotate` la gira di un quarto.

## `crop_pages(file: Uint8Array, crops: { page, rect }[]): Promise<Uint8Array>`

Ritaglia le pagine: scrive la `/CropBox`, la parte che lettori e anteprime mostrano. `rect` è `{ x, y, width, height }` in frazioni della pagina **come si vede adesso** (la parte mostrata, con `/Rotate` applicato, dall'angolo in alto a sinistra): lo stesso riferimento di `annotate_pdf` e `move_images`, quindi un riquadro disegnato sulla pagina del visualizzatore va bene così. Il ritaglio solo stringe; `rect: null` mostra di nuovo tutta la pagina (scrive la MediaBox sulla pagina, perché una CropBox ereditata da `/Pages` non torni). Ogni riquadro si controlla prima di cambiare qualcosa: uno fuori dalla pagina, o sotto i 3 punti per lato, non cambia niente. Timbri, filigrane, numeri di pagina, N per foglio, libretto, `page_sizes` e anteprime lavorano già sulla parte mostrata e seguono il ritaglio.

## `redact_pdf(file: Uint8Array, areas, options?): Promise<{ bytes, pages, warnings }>` (build "full")

Oscura davvero: toglie dal file quello che sta sotto `areas` (`[{ page, x, y, width, height }]`, frazioni della pagina come si vede, dall'alto a sinistra) e riempie le aree. Testo glifo per glifo, con il resto della riga che resta dov'era (l'operazione diventa un `TJ` con numeri al posto dei glifi tolti); immagini, con i pixel sotto l'area ridipinti (tutta l'immagine se è tutta sotto); immagini inline toccate; tracciati tutti sotto un'area; annotazioni che toccano un'area; il testo sostitutivo (`/ActualText`, `/Alt`) di quello tolto. Una Form con qualcosa da togliere si copia per la pagina, perché può essere condivisa. `options`: `{ fill?: [r, g, b] (da 0 a 1, nero), annotations?: true, scrub?: true }`, dove `scrub` toglie metadati XMP, `/PieceInfo` e miniature. Il file si riscrive da capo e senza oggetti irraggiungibili: nessuna revisione precedente sopravvive. Restituisce i byte, per pagina cosa è stato tolto (`glyphs`, `images`, `inlineImages`, `paths`, `annotations`) e `warnings: [{ page, kind }]` per quello che non si è potuto fare con esattezza (`type3`, `unknownCMap`, `vertical`, `clipText`, `partialPaths`, `imageDecode`, `formDepth`, `noFontSize`). Si aspetta byte decifrati. Nel modello: `PdfDocument.addRedaction`, `markMatches`, `applyRedactions`.

## `page_boxes(file: Uint8Array): Promise<{ mediaWidth, mediaHeight, crop }[]>`

Per ogni pagina, la MediaBox in punti come si vede (lati scambiati da un quarto di `/Rotate`) e la parte mostrata, `crop`, in frazioni della MediaBox come si vede; `null` o assente quando si vede tutta. Dice quali pagine sono ritagliate.

## `encrypt_pdf(file: Uint8Array, ownerPassword: string, userPassword: string, options?): Promise<Uint8Array>`

Cifra il PDF con AES-256 (PDF 2.0, revisione 6 — lo schema più forte supportato). `userPassword` è richiesta per aprire il documento; `ownerPassword` lo apre con tutto permesso, ed è quella che toglie le limitazioni. Fallisce se il documento è già cifrato.

`options` (facoltativo) è `{ permissions?: { print, printHighQuality, copy, modify, annotate, fillForms, assemble } }`: cosa permette chi apre il file con `userPassword`. Ogni permesso non indicato è concesso.
- Le limitazioni hanno senso solo con una `ownerPassword` diversa da `userPassword`.
- Sono una richiesta ai lettori PDF, non un blocco: quasi tutti la rispettano.
- `printHighQuality` senza `print` non conta.
- La copia per gli strumenti di accessibilità resta sempre permessa.

```ts
const encrypted = await encrypt_pdf(bytes, "owner-secret", "user-secret");
const noPrinting = await encrypt_pdf(bytes, "owner-secret", "user-secret", { permissions: { print: false, copy: false } });
```

## `read_permissions(file: Uint8Array): Promise<PdfPermissions | null>`

Cosa permette un PDF cifrato a chi lo apre con la password utente: `{ print, printHighQuality, copy, modify, annotate, fillForms, assemble }`. Ritorna `null` per un PDF non cifrato. Non serve la password, perché la voce `/P` del dizionario di cifratura non è cifrata. Vale anche per un PDF con le sole limitazioni, che si apre senza password.

Le altre funzioni salvano il file senza cifratura, quindi senza limitazioni. Per un file che si apre senza password, `restore_encryption` le rimette uguali.

## `restore_encryption(original: Uint8Array, edited: Uint8Array): Promise<Uint8Array>`

`edited` cifrato esattamente come `original`: stessa chiave, stesse password, stessi permessi. Serve a un PDF che si apre senza password ma ha delle limitazioni, perché le altre funzioni salvano senza cifratura.
- La password di proprietario non serve: il dizionario di cifratura si riusa così com'è, e dopo continua a togliere le limitazioni.
- Si copia anche il `/ID`, che prima di AES-256 entra nella chiave.

Fallisce se `original` si apre solo con una password, o se non è cifrato.

```ts
const edited = await rotate_pages(restricted, [{ page: 1, degrees: 90 }]); // senza cifratura
const same = await restore_encryption(restricted, edited); // con le limitazioni di prima
```

## `decrypt_pdf(file: Uint8Array, password: string): Promise<Uint8Array>`

Decifra un PDF usando la password owner o user. Se il file non è cifrato, la funzione ritorna semplicemente il PDF invariato (no-op). Con una password errata la Promise viene rigettata.

```ts
const decrypted = await decrypt_pdf(encryptedBytes, "user-secret");
```

## `is_password_protected(file: Uint8Array): Promise<boolean>`

`true` se il PDF non si apre senza password, cioè se ha una password user. Un PDF così risulta senza pagine finché non lo si decifra con `decrypt_pdf`. Un PDF con la sola password owner risulta `false`.

```ts
if (await is_password_protected(bytes)) bytes = await decrypt_pdf(bytes, password);
```

## `page_count(file: Uint8Array): Promise<number>`

Ritorna il numero di pagine di un PDF. Utile per sapere quante anteprime richiedere a `render_page_preview`.

```ts
const count = await page_count(bytes);
```

## `annotate_pdf(file, assets, assetsMeta, annotations): Promise<Uint8Array>`

Disegna immagini sulle pagine di un PDF esistente — firme, timbri — in **una sola passata**. Ritorna il PDF modificato.

Il modello è a due livelli, ed è la chiave di tutto:

- un **asset** è un'immagine, caricata una volta;
- un'**annotazione** è una sua comparsa su una pagina.

La stessa firma su cinquanta pagine sono cinquanta annotazioni che puntano a un solo asset, e nel PDF risultante diventano **un solo XObject** referenziato da cinquanta pagine: la differenza fra un file da 1MB e uno da 50MB. Un asset a cui nessuna annotazione fa riferimento non finisce nemmeno nel file.

I parametri:

- **`assets`**: un array di `Uint8Array`, uno per immagine, con RGBA8 grezzo (`width * height * 4` byte) **già decodificato**. La decodifica del PNG la fa il browser con la canvas (vedi `www/src/image-io.ts`), non il Rust: è la ragione per cui questa funzione non tira dentro nessuna libreria di decodifica immagini e resta nella build "core". Il canale alpha diventa una `/SMask`, quindi la trasparenza è preservata e una firma non copre il testo sotto.
- **`assetsMeta`**: `[{ width, height }]`, parallelo ad `assets`.
- **`annotations`**: `[{ page, x, y, width, rotation?, kind: "image", asset }]`, dove `asset` è l'indice dentro `assets`. `x`/`y`/`width` sono **frazioni (0..1) della pagina come la si vede**, con origine in alto a sinistra — le stesse coordinate del riquadro che l'utente trascina sull'anteprima. L'altezza non è un parametro: deriva da `width` e dalle proporzioni dell'immagine, così un'immagine non può essere stirata.
- **`rotation`** (opzionale, default 0): gradi **in senso orario come li vede chi guarda la pagina**, lo stesso verso di `/Rotate`. La rotazione avviene attorno al centro dell'immagine, quindi non ne sposta la posizione, e `x`/`y`/`width` restano quelli del rettangolo **non ruotato**. Ometterlo equivale a passare `0`.
- **`opacity`** (opzionale, default 1): da 0 a 1. Diventa uno stato grafico `/ExtGState` con `ca`/`CA`, uno solo per ogni opacità usata, condiviso dalle pagine.
- **`layer`** (opzionale, default `"over"`): `"over"` disegna sopra il contenuto della pagina. `"under"` lo disegna prima, quindi non copre niente, ma sparisce dietro qualsiasi cosa opaca, come una scansione.

Le pagine con `/Rotate` sono gestite: il content stream non sa nulla di quella rotazione (il visualizzatore la applica per conto suo), quindi la matrice viene convertita dallo spazio visualizzato a quello della pagina, e l'immagine ruotata di conseguenza per apparire dritta.

```ts
const firma = await imageToRgba(pngFile); // canvas, lato browser
const annotato = await annotate_pdf(
  bytes,
  [firma.pixels],
  [{ width: firma.width, height: firma.height }],
  // La stessa firma, in fondo a pagina 1 e a pagina 2, la seconda inclinata.
  [
    { page: 1, x: 0.6, y: 0.8, width: 0.25, kind: "image", asset: 0 },
    { page: 2, x: 0.6, y: 0.8, width: 0.25, rotation: -12, kind: "image", asset: 0 },
  ],
);
```

> I buffer dei pixel vanno passati in un array a sé e non dentro oggetti: il worker trasferisce (senza copiare) solo gli `Uint8Array` che trova negli array degli argomenti, e trasferirli **svuota** quelli del chiamante — passa copie se ti servono ancora.

## `read_metadata(file: Uint8Array): Promise<PdfMetadata>`

Legge il dizionario `/Info` del documento. Ritorna un oggetto semplice con **solo le chiavi effettivamente presenti** nel PDF: un documento senza metadati legge `{}`, e un campo assente resta assente (non diventa stringa vuota).

I campi sono `title`, `author`, `subject`, `keywords`, `creator`, `producer`, `creationDate`, `modDate`. Le due date sono la stringa PDF grezza (`"D:20240115103000+01'00'"`), non convertita: il formato porta un offset (`+HH'mm'`) che nessun tipo nativo JS rappresenta, e rimaneggiarlo perderebbe informazione sulle molte date malformate dei PDF reali.

```ts
const { title, author } = await read_metadata(bytes);
```

## `write_metadata(file: Uint8Array, patch): Promise<Uint8Array>`

Scrive il dizionario `/Info`, creandolo se il documento non ne aveva uno. `patch` è **a tre stati per campo**:

| valore | effetto |
| --- | --- |
| chiave assente dall'oggetto | il campo resta com'è |
| stringa | imposta il campo |
| `null` | **cancella** la chiave dal dizionario |

È la distinzione che permette di svuotare l'autore senza toccare il titolo. Una chiave sconosciuta viene rifiutata con un errore invece di finire nel trailer.

```ts
// Imposta il titolo, cancella l'autore, lascia tutto il resto com'è.
const updated = await write_metadata(bytes, { title: "Relazione", author: null });
```

Il testo non ASCII viene codificato in UTF-16BE (ASCII resta in PDFDocEncoding), quindi accenti e alfabeti non latini sopravvivono al giro completo.

## `read_form(file: Uint8Array): Promise<PdfForm>`

Il modulo del PDF (AcroForm): `{ fields, xfa, needAppearances, signed, scripts }`. Un PDF senza modulo dà `fields: []`.

- `fields`: i campi nell'ordine di tabulazione (pagina per pagina, l'ordine dei widget su ciascuna: `/Annots`, o per righe e per colonne con `/Tabs /R` e `/C`). Ogni campo è `{ name, kind, value, defaultValue, options, readOnly, required, multiline, password, comb, maxLen, multiSelect, editable, align, font, widgets }`:
  - `name`: il nome completo (i `/T` del campo e dei suoi antenati uniti da `.`), la chiave di `fill_form`. Resta lo stesso quando un'operazione rinumera gli oggetti. Più widget con lo stesso nome sono un campo solo.
  - `kind`: `"text"`, `"checkbox"`, `"radio"`, `"combo"` (menu), `"list"` (elenco), `"button"` (pulsante, senza valore) o `"signature"`.
  - `value` e `defaultValue`: una stringa (per caselle e radio il nome dello stato acceso), un array di stringhe (un elenco a scelta multipla, sempre un array) o `null` (vuoto, spento).
  - `options`: le scelte di menu ed elenchi, `[{ export, label }]`: il valore scritto nel file e quello mostrato.
  - `align`: `"left"`, `"center"` o `"right"` (`/Q`); `font`: `{ family, bold, italic, size, color }`, il font standard con cui si disegna il campo secondo il suo `/DA` (`size` 0 = automatica, `color` `#rrggbb`).
  - `widgets`: i riquadri sulle pagine, `[{ page, x, y, width, height, rotation, onState, hidden, background, border }]`, in frazioni della pagina come si vede (parte mostrata, `/Rotate` applicato, dall'alto a sinistra), come `list_images`. `rotation` sono i gradi in senso orario di cui il contenuto del campo è girato come si vede la pagina (0 = dritto: `/MK /R` e `/Rotate` insieme); `onState` lo stato acceso di quel widget, per caselle e radio; `background` e `border` i colori di `/MK`.
- `xfa`: `"none"`, `"hybrid"` (XFA insieme ai campi AcroForm: `fill_form` toglie l'XFA, altrimenti i lettori XFA mostrerebbero i valori vecchi) o `"dynamic"` (solo XFA: niente da compilare qui).
- `needAppearances`: `/NeedAppearances` è attivo.
- `signed`: c'è un campo firma firmato. Ogni modifica riscrive il file e invalida la firma.
- `scripts`: ci sono azioni o calcoli (`/AA`, `/CO`), che non vengono eseguiti.

Nel modello: `PdfDocument.getForm`, `setFieldValue` (valori pendenti, annullabili), `resetFieldValue`, `flattenForm`.

## `fill_form(file: Uint8Array, values: Record<string, FieldValue>): Promise<Uint8Array>`

Compila il modulo. `values` va dai nomi completi ai valori: una stringa (testo, la scelta di un menu, lo stato acceso di una casella o di un radio), un array di stringhe (un elenco), `true`/`false` (una casella) o `null` (svuota, spegne). Si controlla tutto prima di scrivere: un nome sconosciuto, un campo in sola lettura, un pulsante o una firma, una scelta che il campo non ha (salvo un menu modificabile), un testo oltre `/MaxLen`, e non cambia niente.

Scrive `/V` (testo in PDFDocEncoding, o UTF-16 se serve), `/AS` sui widget di caselle e radio, `/I` per gli elenchi, e **disegna gli aspetti** (`/AP /N`) dei campi compilati e di quelli che non ne hanno: `/NeedAppearances` non basta, molti lettori (e hayro, che fa le anteprime) lo ignorano. Il testo è in un font standard (Helvetica, Times o Courier, scelto dal `/DA`; Helvetica per font incorporati o sconosciuti) con WinAnsiEncoding: i caratteri fuori diventano `?` nell'aspetto, il valore in `/V` resta intero. Dimensione 0 = la più grande che sta (a capo nei campi multilinea); comb, password (asterischi), allineamento, sfondo e bordo di `/MK` e `/MK /R` sono rispettati. Un elenco disegna le righe visibili con le scelte evidenziate. Caselle e radio con i loro aspetti cambiano solo `/AS`; senza aspetti ricevono un segno ZapfDingbats (`/MK /CA`, o ✔ e ●). Un modulo XFA ibrido perde l'XFA.

## `flatten_form(file: Uint8Array, names?: string[] | null): Promise<Uint8Array>`

Appiattisce il modulo: i campi in `names` (nomi completi; tutti se `null` o assente) si disegnano nel contenuto delle loro pagine come si vedono e smettono di essere campi. Ogni aspetto diventa un Form XObject disegnato sopra il contenuto (che non si decodifica, si avvolge in `q … Q`), con la matrice con cui lo disegnano i lettori; un widget senza aspetto lo riceve prima, uno nascosto sparisce senza disegno. Widget e campi escono dal file, e l'AcroForm dal catalogo quando non resta nessun campo. Un nome sconosciuto non cambia niente.

N per foglio (`nup_pdf`) e libretto (`booklet_pdf`) appiattiscono il modulo prima di comporre: i fogli sono pagine nuove, senza widget, e i valori sparirebbero.

## `read_outline(file: Uint8Array): Promise<OutlineEntry[]>`

L'indice (segnalibri) del PDF come **lista piatta in ordine di lettura**, vuota se il documento non ne ha. Ogni voce è `{ title, level, page?, top?, open, uri?, color?, bold?, italic? }`:

- `level` vale 1 per il primo livello; i figli di una voce la seguono con `level + 1`;
- `page` è 1-based, ed è assente se la voce punta fuori dal documento;
- `top` è la posizione sulla pagina, in unità PDF dal basso, se la destinazione la indica;
- `open` dice se i figli si vedono aperti all'apertura del documento;
- `uri` è l'indirizzo web che la voce apre al posto di una pagina (azione `/URI`), se lo fa;
- `color` (`#rrggbb`), `bold` e `italic`: come il lettore mostra il titolo (`/C`, `/F`), se non nel modo normale.

Le altre azioni (aprire un altro file, eseguire JavaScript…) non si leggono: la voce resta, senza pagina.

## `write_outline(file: Uint8Array, entries: OutlineEntry[]): Promise<Uint8Array>`

Sostituisce l'indice con `entries`, nella stessa forma restituita da `read_outline`. Un array vuoto toglie l'indice. Una voce con `page` punta alla pagina; altrimenti, con `uri`, apre l'indirizzo.

```ts
const outline = await read_outline(bytes);
const updated = await write_outline(bytes, [{ title: "Copertina", level: 1, page: 1, open: true }, ...outline]);
```

## `list_images(file: Uint8Array): Promise<{ images, placements }>`

Le immagini già presenti nel PDF:

- `images`: ogni immagine distinta, con `{ key, width, height, format, bytes, colorSpace?, bitsPerComponent?, hasMask, inline }`. `format` vale `jpeg`, `jpx`, `jbig2`, `ccitt`, `flate`, `lzw`, `rle`, `raw` o `other`; `bytes` è la dimensione dei dati compressi.
- `placements`: ogni punto in cui un'immagine è disegnata, con `{ id, page, image, corners, x, y, width, height, sharedPages }`.
  - Le coordinate sono frazioni della pagina visibile, con l'origine in alto a sinistra.
  - `image` è la `key` dell'immagine disegnata.
  - `sharedPages` elenca le altre pagine che disegnano la stessa Form: togliendo l'immagine da una, sparisce anche da quelle.
  - `clipped` vale `true` quando dove è disegnata c'è un tracciato di ritaglio (`W`/`W*`, o il `/BBox` di una Form): una parte potrebbe non vedersi, e spostata potrebbe essere tagliata.
  - `rotation` dice quanto è ruotata sulla pagina mostrata: l'angolo del bordo superiore, in gradi in senso orario, tra -180 e 180. Un'immagine dritta ha 0.

## `move_images(file: Uint8Array, moves): Promise<Uint8Array>`

Sposta, ridimensiona e ruota immagini già presenti nel PDF. `moves` è `[{ id, x, y, width, height, rotation? }]`:
- `id` viene da `list_images`;
- `x`, `y`, `width`, `height` sono il nuovo riquadro, nello stesso sistema dei piazzamenti (frazioni della pagina come si vede, origine in alto a sinistra);
- `rotation` sono i gradi in senso orario di cui girare l'immagine in più, attorno al centro del nuovo riquadro. Il giro si calcola in punti, così non si deforma su una pagina non quadrata.

Il disegno non viene riscritto. Viene racchiuso in `q <m> cm … Q`, dove `m` porta il vecchio riquadro sul nuovo, quindi:
- l'immagine conserva specchiature, rotazioni e trasformazioni intorno;
- gli `id` restano gli stessi, e una rimozione in sospeso ritrova l'immagine.

La funzione rifiuta, senza toccare niente:
- un'immagine dentro una Form disegnata anche da altre pagine (`sharedPages`), perché si sposterebbe anche lì;
- un riquadro senza misura;
- una trasformazione degenere.

```ts
const [first] = (await list_images(bytes)).placements;
const moved = await move_images(bytes, [{ id: first.id, x: 0.1, y: 0.1, width: first.width / 2, height: first.height / 2 }]);
```

## `remove_images(file: Uint8Array, placements: string[]): Promise<Uint8Array>`

Toglie le immagini disegnate nei punti indicati, usando gli `id` di `placements` restituiti da `list_images`. Un'immagine che non viene più disegnata da nessuna parte viene eliminata dal file. Il contenuto della pagina viene modificato come byte, senza ricodificarlo, quindi il resto della pagina resta intatto, comprese le immagini inline.

```ts
const { placements } = await list_images(bytes);
const lighter = await remove_images(bytes, placements.filter((p) => p.page === 1).map((p) => p.id));
```

## `extract_image(file: Uint8Array, key: string, maxSize?: number): Promise<{ mime, width, height, bytes }>`

**Solo nella build "full".** Restituisce un'immagine del PDF (`key` da `list_images`) come file a sé: il JPEG così com'è memorizzato quando possibile, altrimenti un PNG. `maxSize`, se indicato, limita il lato più lungo, utile per le miniature.

```ts
const { mime, bytes: data } = await extract_image(bytes, images[0].key);
const url = URL.createObjectURL(new Blob([data], { type: mime }));
```

## `replace_image(file: Uint8Array, key: string, image: Uint8Array): Promise<Uint8Array>`

**Solo nella build "full".** Mette la figura `image` (un file JPEG o PNG) al posto dell'immagine `key` (da `list_images`), **ovunque sia disegnata**: in ogni pagina e in ogni Form. Si riscrive l'oggetto immagine mantenendone l'id, quindi i contenuti delle pagine, con le loro `cm`, restano com'erano.

- Una figura di **proporzioni diverse** viene adattata nel riquadro della vecchia, centrata, con margini trasparenti (maschera `SMask`): niente si sposta e niente si deforma.
- Un **JPEG** che non va né ruotato (orientamento EXIF) né adattato entra byte per byte. Altrimenti una foto resta JPEG (qualità 90) e un PNG resta senza perdita (Flate).
- Rifiuta le immagini inline (scritte dentro la pagina) e le maschere (`/ImageMask`). Accetta solo JPEG e PNG: altri formati vanno convertiti prima, per esempio con un canvas.

```ts
const { images } = await list_images(bytes);
const updated = await replace_image(bytes, images[0].key, logoPng);
```

## `compress_images(file: Uint8Array, options?): Promise<{ bytes, considered, recompressed, bytesBefore, bytesAfter }>`

**Solo nella build "full".** Ricomprime le immagini in JPEG, ridotte alla risoluzione che serve **dove sono disegnate più grandi**. `options` è `{ level?: "high" | "balanced" | "small" }`, predefinito `"balanced"`:

| livello | risoluzione | qualità JPEG |
| --- | --- | --- |
| `high` | 220 dpi | 85 |
| `balanced` | 150 dpi | 75 |
| `small` | 100 dpi | 60 |

- Un'immagine che non diventerebbe almeno un decimo più leggera resta com'era.
- Restano com'erano anche le scansioni in bianco e nero (JBIG2, CCITT, 1 bit), le maschere, le immagini inline e quelle sotto 8 KB.
- La trasparenza resta, come `SMask`.
- Restituisce il nuovo PDF (`bytes`) e i conteggi: `considered` (immagini che si potevano ricomprimere), `recompressed` (quelle ricompresse davvero) e la loro dimensione prima e dopo (`bytesBefore`, `bytesAfter`, maschere comprese).

```ts
const { bytes: lighter, recompressed } = await compress_images(bytes, { level: "small" });
```

## `optimize_pdf(file: Uint8Array, options?): Promise<{ bytes, bytesBefore, bytesAfter, removed, deduplicated, recompressed, signed, encrypted, fullFonts, fullFontBytes }>`

Una copia più leggera **senza perdere niente**: quello che si vede resta identico. Anche nella build "core". In ordine:

1. toglie le miniature delle pagine (`/Thumb`) e i dati privati delle applicazioni (`/PieceInfo`, nel catalogo, nelle pagine e nei Form);
2. converte in Flate i filtri vecchi (ASCIIHex, ASCII85, LZW, RunLength). Le foto e le scansioni (DCT, JPX, JBIG2, CCITT) restano byte per byte: si toglie solo un eventuale filtro di testo davanti;
3. comprime con Flate gli stream senza filtro;
4. elimina gli oggetti che nessuno usa più e **unisce gli oggetti identici**: stream (contenuti, immagini, file dei font, Form), font, descrittori, codifiche, stati grafici e spazi colore. Un documento unito a sé stesso torna circa alla dimensione di una copia. Pagine, annotazioni, campi modulo ed elementi di struttura non si uniscono mai;
5. salva con object stream e cross-reference stream (PDF 1.5).

`options` è `{ removeXmp?: boolean, maxCompression?: boolean }`, entrambi spenti:
- `removeXmp`: toglie anche i metadati XMP (`/Metadata`). Di default restano, perché un PDF/A ne ha bisogno. Lo stream XMP non viene mai compresso, come chiede PDF/A, e un PDF/A-1 si salva senza object stream (PDF 1.4).
- `maxCompression`: ricomprime al livello massimo gli stream Flate senza predittore, se diventano almeno il 5% più piccoli. È più lento: sul libro da 44 MB (build nativa) 3,7 s invece di 0,13, per 39,2 MB invece di 42,5.

Il report:
- `removed`: oggetti tolti (non raggiungibili, miniature, dati privati, XMP se chiesto), esclusi quelli uniti;
- `deduplicated`: oggetti uniti a uno identico;
- `recompressed`: stream compressi meglio;
- `signed`: il file è firmato. Dopo questa operazione, come dopo ogni modifica, le firme non sono più valide;
- `encrypted`: il file era cifrato (limitazioni senza password di apertura). Il risultato non lo è: `restore_encryption(file, bytes)` rimette le limitazioni, ma senza object stream;
- `fullFonts`, `fullFontBytes`: font incorporati interi invece che come sottoinsieme, e quanto pesano. Questa funzione non li riduce.

Un file che si apre solo con una password viene rifiutato: va prima sbloccato con `decrypt_pdf`.

```ts
const { bytes: lighter, bytesBefore, bytesAfter, signed } = await optimize_pdf(bytes);
```

## `render_page_preview(file: Uint8Array, page: number, scale: number): Promise<Uint8Array>`

> Dietro la feature Cargo `preview` (attiva di default, ma assente in una build "core" - vedi docs/architecture.md). Nel frontend `www/`, chiamarla è ciò che fa scaricare `pdfrs-full` (`pkg-full/`, ~4.3MB) al posto del solo pacchetto `pdfrs` core - vedi docs/development.md.

Renderizza `page` (1-indicizzata) in un'immagine PNG, per una preview/thumbnail nel frontend. `scale` moltiplica la dimensione nativa della pagina (es. `0.4` per una miniatura piccola, `1.5` per una preview più nitida). Si aspetta byte **già decriptati** — per un PDF cifrato, passa prima l'output di `decrypt_pdf`.

```ts
const count = await page_count(bytes);
for (let page = 1; page <= count; page++) {
  const png = await render_page_preview(bytes, page, 0.4);
  const url = URL.createObjectURL(new Blob([png], { type: "image/png" }));
  // usa `url` come src di un <img> per mostrare la card della pagina
}
```

## `new PreviewDocument(file: Uint8Array)`

> Dietro la feature Cargo `preview`, come `render_page_preview`: solo in `pdfrs.js/full`.

Un PDF letto una volta e tenuto in memoria, per disegnarne molte pagine. `render_page_preview` copia e rilegge l'intero file per ogni pagina. `PreviewDocument` invece copia il file nella memoria wasm e lo legge (xref, trailer, albero delle pagine) solo quando viene creato; font, glifi e spazi colore comuni alle pagine li decodifica alla prima pagina che li usa. Le immagini decodificate non le tiene, quindi la memoria non cresce con un documento pieno di scansioni.

- `page_count`: il numero di pagine.
- `render_page(page, scale)`: la pagina (1-indicizzata) in PNG, sincrona, con lo stesso `scale` di `render_page_preview`. Lancia un errore per una pagina che non c'è, e l'oggetto resta usabile.
- `page_text(page)`: il testo della pagina con la posizione di ogni glifo: un array di run (una per operazione che mostra testo, nell'ordine in cui si disegnano), ognuna `{ glyphs: [{ s, x, y, w, h }] }`, con quello che il glifo legge (di solito un carattere, di più per una legatura) e il suo riquadro in frazioni della pagina come si vede, dall'alto a sinistra. C'è anche il testo invisibile dell'OCR; i glifi senza Unicode noto restano fuori. Lo Unicode viene da `ToUnicode`, poi dal nome del glifo (Adobe Glyph List), poi da nomi come `uni0041`: buono per cercare, non una garanzia. Nel modello: `PdfDocument.getPageText` e `searchText`.
- `content_bounds(page, longSide?, threshold?, minShare?)`: dove sta il contenuto della pagina, in frazioni della pagina come si vede (quello che prende `crop_pages`), o `null` per una pagina bianca. Si legge dalla pagina disegnata a circa `longSide` pixel (800), quindi vede quello che vede un lettore e funziona sulle scansioni: un pixel conta se un canale è sotto `threshold` (245), una riga o una colonna solo se almeno `minShare` dei suoi pixel contano (0,002), così la polvere di una scansione non conta. Nel modello: `PdfDocument.cropToContent`.
- `render_page_pixels(page, scale)`: la stessa pagina in pixel grezzi, senza PNG: un `PagePixels` con `width`, `height` e `data` (RGBA, 4 byte per pixel dall'alto a sinistra, tutti opachi). Per una pagina mostrata grande, dove codificare un PNG e farlo decodificare al browser costa quasi quanto disegnarla (su una scansione, tre quarti del tempo). In un browser: `new ImageData(new Uint8ClampedArray(p.data.buffer), p.width, p.height)`, poi `p.free()`.
- `free()`: libera la memoria wasm. Va chiamata quando il documento non serve più: il garbage collector non la libera da solo. Dove il browser supporta `using`, si può dichiarare con `using`.

Il costruttore lancia un errore se il file non è un PDF leggibile. Come `render_page_preview`, si aspetta byte già decifrati.

```ts
const document = new PreviewDocument(bytes);
try {
  for (let page = 1; page <= document.page_count; page++) {
    const png = document.render_page(page, 0.4);
    // ...
  }
} finally {
  document.free();
}
```

Il pool di anteprime di `pdfrs-editor` lo usa così: ogni worker tiene un `PreviewDocument` per i documenti che sta disegnando (vedi `pdfrs.worker.ts`). Su un libro da 44 MB una miniatura passa da circa 38 a circa 31 ms per worker; sui file piccoli la differenza non si vede.

Nel modello, `PdfDocument.getPageImage(id, scale)` usa `render_page_pixels` nel pool e restituisce la pagina come `ImageBitmap` pronta da disegnare (`PageImage`: `bitmap`, `width`, `height` e le informazioni della pagina). Tiene le ultime sei pagine o scale chieste; la bitmap appartiene a quella cache, che la chiude quando la lascia andare o quando cambia la baseline: va disegnata subito (`drawImage`) e non va chiusa da chi la riceve. La richiesta passa davanti alle miniature già in coda.

## `image_to_pdf(file: Uint8Array, options): Promise<Uint8Array>`

> Dietro la feature Cargo `image-import` (attiva di default, ma assente in una build "core" - vedi docs/architecture.md). Stesso discorso di `render_page_preview` sopra per il lazy-loading di `pdfrs-full` nel frontend.

Converte un **JPEG** in un PDF di una pagina, così può essere unito/combinato con PDF veri usando `merge_pdfs`/`compose_pdf` senza altro codice — una volta convertita, per il resto dell'API è un PDF come un altro. Solo JPEG per ora (RGB o scala di grigi; i JPEG CMYK vengono rifiutati); i byte JPEG sono incorporati così come sono (`/Filter /DCTDecode`), senza ridecodificare i pixel.

`options` (tutti i campi opzionali, `{}`/`undefined`/`null` vanno bene):

```ts
interface ImagePageOptions {
  pageSize?: "native" | "a4" | "letter"; // "native" (default): la pagina è grande esattamente quanto l'immagine
  orientation?: "portrait" | "landscape" | "auto"; // ignorato con "native"; "auto" (default) segue l'aspect ratio dell'immagine
}
```

```ts
// pagina grande quanto l'immagine stessa
const imagePdf = await image_to_pdf(jpegBytes, {});

// su una pagina A4, centrata e scalata per stare dentro i margini
const onA4 = await image_to_pdf(jpegBytes, { pageSize: "a4" });

// combinarla con un PDF vero è già tutto qui, nessuna API nuova
const combined = await merge_pdfs([imagePdf, otherPdfBytes]);
```

## `nup_pdf(file: Uint8Array, options?): Promise<Uint8Array>`

Riorganizza le pagine di un documento posizionando più pagine su un singolo foglio (**N-up layout** / *imposizione multipagina*). L'elaborazione è **100% vettoriale** e basata su Form XObjects: il testo rimane selezionabile, la grafica nitida e il peso del file invariato.

`options` (tutti i campi opzionali):

```ts
interface NUpOptions {
  pageSize?: "a3" | "a4" | "a5" | "letter" | "legal" | "native"; // default "a4"
  orientation?: "portrait" | "landscape" | "auto"; // default "auto"
  layout?: 1 | 2 | 4 | 6 | 8 | 9 | 16 | { rows: number; cols: number }; // default 2 (2-up)
  direction?: "horizontal" | "vertical"; // default "horizontal" (1 2 / 3 4)
  margin?: number; // margine esterno in punti PDF (default: 15.0)
  spacing?: number; // spaziatura tra celle in punti PDF (default: 10.0)
  drawBorders?: boolean; // disegna bordo sottile attorno a ciascuna miniatura (default: false)
  autoRotate?: boolean; // auto-ruota a 90° se ottimizza l'area utile (default: true)
}
```

```ts
// 4 pagine per foglio su A4 Portrait con bordi
const nupPdf = await nup_pdf(bytes, {
  layout: 4,
  pageSize: "a4",
  orientation: "portrait",
  drawBorders: true,
});
```

## `booklet_pdf(file: Uint8Array, options?): Promise<Uint8Array>`

Esegue l'imposizione per la creazione di **libretti rilegati / fascicoli pieghevoli al centro** (*saddle-stitch booklet*).
Calcola automaticamente la sequenza fascicolata a 2 pagine per facciata (es. per 4 pagine: foglio 1 fronte $[4, 1]$, retro $[2, 3]$) e gestisce il padding a multipli di 4 con pagine bianche.

`options` (tutti i campi opzionali):

```ts
interface BookletOptions {
  pageSize?: "a3" | "a4" | "a5" | "letter" | "legal" | "native"; // default "a4" (crea libretto A5)
  orientation?: "portrait" | "landscape" | "auto"; // default "landscape" (per piega verticale)
  binding?: "left" | "right"; // default "left" (sinistra->destra occidentale; "right" per manga/RTL)
  duplex?: "bothSides" | "frontOnly" | "backOnly"; // default "bothSides"
  margin?: number; // margine esterno in punti PDF (default: 15.0)
  gutter?: number; // margine centrale di piega in punti PDF (default: 10.0)
  drawBorders?: boolean; // disegna bordi sottili attorno a ciascuna pagina (default: false)
  drawFoldLine?: boolean; // disegna linea tratteggiata sulla piega centrale (default: false)
  autoRotate?: boolean; // default: true
}
```

```ts
// Genera un libretto A5 stampabile su fogli A4 orizzontali fronte/retro
const bookletPdf = await booklet_pdf(bytes, {
  pageSize: "a4",
  orientation: "landscape",
  binding: "left",
  drawFoldLine: true,
});
```

## Gestione errori

Ogni funzione rigetta la Promise invece di lanciare un'eccezione non gestita o mandare in panic il modulo wasm. Esempio:

```ts
try {
  await decrypt_pdf(bytes, "wrong-password");
} catch (err) {
  console.error(err); // Error: failed to read PDF: invalid password for encrypted PDF
}
```

Vedi anche [`../www/src/main.ts`](../www/src/main.ts) per un esempio completo di integrazione di tutte le funzioni in una pagina reale.
