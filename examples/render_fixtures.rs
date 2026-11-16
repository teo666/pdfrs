//! Writes the input PDFs of the pixel checks in `www/e2e/render-checks.mjs`
//! into `www/e2e/fixtures/render/`: the pages the wasm operations start from
//! and can't make themselves (a CropBox, a /Rotate, a page painted over, a
//! transform left in effect, images already drawn). They reproduce the
//! fixtures of the Rust render tests these checks replace, built with lopdf
//! alone. Run with `cargo run --example render_fixtures` when they need to
//! change.
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::{Rgb, RgbImage};
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Dictionary, Document, Object, ObjectId, Stream};

/// `page_count` blank A4 pages, each with "Test page" in Courier near the top.
fn multi_page_document(page_count: u32) -> Document {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();

    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Courier",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! { "F1" => font_id },
    });
    let content = Content {
        operations: vec![
            Operation::new("BT", vec![]),
            Operation::new("Tf", vec!["F1".into(), 24.into()]),
            Operation::new("Td", vec![72.into(), 720.into()]),
            Operation::new("Tj", vec![Object::string_literal("Test page")]),
            Operation::new("ET", vec![]),
        ],
    };

    let mut kids = Vec::with_capacity(page_count as usize);
    for _ in 0..page_count {
        let content_id = doc.add_object(Stream::new(dictionary! {}, content.encode().unwrap()));
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "Contents" => content_id,
            "Resources" => resources_id,
            "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
        });
        kids.push(page_id.into());
    }

    doc.objects.insert(
        pages_id,
        Object::Dictionary(dictionary! {
            "Type" => "Pages",
            "Kids" => kids,
            "Count" => page_count,
        }),
    );

    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    doc
}

fn first_page(doc: &Document) -> ObjectId {
    doc.get_pages()[&1]
}

fn set_on_first_page(doc: &mut Document, key: &str, value: impl Into<Object>) {
    let page_id = first_page(doc);
    doc.get_object_mut(page_id).unwrap().as_dict_mut().unwrap().set(key, value);
}

fn crop_box(x0: i64, y0: i64, x1: i64, y1: i64) -> Object {
    Object::Array(vec![x0.into(), y0.into(), x1.into(), y1.into()])
}

/// Replaces the first page's content (compressed when that makes it smaller).
fn set_content(doc: &mut Document, content: &[u8]) {
    let mut stream = Stream::new(dictionary! {}, content.to_vec());
    let _ = stream.compress();
    let stream_id = doc.add_object(stream);
    set_on_first_page(doc, "Contents", stream_id);
}

/// One page, its content replaced by `content` that draws the image `image` as /Im0.
fn page_drawing(image: Stream, content: &str) -> Document {
    let mut doc = multi_page_document(1);
    let image_id = doc.add_object(image);
    let mut xobject = Dictionary::new();
    xobject.set("Im0", image_id);
    set_on_first_page(&mut doc, "Resources", dictionary! { "XObject" => xobject });
    set_content(&mut doc, content.as_bytes());
    doc
}

/// An RGB image object, 2x2, red, unfiltered.
fn red_image() -> Stream {
    Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => 2,
            "Height" => 2,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
        },
        [255u8, 0, 0].repeat(4),
    )
}

/// A photo-like JPEG: smooth colours with some grain, `width`×`height`.
fn photo(width: u32, height: u32, quality: u8) -> Vec<u8> {
    let image = RgbImage::from_fn(width, height, |x, y| {
        let grain = ((x * 7919 + y * 104_729) % 23) as u8;
        Rgb([200u8.saturating_add(grain), (40 + (y * 100 / height)) as u8, (30 + (x * 60 / width)) as u8])
    });
    let mut jpeg = Vec::new();
    JpegEncoder::new_with_quality(&mut jpeg, quality).encode_image(&image).unwrap();
    jpeg
}

fn jpeg_stream(bytes: Vec<u8>, width: u32, height: u32) -> Stream {
    let mut stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Image",
            "Width" => width as i64,
            "Height" => height as i64,
            "ColorSpace" => "DeviceRGB",
            "BitsPerComponent" => 8,
            "Filter" => "DCTDecode",
        },
        bytes,
    );
    stream.allows_compression = false;
    stream
}

