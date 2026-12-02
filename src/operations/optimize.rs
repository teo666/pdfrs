//! Making a PDF lighter without losing anything: what readers never show
//! goes, what is stored twice is stored once, and the rest is packed more
//! tightly. Nothing that is drawn changes - images are left to
//! `image_edit::compress`, which does give up quality.
//!
//! In order:
//! 1. page thumbnails (`/Thumb`) and private application data
//!    (`/PieceInfo`) go; the XMP metadata (`/Metadata`) only on request,
//!    since PDF/A needs it;
//! 2. the old text-like filters (ASCIIHex, ASCII85, LZW, RunLength) give way
//!    to Flate, without touching photos and scans (DCT, JPX, JBIG2, CCITT);
//! 3. every stream stored without a filter is deflated;
//! 4. what is unreachable goes, and identical objects - streams, fonts,
//!    their descriptors and encodings, graphics states, colour spaces - are
//!    merged into one, again until nothing changes (fonts become identical
//!    once their font files have been merged);
//! 5. the file is saved with object streams and a cross-reference stream.
//!
//! Only objects whose identity means nothing are merged: never a page, an
//! annotation, a form field or a structure element, which other objects
//! point back to.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};

use lopdf::xref::XrefType;
use lopdf::{Dictionary, Document, Object, ObjectId, SaveOptions, Stream};
use serde::{Deserialize, Serialize};

use crate::error::{PdfrsError, Result};

#[derive(Debug, Clone, Copy, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct OptimizeOptions {
    /// Also drop the XMP metadata. Off by default: a PDF/A needs it.
    pub remove_xmp: bool,
    /// Also deflate again, at the highest level, the Flate streams that come
    /// out at least 5% smaller. Slower, usually a small gain.
    pub max_compression: bool,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct OptimizeReport {
    /// The size of the file before and after.
    pub bytes_before: usize,
    pub bytes_after: usize,
    /// Objects no longer in the file: unreachable ones, thumbnails, private
    /// data, the XMP metadata when asked (identical ones merged not counted).
    pub removed: usize,
    /// Objects found identical to another one, and merged into it.
    pub deduplicated: usize,
    /// Streams stored more tightly: given Flate in place of an old filter or
    /// of none, or deflated again.
    pub recompressed: usize,
    /// The file is digitally signed: any change, this one too, makes the
    /// signatures no longer valid.
    pub signed: bool,
    /// The file was encrypted (restrictions, no password to open it): the
    /// result is not. `restore_encryption` puts the restrictions back.
    pub encrypted: bool,
    /// Fonts embedded whole rather than as the subset of the glyphs used,
    /// and the bytes their font files take: what a subset could save.
    pub full_fonts: usize,
    pub full_font_bytes: usize,
}

/// The most a stream is decoded to, to convert or deflate it again: lopdf's
/// own limit when it loads a file, against decompression bombs.
const MAX_DECODED: usize = lopdf::DEFAULT_MAX_DECOMPRESSED_SIZE;

/// Rounds of merging, at most: each one can make the objects pointing to
/// what it merged identical in turn (a font, once its font file is merged).
const MAX_ROUNDS: usize = 5;

/// A lighter copy of the PDF `bytes`, and what was done (see the module).
/// A PDF that needs a password to open is refused.
pub fn optimize(bytes: &[u8], options: OptimizeOptions) -> Result<(Vec<u8>, OptimizeReport)> {
    let mut doc = Document::load_mem(bytes)?;
    if doc.is_encrypted() {
        return Err(PdfrsError::InvalidArgument(
            "il documento si apre solo con una password: va prima sbloccato".to_string(),
        ));
    }
    let mut report = OptimizeReport {
        bytes_before: bytes.len(),
        signed: is_signed(&doc),
        encrypted: doc.encryption_state.is_some(),
        ..OptimizeReport::default()
    };
    // PDF/A-1 is PDF 1.4: no object streams. Asked before the XMP that says so may go.
    let modern = options.remove_xmp || !claims_pdfa1(&doc);
    let before = countable(&doc);

    strip(&mut doc, options.remove_xmp);
    report.recompressed += convert_legacy_filters(&mut doc);
    if options.max_compression {
        report.recompressed += deflate_again(&mut doc);
    }
    report.recompressed += compress_unfiltered(&mut doc);
    doc.prune_objects();
    report.deduplicated = deduplicate(&mut doc, fingerprint);
    doc.prune_objects();
    let gone = before.iter().filter(|id| !doc.objects.contains_key(id)).count();
    report.removed = gone.saturating_sub(report.deduplicated);
    let (count, font_bytes) = full_fonts(&doc);
    report.full_fonts = count;
    report.full_font_bytes = font_bytes;

    doc.renumber_objects();
    let out = save(&mut doc, modern)?;
    report.bytes_after = out.len();
    Ok((out, report))
}

