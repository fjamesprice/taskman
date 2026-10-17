//! Top-level windows per process, with the attributes Task Manager's window monitor uses
//! (`WdcWindowMonitor::UpdateWindow`, `DetermineProcessSubgroup`,
//! `ShouldIncludeDesktopWindow`, `EnumerateWindowTabs`; `taskmgr-exe.md` section 11). The
//! include decision is made in tm-model.

use serde::Serialize;
use windows::core::GUID;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct WindowInfo {
    pub hwnd: usize,
    pub pid: u32,
    pub tid: u32,
    pub title: String,
    pub class: String,
    pub visible: bool,
    pub owner: usize,
    pub owner_visible: bool,
    pub style: u32,
    pub ex_style: u32,
    pub cloaked: u32,
    pub hung: bool,
    pub iconic: bool,
    pub empty_rect: bool,
    /// `GetWindowBand`: 1 default, 2 desktop, others immersive (0 when the call failed).
    pub band: u32,
    /// Taskbar tabs of this frame (`PKEY_Taskbar_TabList`): (tab HWND, title).
    pub tabs: Vec<(usize, String)>,
    /// The window's explicit AppUserModelID (`CallerIdentity::GetWeakWindowAppId` 0x14007b720:
    /// the global atom in property "{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3} 5"), or empty.
    pub aumid: String,
}

#[link(name = "user32", kind = "raw-dylib")]
extern "system" {
    fn GetWindowBand(h: HWND, band: *mut u32) -> i32;
}

/// `PKEY_Taskbar_TabList` {57086c23-86c6-478f-afb2-236188c8f47f}, 3 (read from Taskmgr.exe
/// at 0x1402e4b28): VT_VECTOR | VT_UI4 of tab HWNDs.
const PKEY_TASKBAR_TABLIST: windows::Win32::Foundation::PROPERTYKEY =
    windows::Win32::Foundation::PROPERTYKEY { fmtid: GUID::from_u128(0x57086c23_86c6_478f_afb2_236188c8f47f), pid: 3 };

/// Atom 0xA91B: the tab window property that names its frame (`EnumerateWindowTabs`).
const TAB_FRAME_ATOM: u16 = 0xA91B;

fn weak_app_id(h: HWND) -> String {
    use windows::Win32::System::DataExchange::GlobalGetAtomNameW;
    unsafe {
        let a = GetPropW(h, windows::core::w!("{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3} 5"));
        if a.0.is_null() {
            return String::new();
        }
        let mut buf = [0u16; 256];
        let n = GlobalGetAtomNameW(a.0 as usize as u16, &mut buf);
        String::from_utf16_lossy(&buf[..n as usize])
    }
}

fn text(h: HWND) -> String {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn tabs(h: HWND) -> Vec<(usize, String)> {
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
    let mut out = Vec::new();
    unsafe {
        let Ok(store) = SHGetPropertyStoreForWindow::<IPropertyStore>(h) else { return out };
        let Ok(mut v) = store.GetValue(&PKEY_TASKBAR_TABLIST) else { return out };
        // VT_VECTOR | VT_UI4
        let raw = &v as *const _ as *const u8;
        let vt = *(raw as *const u16);
        if vt == 0x1013 {
            let count = *(raw.add(8) as *const u32) as usize;
            let elems = *(raw.add(16) as *const *const u32);
            if !elems.is_null() {
                for i in 0..count {
                    let tab = HWND(*elems.add(i) as usize as *mut _);
                    let frame = GetPropW(tab, windows::core::PCWSTR(TAB_FRAME_ATOM as usize as *const u16));
                    if frame.0 as usize == h.0 as usize {
                        out.push((tab.0 as usize, text(tab)));
                    }
                }
            }
        }
        let _ = PropVariantClear(&mut v);
    }
    out
}

pub fn enumerate() -> Vec<WindowInfo> {
    let mut v: Vec<WindowInfo> = Vec::with_capacity(256);
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> windows::core::BOOL {
        let v = &mut *(l.0 as *mut Vec<WindowInfo>);
        if !IsWindowVisible(h).as_bool() {
            return true.into();
        }
        let mut pid = 0u32;
        let tid = GetWindowThreadProcessId(h, Some(&mut pid));
        let mut w = WindowInfo { hwnd: h.0 as usize, pid, tid, visible: true, title: text(h), ..Default::default() };
        let mut buf = [0u16; 256];
        let n = GetClassNameW(h, &mut buf);
        w.class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        if let Ok(o) = GetWindow(h, GW_OWNER) {
            w.owner = o.0 as usize;
            w.owner_visible = IsWindowVisible(o).as_bool();
        }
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
        let mut band = 0u32;
        if GetWindowBand(h, &mut band) != 0 {
            w.band = band;
        }
        w.aumid = weak_app_id(h);
        if w.owner == 0 {
            w.tabs = tabs(h);
        }
        v.push(w);
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}
