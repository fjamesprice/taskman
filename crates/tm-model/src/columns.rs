//! Column catalogs and the per-tab column state the original keeps in settings.json
//! (`ListSettings.Lists[].Columns[]` for the DirectUI tabs). Values come from
//! `g_TmDefaultSettingsWithNPU` (columns.md section 5); flag bits are in columns.md section 2.

/// `TM_LIST_SETTING.Flags` bits.
pub mod flags {
    pub const HIDDEN: u32 = 0x0100_0000;
    pub const SORTED: u32 = 0x0200_0000;
    pub const UNAVAILABLE: u32 = 0x0400_0000;
    pub const SERVER_UNAVAILABLE: u32 = 0x0800_0000;
    pub const HEAT: u32 = 0x0001_0000;
    pub const LEFT: u32 = 0x0010_0000;
    /// Not offered in the header's column menu (`AtmColumnHeader::SelectColumns`).
    pub const NOT_IN_MENU: u32 = 0x0040_0000;
    /// Byte 1: kind of value, which decides the first sort direction
    /// (`AtmColumnHeader::HandleColumnHeaderClicked`).
    pub const KIND_TEXT: u32 = 0x100;
    pub const KIND_ENUM: u32 = 0x200;
    pub const KIND_NUMBER: u32 = 0x400;
    pub const KIND_PID: u32 = 0x800;
    pub const KIND_TYPE: u32 = 0x1000;
}

/// `SortDir` 0xFF is ascending (`SortAscending` class, caret up); any other value descending.
pub const SORT_ASCENDING: u8 = 0xFF;
pub const SORT_DESCENDING: u8 = 1;

#[derive(Clone, Copy, Debug)]
pub struct ColumnDef {
    /// settings.json `ColElementId` and the UI Automation id of the header item.
    pub element_id: &'static str,
    /// Key into `Row::cells`.
    pub cell: &'static str,
    /// Header string id (Taskmgr.exe.mui).
    pub header: u32,
    pub width: u32,
    pub min_width: u32,
    pub order: u32,
    pub flags: u32,
    /// Header tooltip string id, 0 when none.
    pub tooltip: u32,
}

impl ColumnDef {
    pub fn heat(&self) -> bool {
        self.flags & flags::HEAT != 0
    }
    pub fn left_aligned(&self) -> bool {
        self.flags & flags::LEFT != 0
    }
}

const fn c(element_id: &'static str, cell: &'static str, header: u32, width: u32, min_width: u32, order: u32, flags: u32, tooltip: u32) -> ColumnDef {
    ColumnDef { element_id, cell, header, width, min_width, order, flags, tooltip }
}

/// Processes tab with feature 56966776 (NPU columns), in `TM_LIST_SETTING` order.
pub const PROCESSES_NPU: [ColumnDef; 18] = [
    c("TmColFriendlyName", "Name", 37001, 234, 30, 0, 0x2500101, 0),
    c("TmColType", "Type", 37003, 150, 30, 1, 0x1101000, 0),
    c("TmColAppStatus", "Status", 37004, 120, 30, 2, 0x120201, 0),
    c("TmColPublisher", "Publisher", 37005, 150, 30, 3, 0x1100100, 0),
    c("TmColPid", "PID", 37002, 50, 30, 4, 0x1200800, 0),
    c("TmColProcessName", "Process name", 37006, 200, 30, 5, 0x1100100, 0),
    c("TmColCommandLine", "Command line", 37007, 260, 30, 6, 0x1100100, 0),
    c("TmColCPUPercent", "CPU", 37008, 73, 73, 7, 0x250400, 39001),
    c("TmColMemory", "Memory", 37009, 73, 73, 8, 0x250400, 39002),
    c("TmColDisk", "Disk", 37010, 73, 73, 9, 0x8250400, 39003),
    c("TmColNetwork", "Network", 37011, 73, 73, 10, 0x8250400, 39004),
    c("TmColGPUPercent", "GPU", 41017, 73, 73, 11, 0x9250400, 39009),
    c("TmColGpuEngineName", "GPU engine", 41018, 200, 30, 12, 0x9100100, 0),
    c("TmColPowerUsage", "Power usage", 41036, 100, 30, 15, 0x9150200, 41038),
    c("TmColPowerUsageTrend", "Power usage trend", 41037, 100, 30, 16, 0x9150200, 41039),
    c("TmColIsolation", "Isolation", 48370, 120, 30, 17, 0x9100100, 48371),
    c("TmColNpuPercent", "NPU", 48400, 73, 73, 13, 0x9250400, 48402),
    c("TmColNpuEngineName", "NPU engine", 48401, 200, 30, 14, 0x9100100, 0),
];

/// Processes tab without the NPU feature: the NPU columns don't exist and Power usage, Power
/// usage trend and Isolation take orders 13-15.
pub fn processes_catalog(npu: bool) -> Vec<ColumnDef> {
    if npu {
        return PROCESSES_NPU.to_vec();
    }
    PROCESSES_NPU
        .iter()
        .filter(|d| !d.element_id.starts_with("TmColNpu"))
        .map(|d| {
            let mut d = *d;
            if d.order >= 15 {
                d.order -= 2;
            }
            d
        })
        .collect()
}

