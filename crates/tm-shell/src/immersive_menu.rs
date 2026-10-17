//! Popup menus drawn the way the original's statically linked
//! `ImmersiveContextMenuHelper` draws them (`ApplyOwnerDrawToMenu` 0x14006e818, measure
//! 0x14006edf0, draw 0x140287e68, text 0x14006dfbc, glyphs 0x140287ad8; `taskmgr-exe.md` 14):
//! every item becomes owner-drawn and is painted with the `DarkMode_ImmersiveStart::Menu`
//! visual-style class (part 27 items, part 15 separators, part 9 for the popup fill), with
//! Segoe Fluent Icons glyphs for the check mark (U+F78C), the radio bullet (U+E915) and the
//! submenu arrow (U+E974). Metrics in DIPs scaled by the monitor DPI: item height 16 + the
//! text height (13 counts as 12), width 93 + the text width, +2 on the first and last items,
//! separators 7 high, text from x 32, glyph box {8, 0, 24, 16}, arrow box 28 from the right.
//! The original owner-draws them in light as well (same item rectangles, observed); the
//! class follows the system's AppsUseLightTheme.

use std::cell::RefCell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::HiDpi::GetDpiForMonitor;
use windows::Win32::UI::HiDpi::MDT_EFFECTIVE_DPI;
use windows::Win32::UI::WindowsAndMessaging::*;

/// What the owner-draw handlers need per item; boxed so dwItemData can point at it.
struct ItemData {
    text: Vec<u16>,
    separator: bool,
    popup: bool,
    radio: bool,
    first: bool,
    last: bool,
    dpi: u32,
}

thread_local! {
    static ITEMS: RefCell<Vec<Box<ItemData>>> = const { RefCell::new(Vec::new()) };
}

thread_local! {
    static DARK: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// `GetCurrentThemeForOverrides` 0x140288b50: `DarkMode_ImmersiveStart::Menu` when
/// `ShouldUseDarkTheme` reads AppsUseLightTheme = 0, otherwise `ImmersiveStart::Menu` (the
/// callers pass no options, so never `LightMode_ImmersiveStart::Menu`).
pub fn set_dark(dark: bool) {
    DARK.with(|c| c.set(dark));
}

#[allow(non_snake_case)]
fn CLASS() -> PCWSTR {
    if DARK.with(|c| c.get()) { w!("DarkMode_ImmersiveStart::Menu") } else { w!("ImmersiveStart::Menu") }
}
const PART_POPUP: i32 = 9;
const PART_ITEM: i32 = 27;
const PART_SEPARATOR: i32 = 15;
const TMT_FONT: i32 = 210;
const TMT_FILLCOLOR: i32 = 3802;
const TMT_TEXTCOLOR: i32 = 3803;
const TMT_CONTENTMARGINS: i32 = 3602;

fn scale(v: i32, dpi: u32) -> i32 {
    unsafe { windows::Win32::System::WindowsProgramming::MulDiv(v, dpi as i32, 96) }
}

/// The DPI of the monitor under the cursor (`_GetDpiForMonitorFromPoint`).
fn cursor_dpi() -> u32 {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let m = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let (mut x, mut y) = (96u32, 96u32);
        if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() {
            x = 96;
        }
        x
    }
}

/// Makes every item of `m` (and its submenus) owner-drawn and gives the popups the theme's
/// fill color. Call `release` after TrackPopupMenu returns.
pub fn apply(m: HMENU) {
    let dpi = cursor_dpi();
    unsafe {
        let theme = OpenThemeData(None, CLASS());
        if !theme.is_invalid() {
            if let Ok(c) = GetThemeColor(theme, PART_POPUP, 0, THEME_PROPERTY_SYMBOL_ID(TMT_FILLCOLOR as u32)) {
                let mi = MENUINFO { cbSize: std::mem::size_of::<MENUINFO>() as u32, fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS, hbrBack: CreateSolidBrush(c), ..Default::default() };
                let _ = SetMenuInfo(m, &mi);
            }
            let _ = CloseThemeData(theme);
        }
    }
    apply_rec(m, dpi);
    // The original styles each menu window from an event hook as it appears (code at
    // 0x1402876eb: the `#32768` window whose MN_GETHMENU is the tracked menu):
    // DWMWA_BORDER_COLOR from the menu theme's part 10, property 3821, and
    // DWMWA_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUNDSMALL.
    unsafe {
        use windows::Win32::UI::Accessibility::SetWinEventHook;
        let h = SetWinEventHook(EVENT_SYSTEM_MENUPOPUPSTART, EVENT_SYSTEM_MENUPOPUPSTART, None, Some(popup_start), windows::Win32::System::Threading::GetCurrentProcessId(), windows::Win32::System::Threading::GetCurrentThreadId(), WINEVENT_OUTOFCONTEXT);
        HOOK.with(|c| c.set(h.0 as isize));
    }
}

