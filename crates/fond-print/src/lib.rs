//! The Fond suite's print window. An app hands it what it can print (selected text, the pages of
//! a PDF, the reader's notes, a chapter laid out on demand, or a job it draws itself), and the
//! window asks what to print and how, shows every sheet as it will come out, and sends it straight
//! to the printer chosen there, saves it as a PDF, or hands it to the system's print dialog.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gtk4::cairo;

mod colours;
mod hatch;
pub mod labels;
mod look;
mod notes;
mod pages;
pub mod printers;
mod sheet;
mod store;
mod vector;
mod window;

pub use hatch::{hatch, Pattern};
pub use look::{Face, Fit, Layout, Look, Orientation, DOCUMENT_PAPER};
pub use notes::NoteItem;
pub use printers::Sides;
pub use window::show;

/// Text picked out of the document.
#[derive(Clone)]
pub struct Selection {
    pub text: String,
    /// Where it comes from ("p. 42", "chapter 3"), for the footer.
    pub locator: Option<String>,
}

/// A page rendered to pixels: RGBA rows, and the page's size in points.
pub struct Rendered {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub pt: (f64, f64),
}

/// Renders a document's pages, off the GTK thread, for the preview and for printing what needs
/// pixels (clean-up, marks, black and white).
pub trait PageSource: Send + Sync {
    /// Page `page` (1-based), whole, at about `px_per_pt` pixels per point.
    fn render(&self, page: u32, px_per_pt: f64) -> Option<Rendered>;
}

/// A PDF whose pages can be printed as they are.
#[derive(Clone)]
pub struct Pages {
    /// The PDF on disk; also what the colours taken out of it are remembered by.
    pub path: PathBuf,
    pub source: Arc<dyn PageSource>,
    /// 1-based.
    pub current: u32,
    pub count: u32,
    /// The document's own page numbers, by 0-based page; empty where it has none.
    pub labels: Vec<Option<String>>,
    /// The Contents sections the current page is in, outermost first.
    pub sections: Vec<Section>,
    /// The reader's marks, for printing over the pages.
    pub marks: Vec<PageMark>,
    /// The document's own paper size in points, when every page shares it: offered as "As the
    /// document", and the size a job keeps its vectors at most simply.
    pub paper: Option<(f64, f64)>,
}

/// A part of the document from its Contents, with the file pages it runs over (1-based).
#[derive(Clone, Debug, PartialEq)]
pub struct Section {
    pub title: String,
    pub first: u32,
    pub last: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkStyle {
    Highlight,
    Underline,
    Strikeout,
    /// A clipped area: outlined, with the page showing through.
    Outline,
}

/// One of the reader's marks on a page, for printing.
#[derive(Clone, Debug, PartialEq)]
pub struct PageMark {
    /// 1-based.
    pub page: u32,
    pub style: MarkStyle,
    pub rgb: [u8; 3],
    /// The texture that tells it apart without its colour, for black and white.
    pub pattern: Option<Pattern>,
    /// `[x0, y0, x1, y1]` as fractions of the page as shown, from its top left.
    pub rects: Vec<[f64; 4]>,
}

/// Lays a chapter out as PDF pages on the paper of the given setup, handing them back, or `None`.
/// The window removes the file when it closes.
pub type MakeChapter = Rc<dyn Fn(&gtk4::PageSetup, Box<dyn FnOnce(Option<Pages>)>)>;

/// A part of the document (an EPUB chapter) that prints by being laid out as pages first.
pub struct Chapter {
    pub make: MakeChapter,
    /// The app's own way to print it, when it can't be laid out.
    pub system: Rc<dyn Fn(&gtk4::Window)>,
}

/// Draws one sheet (0-based) on a printable area of the given size, in black and white if asked.
pub type DrawSheet = Rc<dyn Fn(&cairo::Context, (f64, f64), usize, bool)>;

/// Something to tell the person, such as a toast.
pub type Say = Rc<dyn Fn(&str)>;

/// Sheets the app draws itself (a timetable, a chart), on whatever paper is chosen.
#[derive(Clone)]
pub struct Drawn {
    /// Its name in the window's "Print" menu.
    pub label: String,
    /// A line saying what it is.
    pub about: String,
    /// Whether it reads best across a landscape sheet, which "Match each page" then uses.
    pub landscape: bool,
    /// How many sheets it takes on a printable area this size, in points.
    pub sheets: Rc<dyn Fn((f64, f64)) -> usize>,
    /// Draws one sheet (0-based) on a printable area this size, in black and white if asked.
    pub draw: DrawSheet,
}

/// A starting point offered above the individual settings: it only sets them, and they stay free
/// to change afterwards.
#[derive(Clone, Debug)]
pub struct Preset {
    pub label: String,
    pub layout: Layout,
    pub sides: Sides,
    pub mono: bool,
}

pub struct Request {
    pub title: String,
    /// Where the window keeps its settings: the app's own config folder.
    pub settings_dir: PathBuf,
    pub selection: Option<Selection>,
    pub pages: Option<Pages>,
    /// The reader's notes on the document, in the document's order.
    pub notes: Vec<NoteItem>,
    pub chapter: Option<Chapter>,
    pub drawn: Option<Drawn>,
    /// Whether marks carry their texture even in colour (the reader's own setting).
    pub textures: bool,
    /// Tells the person something once the window has closed ("Sent to …"), as a toast.
    pub on_sent: Option<Say>,
    /// The settings to start from before the app has printed anything (Zerkalo: the document's
    /// own paper, no extra margin).
    pub first_look: Option<Look>,
    /// Quick setups ("Proof", "Booklet"); none shows no row.
    pub presets: Vec<Preset>,
    /// Open with "Whole document" chosen instead of the page in view: for an app that
    /// prints what someone wrote rather than a page they are reading.
    pub whole_document_first: bool,
}

impl Request {
    /// A request with nothing to print yet, keeping settings in `settings_dir`.
    pub fn new(title: impl Into<String>, settings_dir: impl Into<PathBuf>) -> Request {
        Request {
            title: title.into(),
            settings_dir: settings_dir.into(),
            selection: None,
            pages: None,
            notes: Vec::new(),
            chapter: None,
            drawn: None,
            textures: false,
            on_sent: None,
            first_look: None,
            presets: Vec::new(),
            whole_document_first: false,
        }
    }
}

/// Selected text as paragraphs: the line breaks a page imposes are not the reader's to keep,
/// and a word split across lines by a hyphen is joined.
pub fn unwrap_lines(text: &str) -> String {
    let mut paragraphs: Vec<String> = Vec::new();
    let mut current = String::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() {
            if !current.is_empty() {
                paragraphs.push(std::mem::take(&mut current));
            }
            continue;
        }
        if current.is_empty() {
            current.push_str(line);
        } else if current.ends_with('-')
            && current
                .chars()
                .rev()
                .nth(1)
                .is_some_and(|c| c.is_alphabetic())
            && line.chars().next().is_some_and(|c| c.is_lowercase())
        {
            current.pop();
            current.push_str(line);
        } else {
            current.push(' ');
            current.push_str(line);
        }
    }
    if !current.is_empty() {
        paragraphs.push(current);
    }
    paragraphs.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_line_breaks_are_unwrapped() {
        assert_eq!(
            unwrap_lines("The quick brown\nfox jumped over\n\nA new para-\ngraph here."),
            "The quick brown fox jumped over\n\nA new paragraph here."
        );
    }

    #[test]
    fn a_dash_before_a_capital_is_kept() {
        assert_eq!(unwrap_lines("well-\nKnown"), "well- Known");
    }
}
