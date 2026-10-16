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

fn text(v: &Value) -> String {
    v.get("text").and_then(Value::as_str).unwrap_or("").to_string()
}

fn record(rep: &mut TabReport, key: String, col: &str, tm: &str, cv: &Value) {
    let clone = text(cv);
    let orig = cv.get("original").and_then(Value::as_str).map(|s| s.to_string());
    let mut v = judge(col, tm, &clone);
    if let Some(o) = &orig {
        let vo = judge(col, tm, o);
        v = match (vo, v) {
            (Verdict::Exact | Verdict::WithinTolerance, Verdict::Exact) => Verdict::Exact,
            (Verdict::Exact | Verdict::WithinTolerance, _) => Verdict::ExpectedKnownBug,
            (_, Verdict::Exact | Verdict::WithinTolerance) => Verdict::KnownBugNotReproduced,
            _ => Verdict::Mismatch,
        };
    }
    let st = rep.columns.entry(col.to_string()).or_default();
    st.compared += 1;
    match v {
        Verdict::Exact => st.exact += 1,
        Verdict::WithinTolerance => st.within += 1,
        Verdict::Mismatch => st.mismatch += 1,
        Verdict::ExpectedKnownBug => st.expected += 1,
        Verdict::KnownBugNotReproduced => st.not_reproduced += 1,
    }
    let d = CellDiff { key, column: col.to_string(), taskmgr: tm.to_string(), clone, clone_original_model: orig, verdict: v };
    match v {
        Verdict::Mismatch | Verdict::KnownBugNotReproduced => rep.diffs.push(d),
        Verdict::ExpectedKnownBug => rep.expected.push(d),
        _ => {}
    }
}

fn compare_cells(rep: &mut TabReport, key: &str, g: &Grid, cells: &[String], clone_cells: &serde_json::Map<String, Value>) {
    for (i, col) in g.columns.iter().enumerate() {
        if let (Some(tm), Some(cv)) = (cells.get(i), clone_cells.get(col)) {
            record(rep, key.to_string(), col, tm, cv);
        }
    }
}

fn header_totals(rep: &mut TabReport, g: &Grid, headers: Option<&Value>) {
    let Some(h) = headers else { return };
    for (col, tot) in &g.totals {
        if let Some(cv) = h.get(col) {
            let clone = text(cv);
            let orig = cv.get("original").and_then(Value::as_str).map(|s| s.to_string());
            let v = if tot == &clone {
                Verdict::Exact
            } else if orig.as_deref() == Some(tot.as_str()) {
                Verdict::ExpectedKnownBug
            } else if parse_num(tot).zip(parse_num(&clone)).is_some_and(|(a, b)| (a - b).abs() <= 1.0) {
                Verdict::WithinTolerance
            } else {
                Verdict::Mismatch
            };
            rep.headers.push(CellDiff { key: "header".into(), column: col.clone(), taskmgr: tot.clone(), clone, clone_original_model: orig, verdict: v });
        }
    }
}

type CloneCells<'a> = &'a serde_json::Map<String, Value>;