thread_local! {
    static HOOK: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

unsafe extern "system" fn popup_start(_: windows::Win32::UI::Accessibility::HWINEVENTHOOK, _: u32, hwnd: HWND, _: i32, _: i32, _: u32, _: u32) {
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUNDSMALL};
    unsafe {
        let theme = OpenThemeData(Some(hwnd), CLASS());
        if !theme.is_invalid() {
            if let Ok(c) = GetThemeColor(theme, 10, 0, THEME_PROPERTY_SYMBOL_ID(3821)) {
                let _ = DwmSetWindowAttribute(hwnd, DWMWA_BORDER_COLOR, &c as *const _ as *const _, 4);
            }
            let _ = CloseThemeData(theme);
        }
        let pref = DWMWCP_ROUNDSMALL;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, &pref as *const _ as *const _, 4);
    }
}

fn apply_rec(m: HMENU, dpi: u32) {
    unsafe {
        let n = GetMenuItemCount(Some(m));
        for i in 0..n.max(0) as u32 {
            let mut buf = vec![0u16; 260];
            let mut mii = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_STRING | MIIM_SUBMENU | MIIM_ID,
                dwTypeData: windows::core::PWSTR(buf.as_mut_ptr()),
                cch: 259,
                ..Default::default()
            };
            if GetMenuItemInfoW(m, i, true, &mut mii).is_err() {
                continue;
            }
            let len = mii.cch as usize;
            let mut text: Vec<u16> = buf[..len.min(259)].to_vec();
            text.push(0);
            let data = Box::new(ItemData {
                text,
                separator: mii.fType.0 & MFT_SEPARATOR.0 != 0,
                popup: !mii.hSubMenu.is_invalid(),
                radio: mii.fType.0 & MFT_RADIOCHECK.0 != 0,
                first: i == 0,
                last: i + 1 == n as u32,
                dpi,
            });
            let ptr = &*data as *const ItemData as usize;
            ITEMS.with(|v| v.borrow_mut().push(data));
            let set = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_FTYPE | MIIM_DATA,
                fType: MENU_ITEM_TYPE(mii.fType.0 | MFT_OWNERDRAW.0),
                dwItemData: ptr,
                ..Default::default()
            };
            let _ = SetMenuItemInfoW(m, i, true, &set);
            if !mii.hSubMenu.is_invalid() {
                apply_rec(mii.hSubMenu, dpi);
            }
        }
    }
}

/// Frees the item data after the menu closed.
pub fn release() {
    ITEMS.with(|v| v.borrow_mut().clear());
    let h = HOOK.with(|c| c.replace(0));
    if h != 0 {
        unsafe {
            let _ = windows::Win32::UI::Accessibility::UnhookWinEvent(windows::Win32::UI::Accessibility::HWINEVENTHOOK(h as *mut _));
        }
    }
}

fn owned(item_data: usize) -> Option<&'static ItemData> {
    ITEMS.with(|v| v.borrow().iter().find(|d| &***d as *const ItemData as usize == item_data).map(|d| unsafe { &*(&**d as *const ItemData) }))
}

/// The menu font: the theme's part-27 font, at least as large as the system menu font.
fn font(theme: HTHEME, dpi: u32, bold: bool) -> HFONT {
    unsafe {
        let mut ncm = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let _ = windows::Win32::UI::HiDpi::SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, ncm.cbSize, Some(&mut ncm as *mut _ as *mut _), 0, dpi);
        let mut lf = LOGFONTW::default();
        if GetThemeFont(theme, None, PART_ITEM, 0, TMT_FONT, &mut lf).is_ok() {
            lf.lfHeight = scale(lf.lfHeight, dpi);
            if lf.lfHeight.abs() < ncm.lfMenuFont.lfHeight.abs() {
                lf.lfHeight = ncm.lfMenuFont.lfHeight;
            }
        } else {
            lf = ncm.lfMenuFont;
        }
        if bold {
            lf.lfWeight = 700;
        }
        CreateFontIndirectW(&lf)
    }
}

/// The system menu font (`NONCLIENTMETRICS::lfMenuFont`) at `dpi`.
fn menu_font(dpi: u32, bold: bool) -> HFONT {
    unsafe {
        let mut ncm = NONCLIENTMETRICSW { cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32, ..Default::default() };
        let _ = windows::Win32::UI::HiDpi::SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS.0, ncm.cbSize, Some(&mut ncm as *mut _ as *mut _), 0, dpi);
        let mut lf = ncm.lfMenuFont;
        if bold {
            lf.lfWeight = 700;
        }
        CreateFontIndirectW(&lf)
    }
}

