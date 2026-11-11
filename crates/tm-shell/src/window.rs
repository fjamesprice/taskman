//! The top-level Win32 window: custom title bar (client area extended over the caption,
//! XAML-drawn caption buttons hit-tested as the frame's), dark-mode attributes, DPI-aware
//! default size, and the glass windows that pass title-bar input through to the frame.
//!
//! Observed in the original (`InitInstance` 0x1400c1fc8): class `TaskManagerWindow`, style
//! WS_OVERLAPPEDWINDOW, title string 32420, `DWMWA_CAPTION_COLOR = DWMWA_COLOR_NONE` in the
//! XAML UI, and in dark mode `SetWindowTheme(L"DarkMode_Explorer")` plus
//! `DWMWA_USE_IMMERSIVE_DARK_MODE = 1`. Default size (`PersistentSettings::SetDefaultSizes`
//! 0x1400b9610): 780 x 590 DIPs scaled by the DPI, at CW_USEDEFAULT. The original puts
//! "glass" child windows over the caption for hit-testing (`CreateGlassWindows`,
//! `FilterControlGlassWindow`), and so does the clone (`Glass`).

use std::cell::Cell;
use windows::core::{w, Result, PCSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow, GetSystemMetricsForDpi};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const CLASS_NAME: PCWSTR = w!("TaskmanWindow");

/// Title bar height in DIPs (observed: content starts at y = 52 at 100 %).
pub const TITLE_BAR_DIP: f32 = 52.0;

thread_local! {
    /// The Performance page's summary view: the window has the standard frame without a caption
    /// (`WdcMonitor::SnapMonitor` clears WS_DLGFRAME, WS_SYSMENU and the boxes), so the
    /// non-client area is Windows' own and the glass windows are hidden.
    static SNAP: Cell<bool> = const { Cell::new(false) };
    /// Filter box rectangle in parent client pixels; title-bar hits outside it are drag area.
    static FILTER_RECT: Cell<RECT> = const { Cell::new(RECT { left: 0, top: 0, right: 0, bottom: 0 }) };
    static MAIN: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    /// The filter glass window covers the box while the box doesn't have keyboard focus.
    static FILTER_GLASS_ON: Cell<bool> = const { Cell::new(true) };
    /// FilterControlGlassWindow state: the press point while the left button is down on the
    /// box, whether a drag started, and whether TrackMouseEvent is armed.
    static FILTER_PRESS: Cell<Option<POINT>> = const { Cell::new(None) };
    static FILTER_DRAGGING: Cell<bool> = const { Cell::new(false) };
    static FILTER_TRACKED: Cell<bool> = const { Cell::new(false) };
}

/// Posted to the main window by the filter glass window; WPARAM is a `FilterGlass` value.
pub const WM_APP_FILTER_GLASS: u32 = WM_APP + 4;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FilterGlass {
    /// The pointer is over the box: show its PointerOver state.
    Hover = 1,
    /// The pointer left the box.
    Leave = 2,
    /// The pointer rested on the box: show its tooltip.
    ShowToolTip = 3,
    /// The left button went down: hide the tooltip.
    HideToolTip = 4,
    /// Clicked without dragging: focus the box (the original injects Ctrl+F).
    Click = 5,
}

impl FilterGlass {
    pub fn from_wparam(w: usize) -> Option<Self> {
        [Self::Hover, Self::Leave, Self::ShowToolTip, Self::HideToolTip, Self::Click].into_iter().find(|v| *v as usize == w)
    }
}

/// Shows or hides the glass over the filter box. It is hidden while the box has focus, so the
/// caret, text selection and the clear button get the mouse.
pub fn set_filter_glass(on: bool) {
    FILTER_GLASS_ON.with(|c| c.set(on));
}

pub fn set_filter_rect(r: RECT) {
    FILTER_RECT.with(|c| c.set(r));
}

pub fn scale_for(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 {
        1.0
    } else {
        dpi as f32 / 96.0
    }
}

