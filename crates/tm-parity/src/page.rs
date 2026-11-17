//! `tm-parity page <services|users|startup|apphistory>`: the phase 5 exit criterion's automated
//! checks for one page, on the real Task Manager and the clone already open side by side on it
//! (for App history the clone started with `TM_APP_HISTORY_LIVE_ONLY=1` and both pages first
//! opened together).
//!
//! 1. Values: both apps are read twice, a refresh apart (Services through the list view, the
//!    other pages through UI Automation). Rows are matched by name (duplicates in order; Users'
//!    child rows by PID). A cell passes when it is the same text, or for numbers when the two
//!    differ by no more than the larger of the column's Processes tolerance and either app's own
//!    change between its two reads (one refresh's increment). Startup apps' impact columns are
//!    expected to differ where the original shows the StartupInfo Known bug ("Not measured",
//!    "None", "0 ms", "0 MB"). Rows only one app lists, and the order of the common rows, are
//!    reported too.
//! 2. UI Automation geometry: every element outside the rows by control type, automation id,
//!    class, name (digits masked) and rectangle relative to `TmWindow`; each row's subtree by the
//!    same properties relative to its row (ids of rows ignored: desktop and child ids follow
//!    arrival and tie order).
//!
//! Narrator and the page's commands are not automated; the report says how to run them.

use crate::grid::{self, Grid};
use crate::uia::{Node, Uia};
use serde::Serialize;
use std::collections::HashMap;
use windows::core::BSTR;
use windows::Win32::UI::Accessibility::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Page {
    Services,
    Users,
    Startup,
    AppHistory,
}

impl Page {
    fn parse(s: &str) -> Option<Page> {
        Some(match s.to_ascii_lowercase().replace([' ', '-', '_'], "").as_str() {
            "services" => Page::Services,
            "users" => Page::Users,
            "startup" | "startupapps" => Page::Startup,
            "apphistory" => Page::AppHistory,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Page::Services => "services",
            Page::Users => "users",
            Page::Startup => "startup",
            Page::AppHistory => "apphistory",
        }
    }
}

#[derive(Serialize, Default, Debug)]
pub struct CellIssue {
    pub row: String,
    pub column: String,
    pub real: String,
    pub clone: String,
}

#[derive(Serialize, Default, Debug)]
pub struct Report {
    pub page: String,
    pub rows_real: usize,
    pub rows_clone: usize,
    pub common: usize,
    pub same_order: bool,
    pub only_real: Vec<String>,
    pub only_clone: Vec<String>,
    pub cells: usize,
    pub exact: usize,
    pub within: usize,
    pub known_bug: usize,
    pub mismatches: Vec<CellIssue>,
    /// Users: numeric cells outside the tolerance (the two apps sample at different moments).
    pub outliers: Vec<CellIssue>,
    pub columns_real: Vec<String>,
    pub columns_clone: Vec<String>,
    pub layout_outside_rows: Vec<String>,
    pub layout_rows_differing: Vec<String>,
}

impl Report {
    /// Rows only one app lists fail Services and Startup apps; on Users and App history they
    /// follow processes and records arriving between the reads, so they are only reported.
    pub fn passed(&self, page: Page) -> bool {
        let rows_ok = matches!(page, Page::Users | Page::AppHistory) || (self.only_real.is_empty() && self.only_clone.is_empty());
        let outliers_ok = self.outliers.len() * 100 <= self.cells;
        rows_ok && outliers_ok && self.mismatches.is_empty() && self.columns_real == self.columns_clone && self.layout_outside_rows.is_empty() && self.layout_rows_differing.is_empty()
    }
}

/// One app's rows: key -> cells, in display order.
type Rows = Vec<(String, Vec<String>)>;

fn opt(args: &[String], k: &str) -> Option<String> {
    args.iter().position(|a| a == k).and_then(|i| args.get(i + 1)).cloned()
}

pub fn cmd_page(args: &[String]) {
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let Some(page) = args.first().and_then(|a| Page::parse(a)) else {
        eprintln!("usage: tm-parity page <services|users|startup|apphistory> [--out DIR] [--interval MS]");
        std::process::exit(2);
    };
    let interval: u64 = opt(args, "--interval").and_then(|v| v.parse().ok()).unwrap_or(1500);
    let real = crate::inspect::find_main_window("Taskmgr").expect("the real Task Manager isn't running");
    let clone = crate::inspect::find_main_window("taskman").expect("the clone isn't running");
    let u = Uia::new().expect("UI Automation");
    let read = |h| read_app(&u, h, page);
    for (h, who) in [(real, "real"), (clone, "clone")] {
        let t = tm_window(&u, h).unwrap_or_default();
        if !on_page(&t, page) {
            eprintln!("the {who} app isn't on the {} page", page.name());
            std::process::exit(2);
        }
    }
    let (r1, c1) = (read(real), read(clone));
    std::thread::sleep(std::time::Duration::from_millis(interval));
    let (r2, c2) = (read(real), read(clone));
    let mut rep = compare_values(page, &r1.0, &r2.0, &c1.0, &c2.0);
    rep.page = page.name().to_string();
    rep.columns_real = r1.1.clone();
    rep.columns_clone = c1.1.clone();
    let (lo, lr) = compare_layout(page, &r1.2, &c1.2);
    rep.layout_outside_rows = lo;
    rep.layout_rows_differing = lr;
    let ok = rep.passed(page);
    print!("{}", summary(page, &rep));
    if let Some(dir) = opt(args, "--out") {
        let dir = std::path::PathBuf::from(dir);
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join(format!("page-{}.json", page.name())), serde_json::to_string_pretty(&rep).unwrap());
        let _ = std::fs::write(dir.join(format!("page-{}.md", page.name())), summary(page, &rep));
    }
    std::process::exit(if ok { 0 } else { 1 });
}

