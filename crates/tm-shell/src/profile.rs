//! Startup profiler (debug aid, `TM_PROFILE_STARTUP=1`): samples the UI thread's instruction
//! pointer every millisecond and logs a per-module histogram, to see where startup time goes
//! without ETW (which needs elevation).

use crate::log;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::System::Diagnostics::Debug::{GetThreadContext, CONTEXT, CONTEXT_FLAGS};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleExW, GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT};
use windows::Win32::System::Threading::{GetCurrentThreadId, OpenThread, ResumeThread, SuspendThread, THREAD_GET_CONTEXT, THREAD_SUSPEND_RESUME};

pub struct Profiler {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[repr(C, align(16))]
struct AlignedContext(CONTEXT);

impl Profiler {
    /// Starts sampling the calling thread; `None` unless TM_PROFILE_STARTUP is set.
    pub fn start() -> Option<Profiler> {
        std::env::var_os("TM_PROFILE_STARTUP")?;
        let tid = unsafe { GetCurrentThreadId() };
        let stop = Arc::new(AtomicBool::new(false));
        let s2 = stop.clone();
        let thread = std::thread::spawn(move || unsafe {
            let Ok(h) = OpenThread(THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT, false, tid) else { return };
            let mut hist: HashMap<usize, u32> = HashMap::new();
            let mut ips: Vec<(usize, u64)> = Vec::new();
            let mut total = 0u32;
            while !s2.load(Ordering::Relaxed) {
                if let Some(ip) = sample(h) {
                    let mut m = HMODULE::default();
                    let key = if GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT, windows::core::PCWSTR(ip as *const u16), &mut m).is_ok() {
                        m.0 as usize
                    } else {
                        0
                    };
                    *hist.entry(key).or_default() += 1;
                    ips.push((key, ip));
                    total += 1;
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            let _ = CloseHandle(h);
            // Raw samples (module path, RVA) for offline symbolization (re\scripts\symbolize.py).
            if let Ok(path) = std::env::var("TM_PROFILE_STARTUP") {
                if path.len() > 1 {
                    let mut out = String::new();
                    for (m, ip) in &ips {
                        let mut buf = [0u16; 260];
                        let len = if *m == 0 { 0 } else { GetModuleFileNameW(Some(HMODULE(*m as *mut _)), &mut buf) } as usize;
                        out.push_str(&format!("{}\t{:#x}\n", String::from_utf16_lossy(&buf[..len]), ip - *m as u64));
                    }
                    let _ = std::fs::write(path, out);
                }
            }
            let mut v: Vec<_> = hist.into_iter().collect();
            v.sort_by(|a, b| b.1.cmp(&a.1));
            log!("profile: {total} samples of the UI thread");
            for (m, n) in v.into_iter().take(25) {
                let mut buf = [0u16; 260];
                let len = if m == 0 { 0 } else { GetModuleFileNameW(Some(HMODULE(m as *mut _)), &mut buf) } as usize;
                let name = if len == 0 { "<no module>".to_string() } else { String::from_utf16_lossy(&buf[..len]) };
                log!("profile: {:5} {:5.1}%  {}", n, n as f64 * 100.0 / total.max(1) as f64, name);
            }
        });
        Some(Profiler { stop, thread: Some(thread) })
    }

    pub fn finish(mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

unsafe fn sample(h: HANDLE) -> Option<u64> {
    unsafe {
        if SuspendThread(h) == u32::MAX {
            return None;
        }
        let mut ctx = AlignedContext(CONTEXT::default());
        ctx.0.ContextFlags = CONTEXT_FLAGS(0x0010_0001); // CONTEXT_CONTROL (AMD64)
        let ok = GetThreadContext(h, &mut ctx.0).is_ok();
        ResumeThread(h);
        ok.then_some(ctx.0.Rip)
    }
}
