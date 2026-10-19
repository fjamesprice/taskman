//! Static facts of each physical disk for Performance > Disk, read once (`WdcDiskMonitor::AddDisk`,
//! `ShouldIncludeDisk`, `GetDevicePropeties`, `GetDiskCapacity`, `GetVolumeName`,
//! `GetDriveInfo`, `GetDiskFriendlyName`; `AtmDiskView::GetDiskDrives`, `FindSystemDrive`,
//! `FindPageFile`). Findings: `taskmgr-exe.md` section 15.

use tm_sys::disk::{self, PhysicalDisk};
use windows::core::w;
use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_MULTI_SZ};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;

/// `DiskType` (`_GetDiskTypeResourceId`): 0 Unknown, 1 SSD, 2 HDD, 3 Persistent Memory, 4 USB,
/// 5 SD, 6 Removable.
#[derive(Clone, Debug, Default)]
pub struct DiskStatic {
    pub index: u32,
    pub kind: u32,
    /// STORAGE_BUS_TYPE, 0 when the descriptor could not be read.
    pub bus: u32,
    /// `DISK_GEOMETRY_EX.DiskSize`, 0 when unknown (the Capacity row is then hidden).
    pub capacity: u64,
    /// "C: D:" (the first drive letter of each volume, in partition order), or a mount folder
    /// when no volume has a letter; None when the disk has neither (shown as "Disk N").
    pub drives: Option<String>,
    /// Sum of the lengths of the disk's volume extents.
    pub formatted: u64,
    pub system: bool,
    pub page_file: bool,
    /// DEVPKEY_NAME of the disk device (the view's resource name).
    pub name: String,
}

/// STORAGE_BUS_TYPE values the original leaves out (BusTypeFileBackedVirtual: mounted VHDs).
pub fn excluded(bus: Option<u32>) -> bool {
    bus == Some(15)
}

/// `GetDevicePropeties` and `ShouldIncludeDisk`'s hot-plug check, then `AddDisk`'s fixed-media
/// check.
pub fn disk_kind(f: &disk::DiskFacts) -> u32 {
    let mut kind = match f.bus_type {
        None => 0,
        Some(0x12) => 3,
        Some(7) => 4,
        Some(0xC) => 5,
        Some(_) => match f.seek_penalty {
            Some(false) => 1,
            _ => 2,
        },
    };
    if f.removable && f.hotplug {
        kind = 6;
    }
    if (kind == 1 || kind == 2) && f.media_type != 12 {
        kind = 0;
    }
    kind
}

/// Static facts for the disks with these indices (physical drive numbers).
pub fn disk_static(indices: &[u32]) -> Vec<DiskStatic> {
    let vols = disk::volumes();
    let names = disk::disk_names();
    let mut out: Vec<DiskStatic> = indices
        .iter()
        .map(|&index| {
            let facts = PhysicalDisk::open(index).map(|d| d.facts()).unwrap_or_default();
            // This disk's volumes in starting-offset order (`s_InsertDriveInfo`).
            let mut mine: Vec<(i64, i64, &str)> = vols.iter().flat_map(|v| v.extents.iter().filter(|e| e.0 == index).map(move |e| (e.1, e.2, v.path.as_str()))).collect();
            mine.sort_by_key(|m| m.0);
            DiskStatic {
                index,
                kind: disk_kind(&facts),
                bus: facts.bus_type.unwrap_or(0),
                capacity: facts.size,
                drives: drive_string(mine.iter().map(|m| m.2)),
                formatted: mine.iter().map(|m| m.1.max(0) as u64).sum(),
                system: false,
                page_file: false,
                name: names.iter().find(|n| n.0 == index).map(|n| n.1.clone()).unwrap_or_default(),
            }
        })
        .collect();
    find_system_drive(&mut out);
    find_page_file(&mut out);
    out
}

