//! `NtQuerySystemInformation(SystemProcessInformation = 5)`.
//!
//! Layout from `datalayer.md` section 1 and `taskmgr-exe.md` (offsets `SPI+0x..`). On build
//! 26200 class 5 appends a 0x170-byte `SYSTEM_PROCESS_INFORMATION_EXTENSION` after the
//! thread array, before the image name (runtime-checked in phase 0).

use crate::nt::{self, class, NtStatus, STATUS_INFO_LENGTH_MISMATCH};
use core::ffi::c_void;
use core::mem::size_of;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UnicodeString {
    pub length: u16,
    pub maximum_length: u16,
    pub buffer: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemProcessInformation {
    pub next_entry_offset: u32,                 // 0x00
    pub number_of_threads: u32,                 // 0x04
    pub working_set_private_size: u64,          // 0x08
    pub hard_fault_count: u32,                  // 0x10
    pub number_of_threads_high_watermark: u32,  // 0x14
    pub cycle_time: u64,                        // 0x18
    pub create_time: i64,                       // 0x20
    pub user_time: i64,                         // 0x28
    pub kernel_time: i64,                       // 0x30
    pub image_name: UnicodeString,              // 0x38
    pub base_priority: i32,                     // 0x48
    pub unique_process_id: usize,               // 0x50
    pub inherited_from_unique_process_id: usize, // 0x58
    pub handle_count: u32,                      // 0x60
    pub session_id: u32,                        // 0x64
    pub unique_process_key: usize,              // 0x68
    pub peak_virtual_size: usize,               // 0x70
    pub virtual_size: usize,                    // 0x78
    pub page_fault_count: u32,                  // 0x80
    pub peak_working_set_size: usize,           // 0x88
    pub working_set_size: usize,                // 0x90
    pub quota_peak_paged_pool_usage: usize,     // 0x98
    pub quota_paged_pool_usage: usize,          // 0xA0
    pub quota_peak_non_paged_pool_usage: usize, // 0xA8
    pub quota_non_paged_pool_usage: usize,      // 0xB0
    pub pagefile_usage: usize,                  // 0xB8
    pub peak_pagefile_usage: usize,             // 0xC0
    pub private_page_count: usize,              // 0xC8
    pub read_operation_count: i64,              // 0xD0
    pub write_operation_count: i64,             // 0xD8
    pub other_operation_count: i64,             // 0xE0
    pub read_transfer_count: i64,               // 0xE8
    pub write_transfer_count: i64,              // 0xF0
    pub other_transfer_count: i64,              // 0xF8
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemThreadInformation {
    pub kernel_time: i64,      // 0x00
    pub user_time: i64,        // 0x08
    pub create_time: i64,      // 0x10
    pub wait_time: u32,        // 0x18
    pub start_address: usize,  // 0x20
    pub unique_process: usize, // 0x28
    pub unique_thread: usize,  // 0x30
    pub priority: i32,         // 0x38
    pub base_priority: i32,    // 0x3C
    pub context_switches: u32, // 0x40
    pub thread_state: u32,     // 0x44
    pub wait_reason: u32,      // 0x48
}

/// `KWAIT_REASON::Suspended`. Task Manager marks a process Suspended when every thread
/// waits for this reason (`taskmgr-exe.md` 4.1).
pub const WAIT_REASON_SUSPENDED: u32 = 5;

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct SystemProcessInformationExtension {
    pub bytes_read: u64,               // 0x000, DiskCounters
    pub bytes_written: u64,            // 0x008
    pub read_operation_count: u64,     // 0x010
    pub write_operation_count: u64,    // 0x018
    pub flush_operation_count: u64,    // 0x020
    pub context_switches: u64,         // 0x028
    pub flags: u32,                    // 0x030: HasStrongId:1, Classification:4, BackgroundActivityModerated:1
    pub user_sid_offset: u32,          // 0x034, from the start of the SPI entry
    pub package_full_name_offset: u32, // 0x038, from the start of the SPI entry
    pub _pad: u32,
    pub energy_values: [u8; 0x110],    // 0x040, PROCESS_ENERGY_VALUES
    pub app_id_offset: u32,            // 0x150
    pub _pad2: u32,
    pub shared_commit_charge: u64,     // 0x158
    pub job_object_id: u32,            // 0x160
    pub spare: u32,                    // 0x164
    pub process_sequence_number: u64,  // 0x168
}

impl SystemProcessInformationExtension {
    /// `ext.Flags >> 1 & 0xF`: 0 normal, 1 system, 2 secure system, 3 memory compression,
    /// 4 registry (`datalayer.md`, PDU+0x00).
    pub fn classification(&self) -> u32 {
        (self.flags >> 1) & 0xF
    }
    pub fn background_activity_moderated(&self) -> bool {
        (self.flags >> 5) & 1 != 0
    }
}

pub const SPI_SIZE: usize = 0x100;
pub const THREAD_SIZE: usize = 0x50;
pub const EXT_SIZE: usize = 0x170;

/// One entry of the process list, borrowed from a [`ProcessBuffer`].
#[derive(Clone, Copy)]
pub struct ProcessEntry<'a> {
    pub spi: &'a SystemProcessInformation,
    pub threads: &'a [SystemThreadInformation],
    pub ext: Option<&'a SystemProcessInformationExtension>,
    entry: &'a [u8],
    name: &'a [u16],
}

impl<'a> ProcessEntry<'a> {
    pub fn pid(&self) -> u32 {
        self.spi.unique_process_id as u32
    }
    pub fn parent_pid(&self) -> u32 {
        self.spi.inherited_from_unique_process_id as u32
    }
    /// Image name as UTF-16, without the terminating NUL; empty for the Idle process.
    pub fn image_name(&self) -> &'a [u16] {
        self.name
    }
    /// Variable-length data the extension points to (SID, package full name, AppId), by
    /// offset from the start of this entry.
    pub fn bytes_at(&self, offset: u32, len: usize) -> Option<&'a [u8]> {
        let o = offset as usize;
        if o == 0 || o.checked_add(len)? > self.entry.len() {
            return None;
        }
        Some(&self.entry[o..o + len])
    }
    /// NUL-terminated UTF-16 string at `offset` from the entry start.
    pub fn wstr_at(&self, offset: u32) -> Option<Vec<u16>> {
        let o = offset as usize;
        if o == 0 || o >= self.entry.len() {
            return None;
        }
        let tail = &self.entry[o..];
        let mut out = Vec::new();
        for c in tail.chunks_exact(2) {
            let w = u16::from_le_bytes([c[0], c[1]]);
            if w == 0 {
                break;
            }
            out.push(w);
        }
        Some(out)
    }
    /// The process user SID bytes from the extension, if any.
    pub fn user_sid(&self) -> Option<&'a [u8]> {
        let ext = self.ext?;
        let head = self.bytes_at(ext.user_sid_offset, 8)?;
        let sub = head[1] as usize;
        self.bytes_at(ext.user_sid_offset, 8 + 4 * sub)
    }
    pub fn package_full_name(&self) -> Option<Vec<u16>> {
        let ext = self.ext?;
        self.wstr_at(ext.package_full_name_offset).filter(|s| !s.is_empty())
    }
    /// True when every thread waits with `WaitReason == Suspended` (and there is a thread).
    pub fn all_threads_suspended(&self) -> bool {
        !self.threads.is_empty() && self.threads.iter().all(|t| t.wait_reason == WAIT_REASON_SUSPENDED)
    }
}

