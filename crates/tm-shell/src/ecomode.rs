//! Efficiency mode as the original's `TaskManager::DataMonitors::EcoMode` (ecomode.cpp) runs
//! it (`taskmgr-exe.md` section 20): `ToggleEcoMode` opens the process with
//! PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION (`WdcSafeOpenProcess(0x1200)`,
//! PID and create-time checks) and turns the mode off when the PID is in the throttled set,
//! on otherwise. On (`ThrottleProcess`): the priority class goes into the set, then
//! IDLE_PRIORITY_CLASS and `ProcessPowerThrottling` {version 1, control EXECUTION_SPEED,
//! state EXECUTION_SPEED}. Off (`UnthrottleProcess`): the saved class back, `ProcessPowerThrottling`
//! {1, 0, 0} (the system decides again), the PID out of the set.
//!
//! The set also follows what the processes do themselves (`UpdateEcoMode` 0x14002d550, once per
//! refresh): a process with EXECUTION_SPEED in both masks and IDLE_PRIORITY_CLASS joins it with
//! its current class, one without leaves it. The original then saves IDLE for a process that
//! turned the mode on by itself, so turning it off leaves that process at Idle priority; the
//! clone restores NORMAL_PRIORITY_CLASS there, the original's own value for a PID it has no
//! entry for (PLAN.md "Known bugs in the original").
//!
//! The deny list (`m_efficiencyModeObjectDenyList`, from settings.json's
//! `EfficiencyModeDenyList`) greys the command for a process it matches
//! (`ProcessDescriptorDataUnit::IsEquivalent`).

use crate::endtask::{last_hr, safe_open_process};
use std::collections::HashMap;
use windows::Win32::System::Threading::{
    GetPriorityClass, ProcessPowerThrottling, SetPriorityClass, SetProcessInformation, PROCESS_CREATION_FLAGS, PROCESS_POWER_THROTTLING_STATE,
};

pub const IDLE_PRIORITY_CLASS: u32 = 0x40;
pub const NORMAL_PRIORITY_CLASS: u32 = 0x20;
const EXECUTION_SPEED: u32 = 1;

/// A `ProcessDescriptorDataUnit`: the three strings, lowercased by its constructor
/// (`StringToLowercase`).
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Descriptor {
    pub name: String,
    pub command_line: String,
    pub package: String,
}

impl Descriptor {
    pub fn new(name: &str, command_line: &str, package: &str) -> Self {
        Descriptor { name: name.to_lowercase(), command_line: command_line.to_lowercase(), package: package.to_lowercase() }
    }

    /// `IsEquivalent` 0x140099e94 (`self` is the deny-list entry, `q` the process): the names
    /// are equal, and each of the entry's command line and package that is not empty is found
    /// inside the process's.
    pub fn is_equivalent(&self, q: &Descriptor) -> bool {
        self.name == q.name
            && (self.command_line.is_empty() || q.command_line.contains(&self.command_line))
            && (self.package.is_empty() || q.package.contains(&self.package))
    }

    /// `ConvertOldToNewFormatDenyList` 0x1400aa770 for one old-format string: without a space
    /// the whole string is the name; otherwise the name runs to the first space, and the
    /// command line is the rest, or, when there is a '<', the part between the name and the
    /// '<' less one character, the package the part after the '<' less its last character
    /// ("name command line <package>").
    pub fn from_old(s: &str) -> Self {
        let w: Vec<u16> = s.encode_utf16().collect();
        let text = |a: usize, b: usize| String::from_utf16_lossy(&w[a.min(w.len())..b.min(w.len()).max(a.min(w.len()))]);
        let Some(space) = w.iter().position(|&c| c == b' ' as u16) else {
            return Descriptor::new(s, "", "");
        };
        let name = text(0, space);
        let Some(lt) = w.iter().position(|&c| c == b'<' as u16) else {
            return Descriptor::new(&name, &text(space + 1, w.len()), "");
        };
        // substr(lt + 1, size - lt - 2) and substr(name_len + 1, count) where count is
        // lt - name_len - 2 when name_len + 1 < lt and lt - name_len - 1 otherwise
        let package = text(lt + 1, (w.len()).saturating_sub(1).max(lt + 1));
        let n = name.encode_utf16().count();
        let start = n + 1;
        // (a '<' inside the name makes the count wrap around: the rest of the string)
        let end = if start < lt { lt - 1 } else if start == lt { lt } else { w.len() };
        Descriptor::new(&name, &text(start, end), &package)
    }
}

