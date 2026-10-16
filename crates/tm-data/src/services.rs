//! Running Win32 services and the processes hosting them, for the service rows the
//! Processes page shows under each host process (observed in the first elevated run:
//! "FlexNet Licensing Service 64" under "Activation Licensing Service").

use serde::Serialize;
use windows::core::PCWSTR;
use windows::Win32::System::Services::{
    CloseServiceHandle, EnumServicesStatusExW, OpenSCManagerW, OpenServiceW, SERVICE_QUERY_CONFIG, ENUM_SERVICE_STATUS_PROCESSW, SC_ENUM_PROCESS_INFO, SC_MANAGER_ENUMERATE_SERVICE,
    SERVICE_ACTIVE, SERVICE_WIN32,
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
