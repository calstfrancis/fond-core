//! How a print job looks, remembered between jobs in the app's own settings folder.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::printers::Sides;

pub(crate) const LIGHTEN_DEFAULT: f64 = 1.0;
pub(crate) const SIZE_RANGE: (f64, f64) = (6.0, 36.0);
pub(crate) const SPACING_RANGE: (f64, f64) = (1.0, 2.5);
pub(crate) const MARGIN_RANGE: (f64, f64) = (0.0, 60.0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Face {
    #[default]
    Serif,
    Sans,
    Mono,
}

impl Face {
    pub(crate) const ALL: [Face; 3] = [Face::Serif, Face::Sans, Face::Mono];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Face::Serif => "Serif",
            Face::Sans => "Sans",
            Face::Mono => "Monospace",
        }
    }

    pub(crate) fn pango(self) -> &'static str {
        match self {
            Face::Serif => "Serif",
            Face::Sans => "Sans",
            Face::Mono => "Monospace",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Fit {
    #[default]
    Page,
    /// Fitted by what is printed on the page, its white margins trimmed.
    Trim,
    Actual,
}

impl Fit {
    pub(crate) const ALL: [Fit; 3] = [Fit::Page, Fit::Trim, Fit::Actual];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Fit::Page => "Fit page to paper",
            Fit::Trim => "Fit text to paper",
            Fit::Actual => "Actual size",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Orientation {
    /// Each sheet turned to suit its page: slides and wide tables print landscape.
    #[default]
    Auto,
    Portrait,
    Landscape,
}

impl Orientation {
    pub(crate) const ALL: [Orientation; 3] = [
        Orientation::Auto,
        Orientation::Portrait,
        Orientation::Landscape,
    ];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Orientation::Auto => "Match each page",
            Orientation::Portrait => "Portrait",
            Orientation::Landscape => "Landscape",
        }
    }

    /// Whether a sheet carrying pages `shape` points in size, laid out by `layout`, is turned
    /// sideways.
    pub(crate) fn landscape(self, layout: Layout, shape: Option<(f64, f64)>) -> bool {
        match self {
            Orientation::Portrait => false,
            Orientation::Landscape => true,
            Orientation::Auto => {
                let wide = shape.is_some_and(|(w, h)| w > h * 1.05);
                wide != layout.crosswise()
            }
        }
    }
}

/// How many pages go on each sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Layout {
    #[default]
    One,
    Two,
    Four,
    /// Two to a side, ordered so the sheets fold into a booklet.
    Booklet,
}

impl Layout {
    pub(crate) const ALL: [Layout; 4] = [Layout::One, Layout::Two, Layout::Four, Layout::Booklet];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Layout::One => "One page per sheet",
            Layout::Two => "Two pages per sheet",
            Layout::Four => "Four pages per sheet",
            Layout::Booklet => "Booklet",
        }
    }

    pub(crate) fn slots(self) -> usize {
        match self {
            Layout::One => 1,
            Layout::Two | Layout::Booklet => 2,
            Layout::Four => 4,
        }
    }

    /// Whether its sheets lie the other way from its pages: two side by side fill a turned sheet.
    pub(crate) fn crosswise(self) -> bool {
        matches!(self, Layout::Two | Layout::Booklet)
    }

    /// Columns and rows of pages on a sheet.
    pub(crate) fn grid(self, landscape: bool) -> (usize, usize) {
        match self {
            Layout::One => (1, 1),
            Layout::Four => (2, 2),
            Layout::Two | Layout::Booklet if landscape => (2, 1),
            Layout::Two | Layout::Booklet => (1, 2),
        }
    }
}

/// The paper sizes offered, by GTK's names; the locale's own is added when it isn't one, and is
/// what an empty `Look::paper` means.
pub(crate) const PAPERS: [&str; 5] = ["iso_a4", "na_letter", "iso_a5", "na_legal", "iso_a3"];

