//! End task and Restart as the original's `TmEndTaskHandler` runs them (`taskmgr-exe.md`
//! section 6): a window row closes its window (`QueueKillWindow`), a process row ends the
//! process after trying its windows and stopping its services (`QueueKillProcess`,
//! `_EndTaskProcess`), a service row stops the service (`QueueKillService`). Each kill runs on a
//! worker thread at `THREAD_PRIORITY_ABOVE_NORMAL` (`_QueueKillItem`); its results reach the
//! window as `WM_APP_ENDTASK` (refresh now, or the error dialog of `TmShowErrorMessage`).
//!
//! Also here: the confirmation texts of `WdcConfirmProcessCommand` and the error texts of
//! `TmShowErrorMessage`, which the later Phase 6 commands share.

use crate::log;
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_TIMEOUT, FILETIME, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{GetCurrentThread, GetProcessTimes, OpenProcess, SetThreadPriority, TerminateProcess, PROCESS_ACCESS_RIGHTS, THREAD_PRIORITY_ABOVE_NORMAL};
use windows::Win32::UI::WindowsAndMessaging::{GetLastActivePopup, IsHungAppWindow, IsWindow, PostMessageW, SendMessageTimeoutW, SC_CLOSE, SMTO_ABORTIFHUNG, SMTO_BLOCK, WM_APP, WM_SYSCOMMAND};

/// Posted to the main window by the kill workers: WPARAM 0 refreshes now (`_TriggerRefresh`
/// posts 0x407 with WPARAM 1), WPARAM 1 shows the error dialog for the HRESULT in LPARAM.
pub const WM_APP_ENDTASK: u32 = WM_APP + 14;

pub const E_ACCESSDENIED: i32 = 0x8007_0005u32 as i32;
pub const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;
pub const E_FAIL: i32 = 0x8000_4005u32 as i32;

/// What a kill reports back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Refresh,
    Error(i32),
}

pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// A sink that posts to the main window.
pub fn window_sink(hwnd: HWND) -> Sink {
    let h = hwnd.0 as usize;
    Arc::new(move |e| unsafe {
        let (wp, lp) = match e {
            Event::Refresh => (0, 0),
            Event::Error(hr) => (1, hr as isize),
        };
        let _ = PostMessageW(Some(HWND(h as *mut _)), WM_APP_ENDTASK, WPARAM(wp), LPARAM(lp));
    })
}

/// `HRESULT_FROM_WIN32(GetLastError())`, E_FAIL when there is no error code.
pub(crate) fn last_hr() -> i32 {
    let e = unsafe { GetLastError() }.0;
    if e == 0 {
        E_FAIL
    } else if (e as i32) > 0 {
        ((e & 0xffff) | 0x8007_0000) as i32
    } else {
        e as i32
    }
}

