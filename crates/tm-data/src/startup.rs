//! Startup apps, as `WdcStartupMonitor` lists them (`taskmgr-exe.md` section 18): the Startup
//! folders (`LoadFolderList` 0x14003a2ac), the Run keys (`LoadRegistryList` 0x140038cbc and
//! 0x140038eec) and the packaged apps' startup tasks (`LoadPackagedList` 0x1401b5370), each
//! with its state from `Explorer\StartupApproved` (`_GetApprovalItemStatus` 0x14003961c), its
//! name and publisher from the file's version resource (`SetData` 0x140039828, `SetFileData`
//! 0x140024af8) and its startup impact from the WDI StartupInfo files (`CStartupImpactHelper`).
//!
//! The original builds the list once, when the Processes monitor starts (`UpdateInitialize`),
//! and again when a Run key or a Startup folder changes (`DoUpdates` 0x140038420). The clone
//! reads it when the Startup apps page is first shown and again on the same notifications.

use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use windows::core::{Interface, GUID, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Registry::*;

/// `_STARTUP_LOCATION` bits of an item's key (`_GetStartupApprovalObject` 0x14003a70c): the
/// location in the top six bits, a per-location counter below (`_InsertStartupItemToHeadList`).
pub mod loc {
    pub const HKLM_RUN: u64 = 0x8000_0000_0000_0000;
    pub const HKLM_RUN32: u64 = 0x4000_0000_0000_0000;
    pub const HKCU_RUN: u64 = 0x2000_0000_0000_0000;
    pub const COMMON_FOLDER: u64 = 0x1000_0000_0000_0000;
    pub const USER_FOLDER: u64 = 0x0800_0000_0000_0000;
    pub const PACKAGED: u64 = 0x0400_0000_0000_0000;
    pub const MASK: u64 = 0xFC00_0000_0000_0000;
}

/// Item type bits (`_tagTM_ITEMTYPE`): every startup item is 0x2000, a packaged one 0x22000;
/// 0x8000 marks a path that isn't a local file that exists (`_CheckAndSetInvalidPathFlag`
/// 0x1400a5814; `SetPackagedAppData` creates its entries with it).
pub const TYPE_STARTUP: u32 = 0x2000;
pub const TYPE_INVALID_PATH: u32 = 0x8000;
pub const TYPE_PACKAGED: u32 = 0x20000;

/// Startup impact string ids (`TmGetResIDFromStartupImpact` 0x1400b3d54).
pub const IMPACT_NONE: u32 = 37498;
pub const IMPACT_NOT_MEASURED: u32 = 37499;
pub const IMPACT_LOW: u32 = 37500;
pub const IMPACT_MEDIUM: u32 = 37501;
pub const IMPACT_HIGH: u32 = 37502;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Item {
    /// Location bits | per-location counter (the row id's second half).
    pub key: u64,
    pub item_type: u32,
    /// Name column: the file's description, or its shell name, or its stripped file name.
    pub name: String,
    pub publisher: String,
    pub enabled: bool,
    /// When the item was disabled (UTC FILETIME from the approval value), 0 when not.
    pub disabled_time: u64,
    /// Startup type: 37503 Registry, 37504 Folder, 0 for a packaged task.
    pub location_type: u32,
    /// Command line column: "\"app\" params" (`TmGetDetailsFromCrudeCmdLine`).
    pub command_line: String,
    /// The Run value's data or the shortcut's target and arguments, as read (`+0x1c0`); Open file
    /// location, Search online and Properties parse it again.
    pub raw: String,
    /// The approval value's name: the Run value's name or the folder entry's file name.
    pub value_name: String,
    /// The file the name, publisher and icon come from.
    pub file: String,
    /// Icon cache key ("file:" + path, or "logo:" + a packaged task's AUMID).
    pub icon: String,
    pub aumid: String,
    pub package_full_name: String,
    pub task_id: String,
    /// Startup impact string id.
    pub impact: u32,
    /// Sums over the StartupInfo processes matched to the item (CPU at startup, Disk I/O at
    /// startup); `measured` when there were any.
    pub cpu_ms: f64,
    pub disk_mb: f64,
    pub measured: bool,
}

impl Item {
    pub fn packaged(&self) -> bool {
        self.key & loc::MASK == loc::PACKAGED
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Startup {
    /// In the order the original creates them: user Startup folder, common Startup folder,
    /// HKLM Run, HKCU Run, HKLM Wow6432Node Run, packaged tasks.
    pub items: Vec<Item>,
    /// "Last BIOS time" in seconds (`GetBIOSPostTime` 0x140159854), None when not recorded.
    pub bios_seconds: Option<f64>,
}

static WANTED: AtomicBool = AtomicBool::new(false);
/// Set to read the list again at the next sample.
static DIRTY: AtomicBool = AtomicBool::new(false);

/// Whether samples carry the startup items (only while the Startup apps page shows).
pub fn set_wanted(on: bool) {
    WANTED.store(on, Ordering::Relaxed);
}

pub fn wanted() -> bool {
    WANTED.load(Ordering::Relaxed)
}

pub fn invalidate() {
    DIRTY.store(true, Ordering::Relaxed);
}

struct Watch {
    keys: Vec<(HKEY, HANDLE)>,
    folders: Vec<HANDLE>,
}

unsafe impl Send for Watch {}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe {
            for (k, e) in self.keys.drain(..) {
                let _ = RegCloseKey(k);
                let _ = CloseHandle(e);
            }
            for f in self.folders.drain(..) {
                let _ = windows::Win32::Storage::FileSystem::FindCloseChangeNotification(f);
            }
        }
    }
}

static STATE: Mutex<Option<(Arc<Startup>, Option<Watch>)>> = Mutex::new(None);

/// The list, read again when a watched key or folder changed (`DoUpdates`: HKLM Run, HKLM
/// Wow6432Node Run, HKCU Run, both Startup folders) or a command changed an item.
pub fn current() -> Arc<Startup> {
    let mut st = STATE.lock().unwrap();
    let changed = match st.as_ref() {
        None => true,
        Some((_, w)) => DIRTY.swap(false, Ordering::Relaxed) || w.as_ref().is_some_and(signaled),
    };
    if changed {
        // Arm the notifications before reading, so a change during the read isn't missed.
        let w = unsafe { arm() };
        let s = Arc::new(enumerate());
        *st = Some((s, w));
    }
    st.as_ref().unwrap().0.clone()
}

fn signaled(w: &Watch) -> bool {
    use windows::Win32::System::Threading::WaitForSingleObject;
    w.keys.iter().map(|k| k.1).chain(w.folders.iter().copied()).any(|h| unsafe { WaitForSingleObject(h, 0) } == WAIT_OBJECT_0)
}

unsafe fn arm() -> Option<Watch> {
    use windows::Win32::Storage::FileSystem::{FindFirstChangeNotificationW, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE};
    use windows::Win32::System::Threading::CreateEventW;
    let mut w = Watch { keys: Vec::new(), folders: Vec::new() };
    for (root, path, view) in [
        (HKEY_LOCAL_MACHINE, RUN, KEY_WOW64_64KEY),
        (HKEY_LOCAL_MACHINE, RUN_WOW, KEY_WOW64_32KEY),
        (HKEY_CURRENT_USER, RUN, KEY_WOW64_64KEY),
    ] {
        let mut k = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(path), Some(0), KEY_NOTIFY | view, &mut k).is_ok() {
            if let Ok(e) = CreateEventW(None, true, false, None) {
                // REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET, subtree (as the original)
                if RegNotifyChangeKeyValue(k, true, REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET, Some(e), true).is_ok() {
                    w.keys.push((k, e));
                    continue;
                }
                let _ = CloseHandle(e);
            }
            let _ = RegCloseKey(k);
        }
    }
    for f in [&windows::Win32::UI::Shell::FOLDERID_CommonStartup, &windows::Win32::UI::Shell::FOLDERID_Startup] {
        if let Some(p) = known_folder(f) {
            // FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE (0x11), not the subtree
            if let Ok(h) = FindFirstChangeNotificationW(&HSTRING::from(p), false, FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE) {
                w.folders.push(h);
            }
        }
    }
    Some(w)
}

