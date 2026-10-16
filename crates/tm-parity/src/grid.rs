//! Extracts grids (header + rows) from a UIA snapshot without assuming the exact element
//! structure: a header is a Header element with HeaderItem children, rows are DataItem /
//! TreeItem / ListItem elements outside the XAML shell, cells are their named children.

use crate::uia::Node;
use serde::{Deserialize, Serialize};

pub const HEADER: i32 = 50034;
pub const HEADER_ITEM: i32 = 50035;
pub const DATA_ITEM: i32 = 50029;
pub const TREE_ITEM: i32 = 50024;
pub const LIST_ITEM: i32 = 50007;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Grid {
    /// Raw header item names.
    pub header_raw: Vec<String>,
    /// Column names with any total stripped ("CPU", "Memory", ...).
    pub columns: Vec<String>,
    /// Header totals by column ("5%"), when the header text carries one.
    pub totals: Vec<(String, String)>,
    pub rows: Vec<GridRow>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GridRow {
    pub depth: u8,
    pub name: String,
    pub control_type: i32,
    pub cells: Vec<String>,
    /// Section this row is under ("Apps", "Background processes", "Windows processes").
    pub section: Option<String>,
    pub is_section_header: bool,
}

const KNOWN: [&str; 80] = [
    "Name", "Type", "Status", "Publisher", "PID", "Process name", "Command line", "CPU", "Memory", "Disk", "Network", "GPU", "GPU engine",
    "Power usage", "Power usage trend", "Isolation", "NPU", "NPU engine", "Package name", "User name", "Session ID", "Job object ID",
    "CPU utility", "CPU time", "Cycle", "Working set (memory)", "Peak working set (memory)", "Working set delta (memory)",
    "Memory (active private working set)", "Memory (private working set)", "Memory (shared working set)", "Commit size", "Paged pool",
    "NP pool", "Page faults", "PF Delta", "Base priority", "Handles", "Threads", "User objects", "GDI objects", "I/O reads",
    "I/O writes", "I/O other", "I/O read bytes", "I/O write bytes", "I/O other bytes", "Image path name", "Operating system context",
    "Platform", "Architecture", "Elevated", "UAC virtualization", "Description", "Data execution prevention", "Enterprise context",
    "DPI Awareness", "Power throttling", "Dedicated GPU memory", "Shared GPU memory", "Hardware-enforced Stack Protection",
    "Extended Control Flow Guard", "Dedicated NPU memory", "Shared NPU memory", "User", "ID", "Session", "Client name", "Group",
    "Startup impact", "Startup type", "Disk I/O at startup", "CPU at startup", "Running now", "Disabled time", "CPU time ",
    "Metered network", "Notifications", "Non-metered network", "Downloads",
];

/// Splits a header item text into (column, total). Handles "CPU", "5%\nCPU", "CPU 5%",
/// "5% CPU".
pub fn split_header(raw: &str) -> (String, Option<String>) {
    let t = raw.replace(['\r', '\n'], " ");
    let t = t.trim();
    let mut best: Option<&str> = None;
    for k in KNOWN {
        if t == k {
            return (k.to_string(), None);
        }
        if t.contains(k) && best.is_none_or(|b| k.len() > b.len()) {
            best = Some(k);
        }
    }
    if let Some(k) = best {
        let rest = t.replacen(k, "", 1);
        let rest = rest.trim();
        let tot = rest.split_whitespace().find(|w| w.ends_with('%')).map(|s| s.to_string());
        return (k.to_string(), tot);
    }
    (t.to_string(), None)
}

fn is_section(name: &str) -> Option<String> {
    for s in ["Apps", "Background processes", "Windows processes"] {
        if name == s || (name.starts_with(s) && name[s.len()..].trim_start().starts_with('(')) {
            return Some(s.to_string());
        }
    }
    None
}

fn find_headers<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
    if n.control_type == HEADER && n.children.iter().filter(|c| c.control_type == HEADER_ITEM).count() >= 2 {
        out.push(n);
    }
    for c in &n.children {
        find_headers(c, out);
    }
}

fn cell_text(n: &Node) -> String {
    if !n.name.is_empty() {
        n.name.clone()
    } else if !n.value.is_empty() {
        n.value.clone()
    } else {
        // first named descendant
        n.children.iter().map(cell_text).find(|s| !s.is_empty()).unwrap_or_default()
    }
}

