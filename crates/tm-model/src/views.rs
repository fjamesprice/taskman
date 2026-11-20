//! Processes and Details tab rows with every column formatted as `columns.md` specifies.
//! Each cell carries the display string and, for numeric columns, the value it came from,
//! so the parity harness can apply numeric tolerances.

use crate::format::{cpu2, cpu_time, NumberFormat};
use crate::names::{edge_name, edge_role, group_name, is_browser, process_name};
use crate::tree::{Grouping, ItemGroup, Kind, Node, PathTables, Tree};
use serde::Serialize;
use std::collections::{BTreeMap, HashMap};
use tm_data::snapshot::{Process, Snapshot};
use tm_data::windows::WindowInfo;

#[derive(Clone, Debug, Default, Serialize)]
pub struct Cell {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<f64>,
    /// What the original app would show, when it differs because of a Known bug fix.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_value: Option<f64>,
}

impl Cell {
    fn text(s: impl Into<String>) -> Self {
        Cell { text: s.into(), ..Default::default() }
    }
    fn num(s: String, v: f64) -> Self {
        Cell { text: s, value: Some(v), ..Default::default() }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub enum RowKind {
    #[default]
    Process,
    Group,
    Window,
    Service,
    /// A signed-in session's user on the Users page (item type 1).
    User,
    /// A Startup apps item (item type 0x2000, `startup::Item::item_type`).
    Startup,
    /// An App history entry (`apphistory::Entry::item_type`).
    AppHistory,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Row {
    /// 0 = top-level row, 1 = child of a group or process row.
    pub depth: u8,
    pub kind: RowKind,
    pub pid: Option<u32>,
    /// HWND for window rows.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hwnd: Option<usize>,
    /// Member PIDs when this is a group row.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<u32>,
    /// The process whose icon a group row shows: the group's root (observed: Terminal shows
    /// WindowsTerminal.exe's, not its console hosts').
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon_pid: Option<u32>,
    /// A group of one package's processes (the original's group rows of package groups carry
    /// the immersive item flag 0x100000: Terminal, Calculator, Firefox, Narrator).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub package_group: bool,
    /// The session of a user row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<u32>,
    /// A startup item's key (location bits and counter, `startup::Item::key`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub startup: Option<u64>,
    /// An App history entry's key (`apphistory::Entry::key`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<u64>,
    /// The Name text without the " (n)" count (`WAI+0x70`, the name the End task and
    /// Efficiency mode confirmations show: observed 'Notepad.exe' on a "Notepad.exe (4)" row).
    #[serde(skip)]
    pub base_name: Option<String>,
    /// A service child row's service name (End task stops it, `QueueKillService`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
    /// The original doesn't list the row: it only has history from before the page was first
    /// opened (Known bugs).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub clone_only: bool,
    /// App history: the levels of the CPU column and of the network columns have been
    /// computed for this entry (`apphistory::AppHistory::done`).
    #[serde(skip)]
    pub heat_ready: [bool; 2],
    /// App history's heat per heat column (`APP_HISTORY_HEAT`): the level (1-5,
    /// `_AdjustHeatMaps`) | `HEAT_DATA` when the column got data (`AddSubtractNewData`'s
    /// 0x10000: its tint shows; without it only once the row is added to the view after its
    /// level was computed). Kept on the row, not the cells, to keep `Cell` small.
    #[serde(skip)]
    pub app_heat: [u8; 4],
    pub cells: BTreeMap<&'static str, Cell>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Section {
    pub group: &'static str,
    /// Header text, for example "Apps (5)".
    pub header: String,
    pub rows: Vec<Row>,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct ProcessesView {
    pub headers: BTreeMap<&'static str, Cell>,
    pub sections: Vec<Section>,
}

/// Processes tab column ids in default order (`columns.md` 5, Processes).
pub const PROCESSES_COLUMNS: [&str; 18] = [
    "Name", "Type", "Status", "Publisher", "PID", "Process name", "Command line", "CPU", "Memory", "Disk", "Network", "GPU",
    "GPU engine", "NPU", "NPU engine", "Power usage", "Power usage trend", "Isolation",
];

/// `UpdateEcoMode` 0x14002d550: power throttling (execution speed in both masks) and
/// IDLE_PRIORITY_CLASS.
pub fn is_efficiency_mode(p: &Process) -> bool {
    p.dynamic.power_throttled && p.dynamic.priority_class == 0x40
}

fn status_text(p: &Process) -> &'static str {
    // TmGetStatusStringFromItemStatus: Suspended 36005, Efficiency mode 36016, empty when running.
    if p.suspended && !(1..=4).contains(&p.classification) && !p.synthetic {
        "Suspended"
    } else if is_efficiency_mode(p) {
        "Efficiency mode"
    } else {
        ""
    }
}

fn power_level(v: f64) -> &'static str {
    match v {
        v if v < 10.0 => "Very low",
        v if v < 30.0 => "Low",
        v if v < 60.0 => "Moderate",
        v if v < 90.0 => "High",
        _ => "Very high",
    }
}

struct Sums {
    cpu: f64,
    cpu_orig: f64,
    mem: f64,
    disk: f64,
    disk_orig: f64,
    net: f64,
    net_orig: f64,
    gpu: f64,
    npu: f64,
}

fn sums(procs: &[&Process]) -> Sums {
    let mut s = Sums { cpu: 0.0, cpu_orig: 0.0, mem: 0.0, disk: 0.0, disk_orig: 0.0, net: 0.0, net_orig: 0.0, gpu: 0.0, npu: 0.0 };
    for p in procs {
        let suspended_immersive = p.suspended && p.info.ui_context.is_some_and(|c| c != 0);
        s.cpu += p.cpu;
        s.cpu_orig += p.cpu_original;
        if !suspended_immersive {
            s.mem += p.private_working_set as f64 / 1048576.0;
        }
        s.disk += p.disk_bps / 1048576.0;
        s.disk_orig += p.disk_bps_original / 1048576.0;
        s.net += p.net_bps / 1048576.0 * 8.0;
        s.net_orig += p.net_bps_original / 1048576.0 * 8.0;
        s.gpu = s.gpu.max(p.gpu.as_ref().map(|g| g.pct).unwrap_or(0.0));
        s.npu = s.npu.max(p.npu.as_ref().map(|g| g.pct).unwrap_or(0.0));
    }
    s
}

fn with_original(mut c: Cell, orig_text: String, orig_value: f64) -> Cell {
    if orig_text != c.text {
        c.original = Some(orig_text);
        c.original_value = Some(orig_value);
    }
    c
}

fn resource_cells(row: &mut Row, nf: &NumberFormat, s: &Sums, logical: u32) {
    row.cells.insert("CPU", with_original(Cell::num(format!("{}%", nf.one_decimal(s.cpu)), s.cpu), format!("{}%", nf.one_decimal(s.cpu_orig)), s.cpu_orig));
    row.cells.insert("Memory", Cell::num(format!("{} MB", nf.one_decimal(s.mem)), s.mem));
    row.cells.insert("Disk", with_original(Cell::num(format!("{} MB/s", nf.one_decimal(s.disk)), s.disk), format!("{} MB/s", nf.one_decimal(s.disk_orig)), s.disk_orig));
    row.cells.insert("Network", with_original(Cell::num(format!("{} Mbps", nf.one_decimal(s.net)), s.net), format!("{} Mbps", nf.one_decimal(s.net_orig)), s.net_orig));
    row.cells.insert("GPU", Cell::num(format!("{}%", nf.one_decimal(s.gpu)), s.gpu));
    let n = if logical == 0 { 1.0 } else { logical as f64 };
    // `WdcCalculatePowerUsage`'s accelerator input: the busiest GPU engine plus the busiest NPU
    // engine (the NPU part is 0 without feature 56966776).
    let gpu_npu = s.gpu + s.npu;
    let usage = (n * s.cpu + s.disk * 0.1 + gpu_npu * 0.1).clamp(0.0, 100.0);
    let trend = (1.0 + gpu_npu * 0.1 + s.cpu + s.disk * 0.1).clamp(0.0, 100.0);
    row.cells.insert("Power usage", Cell::num(power_level(usage).into(), usage));
    row.cells.insert("Power usage trend", Cell::num(power_level(trend).into(), trend));
    row.cells.insert("NPU", Cell::num(format!("{}%", nf.one_decimal(s.npu)), s.npu));
}

struct Ctx<'a> {
    snap: &'a Snapshot,
    nf: &'a NumberFormat,
    /// Task Manager's window list per PID (desktop windows, tabs expanded): (hwnd, title).
    windows: HashMap<u32, Vec<(usize, String)>>,
    services: HashMap<u32, Vec<&'a tm_data::services::Service>>,
    by_pid: HashMap<u32, &'a Process>,
}

/// Publisher column: "Microsoft Corporation" for kernel processes; the package's publisher
/// display name for immersive processes; otherwise the version-info CompanyName (desktop
/// processes of a package, such as Firefox, keep "Mozilla Corporation"; third elevated run).
fn publisher(p: &Process) -> String {
    if p.pid == 4 || (1..=4).contains(&p.classification) {
        return "Microsoft Corporation".into();
    }
    if p.info.ui_context == Some(1) && !p.info.package_publisher.is_empty() {
        return p.info.package_publisher.clone();
    }
    p.info.company.clone()
}

fn process_row(c: &Ctx, p: &Process, group: ItemGroup, depth: u8, name: String) -> Row {
    let mut row = Row { depth, kind: RowKind::Process, pid: Some(p.pid), ..Default::default() };
    row.cells.insert("Name", Cell::text(name));
    row.cells.insert("Type", Cell::text(group.type_name()));
    row.cells.insert("Status", Cell::text(status_text(p)));
    row.cells.insert("Publisher", Cell::text(publisher(p)));
    // The synthetic rows show "-" for PID (third elevated run: System interrupts).
    row.cells.insert("PID", Cell::num(if p.synthetic { "-".into() } else { p.pid.to_string() }, p.pid as f64));
    let pname = if p.pid == 4 || (1..=4).contains(&p.classification) { "ntoskrnl.exe".to_string() } else { p.name.clone() };
    row.cells.insert("Process name", Cell::text(pname));
    row.cells.insert("Command line", Cell::text(crate::names::visible_command_line(p)));
    row.cells.insert("GPU engine", Cell::text(p.gpu.as_ref().map(|g| g.engine.clone()).unwrap_or_default()));
    row.cells.insert("NPU engine", Cell::text(p.npu.as_ref().map(|g| g.engine.clone()).unwrap_or_default()));
    row.cells.insert("Isolation", Cell::text(""));
    resource_cells(&mut row, c.nf, &sums(&[p]), c.snap.logical_processors);
    row
}

fn child_row(kind: RowKind, name: String, pid: u32, hwnd: Option<usize>) -> Row {
    let mut row = Row { depth: 1, kind, pid: if kind == RowKind::Service { Some(pid) } else { None }, hwnd, ..Default::default() };
    row.cells.insert("Name", Cell::text(name));
    row
}

/// The header totals (`UpdateSysUtilizationColumns`), shared by Processes and Users.
fn header_totals(snap: &Snapshot, nf: &NumberFormat) -> BTreeMap<&'static str, Cell> {
    let mut h = BTreeMap::new();
    let t = &snap.totals;
    h.insert("CPU", with_original(Cell::num(nf.header_percent(t.cpu), t.cpu), nf.header_percent(t.cpu_original), t.cpu_original));
    h.insert("Memory", Cell::num(nf.header_percent(t.memory), t.memory));
    h.insert("Disk", Cell::num(nf.header_percent(t.disk), t.disk));
    h.insert("Network", Cell::num(nf.header_percent(t.network), t.network));
    h.insert("GPU", Cell::num(nf.header_percent(t.gpu), t.gpu));
    h.insert("NPU", Cell::num(nf.header_percent(t.npu), t.npu));
    h
}