/// (rows, column names, the TmWindow subtree).
fn read_app(u: &Uia, h: windows::Win32::Foundation::HWND, page: Page) -> (Rows, Vec<String>, Node) {
    let tree = tm_window(u, h).unwrap_or_default();
    if page == Page::Services {
        for lv in crate::listview::find_listviews(h) {
            if let Some(g) = crate::listview::read(lv) {
                if g.columns.first().map(String::as_str) == Some("Name") && g.columns.iter().any(|c| c == "Group") {
                    return (keyed(&g, page), g.columns.clone(), tree);
                }
            }
        }
        return (Vec::new(), Vec::new(), tree);
    }
    let g = grid::extract(&tree);
    // header labels without the sort state ("Name Sorted (ascending). Press Enter ...")
    let cols = g.columns.iter().map(|c| c.split(" Sorted").next().unwrap_or(c).split(". Press").next().unwrap_or(c).to_string()).collect();
    (keyed(&g, page), cols, tree)
}

/// The page's list: Services' DataGrid `svcList`, the others' DataGrid named after the page.
fn on_page(t: &Node, page: Page) -> bool {
    fn any(n: &Node, f: &dyn Fn(&Node) -> bool) -> bool {
        f(n) || n.children.iter().any(|c| any(c, f))
    }
    match page {
        Page::Services => any(t, &|n| n.automation_id == "svcList"),
        Page::Users => any(t, &|n| n.automation_id == "userstab_tables"),
        Page::Startup => any(t, &|n| n.automation_id == "startuptab_tables"),
        Page::AppHistory => any(t, &|n| n.automation_id == "apphistorytab_tables"),
    }
}