/// Processes page: process rows by PID, group rows by member overlap, sections per
/// top-level item.
pub fn compare_processes(tab: &str, g: &Grid, view: &Value) -> TabReport {
    use crate::grid::RowKind;
    let mut rep = TabReport { tab: tab.into(), ..Default::default() };
    let mut clone_pid: HashMap<u64, (CloneCells, String, bool)> = HashMap::new();
    let mut clone_groups: Vec<(CloneCells, String, Vec<u64>)> = Vec::new();
    for (row, sec) in flatten_processes_ref(view) {
        let Some(cells) = row.get("cells").and_then(Value::as_object) else { continue };
        let depth = row.get("depth").and_then(Value::as_u64).unwrap_or(0);
        if let Some(p) = row.get("pid").and_then(Value::as_u64) {
            clone_pid.entry(p).or_insert((cells, sec.clone(), depth == 0));
        } else {
            let members = row.get("members").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).collect()).unwrap_or_default();
            clone_groups.push((cells, sec.clone(), members));
        }
    }
    let name_of = |cells: &[String]| cells.first().cloned().unwrap_or_default();
    let mut tm_procs = 0;
    let mut tm_windows = 0;
    let mut seen = std::collections::HashSet::new();
    for r in &g.rows {
        match r.kind {
            RowKind::Process => {
                tm_procs += 1;
                let key = format!("pid {} {:?}", r.id, name_of(&r.cells));
                let Some((cells, sec, top)) = clone_pid.get(&r.id) else {
                    rep.only_in_taskmgr.push(key);
                    continue;
                };
                seen.insert(r.id);
                rep.matched_rows += 1;
                let tm_top = r.parent.is_none();
                if tm_top && r.section.as_deref() != Some(sec.as_str()) {
                    rep.section_mismatches.push(format!("{key}: Task Manager {:?}, clone {sec:?}", r.section.as_deref().unwrap_or("")));
                }
                if tm_top != *top {
                    rep.section_mismatches.push(format!(
                        "{key}: Task Manager {}, clone {}",
                        if tm_top { "top-level" } else { "in a group" },
                        if *top { "top-level" } else { "in a group" }
                    ));
                }
                compare_cells(&mut rep, &key, g, &r.cells, cells);
            }
            RowKind::Window => tm_windows += 1,
            _ => {}
        }
    }
    for r in g.rows.iter().filter(|r| r.kind == RowKind::Group) {
        let members: Vec<u64> = g.rows.iter().filter(|c| c.kind == RowKind::Process && c.parent == Some((RowKind::Group, r.id))).map(|c| c.id).collect();
        let best = clone_groups.iter().map(|(c, s, m)| (m.iter().filter(|x| members.contains(x)).count(), c, s, m)).max_by_key(|x| x.0);
        let key = format!("group {:?}", name_of(&r.cells));
        match best {
            Some((overlap, cells, sec, m)) if overlap > 0 => {
                rep.matched_rows += 1;
                if overlap != members.len() || overlap != m.len() {
                    let only_tm: Vec<_> = members.iter().filter(|x| !m.contains(x)).collect();
                    let only_cl: Vec<_> = m.iter().filter(|x| !members.contains(x)).collect();
                    rep.section_mismatches.push(format!("{key}: members differ, only Task Manager {only_tm:?}, only clone {only_cl:?}"));
                }
                if r.section.as_deref() != Some(sec.as_str()) {
                    rep.section_mismatches.push(format!("{key}: Task Manager {:?}, clone {sec:?}", r.section.as_deref().unwrap_or("")));
                }
                compare_cells(&mut rep, &key, g, &r.cells, cells);
            }
            _ => rep.only_in_taskmgr.push(format!("{key} members {members:?}")),
        }
    }
    rep.taskmgr_rows = tm_procs;
    rep.clone_rows = clone_pid.len();
    for (p, (c, _, _)) in &clone_pid {
        if !seen.contains(p) {
            rep.only_in_clone.push(format!("pid {p} {:?}", c.get("Name").map(text).unwrap_or_default()));
        }
    }
    rep.only_in_clone.sort();
    // Window and service child rows, compared by name per parent process.
    let mut tm_children: BTreeMap<(u64, &str), Vec<String>> = BTreeMap::new();
    for r in g.rows.iter().filter(|r| matches!(r.kind, RowKind::Window | RowKind::Service)) {
        if let Some((RowKind::Process, pid)) = r.parent {
            let k = if r.kind == RowKind::Window { "window" } else { "service" };
            tm_children.entry((pid, k)).or_default().push(name_of(&r.cells));
        }
    }
    let mut clone_children: BTreeMap<(u64, &str), Vec<String>> = BTreeMap::new();
    let mut last_pid = None;
    for (row, _) in flatten_processes_ref(view) {
        let kind = row.get("kind").and_then(Value::as_str).unwrap_or("Process");
        let depth = row.get("depth").and_then(Value::as_u64).unwrap_or(0);
        if kind == "Process" && depth == 0 {
            last_pid = row.get("pid").and_then(Value::as_u64);
        } else if depth == 0 {
            last_pid = None;
        }
        if kind == "Window" || kind == "Service" {
            if let Some(p) = last_pid {
                let n = row.get("cells").and_then(|c| c.get("Name")).map(text).unwrap_or_default();
                clone_children.entry((p, if kind == "Window" { "window" } else { "service" })).or_default().push(n);
            }
        }
    }
    let keys: std::collections::BTreeSet<_> = tm_children.keys().chain(clone_children.keys()).cloned().collect();
    let (mut child_ok, mut child_bad) = (0, 0);
    for k in keys {
        let mut a = tm_children.get(&k).cloned().unwrap_or_default();
        let mut b = clone_children.get(&k).cloned().unwrap_or_default();
        a.sort();
        b.sort();
        if a == b {
            child_ok += 1;
        } else {
            child_bad += 1;
            rep.section_mismatches.push(format!("pid {} {} rows: Task Manager {a:?}, clone {b:?}", k.0, k.1));
        }
    }
    rep.unmapped_columns.push(format!("{tm_windows} window rows in Task Manager; child row lists: {child_ok} match, {child_bad} differ"));
    header_totals(&mut rep, g, view.get("headers"));
    rep
}

