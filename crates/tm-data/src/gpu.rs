//! Per-process GPU usage from the PDH "GPU Engine" and "GPU Process Memory" counter sets,
//! the source `CountersGpuAdapter` uses (TASKMGR_RE.md "Performance page").
//!
//! `WdcGpuMonitor::GetInfoForPid` (`taskmgr-exe.md` 9.1): GPU % is the busiest engine of the
//! process across the included adapters, counted only when >= 0.01 (1.0 for NPU); dedicated
//! and shared memory are summed and shown in KB. NPU adapters need DXCore attributes; this
//! module reports NPU as absent (no NPU on the reference machine), which hides the NPU
//! columns the same way `WdcColumnList::ShouldHideColumn` does. The engine utilizations summed
//! per (LUID, physical adapter, engine) are the GPU view's engine values (`gpuinfo`), and a
//! process's busiest engine is named from DXCore's engine names ("GPU 0 - Video Decode").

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
fn parse_mem_instance(s: &str) -> Option<(u32, &str)> {
    let rest = s.strip_prefix("pid_")?;
    let (pid, rest) = rest.split_once("_luid_")?;
    let luid = rest.split_once("_phys_").map(|(l, _)| l).unwrap_or(rest);
    Some((pid.parse().ok()?, luid))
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

    /// Collects once and returns per-PID usage and the engine utilization summed over the
    /// processes per (LUID, physical adapter, engine). `label` names a process's busiest engine
    /// ("GPU 0 - 3D") from its LUID, physical adapter and engine index.
    pub fn sample(&mut self, label: &dyn Fn(u64, u32, u32) -> Option<String>) -> (HashMap<u32, GpuUsage>, crate::gpuinfo::EngineSums) {
        unsafe {
            let _ = PdhCollectQueryData(self.query);
        }
        self.samples += 1;
        let mut per_pid: HashMap<u32, GpuUsage> = HashMap::new();
        let mut busiest: HashMap<u32, (u64, u32, u32, String)> = HashMap::new();
        let mut sums = crate::gpuinfo::EngineSums::new();
        let eng = self.read_array(self.engine, PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100);
        for (name, v, _) in &eng {
            let Some(ei) = parse_instance(name) else { continue };
            *sums.entry((ei.luid, ei.phys, ei.eng)).or_insert(0.0) += v;
            let u = per_pid.entry(ei.pid).or_default();
            if *v > u.pct && *v >= 0.01 {
                u.pct = *v;
                busiest.insert(ei.pid, (ei.luid, ei.phys, ei.eng, ei.engtype.to_string()));
            }
        }
        for (pid, (luid, phys, eng, engtype)) in busiest {
            if let Some(u) = per_pid.get_mut(&pid) {
                u.engine = label(luid, phys, eng).unwrap_or_else(|| format!("GPU 0 - {engtype}"));
            }
        }
        for (name, _, v) in self.read_array(self.dedicated, PDH_FMT_LARGE.0) {
            if let Some((pid, _)) = parse_mem_instance(&name) {
                per_pid.entry(pid).or_default().dedicated += v.max(0) as u64;
            }
        }
        for (name, _, v) in self.read_array(self.shared, PDH_FMT_LARGE.0) {
            if let Some((pid, _)) = parse_mem_instance(&name) {
                per_pid.entry(pid).or_default().shared += v.max(0) as u64;
            }
        }
        (per_pid, sums)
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
        assert_eq!(super::parse_mem_instance("pid_8_luid_0x00000000_0x0000F0A3_phys_0"), Some((8, "0x00000000_0x0000F0A3")));
    }
}
