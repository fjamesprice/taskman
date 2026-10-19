//! Network adapters for Performance > Network, kept the way `CAdapter` (inside
//! `WdcNetworkMonitor`) keeps them: a table of adapters in the order they were first seen,
//! filled from `GetAdaptersAddresses` when an IP address changes or an adapter still lacks its
//! properties, and per refresh `GetIfEntry2` counters turned into send and receive rates.
//! Decompiled from `CAdapter::RefreshAdapterTable`, `IncludeAdapter`, `InitializeAdapter`,
//! `SetNetworkProperties`, `Ethernet/Wifi/BluetoothSetProperties`, `WifiUpdateProperties`,
//! `GetIPAddresses`, `UpdateDNSName`, `Update` and `GetSendReceiveAdapterStat`; findings in
//! `taskmgr-exe.md` section 15.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tm_sys::net::{self as nsys, Wlan};
use windows::core::GUID;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::NetworkManagement::IpHelper::{
    CancelMibChangeNotify2, GetAdaptersAddresses, GetIfEntry2, NotifyUnicastIpAddressChange, GET_ADAPTERS_ADDRESSES_FLAGS, IP_ADAPTER_ADDRESSES_LH, MIB_IF_ROW2, MIB_NOTIFICATION_TYPE,
    MIB_UNICASTIPADDRESS_ROW,
};
use windows::Win32::Networking::WinSock::{RtlIpv4AddressToStringExW, RtlIpv6AddressToStringExW, AF_INET, AF_INET6, AF_UNSPEC, SOCKADDR_IN, SOCKADDR_IN6};

/// `ADAPTER_NETWORK_INFO` flags: the kind of adapter.
pub const KIND_ETHERNET: u32 = 0x1000_0000;
pub const KIND_WIFI: u32 = 0x2000_0001;
pub const KIND_MOBILE: u32 = 0x2000_0002;
pub const KIND_BLUETOOTH: u32 = 0x2000_0008;
/// Set on the DNS name when it is the authenticated domain's name ("Domain name:").
pub const FLAG_DOMAIN: u32 = 0x1000;

/// A string the view shows: a Taskmgr.exe.mui string id or literal text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Text {
    Id(u32),
    Str(String),
}

impl Default for Text {
    fn default() -> Self {
        Text::Str(String::new())
    }
}

impl Text {
    pub fn is_empty(&self) -> bool {
        matches!(self, Text::Str(s) if s.is_empty())
    }
}

/// One adapter with its properties (`ADAPTER_NETWORK_INFO`), as `CAdapter::GetAdapterList`
/// hands them to the view: only adapters whose properties could be set.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Adapter {
    pub luid: u64,
    /// Position in the adapter table (the sidebar entry's id: `net_entry_%d`).
    pub index: u32,
    pub if_index: u32,
    /// Connection name ("Ethernet 3"): the sidebar's second line and "Adapter name:".
    pub alias: String,
    /// `MIB_IF_ROW2.Description` when the adapter was added: the view's resource name.
    pub description: String,
    pub if_type: u32,
    /// `KIND_*`, plus `FLAG_DOMAIN`.
    pub flags: u32,
    /// The title string id: "Ethernet", "Wi-Fi", "WLAN", "Bluetooth PAN", "Mobile".
    pub title: u32,
    pub connected: bool,
    /// Interface link speed, bits per second.
    pub link_speed_bps: u64,
    /// Bits per second over the last refresh (whole bytes per millisecond times 8000).
    pub send_bps: f64,
    pub receive_bps: f64,
    /// "Connection type:" ("Ethernet", "802.11ax"); None hides the row.
    pub conn_type: Option<Text>,
    /// "SSID:" for Wi-Fi.
    pub ssid: Option<String>,
    /// "DNS name:" (or "Domain name:", or "Device name:" for Bluetooth); empty hides the row.
    pub dns_name: Text,
    pub ipv4: String,
    pub ipv6: String,
    /// Bars of the "Signal strength:" icon (0-5); None hides the row.
    pub signal_bars: Option<u8>,
}

