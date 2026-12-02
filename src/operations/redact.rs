//! Redaction: what lies under the given areas is taken out of the file, not
//! just covered. Text (glyph by glyph, the rest of the line kept where it
//! was), images (the pixels under an area painted over, or the whole image
//! when it's all under one), inline images, paths wholly under an area,
//! annotations touching one; then a filled rectangle over each area, and,
//! optionally, the XMP metadata, `/PieceInfo` and `/Thumb` scrubbed. What is
//! left unreachable is pruned, and the file is written anew: no earlier
//! revision of the document survives in it.
//!
//! Areas are fractions of the page as shown (its visible part, `/Rotate`
//! applied, from the top-left corner), as annotations and crops are.
//!
//! Content is edited as bytes (see `content_scan`): operations untouched stay
//! byte for byte. A text operation with glyphs to take away is written again
//! as a `TJ` whose numbers keep every remaining glyph where it was. A Form
//! XObject with something to take away is copied for the page that draws it
//! (it may be shared), and the copy drawn instead.
//!
//! What it can't handle exactly is reported (see `Warning`), so the app can
//! say so: glyph boxes are estimated from the font's widths and, for some
//! fonts, typical ascent and descent.

use std::collections::{HashMap, HashSet};

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};

use crate::error::{PdfrsError, Result};
use crate::operations::content_scan::{replace, scan, set_page_content, Op, Operand};
use crate::operations::nup::{get_inherited_attribute, get_page_rotation, get_visible_box};
use crate::operations::text_metrics;

/// One area to redact, as fractions of the page as shown.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct RedactArea {
    pub page: u32,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// How to redact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RedactOptions {
    /// The colour the areas are filled with, RGB from 0 to 1. Black by default.
    pub fill: [f64; 3],
    /// Take away the annotations (links, notes, form widgets...) touching an area. Default true.
    pub annotations: bool,
    /// Take away the document's XMP metadata, `/PieceInfo` and page thumbnails. Default true.
    pub scrub: bool,
}

impl Default for RedactOptions {
    fn default() -> Self {
        RedactOptions {
            fill: [0.0, 0.0, 0.0],
            annotations: true,
            scrub: true,
        }
    }
}

/// What was taken away on a page.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageReport {
    pub page: u32,
    pub glyphs: usize,
    pub images: usize,
    pub inline_images: usize,
    pub paths: usize,
    pub annotations: usize,
}

/// Something redaction could not do exactly, on a page.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
pub struct Warning {
    pub page: u32,
    /// `type3` (glyph boxes estimated), `unknownCMap` (a whole text operation
    /// taken away), `vertical` (vertical text, boxes estimated), `clipText`
    /// (text used as a clip), `partialPaths` (paths partly under an area,
    /// left: the rectangle covers them), `imageDecode` (an image that could
    /// not be decoded, replaced whole), `formDepth` (Forms nested too deep,
    /// left as they are), `noFontSize` (text at size 0, taken away whole),
    /// `pattern` (a pattern's content is not looked into).
    pub kind: String,
}

/// What `redact` did.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct RedactReport {
    pub pages: Vec<PageReport>,
    pub warnings: Vec<Warning>,
}

// --- Geometry -----------------------------------------------------------

type Matrix = [f64; 6];
const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `first` then `second`: a point goes through `first`, then `second`.
fn multiply(first: Matrix, second: Matrix) -> Matrix {
    let [a, b, c, d, e, f] = first;
    let [a2, b2, c2, d2, e2, f2] = second;
    [
        a * a2 + b * c2,
        a * b2 + b * d2,
        c * a2 + d * c2,
        c * b2 + d * d2,
        e * a2 + f * c2 + e2,
        e * b2 + f * d2 + f2,
    ]
}

fn apply(m: Matrix, x: f64, y: f64) -> (f64, f64) {
    (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5])
}

/// An axis-aligned rectangle in user space.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Bounds {
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl Bounds {
    fn of(points: &[(f64, f64)]) -> Option<Bounds> {
        let first = *points.first()?;
        let mut bounds = Bounds {
            x0: first.0,
            y0: first.1,
            x1: first.0,
            y1: first.1,
        };
        for &(x, y) in &points[1..] {
            bounds.x0 = bounds.x0.min(x);
            bounds.y0 = bounds.y0.min(y);
            bounds.x1 = bounds.x1.max(x);
            bounds.y1 = bounds.y1.max(y);
        }
        [bounds.x0, bounds.y0, bounds.x1, bounds.y1]
            .iter()
            .all(|v| v.is_finite())
            .then_some(bounds)
    }

    /// The box `m` makes of the unit square (an image, a glyph's box).
    fn of_box(m: Matrix, x0: f64, y0: f64, x1: f64, y1: f64) -> Option<Bounds> {
        Bounds::of(&[apply(m, x0, y0), apply(m, x1, y0), apply(m, x1, y1), apply(m, x0, y1)])
    }

    fn overlap(&self, other: &Bounds) -> (f64, f64) {
        (
            (self.x1.min(other.x1) - self.x0.max(other.x0)).max(0.0),
            (self.y1.min(other.y1) - self.y0.max(other.y0)).max(0.0),
        )
    }

    fn intersects(&self, other: &Bounds) -> bool {
        let (w, h) = self.overlap(other);
        w > 0.0 && h > 0.0
    }

    fn inside(&self, other: &Bounds) -> bool {
        self.x0 >= other.x0 - 0.01
            && self.y0 >= other.y0 - 0.01
            && self.x1 <= other.x1 + 0.01
            && self.y1 <= other.y1 + 0.01
    }

    fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x0 && x <= self.x1 && y >= self.y0 && y <= self.y1
    }
}

/// An area of the page as shown → user space.
fn area_bounds(doc: &Document, page_id: ObjectId, page: u32, area: &RedactArea) -> Result<Bounds> {
    let visible = get_visible_box(doc, page_id, page)?;
    let rotation = get_page_rotation(doc, page_id);
    let corners = [
        crate::operations::crop::to_user(visible, rotation, area.x, area.y),
        crate::operations::crop::to_user(visible, rotation, area.x + area.width, area.y + area.height),
    ];
    Bounds::of(&corners).ok_or_else(|| PdfrsError::InvalidArgument("area non valida".into()))
}

// --- Fonts ----------------------------------------------------------------

/// What the interpreter needs of a font: how its strings split into codes,
/// how wide each is, how tall a line is.
struct FontInfo {
    /// Bytes per code: 1 for simple fonts, 2 for Type0.
    bytes: usize,
    /// Width of a code, in 1/1000 of the font size.
    widths: HashMap<u32, f64>,
    default_width: f64,
    /// Glyph box from the baseline, in 1/1000 of the font size.
    descent: f64,
    ascent: f64,
    /// Codes can't be told apart reliably (an unknown CMap): a whole
    /// operation goes when any of it is touched.
    unknown_codes: bool,
    type3: bool,
    vertical: bool,
}

