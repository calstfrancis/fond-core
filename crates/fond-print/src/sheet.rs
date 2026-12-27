//! One printed sheet, drawn the same way for the printer and for the print dialog's preview: a
//! page of the PDF fitted inside the margins with the reader's marks over it, or a page of
//! selected text set in the chosen face.

use gtk4::{cairo, pango};

use crate::look::{Fit, Layout, Look};
use crate::{MarkStyle, PageMark};

pub(crate) const PT_PER_MM: f64 = 72.0 / 25.4;

pub(crate) struct LineBox {
    top: f64,
    height: f64,
    baseline: f64,
}

pub(crate) struct Typeset {
    layout: pango::Layout,
    lines: Vec<LineBox>,
    pub pages: Vec<std::ops::Range<usize>>,
}

/// Set `text` in `layout` and break it into sheets of `area` (points).
pub(crate) fn typeset(layout: pango::Layout, text: &str, look: &Look, area: (f64, f64)) -> Typeset {
    layout.set_text(text);
    break_into_sheets(layout, look, area)
}

/// Set Pango `markup` in `layout` and break it into sheets of `area` (points).
pub(crate) fn typeset_markup(
    layout: pango::Layout,
    markup: &str,
    look: &Look,
    area: (f64, f64),
) -> Typeset {
    layout.set_markup(markup);
    break_into_sheets(layout, look, area)
}

fn break_into_sheets(layout: pango::Layout, look: &Look, area: (f64, f64)) -> Typeset {
    let scale = pango::SCALE as f64;
    layout.set_font_description(Some(&pango::FontDescription::from_string(&format!(
        "{} {}",
        look.face.pango(),
        look.size
    ))));
    layout.set_width((area.0 * scale) as i32);
    layout.set_wrap(pango::WrapMode::WordChar);
    layout.set_justify(look.justify);
    layout.set_spacing(((look.line_spacing - 1.0) * look.size * scale) as i32);

    let mut lines = Vec::new();
    let mut iter = layout.iter();
    loop {
        let (_, logical) = iter.line_extents();
        lines.push(LineBox {
            top: logical.y() as f64 / scale,
            height: logical.height() as f64 / scale,
            baseline: iter.baseline() as f64 / scale,
        });
        if !iter.next_line() {
            break;
        }
    }

    let mut pages = Vec::new();
    let mut start = 0;
    for i in 0..lines.len() {
        if i > start && lines[i].top + lines[i].height - lines[start].top > area.1 {
            pages.push(start..i);
            start = i;
        }
    }
    pages.push(start..lines.len());
    Typeset {
        layout,
        lines,
        pages,
    }
}

fn small_layout(
    layout: pango::Layout,
    text: &str,
    size: f64,
    width: f64,
    align: pango::Alignment,
) -> pango::Layout {
    layout.set_font_description(Some(&pango::FontDescription::from_string(&format!(
        "Sans {size}"
    ))));
    layout.set_width((width * pango::SCALE as f64) as i32);
    layout.set_alignment(align);
    layout.set_ellipsize(pango::EllipsizeMode::End);
    layout.set_text(text);
    layout
}

#[derive(Clone, Copy)]
pub(crate) struct Frame {
    margin: f64,
    header: f64,
    footer: f64,
}

impl Frame {
    pub fn of(look: &Look) -> Frame {
        let band = look.size.min(11.0) * 2.2;
        Frame {
            margin: look.margin_mm * PT_PER_MM,
            header: if look.header { band } else { 0.0 },
            footer: if look.page_numbers || look.cite {
                band
            } else {
                0.0
            },
        }
    }

    pub fn body(&self, page: (f64, f64)) -> (f64, f64) {
        (
            (page.0 - 2.0 * self.margin).max(36.0),
            (page.1 - 2.0 * self.margin - self.header - self.footer).max(36.0),
        )
    }
}

