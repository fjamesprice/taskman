//! App history (`WdcAppHistoryMonitor`, taskmgr-exe.md section 19).
//!
//! The original starts its monitor when the page is first shown (`SetView` 0x14019c400 loads
//! the begin time and posts 0x402 to `_InitializeDataSources` 0x14019d590): it lists the
//! installed packaged apps (`shell:AppsFolder`, `_ReconcileImmersiveApplications`
//! 0x14007ad88), maps service names to their executables (`WdcServiceCache` callbacks) and
//! registers three SRUM real-time providers (`_RegisterForSrumData` 0x14019de24: network, CPU,
//! notifications) on its own STA thread. Each callback's records are attributed to an entry
//! (`_ProcessSrumRecordSet` 0x14002e420) and added to its columns.
//!
//! The registration passes the begin time with flag 0x100, which makes SRUM leave out every
//! record before the registration, so the original's values only count from the moment the
//! page was first opened while its line says "Resource usage since" a date up to 30 days back
//! (Known bugs). The clone also reads the records from the begin time to now with
//! `SruQueryStats` (the call the original makes for the day it retires) and adds them first.
//! Each entry keeps the original's values apart (`Entry::live`) for the parity harness and for
//! `TM_APP_HISTORY_LIVE_ONLY`, which turns the history read off.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tm_sys::srum::{self, RecordSet, SrumApi};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, PROPERTYKEY, SYSTEMTIME, WPARAM};

/// Item types (`_tagTM_ITEMTYPE`, the row id's first half): a desktop executable or "System"
/// (2), the other special rows (0x22), a package with one app (0x40000) or several (0x80000),
/// Settings (0x1040000).
pub const TYPE_DESKTOP: u64 = 0x2;
pub const TYPE_SPECIAL: u64 = 0x20;
pub const TYPE_PACKAGE: u64 = 0x40000;
pub const TYPE_MULTI_APP: u64 = 0x80000;
pub const TYPE_SETTINGS: u64 = 0x1000000;

/// Column slots of `Usage::v`, in the original's slot order (`+0x70` CPU time ... `+0x130`
/// Uploads).
pub mod col {
    pub const CPU: usize = 0;
    pub const NETWORK: usize = 1;
    pub const METERED: usize = 2;
    pub const NOTIFICATIONS: usize = 3;
    pub const NON_METERED: usize = 4;
    pub const DOWNLOADS: usize = 5;
    pub const UPLOADS: usize = 6;
}

/// The special rows' mapping strings (`_GetResIdFromMappingID` 0x14011a830).
const UNINSTALLED: &str = "Uninstalled Apps";
const REMOTE: &str = "Remote running Apps";
const SYSTEM: &str = "System";
const SYSTEM_INTERRUPTS: &str = "System interrupts";

/// One entry's values: CPU time in cycles, the network columns in bytes. Bit i of `seen` is
/// set once column i got data (`AddSubtractNewData` 0x14002a45c sets 0x10000 on the column;
/// a column without it shows no heat tint).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub v: [u64; 7],
    pub seen: u8,
}

