//! SRUM real-time statistics (`srumapi.dll`), loaded at runtime like
//! `SruApiWrapper::Initialize` 0x1400bb978 does.
//!
//! Signatures and record layout from `taskmgr-exe.md` section 3:
//!
//! ```text
//! DWORD SruRegisterRealTimeStats(SRU_PROVIDER_CLASS cls, SYSTEMTIME* start, DWORD flags, void* ctx,
//!                                void (*cb)(void* ctx, SRU_STATS_RECORD_SET* set),
//!                                void** handle, SRU_STATS_RECORD_SET** initial_set);
//! void  SruUnregisterRealTimeStats(void* handle);
//! void  SruFreeRecordSet(SRU_STATS_RECORD_SET* set);
//! ```

use core::ffi::c_void;
use windows::core::{s, w};
use windows::Win32::Foundation::{FreeLibrary, HMODULE, SYSTEMTIME};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};

#[repr(C)]
pub struct RecordSet {
    pub count: u32,
    pub _pad: u32,
    pub records: *const Record,
}

#[repr(C)]
pub struct Record {
    pub unknown: [u8; 0x28],
    /// Non-NULL for per-app records, NULL for the global record.
    pub app: *const c_void,
    pub field_count: u16,
    pub _pad: [u8; 6],
    pub fields: *const Field,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Field {
    pub id: u16,
    pub _pad: [u8; 6],
    pub value: u64,
    pub unknown: u64,
}

const _: () = assert!(core::mem::size_of::<Record>() == 0x40);
const _: () = assert!(core::mem::size_of::<Field>() == 0x18);
const _: () = assert!(core::mem::offset_of!(Record, app) == 0x28);
const _: () = assert!(core::mem::offset_of!(Record, field_count) == 0x30);
const _: () = assert!(core::mem::offset_of!(Record, fields) == 0x38);

impl RecordSet {
    /// # Safety
    /// `self` must be a record set handed out by srumapi and not yet freed.
    pub unsafe fn records(&self) -> &[Record] {
        if self.records.is_null() || self.count == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(self.records, self.count as usize)
        }
    }
}

impl Record {
    /// # Safety
    /// The record must belong to a live record set.
    pub unsafe fn fields(&self) -> &[Field] {
        if self.fields.is_null() || self.field_count == 0 {
            &[]
        } else {
            core::slice::from_raw_parts(self.fields, self.field_count as usize)
        }
    }
}

/// Network provider field ids (`SrumHelperCallbackImpl`): 3 and 4 byte counts, 6 PID.
pub mod net_field {
    pub const METERED_FLAGS: u16 = 2;
    pub const BYTES_SENT: u16 = 3;
    pub const BYTES_RECEIVED: u16 = 4;
    pub const PROCESS_ID: u16 = 6;
}

pub const CLASS_NETWORK: u32 = 0;
pub const CLASS_CPU: u32 = 1;
pub const CLASS_NOTIFICATIONS: u32 = 2;

/// Registration flags as `SrumThread` passes them: 1 for a non-admin (per-process, current
/// user), 2 for an admin (all users), 4 for the global record set (non-admin only).
pub const FLAG_USER: u32 = 1;
pub const FLAG_ALL_USERS: u32 = 2;
pub const FLAG_GLOBAL: u32 = 4;

pub type Callback = unsafe extern "system" fn(ctx: *mut c_void, set: *mut RecordSet);

type RegisterFn = unsafe extern "system" fn(
    u32,
    *const SYSTEMTIME,
    u32,
    *mut c_void,
    Callback,
    *mut *mut c_void,
    *mut *mut RecordSet,
) -> u32;
type UnregisterFn = unsafe extern "system" fn(*mut c_void);
type FreeFn = unsafe extern "system" fn(*mut RecordSet);

pub struct SrumApi {
    module: HMODULE,
    register: RegisterFn,
    unregister: UnregisterFn,
    free: FreeFn,
}

unsafe impl Send for SrumApi {}
unsafe impl Sync for SrumApi {}

impl Drop for SrumApi {
    fn drop(&mut self) {
        unsafe {
            let _ = FreeLibrary(self.module);
        }
    }
}

