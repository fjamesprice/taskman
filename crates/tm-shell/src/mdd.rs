//! WinUI 2.8 for an unpackaged exe: the Dynamic Dependencies API adds the
//! `Microsoft.UI.Xaml.2.8` framework package to the process package graph, and the framework's
//! `resources.pri` is copied next to the exe because MRT in an unpackaged process only reads
//! `<exe dir>\resources.pri` and WinUI 2 keeps its theme XAML there (spikes\SPIKES.md).

use crate::log;
use windows::core::{w, Result, PCWSTR, PWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::Storage::Packaging::Appx::*;

/// MinVersion 8.2501.31001.0, the oldest 2.8 servicing release the spike was tested against.
const MIN_VERSION: u64 = (8u64 << 48) | (2501u64 << 32) | (31001u64 << 16);

pub fn has_package_identity() -> bool {
    let mut len = 0u32;
    unsafe { GetCurrentPackageFullName(&mut len, None) != windows::Win32::Foundation::APPMODEL_ERROR_NO_PACKAGE }
}

/// Adds a WinUI 2 framework to the package graph (CBS, else the Store 2.8 package) and makes
/// sure `resources.pri` next to the exe matches it. Returns the framework's package full name.
pub fn add_winui() -> Result<String> {
    let force_store = std::env::var_os("TM_WINUI_STORE").is_some();
    if !force_store {
        match add(w!("Microsoft.UI.Xaml.CBS_8wekyb3d8bbwe"), 9u64 << 48) {
            Ok(n) => return Ok(n),
            Err(e) => log!("Microsoft.UI.Xaml.CBS unavailable ({e:?}); using Microsoft.UI.Xaml.2.8"),
        }
    }
    add(w!("Microsoft.UI.Xaml.2.8_8wekyb3d8bbwe"), MIN_VERSION)
}

fn add(family: PCWSTR, min_version: u64) -> Result<String> {
    unsafe {
        let id = TryCreatePackageDependency(
            windows::Win32::Security::PSID::default(),
            family,
            PACKAGE_VERSION { Anonymous: PACKAGE_VERSION_0 { Version: min_version } },
            PackageDependencyProcessorArchitectures_X64,
            PackageDependencyLifetimeKind_Process,
            PCWSTR::null(),
            CreatePackageDependencyOptions_None,
        )?;
        let mut ctx = PACKAGEDEPENDENCY_CONTEXT::default();
        let mut full = PWSTR::null();
        AddPackageDependency(PCWSTR(id.0), 0, AddPackageDependencyOptions_None, &mut ctx, Some(&mut full))?;
        let full_name = full.to_string().unwrap_or_default();
        log!("WinUI framework {full_name}");

        let mut len = 0u32;
        let _ = GetPackagePathByFullName(PCWSTR(full.0), &mut len, None);
        let mut buf = vec![0u16; len as usize];
        if GetPackagePathByFullName(PCWSTR(full.0), &mut len, Some(PWSTR(buf.as_mut_ptr()))) == ERROR_SUCCESS {
            let dir = String::from_utf16_lossy(&buf[..len as usize - 1]);
            sync_resources_pri(&std::path::Path::new(&dir).join("resources.pri"));
        }
        Ok(full_name)
    }
}

fn sync_resources_pri(src: &std::path::Path) {
    if std::env::var_os("TM_NO_PRI_SYNC").is_some() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else { return };
    let dst = exe.with_file_name("resources.pri");
    let same = match (std::fs::metadata(src), std::fs::metadata(&dst)) {
        (Ok(a), Ok(b)) => a.len() == b.len() && a.modified().ok() <= b.modified().ok(),
        _ => false,
    };
    if !same {
        match std::fs::copy(src, &dst) {
            Ok(n) => log!("copied {} ({n} bytes) next to the exe", src.display()),
            Err(e) => log!("could not copy {}: {e}", src.display()),
        }
    }
}
