//! Debug (30452), Create memory dump file (48064, and 30453 which the menus hide) and the live
//! kernel memory dump submenu (30534: 30512 full, 30513 kernel stacks; 30514 is the settings
//! link) on the original's paths (`taskmgr-exe.md` 23).
//!
//! Details: `WdcListView::OnCommand` 0x1400cdaec sends 0x76F4 (Debug) to
//! `WdcListView::AttachDebugger` 0x1401679ac and 0x76F5/0xBBC0 (the dumps) to
//! `WdcListView::CreateDumpFile` 0x140167ae8, and shows an error other than E_FAIL with
//! `TmShowErrorMessage`. Processes and Users: `WdcApplicationsMonitor::AtmOnProcessCommand`
//! 0x140188ef0 calls the same `AttachDebugger` 0x140178fa0 and `CreateMiniDump` 0x14017a2a4 and
//! shows any error. Both start the live kernel dumps with `StartLiveKernelDumpCollection`
//! 0x1401537c8 (`CreateLiveKernelDump` 0x140179afc) and show its errors.
//!
//! The dialog is the original's LiveKernelDumpDialog (`LKDDialogViewModel`): a status picks the
//! title, the text and the buttons (`ConverterFunctions::DumpCollectionDialog*`), and the
//! secondary button becomes an action (`LiveKernelDumpDialog::SetLKDActionWithUserInput`
//! 0x1401ef27c). The original runs each command on a thread that waits for its dialogs
//! (`ShowDialogAndWaitForUsersInput`); the clone keeps the same steps in [`Job`], which the
//! shell drives from the dialog's events and the dump thread's message (`WM_APP_DUMP`).

use crate::endtask::{last_hr, safe_open_process, Owned, E_ACCESSDENIED, E_FAIL};
use crate::log;
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, LocalFree, HANDLE, HLOCAL, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{CreateDirectoryW, CreateFileW, FileDispositionInfo, GetTempPath2W, SetFileInformationByHandle, CREATE_ALWAYS, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_DISPOSITION_INFO, FILE_FLAGS_AND_ATTRIBUTES, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_NONE, OPEN_EXISTING};
use windows::Win32::System::Diagnostics::Debug::{FormatMessageW, MiniDumpWriteDump, FORMAT_MESSAGE_ALLOCATE_BUFFER, FORMAT_MESSAGE_ARGUMENT_ARRAY, FORMAT_MESSAGE_FROM_STRING, MINIDUMP_TYPE};
use windows::Win32::System::Threading::{CreateEventW, CreateProcessW, GetCurrentProcess, SetEvent, CREATE_NEW_CONSOLE, PROCESS_INFORMATION, STARTUPINFOW};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the main window when a dump thread ends: WPARAM the job's id, LPARAM its result
/// (an HRESULT for a process dump, the NTSTATUS for a live kernel dump).
pub const WM_APP_DUMP: u32 = WM_APP + 15;

/// `LKDDialogViewModel::Status`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Succeeded = 0,
    FailedRetry = 1,
    FailedNoRetry = 2,
    PendingLkd = 3,
    PendingMiniDump = 4,
}

/// `DumpKind`, set by `LiveKernelDumpDialog::LoadDialogInfo` 0x1401eb4d8 before each command:
/// 0 for 0x7730 (full), 1 for 0x7731 (kernel stacks), 2 for a process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Full,
    KernelStacks,
    Process,
}

/// `LiveKernelDumpDialog::GetDialogAction`: -1 before each kind-6 dialog
/// (`ShowDialog` 0x1401e5860), ERROR_SUCCESS to open the file's folder, ERROR_RETRY,
/// ERROR_CANCELLED.
pub mod action {
    pub const NONE: i32 = -1;
    pub const OPEN: i32 = 0;
    pub const RETRY: i32 = 0x4D5;
    pub const CANCEL: i32 = 0x4C7;
}

/// `SetLKDActionWithUserInput` 0x1401ef27c: only the secondary button (ContentDialogResult 2)
/// sets an action, from the dialog's status.
pub fn user_action(status: Status, result: i32) -> Option<i32> {
    if result != 2 {
        return None;
    }
    match status {
        Status::Succeeded => Some(action::OPEN),
        Status::FailedRetry => Some(action::RETRY),
        Status::PendingLkd | Status::PendingMiniDump => Some(action::CANCEL),
        Status::FailedNoRetry => None,
    }
}

/// What the dialog shows for a status (`ConverterFunctions::DumpCollectionDialogTitle`,
/// `...Description`, `...PrimaryButtonText`, `...SecondaryButtonText`,
/// `IsDumpProgressBarVisible` 0x140252470, `IsCopyButtonVisible` 0x14010b510).
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub title: String,
    pub description: String,
    pub primary: Option<String>,
    pub secondary: String,
    /// The indeterminate bar: `Visibility(status == 0)`, collapsed on success only, so the
    /// failure dialogs show it too (copied).
    pub progress: bool,
    /// The Copy path button: `Visibility(status != 0)`, on success only.
    pub copy_path: bool,
}

pub fn look(kind: Kind, status: Status, message: &str) -> Look {
    let s = tm_res::s;
    let title = s(if kind == Kind::Process { "DialogPage_LKD_Dialog_Title_MiniDump" } else { "DialogPage_LKD_Dialog_Title_LKD" }).to_string();
    let description = match status {
        Status::PendingLkd => s("DialogPage_LKD_Dialog_Description_Pending_LKD").to_string(),
        Status::PendingMiniDump => s("DialogPage_LKD_Dialog_Description_Pending_MiniDump").to_string(),
        _ => {
            let template = match status {
                Status::Succeeded => "DialogPage_LKD_Dialog_Description_Successful",
                Status::FailedRetry => "DialogPage_LKD_Dialog_Description_Failed_WithRetry",
                _ => "DialogPage_LKD_Dialog_Description_Failed_WithoutRetry",
            };
            if message.is_empty() {
                String::new()
            } else {
                format_message(s(template), message)
            }
        }
    };
    let (primary, secondary) = match status {
        Status::Succeeded => (Some("DialogPage_LKDDialog_OK_Button"), "DialogPage_LKDDialog_OpenFileLocation_Button"),
        Status::FailedRetry => (Some("DialogPage_LKDDialog_OK_Button"), "DialogPage_LKDDialog_Retry_Button"),
        Status::FailedNoRetry => (None, "DialogPage_LKDDialog_OK_Button"),
        Status::PendingLkd | Status::PendingMiniDump => (None, "DialogPage_LKDDialog_Cancel_Button"),
    };
    Look {
        title,
        description,
        primary: primary.map(|k| s(k).to_string()),
        secondary: s(secondary).to_string(),
        progress: status != Status::Succeeded,
        copy_path: status == Status::Succeeded,
    }
}

/// `FormatMessageW(FROM_STRING | ALLOCATE_BUFFER | ARGUMENT_ARRAY)` with one string argument,
/// as the description converter calls it (which also turns each line break into CR LF).
pub fn format_message(template: &str, arg: &str) -> String {
    let t = HSTRING::from(template);
    let a = HSTRING::from(arg);
    let args = [a.as_ptr() as usize];
    let mut buf = PWSTR::null();
    unsafe {
        let n = FormatMessageW(
            FORMAT_MESSAGE_FROM_STRING | FORMAT_MESSAGE_ALLOCATE_BUFFER | FORMAT_MESSAGE_ARGUMENT_ARRAY,
            Some(t.as_ptr() as *const _),
            0,
            0,
            PWSTR(&mut buf as *mut PWSTR as *mut u16),
            0,
            Some(args.as_ptr() as *const *const i8),
        );
        if n == 0 || buf.is_null() {
            return String::new();
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(buf.0, n as usize));
        let _ = LocalFree(Some(HLOCAL(buf.0 as *mut _)));
        s
    }
}

// ---------------------------------------------------------------------------------------------
// Debug

