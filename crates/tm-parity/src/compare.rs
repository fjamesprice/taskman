//! Per-cell comparison of a Task Manager grid with the matching tmcli view.

use crate::grid::Grid;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Verdict {
    Exact,
    WithinTolerance,
    Mismatch,
    /// The real app shows what our model of its Known bug predicts; the clone shows the fix.
    ExpectedKnownBug,
    /// A Known-bug cell where the real app shows the clone's (fixed) value.
    KnownBugNotReproduced,
}

#[derive(Clone, Debug, Serialize)]
pub struct CellDiff {
    pub key: String,
    pub column: String,
    pub taskmgr: String,
    pub clone: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clone_original_model: Option<String>,
    pub verdict: Verdict,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ColumnStats {
    pub compared: u32,
    pub exact: u32,
    pub within: u32,
    pub mismatch: u32,
    pub expected: u32,
    pub not_reproduced: u32,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct TabReport {
    pub tab: String,
    pub taskmgr_rows: usize,
    pub clone_rows: usize,
    pub matched_rows: usize,
    pub only_in_taskmgr: Vec<String>,
    pub only_in_clone: Vec<String>,
    pub columns: BTreeMap<String, ColumnStats>,
    pub diffs: Vec<CellDiff>,
    pub expected: Vec<CellDiff>,
    pub headers: Vec<CellDiff>,
    pub section_mismatches: Vec<String>,
    pub unmapped_columns: Vec<String>,
}

/// Numeric value of a displayed cell: strips %, units, " K", group separators.
pub fn parse_num(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || t == "-" {
        return None;
    }
    let mut t = t.to_string();
    for u in [" MB/s", " Mbps", " MB", " GB", " K", "%", " ms"] {
        if let Some(x) = t.strip_suffix(u) {
            t = x.to_string();
        }
    }
    let t: String = t.chars().filter(|c| *c != ',' && !c.is_whitespace()).collect();
    if let Some((h, rest)) = t.split_once(':') {
        // h:mm:ss
        let parts: Vec<&str> = std::iter::once(h).chain(rest.split(':')).collect();
        if parts.len() == 3 {
            let v: Vec<f64> = parts.iter().filter_map(|p| p.parse().ok()).collect();
            if v.len() == 3 {
                return Some(v[0] * 3600.0 + v[1] * 60.0 + v[2]);
            }
        }
    }
    t.parse().ok()
}

/// Tolerance per column. Returns None for text columns (exact match only).
pub fn tolerance(column: &str, a: f64) -> Option<f64> {
    Some(match column {
        "CPU" | "GPU" | "NPU" | "CPU utility" | "Cycle" => 1.0,
        "Memory" => 0.1 + 1e-9,
        "Disk" | "Network" => (0.05 * a.abs()).max(0.1 + 1e-9),
        "CPU time" => 1.0,
        c if c.contains("working set") || c.contains("memory") || c == "Commit size" || c == "Paged pool" || c == "NP pool" => {
            (a.abs() * 0.002).max(4.0)
        }
        "Handles" | "Threads" | "User objects" | "GDI objects" => (a.abs() * 0.01).max(2.0),
        "Page faults" | "PF Delta" | "I/O reads" | "I/O writes" | "I/O other" | "I/O read bytes" | "I/O write bytes" | "I/O other bytes" => {
            (a.abs() * 0.01).max(10.0)
        }
        "PID" | "Session ID" => 0.0,
        _ => return None,
    })
}

fn judge(column: &str, tm: &str, clone: &str) -> Verdict {
    if tm == clone || tm.trim() == clone.trim() {
        return Verdict::Exact;
    }
    if let (Some(a), Some(b)) = (parse_num(tm), parse_num(clone)) {
        if let Some(tol) = tolerance(column, a) {
            if (a - b).abs() <= tol {
                return Verdict::WithinTolerance;
            }
        }
    }
    Verdict::Mismatch
}

struct CloneRow<'a> {
    cells: &'a serde_json::Map<String, Value>,
    section: String,
}

fn cell<'a>(c: &'a serde_json::Map<String, Value>, k: &str) -> Option<&'a Value> {
    c.get(k)
}

fn text(v: &Value) -> String {
    v.get("text").and_then(Value::as_str).unwrap_or("").to_string()
}

/// Key for matching rows: PID when the grid has a PID column with a number, otherwise the
/// Name text (group rows).
fn tm_key(columns: &[String], cells: &[String]) -> Option<String> {
    let get = |n: &str| columns.iter().position(|c| c == n).and_then(|i| cells.get(i));
    if let Some(p) = get("PID") {
        if p.trim().parse::<u32>().is_ok() {
            return Some(format!("pid:{}", p.trim()));
        }
    }
    get("Name").map(|n| format!("name:{n}"))
}

