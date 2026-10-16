//! Extracts grids from a UIA snapshot of Task Manager.
//!
//! Processes page (DirectUI, observed in the first elevated run): a `Header` with automation
//! id `TmColumnHeader` whose `HeaderItem`s carry the `TmCol*` ids and, for heat-mapped
//! columns, an `Edit` child `HeatMapCumulative` with the total; sections are `Group`
//! elements `TmGroupHeader_<name>`; rows are `TreeItem` class `TmViewItemSelector` with
//! automation id `"<item flags>:<id>"` (flag 0x80000000 = group, id = aggregator; 0x40 =
//! window, id = HWND; 0x2 = process, id = PID); children sit under a `clipped` pane; cells are
//! the `TmViewRow` children with a GridItem column (the Name cell's text is its Value).
//!
//! A generic fallback (Header/HeaderItem + DataItem/TreeItem/ListItem rows) handles other
//! pages.

use crate::uia::Node;
use serde::{Deserialize, Serialize};

pub const HEADER: i32 = 50034;
pub const HEADER_ITEM: i32 = 50035;
pub const DATA_ITEM: i32 = 50029;
pub const TREE_ITEM: i32 = 50024;
pub const LIST_ITEM: i32 = 50007;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum RowKind {
    #[default]
    Process,
    Group,
    Window,
    Service,
    Other,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Grid {
    pub columns: Vec<String>,
    #[serde(default)]
    pub column_ids: Vec<String>,
    /// Header totals by column ("11%").
    pub totals: Vec<(String, String)>,
    pub rows: Vec<GridRow>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GridRow {
    pub depth: u8,
    pub name: String,
    #[serde(default)]
    pub kind: RowKind,
    /// PID, HWND or aggregator id from the automation id.
    #[serde(default)]
    pub id: u64,
    #[serde(default)]
    pub flags: u64,
    /// For rows inside a group or under a process: the parent row's (kind, id).
    #[serde(default)]
    pub parent: Option<(RowKind, u64)>,
    pub cells: Vec<String>,
    pub section: Option<String>,
    #[serde(default)]
    pub is_section_header: bool,
}

pub fn column_name(col_id: &str) -> Option<&'static str> {
    Some(match col_id {
        "TmColFriendlyName" => "Name",
        "TmColType" => "Type",
        "TmColAppStatus" => "Status",
        "TmColPublisher" => "Publisher",
        "TmColPid" => "PID",
        "TmColProcessName" => "Process name",
        "TmColCommandLine" => "Command line",
        "TmColCPUPercent" => "CPU",
        "TmColMemory" => "Memory",
        "TmColDisk" => "Disk",
        "TmColNetwork" => "Network",
        "TmColGPUPercent" => "GPU",
        "TmColGpuEngineName" => "GPU engine",
        "TmColPowerUsage" => "Power usage",
        "TmColPowerUsageTrend" => "Power usage trend",
        "TmColIsolation" => "Isolation",
        "TmColNpuPercent" => "NPU",
        "TmColNpuEngineName" => "NPU engine",
        _ => return None,
    })
}

fn find<'a>(n: &'a Node, f: &dyn Fn(&Node) -> bool) -> Option<&'a Node> {
    if f(n) {
        return Some(n);
    }
    n.children.iter().find_map(|c| find(c, f))
}

fn text_of(n: &Node) -> String {
    if !n.value.is_empty() {
        n.value.clone()
    } else {
        n.name.clone()
    }
}

/// `"<flags>:<id>"` -> (kind, id, flags).
pub fn parse_item_id(s: &str) -> Option<(RowKind, u64, u64)> {
    let (f, i) = s.split_once(':')?;
    let flags: u64 = f.parse().ok()?;
    let id: u64 = i.parse().ok()?;
    let kind = if flags & 0x8000_0000 != 0 {
        RowKind::Group
    } else if flags & 0x40 != 0 {
        RowKind::Window
    } else if flags & 0x200 != 0 && flags & 0x2 == 0 {
        RowKind::Service
    } else if flags & 0x2 != 0 {
        RowKind::Process
    } else {
        RowKind::Other
    };
    Some((kind, id, flags))
}

fn directui_rows(n: &Node, ncols: usize, depth: u8, section: &Option<String>, parent: Option<(RowKind, u64)>, out: &mut Vec<GridRow>) {
    let mut section = section.clone();
    if n.class_name == "TmGroupHeader" {
        section = Some(n.name.clone());
    }
    if n.class_name == "TmViewItemSelector" {
        let (kind, id, flags) = parse_item_id(&n.automation_id).unwrap_or((RowKind::Other, 0, 0));
        let mut cells = vec![String::new(); ncols];
        if let Some(row) = n.children.iter().find(|c| c.automation_id == "TmViewRow") {
            for c in &row.children {
                if let Some((_, col)) = c.grid_item {
                    let col = col as usize;
                    if col < ncols && cells[col].is_empty() {
                        cells[col] = text_of(c);
                    }
                }
            }
        }
        out.push(GridRow { depth, name: n.name.clone(), kind, id, flags, parent, cells, section: section.clone(), is_section_header: false });
        let me = Some((kind, id));
        for c in &n.children {
            if c.automation_id != "TmViewRow" {
                directui_rows(c, ncols, depth + 1, &section, me, out);
            }
        }
        return;
    }
    for c in &n.children {
        directui_rows(c, ncols, depth, &section, parent, out);
    }
}

