//! CPU math: the PCW "Processor Information" sampler shared by every consumer, the
//! DataLayer `CpuDataSource` per-process path (feature 59416109 off) and the
//! `RUMHelpers::CPU::ComputeUtilization` path (feature 59416109 on).
//! Formulas: `datalayer-cpu.md`, `taskmgr-exe.md` 1.1-1.7.

use std::collections::HashMap;
use tm_sys::pcw::{self, processor_information as pi};

/// One collected sample of every "Processor Information" instance.
#[derive(Clone, Default)]
pub struct PcwSample {
    /// Midpoint KUSER time of the collect call, 100 ns.
    pub t: i64,
    pub instances: Vec<PcwInstance>,
}

#[derive(Clone)]
pub struct PcwInstance {
    pub name: String,
    /// Raw counter values indexed by counter id (0..=34).
    pub v: [u64; 35],
}

impl PcwSample {
    pub fn total(&self) -> Option<&PcwInstance> {
        // PcwDataSource::Query keeps the last instance whose name has no digit.
        self.instances.iter().filter(|i| !i.name.bytes().any(|b| b.is_ascii_digit())).last()
    }
    pub fn instance(&self, name: &str) -> Option<&PcwInstance> {
        self.instances.iter().find(|i| i.name == name)
    }
}

/// One PCW query with the union of the DataLayer and `WdcCpuMonitor` counter masks. The real
/// app runs three queries over the same counter set; they read the same kernel counters, so
/// one query gives the same raw values at a third of the cost.
pub struct ProcessorPcw {
    q: pcw::Query,
    pub timer_res_max: u32,
    pub prev: PcwSample,
    pub cur: PcwSample,
    pub samples: u64,
}

impl ProcessorPcw {
    pub fn new() -> Option<Self> {
        let q = pcw::Query::new(pi::SET, "*", pi::MASK_DATALAYER | pi::MASK_CPU_MONITOR).ok()?;
        Some(ProcessorPcw { q, timer_res_max: tm_sys::nt::timer_resolution_max(), prev: PcwSample::default(), cur: PcwSample::default(), samples: 0 })
    }

    pub fn collect(&mut self) -> bool {
        if self.q.collect().is_err() {
            return false;
        }
        let mut s = std::mem::take(&mut self.prev);
        s.t = self.q.timestamp();
        s.instances.clear();
        for inst in self.q.instances() {
            let mut v = [0u64; 35];
            for (id, val) in inst.counters() {
                if (id as usize) < v.len() {
                    v[id as usize] = val;
                }
            }
            s.instances.push(PcwInstance { name: inst.name(), v });
        }
        self.prev = std::mem::replace(&mut self.cur, s);
        if self.samples == 0 {
            // First query: previous = current, as PcwDataSource::Query does.
            self.prev = self.cur.clone();
        }
        self.samples += 1;
        true
    }

    /// `CalculateDuration`: midpoint delta, 100 ns.
    pub fn duration(&self) -> i64 {
        self.cur.t - self.prev.t
    }
}

/// `CalcPercentage` 0x1400e11dc.
pub fn calc_percentage(cur: u64, prev: u64, dur: u64, timer_res_max: u32) -> f64 {
    if dur == 0 {
        return 100.0;
    }
    let d = if cur < prev { cur.wrapping_add((timer_res_max as u64).wrapping_mul(0xFFFF_FFFF).wrapping_sub(prev)) } else { cur - prev };
    let d = d.min(dur);
    ((d as f64 * 255.0) / dur as f64) / 255.0 * 100.0
}

/// Performance > CPU numbers from `WdcCpuMonitor::UpdateQuery_BeforeCpuUtilization`.
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct CpuMonitorValues {
    pub utilization: f64,
    pub kernel: f64,
    pub speed_ghz: f64,
    /// Per logical processor `(name "node,index", busy %, kernel %, parked)`.
    pub per_cpu: Vec<(String, f64, f64, bool)>,
    /// Per NUMA node, from its "node,_Total" instance `(name "node", busy %, kernel %, parked)`
    /// (`UpdateNumaInstance` keeps those for the NUMA nodes charts).
    pub per_node: Vec<(String, f64, f64, bool)>,
}

