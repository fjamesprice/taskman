//! Kernel performance counter queries (`api-ms-win-core-pcw-l1-1-0`, implemented in
//! kernelbase). Undocumented; signatures from the call sites in
//! `PcwDataSource::PcwDataSource` 0x18004fbbc and `PcwDataSource::Query` 0x180050328 of
//! TaskManagerDataLayer.dll (ev_96f30f8f658bd5538fedf0db9de187c8d666f7072d3dfdb755d853f77ddd6c76,
//! assembly ev_b1da1f62ad13f3f33a8c9766cac3076cc0e9d17cd4f6ac6fb2a72c48092480be).
//!
//! ```text
//! DWORD PcwCreateQuery(HANDLE* query, DWORD flags /* 0 */);
//! DWORD PcwAddQueryItem(DWORD* item_id, HANDLE query, BOOLEAN by_name /* 1 */,
//!                       const UNICODE_STRING* counter_set, const UNICODE_STRING* instance,
//!                       DWORD instance_id /* -1 */, ULONG64 counter_mask, ULONG64 reserved /* 0 */);
//! NTSTATUS PcwCollectData(HANDLE query, void* buffer, DWORD size, DWORD* needed); // 0x80000005 to grow
//! ```
//!
//! Result buffer, as `PcwDataSource::Query` walks it:
//! `buf+4` u32 offset of the item block; `block+4` u32 offset (from the block) of the first
//! instance, `block+8` i32 instance count. Instance: `+0` u32 size, `+8` u32 offset of the
//! first counter, `+0xC` i32 counter count, `+0x10` NUL-terminated UTF-16 name. Counter:
//! `+0` u32 size, `+4` u16 counter id, `+8` u64 raw value.

use crate::kuser;
use crate::spi::UnicodeString;
use core::ffi::c_void;

pub const ERROR_MORE_DATA: u32 = 0xEA;
/// `PcwCollectData` returns an NTSTATUS; `STATUS_BUFFER_OVERFLOW` and
/// `STATUS_BUFFER_TOO_SMALL` mean "grow". (The DataLayer converts it to an HRESULT and
/// compares against `HRESULT_FROM_WIN32(ERROR_MORE_DATA)`, observed at runtime here.)
pub const STATUS_BUFFER_OVERFLOW: u32 = 0x8000_0005;
pub const STATUS_BUFFER_TOO_SMALL: u32 = 0xC000_0023;

#[link(name = "api-ms-win-core-pcw-l1-1-0", kind = "raw-dylib")]
extern "system" {
    fn PcwCreateQuery(query: *mut *mut c_void, flags: u32) -> u32;
    fn PcwAddQueryItem(
        item_id: *mut u32,
        query: *mut c_void,
        by_name: u8,
        counter_set: *const UnicodeString,
        instance: *const UnicodeString,
        instance_id: u32,
        counter_mask: u64,
        reserved: u64,
    ) -> u32;
    fn PcwCollectData(query: *mut c_void, buffer: *mut c_void, size: u32, needed: *mut u32) -> u32;
}

#[link(name = "kernel32", kind = "raw-dylib")]
extern "system" {
    fn CloseHandle(h: *mut c_void) -> i32;
}

fn ustr(s: &[u16]) -> UnicodeString {
    UnicodeString { length: (s.len() * 2) as u16, maximum_length: (s.len() * 2) as u16, buffer: s.as_ptr() as usize }
}

/// One PCW query on one counter set, instance pattern and counter mask.
pub struct Query {
    handle: *mut c_void,
    buf: Vec<u64>,
    len: usize,
    /// KUSER system time before and after the last `PcwCollectData`.
    pub t_before: i64,
    pub t_after: i64,
}

unsafe impl Send for Query {}

impl Drop for Query {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { CloseHandle(self.handle) };
        }
    }
}

