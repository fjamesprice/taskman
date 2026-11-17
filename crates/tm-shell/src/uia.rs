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
//! served by the original's window chain (`duihost`): a `NativeHWNDHost` named
//! "TaskManagerMain" (accessible name "Task Manager"), and in it a `DirectUIHWND` that holds the
//! keyboard focus while the list has it, the way the original's DirectUI host window does, so UI
//! Automation's focus lands on the selected row. The list's scroll bars are SCROLLBAR controls
//! in `CtrlNotifySink` windows under it, hosted by the scroll-bar elements (an HWND override)
//! as DirectUI hosts its `CCVScrollBar`. The host is layered and its window region is the
//! scroll bars, so the XAML-drawn list shows everywhere else. The provider reads a snapshot
//! (`Model`) the grid refreshes; actions (select, expand, sort, scroll) are queued for the UI
//! thread. Checked against the original with `tm-parity uia` (native UI Automation; the .NET
//! client skips the scroll bars' and the Details list's proxies).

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
    /// SetFocus on an item: the keyboard focus leaves the header for the rows (observed on
    /// App history: the original's item then has the focus and the header loses its box).
    FocusRows,
    /// The App history page's "Delete usage history" (`ResetUsageData`) was invoked.
    ResetUsage,
}

/// Queued actions with the host window of the grid they are for (Processes or Users).
static ACTIONS: Mutex<Vec<(isize, Action)>> = Mutex::new(Vec::new());

pub fn take_actions() -> Vec<(isize, Action)> {
    std::mem::take(&mut *ACTIONS.lock().unwrap())
}

#[derive(Clone, Debug, Default)]
pub struct Col {
    pub id: String,
    pub label: String,
    pub name: String,
    pub total: Option<String>,
    /// The header item's help text (the column's tooltip string, `ColumnDef::tooltip`).
    pub help: String,
    pub x0: f32,
    pub x1: f32,
}

#[derive(Clone, Debug, Default)]
pub struct Group {
    pub id: &'static str,
    pub name: String,
    /// The header's text with the count ("Apps (15)"), its Value.
    pub value: String,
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
    /// Index among the displayed rows (GridItem.Row of its cells).
    pub row: usize,
    /// Name and help text of the Status cell's icon (efficiency leaf or suspended pause), when
    /// the row shows one.
    pub status_icon: Option<(String, String)>,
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
    /// The scroll bars' rectangles (screen pixels) while they show, and their windows.
    pub vbar: Option<RECT>,
    pub hbar: Option<RECT>,
    pub vbar_hwnd: isize,
    pub hbar_hwnd: isize,
    pub columns: Vec<Col>,
    /// The Users page's list (`userstab_tables`, `TmUsersPageViewWithNpu`, DataGrid "Users"),
    /// whose child rows are drawn at their user's indent.
    pub users: bool,
    /// The Startup apps list (`startuptab_tables`, `TmStartupPageView`, DataGrid "Startup").
    pub startup: bool,
    /// The height above GridHost that the original's page covers too (the Startup apps page's
    /// "Last BIOS time" line), and that line's label and value.
    pub band: f32,
    pub bios: Option<(String, String)>,
    /// The App history list (`apphistorytab_tables`, `TmAppHistoryPageView`, DataGrid "App
    /// history"), and its "Resource usage since ..." line above the header.
    pub app_history: bool,
    pub usage: Option<String>,
    pub grouped: bool,
    pub groups: Vec<Group>,
    pub items: Vec<Item>,
    pub top: Vec<usize>,
    pub index: HashMap<String, usize>,
    pub selected: Option<usize>,
    pub focused: bool,
    /// The selected row's name while one of its cells has the keyboard focus ("Status, ").
    pub cell_name: Option<String>,
    /// The header item with the keyboard focus (column id), while the header has it.
    pub hdr_focus: Option<String>,
    /// Displayed rows in order (for Grid.GetItem).
    pub shown: Vec<usize>,
    /// The item drawn with the row focus frame, and (Startup apps, App history) the content y
    /// from which the rows below it are 2 px lower (observed: the frame's border is part of the
    /// item's extent there; the item's rectangle is the border's inside).
    pub framed: Option<String>,
    pub push_from: Option<f32>,
}

pub type Shared = Arc<Mutex<Model>>;

/// Width of a Name cell's text in the grid's font (Segoe UI 12 DIPs), for the cell's
/// automation rectangle; measured on demand and cached.
fn text_width(t: &str) -> f32 {
    text_width_at(t, 12.0)
}

/// `t` as DirectUI draws it in `max` DIPs of the grid's font: as is when it fits, else GDI's
/// `DT_END_ELLIPSIS` cut, the longest prefix that fits with "..." after it.
pub fn fit_text(t: &str, max: f32) -> std::borrow::Cow<'_, str> {
    // most cells are short: 12 DIPs is wider than any character of the font
    if (t.chars().count() as f32) * 12.0 <= max || text_width(t) <= max {
        return std::borrow::Cow::Borrowed(t);
    }
    let chars: Vec<char> = t.chars().collect();
    let cut = |k: usize| format!("{}...", chars[..k].iter().collect::<String>());
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if text_width(&cut(mid)) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    std::borrow::Cow::Owned(cut(lo))
}

/// Width of `t` in the grid's font as DirectUI draws it in `max` DIPs: when longer, GDI's
/// `DT_END_ELLIPSIS` cut, the longest prefix that fits with "..." after it (trailing spaces
/// kept: "Console Window and PTY ...").
fn text_width_trimmed(t: &str, max: f32) -> f32 {
    let w = text_width(t);
    if w <= max {
        return w;
    }
    let chars: Vec<char> = t.chars().collect();
    let with_dots = |k: usize| text_width(&format!("{}...", chars[..k].iter().collect::<String>()));
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi).div_ceil(2);
        if with_dots(mid) <= max {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    with_dots(lo)
}

