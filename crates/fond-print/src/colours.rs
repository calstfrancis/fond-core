//! Colours taken out of printed pages: a background picked off the print preview prints as white
//! paper, so a page set on blue doesn't empty the toner. Words and pictures on it stay as they are.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use serde::{Deserialize, Serialize};

/// The colours to take out of each page, and how near a shade must be to go with them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Recolour {
    pub on: bool,
    pub colours: Vec<[u8; 3]>,
    /// 0 to 1.
    pub closeness: f64,
}

pub(crate) const CLOSENESS_DEFAULT: f64 = 0.3;

impl Default for Recolour {
    fn default() -> Self {
        Recolour {
            on: true,
            colours: Vec::new(),
            closeness: CLOSENESS_DEFAULT,
        }
    }
}

impl Recolour {
    pub fn active(&self) -> bool {
        self.on && !self.colours.is_empty()
    }

    pub(crate) fn clamped(mut self) -> Recolour {
        self.closeness = if self.closeness.is_finite() {
            self.closeness.clamp(0.0, 1.0)
        } else {
            CLOSENESS_DEFAULT
        };
        self
    }
}

/// How far apart two colours may be, in RGB steps, and still count as one.
fn reach(closeness: f64) -> f64 {
    10.0 + 110.0 * closeness.clamp(0.0, 1.0)
}

fn distance_sq(p: &[u8], b: [u8; 3]) -> f64 {
    (0..3).map(|c| (p[c] as f64 - b[c] as f64).powi(2)).sum()
}

/// Pixels this far from a removed colour are its edge: text and lines drawn on it, blended into
/// it by anti-aliasing. They are unmixed from the colour rather than kept or dropped whole.
const FRINGE: usize = 2;

/// What taking colours out of a page did: how much of each pixel went (0 to 255), and how many
/// pixels each colour covered.
pub struct Removed {
    pub amount: Vec<u8>,
    pub counts: Vec<usize>,
}

/// Take `recolour`'s colours out of an RGBA page `width` pixels wide, leaving white paper. A pixel
/// at the edge of a removed area is treated as a mixture of the colour and whatever is drawn on
/// it, and only the colour's share goes: black text on blue comes out black on white, with its
/// edges still smooth.
pub fn remove(rgba: &mut [u8], width: usize, recolour: &Recolour) -> Removed {
    let n = rgba.len() / 4;
    let height = n.checked_div(width).unwrap_or(0);
    let mut amount = vec![0u8; n];
    let mut counts = Vec::with_capacity(recolour.colours.len());
    if height == 0 {
        counts.resize(recolour.colours.len(), 0);
        return Removed { amount, counts };
    }
    let limit = reach(recolour.closeness).powi(2);
    for &colour in &recolour.colours {
        let core: Vec<bool> = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| distance_sq(p, colour) <= limit)
            .collect();
        counts.push(core.iter().filter(|&&c| c).count());
        let near = dilate(&core, width, height, FRINGE);
        let b = colour.map(f64::from);
        for i in (0..n).filter(|&i| near[i]) {
            let px = &mut rgba[i * 4..i * 4 + 3];
            if core[i] {
                px.fill(255);
                amount[i] = 255;
                continue;
            }
            let keep = unmix(px, b);
            if keep >= 1.0 {
                continue;
            }
            for (v, b) in px.iter_mut().zip(b) {
                *v = (*v as f64 + (1.0 - keep) * (255.0 - b)).round().min(255.0) as u8;
            }
            let gone = ((1.0 - keep) * 255.0).round() as u8;
            amount[i] = amount[i].max(gone);
        }
    }
    Removed { amount, counts }
}

/// The least share of a pixel that is not the colour `b`, the rest of it being `b` laid over
/// something: 0 for `b` itself, 1 for anything that can't be made from it.
fn unmix(p: &[u8], b: [f64; 3]) -> f64 {
    (0..3)
        .map(|c| {
            let p = p[c] as f64;
            if p > b[c] {
                (p - b[c]) / (255.0 - b[c])
            } else if p < b[c] {
                (b[c] - p) / b[c]
            } else {
                0.0
            }
        })
        .fold(0.0, f64::max)
        .min(1.0)
}