/// Sheet `page_nr` of typeset text on a printable area of `size` points.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_text_sheet(
    cr: &cairo::Context,
    layouts: &dyn Fn() -> pango::Layout,
    size: (f64, f64),
    set: &Typeset,
    page_nr: usize,
    title: &str,
    locator: Option<&str>,
    look: &Look,
) {
    let Some(range) = set.pages.get(page_nr) else {
        return;
    };
    let frame = Frame::of(look);
    let (w, h) = size;
    let band = look.size.min(11.0) * 0.8;
    let inner = w - 2.0 * frame.margin;
    cr.set_source_rgb(0.0, 0.0, 0.0);
    let first_top = set.lines[range.start].top;
    for i in range.clone() {
        let line = &set.lines[i];
        if let Some(l) = set.layout.line_readonly(i as i32) {
            cr.move_to(
                frame.margin,
                frame.margin + frame.header + line.baseline - first_top,
            );
            pangocairo::functions::show_layout_line(cr, &l);
        }
    }
    cr.set_source_rgb(0.4, 0.4, 0.4);
    if look.header {
        let head = small_layout(layouts(), title, band, inner, pango::Alignment::Left);
        cr.move_to(frame.margin, frame.margin);
        pangocairo::functions::show_layout(cr, &head);
        cr.set_line_width(0.5);
        let y = frame.margin + frame.header - band * 0.6;
        cr.move_to(frame.margin, y);
        cr.line_to(w - frame.margin, y);
        let _ = cr.stroke();
    }
    let foot_y = h - frame.margin - frame.footer + band * 0.6;
    if look.cite {
        if let Some(locator) = locator {
            let cite = small_layout(
                layouts(),
                &format!("{title}, {locator}"),
                band,
                inner * 0.75,
                pango::Alignment::Left,
            );
            cr.move_to(frame.margin, foot_y);
            pangocairo::functions::show_layout(cr, &cite);
        }
    }
    if look.page_numbers {
        let number = small_layout(
            layouts(),
            &format!("{} / {}", page_nr + 1, set.pages.len()),
            band,
            inner,
            pango::Alignment::Right,
        );
        cr.move_to(frame.margin, foot_y);
        pangocairo::functions::show_layout(cr, &number);
    }
}

/// Clean up a rendered page (RGBA, `width` pixels wide) the way `look` asks: picked colours taken
/// out, dark scanner edges cleared, then the paper lightened toward white. Says what the colours
/// took, when there were any.
pub(crate) fn prepare_pixels(
    rgba: &mut [u8],
    width: usize,
    look: &Look,
) -> Option<crate::colours::Removed> {
    let removed = look
        .recolour
        .active()
        .then(|| crate::colours::remove(rgba, width, &look.recolour));
    let strength = look.lighten_strength();
    if strength > 0.0 {
        let paper = crate::pages::paper_level(rgba);
        if look.clear_edges {
            crate::pages::clear_edges(rgba, width, paper);
        }
        crate::pages::lighten(rgba, paper, strength);
    }
    if look.mono {
        greyscale(rgba);
    }
    removed
}

/// The grey a colour prints as on a black-and-white printer: its lightness.
pub(crate) fn luma([r, g, b]: [f64; 3]) -> f64 {
    0.299 * r + 0.587 * g + 0.114 * b
}

fn greyscale(rgba: &mut [u8]) {
    for px in rgba.as_chunks_mut::<4>().0 {
        let v = luma([px[0] as f64, px[1] as f64, px[2] as f64]).round() as u8;
        px[..3].fill(v);
    }
}

/// A cairo surface holding an RGBA page, for drawing onto a sheet.
pub(crate) fn page_surface(mut rgba: Vec<u8>, w: u32, h: u32) -> Option<cairo::ImageSurface> {
    for px in rgba.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    cairo::ImageSurface::create_for_data(
        rgba,
        cairo::Format::ARgb32,
        w as i32,
        h as i32,
        w as i32 * 4,
    )
    .ok()
}

/// The whole page, as `[x0, y0, x1, y1]` fractions: nothing trimmed.
pub(crate) const FULL: [f64; 4] = [0.0, 0.0, 1.0, 1.0];

/// How far a pixel must differ from the paper, summed over its channels, to count as print.
const INK_STEP: i32 = 60;
/// Padding kept round trimmed print, as a share of the page.
const TRIM_PAD: f64 = 0.015;