/// Width of `t` in Segoe UI at `size` DIPs (the header totals are 16).
pub(crate) fn text_width_at(t: &str, size: f32) -> f32 {
    use windows::Win32::Graphics::DirectWrite::*;
    static CACHE: Mutex<Option<(IDWriteFactory, IDWriteTextFormat, HashMap<String, f32>)>> = Mutex::new(None);
    let mut g = CACHE.lock().unwrap();
    if g.is_none() {
        let made = unsafe {
            DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED).and_then(|f| {
                let fmt = f.CreateTextFormat(w!("Segoe UI"), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, 12.0, w!("en-us"))?;
                Ok((f, fmt, HashMap::new()))
            })
        };
        match made {
            Ok(v) => *g = Some(v),
            Err(_) => return 0.0,
        }
    }
    let (f, fmt, cache) = g.as_mut().unwrap();
    let key = if size == 12.0 { t.to_string() } else { format!("{size}\u{1}{t}") };
    if let Some(&w) = cache.get(&key) {
        return w;
    }
    let w16: Vec<u16> = t.encode_utf16().collect();
    let w = unsafe {
        // GDI-classic, as the grid draws its text and DirectUI measures it (GDI widths)
        f.CreateGdiCompatibleTextLayout(&w16, &*fmt, 10000.0, 100.0, 1.0, None, false).and_then(|l| {
            if size != 12.0 {
                l.SetFontSize(size, DWRITE_TEXT_RANGE { startPosition: 0, length: w16.len() as u32 })?;
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            l.GetMetrics(&mut m)?;
            Ok(m.widthIncludingTrailingWhitespace)
        })
    }
    .unwrap_or(0.0);
    if cache.len() > 4096 {
        cache.clear();
    }
    cache.insert(key, w);
    w
}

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
    /// The efficiency-mode leaf after the Status cell.
    StatusIcon(String),
    /// The Startup apps page's "Last BIOS time: " label and its value (`BIOSPostTimeLabel`,
    /// `BIOSPostTimeText`, `WdcStartupMonitor::_SetBIOSPostTime` 0x1401b68f0).
    BiosLabel,
    BiosText,
    /// The App history page's "Resource usage since ..." line (Edit "Resource usage text",
    /// `LastUpdateText`) and the "Delete usage history" link (`ResetUsageData`).
    UsageText,
    ResetButton,
    /// The common-control scroll bars (CCVScrollBar, CCHScrollBar), the grid's first children
    /// while they show, hosting the SCROLLBAR windows.
    VScroll,
    HScroll,
}

#[implement(
    IRawElementProviderSimple,
    IRawElementProviderFragment,
    IRawElementProviderFragmentRoot,
    IRawElementProviderHwndOverride,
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
    /// Returned from GetOverrideProviderForHwnd for the window this element hosts: it must
    /// not name that window as its host again.
    is_override: bool,
}

fn queue(a: Action, hwnd: isize) {
    ACTIONS.lock().unwrap().push((hwnd, a));
    unsafe {
        let main = GetAncestor(HWND(hwnd as *mut _), GA_ROOT);
        let _ = PostMessageW(Some(main), WM_APP_UIA, WPARAM(0), LPARAM(0));
    }
}

