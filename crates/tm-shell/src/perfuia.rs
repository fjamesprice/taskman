//! UI Automation for the Performance page, shaped like the original's DirectUI tree (native UI
//! Automation on the real app, `tm-parity uia Taskmgr --class TmWindow`, all eight views here):
//!
//! ```text
//! Pane "Task Manager" NativeHWNDHost (window text "TaskManagerMain")
//!   Pane "" TmWindow (the DirectUIHWND)
//!     Pane "" CtrlNotifySink (one per shown chart window, sidebar first)
//!     Pane "Charts" performancetab_graphs, class Page
//!       Button "CPU" dashSidebarCpuButton, class accessiblebutton [Invoke], help "CPU activity"
//!         Pane "CPU" dashSidebarCpuChart, class chart (the chart's window)
//!         Text "CPU" sidebar_cpu_name, Edit "7%" sidebar_cpu_util, Edit "4.04 GHz" ...
//!     Pane "Tables" performancetab_tables, class Page
//!       Text resourceTitle, Text resourceName
//!       Group "Resource Chart View" chartInfo (keyboard focusable)
//!         the view's chart panes, titles, labels, engine selectors...
//!       Pane "Dynamic Resource Information" dynamicInfo: Text label, Edit value...
//!       Pane "Static Resource Information" staticInfo: Text label, Edit value...
//! ```
//!
//! The page draws everything into one surface, so the elements are a list `PerfPage::render`
//! builds next to its layout (`El`), published here as a snapshot the provider reads from
//! UI Automation's threads. Each chart element is the original's `HWNDHost`: a `CtrlNotifySink`
//! holding a chart window, which the element overrides (`ChartWindows` keeps a pool of them in
//! the page's `DirectUIHWND`, under a window region that hides them). DirectUI elements expose
//! Value everywhere but on the hosted windows, and the MSAA view through LegacyIAccessible
//! (roles, states and "Press" as the original's report them).

#![allow(non_upper_case_globals)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use windows::core::{implement, w, Interface, BSTR, HRESULT, PCWSTR};
use windows_core::IUnknownImpl;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Posted to the main window when UI Automation queued an action (`take_actions`).
pub const WM_APP_PERF_UIA: u32 = WM_APP + 11;
/// Posted to the main window for a key press in the page's DirectUIHWND (WPARAM = virtual key,
/// LPARAM = 1 for a character message's Tab, Enter or Space).
pub const WM_APP_PERF_KEY: u32 = WM_APP + 12;
/// Posted to the main window when the page's DirectUIHWND gains (WPARAM 1) or loses (0) the
/// keyboard focus.
pub const WM_APP_PERF_FOCUS: u32 = WM_APP + 13;

/// What an element is, which gives its control type, class, view flags and MSAA role.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Root,
    /// The two DirectUI pages (`performancetab_graphs`, `performancetab_tables`).
    Page,
    Text,
    Edit,
    /// chartInfo ("Resource Chart View").
    Group,
    /// Layout panes with an accessible name (chart hosts, the info blocks, the composition bar).
    Pane,
    /// Sidebar entries and GPU engine selectors (`accessiblebutton`).
    Button,
    /// A chart: the DirectUI `HWNDHost` of a chart window.
    Chart,
    /// `TmLegendElement` in front of the disk and network speeds.
    Legend,
    /// The memory composition bar's segments.
    Image,
}

#[derive(Clone, Debug)]
pub struct El {
    pub kind: Kind,
    pub name: String,
    pub aid: String,
    pub help: String,
    /// Left, top, right, bottom in DIPs relative to the page host.
    pub rect: [f32; 4],
    /// IsContentElement for kinds that are content elements (the original reports a sidebar
    /// title equal to its adapter name as not one).
    pub content: bool,
    pub offscreen: bool,
    pub parent: usize,
    pub children: Vec<usize>,
    /// The chart window a Chart element hosts.
    pub hwnd: isize,
    /// Stable identity across rebuilds: the parent's key, the automation id (or the name) and
    /// its count among the siblings before it.
    pub key: String,
}

impl El {
    pub fn new(kind: Kind, name: &str, aid: &str, rect: [f32; 4]) -> Self {
        El { kind, name: name.to_string(), aid: aid.to_string(), help: String::new(), rect, content: true, offscreen: false, parent: 0, children: Vec::new(), hwnd: 0, key: String::new() }
    }

