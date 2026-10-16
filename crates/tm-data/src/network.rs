//! Per-process network bytes from SRUM real-time stats (`CRUMAPIHelper`, `SrumThread`,
//! `SrumHelperCallbackImpl`; `taskmgr-exe.md` section 3) and adapter counters from
//! `GetIfTable2` for the Performance page.
//!
//! SRUM needs an STA with a message pump on the registering thread; callbacks arrive about
//! once a second on that thread, independent of the refresh rate. Record sets passed to the
//! callback are owned by srumapi (Taskmgr frees only the initial sets, 0x14004BA1A and
//! 0x14004BA3C), so the callback does not free them.

use serde::Serialize;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tm_sys::srum::{self, RecordSet, SrumApi};

#[derive(Default)]
pub struct SrumShared {
    /// `PD+0x50`: cumulative bytes per PID.
    pub net_cum: HashMap<u32, u64>,
    /// `RUM+0x20F0`: global bytes since the last cycle that used them.
    pub sys_bytes: u64,
    /// `RUM+0x21B8`.
    pub cb_mask: u32,
    /// `RUM+0x21C0`.
    pub net_ready: bool,
    pub callbacks: u64,
    pub registered: bool,
    pub error: Option<u32>,
}

struct Ctx {
    shared: Arc<Mutex<SrumShared>>,
    admin: bool,
}

unsafe fn handle(ctx: *mut core::ffi::c_void, set: *mut RecordSet, cb_type: u32) {
    if ctx.is_null() {
        return;
    }
    let ctx = &*(ctx as *const Ctx);
    let mut g = ctx.shared.lock().unwrap();
    g.callbacks += 1;
    if !set.is_null() {
        for rec in (*set).records() {
            let fields = rec.fields();
            let bytes = fields
                .iter()
                .filter(|f| f.id == srum::net_field::BYTES_SENT || f.id == srum::net_field::BYTES_RECEIVED)
                .try_fold(0u64, |a, f| a.checked_add(f.value))
                .unwrap_or(0);
            if rec.app.is_null() {
                g.sys_bytes = g.sys_bytes.saturating_add(bytes);
            } else if bytes != 0 {
                let pid = fields.iter().find(|f| f.id == srum::net_field::PROCESS_ID).map(|f| f.value as u32).unwrap_or(0);
                let e = g.net_cum.entry(pid).or_insert(0);
                *e = e.saturating_add(bytes);
            }
        }
    }
    g.cb_mask |= cb_type;
    if g.cb_mask == 3 {
        g.net_ready = true;
        g.cb_mask = 0;
    }
    let _ = ctx.admin;
}

/// `SrumNetworkProviderCallback`: type `IsUserAdmin*2 + 1`.
unsafe extern "system" fn per_process_cb(ctx: *mut core::ffi::c_void, set: *mut RecordSet) {
    let admin = !ctx.is_null() && (*(ctx as *const Ctx)).admin;
    handle(ctx, set, if admin { 3 } else { 1 });
}

/// `SrumNetworkProviderGlobalDataCallback`: type 2.
unsafe extern "system" fn global_cb(ctx: *mut core::ffi::c_void, set: *mut RecordSet) {
    handle(ctx, set, 2);
}

pub struct SrumThread {
    pub shared: Arc<Mutex<SrumShared>>,
    stop: windows::Win32::Foundation::HANDLE,
    thread: Option<std::thread::JoinHandle<()>>,
}

unsafe impl Send for SrumThread {}

impl SrumThread {
    pub fn start(admin: bool) -> Self {
        use windows::Win32::System::Threading::CreateEventW;
        let shared = Arc::new(Mutex::new(SrumShared::default()));
        let stop = unsafe { CreateEventW(None, true, false, None) }.unwrap_or_default();
        let s2 = shared.clone();
        let stop_raw = stop.0 as usize;
        let thread = std::thread::Builder::new()
            .name("srum".into())
            .spawn(move || unsafe { srum_thread(s2, admin, windows::Win32::Foundation::HANDLE(stop_raw as *mut _)) })
            .ok();
        SrumThread { shared, stop, thread }
    }
}

impl Drop for SrumThread {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::System::Threading::SetEvent(self.stop);
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.stop);
        }
    }
}

