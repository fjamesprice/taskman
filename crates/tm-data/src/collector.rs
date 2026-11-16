//! One synchronous sample of everything, in the order the real refresh tick does it.
//!
//! Timing follows the original exactly, because the numbers depend on it:
//! - DataLayer CPU: `elapsed = end_of_this_update - start_of_previous_update`
//!   (`ProcessDataSource3::UpdateProcessInformationList`), KUSER time.
//! - RUM rates: `CRUMHelper::StartCycle` divisor = interval rounded to whole seconds, min 1.
//!   The clone divides by the actual interval instead (Known bug fix), and also keeps the
//!   original value so the harness can check the bug model against the real app.
//! - Cycle column: TSC delta from the collecting thread's `ThreadCycleTime`.

use crate::cpu::{self, CpuResourceUsage, ProcTimes, ProcessorPcw, PID_SYSTEM_INTERRUPTS, PID_TRANSIENT};
use crate::disk::{self, DiskCollector};
use crate::features::Features;
use crate::gpu::{GpuCollector, GpuSystem};
use crate::gpuinfo::GpuMonitor;
use crate::memory::MemoryCollector;
use crate::network::{AdapterCollector, NetworkSystem, SrumThread};
use crate::procinfo::{self, DynamicInfo, OwnedHandle, StaticInfo};
use crate::snapshot::{Process, Snapshot, SystemCpu, Totals};
use std::collections::HashMap;
use std::sync::Arc;
use tm_sys::kuser;
use tm_sys::spi::ProcessBuffer;

#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// Query handle-based attributes (image path, user, version info, ...).
    pub static_info: bool,
    /// Refresh priority, GDI/USER objects and power throttling every sample.
    pub dynamic_info: bool,
    pub gpu: bool,
    /// Open the GPU query at the second sample instead of in `new` (the UI uses this so the
    /// first snapshot arrives ~140 ms sooner; GPU values then start one sample later).
    pub defer_gpu: bool,
    pub windows: bool,
    pub network: bool,
    pub disks: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options { static_info: true, dynamic_info: true, gpu: true, defer_gpu: false, windows: true, network: true, disks: true }
    }
}

struct ProcState {
    seen: u64,
    /// KernelTime + UserTime at the previous sample (DataLayer merge, PDU+0x90).
    prev_time: Option<i64>,
    prev_cycle: u64,
    prev_ws_kb: u64,
    prev_pf: u32,
    disk_prev: u64,
    disk_bps_original: f64,
    disk_bps: f64,
    net_prev: u64,
    net_bps_original: f64,
    net_bps: f64,
    net_prev_time: i64,
    handle: Option<procinfo::ProcHandle>,
    info: Arc<StaticInfo>,
    dynamic: DynamicInfo,
}

pub struct Collector {
    pub features: Features,
    pub opts: Options,
    pub logical: u32,
    pub is_admin: bool,
    seq: u64,
    spi: ProcessBuffer,
    pcw: Option<ProcessorPcw>,
    procs: HashMap<(u32, i64), ProcState>,
    // DataLayer timing
    prev_start: i64,
    /// The previous refresh's `ActiveProcessesCpuUtilization` (the clone's header total), which
    /// `WdcCpuMonitor::Query` reads as this refresh's CPU utilization.
    prev_cpu_total: f64,
    // WdcProcessMonitor timing
    prev_t0: i64,
    prev_tsc0: u64,
    pid1_prev_cycle: u64,
    // RUM timing
    rum_last: i64,
    net_last_ready: i64,
    sys_net_bps_original: f64,
    sys_net_bps: f64,
    // new CPU path
    sppi_buf: Vec<tm_sys::sysinfo::SystemProcessorPerformanceInformation>,
    sys_prev: Option<CpuResourceUsage>,
    memory: MemoryCollector,
    disks: Option<DiskCollector>,
    adapters: AdapterCollector,
    srum: Option<SrumThread>,
    gpu: Option<GpuCollector>,
    /// The adapters of Performance > GPU (DXCore), created with the PDH collector.
    gpu_monitor: Option<GpuMonitor>,
    gpu_pending: bool,
    times_buf: Vec<ProcTimes>,
    /// (service name -> pid) at the previous sample; None before the first sample.
    service_pids: Option<HashMap<String, u32>>,
    services_started: std::collections::HashSet<String>,
    keys_buf: Vec<(u32, i64)>,
    cpu_buf: Vec<cpu::CpuResult>,
    boot_time: i64,
}

