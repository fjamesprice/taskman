//! Per-process attributes that need a process handle: image path, command line, user,
//! package, version info, token flags, mitigation policies, GUI resources.
//!
//! Static attributes are queried once per `{pid, create_time}` and shared through an `Arc`;
//! dynamic ones (priority, GDI/USER objects, power throttling) are refreshed every sample
//! through a cached handle, so steady state costs no `OpenProcess` calls.

use serde::Serialize;
use std::sync::Arc;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Security::{
    GetTokenInformation, LookupAccountSidW, TokenElevation, TokenIntegrityLevel, TokenUser, TokenVirtualizationAllowed,
    TokenVirtualizationEnabled, SID_NAME_USE, TOKEN_ELEVATION, TOKEN_QUERY, TOKEN_USER,
};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoExW, GetFileVersionInfoSizeExW, VerQueryValueW, FILE_VER_GET_NEUTRAL};
use windows::Win32::System::Threading::{
    GetPriorityClass, GetProcessInformation, IsWow64Process2, OpenProcess, OpenProcessToken, ProcessPowerThrottling,
    QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_QUERY_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

pub struct OwnedHandle(pub HANDLE);

/// A process handle and whether it carries PROCESS_VM_READ. Task Manager reads command lines
/// from the PEB, so for protected processes (no VM_READ) it has none: the Command line
/// column is empty and split service hosts are not recognized by their "-s" switch
/// (first elevated run: wscsvc, WaaSMedicSvc, AppXSvc, DoSvc hosts).
pub struct ProcHandle {
    pub h: OwnedHandle,
    pub vm_read: bool,
}
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() && !self.0 .0.is_null() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub fn open_process(pid: u32) -> Option<ProcHandle> {
    unsafe {
        if let Ok(h) = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid) {
            return Some(ProcHandle { h: OwnedHandle(h), vm_read: true });
        }
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok().map(|h| ProcHandle { h: OwnedHandle(h), vm_read: false })
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Attributes that do not change during a process's life.
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct StaticInfo {
    pub image_path: String,
    pub command_line: String,
    pub user: String,
    pub user_domain: String,
    pub package_full_name: String,
    /// `GetApplicationUserModelId`.
    pub aumid: String,
    /// DataLayer `PackageIdentity` (0x1800466a8): the package family name when the package
    /// declares fewer than two apps, otherwise the AUMID; empty without an AUMID.
    pub package_identity: String,
    /// Display name of the AUMID's app, from the package manifest.
    pub app_display_name: String,
    /// `<Properties><DisplayName>` of the package.
    pub package_display_name: String,
    /// `<Properties><PublisherDisplayName>` of the package.
    pub package_publisher: String,
    pub description: String,
    pub company: String,
    /// IMAGE_FILE_MACHINE of the process (0 when unknown).
    pub machine: u16,
    pub native_machine: u16,
    pub elevated: Option<bool>,
    /// None = not allowed, Some(false) disabled, Some(true) enabled.
    pub uac_virtualization: Option<Option<bool>>,
    pub integrity_rid: u32,
    pub is_app_container: bool,
    pub break_on_termination: bool,
    pub ui_context: Option<u32>,
    /// The handle had PROCESS_VM_READ (see `ProcHandle`).
    pub vm_read: bool,
    /// 0 unaware, 1 system, 2 per-monitor, 3 per-monitor v2, 4 unaware GDI scaled.
    pub dpi_awareness: Option<u32>,
    /// User shadow stack: None unknown, Some((enabled, strict, audit)).
    pub shadow_stack: Option<(bool, bool, bool)>,
    /// XFG: None unknown, Some((enabled, audit)).
    pub xfg: Option<(bool, bool)>,
    pub opened: bool,
}

/// Values refreshed every sample.
#[derive(Clone, Copy, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct DynamicInfo {
    pub priority_class: u32,
    pub gdi_objects: Option<u32>,
    pub user_objects: Option<u32>,
    pub power_throttled: bool,
}

/// `query_static`, plus the image path of a process this one can't open. Task Manager runs
/// elevated and opens nearly everything; the clone usually runs unelevated, where service
/// processes refuse even PROCESS_QUERY_LIMITED_INFORMATION. Without a path they would lose
/// their file description and fall out of "Windows processes" (svchost.exe and the other
/// critical paths), so the path comes from SystemProcessIdInformation, which needs no handle.
pub fn query_static_pid(pid: u32, h: Option<&ProcHandle>) -> StaticInfo {
    let mut s = query_static(h);
    if s.image_path.is_empty() && pid > 4 {
        if let Some(p) = image_path_by_pid(pid) {
            let (d, c) = version_strings(&p);
            s.description = d;
            s.company = c;
            s.image_path = p;
        }
    }
    s
}

/// `NtQuerySystemInformation(SystemProcessIdInformation)`: the NT image path of any process,
/// converted to a drive-letter path.
pub fn image_path_by_pid(pid: u32) -> Option<String> {
    #[repr(C)]
    struct Info {
        pid: usize,
        len: u16,
        max: u16,
        buf: *mut u16,
    }
    let mut buf = vec![0u16; 1024];
    let mut info = Info { pid: pid as usize, len: 0, max: (buf.len() * 2) as u16, buf: buf.as_mut_ptr() };
    let st = unsafe { tm_sys::nt::NtQuerySystemInformation(0x58, &mut info as *mut _ as *mut _, std::mem::size_of::<Info>() as u32, core::ptr::null_mut()) };
    if st < 0 || info.len == 0 {
        return None;
    }
    let nt = String::from_utf16_lossy(&buf[..info.len as usize / 2]);
    dos_path(&nt)
}

/// `\Device\HarddiskVolume3\Windows\x.exe` -> `C:\Windows\x.exe` through the drive letters'
/// device names (QueryDosDeviceW), cached for the process lifetime.
fn dos_path(nt: &str) -> Option<String> {
    use std::sync::OnceLock;
    static DEVICES: OnceLock<Vec<(String, String)>> = OnceLock::new();
    let devices = DEVICES.get_or_init(|| {
        let mut v = Vec::new();
        for l in b'A'..=b'Z' {
            let drive = format!("{}:", l as char);
            let mut target = vec![0u16; 512];
            let n = unsafe { windows::Win32::Storage::FileSystem::QueryDosDeviceW(PCWSTR(wide(&drive).as_ptr()), Some(&mut target)) };
            if n > 0 {
                let end = target.iter().position(|&c| c == 0).unwrap_or(n as usize);
                v.push((String::from_utf16_lossy(&target[..end]).to_lowercase(), drive));
            }
        }
        v
    });
    let lower = nt.to_lowercase();
    devices.iter().find_map(|(dev, drive)| {
        let rest = lower.strip_prefix(dev.as_str())?;
        rest.starts_with('\\').then(|| format!("{drive}{}", &nt[dev.len()..]))
    })
}

pub fn query_static(h: Option<&ProcHandle>) -> StaticInfo {
    let mut s = StaticInfo::default();
    let Some(h) = h else { return s };
    s.opened = true;
    s.vm_read = h.vm_read;
    let h = h.h.0;
    unsafe {
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        if QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok() {
            s.image_path = String::from_utf16_lossy(&buf[..len as usize]);
        }
        s.command_line = command_line(h).unwrap_or_default();
        let (mut pm, mut nm) = (Default::default(), Default::default());
        if IsWow64Process2(h, &mut pm, Some(&mut nm)).is_ok() {
            // pm is IMAGE_FILE_MACHINE_UNKNOWN when the process is not WOW64.
            s.native_machine = nm.0;
            s.machine = if pm.0 == 0 { nm.0 } else { pm.0 };
            // ARM64 hosts report x64 processes as native unless queried via
            // GetProcessInformation(ProcessMachineTypeInfo).
            if let Some(m) = process_machine(h) {
                s.machine = m;
            }
        }
        s.package_full_name = package_full_name(h).unwrap_or_default();
        s.aumid = aumid(h).unwrap_or_default();
        if !s.aumid.is_empty() {
            s.package_identity = package_identity(&s.aumid, &s.package_full_name);
            s.app_display_name = crate::appname::start_menu_app_name(&s.aumid)
                .or_else(|| crate::appname::shell_app_name(&s.aumid))
                .or_else(|| crate::appname::app_display_name(&s.aumid, &s.package_full_name))
                .unwrap_or_default();
            s.package_display_name = crate::appname::package_display_name(&s.package_full_name).unwrap_or_default();
            s.package_publisher = crate::appname::package_publisher(&s.package_full_name).unwrap_or_default();
        }
        let mut tok = HANDLE::default();
        if OpenProcessToken(h, TOKEN_QUERY, &mut tok).is_ok() {
            let tok = OwnedHandle(tok);
            if let Some((u, d)) = token_user(tok.0) {
                s.user = u;
                s.user_domain = d;
            }
            let mut el = TOKEN_ELEVATION::default();
            let mut ret = 0;
            if GetTokenInformation(tok.0, TokenElevation, Some(&mut el as *mut _ as *mut _), 4, &mut ret).is_ok() {
                s.elevated = Some(el.TokenIsElevated != 0);
            }
            let (mut allowed, mut enabled) = (0u32, 0u32);
            let a = GetTokenInformation(tok.0, TokenVirtualizationAllowed, Some(&mut allowed as *mut _ as *mut _), 4, &mut ret).is_ok();
            let e = GetTokenInformation(tok.0, TokenVirtualizationEnabled, Some(&mut enabled as *mut _ as *mut _), 4, &mut ret).is_ok();
            if a && e {
                s.uac_virtualization = Some(if allowed == 0 { None } else { Some(enabled != 0) });
            }
            s.integrity_rid = integrity_rid(tok.0).unwrap_or(0);
            let mut ac = 0u32;
            if GetTokenInformation(tok.0, windows::Win32::Security::TokenIsAppContainer, Some(&mut ac as *mut _ as *mut _), 4, &mut ret).is_ok() {
                s.is_app_container = ac != 0;
            }
        }
        let mut bot = 0u32;
        let st = tm_sys::nt::NtQueryInformationProcess(
            h.0,
            tm_sys::nt::process_class::PROCESS_BREAK_ON_TERMINATION,
            &mut bot as *mut _ as *mut _,
            4,
            core::ptr::null_mut(),
        );
        s.break_on_termination = st >= 0 && bot != 0;
        s.ui_context = ui_context(h);
        s.dpi_awareness = dpi_awareness(h);
        s.shadow_stack = shadow_stack(h);
        s.xfg = xfg(h);
    }
    if !s.image_path.is_empty() {
        let (d, c) = version_strings(&s.image_path);
        s.description = d;
        s.company = c;
    }
    s
}

pub fn query_dynamic(h: &OwnedHandle) -> DynamicInfo {
    use windows::Win32::System::Threading::{GetGuiResources, GR_GDIOBJECTS, GR_USEROBJECTS};
    let mut d = DynamicInfo::default();
    unsafe {
        d.priority_class = GetPriorityClass(h.0);
        let g = GetGuiResources(h.0, GR_GDIOBJECTS);
        let u = GetGuiResources(h.0, GR_USEROBJECTS);
        d.gdi_objects = Some(g);
        d.user_objects = Some(u);
        let mut st = PROCESS_POWER_THROTTLING_STATE { Version: 1, ..Default::default() };
        if GetProcessInformation(h.0, ProcessPowerThrottling, &mut st as *mut _ as *mut _, core::mem::size_of_val(&st) as u32).is_ok() {
            d.power_throttled = st.StateMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0
                && st.ControlMask & PROCESS_POWER_THROTTLING_EXECUTION_SPEED != 0;
        }
    }
    d
}

unsafe fn command_line(h: HANDLE) -> Option<String> {
    let mut len = 0u32;
    let mut buf = vec![0u8; 2048];
    for _ in 0..3 {
        let st = tm_sys::nt::NtQueryInformationProcess(
            h.0,
            tm_sys::nt::process_class::PROCESS_COMMAND_LINE_INFORMATION,
            buf.as_mut_ptr() as *mut _,
            buf.len() as u32,
            &mut len,
        );
        if st >= 0 {
            let us = &*(buf.as_ptr() as *const tm_sys::spi::UnicodeString);
            if us.buffer == 0 {
                return Some(String::new());
            }
            let s = core::slice::from_raw_parts(us.buffer as *const u16, us.length as usize / 2);
            return Some(String::from_utf16_lossy(s));
        }
        if len as usize > buf.len() {
            buf.resize(len as usize, 0);
        } else {
            return None;
        }
    }
    None
}

unsafe fn process_machine(h: HANDLE) -> Option<u16> {
    use windows::Win32::System::Threading::{ProcessMachineTypeInfo, PROCESS_MACHINE_INFORMATION};
    let mut m = PROCESS_MACHINE_INFORMATION::default();
    GetProcessInformation(h, ProcessMachineTypeInfo, &mut m as *mut _ as *mut _, core::mem::size_of_val(&m) as u32).ok()?;
    Some(m.ProcessMachine.0)
}

unsafe fn package_full_name(h: HANDLE) -> Option<String> {
    use windows::Win32::Storage::Packaging::Appx::GetPackageFullName;
    let mut len = 0u32;
    let _ = GetPackageFullName(h, &mut len, None);
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    if GetPackageFullName(h, &mut len, Some(PWSTR(buf.as_mut_ptr()))).is_ok() {
        Some(String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]))
    } else {
        None
    }
}

