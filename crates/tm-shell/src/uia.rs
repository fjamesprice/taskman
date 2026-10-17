//! UI Automation for the Processes list, shaped like the original's DirectUI tree (captured in
//! the first and third elevated runs, `parity-out\...\uia-processes.txt`):
//!
//! ```text
//! Pane "TaskManagerMain" NativeHWNDHost (a Win32 window)
//!   Pane "" TmWindow
//!     Pane "Tables" apptab_tables, class Page
//! Pane "View" TmView
//!   Header "Column header" TmColumnHeader
//!     HeaderItem "CPU 10% Sorted (descending). Press Enter to change sorting." TmColCPUPercent [Invoke]
//!       Edit "10%" HeatMapCumulative
//!   DataGrid "Processes" ScrollViewer/TmScrollViewer [Grid, Table, Scroll]
//!     Group "Apps" TmGroupHeader_Apps
//!       TreeItem "Firefox. 38 instances." "<item flags>:<id>" TmViewItemSelector [SelectionItem, ExpandCollapse]
//!         Pane "Row details" TmViewRow
//!           Pane "Icon" TmRowIcon
//!           Text "Name" TmColFriendlyName (value: the name), Text "<cell>" Text ... [GridItem]
//!         Pane "" clipped
//!           TreeItem ... (the children)
//! ```
//!
//! DirectUI elements expose the Value pattern on everything; so do these. The provider is
//! served by a transparent child window (`TaskmanGridAccess`) that holds the keyboard focus
//! while the list has it, the way the original's DirectUI host window does, so UI Automation's
//! focus lands on the selected row. The provider reads a snapshot (`Model`) the grid refreshes;
//! actions (select, expand, sort, scroll) are queued for the UI thread.

#![allow(non_upper_case_globals)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use windows::core::{implement, w, Interface, BSTR, HRESULT, PCWSTR};
use windows_core::IUnknownImpl;
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::SAFEARRAY;
use windows::Win32::System::Ole::{SafeArrayCreateVector, SafeArrayPutElement};
use windows::Win32::System::Variant::{VARIANT, VT_I4, VT_UNKNOWN};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Posted to the main window when UI Automation queued an action.
pub const WM_APP_UIA: u32 = WM_APP + 5;

#[derive(Clone, Debug)]
pub enum Action {
    Select(String),
    Expand(String, bool),
    /// ScrollItem.ScrollIntoView: make the item's row visible (expanding its parent).
    Reveal(String),
    Sort(String),
    ScrollTo(Option<f32>, Option<f32>),
    Focus,
}

static ACTIONS: Mutex<Vec<Action>> = Mutex::new(Vec::new());

pub fn take_actions() -> Vec<Action> {
    std::mem::take(&mut *ACTIONS.lock().unwrap())
}

#[derive(Clone, Debug, Default)]
pub struct Col {
    pub id: String,
    pub label: String,
    pub name: String,
    pub total: Option<String>,
    pub x0: f32,
    pub x1: f32,
}

#[derive(Clone, Debug, Default)]
pub struct Group {
    pub id: &'static str,
    pub name: String,
    pub items: Vec<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct Item {
    pub key: String,
    pub name: String,
    pub aid: String,
    pub cells: Vec<String>,
    pub children: Vec<usize>,
    pub parent: Option<usize>,
    pub group: Option<usize>,
    pub expandable: bool,
    pub expanded: bool,
    /// Top in content coordinates; NaN when the row isn't laid out (collapsed parent).
    pub y: f32,
    pub h: f32,
}

#[derive(Default)]
pub struct Model {
    pub hwnd: isize,
    /// GridHost's top-left in screen pixels, and the DPI scale.
    pub origin: (f32, f32),
    pub scale: f32,
    pub size: (f32, f32),
    pub header_h: f32,
    pub view: (f32, f32),
    pub scroll: (f32, f32),
    pub content: (f32, f32),
    /// The vertical scroll bar's rectangle (DIPs, GridHost-relative) while it shows.
    pub vbar: Option<(f32, f32, f32, f32)>,
    pub columns: Vec<Col>,
    pub grouped: bool,
    pub groups: Vec<Group>,
    pub items: Vec<Item>,
    pub top: Vec<usize>,
    pub index: HashMap<String, usize>,
    pub selected: Option<usize>,
    pub focused: bool,
    /// Displayed rows in order (for Grid.GetItem).
    pub shown: Vec<usize>,
}

pub type Shared = Arc<Mutex<Model>>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Node {
    /// The DirectUI root of the original's host window (`TmWindow`).
    Host,
    /// The Processes tab's page (`Page` "Tables", apptab_tables).
    Page,
    Root,
    Header,
    HeaderItem(String),
    HeatTotal(String),
    Grid,
    Group(&'static str),
    Item(String),
    Details(String),
    Icon(String),
    Cell(String, usize),
    Clipped(String),
    /// The common-control scroll bar (CCVScrollBar), the grid's first child while it shows.
    VScroll,
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    ISelectionItemProvider,
    IExpandCollapseProvider,
    IInvokeProvider,
    IValueProvider,
    IGridItemProvider,
    IGridProvider,
    ITableProvider,
    IScrollProvider,
    ISelectionProvider,
    IScrollItemProvider,
    ITableItemProvider
)]
struct Provider {
    node: Node,
    model: Shared,
}

fn queue(a: Action, hwnd: isize) {
    ACTIONS.lock().unwrap().push(a);
    unsafe {
        let main = GetAncestor(HWND(hwnd as *mut _), GA_ROOT);
        let _ = PostMessageW(Some(main), WM_APP_UIA, WPARAM(0), LPARAM(0));
    }
}

fn provider(node: Node, model: &Shared) -> IRawElementProviderSimple {
    Provider { node, model: model.clone() }.into()
}

fn fragment(node: Node, model: &Shared) -> IRawElementProviderFragment {
    provider(node, model).cast().unwrap()
}

fn not_available<T>() -> windows::core::Result<T> {
    Err(windows::core::Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32)))
}