pub fn is_elevated() -> bool {
    use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = Default::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let tok = OwnedHandle(tok);
        let mut el = TOKEN_ELEVATION::default();
        let mut ret = 0;
        GetTokenInformation(tok.0, TokenElevation, Some(&mut el as *mut _ as *mut _), 4, &mut ret).is_ok() && el.TokenIsElevated != 0
    }
}

/// Whether the navigation pane shows "Run as administrator" / "Administrator mode". The original
/// shows either only with feature 46471475 on and Administrator Protection ("shadow admin",
/// feature 60288851) enabled in the local security policy, i.e. `RtlQueryElevationFlags` bits
/// 0x18 == 0x10 (`NavigationControl::get_IsRunAsAdminMenuVisible` 0x1402620a0,
/// `LUAIsShadowAdminEnabled` 0x140287078); both items stay collapsed otherwise, elevated or not.
pub fn admin_menu_items_shown() -> bool {
    use tm_sys::feature::{configured_state, ConfiguredState};
    let on = |id| configured_state(id) != ConfiguredState::Disabled;
    if !on(46471475) || !on(60288851) {
        return false;
    }
    let mut flags = 0u32;
    let st = unsafe { tm_sys::nt::RtlQueryElevationFlags(&mut flags) };
    tm_sys::nt::nt_success(st) && flags & 0x18 == 0x10
}

/// Enables SeDebugPrivilege when the token has it (elevated), as Taskmgr does
/// (`AdjustTokenPrivileges` + `LookupPrivilegeValueW` imports, "SeDebugPrivilege" string).
pub fn enable_debug_privilege() -> bool {
    use windows::core::w;
    use windows::Win32::Security::{AdjustTokenPrivileges, LookupPrivilegeValueW, LUID_AND_ATTRIBUTES, SE_PRIVILEGE_ENABLED, TOKEN_ADJUST_PRIVILEGES, TOKEN_PRIVILEGES, TOKEN_QUERY};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = Default::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut tok).is_err() {
            return false;
        }
        let tok = OwnedHandle(tok);
        let mut luid = Default::default();
        if LookupPrivilegeValueW(None, w!("SeDebugPrivilege"), &mut luid).is_err() {
            return false;
        }
        let tp = TOKEN_PRIVILEGES { PrivilegeCount: 1, Privileges: [LUID_AND_ATTRIBUTES { Luid: luid, Attributes: SE_PRIVILEGE_ENABLED }] };
        AdjustTokenPrivileges(tok.0, false, Some(&tp), 0, None, None).is_ok() && windows::Win32::Foundation::GetLastError().0 == 0
    }
}

fn thread_cpu_100ns() -> i64 {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let (mut a, mut b, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        let _ = GetThreadTimes(GetCurrentThread(), &mut a, &mut b, &mut k, &mut u);
    }
    let f = |t: FILETIME| ((t.dwHighDateTime as i64) << 32) | t.dwLowDateTime as i64;
    f(k) + f(u)
}

