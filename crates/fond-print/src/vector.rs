//! A PDF job kept as vectors: each source page becomes a Form XObject placed on a new sheet the
//! way the preview and the cairo path place it, so text stays text. Used whenever a job needs no
//! pixels: no clean-up, marks, page stamps or trimming. (After Zerkalo's `imposition.rs`.)

use lopdf::{Dictionary, Document, Object, ObjectId, Stream};

use crate::look::Look;
use crate::sheet::{impose, placement, slot_look, slot_rects, FULL};

/// Whether a job on these terms can go as vectors. Black and white can, to a printer told to
/// print in greys, but a PDF saved in black and white must be drawn grey.
pub(crate) fn can_keep_vectors(look: &Look, marks_shown: bool, to_file: bool) -> bool {
    !look.recolour.active()
        && look.lighten_strength() <= 0.0
        && !(look.mono && to_file)
        && look.fit != crate::Fit::Trim
        && !look.stamp
        && !marks_shown
}

struct SourcePage {
    /// MediaBox as [x0, y0, x1, y1].
    media: [f64; 4],
    content: Vec<u8>,
    resources: Dictionary,
    group: Option<Object>,
}

impl SourcePage {
    fn size(&self) -> (f64, f64) {
        (self.media[2] - self.media[0], self.media[3] - self.media[1])
    }
}

/// `pages` (1-based) of `pdf` laid onto sheets of `paper` (points, portrait) as `look` asks. An
/// error says why the PDF can't be kept as vectors (a page turned or cropped, say), and the job is
/// then drawn instead.
pub(crate) fn impose_pdf(
    pdf: &[u8],
    pages: &[u32],
    look: &Look,
    paper: (f64, f64),
) -> Result<Vec<u8>, String> {
    let mut doc = Document::load_mem(pdf).map_err(|e| format!("Couldn't read the PDF: {e}"))?;
    let page_ids: Vec<ObjectId> = doc.get_pages().values().copied().collect();
    if let Some(bad) = pages
        .iter()
        .find(|&&p| p == 0 || p as usize > page_ids.len())
    {
        return Err(format!("Page {bad} isn't in the document."));
    }
    let wanted: Vec<usize> = pages.iter().map(|&p| p as usize - 1).collect();
    let sources = read_sources(&doc, &page_ids, &wanted)?;
    let sheets = impose(look.layout, wanted.len());

    let mut forms: Vec<Option<ObjectId>> = vec![None; page_ids.len()];
    for &index in &wanted {
        if forms[index].is_none() {
            if let Some(source) = &sources[index] {
                forms[index] = Some(make_form(&mut doc, source));
            }
        }
    }
    let tree_id = doc
        .catalog()
        .and_then(|c| c.get(b"Pages"))
        .and_then(Object::as_reference)
        .map_err(|e| format!("The PDF has no page tree: {e}"))?;
    let mut new_pages = Vec::with_capacity(sheets.len());
    for sheet in &sheets {
        let slots: Vec<Option<usize>> = sheet.iter().map(|s| s.map(|i| wanted[i])).collect();
        new_pages.push(make_sheet(
            &mut doc, &slots, &sources, &forms, look, paper, tree_id,
        ));
    }
    let tree = doc
        .get_dictionary_mut(tree_id)
        .map_err(|e| format!("The PDF's page tree is unreadable: {e}"))?;
    tree.set(
        "Kids",
        new_pages
            .iter()
            .map(|id| Object::Reference(*id))
            .collect::<Vec<_>>(),
    );
    tree.set("Count", new_pages.len() as i64);
    doc.prune_objects();
    let mut out = Vec::new();
    doc.save_to(&mut out)
        .map_err(|e| format!("Couldn't write the PDF: {e}"))?;
    Ok(out)
}

fn read_sources(
    doc: &Document,
    page_ids: &[ObjectId],
    wanted: &[usize],
) -> Result<Vec<Option<SourcePage>>, String> {
    let mut sources: Vec<Option<SourcePage>> = (0..page_ids.len()).map(|_| None).collect();
    for &index in wanted {
        if sources[index].is_some() {
            continue;
        }
        let id = page_ids[index];
        let media = inherited_box(doc, id, b"MediaBox")?.ok_or("A page has no MediaBox.")?;
        if let Some(crop) = inherited_box(doc, id, b"CropBox")? {
            if crop.iter().zip(media).any(|(a, b)| (a - b).abs() > 0.5) {
                return Err("A page is cropped.".into());
            }
        }
        let rotate = inherited(doc, id, b"Rotate")
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(0);
        if rotate.rem_euclid(360) != 0 {
            return Err("A page is turned.".into());
        }
        let (inline, inherited_res) = doc
            .get_page_resources(id)
            .map_err(|e| format!("Couldn't read a page's resources: {e}"))?;
        let mut resources = Dictionary::new();
        for res_id in inherited_res.iter().rev() {
            if let Ok(dict) = doc.get_dictionary(*res_id) {
                merge_into(&mut resources, dict);
            }
        }
        if let Some(dict) = inline {
            merge_into(&mut resources, dict);
        }
        let group = doc
            .get_dictionary(id)
            .ok()
            .and_then(|p| p.get(b"Group").ok())
            .cloned();
        sources[index] = Some(SourcePage {
            media,
            content: doc.get_page_content(id),
            resources,
            group,
        });
    }
    Ok(sources)
}

