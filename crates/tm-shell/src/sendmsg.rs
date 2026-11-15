//! The Users page's Send message dialog (`SendMessageToUser` 0x14017df88, dialog procedure
//! 0x14017dc60): a modeless Win32 dialog, Taskmgr.exe.mui RT_DIALOG 34850 ("Send Message",
//! MS Shell Dlg 8, 214 x 116 dialog units), centred on the main window. The title box starts as
//! "Message from <user> - <time>" (37220 with `GetUserNameExW(NameDisplay)`, else
//! NameSamCompatible, and the local time), both boxes take at most 260 characters, OK is enabled
//! while the message is not empty and sends with `WTSSendMessageW`; a failure shows 37221 with
//! the system's message in a message box captioned 32420.

use std::cell::Cell;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const ID_TITLE: i32 = 0x8824;
const ID_MESSAGE: i32 = 0x8826;

thread_local! {
    /// The open dialog, for `IsDialogMessageW` in the message loop.
    static DIALOG: Cell<isize> = const { Cell::new(0) };
}

/// The open Send message dialog, if any.
pub fn current() -> HWND {
    HWND(DIALOG.with(|d| d.get()) as *mut _)
}

/// DLGTEMPLATEEX of RT_DIALOG 34850, as dumped from Taskmgr.exe.mui: (class atom, text, id,
/// style, x, y, cx, cy) per control.
fn template() -> Vec<u16> {
    let items: [(u16, &str, u32, u32, [i16; 4]); 6] = [
        (0x82, "&Message title:", 0x8823, 0x5002_0000, [7, 7, 200, 8]),
        (0x81, "", 0x8824, 0x5081_0044, [7, 17, 200, 25]),
        (0x82, "Me&ssage:", 0x8825, 0x5002_0000, [7, 50, 200, 8]),
        (0x81, "", 0x8826, 0x5081_0044, [7, 60, 200, 25]),
        (0x80, "OK", 1, 0x5003_0001, [103, 95, 50, 14]),
        (0x80, "Cancel", 2, 0x5001_0000, [157, 95, 50, 14]),
    ];
    let mut t: Vec<u16> = Vec::with_capacity(512);
    let dw = |t: &mut Vec<u16>, v: u32| {
        t.push(v as u16);
        t.push((v >> 16) as u16);
    };
    let s = |t: &mut Vec<u16>, v: &str| {
        t.extend(v.encode_utf16());
        t.push(0);
    };
    t.push(1);
    t.push(0xFFFF);
    dw(&mut t, 0); // help id
    dw(&mut t, 0); // ex style
    dw(&mut t, 0x90c8_00c0); // WS_POPUP | WS_VISIBLE | WS_CAPTION | WS_SYSMENU | DS_SETFONT | DS_MODALFRAME
    t.push(items.len() as u16);
    for v in [50i16, 50, 214, 116] {
        t.push(v as u16);
    }
    t.push(0); // no menu
    t.push(0); // default class
    s(&mut t, "Send Message");
    t.push(8); // point size
    t.push(0); // weight
    t.push(0); // italic, charset
    s(&mut t, "MS Shell Dlg");
    for (class, text, id, style, r) in items {
        if t.len() % 2 == 1 {
            t.push(0); // DWORD alignment
        }
        dw(&mut t, 0);
        dw(&mut t, 0);
        dw(&mut t, style);
        for v in r {
            t.push(v as u16);
        }
        dw(&mut t, id);
        t.push(0xFFFF);
        t.push(class);
        s(&mut t, text);
        t.push(0); // no creation data
    }
    t
}

/// Opens the dialog for `session` (one at a time, like the original's modeless dialog).
pub fn show(parent: HWND, session: u32) {
    unsafe {
        let old = current();
        if !old.0.is_null() && IsWindow(Some(old)).as_bool() {
            let _ = DestroyWindow(old);
        }
        let t = template();
        let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None).map(|h| HINSTANCE(h.0)).unwrap_or_default();
        let Ok(dlg) = CreateDialogIndirectParamW(Some(hinst), t.as_ptr() as *const DLGTEMPLATE, Some(parent), Some(proc_), LPARAM(0)) else { return };
        DIALOG.with(|d| d.set(dlg.0 as isize));
        SetWindowLongPtrW(dlg, GWLP_USERDATA, session as isize);
        let (mut p, mut r) = (RECT::default(), RECT::default());
        let _ = GetWindowRect(GetParent(dlg).unwrap_or(parent), &mut p);
        let _ = GetWindowRect(dlg, &mut r);
        let _ = SetWindowPos(dlg, None, (r.left - r.right + p.left + p.right) / 2, (r.top - r.bottom + p.top + p.bottom) / 2, 0, 0, SWP_NOSIZE | SWP_NOZORDER);
        if let Ok(e) = GetDlgItem(Some(dlg), ID_MESSAGE) {
            SendMessageW(e, 0xC5, /* EM_LIMITTEXT */ Some(WPARAM(0x104)), None);
        }
        if let Ok(ok) = GetDlgItem(Some(dlg), 1) {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(ok, false);
        }
        let title = tm_res::fmt(tm_res::mui(37220), &[&user_name(), &time_now()]);
        let _ = SetDlgItemTextW(dlg, ID_TITLE, &windows::core::HSTRING::from(title));
        if let Ok(e) = GetDlgItem(Some(dlg), ID_TITLE) {
            SendMessageW(e, 0xC5, /* EM_LIMITTEXT */ Some(WPARAM(0x104)), None);
        }
    }
}

