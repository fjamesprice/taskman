//! tm-parity: compares the clone with the real Task Manager on this machine.
//!
//! ```text
//! tm-parity all     [--out DIR]                      dump + numbers (low, normal, high) + perf
//! tm-parity numbers [--rate low|normal|high] [--ticks N] [--tabs processes,details] [--attach] [--out DIR]
//! tm-parity perf    [--rate normal] [--seconds 60] [--out DIR]
//! tm-parity dump    [--out DIR]                      UIA outline of every page, for reading
//! tm-parity compare DIR                              re-run the comparison on a saved capture
//! ```
//!
//! Must run elevated: Task Manager auto-elevates for an admin, and an unelevated UI
//! Automation client sees only its window frames. Settings.json is backed up before the run
//! and restored afterwards (also on Ctrl+C-free early exits, through a drop guard).

mod compare;
mod grid;
mod inspect;
mod listview;
mod page;
mod taskmgr;
mod testsvc;
mod uia;

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};
use taskmgr::{Proc, SettingsGuard, TickDetector};

struct Args {
    cmd: String,
    rate: tm_settings::RefreshRate,
    ticks: u32,
    tabs: Vec<String>,
    out: PathBuf,
    attach: bool,
    seconds: u64,
    threshold: u64,
    disk_load_mbps: u32,
    dir: Option<PathBuf>,
    /// perf / perf-clone: the page measured in the steady state ("processes" or
    /// "performance").
    page: String,
}

fn parse() -> Args {
    let mut a = Args {
        cmd: String::new(),
        rate: tm_settings::RefreshRate::Low,
        ticks: 3,
        tabs: vec!["processes".into(), "details".into()],
        out: PathBuf::new(),
        attach: false,
        seconds: 60,
        threshold: 1_500_000,
        disk_load_mbps: 0,
        dir: None,
        page: "processes".into(),
    };
    let mut it = std::env::args().skip(1);
    a.cmd = it.next().unwrap_or_else(|| "help".into());
    while let Some(x) = it.next() {
        match x.as_str() {
            "--rate" => a.rate = it.next().and_then(|v| tm_settings::RefreshRate::parse(&v)).unwrap_or(a.rate),
            "--ticks" => a.ticks = it.next().and_then(|v| v.parse().ok()).unwrap_or(3),
            "--tabs" => a.tabs = it.next().map(|v| v.split(',').map(String::from).collect()).unwrap_or_default(),
            "--out" => a.out = it.next().map(PathBuf::from).unwrap_or_default(),
            "--attach" => a.attach = true,
            "--seconds" => a.seconds = it.next().and_then(|v| v.parse().ok()).unwrap_or(60),
            "--threshold" => a.threshold = it.next().and_then(|v| v.parse().ok()).unwrap_or(a.threshold),
            "--disk-load" => a.disk_load_mbps = it.next().and_then(|v| v.parse().ok()).unwrap_or(32),
            "--page" => a.page = it.next().unwrap_or_else(|| "processes".into()),
            other if !other.starts_with('-') && a.dir.is_none() => a.dir = Some(PathBuf::from(other)),
            other => {
                eprintln!("tm-parity: unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    if a.out.as_os_str().is_empty() {
        let stamp = chrono_like_stamp();
        a.out = exe_dir().join("..").join("..").join("parity-out").join(stamp);
    }
    a
}

fn chrono_like_stamp() -> String {
    let st = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}{:02}{:02}-{:02}{:02}{:02}", st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond)
}

fn exe_dir() -> PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)).unwrap_or_default()
}

struct Log {
    file: std::fs::File,
}

impl Log {
    fn line(&mut self, s: impl AsRef<str>) {
        let s = s.as_ref();
        println!("{s}");
        let _ = writeln!(self.file, "{s}");
    }
}

fn require_elevation() {
    if !tm_data::collector::is_elevated() {
        eprintln!(
            "tm-parity must run elevated.\n\nTask Manager auto-elevates for an administrator, and an unelevated UI Automation client\n\
             can see only its window frames, not the grid. Open an elevated terminal (Run as administrator)\n\
             and run the same command again."
        );
        std::process::exit(3);
    }
}

/// `tmcli serve` child process.
struct Tmcli {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Tmcli {
    fn start(self_pid: u32, tabs: &str) -> std::io::Result<Self> {
        let exe = exe_dir().join("tmcli.exe");
        let mut cmd = Command::new(exe);
        cmd.arg("serve").arg("--self-pid").arg(self_pid.to_string()).arg("--compact");
        for t in tabs.split(',') {
            cmd.arg("--tab").arg(t);
        }
        let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn()?;
        let stdin = child.stdin.take().unwrap();
        let mut stdout = BufReader::new(child.stdout.take().unwrap());
        let mut line = String::new();
        stdout.read_line(&mut line)?;
        Ok(Tmcli { child, stdin, stdout })
    }