const RUN: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_WOW: &str = r"Software\Wow6432Node\Microsoft\Windows\CurrentVersion\Run";
const APPROVED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved";

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn known_folder(id: &GUID) -> Option<String> {
    unsafe {
        // KF_FLAG_DONT_VERIFY (0x4000)
        let p = windows::Win32::UI::Shell::SHGetKnownFolderPath(id, windows::Win32::UI::Shell::KNOWN_FOLDER_FLAG(0x4000), None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

/// The approval key of a location (`WdcStartupMonitor::Initialize` 0x140080e90).
pub fn approval_key(location: u64) -> Option<(HKEY, &'static str)> {
    Some(match location & loc::MASK {
        loc::HKLM_RUN => (HKEY_LOCAL_MACHINE, "Run"),
        loc::HKLM_RUN32 => (HKEY_LOCAL_MACHINE, "Run32"),
        loc::HKCU_RUN => (HKEY_CURRENT_USER, "Run"),
        loc::COMMON_FOLDER => (HKEY_LOCAL_MACHINE, "StartupFolder"),
        loc::USER_FOLDER => (HKEY_CURRENT_USER, "StartupFolder"),
        _ => return None,
    })
}

/// `StartupApproval::GetBlockedItemInfo` 0x1400396c8: the value's 12 bytes (flags, FILETIME);
/// a missing value or key reads as zeros (enabled).
pub fn read_approval(location: u64, value: &str) -> Option<[u8; 12]> {
    let (root, sub) = approval_key(location)?;
    let mut buf = [0u8; 12];
    let mut len = 12u32;
    let r = unsafe {
        RegGetValueW(root, &HSTRING::from(format!(r"{APPROVED}\{sub}")), &HSTRING::from(value), RRF_RT_REG_BINARY | RRF_SUBKEY_WOW6464KEY, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut len))
    };
    if r.is_ok() || r.0 == 234 {
        // ERROR_MORE_DATA: the first 12 bytes are what counts (the original re-reads the value
        // whole and keeps its first 12 bytes)
        if r.0 == 234 {
            let mut big = vec![0u8; len as usize];
            let mut l2 = len;
            unsafe {
                let _ = RegGetValueW(root, &HSTRING::from(format!(r"{APPROVED}\{sub}")), &HSTRING::from(value), RRF_RT_REG_BINARY | RRF_SUBKEY_WOW6464KEY, None, Some(big.as_mut_ptr() as *mut _), Some(&mut l2));
            }
            buf.copy_from_slice(&big[..12]);
        }
        return Some(buf);
    }
    Some([0; 12])
}

/// `EnableItem` 0x1401b4e84 / `DisableItem` 0x1401b4bb0 for a Run key or Startup folder item:
/// Disable sets bit 0 of the value's flags and stamps the current time, Enable clears the bit
/// and the time. The approval key is created when missing (`s_RegOpenOrCreate`).
pub fn set_approval(location: u64, value: &str, enable: bool) -> windows::core::Result<()> {
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    let (root, sub) = approval_key(location).ok_or_else(|| windows::core::Error::from(HRESULT(0x80070057u32 as i32)))?;
    let mut info = read_approval(location, value).unwrap_or([0; 12]);
    if enable {
        info[0] &= !1;
        info[4..].fill(0);
    } else {
        info[0] |= 1;
        let t: FILETIME = unsafe { GetSystemTimeAsFileTime() };
        info[4..8].copy_from_slice(&t.dwLowDateTime.to_le_bytes());
        info[8..12].copy_from_slice(&t.dwHighDateTime.to_le_bytes());
    }
    unsafe {
        let mut k = HKEY::default();
        RegCreateKeyExW(root, &HSTRING::from(format!(r"{APPROVED}\{sub}")), Some(0), None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE | KEY_WOW64_64KEY, None, &mut k, None).ok()?;
        let r = RegSetValueExW(k, &HSTRING::from(value), Some(0), REG_BINARY, Some(&info));
        let _ = RegCloseKey(k);
        r.ok()?;
    }
    let t = u64::from_le_bytes(info[4..12].try_into().unwrap());
    set_state(location, enable, t);
    Ok(())
}

/// The item's new state after Enable or Disable, in the list as read: `EnableItem` and
/// `DisableItem` change only its Status and Disabled time cells (observed: the impact stays
/// "Not measured" after Disable, and the ids don't change; the list isn't read again).
fn set_state(key: u64, enabled: bool, time: u64) {
    let mut st = STATE.lock().unwrap();
    if let Some((s, _)) = st.as_mut() {
        let mut n = (**s).clone();
        if let Some(it) = n.items.iter_mut().find(|i| i.key == key) {
            it.enabled = enabled;
            it.disabled_time = if enabled { 0 } else { time };
        }
        *s = Arc::new(n);
    }
}

/// Whether the user may change the item (`WdcStartupMonitor::GetState` 0x1401b517c): an
/// administrator any, otherwise only the current user's Run key and Startup folder and the
/// packaged tasks.
pub fn can_change(key: u64, is_admin: bool) -> bool {
    is_admin || key & (loc::HKCU_RUN | loc::USER_FOLDER | loc::PACKAGED) != 0
}

/// `TmGetDetailsFromCrudeCmdLine` 0x140081d70: the application and its parameters from a raw
/// command line, with environment variables expanded. `SHEvaluateSystemCommandTemplate` finds
/// the application (it tries the unquoted prefixes that name a file); when it fails,
/// `TmManualParseCmdLine` takes the quoted part or the text up to the first space. The
/// command line form is "\"app\" params" and fails past 1023 characters (a 1024-character
/// `StringCchPrintfW` buffer).
pub struct CmdLine {
    pub app: String,
    pub params: String,
    pub command_line: Option<String>,
}

pub fn parse_command_line(raw: &str) -> Option<CmdLine> {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    let src = wide(raw);
    let expanded = unsafe {
        let n = ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), None);
        let mut buf = vec![0u16; n as usize + 1];
        let n = ExpandEnvironmentStringsW(PCWSTR(src.as_ptr()), Some(&mut buf));
        if n == 0 {
            return None;
        }
        String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)])
    };
    let (app, params) = (!is_network(&expanded)).then(|| evaluate(&expanded)).flatten().unwrap_or_else(|| manual_parse(&expanded));
    let command_line = if params.is_empty() { format!("\"{app}\"") } else { format!("\"{app}\" {params}") };
    let ok = command_line.encode_utf16().count() < 1024;
    Some(CmdLine { app, params, command_line: ok.then_some(command_line) })
}