/// The `TmWindow` element's subtree (the DirectUI root, or the list page's host).
fn tm_window(u: &Uia, h: windows::Win32::Foundation::HWND) -> Option<Node> {
    unsafe {
        let win = u.element_from_hwnd(h).ok()?;
        let cond = u.uia.CreatePropertyCondition(UIA_ClassNamePropertyId, &windows::Win32::System::Variant::VARIANT::from(BSTR::from("TmWindow"))).ok()?;
        let req = u.uia.CreateCacheRequest().ok()?;
        req.SetTreeFilter(&u.uia.RawViewCondition().ok()?).ok()?;
        let el = win.FindFirstBuildCache(TreeScope_Descendants, &cond, &req).ok()?;
        u.snapshot(&el).ok().map(|s| s.0)
    }
}

/// Row keys: the name, with "#n" for its n-th repeat; Users' child rows by PID.
pub fn keyed(g: &Grid, page: Page) -> Rows {
    let mut seen: HashMap<String, usize> = HashMap::new();
    g.rows
        .iter()
        .map(|r| {
            // Startup apps by the item id, which both apps number alike (the original shows file
            // names until its list reloads); Users' child rows by PID
            let base = match page {
                Page::Users if r.depth > 0 => format!("pid {}", r.id),
                // the user row's name carries its process count
                Page::Users => format!("session {}", r.id),
                Page::Startup => format!("id {}:{}", r.flags, r.id),
                _ => r.name.clone(),
            };
            let n = seen.entry(base.clone()).or_insert(0);
            *n += 1;
            let key = if *n > 1 { format!("{base} #{n}") } else { base };
            (key, r.cells.clone())
        })
        .collect()
}

/// Startup apps' StartupInfo Known bug: the original's impact cells when its read failed.
fn known_bug(page: Page, column: &str, real: &str) -> bool {
    page == Page::Startup && matches!(column, "Startup impact" | "CPU at startup" | "Disk I/O at startup") && matches!(real, "Not measured" | "None" | "0 ms" | "0 MB")
}

/// "<name> (n)" without its count.
fn strip_count(s: &str) -> &str {
    match s.rsplit_once(" (") {
        Some((b, c)) if c.ends_with(')') && c[..c.len() - 1].chars().all(|d| d.is_ascii_digit()) => b,
        _ => s,
    }
}

/// Startup apps right after a start: the original shows the file's name and no publisher until
/// its list reloads (PLAN.md phase 5, Still differs), the clone the version resource's.
fn first_start_name(page: Page, column: &str, real: &str, clone: &str) -> bool {
    page == Page::Startup && ((column == "Name" && real.to_ascii_lowercase().ends_with(".exe")) || (column == "Publisher" && real.is_empty() && !clone.is_empty()))
}

/// The smallest step a column's text shows (CPU time in seconds, the MB columns in tenths).
fn quantum(column: &str) -> f64 {
    match column {
        "CPU time" => 1.0,
        _ => 0.1,
    }
}