impl Query {
    pub fn new(counter_set: &str, instance: &str, counter_mask: u64) -> Result<Self, u32> {
        let mut h = core::ptr::null_mut();
        let e = unsafe { PcwCreateQuery(&mut h, 0) };
        if e != 0 {
            return Err(e);
        }
        let q = Query { handle: h, buf: Vec::new(), len: 0, t_before: 0, t_after: 0 };
        let set: Vec<u16> = counter_set.encode_utf16().collect();
        let inst: Vec<u16> = instance.encode_utf16().collect();
        let (us, ui) = (ustr(&set), ustr(&inst));
        let mut item = 0u32;
        let e = unsafe { PcwAddQueryItem(&mut item, h, 1, &us, &ui, u32::MAX, counter_mask, 0) };
        if e != 0 {
            return Err(e);
        }
        Ok(q)
    }

    /// `PcwCollectData` with up to 10 tries, growing on `ERROR_MORE_DATA`, stamping the KUSER
    /// time before and after (`TmQueryPcwCounter` / `PcwDataSource::Query`).
    pub fn collect(&mut self) -> Result<(), u32> {
        let mut last = 0;
        for _ in 0..10 {
            let mut needed = 0u32;
            self.t_before = kuser::system_time();
            let e = unsafe {
                PcwCollectData(self.handle, self.buf.as_mut_ptr() as *mut c_void, (self.buf.len() * 8) as u32, &mut needed)
            };
            self.t_after = kuser::system_time();
            if e == 0 {
                self.len = (needed as usize).min(self.buf.len() * 8);
                if self.len == 0 {
                    self.len = self.buf.len() * 8;
                }
                return Ok(());
            }
            last = e;
            if e != ERROR_MORE_DATA && e != STATUS_BUFFER_OVERFLOW && e != STATUS_BUFFER_TOO_SMALL {
                break;
            }
            let want = (needed as usize).max(256);
            self.buf.resize(want.div_ceil(8), 0);
        }
        self.len = 0;
        Err(last)
    }

    /// Midpoint timestamp, `before/2 + after/2` as both binaries compute it.
    pub fn timestamp(&self) -> i64 {
        self.t_before / 2 + self.t_after / 2
    }

    pub fn bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.buf.as_ptr() as *const u8, self.len) }
    }

    pub fn instances(&self) -> Instances<'_> {
        Instances::parse(self.bytes())
    }
}

fn rd32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|s| u32::from_le_bytes(s.try_into().unwrap()))
}
fn rd16(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes(s.try_into().unwrap()))
}
fn rd64(b: &[u8], o: usize) -> Option<u64> {
    b.get(o..o + 8).map(|s| u64::from_le_bytes(s.try_into().unwrap()))
}

pub struct Instances<'a> {
    buf: &'a [u8],
    off: usize,
    left: i32,
}

impl<'a> Instances<'a> {
    pub fn parse(buf: &'a [u8]) -> Self {
        let empty = Instances { buf, off: 0, left: 0 };
        let Some(block) = rd32(buf, 4).map(|v| v as usize) else { return empty };
        let (Some(first), Some(count)) = (rd32(buf, block + 4), rd32(buf, block + 8)) else { return empty };
        Instances { buf, off: block + first as usize, left: count as i32 }
    }
}

#[derive(Clone, Copy)]
pub struct Instance<'a> {
    buf: &'a [u8],
    off: usize,
}

impl<'a> Instance<'a> {
    pub fn name(&self) -> String {
        let mut v = Vec::new();
        let mut o = self.off + 0x10;
        while let Some(c) = rd16(self.buf, o) {
            if c == 0 {
                break;
            }
            v.push(c);
            o += 2;
        }
        String::from_utf16_lossy(&v)
    }

    /// `(counter id, raw value)` pairs in buffer order.
    pub fn counters(&self) -> impl Iterator<Item = (u16, u64)> + 'a {
        let buf = self.buf;
        let first = rd32(buf, self.off + 8).unwrap_or(0) as usize;
        let count = rd32(buf, self.off + 0xC).unwrap_or(0) as i32;
        let mut o = self.off + first;
        (0..count.max(0)).map_while(move |_| {
            let size = rd32(buf, o)? as usize;
            let id = rd16(buf, o + 4)?;
            let v = rd64(buf, o + 8)?;
            o += size.max(1);
            Some((id, v))
        })
    }

    pub fn counter(&self, id: u16) -> Option<u64> {
        self.counters().find(|(i, _)| *i == id).map(|(_, v)| v)
    }
}