/// How a print job looks. Remembered between jobs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub face: Face,
    pub size: f64,
    pub line_spacing: f64,
    pub margin_mm: f64,
    pub justify: bool,
    pub header: bool,
    pub page_numbers: bool,
    pub cite: bool,
    pub fit: Fit,
    /// GTK's name for the paper; empty for the locale's, [`DOCUMENT_PAPER`] for the document's own.
    pub paper: String,
    pub orientation: Orientation,
    /// Pages per sheet; one each time the window opens, so a booklet isn't a surprise next time.
    #[serde(skip)]
    pub layout: Layout,
    /// Print in greys, highlights told apart by texture.
    pub mono: bool,
    pub sides: Sides,
    /// The printer last printed on, by its system name.
    pub printer: String,
    /// Whether to raise the paper tone of scanned pages toward white. `None` in settings saved
    /// before it was a switch of its own, where a non-zero `lighten` meant on.
    #[serde(default)]
    pub lighten_on: Option<bool>,
    /// 0 to 1: how far.
    pub lighten: f64,
    /// While lightening, turn the scanner's dark edges and spine shadow into paper too.
    pub clear_edges: bool,
    pub stamp: bool,
    /// Print the reader's highlights and other marks over the pages.
    pub marks: bool,
    /// The document's own paper, in points, when it has one throughout.
    #[serde(skip)]
    pub doc_paper: Option<(f64, f64)>,
    /// Whether marks carry their texture in colour too: the app's setting, not kept here.
    #[serde(skip)]
    pub textures: bool,
    /// Colours taken out of the pages; kept per document, not with the rest.
    #[serde(skip)]
    pub(crate) recolour: crate::colours::Recolour,
}

impl Default for Look {
    fn default() -> Self {
        Look {
            face: Face::Serif,
            size: 12.0,
            line_spacing: 1.3,
            margin_mm: 22.0,
            justify: false,
            header: true,
            page_numbers: true,
            cite: true,
            fit: Fit::Page,
            paper: String::new(),
            orientation: Orientation::Auto,
            layout: Layout::One,
            mono: false,
            sides: Sides::One,
            printer: String::new(),
            lighten_on: Some(false),
            lighten: LIGHTEN_DEFAULT,
            clear_edges: true,
            stamp: false,
            marks: true,
            doc_paper: None,
            textures: false,
            recolour: crate::colours::Recolour::default(),
        }
    }
}

impl Look {
    /// These settings on the paper named by GTK (or [`DOCUMENT_PAPER`]), with `margin_mm` of margin:
    /// for an app that starts from something other than the usual defaults.
    pub fn on_paper(mut self, paper: &str, margin_mm: f64) -> Look {
        self.paper = paper.to_string();
        self.margin_mm = margin_mm;
        self
    }

    pub(crate) fn clamped(mut self) -> Look {
        self.size = self.size.clamp(SIZE_RANGE.0, SIZE_RANGE.1);
        self.line_spacing = self.line_spacing.clamp(SPACING_RANGE.0, SPACING_RANGE.1);
        self.margin_mm = self.margin_mm.clamp(MARGIN_RANGE.0, MARGIN_RANGE.1);
        if self.lighten_on.is_none() {
            self.lighten_on = Some(self.lighten > 0.0);
        }
        self.lighten = if self.lighten > 0.0 {
            self.lighten.clamp(0.05, 1.0)
        } else {
            LIGHTEN_DEFAULT
        };
        self.recolour = self.recolour.clamped();
        if !PAPERS.contains(&self.paper.as_str()) && self.paper != DOCUMENT_PAPER {
            self.paper.clear();
        }
        self
    }

    pub(crate) fn paper_size(&self) -> gtk4::PaperSize {
        match (self.paper.as_str(), self.doc_paper) {
            (DOCUMENT_PAPER, Some((w, h))) => {
                let (w, h) = (w.min(h), w.max(h));
                gtk4::PaperSize::new_custom(
                    DOCUMENT_PAPER,
                    &document_paper_label((w, h)),
                    w,
                    h,
                    gtk4::Unit::Points,
                )
            }
            ("" | DOCUMENT_PAPER, _) => gtk4::PaperSize::new(None),
            (name, _) => gtk4::PaperSize::new(Some(name)),
        }
    }