impl Usage {
    fn apply(&mut self, c: usize, n: u64, add: bool) {
        if n == 0 {
            return;
        }
        self.v[c] = if add { self.v[c].saturating_add(n) } else { self.v[c].saturating_sub(n) };
        self.seen |= 1 << c;
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Entry {
    /// The mapping key (the row id's second half): one counter for every entry, from 1.
    pub key: u64,
    pub item_type: u64,
    pub name: String,
    /// The name the filter matches: the entry's name when its filter entity was made
    /// (`CreateEntityForAppHistoryInfo`), for a package the first app's name, which it keeps
    /// after a package of several apps is renamed (observed: "Mail and Calendar" matches
    /// "mail" but not "calendar"). Empty for a special row (its name).
    pub filter_name: String,
    /// A special row's name as a string id (38510 "Uninstalled processes", 38511 "Remote
    /// processes", 38512 "System", 32350 "System interrupts"); 0 for the others.
    pub name_id: u32,
    /// Icon cache key: the executable's path, "logo:" + an app's AUMID, or a resource.
    pub icon: String,
    /// The mapping's primary string: a desktop entry's path in lower case, a special row's
    /// name, a package's full name. Search online and Properties use it.
    pub primary: String,
    /// A package's apps (AUMIDs), in the order the app list gave them.
    pub apps: Vec<String>,
    /// History and the time since the page was first shown (what the clone shows).
    pub usage: Usage,
    /// Only the time since the page was first shown (what the original shows).
    pub live: Usage,
    /// The original lists the entry too: a packaged app, or an entry a record since the
    /// registration created or touched.
    pub live_row: bool,
    /// `AppHistory::done` when the entry was made.
    pub born: [u64; 2],
}

impl Entry {
    pub fn immersive(&self) -> bool {
        self.item_type & (TYPE_PACKAGE | TYPE_MULTI_APP) != 0
    }

    /// `IsAppHistoryHidden` 0x1400ab8e0, used while "Show history for all processes" is off:
    /// desktop and special rows and Settings are hidden, except an entry named as one of
    /// `m_appsAlwaysVisibleInAppHistory` ("Microsoft Edge", the only one) that has CPU time or
    /// network use.
    pub fn hidden_without_show_all(&self, u: &Usage) -> bool {
        if self.name == "Microsoft Edge" {
            return u.v[col::CPU] == 0 && u.v[col::NETWORK] == 0;
        }
        self.item_type & 0x1000002 != 0
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppHistory {
    /// The start of the period (UTC FILETIME), "Resource usage since" (`+0x4298`).
    pub begin: u64,
    /// The CPU time divisor: the highest `MaxMhz` of the processors x 1,000,000 (`+0x4310`).
    pub cycles_per_second: u64,
    /// Registered for every user's records (`IsUserAdmin`); selects the line's text.
    pub admin: bool,
    /// After Delete usage history the column totals start at 1 (`_ResetUsageData`).
    pub reset: bool,
    /// The history read failed or is off: `usage` only counts since the registration.
    pub live_only: bool,
    /// Record sets processed since the start whose class's levels `_AdjustHeatMaps` computed:
    /// [CPU, network and notifications]. An entry's levels of a group are computed once a set
    /// of it came after the entry (`Entry::born`).
    pub done: [u64; 2],
    /// In creation order; the original's list takes each new entry at its head.
    pub entries: Vec<Entry>,
}

static WANTED: AtomicBool = AtomicBool::new(false);
static SHOW_ALL: AtomicBool = AtomicBool::new(true);
static STARTED: AtomicBool = AtomicBool::new(false);
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
static PUBLISHED: Mutex<Option<Arc<AppHistory>>> = Mutex::new(None);
/// The begin time read from settings (`AppHistoryLastResetTime`), 0 when none.
static LAST_RESET: Mutex<u64> = Mutex::new(0);

const WM_RESET: u32 = 0x8001;

/// Whether samples carry App history (only while its page shows). The first call with `true`
/// starts the monitor, which then runs until the process ends, as the original's does.
pub fn set_wanted(on: bool) {
    WANTED.store(on, Ordering::Relaxed);
    if on && !STARTED.swap(true, Ordering::AcqRel) {
        std::thread::Builder::new().name("app history".into()).spawn(run).ok();
    }
}

pub fn wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

/// Settings > "Show history for all processes" (`AppHistoryShowAllProcesses`, default on).
pub fn set_show_all(on: bool) {
    SHOW_ALL.store(on, Ordering::Relaxed);
}

pub fn show_all() -> bool {
    SHOW_ALL.load(Ordering::Relaxed)
}

/// `TM_APP_HISTORY_LIVE_ONLY`: show the original's values (since the page was first opened)
/// and don't read the history, for side-by-side checks.
pub fn live_only_display() -> bool {
    static V: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *V.get_or_init(|| std::env::var_os("TM_APP_HISTORY_LIVE_ONLY").is_some())
}

/// The settings' `AppHistoryLastResetTime` (UTC FILETIME), before the monitor starts.
pub fn set_last_reset(ft: u64) {
    *LAST_RESET.lock().unwrap() = ft;
}

/// The latest state, None until the monitor has listed the apps.
pub fn current() -> Option<Arc<AppHistory>> {
    PUBLISHED.lock().unwrap().clone()
}

/// Delete usage history (`OnButtonClick` "ResetUsageData" posts 0x404 to `_ResetUsageData`
/// 0x14019e2d0): the begin time becomes now and every value 0. SRUM's own data stays. Returns
/// the new begin time for the settings (`AppHistoryLastResetTime`).
pub fn reset() -> u64 {
    let now = now_filetime();
    *LAST_RESET.lock().unwrap() = now;
    let t = THREAD_ID.load(Ordering::Acquire);
    if t != 0 {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostThreadMessageW(t, WM_RESET, WPARAM(now as usize), LPARAM(0));
        }
    }
    now
}

fn now_filetime() -> u64 {
    let f = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    (f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64
}

const DAY: u64 = 864_000_000_000;
const THIRTY_DAYS: u64 = 30 * DAY;

/// `_LoadBeginTimestamp` 0x14019d758: the last reset time, else the Windows install date
/// (`InstallDate`, Unix seconds); more than 30 days back (or in the future) becomes now less 30
/// days.
fn begin_time(last_reset: u64, now: u64) -> u64 {
    let mut b = last_reset;
    if b == 0 {
        b = install_date().unwrap_or(0);
    }
    match now.checked_sub(b) {
        Some(d) if d <= THIRTY_DAYS - 1 => b,
        _ => now.saturating_sub(THIRTY_DAYS),
    }
}

fn install_date() -> Option<u64> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
    let mut v = 0u32;
    let mut n = 4u32;
    unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &HSTRING::from(r"Software\Microsoft\Windows NT\CurrentVersion"), &HSTRING::from("InstallDate"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut n)) }.ok().ok()?;
    Some((v as u64 + 11_644_473_600) * 10_000_000)
}

fn systemtime(ft: u64) -> SYSTEMTIME {
    let f = windows::Win32::Foundation::FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
    let mut s = SYSTEMTIME::default();
    unsafe {
        let _ = windows::Win32::System::Time::FileTimeToSystemTime(&f, &mut s);
    }
    s
}

/// `_GetProcessorCounts`: the highest `MaxMhz` over the processors, in Hz.
fn cycles_per_second() -> u64 {
    use windows::Win32::System::Power::{CallNtPowerInformation, ProcessorInformation};
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Ppi {
        number: u32,
        max_mhz: u32,
        current_mhz: u32,
        mhz_limit: u32,
        max_idle_state: u32,
        current_idle_state: u32,
    }
    let n = unsafe { windows::Win32::System::Threading::GetActiveProcessorCount(0xFFFF) }.max(1) as usize;
    let mut ppi = vec![Ppi::default(); n];
    let ok = unsafe { CallNtPowerInformation(ProcessorInformation, None, 0, Some(ppi.as_mut_ptr() as *mut _), (n * std::mem::size_of::<Ppi>()) as u32) }.is_ok();
    let mhz = if ok { ppi.iter().map(|p| p.max_mhz).max().unwrap_or(0) } else { 0 };
    (mhz.max(1) as u64) * 1_000_000
}

/// Which records a pass applies: the history (the clone's values only), the callbacks since
/// the registration (both), or the oldest day retired (both, subtracted).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pass {
    History,
    Live,
    Retire,
}

