//! Set affinity (Details menu 30410) on the original's rejuvenated path (`taskmgr-exe.md` 22).
//! `c_oldMenuIdToRejuvenatedMenuId` turns 30410 into 0x7762, which `WdcListView::OnCommand`
//! 0x1400cdaec sends through `WdcListView::OnProcessCommand` 0x14016a6c0 (no confirmation) to
//! `WdcProcessMonitor::OnProcessCommand` 0x1401922ec for each selected row: `InfoFind`,
//! `WdcSafeOpenProcess` with 0x600, `LoadProcessAffinityInfo` 0x140191988 (the current affinity
//! and the processor names), then the ProcessorAffinityDialog. Its OK
//! (`DialogPage_SetAffinity_PrimaryButtonClicked` 0x14026f408) sends 0x7765 the same way, which
//! opens the process again and runs `WdcProcessMonitor::SetAffinity` 0x140193838. An error other
//! than E_FAIL goes to `TmShowErrorMessage(.., 37231, hr)`.

use crate::endtask::{is_fake_pid, last_hr, safe_open_process, E_ACCESSDENIED};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, RelationAll, RelationGroup, RelationNumaNode, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX};
use windows::Win32::System::Threading::{GetActiveProcessorGroupCount, GetProcessAffinityMask, GetProcessGroupAffinity, SetProcessAffinityMask};

/// One processor group of `InitializeProcessorInformation` 0x140037b88 (the monitor's list at
/// +0x2500): per active processor, in bit order, (its number among the group's processors of
/// its NUMA node, the node).
#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub id: u16,
    pub cpus: Vec<(u32, u32)>,
}

/// The groups, and the NUMA node count that picks the processor name format (`g_GlobalSettings`
/// +0x93A, one per node `GetLogicalProcessorInformationEx` reports).
#[derive(Clone, Debug, PartialEq)]
pub struct Topology {
    pub groups: Vec<Group>,
    pub nodes: usize,
}

/// `InitializeProcessorInformation`'s numbering from `groups` (each RelationGroup's active
/// groups: group number, ActiveProcessorCount) and `numa` (each RelationNumaNode: node number,
/// its (group, mask) pairs). Bit j of a node's mask puts processor j of that group on the node;
/// then each group numbers its processors per node from 0 (the counters start again in each
/// group).
pub fn number(groups: &[(u16, u32)], numa: &[(u32, Vec<(u16, u64)>)]) -> Topology {
    let mut out: Vec<Group> = groups.iter().map(|&(id, n)| Group { id, cpus: vec![(0, 0); n as usize] }).collect();
    for (node, masks) in numa {
        for &(g, mask) in masks {
            // `FindGroup`: a group the list doesn't have is skipped
            let Some(gr) = out.iter_mut().find(|x| x.id == g) else { continue };
            for (j, c) in gr.cpus.iter_mut().enumerate().take(64) {
                if mask >> j & 1 != 0 {
                    c.1 = *node;
                }
            }
        }
    }
    for gr in &mut out {
        let mut next: Vec<(u32, u32)> = Vec::new();
        for c in &mut gr.cpus {
            let i = match next.iter_mut().find(|(n, _)| *n == c.1) {
                Some(e) => {
                    e.1 += 1;
                    e.1 - 1
                }
                None => {
                    next.push((c.1, 1));
                    0
                }
            };
            c.0 = i;
        }
    }
    let mut nodes: Vec<u32> = numa.iter().map(|(n, _)| *n).collect();
    nodes.sort_unstable();
    nodes.dedup();
    Topology { groups: out, nodes: nodes.len() }
}