/// DataLayer `PackageIdentity` for an AUMID: the family when the package shows fewer than
/// two apps in the app list, otherwise the AUMID.
pub fn package_identity(aumid: &str, package_full_name: &str) -> String {
    if aumid.is_empty() {
        return String::new();
    }
    let family = aumid.split('!').next().unwrap_or("").to_string();
    let apps = crate::appname::visible_app_count(package_full_name).or_else(|| app_count(package_full_name)).unwrap_or(1);
    if apps < 2 {
        family
    } else {
        aumid.to_string()
    }
}

unsafe fn aumid(h: HANDLE) -> Option<String> {
    use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
    let mut len = 0u32;
    let _ = GetApplicationUserModelId(h, &mut len, None);
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    if GetApplicationUserModelId(h, &mut len, Some(PWSTR(buf.as_mut_ptr()))).is_ok() {
        Some(String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]))
    } else {
        None
    }
}

/// Number of applications the package manifest declares (`GetPackageApplicationIds`).
fn app_count(full_name: &str) -> Option<u32> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use windows::Win32::Storage::Packaging::Appx::{ClosePackageInfo, GetPackageApplicationIds, OpenPackageInfoByFullName};
    static CACHE: Mutex<Option<HashMap<String, u32>>> = Mutex::new(None);
    if full_name.is_empty() {
        return None;
    }
    if let Some(v) = CACHE.lock().unwrap().get_or_insert_with(HashMap::new).get(full_name) {
        return Some(*v);
    }
    let w = wide(full_name);
    let n = unsafe {
        let mut r = core::ptr::null_mut();
        if OpenPackageInfoByFullName(PCWSTR(w.as_ptr()), None, &mut r).is_err() {
            return None;
        }
        let (mut len, mut count) = (0u32, 0u32);
        let _ = GetPackageApplicationIds(r, &mut len, None, Some(&mut count));
        let mut buf = vec![0u8; len as usize];
        let ok = GetPackageApplicationIds(r, &mut len, Some(buf.as_mut_ptr()), Some(&mut count)).is_ok();
        let _ = ClosePackageInfo(r);
        if !ok {
            return None;
        }
        count
    };
    CACHE.lock().unwrap().get_or_insert_with(HashMap::new).insert(full_name.to_string(), n);
    Some(n)
}

