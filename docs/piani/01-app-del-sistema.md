# Piano 1 — pdfrs come un'app del sistema

Riguarda soprattutto pdfrs-app, con una piccola PR nel modello `pdfrs-editor`. Non dipende dalla scelta pdf.js / hayro.

## Obiettivo
- Con la PWA installata, «Apri con → pdfrs» funziona dal Finder e da Esplora risorse.
- ⌘S / Ctrl+S salva sul file aperto e ⇧⌘S fa «Salva come…». Dove l'API non c'è (Firefox, Safari) resta lo scaricamento.
- Un indicatore mostra i documenti non salvati, e chiudendo la scheda compare un avviso.
- Fase successiva: ricevere un PDF da «Condividi» su Android (`share_target`).

## Stato attuale
**Apertura dei file**
- `pickFiles` usa un `<input type=file>`, quindi non ci sono handle (`src/lib/files.ts:30-40`).
- Il drop prende solo `dataTransfer.files` (`src/composables/useFileDrop.ts:39-46`).
- `openFiles` legge tutto il file in memoria e chiama `register(id, file.name)` (`src/stores/editor.ts:829-848`). Il file su disco non serve più, quindi sovrascriverlo è sicuro.

**Salvataggio**
- `download` fa `downloadBytes(await doc.exportBytes(), pdfFileName(state.name))` (`editor.ts:1476-1479`).
- `downloadBytes` crea un Blob e un `a.download` (`files.ts:42-50`).
- «Scarica» sta in `DocumentToolbar.vue:135-143`; «Scarica protetto» in `LockedDocument.vue:85-91`.

**Cifratura**
- `exportBytes` passa sempre da `finished()` (`PdfDocument.ts:1846-1851`, `:1954`), che ricifra con `restore_encryption(openedWith, …)` se il file ha restrizioni, o decifra dopo `dropRestrictions` (`PdfDocument.ts:368-397`).
- Quindi salvare su un handle con `exportBytes` mantiene la cifratura come lo scaricamento.

**Modifiche in sospeso e cronologia**
- `hasPendingChanges()` (`PdfDocument.ts:514-525`) non vede le modifiche già fatte sul baseline (filigrana, immagine spostata, pagine inserite) e dopo «Applica modifiche» torna `false`: non può dire «non salvato».
- Undo e redo usano snapshot (`:612`, `:638`, `:687`): una revisione salvata nello snapshot basta.
- La UI mostra solo «modifiche in sospeso» (`DocumentToolbar.vue:83`).

**Documenti nati in memoria** — passano da `register` senza un file d'origine: unione (`editor.ts:1099`), N per foglio e libretto (`:1306`), divisione (`:1363`), estrazione (`:1381`), protezione (`:1416`), compressione (`:1438`), sblocco (`:1462`).

**Scorciatoie** — `onKeyDown` esce subito se il visualizzatore è aperto o il fuoco è in un campo (`EditorView.vue:33-35`). Non c'è ⌘S.

**PWA, service worker, estensione**
- `public/manifest.webmanifest` non ha `file_handlers`, `launch_handler` né `share_target`. Nessun `launchQueue` né `beforeunload` in `src/`.
- Il service worker è generato in `vite.config.ts:74-136`; il gestore `fetch` ignora tutto ciò che non è GET (`:104`). Si registra solo nel sito (`src/serviceWorker.ts:7`).
- L'estensione ha `"permissions": []` (`extension/manifest.base.json`); `background.js` apre solo l'editor.
- Gli e2e usano `waitForEvent('filechooser')` su «Apri file», anche in `e2e/extension.spec.ts`.