/// Saves `doc` with object streams and a cross-reference stream (PDF 1.5),
/// or with neither when `modern` is false.
fn save(doc: &mut Document, modern: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    if modern {
        let options = SaveOptions::builder()
            .use_object_streams(true)
            .use_xref_streams(true)
            .compression_level(9)
            .build();
        doc.save_with_options(&mut out, options).map_err(PdfrsError::Save)?;
    } else {
        doc.reference_table.cross_reference_type = XrefType::CrossReferenceTable;
        doc.save_to(&mut out).map_err(PdfrsError::Save)?;
    }
    Ok(out)
}

// --- What the file is -------------------------------------------------------

/// `object`, through the references to it.
fn resolve<'a>(doc: &'a Document, object: &'a Object) -> &'a Object {
    doc.dereference(object).map(|(_, object)| object).unwrap_or(object)
}

fn dict_at<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    dict.get(key)
        .ok()
        .and_then(|object| resolve(doc, object).as_dict().ok())
}

/// Signed: the form says signatures exist, a signature field holds one, or
/// the catalog has `/Perms` (a certification or usage-rights signature).
fn is_signed(doc: &Document) -> bool {
    let Ok(catalog) = doc.catalog() else { return false };
    if catalog.has(b"Perms") {
        return true;
    }
    let Some(form) = dict_at(doc, catalog, b"AcroForm") else {
        return false;
    };
    let flags = form
        .get(b"SigFlags")
        .ok()
        .and_then(|flags| resolve(doc, flags).as_i64().ok())
        .unwrap_or(0);
    if flags & 1 != 0 {
        return true;
    }
    let mut seen = HashSet::new();
    let mut fields: Vec<&Object> = match form.get(b"Fields").map(|fields| resolve(doc, fields)) {
        Ok(Object::Array(fields)) => fields.iter().collect(),
        _ => return false,
    };
    while let Some(field) = fields.pop() {
        if let Object::Reference(id) = field {
            if !seen.insert(*id) {
                continue;
            }
        }
        let Ok(field) = resolve(doc, field).as_dict() else {
            continue;
        };
        let is_signature = field.get(b"FT").and_then(Object::as_name).ok() == Some(b"Sig".as_ref());
        if is_signature && field.has(b"V") {
            return true;
        }
        if let Ok(Object::Array(kids)) = field.get(b"Kids").map(|kids| resolve(doc, kids)) {
            fields.extend(kids.iter());
        }
    }
    false
}

/// The XMP metadata says the file is a PDF/A-1.
fn claims_pdfa1(doc: &Document) -> bool {
    let Ok(catalog) = doc.catalog() else { return false };
    let Some(Ok(stream)) = catalog
        .get(b"Metadata")
        .ok()
        .map(|metadata| resolve(doc, metadata).as_stream())
    else {
        return false;
    };
    let Ok(xmp) = stream.get_plain_content_with_limit(MAX_DECODED) else {
        return false;
    };
    // As an attribute (pdfaid:part="1") or an element (<pdfaid:part>1<).
    let text = String::from_utf8_lossy(&xmp);
    let Some(at) = text.find("pdfaid:part") else {
        return false;
    };
    let after = text[at + "pdfaid:part".len()..]
        .trim_start_matches(|c: char| c == '=' || c == '>' || c == '"' || c == '\'' || c.is_whitespace());
    after.starts_with('1') && !after[1..].starts_with(|c: char| c.is_ascii_digit())
}

/// Object streams, cross-reference streams and the linearization dictionary
/// are rewritten or dropped by every save: not counted as removed.
fn regenerated(object: &Object) -> bool {
    match object {
        Object::Stream(stream) => is_structural(stream),
        Object::Dictionary(dict) => dict.has(b"Linearized"),
        _ => false,
    }
}

fn countable(doc: &Document) -> HashSet<ObjectId> {
    doc.objects
        .iter()
        .filter(|(_, object)| !regenerated(object))
        .map(|(id, _)| *id)
        .collect()
}

fn is_structural(stream: &Stream) -> bool {
    stream.dict.has_type(b"XRef") || stream.dict.has_type(b"ObjStm")
}

/// The XMP metadata: PDF/A wants it stored without a filter.
fn is_metadata(stream: &Stream) -> bool {
    stream.dict.has_type(b"Metadata")
}

/// Fonts embedded whole (a subset is named `ABCDEF+Name`), and the stored
/// size of their font files, each file counted once.
fn full_fonts(doc: &Document) -> (usize, usize) {
    let mut files = HashSet::new();
    let mut bytes = 0;
    for object in doc.objects.values() {
        let Object::Dictionary(dict) = object else { continue };
        if !dict.has_type(b"FontDescriptor") {
            continue;
        }
        let name = dict.get(b"FontName").and_then(Object::as_name).unwrap_or(b"");
        if is_subset(name) {
            continue;
        }
        let file = [b"FontFile".as_ref(), b"FontFile2", b"FontFile3"]
            .iter()
            .find_map(|key| dict.get(key).and_then(Object::as_reference).ok());
        let Some(file) = file else { continue };
        if files.insert(file) {
            bytes += doc
                .get_object(file)
                .and_then(Object::as_stream)
                .map_or(0, |s| s.content.len());
        }
    }
    (files.len(), bytes)
}

fn is_subset(name: &[u8]) -> bool {
    name.len() > 7 && name[6] == b'+' && name[..6].iter().all(u8::is_ascii_uppercase)
}

