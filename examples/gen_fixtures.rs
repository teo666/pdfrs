//! Regenerates the sample PDFs in `tests/fixtures/`, used by the wasm-bindgen
//! integration tests in `tests/web.rs`. Run with `cargo run --example gen_fixtures`
//! whenever the fixtures need to change.
use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};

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

/// A widget merged with its field, on `page`.
fn add_field(
    doc: &mut Document,
    annots: &mut Vec<(lopdf::ObjectId, lopdf::ObjectId)>,
    fields: &mut Vec<Object>,
    page: lopdf::ObjectId,
    entries: lopdf::Dictionary,
) -> lopdf::ObjectId {
    let mut dict = dictionary! { "Type" => "Annot", "Subtype" => "Widget", "P" => page, "F" => 4,
    "MK" => dictionary! { "BC" => vec![Object::Real(0.4), Object::Real(0.4), Object::Real(0.4)] } };
    for (key, value) in entries {
        dict.set(key, value);
    }
    let id = doc.add_object(dict);
    annots.push((page, id));
    fields.push(id.into());
    id
}

/// A form with one field of each kind (see `forms.pdf` in `main`).
fn form_document() -> Document {
    let mut doc = multi_page_document(2);
    let pages = doc.get_pages();
    let (page1, page2) = (pages[&1], pages[&2]);
    // Page 2 is turned a quarter: its field is turned back with /MK /R.
    doc.get_object_mut(page2)
        .unwrap()
        .as_dict_mut()
        .unwrap()
        .set("Rotate", 90);

    let rect = |x0: f64, y0: f64, x1: f64, y1: f64| -> Vec<Object> {
        [x0, y0, x1, y1].iter().map(|v| Object::Real(*v as f32)).collect()
    };
    let border = || dictionary! { "BC" => vec![Object::Real(0.4), Object::Real(0.4), Object::Real(0.4)] };
    let mut annots: Vec<(lopdf::ObjectId, lopdf::ObjectId)> = Vec::new();
    let mut fields: Vec<Object> = Vec::new();
    let text = |s: &str| Object::string_literal(s);

    add_field(
        &mut doc,
        &mut annots,
        &mut fields,
        page1,
        dictionary! { "FT" => "Tx", "T" => text("nome"), "Rect" => rect(72.0, 640.0, 300.0, 662.0), "DA" => text("/Helv 12 Tf 0 g") },
    );
    add_field(
        &mut doc,
        &mut annots,
        &mut fields,
        page1,
        dictionary! { "FT" => "Tx", "T" => text("email"), "Ff" => 2, "Rect" => rect(320.0, 640.0, 540.0, 662.0) },
    );
    add_field(
        &mut doc,
        &mut annots,
        &mut fields,
        page1,
        dictionary! { "FT" => "Tx", "T" => text("note"), "Ff" => 4096, "Rect" => rect(72.0, 540.0, 300.0, 620.0), "DA" => text("/TiRo 0 Tf 0 0 0.6 rg") },
    );
    add_field(
        &mut doc,
        &mut annots,
        &mut fields,
        page1,
        dictionary! { "FT" => "Tx", "T" => text("cap"), "Ff" => 1 << 24, "MaxLen" => 5, "Rect" => rect(320.0, 598.0, 420.0, 620.0), "DA" => text("/Cour 12 Tf 0 g") },
    );

    // Read-only, with its value already drawn.
    let shown = doc.add_object(Stream::new(
        dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 120.into(), 22.into()],
            "Resources" => dictionary! { "Font" => dictionary! { "Helv" => dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" } } } },
        b"/Tx BMC BT /Helv 12 Tf 0 g 2 6 Td (ABC-123) Tj ET EMC".to_vec(),
    ));
    add_field(
        &mut doc,
        &mut annots,
        &mut fields,
        page1,
        dictionary! { "FT" => "Tx", "T" => text("codice"), "Ff" => 1, "V" => text("ABC-123"), "Rect" => rect(430.0, 598.0, 550.0, 620.0), "AP" => dictionary! { "N" => shown } },
    );

    // A check box and three radio buttons, with their appearances.
    let square = |doc: &mut Document, on: bool| {
        let content: &[u8] = if on { b"0 0 0.6 rg 3 3 8 8 re f" } else { b"" };
        doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 14.into(), 14.into()] },
            content.to_vec(),
        ))
    };
    let (on, off) = (square(&mut doc, true), square(&mut doc, false));
    add_field(
        &mut doc,
        &mut annots,
        &mut fields,
        page1,
        dictionary! { "FT" => "Btn", "T" => text("privacy"), "V" => "Off", "AS" => "Off", "Rect" => rect(72.0, 500.0, 86.0, 514.0),
        "AP" => dictionary! { "N" => dictionary! { "Si" => on, "Off" => off } } },
    );

    let radio_id = doc.new_object_id();
    let mut kids = Vec::new();
    for (index, state) in ["S", "M", "L"].iter().enumerate() {
        let (on, off) = (square(&mut doc, true), square(&mut doc, false));
        let mut states = lopdf::Dictionary::new();
        states.set(*state, on);
        states.set("Off", off);
        let x = 200.0 + 30.0 * index as f64;
        let kid = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Widget", "P" => page1, "F" => 4, "Parent" => radio_id,
            "AS" => if index == 1 { "M" } else { "Off" }, "Rect" => rect(x, 500.0, x + 14.0, 514.0), "MK" => border(), "AP" => dictionary! { "N" => states } });
        annots.push((page1, kid));
        kids.push(Object::Reference(kid));
    }
    doc.objects.insert(
        radio_id,
        Object::Dictionary(
            dictionary! { "FT" => "Btn", "T" => text("taglia"), "Ff" => 1 << 15, "V" => "M", "Kids" => kids },
        ),
    );
    fields.push(radio_id.into());

    // A check box without appearances: filling draws a ZapfDingbats check.
    add_field(
        &mut doc,
        &mut annots,
        &mut fields,
        page1,
        dictionary! { "FT" => "Btn", "T" => text("newsletter"), "Rect" => rect(400.0, 500.0, 414.0, 514.0), "DA" => text("/ZaDb 0 Tf 0 g") },
    );

    let opt = vec![
        Object::Array(vec![text("it"), text("Italia")]),
        Object::Array(vec![text("fr"), text("Francia")]),
        Object::Array(vec![text("de"), text("Germania")]),
    ];
    add_field(
        &mut doc,
        &mut annots,
        &mut fields,
        page1,
        dictionary! { "FT" => "Ch", "T" => text("paese"), "Ff" => 1 << 17, "Opt" => opt.clone(), "Rect" => rect(72.0, 440.0, 250.0, 462.0) },
    );
    add_field(
        &mut doc,
        &mut annots,
        &mut fields,
        page1,
        dictionary! { "FT" => "Ch", "T" => text("lingue"), "Ff" => 1 << 21, "Opt" => opt, "Rect" => rect(300.0, 400.0, 450.0, 462.0) },
    );

    // One field, two widgets: one on each page; the second turned with the page.
    let data_id = doc.new_object_id();
    let first = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Widget", "P" => page1, "F" => 4, "Parent" => data_id, "Rect" => rect(72.0, 360.0, 200.0, 382.0), "MK" => border() });
    let second = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Widget", "P" => page2, "F" => 4, "Parent" => data_id, "Rect" => rect(60.0, 100.0, 82.0, 300.0),
        "MK" => dictionary! { "R" => 90, "BC" => vec![Object::Real(0.4), Object::Real(0.4), Object::Real(0.4)] } });
    annots.push((page1, first));
    annots.push((page2, second));
    doc.objects.insert(data_id, Object::Dictionary(dictionary! { "FT" => "Tx", "T" => text("data"), "DA" => text("/Helv 11 Tf 0 g"), "Kids" => vec![first.into(), second.into()] }));
    fields.push(data_id.into());

    for (page, id) in annots {
        let dict = doc.get_object_mut(page).unwrap().as_dict_mut().unwrap();
        let mut list = dict
            .get(b"Annots")
            .and_then(Object::as_array)
            .cloned()
            .unwrap_or_default();
        list.push(id.into());
        dict.set("Annots", list);
    }
    let helv = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let tiro = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Times-Roman", "Encoding" => "WinAnsiEncoding" });
    let cour = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Courier", "Encoding" => "WinAnsiEncoding" });
    let zadb = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "ZapfDingbats" });
    let form = doc.add_object(dictionary! {
        "Fields" => fields,
        "DA" => text("/Helv 0 Tf 0 g"),
        "DR" => dictionary! { "Font" => dictionary! { "Helv" => helv, "TiRo" => tiro, "Cour" => cour, "ZaDb" => zadb } },
    });
    doc.catalog_mut().unwrap().set("AcroForm", form);
    doc
}

/// A small RGB JPEG (a gradient, not a real photo - fine for testing image import).
fn sample_jpeg(width: u32, height: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 128])
    });
    let mut bytes = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Jpeg)
        .unwrap();
    bytes
}

fn main() {
    let out_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    std::fs::create_dir_all(&out_dir).unwrap();

    for (name, pages) in [
        ("one_page.pdf", 1),
        ("two_pages.pdf", 2),
        ("four_pages.pdf", 4),
        ("ten_pages.pdf", 10),
        ("many_pages.pdf", 30),
    ] {
        let mut doc = multi_page_document(pages);
        doc.save(out_dir.join(name)).unwrap();
        println!("wrote {}", out_dir.join(name).display());
    }

    let forms_path = out_dir.join("forms.pdf");
    form_document().save(&forms_path).unwrap();
    println!("wrote {}", forms_path.display());

    let photo_path = out_dir.join("photo.jpg");
    std::fs::write(&photo_path, sample_jpeg(400, 300)).unwrap();
    println!("wrote {}", photo_path.display());
}
