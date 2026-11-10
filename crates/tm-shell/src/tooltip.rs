//! DirectUI's element tooltips (`HWNDElement::ActivateTooltip`, `WdcMonitor::GetTooltipWnd`
//! 0x1401645f4, `SetTooltipTheme` 0x14016509c): one `tooltips_class32` window per monitor
//! window (WS_EX_TOPMOST, WS_POPUP, owned by the main window, max tip width 200), themed
//! `DarkMode_Explorer` or `Explorer`, showing the hovered element's accessible description.
//! The page is a XAML island, so the control can't follow the pointer itself: the clone keeps
//! one tracking tool and runs the control's own delays: the tip shows the double-click time
//! after the pointer reaches an element, under the cursor where the original's appears
//! (measured: the cursor's x, 18 px under its hot spot at 100 %), and goes away ten times that
//! later (measured: shown 4.5 s after the pointer arrived, gone at 5.5 s).

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::Controls::{InitCommonControlsEx, SetWindowTheme, ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, TTF_ABSOLUTE, TTF_TRACK, TTM_ACTIVATE, TTM_ADDTOOLW, TTM_SETMAXTIPWIDTH, TTM_TRACKACTIVATE, TTM_TRACKPOSITION, TTM_UPDATETIPTEXTW, TTTOOLINFOW};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetCursorPos, GetWindow, KillTimer, SendMessageW, SetTimer, CW_USEDEFAULT, GW_OWNER, WS_EX_TOPMOST, WS_POPUP,
};

const SHOW_TIMER: usize = 1;
const HIDE_TIMER: usize = 2;

pub struct Tip {
    owner: HWND,
    hwnd: HWND,
    dark: Option<bool>,
    /// The element under the pointer: its key and text.
    current: Option<(String, String)>,
    text: Vec<u16>,
}

fn info(owner: HWND, text: *mut u16) -> TTTOOLINFOW {
    TTTOOLINFOW {
        cbSize: std::mem::size_of::<TTTOOLINFOW>() as u32,
        uFlags: TTF_TRACK | TTF_ABSOLUTE,
        hwnd: owner,
        uId: 1,
        lpszText: windows::core::PWSTR(text),
        ..Default::default()
    }
}

/// The hover time ran out on an element: the tip shows under the cursor.
unsafe extern "system" fn show(hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    let _ = KillTimer(Some(hwnd), id);
    let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
    let mut pt = POINT::default();
    let _ = GetCursorPos(&mut pt);
    let dpi = windows::Win32::UI::HiDpi::GetDpiForWindow(owner).max(96);
    let y = pt.y + (18 * dpi as i32 + 48) / 96;
    SendMessageW(hwnd, TTM_TRACKPOSITION, None, Some(LPARAM((((y as u16) as isize) << 16) | (pt.x as u16) as isize)));
    let ti = info(owner, std::ptr::null_mut());
    SendMessageW(hwnd, TTM_TRACKACTIVATE, Some(WPARAM(1)), Some(LPARAM(&ti as *const _ as isize)));
    SetTimer(Some(hwnd), HIDE_TIMER, GetDoubleClickTime() * 10, Some(autopop));
}

/// TTDT_AUTOPOP ran out: the tip goes away until the pointer reaches another element.
unsafe extern "system" fn autopop(hwnd: HWND, _msg: u32, id: usize, _time: u32) {
    let _ = KillTimer(Some(hwnd), id);
    let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
    let ti = info(owner, std::ptr::null_mut());
    SendMessageW(hwnd, TTM_TRACKACTIVATE, Some(WPARAM(0)), Some(LPARAM(&ti as *const _ as isize)));
}

impl Tip {
    pub fn new(owner: HWND) -> Self {
        Tip { owner, hwnd: HWND::default(), dark: None, current: None, text: Vec::new() }
    }

    /// `GetTooltipWnd`: made on first use.
    fn ensure(&mut self, dark: bool) -> bool {
        unsafe {
            if self.hwnd.is_invalid() {
                // The class is registered by comctl32 v6 on request (the original's DirectUI has
                // done so by the time it shows a tip).
                let icc = INITCOMMONCONTROLSEX { dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32, dwICC: ICC_TAB_CLASSES };
                let _ = InitCommonControlsEx(&icc);
                let Ok(h) = CreateWindowExW(WS_EX_TOPMOST, w!("tooltips_class32"), PCWSTR::null(), WS_POPUP, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, CW_USEDEFAULT, Some(self.owner), None, None, None) else {
                    crate::log::line("tooltip: CreateWindowExW(tooltips_class32) failed");
                    return false;
                };
                self.hwnd = h;
                SendMessageW(h, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(200)));
                self.text = vec![0];
                let ti = info(self.owner, self.text.as_mut_ptr());
                SendMessageW(h, TTM_ADDTOOLW, None, Some(LPARAM(&ti as *const _ as isize)));
                SendMessageW(h, TTM_ACTIVATE, Some(WPARAM(1)), None);
            }
            if self.dark != Some(dark) {
                // SetTooltipTheme: the dark-mode window property, then the TM theme name.
                self.dark = Some(dark);
                if !crate::theme::high_contrast() {
                    crate::window::set_dark(self.hwnd, dark);
                    let _ = SetWindowTheme(self.hwnd, if dark { w!("DarkMode_Explorer") } else { w!("Explorer") }, None);
                }
            }
        }
        true
    }

    /// The pointer moved: `hit` is the element under it (a key, its text and its rectangle in
    /// the owner's client pixels), or None.
    pub fn hover(&mut self, dark: bool, hit: Option<(String, String, RECT)>) {
        if hit.is_none() && self.hwnd.is_invalid() {
            return;
        }
        let key = hit.map(|(k, t, _)| (k, t));
        if key == self.current || !self.ensure(dark) {
            return;
        }
        unsafe {
            // Another element: the shown tip goes away and the hover time starts again.
            let _ = KillTimer(Some(self.hwnd), SHOW_TIMER);
            let _ = KillTimer(Some(self.hwnd), HIDE_TIMER);
            let ti = info(self.owner, std::ptr::null_mut());
            SendMessageW(self.hwnd, TTM_TRACKACTIVATE, Some(WPARAM(0)), Some(LPARAM(&ti as *const _ as isize)));
            if let Some((_, text)) = &key {
                self.text = text.encode_utf16().chain(Some(0)).collect();
                let ti = info(self.owner, self.text.as_mut_ptr());
                SendMessageW(self.hwnd, TTM_UPDATETIPTEXTW, None, Some(LPARAM(&ti as *const _ as isize)));
                SetTimer(Some(self.hwnd), SHOW_TIMER, GetDoubleClickTime(), Some(show));
            }
        }
        self.current = key;
    }

    /// The pointer left the page, a button went down or the page hid.
    pub fn hide(&mut self) {
        if !self.hwnd.is_invalid() && self.current.is_some() {
            let dark = self.dark.unwrap_or(true);
            self.hover(dark, None);
        }
    }
}

impl Drop for Tip {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}