#[derive(Default)]
struct Pending {
    /// Notifications' bytes still to take off svchost's and explorer's rows
    /// (`_HandleDoubleAccounting` 0x14009cf04): network, downloads, metered, non-metered.
    svchost: [u64; 4],
    explorer: [u64; 4],
}

struct Monitor {
    api: Option<SrumApi>,
    handles: Vec<*mut core::ffi::c_void>,
    state: AppHistory,
    index: HashMap<u64, usize>,
    /// Mapping strings (lower case) -> key (`+0x2300` hash table): paths, package full names,
    /// special names, service names' aliases.
    map: HashMap<String, u64>,
    /// Package family name (lower case) -> key, for full names of other versions.
    families: HashMap<String, u64>,
    /// Service name (lower case) -> its executable (`_UpdateServiceMapping`).
    services: HashMap<String, String>,
    next_key: u64,
    user_sid: Vec<u8>,
    dwm_path: String,
    devices: Vec<(String, String)>,
    explorer_path: String,
    svchost_path: String,
    explorer_key: Option<u64>,
    svchost_key: Option<u64>,
    /// Indexed by `usage` (0) and `live` (1).
    pending: [Pending; 2],
    day: u16,
}

/// The callback context: the monitor lives on its thread's stack for the thread's life.
static MONITOR: AtomicUsize = AtomicUsize::new(0);