impl FontInfo {
    fn fallback() -> FontInfo {
        FontInfo {
            bytes: 1,
            widths: HashMap::new(),
            default_width: 500.0,
            descent: -200.0,
            ascent: 800.0,
            unknown_codes: false,
            type3: false,
            vertical: false,
        }
    }

    fn width(&self, code: u32) -> f64 {
        self.widths.get(&code).copied().unwrap_or(self.default_width)
    }
}

fn deref<'a>(doc: &'a Document, object: &'a Object) -> &'a Object {
    match object {
        Object::Reference(id) => doc.get_object(*id).unwrap_or(object),
        other => other,
    }
}

fn number(doc: &Document, object: &Object) -> Option<f64> {
    match deref(doc, object) {
        Object::Integer(i) => Some(*i as f64),
        Object::Real(r) => Some(*r as f64),
        _ => None,
    }
}

fn name_of(doc: &Document, object: &Object) -> Option<Vec<u8>> {
    match deref(doc, object) {
        Object::Name(name) => Some(name.clone()),
        _ => None,
    }
}

fn read_font(doc: &Document, font: &Dictionary) -> FontInfo {
    let mut info = FontInfo::fallback();
    let subtype = font
        .get(b"Subtype")
        .ok()
        .and_then(|o| name_of(doc, o))
        .unwrap_or_default();
    let descriptor = |dict: &Dictionary| -> Option<Dictionary> {
        match deref(doc, dict.get(b"FontDescriptor").ok()?) {
            Object::Dictionary(d) => Some(d.clone()),
            _ => None,
        }
    };
    let apply_descriptor = |info: &mut FontInfo, descriptor: Option<Dictionary>| {
        if let Some(d) = descriptor {
            if let Some(ascent) = d.get(b"Ascent").ok().and_then(|o| number(doc, o)) {
                if ascent > 100.0 && ascent < 2000.0 {
                    info.ascent = ascent;
                }
            }
            if let Some(descent) = d.get(b"Descent").ok().and_then(|o| number(doc, o)) {
                if descent < 0.0 && descent > -1000.0 {
                    info.descent = descent;
                }
            }
            if let Some(missing) = d.get(b"MissingWidth").ok().and_then(|o| number(doc, o)) {
                info.default_width = missing;
            }
        }
    };

    if subtype == b"Type0" {
        info.bytes = 2;
        info.default_width = 1000.0;
        let encoding = font.get(b"Encoding").ok().map(|o| deref(doc, o));
        match encoding.and_then(|o| o.as_name().ok()) {
            Some(b"Identity-H") => {}
            Some(b"Identity-V") => info.vertical = true,
            _ => info.unknown_codes = true,
        }
        let descendant = font
            .get(b"DescendantFonts")
            .ok()
            .map(|o| deref(doc, o))
            .and_then(|o| o.as_array().ok())
            .and_then(|a| a.first())
            .map(|o| deref(doc, o))
            .and_then(|o| o.as_dict().ok());
        if let Some(cid) = descendant {
            if let Some(dw) = cid.get(b"DW").ok().and_then(|o| number(doc, o)) {
                info.default_width = dw;
            }
            if let Some(Object::Array(w)) = cid.get(b"W").ok().map(|o| deref(doc, o)) {
                let mut i = 0;
                while i < w.len() {
                    let Some(first) = number(doc, &w[i]) else { break };
                    match w.get(i + 1).map(|o| deref(doc, o)) {
                        Some(Object::Array(list)) => {
                            for (k, width) in list.iter().enumerate() {
                                if let Some(width) = number(doc, width) {
                                    info.widths.insert(first as u32 + k as u32, width);
                                }
                            }
                            i += 2;
                        }
                        Some(last) => {
                            let (Some(last), Some(width)) =
                                (number(doc, last), w.get(i + 2).and_then(|o| number(doc, o)))
                            else {
                                break;
                            };
                            for code in first as u32..=(last as u32).min(first as u32 + 65_535) {
                                info.widths.insert(code, width);
                            }
                            i += 3;
                        }
                        None => break,
                    }
                }
            }
            apply_descriptor(&mut info, descriptor(cid));
        }
        return info;
    }

    // Simple fonts: /Widths from /FirstChar, or the standard 14's.
    let first = font.get(b"FirstChar").ok().and_then(|o| number(doc, o)).unwrap_or(0.0) as u32;
    let scale = if subtype == b"Type3" {
        info.type3 = true;
        // Type3 widths are in glyph space: the font matrix takes them to text space.
        font.get(b"FontMatrix")
            .ok()
            .map(|o| deref(doc, o))
            .and_then(|o| o.as_array().ok())
            .and_then(|m| m.first())
            .and_then(|a| number(doc, a))
            .map(|a| a * 1000.0)
            .unwrap_or(1.0)
    } else {
        1.0
    };
    if let Some(Object::Array(widths)) = font.get(b"Widths").ok().map(|o| deref(doc, o)) {
        for (k, width) in widths.iter().enumerate() {
            if let Some(width) = number(doc, width) {
                info.widths.insert(first + k as u32, width * scale);
            }
        }
    } else {
        let base = font
            .get(b"BaseFont")
            .ok()
            .and_then(|o| name_of(doc, o))
            .unwrap_or_default();
        let base = String::from_utf8_lossy(&base).to_string();
        let base = base.split('+').next_back().unwrap_or(&base).to_string();
        let table: Option<&[u16; 224]> = if base.starts_with("Courier") {
            info.default_width = 600.0;
            None
        } else if base.starts_with("Times") {
            Some(match (base.contains("Bold"), base.contains("Italic")) {
                (true, true) => &text_metrics::TIMES_BOLD_ITALIC,
                (true, false) => &text_metrics::TIMES_BOLD,
                (false, true) => &text_metrics::TIMES_ITALIC,
                (false, false) => &text_metrics::TIMES_ROMAN,
            })
        } else if base.starts_with("Helvetica") || base.starts_with("Arial") {
            Some(if base.contains("Bold") {
                &text_metrics::HELVETICA_BOLD
            } else {
                &text_metrics::HELVETICA
            })
        } else {
            None
        };
        if let Some(table) = table {
            for (k, width) in table.iter().enumerate() {
                info.widths.insert(32 + k as u32, *width as f64);
            }
            info.default_width = 500.0;
        }
    }
    if let Some(Object::Array(bbox)) = font.get(b"FontBBox").ok().map(|o| deref(doc, o)) {
        if info.type3 && bbox.len() == 4 {
            if let (Some(y0), Some(y1)) = (number(doc, &bbox[1]), number(doc, &bbox[3])) {
                info.descent = (y0 * scale).min(0.0);
                info.ascent = (y1 * scale).max(100.0);
            }
        }
    }
    apply_descriptor(&mut info, descriptor(font));
    info
}