/// `GetGlobalDebugger` 0x14017b870: HKLM AeDebug's "Debugger" (REG_SZ only, 0x208 bytes; a
/// missing value is 0x80070002), reduced to its program by `TmGetDetailsFromCrudeCmdLine`
/// 0x140081d70.
pub fn global_debugger() -> Result<String, i32> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
    let mut buf = [0u16; 0x104];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\AeDebug"), w!("Debugger"), RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)) };
    if r.0 != 0 {
        return Err(((r.0 & 0xFFFF) | 0x8007_0000) as i32);
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    crude_cmdline_application(&String::from_utf16_lossy(&buf[..n]))
}

/// `TmGetDetailsFromCrudeCmdLine` 0x140081d70 (the application only): environment variables
/// expanded (`TmExpandEnvironmentVariables`), then `SHEvaluateSystemCommandTemplate`, or
/// `TmManualParseCmdLine` when that fails. The original asks SHCORE ordinal 170 first whether
/// to use the shell function; the clone always tries it. The manual parse is inferred: the
/// quoted program, or the text up to the first space.
pub fn crude_cmdline_application(cmd: &str) -> Result<String, i32> {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    use windows::Win32::UI::Shell::SHEvaluateSystemCommandTemplate;
    let src = HSTRING::from(cmd);
    let mut buf = vec![0u16; 0x8000];
    let n = unsafe { ExpandEnvironmentStringsW(&src, Some(&mut buf)) } as usize;
    let expanded = if n > 0 && n <= buf.len() { String::from_utf16_lossy(&buf[..n - 1]) } else { cmd.to_string() };
    let mut app = PWSTR::null();
    if unsafe { SHEvaluateSystemCommandTemplate(&HSTRING::from(expanded.as_str()), &mut app, None, None) }.is_ok() && !app.is_null() {
        let s = unsafe { app.to_string() }.unwrap_or_default();
        unsafe { windows::Win32::System::Com::CoTaskMemFree(Some(app.0 as *const _)) };
        return Ok(s);
    }
    manual_parse(&expanded).ok_or(E_FAIL)
}

fn manual_parse(cmd: &str) -> Option<String> {
    let t = cmd.trim_start();
    let app = if let Some(rest) = t.strip_prefix('"') { rest.split('"').next()? } else { t.split(' ').next()? };
    (!app.is_empty()).then(|| app.to_string())
}

/// `RunTimeSettings::IsDebuggerInstalled` 0x1400b0258: `GetGlobalDebugger` succeeded, asked
/// once (DAT_1405345ac).
pub fn debugger_installed() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    *INSTALLED.get_or_init(|| global_debugger().is_ok())
}

/// The command line `AttachDebugger` starts: `StringCchPrintfW(L"%s -p %ld", debugger, pid)`
/// (the program as `GetGlobalDebugger` returns it, unquoted).
pub fn debugger_command(app: &str, pid: u32) -> String {
    format!("{app} -p {}", pid as i32)
}

/// `AttachDebugger` 0x140178fa0: 1 without a debugger (nothing is shown), then the process
/// checked with `WdcSafeOpenProcess(0x1000)` and the debugger started with
/// `CreateProcessW(NULL, cmd, .., CREATE_NEW_CONSOLE)`.
pub fn attach_debugger(pid: u32, create_time: i64) -> i32 {
    let Ok(app) = global_debugger() else {
        log!("No default debugger present");
        return 1;
    };
    if let Err(hr) = safe_open_process(0x1000, pid, create_time) {
        return hr;
    }
    let mut cmd: Vec<u16> = debugger_command(&app, pid).encode_utf16().chain([0]).collect();
    if cmd.len() > 0x208 {
        return 0x8007_007Au32 as i32;
    }
    let si = STARTUPINFOW { cb: std::mem::size_of::<STARTUPINFOW>() as u32, ..Default::default() };
    let mut pi = PROCESS_INFORMATION::default();
    match unsafe { CreateProcessW(PCWSTR::null(), Some(PWSTR(cmd.as_mut_ptr())), None, None, false, CREATE_NEW_CONSOLE, None, PCWSTR::null(), &si, &mut pi) } {
        Ok(()) => {
            unsafe {
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
            }
            0
        }
        Err(_) => last_hr(),
    }
}

// ---------------------------------------------------------------------------------------------
// Process dumps

/// `DAT_1402f7050`: the access `CreateMiniDump` asks for, in turn, until one opens the process.
pub const DUMP_ACCESS: [u32; 4] = [0x1F_FFFF, 0x450, 0x410, 0x400];

/// The dump type `MiniDumpThreadProc` writes: full memory, handles, unloaded modules, full
/// memory info, thread info, inaccessible memory ignored, IPT trace (the file's header shows
/// 0x621826: dbghelp adds 0x200000, MiniDumpWithAvxXStateContext).
pub const MINIDUMP_FLAGS: u32 = 0x42_1826;

/// `CreateMiniDump`'s open loop: `WdcSafeOpenProcess` with each of [`DUMP_ACCESS`]; the last
/// error when none works.
pub(crate) fn open_for_dump(pid: u32, create_time: i64) -> Result<Owned, i32> {
    let mut last = E_FAIL;
    for a in DUMP_ACCESS {
        match safe_open_process(a, pid, create_time) {
            Ok(h) => return Ok(h),
            Err(hr) => last = hr,
        }
    }
    Err(last)
}

/// `GenerateCrashDumpFilePath` 0x14017ac3c: `GetTempPath2W`, then [`dump_path_in`].
pub fn crash_dump_path(image_name: &str) -> Result<String, i32> {
    let mut buf = [0u16; 0x105];
    let n = unsafe { GetTempPath2W(Some(&mut buf)) } as usize;
    if n == 0 {
        return Err(last_hr());
    }
    dump_path_in(&String::from_utf16_lossy(&buf[..n]), image_name)
}

/// The image name appended to `dir` (`PathCchAppend`), its extension replaced by ".DMP"
/// (`PathRemoveExtensionW`, `StringCchCatW`), made unique with `PathYetAnotherMakeUniqueName`
/// ("PING.DMP", then "PING (2).DMP").
pub fn dump_path_in(dir: &str, image_name: &str) -> Result<String, i32> {
    path_unique(dir, image_name, true)
}