fn run() {
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED | windows::Win32::System::Com::COINIT_DISABLE_OLE1DDE);
    }
    THREAD_ID.store(unsafe { windows::Win32::System::Threading::GetCurrentThreadId() }, Ordering::Release);
    let live_only = live_only_display();
    let now = now_filetime();
    let admin = crate::collector::is_elevated();
    let mut m = Monitor {
        api: SrumApi::load(),
        handles: Vec::new(),
        state: AppHistory { begin: begin_time(*LAST_RESET.lock().unwrap(), now), cycles_per_second: cycles_per_second(), admin, live_only, ..Default::default() },
        index: HashMap::new(),
        map: HashMap::new(),
        families: HashMap::new(),
        services: HashMap::new(),
        next_key: 1,
        user_sid: current_user_sid(),
        dwm_path: dwm_dos_path(),
        devices: dos_devices(),
        explorer_path: expand(r"%windir%\explorer.exe").to_lowercase(),
        svchost_path: expand(r"%windir%\system32\svchost.exe").to_lowercase(),
        explorer_key: None,
        svchost_key: None,
        pending: Default::default(),
        day: unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }.wDay,
    };
    MONITOR.store(&mut m as *mut Monitor as usize, Ordering::Release);
    m.list_apps();
    m.map_services();
    m.publish();
    m.register();
    if !live_only {
        m.read_history(now);
    }
    m.publish();
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::*;
        // the original checks for a new day at every refresh of its view (`UpdateView`)
        let _ = SetTimer(None, 0, 10_000, None);
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.hwnd == HWND::default() {
                match msg.message {
                    WM_RESET => {
                        m.reset(msg.wParam.0 as u64);
                        continue;
                    }
                    WM_TIMER => {
                        m.new_day();
                        continue;
                    }
                    _ => {}
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

unsafe extern "system" fn callback(ctx: *mut core::ffi::c_void, set: *mut RecordSet) {
    let m = MONITOR.load(Ordering::Acquire) as *mut Monitor;
    if m.is_null() || set.is_null() {
        return;
    }
    // the provider's class rides in the context (the original has one callback per class)
    let class = ctx as usize as u32;
    let m = &mut *m;
    m.process(&*set, class, Pass::Live);
    m.publish();
}

impl Monitor {
    fn publish(&self) {
        *PUBLISHED.lock().unwrap() = Some(Arc::new(self.state.clone()));
    }

    /// `_RegisterForSrumData`: network (0), CPU (1), notifications (2), from the begin time,
    /// flags `(IsUserAdmin + 1) | 0x100`.
    fn register(&mut self) {
        let Some(api) = &self.api else { return };
        let st = systemtime(self.state.begin);
        let flags = if self.state.admin { srum::FLAG_ALL_USERS } else { srum::FLAG_USER } | srum::FLAG_NO_INITIAL_SET;
        for class in [srum::CLASS_NETWORK, srum::CLASS_CPU, srum::CLASS_NOTIFICATIONS] {
            match unsafe { api.register(class, &st, flags, class as usize as *mut _, callback) } {
                Ok((h, set)) => {
                    self.handles.push(h);
                    unsafe { api.free(set) };
                }
                Err(_) => {}
            }
        }
    }

    /// The fix: the records from the begin time to now, through `SruQueryStats` with the
    /// registration's user flag.
    fn read_history(&mut self, now: u64) {
        let Some(api) = self.api.take() else { return };
        let (a, b) = (systemtime(self.state.begin), systemtime(now));
        let flags = if self.state.admin { srum::FLAG_ALL_USERS } else { srum::FLAG_USER };
        let mut ok = true;
        for class in [srum::CLASS_NETWORK, srum::CLASS_CPU, srum::CLASS_NOTIFICATIONS] {
            match api.query(class, &a, &b, flags) {
                Ok(set) if !set.is_null() => {
                    self.process(unsafe { &*set }, class, Pass::History);
                    unsafe { api.free(set) };
                }
                Ok(_) => {}
                Err(_) => ok &= class == srum::CLASS_NOTIFICATIONS,
            }
        }
        self.state.live_only = !ok;
        self.api = Some(api);
    }

    /// `UpdateView` posts 0x403 when the local day changes; `_RetireOldUsageData` 0x14019e490
    /// then moves the begin time to the next midnight (UTC) once it is more than 30 days back,
    /// taking that day's records off with `SruQueryStats`. The original compares the day of the
    /// month with `>` and stores it only then, so after the end of a month it never retires
    /// again (inferred from the code); the clone compares with `!=`.
    fn new_day(&mut self) {
        let d = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() }.wDay;
        if d == self.day {
            return;
        }
        self.day = d;
        let now = now_filetime();
        let begin = self.state.begin;
        if now.saturating_sub(begin) <= THIRTY_DAYS {
            return;
        }
        let next = begin - begin % DAY + DAY;
        if let Some(api) = self.api.take() {
            let (a, b) = (systemtime(begin), systemtime(next));
            let flags = if self.state.admin { srum::FLAG_ALL_USERS } else { srum::FLAG_USER };
            for class in [srum::CLASS_NETWORK, srum::CLASS_CPU, srum::CLASS_NOTIFICATIONS] {
                if let Ok(set) = api.query(class, &a, &b, flags) {
                    if !set.is_null() {
                        self.process(unsafe { &*set }, class, Pass::Retire);
                        unsafe { api.free(set) };
                    }
                }
            }
            self.api = Some(api);
        }
        self.state.begin = next;
        self.publish();
    }

    fn reset(&mut self, now: u64) {
        self.state.begin = now;
        self.state.reset = true;
        for e in &mut self.state.entries {
            // `_ResetULongLongColumn`: a column with a value becomes 0 at heat level 1
            for u in [&mut e.usage, &mut e.live] {
                for c in 0..7 {
                    if u.v[c] != 0 {
                        u.v[c] = 0;
                        u.seen |= 1 << c;
                    }
                }
            }
        }
        self.publish();
    }

    fn new_key(&mut self) -> u64 {
        let k = self.next_key;
        self.next_key += 1;
        k
    }

    fn push(&mut self, mut e: Entry) {
        e.born = self.state.done;
        self.index.insert(e.key, self.state.entries.len());
        self.state.entries.push(e);
    }

    /// `_ReconcileImmersiveApplications`: every app of `shell:AppsFolder` that
    /// `_IsImmersiveApplication` accepts (`PKEY_AppUserModel_HostEnvironment` 1 or 2, no
    /// `PKEY_AppUserModel_ParentID`), one entry per package full name; then a package with one
    /// app is named after it (0x40000), one with several after the package (0x80000,
    /// `ReconcileMultiAppPackageEx`: `AppInfo.Package.DisplayName`).
    fn list_apps(&mut self) {
        for app in immersive_apps() {
            let fk = app.full_name.to_lowercase();
            if let Some(&k) = self.map.get(&fk) {
                if let Some(&i) = self.index.get(&k) {
                    self.state.entries[i].apps.push(app.aumid.clone());
                    continue;
                }
            }
            let key = self.new_key();
            let mut item_type = TYPE_PACKAGE;
            if app.aumid == "windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel" {
                item_type |= TYPE_SETTINGS;
            }
            self.map.insert(fk, key);
            self.families.entry(app.family.to_lowercase()).or_insert(key);
            self.push(Entry { key, item_type, name: app.name.clone(), filter_name: app.name.clone(), icon: format!("logo:{}", app.aumid), primary: app.full_name.clone(), apps: vec![app.aumid.clone()], live_row: true, ..Default::default() });
        }
        for e in &mut self.state.entries {
            if e.apps.len() > 1 {
                e.item_type = (e.item_type & !TYPE_PACKAGE) | TYPE_MULTI_APP;
                // observed: a 16 px #404040 square where the package's logo would be ("Mail
                // and Calendar"; `ReconcileMultiAppPackageEx` loads the package logo, which
                // leaves the icon empty)
                e.icon = "fill:404040".to_string();
                if let Some(n) = crate::appname::package_display_name(&e.primary) {
                    e.name = n;
                }
            }
        }
    }

    /// `WdcServiceCache` reports each service with its executable; `_UpdateServiceMapping`
    /// keeps the service name -> path.
    fn map_services(&mut self) {
        self.services = service_paths();
    }

    /// `_ProcessSrumRecordSet` for one record set of `class`.
    fn process(&mut self, set: &RecordSet, class: u32, pass: Pass) {
        let mut any = false;
        for r in unsafe { set.records() } {
            if r.app.is_null() || !(self.own_or_system(r.app) || self.exception(r)) {
                continue;
            }
            let id = unsafe { r.app_id() };
            let key = match r.kind() {
                0 => self.desktop_key(&id, pass),
                1 => self.service_key(&id, pass),
                2 => self.package_key(&id, pass),
                _ => None,
            };
            let Some(key) = key else { continue };
            let Some(&i) = self.index.get(&key) else { continue };
            let fields: Vec<(u16, u64)> = unsafe { r.fields() }.iter().map(|f| (f.id, f.value)).collect();
            let add = pass != Pass::Retire;
            let sets: &[usize] = if pass == Pass::History { &[0] } else { &[0, 1] };
            if pass != Pass::History {
                self.state.entries[i].live_row = true;
            }
            match class {
                srum::CLASS_CPU => {
                    // `_ProcessCpuSrumRecord`: fields 0 and 1, cycles
                    let mut cycles = 0u64;
                    for (id, v) in &fields {
                        if *id <= 1 && cycles.checked_add(*v).is_some() {
                            cycles += v;
                        }
                    }
                    for &s in sets {
                        self.usage(i, s).apply(col::CPU, cycles, add);
                    }
                }
                srum::CLASS_NETWORK => {
                    // `_ProcessNetworkSrumRecord`: field 2 bit 0 metered, 3 sent, 4 received
                    let (mut metered, mut sent, mut recv) = (false, 0u64, 0u64);
                    for (id, v) in &fields {
                        match id {
                            2 => metered = v & 1 != 0,
                            3 => sent = *v,
                            4 => recv = *v,
                            _ => {}
                        }
                    }
                    let total = recv.checked_add(sent).unwrap_or(u64::MAX);
                    for &s in sets {
                        let u = self.usage(i, s);
                        u.apply(col::NETWORK, total, add);
                        u.apply(col::DOWNLOADS, recv, add);
                        u.apply(col::UPLOADS, sent, add);
                        u.apply(if metered { col::METERED } else { col::NON_METERED }, total, add);
                    }
                }
                _ => {
                    // `_ProcessNotificationsSrumRecord` 0x14019d8a0: field 0 the kind (1-3, or
                    // 0x80 for the push service in svchost; anything else drops the record),
                    // 1 bytes, 2 metered when 1
                    let (mut kind, mut bytes, mut metered) = (0u64, 0u64, false);
                    for (id, v) in &fields {
                        match id {
                            0 => kind = *v & 0xFFFF_FFFF,
                            1 => bytes = *v & 0xFFFF_FFFF,
                            2 => metered = *v & 0xFFFF_FFFF == 1,
                            _ => {}
                        }
                    }
                    if !(1..=3).contains(&kind) && kind != 0x80 {
                        continue;
                    }
                    let push = kind == 0x80;
                    for &s in sets {
                        let u = self.usage(i, s);
                        u.apply(col::NOTIFICATIONS, bytes, add);
                        u.apply(col::DOWNLOADS, bytes, add);
                        u.apply(col::NETWORK, bytes, add);
                        u.apply(if metered { col::METERED } else { col::NON_METERED }, bytes, add);
                        let p = if push { &mut self.pending[s].svchost } else { &mut self.pending[s].explorer };
                        p[0] = p[0].saturating_add(bytes);
                        p[1] = p[1].saturating_add(bytes);
                        let j = if metered { 2 } else { 3 };
                        p[j] = p[j].saturating_add(bytes);
                    }
                }
            }
            any = true;
        }
        if any {
            for s in 0..2 {
                self.double_accounting(s);
            }
            // `_AdjustHeatMaps(class)` has computed every entry's levels of this class's
            // columns (the history read isn't the original's, so it doesn't count)
            if pass != Pass::History {
                let g = if class == srum::CLASS_CPU { 0 } else { 1 };
                self.state.done[g] += 1;
            }
        }
    }

    fn usage(&mut self, i: usize, s: usize) -> &mut Usage {
        let e = &mut self.state.entries[i];
        if s == 0 {
            &mut e.usage
        } else {
            &mut e.live
        }
    }

    /// `_HandleDoubleAccounting`: notification bytes also counted under svchost (the push
    /// service) and explorer are taken off those rows, as far as their values go; the rest
    /// waits for more (`_SubNetworkDownStream`).
    fn double_accounting(&mut self, s: usize) {
        for (who, key) in [(0, self.svchost_key), (1, self.explorer_key)] {
            let Some(i) = key.and_then(|k| self.index.get(&k).copied()) else { continue };
            let pend = if who == 0 { self.pending[s].svchost } else { self.pending[s].explorer };
            if pend[0] == 0 {
                continue;
            }
            let mut left = pend;
            for (j, c) in [(0, col::NETWORK), (1, col::DOWNLOADS), (2, col::METERED), (3, col::NON_METERED)] {
                let u = self.usage(i, s);
                let take = left[j].min(u.v[c]);
                u.apply(c, take, false);
                left[j] -= take;
            }
            if who == 0 {
                self.pending[s].svchost = left;
            } else {
                self.pending[s].explorer = left;
            }
        }
    }

    /// `_IsCurrentUserOrSystemRecord`: the user's own records and those of LocalSystem, NT
    /// AUTHORITY, NetworkService, LocalService and SERVICE.
    fn own_or_system(&self, sid: *const core::ffi::c_void) -> bool {
        use windows::Win32::Security::*;
        let p = PSID(sid as *mut _);
        unsafe {
            if !self.user_sid.is_empty() && EqualSid(PSID(self.user_sid.as_ptr() as *mut _), p).is_ok() {
                return true;
            }
            [WinLocalSystemSid, WinNtAuthoritySid, WinNetworkServiceSid, WinLocalServiceSid, WinServiceSid].iter().any(|&w| IsWellKnownSid(p, w).as_bool())
        }
    }

    /// `_IsExceptionRecord`: Desktop Window Manager's records (its own DWM-n accounts), and
    /// every record of the built-in Administrator when that is the user.
    fn exception(&self, r: &srum::Record) -> bool {
        use windows::Win32::Security::*;
        if r.kind() == 0 && unsafe { r.app_id() }.eq_ignore_ascii_case(&self.dwm_path) {
            return true;
        }
        unsafe { !self.user_sid.is_empty() && IsWellKnownSid(PSID(self.user_sid.as_ptr() as *mut _), WinAccountAdministratorSid).as_bool() && IsWellKnownSid(PSID(r.app as *mut _), WinAccountAdministratorSid).as_bool() }
    }

    fn mapped(&self, s: &str) -> Option<u64> {
        self.map.get(&s.to_lowercase()).copied()
    }

    /// `_MapAndGetSpecialItemEntry`: the special row (or, for a service's executable, the
    /// desktop row) of `name`, created at the first record.
    fn special(&mut self, name: &str, special: bool, pass: Pass) -> Option<u64> {
        if let Some(k) = self.mapped(name) {
            return Some(k);
        }
        let key = self.new_key();
        self.map.insert(name.to_lowercase(), key);
        self.add_desktop(name, key, special, pass);
        Some(key)
    }

    /// `_AddDesktopItemEntry` 0x140024114.
    fn add_desktop(&mut self, path: &str, key: u64, special: bool, pass: Pass) {
        let mut e = Entry { key, item_type: TYPE_DESKTOP, primary: path.to_string(), live_row: pass != Pass::History, ..Default::default() };
        if special {
            // the name from the string table; "Uninstalled processes" and "Remote processes"
            // get the stacked icon (`_SetStackedIcon`, resource 0x77C9), the others the
            // default icon; all but System are 0x22
            let id = match path {
                REMOTE => 38511,
                UNINSTALLED => 38510,
                SYSTEM => 38512,
                _ => 32350,
            };
            e.name_id = id;
            e.name = path.to_string();
            if id == 38510 || id == 38511 {
                e.icon = format!("{},-30665", expand(r"%windir%\system32\taskmgr.exe"));
            }
            if id != 38512 {
                e.item_type |= TYPE_SPECIAL;
            }
        } else {
            // `TmGetDescriptionFromVersionInfo` would take FileDescription from the shared file
            // information cache, but the path is in lower case and the Processes page's keys
            // are not, so it is never there (observed: every desktop row shows its file name)
            // and the shell's display name is used
            e.name = shell_name(path).unwrap_or_else(|| path.rsplit('\\').next().unwrap_or(path).to_string());
            e.filter_name = e.name.clone();
            e.icon = path.to_string();
            let lower = path.to_lowercase();
            if self.explorer_key.is_none() && lower == self.explorer_path {
                self.explorer_key = Some(key);
            }
            if self.svchost_key.is_none() && lower == self.svchost_path {
                self.svchost_key = Some(key);
            }
        }
        self.push(e);
    }

    /// `_ProcessDesktopItemEntry` 0x14002ea50 and `_MapAndGetDesktopItemEntry` 0x140023ddc.
    fn desktop_key(&mut self, id: &str, pass: Pass) -> Option<u64> {
        if id.eq_ignore_ascii_case(SYSTEM) || id.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("System\\")) {
            return self.special(SYSTEM, true, pass);
        }
        if id.eq_ignore_ascii_case(SYSTEM_INTERRUPTS) {
            return self.special(SYSTEM_INTERRUPTS, true, pass);
        }
        let mut path = id.to_string();
        if id.contains("svchost.exe [") {
            // `PathRemoveArgsW`
            if let Some(i) = path.find(" [") {
                path.truncate(i);
            }
        }
        if path.to_lowercase().starts_with(r"\device\mup\") {
            return self.special(REMOTE, true, pass);
        }
        let drive = self.drive_path(&path)?.to_lowercase();
        if !exists(&drive) {
            return self.special(UNINSTALLED, true, pass);
        }
        if let Some(k) = self.mapped(&drive) {
            return Some(k);
        }
        // `_CheckAndProcessShortExePaths`: an 8.3 path maps to its long path's entry
        let long = long_path(&drive).to_lowercase();
        if long != drive {
            if let Some(k) = self.mapped(&long) {
                self.map.insert(drive, k);
                return Some(k);
            }
            let key = self.new_key();
            self.map.insert(drive, key);
            self.map.insert(long.clone(), key);
            self.add_desktop(&long, key, false, pass);
            return Some(key);
        }
        let key = self.new_key();
        self.map.insert(drive.clone(), key);
        self.add_desktop(&drive, key, false, pass);
        Some(key)
    }

    /// `_ProcessServiceItemEntry` 0x14019db18: the service's executable when it exists, else
    /// "Uninstalled processes".
    fn service_key(&mut self, name: &str, pass: Pass) -> Option<u64> {
        match self.services.get(&name.to_lowercase()).cloned() {
            Some(p) if exists(&p) => self.special(&p, false, pass),
            _ => self.special(UNINSTALLED, true, pass),
        }
    }

    /// `_MapAndGetPackageNameKey` 0x14009d54c: the package's entry by full name, else by
    /// family name (another version), else "Uninstalled processes".
    fn package_key(&mut self, id: &str, pass: Pass) -> Option<u64> {
        let name = match id.split_once('!') {
            Some((_, after)) if after.len() < 0x42 => after,
            _ => id,
        };
        if let Some(k) = self.mapped(name) {
            return if k == u64::MAX { self.special(UNINSTALLED, true, pass) } else { Some(k) };
        }
        let family = package_family(name)?;
        let k = self.families.get(&family.to_lowercase()).copied().unwrap_or(u64::MAX);
        self.map.insert(name.to_lowercase(), k);
        if k == u64::MAX {
            self.special(UNINSTALLED, true, pass)
        } else {
            Some(k)
        }
    }

    /// `ConvertDOSAppPathToDriveAppPath`: "\Device\HarddiskVolume3\..." -> "C:\...".
    fn drive_path(&self, p: &str) -> Option<String> {
        if p.len() >= 3 && p.as_bytes()[1] == b':' {
            return Some(p.to_string());
        }
        let lower = p.to_lowercase();
        self.devices.iter().find_map(|(dev, drive)| lower.strip_prefix(dev.as_str()).filter(|rest| rest.starts_with('\\')).map(|_| format!("{drive}{}", &p[dev.len()..])))
    }
}