// --- Resources ------------------------------------------------------------

fn sub_dict(doc: &Document, resources: &Dictionary, key: &[u8]) -> Option<Dictionary> {
    match deref(doc, resources.get(key).ok()?) {
        Object::Dictionary(d) => Some(d.clone()),
        _ => None,
    }
}

fn resource(
    doc: &Document,
    resources: &Dictionary,
    category: &[u8],
    name: &[u8],
) -> Option<(Option<ObjectId>, Object)> {
    let dict = sub_dict(doc, resources, category)?;
    let object = dict.get(name).ok()?;
    match object {
        Object::Reference(id) => Some((Some(*id), doc.get_object(*id).ok()?.clone())),
        other => Some((None, other.clone())),
    }
}

// --- The interpreter --------------------------------------------------------

/// What happened in one content stream (a page's, or a Form's).
#[derive(Default)]
struct StreamResult {
    /// Byte edits to the stream.
    edits: Vec<(std::ops::Range<usize>, Vec<u8>)>,
    /// XObjects to draw instead: (new resource name, object).
    replaced: Vec<(Vec<u8>, ObjectId)>,
    /// The names they replaced: dropped from the resources if nothing draws them any more.
    old_names: HashSet<Vec<u8>>,
}

struct Redactor<'a> {
    doc: &'a mut Document,
    areas: Vec<Bounds>,
    page: u32,
    report: PageReport,
    warnings: HashSet<String>,
    /// Images to paint over: (object, matrix it's drawn with).
    images: Vec<(ObjectId, Matrix)>,
    next_name: usize,
}

#[derive(Clone)]
struct TextState {
    font: Option<std::rc::Rc<FontInfo>>,
    size: f64,
    char_spacing: f64,
    word_spacing: f64,
    scale: f64,
    leading: f64,
    rise: f64,
    render: i64,
}

impl<'a> Redactor<'a> {
    fn warn(&mut self, kind: &str) {
        self.warnings.insert(kind.to_string());
    }

    /// Whether a glyph box counts as under an area: at least a third of it
    /// across and a third of it up (better one glyph too many than too few).
    fn glyph_hit(&self, glyph: &Bounds) -> bool {
        let (gw, gh) = (glyph.x1 - glyph.x0, glyph.y1 - glyph.y0);
        self.areas.iter().any(|area| {
            let (w, h) = glyph.overlap(area);
            w > 0.0 && h > 0.0 && w >= gw / 3.0 && h >= gh / 3.0
        })
    }

    fn fresh_name(&mut self) -> Vec<u8> {
        self.next_name += 1;
        format!("Rdc{}", self.next_name).into_bytes()
    }