/// `GetLogicalProcessorInformationEx(RelationAll)` read the way `InitializeProcessorInformation`
/// reads it, once (the original reads it when the process monitor starts).
pub fn topology() -> &'static Topology {
    static T: std::sync::OnceLock<Topology> = std::sync::OnceLock::new();
    T.get_or_init(|| {
        let (mut groups, mut numa) = (Vec::new(), Vec::new());
        unsafe {
            let mut len = 0u32;
            let _ = GetLogicalProcessorInformationEx(RelationAll, None, &mut len);
            // u64 elements: the records hold KAFFINITY masks
            let mut buf = vec![0u64; (len as usize).div_ceil(8)];
            if GetLogicalProcessorInformationEx(RelationAll, Some(buf.as_mut_ptr() as *mut _), &mut len).is_ok() {
                let base = buf.as_ptr() as *const u8;
                let mut off = 0usize;
                while off + 8 <= len as usize {
                    let p = &*(base.add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX);
                    if p.Relationship == RelationGroup {
                        let g = &p.Anonymous.Group;
                        let info = std::slice::from_raw_parts(g.GroupInfo.as_ptr(), g.ActiveGroupCount as usize);
                        groups.extend(info.iter().enumerate().map(|(i, x)| (i as u16, x.ActiveProcessorCount as u32)));
                    } else if p.Relationship == RelationNumaNode {
                        let n = &p.Anonymous.NumaNode;
                        let masks = std::slice::from_raw_parts(n.Anonymous.GroupMasks.as_ptr(), n.GroupCount as usize);
                        numa.push((n.NodeNumber, masks.iter().map(|m| (m.Group, m.Mask as u64)).collect()));
                    }
                    off += p.Size as usize;
                }
            }
        }
        number(&groups, &numa)
    })
}

/// The check box names of each group (`LoadProcessAffinityInfo`): 34705 "CPU %1!u!" with the
/// number in the node when there is one NUMA node, else 34706 "CPU %2!u! (Node %1!d!)".
pub fn cpu_names(g: &Group, nodes: usize) -> Vec<String> {
    g.cpus
        .iter()
        .map(|&(i, node)| if nodes < 2 { tm_res::fmt(tm_res::mui(34705), &[&i.to_string()]) } else { tm_res::fmt(tm_res::mui(34706), &[&node.to_string(), &i.to_string()]) })
        .collect()
}

/// `WdcProcessMonitor::GetCurrentAffinity` 0x14019137c: the first group of
/// `GetProcessGroupAffinity` (room for KUSER_SHARED_DATA's ActiveGroupCount) and the process
/// mask of `GetProcessAffinityMask`, each failure its GetLastError; both masks 0 (a process with
/// threads in several groups) is E_ACCESSDENIED.
pub fn current_affinity(h: HANDLE) -> Result<(u64, u16), i32> {
    let mut count = unsafe { GetActiveProcessorGroupCount() }.max(1);
    let mut groups = vec![0u16; count as usize];
    if !unsafe { GetProcessGroupAffinity(h, &mut count, groups.as_mut_ptr()) }.as_bool() {
        return Err(last_hr());
    }
    let (mut process, mut system) = (0usize, 0usize);
    unsafe { GetProcessAffinityMask(h, &mut process, &mut system) }.map_err(|_| last_hr())?;
    if process == 0 && system == 0 {
        return Err(E_ACCESSDENIED);
    }
    Ok((process as u64, groups[0]))
}

/// The mask with the group's `n` processors. The original computes `(1 << (n & 63)) - 1`, which
/// is 0 for a group of 64 (Known bugs); the clone uses every bit.
pub fn full_mask(n: usize) -> u64 {
    if n >= 64 {
        u64::MAX
    } else {
        (1u64 << n) - 1
    }
}

