//! Phase 0 spikes 4 and 5: XAML Islands + WinUI 2 NavigationView from Rust, and a
//! Direct2D-drawn grid inside the XAML tree. See ../README.md.
#![windows_subsystem = "windows"]

mod bindings;
mod grid;
mod xamlapp;

use bindings::Microsoft::UI::Xaml::Controls::{
    NavigationView, NavigationViewSelectionChangedEventArgs, XamlControlsResources,
};
use bindings::Windows::UI::Xaml::Controls::Primitives::{ButtonBase, FlyoutBase};
use bindings::Windows::UI::Xaml::Controls::{ContentDialog, TextBlock};
use bindings::Windows::UI::Xaml::Hosting::{DesktopWindowXamlSource, WindowsXamlManager};
use bindings::Windows::UI::Xaml::Markup::XamlReader;
use bindings::Windows::UI::Xaml::Media::CompositionTarget;
use bindings::Windows::UI::Xaml::{
    FrameworkElement, ResourceDictionary, RoutedEventHandler, UIElement, Visibility,
};
use bindings::Windows::Win32::System::WinRT::Xaml::{
    IDesktopWindowXamlSourceNative, IDesktopWindowXamlSourceNative2,
};
use std::cell::RefCell;
use std::io::Write;
use std::sync::Mutex;
use windows::core::{w, Interface, Result, HSTRING, PCWSTR, PWSTR};
use windows::Foundation::{EventHandler, PropertyValue, TypedEventHandler};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFullName;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_SINGLETHREADED};
use windows::Win32::UI::HiDpi::GetDpiForSystem;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::IInspectable;

static LOG: Mutex<Option<std::fs::File>> = Mutex::new(None);

#[macro_export]
macro_rules! log {
    ($($t:tt)*) => { $crate::log_line(&format!($($t)*)) };
}

pub fn log_line(s: &str) {
    let t = qpc_ms();
    let line = format!("[{t:10.1} ms] {s}\n");
    if let Ok(mut g) = LOG.lock() {
        if let Some(f) = g.as_mut() {
            let _ = f.write_all(line.as_bytes());
            let _ = f.flush();
        }
    }
    eprint!("{line}");
}

fn qpc_ms() -> f64 {
    static mut FREQ: i64 = 0;
    static mut START: i64 = 0;
    unsafe {
        let mut now = 0i64;
        let _ = QueryPerformanceCounter(&mut now);
        if FREQ == 0 {
            let _ = QueryPerformanceFrequency(&raw mut FREQ);
            START = now;
        }
        (now - START) as f64 * 1000.0 / FREQ as f64
    }
}

#[derive(Default, Clone)]
struct Args {
    page: String,          // "grid" (default) or "text"
    exit_after: Option<f64>, // seconds
    flyout_at: Option<f64>,
    dialog_at: Option<f64>,
    topmost: bool,
    maximized: bool,
    frames: usize, // frames per measurement window
    log_lookups: bool,
}

fn parse_args() -> Args {
    let mut a = Args { page: "grid".into(), frames: 600, ..Default::default() };
    let v: Vec<String> = std::env::args().skip(1).collect();
    let mut i = 0;
    while i < v.len() {
        let next = |i: usize| v.get(i + 1).cloned().unwrap_or_default();
        match v[i].as_str() {
            "--page" => { a.page = next(i); i += 1; }
            "--exit-after" => { a.exit_after = next(i).parse().ok(); i += 1; }
            "--flyout-at" => { a.flyout_at = next(i).parse().ok(); i += 1; }
            "--dialog-at" => { a.dialog_at = next(i).parse().ok(); i += 1; }
            "--frames" => { a.frames = next(i).parse().unwrap_or(600); i += 1; }
            "--topmost" => a.topmost = true,
            "--maximized" => a.maximized = true,
            "--log-lookups" => a.log_lookups = true,
            _ => {}
        }
        i += 1;
    }
    a
}

