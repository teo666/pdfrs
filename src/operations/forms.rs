//! PDF forms (AcroForm): reading the fields, filling them in.
//!
//! A field is known by its full name - the partial names (`/T`) of it and
//! its ancestors joined by `.` - which stays the same when a commit
//! renumbers the objects. One name is one field, however many widgets (the
//! boxes on the pages) it has, and its value is the value of all of them.
//!
//! Filling writes `/V` on the field and `/AS` on check boxes' and radio
//! buttons' widgets, and draws the text fields' and choice fields'
//! appearances anew (see `forms_appearance.rs`): `/NeedAppearances` alone
//! isn't enough, since many readers - hayro among them - ignore it.

use std::collections::{BTreeMap, HashMap, HashSet};

use lopdf::{decode_text_string, dictionary, text_string, Dictionary, Document, Object, ObjectId, Stream};
use serde::{Deserialize, Serialize};

use super::content_scan::{self, Operand};
use super::crop::to_shown;
use super::forms_appearance::{self as appearance, Color, TextOptions, TextStyle, WidgetFrame};
use super::nup::{get_page_rotation, get_visible_box};
use super::text::{FontFace, StandardFont, TextAlign};
use crate::error::{PdfrsError, Result};

/// Deeper than this, a field tree is taken to be broken (or a loop).
const MAX_DEPTH: usize = 32;

// Field flags (/Ff), PDF 32000 tables 221, 226, 228, 230.
const FF_READ_ONLY: i64 = 1;
const FF_REQUIRED: i64 = 1 << 1;
const FF_MULTILINE: i64 = 1 << 12;
const FF_PASSWORD: i64 = 1 << 13;
const FF_RADIO: i64 = 1 << 15;
const FF_PUSHBUTTON: i64 = 1 << 16;
const FF_COMBO: i64 = 1 << 17;
const FF_EDIT: i64 = 1 << 18;
const FF_MULTI_SELECT: i64 = 1 << 21;
const FF_COMB: i64 = 1 << 24;
// Annotation flags (/F).
const F_HIDDEN: i64 = 1 << 1;
const F_NO_VIEW: i64 = 1 << 5;

/// The resource names of the fonts in the appearances we write.
const TEXT_FONT: &str = "PdfrsF";
const MARK_FONT: &str = "PdfrsZa";

/// What a field is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FieldKind {
    Text,
    Checkbox,
    Radio,
    /// A drop-down menu (`/Ch` with the Combo flag).
    Combo,
    /// A list box.
    List,
    /// A push button: no value.
    Button,
    Signature,
}

/// A field's value: text (text fields, menus, a single choice in a list,
/// the on state of a check box or radio button), several choices (a list
/// with multiple selection), or for a check box `true`/`false`. `null`
/// (an absent value) is empty, or off.
#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    Bool(bool),
    Text(String),
    Many(Vec<String>),
}

// By hand rather than `#[serde(untagged)]`, whose deserializer buffers the
// input in serde's generic `Content` first: a few dozen KB of wasm for
// three shapes a visitor tells apart directly.
impl Serialize for FieldValue {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        match self {
            FieldValue::Bool(b) => serializer.serialize_bool(*b),
            FieldValue::Text(text) => serializer.serialize_str(text),
            FieldValue::Many(many) => many.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for FieldValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Visitor;
        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = FieldValue;

            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("a string, an array of strings or a boolean")
            }

            fn visit_bool<E>(self, value: bool) -> std::result::Result<FieldValue, E> {
                Ok(FieldValue::Bool(value))
            }

            fn visit_str<E>(self, value: &str) -> std::result::Result<FieldValue, E> {
                Ok(FieldValue::Text(value.to_string()))
            }

            fn visit_string<E>(self, value: String) -> std::result::Result<FieldValue, E> {
                Ok(FieldValue::Text(value))
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<FieldValue, A::Error> {
                let mut many = Vec::new();
                while let Some(item) = seq.next_element::<String>()? {
                    many.push(item);
                }
                Ok(FieldValue::Many(many))
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

/// One choice of a menu or list: the value written in the file, and what
/// is shown.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FieldOption {
    pub export: String,
    pub label: String,
}

/// The font of a field's text, from its `/DA`, as the standard font it is
/// drawn with.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldFont {
    /// "helvetica", "times" or "courier".
    pub family: &'static str,
    pub bold: bool,
    pub italic: bool,
    /// In points; 0 = as big as fits.
    pub size: f64,
    /// `#rrggbb`.
    pub color: String,
}

/// One box of a field on a page.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormWidget {
    /// 1-based.
    pub page: u32,
    /// The box as fractions of the page as shown (visible part, `/Rotate`
    /// applied, from the top left), like `list_images`.
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    /// Degrees, clockwise, the field's content is turned as the page is
    /// shown: 0 reads upright (`/MK /R` and the page's `/Rotate` together).
    pub rotation: i64,
    /// For check boxes and radio buttons, the name of the state that means
    /// "on" for this widget.
    pub on_state: Option<String>,
    /// Hidden or not to be shown (`/F`).
    pub hidden: bool,
    /// `/MK /BG` and `/MK /BC`, `#rrggbb`.
    pub background: Option<String>,
    pub border: Option<String>,
}

/// One field.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormField {
    pub name: String,
    pub kind: FieldKind,
    pub value: Option<FieldValue>,
    pub default_value: Option<FieldValue>,
    pub options: Vec<FieldOption>,
    pub read_only: bool,
    pub required: bool,
    pub multiline: bool,
    pub password: bool,
    pub comb: bool,
    pub max_len: Option<u32>,
    pub multi_select: bool,
    /// A menu that takes text of its own, not only its choices.
    pub editable: bool,
    /// "left", "center" or "right" (`/Q`).
    pub align: &'static str,
    pub font: FieldFont,
    /// In tab order.
    pub widgets: Vec<FormWidget>,
}

/// Whether the form also comes as XFA.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Xfa {
    None,
    /// XFA alongside the AcroForm fields: filling drops the XFA, or XFA
    /// readers would keep showing its old values.
    Hybrid,
    /// XFA only: no fields to fill here.
    Dynamic,
}

/// What `read` finds.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FormReport {
    /// In tab order: page by page, the order of the widgets on each.
    pub fields: Vec<FormField>,
    pub xfa: Xfa,
    /// `/NeedAppearances` is set.
    pub need_appearances: bool,
    /// A signature field is signed: any change to the file invalidates it.
    pub signed: bool,
    /// Fields with actions or calculations (`/AA`, `/CO`), which aren't run.
    pub scripts: bool,
}

/// What a field inherits from its ancestors, or has itself.
#[derive(Debug, Clone, Default)]
struct Attributes {
    ft: Option<Vec<u8>>,
    ff: i64,
    v: Option<Object>,
    dv: Option<Object>,
    da: Option<Vec<u8>>,
    q: Option<i64>,
    max_len: Option<i64>,
    opt: Option<Object>,
    ti: Option<i64>,
    actions: bool,
}

/// A field as found in the tree.
#[derive(Debug, Clone)]
pub(crate) struct RawField {
    pub name: String,
    /// The terminal field dictionaries of this name (usually one), where
    /// `/V` is written.
    pub nodes: Vec<ObjectId>,
    pub widgets: Vec<ObjectId>,
    attrs: Attributes,
}

fn resolve<'a>(doc: &'a Document, object: &'a Object) -> &'a Object {
    doc.dereference(object).map(|(_, o)| o).unwrap_or(object)
}

fn dict_at<'a>(doc: &'a Document, dict: &'a Dictionary, key: &[u8]) -> Option<&'a Dictionary> {
    dict.get(key).ok().and_then(|o| resolve(doc, o).as_dict().ok())
}