    /// Interprets `content`, drawn with `ctm`, its names looked up in
    /// `resources`. `depth`: how deep in Forms; `forms`: the Forms being
    /// drawn, against cycles.
    fn interpret(
        &mut self,
        content: &[u8],
        resources: &Dictionary,
        ctm: Matrix,
        depth: usize,
        forms: &mut Vec<ObjectId>,
    ) -> StreamResult {
        let ops = scan(content);
        let mut result = StreamResult::default();
        let mut fonts: HashMap<Vec<u8>, std::rc::Rc<FontInfo>> = HashMap::new();
        let mut stack: Vec<(Matrix, TextState)> = Vec::new();
        let mut ctm = ctm;
        let mut text = TextState {
            font: None,
            size: 0.0,
            char_spacing: 0.0,
            word_spacing: 0.0,
            scale: 1.0,
            leading: 0.0,
            rise: 0.0,
            render: 0,
        };
        let mut tm = IDENTITY;
        let mut tlm = IDENTITY;
        // Path under construction: its first operation and its points.
        let mut path_start: Option<usize> = None;
        let mut path_points: Vec<(f64, f64)> = Vec::new();
        let mut path_clips = false;
        // Marked content: (operation index, carries a replacement text) per level.
        let mut marked: Vec<(usize, bool)> = Vec::new();
        let mut marked_hit: HashSet<usize> = HashSet::new();

        let nums = |op: &Op| -> Vec<f64> {
            op.operands
                .iter()
                .filter_map(|o| match o {
                    Operand::Number(n) => Some(*n),
                    _ => None,
                })
                .collect()
        };

        for (index, op) in ops.iter().enumerate() {
            let n = nums(op);
            match op.operator.as_str() {
                "q" => stack.push((ctm, text.clone())),
                "Q" => {
                    if let Some((saved, saved_text)) = stack.pop() {
                        ctm = saved;
                        text = saved_text;
                    }
                }
                "cm" if n.len() == 6 => ctm = multiply([n[0], n[1], n[2], n[3], n[4], n[5]], ctm),
                "BT" => {
                    tm = IDENTITY;
                    tlm = IDENTITY;
                }
                "Tf" => {
                    if let (Some(Operand::Name(name)), Some(size)) = (op.operands.first(), n.first()) {
                        text.size = *size;
                        let info = fonts.entry(name.clone()).or_insert_with(|| {
                            let font = resource(self.doc, resources, b"Font", name)
                                .and_then(|(_, o)| o.as_dict().ok().cloned());
                            std::rc::Rc::new(font.map(|f| read_font(self.doc, &f)).unwrap_or_else(FontInfo::fallback))
                        });
                        text.font = Some(info.clone());
                    }
                }
                "Tc" if !n.is_empty() => text.char_spacing = n[0],
                "Tw" if !n.is_empty() => text.word_spacing = n[0],
                "Tz" if !n.is_empty() => text.scale = n[0] / 100.0,
                "TL" if !n.is_empty() => text.leading = n[0],
                "Ts" if !n.is_empty() => text.rise = n[0],
                "Tr" if !n.is_empty() => text.render = n[0] as i64,
                "Td" if n.len() == 2 => {
                    tlm = multiply([1.0, 0.0, 0.0, 1.0, n[0], n[1]], tlm);
                    tm = tlm;
                }
                "TD" if n.len() == 2 => {
                    text.leading = -n[1];
                    tlm = multiply([1.0, 0.0, 0.0, 1.0, n[0], n[1]], tlm);
                    tm = tlm;
                }
                "Tm" if n.len() == 6 => {
                    tlm = [n[0], n[1], n[2], n[3], n[4], n[5]];
                    tm = tlm;
                }
                "T*" => {
                    tlm = multiply([1.0, 0.0, 0.0, 1.0, 0.0, -text.leading], tlm);
                    tm = tlm;
                }
                "Tj" | "TJ" | "'" | "\"" => {
                    let mut prefix = Vec::new();
                    if op.operator == "'" || op.operator == "\"" {
                        if op.operator == "\"" && n.len() >= 2 {
                            text.word_spacing = n[0];
                            text.char_spacing = n[1];
                            prefix.extend_from_slice(format!("{} Tw {} Tc ", fmt(n[0]), fmt(n[1])).as_bytes());
                        }
                        prefix.extend_from_slice(b"T* ");
                        tlm = multiply([1.0, 0.0, 0.0, 1.0, 0.0, -text.leading], tlm);
                        tm = tlm;
                    }
                    let elements: Vec<Operand> = match op.operands.last() {
                        Some(Operand::Array(items)) => items.clone(),
                        Some(other @ Operand::String(_)) => vec![other.clone()],
                        _ => continue,
                    };
                    let (rewritten, removed) = self.show(&elements, &mut tm, &text, ctm);
                    if removed > 0 {
                        self.report.glyphs += removed;
                        if text.render == 7 {
                            self.warn("clipText");
                        }
                        for (level, (_, carries)) in marked.iter().enumerate() {
                            if *carries {
                                marked_hit.insert(level);
                            }
                        }
                        let mut bytes = prefix;
                        bytes.extend_from_slice(&rewritten);
                        result.edits.push((op.span.clone(), bytes));
                    }
                }
                "BDC" => {
                    let raw = &content[op.span.clone()];
                    let carries = ["/ActualText", "/Alt", "/E "]
                        .iter()
                        .any(|key| raw.windows(key.len()).any(|window| window == key.as_bytes()));
                    marked.push((index, carries));
                }
                "BMC" => marked.push((index, false)),
                "EMC" => {
                    let level = marked.len().saturating_sub(1);
                    if let Some((at, _)) = marked.pop() {
                        if marked_hit.remove(&level) {
                            // The text it stood for is gone: so goes the
                            // replacement text that would read it back.
                            let tag = match ops[at].operands.first() {
                                Some(Operand::Name(name)) => name.clone(),
                                _ => b"Span".to_vec(),
                            };
                            let mut bytes = b"/".to_vec();
                            bytes.extend_from_slice(&tag);
                            bytes.extend_from_slice(b" BMC");
                            result.edits.push((ops[at].span.clone(), bytes));
                        }
                    }
                }
                "m" | "l" | "c" | "v" | "y" | "re" | "h" => {
                    if path_start.is_none() {
                        path_start = Some(index);
                        path_points.clear();
                        path_clips = false;
                    }
                    if op.operator == "re" && n.len() == 4 {
                        let (x, y, w, h) = (n[0], n[1], n[2], n[3]);
                        for (px, py) in [(x, y), (x + w, y), (x + w, y + h), (x, y + h)] {
                            path_points.push(apply(ctm, px, py));
                        }
                    } else {
                        for [x, y] in n.as_chunks::<2>().0 {
                            path_points.push(apply(ctm, *x, *y));
                        }
                    }
                }
                "W" | "W*" => path_clips = true,
                "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n" => {
                    if let Some(start) = path_start.take() {
                        let painted = op.operator != "n";
                        if painted && !path_clips {
                            if let Some(bounds) = Bounds::of(&path_points) {
                                if self.areas.iter().any(|area| bounds.inside(area)) {
                                    self.report.paths += 1;
                                    result.edits.push((ops[start].span.start..op.span.end, Vec::new()));
                                } else if self.areas.iter().any(|area| bounds.intersects(area)) {
                                    self.warn("partialPaths");
                                }
                            }
                        }
                    }
                }
                "BI" => {
                    if let Some(bounds) = Bounds::of_box(ctm, 0.0, 0.0, 1.0, 1.0) {
                        if self.areas.iter().any(|area| bounds.intersects(area)) {
                            self.report.inline_images += 1;
                            result.edits.push((op.span.clone(), Vec::new()));
                        }
                    }
                }
                "Do" => {
                    let Some(Operand::Name(name)) = op.operands.first() else {
                        continue;
                    };
                    let Some((id, object)) = resource(self.doc, resources, b"XObject", name) else {
                        continue;
                    };
                    let Ok(stream) = object.as_stream() else { continue };
                    let subtype = stream
                        .dict
                        .get(b"Subtype")
                        .ok()
                        .and_then(|o| name_of(self.doc, o))
                        .unwrap_or_default();
                    if subtype == b"Image" {
                        let Some(bounds) = Bounds::of_box(ctm, 0.0, 0.0, 1.0, 1.0) else {
                            continue;
                        };
                        if !self.areas.iter().any(|area| bounds.intersects(area)) {
                            continue;
                        }
                        // A copy, painted over: drawn here instead of the original.
                        let copy = self.doc.add_object(Object::Stream(stream.clone()));
                        let new_name = self.fresh_name();
                        result.replaced.push((new_name.clone(), copy));
                        result.old_names.insert(name.clone());
                        result.edits.push((op.span.clone(), do_operation(&new_name)));
                        self.images.push((copy, ctm));
                        self.report.images += 1;
                    } else if subtype == b"Form" {
                        if depth >= 12 || id.is_some_and(|id| forms.contains(&id)) {
                            self.warn("formDepth");
                            continue;
                        }
                        let matrix = stream
                            .dict
                            .get(b"Matrix")
                            .ok()
                            .map(|o| deref(self.doc, o))
                            .and_then(|o| o.as_array().ok())
                            .map(|a| a.iter().filter_map(|v| number(self.doc, v)).collect::<Vec<_>>())
                            .filter(|v| v.len() == 6)
                            .map(|v| [v[0], v[1], v[2], v[3], v[4], v[5]])
                            .unwrap_or(IDENTITY);
                        let form_resources = stream
                            .dict
                            .get(b"Resources")
                            .ok()
                            .map(|o| deref(self.doc, o))
                            .and_then(|o| o.as_dict().ok().cloned())
                            .unwrap_or_else(|| resources.clone());
                        let content = stream.decompressed_content().unwrap_or_else(|_| stream.content.clone());
                        let mut dict = stream.dict.clone();
                        if let Some(id) = id {
                            forms.push(id);
                        }
                        let inner = self.interpret(&content, &form_resources, multiply(matrix, ctm), depth + 1, forms);
                        if id.is_some() {
                            forms.pop();
                        }
                        if inner.edits.is_empty() && inner.replaced.is_empty() {
                            continue;
                        }
                        // A copy of the Form for this drawing: the original may be drawn elsewhere.
                        let edited = replace(&content, &inner.edits);
                        let mut new_resources = form_resources.clone();
                        add_xobjects(self.doc, &mut new_resources, &inner.replaced);
                        drop_unused_xobjects(self.doc, &mut new_resources, &inner.old_names, &edited);
                        dict.set("Resources", new_resources);
                        dict.remove(b"Filter");
                        dict.remove(b"DecodeParms");
                        let mut copy = Stream::new(dict, edited);
                        let _ = copy.compress();
                        let copy_id = self.doc.add_object(copy);
                        let new_name = self.fresh_name();
                        result.replaced.push((new_name.clone(), copy_id));
                        result.old_names.insert(name.clone());
                        result.edits.push((op.span.clone(), do_operation(&new_name)));
                    }
                }
                _ => {}
            }
        }
        result
    }

