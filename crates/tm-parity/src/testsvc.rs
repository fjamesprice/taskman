//! `tm-parity test-service`: a service that does nothing until it is told to stop, for checking
//! the Services page's Start, Stop and Restart against the real Task Manager without touching the
//! machine's own services. Register it with
//! `sc create TmParityTestSvc binPath= "<path>\tm-parity.exe test-service" start= demand` and
//! remove it with `sc delete TmParityTestSvc` afterwards.

use std::sync::atomic::{AtomicIsize, Ordering};
use windows::core::{w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, NO_ERROR};
use windows::Win32::System::Services::*;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE};

static STATUS: AtomicIsize = AtomicIsize::new(0);
static STOP: AtomicIsize = AtomicIsize::new(0);

fn report(state: SERVICE_STATUS_CURRENT_STATE) {
    let st = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP } else { 0 },
        dwWin32ExitCode: NO_ERROR.0,
        dwWaitHint: 2000,
        ..Default::default()
    };
    unsafe {
        let _ = SetServiceStatus(SERVICE_STATUS_HANDLE(STATUS.load(Ordering::SeqCst) as *mut _), &st);
    }
}

unsafe extern "system" fn handler(control: u32) {
    if control == SERVICE_CONTROL_STOP {
        report(SERVICE_STOP_PENDING);
        unsafe {
            let _ = SetEvent(HANDLE(STOP.load(Ordering::SeqCst) as *mut _));
        }
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    unsafe {
        let Ok(h) = RegisterServiceCtrlHandlerW(w!("TmParityTestSvc"), Some(handler)) else { return };
        STATUS.store(h.0 as isize, Ordering::SeqCst);
        let Ok(ev) = CreateEventW(None, true, false, None) else { return };
        STOP.store(ev.0 as isize, Ordering::SeqCst);
        report(SERVICE_RUNNING);
        WaitForSingleObject(ev, INFINITE);
        let _ = CloseHandle(ev);
        report(SERVICE_STOPPED);
    }
}

pub fn run() {
    let table = [
        SERVICE_TABLE_ENTRYW { lpServiceName: PWSTR(w!("TmParityTestSvc").as_ptr() as *mut _), lpServiceProc: Some(service_main) },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    if let Err(e) = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } {
        eprintln!("test-service: not started by the service manager ({e})");
    }
}