/// Reusable, 8-byte-aligned buffer for class 5.
#[derive(Default)]
pub struct ProcessBuffer {
    words: Vec<u64>,
    len: usize,
}

impl ProcessBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Queries class 5 the way `ProcessDataGenerator::QueryProcessInformation` does: grow to
    /// the returned size rounded up to 4 KB on `STATUS_INFO_LENGTH_MISMATCH`, at most 3
    /// calls. The buffer is kept between calls, so steady state is one syscall.
    pub fn query(&mut self) -> Result<(), NtStatus> {
        let mut last = STATUS_INFO_LENGTH_MISMATCH;
        for _ in 0..3 {
            let bytes = self.words.len() * 8;
            let mut ret = 0u32;
            let st = unsafe {
                nt::NtQuerySystemInformation(
                    class::SYSTEM_PROCESS_INFORMATION,
                    self.words.as_mut_ptr() as *mut c_void,
                    bytes as u32,
                    &mut ret,
                )
            };
            if nt::nt_success(st) {
                self.len = (ret as usize).min(bytes);
                return Ok(());
            }
            last = st;
            if st == STATUS_INFO_LENGTH_MISMATCH {
                // Round up to 4 KB, plus headroom so a process starting between calls
                // does not cost another round trip.
                let want = ((ret as usize + 0x4000) + 0xFFF) & !0xFFF;
                self.words.resize(want / 8, 0);
            } else {
                break;
            }
        }
        self.len = 0;
        Err(last)
    }

    pub fn bytes(&self) -> &[u8] {
        unsafe { core::slice::from_raw_parts(self.words.as_ptr() as *const u8, self.len) }
    }

    /// Loads a buffer captured elsewhere (tests, recorded snapshots). `base` is the address
    /// the buffer had when it was filled, so embedded string pointers can be resolved.
    pub fn from_bytes(data: &[u8]) -> Self {
        let mut words = vec![0u64; data.len().div_ceil(8)];
        unsafe {
            core::ptr::copy_nonoverlapping(data.as_ptr(), words.as_mut_ptr() as *mut u8, data.len());
        }
        Self { words, len: data.len() }
    }

    pub fn iter(&self) -> ProcessIter<'_> {
        ProcessIter { buf: self.bytes(), base: self.words.as_ptr() as usize, off: 0, done: self.len < SPI_SIZE }
    }
}

