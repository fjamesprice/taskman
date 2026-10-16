//! Top-level windows per process, raw attributes only. Which windows make a process an App
//! (`WdcWindowMonitor::ShouldIncludeDesktopWindow`, the DataLayer `WindowDataUnit2+0x92`
//! flag) is decided in tm-model so the rule can be tuned against recorded snapshots.

use serde::Serialize;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Debug, Default, Serialize)]
pub struct WindowInfo {
    pub hwnd: usize,
    pub pid: u32,
    pub tid: u32,
    pub title: String,
    pub class: String,
    pub visible: bool,
    pub owner: usize,
    pub style: u32,
    pub ex_style: u32,
    pub cloaked: u32,
    pub hung: bool,
    pub iconic: bool,
    pub empty_rect: bool,
}

pub fn enumerate() -> Vec<WindowInfo> {
    let mut v: Vec<WindowInfo> = Vec::with_capacity(256);
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> windows::core::BOOL {
        let v = &mut *(l.0 as *mut Vec<WindowInfo>);
        let mut pid = 0u32;
        let tid = GetWindowThreadProcessId(h, Some(&mut pid));
        let visible = IsWindowVisible(h).as_bool();
        let mut w = WindowInfo { hwnd: h.0 as usize, pid, tid, visible, ..Default::default() };
        if visible {
            let mut buf = [0u16; 512];
            let n = GetWindowTextW(h, &mut buf);
            w.title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
            let n = GetClassNameW(h, &mut buf);
            w.class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
            w.owner = GetWindow(h, GW_OWNER).map(|o| o.0 as usize).unwrap_or(0);
            w.style = GetWindowLongW(h, GWL_STYLE) as u32;
            w.ex_style = GetWindowLongW(h, GWL_EXSTYLE) as u32;
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloaked as *mut _ as *mut _, 4);
            w.cloaked = cloaked;
            w.hung = IsHungAppWindow(h).as_bool();
            w.iconic = IsIconic(h).as_bool();
            let mut r = RECT::default();
            let _ = GetWindowRect(h, &mut r);
            w.empty_rect = r.right <= r.left || r.bottom <= r.top;
        }
        if visible {
            v.push(w);
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}