/// WM_MEASUREITEM for an owner-drawn menu item; false when the item isn't ours.
pub fn measure(mis: &mut MEASUREITEMSTRUCT) -> bool {
    let Some(d) = owned(mis.itemData) else { return false };
    let dpi = d.dpi;
    unsafe {
        if d.separator {
            mis.itemHeight = scale(7, dpi) as u32;
            return true;
        }
        let theme = OpenThemeData(None, CLASS());
        let hdc = GetDC(None);
        let f = font(theme, dpi, false);
        let old = SelectObject(hdc, f.into());
        let tab = d.text.iter().position(|&c| c == 9 || c == 0).unwrap_or(d.text.len());
        // Measured with the DC's font (the original's DTTOPTS carry DTT_FONTPROP with an
        // undefined property, so the theme falls back to the selected menu font).
        let mut t: Vec<u16> = d.text[..tab].to_vec();
        let mut r = RECT::default();
        DrawTextW(hdc, &mut t, &mut r, DT_SINGLELINE | DT_CALCRECT);
        SelectObject(hdc, old);
        let _ = DeleteObject(f.into());
        ReleaseDC(None, hdc);
        let _ = CloseThemeData(theme);
        // Measured on the original at 100 %: 24 px items (26 first and last) in dark and light,
        // i.e. 16 + 8 where the text-extent term is 8; its `GetThemeTextExtentPPI` result
        // wasn't traced further, so the 8 is scaled with the DPI (inferred above 100 %).
        mis.itemWidth = (scale(93, dpi) + (r.right - r.left)) as u32;
        let mut h = scale(16, dpi) + scale(8, dpi);
        if d.first {
            h += scale(2, dpi);
        }
        if d.last {
            h += scale(2, dpi);
        }
        mis.itemHeight = h as u32;
    }
    true
}

/// WM_DRAWITEM for an owner-drawn menu item; false when the item isn't ours.
pub fn draw(dis: &DRAWITEMSTRUCT) -> bool {
    let Some(d) = owned(dis.itemData) else { return false };
    let dpi = d.dpi;
    unsafe {
        let theme = OpenThemeData(None, CLASS());
        if theme.is_invalid() {
            return true;
        }
        let hdc = dis.hDC;
        let mut rc = dis.rcItem;
        if d.first {
            rc.top += scale(2, dpi);
        }
        if d.last {
            rc.bottom -= scale(2, dpi);
        }
        let st = dis.itemState.0;
        let disabled = st & ODS_DISABLED.0 != 0;
        let hot = st & ODS_SELECTED.0 != 0 && d.text.first().is_some_and(|&c| c != 0);
        let state = match (disabled, hot) {
            (true, true) => 4,
            (true, false) => 3,
            (false, true) => 2,
            (false, false) => 1,
        };
        if d.separator {
            let mut r = dis.rcItem;
            r.top += (scale(7, dpi) as f32 / 2.0).floor() as i32;
            r.bottom -= 1;
            let _ = DrawThemeBackground(theme, hdc, PART_SEPARATOR, state, &r, None);
            let _ = ExcludeClipRect(hdc, dis.rcItem.left, dis.rcItem.top, dis.rcItem.right, dis.rcItem.bottom);
            let _ = CloseThemeData(theme);
            return true;
        }
        if let Ok(m) = GetThemeMargins(theme, Some(hdc), PART_ITEM, state, THEME_PROPERTY_SYMBOL_ID(TMT_CONTENTMARGINS as u32), None) {
            rc.left += scale(m.cxLeftWidth, dpi);
            rc.right -= scale(m.cxRightWidth, dpi);
        }
        let _ = DrawThemeBackground(theme, hdc, PART_ITEM, state, &rc, None);
        let h = rc.bottom - rc.top;
        // Text: from x 32 to 17 short of the right edge; bold for the default item.
        // observed: drawn with the 12 px system menu font (DTT_FONTPROP falls back to the DC's
        // font, which in WM_DRAWITEM is the menu's), though measured with the theme font
        let f = menu_font(dpi, st & ODS_DEFAULT.0 != 0);
        let old = SelectObject(hdc, f.into());
        let mut flags = DT_SINGLELINE | DT_VCENTER;
        if st & ODS_NOACCEL.0 != 0 {
            flags |= DT_HIDEPREFIX;
        }
        let tab = d.text.iter().position(|&c| c == 9 || c == 0).unwrap_or(d.text.len());
        let mut tr = RECT { left: rc.left + scale(32, dpi), top: rc.top, right: rc.right - scale(17, dpi), bottom: rc.bottom };
        // DrawThemeTextEx here would take the part's (larger) theme font; the original's text is
        // the DC's 12 px menu font in the part's text color.
        let color = GetThemeColor(theme, PART_ITEM, state, THEME_PROPERTY_SYMBOL_ID(TMT_TEXTCOLOR as u32)).unwrap_or(COLORREF(0xFFFFFF));
        let old_color = SetTextColor(hdc, color);
        let old_mode = SetBkMode(hdc, TRANSPARENT);
        let mut t: Vec<u16> = d.text[..tab].to_vec();
        DrawTextW(hdc, &mut t, &mut tr, flags);
        let end = d.text.iter().position(|&c| c == 0).unwrap_or(d.text.len());
        if tab + 1 < end {
            let accel = &d.text[tab + 1..end];
            let mut t: Vec<u16> = accel.to_vec();
            let mut er = RECT::default();
            DrawTextW(hdc, &mut t, &mut er, flags | DT_CALCRECT);
            let mut ar = tr;
            ar.left = ar.right - (er.right - er.left);
            let mut t: Vec<u16> = accel.to_vec();
            DrawTextW(hdc, &mut t, &mut ar, flags);
        }
        SetTextColor(hdc, old_color);
        SetBkMode(hdc, BACKGROUND_MODE(old_mode as u32));
        SelectObject(hdc, old);
        let _ = DeleteObject(f.into());
        // Check mark or radio bullet in the {8, 0, 24, 16} box, centred vertically.
        if st & ODS_CHECKED.0 != 0 {
            let g = scale(16, dpi);
            let top = rc.top + h / 2 - g / 2;
            let mut gr = RECT { left: rc.left + scale(8, dpi), top, right: rc.left + scale(24, dpi), bottom: top + scale(16, dpi) };
            glyph(theme, hdc, if d.radio { 0xE915 } else { 0xF78C }, if d.radio { -16 } else { -10 }, dpi, state, &mut gr, false);
        }
        if d.popup {
            let g = scale(16, dpi);
            let left = rc.right - scale(28, dpi);
            let top = rc.top + h / 2 - g / 2;
            let mut ar = RECT { left: left + scale(8, dpi), top, right: left + scale(24, dpi), bottom: top + scale(16, dpi) };
            glyph(theme, hdc, 0xE974, -10, dpi, state, &mut ar, true);
        }
        let _ = ExcludeClipRect(hdc, dis.rcItem.left, dis.rcItem.top, dis.rcItem.right, dis.rcItem.bottom);
        let _ = CloseThemeData(theme);
    }
    true
}