pub fn compare_values(page: Page, r1: &Rows, r2: &Rows, c1: &Rows, c2: &Rows) -> Report {
    let mut rep = Report { rows_real: r1.len(), rows_clone: c1.len(), ..Default::default() };
    let idx = |rows: &Rows| -> HashMap<String, usize> { rows.iter().enumerate().map(|(i, (k, _))| (k.clone(), i)).collect() };
    let (ir2, ic1, ic2) = (idx(r2), idx(c1), idx(c2));
    let ir1 = idx(r1);
    rep.only_real = r1.iter().filter(|(k, _)| !ic1.contains_key(k)).map(|(k, _)| k.clone()).collect();
    rep.only_clone = c1.iter().filter(|(k, _)| !ir1.contains_key(k)).map(|(k, _)| k.clone()).collect();
    let order_r: Vec<&String> = r1.iter().map(|(k, _)| k).filter(|k| ic1.contains_key(*k)).collect();
    let order_c: Vec<&String> = c1.iter().map(|(k, _)| k).filter(|k| ir1.contains_key(*k)).collect();
    rep.common = order_r.len();
    rep.same_order = order_r == order_c;
    for (key, rc) in r1 {
        let Some(&ci) = ic1.get(key) else { continue };
        let cc = &c1[ci].1;
        let rc2 = ir2.get(key).map(|&i| &r2[i].1);
        let cc2 = ic2.get(key).map(|&i| &c2[i].1);
        for (j, (a, b)) in rc.iter().zip(cc.iter()).enumerate() {
            rep.cells += 1;
            let column = column_of(page, j);
            if a == b {
                rep.exact += 1;
                continue;
            }
            if known_bug(page, column, a) || first_start_name(page, column, a, b) {
                rep.known_bug += 1;
                continue;
            }
            // a user's process count ("<name> (n)") is live
            if page == Page::Users && j == 0 && strip_count(a) == strip_count(b) {
                rep.within += 1;
                continue;
            }
            if false {
                rep.known_bug += 1;
                continue;
            }
            if let (Some(x), Some(y)) = (crate::compare::parse_num(a), crate::compare::parse_num(b)) {
                let drift = |v: Option<&Vec<String>>, base: f64| v.and_then(|v| v.get(j)).and_then(|s| crate::compare::parse_num(s)).map_or(0.0, |w| (w - base).abs());
                // the Processes page's tolerances only for Users (Services and Startup apps are
                // exact, App history exact for closed apps)
                let base = if page == Page::Users { crate::compare::tolerance(column, x).unwrap_or(0.0) } else { 0.0 };
                let tol = base.max(drift(rc2, x)).max(drift(cc2, y)) + quantum(column) * 1e-6;
                // a cell moving by one refresh's increment, at least its display step
                let tol = if drift(rc2, x) > 0.0 || drift(cc2, y) > 0.0 { tol.max(quantum(column)) } else { tol };
                if (x - y).abs() <= tol {
                    rep.within += 1;
                    continue;
                }
                if page == Page::Users {
                    rep.outliers.push(CellIssue { row: key.clone(), column: column.to_string(), real: a.clone(), clone: b.clone() });
                    continue;
                }
            }
            rep.mismatches.push(CellIssue { row: key.clone(), column: column.to_string(), real: a.clone(), clone: b.clone() });
        }
    }
    rep
}

/// Column names by position, as each page shows them by default (the comparison is
/// positional; the headers are compared separately).
fn column_of(page: Page, j: usize) -> &'static str {
    let names: &[&str] = match page {
        Page::Services => &["Name", "PID", "Description", "Status", "Group"],
        Page::Users => &["User", "Status", "CPU", "Memory", "Disk", "Network", "GPU", "GPU engine"],
        Page::Startup => &["Name", "Publisher", "Status", "Startup impact", "Startup type", "Disk I/O at startup", "Running now", "Disabled time", "Command line", "CPU at startup"],
        Page::AppHistory => &["Name", "CPU time", "Network", "Notifications", "Metered network", "Non-metered network", "Downloads", "Uploads"],
    };
    names.get(j).copied().unwrap_or("")
}

/// One element as compared: type, id, class, name with digits masked, rectangle.
fn line(n: &Node, ox: i32, oy: i32, depth: usize, keep_id: bool) -> String {
    // inside rows (keep_id false) names are values, compared with the cells
    let name = if !keep_id {
        String::new()
    } else if n.name.chars().any(|c| c.is_ascii_digit()) {
        // a run of digits (with its separators) as one '#': live values change their length
        let mut out = String::new();
        let mut in_num = false;
        for c in n.name.chars() {
            if c.is_ascii_digit() || (in_num && (c == '.' || c == ',')) {
                if !in_num {
                    out.push('#');
                }
                in_num = true;
            } else {
                in_num = false;
                out.push(c);
            }
        }
        out
    } else {
        n.name.clone()
    };
    // row ids: compared through the matching (their type part follows item flags, a known
    // difference on Users)
    let id = if keep_id { n.automation_id.clone() } else if is_row(n) { String::new() } else { n.automation_id.clone() };
    // offscreen elements report an empty rectangle at the screen origin
    let r = if n.rect[2] == n.rect[0] && n.rect[3] == n.rect[1] { [0, 0, 0, 0] } else { [n.rect[0] - ox, n.rect[1] - oy, n.rect[2] - n.rect[0], n.rect[3] - n.rect[1]] };
    format!("{}{} id={} cls={} name={} rect=({},{},{},{})", " ".repeat(depth), crate::uia::control_type_name(n.control_type), id, n.class_name, name, r[0], r[1], r[2], r[3])
}

