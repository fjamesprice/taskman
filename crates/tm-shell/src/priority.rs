//! Set priority on the Details page as `WdcListView::SetProcessPriority` 0x14016bd4c runs it
//! (`taskmgr-exe.md` 21). The commands 30488-30493 (0x7718-0x771D: Realtime, High, Above
//! normal, Normal, Below normal, Low) act on the first selected row (`GetSelectedItem`). Nothing
//! happens when the row's class, as the last refresh read it (`GetProcessPriority`, the Base
//! priority value), is already the one asked for. Otherwise the process is opened with
//! PROCESS_SET_INFORMATION | PROCESS_QUERY_LIMITED_INFORMATION (`WdcSafeOpenProcess(0x1200)`,
//! PID and create-time checks) before anything is asked; a process in Efficiency mode's
//! throttled set is confirmed with 0x76C8 ("Changing the priority will turn off Efficiency
//! mode") and has the mode turned off (`ToggleEcoMode`) first, any other with the command's
//! own confirmation. Then `SetPriorityClass`; when Realtime was asked and the class reads High
//! afterwards (no SeIncreaseBasePriorityPrivilege), a warning message box (32450, 32451). The
//! errors go to `TmShowErrorMessage(.., 37230, hr)`, E_FAIL excepted.

use crate::ecomode::EcoMode;
use crate::endtask::{last_hr, safe_open_process, Owned};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Threading::{GetPriorityClass, SetPriorityClass, PROCESS_CREATION_FLAGS};

pub const REALTIME: u32 = 30488;
pub const LOW: u32 = 30493;
/// `WdcConfirmProcessCommand`'s case for a priority change that turns Efficiency mode off.
pub const CONFIRM_ECO_OFF: u32 = 0x76C8;

pub const REALTIME_PRIORITY_CLASS: u32 = 0x100;
pub const HIGH_PRIORITY_CLASS: u32 = 0x80;

/// The class a command sets (`SetProcessPriority`); anything but the five others is Normal.
pub fn class_for_command(c: u32) -> u32 {
    match c {
        30488 => REALTIME_PRIORITY_CLASS,
        30489 => HIGH_PRIORITY_CLASS,
        30490 => 0x8000,
        30492 => 0x4000,
        30493 => 0x40,
        _ => 0x20,
    }
}

/// `GetProcessCurrentPriorityCommand` 0x140168c5c: the radio item for a class; Normal for one
/// it doesn't know, N/A (0) included.
pub fn command_for_class(class: u32) -> u32 {
    match class {
        0x40 => 30493,
        0x80 => 30489,
        0x100 => 30488,
        0x4000 => 30492,
        0x8000 => 30490,
        _ => 30491,
    }
}

/// `HasDisabledOperations` 0x140169400 with feature 59416109 off: PIDs 0, 1 and 4.
pub fn has_disabled_operations(pid: u32) -> bool {
    pid & !5 == 0 && pid != 5
}

/// `WdcListView::OnMessage` 0x1400ce4d0 greys the six items when none of the selected rows is
/// a process that isn't suspended, or when the first selected row has disabled operations.
pub fn menu_greyed(c: &SelectedCount, first_pid: u32) -> bool {
    c.normal == 0 || has_disabled_operations(first_pid)
}

/// What `WdcListView::GetSelectedProcessCount` 0x140168d9c gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SelectedCount {
    /// Rows the monitor has that are not suspended, 0, 1 or 2 ("several").
    pub normal: usize,
    /// Rows the monitor has whose Status is Suspended (32212), 0, 1 or 2.
    pub suspended: usize,
    /// Rows the monitor doesn't have, 0, 1 or 2.
    pub missing: usize,
    pub critical: bool,
    /// The first critical row's name, else the only row's when one is counted, else none.
    pub name: Option<String>,
}

/// One selected row for `selected_process_count`: its PID and, when the snapshot has it,
/// whether it is suspended and its name.
pub struct SelectedRow {
    pub pid: u32,
    pub found: Option<(bool, String)>,
}

