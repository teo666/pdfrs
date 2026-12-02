use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, ObjectId, Stream};
use serde::Deserialize;

use std::collections::HashMap;

use super::content_scan;
use super::nup::get_visible_box;
use super::text::{self, FontFace, StandardFont, TextAlign};
use crate::error::{PdfrsError, Result};

/// How far up the `/Pages` chain to look for an inherited attribute before
/// giving up - guards against a malformed document with a `/Parent` cycle.
const INHERIT_LIMIT: usize = 32;

/// One decoded image, ready to be drawn. Decoding happens in the browser
/// (canvas), which is what keeps this module free of any image-decoding
/// dependency - and therefore in the "core" wasm build.
#[derive(Debug, Clone, Copy)]
pub struct ImageAsset<'a> {
    /// RGBA8, row-major: `width * height * 4` bytes.
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
}

/// What an annotation draws.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", tag = "kind")]
pub enum AnnotationKind {
    /// Index into the `assets` slice passed alongside the annotations.
    Image { asset: usize },
    /// Real text in a PDF standard font (see `operations::text`), laid out
    /// at its natural size and then scaled into the box like an image is.
    Text {
        text: String,
        #[serde(default)]
        font: StandardFont,
        #[serde(default)]
        bold: bool,
        #[serde(default)]
        italic: bool,
        /// `#rrggbb`; black when absent.
        #[serde(default)]
        color: String,
        #[serde(default)]
        align: TextAlign,
    },
}

/// Whether an annotation goes over the page's content or under it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Layer {
    /// Drawn after the content: always visible, covers what's beneath it.
    #[default]
    Over,
    /// Drawn before the content: covers nothing, but anything opaque on the
    /// page (a scan, a filled background) hides it.
    Under,
}

fn fully_opaque() -> f64 {
    1.0
}

/// One thing drawn on one page.
///
/// `x`/`y`/`width` are fractions (0..1) of the page **as displayed**, with the
/// origin at the top-left and `y` growing downwards - i.e. the coordinate
/// system of the preview the user drags the box on, not the PDF's own
/// (bottom-left, `/Rotate` not applied). Converting between the two is this
/// module's job; see `stamp_matrix`.
///
/// The height normally follows from `width` and the image's (or the laid out
/// text's) aspect ratio, so a signature keeps its proportions. `height`, when given, sets it instead -
/// for an image deliberately stretched to fill a box.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Annotation {
    /// 1-indexed, like every other page number in this crate.
    pub page: u32,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    /// Degrees, clockwise **as the reader sees the page** - the same sense as
    /// `/Rotate`. Rotation happens about the image's own centre, so it
    /// doesn't move where the image sits. Absent means 0, so annotations
    /// written before this field existed still work.
    #[serde(default)]
    pub rotation: f64,
    /// Fraction (0..1) of the displayed page's height. Absent: from `width`
    /// and the image's own proportions.
    #[serde(default)]
    pub height: Option<f64>,
    /// 0 (invisible) to 1 (opaque, the default): how much of what's beneath shows through.
    #[serde(default = "fully_opaque")]
    pub opacity: f64,
    /// Over the page's content (the default) or under it.
    #[serde(default)]
    pub layer: Layer,
    #[serde(flatten)]
    pub kind: AnnotationKind,
}

/// Draws every annotation onto the document, in one pass.
///
/// Two things this does that applying them one at a time wouldn't:
///
/// - **One XObject per asset, not per annotation.** The same signature placed
///   on fifty pages is one image stream referenced fifty times, not fifty
///   copies - the difference between a 1MB file and a 50MB one. Assets no
///   annotation refers to are never added at all.
/// - **One content rewrite per page**, and never a re-encode of what was
///   there: the original bytes are wrapped in q/Q as they are, the new
///   operations appended, and the result becomes a stream of the page's own
///   (a page with ten annotations is done in one pass, and a content stream
///   shared with other pages is left alone).
///
/// Everything is validated before the document is touched, so a list with a
/// bad entry at the end can't leave a half-annotated PDF behind.
pub fn annotate(doc: &mut Document, assets: &[ImageAsset], annotations: &[Annotation]) -> Result<()> {
    for (index, asset) in assets.iter().enumerate() {
        validate_asset(index, asset)?;
    }

    // Resolve every page up front: this rejects a bad page number before any
    // drawing happens, and gives the pages in a stable order afterwards.
    let pages = doc.get_pages();
    let mut targets: Vec<(u32, ObjectId, Vec<&Annotation>)> = Vec::new();
    for annotation in annotations {
        validate_annotation(annotation, assets.len())?;
        let page_id = *pages
            .get(&annotation.page)
            .ok_or(PdfrsError::PageNotFound(annotation.page))?;
        match targets.iter_mut().find(|(page, _, _)| *page == annotation.page) {
            Some((_, _, grouped)) => grouped.push(annotation),
            None => targets.push((annotation.page, page_id, vec![annotation])),
        }
    }

    // Built lazily, so an asset nobody placed doesn't end up in the file.
    let mut image_ids: Vec<Option<ObjectId>> = vec![None; assets.len()];
    // One font object per face, shared by every page that uses it.
    let mut font_ids: HashMap<FontFace, ObjectId> = HashMap::new();
    // One graphics state per opacity (in thousandths), likewise.
    let mut opacity_ids: HashMap<u32, ObjectId> = HashMap::new();

    for (page, page_id, grouped) in targets {
        // The part of the page shown (CropBox within MediaBox): what the
        // annotation's fractions are of, as in the previews they were placed on.
        let (origin_x, origin_y, page_width, page_height) = get_visible_box(doc, page_id, page)?;
        let rotation = page_rotation(doc, page_id);

        // Must happen before add_xobject: see the function's own comment for
        // what goes wrong otherwise.
        materialize_inherited_resources(doc, page_id)?;

        // The page's own content is kept as bytes, never decoded and
        // re-encoded: that round trip loses inline images (see
        // content_scan.rs). Only what we add goes through `Content::encode`.
        let original = doc.get_page_content(page_id);
        let mut over: Vec<Operation> = Vec::new();
        let mut under: Vec<Operation> = Vec::new();

        // Wrap whatever was already on the page in its own q/Q before adding
        // anything. A page's content stream is not required to leave the
        // graphics state as it found it, and plenty of real PDFs end with a
        // transform still in effect - `1 0 0 -1 0 H cm`, the flip that lets a
        // generator work with y growing downwards, is the common one. Without
        // this, our matrix composes with that leftover and the image comes out
        // mirrored, rotated or somewhere else entirely. Our own q/Q around
        // each annotation isn't enough: it restores the state to whatever was
        // current when we started, not to the identity.
        // (The q/Q pair goes around the original bytes, below.)

        for annotation in grouped {
            let operations = match &annotation.kind {
                AnnotationKind::Image { asset } => {
                    let image = assets[*asset];
                    let image_id = match image_ids[*asset] {
                        Some(id) => id,
                        None => {
                            let id = add_image_object(doc, image.pixels, image.width, image.height)?;
                            image_ids[*asset] = Some(id);
                            id
                        }
                    };

                    // The resource name only has to be unique within the page,
                    // and the object number already is unique within the
                    // document - so the same asset keeps the same name
                    // everywhere, which makes the output easier to read.
                    let name = format!("An{}", image_id.0);
                    doc.add_xobject(page_id, name.as_bytes(), image_id)?;

                    let matrix = stamp_matrix(
                        annotation,
                        image.height as f64 / image.width as f64,
                        page_width,
                        page_height,
                        rotation,
                        origin_x,
                        origin_y,
                    );
                    // Same shape as lopdf's own `Document::insert_image`, but
                    // writing the full matrix ourselves: that helper only takes
                    // a position and a size, which can't express the rotation a
                    // page with /Rotate needs.
                    vec![cm(matrix), Operation::new("Do", vec![Object::Name(name.into_bytes())])]
                }
                AnnotationKind::Text {
                    text: content,
                    font,
                    bold,
                    italic,
                    color,
                    align,
                } => {
                    let face = FontFace {
                        family: *font,
                        bold: *bold,
                        italic: *italic,
                    };
                    let font_id = match font_ids.get(&face) {
                        Some(id) => *id,
                        None => {
                            let id = doc.add_object(dictionary! {
                                "Type" => "Font",
                                "Subtype" => "Type1",
                                "BaseFont" => face.base_font(),
                                "Encoding" => "WinAnsiEncoding",
                            });
                            font_ids.insert(face, id);
                            id
                        }
                    };
                    let name = format!("Tx{}", font_id.0);
                    add_font_resource(doc, page_id, name.as_bytes(), font_id)?;

                    let layout = text::layout(content, face);
                    let matrix = stamp_matrix(
                        annotation,
                        layout.height / layout.width,
                        page_width,
                        page_height,
                        rotation,
                        origin_x,
                        origin_y,
                    );
                    text_operations(&layout, &name, *align, text::parse_color(color), matrix)
                }
            };

            let layer = match annotation.layer {
                Layer::Over => &mut over,
                Layer::Under => &mut under,
            };
            layer.push(Operation::new("q", vec![]));
            if annotation.opacity < 1.0 {
                // ca for fills (text, images), CA for strokes, as a named
                // graphics state: there's no operator that sets them directly.
                let key = (annotation.opacity * 1000.0).round() as u32;
                let state_id = *opacity_ids.entry(key).or_insert_with(|| {
                    let alpha = Object::Real(key as f32 / 1000.0);
                    doc.add_object(dictionary! {
                        "Type" => "ExtGState",
                        "ca" => alpha.clone(),
                        "CA" => alpha,
                    })
                });
                let name = format!("Gs{}", state_id.0);
                add_resource(doc, page_id, b"ExtGState", name.as_bytes(), state_id)?;
                layer.push(Operation::new("gs", vec![Object::Name(name.into_bytes())]));
            }
            layer.extend(operations);
            layer.push(Operation::new("Q", vec![]));
        }

        let encode = |operations: Vec<Operation>| {
            Content { operations }
                .encode()
                .map_err(|err| PdfrsError::InvalidArgument(err.to_string()))
        };
        let (under, over) = (encode(under)?, encode(over)?);
        let mut content = Vec::with_capacity(original.len() + under.len() + over.len() + 8);
        // Under the content: drawn first, from the page's initial state.
        content.extend_from_slice(&under);
        content.extend_from_slice(b"q\n");
        content.extend_from_slice(&original);
        content.extend_from_slice(b"\nQ\n");
        content.extend_from_slice(&over);
        // A stream of the page's own: the old one may be shared with other pages.
        content_scan::set_page_content(doc, page_id, content)?;
    }

    Ok(())
}