impl SrumApi {
    pub fn load() -> Option<Self> {
        unsafe {
            let module = LoadLibraryExW(w!("srumapi.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
            let register = GetProcAddress(module, s!("SruRegisterRealTimeStats"))?;
            let unregister = GetProcAddress(module, s!("SruUnregisterRealTimeStats"))?;
            let free = GetProcAddress(module, s!("SruFreeRecordSet"))?;
            Some(SrumApi {
                module,
                register: core::mem::transmute::<_, RegisterFn>(register),
                unregister: core::mem::transmute::<_, UnregisterFn>(unregister),
                free: core::mem::transmute::<_, FreeFn>(free),
            })
        }
    }

    /// Registers a real-time callback. Returns the handle and the initial record set
    /// (which the caller must free with [`SrumApi::free`] if non-null).
    ///
    /// # Safety
    /// `ctx` must stay valid until [`SrumApi::unregister`] returns.
    pub unsafe fn register(
        &self,
        class: u32,
        start: &SYSTEMTIME,
        flags: u32,
        ctx: *mut c_void,
        cb: Callback,
    ) -> Result<(*mut c_void, *mut RecordSet), u32> {
        let mut h = core::ptr::null_mut();
        let mut set = core::ptr::null_mut();
        let e = (self.register)(class, start, flags, ctx, cb, &mut h, &mut set);
        if e == 0 {
            Ok((h, set))
        } else {
            Err(e)
        }
    }

    /// # Safety
    /// `h` must come from [`SrumApi::register`].
    pub unsafe fn unregister(&self, h: *mut c_void) {
        (self.unregister)(h)
    }

    /// # Safety
    /// `set` must come from srumapi.
    pub unsafe fn free(&self, set: *mut RecordSet) {
        if !set.is_null() {
            (self.free)(set)
        }
    }
}

#[cfg(test)]
mod probe {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[link(name = "ole32", kind = "raw-dylib")]
    extern "system" { fn CoInitializeEx(r: *mut c_void, f: u32) -> i32; }
    unsafe fn co_init() -> i32 { CoInitializeEx(core::ptr::null_mut(), 2) }

    static CALLS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "system" fn cb(ctx: *mut c_void, set: *mut RecordSet) {
        let n = CALLS.fetch_add(1, Ordering::SeqCst);
        let api = &*(ctx as *const SrumApi);
        if n < 6 && !set.is_null() {
            let recs = (*set).records();
            let mut with_pid = 0;
            let mut bytes = 0u64;
            for r in recs {
                for f in r.fields() {
                    if f.id == net_field::PROCESS_ID { with_pid += 1; }
                    if f.id == net_field::BYTES_SENT || f.id == net_field::BYTES_RECEIVED { bytes += f.value; }
                }
            }
            let f0: Vec<_> = recs.first().map(|r| r.fields().iter().map(|f| (f.id, f.value)).collect()).unwrap_or_default();
            println!("callback {n} t={:?}:", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_millis() % 100000); println!("   {} records, {with_pid} with pid, {bytes} bytes, app0={:?} fields0={f0:?}", recs.len(), recs.first().map(|r| r.app));
        }
        let _ = api;
    }

    #[test]
    #[ignore]
    fn live_network_callbacks() {
        let hr = unsafe { co_init() };
        println!("coinit {hr:#x}");
        let api = Box::leak(Box::new(SrumApi::load().expect("srumapi")));
        let st = unsafe { windows::Win32::System::SystemInformation::GetSystemTime() };
        let ctx = api as *mut SrumApi as *mut c_void;
        for flags in [FLAG_GLOBAL, FLAG_USER] {
            let r = unsafe { api.register(CLASS_NETWORK, &st, flags, ctx, cb) };
            println!("register flags {flags}: {:?}", r.map(|(h, s)| (h, s.is_null())));
        }
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_secs() < 5 {
            unsafe {
                use windows::Win32::UI::WindowsAndMessaging::*;
                let _ = MsgWaitForMultipleObjectsEx(None, 100, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            }
        }
        println!("calls {}", CALLS.load(Ordering::SeqCst));
    }
}