/// FUN_140287ad8: one Segoe Fluent Icons glyph, white or black against the popup fill (by its
/// luminance), or the item's hot/disabled-hot text color.
#[allow(clippy::too_many_arguments)]
fn glyph(theme: HTHEME, hdc: HDC, ch: u16, height: i32, dpi: u32, state: i32, r: &mut RECT, odd: bool) {
    unsafe {
        let mut h = scale(height, dpi);
        if odd && h & 1 == 0 {
            h -= 1;
        }
        let mut lf = LOGFONTW { lfHeight: h, lfWeight: 400, lfCharSet: FONT_CHARSET(1), lfQuality: FONT_QUALITY(5), ..Default::default() };
        for (i, c) in "Segoe Fluent Icons".encode_utf16().enumerate() {
            lf.lfFaceName[i] = c;
        }
        let f = CreateFontIndirectW(&lf);
        let mode = SetBkMode(hdc, TRANSPARENT);
        let fill = GetThemeColor(theme, PART_POPUP, 0, THEME_PROPERTY_SYMBOL_ID(TMT_FILLCOLOR as u32)).unwrap_or_default();
        let v = fill.0;
        let lum = ((v >> 8) & 0xff) * 5 + ((v >> 16) & 0xff) + (v & 0xff) * 2;
        let mut color = COLORREF(if lum < 0x401 { 0xFFFFFF } else { 0 });
        if state == 2 || state == 4 {
            if let Ok(c) = GetThemeColor(theme, PART_ITEM, state, THEME_PROPERTY_SYMBOL_ID(TMT_TEXTCOLOR as u32)) {
                color = c;
            }
        }
        let oldc = SetTextColor(hdc, color);
        let oldf = SelectObject(hdc, f.into());
        let mut t = [ch];
        let _ = DrawTextW(hdc, &mut t, r, DT_SINGLELINE | DT_VCENTER | DT_CENTER);
        SetTextColor(hdc, oldc);
        SetBkMode(hdc, BACKGROUND_MODE(mode as u32));
        SelectObject(hdc, oldf);
        let _ = DeleteObject(f.into());
    }
}