    fn send(&mut self, cmd: &str) -> std::io::Result<Value> {
        writeln!(self.stdin, "{cmd}")?;
        self.stdin.flush()?;
        let mut line = String::new();
        self.stdout.read_line(&mut line)?;
        serde_json::from_str(&line).map_err(|e| std::io::Error::other(e.to_string()))
    }
}

impl Drop for Tmcli {
    fn drop(&mut self) {
        let _ = writeln!(self.stdin, "quit");
        let _ = self.child.wait();
    }
}

/// Steady disk writer for the disk-rate checks: `mbps` MiB/s in 20 ms chunks, unbuffered and
/// write-through so every chunk reaches the disk when it is written (the first run used
/// buffered writes, which stayed in the cache and arrived in bursts).
fn disk_load(mbps: u32, stop: std::sync::Arc<std::sync::atomic::AtomicBool>, dir: PathBuf) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        use std::os::windows::fs::OpenOptionsExt;
        let path = dir.join("disk-load.tmp");
        // FILE_FLAG_NO_BUFFERING | FILE_FLAG_WRITE_THROUGH need sector-aligned buffers and sizes.
        let size = ((mbps as usize * 1048576) / 50 + 4095) & !4095;
        let layout = std::alloc::Layout::from_size_align(size, 4096).unwrap();
        let ptr = unsafe { std::alloc::alloc_zeroed(layout) };
        let chunk = unsafe { core::slice::from_raw_parts(ptr, size) };
        let Ok(mut f) = std::fs::OpenOptions::new().create(true).write(true).truncate(true).custom_flags(0x2000_0000 | 0x8000_0000).open(&path) else { return };
        let mut written = 0u64;
        let t0 = Instant::now();
        let mut n = 0u64;
        while !stop.load(std::sync::atomic::Ordering::Relaxed) {
            let _ = f.write_all(&chunk);
            written += chunk.len() as u64;
            if written > 256 << 20 {
                let _ = std::io::Seek::rewind(&mut f);
                written = 0;
            }
            n += 1;
            let due = t0 + Duration::from_millis(20 * n);
            let now = Instant::now();
            if due > now {
                std::thread::sleep(due - now);
            }
        }
        drop(f);
        unsafe { std::alloc::dealloc(ptr, layout) };
        let _ = std::fs::remove_file(path);
    })
}

struct Session {
    tm: Proc,
    hwnd: windows::Win32::Foundation::HWND,
    _guard: Option<SettingsGuard>,
    launched: bool,
    startup_ms: f64,
}

impl Drop for Session {
    /// Close Task Manager before the settings guard restores the file: Task Manager writes its
    /// in-memory settings when it closes, which would otherwise overwrite the restore.
    fn drop(&mut self) {
        if self.launched {
            taskmgr::close_all(&mut |_| {});
        }
    }
}

/// Ctrl+C / console close: close Task Manager and put the user's settings back.
unsafe extern "system" fn on_ctrl(_kind: u32) -> windows::core::BOOL {
    taskmgr::close_all(&mut |_| {});
    taskmgr::restore_pristine();
    eprintln!("tm-parity: interrupted; Task Manager closed and settings.json restored");
    std::process::exit(130);
}

fn open_session(a: &Args, log: &mut Log, rate_ms: u64) -> Result<Session, String> {
    if a.attach {
        let h = taskmgr::find_window(None).ok_or("no running Task Manager to attach to")?;
        let pid = taskmgr::window_pid(h);
        let tm = Proc::open(pid).ok_or("cannot open Task Manager process")?;
        log.line(format!("attached to Task Manager pid {pid}"));
        return Ok(Session { tm, hwnd: h, _guard: None, launched: false, startup_ms: 0.0 });
    }
    taskmgr::close_all(&mut |s| log.line(s));
    let guard = SettingsGuard::install(&a.out, rate_ms, &taskmgr::EXTRA_PROCESSES_COLUMNS).map_err(|e| format!("settings: {e}"))?;
    log.line(format!("settings.json backed up to {}", guard.backup_file.display()));
    let (tm, t0) = taskmgr::launch(taskmgr::TASKMGR).map_err(|e| format!("launch: {e}"))?;
    let h = taskmgr::wait_window(tm.pid, Duration::from_secs(20)).ok_or("Task Manager window did not appear")?;
    let startup_ms = t0.elapsed().as_secs_f64() * 1e3;
    log.line(format!("started Task Manager pid {} (window after {startup_ms:.0} ms)", tm.pid));
    taskmgr::maximize(h);
    // Also set the rate the way the View > Update speed menu does: WM_COMMAND 0x7708 (High),
    // 0x7709 (Normal), 0x770A (Low), 0x770B (Paused) -> SetRefreshRate 0x14013a664.
    let cmd = match rate_ms {
        500 => 0x7708,
        4000 => 0x770A,
        501 => 0x770B,
        _ => 0x7709,
    };
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(h), windows::Win32::UI::WindowsAndMessaging::WM_COMMAND, windows::Win32::Foundation::WPARAM(cmd), windows::Win32::Foundation::LPARAM(0));
    }
    Ok(Session { tm, hwnd: h, _guard: Some(guard), launched: true, startup_ms })
}

fn close_session(s: Session, log: &mut Log) {
    if s.launched {
        taskmgr::close_all(&mut |m| log.line(m));
    }
    drop(s);
    log.line("settings.json restored");
}

fn navigate(u: &uia::Uia, hwnd: windows::Win32::Foundation::HWND, tab: &str) -> bool {
    let label = match tab {
        "processes" => "Processes",
        "details" => "Details",
        "performance" => "Performance",
        "users" => "Users",
        "services" => "Services",
        "startup" => "Startup apps",
        "history" => "App history",
        other => other,
    };
    let Ok(root) = u.element_from_hwnd(hwnd) else { return false };
    let Ok((_, cached)) = u.snapshot(&root) else { return false };
    let target = uia::find_cached(&cached, &|e| uia::cached_name(e) == label && matches!(uia::cached_type(e), 50007 | 50019 | 50000 | 50011));
    match target {
        Some(e) => uia::activate(&e),
        None => false,
    }
}