fn path_unique(dir: &str, name: &str, strip_extension: bool) -> Result<String, i32> {
    use windows::Win32::UI::Shell::{PathCchAppend, PathRemoveExtensionW, PathYetAnotherMakeUniqueName};
    let mut buf = [0u16; 260];
    let d: Vec<u16> = dir.encode_utf16().collect();
    if d.len() >= buf.len() {
        return Err(0x8007_007Au32 as i32);
    }
    buf[..d.len()].copy_from_slice(&d);
    unsafe {
        PathCchAppend(&mut buf, &HSTRING::from(name)).map_err(|e| e.code().0)?;
        if strip_extension {
            PathRemoveExtensionW(PWSTR(buf.as_mut_ptr()));
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let ext: Vec<u16> = ".DMP".encode_utf16().collect();
            if n + ext.len() >= buf.len() {
                return Err(0x8007_007Au32 as i32);
            }
            buf[n..n + ext.len()].copy_from_slice(&ext);
        }
        let src = buf;
        if !PathYetAnotherMakeUniqueName(&mut buf, PCWSTR(src.as_ptr()), PCWSTR::null(), PCWSTR::null()).as_bool() {
            return Err(last_hr());
        }
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    Ok(String::from_utf16_lossy(&buf[..n]))
}

/// `FUN_14017a848`: marks the file for deletion through its handle
/// (`NtSetInformationFile(FileDispositionInformation)`); it goes when the last handle closes.
pub fn delete_on_close(file: HANDLE) {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    unsafe {
        let _ = SetFileInformationByHandle(file, FileDispositionInfo, &info as *const _ as *const _, std::mem::size_of::<FILE_DISPOSITION_INFO>() as u32);
    }
}

/// `IOSTaskCompletion` (CLSID_OSTaskCompletion {07FC2B94-5285-417E-8AC3-C2CE5240B0FA}): keeps a
/// packaged app from being suspended while its dump is written.
#[windows_core::interface("C7E40572-C36A-43EA-9A40-F3B168DA5558")]
unsafe trait IOSTaskCompletion: windows_core::IUnknown {
    fn begin_task(&self, pid: u32, flags: u32) -> windows_core::HRESULT;
    fn end_task(&self) -> windows_core::HRESULT;
}

const CLSID_OS_TASK_COMPLETION: windows_core::GUID = windows_core::GUID::from_u128(0x07FC2B94_5285_417E_8AC3_C2CE5240B0FA);

/// `MiniDumpThreadProc` 0x140180990: for a packaged process, COM on the thread, up to five
/// one-second waits while `IPackageDebugSettings::GetPackageExecutionState` says the package
/// is suspending (2), then `IOSTaskCompletion::BeginTask(pid, 0x10000)`, held until the dump
/// is written; then `MiniDumpWriteDump(.., 0x421826)`. Returns the HRESULT. (The original's
/// RPC timeouts on the COM calls, `CRPCTimeout` 4000 and 1000 ms, are not copied.)
fn write_minidump(process: &Owned, pid: u32, file: &Owned, packaged: bool) -> i32 {
    use windows::Win32::Storage::Packaging::Appx::GetPackageFullName;
    use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::Win32::UI::Shell::{IPackageDebugSettings, PackageDebugSettings};
    let mut com = false;
    let mut task: Option<IOSTaskCompletion> = None;
    if packaged && unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok() {
        com = true;
        if let Ok(pds) = unsafe { CoCreateInstance::<_, IPackageDebugSettings>(&PackageDebugSettings, None::<&windows_core::IUnknown>, CLSCTX_INPROC_SERVER) } {
            let mut len = 0u32;
            let _ = unsafe { GetPackageFullName(process.0, &mut len, None) };
            let mut name = vec![0u16; len.max(1) as usize];
            if len > 0 && unsafe { GetPackageFullName(process.0, &mut len, Some(PWSTR(name.as_mut_ptr()))) }.0 == 0 {
                if let Ok(ev) = unsafe { CreateEventW(None, false, false, PCWSTR::null()) } {
                    let ev = Owned(ev);
                    let mut ok = true;
                    for _ in 0..5 {
                        match unsafe { pds.GetPackageExecutionState(PCWSTR(name.as_ptr())) } {
                            Ok(s) if s.0 == 2 => {}
                            Ok(_) => break,
                            Err(_) => {
                                ok = false;
                                break;
                            }
                        }
                        if unsafe { WaitForSingleObject(ev.0, 1000) }.0 != 0x102 {
                            ok = false;
                            break;
                        }
                    }
                    if ok {
                        if let Ok(t) = unsafe { CoCreateInstance::<_, IOSTaskCompletion>(&CLSID_OS_TASK_COMPLETION, None::<&windows_core::IUnknown>, CLSCTX_INPROC_SERVER) } {
                            let _ = unsafe { t.begin_task(pid, 0x10000) };
                            task = Some(t);
                        }
                    }
                }
            }
        }
    }
    let hr = match unsafe { MiniDumpWriteDump(process.0, pid, file.0, MINIDUMP_TYPE(MINIDUMP_FLAGS as i32), None, None, None) } {
        Ok(()) => 0,
        Err(_) => last_hr(),
    };
    drop(task);
    if com {
        unsafe { CoUninitialize() };
    }
    hr
}

/// The process and the file's duplicate, which `MiniDumpThreadProc` closes when it ends.
struct ThreadHandles {
    process: Owned,
    file: Owned,
}

unsafe impl Send for ThreadHandles {}

/// Where a dump thread reports: (job id, result).
pub type Post = Arc<dyn Fn(u32, i32) + Send + Sync>;

/// A sink that posts `WM_APP_DUMP` to the main window.
pub fn window_post(hwnd: HWND) -> Post {
    let h = hwnd.0 as usize;
    Arc::new(move |id, r| unsafe {
        let _ = PostMessageW(Some(HWND(h as *mut _)), WM_APP_DUMP, WPARAM(id as usize), LPARAM(r as isize));
    })
}

static NEXT_ID: AtomicU32 = AtomicU32::new(1);

// ---------------------------------------------------------------------------------------------
// Live kernel dumps

/// The live kernel dump options of the settings (`g_GlobalSettings`: +0x6F0 user pages, +0x6F1
/// hypervisor pages, +0x6F2 nonessential hypervisor pages, +0x704 abort under memory pressure;
/// defaults at 0x1400c90b1: abort on, the rest off). The Settings page sets them
/// (`FUN_1401dd360`..`FUN_1401dd480`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LkdOptions {
    pub user_pages: bool,
    pub hypervisor_pages: bool,
    pub nonessential_pages: bool,
    pub abort_if_memory_pressure: bool,
}

static LKD_OPTIONS: AtomicU8 = AtomicU8::new(8);

pub fn lkd_options() -> LkdOptions {
    let b = LKD_OPTIONS.load(Ordering::Relaxed);
    LkdOptions { user_pages: b & 1 != 0, hypervisor_pages: b & 2 != 0, nonessential_pages: b & 4 != 0, abort_if_memory_pressure: b & 8 != 0 }
}

/// Sets one option by its settings view model name; false for another name.
pub fn set_lkd_option(name: &str, on: bool) -> bool {
    let bit = match name {
        "LkdCaptureUserPages" => 1,
        "LkdCaptureHypervisorPages" => 2,
        "LkdIncludeNonEssentialPages" => 4,
        "LkdAbortIfMemoryInsufficient" => 8,
        _ => return false,
    };
    if on {
        LKD_OPTIONS.fetch_or(bit, Ordering::Relaxed);
    } else {
        LKD_OPTIONS.fetch_and(!bit, Ordering::Relaxed);
    }
    true
}

/// The live dump's bug check code and parameters (the settings defaults at 0x1400c90b1: 0x161
/// LIVE_SYSTEM_DUMP, parameter 1 "Taskmgr" as a little-endian u64; the command line can set
/// others, `GetLiveKernelMemoryDumpSettings` 0x14028a394), and the selective dump flags
/// (+0x6F8: 1, the threads' kernel stacks).
pub const BUGCHECK_CODE: u32 = 0x161;
pub const BUGCHECK_PARAM1: u64 = 0x0054_6173_6B6D_6772;
pub const SELECTIVE_FLAGS: u64 = 1;

/// `GetLKDEnableStateInRegistry` 0x1401532fc: CrashControl\FullLiveKernelReports
/// "FullLiveReportsMax" is 0. `_FixPopupMenu` 0x1400e40b0 and `WdcListView::OnMessage` then
/// grey the 30534 submenu.
pub fn live_reports_off() -> bool {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD};
    let mut v = 0u32;
    let mut size = 4u32;
    let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, w!(r"SYSTEM\CurrentControlSet\Control\CrashControl\FullLiveKernelReports"), w!("FullLiveReportsMax"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut size)) };
    r.0 == 0 && v == 0
}

/// `CheckLiveKernelDumpPrivileges` 0x140179740's outcome.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Privileges {
    Ok,
    /// The command fails with this HRESULT (`TmShowErrorMessage`).
    Error(i32),
    /// A "could not be performed" dialog with this string (37312 no debug privilege, 37317 too
    /// soon), then nothing (the function returns 5).
    Notice(u32),
}