/// Opens and queries new processes on up to 4 threads (each with COM initialized, as the app
/// name lookups need it). Small batches stay on the calling thread.
fn query_static_parallel(keys: &[(u32, i64)]) -> HashMap<(u32, i64), (Option<procinfo::ProcHandle>, StaticInfo)> {
    let one = |&(pid, ct): &(u32, i64)| {
        let handle = if pid > 4 { procinfo::open_process(pid) } else { None };
        let info = procinfo::query_static_pid(pid, handle.as_ref());
        ((pid, ct), (handle, info))
    };
    if keys.len() < 16 {
        return keys.iter().map(one).collect();
    }
    // Four workers: most of the gain (330 -> ~190 ms for the first sample here) without the
    // extra shell and thread-pool threads that wider fan-out leaves behind for a minute.
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 4);
    // Work-stealing over a shared index: a few packaged apps cost far more than the rest.
    let next = std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|s| {
        let handles: Vec<_> = (0..workers)
            .map(|_| {
                s.spawn(|| {
                    unsafe {
                        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
                    }
                    let mut r = Vec::new();
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(k) = keys.get(i) else { break };
                        r.push(one(k));
                    }
                    unsafe { windows::Win32::System::Com::CoUninitialize() };
                    r
                })
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    })
}

impl Collector {
    pub fn new(features: Features, opts: Options) -> Self {
        unsafe {
            // COM for the shell app names (SHCreateItemFromParsingName) on the collector thread.
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let is_admin = is_elevated();
        if is_admin {
            enable_debug_privilege();
        }
        let boot_time = kuser::system_time() - unsafe { windows::Win32::System::SystemInformation::GetTickCount64() } as i64 * 10_000;
        let pcw = ProcessorPcw::new();
        let memory = MemoryCollector::new();
        let disks = if opts.disks { Some(DiskCollector::new()) } else { None };
        let srum = if opts.network { Some(SrumThread::start(is_admin)) } else { None };
        // The GPU collector (PDH "GPU Engine" query, ~140 ms to open) is created at the start of
        // the second sample, so the first snapshot, which the UI waits for, doesn't pay for it.
        let gpu = if opts.gpu && !opts.defer_gpu { GpuCollector::new() } else { None };
        // The adapters themselves (DXCore, ~10 ms) are there from the first sample, as the
        // original's sidebar has its GPU entries from the start.
        let gpu_monitor = if opts.gpu { GpuMonitor::new(features.npu.enabled) } else { None };
        Collector {
            features,
            opts,
            logical: cpu::logical_processor_count(),
            is_admin,
            seq: 0,
            spi: ProcessBuffer::new(),
            pcw,
            procs: HashMap::with_capacity(512),
            prev_start: 0,
            prev_cpu_total: 0.0,
            prev_t0: 0,
            prev_tsc0: 0,
            pid1_prev_cycle: 0,
            rum_last: 0,
            net_last_ready: 0,
            sys_net_bps_original: 0.0,
            sys_net_bps: 0.0,
            sppi_buf: Vec::new(),
            sys_prev: None,
            memory,
            disks,
            adapters: AdapterCollector::new(),
            srum,
            gpu,
            gpu_monitor,
            gpu_pending: opts.gpu && opts.defer_gpu,
            times_buf: Vec::new(),
            service_pids: None,
            services_started: Default::default(),
            keys_buf: Vec::new(),
            cpu_buf: Vec::new(),
            boot_time,
        }
    }

    pub fn sample(&mut self) -> Snapshot {
        let wall0 = std::time::Instant::now();
        let mut phases: Vec<(std::borrow::Cow<'static, str>, u32)> = Vec::with_capacity(12);
        let mut mark = wall0;
        let mut phase = |name: &'static str| {
            let now = std::time::Instant::now();
            phases.push((std::borrow::Cow::Borrowed(name), (now - mark).as_micros() as u32));
            mark = now;
        };
        let cpu0 = thread_cpu_100ns();
        self.seq += 1;
        let seq = self.seq;

        // CRUMHelper::StartCycle
        let rum_now = kuser::system_time();
        let mut rum_div_s = 1u64;
        let mut rum_elapsed_s = 0.0f64;
        if self.rum_last != 0 && self.rum_last <= rum_now {
            let d = (rum_now - self.rum_last) as u64 + 5_000_000;
            rum_div_s = if d < 10_000_000 { 1 } else { d / 10_000_000 };
            rum_elapsed_s = (rum_now - self.rum_last) as f64 / 1e7;
        }
        let first_rum = self.rum_last == 0;
        self.rum_last = rum_now;

        // ProcessDataSource3 / WdcProcessMonitor::Update
        let start = kuser::system_time();
        let tsc0 = tm_sys::nt::current_thread_tsc();
        let _ = self.spi.query();
        let pid1_cycle = cpu::dpc_isr_cycle_time();
        let t1 = kuser::system_time();
        let tsc1 = tm_sys::nt::current_thread_tsc();
        let tsc_delta = if self.prev_tsc0 != 0 && tsc1 != 0 && self.prev_tsc0 <= tsc1 { tsc1 - self.prev_tsc0 } else { 0 };
        let _time_delta = if self.prev_t0 != 0 { t1 - self.prev_t0 } else { 0 };
        self.prev_t0 = start;
        self.prev_tsc0 = tsc0;

        phase("spi");
        let pcw_ok = self.pcw.as_mut().map(|p| p.collect()).unwrap_or(false);
        let fs_bytes = self.disks.as_mut().map(|d| d.fs_bytes()).unwrap_or(0);
        let sys_now = if self.features.new_cpu_path.enabled { cpu::system_resource_usage(&mut self.sppi_buf) } else { None };

        phase("pcw+fs+sppi");
        // Network: StartCycle under the RUM lock.
        let mut net_this_cycle = false;
        let mut net_snapshot: Option<HashMap<u32, u64>> = None;
        let (mut srum_callbacks, mut srum_error) = (0, None);
        if let Some(s) = &self.srum {
            let mut g = s.shared.lock().unwrap();
            srum_callbacks = g.callbacks;
            srum_error = g.error;
            net_this_cycle = g.net_ready;
            g.net_ready = false;
            if net_this_cycle {
                let sys_bytes = std::mem::take(&mut g.sys_bytes);
                self.sys_net_bps_original = sys_bytes as f64 / rum_div_s as f64;
                let dt = if self.net_last_ready != 0 { (rum_now - self.net_last_ready) as f64 / 1e7 } else { 0.0 };
                self.sys_net_bps = if dt > 0.0 { sys_bytes as f64 / dt } else { 0.0 };
                net_snapshot = Some(g.net_cum.clone());
            }
        }
        let net_dt = if net_this_cycle && self.net_last_ready != 0 { (rum_now - self.net_last_ready) as f64 / 1e7 } else { 0.0 };
        if net_this_cycle {
            self.net_last_ready = rum_now;
        }

        // Parse the process list and merge with the previous sample.
        let mut keys = std::mem::take(&mut self.keys_buf);
        let mut times = std::mem::take(&mut self.times_buf);
        keys.clear();
        times.clear();
        let mut out: Vec<Process> = Vec::with_capacity(self.procs.len() + 2);
        let (mut thread_count, mut handle_count) = (0u32, 0u32);
        let opts = self.opts;
        // Static info (open the process, image path, version resource, package, token) is the
        // slow part of a sample for new processes: ~0.8 ms each, ~330 ms for the first sample.
        // Query the new ones on worker threads first; the merge below then only inserts.
        let mut fresh: HashMap<(u32, i64), (Option<procinfo::ProcHandle>, StaticInfo)> = HashMap::new();
        if opts.static_info {
            let new: Vec<(u32, i64)> = self
                .spi
                .iter()
                .map(|e| (e.pid(), e.spi.create_time))
                .filter(|k| k.0 < 0xFFFF_FFFE && !self.procs.contains_key(k))
                .collect();
            fresh = query_static_parallel(&new);
        }
        for e in self.spi.iter() {
            let spi = e.spi;
            let pid = e.pid();
            if pid >= 0xFFFF_FFFE {
                continue;
            }
            let key = (pid, spi.create_time);
            let time = spi.kernel_time + spi.user_time;
            let st = self.procs.entry(key).or_insert_with(|| {
                let (handle, info) = fresh.remove(&key).unwrap_or_default();
                ProcState {
                    seen: 0,
                    prev_time: None,
                    prev_cycle: 0,
                    prev_ws_kb: 0,
                    prev_pf: 0,
                    disk_prev: 0,
                    disk_bps_original: 0.0,
                    disk_bps: 0.0,
                    net_prev: 0,
                    net_bps_original: 0.0,
                    net_bps: 0.0,
                    net_prev_time: 0,
                    handle,
                    info: Arc::new(info),
                    dynamic: DynamicInfo::default(),
                }
            });
            let first = st.seen == 0;
            st.seen = seq;
            keys.push(key);
            times.push(ProcTimes { pid, create_time: spi.create_time, time, prev: st.prev_time });

            // Cycle column
            let cycle = cpu::calc_processor_cycle(st.prev_cycle, spi.cycle_time, tsc_delta, self.logical);
            st.prev_cycle = spi.cycle_time;

            // Memory
            let ws_kb = (spi.working_set_size >> 10) as u64;
            let ws_delta = if first { 0 } else { (ws_kb as i64).checked_sub(st.prev_ws_kb as i64).unwrap_or(0) };
            st.prev_ws_kb = ws_kb;
            let pf_delta = if first { 0 } else { spi.page_fault_count.wrapping_sub(st.prev_pf) };
            st.prev_pf = spi.page_fault_count;

            // Disk (CRUMHelper Pass1): SPI extension BytesRead + BytesWritten.
            let disk_cum = e.ext.map(|x| x.bytes_read + x.bytes_written).unwrap_or(0);
            if pid != PID_SYSTEM_INTERRUPTS {
                let delta = if st.disk_prev == 0 || disk_cum <= st.disk_prev { 0 } else { disk_cum - st.disk_prev };
                st.disk_bps_original = (delta / rum_div_s) as f64;
                st.disk_bps = if rum_elapsed_s > 0.0 { delta as f64 / rum_elapsed_s } else { 0.0 };
                st.disk_prev = disk_cum;
            }

            // Network (Pass1, only on cycles with new SRUM data)
            if let Some(snap) = &net_snapshot {
                let cum = snap.get(&pid).copied().unwrap_or(0);
                let delta = if st.net_prev == 0 || cum <= st.net_prev { 0 } else { cum - st.net_prev };
                st.net_bps_original = (delta / rum_div_s) as f64;
                st.net_bps = if net_dt > 0.0 && st.net_prev != 0 { delta as f64 / net_dt } else { 0.0 };
                st.net_prev = cum;
                st.net_prev_time = rum_now;
            }

            if opts.dynamic_info {
                if let Some(h) = &st.handle {
                    st.dynamic = procinfo::query_dynamic(&h.h);
                }
            }

            thread_count += spi.number_of_threads;
            handle_count += spi.handle_count;
            let ext = e.ext;
            out.push(Process {
                pid,
                parent_pid: e.parent_pid(),
                create_time: spi.create_time,
                name: String::from_utf16_lossy(e.image_name()),
                synthetic: false,
                session_id: spi.session_id,
                job_object_id: ext.map(|x| x.job_object_id).unwrap_or(0),
                classification: ext.map(|x| x.classification()).unwrap_or(0),
                base_priority: spi.base_priority,
                threads: spi.number_of_threads,
                handles: spi.handle_count,
                suspended: e.all_threads_suspended(),
                background_moderated: ext.map(|x| x.background_activity_moderated()).unwrap_or(false),
                cpu: 0.0,
                cpu_original: 0.0,
                cpu_utility: 0.0,
                cpu_time: time,
                cycle,
                working_set: spi.working_set_size as u64,
                peak_working_set: spi.peak_working_set_size as u64,
                working_set_delta_kb: ws_delta,
                private_working_set: spi.working_set_private_size,
                commit: spi.private_page_count as u64,
                paged_pool: spi.quota_paged_pool_usage as u64,
                nonpaged_pool: spi.quota_non_paged_pool_usage as u64,
                page_faults: spi.page_fault_count,
                page_fault_delta: pf_delta,
                io_reads: spi.read_operation_count,
                io_writes: spi.write_operation_count,
                io_other: spi.other_operation_count,
                io_read_bytes: spi.read_transfer_count,
                io_write_bytes: spi.write_transfer_count,
                io_other_bytes: spi.other_transfer_count,
                disk_bps: st.disk_bps,
                disk_bps_original: st.disk_bps_original,
                net_bps: st.net_bps,
                net_bps_original: st.net_bps_original,
                gpu: None,
                npu: None,
                info: st.info.clone(),
                dynamic: st.dynamic,
                user: String::new(),
            });
        }
        phase("parse+procinfo");
        // DataLayer merge: remember this sample's times for the next interval.
        for (k, t) in keys.iter().zip(times.iter()) {
            if let Some(st) = self.procs.get_mut(k) {
                st.prev_time = Some(t.time);
            }
        }
        self.procs.retain(|_, s| s.seen == seq);
        let end = kuser::system_time();
        let elapsed = if self.prev_start != 0 { end - self.prev_start } else { 0 };
        self.prev_start = start;

        // CPU
        let dpc = if pcw_ok { self.pcw.as_ref().map(cpu::dpc_isr).unwrap_or_default() } else { Default::default() };
        let pcw_elapsed = self.pcw.as_ref().map(|p| p.duration()).unwrap_or(0);
        let synthetic_pid1 = self.features.synthetic_pid1.enabled;
        let (pid1_clone, pid1_original, total_original);
        let mut transient = None;
        if !self.features.new_cpu_path.enabled {
            let (pid1, total) = cpu::old_path(&times, elapsed, self.logical, if synthetic_pid1 { Some(dpc.original_ticks) } else { None }, dpc.max_utility, &mut self.cpu_buf);
            for (p, r) in out.iter_mut().zip(self.cpu_buf.iter()) {
                p.cpu = r.utilization;
                p.cpu_original = r.utilization;
                p.cpu_utility = r.utility;
            }
            pid1_original = pid1.unwrap_or_default();
            total_original = total;
            // Clone: System interrupts from PCW DPC + interrupt time, always (Known bugs 2, 3).
            let el = if elapsed > 0 { elapsed } else { pcw_elapsed };
            let util = if el > 0 { (dpc.fixed_ticks as i64).min(el) as f64 / el as f64 * 100.0 } else { 0.0 };
            pid1_clone = cpu::CpuResult { utilization: util, utility: util * dpc.max_utility / 100.0 };
        } else {
            let r = match (&self.sys_prev, &sys_now) {
                (Some(p), Some(c)) => cpu::new_path(p, c, &times),
                _ => None,
            };
            let r = r.unwrap_or_default();
            let mut total = 0.0;
            for p in out.iter_mut() {
                p.cpu = r.per_process.get(&(p.pid, p.create_time)).copied().unwrap_or(0.0);
                p.cpu_original = p.cpu;
                if p.pid != 0 {
                    total += p.cpu;
                }
            }
            pid1_original = cpu::CpuResult { utilization: r.dpc_isr, utility: 0.0 };
            pid1_clone = pid1_original;
            total_original = total + r.dpc_isr;
            transient = Some(r.transient);
        }
        if sys_now.is_some() {
            self.sys_prev = sys_now;
        }
        self.keys_buf = keys;
        self.times_buf = times;

        // Synthetic rows. Taskmgr always feeds a fake PID 1 entry (Cycle = DPC+ISR cycles).
        let pid1_cycle_pct = cpu::calc_processor_cycle(self.pid1_prev_cycle, pid1_cycle, tsc_delta, self.logical);
        self.pid1_prev_cycle = pid1_cycle;
        out.push(Process {
            pid: PID_SYSTEM_INTERRUPTS,
            name: "System interrupts".into(),
            synthetic: true,
            cpu: pid1_clone.utilization,
            cpu_original: pid1_original.utilization,
            cpu_utility: pid1_clone.utility,
            cycle: pid1_cycle_pct,
            info: Arc::new(StaticInfo::default()),
            ..Default::default()
        });
        if let Some(t) = transient {
            out.push(Process { pid: PID_TRANSIENT, name: "Transient processes".into(), synthetic: true, cpu: t, cpu_original: t, info: Arc::new(StaticInfo::default()), ..Default::default() });
        }

        phase("cpu");
        // Disks and the System process's non-file-system disk traffic.
        let disks = self.disks.as_mut().map(|d| d.sample()).unwrap_or_default();
        let overall_bps = disk::overall_read_write_bps(&disks);
        if let Some(sys) = out.iter_mut().find(|p| p.pid == 4) {
            // Original: bytes/s of the physical disks minus FS bytes of the interval.
            let extra = overall_bps - fs_bytes as f64;
            if extra > 0.0 {
                sys.disk_bps_original += extra.trunc();
            }
            // Clone: both terms per second over the same interval.
            if rum_elapsed_s > 0.0 {
                let extra = overall_bps - fs_bytes as f64 / rum_elapsed_s;
                if extra > 0.0 {
                    sys.disk_bps += extra;
                }
            }
        }
        if first_rum {
            for p in out.iter_mut() {
                p.disk_bps = 0.0;
                p.disk_bps_original = 0.0;
            }
        }

        phase("disks");
        // GPU
        if self.gpu_pending && seq > 1 {
            self.gpu_pending = false;
            self.gpu = GpuCollector::new();
        }
        let mut gpu = if let Some(g) = self.gpu.as_mut() {
            let mon = self.gpu_monitor.as_ref();
            let u = g.sample(&|luid| mon.and_then(|m| m.hw_type(luid)), &|luid, phys, eng| mon.and_then(|m| m.engine_label(luid, phys, eng)), self.features.npu.enabled);
            for p in out.iter_mut() {
                p.gpu = u.gpu.get(&p.pid).cloned();
                p.npu = u.npu.get(&p.pid).cloned();
            }
            phase("gpu-pdh");
            let adapters = self.gpu_monitor.as_mut().map(|m| m.sample(&u.sums)).unwrap_or_default();
            GpuSystem { adapters, available: true, ..Default::default() }
        } else {
            let adapters = self.gpu_monitor.as_mut().map(|m| m.sample(&Default::default())).unwrap_or_default();
            GpuSystem { adapters, ..Default::default() }
        };
        // WdcGpuMonitor::UpdateGpuHeaders: with feature 56966776, whether a visible NPU or
        // compute accelerator is there (the list holds only visible adapters).
        gpu.has_npu = self.features.npu.enabled && gpu.adapters.iter().any(|a| a.hw_type == 1);

        phase("gpu");
        // User names
        for p in out.iter_mut() {
            p.user = p.info.user.clone();
        }

        let memory = self.memory.sample();
        let mut network = NetworkSystem { adapters: self.adapters.sample(rum_now), ..Default::default() };
        network.sys_bps_original = self.sys_net_bps_original;
        network.sys_bps = self.sys_net_bps;
        network.srum_callbacks = srum_callbacks;
        network.srum_error = srum_error;
        phase("memory+adapters");
        let windows = if self.opts.windows { crate::windows::enumerate() } else { Vec::new() };
        phase("windows");
        let mut services = if self.opts.windows { crate::services::running() } else { Vec::new() };
        if let Some(prev) = &self.service_pids {
            for s in &services {
                if prev.get(&s.name) != Some(&s.pid) {
                    self.services_started.insert(s.name.clone());
                }
            }
        }
        self.service_pids = Some(services.iter().map(|s| (s.name.clone(), s.pid)).collect());
        for s in services.iter_mut() {
            s.started_since_launch = self.services_started.contains(&s.name);
        }
        phase("services");
        let all_services = if crate::services::all_wanted() { crate::services::all() } else { Vec::new() };
        phase("all services");
        let sessions = if crate::sessions::wanted() { crate::sessions::enumerate() } else { Vec::new() };
        phase("sessions");
        let startup = if crate::startup::wanted() { Some(crate::startup::current()) } else { None };
        phase("startup");
        let app_history = if crate::apphistory::wanted() { crate::apphistory::current() } else { None };

        let mut sys_cpu = SystemCpu::default();
        if let Some(p) = &self.pcw {
            let v = cpu::cpu_monitor_values(p);
            sys_cpu.utilization = v.utilization;
            sys_cpu.pcw_busy = v.utilization;
            sys_cpu.kernel = v.kernel;
            sys_cpu.speed_ghz = v.speed_ghz;
            sys_cpu.per_cpu = v.per_cpu;
            sys_cpu.per_node = v.per_node;
            sys_cpu.processor_utility = dpc.max_utility;
            if pcw_elapsed > 0 {
                sys_cpu.dpc_isr_pct = dpc.fixed_ticks as f64 / pcw_elapsed as f64 * 100.0;
            }
        }
        sys_cpu.process_count = out.iter().filter(|p| !p.synthetic).count() as u32;
        sys_cpu.thread_count = thread_count;
        sys_cpu.handle_count = handle_count;
        sys_cpu.uptime_100ns = rum_now - self.boot_time;

        let total_clone: f64 = out.iter().filter(|p| p.pid != 0 && p.pid != PID_TRANSIENT).map(|p| p.cpu).sum::<f64>()
            + if self.features.new_cpu_path.enabled { transient.unwrap_or(0.0) } else { 0.0 };
        // WdcCpuMonitor::Query with 59416109 off: the CPU history slot (the chart, the Utilization
        // text and the sidebar) takes the DataLayer's ActiveProcessesCpuUtilization, not the PCW
        // busy % that UpdateQuery_BeforeCpuUtilization computes, and the DataLayer snapshot it
        // reads is the previous refresh's: under a scripted load the original shows each sample
        // 1.1 s after its interval ends (`re\scripts\loadtrace.py`, PLAN.md phase 4 item 17).
        // The clone's total includes System interrupts, as on the Processes header (Known bugs).
        if !self.features.new_cpu_path.enabled {
            sys_cpu.utilization = self.prev_cpu_total.min(100.0);
        }
        self.prev_cpu_total = total_clone;
        let net_link: u64 = network.adapters.iter().filter(|a| a.connected).map(|a| a.link_speed_bps).sum();
        let totals = Totals {
            cpu: total_clone,
            cpu_original: total_original,
            memory: (memory.memory_load as f64).min(100.0),
            disk: disk::overall_active_time(&disks),
            network: if net_link > 0 { (self.sys_net_bps_original * 100.0 / net_link as f64).min(100.0) } else { 0.0 },
            // WdcGpuMonitor::Query: the busiest adapter, clamped to 0-100; with feature 56966776
            // NPUs and compute accelerators count apart, as the NPU total.
            gpu: gpu.adapters.iter().filter(|a| !(self.features.npu.enabled && a.hw_type == 1)).map(|a| a.utilization).fold(0.0, f64::max).clamp(0.0, 100.0),
            npu: if self.features.npu.enabled { gpu.adapters.iter().filter(|a| a.hw_type == 1).map(|a| a.utilization).fold(0.0, f64::max).clamp(0.0, 100.0) } else { 0.0 },
        };

        Snapshot {
            seq,
            time: end,
            elapsed,
            rum_div_s,
            rum_elapsed_s,
            features: self.features,
            logical_processors: self.logical,
            is_admin: self.is_admin,
            processes: out,
            cpu: sys_cpu,
            memory,
            disks,
            network,
            gpu,
            windows,
            services,
            all_services,
            sessions,
            startup,
            app_history,
            totals,
            collect_cpu_100ns: thread_cpu_100ns() - cpu0,
            collect_wall_us: wall0.elapsed().as_micros() as u64,
            phases_us: phases,
        }
    }
}