/// A Users child row's name: the process's own friendly name (the entry's Name cell), without
/// the Processes page's additions (window titles, Edge roles, "Service Host: ..."; observed:
/// svchost.exe, "Microsoft Edge WebView2", "Microsoft Edge").
pub fn users_child_name(p: &Process) -> String {
    if p.name.eq_ignore_ascii_case("svchost.exe") && !(1..=4).contains(&p.classification) {
        return p.name.clone();
    }
    process_name(p)
}

/// The Users page (`WdcUserMonitor`, `WdcApplicationsMonitor::_AtmUpdateUsers` 0x14018cac0,
/// `_AtmUpdateUsersChildren` 0x1400dcc98, `WdcUserMonitor::CalcUserUtilization` 0x1400e6734):
/// one row per session other than session 0 that is active, shadowed or disconnected, with the
/// session's processes as its children. The children are listed only for the own session or
/// when Task Manager runs as an administrator (`IsUserAdmin`); the user's CPU, Memory, Disk
/// and Network are the sums over all the session's processes (heat clamped at 100), GPU and NPU
/// the busiest process's with its engine.
pub fn users_view(snap: &Snapshot, nf: &NumberFormat) -> ProcessesView {
    let mut v = ProcessesView { headers: header_totals(snap, nf), sections: Vec::new() };
    let c = Ctx { snap, nf, windows: HashMap::new(), services: HashMap::new(), by_pid: HashMap::new() };
    let mut sec = Section { group: "", header: String::new(), rows: Vec::new() };
    for s in snap.sessions.iter().filter(|s| s.id != 0) {
        let procs: Vec<&Process> = snap.processes.iter().filter(|p| p.session_id == s.id && p.pid != 0 && !p.synthetic).collect();
        let listed = snap.is_admin || s.current;
        let mut row = Row { depth: 0, kind: RowKind::User, session: Some(s.id), ..Default::default() };
        if listed {
            row.members = procs.iter().map(|p| p.pid).collect();
        }
        // "%1 (%2!d!)" (37023) with the number of listed children (`UpdateChildCount`).
        let n = row.members.len();
        row.cells.insert("Name", Cell::text(if n > 1 { format!("{} ({n})", s.name) } else { s.name.clone() }));
        row.cells.insert("ID", Cell::num(nf.grouped_int(s.id as f64), s.id as f64));
        row.cells.insert("Session", Cell::text(s.winsta.clone()));
        row.cells.insert("Client name", Cell::text(s.client.clone()));
        // `_InitUserInfo`: empty while active, "Shadowing" (36007) or "Disconnected" (36008).
        let (id, text) = match s.state {
            tm_data::sessions::STATE_SHADOW => (36007, "Shadowing"),
            tm_data::sessions::STATE_DISCONNECTED => (36008, "Disconnected"),
            _ => (0, ""),
        };
        row.cells.insert("Status", Cell::num(text.into(), id as f64));
        resource_cells(&mut row, nf, &sums(&procs), snap.logical_processors);
        // GPU engine, NPU engine: the busiest process's (only one with an engine counts).
        let busiest = |f: fn(&Process) -> Option<&tm_data::gpu::GpuUsage>| {
            procs.iter().filter_map(|p| f(p).filter(|g| !g.engine.is_empty())).fold(None::<&tm_data::gpu::GpuUsage>, |m, g| match m {
                Some(m) if m.pct >= g.pct => Some(m),
                _ => Some(g),
            })
        };
        row.cells.insert("GPU engine", Cell::text(busiest(|p| p.gpu.as_ref()).map(|g| g.engine.clone()).unwrap_or_default()));
        row.cells.insert("NPU engine", Cell::text(busiest(|p| p.npu.as_ref()).map(|g| g.engine.clone()).unwrap_or_default()));
        sec.rows.push(row);
        if listed {
            for p in procs {
                sec.rows.push(process_row(&c, p, ItemGroup::Background, 1, users_child_name(p)));
            }
        }
    }
    v.sections.push(sec);
    v
}

