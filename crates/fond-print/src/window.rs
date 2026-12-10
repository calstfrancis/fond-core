//! The print window and the jobs it runs: text set afresh, PDF pages as they are with the
//! reader's marks and clean-up, notes as a handout, or sheets an app draws itself.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use gtk4::{cairo, gdk, glib, pango, prelude::*};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::look::{
    document_paper_label, paper_names, Face, Fit, Layout, Look, Orientation, MARGIN_RANGE,
    SIZE_RANGE, SPACING_RANGE,
};
use crate::printers::Sides;
use crate::sheet::{
    draw_pages_sheet, draw_text_sheet, impose, page_surface, prepare_pixels, typeset,
    typeset_markup, Frame, Placed,
};
use crate::{unwrap_lines, PageMark, PageSource, Pages, Request};

const PAGE_DPI_SCALE: f64 = 200.0 / 72.0;

/// A page rendered once for the preview; the dialog's settings are applied to a copy each time.
struct PageImage {
    rgba: Vec<u8>,
    width: u32,
    height: u32,
    pt: (f64, f64),
    paper: [f64; 3],
    /// Background colours found on it.
    found: Vec<([u8; 3], f64)>,
}
/// Pixels per point of the dialog's sheet preview: sharp at twice its size on screen.
const PREVIEW_PX_PER_PT: f64 = 1.25;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Scope {
    Selection,
    Current,
    /// Index into `Pages::sections`.
    Section(usize),
    Range,
    All,
    Chapter,
    Notes,
    Drawn,
}

const SECTION_TITLE_CHARS: usize = 34;

impl Scope {
    fn label(self, pages: Option<&Pages>, notes: usize, drawn: Option<&str>) -> String {
        match self {
            Scope::Selection => "Selected text".to_string(),
            Scope::Current => "This page".to_string(),
            Scope::Section(i) => {
                let title = pages
                    .and_then(|p| p.sections.get(i))
                    .map(|s| s.title.as_str())
                    .unwrap_or("");
                let short: String = title.chars().take(SECTION_TITLE_CHARS).collect();
                let more = if title.chars().count() > SECTION_TITLE_CHARS {
                    "…"
                } else {
                    ""
                };
                format!("Section: {short}{more}")
            }
            Scope::Range => "Pages…".to_string(),
            Scope::All => "Whole document".to_string(),
            Scope::Chapter => "This chapter".to_string(),
            Scope::Drawn => drawn.unwrap_or("Print").to_string(),
            Scope::Notes => match notes {
                1 => "Your notes (one)".to_string(),
                n => format!("Your notes ({n})"),
            },
        }
    }

    fn prints_pages(self) -> bool {
        matches!(
            self,
            Scope::Current | Scope::Section(_) | Scope::Range | Scope::All | Scope::Chapter
        )
    }

    /// Set afresh as text, rather than printed as the document's own pages.
    fn sets_text(self) -> bool {
        matches!(self, Scope::Selection | Scope::Notes)
    }
}

/// The file pages `scope` prints, or what is wrong with the range typed for it.
fn pages_for(scope: Scope, pages: &Pages, range: &str) -> Result<Vec<u32>, String> {
    match scope {
        Scope::Current => Ok(vec![pages.current]),
        Scope::Section(i) => pages
            .sections
            .get(i)
            .map(|s| (s.first..=s.last).collect())
            .ok_or_else(|| "No such section".to_string()),
        Scope::Range => crate::labels::parse_ranges(range, &pages.labels, pages.count),
        Scope::All | Scope::Chapter => Ok((1..=pages.count).collect()),
        _ => Ok(Vec::new()),
    }
}

/// Where a job's sheets go: through the system's print dialog, or into a PDF file (to keep, or
/// to send to a printer).
#[derive(Clone)]
enum Target {
    System,
    File(PathBuf),
}

type Done = Box<dyn Fn(gtk4::PrintOperationResult)>;

/// Text set afresh for printing.
struct TextBody {
    text: String,
    markup: bool,
    /// The running head.
    head: String,
    /// Where it comes from ("p. 42"), for the footer.
    locator: Option<String>,
}

impl TextBody {
    fn typeset(
        &self,
        layout: pango::Layout,
        look: &Look,
        area: (f64, f64),
    ) -> crate::sheet::Typeset {
        if self.markup {
            typeset_markup(layout, &self.text, look, area)
        } else {
            typeset(layout, &self.text, look, area)
        }
    }
}

/// What a job prints.
enum Job {
    Text(TextBody),
    Pages { source: Rc<Pages>, pages: Vec<u32> },
    Drawn(crate::Drawn),
}

fn run_job(parent: &gtk4::Window, target: Target, title: &str, job: Job, look: &Look, done: Done) {
    match job {
        Job::Text(body) => run_text_job(parent, target, title, body, look, done),
        Job::Pages { source, pages } => {
            run_pages_job(parent, target, title, &source, pages, look, done)
        }
        Job::Drawn(drawn) => run_drawn_job(parent, target, title, drawn, look, done),
    }
}

/// Runs `job` into the PDF `out`: as vectors when it needs no pixels, else drawn. `kept` says
/// the PDF is for keeping rather than for a printer, which can be told to print in greys.
fn to_file(
    parent: &gtk4::Window,
    out: PathBuf,
    kept: bool,
    title: &str,
    job: Job,
    look: &Look,
    done: Done,
) {
    let Job::Pages { source, pages } = job else {
        run_job(parent, Target::File(out), title, job, look, done);
        return;
    };
    let marks_shown = look.marks && source.marks.iter().any(|m| pages.contains(&m.page));
    if !crate::vector::can_keep_vectors(look, marks_shown, kept) {
        run_pages_job(parent, Target::File(out), title, &source, pages, look, done);
        return;
    }
    let paper = look.paper_size();
    let paper = (
        paper.width(gtk4::Unit::Points),
        paper.height(gtk4::Unit::Points),
    );
    let (parent, title, look) = (parent.clone(), title.to_string(), look.clone());
    glib::spawn_future_local(async move {
        let (path, wanted, how, file) = (
            source.path.clone(),
            pages.clone(),
            look.clone(),
            out.clone(),
        );
        let made = gtk4::gio::spawn_blocking(move || -> Result<(), String> {
            let pdf = std::fs::read(&path).map_err(|e| e.to_string())?;
            let laid = crate::vector::impose_pdf(&pdf, &wanted, &how, paper)?;
            std::fs::write(&file, laid).map_err(|e| e.to_string())
        })
        .await;
        match made {
            Ok(Ok(())) => done(gtk4::PrintOperationResult::Apply),
            // A page turned or cropped, say: drawn instead, which handles anything.
            _ => run_pages_job(
                &parent,
                Target::File(out),
                &title,
                &source,
                pages,
                &look,
                done,
            ),
        }
    });
}

/// Whether an app's own sheets lie landscape: as asked, or as the app says they read best.
fn drawn_landscape(look: &Look, drawn: &crate::Drawn) -> bool {
    let shape = if drawn.landscape {
        (2.0, 1.0)
    } else {
        (1.0, 2.0)
    };
    look.orientation.landscape(Layout::One, Some(shape))
}

/// The part of a printable area of `size` points inside the job's margins: its top left, size.
fn inside_margins(look: &Look, size: (f64, f64)) -> ((f64, f64), (f64, f64)) {
    let m = look.margin_mm * crate::sheet::PT_PER_MM;
    (
        (m, m),
        ((size.0 - 2.0 * m).max(36.0), (size.1 - 2.0 * m).max(36.0)),
    )
}

fn drawn_sheets(look: &Look, drawn: &crate::Drawn, size: (f64, f64)) -> usize {
    (drawn.sheets)(inside_margins(look, size).1).max(1)
}

fn draw_drawn(
    cr: &cairo::Context,
    look: &Look,
    drawn: &crate::Drawn,
    size: (f64, f64),
    sheet: usize,
) {
    let ((x, y), inner) = inside_margins(look, size);
    let _ = cr.save();
    cr.translate(x, y);
    (drawn.draw)(cr, inner, sheet, look.mono);
    let _ = cr.restore();
}

fn run_drawn_job(
    parent: &gtk4::Window,
    target: Target,
    title: &str,
    drawn: crate::Drawn,
    look: &Look,
    done: Done,
) {
    let op = new_operation(title, look, drawn_landscape(look, &drawn));
    let drawn = Rc::new(drawn);
    {
        let drawn = drawn.clone();
        let look = look.clone();
        op.connect_begin_print(move |op, ctx| {
            op.set_n_pages(drawn_sheets(&look, &drawn, (ctx.width(), ctx.height())) as i32);
        });
    }
    let look = look.clone();
    op.connect_draw_page(move |_, ctx, sheet| {
        draw_drawn(
            &ctx.cairo_context(),
            &look,
            &drawn,
            (ctx.width(), ctx.height()),
            sheet as usize,
        );
    });
    launch(op, parent, target, done);
}

fn run_text_job(
    parent: &gtk4::Window,
    target: Target,
    title: &str,
    body: TextBody,
    look: &Look,
    done: Done,
) {
    let set: Rc<RefCell<Option<crate::sheet::Typeset>>> = Rc::new(RefCell::new(None));
    let landscape = look.orientation.landscape(Layout::One, None);
    let op = new_operation(title, look, landscape);
    let look = look.clone();
    let body = Rc::new(body);
    {
        let set = set.clone();
        let look = look.clone();
        let body = body.clone();
        op.connect_begin_print(move |op, ctx| {
            let area = Frame::of(&look).body((ctx.width(), ctx.height()));
            let typeset = body.typeset(ctx.create_pango_layout(), &look, area);
            op.set_n_pages(typeset.pages.len() as i32);
            *set.borrow_mut() = Some(typeset);
        });
    }
    op.connect_draw_page(move |_, ctx, page_nr| {
        let guard = set.borrow();
        let Some(set) = guard.as_ref() else { return };
        draw_text_sheet(
            &ctx.cairo_context(),
            &|| ctx.create_pango_layout(),
            (ctx.width(), ctx.height()),
            set,
            page_nr as usize,
            &body.head,
            body.locator.as_deref(),
            &look,
        );
    });
    launch(op, parent, target, done);
}

/// A page rendered for printing, cleaned up as the job asks, with the part of it a sheet shows.
struct ReadyPage {
    page: u32,
    surface: cairo::ImageSurface,
    pt: (f64, f64),
    crop: [f64; 4],
}