/// The two copies of the interface row `CAdapter` alternates between, and what it derives.
struct Entry {
    luid: u64,
    if_index: u32,
    guid: GUID,
    if_type: u32,
    description: String,
    /// `GetConnectionName` when the adapter was added.
    name: String,
    rows: [Box<MIB_IF_ROW2>; 2],
    /// `GetTickCount64` of the last refresh, 0 before the first.
    tick: u64,
    /// Milliseconds since the previous refresh.
    dt: u64,
    info: Option<Info>,
    /// The properties failed only because NDIS marks the Wi-Fi adapter hidden.
    hidden: bool,
    wlan: Option<HANDLE>,
    send_bps: f64,
    receive_bps: f64,
}

#[derive(Clone, Default)]
struct Info {
    flags: u32,
    title: u32,
    /// Wi-Fi PHY type the connection type was last set from.
    phy: u32,
    conn_type: Option<Text>,
    ssid: Option<String>,
    dns_name: Text,
    ipv4: String,
    ipv6: String,
    connected: bool,
    bars: u32,
    icon: Option<u8>,
}

pub struct AdapterCollector {
    entries: Vec<Entry>,
    /// Adapters seen administratively down: never added later (`CAdapter`+0x38).
    excluded: Vec<u64>,
    /// `CAdapter`+1: refresh the table on the next update (set by the address change
    /// notification and while an adapter lacks its properties).
    refresh: Arc<AtomicBool>,
    notify: HANDLE,
    /// The row copy refreshed last (`CAdapter`+0x18).
    cur: usize,
    wlan: Option<Option<Wlan>>,
    /// `NetGetJoinInformation`: status (5 until read) and the domain or workgroup name.
    join: (i32, String),
}

unsafe impl Send for AdapterCollector {}

unsafe extern "system" fn addr_changed(ctx: *const core::ffi::c_void, row: *const MIB_UNICASTIPADDRESS_ROW, kind: MIB_NOTIFICATION_TYPE) {
    // s_AddrChangeNotificationCallback: any change but the initial notification.
    if kind.0 != 3 && !row.is_null() && !ctx.is_null() {
        (*(ctx as *const AtomicBool)).store(true, Ordering::Release);
    }
}

impl Default for AdapterCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl AdapterCollector {
    pub fn new() -> Self {
        let refresh = Arc::new(AtomicBool::new(true));
        let mut notify = HANDLE::default();
        unsafe {
            // WdcNetworkMonitor::StartQuery.
            let _ = NotifyUnicastIpAddressChange(AF_UNSPEC, Some(addr_changed), Some(Arc::as_ptr(&refresh) as *const _), false, &mut notify);
        }
        AdapterCollector { entries: Vec::new(), excluded: Vec::new(), refresh, notify, cur: 0, wlan: None, join: (5, String::new()) }
    }

    fn wlan(&mut self) -> Option<&Wlan> {
        self.wlan.get_or_insert_with(Wlan::load).as_ref()
    }