fn dilate(mask: &[bool], width: usize, height: usize, r: usize) -> Vec<bool> {
    let mut rows = vec![false; mask.len()];
    for y in 0..height {
        for x in (0..width).filter(|&x| mask[y * width + x]) {
            for xx in x.saturating_sub(r)..=(x + r).min(width - 1) {
                rows[y * width + xx] = true;
            }
        }
    }
    let mut out = vec![false; mask.len()];
    for y in 0..height {
        for x in (0..width).filter(|&x| rows[y * width + x]) {
            for yy in y.saturating_sub(r)..=(y + r).min(height - 1) {
                out[yy * width + x] = true;
            }
        }
    }
    out
}

/// Paint the parts of a page that were taken out with a grey check, the usual sign for "nothing
/// here", in proportion to how much of each pixel went.
pub fn mark_removed(rgba: &mut [u8], width: usize, removed: &Removed) {
    const SQUARE: usize = 14;
    for (i, &gone) in removed.amount.iter().enumerate() {
        if gone == 0 {
            continue;
        }
        let (x, y) = (i % width.max(1), i / width.max(1));
        let check = if (x / SQUARE + y / SQUARE) % 2 == 0 {
            196.0
        } else {
            232.0
        };
        let t = gone as f64 / 255.0;
        for c in &mut rgba[i * 4..i * 4 + 3] {
            *c = (*c as f64 * (1.0 - t) + check * t).round() as u8;
        }
    }
}

/// The colour of an RGBA page around `(fx, fy)` (fractions of the page): the median of a small
/// patch, so a speck or a letter's edge doesn't decide it.
pub fn sample(rgba: &[u8], width: u32, height: u32, fx: f64, fy: f64) -> Option<[u8; 3]> {
    if width == 0 || height == 0 {
        return None;
    }
    let (w, h) = (width as i64, height as i64);
    let cx = ((fx * w as f64) as i64).clamp(0, w - 1);
    let cy = ((fy * h as f64) as i64).clamp(0, h - 1);
    let mut channels: [Vec<u8>; 3] = Default::default();
    for y in (cy - 2).max(0)..=(cy + 2).min(h - 1) {
        for x in (cx - 2).max(0)..=(cx + 2).min(w - 1) {
            let i = ((y * w + x) * 4) as usize;
            for (c, channel) in channels.iter_mut().enumerate() {
                channel.push(*rgba.get(i + c)?);
            }
        }
    }
    let mut out = [0u8; 3];
    for c in 0..3 {
        channels[c].sort_unstable();
        out[c] = channels[c][channels[c].len() / 2];
    }
    Some(out)
}

/// Share of a page a colour must cover to be called the page's background.
const BACKGROUND_SHARE: f64 = 0.2;
/// Least share of a page a colour must cover to be offered for removal.
const SUGGEST_SHARE: f64 = 0.03;
/// Colours darker than this are print, not background.
const SUGGEST_LIGHTNESS: f64 = 0.3;
/// Colours with less spread between their channels than this are greys: paper, which
/// lightening deals with better, or ink.
const SUGGEST_CHROMA: u8 = 20;

/// The background colours of an RGBA page worth offering to take out, most of the page first,
/// with the share of the page each covers: tints, not white paper, greys or print.
pub fn suggest(rgba: &[u8], most: usize) -> Vec<([u8; 3], f64)> {
    let total = rgba.len() / 4;
    if total == 0 {
        return Vec::new();
    }
    let mut buckets = vec![(0u64, [0u64; 3]); 1 << 15];
    for p in rgba.as_chunks::<4>().0 {
        let rgb = [p[0], p[1], p[2]];
        let (hi, lo) = (*rgb.iter().max().unwrap(), *rgb.iter().min().unwrap());
        let light =
            (0.2126 * rgb[0] as f64 + 0.7152 * rgb[1] as f64 + 0.0722 * rgb[2] as f64) / 255.0;
        if is_paper(rgb) || hi - lo < SUGGEST_CHROMA || light < SUGGEST_LIGHTNESS {
            continue;
        }
        let key = (rgb[0] as usize >> 3) << 10 | (rgb[1] as usize >> 3) << 5 | rgb[2] as usize >> 3;
        let b = &mut buckets[key];
        b.0 += 1;
        for (sum, v) in b.1.iter_mut().zip(rgb) {
            *sum += v as u64;
        }
    }
    let mut filled: Vec<(u64, [u8; 3])> = buckets
        .into_iter()
        .filter(|b| b.0 > 0)
        .map(|(n, sum)| (n, sum.map(|v| (v / n) as u8)))
        .collect();
    filled.sort_by_key(|f| std::cmp::Reverse(f.0));
    let limit = reach(CLOSENESS_DEFAULT).powi(2);
    let mut found: Vec<(u64, [u8; 3])> = Vec::new();
    for (n, colour) in filled {
        match found
            .iter_mut()
            .find(|f| distance_sq(&f.1, colour) <= limit)
        {
            Some(f) => f.0 += n,
            None => found.push((n, colour)),
        }
    }
    found.sort_by_key(|f| std::cmp::Reverse(f.0));
    found
        .into_iter()
        .map(|(n, colour)| (colour, n as f64 / total as f64))
        .filter(|&(_, share)| share >= SUGGEST_SHARE)
        .take(most)
        .collect()
}