fn is_row(n: &Node) -> bool {
    matches!(n.control_type, grid::TREE_ITEM | grid::LIST_ITEM | grid::DATA_ITEM) && n.framework != "XAML"
}

/// (elements outside rows, row name -> each occurrence's subtree lines relative to the row).
fn row_key(n: &Node, page: Page) -> String {
    let num = n.automation_id.split(':').nth(1).unwrap_or("");
    match page {
        Page::Users | Page::Startup if !num.is_empty() => format!("id {num}"),
        _ => n.name.clone(),
    }
}

fn flatten(root: &Node, page: Page) -> (Vec<String>, HashMap<String, Vec<Vec<String>>>) {
    let (ox, oy) = (root.rect[0], root.rect[1]);
    let mut flat = Vec::new();
    let mut rows: HashMap<String, Vec<Vec<String>>> = HashMap::new();
    fn walk(n: &Node, depth: usize, ox: i32, oy: i32, page: Page, flat: &mut Vec<String>, rows: &mut HashMap<String, Vec<Vec<String>>>) {
        if is_row(n) {
            let mut sub = Vec::new();
            fn inner(n: &Node, depth: usize, rx: i32, ry: i32, out: &mut Vec<String>) {
                for c in &n.children {
                    // child rows are rows of their own (compared by name too)
                    if is_row(c) {
                        continue;
                    }
                    // a user's clipped pane spans its processes, whose number is live
                    if c.automation_id == "clipped" && c.rect[3] - c.rect[1] > 28 {
                        continue;
                    }
                    out.push(line(c, rx, ry, depth, false));
                    inner(c, depth + 1, rx, ry, out);
                }
            }
            // the row itself relative to TmWindow in x, its own top in y
            let mut head = line(n, ox, n.rect[1], 0, false);
            if n.rect[2] == n.rect[0] {
                head = line(n, 0, 0, 0, false);
            }
            sub.push(head);
            inner(n, 1, n.rect[0], n.rect[1], &mut sub);
            // the row's name rides as the first line (not compared, see compare_layout)
            sub.insert(0, n.name.clone());
            rows.entry(row_key(n, page)).or_default().push(sub);
            for c in &n.children {
                walk_rows_only(c, ox, oy, page, rows);
            }
            return;
        }
        flat.push(line(n, ox, oy, depth, true));
        for c in &n.children {
            walk(c, depth + 1, ox, oy, page, flat, rows);
        }
    }
    fn walk_rows_only(n: &Node, ox: i32, oy: i32, page: Page, rows: &mut HashMap<String, Vec<Vec<String>>>) {
        if is_row(n) {
            let mut dummy = Vec::new();
            walk(n, 0, ox, oy, page, &mut dummy, rows);
            return;
        }
        for c in &n.children {
            walk_rows_only(c, ox, oy, page, rows);
        }
    }
    walk(root, 0, ox, oy, page, &mut flat, &mut rows);
    (flat, rows)
}

/// The vertical scroll bar's thumb and page buttons follow the row count, and the header
/// totals' boxes their text: neither is layout.
fn live_element(l: &str) -> bool {
    l.contains("id=ScrollbarThumb") || l.contains("id=DownPageButton") || l.contains("id=UpPageButton") || l.contains("id=HeatMapCumulative")
}

