//! Appearance streams for form fields: what a reader draws in a widget's box.
//!
//! Generated rather than left to `/NeedAppearances`: that flag is deprecated
//! in PDF 2.0, and many readers - hayro, which draws the previews, among
//! them - ignore it, so a field without an appearance shows nothing. The
//! streams here are content in the widget's own space (`/BBox [0 0 w h]`,
//! turned by `/MK /R` through `/Matrix`), set in a standard font with
//! WinAnsiEncoding, like `text.rs`: whatever is outside it comes out as `?`.

use super::text::{encode_win_ansi, FontFace, TextAlign};

/// A colour as `/DA` and `/MK` give it: gray, RGB or CMYK, 0..1.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Color {
    Gray(f64),
    Rgb([f64; 3]),
    Cmyk([f64; 4]),
}

impl Color {
    /// From the numbers of a `/MK /BG`-style array: 1, 3 or 4 of them (none
    /// means transparent).
    pub(crate) fn from_components(values: &[f64]) -> Option<Color> {
        match *values {
            [g] => Some(Color::Gray(g)),
            [r, g, b] => Some(Color::Rgb([r, g, b])),
            [c, m, y, k] => Some(Color::Cmyk([c, m, y, k])),
            _ => None,
        }
    }

    /// The fill operator setting it (`g`, `rg`, `k`), or with `stroke` the
    /// stroke one (`G`, `RG`, `K`).
    fn operator(&self, stroke: bool) -> String {
        let (values, op): (Vec<f64>, &str) = match self {
            Color::Gray(g) => (vec![*g], "g"),
            Color::Rgb(c) => (c.to_vec(), "rg"),
            Color::Cmyk(c) => (c.to_vec(), "k"),
        };
        let numbers: Vec<String> = values.iter().map(|v| num(*v)).collect();
        let op = if stroke { op.to_uppercase() } else { op.to_string() };
        format!("{} {}", numbers.join(" "), op)
    }

    /// `#rrggbb`, for the app (CMYK converted naively).
    pub(crate) fn to_hex(&self) -> String {
        let [r, g, b] = match *self {
            Color::Gray(g) => [g, g, g],
            Color::Rgb(c) => c,
            Color::Cmyk([c, m, y, k]) => [(1.0 - c) * (1.0 - k), (1.0 - m) * (1.0 - k), (1.0 - y) * (1.0 - k)],
        };
        let byte = |v: f64| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        format!("#{:02x}{:02x}{:02x}", byte(r), byte(g), byte(b))
    }
}

/// A number for a content stream: no exponent, as few digits as it needs.
pub(crate) fn num(value: f64) -> String {
    let text = format!("{:.4}", if value.abs() < 5e-5 { 0.0 } else { value });
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text == "-0" {
        "0".to_string()
    } else {
        text.to_string()
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2 + 2);
    out.push('<');
    for byte in bytes {
        out.push_str(&format!("{:02X}", byte));
    }
    out.push('>');
    out
}

/// The widget's box in its own space, and how it's decorated.
#[derive(Debug, Clone)]
pub(crate) struct WidgetFrame {
    /// Size along the text and across it (the `/Rect`'s sides swapped for a
    /// `/MK /R` of 90 or 270).
    pub width: f64,
    pub height: f64,
    /// `/MK /BG`.
    pub background: Option<Color>,
    /// `/MK /BC`.
    pub border: Option<Color>,
    /// `/BS /W` (or `/Border`), 1 by default.
    pub border_width: f64,
    /// `/BS /S /U`: only the bottom edge.
    pub underline: bool,
}

impl WidgetFrame {
    /// Room left between the box's edge and the text.
    fn padding(&self) -> f64 {
        if self.border.is_some() {
            2.0 * self.border_width.max(1.0)
        } else {
            2.0
        }
    }

    /// Background and border, drawn before the field's own content.
    fn decoration(&self) -> String {
        let mut out = String::new();
        let (w, h) = (self.width, self.height);
        if let Some(bg) = &self.background {
            out.push_str(&format!("{} 0 0 {} {} re f\n", bg.operator(false), num(w), num(h)));
        }
        if let (Some(bc), true) = (&self.border, self.border_width > 0.0) {
            let bw = self.border_width;
            out.push_str(&format!("{} {} w\n", bc.operator(true), num(bw)));
            if self.underline {
                out.push_str(&format!("0 {} m {} {} l S\n", num(bw / 2.0), num(w), num(bw / 2.0)));
            } else {
                out.push_str(&format!(
                    "{} {} {} {} re S\n",
                    num(bw / 2.0),
                    num(bw / 2.0),
                    num((w - bw).max(0.0)),
                    num((h - bw).max(0.0))
                ));
            }
        }
        out
    }