    pub fn help(mut self, h: &str) -> Self {
        self.help = h.to_string();
        self
    }
}

/// The element list as the page builds it: `add` appends a child of `parent` (0 is the root).
/// Off (no UI Automation client around), `add` keeps nothing.
pub struct Builder {
    pub els: Vec<El>,
    pub on: bool,
}

impl Default for Builder {
    fn default() -> Self {
        Builder { els: vec![El::new(Kind::Root, "", "", [0.0; 4])], on: true }
    }
}

impl Builder {
    pub fn add(&mut self, parent: usize, mut e: El) -> usize {
        if !self.on {
            return 0;
        }
        let i = self.els.len();
        e.parent = parent;
        self.els.push(e);
        self.els[parent].children.push(i);
        i
    }
}

#[derive(Clone, Debug)]
pub enum Action {
    /// Invoke on a button (a sidebar entry or an engine selector), by key.
    Invoke(String),
    /// SetFocus on an element, by key.
    Focus(String),
}

static ACTIONS: Mutex<Vec<Action>> = Mutex::new(Vec::new());

/// The page's DirectUIHWND has the window focus, set synchronously by its window procedure:
/// UI Automation asks for the focused element as soon as the window takes the focus, before the
/// page's next render.
pub static WINDOW_FOCUS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn window_focused() -> bool {
    WINDOW_FOCUS.load(std::sync::atomic::Ordering::Relaxed)
}

/// When a client last asked a window of the page for its provider (ms on the tick count).
static LAST_QUERY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn now_ms() -> u64 {
    unsafe { windows::Win32::System::SystemInformation::GetTickCount64() }
}

/// Whether the page should keep its element list: a client listens for events, or asked for a
/// provider within the last 30 s (the list costs a render nothing otherwise).
pub fn wanted() -> bool {
    let q = LAST_QUERY.load(std::sync::atomic::Ordering::Relaxed);
    (q != 0 && now_ms().saturating_sub(q) < 30_000) || unsafe { UiaClientsAreListening().as_bool() }
}

/// A client asked for a provider: the first time in a while, ask the page for a fresh list.
fn queried(hwnd: HWND) {
    let was = wanted();
    LAST_QUERY.store(now_ms(), std::sync::atomic::Ordering::Relaxed);
    if !was {
        unsafe {
            let _ = PostMessageW(Some(GetAncestor(hwnd, GA_ROOT)), WM_APP_PERF_UIA, WPARAM(0), LPARAM(0));
        }
    }
}

pub fn take_actions() -> Vec<Action> {
    std::mem::take(&mut *ACTIONS.lock().unwrap())
}

#[derive(Default)]
pub struct Model {
    pub els: Vec<El>,
    pub index: HashMap<String, usize>,
    /// The page host's top-left in screen pixels, and the DPI scale.
    pub origin: (f32, f32),
    pub scale: f32,
    pub dui: isize,
    /// The element with DirectUI's keyboard focus (key).
    pub focus: Option<String>,
}

pub type Shared = Arc<Mutex<Model>>;

impl Model {
    fn get(&self, key: &str) -> Option<&El> {
        self.index.get(key).and_then(|&i| self.els.get(i))
    }

    fn screen_rect(&self, e: &El) -> UiaRect {
        let s = self.scale;
        let [l, t, r, b] = e.rect;
        let (l, t, r, b) = ((self.origin.0 + l * s).round(), (self.origin.1 + t * s).round(), (self.origin.0 + r * s).round(), (self.origin.1 + b * s).round());
        UiaRect { left: l as f64, top: t as f64, width: (r - l).max(0.0) as f64, height: (b - t).max(0.0) as f64 }
    }