/// The deny list as settings.json gives it (`SetEfficiencyModeObjectDenyList` drops entries
/// without a name).
pub fn deny_list(d: Option<tm_settings::DenyList>) -> Vec<Descriptor> {
    let v: Vec<Descriptor> = match d {
        Some(tm_settings::DenyList::Objects(v)) => v.iter().map(|(n, c, p)| Descriptor::new(n, c, p)).collect(),
        Some(tm_settings::DenyList::Strings(v)) => v.iter().map(|s| Descriptor::from_old(s)).collect(),
        None => Vec::new(),
    };
    v.into_iter().filter(|d| !d.name.is_empty()).collect()
}

/// A PID in the throttled set.
#[derive(Clone, Copy, Debug)]
struct Entry {
    /// The priority class saved when the mode was turned on.
    priority: u32,
    /// Added by `UpdateEcoMode` (the process turned the mode on itself), not by a toggle.
    detected: bool,
}

#[derive(Default)]
pub struct EcoMode {
    throttled: HashMap<u32, Entry>,
    deny: Vec<Descriptor>,
    /// PIDs toggled here, with the time (UTC FILETIME) of the toggle: a snapshot collected
    /// before it still shows the old state and must not undo the set's change.
    toggled_at: HashMap<u32, i64>,
}

impl EcoMode {
    pub fn new(deny: Vec<Descriptor>) -> Self {
        EcoMode { deny, ..Default::default() }
    }

    /// `IsProcessThrottled` 0x1400610dc.
    pub fn is_throttled(&self, pid: u32) -> bool {
        self.throttled.contains_key(&pid)
    }

    /// `IsProcessInDenyList` 0x140099dc0 with the process's image name, command line and
    /// package full name (WAI+0x110/+0x130/+0x4E8, WPI+0x70/+0x4B0/+0x90; that these are those
    /// fields is inferred from their other uses).
    pub fn is_denied(&self, name: &str, command_line: &str, package: &str) -> bool {
        if self.deny.is_empty() {
            return false;
        }
        let q = Descriptor::new(name, command_line, package);
        self.deny.iter().any(|d| d.is_equivalent(&q))
    }

    /// `UpdateEcoMode` for one process of a snapshot collected from `collected_from` (UTC
    /// FILETIME): `throttled` and `priority` are its state then (priority 0: the process
    /// couldn't be opened, and the set stays as it is, as on the original's open failure).
    pub fn update(&mut self, pid: u32, throttled: bool, priority: u32, collected_from: i64) {
        if priority == 0 {
            return;
        }
        if let Some(&t) = self.toggled_at.get(&pid) {
            if collected_from <= t {
                return;
            }
            self.toggled_at.remove(&pid);
        }
        let on = throttled && priority == IDLE_PRIORITY_CLASS;
        match (on, self.throttled.contains_key(&pid)) {
            (true, false) => {
                self.throttled.insert(pid, Entry { priority, detected: true });
            }
            (false, true) => {
                self.throttled.remove(&pid);
            }
            _ => {}
        }
    }

    /// Drops the PIDs that are gone (`DataExpire`).
    pub fn retain(&mut self, alive: impl Fn(u32) -> bool) {
        self.throttled.retain(|&pid, _| alive(pid));
        self.toggled_at.retain(|&pid, _| alive(pid));
    }