/// `AffinityDialogViewModel` as the dialog shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// The image name in the description ("Which processors are allowed to run "%1!s!"?").
    pub name: String,
    /// Per group: its id (`GroupIds`), its name (34708 "Group %1!u!") and its processors' names.
    pub groups: Vec<(u16, String, Vec<String>)>,
    /// The group dropdown shows (`ShowGroup`: KUSER_SHARED_DATA ActiveGroupCount above 1).
    pub show_group: bool,
    /// The process's affinity: `OldAffinitySelection` and `GroupId`.
    pub old: u64,
    pub process_group: u16,
    /// `SelectedGroupIndex`, and the selection in that group (+0x60, `GetNewAffinitySelection`).
    pub shown: usize,
    pub selection: u64,
    /// `IsPrimaryButtonEnabled`: on when the dialog opens (`UpdateAffinityDialog`'s argument;
    /// observed on), then a non-empty selection after each click. Picking another group leaves
    /// it as it was, so OK can send an empty mask there, as in the original.
    pub ok: bool,
}

impl Model {
    /// `InitAffinityDiag`'s coroutine: None when the process's group isn't in the list (it does
    /// nothing then); otherwise the process's group shown with its mask.
    pub fn new(name: &str, t: &Topology, mask: u64, group: u16, active_groups: u16) -> Option<Model> {
        let groups: Vec<(u16, String, Vec<String>)> = t.groups.iter().map(|g| (g.id, tm_res::fmt(tm_res::mui(34708), &[&g.id.to_string()]), cpu_names(g, t.nodes))).collect();
        let shown = groups.iter().position(|g| g.0 == group)?;
        let mut m = Model { name: name.to_string(), groups, show_group: active_groups > 1, old: mask, process_group: group, shown, selection: 0, ok: true };
        m.select_group(shown);
        Some(m)
    }

    /// `UpdateProcessorList` 0x14024e1bc (also `DialogPage_ProcessorGroupSelected`): the process's
    /// mask in its own group, nothing in another.
    pub fn select_group(&mut self, index: usize) {
        let Some(g) = self.groups.get(index) else { return };
        self.shown = index;
        self.selection = if g.0 == self.process_group { self.old } else { 0 };
    }

    pub fn description(&self) -> String {
        tm_res::fmt(tm_res::s("DialogPage_ProcAffinityDialogText"), &[&self.name])
    }

    fn count(&self) -> usize {
        self.groups.get(self.shown).map_or(0, |g| g.2.len())
    }

    /// The check boxes in order (`ProcessorList`): "All Processors", checked when every
    /// processor of the group is, then one per processor.
    pub fn boxes(&self) -> Vec<(String, bool)> {
        let n = self.count();
        let mut v = vec![(tm_res::s("DialogPage_ProcAffinityAllProcessorsCheckboxText").to_string(), self.selection == full_mask(n))];
        if let Some(g) = self.groups.get(self.shown) {
            v.extend(g.2.iter().enumerate().map(|(i, s)| (s.clone(), i < 64 && self.selection >> i & 1 != 0)));
        }
        v
    }

    /// `DialogPage_AffinityCheckboxClicked` 0x14026e1cc on box `index` (0 is All Processors), now
    /// `checked`: `AffinityStatusChanged` 0x14024cee0 sets or clears every processor or the one,
    /// then OK is on for a non-empty selection.
    pub fn click(&mut self, index: usize, checked: bool) {
        let n = self.count();
        if index == 0 {
            self.selection = if checked { full_mask(n) } else { 0 };
        } else if index <= n.min(64) {
            let bit = 1u64 << (index - 1);
            if checked {
                self.selection |= bit;
            } else {
                self.selection &= !bit;
            }
        }
        self.ok = self.selection != 0;
    }
}

/// 0x7762 for one row: Ok(None) for the fake PID or when the dialog would not open, else the
/// dialog's model. The handle is closed again; OK opens the process anew.
pub fn open(pid: u32, create_time: i64, name: &str) -> Result<Option<Model>, i32> {
    if is_fake_pid(pid) {
        return Ok(None);
    }
    let h = safe_open_process(0x600, pid, create_time)?;
    let (mask, group) = current_affinity(h.0)?;
    Ok(Model::new(name, topology(), mask, group, unsafe { GetActiveProcessorGroupCount() }))
}

