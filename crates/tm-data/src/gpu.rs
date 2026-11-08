//! Per-process GPU usage from the PDH "GPU Engine" and "GPU Process Memory" counter sets,
//! the source `CountersGpuAdapter` uses (TASKMGR_RE.md "Performance page").
//!
//! `WdcGpuMonitor::GetInfoForPid` (`taskmgr-exe.md` 9.1): GPU % is the busiest engine of the
//! process across the included adapters, counted only when >= 0.01 (1.0 for NPU); dedicated
//! and shared memory are summed and shown in KB. With feature 56966776 an adapter counts by its
//! hardware type: the GPU columns take GPUs and media accelerators (mask 5), the NPU columns
//! NPUs and compute accelerators (mask 2); without it every adapter is a GPU. The engine
//! utilizations summed per (LUID, physical adapter, engine) are the GPU view's engine values
//! (`gpuinfo`), and a process's busiest engine is named from DXCore's engine names ("GPU 0 -
//! Video Decode", "NPU 0 - Compute").

use serde::Serialize;
use std::collections::HashMap;
use windows::core::PCWSTR;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W,
    PDH_FMT_DOUBLE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
};

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GpuUsage {
    pub pct: f64,
    /// "GPU 0 - 3D" style.
    pub engine: String,
    pub dedicated: u64,
    pub shared: u64,
}

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct GpuSystem {
    /// The adapters of Performance > GPU (`gpuinfo`), in display order.
    pub adapters: Vec<crate::gpuinfo::GpuAdapter>,
    /// `WdcGpuMonitor::UpdateGpuHeaders` with feature 56966776: a visible NPU or compute
    /// accelerator exists (the NPU columns and the View > NPU item depend on it).
    pub has_npu: bool,
    pub available: bool,
}

pub struct GpuCollector {
    query: PDH_HQUERY,
    engine: PDH_HCOUNTER,
    dedicated: PDH_HCOUNTER,
    shared: PDH_HCOUNTER,
    buf: Vec<u8>,
    samples: u64,
}

unsafe impl Send for GpuCollector {}

impl Drop for GpuCollector {
    fn drop(&mut self) {
        unsafe {
            let _ = PdhCloseQuery(self.query);
        }
    }
}

/// pdh.h `PDH_FMT_NOCAP100`.
const PDH_FMT_NOCAP100: u32 = 0x8000;

fn w(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

/// Parsed `pid_<n>_luid_0x<hi>_0x<lo>_phys_<n>_eng_<n>_engtype_<name>`.
struct EngineInstance<'a> {
    pid: u32,
    luid: u64,
    phys: u32,
    eng: u32,
    engtype: &'a str,
}

/// `0x<hi>_0x<lo>` as a LUID value (high part in the upper half).
fn parse_luid(s: &str) -> Option<u64> {
    let (hi, lo) = s.split_once('_')?;
    let hex = |v: &str| u32::from_str_radix(v.trim_start_matches("0x").trim_start_matches("0X"), 16).ok();
    Some(((hex(hi)? as u64) << 32) | hex(lo)? as u64)
}

fn parse_instance(s: &str) -> Option<EngineInstance<'_>> {
    let rest = s.strip_prefix("pid_")?;
    let (pid, rest) = rest.split_once("_luid_")?;
    let (luid, rest) = rest.split_once("_phys_")?;
    let (phys, rest) = rest.split_once("_eng_")?;
    let (eng, engtype) = rest.split_once("_engtype_").unwrap_or((rest, ""));
    Some(EngineInstance { pid: pid.parse().ok()?, luid: parse_luid(luid)?, phys: phys.parse().ok()?, eng: eng.parse().ok()?, engtype })
}

/// `pid_<n>_luid_0x<hi>_0x<lo>_phys_<n>` (GPU Process Memory instances).
fn parse_mem_instance(s: &str) -> Option<(u32, u64)> {
    let rest = s.strip_prefix("pid_")?;
    let (pid, rest) = rest.split_once("_luid_")?;
    let luid = rest.split_once("_phys_").map(|(l, _)| l).unwrap_or(rest);
    Some((pid.parse().ok()?, parse_luid(luid)?))
}

/// Per-process usage split by adapter kind, with the engine sums of the GPU view.
#[derive(Default)]
pub struct ProcessUsage {
    pub gpu: HashMap<u32, GpuUsage>,
    pub npu: HashMap<u32, GpuUsage>,
    pub sums: crate::gpuinfo::EngineSums,
}

