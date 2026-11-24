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
use core::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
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

/// Version 10.0.18226.0: Windows 10's Windows.UI.Xaml allows XAML Islands only for processes
/// whose max tested version is at least this.
const ISLANDS_MIN_VERSION: u64 = (10u64 << 48) | (18226u64 << 16);
/// First 8 bytes of the Windows 10 supportedOS GUID {8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}, as
/// the switchback context stores it.
const WIN10_CONTEXT_GUID_LO: u64 = 0x4fe8_bfb3_8e0f_7a12;

/// Windows 10 refuses XAML Islands ("WindowsXamlManager and DesktopWindowXamlSource are
/// supported for apps targeting Windows version 10.0.18226.0 and later") while app-compat
/// quirk 0x20072 (or 0x20106 on another path) is on. Read from the 19045 binaries:
/// `CQuirksMode2::QuirkBlockXamlIslands` in Windows.UI.Xaml asks `QuirkIsEnabled`, and
/// kernel32's `QuirkIsEnabledWorker` turns the quirk on when the switchback context in
/// `PEB->pShimData` (+0x7E0) holds a max tested version (+0x18) below the quirk's version.
/// CreateProcess writes that version from the manifest's `maxversiontested`, clamped to the
/// OS version (`SbpCreateSwitchContext`, mode 2); without it, only the supportedOS major.minor
/// (10.0.0.0) is stored.
///
/// This logs each layer, and on Windows 10 (19041-19045) where the context is present but its
/// version is too low although the manifest declares a high enough one, writes the value
/// kernel32 would have written. Only this process's memory changes, before XAML reads its
/// quirks. `TM_NO_ISLAND_FIX` turns the write off; `TM_ISLAND_SIMULATE` first lowers the
/// version to 10.0.0.0, to exercise the fix on another build.
pub fn check_island_compat() {
    unsafe {
        let manifest_max = manifest_max_version_tested();
        let build = os_build();
        let quirks = quirk_fn();
        let sb = switch_context();
        if let Some(sb) = sb {
            if std::env::var_os("TM_ISLAND_SIMULATE").is_some() {
                write_version(sb, 10u64 << 48);
            }
        }
        let rd = |sb: *mut u8, o: usize| std::ptr::read_unaligned(sb.add(o) as *const u64);
        match sb {
            Some(sb) => log!(
                "island check: build {build}, manifest maxversiontested {}, switch context version {} guid {:#x}, quirks 0x20072={} 0x20106={}",
                manifest_max.map(version_string).unwrap_or_else(|| "none".into()),
                version_string(rd(sb, 0x18)),
                rd(sb, 0x30),
                quirks.map(|f| f(0x20072)).unwrap_or(-1),
                quirks.map(|f| f(0x20106)).unwrap_or(-1),
            ),
            None => log!(
                "island check: build {build}, manifest maxversiontested {}, no shim data (PEB->pShimData is null), quirks 0x20072={} 0x20106={}",
                manifest_max.map(version_string).unwrap_or_else(|| "none".into()),
                quirks.map(|f| f(0x20072)).unwrap_or(-1),
                quirks.map(|f| f(0x20106)).unwrap_or(-1),
            ),
        }
        if let Ok(exe) = std::env::current_exe() {
            let root: Vec<u16> = exe.components().take(2).collect::<std::path::PathBuf>().as_os_str().encode_wide().chain(Some(0)).collect();
            // 2 removable, 3 fixed, 4 remote.
            let ty = windows::Win32::Storage::FileSystem::GetDriveTypeW(PCWSTR(root.as_ptr()));
            log!("island check: exe drive type {ty}");
        }

        let (Some(sb), Some(max)) = (sb, manifest_max) else { return };
        let simulate = std::env::var_os("TM_ISLAND_SIMULATE").is_some();
        if !(simulate || (19041..=19045).contains(&build))
            || std::env::var_os("TM_NO_ISLAND_FIX").is_some()
            || rd(sb, 0x30) != WIN10_CONTEXT_GUID_LO
            || rd(sb, 0x18) >= ISLANDS_MIN_VERSION
            || max < ISLANDS_MIN_VERSION
        {
            return;
        }
        let target = max.min((10u64 << 48) | ((build as u64) << 16));
        if write_version(sb, target) {
            log!(
                "island check: switch context version set to {}, quirks now 0x20072={} 0x20106={}",
                version_string(target),
                quirks.map(|f| f(0x20072)).unwrap_or(-1),
                quirks.map(|f| f(0x20106)).unwrap_or(-1),
            );
        } else {
            log!("island check: switch context is not writable");
        }
    }
}