/// The Startup apps rows (`WdcStartupMonitor::CreateEntry` 0x14002c3a0 and `SetData`
/// 0x140039828 for the cells, columns.md "Cell formats"). Rows come in the order the original's
/// update list holds them: each new item goes in at its head, so the last item created is first
/// (observed: with the list sorted by Status, ties in the reverse of creation order).
pub fn startup_view(s: &tm_data::startup::Startup, nf: &NumberFormat) -> ProcessesView {
    let mut v = ProcessesView::default();
    let mut sec = Section { group: "", header: String::new(), rows: Vec::new() };
    for it in s.items.iter().rev() {
        let mut row = Row { depth: 0, kind: RowKind::Startup, startup: Some(it.key), ..Default::default() };
        row.cells.insert("Name", Cell::text(it.name.clone()));
        row.cells.insert("Publisher", Cell::text(it.publisher.clone()));
        // `TmGetStatusStringFromItemStatus`: 8 Enabled (36003), 9 Disabled (36002); an enum
        // column sorts by its string id
        let st = if it.enabled { 36003 } else { 36002 };
        row.cells.insert("Startup status", Cell::num(tm_res::mui(st).to_string(), st as f64));
        let mut impact = Cell::num(tm_res::mui(it.impact).to_string(), it.impact as f64);
        if it.measured {
            // Known bugs: the original reads no StartupInfo data here, "Not measured" or "None"
            let orig = if it.enabled { tm_data::startup::IMPACT_NOT_MEASURED } else { tm_data::startup::IMPACT_NONE };
            impact = with_original(impact, tm_res::mui(orig).to_string(), orig as f64);
        }
        row.cells.insert("Startup impact", impact);
        row.cells.insert("Startup type", Cell::text(if it.location_type == 0 { String::new() } else { tm_res::mui(it.location_type).to_string() }));
        // Disk I/O at startup "%s MB" with the one-decimal rule, CPU at startup "%s ms" grouped
        // with 1 ms for anything above 0 (observed: "0 MB" and "0 ms" on unmeasured items)
        row.cells.insert("Disk I/O at startup", Cell::num(tm_res::mui(37025).replace("%s", &nf.one_decimal(it.disk_mb)), it.disk_mb));
        let ms = if it.cpu_ms > 0.0 { it.cpu_ms.max(1.0) } else { 0.0 };
        row.cells.insert("CPU at startup", Cell::num(tm_res::mui(37027).replace("%s", &nf.grouped_int(ms)), it.cpu_ms));
        row.cells.insert("Running now", Cell::text(String::new()));
        row.cells.insert("Disabled time", Cell::num(if it.disabled_time == 0 { String::new() } else { long_date_time(it.disabled_time) }, it.disabled_time as f64));
        row.cells.insert("Command line", Cell::text(it.command_line.clone()));
        sec.rows.push(row);
    }
    v.sections.push(sec);
    v
}

/// The App history rows (`WdcAppHistoryMonitor::UpdateView` 0x1400e2610 and `GetColumnText`
/// 0x14009f290, columns.md "Cell formats"). The original's list takes each new entry at its
/// head, so ties under the sort come newest first. Without "Show history for all processes"
/// (`show_all`) desktop and special rows and Settings are left out (`IsAppHistoryHidden`), and
/// the heat map's totals count only the packaged apps. With `live_only` the cells show what
/// the original shows (values since the page was first opened; `TM_APP_HISTORY_LIVE_ONLY`).
/// App history's heat-mapped columns, in `Row::app_heat` order.
pub const APP_HISTORY_HEAT: [&str; 4] = ["CPU time", "Network", "Metered network", "Notifications"];
/// `Row::app_heat` flag: the column got data.
pub const HEAT_DATA: u8 = 0x80;