/// `GetInfoForPid` over the counter values: `engines` are (instance, utilization), `dedicated`
/// and `shared` (instance, bytes). `hw_type` gives an adapter's hardware type by LUID (an
/// adapter DXCore does not list counts as a GPU), `label` the busiest engine's name. With
/// `npu_feature` off every adapter goes to the GPU columns and the NPU map stays empty.
pub fn split_usage(
    engines: &[(String, f64)],
    dedicated: &[(String, i64)],
    shared: &[(String, i64)],
    hw_type: &dyn Fn(u64) -> Option<u32>,
    label: &dyn Fn(u64, u32, u32) -> Option<String>,
    npu_feature: bool,
) -> ProcessUsage {
    let mut out = ProcessUsage::default();
    // GPU columns: mask 5 (GPU, media accelerator) and a 0.01 % floor; NPU columns: mask 2
    // (NPU, compute accelerator) and 1.0 %.
    let npu = |luid: u64| npu_feature && hw_type(luid) == Some(1);
    let mut busiest: HashMap<(bool, u32), (u64, u32, u32, String)> = HashMap::new();
    for (name, v) in engines {
        let Some(ei) = parse_instance(name) else { continue };
        *out.sums.entry((ei.luid, ei.phys, ei.eng)).or_insert(0.0) += v;
        let is_npu = npu(ei.luid);
        let (map, min) = if is_npu { (&mut out.npu, 1.0) } else { (&mut out.gpu, 0.01) };
        let u = map.entry(ei.pid).or_default();
        if *v > u.pct && *v >= min {
            u.pct = *v;
            busiest.insert((is_npu, ei.pid), (ei.luid, ei.phys, ei.eng, ei.engtype.to_string()));
        }
    }
    for ((is_npu, pid), (luid, phys, eng, engtype)) in busiest {
        let map = if is_npu { &mut out.npu } else { &mut out.gpu };
        if let Some(u) = map.get_mut(&pid) {
            u.engine = label(luid, phys, eng).unwrap_or_else(|| format!("GPU 0 - {engtype}"));
        }
    }
    for (list, shared) in [(dedicated, false), (shared, true)] {
        for (name, v) in list {
            let Some((pid, luid)) = parse_mem_instance(name) else { continue };
            let map = if npu(luid) { &mut out.npu } else { &mut out.gpu };
            let u = map.entry(pid).or_default();
            if shared {
                u.shared += (*v).max(0) as u64;
            } else {
                u.dedicated += (*v).max(0) as u64;
            }
        }
    }
    out
}

impl GpuCollector {
    pub fn new() -> Option<Self> {
        unsafe {
            let mut q = PDH_HQUERY::default();
            if PdhOpenQueryW(PCWSTR::null(), 0, &mut q) != 0 {
                return None;
            }
            let add = |path: &str| -> Option<PDH_HCOUNTER> {
                let p = w(path);
                let mut c = PDH_HCOUNTER::default();
                if PdhAddEnglishCounterW(q, PCWSTR(p.as_ptr()), 0, &mut c) == 0 {
                    Some(c)
                } else {
                    None
                }
            };
            let engine = add("\\GPU Engine(*)\\Utilization Percentage")?;
            let dedicated = add("\\GPU Process Memory(*)\\Dedicated Usage")?;
            let shared = add("\\GPU Process Memory(*)\\Shared Usage")?;
            let _ = PdhCollectQueryData(q);
            Some(GpuCollector { query: q, engine, dedicated, shared, buf: Vec::new(), samples: 0 })
        }
    }

    fn read_array(&mut self, c: PDH_HCOUNTER, fmt: u32) -> Vec<(String, f64, i64)> {
        let mut out = Vec::new();
        unsafe {
            let (mut size, mut count) = (0u32, 0u32);
            let r = PdhGetFormattedCounterArrayW(c, windows::Win32::System::Performance::PDH_FMT(fmt), &mut size, &mut count, None);
            if r != PDH_MORE_DATA || size == 0 {
                return out;
            }
            self.buf.resize(size as usize, 0);
            let items = self.buf.as_mut_ptr() as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if PdhGetFormattedCounterArrayW(c, windows::Win32::System::Performance::PDH_FMT(fmt), &mut size, &mut count, Some(items)) != 0 {
                return out;
            }
            for it in core::slice::from_raw_parts(items, count as usize) {
                let name = it.szName.to_string().unwrap_or_default();
                if it.FmtValue.CStatus != 0 {
                    continue;
                }
                if fmt & PDH_FMT_DOUBLE.0 != 0 {
                    out.push((name, it.FmtValue.Anonymous.doubleValue, 0));
                } else {
                    out.push((name, 0.0, it.FmtValue.Anonymous.largeValue));
                }
            }
        }
        out
    }