    /// `ToggleEcoMode` 0x14028b3e4 in the rejuvenated view (no confirmation here; the callers
    /// ask first): Ok(true) when the mode is on now, Ok(false) when off, Err(HRESULT).
    pub fn toggle(&mut self, pid: u32, create_time: i64) -> Result<bool, i32> {
        let h = safe_open_process(0x1200, pid, create_time)?;
        let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime() };
        self.toggled_at.insert(pid, ((now.dwHighDateTime as u64) << 32 | now.dwLowDateTime as u64) as i64);
        if self.is_throttled(pid) {
            self.unthrottle(h.0, pid).map(|_| false)
        } else {
            self.throttle(h.0, pid).map(|_| true)
        }
    }

    /// `ThrottleProcess` 0x14028b2f4: the class is saved before anything is set, and stays in
    /// the set when a later step fails (as in the original).
    fn throttle(&mut self, h: windows::Win32::Foundation::HANDLE, pid: u32) -> Result<(), i32> {
        let class = unsafe { GetPriorityClass(h) };
        self.throttled.insert(pid, Entry { priority: class, detected: false });
        set_priority(h, IDLE_PRIORITY_CLASS)?;
        set_throttling(h, EXECUTION_SPEED)
    }

    /// `UnthrottleProcess` 0x14028b500: the saved class (NORMAL without an entry, and for an
    /// entry `UpdateEcoMode` made: the fix above), the throttling reset, the PID out of the set
    /// only when both worked.
    fn unthrottle(&mut self, h: windows::Win32::Foundation::HANDLE, pid: u32) -> Result<(), i32> {
        let class = match self.throttled.get(&pid) {
            Some(e) if !e.detected => e.priority,
            _ => NORMAL_PRIORITY_CLASS,
        };
        set_priority(h, class)?;
        set_throttling(h, 0)?;
        self.throttled.remove(&pid);
        Ok(())
    }
}

/// `EcoMode::SetPriority` 0x14028b2b0.
fn set_priority(h: windows::Win32::Foundation::HANDLE, class: u32) -> Result<(), i32> {
    unsafe { SetPriorityClass(h, PROCESS_CREATION_FLAGS(class)) }.map_err(|_| last_hr())
}

