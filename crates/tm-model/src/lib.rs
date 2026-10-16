//! Model layer between the collectors and the UI: grouping, names, formatting, filter, sort.

pub mod columns;
pub mod format;
pub mod names;
pub mod tree;
pub mod views;

pub use format::NumberFormat;

/// Case-insensitive substring filter on the Name and Process name cells (the filter box).
pub fn filter_rows<'a>(rows: &'a [views::Row], needle: &str) -> Vec<&'a views::Row> {
    let n = needle.to_lowercase();
    rows.iter()
        .filter(|r| {
            ["Name", "Process name"].iter().any(|k| r.cells.get(k).is_some_and(|c| c.text.to_lowercase().contains(&n)))
        })
        .collect()
}

/// Sorts rows by a column: numeric value when present, otherwise text (case-insensitive).
pub fn sort_rows(rows: &mut [views::Row], column: &str, descending: bool) {
    rows.sort_by(|a, b| {
        let (ca, cb) = (a.cells.get(column), b.cells.get(column));
        let o = match (ca.and_then(|c| c.value), cb.and_then(|c| c.value)) {
            (Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
            _ => {
                let ta = ca.map(|c| c.text.to_lowercase()).unwrap_or_default();
                let tb = cb.map(|c| c.text.to_lowercase()).unwrap_or_default();
                ta.cmp(&tb)
            }
        };
        if descending {
            o.reverse()
        } else {
            o
        }
    });
}