/// Whether a colour is already the paper: nothing to take out.
pub fn is_paper(rgb: [u8; 3]) -> bool {
    rgb.iter().all(|&c| c >= 245)
}

pub fn hex(rgb: [u8; 3]) -> String {
    format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2])
}

/// A colour's everyday name: "Pale blue", "Dark green", "Light grey".
pub fn describe(rgb: [u8; 3]) -> String {
    let [r, g, b] = rgb.map(|c| c as f64 / 255.0);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let l = (max + min) / 2.0;
    let s = if d == 0.0 {
        0.0
    } else {
        d / (1.0 - (2.0 * l - 1.0).abs())
    };
    if s < 0.15 || d < 0.06 {
        return match l {
            l if l > 0.93 => "White",
            l if l > 0.7 => "Light grey",
            l if l > 0.35 => "Grey",
            l if l > 0.12 => "Dark grey",
            _ => "Black",
        }
        .to_string();
    }
    let hue = if max == r {
        60.0 * ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        60.0 * ((b - r) / d + 2.0)
    } else {
        60.0 * ((r - g) / d + 4.0)
    };
    let name = match hue {
        h if !(15.0..345.0).contains(&h) => "red",
        h if h < 40.0 => "orange",
        h if h < 65.0 => "yellow",
        h if h < 165.0 => "green",
        h if h < 195.0 => "teal",
        h if h < 255.0 => "blue",
        h if h < 290.0 => "purple",
        _ => "pink",
    };
    if matches!(name, "orange" | "yellow") && l < 0.4 {
        return "Brown".to_string();
    }
    let shade = match l {
        l if l > 0.85 => "Pale ",
        l if l > 0.65 => "Light ",
        l if l < 0.3 => "Dark ",
        _ => "",
    };
    let named = format!("{shade}{name}");
    let mut chars = named.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The picked colours, with every change to the list undoable and redoable.
#[derive(Default)]
pub struct Picks {
    colours: Vec<[u8; 3]>,
    past: Vec<Vec<[u8; 3]>>,
    future: Vec<Vec<[u8; 3]>>,
}

impl Picks {
    pub fn new(colours: Vec<[u8; 3]>) -> Picks {
        Picks {
            colours,
            ..Picks::default()
        }
    }

    pub fn colours(&self) -> &[[u8; 3]] {
        &self.colours
    }

    fn change(&mut self, next: Vec<[u8; 3]>) {
        self.past.push(std::mem::replace(&mut self.colours, next));
        self.future.clear();
    }

    pub fn add(&mut self, colour: [u8; 3]) {
        let mut next = self.colours.clone();
        next.push(colour);
        self.change(next);
    }

    pub fn remove(&mut self, i: usize) -> Option<[u8; 3]> {
        let colour = *self.colours.get(i)?;
        let mut next = self.colours.clone();
        next.remove(i);
        self.change(next);
        Some(colour)
    }

    /// The picked colour that already covers `colour`, if any.
    pub fn covering(&self, colour: [u8; 3], closeness: f64) -> Option<usize> {
        let limit = reach(closeness).powi(2);
        self.colours
            .iter()
            .position(|&c| distance_sq(&c, colour) <= limit)
    }

    pub fn undo(&mut self) -> bool {
        let Some(before) = self.past.pop() else {
            return false;
        };
        self.future
            .push(std::mem::replace(&mut self.colours, before));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(after) = self.future.pop() else {
            return false;
        };
        self.past.push(std::mem::replace(&mut self.colours, after));
        true
    }

    pub fn can_undo(&self) -> bool {
        !self.past.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.future.is_empty()
    }
}

/// Colours are a property of the book, not of printing in general: each document keeps its own.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct Memory {
    documents: BTreeMap<String, Kept>,
}

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    recolour: Recolour,
    used: u64,
}

const MEMORY_LIMIT: usize = 200;

fn memory_path(dir: &Path) -> PathBuf {
    dir.join("print-colours.json")
}