    /// `CAdapter::Update`, then `GetAdapterList`.
    pub fn sample(&mut self, _now: i64) -> Vec<Adapter> {
        if self.entries.len() < 512 && self.refresh.swap(false, Ordering::AcqRel) {
            self.refresh_table();
        }
        self.cur ^= 1;
        let cur = self.cur;
        let mut complete = true;
        for i in 0..self.entries.len() {
            if self.entries[i].info.is_none() {
                // The original refreshes the whole table every refresh while an adapter lacks
                // its properties (2.8 ms of GetAdaptersAddresses here, for the hidden Wi-Fi
                // Direct adapters, which never get them). An adapter that failed only for being
                // hidden is re-checked with that one NSI call instead; address changes still
                // refresh the table through the notification.
                let still_hidden = self.entries[i].hidden && nsys::ndis_hidden(self.entries[i].luid);
                if complete && !still_hidden {
                    self.refresh.store(true, Ordering::Release);
                    complete = false;
                }
            } else {
                // IsConnected reads the copy about to be refreshed: the row of two updates ago.
                let connected = is_connected(&self.entries[i].rows[cur]);
                if connected && self.entries[i].info.as_ref().is_some_and(|x| x.flags & KIND_WIFI == KIND_WIFI && x.flags & KIND_MOBILE != KIND_MOBILE) {
                    self.wifi_update(i);
                }
                if let Some(x) = self.entries[i].info.as_mut() {
                    x.connected = connected;
                }
            }
            let e = &mut self.entries[i];
            if unsafe { GetIfEntry2(&mut *e.rows[cur]) }.is_err() {
                break;
            }
            let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
            e.dt = now - if e.tick != 0 { e.tick } else { now };
            e.tick = now;
            let (send, recv) = rates(&e.rows[cur], &e.rows[cur ^ 1], e.dt);
            e.send_bps = send;
            e.receive_bps = recv;
        }
        self.entries
            .iter()
            .enumerate()
            .filter_map(|(k, e)| {
                let x = e.info.as_ref()?;
                let row = &e.rows[cur];
                Some(Adapter {
                    luid: e.luid,
                    index: k as u32,
                    if_index: e.if_index,
                    alias: e.name.clone(),
                    description: e.description.clone(),
                    if_type: e.if_type,
                    flags: x.flags,
                    title: x.title,
                    connected: x.connected,
                    link_speed_bps: row.TransmitLinkSpeed.max(row.ReceiveLinkSpeed),
                    send_bps: e.send_bps,
                    receive_bps: e.receive_bps,
                    conn_type: x.conn_type.clone(),
                    ssid: x.ssid.clone(),
                    dns_name: x.dns_name.clone(),
                    ipv4: x.ipv4.clone(),
                    ipv6: x.ipv6.clone(),
                    signal_bars: x.icon,
                })
            })
            .collect()
    }

    /// `CAdapter::RefreshAdapterTable`.
    fn refresh_table(&mut self) {
        let Some(buf) = adapters_addresses() else { return };
        let mut list: Vec<(*const IP_ADAPTER_ADDRESSES_LH, bool)> = Vec::new();
        unsafe {
            let mut p = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
            while !p.is_null() {
                list.push((p, include(&*p)));
                p = (*p).Next;
            }
        }
        let mut used = vec![false; list.len()];
        let cur = self.cur;
        let mut i = 0;
        while i < self.entries.len() {
            let idx = self.entries[i].if_index;
            let found = list.iter().enumerate().position(|(k, (p, inc))| *inc && !used[k] && unsafe { (**p).Anonymous1.Anonymous.IfIndex } == idx);
            match found {
                Some(k) => {
                    used[k] = true;
                    let a = unsafe { &*list[k].0 };
                    if self.entries[i].info.is_none() {
                        self.set_network_properties(i, a);
                    } else if is_connected(&self.entries[i].rows[cur]) {
                        let suffix = unsafe { pwstr(a.DnsSuffix.0) };
                        self.update_dns_name(i, &suffix);
                        if let Some(x) = self.entries[i].info.as_mut() {
                            ip_addresses(a, x);
                            x.connected = true;
                        }
                    } else if let Some(x) = self.entries[i].info.as_mut() {
                        x.connected = false;
                    }
                    i += 1;
                }
                None => {
                    let e = self.entries.remove(i);
                    if let (Some(h), Some(Some(w))) = (e.wlan, self.wlan.as_ref()) {
                        w.close(h);
                    }
                }
            }
        }
        for (k, (p, inc)) in list.iter().enumerate() {
            if used[k] || !inc || self.entries.len() >= 512 {
                continue;
            }
            let a = unsafe { &**p };
            let luid = unsafe { a.Luid.Value };
            if self.excluded.contains(&luid) {
                continue;
            }
            let mut row = Box::<MIB_IF_ROW2>::default();
            row.InterfaceIndex = unsafe { a.Anonymous1.Anonymous.IfIndex };
            if unsafe { GetIfEntry2(&mut *row) }.is_err() {
                break;
            }
            if row.AdminStatus.0 != 1 {
                self.excluded.push(luid);
                continue;
            }
            self.initialize_adapter(row, a);
        }
    }

