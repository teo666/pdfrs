# Changelog

`pdfrs.js` on npm. Versions follow `Cargo.toml`.

## Unreleased

### New functions

- `redact_pdf(file, areas, options)` (`full` build): true redaction. What lies under the areas is taken out of the file (text glyph by glyph, image pixels, paths, annotations, replacement text) and the areas filled; the file is written anew with nothing unreachable left. Reports what went and what couldn't be done exactly.
- `crop_pages(file, crops)`: crops pages (the `/CropBox`) to a box given as fractions of the page as shown, or shows the whole page again.
- `page_boxes(file)`: every page's MediaBox and the part of it shown.
- `optimize_pdf(file, options?)`: a lighter copy that loses nothing. Thumbnails and private application data go, old filters and unfiltered streams become Flate, identical objects (fonts, images, page contents) are stored once, and the file is saved with object streams. Reports what it did, whether the file is signed, and the fonts embedded whole. XMP metadata stays unless `removeXmp`.
- `read_form(file)`: the PDF's form (AcroForm): every field in tab order with its full name, kind, value, options, flags, font and widgets (boxes as fractions of the page as shown), and whether the form also has XFA, is signed or has scripts.
- `fill_form(file, values)`: fills fields by full name, writing `/V` and `/AS` and drawing the appearances of the fields filled and of those without one, in a standard font. Values are all checked first; a hybrid XFA form loses its XFA.
- `flatten_form(file, names?)`: draws the form's fields (all, or those named) into their pages as they look, and drops them as fields.
- `PreviewDocument.page_text(page)` (`full` build): a page's text, each glyph with what it reads as and its box on the page as shown, invisible OCR text included.
- `PreviewDocument.content_bounds(page)` (`full` build): where a page's content is, read off the page as drawn, for cropping white margins away.
- `PreviewDocument.render_page_pixels(page, scale)` (`full` build): a page as raw RGBA pixels (`PagePixels`: `width`, `height`, `data`), for a page shown big without encoding and decoding a PNG.

## 0.3.0

### New functions

- `watermark_pdf(file, options)`: a text watermark across the pages. The size fits the page or is given in points; options for angle, position, opacity, the pages, and over or under the content.
- `watermark_image_pdf(file, image, width, height, options)`: an image (RGBA) as a watermark, with the same options. Its transparency is kept, and one image object serves every page.
- `page_labels_pdf(file, options)`: page numbers, headers and footers. A short text per page, at a corner or the middle of the top or bottom edge.
- `blank_page_pdf(width, height)` and `page_sizes(file)`: an empty one-page PDF, and every page's size as shown.
- `move_images(file, moves)`: moves, resizes and turns images already in the PDF. Placement ids stay the same.
- `replace_image(file, key, image)`: another picture in the place of an image, everywhere it's drawn (`full` build).
- `compress_images(file, options)`: a lighter copy with the images recompressed, at three quality levels (`full` build).
- `read_permissions(file)`: what an encrypted PDF allows, read without the password.
- `restore_encryption(original, edited)`: encrypts an edit like its original (same passwords and permissions), for a file with restrictions and no password to open it.
- `PreviewDocument` (`full` build): a PDF read once, to render many pages. `render_page(page, scale)`, `page_count`, `free()`.

### Changed

- `encrypt_pdf(file, owner, user, options?)`: the new `options.permissions` restricts printing, copying, editing and the rest for the user password. Without it, everything is allowed, as before.
- `annotate_pdf`: each annotation can also take `opacity` and `layer` (`"over"` or `"under"` the content).
- `list_images`: each placement also has `clipped` (a clipping path applies where it's drawn) and `rotation`.
- `read_outline` / `write_outline`: entries keep their web link (`uri`), `color`, `bold` and `italic`.
- `merge_pdfs` and `compose_pdf` keep every source's form fields, not just the first's: a root field whose name an earlier file already uses gets a suffix (`_2`). `compose_pdf` and `split_pdf` drop the fields left without widgets on the pages kept. `nup_pdf` and `booklet_pdf` flatten the form first, so the values stay on the sheets.
- Stamps, text, images, N-up and booklet now work on the part of the page shown (CropBox within MediaBox), as the previews do.

### Faster previews

- Both builds are compiled with **WebAssembly SIMD**, which hayro's rasterizer uses. A page draws about four times faster, and `full` is smaller: 4.9 MB instead of 6.2. You now need a browser with WebAssembly SIMD: Chrome and Edge 91, Firefox 89, Safari 16.4 or later.
- Previews are encoded as RGB PNG with a faster compression, about 40% quicker to encode. They are still PNG, with the same pixels.

## Before 0.3.0

See the [git history](https://github.com/teo666/pdfrs/commits/main).