fn merge_into(target: &mut Dictionary, source: &Dictionary) {
    for (key, value) in source.iter() {
        target.set(key.to_vec(), value.clone());
    }
}

/// An inheritable page attribute, walking up the page tree.
fn inherited<'a>(doc: &'a Document, page: ObjectId, key: &[u8]) -> Option<&'a Object> {
    let mut node = page;
    for _ in 0..32 {
        let dict = doc.get_dictionary(node).ok()?;
        if let Ok(value) = dict.get(key) {
            return match value {
                Object::Reference(id) => doc.get_object(*id).ok(),
                v => Some(v),
            };
        }
        node = dict.get(b"Parent").and_then(Object::as_reference).ok()?;
    }
    None
}

fn inherited_box(doc: &Document, page: ObjectId, key: &[u8]) -> Result<Option<[f64; 4]>, String> {
    let Some(value) = inherited(doc, page, key) else {
        return Ok(None);
    };
    let values = value
        .as_array()
        .map_err(|_| "A page box is malformed.".to_string())?;
    if values.len() != 4 {
        return Err("A page box is malformed.".into());
    }
    let mut out = [0.0f64; 4];
    for (slot, v) in out.iter_mut().zip(values) {
        *slot = v
            .as_float()
            .map_err(|_| "A page box is malformed.".to_string())? as f64;
    }
    Ok(Some([
        out[0].min(out[2]),
        out[1].min(out[3]),
        out[0].max(out[2]),
        out[1].max(out[3]),
    ]))
}

fn make_form(doc: &mut Document, page: &SourcePage) -> ObjectId {
    let real = |v: f64| Object::Real(v as f32);
    let mut dict = Dictionary::new();
    dict.set("Type", Object::Name(b"XObject".to_vec()));
    dict.set("Subtype", Object::Name(b"Form".to_vec()));
    dict.set("FormType", 1i64);
    dict.set(
        "BBox",
        page.media.iter().map(|&v| real(v)).collect::<Vec<_>>(),
    );
    dict.set(
        "Matrix",
        vec![
            real(1.0),
            real(0.0),
            real(0.0),
            real(1.0),
            real(-page.media[0]),
            real(-page.media[1]),
        ],
    );
    dict.set("Resources", Object::Dictionary(page.resources.clone()));
    if let Some(group) = &page.group {
        dict.set("Group", group.clone());
    }
    doc.add_object(Stream::new(dict, page.content.clone()))
}

/// The sheet's size in points, and whether it is turned, as the preview and printer have it.
fn sheet_size(look: &Look, (w, h): (f64, f64), first: Option<(f64, f64)>) -> ((f64, f64), bool) {
    let landscape = look.orientation.landscape(look.layout, first);
    let (w, h) = (w.min(h), w.max(h));
    (if landscape { (h, w) } else { (w, h) }, landscape)
}