// --- What readers never show ------------------------------------------------

/// Takes away page thumbnails, `/PieceInfo` (an application's private data)
/// from the catalog, the pages and Form XObjects, and with `remove_xmp`
/// every `/Metadata`. What they pointed to goes with the next prune.
fn strip(doc: &mut Document, remove_xmp: bool) {
    let pages: HashSet<ObjectId> = doc.get_pages().into_values().collect();
    for (id, object) in doc.objects.iter_mut() {
        let (dict, form) = match object {
            Object::Dictionary(dict) => (dict, false),
            Object::Stream(stream) => {
                let form = stream.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Form".as_ref());
                (&mut stream.dict, form)
            }
            _ => continue,
        };
        let page = pages.contains(id) || dict.has_type(b"Page");
        if page {
            dict.remove(b"Thumb");
        }
        if page || form || dict.has_type(b"Catalog") {
            dict.remove(b"PieceInfo");
        }
        if remove_xmp {
            dict.remove(b"Metadata");
        }
    }
}

// --- Filters ----------------------------------------------------------------

/// Filters from before Flate, lossless and bigger than it: ASCII text
/// encodings, LZW and run-length.
const LEGACY_FILTERS: [&[u8]; 4] = [b"ASCIIHexDecode", b"ASCII85Decode", b"LZWDecode", b"RunLengthDecode"];

/// Streams whose filters start with old ones: those are decoded, and
/// what's left - a photo's DCT, a scan's CCITT - stays as it is. A stream
/// left with no filter is deflated. Kept only when smaller.
fn convert_legacy_filters(doc: &mut Document) -> usize {
    let mut converted = 0;
    for object in doc.objects.values_mut() {
        let Object::Stream(stream) = object else { continue };
        if is_structural(stream) {
            continue;
        }
        if let Some(lighter) = without_legacy_filters(stream) {
            if lighter.content.len() < stream.content.len() {
                *stream = lighter;
                converted += 1;
            }
        }
    }
    converted
}

fn without_legacy_filters(stream: &Stream) -> Option<Stream> {
    let filters: Vec<Vec<u8>> = stream.filters().ok()?.iter().map(|name| name.to_vec()).collect();
    let legacy = filters
        .iter()
        .take_while(|name| LEGACY_FILTERS.contains(&name.as_slice()))
        .count();
    if legacy == 0 {
        return None;
    }
    let mut params: Vec<Object> = match stream.dict.get(b"DecodeParms") {
        Err(_) => Vec::new(),
        Ok(Object::Array(params)) => params.clone(),
        Ok(params @ Object::Dictionary(_)) if filters.len() == 1 => vec![params.clone()],
        // Indirect, or one dictionary for several filters: left alone.
        Ok(_) => return None,
    };
    params.resize(filters.len(), Object::Null);
    let names = |range: &[Vec<u8>]| Object::Array(range.iter().cloned().map(Object::Name).collect());

    // The old filters alone, decoded.
    let mut head = Stream::new(Dictionary::new(), stream.content.clone());
    head.dict.set("Filter", names(&filters[..legacy]));
    head.dict.set("DecodeParms", Object::Array(params[..legacy].to_vec()));
    let decoded = head.decompressed_content_with_limit(MAX_DECODED).ok()?;

    let mut out = stream.clone();
    let rest = &filters[legacy..];
    if rest.is_empty() {
        out.set_plain_content(decoded);
        // Only when it shrinks (lopdf's rule): else it stays plain.
        if !is_metadata(&out) {
            out.compress().ok()?;
        }
        return Some(out);
    }
    let rest_params = &params[legacy..];
    if rest.len() == 1 {
        out.dict.set("Filter", Object::Name(rest[0].clone()));
        if let Object::Null = rest_params[0] {
            out.dict.remove(b"DecodeParms");
        } else {
            out.dict.set("DecodeParms", rest_params[0].clone());
        }
    } else {
        out.dict.set("Filter", names(rest));
        if rest_params.iter().all(|params| matches!(params, Object::Null)) {
            out.dict.remove(b"DecodeParms");
        } else {
            out.dict.set("DecodeParms", Object::Array(rest_params.to_vec()));
        }
    }
    out.set_content(decoded);
    Some(out)
}

/// Deflates every stream stored without a filter, when that makes it
/// smaller - as `Document::compress` does, but leaving the XMP metadata
/// plain, as PDF/A requires.
fn compress_unfiltered(doc: &mut Document) -> usize {
    let mut compressed = 0;
    for object in doc.objects.values_mut() {
        let Object::Stream(stream) = object else { continue };
        if !stream.allows_compression || is_structural(stream) || is_metadata(stream) || stream.dict.has(b"Filter") {
            continue;
        }
        if stream.compress().is_ok() && stream.dict.has(b"Filter") {
            compressed += 1;
        }
    }
    compressed
}