    /// Collects once and returns the per-PID usage (`split_usage`) and the engine utilization
    /// summed over the processes per (LUID, physical adapter, engine).
    pub fn sample(&mut self, hw_type: &dyn Fn(u64) -> Option<u32>, label: &dyn Fn(u64, u32, u32) -> Option<String>, npu_feature: bool) -> ProcessUsage {
        unsafe {
            let _ = PdhCollectQueryData(self.query);
        }
        self.samples += 1;
        let eng: Vec<(String, f64)> = self.read_array(self.engine, PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100).into_iter().map(|(n, v, _)| (n, v)).collect();
        let ded: Vec<(String, i64)> = self.read_array(self.dedicated, PDH_FMT_LARGE.0).into_iter().map(|(n, _, v)| (n, v)).collect();
        let shr: Vec<(String, i64)> = self.read_array(self.shared, PDH_FMT_LARGE.0).into_iter().map(|(n, _, v)| (n, v)).collect();
        split_usage(&eng, &ded, &shr, hw_type, label, npu_feature)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse() {
        let e = super::parse_instance("pid_1234_luid_0x00000001_0x0000F0A3_phys_0_eng_3_engtype_VideoDecode").unwrap();
        assert_eq!(e.pid, 1234);
        assert_eq!(e.luid, 0x1_0000_F0A3);
        assert_eq!((e.phys, e.eng), (0, 3));
        assert_eq!(e.engtype, "VideoDecode");
        assert_eq!(super::parse_mem_instance("pid_8_luid_0x00000000_0x0000F0A3_phys_0"), Some((8, 0xF0A3)));
    }

    /// A simulated NPU (LUID 0xB000) beside a GPU (0xA000): with feature 56966776 the NPU's
    /// engines and memory go to the NPU columns, under 1 % counts as no engine, and each
    /// column names its own adapter's busiest engine.
    #[test]
    fn split_by_hardware_type() {
        let eng = |pid: u32, luid: u32, e: u32, t: &str, v: f64| (format!("pid_{pid}_luid_0x00000000_0x{luid:08X}_phys_0_eng_{e}_engtype_{t}"), v);
        let engines = vec![eng(10, 0xA000, 0, "3D", 12.0), eng(10, 0xB000, 0, "Compute", 30.0), eng(11, 0xB000, 0, "Compute", 0.5), eng(11, 0xA000, 1, "Copy", 0.02), eng(12, 0xB000, 0, "Compute", 2.0), eng(12, 0xB000, 0, "Compute", 3.0)];
        let mem = |pid: u32, luid: u32, v: i64| (format!("pid_{pid}_luid_0x00000000_0x{luid:08X}_phys_0"), v);
        let ded = vec![mem(10, 0xA000, 1 << 20), mem(10, 0xB000, 4 << 20)];
        let shr = vec![mem(10, 0xB000, 8 << 20), mem(11, 0xA000, 2 << 20)];
        let hw = |luid: u64| match luid {
            0xA000 => Some(0),
            0xB000 => Some(1),
            _ => None,
        };
        let label = |luid: u64, _: u32, e: u32| Some(format!("{} 0 - {}", if luid == 0xB000 { "NPU" } else { "GPU" }, if luid == 0xB000 { "Compute" } else if e == 0 { "3D" } else { "Copy" }));
        let u = super::split_usage(&engines, &ded, &shr, &hw, &label, true);
        let (g10, n10) = (&u.gpu[&10], &u.npu[&10]);
        assert_eq!((g10.pct, g10.engine.as_str(), g10.dedicated, g10.shared), (12.0, "GPU 0 - 3D", 1 << 20, 0));
        assert_eq!((n10.pct, n10.engine.as_str(), n10.dedicated, n10.shared), (30.0, "NPU 0 - Compute", 4 << 20, 8 << 20));
        // 0.5 % on the NPU is under its 1.0 % floor; 0.02 % on the GPU is over 0.01 %.
        assert_eq!((u.npu[&11].pct, u.npu[&11].engine.as_str()), (0.0, ""));
        assert_eq!((u.gpu[&11].pct, u.gpu[&11].engine.as_str(), u.gpu[&11].shared), (0.02, "GPU 0 - Copy", 2 << 20));
        // Two instances of the same engine: the busiest one, and their sum for the view.
        assert_eq!(u.npu[&12].pct, 3.0);
        assert_eq!(u.sums[&(0xB000, 0, 0)], 35.5);
        // Without the feature the NPU is one more GPU.
        let u = super::split_usage(&engines, &ded, &shr, &hw, &label, false);
        assert!(u.npu.is_empty());
        assert_eq!((u.gpu[&10].pct, u.gpu[&10].engine.as_str(), u.gpu[&10].dedicated), (30.0, "NPU 0 - Compute", 5 << 20));
    }
}