fn evaluate(cmd: &str) -> Option<(String, String)> {
    use windows::Win32::UI::Shell::SHEvaluateSystemCommandTemplate;
    unsafe {
        let mut app = PWSTR::null();
        let mut params = PWSTR::null();
        SHEvaluateSystemCommandTemplate(&HSTRING::from(cmd), &mut app, None, Some(&mut params)).ok()?;
        let take = |p: PWSTR| {
            let s = if p.is_null() { String::new() } else { p.to_string().unwrap_or_default() };
            if !p.is_null() {
                windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            }
            s
        };
        Some((take(app), take(params)))
    }
}

/// `TmManualParseCmdLine`: a quoted application, or the text up to the first space.
fn manual_parse(cmd: &str) -> (String, String) {
    let t = cmd.trim_start();
    if let Some(rest) = t.strip_prefix('"') {
        match rest.find('"') {
            Some(i) => (rest[..i].to_string(), rest[i + 1..].trim_start().to_string()),
            None => (rest.to_string(), String::new()),
        }
    } else {
        match t.find(' ') {
            Some(i) => (t[..i].to_string(), t[i + 1..].trim_start().to_string()),
            None => (t.to_string(), String::new()),
        }
    }
}

/// The original skips network paths before touching them (an ordinal import it calls before
/// `SHEvaluateSystemCommandTemplate`, the shell name and the file check; inferred to be a
/// network-path test).
fn is_network(path: &str) -> bool {
    path.starts_with(r"\\")
}

fn file_name(path: &str) -> &str {
    path.rsplit('\\').next().unwrap_or(path)
}

/// `_VerifyAndGetSpecialExeFilePath` 0x14005d9a8: for rundll32.exe the DLL named in its
/// arguments (up to the comma) stands for the item.
fn special_exe(command_line: &str, app: &str) -> Option<String> {
    if !file_name(app).eq_ignore_ascii_case("rundll32.exe") {
        return None;
    }
    let args = unsafe {
        let mut buf = wide(command_line);
        buf.truncate(260);
        if let Some(l) = buf.last_mut() {
            *l = 0;
        }
        let p = windows::Win32::UI::Shell::PathGetArgsW(PCWSTR(buf.as_ptr()));
        if p.is_null() {
            return None;
        }
        p.to_string().ok()?
    };
    let i = args.find(',')?;
    (i > 0).then(|| args[..i].to_string())
}