pub fn compare_grid(tab: &str, g: &Grid, clone_rows: &[(Value, String)], headers: Option<&Value>) -> TabReport {
    let mut rep = TabReport { tab: tab.into(), ..Default::default() };
    let rows: Vec<_> = g.rows.iter().filter(|r| !r.is_section_header && r.cells.len() == g.columns.len() && !r.cells.is_empty()).collect();
    rep.taskmgr_rows = rows.len();
    for r in g.rows.iter().filter(|r| !r.is_section_header && r.cells.len() != g.columns.len()) {
        rep.unmapped_columns.push(format!("row {:?}: {} cells for {} columns", r.name, r.cells.len(), g.columns.len()));
    }
    rep.unmapped_columns.truncate(20);
    let mut clone_by_key: HashMap<String, CloneRow> = HashMap::new();
    for (row, section) in clone_rows {
        let Some(cells) = row.get("cells").and_then(Value::as_object) else { continue };
        let pid = row.get("pid").and_then(Value::as_u64);
        let key = match pid {
            Some(p) => format!("pid:{p}"),
            None => format!("name:{}", cell(cells, "Name").map(text).unwrap_or_default()),
        };
        clone_by_key.entry(key).or_insert(CloneRow { cells, section: section.clone() });
    }
    rep.clone_rows = clone_by_key.len();
    let mut seen = std::collections::HashSet::new();
    for r in &rows {
        let Some(key) = tm_key(&g.columns, &r.cells) else { continue };
        let Some(c) = clone_by_key.get(&key) else {
            rep.only_in_taskmgr.push(format!("{key} {:?}", r.cells.first().cloned().unwrap_or_default()));
            continue;
        };
        seen.insert(key.clone());
        rep.matched_rows += 1;
        if let Some(sec) = &r.section {
            if !c.section.is_empty() && &c.section != sec {
                rep.section_mismatches.push(format!("{key} {:?}: taskmgr {sec}, clone {}", r.cells.first().cloned().unwrap_or_default(), c.section));
            }
        }
        for (i, col) in g.columns.iter().enumerate() {
            let Some(cv) = cell(c.cells, col) else { continue };
            let tm = &r.cells[i];
            let clone = text(cv);
            let orig = cv.get("original").and_then(Value::as_str).map(|s| s.to_string());
            let mut v = judge(col, tm, &clone);
            if let Some(o) = &orig {
                let vo = judge(col, tm, o);
                v = match (vo, v) {
                    (Verdict::Exact | Verdict::WithinTolerance, Verdict::Mismatch) => Verdict::ExpectedKnownBug,
                    (Verdict::Exact | Verdict::WithinTolerance, _) => Verdict::ExpectedKnownBug,
                    (_, Verdict::Exact | Verdict::WithinTolerance) => Verdict::KnownBugNotReproduced,
                    _ => Verdict::Mismatch,
                };
            }
            let st = rep.columns.entry(col.clone()).or_default();
            st.compared += 1;
            match v {
                Verdict::Exact => st.exact += 1,
                Verdict::WithinTolerance => st.within += 1,
                Verdict::Mismatch => st.mismatch += 1,
                Verdict::ExpectedKnownBug => st.expected += 1,
                Verdict::KnownBugNotReproduced => st.not_reproduced += 1,
            }
            let d = CellDiff { key: format!("{key} {:?}", r.cells.first().cloned().unwrap_or_default()), column: col.clone(), taskmgr: tm.clone(), clone, clone_original_model: orig, verdict: v };
            match v {
                Verdict::Mismatch | Verdict::KnownBugNotReproduced => rep.diffs.push(d),
                Verdict::ExpectedKnownBug => rep.expected.push(d),
                _ => {}
            }
        }
    }
    for k in clone_by_key.keys() {
        if !seen.contains(k) {
            rep.only_in_clone.push(k.clone());
        }
    }
    rep.only_in_clone.sort();
    if let Some(h) = headers {
        for (col, tot) in &g.totals {
            if let Some(cv) = h.get(col) {
                let clone = text(cv);
                let orig = cv.get("original").and_then(Value::as_str).map(|s| s.to_string());
                let mut v = judge("CPU", tot, &clone);
                if v != Verdict::Exact {
                    v = if parse_num(tot) == parse_num(&clone) { Verdict::Exact } else { v };
                }
                if let Some(o) = &orig {
                    if judge("CPU", tot, o) == Verdict::Exact && v != Verdict::Exact {
                        v = Verdict::ExpectedKnownBug;
                    }
                }
                rep.headers.push(CellDiff { key: "header".into(), column: col.clone(), taskmgr: tot.clone(), clone, clone_original_model: orig, verdict: v });
            }
        }
    }
    rep
}