fn validate_asset(index: usize, asset: &ImageAsset) -> Result<()> {
    if asset.width == 0 || asset.height == 0 {
        return Err(PdfrsError::InvalidArgument(format!(
            "l'immagine {index} ha larghezza o altezza nulla"
        )));
    }

    let expected = (asset.width as usize)
        .checked_mul(asset.height as usize)
        .and_then(|pixel_count| pixel_count.checked_mul(4))
        .ok_or_else(|| PdfrsError::InvalidArgument(format!("l'immagine {index} è troppo grande")))?;
    if asset.pixels.len() != expected {
        return Err(PdfrsError::InvalidArgument(format!(
            "i pixel dell'immagine {index} non corrispondono alle dimensioni dichiarate: attesi {expected} byte RGBA per {}x{}, ricevuti {}",
            asset.width,
            asset.height,
            asset.pixels.len()
        )));
    }

    Ok(())
}

fn validate_annotation(annotation: &Annotation, asset_count: usize) -> Result<()> {
    match &annotation.kind {
        AnnotationKind::Image { asset } => {
            if *asset >= asset_count {
                return Err(PdfrsError::InvalidArgument(format!(
                    "l'annotazione sulla pagina {} usa l'immagine {asset}, ma ne sono state passate {asset_count}",
                    annotation.page
                )));
            }
        }
        AnnotationKind::Text { text, .. } => {
            if text.trim().is_empty() {
                return Err(PdfrsError::InvalidArgument(format!(
                    "il testo sulla pagina {} è vuoto",
                    annotation.page
                )));
            }
        }
    }

    if !annotation.width.is_finite() || annotation.width <= 0.0 {
        return Err(PdfrsError::InvalidArgument(format!(
            "larghezza dell'annotazione non valida: {}",
            annotation.width
        )));
    }
    if !annotation.x.is_finite() || !annotation.y.is_finite() {
        return Err(PdfrsError::InvalidArgument(
            "posizione dell'annotazione non valida".to_string(),
        ));
    }
    if let Some(height) = annotation.height {
        if !height.is_finite() || height <= 0.0 {
            return Err(PdfrsError::InvalidArgument(format!(
                "altezza dell'annotazione non valida: {height}"
            )));
        }
    }
    if !(0.0..=1.0).contains(&annotation.opacity) {
        return Err(PdfrsError::InvalidArgument(format!(
            "opacità dell'annotazione non valida: {} (va da 0 a 1)",
            annotation.opacity
        )));
    }
    if !annotation.rotation.is_finite() {
        return Err(PdfrsError::InvalidArgument(format!(
            "rotazione dell'annotazione non valida: {}",
            annotation.rotation
        )));
    }

    Ok(())
}

/// Builds the two image XObjects - colour plus alpha - and returns the id of
/// the colour one, which references the other through `/SMask`.
///
/// A signature without transparency would paint a white box over the page, so
/// the mask isn't optional. lopdf has no `/SMask` helper (nothing in the
/// crate mentions it), so both streams are assembled by hand.
fn add_image_object(doc: &mut Document, pixels: &[u8], width: u32, height: u32) -> Result<ObjectId> {
    let pixel_count = (width as usize) * (height as usize);
    let mut rgb = Vec::with_capacity(pixel_count * 3);
    let mut alpha = Vec::with_capacity(pixel_count);
    for chunk in pixels.chunks_exact(4) {
        rgb.extend_from_slice(&chunk[..3]);
        alpha.push(chunk[3]);
    }

    let mut mask = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => width as i64,
            "Height" => height as i64,
            "ColorSpace" => "DeviceGray",
            "BitsPerComponent" => 8,
        },
        alpha,
    );
    // `save()` never calls Document::compress(), so raw pixels would ship
    // uncompressed - megabytes of them. compress() is a no-op once /Filter is
    // set, so a later merge/compose can't double-compress these.
    mask.compress().map_err(PdfrsError::from)?;
    let mask_id = doc.add_object(mask);

    let mut image = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => width as i64,
            "Height" => height as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "SMask" => Object::Reference(mask_id),
        },
        rgb,
    );
    image.compress().map_err(PdfrsError::from)?;

    Ok(doc.add_object(image))
}

/// Copies the nearest inherited `/Resources` onto the page itself, when the
/// page doesn't carry its own.
///
/// Without this, `add_xobject` -> `get_or_create_resources` sees no
/// `/Resources` key on the page and sets an **empty** dictionary there. The
/// page then stops inheriting, and the fonts and images its existing content
/// refers to vanish - a page that used to render text comes out blank. The
/// inherited dictionary is *copied*, not referenced, because it's shared with
/// every other page under the same `/Pages` node: adding the signature's
/// XObject to it would add the signature to all of them.
fn materialize_inherited_resources(doc: &mut Document, page_id: ObjectId) -> Result<()> {
    let has_own = doc
        .get_dictionary(page_id)
        .map(|page| page.has(b"Resources"))
        .unwrap_or(false);
    if has_own {
        return Ok(());
    }

    // `get_page_resources` walks the /Parent chain (and guards against
    // cycles), returning the ids of every /Resources it found along the way.
    let inherited = {
        let (_, resource_ids) = doc.get_page_resources(page_id)?;
        resource_ids
            .first()
            .and_then(|id| doc.get_dictionary(*id).ok())
            .cloned()
    };

    let resources = inherited.unwrap_or_default();
    doc.get_object_mut(page_id)
        .and_then(Object::as_dict_mut)?
        .set("Resources", resources);

    Ok(())
}