unsafe fn token_user(tok: HANDLE) -> Option<(String, String)> {
    let mut ret = 0u32;
    let mut buf = vec![0u64; 16];
    GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), (buf.len() * 8) as u32, &mut ret).ok()?;
    let tu = &*(buf.as_ptr() as *const TOKEN_USER);
    sid_to_name(tu.User.Sid.0)
}

/// Account and domain for a SID. Cached by the caller (LookupAccountSid can be slow).
pub unsafe fn sid_to_name(sid: *mut core::ffi::c_void) -> Option<(String, String)> {
    let mut name = [0u16; 256];
    let mut dom = [0u16; 256];
    let (mut nl, mut dl) = (name.len() as u32, dom.len() as u32);
    let mut use_ = SID_NAME_USE::default();
    LookupAccountSidW(PCWSTR::null(), windows::Win32::Security::PSID(sid), Some(PWSTR(name.as_mut_ptr())), &mut nl, Some(PWSTR(dom.as_mut_ptr())), &mut dl, &mut use_).ok()?;
    Some((String::from_utf16_lossy(&name[..nl as usize]), String::from_utf16_lossy(&dom[..dl as usize])))
}

unsafe fn integrity_rid(tok: HANDLE) -> Option<u32> {
    use windows::Win32::Security::{GetSidSubAuthority, GetSidSubAuthorityCount, TOKEN_MANDATORY_LABEL};
    let mut ret = 0u32;
    let mut buf = vec![0u64; 8];
    GetTokenInformation(tok, TokenIntegrityLevel, Some(buf.as_mut_ptr() as *mut _), (buf.len() * 8) as u32, &mut ret).ok()?;
    let tml = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
    let n = *GetSidSubAuthorityCount(tml.Label.Sid);
    Some(*GetSidSubAuthority(tml.Label.Sid, n as u32 - 1))
}

