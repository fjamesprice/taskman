//! Static CPU facts for Performance > CPU (`AtmCpuView::Initialize`, `GetProcNumbers`,
//! `GetMaxCpuSpeed`, `GetVirtualizationState`, `InitializeResourceName`), read once.

use windows::core::w;
use windows::Win32::System::Power::{CallNtPowerInformation, ProcessorInformation};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, RelationAll, RelationCache, RelationNumaNode, RelationProcessorCore, RelationProcessorPackage, SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
};
use windows::Win32::System::Threading::{IsProcessorFeaturePresent, PF_NX_ENABLED, PF_SECOND_LEVEL_ADDRESS_TRANSLATION, PF_VIRT_FIRMWARE_ENABLED};

#[derive(Clone, Debug, Default)]
pub struct CpuStatic {
    /// `ProcessorNameString` with runs of spaces shrunk to one (`TmShrinkContiguousWhitespace`).
    pub name: String,
    /// Maximum (base) speed in MHz, `PROCESSOR_POWER_INFORMATION.MaxMhz`.
    pub max_mhz: u32,
    pub sockets: u32,
    pub cores: u32,
    pub logical: u32,
    /// Sum over every cache instance of that level (data and instruction caches together).
    pub l1: u64,
    pub l2: u64,
    pub l3: u64,
    pub virtualization: Virtualization,
    /// `TM_DASHBOARD_VIRTUAL_STATUS` from `CheckVirtualStatus`: 1 guest, 2 root partition of the
    /// Microsoft hypervisor, 3 VT-x/AMD-V on, 5/6 capable but off (5: Hyper-V support yes), 0
    /// none.
    pub status: u32,
    /// In the root partition, `NtQuerySystemInformation(SystemHypervisorProcessorCountInformation)`:
    /// (logical processors, cores) of the machine.
    pub hypervisor: Option<(u32, u32)>,
    /// `RelationNumaNode` entries (`RunTimeSettings::_GetProcessorCounts`).
    pub nodes: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Virtualization {
    #[default]
    Enabled,
    Disabled,
    NotCapable,
}

impl Virtualization {
    /// `AtmCpuView::GetVirtualizationState`: 2-3 Enabled, 4-6 Disabled, 0 Not capable (1, a
    /// guest, hides the row).
    pub fn of_status(status: u32) -> Self {
        match status {
            1..=3 => Virtualization::Enabled,
            4..=6 => Virtualization::Disabled,
            _ => Virtualization::NotCapable,
        }
    }