pub fn register_class(wndproc: WNDPROC) -> Result<()> {
    unsafe {
        let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
        let icon = app_icon(32);
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: wndproc,
            hInstance: hinst.into(),
            lpszClassName: CLASS_NAME,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            // Black, as the original's XAML UI uses (GetStockObject(BLACK_BRUSH)); with the frame
            // extended it is the "glass" color that lets Mica show.
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            hIcon: icon,
            hIconSm: app_icon(16),
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
    }
    Ok(())
}

/// The Task Manager icon, loaded from the system's Taskmgr.exe (its resources are not
/// redistributed; see PLAN.md "Microsoft's assets").
pub fn app_icon(size: i32) -> HICON {
    unsafe {
        let path: Vec<u16> = format!(r"{}\System32\Taskmgr.exe", std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into())).encode_utf16().collect();
        let mut icon = HICON::default();
        let n = PrivateExtractIconsW(
            &{
                let mut buf = [0u16; 260];
                for (i, c) in path.iter().take(259).enumerate() {
                    buf[i] = *c;
                }
                buf
            },
            0,
            size,
            size,
            Some(std::slice::from_mut(&mut icon)),
            None,
            0,
        );
        if n == 0 || icon.is_invalid() {
            LoadIconW(None, IDI_APPLICATION).unwrap_or_default()
        } else {
            icon
        }
    }
}

pub struct Placement {
    /// Saved window rectangle (FullPosition), screen coordinates.
    pub rect: Option<RECT>,
    pub topmost: bool,
}

pub fn create(p: &Placement, title: &str) -> Result<HWND> {
    unsafe {
        let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
        let (x, y, w, h) = match p.rect.filter(|r| on_screen(r)) {
            Some(r) => (r.left, r.top, r.right - r.left, r.bottom - r.top),
            None => {
                let dpi = GetDpiForSystem() as i32;
                (CW_USEDEFAULT, CW_USEDEFAULT, 780 * dpi / 96, 590 * dpi / 96)
            }
        };
        let ex = if p.topmost { WS_EX_TOPMOST } else { WINDOW_EX_STYLE(0) };
        let hwnd = CreateWindowExW(
            ex,
            CLASS_NAME,
            &windows::core::HSTRING::from(title),
            WS_OVERLAPPEDWINDOW,
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinst.into()),
            None,
        )?;
        MAIN.with(|c| c.set(hwnd));
        let none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &none as *const _ as *const _, 4);
        // No system backdrop: the original sets none and paints the solid base fill.
        let m = MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: 1, cyBottomHeight: 0 };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
        // Recompute the frame now that WM_NCCALCSIZE removes the caption.
        let _ = SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        Ok(hwnd)
    }
}

/// `EnsureWindowIsOnScreen`: a saved rectangle that no longer intersects a monitor is dropped.
fn on_screen(r: &RECT) -> bool {
    unsafe { !MonitorFromRect(r, MONITOR_DEFAULTTONULL).is_invalid() }
}

/// `SetPreferredAppModeForTaskManager` (0x14013a640): uxtheme ordinal 135 with the app theme
/// mapped System -> 0 (default), Light -> 3 (force light), Dark -> 2 (force dark). It decides
/// the colors of the system menu.
pub fn set_preferred_app_mode(app_theme_index: i32) {
    let mode: i32 = match app_theme_index {
        0 => 0,
        2 => 2,
        _ => 3,
    };
    unsafe {
        if let Some(f) = uxtheme_ordinal(135) {
            let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            f(mode);
        }
    }
}