    /// Replaces the elements with a new build: keys from the tree, the old focus kept by key.
    /// Returns true when the set of elements changed (a structure change).
    pub fn set(&mut self, mut els: Vec<El>) -> bool {
        let mut index = HashMap::with_capacity(els.len());
        // Per parent, how many earlier siblings had each automation id (or name, "~" + name).
        let mut seen: HashMap<(usize, bool, &str), usize> = HashMap::with_capacity(els.len());
        let mut keys = Vec::with_capacity(els.len());
        for (i, e) in els.iter().enumerate() {
            let key = if i == 0 {
                String::new()
            } else {
                let named = e.aid.is_empty();
                let base = if named { e.name.as_str() } else { e.aid.as_str() };
                let n = seen.entry((e.parent, named, base)).or_insert(0);
                let k = format!("{}/{}{}#{}", keys[e.parent], if named { "~" } else { "" }, base, n);
                *n += 1;
                k
            };
            keys.push(key);
        }
        drop(seen);
        for (i, key) in keys.into_iter().enumerate() {
            index.insert(key.clone(), i);
            els[i].key = key;
        }
        let changed = index.len() != self.index.len() || index.keys().any(|k| !self.index.contains_key(k));
        self.els = els;
        self.index = index;
        changed
    }
}

fn queue(a: Action, hwnd: isize) {
    ACTIONS.lock().unwrap().push(a);
    unsafe {
        let main = GetAncestor(HWND(hwnd as *mut _), GA_ROOT);
        let _ = PostMessageW(Some(main), WM_APP_PERF_UIA, WPARAM(0), LPARAM(0));
    }
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot, IRawElementProviderHwndOverride, IValueProvider, IInvokeProvider, ILegacyIAccessibleProvider)]
struct Provider {
    key: String,
    model: Shared,
    /// Returned from GetOverrideProviderForHwnd for a chart window: it must not name that
    /// window as its host again.
    is_override: bool,
}

fn provider(key: &str, model: &Shared) -> IRawElementProviderSimple {
    Provider { key: key.to_string(), model: model.clone(), is_override: false }.into()
}

fn fragment(key: &str, model: &Shared) -> IRawElementProviderFragment {
    provider(key, model).cast().unwrap()
}

fn not_available<T>() -> windows::core::Result<T> {
    Err(windows::core::Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32)))
}

impl Provider_Impl {
    fn with<R>(&self, f: impl FnOnce(&Model, Option<&El>) -> R) -> R {
        let m = self.model.lock().unwrap();
        let e = m.get(&self.key);
        f(&m, e)
    }

    fn kind(&self) -> Option<Kind> {
        self.with(|_, e| e.map(|e| e.kind))
    }
}

/// MSAA role and state as the original's elements report them (STATE_SYSTEM_READONLY 0x40,
/// FOCUSABLE 0x100000, FOCUSED 4).
fn legacy(kind: Kind, focused: bool) -> (u32, u32) {
    let f = if focused { 4 } else { 0 };
    match kind {
        Kind::Root => (16, 0x100040 | f),
        Kind::Page | Kind::Pane => (16, 0x40),
        Kind::Text => (41, 0x40),
        Kind::Edit => (42, 0x40),
        Kind::Group => (20, 0x100040 | f),
        Kind::Button => (43, 0x100040 | f),
        Kind::Chart => (17, 0x100000),
        Kind::Legend => (10, 0x40),
        Kind::Image => (40, 0x40),
    }
}

