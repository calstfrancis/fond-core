//! The reader's notes on a document as a printed handout: each mark's words, its comment and
//! tags, under the printed page it is on, in the order they come in the document.

use gtk4::glib;

/// One mark or note, ready to print.
#[derive(Clone, Debug, PartialEq)]
pub struct NoteItem {
    /// What it is filed under: "Page 12", "Chapter 3".
    pub place: String,
    /// The words marked.
    pub quote: Option<String>,
    /// The reader's own comment.
    pub comment: Option<String>,
    pub rgb: Option<[u8; 3]>,
    /// What its colour means to the reader ("Key idea"), printed beside it so the handout reads
    /// in black and white too.
    pub role: Option<String>,
    pub tags: Vec<String>,
}

impl NoteItem {
    fn is_empty(&self) -> bool {
        blank(self.quote.as_deref()) && blank(self.comment.as_deref())
    }
}

fn blank(s: Option<&str>) -> bool {
    s.map_or(true, |s| s.trim().is_empty())
}

fn esc(s: &str) -> String {
    glib::markup_escape_text(s.trim()).to_string()
}

/// The handout as Pango markup. In black and white the colour bar is grey, and the colour's
/// meaning, named beside it, is what tells marks apart.
pub fn markup(title: &str, notes: &[NoteItem], mono: bool) -> String {
    let mut out = format!(
        "<span size=\"x-large\" weight=\"bold\">{}</span>\n<span size=\"small\" foreground=\"#555555\">{}</span>\n",
        esc(title),
        match notes.iter().filter(|n| !n.is_empty()).count() {
            1 => "One note".to_string(),
            n => format!("{n} notes"),
        }
    );
    let mut place: Option<&str> = None;
    for note in notes.iter().filter(|n| !n.is_empty()) {
        if place != Some(note.place.as_str()) {
            out.push_str(&format!("\n<b>{}</b>\n", esc(&note.place)));
            place = Some(&note.place);
        }
        let role = note.role.as_deref();
        let bar = note.rgb.map(|rgb| {
            let [r, g, b] = if mono {
                let v = crate::sheet::luma(rgb.map(|c| c as f64)).round() as u8;
                [v; 3]
            } else {
                rgb
            };
            format!("<span foreground=\"#{r:02x}{g:02x}{b:02x}\">▌</span>")
        });
        out.push('\n');
        if let Some(bar) = &bar {
            out.push_str(bar);
            out.push(' ');
        }
        if let Some(role) = role {
            out.push_str(&format!(
                "<span size=\"small\" foreground=\"#555555\">{}</span>\n",
                esc(role)
            ));
        } else if bar.is_some() {
            out.push('\n');
        }
        if let Some(quote) = note.quote.as_deref().filter(|q| !q.trim().is_empty()) {
            out.push_str(&format!(
                "“{}”\n",
                esc(&crate::unwrap_lines(quote).replace("\n\n", " "))
            ));
        }
        if let Some(comment) = note.comment.as_deref().filter(|c| !c.trim().is_empty()) {
            out.push_str(&format!("<i>{}</i>\n", esc(comment)));
        }
        if !note.tags.is_empty() {
            let tags: Vec<String> = note.tags.iter().map(|t| format!("#{t}")).collect();
            out.push_str(&format!(
                "<span size=\"small\" foreground=\"#555555\">{}</span>\n",
                esc(&tags.join(" "))
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(place: &str, quote: &str) -> NoteItem {
        NoteItem {
            place: place.into(),
            quote: Some(quote.into()),
            comment: None,
            rgb: None,
            role: None,
            tags: Vec::new(),
        }
    }

    #[test]
    fn notes_are_grouped_under_their_page_once() {
        let m = markup(
            "Book",
            &[
                note("Page 3", "one"),
                note("Page 3", "two"),
                note("Page 9", "three"),
            ],
            false,
        );
        assert_eq!(m.matches("<b>Page 3</b>").count(), 1);
        assert_eq!(m.matches("<b>Page 9</b>").count(), 1);
        assert!(m.contains("3 notes"));
        assert!(m.find("one").unwrap() < m.find("three").unwrap());
    }

    #[test]
    fn text_is_escaped_and_a_colour_is_named_by_its_role() {
        let mut n = note("Page 1", "a < b & c");
        n.rgb = Some([0xD6, 0xB8, 0x6A]);
        n.role = Some("Key idea / thesis".into());
        n.comment = Some("mine".into());
        n.tags = vec!["exam".into()];
        let m = markup("A & B", &[n], false);
        assert!(m.contains("A &amp; B"));
        assert!(m.contains("a &lt; b &amp; c"));
        assert!(m.contains("Key idea / thesis"));
        assert!(m.contains("#d6b86a"));
        assert!(m.contains("<i>mine</i>"));
        assert!(m.contains("#exam"));
        let grey = markup(
            "A",
            &[NoteItem {
                rgb: Some([0xD6, 0xB8, 0x6A]),
                ..note("Page 1", "x")
            }],
            true,
        );
        assert!(!grey.contains("#d6b86a"));
        assert!(gtk4::pango::parse_markup(&m, '\0').is_ok());
    }

    #[test]
    fn empty_notes_are_left_out() {
        let mut n = note("Page 1", "  ");
        n.quote = Some(" ".into());
        let m = markup("A", &[n], false);
        assert!(!m.contains("Page 1"));
    }
}