unsafe fn srum_thread(shared: Arc<Mutex<SrumShared>>, admin: bool, stop: windows::Win32::Foundation::HANDLE) {
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
    use windows::Win32::UI::WindowsAndMessaging::*;
    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    let Some(api) = SrumApi::load() else {
        shared.lock().unwrap().error = Some(126);
        return;
    };
    let ctx = Box::into_raw(Box::new(Ctx { shared: shared.clone(), admin }));
    let st = windows::Win32::System::SystemInformation::GetSystemTime();
    let mut handles = Vec::new();
    if !admin {
        match api.register(srum::CLASS_NETWORK, &st, srum::FLAG_GLOBAL, ctx as *mut _, global_cb) {
            Ok((h, set)) => {
                handles.push(h);
                api.free(set);
            }
            Err(e) => shared.lock().unwrap().error = Some(e),
        }
    }
    let flags = if admin { srum::FLAG_ALL_USERS } else { srum::FLAG_USER };
    match api.register(srum::CLASS_NETWORK, &st, flags, ctx as *mut _, per_process_cb) {
        Ok((h, set)) => {
            handles.push(h);
            api.free(set);
            shared.lock().unwrap().registered = true;
        }
        Err(e) => shared.lock().unwrap().error = Some(e),
    }
    loop {
        let r = MsgWaitForMultipleObjectsEx(Some(&[stop]), u32::MAX, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        if r.0 == 0 {
            break;
        }
        let mut m = MSG::default();
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
    }
    for h in handles {
        api.unregister(h);
    }
    drop(Box::from_raw(ctx));
    CoUninitialize();
}

/// Network adapter counters for the Performance page.
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Adapter {
    pub luid: u64,
    pub index: u32,
    pub alias: String,
    pub description: String,
    pub if_type: u32,
    pub connected: bool,
    pub link_speed_bps: u64,
    pub send_bps: f64,
    pub receive_bps: f64,
}

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct NetworkSystem {
    pub adapters: Vec<Adapter>,
    /// `RUM+0x20E8`: global SRUM bytes per rounded second (original), and per second (clone).
    pub sys_bps_original: f64,
    pub sys_bps: f64,
    pub srum_callbacks: u64,
    pub srum_error: Option<u32>,
}

pub struct AdapterCollector {
    prev: HashMap<u64, (u64, u64, i64)>,
}

impl AdapterCollector {
    pub fn new() -> Self {
        AdapterCollector { prev: HashMap::new() }
    }

    pub fn sample(&mut self, now: i64) -> Vec<Adapter> {
        use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_TABLE2};
        let mut out = Vec::new();
        unsafe {
            let mut t: *mut MIB_IF_TABLE2 = core::ptr::null_mut();
            if GetIfTable2(&mut t).is_err() || t.is_null() {
                return out;
            }
            let rows = core::slice::from_raw_parts((*t).Table.as_ptr(), (*t).NumEntries as usize);
            for r in rows {
                // Physical, hardware interfaces only (filter refined by the parity harness).
                if r.InterfaceAndOperStatusFlags._bitfield & 1 == 0 {
                    continue; // HardwareInterface
                }
                let luid = r.InterfaceLuid.Value;
                let (ino, outo) = (r.InOctets, r.OutOctets);
                let mut a = Adapter {
                    luid,
                    index: r.InterfaceIndex,
                    alias: String::from_utf16_lossy(r.Alias.split(|c| *c == 0).next().unwrap_or(&[])),
                    description: String::from_utf16_lossy(r.Description.split(|c| *c == 0).next().unwrap_or(&[])),
                    if_type: r.Type,
                    connected: r.MediaConnectState.0 == 1,
                    link_speed_bps: r.ReceiveLinkSpeed.max(r.TransmitLinkSpeed),
                    ..Default::default()
                };
                if let Some(&(pi, po, pt)) = self.prev.get(&luid) {
                    let dt = (now - pt) as f64 / 1e7;
                    if dt > 0.0 {
                        a.receive_bps = ino.saturating_sub(pi) as f64 * 8.0 / dt;
                        a.send_bps = outo.saturating_sub(po) as f64 * 8.0 / dt;
                    }
                }
                self.prev.insert(luid, (ino, outo, now));
                out.push(a);
            }
            FreeMibTable(t as *const _);
        }
        out
    }
}