fn int_at(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<i64> {
    dict.get(key).ok().and_then(|o| match resolve(doc, o) {
        Object::Integer(i) => Some(*i),
        Object::Real(r) => Some(*r as i64),
        _ => None,
    })
}

fn numbers_at(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<Vec<f64>> {
    let array = dict.get(key).ok().and_then(|o| resolve(doc, o).as_array().ok())?;
    array
        .iter()
        .map(|item| resolve(doc, item).as_float().ok().map(f64::from))
        .collect()
}

fn refs_at(doc: &Document, dict: &Dictionary, key: &[u8]) -> Vec<ObjectId> {
    dict.get(key)
        .ok()
        .and_then(|o| resolve(doc, o).as_array().ok())
        .map(|items| items.iter().filter_map(|item| item.as_reference().ok()).collect())
        .unwrap_or_default()
}

/// A text string, or a name, as Rust text.
fn text_of(doc: &Document, object: &Object) -> Option<String> {
    match resolve(doc, object) {
        Object::Name(name) => Some(String::from_utf8_lossy(name).into_owned()),
        other => decode_text_string(other).ok(),
    }
}

fn is_widget(dict: &Dictionary) -> bool {
    dict.get(b"Subtype").and_then(Object::as_name).ok() == Some(b"Widget".as_slice())
}

/// The document's `/AcroForm`, and its object id when it's an object of its own.
fn acroform(doc: &Document) -> Option<(Option<ObjectId>, &Dictionary)> {
    let object = doc.catalog().ok()?.get(b"AcroForm").ok()?;
    match object {
        Object::Reference(id) => doc.get_dictionary(*id).ok().map(|d| (Some(*id), d)),
        Object::Dictionary(d) => Some((None, d)),
        _ => None,
    }
}

fn acroform_mut(doc: &mut Document) -> Option<&mut Dictionary> {
    let id = match doc.catalog().ok()?.get(b"AcroForm").ok()? {
        Object::Reference(id) => Some(*id),
        _ => None,
    };
    match id {
        Some(id) => doc.get_object_mut(id).ok()?.as_dict_mut().ok(),
        None => doc.catalog_mut().ok()?.get_mut(b"AcroForm").ok()?.as_dict_mut().ok(),
    }
}

impl Attributes {
    /// This node's own entries over what it inherits.
    fn read(&mut self, doc: &Document, dict: &Dictionary) {
        if let Ok(ft) = dict.get(b"FT").map(|o| resolve(doc, o)).and_then(Object::as_name) {
            self.ft = Some(ft.to_vec());
        }
        if let Some(ff) = int_at(doc, dict, b"Ff") {
            self.ff = ff;
        }
        if let Ok(v) = dict.get(b"V") {
            self.v = Some(resolve(doc, v).clone());
        }
        if let Ok(dv) = dict.get(b"DV") {
            self.dv = Some(resolve(doc, dv).clone());
        }
        if let Ok(da) = dict.get(b"DA").map(|o| resolve(doc, o)).and_then(Object::as_str) {
            self.da = Some(da.to_vec());
        }
        if let Some(q) = int_at(doc, dict, b"Q") {
            self.q = Some(q);
        }
        if let Some(max) = int_at(doc, dict, b"MaxLen") {
            self.max_len = Some(max);
        }
        if let Ok(opt) = dict.get(b"Opt") {
            self.opt = Some(resolve(doc, opt).clone());
        }
        if let Some(ti) = int_at(doc, dict, b"TI") {
            self.ti = Some(ti);
        }
        self.actions |= dict.has(b"AA");
    }

    fn kind(&self) -> Option<FieldKind> {
        Some(match self.ft.as_deref()? {
            b"Tx" => FieldKind::Text,
            b"Btn" if self.ff & FF_PUSHBUTTON != 0 => FieldKind::Button,
            b"Btn" if self.ff & FF_RADIO != 0 => FieldKind::Radio,
            b"Btn" => FieldKind::Checkbox,
            b"Ch" if self.ff & FF_COMBO != 0 => FieldKind::Combo,
            b"Ch" => FieldKind::List,
            b"Sig" => FieldKind::Signature,
            _ => return None,
        })
    }

    fn flag(&self, flag: i64) -> bool {
        self.ff & flag != 0
    }

    fn align(&self) -> TextAlign {
        match self.q {
            Some(1) => TextAlign::Center,
            Some(2) => TextAlign::Right,
            _ => TextAlign::Left,
        }
    }
}

/// Every field of the form, in the tree's order (not yet in tab order).
pub(crate) fn collect(doc: &Document) -> Vec<RawField> {
    let Some((_, form)) = acroform(doc) else {
        return Vec::new();
    };
    let mut base = Attributes::default();
    if let Ok(da) = form.get(b"DA").map(|o| resolve(doc, o)).and_then(Object::as_str) {
        base.da = Some(da.to_vec());
    }
    base.q = int_at(doc, form, b"Q");
    let mut fields = Vec::new();
    let mut by_name = HashMap::new();
    let mut seen = HashSet::new();
    for root in refs_at(doc, form, b"Fields") {
        walk(doc, root, "", &base, 0, &mut seen, &mut fields, &mut by_name);
    }
    fields
}

// The walk's state is passed down rather than kept in a struct: it is only
// ever this one recursive function.
#[allow(clippy::too_many_arguments)]
fn walk(
    doc: &Document,
    id: ObjectId,
    parent: &str,
    inherited: &Attributes,
    depth: usize,
    seen: &mut HashSet<ObjectId>,
    fields: &mut Vec<RawField>,
    by_name: &mut HashMap<String, usize>,
) {
    if depth > MAX_DEPTH || !seen.insert(id) {
        return;
    }
    let Ok(dict) = doc.get_dictionary(id) else { return };
    let mut attrs = inherited.clone();
    attrs.read(doc, dict);
    let name = match dict.get(b"T").ok().and_then(|t| text_of(doc, t)) {
        Some(partial) if parent.is_empty() => partial,
        Some(partial) => format!("{}.{}", parent, partial),
        None => parent.to_string(),
    };

    // Kids are fields (they have a name, kids of their own, or aren't
    // widgets) or the field's widgets.
    let kids = refs_at(doc, dict, b"Kids");
    let (child_fields, mut widgets): (Vec<ObjectId>, Vec<ObjectId>) = kids.iter().partition(|kid| {
        doc.get_dictionary(**kid)
            .map(|d| d.has(b"T") || d.has(b"Kids") || !is_widget(d))
            .unwrap_or(false)
    });
    if !child_fields.is_empty() {
        for kid in child_fields {
            walk(doc, kid, &name, &attrs, depth + 1, seen, fields, by_name);
        }
        return;
    }
    if kids.is_empty() && is_widget(dict) {
        widgets.push(id);
    }
    if name.is_empty() || attrs.kind().is_none() {
        return;
    }
    match by_name.get(&name) {
        Some(&index) => {
            let field: &mut RawField = &mut fields[index];
            field.nodes.push(id);
            field.widgets.extend(widgets);
        }
        None => {
            by_name.insert(name.clone(), fields.len());
            fields.push(RawField {
                name,
                nodes: vec![id],
                widgets,
                attrs,
            });
        }
    }
}

/// Where a widget is: its page, and its place in the page's tab order.
#[derive(Debug, Clone, Copy)]
struct Place {
    page: u32,
    page_id: ObjectId,
    order: usize,
}

/// Every widget on a page, by id. The tab order is the order of `/Annots`,
/// or by rows (`/Tabs /R`) or columns (`/Tabs /C`) as the page is shown.
fn places(doc: &Document) -> HashMap<ObjectId, Place> {
    let mut found = HashMap::new();
    for (page, page_id) in doc.get_pages() {
        let Ok(page_dict) = doc.get_dictionary(page_id) else {
            continue;
        };
        let mut widgets: Vec<ObjectId> = refs_at(doc, page_dict, b"Annots")
            .into_iter()
            .filter(|id| doc.get_dictionary(*id).map(is_widget).unwrap_or(false))
            .collect();
        let tabs = page_dict
            .get(b"Tabs")
            .and_then(Object::as_name)
            .ok()
            .map(|t| t.to_vec());
        if matches!(tabs.as_deref(), Some(b"R") | Some(b"C")) {
            let by_rows = tabs.as_deref() == Some(b"R");
            let key = |id: &ObjectId| {
                let shown = doc
                    .get_dictionary(*id)
                    .ok()
                    .and_then(|d| shown_box(doc, page_id, page, d))
                    .unwrap_or([1.0, 1.0, 0.0, 0.0]);
                // A few thousandths apart is the same row (or column).
                let (row, col) = ((shown[1] * 200.0).round() as i64, (shown[0] * 200.0).round() as i64);
                if by_rows {
                    (row, col)
                } else {
                    (col, row)
                }
            };
            widgets.sort_by_key(key);
        }
        for (order, id) in widgets.into_iter().enumerate() {
            found.entry(id).or_insert(Place { page, page_id, order });
        }
    }
    found
}

/// A widget's `/Rect`, as (left, bottom, right, top).
fn rect_of(doc: &Document, dict: &Dictionary) -> Option<[f64; 4]> {
    match numbers_at(doc, dict, b"Rect")?[..] {
        [x0, y0, x1, y1] => Some([x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)]),
        _ => None,
    }
}

/// A widget's box as fractions of the page as shown: x, y, width, height.
fn shown_box(doc: &Document, page_id: ObjectId, page: u32, dict: &Dictionary) -> Option<[f64; 4]> {
    let [x0, y0, x1, y1] = rect_of(doc, dict)?;
    let visible = get_visible_box(doc, page_id, page).ok()?;
    let rotation = get_page_rotation(doc, page_id);
    let (a, b) = to_shown(visible, rotation, x0, y0);
    let (c, d) = to_shown(visible, rotation, x1, y1);
    Some([a.min(c), b.min(d), (a - c).abs(), (b - d).abs()])
}

/// `/MK /R`, normalised to 0/90/180/270.
fn mk_rotation(doc: &Document, dict: &Dictionary) -> i64 {
    let r = dict_at(doc, dict, b"MK")
        .and_then(|mk| int_at(doc, mk, b"R"))
        .unwrap_or(0);
    let r = ((r % 360) + 360) % 360;
    if r % 90 == 0 {
        r
    } else {
        0
    }
}

fn mk_color(doc: &Document, dict: &Dictionary, key: &[u8]) -> Option<Color> {
    let mk = dict_at(doc, dict, b"MK")?;
    Color::from_components(&numbers_at(doc, mk, key)?)
}

/// The states of a check box's or radio button's widget other than `Off`.
fn on_states(doc: &Document, dict: &Dictionary) -> Vec<String> {
    let Some(normal) = dict_at(doc, dict, b"AP").and_then(|ap| dict_at(doc, ap, b"N")) else {
        return Vec::new();
    };
    normal
        .iter()
        .map(|(key, _)| key)
        .filter(|key| key.as_slice() != b"Off")
        .map(|key| String::from_utf8_lossy(key).into_owned())
        .collect()
}

/// The widget's on state: from its appearances, or for one without them
/// its `/AS` when on, otherwise `Yes` (a check box) or its number among the
/// field's widgets (a radio button).
fn on_state(doc: &Document, dict: &Dictionary, kind: FieldKind, index: usize) -> String {
    if let Some(state) = on_states(doc, dict).into_iter().next() {
        return state;
    }
    if let Ok(state) = dict.get(b"AS").and_then(Object::as_name) {
        if state != b"Off" {
            return String::from_utf8_lossy(state).into_owned();
        }
    }
    match kind {
        FieldKind::Radio => (index + 1).to_string(),
        _ => "Yes".to_string(),
    }
}

/// `/DA` read: the font's resource name, its size, the colour.
fn parse_da(da: &[u8]) -> (Option<Vec<u8>>, f64, Color) {
    let mut font = None;
    let mut size = 0.0;
    let mut color = Color::Gray(0.0);
    for op in content_scan::scan(da) {
        let numbers: Vec<f64> = op
            .operands
            .iter()
            .filter_map(|o| match o {
                Operand::Number(n) => Some(*n),
                _ => None,
            })
            .collect();
        match op.operator.as_str() {
            "Tf" => {
                if let Some(Operand::Name(name)) = op.operands.first() {
                    font = Some(name.clone());
                }
                size = numbers.last().copied().unwrap_or(0.0).max(0.0);
            }
            "g" | "rg" | "k" => {
                if let Some(c) = Color::from_components(&numbers) {
                    color = c;
                }
            }
            _ => {}
        }
    }
    (font, size, color)
}

/// The standard face to draw a `/DA` font with: the standard font it is,
/// or the one it looks most like by name (Helvetica when nothing says
/// otherwise - subsets, composite fonts, anything unknown).
fn face_for(doc: &Document, dr: Option<&Dictionary>, font: Option<&[u8]>) -> FontFace {
    let base = font.and_then(|name| {
        let fonts = dr.and_then(|dr| dict_at(doc, dr, b"Font"))?;
        let dict = dict_at(doc, fonts, name)?;
        dict.get(b"BaseFont").and_then(Object::as_name).ok().map(|b| b.to_vec())
    });
    let name = base.or_else(|| font.map(|f| f.to_vec())).unwrap_or_default();
    let mut name = String::from_utf8_lossy(&name).to_lowercase();
    // A subset's tag: "ABCDEF+Arial".
    if name.len() > 7 && name.as_bytes()[6] == b'+' {
        name = name[7..].to_string();
    }
    let has = |parts: &[&str]| parts.iter().any(|p| name.contains(p));
    let family = if has(&["cour", "mono"]) {
        StandardFont::Courier
    } else if has(&[
        "times", "tiro", "tibo", "tiit", "tibi", "roman", "georgia", "garamond", "serif",
    ]) && !has(&["sans"])
    {
        StandardFont::Times
    } else {
        StandardFont::Helvetica
    };
    FontFace {
        family,
        bold: has(&["bold", "hebo", "hebi", "tibo", "tibi", "cobo", "cobi", "black", "heavy"]),
        italic: has(&["italic", "oblique", "heob", "hebi", "tiit", "tibi", "coob", "cobi"]),
    }
}

fn family_name(family: StandardFont) -> &'static str {
    match family {
        StandardFont::Helvetica => "helvetica",
        StandardFont::Times => "times",
        StandardFont::Courier => "courier",
    }
}

fn align_name(align: TextAlign) -> &'static str {
    match align {
        TextAlign::Left => "left",
        TextAlign::Center => "center",
        TextAlign::Right => "right",
    }
}

fn options_of(doc: &Document, attrs: &Attributes) -> Vec<FieldOption> {
    let Some(Object::Array(items)) = &attrs.opt else {
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|item| match resolve(doc, item) {
            Object::Array(pair) if pair.len() >= 2 => Some(FieldOption {
                export: text_of(doc, &pair[0])?,
                label: text_of(doc, &pair[1])?,
            }),
            other => text_of(doc, other).map(|text| FieldOption {
                export: text.clone(),
                label: text,
            }),
        })
        .collect()
}