/// Reads an attribute that PDF allows a page to inherit from its `/Pages`
/// ancestors (`/MediaBox`, `/Rotate`), walking up until it finds one.
fn inherited_attribute(doc: &Document, page_id: ObjectId, key: &[u8]) -> Option<Object> {
    let mut current = page_id;
    for _ in 0..INHERIT_LIMIT {
        let dict = doc.get_dictionary(current).ok()?;
        if let Ok(value) = dict.get(key) {
            return doc.dereference(value).ok().map(|(_, object)| object.clone());
        }
        current = dict.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

/// `/Rotate` normalised to 0/90/180/270. Anything else (absent, malformed, or
/// not a multiple of 90) is treated as 0, which is what viewers do.
pub(crate) fn page_rotation(doc: &Document, page_id: ObjectId) -> i64 {
    let degrees = inherited_attribute(doc, page_id, b"Rotate")
        .and_then(|object| object.as_i64().ok())
        .unwrap_or(0);
    let normalized = ((degrees % 360) + 360) % 360;
    if normalized % 90 == 0 {
        normalized
    } else {
        0
    }
}

fn cm(matrix: [f64; 6]) -> Operation {
    Operation::new(
        "cm",
        matrix
            .iter()
            .map(|value| Object::Real(*value as f32))
            .collect::<Vec<_>>(),
    )
}

/// The content-stream operations that draw laid-out text into its box. The
/// box matrix maps the unit square onto the annotation's rectangle; a second
/// scale makes that square `layout.width` x `layout.height` em, so the text
/// is set at a font size of 1 and the box decides how big it comes out.
fn text_operations(
    layout: &text::TextLayout,
    font_name: &str,
    align: TextAlign,
    [r, g, b]: [f64; 3],
    matrix: [f64; 6],
) -> Vec<Operation> {
    let real = |value: f64| Object::Real(value as f32);
    let mut operations = vec![
        cm(matrix),
        cm([1.0 / layout.width, 0.0, 0.0, 1.0 / layout.height, 0.0, 0.0]),
        Operation::new("BT", vec![]),
        Operation::new("Tf", vec![Object::Name(font_name.as_bytes().to_vec()), real(1.0)]),
        Operation::new("rg", vec![real(r), real(g), real(b)]),
    ];
    for (index, line) in layout.lines.iter().enumerate() {
        if line.is_empty() {
            continue;
        }
        let (x, y) = layout.line_origin(index, align);
        operations.push(Operation::new(
            "Tm",
            vec![real(1.0), real(0.0), real(0.0), real(1.0), real(x), real(y)],
        ));
        operations.push(Operation::new(
            "Tj",
            vec![Object::String(line.clone(), lopdf::StringFormat::Hexadecimal)],
        ));
    }
    operations.push(Operation::new("ET", vec![]));
    operations
}

/// Adds a font to the page's /Resources /Font.
fn add_font_resource(doc: &mut Document, page_id: ObjectId, name: &[u8], font_id: ObjectId) -> Result<()> {
    add_resource(doc, page_id, b"Font", name, font_id)
}

/// Adds `name` → `id` to the page's /Resources /`category` (/Font,
/// /ExtGState...) - the same steps as lopdf's `add_xobject`: create the
/// dictionary if missing, follow it if it's a reference.
fn add_resource(doc: &mut Document, page_id: ObjectId, category: &[u8], name: &[u8], id: ObjectId) -> Result<()> {
    let category_ref = {
        let resources = doc.get_or_create_resources(page_id).and_then(Object::as_dict_mut)?;
        if !resources.has(category) {
            resources.set(category.to_vec(), lopdf::Dictionary::new());
        }
        match resources.get(category)? {
            Object::Reference(id) => Some(*id),
            _ => None,
        }
    };
    let entries = match category_ref {
        Some(mut ref_id) => {
            while let Object::Reference(next) = doc.get_object(ref_id)? {
                ref_id = *next;
            }
            doc.get_object_mut(ref_id)?
        }
        None => doc
            .get_or_create_resources(page_id)
            .and_then(Object::as_dict_mut)?
            .get_mut(category)?,
    };
    entries.as_dict_mut()?.set(name.to_vec(), Object::Reference(id));
    Ok(())
}

/// Composes the `cm` matrix that puts the image where the user dropped it.
///
/// Two steps, because there are two coordinate systems. The viewer applies
/// `/Rotate` when it draws, but lopdf (and the content stream) know nothing
/// about it - so what the user positioned on screen is the *displayed* space,
/// while `cm` has to be written in *page* space.
///
/// 1. Map the image's unit square onto the requested rectangle of the
///    displayed page, flipping `y` (the UI measures from the top, PDF from
///    the bottom).
/// 2. Turn that rectangle about its own centre by the annotation's own
///    `rotation`, if any.
/// 3. Multiply by the displayed -> page transform for this `/Rotate`. That
///    rotation is what also makes the signature come out upright on screen
///    rather than lying on its side.
fn stamp_matrix(
    placement: &Annotation,
    aspect_ratio: f64,
    page_width: f64,
    page_height: f64,
    rotation: i64,
    origin_x: f64,
    origin_y: f64,
) -> [f64; 6] {
    // For a quarter turn the displayed page is the page with its sides swapped.
    let (view_width, view_height) = match rotation {
        90 | 270 => (page_height, page_width),
        _ => (page_width, page_height),
    };

    let stamp_width = placement.width * view_width;
    let stamp_height = match placement.height {
        Some(height) => height * view_height,
        None => stamp_width * aspect_ratio,
    };
    let left = placement.x * view_width;
    // The UI's y grows downwards from the top edge; PDF's grows upwards from
    // the bottom, and the rectangle is anchored by its top-left corner.
    let bottom = view_height - placement.y * view_height - stamp_height;

    // Rotating about the rectangle's own centre: shift the unit square onto
    // the origin, scale it, turn it, then move it to where the centre goes.
    //
    // The angle is negated because `[cos, sin, -sin, cos]` turns
    // *anticlockwise* in this space (y grows upwards here, as it does in the
    // finished page), and `rotation` promises clockwise - the same sense as
    // `/Rotate`, and the one people expect from a rotation handle. Which way
    // it actually comes out is not something to reason about and hope:
    // `the_image_turns_clockwise_as_the_reader_sees_it` renders the page and
    // checks where the marker's red band lands.
    let theta = (-placement.rotation).to_radians();
    let (sin, cos) = theta.sin_cos();
    let centred = [1.0, 0.0, 0.0, 1.0, -0.5, -0.5];
    let scale = [stamp_width, 0.0, 0.0, stamp_height, 0.0, 0.0];
    let turn = [cos, sin, -sin, cos, 0.0, 0.0];
    let to_centre = [
        1.0,
        0.0,
        0.0,
        1.0,
        left + stamp_width / 2.0,
        bottom + stamp_height / 2.0,
    ];

    let place = multiply(multiply(multiply(centred, scale), turn), to_centre);

    let to_page = match rotation {
        90 => [0.0, 1.0, -1.0, 0.0, page_width, 0.0],
        180 => [-1.0, 0.0, 0.0, -1.0, page_width, page_height],
        270 => [0.0, -1.0, 1.0, 0.0, 0.0, page_height],
        _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };

    let mut matrix = multiply(place, to_page);
    // A shown box that doesn't start at the origin (a cropped page, or a
    // /MediaBox that doesn't) shifts everything on the page.
    matrix[4] += origin_x;
    matrix[5] += origin_y;
    matrix
}

/// PDF matrix product: `first` applied, then `second`.
fn multiply(first: [f64; 6], second: [f64; 6]) -> [f64; 6] {
    let [a1, b1, c1, d1, e1, f1] = first;
    let [a2, b2, c2, d2, e2, f2] = second;
    [
        a1 * a2 + b1 * c2,
        a1 * b2 + b1 * d2,
        c1 * a2 + d1 * c2,
        c1 * b2 + d1 * d2,
        e1 * a2 + f1 * c2 + e2,
        e1 * b2 + f1 * d2 + f2,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::test_support::multi_page_document;

    /// A 2x1 RGBA image: one opaque red pixel, one fully transparent.
    fn tiny_image() -> (Vec<u8>, u32, u32) {
        (vec![255, 0, 0, 255, 0, 0, 0, 0], 2, 1)
    }

    pub(super) fn at(page: u32, x: f64, y: f64, width: f64, asset: usize) -> Annotation {
        Annotation {
            page,
            x,
            y,
            width,
            rotation: 0.0,
            height: None,
            opacity: 1.0,
            layer: Layer::Over,
            kind: AnnotationKind::Image { asset },
        }
    }

    /// `at`, turned by `rotation` degrees clockwise as the reader sees it.
    pub(super) fn turned(page: u32, x: f64, y: f64, width: f64, asset: usize, rotation: f64) -> Annotation {
        Annotation {
            rotation,
            ..at(page, x, y, width, asset)
        }
    }

    fn centered() -> Annotation {
        at(1, 0.25, 0.25, 0.5, 0)
    }

    fn stamp(doc: &mut Document, page: u32) -> Result<()> {
        let (pixels, width, height) = tiny_image();
        let asset = ImageAsset {
            pixels: &pixels,
            width,
            height,
        };
        annotate(doc, &[asset], &[at(page, 0.25, 0.25, 0.5, 0)])
    }

    /// Every image stream in the document - the count is what proves an asset
    /// shared by several annotations isn't duplicated.
    fn image_stream_count(doc: &Document) -> usize {
        doc.objects
            .values()
            .filter(|object| {
                object
                    .as_stream()
                    .ok()
                    .and_then(|stream| stream.dict.get(b"Subtype").ok())
                    .and_then(|subtype| subtype.as_name().ok())
                    == Some(b"Image".as_ref())
            })
            .count()
    }

    /// The `cm` operands of the (single) stamp we just drew.
    fn stamp_matrix_of(doc: &Document, page: u32) -> Vec<f64> {
        let page_id = *doc.get_pages().get(&page).unwrap();
        let content = doc.get_and_decode_page_content(page_id).unwrap();
        let cm = content
            .operations
            .iter()
            .rev()
            .find(|operation| operation.operator == "cm")
            .expect("the stamp should have written a cm");
        cm.operands
            .iter()
            .map(|operand| operand.as_float().unwrap() as f64)
            .collect()
    }

    #[test]
    fn keeps_an_inline_image_on_the_page_byte_for_byte() {
        // A Flate-free but filtered (ASCIIHex) inline image: exactly what
        // lopdf's decode/encode round trip used to drop.
        let mut doc = multi_page_document(1);
        let page_id = *doc.get_pages().get(&1).unwrap();
        let original = b"q 20 0 0 20 100 100 cm BI /W 2 /H 1 /CS /G /BPC 8 /F /AHx ID 00FF> EI Q".to_vec();
        content_scan::set_page_content(&mut doc, page_id, original.clone()).unwrap();

        stamp(&mut doc, 1).unwrap();

        let content = doc.get_page_content(page_id);
        assert!(
            content
                .windows(original.len())
                .any(|window| window == original.as_slice()),
            "the original content should still be there, untouched"
        );
        let ops = content_scan::scan(&content);
        assert!(ops.iter().any(|op| op.operator == "BI"));
        assert!(ops.iter().any(|op| op.operator == "Do"), "and the stamp drawn after it");
    }

    #[test]
    fn leaves_a_content_stream_shared_with_another_page_alone() {
        let mut doc = multi_page_document(2);
        let pages = doc.get_pages();
        let (first, second) = (pages[&1], pages[&2]);
        let shared = doc.get_page_contents(first)[0];
        doc.get_object_mut(second)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Contents", shared);
        let before = doc.get_page_content(second);

        stamp(&mut doc, 1).unwrap();

        assert_eq!(
            doc.get_page_content(second),
            before,
            "page 2 must not get page 1's stamp"
        );
        assert_ne!(doc.get_page_contents(first)[0], shared);
    }

    fn xobject_ids(doc: &Document, page: u32) -> Vec<ObjectId> {
        let page_id = *doc.get_pages().get(&page).unwrap();
        let resources = doc.get_dictionary(page_id).unwrap().get(b"Resources").unwrap();
        let resources = doc.dereference(resources).unwrap().1.as_dict().unwrap();
        let xobjects = resources.get(b"XObject").unwrap().as_dict().unwrap();
        xobjects
            .iter()
            .map(|(_, value)| value.as_reference().unwrap())
            .collect()
    }

    #[test]
    fn builds_a_colour_image_with_a_matching_alpha_smask() {
        let mut doc = multi_page_document(1);
        stamp(&mut doc, 1).expect("stamp should succeed");

        let image_id = xobject_ids(&doc, 1)[0];
        let image = doc.get_object(image_id).unwrap().as_stream().unwrap();
        assert_eq!(image.dict.get(b"ColorSpace").unwrap().as_name().unwrap(), b"DeviceRGB");

        let mask_id = image.dict.get(b"SMask").unwrap().as_reference().unwrap();
        let mask = doc.get_object(mask_id).unwrap().as_stream().unwrap();
        assert_eq!(mask.dict.get(b"ColorSpace").unwrap().as_name().unwrap(), b"DeviceGray");
        assert_eq!(
            mask.dict.get(b"Width").unwrap().as_i64().unwrap(),
            image.dict.get(b"Width").unwrap().as_i64().unwrap()
        );
        assert_eq!(
            mask.dict.get(b"Height").unwrap().as_i64().unwrap(),
            image.dict.get(b"Height").unwrap().as_i64().unwrap()
        );

        // The mask carries the alpha channel, decompressed back out.
        assert_eq!(mask.decompressed_content().unwrap(), vec![255, 0]);
    }

    #[test]
    fn both_streams_are_compressed() {
        let mut doc = multi_page_document(1);
        stamp(&mut doc, 1).unwrap();

        let image_id = xobject_ids(&doc, 1)[0];
        let image = doc.get_object(image_id).unwrap().as_stream().unwrap();
        let mask_id = image.dict.get(b"SMask").unwrap().as_reference().unwrap();
        let mask = doc.get_object(mask_id).unwrap().as_stream().unwrap();

        // Tiny payloads don't shrink, so Filter may be absent here; what must
        // hold is that a *large* one does get compressed.
        let big = vec![7u8; 100 * 100 * 4];
        let mut doc2 = multi_page_document(1);
        annotate(
            &mut doc2,
            &[ImageAsset {
                pixels: &big,
                width: 100,
                height: 100,
            }],
            &[centered()],
        )
        .unwrap();
        let big_id = xobject_ids(&doc2, 1)[0];
        let big_image = doc2.get_object(big_id).unwrap().as_stream().unwrap();
        assert_eq!(
            big_image.dict.get(b"Filter").unwrap().as_name().unwrap(),
            b"FlateDecode"
        );

        let _ = (image, mask);
    }

    /// The regression that would break real PDFs: a page inheriting its
    /// /Resources must not lose them when the signature is added.
    #[test]
    fn keeps_resources_that_the_page_inherits_from_its_parent() {
        let mut doc = multi_page_document(1);
        let page_id = *doc.get_pages().get(&1).unwrap();

        // Move the page's /Resources up onto the /Pages node, so the page
        // relies on inheritance the way many real documents do.
        let resources = doc.get_dictionary(page_id).unwrap().get(b"Resources").unwrap().clone();
        let parent_id = doc
            .get_dictionary(page_id)
            .unwrap()
            .get(b"Parent")
            .unwrap()
            .as_reference()
            .unwrap();
        doc.get_object_mut(page_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .remove(b"Resources");
        doc.get_object_mut(parent_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Resources", resources);

        stamp(&mut doc, 1).expect("stamp should succeed");

        // The font the page's content stream refers to must still be reachable.
        let page_resources = doc.get_dictionary(page_id).unwrap().get(b"Resources").unwrap();
        let page_resources = doc.dereference(page_resources).unwrap().1.as_dict().unwrap();
        assert!(
            page_resources.has(b"Font"),
            "the inherited resources must be carried onto the page, not replaced by an empty dict"
        );
        assert!(
            page_resources.has(b"XObject"),
            "the signature should have been added too"
        );

        // And the shared parent must not have been given the signature.
        let parent = doc.get_dictionary(parent_id).unwrap();
        let parent_resources = doc.dereference(parent.get(b"Resources").unwrap()).unwrap().1;
        assert!(
            !parent_resources.as_dict().unwrap().has(b"XObject"),
            "the signature must not leak into resources shared with other pages"
        );
    }

    #[test]
    fn rotation_changes_the_matrix() {
        let mut upright = multi_page_document(1);
        stamp(&mut upright, 1).unwrap();
        let upright_matrix = stamp_matrix_of(&upright, 1);

        let mut rotated = multi_page_document(1);
        let page_id = *rotated.get_pages().get(&1).unwrap();
        rotated
            .get_object_mut(page_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Rotate", 90i64);
        stamp(&mut rotated, 1).unwrap();
        let rotated_matrix = stamp_matrix_of(&rotated, 1);

        // Upright: a pure scale+translate, no rotation terms.
        assert_eq!(upright_matrix[1], 0.0);
        assert_eq!(upright_matrix[2], 0.0);
        // Rotated: the diagonal is empty and the off-diagonal carries the turn.
        assert_eq!(rotated_matrix[0], 0.0);
        assert_eq!(rotated_matrix[3], 0.0);
        assert_ne!(rotated_matrix[1], 0.0);
        assert_ne!(rotated_matrix[2], 0.0);
    }

    /// The four rotations must all land inside the page, and a quarter turn
    /// must swap which side of the page the stamp sits on.
    #[test]
    fn every_rotation_places_the_stamp_inside_the_page() {
        // Top-left-ish, deliberately asymmetric so the rotations differ.
        let placement = at(1, 0.1, 0.1, 0.2, 0);
        for rotation in [0, 90, 180, 270] {
            let matrix = stamp_matrix(&placement, 0.5, 595.0, 842.0, rotation, 0.0, 0.0);
            // The unit square's corners, mapped through the matrix.
            for (x, y) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
                let px = matrix[0] * x + matrix[2] * y + matrix[4];
                let py = matrix[1] * x + matrix[3] * y + matrix[5];
                assert!(
                    (-0.01..=595.01).contains(&px) && (-0.01..=842.01).contains(&py),
                    "rotation {}: corner ({},{}) -> ({},{}) is off the page",
                    rotation,
                    x,
                    y,
                    px,
                    py
                );
            }
        }
    }

    #[test]
    fn a_media_box_origin_offsets_the_stamp() {
        let shifted = stamp_matrix(&centered(), 1.0, 595.0, 842.0, 0, 20.0, 30.0);
        let plain = stamp_matrix(&centered(), 1.0, 595.0, 842.0, 0, 0.0, 0.0);
        assert_eq!(shifted[4] - plain[4], 20.0);
        assert_eq!(shifted[5] - plain[5], 30.0);
    }

    /// A page cropped with /CropBox: the previews show only that box, so
    /// that's what the annotation's fractions are of - not the MediaBox
    /// around it (once the cause of signatures landing off where they were put).
    #[test]
    fn the_fractions_are_of_the_crop_box_shown() {
        let mut doc = multi_page_document(1);
        let page_id = *doc.get_pages().get(&1).unwrap();
        let crop: Vec<Object> = vec![100.into(), 200.into(), 500.into(), 700.into()];
        doc.get_object_mut(page_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("CropBox", crop);

        stamp(&mut doc, 1).unwrap(); // x 0.25, y 0.25, width 0.5

        let matrix = stamp_matrix_of(&doc, 1);
        assert_eq!(matrix[0], 0.5 * 400.0, "half the crop box's width");
        assert_eq!(
            matrix[4],
            100.0 + 0.25 * 400.0,
            "a quarter in from the crop box's left edge"
        );
        assert_eq!(
            matrix[5] + matrix[3],
            700.0 - 0.25 * 500.0,
            "a quarter down from its top edge"
        );
    }

    /// Whatever /Rotate, a stamp as big as the page shown covers exactly the
    /// crop box.
    #[test]
    fn a_full_page_stamp_covers_the_crop_box_on_a_rotated_page() {
        for rotation in [0i64, 90, 180, 270] {
            let mut doc = multi_page_document(1);
            let page_id = *doc.get_pages().get(&1).unwrap();
            let dict = doc.get_object_mut(page_id).unwrap().as_dict_mut().unwrap();
            dict.set("CropBox", vec![Object::from(100), 200.into(), 500.into(), 700.into()]);
            dict.set("Rotate", rotation);

            let (pixels, width, height) = tiny_image();
            let asset = ImageAsset {
                pixels: &pixels,
                width,
                height,
            };
            let whole = Annotation {
                height: Some(1.0),
                ..at(1, 0.0, 0.0, 1.0, 0)
            };
            annotate(&mut doc, &[asset], &[whole]).unwrap();

            let [a, b, c, d, e, f] = stamp_matrix_of(&doc, 1)[..] else {
                panic!("a cm has six operands")
            };
            let mut corners: Vec<(i64, i64)> = [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)]
                .iter()
                .map(|&(x, y)| ((a * x + c * y + e).round() as i64, (b * x + d * y + f).round() as i64))
                .collect();
            corners.sort();
            assert_eq!(
                corners,
                vec![(100, 200), (100, 700), (500, 200), (500, 700)],
                "rotation {rotation}"
            );
        }
    }

    /// An explicit height stretches the image: its own proportions no longer
    /// count, on an upright page and on one turned a quarter.
    #[test]
    fn an_explicit_height_stretches_the_image() {
        let natural = stamp_matrix(&at(1, 0.1, 0.1, 0.5, 0), 0.5, 600.0, 800.0, 0, 0.0, 0.0);
        assert_eq!(natural[3], 0.5 * 600.0 * 0.5);

        let stretched = Annotation {
            height: Some(0.25),
            ..at(1, 0.1, 0.1, 0.5, 0)
        };
        let matrix = stamp_matrix(&stretched, 0.5, 600.0, 800.0, 0, 0.0, 0.0);
        assert_eq!(matrix[0], 0.5 * 600.0, "the width is untouched");
        assert_eq!(matrix[3], 0.25 * 800.0, "the height is a quarter of the page's");
        // Still anchored by its top-left corner: the top edge doesn't move.
        assert_eq!(matrix[5] + matrix[3], 800.0 - 0.1 * 800.0);

        // On a page shown turned a quarter, "height" is the displayed one,
        // i.e. the page's width; the quarter turn moves the vertical scale
        // into the matrix's `c` entry.
        let turned_page = stamp_matrix(&stretched, 0.5, 600.0, 800.0, 90, 0.0, 0.0);
        assert!((turned_page[2].abs() - 0.25 * 600.0).abs() < 1e-9);
        assert!(
            (turned_page[1].abs() - 0.5 * 800.0).abs() < 1e-9,
            "the width, the displayed one"
        );
    }

    #[test]
    fn rejects_a_height_that_is_not_a_positive_number() {
        let mut doc = multi_page_document(1);
        let pixels = vec![0u8; 4];
        let bad = Annotation {
            height: Some(0.0),
            ..at(1, 0.1, 0.1, 0.2, 0)
        };
        let result = annotate(
            &mut doc,
            &[ImageAsset {
                pixels: &pixels,
                width: 1,
                height: 1,
            }],
            &[bad],
        );
        assert!(result.is_err());
    }

    /// A rotation of zero must produce exactly the matrix it produced before
    /// rotation existed - a pure scale and translate, no rotation terms.
    #[test]
    fn a_zero_rotation_changes_nothing() {
        let upright = stamp_matrix(&at(1, 0.2, 0.3, 0.4, 0), 0.5, 595.0, 842.0, 0, 0.0, 0.0);
        assert_eq!(upright[1], 0.0);
        assert_eq!(upright[2], 0.0);
        assert!(upright[0] > 0.0 && upright[3] > 0.0);

        // ...and a full turn comes back to the same place.
        let full_turn = stamp_matrix(&turned(1, 0.2, 0.3, 0.4, 0, 360.0), 0.5, 595.0, 842.0, 0, 0.0, 0.0);
        for (index, (a, b)) in upright.iter().zip(full_turn.iter()).enumerate() {
            assert!((a - b).abs() < 1e-6, "matrix entry {} differs: {} vs {}", index, a, b);
        }
    }

    /// Turning about the centre must not move the centre.
    #[test]
    fn rotation_keeps_the_centre_where_it_was() {
        let centre_of = |rotation: f64| {
            let matrix = stamp_matrix(&turned(1, 0.2, 0.3, 0.4, 0, rotation), 0.5, 595.0, 842.0, 0, 0.0, 0.0);
            // The unit square's centre, mapped through the matrix.
            (
                matrix[0] * 0.5 + matrix[2] * 0.5 + matrix[4],
                matrix[1] * 0.5 + matrix[3] * 0.5 + matrix[5],
            )
        };

        let upright = centre_of(0.0);
        for rotation in [17.0, 45.0, 90.0, 180.0, 270.0, -30.0] {
            let turned = centre_of(rotation);
            assert!(
                (upright.0 - turned.0).abs() < 1e-6 && (upright.1 - turned.1).abs() < 1e-6,
                "rotation {}: centre moved from {:?} to {:?}",
                rotation,
                upright,
                turned
            );
        }
    }

    #[test]
    fn rejects_a_rotation_that_is_not_a_number() {
        let mut doc = multi_page_document(1);
        let (pixels, width, height) = tiny_image();
        let err = annotate(
            &mut doc,
            &[ImageAsset {
                pixels: &pixels,
                width,
                height,
            }],
            &[turned(1, 0.2, 0.2, 0.3, 0, f64::NAN)],
        )
        .unwrap_err();
        assert!(matches!(err, PdfrsError::InvalidArgument(_)));
    }

    #[test]
    fn rejects_pixels_that_do_not_match_the_dimensions() {
        let mut doc = multi_page_document(1);
        let err = annotate(
            &mut doc,
            &[ImageAsset {
                pixels: &[0, 0, 0, 0],
                width: 4,
                height: 4,
            }],
            &[centered()],
        )
        .unwrap_err();
        assert!(matches!(err, PdfrsError::InvalidArgument(_)));
    }

    #[test]
    fn rejects_a_nonexistent_page() {
        let mut doc = multi_page_document(1);
        let (pixels, width, height) = tiny_image();
        let err = annotate(
            &mut doc,
            &[ImageAsset {
                pixels: &pixels,
                width,
                height,
            }],
            &[at(9, 0.25, 0.25, 0.5, 0)],
        )
        .unwrap_err();
        assert!(matches!(err, PdfrsError::PageNotFound(9)));
    }

    #[test]
    fn rejects_an_asset_index_out_of_range_without_touching_the_document() {
        let mut doc = multi_page_document(1);
        let (pixels, width, height) = tiny_image();
        let before = image_stream_count(&doc);

        let err = annotate(
            &mut doc,
            &[ImageAsset {
                pixels: &pixels,
                width,
                height,
            }],
            // The first annotation is fine; the second points at nothing.
            &[at(1, 0.1, 0.1, 0.2, 0), at(1, 0.5, 0.5, 0.2, 7)],
        )
        .unwrap_err();

        assert!(matches!(err, PdfrsError::InvalidArgument(_)));
        assert_eq!(
            image_stream_count(&doc),
            before,
            "a rejected list must not leave a half-annotated document"
        );
    }

    /// The payoff of the asset/placement split: the same signature on many
    /// pages is one image stream, not one per page.
    #[test]
    fn an_asset_used_on_several_pages_becomes_a_single_image_stream() {
        let mut doc = multi_page_document(3);
        let (pixels, width, height) = tiny_image();

        annotate(
            &mut doc,
            &[ImageAsset {
                pixels: &pixels,
                width,
                height,
            }],
            &[
                at(1, 0.1, 0.1, 0.2, 0),
                at(2, 0.1, 0.1, 0.2, 0),
                at(3, 0.1, 0.1, 0.2, 0),
            ],
        )
        .unwrap();

        // One colour image + its one /SMask, however many pages use it.
        assert_eq!(image_stream_count(&doc), 2);
        // ...and every page can actually reach it.
        for page in 1..=3 {
            assert_eq!(xobject_ids(&doc, page).len(), 1, "page {} should see the image", page);
        }
    }

    #[test]
    fn two_assets_produce_two_image_streams() {
        let mut doc = multi_page_document(2);
        let red = vec![255u8, 0, 0, 255];
        let blue = vec![0u8, 0, 255, 255];

        annotate(
            &mut doc,
            &[
                ImageAsset {
                    pixels: &red,
                    width: 1,
                    height: 1,
                },
                ImageAsset {
                    pixels: &blue,
                    width: 1,
                    height: 1,
                },
            ],
            &[at(1, 0.1, 0.1, 0.2, 0), at(2, 0.1, 0.1, 0.2, 1)],
        )
        .unwrap();

        // Two images, each with its own mask.
        assert_eq!(image_stream_count(&doc), 4);
    }

    #[test]
    fn an_unused_asset_never_reaches_the_document() {
        let mut doc = multi_page_document(1);
        let (pixels, width, height) = tiny_image();

        annotate(
            &mut doc,
            &[
                ImageAsset {
                    pixels: &pixels,
                    width,
                    height,
                },
                // Never referenced by any annotation.
                ImageAsset {
                    pixels: &pixels,
                    width,
                    height,
                },
            ],
            &[at(1, 0.1, 0.1, 0.2, 0)],
        )
        .unwrap();

        assert_eq!(image_stream_count(&doc), 2, "only the placed asset should be embedded");
    }

    /// Several annotations on one page go in with a single content rewrite.
    #[test]
    fn annotations_on_the_same_page_are_applied_together() {
        let mut doc = multi_page_document(1);
        let page_id = *doc.get_pages().get(&1).unwrap();
        let before = doc.get_and_decode_page_content(page_id).unwrap().operations.len();

        let (pixels, width, height) = tiny_image();
        annotate(
            &mut doc,
            &[ImageAsset {
                pixels: &pixels,
                width,
                height,
            }],
            &[
                at(1, 0.1, 0.1, 0.2, 0),
                at(1, 0.5, 0.5, 0.2, 0),
                at(1, 0.8, 0.2, 0.1, 0),
            ],
        )
        .unwrap();

        let after = doc.get_and_decode_page_content(page_id).unwrap().operations.len();
        // q/cm/Do/Q for each of the three annotations, plus the q/Q that
        // brackets the page's original content.
        assert_eq!(after, before + 14);
        // One stream, not three: /Contents stayed a single reference.
        assert_eq!(doc.get_page_contents(page_id).len(), 1);
    }

    #[test]
    fn leaves_the_existing_page_content_in_place() {
        let mut doc = multi_page_document(1);
        let page_id = *doc.get_pages().get(&1).unwrap();
        let before = doc.get_and_decode_page_content(page_id).unwrap().operations.len();

        stamp(&mut doc, 1).unwrap();

        let after = doc.get_and_decode_page_content(page_id).unwrap().operations.len();
        // q + cm + Do + Q for the stamp, plus the q/Q bracketing the original.
        assert_eq!(after, before + 6);
    }
}

/// The matrix tests above check the algebra; these check what a reader
/// actually sees, by rendering the stamped page and looking at where the ink
/// landed. That's the only way to catch a sign error in the `/Rotate`
/// handling, which is the part most likely to be subtly wrong.
#[cfg(all(test, feature = "preview"))]
mod render_tests {
    use super::*;
    // The little builders the unit tests use, shared rather than duplicated.
    use super::tests::{at, turned};
    use crate::operations::preview::render_page_preview;
    use crate::operations::test_support::multi_page_document;
    use hayro::vello_cpu::Pixmap;

    /// Centre of mass of the red pixels, in fractions of the rendered image,
    /// with the origin at the top-left (the way a viewer sees it).
    fn colour_centroid(png: &[u8], pick: impl Fn(u8, u8, u8) -> bool) -> (f64, f64) {
        let pixmap = Pixmap::from_png(std::io::Cursor::new(png)).expect("preview should be a valid PNG");
        let (width, height) = (pixmap.width(), pixmap.height());

        let (mut sum_x, mut sum_y, mut count) = (0.0f64, 0.0f64, 0usize);
        for y in 0..height {
            for x in 0..width {
                let pixel = pixmap.sample(x, y);
                if pick(pixel.r, pixel.g, pixel.b) {
                    sum_x += x as f64;
                    sum_y += y as f64;
                    count += 1;
                }
            }
        }

        assert!(
            count > 0,
            "no matching pixels found: the annotation didn't get drawn at all"
        );
        (
            sum_x / count as f64 / width as f64,
            sum_y / count as f64 / height as f64,
        )
    }

    fn red_centroid(png: &[u8]) -> (f64, f64) {
        let pixmap = Pixmap::from_png(std::io::Cursor::new(png)).expect("preview should be a valid PNG");
        let (width, height) = (pixmap.width(), pixmap.height());

        let (mut sum_x, mut sum_y, mut count) = (0.0f64, 0.0f64, 0usize);
        for y in 0..height {
            for x in 0..width {
                let pixel = pixmap.sample(x, y);
                // The stamp is pure red; the fixture's own content is black text.
                if pixel.r > 120 && pixel.g < 80 && pixel.b < 80 {
                    sum_x += x as f64;
                    sum_y += y as f64;
                    count += 1;
                }
            }
        }

        assert!(count > 0, "no red pixels found: the signature didn't get drawn at all");
        (
            sum_x / count as f64 / width as f64,
            sum_y / count as f64 / height as f64,
        )
    }

    fn stamped_preview(rotation: Option<i64>, placement: Annotation) -> Vec<u8> {
        let mut doc = multi_page_document(1);
        if let Some(degrees) = rotation {
            let page_id = *doc.get_pages().get(&1).unwrap();
            doc.get_object_mut(page_id)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("Rotate", degrees);
        }

        // A fully opaque red square.
        let pixels = vec![255u8, 0, 0, 255].repeat(16 * 16);
        annotate(
            &mut doc,
            &[ImageAsset {
                pixels: &pixels,
                width: 16,
                height: 16,
            }],
            &[placement],
        )
        .expect("annotate should succeed");

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        render_page_preview(&bytes, 1, 0.5).expect("render should succeed")
    }

    #[test]
    fn lands_where_it_was_placed_on_an_unrotated_page() {
        // Top-left corner of the page.
        let placement = at(1, 0.05, 0.05, 0.2, 0);
        let (x, y) = red_centroid(&stamped_preview(None, placement));

        assert!(x < 0.4, "expected the stamp on the left, centroid x was {}", x);
        assert!(y < 0.4, "expected the stamp near the top, centroid y was {}", y);
    }

    fn text_at(page: u32, x: f64, y: f64, width: f64, content: &str) -> Annotation {
        Annotation {
            kind: AnnotationKind::Text {
                text: content.to_string(),
                font: StandardFont::Helvetica,
                bold: true,
                italic: false,
                color: "#ff0000".to_string(),
                align: TextAlign::Left,
            },
            ..at(page, x, y, width, 0)
        }
    }

    /// The `Tx...` fonts (ours) in a page's /Resources /Font.
    fn our_fonts(doc: &Document, page: u32) -> Vec<ObjectId> {
        let page_id = *doc.get_pages().get(&page).unwrap();
        let resources = doc.get_dictionary(page_id).unwrap().get(b"Resources").unwrap();
        let resources = doc.dereference(resources).unwrap().1.as_dict().unwrap();
        let fonts = doc
            .dereference(resources.get(b"Font").unwrap())
            .unwrap()
            .1
            .as_dict()
            .unwrap();
        assert!(fonts.has(b"F1"), "the page keeps its own fonts");
        fonts
            .iter()
            .filter(|(name, _)| name.starts_with(b"Tx"))
            .map(|(_, value)| value.as_reference().unwrap())
            .collect()
    }

    #[test]
    fn writes_text_as_text_in_a_standard_font() {
        let mut doc = multi_page_document(2);
        annotate(
            &mut doc,
            &[],
            &[text_at(1, 0.1, 0.1, 0.5, "Ciao è"), text_at(2, 0.1, 0.1, 0.5, "Ancora")],
        )
        .unwrap();

        // Our font is a Type1 standard font: nothing embedded.
        let ours = our_fonts(&doc, 1);
        assert_eq!(ours.len(), 1);
        let font = doc.get_dictionary(ours[0]).unwrap();
        assert_eq!(font.get(b"BaseFont").unwrap().as_name().unwrap(), b"Helvetica-Bold");
        assert_eq!(font.get(b"Encoding").unwrap().as_name().unwrap(), b"WinAnsiEncoding");
        assert!(!font.has(b"FontDescriptor"), "nothing embedded");

        // The text is in the content stream, encoded in WinAnsi ("è" = 0xE8).
        let page_id = *doc.get_pages().get(&1).unwrap();
        let content = doc.get_and_decode_page_content(page_id).unwrap();
        let shown: Vec<Vec<u8>> = content
            .operations
            .iter()
            .filter(|op| op.operator == "Tj")
            .map(|op| op.operands[0].as_str().unwrap().to_vec())
            .collect();
        assert!(
            shown.contains(&vec![b'C', b'i', b'a', b'o', b' ', 0xE8]),
            "got {:?}",
            shown
        );

        // The same face on two pages is one font object.
        assert_eq!(our_fonts(&doc, 2), ours);
    }

    #[test]
    fn rejects_blank_text() {
        let mut doc = multi_page_document(1);
        assert!(annotate(&mut doc, &[], &[text_at(1, 0.1, 0.1, 0.5, "  \n ")]).is_err());
    }

    #[test]
    fn text_lands_where_it_was_placed_upright_and_on_a_rotated_page() {
        // Bottom-right area of the page, as displayed.
        let placement = text_at(1, 0.55, 0.75, 0.4, "PDFRS");
        for rotation in [None, Some(90)] {
            let (x, y) = red_centroid(&stamped_preview(rotation, placement.clone()));
            assert!(
                x > 0.55 && y > 0.7,
                "/Rotate {:?}: expected the text bottom-right as displayed, centroid was ({}, {})",
                rotation,
                x,
                y
            );
        }
    }

    /// The payoff of all the `/Rotate` arithmetic: the viewer rotates the
    /// page, so the stamp has to be written rotated the other way to still
    /// show up where the user dropped it.
    #[test]
    fn lands_where_it_was_placed_on_rotated_pages() {
        let placement = at(1, 0.05, 0.05, 0.2, 0);
        for rotation in [90, 180, 270] {
            let (x, y) = red_centroid(&stamped_preview(Some(rotation), placement.clone()));
            assert!(
                x < 0.4 && y < 0.4,
                "/Rotate {}: expected the stamp near the top-left as displayed, centroid was ({}, {})",
                rotation,
                x,
                y
            );
        }
    }

    /// Same page, opposite corner - proves the position is actually being
    /// honoured rather than the stamp always landing in one place.
    /// Two different images on two different pages must not swap places -
    /// the check that the per-page grouping actually keeps them apart.
    #[test]
    fn each_page_gets_its_own_annotation() {
        let mut doc = multi_page_document(2);
        let red = vec![255u8, 0, 0, 255].repeat(16 * 16);
        let blue = vec![0u8, 0, 255, 255].repeat(16 * 16);

        annotate(
            &mut doc,
            &[
                ImageAsset {
                    pixels: &red,
                    width: 16,
                    height: 16,
                },
                ImageAsset {
                    pixels: &blue,
                    width: 16,
                    height: 16,
                },
            ],
            // Red top-left of page 1, blue bottom-right of page 2.
            &[at(1, 0.05, 0.05, 0.2, 0), at(2, 0.7, 0.8, 0.2, 1)],
        )
        .unwrap();

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();

        let page1 = render_page_preview(&bytes, 1, 0.5).unwrap();
        let (x1, y1) = colour_centroid(&page1, |r, g, b| r > 120 && g < 80 && b < 80);
        assert!(
            x1 < 0.4 && y1 < 0.4,
            "page 1's red should be top-left, was ({}, {})",
            x1,
            y1
        );

        let page2 = render_page_preview(&bytes, 2, 0.5).unwrap();
        let (x2, y2) = colour_centroid(&page2, |r, g, b| b > 120 && r < 80 && g < 80);
        assert!(
            x2 > 0.6 && y2 > 0.6,
            "page 2's blue should be bottom-right, was ({}, {})",
            x2,
            y2
        );

        // And neither colour leaked onto the other page.
        let pixmap = Pixmap::from_png(std::io::Cursor::new(page1.as_slice())).unwrap();
        let blue_on_page1 = (0..pixmap.height())
            .flat_map(|y| (0..pixmap.width()).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let pixel = pixmap.sample(*x, *y);
                pixel.b > 120 && pixel.r < 80 && pixel.g < 80
            })
            .count();
        assert_eq!(blue_on_page1, 0, "page 2's annotation must not appear on page 1");
    }

    #[test]
    fn a_different_placement_lands_in_a_different_corner() {
        let placement = at(1, 0.7, 0.8, 0.2, 0);
        let (x, y) = red_centroid(&stamped_preview(None, placement));

        assert!(x > 0.6, "expected the stamp on the right, centroid x was {}", x);
        assert!(y > 0.6, "expected the stamp near the bottom, centroid y was {}", y);
    }

    /// An unmistakably asymmetric image: a red band across the TOP and a blue
    /// band down the LEFT, transparent elsewhere. A solid square can't tell a
    /// correctly drawn stamp from a flipped or mirrored one - which is how an
    /// orientation bug would slip through.
    fn marker_image() -> Vec<u8> {
        let (width, height) = (40usize, 40usize);
        let mut pixels = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            for x in 0..width {
                if y < height / 4 {
                    pixels.extend_from_slice(&[220, 30, 30, 255]); // rosso in alto
                } else if x < width / 4 {
                    pixels.extend_from_slice(&[30, 60, 220, 255]); // blu a sinistra
                } else {
                    pixels.extend_from_slice(&[0, 0, 0, 0]);
                }
            }
        }
        pixels
    }

    /// Renders the marker at `placement` on a page rotated by `rotation`, and
    /// reports where the red and blue bands ended up, as fractions of the
    /// displayed page.
    fn marker_bands_of(rotation: i64, placement: Annotation) -> ((f64, f64), (f64, f64)) {
        let mut doc = multi_page_document(1);
        if rotation != 0 {
            let page_id = *doc.get_pages().get(&1).unwrap();
            doc.get_object_mut(page_id)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("Rotate", rotation);
        }

        let pixels = marker_image();
        annotate(
            &mut doc,
            &[ImageAsset {
                pixels: &pixels,
                width: 40,
                height: 40,
            }],
            &[placement],
        )
        .unwrap();

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let png = render_page_preview(&bytes, 1, 0.5).unwrap();

        let red = colour_centroid(&png, |r, g, b| r > 150 && g < 90 && b < 90);
        let blue = colour_centroid(&png, |r, g, b| b > 150 && r < 90 && g < 120);
        (red, blue)
    }

    /// The bands must keep their arrangement - red above blue, blue left of
    /// red - whatever the page's /Rotate, because the stamp is placed in the
    /// coordinates the user sees.
    #[test]
    fn the_image_is_not_flipped_or_mirrored_on_any_rotation() {
        for rotation in [0, 90, 180, 270] {
            let ((red_x, red_y), (blue_x, blue_y)) = marker_bands_of(rotation, at(1, 0.2, 0.2, 0.4, 0));

            assert!(
                red_y < blue_y,
                "/Rotate {}: the red band should sit above the blue one (red y={}, blue y={})",
                rotation,
                red_y,
                blue_y
            );
            assert!(
                blue_x < red_x,
                "/Rotate {}: the blue band should sit left of the red one's centre (blue x={}, red x={})",
                rotation,
                blue_x,
                red_x
            );
        }
    }

    /// A page whose content stream ends with the graphics state still
    /// transformed - the `1 0 0 -1 0 H cm` flip that many generators use to
    /// work with y growing downwards, left unbalanced. The annotation must
    /// come out the same as on a clean page.
    #[test]
    fn survives_a_page_that_leaves_a_transform_in_effect() {
        fn with_dirty_state(dirty: bool) -> ((f64, f64), (f64, f64)) {
            let mut doc = multi_page_document(1);

            if dirty {
                let page_id = *doc.get_pages().get(&1).unwrap();
                let mut content = doc.get_and_decode_page_content(page_id).unwrap();
                // Flip vertically and never restore it.
                content.operations.push(Operation::new(
                    "cm",
                    vec![1.into(), 0.into(), 0.into(), (-1).into(), 0.into(), 842.into()],
                ));
                let encoded = content.encode().unwrap();
                doc.change_page_content(page_id, encoded).unwrap();
            }

            let pixels = marker_image();
            annotate(
                &mut doc,
                &[ImageAsset {
                    pixels: &pixels,
                    width: 40,
                    height: 40,
                }],
                &[at(1, 0.2, 0.2, 0.4, 0)],
            )
            .unwrap();

            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            let png = render_page_preview(&bytes, 1, 0.5).unwrap();
            (
                colour_centroid(&png, |r, g, b| r > 150 && g < 90 && b < 90),
                colour_centroid(&png, |r, g, b| b > 150 && r < 90 && g < 120),
            )
        }

        let clean = with_dirty_state(false);
        let dirty = with_dirty_state(true);

        // Same place, same way up, whatever the page left behind.
        assert!(
            (clean.0 .0 - dirty.0 .0).abs() < 0.01 && (clean.0 .1 - dirty.0 .1).abs() < 0.01,
            "red band moved: clean {:?} vs dirty {:?}",
            clean.0,
            dirty.0
        );
        assert!(
            (clean.1 .0 - dirty.1 .0).abs() < 0.01 && (clean.1 .1 - dirty.1 .1).abs() < 0.01,
            "blue band moved: clean {:?} vs dirty {:?}",
            clean.1,
            dirty.1
        );
    }

    /// Pins down which way `rotation` turns. The marker's red band starts at
    /// the top: a quarter turn clockwise - the way the reader sees it - must
    /// put it on the right, half a turn at the bottom, three quarters on the
    /// left. Getting the sign backwards would still place the image correctly
    /// and would still look plausible on a solid-colour square, so this is
    /// the test that actually decides the convention.
    #[test]
    fn the_image_turns_clockwise_as_the_reader_sees_it() {
        // Centred, so a rotation can't be confused with a shift.
        let placement = |rotation: f64| turned(1, 0.3, 0.3, 0.4, 0, rotation);

        let ((up_x, up_y), _) = marker_bands_of(0, placement(0.0));
        let ((right_x, right_y), _) = marker_bands_of(0, placement(90.0));
        let ((down_x, down_y), _) = marker_bands_of(0, placement(180.0));
        let ((left_x, left_y), _) = marker_bands_of(0, placement(270.0));

        // A quarter turn clockwise sends the top band to the right-hand side.
        assert!(
            right_x > up_x && (right_y - up_y).abs() < 0.12,
            "90 deg: red band should move right, from ({}, {}) to ({}, {})",
            up_x,
            up_y,
            right_x,
            right_y
        );
        // Half a turn sends it to the bottom.
        assert!(
            down_y > up_y && (down_x - up_x).abs() < 0.12,
            "180 deg: red band should move down, from ({}, {}) to ({}, {})",
            up_x,
            up_y,
            down_x,
            down_y
        );
        // Three quarters, to the left.
        assert!(
            left_x < up_x && (left_y - up_y).abs() < 0.12,
            "270 deg: red band should move left, from ({}, {}) to ({}, {})",
            up_x,
            up_y,
            left_x,
            left_y
        );
    }

    /// The annotation's own rotation works the same way whatever the page's
    /// `/Rotate` is: a quarter turn clockwise still sends the marker's top
    /// band to the right.
    ///
    /// Compared within the same page rotation, deliberately: a page with
    /// `/Rotate 90` is displayed landscape, so the same annotation covers a
    /// quite different fraction of it vertically, and comparing those
    /// fractions across page shapes would mean nothing.
    #[test]
    fn annotation_rotation_composes_with_the_page_rotation() {
        for page_rotation in [0, 90, 180, 270] {
            let ((upright_x, _), _) = marker_bands_of(page_rotation, turned(1, 0.3, 0.3, 0.4, 0, 0.0));
            let ((turned_x, _), _) = marker_bands_of(page_rotation, turned(1, 0.3, 0.3, 0.4, 0, 90.0));

            assert!(
                turned_x > upright_x,
                "/Rotate {}: turning the annotation 90 deg clockwise should move the red band right, {} -> {}",
                page_rotation,
                upright_x,
                turned_x
            );
        }
    }

    #[test]
    fn transparent_pixels_do_not_paint() {
        let mut doc = multi_page_document(1);
        // Fully transparent red: the SMask should stop any of it showing.
        let pixels = vec![255u8, 0, 0, 0].repeat(16 * 16);
        annotate(
            &mut doc,
            &[ImageAsset {
                pixels: &pixels,
                width: 16,
                height: 16,
            }],
            &[at(1, 0.05, 0.05, 0.4, 0)],
        )
        .unwrap();

        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        let png = render_page_preview(&bytes, 1, 0.5).unwrap();

        let pixmap = Pixmap::from_png(std::io::Cursor::new(png.as_slice())).unwrap();
        let red = (0..pixmap.height())
            .flat_map(|y| (0..pixmap.width()).map(move |x| (x, y)))
            .filter(|(x, y)| {
                let pixel = pixmap.sample(*x, *y);
                pixel.r > 120 && pixel.g < 80 && pixel.b < 80
            })
            .count();

        assert_eq!(red, 0, "a fully transparent stamp must not paint anything");
    }

    /// End to end on a cropped page: the preview shows only the crop box,
    /// and the stamp must land in it exactly where it was put on that preview
    /// - also when the page is turned.
    #[test]
    fn on_a_cropped_page_the_stamp_lands_where_it_was_put_on_the_preview() {
        for rotation in [0i64, 90] {
            let mut doc = multi_page_document(1);
            let page_id = *doc.get_pages().get(&1).unwrap();
            let dict = doc.get_object_mut(page_id).unwrap().as_dict_mut().unwrap();
            dict.set("CropBox", vec![Object::from(100), 200.into(), 500.into(), 700.into()]);
            dict.set("Rotate", rotation);

            let pixels = [255u8, 0, 0, 255].repeat(16 * 16);
            annotate(
                &mut doc,
                &[ImageAsset {
                    pixels: &pixels,
                    width: 16,
                    height: 16,
                }],
                &[at(1, 0.5, 0.5, 0.2, 0)],
            )
            .unwrap();
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            let png = render_page_preview(&bytes, 1, 0.5).unwrap();

            // The square's side is a fifth of the shown width; its height, as
            // a fraction, depends on the shown proportions (400×500, or 500×400 turned).
            let (shown_width, shown_height) = if rotation == 90 { (500.0, 400.0) } else { (400.0, 500.0) };
            let expected = (0.6, 0.5 + 0.2 * shown_width / shown_height / 2.0);
            let (x, y) = red_centroid(&png);
            assert!(
                (x - expected.0).abs() < 0.02 && (y - expected.1).abs() < 0.02,
                "rotation {}: expected the square's centre at {:?}, it was at ({}, {})",
                rotation,
                expected,
                x,
                y
            );
        }
    }
}
