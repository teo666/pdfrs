//! Cropping pages: the `/CropBox`, what readers and the previews show of a
//! page. Boxes come and go as fractions of the page *as shown* - the visible
//! part (CropBox within MediaBox), `/Rotate` applied, origin at the top left -
//! the same frame as annotations and image moves, so a box drawn on the
//! viewer's page needs no arithmetic in the app.
//!
//! A crop only narrows what is shown: its fractions are of the part shown
//! now. To widen, reset it (`None`), which shows the whole MediaBox again.
//! Everything that already works on the visible part (stamps, watermarks,
//! page labels, N-up, booklet, `page_sizes`, the previews) follows a crop
//! without knowing about it.

use lopdf::{Document, Object, ObjectId};
use serde::{Deserialize, Serialize};

use crate::error::{PdfrsError, Result};
use crate::operations::nup::{get_page_box, get_page_rotation, get_visible_box};

/// A box as fractions of the page as shown, from its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct FracBox {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// One page to crop: `rect` within what it shows now, or `None` to show the
/// whole MediaBox again.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PageCrop {
    pub page: u32,
    pub rect: Option<FracBox>,
}

/// A page's boxes, as `page_boxes` reports them.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PageBoxes {
    /// The MediaBox, in points, as shown (sides swapped by a quarter `/Rotate`).
    pub media_width: f64,
    pub media_height: f64,
    /// The part shown, as fractions of the MediaBox as shown; `None` when the
    /// whole MediaBox shows (no crop, or one covering it).
    pub crop: Option<FracBox>,
}

/// Smallest side of a crop, in points: a sliver of a page is a mistake.
const MIN_SIDE: f64 = 3.0;
/// Fractions this close to the visible box's edges count as on them.
const EPSILON: f64 = 1e-6;

/// A rectangle in user space: left, bottom, width, height.
type Rect = (f64, f64, f64, f64);

/// Fractions of a box shown with `rotation` → the point in user space.
pub(crate) fn to_user(rect: Rect, rotation: i64, p: f64, q: f64) -> (f64, f64) {
    let (u, v) = match rotation {
        90 => (q, 1.0 - p),
        180 => (1.0 - p, 1.0 - q),
        270 => (1.0 - q, p),
        _ => (p, q),
    };
    let (left, bottom, width, height) = rect;
    (left + u * width, bottom + height - v * height)
}

/// A point in user space → fractions of a box shown with `rotation`.
pub(crate) fn to_shown(rect: Rect, rotation: i64, x: f64, y: f64) -> (f64, f64) {
    let (left, bottom, width, height) = rect;
    let u = (x - left) / width;
    let v = (bottom + height - y) / height;
    match rotation {
        90 => (1.0 - v, u),
        180 => (1.0 - u, 1.0 - v),
        270 => (v, 1.0 - u),
        _ => (u, v),
    }
}

/// Sets each page's `/CropBox`. Every page is checked before any is changed:
/// one bad box changes nothing.
pub fn crop(doc: &mut Document, crops: &[PageCrop]) -> Result<()> {
    let pages = doc.get_pages();
    let mut boxes: Vec<(ObjectId, Rect)> = Vec::with_capacity(crops.len());
    for item in crops {
        let page_id = *pages.get(&item.page).ok_or(PdfrsError::PageNotFound(item.page))?;
        let media = get_page_box(doc, page_id, item.page)?;
        let Some(rect) = item.rect else {
            boxes.push((page_id, media));
            continue;
        };
        let values = [rect.x, rect.y, rect.width, rect.height];
        if values.iter().any(|v| !v.is_finite())
            || rect.width <= 0.0
            || rect.height <= 0.0
            || rect.x < -EPSILON
            || rect.y < -EPSILON
            || rect.x + rect.width > 1.0 + EPSILON
            || rect.y + rect.height > 1.0 + EPSILON
        {
            return Err(PdfrsError::InvalidArgument(format!(
                "ritaglio della pagina {} fuori dalla pagina: {:?}",
                item.page, rect
            )));
        }
        let visible = get_visible_box(doc, page_id, item.page)?;
        let rotation = get_page_rotation(doc, page_id);
        let (x0, y0) = to_user(visible, rotation, rect.x, rect.y);
        let (x1, y1) = to_user(visible, rotation, rect.x + rect.width, rect.y + rect.height);
        // Within the MediaBox, whatever rounding did.
        let (media_left, media_bottom, media_width, media_height) = media;
        let left = x0.min(x1).max(media_left);
        let right = x0.max(x1).min(media_left + media_width);
        let bottom = y0.min(y1).max(media_bottom);
        let top = y0.max(y1).min(media_bottom + media_height);
        if right - left < MIN_SIDE || top - bottom < MIN_SIDE {
            return Err(PdfrsError::InvalidArgument(format!(
                "ritaglio della pagina {} troppo piccolo: almeno {MIN_SIDE} punti per lato",
                item.page
            )));
        }
        boxes.push((page_id, (left, bottom, right - left, top - bottom)));
    }

    for (page_id, (left, bottom, width, height)) in boxes {
        let numbers = [left, bottom, left + width, bottom + height];
        let array: Vec<Object> = numbers.iter().map(|n| Object::Real(*n as f32)).collect();
        // Set on the page itself: a CropBox inherited from /Pages would
        // otherwise win back when this one is gone (that's why a reset
        // writes the MediaBox instead of removing the key).
        doc.get_object_mut(page_id)
            .and_then(Object::as_dict_mut)
            .map_err(|_| PdfrsError::InvalidArgument("pagina senza dizionario".into()))?
            .set("CropBox", array);
    }
    Ok(())
}