pub(crate) struct Owned(pub(crate) HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// `WdcSafeOpenProcess` 0x14002d990: PIDs 0, 1 and 4 are E_INVALIDARG (feature 59416109 off;
/// with it on 0xFFFFFFFE as well), the access always includes
/// PROCESS_QUERY_LIMITED_INFORMATION, and a process whose creation time differs from the one
/// the row was made for (a reused PID) is E_FAIL.
pub(crate) fn safe_open_process(access: u32, pid: u32, create_time: i64) -> Result<Owned, i32> {
    if pid == 1 || pid == 0xFFFF_FFFE || pid & !4 == 0 {
        return Err(E_INVALIDARG);
    }
    let h = unsafe { OpenProcess(PROCESS_ACCESS_RIGHTS(access | 0x1000), false, pid) }.map_err(|_| last_hr())?;
    let h = Owned(h);
    let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe { GetProcessTimes(h.0, &mut c, &mut e, &mut k, &mut u) }.map_err(|_| last_hr())?;
    let created = ((c.dwHighDateTime as u64) << 32 | c.dwLowDateTime as u64) as i64;
    if created != create_time {
        return Err(E_FAIL);
    }
    Ok(h)
}

/// A window to close (`TM_ENDTASK_WINDOW_INFO`, `_CreateKillWindow` 0x1401b0578).
#[derive(Clone, Debug)]
pub struct KillWindow {
    pub hwnd: usize,
    /// +0x2E: the owning process's WAI+0x4C0 byte; when set, a window that does not close is
    /// not reported as hung.
    pub no_report: bool,
    /// +0x2D: refresh after the window closed (a window row's own End task).
    pub refresh: bool,
}

/// A process to end (`TM_ENDTASK_APPLICATION_INFO`, `_CreateKillProcess` 0x1400c09ac).
#[derive(Clone, Debug)]
pub struct KillProcess {
    pub pid: u32,
    pub create_time: i64,
    /// The app's windows, closed first (none for immersive apps and brokers).
    pub windows: Vec<KillWindow>,
    /// The services listed under the process, stopped before it ends.
    pub services: Vec<String>,
    /// +0x23A: Restart (exit code 0, Explorer relaunched when Winlogon won't restart it).
    pub restart: bool,
}

/// `ReportHang(hwnd, 0x83F)` from faultrep.dll (delay-loaded by the original).
fn report_hang(hwnd: HWND) {
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    type ReportHang = unsafe extern "system" fn(HWND, u32) -> i32;
    unsafe {
        let Ok(m) = LoadLibraryExW(w!("faultrep.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) else { return };
        if let Some(f) = GetProcAddress(m, windows::core::s!("ReportHang")) {
            let f: ReportHang = std::mem::transmute(f);
            let st = f(hwnd, 0x83F);
            log!("ReportHang({:#x}): {st:#x}", hwnd.0 as usize);
        }
    }
}

/// `_EndTaskWindow` 0x1401b0720: asks the window to close (WM_SYSCOMMAND SC_CLOSE, 250 ms) and
/// waits up to 250 ms more for it to go. True when the window closed.
pub fn end_task_window(w: &KillWindow, sink: &Sink) -> bool {
    let h = HWND(w.hwnd as *mut _);
    let closed = unsafe {
        if IsHungAppWindow(h).as_bool() {
            false
        } else {
            let popup = GetLastActivePopup(h);
            let mut r = 0usize;
            let sent = SendMessageTimeoutW(h, WM_SYSCOMMAND, WPARAM(SC_CLOSE as usize), LPARAM(0), SMTO_BLOCK | SMTO_ABORTIFHUNG, 250, Some(&mut r));
            // the window is still there and shows no new popup: report it as hung (status 2);
            // with a new popup (a "save changes?" box) the original sets status 6 instead
            let not_closed = |popup: HWND| {
                if GetLastActivePopup(h) == popup && !w.no_report {
                    report_hang(h);
                }
            };
            if sent.0 == 0 {
                if GetLastError() == ERROR_TIMEOUT {
                    not_closed(popup);
                    false
                } else {
                    !IsWindow(Some(h)).as_bool()
                }
            } else {
                std::thread::sleep(Duration::from_millis(25));
                if !IsWindow(Some(h)).as_bool() {
                    true
                } else {
                    std::thread::sleep(Duration::from_millis(225));
                    if !IsWindow(Some(h)).as_bool() {
                        true
                    } else {
                        not_closed(popup);
                        false
                    }
                }
            }
        }
    };
    if closed && w.refresh {
        sink(Event::Refresh);
    }
    closed
}

/// `RunTimeSettings::IsExplorerAutoRestartDisabled` 0x1401410c8: HKLM Winlogon AutoRestartShell
/// is 0, or can't be read.
fn explorer_auto_restart_disabled() -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_DWORD};
    let mut v = 0u32;
    let mut n = 4u32;
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon"), w!("AutoRestartShell"), RRF_RT_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut n)) };
    r.is_err() || v == 0
}

/// `TmRunAsInteractiveUser` 0x14015a500: wdc.dll's `WdcRunTaskAsInteractiveUser(path, args,
/// flags)`.
pub fn run_as_interactive_user(path: &str, args: Option<&str>, flags: u32) -> i32 {
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
    type Run = unsafe extern "system" fn(PCWSTR, PCWSTR, u32) -> i32;
    unsafe {
        let m = match LoadLibraryExW(w!("wdc.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) {
            Ok(m) => m,
            Err(e) => return e.code().0,
        };
        let hr = match GetProcAddress(m, windows::core::s!("WdcRunTaskAsInteractiveUser")) {
            Some(f) => {
                let f: Run = std::mem::transmute(f);
                let p: Vec<u16> = path.encode_utf16().chain([0]).collect();
                let a: Option<Vec<u16>> = args.map(|a| a.encode_utf16().chain([0]).collect());
                f(PCWSTR(p.as_ptr()), a.as_ref().map(|a| PCWSTR(a.as_ptr())).unwrap_or(PCWSTR::null()), flags)
            }
            None => last_hr(),
        };
        let _ = FreeLibrary(m);
        hr
    }
}

/// `_EndTaskProcess` 0x1400e7508. Returns the HRESULT; errors other than access denied on
/// TerminateProcess go to the sink. `relaunch_shell` lets tests leave out Restart's Explorer
/// relaunch.
pub fn end_task_process(k: &KillProcess, sink: &Sink, relaunch_shell: bool) -> i32 {
    let t0 = Instant::now();
    let h = match safe_open_process(0x1011, k.pid, k.create_time) {
        Ok(h) => h,
        Err(hr) => {
            log!("end task {}: open failed {hr:#x}", k.pid);
            sink(Event::Error(hr));
            return hr;
        }
    };
    // stops at the first window that did not close, and after 2 s of windows
    for w in &k.windows {
        if !end_task_window(w, sink) {
            break;
        }
        if t0.elapsed() > Duration::from_secs(2) {
            break;
        }
    }
    // `_EndTaskService`: WdcStopService queues the stop (no error dialog: its string id is 0)
    for s in &k.services {
        crate::svcctl::stop(vec![s.clone()], None);
    }
    let ok = unsafe { TerminateProcess(h.0, if k.restart { 0 } else { 1 }) }.is_ok();
    let hr = if ok { 0 } else { last_hr() };
    let show = hr < 0 && hr != E_ACCESSDENIED;
    if hr < 0 && !k.restart {
        // `_InitiateCloseProcessHandles` closes the process's handles through
        // SystemHandleInformation (`CloseProcessHandles` 0x14007efdc); not copied (Still differs)
        log!("end task {}: TerminateProcess failed {hr:#x}", k.pid);
    }
    if k.restart && relaunch_shell && explorer_auto_restart_disabled() {
        use windows::Win32::Foundation::WAIT_TIMEOUT;
        use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
        use windows::Win32::System::Threading::WaitForSingleObject;
        if unsafe { WaitForSingleObject(h.0, 100) } != WAIT_TIMEOUT && unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.0 == 0 {
            let r = run_as_interactive_user("%windir%\\explorer.exe", None, 9);
            log!("restart: explorer relaunched {r:#x}");
            unsafe { CoUninitialize() };
        }
    }
    if hr >= 0 {
        sink(Event::Refresh);
    }
    drop(h);
    if show {
        sink(Event::Error(hr));
    }
    hr
}

/// Runs `f` on a worker thread at THREAD_PRIORITY_ABOVE_NORMAL (`_QueueKillItem` 0x1400b4fa0,
/// queued with `QueueUserWorkItem(.., WT_EXECUTELONGFUNCTION)`).
fn queue(f: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        }
        f();
    });
}