/// Details: read the Win32 ListView directly (all columns, fast).
fn read_details(hwnd: windows::Win32::Foundation::HWND) -> Result<(grid::Grid, Vec<uia::Node>), String> {
    let lvs = listview::find_listviews(hwnd);
    for lv in lvs {
        if let Some(g) = listview::read(lv) {
            if g.columns.iter().any(|c| c == "PID") {
                return Ok((g, Vec::new()));
            }
        }
    }
    Err("no Details list view".into())
}

/// Expands every collapsed non-XAML row (Processes groups start collapsed).
fn expand_all(u: &uia::Uia, hwnd: windows::Win32::Foundation::HWND) -> usize {
    let Ok(root) = u.element_from_hwnd(hwnd) else { return 0 };
    let Ok((_, cached)) = u.snapshot(&root) else { return 0 };
    let mut v = Vec::new();
    uia::find_all_cached(
        &cached,
        // Only grid rows: the title bar's System menu item also supports ExpandCollapse, and
        // expanding it opens the window menu, which blocks Task Manager's refresh (second
        // elevated run).
        &|e| unsafe {
            let class = e.CachedClassName().map(|b| b.to_string()).unwrap_or_default();
            class == "TmViewItemSelector"
                && e.GetCachedPropertyValue(windows::Win32::UI::Accessibility::UIA_IsExpandCollapsePatternAvailablePropertyId)
                    .ok()
                    .and_then(|v| bool::try_from(&v).ok())
                    .unwrap_or(false)
        },
        &mut v,
    );
    v.iter().filter(|e| uia::expand(e)).count()
}

/// Reads the page's grid; scrolls through it when UIA virtualizes rows.
fn read_grid(u: &uia::Uia, hwnd: windows::Win32::Foundation::HWND) -> Result<(grid::Grid, Vec<uia::Node>), String> {
    let root = u.element_from_hwnd(hwnd).map_err(|e| e.to_string())?;
    let (node, cached) = u.snapshot(&root).map_err(|e| e.to_string())?;
    let mut g = grid::extract(&node);
    let mut pages = vec![node];
    // A scrollable, non-XAML container below the grid header means virtualization is possible.
    let scroller = uia::find_cached(&cached, &|e| unsafe {
        let fw = e.CachedFrameworkId().map(|b| b.to_string()).unwrap_or_default();
        fw != "XAML"
            && e.GetCachedPropertyValue(windows::Win32::UI::Accessibility::UIA_IsScrollPatternAvailablePropertyId)
                .ok()
                .and_then(|v| bool::try_from(&v).ok())
                .unwrap_or(false)
    });
    if let Some(sc) = scroller.and_then(|e| uia::scroll_pattern(&e)) {
        unsafe {
            let view = sc.CurrentVerticalViewSize().unwrap_or(100.0);
            let scrollable = sc.CurrentVerticallyScrollable().map(|b| b.as_bool()).unwrap_or(false);
            if scrollable && view < 100.0 && view > 0.0 {
                let mut pct = 0.0;
                let mut keys: std::collections::HashSet<String> = g.rows.iter().map(|r| format!("{}|{:?}", r.name, r.cells)).collect();
                let _ = sc.SetScrollPercent(-1.0, 0.0);
                loop {
                    pct = (pct + view * 0.9).min(100.0);
                    let _ = sc.SetScrollPercent(-1.0, pct);
                    let (n, _) = u.snapshot(&root).map_err(|e| e.to_string())?;
                    let pg = grid::extract(&n);
                    let mut last_section = g.rows.last().and_then(|r| r.section.clone());
                    for mut r in pg.rows {
                        if r.section.is_none() {
                            r.section = last_section.clone();
                        } else {
                            last_section = r.section.clone();
                        }
                        if keys.insert(format!("{}|{:?}", r.name, r.cells)) {
                            g.rows.push(r);
                        }
                    }
                    pages.push(n);
                    if pct >= 100.0 || pages.len() > 60 {
                        break;
                    }
                }
                let _ = sc.SetScrollPercent(-1.0, 0.0);
            }
        }
    }
    Ok((g, pages))
}

