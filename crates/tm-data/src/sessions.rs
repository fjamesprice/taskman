//! Signed-in sessions for the Users page, as `WdcUserMonitor` gets them (`DoFirstEnumeration`
//! 0x140073d08, `_AddNewSessions` 0x1400bdbc4, `_InitUserInfo` 0x140087d94, `_SetUserName`,
//! `_SetDomainName`, `_SetFriendlyName` 0x1400881cc, `_SetWinStaName`, `_SetClientName`,
//! `_SetSessionIcon` 0x1400888f8): `WTSEnumerateSessionsW` on the local server, sessions that are
//! active (WTSActive), shadowed (WTSShadow) or disconnected (WTSDisconnected), each with its user
//! name, domain, window station name, client name and the account's SID for its picture.
//!
//! The original re-reads a session only on session-change notifications; the clone enumerates
//! the sessions each refresh while the Users page shows (one call) and re-reads the details
//! only when a session appears, changes state or the full-name setting changes.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::System::RemoteDesktop::*;

/// `WTS_CONNECTSTATE_CLASS` values the original lists.
pub const STATE_ACTIVE: u32 = 0;
pub const STATE_SHADOW: u32 = 3;
pub const STATE_DISCONNECTED: u32 = 4;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub id: u32,
    /// `WTS_CONNECTSTATE_CLASS`: 0 active, 3 shadow, 4 disconnected.
    pub state: u32,
    pub user: String,
    pub domain: String,
    /// The User column (`_SetFriendlyName`).
    pub name: String,
    /// The Session column: the window station name (WTSWinStationName), "Console" here.
    pub winsta: String,
    /// The Client name column (WTSClientName), empty for the console.
    pub client: String,
    /// The session Task Manager runs in (item flag 0x10000000).
    pub current: bool,
    /// The account's SID as a string, for its picture (`IUserTileStore`); empty when unknown.
    pub sid: String,
}

static WANTED: AtomicBool = AtomicBool::new(false);
static FULL_NAME: AtomicBool = AtomicBool::new(false);

/// Whether samples carry the sessions (only while the Users page shows).
pub fn set_wanted(on: bool) {
    WANTED.store(on, Ordering::Relaxed);
}

pub fn wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

/// Settings > "Show full account name" (`RunTimeSettings` byte 0x14052ec38): the User column
/// shows "Full Name (user)" for a local account with a full name, "DOMAIN\user" for a domain
/// account. `RefreshAllUserNames` renames every row when it changes.
pub fn set_full_name(on: bool) {
    FULL_NAME.store(on, Ordering::Relaxed);
}

/// Sessions as last read: (id, state) list, full-name setting, the sessions.
static CACHE: Mutex<Option<(Vec<(u32, u32)>, bool, Vec<Session>)>> = Mutex::new(None);

/// The sessions the Users page lists, in the session manager's order. Session 0 (services) is
/// read like the others but the page leaves it out (`_AtmUpdateUsers` skips a session id of 0).
pub fn enumerate() -> Vec<Session> {
    let mut list: *mut WTS_SESSION_INFOW = std::ptr::null_mut();
    let mut count = 0u32;
    let ids: Vec<(u32, u32)> = unsafe {
        if WTSEnumerateSessionsW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut list, &mut count).is_err() || list.is_null() {
            return Vec::new();
        }
        let v = std::slice::from_raw_parts(list, count as usize).iter().map(|s| (s.SessionId, s.State.0 as u32)).collect();
        WTSFreeMemory(list as *mut _);
        v
    };
    let ids: Vec<(u32, u32)> = ids.into_iter().filter(|(_, st)| matches!(*st, STATE_ACTIVE | STATE_SHADOW | STATE_DISCONNECTED)).collect();
    let full = FULL_NAME.load(Ordering::Relaxed);
    let mut cache = CACHE.lock().unwrap();
    if let Some((c_ids, c_full, sessions)) = cache.as_ref() {
        if *c_ids == ids && *c_full == full {
            return sessions.clone();
        }
    }
    let mut own = 0u32;
    unsafe {
        let _ = windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(std::process::id(), &mut own);
    }
    let computer = computer_name();
    let sessions: Vec<Session> = ids.iter().map(|&(id, state)| read(id, state, id == own, &computer, full)).collect();
    *cache = Some((ids, full, sessions.clone()));
    sessions
}

fn read(id: u32, state: u32, current: bool, computer: &str, full: bool) -> Session {
    let mut user = query(id, WTSUserName);
    // `_SetUserName`: no user in session 0 while it is disconnected is "Default System Session"
    // (33555); the page never shows session 0.
    if user.is_empty() && id == 0 && state == STATE_DISCONNECTED {
        user = "Default System Session".into();
    }
    let domain = query(id, WTSDomainName);
    let name = friendly_name(&user, &domain, computer, full);
    let sid = if user.is_empty() { String::new() } else { account_sid(&format!("{}\\{}", if domain.is_empty() { computer } else { &domain }, user)) };
    Session { id, state, winsta: query(id, WTSWinStationName), client: query(id, WTSClientName), user, domain, name, current, sid }
}

