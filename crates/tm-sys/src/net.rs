//! The network adapter calls of `CAdapter` that the windows crate does not cover: the NDIS
//! interface parameters read through NSI (`IncludeAdapter`, `IsWifiAdapterHidden`), the
//! connection name (`GetConnectionName`), and the WLAN functions `WlanApiWrapper::Initialize`
//! loads from wlanutil.dll, wlanapi.dll and wlanhlp.dll.

use core::ffi::c_void;
use windows::core::{GUID, PCSTR};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};

/// `NPI_MS_NDIS_MODULEID` as Taskmgr.exe stores it (0x1402eacd0): length 0x18, type 1 (GUID),
/// {eb004a11-9b1a-11d4-9123-0050047759bc}.
#[repr(C)]
struct NpiModuleId {
    length: u16,
    _pad: u16,
    kind: u32,
    guid: GUID,
}

static NDIS_MODULE: NpiModuleId = NpiModuleId { length: 0x18, _pad: 0, kind: 1, guid: GUID::from_u128(0xeb004a11_9b1a_11d4_9123_0050047759bc) };

#[link(name = "nsi", kind = "raw-dylib")]
extern "system" {
    fn NsiGetAllParameters(
        store: u32,
        module: *const NpiModuleId,
        object: u32,
        key: *const c_void,
        key_len: u32,
        rw: *mut c_void,
        rw_len: u32,
        ro_dynamic: *mut c_void,
        ro_dynamic_len: u32,
        ro_static: *mut c_void,
        ro_static_len: u32,
    ) -> u32;
    fn NsiGetParameter(store: u32, module: *const NpiModuleId, object: u32, key: *const c_void, key_len: u32, struct_type: u32, param: *mut c_void, param_len: u32, offset: u32) -> u32;
}

#[link(name = "iphlpapi", kind = "raw-dylib")]
extern "system" {
    fn NhGetInterfaceNameFromDeviceGuid(guid: *const GUID, name: *mut u16, size: *mut u32, cache: i32, refresh: i32) -> u32;
}

/// `CAdapter::IncludeAdapter`'s NDIS check: the interface's read-write parameters (0x444
/// bytes, object 0 of the active store) and the dword at 0x440, which is 1 for the Hyper-V
/// host vNICs (measured). True when the call fails or that dword is not 1.
pub fn ndis_included(luid: u64) -> bool {
    let mut rw = [0u8; 0x444];
    let r = unsafe { NsiGetAllParameters(1, &NDIS_MODULE, 0, &luid as *const u64 as *const c_void, 8, rw.as_mut_ptr() as *mut c_void, rw.len() as u32, core::ptr::null_mut(), 0, core::ptr::null_mut(), 0) };
    r != 0 || u32::from_le_bytes([rw[0x440], rw[0x441], rw[0x442], rw[0x443]]) != 1
}

/// `CAdapter::IsWifiAdapterHidden`: the byte at 0x282 of NDIS object 1's read-write parameters
/// (set for the Wi-Fi Direct virtual adapters).
pub fn ndis_hidden(luid: u64) -> bool {
    let mut b = 0u8;
    let r = unsafe { NsiGetParameter(1, &NDIS_MODULE, 1, &luid as *const u64 as *const c_void, 8, 1, &mut b as *mut u8 as *mut c_void, 1, 0x282) };
    r == 0 && b != 0
}

/// `CAdapter::GetConnectionName`: the connection's name ("Ethernet 3"), empty on failure.
pub fn connection_name(guid: &GUID) -> String {
    let mut buf = [0u16; 257];
    let mut size = 0x200u32;
    let r = unsafe { NhGetInterfaceNameFromDeviceGuid(guid, buf.as_mut_ptr(), &mut size, 0, 1) };
    if r != 0 {
        return String::new();
    }
    let n = buf.iter().position(|c| *c == 0).unwrap_or(256);
    String::from_utf16_lossy(&buf[..n])
}

type SsidToName = unsafe extern "system" fn(*const c_void, i32, *mut u16, *mut u32) -> u32;
type OpenHandle = unsafe extern "system" fn(u32, *const c_void, *mut u32, *mut HANDLE) -> u32;
type QueryInterface = unsafe extern "system" fn(HANDLE, *const GUID, u32, *const c_void, *mut u32, *mut *mut c_void, *mut u32) -> u32;
type CloseHandleFn = unsafe extern "system" fn(HANDLE, *const c_void) -> u32;
type FreeMemory = unsafe extern "system" fn(*mut c_void);

