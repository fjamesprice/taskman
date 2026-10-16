//! System-wide information classes: processor times (8), memory usage (182), superfetch
//! page lists (79), memory compression (109), performance counters (2), basic info (0).
//! Layouts from `datalayer.md` section 4 and `datalayer-cpu.md`.

use crate::nt::{self, class, NtStatus, STATUS_BUFFER_TOO_SMALL};
use core::ffi::c_void;
use core::mem::size_of;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemBasicInformation {
    pub reserved: u32,
    pub timer_resolution: u32,
    pub page_size: u32, // 0x08
    pub number_of_physical_pages: u32,
    pub lowest_physical_page_number: u32,
    pub highest_physical_page_number: u32,
    pub allocation_granularity: u32,
    pub minimum_user_mode_address: usize,
    pub maximum_user_mode_address: usize,
    pub active_processors_affinity_mask: usize,
    pub number_of_processors: i8,
}

/// `SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION`, 0x30 bytes, 100 ns units.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemProcessorPerformanceInformation {
    pub idle_time: i64,      // 0x00
    pub kernel_time: i64,    // 0x08, includes idle
    pub user_time: i64,      // 0x10
    pub dpc_time: i64,       // 0x18
    pub interrupt_time: i64, // 0x20
    pub interrupt_count: u32, // 0x28
}

/// `SYSTEM_MEMORY_USAGE_INFORMATION` (class 182), 0x38 bytes, all bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemMemoryUsageInformation {
    pub total_physical_bytes: u64,
    pub available_bytes: u64,
    pub resident_available_bytes: i64,
    pub committed_bytes: u64,
    pub shared_committed_bytes: u64,
    pub commit_limit_bytes: u64,
    pub peak_commitment_bytes: u64,
}

/// `SYSTEM_PERFORMANCE_INFORMATION` (class 2). Task Manager queries 0x178 bytes and reads
/// the pool page counts at +0x70/+0x74; the head is spelled out, the rest kept opaque.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SystemPerformanceInformation {
    pub idle_process_time: i64,
    pub io_read_transfer_count: i64,
    pub io_write_transfer_count: i64,
    pub io_other_transfer_count: i64,
    pub io_read_operation_count: u32,
    pub io_write_operation_count: u32,
    pub io_other_operation_count: u32,
    pub available_pages: u32,  // 0x2C
    pub committed_pages: u32,  // 0x30
    pub commit_limit: u32,     // 0x34
    pub peak_commitment: u32,  // 0x38
    pub page_fault_count: u32, // 0x3C
    pub copy_on_write_count: u32,
    pub transition_count: u32,
    pub cache_transition_count: u32,
    pub demand_zero_count: u32,
    pub page_read_count: u32,
    pub page_read_io_count: u32,
    pub cache_read_count: u32,
    pub cache_io_count: u32,
    pub dirty_pages_write_count: u32,
    pub dirty_write_io_count: u32,
    pub mapped_pages_write_count: u32,
    pub mapped_write_io_count: u32,
    pub paged_pool_pages: u32,     // 0x70
    pub non_paged_pool_pages: u32, // 0x74
    pub rest: [u8; 0x178 - 0x78],
}

impl Default for SystemPerformanceInformation {
    fn default() -> Self {
        unsafe { core::mem::zeroed() }
    }
}

/// `SUPERFETCH_INFORMATION` header for class 79.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SuperfetchInformation {
    pub version: u32,    // 0x2D
    pub magic: u32,      // 'Chuk'
    pub info_class: u32, // 16 = SuperfetchMemoryListQuery
    pub data: *mut c_void,
    pub length: u32,
}

pub const SUPERFETCH_VERSION: u32 = 0x2D;
pub const SUPERFETCH_MAGIC: u32 = 0x6B75_6843; // "Chuk"
pub const SUPERFETCH_MEMORY_LIST_QUERY: u32 = 16;