/// `TmGetDescriptionFromShellFolder` 0x14002ffc8: the item's normal display name from its
/// parent folder (with the extension when Explorer shows extensions).
fn shell_name(path: &str) -> Option<String> {
    use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
    use windows::Win32::UI::Shell::{IShellFolder, SHBindToParent, SHParseDisplayName, StrRetToBufW, SHGDN_NORMAL};
    if is_network(path) {
        return None;
    }
    unsafe {
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(path), None, &mut pidl, 0, None).ok()?;
        let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
        let r = (|| {
            let folder: IShellFolder = SHBindToParent(pidl, Some(&mut child)).ok()?;
            let mut sr = STRRET::default();
            folder.GetDisplayNameOf(child, SHGDN_NORMAL, &mut sr).ok()?;
            let mut buf = [0u16; 260];
            StrRetToBufW(&mut sr, Some(child), &mut buf).ok()?;
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            Some(String::from_utf16_lossy(&buf[..n]))
        })();
        windows::Win32::UI::Shell::ILFree(Some(pidl));
        r.filter(|s| !s.is_empty())
    }
}

/// `TmGetDescriptionFromVersionInfo` 0x140024cf8: FileDescription, else the shell name, else
/// the file name without its folder and extension with its first letter in upper case; then
/// leading and trailing blanks removed (`PathRemoveBlanksW`).
///
/// The original takes the version resource from the shared file information cache, which the
/// Processes page fills asynchronously; the startup list is built while Task Manager starts,
/// so most items find nothing there and never get their description or publisher (Known
/// bugs). The clone reads the version resource itself.
fn describe(path: &str) -> (String, String) {
    if path.is_empty() {
        return Default::default();
    }
    let (desc, company) = crate::procinfo::version_strings(path);
    let name = if !desc.is_empty() {
        desc
    } else if let Some(s) = shell_name(path) {
        s
    } else {
        let base = file_name(path);
        let stem = match base.rfind('.') {
            Some(i) if i > 0 => &base[..i],
            _ => base,
        };
        let mut c = stem.chars();
        match c.next() {
            Some(f) => f.to_uppercase().chain(c).collect(),
            None => String::new(),
        }
    };
    (name.trim_matches(|c| c == ' ' || c == '\t').to_string(), company)
}

fn exists(path: &str) -> bool {
    !is_network(path) && unsafe { windows::Win32::UI::Shell::PathFileExistsW(&HSTRING::from(path)).is_ok() }
}

/// `SetData` 0x140039828 for a Run value or a Startup folder entry.
fn item(raw: &str, value_name: &str, approval: [u8; 12], location_type: u32) -> Option<Item> {
    let cl = parse_command_line(raw)?;
    let command_line = cl.command_line.clone()?;
    let file = special_exe(&command_line, &cl.app).unwrap_or_else(|| cl.app.clone());
    let (name, publisher) = describe(&file);
    let mut item_type = TYPE_STARTUP;
    if !exists(&file) {
        item_type |= TYPE_INVALID_PATH;
    }
    let enabled = approval[0] & 1 == 0;
    let t = u64::from_le_bytes(approval[4..12].try_into().unwrap());
    Some(Item {
        item_type,
        icon: format!("file:{file}"),
        name,
        publisher,
        enabled,
        disabled_time: if enabled { 0 } else { t },
        location_type,
        command_line,
        raw: raw.to_string(),
        value_name: value_name.to_string(),
        file,
        impact: if enabled { IMPACT_NOT_MEASURED } else { IMPACT_NONE },
        ..Default::default()
    })
}

/// The per-location counters (`_InsertStartupItemToHeadList` 0x14003a048, `+0x22e8`): never
/// reset, so a list read again after a change numbers its items on from the last read
/// (observed: the HKCU Run items 35-46 after three reloads of 11 or 12).
static COUNTERS: Mutex<[u64; 6]> = Mutex::new([0; 6]);

fn next_key(location: u64) -> u64 {
    let i = (location >> 58).trailing_zeros() as usize;
    let mut c = COUNTERS.lock().unwrap();
    let n = c[i.min(5)];
    c[i.min(5)] += 1;
    location | n
}

fn enumerate() -> Startup {
    let mut s = Startup { items: Vec::new(), bios_seconds: bios_post_time() };
    folders(&mut s.items);
    registry(&mut s.items);
    packaged(&mut s.items);
    impact(&mut s.items);
    s
}

/// `LoadFolderList`: the user's Startup folder, then the common one; every entry but
/// directories, hidden files and desktop.ini, a shortcut by its target (`GetTargetFromLnkFile`
/// 0x1400a2fbc: "path args" or "path").
fn folders(out: &mut Vec<Item>) {
    use windows::Win32::Storage::FileSystem::{FindClose, FindFirstFileW, FindNextFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, WIN32_FIND_DATAW};
    for (id, location) in [(&windows::Win32::UI::Shell::FOLDERID_Startup, loc::USER_FOLDER), (&windows::Win32::UI::Shell::FOLDERID_CommonStartup, loc::COMMON_FOLDER)] {
        let Some(dir) = known_folder(id) else { continue };
        unsafe {
            let mut fd = WIN32_FIND_DATAW::default();
            let Ok(h) = FindFirstFileW(&HSTRING::from(format!(r"{dir}\*.*")), &mut fd) else { continue };
            loop {
                let len = fd.cFileName.iter().position(|&c| c == 0).unwrap_or(fd.cFileName.len());
                let name = String::from_utf16_lossy(&fd.cFileName[..len]);
                if fd.dwFileAttributes & (FILE_ATTRIBUTE_DIRECTORY.0 | FILE_ATTRIBUTE_HIDDEN.0) == 0 && !name.eq_ignore_ascii_case("desktop.ini") {
                    let target = if name.to_ascii_lowercase().ends_with(".lnk") { lnk_target(&format!(r"{dir}\{name}")) } else { Some(format!(r"{dir}\{name}")) };
                    if let Some(raw) = target {
                        let approval = read_approval(location, &name).unwrap_or([0; 12]);
                        if let Some(mut it) = item(&raw, &name, approval, 37504) {
                            it.key = next_key(location);
                            out.push(it);
                        }
                    }
                }
                if FindNextFileW(h, &mut fd).is_err() {
                    break;
                }
            }
            let _ = FindClose(h);
        }
    }
}