impl Model {
    fn item(&self, key: &str) -> Option<&Item> {
        self.index.get(key).and_then(|&i| self.items.get(i))
    }

    fn children(&self, n: &Node) -> Vec<Node> {
        match n {
            Node::Host => vec![Node::Page],
            Node::Page => vec![Node::Root],
            Node::Root => vec![Node::Header, Node::Grid],
            Node::Header => self.columns.iter().map(|c| Node::HeaderItem(c.id.clone())).collect(),
            Node::HeaderItem(id) => self.columns.iter().filter(|c| &c.id == id && c.total.is_some()).map(|c| Node::HeatTotal(c.id.clone())).collect(),
            Node::Grid => {
                let mut v = if self.vbar.is_some() { vec![Node::VScroll] } else { Vec::new() };
                if self.grouped {
                    v.extend(self.groups.iter().map(|g| Node::Group(g.id)));
                } else {
                    v.extend(self.top.iter().map(|&i| Node::Item(self.items[i].key.clone())));
                }
                v
            }
            Node::Group(id) => self.groups.iter().find(|g| g.id == *id).map(|g| g.items.iter().map(|&i| Node::Item(self.items[i].key.clone())).collect()).unwrap_or_default(),
            Node::Item(k) => match self.item(k) {
                Some(it) if it.expandable => vec![Node::Details(k.clone()), Node::Clipped(k.clone())],
                Some(_) => vec![Node::Details(k.clone())],
                None => vec![],
            },
            Node::Details(k) => {
                let mut v = vec![Node::Icon(k.clone())];
                v.extend((0..self.columns.len()).map(|c| Node::Cell(k.clone(), c)));
                v
            }
            Node::Clipped(k) => self.item(k).map(|it| it.children.iter().map(|&i| Node::Item(self.items[i].key.clone())).collect()).unwrap_or_default(),
            Node::HeatTotal(_) | Node::Icon(_) | Node::Cell(..) | Node::VScroll => vec![],
        }
    }

    fn parent(&self, n: &Node) -> Option<Node> {
        Some(match n {
            Node::Host => return None,
            Node::Page => Node::Host,
            Node::Root => Node::Page,
            Node::Header | Node::Grid => Node::Root,
            Node::HeaderItem(_) => Node::Header,
            Node::HeatTotal(id) => Node::HeaderItem(id.clone()),
            Node::Group(_) | Node::VScroll => Node::Grid,
            Node::Item(k) => {
                let it = self.item(k)?;
                match (it.parent, it.group) {
                    (Some(p), _) => Node::Clipped(self.items[p].key.clone()),
                    (None, Some(g)) if self.grouped => Node::Group(self.groups[g].id),
                    _ => Node::Grid,
                }
            }
            Node::Details(k) | Node::Clipped(k) => Node::Item(k.clone()),
            Node::Icon(k) | Node::Cell(k, _) => Node::Details(k.clone()),
        })
    }

    fn exists(&self, n: &Node) -> bool {
        match n {
            Node::Item(k) | Node::Details(k) | Node::Clipped(k) | Node::Icon(k) => self.index.contains_key(k),
            Node::Cell(k, c) => self.index.contains_key(k) && *c < self.columns.len(),
            Node::HeaderItem(id) | Node::HeatTotal(id) => self.columns.iter().any(|c| &c.id == id),
            Node::Group(id) => self.grouped && self.groups.iter().any(|g| g.id == *id),
            Node::VScroll => self.vbar.is_some(),
            _ => true,
        }
    }

