//! `IOCTL_DISK_PERFORMANCE` on physical disks (`WdcDiskMonitor::Query`).

use core::ffi::c_void;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{DISK_PERFORMANCE, IOCTL_DISK_PERFORMANCE};

pub use windows::Win32::System::Ioctl::DISK_PERFORMANCE as DiskPerformance;

pub struct PhysicalDisk {
    pub index: u32,
    handle: HANDLE,
}

unsafe impl Send for PhysicalDisk {}

impl Drop for PhysicalDisk {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.handle);
        }
    }
}

impl PhysicalDisk {
    /// Opens `\\.\PhysicalDriveN` with no access rights, which is enough for
    /// `IOCTL_DISK_PERFORMANCE` (FILE_ANY_ACCESS).
    pub fn open(index: u32) -> Option<Self> {
        let path: Vec<u16> = format!("\\\\.\\PhysicalDrive{index}\0").encode_utf16().collect();
        let h = unsafe {
            CreateFileW(
                PCWSTR(path.as_ptr()),
                0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }
        .ok()?;
        Some(PhysicalDisk { index, handle: h })
    }

    pub fn performance(&self) -> Option<DISK_PERFORMANCE> {
        let mut p = DISK_PERFORMANCE::default();
        let mut ret = 0u32;
        unsafe {
            DeviceIoControl(
                self.handle,
                IOCTL_DISK_PERFORMANCE,
                None,
                0,
                Some(&mut p as *mut _ as *mut c_void),
                core::mem::size_of::<DISK_PERFORMANCE>() as u32,
                Some(&mut ret),
                None,
            )
        }
        .ok()?;
        Some(p)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::offset_of;

    #[test]
    fn layout() {
        // winioctl.h DISK_PERFORMANCE (x64)
        assert_eq!(core::mem::size_of::<DISK_PERFORMANCE>(), 0x58);
        assert_eq!(offset_of!(DISK_PERFORMANCE, BytesRead), 0x00);
        assert_eq!(offset_of!(DISK_PERFORMANCE, BytesWritten), 0x08);
        assert_eq!(offset_of!(DISK_PERFORMANCE, ReadTime), 0x10);
        assert_eq!(offset_of!(DISK_PERFORMANCE, WriteTime), 0x18);
        assert_eq!(offset_of!(DISK_PERFORMANCE, IdleTime), 0x20);
        assert_eq!(offset_of!(DISK_PERFORMANCE, ReadCount), 0x28);
        assert_eq!(offset_of!(DISK_PERFORMANCE, WriteCount), 0x2C);
        assert_eq!(offset_of!(DISK_PERFORMANCE, QueueDepth), 0x30);
        assert_eq!(offset_of!(DISK_PERFORMANCE, SplitCount), 0x34);
        assert_eq!(offset_of!(DISK_PERFORMANCE, QueryTime), 0x38);
        assert_eq!(offset_of!(DISK_PERFORMANCE, StorageDeviceNumber), 0x40);
    }

    #[test]
    fn live_disk0() {
        if let Some(d) = PhysicalDisk::open(0) {
            let p = d.performance().expect("IOCTL_DISK_PERFORMANCE");
            assert!(p.QueryTime > 0);
        }
    }
}