pub fn app_history_view(h: &tm_data::apphistory::AppHistory, nf: &NumberFormat, show_all: bool, live_only: bool) -> ProcessesView {
    use tm_data::apphistory::{col, Usage};
    let mut v = ProcessesView::default();
    let mut sec = Section { group: "", header: String::new(), rows: Vec::new() };
    let pick = |e: &tm_data::apphistory::Entry| -> Usage { if live_only { e.live } else { e.usage } };
    // `_UpdateHeatMappedColumnTotals`: every entry's values (`+0x42d0`), or the packaged apps'
    // (`+0x42f0`) without Show history for all processes; after Delete usage history each
    // total starts at 1
    let totals = |live: bool| -> [u64; 4] {
        let mut t = [u64::from(h.reset); 4];
        for e in h.entries.iter().filter(|e| show_all || e.immersive()) {
            let u = if live { e.live } else { e.usage };
            for (i, c) in [col::CPU, col::NETWORK, col::METERED, col::NOTIFICATIONS].into_iter().enumerate() {
                t[i] = t[i].saturating_add(u.v[c]);
            }
        }
        t
    };
    let tot = totals(live_only);
    let cps = h.cycles_per_second.max(1);
    for e in h.entries.iter().rev() {
        let u = pick(e);
        if !show_all && e.hidden_without_show_all(&u) {
            continue;
        }
        let mut row = Row { depth: 0, kind: RowKind::AppHistory, app: Some(e.key), clone_only: !live_only && !e.live_row, heat_ready: [h.done[0] > e.born[0], h.done[1] > e.born[1]], ..Default::default() };
        let name = if e.name_id != 0 { tm_res::mui(e.name_id).to_string() } else { e.name.clone() };
        let filter = if e.filter_name.is_empty() { name.clone() } else { e.filter_name.clone() };
        row.cells.insert("Name", Cell::text(name));
        // not a column: what the filter matches (`Entry::filter_name`)
        row.cells.insert("Filter name", Cell::text(filter));
        let cells: [(&'static str, usize, Option<usize>); 7] = [
            ("CPU time", col::CPU, Some(0)),
            ("Network", col::NETWORK, Some(1)),
            ("Metered network", col::METERED, Some(2)),
            ("Notifications", col::NOTIFICATIONS, Some(3)),
            ("Non-metered network", col::NON_METERED, None),
            ("Downloads", col::DOWNLOADS, None),
            ("Uploads", col::UPLOADS, None),
        ];
        for (key, c, heat) in cells {
            let text_of = |x: u64| if c == col::CPU { app_history_duration(x, cps) } else { app_history_mb(x, nf) };
            let mut cell = Cell::num(text_of(u.v[c]), u.v[c] as f64);
            if let Some(t) = heat {
                row.app_heat[t] = app_history_level(u.v[c], tot[t], c == col::CPU, cps) | if u.seen & (1 << c) != 0 { HEAT_DATA } else { 0 };
            }
            if !live_only && e.live.v[c] != e.usage.v[c] {
                let o = text_of(e.live.v[c]);
                cell = with_original(cell, o, e.live.v[c] as f64);
            }
            row.cells.insert(key, cell);
        }
        sec.rows.push(row);
    }
    v.sections.push(sec);
    v
}

/// `GetColumnText` for CPU time: cycles / cycles per second as 100 ns ticks, anything above 0
/// and below a second shown as one second, through `GetDurationFormatEx` with "h:mm:ss".
pub fn app_history_duration(cycles: u64, cycles_per_second: u64) -> String {
    use windows::Win32::Globalization::GetDurationFormatEx;
    let t = cycles as f64 / cycles_per_second.max(1) as f64 * 1e7;
    let mut d = if t >= 9.223372036854776e18 { (t - 9.223372036854776e18) as u64 | (1 << 63) } else { t as u64 };
    if d.wrapping_sub(1) < 9_999_999 {
        d = 10_000_000;
    }
    let mut buf = [0u16; 64];
    let n = unsafe { GetDurationFormatEx(windows::core::PCWSTR::null(), 0, None, d, windows::core::w!("h:mm:ss"), Some(&mut buf)) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..(n - 1) as usize])
}

/// `GetColumnText` for the six network columns: bytes x 2^-20 with the one-decimal rule (a
/// positive value below the single-precision 0.1 shows as 0.1) into "%s MB" (37032).
pub fn app_history_mb(bytes: u64, nf: &NumberFormat) -> String {
    let mb = bytes as f64 * 9.5367431640625e-07;
    let v = if mb > 0.0 && mb < 0.1f32 as f64 { 0.1f32 as f64 } else { mb };
    tm_res::mui(37032).replace("%s", &nf.one_decimal(v))
}

/// `_AdjustHeatMaps` 0x14002a52c: the share of the column total and the total itself against
/// the level tables (0x1402e46c0 for CPU time in seconds, 0x1402dc870 for the network columns
/// in bytes), scanned from level 5 down; level 1 when none applies.
pub fn app_history_level(v: u64, total: u64, cpu: bool, cycles_per_second: u64) -> u8 {
    const CPU: [(u64, f64, u8); 5] = [(1, 0.0, 1), (10, 0.0, 2), (20, 0.1, 3), (30, 0.3, 4), (40, 0.5, 5)];
    const NET: [(u64, f64, u8); 5] = [(0, 0.0, 1), (7 << 20, 0.0, 2), (12 << 20, 0.1, 3), (19 << 20, 0.3, 4), (26 << 20, 0.5, 5)];
    let share = v as f64 / total as f64;
    let t = if cpu { total / cycles_per_second.max(1) } else { total };
    let table = if cpu { &CPU } else { &NET };
    table.iter().rev().find(|(min, s, _)| share > *s && *min < t).map(|e| e.2).unwrap_or(1)
}

/// `TmGetLocalTimeFromSystemTime` 0x14015a14c: the local date with `DATE_LONGDATE |
/// DATE_AUTOLAYOUT` and the time with `TIME_NOSECONDS`, joined by "%1 %2" (37505).
fn long_date_time(ft: u64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Globalization::{GetDateFormatW, GetTimeFormatW, DATE_AUTOLAYOUT, DATE_LONGDATE, TIME_NOSECONDS};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    unsafe {
        let f = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        if FileTimeToSystemTime(&f, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            return String::new();
        }
        let mut d = [0u16; 128];
        let mut t = [0u16; 128];
        let nd = GetDateFormatW(0x400, DATE_LONGDATE.0 | DATE_AUTOLAYOUT.0, Some(&local), None, Some(&mut d));
        let nt = GetTimeFormatW(0x400, TIME_NOSECONDS.0, Some(&local), None, Some(&mut t));
        let d = String::from_utf16_lossy(&d[..(nd.max(1) - 1) as usize]);
        let t = String::from_utf16_lossy(&t[..(nt.max(1) - 1) as usize]);
        tm_res::fmt(tm_res::mui(37505), &[&d, &t])
    }
}