/// `QueueKillProcess` 0x1401afa18.
pub fn queue_kill_process(k: KillProcess, sink: Sink) {
    queue(move || {
        end_task_process(&k, &sink, true);
    });
}

/// `QueueKillWindow` 0x1401b0180.
pub fn queue_kill_window(w: KillWindow, sink: Sink) {
    queue(move || {
        end_task_window(&w, &sink);
    });
}

/// `QueueKillService` 0x1401affb4: stops the service (`WdcStopService`, no error dialog) and
/// refreshes once the stop is queued.
pub fn queue_kill_service(name: String, sink: Sink) {
    queue(move || {
        crate::svcctl::stop(vec![name], None);
        sink(Event::Refresh);
    });
}

/// `IS_FAKE_PID` 0x140166bc8 with feature 59416109 off: PID 1 (System interrupts).
pub fn is_fake_pid(pid: u32) -> bool {
    pid == 1
}

/// `WdcGetProcessCritical` 0x140194ac0: ProcessBreakOnTermination, read through
/// PROCESS_QUERY_INFORMATION; false when the process can't be opened (the Details list ignores
/// the error).
pub fn process_critical(pid: u32, create_time: i64) -> bool {
    if is_fake_pid(pid) {
        return false;
    }
    let Ok(h) = safe_open_process(0x400, pid, create_time) else { return false };
    let mut v = 0u32;
    let st = unsafe { tm_sys::nt::NtQueryInformationProcess(h.0 .0, tm_sys::nt::process_class::PROCESS_BREAK_ON_TERMINATION, &mut v as *mut u32 as *mut _, 4, std::ptr::null_mut()) };
    st >= 0 && v as u8 != 0
}