fn lnk_target(path: &str) -> Option<String> {
    use windows::core::Interface;
    use windows::Win32::System::Com::{CoCreateInstance, IPersistFile, CLSCTX_INPROC_SERVER, STGM};
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        link.cast::<IPersistFile>().ok()?.Load(&HSTRING::from(path), STGM(0)).ok()?;
        let mut p = [0u16; 260];
        link.GetPath(&mut p, std::ptr::null_mut(), 0).ok()?;
        let mut a = [0u16; 260];
        let args = link.GetArguments(&mut a).ok().map(|_| String::from_utf16_lossy(&a[..a.iter().position(|&c| c == 0).unwrap_or(0)])).unwrap_or_default();
        let p = String::from_utf16_lossy(&p[..p.iter().position(|&c| c == 0).unwrap_or(0)]);
        Some(if args.is_empty() { p } else { format!("{p} {args}") })
    }
}

/// `LoadRegistryList`: HKLM Run (64-bit view), HKCU Run, HKLM Wow6432Node Run (32-bit view,
/// with %ProgramFiles% mapped to the x86 folder by `TmMapProgramFilesEnvVarForWow64`); the
/// values with string data that isn't empty, in the key's order.
fn registry(out: &mut Vec<Item>) {
    for (root, path, view, location) in [
        (HKEY_LOCAL_MACHINE, RUN, KEY_WOW64_64KEY, loc::HKLM_RUN),
        (HKEY_CURRENT_USER, RUN, KEY_WOW64_64KEY, loc::HKCU_RUN),
        (HKEY_LOCAL_MACHINE, RUN_WOW, KEY_WOW64_32KEY, loc::HKLM_RUN32),
    ] {
        let mut k = HKEY::default();
        if unsafe { RegOpenKeyExW(root, &HSTRING::from(path), Some(0), KEY_READ | view, &mut k) }.is_err() {
            continue;
        }
        for (name, data) in string_values(k) {
            let data = if location == loc::HKLM_RUN32 { map_program_files_wow64(&data) } else { data };
            let approval = read_approval(location, &name).unwrap_or([0; 12]);
            if let Some(mut it) = item(&data, &name, approval, 37503) {
                it.key = next_key(location);
                out.push(it);
            }
        }
        unsafe {
            let _ = RegCloseKey(k);
        }
    }
}

/// The REG_SZ and REG_EXPAND_SZ values of a key (`TmRegKeyEnum`, `TmRegGetSZAndExpSZValue`),
/// unexpanded.
fn string_values(k: HKEY) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for i in 0.. {
        let mut name = [0u16; 16384];
        let mut nlen = name.len() as u32;
        let mut ty = 0u32;
        let mut dlen = 0u32;
        let r = unsafe { RegEnumValueW(k, i, Some(PWSTR(name.as_mut_ptr())), &mut nlen, None, Some(&mut ty), None, Some(&mut dlen)) };
        if r.is_err() {
            if r.0 == 234 {
                continue;
            }
            break;
        }
        if ty != REG_SZ.0 && ty != REG_EXPAND_SZ.0 {
            continue;
        }
        let n = String::from_utf16_lossy(&name[..nlen as usize]);
        let mut data = vec![0u16; dlen as usize / 2 + 1];
        let mut dl = dlen + 2;
        if unsafe { RegQueryValueExW(k, &HSTRING::from(n.as_str()), None, None, Some(data.as_mut_ptr() as *mut u8), Some(&mut dl)) }.is_err() {
            continue;
        }
        let end = data.iter().position(|&c| c == 0).unwrap_or(data.len());
        let s = String::from_utf16_lossy(&data[..end]);
        if !s.is_empty() {
            out.push((n, s));
        }
    }
    out
}

/// `TmMapProgramFilesEnvVarForWow64`: a 32-bit Run value's %ProgramFiles% and
/// %CommonProgramFiles% mean the x86 folders (inferred from the name; no such value here).
fn map_program_files_wow64(s: &str) -> String {
    let mut out = s.to_string();
    for (from, to) in [("%programfiles%", "%ProgramFiles(x86)%"), ("%commonprogramfiles%", "%CommonProgramFiles(x86)%")] {
        if let Some(i) = out.to_ascii_lowercase().find(from) {
            out.replace_range(i..i + from.len(), to);
        }
    }
    out
}

/// `GetBIOSPostTime` 0x140159854: FwPOSTTime, else POSTTime, in milliseconds.
fn bios_post_time() -> Option<f64> {
    let read = |name: &str| -> Option<u32> {
        let mut v = 0u32;
        let mut len = 4u32;
        unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, &HSTRING::from(r"System\CurrentControlSet\Control\Session Manager\Power"), &HSTRING::from(name), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut len)) }.ok().ok()?;
        Some(v)
    };
    let ms = read("FwPOSTTime").filter(|&v| v != 0).or_else(|| read("POSTTime"))?;
    Some(ms as f64 / 1000.0)
}

// ---- packaged startup tasks ------------------------------------------------------------------

/// `Windows.ApplicationModel.Internal.StartupTaskInternal`'s statics
/// (`PackagedStartupTasks::Create` 0x140097b90): slot 6 returns every package's startup tasks
/// as an `IAsyncOperation<IVectorView<StartupTaskInternal>>`.
const IID_STATICS: GUID = GUID::from_u128(0x9a3392ce_bb67_4d5d_a130_59b6ca9ee5a3);
const IID_ASYNC_INFO: GUID = GUID::from_u128(0x00000036_0000_0000_c000_000000000046);