fn provider(node: Node, model: &Shared) -> IRawElementProviderSimple {
    Provider { node, model: model.clone(), is_override: false }.into()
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
            Node::Root if self.startup && self.bios.is_some() => vec![Node::BiosLabel, Node::BiosText, Node::Header, Node::Grid],
            Node::Root if self.app_history && self.usage.is_some() => vec![Node::UsageText, Node::ResetButton, Node::Header, Node::Grid],
            Node::Root => vec![Node::Header, Node::Grid],
            Node::Header => self.columns.iter().map(|c| Node::HeaderItem(c.id.clone())).collect(),
            Node::HeaderItem(id) => self.columns.iter().filter(|c| &c.id == id && c.total.is_some()).map(|c| Node::HeatTotal(c.id.clone())).collect(),
            Node::Grid => {
                let mut v = if self.vbar.is_some() { vec![Node::VScroll] } else { Vec::new() };
                if self.hbar.is_some() {
                    v.push(Node::HScroll);
                }
                if self.grouped {
                    v.extend(self.groups.iter().map(|g| Node::Group(g.id)));
                } else {
                    v.extend(self.top.iter().map(|&i| Node::Item(self.items[i].key.clone())));
                }
                v
            }
            Node::Group(id) => self.groups.iter().find(|g| g.id == *id).map(|g| g.items.iter().map(|&i| Node::Item(self.items[i].key.clone())).collect()).unwrap_or_default(),
            // observed: every row has its clipped pane, leaves too; on Users the process rows
            // under a user have none
            Node::Item(k) if self.users && self.item(k).is_some_and(|it| it.parent.is_some()) => vec![Node::Details(k.clone())],
            Node::Item(k) if self.index.contains_key(k) => vec![Node::Details(k.clone()), Node::Clipped(k.clone())],
            Node::Item(_) => vec![],
            Node::Details(k) => match self.item(k) {
                Some(it) => {
                    let mut v = vec![Node::Icon(k.clone())];
                    for (c, col) in self.columns.iter().enumerate() {
                        v.push(Node::Cell(k.clone(), c));
                        // observed on Users too: a process row's efficiency or suspended icon
                        if (col.id == "TmColAppStatus" || col.id == "TmColUsersStatus") && it.status_icon.is_some() {
                            v.push(Node::StatusIcon(k.clone()));
                        }
                    }
                    v
                }
                None => vec![],
            },
            Node::Clipped(k) => self.item(k).map(|it| it.children.iter().map(|&i| Node::Item(self.items[i].key.clone())).collect()).unwrap_or_default(),
            Node::HeatTotal(_) | Node::Icon(_) | Node::Cell(..) | Node::StatusIcon(_) | Node::VScroll | Node::HScroll | Node::BiosLabel | Node::BiosText | Node::UsageText | Node::ResetButton => vec![],
        }
    }

    fn parent(&self, n: &Node) -> Option<Node> {
        Some(match n {
            Node::Host => return None,
            Node::Page => Node::Host,
            Node::Root => Node::Page,
            Node::Header | Node::Grid | Node::BiosLabel | Node::BiosText | Node::UsageText | Node::ResetButton => Node::Root,
            Node::HeaderItem(_) => Node::Header,
            Node::HeatTotal(id) => Node::HeaderItem(id.clone()),
            Node::Group(_) | Node::VScroll | Node::HScroll => Node::Grid,
            Node::Item(k) => {
                let it = self.item(k)?;
                match (it.parent, it.group) {
                    (Some(p), _) => Node::Clipped(self.items[p].key.clone()),
                    (None, Some(g)) if self.grouped => Node::Group(self.groups[g].id),
                    _ => Node::Grid,
                }
            }
            Node::Details(k) | Node::Clipped(k) => Node::Item(k.clone()),
            Node::Icon(k) | Node::Cell(k, _) | Node::StatusIcon(k) => Node::Details(k.clone()),
        })
    }

    fn exists(&self, n: &Node) -> bool {
        match n {
            Node::Clipped(k) if self.users => self.item(k).is_some_and(|it| it.parent.is_none()),
            Node::Item(k) | Node::Details(k) | Node::Clipped(k) | Node::Icon(k) => self.index.contains_key(k),
            Node::Cell(k, c) => self.index.contains_key(k) && *c < self.columns.len(),
            Node::HeaderItem(id) | Node::HeatTotal(id) => self.columns.iter().any(|c| &c.id == id),
            Node::Group(id) => self.grouped && self.groups.iter().any(|g| g.id == *id),
            Node::StatusIcon(k) => self.item(k).is_some_and(|it| it.status_icon.is_some()),
            Node::BiosLabel | Node::BiosText => self.startup && self.bios.is_some(),
            Node::UsageText | Node::ResetButton => self.app_history && self.usage.is_some(),
            Node::VScroll => self.vbar.is_some(),
            Node::HScroll => self.hbar.is_some(),
            _ => true,
        }
    }

    /// Rectangle in DIPs relative to GridHost; None when not laid out.
    fn rect_dip(&self, n: &Node) -> Option<(f32, f32, f32, f32)> {
        let top = self.header_h + 1.0;
        let row = |k: &str| -> Option<(f32, f32)> {
            let it = self.item(k)?;
            if !it.y.is_nan() {
                let push = if self.push_from.is_some_and(|p| it.y >= p) { 2.0 } else { 0.0 };
                return Some((top + it.y + push - self.scroll.1, it.h));
            }
            // observed: a collapsed item's children are laid out upwards from its bottom edge
            // (the last one on the item's own row, the clipped pane from far above to there)
            let p = &self.items[it.parent?];
            if p.y.is_nan() {
                return None;
            }
            let i = self.index.get(k).copied()?;
            let k_ = p.children.iter().position(|&c| c == i)?;
            let n = p.children.len();
            Some((top + p.y + p.h - (n - k_) as f32 * it.h - self.scroll.1, it.h))
        };
        Some(match n {
            Node::Host | Node::Page | Node::Root => (0.0, -self.band, self.size.0, self.size.1),
            // observed: 16 px in from the page's right edge and top, 15 high, the label ending
            // where the value starts; each 4 px wider than the GDI width of its 12 px text
            Node::BiosLabel | Node::BiosText => {
                let (l, t) = self.bios.as_ref()?;
                let (wl, wt) = (text_width_at(l, 12.0).ceil() + 4.0, text_width_at(t, 12.0).ceil() + 4.0);
                let right = self.size.0 - 16.0;
                let y = -self.band + 16.0;
                if *n == Node::BiosText {
                    (right - wt, y, right, y + 15.0)
                } else {
                    (right - wt - wl, y, right - wt, y + 15.0)
                }
            }
            // measured: 13 px in from the page's left edge, the text 12 px and the link 29 px
            // below its top, 15 high, each 4 px wider than the GDI width of its 12 px text
            Node::UsageText => {
                let w = text_width_at(self.usage.as_ref()?, 12.0).ceil() + 4.0;
                (13.0, -self.band + 12.0, 13.0 + w, -self.band + 27.0)
            }
            // measured: the link is 6 px wider than its text (112 for "Delete usage history")
            Node::ResetButton => {
                let w = text_width_at(tm_res::mui(38504), 12.0).ceil() + 6.0;
                (13.0, -self.band + 29.0, 13.0 + w, -self.band + 44.0)
            }
            Node::Header => (0.0, 0.0, self.size.0, self.header_h),
            Node::HeaderItem(id) | Node::HeatTotal(id) => {
                let c = self.columns.iter().find(|c| &c.id == id)?;
                let (x0, x1) = (c.x0 - self.scroll.0, c.x1 - self.scroll.0);
                if matches!(n, Node::HeatTotal(_)) {
                    // observed: the text's box at the item's right, 5 px in, 26 high from the top
                    // ("8%" 26 wide, "39%" 35: the 16 px text width plus 4, rounded)
                    let w = text_width_at(c.total.as_deref().unwrap_or(""), 16.0).ceil() + 4.0;
                    (x1 - 5.0 - w, 0.0, x1 - 5.0, 26.0)
                } else {
                    (x0, 0.0, x1, self.header_h)
                }
            }
            // observed: the grid element spans the scroll bars too
            Node::Grid => (0.0, top, self.size.0, self.size.1),
            Node::VScroll | Node::HScroll => {
                let r = if *n == Node::VScroll { self.vbar? } else { self.hbar? };
                let s = self.scale.max(0.1);
                ((r.left as f32 - self.origin.0) / s, (r.top as f32 - self.origin.1) / s, (r.right as f32 - self.origin.0) / s, (r.bottom as f32 - self.origin.1) / s)
            }
            Node::Group(id) => {
                let g = self.groups.iter().find(|g| g.id == *id)?;
                let first = g.items.first().and_then(|&i| row(&self.items[i].key))?;
                let last = g.items.iter().rev().filter_map(|&i| row(&self.items[i].key)).next().unwrap_or(first);
                (0.0, first.0 - 38.0, self.view.0, last.0 + last.1)
            }
            // observed (native UI Automation on the original): a top-level item starts 1 px in,
            // a child item 30 px further in per level; each item's "Row details" pane starts
            // 30 px into the item; all end 1 px past the last column; an expanded item spans its
            // children
            Node::Item(k) => {
                let it = self.item(k)?;
                let (y, h) = row(k)?;
                let bottom = it.children.iter().rev().filter_map(|&i| row(&self.items[i].key)).next().filter(|_| it.expanded).map_or(y + h, |(cy, ch)| cy + ch);
                if self.push_from.is_some() && self.framed.as_ref() == Some(k) {
                    // observed on App history: inside the 1 px border, which adds 2 px to the item
                    (self.item_left(it) + 1.0 - self.scroll.0, y + 1.0, self.right() - 1.0 - self.scroll.0, bottom + 1.0)
                } else {
                    (self.item_left(it) - self.scroll.0, y, self.right() - self.scroll.0, bottom)
                }
            }
            Node::Details(k) => {
                let it = self.item(k)?;
                let (y, h) = row(k)?;
                (self.details_left(it) - self.scroll.0, y, self.right() - self.scroll.0, y + h)
            }
            Node::Clipped(k) => {
                let it = self.item(k)?;
                let first = it.children.first().and_then(|&i| row(&self.items[i].key))?;
                let last = it.children.iter().rev().filter_map(|&i| row(&self.items[i].key)).next().unwrap_or(first);
                (self.item_left(it) + 30.0 - self.scroll.0, first.0, self.right() - self.scroll.0, last.0 + last.1)
            }
            // a 16 px column of the row's height, 6 px into Row details on a top-level row
            Node::Icon(k) => {
                let it = self.item(k)?;
                let (y, h) = row(k)?;
                let x = self.icon_left(it) - self.scroll.0;
                (x, y, x + 16.0, y + h)
            }
            // Name: from the icon as wide as its text, up to 18 px before the column's end;
            // Status: the column less 48 px (the status icon's place); others: the column less
            // its separator
            Node::Cell(k, c) => {
                let it = self.item(k)?;
                let (y, h) = row(k)?;
                let col = self.columns.get(*c)?;
                let (l, r) = if col.id == "TmColFriendlyName" {
                    let l = self.icon_left(it) + 16.0;
                    let t = it.cells.get(*c).map(String::as_str).unwrap_or("");
                    if self.users {
                        // observed on Users: the drawn text, truncated with its ellipsis where
                        // it is (from 6 px after the icon to 6 px before the column's end), plus
                        // 12 ("bash.exe" 57, "Application Frame Host" 137, a truncated name 146
                        // to 162 by its cut)
                        let avail = (col.x1 - 7.0 - (l + 6.0)).max(0.0);
                        let w = text_width_trimmed(t, avail) + 12.0;
                        (l, (l + w.ceil()).max(l))
                    } else {
                        // observed: up to 18 px before the column's end
                        let w = text_width(t);
                        (l, (l + w.ceil()).min(col.x1 - 18.0).max(l))
                    }
                } else if col.id == "TmColAppStatus" || col.id == "TmColUsersStatus" {
                    (col.x0, (col.x1 - 48.0).max(col.x0))
                } else {
                    (col.x0, (col.x1 - 1.0).max(col.x0))
                };
                (l - self.scroll.0, y, r - self.scroll.0, y + h)
            }
            // the leaf as drawn: 22 px at the Status cell's right edge
            Node::StatusIcon(k) => {
                let (y, h) = row(k)?;
                let col = self.columns.iter().find(|c| c.id == "TmColAppStatus" || c.id == "TmColUsersStatus")?;
                if col.id == "TmColUsersStatus" {
                    // measured on Users: 32 px wide, ending 1 px before the column's edge
                    (col.x1 - self.scroll.0 - 33.0, y, col.x1 - self.scroll.0 - 1.0, y + h)
                } else {
                    (col.x1 - self.scroll.0 - 30.0, y, col.x1 - self.scroll.0 - 8.0, y + h)
                }
            }
        })
    }

    /// The right edge of items and their panes: 1 px past the last column on Processes, at
    /// it on Users (observed: the user item 627 wide for 627 px of columns).
    fn right(&self) -> f32 {
        // observed: Startup apps and App history items reach the list's right edge (946 wide
        // with 628 and 692 px of columns)
        if self.startup || self.app_history {
            let edge = self.vbar.map(|r| (r.left as f32 - self.origin.0) / self.scale.max(0.1)).unwrap_or(self.size.0);
            return self.end().max(edge);
        }
        self.end() + if self.users { 0.0 } else { 1.0 }
    }

    /// Total column width (the last column's right edge).
    fn end(&self) -> f32 {
        self.columns.last().map_or(0.0, |c| c.x1)
    }

    fn depth(&self, it: &Item) -> usize {
        let mut d = 0;
        let mut p = it.parent;
        while let Some(i) = p {
            d += 1;
            p = self.items.get(i).and_then(|x| x.parent);
        }
        d
    }

    /// Observed: 1 px in on Processes, at the list's edge on Users (both with the header
    /// focused; the original's vary by 1 px with its focus state).
    fn item_left(&self, it: &Item) -> f32 {
        (if self.users { 0.0 } else { 1.0 }) + 30.0 * self.depth(it) as f32
    }

    /// "Row details" starts 30 px into its item; a Users child row's at the item's left
    /// (observed: its icon and name under its user's, item 158, Row details 158, icon 164).
    fn details_left(&self, it: &Item) -> f32 {
        self.item_left(it) + if self.users && it.parent.is_some() { 0.0 } else { 30.0 }
    }

    fn icon_left(&self, it: &Item) -> f32 {
        self.details_left(it) + if it.parent.is_none() || self.users { 6.0 } else { 0.0 }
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
            Node::Host | Node::Page | Node::Root | Node::Header | Node::HeaderItem(_) | Node::HeatTotal(_) | Node::Grid | Node::VScroll | Node::HScroll | Node::BiosLabel | Node::BiosText | Node::UsageText | Node::ResetButton => r <= 0.0 || l >= self.size.0,
            // observed: a collapsed item's clipped pane is offscreen
            Node::Clipped(k) if self.item(k).is_some_and(|it| !it.expanded) => true,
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
        // The scroll-bar elements only override their window's own proxy (ScrollBar,
        // RangeValue and the bar's parts come from it), whichever way they are reached.
        Ok(if self.is_override || matches!(self.node, Node::VScroll | Node::HScroll) { ProviderOptions_ServerSideProvider | ProviderOptions_OverrideProvider } else { ProviderOptions_ServerSideProvider })
    }

    fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> windows::core::Result<windows::core::IUnknown> {
        let me: IRawElementProviderSimple = self.to_interface();
        // Patterns as the original's DirectUI elements report them: Value everywhere but the
        // scroll bar, ScrollItem on everything inside the list, Grid on the selected item (its
        // cells), TableItem on cells, Selection on the list.
        let selected = matches!(&self.node, Node::Item(k) if self.with(|m| m.selected.and_then(|i| m.items.get(i)).is_some_and(|it| &it.key == k)));
        let ok = match (&self.node, id) {
            // the SCROLLBAR window's proxy supplies RangeValue
            (Node::VScroll | Node::HScroll, _) => false,
            (_, UIA_ValuePatternId) => true,
            (Node::Item(_), UIA_SelectionItemPatternId | UIA_ExpandCollapsePatternId) => true,
            (Node::Item(_), UIA_GridPatternId) => selected,
            (Node::HeaderItem(_) | Node::ResetButton, UIA_InvokePatternId) => true,
            (Node::Grid, UIA_GridPatternId | UIA_TablePatternId | UIA_ScrollPatternId | UIA_SelectionPatternId) => true,
            (Node::Cell(..), UIA_GridItemPatternId | UIA_TableItemPatternId) => true,
            (Node::Group(_) | Node::Item(_) | Node::Details(_) | Node::Icon(_) | Node::Cell(..) | Node::Clipped(_) | Node::StatusIcon(_), UIA_ScrollItemPatternId) => true,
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
                Node::Host | Node::Page | Node::Root | Node::Details(_) | Node::Icon(_) | Node::Clipped(_) | Node::StatusIcon(_) => ct(UIA_PaneControlTypeId),
                Node::BiosLabel | Node::BiosText => ct(UIA_TextControlTypeId),
                Node::UsageText => ct(UIA_EditControlTypeId),
                Node::ResetButton => ct(UIA_ButtonControlTypeId),
                // the SCROLLBAR window's proxy says ScrollBar
                Node::VScroll | Node::HScroll => VARIANT::default(),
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
                // Observed "Processes" and "Users" (the page titles), not the UIFILE default 37208.
                // "Startup" (32404) on Startup apps
                Node::Grid if m.startup => s(tm_res::mui(32404)),
                // "App history" (32406) on App history
                Node::Grid if m.app_history => s(tm_res::mui(32406)),
                Node::UsageText => s(tm_res::mui(38502)),
                Node::ResetButton => s(tm_res::mui(38504)),
                Node::Grid => s(tm_res::s(if m.users { "UsersPage_TitleString/Text" } else { "ProcessesPage_TitleString/Text" })),
                Node::BiosLabel => s(&m.bios.as_ref().map(|b| b.0.clone()).unwrap_or_default()),
                Node::BiosText => s(&m.bios.as_ref().map(|b| b.1.clone()).unwrap_or_default()),
                Node::Group(id) => s(&m.groups.iter().find(|g| g.id == *id).map(|g| g.name.clone()).unwrap_or_default()),
                Node::Item(k) => match (&m.cell_name, m.selected.and_then(|i| m.items.get(i))) {
                    (Some(c), Some(sel)) if &sel.key == k => s(c),
                    _ => s(&m.item(k).map(|i| i.name.clone()).unwrap_or_default()),
                },
                Node::Details(_) => s(tm_res::mui(37201)),
                Node::Icon(_) => s("Icon"),
                Node::Clipped(_) => s(""),
                Node::StatusIcon(k) => s(&m.item(k).and_then(|i| i.status_icon.as_ref().map(|t| t.0.clone())).unwrap_or_default()),
                Node::VScroll => s("Vertical"),
                Node::HScroll => s("Horizontal"),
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
                Node::Page => s(if m.app_history { "apphistorytab_tables" } else if m.startup { "startuptab_tables" } else if m.users { "userstab_tables" } else { "apptab_tables" }),
                Node::Root => s(if m.app_history { "TmAppHistoryPageView" } else if m.startup { "TmStartupPageView" } else if m.users { "TmUsersPageViewWithNpu" } else { "TmAppPageViewWithNpu" }),
                Node::UsageText => s("LastUpdateText"),
                Node::ResetButton => s("ResetUsageData"),
                Node::BiosLabel => s("BIOSPostTimeLabel"),
                Node::BiosText => s("BIOSPostTimeText"),
                Node::Header => s("TmColumnHeader"),
                Node::HeaderItem(id) => s(id),
                Node::HeatTotal(_) => s("HeatMapCumulative"),
                Node::Grid => s("ScrollViewer"),
                Node::Group(id) => s(id),
                Node::Item(k) => s(&m.item(k).map(|i| i.aid.clone()).unwrap_or_default()),
                Node::Details(_) => s("TmViewRow"),
                Node::Icon(_) => s("TmRowIcon"),
                Node::Clipped(_) => s("clipped"),
                Node::StatusIcon(_) => s("TmStatusIcon"),
                Node::VScroll => s("VerticalScrollBar"),
                Node::HScroll => s("HorizontalScrollBar"),
                Node::Cell(_, c) => s(match (*c, m.columns.get(*c).map(|x| x.id.as_str())) {
                    (0, Some(id)) => id,
                    (_, Some("TmColAppStatus" | "TmColUsersStatus")) => "TmColAppStatusText",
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
                Node::ResetButton => "accessiblebutton",
                Node::VScroll => "CCVScrollBar",
                Node::HScroll => "CCHScrollBar",
                _ => "Element",
            }),
            UIA_FrameworkIdPropertyId => s("DirectUI"),
            // observed: the row's layout panes are raw-view only, so in the control view a
            // TreeItem's children are its cells and then its child items
            UIA_IsControlElementPropertyId => VARIANT::from(!matches!(n, Node::Host | Node::Page | Node::Root | Node::Details(_) | Node::Icon(_) | Node::Clipped(_) | Node::StatusIcon(_))),
            // observed: the header, its items and the scroll bars are control elements only
            UIA_IsContentElementPropertyId => VARIANT::from(!matches!(
                n,
                Node::Host | Node::Page | Node::Root | Node::Details(_) | Node::Icon(_) | Node::Clipped(_) | Node::StatusIcon(_) | Node::Header | Node::HeaderItem(_) | Node::VScroll | Node::HScroll
            )),
            UIA_HelpTextPropertyId => match n {
                Node::Root => s(tm_res::mui(37222)),
                Node::Header => s(tm_res::mui(37223)),
                Node::Details(_) => s(tm_res::mui(37201)),
                Node::HeaderItem(id) => s(&m.columns.iter().find(|c| &c.id == id).map(|c| c.help.clone()).unwrap_or_default()),
                Node::StatusIcon(k) => s(&m.item(k).and_then(|i| i.status_icon.as_ref().map(|t| t.1.clone())).unwrap_or_default()),
                Node::ResetButton => s(tm_res::mui(38504)),
                _ => VARIANT::default(),
            },
            UIA_IsKeyboardFocusablePropertyId => VARIANT::from(matches!(n, Node::Item(_) | Node::HeaderItem(_) | Node::Grid | Node::StatusIcon(_) | Node::ResetButton)),
            UIA_HasKeyboardFocusPropertyId => VARIANT::from(
                m.focused
                    && match n {
                        Node::HeaderItem(id) => m.hdr_focus.as_ref() == Some(id),
                        Node::Item(k) => m.hdr_focus.is_none() && m.selected.and_then(|i| m.items.get(i)).is_some_and(|it| &it.key == k),
                        _ => false,
                    },
            ),
            UIA_IsOffscreenPropertyId => VARIANT::from(m.offscreen(n)),
            UIA_IsEnabledPropertyId => VARIANT::from(true),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        let h = self.with(|m| match self.node {
            Node::Host => m.hwnd,
            Node::VScroll if !self.is_override => m.vbar_hwnd,
            Node::HScroll if !self.is_override => m.hbar_hwnd,
            _ => 0,
        });
        if h != 0 {
            unsafe { UiaHostProviderFromHwnd(HWND(h as *mut _)) }
        } else {
            Err(windows::core::Error::empty())
        }
    }
}