    /// Rectangle in DIPs relative to GridHost; None when not laid out.
    fn rect_dip(&self, n: &Node) -> Option<(f32, f32, f32, f32)> {
        let top = self.header_h + 1.0;
        let row = |k: &str| -> Option<(f32, f32)> {
            let it = self.item(k)?;
            (!it.y.is_nan()).then(|| (top + it.y - self.scroll.1, it.h))
        };
        Some(match n {
            Node::Host | Node::Page | Node::Root => (0.0, 0.0, self.size.0, self.size.1),
            Node::Header => (0.0, 0.0, self.size.0, self.header_h),
            Node::HeaderItem(id) | Node::HeatTotal(id) => {
                let c = self.columns.iter().find(|c| &c.id == id)?;
                let (x0, x1) = (c.x0 - self.scroll.0, c.x1 - self.scroll.0);
                if matches!(n, Node::HeatTotal(_)) {
                    (x0, 4.0, x1, 26.0)
                } else {
                    (x0, 0.0, x1, self.header_h)
                }
            }
            Node::Grid => (0.0, top, self.view.0, top + self.view.1),
            Node::VScroll => self.vbar?,
            Node::Group(id) => {
                let g = self.groups.iter().find(|g| g.id == *id)?;
                let first = g.items.first().and_then(|&i| row(&self.items[i].key))?;
                let last = g.items.iter().rev().filter_map(|&i| row(&self.items[i].key)).next().unwrap_or(first);
                (0.0, first.0 - 38.0, self.view.0, last.0 + last.1)
            }
            Node::Item(k) | Node::Details(k) => {
                let (y, h) = row(k)?;
                (0.0, y, self.view.0, y + h)
            }
            Node::Clipped(k) => {
                let it = self.item(k)?;
                let first = it.children.first().and_then(|&i| row(&self.items[i].key))?;
                let last = it.children.iter().rev().filter_map(|&i| row(&self.items[i].key)).next().unwrap_or(first);
                (0.0, first.0, self.view.0, last.0 + last.1)
            }
            Node::Icon(k) => {
                let (y, h) = row(k)?;
                let x = 37.0 - self.scroll.0;
                (x, y + (h - 16.0) / 2.0, x + 16.0, y + (h + 16.0) / 2.0)
            }
            Node::Cell(k, c) => {
                let (y, h) = row(k)?;
                let col = self.columns.get(*c)?;
                (col.x0 - self.scroll.0, y, col.x1 - self.scroll.0, y + h)
            }
        })
    }

    fn screen_rect(&self, n: &Node) -> UiaRect {
        let Some((l, t, r, b)) = self.rect_dip(n) else { return UiaRect::default() };
        let s = self.scale;
        UiaRect { left: (self.origin.0 + l * s) as f64, top: (self.origin.1 + t * s) as f64, width: ((r - l) * s).max(0.0) as f64, height: ((b - t) * s).max(0.0) as f64 }
    }

    fn offscreen(&self, n: &Node) -> bool {
        let Some((l, t, r, b)) = self.rect_dip(n) else { return true };
        let top = self.header_h + 1.0;
        match n {
            Node::Host | Node::Page | Node::Root | Node::Header | Node::HeaderItem(_) | Node::HeatTotal(_) | Node::Grid => r <= 0.0 || l >= self.size.0,
            _ => b <= top || t >= top + self.view.1 || r <= 0.0 || l >= self.view.0,
        }
    }
}

impl Provider_Impl {
    fn with<R>(&self, f: impl FnOnce(&Model) -> R) -> R {
        f(&self.model.lock().unwrap())
    }

    fn item_key(&self) -> Option<&str> {
        match &self.node {
            Node::Item(k) => Some(k),
            _ => None,
        }
    }
}

