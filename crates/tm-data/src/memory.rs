//! System memory, `SystemMemoryDataSource::RunTask` and `StaticMemoryInfoProvider`
//! (`datalayer.md` section 4), plus `MEMORYSTATUSEX.dwMemoryLoad` for the Processes header
//! (`CalcSysMemMetrics`).

use serde::Serialize;
use tm_sys::sysinfo;

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Memory {
    pub total: u64,
    /// `total - SystemMemoryUsageInformation.AvailableBytes` (DataLayer `InUse`).
    pub in_use: u64,
    pub in_use_rate: f64,
    /// Original `Available`: superfetch (free + standby) pages x page size.
    pub available_original: u64,
    /// Clone `Available`: the same `AvailableBytes` sample `InUse` uses (Known bug fix).
    pub available: u64,
    pub committed: u64,
    pub commit_limit: u64,
    pub modified: u64,
    pub standby: u64,
    pub free: u64,
    pub cached: u64,
    pub paged_pool: u64,
    pub nonpaged_pool: u64,
    pub compression_enabled: bool,
    pub compressed_in_use: u64,
    pub compressed_data: u64,
    pub compressed_size: u64,
    pub memory_load: u32,
    pub page_size: u32,
    pub installed: u64,
    pub hardware_reserved: u64,
    pub ram_speed: u32,
    pub slots_used: u32,
    pub total_slots: u32,
    /// Each SMBIOS memory slot in table order: size in KB (0 when empty) and speed, for the
    /// Performance page's "Slots used" description (`AtmMemoryView::SetStaticInfo`).
    pub slots: Vec<(u64, u16)>,
    pub form_factor: u8,
    pub memory_type: u8,
}

pub struct MemoryCollector {
    sf_buf: Vec<u64>,
    page_size: u32,
    static_part: Memory,
}

impl MemoryCollector {
    pub fn new() -> Self {
        let page_size = sysinfo::basic_information().map(|b| b.page_size).unwrap_or(4096);
        let mut st = Memory { page_size, ..Default::default() };
        let mut installed_kb = 0u64;
        unsafe {
            let _ = windows::Win32::System::SystemInformation::GetPhysicallyInstalledSystemMemory(&mut installed_kb);
        }
        let mut installed = installed_kb << 10;
        let total = sysinfo::memory_usage().map(|m| m.total_physical_bytes).unwrap_or(0);
        if total > installed {
            installed = total;
        }
        st.installed = installed;
        st.hardware_reserved = installed.saturating_sub(total);
        let slots = smbios_slots();
        st.total_slots = slots.len() as u32;
        st.slots = slots.iter().map(|s| (s.size_kb, s.speed)).collect();
        let populated: Vec<_> = slots.iter().filter(|s| s.size_kb != 0).collect();
        st.slots_used = populated.len() as u32;
        if let Some(s) = populated.last() {
            st.ram_speed = s.speed as u32;
            st.form_factor = s.form_factor;
            st.memory_type = s.memory_type;
        }
        MemoryCollector { sf_buf: Vec::new(), page_size, static_part: st }
    }