pub fn cpu_monitor_values(p: &ProcessorPcw) -> CpuMonitorValues {
    let dur = p.duration().max(0) as u64;
    let mut out = CpuMonitorValues::default();
    for cur in &p.cur.instances {
        let Some(prev) = p.prev.instance(&cur.name) else { continue };
        let busy = 100.0 - calc_percentage(cur.v[pi::PROCESSOR_TIME as usize], prev.v[pi::PROCESSOR_TIME as usize], dur, p.timer_res_max);
        let kernel = calc_percentage(cur.v[pi::PRIVILEGED_TIME as usize], prev.v[pi::PRIVILEGED_TIME as usize], dur, p.timer_res_max).min(busy);
        if cur.name == "_Total" {
            out.utilization = busy;
            out.kernel = kernel;
            let base = (cur.v[pi::ACTUAL_FREQUENCY_BASE as usize] as u32).wrapping_sub(prev.v[pi::ACTUAL_FREQUENCY_BASE as usize] as u32);
            let mhz = if base == 0 {
                100.0
            } else {
                cur.v[pi::ACTUAL_FREQUENCY as usize].wrapping_sub(prev.v[pi::ACTUAL_FREQUENCY as usize]) as f64 / base as f64
            };
            out.speed_ghz = mhz / 1000.0;
        } else if let Some(node) = cur.name.strip_suffix(",_Total") {
            out.per_node.push((node.to_string(), busy, kernel, cur.v[pi::PARKING_STATUS as usize] != 0));
        } else if !cur.name.ends_with("_Total") {
            out.per_cpu.push((cur.name.clone(), busy, kernel, cur.v[pi::PARKING_STATUS as usize] != 0));
        }
    }
    // Processor order ("node,index" compared as numbers), the order of the logical charts.
    out.per_cpu.sort_by_key(|p| numa_id(&p.0));
    out.per_node.sort_by_key(|p| numa_id(&p.0).0);
    out
}

/// The `_WDC_NUMA_ID` of a "Processor Information" instance name: (node, index in the node);
/// `UpdateNumaInstance` reads the part before the comma as the NUMA node.
pub fn numa_id(name: &str) -> (u32, u32) {
    let mut it = name.split(',').map(|p| p.parse::<u32>().unwrap_or(u32::MAX));
    (it.next().unwrap_or(0), it.next().unwrap_or(0))
}

/// DPC and interrupt ticks plus processor utility from the `_Total` instance, as
/// `CpuDataSource` sees them.
#[derive(Clone, Copy, Debug, Default)]
pub struct DpcIsr {
    /// `CalculateTotalDpcIsrTimeTicks` as shipped: interrupt delta only (bug).
    pub original_ticks: u64,
    /// DPC + interrupt delta, clamped to the elapsed time (clone).
    pub fixed_ticks: u64,
    /// `CalculateMaxCpuUtility`, percent.
    pub max_utility: f64,
}

pub fn dpc_isr(p: &ProcessorPcw) -> DpcIsr {
    let (Some(c), Some(q)) = (p.cur.total(), p.prev.total()) else { return DpcIsr { max_utility: 100.0, ..Default::default() } };
    let elapsed = (p.cur.t - p.prev.t).max(0) as u64;
    let wd = |cur: u64, prev: u64| cur.wrapping_sub(prev);
    let dpc = wd(c.v[pi::DPC_TIME as usize], q.v[pi::DPC_TIME as usize]);
    let isr = wd(c.v[pi::INTERRUPT_TIME as usize], q.v[pi::INTERRUPT_TIME as usize]);
    let original_ticks = if dpc > elapsed {
        elapsed
    } else if isr.wrapping_add(dpc) > elapsed {
        isr.min(elapsed)
    } else {
        isr
    };
    let fixed_ticks = dpc.saturating_add(isr).min(elapsed);
    let du = c.v[pi::PROCESSOR_UTILITY as usize].wrapping_sub(q.v[pi::PROCESSOR_UTILITY as usize]);
    let db = c.v[pi::PROCESSOR_UTILITY_BASE as usize].wrapping_sub(q.v[pi::PROCESSOR_UTILITY_BASE as usize]);
    let max_utility = if db == 0 { 100.0 } else { du as f64 / db as f64 };
    DpcIsr { original_ticks, fixed_ticks, max_utility }
}