pub fn processes_view(snap: &Snapshot, tree: &Tree, nf: &NumberFormat) -> ProcessesView {
    let mut v = ProcessesView::default();
    let t = &snap.totals;
    v.headers.insert("CPU", with_original(Cell::num(nf.header_percent(t.cpu), t.cpu), nf.header_percent(t.cpu_original), t.cpu_original));
    v.headers.insert("Memory", Cell::num(nf.header_percent(t.memory), t.memory));
    v.headers.insert("Disk", Cell::num(nf.header_percent(t.disk), t.disk));
    v.headers.insert("Network", Cell::num(nf.header_percent(t.network), t.network));
    v.headers.insert("GPU", Cell::num(nf.header_percent(t.gpu), t.gpu));
    v.headers.insert("NPU", Cell::num(nf.header_percent(t.npu), t.npu));
    let mut services: HashMap<u32, Vec<&tm_data::services::Service>> = HashMap::new();
    for s in &snap.services {
        if s.pid != 0 {
            services.entry(s.pid).or_default().push(s);
        }
    }
    let c = Ctx { snap, nf, windows: task_manager_windows(&snap.windows), services, by_pid: snap.processes.iter().map(|p| (p.pid, p)).collect() };
    for (group, nodes) in &tree.sections {
        let mut sec = Section { group: group.header(), header: format!("{} ({})", group.header(), nodes.len()), rows: Vec::new() };
        for node in nodes {
            push_node(&c, node, &mut sec.rows);
        }
        v.sections.push(sec);
    }
    v
}

fn edge_display(c: &Ctx, p: &Process, detailed: bool) -> Option<String> {
    let r = edge_role(p)?;
    // WebView2 renderer: the host app's name (its friendly name, found through the PID that
    // runs the --webview-exe-name image).
    let host = if r.webview && !r.host_exe.is_empty() {
        c.snap.processes.iter().find(|q| q.name.eq_ignore_ascii_case(&r.host_exe)).map(process_name)
    } else {
        None
    };
    Some(edge_name(&r, detailed, host.as_deref()))
}

fn push_node(c: &Ctx, node: &Node, out: &mut Vec<Row>) {
    let snap = c.snap;
    let root = &snap.processes[node.proc_index];
    let package_group = node.kind == Kind::PackageIdentity;
    if node.members.is_empty() && !package_group {
        // Single process: window and service rows as children (`_AtmUpdateApplicationsChildWindows`,
        // `_AtmUpdateApplicationsChildServices`); "(N)" from `UpdateChildCount` when N > 1.
        let wins = c.windows.get(&root.pid).cloned().unwrap_or_default();
        let svcs = c.services.get(&root.pid).cloned().unwrap_or_default();
        let base = edge_display(c, root, true)
            .or_else(|| crate::names::service_host_name(root, &svcs))
            .unwrap_or_else(|| process_name(root));
        let n = if !wins.is_empty() { wins.len() } else { svcs.len() };
        let name = if n > 1 { format!("{base} ({n})") } else { base.clone() };
        let mut row = process_row(c, root, node.group, 0, name);
        row.base_name = Some(base);
        out.push(row);
        for (hwnd, title) in wins {
            out.push(child_row(RowKind::Window, title, root.pid, Some(hwnd)));
        }
        for s in svcs {
            let mut r = child_row(RowKind::Service, s.display_name.clone(), root.pid, None);
            r.service = Some(s.name.clone());
            out.push(r);
        }
        return;
    }
    let members_idx: Vec<usize> = if node.members.is_empty() { vec![node.proc_index] } else { node.members.clone() };
    let members: Vec<&Process> = members_idx.iter().map(|&i| &snap.processes[i]).collect();
    let mut row = Row { depth: 0, kind: RowKind::Group, pid: None, members: members.iter().map(|p| p.pid).collect(), icon_pid: Some(root.pid), package_group, ..Default::default() };
    // WebView2 roots are named by role ("WebView2 Manager"); an Edge browser root keeps its
    // description ("Microsoft Edge") (first elevated run).
    let base = edge_role(root)
        .filter(|r| r.webview)
        .map(|_| edge_display(c, root, true).unwrap_or_default())
        .unwrap_or_else(|| group_name(root, package_group));
    // GetFriendlyNameFromWindow on the root names the group once Task Manager's names settle
    // (observed 2026-10-16: "Discord (6)" for the first minutes, then "General | ... - Discord
    // (6)"; "marktext (5)", then "stuff.md (5)"; Firefox, a browser image, keeps "Firefox (40)").
    let base = match c.windows.get(&root.pid) {
        Some(w) if !package_group && !is_browser(&root.name) && w.len() == 1 && !w[0].1.is_empty() => w[0].1.clone(),
        _ => base,
    };
    // "%1 (%2!d!)" (37023), only when there is more than one member.
    let name = if members.len() > 1 { format!("{base} ({})", members.len()) } else { base.clone() };
    row.cells.insert("Name", Cell::text(name));
    row.base_name = Some(base);
    row.cells.insert("Type", Cell::text(node.group.type_name()));
    // `_CalcProcessStatusAndResUsage` group status: only "Not responding" carries up; a
    // group of suspended or efficiency-mode members shows no status text (first elevated
    // run: "Settings", "Microsoft Edge Game Assist", "Firefox (38)").
    row.cells.insert("Status", Cell::text(""));
    // Group rows: Publisher only for package groups, no Process name (third elevated run).
    let group_publisher = if root.info.package_publisher.is_empty() { publisher(root) } else { root.info.package_publisher.clone() };
    row.cells.insert("Publisher", Cell::text(if package_group { group_publisher } else { String::new() }));
    row.cells.insert("Process name", Cell::text(""));
    resource_cells(&mut row, c.nf, &sums(&members), snap.logical_processors);
    out.push(row);
    for (mi, p) in members.into_iter().enumerate() {
        // Type of a member row: the group's type inside a package group (all Firefox members
        // are "App"), the member's own otherwise (Discord helpers are "Background process").
        let member_group = if package_group { node.group } else { node.member_groups.get(mi).copied().unwrap_or(node.group) };
        let mut name = edge_display(c, p, !package_group).unwrap_or_else(|| process_name(p));
        // GetFriendlyNameFromWindow: a member with exactly one window shows its title. In the
        // first run (Task Manager 2 s old) the WireGuard UI, a non-root member, still showed
        // its description; in the third run it showed the title, so the steady state is
        // applied to every member.
        if !is_browser(&p.name) {
            if let Some(w) = c.windows.get(&p.pid) {
                if w.len() == 1 && !w[0].1.is_empty() {
                    name = w[0].1.clone();
                }
            }
        }
        out.push(process_row(c, p, member_group, 1, name));
    }
    let _ = &c.by_pid;
}

/// The window list `WdcWindowMonitor` keeps per process: visible top-level windows on the
/// desktop band that pass `ShouldIncludeDesktopWindow`; a frame with taskbar tabs
/// contributes its tabs instead (`EnumerateWindowTabs`). Windows without a title produce no
/// row (inferred from the first elevated run).
pub fn task_manager_windows(all: &[WindowInfo]) -> HashMap<u32, Vec<(usize, String)>> {
    let by_hwnd: HashMap<usize, &WindowInfo> = all.iter().map(|w| (w.hwnd, w)).collect();
    let mut m: HashMap<u32, Vec<(usize, String)>> = HashMap::new();
    for w in all {
        if !crate::tree::include_window(w, &by_hwnd) {
            continue;
        }
        if !matches!(w.band, 0 | 1 | 2 | 16) {
            continue;
        }
        if w.class == "ApplicationFrameWindow" || w.class == "Windows.UI.Core.CoreWindow" {
            continue; // process-subgroup frames, handled through UpdateProcessSubgroup
        }
        let list = m.entry(w.pid).or_default();
        if w.tabs.is_empty() {
            if !w.title.is_empty() {
                list.push((w.hwnd, w.title.clone()));
            }
        } else {
            for (h, t) in &w.tabs {
                list.push((*h, t.clone()));
            }
        }
    }
    m.retain(|_, v| !v.is_empty());
    m
}

