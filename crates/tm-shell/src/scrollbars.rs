//! The list's scroll bars: Win32 SCROLLBAR controls, like the original's DirectUI
//! `CCVScrollBar`/`CCHScrollBar` (common-control scroll bars themed `DarkMode_Explorer` or
//! `Explorer`). On Windows 11 they rest as a 17 px track with a 2 px thumb line and widen on
//! hover (observed in the real app: #171717 track, #959595 thumb, always shown when the list
//! overflows). The XAML ScrollViewer under the list keeps doing the wheel, touch and keyboard
//! scrolling with its own bars hidden; the two are kept in step here.

use windows::core::w;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Controls::{SetScrollInfo, SetWindowTheme};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct ScrollBars {
    pub vbar: HWND,
    pub hbar: HWND,
    shown: (bool, bool),
}

/// Scroll position after a WM_VSCROLL / WM_HSCROLL code.
pub fn target(code: u32, pos: f32, line: f32, page: f32, max: f32, track: i32) -> f32 {
    let t = match SCROLLBAR_COMMAND(code as i32) {
        SB_LINEUP => pos - line,
        SB_LINEDOWN => pos + line,
        SB_PAGEUP => pos - page,
        SB_PAGEDOWN => pos + page,
        SB_THUMBTRACK | SB_THUMBPOSITION => track as f32,
        SB_TOP => 0.0,
        SB_BOTTOM => max,
        _ => return pos,
    };
    t.clamp(0.0, max.max(0.0))
}

impl ScrollBars {
    pub fn new(parent: HWND, dark: bool) -> Self {
        // Layered (alpha 255) so each bar has its own surface: a plain child draws into the
        // main window's redirection bitmap, which the XAML island's content covers.
        let make = |style: i32| unsafe {
            let h = CreateWindowExW(
                WS_EX_LAYERED,
                w!("SCROLLBAR"),
                None,
                WS_CHILD | WINDOW_STYLE(style as u32),
                0,
                0,
                0,
                0,
                Some(parent),
                None,
                None,
                None,
            )
            .unwrap_or_default();
            let _ = SetLayeredWindowAttributes(h, windows::Win32::Foundation::COLORREF(0), 255, LWA_ALPHA);
            h
        };
        let s = ScrollBars { vbar: make(SBS_VERT), hbar: make(SBS_HORZ), shown: (false, false) };
        s.set_theme(dark);
        s
    }

    pub fn set_theme(&self, dark: bool) {
        for h in [self.vbar, self.hbar] {
            unsafe {
                let _ = SetWindowTheme(h, if dark { w!("DarkMode_Explorer") } else { w!("Explorer") }, None);
                let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(h), None, true);
            }
        }
    }

    /// Bar thickness in pixels at the window's DPI (SM_CXVSCROLL).
    pub fn thickness(parent: HWND) -> i32 {
        unsafe { GetSystemMetricsForDpi(SM_CXVSCROLL, GetDpiForWindow(parent)) }
    }

    pub fn owns(&self, h: HWND) -> Option<bool> {
        if h == self.vbar {
            Some(true)
        } else if h == self.hbar {
            Some(false)
        } else {
            None
        }
    }

    /// Places and shows the bars. `area` is the list area below the header in parent client
    /// pixels; `v`/`h` say which bars the content needs. Positions are in pixels.
    pub fn layout(&mut self, area: RECT, v: Option<(i32, i32, i32)>, h: Option<(i32, i32, i32)>, visible: bool) {
        let t = Self::thickness(unsafe { GetParent(self.vbar).unwrap_or_default() });
        let show_v = visible && v.is_some();
        let show_h = visible && h.is_some();
        unsafe {
            if let Some((pos, page, max)) = v {
                let bottom = area.bottom - if show_h { t } else { 0 };
                let _ = SetWindowPos(self.vbar, Some(HWND_TOP), area.right - t, area.top, t, (bottom - area.top).max(0), SWP_NOACTIVATE);
                set_info(self.vbar, pos, page, max);
            }
            if let Some((pos, page, max)) = h {
                let right = area.right - if show_v { t } else { 0 };
                let _ = SetWindowPos(self.hbar, Some(HWND_TOP), area.left, area.bottom - t, (right - area.left).max(0), t, SWP_NOACTIVATE);
                set_info(self.hbar, pos, page, max);
            }
            if self.shown.0 != show_v {
                let _ = ShowWindow(self.vbar, if show_v { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
            if self.shown.1 != show_h {
                let _ = ShowWindow(self.hbar, if show_h { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
        }
        self.shown = (show_v, show_h);
    }

    pub fn shown(&self) -> (bool, bool) {
        self.shown
    }

    pub fn hide(&mut self) {
        unsafe {
            let _ = ShowWindow(self.vbar, SW_HIDE);
            let _ = ShowWindow(self.hbar, SW_HIDE);
        }
        self.shown = (false, false);
    }
}

fn set_info(h: HWND, pos: i32, page: i32, max: i32) {
    let si = SCROLLINFO {
        cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
        fMask: SIF_ALL,
        nMin: 0,
        nMax: max.max(0),
        nPage: page.max(0) as u32,
        nPos: pos,
        nTrackPos: 0,
    };
    unsafe {
        SetScrollInfo(h, SB_CTL, &si, true);
    }
}

impl Drop for ScrollBars {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.vbar);
            let _ = DestroyWindow(self.hbar);
        }
    }
}