/// 0x7765 for one row: `WdcSafeOpenProcess(0x600)`, then `SetAffinity`: `GetCurrentAffinity`
/// again (its error stops it), then `SetProcessAffinityMask` with the dialog's selection. The
/// original passes no group, so the mask applies to the process's own group whichever group the
/// dialog showed; the clone does the same (PLAN.md, "Still differs (Set affinity)").
pub fn apply(pid: u32, create_time: i64, mask: u64) -> Result<(), i32> {
    if is_fake_pid(pid) {
        return Ok(());
    }
    let h = safe_open_process(0x600, pid, create_time)?;
    current_affinity(h.0)?;
    unsafe { SetProcessAffinityMask(h.0, mask as usize) }.map_err(|_| last_hr())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::GetProcessTimes;

    fn create_time(child: &std::process::Child) -> i64 {
        let (mut c, mut x, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetProcessTimes(HANDLE(child.as_raw_handle()), &mut c, &mut x, &mut k, &mut u) }.unwrap();
        ((c.dwHighDateTime as u64) << 32 | c.dwLowDateTime as u64) as i64
    }

    fn spawn_ping() -> std::process::Child {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("ping").args(["-n", "60", "127.0.0.1"]).creation_flags(0x0800_0000).stdout(std::process::Stdio::null()).spawn().unwrap()
    }

    fn mask_of(child: &std::process::Child) -> u64 {
        let (mut p, mut s) = (0usize, 0usize);
        unsafe { GetProcessAffinityMask(HANDLE(child.as_raw_handle()), &mut p, &mut s) }.unwrap();
        p as u64
    }

    #[test]
    fn numbering() {
        // one group, one node: 0..n
        let t = number(&[(0, 4)], &[(0, vec![(0, 0xf)])]);
        assert_eq!(t, Topology { groups: vec![Group { id: 0, cpus: vec![(0, 0), (1, 0), (2, 0), (3, 0)] }], nodes: 1 });
        assert_eq!(cpu_names(&t.groups[0], t.nodes), ["CPU 0", "CPU 1", "CPU 2", "CPU 3"]);
        // two nodes in a group: numbered per node, named with the node
        let t = number(&[(0, 4)], &[(0, vec![(0, 0x3)]), (1, vec![(0, 0xc)])]);
        assert_eq!(t.groups[0].cpus, vec![(0, 0), (1, 0), (0, 1), (1, 1)]);
        assert_eq!(cpu_names(&t.groups[0], t.nodes), ["CPU 0 (Node 0)", "CPU 1 (Node 0)", "CPU 0 (Node 1)", "CPU 1 (Node 1)"]);
        // one node over two groups: each group starts again at 0
        let t = number(&[(0, 2), (1, 2)], &[(0, vec![(0, 0x3), (1, 0x3)])]);
        assert_eq!((t.groups[1].cpus.clone(), t.nodes), (vec![(0, 0), (1, 0)], 1));
        // a group no node names is skipped
        let t = number(&[(0, 2)], &[(0, vec![(5, 0x3)])]);
        assert_eq!(t.groups[0].cpus, vec![(0, 0), (1, 0)]);
    }

    #[test]
    fn this_machine() {
        let t = topology();
        let n: usize = t.groups.iter().map(|g| g.cpus.len()).sum();
        let all = unsafe { windows::Win32::System::Threading::GetActiveProcessorCount(0xffff) } as usize;
        assert_eq!(n, all);
        assert!(t.nodes >= 1);
    }

    #[test]
    fn model() {
        let t = number(&[(0, 20)], &[(0, vec![(0, 0xfffff)])]);
        assert!(Model::new("a.exe", &t, 0x9, 3, 1).is_none(), "a group the list doesn't have");
        let mut m = Model::new("Notepad.exe", &t, 0x9, 0, 1).unwrap();
        assert_eq!(m.description(), "Which processors are allowed to run \"Notepad.exe\"?");
        assert!(!m.show_group);
        let b = m.boxes();
        assert_eq!(b.len(), 21);
        assert_eq!(b[0], ("All Processors".to_string(), false));
        assert_eq!(b.iter().filter(|x| x.1).map(|x| x.0.as_str()).collect::<Vec<_>>(), ["CPU 0", "CPU 3"]);
        // All on, then off
        m.click(0, true);
        assert_eq!(m.selection, 0xfffff);
        assert!(m.boxes().iter().all(|x| x.1));
        m.click(0, false);
        assert_eq!(m.selection, 0);
        assert!(!m.ok);
        assert!(m.boxes().iter().all(|x| !x.1));
        // one at a time up to all: All follows
        for i in 1..=20 {
            m.click(i, true);
            assert!(m.ok);
            assert_eq!(m.boxes()[0].1, i == 20);
        }
        m.click(20, false);
        assert_eq!((m.selection, m.boxes()[0].1, m.boxes()[20].1), (0x7ffff, false, false));
        // a box past the group changes nothing
        m.click(40, true);
        assert_eq!(m.selection, 0x7ffff);
    }

    #[test]
    fn groups() {
        let t = number(&[(0, 64), (1, 8)], &[(0, vec![(0, u64::MAX)]), (1, vec![(1, 0xff)])]);
        let mut m = Model::new("a.exe", &t, u64::MAX, 0, 2).unwrap();
        assert!(m.show_group);
        assert_eq!(m.groups.iter().map(|g| g.1.as_str()).collect::<Vec<_>>(), ["Group 0", "Group 1"]);
        assert_eq!(m.groups[1].2[0], "CPU 0 (Node 1)");
        // 64 processors: All is checked with every bit (the original's mask is 0 there)
        assert!(m.boxes()[0].1);
        m.click(0, false);
        m.click(0, true);
        assert_eq!(m.selection, u64::MAX);
        // another group starts empty with OK as it was (on, as in the original); a click sets it
        m.select_group(1);
        assert_eq!((m.selection, m.ok, m.boxes().len()), (0, true, 9));
        m.click(2, true);
        m.click(2, false);
        assert!(!m.ok);
        m.select_group(0);
        assert_eq!((m.selection, m.ok), (u64::MAX, false), "the group change leaves OK off");
        m.select_group(1);
        m.click(2, true);
        assert_eq!(m.selection, 0x2);
        m.select_group(0);
        assert_eq!(m.selection, u64::MAX);
        m.select_group(7);
        assert_eq!(m.shown, 0);
    }

    #[test]
    fn open_and_apply() {
        let mut child = spawn_ping();
        let pid = child.id();
        let ct = create_time(&child);
        let m = open(pid, ct, "PING.EXE").unwrap().unwrap();
        assert_eq!(m.old, mask_of(&child));
        assert_eq!(m.boxes()[0].1, m.old == full_mask(m.groups[m.shown].2.len()));
        apply(pid, ct, 0x1).unwrap();
        assert_eq!(mask_of(&child), 0x1);
        let m = open(pid, ct, "PING.EXE").unwrap().unwrap();
        assert_eq!((m.old, m.boxes()[0].1, m.boxes()[1].1), (0x1, false, true));
        // an empty mask is ERROR_INVALID_PARAMETER; a reused PID is E_FAIL; System is E_INVALIDARG
        assert_eq!(apply(pid, ct, 0), Err(0x8007_0057u32 as i32));
        assert_eq!(apply(pid, ct + 1, 0x1), Err(crate::endtask::E_FAIL));
        assert_eq!(open(pid, ct + 1, "PING.EXE"), Err(crate::endtask::E_FAIL));
        assert_eq!(open(4, 0, "System"), Err(crate::endtask::E_INVALIDARG));
        assert_eq!(open(1, 0, "x"), Ok(None), "the fake PID");
        child.kill().unwrap();
        let _ = child.wait();
    }
}
