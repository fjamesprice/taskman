//! WinUI 2.8 for an unpackaged exe, and the framework's `resources.pri` copied next to the exe
//! because MRT in an unpackaged process only reads `<exe dir>\resources.pri` and WinUI 2 keeps
//! its theme XAML there (spikes\SPIKES.md).
//!
//! Windows 11: the Dynamic Dependencies API adds a WinUI framework package
//! (`Microsoft.UI.Xaml.CBS`, else the Store `Microsoft.UI.Xaml.2.8`) to the process package graph.
//! The API only exists in kernelbase from build 22000, so it is looked up at runtime; a static
//! import keeps the exe from loading at all on Windows 10.
//!
//! Windows 10 (or when that fails): `Microsoft.UI.Xaml.dll` is loaded by full path from the
//! installed `Microsoft.UI.Xaml.2.8` package folder. Nothing is added to the package graph, so
//! `RoGetActivationFactory` doesn't know the WinUI classes; windows-core then falls back to
//! `LoadLibraryExA("Microsoft.UI.Xaml.dll")` + `DllGetActivationFactory`, and that name resolves
//! to the module already loaded here. The DLL imports only system DLLs (no VCLibs).

use crate::log;
use windows::core::{w, Error, Result, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows::Win32::Security::PSID;
use windows::Win32::Storage::Packaging::Appx::*;
use windows::Win32::System::LibraryLoader::*;

/// MinVersion 8.2501.31001.0, the oldest 2.8 servicing release the spike was tested against.
const MIN_VERSION: u64 = (8u64 << 48) | (2501u64 << 32) | (31001u64 << 16);

const STORE_FAMILY: &str = "Microsoft.UI.Xaml.2.8_8wekyb3d8bbwe";

/// `ERROR_INSTALL_PACKAGE_NOT_FOUND` as an HRESULT: no usable WinUI 2.8 framework is installed.
pub const E_WINUI_MISSING: HRESULT = HRESULT(0x80073CF1u32 as i32);

pub fn has_package_identity() -> bool {
    let mut len = 0u32;
    unsafe { GetCurrentPackageFullName(&mut len, None) != windows::Win32::Foundation::APPMODEL_ERROR_NO_PACKAGE }
}

/// Makes WinUI 2 available to this process and makes sure `resources.pri` next to the exe
/// matches it. Returns the framework's package full name.
pub fn add_winui() -> Result<String> {
    if let Some(api) = MddApi::get() {
        if std::env::var_os("TM_WINUI_STORE").is_none() {
            match api.add(w!("Microsoft.UI.Xaml.CBS_8wekyb3d8bbwe"), 9u64 << 48) {
                Ok(n) => return Ok(n),
                Err(e) => log!("Microsoft.UI.Xaml.CBS unavailable ({e:?}); using Microsoft.UI.Xaml.2.8"),
            }
        }
        match api.add(&windows::core::HSTRING::from(STORE_FAMILY), MIN_VERSION) {
            Ok(n) => return Ok(n),
            Err(e) => log!("dynamic dependency on {STORE_FAMILY} failed ({e:?}); loading it by path"),
        }
    } else {
        log!("no Dynamic Dependencies API (Windows 10); loading {STORE_FAMILY} by path");
    }
    load_by_path()
}

type TryCreateFn = unsafe extern "system" fn(
    PSID,
    PCWSTR,
    PACKAGE_VERSION,
    PackageDependencyProcessorArchitectures,
    PackageDependencyLifetimeKind,
    PCWSTR,
    CreatePackageDependencyOptions,
    *mut PWSTR,
) -> HRESULT;
type AddFn = unsafe extern "system" fn(PCWSTR, i32, AddPackageDependencyOptions, *mut PACKAGEDEPENDENCY_CONTEXT, *mut PWSTR) -> HRESULT;

/// The OS Dynamic Dependencies API (kernelbase, Windows 11 22000+). `TM_NO_MDD` hides it, to
/// run the Windows 10 path on Windows 11.
struct MddApi {
    try_create: TryCreateFn,
    add: AddFn,
}

impl MddApi {
    fn get() -> Option<MddApi> {
        if std::env::var_os("TM_NO_MDD").is_some() {
            return None;
        }
        unsafe {
            let kb = GetModuleHandleW(w!("kernelbase.dll")).ok()?;
            let try_create = GetProcAddress(kb, windows::core::s!("TryCreatePackageDependency"))?;
            let add = GetProcAddress(kb, windows::core::s!("AddPackageDependency"))?;
            Some(MddApi {
                try_create: std::mem::transmute::<unsafe extern "system" fn() -> isize, TryCreateFn>(try_create),
                add: std::mem::transmute::<unsafe extern "system" fn() -> isize, AddFn>(add),
            })
        }
    }

    fn add<P: windows::core::Param<PCWSTR>>(&self, family: P, min_version: u64) -> Result<String> {
        unsafe {
            let mut id = PWSTR::null();
            (self.try_create)(
                PSID::default(),
                family.param().abi(),
                PACKAGE_VERSION { Anonymous: PACKAGE_VERSION_0 { Version: min_version } },
                PackageDependencyProcessorArchitectures_X64,
                PackageDependencyLifetimeKind_Process,
                PCWSTR::null(),
                CreatePackageDependencyOptions_None,
                &mut id,
            )
            .ok()?;
            let mut ctx = PACKAGEDEPENDENCY_CONTEXT::default();
            let mut full = PWSTR::null();
            (self.add)(PCWSTR(id.0), 0, AddPackageDependencyOptions_None, &mut ctx, &mut full).ok()?;
            let full_name = full.to_string().unwrap_or_default();
            log!("WinUI framework {full_name}");
            if let Some(dir) = package_path(&full_name) {
                sync_resources_pri(&dir.join("resources.pri"));
            }
            Ok(full_name)
        }
    }
}

/// Windows 10 path: the newest registered x64 `Microsoft.UI.Xaml.2.8`, loaded by full path.
fn load_by_path() -> Result<String> {
    let missing = || Error::new(E_WINUI_MISSING, format!("{STORE_FAMILY} (x64) is not installed for this user"));
    let full_name = registered_packages(STORE_FAMILY).iter().filter_map(|n| parse_full_name(n)).max_by_key(|p| p.1).ok_or_else(missing)?.0;
    let dir = package_path(&full_name).ok_or_else(missing)?;
    let dll = windows::core::HSTRING::from(dir.join("Microsoft.UI.Xaml.dll").as_os_str());
    // Kept loaded for the life of the process.
    unsafe { LoadLibraryExW(&dll, None, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_DEFAULT_DIRS)? };
    log!("WinUI framework {full_name} (loaded by path, no package graph)");
    sync_resources_pri(&dir.join("resources.pri"));
    Ok(full_name)
}

/// Full names of the packages in `family` registered for the current user.
/// `TM_NO_WINUI` pretends none are, to show the missing-framework message.
fn registered_packages(family: &str) -> Vec<String> {
    if std::env::var_os("TM_NO_WINUI").is_some() {
        return Vec::new();
    }
    let family = windows::core::HSTRING::from(family);
    unsafe {
        let (mut count, mut len) = (0u32, 0u32);
        let e = GetPackagesByPackageFamily(&family, &mut count, None, &mut len, None);
        if e != ERROR_INSUFFICIENT_BUFFER || count == 0 {
            return Vec::new();
        }
        let mut names = vec![PWSTR::null(); count as usize];
        let mut buf = vec![0u16; len as usize];
        if GetPackagesByPackageFamily(&family, &mut count, Some(names.as_mut_ptr()), &mut len, Some(PWSTR(buf.as_mut_ptr()))) != ERROR_SUCCESS {
            return Vec::new();
        }
        names.iter().take(count as usize).filter_map(|p| p.to_string().ok()).collect()
    }
}

/// `Name_Version_Arch_ResourceId_PublisherId` -> (full name, packed version) for an x64 package.
fn parse_full_name(full: &str) -> Option<(String, u64)> {
    let parts: Vec<&str> = full.split('_').collect();
    if parts.len() != 5 || !parts[2].eq_ignore_ascii_case("x64") {
        return None;
    }
    let v: Vec<u64> = parts[1].split('.').map(|s| s.parse().ok()).collect::<Option<_>>()?;
    if v.len() != 4 || v.iter().any(|&x| x > 0xFFFF) {
        return None;
    }
    Some((full.to_string(), v[0] << 48 | v[1] << 32 | v[2] << 16 | v[3]))
}

fn package_path(full_name: &str) -> Option<std::path::PathBuf> {
    let full = windows::core::HSTRING::from(full_name);
    unsafe {
        let mut len = 0u32;
        let _ = GetPackagePathByFullName(&full, &mut len, None);
        if len == 0 {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        if GetPackagePathByFullName(&full, &mut len, Some(PWSTR(buf.as_mut_ptr()))) != ERROR_SUCCESS {
            return None;
        }
        Some(String::from_utf16_lossy(&buf[..len as usize - 1]).into())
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_name_parsing() {
        let (_, v) = parse_full_name("Microsoft.UI.Xaml.2.8_8.2511.26001.0_x64__8wekyb3d8bbwe").unwrap();
        assert_eq!(v, (8u64 << 48) | (2511u64 << 32) | (26001u64 << 16));
        assert!(parse_full_name("Microsoft.UI.Xaml.2.8_8.2511.26001.0_x86__8wekyb3d8bbwe").is_none());
        assert!(parse_full_name("Microsoft.UI.Xaml.2.8_8.2511_x64__8wekyb3d8bbwe").is_none());
    }

    #[test]
    fn mdd_lookup_matches_os() {
        // kernelbase has the API from Windows 11 (22000).
        // OSVERSIONINFOW: size, major, minor, build, platform, CSD version.
        let mut v = [0u32; 5 + 64];
        v[0] = std::mem::size_of_val(&v) as u32;
        assert!(unsafe { tm_sys::nt::RtlGetVersion(v.as_mut_ptr().cast()) } >= 0);
        let build = v[3];
        assert_eq!(MddApi::get().is_some(), build >= 22000, "build {build}");
    }
}