/// Deflates again, at the highest level, the streams with Flate alone and
/// no predictor, keeping what comes out at least 5% smaller.
fn deflate_again(doc: &mut Document) -> usize {
    let mut deflated = 0;
    for object in doc.objects.values_mut() {
        let Object::Stream(stream) = object else { continue };
        if is_structural(stream) || stream.dict.has(b"DecodeParms") {
            continue;
        }
        match stream.filters() {
            Ok(filters) if filters == [b"FlateDecode".as_ref()] => {}
            _ => continue,
        }
        let Ok(plain) = stream.decompressed_content_with_limit(MAX_DECODED) else {
            continue;
        };
        let mut again = stream.clone();
        again.set_plain_content(plain);
        if again.compress().is_err() || !again.dict.has(b"Filter") {
            continue;
        }
        if again.content.len() * 100 <= stream.content.len() * 95 {
            *stream = again;
            deflated += 1;
        }
    }
    deflated
}

// --- Identical objects ------------------------------------------------------

/// Colour spaces stored as an indirect array, by their family.
const COLOUR_SPACES: [&[u8]; 8] = [
    b"ICCBased",
    b"Indexed",
    b"Separation",
    b"DeviceN",
    b"CalRGB",
    b"CalGray",
    b"Lab",
    b"Pattern",
];

/// Objects that may be merged with an identical one: what they are counts,
/// not which they are. Streams (contents, images, font files, Forms), fonts
/// and what they use, graphics states, colour spaces. A stream in the
/// structure tree (`/StructParent(s)`) is left alone, as is everything else.
fn mergeable(object: &Object) -> bool {
    match object {
        Object::Stream(stream) => {
            !is_structural(stream) && !stream.dict.has(b"StructParent") && !stream.dict.has(b"StructParents")
        }
        Object::Dictionary(dict) => [b"Font".as_ref(), b"FontDescriptor", b"Encoding", b"ExtGState"]
            .iter()
            .any(|kind| dict.has_type(kind)),
        Object::Array(items) => {
            matches!(items.first(), Some(Object::Name(family)) if COLOUR_SPACES.contains(&family.as_slice()))
        }
        _ => false,
    }
}

/// Merges identical objects (see `mergeable`) into the one with the lowest
/// id, pointing every reference to it, until nothing changes or
/// `MAX_ROUNDS`. Objects are grouped by `fingerprint` and then compared in
/// full: the same fingerprint for different objects merges nothing.
/// Returns how many objects were merged away.
fn deduplicate(doc: &mut Document, fingerprint: fn(&Object) -> u64) -> usize {
    let mut merged = 0;
    for _ in 0..MAX_ROUNDS {
        let mut groups: HashMap<u64, Vec<ObjectId>> = HashMap::new();
        // In id order (a BTreeMap), so the first of each group is the lowest.
        for (id, object) in &doc.objects {
            if mergeable(object) {
                groups.entry(fingerprint(object)).or_default().push(*id);
            }
        }
        let mut replace: HashMap<ObjectId, ObjectId> = HashMap::new();
        for ids in groups.values().filter(|ids| ids.len() > 1) {
            // Within a group, the distinct objects each with their copies.
            let mut kept: Vec<ObjectId> = Vec::new();
            for id in ids {
                let object = &doc.objects[id];
                match kept.iter().find(|keep| same(&doc.objects[*keep], object)) {
                    Some(keep) => {
                        replace.insert(*id, *keep);
                    }
                    None => kept.push(*id),
                }
            }
        }
        if replace.is_empty() {
            break;
        }
        doc.traverse_objects(|object| {
            if let Object::Reference(id) = object {
                if let Some(keep) = replace.get(id) {
                    *id = *keep;
                }
            }
        });
        for id in replace.keys() {
            doc.objects.remove(id);
        }
        merged += replace.len();
    }
    merged
}

fn fingerprint(object: &Object) -> u64 {
    let mut hasher = DefaultHasher::new();
    canonical(object).hash(&mut hasher);
    if let Object::Stream(stream) = object {
        stream.content.hash(&mut hasher);
    }
    hasher.finish()
}

fn same(a: &Object, b: &Object) -> bool {
    fn content(object: &Object) -> Option<&[u8]> {
        match object {
            Object::Stream(stream) => Some(&stream.content),
            _ => None,
        }
    }
    content(a) == content(b) && canonical(a) == canonical(b)
}

/// An object written out so that equal objects give equal bytes: the
/// entries of a dictionary sorted, a stream's `/Length` (which follows from
/// its data, and may be indirect) left out, and its data too - compared on
/// its own, without copying it.
fn canonical(object: &Object) -> Vec<u8> {
    let mut out = Vec::new();
    write_canonical(object, &mut out);
    out
}