/// (differences outside rows, rows whose subtree differs), the latter tolerating whole-row
/// vertical shifts inside a row's subtree (a row added while the tree was read).
pub fn compare_layout(page: Page, real: &Node, clone: &Node) -> (Vec<String>, Vec<String>) {
    let (fa, ra) = flatten(real, page);
    let (fb, rb) = flatten(clone, page);
    let fa: Vec<&String> = fa.iter().filter(|l| !live_element(l)).collect();
    let fb: Vec<&String> = fb.iter().filter(|l| !live_element(l)).collect();
    let mut outside = Vec::new();
    let n = fa.len().max(fb.len());
    for i in 0..n {
        let (a, b) = (fa.get(i), fb.get(i));
        if a != b {
            outside.push(format!("real  {}", a.map(|s| s.as_str()).unwrap_or("-")));
            outside.push(format!("clone {}", b.map(|s| s.as_str()).unwrap_or("-")));
        }
    }
    let mut rows = Vec::new();
    for (name, occ) in &ra {
        let Some(occ_b) = rb.get(name) else { continue };
        for (a, b) in occ.iter().zip(occ_b.iter()) {
            // the Name cell is as wide as its text: when the names differ (Startup apps' first
            // start) its rectangle isn't compared
            let names_differ = a.first() != b.first();
            let keep = |l: &&String| !(names_differ && l.contains("id=TmColFriendlyName"));
            let a: Vec<&String> = a.iter().skip(1).filter(keep).collect();
            let b: Vec<&String> = b.iter().skip(1).filter(keep).collect();
            if a.len() != b.len() || a.iter().zip(b.iter()).any(|(x, y)| x != y) {
                let first = a.iter().zip(b.iter()).find(|(x, y)| x != y).map(|(x, y)| format!(": real {} | clone {}", x.trim(), y.trim())).unwrap_or_else(|| format!(": {} against {} elements", a.len(), b.len()));
                rows.push(format!("{name}{first}"));
                break;
            }
        }
    }
    rows.sort();
    (outside, rows)
}