/// Details columns in bit order (IsolationWithNpu layout, `columns.md` 5, Details).
pub const DETAILS_COLUMNS: [&str; 56] = [
    "Name", "Package name", "PID", "Status", "User name", "Session ID", "Job object ID", "CPU", "CPU utility", "CPU time", "Cycle",
    "Working set (memory)", "Peak working set (memory)", "Working set delta (memory)", "Memory (active private working set)",
    "Memory (private working set)", "Memory (shared working set)", "Commit size", "Paged pool", "NP pool", "Page faults", "PF Delta",
    "Base priority", "Handles", "Threads", "User objects", "GDI objects", "I/O reads", "I/O writes", "I/O other", "I/O read bytes",
    "I/O write bytes", "I/O other bytes", "Image path name", "Command line", "Operating system context", "Platform", "Architecture",
    "Elevated", "UAC virtualization", "Description", "Data execution prevention", "Enterprise context", "DPI Awareness",
    "Power throttling", "GPU", "GPU engine", "Dedicated GPU memory", "Shared GPU memory", "Hardware-enforced Stack Protection",
    "Extended Control Flow Guard", "Isolation", "NPU", "NPU engine", "Dedicated NPU memory", "Shared NPU memory",
];

/// Default Details mask 0x1200000409D: Name, PID, Status, User name, CPU, Memory (active
/// private working set), Architecture, Description.
pub const DETAILS_DEFAULT_MASK: u64 = 0x1200000409D;

/// The priority class behind the Details Base priority value (WPI+0x330), as
/// `WdcProcessMonitor::ProcessSetPriority` 0x1400def64 sets it at each refresh: none (N/A) for
/// `HasDisabledOperations` (PIDs 0, 1 and 4 with feature 59416109 off) and classifications
/// 1-4; otherwise `GetPriorityClass` on the refresh's handle (a class it doesn't know is N/A),
/// or without a handle the SPI BasePriority bucket. 0 is N/A. The Details menu's Set priority
/// radio and its "same class" check read this value too (`GetProcessPriority` 0x1401917dc).
pub fn priority_class(p: &Process) -> u32 {
    if p.synthetic || matches!(p.pid, 0 | 1 | 4) || (1..=4).contains(&p.classification) {
        return 0;
    }
    match p.dynamic.priority_class {
        0 => match p.base_priority {
            b if b <= 4 => 0x40,
            5 | 6 => 0x4000,
            7 | 8 => 0x20,
            9 | 10 => 0x8000,
            11..=13 => 0x80,
            _ => 0x100,
        },
        c @ (0x20 | 0x40 | 0x80 | 0x100 | 0x4000 | 0x8000) => c,
        _ => 0,
    }
}

/// The Base priority text of a class (32255-32261).
fn base_priority(class: u32) -> &'static str {
    match class {
        0x40 => "Low",
        0x4000 => "Below normal",
        0x20 => "Normal",
        0x8000 => "Above normal",
        0x80 => "High",
        0x100 => "Realtime",
        _ => "N/A",
    }
}

fn arch(m: u16) -> &'static str {
    match m {
        0x8664 => "x64",
        0x014c => "x86",
        0xAA64 => "ARM64",
        0x01c4 => "ARM",
        _ => "",
    }
}