fn ready_page(source: &dyn PageSource, page: u32, look: &Look) -> Option<ReadyPage> {
    let r = source.render(page, PAGE_DPI_SCALE)?;
    let mut rgba = r.rgba;
    let _ = prepare_pixels(&mut rgba, r.width as usize, look);
    let crop = crate::sheet::crop_for(look, &rgba, r.width as usize);
    Some(ReadyPage {
        page,
        surface: page_surface(rgba, r.width, r.height)?,
        pt: r.pt,
        crop,
    })
}

fn run_pages_job(
    parent: &gtk4::Window,
    target: Target,
    title: &str,
    source: &Pages,
    pages: Vec<u32>,
    look: &Look,
    done: Done,
) {
    let sheets = impose(look.layout, pages.len());
    let op = new_operation(title, look, false);
    op.set_n_pages(sheets.len() as i32);
    let renderer = source.source.clone();
    let labels = source.labels.clone();
    let marks: Vec<PageMark> = if look.marks {
        let wanted: std::collections::HashSet<u32> = pages.iter().copied().collect();
        source
            .marks
            .iter()
            .filter(|m| wanted.contains(&m.page))
            .cloned()
            .collect()
    } else {
        Vec::new()
    };
    let look = look.clone();
    let slots: Rc<Vec<Vec<Option<u32>>>> = Rc::new(
        sheets
            .iter()
            .map(|sheet| sheet.iter().map(|s| s.map(|i| pages[i])).collect())
            .collect(),
    );
    // GTK asks for a sheet's setup just before drawing it: its pages are rendered then, so their
    // shape can turn the sheet, and kept for the drawing.
    type Ready = Option<(i32, Vec<Option<ReadyPage>>)>;
    let ready: Rc<RefCell<Ready>> = Rc::new(RefCell::new(None));
    let fetch = {
        let ready = ready.clone();
        let slots = slots.clone();
        let look = look.clone();
        move |sheet_nr: i32| {
            if ready.borrow().as_ref().map(|r| r.0) == Some(sheet_nr) {
                return;
            }
            let Some(sheet) = slots.get(sheet_nr as usize) else {
                return;
            };
            let pages = sheet
                .iter()
                .map(|p| p.and_then(|p| ready_page(renderer.as_ref(), p, &look)))
                .collect();
            *ready.borrow_mut() = Some((sheet_nr, pages));
        }
    };
    let shape = {
        let ready = ready.clone();
        move || -> Option<(f64, f64)> {
            ready
                .borrow()
                .as_ref()
                .and_then(|r| r.1.iter().flatten().next().map(|p| p.pt))
        }
    };
    {
        let fetch = fetch.clone();
        let shape = shape.clone();
        let (orientation, layout) = (look.orientation, look.layout);
        op.connect_request_page_setup(move |_, _, sheet_nr, setup| {
            fetch(sheet_nr);
            setup.set_orientation(Look::page_orientation(
                orientation.landscape(layout, shape()),
            ));
        });
    }
    op.connect_draw_page(move |_, ctx, sheet_nr| {
        fetch(sheet_nr);
        let landscape = look.orientation.landscape(look.layout, shape());
        let guard = ready.borrow();
        let Some((_, pages)) = guard.as_ref() else {
            return;
        };
        let placed: Vec<Option<Placed>> = pages
            .iter()
            .map(|r| {
                r.as_ref().map(|r| Placed {
                    surface: &r.surface,
                    pt: r.pt,
                    crop: r.crop,
                    marks: marks.iter().filter(|m| m.page == r.page).collect(),
                    stamp: look.stamp.then(|| crate::labels::name(&labels, r.page)),
                })
            })
            .collect();
        draw_pages_sheet(
            &ctx.cairo_context(),
            &|| ctx.create_pango_layout(),
            (ctx.width(), ctx.height()),
            &look,
            look.layout.grid(landscape),
            &placed,
        );
    });
    launch(op, parent, target, done);
}

thread_local! {
    static SETTINGS: RefCell<Option<gtk4::PrintSettings>> = const { RefCell::new(None) };
}

/// A page setup for `paper` with no margins of its own: the job's margins are its only ones.
pub(crate) fn whole_sheet(paper: &gtk4::PaperSize) -> gtk4::PageSetup {
    let setup = gtk4::PageSetup::new();
    setup.set_paper_size(paper);
    for set in [
        gtk4::PageSetup::set_top_margin,
        gtk4::PageSetup::set_bottom_margin,
        gtk4::PageSetup::set_left_margin,
        gtk4::PageSetup::set_right_margin,
    ] {
        set(&setup, 0.0, gtk4::Unit::Points);
    }
    setup
}

/// A print operation on the paper `look` asks for, that remembers the printer and copies from the
/// last job, but not which of its pages that job printed: this job's pages are already the ones
/// chosen.
fn new_operation(title: &str, look: &Look, landscape: bool) -> gtk4::PrintOperation {
    let op = gtk4::PrintOperation::new();
    op.set_unit(gtk4::Unit::Points);
    op.set_job_name(title);
    op.set_allow_async(true);
    op.set_embed_page_setup(true);
    op.set_show_progress(true);
    op.set_use_full_page(true);
    let paper = look.paper_size();
    let orientation = Look::page_orientation(landscape);
    let setup = whole_sheet(&paper);
    setup.set_orientation(orientation);
    op.set_default_page_setup(Some(&setup));
    let settings = SETTINGS
        .with(|s| s.borrow().as_ref().map(|s| s.copy()))
        .unwrap_or_default();
    settings.set_print_pages(gtk4::PrintPages::All);
    settings.set_page_ranges(&[]);
    settings.set_page_set(gtk4::PageSet::All);
    settings.set_paper_size(&paper);
    settings.set_orientation(orientation);
    settings.set_use_color(!look.mono);
    settings.set_duplex(look.sides.duplex());
    if !look.printer.is_empty() {
        settings.set_printer(&look.printer);
    }
    op.set_print_settings(Some(&settings));
    op
}

fn launch(op: gtk4::PrintOperation, parent: &gtk4::Window, target: Target, done: Done) {
    let weak_parent = parent.downgrade();
    let action = match &target {
        Target::System => gtk4::PrintOperationAction::PrintDialog,
        Target::File(path) => {
            op.set_export_filename(path);
            gtk4::PrintOperationAction::Export
        }
    };
    op.connect_done(move |op, result| {
        if matches!(target, Target::System) {
            SETTINGS.with(|s| *s.borrow_mut() = op.print_settings());
        }
        if let (gtk4::PrintOperationResult::Error, Some(parent)) = (result, weak_parent.upgrade()) {
            let detail = op
                .error()
                .map(|e| e.message().to_string())
                .unwrap_or_else(|| "The print job failed.".to_string());
            gtk4::AlertDialog::builder()
                .message("Could not print")
                .detail(detail)
                .build()
                .show(Some(&parent));
        }
        done(result);
    });
    let _ = op.run(action, Some(parent));
}

/// A file for a job on its way to the printer, removed once sent. Any left an hour or more by a
/// job that never finished are cleared out first.
pub(crate) fn spool_path() -> PathBuf {
    static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let dir = glib::user_cache_dir().join("fond-print");
    let _ = std::fs::create_dir_all(&dir);
    let stale = std::time::Duration::from_secs(3600);
    for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > stale);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
    dir.join(format!(
        "job-{}-{}.pdf",
        std::process::id(),
        N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ))
}

/// The paper `look` asks for, turned sideways or not, in points, and the part of it the job is
/// laid out on as `[left, top, width, height]`: the whole sheet, the job's own margins being the
/// only ones.
fn sheet(look: &Look, landscape: bool) -> ((f64, f64), [f64; 4]) {
    let paper = look.paper_size();
    let u = gtk4::Unit::Points;
    let (w, h) = (paper.width(u), paper.height(u));
    let (w, h) = (w.min(h), w.max(h));
    let (w, h) = if landscape { (h, w) } else { (w, h) };
    ((w, h), [0.0, 0.0, w, h])
}