type GetOut = unsafe extern "system" fn(*mut core::ffi::c_void, *mut *mut core::ffi::c_void) -> HRESULT;
type GetAt = unsafe extern "system" fn(*mut core::ffi::c_void, u32, *mut *mut core::ffi::c_void) -> HRESULT;
type GetU32 = unsafe extern "system" fn(*mut core::ffi::c_void, *mut u32) -> HRESULT;
type GetI32 = unsafe extern "system" fn(*mut core::ffi::c_void, *mut i32) -> HRESULT;
type GetI64 = unsafe extern "system" fn(*mut core::ffi::c_void, *mut i64) -> HRESULT;
type GetStr = unsafe extern "system" fn(*mut core::ffi::c_void, *mut windows::core::HSTRING) -> HRESULT;
type SetState = unsafe extern "system" fn(*mut core::ffi::c_void, i32, *mut *mut core::ffi::c_void) -> HRESULT;

unsafe fn slot<T: Copy>(obj: *mut core::ffi::c_void, i: usize) -> T {
    let vt = *(obj as *const *const usize);
    std::mem::transmute_copy(&*vt.add(i))
}

/// Waits for an async operation (`WaitForCompletion`): polls `IAsyncInfo::Status` up to 10 s.
unsafe fn wait(op: &windows::core::IUnknown) -> bool {
    let mut info = std::ptr::null_mut();
    if op.query(&IID_ASYNC_INFO, &mut info).is_err() {
        return false;
    }
    let info = windows::core::IUnknown::from_raw(info);
    for _ in 0..1000 {
        let mut st = 0i32;
        if slot::<GetI32>(info.as_raw(), 7)(info.as_raw(), &mut st).is_err() {
            return false;
        }
        match st {
            0 => std::thread::sleep(std::time::Duration::from_millis(10)),
            1 => return true,
            _ => return false,
        }
    }
    false
}

/// The tasks in the order the statics return them (`IStartupTaskInternal`, `FillValues`
/// 0x14008e868: slot 8 the display name, 9 the publisher, 11 the AUMID, 12 the executable, 14
/// the package full name, 15 the logo, 18 the task id, 16 the state; enabled is state 2).
unsafe fn startup_tasks() -> Vec<windows::core::IUnknown> {
    use windows::Win32::System::WinRT::RoGetActivationFactory;
    let Ok(f) = RoGetActivationFactory::<windows::core::IUnknown>(&HSTRING::from("Windows.ApplicationModel.Internal.StartupTaskInternal")) else { return Vec::new() };
    let mut statics = std::ptr::null_mut();
    if f.query(&IID_STATICS, &mut statics).is_err() {
        return Vec::new();
    }
    let statics = windows::core::IUnknown::from_raw(statics);
    let mut op = std::ptr::null_mut();
    if slot::<GetOut>(statics.as_raw(), 6)(statics.as_raw(), &mut op).is_err() || op.is_null() {
        return Vec::new();
    }
    let op = windows::core::IUnknown::from_raw(op);
    if !wait(&op) {
        return Vec::new();
    }
    let mut vec = std::ptr::null_mut();
    if slot::<GetOut>(op.as_raw(), 8)(op.as_raw(), &mut vec).is_err() || vec.is_null() {
        return Vec::new();
    }
    let vec = windows::core::IUnknown::from_raw(vec);
    let mut n = 0u32;
    if slot::<GetU32>(vec.as_raw(), 7)(vec.as_raw(), &mut n).is_err() {
        return Vec::new();
    }
    (0..n)
        .filter_map(|i| {
            let mut it = std::ptr::null_mut();
            slot::<GetAt>(vec.as_raw(), 6)(vec.as_raw(), i, &mut it).ok().ok()?;
            (!it.is_null()).then(|| windows::core::IUnknown::from_raw(it))
        })
        .collect()
}

unsafe fn task_str(t: &windows::core::IUnknown, i: usize) -> String {
    let mut h = HSTRING::new();
    if slot::<GetStr>(t.as_raw(), i)(t.as_raw(), &mut h).is_err() {
        return String::new();
    }
    h.to_string()
}

fn packaged(out: &mut Vec<Item>) {
    unsafe {
        for t in startup_tasks().iter() {
            let mut state = 0i32;
            if slot::<GetI32>(t.as_raw(), 16)(t.as_raw(), &mut state).is_err() {
                continue;
            }
            let exe = task_str(t, 12);
            let enabled = state == 2;
            // `FillValues`: a task that isn't enabled has its last disabled time from slot 7,
            // which is Unix seconds (the task's LastDisabledTime value: 1722817870 for one
            // disabled on 2024-08-05). The original takes it for a FILETIME, a moment in 1601
            // that the Disabled time column can't show, and drops that row while the column
            // shows (Known bugs); the clone converts it.
            let mut secs = 0i64;
            let disabled_time = if !enabled && slot::<GetI64>(t.as_raw(), 7)(t.as_raw(), &mut secs).is_ok() && secs > 0 { (secs as u64 + 11_644_473_600) * 10_000_000 } else { 0 };
            out.push(Item {
                key: next_key(loc::PACKAGED),
                // `SetPackagedAppData` creates the entry as 0x2a000
                item_type: TYPE_STARTUP | TYPE_PACKAGED | TYPE_INVALID_PATH,
                name: task_str(t, 8),
                publisher: task_str(t, 9),
                enabled,
                disabled_time,
                // observed: the app's Start menu logo, as the Processes page shows an immersive
                // app (not the task's 150 px tile, which would shrink to a dot)
                icon: format!("logo:{}", task_str(t, 11)),
                aumid: task_str(t, 11),
                package_full_name: task_str(t, 14),
                task_id: task_str(t, 18),
                raw: exe.clone(),
                command_line: exe,
                impact: if enabled { IMPACT_NOT_MEASURED } else { IMPACT_NONE },
                ..Default::default()
            });
        }
    }
}