fn load_memory(dir: &Path) -> Memory {
    crate::store::load(&memory_path(dir))
}

/// The colours last printed out of `doc`, as remembered in the settings folder `dir`.
pub fn recall(dir: &Path, doc: &Path) -> Recolour {
    load_memory(dir)
        .documents
        .remove(&doc.to_string_lossy().into_owned())
        .map(|k| k.recolour.clamped())
        .unwrap_or_default()
}

pub fn remember(dir: &Path, doc: &Path, recolour: &Recolour) {
    let mut memory = load_memory(dir);
    let key = doc.to_string_lossy().into_owned();
    if recolour.colours.is_empty() {
        if memory.documents.remove(&key).is_none() {
            return;
        }
    } else {
        let used = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        memory.documents.insert(
            key,
            Kept {
                recolour: recolour.clone(),
                used,
            },
        );
        prune(&mut memory.documents, MEMORY_LIMIT);
    }
    crate::store::save(&memory_path(dir), &memory);
}

fn prune(documents: &mut BTreeMap<String, Kept>, limit: usize) {
    while documents.len() > limit {
        let Some(oldest) = documents
            .iter()
            .min_by_key(|(_, k)| k.used)
            .map(|(key, _)| key.clone())
        else {
            break;
        };
        documents.remove(&oldest);
    }
}

const ABOUT: &str = "Coloured pages print on white paper, saving toner. Words and pictures stay.";

/// The print dialog's rows for picking colours to take out.
pub(crate) struct ColourRows {
    pub row: adw::ExpanderRow,
    pub pick: gtk4::ToggleButton,
    picks: RefCell<Picks>,
    closeness: gtk4::Scale,
    undo_button: gtk4::Button,
    redo_button: gtk4::Button,
    empty: adw::ActionRow,
    rows: RefCell<Vec<adw::ActionRow>>,
    found: RefCell<Vec<([u8; 3], f64)>>,
    found_rows: RefCell<Vec<adw::ActionRow>>,
    coverage: RefCell<Option<(Vec<usize>, usize)>>,
    toasts: adw::ToastOverlay,
    last_toast: RefCell<Option<adw::Toast>>,
    changed: RefCell<Option<Rc<dyn Fn()>>>,
    quiet: Cell<bool>,
}

impl ColourRows {
    pub fn new(initial: Recolour, toasts: &adw::ToastOverlay) -> Rc<ColourRows> {
        let row = adw::ExpanderRow::new();
        row.set_title("Remove background colours");
        row.set_subtitle(ABOUT);
        row.set_show_enable_switch(true);

        let pick_row = adw::ActionRow::new();
        pick_row.set_title("Pick from the preview");
        pick_row.set_subtitle("Click a colour on the sheet. Pick as many as you need.");
        let pick = gtk4::ToggleButton::new();
        pick.set_icon_name("color-select-symbolic");
        pick.set_tooltip_text(Some("Pick a colour (Esc to stop)"));
        pick.update_property(&[gtk4::accessible::Property::Label(
            "Pick a colour from the preview",
        )]);
        pick.set_valign(gtk4::Align::Center);
        let undo_button = gtk4::Button::from_icon_name("edit-undo-symbolic");
        undo_button.set_tooltip_text(Some("Undo (Ctrl+Z)"));
        let redo_button = gtk4::Button::from_icon_name("edit-redo-symbolic");
        redo_button.set_tooltip_text(Some("Redo (Ctrl+Shift+Z)"));
        undo_button.update_property(&[gtk4::accessible::Property::Label("Undo colour change")]);
        redo_button.update_property(&[gtk4::accessible::Property::Label("Redo colour change")]);
        for b in [&undo_button, &redo_button] {
            b.add_css_class("flat");
            b.set_valign(gtk4::Align::Center);
        }
        pick_row.add_suffix(&undo_button);
        pick_row.add_suffix(&redo_button);
        pick_row.add_suffix(&pick);
        pick_row.set_activatable_widget(Some(&pick));
        row.add_row(&pick_row);

        let closeness_row = adw::ActionRow::new();
        closeness_row.set_title("Similar shades");
        closeness_row.set_subtitle("How near a shade must be to go too");
        let closeness = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 100.0, 1.0);
        closeness.set_width_request(160);
        closeness.set_valign(gtk4::Align::Center);
        closeness.set_draw_value(true);
        closeness.set_value_pos(gtk4::PositionType::Right);
        closeness.set_format_value_func(|_, v| format!("{v:.0}%"));
        closeness.set_value(initial.closeness * 100.0);
        closeness.update_property(&[gtk4::accessible::Property::Label("Similar shades")]);
        closeness_row.add_suffix(&closeness);
        row.add_row(&closeness_row);