/// A picture of one sheet, drawn by `draw` on its printable area as the printer would.
fn preview_sheet(
    look: &Look,
    landscape: bool,
    draw: impl FnOnce(&cairo::Context, &dyn Fn() -> pango::Layout, (f64, f64)),
) -> Option<gdk::Texture> {
    let ((pw, ph), [left, top, aw, ah]) = sheet(look, landscape);
    let (w, h) = (
        (pw * PREVIEW_PX_PER_PT).round() as i32,
        (ph * PREVIEW_PX_PER_PT).round() as i32,
    );
    let mut surface = cairo::ImageSurface::create(cairo::Format::ARgb32, w, h).ok()?;
    {
        let cr = cairo::Context::new(&surface).ok()?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.paint().ok()?;
        cr.scale(PREVIEW_PX_PER_PT, PREVIEW_PX_PER_PT);
        cr.translate(left, top);
        cr.rectangle(0.0, 0.0, aw, ah);
        cr.clip();
        let fonts = pangocairo::functions::create_context(&cr);
        pangocairo::functions::context_set_resolution(&fonts, 72.0);
        draw(&cr, &|| pango::Layout::new(&fonts), (aw, ah));
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let bytes = glib::Bytes::from(&surface.data().ok()?[..]);
    Some(
        gdk::MemoryTexture::new(
            w,
            h,
            gdk::MemoryFormat::B8g8r8a8Premultiplied,
            &bytes,
            stride,
        )
        .upcast(),
    )
}

const LIGHTEN_ABOUT: &str = "For scans that would print grey or dark. Ink and layout stay put.";
const BOOKLET_ABOUT: &str =
    "Print two-sided, flipping on the short edge, then fold the stack in half";
/// How long to wait for the print systems before saying there are no printers.
const LOOKING_SECONDS: u32 = 6;

/// Whether an EPUB chapter has been laid out as pages yet.
enum ChapterState {
    Idle,
    Making,
    Ready(Rc<Pages>),
    Failed,
}

/// How the reader asked for the job.
#[derive(Clone)]
enum How {
    /// Straight to the printer chosen in the window.
    Direct,
    /// Through the system's print dialog.
    System,
    Pdf(PathBuf),
}

/// The line under the preview naming what a sheet holds.
fn sheet_caption(layout: Layout, index: usize, sheets: usize, names: &[String]) -> String {
    let what = match names {
        [] => "blank".to_string(),
        [one] => format!("page {one}"),
        many => format!("pages {}", many.join(", ")),
    };
    if sheets <= 1 {
        let mut c = what.chars();
        return c
            .next()
            .map(|f| f.to_uppercase().chain(c).collect())
            .unwrap_or_default();
    }
    let unit = if layout == Layout::Booklet {
        "Side"
    } else {
        "Sheet"
    };
    format!("{unit} {} of {sheets} · {what}", index + 1)
}

/// What the summary row says about the job.
#[derive(PartialEq)]
enum Status {
    Ok,
    Waiting,
    Wrong,
}

/// Ask what to print and how, then print it.
pub fn show(parent: &impl IsA<gtk4::Window>, request: Request) {
    let parent: gtk4::Window = parent.clone().upcast();
    let mut scopes = Vec::new();
    if request.selection.is_some() {
        scopes.push(Scope::Selection);
    }
    if let Some(p) = &request.pages {
        scopes.push(Scope::Current);
        scopes.extend((0..p.sections.len()).map(Scope::Section));
        scopes.extend([Scope::Range, Scope::All]);
    }
    if request.chapter.is_some() {
        scopes.push(Scope::Chapter);
    }
    if !request.notes.is_empty() {
        scopes.push(Scope::Notes);
    }
    if request.drawn.is_some() {
        scopes.insert(0, Scope::Drawn);
    }
    if scopes.is_empty() {
        return;
    }

    let doc_pages: Option<Rc<Pages>> = request.pages.clone().map(Rc::new);
    let request = Rc::new(request);
    let look = Rc::new(RefCell::new(Look::load(
        &request.settings_dir,
        request.first_look.as_ref(),
    )));
    let has_marks = request.pages.as_ref().is_some_and(|p| !p.marks.is_empty());
    let dialog = adw::Window::new();
    dialog.set_title(Some("Print"));
    dialog.set_modal(true);
    dialog.set_transient_for(Some(&parent));
    dialog.set_default_size(920, 740);
    dialog.set_size_request(360, 480);

    let page = adw::PreferencesPage::new();
    page.set_hexpand(true);

    let printer_group = adw::PreferencesGroup::new();
    printer_group.set_title("Printer");
    let printer_names = gtk4::StringList::new(&[]);
    let printer_row = adw::ComboRow::new();
    printer_row.set_title("Printer");
    printer_row.set_model(Some(&printer_names));
    printer_row.set_subtitle("Looking for printers…");
    printer_row.set_sensitive(false);
    printer_group.add(&printer_row);
    let copies_row = adw::SpinRow::with_range(1.0, 99.0, 1.0);
    copies_row.set_title("Copies");
    printer_group.add(&copies_row);
    let sides_row = adw::ComboRow::new();
    sides_row.set_title("Sides");
    sides_row.set_tooltip_text(Some(
        "Long edge turns like a book's pages; short edge like a wall calendar's",
    ));
    sides_row.set_model(Some(&gtk4::StringList::new(
        &Sides::ALL.iter().map(|s| s.label()).collect::<Vec<_>>(),
    )));
    printer_group.add(&sides_row);
    let mono_row = adw::SwitchRow::new();
    mono_row.set_title("Black and white");
    mono_row.set_subtitle("Highlights print grey, each meaning with a texture of its own");
    printer_group.add(&mono_row);
    let preset_row = adw::ComboRow::new();
    preset_row.set_title("Quick setup");
    if !request.presets.is_empty() {
        let mut names = vec!["Custom".to_string()];
        names.extend(request.presets.iter().map(|p| p.label.clone()));
        preset_row.set_model(Some(&gtk4::StringList::new(
            &names.iter().map(String::as_str).collect::<Vec<_>>(),
        )));
        printer_group.add(&preset_row);
    }
    page.add(&printer_group);

    let what = adw::PreferencesGroup::new();
    what.set_title("What to print");
    let scope_row = adw::ComboRow::new();
    scope_row.set_title("Print");
    let scope_labels: Vec<String> = scopes
        .iter()
        .map(|s| {
            s.label(
                request.pages.as_ref(),
                request.notes.len(),
                request.drawn.as_ref().map(|d| d.label.as_str()),
            )
        })
        .collect();
    scope_row.set_model(Some(&gtk4::StringList::new(
        &scope_labels.iter().map(String::as_str).collect::<Vec<_>>(),
    )));
    if request.whole_document_first {
        if let Some(i) = scopes.iter().position(|s| matches!(s, Scope::All)) {
            scope_row.set_selected(i as u32);
        }
    }
    what.add(&scope_row);
    let range_row = adw::EntryRow::new();
    let printed = request
        .pages
        .as_ref()
        .is_some_and(|p| crate::labels::differs(&p.labels));
    range_row.set_title(if printed {
        "Pages, as numbered in the document"
    } else {
        "Pages"
    });
    range_row.set_tooltip_text(Some(if printed {
        "For example 12-30, iv, 45-. Put a file page in brackets: (14)"
    } else {
        "For example 1-5, 8, 11-"
    }));
    if let Some(p) = &request.pages {
        range_row.set_text(&crate::labels::label(&p.labels, p.current));
    }
    what.add(&range_row);
    let summary_row = adw::ActionRow::new();
    summary_row.set_use_markup(false);
    summary_row.set_title_lines(0);
    summary_row.set_subtitle_lines(0);
    let summary_icon = gtk4::Image::from_icon_name("document-print-symbolic");
    summary_icon.set_accessible_role(gtk4::AccessibleRole::Presentation);
    summary_row.add_prefix(&summary_icon);
    what.add(&summary_row);
    page.add(&what);

    let text_group = adw::PreferencesGroup::new();
    text_group.set_title("Text");
    let face_row = adw::ComboRow::new();
    face_row.set_title("Typeface");
    face_row.set_model(Some(&gtk4::StringList::new(
        &Face::ALL.iter().map(|f| f.label()).collect::<Vec<_>>(),
    )));
    let size_row = adw::SpinRow::with_range(SIZE_RANGE.0, SIZE_RANGE.1, 0.5);
    size_row.set_title("Size (pt)");
    let spacing_row = adw::SpinRow::with_range(SPACING_RANGE.0, SPACING_RANGE.1, 0.05);
    spacing_row.set_title("Line spacing");
    spacing_row.set_digits(2);
    let justify_row = adw::SwitchRow::new();
    justify_row.set_title("Justify");
    text_group.add(&face_row);
    text_group.add(&size_row);
    text_group.add(&spacing_row);
    text_group.add(&justify_row);
    page.add(&text_group);

    let paper_group = adw::PreferencesGroup::new();
    paper_group.set_title("Paper");
    let doc_paper = request.pages.as_ref().and_then(|p| p.paper);
    let papers = paper_names(doc_paper);
    let paper_row = adw::ComboRow::new();
    paper_row.set_title("Size");
    paper_row.set_model(Some(&gtk4::StringList::new(
        &papers
            .iter()
            .map(|n| match (n.as_str(), doc_paper) {
                (crate::look::DOCUMENT_PAPER, Some(size)) => document_paper_label(size),
                _ => gtk4::PaperSize::new(Some(n)).display_name().to_string(),
            })
            .collect::<Vec<_>>()
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>(),
    )));
    paper_group.add(&paper_row);
    let orientation_row = adw::ComboRow::new();
    orientation_row.set_title("Orientation");
    orientation_row.set_model(Some(&gtk4::StringList::new(
        &Orientation::ALL
            .iter()
            .map(|o| o.label())
            .collect::<Vec<_>>(),
    )));
    paper_group.add(&orientation_row);
    let layout_row = adw::ComboRow::new();
    layout_row.set_title("Pages per sheet");
    layout_row.set_subtitle_lines(0);
    layout_row.set_model(Some(&gtk4::StringList::new(
        &Layout::ALL.iter().map(|l| l.label()).collect::<Vec<_>>(),
    )));
    paper_group.add(&layout_row);
    let fit_row = adw::ComboRow::new();
    fit_row.set_title("Scale");
    fit_row.set_model(Some(&gtk4::StringList::new(
        &Fit::ALL.iter().map(|f| f.label()).collect::<Vec<_>>(),
    )));
    paper_group.add(&fit_row);
    let margin_row = adw::SpinRow::with_range(MARGIN_RANGE.0, MARGIN_RANGE.1, 1.0);
    margin_row.set_title("Margins (mm)");
    paper_group.add(&margin_row);
    page.add(&paper_group);

    let extras_group = adw::PreferencesGroup::new();
    extras_group.set_title("On each sheet");
    let header_row = adw::SwitchRow::new();
    header_row.set_title("Title at the top");
    extras_group.add(&header_row);
    let numbers_row = adw::SwitchRow::new();
    numbers_row.set_title("Page numbers");
    extras_group.add(&numbers_row);
    let cite_row = adw::SwitchRow::new();
    cite_row.set_title("Source and page at the bottom");
    extras_group.add(&cite_row);
    let marks_row = adw::SwitchRow::new();
    marks_row.set_title("Your highlights and marks");
    extras_group.add(&marks_row);
    let stamp_row = adw::SwitchRow::new();
    stamp_row.set_title("Number each page");
    stamp_row.set_subtitle(&match request.pages.as_ref() {
        Some(p) if printed => format!(
            "Prints “{}” small at the foot, to match sheets to the document",
            crate::labels::name(&p.labels, p.current)
        ),
        _ => "Prints the page number small at the foot".to_string(),
    });
    extras_group.add(&stamp_row);
    page.add(&extras_group);

    let toasts = adw::ToastOverlay::new();
    let colour_rows = crate::colours::ColourRows::new(
        request
            .pages
            .as_ref()
            .map(|p| crate::colours::recall(&request.settings_dir, &p.path))
            .unwrap_or_default(),
        &toasts,
    );
    let scan_group = adw::PreferencesGroup::new();
    scan_group.set_title("Clean up the pages");
    scan_group.add(&colour_rows.row);
    let lighten_row = adw::ExpanderRow::new();
    lighten_row.set_title("Lighten scanned pages");
    lighten_row.set_subtitle(LIGHTEN_ABOUT);
    lighten_row.set_show_enable_switch(true);
    let strength_row = adw::ActionRow::new();
    strength_row.set_title("Strength");
    let lighten_scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 5.0, 100.0, 1.0);
    lighten_scale.set_width_request(200);
    lighten_scale.set_valign(gtk4::Align::Center);
    lighten_scale.set_draw_value(true);
    lighten_scale.set_value_pos(gtk4::PositionType::Right);
    lighten_scale.set_format_value_func(|_, v| format!("{v:.0}%"));
    lighten_scale.update_property(&[gtk4::accessible::Property::Label("Lightening strength")]);
    strength_row.add_suffix(&lighten_scale);
    lighten_row.add_row(&strength_row);
    let edges_row = adw::SwitchRow::new();
    edges_row.set_title("Clear dark edges");
    edges_row.set_subtitle("The scanner's shadow round the page and down the spine");
    lighten_row.add_row(&edges_row);
    scan_group.add(&lighten_row);
    page.add(&scan_group);

    let sheet_picture = gtk4::Picture::new();
    sheet_picture.set_content_fit(gtk4::ContentFit::Fill);
    sheet_picture.set_can_shrink(true);
    sheet_picture.add_css_class("card");
    let sheet_frame = gtk4::AspectFrame::new(0.5, 0.5, 210.0 / 297.0, false);
    sheet_frame.set_child(Some(&sheet_picture));
    sheet_frame.set_vexpand(true);
    let spinner = gtk4::Spinner::new();
    spinner.set_halign(gtk4::Align::Center);
    spinner.set_valign(gtk4::Align::Center);
    spinner.set_size_request(32, 32);
    spinner.set_visible(false);
    let sheet_overlay = gtk4::Overlay::new();
    sheet_overlay.set_child(Some(&sheet_frame));
    sheet_overlay.add_overlay(&spinner);
    let prev_sheet = gtk4::Button::from_icon_name("go-previous-symbolic");
    prev_sheet.set_tooltip_text(Some("Previous sheet (Page Up)"));
    prev_sheet.update_property(&[gtk4::accessible::Property::Label("Previous sheet")]);
    let next_sheet = gtk4::Button::from_icon_name("go-next-symbolic");
    next_sheet.set_tooltip_text(Some("Next sheet (Page Down)"));
    next_sheet.update_property(&[gtk4::accessible::Property::Label("Next sheet")]);
    for b in [&prev_sheet, &next_sheet] {
        b.add_css_class("flat");
        b.add_css_class("circular");
    }
    let sheet_label = gtk4::Label::new(None);
    sheet_label.set_hexpand(true);
    sheet_label.set_ellipsize(pango::EllipsizeMode::End);
    let sheet_nav = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    sheet_nav.append(&prev_sheet);
    sheet_nav.append(&sheet_label);
    sheet_nav.append(&next_sheet);
    let paper_label = gtk4::Label::new(None);
    paper_label.add_css_class("caption");
    paper_label.add_css_class("dim-label");
    let sheet_hint = gtk4::Label::new(None);
    sheet_hint.add_css_class("caption");
    sheet_hint.add_css_class("dim-label");
    sheet_hint.set_wrap(true);
    sheet_hint.set_justify(gtk4::Justification::Center);
    let original = gtk4::ToggleButton::with_label("Original");
    original.set_tooltip_text(Some(
        "Show the page as it is, without clean-up or marks. Holding the sheet does the same.",
    ));
    let show_removed = gtk4::ToggleButton::with_label("Show what’s removed");
    show_removed.set_tooltip_text(Some(
        "Marks the colour taken out with a grey check. It prints as white paper.",
    ));
    let view_buttons = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
    view_buttons.set_halign(gtk4::Align::Center);
    view_buttons.append(&original);
    view_buttons.append(&show_removed);
    let pane = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    pane.set_width_request(300);
    pane.set_margin_top(18);
    pane.set_margin_bottom(18);
    pane.set_margin_start(18);
    pane.set_margin_end(18);
    pane.append(&sheet_overlay);
    pane.append(&sheet_nav);
    pane.append(&paper_label);
    pane.append(&sheet_hint);
    pane.append(&view_buttons);
    // Two columns of equal width, so the preview doesn't jump as the text under it changes.
    pane.set_hexpand(true);
    pane.set_vexpand(true);
    let preview_side = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    preview_side.append(&pane);
    let preview_rule = gtk4::Separator::new(gtk4::Orientation::Vertical);
    preview_side.append(&preview_rule);
    let body = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    body.set_homogeneous(true);
    body.append(&preview_side);
    toasts.set_child(Some(&page));
    body.append(&toasts);

    {
        let l = look.borrow();
        face_row.set_selected(Face::ALL.iter().position(|f| *f == l.face).unwrap_or(0) as u32);
        size_row.set_value(l.size);
        spacing_row.set_value(l.line_spacing);
        justify_row.set_active(l.justify);
        margin_row.set_value(l.margin_mm);
        fit_row.set_selected(Fit::ALL.iter().position(|f| *f == l.fit).unwrap_or(0) as u32);
        let paper = match (l.paper.as_str(), doc_paper) {
            (crate::look::DOCUMENT_PAPER, Some(_)) => crate::look::DOCUMENT_PAPER.to_string(),
            _ => l.paper_size().name().to_string(),
        };
        paper_row.set_selected(papers.iter().position(|n| *n == paper).unwrap_or(0) as u32);
        orientation_row.set_selected(
            Orientation::ALL
                .iter()
                .position(|o| *o == l.orientation)
                .unwrap_or(0) as u32,
        );
        layout_row.set_selected(0);
        sides_row.set_selected(Sides::ALL.iter().position(|s| *s == l.sides).unwrap_or(0) as u32);
        mono_row.set_active(l.mono);
        header_row.set_active(l.header);
        numbers_row.set_active(l.page_numbers);
        cite_row.set_active(l.cite);
        stamp_row.set_active(l.stamp);
        marks_row.set_active(l.marks);
        lighten_scale.set_value(l.lighten * 100.0);
        edges_row.set_active(l.clear_edges);
        lighten_row.set_enable_expansion(l.lighten_on == Some(true));
        lighten_row.set_expanded(l.lighten_on == Some(true));
    }

    let scopes = Rc::new(scopes);
    let scope_of = {
        let scopes = scopes.clone();
        let scope_row = scope_row.clone();
        move || scopes[(scope_row.selected() as usize).min(scopes.len() - 1)]
    };
    let chapter_state = Rc::new(RefCell::new(ChapterState::Idle));
    let source: Rc<dyn Fn(Scope) -> Option<Rc<Pages>>> = {
        let chapter_state = chapter_state.clone();
        let doc_pages = doc_pages.clone();
        Rc::new(move |scope| match scope {
            Scope::Chapter => match &*chapter_state.borrow() {
                ChapterState::Ready(p) => Some(p.clone()),
                _ => None,
            },
            s if s.prints_pages() => doc_pages.clone(),
            _ => None,
        })
    };
    let chosen = {
        let source = source.clone();
        let range_row = range_row.clone();
        let scope_of = scope_of.clone();
        Rc::new(move || -> Result<Vec<u32>, String> {
            let scope = scope_of();
            match source(scope) {
                Some(p) => pages_for(scope, &p, &range_row.text()),
                None => Ok(Vec::new()),
            }
        })
    };
    let text_body = {
        let request = request.clone();
        Rc::new(move |scope: Scope, look: &Look| -> Option<TextBody> {
            match scope {
                Scope::Selection => request.selection.as_ref().map(|s| TextBody {
                    text: unwrap_lines(&s.text),
                    markup: false,
                    head: request.title.clone(),
                    locator: s.locator.clone(),
                }),
                Scope::Notes => Some(TextBody {
                    text: crate::notes::markup(&request.title, &request.notes, look.mono),
                    markup: true,
                    head: format!("{} · notes", request.title),
                    locator: None,
                }),
                _ => None,
            }
        })
    };

    // What the controls say now; saved only when something is printed.
    let collect = {
        let look = look.clone();
        let face_row = face_row.clone();
        let size_row = size_row.clone();
        let spacing_row = spacing_row.clone();
        let justify_row = justify_row.clone();
        let margin_row = margin_row.clone();
        let fit_row = fit_row.clone();
        let paper_row = paper_row.clone();
        let orientation_row = orientation_row.clone();
        let layout_row = layout_row.clone();
        let sides_row = sides_row.clone();
        let mono_row = mono_row.clone();
        let header_row = header_row.clone();
        let numbers_row = numbers_row.clone();
        let cite_row = cite_row.clone();
        let stamp_row = stamp_row.clone();
        let marks_row = marks_row.clone();
        let lighten_scale = lighten_scale.clone();
        let lighten_row = lighten_row.clone();
        let edges_row = edges_row.clone();
        let colour_rows = colour_rows.clone();
        let papers = papers.clone();
        let scope_of = scope_of.clone();
        let textures = request.textures;
        Rc::new(move || {
            let mut l = look.borrow_mut();
            l.face = Face::ALL[(face_row.selected() as usize).min(Face::ALL.len() - 1)];
            l.size = size_row.value();
            l.line_spacing = spacing_row.value();
            l.justify = justify_row.is_active();
            l.margin_mm = margin_row.value();
            l.fit = Fit::ALL[(fit_row.selected() as usize).min(Fit::ALL.len() - 1)];
            l.paper = papers
                .get(paper_row.selected() as usize)
                .cloned()
                .unwrap_or_default();
            l.orientation = Orientation::ALL
                [(orientation_row.selected() as usize).min(Orientation::ALL.len() - 1)];
            l.layout = if scope_of().prints_pages() {
                Layout::ALL[(layout_row.selected() as usize).min(Layout::ALL.len() - 1)]
            } else {
                Layout::One
            };
            l.sides = Sides::ALL[(sides_row.selected() as usize).min(Sides::ALL.len() - 1)];
            l.mono = mono_row.is_active();
            l.header = header_row.is_active();
            l.page_numbers = numbers_row.is_active();
            l.cite = cite_row.is_active();
            l.stamp = stamp_row.is_active();
            l.marks = marks_row.is_active();
            l.lighten_on = Some(lighten_row.enables_expansion());
            l.lighten = lighten_scale.value() / 100.0;
            l.clear_edges = edges_row.is_active();
            l.textures = textures;
            l.doc_paper = doc_paper;
            l.recolour = colour_rows.settings();
            let clamped = l.clone().clamped();
            *l = clamped.clone();
            clamped
        })
    };

    // The sheet preview: which sheet of the job is shown, its pages rendered once each off the
    // GTK thread, whether the reader is looking at the pages untouched, and how the sheet shown
    // was laid out (turned, and each slot's page and the part of it shown), for picking a colour.
    type Key = (PathBuf, u32);
    let sheet_index = Rc::new(Cell::new(0usize));
    let images: Rc<RefCell<std::collections::HashMap<Key, PageImage>>> = Rc::default();
    let failed: Rc<RefCell<std::collections::HashSet<Key>>> = Rc::default();
    let pending: Rc<RefCell<std::collections::HashSet<Key>>> = Rc::default();
    let held = Rc::new(Cell::new(false));
    type Laid = (bool, Vec<Option<(u32, [f64; 4])>>);
    let laid_out: Rc<RefCell<Laid>> = Rc::new(RefCell::new((false, Vec::new())));
    // The pages on the sheet shown, slot by slot, its index and how many sheets there are.
    let sheet_pages = {
        let chosen = chosen.clone();
        let sheet_index = sheet_index.clone();
        Rc::new(
            move |look: &Look| -> Option<(Vec<Option<u32>>, usize, usize)> {
                let pages = chosen().ok()?;
                let sheets = impose(look.layout, pages.len());
                let index = sheet_index.get().min(sheets.len().checked_sub(1)?);
                Some((
                    sheets[index].iter().map(|s| s.map(|i| pages[i])).collect(),
                    index,
                    sheets.len(),
                ))
            },
        )
    };
    let paint: Rc<dyn Fn()> = {
        let request = request.clone();
        let scope_of = scope_of.clone();
        let source = source.clone();
        let text_body = text_body.clone();
        let sheet_pages = sheet_pages.clone();
        let collect = collect.clone();
        let sheet_index = sheet_index.clone();
        let images = images.clone();
        let failed = failed.clone();
        let held = held.clone();
        let original = original.clone();
        let laid_out = laid_out.clone();
        let chapter_state = chapter_state.clone();
        let sheet_picture = sheet_picture.clone();
        let sheet_frame = sheet_frame.clone();
        let sheet_label = sheet_label.clone();
        let paper_label = paper_label.clone();
        let sheet_hint = sheet_hint.clone();
        let prev_sheet = prev_sheet.clone();
        let next_sheet = next_sheet.clone();
        let lighten_row = lighten_row.clone();
        let colour_rows = colour_rows.clone();
        let show_removed = show_removed.clone();
        let view_buttons = view_buttons.clone();
        Rc::new(move || {
            let scope = scope_of();
            let look = collect();
            let mut index = sheet_index.get();
            let mut sheets = 0;
            let mut hint = String::new();
            let mut can_compare = false;
            let mut turned = None;
            show_removed.set_sensitive(false);
            view_buttons.set_visible(scope.prints_pages());
            if let (Scope::Drawn, Some(drawn)) = (scope, &request.drawn) {
                let landscape = drawn_landscape(&look, drawn);
                turned = Some(landscape);
                let texture = preview_sheet(&look, landscape, |cr, _, size| {
                    sheets = drawn_sheets(&look, drawn, size);
                    index = index.min(sheets - 1);
                    draw_drawn(cr, &look, drawn, size, index);
                });
                sheet_picture.set_paintable(texture.as_ref());
                sheet_picture.set_opacity(1.0);
                sheet_label.set_text(&match sheets {
                    0 | 1 => "One sheet".to_string(),
                    n => format!("Sheet {} of {n}", index + 1),
                });
            } else if let Some(body) = text_body(scope, &look) {
                let landscape = look.orientation.landscape(Layout::One, None);
                turned = Some(landscape);
                let texture = preview_sheet(&look, landscape, |cr, layouts, size| {
                    let area = Frame::of(&look).body(size);
                    let set = body.typeset(layouts(), &look, area);
                    sheets = set.pages.len();
                    index = index.min(sheets.saturating_sub(1));
                    draw_text_sheet(
                        cr,
                        layouts,
                        size,
                        &set,
                        index,
                        &body.head,
                        body.locator.as_deref(),
                        &look,
                    );
                });
                sheet_picture.set_paintable(texture.as_ref());
                sheet_picture.set_opacity(1.0);
                sheet_label.set_text(&match sheets {
                    0 | 1 => "One sheet".to_string(),
                    n => format!("Sheet {} of {n}", index + 1),
                });
            } else if let Some(p) = source(scope) {
                let Some((slots, at, count)) = sheet_pages(&look) else {
                    sheet_picture.set_paintable(None::<&gdk::Paintable>);
                    sheet_label.set_text("Nothing to show");
                    paper_label.set_text("");
                    sheet_hint.set_text("\u{a0}");
                    original.set_sensitive(false);
                    show_removed.set_sensitive(false);
                    prev_sheet.set_sensitive(false);
                    next_sheet.set_sensitive(false);
                    return;
                };
                (index, sheets) = (at, count);
                let names: Vec<String> = slots
                    .iter()
                    .flatten()
                    .map(|&t| crate::labels::name(&p.labels, t))
                    .collect();
                sheet_label.set_text(&sheet_caption(look.layout, index, sheets, &names));
                let key = |t: u32| (p.path.clone(), t);
                let images = images.borrow();
                let failed = failed.borrow();
                let ready = slots
                    .iter()
                    .flatten()
                    .all(|&t| images.contains_key(&key(t)) || failed.contains(&key(t)));
                let first = slots.iter().flatten().find_map(|&t| images.get(&key(t)));
                if let (true, Some(first)) = (ready, first) {
                    let untouched = held.get() || original.is_active();
                    let shown = Look {
                        lighten_on: Some(look.lighten_on == Some(true) && !untouched),
                        recolour: crate::colours::Recolour {
                            on: look.recolour.on && !untouched,
                            ..look.recolour.clone()
                        },
                        mono: look.mono && !untouched,
                        ..look.clone()
                    };
                    colour_rows.set_found(first.found.clone());
                    let landscape = look.orientation.landscape(look.layout, Some(first.pt));
                    turned = Some(landscape);
                    let mut drawn = Vec::new();
                    let mut crops = Vec::new();
                    let mut counted = false;
                    for slot in &slots {
                        let Some((t, image)) =
                            slot.and_then(|t| images.get(&key(t)).map(|i| (t, i)))
                        else {
                            drawn.push(None);
                            crops.push(None);
                            continue;
                        };
                        let mut rgba = image.rgba.clone();
                        let removed = prepare_pixels(&mut rgba, image.width as usize, &shown);
                        let crop = if untouched {
                            // The same sheet, so the eye can compare like with like.
                            let mut cleaned = image.rgba.clone();
                            let _ = prepare_pixels(&mut cleaned, image.width as usize, &look);
                            crate::sheet::crop_for(&look, &cleaned, image.width as usize)
                        } else {
                            crate::sheet::crop_for(&look, &rgba, image.width as usize)
                        };
                        if let Some(removed) = &removed {
                            if !counted {
                                colour_rows.set_coverage(&removed.counts, removed.amount.len());
                                counted = true;
                            }
                            if show_removed.is_active() {
                                crate::colours::mark_removed(
                                    &mut rgba,
                                    image.width as usize,
                                    removed,
                                );
                            }
                        }
                        crops.push(Some((t, crop)));
                        drawn.push(
                            page_surface(rgba, image.width, image.height)
                                .map(|s| (s, image.pt, crop, t)),
                        );
                    }
                    *laid_out.borrow_mut() = (landscape, crops);
                    let placed: Vec<Option<Placed>> = drawn
                        .iter()
                        .map(|d| {
                            d.as_ref().map(|(surface, pt, crop, t)| Placed {
                                surface,
                                pt: *pt,
                                crop: *crop,
                                marks: if look.marks && !untouched {
                                    p.marks.iter().filter(|m| m.page == *t).collect()
                                } else {
                                    Vec::new()
                                },
                                stamp: look.stamp.then(|| crate::labels::name(&p.labels, *t)),
                            })
                        })
                        .collect();
                    let grid = look.layout.grid(landscape);
                    let texture = preview_sheet(&look, landscape, |cr, layouts, size| {
                        draw_pages_sheet(cr, layouts, size, &shown, grid, &placed)
                    });
                    sheet_picture.set_paintable(texture.as_ref());
                    sheet_picture.set_opacity(1.0);
                    let grey =
                        crate::pages::looks_grey(first.paper) && colour_rows.background().is_none();
                    lighten_row.set_subtitle(if grey && look.lighten_on != Some(true) {
                        "This page would print grey. Lightening saves ink and makes it \
                         easier to read."
                    } else {
                        LIGHTEN_ABOUT
                    });
                    let page_marks = slots
                        .iter()
                        .flatten()
                        .any(|&t| p.marks.iter().any(|m| m.page == t));
                    let recoloured = look.recolour.active();
                    show_removed.set_sensitive(recoloured);
                    if !recoloured {
                        show_removed.set_active(false);
                    }
                    can_compare = recoloured
                        || look.mono
                        || look.lighten_on == Some(true)
                        || (look.marks && page_marks);
                    hint = if colour_rows.picking() {
                        "Click a colour on the sheet to print it as white".to_string()
                    } else {
                        match look.recolour.colours.len() {
                            _ if !recoloured => String::new(),
                            1 => "One colour prints as white".to_string(),
                            n => format!("{n} colours print as white"),
                        }
                    };
                } else if ready {
                    sheet_picture.set_paintable(None::<&gdk::Paintable>);
                    hint = "This page could not be shown".to_string();
                }
            } else if scope == Scope::Chapter {
                sheet_picture.set_paintable(None::<&gdk::Paintable>);
                sheet_label.set_text(match &*chapter_state.borrow() {
                    ChapterState::Failed => "Nothing to show",
                    _ => "Setting out the chapter…",
                });
            }
            if let Some(landscape) = turned {
                let ((w, h), _) = sheet(&look, landscape);
                sheet_frame.set_ratio((w / h) as f32);
                let per = look.layout.slots();
                paper_label.set_text(&format!(
                    "{} · {}{}",
                    look.paper_size().display_name(),
                    if landscape { "landscape" } else { "portrait" },
                    if per > 1 && scope.prints_pages() {
                        format!(" · {per} pages a side")
                    } else {
                        String::new()
                    }
                ));
            }
            sheet_picture.set_alternative_text(Some(&format!("Preview of {}", sheet_label.text())));
            // Greyed out rather than hidden, like the hint's blank line below: the sheet keeps
            // its size as they come and go.
            original.set_sensitive(can_compare);
            if !can_compare {
                original.set_active(false);
            }

            sheet_index.set(index);
            sheet_hint.set_text(if hint.is_empty() { "\u{a0}" } else { &hint });
            prev_sheet.set_sensitive(index > 0);
            next_sheet.set_sensitive(index + 1 < sheets);
        })
    };
    let redraw: Rc<dyn Fn()> = {
        let scope_of = scope_of.clone();
        let source = source.clone();
        let sheet_pages = sheet_pages.clone();
        let collect = collect.clone();
        let images = images.clone();
        let failed = failed.clone();
        let pending = pending.clone();
        let paint = paint.clone();
        let spinner = spinner.clone();
        let sheet_picture = sheet_picture.clone();
        Rc::new(move || {
            paint();
            let busy = |on: bool| {
                spinner.set_visible(on);
                if on {
                    spinner.start();
                    sheet_picture.set_opacity(0.35);
                } else {
                    spinner.stop();
                }
            };
            let Some(p) = source(scope_of()) else {
                busy(false);
                return;
            };
            let Some((slots, _, _)) = sheet_pages(&collect()) else {
                busy(false);
                return;
            };
            let missing = |t: &u32| {
                let k = (p.path.clone(), *t);
                !images.borrow().contains_key(&k) && !failed.borrow().contains(&k)
            };
            let waiting: Vec<u32> = slots.iter().flatten().copied().filter(missing).collect();
            if waiting.is_empty() {
                busy(false);
                return;
            }
            busy(true);
            let need: Vec<u32> = waiting
                .into_iter()
                .filter(|t| pending.borrow_mut().insert((p.path.clone(), *t)))
                .collect();
            if need.is_empty() {
                return;
            }
            let path = p.path.clone();
            let renderer = p.source.clone();
            let images = images.clone();
            let failed = failed.clone();
            let pending = pending.clone();
            let paint = paint.clone();
            let spinner = spinner.clone();
            let source = source.clone();
            let scope_of = scope_of.clone();
            let sheet_pages = sheet_pages.clone();
            let collect = collect.clone();
            glib::spawn_future_local(async move {
                let done = gtk4::gio::spawn_blocking(move || {
                    need.into_iter()
                        .map(|t| {
                            let image = renderer.render(t, PREVIEW_PX_PER_PT).map(|r| PageImage {
                                found: crate::colours::suggest(&r.rgba, 3),
                                paper: crate::pages::paper_level(&r.rgba),
                                rgba: r.rgba,
                                width: r.width,
                                height: r.height,
                                pt: r.pt,
                            });
                            (t, image)
                        })
                        .collect::<Vec<_>>()
                })
                .await
                .unwrap_or_default();
                {
                    let mut images = images.borrow_mut();
                    if images.len() + done.len() > 24 {
                        images.clear();
                    }
                    for (t, image) in done {
                        let k = (path.clone(), t);
                        pending.borrow_mut().remove(&k);
                        match image {
                            Some(image) => {
                                images.insert(k, image);
                            }
                            None => {
                                failed.borrow_mut().insert(k);
                            }
                        }
                    }
                }
                let shown_ready = source(scope_of()).is_some_and(|p| {
                    sheet_pages(&collect()).is_some_and(|(slots, _, _)| {
                        slots.iter().flatten().all(|&t| {
                            let k = (p.path.clone(), t);
                            images.borrow().contains_key(&k) || failed.borrow().contains(&k)
                        })
                    })
                });
                if shown_ready {
                    spinner.stop();
                    spinner.set_visible(false);
                }
                paint();
            });
        })
    };
    let step_sheet: Rc<dyn Fn(isize)> = {
        let sheet_index = sheet_index.clone();
        let redraw = redraw.clone();
        Rc::new(move |step| {
            sheet_index.set(sheet_index.get().saturating_add_signed(step));
            redraw();
        })
    };
    for (button, step) in [(&prev_sheet, -1isize), (&next_sheet, 1)] {
        let step_sheet = step_sheet.clone();
        button.connect_clicked(move |_| step_sheet(step));
    }
    {
        // A drag gesture, not a click: a click gives up on a press held past the double-click
        // time, and this one is held for as long as the reader looks.
        let press = gtk4::GestureDrag::new();
        let hold = {
            let held = held.clone();
            let paint = paint.clone();
            move |on: bool| {
                if held.replace(on) != on {
                    paint();
                }
            }
        };
        let pick_at = {
            let images = images.clone();
            let collect = collect.clone();
            let colour_rows = colour_rows.clone();
            let sheet_picture = sheet_picture.clone();
            let laid_out = laid_out.clone();
            let source = source.clone();
            let scope_of = scope_of.clone();
            move |x: f64, y: f64| {
                let look = collect();
                let (landscape, crops) = laid_out.borrow().clone();
                let ((paper_w, paper_h), [left, top, aw, ah]) = sheet(&look, landscape);
                let (w, h) = (sheet_picture.width() as f64, sheet_picture.height() as f64);
                if w <= 0.0 || h <= 0.0 {
                    return;
                }
                let at = (x / w * paper_w - left, y / h * paper_h - top);
                let grid = look.layout.grid(landscape);
                let Some((slot, slot_size, local)) =
                    crate::sheet::slot_at((aw, ah), &look, grid, at)
                else {
                    return;
                };
                let Some(Some((page, crop))) = crops.get(slot).copied() else {
                    return;
                };
                let Some(p) = source(scope_of()) else { return };
                let inner = crate::sheet::slot_look(&look, grid.0 * grid.1);
                let colour = images
                    .borrow()
                    .get(&(p.path.clone(), page))
                    .and_then(|image| {
                        let (fx, fy) =
                            crate::sheet::page_at(slot_size, image.pt, &inner, crop, local)?;
                        crate::colours::sample(&image.rgba, image.width, image.height, fx, fy)
                    });
                if let Some(colour) = colour {
                    colour_rows.add(colour);
                }
            }
        };
        let down = hold.clone();
        let picking = colour_rows.clone();
        press.connect_drag_begin(move |_, x, y| {
            if picking.picking() {
                pick_at(x, y);
            } else {
                down(true);
            }
        });
        let up = hold.clone();
        press.connect_drag_end(move |_, _, _| up(false));
        press.connect_cancel(move |_, _| hold(false));
        sheet_picture.add_controller(press);
    }
    {
        let sheet_picture = sheet_picture.clone();
        let repaint = paint.clone();
        colour_rows.pick.connect_toggled(move |pick| {
            sheet_picture.set_cursor_from_name(pick.is_active().then_some("crosshair"));
            repaint();
        });
        let repaint = paint.clone();
        show_removed.connect_toggled(move |_| repaint());
        let repaint = paint.clone();
        original.connect_toggled(move |_| repaint());
        colour_rows.on_change(redraw.clone());
    }

    // Print goes straight to the printer chosen above; the arrow beside it offers the system's
    // own print dialog, for what this window doesn't have.
    let print_menu = gtk4::gio::Menu::new();
    let system_item =
        gtk4::gio::MenuItem::new(Some("Print with the System Dialog…"), Some("print.system"));
    system_item.set_attribute_value("accel", Some(&"<Control><Shift>p".to_variant()));
    print_menu.append_item(&system_item);
    let print_button = adw::SplitButton::new();
    print_button.set_label("Print");
    print_button.add_css_class("suggested-action");
    print_button.set_menu_model(Some(&print_menu));
    print_button.set_dropdown_tooltip("Other ways to print");
    let save_button = gtk4::Button::with_label("Save as PDF…");
    save_button.set_tooltip_text(Some("Save these sheets as a PDF file (Ctrl+S)"));
    let cancel = gtk4::Button::with_label("Cancel");
    // Whether a job is on its way to the printer: the window waits for it, then closes.
    let sending = Rc::new(Cell::new(false));

    let printers: Rc<RefCell<Vec<gtk4::Printer>>> = Rc::default();
    let looked = Rc::new(Cell::new(false));
    let chosen_printer = {
        let printers = printers.clone();
        let printer_row = printer_row.clone();
        Rc::new(move || {
            printers
                .borrow()
                .get(printer_row.selected() as usize)
                .cloned()
        })
    };
    let printer_label = crate::printers::label;
    let show_printer: Rc<dyn Fn()> = {
        let chosen_printer = chosen_printer.clone();
        let looked = looked.clone();
        let printer_row = printer_row.clone();
        let copies_row = copies_row.clone();
        let sides_row = sides_row.clone();
        let print_button = print_button.clone();
        let sending = sending.clone();
        Rc::new(move || {
            if sending.get() {
                return;
            }
            let found = chosen_printer();
            printer_row.set_sensitive(found.is_some());
            copies_row.set_sensitive(found.is_some());
            sides_row.set_sensitive(found.is_some());
            match &found {
                Some(p) => {
                    printer_row.set_subtitle(&crate::printers::state(p));
                    print_button.set_label("Print");
                    print_button
                        .set_tooltip_text(Some(&format!("Print on {} (Ctrl+P)", printer_label(p))));
                }
                None if looked.get() => {
                    printer_row.set_subtitle(
                        "No printers found. Print opens the system's print dialog instead.",
                    );
                    print_button.set_label("Print…");
                    print_button.set_tooltip_text(Some(
                        "Choose a printer in the system's print dialog (Ctrl+P)",
                    ));
                }
                None => {
                    printer_row.set_subtitle("Looking for printers…");
                    print_button.set_label("Print…");
                    print_button.set_tooltip_text(Some(
                        "Choose a printer in the system's print dialog (Ctrl+P)",
                    ));
                }
            }
        })
    };
    {
        // The printer last used is chosen as it turns up, else the system's default; never over
        // one the reader picked.
        let rank = Rc::new(Cell::new(0u8));
        let picked = Rc::new(Cell::new(false));
        let setting = Rc::new(Cell::new(false));
        {
            let picked = picked.clone();
            let setting = setting.clone();
            let show_printer = show_printer.clone();
            printer_row.connect_selected_notify(move |_| {
                if !setting.get() {
                    picked.set(true);
                }
                show_printer();
            });
        }
        let remembered = look.borrow().printer.clone();
        let printers = printers.clone();
        let printer_names = printer_names.clone();
        let printer_row = printer_row.clone();
        let looked = looked.clone();
        let show = show_printer.clone();
        crate::printers::find(Rc::new(move |found| match found {
            crate::printers::Found::Printer(p) => {
                if p.is_virtual() || printers.borrow().iter().any(|q| q.name() == p.name()) {
                    return;
                }
                printers.borrow_mut().push(p.clone());
                let index = printers.borrow().len() as u32 - 1;
                setting.set(true);
                printer_names.append(&printer_label(p));
                let this = if p.name() == remembered.as_str() {
                    2
                } else {
                    u8::from(p.is_default())
                };
                if !picked.get() && (index == 0 || this > rank.get()) {
                    rank.set(this);
                    printer_row.set_selected(index);
                }
                setting.set(false);
                show();
            }
            crate::printers::Found::Done => {
                looked.set(true);
                show();
            }
        }));
    }
    {
        let looked = looked.clone();
        let show_printer = show_printer.clone();
        glib::timeout_add_seconds_local_once(LOOKING_SECONDS, move || {
            looked.set(true);
            show_printer();
        });
    }

    type Hook = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
    let after_chapter: Hook = Rc::default();
    let start_chapter = {
        let request = request.clone();
        let chapter_state = chapter_state.clone();
        let collect = collect.clone();
        let after_chapter = after_chapter.clone();
        move || {
            let Some(chapter) = &request.chapter else {
                return;
            };
            if !matches!(*chapter_state.borrow(), ChapterState::Idle) {
                return;
            }
            *chapter_state.borrow_mut() = ChapterState::Making;
            let setup = gtk4::PageSetup::new();
            setup.set_paper_size_and_default_margins(&collect().paper_size());
            let state = chapter_state.clone();
            let after = after_chapter.clone();
            (chapter.make)(
                &setup,
                Box::new(move |pages: Option<Pages>| {
                    let ready = pages.and_then(|p| {
                        if p.count == 0 {
                            let _ = std::fs::remove_file(&p.path);
                            return None;
                        }
                        Some(Rc::new(p))
                    });
                    *state.borrow_mut() = match ready {
                        Some(p) => ChapterState::Ready(p),
                        None => ChapterState::Failed,
                    };
                    let after = after.borrow().clone();
                    if let Some(after) = after {
                        after();
                    }
                }),
            );
        }
    };
    {
        let chapter_state = chapter_state.clone();
        dialog.connect_close_request(move |_| {
            if let ChapterState::Ready(p) = &*chapter_state.borrow() {
                let _ = std::fs::remove_file(&p.path);
            }
            glib::Propagation::Proceed
        });
    }

    let update_summary = {
        let request = request.clone();
        let summary_row = summary_row.clone();
        let summary_icon = summary_icon.clone();
        let range_row = range_row.clone();
        let marks_row = marks_row.clone();
        let scope_of = scope_of.clone();
        let source = source.clone();
        let chosen = chosen.clone();
        let chapter_state = chapter_state.clone();
        let print_button = print_button.clone();
        let save_button = save_button.clone();
        let sending = sending.clone();
        Rc::new(move || {
            let scope = scope_of();
            let (title, subtitle, status) = match (scope, source(scope)) {
                (Scope::Selection, _) => (
                    "The selected text".to_string(),
                    Some("Set afresh in the typeface below, as paragraphs".to_string()),
                    Status::Ok,
                ),
                (Scope::Drawn, _) => (
                    request
                        .drawn
                        .as_ref()
                        .map(|d| d.label.clone())
                        .unwrap_or_default(),
                    request.drawn.as_ref().map(|d| d.about.clone()),
                    Status::Ok,
                ),
                (Scope::Notes, _) => (
                    match request.notes.len() {
                        1 => "Your note on this document".to_string(),
                        n => format!("Your {n} notes on this document"),
                    },
                    Some(
                        "What you marked, with your comments and tags, under the page each is \
                         on"
                        .to_string(),
                    ),
                    Status::Ok,
                ),
                (Scope::Chapter, None) => match &*chapter_state.borrow() {
                    ChapterState::Failed => (
                        "This chapter could not be set out for printing".to_string(),
                        Some("Print opens the reader's own print dialog for it.".to_string()),
                        Status::Wrong,
                    ),
                    _ => (
                        "Setting out this chapter as pages…".to_string(),
                        None,
                        Status::Waiting,
                    ),
                },
                (Scope::Chapter, Some(p)) => (
                    match p.count {
                        1 => "This chapter, on one page".to_string(),
                        n => format!("This chapter, on {n} pages"),
                    },
                    Some("As the reader shows it, on the paper chosen below".to_string()),
                    Status::Ok,
                ),
                (_, Some(p)) => match chosen() {
                    Ok(pages) => {
                        let wanted: std::collections::HashSet<u32> =
                            pages.iter().copied().collect();
                        let marked = p.marks.iter().filter(|m| wanted.contains(&m.page)).count();
                        marks_row.set_subtitle(&match marked {
                            0 => "None on these pages".to_string(),
                            1 => "One on these pages".to_string(),
                            n => format!("{n} on these pages"),
                        });
                        let (head, note) = crate::pages::summarize(&p.labels, &pages);
                        (head, note, Status::Ok)
                    }
                    Err(why) => {
                        let hint = if printed {
                            "Use the numbers printed on the pages, like 12-30 or iv. For a page \
                             of the file itself, put it in brackets: (14)."
                                .to_string()
                        } else {
                            format!("The document has pages 1 to {}.", p.count)
                        };
                        (why, Some(hint), Status::Wrong)
                    }
                },
                _ => (String::new(), None, Status::Ok),
            };
            summary_row.set_title(&title);
            summary_row.set_subtitle(subtitle.as_deref().unwrap_or(""));
            summary_icon.set_icon_name(Some(match status {
                Status::Ok => "document-print-symbolic",
                Status::Waiting => "content-loading-symbolic",
                Status::Wrong => "dialog-warning-symbolic",
            }));
            let range_wrong = status == Status::Wrong && scope == Scope::Range;
            if range_wrong {
                range_row.add_css_class("error");
                summary_row.add_css_class("error");
                range_row.upcast_ref::<gtk4::Widget>().update_state(&[
                    gtk4::accessible::State::Invalid(gtk4::AccessibleInvalidState::True),
                ]);
            } else {
                range_row.remove_css_class("error");
                summary_row.remove_css_class("error");
                range_row
                    .upcast_ref::<gtk4::Widget>()
                    .reset_state(gtk4::AccessibleState::Invalid);
            }
            let chapter_fallback = scope == Scope::Chapter && status == Status::Wrong;
            if !sending.get() {
                print_button.set_sensitive(status == Status::Ok || chapter_fallback);
                save_button.set_sensitive(status == Status::Ok);
            }
        })
    };
    let sync: Rc<dyn Fn()> = {
        let update_summary = update_summary.clone();
        let redraw = redraw.clone();
        let sheet_index = sheet_index.clone();
        let stamp_row = stamp_row.clone();
        let marks_row = marks_row.clone();
        let scan_group = scan_group.clone();
        let range_row = range_row.clone();
        let text_group = text_group.clone();
        let extras_group = extras_group.clone();
        let fit_row = fit_row.clone();
        let layout_row = layout_row.clone();
        let header_row = header_row.clone();
        let numbers_row = numbers_row.clone();
        let cite_row = cite_row.clone();
        let scope_of = scope_of.clone();
        let colour_rows = colour_rows.clone();
        Rc::new(move || {
            let scope = scope_of();
            let text = scope.sets_text();
            let pages = scope.prints_pages();
            range_row.set_visible(scope == Scope::Range);
            text_group.set_visible(text);
            extras_group.set_visible(text || pages);
            fit_row.set_visible(pages);
            layout_row.set_visible(pages);
            header_row.set_visible(text);
            numbers_row.set_visible(text);
            cite_row.set_visible(scope == Scope::Selection);
            stamp_row.set_visible(pages);
            marks_row.set_visible(pages && scope != Scope::Chapter && has_marks);
            scan_group.set_visible(pages);
            if !pages {
                colour_rows.pick.set_active(false);
            }
            if scope == Scope::Chapter {
                start_chapter();
            }
            update_summary();
            sheet_index.set(0);
            redraw();
        })
    };
    *after_chapter.borrow_mut() = Some(sync.clone());
    sync();
    range_row.connect_changed({
        let sync = sync.clone();
        move |_| sync()
    });
    scope_row.connect_selected_notify({
        let sync = sync.clone();
        let range_row = range_row.clone();
        let scope_of = scope_of.clone();
        move |_| {
            sync();
            if scope_of() == Scope::Range {
                range_row.grab_focus();
            }
        }
    });
    {
        for combo in [&face_row, &fit_row, &paper_row, &orientation_row] {
            let r = redraw.clone();
            combo.connect_selected_notify(move |_| r());
        }
        let r = redraw.clone();
        let sheet_index = sheet_index.clone();
        let sides_row = sides_row.clone();
        layout_row.connect_selected_notify(move |row| {
            let booklet = Layout::ALL.get(row.selected() as usize) == Some(&Layout::Booklet);
            row.set_subtitle(if booklet { BOOKLET_ABOUT } else { "" });
            if booklet {
                sides_row.set_selected(
                    Sides::ALL
                        .iter()
                        .position(|s| *s == Sides::Short)
                        .unwrap_or(0) as u32,
                );
            }
            sheet_index.set(0);
            r();
        });
        for spin in [&size_row, &spacing_row, &margin_row] {
            let r = redraw.clone();
            spin.connect_value_notify(move |_| r());
        }
        for switch in [
            &justify_row,
            &header_row,
            &numbers_row,
            &cite_row,
            &stamp_row,
            &marks_row,
            &edges_row,
            &mono_row,
        ] {
            let r = redraw.clone();
            switch.connect_active_notify(move |_| r());
        }
        let r = redraw.clone();
        lighten_row.connect_enable_expansion_notify(move |_| r());
        let r = redraw.clone();
        lighten_scale.connect_value_changed(move |_| r());
    }

    {
        let presets = request.presets.clone();
        let (layout_row, sides_row, mono_row) =
            (layout_row.clone(), sides_row.clone(), mono_row.clone());
        preset_row.connect_selected_notify(move |row| {
            let Some(p) = (row.selected() as usize)
                .checked_sub(1)
                .and_then(|i| presets.get(i))
            else {
                return;
            };
            layout_row
                .set_selected(Layout::ALL.iter().position(|l| *l == p.layout).unwrap_or(0) as u32);
            sides_row
                .set_selected(Sides::ALL.iter().position(|s| *s == p.sides).unwrap_or(0) as u32);
            mono_row.set_active(p.mono);
        });
    }

    let saved_to = {
        let toasts = toasts.clone();
        let cancel = cancel.clone();
        let dialog = dialog.clone();
        move |path: PathBuf| -> Done {
            let toasts = toasts.clone();
            let cancel = cancel.clone();
            let dialog = dialog.clone();
            Box::new(move |result| {
                if result != gtk4::PrintOperationResult::Apply {
                    return;
                }
                cancel.set_label("Close");
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let toast = adw::Toast::new(&format!("Saved “{name}”"));
                toast.set_button_label(Some("Open"));
                let file = gtk4::gio::File::for_path(&path);
                let dialog = dialog.clone();
                toast.connect_button_clicked(move |_| {
                    gtk4::FileLauncher::new(Some(&file)).launch(
                        Some(&dialog),
                        gtk4::gio::Cancellable::NONE,
                        |_| {},
                    );
                });
                toasts.add_toast(toast);
            })
        }
    };
    let busy: Rc<dyn Fn(bool)> = {
        let sending = sending.clone();
        let cancel = cancel.clone();
        let print_button = print_button.clone();
        let save_button = save_button.clone();
        let update_summary = update_summary.clone();
        let show_printer = show_printer.clone();
        Rc::new(move |on| {
            sending.set(on);
            cancel.set_sensitive(!on);
            if on {
                print_button.set_label("Printing…");
                print_button.set_sensitive(false);
                save_button.set_sensitive(false);
            } else {
                show_printer();
                update_summary();
            }
        })
    };
    let go = {
        let dialog = dialog.clone();
        let parent = parent.clone();
        let request = request.clone();
        let doc_pages = doc_pages.clone();
        let chosen = chosen.clone();
        let source = source.clone();
        let text_body = text_body.clone();
        let scope_of = scope_of.clone();
        let chosen_printer = chosen_printer.clone();
        let copies_row = copies_row.clone();
        let busy = busy.clone();
        let sending = sending.clone();
        Rc::new(move |how: How| {
            if sending.get() {
                return;
            }
            let mut look = collect();
            if look.layout == Layout::Booklet {
                look.sides = Sides::Short;
            }
            let scope = scope_of();
            if scope == Scope::Chapter && source(scope).is_none() {
                if let (false, Some(chapter)) =
                    (matches!(how, How::Pdf(_)), request.chapter.as_ref())
                {
                    dialog.close();
                    (chapter.system)(&parent);
                }
                return;
            }
            let job = match (scope, text_body(scope, &look), source(scope)) {
                (Scope::Drawn, _, _) => match &request.drawn {
                    Some(drawn) => Job::Drawn(drawn.clone()),
                    None => return,
                },
                (_, Some(body), _) => Job::Text(body),
                (_, None, Some(source)) => match chosen() {
                    Ok(pages) if !pages.is_empty() => Job::Pages { source, pages },
                    _ => return,
                },
                _ => return,
            };
            let printer = chosen_printer();
            if let Some(p) = &printer {
                look.printer = p.name().to_string();
            }
            look.save(&request.settings_dir);
            if let (true, Some(p)) = (scope.prints_pages() && scope != Scope::Chapter, &doc_pages) {
                crate::colours::remember(&request.settings_dir, &p.path, &look.recolour);
            }
            let title = request.title.as_str();
            match (how, printer) {
                (How::Pdf(path), _) => {
                    let done = saved_to(path.clone());
                    to_file(dialog.upcast_ref(), path, true, title, job, &look, done);
                }
                (How::System, _) | (How::Direct, None) => {
                    dialog.close();
                    run_job(&parent, Target::System, title, job, &look, Box::new(|_| {}));
                }
                (How::Direct, Some(printer)) => {
                    busy(true);
                    let spool = spool_path();
                    let done: Done = {
                        let spool = spool.clone();
                        let busy = busy.clone();
                        let dialog = dialog.clone();
                        let on_sent = request.on_sent.clone();
                        let title = title.to_string();
                        let copies = copies_row.value().round() as u32;
                        let look = look.clone();
                        Box::new(move |result| {
                            if result != gtk4::PrintOperationResult::Apply {
                                let _ = std::fs::remove_file(&spool);
                                busy(false);
                                return;
                            }
                            let name = printer_label(&printer);
                            let spooled = spool.clone();
                            let busy = busy.clone();
                            let dialog = dialog.clone();
                            let on_sent = on_sent.clone();
                            crate::printers::send(
                                &spool,
                                &printer,
                                crate::printers::Sending {
                                    title: &title,
                                    copies,
                                    sides: look.sides,
                                    mono: look.mono,
                                    paper: look.paper_size(),
                                },
                                move |sent| {
                                    let _ = std::fs::remove_file(&spooled);
                                    match sent {
                                        Ok(()) => {
                                            dialog.close();
                                            if let Some(on_sent) = &on_sent {
                                                on_sent(&format!("Sent to {name}"));
                                            }
                                        }
                                        Err(e) => {
                                            busy(false);
                                            gtk4::AlertDialog::builder()
                                                .message(format!("Could not print on {name}"))
                                                .detail(e.message())
                                                .build()
                                                .show(Some(&dialog));
                                        }
                                    }
                                },
                            );
                        })
                    };
                    to_file(dialog.upcast_ref(), spool, false, title, job, &look, done);
                }
            }
        })
    };
    let save_pdf = {
        let dialog = dialog.clone();
        let go = go.clone();
        let title = request.title.clone();
        let save_button = save_button.clone();
        move || {
            if !save_button.is_sensitive() || !save_button.is_visible() {
                return;
            }
            let file_dialog = gtk4::FileDialog::builder()
                .title("Save as PDF")
                .initial_name(format!("{title}.pdf"))
                .build();
            let go = go.clone();
            file_dialog.save(Some(&dialog), gtk4::gio::Cancellable::NONE, move |result| {
                let Some(mut path) = result.ok().and_then(|f| f.path()) else {
                    return;
                };
                if !path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
                {
                    path.as_mut_os_string().push(".pdf");
                }
                go(How::Pdf(path));
            });
        }
    };
    let save_pdf = Rc::new(save_pdf);
    {
        let go = go.clone();
        let print_button = print_button.clone();
        range_row.connect_entry_activated(move |_| {
            if print_button.is_sensitive() {
                go(How::Direct);
            }
        });
    }
    {
        let actions = gtk4::gio::SimpleActionGroup::new();
        let system = gtk4::gio::SimpleAction::new("system", None);
        let go = go.clone();
        system.connect_activate(move |_, _| go(How::System));
        actions.add_action(&system);
        dialog.insert_action_group("print", Some(&actions));
    }

    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    header.set_show_end_title_buttons(false);
    header.set_show_start_title_buttons(false);
    {
        let dialog = dialog.clone();
        cancel.connect_clicked(move |_| dialog.close());
    }
    header.pack_start(&cancel);
    {
        let go = go.clone();
        print_button.connect_clicked(move |_| go(How::Direct));
        let save_pdf = save_pdf.clone();
        save_button.connect_clicked(move |_| save_pdf());
    }
    // pack_end runs right to left: Save as PDF… | Print ▾
    header.pack_end(&print_button);
    header.pack_end(&save_button);
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&body));
    dialog.set_content(Some(&toolbar));

    // In a narrow window the preview sits above the settings.
    if let Ok(narrow) = adw::BreakpointCondition::parse("max-width: 640sp") {
        let breakpoint = adw::Breakpoint::new(narrow);
        let vertical = gtk4::Orientation::Vertical.to_value();
        breakpoint.add_setter(&body, "orientation", Some(&vertical));
        breakpoint.add_setter(&preview_side, "orientation", Some(&vertical));
        breakpoint.add_setter(
            &preview_rule,
            "orientation",
            Some(&gtk4::Orientation::Horizontal.to_value()),
        );
        breakpoint.add_setter(&pane, "width-request", Some(&(-1i32).to_value()));
        dialog.add_breakpoint(breakpoint);
    }

    let keys = gtk4::EventControllerKey::new();
    {
        let dialog = dialog.clone();
        let colour_rows = colour_rows.clone();
        let scope_of = scope_of.clone();
        let print_button = print_button.clone();
        let sending = sending.clone();
        keys.connect_key_pressed(move |_, key, _, state| {
            use gtk4::gdk::{Key, ModifierType};
            if key == Key::Escape {
                if colour_rows.picking() {
                    colour_rows.pick.set_active(false);
                } else if !sending.get() {
                    dialog.close();
                }
                return glib::Propagation::Stop;
            }
            let ctrl = state.contains(ModifierType::CONTROL_MASK);
            let shift = state.contains(ModifierType::SHIFT_MASK);
            match key {
                Key::Page_Up if !ctrl => {
                    step_sheet(-1);
                    return glib::Propagation::Stop;
                }
                Key::Page_Down if !ctrl => {
                    step_sheet(1);
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
            if !ctrl {
                return glib::Propagation::Proceed;
            }
            match key.to_lower() {
                Key::p => {
                    if print_button.is_sensitive() {
                        go(if shift { How::System } else { How::Direct });
                    }
                    return glib::Propagation::Stop;
                }
                Key::s => {
                    save_pdf();
                    return glib::Propagation::Stop;
                }
                _ => {}
            }
            if scope_of().prints_pages() {
                let done = match key.to_lower() {
                    Key::z if shift => Some(colour_rows.redo()),
                    Key::z => Some(colour_rows.undo()),
                    Key::y => Some(colour_rows.redo()),
                    _ => None,
                };
                if done.is_some() {
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
    }
    dialog.add_controller(keys);
    dialog.present();
    scope_row.grab_focus();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Rendered, Section};

    struct NoPages;

    impl PageSource for NoPages {
        fn render(&self, _: u32, _: f64) -> Option<Rendered> {
            None
        }
    }

    fn pages() -> Pages {
        Pages {
            path: PathBuf::new(),
            source: std::sync::Arc::new(NoPages),
            current: 5,
            count: 8,
            labels: ["i", "ii", "iii", "1", "2", "3", "4", "5"]
                .iter()
                .map(|s| Some(s.to_string()))
                .collect(),
            sections: vec![Section {
                title: "Chapter One".into(),
                first: 4,
                last: 6,
            }],
            marks: Vec::new(),
            paper: None,
        }
    }

    #[test]
    fn each_scope_prints_its_pages() {
        let p = pages();
        assert_eq!(pages_for(Scope::Current, &p, ""), Ok(vec![5]));
        assert_eq!(pages_for(Scope::Section(0), &p, ""), Ok(vec![4, 5, 6]));
        assert_eq!(pages_for(Scope::Range, &p, "2-3"), Ok(vec![5, 6]));
        assert_eq!(pages_for(Scope::Range, &p, "(2)-(3)"), Ok(vec![2, 3]));
        assert_eq!(
            pages_for(Scope::All, &p, "nonsense").map(|v| v.len()),
            Ok(8)
        );
        assert!(pages_for(Scope::Range, &p, "9").is_err());
    }

    #[test]
    fn long_section_titles_are_shortened_in_the_menu() {
        let mut p = pages();
        p.sections[0].title = "A very long chapter title that goes on and on".into();
        let label = Scope::Section(0).label(Some(&p), 0, None);
        assert!(label.starts_with("Section: A very long"));
        assert!(label.ends_with('…'));
    }

    #[test]
    fn a_sheet_says_which_pages_it_holds() {
        let names = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(sheet_caption(Layout::One, 0, 1, &names(&["iv"])), "Page iv");
        assert_eq!(
            sheet_caption(Layout::Two, 1, 3, &names(&["3", "4"])),
            "Sheet 2 of 3 · pages 3, 4"
        );
        assert_eq!(
            sheet_caption(Layout::Booklet, 0, 4, &names(&["1"])),
            "Side 1 of 4 · page 1"
        );
        assert_eq!(
            sheet_caption(Layout::Booklet, 0, 2, &[]),
            "Side 1 of 2 · blank"
        );
    }
}