/// The WLAN functions `WlanApiWrapper::Initialize` resolves. It also needs wlanhlp.dll's
/// `WFDOpenHandleInt`, `WFDQueryPropertyInt`, `WFDFreeMemoryInt` and `WFDCloseHandleInt`
/// (for `IsWifiDirect`); without any of them the wrapper is unusable.
pub struct Wlan {
    ssid_to_name: SsidToName,
    open: OpenHandle,
    query: QueryInterface,
    close: CloseHandleFn,
    free: FreeMemory,
}

/// `wlan_intf_opcode_current_connection`.
const CURRENT_CONNECTION: u32 = 7;

/// What `CAdapter::WifiUpdateProperties` reads from `WLAN_CONNECTION_ATTRIBUTES`.
pub struct WlanConnection {
    /// `DOT11_SSID` (length and 32 bytes) at 0x208.
    pub ssid: [u8; 36],
    /// `dot11PhyType` at 0x238.
    pub phy: u32,
    /// `wlanSignalQuality` at 0x240.
    pub quality: u32,
}

impl Wlan {
    pub fn load() -> Option<Wlan> {
        unsafe {
            let util = LoadLibraryW(windows::core::w!("wlanutil.dll")).ok()?;
            let api = LoadLibraryW(windows::core::w!("wlanapi.dll")).ok()?;
            let hlp = LoadLibraryW(windows::core::w!("wlanhlp.dll")).ok()?;
            let get = |m, n: &[u8]| GetProcAddress(m, PCSTR(n.as_ptr()));
            let ssid = get(util, b"WlanUtf8SsidToDisplayName\0")?;
            let open = get(api, b"WlanOpenHandle\0")?;
            let query = get(api, b"WlanQueryInterface\0")?;
            let close = get(api, b"WlanCloseHandle\0")?;
            let free = get(api, b"WlanFreeMemory\0")?;
            get(api, b"WlanGetProfileList\0")?;
            for n in [&b"WFDOpenHandleInt\0"[..], b"WFDQueryPropertyInt\0", b"WFDFreeMemoryInt\0", b"WFDCloseHandleInt\0"] {
                get(hlp, n)?;
            }
            Some(Wlan {
                ssid_to_name: core::mem::transmute::<unsafe extern "system" fn() -> isize, SsidToName>(ssid),
                open: core::mem::transmute::<unsafe extern "system" fn() -> isize, OpenHandle>(open),
                query: core::mem::transmute::<unsafe extern "system" fn() -> isize, QueryInterface>(query),
                close: core::mem::transmute::<unsafe extern "system" fn() -> isize, CloseHandleFn>(close),
                free: core::mem::transmute::<unsafe extern "system" fn() -> isize, FreeMemory>(free),
            })
        }
    }

    /// `WlanOpenHandle(2, ...)`; None unless the negotiated version is 2.
    pub fn open(&self) -> Option<HANDLE> {
        let mut version = 0u32;
        let mut h = HANDLE::default();
        let r = unsafe { (self.open)(2, core::ptr::null(), &mut version, &mut h) };
        if r != 0 {
            return None;
        }
        if version != 2 {
            self.close(h);
            return None;
        }
        Some(h)
    }

    pub fn close(&self, h: HANDLE) {
        unsafe {
            (self.close)(h, core::ptr::null());
        }
    }

    /// The interface's current connection; None when it is not connected or the query fails.
    pub fn connection(&self, h: HANDLE, guid: &GUID) -> Option<WlanConnection> {
        let mut size = 0u32;
        let mut data: *mut c_void = core::ptr::null_mut();
        let r = unsafe { (self.query)(h, guid, CURRENT_CONNECTION, core::ptr::null(), &mut size, &mut data, core::ptr::null_mut()) };
        if r != 0 || data.is_null() {
            return None;
        }
        let c = unsafe {
            let p = data as *const u8;
            let mut ssid = [0u8; 36];
            core::ptr::copy_nonoverlapping(p.add(0x208), ssid.as_mut_ptr(), 36);
            WlanConnection { ssid, phy: (p.add(0x238) as *const u32).read_unaligned(), quality: (p.add(0x240) as *const u32).read_unaligned() }
        };
        unsafe { (self.free)(data) };
        Some(c)
    }

    /// `WlanUtf8SsidToDisplayName(ssid, TRUE, buf, 257)`.
    pub fn ssid_name(&self, ssid: &[u8; 36]) -> Option<String> {
        let mut buf = [0u16; 257];
        let mut n = 257u32;
        let r = unsafe { (self.ssid_to_name)(ssid.as_ptr() as *const c_void, 1, buf.as_mut_ptr(), &mut n) };
        if r != 0 {
            return None;
        }
        let len = buf.iter().position(|c| *c == 0).unwrap_or(256);
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}
