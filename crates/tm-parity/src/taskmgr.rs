//! Driving the real Task Manager: settings, launch, close, window, and refresh-tick detection.

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::*;
use windows::Win32::System::WindowsProgramming::QueryProcessCycleTime;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const TASKMGR: &str = r"C:\Windows\System32\Taskmgr.exe";

pub struct Proc {
    pub pid: u32,
    pub handle: HANDLE,
}

unsafe impl Send for Proc {}
unsafe impl Sync for Proc {}

impl Drop for Proc {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

impl Proc {
    pub fn open(pid: u32) -> Option<Proc> {
        let h = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) }.ok()?;
        Some(Proc { pid, handle: h })
    }

    pub fn wait(&self, ms: u32) -> bool {
        unsafe { WaitForSingleObject(self.handle, ms) }.0 == 0
    }

    pub fn cycles(&self) -> u64 {
        let mut c = 0u64;
        unsafe {
            let _ = QueryProcessCycleTime(self.handle, &mut c);
        }
        c
    }

    /// Kernel + user time, 100 ns.
    pub fn exit_code(&self) -> Option<u32> {
        let mut c = 0u32;
        unsafe { windows::Win32::System::Threading::GetExitCodeProcess(self.handle, &mut c) }.ok()?;
        Some(c)
    }

    pub fn cpu_time(&self) -> i64 {
        use windows::Win32::Foundation::FILETIME;
        let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe {
            let _ = GetProcessTimes(self.handle, &mut a, &mut b, &mut k, &mut u);
        }
        let f = |t: FILETIME| ((t.dwHighDateTime as i64) << 32) | t.dwLowDateTime as i64;
        f(k) + f(u)
    }
}

pub fn settings_path() -> PathBuf {
    tm_settings::Settings::system_path().expect("LOCALAPPDATA")
}

/// Processes columns the harness turns on so rows can be matched by PID.
pub const EXTRA_PROCESSES_COLUMNS: [&str; 4] = ["TmColPid", "TmColProcessName", "TmColType", "TmColPublisher"];

/// Returns settings.json with the harness columns visible, all Details columns selected
/// and the refresh rate set.
pub fn patched_settings(orig: &[u8], rate_ms: u64, extra_cols: &[&str]) -> Vec<u8> {
    let mut s = tm_settings::Settings::parse(orig).unwrap_or_default();
    s.doc.insert("RefreshRate".into(), Value::from(rate_ms));
    if let Some(lists) = s.doc.get_mut("ListSettings").and_then(|v| v.get_mut("Lists")).and_then(|v| v.as_array_mut()) {
        for l in lists.iter_mut() {
            if l.get("TabId").and_then(Value::as_u64) != Some(0) {
                continue;
            }
            if let Some(cols) = l.get_mut("Columns").and_then(|v| v.as_array_mut()) {
                for c in cols.iter_mut() {
                    let id = c.get("ColElementId").and_then(Value::as_str).unwrap_or("").to_string();
                    if extra_cols.contains(&id.as_str()) {
                        if let Some(f) = c.get("Flags").and_then(Value::as_u64) {
                            c["Flags"] = Value::from(f & !0x0100_0000);
                        }
                    }
                }
            }
        }
    }
    if let Some(tables) = s.doc.get_mut("TableSetting").and_then(|v| v.get_mut("Tables")).and_then(|v| v.as_array_mut()) {
        if let Some(t) = tables.get_mut(0) {
            // Windows.Data.Json keeps numbers as doubles, so a mask must stay below 2^53 to
            // survive; (1 << 56) - 1 rounds to 2^56 and Task Manager then discards the whole
            // file (observed in the first elevated run). The saved masks use the layout
            // without CPU utility (this machine stores 0x900000209D and shows the 8 defaults).
            let m = (1u64 << 52) - 1;
            t["SelectedColumns"] = Value::from(m);
            t["SelectedColumns_Isolation"] = Value::from(m);
            t["SelectedColumns_IsolationWithNpu"] = Value::from(m);
        }
    }
    s.to_bytes()
}

/// The user's settings.json as it was before this harness process touched it. Every restore
/// writes this copy, so a run that fails half-way cannot turn a patched file into the next
/// session's "backup" (third elevated run).
static PRISTINE: std::sync::Mutex<Option<(PathBuf, Option<Vec<u8>>)>> = std::sync::Mutex::new(None);

