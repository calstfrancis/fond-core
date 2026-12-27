//! What a page print job says about its pages, and the clean-up it can apply to a scan.

/// The pages a job will print, for the dialog to say before anything is printed: a headline
/// naming them, and, for more than one, a note that the system's print dialog counts the job's
/// own pages from 1 — the cause of "it printed the wrong pages".
pub fn summarize(labels: &[Option<String>], pages: &[u32]) -> (String, Option<String>) {
    let name = |p: u32| crate::labels::name(labels, p);
    let n = pages.len();
    let contiguous = n > 1 && pages.windows(2).all(|w| w[1] == w[0] + 1);
    let list = match n {
        0 => return ("No pages".to_string(), None),
        1 => return (format!("Page {}", name(pages[0])), None),
        _ if contiguous => format!("{} to {}", name(pages[0]), name(pages[n - 1])),
        2..=6 => pages
            .iter()
            .map(|&p| name(p))
            .collect::<Vec<_>>()
            .join(", "),
        _ => {
            let head: Vec<String> = pages[..3].iter().map(|&p| name(p)).collect();
            format!("{} … {}", head.join(", "), name(pages[n - 1]))
        }
    };
    (
        format!("{list} — {n} pages"),
        Some(format!(
            "If you print through the system's dialog, it counts these as pages 1 to {n}: leave \
             its range on All."
        )),
    )
}

const PAPER_PERCENTILE: f64 = 0.9;
const PAPER_FLOOR: f64 = 110.0;

/// The tone of the paper in an RGBA page: the level most of the page is brighter than, per
/// channel, so a tinted or grey scan reports its tint.
pub fn paper_level(rgba: &[u8]) -> [f64; 3] {
    let mut hist = [[0u32; 256]; 3];
    for px in rgba.as_chunks::<4>().0 {
        for c in 0..3 {
            hist[c][px[c] as usize] += 1;
        }
    }
    let total: u32 = hist[0].iter().sum();
    let mut out = [255.0; 3];
    if total == 0 {
        return out;
    }
    let want = (total as f64 * (1.0 - PAPER_PERCENTILE)) as u32;
    for c in 0..3 {
        let mut above = 0u32;
        for level in (0..256).rev() {
            above += hist[c][level];
            if above > want {
                out[c] = (level as f64).max(PAPER_FLOOR);
                break;
            }
        }
    }
    out
}

/// Move the paper tone of an RGBA page toward white, and the darkest ink slightly darker, by
/// `strength` 0 to 1. Layout and ink are left where they are; only the levels change.
pub fn lighten(rgba: &mut [u8], paper: [f64; 3], strength: f64) {
    let s = strength.clamp(0.0, 1.0);
    if s <= 0.0 {
        return;
    }
    let mut table = [[0u8; 256]; 3];
    for c in 0..3 {
        let white = 255.0 + (paper[c] - 255.0) * s;
        let black = paper[c] * 0.16 * s;
        let span = (white - black).max(1.0);
        for (v, out) in table[c].iter_mut().enumerate() {
            *out = ((v as f64 - black) * 255.0 / span)
                .clamp(0.0, 255.0)
                .round() as u8;
        }
    }
    for px in rgba.as_chunks_mut::<4>().0 {
        for c in 0..3 {
            px[c] = table[c][px[c] as usize];
        }
    }
}

/// How much darker than the paper a pixel must be to count as the scanner's shadow.
const EDGE_DARK: f64 = 0.6;