    /// `CAdapter::InitializeAdapter`.
    fn initialize_adapter(&mut self, row: Box<MIB_IF_ROW2>, a: &IP_ADAPTER_ADDRESSES_LH) {
        let description = wstr(&row.Description);
        let guid = row.InterfaceGuid;
        let e = Entry {
            luid: unsafe { row.InterfaceLuid.Value },
            if_index: row.InterfaceIndex,
            guid,
            if_type: row.Type,
            description,
            name: nsys::connection_name(&guid),
            rows: [row.clone(), row],
            tick: 0,
            dt: 0,
            info: None,
            hidden: false,
            wlan: None,
            send_bps: 0.0,
            receive_bps: 0.0,
        };
        self.entries.push(e);
        let i = self.entries.len() - 1;
        self.set_network_properties(i, a);
    }

    /// `CAdapter::SetNetworkProperties`.
    fn set_network_properties(&mut self, i: usize, a: &IP_ADAPTER_ADDRESSES_LH) {
        let cur = self.cur;
        self.entries[i].info = None;
        let medium = self.entries[i].rows[cur].PhysicalMediumType.0;
        let info = match medium {
            1 | 9 => self.wifi_set_properties(i),
            8 | 12 => Some(Info { flags: KIND_MOBILE | if medium == 12 { 4 } else { 0 }, title: 34695, ..Default::default() }),
            10 => Some(Info { flags: KIND_BLUETOOTH, title: 32398, conn_type: Some(Text::Id(32398)), dns_name: Text::Id(34692), ..Default::default() }),
            _ => Some(Info { flags: KIND_ETHERNET, title: 34693, conn_type: Some(Text::Id(32399)), ..Default::default() }),
        };
        let Some(info) = info else { return };
        self.entries[i].info = Some(info);
        if is_connected(&self.entries[i].rows[cur]) {
            if let Some(x) = self.entries[i].info.as_mut() {
                ip_addresses(a, x);
            }
            let suffix = unsafe { pwstr(a.DnsSuffix.0) };
            self.update_dns_name(i, &suffix);
            if self.entries[i].info.as_ref().is_some_and(|x| x.flags & KIND_MOBILE != KIND_MOBILE && x.flags & KIND_WIFI == KIND_WIFI) {
                self.wifi_update(i);
            }
            if let Some(x) = self.entries[i].info.as_mut() {
                x.connected = true;
            }
        } else if let Some(x) = self.entries[i].info.as_mut() {
            x.connected = false;
        }
    }

    /// `CAdapter::WifiSetProperties` (`IsWifiDirect` is not reproduced: it needs wlanhlp.dll's
    /// private `WFDQueryPropertyInt`; Wi-Fi Direct adapters are hidden on the machines seen).
    fn wifi_set_properties(&mut self, i: usize) -> Option<Info> {
        let luid = self.entries[i].luid;
        self.entries[i].hidden = nsys::ndis_hidden(luid);
        if self.entries[i].hidden {
            return None;
        }
        let wlan_name = wifi_to_wlan();
        let have = self.entries[i].wlan.is_some();
        let opened = match self.wlan() {
            Some(w) => {
                if have {
                    Some(None)
                } else {
                    Some(Some(w.open()?))
                }
            }
            None => None,
        };
        match opened {
            Some(h) => {
                if let Some(h) = h {
                    self.entries[i].wlan = Some(h);
                }
                Some(Info { flags: KIND_WIFI, title: if wlan_name { 34720 } else { 34694 }, ..Default::default() })
            }
            // Without the WLAN API: connection type "Unknown" and the no-bars icon.
            None => Some(Info { flags: KIND_WIFI, title: if wlan_name { 34720 } else { 34694 }, conn_type: Some(Text::Id(32370)), icon: Some(0), ..Default::default() }),
        }
    }

    /// `CAdapter::WifiUpdateProperties`: signal bars, SSID and PHY type of the current
    /// connection.
    fn wifi_update(&mut self, i: usize) {
        let (Some(h), guid) = (self.entries[i].wlan, self.entries[i].guid) else { return };
        let Some(w) = self.wlan.as_ref().and_then(|w| w.as_ref()) else { return };
        let Some(c) = w.connection(h, &guid) else { return };
        let ssid = w.ssid_name(&c.ssid);
        let Some(x) = self.entries[i].info.as_mut() else { return };
        let bars = match c.quality {
            100 => 5,
            0 => 0,
            q => q * 5 / 100 + 1,
        };
        if x.bars != bars {
            x.bars = bars;
            x.icon = (bars < 6).then_some(bars as u8);
        }
        if let Some(s) = ssid {
            x.ssid = Some(s);
        }
        if x.phy != c.phy {
            x.phy = c.phy;
            x.conn_type = Some(phy_text(c.phy));
        }
    }

