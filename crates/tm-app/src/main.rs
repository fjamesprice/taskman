//! taskman.exe: command line (taskmgr-exe.md section 7), single instance, then the shell.
#![windows_subsystem = "windows"]

mod args;

use std::path::PathBuf;
use tm_shell::{PageId, WM_TM_ACTIVATE};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The clone's own instance mutex. The original uses `Local\TM.750ce7b0-...`; a different
/// GUID keeps the two from activating each other.
const MUTEX: &str = r"Local\Taskman.5b1e7c2a-93d4-4f0e-b8a6-2c71d9e04f53";

fn main() {
    let exe = std::env::current_exe().unwrap_or_default();
    // The GPU view's DirectX versions, asked of a child process (tm_data::gpuinfo).
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().map(String::as_str) == Some("--dx-versions") {
        std::process::exit(tm_data::gpuinfo::dx_versions_main(&raw[1..]));
    }
    tm_data::gpuinfo::set_dx_probe_exe(exe.clone());
    let a = match args::parse(std::env::args().skip(1)) {
        Ok(a) => a,
        Err(msg) => {
            unsafe {
                MessageBoxW(None, &HSTRING::from(msg), &HSTRING::from(tm_res::mui(32420)), MB_OK | MB_ICONERROR);
            }
            std::process::exit(1);
        }
    };
    // Run as administrator: the old instance exits right after launching this one; wait for
    // it so the single-instance check below doesn't hand the activation back to it.
    if let Some(pid) = a.relaunch_from {
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                let _ = WaitForSingleObject(h, 10_000);
                let _ = CloseHandle(h);
            }
        }
    }

    let Some(_mutex) = single_instance(a.start_page) else {
        std::process::exit(0);
    };
    // After the single-instance check, so a second launch doesn't truncate the running
    // instance's log.
    tm_shell::log::init(&a.log.clone().unwrap_or_else(|| exe.with_file_name("taskman.log")));
    tm_shell::log!("taskman {} args {:?}", env!("CARGO_PKG_VERSION"), std::env::args().skip(1).collect::<Vec<_>>());

    let settings_path = a.settings.clone().or_else(tm_settings::Settings::clone_path).unwrap_or_else(|| PathBuf::from("settings.json"));
    let cfg = tm_shell::Config {
        settings_path,
        start_page: a.start_page,
        always_on_top: a.always_on_top,
        exit_after: a.exit_after,
        self_pid: std::process::id(),
        show_cmd: SW_SHOWDEFAULT,
    };
    let code = match tm_shell::run(cfg) {
        Ok(c) => c,
        Err(e) => {
            tm_shell::log!("FAILED: {e:?} (0x{:08X}) {}", e.code().0, e.message());
            tm_shell::log::flush();
            if !tm_shell::shell::WINDOW_SHOWN.load(std::sync::atomic::Ordering::Relaxed) {
                startup_failed(&e);
            }
            1
        }
    };
    tm_shell::log!("exit {code}");
    tm_shell::log::flush();
    // Skip XAML teardown ordering issues at process exit.
    std::process::exit(code);
}

/// The shell failed before its window appeared; without this the process would just exit.
fn startup_failed(e: &windows::core::Error) {
    let text = if e.code() == tm_shell::mdd::E_WINUI_MISSING {
        concat!(
            "Task Manager needs the Microsoft.UI.Xaml 2.8 framework package (WinUI 2.8, x64), ",
            "which is not installed for this user.\n\n",
            "Install it from PowerShell or Command Prompt with:\n\n",
            "winget install --id Microsoft.UI.Xaml.2.8 --exact\n\n",
            "or download Microsoft.UI.Xaml.2.8.x64.appx from ",
            "https://github.com/microsoft/microsoft-ui-xaml/releases and open it.\n\n",
            "Task Manager runs on Windows 10 version 22H2 or Windows 11."
        )
        .to_string()
    } else {
        format!(
            "Task Manager could not start: {} (0x{:08X}).\n\nIt runs on Windows 10 version 22H2 or \
             Windows 11. Details are in taskman.log next to the exe.",
            e.message(),
            e.code().0
        )
    };
    unsafe {
        MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(tm_res::mui(32420)), MB_OK | MB_ICONERROR);
    }
}

/// `SingleInstance::CheckForOtherInstance`: if the mutex already exists, activate the running
/// window with 0x4D3 (wParam = page to show) and exit when it answers 0x4D3.
fn single_instance(page: Option<PageId>) -> Option<HANDLE> {
    unsafe {
        let m = CreateMutexW(None, false, &HSTRING::from(MUTEX)).ok()?;
        if GetLastError() != ERROR_ALREADY_EXISTS {
            return Some(m);
        }
        let other = FindWindowW(tm_shell::window::CLASS_NAME, None).ok();
        if let Some(h) = other {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let _ = AllowSetForegroundWindow(pid);
            let wp = page.map(|p| p.activation_id()).unwrap_or(usize::MAX);
            let mut res = 0usize;
            let r = SendMessageTimeoutW(h, WM_TM_ACTIVATE, WPARAM(wp), LPARAM(0), SMTO_ABORTIFHUNG, 10_000, Some(&mut res));
            if r.0 != 0 && res == WM_TM_ACTIVATE as usize {
                return None;
            }
        }
        // No answer: run anyway (the other instance is starting up or hung).
        let _ = w!("");
        Some(m)
    }
}
