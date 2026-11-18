//! Service commands of the Services page, as the original's (`taskmgr-exe.md` 16): Start and
//! Stop run on a worker thread (`WdcStartService` / `WdcStopService` queue
//! `QueueUserWorkItem` callbacks that open the service manager with `SC_MANAGER_CONNECT` and the
//! service with only `SERVICE_START` or `SERVICE_STOP`); Restart stops the service and then
//! tries to start it every 2 s, ten times at most (`WdcListView::RestartService`, timer 0x765D);
//! Open Services runs services.msc (`OpenServiceManager`). Errors go to an `endtask::Sink`
//! when one is given (the Services page's commands pass string ids 0x9173 and 0x9174, End
//! task's stops pass 0 and show nothing): E_FAIL is never shown, and a failed StartServiceW
//! isn't either (`WdcStartServiceCallback` 0x14017f420 tests the open's result there). Restart's
//! errors are logged.

use crate::log;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Services::*;

fn open(name: &str, access: u32) -> windows::core::Result<(SC_HANDLE, SC_HANDLE)> {
    unsafe {
        let scm = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT)?;
        match OpenServiceW(scm, &HSTRING::from(name), access) {
            Ok(h) => Ok((scm, h)),
            Err(e) => {
                let _ = CloseServiceHandle(scm);
                Err(e)
            }
        }
    }
}

fn close((scm, h): (SC_HANDLE, SC_HANDLE)) {
    unsafe {
        let _ = CloseServiceHandle(h);
        let _ = CloseServiceHandle(scm);
    }
}

/// Err(error, shown): `shown` is false for a failed StartServiceW (see the module comment).
fn start_now(name: &str) -> Result<(), (windows::core::Error, bool)> {
    let hs = open(name, SERVICE_START).map_err(|e| (e, true))?;
    let r = unsafe { StartServiceW(hs.1, None) };
    close(hs);
    r.map_err(|e| (e, false))
}

fn report(errors: &Option<crate::endtask::Sink>, e: &windows::core::Error) {
    if let Some(s) = errors {
        if e.code().0 != crate::endtask::E_FAIL {
            s(crate::endtask::Event::Error(e.code().0));
        }
    }
}

fn stop_now(name: &str) -> windows::core::Result<()> {
    let hs = open(name, SERVICE_STOP)?;
    let mut st = SERVICE_STATUS::default();
    let r = unsafe { ControlService(hs.1, SERVICE_CONTROL_STOP, &mut st) };
    close(hs);
    r
}

fn state(name: &str) -> Option<u32> {
    let hs = open(name, SERVICE_QUERY_STATUS).ok()?;
    let mut st = SERVICE_STATUS::default();
    let ok = unsafe { QueryServiceStatus(hs.1, &mut st) }.is_ok();
    close(hs);
    ok.then_some(st.dwCurrentState.0)
}

pub fn start(names: Vec<String>, errors: Option<crate::endtask::Sink>) {
    std::thread::spawn(move || {
        for n in names {
            if let Err((e, shown)) = start_now(&n) {
                log!("start service {n}: {e:?}");
                if shown {
                    report(&errors, &e);
                }
            }
        }
    });
}

pub fn stop(names: Vec<String>, errors: Option<crate::endtask::Sink>) {
    std::thread::spawn(move || {
        for n in names {
            if let Err(e) = stop_now(&n) {
                log!("stop service {n}: {e:?}");
                report(&errors, &e);
            }
        }
    });
}

pub fn restart(names: Vec<String>) {
    std::thread::spawn(move || {
        let mut pending: Vec<String> = names.into_iter().filter(|n| stop_now(n).map_err(|e| log!("restart: stop service {n}: {e:?}")).is_ok()).collect();
        for _ in 0..10 {
            if pending.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
            pending.retain(|n| {
                if state(n) != Some(SERVICE_STOPPED.0) {
                    return true;
                }
                if let Err((e, _)) = start_now(n) {
                    log!("restart: start service {n}: {e:?}");
                }
                false
            });
        }
    });
}

/// `OpenServiceManager`: "open" on %SystemRoot%\System32\services.msc with
/// SEE_MASK_DOENVSUBST | SEE_MASK_FLAG_NO_UI.
pub fn open_services(hwnd: HWND) {
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_DOENVSUBST, SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW};
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_DOENVSUBST | SEE_MASK_FLAG_NO_UI,
        hwnd,
        lpVerb: w!("open"),
        lpFile: w!(r"%SystemRoot%\System32\services.msc"),
        nShow: 1,
        ..Default::default()
    };
    if let Err(e) = unsafe { ShellExecuteExW(&mut info) } {
        log!("open services: {e:?}");
    }
}

/// `WdcListView::SearchOnline` on the Services page: when the name and the display name both
/// end in the same `_suffix` (a per-user service instance, "AarSvc_1f097d7" / "Agent
/// Activation Runtime_1f097d7"), the suffix is left out of both.
pub fn search_terms(name: &str, display: &str) -> (String, String) {
    if let (Some(a), Some(b)) = (name.rfind('_'), display.rfind('_')) {
        if name[a..] == display[b..] {
            return (name[..a].to_string(), display[..b].to_string());
        }
    }
    (name.to_string(), display.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn search_terms_strip_instance_suffix() {
        use super::search_terms as t;
        assert_eq!(t("AarSvc_1f097d7", "Agent Activation Runtime_1f097d7"), ("AarSvc".into(), "Agent Activation Runtime".into()));
        assert_eq!(t("BITS", "Background Intelligent Transfer Service"), ("BITS".into(), "Background Intelligent Transfer Service".into()));
        assert_eq!(t("a_b", "c_d"), ("a_b".into(), "c_d".into()));
    }
}