struct State {
    args: Args,
    hwnd: HWND,
    xaml_hwnd: HWND,
    source: DesktopWindowXamlSource,
    native2: IDesktopWindowXamlSourceNative2,
    root: FrameworkElement,
    status: TextBlock,
    grid_host: FrameworkElement,
    text_page: UIElement,
    page_text: TextBlock,
    grid: Option<grid::DGrid>,
    grid_visible: bool,
    start_ms: f64,
    last_ms: f64,
    frame: u64,
    intervals: Vec<f64>,
    draw_times: Vec<f64>,
    window_no: u32,
    flyout_done: bool,
    dialog_done: bool,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.borrow_mut().as_mut().map(f))
}

fn package_full_name() -> String {
    unsafe {
        let mut len = 0u32;
        let _ = GetCurrentPackageFullName(&mut len, None);
        if len == 0 {
            return "<none: process has no package identity>".into();
        }
        let mut buf = vec![0u16; len as usize];
        let r = GetCurrentPackageFullName(&mut len, Some(PWSTR(buf.as_mut_ptr())));
        if r != ERROR_SUCCESS {
            return format!("<GetCurrentPackageFullName failed: {r:?}>");
        }
        String::from_utf16_lossy(&buf[..len as usize - 1])
    }
}

/// For a process without package identity: add the WinUI 2.8 framework package to the
/// process package graph with the Windows 11 Dynamic Dependencies API (kernelbase).
fn add_winui_dynamic_dependency() -> Result<()> {
    use windows::Win32::Storage::Packaging::Appx::*;
    unsafe {
        let min = PACKAGE_VERSION {
            Anonymous: PACKAGE_VERSION_0 { Version: (8u64 << 48) | (2501u64 << 32) | (31001u64 << 16) },
        };
        let id = TryCreatePackageDependency(
            windows::Win32::Security::PSID::default(),
            w!("Microsoft.UI.Xaml.2.8_8wekyb3d8bbwe"),
            min,
            PackageDependencyProcessorArchitectures_X64,
            PackageDependencyLifetimeKind_Process,
            PCWSTR::null(),
            CreatePackageDependencyOptions_None,
        )?;
        log!("TryCreatePackageDependency -> {}", id.to_string().unwrap_or_default());
        let mut ctx = PACKAGEDEPENDENCY_CONTEXT::default();
        let mut full = PWSTR::null();
        AddPackageDependency(PCWSTR(id.0), 0, AddPackageDependencyOptions_None, &mut ctx, Some(&mut full))?;
        log!("AddPackageDependency -> {}", full.to_string().unwrap_or_default());

        // System XAML resolves ms-appx://Microsoft.UI.Xaml.2.8/... through MRT, which for an
        // unpackaged process only reads <exe dir>\resources.pri. WinUI 2's theme XAML is embedded
        // in the framework's resources.pri, so place a copy of it next to the exe.
        let mut len = 0u32;
        let _ = GetPackagePathByFullName(PCWSTR(full.0), &mut len, None);
        let mut buf = vec![0u16; len as usize];
        if GetPackagePathByFullName(PCWSTR(full.0), &mut len, Some(PWSTR(buf.as_mut_ptr()))) == ERROR_SUCCESS {
            let dir = String::from_utf16_lossy(&buf[..len as usize - 1]);
            let src = std::path::Path::new(&dir).join("resources.pri");
            let dst = std::env::current_exe().unwrap().with_file_name("resources.pri");
            let same = match (std::fs::metadata(&src), std::fs::metadata(&dst)) {
                (Ok(a), Ok(b)) => a.len() == b.len(),
                _ => false,
            };
            if !same {
                let r = std::fs::copy(&src, &dst);
                log!("copied {} -> {}: {:?}", src.display(), dst.display(), r.map(|n| n));
            } else {
                log!("resources.pri next to exe matches {}", src.display());
            }
        }
    }
    Ok(())
}

fn find<T: Interface>(root: &FrameworkElement, name: &str) -> Result<T> {
    let obj = root.FindName(&HSTRING::from(name))?;
    obj.cast::<T>()
}

fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx]
}