/// The part of an RGBA page that has anything printed on it, as fractions of the page, padded a
/// little; `None` for a blank page. A few stray pixels in a row or column (a speck on a scan)
/// don't count.
pub(crate) fn content_box(rgba: &[u8], width: usize) -> Option<[f64; 4]> {
    let height = (rgba.len() / 4).checked_div(width).unwrap_or(0);
    if height == 0 {
        return None;
    }
    let paper = crate::pages::paper_level(rgba).map(|c| c.round() as i32);
    let mut rows = vec![0u32; height];
    let mut cols = vec![0u32; width];
    for (i, px) in rgba.as_chunks::<4>().0.iter().enumerate() {
        let off: i32 = (0..3).map(|c| (px[c] as i32 - paper[c]).abs()).sum();
        if off > INK_STEP {
            rows[i / width] += 1;
            cols[i % width] += 1;
        }
    }
    let span = |counts: &[u32], across: usize| {
        let least = (across / 400).max(1) as u32;
        let first = counts.iter().position(|&n| n > least)?;
        let last = counts.iter().rposition(|&n| n > least)?;
        let len = counts.len() as f64;
        Some((
            (first as f64 / len - TRIM_PAD).max(0.0),
            ((last + 1) as f64 / len + TRIM_PAD).min(1.0),
        ))
    };
    let (x0, x1) = span(&cols, height)?;
    let (y0, y1) = span(&rows, width)?;
    Some([x0, y0, x1, y1])
}

/// The part of the page a sheet shows: what has print on it when trimming, else all of it.
pub(crate) fn crop_for(look: &Look, rgba: &[u8], width: usize) -> [f64; 4] {
    match look.fit {
        Fit::Trim => content_box(rgba, width).unwrap_or(FULL),
        _ => FULL,
    }
}

/// The size in points of the part `crop` of a page `page_pt` points in size.
pub(crate) fn cropped((pt_w, pt_h): (f64, f64), crop: [f64; 4]) -> (f64, f64) {
    (pt_w * (crop[2] - crop[0]), pt_h * (crop[3] - crop[1]))
}

/// Where a page `page_pt` points in size sits on a printable area of `size` points, showing its
/// part `crop`: the page's top left corner and its scale.
pub(crate) fn placement(
    size: (f64, f64),
    page_pt: (f64, f64),
    look: &Look,
    crop: [f64; 4],
) -> (f64, f64, f64) {
    let margin = look.margin_mm * PT_PER_MM;
    let (aw, ah) = (
        (size.0 - 2.0 * margin).max(36.0),
        (size.1 - 2.0 * margin).max(36.0),
    );
    let (cw, ch) = cropped(page_pt, crop);
    let fit = match look.fit {
        Fit::Page | Fit::Trim => (aw / cw.max(1.0)).min(ah / ch.max(1.0)),
        Fit::Actual => 1.0,
    };
    (
        margin + (aw - cw * fit) / 2.0 - crop[0] * page_pt.0 * fit,
        margin + (ah - ch * fit) / 2.0 - crop[1] * page_pt.1 * fit,
        fit,
    )
}

/// The point of the page under `at` (points on the printable area), as fractions of the page;
/// `None` off the part of it shown.
pub(crate) fn page_at(
    size: (f64, f64),
    page_pt: (f64, f64),
    look: &Look,
    crop: [f64; 4],
    at: (f64, f64),
) -> Option<(f64, f64)> {
    let (x, y, fit) = placement(size, page_pt, look, crop);
    let fx = (at.0 - x) / (page_pt.0 * fit);
    let fy = (at.1 - y) / (page_pt.1 * fit);
    ((crop[0]..=crop[2]).contains(&fx) && (crop[1]..=crop[3]).contains(&fy)).then_some((fx, fy))
}

