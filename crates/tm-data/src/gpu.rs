//! Per-process GPU usage from the PDH "GPU Engine" and "GPU Process Memory" counter sets,
//! the source `CountersGpuAdapter` uses (TASKMGR_RE.md "Performance page").
//!
//! `WdcGpuMonitor::GetInfoForPid` (`taskmgr-exe.md` 9.1): GPU % is the busiest engine of the
//! process across the included adapters, counted only when >= 0.01 (1.0 for NPU); dedicated
//! and shared memory are summed and shown in KB. NPU adapters need DXCore attributes; this
//! module reports NPU as absent (no NPU on the reference machine), which hides the NPU
//! columns the same way `WdcColumnList::ShouldHideColumn` does.

use serde::Serialize;
use std::collections::HashMap;
use windows::core::PCWSTR;
use windows::Win32::System::Performance::{
    PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW, PdhOpenQueryW, PDH_FMT_COUNTERVALUE_ITEM_W,
    PDH_FMT_DOUBLE, PDH_FMT_LARGE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
};

#[derive(Clone, Debug, Default, Serialize)]
pub struct GpuUsage {
    pub pct: f64,
    /// "GPU 0 - 3D" style.
    pub engine: String,
    pub dedicated: u64,
    pub shared: u64,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct GpuSystem {
    pub adapters: Vec<GpuAdapterUsage>,
    pub has_npu: bool,
    pub available: bool,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct GpuAdapterUsage {
    pub index: u32,
    pub luid: String,
    /// Busiest engine type and its summed utilization over all processes.
    pub max_engine: String,
    pub utilization: f64,
}

pub struct GpuCollector {
    query: PDH_HQUERY,
    engine: PDH_HCOUNTER,
    dedicated: PDH_HCOUNTER,
    shared: PDH_HCOUNTER,
    buf: Vec<u8>,
    adapter_index: HashMap<String, u32>,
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
    luid: &'a str,
    eng: &'a str,
    engtype: &'a str,
}

fn parse_instance(s: &str) -> Option<EngineInstance<'_>> {
    let rest = s.strip_prefix("pid_")?;
    let (pid, rest) = rest.split_once("_luid_")?;
    let (luid, rest) = rest.split_once("_phys_")?;
    let rest = rest.split_once("_eng_").map(|(_, r)| r).unwrap_or(rest);
    let (eng, engtype) = rest.split_once("_engtype_").unwrap_or((rest, ""));
    Some(EngineInstance { pid: pid.parse().ok()?, luid, eng, engtype })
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
            Some(GpuCollector { query: q, engine, dedicated, shared, buf: Vec::new(), adapter_index: adapter_luids(), samples: 0 })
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

    /// Collects once and returns per-PID usage plus adapter totals.
    pub fn sample(&mut self) -> (HashMap<u32, GpuUsage>, GpuSystem) {
        unsafe {
            let _ = PdhCollectQueryData(self.query);
        }
        self.samples += 1;
        let mut per_pid: HashMap<u32, GpuUsage> = HashMap::new();
        // (luid, eng) -> (engtype, summed %)
        let mut engines: HashMap<(String, String), (String, f64)> = HashMap::new();
        let eng = self.read_array(self.engine, PDH_FMT_DOUBLE.0 | PDH_FMT_NOCAP100);
        for (name, v, _) in &eng {
            let Some(ei) = parse_instance(name) else { continue };
            let idx = self.adapter_index.get(&ei.luid.to_ascii_lowercase()).copied().unwrap_or(0);
            let e = engines.entry((ei.luid.to_string(), ei.eng.to_string())).or_insert((ei.engtype.to_string(), 0.0));
            e.1 += v;
            let u = per_pid.entry(ei.pid).or_default();
            if *v > u.pct && *v >= 0.01 {
                u.pct = *v;
                u.engine = format!("GPU {idx} - {}", ei.engtype);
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
        let mut adapters: HashMap<String, GpuAdapterUsage> = HashMap::new();
        for ((luid, _), (engtype, v)) in engines {
            let idx = self.adapter_index.get(&luid.to_ascii_lowercase()).copied().unwrap_or(0);
            let a = adapters.entry(luid.clone()).or_insert_with(|| GpuAdapterUsage { index: idx, luid: luid.clone(), ..Default::default() });
            if v > a.utilization {
                a.utilization = v.min(100.0);
                a.max_engine = engtype;
            }
        }
        let mut list: Vec<_> = adapters.into_values().collect();
        list.sort_by_key(|a| a.index);
        (per_pid, GpuSystem { adapters: list, has_npu: false, available: true })
    }
}

/// DXGI adapter order -> "GPU n". Keys are PDH-style `0x%08x_0x%08x` (high, low).
fn adapter_luids() -> HashMap<String, u32> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE};
    let mut m = HashMap::new();
    unsafe {
        let Ok(f) = CreateDXGIFactory1::<IDXGIFactory1>() else { return m };
        let mut i = 0u32;
        let mut n = 0u32;
        while let Ok(a) = f.EnumAdapters1(i) {
            i += 1;
            let Ok(d) = a.GetDesc1() else { continue };
            if d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0 {
                continue;
            }
            let key = format!("0x{:08x}_0x{:08x}", d.AdapterLuid.HighPart as u32, d.AdapterLuid.LowPart);
            m.entry(key).or_insert_with(|| {
                n += 1;
                n - 1
            });
        }
    }
    m
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse() {
        let e = super::parse_instance("pid_1234_luid_0x00000000_0x0000F0A3_phys_0_eng_3_engtype_VideoDecode").unwrap();
        assert_eq!(e.pid, 1234);
        assert_eq!(e.luid, "0x00000000_0x0000F0A3");
        assert_eq!(e.eng, "3");
        assert_eq!(e.engtype, "VideoDecode");
        assert_eq!(super::parse_mem_instance("pid_8_luid_0x00000000_0x0000F0A3_phys_0"), Some((8, "0x00000000_0x0000F0A3")));
    }
}