/// One node of `PF_MEMORY_LIST_INFO`, page counts.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct PfMemoryListNode {
    pub node: u64,
    pub standby_low: u64,
    pub standby_medium: u64,
    pub standby_high: u64,
    pub free: u64,
    pub modified: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PageLists {
    pub standby: u64,
    pub free: u64,
    pub modified: u64,
}

/// `SYSTEM_STORE_INFORMATION` header for class 109.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SystemStoreInformation {
    pub version: u32, // 1
    pub store_class: u32, // 22 = MemCompressionInfo
    pub data: *mut c_void,
    pub length: u32,
}

pub const STORE_CLASS_MEM_COMPRESSION_INFO: u32 = 22;

/// `SM_MEM_COMPRESSION_INFO_REQUEST`, 0x30 bytes, version 4 (what Task Manager sends).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct MemCompressionInfo {
    pub version: u32, // low 8 bits
    pub compression_pid: u32,
    pub working_set_size: u64,
    pub total_data_compressed: u64,
    pub total_compressed_size: u64,
    pub total_unique_data_compressed: u64,
    pub _reserved: u64,
}

const _: () = assert!(size_of::<SystemProcessorPerformanceInformation>() == 0x30);
const _: () = assert!(size_of::<SystemMemoryUsageInformation>() == 0x38);
const _: () = assert!(size_of::<SystemPerformanceInformation>() == 0x178);
const _: () = assert!(size_of::<PfMemoryListNode>() == 0x30);
const _: () = assert!(size_of::<MemCompressionInfo>() == 0x30);
const _: () = assert!(size_of::<SystemBasicInformation>() == 0x40);

pub fn basic_information() -> Result<SystemBasicInformation, NtStatus> {
    unsafe { nt::query_fixed(class::SYSTEM_BASIC_INFORMATION) }
}

pub fn memory_usage() -> Result<SystemMemoryUsageInformation, NtStatus> {
    unsafe { nt::query_fixed(class::SYSTEM_MEMORY_USAGE_INFORMATION) }
}

pub fn performance_information() -> Result<SystemPerformanceInformation, NtStatus> {
    unsafe { nt::query_fixed(class::SYSTEM_PERFORMANCE_INFORMATION) }
}

/// Processor times for one processor group (`NtQuerySystemInformationEx(8, &group)`), the
/// way `RUMHelpers::CPU::GetSystemResourceUsageFromNtQuerySystemInformation` does it.
pub fn processor_performance(group: u16, count: usize, out: &mut Vec<SystemProcessorPerformanceInformation>) -> Result<(), NtStatus> {
    out.clear();
    out.resize(count, SystemProcessorPerformanceInformation::default());
    let mut ret = 0u32;
    let st = unsafe {
        nt::NtQuerySystemInformationEx(
            class::SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION,
            &group as *const u16 as *const c_void,
            2,
            out.as_mut_ptr() as *mut c_void,
            (count * 0x30) as u32,
            &mut ret,
        )
    };
    if nt::nt_success(st) {
        out.truncate(ret as usize / 0x30);
        Ok(())
    } else {
        Err(st)
    }
}

/// Superfetch per-node page lists, summed over nodes. `buf` is reused across calls.
pub fn page_lists(buf: &mut Vec<u64>) -> Result<PageLists, NtStatus> {
    if buf.is_empty() {
        buf.resize(0x10 / 8 + 6 * 4, 0);
    }
    for _ in 0..4 {
        let mut sf = SuperfetchInformation {
            version: SUPERFETCH_VERSION,
            magic: SUPERFETCH_MAGIC,
            info_class: SUPERFETCH_MEMORY_LIST_QUERY,
            data: buf.as_mut_ptr() as *mut c_void,
            length: (buf.len() * 8) as u32,
        };
        let mut ret = 0u32;
        let st = unsafe {
            nt::NtQuerySystemInformation(
                class::SYSTEM_SUPERFETCH_INFORMATION,
                &mut sf as *mut _ as *mut c_void,
                size_of::<SuperfetchInformation>() as u32,
                &mut ret,
            )
        };
        if st == STATUS_BUFFER_TOO_SMALL {
            let want = (sf.length as usize).max(buf.len() * 16);
            buf.resize(want.div_ceil(8), 0);
            continue;
        }
        if !nt::nt_success(st) {
            return Err(st);
        }
        let head = buf[0];
        let version = head as u32;
        if version != 1 {
            return Err(-1);
        }
        let node_count = (buf[1] & 0xFFFF_FFFF) as usize;
        let mut pl = PageLists::default();
        for i in 0..node_count {
            let base = 2 + i * 6;
            if base + 6 > buf.len() {
                break;
            }
            pl.standby += buf[base + 1] + buf[base + 2] + buf[base + 3];
            pl.free += buf[base + 4];
            pl.modified += buf[base + 5];
        }
        return Ok(pl);
    }
    Err(STATUS_BUFFER_TOO_SMALL)
}

