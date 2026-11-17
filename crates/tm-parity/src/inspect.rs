//! Interactive inspection commands for side-by-side checks of the clone and the real app, through
//! native UI Automation (the .NET client skips some MSAA proxies, so its trees differ from what
//! Narrator sees):
//!
//! ```text
//! tm-parity uia  <process> (--class C | --id I | --name N) [--depth D] [--max M] [--control] [--up K]
//!     ancestry of the first match, then its subtree with every common property and pattern
//! tm-parity keys <process> <key>[,<key>...] [--wait MS]
//!     activates the window, presses each key and prints the focus-changed events it caused
//!     and the focused element afterwards; keys: right left up down tab shift+tab home end
//!     enter space escape f5 apps, or a hex virtual-key code
//! ```

use std::sync::Mutex;
use windows::core::{implement, BSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::uia::control_type_name;

/// `tm-parity lists <process> [--header-only]`: every SysListView32 in the process's main
/// window, its header and each row's cells as JSON strings (so trailing spaces show), one row
/// a line.
pub fn cmd_lists(args: &[String]) {
    let process = args.first().expect("process name");
    let h = find_main_window(process).expect("no window for that process");
    for lv in crate::listview::find_listviews(h) {
        let Some(g) = crate::listview::read(lv) else { continue };
        println!("list {:?} {} rows", lv.0, g.rows.len());
        println!("{}", serde_json::to_string(&g.columns).unwrap());
        if args.iter().any(|a| a == "--header-only") {
            continue;
        }
        for r in &g.rows {
            println!("{}", serde_json::to_string(&r.cells).unwrap());
        }
    }
}

pub fn find_main_window(process: &str) -> Option<HWND> {
    let want = process.trim_end_matches(".exe").to_ascii_lowercase();
    let mut pids = Vec::new();
    unsafe {
        use windows::Win32::System::Diagnostics::ToolHelp::*;
        let snap = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut ok = Process32FirstW(snap, &mut e).is_ok();
        while ok {
            let n = String::from_utf16_lossy(&e.szExeFile[..e.szExeFile.iter().position(|&c| c == 0).unwrap_or(0)]);
            if n.trim_end_matches(".exe").eq_ignore_ascii_case(&want) {
                pids.push(e.th32ProcessID);
            }
            ok = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    let mut st: (Vec<u32>, Option<HWND>) = (pids, None);
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> windows::core::BOOL {
        let st = &mut *(l.0 as *mut (Vec<u32>, Option<HWND>));
        let mut p = 0;
        GetWindowThreadProcessId(h, Some(&mut p));
        if st.0.contains(&p) {
            let mut cls = [0u16; 64];
            let n = GetClassNameW(h, &mut cls);
            let c = String::from_utf16_lossy(&cls[..n.max(0) as usize]);
            if c == "TaskManagerWindow" || c == "TaskmanWindow" {
                st.1 = Some(h);
                return false.into();
            }
        }
        true.into()
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut st as *mut _ as isize));
    }
    st.1
}

const PATTERNS: &[(UIA_PROPERTY_ID, &str)] = &[
    (UIA_IsInvokePatternAvailablePropertyId, "Invoke"),
    (UIA_IsSelectionPatternAvailablePropertyId, "Selection"),
    (UIA_IsValuePatternAvailablePropertyId, "Value"),
    (UIA_IsRangeValuePatternAvailablePropertyId, "RangeValue"),
    (UIA_IsScrollPatternAvailablePropertyId, "Scroll"),
    (UIA_IsExpandCollapsePatternAvailablePropertyId, "ExpandCollapse"),
    (UIA_IsGridPatternAvailablePropertyId, "Grid"),
    (UIA_IsGridItemPatternAvailablePropertyId, "GridItem"),
    (UIA_IsMultipleViewPatternAvailablePropertyId, "MultipleView"),
    (UIA_IsWindowPatternAvailablePropertyId, "Window"),
    (UIA_IsSelectionItemPatternAvailablePropertyId, "SelectionItem"),
    (UIA_IsDockPatternAvailablePropertyId, "Dock"),
    (UIA_IsTablePatternAvailablePropertyId, "Table"),
    (UIA_IsTableItemPatternAvailablePropertyId, "TableItem"),
    (UIA_IsTextPatternAvailablePropertyId, "Text"),
    (UIA_IsTogglePatternAvailablePropertyId, "Toggle"),
    (UIA_IsTransformPatternAvailablePropertyId, "Transform"),
    (UIA_IsScrollItemPatternAvailablePropertyId, "ScrollItem"),
    (UIA_IsLegacyIAccessiblePatternAvailablePropertyId, "LegacyIAccessible"),
    (UIA_IsItemContainerPatternAvailablePropertyId, "ItemContainer"),
    (UIA_IsVirtualizedItemPatternAvailablePropertyId, "VirtualizedItem"),
    (UIA_IsSynchronizedInputPatternAvailablePropertyId, "SynchronizedInput"),
];

fn prop_bool(e: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> bool {
    unsafe { e.GetCurrentPropertyValue(id).ok().and_then(|v| bool::try_from(&v).ok()).unwrap_or(false) }
}

fn prop_str(e: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> String {
    unsafe { e.GetCurrentPropertyValue(id).ok().and_then(|v| BSTR::try_from(&v).ok()).map(|b| b.to_string()).unwrap_or_default() }
}

fn prop_i32(e: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<i32> {
    unsafe { e.GetCurrentPropertyValue(id).ok().and_then(|v| i32::try_from(&v).ok()) }
}

/// One line with the properties that matter for parity.
pub fn describe(e: &IUIAutomationElement) -> String {
    unsafe {
        let s = |r: windows::core::Result<BSTR>| r.map(|b| b.to_string()).unwrap_or_default();
        let ct = e.CurrentControlType().map(|c| c.0).unwrap_or(0);
        let r = e.CurrentBoundingRectangle().unwrap_or_default();
        let pats: Vec<&str> = PATTERNS.iter().filter(|(id, _)| prop_bool(e, *id)).map(|(_, n)| *n).collect();
        let mut extra = String::new();
        if prop_bool(e, UIA_IsValuePatternAvailablePropertyId) {
            extra += &format!(" value={:?}", prop_str(e, UIA_ValueValuePropertyId));
        }
        if prop_bool(e, UIA_IsGridItemPatternAvailablePropertyId) {
            extra += &format!(" cell=({},{})", prop_i32(e, UIA_GridItemRowPropertyId).unwrap_or(-1), prop_i32(e, UIA_GridItemColumnPropertyId).unwrap_or(-1));
        }
        if prop_bool(e, UIA_IsGridPatternAvailablePropertyId) {
            extra += &format!(" grid={}x{}", prop_i32(e, UIA_GridRowCountPropertyId).unwrap_or(-1), prop_i32(e, UIA_GridColumnCountPropertyId).unwrap_or(-1));
        }
        if prop_bool(e, UIA_IsLegacyIAccessiblePatternAvailablePropertyId) {
            extra += &format!(
                " acc=(role {} state {:#x} name {:?} value {:?} def {:?})",
                prop_i32(e, UIA_LegacyIAccessibleRolePropertyId).unwrap_or(-1),
                prop_i32(e, UIA_LegacyIAccessibleStatePropertyId).unwrap_or(0),
                prop_str(e, UIA_LegacyIAccessibleNamePropertyId),
                prop_str(e, UIA_LegacyIAccessibleValuePropertyId),
                prop_str(e, UIA_LegacyIAccessibleDefaultActionPropertyId)
            );
        }
        let pos = prop_i32(e, UIA_PositionInSetPropertyId).unwrap_or(0);
        let size = prop_i32(e, UIA_SizeOfSetPropertyId).unwrap_or(0);
        if pos != 0 || size != 0 {
            extra += &format!(" set={pos}/{size}");
        }
        let help = s(e.CurrentHelpText());
        if !help.is_empty() {
            extra += &format!(" help={help:?}");
        }
        let lct = s(e.CurrentLocalizedControlType());
        format!(
            "{} {:?} id={:?} class={:?} fw={} hwnd={:#x} lct={:?} ctl={} content={} kbf={} focus={} off={} en={} rect=({},{},{},{}) [{}]{}",
            control_type_name(ct),
            s(e.CurrentName()),
            s(e.CurrentAutomationId()),
            s(e.CurrentClassName()),
            s(e.CurrentFrameworkId()),
            e.CurrentNativeWindowHandle().map(|h| h.0 as usize).unwrap_or(0),
            lct,
            e.CurrentIsControlElement().map(|b| b.as_bool() as u8).unwrap_or(0),
            e.CurrentIsContentElement().map(|b| b.as_bool() as u8).unwrap_or(0),
            e.CurrentIsKeyboardFocusable().map(|b| b.as_bool() as u8).unwrap_or(0),
            e.CurrentHasKeyboardFocus().map(|b| b.as_bool() as u8).unwrap_or(0),
            e.CurrentIsOffscreen().map(|b| b.as_bool() as u8).unwrap_or(0),
            e.CurrentIsEnabled().map(|b| b.as_bool() as u8).unwrap_or(0),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            pats.join(","),
            extra
        )
    }
}

fn uia() -> IUIAutomation {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).expect("CUIAutomation")
    }
}

fn opt(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

pub fn cmd_uia(args: &[String]) {
    // Per-monitor aware, so rectangles are physical pixels at every scale (unaware, UI
    // Automation hands out coordinates virtualized to 96 DPI).
    unsafe {
        let _ = windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext(windows::Win32::UI::HiDpi::DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let process = args.first().expect("process name");
    let h = find_main_window(process).expect("no window for that process");
    let u = uia();
    unsafe {
        let win = u.ElementFromHandle(h).expect("element");
        let cond = if let Some(c) = opt(args, "--class") {
            u.CreatePropertyCondition(UIA_ClassNamePropertyId, &windows::Win32::System::Variant::VARIANT::from(BSTR::from(c.as_str())))
        } else if let Some(i) = opt(args, "--id") {
            u.CreatePropertyCondition(UIA_AutomationIdPropertyId, &windows::Win32::System::Variant::VARIANT::from(BSTR::from(i.as_str())))
        } else if let Some(n) = opt(args, "--name") {
            u.CreatePropertyCondition(UIA_NamePropertyId, &windows::Win32::System::Variant::VARIANT::from(BSTR::from(n.as_str())))
        } else {
            u.CreateTrueCondition()
        }
        .unwrap();
        let raw = u.RawViewWalker().unwrap();
        let mut root = if opt(args, "--class").is_none() && opt(args, "--id").is_none() && opt(args, "--name").is_none() {
            win.clone()
        } else {
            // raw view, so elements outside the control view (DirectUI layout panes) are found
            let req = u.CreateCacheRequest().unwrap();
            req.SetTreeFilter(&u.RawViewCondition().unwrap()).unwrap();
            win.FindFirstBuildCache(TreeScope_Descendants, &cond, &req).expect("no matching element")
        };
        for _ in 0..opt(args, "--up").and_then(|v| v.parse().ok()).unwrap_or(0) {
            root = raw.GetParentElement(&root).unwrap();
        }
        let depth: usize = opt(args, "--depth").and_then(|v| v.parse().ok()).unwrap_or(2);
        let max: usize = opt(args, "--max").and_then(|v| v.parse().ok()).unwrap_or(60);
        let walker = if args.iter().any(|a| a == "--control") { u.ControlViewWalker().unwrap() } else { raw.clone() };
        println!("-- ancestry (raw)");
        let mut anc = Vec::new();
        let rootel = u.GetRootElement().unwrap();
        let mut p = raw.GetParentElement(&root).ok();
        while let Some(e) = p {
            if u.CompareElements(&e, &rootel).map(|b| b.as_bool()).unwrap_or(true) {
                break;
            }
            p = raw.GetParentElement(&e).ok();
            anc.push(e);
        }
        for (i, e) in anc.iter().rev().enumerate() {
            println!("{:indent$}{}", "", describe(e), indent = i * 2);
        }
        println!("-- subtree");
        let mut n = 0;
        fn show(w: &IUIAutomationTreeWalker, e: &IUIAutomationElement, d: usize, depth: usize, max: usize, n: &mut usize) {
            if *n >= max {
                return;
            }
            *n += 1;
            println!("{:indent$}{}", "", describe(e), indent = d * 2);
            if d >= depth {
                return;
            }
            let mut c = unsafe { w.GetFirstChildElement(e).ok() };
            while let Some(ch) = c {
                if *n >= max {
                    return;
                }
                show(w, &ch, d + 1, depth, max, n);
                c = unsafe { w.GetNextSiblingElement(&ch).ok() };
            }
        }
        show(&walker, &root, 0, depth, max, &mut n);
    }
}

static EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());

#[implement(IUIAutomationFocusChangedEventHandler)]
struct FocusHandler;

impl IUIAutomationFocusChangedEventHandler_Impl for FocusHandler_Impl {
    fn HandleFocusChangedEvent(&self, sender: windows::core::Ref<IUIAutomationElement>) -> windows::core::Result<()> {
        if let Some(e) = sender.as_ref() {
            EVENTS.lock().unwrap().push(describe(e));
        }
        Ok(())
    }
}

#[implement(IUIAutomationPropertyChangedEventHandler)]
struct NameHandler;

impl IUIAutomationPropertyChangedEventHandler_Impl for NameHandler_Impl {
    fn HandlePropertyChangedEvent(&self, sender: windows::core::Ref<IUIAutomationElement>, _id: UIA_PROPERTY_ID, v: &windows::Win32::System::Variant::VARIANT) -> windows::core::Result<()> {
        let n = BSTR::try_from(v).map(|b| b.to_string()).unwrap_or_default();
        let who = sender.as_ref().map(|e| unsafe { e.CurrentAutomationId().map(|b| b.to_string()).unwrap_or_default() }).unwrap_or_default();
        EVENTS.lock().unwrap().push(format!("name -> {n:?} on {who}"));
        Ok(())
    }
}

fn vk_of(name: &str) -> (bool, u16) {
    let (shift, k) = match name.strip_prefix("shift+") {
        Some(k) => (true, k),
        None => (false, name),
    };
    let vk = match k {
        "right" => VK_RIGHT.0,
        "left" => VK_LEFT.0,
        "up" => VK_UP.0,
        "down" => VK_DOWN.0,
        "tab" => VK_TAB.0,
        "home" => VK_HOME.0,
        "end" => VK_END.0,
        "enter" => VK_RETURN.0,
        "space" => VK_SPACE.0,
        "escape" => VK_ESCAPE.0,
        "f5" => VK_F5.0,
        "apps" => VK_APPS.0,
        "pgdn" => VK_NEXT.0,
        "pgup" => VK_PRIOR.0,
        hex => u16::from_str_radix(hex, 16).expect("key name or hex vk"),
    };
    (shift, vk)
}

fn press(shift: bool, vk: u16) {
    let ext = matches!(VIRTUAL_KEY(vk), VK_RIGHT | VK_LEFT | VK_UP | VK_DOWN | VK_HOME | VK_END | VK_NEXT | VK_PRIOR | VK_APPS);
    let key = |vk: u16, up: bool, ext: bool| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) } as u16,
                dwFlags: (if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }) | (if ext { KEYEVENTF_EXTENDEDKEY } else { KEYBD_EVENT_FLAGS(0) }),
                ..Default::default()
            },
        },
    };
    let mut v = Vec::new();
    if shift {
        v.push(key(VK_SHIFT.0, false, false));
    }
    v.push(key(vk, false, ext));
    v.push(key(vk, true, ext));
    if shift {
        v.push(key(VK_SHIFT.0, true, false));
    }
    unsafe { SendInput(&v, std::mem::size_of::<INPUT>() as i32) };
}