/// `WdcProcessMonitor::OnProcessCommand(pid, 0x76C0)` 0x1401922ec, the Details list's End
/// process: synchronous, `WdcSafeOpenProcess(PROCESS_TERMINATE)` with the create time the
/// monitor has, `TerminateProcess` with exit code 1, no windows or services first. A fake PID
/// does nothing; `create_time` None is a process the monitor doesn't have (E_FAIL, inferred).
pub fn end_process_now(pid: u32, create_time: Option<i64>) -> i32 {
    if is_fake_pid(pid) {
        return 0;
    }
    let Some(ct) = create_time else { return E_FAIL };
    let h = match safe_open_process(1, pid, ct) {
        Ok(h) => h,
        Err(hr) => return hr,
    };
    if unsafe { TerminateProcess(h.0, 1) }.is_ok() {
        0
    } else {
        last_hr()
    }
}

/// `WdcQueryProcessInformation`: (PID, parent PID, create time) of every process now.
pub fn process_list() -> Vec<(u32, u32, i64)> {
    let mut b = tm_sys::spi::ProcessBuffer::new();
    if b.query().is_err() {
        return Vec::new();
    }
    b.iter().map(|e| (e.pid(), e.parent_pid(), e.spi.create_time)).collect()
}

/// `WdcListView::KillProcessTree` 0x140169454: every process whose parent is `pid` and that was
/// created after it, depth first, then `pid` itself; the first error stops the walk.
pub fn kill_tree(pid: u32, create_time: i64, procs: &[(u32, u32, i64)], kill: &mut dyn FnMut(u32) -> i32) -> i32 {
    for &(p, parent, ct) in procs {
        if parent == pid && p != pid && create_time < ct {
            let hr = kill_tree(p, ct, procs, kill);
            if hr < 0 {
                return hr;
            }
        }
    }
    kill(pid)
}

/// The texts of `WdcConfirmProcessCommand` 0x14016d104 (rejuvenated view): title, description
/// and the primary button for End process (30400) or End process tree (30401) on `count` rows,
/// `critical` for a system process; for Set priority (30488-30493) 32447 with the name, 32448
/// and 32449 whatever the count and critical state, and for a priority change that turns
/// Efficiency mode off (0x76C8) the same with 32452 as the description. None for commands that
/// ask nothing and for no rows (the original returns "cancelled" then).
pub fn confirm_text(cmd: u32, count: usize, critical: bool, name: &str) -> Option<(String, String, String)> {
    let m = tm_res::mui;
    let with_name = |id: u32| m(id).replacen("%s", name, 1);
    if count == 0 {
        return None;
    }
    match cmd {
        30400 | 30401 if critical => Some((with_name(32443), m(32444).into(), m(32445).into())),
        30400 if count == 1 => Some((with_name(32421), m(32422).into(), m(32423).into())),
        30400 => Some((m(32427).into(), m(32428).into(), m(32423).into())),
        30401 if count == 1 => Some((with_name(32424), m(32425).into(), m(32426).into())),
        30401 => Some((m(32429).into(), m(32430).into(), m(32426).into())),
        30488..=30493 => Some((with_name(32447), m(32448).into(), m(32449).into())),
        crate::priority::CONFIRM_ECO_OFF => Some((with_name(32447), m(32452).into(), m(32449).into())),
        _ => None,
    }
}

/// The texts of `TmShowErrorMessage` 0x14016c8f4 (its string id argument is not used): access
/// denied without administrator rights is "Access denied." with 37244 (37296 when
/// Administrator Protection is on); anything else is "The operation could not be completed."
/// with 37226 for E_INVALIDARG or the system's message. None when the system has no message
/// (the original shows nothing then). The body goes through `dialog_body`.
pub fn error_text(hr: i32, admin: bool, shadow_admin: bool) -> Option<(String, String)> {
    let m = tm_res::mui;
    if hr == E_ACCESSDENIED && !admin {
        return Some((m(37245).into(), dialog_body(m(if shadow_admin { 37296 } else { 37244 }).into())));
    }
    if hr == E_INVALIDARG {
        return Some((m(37225).into(), dialog_body(m(37226).into())));
    }
    system_message(hr).map(|b| (m(37225).into(), dialog_body(b)))
}

/// `ErrorDialog::LoadErrorMsg`'s coroutine 0x1401ebac0: a body of two or more characters ending
/// in '\n' loses its last two, so a system message's "\r\n" doesn't show as an empty line.
fn dialog_body(mut s: String) -> String {
    if s.encode_utf16().count() > 1 && s.ends_with('\n') {
        s.pop();
        s.pop();
    }
    s
}

