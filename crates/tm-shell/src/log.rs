//! Timestamped log lines, relative to process start, written to `taskman.log` next to the exe
//! (or to the path given with `init`). Also the startup clock used for the first-frame report.

use std::io::Write;
use std::sync::Mutex;
use windows::Win32::Foundation::FILETIME;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log::line(&format!($($t)*)) };
}

pub fn init(path: &std::path::Path) {
    *LOG.lock().unwrap() = std::fs::File::create(path).ok();
}

pub fn line(s: &str) {
    let text = format!("[{:9.1} ms] {s}\n", since_start_ms());
    if let Ok(mut g) = LOG.lock() {
        if let Some(f) = g.as_mut() {
            let _ = f.write_all(text.as_bytes());
        }
    }
}

pub fn flush() {
    if let Ok(mut g) = LOG.lock() {
        if let Some(f) = g.as_mut() {
            let _ = f.flush();
        }
    }
}

/// Milliseconds since the process was created (`GetProcessTimes` creation time against the
/// current system time), so the measurement includes loader time before `main`.
pub fn since_start_ms() -> f64 {
    static BASE: std::sync::OnceLock<(i64, f64)> = std::sync::OnceLock::new();
    let (qpc0, offset_ms) = *BASE.get_or_init(|| unsafe {
        let mut now_qpc = 0i64;
        let _ = QueryPerformanceCounter(&mut now_qpc);
        let (mut c, mut e, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        let _ = GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u);
        let created = ((c.dwHighDateTime as i64) << 32) | c.dwLowDateTime as i64;
        let now = windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime();
        let now = ((now.dwHighDateTime as i64) << 32) | now.dwLowDateTime as i64;
        (now_qpc, ((now - created).max(0)) as f64 / 10_000.0)
    });
    let mut q = 0i64;
    let mut f = 0i64;
    unsafe {
        let _ = QueryPerformanceCounter(&mut q);
        let _ = QueryPerformanceFrequency(&mut f);
    }
    offset_ms + (q - qpc0) as f64 * 1000.0 / f as f64
}