/// `PackagedStartupTask::SetIsDisabled` 0x1401b5cd8: slot 6 of the task with the new state (1
/// disabled by the user, 2 enabled), waited for.
pub fn set_packaged_enabled(key: u64, package_full_name: &str, task_id: &str, enable: bool) -> bool {
    let ok = unsafe {
        startup_tasks().into_iter().find(|t| task_str(t, 14) == package_full_name && task_str(t, 18) == task_id).is_some_and(|t| {
            let mut op = std::ptr::null_mut();
            slot::<SetState>(t.as_raw(), 6)(t.as_raw(), if enable { 2 } else { 1 }, &mut op).is_ok() && !op.is_null() && wait(&windows::core::IUnknown::from_raw(op))
        })
    };
    if ok {
        set_state(key, enable, 0);
    }
    ok
}

// ---- startup impact --------------------------------------------------------------------------

/// `CStartupImpactHelper::CalcStartupImpact` 0x1400aa9cc.
pub fn impact_of(cpu_ms: f64, disk_mb: f64) -> u32 {
    let mut r = IMPACT_MEDIUM;
    if cpu_ms > 1000.0 || disk_mb > 3.0 {
        r = IMPACT_HIGH;
    }
    if cpu_ms < 300.0 && disk_mb < 0.292 {
        r = IMPACT_LOW;
    }
    r
}

#[derive(Clone, Debug, Default)]
struct SiProcess {
    pid: u32,
    start: String,
    parent_pid: u32,
    parent_start: String,
    command_line: Option<String>,
    cpu_ms: f64,
    disk_mb: f64,
    used: bool,
}

/// `GetStartupProcessesIndex` 0x14002c580 and `MapStartupProcesses` 0x14002bc88: the first
/// unmatched process of the StartupInfo file whose command line equals the item's, and its
/// descendants by parent PID and start time; the item's CPU and disk are their sums. Only the
/// newest of the user's five files counts (`GetSIFileNames` 0x140082604); the folder is not
/// readable unelevated.
///
/// The original stops reading the file at the first process whose command line it can't
/// normalize (one longer than 1023 characters, as WebView2's are) and then matches nothing,
/// so every enabled item shows "Not measured" (Known bugs); the clone skips that process.
fn impact(items: &mut [Item]) {
    let Some(mut procs) = startup_info() else { return };
    for it in items.iter_mut().filter(|i| !i.packaged()) {
        let Some(first) = procs.iter().position(|p| !p.used && p.command_line.as_deref().is_some_and(|c| eq_ignore_case(c, &it.command_line))) else { continue };
        let mut stack = vec![first];
        let (mut cpu, mut disk) = (0.0, 0.0);
        while let Some(i) = stack.pop() {
            if procs[i].used {
                continue;
            }
            procs[i].used = true;
            cpu += procs[i].cpu_ms;
            disk += procs[i].disk_mb;
            let (pid, start) = (procs[i].pid, procs[i].start.clone());
            stack.extend(procs.iter().enumerate().filter(|(_, c)| !c.used && c.parent_pid == pid && c.parent_start == start).map(|(j, _)| j));
        }
        it.cpu_ms = cpu;
        it.disk_mb = disk;
        it.measured = true;
        // a matched item has an impact whatever its state; an unmatched one keeps "None" when
        // disabled and "Not measured" otherwise (`MapStartupProcesses`)
        it.impact = impact_of(cpu, disk);
    }
}

fn eq_ignore_case(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.chars().zip(b.chars()).all(|(x, y)| x == y || x.to_lowercase().eq(y.to_lowercase()))
}

fn startup_info() -> Option<Vec<SiProcess>> {
    let sid = current_user_sid()?;
    let dir = std::env::var("WINDIR").ok()?;
    let newest = (1..=5)
        .filter_map(|n| {
            let p = format!(r"{dir}\system32\WDI\LogFiles\StartupInfo\{sid}_StartupInfo{n}.xml");
            let m = std::fs::metadata(&p).ok()?;
            std::fs::File::open(&p).ok()?;
            Some((m.modified().ok()?, p))
        })
        .max_by_key(|x| x.0)?
        .1;
    let bytes = std::fs::read(newest).ok()?;
    let text = if bytes.starts_with(&[0xFF, 0xFE]) {
        String::from_utf16_lossy(&bytes[2..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>())
    } else {
        String::from_utf8_lossy(&bytes).into_owned()
    };
    Some(parse_startup_info(&text))
}

/// `ReadProcessAttributes` 0x14008165c and `ReadProcessInfo` 0x1400817d4: each `<Process>`'s PID
/// attribute and its StartTime, ParentPID, ParentStartTime, CommandLine, CpuUsage (Units="us",
/// kept in ms) and DiskUsage (Units="bytes", kept in MB) elements.
fn parse_startup_info(xml: &str) -> Vec<SiProcess> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find("<Process") {
        let after = &rest[i + 8..];
        if !after.starts_with([' ', '>', '\t', '\r', '\n']) {
            rest = after;
            continue;
        }
        let end = after.find("</Process>").unwrap_or(after.len());
        let body = &after[..end];
        rest = &after[end..];
        let head_end = body.find('>').unwrap_or(0);
        let head = &body[..head_end];
        let mut p = SiProcess { pid: attr(head, "PID").and_then(|v| v.parse().ok()).unwrap_or(0), ..Default::default() };
        let inner = &body[head_end + 1..];
        let elem = |name: &str| -> Option<(String, String)> {
            let open = format!("<{name}");
            let i = inner.find(&open)?;
            let s = &inner[i + open.len()..];
            let gt = s.find('>')?;
            let attrs = s[..gt].to_string();
            let content = &s[gt + 1..];
            let close = content.find(&format!("</{name}>"))?;
            let mut v = content[..close].to_string();
            if let Some(c) = v.strip_prefix("<![CDATA[").and_then(|c| c.strip_suffix("]]>")) {
                v = c.to_string();
            } else {
                v = unescape(&v);
            }
            Some((attrs, v))
        };
        if let Some((_, v)) = elem("StartTime") {
            p.start = v;
        }
        if let Some((_, v)) = elem("ParentStartTime") {
            p.parent_start = v;
        }
        if let Some((_, v)) = elem("ParentPID") {
            p.parent_pid = v.trim().parse().unwrap_or(0);
        }
        if let Some((a, v)) = elem("CpuUsage") {
            if attr(&a, "Units").is_some_and(|u| u.eq_ignore_ascii_case("us")) {
                p.cpu_ms = v.trim().parse::<f64>().unwrap_or(0.0) / 1000.0;
            }
        }
        if let Some((a, v)) = elem("DiskUsage") {
            if attr(&a, "Units").is_some_and(|u| u.eq_ignore_ascii_case("bytes")) {
                p.disk_mb = v.trim().parse::<f64>().unwrap_or(0.0) / 1048576.0;
            }
        }
        if let Some((_, v)) = elem("CommandLine") {
            p.command_line = parse_command_line(&v).and_then(|c| c.command_line);
        }
        out.push(p);
    }
    out
}