pub struct ProcessIter<'a> {
    buf: &'a [u8],
    base: usize,
    off: usize,
    done: bool,
}

impl<'a> Iterator for ProcessIter<'a> {
    type Item = ProcessEntry<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done {
            return None;
        }
        let off = self.off;
        if off + SPI_SIZE > self.buf.len() {
            self.done = true;
            return None;
        }
        // SAFETY: the buffer is 8-byte aligned and entries start at 8-byte multiples.
        let spi = unsafe { &*(self.buf.as_ptr().add(off) as *const SystemProcessInformation) };
        let end = if spi.next_entry_offset == 0 {
            self.done = true;
            self.buf.len()
        } else {
            self.off = off + spi.next_entry_offset as usize;
            (off + spi.next_entry_offset as usize).min(self.buf.len())
        };
        let entry = &self.buf[off..end];
        let n = spi.number_of_threads as usize;
        let threads_end = SPI_SIZE + n * THREAD_SIZE;
        let threads: &[SystemThreadInformation] = if threads_end <= entry.len() {
            unsafe { core::slice::from_raw_parts(entry.as_ptr().add(SPI_SIZE) as *const _, n) }
        } else {
            &[]
        };
        // The extension follows the threads when the entry is long enough to hold it and
        // the image name (if any) starts after it.
        let name_off = if spi.image_name.buffer != 0 {
            spi.image_name.buffer.checked_sub(self.base + off)
        } else {
            None
        };
        let ext_fits = threads_end + EXT_SIZE <= entry.len()
            && name_off.map_or(true, |o| o >= threads_end + EXT_SIZE);
        let ext = if ext_fits {
            Some(unsafe { &*(entry.as_ptr().add(threads_end) as *const SystemProcessInformationExtension) })
        } else {
            None
        };
        // ProcessDataUnit2+0x98 reads ImageName.Buffer as a NUL-terminated string; Length
        // is not used. Here Length bounds it, which gives the same text for valid entries.
        let name: &[u16] = match name_off {
            Some(o) if o + spi.image_name.length as usize <= entry.len() && o % 2 == 0 => unsafe {
                core::slice::from_raw_parts(entry.as_ptr().add(o) as *const u16, spi.image_name.length as usize / 2)
            },
            _ => &[],
        };
        Some(ProcessEntry { spi, threads, ext, entry, name })
    }
}