fn report_window(st: &mut State) {
    let mut iv = st.intervals.clone();
    let mut dr = st.draw_times.clone();
    iv.sort_by(|a, b| a.partial_cmp(b).unwrap());
    dr.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let avg = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    let over = |v: &[f64], t: f64| v.iter().filter(|x| **x > t).count();
    st.window_no += 1;
    log!(
        "FRAMES window {} n={} | interval ms: avg {:.2} p50 {:.2} p95 {:.2} p99 {:.2} max {:.2} (>{:.1}ms: {}, >25ms: {}) => {:.1} fps | draw ms: avg {:.3} p50 {:.3} p99 {:.3} max {:.3} | dialog/flyout open: {} | foreground: {}",
        st.window_no,
        iv.len(),
        avg(&iv),
        percentile(&iv, 0.50),
        percentile(&iv, 0.95),
        percentile(&iv, 0.99),
        iv.last().copied().unwrap_or(0.0),
        16.7 * 1.5,
        over(&iv, 16.7 * 1.5),
        over(&iv, 25.0),
        1000.0 / avg(&iv),
        avg(&dr),
        percentile(&dr, 0.50),
        percentile(&dr, 0.99),
        dr.last().copied().unwrap_or(0.0),
        st.flyout_done || st.dialog_done,
        unsafe { GetForegroundWindow() == st.hwnd },
    );
    st.intervals.clear();
    st.draw_times.clear();
}

fn on_rendering() {
    with_state(|st| {
        let now = qpc_ms();
        let dt = if st.last_ms == 0.0 { 0.0 } else { now - st.last_ms };
        st.last_ms = now;
        let elapsed = (now - st.start_ms) / 1000.0;

        if st.grid_visible {
            if st.grid.is_none() {
                match grid::DGrid::new(st.grid_host.clone()) {
                    Ok(g) => st.grid = Some(g),
                    Err(e) => {
                        log!("DGrid::new failed: {e:?}");
                        st.grid_visible = false;
                        return;
                    }
                }
            }
            let t0 = qpc_ms();
            if let Err(e) = st.grid.as_mut().unwrap().frame(dt / 1000.0, st.frame) {
                log!("grid frame failed: {e:?}");
            }
            let t1 = qpc_ms();
            st.frame += 1;
            // Skip the first 60 frames (startup, surface creation).
            if st.frame > 60 && dt > 0.0 {
                st.intervals.push(dt);
                st.draw_times.push(t1 - t0);
                if st.intervals.len() >= st.args.frames {
                    report_window(st);
                }
            }
        }

        if let Some(at) = st.args.flyout_at {
            if !st.flyout_done && elapsed >= at {
                st.flyout_done = true;
                let r = (|| -> Result<()> {
                    let fly: FlyoutBase = find(&st.root, "TestFlyout")?;
                    let btn: FrameworkElement = find(&st.root, "FlyoutButton")?;
                    fly.ShowAt(&btn)?;
                    Ok(())
                })();
                log!("flyout shown at {elapsed:.1}s: {r:?}");
            }
        }
        if let Some(at) = st.args.dialog_at {
            if !st.dialog_done && elapsed >= at {
                st.dialog_done = true;
                let r = show_dialog(st);
                log!("ContentDialog shown at {elapsed:.1}s: {r:?}");
            }
        }
        if let Some(at) = st.args.exit_after {
            if elapsed >= at {
                st.args.exit_after = None;
                if !st.intervals.is_empty() {
                    report_window(st);
                }
                log!("exit-after reached, closing window");
                unsafe { let _ = PostMessageW(Some(st.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)); }
            }
        }
    });
}

fn show_dialog(st: &State) -> Result<()> {
    let dlg = ContentDialog::new()?;
    dlg.SetTitle(&PropertyValue::CreateString(&HSTRING::from("ContentDialog over the D2D grid"))?)?;
    dlg.SetContent(&PropertyValue::CreateString(&HSTRING::from(
        "This dialog's smoke layer and panel must cover the Direct2D surface.",
    ))?)?;
    dlg.SetPrimaryButtonText(&HSTRING::from("OK"))?;
    dlg.SetCloseButtonText(&HSTRING::from("Cancel"))?;
    dlg.SetXamlRoot(&st.root.XamlRoot()?)?;
    let _op = dlg.ShowAsync()?;
    Ok(())
}