fn value_of(doc: &Document, kind: FieldKind, multi: bool, value: Option<&Object>) -> Option<FieldValue> {
    let value = resolve(doc, value?);
    match kind {
        FieldKind::Text => text_of(doc, value).map(FieldValue::Text),
        FieldKind::Combo | FieldKind::List => {
            let many: Vec<String> = match value {
                Object::Array(items) => items.iter().filter_map(|item| text_of(doc, item)).collect(),
                other => text_of(doc, other).into_iter().collect(),
            };
            if multi {
                Some(FieldValue::Many(many))
            } else {
                many.into_iter().next().map(FieldValue::Text)
            }
        }
        FieldKind::Checkbox | FieldKind::Radio => match text_of(doc, value) {
            Some(state) if state != "Off" && !state.is_empty() => Some(FieldValue::Text(state)),
            _ => None,
        },
        FieldKind::Button | FieldKind::Signature => None,
    }
}

/// The current value of a check box or radio field: `/V`, or when it has
/// none the first widget shown on.
fn button_value(doc: &Document, field: &RawField, kind: FieldKind) -> Option<FieldValue> {
    if field.attrs.v.is_some() {
        return value_of(doc, kind, false, field.attrs.v.as_ref());
    }
    field.widgets.iter().find_map(|id| {
        let state = doc.get_dictionary(*id).ok()?.get(b"AS").ok()?.as_name().ok()?;
        (state != b"Off").then(|| FieldValue::Text(String::from_utf8_lossy(state).into_owned()))
    })
}

fn current_value(doc: &Document, field: &RawField, kind: FieldKind) -> Option<FieldValue> {
    match kind {
        FieldKind::Checkbox | FieldKind::Radio => button_value(doc, field, kind),
        FieldKind::List if field.attrs.flag(FF_MULTI_SELECT) => {
            // A list with multiple selection is always an array: empty for none.
            value_of(doc, kind, true, field.attrs.v.as_ref()).or(Some(FieldValue::Many(Vec::new())))
        }
        _ => value_of(doc, kind, false, field.attrs.v.as_ref()),
    }
}

/// The form: its fields in tab order, with their values and widgets.
pub fn read(doc: &Document) -> Result<FormReport> {
    let raw = collect(doc);
    let places = places(doc);
    let form = acroform(doc).map(|(_, d)| d);
    let dr = form.and_then(|f| dict_at(doc, f, b"DR"));

    let mut keyed: Vec<((u32, usize, usize), FormField)> = Vec::with_capacity(raw.len());
    let mut signed = false;
    let mut scripts = form
        .and_then(|f| f.get(b"CO").ok())
        .and_then(|co| resolve(doc, co).as_array().ok())
        .map(|co| !co.is_empty())
        .unwrap_or(false);

    for (tree_index, field) in raw.iter().enumerate() {
        let Some(kind) = field.attrs.kind() else { continue };
        let attrs = &field.attrs;
        scripts |= attrs.actions;
        if kind == FieldKind::Signature && attrs.v.is_some() {
            signed = true;
        }
        let mut widgets: Vec<(Place, FormWidget)> = Vec::new();
        for (index, id) in field.widgets.iter().enumerate() {
            let Some(place) = places.get(id).copied() else { continue };
            let Ok(dict) = doc.get_dictionary(*id) else { continue };
            scripts |= dict.has(b"AA");
            let Some([x, y, width, height]) = shown_box(doc, place.page_id, place.page, dict) else {
                continue;
            };
            let flags = int_at(doc, dict, b"F").unwrap_or(0);
            let turn = get_page_rotation(doc, place.page_id) - mk_rotation(doc, dict);
            widgets.push((
                place,
                FormWidget {
                    page: place.page,
                    x,
                    y,
                    width,
                    height,
                    rotation: ((turn % 360) + 360) % 360,
                    on_state: matches!(kind, FieldKind::Checkbox | FieldKind::Radio)
                        .then(|| on_state(doc, dict, kind, index)),
                    hidden: flags & (F_HIDDEN | F_NO_VIEW) != 0,
                    background: mk_color(doc, dict, b"BG").map(|c| c.to_hex()),
                    border: mk_color(doc, dict, b"BC").map(|c| c.to_hex()),
                },
            ));
        }
        widgets.sort_by_key(|(place, _)| (place.page, place.order));
        let key = widgets
            .first()
            .map(|(place, _)| (place.page, place.order, tree_index))
            .unwrap_or((u32::MAX, 0, tree_index));

        let (font, size, color) = parse_da(attrs.da.as_deref().unwrap_or(b""));
        let face = face_for(doc, dr, font.as_deref());
        let multi = kind == FieldKind::List && attrs.flag(FF_MULTI_SELECT);
        keyed.push((
            key,
            FormField {
                name: field.name.clone(),
                kind,
                value: current_value(doc, field, kind),
                default_value: value_of(doc, kind, multi, attrs.dv.as_ref()),
                options: options_of(doc, attrs),
                read_only: attrs.flag(FF_READ_ONLY),
                required: attrs.flag(FF_REQUIRED),
                multiline: kind == FieldKind::Text && attrs.flag(FF_MULTILINE),
                password: kind == FieldKind::Text && attrs.flag(FF_PASSWORD),
                comb: kind == FieldKind::Text && attrs.flag(FF_COMB),
                max_len: attrs.max_len.filter(|m| *m > 0).map(|m| m as u32),
                multi_select: multi,
                editable: kind == FieldKind::Combo && attrs.flag(FF_EDIT),
                align: align_name(attrs.align()),
                font: FieldFont {
                    family: family_name(face.family),
                    bold: face.bold,
                    italic: face.italic,
                    size,
                    color: color.to_hex(),
                },
                widgets: widgets.into_iter().map(|(_, w)| w).collect(),
            },
        ));
    }
    keyed.sort_by_key(|(key, _)| *key);

    let has_fields = !keyed.is_empty();
    let xfa = match form.map(|f| f.has(b"XFA")) {
        Some(true) if has_fields => Xfa::Hybrid,
        Some(true) => Xfa::Dynamic,
        _ => Xfa::None,
    };
    let need_appearances = form
        .and_then(|f| f.get(b"NeedAppearances").ok())
        .and_then(|o| resolve(doc, o).as_bool().ok())
        .unwrap_or(false);
    Ok(FormReport {
        fields: keyed.into_iter().map(|(_, field)| field).collect(),
        xfa,
        need_appearances,
        signed,
        scripts,
    })
}

/// A value checked against its field, ready to be written.
enum Planned {
    Text(Option<String>),
    /// The on state, or `None` for off.
    Button(Option<String>),
    /// The exports chosen.
    Choice(Vec<String>),
}

fn invalid(message: String) -> PdfrsError {
    PdfrsError::InvalidArgument(message)
}

fn plan(doc: &Document, field: &RawField, kind: FieldKind, value: Option<&FieldValue>) -> Result<Planned> {
    let name = &field.name;
    let wrong = || invalid(format!("valore non valido per il campo «{}» ({:?})", name, kind));
    match kind {
        FieldKind::Button | FieldKind::Signature => {
            Err(invalid(format!("il campo «{}» non si compila ({:?})", name, kind)))
        }
        FieldKind::Text => {
            let text = match value {
                None => None,
                Some(FieldValue::Text(text)) => Some(text.clone()),
                _ => return Err(wrong()),
            };
            if let (Some(text), Some(max)) = (&text, field.attrs.max_len.filter(|m| *m > 0)) {
                if text.chars().count() as i64 > max {
                    return Err(invalid(format!(
                        "il campo «{}» accetta al massimo {} caratteri",
                        name, max
                    )));
                }
            }
            Ok(Planned::Text(text.filter(|t| !t.is_empty())))
        }
        FieldKind::Checkbox | FieldKind::Radio => {
            let states: Vec<String> = field
                .widgets
                .iter()
                .enumerate()
                .filter_map(|(index, id)| Some(on_state(doc, doc.get_dictionary(*id).ok()?, kind, index)))
                .collect();
            match value {
                None | Some(FieldValue::Bool(false)) => Ok(Planned::Button(None)),
                Some(FieldValue::Text(state)) if state == "Off" => Ok(Planned::Button(None)),
                Some(FieldValue::Bool(true)) if kind == FieldKind::Checkbox => Ok(Planned::Button(Some(
                    states.first().cloned().unwrap_or_else(|| "Yes".into()),
                ))),
                Some(FieldValue::Text(state)) if states.contains(state) => Ok(Planned::Button(Some(state.clone()))),
                Some(FieldValue::Text(state)) => Err(invalid(format!(
                    "il campo «{}» non ha lo stato «{}» (ha: {})",
                    name,
                    state,
                    states.join(", ")
                ))),
                _ => Err(wrong()),
            }
        }
        FieldKind::Combo | FieldKind::List => {
            let chosen: Vec<String> = match value {
                None => Vec::new(),
                Some(FieldValue::Text(text)) if text.is_empty() => Vec::new(),
                Some(FieldValue::Text(text)) => vec![text.clone()],
                Some(FieldValue::Many(many)) => many.clone(),
                _ => return Err(wrong()),
            };
            let multi = kind == FieldKind::List && field.attrs.flag(FF_MULTI_SELECT);
            if chosen.len() > 1 && !multi {
                return Err(invalid(format!("il campo «{}» accetta una sola scelta", name)));
            }
            let options = options_of(doc, &field.attrs);
            let free = kind == FieldKind::Combo && field.attrs.flag(FF_EDIT);
            if !free && !options.is_empty() {
                if let Some(missing) = chosen.iter().find(|c| !options.iter().any(|o| &o.export == *c)) {
                    return Err(invalid(format!("il campo «{}» non ha la scelta «{}»", name, missing)));
                }
            }
            Ok(Planned::Choice(chosen))
        }
    }
}

/// The font objects of the appearances written by one operation: one per
/// face, and ZapfDingbats for the marks.
#[derive(Default)]
struct Fonts {
    faces: HashMap<FontFace, ObjectId>,
    marks: Option<ObjectId>,
}

impl Fonts {
    fn face(&mut self, doc: &mut Document, face: FontFace) -> ObjectId {
        *self.faces.entry(face).or_insert_with(|| {
            doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => face.base_font(),
                "Encoding" => "WinAnsiEncoding",
            })
        })
    }

    fn marks(&mut self, doc: &mut Document) -> ObjectId {
        *self.marks.get_or_insert_with(|| {
            doc.add_object(dictionary! {
                "Type" => "Font",
                "Subtype" => "Type1",
                "BaseFont" => "ZapfDingbats",
            })
        })
    }
}

/// A widget's frame and rotation, and the text style its `/DA` (or the
/// field's, or the form's) asks for.
fn widget_frame(doc: &Document, dict: &Dictionary) -> Option<(WidgetFrame, i64)> {
    let [x0, y0, x1, y1] = rect_of(doc, dict)?;
    let rotation = mk_rotation(doc, dict);
    let (w, h) = (x1 - x0, y1 - y0);
    let (width, height) = if rotation % 180 == 90 { (h, w) } else { (w, h) };
    let bs = dict_at(doc, dict, b"BS");
    let border_width = bs
        .and_then(|bs| numbers_at(doc, bs, b"W").or_else(|| bs.get(b"W").ok()?.as_float().ok().map(|w| vec![w as f64])))
        .and_then(|w| w.first().copied())
        .or_else(|| numbers_at(doc, dict, b"Border").and_then(|b| b.get(2).copied()))
        .unwrap_or(1.0);
    let underline = bs.and_then(|bs| bs.get(b"S").and_then(Object::as_name).ok()) == Some(b"U".as_slice());
    Some((
        WidgetFrame {
            width,
            height,
            background: mk_color(doc, dict, b"BG"),
            border: mk_color(doc, dict, b"BC"),
            border_width,
            underline,
        },
        rotation,
    ))
}