    pub fn sample(&mut self) -> Memory {
        let mut m = self.static_part.clone();
        let ps = self.page_size as u64;
        if let Ok(mu) = sysinfo::memory_usage() {
            m.total = mu.total_physical_bytes;
            m.in_use = mu.total_physical_bytes.saturating_sub(mu.available_bytes);
            m.in_use_rate = if mu.total_physical_bytes != 0 { m.in_use as f64 / mu.total_physical_bytes as f64 * 100.0 } else { 0.0 };
            m.committed = mu.committed_bytes;
            m.commit_limit = mu.commit_limit_bytes;
            m.available = mu.available_bytes;
        }
        if let Ok(pl) = sysinfo::page_lists(&mut self.sf_buf) {
            m.modified = pl.modified * ps;
            m.standby = pl.standby * ps;
            m.free = pl.free * ps;
            m.cached = (pl.modified + pl.standby) * ps;
            m.available_original = (pl.free + pl.standby) * ps;
        }
        if let Ok(c) = sysinfo::mem_compression() {
            m.compression_enabled = true;
            m.compressed_in_use = c.working_set_size;
            m.compressed_data = c.total_data_compressed;
            m.compressed_size = c.total_compressed_size;
        }
        if let Ok(p) = sysinfo::performance_information() {
            m.paged_pool = p.paged_pool_pages as u64 * ps;
            m.nonpaged_pool = p.non_paged_pool_pages as u64 * ps;
        }
        let mut ms = windows::Win32::System::SystemInformation::MEMORYSTATUSEX {
            dwLength: core::mem::size_of::<windows::Win32::System::SystemInformation::MEMORYSTATUSEX>() as u32,
            ..Default::default()
        };
        if unsafe { windows::Win32::System::SystemInformation::GlobalMemoryStatusEx(&mut ms) }.is_ok() {
            m.memory_load = ms.dwMemoryLoad;
        }
        m
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct Slot {
    size_kb: u64,
    speed: u16,
    form_factor: u8,
    memory_type: u8,
}

/// SMBIOS type 17 parsing, `FUN_18004985c`.
fn smbios_slots() -> Vec<Slot> {
    use windows::Win32::System::SystemInformation::{GetSystemFirmwareTable, RSMB};
    let n = unsafe { GetSystemFirmwareTable(RSMB, 0, None) };
    if n == 0 {
        return Vec::new();
    }
    let mut buf = vec![0u8; n as usize];
    let n = unsafe { GetSystemFirmwareTable(RSMB, 0, Some(&mut buf)) } as usize;
    if n < 8 {
        return Vec::new();
    }
    // RawSMBIOSData: u8 calling method, u8 major, u8 minor, u8 dmi rev, u32 length, data
    let (major, minor) = (buf[1], buf[2]);
    let len = u32::from_le_bytes(buf[4..8].try_into().unwrap()) as usize;
    let data = &buf[8..(8 + len).min(n)];
    let mut slots = Vec::new();
    let mut off = 0usize;
    while off + 4 <= data.len() {
        let ty = data[off];
        let slen = data[off + 1] as usize;
        if slen < 4 || off + slen > data.len() {
            break;
        }
        let s = &data[off..off + slen];
        if ty == 17 && slen >= 0x17 {
            let mem_type = s[0x12];
            if !(8..=12).contains(&mem_type) {
                let size = u16::from_le_bytes([s[0x0C], s[0x0D]]);
                let speed_old = u16::from_le_bytes([s[0x15], s[0x16]]);
                let mut slot = Slot::default();
                if (1..=0xFFFE).contains(&size) && speed_old != 0 {
                    let new_layout = (major > 2 || (major == 2 && minor >= 7)) && slen >= 0x22;
                    if !new_layout {
                        slot.size_kb = if size & 0x8000 != 0 { (size & 0x7FFF) as u64 } else { (size as u64) << 10 };
                        slot.speed = speed_old;
                    } else {
                        let ext = u32::from_le_bytes(s[0x1C..0x20].try_into().unwrap());
                        slot.size_kb = (if ext != 0 { ext as u64 } else { size as u64 }) << 10;
                        slot.speed = u16::from_le_bytes([s[0x20], s[0x21]]);
                    }
                    slot.form_factor = s[0x0E];
                    slot.memory_type = mem_type;
                }
                slots.push(slot);
            }
        }
        if ty == 127 {
            break;
        }
        // skip the formatted area, then the string set (double NUL)
        let mut p = off + slen;
        while p + 1 < data.len() && !(data[p] == 0 && data[p + 1] == 0) {
            p += 1;
        }
        off = p + 2;
    }
    slots
}

#[cfg(test)]
mod tests {
    #[test]
    fn live_sample() {
        let mut c = super::MemoryCollector::new();
        let m = c.sample();
        assert!(m.total > 0 && m.in_use > 0 && m.in_use < m.total);
        assert!(m.memory_load > 0 && m.memory_load <= 100);
        assert!(m.total_slots >= m.slots_used);
    }
}
