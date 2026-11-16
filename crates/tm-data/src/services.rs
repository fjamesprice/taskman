//! Running Win32 services and the processes hosting them, for the service rows the
//! Processes page shows under each host process (observed in the first elevated run:
//! "FlexNet Licensing Service 64" under "Activation Licensing Service").

use serde::Serialize;
use windows::core::PCWSTR;
use windows::Win32::System::Services::{
    CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW, SERVICE_QUERY_CONFIG, ENUM_SERVICE_STATUS_PROCESSW, ENUM_SERVICE_TYPE, SC_ENUM_PROCESS_INFO, SC_MANAGER_ENUMERATE_SERVICE,
    SERVICE_ACTIVE, SERVICE_STATE_ALL, SERVICE_WIN32,
};

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct Service {
    pub name: String,
    pub display_name: String,
    pub pid: u32,
    pub state: u32,
    /// The service started (or moved to another process) after the collector's first sample.
    /// Task Manager renames a split service host ("-s") to "Service Host: <name>" when it gets
    /// a status-change notification for the service (`UpdateServiceDescription`), which only
    /// happens for changes after it started.
    #[serde(default)]
    pub started_since_launch: bool,
    /// `OpenServiceW(SERVICE_QUERY_CONFIG)` succeeds for this caller (cached per name).
    #[serde(default)]
    pub config_accessible: bool,
    #[serde(default)]
    pub service_type: u32,
    #[serde(default)]
    pub service_flags: u32,
    /// `SERVICE_CONFIG_LAUNCH_PROTECTED` (0 none, 1 windows, 2 windows-light, 3 antimalware-light).
    #[serde(default)]
    pub launch_protected: u32,
}

/// One row of the Services page, as `WdcServiceCache` keeps it (`taskmgr-exe.md` 16).
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize, PartialEq)]
pub struct ServiceEntry {
    pub name: String,
    pub display_name: String,
    pub pid: u32,
    /// SERVICE_STOPPED (1) ... SERVICE_PAUSED (7).
    pub state: u32,
    /// The argument after `-k` of an svchost.exe service's command line, else empty.
    pub group: String,
}

static ALL_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether samples carry `all()` (only while the Services page shows: the enumeration of every
/// service costs an RPC to the service control manager each refresh).
pub fn set_all_wanted(on: bool) {
    ALL_WANTED.store(on, std::sync::atomic::Ordering::Relaxed);
}

pub fn all_wanted() -> bool {
    ALL_WANTED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Every Win32 service and per-user service instance in any state, in the service control
/// manager's order (`WdcServiceCache::_EnumerateServices`: `EnumServicesStatusExW` with
/// `SC_ENUM_PROCESS_INFO`, type 0xB0, `SERVICE_STATE_ALL`). A service the caller can't open
/// with `SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS` is left out, as `_AddService` leaves it
/// out. The group is read once per service name (`AssignGroupStringAndExePath`).
pub fn all() -> Vec<ServiceEntry> {
    static GROUPS: std::sync::Mutex<Option<std::collections::HashMap<String, Option<String>>>> = std::sync::Mutex::new(None);
    let mut out = Vec::new();
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) else { return out };
        let mut buf: Vec<u64> = vec![0; 128 * 1024 / 8];
        let mut groups = GROUPS.lock().unwrap();
        let groups = groups.get_or_insert_with(Default::default);
        for _ in 0..3 {
            let (mut needed, mut count, mut resume) = (0u32, 0u32, 0u32);
            let bytes = core::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8);
            let r = EnumServicesStatusExW(scm, SC_ENUM_PROCESS_INFO, ENUM_SERVICE_TYPE(0xB0), SERVICE_STATE_ALL, Some(bytes), &mut needed, &mut count, Some(&mut resume), PCWSTR::null());
            if r.is_err() {
                if needed as usize > buf.len() * 8 {
                    buf.resize(needed as usize / 8 + 512, 0);
                    continue;
                }
                break;
            }
            let items = core::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize);
            for it in items {
                let name = it.lpServiceName.to_string().unwrap_or_default();
                let group = groups.entry(name.clone()).or_insert_with(|| service_group(scm, &name)).clone();
                let Some(group) = group else { continue };
                out.push(ServiceEntry {
                    name,
                    display_name: it.lpDisplayName.to_string().unwrap_or_default(),
                    pid: it.ServiceStatusProcess.dwProcessId,
                    state: it.ServiceStatusProcess.dwCurrentState.0,
                    group,
                });
            }
            break;
        }
        let _ = CloseServiceHandle(scm);
    }
    out
}

/// None when the service can't be opened; else the svchost group (empty for other services).
unsafe fn service_group(scm: windows::Win32::System::Services::SC_HANDLE, name: &str) -> Option<String> {
    use windows::Win32::System::Services::{QueryServiceConfigW, QUERY_SERVICE_CONFIGW, SERVICE_QUERY_STATUS};
    let w: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
    let h = unsafe { OpenServiceW(scm, PCWSTR(w.as_ptr()), SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS) }.ok()?;
    let mut need = 0u32;
    let _ = unsafe { QueryServiceConfigW(h, None, 0, &mut need) };
    let mut buf = vec![0u64; (need as usize / 8) + 1];
    let ok = unsafe { QueryServiceConfigW(h, Some(buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW), (buf.len() * 8) as u32, &mut need) }.is_ok();
    let _ = unsafe { CloseServiceHandle(h) };
    if !ok {
        return Some(String::new());
    }
    let cfg = unsafe { &*(buf.as_ptr() as *const QUERY_SERVICE_CONFIGW) };
    let path = unsafe { cfg.lpBinaryPathName.to_string() }.unwrap_or_default();
    Some(svchost_group(&path))
}