    /// Shows `elements` (strings and `TJ` numbers): moves `tm` along as a
    /// reader would, and gives back the operation as a `TJ` with the glyphs
    /// under an area taken out, and how many were.
    fn show(&mut self, elements: &[Operand], tm: &mut Matrix, text: &TextState, ctm: Matrix) -> (Vec<u8>, usize) {
        let font = text
            .font
            .clone()
            .unwrap_or_else(|| std::rc::Rc::new(FontInfo::fallback()));
        if font.type3 {
            self.warn("type3");
        }
        if font.vertical {
            self.warn("vertical");
        }
        let size = text.size;
        let mut out: Vec<TjPart> = Vec::new();
        let mut removed = 0usize;
        let mut any_hit = false;
        let mut all_codes = 0usize;
        for element in elements {
            match element {
                Operand::Number(adjust) => {
                    out.push(TjPart::Number(*adjust));
                    let tx = -adjust / 1000.0 * size * text.scale;
                    *tm = multiply([1.0, 0.0, 0.0, 1.0, tx, 0.0], *tm);
                }
                Operand::String(bytes) => {
                    for code_bytes in bytes.chunks(font.bytes) {
                        let code = code_bytes.iter().fold(0u32, |acc, b| acc * 256 + *b as u32);
                        all_codes += 1;
                        let w0 = font.width(code) / 1000.0;
                        let space = font.bytes == 1 && code == 32;
                        let advance =
                            (w0 * size + text.char_spacing + if space { text.word_spacing } else { 0.0 }) * text.scale;
                        let render = multiply([size * text.scale, 0.0, 0.0, size, 0.0, text.rise], multiply(*tm, ctm));
                        let hit = Bounds::of_box(render, 0.0, font.descent / 1000.0, w0.max(0.0), font.ascent / 1000.0)
                            .is_some_and(|glyph| self.glyph_hit(&glyph));
                        if hit {
                            any_hit = true;
                            removed += 1;
                            // Where the glyph was, a move as far as it would have gone.
                            if size.abs() > 1e-9 {
                                out.push(TjPart::Number(
                                    -(w0 * size + text.char_spacing + if space { text.word_spacing } else { 0.0 })
                                        * 1000.0
                                        / size,
                                ));
                            }
                        } else {
                            match out.last_mut() {
                                Some(TjPart::Codes(codes)) => codes.extend_from_slice(code_bytes),
                                _ => out.push(TjPart::Codes(code_bytes.to_vec())),
                            }
                        }
                        *tm = multiply([1.0, 0.0, 0.0, 1.0, advance, 0.0], *tm);
                    }
                }
                _ => {}
            }
        }
        if !any_hit {
            return (Vec::new(), 0);
        }
        if font.unknown_codes || size.abs() <= 1e-9 {
            // Codes that can't be told apart, or nothing to measure with:
            // the whole operation goes.
            self.warn(if font.unknown_codes {
                "unknownCMap"
            } else {
                "noFontSize"
            });
            return (Vec::new(), all_codes);
        }
        let mut bytes = b"[".to_vec();
        for part in out {
            match part {
                TjPart::Codes(codes) => {
                    bytes.push(b'<');
                    for b in codes {
                        bytes.extend_from_slice(format!("{:02X}", b).as_bytes());
                    }
                    bytes.push(b'>');
                }
                TjPart::Number(n) => {
                    bytes.push(b' ');
                    bytes.extend_from_slice(fmt(n).as_bytes());
                    bytes.push(b' ');
                }
            }
        }
        bytes.extend_from_slice(b"] TJ");
        (bytes, removed)
    }
}

enum TjPart {
    Codes(Vec<u8>),
    Number(f64),
}

/// A number as written in a content stream: no exponent, trailing zeros trimmed.
fn fmt(n: f64) -> String {
    let text = format!("{:.4}", n);
    let text = text.trim_end_matches('0').trim_end_matches('.').to_string();
    if text == "-0" || text.is_empty() {
        "0".into()
    } else {
        text
    }
}

fn do_operation(name: &[u8]) -> Vec<u8> {
    let mut bytes = b"/".to_vec();
    bytes.extend_from_slice(name);
    bytes.extend_from_slice(b" Do");
    bytes
}

/// Adds `items` to the `/XObject` of `resources`, turning that into a
/// dictionary of its own first (it may be shared).
fn add_xobjects(doc: &Document, resources: &mut Dictionary, items: &[(Vec<u8>, ObjectId)]) {
    if items.is_empty() {
        return;
    }
    let mut xobjects = sub_dict(doc, resources, b"XObject").unwrap_or_default();
    for (name, id) in items {
        xobjects.set(name.clone(), Object::Reference(*id));
    }
    resources.set("XObject", xobjects);
}

/// Drops from the `/XObject` of `resources` the names in `old` that `content`
/// no longer draws: the originals of what was redacted, so they can be
/// pruned (unless something else still uses them).
fn drop_unused_xobjects(doc: &Document, resources: &mut Dictionary, old: &HashSet<Vec<u8>>, content: &[u8]) {
    if old.is_empty() {
        return;
    }
    let drawn: HashSet<Vec<u8>> = scan(content)
        .into_iter()
        .filter(|op| op.operator == "Do")
        .filter_map(|op| match op.operands.first() {
            Some(Operand::Name(name)) => Some(name.clone()),
            _ => None,
        })
        .collect();
    let mut xobjects = sub_dict(doc, resources, b"XObject").unwrap_or_default();
    for name in old {
        if !drawn.contains(name) {
            xobjects.remove(name);
        }
    }
    resources.set("XObject", xobjects);
}