/// Flattens the tmcli Processes view into (row, section) pairs.
pub fn flatten_processes(view: &Value) -> Vec<(Value, String)> {
    let mut out = Vec::new();
    for s in view.get("sections").and_then(Value::as_array).into_iter().flatten() {
        let sec = s.get("group").and_then(Value::as_str).unwrap_or("").to_string();
        for r in s.get("rows").and_then(Value::as_array).into_iter().flatten() {
            out.push((r.clone(), sec.clone()));
        }
    }
    out
}

pub fn flatten_details(rows: &Value) -> Vec<(Value, String)> {
    rows.as_array().into_iter().flatten().map(|r| (r.clone(), String::new())).collect()
}

pub fn markdown(reps: &[TabReport]) -> String {
    use std::fmt::Write;
    let mut s = String::new();
    for r in reps {
        let _ = writeln!(s, "## {}\n", r.tab);
        let _ = writeln!(
            s,
            "Rows: Task Manager {}, clone {}, matched {}, only in Task Manager {}, only in clone {}.\n",
            r.taskmgr_rows,
            r.clone_rows,
            r.matched_rows,
            r.only_in_taskmgr.len(),
            r.only_in_clone.len()
        );
        if !r.headers.is_empty() {
            let _ = writeln!(s, "Header totals:\n");
            for h in &r.headers {
                let _ = writeln!(s, "- {}: Task Manager {}, clone {} ({:?})", h.column, h.taskmgr, h.clone, h.verdict);
            }
            let _ = writeln!(s);
        }
        let _ = writeln!(s, "| Column | Compared | Exact | Within tolerance | Mismatch | Known bug (expected) | Known bug not reproduced |\n|---|---|---|---|---|---|---|");
        for (c, st) in &r.columns {
            let _ = writeln!(s, "| {c} | {} | {} | {} | {} | {} | {} |", st.compared, st.exact, st.within, st.mismatch, st.expected, st.not_reproduced);
        }
        let _ = writeln!(s);
        if !r.section_mismatches.is_empty() {
            let _ = writeln!(s, "Group (Apps / Background / Windows) mismatches: {}\n", r.section_mismatches.len());
            for m in r.section_mismatches.iter().take(40) {
                let _ = writeln!(s, "- {m}");
            }
            let _ = writeln!(s);
        }
        let mut by_col: BTreeMap<&str, Vec<&CellDiff>> = BTreeMap::new();
        for d in &r.diffs {
            by_col.entry(&d.column).or_default().push(d);
        }
        for (c, ds) in by_col {
            let _ = writeln!(s, "Mismatches in {c} ({}):\n", ds.len());
            for d in ds.iter().take(15) {
                let _ = writeln!(s, "- {}: Task Manager {:?}, clone {:?}{}", d.key, d.taskmgr, d.clone, d.clone_original_model.as_ref().map(|o| format!(", original model {o:?}")).unwrap_or_default());
            }
            let _ = writeln!(s);
        }
        if !r.expected.is_empty() {
            let _ = writeln!(s, "Expected differences (Known bugs): {}\n", r.expected.len());
            for d in r.expected.iter().take(20) {
                let _ = writeln!(s, "- {} {}: Task Manager {:?}, clone {:?}", d.key, d.column, d.taskmgr, d.clone);
            }
            let _ = writeln!(s);
        }
        if !r.only_in_taskmgr.is_empty() {
            let _ = writeln!(s, "Only in Task Manager: {}\n", r.only_in_taskmgr.iter().take(40).cloned().collect::<Vec<_>>().join(", "));
        }
        if !r.unmapped_columns.is_empty() {
            let _ = writeln!(s, "Rows whose cell count does not match the header: {}\n", r.unmapped_columns.join("; "));
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_judge() {
        assert_eq!(parse_num("12.3%"), Some(12.3));
        assert_eq!(parse_num("1,234.5 MB"), Some(1234.5));
        assert_eq!(parse_num("12,345 K"), Some(12345.0));
        assert_eq!(parse_num("0:01:23"), Some(83.0));
        assert_eq!(parse_num("07 "), Some(7.0));
        assert_eq!(judge("CPU", "1.2%", "1.9%"), Verdict::WithinTolerance);
        assert_eq!(judge("CPU", "1.2%", "2.9%"), Verdict::Mismatch);
        assert_eq!(judge("Memory", "10.0 MB", "10.1 MB"), Verdict::WithinTolerance);
        assert_eq!(judge("Memory", "10.0 MB", "10.2 MB"), Verdict::Mismatch);
        assert_eq!(judge("Description", "a", "b"), Verdict::Mismatch);
    }
}