/// Turn the dark band a scanner leaves round a page and down the spine into paper: every pixel
/// well darker than the paper that joins up with the edge of the image. Words are ringed by
/// paper, so they are never reached.
pub fn clear_edges(rgba: &mut [u8], width: usize, paper: [f64; 3]) {
    let height = (rgba.len() / 4).checked_div(width).unwrap_or(0);
    if height == 0 {
        return;
    }
    let limit = (paper[0] + paper[1] + paper[2]) * EDGE_DARK;
    let dark: Vec<bool> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|p| (p[0] as f64 + p[1] as f64 + p[2] as f64) < limit)
        .collect();
    let mut reached = vec![false; dark.len()];
    let mut stack: Vec<usize> = (0..width)
        .flat_map(|x| [x, (height - 1) * width + x])
        .chain((0..height).flat_map(|y| [y * width, y * width + width - 1]))
        .collect();
    while let Some(i) = stack.pop() {
        if reached[i] || !dark[i] {
            continue;
        }
        reached[i] = true;
        let (x, y) = (i % width, i / width);
        if x > 0 {
            stack.push(i - 1);
        }
        if x + 1 < width {
            stack.push(i + 1);
        }
        if y > 0 {
            stack.push(i - width);
        }
        if y + 1 < height {
            stack.push(i + width);
        }
    }
    let tone = paper.map(|c| c.round() as u8);
    for (px, _) in rgba
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(&reached)
        .filter(|(_, &r)| r)
    {
        px[..3].copy_from_slice(&tone);
    }
}

/// Whether a page's paper is dark enough to print grey: what lightening is for.
pub fn looks_grey(paper: [f64; 3]) -> bool {
    (paper[0] + paper[1] + paper[2]) / 3.0 < 228.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_of_pages_is_named_by_its_ends() {
        let labels: Vec<Option<String>> = ["i", "ii", "1", "2"]
            .iter()
            .map(|s| Some(s.to_string()))
            .collect();
        let (head, note) = summarize(&labels, &[3, 4]);
        assert_eq!(head, "1 (3) to 2 (4) — 2 pages");
        assert!(note.unwrap().contains("pages 1 to 2"));
        assert_eq!(summarize(&labels, &[3]), ("Page 1 (3)".to_string(), None));
    }

    #[test]
    fn a_scattered_list_is_shortened() {
        let (head, _) = summarize(&[], &[1, 3, 5, 7, 9, 11, 13]);
        assert_eq!(head, "1, 3, 5 … 13 — 7 pages");
        assert_eq!(summarize(&[], &[2, 4]).0, "2, 4 — 2 pages");
    }

    #[test]
    fn paper_is_what_most_of_the_page_is() {
        let mut page = Vec::new();
        for i in 0..1000 {
            let v = if i % 10 == 0 { 20 } else { 170 };
            page.extend_from_slice(&[v, v, v, 255]);
        }
        let p = paper_level(&page);
        assert!(p.iter().all(|&c| (c - 170.0).abs() < 1.0));
    }

    #[test]
    fn lightening_turns_the_paper_white_and_keeps_the_ink() {
        let mut px = [170, 160, 140, 255, 10, 10, 10, 255];
        lighten(&mut px, [170.0, 160.0, 140.0], 1.0);
        assert_eq!(&px[..3], &[255, 255, 255]);
        assert!(px[4] < 5);
        assert_eq!(px[3], 255);
    }

    #[test]
    fn no_strength_changes_nothing_and_white_paper_stays_put() {
        let mut px = [200, 100, 50, 255];
        lighten(&mut px, [170.0, 170.0, 170.0], 0.0);
        assert_eq!(px, [200, 100, 50, 255]);
        let mut white = [255, 255, 255, 255, 0, 0, 0, 255];
        lighten(&mut white, [255.0; 3], 0.5);
        assert_eq!(white, [255, 255, 255, 255, 0, 0, 0, 255]);
    }

    #[test]
    fn dark_edges_become_paper_and_words_stay() {
        let (w, h) = (8, 6);
        let mut page = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let v = if x == 0 || y == 0 || x == 7 {
                    15
                } else if (x, y) == (4, 3) {
                    10
                } else {
                    190
                };
                page.extend_from_slice(&[v, v, v, 255]);
            }
        }
        clear_edges(&mut page, w, [190.0; 3]);
        let at = |x: usize, y: usize| page[(y * w + x) * 4];
        assert_eq!(at(0, 0), 190);
        assert_eq!(at(7, 5), 190);
        assert_eq!(at(3, 0), 190);
        assert_eq!(at(4, 3), 10);
        assert!(looks_grey([190.0; 3]));
        assert!(!looks_grey([250.0; 3]));
    }
}