fn write_canonical(object: &Object, out: &mut Vec<u8>) {
    let with_length = |tag: u8, bytes: &[u8], out: &mut Vec<u8>| {
        out.push(tag);
        out.extend_from_slice(&(bytes.len() as u64).to_le_bytes());
        out.extend_from_slice(bytes);
    };
    match object {
        Object::Null => out.push(b'n'),
        Object::Boolean(value) => out.extend_from_slice(&[b'b', *value as u8]),
        Object::Integer(value) => {
            out.push(b'i');
            out.extend_from_slice(&value.to_le_bytes());
        }
        Object::Real(value) => {
            out.push(b'r');
            out.extend_from_slice(&value.to_bits().to_le_bytes());
        }
        Object::Name(name) => with_length(b'/', name, out),
        Object::String(text, _) => with_length(b'(', text, out),
        Object::Array(items) => {
            out.push(b'[');
            out.extend_from_slice(&(items.len() as u64).to_le_bytes());
            for item in items {
                write_canonical(item, out);
            }
        }
        Object::Dictionary(dict) => write_dictionary(dict, false, out),
        Object::Stream(stream) => {
            out.push(b's');
            write_dictionary(&stream.dict, true, out);
        }
        Object::Reference((number, generation)) => {
            out.push(b'R');
            out.extend_from_slice(&number.to_le_bytes());
            out.extend_from_slice(&generation.to_le_bytes());
        }
    }
}

