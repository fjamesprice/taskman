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
    /// `ChildColIndex` default: 0 on Name, the column's own index on the Users tab's resource
    /// columns (observed in settings.json), -1 elsewhere.
    pub child: i64,
}

impl ColumnDef {
    pub fn heat(&self) -> bool {
        self.flags & flags::HEAT != 0
    }
    pub fn left_aligned(&self) -> bool {
        self.flags & flags::LEFT != 0
    }
}

#[allow(clippy::too_many_arguments)]
const fn c(element_id: &'static str, cell: &'static str, header: u32, width: u32, min_width: u32, order: u32, flags: u32, tooltip: u32) -> ColumnDef {
    let child = if order == 0 { 0 } else { -1 };
    ColumnDef { element_id, cell, header, width, min_width, order, flags, tooltip, child }
}

/// A Users column whose `ChildColIndex` is its own index.
#[allow(clippy::too_many_arguments)]
const fn u(element_id: &'static str, cell: &'static str, header: u32, width: u32, min_width: u32, order: u32, flags: u32, tooltip: u32) -> ColumnDef {
    ColumnDef { element_id, cell, header, width, min_width, order, flags, tooltip, child: order as i64 }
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

/// Users tab with feature 56966776, in `TM_LIST_SETTING` order (`g_TmDefaultSettingsWithNPU`,
/// columns.md "Users"; minimum widths as the original writes them to settings.json). The
/// resource columns' `ChildColIndex` is their own index (observed in settings.json).
pub const USERS_NPU: [ColumnDef; 13] = [
    c("TmColFriendlyName", "Name", 37022, 215, 30, 0, 0x2500101, 0),
    c("TmColSessionID", "ID", 37019, 45, 30, 1, 0x1200400, 0),
    c("TmColSessionType", "Session", 37021, 100, 30, 2, 0x1100100, 0),
    c("TmColClientName", "Client name", 37020, 100, 30, 3, 0x1100100, 0),
    c("TmColUsersStatus", "Status", 37004, 120, 30, 4, 0x100201, 0),
    u("TmColCPUPercent", "CPU", 37008, 73, 73, 5, 0x210401, 39001),
    u("TmColMemory", "Memory", 37009, 73, 73, 6, 0x210401, 39002),
    u("TmColDisk", "Disk", 37010, 73, 73, 7, 0x8210401, 39003),
    u("TmColNetwork", "Network", 37011, 73, 73, 8, 0x8210401, 39004),
    u("TmColGPUPercent", "GPU", 41017, 73, 73, 9, 0x9210401, 39009),
    u("TmColGpuEngineName", "GPU engine", 41018, 100, 73, 10, 0x9100100, 0),
    u("TmColNpuPercent", "NPU", 48400, 73, 73, 11, 0x9210401, 48402),
    u("TmColNpuEngineName", "NPU engine", 48401, 100, 73, 12, 0x9100100, 0),
];

/// Users tab without the NPU feature: the two NPU columns don't exist (they are last).
pub fn users_catalog(npu: bool) -> Vec<ColumnDef> {
    USERS_NPU.iter().filter(|d| npu || !d.element_id.starts_with("TmColNpu")).copied().collect()
}

/// A Startup apps column: `ChildColIndex` is its own index when flag bit 0 is set, -1
/// otherwise (observed in settings.json: Name 0, Publisher 1, Status -1, Startup impact 3, ...).
#[allow(clippy::too_many_arguments)]
const fn st(element_id: &'static str, cell: &'static str, header: u32, width: u32, order: u32, flags: u32, tooltip: u32) -> ColumnDef {
    let child = if flags & 1 != 0 { order as i64 } else { -1 };
    ColumnDef { element_id, cell, header, width, min_width: 30, order, flags, tooltip, child }
}

/// Startup apps tab (`g_TmDefaultSettings`, columns.md "Startup apps"), in `TM_LIST_SETTING`
/// order. The cell keys are the tab's own: the grid treats "Status" as the Processes status.
pub const STARTUP: [ColumnDef; 10] = [
    st("TmColFriendlyName", "Name", 37001, 215, 0, 0x2500101, 0),
    st("TmColPublisher", "Publisher", 37005, 150, 1, 0x100101, 0),
    st("TmColStartupStatus", "Startup status", 37004, 100, 2, 0x100200, 0),
    st("TmColStartupImpact", "Startup impact", 37012, 100, 3, 0x100201, 39005),
    st("TmColStartupType", "Startup type", 37013, 100, 4, 0x1100100, 0),
    st("TmColStartupDiskIO", "Disk I/O at startup", 37014, 50, 5, 0x1200401, 39006),
    st("TmColStartupCPU", "CPU at startup", 37015, 50, 6, 0x1200401, 39007),
    st("TmColRunningNow", "Running now", 37016, 70, 7, 0x1100101, 0),
    st("TmColDisabledTime", "Disabled time", 37017, 100, 8, 0x1100100, 0),
    st("TmColCommandLine", "Command line", 37007, 260, 9, 0x1100101, 0),
];

pub fn startup_catalog() -> Vec<ColumnDef> {
    STARTUP.to_vec()
}

/// App history tab (`g_TmDefaultSettings`, columns.md "App history"), in `TM_LIST_SETTING`
/// order; `ChildColIndex` follows flag bit 0 as on Startup apps (observed in settings.json: Name
/// 0, the others -1). CPU time, Network, Metered network and Notifications are heat-mapped by
/// level (`_AdjustHeatMaps`).
pub const APP_HISTORY: [ColumnDef; 8] = [
    st("TmColFriendlyName", "Name", 37040, 198, 0, 0x2500101, 0),
    st("TmColProcessorCycles", "CPU time", 37041, 107, 1, 0x250400, 33457),
    st("TmColNetworkTotal", "Network", 37042, 107, 2, 0x250400, 33458),
    st("TmColNetworkCosted", "Metered network", 37044, 107, 3, 0x1250400, 33459),
    st("TmColNetworkNotifications", "Notifications", 37043, 107, 4, 0x250400, 33460),
    st("TmColNetworkUncosted", "Non-metered network", 37045, 160, 5, 0x1200400, 33461),
    st("TmColNetworkDownstream", "Downloads", 37046, 125, 6, 0x1200400, 33462),
    st("TmColNetworkUpstream", "Uploads", 37047, 125, 7, 0x1200400, 33463),
];

pub fn app_history_catalog() -> Vec<ColumnDef> {
    APP_HISTORY.to_vec()
}

pub use tm_settings::ListColumn as ColumnState;

/// Defaults for one column: `SortDir` 255 on Name and 0 elsewhere, `ChildColIndex` -1.
pub fn default_state(d: &ColumnDef) -> ColumnState {
    ColumnState {
        element_id: d.element_id.to_string(),
        child_col_index: d.child,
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
    fn startup_child_indexes_follow_flag_bit_0() {
        let c: Vec<i64> = startup_catalog().iter().map(|d| d.child).collect();
        assert_eq!(c, [0, 1, -1, 3, -1, 5, 6, 7, -1, 9]);
    }

    #[test]
    fn app_history_defaults() {
        let defs = app_history_catalog();
        let c: Vec<i64> = defs.iter().map(|d| d.child).collect();
        assert_eq!(c, [0, -1, -1, -1, -1, -1, -1, -1]);
        // columns.md "Needs screenshot check" 3: Name, CPU time, Network and Notifications show
        let shown: Vec<&str> = defs.iter().filter(|d| d.flags & flags::HIDDEN == 0).map(|d| d.cell).collect();
        assert_eq!(shown, ["Name", "CPU time", "Network", "Notifications"]);
        let heat: Vec<&str> = defs.iter().filter(|d| d.heat()).map(|d| d.cell).collect();
        assert_eq!(heat, ["CPU time", "Network", "Metered network", "Notifications"]);
    }

    #[test]
    fn users_catalog_without_npu() {
        let defs = users_catalog(false);
        assert_eq!(defs.len(), 11);
        assert_eq!(users_catalog(true).len(), 13);
        // header "User", default columns: User, Status, CPU, Memory, Disk, Network
        assert_eq!(defs[0].header, 37022);
        let cols = merge_saved(&defs, None);
        let shown: Vec<&str> = defs.iter().zip(&cols).filter(|(_, c)| !is_hidden(c)).map(|(d, _)| d.element_id).collect();
        assert_eq!(shown, ["TmColFriendlyName", "TmColUsersStatus", "TmColCPUPercent", "TmColMemory", "TmColDisk", "TmColNetwork"]);
        // ChildColIndex as the original writes it
        assert_eq!(cols[0].child_col_index, 0);
        assert_eq!(cols[1].child_col_index, -1);
        assert_eq!(cols[5].child_col_index, 5);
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

/// Details columns in bit order (columns.md section 5, IsolationWithNpu layout): header string,
/// LVCOLUMN cx, the settings width default, right alignment, data flags (the high nibble is the
/// sort kind: 1 text, 2 number or enum, 4 PID) and tooltip id.
#[derive(Clone, Copy, Debug)]
pub struct DetailsColumnDef {
    pub bit: u32,
    pub cell: &'static str,
    pub header: u32,
    pub lv_cx: u32,
    pub width: u32,
    pub right: bool,
    pub data_flags: u32,
    pub tooltip: u32,
}

pub const DETAILS: [DetailsColumnDef; 56] = [
    DetailsColumnDef { bit: 0, cell: crate::views::DETAILS_COLUMNS[0], header: 32003, lv_cx: 145, width: 100, right: false, data_flags: 0x10000000, tooltip: 0 },
    DetailsColumnDef { bit: 1, cell: crate::views::DETAILS_COLUMNS[1], header: 32051, lv_cx: 180, width: 100, right: false, data_flags: 0x10004000, tooltip: 0 },
    DetailsColumnDef { bit: 2, cell: crate::views::DETAILS_COLUMNS[2], header: 32004, lv_cx: 50, width: 50, right: false, data_flags: 0x40000000, tooltip: 33402 },
    DetailsColumnDef { bit: 3, cell: crate::views::DETAILS_COLUMNS[3], header: 32035, lv_cx: 100, width: 80, right: false, data_flags: 0x22000000, tooltip: 33435 },
    DetailsColumnDef { bit: 4, cell: crate::views::DETAILS_COLUMNS[4], header: 32005, lv_cx: 80, width: 80, right: false, data_flags: 0x10000000, tooltip: 0 },
    DetailsColumnDef { bit: 5, cell: crate::views::DETAILS_COLUMNS[5], header: 32006, lv_cx: 100, width: 50, right: false, data_flags: 0x20000000, tooltip: 0 },
    DetailsColumnDef { bit: 6, cell: crate::views::DETAILS_COLUMNS[6], header: 32050, lv_cx: 100, width: 50, right: false, data_flags: 0x10004000, tooltip: 33439 },
    DetailsColumnDef { bit: 7, cell: crate::views::DETAILS_COLUMNS[7], header: 32007, lv_cx: 40, width: 40, right: true, data_flags: 0x20020000, tooltip: 33405 },
    DetailsColumnDef { bit: 8, cell: crate::views::DETAILS_COLUMNS[8], header: 48336, lv_cx: 100, width: 40, right: true, data_flags: 0xa0000000, tooltip: 48337 },
    DetailsColumnDef { bit: 9, cell: crate::views::DETAILS_COLUMNS[9], header: 32008, lv_cx: 100, width: 80, right: true, data_flags: 0x24040000, tooltip: 33406 },
    DetailsColumnDef { bit: 10, cell: crate::views::DETAILS_COLUMNS[10], header: 32009, lv_cx: 60, width: 60, right: true, data_flags: 0x20800000, tooltip: 33407 },
    DetailsColumnDef { bit: 11, cell: crate::views::DETAILS_COLUMNS[11], header: 32010, lv_cx: 80, width: 80, right: true, data_flags: 0x24080000, tooltip: 33408 },
    DetailsColumnDef { bit: 12, cell: crate::views::DETAILS_COLUMNS[12], header: 32011, lv_cx: 100, width: 80, right: true, data_flags: 0x24080000, tooltip: 33409 },
    DetailsColumnDef { bit: 13, cell: crate::views::DETAILS_COLUMNS[13], header: 32012, lv_cx: 50, width: 50, right: true, data_flags: 0x24080000, tooltip: 33410 },
    DetailsColumnDef { bit: 14, cell: crate::views::DETAILS_COLUMNS[14], header: 32013, lv_cx: 80, width: 80, right: true, data_flags: 0x24080000, tooltip: 33411 },
    DetailsColumnDef { bit: 15, cell: crate::views::DETAILS_COLUMNS[15], header: 32014, lv_cx: 80, width: 80, right: true, data_flags: 0x24080000, tooltip: 33412 },
    DetailsColumnDef { bit: 16, cell: crate::views::DETAILS_COLUMNS[16], header: 32015, lv_cx: 100, width: 80, right: true, data_flags: 0x24080000, tooltip: 33413 },
    DetailsColumnDef { bit: 17, cell: crate::views::DETAILS_COLUMNS[17], header: 32016, lv_cx: 100, width: 80, right: true, data_flags: 0x24080000, tooltip: 33414 },
    DetailsColumnDef { bit: 18, cell: crate::views::DETAILS_COLUMNS[18], header: 32017, lv_cx: 100, width: 80, right: true, data_flags: 0x24080000, tooltip: 33415 },
    DetailsColumnDef { bit: 19, cell: crate::views::DETAILS_COLUMNS[19], header: 32018, lv_cx: 100, width: 80, right: true, data_flags: 0x24080000, tooltip: 33416 },
    DetailsColumnDef { bit: 20, cell: crate::views::DETAILS_COLUMNS[20], header: 32019, lv_cx: 100, width: 80, right: true, data_flags: 0x24800000, tooltip: 33417 },
    DetailsColumnDef { bit: 21, cell: crate::views::DETAILS_COLUMNS[21], header: 32020, lv_cx: 40, width: 40, right: true, data_flags: 0x24000000, tooltip: 33418 },
    DetailsColumnDef { bit: 22, cell: crate::views::DETAILS_COLUMNS[22], header: 32021, lv_cx: 100, width: 80, right: true, data_flags: 0x22000000, tooltip: 33419 },
    DetailsColumnDef { bit: 23, cell: crate::views::DETAILS_COLUMNS[23], header: 32022, lv_cx: 35, width: 35, right: true, data_flags: 0x20400000, tooltip: 33420 },
    DetailsColumnDef { bit: 24, cell: crate::views::DETAILS_COLUMNS[24], header: 32023, lv_cx: 35, width: 35, right: true, data_flags: 0x20400000, tooltip: 33421 },
    DetailsColumnDef { bit: 25, cell: crate::views::DETAILS_COLUMNS[25], header: 32024, lv_cx: 35, width: 35, right: true, data_flags: 0x20800000, tooltip: 33422 },
    DetailsColumnDef { bit: 26, cell: crate::views::DETAILS_COLUMNS[26], header: 32025, lv_cx: 35, width: 35, right: true, data_flags: 0x20800000, tooltip: 33423 },
    DetailsColumnDef { bit: 27, cell: crate::views::DETAILS_COLUMNS[27], header: 32026, lv_cx: 100, width: 80, right: true, data_flags: 0x24000000, tooltip: 33424 },
    DetailsColumnDef { bit: 28, cell: crate::views::DETAILS_COLUMNS[28], header: 32027, lv_cx: 100, width: 80, right: true, data_flags: 0x24000000, tooltip: 33425 },
    DetailsColumnDef { bit: 29, cell: crate::views::DETAILS_COLUMNS[29], header: 32028, lv_cx: 100, width: 80, right: true, data_flags: 0x24000000, tooltip: 33426 },
    DetailsColumnDef { bit: 30, cell: crate::views::DETAILS_COLUMNS[30], header: 32029, lv_cx: 50, width: 50, right: true, data_flags: 0x24000000, tooltip: 33427 },
    DetailsColumnDef { bit: 31, cell: crate::views::DETAILS_COLUMNS[31], header: 32030, lv_cx: 50, width: 50, right: true, data_flags: 0x24000000, tooltip: 33428 },
    DetailsColumnDef { bit: 32, cell: crate::views::DETAILS_COLUMNS[32], header: 32031, lv_cx: 50, width: 50, right: true, data_flags: 0x24000000, tooltip: 33429 },
    DetailsColumnDef { bit: 33, cell: crate::views::DETAILS_COLUMNS[33], header: 32032, lv_cx: 100, width: 120, right: false, data_flags: 0x10000000, tooltip: 33430 },
    DetailsColumnDef { bit: 34, cell: crate::views::DETAILS_COLUMNS[34], header: 37007, lv_cx: 100, width: 120, right: false, data_flags: 0x10004000, tooltip: 33431 },
    DetailsColumnDef { bit: 35, cell: crate::views::DETAILS_COLUMNS[35], header: 32033, lv_cx: 100, width: 80, right: false, data_flags: 0x22000000, tooltip: 33432 },
    DetailsColumnDef { bit: 36, cell: crate::views::DETAILS_COLUMNS[36], header: 32034, lv_cx: 60, width: 60, right: false, data_flags: 0x22000000, tooltip: 33434 },
    DetailsColumnDef { bit: 37, cell: crate::views::DETAILS_COLUMNS[37], header: 32054, lv_cx: 60, width: 80, right: false, data_flags: 0x22000000, tooltip: 33464 },
    DetailsColumnDef { bit: 38, cell: crate::views::DETAILS_COLUMNS[38], header: 32036, lv_cx: 100, width: 80, right: false, data_flags: 0x22000000, tooltip: 33436 },
    DetailsColumnDef { bit: 39, cell: crate::views::DETAILS_COLUMNS[39], header: 32037, lv_cx: 100, width: 120, right: false, data_flags: 0x22000000, tooltip: 33537 },
    DetailsColumnDef { bit: 40, cell: crate::views::DETAILS_COLUMNS[40], header: 32038, lv_cx: 0, width: 50, right: false, data_flags: 0x10004000, tooltip: 0 },
    DetailsColumnDef { bit: 41, cell: crate::views::DETAILS_COLUMNS[41], header: 32039, lv_cx: 50, width: 120, right: false, data_flags: 0x22000000, tooltip: 33438 },
    DetailsColumnDef { bit: 42, cell: crate::views::DETAILS_COLUMNS[42], header: 32052, lv_cx: 120, width: 120, right: false, data_flags: 0x10000000, tooltip: 0 },
    DetailsColumnDef { bit: 43, cell: crate::views::DETAILS_COLUMNS[43], header: 44000, lv_cx: 100, width: 50, right: false, data_flags: 0x22000000, tooltip: 44001 },
    DetailsColumnDef { bit: 44, cell: crate::views::DETAILS_COLUMNS[44], header: 32053, lv_cx: 50, width: 80, right: false, data_flags: 0x22000000, tooltip: 0 },
    DetailsColumnDef { bit: 45, cell: crate::views::DETAILS_COLUMNS[45], header: 41019, lv_cx: 40, width: 80, right: true, data_flags: 0x20020000, tooltip: 41023 },
    DetailsColumnDef { bit: 46, cell: crate::views::DETAILS_COLUMNS[46], header: 41020, lv_cx: 145, width: 80, right: false, data_flags: 0x10004000, tooltip: 41024 },
    DetailsColumnDef { bit: 47, cell: crate::views::DETAILS_COLUMNS[47], header: 41034, lv_cx: 80, width: 60, right: true, data_flags: 0x24080000, tooltip: 41025 },
    DetailsColumnDef { bit: 48, cell: crate::views::DETAILS_COLUMNS[48], header: 41035, lv_cx: 80, width: 80, right: true, data_flags: 0x24080000, tooltip: 41026 },
    DetailsColumnDef { bit: 49, cell: crate::views::DETAILS_COLUMNS[49], header: 32055, lv_cx: 100, width: 200, right: false, data_flags: 0x22000000, tooltip: 33465 },
    DetailsColumnDef { bit: 50, cell: crate::views::DETAILS_COLUMNS[50], header: 32056, lv_cx: 100, width: 200, right: false, data_flags: 0x22000000, tooltip: 33466 },
    DetailsColumnDef { bit: 51, cell: crate::views::DETAILS_COLUMNS[51], header: 48368, lv_cx: 100, width: 200, right: false, data_flags: 0x22000000, tooltip: 48369 },
    DetailsColumnDef { bit: 52, cell: crate::views::DETAILS_COLUMNS[52], header: 48416, lv_cx: 40, width: 80, right: true, data_flags: 0x20020000, tooltip: 48420 },
    DetailsColumnDef { bit: 53, cell: crate::views::DETAILS_COLUMNS[53], header: 48417, lv_cx: 145, width: 80, right: false, data_flags: 0x10004000, tooltip: 48421 },
    DetailsColumnDef { bit: 54, cell: crate::views::DETAILS_COLUMNS[54], header: 48418, lv_cx: 80, width: 60, right: true, data_flags: 0x24080000, tooltip: 48422 },
    DetailsColumnDef { bit: 55, cell: crate::views::DETAILS_COLUMNS[55], header: 48419, lv_cx: 80, width: 80, right: true, data_flags: 0x24080000, tooltip: 48423 },
];

/// The Services list (`ListViewColumns_*` entry 5, `WdcDefaultSettings_*` second table): all five
/// shown by default, sorted by Name ascending. Description's LVCOLUMN width is 0, which the list
/// widens to fill the rest of the window. Data flags are the cells' (`WdcServiceMonitor::
/// CreateEntry`): Name and Group are strings without 0x4000, so they sort ignoring case.
pub const SERVICES: [DetailsColumnDef; 5] = [
    DetailsColumnDef { bit: 0, cell: "Name", header: 32046, lv_cx: 180, width: 100, right: false, data_flags: 0x10000000, tooltip: 33448 },
    DetailsColumnDef { bit: 1, cell: "PID", header: 32004, lv_cx: 50, width: 50, right: false, data_flags: 0x40400000, tooltip: 33449 },
    DetailsColumnDef { bit: 2, cell: "Description", header: 32038, lv_cx: 0, width: 120, right: false, data_flags: 0x10004000, tooltip: 33450 },
    DetailsColumnDef { bit: 3, cell: "Status", header: 32035, lv_cx: 100, width: 80, right: false, data_flags: 0x22000000, tooltip: 33451 },
    DetailsColumnDef { bit: 4, cell: "Group", header: 32047, lv_cx: 100, width: 80, right: false, data_flags: 0x10000000, tooltip: 33452 },
];