    /// `CAdapter::UpdateDNSName`: the adapter's DNS suffix; when the machine is joined to a
    /// domain and the adapter's network is domain authenticated, the domain's name instead
    /// ("Domain name:").
    fn update_dns_name(&mut self, i: usize, suffix: &str) {
        if self.join.0 == 5 {
            self.join = join_information();
        }
        let guid = self.entries[i].guid;
        let (status, domain) = (self.join.0, self.join.1.clone());
        let Some(x) = self.entries[i].info.as_mut() else { return };
        if suffix.is_empty() {
            x.dns_name = Text::Str(String::new());
            return;
        }
        let current = match &x.dns_name {
            Text::Str(s) => s.clone(),
            Text::Id(_) => String::new(),
        };
        if eq_nl(&current, suffix) || eq_nl(&current, &domain) {
            return;
        }
        x.flags &= !0x3000;
        let mut name = suffix.to_string();
        if status == 3 && domain_authenticated(&guid) {
            x.flags |= FLAG_DOMAIN;
            name = domain;
        }
        x.dns_name = Text::Str(name);
    }
}

impl Drop for AdapterCollector {
    fn drop(&mut self) {
        unsafe {
            if !self.notify.is_invalid() {
                let _ = CancelMibChangeNotify2(self.notify);
            }
        }
        if let Some(Some(w)) = &self.wlan {
            for e in &self.entries {
                if let Some(h) = e.wlan {
                    w.close(h);
                }
            }
        }
    }
}

/// `CAdapter::IncludeAdapter`: not PPP (23), loopback (24), proprietary virtual (53) or tunnel
/// (131), and not marked in NDIS's interface parameters.
fn include(a: &IP_ADAPTER_ADDRESSES_LH) -> bool {
    !matches!(a.IfType, 23 | 24 | 53 | 131) && nsys::ndis_included(unsafe { a.Luid.Value })
}

/// `CAdapter::IsConnected`: operational status up and media connected.
fn is_connected(r: &MIB_IF_ROW2) -> bool {
    r.OperStatus.0 == 1 && r.MediaConnectState.0 == 1
}

/// `GetSendReceiveAdapterStat`: when the link can carry anything in the interval (link speed x
/// milliseconds / 1000 is not 0), whole bytes per millisecond of the octet delta times 8000;
/// a counter that went back gives 0.
fn rates(cur: &MIB_IF_ROW2, prev: &MIB_IF_ROW2, dt: u64) -> (f64, f64) {
    let one = |link: u64, now: u64, before: u64| -> f64 {
        let cap = (link as u128 * dt as u128).min(u64::MAX as u128) as u64;
        if cap as f64 / 1000.0 == 0.0 || now < before {
            return 0.0;
        }
        (((now - before) / dt) as u128 * 8000).min(u64::MAX as u128) as u64 as f64
    };
    (one(cur.TransmitLinkSpeed, cur.OutOctets, prev.OutOctets), one(cur.ReceiveLinkSpeed, cur.InOctets, prev.InOctets))
}