    pub(crate) fn page_orientation(landscape: bool) -> gtk4::PageOrientation {
        if landscape {
            gtk4::PageOrientation::Landscape
        } else {
            gtk4::PageOrientation::Portrait
        }
    }

    /// How far to lighten, 0 when it is off.
    pub(crate) fn lighten_strength(&self) -> f64 {
        if self.lighten_on == Some(true) {
            self.lighten
        } else {
            0.0
        }
    }

    fn path(dir: &Path) -> PathBuf {
        dir.join("print.json")
    }

    /// The settings last printed with, kept in `dir`; `first` before anything has been printed.
    pub fn load(dir: &Path, first: Option<&Look>) -> Look {
        let path = Look::path(dir);
        match (path.exists(), first) {
            (false, Some(first)) => first.clone().clamped(),
            _ => crate::store::load::<Look>(&path).clamped(),
        }
    }

    pub(crate) fn save(&self, dir: &Path) {
        crate::store::save(&Look::path(dir), self);
    }
}

/// What `Look::paper` holds for "the document's own paper".
pub const DOCUMENT_PAPER: &str = "document";

/// "As the document (148 × 210 mm)".
pub(crate) fn document_paper_label((w, h): (f64, f64)) -> String {
    let mm = |pt: f64| (pt * 25.4 / 72.0).round();
    format!("As the document ({} × {} mm)", mm(w.min(h)), mm(w.max(h)))
}

/// The paper sizes to offer: the document's own when it has one, then the locale's, then the
/// usual ones.
pub(crate) fn paper_names(doc_paper: Option<(f64, f64)>) -> Vec<String> {
    let mut names = Vec::new();
    if doc_paper.is_some() {
        names.push(DOCUMENT_PAPER.to_string());
    }
    names.push(gtk4::PaperSize::default().to_string());
    for name in PAPERS {
        if !names.iter().any(|n| n == name) {
            names.push(name.to_string());
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn look_survives_a_round_trip_and_clamps() {
        let l = Look {
            size: 500.0,
            ..Look::default()
        };
        assert_eq!(l.clamped().size, SIZE_RANGE.1);
        let json = serde_json::to_string(&Look::default()).unwrap();
        assert_eq!(
            serde_json::from_str::<Look>(&json).unwrap(),
            Look::default()
        );
    }

    #[test]
    fn settings_from_before_the_switch_keep_lightening_on() {
        let old: Look = serde_json::from_str(r#"{"lighten": 0.6}"#).unwrap();
        let old = old.clamped();
        assert_eq!(old.lighten_on, Some(true));
        assert!((old.lighten_strength() - 0.6).abs() < 1e-9);
        let off: Look = serde_json::from_str(r#"{"lighten": 0.0}"#).unwrap();
        let off = off.clamped();
        assert_eq!(off.lighten_strength(), 0.0);
        assert_eq!(off.lighten, LIGHTEN_DEFAULT);
    }
    #[test]
    fn two_portrait_pages_turn_the_sheet_and_four_do_not() {
        let portrait = Some((595.0, 842.0));
        let wide = Some((842.0, 595.0));
        assert!(!Orientation::Auto.landscape(Layout::One, portrait));
        assert!(Orientation::Auto.landscape(Layout::Two, portrait));
        assert!(Orientation::Auto.landscape(Layout::Booklet, portrait));
        assert!(!Orientation::Auto.landscape(Layout::Two, wide));
        assert!(!Orientation::Auto.landscape(Layout::Four, portrait));
        assert!(Orientation::Landscape.landscape(Layout::Four, portrait));
        assert_eq!(Layout::Two.grid(true), (2, 1));
        assert_eq!(Layout::Two.grid(false), (1, 2));
    }
}
