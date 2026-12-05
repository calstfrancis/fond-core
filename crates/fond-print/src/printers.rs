//! The printers this computer can print to, found while the print window is open, and a finished
//! job sent straight to one of them: no second dialog. GTK's own print dialog stays one click
//! away for what this one doesn't offer.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use gtk4::glib;
use gtk4::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Sides {
    #[default]
    One,
    /// Turned like a book's pages.
    Long,
    /// Turned like a wall calendar's; what a booklet needs.
    Short,
}

impl Sides {
    pub const ALL: [Sides; 3] = [Sides::One, Sides::Long, Sides::Short];

    pub fn label(self) -> &'static str {
        match self {
            Sides::One => "One-sided",
            Sides::Long => "Two-sided, long edge",
            Sides::Short => "Two-sided, short edge",
        }
    }

    /// The IPP `sides` value CUPS takes.
    fn ipp(self) -> &'static str {
        match self {
            Sides::One => "one-sided",
            Sides::Long => "two-sided-long-edge",
            Sides::Short => "two-sided-short-edge",
        }
    }

    pub fn duplex(self) -> gtk4::PrintDuplex {
        match self {
            Sides::One => gtk4::PrintDuplex::Simplex,
            Sides::Long => gtk4::PrintDuplex::Horizontal,
            Sides::Short => gtk4::PrintDuplex::Vertical,
        }
    }
}

pub enum Found<'a> {
    Printer(&'a gtk4::Printer),
    /// Every print system has answered.
    Done,
}

type Watcher = Rc<dyn Fn(Found)>;

thread_local! {
    static WATCHERS: RefCell<HashMap<u64, Watcher>> = RefCell::new(HashMap::new());
}

static NEXT: AtomicU64 = AtomicU64::new(0);

/// Calls `on` with each printer as it is found, then once with `Found::Done`. GTK wants a
/// callback it could call from any thread; it calls it on this one, where `on` waits.
pub fn find(on: Watcher) {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    WATCHERS.with(|w| w.borrow_mut().insert(id, on));
    struct End(u64);
    impl Drop for End {
        fn drop(&mut self) {
            let id = self.0;
            if let Some(on) = WATCHERS
                .try_with(|w| w.borrow_mut().remove(&id))
                .ok()
                .flatten()
            {
                on(Found::Done);
            }
        }
    }
    let end = End(id);
    gtk4::enumerate_printers(
        move |printer| {
            let _ = &end;
            if let Some(on) = WATCHERS.with(|w| w.borrow().get(&id).cloned()) {
                on(Found::Printer(printer));
            }
            false
        },
        false,
    );
}

/// A printer's name as people know it. GTK's bindings take its description and location to be
/// always set; a print system may leave either out.
pub fn label(printer: &gtk4::Printer) -> String {
    use gtk4::glib::translate::{from_glib_none, ToGlibPtr};
    // SAFETY: the printer outlives the call, and a NULL description becomes None.
    let description: Option<glib::GString> = unsafe {
        from_glib_none(gtk4::ffi::gtk_printer_get_description(
            printer.to_glib_none().0,
        ))
    };
    match description.filter(|d| !d.trim().is_empty()) {
        Some(d) => d.to_string(),
        None => printer.name().replace('_', " "),
    }
}

fn text(printer: &gtk4::Printer, property: &str) -> String {
    printer
        .property::<Option<String>>(property)
        .unwrap_or_default()
}

/// What a printer is doing, for the line under its name.
pub fn state(printer: &gtk4::Printer) -> String {
    let message = text(printer, "state-message");
    let location = text(printer, "location");
    let status = if printer.is_paused() {
        "Paused".to_string()
    } else if !printer.is_accepting_jobs() {
        "Not taking jobs".to_string()
    } else if !message.is_empty() {
        message.to_string()
    } else {
        match printer.job_count() {
            0 => "Ready".to_string(),
            1 => "One job waiting".to_string(),
            n => format!("{n} jobs waiting"),
        }
    };
    if location.is_empty() {
        status
    } else {
        format!("{status} · {location}")
    }
}

/// How a job goes to the printer.
pub struct Sending<'a> {
    pub title: &'a str,
    pub copies: u32,
    pub sides: Sides,
    pub mono: bool,
    pub paper: gtk4::PaperSize,
}

/// Send the PDF at `file` to `printer`; `done` hears whether the print system took it. Sheets
/// turned landscape in the PDF are turned to fit the paper by the print system.
pub fn send(
    file: &Path,
    printer: &gtk4::Printer,
    how: Sending,
    done: impl Fn(Result<(), glib::Error>) + 'static,
) {
    let settings = gtk4::PrintSettings::new();
    settings.set_printer(&printer.name());
    settings.set_n_copies(how.copies.max(1) as i32);
    settings.set_collate(true);
    settings.set_use_color(!how.mono);
    settings.set_duplex(how.sides.duplex());
    settings.set_paper_size(&how.paper);
    settings.set("cups-sides", Some(how.sides.ipp()));
    if how.mono {
        settings.set("cups-print-color-mode", Some("monochrome"));
    }
    let setup = gtk4::PageSetup::new();
    setup.set_paper_size_and_default_margins(&how.paper);
    let job = gtk4::PrintJob::new(how.title, printer, &settings, &setup);
    if let Err(e) = job.set_source_file(file) {
        done(Err(e));
        return;
    }
    job.send(move |_, result| done(result));
}