/// The window menu on a right-click of the title bar or a caption button. The original lets
/// DefWindowProc open it, which works there because its caption is the system's; here the
/// caption is client area as far as DefWindowProc can tell, so the menu is opened directly,
/// with the items enabled the way DefWindowProc enables them.
pub fn show_system_menu(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let menu = GetSystemMenu(hwnd, false);
        if menu.is_invalid() {
            return;
        }
        let max = is_maximized(hwnd);
        let min = IsIconic(hwnd).as_bool();
        let state = |on: bool| if on { MF_ENABLED } else { MF_GRAYED };
        for (cmd, on) in [
            (SC_RESTORE, max || min),
            (SC_MOVE, !max && !min),
            (SC_SIZE, !max && !min),
            (SC_MINIMIZE, !min),
            (SC_MAXIMIZE, !max),
            (SC_CLOSE, true),
        ] {
            let _ = EnableMenuItem(menu, cmd, MF_BYCOMMAND | state(on));
        }
        let _ = SetMenuDefaultItem(menu, SC_CLOSE, 0);
        let cmd = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, None, hwnd, None);
        if cmd.0 != 0 {
            let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(cmd.0 as usize), LPARAM(0));
        }
    }
}

/// An unnamed uxtheme export by ordinal.
unsafe fn uxtheme_ordinal(n: usize) -> Option<unsafe extern "system" fn() -> isize> {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    unsafe {
        let ux = LoadLibraryExW(w!("uxtheme.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        GetProcAddress(ux, PCSTR(n as *const u8))
    }
}

/// Dark title bar and dark common controls, as `InitInstance` sets them in dark mode, plus the
/// window property 0xA91E that marks the window as allowed to use dark mode (the original
/// writes it directly; uxtheme ordinal 133, AllowDarkModeForWindow, writes the same property).
pub fn set_dark(hwnd: HWND, dark: bool) {
    unsafe {
        if let Some(f) = uxtheme_ordinal(133) {
            let f: unsafe extern "system" fn(HWND, i32) -> i32 = std::mem::transmute(f);
            f(hwnd, dark as i32);
        }
        let v: i32 = dark as i32;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &v as *const _ as *const _, 4);
        let _ = windows::Win32::UI::Controls::SetWindowTheme(hwnd, if dark { w!("DarkMode_Explorer") } else { PCWSTR::null() }, PCWSTR::null());
    }
}

fn frame_thickness(hwnd: HWND) -> i32 {
    unsafe {
        let dpi = GetDpiForWindow(hwnd);
        GetSystemMetricsForDpi(SM_CYSIZEFRAME, dpi) + GetSystemMetricsForDpi(SM_CXPADDEDBORDER, dpi)
    }
}

/// WM_GETMINMAXINFO (`TmWindowProc` 0x1400c2ab0): the minimum track size is 516 x 328 DIPs,
/// the width growing by 60 DIPs per 1.25 of text scale above 1.0, scaled by the window's DPI.
pub fn min_track_size(hwnd: HWND) -> (i32, i32) {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f64;
    let extra = ((text_scale_factor() - 1.0) / 1.25 * 60.0) as i32;
    (((516 + extra) as f64 * dpi / 96.0).round() as i32, (328.0 * dpi / 96.0).round() as i32)
}

/// Settings > Accessibility > Text size (HKCU\Software\Microsoft\Accessibility
/// TextScaleFactor, percent; absent means 100).
fn text_scale_factor() -> f64 {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let mut v: u32 = 0;
    let mut n = 4u32;
    let r = unsafe { RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Accessibility"), w!("TextScaleFactor"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut n)) };
    if r.is_ok() && v >= 100 {
        v as f64 / 100.0
    } else {
        1.0
    }
}

pub fn is_maximized(hwnd: HWND) -> bool {
    unsafe { IsZoomed(hwnd).as_bool() }
}

pub fn set_snap(on: bool) {
    SNAP.with(|c| c.set(on));
    // The frame's top band: DWM's caption colour (dark #202020) in the summary view, as the
    // original's shows; none (the XAML title bar paints it) otherwise.
    let hwnd = MAIN.with(|c| c.get());
    let color: u32 = if on { 0xFFFF_FFFF } else { 0xFFFF_FFFE };
    let m = MARGINS { cxLeftWidth: 0, cxRightWidth: 0, cyTopHeight: if on { 0 } else { 1 }, cyBottomHeight: 0 };
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &color as *const _ as *const _, 4);
        let _ = DwmExtendFrameIntoClientArea(hwnd, &m);
    }
}