/// Memory compression store info (class 109 / MemCompressionInfo, request version 4).
pub fn mem_compression() -> Result<MemCompressionInfo, NtStatus> {
    let mut req = MemCompressionInfo { version: 4, ..Default::default() };
    let mut ssi = SystemStoreInformation {
        version: 1,
        store_class: STORE_CLASS_MEM_COMPRESSION_INFO,
        data: &mut req as *mut _ as *mut c_void,
        length: size_of::<MemCompressionInfo>() as u32,
    };
    let st = unsafe {
        nt::NtQuerySystemInformation(
            class::SYSTEM_STORE_INFORMATION,
            &mut ssi as *mut _ as *mut c_void,
            size_of::<SystemStoreInformation>() as u32,
            core::ptr::null_mut(),
        )
    };
    if nt::nt_success(st) {
        Ok(req)
    } else {
        Err(st)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::offset_of;

    #[test]
    fn offsets() {
        assert_eq!(offset_of!(SystemBasicInformation, page_size), 0x08);
        assert_eq!(offset_of!(SystemProcessorPerformanceInformation, dpc_time), 0x18);
        assert_eq!(offset_of!(SystemProcessorPerformanceInformation, interrupt_time), 0x20);
        assert_eq!(offset_of!(SystemPerformanceInformation, available_pages), 0x2C);
        assert_eq!(offset_of!(SystemPerformanceInformation, paged_pool_pages), 0x70);
        assert_eq!(offset_of!(SystemPerformanceInformation, non_paged_pool_pages), 0x74);
        assert_eq!(offset_of!(SystemMemoryUsageInformation, committed_bytes), 0x18);
        assert_eq!(offset_of!(SystemMemoryUsageInformation, commit_limit_bytes), 0x28);
        assert_eq!(offset_of!(PfMemoryListNode, free), 0x20);
        assert_eq!(offset_of!(PfMemoryListNode, modified), 0x28);
        assert_eq!(offset_of!(SuperfetchInformation, data), 0x10);
        assert_eq!(offset_of!(SuperfetchInformation, length), 0x18);
    }

    #[test]
    fn live_memory_and_processors() {
        let bi = basic_information().unwrap();
        assert_eq!(bi.page_size, 4096);
        let mu = memory_usage().unwrap();
        assert!(mu.total_physical_bytes > 1 << 30);
        assert!(mu.available_bytes < mu.total_physical_bytes);
        let pi = performance_information().unwrap();
        assert!(pi.paged_pool_pages > 0 && pi.non_paged_pool_pages > 0);
        let mut v = Vec::new();
        processor_performance(0, 64, &mut v).unwrap();
        assert!(!v.is_empty());
        assert!(v[0].kernel_time >= v[0].idle_time);
    }
}

#[cfg(test)]
mod probe {
    #[test]
    #[ignore]
    fn dump_memory_sources() {
        let mut buf = Vec::new();
        println!("page_lists {:?}", super::page_lists(&mut buf));
        println!("compression {:x?}", super::mem_compression());
        println!("usage {:?}", super::memory_usage());
    }
}