/// `GetUserNameExW(NameDisplay)`, else `NameSamCompatible`.
fn user_name() -> String {
    use windows::Win32::Security::Authentication::Identity::{GetUserNameExW, NameDisplay, NameSamCompatible};
    for f in [NameDisplay, NameSamCompatible] {
        let mut buf = [0u16; 261];
        let mut n = buf.len() as u32;
        if unsafe { GetUserNameExW(f, Some(PWSTR(buf.as_mut_ptr())), &mut n) } {
            return String::from_utf16_lossy(&buf[..n as usize]);
        }
    }
    String::new()
}

/// `TmGetTimeAsString` of the local time (the user's time format).
fn time_now() -> String {
    use windows::Win32::Globalization::GetTimeFormatEx;
    let mut buf = [0u16; 64];
    let n = unsafe { GetTimeFormatEx(PCWSTR::null(), Default::default(), None, PCWSTR::null(), Some(&mut buf)) };
    String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
}

fn text(dlg: HWND, id: i32) -> Vec<u16> {
    let mut buf = [0u16; 0x105];
    let n = unsafe { GetDlgItemTextW(dlg, id, &mut buf) } as usize;
    buf[..n].to_vec()
}

unsafe extern "system" fn proc_(dlg: HWND, msg: u32, wp: WPARAM, _lp: LPARAM) -> isize {
    unsafe {
        match msg {
            WM_COMMAND => {
                let id = (wp.0 & 0xFFFF) as i32;
                let code = (wp.0 >> 16) as u32;
                match id {
                    1 => {
                        let session = GetWindowLongPtrW(dlg, GWLP_USERDATA) as u32;
                        let (mut m, mut t) = (text(dlg, ID_MESSAGE), text(dlg, ID_TITLE));
                        let (tl, ml) = (t.len() as u32 * 2, m.len() as u32 * 2);
                        t.push(0);
                        m.push(0);
                        let mut resp = windows::Win32::UI::WindowsAndMessaging::MESSAGEBOX_RESULT(0);
                        use windows::Win32::System::RemoteDesktop::{WTSSendMessageW, WTS_CURRENT_SERVER_HANDLE};
                        let r = WTSSendMessageW(Some(WTS_CURRENT_SERVER_HANDLE), session, PCWSTR(t.as_ptr()), tl, PCWSTR(m.as_ptr()), ml, MB_OK, 0, &mut resp, false);
                        close(dlg);
                        if r.is_err() {
                            let err = GetLastError().0;
                            let mut s = tm_res::mui(37221).replace("%d", &session.to_string());
                            let mut sys = [0u16; 512];
                            let n = windows::Win32::System::Diagnostics::Debug::FormatMessageW(windows::Win32::System::Diagnostics::Debug::FORMAT_MESSAGE_FROM_SYSTEM, None, err, 0x400, PWSTR(sys.as_mut_ptr()), sys.len() as u32, None);
                            s.push_str(&String::from_utf16_lossy(&sys[..n as usize]));
                            MessageBoxW(None, &windows::core::HSTRING::from(s), &windows::core::HSTRING::from(tm_res::mui(32420)), MB_ICONERROR);
                        }
                        1
                    }
                    2 => {
                        close(dlg);
                        1
                    }
                    ID_MESSAGE if code == EN_CHANGE => {
                        let n = GetDlgItem(Some(dlg), ID_MESSAGE).map(|e| GetWindowTextLengthW(e)).unwrap_or(0);
                        if let Ok(ok) = GetDlgItem(Some(dlg), 1) {
                            let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(ok, n != 0);
                        }
                        0
                    }
                    _ => 0,
                }
            }
            WM_CLOSE => {
                close(dlg);
                1
            }
            _ => 0,
        }
    }
}

/// EndDialog on the modeless dialog (as the original calls it), then destroy it.
fn close(dlg: HWND) {
    DIALOG.with(|d| d.set(0));
    unsafe {
        let _ = DestroyWindow(dlg);
    }
}