pub fn snapped() -> bool {
    SNAP.with(|c| c.get())
}

/// WM_NCCALCSIZE: keep the standard left/right/bottom frame, remove the caption and top
/// border so the client area (and the island) reaches the top edge.
pub unsafe fn nc_calc_size(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if wp.0 == 0 || snapped() {
            return DefWindowProcW(hwnd, WM_NCCALCSIZE, wp, lp);
        }
        let params = &mut *(lp.0 as *mut NCCALCSIZE_PARAMS);
        let top = params.rgrc[0].top;
        let r = DefWindowProcW(hwnd, WM_NCCALCSIZE, wp, lp);
        params.rgrc[0].top = top;
        if is_maximized(hwnd) {
            params.rgrc[0].top += frame_thickness(hwnd);
        }
        r
    }
}

/// Caption buttons drawn in XAML (Shell.xaml `CaptionButtons`): 46 x 30 DIPs each at the
/// top right (observed glyph centres 45-46 px apart, ending 1-2 px from the frame edge).
pub const CAPTION_W_DIP: f32 = 46.0;
pub const CAPTION_H_DIP: f32 = 30.0;

/// HTMINBUTTON, HTMAXBUTTON or HTCLOSE for a point in client pixels.
pub fn caption_hit(hwnd: HWND, pt: POINT) -> Option<u32> {
    let s = scale_for(hwnd);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    if pt.y < 0 || (pt.y as f32) >= CAPTION_H_DIP * s {
        return None;
    }
    let from_right = (rc.right - pt.x) as f32 / (CAPTION_W_DIP * s);
    match from_right {
        f if (0.0..1.0).contains(&f) => Some(HTCLOSE),
        f if (1.0..2.0).contains(&f) => Some(HTMAXBUTTON),
        f if (2.0..3.0).contains(&f) => Some(HTMINBUTTON),
        _ => None,
    }
}

/// WM_NCHITTEST for the frame: the standard side borders, then the top resize band, the
/// caption buttons and the title bar.
pub unsafe fn nc_hit_test(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let dfl = DefWindowProcW(hwnd, WM_NCHITTEST, wp, lp);
        if dfl.0 as u32 != HTCLIENT || snapped() {
            return dfl;
        }
        let mut pt = POINT { x: (lp.0 & 0xffff) as i16 as i32, y: ((lp.0 >> 16) & 0xffff) as i16 as i32 };
        let _ = ScreenToClient(hwnd, &mut pt);
        let scale = scale_for(hwnd);
        let border = frame_thickness(hwnd);
        if !is_maximized(hwnd) && pt.y < border {
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            return LRESULT(if pt.x < border * 2 {
                HTTOPLEFT
            } else if pt.x > rc.right - border * 2 {
                HTTOPRIGHT
            } else {
                HTTOP
            } as isize);
        }
        if let Some(h) = caption_hit(hwnd, pt) {
            return LRESULT(h as isize);
        }
        if (pt.y as f32) < TITLE_BAR_DIP * scale {
            return LRESULT(HTCAPTION as isize);
        }
        LRESULT(HTCLIENT as isize)
    }
}

/// "Glass" windows over the title bar (the original's `CreateGlassWindows` and
/// `FilterControlGlassWindow`): invisible layered children above the island that answer
/// WM_NCHITTEST with the frame's codes and forward non-client mouse messages to the main
/// window, so the title bar drags, resizes, shows the system menu and drives the caption
/// buttons while the filter box underneath stays a normal XAML control. Three of them: left
/// of the filter box, right of it (including the caption buttons), and the top resize band
/// above it. (Subclassing the island's own windows instead breaks its UI Automation tree.)
/// A fourth window covers the filter box itself (`FilterControlGlassWindow`): hovering it
/// drives the box's hover state and tooltip, a click focuses the box and a drag of more than
/// 5 px moves the window.
pub struct Glass {
    windows: [HWND; 3],
    filter: HWND,
}