/// Paints over the pixels of each image under the areas: decoded, filled,
/// written back losslessly (with its soft mask, if it has transparency).
fn paint_images(
    doc: &mut Document,
    images: &[(ObjectId, Matrix)],
    areas: &HashMap<u32, Vec<Bounds>>,
    page_of: &HashMap<ObjectId, u32>,
    fill: [f64; 3],
    warnings: &mut HashSet<(u32, String)>,
) -> Result<()> {
    if images.is_empty() {
        return Ok(());
    }
    let wanted: HashSet<ObjectId> = images.iter().map(|(id, _)| *id).collect();
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).map_err(PdfrsError::Save)?;
    let decoded = crate::operations::image_edit::decode_all(&bytes, &wanted)?;
    let colour = [
        (fill[0] * 255.0) as u8,
        (fill[1] * 255.0) as u8,
        (fill[2] * 255.0) as u8,
    ];
    for (id, matrix) in images {
        let page = page_of.get(id).copied().unwrap_or(0);
        let page_areas = areas.get(&page).cloned().unwrap_or_default();
        let whole = Bounds::of_box(*matrix, 0.0, 0.0, 1.0, 1.0).is_some_and(|b| page_areas.iter().any(|a| b.inside(a)));
        let image = match decoded.get(id) {
            Some(image) if !whole => {
                let mut rgba = image.to_rgba8();
                let (width, height) = rgba.dimensions();
                for py in 0..height {
                    for px in 0..width {
                        // The pixel's centre: image space has y up, rows go down.
                        let u = (px as f64 + 0.5) / width as f64;
                        let v = 1.0 - (py as f64 + 0.5) / height as f64;
                        let (x, y) = apply(*matrix, u, v);
                        if page_areas.iter().any(|a| a.contains(x, y)) {
                            rgba.put_pixel(px, py, image::Rgba([colour[0], colour[1], colour[2], 255]));
                        }
                    }
                }
                image::DynamicImage::ImageRgba8(rgba)
            }
            other => {
                if other.is_none() && !whole {
                    warnings.insert((page, "imageDecode".into()));
                }
                // All of it under an area, or not decodable: one pixel of the fill.
                image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(1, 1, image::Rgb(colour)))
            }
        };
        let (stream, mask) = crate::operations::image_edit::encode(&image, None)?;
        let mut stream = stream;
        if let Some(mask) = mask {
            let mask_id = doc.add_object(mask);
            stream.dict.set("SMask", mask_id);
        }
        doc.objects.insert(*id, Object::Stream(stream));
    }
    Ok(())
}

/// Takes away what lies under `areas` (see the top of this file).
pub fn redact(bytes: &[u8], areas: &[RedactArea], options: &RedactOptions) -> Result<(Document, RedactReport)> {
    let mut doc = Document::load_mem(bytes)?;
    let pages = doc.get_pages();
    let mut by_page: HashMap<u32, Vec<Bounds>> = HashMap::new();
    for area in areas {
        let page_id = *pages.get(&area.page).ok_or(PdfrsError::PageNotFound(area.page))?;
        let values = [area.x, area.y, area.width, area.height];
        if values.iter().any(|v| !v.is_finite()) || area.width <= 0.0 || area.height <= 0.0 {
            return Err(PdfrsError::InvalidArgument(format!(
                "area da oscurare non valida: {:?}",
                area
            )));
        }
        let bounds = area_bounds(&doc, page_id, area.page, area)?;
        by_page.entry(area.page).or_default().push(bounds);
    }

    let mut report = RedactReport::default();
    let mut warnings: HashSet<(u32, String)> = HashSet::new();
    let mut images: Vec<(ObjectId, Matrix)> = Vec::new();
    let mut page_of: HashMap<ObjectId, u32> = HashMap::new();
    let mut numbers: Vec<u32> = by_page.keys().copied().collect();
    numbers.sort_unstable();
    for page in numbers {
        let page_id = pages[&page];
        let page_areas = by_page[&page].clone();
        // The page's own resources, so a new XObject name changes only this page.
        let resources = get_inherited_attribute(&doc, page_id, b"Resources")
            .and_then(|o| deref(&doc, &o).as_dict().ok().cloned())
            .unwrap_or_default();
        let content = doc.get_page_content(page_id);
        let mut redactor = Redactor {
            doc: &mut doc,
            areas: page_areas.clone(),
            page,
            report: PageReport {
                page,
                ..PageReport::default()
            },
            warnings: HashSet::new(),
            images: Vec::new(),
            next_name: 0,
        };
        let result = redactor.interpret(&content, &resources, IDENTITY, 0, &mut Vec::new());
        let mut page_report = redactor.report;
        let page_warnings = std::mem::take(&mut redactor.warnings);
        let page_images = std::mem::take(&mut redactor.images);
        let page_number = redactor.page;
        for (id, _) in &page_images {
            page_of.insert(*id, page_number);
        }
        images.extend(page_images);
        for kind in page_warnings {
            warnings.insert((page, kind));
        }

        let edited = replace(&content, &result.edits);
        let mut new_resources = resources.clone();
        add_xobjects(&doc, &mut new_resources, &result.replaced);
        drop_unused_xobjects(&doc, &mut new_resources, &result.old_names, &edited);
        // Everything, then the filled rectangles over it.
        let mut out = b"q\n".to_vec();
        out.extend_from_slice(&edited);
        out.extend_from_slice(b"\nQ\nq ");
        out.extend_from_slice(
            format!(
                "{} {} {} rg",
                fmt(options.fill[0]),
                fmt(options.fill[1]),
                fmt(options.fill[2])
            )
            .as_bytes(),
        );
        for area in &page_areas {
            out.extend_from_slice(
                format!(
                    " {} {} {} {} re",
                    fmt(area.x0),
                    fmt(area.y0),
                    fmt(area.x1 - area.x0),
                    fmt(area.y1 - area.y0)
                )
                .as_bytes(),
            );
        }
        out.extend_from_slice(b" f Q\n");
        doc.get_object_mut(page_id)?
            .as_dict_mut()?
            .set("Resources", new_resources);
        set_page_content(&mut doc, page_id, out)?;

        if options.annotations {
            page_report.annotations = remove_annotations(&mut doc, page_id, &page_areas);
        }
        report.pages.push(page_report);
    }

    paint_images(&mut doc, &images, &by_page, &page_of, options.fill, &mut warnings)?;

    if options.scrub {
        scrub(&mut doc);
    }
    doc.prune_objects();

    let mut warnings: Vec<Warning> = warnings
        .into_iter()
        .map(|(page, kind)| Warning { page, kind })
        .collect();
    warnings.sort_by(|a, b| (a.page, &a.kind).cmp(&(b.page, &b.kind)));
    report.warnings = warnings;
    Ok((doc, report))
}