/// `CAdapter::GetIPAddresses`: the last preferred IPv4 address, and the best preferred IPv6
/// address: global (60 from router advertisement with a link-layer suffix, else 50 unless
/// the suffix is random), then site-local fec0::/10 (40, 30), then link-local fe80::/10 (20
/// for a well-known prefix with a link-layer suffix, else 10 unless random); a later address
/// replaces an earlier one only with a higher rank. IPv6 text carries the scope id.
fn ip_addresses(a: &IP_ADAPTER_ADDRESSES_LH, x: &mut Info) {
    let mut best = 0u32;
    let mut u = a.FirstUnicastAddress;
    while !u.is_null() {
        let ua = unsafe { &*u };
        u = ua.Next;
        let sa = ua.Address.lpSockaddr;
        if ua.DadState.0 != 4 || sa.is_null() || ua.Address.iSockaddrLength < 16 {
            continue;
        }
        let family = unsafe { (*sa).sa_family };
        if family == AF_INET {
            let sin = unsafe { &*(sa as *const SOCKADDR_IN) };
            x.ipv4 = ipv4_text(sin).unwrap_or_default();
        } else if family == AF_INET6 {
            let sin6 = unsafe { &*(sa as *const SOCKADDR_IN6) };
            let b = unsafe { sin6.sin6_addr.u.Byte };
            let (prefix, suffix) = (ua.PrefixOrigin.0, ua.SuffixOrigin.0);
            let rank = match (b[0], b[1] & 0xC0) {
                (0xFE, 0xC0) => if prefix == 4 && suffix == 4 { 40 } else if suffix != 5 { 30 } else { 0 },
                (0xFE, 0x80) => if prefix == 2 && suffix == 4 { 20 } else if suffix != 5 { 10 } else { 0 },
                _ => if prefix == 4 && suffix == 4 { 60 } else if suffix != 5 { 50 } else { 0 },
            };
            if rank > best {
                match ipv6_text(sin6) {
                    Some(t) => {
                        best = rank;
                        x.ipv6 = t;
                    }
                    None => {
                        best = 0;
                        x.ipv6.clear();
                    }
                }
            }
        }
    }
}

fn ipv4_text(sin: &SOCKADDR_IN) -> Option<String> {
    let mut buf = [0u16; 0x43];
    let mut n = buf.len() as u32;
    let r = unsafe { RtlIpv4AddressToStringExW(&sin.sin_addr, 0, windows::core::PWSTR(buf.as_mut_ptr()), &mut n) };
    (r == 0).then(|| wstr(&buf))
}

fn ipv6_text(sin6: &SOCKADDR_IN6) -> Option<String> {
    let mut buf = [0u16; 0x43];
    let mut n = buf.len() as u32;
    let scope = unsafe { sin6.Anonymous.sin6_scope_id };
    let r = unsafe { RtlIpv6AddressToStringExW(&sin6.sin6_addr, scope, 0, windows::core::PWSTR(buf.as_mut_ptr()), &mut n) };
    (r == 0).then(|| wstr(&buf))
}

/// `WifiUpdateProperties`'s PHY names (DOT11_PHY_TYPE).
fn phy_text(phy: u32) -> Text {
    let s = match phy {
        0 => return Text::Id(32370),
        1 => "FHSS",
        2 | 5 => "802.11b",
        3 => return Text::Id(32372),
        4 => "802.11a",
        6 => "802.11g",
        7 => "802.11n",
        8 => "802.11ac",
        9 => "802.11ad",
        10 => "802.11ax",
        11 => "802.11be",
        _ => return Text::Id(32373),
    };
    Text::Str(s.to_string())
}

/// HKLM\Software\Microsoft\Windows\CurrentVersion\Control Panel\Settings\Network, WiFiToWlan = 1:
/// the adapter is called "WLAN".
fn wifi_to_wlan() -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
    let mut v = 0u32;
    let mut n = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            windows::core::w!(r"Software\Microsoft\Windows\CurrentVersion\Control Panel\Settings\Network"),
            windows::core::w!("WiFiToWlan"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut n),
        )
    };
    r.is_ok() && v == 1
}

/// `NetGetJoinInformation` as `UpdateDNSName` keeps it: 0 or 1 (unknown, unjoined), 2 with the
/// workgroup name, 3 with the physical DNS domain, 4 when the call failed.
fn join_information() -> (i32, String) {
    use windows::Win32::NetworkManagement::NetManagement::{NetApiBufferFree, NetGetJoinInformation, NETSETUP_JOIN_STATUS};
    use windows::Win32::System::SystemInformation::{ComputerNamePhysicalDnsDomain, GetComputerNameExW};
    let mut name = windows::core::PWSTR::null();
    let mut status = NETSETUP_JOIN_STATUS(0);
    let r = unsafe { NetGetJoinInformation(None, &mut name, &mut status) };
    let out = if r != 0 {
        (4, String::new())
    } else {
        match status.0 {
            2 => (2, unsafe { pwstr(name.0) }),
            3 => {
                let mut buf = [0u16; 0x105];
                let mut n = buf.len() as u32;
                let _ = unsafe { GetComputerNameExW(ComputerNamePhysicalDnsDomain, Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut n) };
                (3, wstr(&buf))
            }
            s => (s, String::new()),
        }
    };
    if !name.is_null() {
        unsafe {
            let _ = NetApiBufferFree(Some(name.0 as *const _));
        }
    }
    out
}