const GLASS_CLASS: PCWSTR = w!("TaskmanGlassWindow");
const FILTER_GLASS_CLASS: PCWSTR = w!("TaskmanFilterGlassWindow");

impl Glass {
    pub fn create(main: HWND) -> Result<Glass> {
        unsafe {
            let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            let wc = WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                style: CS_DBLCLKS,
                lpfnWndProc: Some(glass_proc),
                hInstance: hinst.into(),
                lpszClassName: GLASS_CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            RegisterClassExW(&wc);
            RegisterClassExW(&WNDCLASSEXW { lpfnWndProc: Some(filter_glass_proc), lpszClassName: FILTER_GLASS_CLASS, ..wc });
            let make = |class: PCWSTR| -> Result<HWND> {
                let h = CreateWindowExW(
                    WS_EX_LAYERED | WS_EX_NOREDIRECTIONBITMAP,
                    class,
                    PCWSTR::null(),
                    WS_CHILD | WS_VISIBLE,
                    0,
                    0,
                    0,
                    0,
                    Some(main),
                    None,
                    Some(hinst.into()),
                    None,
                )?;
                // A layered window takes part in hit-testing only once it has a layered
                // attribute; the original sets alpha 1 (`CreateGlassWindows` 0x1400c1e48).
                SetLayeredWindowAttributes(h, COLORREF(0), 1, LWA_ALPHA)?;
                Ok(h)
            };
            let windows = [make(GLASS_CLASS)?, make(GLASS_CLASS)?, make(GLASS_CLASS)?];
            Ok(Glass { windows, filter: make(FILTER_GLASS_CLASS)? })
        }
    }

    /// Positions the windows around the filter box (client pixels of the main window).
    pub fn layout(&self, main: HWND) {
        unsafe {
            if snapped() {
                for h in self.windows.iter().chain([&self.filter]) {
                    let _ = ShowWindow(*h, SW_HIDE);
                }
                return;
            }
            let mut rc = RECT::default();
            let _ = GetClientRect(main, &mut rc);
            let title = (TITLE_BAR_DIP * scale_for(main)).round() as i32;
            let fr = FILTER_RECT.with(|c| c.get());
            let (l, r) = if fr.right > fr.left { (fr.left, fr.right) } else { (rc.right / 2, rc.right / 2) };
            let border = if is_maximized(main) { 0 } else { frame_thickness(main) };
            let rects = [(0, 0, l, title), (r, 0, rc.right - r, title), (l, 0, r - l, border.min(fr.top.max(0)))];
            for (h, (x, y, w, hh)) in self.windows.iter().zip(rects) {
                let _ = SetWindowPos(*h, Some(HWND_TOP), x, y, w.max(0), hh.max(0), SWP_NOACTIVATE | SWP_SHOWWINDOW);
            }
            // Same vertical band as its neighbours (`WindowManager::ResizeWindow` 0x1401f2968).
            let top = border.min(fr.top.max(0));
            if FILTER_GLASS_ON.with(|c| c.get()) && fr.right > fr.left {
                let _ = SetWindowPos(self.filter, Some(HWND_TOP), fr.left, top, fr.right - fr.left, title - top, SWP_NOACTIVATE | SWP_SHOWWINDOW);
            } else {
                let _ = ShowWindow(self.filter, SW_HIDE);
            }
        }
    }
}