/// The scroll bars' windows belong to their elements in the grid, not to the window chain they
/// sit in (DirectUI's HWNDHost does the same for its hosted controls).
impl IRawElementProviderHwndOverride_Impl for Provider_Impl {
    fn GetOverrideProviderForHwnd(&self, hwnd: HWND) -> windows::core::Result<IRawElementProviderSimple> {
        let node = self.with(|m| {
            if hwnd.0 as isize == m.vbar_hwnd && m.vbar.is_some() {
                Some(Node::VScroll)
            } else if hwnd.0 as isize == m.hbar_hwnd && m.hbar.is_some() {
                Some(Node::HScroll)
            } else {
                None
            }
        });
        match node {
            Some(node) => Ok(provider(node, &self.model)),
            None => Err(windows::core::Error::empty()),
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
            queue(Action::FocusRows, h);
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
        let node = self.with(|m| {
            if !m.focused {
                None
            } else if let Some(id) = &m.hdr_focus {
                Some(Node::HeaderItem(id.clone()))
            } else {
                m.selected.and_then(|i| m.items.get(i)).map(|it| Node::Item(it.key.clone()))
            }
        });
        match node {
            Some(n) => Ok(fragment(n, &self.model)),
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
        match &self.node {
            Node::HeaderItem(id) => queue(Action::Sort(id.clone()), h),
            Node::ResetButton => queue(Action::ResetUsage, h),
            _ => {}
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
            // observed: only the Name cell carries its text as the value
            Node::Cell(k, c) if m.columns.get(*c).is_some_and(|col| col.id == "TmColFriendlyName") => m.item(k).and_then(|i| i.cells.get(*c)).cloned().unwrap_or_default(),
            Node::Group(id) => m.groups.iter().find(|g| g.id == *id).map(|g| g.value.clone()).unwrap_or_default(),
            Node::UsageText => m.usage.clone().unwrap_or_default(),
            _ => String::new(),
        })))
    }
    fn IsReadOnly(&self) -> windows::core::Result<windows::core::BOOL> {
        Ok(true.into())
    }
}

