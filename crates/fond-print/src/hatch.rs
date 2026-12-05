//! Textures laid over a mark, so its colour is not the only thing that tells it apart: on a
//! black-and-white printer, or for a reader who cannot rely on colour.

use gtk4::cairo;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Pattern {
    SlashUp,
    SlashDown,
    Dots,
    Cross,
}

/// Lines or dots `step` apart over `(x0, y0, x1, y1)`.
pub fn hatch(
    cr: &cairo::Context,
    (x0, y0, x1, y1): (f64, f64, f64, f64),
    pattern: Pattern,
    step: f64,
) {
    use Pattern::*;
    let _ = cr.save();
    cr.rectangle(x0, y0, x1 - x0, y1 - y0);
    cr.clip();
    cr.set_source_rgba(0.0, 0.0, 0.0, 0.3);
    cr.set_line_width(step / 5.0);
    let h = y1 - y0;
    let slash = |cr: &cairo::Context, up: bool| {
        let mut x = x0 - h;
        while x < x1 {
            if up {
                cr.move_to(x, y1);
                cr.line_to(x + h, y0);
            } else {
                cr.move_to(x, y0);
                cr.line_to(x + h, y1);
            }
            x += step;
        }
        let _ = cr.stroke();
    };
    match pattern {
        SlashUp => slash(cr, true),
        SlashDown => slash(cr, false),
        Cross => {
            slash(cr, true);
            slash(cr, false);
        }
        Dots => {
            let mut y = y0 + step / 2.0;
            while y < y1 {
                let mut x = x0 + step / 2.0;
                while x < x1 {
                    cr.arc(x, y, step * 0.18, 0.0, std::f64::consts::TAU);
                    let _ = cr.fill();
                    x += step;
                }
                y += step;
            }
        }
    }
    let _ = cr.restore();
}