/// `FilterControlGlassWindow::TmFilterControlGlassWindowProc` (0x1401612b0).
unsafe extern "system" fn filter_glass_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_HOVER, TME_LEAVE, TME_NONCLIENT, TRACKMOUSEEVENT};
    unsafe {
        let main = MAIN.with(|c| c.get());
        let notify = |what: FilterGlass| {
            let _ = PostMessageW(Some(main), WM_APP_FILTER_GLASS, WPARAM(what as usize), LPARAM(0));
        };
        match msg {
            WM_NCHITTEST => LRESULT(HTCAPTION as isize),
            WM_NCMOUSEMOVE => {
                if !FILTER_TRACKED.with(|c| c.replace(true)) {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_HOVER | TME_LEAVE | TME_NONCLIENT,
                        hwndTrack: hwnd,
                        dwHoverTime: 0xFFFF_FFFF, // HOVER_DEFAULT
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    notify(FilterGlass::Hover);
                }
                if let Some(p0) = FILTER_PRESS.with(|c| c.get()) {
                    if !FILTER_DRAGGING.with(|c| c.get()) {
                        let mut p = POINT::default();
                        let _ = GetCursorPos(&mut p);
                        if (p.x - p0.x).abs() > 5 || (p.y - p0.y).abs() > 5 {
                            FILTER_DRAGGING.with(|c| c.set(true));
                            let _ = PostMessageW(Some(main), WM_SYSCOMMAND, WPARAM((SC_MOVE | HTCAPTION) as usize), LPARAM(0));
                            return LRESULT(0);
                        }
                    }
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK => {
                notify(FilterGlass::HideToolTip);
                FILTER_DRAGGING.with(|c| c.set(false));
                let mut p = POINT::default();
                let _ = GetCursorPos(&mut p);
                FILTER_PRESS.with(|c| c.set(Some(p)));
                LRESULT(0)
            }
            WM_NCLBUTTONUP => {
                if FILTER_DRAGGING.with(|c| c.get()) {
                    SendMessageW(main, msg, Some(wp), Some(lp));
                } else if FILTER_PRESS.with(|c| c.get()).is_some() {
                    notify(FilterGlass::Click);
                }
                FILTER_DRAGGING.with(|c| c.set(false));
                FILTER_PRESS.with(|c| c.set(None));
                LRESULT(0)
            }
            WM_NCMOUSEHOVER => {
                // Hover tracking ends here; the next move re-arms it, as in the original.
                FILTER_TRACKED.with(|c| c.set(false));
                notify(FilterGlass::ShowToolTip);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_NCMOUSELEAVE => {
                FILTER_TRACKED.with(|c| c.set(false));
                FILTER_PRESS.with(|c| c.set(None));
                FILTER_DRAGGING.with(|c| c.set(false));
                notify(FilterGlass::Leave);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            // Right-click on the box opens the title bar's system menu like the rest of the caption.
            WM_NCRBUTTONDOWN | WM_NCRBUTTONUP => SendMessageW(main, msg, Some(wp), Some(lp)),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

unsafe extern "system" fn glass_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let main = MAIN.with(|c| c.get());
        match msg {
            WM_NCHITTEST if !main.is_invalid() => {
                let r = nc_hit_test(main, wp, lp);
                // Inside the main window's client area the frame codes apply; anything else
                // the frame would call "client" is still title bar here.
                if r.0 as u32 == HTCLIENT {
                    LRESULT(HTCAPTION as isize)
                } else {
                    r
                }
            }
            WM_NCMOUSEMOVE => {
                let mut tme = windows::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<windows::Win32::UI::Input::KeyboardAndMouse::TRACKMOUSEEVENT>() as u32,
                    dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::TME_LEAVE | windows::Win32::UI::Input::KeyboardAndMouse::TME_NONCLIENT,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::TrackMouseEvent(&mut tme);
                SendMessageW(main, msg, Some(wp), Some(lp))
            }
            WM_NCMOUSELEAVE | WM_NCLBUTTONDOWN | WM_NCLBUTTONUP | WM_NCLBUTTONDBLCLK | WM_NCRBUTTONDOWN | WM_NCRBUTTONUP | WM_NCMBUTTONDOWN
            | WM_NCMBUTTONUP | WM_NCXBUTTONDOWN | WM_NCXBUTTONUP => SendMessageW(main, msg, Some(wp), Some(lp)),
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// The restored window rectangle when the window is neither minimized nor maximized.
pub fn normal_rect(hwnd: HWND) -> Option<RECT> {
    unsafe {
        if IsIconic(hwnd).as_bool() || IsZoomed(hwnd).as_bool() {
            return None;
        }
        let mut r = RECT::default();
        GetWindowRect(hwnd, &mut r).ok()?;
        Some(r)
    }
}