/// `_SetFriendlyName`: a local account (its domain is this computer) shows its Microsoft
/// account's sign-in name when it is linked to one (`NetUserGetInfo` level 24,
/// `usri24_internet_identity`), with the full-name setting "Full Name (user)" when it has a
/// full name (level 10); another domain's account "DOMAIN\user" with the setting; otherwise the
/// user name.
pub fn friendly_name(user: &str, domain: &str, computer: &str, full: bool) -> String {
    if domain.is_empty() {
        return user.to_string();
    }
    if !domain.eq_ignore_ascii_case(computer) {
        return if full { format!("{domain}\\{user}") } else { user.to_string() };
    }
    use windows::Win32::NetworkManagement::NetManagement::*;
    let w: Vec<u16> = user.encode_utf16().chain(Some(0)).collect();
    let mut principal = None;
    let mut full_name = None;
    unsafe {
        let mut buf: *mut u8 = std::ptr::null_mut();
        if NetUserGetInfo(PCWSTR::null(), PCWSTR(w.as_ptr()), 24, &mut buf) == 0 && !buf.is_null() {
            let i = &*(buf as *const USER_INFO_24);
            if i.usri24_internet_identity.as_bool() {
                principal = pwstr(i.usri24_internet_principal_name);
            }
            NetApiBufferFree(Some(buf as *const _));
        }
        if full {
            let mut buf: *mut u8 = std::ptr::null_mut();
            if NetUserGetInfo(PCWSTR::null(), PCWSTR(w.as_ptr()), 10, &mut buf) == 0 && !buf.is_null() {
                let i = &*(buf as *const USER_INFO_10);
                full_name = pwstr(i.usri10_full_name).filter(|s| !s.is_empty());
                NetApiBufferFree(Some(buf as *const _));
            }
        }
    }
    match (full_name, principal) {
        (Some(f), _) => format!("{f} ({user})"),
        (None, Some(p)) => p,
        (None, None) => user.to_string(),
    }
}

fn pwstr(p: PWSTR) -> Option<String> {
    if p.is_null() {
        None
    } else {
        unsafe { p.to_string().ok() }
    }
}

fn query(id: u32, class: WTS_INFO_CLASS) -> String {
    let mut buf = PWSTR::null();
    let mut bytes = 0u32;
    unsafe {
        if WTSQuerySessionInformationW(Some(WTS_CURRENT_SERVER_HANDLE), id, class, &mut buf, &mut bytes).is_err() || buf.is_null() {
            return String::new();
        }
        let s = if bytes >= 2 { buf.to_string().unwrap_or_default() } else { String::new() };
        WTSFreeMemory(buf.0 as *mut _);
        s
    }
}

/// `GetComputerNameW` (the NetBIOS name, at most 15 characters).
fn computer_name() -> String {
    let mut buf = [0u16; 16];
    let mut n = buf.len() as u32;
    unsafe {
        if windows::Win32::System::WindowsProgramming::GetComputerNameW(Some(PWSTR(buf.as_mut_ptr())), &mut n).is_err() {
            return String::new();
        }
    }
    String::from_utf16_lossy(&buf[..n as usize])
}

/// `LookupAccountNameLocalW` + `ConvertSidToStringSidW` of "DOMAIN\user".
fn account_sid(account: &str) -> String {
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{LookupAccountNameW, PSID, SID_NAME_USE};
    let w: Vec<u16> = account.encode_utf16().chain(Some(0)).collect();
    let (mut sid_len, mut dom_len) = (0u32, 0u32);
    let mut use_ = SID_NAME_USE::default();
    unsafe {
        let _ = LookupAccountNameW(PCWSTR::null(), PCWSTR(w.as_ptr()), None, &mut sid_len, None, &mut dom_len, &mut use_);
        if sid_len == 0 {
            return String::new();
        }
        let mut sid = vec![0u8; sid_len as usize];
        let mut dom = vec![0u16; dom_len.max(1) as usize];
        if LookupAccountNameW(PCWSTR::null(), PCWSTR(w.as_ptr()), Some(PSID(sid.as_mut_ptr() as *mut _)), &mut sid_len, Some(PWSTR(dom.as_mut_ptr())), &mut dom_len, &mut use_).is_err() {
            return String::new();
        }
        let mut s = PWSTR::null();
        if ConvertSidToStringSidW(PSID(sid.as_mut_ptr() as *mut _), &mut s).is_err() {
            return String::new();
        }
        let out = s.to_string().unwrap_or_default();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(s.0 as *mut _)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn friendly_name_of_other_domain() {
        assert_eq!(friendly_name("alice", "", "PC", false), "alice");
        assert_eq!(friendly_name("alice", "CORP", "PC", false), "alice");
        assert_eq!(friendly_name("alice", "CORP", "PC", true), "CORP\\alice");
    }

    #[test]
    fn own_session_is_listed() {
        let s = enumerate();
        assert!(s.iter().any(|s| s.current), "{s:?}");
    }
}