/// `GetSelectedProcessCount` over the selected rows in list order: the counts, the critical
/// state of the first row `critical` says is (asked row by row until one is, fake PIDs
/// skipped) and the name.
pub fn selected_process_count(rows: &[SelectedRow], critical: impl Fn(u32) -> bool) -> SelectedCount {
    let mut c = SelectedCount::default();
    let mut critical_name = None;
    let mut name = None;
    for r in rows {
        if !c.critical && !crate::endtask::is_fake_pid(r.pid) && critical(r.pid) {
            c.critical = true;
            critical_name = r.found.as_ref().map(|f| f.1.clone());
        }
        match &r.found {
            None => c.missing = (c.missing + 1).min(2),
            Some((suspended, n)) => {
                let k = if *suspended { &mut c.suspended } else { &mut c.normal };
                if *k == 0 {
                    name = Some(n.clone());
                }
                *k = (*k + 1).min(2);
            }
        }
    }
    c.name = if c.critical { critical_name } else if c.normal + c.suspended == 1 { name } else { None };
    c
}

/// The confirmation's name argument: `StringCchPrintfW` prints a null `%s` as "(null)", which
/// is what the original's title shows with several rows selected.
pub fn confirm_name(c: &SelectedCount) -> String {
    c.name.clone().unwrap_or_else(|| "(null)".into())
}

/// A priority change waiting for its confirmation, with the process handle the original keeps
/// open over the dialog.
pub struct Pending {
    pub pid: u32,
    pub create_time: i64,
    pub class: u32,
    /// The process is in the throttled set: Efficiency mode goes off first.
    pub eco: bool,
    handle: Owned,
}

/// The part of `SetProcessPriority` before the confirmation: Ok(None) when `current` is the
/// class asked for, else the opened process (or the open's HRESULT).
pub fn open(pid: u32, create_time: i64, current: u32, command: u32, eco: &EcoMode) -> Result<Option<Pending>, i32> {
    let class = class_for_command(command);
    if current == class {
        return Ok(None);
    }
    let handle = safe_open_process(0x1200, pid, create_time)?;
    Ok(Some(Pending { pid, create_time, class, eco: eco.is_throttled(pid), handle }))
}

/// The part after the confirmation: `ToggleEcoMode` for a throttled process (an error stops
/// there), then `SetPriorityClass`. Ok(true) when Realtime fell back to High.
pub fn apply(p: Pending, eco: &mut EcoMode) -> Result<bool, i32> {
    if p.eco {
        eco.toggle(p.pid, p.create_time)?;
    }
    set_class(p.handle.0, p.class)
}

/// `SetPriorityClass` (GetLastError as an HRESULT, E_FAIL for 0), then the Realtime check.
fn set_class(h: HANDLE, class: u32) -> Result<bool, i32> {
    unsafe { SetPriorityClass(h, PROCESS_CREATION_FLAGS(class)) }.map_err(|_| last_hr())?;
    Ok(class == REALTIME_PRIORITY_CLASS && unsafe { GetPriorityClass(h) } == HIGH_PRIORITY_CLASS)
}