fn cmd_numbers(a: &Args, log: &mut Log) -> Result<Value, String> {
    let rate_ms = tm_settings::RefreshRate::to_json(a.rate);
    let tabs_arg = "processes,details,performance,raw";
    let s = open_session(a, log, rate_ms)?;
    std::thread::sleep(Duration::from_millis(1500));
    let u = uia::Uia::new().map_err(|e| e.to_string())?;
    let mut cli = Tmcli::start(s.tm.pid, tabs_arg).map_err(|e| format!("tmcli: {e}"))?;
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let load = if a.disk_load_mbps > 0 { Some(disk_load(a.disk_load_mbps, stop.clone(), a.out.clone())) } else { None };
    let mut captures = Vec::new();
    let mut tick_log: Vec<f64> = Vec::new();
    let t_start = Instant::now();
    for tab in &a.tabs {
        let ok = navigate(&u, s.hwnd, tab);
        log.line(format!("tab {tab}: navigate {}", if ok { "ok" } else { "FAILED (reading current page)" }));
        std::thread::sleep(Duration::from_millis(800));
        if tab == "processes" {
            let n = expand_all(&u, s.hwnd);
            log.line(format!("tab {tab}: expanded {n} group rows"));
            std::thread::sleep(Duration::from_millis(500));
        }
        let quiet_ms = ((rate_ms as f64 * 0.6) as u64).min(400);
        let det = TickDetector::start(s.tm.pid, a.threshold, quiet_ms).ok_or("tick detector")?;
        let mut got = 0;
        let deadline = Instant::now() + Duration::from_secs(30 + a.ticks as u64 * 4 * (rate_ms / 1000).max(1));
        // tmcli is sampled only at detected ticks. A tick is captured when the previous
        // detected tick, one interval earlier, was also sampled, so both sides measure the
        // same interval.
        let mut last_sampled: Option<Instant> = None;
        let mut sampled_count = 0u32;
        while got < a.ticks && Instant::now() < deadline {
            let Ok(t) = det.rx.recv_timeout(Duration::from_secs(10)) else { continue };
            if t.during_read || det.reading.load(std::sync::atomic::Ordering::Relaxed) {
                last_sampled = None;
                continue;
            }
            tick_log.push((t.at - t_start).as_secs_f64() * 1e3);
            let since = last_sampled.map(|l| (t.at - l).as_secs_f64() * 1e3);
            let aligned = since.is_some_and(|ms| ms > rate_ms as f64 * 0.7 && ms < rate_ms as f64 * 1.3);
            if !aligned || sampled_count < 2 {
                let _ = cli.send("sample-silent");
                last_sampled = Some(t.at);
                sampled_count += 1;
                continue;
            }
            let lag_ms = t.at.elapsed().as_secs_f64() * 1e3;
            let clone = cli.send("sample").map_err(|e| format!("tmcli sample: {e}"))?;
            det.reading.store(true, std::sync::atomic::Ordering::Relaxed);
            let r0 = Instant::now();
            let res = if tab == "details" {
                read_details(s.hwnd).or_else(|_| read_grid(&u, s.hwnd))
            } else {
                read_grid(&u, s.hwnd)
            };
            let read_ms = r0.elapsed().as_secs_f64() * 1e3;
            // Bursts the read itself causes must not count as ticks.
            std::thread::sleep(Duration::from_millis(50));
            while det.rx.try_recv().is_ok() {}
            det.reading.store(false, std::sync::atomic::Ordering::Relaxed);
            last_sampled = None;
            // A read that runs past the next expected tick may mix two refreshes.
            let torn = read_ms + lag_ms > rate_ms as f64 * 0.9;
            match res {
                Ok((g, pages)) => {
                    log.line(format!(
                        "tab {tab} tick {got}: interval {:?} ms, clone sampled {lag_ms:.1} ms after tick start, UIA read {read_ms:.0} ms{}, {} rows, columns {:?}",
                        since.map(|x| x.round()),
                        if torn { " (TORN: longer than the refresh interval)" } else { "" },
                        g.rows.len(),
                        g.columns
                    ));
                    captures.push(json!({ "tab": tab, "tick": got, "lag_ms": lag_ms, "read_ms": read_ms, "torn": torn, "interval_ms": since, "grid": g, "pages": pages, "clone": clone }));
                    got += 1;
                }
                Err(e) => log.line(format!("tab {tab}: UIA read failed: {e}")),
            }
        }
        let hist = det.finish();
        // Measured refresh period: median gap between main bursts in the detector history.
        let mut starts = Vec::new();
        let mut prev = -100_000i64;
        for (t, r) in &hist {
            if *r >= a.threshold {
                if (*t as i64) - prev > quiet_ms as i64 {
                    starts.push(*t as i64);
                }
                prev = *t as i64;
            }
        }
        let mut gaps: Vec<i64> = starts.windows(2).map(|w| w[1] - w[0]).collect();
        gaps.sort();
        let median = gaps.get(gaps.len() / 2).copied().unwrap_or(0);
        log.line(format!("tab {tab}: measured refresh period {median} ms (expected {rate_ms} ms){}", if median > 0 && ((median as f64) < rate_ms as f64 * 0.7 || (median as f64) > rate_ms as f64 * 1.3) { " MISMATCH" } else { "" }));
        captures.push(json!({ "tab": format!("{tab}-detector"), "cycles_per_ms_first_20s": hist.iter().step_by(5).collect::<Vec<_>>() }));
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    if let Some(l) = load {
        let _ = l.join();
    }
    drop(cli);
    let meta = json!({ "rate_ms": rate_ms, "taskmgr_pid": s.tm.pid, "ticks_ms": tick_log, "startup_window_ms": s.startup_ms, "disk_load_mbps": a.disk_load_mbps });
    close_session(s, log);
    Ok(json!({ "meta": meta, "captures": captures }))
}

/// Rebuilds the clone's views from the raw snapshot stored in a capture, with the current
/// tm-model code, so model fixes can be checked against old captures. Fields older captures
/// lack (app display names, services) are filled from the live system, which is close
/// enough for offline iteration (service PIDs and installed packages rarely change).
fn rerender(clone: &Value, self_pid: u32) -> Option<Value> {
    let mut snap: tm_data::Snapshot = serde_json::from_value(clone.get("raw")?.clone()).ok()?;
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
    }
    for p in snap.processes.iter_mut() {
        if !p.info.aumid.is_empty() {
            let mut i = (*p.info).clone();
            i.package_identity = tm_data::procinfo::package_identity(&i.aumid, &i.package_full_name);
            if i.package_publisher.is_empty() {
                i.package_publisher = tm_data::appname::package_publisher(&i.package_full_name).unwrap_or_default();
            }
            i.app_display_name = tm_data::appname::start_menu_app_name(&i.aumid)
                .or_else(|| tm_data::appname::shell_app_name(&i.aumid))
                .or_else(|| tm_data::appname::app_display_name(&i.aumid, &i.package_full_name))
                .unwrap_or_default();
            p.info = std::sync::Arc::new(i);
        }
    }
    if snap.services.is_empty() {
        snap.services = tm_data::services::running();
        // Old captures have no vm_read flag: approximate "protected" as hosting a
        // launch-protected service.
        let protected: std::collections::HashSet<u32> = snap.services.iter().filter(|s| s.launch_protected != 0).map(|s| s.pid).collect();
        for p in snap.processes.iter_mut() {
            if !p.info.vm_read && p.info.opened {
                let mut i = (*p.info).clone();
                i.vm_read = !protected.contains(&p.pid);
                p.info = std::sync::Arc::new(i);
            }
        }
    }
    let nf = tm_model::NumberFormat::from_user_locale();
    let tree = tm_model::views::build_tree(&snap, self_pid);
    let mut out = clone.clone();
    out["processes"] = serde_json::to_value(tm_model::views::processes_view(&snap, &tree, &nf)).ok()?;
    out["details"] = serde_json::to_value(tm_model::views::details_rows(&snap, &nf)).ok()?;
    Some(out)
}