fn text_style(doc: &Document, field: &RawField, widget: &Dictionary) -> TextStyle {
    let form = acroform(doc).map(|(_, d)| d);
    let dr = form.and_then(|f| dict_at(doc, f, b"DR"));
    let da = widget
        .get(b"DA")
        .and_then(Object::as_str)
        .ok()
        .map(|d| d.to_vec())
        .or_else(|| field.attrs.da.clone())
        .unwrap_or_default();
    let (font, size, color) = parse_da(&da);
    let align = match int_at(doc, widget, b"Q") {
        Some(1) => TextAlign::Center,
        Some(2) => TextAlign::Right,
        Some(_) => TextAlign::Left,
        None => field.attrs.align(),
    };
    TextStyle {
        face: face_for(doc, dr, font.as_deref()),
        size,
        color,
        align,
    }
}

/// Adds an appearance stream (a Form XObject in the widget's frame).
fn add_appearance(
    doc: &mut Document,
    frame: &WidgetFrame,
    rotation: i64,
    content: Vec<u8>,
    font: (&str, ObjectId),
) -> ObjectId {
    let real = |v: f64| Object::Real(v as f32);
    let matrix: Vec<Object> = appearance::rotation_matrix(rotation, frame.width, frame.height)
        .iter()
        .map(|v| real(*v))
        .collect();
    let mut fonts = Dictionary::new();
    fonts.set(font.0, font.1);
    let mut stream = Stream::new(
        dictionary! {
            "Type" => "XObject",
            "Subtype" => "Form",
            "BBox" => vec![real(0.0), real(0.0), real(frame.width), real(frame.height)],
            "Matrix" => matrix,
            "Resources" => dictionary! { "Font" => fonts },
        },
        content,
    );
    let _ = stream.compress();
    doc.add_object(stream)
}

/// Draws the appearance of every widget of `field` for its value now
/// (`/V`, `/AS`). A check box or radio button that has appearances only
/// gets its `/AS`; one without them gets a ZapfDingbats mark.
fn draw_field(doc: &mut Document, field: &RawField, kind: FieldKind, fonts: &mut Fonts) -> Result<()> {
    let value = current_value(doc, field, kind);
    let options = options_of(doc, &field.attrs);
    for (index, &widget_id) in field.widgets.iter().enumerate() {
        let Ok(widget) = doc.get_dictionary(widget_id).cloned() else {
            continue;
        };
        let Some((frame, rotation)) = widget_frame(doc, &widget) else {
            continue;
        };
        let style = text_style(doc, field, &widget);
        match kind {
            FieldKind::Text | FieldKind::Combo => {
                let text = match &value {
                    Some(FieldValue::Text(text)) => text.clone(),
                    Some(FieldValue::Many(many)) => many.first().cloned().unwrap_or_default(),
                    _ => String::new(),
                };
                // A menu shows its choice's label.
                let text = options
                    .iter()
                    .find(|o| o.export == text)
                    .map(|o| o.label.clone())
                    .unwrap_or(text);
                let attrs = &field.attrs;
                let comb = (kind == FieldKind::Text
                    && attrs.flag(FF_COMB)
                    && !attrs.flag(FF_MULTILINE)
                    && !attrs.flag(FF_PASSWORD))
                .then(|| attrs.max_len.filter(|m| *m > 0).map(|m| m as u32))
                .flatten();
                let content = appearance::text_field(
                    &frame,
                    &style,
                    TEXT_FONT,
                    &text,
                    TextOptions {
                        multiline: kind == FieldKind::Text && attrs.flag(FF_MULTILINE),
                        password: kind == FieldKind::Text && attrs.flag(FF_PASSWORD),
                        comb,
                    },
                );
                let font = fonts.face(doc, style.face);
                let id = add_appearance(doc, &frame, rotation, content, (TEXT_FONT, font));
                set_normal_appearance(doc, widget_id, Object::Reference(id))?;
            }
            FieldKind::List => {
                let chosen: Vec<String> = match &value {
                    Some(FieldValue::Text(text)) => vec![text.clone()],
                    Some(FieldValue::Many(many)) => many.clone(),
                    _ => Vec::new(),
                };
                let selected: Vec<usize> = options
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| chosen.contains(&o.export))
                    .map(|(i, _)| i)
                    .collect();
                let labels: Vec<String> = options.iter().map(|o| o.label.clone()).collect();
                let top = field.attrs.ti.unwrap_or(0).max(0) as usize;
                let content = appearance::list_box(&frame, &style, TEXT_FONT, &labels, &selected, top);
                let font = fonts.face(doc, style.face);
                let id = add_appearance(doc, &frame, rotation, content, (TEXT_FONT, font));
                set_normal_appearance(doc, widget_id, Object::Reference(id))?;
            }
            FieldKind::Checkbox | FieldKind::Radio => {
                let state = on_state(doc, &widget, kind, index);
                let on = matches!(&value, Some(FieldValue::Text(v)) if *v == state);
                if on_states(doc, &widget).is_empty() {
                    let code = dict_at(doc, &widget, b"MK")
                        .and_then(|mk| mk.get(b"CA").ok())
                        .and_then(|ca| text_of(doc, ca))
                        .and_then(|ca| ca.bytes().next())
                        .unwrap_or(if kind == FieldKind::Radio { b'l' } else { b'4' });
                    let font = fonts.marks(doc);
                    let on_id = add_appearance(
                        doc,
                        &frame,
                        rotation,
                        appearance::check_box(&frame, style.size, &style.color, MARK_FONT, code, true),
                        (MARK_FONT, font),
                    );
                    let off_id = add_appearance(
                        doc,
                        &frame,
                        rotation,
                        appearance::check_box(&frame, style.size, &style.color, MARK_FONT, code, false),
                        (MARK_FONT, font),
                    );
                    let mut states = Dictionary::new();
                    states.set(state.as_bytes(), on_id);
                    states.set("Off", off_id);
                    set_normal_appearance(doc, widget_id, Object::Dictionary(states))?;
                }
                let shown = if on { state.into_bytes() } else { b"Off".to_vec() };
                widget_mut(doc, widget_id)?.set("AS", Object::Name(shown));
            }
            FieldKind::Button | FieldKind::Signature => {}
        }
    }
    Ok(())
}

fn widget_mut(doc: &mut Document, id: ObjectId) -> Result<&mut Dictionary> {
    doc.get_object_mut(id)
        .and_then(Object::as_dict_mut)
        .map_err(|_| invalid(format!("widget {:?} senza dizionario", id)))
}

/// `/AP` becomes `<< /N normal >>`: the old down and rollover appearances
/// would show the old value.
fn set_normal_appearance(doc: &mut Document, widget_id: ObjectId, normal: Object) -> Result<()> {
    widget_mut(doc, widget_id)?.set("AP", dictionary! { "N" => normal });
    Ok(())
}

/// Whether some widget of the field has no normal appearance.
fn lacks_appearance(doc: &Document, field: &RawField) -> bool {
    field.widgets.iter().any(|id| {
        doc.get_dictionary(*id)
            .map(|w| dict_at(doc, w, b"AP").map(|ap| !ap.has(b"N")).unwrap_or(true))
            .unwrap_or(false)
    })
}

/// Fills the form: `values` maps full field names to their new value
/// (`None` empties a field, or turns it off). Every value is checked before
/// anything changes: an unknown name, a read-only field, a push button or a
/// signature, a choice the field doesn't have, a text over `/MaxLen`, and
/// nothing is written.
///
/// Writes `/V` (text as PDFDocEncoding or UTF-16), `/AS` on check boxes'
/// and radio buttons' widgets, `/I` for lists, and draws the appearances
/// of the fields filled - and of any field without one, so every widget
/// shows. A hybrid XFA form loses its XFA.
pub fn fill(doc: &mut Document, values: &BTreeMap<String, Option<FieldValue>>) -> Result<()> {
    let fields = collect(doc);
    let by_name: HashMap<&str, &RawField> = fields.iter().map(|f| (f.name.as_str(), f)).collect();
    let mut planned = Vec::with_capacity(values.len());
    for (name, value) in values {
        let field = by_name
            .get(name.as_str())
            .ok_or_else(|| invalid(format!("il modulo non ha il campo «{}»", name)))?;
        let kind = field
            .attrs
            .kind()
            .ok_or_else(|| invalid(format!("campo «{}» di tipo sconosciuto", name)))?;
        if field.attrs.flag(FF_READ_ONLY) {
            return Err(invalid(format!("il campo «{}» è in sola lettura", name)));
        }
        planned.push((*field, kind, plan(doc, field, kind, value.as_ref())?));
    }

    for (field, kind, value) in &planned {
        let options = options_of(doc, &field.attrs);
        let v: Option<Object> = match value {
            Planned::Text(text) => text.as_deref().map(text_string),
            Planned::Button(state) => Some(Object::Name(state.as_deref().unwrap_or("Off").as_bytes().to_vec())),
            Planned::Choice(chosen) => match chosen.len() {
                0 => None,
                1 if *kind == FieldKind::Combo || !field.attrs.flag(FF_MULTI_SELECT) => Some(text_string(&chosen[0])),
                _ => Some(Object::Array(chosen.iter().map(|c| text_string(c)).collect())),
            },
        };
        let indices: Option<Vec<Object>> = match value {
            Planned::Choice(chosen) if *kind == FieldKind::List && !chosen.is_empty() => Some(
                options
                    .iter()
                    .enumerate()
                    .filter(|(_, o)| chosen.contains(&o.export))
                    .map(|(i, _)| Object::Integer(i as i64))
                    .collect(),
            ),
            _ => None,
        };
        for node in &field.nodes {
            let dict = widget_mut(doc, *node)?;
            match &v {
                Some(v) => dict.set("V", v.clone()),
                None => {
                    dict.remove(b"V");
                }
            }
            if *kind == FieldKind::List {
                match &indices {
                    Some(i) => dict.set("I", i.clone()),
                    None => {
                        dict.remove(b"I");
                    }
                }
            }
        }
    }

    // Read again: the values are now in the tree.
    let filled: HashSet<&str> = planned.iter().map(|(f, _, _)| f.name.as_str()).collect();
    let mut fonts = Fonts::default();
    for field in collect(doc) {
        let Some(kind) = field.attrs.kind() else { continue };
        if filled.contains(field.name.as_str()) || lacks_appearance(doc, &field) {
            draw_field(doc, &field, kind, &mut fonts)?;
        }
    }

    if !planned.is_empty() {
        if let Some(form) = acroform_mut(doc) {
            form.remove(b"XFA");
        }
    }
    Ok(())
}

