//! A document's own page numbers (as printed on its pages) beside its file pages: naming a page
//! and reading the ranges a reader types.

/// The printed number of 1-based file page `page`, or the file number where there is none.
pub fn label(labels: &[Option<String>], page: u32) -> String {
    labels
        .get(page.wrapping_sub(1) as usize)
        .and_then(|l| l.as_deref())
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| page.to_string())
}

/// Whether any page's printed number differs from its place in the file.
pub fn differs(labels: &[Option<String>]) -> bool {
    labels
        .iter()
        .enumerate()
        .any(|(i, l)| l.as_deref().is_some_and(|l| l != (i + 1).to_string()))
}

/// "iv (4)": the printed number, then the file's where it differs. Just "4" otherwise.
pub fn name(labels: &[Option<String>], page: u32) -> String {
    let printed = label(labels, page);
    let file = page.to_string();
    if printed == file {
        file
    } else {
        format!("{printed} ({file})")
    }
}

/// A file page typed as "(14)" or "#14", 1-based.
fn file_page(text: &str) -> Option<u32> {
    let inner = text
        .strip_prefix('(')
        .and_then(|t| t.strip_suffix(')'))
        .or_else(|| text.strip_prefix('#'))?;
    inner.trim().parse().ok()
}

/// The 1-based file page that `text` names: a file page in brackets, a printed number (exact,
/// then ignoring case), or a bare number where no page is printed with it.
pub fn find(labels: &[Option<String>], count: u32, text: &str) -> Option<u32> {
    let text = text.trim();
    if text.is_empty() {
        return None;
    }
    if let Some(n) = file_page(text) {
        return (1..=count).contains(&n).then_some(n);
    }
    let at = |i: usize| Some(i as u32 + 1).filter(|&p| p <= count);
    if let Some(i) = labels.iter().position(|l| l.as_deref() == Some(text)) {
        return at(i);
    }
    let lower = text.to_lowercase();
    if let Some(i) = labels
        .iter()
        .position(|l| l.as_deref().is_some_and(|l| l.to_lowercase() == lower))
    {
        return at(i);
    }
    text.parse::<u32>().ok().filter(|n| (1..=count).contains(n))
}

/// The pages a range like "12-30, iv, (5), 45-" names, 1-based, in order and without repeats.
/// Numbers are as printed; a file page goes in brackets. The error says what is wrong, for the
/// reader rather than for a log.
pub fn parse_ranges(spec: &str, labels: &[Option<String>], count: u32) -> Result<Vec<u32>, String> {
    let mut out: Vec<u32> = Vec::new();
    let parts: Vec<&str> = spec
        .split([',', ';'])
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .collect();
    if parts.is_empty() {
        return Err("Type the pages to print, like 12-30".to_string());
    }
    let missing = |t: &str| format!("No page “{t}” in this document");
    for part in parts {
        let (from, to) = match find(labels, count, part) {
            Some(p) => (p, p),
            None => split_range(part, labels, count).ok_or_else(|| {
                match part.split_once(['-', '–']) {
                    Some((a, b)) => {
                        let (a, b) = (a.trim(), b.trim());
                        if !a.is_empty() && find(labels, count, a).is_none() {
                            missing(a)
                        } else {
                            missing(b)
                        }
                    }
                    None => missing(part),
                }
            })??,
        };
        for n in from..=to {
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    Ok(out)
}

/// "a-b" with either end optional, trying each dash so a printed number that itself holds a
/// dash ("A-3") still works. `Some(Err)` is a range that reads but runs backwards.
fn split_range(
    part: &str,
    labels: &[Option<String>],
    count: u32,
) -> Option<Result<(u32, u32), String>> {
    for (i, c) in part.char_indices().filter(|(_, c)| *c == '-' || *c == '–') {
        let (a, b) = (part[..i].trim(), part[i + c.len_utf8()..].trim());
        let from = if a.is_empty() {
            Some(1)
        } else {
            find(labels, count, a)
        };
        let to = if b.is_empty() {
            Some(count)
        } else {
            find(labels, count, b)
        };
        if let (Some(from), Some(to)) = (from, to) {
            return Some(if from <= to {
                Ok((from, to))
            } else {
                Err(format!("“{part}” runs backwards"))
            });
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> Vec<Option<String>> {
        ["i", "ii", "iii", "1", "2", "3", "4", "A-1"]
            .iter()
            .map(|s| Some(s.to_string()))
            .collect()
    }

    #[test]
    fn names_show_the_file_page_only_when_it_differs() {
        assert_eq!(name(&book(), 2), "ii (2)");
        assert_eq!(name(&book(), 4), "1 (4)");
        assert_eq!(name(&[], 9), "9");
        assert_eq!(name(&[Some("1".into())], 1), "1");
    }

    #[test]
    fn typing_finds_printed_pages_and_file_pages_in_brackets() {
        let b = book();
        assert_eq!(find(&b, 8, "2"), Some(5));
        assert_eq!(find(&b, 8, "(2)"), Some(2));
        assert_eq!(find(&b, 8, "#2"), Some(2));
        assert_eq!(find(&b, 8, "II"), Some(2));
        assert_eq!(find(&b, 8, "(9)"), None);
        assert_eq!(find(&[], 8, "7"), Some(7));
        assert_eq!(find(&[], 8, "9"), None);
    }

    #[test]
    fn ranges_are_read_as_printed() {
        let b = book();
        assert_eq!(parse_ranges("1-3", &b, 8), Ok(vec![4, 5, 6]));
        assert_eq!(parse_ranges("ii-1", &b, 8), Ok(vec![2, 3, 4]));
        assert_eq!(parse_ranges("(1), 3-", &b, 8), Ok(vec![1, 6, 7, 8]));
        assert_eq!(parse_ranges("-ii", &b, 8), Ok(vec![1, 2]));
        assert_eq!(parse_ranges("A-1", &b, 8), Ok(vec![8]));
        assert_eq!(parse_ranges("1–2", &b, 8), Ok(vec![4, 5]));
    }

    #[test]
    fn range_errors_say_what_is_wrong() {
        let b = book();
        assert_eq!(
            parse_ranges("1-99", &b, 8),
            Err("No page “99” in this document".to_string())
        );
        assert_eq!(
            parse_ranges("3-1", &b, 8),
            Err("“3-1” runs backwards".to_string())
        );
        assert!(parse_ranges("  ", &b, 8).is_err());
    }

    #[test]
    fn without_printed_numbers_ranges_are_file_pages() {
        assert_eq!(parse_ranges("1-3, 8, 2", &[], 10), Ok(vec![1, 2, 3, 8]));
        assert_eq!(parse_ranges("8-", &[], 10), Ok(vec![8, 9, 10]));
        assert!(parse_ranges("0", &[], 10).is_err());
    }
}