fn compare_capture(cap: &Value) -> (Vec<compare::TabReport>, String) {
    let mut reps = Vec::new();
    let self_pid = cap["meta"]["taskmgr_pid"].as_u64().unwrap_or(0) as u32;
    for c in cap["captures"].as_array().into_iter().flatten() {
        let Some(tab) = c["tab"].as_str() else { continue };
        if tab.ends_with("-detector") {
            continue;
        }
        let Ok(g) = serde_json::from_value::<grid::Grid>(c["grid"].clone()) else { continue };
        let rerendered = rerender(&c["clone"], self_pid);
        let clone = rerendered.as_ref().unwrap_or(&c["clone"]);
        let label = format!("{tab} (tick {}, read {:.0} ms{})", c["tick"], c["read_ms"].as_f64().unwrap_or(0.0), if c["torn"].as_bool() == Some(true) { ", torn" } else { "" });
        // Re-extract from the raw pages so extractor fixes apply to old captures.
        let g = c["pages"]
            .get(0)
            .filter(|_| tab == "processes")
            .and_then(|p| serde_json::from_value::<uia::Node>(p.clone()).ok())
            .map(|n| grid::extract(&n))
            .filter(|x| !x.rows.is_empty())
            .unwrap_or(g);
        let rep = match tab {
            "processes" => compare::compare_processes(&label, &g, &clone["processes"]),
            "details" => compare::compare_details(&label, &g, &clone["details"]),
            _ => continue,
        };
        reps.push(rep);
    }
    let md = compare::markdown(&reps);
    (reps, md)
}

fn write_json(path: &Path, v: &Value) {
    if let Ok(f) = std::fs::File::create(path) {
        let _ = serde_json::to_writer(std::io::BufWriter::new(f), v);
    }
}

fn cmd_dump(a: &Args, log: &mut Log) -> Result<(), String> {
    let s = open_session(a, log, 1000)?;
    std::thread::sleep(Duration::from_millis(2000));
    let u = uia::Uia::new().map_err(|e| e.to_string())?;
    for tab in ["processes", "details", "performance"] {
        let ok = navigate(&u, s.hwnd, tab);
        std::thread::sleep(Duration::from_millis(1500));
        let root = u.element_from_hwnd(s.hwnd).map_err(|e| e.to_string())?;
        let t0 = Instant::now();
        let (n, _) = u.snapshot(&root).map_err(|e| e.to_string())?;
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let mut text = String::new();
        uia::outline(&n, 0, &mut text);
        std::fs::write(a.out.join(format!("uia-{tab}.txt")), &text).map_err(|e| e.to_string())?;
        write_json(&a.out.join(format!("uia-{tab}.json")), &serde_json::to_value(&n).unwrap());
        log.line(format!("dump {tab}: navigate {ok}, {} elements in {ms:.0} ms -> uia-{tab}.txt", uia::count(&n)));
    }
    close_session(s, log);
    Ok(())
}

/// Process metrics from the process list: private working set, handles, threads.
fn proc_metrics(pid: u32) -> Option<(u64, u32, u32)> {
    let mut b = tm_sys::spi::ProcessBuffer::new();
    b.query().ok()?;
    b.iter().find(|e| e.pid() == pid).map(|e| (e.spi.working_set_private_size, e.spi.handle_count, e.spi.number_of_threads))
}