pub fn extract(root: &Node) -> Grid {
    if let Some(h) = find(root, &|n| n.automation_id == "TmColumnHeader") {
        let mut g = Grid::default();
        for item in h.children.iter().filter(|c| c.control_type == HEADER_ITEM) {
            let name = column_name(&item.automation_id).map(String::from).unwrap_or_else(|| item.name.clone());
            if let Some(t) = item.children.iter().find(|c| c.automation_id == "HeatMapCumulative") {
                g.totals.push((name.clone(), text_of(t)));
            }
            g.column_ids.push(item.automation_id.clone());
            g.columns.push(name);
        }
        // rows live in the TmScrollViewer next to the header
        let view = find(root, &|n| n.class_name == "TmScrollViewer").unwrap_or(root);
        directui_rows(view, g.columns.len(), 0, &None, None, &mut g.rows);
        return g;
    }
    generic(root)
}

// ---- generic fallback ----

fn find_headers<'a>(n: &'a Node, out: &mut Vec<&'a Node>) {
    if n.control_type == HEADER && n.children.iter().filter(|c| c.control_type == HEADER_ITEM).count() >= 2 {
        out.push(n);
    }
    for c in &n.children {
        find_headers(c, out);
    }
}

fn collect_rows(n: &Node, depth: u8, out: &mut Vec<GridRow>) {
    let is_row = matches!(n.control_type, DATA_ITEM | TREE_ITEM | LIST_ITEM) && n.framework != "XAML";
    if is_row {
        let kids: Vec<&Node> = n.children.iter().filter(|c| !matches!(c.control_type, DATA_ITEM | TREE_ITEM | LIST_ITEM)).collect();
        let cells: Vec<String> = kids.iter().map(|c| text_of(c)).collect();
        out.push(GridRow { depth, name: n.name.clone(), kind: RowKind::Other, cells, ..Default::default() });
        return;
    }
    for c in &n.children {
        collect_rows(c, depth, out);
    }
}

fn generic(root: &Node) -> Grid {
    let mut headers = Vec::new();
    find_headers(root, &mut headers);
    let mut g = Grid::default();
    if let Some(h) = headers.iter().max_by_key(|h| h.children.len()) {
        g.columns = h.children.iter().filter(|c| c.control_type == HEADER_ITEM).map(|c| c.name.clone()).collect();
    }
    collect_rows(root, 0, &mut g.rows);
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_ids() {
        assert_eq!(parse_item_id("4194306:17696"), Some((RowKind::Process, 17696, 4194306)));
        assert_eq!(parse_item_id("64:66870").map(|x| x.0), Some(RowKind::Window));
        assert_eq!(parse_item_id("2147483650:18446744069414584354").map(|x| x.0), Some(RowKind::Group));
    }

    #[test]
    fn directui_extraction() {
        let cell = |col: i32, name: &str, value: &str| Node { name: name.into(), value: value.into(), grid_item: Some((0, col)), control_type: 50020, ..Default::default() };
        let row = |id: &str, cells: Vec<Node>, kids: Vec<Node>| Node {
            class_name: "TmViewItemSelector".into(),
            automation_id: id.into(),
            children: std::iter::once(Node { automation_id: "TmViewRow".into(), children: cells, ..Default::default() })
                .chain(std::iter::once(Node { automation_id: "clipped".into(), children: kids, ..Default::default() }))
                .collect(),
            ..Default::default()
        };
        let hi = |id: &str, tot: Option<&str>| Node {
            control_type: HEADER_ITEM,
            automation_id: id.into(),
            children: tot.map(|t| vec![Node { automation_id: "HeatMapCumulative".into(), name: t.into(), ..Default::default() }]).unwrap_or_default(),
            ..Default::default()
        };
        let header = Node { automation_id: "TmColumnHeader".into(), control_type: HEADER, children: vec![hi("TmColFriendlyName", None), hi("TmColAppStatus", None), hi("TmColCPUPercent", Some("11%"))], ..Default::default() };
        let child = row("4194306:42", vec![cell(0, "Name", "Firefox"), cell(1, "", "Efficiency mode"), cell(1, "Efficiency mode", ""), cell(2, "0.1%", "")], vec![]);
        let group = row("2147483650:99", vec![cell(0, "Name", "Firefox (1)"), cell(2, "0.1%", "")], vec![child]);
        let sec = Node { class_name: "TmGroupHeader".into(), name: "Apps".into(), children: vec![group], ..Default::default() };
        let view = Node { class_name: "TmScrollViewer".into(), children: vec![sec], ..Default::default() };
        let root = Node { children: vec![header, view], ..Default::default() };
        let g = extract(&root);
        assert_eq!(g.columns, vec!["Name", "Status", "CPU"]);
        assert_eq!(g.totals, vec![("CPU".to_string(), "11%".to_string())]);
        assert_eq!(g.rows.len(), 2);
        assert_eq!(g.rows[0].kind, RowKind::Group);
        assert_eq!(g.rows[1].cells, vec!["Firefox", "Efficiency mode", "0.1%"]);
        assert_eq!(g.rows[1].parent, Some((RowKind::Group, 99)));
        assert_eq!(g.rows[1].section.as_deref(), Some("Apps"));
    }
}