impl IRawElementProviderSimple_Impl for Provider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        // A chart element only overrides its window's own proxy, whichever way it is reached.
        Ok(if self.is_override || self.kind() == Some(Kind::Chart) { ProviderOptions_ServerSideProvider | ProviderOptions_OverrideProvider } else { ProviderOptions_ServerSideProvider })
    }

    fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> windows::core::Result<windows::core::IUnknown> {
        let me: IRawElementProviderSimple = self.to_interface();
        let ok = match (self.kind(), id) {
            (None, _) => false,
            (Some(_), UIA_LegacyIAccessiblePatternId) => true,
            (Some(Kind::Chart), _) => false,
            (Some(_), UIA_ValuePatternId) => true,
            (Some(Kind::Button), UIA_InvokePatternId) => true,
            _ => false,
        };
        if ok {
            me.cast()
        } else {
            Err(windows::core::Error::empty())
        }
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        let m = self.model.lock().unwrap();
        let Some(e) = m.get(&self.key) else { return Ok(VARIANT::default()) };
        let ct = |c: UIA_CONTROLTYPE_ID| VARIANT::from(c.0);
        let s = |t: &str| VARIANT::from(BSTR::from(t));
        let focused = window_focused() && m.focus.as_deref() == Some(self.key.as_str());
        Ok(match id {
            UIA_ControlTypePropertyId => match e.kind {
                Kind::Root | Kind::Page | Kind::Pane | Kind::Chart => ct(UIA_PaneControlTypeId),
                Kind::Text => ct(UIA_TextControlTypeId),
                Kind::Edit => ct(UIA_EditControlTypeId),
                Kind::Group => ct(UIA_GroupControlTypeId),
                Kind::Button => ct(UIA_ButtonControlTypeId),
                Kind::Legend => ct(UIA_CustomControlTypeId),
                Kind::Image => ct(UIA_ImageControlTypeId),
            },
            UIA_NamePropertyId => s(&e.name),
            UIA_AutomationIdPropertyId => s(&e.aid),
            UIA_ClassNamePropertyId => s(match e.kind {
                Kind::Root => "TmWindow",
                Kind::Page => "Page",
                Kind::Button => "accessiblebutton",
                Kind::Chart => "chart",
                Kind::Legend => "TmLegendElement",
                _ => "Element",
            }),
            UIA_FrameworkIdPropertyId => s("DirectUI"),
            UIA_IsControlElementPropertyId => VARIANT::from(!matches!(e.kind, Kind::Root | Kind::Page | Kind::Pane | Kind::Legend)),
            UIA_IsContentElementPropertyId => VARIANT::from(!matches!(e.kind, Kind::Root | Kind::Page | Kind::Pane | Kind::Legend | Kind::Chart) && e.content),
            UIA_HelpTextPropertyId if !e.help.is_empty() => s(&e.help),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(matches!(e.kind, Kind::Button | Kind::Group)),
            UIA_HasKeyboardFocusPropertyId => VARIANT::from(focused),
            UIA_IsOffscreenPropertyId => VARIANT::from(e.offscreen),
            UIA_IsEnabledPropertyId => VARIANT::from(true),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        let h = self.with(|m, e| match e.map(|e| e.kind) {
            Some(Kind::Root) => m.dui,
            Some(Kind::Chart) if !self.is_override => e.map_or(0, |e| e.hwnd),
            _ => 0,
        });
        if h != 0 {
            unsafe { UiaHostProviderFromHwnd(HWND(h as *mut _)) }
        } else {
            Err(windows::core::Error::empty())
        }
    }
}

/// The chart windows belong to their elements, not to the window chain they sit in (DirectUI's
/// HWNDHost does the same for its hosted controls).
impl IRawElementProviderHwndOverride_Impl for Provider_Impl {
    fn GetOverrideProviderForHwnd(&self, hwnd: HWND) -> windows::core::Result<IRawElementProviderSimple> {
        let key = self.with(|m, _| m.els.iter().find(|e| e.kind == Kind::Chart && e.hwnd == hwnd.0 as isize).map(|e| e.key.clone()));
        match key {
            Some(k) => Ok(Provider { key: k, model: self.model.clone(), is_override: true }.into()),
            None => Err(windows::core::Error::empty()),
        }
    }
}

impl IRawElementProviderFragment_Impl for Provider_Impl {
    fn Navigate(&self, dir: NavigateDirection) -> windows::core::Result<IRawElementProviderFragment> {
        let target = self.with(|m, e| {
            let e = e?;
            let key = |i: usize| m.els.get(i).map(|x| x.key.clone());
            match dir {
                NavigateDirection_Parent => (e.kind != Kind::Root).then(|| key(e.parent)).flatten(),
                NavigateDirection_FirstChild => e.children.first().and_then(|&c| key(c)),
                NavigateDirection_LastChild => e.children.last().and_then(|&c| key(c)),
                NavigateDirection_NextSibling | NavigateDirection_PreviousSibling if e.kind != Kind::Root => {
                    let sib = &m.els[e.parent].children;
                    let me = *m.index.get(&e.key)?;
                    let i = sib.iter().position(|&c| c == me)?;
                    let j = if dir == NavigateDirection_NextSibling { i + 1 } else { i.checked_sub(1)? };
                    sib.get(j).and_then(|&c| key(c))
                }
                _ => None,
            }
        });
        match target {
            Some(k) => Ok(fragment(&k, &self.model)),
            None => Err(windows::core::Error::empty()),
        }
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        ("perf", &self.key).hash(&mut h);
        let id = (h.finish() as i32) & 0x7fff_ffff;
        unsafe {
            let sa = SafeArrayCreateVector(VT_I4, 0, 2);
            let a = UiaAppendRuntimeId as i32;
            SafeArrayPutElement(sa, &0i32, &a as *const i32 as *const _)?;
            SafeArrayPutElement(sa, &1i32, &id as *const i32 as *const _)?;
            Ok(sa)
        }
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        Ok(self.with(|m, e| e.map(|e| m.screen_rect(e)).unwrap_or_default()))
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> windows::core::Result<()> {
        let (h, ok) = self.with(|m, e| (m.dui, e.is_some_and(|e| matches!(e.kind, Kind::Button | Kind::Group))));
        if ok {
            queue(Action::Focus(self.key.clone()), h);
        }
        Ok(())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        provider("", &self.model).cast()
    }
}

impl IRawElementProviderFragmentRoot_Impl for Provider_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> windows::core::Result<IRawElementProviderFragment> {
        let key = self.with(|m, _| {
            let s = m.scale.max(0.1) as f64;
            let (px, py) = (((x - m.origin.0 as f64) / s) as f32, ((y - m.origin.1 as f64) / s) as f32);
            let inside = |e: &El| px >= e.rect[0] && px < e.rect[2] && py >= e.rect[1] && py < e.rect[3] && !e.offscreen;
            // The deepest element under the point, the last drawn child first.
            let mut i = 0;
            'down: loop {
                for &c in m.els[i].children.iter().rev() {
                    if inside(&m.els[c]) {
                        i = c;
                        continue 'down;
                    }
                }
                break;
            }
            m.els.get(i).map(|e| e.key.clone())
        });
        match key {
            Some(k) => Ok(fragment(&k, &self.model)),
            None => not_available(),
        }
    }

    fn GetFocus(&self) -> windows::core::Result<IRawElementProviderFragment> {
        let key = self.with(|m, _| window_focused().then(|| m.focus.clone()).flatten().filter(|k| m.index.contains_key(k)));
        match key {
            Some(k) => Ok(fragment(&k, &self.model)),
            None => Err(windows::core::Error::empty()),
        }
    }
}