/// A page of the PDF, `page_pt` points in size, fitted on a printable area of `size` points by
/// its part `crop`, with the reader's marks over it and the page's name small at the foot.
#[allow(clippy::too_many_arguments)]
pub(crate) fn draw_page_sheet(
    cr: &cairo::Context,
    layouts: &dyn Fn() -> pango::Layout,
    size: (f64, f64),
    page: &cairo::ImageSurface,
    page_pt: (f64, f64),
    crop: [f64; 4],
    look: &Look,
    marks: &[&PageMark],
    stamp: Option<&str>,
) {
    let (pt_w, pt_h) = page_pt;
    let (x, y, fit) = placement(size, page_pt, look, crop);
    let _ = cr.save();
    cr.translate(x, y);
    cr.scale(fit, fit);
    if crop != FULL {
        let (cw, ch) = cropped(page_pt, crop);
        cr.rectangle(crop[0] * pt_w, crop[1] * pt_h, cw, ch);
        cr.clip();
    }
    let _ = cr.save();
    cr.scale(pt_w / page.width() as f64, pt_h / page.height() as f64);
    let _ = cr.set_source_surface(page, 0.0, 0.0);
    cr.source().set_filter(cairo::Filter::Good);
    let _ = cr.paint();
    let _ = cr.restore();
    draw_marks(cr, page_pt, marks, look.mono || look.textures, look.mono);
    let _ = cr.restore();
    if let Some(stamp) = stamp {
        let edge = 14.0;
        let tag = small_layout(
            layouts(),
            stamp,
            8.0,
            size.0 - 2.0 * edge,
            pango::Alignment::Right,
        );
        cr.set_source_rgb(0.35, 0.35, 0.35);
        cr.move_to(edge, size.1 - edge - 10.0);
        pangocairo::functions::show_layout(cr, &tag);
    }
}

/// Marks over a page drawn in its own points: a highlight multiplies like ink from a marker pen,
/// so the words under it stay as dark as they were. In black and white, or with textures on, a
/// reading colour also carries its texture, so its meaning survives without the colour.
fn draw_marks(
    cr: &cairo::Context,
    (pw, ph): (f64, f64),
    marks: &[&PageMark],
    textured: bool,
    mono: bool,
) {
    for mark in marks {
        let rgb = mark.rgb.map(|c| c as f64 / 255.0);
        let [r, g, b] = if mono { [luma(rgb); 3] } else { rgb };
        let ink = if mono { [0.25; 3] } else { [r, g, b] };
        let pattern = mark.pattern.filter(|_| textured);
        for &[x0, y0, x1, y1] in &mark.rects {
            let (x0, y0, x1, y1) = (x0 * pw, y0 * ph, x1 * pw, y1 * ph);
            let (w, h) = (x1 - x0, y1 - y0);
            match mark.style {
                MarkStyle::Highlight => {
                    cr.set_operator(cairo::Operator::Multiply);
                    cr.set_source_rgba(r, g, b, 0.6);
                    cr.rectangle(x0, y0, w, h);
                    let _ = cr.fill();
                    cr.set_operator(cairo::Operator::Over);
                    if let Some(pattern) = pattern {
                        crate::hatch(cr, (x0, y0, x1, y1), pattern, 3.0);
                    }
                }
                MarkStyle::Underline => {
                    cr.set_source_rgba(ink[0], ink[1], ink[2], 0.95);
                    cr.rectangle(x0, y1 - h * 0.12, w, (h * 0.12).max(0.8));
                    let _ = cr.fill();
                }
                MarkStyle::Strikeout => {
                    cr.set_source_rgba(ink[0], ink[1], ink[2], 0.95);
                    cr.rectangle(x0, y0 + h * 0.46, w, (h * 0.08).max(0.8));
                    let _ = cr.fill();
                }
                MarkStyle::Outline => {
                    cr.set_source_rgba(ink[0], ink[1], ink[2], 0.95);
                    cr.set_line_width(1.2);
                    cr.set_dash(&[4.0, 2.0], 0.0);
                    cr.rectangle(x0, y0, w, h);
                    let _ = cr.stroke();
                    cr.set_dash(&[], 0.0);
                }
            }
        }
    }
}

/// Which of a job's pages (by index) each sheet carries, slot by slot; `None` is a blank slot. A
/// booklet's sheets are the sides of folded paper: printed two-sided and folded in half, they
/// read in order.
pub(crate) fn impose(layout: Layout, pages: usize) -> Vec<Vec<Option<usize>>> {
    let at = |i: usize| (i < pages).then_some(i);
    match layout {
        Layout::Booklet => {
            let padded = pages.div_ceil(4) * 4;
            (0..padded / 4)
                .flat_map(|k| {
                    [
                        vec![at(padded - 1 - 2 * k), at(2 * k)],
                        vec![at(2 * k + 1), at(padded - 2 - 2 * k)],
                    ]
                })
                .collect()
        }
        _ => {
            let n = layout.slots();
            (0..pages.div_ceil(n))
                .map(|s| (0..n).map(|k| at(s * n + k)).collect())
                .collect()
        }
    }
}

