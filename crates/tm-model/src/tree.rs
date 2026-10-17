//! Processes tab tree: DataLayer Semantic aggregation (policy 1, `datalayer.md` section 2)
//! and Taskmgr's Apps / Background processes / Windows processes split
//! (`taskmgr-exe.md` section 5).

use std::collections::{BTreeMap, HashMap};
use tm_data::snapshot::Process;
use tm_data::windows::WindowInfo;
use tm_data::Features;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
pub enum ItemGroup {
    App = 1,
    Background = 2,
    Windows = 3,
}

impl ItemGroup {
    pub fn header(self) -> &'static str {
        match self {
            ItemGroup::App => "Apps",                      // 37153
            ItemGroup::Background => "Background processes", // 37154
            ItemGroup::Windows => "Windows processes",     // 37155
        }
    }
    pub fn type_name(self) -> &'static str {
        match self {
            ItemGroup::App => "App",                       // 37165
            ItemGroup::Background => "Background process", // 37166
            ItemGroup::Windows => "Windows process",       // 37167
        }
    }
}

/// AggregationKind values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
pub enum Kind {
    Ancestry = 0,
    DefaultRoot = 1,
    FixedRules = 2,
    PackageIdentity = 3,
    Pwa = 4,
    WorkUnit = 5,
    None = 6,
}

/// `GetAggregationKindPrecedenceRank`, lower wins.
pub fn rank(k: Kind, precedence_62425389: bool) -> u32 {
    use Kind::*;
    match (k, precedence_62425389) {
        (FixedRules, _) => 0,
        (WorkUnit, false) => 6,
        (WorkUnit, true) => 1,
        (Pwa, false) => 1,
        (Pwa, true) => 2,
        (PackageIdentity, false) => 2,
        (PackageIdentity, true) => 3,
        (Ancestry, false) => 3,
        (Ancestry, true) => 4,
        (DefaultRoot, false) => 4,
        (DefaultRoot, true) => 5,
        (None, false) => 5,
        (None, true) => 6,
    }
}

fn expand(s: &str) -> String {
    let windir = std::env::var("windir").unwrap_or_else(|_| r"C:\Windows".into());
    let pf = std::env::var("ProgramFiles").unwrap_or_else(|_| r"C:\Program Files".into());
    let pf86 = std::env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
    s.replace("%windir%", &windir).replace("%programfiles(x86)%", &pf86).replace("%programfiles%", &pf)
}

const SYSTEM32_FIXED: [&str; 12] = [
    "winlogon.exe", "wininit.exe", "csrss.exe", "lsass.exe", "smss.exe", "services.exe", "taskeng.exe", "taskhost.exe", "dwm.exe",
    "conhost.exe", "svchost.exe", "sihost.exe",
];

pub struct PathTables {
    /// `PathAnalyzer` list A (+ Defender entries when 62425389 is off) and list C.
    fixed: Vec<String>,
    /// `TmSpecialProcesses::CriticalProcessPaths` (always 14 entries).
    critical: Vec<String>,
    background_broker: Vec<String>,
    non_aggregatable: Vec<String>,
}

impl PathTables {
    pub fn new(f: &Features) -> Self {
        let mut a: Vec<String> = SYSTEM32_FIXED.iter().map(|n| expand(&format!("%windir%\\system32\\{n}")).to_lowercase()).collect();
        let defender = [expand(r"%programfiles%\Windows Defender\msmpeng.exe"), expand(r"%programfiles%\Windows Defender\nissrv.exe")];
        let mut critical = a.clone();
        critical.extend(defender.iter().map(|s| s.to_lowercase()));
        if !f.aggregation_precedence.enabled {
            a.extend(defender.iter().map(|s| s.to_lowercase()));
        }
        let c = [expand(r"%windir%\Explorer.exe"), expand(r"%windir%\system32\WerFault.exe")];
        a.extend(c.iter().map(|s| s.to_lowercase()));
        PathTables {
            fixed: a,
            critical,
            background_broker: [r"%windir%\system32\backgroundTaskHost.exe", r"%windir%\system32\backgroundTransferHost.exe"]
                .iter()
                .map(|s| expand(s).to_lowercase())
                .collect(),
            non_aggregatable: c.iter().map(|s| s.to_lowercase()).collect(),
        }
    }
}

