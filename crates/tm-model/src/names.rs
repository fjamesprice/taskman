//! Friendly names. On this build Taskmgr names roots with
//! `AddOrUpdateRootAggregators_BeforeCentralizedFriendlyName` (57159351 off); the DataLayer
//! order (`datalayer.md` section 3) is: known process list, package display name,
//! FileDescription, shell shortcut, shell folder, window title (exactly one qualifying
//! window), image name without extension. Package, shortcut and shell-folder names are not
//! implemented yet; the parity harness lists the rows where that matters.

use tm_data::cpu::{PID_SYSTEM_INTERRUPTS, PID_TRANSIENT};
use tm_data::snapshot::Process;
use tm_data::windows::WindowInfo;

pub fn friendly_name(p: &Process, windows: &[WindowInfo]) -> String {
    match p.pid {
        0 => return "System Idle Process".into(), // 0x7E60
        PID_SYSTEM_INTERRUPTS if p.synthetic => return "System interrupts".into(), // 0x7E5E
        4 => return p.name.clone(),
        PID_TRANSIENT if p.synthetic => return "Transient processes".into(), // 0xBD30
        _ => {}
    }
    if !p.info.description.trim().is_empty() {
        return p.info.description.trim().to_string();
    }
    let titled: Vec<&WindowInfo> = windows.iter().filter(|w| w.pid == p.pid && !w.title.is_empty()).collect();
    if titled.len() == 1 {
        return titled[0].title.clone();
    }
    match p.name.rfind('.') {
        Some(i) if i > 0 => p.name[..i].to_string(),
        _ => p.name.clone(),
    }
}