/// `GetProcessUIContextInformation`: 0 desktop, 1 immersive, 2 immersive broker.
fn ui_context(h: HANDLE) -> Option<u32> {
    // user32!GetProcessUIContextInformation(HANDLE, PROCESS_UICONTEXT_INFORMATION*) needs a
    // handle with PROCESS_QUERY_LIMITED_INFORMATION.
    #[repr(C)]
    #[derive(Default)]
    struct UiContextInfo {
        context: u32,
        flags: u32,
    }
    #[link(name = "user32", kind = "raw-dylib")]
    extern "system" {
        fn GetProcessUIContextInformation(h: *mut core::ffi::c_void, info: *mut UiContextInfo) -> i32;
    }
    let mut info = UiContextInfo::default();
    let ok = unsafe { GetProcessUIContextInformation(h.0, &mut info) };
    if ok != 0 {
        Some(info.context)
    } else {
        None
    }
}

/// `FileDescription` and `CompanyName` from the version resource: the first translation in
/// `\VarFileInfo\Translation`, then 040904B0 / 040904E4 as fallbacks.
pub fn version_strings(path: &str) -> (String, String) {
    let wpath = wide(path);
    unsafe {
        let mut dummy = 0u32;
        let size = GetFileVersionInfoSizeExW(FILE_VER_GET_NEUTRAL, PCWSTR(wpath.as_ptr()), &mut dummy);
        if size == 0 {
            return Default::default();
        }
        let mut data = vec![0u8; size as usize];
        if GetFileVersionInfoExW(FILE_VER_GET_NEUTRAL, PCWSTR(wpath.as_ptr()), None, size, data.as_mut_ptr() as *mut _).is_err() {
            return Default::default();
        }
        let mut langs: Vec<String> = Vec::new();
        let mut p: *mut core::ffi::c_void = core::ptr::null_mut();
        let mut len = 0u32;
        let tr = wide("\\VarFileInfo\\Translation");
        if VerQueryValueW(data.as_ptr() as *const _, PCWSTR(tr.as_ptr()), &mut p, &mut len).as_bool() && len >= 4 {
            let pairs = core::slice::from_raw_parts(p as *const u16, len as usize / 2);
            for c in pairs.chunks_exact(2) {
                langs.push(format!("{:04x}{:04x}", c[0], c[1]));
            }
        }
        langs.push("040904b0".into());
        langs.push("040904e4".into());
        let get = |key: &str| -> Option<String> {
            for l in &langs {
                let q = wide(&format!("\\StringFileInfo\\{l}\\{key}"));
                let mut p: *mut core::ffi::c_void = core::ptr::null_mut();
                let mut len = 0u32;
                if VerQueryValueW(data.as_ptr() as *const _, PCWSTR(q.as_ptr()), &mut p, &mut len).as_bool() && len > 0 {
                    let s = core::slice::from_raw_parts(p as *const u16, len as usize);
                    let s = s.split(|c| *c == 0).next().unwrap_or(&[]);
                    return Some(String::from_utf16_lossy(s));
                }
            }
            None
        };
        (get("FileDescription").unwrap_or_default(), get("CompanyName").unwrap_or_default())
    }
}