/// Draws the appearance of every field that has a widget without one.
fn draw_missing(doc: &mut Document) -> Result<()> {
    let mut fonts = Fonts::default();
    for field in collect(doc) {
        let Some(kind) = field.attrs.kind() else { continue };
        if lacks_appearance(doc, &field) {
            draw_field(doc, &field, kind, &mut fonts)?;
        }
    }
    Ok(())
}

/// The Form XObject to draw for a widget (its normal appearance, in the
/// state `/AS` names), and the matrix that puts it on the widget's
/// `/Rect` - PDF 32000 12.5.5, as hayro draws it: the `/BBox` taken through
/// `/Matrix`, and its bounding box scaled and moved onto the rectangle.
/// `None` for a hidden widget, or one with nothing to draw.
fn appearance_to_draw(doc: &mut Document, widget: ObjectId) -> Result<Option<(ObjectId, [f64; 6])>> {
    let Ok(dict) = doc.get_dictionary(widget).cloned() else {
        return Ok(None);
    };
    if int_at(doc, &dict, b"F").unwrap_or(0) & (F_HIDDEN | F_NO_VIEW) != 0 {
        return Ok(None);
    }
    let Some(rect) = rect_of(doc, &dict) else {
        return Ok(None);
    };
    let Some(normal) = dict_at(doc, &dict, b"AP").and_then(|ap| ap.get(b"N").ok()).cloned() else {
        return Ok(None);
    };
    let chosen = match resolve(doc, &normal) {
        Object::Stream(_) => normal.clone(),
        Object::Dictionary(states) => {
            let state = dict.get(b"AS").and_then(Object::as_name).unwrap_or(b"Off");
            match states.get(state).or_else(|_| states.get(b"Off")) {
                Ok(object) => object.clone(),
                Err(_) => return Ok(None),
            }
        }
        _ => return Ok(None),
    };
    let id = match chosen {
        Object::Reference(id) => id,
        Object::Stream(stream) => doc.add_object(stream),
        _ => return Ok(None),
    };
    let (bbox, matrix) = {
        let Ok(stream) = doc.get_object(id).and_then(Object::as_stream) else {
            return Ok(None);
        };
        let bbox = numbers_at(doc, &stream.dict, b"BBox").unwrap_or_default();
        let matrix = numbers_at(doc, &stream.dict, b"Matrix").unwrap_or_default();
        (bbox, matrix)
    };
    let [bx0, by0, bx1, by1] = match bbox[..] {
        [a, b, c, d] => [a, b, c, d],
        _ => return Ok(None),
    };
    let [a, b, c, d, e, f] = match matrix[..] {
        [a, b, c, d, e, f] => [a, b, c, d, e, f],
        _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    };
    let corners = [(bx0, by0), (bx1, by0), (bx0, by1), (bx1, by1)].map(|(x, y)| (a * x + c * y + e, b * x + d * y + f));
    let min_x = corners.iter().map(|p| p.0).fold(f64::INFINITY, f64::min);
    let max_x = corners.iter().map(|p| p.0).fold(f64::NEG_INFINITY, f64::max);
    let min_y = corners.iter().map(|p| p.1).fold(f64::INFINITY, f64::min);
    let max_y = corners.iter().map(|p| p.1).fold(f64::NEG_INFINITY, f64::max);
    if max_x - min_x <= 0.0 || max_y - min_y <= 0.0 {
        return Ok(None);
    }
    let sx = (rect[2] - rect[0]) / (max_x - min_x);
    let sy = (rect[3] - rect[1]) / (max_y - min_y);
    // Drawn with `Do`, so it has to say it's a Form.
    if let Ok(stream) = doc.get_object_mut(id).and_then(Object::as_stream_mut) {
        if !stream.dict.has(b"Subtype") {
            stream.dict.set("Type", "XObject");
            stream.dict.set("Subtype", "Form");
        }
    }
    Ok(Some((
        id,
        [sx, 0.0, 0.0, sy, rect[0] - sx * min_x, rect[1] - sy * min_y],
    )))
}

/// Takes `gone` out of the page's `/Annots` (a direct array, or one of its own).
fn remove_annotations(doc: &mut Document, page_id: ObjectId, gone: &HashSet<ObjectId>) -> Result<()> {
    let annots = doc.get_dictionary(page_id)?.get(b"Annots").ok().cloned();
    let keep = |items: &[Object]| -> Vec<Object> {
        items
            .iter()
            .filter(|item| item.as_reference().map(|id| !gone.contains(&id)).unwrap_or(true))
            .cloned()
            .collect()
    };
    match annots {
        Some(Object::Reference(id)) => {
            if let Ok(items) = doc.get_object(id).and_then(Object::as_array).map(|a| keep(a)) {
                doc.get_object_mut(id)?.as_array_mut()?.clone_from(&items);
            }
        }
        Some(Object::Array(items)) => {
            let kept = keep(&items);
            let page = doc.get_object_mut(page_id)?.as_dict_mut()?;
            if kept.is_empty() {
                page.remove(b"Annots");
            } else {
                page.set("Annots", kept);
            }
        }
        _ => {}
    }
    Ok(())
}

/// Whether node `id` of the field tree stays once `gone_nodes` (fields)
/// and `gone_widgets` are taken out; trims its `/Kids` on the way. A field
/// left without any kid goes too.
fn keep_node(
    doc: &mut Document,
    id: ObjectId,
    gone_nodes: &HashSet<ObjectId>,
    gone_widgets: &HashSet<ObjectId>,
    depth: usize,
) -> bool {
    if gone_nodes.contains(&id) || gone_widgets.contains(&id) {
        return false;
    }
    let Ok(dict) = doc.get_dictionary(id) else { return false };
    let kids = refs_at(doc, dict, b"Kids");
    if kids.is_empty() || depth > MAX_DEPTH {
        return true;
    }
    let mut kept = Vec::with_capacity(kids.len());
    for kid in &kids {
        if keep_node(doc, *kid, gone_nodes, gone_widgets, depth + 1) {
            kept.push(Object::Reference(*kid));
        }
    }
    if kept.len() != kids.len() {
        if let Ok(dict) = doc.get_object_mut(id).and_then(Object::as_dict_mut) {
            dict.set("Kids", kept.clone());
        }
    }
    !kept.is_empty()
}

/// Takes fields and widgets out of the form's tree (and `/CO`); a form
/// left without fields goes from the catalog.
fn prune_tree(doc: &mut Document, gone_nodes: &HashSet<ObjectId>, gone_widgets: &HashSet<ObjectId>) -> Result<()> {
    let Some((_, form)) = acroform(doc) else { return Ok(()) };
    let roots = refs_at(doc, form, b"Fields");
    let co = refs_at(doc, form, b"CO");
    let mut kept = Vec::with_capacity(roots.len());
    for root in roots {
        if keep_node(doc, root, gone_nodes, gone_widgets, 0) {
            kept.push(Object::Reference(root));
        }
    }
    if kept.is_empty() {
        doc.catalog_mut()?.remove(b"AcroForm");
        return Ok(());
    }
    // A calculation of a field that's gone is dropped with it.
    let still: HashSet<ObjectId> = collect(doc).iter().flat_map(|f| f.nodes.clone()).collect();
    if let Some(form) = acroform_mut(doc) {
        form.set("Fields", kept);
        if form.has(b"CO") {
            let co: Vec<Object> = co
                .into_iter()
                .filter(|id| still.contains(id))
                .map(Object::Reference)
                .collect();
            form.set("CO", co);
        }
    }
    Ok(())
}

/// Flattens the form: the fields named (all of them with `None`) are drawn
/// into their pages' content as they look now and stop being fields - the
/// widgets leave `/Annots`, the fields the tree, and the AcroForm the
/// catalog once it has no field left. A widget without an appearance gets
/// one first; a hidden one is dropped without being drawn. The pages' own
/// content is wrapped, not decoded (see `content_scan.rs`).
pub fn flatten(doc: &mut Document, names: Option<&[String]>) -> Result<()> {
    let fields = collect(doc);
    if let Some(names) = names {
        if let Some(missing) = names.iter().find(|n| !fields.iter().any(|f| &&f.name == n)) {
            return Err(invalid(format!("il modulo non ha il campo «{}»", missing)));
        }
    }
    if acroform(doc).is_none() {
        return Ok(());
    }
    draw_missing(doc)?;

    let chosen: Vec<&RawField> = fields
        .iter()
        .filter(|f| names.is_none_or(|names| names.contains(&f.name)))
        .collect();
    let places = places(doc);
    let mut gone_nodes = HashSet::new();
    let mut gone_widgets = HashSet::new();
    let mut by_page: BTreeMap<ObjectId, Vec<(usize, ObjectId)>> = BTreeMap::new();
    for field in &chosen {
        gone_nodes.extend(field.nodes.iter().copied());
        for widget in &field.widgets {
            gone_widgets.insert(*widget);
            if let Some(place) = places.get(widget) {
                by_page.entry(place.page_id).or_default().push((place.order, *widget));
            }
        }
    }
    // Widgets of the fields that stay are left alone, even on these pages.
    for (page_id, mut widgets) in by_page {
        widgets.sort();
        let mut drawn = String::new();
        for (_, widget) in &widgets {
            let Some((xobject, m)) = appearance_to_draw(doc, *widget)? else {
                continue;
            };
            if drawn.is_empty() {
                super::stamp::materialize_inherited_resources(doc, page_id)?;
            }
            let name = format!("PdfrsFm{}", xobject.0);
            doc.add_xobject(page_id, name.as_bytes(), xobject)?;
            let m: Vec<String> = m.iter().map(|v| appearance::num(*v)).collect();
            drawn.push_str(&format!("q {} cm /{} Do Q\n", m.join(" "), name));
        }
        let gone: HashSet<ObjectId> = widgets.iter().map(|(_, w)| *w).collect();
        remove_annotations(doc, page_id, &gone)?;
        if !drawn.is_empty() {
            let original = doc.get_page_content(page_id);
            let mut content = Vec::with_capacity(original.len() + drawn.len() + 8);
            content.extend_from_slice(b"q\n");
            content.extend_from_slice(&original);
            content.extend_from_slice(b"\nQ\n");
            content.extend_from_slice(drawn.as_bytes());
            content_scan::set_page_content(doc, page_id, content)?;
        }
    }
    prune_tree(doc, &gone_nodes, &gone_widgets)?;
    // Nothing points at them any more: out of the file, rather than left
    // for a later prune. Their appearances stay, drawn by the pages now.
    for id in gone_widgets.iter().chain(gone_nodes.iter()) {
        doc.objects.remove(id);
    }
    Ok(())
}

/// The annotations of a page among `objects` (`/Annots` direct or not).
pub(crate) fn annotations_in(objects: &BTreeMap<ObjectId, Object>, page_id: ObjectId) -> Vec<ObjectId> {
    let follow = |object: &Object| -> Option<Object> {
        match object {
            Object::Reference(id) => objects.get(id).cloned(),
            other => Some(other.clone()),
        }
    };
    let Some(Object::Dictionary(page)) = objects.get(&page_id) else {
        return Vec::new();
    };
    match page.get(b"Annots").ok().and_then(follow) {
        Some(Object::Array(items)) => items.iter().filter_map(|i| i.as_reference().ok()).collect(),
        _ => Vec::new(),
    }
}