/// Highest `maxversiontested` in the process manifest (QueryActCtxW,
/// CompatibilityInformationInActivationContext).
unsafe fn manifest_max_version_tested() -> Option<u64> {
    unsafe {
        let k32 = GetModuleHandleW(w!("kernel32.dll")).ok()?;
        let q = GetProcAddress(k32, windows::core::s!("QueryActCtxW"))?;
        type QueryFn = unsafe extern "system" fn(u32, *mut c_void, *mut c_void, u32, *mut c_void, usize, *mut usize) -> i32;
        let q: QueryFn = std::mem::transmute(q);
        let mut buf = [0u64; 64];
        let mut needed = 0usize;
        // QUERY_ACTCTX_FLAG_USE_ACTIVE_ACTCTX; the main thread's active context is the process one.
        if q(4, std::ptr::null_mut(), std::ptr::null_mut(), 6, buf.as_mut_ptr().cast(), 512, &mut needed) == 0 {
            return None;
        }
        // { DWORD ElementCount; { GUID Id; DWORD Type; ULONGLONG MaxVersionTested }[] }, type 3
        // is MAXVERSIONTESTED.
        let bytes = std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), 512);
        (0..(buf[0] as u32 as usize).min(15))
            .map(|i| &bytes[8 + 32 * i..8 + 32 * (i + 1)])
            .filter(|e| u32::from_le_bytes(e[16..20].try_into().unwrap()) == 3)
            .map(|e| u64::from_le_bytes(e[24..32].try_into().unwrap()))
            .max()
    }
}

fn os_build() -> u32 {
    // OSVERSIONINFOW: size, major, minor, build, platform, CSD version.
    let mut v = [0u32; 5 + 64];
    v[0] = std::mem::size_of_val(&v) as u32;
    unsafe { tm_sys::nt::RtlGetVersion(v.as_mut_ptr().cast()) };
    if v[1] == 10 { v[3] } else { 0 }
}

type QuirkFn = unsafe extern "system" fn(u32) -> i32;

unsafe fn quirk_fn() -> Option<QuirkFn> {
    unsafe {
        let kb = GetModuleHandleW(w!("kernelbase.dll")).ok()?;
        GetProcAddress(kb, windows::core::s!("QuirkIsEnabled")).map(|f| std::mem::transmute::<_, QuirkFn>(f))
    }
}

/// `PEB->pShimData + 0x7E0` (x64 PEB offset 0x2D8).
unsafe fn switch_context() -> Option<*mut u8> {
    unsafe {
        let mut pbi = [0usize; 6];
        let mut ret = 0u32;
        let st = tm_sys::nt::NtQueryInformationProcess(-1isize as *mut c_void, 0, pbi.as_mut_ptr().cast(), 48, &mut ret);
        let peb = pbi[1] as *const u8;
        if st < 0 || peb.is_null() {
            return None;
        }
        let shim = *(peb.add(0x2D8) as *const *mut u8);
        (!shim.is_null()).then(|| shim.add(0x7E0))
    }
}

unsafe fn write_version(sb: *mut u8, v: u64) -> bool {
    use windows::Win32::System::Memory::*;
    unsafe {
        let p = sb.add(0x18);
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        if VirtualQuery(Some(p as *const c_void), &mut mbi, std::mem::size_of::<MEMORY_BASIC_INFORMATION>()) == 0
            || mbi.State != MEM_COMMIT
            || (mbi.Protect.0 & (PAGE_READWRITE.0 | PAGE_EXECUTE_READWRITE.0)) == 0
        {
            return false;
        }
        std::ptr::write_unaligned(p as *mut u64, v);
        true
    }
}

fn version_string(v: u64) -> String {
    format!("{}.{}.{}.{}", v >> 48, (v >> 32) & 0xFFFF, (v >> 16) & 0xFFFF, v & 0xFFFF)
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
