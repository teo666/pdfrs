//! The text of a page with where it is, for searching and selecting: every
//! glyph hayro would draw (invisible OCR text included), with the Unicode it
//! stands for and its box as fractions of the page *as shown* (the visible
//! part, `/Rotate` applied, from the top-left corner) - the frame of
//! annotations, image moves and crops, so a match is highlighted with no
//! arithmetic in the app.
//!
//! The Unicode comes from hayro's fallback chain (`ToUnicode`, then the
//! glyph's name through the Adobe Glyph List, then names like `uni0041`):
//! good for search, not a guarantee. Glyphs it can't map are left out.

use hayro::hayro_interpret::font::{Glyph, GlyphRun};
use hayro::hayro_interpret::hayro_syntax::object::Dict;
use hayro::hayro_interpret::hayro_syntax::page::Page;
use hayro::hayro_interpret::kurbo::{Affine, BezPath, Point, Rect, Shape};
use hayro::hayro_interpret::{
    interpret_page, BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, InterpreterCache,
    InterpreterSettings, SoftMask, TransformExt,
};
use serde::Serialize;

/// One glyph: what it reads as, and its box on the page as shown.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TextGlyph {
    /// What the glyph reads as: usually one character, more for a ligature.
    pub s: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// The glyphs of one text-showing operation, in the order they're drawn.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TextRun {
    pub glyphs: Vec<TextGlyph>,
}

/// Where a glyph's box sits in its own space (1000 units to the em): from
/// the descender to the ascender of a typical font. The same for every glyph
/// of a run, so a line's highlights line up.
const DESCENT: f64 = -200.0;
const ASCENT: f64 = 800.0;

/// Collects the glyph runs, in device space (the page as shown, one unit a point).
struct TextDevice {
    runs: Vec<TextRun>,
    size: (f64, f64),
}

impl TextDevice {
    fn glyph_box(&self, transform: Affine, advance: f64) -> Option<(f32, f32, f32, f32)> {
        let corners = [
            Point::new(0.0, DESCENT),
            Point::new(advance, DESCENT),
            Point::new(advance, ASCENT),
            Point::new(0.0, ASCENT),
        ]
        .map(|p| transform * p);
        let bounds = corners
            .iter()
            .skip(1)
            .fold(Rect::from_points(corners[0], corners[0]), |rect, p| rect.union_pt(*p));
        let (width, height) = self.size;
        if !bounds.is_finite() || width <= 0.0 || height <= 0.0 {
            return None;
        }
        Some((
            (bounds.x0 / width) as f32,
            (bounds.y0 / height) as f32,
            (bounds.width() / width) as f32,
            (bounds.height() / height) as f32,
        ))
    }
}

impl<'a> Device<'a> for TextDevice {
    fn draw_glyph_run(&mut self, glyph_run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, _: &DrawMode) {
        let mut glyphs = Vec::new();
        for glyph in glyph_run.glyphs() {
            let Some(unicode) = glyph.as_unicode() else { continue };
            let s = match unicode {
                hayro::hayro_interpret::hayro_cmap::BfString::Char(c) => c.to_string(),
                hayro::hayro_interpret::hayro_cmap::BfString::String(s) => s,
            };
            if s.is_empty() {
                continue;
            }
            // The advance, in the glyph's 1000-unit space; for a glyph
            // without one, the width of its outline.
            let advance = match &**glyph {
                Glyph::Outline(outline) => outline
                    .advance_width()
                    .map(f64::from)
                    .filter(|a| *a > 0.0)
                    .unwrap_or_else(|| outline.outline().bounding_box().x1.max(250.0)),
                Glyph::Type3(type3) => type3
                    .advance_width()
                    .map(f64::from)
                    .filter(|a| *a > 0.0)
                    .unwrap_or(500.0),
            };
            if let Some((x, y, w, h)) = self.glyph_box(props.transform * glyph.transform(), advance) {
                glyphs.push(TextGlyph { s, x, y, w, h });
            }
        }
        if !glyphs.is_empty() {
            self.runs.push(TextRun { glyphs });
        }
    }

    fn draw_path(&mut self, _: &BezPath, _: DrawProps<'a>, _: &DrawMode) {}
    fn push_clip_path(&mut self, _: &ClipPath) {}
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {}
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}
    fn begin_marked_content(&mut self, _: &[u8], _: Option<&Dict<'_>>) {}
}

/// The text runs of `page`, as hayro reads them.
pub fn page_text(page: &Page<'_>) -> Vec<TextRun> {
    let (width, height) = page.render_dimensions();
    let transform = page.initial_transform(true).to_kurbo();
    let cache = InterpreterCache::new();
    let bbox = Rect::new(0.0, 0.0, width as f64, height as f64);
    let mut context = Context::new(transform, bbox, &cache, page.xref(), InterpreterSettings::default());
    let mut device = TextDevice {
        runs: Vec::new(),
        size: (width as f64, height as f64),
    };
    interpret_page(page, &mut context, &mut device);
    device.runs
}

#[cfg(test)]
mod tests {
    use crate::operations::preview::PreviewDocument;
    use crate::operations::test_support::multi_page_document;

    fn document(rotate: i64) -> PreviewDocument {
        let mut doc = multi_page_document(1);
        if rotate != 0 {
            let id = doc.get_pages()[&1];
            doc.get_object_mut(id)
                .unwrap()
                .as_dict_mut()
                .unwrap()
                .set("Rotate", rotate);
        }
        let mut bytes = Vec::new();
        doc.save_to(&mut bytes).unwrap();
        PreviewDocument::new(bytes).unwrap()
    }

    #[test]
    fn reads_the_text_with_each_glyph_where_it_is_drawn() {
        let runs = document(0).page_text(1).unwrap();
        let text: String = runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|g| g.s.as_str()))
            .collect();
        assert_eq!(text, "Test page");
        let glyphs = &runs[0].glyphs;
        // "Test page" in Courier 24 at (72, 720) on a 595 x 842 page:
        // every glyph 600/1000 em = 14.4 pt wide, one after the other.
        let t = &glyphs[0];
        assert!((t.x - 72.0 / 595.0).abs() < 0.002, "{:?}", t);
        assert!((t.w - 14.4 / 595.0).abs() < 0.002, "{:?}", t);
        // From 0.2 em below the baseline to 0.8 em above, measured from the top.
        assert!((t.y - (842.0 - 720.0 - 19.2) / 842.0).abs() < 0.002, "{:?}", t);
        assert!((t.h - 24.0 / 842.0).abs() < 0.002, "{:?}", t);
        assert!((glyphs[1].x - (72.0 + 14.4) / 595.0).abs() < 0.002, "{:?}", glyphs[1]);
    }

    #[test]
    fn on_a_turned_page_the_boxes_turn_with_it() {
        // Turned a quarter clockwise, the line runs down the page shown,
        // near its right edge.
        let runs = document(90).page_text(1).unwrap();
        let glyphs = &runs[0].glyphs;
        assert!(glyphs[1].y > glyphs[0].y, "{:?}", glyphs);
        assert!(glyphs[0].x > 0.7, "{:?}", glyphs[0]);
        // The page shown is 842 x 595: across, the em (24 pt); down, the advance (14.4 pt).
        assert!((glyphs[0].w * 842.0 - 24.0).abs() < 1.0, "{:?}", glyphs[0]);
        assert!((glyphs[0].h * 595.0 - 14.4).abs() < 1.0, "{:?}", glyphs[0]);
    }
}