fn attr(head: &str, name: &str) -> Option<String> {
    let key = format!("{name}=\"");
    let mut s = head;
    while let Some(i) = s.find(&key) {
        if i == 0 || s[..i].ends_with([' ', '\t', '\r', '\n']) {
            let v = &s[i + key.len()..];
            return Some(unescape(&v[..v.find('"')?]));
        }
        s = &s[i + key.len()..];
    }
    None
}

fn unescape(s: &str) -> String {
    s.replace("&quot;", "\"").replace("&apos;", "'").replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&")
}

fn current_user_sid() -> Option<String> {
    use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
    use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
    use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    unsafe {
        let mut tok = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut tok).ok()?;
        let mut buf = vec![0u8; 256];
        let mut len = 0u32;
        let r = GetTokenInformation(tok, TokenUser, Some(buf.as_mut_ptr() as *mut _), buf.len() as u32, &mut len);
        let _ = CloseHandle(tok);
        r.ok()?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut s = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut s).ok()?;
        let out = s.to_string().ok();
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(s.0 as *mut _)));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Prints this machine's list (`cargo test -p tm-data startup::tests::dump -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn dump() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        let t = std::time::Instant::now();
        let s = enumerate();
        println!("{:?} bios {:?}", t.elapsed(), s.bios_seconds);
        for i in &s.items {
            println!("{:#x}:{} {:?} | {:?} | en={} t={} imp={} | {:?} | {:?} | {}", i.item_type, i.key, i.name, i.publisher, i.enabled, i.disabled_time, i.impact, i.command_line, i.file, i.icon);
        }
    }

    #[test]
    fn impact_thresholds() {
        assert_eq!(impact_of(1001.0, 0.0), IMPACT_HIGH);
        assert_eq!(impact_of(0.0, 3.1), IMPACT_HIGH);
        assert_eq!(impact_of(299.0, 0.29), IMPACT_LOW);
        assert_eq!(impact_of(300.0, 0.1), IMPACT_MEDIUM);
        assert_eq!(impact_of(500.0, 1.0), IMPACT_MEDIUM);
    }

    #[test]
    fn manual_parse_takes_quoted_or_first_word() {
        assert_eq!(manual_parse(r#""C:\a b\c.exe" -x"#), (r"C:\a b\c.exe".to_string(), "-x".to_string()));
        assert_eq!(manual_parse(r"C:\Program Files\x.exe --y"), (r"C:\Program".to_string(), r"Files\x.exe --y".to_string()));
    }

    #[test]
    fn startup_info_processes_and_descendants() {
        let xml = r#"<?xml version="1.0" encoding="UTF-16"?>
<StartupData>
	<Process Name="C:\a.exe" PID="10" StartedInTraceSec="1">
		<StartTime>2026/09/18:21:16:27.1481089</StartTime>
		<CommandLine><![CDATA["C:\Windows\System32\cmd.exe" /c x]]></CommandLine>
		<DiskUsage Units="bytes">2097152</DiskUsage>
		<CpuUsage Units="us">143176</CpuUsage>
		<ParentPID>4</ParentPID>
		<ParentStartTime>2026/09/18:21:16:26.0</ParentStartTime>
	</Process>
	<Process Name="C:\b.exe" PID="11">
		<StartTime>2026/09/18:21:16:28.0</StartTime>
		<CommandLine><![CDATA[C:\Windows\System32\cmd.exe /k]]></CommandLine>
		<DiskUsage Units="bytes">1048576</DiskUsage>
		<CpuUsage Units="ms">5</CpuUsage>
		<ParentPID>10</ParentPID>
		<ParentStartTime>2026/09/18:21:16:27.1481089</ParentStartTime>
	</Process>
</StartupData>"#;
        let p = parse_startup_info(xml);
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].pid, 10);
        assert!((p[0].cpu_ms - 143.176).abs() < 1e-9);
        assert!((p[0].disk_mb - 2.0).abs() < 1e-9);
        assert_eq!(p[1].cpu_ms, 0.0, "other units are ignored");
        assert_eq!(p[1].parent_pid, 10);
        assert_eq!(p[0].command_line.as_deref(), Some(r#""C:\Windows\System32\cmd.exe" /c x"#));
    }
}