## Scelte di design
1. **«Non salvato» si calcola nel modello.** `PdfDocument` riceve un `revision` unico (contatore di modulo), salvato nello snapshot e ripristinato da undo e redo. Nuovi `markSaved()` e `hasUnsavedChanges()`. Dopo un commit lo stato resta «salvato» se lo era, perché `exportBytes` scrive gli stessi byte. Nell'app non si può fare bene: non vede le modifiche al baseline.
2. **Un documento appena aperto da un file è già salvato.** I derivati (unione, estrazione…) nascono con `neverSaved = true` nell'app; il primo salvataggio o scaricamento lo azzera. `unsaved = neverSaved || doc.hasUnsavedChanges()`.
3. **«Salva» scrive esattamente ciò che scrive «Scarica»** (`exportBytes`) e non applica le modifiche. Anche lo scaricamento chiama `markSaved()`: su Firefox l'avviso alla chiusura non resta sempre acceso.
4. **L'handle sta nello store, non nel modello**, in `DocumentInternals.handle`, fuori dalla reattività. Lo stato riceve `fileName: string | null` e `unsaved: boolean`. Handle solo per un PDF aperto da `showOpenFilePicker`, dal drop o da `launchQueue`. Mai per un JPEG (salvare sovrascriverebbe la foto con un PDF), mai per un derivato, mai per la copia sbloccata (toglierebbe la password all'originale senza dirlo).
5. **Prima l'handle, poi i byte.** `showSaveFilePicker` e `requestPermission` vogliono un gesto recente, e `exportBytes` può durare secondi:
   1. `queryPermission({mode:'readwrite'})`, poi `requestPermission`, oppure il picker se non c'è un handle;
   2. `exportBytes`;
   3. `createWritable`, `write`, `close` (scrive in un temporaneo e sostituisce solo a `close()`).
   - Permesso negato o scrittura fallita: avviso con l'azione «Salva come…» (il clic è un nuovo gesto). Picker annullato (`AbortError`): niente.
6. **Barra degli strumenti.** Con l'API: «Salva» primario (titolo «Salva su {file}», o «Salva come…» senza handle) e «Salva come…» secondario; «Scarica» sparisce. Senza l'API: «Scarica» come oggi, e ⌘S scarica. Dopo «Salva come…» il nome del documento diventa `handle.name`.
7. **Apertura.** «Apri file» e ⌘O usano `showOpenFilePicker` quando c'è, altrimenti `pickFiles`. «Inserisci pagine» resta con l'`<input>`. Se un handle punta a un file già aperto (`isSameEntry`), si seleziona quel documento.
8. **Manifest.** `file_handlers` (`action "./"`, `application/pdf` `.pdf`, `image/jpeg` `.jpg`/`.jpeg`); `launch_handler: {client_mode: ["focus-existing","auto"]}`. Niente `protocol_handlers`.
9. **`share_target` in una PR a parte.** POST multipart verso `./share-target`; il service worker lo intercetta prima del controllo `method !== 'GET'`, mette i file nella cache `pdfrs-shared` e risponde con un 303 a `./?shared`. All'avvio l'app li apre e svuota la cache. Nessun handle.
10. **Estensione: niente permessi nuovi.** Nelle pagine `chrome-extension://` l'API c'è, quindi Salva funziona; su Firefox si scarica. In MV3 `file_handlers` vale solo su ChromeOS. «Apri in pdfrs» da un PDF nel browser è da rimandare: servirebbero `activeTab`/`contextMenus`, il visualizzatore PDF di Chrome non mostra i menu delle estensioni, i link esterni vogliono `host_permissions` e `file://` un'opzione manuale.
11. **Tipi TypeScript** scritti a mano in `src/types/file-system-access.d.ts`. Nessuna dipendenza nuova.

## Passi

### Motore
Nessun cambiamento.

### pdfrs-editor (PR 1, S)
1. In `PdfDocument.ts`: `let nextRevision = 1` di modulo; campo `revision` e `savedRevisions: Set<number>` con la revisione d'apertura; `revision` in `DocumentSnapshot`, `snapshot()`, `restore()`; `recordSnapshot` assegna una revisione nuova.
2. `markSaved()` svuota il set e ci mette la revisione corrente; `hasUnsavedChanges()`; in `commit()`, se la revisione di prima era salvata, aggiungere anche la nuova.
3. Test in `www/e2e/pdf-model.mjs`: aperto = salvato; modifica → non salvato; undo fino al punto salvato → salvato; dopo `markSaved` un commit resta salvato; filigrana e `moveImage` → non salvato.
4. `docs/api.md`, `docs/development.md` (cronologia), `CHANGELOG.md`, `TODO.md`.