    /// String id: 34261 Enabled, 34262 Disabled, 34263 Not capable.
    pub fn string_id(self) -> u32 {
        match self {
            Virtualization::Enabled => 34261,
            Virtualization::Disabled => 34262,
            Virtualization::NotCapable => 34263,
        }
    }
}

pub fn cpu_static() -> CpuStatic {
    let mut c = CpuStatic { name: processor_name(), ..Default::default() };
    unsafe {
        let mut len = 0u32;
        let _ = GetLogicalProcessorInformationEx(RelationAll, None, &mut len);
        let mut buf = vec![0u8; len as usize];
        if GetLogicalProcessorInformationEx(RelationAll, Some(buf.as_mut_ptr() as *mut _), &mut len).is_ok() {
            let mut off = 0usize;
            while off + 8 <= len as usize {
                let p = &*(buf.as_ptr().add(off) as *const SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX);
                if p.Relationship == RelationProcessorPackage {
                    c.sockets += 1;
                } else if p.Relationship == RelationProcessorCore {
                    c.cores += 1;
                    let r = &p.Anonymous.Processor;
                    let groups = std::slice::from_raw_parts(r.GroupMask.as_ptr(), r.GroupCount as usize);
                    c.logical += groups.iter().map(|g| g.Mask.count_ones()).sum::<u32>();
                } else if p.Relationship == RelationNumaNode {
                    c.nodes += 1;
                } else if p.Relationship == RelationCache {
                    let cache = &p.Anonymous.Cache;
                    match cache.Level {
                        1 => c.l1 += cache.CacheSize as u64,
                        2 => c.l2 += cache.CacheSize as u64,
                        3 => c.l3 += cache.CacheSize as u64,
                        _ => {}
                    }
                }
                off += p.Size as usize;
            }
        }
        #[repr(C)]
        #[derive(Clone, Copy, Default)]
        struct Ppi {
            number: u32,
            max_mhz: u32,
            current_mhz: u32,
            mhz_limit: u32,
            max_idle_state: u32,
            current_idle_state: u32,
        }
        let n = c.logical.max(1) as usize;
        let mut ppi = vec![Ppi::default(); n];
        if CallNtPowerInformation(ProcessorInformation, None, 0, Some(ppi.as_mut_ptr() as *mut _), (n * std::mem::size_of::<Ppi>()) as u32).is_ok() {
            c.max_mhz = ppi[0].max_mhz;
        }
        c.status = virtual_status();
        c.virtualization = Virtualization::of_status(c.status);
        if c.status == 2 {
            // SYSTEM_HYPERVISOR_PROCESSOR_COUNT_INFORMATION: logical processors, then cores
            // (AtmCpuView::GetProcNumbers prints the second as Cores, the first as Logical
            // processors).
            let mut info = [0u32; 2];
            let mut len = 0u32;
            if tm_sys::nt::NtQuerySystemInformation(0x87, info.as_mut_ptr() as *mut _, 8, &mut len) >= 0 {
                c.hypervisor = Some((info[0], info[1]));
            }
        }
    }
    c
}

/// `WdcMemoryMonitor::CheckVirtualStatus` 0x1400c16c0: 1 guest, 2 root partition of the
/// Microsoft hypervisor, 3 VT-x/AMD-V enabled in firmware, 5/6 capable but off, 0 not capable.
/// (`AtmCpuView::GetVirtualizationState`: 1-4 show Enabled, 5-6 Disabled, 0 Not capable.)
fn virtual_status() -> u32 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        use std::arch::x86_64::__cpuid;
        if __cpuid(1).ecx & (1 << 31) != 0 {
            let v = __cpuid(0x4000_0000);
            let vendor: Vec<u8> = [v.ebx, v.ecx, v.edx].iter().flat_map(|r| r.to_le_bytes()).collect();
            return if &vendor[..] == b"Microsoft Hv" { (__cpuid(0x4000_0003).ebx & 1) + 1 } else { 1 };
        }
        let b = __cpuid(0);
        let vendor: Vec<u8> = [b.ebx, b.edx, b.ecx].iter().flat_map(|r| r.to_le_bytes()).collect();
        let capable = match &vendor[..] {
            b"GenuineIntel" => __cpuid(1).ecx & (1 << 5) != 0,
            b"AuthenticAMD" => __cpuid(0x8000_0001).ecx & (1 << 2) != 0,
            _ => return 0,
        };
        if !capable {
            return 0;
        }
        if IsProcessorFeaturePresent(PF_VIRT_FIRMWARE_ENABLED).as_bool() {
            return 3;
        }
        // Server SKUs and SLAT-capable CPUs: 5 with NX, else 6; otherwise 6.
        if (is_server() || IsProcessorFeaturePresent(PF_SECOND_LEVEL_ADDRESS_TRANSLATION).as_bool()) && IsProcessorFeaturePresent(PF_NX_ENABLED).as_bool() {
            return 5;
        }
        return 6;
    }
    #[allow(unreachable_code)]
    0
}

/// `RunTimeSettings::IsServer`: the product type is a server or a domain controller.
#[cfg(target_arch = "x86_64")]
pub fn is_server() -> bool {
    use windows::Win32::System::SystemInformation::OSVERSIONINFOEXW;
    let mut v = OSVERSIONINFOEXW { dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOEXW>() as u32, ..Default::default() };
    unsafe { tm_sys::nt::RtlGetVersion(&mut v as *mut _ as *mut _) >= 0 && (2..=3).contains(&v.wProductType) }
}

fn processor_name() -> String {
    let mut buf = [0u16; 128];
    let mut size = std::mem::size_of_val(&buf) as u32;
    let r = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, w!("HARDWARE\\DESCRIPTION\\System\\CentralProcessor\\0"), w!("ProcessorNameString"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size))
    };
    if r.is_err() {
        return String::new();
    }
    let s = String::from_utf16_lossy(&buf[..(size as usize / 2).saturating_sub(1).min(buf.len())]);
    s.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn live() {
        let c = super::cpu_static();
        println!("{c:?}");
        assert!(!c.name.is_empty() && c.logical > 0 && c.cores > 0 && c.sockets > 0, "{c:?}");
    }
}