/// `FormatMessageW(FORMAT_MESSAGE_FROM_SYSTEM, hr, LANG_USER_DEFAULT)` into 260 characters.
fn system_message(hr: i32) -> Option<String> {
    use windows::Win32::System::Diagnostics::Debug::{FormatMessageW, FORMAT_MESSAGE_FROM_SYSTEM};
    let mut buf = [0u16; 260];
    let n = unsafe { FormatMessageW(FORMAT_MESSAGE_FROM_SYSTEM, None, hr as u32, 0x400, windows::core::PWSTR(buf.as_mut_ptr()), buf.len() as u32, None) };
    (n != 0).then(|| String::from_utf16_lossy(&buf[..n as usize]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use std::sync::Mutex;

    fn collect() -> (Sink, Arc<Mutex<Vec<Event>>>) {
        let ev = Arc::new(Mutex::new(Vec::new()));
        let e2 = ev.clone();
        (Arc::new(move |e| e2.lock().unwrap().push(e)), ev)
    }

    fn create_time(child: &std::process::Child) -> i64 {
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetProcessTimes(HANDLE(child.as_raw_handle()), &mut c, &mut e, &mut k, &mut u) }.unwrap();
        ((c.dwHighDateTime as u64) << 32 | c.dwLowDateTime as u64) as i64
    }

    fn spawn_ping() -> std::process::Child {
        std::process::Command::new("ping")
            .args(["-n", "60", "127.0.0.1"])
            .stdout(std::process::Stdio::null())
            .spawn()
            .expect("spawn ping")
    }

    #[test]
    fn ends_a_spawned_process_with_exit_code_1() {
        let mut child = spawn_ping();
        let k = KillProcess { pid: child.id(), create_time: create_time(&child), windows: Vec::new(), services: Vec::new(), restart: false };
        let (sink, ev) = collect();
        assert_eq!(end_task_process(&k, &sink, false), 0);
        let st = child.wait().unwrap();
        assert_eq!(st.code(), Some(1));
        assert_eq!(*ev.lock().unwrap(), vec![Event::Refresh]);
    }

    #[test]
    fn restart_ends_with_exit_code_0() {
        let mut child = spawn_ping();
        let k = KillProcess { pid: child.id(), create_time: create_time(&child), windows: Vec::new(), services: Vec::new(), restart: true };
        let (sink, _) = collect();
        assert_eq!(end_task_process(&k, &sink, false), 0);
        assert_eq!(child.wait().unwrap().code(), Some(0));
    }

    #[test]
    fn reused_pid_is_not_ended() {
        let mut child = spawn_ping();
        let k = KillProcess { pid: child.id(), create_time: create_time(&child) + 1, windows: Vec::new(), services: Vec::new(), restart: false };
        let (sink, ev) = collect();
        assert_eq!(end_task_process(&k, &sink, false), E_FAIL);
        assert_eq!(*ev.lock().unwrap(), vec![Event::Error(E_FAIL)]);
        assert!(child.try_wait().unwrap().is_none(), "the process must still run");
        child.kill().unwrap();
        let _ = child.wait();
    }

    #[test]
    fn system_pids_are_invalid() {
        let (sink, ev) = collect();
        for pid in [0, 4] {
            let k = KillProcess { pid, create_time: 0, windows: Vec::new(), services: Vec::new(), restart: false };
            assert_eq!(end_task_process(&k, &sink, false), E_INVALIDARG);
        }
        assert_eq!(*ev.lock().unwrap(), vec![Event::Error(E_INVALIDARG); 2]);
    }

    #[test]
    fn closes_a_window_through_sc_close() {
        use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE, WINDOW_EX_STYLE, WS_OVERLAPPED};
        // a window of this process on its own thread with a message loop, closed the way a
        // window row's End task closes an app's window
        let (tx, rx) = std::sync::mpsc::channel();
        let t = std::thread::spawn(move || unsafe {
            let h = CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!("tm end task test"), WS_OVERLAPPED, 0, 0, 100, 100, None, None, None, None).unwrap();
            tx.send(h.0 as usize).unwrap();
            let start = Instant::now();
            let mut msg = MSG::default();
            while IsWindow(Some(h)).as_bool() && start.elapsed() < Duration::from_secs(5) {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });
        let hwnd = rx.recv().unwrap();
        let (sink, ev) = collect();
        assert!(end_task_window(&KillWindow { hwnd, no_report: true, refresh: true }, &sink));
        assert_eq!(*ev.lock().unwrap(), vec![Event::Refresh]);
        t.join().unwrap();
    }

    #[test]
    fn tree_order_children_first() {
        // 10 -> 11 -> 13, 10 -> 12; 14 claims parent 10 but is older (a reused PID); 10 is its
        // own parent's child too
        let procs = [(10, 2, 100), (11, 10, 110), (12, 10, 120), (13, 11, 130), (14, 10, 50), (10, 10, 100)];
        let mut order = Vec::new();
        assert_eq!(kill_tree(10, 100, &procs, &mut |p| { order.push(p); 0 }), 0);
        assert_eq!(order, vec![13, 11, 12, 10]);
        let mut order = Vec::new();
        assert_eq!(kill_tree(10, 100, &procs, &mut |p| { order.push(p); if p == 11 { E_ACCESSDENIED } else { 0 } }), E_ACCESSDENIED);
        assert_eq!(order, vec![13, 11]);
    }

    #[test]
    fn ends_a_spawned_process_tree() {
        let mut child = std::process::Command::new("cmd").args(["/c", "ping -n 60 127.0.0.1 >nul"]).spawn().expect("spawn cmd");
        let root = child.id();
        let start = Instant::now();
        let procs = loop {
            let procs = process_list();
            if procs.iter().any(|p| p.1 == root) || start.elapsed() > Duration::from_secs(5) {
                break procs;
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let kids: Vec<(u32, i64)> = procs.iter().filter(|p| p.1 == root).map(|p| (p.0, p.2)).collect();
        assert!(!kids.is_empty(), "cmd started no child");
        let ct = |pid: u32| procs.iter().find(|p| p.0 == pid).map(|p| p.2);
        let mut ended = Vec::new();
        let hr = kill_tree(root, ct(root).unwrap(), &procs, &mut |pid| {
            ended.push(pid);
            end_process_now(pid, ct(pid))
        });
        assert_eq!(hr, 0);
        assert_eq!(ended.last(), Some(&root));
        assert_eq!(child.wait().unwrap().code(), Some(1));
        for (pid, _) in kids {
            assert!(ended.contains(&pid));
            assert!(!process_list().iter().any(|p| p.0 == pid && p.1 == root), "child {pid} still runs");
        }
    }

    #[test]
    fn end_process_now_rules() {
        assert_eq!(end_process_now(1, None), 0);
        assert_eq!(end_process_now(4, Some(0)), E_INVALIDARG);
        assert_eq!(end_process_now(12345, None), E_FAIL);
        let me = std::process::id();
        let ct = process_list().into_iter().find(|p| p.0 == me).unwrap().2;
        assert!(!process_critical(me, ct));
    }

    #[test]
    fn error_texts() {
        let (t, b) = error_text(E_ACCESSDENIED, false, false).unwrap();
        assert_eq!(t, "Access denied.");
        assert!(b.starts_with("You need administrator privileges"));
        assert!(error_text(E_ACCESSDENIED, false, true).unwrap().1.contains("'Run as administrator'"));
        let (t, b) = error_text(E_ACCESSDENIED, true, false).unwrap();
        assert_eq!(t, "The operation could not be completed.");
        assert_eq!(b, "Access is denied.", "the system message without its line break");
        assert_eq!(error_text(E_INVALIDARG, true, false).unwrap().1, "The operation is not valid for this process.");
        assert!(error_text(0x8000_FFFFu32 as i32 ^ 0x0F00_0000, true, false).is_none());
    }

    #[test]
    fn confirm_texts() {
        let (t, _, b) = confirm_text(30400, 1, false, "ping.exe").unwrap();
        assert_eq!((t.as_str(), b.as_str()), ("Do you want to end ping.exe?", "End process"));
        let (t, d, b) = confirm_text(30400, 1, true, "System").unwrap();
        assert_eq!(t, "Do you want to end the system process 'System'?");
        assert!(d.starts_with("Ending this process will cause Windows"));
        assert_eq!(b, "Shut down");
        assert_eq!(confirm_text(30401, 3, false, "x").unwrap().0, "Do you want to end the selected process trees?");
        assert!(confirm_text(30400, 0, false, "x").is_none());
    }
}
