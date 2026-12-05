# fond-print — one print window for the Fond suite

Started 2026-12-05. Decisions (Cal, 2026-12-05):

- **D1. Home:** `fond-core/crates/fond-print`, MIT, beside fond-doc / fond-annot / fond-status.
- **D2. Zerkalo:** merge Zerkalo's print strengths into fond-print first (vector PDF output, presets,
  the print-portal path, its own page numbering), then replace Zerkalo's print sheet with it.
  Nothing Zerkalo prints today may get worse.
- **D3. Apps this pass:** Pereplyot (where the window was built, 0.30.0), Zerkalo, Sputnik.
  Kartoteka, Skrizhal and Porog print nothing today and are out of scope.

## Shape

The window is Pereplyot 0.30.0's Print window (`fond-read-gtk/src/print*.rs`), made app-neutral:

- An app passes a `Request`: a title, and any of selected text, PDF pages, notes, a lazily-made
  chapter, or a job it draws itself (Sputnik's schedule). Settings are kept under the app's own
  config folder (`App::config_name`), so each app remembers its own.
- PDF pages come with a `PageSource` the app supplies to render a page for the preview and for
  cleaned-up printing (Pereplyot: PDFium; Zerkalo: typst-render of the compiled document;
  Sputnik: nothing — its transcript goes as vectors).
- Reader-only matter stays generic: marks are rectangles with a colour, a style and an optional
  texture; notes carry the role name the app gives them. Colour removal and lightening work on any
  rendered page.
- Output: straight to a printer through GTK's print backend (CUPS), or Save as PDF, or the
  system's dialog. A PDF job with nothing that needs pixels (no clean-up, marks, page stamps,
  trimming or black and white) is imposed as **vectors** with lopdf (Zerkalo's `imposition.rs`)
  and sent as-is; anything else is drawn through cairo as now.

## Phases

- [x] **P1. Extract.** (done 2026-12-05; Pereplyot builds and tests against it, Print window checked on screen) `fond-print` crate with the window, sheet drawing, colours, notes, printers,
  page labels (`label`/`name`/`differs`/`parse_ranges`), hatch textures, settings storage. Tests
  moved with the code. Pereplyot's `fond-read-gtk` becomes a thin adapter (PDFium `PageSource`,
  marks/notes/patterns from its palette, toast on send) and re-exports the label helpers.
  Pereplyot uses fond-print by path while fond-core is unpushed; switch to a `rev` pin once Cal
  pushes fond-core.
- [x] **P2. Zerkalo's strengths into fond-print.** In progress 2026-12-05: vector path (`vector.rs`) written, unit-tested and wired into Save as PDF and direct printing, checked on screen (Save as PDF of six pages: 20 KB, real text, no images); "As the document" paper (`Pages::paper`), app first-run defaults (`Request::first_look`), whole-sheet margins done. Presets done. Print portal deliberately skipped: under flatpak GTK's own system dialog already goes through the print portal.
  - Vector path: `impose.rs` from Zerkalo (Form XObjects, N-up and booklet), used for direct
    printing, Save as PDF and the system path whenever the job needs no pixels.
  - Presets row (Zerkalo's three: proof, finished copy, booklet), offered by apps that want it.
  - Print portal (feature `portal`, ashpd): when no printer is visible, the system path sends the
    vector PDF through the portal instead of GTK's operation, as Zerkalo does now.
  - Zerkalo's paper from the document (Typst page size) as the default paper for a job.
- [x] **P3. Zerkalo switches.** (done 2026-12-05, uncommitted: `src/ui/fond_print.rs` adapter; print_sheet.rs, imposition.rs and most of print_layout.rs/print.rs removed; cargo test 1029 pass. Not yet run on screen. Path dependency, so no flatpak/CI build until fond-core is pushed and Zerkalo pins its rev + regenerates cargo-sources.json.) Its `ui/print_sheet.rs`, `ui/print.rs` print path, `imposition.rs`
  and `print_layout.rs` give way to fond-print; Zerkalo supplies the compiled PDF, a typst-render
  `PageSource`, its page numbering as labels, and its `PrintPrefs` migrate to fond-print's look.
  Help text, README, CHANGELOG.
- [x] **P4. Sputnik.** (done 2026-12-05, uncommitted; builds, clippy and tests pass, not run on screen; transcript PDF printing not added) "Print class schedule…" becomes a drawn job in the window (paper,
  orientation, black and white, Save as PDF, direct printing); the transcript PDF can be printed
  through it. Manifest: `--socket=cups`.

## Not doing

- No pushes or releases without Cal's word. fond-core changes stay local until Cal pushes; the apps
  use a path dependency meanwhile, which builds locally but not in CI or flatpak — note this in
  each app's report.