impl IValueProvider_Impl for Provider_Impl {
    fn SetValue(&self, _val: &PCWSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32)))
    }
    fn Value(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::new())
    }
    fn IsReadOnly(&self) -> windows::core::Result<windows::core::BOOL> {
        Ok(true.into())
    }
}

impl IInvokeProvider_Impl for Provider_Impl {
    fn Invoke(&self) -> windows::core::Result<()> {
        let h = self.with(|m, e| e.is_some().then_some(m.dui));
        match h {
            Some(h) => {
                queue(Action::Invoke(self.key.clone()), h);
                Ok(())
            }
            None => not_available(),
        }
    }
}

impl ILegacyIAccessibleProvider_Impl for Provider_Impl {
    fn Select(&self, _flags: i32) -> windows::core::Result<()> {
        Err(windows::core::Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32)))
    }
    fn DoDefaultAction(&self) -> windows::core::Result<()> {
        if self.kind() == Some(Kind::Button) {
            IInvokeProvider_Impl::Invoke(self)
        } else {
            Err(windows::core::Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32)))
        }
    }
    fn SetValue(&self, _v: &PCWSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32)))
    }
    fn GetIAccessible(&self) -> windows::core::Result<IAccessible> {
        Err(windows::core::Error::empty())
    }
    fn ChildId(&self) -> windows::core::Result<i32> {
        Ok(0)
    }
    fn Name(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from(self.with(|_, e| e.map(|e| e.name.clone()).unwrap_or_default())))
    }
    fn Value(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::new())
    }
    fn Description(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::new())
    }
    fn Role(&self) -> windows::core::Result<u32> {
        Ok(self.with(|m, e| e.map(|e| legacy(e.kind, window_focused() && (e.kind == Kind::Root || m.focus.as_deref() == Some(e.key.as_str()))).0).unwrap_or(0)))
    }
    fn State(&self) -> windows::core::Result<u32> {
        Ok(self.with(|m, e| {
            e.map(|e| {
                let f = window_focused() && (e.kind == Kind::Root || m.focus.as_deref() == Some(e.key.as_str()));
                legacy(e.kind, f).1 | if e.offscreen { 0x18000 } else { 0 }
            })
            .unwrap_or(0)
        }))
    }
    fn Help(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::new())
    }
    fn KeyboardShortcut(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::new())
    }
    fn GetSelection(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn DefaultAction(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from(if self.kind() == Some(Kind::Button) { "Press" } else { "" }))
    }
}