    /// Clips to the inside of the border.
    fn clip(&self) -> String {
        let inset = if self.border.is_some() { self.border_width } else { 0.0 };
        format!(
            "{} {} {} {} re W n\n",
            num(inset),
            num(inset),
            num((self.width - 2.0 * inset).max(0.0)),
            num((self.height - 2.0 * inset).max(0.0))
        )
    }
}

/// `/MK /R` as the appearance's `/Matrix`: turns the box (`/BBox [0 0 w h]`)
/// that many degrees anticlockwise and back into the positive quadrant, so
/// it lands on the `/Rect` (whose sides are `h` by `w` for 90 and 270).
pub(crate) fn rotation_matrix(rotation: i64, width: f64, height: f64) -> [f64; 6] {
    match rotation {
        90 => [0.0, 1.0, -1.0, 0.0, height, 0.0],
        180 => [-1.0, 0.0, 0.0, -1.0, width, height],
        270 => [0.0, -1.0, 1.0, 0.0, 0.0, width],
        _ => [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
    }
}

/// How a field's text is set.
#[derive(Debug, Clone)]
pub(crate) struct TextStyle {
    pub face: FontFace,
    /// In points; 0 = as big as fits.
    pub size: f64,
    pub color: Color,
    pub align: TextAlign,
}

/// What kind of text box.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TextOptions {
    pub multiline: bool,
    pub password: bool,
    /// `Some(n)` for a comb field: `n` cells, a character in each.
    pub comb: Option<u32>,
}

/// Line spacing, in em.
const LEADING: f64 = 1.15;
/// Where a single line's baseline sits below the box's middle, in em (as
/// `text.rs`: half of ascender plus descender).
const BASELINE_FROM_MIDDLE: f64 = (0.72 - 0.21) / 2.0;
/// Auto size never goes above or below these.
const AUTO_MAX: f64 = 12.0;
const AUTO_MIN: f64 = 4.0;

fn width_of(face: FontFace, encoded: &[u8]) -> f64 {
    encoded.iter().map(|&code| face.width(code)).sum()
}

/// Greedy word wrap of `text` to `max` em, honouring its own line breaks.
/// A word longer than a line is broken between characters.
fn wrap(face: FontFace, text: &str, max: f64) -> Vec<Vec<u8>> {
    let mut lines = Vec::new();
    for paragraph in text.split('\n') {
        let encoded = encode_win_ansi(paragraph.trim_end_matches('\r'));
        let mut line: Vec<u8> = Vec::new();
        let mut line_width = 0.0;
        for word in encoded.split_inclusive(|&c| c == b' ') {
            let word_width = width_of(face, word);
            let trimmed_width = width_of(face, word.strip_suffix(b" ").unwrap_or(word));
            if !line.is_empty() && line_width + trimmed_width > max {
                lines.push(std::mem::take(&mut line));
                line_width = 0.0;
            }
            if trimmed_width > max {
                // Too long for any line: character by character.
                for &code in word {
                    let w = face.width(code);
                    if !line.is_empty() && line_width + w > max {
                        lines.push(std::mem::take(&mut line));
                        line_width = 0.0;
                    }
                    line.push(code);
                    line_width += w;
                }
                continue;
            }
            line.extend_from_slice(word);
            line_width += word_width;
        }
        lines.push(line);
    }
    // Trailing spaces don't count.
    for line in &mut lines {
        while line.last() == Some(&b' ') {
            line.pop();
        }
    }
    lines
}

fn text_block(style: &TextStyle, size: f64, font: &str, lines: &[(f64, f64, Vec<u8>)]) -> String {
    let mut out = format!("BT\n/{} {} Tf\n{}\n", font, num(size), style.color.operator(false));
    let (mut x0, mut y0) = (0.0, 0.0);
    for (x, y, line) in lines {
        if line.is_empty() {
            continue;
        }
        out.push_str(&format!("{} {} Td\n{} Tj\n", num(x - x0), num(y - y0), hex(line)));
        x0 = *x;
        y0 = *y;
    }
    out.push_str("ET\n");
    out
}