/// Details: rows keyed by the PID column.
pub fn compare_details(tab: &str, g: &Grid, rows: &Value) -> TabReport {
    let mut rep = TabReport { tab: tab.into(), ..Default::default() };
    let mut clone: HashMap<u64, CloneCells> = HashMap::new();
    for r in rows.as_array().into_iter().flatten() {
        if let (Some(p), Some(c)) = (r.get("pid").and_then(Value::as_u64), r.get("cells").and_then(Value::as_object)) {
            clone.insert(p, c);
        }
    }
    let pid_col = g.columns.iter().position(|c| c == "PID");
    let mut seen = std::collections::HashSet::new();
    for r in &g.rows {
        rep.taskmgr_rows += 1;
        let pid = pid_col.and_then(|i| r.cells.get(i)).and_then(|s| s.trim().parse::<u64>().ok());
        let name = r.cells.first().cloned().unwrap_or_default();
        let Some(pid) = pid else {
            rep.unmapped_columns.push(format!("row {name:?} without a numeric PID"));
            continue;
        };
        let key = format!("pid {pid} {name:?}");
        let Some(c) = clone.get(&pid) else {
            rep.only_in_taskmgr.push(key);
            continue;
        };
        seen.insert(pid);
        rep.matched_rows += 1;
        compare_cells(&mut rep, &key, g, &r.cells, c);
    }
    rep.clone_rows = clone.len();
    for (p, c) in &clone {
        if !seen.contains(p) {
            rep.only_in_clone.push(format!("pid {p} {:?}", c.get("Name").map(text).unwrap_or_default()));
        }
    }
    rep.only_in_clone.sort();
    rep
}

fn flatten_processes_ref(view: &Value) -> Vec<(&Value, String)> {
    let mut out = Vec::new();
    for s in view.get("sections").and_then(Value::as_array).into_iter().flatten() {
        let sec = s.get("group").and_then(Value::as_str).unwrap_or("").to_string();
        for r in s.get("rows").and_then(Value::as_array).into_iter().flatten() {
            out.push((r, sec.clone()));
        }
    }
    out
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
            for m in r.section_mismatches.iter().take(80) {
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
            for d in ds.iter().take(25) {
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
            let _ = writeln!(s, "Only in Task Manager ({}): {}\n", r.only_in_taskmgr.len(), r.only_in_taskmgr.iter().take(40).cloned().collect::<Vec<_>>().join(", "));
        }
        if !r.only_in_clone.is_empty() {
            let _ = writeln!(s, "Only in the clone ({}): {}\n", r.only_in_clone.len(), r.only_in_clone.iter().take(40).cloned().collect::<Vec<_>>().join(", "));
        }
        if !r.unmapped_columns.is_empty() {
            let _ = writeln!(s, "Notes: {}\n", r.unmapped_columns.join("; "));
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