struct App {
    aumid: String,
    family: String,
    full_name: String,
    name: String,
}

/// `shell:AppsFolder` through `IShellFolder::EnumObjects(SHCONTF_NONFOLDERS)`, each item's
/// property store from `BindToObject(IPropertyStoreFactory)` (as the original enumerates it).
fn immersive_apps() -> Vec<App> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, IPropertyStoreFactory, GPS_DEFAULT};
    use windows::Win32::UI::Shell::*;
    let mut out = Vec::new();
    unsafe {
        let Ok(item) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_AppsFolder, KNOWN_FOLDER_FLAG(0x4000), None) else { return out };
        let Ok(folder) = item.BindToHandler::<_, IShellFolder>(None, &BHID_SFObject) else { return out };
        let mut en: Option<IEnumIDList> = None;
        if folder.EnumObjects(HWND::default(), 0x40, &mut en).is_err() {
            return out;
        }
        let Some(en) = en else { return out };
        let host = key("System.AppUserModel.HostEnvironment");
        let parent = key("System.AppUserModel.ParentID");
        let id = key("System.AppUserModel.ID");
        let fam = key("System.AppUserModel.PackageFamilyName");
        let full = key("System.AppUserModel.PackageFullName");
        let long_name = key("System.Tile.LongDisplayName");
        let item_name = key("System.ItemNameDisplay");
        loop {
            let mut pidl = [std::ptr::null_mut::<ITEMIDLIST>(); 1];
            let mut n = 0u32;
            if en.Next(&mut pidl, Some(&mut n)).0 != 0 || n == 0 {
                break;
            }
            let p = pidl[0];
            let store: Option<IPropertyStore> = folder.BindToObject::<_, IPropertyStoreFactory>(p, None).ok().and_then(|f| f.GetPropertyStore(GPS_DEFAULT, None).ok());
            CoTaskMemFree(Some(p as *const _));
            let Some(store) = store else { continue };
            let he = host.and_then(|k| prop_u32(&store, &k)).unwrap_or(0);
            if !(he == 1 || he == 2) || parent.and_then(|k| prop_str(&store, &k)).is_some() {
                continue;
            }
            let (Some(aumid), Some(family), Some(full_name)) = (id.and_then(|k| prop_str(&store, &k)), fam.and_then(|k| prop_str(&store, &k)), full.and_then(|k| prop_str(&store, &k))) else { continue };
            // `GetFriendlyNameFromImmersivePropertyStore` 0x140025590
            let name = long_name.and_then(|k| prop_str(&store, &k)).or_else(|| item_name.and_then(|k| prop_str(&store, &k))).unwrap_or_default();
            out.push(App { aumid, family, full_name, name });
        }
    }
    out
}