pub fn details_rows(snap: &Snapshot, nf: &NumberFormat) -> Vec<Row> {
    let mut rows = Vec::with_capacity(snap.processes.len());
    for p in &snap.processes {
        // Details has no System interrupts / Transient rows and no Memory Compression row
        // (second elevated run).
        if p.synthetic || p.classification == 3 {
            continue;
        }
        let mut r = Row { depth: 0, kind: RowKind::Process, pid: Some(p.pid), ..Default::default() };
        let c = &mut r.cells;
        let i = &p.info;
        let kernel = p.pid == 0 || p.pid == 4 || (1..=4).contains(&p.classification);
        let k = |b: u64| (b >> 10) as f64;
        let kib = |b: u64| Cell::num(nf.kib(b >> 10), k(b));
        let int = |v: f64| Cell::num(nf.grouped_int(v), v);
        let dash0 = |v: f64| if v == 0.0 { Cell::num("-".into(), v) } else { int(v) };
        c.insert("Name", Cell::text(if p.pid == 0 { "System Idle Process".to_string() } else { p.name.clone() }));
        c.insert("Package name", Cell::text(i.package_full_name.clone()));
        c.insert("PID", Cell::num(if p.pid == tm_data::cpu::PID_TRANSIENT { "-".into() } else { format!("{}", p.pid) }, p.pid as f64));
        // Details shows only Running / Suspended here; efficiency-mode processes are "Running"
        // (second elevated run, 419 Running + 4 Suspended).
        let status = if p.suspended && !(1..=4).contains(&p.classification) { "Suspended" } else { "Running" };
        c.insert("Status", Cell::text(status));
        c.insert("User name", Cell::text(if kernel && p.user.is_empty() { "SYSTEM".to_string() } else { p.user.clone() }));
        c.insert("Session ID", int(p.session_id as f64));
        c.insert("Job object ID", Cell::text(if p.job_object_id != 0 { p.job_object_id.to_string() } else { String::new() }));
        c.insert("CPU", with_original(Cell::num(cpu2(p.cpu), p.cpu), cpu2(p.cpu_original), p.cpu_original));
        c.insert("CPU utility", Cell::num(format!("{:.0}%", p.cpu_utility), p.cpu_utility));
        c.insert("CPU time", Cell::num(cpu_time(p.cpu_time), p.cpu_time as f64 / 1e7));
        c.insert("Cycle", int(p.cycle));
        c.insert("Working set (memory)", kib(p.working_set));
        c.insert("Peak working set (memory)", kib(p.peak_working_set));
        c.insert("Working set delta (memory)", Cell::num(nf.kib(p.working_set_delta_kb.max(0) as u64).replace(" K", " K"), p.working_set_delta_kb as f64));
        let suspended_uwp = p.suspended && i.ui_context.is_some_and(|c| c != 0);
        c.insert("Memory (active private working set)", if suspended_uwp { kib(0) } else { kib(p.private_working_set) });
        c.insert("Memory (private working set)", kib(p.private_working_set));
        c.insert("Memory (shared working set)", Cell::num(nf.kib((p.working_set >> 10).saturating_sub(p.private_working_set >> 10)), 0.0));
        c.insert("Commit size", kib(p.commit));
        c.insert("Paged pool", kib(p.paged_pool));
        c.insert("NP pool", kib(p.nonpaged_pool));
        c.insert("Page faults", int(p.page_faults as f64));
        c.insert("PF Delta", int(p.page_fault_delta as f64));
        c.insert("Base priority", Cell::text(base_priority(priority_class(p))));
        c.insert("Handles", dash0(p.handles as f64));
        c.insert("Threads", dash0(p.threads as f64));
        c.insert("User objects", p.dynamic.user_objects.map(|v| int(v as f64)).unwrap_or(Cell::num("-".into(), -1.0)));
        c.insert("GDI objects", p.dynamic.gdi_objects.map(|v| int(v as f64)).unwrap_or(Cell::num("-".into(), -1.0)));
        c.insert("I/O reads", int(p.io_reads as f64));
        c.insert("I/O writes", int(p.io_writes as f64));
        c.insert("I/O other", int(p.io_other as f64));
        c.insert("I/O read bytes", int(p.io_read_bytes as f64));
        c.insert("I/O write bytes", int(p.io_write_bytes as f64));
        c.insert("I/O other bytes", int(p.io_other_bytes as f64));
        c.insert("Image path name", Cell::text(i.image_path.clone()));
        c.insert("Command line", Cell::text(crate::names::visible_command_line(p)));
        c.insert("Operating system context", Cell::text(""));
        let plat = match i.machine {
            0 => "",
            0x014c | 0x01c4 => "32 bit",
            _ => "64 bit",
        };
        c.insert("Platform", Cell::text(plat));
        // Empty for processes Task Manager cannot open with PROCESS_QUERY_INFORMATION
        // (protected processes, System, Registry, Secure System).
        c.insert("Architecture", Cell::text(if kernel || !i.vm_read { "" } else { arch(i.machine) }));
        c.insert("Elevated", Cell::text(match i.elevated {
            Some(true) => "Yes",
            Some(false) => "No",
            None => "",
        }));
        c.insert("UAC virtualization", Cell::text(match i.uac_virtualization {
            Some(None) => "Not allowed",
            Some(Some(false)) => "Disabled",
            Some(Some(true)) => "Enabled",
            None => "",
        }));
        c.insert("Description", Cell::text(details_description(p, &snap.processes)));
        c.insert("Data execution prevention", Cell::text(if i.machine == 0x8664 || i.machine == 0xAA64 { "Enabled" } else { "" }));
        c.insert("Enterprise context", Cell::text(""));
        c.insert("DPI Awareness", Cell::text(match i.dpi_awareness {
            Some(0) => "Unaware",
            Some(1) => "System",
            Some(2) => "Per-Monitor",
            Some(3) => "Per-Monitor (v2)",
            Some(4) => "Unaware (GDI Scaled)",
            _ => "Unavailable",
        }));
        c.insert("Power throttling", Cell::text(if p.dynamic.power_throttled { "Enabled" } else { "Disabled" }));
        let g = p.gpu.clone().unwrap_or_default();
        c.insert("GPU", Cell::num(cpu2(g.pct), g.pct));
        c.insert("GPU engine", Cell::text(g.engine.clone()));
        c.insert("Dedicated GPU memory", kib(g.dedicated));
        c.insert("Shared GPU memory", kib(g.shared));
        c.insert("Hardware-enforced Stack Protection", Cell::text(match i.shadow_stack {
            Some((true, true, false)) => "All modules",
            Some((true, false, false)) => "Compatible modules only",
            Some((true, true, true)) => "All modules (audit mode)",
            Some((true, false, true)) => "Compatible modules only (audit mode)",
            Some((false, _, _)) => "Disabled",
            None => "",
        }));
        c.insert("Extended Control Flow Guard", Cell::text(match i.xfg {
            Some((true, false)) => "Enabled",
            Some((true, true)) | Some((false, true)) => "Enabled (audit mode)",
            Some((false, false)) => "Disabled",
            None => "",
        }));
        c.insert("Isolation", Cell::text(if i.is_app_container { "AppContainer" } else { "" }));
        let n = p.npu.clone().unwrap_or_default();
        c.insert("NPU", Cell::num(cpu2(n.pct), n.pct));
        c.insert("NPU engine", Cell::text(n.engine));
        c.insert("Dedicated NPU memory", kib(n.dedicated));
        c.insert("Shared NPU memory", kib(n.shared));
        let _ = PathTables::new;
        rows.push(r);
    }
    rows
}

/// `WdcServiceStateToRcid`: the Status string id and text of a service state (SERVICE_STOPPED 1
/// ... SERVICE_PAUSED 7); 0 and "" for anything else.
pub fn service_state_text(state: u32) -> (u32, &'static str) {
    match state {
        1 => (32205, "Stopped"),
        2 => (32204, "Starting"),
        3 => (32206, "Stopping"),
        4 => (32203, "Running"),
        5 => (32200, "Continuing"),
        6 => (32202, "Pausing"),
        7 => (32201, "Paused"),
        _ => (0, ""),
    }
}

/// Whether `GetSelectedServicesState` counts a state as running (Continuing, Running,
/// Starting); Paused, Pausing, Stopped and Stopping count as stopped.
pub fn service_running(state: u32) -> bool {
    matches!(state, 2 | 4 | 5)
}

/// The Services rows (`WdcServiceMonitor::UpdateService`): Name, PID (empty when 0, the
/// 0x40400000 format), Description (the display name), Status, Group. Rows keep the service
/// manager's order; the list sorts them.
pub fn services_rows(snap: &Snapshot) -> Vec<Row> {
    snap.all_services
        .iter()
        .map(|s| {
            let mut r = Row { depth: 0, kind: RowKind::Service, pid: (s.pid != 0).then_some(s.pid), ..Default::default() };
            let c = &mut r.cells;
            c.insert("Name", Cell::text(s.name.clone()));
            c.insert("PID", Cell::num(if s.pid == 0 { String::new() } else { s.pid.to_string() }, s.pid as f64));
            c.insert("Description", Cell::text(s.display_name.clone()));
            let (id, text) = service_state_text(s.state);
            c.insert("Status", Cell::num(text.to_string(), id as f64));
            c.insert("Group", Cell::text(s.group.clone()));
            r
        })
        .collect()
}