fn make_sheet(
    doc: &mut Document,
    slots: &[Option<usize>],
    sources: &[Option<SourcePage>],
    forms: &[Option<ObjectId>],
    look: &Look,
    paper: (f64, f64),
    parent: ObjectId,
) -> ObjectId {
    let first = slots
        .iter()
        .flatten()
        .find_map(|&i| sources[i].as_ref().map(SourcePage::size));
    let ((sheet_w, sheet_h), landscape) = sheet_size(look, paper, first);
    let grid = look.layout.grid(landscape);
    let rects = slot_rects((sheet_w, sheet_h), look, grid);
    let inner = slot_look(look, rects.len());
    let mut xobjects = Dictionary::new();
    let mut content = String::new();
    for (n, (&(rx, ry, rw, rh), slot)) in rects.iter().zip(slots).enumerate() {
        let Some(index) = slot else { continue };
        let (Some(page), Some(form)) = (&sources[*index], forms[*index]) else {
            continue;
        };
        let (pw, ph) = page.size();
        let (x, y, scale) = placement((rw, rh), (pw, ph), &inner, FULL);
        let left = rx + x;
        let bottom = sheet_h - (ry + y + ph * scale);
        let name = format!("FpP{n}");
        xobjects.set(name.as_bytes().to_vec(), Object::Reference(form));
        content.push_str(&format!(
            "q {scale:.6} 0 0 {scale:.6} {left:.4} {bottom:.4} cm /{name} Do Q\n"
        ));
    }
    let mut resources = Dictionary::new();
    resources.set("XObject", Object::Dictionary(xobjects));
    let resources_id = doc.add_object(Object::Dictionary(resources));
    let content_id = doc.add_object(Stream::new(Dictionary::new(), content.into_bytes()));
    let mut page = Dictionary::new();
    page.set("Type", Object::Name(b"Page".to_vec()));
    page.set("Parent", Object::Reference(parent));
    page.set("Resources", Object::Reference(resources_id));
    page.set("Contents", Object::Reference(content_id));
    page.set(
        "MediaBox",
        vec![
            Object::Real(0.0),
            Object::Real(0.0),
            Object::Real(sheet_w as f32),
            Object::Real(sheet_h as f32),
        ],
    );
    doc.add_object(page)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Layout;

    fn pdf(sizes: &[(f64, f64)], rotate: Option<i64>) -> Vec<u8> {
        let mut doc = Document::with_version("1.7");
        let tree_id = doc.new_object_id();
        let mut kids = Vec::new();
        for (i, &(w, h)) in sizes.iter().enumerate() {
            let content_id = doc.add_object(Stream::new(
                Dictionary::new(),
                format!("BT /F1 12 Tf 10 10 Td (page {i}) Tj ET").into_bytes(),
            ));
            let mut page = Dictionary::new();
            page.set("Type", Object::Name(b"Page".to_vec()));
            page.set("Parent", Object::Reference(tree_id));
            page.set("Contents", Object::Reference(content_id));
            page.set("Resources", Object::Dictionary(Dictionary::new()));
            page.set(
                "MediaBox",
                vec![0.0.into(), 0.0.into(), (w as f32).into(), (h as f32).into()],
            );
            if let Some(r) = rotate {
                page.set("Rotate", r);
            }
            kids.push(Object::Reference(doc.add_object(page)));
        }
        let mut tree = Dictionary::new();
        tree.set("Type", Object::Name(b"Pages".to_vec()));
        tree.set("Count", kids.len() as i64);
        tree.set("Kids", kids);
        doc.objects.insert(tree_id, Object::Dictionary(tree));
        let mut catalog = Dictionary::new();
        catalog.set("Type", Object::Name(b"Catalog".to_vec()));
        catalog.set("Pages", Object::Reference(tree_id));
        let catalog_id = doc.add_object(catalog);
        doc.trailer.set("Root", Object::Reference(catalog_id));
        let mut out = Vec::new();
        doc.save_to(&mut out).unwrap();
        out
    }

    fn sheets(pdf: &[u8]) -> Vec<((f64, f64), String)> {
        let doc = Document::load_mem(pdf).unwrap();
        doc.get_pages()
            .values()
            .map(|id| {
                let m = inherited_box(&doc, *id, b"MediaBox").unwrap().unwrap();
                let content = String::from_utf8_lossy(&doc.get_page_content(*id)).to_string();
                ((m[2] - m[0], m[3] - m[1]), content)
            })
            .collect()
    }

    const A4: (f64, f64) = (595.276, 841.89);

    fn a4() -> Look {
        Look {
            paper: "iso_a4".into(),
            margin_mm: 0.0,
            ..Look::default()
        }
    }

    #[test]
    fn two_portrait_pages_share_a_landscape_sheet_as_vectors() {
        let src = pdf(&[(595.0, 842.0); 3], None);
        let look = Look {
            layout: Layout::Two,
            ..a4()
        };
        let out = sheets(&impose_pdf(&src, &[1, 2, 3], &look, A4).unwrap());
        assert_eq!(out.len(), 2);
        assert!(out[0].0 .0 > out[0].0 .1, "landscape: {:?}", out[0].0);
        assert_eq!(out[0].1.matches(" Do ").count(), 2);
        assert_eq!(out[1].1.matches(" Do ").count(), 1);
    }

    #[test]
    fn a_page_on_its_own_paper_at_no_margin_is_placed_as_it_was() {
        let src = pdf(&[(595.276, 841.89)], None);
        let out = sheets(&impose_pdf(&src, &[1], &a4(), A4).unwrap());
        assert!(
            out[0]
                .1
                .contains("q 1.000000 0 0 1.000000 0.0000 0.0000 cm"),
            "{}",
            out[0].1
        );
    }

    #[test]
    fn a_turned_page_is_left_to_the_drawn_path() {
        let src = pdf(&[(595.0, 842.0)], Some(90));
        assert!(impose_pdf(&src, &[1], &a4(), A4).is_err());
        assert!(impose_pdf(&pdf(&[(595.0, 842.0)], None), &[2], &a4(), A4).is_err());
    }

    #[test]
    fn only_a_job_that_needs_no_pixels_keeps_its_vectors() {
        let look = a4();
        assert!(can_keep_vectors(&look, false, true));
        assert!(!can_keep_vectors(&look, true, true));
        let mono = Look { mono: true, ..a4() };
        assert!(can_keep_vectors(&mono, false, false));
        assert!(!can_keep_vectors(&mono, false, true));
        let stamped = Look {
            stamp: true,
            ..a4()
        };
        assert!(!can_keep_vectors(&stamped, false, false));
    }
}