        let empty = adw::ActionRow::new();
        empty.set_title("No colours picked yet");
        empty.add_css_class("dim-label");
        row.add_row(&empty);

        row.set_enable_expansion(initial.on && !initial.colours.is_empty());
        row.set_expanded(initial.on && !initial.colours.is_empty());

        let this = Rc::new(ColourRows {
            row,
            pick,
            picks: RefCell::new(Picks::new(initial.colours)),
            closeness,
            undo_button,
            redo_button,
            empty,
            rows: RefCell::new(Vec::new()),
            found: RefCell::new(Vec::new()),
            found_rows: RefCell::new(Vec::new()),
            coverage: RefCell::new(None),
            toasts: toasts.clone(),
            last_toast: RefCell::new(None),
            changed: RefCell::new(None),
            quiet: Cell::new(false),
        });

        let weak = Rc::downgrade(&this);
        this.undo_button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.undo();
            }
        });
        let weak = Rc::downgrade(&this);
        this.redo_button.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.redo();
            }
        });
        let weak = Rc::downgrade(&this);
        this.closeness.connect_value_changed(move |_| {
            if let Some(this) = weak.upgrade() {
                this.show_found();
                this.notify();
            }
        });
        let weak = Rc::downgrade(&this);
        this.row.connect_enable_expansion_notify(move |row| {
            let Some(this) = weak.upgrade() else { return };
            if !row.enables_expansion() {
                this.pick.set_active(false);
            } else if this.picks.borrow().colours().is_empty() && this.found.borrow().is_empty() {
                this.pick.set_active(true);
            }
            this.notify();
        });
        this.rebuild();
        this
    }

    /// Called whenever what prints changes.
    pub fn on_change(&self, f: Rc<dyn Fn()>) {
        *self.changed.borrow_mut() = Some(f);
    }

    fn notify(&self) {
        if self.quiet.get() {
            return;
        }
        let f = self.changed.borrow().clone();
        if let Some(f) = f {
            f();
        }
    }

    pub fn settings(&self) -> Recolour {
        Recolour {
            on: self.row.enables_expansion(),
            colours: self.picks.borrow().colours().to_vec(),
            closeness: self.closeness.value() / 100.0,
        }
    }

    pub fn picking(&self) -> bool {
        self.pick.is_active()
    }

    pub fn add(self: &Rc<Self>, colour: [u8; 3]) {
        if is_paper(colour) {
            self.toast("That is already white paper", false);
            return;
        }
        let covering = self
            .picks
            .borrow()
            .covering(colour, self.closeness.value() / 100.0);
        if let Some(i) = covering {
            let name = self.picks.borrow().colours()[i];
            self.toast(
                &format!("{} is already being removed", describe(name)),
                false,
            );
            return;
        }
        self.picks.borrow_mut().add(colour);
        if !self.row.enables_expansion() {
            self.quiet.set(true);
            self.row.set_enable_expansion(true);
            self.quiet.set(false);
        }
        self.row.set_expanded(true);
        self.rebuild();
        self.toast(&format!("{} will print as white", describe(colour)), true);
    }

    fn remove_at(self: &Rc<Self>, i: usize) {
        let gone = self.picks.borrow_mut().remove(i);
        if let Some(colour) = gone {
            self.rebuild();
            self.toast(&format!("{} will print again", describe(colour)), true);
        }
    }

    pub fn undo(self: &Rc<Self>) -> bool {
        let done = self.picks.borrow_mut().undo();
        if done {
            self.dismiss_toast();
            self.rebuild();
        }
        done
    }

    pub fn redo(self: &Rc<Self>) -> bool {
        let done = self.picks.borrow_mut().redo();
        if done {
            self.dismiss_toast();
            self.rebuild();
        }
        done
    }

    fn dismiss_toast(&self) {
        if let Some(old) = self.last_toast.borrow_mut().take() {
            old.dismiss();
        }
    }

    fn toast(self: &Rc<Self>, message: &str, undoable: bool) {
        self.dismiss_toast();
        let toast = adw::Toast::new(message);
        toast.set_timeout(4);
        if undoable {
            toast.set_button_label(Some("Undo"));
            let weak = Rc::downgrade(self);
            toast.connect_button_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.undo();
                }
            });
        }
        self.toasts.add_toast(toast.clone());
        *self.last_toast.borrow_mut() = Some(toast);
    }

    /// How much of the page in the preview each colour covers, from the last time it was drawn.
    pub fn set_coverage(&self, counts: &[usize], total: usize) {
        *self.coverage.borrow_mut() = Some((counts.to_vec(), total));
        self.show_coverage();
    }

    fn show_coverage(&self) {
        let picks = self.picks.borrow();
        let coverage = self.coverage.borrow();
        for (i, row) in self.rows.borrow().iter().enumerate() {
            let Some(&colour) = picks.colours().get(i) else {
                continue;
            };
            let share = coverage
                .as_ref()
                .filter(|(counts, _)| counts.len() == picks.colours().len())
                .map(|(counts, total)| (counts[i], *total));
            let note = match share {
                None => String::new(),
                Some((0, _)) => " · not on this page".to_string(),
                Some((n, total)) => {
                    format!(
                        " · {} of this page",
                        percent(n as f64 / total.max(1) as f64)
                    )
                }
            };
            row.set_subtitle(&format!("{}{note}", hex(colour)));
        }
    }

    fn rebuild(self: &Rc<Self>) {
        for old in self.rows.borrow_mut().drain(..) {
            self.row.remove(&old);
        }
        let colours = self.picks.borrow().colours().to_vec();
        *self.coverage.borrow_mut() = None;
        let mut rows = Vec::with_capacity(colours.len());
        for (i, &colour) in colours.iter().enumerate() {
            let row = adw::ActionRow::new();
            row.set_title(&describe(colour));
            row.set_subtitle(&hex(colour));
            row.add_prefix(&swatch(colour));
            let keep = gtk4::Button::from_icon_name("edit-delete-symbolic");
            keep.add_css_class("flat");
            keep.set_valign(gtk4::Align::Center);
            keep.set_tooltip_text(Some("Print this colour again"));
            keep.update_property(&[gtk4::accessible::Property::Label(&format!(
                "Print {} again",
                describe(colour).to_lowercase()
            ))]);
            let weak = Rc::downgrade(self);
            keep.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.remove_at(i);
                }
            });
            row.add_suffix(&keep);
            self.row.add_row(&row);
            rows.push(row);
        }
        *self.rows.borrow_mut() = rows;
        let picks = self.picks.borrow();
        self.undo_button.set_sensitive(picks.can_undo());
        self.redo_button.set_sensitive(picks.can_redo());
        drop(picks);
        self.show_found();
        self.notify();
    }

    /// The background colours found on the page in the preview, offered for removal.
    pub fn set_found(self: &Rc<Self>, found: Vec<([u8; 3], f64)>) {
        if *self.found.borrow() == found {
            return;
        }
        *self.found.borrow_mut() = found;
        self.show_found();
    }

    /// The colour the page in the preview is printed on, when it has one.
    pub fn background(&self) -> Option<[u8; 3]> {
        self.found
            .borrow()
            .first()
            .filter(|(_, share)| *share >= BACKGROUND_SHARE)
            .map(|(c, _)| *c)
    }

    fn show_found(self: &Rc<Self>) {
        for old in self.found_rows.borrow_mut().drain(..) {
            self.row.remove(&old);
        }
        let closeness = self.closeness.value() / 100.0;
        let offered: Vec<([u8; 3], f64)> = {
            let picks = self.picks.borrow();
            self.found
                .borrow()
                .iter()
                .filter(|(c, _)| picks.covering(*c, closeness).is_none())
                .copied()
                .collect()
        };
        let mut rows = Vec::with_capacity(offered.len());
        for &(colour, share) in &offered {
            let name = describe(colour);
            let row = adw::ActionRow::new();
            row.set_title(&name);
            row.set_subtitle(&format!(
                "Covers {} of this page · {}",
                percent(share),
                hex(colour)
            ));
            row.add_prefix(&swatch(colour));
            let take = gtk4::Button::with_label("Remove");
            take.set_valign(gtk4::Align::Center);
            take.set_tooltip_text(Some("Print this colour as white"));
            take.update_property(&[gtk4::accessible::Property::Label(&format!(
                "Print {} as white",
                name.to_lowercase()
            ))]);
            let weak = Rc::downgrade(self);
            take.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.add(colour);
                }
            });
            row.add_suffix(&take);
            row.set_activatable_widget(Some(&take));
            self.row.add_row(&row);
            rows.push(row);
        }
        *self.found_rows.borrow_mut() = rows;
        let colours = self.picks.borrow().colours().to_vec();
        self.empty
            .set_visible(colours.is_empty() && offered.is_empty());
        self.row
            .set_subtitle(&match (colours.len(), offered.first()) {
                (0, Some(&(colour, share))) if share >= BACKGROUND_SHARE => format!(
                    "This page is printed on {}. Remove it to print on white and save toner.",
                    describe(colour).to_lowercase()
                ),
                (0, _) => ABOUT.to_string(),
                (1, _) => format!("{} prints as white", describe(colours[0])),
                (n, _) => format!("{n} colours print as white"),
            });
    }
}