const _: () = assert!(size_of::<SystemProcessInformation>() == SPI_SIZE);
const _: () = assert!(size_of::<SystemThreadInformation>() == THREAD_SIZE);
const _: () = assert!(size_of::<SystemProcessInformationExtension>() == EXT_SIZE);

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::offset_of;

    #[test]
    fn spi_offsets_match_phase0_notes() {
        // taskmgr-exe.md / datalayer.md SPI+0x.. offsets
        assert_eq!(offset_of!(SystemProcessInformation, working_set_private_size), 0x08);
        assert_eq!(offset_of!(SystemProcessInformation, cycle_time), 0x18);
        assert_eq!(offset_of!(SystemProcessInformation, create_time), 0x20);
        assert_eq!(offset_of!(SystemProcessInformation, user_time), 0x28);
        assert_eq!(offset_of!(SystemProcessInformation, kernel_time), 0x30);
        assert_eq!(offset_of!(SystemProcessInformation, image_name), 0x38);
        assert_eq!(offset_of!(SystemProcessInformation, image_name) + offset_of!(UnicodeString, buffer), 0x40);
        assert_eq!(offset_of!(SystemProcessInformation, base_priority), 0x48);
        assert_eq!(offset_of!(SystemProcessInformation, unique_process_id), 0x50);
        assert_eq!(offset_of!(SystemProcessInformation, inherited_from_unique_process_id), 0x58);
        assert_eq!(offset_of!(SystemProcessInformation, handle_count), 0x60);
        assert_eq!(offset_of!(SystemProcessInformation, session_id), 0x64);
        assert_eq!(offset_of!(SystemProcessInformation, page_fault_count), 0x80);
        assert_eq!(offset_of!(SystemProcessInformation, peak_working_set_size), 0x88);
        assert_eq!(offset_of!(SystemProcessInformation, working_set_size), 0x90);
        assert_eq!(offset_of!(SystemProcessInformation, quota_paged_pool_usage), 0xA0);
        assert_eq!(offset_of!(SystemProcessInformation, quota_non_paged_pool_usage), 0xB0);
        assert_eq!(offset_of!(SystemProcessInformation, private_page_count), 0xC8);
        assert_eq!(offset_of!(SystemProcessInformation, read_operation_count), 0xD0);
        assert_eq!(offset_of!(SystemProcessInformation, other_transfer_count), 0xF8);
    }

    #[test]
    fn thread_offsets() {
        assert_eq!(offset_of!(SystemThreadInformation, kernel_time), 0x00);
        assert_eq!(offset_of!(SystemThreadInformation, user_time), 0x08);
        assert_eq!(offset_of!(SystemThreadInformation, create_time), 0x10);
        assert_eq!(offset_of!(SystemThreadInformation, unique_thread), 0x30);
        // taskmgr-exe.md 4.1: SPI + 0x148 + i*0x50 is the first thread's WaitReason
        assert_eq!(SPI_SIZE + offset_of!(SystemThreadInformation, wait_reason), 0x148);
    }

    #[test]
    fn extension_offsets() {
        assert_eq!(offset_of!(SystemProcessInformationExtension, bytes_read), 0x00);
        assert_eq!(offset_of!(SystemProcessInformationExtension, bytes_written), 0x08);
        assert_eq!(offset_of!(SystemProcessInformationExtension, flags), 0x30);
        assert_eq!(offset_of!(SystemProcessInformationExtension, energy_values), 0x40);
        assert_eq!(offset_of!(SystemProcessInformationExtension, job_object_id), 0x160);
        assert_eq!(offset_of!(SystemProcessInformationExtension, process_sequence_number), 0x168);
    }

    #[test]
    fn live_query_has_extension_and_self() {
        let mut b = ProcessBuffer::new();
        b.query().expect("class 5");
        let me = std::process::id();
        let mut found = false;
        let mut n = 0;
        for e in b.iter() {
            n += 1;
            let ext_expected = e.pid() != 0;
            if ext_expected {
                assert!(e.ext.is_some(), "pid {} has no extension", e.pid());
            }
            if e.pid() == me {
                found = true;
                let name = String::from_utf16_lossy(e.image_name());
                assert!(name.to_ascii_lowercase().ends_with(".exe"), "{name}");
                // Class 5 leaves UserSidOffset/PackageFullNameOffset at 0 (only class 148
                // appends the strings), so the SID has to come from the token.
                assert!(e.user_sid().is_none());
                assert!(e.spi.number_of_threads >= 1);
            }
        }
        assert!(n > 10);
        assert!(found);
    }
}

#[cfg(test)]
mod probe {
    use super::*;
    #[test]
    #[ignore]
    fn dump_self_extension() {
        let mut b = ProcessBuffer::new();
        b.query().unwrap();
        let me = std::process::id();
        for e in b.iter() {
            if e.pid() == me || e.pid() == 4 {
                let x = e.ext.unwrap();
                println!("pid {} entry_len {:#x} threads {} name_ptr_off {:#x}", e.pid(), e.entry.len(), e.threads.len(),
                    e.spi.image_name.buffer.wrapping_sub(e.entry.as_ptr() as usize));
                println!("flags {:#x} sid_off {:#x} pkg_off {:#x} app_off {:#x} job {:#x} seq {:#x} shared {:#x}",
                    x.flags, x.user_sid_offset, x.package_full_name_offset, x.app_id_offset, x.job_object_id, x.process_sequence_number, x.shared_commit_charge);
                let ext_off = SPI_SIZE + e.threads.len() * THREAD_SIZE;
                for (i, c) in e.entry[ext_off..ext_off + EXT_SIZE].chunks(16).enumerate() {
                    println!("{:#05x}: {:02x?}", i * 16, c);
                }
                let tail = &e.entry[ext_off + EXT_SIZE..];
                println!("tail {:02x?}", &tail[..tail.len().min(160)]);
            }
        }
    }
}
