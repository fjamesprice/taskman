//! The list's scroll bars: Win32 SCROLLBAR controls, like the original's DirectUI
//! `CCVScrollBar`/`CCHScrollBar` (common-control scroll bars themed `DarkMode_Explorer` or
//! `Explorer`). On Windows 11 they rest as a 17 px track with a 2 px thumb line and widen on
//! hover (observed in the real app: #171717 track, #959595 thumb, always shown when the list
//! overflows). The XAML ScrollViewer under the list keeps doing the wheel, touch and keyboard
//! scrolling with its own bars hidden; the two are kept in step here. Each bar sits in its own
//! `CtrlNotifySink` under the list's `DirectUIHWND`, as DirectUI hosts them (`duihost`); the
//! sink passes the bar's scroll messages on to the top-level window.

use windows::core::w;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Controls::{SetScrollInfo, SetWindowTheme};
use windows::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct ScrollBars {
    pub vbar: HWND,
    pub hbar: HWND,
    /// Their `CtrlNotifySink` parents, which are moved, shown and hidden.
    sinks: (HWND, HWND),
    shown: (bool, bool),
    /// The shown bars' rectangles in parent client pixels.
    rects: Vec<RECT>,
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
    /// `parent` is the list's `DirectUIHWND`, inside the layered host.
    pub fn new(parent: HWND, dark: bool) -> Self {
        // observed: CtrlNotifySink style 0x46000000 (hidden until shown), the bar 0x5000000x
        let make = |style: i32| unsafe {
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("SCROLLBAR"), None, WS_CHILD | WINDOW_STYLE(style as u32), 0, 0, 0, 0, Some(parent), None, None, None).unwrap_or_default();
            (h, h)
        };
        let (vs, vbar) = make(SBS_VERT);
        let (hs, hbar) = make(SBS_HORZ);
        let s = ScrollBars { vbar, hbar, sinks: (vs, hs), shown: (false, false), rects: Vec::new() };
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
        let t = Self::thickness(self.vbar);
        let show_v = visible && v.is_some();
        let show_h = visible && h.is_some();
        self.rects.clear();
        unsafe {
            if let Some((pos, page, max)) = v {
                let bottom = area.bottom - if show_h { t } else { 0 };
                let r = RECT { left: area.right - t, top: area.top, right: area.right, bottom: bottom.max(area.top) };
                let _ = SetWindowPos(self.sinks.0, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
                set_info(self.vbar, pos, page, max);
                if show_v {
                    self.rects.push(r);
                }
            }
            if let Some((pos, page, max)) = h {
                let right = area.right - if show_v { t } else { 0 };
                let r = RECT { left: area.left, top: area.bottom - t, right: right.max(area.left), bottom: area.bottom };
                let _ = SetWindowPos(self.sinks.1, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
                set_info(self.hbar, pos, page, max);
                if show_h {
                    self.rects.push(r);
                }
            }
            if self.shown.0 != show_v {
                let _ = ShowWindow(self.sinks.0, if show_v { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
            if self.shown.1 != show_h {
                let _ = ShowWindow(self.sinks.1, if show_h { SW_SHOWNOACTIVATE } else { SW_HIDE });
            }
        }
        self.shown = (show_v, show_h);
    }

    /// The shown bars' rectangles in parent client pixels (vertical first).
    pub fn rects(&self) -> &[RECT] {
        &self.rects
    }

    pub fn shown(&self) -> (bool, bool) {
        self.shown
    }

    pub fn hide(&mut self) {
        unsafe {
            let _ = ShowWindow(self.sinks.0, SW_HIDE);
            let _ = ShowWindow(self.sinks.1, SW_HIDE);
        }
        self.shown = (false, false);
        self.rects.clear();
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
            let _ = DestroyWindow(self.sinks.0);
            let _ = DestroyWindow(self.sinks.1);
        }
    }
}