/// The annotations only on the pages that go (`gone`), not also on one
/// that stays (`kept`): what `prune_fields` takes out.
pub(crate) fn widgets_leaving(
    objects: &BTreeMap<ObjectId, Object>,
    gone: impl IntoIterator<Item = ObjectId>,
    kept: impl IntoIterator<Item = ObjectId>,
) -> HashSet<ObjectId> {
    let staying: HashSet<ObjectId> = kept.into_iter().flat_map(|p| annotations_in(objects, p)).collect();
    gone.into_iter()
        .flat_map(|p| annotations_in(objects, p))
        .filter(|a| !staying.contains(a))
        .collect()
}

/// For split and compose with pages left out: the widgets that were on
/// them (`gone`) leave the form, and so do the fields left without any
/// widget, which `/Fields` would otherwise keep in the file. Call before
/// `prune_objects`.
pub(crate) fn prune_fields(doc: &mut Document, gone: &HashSet<ObjectId>) -> Result<()> {
    if gone.is_empty() {
        return Ok(());
    }
    prune_tree(doc, &HashSet::new(), gone)
}

/// One source's form, as merge and compose carry it over.
pub(crate) struct FormParts {
    form: Dictionary,
    dr: Dictionary,
    fields: Vec<Object>,
}

/// Takes `doc`'s form for a merge (after renumbering, before its objects
/// join the others'). With `rename`, a root field whose name an earlier
/// document already uses (`taken`) is renamed with a suffix (`_2`, `_3`…),
/// so the same form merged twice stays two sets of fields, and the first
/// document's names - and the values pending on them - don't change.
pub(crate) fn take_form(doc: &mut Document, taken: &mut HashSet<String>, rename: bool) -> Option<FormParts> {
    let (_, form) = acroform(doc)?;
    let form = form.clone();
    let roots = refs_at(doc, &form, b"Fields");
    // The resource dictionaries resolved, their entries as they are: every
    // object of every source goes into the merged file.
    let mut dr = Dictionary::new();
    if let Some(found) = dict_at(doc, &form, b"DR") {
        for (key, value) in found.iter() {
            let value = match resolve(doc, value) {
                Object::Dictionary(d) => Object::Dictionary(d.clone()),
                _ => value.clone(),
            };
            dr.set(key.clone(), value);
        }
    }
    let mut renamed: HashMap<String, String> = HashMap::new();
    for root in &roots {
        let Some(name) = doc
            .get_dictionary(*root)
            .ok()
            .and_then(|d| d.get(b"T").ok())
            .and_then(|t| text_of(doc, t))
        else {
            continue;
        };
        if let Some(new) = renamed.get(&name) {
            if *new != name {
                if let Ok(dict) = doc.get_object_mut(*root).and_then(Object::as_dict_mut) {
                    dict.set("T", text_string(new));
                }
            }
            continue;
        }
        let mut new = name.clone();
        if rename && taken.contains(&name) {
            let mut n = 2;
            while taken.contains(&format!("{}_{}", name, n))
                || renamed.values().any(|v| *v == format!("{}_{}", name, n))
            {
                n += 1;
            }
            new = format!("{}_{}", name, n);
            if let Ok(dict) = doc.get_object_mut(*root).and_then(Object::as_dict_mut) {
                dict.set("T", text_string(&new));
            }
        }
        renamed.insert(name, new);
    }
    taken.extend(renamed.into_values());
    Some(FormParts {
        form,
        dr,
        fields: roots.into_iter().map(Object::Reference).collect(),
    })
}