/// The Realtime warning's (text, caption): 32451 in a `MessageBoxW` titled 32450 with
/// MB_ICONWARNING.
pub fn realtime_fallback_text() -> (String, String) {
    (tm_res::mui(32451).into(), tm_res::mui(32450).into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetProcessInformation, GetProcessTimes, ProcessPowerThrottling, PROCESS_POWER_THROTTLING_STATE};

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
    fn command_maps() {
        for c in REALTIME..=LOW {
            assert_eq!(command_for_class(class_for_command(c)), c);
        }
        assert_eq!(class_for_command(30491), 0x20);
        assert_eq!(command_for_class(0), 30491, "N/A checks Normal");
        assert_eq!((0..8).filter(|&p| has_disabled_operations(p)).collect::<Vec<_>>(), vec![0, 1, 4]);
    }

    #[test]
    fn selection_counts() {
        let row = |pid, f: Option<(bool, &str)>| SelectedRow { pid, found: f.map(|(s, n)| (s, n.to_string())) };
        let one = selected_process_count(&[row(10, Some((false, "a.exe")))], |_| false);
        assert_eq!(one, SelectedCount { normal: 1, name: Some("a.exe".into()), ..Default::default() });
        assert!(!menu_greyed(&one, 10));
        assert!(menu_greyed(&one, 4));
        let sus = selected_process_count(&[row(10, Some((true, "a.exe")))], |_| false);
        assert_eq!((sus.suspended, sus.name.as_deref()), (1, Some("a.exe")));
        assert!(menu_greyed(&sus, 10), "a suspended row alone is greyed");
        let many = selected_process_count(&[row(10, Some((true, "a"))), row(11, Some((false, "b"))), row(12, Some((false, "c"))), row(13, Some((false, "d"))), row(14, None)], |_| false);
        assert_eq!(many, SelectedCount { normal: 2, suspended: 1, missing: 1, critical: false, name: None });
        assert_eq!(confirm_name(&many), "(null)");
        assert!(!menu_greyed(&many, 10), "a suspended first row with others is not greyed");
        let crit = selected_process_count(&[row(10, Some((false, "a"))), row(11, Some((false, "b")))], |p| p == 11);
        assert_eq!((crit.critical, crit.name.as_deref()), (true, Some("b")));
    }

    #[test]
    fn confirm_texts() {
        let (t, b, p) = crate::endtask::confirm_text(30489, 1, true, "x.exe").unwrap();
        assert_eq!(t, "Do you want to change the priority of 'x.exe'?");
        assert_eq!(b, tm_res::mui(32448));
        assert_eq!(p, "Change priority");
        let (_, b, p) = crate::endtask::confirm_text(CONFIRM_ECO_OFF, 2, false, "(null)").unwrap();
        assert_eq!(b, "Changing the priority will turn off Efficiency mode. Do you want to continue?");
        assert_eq!(p, "Change priority");
        assert!(crate::endtask::confirm_text(30493, 0, false, "x").is_none());
    }

    #[test]
    fn sets_a_spawned_process_class() {
        let mut child = spawn_ping(0x20);
        let (pid, ct) = (child.id(), create_time(&child));
        let mut eco = EcoMode::default();
        let mut current = 0x20;
        assert!(open(pid, ct, current, 30491, &eco).unwrap().is_none(), "the same class does nothing");
        for c in [30492, LOW, 30490, 30489, 30491] {
            let p = open(pid, ct, current, c, &eco).unwrap().expect("opened");
            assert!(!p.eco);
            assert_eq!(apply(p, &mut eco), Ok(false));
            current = class_for_command(c);
            assert_eq!(state(&child).0, current);
        }
        // Realtime: High without SeIncreaseBasePriorityPrivilege (and the warning)
        let p = open(pid, ct, current, REALTIME, &eco).unwrap().unwrap();
        let fell_back = apply(p, &mut eco).unwrap();
        let class = state(&child).0;
        assert!(class == REALTIME_PRIORITY_CLASS || class == HIGH_PRIORITY_CLASS);
        assert_eq!(fell_back, class == HIGH_PRIORITY_CLASS);
        if !tm_data::collector::is_elevated() {
            assert!(fell_back);
        }
        // a reused PID (other create time) is E_FAIL before anything is asked
        assert_eq!(open(pid, ct + 1, class, 30491, &eco).err(), Some(crate::endtask::E_FAIL));
        assert_eq!(state(&child).0, class);
        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn throttled_process_leaves_efficiency_mode() {
        let mut child = spawn_ping(0x4000);
        let (pid, ct) = (child.id(), create_time(&child));
        let mut eco = EcoMode::default();
        assert_eq!(eco.toggle(pid, ct), Ok(true));
        assert_eq!(state(&child), (0x40, 1, 1));
        let p = open(pid, ct, 0x40, 30490, &eco).unwrap().unwrap();
        assert!(p.eco);
        assert_eq!(apply(p, &mut eco), Ok(false));
        assert!(!eco.is_throttled(pid));
        assert_eq!(state(&child), (0x8000, 0, 0));
        let _ = child.kill();
        let _ = child.wait();
    }
}