/// `CheckLiveKernelDumpPrivileges`: an administrator (`IsUserAdministrator`), the debug
/// privilege (`AcquireDebugPrivilege`), elevated (`IsCurrentProcessElevated`), and two seconds
/// since the last request (`IsTimeIntervalValid` 0x14017cc3c).
pub fn check_privileges() -> Privileges {
    if !is_user_admin() {
        return Privileges::Error(E_ACCESSDENIED);
    }
    if !tm_data::collector::enable_debug_privilege() {
        return Privileges::Notice(37312);
    }
    if !tm_data::collector::is_elevated() {
        return Privileges::Error(E_ACCESSDENIED);
    }
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = unsafe { windows::Win32::System::SystemInformation::GetTickCount64() };
    let mut last = LAST.load(Ordering::Relaxed);
    let ok = interval_valid(&mut last, now);
    LAST.store(last, Ordering::Relaxed);
    if ok {
        Privileges::Ok
    } else {
        Privileges::Notice(37317)
    }
}

/// `IsTimeIntervalValid`: false when less than 2000 ms passed since the last valid request
/// (which keeps its time); a clock that went back counts as valid.
pub fn interval_valid(last: &mut u64, now: u64) -> bool {
    if *last < now && now - *last < 2000 {
        return false;
    }
    *last = now;
    true
}

/// `IsUserAdministrator`: the token is in BUILTIN\Administrators (inferred:
/// `CheckTokenMembership`).
fn is_user_admin() -> bool {
    use windows::Win32::Security::{AllocateAndInitializeSid, CheckTokenMembership, FreeSid, PSID, SECURITY_NT_AUTHORITY};
    unsafe {
        let mut sid = PSID::default();
        if AllocateAndInitializeSid(&SECURITY_NT_AUTHORITY, 2, 0x20, 0x220, 0, 0, 0, 0, 0, 0, &mut sid).is_err() {
            return false;
        }
        let mut member = windows::core::BOOL(0);
        let ok = CheckTokenMembership(None, sid, &mut member).is_ok() && member.as_bool();
        FreeSid(sid);
        ok
    }
}

/// `GenerateLiveKernelDumpFilePath` 0x14017afe8 (feature 46471475 off; on, the path comes
/// from the linked token's profile, `BuildLiveKernelDumpDirectoryPath` 0x140179340):
/// %LOCALAPPDATA%\Microsoft\Windows\TaskManager\LiveKernelDumps, created with
/// [`set_object_security`] when new, then "livedump.DMP" made unique.
pub fn live_dump_path() -> Result<String, i32> {
    use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, PathCchAppend, SHGetKnownFolderPath, KNOWN_FOLDER_FLAG};
    let mut buf = [0u16; 0x105];
    if let Ok(p) = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, KNOWN_FOLDER_FLAG(0), None) } {
        let r = unsafe {
            let r = PathCchAppend(&mut buf, PCWSTR(p.0)).and_then(|_| PathCchAppend(&mut buf, w!(r"\Microsoft\Windows\TaskManager"))).and_then(|_| PathCchAppend(&mut buf, w!(r"\LiveKernelDumps")));
            windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
            r
        };
        r.map_err(|e| e.code().0)?;
    }
    let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let dir = String::from_utf16_lossy(&buf[..n]);
    if unsafe { CreateDirectoryW(PCWSTR(buf.as_ptr()), None) }.is_err() {
        if unsafe { GetLastError() }.0 != 183 {
            return Err(last_hr());
        }
    } else {
        let h = unsafe { CreateFileW(PCWSTR(buf.as_ptr()), 0x60000, FILE_SHARE_NONE, None, OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, None) }.map_err(|_| last_hr())?;
        let h = Owned(h);
        // the original's check, `(int)(err | 0x10000000) < 0`, never fails on a Win32 error
        let err = set_object_security(h.0);
        if ((err | 0x1000_0000) as i32) < 0 {
            return Err((err | 0x1000_0000) as i32);
        }
    }
    path_unique(&dir, "livedump.DMP", false)
}

/// `SetObjectSecurity` 0x14017e2c0: a protected DACL (`SetSecurityInfo` with 0x80000004) of
/// BUILTIN\Administrators and SYSTEM, each SET_ACCESS 0x100D0000 without inheritance
/// (`SetEntriesInAclW`). Returns the Win32 error.
pub fn set_object_security(h: HANDLE) -> u32 {
    use windows::Win32::Security::Authorization::{SetEntriesInAclW, SetSecurityInfo, EXPLICIT_ACCESS_W, NO_MULTIPLE_TRUSTEE, SET_ACCESS, SE_FILE_OBJECT, TRUSTEE_IS_SID, TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W};
    use windows::Win32::Security::{AllocateAndInitializeSid, FreeSid, ACE_FLAGS, ACL, OBJECT_SECURITY_INFORMATION, PSID, SECURITY_NT_AUTHORITY};
    unsafe {
        let mut admins = PSID::default();
        let mut system = PSID::default();
        if AllocateAndInitializeSid(&SECURITY_NT_AUTHORITY, 2, 0x20, 0x220, 0, 0, 0, 0, 0, 0, &mut admins).is_err() {
            return GetLastError().0;
        }
        if AllocateAndInitializeSid(&SECURITY_NT_AUTHORITY, 1, 0x12, 0, 0, 0, 0, 0, 0, 0, &mut system).is_err() {
            let e = GetLastError().0;
            FreeSid(admins);
            return e;
        }
        let entry = |sid: PSID| EXPLICIT_ACCESS_W {
            grfAccessPermissions: 0x100D_0000,
            grfAccessMode: SET_ACCESS,
            grfInheritance: ACE_FLAGS(0),
            Trustee: TRUSTEE_W { pMultipleTrustee: std::ptr::null_mut(), MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE, TrusteeForm: TRUSTEE_IS_SID, TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP, ptstrName: PWSTR(sid.0 as *mut u16) },
        };
        let entries = [entry(admins), entry(system)];
        let mut acl: *mut ACL = std::ptr::null_mut();
        let mut err = SetEntriesInAclW(Some(&entries), None, &mut acl).0;
        if err == 0 {
            err = SetSecurityInfo(h, SE_FILE_OBJECT, OBJECT_SECURITY_INFORMATION(0x8000_0004), None, None, Some(acl), None).0;
            let _ = LocalFree(Some(HLOCAL(acl as *mut _)));
        }
        FreeSid(system);
        FreeSid(admins);
        err
    }
}

/// `CreateSecureFile` 0x14017a770: CREATE_NEW with GENERIC_WRITE | WRITE_DAC | DELETE |
/// FILE_READ_DATA and no sharing, then [`set_object_security`] (a negative result deletes it;
/// a Win32 error is positive and passes, copied).
pub(crate) fn create_secure_file(path: &str) -> Result<Owned, i32> {
    let h = unsafe { CreateFileW(&HSTRING::from(path), 0x4005_0001, FILE_SHARE_NONE, None, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, None) }.map_err(|_| last_hr())?;
    let h = Owned(h);
    let r = set_object_security(h.0) as i32;
    if r < 0 {
        delete_on_close(h.0);
        return Err(r);
    }
    Ok(h)
}

/// `AttemptToEnlistOutputFolderForStorageSenseCleanup` 0x14017916c: the dump folder joins the
/// "Temporary Files" disk cleanup handler's list (HKLM ...\VolumeCaches\Temporary Files
/// "Folder", '|'-separated, REG_EXPAND_SZ) unless it is there already.
pub fn enlist_storage_sense(folder: &str) -> Result<(), i32> {
    use windows::Win32::System::Registry::{RegCloseKey, RegGetValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, REG_EXPAND_SZ, REG_SAM_FLAGS, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ};
    unsafe {
        let mut key = HKEY::default();
        let r = RegOpenKeyExW(HKEY_LOCAL_MACHINE, w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\VolumeCaches\Temporary Files"), None, REG_SAM_FLAGS(0x2001F), &mut key);
        if r.0 != 0 {
            return Err(((r.0 & 0xFFFF) | 0x8007_0000) as i32);
        }
        let mut size = 0u32;
        let flags = RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND;
        let _ = RegGetValueW(key, PCWSTR::null(), w!("Folder"), flags, None, None, Some(&mut size));
        let mut buf = vec![0u16; (size as usize / 2).max(1)];
        let r = RegGetValueW(key, PCWSTR::null(), w!("Folder"), flags, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size));
        let out = if r.0 != 0 {
            Err(((r.0 & 0xFFFF) | 0x8007_0000) as i32)
        } else {
            let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            match folder_list_with(&String::from_utf16_lossy(&buf[..n]), folder) {
                None => Ok(()),
                Some(list) => {
                    let data: Vec<u8> = list.encode_utf16().chain([0]).flat_map(|c| c.to_le_bytes()).collect();
                    let r = RegSetValueExW(key, w!("Folder"), None, REG_EXPAND_SZ, Some(&data));
                    if r.0 == 0 {
                        Ok(())
                    } else {
                        Err(((r.0 & 0xFFFF) | 0x8007_0000) as i32)
                    }
                }
            }
        };
        let _ = RegCloseKey(key);
        out
    }
}