/// Every page's MediaBox (as shown) and the part of it shown, if not all.
pub fn page_boxes(doc: &Document) -> Result<Vec<PageBoxes>> {
    doc.get_pages()
        .into_iter()
        .map(|(page, page_id)| {
            let media = get_page_box(doc, page_id, page)?;
            let visible = get_visible_box(doc, page_id, page)?;
            let rotation = get_page_rotation(doc, page_id);
            let (media_width, media_height) = match rotation {
                90 | 270 => (media.3, media.2),
                _ => (media.2, media.3),
            };
            let whole = (visible.0 - media.0).abs() < 1e-3
                && (visible.1 - media.1).abs() < 1e-3
                && (visible.2 - media.2).abs() < 1e-3
                && (visible.3 - media.3).abs() < 1e-3;
            let crop = (!whole).then(|| {
                let (a, b) = to_shown(media, rotation, visible.0, visible.1);
                let (c, d) = to_shown(media, rotation, visible.0 + visible.2, visible.1 + visible.3);
                FracBox {
                    x: a.min(c),
                    y: b.min(d),
                    width: (a - c).abs(),
                    height: (b - d).abs(),
                }
            });
            Ok(PageBoxes {
                media_width,
                media_height,
                crop,
            })
        })
        .collect()
}

/// Whether the page has a CropBox of its own or inherited (for the tests).
#[cfg(test)]
fn crop_box_of(doc: &Document, page_id: ObjectId) -> Option<Vec<f64>> {
    let crop = crate::operations::nup::get_inherited_attribute(doc, page_id, b"CropBox")?;
    Some(
        crop.as_array()
            .ok()?
            .iter()
            .map(|v| v.as_float().map(f64::from).unwrap_or(f64::NAN))
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::operations::test_support::multi_page_document;
    use crate::operations::watermark::page_sizes;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 0.01
    }

    fn set(doc: &mut Document, page: u32, key: &str, value: impl Into<Object>) {
        let id = doc.get_pages()[&page];
        doc.get_object_mut(id).unwrap().as_dict_mut().unwrap().set(key, value);
    }

    fn the_box(doc: &Document, page: u32) -> Vec<f64> {
        crop_box_of(doc, doc.get_pages()[&page]).expect("a CropBox")
    }

    #[test]
    fn crops_an_upright_page_from_its_top_left() {
        let mut doc = multi_page_document(1);
        let (left, bottom, width, height) = get_page_box(&doc, doc.get_pages()[&1], 1).unwrap();
        let rect = FracBox {
            x: 0.1,
            y: 0.2,
            width: 0.5,
            height: 0.25,
        };
        crop(
            &mut doc,
            &[PageCrop {
                page: 1,
                rect: Some(rect),
            }],
        )
        .unwrap();
        let b = the_box(&doc, 1);
        assert!(close(b[0], left + 0.1 * width));
        assert!(close(b[2], left + 0.6 * width));
        // From the top: y 0.2 → 0.45 of the height, down the page.
        assert!(close(b[3], bottom + height - 0.2 * height));
        assert!(close(b[1], bottom + height - 0.45 * height));
    }

    #[test]
    fn a_crop_reads_back_the_same_through_page_boxes_for_every_rotation() {
        for rotation in [0, 90, 180, 270] {
            let mut doc = multi_page_document(1);
            set(&mut doc, 1, "Rotate", rotation);
            let rect = FracBox {
                x: 0.1,
                y: 0.05,
                width: 0.3,
                height: 0.6,
            };
            crop(
                &mut doc,
                &[PageCrop {
                    page: 1,
                    rect: Some(rect),
                }],
            )
            .unwrap();
            let read = page_boxes(&doc).unwrap()[0].crop.expect("cropped");
            assert!(
                close(read.x, rect.x)
                    && close(read.y, rect.y)
                    && close(read.width, rect.width)
                    && close(read.height, rect.height),
                "rotation {}: {:?}",
                rotation,
                read
            );
            // The page as shown is the crop's size, sides as shown.
            let shown = page_sizes(&doc).unwrap()[0];
            let boxes = page_boxes(&doc).unwrap()[0];
            assert!(
                close(shown.width, boxes.media_width * rect.width),
                "rotation {}",
                rotation
            );
            assert!(
                close(shown.height, boxes.media_height * rect.height),
                "rotation {}",
                rotation
            );
        }
    }

    #[test]
    fn a_second_crop_narrows_what_the_first_one_shows() {
        let mut doc = multi_page_document(1);
        let half = FracBox {
            x: 0.0,
            y: 0.0,
            width: 0.5,
            height: 0.5,
        };
        crop(
            &mut doc,
            &[PageCrop {
                page: 1,
                rect: Some(half),
            }],
        )
        .unwrap();
        crop(
            &mut doc,
            &[PageCrop {
                page: 1,
                rect: Some(half),
            }],
        )
        .unwrap();
        let read = page_boxes(&doc).unwrap()[0].crop.unwrap();
        assert!(close(read.width, 0.25) && close(read.height, 0.25) && close(read.x, 0.0) && close(read.y, 0.0));
    }

    #[test]
    fn a_reset_writes_the_media_box_over_an_inherited_crop() {
        let mut doc = multi_page_document(2);
        // A CropBox on /Pages, inherited by both pages.
        let pages_id = doc.catalog().unwrap().get(b"Pages").unwrap().as_reference().unwrap();
        doc.get_object_mut(pages_id)
            .unwrap()
            .as_dict_mut()
            .unwrap()
            .set("CropBox", vec![10.into(), 10.into(), 200.into(), 200.into()]);
        assert!(page_boxes(&doc).unwrap()[0].crop.is_some());
        crop(&mut doc, &[PageCrop { page: 1, rect: None }]).unwrap();
        let boxes = page_boxes(&doc).unwrap();
        assert!(boxes[0].crop.is_none(), "page 1 shows the whole MediaBox again");
        assert!(boxes[1].crop.is_some(), "page 2 still inherits the crop");
    }

    #[test]
    fn rejects_boxes_outside_the_page_or_too_small_and_changes_nothing() {
        let mut doc = multi_page_document(2);
        let good = PageCrop {
            page: 1,
            rect: Some(FracBox {
                x: 0.0,
                y: 0.0,
                width: 0.5,
                height: 0.5,
            }),
        };
        for bad in [
            FracBox {
                x: 0.6,
                y: 0.0,
                width: 0.5,
                height: 0.5,
            },
            FracBox {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.5,
            },
            FracBox {
                x: 0.0,
                y: 0.0,
                width: 0.001,
                height: 0.5,
            },
            FracBox {
                x: f64::NAN,
                y: 0.0,
                width: 0.5,
                height: 0.5,
            },
        ] {
            let result = crop(
                &mut doc,
                &[
                    good,
                    PageCrop {
                        page: 2,
                        rect: Some(bad),
                    },
                ],
            );
            assert!(matches!(result, Err(PdfrsError::InvalidArgument(_))), "{:?}", bad);
        }
        assert!(
            page_boxes(&doc).unwrap().iter().all(|b| b.crop.is_none()),
            "nothing changed"
        );
        assert!(matches!(
            crop(&mut doc, &[PageCrop { page: 9, rect: None }]),
            Err(PdfrsError::PageNotFound(9))
        ));
    }
}