impl IRawElementProviderSimple_Impl for Provider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(ProviderOptions_ServerSideProvider)
    }

    fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> windows::core::Result<windows::core::IUnknown> {
        let me: IRawElementProviderSimple = self.to_interface();
        // Patterns as the original's DirectUI elements report them: Value everywhere but the
        // scroll bar, ScrollItem on everything inside the list, Grid on the selected item (its
        // cells), TableItem on cells, Selection on the list.
        let selected = matches!(&self.node, Node::Item(k) if self.with(|m| m.selected.and_then(|i| m.items.get(i)).is_some_and(|it| &it.key == k)));
        let ok = match (&self.node, id) {
            (Node::VScroll, _) => false,
            (_, UIA_ValuePatternId) => true,
            (Node::Item(_), UIA_SelectionItemPatternId | UIA_ExpandCollapsePatternId) => true,
            (Node::Item(_), UIA_GridPatternId) => selected,
            (Node::HeaderItem(_), UIA_InvokePatternId) => true,
            (Node::Grid, UIA_GridPatternId | UIA_TablePatternId | UIA_ScrollPatternId | UIA_SelectionPatternId) => true,
            (Node::Cell(..), UIA_GridItemPatternId | UIA_TableItemPatternId) => true,
            (Node::Group(_) | Node::Item(_) | Node::Details(_) | Node::Icon(_) | Node::Cell(..) | Node::Clipped(_), UIA_ScrollItemPatternId) => true,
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
        if !m.exists(&self.node) {
            return Ok(VARIANT::default());
        }
        let ct = |c: UIA_CONTROLTYPE_ID| VARIANT::from(c.0);
        let s = |t: &str| VARIANT::from(BSTR::from(t));
        let n = &self.node;
        Ok(match id {
            UIA_ControlTypePropertyId => match n {
                Node::Host | Node::Page | Node::Root | Node::Details(_) | Node::Icon(_) | Node::Clipped(_) | Node::VScroll => ct(UIA_PaneControlTypeId),
                Node::Header => ct(UIA_HeaderControlTypeId),
                Node::HeaderItem(_) => ct(UIA_HeaderItemControlTypeId),
                Node::HeatTotal(_) => ct(UIA_EditControlTypeId),
                Node::Grid => ct(UIA_DataGridControlTypeId),
                Node::Group(_) => ct(UIA_GroupControlTypeId),
                Node::Item(_) => ct(UIA_TreeItemControlTypeId),
                Node::Cell(..) => ct(UIA_TextControlTypeId),
            },
            UIA_NamePropertyId => match n {
                Node::Host => s(""),
                // observed name of the original's page element
                Node::Page => s("Tables"),
                Node::Root => s("View"),
                Node::Header => s(tm_res::mui(37223)),
                Node::HeaderItem(id) => s(&m.columns.iter().find(|c| &c.id == id).map(|c| c.name.clone()).unwrap_or_default()),
                Node::HeatTotal(id) => s(&m.columns.iter().find(|c| &c.id == id).and_then(|c| c.total.clone()).unwrap_or_default()),
                // Observed "Processes" (the page title), not the UIFILE default 37208.
                Node::Grid => s(tm_res::s("ProcessesPage_TitleString/Text")),
                Node::Group(id) => s(&m.groups.iter().find(|g| g.id == *id).map(|g| g.name.clone()).unwrap_or_default()),
                Node::Item(k) => s(&m.item(k).map(|i| i.name.clone()).unwrap_or_default()),
                Node::Details(_) => s(tm_res::mui(37201)),
                Node::Icon(_) => s("Icon"),
                Node::Clipped(_) => s(""),
                Node::VScroll => s("Vertical"),
                Node::Cell(k, c) => {
                    if *c == 0 {
                        s(m.columns.first().map(|c| c.label.as_str()).unwrap_or(""))
                    } else {
                        s(m.item(k).and_then(|i| i.cells.get(*c)).map(String::as_str).unwrap_or(""))
                    }
                }
            },
            UIA_AutomationIdPropertyId => match n {
                Node::Host => s(""),
                Node::Page => s("apptab_tables"),
                Node::Root => s("TmAppPageViewWithNpu"),
                Node::Header => s("TmColumnHeader"),
                Node::HeaderItem(id) => s(id),
                Node::HeatTotal(_) => s("HeatMapCumulative"),
                Node::Grid => s("ScrollViewer"),
                Node::Group(id) => s(id),
                Node::Item(k) => s(&m.item(k).map(|i| i.aid.clone()).unwrap_or_default()),
                Node::Details(_) => s("TmViewRow"),
                Node::Icon(_) => s("TmRowIcon"),
                Node::Clipped(_) => s("clipped"),
                Node::VScroll => s("VerticalScrollBar"),
                Node::Cell(_, c) => s(match (*c, m.columns.get(*c).map(|x| x.id.as_str())) {
                    (0, Some(id)) => id,
                    (_, Some("TmColAppStatus")) => "TmColAppStatusText",
                    _ => "Text",
                }),
            },
            UIA_ClassNamePropertyId => s(match n {
                Node::Host => "TmWindow",
                Node::Page => "Page",
                Node::Root => "TmView",
                Node::Header => "TmColumnHeader",
                Node::HeaderItem(_) => "TmColHeaderItem",
                Node::Grid => "TmScrollViewer",
                Node::Group(_) => "TmGroupHeader",
                Node::Item(_) => "TmViewItemSelector",
                Node::Cell(..) => "TmRowTextElement",
                Node::VScroll => "CCVScrollBar",
                _ => "Element",
            }),
            UIA_FrameworkIdPropertyId => s("DirectUI"),
            // observed: the row's layout panes are raw-view only, so in the control view a
            // TreeItem's children are its cells and then its child items
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId => VARIANT::from(!matches!(n, Node::Host | Node::Page | Node::Root | Node::Details(_) | Node::Icon(_) | Node::Clipped(_))),
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(matches!(n, Node::Item(_) | Node::HeaderItem(_) | Node::Grid)),
            UIA_HasKeyboardFocusPropertyId => VARIANT::from(m.focused && matches!(n, Node::Item(k) if m.selected.and_then(|i| m.items.get(i)).is_some_and(|it| &it.key == k))),
            UIA_IsOffscreenPropertyId => VARIANT::from(m.offscreen(n)),
            UIA_IsEnabledPropertyId => VARIANT::from(true),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        if self.node == Node::Host {
            let h = self.with(|m| m.hwnd);
            unsafe { UiaHostProviderFromHwnd(HWND(h as *mut _)) }
        } else {
            Err(windows::core::Error::empty())
        }
    }
}

impl IRawElementProviderFragment_Impl for Provider_Impl {
    fn Navigate(&self, dir: NavigateDirection) -> windows::core::Result<IRawElementProviderFragment> {
        let m = self.model.lock().unwrap();
        let n = &self.node;
        let target = match dir {
            NavigateDirection_Parent => m.parent(n),
            NavigateDirection_FirstChild => m.children(n).into_iter().next(),
            NavigateDirection_LastChild => m.children(n).into_iter().last(),
            NavigateDirection_NextSibling | NavigateDirection_PreviousSibling => m.parent(n).and_then(|p| {
                let sib = m.children(&p);
                let i = sib.iter().position(|x| x == n)?;
                if dir == NavigateDirection_NextSibling {
                    sib.get(i + 1).cloned()
                } else {
                    i.checked_sub(1).and_then(|j| sib.get(j).cloned())
                }
            }),
            _ => None,
        };
        drop(m);
        match target {
            Some(t) => Ok(fragment(t, &self.model)),
            None => Err(windows::core::Error::empty()),
        }
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        self.node.hash(&mut h);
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
        Ok(self.with(|m| m.screen_rect(&self.node)))
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> windows::core::Result<()> {
        let h = self.with(|m| m.hwnd);
        if let Some(k) = self.item_key() {
            queue(Action::Select(k.to_string()), h);
        }
        queue(Action::Focus, h);
        Ok(())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        provider(Node::Host, &self.model).cast()
    }
}

impl IRawElementProviderFragmentRoot_Impl for Provider_Impl {
    fn ElementProviderFromPoint(&self, x: f64, y: f64) -> windows::core::Result<IRawElementProviderFragment> {
        let m = self.model.lock().unwrap();
        let s = m.scale.max(0.1) as f64;
        let (dx, dy) = (((x - m.origin.0 as f64) / s) as f32, ((y - m.origin.1 as f64) / s) as f32);
        let mut node = Node::Root;
        if dy < m.header_h {
            if let Some(c) = m.columns.iter().find(|c| dx >= c.x0 - m.scroll.0 && dx < c.x1 - m.scroll.0) {
                node = Node::HeaderItem(c.id.clone());
            }
        } else if let Some(&i) = m.shown.iter().find(|&&i| {
            let it = &m.items[i];
            let t = m.header_h + 1.0 + it.y - m.scroll.1;
            dy >= t && dy < t + it.h
        }) {
            let k = m.items[i].key.clone();
            node = match m.columns.iter().position(|c| dx >= c.x0 - m.scroll.0 && dx < c.x1 - m.scroll.0) {
                Some(c) => Node::Cell(k, c),
                None => Node::Item(k),
            };
        } else {
            node = Node::Grid;
        }
        drop(m);
        Ok(fragment(node, &self.model))
    }

    fn GetFocus(&self) -> windows::core::Result<IRawElementProviderFragment> {
        let key = self.with(|m| if m.focused { m.selected.and_then(|i| m.items.get(i)).map(|it| it.key.clone()) } else { None });
        match key {
            Some(k) => Ok(fragment(Node::Item(k), &self.model)),
            None => Err(windows::core::Error::empty()),
        }
    }
}

impl ISelectionItemProvider_Impl for Provider_Impl {
    fn Select(&self) -> windows::core::Result<()> {
        let h = self.with(|m| m.hwnd);
        match self.item_key() {
            Some(k) => {
                queue(Action::Select(k.to_string()), h);
                Ok(())
            }
            None => not_available(),
        }
    }
    fn AddToSelection(&self) -> windows::core::Result<()> {
        self.Select()
    }
    fn RemoveFromSelection(&self) -> windows::core::Result<()> {
        Ok(())
    }
    fn IsSelected(&self) -> windows::core::Result<windows::core::BOOL> {
        Ok(self.with(|m| matches!(&self.node, Node::Item(k) if m.selected.and_then(|i| m.items.get(i)).is_some_and(|it| &it.key == k))).into())
    }
    fn SelectionContainer(&self) -> windows::core::Result<IRawElementProviderSimple> {
        Ok(provider(Node::Grid, &self.model))
    }
}

impl IExpandCollapseProvider_Impl for Provider_Impl {
    fn Expand(&self) -> windows::core::Result<()> {
        let h = self.with(|m| m.hwnd);
        if let Some(k) = self.item_key() {
            queue(Action::Expand(k.to_string(), true), h);
        }
        Ok(())
    }
    fn Collapse(&self) -> windows::core::Result<()> {
        let h = self.with(|m| m.hwnd);
        if let Some(k) = self.item_key() {
            queue(Action::Expand(k.to_string(), false), h);
        }
        Ok(())
    }
    fn ExpandCollapseState(&self) -> windows::core::Result<ExpandCollapseState> {
        Ok(self.with(|m| match self.item_key().and_then(|k| m.item(k)) {
            Some(it) if !it.expandable => ExpandCollapseState_LeafNode,
            Some(it) if it.expanded => ExpandCollapseState_Expanded,
            Some(_) => ExpandCollapseState_Collapsed,
            None => ExpandCollapseState_LeafNode,
        }))
    }
}

impl IInvokeProvider_Impl for Provider_Impl {
    fn Invoke(&self) -> windows::core::Result<()> {
        let h = self.with(|m| m.hwnd);
        if let Node::HeaderItem(id) = &self.node {
            queue(Action::Sort(id.clone()), h);
        }
        Ok(())
    }
}

impl IValueProvider_Impl for Provider_Impl {
    fn SetValue(&self, _val: &PCWSTR) -> windows::core::Result<()> {
        Err(windows::core::Error::from_hresult(HRESULT(UIA_E_INVALIDOPERATION as i32)))
    }
    fn Value(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from(self.with(|m| match &self.node {
            Node::Cell(k, c) => m.item(k).and_then(|i| i.cells.get(*c)).cloned().unwrap_or_default(),
            Node::HeatTotal(id) => m.columns.iter().find(|c| &c.id == id).and_then(|c| c.total.clone()).unwrap_or_default(),
            _ => String::new(),
        })))
    }
    fn IsReadOnly(&self) -> windows::core::Result<windows::core::BOOL> {
        Ok(true.into())
    }
}

impl IGridItemProvider_Impl for Provider_Impl {
    fn Row(&self) -> windows::core::Result<i32> {
        Ok(0)
    }
    fn Column(&self) -> windows::core::Result<i32> {
        Ok(match &self.node {
            Node::Cell(_, c) => *c as i32,
            _ => 0,
        })
    }
    fn RowSpan(&self) -> windows::core::Result<i32> {
        Ok(1)
    }
    fn ColumnSpan(&self) -> windows::core::Result<i32> {
        Ok(1)
    }
    fn ContainingGrid(&self) -> windows::core::Result<IRawElementProviderSimple> {
        match &self.node {
            Node::Cell(k, _) => Ok(provider(Node::Item(k.clone()), &self.model)),
            _ => Ok(provider(Node::Grid, &self.model)),
        }
    }
}

impl IGridProvider_Impl for Provider_Impl {
    fn GetItem(&self, row: i32, column: i32) -> windows::core::Result<IRawElementProviderSimple> {
        if let Node::Item(k) = &self.node {
            return if row == 0 && (0..self.with(|m| m.columns.len() as i32)).contains(&column) {
                Ok(provider(Node::Cell(k.clone(), column as usize), &self.model))
            } else {
                Err(windows::core::Error::from_hresult(E_INVALIDARG))
            };
        }
        let key = self.with(|m| m.shown.get(row.max(0) as usize).map(|&i| m.items[i].key.clone()));
        match key {
            Some(k) => Ok(provider(Node::Cell(k, column.max(0) as usize), &self.model)),
            None => Err(windows::core::Error::from_hresult(E_INVALIDARG)),
        }
    }
    fn RowCount(&self) -> windows::core::Result<i32> {
        if let Node::Item(_) = &self.node {
            return Ok(1);
        }
        Ok(self.with(|m| m.shown.len() as i32))
    }
    fn ColumnCount(&self) -> windows::core::Result<i32> {
        Ok(self.with(|m| m.columns.len() as i32))
    }
}

impl ITableProvider_Impl for Provider_Impl {
    fn GetRowHeaders(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn GetColumnHeaders(&self) -> windows::core::Result<*mut SAFEARRAY> {
        let ids: Vec<String> = self.with(|m| m.columns.iter().map(|c| c.id.clone()).collect());
        unsafe {
            let sa = SafeArrayCreateVector(VT_UNKNOWN, 0, ids.len() as u32);
            for (i, id) in ids.into_iter().enumerate() {
                let p: windows::core::IUnknown = provider(Node::HeaderItem(id), &self.model).cast()?;
                SafeArrayPutElement(sa, &(i as i32), p.as_raw())?;
            }
            Ok(sa)
        }
    }
    fn RowOrColumnMajor(&self) -> windows::core::Result<RowOrColumnMajor> {
        Ok(RowOrColumnMajor_RowMajor)
    }
}

impl IScrollProvider_Impl for Provider_Impl {
    fn Scroll(&self, h: ScrollAmount, v: ScrollAmount) -> windows::core::Result<()> {
        let (hwnd, sx, sy, vw, vh) = self.with(|m| (m.hwnd, m.scroll.0, m.scroll.1, m.view.0, m.view.1));
        let step = |a: ScrollAmount, pos: f32, page: f32, line: f32| match a {
            ScrollAmount_LargeIncrement => Some(pos + page),
            ScrollAmount_LargeDecrement => Some(pos - page),
            ScrollAmount_SmallIncrement => Some(pos + line),
            ScrollAmount_SmallDecrement => Some(pos - line),
            _ => None,
        };
        queue(Action::ScrollTo(step(h, sx, vw, 20.0), step(v, sy, vh, 28.0)), hwnd);
        Ok(())
    }
    fn SetScrollPercent(&self, hp: f64, vp: f64) -> windows::core::Result<()> {
        let (hwnd, cw, ch, vw, vh) = self.with(|m| (m.hwnd, m.content.0, m.content.1, m.view.0, m.view.1));
        let f = |p: f64, c: f32, v: f32| (p >= 0.0).then(|| (p as f32 / 100.0) * (c - v).max(0.0));
        queue(Action::ScrollTo(f(hp, cw, vw), f(vp, ch, vh)), hwnd);
        Ok(())
    }
    fn HorizontalScrollPercent(&self) -> windows::core::Result<f64> {
        Ok(self.with(|m| if m.content.0 > m.view.0 { (m.scroll.0 / (m.content.0 - m.view.0) * 100.0) as f64 } else { UIA_ScrollPatternNoScroll }))
    }
    fn VerticalScrollPercent(&self) -> windows::core::Result<f64> {
        Ok(self.with(|m| if m.content.1 > m.view.1 { (m.scroll.1 / (m.content.1 - m.view.1) * 100.0) as f64 } else { UIA_ScrollPatternNoScroll }))
    }
    fn HorizontalViewSize(&self) -> windows::core::Result<f64> {
        Ok(self.with(|m| if m.content.0 > 0.0 { (m.view.0 / m.content.0 * 100.0).min(100.0) as f64 } else { 100.0 }))
    }
    fn VerticalViewSize(&self) -> windows::core::Result<f64> {
        Ok(self.with(|m| if m.content.1 > 0.0 { (m.view.1 / m.content.1 * 100.0).min(100.0) as f64 } else { 100.0 }))
    }
    fn HorizontallyScrollable(&self) -> windows::core::Result<windows::core::BOOL> {
        Ok(self.with(|m| m.content.0 > m.view.0).into())
    }
    fn VerticallyScrollable(&self) -> windows::core::Result<windows::core::BOOL> {
        Ok(self.with(|m| m.content.1 > m.view.1).into())
    }
}

impl ISelectionProvider_Impl for Provider_Impl {
    fn GetSelection(&self) -> windows::core::Result<*mut SAFEARRAY> {
        let key = self.with(|m| m.selected.and_then(|i| m.items.get(i)).map(|it| it.key.clone()));
        unsafe {
            let sa = SafeArrayCreateVector(VT_UNKNOWN, 0, key.is_some() as u32);
            if let Some(k) = key {
                let p: windows::core::IUnknown = provider(Node::Item(k), &self.model).cast()?;
                SafeArrayPutElement(sa, &0i32, p.as_raw())?;
            }
            Ok(sa)
        }
    }
    fn CanSelectMultiple(&self) -> windows::core::Result<windows::core::BOOL> {
        Ok(false.into())
    }
    fn IsSelectionRequired(&self) -> windows::core::Result<windows::core::BOOL> {
        Ok(false.into())
    }
}

impl IScrollItemProvider_Impl for Provider_Impl {
    fn ScrollIntoView(&self) -> windows::core::Result<()> {
        let key = match &self.node {
            Node::Item(k) | Node::Details(k) | Node::Icon(k) | Node::Cell(k, _) | Node::Clipped(k) => Some(k.clone()),
            Node::Group(id) => self.with(|m| m.groups.iter().find(|g| g.id == *id).and_then(|g| g.items.first()).map(|&i| m.items[i].key.clone())),
            _ => None,
        };
        let h = self.with(|m| m.hwnd);
        if let Some(k) = key {
            queue(Action::Reveal(k), h);
        }
        Ok(())
    }
}

impl ITableItemProvider_Impl for Provider_Impl {
    fn GetRowHeaderItems(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }
    fn GetColumnHeaderItems(&self) -> windows::core::Result<*mut SAFEARRAY> {
        let id = match &self.node {
            Node::Cell(_, c) => self.with(|m| m.columns.get(*c).map(|col| col.id.clone())),
            _ => None,
        };
        unsafe {
            let sa = SafeArrayCreateVector(VT_UNKNOWN, 0, id.is_some() as u32);
            if let Some(id) = id {
                let p: windows::core::IUnknown = provider(Node::HeaderItem(id), &self.model).cast()?;
                SafeArrayPutElement(sa, &0i32, p.as_raw())?;
            }
            Ok(sa)
        }
    }
}

// ---- the access window -----------------------------------------------------------------------

/// The `NativeHWNDHost` wrapper: invisible and transparent to the mouse.
unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

thread_local! {
    static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The transparent window that holds the list's keyboard focus and serves its provider.
pub struct Access {
    pub hwnd: HWND,
    pub model: Shared,
    root: IRawElementProviderSimple,
}

/// Posted to the main window for key presses in the access window (WPARAM = virtual key).
pub const WM_APP_GRID_KEY: u32 = WM_APP + 6;
/// Posted to the main window when the access window gains (WPARAM 1) or loses (0) focus.
pub const WM_APP_GRID_FOCUS: u32 = WM_APP + 7;
/// Mouse wheel delivered to the focused access window (WPARAM/LPARAM of WM_MOUSEWHEEL; the
/// high bit of WPARAM's low word set for WM_MOUSEHWHEEL).
pub const WM_APP_GRID_WHEEL: u32 = WM_APP + 8;

impl Access {
    pub fn new(main: HWND) -> windows::core::Result<Self> {
        unsafe {
            let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            if !REGISTERED.with(|c| c.get()) {
                let wc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(access_proc), hInstance: hinst.into(), lpszClassName: w!("TaskmanGridAccess"), ..Default::default() };
                RegisterClassExW(&wc);
                let hc = WNDCLASSEXW { cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32, lpfnWndProc: Some(host_proc), hInstance: hinst.into(), lpszClassName: w!("NativeHWNDHost"), ..Default::default() };
                RegisterClassExW(&hc);
                REGISTERED.with(|c| c.set(true));
            }
            // Layered with alpha 0 and WS_EX_TRANSPARENT: invisible and never under the mouse,
            // so pointer input goes on to the XAML list beneath it.
            // The original's DirectUI content lives in a `NativeHWNDHost` window named
            // "TaskManagerMain"; automation clients see it as the list's parent pane.
            let host = CreateWindowExW(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE, w!("NativeHWNDHost"), w!("TaskManagerMain"), WS_CHILD | WS_VISIBLE, 0, 0, 0, 0, Some(main), None, Some(hinst.into()), None)?;
            let _ = SetLayeredWindowAttributes(host, COLORREF(0), 0, LWA_ALPHA);
            let hwnd = CreateWindowExW(WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE, w!("TaskmanGridAccess"), w!("Processes"), WS_CHILD | WS_VISIBLE, 0, 0, 0, 0, Some(host), None, Some(hinst.into()), None)?;
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 0, LWA_ALPHA);
            let model: Shared = Arc::new(Mutex::new(Model { hwnd: hwnd.0 as isize, scale: 1.0, ..Default::default() }));
            let root = provider(Node::Host, &model);
            let raw = Box::into_raw(Box::new(root.clone()));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            Ok(Access { hwnd, model, root })
        }
    }

    pub fn place(&self, r: RECT, visible: bool) {
        unsafe {
            let flags = SWP_NOACTIVATE | if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
            let host = GetParent(self.hwnd).unwrap_or_default();
            let _ = SetWindowPos(host, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, flags);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOP), 0, 0, r.right - r.left, r.bottom - r.top, flags);
        }
    }

    pub fn focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.hwnd));
        }
    }

    pub fn has_focus(&self) -> bool {
        unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == self.hwnd }
    }

    pub fn listening() -> bool {
        unsafe { UiaClientsAreListening().as_bool() }
    }

    /// The selection moved: ElementSelected, and a focus change while the list has focus.
    pub fn selection_changed(&self, key: &str, focused: bool) {
        if !Self::listening() {
            return;
        }
        let p = provider(Node::Item(key.to_string()), &self.model);
        unsafe {
            let _ = UiaRaiseAutomationEvent(&p, UIA_SelectionItem_ElementSelectedEventId);
            if focused {
                let _ = UiaRaiseAutomationEvent(&p, UIA_AutomationFocusChangedEventId);
            }
        }
    }

    pub fn expand_changed(&self, key: &str, expanded: bool) {
        if !Self::listening() {
            return;
        }
        let p = provider(Node::Item(key.to_string()), &self.model);
        let (old, new) = if expanded { (ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded) } else { (ExpandCollapseState_Expanded, ExpandCollapseState_Collapsed) };
        unsafe {
            let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_ExpandCollapseExpandCollapseStatePropertyId, &VARIANT::from(old.0), &VARIANT::from(new.0));
        }
    }

    /// The rows changed (refresh, sort, filter, expand).
    pub fn structure_changed(&self) {
        if !Self::listening() {
            return;
        }
        let p = provider(Node::Grid, &self.model);
        let frag: IRawElementProviderFragment = p.cast().unwrap();
        unsafe {
            if let Ok(sa) = frag.GetRuntimeId() {
                let mut id = [UiaAppendRuntimeId as i32, 0];
                let _ = windows::Win32::System::Ole::SafeArrayGetElement(sa, &1, &mut id[1] as *mut i32 as *mut _);
                let _ = windows::Win32::System::Ole::SafeArrayDestroy(sa);
                let _ = UiaRaiseStructureChangedEvent(&p, StructureChangeType_ChildrenInvalidated, id.as_mut_ptr(), 2);
            }
        }
        let _ = &self.root;
    }
}