pub use tm_settings::ListColumn as ColumnState;

/// Defaults for one column: `SortDir` 255 on Name and 0 elsewhere, `ChildColIndex` -1.
pub fn default_state(d: &ColumnDef) -> ColumnState {
    ColumnState {
        element_id: d.element_id.to_string(),
        child_col_index: -1,
        width: d.width,
        min_width: d.min_width,
        order: d.order,
        sort_dir: if d.element_id == "TmColFriendlyName" { SORT_ASCENDING as u32 } else { 0 },
        flags: d.flags,
    }
}

pub fn is_hidden(c: &ColumnState) -> bool {
    c.flags & flags::HIDDEN != 0
}
pub fn is_sorted(c: &ColumnState) -> bool {
    c.flags & flags::SORTED != 0
}
pub fn is_ascending(c: &ColumnState) -> bool {
    c.sort_dir == SORT_ASCENDING as u32
}

/// The columns of a tab: the catalog plus saved state. Saved entries are matched by
/// `ColElementId`; unknown ones are dropped and missing ones take their defaults, so a file
/// written by another build still loads.
pub fn merge_saved(catalog: &[ColumnDef], saved: Option<&[ColumnState]>) -> Vec<ColumnState> {
    let mut out: Vec<ColumnState> = catalog.iter().map(default_state).collect();
    let Some(saved) = saved else { return out };
    let mut sorted_from_file = None;
    for (i, (d, st)) in catalog.iter().zip(out.iter_mut()).enumerate() {
        if let Some(s) = saved.iter().find(|s| s.element_id == d.element_id) {
            if s.flags & flags::SORTED != 0 && sorted_from_file.is_none() {
                sorted_from_file = Some(i);
            }
            st.width = s.width.max(d.min_width);
            st.order = s.order;
            st.sort_dir = s.sort_dir;
            // Availability bits come from this machine, the rest from the file.
            let keep = flags::UNAVAILABLE | flags::SERVER_UNAVAILABLE;
            st.flags = (s.flags & !keep) | (d.flags & keep);
        }
    }
    // Exactly one sort column: the file's, else Name.
    let keep = sorted_from_file.unwrap_or(0);
    for (i, c) in out.iter_mut().enumerate() {
        if i == keep {
            c.flags |= flags::SORTED;
        } else {
            c.flags &= !flags::SORTED;
        }
    }
    // Orders must be a permutation; repair duplicates by stable position.
    let mut idx: Vec<usize> = (0..out.len()).collect();
    idx.sort_by_key(|&i| (out[i].order, i));
    for (o, i) in idx.into_iter().enumerate() {
        out[i].order = o as u32;
    }
    out
}

/// `HandleColumnHeaderClicked`: the sorted column toggles; another column becomes the sort
/// column with its kind's first direction (text, PID and Type ascending; numbers and enums
/// descending; otherwise the column's last direction). Returns the new sort column index.
pub fn click_sort(cols: &mut [ColumnState], defs: &[ColumnDef], i: usize) -> usize {
    if is_sorted(&cols[i]) {
        cols[i].sort_dir = if is_ascending(&cols[i]) { SORT_DESCENDING } else { SORT_ASCENDING } as u32;
        return i;
    }
    for c in cols.iter_mut() {
        c.flags &= !flags::SORTED;
    }
    cols[i].flags |= flags::SORTED;
    let f = defs[i].flags;
    if f & (flags::KIND_TEXT | flags::KIND_PID) != 0 {
        cols[i].sort_dir = SORT_ASCENDING as u32;
    } else if f & flags::KIND_NUMBER != 0 {
        cols[i].sort_dir = SORT_DESCENDING as u32;
    } else if f & flags::KIND_TYPE != 0 {
        cols[i].sort_dir = SORT_ASCENDING as u32;
    } else if f & flags::KIND_ENUM != 0 {
        cols[i].sort_dir = SORT_DESCENDING as u32;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_click_directions() {
        let defs = processes_catalog(true);
        let mut cols = merge_saved(&defs, None);
        assert!(is_sorted(&cols[0]) && is_ascending(&cols[0]));
        click_sort(&mut cols, &defs, 7); // CPU
        assert!(is_sorted(&cols[7]) && !is_ascending(&cols[7]) && !is_sorted(&cols[0]));
        click_sort(&mut cols, &defs, 7);
        assert!(is_ascending(&cols[7]));
        click_sort(&mut cols, &defs, 2); // Status (enum)
        assert!(!is_ascending(&cols[2]));
        click_sort(&mut cols, &defs, 4); // PID
        assert!(is_ascending(&cols[4]));
    }

    #[test]
    fn saved_state_is_merged_by_id() {
        let defs = processes_catalog(true);
        let mut saved = vec![default_state(&defs[7])];
        saved[0].width = 120;
        saved[0].flags |= flags::SORTED;
        let cols = merge_saved(&defs, Some(&saved));
        assert_eq!(cols[7].width, 120);
        assert!(is_sorted(&cols[7]) && !is_sorted(&cols[0]));
        assert_eq!(cols.len(), 18);
        let mut orders: Vec<u32> = cols.iter().map(|c| c.order).collect();
        orders.sort();
        assert_eq!(orders, (0..18).collect::<Vec<u32>>());
    }
}