/// One page drawing the JPEG `photo(width, height, quality)` in the box (x, y, w, h), in points.
fn photo_page(width: u32, height: u32, quality: u8, (x, y, w, h): (f64, f64, f64, f64)) -> Document {
    page_drawing(jpeg_stream(photo(width, height, quality), width, height), &format!("q {w} 0 0 {h} {x} {y} cm /Im0 Do Q"))
}

fn main() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("www/e2e/fixtures/render");
    std::fs::create_dir_all(&dir).unwrap();
    let mut written = Vec::new();
    let mut write = |name: &str, mut doc: Document| {
        let path = dir.join(name);
        doc.save(&path).unwrap();
        written.push(name.to_string());
    };

    // multi_page_document(1) and (2).
    write("one_page.pdf", multi_page_document(1));
    write("two_pages.pdf", multi_page_document(2));

    // The single page turned by /Rotate.
    for degrees in [90, 180, 270] {
        let mut doc = multi_page_document(1);
        set_on_first_page(&mut doc, "Rotate", degrees);
        write(&format!("one_page_rotate_{degrees}.pdf"), doc);
    }

    // The whole page painted black, as a scan would cover it.
    let mut doc = multi_page_document(1);
    let content_id = doc.add_object(Stream::new(dictionary! {}, b"0 0 0 rg 0 0 595 842 re f".to_vec()));
    set_on_first_page(&mut doc, "Contents", content_id);
    write("black_page.pdf", doc);

    // Only the top half shown.
    let mut doc = multi_page_document(1);
    set_on_first_page(&mut doc, "CropBox", crop_box(0, 421, 595, 842));
    write("crop_top_half.pdf", doc);

    // Cropped to [100 200 500 700], upright and turned.
    for degrees in [0, 90] {
        let mut doc = multi_page_document(1);
        set_on_first_page(&mut doc, "CropBox", crop_box(100, 200, 500, 700));
        set_on_first_page(&mut doc, "Rotate", degrees);
        write(&format!("crop_100_200_500_700_rotate_{degrees}.pdf"), doc);
    }

    // The content ends with a vertical flip in effect, never restored.
    let mut doc = multi_page_document(1);
    let page_id = first_page(&doc);
    let mut content = doc.get_and_decode_page_content(page_id).unwrap();
    content
        .operations
        .push(Operation::new("cm", vec![1.into(), 0.into(), 0.into(), (-1).into(), 0.into(), 842.into()]));
    let encoded = content.encode().unwrap();
    doc.change_page_content(page_id, encoded).unwrap();
    write("dirty_transform.pdf", doc);

    // Red everywhere, blue exactly on the crop box [100 200 500 700]: a sheet
    // with any red on it shows what the page hides.
    let mut doc = multi_page_document(1);
    set_content(&mut doc, b"1 0 0 rg 0 0 595 842 re f 0 0 1 rg 100 200 400 500 re f");
    set_on_first_page(&mut doc, "CropBox", crop_box(100, 200, 500, 700));
    write("crop_red_blue.pdf", doc);

    // A red image, 238 x 84.2 points, centred on the page.
    write("image_centred.pdf", page_drawing(red_image(), "q 238 0 0 84.2 178.5 378.9 cm /Im0 Do Q"));
    // A red image, 119 x 84.2 points at (59.5, 673.6) from the bottom-left.
    write("image_top_left.pdf", page_drawing(red_image(), "q 119 0 0 84.2 59.5 673.6 cm /Im0 Do Q"));

    // A 40x20 JPEG photo in the box (100, 100, 200, 100).
    write("photo_2_to_1.pdf", photo_page(40, 20, 90, (100.0, 100.0, 200.0, 100.0)));
    // A 1600x1200 JPEG photo drawn small, in the box (100, 500, 160, 120).
    write("large_photo_drawn_small.pdf", photo_page(1600, 1200, 95, (100.0, 500.0, 160.0, 120.0)));

    for name in written {
        println!("wrote www/e2e/fixtures/render/{name}");
    }
}