/// The list with `folder` appended ("|" + folder), or None when it has it already (a plain
/// substring search, as the original's `find`).
pub fn folder_list_with(list: &str, folder: &str) -> Option<String> {
    if list.contains(folder) {
        None
    } else {
        Some(format!("{list}|{folder}"))
    }
}

/// `SYSDBG_LIVEDUMP_CONTROL` version 2 (0x48 bytes), as `PopulateLiveDumpControl` 0x14017d864
/// fills it.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct LiveDumpControl {
    pub version: u32,
    pub bugcheck_code: u32,
    pub bugcheck_params: [u64; 4],
    pub dump_file: isize,
    pub cancel_event: isize,
    /// 4 user pages, 8 abort under memory pressure, 0x10 selective (kernel stacks).
    pub flags: u32,
    /// 1 hypervisor pages, 2 their nonessential pages as well.
    pub add_pages: u32,
    pub selective: *const SelectiveControl,
}

unsafe impl Send for LiveDumpControl {}

/// `SYSDBG_LIVEDUMP_SELECTIVE_CONTROL` (0x30 bytes).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SelectiveControl {
    pub version: u32,
    pub size: u32,
    pub flags: u64,
    pub reserved: [u64; 4],
}

const _: () = assert!(std::mem::size_of::<LiveDumpControl>() == 0x48);
const _: () = assert!(std::mem::size_of::<SelectiveControl>() == 0x30);

impl Default for LiveDumpControl {
    fn default() -> Self {
        LiveDumpControl { version: 0, bugcheck_code: 0, bugcheck_params: [0; 4], dump_file: 0, cancel_event: 0, flags: 0, add_pages: 0, selective: std::ptr::null() }
    }
}

/// `PopulateLiveDumpControl`: version 2, the bug check, the file and cancel event; flags 4 for
/// user pages and 8 to abort under memory pressure; kernel stacks point at a selective control
/// (version 1, size 0x30, [`SELECTIVE_FLAGS`]) with flag 0x10, otherwise hypervisor pages add
/// 1 and nonessential pages make it 3.
pub fn populate(file: HANDLE, cancel: HANDLE, kernel_stacks: bool, o: LkdOptions, selective: &mut SelectiveControl) -> LiveDumpControl {
    let mut c = LiveDumpControl { version: 2, bugcheck_code: BUGCHECK_CODE, bugcheck_params: [BUGCHECK_PARAM1, 0, 0, 0], dump_file: file.0 as isize, cancel_event: cancel.0 as isize, ..Default::default() };
    if o.user_pages {
        c.flags |= 4;
    }
    if o.abort_if_memory_pressure {
        c.flags |= 8;
    }
    if kernel_stacks {
        *selective = SelectiveControl { version: 1, size: 0x30, flags: SELECTIVE_FLAGS, reserved: [0; 4] };
        c.flags |= 0x10;
        c.selective = selective;
    } else if o.hypervisor_pages || o.nonessential_pages {
        c.add_pages |= 1;
        if o.nonessential_pages {
            c.add_pages |= 3;
        }
    }
    c
}

#[link(name = "ntdll", kind = "raw-dylib")]
extern "system" {
    fn NtSystemDebugControl(command: u32, input: *mut core::ffi::c_void, input_len: u32, output: *mut core::ffi::c_void, output_len: u32, return_len: *mut u32) -> i32;
}

/// SysDbgGetLiveKernelDump.
const SYSDBG_GET_LIVE_KERNEL_DUMP: u32 = 0x25;
pub const STATUS_UNSUCCESSFUL: i32 = 0xC000_0001u32 as i32;
pub const STATUS_CANCELLED: i32 = 0xC000_0120u32 as i32;
pub const STATUS_REQUEST_ABORTED: i32 = 0xC000_0240u32 as i32;

/// `HandleDumpFailure` 0x14017bac4 (the window's path): STATUS_CANCELLED is a dialog without
/// retry (37313, through `UpdateWithoutRetryDialogMessage`) and then cancels; memory pressure
/// (STATUS_REQUEST_ABORTED, 37314) and any other status (37315 + "0x%08X") offer Retry.
pub fn failure_dialog(status: i32) -> (Status, String) {
    match status {
        STATUS_CANCELLED => (Status::FailedNoRetry, tm_res::mui(37313).to_string()),
        STATUS_REQUEST_ABORTED => (Status::FailedRetry, tm_res::mui(37314).to_string()),
        s => (Status::FailedRetry, format!("{}0x{:08X}", tm_res::mui(37315), s as u32)),
    }
}

/// `CreateLiveKernelDump`'s attempts (`local_1f4`).
pub const LKD_ATTEMPTS: i32 = 5;

// ---------------------------------------------------------------------------------------------
// The command's steps

/// What the shell does for a [`Job`].
#[derive(Clone, Debug, PartialEq)]
pub enum Ui {
    /// Show the dialog with this status and message (the previous one has closed).
    Show(Status, String),
    /// Change the open dialog to this status and message (`LoadDumpMessage` while it shows).
    Update(Status, String),
    /// Close the open dialog (`ClosePendingLKDDialog`).
    Hide,
    /// `OpenFileLocation` 0x14017d408: the folder with the file selected.
    OpenLocation(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    /// The pending dialog.
    Pending,
    /// The pending dialog closed while the thread runs: wait for it.
    Waiting,
    /// `HandleDumpFailure`'s dialog.
    Failure,
    /// A dialog after which the command ends (37312, 37317, 37316).
    Notice,
    /// The success dialog.
    Result,
    Ended,
}

/// One Create memory dump file or live kernel dump command, from its pending dialog to its
/// last dialog.
pub struct Job {
    pub id: u32,
    pub kind: Kind,
    pub path: String,
    file: Option<Owned>,
    phase: Phase,
    /// The status of the dialog on screen, and whether it has opened.
    shown: Option<Status>,
    opened: bool,
    /// `ClosePendingLKDDialog` came before the dialog opened: close it when it does.
    hide_when_open: bool,
    action: i32,
    /// The dump thread is running.
    running: bool,
    /// Its result: the NTSTATUS (`ctrl+0x48`, STATUS_UNSUCCESSFUL until it ends) or the
    /// process dump's HRESULT.
    result: i32,
    attempts: i32,
    cancel: Option<Owned>,
    post: Post,
}

impl Job {
    fn new(kind: Kind, post: Post) -> Job {
        Job {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            kind,
            path: String::new(),
            file: None,
            phase: Phase::Pending,
            shown: None,
            opened: false,
            hide_when_open: false,
            action: action::NONE,
            running: false,
            result: STATUS_UNSUCCESSFUL,
            attempts: LKD_ATTEMPTS,
            cancel: None,
            post,
        }
    }

    pub fn ended(&self) -> bool {
        self.phase == Phase::Ended
    }

    /// The status of the dialog on screen.
    pub fn shown(&self) -> Option<Status> {
        self.shown
    }

    fn show(&mut self, status: Status, message: String) -> Vec<Ui> {
        // `ShowDialog` with kind 6 resets the action before `ShowAsync`
        self.action = action::NONE;
        self.shown = Some(status);
        self.opened = false;
        self.hide_when_open = false;
        vec![Ui::Show(status, message)]
    }