/// `SetProcessInformation(ProcessPowerThrottling)` with version 1 and `mask` in both masks.
fn set_throttling(h: windows::Win32::Foundation::HANDLE, mask: u32) -> Result<(), i32> {
    let st = PROCESS_POWER_THROTTLING_STATE { Version: 1, ControlMask: mask, StateMask: mask };
    unsafe { SetProcessInformation(h, ProcessPowerThrottling, &st as *const _ as *const _, std::mem::size_of_val(&st) as u32) }.map_err(|_| last_hr())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{FILETIME, HANDLE};
    use windows::Win32::System::Threading::{GetProcessInformation, GetProcessTimes};

    fn d(n: &str, c: &str, p: &str) -> Descriptor {
        Descriptor::new(n, c, p)
    }

    #[test]
    fn equivalence_rules() {
        let q = d("Msedge.exe", r#""C:\Edge\msedge.exe" --type=renderer"#, "Pkg_1.0_x64__abc");
        assert!(d("msedge.exe", "", "").is_equivalent(&q));
        assert!(!d("msedge", "", "").is_equivalent(&q));
        assert!(d("msedge.exe", "--TYPE=renderer", "").is_equivalent(&q));
        assert!(!d("msedge.exe", "--type=gpu", "").is_equivalent(&q));
        assert!(d("msedge.exe", "", "pkg_1").is_equivalent(&q));
        assert!(d("msedge.exe", "renderer", "__abc").is_equivalent(&q));
        assert!(!d("msedge.exe", "renderer", "other").is_equivalent(&q));
        assert!(!d("msedge.exe", "", "x").is_equivalent(&d("msedge.exe", "", "")));
    }

    #[test]
    fn old_format() {
        assert_eq!(Descriptor::from_old("Foo.exe"), d("foo.exe", "", ""));
        assert_eq!(Descriptor::from_old("foo.exe -a -b"), d("foo.exe", "-a -b", ""));
        assert_eq!(Descriptor::from_old("foo.exe -a <Pkg_x>"), d("foo.exe", "-a", "pkg_x"));
        assert_eq!(Descriptor::from_old("foo.exe <Pkg_x>"), d("foo.exe", "", "pkg_x"));
    }

    #[test]
    fn deny_list_drops_nameless_entries() {
        let l = deny_list(Some(tm_settings::DenyList::Objects(vec![("".into(), "x".into(), "".into()), ("A.exe".into(), "".into(), "".into())])));
        assert_eq!(l, vec![d("a.exe", "", "")]);
        let e = EcoMode::new(l);
        assert!(e.is_denied("a.EXE", "anything", ""));
        assert!(!e.is_denied("b.exe", "", ""));
    }

    #[test]
    fn update_follows_the_process() {
        let mut e = EcoMode::default();
        e.update(10, true, IDLE_PRIORITY_CLASS, 5);
        assert!(e.is_throttled(10));
        e.update(10, true, NORMAL_PRIORITY_CLASS, 6);
        assert!(!e.is_throttled(10));
        e.update(11, true, IDLE_PRIORITY_CLASS, 5);
        e.update(11, false, 0, 6);
        assert!(e.is_throttled(11), "a process that can't be opened keeps its state");
        e.toggled_at.insert(11, 100);
        e.update(11, false, NORMAL_PRIORITY_CLASS, 90);
        assert!(e.is_throttled(11), "a snapshot older than the toggle is ignored");
        e.update(11, false, NORMAL_PRIORITY_CLASS, 110);
        assert!(!e.is_throttled(11));
        e.retain(|_| false);
        assert!(e.throttled.is_empty() && e.toggled_at.is_empty());
    }

    fn create_time(child: &std::process::Child) -> i64 {
        let (mut c, mut x, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetProcessTimes(HANDLE(child.as_raw_handle()), &mut c, &mut x, &mut k, &mut u) }.unwrap();
        ((c.dwHighDateTime as u64) << 32 | c.dwLowDateTime as u64) as i64
    }

    /// (priority class, control mask, state mask) of the test's own child.
    fn state(child: &std::process::Child) -> (u32, u32, u32) {
        let h = HANDLE(child.as_raw_handle());
        let mut st = PROCESS_POWER_THROTTLING_STATE { Version: 1, ..Default::default() };
        unsafe { GetProcessInformation(h, ProcessPowerThrottling, &mut st as *mut _ as *mut _, std::mem::size_of_val(&st) as u32) }.unwrap();
        (unsafe { GetPriorityClass(h) }, st.ControlMask, st.StateMask)
    }

    fn spawn_ping(class: u32) -> std::process::Child {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("ping").args(["-n", "60", "127.0.0.1"]).creation_flags(0x0800_0000 | class).stdout(std::process::Stdio::null()).spawn().unwrap()
    }

    #[test]
    fn toggles_a_spawned_process_on_and_off() {
        const BELOW_NORMAL: u32 = 0x4000;
        let mut child = spawn_ping(BELOW_NORMAL);
        let (pid, ct) = (child.id(), create_time(&child));
        let mut e = EcoMode::default();
        assert_eq!(state(&child).0, BELOW_NORMAL);
        assert_eq!(e.toggle(pid, ct), Ok(true));
        assert!(e.is_throttled(pid));
        assert_eq!(state(&child), (IDLE_PRIORITY_CLASS, EXECUTION_SPEED, EXECUTION_SPEED));
        assert_eq!(e.toggle(pid, ct), Ok(false));
        assert!(!e.is_throttled(pid));
        assert_eq!(state(&child), (BELOW_NORMAL, 0, 0));
        // a reused PID (other create time) is E_FAIL and changes nothing
        assert_eq!(e.toggle(pid, ct + 1), Err(crate::endtask::E_FAIL));
        assert_eq!(state(&child), (BELOW_NORMAL, 0, 0));
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn self_throttled_process_goes_back_to_normal() {
        let mut child = spawn_ping(IDLE_PRIORITY_CLASS);
        let (pid, ct) = (child.id(), create_time(&child));
        let h = HANDLE(child.as_raw_handle());
        set_throttling(h, EXECUTION_SPEED).unwrap();
        let mut e = EcoMode::default();
        let (class, c, s) = state(&child);
        e.update(pid, c & s & EXECUTION_SPEED != 0, class, 1);
        assert!(e.is_throttled(pid));
        assert_eq!(e.toggle(pid, ct), Ok(false));
        // the original would set IDLE_PRIORITY_CLASS again here (Known bugs)
        assert_eq!(state(&child), (NORMAL_PRIORITY_CLASS, 0, 0));
        let _ = child.kill();
        let _ = child.wait();
    }
}