/// `WdcWindowMonitor::ShouldIncludeDesktopWindow` 0x140060db0 (observed, dumpbin):
/// visible; WS_EX_TOOLWINDOW or WS_EX_NOACTIVATE only with WS_EX_APPWINDOW; class not
/// Shell_TrayWnd; no visible owner unless WS_EX_APPWINDOW; not a hung window's ghost.
pub fn include_window(w: &WindowInfo, all: &HashMap<usize, &WindowInfo>) -> bool {
    const WS_EX_TOOLWINDOW: u32 = 0x80;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    let app = w.ex_style & WS_EX_APPWINDOW != 0;
    if w.ex_style & (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE) != 0 && !app {
        return false;
    }
    if !w.visible || w.class == "Shell_TrayWnd" {
        return false;
    }
    if !app && w.owner != 0 && all.get(&w.owner).map(|o| o.visible).unwrap_or(false) {
        return false;
    }
    w.class != "Ghost"
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct Node {
    /// Index into the snapshot's process list.
    pub proc_index: usize,
    pub pid: u32,
    pub kind: Kind,
    pub group: ItemGroup,
    pub windows: Vec<usize>,
    /// For group roots: member process indices (root first). Empty for plain rows.
    pub members: Vec<usize>,
    /// Each member's own item group (the Type column of member rows; third elevated run).
    pub member_groups: Vec<ItemGroup>,
}

#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Tree {
    /// Top-level rows (single processes or group roots) per item group.
    pub sections: BTreeMap<ItemGroup, Vec<Node>>,
}

pub struct Grouping<'a> {
    pub procs: &'a [Process],
    pub windows: &'a [WindowInfo],
    pub features: Features,
    /// The PID treated as "Task Manager itself" (App group). The parity harness passes the
    /// real Task Manager's PID so both sides group the same way.
    pub self_pid: u32,
}

fn lower_name(p: &Process) -> String {
    p.name.to_lowercase()
}

impl<'a> Grouping<'a> {
    pub fn build(&self, tables: &PathTables) -> Tree {
        let n = self.procs.len();
        let prec = self.features.aggregation_precedence.enabled;
        let mut kind = vec![Kind::None; n];
        let mut parent: Vec<Option<usize>> = vec![None; n];
        let by_pid: HashMap<u32, usize> = self.procs.iter().enumerate().map(|(i, p)| (p.pid, i)).collect();
        let better = |cur: Kind, k: Kind| rank(k, prec) < rank(cur, prec);

        // FixedRules
        for (i, p) in self.procs.iter().enumerate() {
            let path = p.info.image_path.to_lowercase();
            if !path.is_empty() && better(kind[i], Kind::FixedRules) && tables.fixed.iter().any(|k| path.contains(k.as_str())) {
                kind[i] = Kind::FixedRules;
            }
        }
        // PWAs
        for (i, p) in self.procs.iter().enumerate() {
            if better(kind[i], Kind::Pwa) && lower_name(p).contains("pwahelper.exe") {
                kind[i] = Kind::Pwa;
            }
        }
        // PackageIdentity: group by package, parent = first after sorting.
        let mut packages: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for (i, p) in self.procs.iter().enumerate() {
            let pkg = p.info.package_identity.as_str();
            if pkg.is_empty() || !better(kind[i], Kind::PackageIdentity) || p.name == "Notepad.exe" {
                continue;
            }
            packages.entry(pkg).or_default().push(i);
        }
        for list in packages.values_mut() {
            list.sort_by(|&a, &b| {
                let (pa, pb) = (&self.procs[a], &self.procs[b]);
                let (ra, rb) = (pa.name == "RuntimeBroker.exe", pb.name == "RuntimeBroker.exe");
                ra.cmp(&rb).then(pa.create_time.cmp(&pb.create_time))
            });
            let root = list[0];
            for &m in list.iter() {
                kind[m] = Kind::PackageIdentity;
                if m != root {
                    parent[m] = Some(root);
                }
            }
        }
        // Ancestry: same image name, parent older (feature 60078052 off on this machine).
        let ancestry_windows = self.features.ancestry_windows.enabled;
        let win_by_pid = self.windows_by_pid();
        for (i, p) in self.procs.iter().enumerate() {
            if !(better(kind[i], Kind::Ancestry) || kind[i] == Kind::Ancestry) || p.synthetic {
                continue;
            }
            let Some(&pi) = by_pid.get(&p.parent_pid) else { continue };
            if pi == i {
                continue;
            }
            let q = &self.procs[pi];
            if !(q.create_time < p.create_time) {
                continue;
            }
            let same = q.name == p.name;
            let attach = if !ancestry_windows {
                same
            } else if same {
                true
            } else {
                win_by_pid.get(&p.pid).map_or(true, |w| w.is_empty())
            };
            let parent_ok = matches!(kind[pi], Kind::Ancestry | Kind::DefaultRoot | Kind::PackageIdentity | Kind::Pwa | Kind::None);
            if attach && parent_ok {
                kind[i] = Kind::Ancestry;
                parent[i] = Some(pi);
            }
        }
        // DefaultRoot
        for k in kind.iter_mut() {
            if better(*k, Kind::DefaultRoot) {
                *k = Kind::DefaultRoot;
            }
        }

        // Resolve each process to its root.
        let root_of = |mut i: usize| {
            let mut guard = 0;
            while let Some(p) = parent[i] {
                i = p;
                guard += 1;
                if guard > 64 {
                    break;
                }
            }
            i
        };
        let mut members: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
        for i in 0..n {
            let p = &self.procs[i];
            // Not shown on the Processes page: System Idle Process and Memory Compression
            // (first elevated run).
            if p.pid == 0 || p.classification == 3 {
                continue;
            }
            members.entry(root_of(i)).or_default().push(i);
        }
        // `WdcApplicationsMonitor::IncrementWindowAUMIDCount`: the explicit AUMIDs of the windows
        // in Task Manager's window list (frames included).
        let by_hwnd: HashMap<usize, &WindowInfo> = self.windows.iter().map(|w| (w.hwnd, w)).collect();
        let window_aumids: std::collections::HashSet<&str> =
            self.windows.iter().filter(|w| !w.aumid.is_empty() && matches!(w.band, 0 | 1 | 2 | 16) && include_window(w, &by_hwnd)).map(|w| w.aumid.as_str()).collect();
        let groups: Vec<ItemGroup> = (0..n).map(|i| self.item_group(i, tables, &win_by_pid, &window_aumids)).collect();
        let mut tree = Tree::default();
        for (root, mut ms) in members {
            ms.sort_by_key(|&m| (m != root, self.procs[m].create_time));
            let group = ms.iter().map(|&m| groups[m]).min().unwrap_or(ItemGroup::Background);
            let windows: Vec<usize> = ms.iter().flat_map(|m| win_by_pid.get(&self.procs[*m].pid).cloned().unwrap_or_default()).collect();
            let node = Node {
                proc_index: root,
                pid: self.procs[root].pid,
                kind: kind[root],
                group,
                windows,
                member_groups: ms.iter().map(|&m| groups[m]).collect(),
                members: if ms.len() > 1 { ms } else { Vec::new() },
            };
            tree.sections.entry(group).or_default().push(node);
        }
        tree
    }