/// Takes away the annotations whose `/Rect` touches an area, their popups,
/// and the form fields left without a widget; how many went.
fn remove_annotations(doc: &mut Document, page_id: ObjectId, areas: &[Bounds]) -> usize {
    let Some(annots) = doc
        .get_dictionary(page_id)
        .ok()
        .and_then(|page| page.get(b"Annots").ok().cloned())
        .and_then(|o| deref(doc, &o).as_array().ok().cloned())
    else {
        return 0;
    };
    let mut gone: HashSet<ObjectId> = HashSet::new();
    let mut kept = Vec::new();
    for annot in &annots {
        let rect = deref(doc, annot)
            .as_dict()
            .ok()
            .and_then(|d| d.get(b"Rect").ok())
            .and_then(|r| deref(doc, r).as_array().ok())
            .map(|r| r.iter().filter_map(|v| number(doc, v)).collect::<Vec<_>>());
        let touches = match rect.as_deref() {
            Some([x0, y0, x1, y1]) => {
                Bounds::of(&[(*x0, *y0), (*x1, *y1)]).is_some_and(|b| areas.iter().any(|a| b.intersects(a)))
            }
            _ => false,
        };
        if touches {
            if let Object::Reference(id) = annot {
                gone.insert(*id);
            }
        } else {
            kept.push(annot.clone());
        }
    }
    // Popups of the ones gone go too.
    let kept: Vec<Object> = kept
        .into_iter()
        .filter(|annot| {
            let parent = deref(doc, annot)
                .as_dict()
                .ok()
                .and_then(|d| d.get(b"Parent").ok())
                .and_then(|p| p.as_reference().ok());
            !parent.is_some_and(|p| gone.contains(&p))
        })
        .collect();
    let removed = annots.len() - kept.len();
    if removed == 0 {
        return 0;
    }
    if let Ok(page) = doc.get_object_mut(page_id).and_then(Object::as_dict_mut) {
        page.set("Annots", kept);
    }
    // Form fields: a widget gone is taken out of /AcroForm /Fields and of its parent's /Kids.
    if let Ok(acro_id) = doc
        .catalog()
        .and_then(|c| c.get(b"AcroForm"))
        .and_then(Object::as_reference)
    {
        if let Ok(form) = doc.get_object_mut(acro_id).and_then(Object::as_dict_mut) {
            if let Ok(Object::Array(fields)) = form.get_mut(b"Fields") {
                fields.retain(|f| !f.as_reference().is_ok_and(|id| gone.contains(&id)));
            }
        }
    }
    removed
}