/// Where each page of a sheet goes on a printable area of `size` points, as `(x, y, w, h)` in
/// reading order. One page keeps the sheet's margins inside its slot; several share them, with
/// the same space between.
pub(crate) fn slot_rects(
    size: (f64, f64),
    look: &Look,
    (cols, rows): (usize, usize),
) -> Vec<(f64, f64, f64, f64)> {
    if cols * rows <= 1 {
        return vec![(0.0, 0.0, size.0, size.1)];
    }
    let margin = look.margin_mm * PT_PER_MM;
    let gap = margin.max(9.0);
    let w = ((size.0 - 2.0 * margin - gap * (cols - 1) as f64) / cols as f64).max(18.0);
    let h = ((size.1 - 2.0 * margin - gap * (rows - 1) as f64) / rows as f64).max(18.0);
    (0..rows)
        .flat_map(|r| {
            (0..cols).map(move |c| {
                (
                    margin + c as f64 * (w + gap),
                    margin + r as f64 * (h + gap),
                    w,
                    h,
                )
            })
        })
        .collect()
}

/// The look a page in a slot is drawn with: margins already taken when the sheet holds several.
pub(crate) fn slot_look(look: &Look, slots: usize) -> Look {
    if slots <= 1 {
        look.clone()
    } else {
        Look {
            margin_mm: 0.0,
            ..look.clone()
        }
    }
}

/// One page as a sheet shows it.
pub(crate) struct Placed<'a> {
    pub surface: &'a cairo::ImageSurface,
    pub pt: (f64, f64),
    pub crop: [f64; 4],
    pub marks: Vec<&'a PageMark>,
    pub stamp: Option<String>,
}

/// A sheet carrying `pages` in the slots of `grid`, on a printable area of `size` points.
pub(crate) fn draw_pages_sheet(
    cr: &cairo::Context,
    layouts: &dyn Fn() -> pango::Layout,
    size: (f64, f64),
    look: &Look,
    grid: (usize, usize),
    pages: &[Option<Placed>],
) {
    let rects = slot_rects(size, look, grid);
    let inner = slot_look(look, rects.len());
    for (&(x, y, w, h), page) in rects.iter().zip(pages) {
        let Some(p) = page else { continue };
        let _ = cr.save();
        cr.translate(x, y);
        draw_page_sheet(
            cr,
            layouts,
            (w, h),
            p.surface,
            p.pt,
            p.crop,
            &inner,
            &p.marks,
            p.stamp.as_deref(),
        );
        let _ = cr.restore();
    }
}

/// A slot of a sheet, its size, and a point in it in its own points.
pub(crate) type SlotHit = (usize, (f64, f64), (f64, f64));

