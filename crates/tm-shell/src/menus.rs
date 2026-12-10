//! Win32 popup menus built from the original's menu resources (tm-res `menu`), filtered the
//! way `TmCommandBar::_FixPopupMenu` filters them for the row under the menu, and the column
//! menu of the Processes header (`AtmColumnHeader::SelectColumns`).
//!
//! Item types (`_tagTM_ITEMTYPE`, read from the automation ids of the real app's rows):
//! 0x2 process, 0x40 window, 0x200 service, 0x80000000 group, 0x10 restartable (Explorer),
//! 0x400 service host, 0x100000 immersive, 0x200000 immersive broker, 0x400000 desktop band,
//! 0x2000000 kernel or synthetic row, 0x20000000 Task Manager itself (+0x800000 on its process).

use tm_res::MenuItem;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::WindowsAndMessaging::*;

pub mod item {
    pub const PROCESS: u32 = 0x2;
    pub const RESTARTABLE: u32 = 0x10;
    pub const WINDOW: u32 = 0x40;
    pub const SERVICE: u32 = 0x200;
    pub const SERVICE_HOST: u32 = 0x400;
    pub const IMMERSIVE: u32 = 0x10_0000;
    pub const BROKER: u32 = 0x20_0000;
    pub const DESKTOP: u32 = 0x40_0000;
    pub const SELF_PROCESS: u32 = 0x80_0000;
    pub const KERNEL: u32 = 0x200_0000;
    pub const SELF: u32 = 0x2000_0000;
    pub const GROUP: u32 = 0x8000_0000;
}

/// Command ids (Taskmgr.exe.mui menus).
pub mod cmd {
    pub const EFFICIENCY_MODE: u32 = 30409;
    pub const GO_TO_DETAILS: u32 = 30432;
    pub const EXPAND: u32 = 30437;
    pub const COLLAPSE: u32 = 30438;
    pub const RESTART: u32 = 30450;
    pub const END_TASK: u32 = 30451;
    pub const DEBUG: u32 = 30452;
    pub const CREATE_DUMP_OLD: u32 = 30453;
    pub const OPEN_FILE_LOCATION: u32 = 30455;
    pub const SEARCH_ONLINE: u32 = 30456;
    pub const PROPERTIES: u32 = 30457;
    pub const SWITCH_TO: u32 = 30458;
    pub const STOP_SERVICE: u32 = 30459;
    pub const OPEN_SERVICES: u32 = 30460;
    pub const RUN_NEW_TASK: u32 = 30467;
    pub const ALWAYS_ON_TOP: u32 = 30468;
    pub const RESOURCE_FIRST: u32 = 30482;
    pub const RESOURCE_LAST: u32 = 30487;
    pub const BRING_TO_FRONT: u32 = 30495;
    pub const MINIMIZE: u32 = 30496;
    pub const MAXIMIZE: u32 = 30497;
    pub const LIVE_DUMP_MENU: u32 = 30534;
    pub const FULL_LIVE_DUMP: u32 = 30512;
    pub const KERNEL_STACKS_DUMP: u32 = 30513;
    pub const LIVE_DUMP_SETTINGS: u32 = 30514;
    pub const RESOURCE_MENU: u32 = 30531;
    pub const PROVIDE_FEEDBACK: u32 = 44008;
    pub const CREATE_MEMORY_DUMP: u32 = 48064;
    /// "Search o&nline" in the Details menu.
    pub const SEARCH_ONLINE_DETAILS: u32 = 30422;
    pub const END_PROCESS: u32 = 30400;
    pub const END_PROCESS_TREE: u32 = 30401;
    pub const GO_TO_SERVICES: u32 = 30433;
    pub const SET_AFFINITY: u32 = 30410;
    pub const WAIT_CHAIN: u32 = 30411;
    pub const UAC_VIRTUALIZATION: u32 = 30454;
    /// Menu 30202 (the Services list): Start, Stop, Restart; then Open Services (30460),
    /// Search online (30422) and Go to details (30432).
    pub const SEND_MESSAGE: u32 = 30462;
    pub const SWITCH_USER: u32 = 30463;
    pub const DISCONNECT: u32 = 30464;
    pub const SIGN_OFF: u32 = 30465;
    pub const MANAGE_USER_ACCOUNTS: u32 = 30466;
    pub const CONNECT: u32 = 30498;
    pub const START_SERVICE: u32 = 30415;
    pub const STOP_SERVICE_LIST: u32 = 30416;
    pub const RESTART_SERVICE: u32 = 30417;
    /// Menu 30213 and the Startup apps command bar: Enable (37603), Disable (37602).
    pub const ENABLE_STARTUP: u32 = 37603;
    pub const DISABLE_STARTUP: u32 = 37602;
}