fn write_dictionary(dict: &Dictionary, of_stream: bool, out: &mut Vec<u8>) {
    let mut entries: Vec<(&Vec<u8>, &Object)> = dict
        .iter()
        .filter(|(key, _)| !(of_stream && key.as_slice() == b"Length"))
        .collect();
    entries.sort_by(|a, b| a.0.cmp(b.0));
    out.push(b'<');
    out.extend_from_slice(&(entries.len() as u64).to_le_bytes());
    for (key, value) in entries {
        out.extend_from_slice(&(key.len() as u64).to_le_bytes());
        out.extend_from_slice(key);
        write_canonical(value, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::crypto::{self, PdfPermissions};
    use crate::operations::merge;
    use crate::operations::test_support::multi_page_document;
    use lopdf::dictionary;

    const PHOTO: &[u8] = include_bytes!("../../tests/fixtures/photo.jpg");

    fn saved(doc: &mut Document) -> Vec<u8> {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    /// `doc` optimized, read back.
    fn optimized(doc: &mut Document, options: OptimizeOptions) -> (Document, OptimizeReport) {
        let (bytes, report) = optimize(&saved(doc), options).expect("optimize should succeed");
        assert_eq!(report.bytes_after, bytes.len());
        (Document::load_mem(&bytes).expect("the result should open"), report)
    }

    fn count(doc: &Document, kind: &[u8]) -> usize {
        doc.objects
            .values()
            .filter(|object| object.as_dict().is_ok_and(|dict| dict.has_type(kind)))
            .count()
    }

    /// The decoded data of a page's (only) content stream.
    fn page_text(doc: &Document, page: u32) -> Vec<u8> {
        let id = doc.get_page_contents(doc.get_pages()[&page])[0];
        doc.get_object(id)
            .unwrap()
            .as_stream()
            .unwrap()
            .decompressed_content()
            .unwrap()
    }

    fn contains(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|window| window == needle)
    }

    /// A text content long enough for Flate to make it smaller.
    fn long_content() -> Vec<u8> {
        b"BT /F1 24 Tf 72 720 Td (Test page) Tj ET\n".repeat(60)
    }

    fn resources_of_first_page(doc: &mut Document) -> &mut Dictionary {
        let page = doc.get_pages()[&1];
        let resources = doc
            .get_dictionary(page)
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_reference()
            .unwrap();
        doc.get_object_mut(resources).unwrap().as_dict_mut().unwrap()
    }

    fn catalog(doc: &mut Document) -> &mut Dictionary {
        let id = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        doc.get_object_mut(id).unwrap().as_dict_mut().unwrap()
    }

    fn image(filter: Object, content: Vec<u8>, name: &str) -> Stream {
        Stream::new(
            dictionary! {
                "Type" => "XObject",
                "Subtype" => "Image",
                "Width" => 64,
                "Height" => 48,
                "ColorSpace" => "DeviceRGB",
                "BitsPerComponent" => 8,
                "Filter" => filter,
                "Name" => name,
            },
            content,
        )
    }

    fn hex(bytes: &[u8]) -> Vec<u8> {
        let mut out: String = bytes.iter().map(|byte| format!("{:02X}", byte)).collect();
        out.push('>');
        out.into_bytes()
    }

    #[test]
    fn a_document_merged_with_itself_keeps_one_of_each() {
        let mut doc = merge::merge(vec![multi_page_document(3), multi_page_document(3)]).unwrap();
        assert_eq!(count(&doc, b"Font"), 2);

        let (out, report) = optimized(&mut doc, OptimizeOptions::default());
        assert_eq!(count(&out, b"Font"), 1);
        // Six identical page contents and the second font.
        assert!(report.deduplicated >= 6, "{:?}", report);
        assert_eq!(out.get_pages().len(), 6);
        for page in 1..=6 {
            assert_eq!(page_text(&out, page), page_text(&doc, page));
        }
    }

    #[test]
    fn orphans_go() {
        let mut doc = multi_page_document(1);
        doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
        doc.add_object(Stream::new(dictionary! {}, long_content()));
        let objects = doc.objects.len();

        let (out, report) = optimized(&mut doc, OptimizeOptions::default());
        assert_eq!(report.removed, 2, "{:?}", report);
        assert_eq!(countable(&out).len(), objects - 2);
        assert_eq!(count(&out, b"Font"), 1);
    }

    #[test]
    fn streams_without_a_filter_are_deflated() {
        let mut doc = multi_page_document(1);
        let content = doc.add_object(Stream::new(dictionary! {}, long_content()));
        let page = doc.get_pages()[&1];
        doc.get_object_mut(page)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Contents", content);

        let (out, report) = optimized(&mut doc, OptimizeOptions::default());
        let stream = out
            .get_object(out.get_page_contents(out.get_pages()[&1])[0])
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(stream.filters().unwrap(), vec![b"FlateDecode".as_ref()]);
        assert_eq!(page_text(&out, 1), long_content());
        assert!(report.recompressed >= 1, "{:?}", report);
        assert!(report.bytes_after < report.bytes_before, "{:?}", report);
    }

    #[test]
    fn old_filters_become_flate_and_photos_stay_byte_for_byte() {
        let mut doc = multi_page_document(1);
        let mut content = Stream::new(dictionary! { "Filter" => "ASCIIHexDecode" }, hex(&long_content()));
        content.allows_compression = true;
        let content = doc.add_object(content);
        let page = doc.get_pages()[&1];
        doc.get_object_mut(page)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Contents", content);
        let jpeg = doc.add_object(image("DCTDecode".into(), PHOTO.to_vec(), "Plain"));
        let chain = vec!["ASCIIHexDecode".into(), "DCTDecode".into()];
        let wrapped = doc.add_object(image(Object::Array(chain), hex(PHOTO), "Wrapped"));
        resources_of_first_page(&mut doc).set("XObject", dictionary! { "Im1" => jpeg, "Im2" => wrapped });

        let (out, report) = optimized(&mut doc, OptimizeOptions::default());
        let stream = out
            .get_object(out.get_page_contents(out.get_pages()[&1])[0])
            .unwrap()
            .as_stream()
            .unwrap();
        assert_eq!(stream.filters().unwrap(), vec![b"FlateDecode".as_ref()]);
        assert_eq!(page_text(&out, 1), long_content());
        let images: Vec<&Stream> = out
            .objects
            .values()
            .filter_map(|object| object.as_stream().ok())
            .filter(|stream| stream.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image".as_ref()))
            .collect();
        assert_eq!(images.len(), 2);
        for image in images {
            assert_eq!(image.dict.get(b"Filter").unwrap(), &Object::Name(b"DCTDecode".to_vec()));
            assert!(image.content == PHOTO, "the JPEG should be the same bytes");
        }
        assert!(report.recompressed >= 2, "{:?}", report);
    }

    #[test]
    fn thumbnails_and_private_data_go_the_xmp_stays_unless_asked() {
        let xmp = b"<x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF/></x:xmpmeta>\n".repeat(40);
        let build = || {
            let mut doc = multi_page_document(2);
            let thumb = doc.add_object(Stream::new(dictionary! {}, vec![7; 3000]));
            let metadata = doc.add_object(Stream::new(
                dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
                xmp.clone(),
            ));
            let form = doc.add_object(Stream::new(
                dictionary! {
                    "Type" => "XObject",
                    "Subtype" => "Form",
                    "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()],
                    "PieceInfo" => dictionary! { "App" => dictionary! { "Private" => "data" } },
                },
                b"0 0 10 10 re f".to_vec(),
            ));
            resources_of_first_page(&mut doc).set("XObject", dictionary! { "Fm1" => form });
            let page = doc.get_pages()[&1];
            let page = doc.get_object_mut(page).unwrap().as_dict_mut().unwrap();
            page.set("Thumb", thumb);
            page.set(
                "PieceInfo",
                dictionary! { "App" => dictionary! { "Private" => "data" } },
            );
            let catalog = catalog(&mut doc);
            catalog.set(
                "PieceInfo",
                dictionary! { "App" => dictionary! { "Private" => "data" } },
            );
            catalog.set("Metadata", metadata);
            doc
        };

        let (out, report) = optimized(&mut build(), OptimizeOptions::default());
        for object in out.objects.values() {
            let dict = match object {
                Object::Dictionary(dict) => dict,
                Object::Stream(stream) => &stream.dict,
                _ => continue,
            };
            assert!(!dict.has(b"Thumb") && !dict.has(b"PieceInfo"), "{:?}", dict);
        }
        let metadata = out.catalog().unwrap().get(b"Metadata").unwrap().as_reference().unwrap();
        let metadata = out.get_object(metadata).unwrap().as_stream().unwrap();
        // Kept, and plain as PDF/A wants it.
        assert!(!metadata.dict.has(b"Filter"));
        assert_eq!(metadata.content, xmp);
        assert_eq!(report.removed, 1, "{:?}", report);
        assert_eq!(out.get_pages().len(), 2);

        let options = OptimizeOptions {
            remove_xmp: true,
            ..OptimizeOptions::default()
        };
        let (out, report) = optimized(&mut build(), options);
        assert!(!out.catalog().unwrap().has(b"Metadata"));
        assert_eq!(report.removed, 2, "{:?}", report);
    }

    #[test]
    fn the_same_fingerprint_for_different_objects_merges_nothing() {
        let mut doc = multi_page_document(1);
        let font = |name: &str| dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => name.to_string() };
        let helvetica = doc.add_object(font("Helvetica"));
        let again = doc.add_object(font("Helvetica"));
        let times = doc.add_object(font("Times-Roman"));
        let resources = resources_of_first_page(&mut doc);
        let fonts = resources.get_mut(b"Font").unwrap().as_dict_mut().unwrap();
        fonts.set("F2", helvetica);
        fonts.set("F3", again);
        fonts.set("F4", times);

        // Everything collides: only the comparison tells them apart.
        let merged = deduplicate(&mut doc, |_| 0);
        assert_eq!(merged, 1);
        doc.prune_objects();
        assert_eq!(count(&doc, b"Font"), 3);
        let fonts = resources_of_first_page(&mut doc)
            .get(b"Font")
            .unwrap()
            .as_dict()
            .unwrap()
            .clone();
        assert_eq!(fonts.get(b"F3").unwrap(), &Object::Reference(helvetica));
        assert_eq!(fonts.get(b"F4").unwrap(), &Object::Reference(times));
    }

    #[test]
    fn restrictions_come_back_with_restore_encryption() {
        let mut doc = multi_page_document(2);
        let permissions = PdfPermissions {
            print: false,
            ..PdfPermissions::default()
        };
        crypto::encrypt(&mut doc, "padrone", "", permissions).unwrap();
        let original = saved(&mut doc);

        let (bytes, report) = optimize(&original, OptimizeOptions::default()).unwrap();
        assert!(report.encrypted);
        assert_eq!(crypto::read_permissions(&bytes).unwrap(), None);

        let mut lighter = Document::load_mem(&bytes).unwrap();
        crypto::restore_encryption(&original, &mut lighter).unwrap();
        let restored = saved(&mut lighter);
        let kept = crypto::read_permissions(&restored).unwrap().expect("encrypted again");
        assert!(!kept.print && kept.copy && kept.modify, "{:?}", kept);
        let reopened = Document::load_mem(&restored).unwrap();
        assert_eq!(reopened.get_pages().len(), 2);
        assert_eq!(page_text(&reopened, 2), page_text(&multi_page_document(2), 2));
    }

    #[test]
    fn a_file_that_needs_a_password_is_refused() {
        let mut doc = multi_page_document(1);
        crypto::encrypt(&mut doc, "padrone", "segreta", PdfPermissions::default()).unwrap();
        assert!(optimize(&saved(&mut doc), OptimizeOptions::default()).is_err());
    }

    #[test]
    fn a_signed_file_says_so() {
        let (_, plain) = optimized(&mut multi_page_document(1), OptimizeOptions::default());
        assert!(!plain.signed);

        let mut doc = multi_page_document(1);
        let signature = doc.add_object(dictionary! {
            "Type" => "Sig",
            "Filter" => "Adobe.PPKLite",
            "Contents" => Object::String(vec![0; 64], lopdf::StringFormat::Hexadecimal),
        });
        let field =
            doc.add_object(dictionary! { "FT" => "Sig", "T" => Object::string_literal("Firma"), "V" => signature });
        let parent =
            doc.add_object(dictionary! { "T" => Object::string_literal("Firme"), "Kids" => vec![field.into()] });
        catalog(&mut doc).set("AcroForm", dictionary! { "Fields" => vec![parent.into()] });

        let (out, report) = optimized(&mut doc, OptimizeOptions::default());
        assert!(report.signed);
        assert_eq!(out.get_pages().len(), 1);
    }

    #[test]
    fn whole_fonts_are_counted_subsets_not() {
        let mut doc = multi_page_document(1);
        // Bytes Flate can't shrink, so their stored size stays known.
        let mut seed = 12345u32;
        let mut noise = |len: usize| -> Vec<u8> {
            (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                    (seed >> 16) as u8
                })
                .collect()
        };
        let whole = doc.add_object(Stream::new(dictionary! {}, noise(1500)));
        let subset = doc.add_object(Stream::new(dictionary! {}, noise(700)));
        let font = |doc: &mut Document, name: &str, file: ObjectId| {
            let descriptor = doc.add_object(dictionary! {
                "Type" => "FontDescriptor",
                "FontName" => name.to_string(),
                "FontFile2" => file,
            });
            doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "TrueType",
                "BaseFont" => name.to_string(),
                "FontDescriptor" => descriptor,
            })
        };
        let arial = font(&mut doc, "Arial", whole);
        let subset_arial = font(&mut doc, "ABCDEF+Arial", subset);
        let fonts = resources_of_first_page(&mut doc)
            .get_mut(b"Font")
            .unwrap()
            .as_dict_mut()
            .unwrap();
        fonts.set("F2", arial);
        fonts.set("F3", subset_arial);

        let (_, report) = optimized(&mut doc, OptimizeOptions::default());
        assert_eq!((report.full_fonts, report.full_font_bytes), (1, 1500), "{:?}", report);
    }

    /// A zlib stream that stores `data` without compressing it, as a
    /// careless producer might.
    fn stored_zlib(data: &[u8]) -> Vec<u8> {
        assert!(data.len() <= 0xFFFF);
        let len = data.len() as u16;
        let mut out = vec![0x78, 0x01, 0x01];
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(data);
        let (mut a, mut b) = (1u32, 0u32);
        for byte in data {
            a = (a + *byte as u32) % 65521;
            b = (b + a) % 65521;
        }
        out.extend_from_slice(&((b << 16) | a).to_be_bytes());
        out
    }

    #[test]
    fn maximum_compression_deflates_flate_streams_again() {
        let build = || {
            let mut doc = multi_page_document(1);
            let content = doc.add_object(Stream::new(
                dictionary! { "Filter" => "FlateDecode" },
                stored_zlib(&long_content()),
            ));
            let page = doc.get_pages()[&1];
            doc.get_object_mut(page)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("Contents", content);
            doc
        };
        let stored = |doc: &Document| {
            let id = doc.get_page_contents(doc.get_pages()[&1])[0];
            doc.get_object(id).unwrap().as_stream().unwrap().content.len()
        };
        let loose = stored_zlib(&long_content()).len();

        let (out, _) = optimized(&mut build(), OptimizeOptions::default());
        assert_eq!(stored(&out), loose);

        let options = OptimizeOptions {
            max_compression: true,
            ..OptimizeOptions::default()
        };
        let (out, report) = optimized(&mut build(), options);
        assert!(stored(&out) < loose / 4, "{} of {}", stored(&out), loose);
        assert_eq!(page_text(&out, 1), long_content());
        assert!(report.recompressed >= 1, "{:?}", report);
    }

    #[test]
    fn saved_with_object_streams_except_a_pdfa1() {
        let (bytes, _) = optimize(&saved(&mut multi_page_document(2)), OptimizeOptions::default()).unwrap();
        assert!(contains(&bytes, b"/ObjStm"));
        assert!(contains(&bytes, b"/XRef"));

        let mut doc = multi_page_document(2);
        let xmp = b"<rdf:Description xmlns:pdfaid='http://www.aiim.org/pdfa/ns/id/'><pdfaid:part>1</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description>";
        let metadata = doc.add_object(Stream::new(
            dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
            xmp.to_vec(),
        ));
        catalog(&mut doc).set("Metadata", metadata);
        let (bytes, _) = optimize(&saved(&mut doc), OptimizeOptions::default()).unwrap();
        assert!(!contains(&bytes, b"/ObjStm"));
        assert!(contains(&bytes, b"\nxref"));
        assert_eq!(Document::load_mem(&bytes).unwrap().get_pages().len(), 2);
    }

    /// Bytes after each step, on a PDF of your choice:
    ///
    ///   PDFRS_BENCH_PDF=path/to/file.pdf cargo test --release --lib \
    ///     optimize::tests::bench -- --ignored --nocapture
    ///
    /// Each line adds a step to the one before, all saved with object
    /// streams but the first.
    #[test]
    #[ignore = "a measurement on a file of your choice, not a check"]
    fn bench() {
        use std::time::Instant;

        let Ok(path) = std::env::var("PDFRS_BENCH_PDF") else {
            eprintln!("PDFRS_BENCH_PDF not set");
            return;
        };
        let bytes = std::fs::read(&path).expect("the file should be readable");
        fn filters(doc: &mut Document) {
            convert_legacy_filters(doc);
            compress_unfiltered(doc);
        }
        fn duplicates(doc: &mut Document) {
            filters(doc);
            doc.prune_objects();
            deduplicate(doc, fingerprint);
            doc.prune_objects();
            doc.renumber_objects();
        }
        fn everything(doc: &mut Document) {
            strip(doc, false);
            duplicates(doc);
        }
        type Step = (&'static str, fn(&mut Document), bool);
        let steps: [Step; 5] = [
            ("as it is, saved again", |_| {}, false),
            ("object streams", |_| {}, true),
            ("+ old filters, deflate", filters, true),
            ("+ orphans, duplicates", duplicates, true),
            ("+ thumbnails, PieceInfo", everything, true),
        ];
        println!("{}: {} bytes", path, bytes.len());
        for (name, step, modern) in steps.iter() {
            let start = Instant::now();
            let mut doc = Document::load_mem(&bytes).expect("the file should open");
            step(&mut doc);
            let out = save(&mut doc, *modern).expect("save should succeed");
            println!(
                "{:>26}: {:>10} bytes  {:>6} ms",
                name,
                out.len(),
                start.elapsed().as_millis()
            );
        }
        for max_compression in [false, true].iter() {
            let options = OptimizeOptions {
                max_compression: *max_compression,
                ..OptimizeOptions::default()
            };
            let start = Instant::now();
            let (out, report) = optimize(&bytes, options).expect("optimize should succeed");
            let name = if *max_compression {
                "optimize, maximum"
            } else {
                "optimize"
            };
            println!(
                "{:>26}: {:>10} bytes  {:>6} ms  {:?}",
                name,
                out.len(),
                start.elapsed().as_millis(),
                report
            );
        }
    }
}