    /// `CreateMiniDump` 0x14017a2a4 up to its pending dialog: the process opened
    /// ([`open_for_dump`]), the file made in %TEMP% ([`crash_dump_path`], `CreateFileW` with
    /// GENERIC_WRITE | DELETE, no sharing, CREATE_ALWAYS), a duplicate of its handle and the
    /// process handle handed to the thread (`MiniDumpThreadProc`). An error ends the command.
    pub fn process(pid: u32, create_time: i64, packaged: bool, image_name: &str, post: Post) -> Result<(Job, Vec<Ui>), i32> {
        use windows::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS};
        let process = open_for_dump(pid, create_time)?;
        let path = crash_dump_path(image_name)?;
        let file = unsafe { CreateFileW(&HSTRING::from(path.as_str()), 0x4001_0000, FILE_SHARE_NONE, None, CREATE_ALWAYS, FILE_FLAGS_AND_ATTRIBUTES(0), None) }.map_err(|_| last_hr())?;
        let file = Owned(file);
        let mut dup = HANDLE::default();
        unsafe { DuplicateHandle(GetCurrentProcess(), file.0, GetCurrentProcess(), &mut dup, 0, false, DUPLICATE_SAME_ACCESS) }.map_err(|_| last_hr())?;
        let dup = Owned(dup);
        let mut job = Job::new(Kind::Process, post);
        job.path = path;
        job.file = Some(file);
        let (id, post) = (job.id, job.post.clone());
        let handles = ThreadHandles { process, file: dup };
        let started = std::thread::Builder::new().name("minidump".into()).spawn(move || {
            let h = handles;
            let hr = write_minidump(&h.process, pid, &h.file, packaged);
            drop(h);
            post(id, hr);
        });
        if started.is_err() {
            return Err(last_hr());
        }
        job.running = true;
        let ui = job.show(Status::PendingMiniDump, String::new());
        Ok((job, ui))
    }

    /// `CreateLiveKernelDump` 0x140179afc up to its first pending dialog: the checks of
    /// [`check_privileges`] (a notice dialog ends the command without an error), the path
    /// ([`live_dump_path`]), the file ([`create_secure_file`]), then the first attempt.
    pub fn live(kernel_stacks: bool, post: Post) -> Result<(Job, Vec<Ui>), i32> {
        let mut job = Job::new(if kernel_stacks { Kind::KernelStacks } else { Kind::Full }, post);
        match check_privileges() {
            Privileges::Ok => {}
            Privileges::Error(hr) => return Err(hr),
            Privileges::Notice(id) => {
                job.phase = Phase::Notice;
                let ui = job.show(Status::FailedNoRetry, tm_res::mui(id).to_string());
                return Ok((job, ui));
            }
        }
        job.path = live_dump_path()?;
        job.file = Some(create_secure_file(&job.path)?);
        match job.attempt() {
            Ok(ui) => Ok((job, ui)),
            Err(hr) => {
                job.finish();
                Err(hr)
            }
        }
    }

    /// One pass of `CreateLiveKernelDump`'s loop: a new cancel event (`CreateEvents`
    /// 0x140179a2c), the control ([`populate`]), then `GenerateLiveKernelDump` 0x14017ad7c:
    /// the folder enlisted for Storage Sense, `LiveKernelDumpThreadProc` 0x14017d230 started,
    /// the pending dialog.
    fn attempt(&mut self) -> Result<Vec<Ui>, i32> {
        let cancel = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(|_| last_hr())?;
        let cancel = Owned(cancel);
        let file = self.file.as_ref().map(|f| f.0).unwrap_or_default();
        let mut req = Box::new((LiveDumpControl::default(), SelectiveControl::default()));
        let (ctrl, sel) = &mut *req;
        *ctrl = populate(file, cancel.0, self.kind == Kind::KernelStacks, lkd_options(), sel);
        enlist_storage_sense(r"%LOCALAPPDATA%\Microsoft\Windows\TaskManager\LiveKernelDumps")?;
        let (id, post) = (self.id, self.post.clone());
        self.result = STATUS_UNSUCCESSFUL;
        let started = std::thread::Builder::new().name("livedump".into()).spawn(move || {
            let mut req = req;
            let st = unsafe { NtSystemDebugControl(SYSDBG_GET_LIVE_KERNEL_DUMP, &mut req.0 as *mut _ as *mut _, 0x48, std::ptr::null_mut(), 0, std::ptr::null_mut()) };
            post(id, st);
        });
        if started.is_err() {
            return Err(last_hr());
        }
        self.cancel = Some(cancel);
        self.running = true;
        self.phase = Phase::Pending;
        Ok(self.show(Status::PendingLkd, String::new()))
    }

    /// The dialog has opened (its focus in the original: `s_isDialogFocused`).
    pub fn opened(&mut self) -> Vec<Ui> {
        self.opened = true;
        if self.hide_when_open {
            self.hide_when_open = false;
            return vec![Ui::Hide];
        }
        Vec::new()
    }

    /// The dump thread ended with `result`.
    pub fn thread_done(&mut self, result: i32) -> Vec<Ui> {
        self.running = false;
        self.result = result;
        match self.kind {
            Kind::Process => {
                // feature 59437854 (off here): a failed dump changes the pending dialog to a
                // failure; off, a failed dump closes it like a finished one, and the success
                // dialog follows (copied)
                let feature = tm_sys::feature::configured_state(59437854) == tm_sys::feature::ConfiguredState::Enabled;
                if feature && result < 0 {
                    if self.phase == Phase::Pending && self.shown.is_some() {
                        self.shown = Some(Status::FailedNoRetry);
                        return vec![Ui::Update(Status::FailedNoRetry, format!("{}0x{:08X}", tm_res::mui(37315), result as u32))];
                    }
                    return Vec::new();
                }
                self.close_pending(0)
            }
            _ => {
                if self.phase == Phase::Waiting {
                    return self.after_pending();
                }
                // `LiveKernelDumpThreadProc`: not after a cancel
                if result == STATUS_CANCELLED {
                    return Vec::new();
                }
                self.close_pending(if result < 0 { 1 } else { 0 })
            }
        }
    }

    /// `ClosePendingLKDDialog` 0x1401e51a0: on the pending dialog, status 0 sets the action to
    /// open the folder; then the dialog closes (once it has opened; the original waits up to
    /// 4 s for its focus).
    fn close_pending(&mut self, status: i32) -> Vec<Ui> {
        if self.phase != Phase::Pending || self.shown.is_none() {
            return Vec::new();
        }
        if status == 0 {
            self.action = action::OPEN;
        }
        if self.opened {
            vec![Ui::Hide]
        } else {
            self.hide_when_open = true;
            Vec::new()
        }
    }

    /// The dialog closed with this ContentDialogResult (0 none, 1 primary, 2 secondary).
    pub fn closed(&mut self, result: i32) -> Vec<Ui> {
        let Some(status) = self.shown.take() else { return Vec::new() };
        if let Some(a) = user_action(status, result) {
            self.action = a;
        }
        match (self.kind, self.phase) {
            (Kind::Process, Phase::Pending) => {
                if self.action == action::CANCEL {
                    if let Some(f) = &self.file {
                        delete_on_close(f.0);
                    }
                    self.finish();
                    Vec::new()
                } else if self.action == action::OPEN {
                    // `CreateMiniDump` closes its handle before the success dialog (observed:
                    // the file opens while that dialog shows)
                    self.file = None;
                    self.phase = Phase::Result;
                    let path = self.path.clone();
                    self.show(Status::Succeeded, path)
                } else {
                    self.finish();
                    Vec::new()
                }
            }
            (_, Phase::Result) => {
                let open = self.action == action::OPEN;
                self.finish();
                if open {
                    vec![Ui::OpenLocation(self.path.clone())]
                } else {
                    Vec::new()
                }
            }
            (_, Phase::Notice) => {
                self.finish();
                Vec::new()
            }
            (_, Phase::Pending) => {
                if self.action == action::CANCEL {
                    if let Some(c) = &self.cancel {
                        unsafe {
                            let _ = SetEvent(c.0);
                        }
                    }
                }
                // The original reads the status at once after a close without Cancel (Esc),
                // while the kernel still writes, and offers Retry for "0xC0000001"; the clone
                // waits for the thread in both cases.
                if self.running {
                    self.phase = Phase::Waiting;
                    Vec::new()
                } else {
                    self.after_pending()
                }
            }
            (_, Phase::Failure) => {
                let retry = self.action == action::RETRY;
                if self.result == STATUS_CANCELLED {
                    // `HandleDumpFailure` returns ERROR_CANCELLED after this dialog
                    self.action = action::CANCEL;
                }
                if retry {
                    self.attempts -= 1;
                    if self.attempts > 0 {
                        return match self.attempt() {
                            Ok(ui) => ui,
                            Err(hr) => {
                                log!("live kernel dump attempt failed: {hr:#x}");
                                self.finalize()
                            }
                        };
                    }
                }
                self.finalize()
            }
            _ => Vec::new(),
        }
    }

