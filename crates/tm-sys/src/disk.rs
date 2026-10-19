//! `IOCTL_DISK_PERFORMANCE` on physical disks (`WdcDiskMonitor::Query`), the static facts the
//! Disk view shows, and the volumes on each disk.

use core::ffi::c_void;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetVolumePathNamesForVolumeNameW, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE,
    IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, IOCTL_VOLUME_IS_CSV, OPEN_EXISTING,
};
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::System::Ioctl::{DISK_PERFORMANCE, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, IOCTL_DISK_PERFORMANCE, IOCTL_STORAGE_GET_HOTPLUG_INFO, IOCTL_STORAGE_QUERY_PROPERTY};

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

/// Facts `WdcDiskMonitor::ShouldIncludeDisk`, `GetDevicePropeties` and `GetDiskCapacity` read
/// once per disk.
#[derive(Clone, Copy, Debug, Default)]
pub struct DiskFacts {
    /// `STORAGE_DEVICE_DESCRIPTOR.BusType` (STORAGE_BUS_TYPE), None when the query failed.
    pub bus_type: Option<u32>,
    /// `DEVICE_SEEK_PENALTY_DESCRIPTOR.IncursSeekPenalty`, None when the query failed.
    pub seek_penalty: Option<bool>,
    /// `STORAGE_HOTPLUG_INFO`: media removable and device hotplug.
    pub removable: bool,
    pub hotplug: bool,
    /// `DISK_GEOMETRY_EX`: media type (12 = FixedMedia) and size in bytes, 0 when it failed.
    pub media_type: u32,
    pub size: u64,
}

impl PhysicalDisk {
    fn ioctl(&self, code: u32, input: Option<&[u8]>, out: &mut [u8]) -> Option<u32> {
        let mut ret = 0u32;
        unsafe {
            DeviceIoControl(
                self.handle,
                code,
                input.map(|i| i.as_ptr() as *const c_void),
                input.map(|i| i.len() as u32).unwrap_or(0),
                Some(out.as_mut_ptr() as *mut c_void),
                out.len() as u32,
                Some(&mut ret),
                None,
            )
        }
        .ok()?;
        Some(ret)
    }

    /// IOCTL_STORAGE_QUERY_PROPERTY with PropertyStandardQuery for `property`.
    fn property(&self, property: u32, out: &mut [u8]) -> Option<u32> {
        let mut q = [0u8; 12];
        q[..4].copy_from_slice(&property.to_le_bytes());
        self.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, Some(&q), out)
    }

    pub fn facts(&self) -> DiskFacts {
        let mut f = DiskFacts::default();
        // StorageDeviceProperty (0): STORAGE_DEVICE_DESCRIPTOR, BusType at +0x1c.
        let mut buf = vec![0u8; 1024];
        if self.property(0, &mut buf).is_some_and(|n| n >= 0x20) {
            f.bus_type = Some(u32::from_le_bytes(buf[0x1c..0x20].try_into().unwrap()));
        }
        // StorageDeviceSeekPenaltyProperty (7): IncursSeekPenalty at +8.
        let mut sp = [0u8; 12];
        if self.property(7, &mut sp).is_some() {
            f.seek_penalty = Some(sp[8] != 0);
        }
        let mut hp = [0u8; 8];
        if self.ioctl(IOCTL_STORAGE_GET_HOTPLUG_INFO, None, &mut hp).is_some() {
            f.removable = hp[4] != 0;
            f.hotplug = hp[6] != 0;
        }
        // DISK_GEOMETRY_EX: Geometry.MediaType at +8, DiskSize at +0x18.
        let mut g = [0u8; 0x28];
        if self.ioctl(IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None, &mut g).is_some() {
            f.media_type = u32::from_le_bytes(g[8..12].try_into().unwrap());
            f.size = u64::from_le_bytes(g[0x18..0x20].try_into().unwrap());
        }
        f
    }
}

/// One volume (`WdcDiskMonitor::GetVolumeName`, `EnumerateDiskExtents`, `GetDriveInfo`): its
/// first volume path name (a drive root such as `C:\`, a mount folder, or empty) and its disk
/// extents (disk number, starting offset, length).
#[derive(Clone, Debug, Default)]
pub struct Volume {
    pub path: String,
    pub extents: Vec<(u32, i64, i64)>,
}

/// Every volume with its extents, as `FindFirstVolumeW`/`FindNextVolumeW` list them. Cluster
/// shared volumes (IOCTL_VOLUME_IS_CSV) are left out: the original drops a disk that has one.
pub fn volumes() -> Vec<Volume> {
    let mut out = Vec::new();
    let mut name = [0u16; 261];
    unsafe {
        let Ok(find) = FindFirstVolumeW(&mut name) else { return out };
        loop {
            let len = name.iter().position(|&c| c == 0).unwrap_or(0);
            if len > 1 {
                // Open the volume without its trailing backslash.
                let mut path: Vec<u16> = name[..len - 1].to_vec();
                path.push(0);
                if let Ok(h) = CreateFileW(PCWSTR(path.as_ptr()), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, None) {
                    let mut csv = [0u8; 1];
                    let mut ret = 0u32;
                    let is_csv = DeviceIoControl(h, IOCTL_VOLUME_IS_CSV, None, 0, Some(csv.as_mut_ptr() as *mut c_void), 1, Some(&mut ret), None).is_ok() && csv[0] != 0;
                    let mut buf = vec![0u8; 8 + 24 * 32];
                    let ok = DeviceIoControl(h, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, None, 0, Some(buf.as_mut_ptr() as *mut c_void), buf.len() as u32, Some(&mut ret), None).is_ok();
                    let _ = CloseHandle(h);
                    if ok && !is_csv {
                        let n = u32::from_le_bytes(buf[0..4].try_into().unwrap()) as usize;
                        let extents = (0..n.min(32))
                            .map(|i| {
                                let e = &buf[8 + i * 24..8 + i * 24 + 24];
                                (u32::from_le_bytes(e[0..4].try_into().unwrap()), i64::from_le_bytes(e[8..16].try_into().unwrap()), i64::from_le_bytes(e[16..24].try_into().unwrap()))
                            })
                            .collect();
                        out.push(Volume { path: first_path_name(&name[..len + 1]), extents });
                    }
                }
            }
            name = [0u16; 261];
            if FindNextVolumeW(find, &mut name).is_err() {
                break;
            }
        }
        let _ = FindVolumeClose(find);
    }
    out
}