fn percent(share: f64) -> String {
    if share < 0.01 {
        "under 1%".to_string()
    } else {
        format!("{:.0}%", share * 100.0)
    }
}

fn swatch(colour: [u8; 3]) -> gtk4::DrawingArea {
    let area = gtk4::DrawingArea::new();
    area.set_content_width(22);
    area.set_content_height(22);
    area.set_valign(gtk4::Align::Center);
    area.set_draw_func(move |area, cr, w, h| {
        let (w, h) = (w as f64, h as f64);
        let r = 5.0;
        cr.new_sub_path();
        cr.arc(w - r - 0.5, r + 0.5, r, -std::f64::consts::FRAC_PI_2, 0.0);
        cr.arc(
            w - r - 0.5,
            h - r - 0.5,
            r,
            0.0,
            std::f64::consts::FRAC_PI_2,
        );
        cr.arc(
            r + 0.5,
            h - r - 0.5,
            r,
            std::f64::consts::FRAC_PI_2,
            std::f64::consts::PI,
        );
        cr.arc(
            r + 0.5,
            r + 0.5,
            r,
            std::f64::consts::PI,
            1.5 * std::f64::consts::PI,
        );
        cr.close_path();
        let [cr_r, cr_g, cr_b] = colour.map(|c| c as f64 / 255.0);
        cr.set_source_rgb(cr_r, cr_g, cr_b);
        let _ = cr.fill_preserve();
        let fg = area.color();
        cr.set_source_rgba(fg.red() as f64, fg.green() as f64, fg.blue() as f64, 0.35);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
    });
    area
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLUE: [u8; 3] = [120, 160, 220];

    fn page(pixels: &[[u8; 3]]) -> Vec<u8> {
        pixels
            .iter()
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect()
    }

    fn picked(colours: Vec<[u8; 3]>) -> Recolour {
        Recolour {
            colours,
            ..Recolour::default()
        }
    }

    #[test]
    fn the_background_goes_white_and_the_text_stays_black() {
        let mut rgba = page(&[BLUE, [0, 0, 0], [125, 158, 215], BLUE]);
        let removed = remove(&mut rgba, 4, &picked(vec![BLUE]));
        assert_eq!(&rgba[0..3], &[255, 255, 255]);
        assert_eq!(&rgba[4..7], &[0, 0, 0]);
        assert_eq!(&rgba[8..11], &[255, 255, 255]);
        assert_eq!(removed.counts, vec![3]);
        assert_eq!(removed.amount[1], 0);
        assert_eq!(removed.amount[0], 255);
    }

    #[test]
    fn a_letters_soft_edge_on_the_colour_becomes_grey_on_white() {
        let half: [u8; 3] = BLUE.map(|c| c / 2);
        let mut rgba = page(&[BLUE, half, [0, 0, 0]]);
        remove(&mut rgba, 3, &picked(vec![BLUE]));
        for c in 0..3 {
            assert!((rgba[4 + c] as i32 - 128).abs() <= 2, "{:?}", &rgba[4..7]);
        }
    }

    #[test]
    fn colours_away_from_the_picked_one_are_left_alone() {
        let far = [[200, 40, 40], [128, 128, 128], [255, 255, 255]];
        let mut rgba = page(&[
            far[0],
            far[1],
            far[2],
            [0, 0, 0],
            [0, 0, 0],
            [0, 0, 0],
            BLUE,
        ]);
        let before = rgba.clone();
        remove(&mut rgba, 7, &picked(vec![BLUE]));
        assert_eq!(&rgba[..24], &before[..24]);
    }

    #[test]
    fn switched_off_or_empty_does_nothing() {
        assert!(!picked(Vec::new()).active());
        let off = Recolour {
            on: false,
            ..picked(vec![BLUE])
        };
        assert!(!off.active());
        assert!(picked(vec![BLUE]).active());
    }

    #[test]
    fn several_colours_each_go_and_are_counted() {
        let yellow = [250, 230, 150];
        let mut rgba = page(&[BLUE, yellow, yellow, [0, 0, 0]]);
        let removed = remove(&mut rgba, 4, &picked(vec![BLUE, yellow]));
        assert_eq!(removed.counts, vec![1, 2]);
        assert_eq!(
            &rgba[0..12],
            &[255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255]
        );
    }

    #[test]
    fn picks_undo_and_redo() {
        let mut p = Picks::default();
        assert!(!p.can_undo());
        p.add(BLUE);
        p.add([250, 230, 150]);
        assert_eq!(p.remove(0), Some(BLUE));
        assert_eq!(p.colours(), &[[250, 230, 150]]);
        assert!(p.undo());
        assert_eq!(p.colours(), &[BLUE, [250, 230, 150]]);
        assert!(p.undo());
        assert!(p.undo());
        assert!(p.colours().is_empty());
        assert!(!p.undo());
        assert!(p.redo());
        assert_eq!(p.colours(), &[BLUE]);
        p.add([0, 200, 0]);
        assert!(!p.can_redo());
    }

    #[test]
    fn a_near_shade_counts_as_already_picked() {
        let p = Picks::new(vec![BLUE]);
        assert_eq!(p.covering([124, 158, 225], CLOSENESS_DEFAULT), Some(0));
        assert_eq!(p.covering([250, 230, 150], CLOSENESS_DEFAULT), None);
    }

    #[test]
    fn sampling_takes_the_patch_not_the_speck() {
        let mut pixels = vec![BLUE; 25];
        pixels[12] = [0, 0, 0];
        let rgba = page(&pixels);
        assert_eq!(sample(&rgba, 5, 5, 0.5, 0.5), Some(BLUE));
        assert_eq!(sample(&rgba, 0, 0, 0.5, 0.5), None);
    }

    #[test]
    fn colours_have_everyday_names() {
        assert_eq!(describe([200, 225, 250]), "Pale blue");
        assert_eq!(describe([120, 160, 220]), "Light blue");
        assert_eq!(describe([40, 80, 160]), "Blue");
        assert_eq!(describe([250, 240, 160]), "Light yellow");
        assert_eq!(describe([20, 90, 30]), "Dark green");
        assert_eq!(describe([200, 200, 200]), "Light grey");
        assert_eq!(describe([110, 70, 30]), "Brown");
        assert_eq!(hex([10, 171, 255]), "#0AABFF");
        assert!(is_paper([250, 252, 255]));
        assert!(!is_paper(BLUE));
    }

    #[test]
    fn removed_areas_show_a_check() {
        let mut rgba = page(&[[255, 255, 255], [255, 255, 255]]);
        let removed = Removed {
            amount: vec![255, 0],
            counts: vec![1],
        };
        mark_removed(&mut rgba, 2, &removed);
        assert_eq!(&rgba[0..3], &[196, 196, 196]);
        assert_eq!(&rgba[4..7], &[255, 255, 255]);
    }

    #[test]
    fn a_tinted_page_offers_its_tint_and_not_its_print() {
        let mut pixels = vec![BLUE; 60];
        pixels.extend(vec![[255, 255, 255]; 20]);
        pixels.extend(vec![[0, 0, 0]; 15]);
        pixels.extend(vec![[190, 190, 190]; 4]);
        pixels.push([250, 230, 150]);
        let found = suggest(&page(&pixels), 3);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].0, BLUE);
        assert!((found[0].1 - 0.6).abs() < 1e-9);
        assert!(suggest(&page(&[[255, 255, 255], [0, 0, 0]]), 3).is_empty());
    }

    #[test]
    fn near_shades_are_offered_as_one() {
        let mut pixels = vec![BLUE; 50];
        pixels.extend(vec![[126, 166, 226]; 50]);
        let found = suggest(&page(&pixels), 3);
        assert_eq!(found.len(), 1);
        assert!((found[0].1 - 1.0).abs() < 1e-9);
    }

    #[test]
    fn the_oldest_documents_are_forgotten_first() {
        let mut docs = BTreeMap::new();
        for (key, used) in [("a", 3), ("b", 1), ("c", 2)] {
            docs.insert(
                key.to_string(),
                Kept {
                    recolour: Recolour::default(),
                    used,
                },
            );
        }
        prune(&mut docs, 2);
        assert!(!docs.contains_key("b"));
        assert_eq!(docs.len(), 2);
    }
}