/// Brings a window to the foreground: an injected Shift tap first lifts the foreground lock
/// (the caller sent the last input), then SwitchToThisWindow as in drive.ps1.
fn activate(h: HWND) {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindow(h, SW_RESTORE);
        }
        press(false, VK_SHIFT.0);
        SwitchToThisWindow(h, true);
        let _ = SetForegroundWindow(h);
        for _ in 0..20 {
            if GetForegroundWindow() == h {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

pub fn cmd_keys(args: &[String]) {
    let process = args.first().expect("process name");
    let keys = args.get(1).expect("keys");
    let wait: u64 = opt(args, "--wait").and_then(|v| v.parse().ok()).unwrap_or(400);
    let h = find_main_window(process).expect("no window for that process");
    let u = uia();
    unsafe {
        let handler: IUIAutomationFocusChangedEventHandler = FocusHandler.into();
        u.AddFocusChangedEventHandler(None, &handler).expect("focus handler");
        activate(h);
        std::thread::sleep(std::time::Duration::from_millis(500));
        // --keep: show the focus events of the activation itself.
        if args.iter().any(|a| a == "--keep") {
            for e in std::mem::take(&mut *EVENTS.lock().unwrap()) {
                println!("activation event: {e}");
            }
        }
        EVENTS.lock().unwrap().clear();
        if let Ok(f) = u.GetFocusedElement() {
            println!("start: {}", describe(&f));
        }
        // Name changes of the focused element (the original renames its row to the focused
        // cell instead of moving the focus).
        let names: IUIAutomationPropertyChangedEventHandler = NameHandler.into();
        if let Ok(root) = u.ElementFromHandle(h) {
            let _ = u.AddPropertyChangedEventHandlerNativeArray(&root, TreeScope_Subtree, None, &names, &[UIA_NamePropertyId]);
        }
        let brief = args.iter().any(|a| a == "--brief");
        let show = |e: &IUIAutomationElement| -> String {
            if brief {
                let ct = e.CurrentControlType().map(|c| c.0).unwrap_or(0);
                format!("{} {:?} id={:?}", control_type_name(ct), e.CurrentName().map(|b| b.to_string()).unwrap_or_default(), e.CurrentAutomationId().map(|b| b.to_string()).unwrap_or_default())
            } else {
                describe(e)
            }
        };
        for k in keys.split(',').filter(|k| !k.is_empty()) {
            let (shift, vk) = vk_of(k);
            press(shift, vk);
            println!("== {k}");
            // Every distinct focused state during the wait, sampled each 25 ms.
            let mut last = String::new();
            let t0 = std::time::Instant::now();
            while t0.elapsed().as_millis() < wait as u128 {
                if let Ok(f) = u.GetFocusedElement() {
                    let d = show(&f);
                    if d != last {
                        println!("   {:4} ms focus: {d}", t0.elapsed().as_millis());
                        last = d;
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            for e in std::mem::take(&mut *EVENTS.lock().unwrap()) {
                println!("   event: {e}");
            }
        }
        let _ = u.RemoveAllEventHandlers();
    }
}