/// Details "Description" (second elevated run): PID 0 "Percentage of time the processor is
/// idle" (32353); kernel processes "NT Kernel & System"; Edge/WebView2 role names as on the
/// Processes page (plain inside a package, work-unit style otherwise); otherwise the
/// FileDescription, or the image name when there is none. No WOW suffix.
pub fn details_description(p: &Process, all: &[Process]) -> String {
    if p.pid == 0 {
        return "Percentage of time the processor is idle".into();
    }
    if p.pid == 4 || (1..=4).contains(&p.classification) {
        return "NT Kernel & System".into();
    }
    // Only WebView2 processes get role names here; msedge.exe keeps "Microsoft Edge".
    if let Some(r) = edge_role(p).filter(|r| r.webview) {
        let host = if r.host_exe.is_empty() { None } else { all.iter().find(|q| q.name.eq_ignore_ascii_case(&r.host_exe)).map(process_name) };
        return edge_name(&r, p.info.package_identity.is_empty(), host.as_deref());
    }
    let d = p.info.description.trim();
    if d.is_empty() {
        p.name.clone()
    } else {
        d.to_string()
    }
}

/// `WdcApplicationsMonitor::IsCriticalProcess` for one process of a snapshot (the critical
/// byte at WAI+0x4BC that End task's confirmation tests).
pub fn is_critical_process(snap: &Snapshot, p: &Process) -> bool {
    let g = Grouping { procs: &snap.processes, windows: &snap.windows, features: snap.features, self_pid: std::process::id() };
    g.is_critical(p, &PathTables::new(&snap.features))
}

/// Builds the Processes tree for a snapshot.
pub fn build_tree(snap: &Snapshot, self_pid: u32) -> Tree {
    let g = Grouping { procs: &snap.processes, windows: &snap.windows, features: snap.features, self_pid };
    g.build(&PathTables::new(&snap.features))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_history_cells() {
        let nf = NumberFormat::from_user_locale();
        let cps = 3_500_000_000;
        assert_eq!(app_history_duration(0, cps), "0:00:00");
        // anything from one 100 ns tick to below a second is one second; less than a tick is 0
        assert_eq!(app_history_duration(1, cps), "0:00:00");
        assert_eq!(app_history_duration(1000, cps), "0:00:01");
        assert_eq!(app_history_duration(cps * 3725, cps), "1:02:05");
        assert_eq!(app_history_mb(0, &nf), "0 MB");
        assert_eq!(app_history_mb(1, &nf), "0.1 MB");
        assert_eq!(app_history_mb(13_736_345, &nf), "13.1 MB");
        // CPU: 5 s of a 50 s total is a share of 0.1, not above it: level 2 (total > 10 s)
        assert_eq!(app_history_level(5 * cps, 50 * cps, true, cps), 2);
        assert_eq!(app_history_level(26 * cps, 50 * cps, true, cps), 5);
        assert_eq!(app_history_level(1, 5 * cps, true, cps), 1);
        // network: 20 MiB of 30 MiB (share 0.67, total above 26 MiB) is level 5
        assert_eq!(app_history_level(20 << 20, 30 << 20, false, cps), 5);
        assert_eq!(app_history_level(1 << 20, 8 << 20, false, cps), 2);
        assert_eq!(app_history_level(0, 0, false, cps), 1);
    }

    #[test]
    fn app_history_rows_newest_first_and_hidden_without_show_all() {
        use tm_data::apphistory::{AppHistory, Entry, Usage, TYPE_DESKTOP, TYPE_PACKAGE};
        let nf = NumberFormat::from_user_locale();
        let mut live = Usage::default();
        live.v[0] = 3_500_000_000;
        live.seen = 1;
        let mut usage = live;
        usage.v[0] *= 10;
        let h = AppHistory {
            cycles_per_second: 3_500_000_000,
            entries: vec![
                Entry { key: 1, item_type: TYPE_PACKAGE, name: "Calculator".into(), live_row: true, ..Default::default() },
                Entry { key: 2, item_type: TYPE_DESKTOP, name: "a.exe".into(), usage, live, live_row: true, ..Default::default() },
                Entry { key: 3, item_type: TYPE_DESKTOP, name: "b.exe".into(), usage, ..Default::default() },
            ],
            ..Default::default()
        };
        let v = app_history_view(&h, &nf, true, false);
        let rows = &v.sections[0].rows;
        assert_eq!(rows.iter().map(|r| r.app).collect::<Vec<_>>(), [Some(3), Some(2), Some(1)]);
        assert!(rows[0].clone_only && !rows[1].clone_only);
        assert_eq!(rows[1].cells["CPU time"].text, "0:00:10");
        assert_eq!(rows[1].cells["CPU time"].original.as_deref(), Some("0:00:01"));
        assert!(rows[2].app_heat[0] & HEAT_DATA == 0 && rows[1].app_heat[0] & HEAT_DATA != 0);
        let v = app_history_view(&h, &nf, false, true);
        assert_eq!(v.sections[0].rows.iter().map(|r| r.app).collect::<Vec<_>>(), [Some(1)]);
    }

    #[test]
    fn startup_rows_newest_first_with_zero_values() {
        use tm_data::startup::{Item, Startup, IMPACT_HIGH, IMPACT_NONE, IMPACT_NOT_MEASURED};
        let nf = NumberFormat::from_user_locale();
        let s = Startup {
            items: vec![
                Item { key: 1, name: "first".into(), enabled: true, impact: IMPACT_NOT_MEASURED, location_type: 37503, ..Default::default() },
                Item { key: 2, name: "second".into(), enabled: false, impact: IMPACT_HIGH, measured: true, cpu_ms: 0.4, disk_mb: 0.04, location_type: 37504, ..Default::default() },
            ],
            bios_seconds: Some(21.05),
        };
        let v = startup_view(&s, &nf);
        let rows = &v.sections[0].rows;
        assert_eq!(rows.iter().map(|r| r.startup).collect::<Vec<_>>(), [Some(2), Some(1)]);
        let (first, second) = (&rows[1], &rows[0]);
        assert_eq!(first.cells["Disk I/O at startup"].text, "0 MB");
        assert_eq!(first.cells["CPU at startup"].text, "0 ms");
        assert_eq!(first.cells["Startup status"].value, Some(36003.0));
        assert_eq!(first.cells["Startup type"].text, "Registry");
        assert_eq!(second.cells["CPU at startup"].text, "1 ms");
        assert_eq!(second.cells["Disk I/O at startup"].text, "0.1 MB");
        assert_eq!(second.cells["Startup impact"].text, "High");
        assert_eq!(second.cells["Startup impact"].original_value, Some(IMPACT_NONE as f64));
        assert!(first.cells["Startup impact"].original.is_none());
    }

    #[test]
    fn users_child_names_skip_processes_page_additions() {
        let mut p = Process { pid: 1234, name: "svchost.exe".into(), ..Default::default() };
        std::sync::Arc::make_mut(&mut p.info).description = "Host Process for Windows Services".into();
        assert_eq!(users_child_name(&p), "svchost.exe");
        p.name = "conhost.exe".into();
        std::sync::Arc::make_mut(&mut p.info).description = "Console Window Host".into();
        assert_eq!(users_child_name(&p), "Console Window Host");
    }
}