pub fn summary(page: Page, r: &Report) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    let _ = writeln!(s, "# tm-parity page {}: {}", page.name(), if r.passed(page) { "PASS" } else { "FAIL" });
    let _ = writeln!(s, "columns: {}", if r.columns_real == r.columns_clone { format!("same ({})", r.columns_real.join(", ")) } else { format!("real {:?}, clone {:?}", r.columns_real, r.columns_clone) });
    let _ = writeln!(s, "rows: real {}, clone {}, common {}, same order {}", r.rows_real, r.rows_clone, r.common, r.same_order);
    if !r.only_real.is_empty() || !r.only_clone.is_empty() {
        let _ = writeln!(s, "only in real: {:?}\nonly in clone: {:?}", r.only_real, r.only_clone);
    }
    let _ = writeln!(s, "cells: {} compared, {} exact, {} within one refresh or the Processes tolerance, {} Known bug or listed difference, {} mismatched{}", r.cells, r.exact, r.within, r.known_bug, r.mismatches.len(), if page == Page::Users { format!(", {} live outliers (up to 1 % pass)", r.outliers.len()) } else { String::new() });
    for m in r.outliers.iter().take(5) {
        let _ = writeln!(s, "  outlier {} / {}: real {:?}, clone {:?}", m.row, m.column, m.real, m.clone);
    }
    for m in r.mismatches.iter().take(20) {
        let _ = writeln!(s, "  {} / {}: real {:?}, clone {:?}", m.row, m.column, m.real, m.clone);
    }
    let _ = writeln!(s, "UI Automation outside rows: {}", if r.layout_outside_rows.is_empty() { "same".to_string() } else { format!("{} lines differ", r.layout_outside_rows.len() / 2) });
    for l in r.layout_outside_rows.iter().take(20) {
        let _ = writeln!(s, "  {l}");
    }
    let _ = writeln!(s, "UI Automation rows: {}", if r.layout_rows_differing.is_empty() { "same".to_string() } else { format!("{} differ", r.layout_rows_differing.len()) });
    for l in r.layout_rows_differing.iter().take(8) {
        let _ = writeln!(s, "  {l}");
    }
    let _ = writeln!(s, "not automated: Narrator (start narrator, drive both apps, re\\scripts\\narrator-recap.ps1), keys (tm-parity keys), the page's commands (tm-parity test-service for Services; dummy Run key and Startup folder entries for Startup apps)");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(v: &[(&str, &[&str])]) -> Rows {
        v.iter().map(|(k, c)| (k.to_string(), c.iter().map(|s| s.to_string()).collect())).collect()
    }

    #[test]
    fn values_within_one_refresh() {
        let r1 = rows(&[("Firefox", &["Firefox", "0:00:10", "5.0 MB"]), ("Calculator", &["Calculator", "0:00:00", "0 MB"])]);
        let r2 = rows(&[("Firefox", &["Firefox", "0:00:12", "5.1 MB"]), ("Calculator", &["Calculator", "0:00:00", "0 MB"])]);
        let c1 = rows(&[("Firefox", &["Firefox", "0:00:11", "5.1 MB"]), ("Calculator", &["Calculator", "0:00:00", "0.1 MB"])]);
        let rep = compare_values(Page::AppHistory, &r1, &r2, &c1, &c1);
        assert_eq!(rep.common, 2);
        assert!(rep.same_order);
        // Firefox moved in the original between its reads: both cells within; Calculator's
        // network didn't move in either app, so 0 against 0.1 is a mismatch
        assert_eq!(rep.within, 2);
        assert_eq!(rep.mismatches.len(), 1);
        assert_eq!(rep.mismatches[0].row, "Calculator");
    }

    #[test]
    fn startup_known_bug_and_missing_rows() {
        let r = rows(&[("Steam", &["Steam", "Valve", "Enabled", "Not measured"]), ("Old", &["Old", "", "Disabled", "None"])]);
        let c = rows(&[("Steam", &["Steam", "Valve", "Enabled", "High"])]);
        let rep = compare_values(Page::Startup, &r, &r, &c, &c);
        assert_eq!(rep.known_bug, 1);
        assert_eq!(rep.only_real, vec!["Old".to_string()]);
        assert!(!rep.passed(Page::Startup));
        assert!(rep.mismatches.is_empty());
    }

    #[test]
    fn repeated_names_get_numbered_keys() {
        let mut g = Grid::default();
        for n in ["bash.exe", "bash.exe", "dwm.exe"] {
            g.rows.push(crate::grid::GridRow { name: n.into(), cells: vec![n.into()], ..Default::default() });
        }
        let k: Vec<String> = keyed(&g, Page::AppHistory).into_iter().map(|r| r.0).collect();
        assert_eq!(k, vec!["bash.exe", "bash.exe #2", "dwm.exe"]);
    }

    #[test]
    fn layout_ignores_row_ids_and_live_scroll_parts() {
        let el = |ct: i32, id: &str, name: &str, r: [i32; 4], kids: Vec<Node>| Node { control_type: ct, automation_id: id.into(), name: name.into(), rect: r, children: kids, ..Default::default() };
        let tree = |id: &str, thumb: i32| {
            el(50033, "", "", [100, 100, 900, 900], vec![
                el(50024, id, "Calculator", [100, 150, 900, 178], vec![el(50020, "TmColFriendlyName", "Name", [150, 150, 200, 178], vec![])]),
                el(50027, "ScrollbarThumb", "Position", [880, 150, 897, 150 + thumb], vec![]),
            ])
        };
        let (o, r) = compare_layout(Page::AppHistory, &tree("2:10", 200), &tree("2:11", 180));
        assert!(o.is_empty(), "{o:?}");
        assert!(r.is_empty(), "{r:?}");
    }
}