    fn windows_by_pid(&self) -> HashMap<u32, Vec<usize>> {
        // Task Manager's per-process window list; values are placeholders (only counts and
        // emptiness are used here).
        crate::views::task_manager_windows(self.windows).into_iter().map(|(k, v)| (k, (0..v.len()).collect())).collect()
    }

    /// `SetProcessItemGroup` 0x1400d6f7c with the flag bits that are known.
    fn item_group(&self, i: usize, t: &PathTables, wins: &HashMap<u32, Vec<usize>>, window_aumids: &std::collections::HashSet<&str>) -> ItemGroup {
        let p = &self.procs[i];
        let has_windows = wins.get(&p.pid).is_some_and(|w| !w.is_empty());
        // Flag 0x10 comes first: Explorer's rows carry it (ids 0x200012), so Explorer is an App
        // with windows and a Windows process without, whatever its UI context.
        if p.name.eq_ignore_ascii_case("explorer.exe") {
            return if has_windows { ItemGroup::App } else { ItemGroup::Windows };
        }
        if p.pid == self.self_pid {
            return ItemGroup::App;
        }
        if self.is_critical(p, t) {
            return ItemGroup::Windows;
        }
        let path = p.info.image_path.to_lowercase();
        let immersive_broker = p.info.ui_context == Some(2);
        // `f & IMMERSIVE_BROKER && !(f & (1 << 23))` (bit 23 is Task Manager's own process,
        // ids 0x20a00002): brokers stay background processes even with a window (observed:
        // ShellHost showing "Narrator updates").
        if (p.info.ui_context.is_some_and(|c| c != 0) && t.background_broker.iter().any(|b| *b == path)) || immersive_broker {
            return ItemGroup::Background;
        }
        if has_windows {
            return ItemGroup::App;
        }
        // observed in SetProcessItemGroup: a process whose AUMID some listed window carries is an
        // App (NarratorQuickStart, whose only window is the ApplicationFrameHost frame)
        if !p.info.aumid.is_empty() && window_aumids.contains(p.info.aumid.as_str()) {
            return ItemGroup::App;
        }
        ItemGroup::Background
    }

    /// `WdcApplicationsMonitor::IsCriticalProcess` 0x1400d5f9c.
    pub fn is_critical(&self, p: &Process, t: &PathTables) -> bool {
        if p.synthetic || p.pid == 0 || p.pid == 4 {
            return true;
        }
        if (1..=4).contains(&p.classification) {
            return true;
        }
        let path = p.info.image_path.to_lowercase();
        if !path.is_empty() && t.critical.iter().any(|c| *c == path) {
            return true;
        }
        if p.info.ui_context == Some(1) {
            return false;
        }
        p.info.break_on_termination
    }

    pub fn non_aggregatable(&self, p: &Process, t: &PathTables) -> bool {
        let path = p.info.image_path.to_lowercase();
        t.non_aggregatable.iter().any(|c| *c == path)
    }
}