/// The first string of `GetVolumePathNamesForVolumeNameW` for a volume GUID path (with its
/// trailing backslash and terminator).
fn first_path_name(volume: &[u16]) -> String {
    unsafe {
        let mut need = 0u32;
        let _ = GetVolumePathNamesForVolumeNameW(PCWSTR(volume.as_ptr()), None, &mut need);
        if need == 0 {
            return String::new();
        }
        let mut buf = vec![0u16; need as usize];
        if GetVolumePathNamesForVolumeNameW(PCWSTR(volume.as_ptr()), Some(&mut buf), &mut need).is_err() {
            return String::new();
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
        String::from_utf16_lossy(&buf[..end])
    }
}

/// Device numbers and names of the disk interfaces (`WdcDiskMonitor` enumerates
/// GUID_DEVINTERFACE_DISK; `GetDiskFriendlyName` reads the interface's DEVPKEY_Device_InstanceId
/// and that device's DEVPKEY_NAME, the friendly name or else the description).
pub fn disk_names() -> Vec<(u32, String)> {
    use windows::Win32::Devices::DeviceAndDriverInstallation::*;
    use windows::Win32::Devices::Properties::{DEVPKEY_Device_InstanceId, DEVPKEY_NAME, DEVPROPTYPE};
    use windows::Win32::System::Ioctl::{GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_GET_DEVICE_NUMBER};
    let mut out = Vec::new();
    unsafe {
        let mut len = 0u32;
        if CM_Get_Device_Interface_List_SizeW(&mut len, &GUID_DEVINTERFACE_DISK, PCWSTR::null(), CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS || len < 2 {
            return out;
        }
        let mut list = vec![0u16; len as usize];
        if CM_Get_Device_Interface_ListW(&GUID_DEVINTERFACE_DISK, PCWSTR::null(), &mut list, CM_GET_DEVICE_INTERFACE_LIST_PRESENT) != CR_SUCCESS {
            return out;
        }
        let string_prop = |get: &dyn Fn(*mut DEVPROPTYPE, Option<*mut u8>, *mut u32) -> CONFIGRET| -> Option<Vec<u16>> {
            let mut ty = DEVPROPTYPE(0);
            let mut size = 0u32;
            let _ = get(&mut ty, None, &mut size);
            if size < 2 {
                return None;
            }
            let mut buf = vec![0u16; size as usize / 2];
            if get(&mut ty, Some(buf.as_mut_ptr() as *mut u8), &mut size) != CR_SUCCESS {
                return None;
            }
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            buf.truncate(end);
            Some(buf)
        };
        for path in list.split(|&c| c == 0).filter(|p| !p.is_empty()) {
            let mut z = path.to_vec();
            z.push(0);
            let Ok(h) = CreateFileW(PCWSTR(z.as_ptr()), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, None, OPEN_EXISTING, FILE_FLAGS_AND_ATTRIBUTES(0), None) else { continue };
            // STORAGE_DEVICE_NUMBER: DeviceType, DeviceNumber, PartitionNumber.
            let mut num = [0u32; 3];
            let mut ret = 0u32;
            let ok = DeviceIoControl(h, IOCTL_STORAGE_GET_DEVICE_NUMBER, None, 0, Some(num.as_mut_ptr() as *mut c_void), 12, Some(&mut ret), None).is_ok();
            let _ = CloseHandle(h);
            if !ok {
                continue;
            }
            let Some(mut inst) = string_prop(&|t, b, s| CM_Get_Device_Interface_PropertyW(PCWSTR(z.as_ptr()), &DEVPKEY_Device_InstanceId, t, b, s, 0)) else { continue };
            inst.push(0);
            let mut node = 0u32;
            if CM_Locate_DevNodeW(&mut node, PCWSTR(inst.as_ptr()), CM_LOCATE_DEVNODE_NORMAL) != CR_SUCCESS {
                continue;
            }
            if let Some(name) = string_prop(&|t, b, s| CM_Get_DevNode_PropertyW(node, &DEVPKEY_NAME, t, b, s, 0)) {
                out.push((num[1], String::from_utf16_lossy(&name)));
            }
        }
    }
    out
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
    fn live_facts() {
        if let Some(d) = PhysicalDisk::open(0) {
            let f = d.facts();
            println!("{f:?}");
            assert!(f.bus_type.is_some());
            assert!(f.size > 0);
        }
        let v = volumes();
        println!("{v:?}");
        let n = disk_names();
        println!("{n:?}");
        assert!(!n.is_empty());
        assert!(!v.is_empty());
    }

    #[test]
    fn live_disk0() {
        if let Some(d) = PhysicalDisk::open(0) {
            let p = d.performance().expect("IOCTL_DISK_PERFORMANCE");
            assert!(p.QueryTime > 0);
        }
    }
}