### App (PR 2, M: salvataggio e «Apri con»)
1. `src/types/file-system-access.d.ts`.
2. `src/lib/fileAccess.ts`: `canSaveToFiles()`, `pickOpenHandles()`, `pickSaveHandle(suggestedName, startIn?)`, `ensureWritable(handle)` → `'granted' | 'denied'`, `writeHandle(handle, bytes)`, `handlesFromDrop(dataTransfer)` (chiama `getAsFileSystemHandle()` in modo sincrono durante `drop`). Tipo `OpenedFile = { file: File; handle?: FileSystemFileHandle }`.
3. `useFileDrop` passa `OpenedFile[]`.
4. Store: `openFiles(OpenedFile[] | File[])`; `register(id, name, { handle?, derived? })` con `derived: true` per tutti i derivati; `DocumentState.fileName` e `unsaved` aggiornati in `sync()`; azioni `save()` e `saveAs()`; `download()` chiama `markSaved()`; `hasUnsavedDocuments` computed.
5. `src/composables/useLaunchQueue.ts`: `launchQueue.setConsumer` → `getFile()` → `openFiles`. Chiamato in `EditorView`.
6. `EditorView.vue`: ⌘S e ⇧⌘S prima dei controlli di `:33-35`, sempre con `preventDefault`; ⌘O col nuovo picker; `beforeunload` se ci sono documenti non salvati.
7. UI: Salva / Salva come / Scarica in `DocumentToolbar`, «Non salvato» accanto a «modifiche in sospeso»; pallino in `DocumentList`.
8. Manifest: `file_handlers`, `launch_handler`.
9. i18n nelle 5 lingue: `app.toolbar.save`, `saveTitle`, `saveAs`, `saveAsTitle`, `unsaved`, `app.documents.unsavedTitle`, `store.notices.saved`, `store.errors.cannotWrite`, `store.actions.saveAs`.
10. README: «Apri con», Salva, comportamento per browser.

### App (PR 3, S, facoltativa: share_target)
1. `vite.config.ts` (`writeServiceWorker`): ramo POST `share-target` prima di `:104`.
2. Manifest: `share_target` (`POST`, `multipart/form-data`, `files: [{name: 'pdf', accept: ['application/pdf', '.pdf']}]`).
3. All'avvio, con `?shared`: aprire i file dalla cache, svuotarla, `history.replaceState`.

## Test
**Unit (Vitest)**
- `fileAccess.spec.ts` con handle finti: permesso concesso, chiesto, negato; `AbortError`; drop con e senza `getAsFileSystemHandle`.
- `editor-store.spec.ts` (il `FakeDocument` riceve `markSaved`/`hasUnsavedChanges`): salva su handle e torna pulito; un derivato apre il picker; un JPEG non ha handle; senza API si scarica; permesso negato → avviso con «Salva come…»; `isSameEntry` seleziona il documento già aperto.

**e2e (Playwright)** — il dialogo nativo non si guida, serve un mock.
- `e2e/fixtures.ts`: `test` esteso con `addInitScript` che di default cancella `showOpenFilePicker`/`showSaveFilePicker`, così i test esistenti (anche `extension.spec.ts`) restano su `filechooser` e download.
- `e2e/save.spec.ts` con un finto file system in pagina (`Map` nome → byte; handle con `getFile`, `createWritable`, `queryPermission`, `requestPermission`, `isSameEntry`):
  1. aprire, ruotare, ⌘S, leggere i byte e controllare `/Rotate`;
  2. dopo l'unione, ⌘S apre `showSaveFilePicker` col nome suggerito;
  3. un file con restrizioni salvato è ancora cifrato;
  4. permesso negato → avviso;
  5. `beforeunload` con `page.close({runBeforeUnload:true})` e `page.on('dialog')`;
  6. `launchQueue` finto → il documento si apre.
- `share_target` in `website.spec.ts`: form multipart in pagina con un file via `DataTransfer`, `submit()`, il PDF si apre.

## Domande aperte
- Chiudere dalla lista un documento non salvato chiede conferma? Proposta: no, basta l'avviso alla chiusura della scheda.
- File cambiato su disco dopo l'apertura: oggi verrebbe sovrascritto. Controllo di `lastModified` con «Sovrascrivi?»: proposta, rimandare.
- Rinominare un documento con handle cambia solo il nome nell'app: basta così?
- `share_target` funziona solo con la PWA installata su Android: vale la PR 3 adesso?
- «Apri in pdfrs» nell'estensione: rimandarlo?

## Dimensione
**M** in tutto: pdfrs S (revisione e stato salvato) → app M (salvataggio, «Apri con», indicatore, avviso) → app S facoltativa (`share_target`).
