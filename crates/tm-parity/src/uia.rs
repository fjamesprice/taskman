//! UI Automation snapshot of a window: one cached call for the whole raw-view subtree.

use serde::{Deserialize, Serialize};
use windows::core::BSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::UI::Accessibility::*;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Node {
    pub name: String,
    pub control_type: i32,
    pub automation_id: String,
    pub class_name: String,
    pub framework: String,
    pub rect: [i32; 4],
    pub offscreen: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub value: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub help: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grid_item: Option<(i32, i32)>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub patterns: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Node>,
}

fn is_zero(v: &u32) -> bool {
    *v == 0
}

pub mod pat {
    pub const GRID: u32 = 1;
    pub const GRID_ITEM: u32 = 2;
    pub const TABLE: u32 = 4;
    pub const SCROLL: u32 = 8;
    pub const SELECTION_ITEM: u32 = 16;
    pub const INVOKE: u32 = 32;
    pub const EXPAND_COLLAPSE: u32 = 64;
    pub const VALUE: u32 = 128;
}

pub fn control_type_name(id: i32) -> &'static str {
    match id {
        50000 => "Button",
        50002 => "CheckBox",
        50003 => "ComboBox",
        50004 => "Edit",
        50005 => "Hyperlink",
        50006 => "Image",
        50007 => "ListItem",
        50008 => "List",
        50009 => "Menu",
        50010 => "MenuBar",
        50011 => "MenuItem",
        50012 => "ProgressBar",
        50013 => "RadioButton",
        50014 => "ScrollBar",
        50018 => "Tab",
        50019 => "TabItem",
        50020 => "Text",
        50021 => "ToolBar",
        50023 => "Tree",
        50024 => "TreeItem",
        50025 => "Custom",
        50026 => "Group",
        50027 => "Thumb",
        50028 => "DataGrid",
        50029 => "DataItem",
        50030 => "Document",
        50031 => "SplitButton",
        50032 => "Window",
        50033 => "Pane",
        50034 => "Header",
        50035 => "HeaderItem",
        50036 => "Table",
        50037 => "TitleBar",
        50038 => "Separator",
        _ => "Other",
    }
}

pub struct Uia {
    pub uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
}

unsafe fn variant_bool(v: &windows::Win32::System::Variant::VARIANT) -> bool {
    bool::try_from(v).unwrap_or(false)
}

impl Uia {
    pub fn new() -> windows::core::Result<Self> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let uia: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
            let cache = uia.CreateCacheRequest()?;
            for p in [
                UIA_NamePropertyId,
                UIA_ControlTypePropertyId,
                UIA_AutomationIdPropertyId,
                UIA_ClassNamePropertyId,
                UIA_FrameworkIdPropertyId,
                UIA_BoundingRectanglePropertyId,
                UIA_IsOffscreenPropertyId,
                UIA_ValueValuePropertyId,
                UIA_HelpTextPropertyId,
                UIA_GridItemRowPropertyId,
                UIA_GridItemColumnPropertyId,
                UIA_IsGridPatternAvailablePropertyId,
                UIA_IsGridItemPatternAvailablePropertyId,
                UIA_IsTablePatternAvailablePropertyId,
                UIA_IsScrollPatternAvailablePropertyId,
                UIA_IsSelectionItemPatternAvailablePropertyId,
                UIA_IsInvokePatternAvailablePropertyId,
                UIA_IsExpandCollapsePatternAvailablePropertyId,
                UIA_IsValuePatternAvailablePropertyId,
            ] {
                cache.AddProperty(p)?;
            }
            cache.SetTreeScope(TreeScope_Subtree)?;
            cache.SetTreeFilter(&uia.RawViewCondition()?)?;
            cache.SetAutomationElementMode(AutomationElementMode_Full)?;
            Ok(Uia { uia, cache })
        }
    }

    pub fn element_from_hwnd(&self, hwnd: HWND) -> windows::core::Result<IUIAutomationElement> {
        unsafe { self.uia.ElementFromHandle(hwnd) }
    }

    /// Caches the whole subtree in one cross-process call and converts it.
    pub fn snapshot(&self, el: &IUIAutomationElement) -> windows::core::Result<(Node, IUIAutomationElement)> {
        unsafe {
            let c = el.BuildUpdatedCache(&self.cache)?;
            Ok((convert(&c), c))
        }
    }
}