/// Restores the pristine settings (used by the guard and by the Ctrl+C handler).
pub fn restore_pristine() {
    if let Some((path, bytes)) = PRISTINE.lock().unwrap().as_ref() {
        match bytes {
            Some(b) => {
                let _ = std::fs::write(path, b);
            }
            None => {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

pub struct SettingsGuard {
    path: PathBuf,
    backup: Option<Vec<u8>>,
    pub backup_file: PathBuf,
}

impl SettingsGuard {
    pub fn install(out: &Path, rate_ms: u64, extra_cols: &[&str]) -> std::io::Result<Self> {
        let path = settings_path();
        let orig = {
            let mut g = PRISTINE.lock().unwrap();
            if g.is_none() {
                *g = Some((path.clone(), std::fs::read(&path).ok()));
            }
            g.as_ref().unwrap().1.clone()
        };
        let backup_file = out.join("settings.backup.json");
        if let Some(b) = &orig {
            std::fs::write(&backup_file, b)?;
        }
        let patched = patched_settings(orig.as_deref().unwrap_or(b"{}"), rate_ms, extra_cols);
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p)?;
        }
        std::fs::write(&path, patched)?;
        Ok(SettingsGuard { path, backup: orig, backup_file })
    }

    pub fn restore(&mut self) {
        if self.backup.take().is_some() {
            restore_pristine();
        }
        let _ = &self.path;
    }
}

impl Drop for SettingsGuard {
    fn drop(&mut self) {
        self.restore();
    }
}

pub fn find_window(pid: Option<u32>) -> Option<HWND> {
    let mut found: (Option<u32>, Option<HWND>) = (pid, None);
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> windows::core::BOOL {
        let st = &mut *(l.0 as *mut (Option<u32>, Option<HWND>));
        let mut cls = [0u16; 64];
        let n = GetClassNameW(h, &mut cls);
        if String::from_utf16_lossy(&cls[..n.max(0) as usize]) == "TaskManagerWindow" {
            let mut p = 0;
            GetWindowThreadProcessId(h, Some(&mut p));
            if st.0.is_none_or(|x| x == p) {
                st.1 = Some(h);
                return false.into();
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut found as *mut _ as isize));
    }
    found.1
}

pub fn window_pid(h: HWND) -> u32 {
    let mut p = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
    p
}

/// Closes every running Task Manager (WM_CLOSE first, so it saves its settings).
pub fn close_all(log: &mut dyn FnMut(String)) {
    for _ in 0..3 {
        let Some(h) = find_window(None) else { return };
        let pid = window_pid(h);
        let p = Proc::open(pid);
        unsafe {
            let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
        if let Some(p) = p {
            if !p.wait(10_000) {
                log(format!("Task Manager {pid} did not close; terminating"));
                unsafe {
                    let _ = TerminateProcess(p.handle, 1);
                }
                p.wait(5000);
            }
        }
    }
}

pub fn launch(path: &str) -> windows::core::Result<(Proc, Instant)> {
    let mut cmd: Vec<u16> = format!("\"{path}\"").encode_utf16().chain(Some(0)).collect();
    let si = STARTUPINFOW { cb: core::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    let t0 = Instant::now();
    unsafe {
        CreateProcessW(PCWSTR::null(), Some(PWSTR(cmd.as_mut_ptr())), None, None, false, PROCESS_CREATION_FLAGS(0), None, PCWSTR::null(), &si, &mut pi)?;
        let _ = CloseHandle(pi.hThread);
    }
    Ok((Proc { pid: pi.dwProcessId, handle: pi.hProcess }, t0))
}

pub fn wait_window(pid: u32, timeout: Duration) -> Option<HWND> {
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        if let Some(h) = find_window(Some(pid)) {
            if unsafe { IsWindowVisible(h) }.as_bool() {
                return Some(h);
            }
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

/// Like `wait_window` for any top-level window class (the clone's is "TaskmanWindow").
pub fn wait_window_class(pid: u32, class: &str, timeout: Duration) -> Option<HWND> {
    struct S<'a> {
        pid: u32,
        class: &'a str,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> windows::core::BOOL {
        let st = &mut *(l.0 as *mut S);
        let mut cls = [0u16; 64];
        let n = GetClassNameW(h, &mut cls);
        let mut p = 0;
        GetWindowThreadProcessId(h, Some(&mut p));
        if p == st.pid && String::from_utf16_lossy(&cls[..n.max(0) as usize]) == st.class && IsWindowVisible(h).as_bool() {
            st.found = Some(h);
            return false.into();
        }
        true.into()
    }
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        let mut st = S { pid, class, found: None };
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut st as *mut S as isize));
        }
        if st.found.is_some() {
            return st.found;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    None
}

pub fn maximize(h: HWND) {
    unsafe {
        let _ = ShowWindow(h, SW_MAXIMIZE);
        let _ = SetForegroundWindow(h);
    }
}

/// Refresh-tick detector: polls the process cycle counter every millisecond and reports the
/// start of each burst of work that follows a quiet period.
pub struct TickDetector {
    pub rx: Receiver<Tick>,
    stop: Arc<AtomicBool>,
    /// Set while the harness itself drives the target (UIA reads), so bursts it causes are
    /// reported with `during_read`.
    pub reading: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<Vec<(u32, u64)>>>,
}

#[derive(Clone, Copy, Debug)]
pub struct Tick {
    pub at: Instant,
    pub cycles: u64,
    pub during_read: bool,
}

impl TickDetector {
    pub fn start(pid: u32, threshold_cycles_per_ms: u64, quiet_ms: u64) -> Option<Self> {
        let p = Proc::open(pid)?;
        let (tx, rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let reading = Arc::new(AtomicBool::new(false));
        let (s2, r2) = (stop.clone(), reading.clone());
        let thread = std::thread::spawn(move || {
            unsafe {
                windows::Win32::Media::timeBeginPeriod(1);
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
            }
            let mut hist: Vec<(u32, u64)> = Vec::new();
            let t0 = Instant::now();
            let mut last = p.cycles();
            let mut last_t = Instant::now();
            let mut quiet_since = Instant::now();
            let mut in_burst = false;
            let mut burst: Option<Tick> = None;
            while !s2.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(1));
                let now = Instant::now();
                let c = p.cycles();
                let dt_ms = (now - last_t).as_secs_f64() * 1e3;
                let d = c.saturating_sub(last);
                let rate = (d as f64 / dt_ms.max(0.001)) as u64;
                if t0.elapsed() < Duration::from_secs(20) {
                    hist.push((t0.elapsed().as_millis() as u32, rate));
                }
                last = c;
                last_t = now;
                if rate >= threshold_cycles_per_ms {
                    if !in_burst && (now - quiet_since).as_millis() as u64 >= quiet_ms {
                        burst = Some(Tick { at: last_t - Duration::from_secs_f64(dt_ms / 1e3), cycles: 0, during_read: r2.load(Ordering::Relaxed) });
                        // Report immediately: the snapshot is taken at the start of the tick.
                        let _ = tx.send(burst.unwrap());
                    }
                    in_burst = true;
                    if let Some(b) = burst.as_mut() {
                        b.cycles += d;
                    }
                } else if in_burst {
                    in_burst = false;
                    quiet_since = now;
                } else if rate >= threshold_cycles_per_ms / 4 {
                    // light activity keeps the quiet timer from expiring
                }
            }
            unsafe {
                windows::Win32::Media::timeEndPeriod(1);
            }
            hist
        });
        Some(TickDetector { rx, stop, reading, thread: Some(thread) })
    }

    /// Stops the detector and returns the first 20 s of (ms, cycles per ms) samples.
    pub fn finish(mut self) -> Vec<(u32, u64)> {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().and_then(|t| t.join().ok()).unwrap_or_default()
    }
}

impl Drop for TickDetector {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub fn _unused() {
    let _ = w!("");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_makes_columns_visible() {
        let orig = br#"{"ListSettings":{"Lists":[{"TabId":0,"Columns":[{"ColElementId":"TmColPid","Flags":18876416},{"ColElementId":"TmColCPUPercent","Flags":2425856}]}]},"TableSetting":{"Tables":[{"SelectedColumns":618475298973},{"SelectedColumns":31}]}}"#;
        let p = patched_settings(orig, 4000, &EXTRA_PROCESSES_COLUMNS);
        let s = tm_settings::Settings::parse(&p).unwrap();
        let cols = &s.doc["ListSettings"]["Lists"][0]["Columns"];
        assert_eq!(cols[0]["Flags"].as_u64().unwrap() & 0x0100_0000, 0);
        assert_eq!(cols[1]["Flags"].as_u64().unwrap(), 2425856);
        assert_eq!(s.doc["RefreshRate"].as_u64(), Some(4000));
        assert_eq!(s.doc["TableSetting"]["Tables"][0]["SelectedColumns_IsolationWithNpu"].as_u64(), Some((1 << 52) - 1));
        assert_eq!(s.doc["TableSetting"]["Tables"][1]["SelectedColumns"].as_u64(), Some(31));
    }
}