/// The processes whose rows carry the kernel item flag 0x2000000: System, the synthetic rows,
/// classifications 1-4, and System Idle Process (observed on Details: its menu greys what
/// System's does, and Create memory dump file, Open file location and Properties too).
pub fn is_kernel_process(p: &tm_data::snapshot::Process) -> bool {
    p.pid == 0 || p.pid == 4 || p.synthetic || (1..=4).contains(&p.classification)
}

/// A row's `_tagTM_ITEMTYPE` from the snapshot (see the module comment).
pub fn item_type(snap: Option<&tm_data::snapshot::Snapshot>, kind: tm_model::views::RowKind, pid: Option<u32>, hwnd: Option<usize>) -> u32 {
    use item::*;
    use tm_model::views::RowKind;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    let self_pid = std::process::id();
    let proc_of = |pid: u32| snap.and_then(|s| s.processes.iter().find(|p| p.pid == pid));
    match kind {
        RowKind::Window => {
            let mut owner = 0u32;
            if let Some(h) = hwnd {
                unsafe { GetWindowThreadProcessId(HWND(h as *mut _), Some(&mut owner)) };
            }
            WINDOW | if owner == self_pid { SELF } else { 0 }
        }
        RowKind::Service => SERVICE | if pid.and_then(proc_of).is_some_and(|p| p.name.eq_ignore_ascii_case("svchost.exe")) { SERVICE_HOST } else { 0 },
        // the own session adds 0x10000000; the grid sets it
        RowKind::User => 1,
        // the grid takes the item's own type from the startup data
        RowKind::Startup => 0x2000,
        // the grid takes the entry's own type from the App history data
        RowKind::AppHistory => 2,
        RowKind::Group | RowKind::Process => {
            let mut f = PROCESS | if kind == RowKind::Group { GROUP } else { 0 };
            if let Some(p) = pid.and_then(proc_of) {
                if is_kernel_process(p) {
                    f |= KERNEL;
                }
                f |= match p.info.ui_context {
                    Some(1) => IMMERSIVE,
                    Some(2) => BROKER,
                    _ => 0,
                };
                // observed (UIA ids, elevated): only processes of the interactive session carry
                // it; session-0 services and service hosts don't
                let session = snap.map(|s| s.processes.iter().find(|q| q.pid == std::process::id()).map(|q| q.session_id).unwrap_or(1)).unwrap_or(1);
                if kind == RowKind::Process && p.info.ui_context == Some(0) && !p.synthetic && p.pid > 4 && p.session_id == session {
                    f |= DESKTOP;
                }
                if p.name.eq_ignore_ascii_case("explorer.exe") {
                    f |= RESTARTABLE;
                }
                if p.name.eq_ignore_ascii_case("svchost.exe") {
                    f |= SERVICE_HOST;
                }
                if p.pid == self_pid {
                    f |= SELF | SELF_PROCESS;
                }
            }
            f
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct State {
    pub show: bool,
    pub enable: bool,
    pub checked: bool,
    /// Radio check (CheckMenuRadioItem) instead of a check mark.
    pub radio: bool,
}

impl State {
    pub const SHOW: State = State { show: true, enable: true, checked: false, radio: false };
    pub const HIDE: State = State { show: false, enable: false, checked: false, radio: false };
    pub const DISABLED: State = State { show: true, enable: false, checked: false, radio: false };
}

/// Everything the row-menu filter needs about the row and the machine.
pub struct RowContext {
    pub item_type: u32,
    pub pid: Option<u32>,
    pub expandable: bool,
    pub expanded: bool,
    /// `TmCanSwitchTo`: the process info's own flags show an immersive or broker UI context
    /// (desktop processes have no Switch to on the Processes page).
    pub efficiency_on: bool,
    pub efficiency_denied: bool,
    pub resource_pct: [bool; 3],
    /// The row is on the Users page (tab 4): Switch to follows `TmCanSwitchTo`'s tab-4 rule.
    pub users_page: bool,
    /// The process has a window in Task Manager's window list (`TmCanSwitchTo` tab 4).
    pub has_window: bool,
    /// Details: the Set priority item to radio-check (`GetProcessCurrentPriorityCommand`), none
    /// when the first selected row has no process.
    pub priority: Option<u32>,
    /// Details: the six Set priority items are greyed (`crate::priority::menu_greyed`).
    pub priority_greyed: bool,
    /// Details: `GetSelectedProcessCount` counts more than one row, which greys Set affinity
    /// (`WdcListView::OnMessage` 0x1400ce4d0).
    pub multi_process: bool,
}

/// What menu 30213 needs about a startup item: its item type and its
/// `WdcStartupMonitor::GetState` (8 enabled, 9 disabled, 0xF and 0xE when the user can't
/// change it).
pub struct StartupContext {
    pub item_type: u32,
    pub state: u32,
}

/// Menu 30213 (`TmCommandBar::_ItemTypeSpecificMenuItemShowCB` 0x1400e4818 for a 0x2000 item):
/// of Enable and Disable only the one that applies shows, greyed when the user can't change
/// the item; Open file location and Properties are greyed for an item whose file doesn't
/// exist (0x8000; with feature 62257399, off here, Properties stays on for a packaged one);
/// Expand and Collapse only for an item with processes under it (none in the clone).
pub fn startup_row_state(id: u32, c: &StartupContext) -> State {
    let missing = c.item_type & 0x8000 != 0;
    match id {
        cmd::EXPAND | cmd::COLLAPSE => State::HIDE,
        cmd::ENABLE_STARTUP => match c.state {
            9 => State::SHOW,
            0xE => State::DISABLED,
            _ => State::HIDE,
        },
        cmd::DISABLE_STARTUP => match c.state {
            8 => State::SHOW,
            0xF => State::DISABLED,
            _ => State::HIDE,
        },
        cmd::OPEN_FILE_LOCATION | cmd::PROPERTIES if missing => State::DISABLED,
        _ => State::SHOW,
    }
}

/// Menu 30214 for an App history row (`TmCommandBar::_ItemTypeSpecificMenuItemShowCB` and
/// `_ItemSpecificMenuItemShowCB` for tab 2, observed): Switch to, the default item, only for a
/// package with one app (0x40000, Settings included; 0x20000 for an app); Search online and
/// Properties hidden for those, greyed for the special rows (0x20: "Uninstalled processes",
/// "System interrupts") and shown for the others, packages of several apps included.
pub fn app_history_row_state(id: u32, item_type: u64) -> State {
    let app = item_type & 0x60000 != 0;
    match id {
        cmd::SWITCH_TO if app => State::SHOW,
        cmd::SWITCH_TO => State::HIDE,
        cmd::SEARCH_ONLINE | cmd::PROPERTIES if app => State::HIDE,
        cmd::SEARCH_ONLINE | cmd::PROPERTIES if item_type & 0x20 != 0 => State::DISABLED,
        _ => State::SHOW,
    }
}

/// What `_IsUserContextMenuEnabled` needs about a user row.
pub struct UserContext {
    pub expandable: bool,
    pub expanded: bool,
    /// The session Task Manager runs in (item flag 0x10000000).
    pub own: bool,
    /// `RunTimeSettings::IsUserAdmin`.
    pub admin: bool,
    pub disconnected: bool,
    /// Fast user switching is allowed and this is not a remote session (`GetSystemMetrics(
    /// SM_REMOTESESSION)`, `IsUserGuest`, `TmIsFastUserSwitchingEnabled`).
    pub can_switch: bool,
}

/// Menu 30211 for a user row (`TmCommandBar::_IsUserContextMenuEnabled` 0x1401a46a0): an item
/// that is not enabled is removed, except Disconnect on the own session.
pub fn user_row_state(id: u32, c: &UserContext) -> State {
    let on = |b: bool| if b { State::SHOW } else { State::HIDE };
    match id {
        cmd::EXPAND => on(c.expandable && !c.expanded),
        cmd::COLLAPSE => on(c.expandable && c.expanded),
        cmd::SEND_MESSAGE | cmd::SIGN_OFF => on(!c.own && c.admin),
        cmd::SWITCH_USER => on(!c.own && c.can_switch),
        cmd::DISCONNECT => {
            let enable = !c.disconnected && (c.admin || c.own);
            State { show: enable || c.own, enable, ..State::SHOW }
        }
        cmd::CONNECT => on(!c.own),
        _ => State::SHOW,
    }
}

/// `TmCommandBar::_ItemTypeSpecificMenuItemShowCB` + `_PageSpecificMenuItemShowCB` +
/// `_ItemSpecificMenuItemShowCB` for the Processes page (tab 0).
pub fn processes_row_state(id: u32, c: &RowContext) -> State {
    use item::*;
    let t = c.item_type;
    let group = t & GROUP != 0;
    let mut s = State::SHOW;
    match id {
        cmd::EXPAND => return if c.expandable && !c.expanded { State::SHOW } else { State::HIDE },
        cmd::COLLAPSE => return if c.expandable && c.expanded { State::SHOW } else { State::HIDE },
        // Small view only (`_PageSpecificMenuItemShowCB`, page 8).
        cmd::RUN_NEW_TASK | cmd::ALWAYS_ON_TOP => return State::HIDE,
        // TmCanSwitchTo, tab 4: a window row; a process with a window (an immersive process
        // or broker other than Explorer when its UI state says so, inferred to be the same)
        cmd::SWITCH_TO if c.users_page => {
            if t & (SELF | SERVICE | 0x800 | 1) != 0 || group {
                return State::HIDE;
            }
            if t & WINDOW != 0 {
                return State::SHOW;
            }
            return if t & PROCESS != 0 && c.has_window { State::SHOW } else { State::HIDE };
        }
        cmd::SWITCH_TO | cmd::MINIMIZE | cmd::MAXIMIZE => {
            if t & SELF != 0 {
                return State::HIDE;
            }
            if group {
                return State::DISABLED;
            }
            // TmCanSwitchTo (page 0).
            if t & (SERVICE | 0x800 | 1) != 0 {
                return State::HIDE;
            }
            if t & WINDOW != 0 {
                return State::SHOW;
            }
            if t & PROCESS != 0 && (t & (IMMERSIVE | BROKER) == 0 || t & RESTARTABLE != 0) {
                return State::HIDE;
            }
        }
        cmd::BRING_TO_FRONT => return if t & WINDOW != 0 && t & SELF == 0 { State::SHOW } else { State::HIDE },
        cmd::EFFICIENCY_MODE => {
            if group || t & 1 != 0 || t & KERNEL != 0 {
                return State::DISABLED;
            }
            if c.efficiency_denied {
                return State::DISABLED;
            }
            s.checked = c.efficiency_on;
        }
        cmd::GO_TO_DETAILS if group => return State::DISABLED,
        cmd::RESTART => return if t & RESTARTABLE != 0 { State::SHOW } else { State::HIDE },
        cmd::END_TASK => {
            if t & RESTARTABLE != 0 {
                return State::HIDE;
            }
            if t & 1 != 0 || t & KERNEL != 0 {
                return State::DISABLED;
            }
        }
        cmd::DEBUG | cmd::CREATE_DUMP_OLD | cmd::CREATE_MEMORY_DUMP => {
            if id == cmd::CREATE_DUMP_OLD || (id == cmd::DEBUG && !crate::dump::debugger_installed()) {
                return State::HIDE;
            }
            if t & KERNEL != 0 && c.pid == Some(4) {
                return State::HIDE;
            }
            if t & KERNEL != 0 || group {
                return State::DISABLED;
            }
        }
        cmd::OPEN_FILE_LOCATION | cmd::PROPERTIES => {
            if group {
                return State::DISABLED;
            }
            // Fake PIDs (System interrupts) have no file.
            if t & KERNEL != 0 && c.pid.is_some_and(|p| p < 4 || p >= 0xFFFF_FFF0) {
                return State::DISABLED;
            }
        }
        cmd::PROVIDE_FEEDBACK => s.enable = feedback_hub_installed(),
        // `_FixPopupMenu` 0x1400e40b0: the live dump submenu greyed while
        // `GetLKDEnableStateInRegistry` says full live kernel reports are off
        cmd::LIVE_DUMP_MENU if crate::dump::live_reports_off() => return State::DISABLED,
        cmd::RESOURCE_FIRST..=cmd::RESOURCE_LAST => {
            let which = ((id - cmd::RESOURCE_FIRST) / 2) as usize;
            let percents = (id - cmd::RESOURCE_FIRST) % 2 == 0;
            s.radio = true;
            s.checked = c.resource_pct[which] == percents;
        }
        _ => {}
    }
    if group && matches!(id, cmd::SWITCH_TO | cmd::GO_TO_DETAILS) {
        s.enable = false;
    }
    s
}

/// The Details row menu (30200/30218) for a process. The Details page (tab 1) has its own
/// filter in `WdcListView::OnMessage` 0x1400ce4d0, decompiled for Efficiency mode and Set
/// priority (greyed by `priority_greyed`, the radio on `priority`, greyed or not); the clone
/// applies the Processes rules to the other items both menus share and enables the remaining
/// Details-only ones for ordinary processes.
pub fn details_row_state(id: u32, c: &RowContext) -> State {
    use item::*;
    let t = c.item_type;
    match id {
        cmd::SET_AFFINITY => {
            if t & KERNEL != 0 || c.multi_process {
                State::DISABLED
            } else {
                State::SHOW
            }
        }
        cmd::END_PROCESS | cmd::END_PROCESS_TREE | cmd::WAIT_CHAIN | cmd::UAC_VIRTUALIZATION => {
            if t & KERNEL != 0 {
                State::DISABLED
            } else {
                State::SHOW
            }
        }
        // observed: greyed on System and System Idle Process, enabled on Notepad (no services)
        cmd::GO_TO_SERVICES => {
            if t & KERNEL != 0 {
                State::DISABLED
            } else {
                State::SHOW
            }
        }
        cmd::SEARCH_ONLINE_DETAILS => State::SHOW,
        crate::priority::REALTIME..=crate::priority::LOW => State { show: true, enable: !c.priority_greyed, checked: c.priority == Some(id), radio: true },
        _ => processes_row_state(id, c),
    }
}

/// `_ShouldShowSubMenuCB`: the live kernel dump submenu only on System (PID 4), elevated.
pub fn processes_submenu_shown(id: u32, c: &RowContext) -> bool {
    match id {
        cmd::LIVE_DUMP_MENU => c.pid == Some(4) && c.item_type & item::KERNEL != 0 && tm_data::collector::is_elevated(),
        _ => true,
    }
}

/// `RunTimeSettings::IsFeedbackHubInstalled`: the Feedback Hub package is registered.
fn feedback_hub_installed() -> bool {
    let mut len = 0u32;
    let r = unsafe {
        windows::Win32::Storage::Packaging::Appx::GetPackagesByPackageFamily(
            windows::core::w!("Microsoft.WindowsFeedbackHub_8wekyb3d8bbwe"),
            &mut len,
            None,
            &mut 0u32,
            None,
        )
    };
    (r.0 == 0 || r.0 == 122) && len > 0
}

/// Builds a popup from `item`'s children, asking `state` for each command and `submenu` for
/// each submenu. Separators at either end or next to another separator are dropped, as
/// `_FixPopupMenu` drops them; `default` is made the bold default item when it is enabled.
pub fn build(item: &MenuItem, state: &dyn Fn(u32) -> State, submenu: &dyn Fn(u32) -> bool, defaults: &[u32]) -> HMENU {
    unsafe {
        let m = CreatePopupMenu().unwrap_or_default();
        let mut last_sep = true;
        let mut default_set = false;
        for c in &item.children {
            if c.is_separator() {
                if !last_sep {
                    let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
                    last_sep = true;
                }
                continue;
            }
            let text = HSTRING::from(c.text.as_str());
            if !c.children.is_empty() {
                if c.id != 0 && !submenu(c.id) {
                    continue;
                }
                let sub = build(c, state, submenu, &[]);
                // a submenu's own state can grey it (the live dump submenu, by position in the
                // original: EnableMenuItem(MF_BYPOSITION | MF_GRAYED))
                let mut f = MF_POPUP;
                if c.id != 0 && !state(c.id).enable {
                    f |= MF_GRAYED;
                }
                let _ = AppendMenuW(m, f, sub.0 as usize, &text);
                last_sep = false;
                continue;
            }
            let s = state(c.id);
            if !s.show {
                continue;
            }
            let mut f = MF_STRING;
            if !s.enable {
                f |= MF_GRAYED;
            }
            let _ = AppendMenuW(m, f, c.id as usize, &text);
            if s.checked {
                if s.radio {
                    let _ = CheckMenuRadioItem(m, c.id, c.id, c.id, MF_BYCOMMAND.0);
                } else {
                    let _ = CheckMenuItem(m, c.id, (MF_BYCOMMAND | MF_CHECKED).0);
                }
            }
            if s.enable && !default_set && defaults.contains(&c.id) {
                let _ = SetMenuDefaultItem(m, c.id, 0);
                default_set = true;
            }
            last_sep = false;
        }
        // A trailing separator.
        let n = GetMenuItemCount(Some(m));
        if n > 0 && GetMenuState(m, (n - 1) as u32, MF_BYPOSITION) & MF_SEPARATOR.0 != 0 {
            let _ = DeleteMenu(m, (n - 1) as u32, MF_BYPOSITION);
        }
        m
    }
}

thread_local! {
    /// Dark mode: menus are owner-drawn like the original's ImmersiveContextMenuHelper.
    static IMMERSIVE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Where the next `track` opens instead of the cursor (set for the Apps key and Shift+F10).
    static ANCHOR: std::cell::Cell<Option<(i32, i32)>> = const { std::cell::Cell::new(None) };
}

/// The next menu opens with its top-left at this screen point (observed: the original opens a
/// list's row menu from the keyboard at the focused item's bottom-left).
pub fn set_anchor(at: Option<(i32, i32)>) {
    ANCHOR.with(|c| c.set(at));
}

/// Set by the shell when the theme changes (owner-drawn unless a contrast theme is on; the
/// original's `Settings::IsDarkModeEnabled` gate means "XAML UI", not the theme).
pub fn set_immersive(on: bool) {
    IMMERSIVE.with(|c| c.set(on));
    crate::immersive_menu::set_dark(crate::theme::system_uses_dark());
}

/// Shows the menu at the cursor (or the anchor) and returns the chosen command (0 when
/// dismissed).
pub fn track(hwnd: HWND, m: HMENU) -> u32 {
    unsafe {
        let mut pt = POINT::default();
        match ANCHOR.with(|c| c.take()) {
            Some((x, y)) => pt = POINT { x, y },
            None => {
                let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
            }
        }
        let _ = SetForegroundWindow(hwnd);
        let immersive = IMMERSIVE.with(|c| c.get());
        if immersive {
            crate::immersive_menu::apply(m);
        }
        let r = TrackPopupMenu(m, TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY, pt.x, pt.y, Some(0), hwnd, None);
        let _ = DestroyMenu(m);
        if immersive {
            crate::immersive_menu::release();
        }
        r.0 as u32
    }
}

/// A popup menu at a point (screen pixels) with TrackPopupMenuEx(TPM_RETURNCMD |
/// TPM_VERPOSANIMATION), as `WdcMonitor::DashboardEngineMenu` shows the engine list.
pub fn track_at(hwnd: HWND, m: HMENU, x: i32, y: i32) -> u32 {
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let immersive = IMMERSIVE.with(|c| c.get());
        if immersive {
            crate::immersive_menu::apply(m);
        }
        let r = TrackPopupMenuEx(m, (TPM_RETURNCMD | TPM_VERPOSANIMATION).0, x, y, hwnd, None);
        let _ = DestroyMenu(m);
        if immersive {
            crate::immersive_menu::release();
        }
        r.0 as u32
    }
}

/// `AtmColumnHeader::SelectColumns`: one item per column in default order (skipping those
/// flagged not-in-menu), checked when shown, grayed when unavailable, command id = catalog
/// index + 1; then a separator and the Resource values submenu (menu 30216). Returns the
/// chosen command: a column index + 1, or a Resource values command id.
pub fn column_menu(hwnd: HWND, defs: &[tm_model::columns::ColumnDef], cols: &[tm_model::columns::ColumnState], resource_pct: [bool; 3]) -> u32 {
    use tm_model::columns::flags;
    unsafe {
        let m = CreatePopupMenu().unwrap_or_default();
        let mut idx: Vec<usize> = (0..defs.len()).collect();
        idx.sort_by_key(|&i| defs[i].order);
        for i in idx {
            let f = cols[i].flags;
            if f & flags::NOT_IN_MENU != 0 {
                continue;
            }
            let mut mf = MF_STRING;
            if f & flags::HIDDEN == 0 {
                mf |= MF_CHECKED;
            }
            if f & flags::UNAVAILABLE != 0 {
                mf |= MF_GRAYED;
            }
            let _ = AppendMenuW(m, mf, i + 1, &HSTRING::from(tm_res::mui(defs[i].header)));
        }
        if let Some(rv) = tm_res::menu(30216) {
            let sub = build(&rv, &|id| {
                let which = ((id.saturating_sub(cmd::RESOURCE_FIRST)) / 2) as usize;
                let percents = (id - cmd::RESOURCE_FIRST) % 2 == 0;
                State { show: true, enable: true, checked: resource_pct.get(which).copied().unwrap_or(false) == percents, radio: true }
            }, &|_| true, &[]);
            let _ = AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null());
            let label = tm_res::menu(30208)
                .and_then(|p| p.children.iter().find(|c| c.id == cmd::RESOURCE_MENU).map(|c| c.text.clone()))
                .unwrap_or_default();
            let _ = AppendMenuW(m, MF_POPUP, sub.0 as usize, &HSTRING::from(label));
        }
        track(hwnd, m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The original's menus 30214 (observed): Calculator and Settings "Switch to" only, a
    /// desktop row, System and a package of several apps Search online and Properties, the
    /// special rows both greyed.
    #[test]
    fn app_history_menu_by_item_type() {
        let row = |t: u64| [cmd::SWITCH_TO, cmd::SEARCH_ONLINE, cmd::PROPERTIES].map(|c| {
            let s = app_history_row_state(c, t);
            (s.show, s.enable)
        });
        let (show, grey, hide) = ((true, true), (true, false), (false, false));
        assert_eq!(row(0x40000), [show, hide, hide]);
        assert_eq!(row(0x1040000), [show, hide, hide]);
        assert_eq!(row(0x2), [hide, show, show]);
        assert_eq!(row(0x80000), [hide, show, show]);
        assert_eq!(row(0x22), [hide, grey, grey]);
    }

    /// The Details menu observed on System Idle Process (PID 0) and System (PID 4) against
    /// Notepad, elevated: End task, End process tree, Efficiency mode, Set affinity, Analyze wait
    /// chain, UAC virtualization and Go to service(s) greyed on both; Create memory dump file,
    /// Open file location and Properties also greyed on PID 0; Search online enabled.
    #[test]
    fn details_menu_on_kernel_rows() {
        let p = |pid: u32| tm_data::snapshot::Process { pid, ..Default::default() };
        assert!(is_kernel_process(&p(0)) && is_kernel_process(&p(4)) && !is_kernel_process(&p(1234)));
        let ctx = |pid: u32, item_type: u32| RowContext {
            item_type,
            pid: Some(pid),
            expandable: false,
            expanded: false,
            efficiency_on: false,
            efficiency_denied: false,
            resource_pct: [false; 3],
            users_page: false,
            has_window: false,
            priority: Some(30491),
            priority_greyed: item_type & item::KERNEL != 0,
            multi_process: false,
        };
        let enabled = |c: &RowContext, id: u32| {
            let s = details_row_state(id, c);
            s.show && s.enable
        };
        let kernel = item::PROCESS | item::KERNEL;
        let greyed_on_both = [cmd::END_PROCESS, cmd::END_PROCESS_TREE, cmd::EFFICIENCY_MODE, cmd::SET_AFFINITY, cmd::WAIT_CHAIN, cmd::UAC_VIRTUALIZATION, cmd::GO_TO_SERVICES];
        for pid in [0, 4] {
            for id in greyed_on_both {
                assert!(!enabled(&ctx(pid, kernel), id), "{id} on PID {pid}");
            }
            assert!(enabled(&ctx(pid, kernel), cmd::SEARCH_ONLINE_DETAILS));
        }
        for id in [cmd::CREATE_MEMORY_DUMP, cmd::OPEN_FILE_LOCATION, cmd::PROPERTIES] {
            assert!(!enabled(&ctx(0, kernel), id), "{id} on PID 0");
        }
        assert!(enabled(&ctx(4, kernel), cmd::OPEN_FILE_LOCATION) && enabled(&ctx(4, kernel), cmd::PROPERTIES));
        let notepad = ctx(13360, item::PROCESS);
        for id in greyed_on_both.into_iter().chain([cmd::OPEN_FILE_LOCATION, cmd::PROPERTIES, cmd::CREATE_MEMORY_DUMP, crate::priority::REALTIME]) {
            assert!(enabled(&notepad, id), "{id} on Notepad");
        }
        assert!(!enabled(&ctx(0, kernel), crate::priority::REALTIME));
        // several rows: Set affinity greyed, the rest as for one
        let several = RowContext { multi_process: true, ..ctx(13360, item::PROCESS) };
        assert!(!enabled(&several, cmd::SET_AFFINITY));
        assert!(enabled(&several, cmd::END_PROCESS));
    }
}