    /// After the pending dialog of a live dump: `HandleDumpFailure` for a failure, otherwise
    /// the finalizer.
    fn after_pending(&mut self) -> Vec<Ui> {
        self.cancel = None;
        if self.result < 0 {
            let (status, message) = failure_dialog(self.result);
            self.phase = Phase::Failure;
            return self.show(status, message);
        }
        self.finalize()
    }

    /// `FUN_140178964`, the live dump's finalizer: a failure deletes the file, after 37316 when
    /// the attempts ran out; success shows the file.
    fn finalize(&mut self) -> Vec<Ui> {
        if self.result < 0 {
            if let Some(f) = &self.file {
                delete_on_close(f.0);
            }
            if self.attempts == 0 {
                self.file = None;
                self.phase = Phase::Notice;
                return self.show(Status::FailedNoRetry, tm_res::mui(37316).to_string());
            }
            self.finish();
            return Vec::new();
        }
        self.phase = Phase::Result;
        let path = self.path.clone();
        self.show(Status::Succeeded, path)
    }

    fn finish(&mut self) {
        self.phase = Phase::Ended;
        self.file = None;
        self.cancel = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn dialog_looks() {
        let ok = look(Kind::Process, Status::Succeeded, r"C:\x\PING.DMP");
        assert_eq!(ok.title, "Collecting process memory dump");
        assert_eq!(ok.description, "The file has been successfully created.\r\n\r\nThe file is located at \"C:\\x\\PING.DMP\"");
        assert_eq!((ok.primary.as_deref(), ok.secondary.as_str()), (Some("OK"), "Open file location"));
        assert!(!ok.progress && ok.copy_path);
        let p = look(Kind::Process, Status::PendingMiniDump, "");
        assert_eq!(p.description, "Please wait while the process is written to the file.");
        assert_eq!((p.primary, p.secondary.as_str(), p.progress, p.copy_path), (None, "Cancel", true, false));
        let k = look(Kind::KernelStacks, Status::PendingLkd, "");
        assert_eq!(k.title, "Collecting kernel memory dump");
        assert_eq!(k.description, "Please wait while the live kernel dump is written to the file.");
        let (st, msg) = failure_dialog(0xC000_0001u32 as i32);
        let f = look(Kind::Full, st, &msg);
        assert_eq!(f.description, "The live memory dump was unsuccessful.\r\n\r\n Memory dump error code: NTSTATUS 0xC0000001");
        assert_eq!((f.primary.as_deref(), f.secondary.as_str(), f.progress, f.copy_path), (Some("OK"), "Retry", true, false));
        let (st, msg) = failure_dialog(STATUS_CANCELLED);
        assert_eq!(st, Status::FailedNoRetry);
        let c = look(Kind::Full, st, &msg);
        assert_eq!(c.description, "The live memory dump could not be performed.\r\n\r\n The memory dump timed out or was manually cancelled by the user.");
        assert_eq!((c.primary, c.secondary.as_str()), (None, "OK"));
        assert_eq!(failure_dialog(STATUS_REQUEST_ABORTED).0, Status::FailedRetry);
        // an empty message gives an empty text
        assert_eq!(look(Kind::Full, Status::FailedNoRetry, "").description, "");
    }

    #[test]
    fn actions() {
        assert_eq!(user_action(Status::Succeeded, 2), Some(action::OPEN));
        assert_eq!(user_action(Status::Succeeded, 1), None);
        assert_eq!(user_action(Status::FailedRetry, 2), Some(action::RETRY));
        assert_eq!(user_action(Status::FailedNoRetry, 2), None);
        assert_eq!(user_action(Status::PendingLkd, 2), Some(action::CANCEL));
        assert_eq!(user_action(Status::PendingMiniDump, 0), None);
    }

    #[test]
    fn debugger_lines() {
        assert_eq!(debugger_command(r"C:\dbg\windbg.exe", 1234), r"C:\dbg\windbg.exe -p 1234");
        assert_eq!(manual_parse(r#""C:\Program Files\x\d.exe" -p %ld -e %ld"#).as_deref(), Some(r"C:\Program Files\x\d.exe"));
        assert_eq!(manual_parse(r"C:\x\d.exe -p %ld").as_deref(), Some(r"C:\x\d.exe"));
        assert_eq!(crude_cmdline_application(r#""%SystemRoot%\System32\vsjitdebugger.exe" -p %ld -e %ld"#).unwrap().to_lowercase(), r"c:\windows\system32\vsjitdebugger.exe");
    }

    #[test]
    fn intervals() {
        let mut last = 0;
        assert!(interval_valid(&mut last, 10_000));
        assert!(!interval_valid(&mut last, 11_999));
        assert_eq!(last, 10_000);
        assert!(interval_valid(&mut last, 12_000));
        assert!(interval_valid(&mut last, 5));
    }

    #[test]
    fn storage_sense_list() {
        let list = r"%TEMP%|%WINDIR%\Temp";
        let dir = r"%LOCALAPPDATA%\Microsoft\Windows\TaskManager\LiveKernelDumps";
        assert_eq!(folder_list_with(list, dir).as_deref(), Some(r"%TEMP%|%WINDIR%\Temp|%LOCALAPPDATA%\Microsoft\Windows\TaskManager\LiveKernelDumps"));
        assert_eq!(folder_list_with(&format!("{list}|{dir}|x"), dir), None);
    }

    #[test]
    fn control_layout() {
        let mut sel = SelectiveControl::default();
        let o = LkdOptions { user_pages: true, hypervisor_pages: true, nonessential_pages: false, abort_if_memory_pressure: true };
        let c = populate(HANDLE(0x40 as *mut _), HANDLE(0x44 as *mut _), false, o, &mut sel);
        let bytes: [u8; 0x48] = unsafe { std::mem::transmute(c) };
        assert_eq!(u32::from_le_bytes(bytes[0..4].try_into().unwrap()), 2);
        assert_eq!(u32::from_le_bytes(bytes[4..8].try_into().unwrap()), 0x161);
        assert_eq!(&bytes[8..16], b"rgmksaT\0");
        assert_eq!(u64::from_le_bytes(bytes[0x28..0x30].try_into().unwrap()), 0x40);
        assert_eq!(u64::from_le_bytes(bytes[0x30..0x38].try_into().unwrap()), 0x44);
        assert_eq!(u32::from_le_bytes(bytes[0x38..0x3C].try_into().unwrap()), 0xC);
        assert_eq!(u32::from_le_bytes(bytes[0x3C..0x40].try_into().unwrap()), 1);
        assert_eq!(u64::from_le_bytes(bytes[0x40..0x48].try_into().unwrap()), 0);
        let o2 = LkdOptions { nonessential_pages: true, ..Default::default() };
        assert_eq!(populate(HANDLE::default(), HANDLE::default(), false, o2, &mut sel).add_pages, 3);
        let k = populate(HANDLE::default(), HANDLE::default(), true, o, &mut sel);
        assert_eq!((k.flags, k.add_pages), (0x1C, 0));
        assert_eq!(k.selective, &sel as *const _);
        assert_eq!((sel.version, sel.size, sel.flags), (1, 0x30, 1));
    }

    #[test]
    fn options() {
        assert_eq!(lkd_options(), LkdOptions { abort_if_memory_pressure: true, ..Default::default() });
        assert!(!set_lkd_option("Other", true));
    }

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("tm-dump-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn unique_names() {
        let d = scratch_dir("names");
        let dir = d.to_str().unwrap();
        let a = dump_path_in(dir, "PING.EXE").unwrap();
        assert_eq!(a, format!(r"{dir}\PING.DMP"));
        std::fs::write(&a, b"x").unwrap();
        let b = dump_path_in(dir, "PING.EXE").unwrap();
        assert_eq!(b, format!(r"{dir}\PING (2).DMP"));
        std::fs::write(&b, b"x").unwrap();
        assert_eq!(dump_path_in(dir, "PING.EXE").unwrap(), format!(r"{dir}\PING (3).DMP"));
        assert_eq!(dump_path_in(dir, "noext").unwrap(), format!(r"{dir}\noext.DMP"));
        assert_eq!(path_unique(dir, "livedump.DMP", false).unwrap(), format!(r"{dir}\livedump.DMP"));
        let _ = std::fs::remove_dir_all(&d);
    }

    fn create_time(child: &std::process::Child) -> i64 {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::GetProcessTimes;
        let (mut c, mut x, mut k, mut u) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
        unsafe { GetProcessTimes(HANDLE(child.as_raw_handle()), &mut c, &mut x, &mut k, &mut u) }.unwrap();
        ((c.dwHighDateTime as u64) << 32 | c.dwLowDateTime as u64) as i64
    }

    fn spawn_ping() -> std::process::Child {
        use std::os::windows::process::CommandExt;
        std::process::Command::new("ping").args(["-n", "60", "127.0.0.1"]).creation_flags(0x0800_0000).stdout(std::process::Stdio::null()).spawn().unwrap()
    }

    /// A process dump of a ping, driven like the shell: pending dialog, the thread's end
    /// closes it, the success dialog shows the file; Cancel instead deletes the file.
    #[test]
    fn process_dump() {
        let mut child = spawn_ping();
        let ct = create_time(&child);
        let (tx, rx) = mpsc::channel::<(u32, i32)>();
        let tx = std::sync::Mutex::new(tx);
        let post: Post = Arc::new(move |id, r| {
            let _ = tx.lock().unwrap().send((id, r));
        });
        let (mut job, ui) = Job::process(child.id(), ct, false, "PING.EXE", post.clone()).unwrap();
        assert_eq!(ui, vec![Ui::Show(Status::PendingMiniDump, String::new())]);
        assert!(job.path.ends_with(".DMP") && job.path.contains("PING"), "{}", job.path);
        assert!(job.opened().is_empty());
        let (id, hr) = rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
        assert_eq!((id, hr), (job.id, 0));
        assert_eq!(job.thread_done(hr), vec![Ui::Hide]);
        let path = job.path.clone();
        assert_eq!(job.closed(0), vec![Ui::Show(Status::Succeeded, path.clone())]);
        // a minidump with the original's flags, closed before the success dialog
        let data = std::fs::read(&path).unwrap();
        assert_eq!(&data[0..4], b"MDMP");
        let flags = u64::from_le_bytes(data[24..32].try_into().unwrap());
        assert_eq!(flags & 0x42_1826, 0x42_1826);
        assert!(data.len() > 1_000_000);
        assert_eq!(job.closed(2), vec![Ui::OpenLocation(path.clone())]);
        assert!(job.ended());
        std::fs::remove_file(&path).unwrap();

        // Cancel on the pending dialog: the file goes once the thread lets go of it
        let (mut job, _) = Job::process(child.id(), ct, false, "PING.EXE", post).unwrap();
        let path = job.path.clone();
        job.opened();
        assert!(job.closed(2).is_empty());
        assert!(job.ended());
        let (_, hr) = rx.recv_timeout(std::time::Duration::from_secs(60)).unwrap();
        assert!(job.thread_done(hr).is_empty());
        drop(job);
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(!std::path::Path::new(&path).exists());
        // a reused PID (another create time) is E_FAIL before any file is made
        let before = std::fs::read_dir(std::env::temp_dir()).unwrap().count();
        assert_eq!(Job::process(child.id(), ct + 1, false, "PING.EXE", Arc::new(|_, _| {})).err(), Some(E_FAIL));
        assert_eq!(std::fs::read_dir(std::env::temp_dir()).unwrap().count(), before);
        let _ = child.kill();
        let _ = child.wait();
    }

    /// The thread finishing before the dialog opens: it closes when it opens.
    #[test]
    fn early_finish() {
        let mut job = Job::new(Kind::Process, Arc::new(|_, _| {}));
        job.path = r"C:\x\a.DMP".into();
        job.show(Status::PendingMiniDump, String::new());
        job.running = true;
        assert!(job.thread_done(0).is_empty());
        assert_eq!(job.opened(), vec![Ui::Hide]);
        assert_eq!(job.closed(0), vec![Ui::Show(Status::Succeeded, r"C:\x\a.DMP".into())]);
        // Esc on the pending dialog (no action): the command ends without a dialog
        let mut job = Job::new(Kind::Process, Arc::new(|_, _| {}));
        job.show(Status::PendingMiniDump, String::new());
        job.opened();
        assert!(job.closed(0).is_empty());
        assert!(job.ended());
    }

    /// The live dump's steps after the thread, without a dump: failures offer Retry five times,
    /// then 37316; Cancel waits for the thread and shows 37313.
    #[test]
    fn live_steps() {
        let mut job = Job::new(Kind::Full, Arc::new(|_, _| {}));
        job.path = r"C:\x\livedump.DMP".into();
        job.show(Status::PendingLkd, String::new());
        job.running = true;
        job.opened();
        assert_eq!(job.thread_done(STATUS_REQUEST_ABORTED), vec![Ui::Hide]);
        assert_eq!(job.closed(0), vec![Ui::Show(Status::FailedRetry, tm_res::mui(37314).to_string())]);
        // OK ends without another dialog
        assert!(job.closed(1).is_empty());
        assert!(job.ended());

        let mut job = Job::new(Kind::Full, Arc::new(|_, _| {}));
        job.show(Status::PendingLkd, String::new());
        job.running = true;
        job.opened();
        // Cancel: the event is set, the thread reports STATUS_CANCELLED
        assert!(job.closed(2).is_empty());
        assert_eq!(job.thread_done(STATUS_CANCELLED), vec![Ui::Show(Status::FailedNoRetry, tm_res::mui(37313).to_string())]);
        assert!(job.closed(2).is_empty());
        assert!(job.ended());

        // success: the file
        let mut job = Job::new(Kind::KernelStacks, Arc::new(|_, _| {}));
        job.path = r"C:\x\livedump.DMP".into();
        job.show(Status::PendingLkd, String::new());
        job.running = true;
        job.opened();
        assert_eq!(job.thread_done(0), vec![Ui::Hide]);
        assert_eq!(job.closed(0), vec![Ui::Show(Status::Succeeded, r"C:\x\livedump.DMP".into())]);
        assert!(job.closed(1).is_empty());

        // the last attempt's failure: 37316
        let mut job = Job::new(Kind::Full, Arc::new(|_, _| {}));
        job.attempts = 1;
        job.phase = Phase::Failure;
        job.result = STATUS_UNSUCCESSFUL;
        job.show(Status::FailedRetry, String::new());
        assert_eq!(job.closed(2), vec![Ui::Show(Status::FailedNoRetry, tm_res::mui(37316).to_string())]);
        assert!(job.closed(2).is_empty());
        assert!(job.ended());
    }
}