fn measure(p: &Proc, warm: Duration, window: Duration, rate_ms: u64) -> Value {
    std::thread::sleep(warm);
    let c0 = p.cpu_time();
    let cy0 = p.cycles();
    let t0 = Instant::now();
    let mut peak = (0u64, 0u32, 0u32);
    let mut samples = Vec::new();
    while t0.elapsed() < window {
        std::thread::sleep(Duration::from_millis(1000));
        if let Some(m) = proc_metrics(p.pid) {
            samples.push(m);
            peak = (peak.0.max(m.0), peak.1.max(m.1), peak.2.max(m.2));
        }
    }
    let secs = t0.elapsed().as_secs_f64();
    let cpu_ms = (p.cpu_time() - c0) as f64 / 1e4;
    let cycles = p.cycles() - cy0;
    let ticks = secs * 1000.0 / rate_ms as f64;
    let n = samples.len().max(1) as f64;
    let avg = |f: &dyn Fn(&(u64, u32, u32)) -> f64| samples.iter().map(f).sum::<f64>() / n;
    json!({
        "seconds": secs,
        "cpu_ms_total": cpu_ms,
        "cpu_ms_per_refresh": cpu_ms / ticks,
        "cpu_percent_of_one_core": cpu_ms / (secs * 10.0),
        "mcycles_per_refresh": cycles as f64 / 1e6 / ticks,
        "private_ws_mb_avg": avg(&|m| m.0 as f64 / 1048576.0),
        "private_ws_mb_peak": peak.0 as f64 / 1048576.0,
        "handles_avg": avg(&|m| m.1 as f64),
        "threads_avg": avg(&|m| m.2 as f64),
        "handles_first_last": [samples.first().map(|m| m.1), samples.last().map(|m| m.1)],
        "private_ws_mb_first_last": [samples.first().map(|m| m.0 as f64 / 1048576.0), samples.last().map(|m| m.0 as f64 / 1048576.0)],
    })
}