fn on_selection(args: &NavigationViewSelectionChangedEventArgs) -> Result<()> {
    let (name, label) = if args.IsSettingsSelected()? {
        ("Settings".to_string(), "Settings".to_string())
    } else {
        let item = args.SelectedItem()?;
        let fe: FrameworkElement = item.cast()?;
        let name = fe.Name()?.to_string();
        let cc: bindings::Windows::UI::Xaml::Controls::ContentControl = item.cast()?;
        let label = cc
            .Content()
            .ok()
            .and_then(|c| c.cast::<windows::Foundation::IPropertyValue>().ok())
            .and_then(|p| p.GetString().ok())
            .map(|h| h.to_string())
            .unwrap_or_else(|| name.clone());
        (name, label)
    };
    log!("SelectionChanged -> {name} ({label})");
    with_state(|st| -> Result<()> {
        st.status.SetText(&HSTRING::from(format!("Selected: {label}")))?;
        let grid = name == "ItemProcesses";
        st.grid_visible = grid;
        st.grid_host.SetVisibility(if grid { Visibility::Visible } else { Visibility::Collapsed })?;
        st.text_page.SetVisibility(if grid { Visibility::Collapsed } else { Visibility::Visible })?;
        st.page_text.SetText(&HSTRING::from(format!("{label} page (plain XAML)")))?;
        st.intervals.clear();
        st.draw_times.clear();
        Ok(())
    })
    .unwrap_or(Ok(()))
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_SIZE => {
                let w = (lp.0 & 0xffff) as i32;
                let h = ((lp.0 >> 16) & 0xffff) as i32;
                with_state(|st| {
                    let _ = SetWindowPos(st.xaml_hwnd, None, 0, 0, w, h, SWP_SHOWWINDOW | SWP_NOZORDER);
                });
                LRESULT(0)
            }
            WM_SETFOCUS => {
                with_state(|st| {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(st.xaml_hwnd));
                });
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn run() -> Result<()> {
    let args = parse_args();
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
    log!("args: page={} exit_after={:?} flyout_at={:?} dialog_at={:?}", args.page, args.exit_after, args.flyout_at, args.dialog_at);
    let identity = package_full_name();
    log!("package identity: {identity}");
    if identity.starts_with('<') {
        add_winui_dynamic_dependency()?;
    }

    // 1. Custom Application (aggregated) with the WinUI 2 metadata provider.
    let app = xamlapp::create_app(args.log_lookups)?;
    log!("Application created (aggregated, IXamlMetadataProvider -> XamlControlsXamlMetaDataProvider)");

    // 2. XAML on this thread.
    let _manager = WindowsXamlManager::InitializeForCurrentThread()?;
    log!("WindowsXamlManager initialized");

    // 3. WinUI 2 theme resources.
    let xcr: ResourceDictionary = XamlControlsResources::new()?.cast()?;
    app.Resources()?.MergedDictionaries()?.Append(&xcr)?;
    log!("XamlControlsResources merged into Application.Resources");

    // 4. Win32 top-level window.
    let hwnd = unsafe {
        let hinst = GetModuleHandleW(None)?;
        let class = w!("TaskmanSpikeXamlIsland");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let scale = GetDpiForSystem() as f32 / 96.0;
        let ex = if args.topmost { WS_EX_TOPMOST } else { WINDOW_EX_STYLE(0) };
        CreateWindowExW(
            ex,
            class,
            w!("Taskman XAML island spike"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            (1100.0 * scale) as i32,
            (720.0 * scale) as i32,
            None,
            None,
            Some(hinst.into()),
            None,
        )?
    };

    // 5. DesktopWindowXamlSource attached to the window.
    let source = DesktopWindowXamlSource::new()?;
    let native: IDesktopWindowXamlSourceNative = source.cast()?;
    unsafe { native.AttachToWindow(hwnd)? };
    let xaml_hwnd = unsafe { native.WindowHandle()? };
    let native2: IDesktopWindowXamlSourceNative2 = source.cast()?;
    log!("DesktopWindowXamlSource attached, island HWND {:?}", xaml_hwnd.0);

    // 6. Load the NavigationView XAML at runtime.
    let xaml = HSTRING::from(include_str!("shell.xaml"));
    let root: FrameworkElement = XamlReader::Load(&xaml)?.cast()?;
    source.SetContent(&root)?;
    log!("XamlReader::Load ok, content set");

    let nav: NavigationView = find(&root, "Nav")?;
    let status: TextBlock = find(&root, "Status")?;
    let grid_host: FrameworkElement = find(&root, "GridHost")?;
    let text_page: UIElement = find(&root, "TextPage")?;
    let page_text: TextBlock = find(&root, "PageText")?;

    nav.SelectionChanged(&TypedEventHandler::new(
        |_s: windows_core::Ref<NavigationView>, a: windows_core::Ref<NavigationViewSelectionChangedEventArgs>| {
            if let Some(a) = a.as_ref() {
                if let Err(e) = on_selection(a) {
                    log!("on_selection error: {e:?}");
                }
            }
            Ok(())
        },
    ))?;

    let dlg_btn: ButtonBase = find(&root, "DialogButton")?;
    dlg_btn.Click(&RoutedEventHandler::new(|_, _| {
        with_state(|st| {
            let r = show_dialog(st);
            log!("dialog button: {r:?}");
        });
        Ok(())
    }))?;

    CompositionTarget::Rendering(&EventHandler::<IInspectable>::new(|_, _| {
        on_rendering();
        Ok(())
    }))?;

    unsafe {
        let mut ti = DWM_TIMING_INFO { cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
        if DwmGetCompositionTimingInfo(HWND::default(), &mut ti).is_ok() {
            let rr = ti.rateRefresh;
            let (n, d) = ({ rr.uiNumerator }, { rr.uiDenominator });
            log!("DWM refresh rate {n}/{d} Hz");
        }
    }

    let now = qpc_ms();
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            args: args.clone(),
            hwnd,
            xaml_hwnd,
            source: source.clone(),
            native2,
            root: root.clone(),
            status,
            grid_host,
            text_page,
            page_text,
            grid: None,
            grid_visible: false,
            start_ms: now,
            last_ms: 0.0,
            frame: 0,
            intervals: Vec::new(),
            draw_times: Vec::new(),
            window_no: 0,
            flyout_done: false,
            dialog_done: false,
        })
    });

    // Initial page: select an item from Rust (fires SelectionChanged).
    let first = if args.page == "text" { "ItemPerformance" } else { "ItemProcesses" };
    let item: IInspectable = find(&root, first)?;
    nav.SetSelectedItem(&item)?;

    unsafe {
        let _ = ShowWindow(hwnd, if args.maximized { SW_MAXIMIZE } else { SW_SHOW });
        let mut rc = RECT::default();
        GetClientRect(hwnd, &mut rc)?;
        SetWindowPos(xaml_hwnd, None, 0, 0, rc.right, rc.bottom, SWP_SHOWWINDOW | SWP_NOZORDER)?;
        let _ = SetForegroundWindow(hwnd);
    }

    unsafe {
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let handled = with_state(|st| {
                let mut h = windows_core::BOOL(0);
                st.native2.PreTranslateMessage(&msg, &mut h).is_ok() && h.as_bool()
            })
            .unwrap_or(false);
            if !handled {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    log!("message loop ended");
    STATE.with(|s| {
        if let Some(st) = s.borrow_mut().take() {
            let _ = st.source.Close();
        }
    });
    drop(app);
    Ok(())
}

fn main() {
    let exe = std::env::current_exe().unwrap();
    let log_path = exe.with_file_name("xaml-island.log");
    *LOG.lock().unwrap() = std::fs::File::create(&log_path).ok();
    if let Err(e) = run() {
        log!("FAILED: {e:?} (HRESULT 0x{:08X}) {}", e.code().0, e.message());
        std::process::exit(1);
    }
    log!("clean exit");
    // Skip XAML teardown ordering issues at process exit.
    std::process::exit(0);
}