unsafe fn convert(e: &IUIAutomationElement) -> Node {
    let s = |r: windows::core::Result<BSTR>| r.map(|b| b.to_string()).unwrap_or_default();
    let mut n = Node {
        name: s(e.CachedName()),
        control_type: e.CachedControlType().map(|c| c.0).unwrap_or(0),
        automation_id: s(e.CachedAutomationId()),
        class_name: s(e.CachedClassName()),
        framework: s(e.CachedFrameworkId()),
        offscreen: e.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false),
        help: s(e.CachedHelpText()),
        ..Default::default()
    };
    if let Ok(r) = e.CachedBoundingRectangle() {
        n.rect = [r.left, r.top, r.right, r.bottom];
    }
    let flag = |id: UIA_PROPERTY_ID, bit: u32| -> u32 {
        e.GetCachedPropertyValue(id).ok().map(|v| if variant_bool(&v) { bit } else { 0 }).unwrap_or(0)
    };
    n.patterns = flag(UIA_IsGridPatternAvailablePropertyId, pat::GRID)
        | flag(UIA_IsGridItemPatternAvailablePropertyId, pat::GRID_ITEM)
        | flag(UIA_IsTablePatternAvailablePropertyId, pat::TABLE)
        | flag(UIA_IsScrollPatternAvailablePropertyId, pat::SCROLL)
        | flag(UIA_IsSelectionItemPatternAvailablePropertyId, pat::SELECTION_ITEM)
        | flag(UIA_IsInvokePatternAvailablePropertyId, pat::INVOKE)
        | flag(UIA_IsExpandCollapsePatternAvailablePropertyId, pat::EXPAND_COLLAPSE)
        | flag(UIA_IsValuePatternAvailablePropertyId, pat::VALUE);
    if n.patterns & pat::VALUE != 0 {
        if let Ok(v) = e.GetCachedPropertyValue(UIA_ValueValuePropertyId) {
            n.value = BSTR::try_from(&v).map(|b| b.to_string()).unwrap_or_default();
        }
    }
    if n.patterns & pat::GRID_ITEM != 0 {
        let r = e.GetCachedPropertyValue(UIA_GridItemRowPropertyId).ok().and_then(|v| i32::try_from(&v).ok());
        let c = e.GetCachedPropertyValue(UIA_GridItemColumnPropertyId).ok().and_then(|v| i32::try_from(&v).ok());
        if let (Some(r), Some(c)) = (r, c) {
            n.grid_item = Some((r, c));
        }
    }
    if let Ok(arr) = e.GetCachedChildren() {
        let len = arr.Length().unwrap_or(0);
        for i in 0..len {
            if let Ok(c) = arr.GetElement(i) {
                n.children.push(convert(&c));
            }
        }
    }
    n
}

/// Finds a cached descendant matching `f` and returns it (live element, cached).
pub fn find_cached(e: &IUIAutomationElement, f: &dyn Fn(&IUIAutomationElement) -> bool) -> Option<IUIAutomationElement> {
    unsafe {
        if f(e) {
            return Some(e.clone());
        }
        let arr = e.GetCachedChildren().ok()?;
        for i in 0..arr.Length().unwrap_or(0) {
            if let Ok(c) = arr.GetElement(i) {
                if let Some(x) = find_cached(&c, f) {
                    return Some(x);
                }
            }
        }
        None
    }
}

/// Every cached descendant matching `f`.
pub fn find_all_cached(e: &IUIAutomationElement, f: &dyn Fn(&IUIAutomationElement) -> bool, out: &mut Vec<IUIAutomationElement>) {
    unsafe {
        if f(e) {
            out.push(e.clone());
        }
        if let Ok(arr) = e.GetCachedChildren() {
            for i in 0..arr.Length().unwrap_or(0) {
                if let Ok(c) = arr.GetElement(i) {
                    find_all_cached(&c, f, out);
                }
            }
        }
    }
}

pub fn cached_name(e: &IUIAutomationElement) -> String {
    unsafe { e.CachedName().map(|b| b.to_string()).unwrap_or_default() }
}

pub fn cached_type(e: &IUIAutomationElement) -> i32 {
    unsafe { e.CachedControlType().map(|c| c.0).unwrap_or(0) }
}

/// Selects or invokes an element (navigation items, menu items).
pub fn activate(e: &IUIAutomationElement) -> bool {
    unsafe {
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
            if p.Select().is_ok() {
                return true;
            }
        }
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) {
            if p.Invoke().is_ok() {
                return true;
            }
        }
        if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId) {
            return p.DoDefaultAction().is_ok();
        }
        false
    }
}

pub fn scroll_pattern(e: &IUIAutomationElement) -> Option<IUIAutomationScrollPattern> {
    unsafe { e.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId).ok() }
}

pub fn expand(e: &IUIAutomationElement) -> bool {
    unsafe {
        match e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId) {
            Ok(p) => {
                let st = p.CurrentExpandCollapseState().unwrap_or(ExpandCollapseState_LeafNode);
                st == ExpandCollapseState_Collapsed && p.Expand().is_ok()
            }
            Err(_) => false,
        }
    }
}

/// Counts nodes, for logging.
pub fn count(n: &Node) -> usize {
    1 + n.children.iter().map(count).sum::<usize>()
}

/// Writes an indented text outline (control type, name, automation id, class) for reading.
pub fn outline(n: &Node, depth: usize, out: &mut String) {
    use std::fmt::Write;
    let _ = writeln!(
        out,
        "{:indent$}{} {:?} id={:?} class={:?} fw={} pat={:#x}{}{}",
        "",
        control_type_name(n.control_type),
        n.name,
        n.automation_id,
        n.class_name,
        n.framework,
        n.patterns,
        n.grid_item.map(|(r, c)| format!(" grid=({r},{c})")).unwrap_or_default(),
        if n.offscreen { " offscreen" } else { "" },
        indent = depth * 2
    );
    for c in &n.children {
        outline(c, depth + 1, out);
    }
}
