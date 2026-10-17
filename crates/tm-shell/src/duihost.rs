//! The original's DirectUI host windows, by class name: `NativeHWNDHost` (the page content's
//! host, named "TaskManagerMain"), `DirectUIHWND` (the DirectUI root, whose automation provider
//! is the `TmWindow` element) and `CtrlNotifySink` (the parent DirectUI gives each hosted
//! common control: the Details SysListView32 and the list's scroll bars), observed with
//! `re\scripts\hwnd-tree.ps1`. Each class carries the window procedure of the window that uses
//! it in its extra bytes, so the clone's different hosts can share the original's class names.

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Accessibility::{CAccPropServices, IAccPropServices, PROPID_ACC_NAME};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const NATIVE_HWND_HOST: PCWSTR = w!("NativeHWNDHost");
pub const DIRECT_UI_HWND: PCWSTR = w!("DirectUIHWND");
pub const CTRL_NOTIFY_SINK: PCWSTR = w!("CtrlNotifySink");

thread_local! {
    static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

unsafe extern "system" fn dispatch(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let p = GetWindowLongPtrW(hwnd, WINDOW_LONG_PTR_INDEX(0));
        if p == 0 {
            return DefWindowProcW(hwnd, msg, wp, lp);
        }
        let f: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT = std::mem::transmute(p);
        f(hwnd, msg, wp, lp)
    }
}

/// Creates a window of one of the host classes with `proc` as its window procedure (messages
/// before the procedure is set, such as WM_NCCREATE, go to DefWindowProc).
pub fn create(
    class: PCWSTR,
    ex: WINDOW_EX_STYLE,
    style: WINDOW_STYLE,
    text: PCWSTR,
    parent: HWND,
    proc: unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT,
) -> windows::core::Result<HWND> {
    unsafe {
        let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
        if !REGISTERED.with(|c| c.get()) {
            for c in [NATIVE_HWND_HOST, DIRECT_UI_HWND, CTRL_NOTIFY_SINK] {
                let wc = WNDCLASSEXW {
                    cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(dispatch),
                    cbWndExtra: std::mem::size_of::<isize>() as i32,
                    hInstance: hinst.into(),
                    hCursor: LoadCursorW(None, IDC_ARROW)?,
                    lpszClassName: c,
                    ..Default::default()
                };
                RegisterClassExW(&wc);
            }
            REGISTERED.with(|c| c.set(true));
        }
        let h = CreateWindowExW(ex, class, text, style, 0, 0, 0, 0, Some(parent), None, Some(hinst.into()), None)?;
        SetWindowLongPtrW(h, WINDOW_LONG_PTR_INDEX(0), proc as usize as isize);
        Ok(h)
    }
}

/// Sets a window's accessible name through Dynamic Annotation, as the original does for its
/// content host (`WdcMonitor::Create` 0x140162a18: `IAccPropServices::SetHwndPropStr(host,
/// OBJID_CLIENT, CHILDID_SELF, Name_Property_GUID, string 32420)`); the window text stays
/// "TaskManagerMain".
pub fn set_acc_name(hwnd: HWND, name: &str) {
    unsafe {
        let Ok(svc) = windows::Win32::System::Com::CoCreateInstance::<_, IAccPropServices>(&CAccPropServices, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER) else {
            return;
        };
        let s = windows::core::HSTRING::from(name);
        // OBJID_CLIENT (-4), CHILDID_SELF (0)
        let _ = svc.SetHwndPropStr(hwnd, OBJID_CLIENT.0 as u32, 0, PROPID_ACC_NAME, &s);
    }
}

/// The host window procedure: transparent to the mouse where it has no child window.
pub unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// A `CtrlNotifySink` that passes its control's scroll messages on to the top-level window.
pub unsafe extern "system" fn scroll_sink_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_VSCROLL | WM_HSCROLL | WM_CTLCOLORSCROLLBAR => SendMessageW(GetAncestor(hwnd, GA_ROOT), msg, Some(wp), Some(lp)),
            WM_SIZE => {
                if let Ok(c) = GetWindow(hwnd, GW_CHILD) {
                    let _ = SetWindowPos(c, None, 0, 0, (lp.0 & 0xffff) as i32, ((lp.0 >> 16) & 0xffff) as i32, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