fn collect_rows(n: &Node, depth: u8, in_xaml: bool, out: &mut Vec<GridRow>) {
    let xaml = in_xaml || n.framework == "XAML";
    let is_row = matches!(n.control_type, DATA_ITEM | TREE_ITEM | LIST_ITEM) && !xaml;
    if is_row {
        let mut kids: Vec<&Node> = n.children.iter().filter(|c| !matches!(c.control_type, DATA_ITEM | TREE_ITEM | LIST_ITEM)).collect();
        if kids.iter().all(|c| c.grid_item.is_some()) && !kids.is_empty() {
            kids.sort_by_key(|c| c.grid_item.map(|g| g.1).unwrap_or(0));
        }
        let cells: Vec<String> = kids.iter().map(|c| cell_text(c)).collect();
        out.push(GridRow { depth, name: n.name.clone(), control_type: n.control_type, cells, section: None, is_section_header: is_section(&n.name).is_some() });
        for c in &n.children {
            if matches!(c.control_type, DATA_ITEM | TREE_ITEM | LIST_ITEM) {
                collect_rows(c, depth + 1, xaml, out);
            }
        }
        return;
    }
    for c in &n.children {
        collect_rows(c, depth, xaml, out);
    }
}

/// Extracts the visible grid. With several headers (should not happen on one page) the one
/// with the most items wins; rows are taken from the header's grandparent subtree.
pub fn extract(root: &Node) -> Grid {
    let mut headers = Vec::new();
    find_headers(root, &mut headers);
    let mut g = Grid::default();
    let Some(h) = headers.iter().max_by_key(|h| h.children.len()).copied() else {
        collect_rows(root, 0, false, &mut g.rows);
        assign_sections(&mut g);
        return g;
    };
    for c in h.children.iter().filter(|c| c.control_type == HEADER_ITEM) {
        let raw = if c.name.is_empty() { cell_text(c) } else { c.name.clone() };
        let (col, tot) = split_header(&raw);
        if let Some(t) = tot {
            g.totals.push((col.clone(), t));
        }
        g.header_raw.push(raw);
        g.columns.push(col);
    }
    // the container: walk up from the header to the first ancestor that has rows
    let path = path_to(root, h).unwrap_or_default();
    for anc in path.iter().rev().skip(1) {
        let mut rows = Vec::new();
        collect_rows(anc, 0, false, &mut rows);
        if rows.len() >= 2 {
            g.rows = rows;
            break;
        }
    }
    assign_sections(&mut g);
    g
}

fn assign_sections(g: &mut Grid) {
    let mut cur: Option<String> = None;
    for r in g.rows.iter_mut() {
        let first = r.cells.first().cloned().unwrap_or_default();
        if let Some(s) = is_section(&r.name).or_else(|| is_section(&first)) {
            cur = Some(s);
            r.is_section_header = true;
        }
        r.section = cur.clone();
    }
}

fn path_to<'a>(root: &'a Node, target: &Node) -> Option<Vec<&'a Node>> {
    if std::ptr::eq(root, target) {
        return Some(vec![root]);
    }
    for c in &root.children {
        if let Some(mut p) = path_to(c, target) {
            p.insert(0, root);
            return Some(p);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_split() {
        assert_eq!(split_header("CPU"), ("CPU".into(), None));
        assert_eq!(split_header("5%\nCPU"), ("CPU".into(), Some("5%".into())));
        assert_eq!(split_header("Memory 42%"), ("Memory".into(), Some("42%".into())));
        assert_eq!(split_header("Memory (private working set)"), ("Memory (private working set)".into(), None));
    }

    #[test]
    fn extracts_rows_under_header() {
        let cell = |s: &str| Node { name: s.into(), control_type: 50020, ..Default::default() };
        let hi = |s: &str| Node { name: s.into(), control_type: HEADER_ITEM, ..Default::default() };
        let row = |c: &[&str]| Node { name: c[0].into(), control_type: DATA_ITEM, children: c.iter().map(|s| cell(s)).collect(), ..Default::default() };
        let header = Node { control_type: HEADER, children: vec![hi("Name"), hi("PID"), hi("5%\nCPU")], ..Default::default() };
        let list = Node {
            control_type: 50008,
            children: vec![header, row(&["Apps (1)"]), row(&["Notepad", "1234", "0.1%"]), row(&["Windows processes (1)"]), row(&["System", "4", "0%"])],
            ..Default::default()
        };
        let root = Node { control_type: 50032, children: vec![list], ..Default::default() };
        let g = extract(&root);
        assert_eq!(g.columns, vec!["Name", "PID", "CPU"]);
        assert_eq!(g.totals, vec![("CPU".to_string(), "5%".to_string())]);
        assert_eq!(g.rows.len(), 4);
        assert_eq!(g.rows[2].section.as_deref(), Some("Windows processes"));
        assert!(g.rows[2].is_section_header);
        assert_eq!(g.rows[1].cells, vec!["Notepad", "1234", "0.1%"]);
    }
}