// ---- the page's DirectUIHWND ----------------------------------------------------------------

/// Serves the tree from the page's `DirectUIHWND` (call from its window procedure for
/// WM_GETOBJECT). The root provider lives in a window property.
const PROP: PCWSTR = w!("TaskmanPerfUia");

pub fn get_object(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if lp.0 as i32 != UiaRootObjectId {
        return None;
    }
    queried(hwnd);
    unsafe {
        let raw = GetPropW(hwnd, PROP).0 as *const IRawElementProviderSimple;
        if raw.is_null() {
            return None;
        }
        Some(UiaReturnRawElementProvider(hwnd, wp, lp, &*raw))
    }
}

/// The DirectUIHWND took the window focus: like DirectUI's HWNDElement, raise the focus change
/// on the element with the keyboard focus (UI Automation would otherwise report the bare window).
pub fn window_got_focus(hwnd: HWND) {
    unsafe {
        if !UiaClientsAreListening().as_bool() {
            return;
        }
        let raw = GetPropW(hwnd, PROP).0 as *const IRawElementProviderSimple;
        if raw.is_null() {
            return;
        }
        let Ok(root) = (*raw).cast::<IRawElementProviderFragmentRoot>() else { return };
        if let Ok(f) = root.GetFocus() {
            if let Ok(p) = f.cast::<IRawElementProviderSimple>() {
                let _ = UiaRaiseAutomationEvent(&p, UIA_AutomationFocusChangedEventId);
            }
        }
    }
}

/// The page's automation: the shared model, the root provider in the DirectUIHWND's property,
/// and the chart windows.
pub struct Access {
    pub dui: HWND,
    pub model: Shared,
    charts: ChartWindows,
}

impl Access {
    pub fn new(dui: HWND) -> Self {
        let model: Shared = Arc::new(Mutex::new(Model { dui: dui.0 as isize, scale: 1.0, ..Default::default() }));
        let p = provider("", &model);
        let raw = Box::into_raw(Box::new(p));
        unsafe {
            let _ = SetPropW(dui, PROP, Some(HANDLE(raw as *mut _)));
        }
        Access { dui, model, charts: ChartWindows { parent: dui, wins: Vec::new() } }
    }

    pub fn listening() -> bool {
        unsafe { UiaClientsAreListening().as_bool() }
    }

    /// Publishes a new build: places a chart window under each Chart element (`rects` in the
    /// DirectUIHWND's client pixels, from the elements' rectangles), stores the model and raises
    /// a structure change when the set of elements changed. `shown` false hides the windows (the
    /// page is not shown).
    pub fn publish(&mut self, mut els: Vec<El>, origin: (f32, f32), dui_origin: (i32, i32), scale: f32, shown: bool) {
        let mut rects = Vec::new();
        for e in els.iter().filter(|e| e.kind == Kind::Chart) {
            let px = |v: f32| (v * scale).round() as i32;
            rects.push(RECT { left: px(e.rect[0]) - dui_origin.0, top: px(e.rect[1]) - dui_origin.1, right: px(e.rect[2]) - dui_origin.0, bottom: px(e.rect[3]) - dui_origin.1 });
        }
        let hwnds = self.charts.sync(if shown { &rects } else { &[] });
        for (e, h) in els.iter_mut().filter(|e| e.kind == Kind::Chart).zip(hwnds) {
            e.hwnd = h;
        }
        let changed = {
            let mut m = self.model.lock().unwrap();
            m.origin = origin;
            m.scale = scale;
            m.set(els)
        };
        if changed && Self::listening() {
            let p = provider("", &self.model);
            unsafe {
                let frag: IRawElementProviderFragment = p.cast().unwrap();
                if let Ok(sa) = frag.GetRuntimeId() {
                    let mut id = [UiaAppendRuntimeId as i32, 0];
                    let _ = windows::Win32::System::Ole::SafeArrayGetElement(sa, &1, &mut id[1] as *mut i32 as *mut _);
                    let _ = windows::Win32::System::Ole::SafeArrayDestroy(sa);
                    let _ = UiaRaiseStructureChangedEvent(&p, StructureChangeType_ChildrenInvalidated, id.as_mut_ptr(), 2);
                }
            }
        }
    }