/// The content of a text field's (or a combo box's) appearance showing `value`.
pub(crate) fn text_field(
    frame: &WidgetFrame,
    style: &TextStyle,
    font: &str,
    value: &str,
    options: TextOptions,
) -> Vec<u8> {
    let pad = frame.padding();
    let (w, h) = (frame.width, frame.height);
    let face = style.face;
    let shown: String = if options.password {
        value
            .chars()
            .filter(|c| *c != '\n' && *c != '\r')
            .map(|_| '*')
            .collect()
    } else {
        value.to_string()
    };

    let mut lines: Vec<(f64, f64, Vec<u8>)> = Vec::new();
    let size;
    if options.multiline && !options.password {
        let room = (w - 2.0 * pad).max(1.0);
        size = if style.size > 0.0 {
            style.size
        } else {
            // The largest size, in half points, at which the wrapped text fits.
            let mut size = AUTO_MAX;
            while size > AUTO_MIN {
                let count = wrap(face, &shown, room / size).len() as f64;
                if count * size * LEADING <= h - 2.0 * pad {
                    break;
                }
                size -= 0.5;
            }
            size
        };
        let wrapped = wrap(face, &shown, room / size);
        let mut baseline = h - pad - 0.8 * size;
        for line in wrapped {
            let line_width = width_of(face, &line) * size;
            let x = match style.align {
                TextAlign::Left => pad,
                TextAlign::Center => (w - line_width) / 2.0,
                TextAlign::Right => w - pad - line_width,
            };
            lines.push((x, baseline, line));
            baseline -= size * LEADING;
        }
    } else {
        let single = encode_win_ansi(&shown.replace(['\r', '\n'], " "));
        let text_width = width_of(face, &single);
        size = if style.size > 0.0 {
            style.size
        } else {
            let by_height = ((h - 2.0) / 1.35).max(AUTO_MIN);
            let by_width = if text_width > 0.0 && options.comb.is_none() {
                (w - 2.0 * pad) / text_width
            } else {
                f64::INFINITY
            };
            by_height.min(by_width).clamp(AUTO_MIN, AUTO_MAX)
        };
        let baseline = h / 2.0 - BASELINE_FROM_MIDDLE * size;
        match options.comb {
            Some(cells) if cells > 0 => {
                let cell = w / cells as f64;
                for (index, code) in single.iter().take(cells as usize).enumerate() {
                    let glyph = face.width(*code) * size;
                    lines.push((index as f64 * cell + (cell - glyph) / 2.0, baseline, vec![*code]));
                }
            }
            _ => {
                let line_width = text_width * size;
                let x = match style.align {
                    TextAlign::Left => pad,
                    TextAlign::Center => (w - line_width) / 2.0,
                    TextAlign::Right => w - pad - line_width,
                };
                lines.push((x, baseline, single));
            }
        }
    }

    let mut out = frame.decoration();
    out.push_str("/Tx BMC\nq\n");
    out.push_str(&frame.clip());
    out.push_str(&text_block(style, size, font, &lines));
    out.push_str("Q\nEMC\n");
    out.into_bytes()
}

/// The content of a list box's appearance: the rows from `top` down, those
/// in `selected` highlighted as Acrobat does.
pub(crate) fn list_box(
    frame: &WidgetFrame,
    style: &TextStyle,
    font: &str,
    labels: &[String],
    selected: &[usize],
    top: usize,
) -> Vec<u8> {
    let pad = frame.padding();
    let (w, h) = (frame.width, frame.height);
    let size = if style.size > 0.0 { style.size } else { AUTO_MAX };
    let row = size * LEADING;
    let mut out = frame.decoration();
    out.push_str("/Tx BMC\nq\n");
    out.push_str(&frame.clip());
    let mut lines = Vec::new();
    let mut row_top = h - pad / 2.0;
    for (index, label) in labels.iter().enumerate().skip(top) {
        if row_top <= 0.0 {
            break;
        }
        if selected.contains(&index) {
            out.push_str(&format!(
                "0.6 0.757 0.855 rg {} {} {} {} re f\n",
                num(pad / 2.0),
                num(row_top - row),
                num(w - pad),
                num(row)
            ));
        }
        let baseline = row_top - row / 2.0 - BASELINE_FROM_MIDDLE * size;
        lines.push((pad, baseline, encode_win_ansi(label)));
        row_top -= row;
    }
    out.push_str(&text_block(style, size, font, &lines));
    out.push_str("Q\nEMC\n");
    out.into_bytes()
}

/// ZapfDingbats advance widths (1/1000 em) of the marks `/MK /CA` names
/// most often; others are taken as 800, enough to centre them.
fn dingbat_width(code: u8) -> f64 {
    match code {
        b'4' => 846.0, // check
        b'5' => 762.0, // cross
        b'8' => 776.0, // cross, heavy
        b'l' => 791.0, // circle
        b'n' => 761.0, // square
        b'u' => 759.0, // diamond
        b'H' => 816.0, // star
        _ => 800.0,
    }
}