impl IGridItemProvider_Impl for Provider_Impl {
    fn Row(&self) -> windows::core::Result<i32> {
        Ok(match &self.node {
            Node::Cell(k, _) => self.with(|m| m.item(k).map_or(0, |i| i.row as i32)),
            _ => 0,
        })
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
            Node::Item(k) | Node::Details(k) | Node::Icon(k) | Node::Cell(k, _) | Node::Clipped(k) | Node::StatusIcon(k) => Some(k.clone()),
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

/// The `DirectUIHWND` that holds the list's keyboard focus and serves its provider, in its
/// `NativeHWNDHost`.
pub struct Access {
    pub host: HWND,
    pub hwnd: HWND,
    pub model: Shared,
    root: IRawElementProviderSimple,
    /// The host's window region (host-relative pixels), to skip unchanged updates.
    region: std::cell::RefCell<Vec<RECT>>,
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
        use crate::duihost;
        unsafe {
            // observed (hwnd-tree.ps1): NativeHWNDHost "TaskManagerMain", WS_EX_LAYERED, style
            // 0x52000000; DirectUIHWND 0x56000000 with no text. Layered so its scroll bars get a
            // surface of their own over the XAML island; the window region (`place`) limits it
            // to them.
            let host = duihost::create(duihost::NATIVE_HWND_HOST, WS_EX_LAYERED | WS_EX_NOACTIVATE, WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN, w!("TaskManagerMain"), main, duihost::host_proc)?;
            let _ = SetLayeredWindowAttributes(host, COLORREF(0), 255, LWA_ALPHA);
            let _ = windows::Win32::Graphics::Gdi::SetWindowRgn(host, Some(windows::Win32::Graphics::Gdi::CreateRectRgn(0, 0, 0, 0)), false);
            duihost::set_acc_name(host, tm_res::mui(32420));
            let hwnd = duihost::create(duihost::DIRECT_UI_HWND, WS_EX_NOACTIVATE, WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN, PCWSTR::null(), host, access_proc)?;
            let model: Shared = Arc::new(Mutex::new(Model { hwnd: hwnd.0 as isize, scale: 1.0, ..Default::default() }));
            let root = provider(Node::Host, &model);
            let raw = Box::into_raw(Box::new(root.clone()));
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
            Ok(Access { host, hwnd, model, root, region: std::cell::RefCell::new(Vec::new()) })
        }
    }

    /// Places the host over the list (main-window client pixels) and limits it to `shown`
    /// (host-relative pixels: the scroll bars that show).
    pub fn place(&self, r: RECT, visible: bool, shown: &[RECT]) {
        unsafe {
            let flags = SWP_NOACTIVATE | if visible { SWP_SHOWWINDOW } else { SWP_HIDEWINDOW };
            let _ = SetWindowPos(self.host, Some(HWND_TOP), r.left, r.top, r.right - r.left, r.bottom - r.top, flags);
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOP), 0, 0, r.right - r.left, r.bottom - r.top, flags);
            if *self.region.borrow() != shown {
                use windows::Win32::Graphics::Gdi::{CombineRgn, CreateRectRgn, DeleteObject, RGN_OR};
                let rgn = CreateRectRgn(0, 0, 0, 0);
                for b in shown {
                    let p = CreateRectRgn(b.left, b.top, b.right, b.bottom);
                    CombineRgn(Some(rgn), Some(rgn), Some(p), RGN_OR);
                    let _ = DeleteObject(p.into());
                }
                let _ = windows::Win32::Graphics::Gdi::SetWindowRgn(self.host, Some(rgn), true);
                *self.region.borrow_mut() = shown.to_vec();
            }
        }
    }

    /// Hides the host (another page is shown). It is layered, so while visible it keeps showing
    /// the last bars inside its region even with the bar windows hidden.
    pub fn hide(&self) {
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(self.host, windows::Win32::UI::WindowsAndMessaging::SW_HIDE);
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

    /// The item's name changed (a cell took or left the keyboard focus).
    pub fn name_changed(&self, key: &str) {
        if !Self::listening() {
            return;
        }
        let p = provider(Node::Item(key.to_string()), &self.model);
        let name = self.model.lock().unwrap().cell_name.clone();
        let name = name.unwrap_or_else(|| self.model.lock().unwrap().item(key).map(|i| i.name.clone()).unwrap_or_default());
        unsafe {
            let _ = UiaRaiseAutomationPropertyChangedEvent(&p, UIA_NamePropertyId, &VARIANT::default(), &VARIANT::from(BSTR::from(name.as_str())));
        }
    }

    /// An item's bottom-left corner in screen pixels (the extent's, the frame's border
    /// included, when it has the row focus frame).
    pub fn item_bottom_left(&self, key: &str) -> Option<(i32, i32)> {
        let m = self.model.lock().unwrap();
        let (mut l, _, _, mut b) = m.rect_dip(&Node::Item(key.to_string()))?;
        if m.push_from.is_some() && m.framed.as_deref() == Some(key) {
            l -= 1.0;
            b += 1.0;
        }
        let s = m.scale;
        Some(((m.origin.0 + l * s).round() as i32, (m.origin.1 + b * s).round() as i32))
    }

    /// The keyboard focus moved to a header item.
    pub fn header_focused(&self, id: &str) {
        if !Self::listening() {
            return;
        }
        let p = provider(Node::HeaderItem(id.to_string()), &self.model);
        unsafe {
            let _ = UiaRaiseAutomationEvent(&p, UIA_AutomationFocusChangedEventId);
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
            let _ = DestroyWindow(self.host);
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
            // Only the scroll bars show (the host's region); they cover their part.
            WM_ERASEBKGND => LRESULT(1),
            WM_VSCROLL | WM_HSCROLL | WM_CTLCOLORSCROLLBAR => SendMessageW(GetAncestor(hwnd, GA_ROOT), msg, Some(wp), Some(lp)),
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let main = GetAncestor(hwnd, GA_ROOT);
                let _ = PostMessageW(Some(main), WM_APP_GRID_KEY, wp, LPARAM(hwnd.0 as isize));
                LRESULT(0)
            }
            WM_SETFOCUS | WM_KILLFOCUS => {
                let main = GetAncestor(hwnd, GA_ROOT);
                let _ = PostMessageW(Some(main), WM_APP_GRID_FOCUS, WPARAM((msg == WM_SETFOCUS) as usize), LPARAM(hwnd.0 as isize));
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

// ---- Details ---------------------------------------------------------------------------------

/// The Details page's automation tree, as the original's (`tm-parity uia Taskmgr --id cpuList`):
///
/// ```text
/// Pane "Task Manager" NativeHWNDHost (window text "TaskManagerMain")
///   Pane "" TmWindow (the DirectUIHWND)
///     Pane "Tables" processestab_tables, class Page
///       DataGrid "Process details" cpuList, class WdcListView (the SysListView32)
///         Header, ScrollBar, ListItem... (the list's own proxy)
/// ```
///
/// The DataGrid is the list's window with this provider as an override of its proxy, which
/// keeps supplying the patterns (Selection, Scroll, Grid, MultipleView, Table) and the rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum DNode {
    Host,
    Page,
    List,
}

#[implement(IRawElementProviderSimple, IRawElementProviderFragment, IRawElementProviderFragmentRoot, IRawElementProviderHwndOverride, IValueProvider)]
struct DetailsProvider {
    node: DNode,
    dui: isize,
    list: isize,
    /// The Services page's list (`servicestab_tables` > `svcList` "Services").
    services: bool,
}

impl DetailsProvider_Impl {
    fn make(&self, node: DNode) -> IRawElementProviderSimple {
        DetailsProvider { node, dui: self.dui, list: self.list, services: self.services }.into()
    }
}

impl IRawElementProviderSimple_Impl for DetailsProvider_Impl {
    fn ProviderOptions(&self) -> windows::core::Result<ProviderOptions> {
        Ok(if self.node == DNode::List { ProviderOptions_ServerSideProvider | ProviderOptions_OverrideProvider } else { ProviderOptions_ServerSideProvider })
    }

    fn GetPatternProvider(&self, id: UIA_PATTERN_ID) -> windows::core::Result<windows::core::IUnknown> {
        if self.node != DNode::List && id == UIA_ValuePatternId {
            let me: IRawElementProviderSimple = self.to_interface();
            return me.cast();
        }
        Err(windows::core::Error::empty())
    }

    fn GetPropertyValue(&self, id: UIA_PROPERTY_ID) -> windows::core::Result<VARIANT> {
        let s = |t: &str| VARIANT::from(BSTR::from(t));
        let n = self.node;
        Ok(match id {
            UIA_ControlTypePropertyId => VARIANT::from(if n == DNode::List { UIA_DataGridControlTypeId.0 } else { UIA_PaneControlTypeId.0 }),
            UIA_NamePropertyId => s(match n {
                DNode::Host => "",
                DNode::Page => "Tables",
                // UIFILE: atom(cpuList) resstr(34225), atom(svcList) resstr(33867)
                DNode::List => tm_res::mui(if self.services { 33867 } else { 34225 }),
            }),
            UIA_AutomationIdPropertyId => s(match n {
                DNode::Host => "",
                DNode::Page if self.services => "servicestab_tables",
                DNode::Page => "processestab_tables",
                DNode::List if self.services => "svcList",
                DNode::List => "cpuList",
            }),
            UIA_ClassNamePropertyId => s(match n {
                DNode::Host => "TmWindow",
                DNode::Page => "Page",
                DNode::List => "WdcListView",
            }),
            UIA_FrameworkIdPropertyId => s("DirectUI"),
            UIA_IsControlElementPropertyId | UIA_IsContentElementPropertyId if n != DNode::List => VARIANT::from(false),
            UIA_IsKeyboardFocusablePropertyId if n != DNode::List => VARIANT::from(false),
            UIA_IsEnabledPropertyId if n != DNode::List => VARIANT::from(true),
            _ => VARIANT::default(),
        })
    }

    fn HostRawElementProvider(&self) -> windows::core::Result<IRawElementProviderSimple> {
        let h = match self.node {
            DNode::Host => self.dui,
            DNode::List => self.list,
            DNode::Page => 0,
        };
        if h != 0 {
            unsafe { UiaHostProviderFromHwnd(HWND(h as *mut _)) }
        } else {
            Err(windows::core::Error::empty())
        }
    }
}

impl IRawElementProviderFragment_Impl for DetailsProvider_Impl {
    fn Navigate(&self, dir: NavigateDirection) -> windows::core::Result<IRawElementProviderFragment> {
        let target = match (self.node, dir) {
            (DNode::Host, NavigateDirection_FirstChild | NavigateDirection_LastChild) => Some(DNode::Page),
            (DNode::Page, NavigateDirection_Parent) => Some(DNode::Host),
            (DNode::Page, NavigateDirection_FirstChild | NavigateDirection_LastChild) => Some(DNode::List),
            (DNode::List, NavigateDirection_Parent) => Some(DNode::Page),
            _ => None,
        };
        match target {
            Some(t) => self.make(t).cast(),
            None => Err(windows::core::Error::empty()),
        }
    }

    fn GetRuntimeId(&self) -> windows::core::Result<*mut SAFEARRAY> {
        if self.node != DNode::Page {
            return Ok(std::ptr::null_mut());
        }
        unsafe {
            let sa = SafeArrayCreateVector(VT_I4, 0, 2);
            let a = UiaAppendRuntimeId as i32;
            SafeArrayPutElement(sa, &0i32, &a as *const i32 as *const _)?;
            SafeArrayPutElement(sa, &1i32, &1i32 as *const i32 as *const _)?;
            Ok(sa)
        }
    }

    fn BoundingRectangle(&self) -> windows::core::Result<UiaRect> {
        if self.node != DNode::Page {
            return Ok(UiaRect::default());
        }
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(HWND(self.dui as *mut _), &mut r);
        }
        Ok(UiaRect { left: r.left as f64, top: r.top as f64, width: (r.right - r.left) as f64, height: (r.bottom - r.top) as f64 })
    }

    fn GetEmbeddedFragmentRoots(&self) -> windows::core::Result<*mut SAFEARRAY> {
        Ok(std::ptr::null_mut())
    }

    fn SetFocus(&self) -> windows::core::Result<()> {
        Ok(())
    }

    fn FragmentRoot(&self) -> windows::core::Result<IRawElementProviderFragmentRoot> {
        self.make(DNode::Host).cast()
    }
}

impl IRawElementProviderFragmentRoot_Impl for DetailsProvider_Impl {
    fn ElementProviderFromPoint(&self, _x: f64, _y: f64) -> windows::core::Result<IRawElementProviderFragment> {
        self.make(DNode::Page).cast()
    }

    fn GetFocus(&self) -> windows::core::Result<IRawElementProviderFragment> {
        Err(windows::core::Error::empty())
    }
}

/// The list's window belongs to the DataGrid element under the page.
impl IRawElementProviderHwndOverride_Impl for DetailsProvider_Impl {
    fn GetOverrideProviderForHwnd(&self, hwnd: HWND) -> windows::core::Result<IRawElementProviderSimple> {
        if hwnd.0 as isize == self.list {
            Ok(self.make(DNode::List))
        } else {
            Err(windows::core::Error::empty())
        }
    }
}

impl IValueProvider_Impl for DetailsProvider_Impl {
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

const DETAILS_PROP: PCWSTR = w!("TaskmanDetailsUia");

/// Serves the Details tree from the `DirectUIHWND` that holds the list: call from its window
/// procedure for WM_GETOBJECT. The provider lives in a window property.
pub fn details_get_object(hwnd: HWND, wp: WPARAM, lp: LPARAM) -> Option<LRESULT> {
    if lp.0 as i32 != UiaRootObjectId {
        return None;
    }
    unsafe {
        let raw = GetPropW(hwnd, DETAILS_PROP).0 as *const IRawElementProviderSimple;
        if raw.is_null() {
            return None;
        }
        Some(UiaReturnRawElementProvider(hwnd, wp, lp, &*raw))
    }
}

/// Attaches the Details (or Services) provider to its `DirectUIHWND` (`dui`) for the list
/// window `list`.
pub fn details_attach(dui: HWND, list: HWND, services: bool) {
    let p: IRawElementProviderSimple = DetailsProvider { node: DNode::Host, dui: dui.0 as isize, list: list.0 as isize, services }.into();
    let raw = Box::into_raw(Box::new(p));
    unsafe {
        let _ = SetPropW(dui, DETAILS_PROP, Some(HANDLE(raw as *mut _)));
    }
}

/// Releases the provider before the window goes away.
pub fn details_detach(dui: HWND) {
    unsafe {
        let raw = RemovePropW(dui, DETAILS_PROP).unwrap_or_default().0 as *mut IRawElementProviderSimple;
        let _ = UiaReturnRawElementProvider(dui, WPARAM(0), LPARAM(0), None::<&IRawElementProviderSimple>);
        if !raw.is_null() {
            drop(Box::from_raw(raw));
        }
    }
}