/// The forms of the sources as one: the first's dictionary, every source's
/// fields, the resources together (the first name wins), `/NeedAppearances`
/// if any had it. The XFA of one form doesn't describe the others: with
/// more than one, it goes.
pub(crate) fn merge_forms(parts: Vec<FormParts>) -> Option<Dictionary> {
    let many = parts.len() > 1;
    let mut parts = parts.into_iter();
    let first = parts.next()?;
    let mut form = first.form;
    let mut fields = first.fields;
    let mut dr = first.dr;
    let flag = |form: &Dictionary| form.get(b"NeedAppearances").and_then(Object::as_bool).unwrap_or(false);
    let sig = |form: &Dictionary| form.get(b"SigFlags").and_then(Object::as_i64).unwrap_or(0);
    let mut need = flag(&form);
    let mut sig_flags = sig(&form);
    let mut co: Vec<Object> = form.get(b"CO").and_then(Object::as_array).cloned().unwrap_or_default();
    for part in parts {
        fields.extend(part.fields);
        need |= flag(&part.form);
        sig_flags |= sig(&part.form);
        co.extend(
            part.form
                .get(b"CO")
                .and_then(Object::as_array)
                .cloned()
                .unwrap_or_default(),
        );
        if !form.has(b"DA") {
            if let Ok(da) = part.form.get(b"DA") {
                form.set("DA", da.clone());
            }
        }
        for (category, entries) in part.dr.iter() {
            match (dr.get_mut(category), entries) {
                (Ok(Object::Dictionary(mine)), Object::Dictionary(theirs)) => {
                    for (name, value) in theirs.iter() {
                        if !mine.has(name) {
                            mine.set(name.clone(), value.clone());
                        }
                    }
                }
                (Err(_), _) => dr.set(category.clone(), entries.clone()),
                _ => {}
            }
        }
    }
    form.set("Fields", fields);
    if !dr.is_empty() {
        form.set("DR", dr);
    }
    if need {
        form.set("NeedAppearances", true);
    }
    if sig_flags != 0 {
        form.set("SigFlags", sig_flags);
    }
    if !co.is_empty() {
        form.set("CO", co);
    }
    if many {
        form.remove(b"XFA");
    }
    Some(form)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::operations::test_support::multi_page_document;

    /// Adds `/AcroForm` with these root fields to `doc`.
    pub(crate) fn set_form(doc: &mut Document, fields: Vec<ObjectId>) {
        let form = doc.add_object(dictionary! {
            "Fields" => fields.into_iter().map(Object::Reference).collect::<Vec<_>>(),
            "DA" => Object::string_literal("/Helv 0 Tf 0 g"),
            "DR" => dictionary! {
                "Font" => dictionary! {
                    "Helv" => dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" },
                },
            },
        });
        doc.catalog_mut().unwrap().set("AcroForm", form);
    }

    /// Puts annotation `id` in page `page`'s `/Annots`.
    pub(crate) fn on_page(doc: &mut Document, page: u32, id: ObjectId) {
        let page_id = doc.get_pages()[&page];
        let dict = doc.get_object_mut(page_id).unwrap().as_dict_mut().unwrap();
        let mut annots = dict
            .get(b"Annots")
            .and_then(Object::as_array)
            .cloned()
            .unwrap_or_default();
        annots.push(Object::Reference(id));
        dict.set("Annots", annots);
        doc.get_object_mut(id).unwrap().as_dict_mut().unwrap().set("P", page_id);
    }

    /// A text field merged with its widget, on `page` at `rect`.
    pub(crate) fn text_field(doc: &mut Document, name: &str, page: u32, rect: [f64; 4], extra: Dictionary) -> ObjectId {
        let mut dict = dictionary! {
            "Type" => "Annot",
            "Subtype" => "Widget",
            "FT" => "Tx",
            "T" => Object::string_literal(name),
            "Rect" => rect.iter().map(|v| Object::Real(*v as f32)).collect::<Vec<_>>(),
        };
        for (key, value) in extra {
            dict.set(key, value);
        }
        let id = doc.add_object(dict);
        on_page(doc, page, id);
        id
    }

    /// A check box with appearances for "Si" and "Off".
    pub(crate) fn check_box(doc: &mut Document, name: &str, page: u32, rect: [f64; 4]) -> ObjectId {
        let on = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()] },
            b"0 0 1 rg 0 0 10 10 re f".to_vec(),
        ));
        let off = doc.add_object(Stream::new(
            dictionary! { "Type" => "XObject", "Subtype" => "Form", "BBox" => vec![0.into(), 0.into(), 10.into(), 10.into()] },
            Vec::new(),
        ));
        text_field(
            doc,
            name,
            page,
            rect,
            dictionary! {
                "FT" => "Btn",
                "AS" => "Off",
                "V" => "Off",
                "AP" => dictionary! { "N" => dictionary! { "Si" => on, "Off" => off } },
            },
        )
    }

    fn form_of(doc: &Document) -> FormReport {
        read(doc).unwrap()
    }

    fn field<'a>(report: &'a FormReport, name: &str) -> &'a FormField {
        report
            .fields
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("no field {}", name))
    }

    fn fill_one(doc: &mut Document, name: &str, value: Option<FieldValue>) -> Result<()> {
        let mut values = BTreeMap::new();
        values.insert(name.to_string(), value);
        fill(doc, &values)
    }

    fn text(value: &str) -> Option<FieldValue> {
        Some(FieldValue::Text(value.to_string()))
    }

    #[test]
    fn a_document_without_a_form_reads_as_empty() {
        let doc = multi_page_document(1);
        let report = form_of(&doc);
        assert!(report.fields.is_empty());
        assert_eq!(report.xfa, Xfa::None);
    }

    #[test]
    fn reads_names_inheritance_and_tab_order() {
        let mut doc = multi_page_document(2);
        // A parent "persona" with two kids that inherit /FT and /DA from it.
        let parent = doc.new_object_id();
        let kid = |doc: &mut Document, name: &str, page: u32, top: f64| {
            let id = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Widget",
                "T" => Object::string_literal(name),
                "Parent" => parent,
                "Rect" => vec![100.into(), Object::Real((top - 20.0) as f32), 300.into(), Object::Real(top as f32)],
            });
            on_page(doc, page, id);
            id
        };
        // On page 1 the second one comes first in /Annots, but higher up.
        let cognome = kid(&mut doc, "cognome", 1, 700.0);
        let nome = kid(&mut doc, "nome", 1, 760.0);
        let eta = kid(&mut doc, "eta", 2, 760.0);
        doc.objects.insert(
            parent,
            Object::Dictionary(dictionary! {
                "T" => Object::string_literal("persona"),
                "FT" => "Tx",
                "Ff" => 2,
                "DA" => Object::string_literal("/TiRo 11 Tf 1 0 0 rg"),
                "Kids" => vec![cognome.into(), nome.into(), eta.into()],
            }),
        );
        set_form(&mut doc, vec![parent]);

        let report = form_of(&doc);
        let names: Vec<&str> = report.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["persona.cognome", "persona.nome", "persona.eta"],
            "the order of /Annots"
        );

        let nome_field = field(&report, "persona.nome");
        assert_eq!(nome_field.kind, FieldKind::Text);
        assert!(nome_field.required, "/Ff inherited");
        assert_eq!(nome_field.font.family, "times");
        assert_eq!(nome_field.font.size, 11.0);
        assert_eq!(nome_field.font.color, "#ff0000");
        let w = &nome_field.widgets[0];
        assert_eq!(w.page, 1);
        assert!((w.x - 100.0 / 595.0).abs() < 1e-6, "{:?}", w);
        assert!((w.y - (842.0 - 760.0) / 842.0).abs() < 1e-6, "{:?}", w);
        assert!((w.width - 200.0 / 595.0).abs() < 1e-6, "{:?}", w);

        // By rows, the higher one comes first.
        let page_id = doc.get_pages()[&1];
        doc.get_object_mut(page_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Tabs", "R");
        let names: Vec<String> = form_of(&doc).fields.into_iter().map(|f| f.name).collect();
        assert_eq!(names, vec!["persona.nome", "persona.cognome", "persona.eta"]);
    }

    #[test]
    fn a_widget_on_a_turned_page_reads_as_shown() {
        let mut doc = multi_page_document(1);
        let page_id = doc.get_pages()[&1];
        doc.get_object_mut(page_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("Rotate", 90);
        // Bottom-left corner of the MediaBox, turned upright by /MK /R 90.
        let id = text_field(
            &mut doc,
            "x",
            1,
            [0.0, 0.0, 20.0, 100.0],
            dictionary! { "MK" => dictionary! { "R" => 90 } },
        );
        set_form(&mut doc, vec![id]);
        let report = form_of(&doc);
        let w = &report.fields[0].widgets[0];
        // Shown turned clockwise: the bottom-left corner goes to the top left.
        assert!(w.x.abs() < 1e-6 && w.y.abs() < 1e-6, "{:?}", w);
        assert!((w.width - 100.0 / 842.0).abs() < 1e-6, "{:?}", w);
        assert!((w.height - 20.0 / 595.0).abs() < 1e-6, "{:?}", w);
        assert_eq!(w.rotation, 0, "upright as shown");
    }

    #[test]
    fn fills_text_with_its_appearance_and_utf16() {
        let mut doc = multi_page_document(1);
        let id = text_field(&mut doc, "citta", 1, [100.0, 700.0, 300.0, 720.0], Dictionary::new());
        set_form(&mut doc, vec![id]);

        fill_one(&mut doc, "citta", text("Forlì")).unwrap();
        let dict = doc.get_dictionary(id).unwrap();
        let v = dict.get(b"V").unwrap().as_str().unwrap();
        assert!(v.starts_with(b"\xFE\xFF"), "non-ASCII is UTF-16: {:?}", v);
        assert_eq!(field(&form_of(&doc), "citta").value, text("Forlì"));

        let ap = dict
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap()
            .as_reference()
            .unwrap();
        let stream = doc.get_object(ap).unwrap().as_stream().unwrap();
        let content = stream.decompressed_content().unwrap_or_else(|_| stream.content.clone());
        let content = String::from_utf8_lossy(&content);
        // "Forlì" in WinAnsi: 46 6F 72 6C EC.
        assert!(content.contains("<466F726CEC> Tj"), "{}", content);
        assert!(content.contains("/Tx BMC"), "{}", content);

        // Emptied: no /V, an appearance with nothing written.
        fill_one(&mut doc, "citta", None).unwrap();
        assert!(!doc.get_dictionary(id).unwrap().has(b"V"));
        assert_eq!(field(&form_of(&doc), "citta").value, None);
    }

    #[test]
    fn turns_check_boxes_on_and_off() {
        let mut doc = multi_page_document(1);
        let id = check_box(&mut doc, "privacy", 1, [100.0, 600.0, 110.0, 610.0]);
        set_form(&mut doc, vec![id]);
        let report = form_of(&doc);
        assert_eq!(field(&report, "privacy").kind, FieldKind::Checkbox);
        assert_eq!(field(&report, "privacy").widgets[0].on_state.as_deref(), Some("Si"));
        assert_eq!(field(&report, "privacy").value, None);

        fill_one(&mut doc, "privacy", Some(FieldValue::Bool(true))).unwrap();
        let dict = doc.get_dictionary(id).unwrap();
        assert_eq!(dict.get(b"AS").unwrap().as_name().unwrap(), b"Si");
        assert_eq!(dict.get(b"V").unwrap().as_name().unwrap(), b"Si");
        assert_eq!(field(&form_of(&doc), "privacy").value, text("Si"));

        fill_one(&mut doc, "privacy", text("Off")).unwrap();
        assert_eq!(
            doc.get_dictionary(id).unwrap().get(b"AS").unwrap().as_name().unwrap(),
            b"Off"
        );
        assert!(fill_one(&mut doc, "privacy", text("Forse")).is_err());
    }

    #[test]
    fn radio_buttons_share_a_value() {
        let mut doc = multi_page_document(1);
        let parent = doc.new_object_id();
        let mut kids = Vec::new();
        for (i, state) in ["A", "B", "C"].iter().enumerate() {
            let on = doc.add_object(Stream::new(dictionary! {}, b"0 g 0 0 5 5 re f".to_vec()));
            let off = doc.add_object(Stream::new(dictionary! {}, Vec::new()));
            let mut states = Dictionary::new();
            states.set(*state, on);
            states.set("Off", off);
            let x = 100.0 + 20.0 * i as f64;
            let id = doc.add_object(dictionary! {
                "Type" => "Annot",
                "Subtype" => "Widget",
                "Parent" => parent,
                "AS" => "Off",
                "Rect" => vec![Object::Real(x as f32), 500.into(), Object::Real((x + 10.0) as f32), 510.into()],
                "AP" => dictionary! { "N" => states },
            });
            on_page(&mut doc, 1, id);
            kids.push(id);
        }
        doc.objects.insert(
            parent,
            Object::Dictionary(dictionary! {
                "T" => Object::string_literal("scelta"),
                "FT" => "Btn",
                "Ff" => FF_RADIO,
                "Kids" => kids.iter().map(|k| Object::Reference(*k)).collect::<Vec<_>>(),
            }),
        );
        set_form(&mut doc, vec![parent]);

        fill_one(&mut doc, "scelta", text("B")).unwrap();
        let states: Vec<Vec<u8>> = kids
            .iter()
            .map(|k| {
                doc.get_dictionary(*k)
                    .unwrap()
                    .get(b"AS")
                    .unwrap()
                    .as_name()
                    .unwrap()
                    .to_vec()
            })
            .collect();
        assert_eq!(states, vec![b"Off".to_vec(), b"B".to_vec(), b"Off".to_vec()]);
        assert_eq!(
            doc.get_dictionary(parent)
                .unwrap()
                .get(b"V")
                .unwrap()
                .as_name()
                .unwrap(),
            b"B"
        );
        let report = form_of(&doc);
        assert_eq!(field(&report, "scelta").kind, FieldKind::Radio);
        assert_eq!(field(&report, "scelta").widgets.len(), 3);
        assert!(fill_one(&mut doc, "scelta", Some(FieldValue::Bool(true))).is_err());
    }

    #[test]
    fn choices_are_checked_against_the_options() {
        let mut doc = multi_page_document(1);
        let opt = vec![
            Object::Array(vec![Object::string_literal("it"), Object::string_literal("Italia")]),
            Object::string_literal("Francia"),
        ];
        let combo = text_field(
            &mut doc,
            "paese",
            1,
            [100.0, 400.0, 300.0, 420.0],
            dictionary! { "FT" => "Ch", "Ff" => FF_COMBO, "Opt" => opt.clone() },
        );
        let list = text_field(
            &mut doc,
            "lingue",
            1,
            [100.0, 300.0, 300.0, 380.0],
            dictionary! { "FT" => "Ch", "Ff" => FF_MULTI_SELECT, "Opt" => opt },
        );
        set_form(&mut doc, vec![combo, list]);
        let report = form_of(&doc);
        assert_eq!(field(&report, "paese").kind, FieldKind::Combo);
        assert_eq!(
            field(&report, "paese").options[0],
            FieldOption {
                export: "it".into(),
                label: "Italia".into()
            }
        );
        assert_eq!(field(&report, "lingue").value, Some(FieldValue::Many(vec![])));

        assert!(fill_one(&mut doc, "paese", text("Spagna")).is_err(), "not a choice");
        fill_one(&mut doc, "paese", text("it")).unwrap();
        let mut values = BTreeMap::new();
        values.insert(
            "lingue".to_string(),
            Some(FieldValue::Many(vec!["it".into(), "Francia".into()])),
        );
        fill(&mut doc, &values).unwrap();
        let report = form_of(&doc);
        assert_eq!(field(&report, "paese").value, text("it"));
        assert_eq!(
            field(&report, "lingue").value,
            Some(FieldValue::Many(vec!["it".into(), "Francia".into()]))
        );
        let indices = doc
            .get_dictionary(list)
            .unwrap()
            .get(b"I")
            .unwrap()
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(indices, vec![Object::Integer(0), Object::Integer(1)]);

        // The menu draws the label, not the export value.
        let ap = doc
            .get_dictionary(combo)
            .unwrap()
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap();
        let stream = doc.get_object(ap.as_reference().unwrap()).unwrap().as_stream().unwrap();
        let content = String::from_utf8_lossy(&stream.decompressed_content().unwrap()).into_owned();
        assert!(content.contains("<4974616C6961>"), "Italia: {}", content);
    }

    #[test]
    fn refuses_unknown_read_only_and_too_long_values_and_changes_nothing() {
        let mut doc = multi_page_document(1);
        let a = text_field(&mut doc, "a", 1, [0.0, 0.0, 100.0, 20.0], Dictionary::new());
        let b = text_field(
            &mut doc,
            "b",
            1,
            [0.0, 30.0, 100.0, 50.0],
            dictionary! { "Ff" => FF_READ_ONLY },
        );
        let c = text_field(
            &mut doc,
            "c",
            1,
            [0.0, 60.0, 100.0, 80.0],
            dictionary! { "MaxLen" => 3 },
        );
        set_form(&mut doc, vec![a, b, c]);
        let mut values = BTreeMap::new();
        values.insert("a".to_string(), text("ok"));
        values.insert("nessuno".to_string(), text("x"));
        assert!(fill(&mut doc, &values).is_err());
        assert!(!doc.get_dictionary(a).unwrap().has(b"V"), "nothing written");
        assert!(fill_one(&mut doc, "b", text("x")).is_err());
        assert!(fill_one(&mut doc, "c", text("abcd")).is_err());
        fill_one(&mut doc, "c", text("abc")).unwrap();
        assert!(field(&form_of(&doc), "b").read_only);
        assert_eq!(field(&form_of(&doc), "c").max_len, Some(3));
    }

    #[test]
    fn draws_fields_without_appearances_and_drops_hybrid_xfa() {
        let mut doc = multi_page_document(1);
        let a = text_field(&mut doc, "a", 1, [0.0, 0.0, 100.0, 20.0], Dictionary::new());
        let b = text_field(
            &mut doc,
            "b",
            1,
            [0.0, 30.0, 100.0, 50.0],
            dictionary! { "V" => Object::string_literal("gia scritto") },
        );
        // A check box without appearances: it gets a ZapfDingbats mark.
        let c = text_field(
            &mut doc,
            "c",
            1,
            [0.0, 60.0, 12.0, 72.0],
            dictionary! { "FT" => "Btn", "DA" => Object::string_literal("/ZaDb 0 Tf 0 g") },
        );
        set_form(&mut doc, vec![a, b, c]);
        acroform_mut(&mut doc).unwrap().set("XFA", Object::Array(vec![]));
        assert_eq!(form_of(&doc).xfa, Xfa::Hybrid);

        fill_one(&mut doc, "c", Some(FieldValue::Bool(true))).unwrap();
        for id in [a, b, c] {
            assert!(
                doc.get_dictionary(id).unwrap().get(b"AP").is_ok(),
                "{:?} has an appearance",
                id
            );
        }
        let normal = doc
            .get_dictionary(c)
            .unwrap()
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap();
        let states = normal.as_dict().unwrap();
        assert!(states.has(b"Yes") && states.has(b"Off"));
        assert_eq!(
            doc.get_dictionary(c).unwrap().get(b"AS").unwrap().as_name().unwrap(),
            b"Yes"
        );
        assert_eq!(form_of(&doc).xfa, Xfa::None);
    }

    /// `tests/fixtures/forms.pdf` (see `examples/gen_fixtures.rs`), read and
    /// filled in whole. With `PDFRS_FORMS_OUT` set, the filled file is
    /// written there to look at.
    #[test]
    fn reads_and_fills_the_fixture() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/forms.pdf");
        let mut doc = Document::load(path).unwrap();
        let report = form_of(&doc);
        let names: Vec<&str> = report.fields.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "nome",
                "email",
                "note",
                "cap",
                "codice",
                "privacy",
                "taglia",
                "newsletter",
                "paese",
                "lingue",
                "data"
            ]
        );
        assert_eq!(field(&report, "taglia").value, text("M"));
        assert_eq!(field(&report, "codice").value, text("ABC-123"));
        assert!(field(&report, "email").required && field(&report, "codice").read_only);
        assert!(field(&report, "cap").comb && field(&report, "note").multiline);
        let data = field(&report, "data");
        assert_eq!(data.widgets.iter().map(|w| w.page).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(data.widgets[1].rotation, 0, "turned back upright by /MK /R");

        let mut values = BTreeMap::new();
        for (name, value) in [
            ("nome", text("Mario Rossi")),
            ("email", text("mario@example.com")),
            (
                "note",
                text("Prima riga lunga abbastanza da andare a capo da sola.\nSeconda riga: perché no?"),
            ),
            ("cap", text("47121")),
            ("privacy", Some(FieldValue::Bool(true))),
            ("taglia", text("L")),
            ("newsletter", Some(FieldValue::Bool(true))),
            ("paese", text("fr")),
            ("lingue", Some(FieldValue::Many(vec!["it".into(), "de".into()]))),
            ("data", text("02/12/2026")),
        ] {
            values.insert(name.to_string(), value);
        }
        fill(&mut doc, &values).unwrap();
        let report = form_of(&doc);
        for (name, value) in &values {
            let expected = match value {
                Some(FieldValue::Bool(true)) => field(&report, name).widgets[0].on_state.clone().map(FieldValue::Text),
                other => other.clone(),
            };
            assert_eq!(&field(&report, name).value, &expected, "{}", name);
        }
        if let Ok(dir) = std::env::var("PDFRS_FORMS_OUT") {
            doc.save(std::path::Path::new(&dir).join("forms-filled.pdf")).unwrap();
        }
    }

    fn fixture() -> Document {
        Document::load(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/forms.pdf")).unwrap()
    }

    fn saved(doc: &mut Document) -> Vec<u8> {
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        bytes
    }

    fn widget_count(doc: &Document) -> usize {
        doc.objects
            .values()
            .filter(|o| o.as_dict().map(is_widget).unwrap_or(false))
            .count()
    }

    fn filled_fixture() -> Document {
        let mut doc = fixture();
        let mut values = BTreeMap::new();
        values.insert("nome".to_string(), text("Mario Rossi"));
        values.insert("privacy".to_string(), Some(FieldValue::Bool(true)));
        values.insert("data".to_string(), text("02/12/2026"));
        fill(&mut doc, &values).unwrap();
        doc
    }

    #[test]
    fn flattening_draws_the_fields_into_the_pages_and_drops_the_form() {
        let mut doc = filled_fixture();
        flatten(&mut doc, None).unwrap();
        assert!(form_of(&doc).fields.is_empty());
        assert!(!doc.catalog().unwrap().has(b"AcroForm"));
        for (_, page_id) in doc.get_pages() {
            let annots = refs_at(&doc, doc.get_dictionary(page_id).unwrap(), b"Annots");
            assert!(annots.is_empty(), "no widget left on the page");
        }
        let content = String::from_utf8_lossy(&doc.get_page_content(doc.get_pages()[&1])).into_owned();
        assert!(content.contains(" Do Q"), "{}", content);
    }

    #[test]
    fn flattening_some_fields_keeps_the_others() {
        let mut doc = filled_fixture();
        assert!(flatten(&mut doc, Some(&["nessuno".to_string()])).is_err());
        flatten(&mut doc, Some(&["nome".to_string(), "data".to_string()])).unwrap();
        let report = form_of(&doc);
        assert!(report.fields.iter().all(|f| f.name != "nome" && f.name != "data"));
        assert_eq!(report.fields.len(), 9);
        assert_eq!(field(&report, "privacy").value, text("Si"));
        // Still fillable.
        fill_one(&mut doc, "email", text("a@b.it")).unwrap();
    }

    #[cfg(feature = "preview")]
    #[test]
    fn a_flattened_page_looks_the_same() {
        use crate::operations::preview::PreviewDocument;

        let render = |doc: &mut Document, page: u32| {
            let preview = PreviewDocument::new(saved(doc)).unwrap();
            preview.render_pixels(page, 1.0).unwrap()
        };
        let mut doc = filled_fixture();
        let before = [render(&mut doc, 1), render(&mut doc, 2)];
        flatten(&mut doc, None).unwrap();
        let after = [render(&mut doc, 1), render(&mut doc, 2)];
        for (b, a) in before.iter().zip(after.iter()) {
            assert_eq!((b.0, b.1), (a.0, a.1));
            let different =
                b.2.chunks(4)
                    .zip(a.2.chunks(4))
                    .filter(|(x, y)| x.iter().zip(y.iter()).any(|(p, q)| (*p as i32 - *q as i32).abs() > 8));
            let ink = b.2.chunks(4).filter(|p| p[0] < 128).count();
            assert!(ink > 100, "something is drawn");
            assert!(different.count() * 100 < ink, "drawn the same");
        }
    }

    #[test]
    fn merging_the_same_form_twice_keeps_two_sets_of_fields() {
        let first = filled_fixture();
        let second = filled_fixture();
        let mut merged = crate::operations::merge::merge(vec![first, second]).unwrap();
        let report = form_of(&merged);
        assert_eq!(report.fields.len(), 22);
        assert_eq!(field(&report, "nome").value, text("Mario Rossi"));
        assert_eq!(field(&report, "nome_2").value, text("Mario Rossi"));
        assert_eq!(field(&report, "nome_2").widgets[0].page, 3);
        assert_eq!(
            field(&report, "data_2")
                .widgets
                .iter()
                .map(|w| w.page)
                .collect::<Vec<_>>(),
            vec![3, 4]
        );
        // Filled apart.
        fill_one(&mut merged, "nome_2", text("Anna")).unwrap();
        let report = form_of(&merged);
        assert_eq!(field(&report, "nome").value, text("Mario Rossi"));
        assert_eq!(field(&report, "nome_2").value, text("Anna"));
        // And a document without a form merges with one that has it.
        let plain = multi_page_document(1);
        let merged = crate::operations::merge::merge(vec![plain, fixture()]).unwrap();
        assert_eq!(form_of(&merged).fields.len(), 11);
    }

    #[test]
    fn compose_and_split_leave_no_orphan_fields() {
        use crate::operations::compose::{compose, PageRef};
        use crate::operations::split::{split, PageRange};

        // Page 2 only: of the fields, just "data" has a widget there.
        let only_second = compose(vec![filled_fixture()], &[PageRef { source: 0, page: 2 }]).unwrap();
        let report = form_of(&only_second);
        assert_eq!(
            report.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            vec!["data"]
        );
        assert_eq!(field(&report, "data").widgets.len(), 1);
        assert_eq!(
            widget_count(&only_second),
            1,
            "the other widgets are gone from the file"
        );

        // Page 1 only: "data" keeps its first widget.
        let only_first = compose(vec![filled_fixture()], &[PageRef { source: 0, page: 1 }]).unwrap();
        let report = form_of(&only_first);
        assert_eq!(report.fields.len(), 11);
        assert_eq!(field(&report, "data").widgets.len(), 1);
        assert_eq!(widget_count(&only_first), 13);

        let parts = split(&filled_fixture(), &[PageRange { start: 2, end: 2 }]).unwrap();
        let report = form_of(&parts[0]);
        assert_eq!(
            report.fields.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(),
            vec!["data"]
        );
        assert_eq!(widget_count(&parts[0]), 1);
        // Reordered, nothing is lost.
        let both = compose(
            vec![filled_fixture()],
            &[PageRef { source: 0, page: 2 }, PageRef { source: 0, page: 1 }],
        )
        .unwrap();
        assert_eq!(form_of(&both).fields.len(), 11);
        assert_eq!(widget_count(&both), 14);
    }

    #[test]
    fn n_up_and_booklet_keep_the_values_drawn() {
        let sheet = crate::operations::nup::nup(&filled_fixture(), Default::default()).unwrap();
        assert!(!sheet.catalog().unwrap().has(b"AcroForm"));
        assert_eq!(widget_count(&sheet), 0);
        let booklet = crate::operations::booklet::booklet(&filled_fixture(), Default::default()).unwrap();
        assert!(!booklet.catalog().unwrap().has(b"AcroForm"));
        // The value is in the drawing: one of the Forms shows it.
        let shows_value = booklet.objects.values().filter_map(|o| o.as_stream().ok()).any(|s| {
            let data = s.decompressed_content().unwrap_or_else(|_| s.content.clone());
            // "Mario" in WinAnsi, as a hex string.
            String::from_utf8_lossy(&data).contains("<4D6172696F")
        });
        assert!(shows_value);
    }

    #[test]
    fn a_form_with_restrictions_is_filled_and_encrypted_again() {
        use crate::operations::crypto;

        let mut original = fixture();
        crypto::encrypt(&mut original, "proprietario", "", Default::default()).unwrap();
        let original = saved(&mut original);
        let mut doc = crypto::load_decrypted(&original, "").unwrap();
        fill_one(&mut doc, "nome", text("Cifrato")).unwrap();
        crypto::restore_encryption(&original, &mut doc).unwrap();
        let again = crypto::load_decrypted(&saved(&mut doc), "").unwrap();
        assert_eq!(field(&form_of(&again), "nome").value, text("Cifrato"));
    }

    #[cfg(feature = "preview")]
    #[test]
    fn the_preview_shows_the_value() {
        use crate::operations::preview::PreviewDocument;

        let mut doc = multi_page_document(1);
        // A big field in the middle of the page, empty, no border.
        let id = text_field(
            &mut doc,
            "nome",
            1,
            [100.0, 300.0, 500.0, 500.0],
            dictionary! { "DA" => Object::string_literal("/Helv 120 Tf 1 0 0 rg") },
        );
        set_form(&mut doc, vec![id]);

        let red_pixels = |doc: &mut Document| {
            let mut bytes = Vec::new();
            doc.save_to(&mut bytes).unwrap();
            let preview = PreviewDocument::new(bytes).unwrap();
            let (_, _, pixels) = preview.render_pixels(1, 0.5).unwrap();
            pixels
                .chunks(4)
                .filter(|p| p[0] > 200 && p[1] < 80 && p[2] < 80)
                .count()
        };
        fill_one(&mut doc, "nome", None).unwrap();
        assert_eq!(red_pixels(&mut doc), 0);
        fill_one(&mut doc, "nome", text("MM")).unwrap();
        assert!(red_pixels(&mut doc) > 500, "the red text shows");
    }
}