impl<'a> Iterator for Instances<'a> {
    type Item = Instance<'a>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.left <= 0 || self.off + 0x10 > self.buf.len() {
            return None;
        }
        self.left -= 1;
        let inst = Instance { buf: self.buf, off: self.off };
        let size = rd32(self.buf, self.off).unwrap_or(0) as usize;
        if size == 0 {
            self.left = 0;
        }
        self.off += size;
        Some(inst)
    }
}

/// Counter ids of "Processor Information" (`pcw.md`, `taskmgr-exe.md` 1.6).
pub mod processor_information {
    pub const SET: &str = "Processor Information";
    pub const PROCESSOR_TIME: u16 = 0; // idle, PERF_100NSEC_TIMER_INV
    pub const PRIVILEGED_TIME: u16 = 2;
    pub const DPC_TIME: u16 = 4;
    pub const INTERRUPT_TIME: u16 = 5;
    pub const PARKING_STATUS: u16 = 16;
    pub const PROCESSOR_UTILITY: u16 = 26;
    pub const PROCESSOR_UTILITY_BASE: u16 = 27;
    pub const PRIVILEGED_UTILITY: u16 = 28;
    pub const PRIVILEGED_UTILITY_BASE: u16 = 29;
    pub const ACTUAL_FREQUENCY: u16 = 33;
    pub const ACTUAL_FREQUENCY_BASE: u16 = 34;
    /// DataLayer `CpuDataSource` and `CRUMPCHelper` mask: 4, 5, 26, 27.
    pub const MASK_DATALAYER: u64 = 0x0C00_0030;
    /// `WdcCpuMonitor::InitializePCWQuery` mask: 0, 2, 16, 26-29, 33, 34.
    pub const MASK_CPU_MONITOR: u64 = 0x6_3C01_0005;
}

pub mod filesystem_disk_activity {
    pub const SET: &str = "FileSystem Disk Activity";
    pub const BYTES_READ: u16 = 0;
    pub const BYTES_WRITTEN: u16 = 1;
    pub const MASK: u64 = 3;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masks_decode_to_the_documented_counters() {
        use processor_information::*;
        let bits = |m: u64| (0..64).filter(|b| m >> b & 1 != 0).collect::<Vec<_>>();
        assert_eq!(bits(MASK_DATALAYER), vec![4, 5, 26, 27]);
        assert_eq!(bits(MASK_CPU_MONITOR), vec![0, 2, 16, 26, 27, 28, 29, 33, 34]);
    }

    #[test]
    fn live_processor_information() {
        use processor_information::*;
        let mut q = Query::new(SET, "*", MASK_DATALAYER | MASK_CPU_MONITOR).expect("query");
        q.collect().expect("collect");
        let names: Vec<String> = q.instances().map(|i| i.name()).collect();
        assert!(names.iter().any(|n| n == "_Total"), "{names:?}");
        assert!(names.iter().any(|n| n == "0,0"), "{names:?}");
        let total = q.instances().find(|i| i.name() == "_Total").unwrap();
        let ids: Vec<u16> = total.counters().map(|c| c.0).collect();
        for id in [0u16, 2, 4, 5, 16, 26, 27, 28, 29, 33, 34] {
            assert!(ids.contains(&id), "counter {id} missing from {ids:?}");
        }
        assert!(total.counter(PROCESSOR_UTILITY_BASE).unwrap() > 0);
    }
}

#[cfg(test)]
mod probe {
    #[test]
    #[ignore]
    fn fs_disk_activity_instances() {
        use super::filesystem_disk_activity::*;
        let mut q = super::Query::new(SET, "*", MASK).expect("query");
        q.collect().expect("collect");
        for i in q.instances() {
            println!("instance {:?} {:?}", i.name(), i.counters().collect::<Vec<_>>());
        }
    }
}