/// The slot under `at` (points on the printable area), and the point there in the slot's own
/// points.
pub(crate) fn slot_at(
    size: (f64, f64),
    look: &Look,
    grid: (usize, usize),
    at: (f64, f64),
) -> Option<SlotHit> {
    slot_rects(size, look, grid)
        .into_iter()
        .enumerate()
        .find(|(_, (x, y, w, h))| (*x..=x + w).contains(&at.0) && (*y..=y + h).contains(&at.1))
        .map(|(i, (x, y, w, h))| (i, (w, h), (at.0 - x, at.1 - y)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_and_four_to_a_sheet_keep_reading_order() {
        assert_eq!(
            impose(Layout::Two, 3),
            vec![vec![Some(0), Some(1)], vec![Some(2), None]]
        );
        assert_eq!(impose(Layout::Four, 5).len(), 2);
        assert_eq!(impose(Layout::One, 2), vec![vec![Some(0)], vec![Some(1)]]);
    }

    #[test]
    fn a_booklet_folds_into_order() {
        let sides = impose(Layout::Booklet, 8);
        assert_eq!(
            sides,
            vec![
                vec![Some(7), Some(0)],
                vec![Some(1), Some(6)],
                vec![Some(5), Some(2)],
                vec![Some(3), Some(4)],
            ]
        );
        let short = impose(Layout::Booklet, 5);
        assert_eq!(short.len(), 4);
        assert_eq!(short[0], vec![None, Some(0)]);
        assert_eq!(short[1], vec![Some(1), None]);
    }

    #[test]
    fn several_pages_share_the_margins() {
        let look = Look {
            margin_mm: 10.0,
            ..Look::default()
        };
        let m = 10.0 * PT_PER_MM;
        let rects = slot_rects((400.0, 200.0), &look, (2, 1));
        assert_eq!(rects.len(), 2);
        assert!((rects[0].0 - m).abs() < 1e-9);
        assert!((rects[1].0 + rects[1].2 - (400.0 - m)).abs() < 1e-9);
        assert!((rects[1].0 - rects[0].0 - rects[0].2 - m).abs() < 1e-9);
        assert_eq!(slot_at((400.0, 200.0), &look, (2, 1), (390.0, 100.0)), None);
        assert_eq!(
            slot_at((400.0, 200.0), &look, (2, 1), (300.0, 100.0)).map(|s| s.0),
            Some(1)
        );
        assert_eq!(
            slot_rects((400.0, 200.0), &look, (1, 1)),
            vec![(0.0, 0.0, 400.0, 200.0)]
        );
    }

    #[test]
    fn black_and_white_keeps_lightness() {
        let mut px = [255, 0, 0, 255, 255, 255, 255, 255];
        greyscale(&mut px);
        assert_eq!(&px[..4], &[76, 76, 76, 255]);
        assert_eq!(&px[4..], &[255, 255, 255, 255]);
    }

    #[test]
    fn a_point_on_the_sheet_finds_its_place_on_the_page() {
        let look = Look {
            margin_mm: 0.0,
            ..Look::default()
        };
        let size = (200.0, 400.0);
        let page = (100.0, 100.0);
        assert_eq!(
            page_at(size, page, &look, FULL, (100.0, 200.0)),
            Some((0.5, 0.5))
        );
        assert_eq!(
            page_at(size, page, &look, FULL, (0.0, 100.0)),
            Some((0.0, 0.0))
        );
        assert_eq!(page_at(size, page, &look, FULL, (100.0, 50.0)), None);
    }

    fn blank(w: usize, h: usize) -> Vec<u8> {
        [255u8, 255, 255, 255].repeat(w * h)
    }

    fn ink(page: &mut [u8], w: usize, x: usize, y: usize) {
        page[(y * w + x) * 4..(y * w + x) * 4 + 3].fill(0);
    }

    #[test]
    fn trimming_finds_the_print_and_ignores_a_speck() {
        let (w, h) = (100, 100);
        let mut page = blank(w, h);
        for y in 40..60 {
            for x in 20..80 {
                ink(&mut page, w, x, y);
            }
        }
        ink(&mut page, w, 2, 2);
        let [x0, y0, x1, y1] = content_box(&page, w).unwrap();
        assert!((x0 - (0.20 - TRIM_PAD)).abs() < 1e-9, "{x0}");
        assert!((y0 - (0.40 - TRIM_PAD)).abs() < 1e-9, "{y0}");
        assert!((x1 - (0.80 + TRIM_PAD)).abs() < 1e-9, "{x1}");
        assert!((y1 - (0.60 + TRIM_PAD)).abs() < 1e-9, "{y1}");
        assert_eq!(content_box(&blank(w, h), w), None);
    }

    #[test]
    fn a_trimmed_page_fills_the_sheet_with_its_print() {
        let look = Look {
            margin_mm: 0.0,
            fit: Fit::Trim,
            ..Look::default()
        };
        let crop = [0.25, 0.25, 0.75, 0.75];
        let (x, y, fit) = placement((100.0, 100.0), (100.0, 100.0), &look, crop);
        assert_eq!(fit, 2.0);
        assert_eq!((x, y), (-50.0, -50.0));
        assert_eq!(
            page_at((100.0, 100.0), (100.0, 100.0), &look, crop, (50.0, 50.0)),
            Some((0.5, 0.5))
        );
        assert_eq!(
            page_at((100.0, 100.0), (100.0, 100.0), &look, crop, (0.0, 0.0)),
            Some((0.25, 0.25))
        );
    }
}