fn key(name: &str) -> Option<PROPERTYKEY> {
    let mut k = PROPERTYKEY::default();
    unsafe { windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName(&HSTRING::from(name), &mut k) }.ok()?;
    Some(k)
}

fn prop_str(store: &windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore, k: &PROPERTYKEY) -> Option<String> {
    unsafe {
        let v = store.GetValue(k).ok()?;
        let s = windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc(&v).ok()?;
        let r = s.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(s.0 as *const _));
        r.filter(|t| !t.is_empty())
    }
}

fn prop_u32(store: &windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore, k: &PROPERTYKEY) -> Option<u32> {
    unsafe {
        let v = store.GetValue(k).ok()?;
        windows::Win32::System::Com::StructuredStorage::PropVariantToUInt32(&v).ok()
    }
}

fn package_family(full_name: &str) -> Option<String> {
    let mut buf = [0u16; 0x41];
    let mut n = buf.len() as u32;
    let r = unsafe { windows::Win32::Storage::Packaging::Appx::PackageFamilyNameFromFullName(&HSTRING::from(full_name), &mut n, Some(windows::core::PWSTR(buf.as_mut_ptr()))) };
    if r.0 != 0 {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn expand(s: &str) -> String {
    let mut buf = [0u16; 520];
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(&HSTRING::from(s), Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        return s.to_string();
    }
    String::from_utf16_lossy(&buf[..n - 1])
}

fn exists(path: &str) -> bool {
    unsafe { windows::Win32::UI::Shell::PathFileExistsW(&HSTRING::from(path)).is_ok() }
}

fn long_path(p: &str) -> String {
    let mut buf = [0u16; 260];
    let n = unsafe { windows::Win32::Storage::FileSystem::GetLongPathNameW(&HSTRING::from(p), Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        p.to_string()
    } else {
        String::from_utf16_lossy(&buf[..n])
    }
}

/// The shell's normal display name of a file (as on Startup apps): "Universal Control.exe"
/// with extensions shown, in the file system's case.
fn shell_name(path: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{IShellItem, SHCreateItemFromParsingName, SIGDN_NORMALDISPLAY};
    unsafe {
        let it: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let p = it.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.filter(|t| !t.is_empty())
    }
}

/// "\device\harddiskvolume3" -> "C:" for every drive letter (`QueryDosDeviceW`), lower case.
fn dos_devices() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for c in b'A'..=b'Z' {
        let drive = format!("{}:", c as char);
        let mut buf = [0u16; 512];
        let n = unsafe { windows::Win32::Storage::FileSystem::QueryDosDeviceW(&HSTRING::from(drive.as_str()), Some(&mut buf)) } as usize;
        if n == 0 {
            continue;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(n);
        out.push((String::from_utf16_lossy(&buf[..len]).to_lowercase(), drive));
    }
    out
}

/// `_GetDwmDosPath` 0x14019cdc0: the system drive's device, the system directory and
/// "\dwm.exe" ("\Device\HarddiskVolume3\WINDOWS\system32\dwm.exe").
fn dwm_dos_path() -> String {
    let mut sys = [0u16; 260];
    let n = unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut sys)) } as usize;
    if n < 4 {
        return String::new();
    }
    let sys = String::from_utf16_lossy(&sys[..n]);
    let mut dev = [0u16; 260];
    let m = unsafe { windows::Win32::Storage::FileSystem::QueryDosDeviceW(&HSTRING::from(&sys[..2]), Some(&mut dev)) } as usize;
    if m == 0 {
        return String::new();
    }
    let len = dev.iter().position(|&c| c == 0).unwrap_or(m);
    format!("{}{}\\dwm.exe", String::from_utf16_lossy(&dev[..len]), &sys[2..])
}