/// `AtmDiskView::GetDiskDrives`: "X: " for each volume with a drive letter (the lowest letter
/// of its mask; a volume path shorter than 4 characters is a drive root), blanks trimmed; with
/// no letter, the last volume's mount folder (a longer path).
fn drive_string<'a>(paths: impl Iterator<Item = &'a str>) -> Option<String> {
    let mut s = String::new();
    let mut folder: Option<&str> = None;
    for p in paths {
        let chars: Vec<char> = p.chars().collect();
        if chars.len() < 4 {
            if let Some(&c) = chars.first() {
                if c.is_alphabetic() && c >= 'A' && c <= 'Z' {
                    s.push(c);
                    s.push_str(": ");
                }
            }
        } else {
            folder = Some(p.trim_matches(' '));
        }
    }
    if s.is_empty() {
        folder.map(str::to_string)
    } else {
        Some(s.trim_matches(' ').to_string())
    }
}

/// `FindSystemDrive`: the disk whose drive string contains the first two characters of the
/// system directory ("C:"); never one shown by a mount folder.
fn find_system_drive(disks: &mut [DiskStatic]) {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n < 2 {
        return;
    }
    let sys = String::from_utf16_lossy(&buf[..2]);
    for d in disks {
        d.system = d.drives.as_deref().is_some_and(|s| !s.contains('\\') && s.contains(&sys));
    }
}

fn reg_multi_sz(value: windows::core::PCWSTR) -> Option<Vec<String>> {
    let key = w!("System\\CurrentControlSet\\Control\\Session Manager\\Memory Management");
    unsafe {
        let mut size = 0u32;
        RegGetValueW(HKEY_LOCAL_MACHINE, key, value, RRF_RT_REG_MULTI_SZ, None, None, Some(&mut size)).ok().ok()?;
        let mut buf = vec![0u16; (size as usize).div_ceil(2)];
        RegGetValueW(HKEY_LOCAL_MACHINE, key, value, RRF_RT_REG_MULTI_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)).ok().ok()?;
        buf.truncate(size as usize / 2);
        Some(buf.split(|&c| c == 0).take_while(|s| !s.is_empty()).map(String::from_utf16_lossy).collect())
    }
}

/// `FindPageFile`: the drive of the first ExistingPageFiles entry ("\??\C:\pagefile.sys") and
/// of each PagingFiles entry ("c:\pagefile.sys 0 0", or "?:\pagefile.sys" for automatic
/// management); a disk has a page file when its drive string contains one of them. Nothing is
/// marked when either value cannot be read.
fn find_page_file(disks: &mut [DiskStatic]) {
    let Some(existing) = reg_multi_sz(w!("ExistingPageFiles")) else { return };
    let existing_drive = existing.first().and_then(|e| {
        let chars: Vec<char> = e.chars().collect();
        let colon = chars.iter().position(|&c| c == ':')?;
        (colon > 0).then(|| format!("{}:", chars[colon - 1].to_uppercase()))
    });
    let Some(paging) = reg_multi_sz(w!("PagingFiles")) else { return };
    for entry in &paging {
        // The entry's first non-blank character and a colon; an all-blank entry searches for
        // the empty string, which every drive string contains.
        let first = entry.chars().find(|&c| c != ' ');
        let drive = first.map(|c| format!("{}:", c.to_uppercase())).unwrap_or_default();
        for d in disks.iter_mut() {
            let Some(s) = d.drives.as_deref() else {
                d.page_file = false;
                continue;
            };
            if d.page_file || s.contains('\\') {
                continue;
            }
            d.page_file = s.contains(&drive);
            if !d.page_file {
                if let Some(e) = &existing_drive {
                    d.page_file = s.contains(e.as_str());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drives() {
        assert_eq!(drive_string(["C:\\", "", "D:\\"].into_iter()).as_deref(), Some("C: D:"));
        assert_eq!(drive_string(["", ""].into_iter()), None);
        assert_eq!(drive_string(["", "C:\\mnt\\a\\", ""].into_iter()).as_deref(), Some("C:\\mnt\\a\\"));
    }

    #[test]
    fn live() {
        let d = disk_static(&[0, 1, 2, 3]);
        for x in &d {
            println!("{x:?}");
        }
    }
}