pub type SharedStatic = Arc<StaticInfo>;

unsafe fn dpi_awareness(h: HANDLE) -> Option<u32> {
    use windows::Win32::UI::HiDpi::{
        AreDpiAwarenessContextsEqual, GetDpiAwarenessContextForProcess, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE,
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, DPI_AWARENESS_CONTEXT_UNAWARE,
        DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED,
    };
    let c = GetDpiAwarenessContextForProcess(h);
    if c.0.is_null() {
        return None;
    }
    let table = [
        (DPI_AWARENESS_CONTEXT_UNAWARE, 0),
        (DPI_AWARENESS_CONTEXT_SYSTEM_AWARE, 1),
        (DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, 2),
        (DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, 3),
        (DPI_AWARENESS_CONTEXT_UNAWARE_GDISCALED, 4),
    ];
    table.iter().find(|(t, _)| AreDpiAwarenessContextsEqual(c, *t).as_bool()).map(|(_, v)| *v)
}

unsafe fn shadow_stack(h: HANDLE) -> Option<(bool, bool, bool)> {
    use windows::Win32::System::Threading::{GetProcessMitigationPolicy, ProcessUserShadowStackPolicy};
    let mut v = 0u32;
    GetProcessMitigationPolicy(h, ProcessUserShadowStackPolicy, &mut v as *mut _ as *mut _, 4).ok()?;
    // EnableUserShadowStack:1, AuditUserShadowStack:1, SetContextIpValidation:1, ..., EnableUserShadowStackStrictMode:1 (bit 5)
    Some((v & 1 != 0, v & (1 << 5) != 0, v & 2 != 0))
}

unsafe fn xfg(h: HANDLE) -> Option<(bool, bool)> {
    use windows::Win32::System::Threading::{GetProcessMitigationPolicy, ProcessControlFlowGuardPolicy};
    let mut v = 0u32;
    GetProcessMitigationPolicy(h, ProcessControlFlowGuardPolicy, &mut v as *mut _ as *mut _, 4).ok()?;
    // EnableControlFlowGuard:1, EnableExportSuppression:1, StrictMode:1, EnableXfg:1, EnableXfgAuditMode:1
    Some((v & (1 << 3) != 0, v & (1 << 4) != 0))
}