impl Drop for Access {
    fn drop(&mut self) {
        unsafe {
            let raw = SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0) as *mut IRawElementProviderSimple;
            let _ = UiaReturnRawElementProvider(self.hwnd, WPARAM(0), LPARAM(0), None::<&IRawElementProviderSimple>);
            let _ = DestroyWindow(self.hwnd);
            if !raw.is_null() {
                drop(Box::from_raw(raw));
            }
        }
    }
}

unsafe extern "system" fn access_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_GETOBJECT if lp.0 as i32 == UiaRootObjectId => {
                let raw = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const IRawElementProviderSimple;
                if raw.is_null() {
                    return DefWindowProcW(hwnd, msg, wp, lp);
                }
                UiaReturnRawElementProvider(hwnd, wp, lp, &*raw)
            }
            WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let main = GetAncestor(hwnd, GA_ROOT);
                let _ = PostMessageW(Some(main), WM_APP_GRID_KEY, wp, LPARAM(0));
                LRESULT(0)
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                let main = GetAncestor(hwnd, GA_ROOT);
                let _ = PostMessageW(Some(main), WM_APP_GRID_FOCUS, WPARAM((msg == WM_SETFOCUS) as usize), LPARAM(0));
                LRESULT(0)
            }
            WM_GETDLGCODE => LRESULT((DLGC_WANTARROWS | DLGC_WANTCHARS) as isize),
            // With "scroll inactive windows" off the wheel goes to the focus window.
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let main = GetAncestor(hwnd, GA_ROOT);
                let h = if msg == WM_MOUSEHWHEEL { 0x8000 } else { 0 };
                let _ = PostMessageW(Some(main), WM_APP_GRID_WHEEL, WPARAM((wp.0 & !0x8000) | h), lp);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}