/// `CAdapter::IsDomainAuthenticated`: the network list manager's connection on this adapter
/// belongs to a network of domain type NLM_DOMAIN_TYPE_DOMAIN_AUTHENTICATED.
fn domain_authenticated(guid: &GUID) -> bool {
    use windows::Win32::Networking::NetworkListManager::{INetworkConnection, INetworkListManager, NetworkListManager, NLM_DOMAIN_TYPE_DOMAIN_AUTHENTICATED};
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let Ok(nlm) = CoCreateInstance::<_, INetworkListManager>(&NetworkListManager, None, CLSCTX_ALL) else { return false };
        let Ok(list) = nlm.GetNetworkConnections() else { return false };
        let mut found = false;
        loop {
            let mut c: [Option<INetworkConnection>; 1] = [None];
            let mut n = 0u32;
            if list.Next(&mut c, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(c) = c[0].take() else { break };
            if c.GetAdapterId().ok().as_ref() == Some(guid) {
                if let Ok(net) = c.GetNetwork() {
                    found = net.GetDomainType().is_ok_and(|t| t == NLM_DOMAIN_TYPE_DOMAIN_AUTHENTICATED);
                }
            }
        }
        found
    }
}

/// `GetAdaptersAddresses(AF_UNSPEC, 0)` into an 8-byte aligned buffer.
fn adapters_addresses() -> Option<Vec<u64>> {
    let mut size = 16 * 1024u32;
    for _ in 0..4 {
        let mut buf = vec![0u64; size.div_ceil(8) as usize];
        let r = unsafe { GetAdaptersAddresses(AF_UNSPEC.0 as u32, GET_ADAPTERS_ADDRESSES_FLAGS(0), None, Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH), &mut size) };
        match r {
            0 => return Some(buf),
            111 => continue, // ERROR_BUFFER_OVERFLOW: size now holds the needed length
            _ => return None,
        }
    }
    None
}

/// `STRINGS_ARE_EQUAL_NONLINGUISTIC`: an ordinal comparison ignoring case.
fn eq_nl(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

fn wstr(s: &[u16]) -> String {
    let n = s.iter().position(|c| *c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..n])
}

unsafe fn pwstr(p: *const u16) -> String {
    if p.is_null() {
        return String::new();
    }
    let mut n = 0;
    while *p.add(n) != 0 {
        n += 1;
    }
    String::from_utf16_lossy(core::slice::from_raw_parts(p, n))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_steps() {
        let mut a = MIB_IF_ROW2::default();
        let mut b = MIB_IF_ROW2::default();
        a.TransmitLinkSpeed = 1_000_000_000;
        a.ReceiveLinkSpeed = 1_000_000_000;
        // 5,999 bytes in 1,000 ms: 5 bytes per ms, 40 Kbps.
        a.OutOctets = 15_999;
        b.OutOctets = 10_000;
        a.InOctets = 999;
        let (s, r) = rates(&a, &b, 1000);
        assert_eq!(s, 40_000.0);
        assert_eq!(r, 0.0);
        // No interval or no link: nothing.
        assert_eq!(rates(&a, &b, 0), (0.0, 0.0));
        a.TransmitLinkSpeed = 0;
        assert_eq!(rates(&a, &b, 1000).0, 0.0);
    }

    #[test]
    /// Prints the adapters and the time one refresh takes (`cargo test list -- --nocapture`).
    fn list() {
        let mut c = AdapterCollector::new();
        let _ = c.sample(0);
        std::thread::sleep(std::time::Duration::from_millis(1100));
        let t = std::time::Instant::now();
        let list = c.sample(0);
        println!("sample: {:?}, table refreshed again: {}", t.elapsed(), c.refresh.load(Ordering::Acquire));
        for a in list {
            println!("{a:?}");
        }
    }
}