/// The XMP metadata, `/PieceInfo` and page thumbnails: data about the
/// document that may hold what was redacted.
fn scrub(doc: &mut Document) {
    if let Ok(catalog_id) = doc.trailer.get(b"Root").and_then(Object::as_reference) {
        if let Ok(catalog) = doc.get_object_mut(catalog_id).and_then(Object::as_dict_mut) {
            catalog.remove(b"Metadata");
            catalog.remove(b"PieceInfo");
        }
    }
    for (_, page_id) in doc.get_pages() {
        if let Ok(page) = doc.get_object_mut(page_id).and_then(Object::as_dict_mut) {
            page.remove(b"Metadata");
            page.remove(b"PieceInfo");
            page.remove(b"Thumb");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::preview::PreviewDocument;
    use lopdf::dictionary;

    /// A one-page (or two-page) 595 x 842 document whose page draws `content`,
    /// with Helvetica as /F1 and `xobjects` as its XObjects.
    fn document(contents: &[&[u8]], xobjects: Dictionary) -> Document {
        let mut doc = Document::with_version("1.5");
        let pages_id = doc.new_object_id();
        let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
        let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font }, "XObject" => xobjects });
        let mut kids = Vec::new();
        for content in contents {
            let content = doc.add_object(Stream::new(dictionary! {}, content.to_vec()));
            kids.push(Object::Reference(doc.add_object(dictionary! {
                "Type" => "Page", "Parent" => pages_id, "Contents" => content,
                "Resources" => resources, "MediaBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
            })));
        }
        let count = kids.len() as i64;
        doc.objects.insert(
            pages_id,
            Object::Dictionary(dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }),
        );
        let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
        doc.trailer.set("Root", catalog);
        doc
    }

    fn saved(doc: &mut Document) -> Vec<u8> {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    /// Redacts `areas` (in points from the bottom-left of an upright page) and gives back the file.
    fn redacted(mut doc: Document, areas: &[(u32, f64, f64, f64, f64)]) -> (Vec<u8>, RedactReport) {
        let bytes = saved(&mut doc);
        let areas: Vec<RedactArea> = areas
            .iter()
            .map(|&(page, x0, y0, x1, y1)| RedactArea {
                page,
                x: x0 / 595.0,
                y: (842.0 - y1) / 842.0,
                width: (x1 - x0) / 595.0,
                height: (y1 - y0) / 842.0,
            })
            .collect();
        let (mut out, report) = redact(&bytes, &areas, &RedactOptions::default()).unwrap();
        (saved(&mut out), report)
    }

    /// The text of a page as hayro reads it.
    fn text_of(bytes: &[u8], page: u32) -> String {
        PreviewDocument::new(bytes.to_vec())
            .unwrap()
            .page_text(page)
            .unwrap()
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|g| g.s.clone()))
            .collect()
    }

    /// Where each glyph of a page is, by what it reads as.
    fn positions(bytes: &[u8], page: u32) -> Vec<(String, f32)> {
        PreviewDocument::new(bytes.to_vec())
            .unwrap()
            .page_text(page)
            .unwrap()
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|g| (g.s.clone(), g.x)))
            .collect()
    }

    /// Whether `secret` is anywhere in the file: in its bytes, in any stream
    /// decompressed, in any string, as text, hex or UTF-16.
    fn holds(bytes: &[u8], secret: &str) -> bool {
        let hex = secret.bytes().map(|b| format!("{:02X}", b)).collect::<String>();
        let utf16: Vec<u8> = secret.encode_utf16().flat_map(|u| u.to_be_bytes()).collect();
        let found = |data: &[u8]| {
            let upper = data.to_ascii_uppercase();
            [secret.as_bytes(), utf16.as_slice()]
                .iter()
                .any(|n| data.windows(n.len()).any(|w| &w == n))
                || upper.windows(hex.len()).any(|w| w == hex.as_bytes())
        };
        if found(bytes) {
            return true;
        }
        let doc = Document::load_mem(bytes).unwrap();
        doc.objects.values().any(|object| match object {
            Object::Stream(stream) => found(&stream.decompressed_content().unwrap_or_else(|_| stream.content.clone())),
            Object::String(s, _) => found(s),
            Object::Dictionary(d) => d.iter().any(|(_, v)| matches!(v, Object::String(s, _) if found(s))),
            _ => false,
        })
    }

    #[test]
    fn takes_a_word_out_and_leaves_the_rest_of_the_line_where_it_was() {
        let doc = document(&[b"BT /F1 24 Tf 72 720 Td (Secret word here) Tj ET"], Dictionary::new());
        let before = positions(&saved(&mut doc.clone()), 1);
        // "Secret" in Helvetica 24 runs from 72 to about 152.
        let (bytes, report) = redacted(doc, &[(1, 70.0, 710.0, 150.0, 745.0)]);
        // The space after it lay under the area too.
        assert_eq!(text_of(&bytes, 1), "word here");
        assert!(!holds(&bytes, "Secret"));
        assert_eq!(report.pages[0].glyphs, 7);
        let after = positions(&bytes, 1);
        assert_eq!(after.len(), 9);
        for (s, x) in &after {
            assert!(
                before.iter().any(|(t, was)| t == s && (was - x).abs() < 1e-3),
                "{} moved to {}",
                s,
                x
            );
        }
    }

    #[test]
    fn works_through_tj_kerning_quotes_and_marked_replacement_text() {
        let doc = document(
            &[b"BT /F1 20 Tf 14 TL 72 720 Td [(Se) -50 (cret) 20 ( kept)] TJ (Secret again) ' 2 1 (Secret too) \" /Span << /ActualText (Secret) >> BDC 0 -14 Td (Secret) Tj EMC ET"],
            Dictionary::new(),
        );
        // "Secret" in Helvetica 20 runs from 72 to 129.8, the space after it to 135.4.
        let (bytes, _) = redacted(doc, &[(1, 60.0, 600.0, 131.0, 740.0)]);
        assert!(!holds(&bytes, "Secret"), "{}", text_of(&bytes, 1));
        assert!(!holds(&bytes, "ActualText"));
        let text = text_of(&bytes, 1);
        assert!(
            text.contains("kept") && text.contains("again") && text.contains("too"),
            "{}",
            text
        );
    }

    #[test]
    fn invisible_ocr_text_goes_too() {
        let doc = document(&[b"BT 3 Tr /F1 12 Tf 100 400 Td (Secret) Tj ET"], Dictionary::new());
        let (bytes, report) = redacted(doc, &[(1, 90.0, 390.0, 200.0, 420.0)]);
        assert!(!holds(&bytes, "Secret"));
        assert_eq!(report.pages[0].glyphs, 6);
    }

    #[test]
    fn a_form_shared_by_two_pages_is_copied_for_the_page_redacted() {
        let mut doc = document(&[b"q /Fm0 Do Q", b"q /Fm0 Do Q"], Dictionary::new());
        let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
        let form = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 595.into(), 842.into()],
                "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } } },
            b"BT /F1 24 Tf 72 720 Td (Secret) Tj ET".to_vec(),
        ));
        let resources = doc
            .get_dictionary(doc.get_pages()[&1])
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_reference()
            .unwrap();
        doc.get_object_mut(resources)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("XObject", dictionary! { "Fm0" => form });
        let (bytes, _) = redacted(doc, &[(1, 70.0, 710.0, 160.0, 745.0)]);
        assert_eq!(text_of(&bytes, 1), "");
        assert_eq!(text_of(&bytes, 2), "Secret", "the other page keeps its text");
    }

    #[test]
    fn paints_over_the_pixels_of_an_image_partly_under_an_area() {
        // A 10 x 10 red image drawn 100 x 100 at (100, 100); the area takes its left half.
        let mut doc = document(&[b"q 100 0 0 100 100 100 cm /Im0 Do Q"], Dictionary::new());
        let image = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Image", "Width" => 10, "Height" => 10,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8 },
            [255u8, 0, 0].repeat(100),
        ));
        let resources = doc
            .get_dictionary(doc.get_pages()[&1])
            .unwrap()
            .get(b"Resources")
            .unwrap()
            .as_reference()
            .unwrap();
        doc.get_object_mut(resources)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("XObject", dictionary! { "Im0" => image });
        let (bytes, report) = redacted(doc, &[(1, 90.0, 90.0, 150.0, 210.0)]);
        assert_eq!(report.pages[0].images, 1);
        let out = Document::load_mem(&bytes).unwrap();
        let images: Vec<Vec<u8>> = out
            .objects
            .values()
            .filter_map(|o| o.as_stream().ok())
            .filter(|s| s.dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Image"))
            .map(|s| s.decompressed_content().unwrap())
            .collect();
        assert_eq!(images.len(), 1, "the original went, only the painted copy is left");
        let pixels = &images[0];
        let at = |x: usize, y: usize| &pixels[(y * 10 + x) * 3..(y * 10 + x) * 3 + 3];
        assert_eq!(at(0, 5), [0, 0, 0]);
        assert_eq!(at(9, 5), [255, 0, 0]);
    }

    #[test]
    fn paths_wholly_under_an_area_and_annotations_touching_it_go() {
        let mut doc = document(
            &[b"0 0 1 rg 100 100 50 50 re f 1 0 0 rg 400 400 50 50 re f"],
            Dictionary::new(),
        );
        let link = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Link", "Rect" => vec![110.into(), 110.into(), 120.into(), 120.into()] });
        let other = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Link", "Rect" => vec![500.into(), 500.into(), 520.into(), 520.into()] });
        let page = doc.get_pages()[&1];
        doc.get_object_mut(page)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Annots", vec![link.into(), other.into()]);
        let (bytes, report) = redacted(doc, &[(1, 90.0, 90.0, 160.0, 160.0)]);
        assert_eq!(report.pages[0].paths, 1);
        assert_eq!(report.pages[0].annotations, 1);
        let out = Document::load_mem(&bytes).unwrap();
        let page = out.get_pages()[&1];
        let content = out.get_page_content(page);
        assert!(!content.windows(15).any(|w| w == b"100 100 50 50 r"));
        assert!(content.windows(15).any(|w| w == b"400 400 50 50 r"));
        assert_eq!(
            out.get_dictionary(page)
                .unwrap()
                .get(b"Annots")
                .unwrap()
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn nothing_unreachable_is_left_metadata_and_thumbnails_go() {
        let mut doc = document(&[b"BT /F1 24 Tf 72 720 Td (Public) Tj ET"], Dictionary::new());
        // What an earlier revision would leave behind: an object nothing points to any more.
        doc.add_object(Stream::new(
            dictionary! {},
            b"BT /F1 24 Tf 72 720 Td (Secret) Tj ET".to_vec(),
        ));
        let xmp = doc.add_object(Stream::new(
            dictionary! { "Type" => "Metadata", "Subtype" => "XML" },
            b"<x>Secret</x>".to_vec(),
        ));
        let catalog = doc.trailer.get(b"Root").unwrap().as_reference().unwrap();
        doc.get_object_mut(catalog)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Metadata", xmp);
        let (bytes, _) = redacted(doc, &[(1, 300.0, 300.0, 310.0, 310.0)]);
        assert!(!holds(&bytes, "Secret"));
        assert_eq!(text_of(&bytes, 1), "Public");
        assert!(!bytes.windows(5).any(|w| w == b"/Prev"));
    }

    #[test]
    fn rejects_an_area_off_any_page() {
        let mut doc = document(&[b""], Dictionary::new());
        let bytes = saved(&mut doc);
        let area = RedactArea {
            page: 3,
            x: 0.0,
            y: 0.0,
            width: 0.1,
            height: 0.1,
        };
        assert!(matches!(
            redact(&bytes, &[area], &RedactOptions::default()),
            Err(PdfrsError::PageNotFound(3))
        ));
        let area = RedactArea {
            page: 1,
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.1,
        };
        assert!(redact(&bytes, &[area], &RedactOptions::default()).is_err());
    }
}