    /// DirectUI's keyboard focus moved to `key` (None: nothing focused). Raises the focus change
    /// while the DirectUIHWND has the window focus (when it takes the focus, UI Automation asks
    /// for the focused element itself).
    pub fn set_focus(&self, key: Option<String>) {
        let raise = {
            let mut m = self.model.lock().unwrap();
            let moved = m.focus != key;
            m.focus = key.clone();
            moved && window_focused()
        };
        if let (true, Some(k)) = (raise && Self::listening(), key) {
            let p = provider(&k, &self.model);
            unsafe {
                let _ = UiaRaiseAutomationEvent(&p, UIA_AutomationFocusChangedEventId);
            }
        }
    }
}

impl Drop for Access {
    fn drop(&mut self) {
        unsafe {
            let raw = RemovePropW(self.dui, PROP).unwrap_or_default().0 as *mut IRawElementProviderSimple;
            let _ = UiaReturnRawElementProvider(self.dui, WPARAM(0), LPARAM(0), None::<&IRawElementProviderSimple>);
            if !raw.is_null() {
                drop(Box::from_raw(raw));
            }
        }
    }
}

// ---- chart windows --------------------------------------------------------------------------

/// The chart windows: each a `CtrlNotifySink` holding a `CvChartWindow`, as DirectUI's
/// `HWNDHost` holds CHARTV.dll's chart window. They take no input and draw nothing (the page
/// surface draws the charts; the host's window region leaves them out).
struct ChartWindows {
    parent: HWND,
    /// Sink, chart window, last rectangle, shown.
    wins: Vec<(HWND, HWND, RECT, bool)>,
}