/// `AssignGroupStringAndExePath`: the command line is split with `CommandLineToArgvW`; when the
/// first argument's file name is svchost.exe, the group is the argument after the first `-k`
/// (both compared without case), if there is one and it isn't empty.
pub fn svchost_group(cmdline: &str) -> String {
    let args = argv(cmdline);
    let Some(exe) = args.first() else { return String::new() };
    let file = exe.rsplit('\\').next().unwrap_or(exe);
    if !file.eq_ignore_ascii_case("svchost.exe") {
        return String::new();
    }
    match args.iter().skip(1).position(|a| a.eq_ignore_ascii_case("-k")) {
        Some(i) => args.get(i + 2).cloned().unwrap_or_default(),
        None => String::new(),
    }
}

/// The program of a service's binary path (`CommandLineToArgvW`'s first argument).
pub fn first_argument(cmdline: &str) -> Option<String> {
    argv(cmdline).into_iter().next().filter(|a| !a.is_empty())
}

fn argv(cmdline: &str) -> Vec<String> {
    use windows::Win32::UI::Shell::CommandLineToArgvW;
    let w: Vec<u16> = cmdline.encode_utf16().chain(Some(0)).collect();
    let mut n = 0i32;
    unsafe {
        let p = CommandLineToArgvW(PCWSTR(w.as_ptr()), &mut n);
        if p.is_null() {
            return Vec::new();
        }
        let v = (0..n as usize).map(|i| (*p.add(i)).to_string().unwrap_or_default()).collect();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(p as *mut _)));
        v
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn group_from_command_line() {
        use super::svchost_group as g;
        assert_eq!(g(r"C:\WINDOWS\system32\svchost.exe -k LocalServiceNetworkRestricted -p"), "LocalServiceNetworkRestricted");
        assert_eq!(g(r"C:\WINDOWS\System32\svchost.exe -K netsvcs"), "netsvcs");
        assert_eq!(g(r#""C:\Program Files\x\svc.exe" -k foo"#), "");
        assert_eq!(g(r"C:\WINDOWS\system32\svchost.exe -p"), "");
        assert_eq!(g(r"C:\WINDOWS\system32\svchost.exe -k"), "");
    }
}

pub fn running() -> Vec<Service> {
    let mut out = Vec::new();
    unsafe {
        let Ok(scm) = OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_ENUMERATE_SERVICE) else { return out };
        let mut needed = 0u32;
        let mut count = 0u32;
        let mut resume = 0u32;
        let mut buf: Vec<u64> = vec![0; 64 * 1024 / 8];
        loop {
            let bytes = core::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, buf.len() * 8);
            let r = EnumServicesStatusExW(scm, SC_ENUM_PROCESS_INFO, SERVICE_WIN32, SERVICE_ACTIVE, Some(bytes), &mut needed, &mut count, Some(&mut resume), PCWSTR::null());
            let items = core::slice::from_raw_parts(buf.as_ptr() as *const ENUM_SERVICE_STATUS_PROCESSW, count as usize);
            for it in items {
                out.push(Service {
                    name: it.lpServiceName.to_string().unwrap_or_default(),
                    display_name: it.lpDisplayName.to_string().unwrap_or_default(),
                    pid: it.ServiceStatusProcess.dwProcessId,
                    state: it.ServiceStatusProcess.dwCurrentState.0,
                    started_since_launch: false,
                    config_accessible: false,
                    service_type: it.ServiceStatusProcess.dwServiceType.0,
                    service_flags: it.ServiceStatusProcess.dwServiceFlags.0,
                    launch_protected: 0,
                });
            }
            if r.is_ok() {
                break;
            }
            if needed as usize > buf.len() * 8 {
                buf.resize(needed as usize / 8 + 1, 0);
            } else if count == 0 {
                break;
            }
        }
        static ACCESS: std::sync::Mutex<Option<std::collections::HashMap<String, (bool, u32)>>> = std::sync::Mutex::new(None);
        let mut cache = ACCESS.lock().unwrap();
        let cache = cache.get_or_insert_with(Default::default);
        for s in out.iter_mut() {
            let (acc, prot) = *cache.entry(s.name.clone()).or_insert_with(|| {
                let w: Vec<u16> = s.name.encode_utf16().chain(Some(0)).collect();
                match OpenServiceW(scm, PCWSTR(w.as_ptr()), SERVICE_QUERY_CONFIG) {
                    Ok(h) => {
                        let mut buf = [0u32; 4];
                        let mut need = 0u32;
                        let ok = windows::Win32::System::Services::QueryServiceConfig2W(
                            h,
                            windows::Win32::System::Services::SERVICE_CONFIG_LAUNCH_PROTECTED,
                            Some(core::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u8, 16)),
                            &mut need,
                        )
                        .is_ok();
                        let _ = CloseServiceHandle(h);
                        (true, if ok { buf[0] } else { 0 })
                    }
                    Err(_) => (false, 0),
                }
            });
            s.config_accessible = acc;
            s.launch_protected = prot;
        }
        let _ = CloseServiceHandle(scm);
    }
    out
}