fn current_user_sid() -> Vec<u8> {
    use windows::Win32::Security::{GetLengthSid, GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = Default::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return Vec::new();
        }
        let mut buf = vec![0u64; 64];
        let mut n = 0u32;
        let ok = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), (buf.len() * 8) as u32, &mut n).is_ok();
        let _ = windows::Win32::Foundation::CloseHandle(tok);
        if !ok {
            return Vec::new();
        }
        let tu = &*(buf.as_ptr() as *const TOKEN_USER);
        let len = GetLengthSid(tu.User.Sid) as usize;
        core::slice::from_raw_parts(tu.User.Sid.0 as *const u8, len).to_vec()
    }
}

/// Service name (lower case) -> executable, from each service's binary path (the first
/// argument, environment strings expanded), as `WdcServiceCache` passes it.
fn service_paths() -> HashMap<String, String> {
    use windows::Win32::System::Services::*;
    let mut out = HashMap::new();
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) else { return out };
        let mut buf: Vec<u64> = vec![0; 128 * 1024 / 8];
        for _ in 0..3 {
            let (mut needed, mut count, mut resume) = (0u32, 0u32, 0u32);
            let bytes = core::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8);
            if EnumServicesStatusExW(scm, SC_ENUM_PROCESS_INFO, ENUM_SERVICE_TYPE(0xB0), SERVICE_STATE_ALL, Some(bytes), &mut needed, &mut count, Some(&mut resume), PCWSTR::null()).is_err() {
                if needed as usize > buf.len() * 8 {
                    buf.resize(needed as usize / 8 + 512, 0);
                    continue;
                }
                break;
            }
            let items = core::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize);
            for it in items {
                let Ok(h) = OpenServiceW(scm, it.lpServiceName, SERVICE_QUERY_CONFIG) else { continue };
                let mut need = 0u32;
                let _ = QueryServiceConfigW(h, None, 0, &mut need);
                let mut cfg = vec![0u64; need as usize / 8 + 1];
                if QueryServiceConfigW(h, Some(cfg.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW), (cfg.len() * 8) as u32, &mut need).is_ok() {
                    let c = &*(cfg.as_ptr() as *const QUERY_SERVICE_CONFIGW);
                    let cmd = c.lpBinaryPathName.to_string().unwrap_or_default();
                    if let Some(exe) = crate::services::first_argument(&cmd) {
                        out.insert(it.lpServiceName.to_string().unwrap_or_default().to_lowercase(), expand(&exe));
                    }
                }
                let _ = CloseServiceHandle(h);
            }
            break;
        }
        let _ = CloseServiceHandle(scm);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn begin_is_at_most_30_days_back() {
        let now = 134_000_000_000_000_000u64;
        assert_eq!(begin_time(now - DAY, now), now - DAY);
        assert_eq!(begin_time(now - 40 * DAY, now), now - THIRTY_DAYS);
        assert_eq!(begin_time(now + DAY, now), now - THIRTY_DAYS);
    }

    #[test]
    fn usage_saturates_and_marks_columns() {
        let mut u = Usage::default();
        u.apply(col::NETWORK, 5, true);
        u.apply(col::NETWORK, 9, false);
        u.apply(col::CPU, 0, true);
        assert_eq!(u.v[col::NETWORK], 0);
        assert_eq!(u.seen, 1 << col::NETWORK);
    }

    #[test]
    fn hidden_without_show_all() {
        let e = Entry { item_type: TYPE_DESKTOP, ..Default::default() };
        assert!(e.hidden_without_show_all(&e.usage));
        let p = Entry { item_type: TYPE_PACKAGE, ..Default::default() };
        assert!(!p.hidden_without_show_all(&p.usage));
        let s = Entry { item_type: TYPE_PACKAGE | TYPE_SETTINGS, ..Default::default() };
        assert!(s.hidden_without_show_all(&s.usage));
        let mut edge = Entry { item_type: TYPE_DESKTOP, name: "Microsoft Edge".into(), ..Default::default() };
        assert!(edge.hidden_without_show_all(&edge.usage));
        edge.usage.v[col::CPU] = 1;
        assert!(!edge.hidden_without_show_all(&edge.usage));
    }

    /// Prints this machine's App history after a few seconds (`cargo test -p tm-data
    /// apphistory -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn dump() {
        set_wanted(true);
        std::thread::sleep(std::time::Duration::from_secs(12));
        let h = current().unwrap();
        println!("begin {} cps {} admin {} live_only {}", h.begin, h.cycles_per_second, h.admin, h.live_only);
        for e in &h.entries {
            println!("{:#x}:{} {:?} {:?} live {:?} seen {:#x}/{:#x} live_row {} {:?}", e.item_type, e.key, e.name, e.usage.v, e.live.v, e.usage.seen, e.live.seen, e.live_row, e.primary);
        }
    }
}