/// The two appearances of a check box or radio button that has none: the
/// mark (`code` in ZapfDingbats, `4` a check, `l` a dot) when on, the box
/// alone when off.
pub(crate) fn check_box(frame: &WidgetFrame, size: f64, color: &Color, font: &str, code: u8, on: bool) -> Vec<u8> {
    let mut out = frame.decoration();
    if on {
        let (w, h) = (frame.width, frame.height);
        let size = if size > 0.0 { size } else { w.min(h) * 0.8 };
        let glyph = dingbat_width(code) / 1000.0 * size;
        let x = (w - glyph) / 2.0;
        // The marks are about 0.7 em tall, from the baseline.
        let y = (h - 0.7 * size) / 2.0;
        out.push_str(&format!(
            "q\n{}BT\n/{} {} Tf\n{}\n{} {} Td\n{} Tj\nET\nQ\n",
            frame.clip(),
            font,
            num(size),
            color.operator(false),
            num(x),
            num(y),
            hex(&[code])
        ));
    }
    out.into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::text::StandardFont;

    const HELVETICA: FontFace = FontFace {
        family: StandardFont::Helvetica,
        bold: false,
        italic: false,
    };

    fn frame(width: f64, height: f64) -> WidgetFrame {
        WidgetFrame {
            width,
            height,
            background: None,
            border: None,
            border_width: 1.0,
            underline: false,
        }
    }

    fn style(size: f64) -> TextStyle {
        TextStyle {
            face: HELVETICA,
            size,
            color: Color::Gray(0.0),
            align: TextAlign::Left,
        }
    }

    #[test]
    fn wraps_on_spaces_and_breaks_long_words() {
        // "aaaa" is 4 * 0.556 = 2.224 em in Helvetica.
        let lines = wrap(HELVETICA, "aaaa aaaa\nbb", 5.0);
        assert_eq!(lines, vec![b"aaaa aaaa".to_vec(), b"bb".to_vec()]);
        let lines = wrap(HELVETICA, "aaaa aaaa", 3.0);
        assert_eq!(lines, vec![b"aaaa".to_vec(), b"aaaa".to_vec()]);
        let lines = wrap(HELVETICA, "aaaaaaaa", 2.3);
        assert_eq!(lines, vec![b"aaaa".to_vec(), b"aaaa".to_vec()]);
    }

    #[test]
    fn auto_size_fits_the_box() {
        let content = String::from_utf8(text_field(
            &frame(200.0, 20.0),
            &style(0.0),
            "F",
            "Mario",
            TextOptions::default(),
        ))
        .unwrap();
        // (20 - 2) / 1.35 = 13.3, capped at 12.
        assert!(content.contains("/F 12 Tf"), "{}", content);
        // A long text in a narrow box gets smaller.
        let content = String::from_utf8(text_field(
            &frame(40.0, 20.0),
            &style(0.0),
            "F",
            "Una frase decisamente lunga",
            TextOptions::default(),
        ))
        .unwrap();
        let size: f64 = content
            .split("/F ")
            .nth(1)
            .and_then(|rest| rest.split(' ').next())
            .and_then(|n| n.parse().ok())
            .unwrap();
        assert!((AUTO_MIN..12.0).contains(&size), "{}", size);
    }

    #[test]
    fn a_comb_puts_one_character_in_each_cell() {
        let content = String::from_utf8(text_field(
            &frame(100.0, 20.0),
            &style(10.0),
            "F",
            "ABCDEFG",
            TextOptions {
                comb: Some(5),
                ..Default::default()
            },
        ))
        .unwrap();
        // Five cells, so five characters shown and the rest cut.
        assert_eq!(content.matches(" Tj").count(), 5, "{}", content);
        assert!(!content.contains("<46>"), "F is the sixth character");
    }

    #[test]
    fn a_password_shows_asterisks() {
        let content = String::from_utf8(text_field(
            &frame(100.0, 20.0),
            &style(10.0),
            "F",
            "segreto",
            TextOptions {
                password: true,
                ..Default::default()
            },
        ))
        .unwrap();
        assert!(content.contains("<2A2A2A2A2A2A2A>"), "{}", content);
    }

    #[test]
    fn colours_and_matrices() {
        assert_eq!(Color::Rgb([1.0, 0.0, 0.5]).to_hex(), "#ff0080");
        assert_eq!(Color::Gray(0.0).operator(false), "0 g");
        assert_eq!(Color::Rgb([1.0, 0.0, 0.0]).operator(true), "1 0 0 RG");
        // A quarter turn takes the w x h box onto an h x w rect at the origin.
        let m = rotation_matrix(90, 100.0, 20.0);
        let apply = |x: f64, y: f64| (m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]);
        assert_eq!(apply(0.0, 0.0), (20.0, 0.0));
        assert_eq!(apply(100.0, 20.0), (0.0, 100.0));
    }
}