fn cmd_perf(a: &Args, log: &mut Log) -> Result<Value, String> {
    let rate_ms = tm_settings::RefreshRate::to_json(a.rate);
    let window = Duration::from_secs(a.seconds);
    // Real Task Manager on the Processes page.
    let mut startups = Vec::new();
    let mut tm_steady = Value::Null;
    for run in 0..3 {
        let s = open_session(&Args { attach: false, ..clone_args(a) }, log, rate_ms)?;
        let u = uia::Uia::new().map_err(|e| e.to_string())?;
        // Startup to a populated grid: poll UIA until at least 10 data rows exist.
        let t_launch_to_window = s.startup_ms;
        let t0 = Instant::now();
        let mut rows = 0;
        while t0.elapsed() < Duration::from_secs(20) {
            if let Ok((g, _)) = read_grid_quick(&u, s.hwnd) {
                rows = g;
                if rows >= 10 {
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        let to_grid = t_launch_to_window + t0.elapsed().as_secs_f64() * 1e3;
        startups.push(json!({ "run": run, "window_ms": t_launch_to_window, "populated_grid_ms": to_grid, "rows": rows }));
        log.line(format!("perf: Task Manager run {run}: window {t_launch_to_window:.0} ms, populated grid {to_grid:.0} ms"));
        if run == 2 {
            navigate(&u, s.hwnd, &a.page);
            std::thread::sleep(Duration::from_millis(500));
            log.line(format!("perf: measuring Task Manager for {} s at {rate_ms} ms", a.seconds));
            tm_steady = measure(&s.tm, Duration::from_secs(10), window, rate_ms);
            log.line(format!("perf: Task Manager {tm_steady}"));
        }
        close_session(s, log);
        std::thread::sleep(Duration::from_secs(2));
    }
    // tmcli: startup to the first complete JSON snapshot, then steady-state sampling with the
    // default views built every tick.
    let exe = exe_dir().join("tmcli.exe");
    let mut cli_startups = Vec::new();
    for run in 0..3 {
        let t0 = Instant::now();
        let out = Command::new(&exe).args(["show", "--samples", "1", "--compact", "--tab", "processes", "--tab", "details"]).output().map_err(|e| e.to_string())?;
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        cli_startups.push(json!({ "run": run, "first_snapshot_ms": ms, "bytes": out.stdout.len() }));
    }
    let rate_name = match a.rate {
        tm_settings::RefreshRate::High => "high",
        tm_settings::RefreshRate::Low => "low",
        _ => "normal",
    };
    let mut child = Command::new(&exe)
        .args(["run", "--rate", rate_name, "--seconds", &(a.seconds + 12).to_string()])
        .stdout(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let p = Proc::open(child.id()).ok_or("open tmcli")?;
    let cli_steady = measure(&p, Duration::from_secs(10), window, rate_ms);
    let _ = child.wait();
    log.line(format!("perf: tmcli {cli_steady}"));
    Ok(json!({
        "rate_ms": rate_ms,
        "taskmgr": { "startup": startups, "steady": tm_steady, "page": a.page, "note": "full app, window maximized" },
        "tmcli": { "startup": cli_startups, "steady": cli_steady, "note": "data collection plus Processes/Details view building every tick, no UI" },
    }))
}

/// The clone: startup (window visible, first XAML frame, populated grid from taskman.log's
/// STARTUP line, all relative to process creation) over several launches, then steady-state
/// cost on the maximized Processes page. Runs unelevated (the clone doesn't auto-elevate).
fn cmd_perf_clone(a: &Args, log: &mut Log) -> Result<Value, String> {
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, ShowWindow, SW_MAXIMIZE, WM_CLOSE};
    let rate_ms = tm_settings::RefreshRate::to_json(a.rate);
    let exe = exe_dir().join("taskman.exe");
    let dir = a.out.join("clone");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let settings = dir.join("settings.json");
    // DefaultStartPage: index in the navigation order (0 Processes, 1 Performance).
    let start_page = if a.page == "performance" { 1 } else { 0 };
    let rate_json = serde_json::json!({ "RefreshRate": rate_ms, "DefaultStartPage": start_page });
    std::fs::write(&settings, serde_json::to_vec(&rate_json).unwrap()).map_err(|e| e.to_string())?;
    let launch = |logf: &Path| -> Result<(taskmgr::Proc, Instant), String> {
        let mut cmd: Vec<u16> = format!("\"{}\" --settings \"{}\" --log \"{}\"", exe.display(), settings.display(), logf.display()).encode_utf16().chain(Some(0)).collect();
        let si = windows::Win32::System::Threading::STARTUPINFOW { cb: std::mem::size_of::<windows::Win32::System::Threading::STARTUPINFOW>() as u32, ..Default::default() };
        let mut pi = windows::Win32::System::Threading::PROCESS_INFORMATION::default();
        let t0 = Instant::now();
        unsafe {
            windows::Win32::System::Threading::CreateProcessW(
                windows::core::PCWSTR::null(),
                Some(windows::core::PWSTR(cmd.as_mut_ptr())),
                None,
                None,
                false,
                windows::Win32::System::Threading::PROCESS_CREATION_FLAGS(0),
                None,
                windows::core::PCWSTR::null(),
                &si,
                &mut pi,
            )
            .map_err(|e| e.to_string())?;
            let _ = windows::Win32::Foundation::CloseHandle(pi.hThread);
        }
        Ok((taskmgr::Proc { pid: pi.dwProcessId, handle: pi.hProcess }, t0))
    };
    let close = |p: &taskmgr::Proc, h: windows::Win32::Foundation::HWND| {
        unsafe {
            let _ = PostMessageW(Some(h), WM_CLOSE, windows::Win32::Foundation::WPARAM(0), windows::Win32::Foundation::LPARAM(0));
        }
        p.wait(10_000);
    };
    let mut startups = Vec::new();
    for run in 0..5 {
        let logf = dir.join(format!("startup-{run}.log"));
        let _ = std::fs::remove_file(&logf);
        let (p, t0) = launch(&logf)?;
        let h = taskmgr::wait_window_class(p.pid, "TaskmanWindow", Duration::from_secs(20)).ok_or("taskman window did not appear")?;
        let window_ms = t0.elapsed().as_secs_f64() * 1e3;
        let mut line = None;
        let tw = Instant::now();
        while tw.elapsed() < Duration::from_secs(20) && line.is_none() {
            line = std::fs::read_to_string(&logf).ok().and_then(|t| t.lines().find(|l| l.contains("STARTUP")).map(str::to_string));
            std::thread::sleep(Duration::from_millis(20));
        }
        let num = |k: &str| line.as_deref().and_then(|l| l.split(k).nth(1)).and_then(|r| r.split_whitespace().next()).and_then(|v| v.parse::<f64>().ok());
        let (ff, pop) = (num("first_frame_ms="), num("populated_ms="));
        log.line(format!("perf-clone: run {run}: window {window_ms:.0} ms, first frame {ff:?} ms, populated grid {pop:?} ms"));
        startups.push(json!({ "run": run, "window_ms": window_ms, "first_frame_ms": ff, "populated_grid_ms": pop }));
        close(&p, h);
        std::thread::sleep(Duration::from_secs(2));
    }
    let logf = dir.join("steady.log");
    let (p, _) = launch(&logf)?;
    let h = taskmgr::wait_window_class(p.pid, "TaskmanWindow", Duration::from_secs(20)).ok_or("taskman window did not appear")?;
    unsafe {
        let _ = ShowWindow(h, SW_MAXIMIZE);
    }
    log.line(format!("perf-clone: measuring taskman for {} s at {rate_ms} ms", a.seconds));
    let steady = measure(&p, Duration::from_secs(10), Duration::from_secs(a.seconds), rate_ms);
    log.line(format!("perf-clone: taskman {steady}"));
    close(&p, h);
    let exit = p.exit_code();
    Ok(json!({
        "rate_ms": rate_ms,
        "elevated": tm_data::collector::is_elevated(),
        "taskman": { "startup": startups, "steady": steady, "exit_code": exit, "page": a.page, "note": "clone, window maximized for the steady-state window" },
    }))
}

fn read_grid_quick(u: &uia::Uia, hwnd: windows::Win32::Foundation::HWND) -> Result<(usize, ()), String> {
    let root = u.element_from_hwnd(hwnd).map_err(|e| e.to_string())?;
    let (n, _) = u.snapshot(&root).map_err(|e| e.to_string())?;
    let g = grid::extract(&n);
    Ok((g.rows.iter().filter(|r| !r.is_section_header).count(), ()))
}

fn clone_args(a: &Args) -> Args {
    Args {
        cmd: a.cmd.clone(),
        rate: a.rate,
        ticks: a.ticks,
        tabs: a.tabs.clone(),
        out: a.out.clone(),
        attach: a.attach,
        seconds: a.seconds,
        threshold: a.threshold,
        disk_load_mbps: a.disk_load_mbps,
        dir: a.dir.clone(),
        page: a.page.clone(),
    }
}

fn run_numbers(a: &Args, log: &mut Log, name: &str) -> Result<(), String> {
    let cap = cmd_numbers(a, log)?;
    write_json(&a.out.join(format!("capture-{name}.json")), &cap);
    let (reps, md) = compare_capture(&cap);
    std::fs::write(a.out.join(format!("report-{name}.md")), &md).map_err(|e| e.to_string())?;
    write_json(&a.out.join(format!("report-{name}.json")), &serde_json::to_value(&reps).unwrap());
    log.line(format!("wrote report-{name}.md"));
    Ok(())
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    match raw.first().map(String::as_str) {
        Some("uia") => return inspect::cmd_uia(&raw[1..]),
        Some("keys") => return inspect::cmd_keys(&raw[1..]),
        Some("lists") => return inspect::cmd_lists(&raw[1..]),
        Some("page") => return page::cmd_page(&raw[1..]),
        Some("test-service") => return testsvc::run(),
        _ => {}
    }
    let a = parse();
    if a.cmd == "help" || a.cmd == "--help" || a.cmd == "-h" {
        eprintln!("{}", include_str!("usage.txt"));
        return;
    }
    if a.cmd == "compare" {
        let dir = a.dir.clone().unwrap_or_else(|| a.out.clone());
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if let Some(name) = n.strip_prefix("capture-").and_then(|s| s.strip_suffix(".json")) {
                let cap: Value = serde_json::from_slice(&std::fs::read(e.path()).unwrap()).unwrap();
                let (reps, md) = compare_capture(&cap);
                let _ = std::fs::write(dir.join(format!("report-{name}.md")), &md);
                write_json(&dir.join(format!("report-{name}.json")), &serde_json::to_value(&reps).unwrap());
                println!("{}", md);
            }
        }
        return;
    }
    if a.cmd == "perf-clone" {
        std::fs::create_dir_all(&a.out).expect("create output directory");
        let mut log = Log { file: std::fs::File::create(a.out.join("log-clone.txt")).expect("log file") };
        match cmd_perf_clone(&a, &mut log) {
            Ok(v) => write_json(&a.out.join("perf-clone.json"), &v),
            Err(e) => {
                log.line(format!("perf-clone failed: {e}"));
                std::process::exit(1);
            }
        }
        return;
    }
    require_elevation();
    unsafe {
        let _ = windows::Win32::System::Console::SetConsoleCtrlHandler(Some(on_ctrl), true);
    }
    std::fs::create_dir_all(&a.out).expect("create output directory");
    let mut log = Log { file: std::fs::File::create(a.out.join("log.txt")).expect("log file") };
    log.line(format!("tm-parity {} -> {}", a.cmd, a.out.display()));
    log.line(format!("tmcli: {}", exe_dir().join("tmcli.exe").display()));
    let r = match a.cmd.as_str() {
        "numbers" => run_numbers(&a, &mut log, match a.rate {
            tm_settings::RefreshRate::High => "high",
            tm_settings::RefreshRate::Low => "low",
            _ => "normal",
        }),
        "dump" => cmd_dump(&a, &mut log),
        "perf" => cmd_perf(&a, &mut log).map(|v| write_json(&a.out.join("perf.json"), &v)),
        "all" => {
            let mut errs = Vec::new();
            if let Err(e) = cmd_dump(&a, &mut log) {
                errs.push(format!("dump: {e}"));
            }
            let low = Args { rate: tm_settings::RefreshRate::Low, ticks: 3, ..clone_args(&a) };
            if let Err(e) = run_numbers(&low, &mut log, "low") {
                errs.push(format!("numbers low: {e}"));
            }
            let normal = Args { rate: tm_settings::RefreshRate::Normal, ticks: 4, tabs: vec!["processes".into()], ..clone_args(&a) };
            if let Err(e) = run_numbers(&normal, &mut log, "normal") {
                errs.push(format!("numbers normal: {e}"));
            }
            let normal_load = Args { rate: tm_settings::RefreshRate::Normal, ticks: 4, tabs: vec!["processes".into()], disk_load_mbps: 32, ..clone_args(&a) };
            if let Err(e) = run_numbers(&normal_load, &mut log, "normal-diskload") {
                errs.push(format!("numbers normal-diskload: {e}"));
            }
            let high = Args { rate: tm_settings::RefreshRate::High, ticks: 4, tabs: vec!["processes".into()], disk_load_mbps: 32, ..clone_args(&a) };
            if let Err(e) = run_numbers(&high, &mut log, "high-diskload") {
                errs.push(format!("numbers high: {e}"));
            }
            let perf = Args { rate: tm_settings::RefreshRate::Normal, ..clone_args(&a) };
            match cmd_perf(&perf, &mut log) {
                Ok(v) => write_json(&a.out.join("perf.json"), &v),
                Err(e) => errs.push(format!("perf: {e}")),
            }
            if errs.is_empty() {
                Ok(())
            } else {
                Err(errs.join("; "))
            }
        }
        other => Err(format!("unknown command {other}")),
    };
    match r {
        Ok(()) => log.line(format!("done. Output in {}", a.out.display())),
        Err(e) => {
            log.line(format!("FAILED: {e}"));
            std::process::exit(1);
        }
    }
}