unsafe extern "system" fn quiet_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_GETOBJECT if lp.0 as i32 == UiaRootObjectId => {
                queried(hwnd);
                let raw = GetPropW(hwnd, SINK_PROP).0 as *const IRawElementProviderSimple;
                if raw.is_null() {
                    DefWindowProcW(hwnd, msg, wp, lp)
                } else {
                    UiaReturnRawElementProvider(hwnd, wp, lp, &*raw)
                }
            }
            WM_DESTROY => {
                let raw = RemovePropW(hwnd, SINK_PROP).unwrap_or_default().0 as *mut IRawElementProviderSimple;
                if !raw.is_null() {
                    let _ = UiaReturnRawElementProvider(hwnd, WPARAM(0), LPARAM(0), None::<&IRawElementProviderSimple>);
                    drop(Box::from_raw(raw));
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = windows::Win32::Graphics::Gdi::PAINTSTRUCT::default();
                windows::Win32::Graphics::Gdi::BeginPaint(hwnd, &mut ps);
                let _ = windows::Win32::Graphics::Gdi::EndPaint(hwnd, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

fn chart_class() -> PCWSTR {
    thread_local! {
        static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    let name = w!("CvChartWindow");
    if !DONE.with(|d| d.get()) {
        unsafe {
            if let Ok(hinst) = windows::Win32::System::LibraryLoader::GetModuleHandleW(None) {
                let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(quiet_proc), hInstance: hinst.into(), lpszClassName: name, ..Default::default() };
                RegisterClassExW(&wc);
            }
        }
        DONE.with(|d| d.set(true));
    }
    name
}

/// An empty `CtrlNotifySink` under `parent`, at the bottom of the z-order, as the one DirectUI
/// makes for a hosted list (observed: the Details and Services pages list a childless
/// `Pane "" CtrlNotifySink` under TmWindow, at the list's rectangle, before Page "Tables").
pub fn make_sink(parent: HWND) -> Option<HWND> {
    unsafe {
        let sink = crate::duihost::create(crate::duihost::CTRL_NOTIFY_SINK, WINDOW_EX_STYLE(0), WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS, PCWSTR::null(), parent, quiet_proc).ok()?;
        let p: IRawElementProviderSimple = SinkProvider { sink: sink.0 as isize }.into();
        let _ = SetPropW(sink, SINK_PROP, Some(HANDLE(Box::into_raw(Box::new(p)) as *mut _)));
        let _ = SetWindowPos(sink, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        Some(sink)
    }
}

impl ChartWindows {
    /// Shows a window at each rectangle, in order (made on first need, kept below the windows
    /// made before, so the list's order is the z-order), hides the rest; returns the chart
    /// windows used.
    fn sync(&mut self, rects: &[RECT]) -> Vec<isize> {
        let mut out = Vec::with_capacity(rects.len());
        for (i, r) in rects.iter().enumerate() {
            if i == self.wins.len() {
                let made = unsafe {
                    crate::duihost::create(crate::duihost::CTRL_NOTIFY_SINK, WINDOW_EX_STYLE(0), WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN, PCWSTR::null(), self.parent, quiet_proc).and_then(|sink| {
                        let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
                        // Not shown: UI Automation would list a shown chart window under its sink
                        // (the original's sink lists nothing; its chart window belongs to the
                        // chart element only).
                        let chart = CreateWindowExW(WINDOW_EX_STYLE(0), chart_class(), PCWSTR::null(), WS_CHILD, 0, 0, 0, 0, Some(sink), None, Some(hinst.into()), None)?;
                        let p: IRawElementProviderSimple = SinkProvider { sink: sink.0 as isize }.into();
                        let _ = SetPropW(sink, SINK_PROP, Some(HANDLE(Box::into_raw(Box::new(p)) as *mut _)));
                        let _ = SetWindowPos(sink, Some(HWND_BOTTOM), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                        Ok((sink, chart))
                    })
                };
                match made {
                    Ok((s, c)) => self.wins.push((s, c, RECT::default(), false)),
                    Err(_) => break,
                }
            }
            let w = &mut self.wins[i];
            if w.2 != *r || !w.3 {
                unsafe {
                    let _ = SetWindowPos(w.0, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    let _ = SetWindowPos(w.1, None, 0, 0, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                }
                w.2 = *r;
                w.3 = true;
            }
            out.push(w.1 .0 as isize);
        }
        for w in self.wins.iter_mut().skip(rects.len()).filter(|w| w.3) {
            unsafe {
                let _ = ShowWindow(w.0, SW_HIDE);
            }
            w.3 = false;
        }
        out
    }
}

const SINK_PROP: PCWSTR = w!("TaskmanPerfSink");

/// A chart window's `CtrlNotifySink` as DirectUI exposes it: a keyboard-focusable pane outside
/// the control view with no children of its own (observed: the original's sinks are listed under
/// TmWindow with ctl=0 and nothing under them).
#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot)]
struct SinkProvider {
    sink: isize,
}

impl IRawElementProviderSimple_Impl for SinkProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }
    fn GetPatternProvider(&self, _id: UIA_PATTERN_ID) -> windows::core::Result<windows::core::IUnknown> {
        Err(windows::core::Error::empty())
    }
    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        Ok(match id {
            UIA_IsControlElementPropertyId => VARIANT::from(false),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(true),
            _ => VARIANT::default(),
        })
    }
    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        unsafe { UiaHostProviderFromHwnd(HWND(self.sink as *mut _)) }
    }
}

impl IRawElementProviderFragment_Impl for SinkProvider_Impl {
    fn Navigate(&self, _dir: NavigateDirection) -> windows::core::Result<IRawElementProviderFragment> {
        Err(windows::core::Error::empty())
    }
    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        Ok(UiaRect::default())
    }
    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn SetFocus(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        Ok(self.to_interface())
    }
}

impl IRawElementProviderFragmentRoot_Impl for SinkProvider_Impl {
    fn ElementProviderFromPoint(&self, _x: f64, _y: f64) -> windows::core::Result<IRawElementProviderFragment> {
        Err(windows::core::Error::empty())
    }
    fn GetFocus(&self) -> windows::core::Result<IRawElementProviderFragment> {
        Err(windows::core::Error::empty())
    }
}