/// Input to the per-process CPU paths for one process.
#[derive(Clone, Copy, Debug)]
pub struct ProcTimes {
    pub pid: u32,
    pub create_time: i64,
    /// KernelTime + UserTime now, 100 ns.
    pub time: i64,
    /// Same at the previous sample for the same {pid, create_time}; `None` when new.
    pub prev: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CpuResult {
    pub utilization: f64,
    pub utility: f64,
}

pub const PID_SYSTEM_INTERRUPTS: u32 = 1;
pub const PID_TRANSIENT: u32 = 0xFFFF_FFFE;

/// `CpuDataSource::UpdateProcessCpuList` (feature 59416109 off).
///
/// `dpc_isr_ticks`: `Some` when the synthetic PID 1 entry exists. `logical`: popcount of the
/// RelationProcessorCore masks. Returns per-process results in the order of `procs`, plus
/// the PID 1 result and the system total (`CpuDataSource+0xB8`).
pub fn old_path(procs: &[ProcTimes], elapsed: i64, logical: u32, dpc_isr_ticks: Option<u64>, max_utility: f64, out: &mut Vec<CpuResult>) -> (Option<CpuResult>, f64) {
    out.clear();
    // CalculateCpuTimeDeltaSum 0x18004c060: positive deltas of entries with PID != 0 and a
    // non-zero previous time (ev_347546baa7b6489a3aac5d76cb66510df1d013534b0847e058abd8fd31938e0a).
    let mut delta_sum: i64 = 0;
    for p in procs {
        if p.pid != 0 {
            if let Some(prev) = p.prev.filter(|v| *v != 0) {
                let d = p.time - prev;
                if d > 0 {
                    delta_sum += d;
                }
            }
        }
    }
    if let Some(t) = dpc_isr_ticks {
        delta_sum += t as i64;
    }
    let utilization_of = |delta: i64| -> f64 {
        if elapsed == 0 || delta < 1 || logical == 0 {
            0.0
        } else {
            (delta as f64 / elapsed as f64) / logical as f64 * 100.0
        }
    };
    let mut total = 0.0;
    for p in procs {
        let r = match p.prev {
            Some(prev) if prev != 0 => {
                let delta = p.time - prev;
                let utility = if delta_sum == 0 { 0.0 } else { (if delta < 1 { 0 } else { delta }) as f64 / delta_sum as f64 * max_utility };
                CpuResult { utilization: utilization_of(delta), utility }
            }
            _ => CpuResult::default(),
        };
        if p.pid != 0 {
            total += r.utilization;
        }
        out.push(r);
    }
    let pid1 = dpc_isr_ticks.map(|t| {
        let utilization = if elapsed == 0 { 0.0 } else { (t as i64).min(elapsed) as f64 / elapsed as f64 * 100.0 };
        let utility = if delta_sum == 0 { 0.0 } else { t as f64 / delta_sum as f64 * max_utility };
        CpuResult { utilization, utility }
    });
    if let Some(r) = pid1 {
        total += r.utilization;
    }
    (pid1, total)
}

/// `CpuResourceUsage`, milliseconds.
#[derive(Clone, Copy, Debug, Default)]
pub struct CpuResourceUsage {
    pub kernel: f64,
    pub user: f64,
    pub idle: f64,
    pub dpc: f64,
    pub interrupt: f64,
}

impl CpuResourceUsage {
    fn busy(&self) -> f64 {
        (self.kernel - self.idle).max(0.0) + self.user
    }
}

/// `GetSystemResourceUsageFromNtQuerySystemInformation`: class 8 per processor group, summed.
pub fn system_resource_usage(buf: &mut Vec<tm_sys::sysinfo::SystemProcessorPerformanceInformation>) -> Option<CpuResourceUsage> {
    use windows::Win32::System::Threading::{GetActiveProcessorCount, GetActiveProcessorGroupCount};
    let groups = unsafe { GetActiveProcessorGroupCount() };
    let mut u = CpuResourceUsage::default();
    for g in 0..groups {
        let n = unsafe { GetActiveProcessorCount(g) } as usize;
        tm_sys::sysinfo::processor_performance(g, n, buf).ok()?;
        for p in buf.iter() {
            u.kernel += p.kernel_time as f64 * 1e-4;
            u.user += p.user_time as f64 * 1e-4;
            u.idle += p.idle_time as f64 * 1e-4;
            u.dpc += p.dpc_time as f64 * 1e-4;
            u.interrupt += p.interrupt_time as f64 * 1e-4;
        }
    }
    Some(u)
}

/// Kernel and total CPU % from `QueryProcessCpuSnapshot` (`GetSystemTimes` formula).
pub fn system_kernel_total(prev: &CpuResourceUsage, cur: &CpuResourceUsage) -> Option<(f64, f64)> {
    let total = (cur.kernel + cur.user) - (prev.kernel + prev.user);
    if total <= 0.0 {
        return None;
    }
    let kernel = (((cur.kernel - prev.kernel) - (cur.idle - prev.idle)) / total * 100.0).clamp(0.0, 100.0);
    let all = (((cur.user - prev.user) + (cur.kernel - prev.kernel) - (cur.idle - prev.idle)) / total * 100.0).clamp(0.0, 100.0);
    Some((kernel, all))
}

/// Result of `ComputeUtilization`, percent per key.
#[derive(Clone, Debug, Default)]
pub struct NewPathResult {
    pub per_process: HashMap<(u32, i64), f64>,
    pub dpc_isr: f64,
    pub idle: f64,
    pub transient: f64,
}

/// `RUMHelpers::CPU::ComputeUtilization` 0x180014314 plus `PopulateProcessCpuList` (feature
/// 59416109 on). Process times in milliseconds (`time * 1e-4`).
pub fn new_path(prev_sys: &CpuResourceUsage, cur_sys: &CpuResourceUsage, procs: &[ProcTimes]) -> Option<NewPathResult> {
    let d_idle = (cur_sys.idle - prev_sys.idle).max(0.0);
    let d_busy = (cur_sys.busy() - prev_sys.busy()).max(0.0);
    let d_dpc_isr = ((cur_sys.interrupt + cur_sys.dpc) - (prev_sys.interrupt + prev_sys.dpc)).max(0.0);
    let total = d_busy + d_idle;
    if total < 1.0 {
        return None;
    }
    let mut deltas = Vec::with_capacity(procs.len());
    let mut sum_proc = 0.0;
    for p in procs {
        if (p.pid == 0 && (p.create_time == 0 || p.create_time == 1)) || (p.pid == 1 && p.create_time == 0) {
            continue;
        }
        if p.pid == PID_TRANSIENT && p.create_time == 0 {
            continue;
        }
        let d = match p.prev {
            None => 0.0,
            Some(q) => ((p.time as f64 * 1e-4) - (q as f64 * 1e-4)).max(0.0),
        };
        deltas.push(((p.pid, p.create_time), d));
        sum_proc += d;
    }
    let attributed = d_dpc_isr + sum_proc;
    let transient = (d_busy - attributed).max(0.0);
    let mut scale = ((1.0 - d_idle / total) - transient / total).max(0.0);
    let mut out = NewPathResult::default();
    if attributed > 0.0 {
        scale /= attributed;
        if scale > 0.0 {
            out.dpc_isr = d_dpc_isr * scale * 100.0;
            for (k, d) in deltas {
                out.per_process.insert(k, d * scale * 100.0);
            }
        }
    }
    out.idle = d_idle / total * 100.0;
    out.transient = transient / total * 100.0;
    Some(out)
}

/// `CALC_PROCESSOR_CYCLE` 0x14007fec0.
pub fn calc_processor_cycle(prev: u64, cur: u64, tsc_delta: u64, n: u32) -> f64 {
    if prev < cur && tsc_delta != 0 && n != 0 {
        ((cur - prev) as f64 / tsc_delta as f64) / n as f64 * 100.0
    } else {
        0.0
    }
}

/// `WdcGetDpcIsrCycleTime`: `GetProcessorSystemCycleTime` summed over every group.
pub fn dpc_isr_cycle_time() -> u64 {
    use windows::Win32::System::SystemInformation::{GetProcessorSystemCycleTime, SYSTEM_PROCESSOR_CYCLE_TIME_INFORMATION};
    use windows::Win32::System::Threading::GetActiveProcessorGroupCount;
    let mut sum = 0u64;
    let groups = unsafe { GetActiveProcessorGroupCount() };
    for g in 0..groups {
        let mut buf = [SYSTEM_PROCESSOR_CYCLE_TIME_INFORMATION::default(); 64];
        let mut len = (buf.len() * 8) as u32;
        if unsafe { GetProcessorSystemCycleTime(g, Some(buf.as_mut_ptr()), &mut len) }.is_ok() {
            for v in &buf[..(len as usize / 8).min(64)] {
                sum = sum.wrapping_add(v.CycleTime);
            }
        }
    }
    sum
}

/// `GetProcessorDetailsLogicalCount`: popcount of every RelationProcessorCore group mask, or 1.
pub fn logical_processor_count() -> u32 {
    use windows::Win32::System::SystemInformation::{GetLogicalProcessorInformationEx, RelationProcessorCore, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX};
    let mut len = 0u32;
    unsafe {
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len);
    }
    let mut buf = vec![0u8; len as usize];
    if unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, Some(buf.as_mut_ptr() as *mut _), &mut len) }.is_err() {
        return 1;
    }
    let mut n = 0u32;
    let mut off = 0usize;
    while off + 8 <= len as usize {
        let rec = unsafe { &*(buf.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX) };
        let p = unsafe { &rec.Anonymous.Processor };
        let groups = unsafe { core::slice::from_raw_parts(p.GroupMask.as_ptr(), p.GroupCount as usize) };
        for g in groups {
            n += g.Mask.count_ones();
        }
        if rec.Size == 0 {
            break;
        }
        off += rec.Size as usize;
    }
    if n == 0 {
        1
    } else {
        n
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_path_matches_formula() {
        let procs = [
            ProcTimes { pid: 0, create_time: 0, time: 1000 + 15_000_000, prev: Some(1000) },
            ProcTimes { pid: 4, create_time: 1, time: 3_000_000, prev: Some(1_000_000) },
            ProcTimes { pid: 8, create_time: 2, time: 500, prev: None },
        ];
        let mut out = Vec::new();
        // 1 s elapsed, 2 logical processors, no PID 1 entry, utility 50 %.
        let (pid1, total) = old_path(&procs, 10_000_000, 2, None, 50.0, &mut out);
        assert!(pid1.is_none());
        assert!((out[0].utilization - 75.0).abs() < 1e-9); // idle: 1.5 s over 2 CPUs
        assert!((out[1].utilization - 10.0).abs() < 1e-9); // 0.2 s over 2 CPUs
        assert_eq!(out[2], CpuResult::default()); // new process: nothing computed
        assert!((out[1].utility - 50.0).abs() < 1e-9); // only non-idle contributor gets all utility
        assert!((total - 10.0).abs() < 1e-9);
    }

    #[test]
    fn new_path_sums_to_one() {
        let prev = CpuResourceUsage { kernel: 1000.0, user: 500.0, idle: 800.0, dpc: 1.0, interrupt: 1.0 };
        let cur = CpuResourceUsage { kernel: 2000.0, user: 1000.0, idle: 1500.0, dpc: 3.0, interrupt: 3.0 };
        let procs = [
            ProcTimes { pid: 4, create_time: 1, time: 2_000_000, prev: Some(0) },
            ProcTimes { pid: 8, create_time: 2, time: 4_000_000, prev: Some(1_000_000) },
        ];
        let r = new_path(&prev, &cur, &procs).unwrap();
        let sum: f64 = r.per_process.values().sum::<f64>() + r.dpc_isr + r.idle + r.transient;
        assert!((sum - 100.0).abs() < 1e-9, "{sum}");
    }

    #[test]
    fn dpc_isr_original_returns_interrupt_only() {
        // CalculateTotalDpcIsrTimeTicks: dpc 30, isr 20, elapsed 1000 -> 20 (bug), fixed 50.
        let mut p = ProcessorPcw { q: pcw::Query::new(pi::SET, "*", pi::MASK_DATALAYER).unwrap(), timer_res_max: 0, prev: PcwSample::default(), cur: PcwSample::default(), samples: 2 };
        let mut a = PcwInstance { name: "_Total".into(), v: [0; 35] };
        p.prev = PcwSample { t: 0, instances: vec![a.clone()] };
        a.v[4] = 30;
        a.v[5] = 20;
        p.cur = PcwSample { t: 1000, instances: vec![a] };
        let d = dpc_isr(&p);
        assert_eq!(d.original_ticks, 20);
        assert_eq!(d.fixed_ticks, 50);
    }

    #[test]
    fn logical_count_is_positive() {
        assert!(logical_processor_count() >= 1);
    }
}
