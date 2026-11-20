//! The Processes list: the original's DirectUI `AtmView` (column header `AtmColumnHeader`,
//! rows `TmViewRow`, group headers `TmGroupHeader`) drawn with Direct2D into a composition
//! surface behind a transparent XAML ScrollViewer, which supplies scroll bars, wheel and touch
//! scrolling and pointer input for the rows. The header above the ScrollViewer takes its
//! pointer input through the GridHost element.
//!
//! Sources: the UIFILE identifiers (`re\dui-uifile-identifiers.txt`: `TmGroupHeaderName`
//! padding rect(14rp,10rp,0rp,7rp), `TmViewRow` 28rp, `SortArrow` topcenter), the column
//! catalog and flags (columns.md, tm-model `columns`), the decompiled header code
//! (`HandleColumnHeaderClicked`, `_UpdateSortArrow`, `SelectColumns`,
//! `AtmView::_UpdateSortOnSelectedColumnHeader`) and screenshots of the real app at 100 %.

use crate::data::UiData;
use crate::gfx::{rect, utf16, Gfx, IconCache, Surface};
use crate::scrollbars::ScrollBars;
use crate::uia::{self, Access};
use crate::theme::{heat_level, Mode, Palette, Rgba};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use tm_model::columns::{self as cols, flags, ColumnDef, ColumnState};
use tm_model::views::{Row, RowKind};
use tm_xaml::Windows::UI::Xaml::Controls::{Canvas, ScrollViewer};
use tm_xaml::Windows::UI::Xaml::FrameworkElement;
use windows::core::Result;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Vector2;

/// settings.json `ListSettings` tab id of the Processes list.
pub const PROCESSES_TAB: u32 = 0;
/// settings.json `ListSettings` tab id of the Users list.
pub const USERS_TAB: u32 = 4;
/// settings.json `ListSettings` tab id of the Startup apps list.
pub const STARTUP_TAB: u32 = 3;
/// settings.json `ListSettings` tab id of the App history list.
pub const APP_HISTORY_TAB: u32 = 2;

/// Which of the original's DirectUI lists a grid is: the Processes page's, or the Users page's
/// (the same `AtmView` with the Users columns, `TmUsersPageView[WithNpu]`, one row per
/// session with the session's processes as its children).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Processes,
    Users,
    /// The Startup apps page's `AtmView` (`TmStartupPageView`): one row per startup item.
    Startup,
    /// The App history page's `AtmView` (`TmAppHistoryPageView`): one row per app.
    AppHistory,
}

impl Tab {
    pub fn settings_id(self) -> u32 {
        match self {
            Tab::Processes => PROCESSES_TAB,
            Tab::Users => USERS_TAB,
            Tab::Startup => STARTUP_TAB,
            Tab::AppHistory => APP_HISTORY_TAB,
        }
    }

    /// A header without heat columns' totals (flag 0x200000 on every column): 32 px, 34 with
    /// the focus box on any item, with the smaller sort chevron.
    fn short_header(self) -> bool {
        matches!(self, Tab::Startup | Tab::AppHistory)
    }

    /// The page's line above the header: Startup apps' "Last BIOS time", App history's
    /// "Resource usage since ..." and "Delete usage history" (measured: the header 56 px below
    /// the command bar's divider).
    pub fn band(self) -> f32 {
        match self {
            Tab::Startup => BIOS_BAND,
            Tab::AppHistory => USAGE_BAND,
            _ => 0.0,
        }
    }
}

fn view_of(tab: Tab, d: &UiData) -> &tm_model::views::ProcessesView {
    match tab {
        Tab::Processes => &d.processes,
        Tab::Users => &d.users,
        Tab::Startup => &d.startup,
        Tab::AppHistory => &d.app_history,
    }
}

/// Header height (observed: 48 px from the command bar to the header's divider line). The
/// focused header item draws a 1 px border outside its content, so when the focused item is
/// one of the two-line (heat-mapped) columns the header grows by 2 px (observed: 50 px with
/// the focus box on CPU, 48 with it on Name or with no focus box).
const HEADER_H: f32 = 48.0;
/// The Startup apps and App history header has no heat columns' totals: 32 px, and 34 while
/// an item shows the focus box (observed on App history: 34 after navigation, 32 once the
/// focus moves to the rows or the window is deactivated).
const HEADER_H_SHORT: f32 = 32.0;
/// The Startup apps page's "Last BIOS time" line above the header (measured: the header 47 px
/// below the command bar's divider); the XAML page puts GridHost below it.
pub const BIOS_BAND: f32 = 47.0;
pub const USAGE_BAND: f32 = 56.0;
/// Where the band's text is drawn (the layout box's left and top).
const BAND_TEXT_X: f32 = 16.0;
const BAND_TEXT_Y: f32 = 12.0;
const BAND_LINK_Y: f32 = 29.0;
const ROW_H: f32 = 28.0;
/// `TmGroupHeaderName`: 16 px text with padding 14/10/0/7 -> 38 px rows.
const GROUP_H: f32 = 38.0;
const CHEVRON_X: f32 = 20.0;
const ICON_X: f32 = 37.0;
const TEXT_X: f32 = 59.0;
const INDENT: f32 = 24.0;
const PAD: f32 = 6.0;
const FONT: f32 = 12.0;
/// Pixels either side of a column edge that start a resize.
const RESIZE_SLOP: f32 = 4.0;
/// A header press becomes a column drag once the pointer is more than this far from the press
/// (observed: 5 px starts it, SM_CXDRAG).
const DRAG_SLOP: f32 = 4.0;
/// Header items slide to their new places over this long while a column is dragged, easing in
/// and out quadratically (measured on the original, 23 samples of a 176 px slide: 14 % of the
/// way at 91 ms, 48 % at 162 ms, 85 % at 245 ms, there at about 350 ms; of the curves tried
/// this one fits best, at 335 ms).
const SLIDE_S: f32 = 0.335;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum VKind {
    Section,
    Item,
}

#[derive(Clone, Debug)]
struct VRow {
    key: String,
    kind: VKind,
    row_kind: RowKind,
    depth: u8,
    expandable: bool,
    expanded: bool,
    /// Text per catalog column.
    cells: Vec<String>,
    /// Heat value per catalog column; NaN = no tint.
    heat: Vec<f64>,
    icon: Option<String>,
    /// The green leaf in the Status cell: the process is in efficiency mode, or for a group
    /// row any member is (observed: Firefox (41), Signal (5) groups).
    efficiency: bool,
    /// The process is suspended, or for a group row a member is; the pause glyph shows when
    /// the row is also immersive or a broker (`SetStatusColumnTextAndIcon` 0x140019fb4).
    suspended: bool,
    pid: Option<u32>,
    hwnd: Option<usize>,
    members: Vec<u32>,
    /// A group of one package's processes.
    package_group: bool,
    /// A user row's session.
    session: Option<u32>,
    /// A startup item's key.
    startup: Option<u64>,
    /// An App history entry's key.
    app: Option<u64>,
    /// A service child row's service name.
    service: Option<String>,
    /// The Name cell's text without the " (n)" count.
    name: String,
}

/// The selected row, for its context menu and commands.
#[derive(Clone, Debug)]
pub struct Selection {
    pub kind: RowKind,
    pub expandable: bool,
    pub expanded: bool,
    pub pid: Option<u32>,
    pub hwnd: Option<usize>,
    pub members: Vec<u32>,
    /// A user row's session.
    pub session: Option<u32>,
    /// A startup item's key.
    pub startup: Option<u64>,
    /// An App history entry's key.
    pub app: Option<u64>,
    /// A service child row's service name.
    pub service: Option<String>,
    /// The Name cell's text without the " (n)" count (the item's name at WAI+0x70 in the
    /// original's confirmations).
    pub name: String,
}

#[derive(Clone, Copy, Debug)]
enum Drag {
    /// Left button down on a header item; becomes a column move after DRAG_SLOP.
    Press { col: usize, x: f32 },
    /// Moving a column: the pointer is at `x`; the item's ghost is `x - start` from its slot
    /// (`start` is where the pointer was when the drag began).
    Move { col: usize, x: f32, start: f32 },
    Resize { col: usize, x: f32, width: f32 },
}

/// What the shell must do after a grid input event.
#[derive(Debug, Default)]
pub struct Outcome {
    /// Column layout or sort changed: persist it.
    pub columns_changed: bool,
    /// Effective grouping changed by a sort (`_UpdateSortOnSelectedColumnHeader`).
    pub grouping_changed: bool,
    /// The selection changed (command bar state).
    pub selection_changed: bool,
    /// Show the header's column menu at the cursor.
    pub header_menu: bool,
    /// Show the row context menu for the selected row at the cursor.
    pub row_menu: bool,
    /// App history's "Delete usage history" was invoked through UI Automation.
    pub reset_usage: bool,
}

pub struct Grid {
    tab: Tab,
    defs: Vec<ColumnDef>,
    cols: Vec<ColumnState>,
    /// Visible catalog indices in display order.
    vis: Vec<usize>,
    /// Taken out while drawing so the draw closure can read the rest of the grid.
    surface: Option<Surface>,
    scroller: ScrollViewer,
    content: Canvas,
    empty_state: FrameworkElement,
    /// A filter matched nothing: the original hides the whole list, header included, behind
    /// the "No filter results" state.
    no_results: bool,
    rows: Vec<VRow>,
    /// Top of each row in content coordinates, plus the total height at the end.
    row_y: Vec<f32>,
    header_totals: HashMap<&'static str, String>,
    /// The Startup apps page's "Last BIOS time: " and its value ("21.1 seconds").
    bios: Option<(String, String)>,
    /// The App history page's "Resource usage since ..." line.
    usage: Option<String>,
    /// The App history page's band above the header (`UsageHost`), and the "Delete usage
    /// history" link's rectangle in it (DIPs) once drawn.
    band_surface: Option<Surface>,
    link_rect: Option<(f32, f32, f32, f32)>,
    /// The rows' visible width (without the vertical bar), from the last layout.
    view_w: f32,
    expanded: HashSet<String>,
    selected: Option<String>,
    hover: Option<usize>,
    hdr_hover: Option<usize>,
    /// Keyboard focus on a header item (visible index). The original starts with focus on the
    /// sorted column's header and draws it boxed (observed at start-up in two launches).
    hdr_focus: Option<usize>,
    /// The header focus came from a press: the item shows the focus fill without the border
    /// until a key moves the focus (observed).
    hdr_mouse: bool,
    /// Up on the first item under a group header: the original moves its focus to the
    /// (unmarked) group header first and to the column header only on the next Up.
    up_at_group: bool,
    /// Keyboard focus on a cell of the selected row (visible column index), entered with
    /// Right (observed: Right expands a collapsed item, the next Right focuses the Status cell,
    /// Name is skipped going right and reached going left; Left from Name acts on the row).
    /// None is the row itself.
    cell: Option<usize>,
    focused: bool,
    /// Keyboard cues (`WM_CHANGEUISTATE`): the row focus rectangle shows only after keyboard
    /// input; observed: none after a click on a row or its chevron until a key is pressed.
    cues: bool,
    /// The window is the active one (observed: the original drops the row focus frame, and on
    /// Startup apps and App history the 2 px it adds, while another window is active, but keeps
    /// the header item's box).
    active: bool,
    drag: Option<Drag>,
    /// `GroupingOn` (View > Group by type).
    grouping_setting: bool,
    /// Groups shown: the setting while sorted by Name; sorting by any other column hides them.
    grouped: bool,
    resource_pct: [bool; 3],
    filter: String,
    data: Option<std::sync::Arc<UiData>>,
    scroll_x: f32,
    scroll_y: f32,
    extent: (f32, f32),
    header_h: f32,
    bars: ScrollBars,
    /// The empty `CtrlNotifySink` DirectUI keeps at the vertical bar's rectangle (observed on
    /// Processes and Startup apps: `Pane "" CtrlNotifySink` under TmWindow, childless, before
    /// Page "Tables", where the bar is), shown while the bar shows.
    sink: Option<windows::Win32::Foundation::HWND>,
    /// Keyboard focus holder and UI Automation provider (uia.rs).
    access: Access,
    /// Item types for the automation ids, from the last snapshot.
    snap_types: HashMap<String, u32>,
    /// Each group's number for its automation id, and the next number. The original's data
    /// layer numbers aggregators 1, 2, 3... in creation order for the session
    /// (`AggregatorDataUnit::s_aggregatorCounter`, pre-incremented in every aggregation pass)
    /// and the row id is 0xFFFFFFFF00000000 | number; a number is never reused.
    group_ids: HashMap<String, u64>,
    next_group_id: u64,
    /// The child rows of collapsed items, for UI Automation only: the original exposes them as
    /// offscreen TreeItems (built only while a client is listening).
    hidden: HashMap<String, Vec<VRow>>,
    /// The page is the one shown (the scroll bars are windows and must hide with it).
    visible: bool,
    /// Each row's place in the last displayed order. Ties under the sort keep it, as in the
    /// original, whose `TmListSorter` sorts a persistent list stably (`_SortAll`, and per
    /// refresh `SortEntries` over the changed entries merged by list position in
    /// `MergeSublists`), with new entries linked at the end; so after sorting by CPU and back
    /// by Name, equal names stay in their CPU order.
    order_rank: HashMap<String, u64>,
    next_rank: u64,
    /// While a column is dragged: the other header items' slide to their places in the order
    /// the drop would give (catalog column -> left edge from, to, since).
    slides: HashMap<usize, (f32, f32, std::time::Instant)>,
    text: Vec<u16>,
    dirty: bool,
}

impl Grid {
    #[allow(clippy::too_many_arguments)]
    pub fn new(gfx: &Gfx, page: &FrameworkElement, parent: windows::Win32::Foundation::HWND, tab: Tab, dark: bool, npu: bool, saved: Option<Vec<ColumnState>>, grouping: bool, resource_pct: [bool; 3]) -> Result<Self> {
        let find = |n: &str| page.FindName(&windows::core::HSTRING::from(n));
        let host: FrameworkElement = windows::core::Interface::cast(&find("GridHost")?)?;
        let scroller: ScrollViewer = windows::core::Interface::cast(&find("Scroller")?)?;
        let content: Canvas = windows::core::Interface::cast(&find("ScrollContent")?)?;
        let empty_state: FrameworkElement = windows::core::Interface::cast(&find("EmptyState")?)?;
        let surface = Surface::new_opaque(gfx, &host)?;
        let defs = match tab {
            Tab::Processes => cols::processes_catalog(npu),
            Tab::Users => cols::users_catalog(npu),
            Tab::Startup => cols::startup_catalog(),
            Tab::AppHistory => cols::app_history_catalog(),
        };
        // The Users list has no group headers.
        let grouping = grouping && tab == Tab::Processes;
        let mut cols = cols::merge_saved(&defs, saved.as_deref());
        // The original greys NPU and NPU engine out of the column menu on a machine without an
        // NPU (flag 0x04000000 in its own ListSettings here) until the GPU monitor reports one
        // (`set_npu_present`).
        for (d, c) in defs.iter().zip(cols.iter_mut()) {
            if d.element_id.starts_with("TmColNpu") {
                c.flags |= tm_model::columns::flags::UNAVAILABLE;
            }
        }
        let name_sorted = cols.first().is_some_and(cols::is_sorted);
        let access = Access::new(parent)?;
        let bars = ScrollBars::new(access.hwnd, dark);
        let sink = crate::perfuia::make_sink(access.hwnd);
        if let Some(s) = sink {
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(s, windows::Win32::UI::WindowsAndMessaging::SW_HIDE);
            }
        }
        {
            let mut m = access.model.lock().unwrap();
            m.vbar_hwnd = bars.vbar.0 as isize;
            m.hbar_hwnd = bars.hbar.0 as isize;
            // the Startup list's items and panes are laid out as the Users list's
            m.users = matches!(tab, Tab::Users | Tab::Startup | Tab::AppHistory);
            m.startup = tab == Tab::Startup;
            m.app_history = tab == Tab::AppHistory;
        }
        let mut g = Grid {
            sink,
            tab,
            defs,
            cols,
            vis: Vec::new(),
            surface: Some(surface),
            scroller,
            content,
            empty_state,
            no_results: false,
            rows: Vec::new(),
            row_y: vec![0.0],
            header_totals: HashMap::new(),
            bios: None,
            usage: None,
            band_surface: if tab == Tab::AppHistory {
                find("UsageHost").ok().and_then(|e| windows::core::Interface::cast::<FrameworkElement>(&e).ok()).and_then(|h| Surface::new_opaque(gfx, &h).ok())
            } else {
                None
            },
            link_rect: None,
            view_w: 0.0,
            expanded: HashSet::new(),
            selected: None,
            hover: None,
            hdr_hover: None,
            hdr_focus: None,
            hdr_mouse: false,
            up_at_group: false,
            cell: None,
            focused: false,
            cues: true,
            active: true,
            drag: None,
            grouping_setting: grouping,
            grouped: grouping && name_sorted,
            resource_pct,
            filter: String::new(),
            data: None,
            scroll_x: 0.0,
            scroll_y: 0.0,
            extent: (0.0, 0.0),
            header_h: 0.0,
            bars,
            access,
            snap_types: HashMap::new(),
            group_ids: HashMap::new(),
            next_group_id: 1,
            hidden: HashMap::new(),
            visible: false,
            order_rank: HashMap::new(),
            next_rank: 0,
            slides: HashMap::new(),
            text: Vec::with_capacity(128),
            dirty: true,
        };
        g.update_visible();
        g.hdr_focus = g.sorted_visible();
        g.set_header_height();
        Ok(g)
    }

    pub fn tab_kind(&self) -> Tab {
        self.tab
    }

    pub fn scroller(&self) -> &ScrollViewer {
        &self.scroller
    }

    pub fn content(&self) -> &Canvas {
        &self.content
    }

    pub fn host(&self) -> &FrameworkElement {
        self.surf().host()
    }

    fn surf(&self) -> &Surface {
        self.surface.as_ref().expect("grid surface")
    }

    pub fn columns(&self) -> &[ColumnState] {
        &self.cols
    }

    pub fn defs(&self) -> &[ColumnDef] {
        &self.defs
    }

    pub fn resource_pct(&self) -> [bool; 3] {
        self.resource_pct
    }

    /// An unavailable column is not shown either, whatever its hidden flag says.
    fn update_visible(&mut self) {
        let mut v: Vec<usize> = (0..self.cols.len()).filter(|&i| !cols::is_hidden(&self.cols[i]) && self.cols[i].flags & flags::UNAVAILABLE == 0).collect();
        v.sort_by_key(|&i| self.cols[i].order);
        self.vis = v;
    }

    fn sorted_col(&self) -> usize {
        self.cols.iter().position(cols::is_sorted).unwrap_or(0)
    }

    fn sorted_visible(&self) -> Option<usize> {
        let s = self.sorted_col();
        self.vis.iter().position(|&i| i == s)
    }

    /// The header grows by the focus box's border when it is on its tallest items: a two-line
    /// column, or any column of a header without totals.
    fn set_header_height(&mut self) {
        let short = self.tab.short_header();
        let grows = self.focused && !self.hdr_mouse && self.hdr_focus.and_then(|v| self.vis.get(v)).is_some_and(|&i| short || self.defs[i].heat());
        let base = if short { HEADER_H_SHORT } else { HEADER_H };
        let h = base + if grows { 2.0 } else { 0.0 };
        if h != self.header_h {
            self.header_h = h;
            self.layout_bars();
            self.dirty = true;
        }
        // after the height, so the focus event's rectangles are the new ones
        self.sync_frame();
        self.sync_header_focus();
    }

    /// The header item with the keyboard focus, for automation clients: a focus event when it
    /// moves (observed: Narrator reads "Name Sorted (ascending). Press Enter to change
    /// sorting., header item" when the list is activated with the header focused).
    fn sync_header_focus(&mut self) {
        let id = self.hdr_focus.and_then(|v| self.vis.get(v)).map(|&i| self.defs[i].element_id.to_string());
        let changed = {
            let mut m = self.access.model.lock().unwrap();
            let changed = m.hdr_focus != id;
            m.hdr_focus = id.clone();
            changed
        };
        if changed && self.focused {
            match id {
                Some(id) => self.access.header_focused(&id),
                None => {
                    if let Some(k) = self.selected.clone() {
                        self.access.selection_changed(&k, true);
                    }
                }
            }
        }
    }

    pub fn set_data(&mut self, data: std::sync::Arc<UiData>) {
        self.set_npu_present(data.snap.gpu.has_npu);
        self.data = Some(data);
        self.rebuild();
    }

    /// `WdcMonitor::UpdateNpuHeaders` (`AtmView::UpdateNpuColumns`, the GPU monitor's message
    /// 0x4e6): without an NPU the NPU columns are unavailable and not shown; when one appears
    /// they are available again and show unless the user hid them.
    fn set_npu_present(&mut self, on: bool) {
        let mut changed = false;
        for (d, c) in self.defs.iter().zip(self.cols.iter_mut()) {
            if d.element_id.starts_with("TmColNpu") && (c.flags & flags::UNAVAILABLE == 0) != on {
                c.flags ^= flags::UNAVAILABLE;
                changed = true;
            }
        }
        if changed {
            self.update_visible();
            if self.hdr_focus.is_some_and(|v| v >= self.vis.len()) {
                self.hdr_focus = self.sorted_visible();
            }
            self.dirty = true;
        }
    }

    pub fn set_filter(&mut self, f: &str) {
        if self.filter != f {
            self.filter = f.to_string();
            self.rebuild();
        }
    }

    /// View > Group by type: the setting and the shown state together.
    pub fn set_grouping_setting(&mut self, on: bool) {
        self.grouping_setting = on;
        if self.grouped != on {
            self.grouped = on;
            self.rebuild();
        }
    }

    pub fn grouped(&self) -> bool {
        self.grouped
    }

    pub fn set_resource_pct(&mut self, which: usize, on: bool) {
        if which < 3 && self.resource_pct[which] != on {
            self.resource_pct[which] = on;
            self.rebuild();
        }
    }

    pub fn set_focused(&mut self, f: bool) {
        if self.focused != f {
            self.focused = f;
            self.set_header_height();
            self.dirty = true;
            self.access.model.lock().unwrap().focused = f;
            if f {
                let hdr = self.access.model.lock().unwrap().hdr_focus.clone();
                match hdr {
                    Some(id) => self.access.header_focused(&id),
                    None => {
                        if let Some(k) = self.selected.clone() {
                            self.access.selection_changed(&k, true);
                        }
                    }
                }
            }
        }
    }

    /// Where a row menu opened from the keyboard goes: the selected item's bottom-left.
    pub fn menu_anchor(&self) -> Option<(i32, i32)> {
        self.access.item_bottom_left(self.selected.as_deref()?)
    }

    pub fn set_active(&mut self, a: bool) {
        if self.active != a {
            self.active = a;
            self.dirty = true;
        }
    }

    pub fn expand_all(&mut self, expand: bool) {
        if expand {
            if let Some(d) = self.data.clone() {
                for s in &view_of(self.tab, &d).sections {
                    for (i, r) in s.rows.iter().enumerate() {
                        if s.rows.get(i + 1).is_some_and(|n| n.depth > r.depth) {
                            self.expanded.insert(row_key(r));
                        }
                    }
                }
            }
        } else {
            self.expanded.clear();
        }
        self.rebuild();
    }

    pub fn needs_redraw(&self) -> bool {
        self.dirty || self.sliding()
    }

    /// Header items are still sliding (redraw every frame, and once more after the last step
    /// so the items end exactly in place).
    fn sliding(&self) -> bool {
        self.slides.values().any(|&(_, _, t0)| t0.elapsed().as_secs_f32() < SLIDE_S + 0.05)
    }

    /// Where the dragged column would go and the ghost's left edge (content x). Observed: the
    /// column takes the place of the column whose undragged rectangle the pointer is over (CPU
    /// moves as soon as the pointer enters it, and moves back when the pointer leaves it even
    /// where CPU no longer is), its own place over its own rectangle, the first place left of
    /// that (Name stays first), the last past the last column. The ghost never goes left of the
    /// first place and has no limit on the right.
    fn drop_order(&self, col: usize, x: f32, start: f32) -> (Vec<usize>, f32) {
        let xs = self.xs();
        let n = self.vis.len();
        let v = self.vis.iter().position(|&i| i == col).unwrap_or(0);
        let left = (xs[v] + x - start).max(xs[1.min(n)]);
        let px = x + self.scroll_x;
        let k = if px >= xs[n] { n - 1 } else { (0..n).rfind(|&k| px >= xs[k]).unwrap_or(0) };
        let mut order: Vec<usize> = self.vis.iter().copied().filter(|&i| i != col).collect();
        order.insert(k.clamp(1, order.len()), col);
        (order, left)
    }

    /// Left edges of the columns laid out in `order`.
    fn lefts(&self, order: &[usize]) -> HashMap<usize, f32> {
        let mut x = 0.0;
        let mut m = HashMap::new();
        for &i in order {
            m.insert(i, x);
            x += self.cols[i].width as f32;
        }
        m
    }

    /// Starts the header items sliding towards the drop order's places.
    fn retarget_slides(&mut self, order: &[usize]) {
        let to = self.lefts(order);
        let now = std::time::Instant::now();
        let cur = self.slide_lefts();
        for (&i, &t) in &to {
            let from = cur.get(&i).copied().unwrap_or(t);
            match self.slides.get(&i) {
                Some(&(_, t_old, _)) if t_old == t => {}
                _ => {
                    self.slides.insert(i, (from, t, now));
                }
            }
        }
    }

    /// The header items' left edges now (sliding or at rest).
    fn slide_lefts(&self) -> HashMap<usize, f32> {
        let xs = self.xs();
        let mut m: HashMap<usize, f32> = self.vis.iter().enumerate().map(|(v, &i)| (i, xs[v])).collect();
        for (&i, &(from, to, t0)) in &self.slides {
            let u = (t0.elapsed().as_secs_f32() / SLIDE_S).min(1.0);
            let e = if u < 0.5 { 2.0 * u * u } else { 1.0 - 2.0 * (1.0 - u) * (1.0 - u) };
            m.insert(i, from + (to - from) * e);
        }
        m
    }

    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn selected_pid(&self) -> Option<u32> {
        self.selected_row().and_then(|r| r.pid)
    }

    fn selected_row(&self) -> Option<&VRow> {
        let key = self.selected.as_ref()?;
        self.rows.iter().find(|r| &r.key == key)
    }

    /// The App history page's "Resource usage since ..." line, once the monitor has started.
    pub fn usage_text(&self) -> Option<&str> {
        self.usage.as_deref()
    }

    /// A press at (x, y) in the App history band falls on "Delete usage history".
    pub fn link_hit(&self, x: f32, y: f32) -> bool {
        self.link_rect.is_some_and(|(l, t, r, b)| x >= l && x < r && y >= t && y < b)
    }

    /// The App history band: the line in the text color and the link in the link color, both
    /// 12 px with GDI widths and ClearType like DirectUI's (`LastUpdateText`, `ResetUsageData`:
    /// boxes at 13,12 and 13,29, the text 3 px into each (measured)).
    fn render_band(&mut self, gfx: &Gfx, pal: &Palette) -> Result<()> {
        let Some(mut bs) = self.band_surface.take() else { return Ok(()) };
        let usage = self.usage.clone();
        let mut link = None;
        let r = bs.draw(gfx, |dc, _w, _h| unsafe {
            dc.Clear(Some(&pal.background.d2d()));
            let Some(t) = &usage else { return Ok(()) };
            let brush = dc.CreateSolidColorBrush(&pal.text.d2d(), None)?;
            let f = gfx.format(FONT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, false);
            let mut text = Vec::new();
            utf16(t, &mut text);
            dc.DrawText(&text, &f, &rect(BAND_TEXT_X, BAND_TEXT_Y, 2000.0, BAND_TEXT_Y + 16.0), &brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_GDI_CLASSIC);
            let l = tm_res::mui(38504);
            utf16(l, &mut text);
            brush.SetColor(&pal.link.d2d());
            dc.DrawText(&text, &f, &rect(BAND_TEXT_X, BAND_LINK_Y, 2000.0, BAND_LINK_Y + 16.0), &brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_GDI_CLASSIC);
            let w = crate::uia::text_width_at(l, FONT).ceil() + 6.0;
            link = Some((13.0, 29.0, 13.0 + w, 44.0));
            Ok(())
        });
        self.band_surface = Some(bs);
        self.link_rect = link;
        r.map(|_| ())
    }

    pub fn has_selection(&self) -> bool {
        self.selected_row().is_some_and(|r| r.kind == VKind::Item)
    }

    /// The selected row is a process or group row (End task applies).
    pub fn selection_is_process(&self) -> bool {
        self.selected_row().is_some_and(|r| matches!(r.row_kind, RowKind::Process | RowKind::Group))
    }

    pub fn selection_info(&self) -> Option<Selection> {
        self.selected_row().filter(|r| r.kind == VKind::Item).map(|r| Selection {
            kind: r.row_kind,
            expandable: r.expandable,
            expanded: r.expanded,
            pid: r.pid,
            hwnd: r.hwnd,
            members: r.members.clone(),
            session: r.session,
            startup: r.startup,
            app: r.app,
            service: r.service.clone(),
            name: r.name.clone(),
        })
    }

    pub fn toggle_selected(&mut self) {
        if let Some(i) = self.selected.as_ref().and_then(|k| self.rows.iter().position(|r| &r.key == k)) {
            if self.rows[i].expandable {
                self.toggle(i);
            }
        }
    }

    fn rebuild(&mut self) {
        let Some(data) = self.data.clone() else { return };
        let view = view_of(self.tab, &data);
        self.header_totals.clear();
        // `_SetBIOSPostTime` 0x1401b68f0: "%.1f" into "%1 seconds" (37605) after "Last BIOS
        // time: " (37604); the line stays hidden without a POST time
        if self.tab == Tab::Startup {
            self.bios = data.snap.startup.as_ref().and_then(|s| s.bios_seconds).map(|v| (tm_res::mui(37604).to_string(), tm_res::fmt(tm_res::mui(37605), &[&format!("{v:.1}")])));
        }
        if self.tab == Tab::AppHistory {
            self.usage = data.snap.app_history.as_ref().map(|h| usage_line(h.begin, tm_data::apphistory::show_all() && h.admin));
        }
        for (k, c) in &view.headers {
            self.header_totals.insert(*k, c.text.clone());
        }
        let needle = self.filter.trim().to_lowercase();
        let ctx = HeatCtx::new(&data);
        // observed: an immersive process shows its package's logo, a desktop process its Start
        // menu shortcut's icon or else its file's (`WdcApplicationsMonitor::ResolveImageIcon`
        // 0x1400273b4, `_HandleIconRequest` 0x14002320c); per process, (own key, logo key)
        let paths: HashMap<u32, (String, Option<String>)> = data
            .snap
            .processes
            .iter()
            .map(|p| {
                let logo = (!p.info.aumid.is_empty()).then(|| format!("{}{}", crate::gfx::LOGO, p.info.aumid));
                let key = match &logo {
                    Some(l) if p.info.ui_context == Some(1) => l.clone(),
                    _ if p.info.image_path.is_empty() => String::new(),
                    _ => format!("{}{}", crate::gfx::APP, p.info.image_path),
                };
                (p.pid, (key, logo))
            })
            .collect();
        let sort_i = self.sorted_col();
        let sort_cell = self.defs[sort_i].cell;
        let asc = cols::is_ascending(&self.cols[sort_i]);
        let eco = tm_res::mui(36016);
        let mut out = Vec::with_capacity(512);
        let want_hidden = crate::uia::Access::listening();
        let mut hidden: HashMap<String, Vec<VRow>> = HashMap::new();
        // Rows seen for the first time join the order at its end, in the data's order.
        for r in view.sections.iter().flat_map(|s| s.rows.iter()) {
            let k = row_key(r);
            if !self.order_rank.contains_key(&k) {
                self.order_rank.insert(k, self.next_rank);
                self.next_rank += 1;
            }
        }
        let ranks = std::mem::take(&mut self.order_rank);
        let rank_of: HashMap<*const Row, u64> = view.sections.iter().flat_map(|s| s.rows.iter()).map(|r| (r as *const Row, ranks.get(&row_key(r)).copied().unwrap_or(u64::MAX))).collect();
        let rank = |r: &Row| rank_of.get(&(r as *const Row)).copied().unwrap_or(u64::MAX);
        let by = |a: &Row, b: &Row| compare_rows(a, b, sort_cell, asc).then_with(|| rank(a).cmp(&rank(b)));
        for sec in &view.sections {
            let mut items = top_items(&sec.rows);
            items.sort_by(|a, b| by(a.0, b.0));
            let mut sec_rows = Vec::new();
            for (top, children) in items {
                let top_match = needle.is_empty() || matches(top, &needle);
                let child_match: Vec<&Row> = if needle.is_empty() || top_match {
                    children.clone()
                } else {
                    children.iter().copied().filter(|c| matches(c, &needle)).collect()
                };
                if !top_match && child_match.is_empty() {
                    continue;
                }
                let key = row_key(top);
                let expandable = !children.is_empty();
                // A filter that matches only children opens the parent.
                let expanded = expandable && (self.expanded.contains(&key) || (!needle.is_empty() && !top_match));
                let mut vr = self.vrow(top, key, 0, expandable, expanded, &ctx, &paths);
                // observed: under a filter a user's count is its matching processes
                // (`_AtmUpdateUsersChildren` -> `UpdateChildCount` with the visible children)
                if top.kind == RowKind::User && !needle.is_empty() && !child_match.is_empty() {
                    let n = child_match.len();
                    let base = match vr.cells[0].rsplit_once(" (") {
                        Some((b, c)) if c.ends_with(')') && c[..c.len() - 1].chars().all(|d| d.is_ascii_digit()) => b.to_string(),
                        _ => vr.cells[0].clone(),
                    };
                    vr.cells[0] = if n > 1 { format!("{base} ({n})") } else { base };
                }
                if top.kind == RowKind::Group {
                    vr.efficiency = children.iter().any(|c| c.cells.get("Status").is_some_and(|s| s.text == eco));
                    vr.suspended = children.iter().any(|c| c.cells.get("Status").is_some_and(|s| s.text == tm_res::mui(32212)));
                }
                sec_rows.push(vr);
                if expandable && (expanded || want_hidden) {
                    let mut kids = child_match;
                    // Process members follow the sort; window and service rows keep their names' order.
                    if kids.iter().all(|k| k.kind == RowKind::Process) {
                        kids.sort_by(|a, b| by(a, b));
                    } else {
                        kids.sort_by(|a, b| compare_text(name_of(a), name_of(b)));
                    }
                    let kid_rows = kids.into_iter().map(|c| {
                        let k = row_key(c);
                        self.vrow(c, k, 1, false, false, &ctx, &paths)
                    });
                    if expanded {
                        sec_rows.extend(kid_rows);
                    } else {
                        hidden.insert(row_key(top), kid_rows.collect());
                    }
                }
            }
            if self.grouped {
                let n = sec_rows.iter().filter(|r| r.depth == 0).count();
                if n == 0 {
                    continue;
                }
                let mut cells = vec![String::new(); self.defs.len()];
                cells[0] = format!("{} ({})", sec.group, n);
                out.push(VRow {
                    key: format!("h:{}", sec.group),
                    kind: VKind::Section,
                    row_kind: RowKind::Group,
                    depth: 0,
                    expandable: false,
                    expanded: false,
                    cells,
                    heat: vec![f64::NAN; self.defs.len()],
                    icon: None,
                    efficiency: false,
                    suspended: false,
                    pid: None,
                    hwnd: None,
                    members: Vec::new(),
                    package_group: false,
                    session: None,
                    startup: None,
                    app: None,
                    service: None,
                    name: String::new(),
                });
            }
            out.extend(sec_rows);
        }
        if !self.grouped {
            // One list of the top-level items (with their children) sorted by the sort column.
            let mut blocks: Vec<(usize, Vec<VRow>)> = Vec::new();
            let mut order = 0;
            for r in out.drain(..) {
                if r.depth == 0 {
                    blocks.push((order, vec![r]));
                    order += 1;
                } else if let Some(b) = blocks.last_mut() {
                    b.1.push(r);
                }
            }
            let rows_by_key: HashMap<String, &Row> = view.sections.iter().flat_map(|s| s.rows.iter()).filter(|r| r.depth == 0).map(|r| (row_key(r), r)).collect();
            blocks.sort_by(|a, b| match (rows_by_key.get(&a.1[0].key), rows_by_key.get(&b.1[0].key)) {
                (Some(x), Some(y)) => by(x, y),
                _ => a.0.cmp(&b.0),
            });
            out = blocks.into_iter().flat_map(|b| b.1).collect();
        }
        // The displayed order (with each collapsed item's hidden children after it) is the
        // order the next sort keeps for ties; rows not displayed (filtered out, hidden children
        // nobody listens for) keep their order after it; rows gone from the data are dropped.
        let mut new_ranks: HashMap<String, u64> = HashMap::with_capacity(ranks.len());
        let mut n = 0u64;
        for r in &out {
            new_ranks.insert(r.key.clone(), n);
            n += 1;
            if let Some(kids) = hidden.get(&r.key) {
                for k in kids {
                    new_ranks.insert(k.key.clone(), n);
                    n += 1;
                }
            }
        }
        let live: HashSet<String> = view.sections.iter().flat_map(|s| s.rows.iter()).map(row_key).collect();
        // observed on Startup apps: a filter doesn't change the tie order; once it is cleared
        // the rows are back in their order from before (not checked on Processes and Users)
        if self.tab == Tab::Startup && !needle.is_empty() {
            new_ranks.clear();
            n = 0;
        }
        for (k, v) in ranks {
            if live.contains(&k) && !new_ranks.contains_key(&k) {
                new_ranks.insert(k, n + v);
            }
        }
        self.next_rank += n;
        let ranks = new_ranks;
        self.order_rank = ranks;
        self.rows = out;
        let mut y = 0.0;
        self.row_y.clear();
        for r in &self.rows {
            self.row_y.push(y);
            y += if r.kind == VKind::Section { GROUP_H } else { ROW_H };
        }
        self.row_y.push(y);
        self.snap_types = self
            .rows
            .iter()
            .chain(hidden.values().flatten())
            .filter(|r| r.kind == VKind::Item)
            .map(|r| {
                // a user row is item type 1, with 0x10000000 for the own session (observed id
                // "268435457:1")
                // a startup item's own type (0x2000, 0x8000 for a missing file, 0x22000 packaged)
                if r.row_kind == RowKind::Startup {
                    let t = r.startup.and_then(|k| data.snap.startup.as_ref()?.items.iter().find(|i| i.key == k).map(|i| i.item_type)).unwrap_or(0x2000);
                    return (r.key.clone(), t);
                }
                // an App history entry's own type (2 desktop, 0x22 special, 0x40000 package,
                // 0x80000 package of several apps, 0x1040000 Settings)
                if r.row_kind == RowKind::AppHistory {
                    let t = r.app.and_then(|k| data.snap.app_history.as_ref()?.entries.iter().find(|e| e.key == k).map(|e| e.item_type as u32)).unwrap_or(2);
                    return (r.key.clone(), t);
                }
                if r.row_kind == RowKind::User {
                    let own = r.session.is_some_and(|id| data.snap.sessions.iter().any(|s| s.id == id && s.current));
                    return (r.key.clone(), 1 | if own { 0x1000_0000 } else { 0 });
                }
                let pid = match r.row_kind {
                    RowKind::Group => r.members.first().copied(),
                    _ => r.pid,
                };
                let mut t = crate::menus::item_type(Some(&*data.snap), r.row_kind, pid, r.hwnd);
                if r.row_kind == RowKind::Group {
                    // observed: a group's UI flag is its own, 0x100000 for a package group
                    // (Terminal, Calculator: 0x80100002), none otherwise (Discord: 0x80000002),
                    // whatever its first member is
                    use crate::menus::item::{BROKER, IMMERSIVE};
                    t &= !(IMMERSIVE | BROKER);
                    if r.package_group {
                        t |= IMMERSIVE;
                    }
                }
                (r.key.clone(), t)
            })
            .collect();
        // Groups seen for the first time take the next numbers: observed in the original's
        // first pass, groups by ancestry before package groups (1-11 Discord, Vivaldi, ...,
        // 12-17 XBOX, Start, ...); later numbers interleave as the data layer's async data
        // arrives, which can't be reproduced. Each kind goes in data order.
        let groups: Vec<(&String, bool, u32)> = self
            .rows
            .iter()
            .chain(hidden.values().flatten())
            .filter(|r| r.kind == VKind::Item && r.row_kind == RowKind::Group)
            .map(|r| (&r.key, r.package_group, r.members.first().copied().unwrap_or(0)))
            .collect();
        let live: HashSet<&String> = groups.iter().map(|g| g.0).collect();
        self.group_ids.retain(|k, _| live.contains(k));
        let mut new: Vec<(bool, usize, String)> = groups
            .iter()
            .filter(|g| !self.group_ids.contains_key(g.0))
            .map(|&(k, pkg, pid)| (pkg, data.snap.processes.iter().position(|p| p.pid == pid).unwrap_or(usize::MAX), k.clone()))
            .collect();
        new.sort();
        for (_, _, k) in new {
            self.group_ids.insert(k, self.next_group_id);
            self.next_group_id += 1;
        }
        self.hidden = hidden;
        let no_results = self.rows.is_empty() && !needle.is_empty();
        if no_results != self.no_results {
            self.no_results = no_results;
            if self.visible {
                self.layout_bars();
            }
        }
        let _ = self.empty_state.SetVisibility(if no_results {
            tm_xaml::Windows::UI::Xaml::Visibility::Visible
        } else {
            tm_xaml::Windows::UI::Xaml::Visibility::Collapsed
        });
        self.update_extent();
        // the rows were re-sorted and re-indexed: the hover goes to the row under the cursor
        // (observed: the original keeps a resting pointer's row highlighted across refreshes)
        self.rehover();
        self.update_uia();
        self.dirty = true;
    }

    #[allow(clippy::too_many_arguments)]
    fn vrow(&self, r: &Row, key: String, depth: u8, expandable: bool, expanded: bool, ctx: &HeatCtx, paths: &HashMap<u32, (String, Option<String>)>) -> VRow {
        let heat: Vec<f64> = self
            .defs
            .iter()
            .map(|c| {
                if r.kind == RowKind::AppHistory {
                    // `TmGetHeatMappedColorByIndex`: the level `_AdjustHeatMaps` gave a column
                    // that got data, or any column once its class's levels were computed after
                    // the entry was made (observed: every cell tinted within a second of the
                    // first view, zero cells at level 1), as the value the grid's level steps put
                    // in that level
                    let ready = r.heat_ready[usize::from(c.cell != "CPU time")];
                    let h = tm_model::views::APP_HISTORY_HEAT.iter().position(|&n| n == c.cell).map(|i| r.app_heat[i]).unwrap_or(0);
                    let l = h & !tm_model::views::HEAT_DATA;
                    return if c.heat() && l > 0 && (h & tm_model::views::HEAT_DATA != 0 || ready) { [0.5, 20.0, 50.0, 70.0, 90.0][(l.min(5) - 1) as usize] } else { f64::NAN };
                }
                if c.heat() && !matches!(r.kind, RowKind::Window | RowKind::Service) {
                    ctx.heat(c.cell, r)
                } else {
                    f64::NAN
                }
            })
            .collect();
        let cells: Vec<String> = self
            .defs
            .iter()
            .enumerate()
            .map(|(i, c)| {
                let text = r.cells.get(c.cell).map(|x| x.text.clone()).unwrap_or_default();
                // Resource values > Percents: the share the heat map uses (`PROCRESUSAGE[5..7]`).
                let pct = match c.cell {
                    "Memory" => self.resource_pct[0],
                    "Disk" => self.resource_pct[1],
                    "Network" => self.resource_pct[2],
                    _ => false,
                };
                if pct && !text.is_empty() && !heat[i].is_nan() {
                    format!("{:.1}%", heat[i])
                } else {
                    text
                }
            })
            .collect();
        let icon_pid = match r.kind {
            RowKind::Group => r.icon_pid.or(r.members.first().copied()),
            RowKind::User | RowKind::Startup | RowKind::AppHistory => None,
            _ => r.pid,
        };
        // a package group is immersive: its root's package logo whatever the root's own icon
        // (Terminal's root may be a console host)
        let icon = icon_pid.and_then(|p| paths.get(&p)).map(|(key, logo)| match logo {
            Some(l) if r.package_group => l.clone(),
            _ => key.clone(),
        });
        // a user row shows the account picture (`_SetSessionIcon`)
        let icon = match r.kind {
            RowKind::User => r.session.and_then(|id| self.data.as_ref()?.snap.sessions.iter().find(|s| s.id == id).map(|s| format!("{}{}", crate::gfx::USER, s.sid))),
            // `WdcStartupMonitor::_SetIcon` 0x140039e68: the file's icon, a packaged task's logo
            RowKind::Startup => r.startup.and_then(|k| self.data.as_ref()?.snap.startup.as_ref()?.items.iter().find(|i| i.key == k).map(|i| i.icon.clone())),
            // `_SetIcon` 0x140022a0c: the executable's shell icon, an app's logo; the stacked
            // icon for "Uninstalled processes" and "Remote processes", the default icon for
            // System and System interrupts (an empty key is the stock application icon)
            RowKind::AppHistory => r.app.and_then(|k| self.data.as_ref()?.snap.app_history.as_ref()?.entries.iter().find(|e| e.key == k).map(|e| e.icon.clone())),
            _ => icon,
        };
        let efficiency = r.cells.get("Status").is_some_and(|c| c.text == tm_res::mui(36016));
        let suspended = r.cells.get("Status").is_some_and(|c| c.text == tm_res::mui(32212));
        VRow { key, kind: VKind::Item, row_kind: r.kind, depth, expandable, expanded, cells, heat, icon, efficiency, suspended, pid: r.pid, hwnd: r.hwnd, members: r.members.clone(), package_group: r.package_group, session: r.session, startup: r.startup, app: r.app, service: r.service.clone(), name: r.base_name.clone().unwrap_or_else(|| name_of(r).to_string()) }
    }

    /// The Status cell's glyph, its (light, dark) color, and the strings for its automation
    /// name and help (the group's; the process's is the next): the efficiency leaf, or the pause
    /// glyph of a suspended immersive process or broker (`SetStatusColumnTextAndIcon`).
    fn status_glyph(&self, r: &VRow) -> Option<(&'static str, (u32, u32), u32, u32)> {
        if r.efficiency {
            return Some(("\u{F1E8}", (0x0F7B0F, 0x6CCB5F), 36016, 39012));
        }
        let uwp = self.snap_types.get(&r.key).is_some_and(|t| t & 0x30_0000 != 0);
        (r.suspended && uwp).then_some(("\u{F2D9}", (0x9D5D00, 0xFCE100), 36005, 39010))
    }

    /// Visible columns' left edges in content coordinates, plus the right edge of the last.
    fn xs(&self) -> Vec<f32> {
        let mut xs = Vec::with_capacity(self.vis.len() + 1);
        let mut x = 0.0;
        for &i in &self.vis {
            xs.push(x);
            x += self.cols[i].width as f32;
        }
        xs.push(x);
        xs
    }

    /// The row's item element in content x as inclusive pixel columns (the original's
    /// TmViewItemSelector, measured): a top-level item from 1 px right of the list's edge to
    /// 2 px past the last column, a child item from its indent (7 + 24 per level) to 1 px past
    /// the last column. Its focus rectangle runs along these columns and its hover and
    /// selection fills cover them; the pointer outside them hits no row.
    fn item_span(&self, depth: u8) -> (f32, f32) {
        let end = self.xs().last().copied().unwrap_or(0.0);
        if depth == 0 && matches!(self.tab, Tab::Startup | Tab::AppHistory) {
            // observed: a startup item's fills run to the list's right edge past the columns
            (1.0, (end + 2.0).max(self.view_w - 1.0))
        } else if depth == 0 {
            (1.0, end + 2.0)
        } else {
            (7.0 + depth as f32 * INDENT, end + 1.0)
        }
    }

    /// The rows of the expanded top-level item `i` (itself through its last child), when it has
    /// children shown.
    fn item_block(&self, i: usize) -> Option<(usize, usize)> {
        let r = self.rows.get(i)?;
        if r.kind != VKind::Item || r.depth != 0 || !r.expanded {
            return None;
        }
        let mut last = i;
        while last + 1 < self.rows.len() && self.rows[last + 1].depth > 0 {
            last += 1;
        }
        (last > i).then_some((i, last))
    }

    /// Row under a content point, if the point is on the row's item (see `item_span`); rows of
    /// an expanded item take the top-level item's span, which contains them.
    fn row_hit(&self, x: f32, y: f32) -> Option<usize> {
        let i = self.row_at(y)?;
        let (l, r) = self.item_span(0);
        (x >= l && x < r + 1.0).then_some(i)
    }

    fn update_extent(&mut self) {
        let (w, _) = self.surf().size();
        // Rows highlight and take clicks across the whole viewport.
        let total_w = (self.xs().last().copied().unwrap_or(0.0) + 1.0).max(w);
        let total_h = *self.row_y.last().unwrap_or(&0.0);
        if (total_w, total_h) != self.extent {
            self.extent = (total_w, total_h);
            let fe: FrameworkElement = windows::core::Interface::cast(&self.content).unwrap();
            let _ = fe.SetWidth(total_w as f64);
            let _ = fe.SetHeight(total_h as f64);
        }
        self.layout_bars();
    }

    /// Bar thickness in DIPs.
    fn bar_dip(&self) -> f32 {
        let s = self.surface.as_ref().map(|s| s.scale).unwrap_or(1.0).max(0.5);
        let parent = unsafe { windows::Win32::UI::WindowsAndMessaging::GetParent(self.bars.vbar).unwrap_or_default() };
        ScrollBars::thickness(parent) as f32 / s
    }

    /// Which bars the content needs, given the list area (DIPs).
    fn needs_bars(&self, w: f32, h: f32) -> (bool, bool) {
        if self.no_results {
            return (false, false);
        }
        let t = self.bar_dip();
        let content_w = self.xs().last().copied().unwrap_or(0.0);
        let content_h = *self.row_y.last().unwrap_or(&0.0);
        let mut v = content_h > h;
        let hz = content_w > w - if v { t } else { 0.0 };
        if hz && !v {
            v = content_h > h - t;
        }
        (v, hz)
    }

    /// Places the scroll bars over the list's right and bottom edges, sizes the ScrollViewer
    /// to the area they leave, and sets their ranges.
    pub fn layout_bars(&mut self) {
        let Some(sf) = self.surface.as_ref() else { return };
        let (w, h) = sf.size();
        let list_h = (h - self.header_h - 1.0).max(0.0);
        let (v, hz) = self.needs_bars(w, list_h);
        let t = self.bar_dip();
        if let Ok(sfe) = windows::core::Interface::cast::<FrameworkElement>(&self.scroller) {
            // the Startup apps page's GridHost starts below its "Last BIOS time" line; the
            // scroller (which takes the pointer input) shares ContentArea's top with it
            let band = self.tab.band();
            let _ = sfe.SetMargin(tm_xaml::Windows::UI::Xaml::Thickness {
                Left: 0.0,
                Top: (band + self.header_h) as f64 + 1.0,
                Right: if v { t as f64 } else { 0.0 },
                Bottom: if hz { t as f64 } else { 0.0 },
            });
        }
        let Some(origin) = windows::core::Interface::cast::<tm_xaml::Windows::UI::Xaml::UIElement>(sf.host())
            .ok()
            .and_then(|e| e.TransformToVisual(None).ok())
            .and_then(|tr| tr.TransformPoint(windows::Foundation::Point { X: 0.0, Y: 0.0 }).ok())
        else {
            return;
        };
        let s = sf.scale;
        let px = |d: f32| (d * s).round() as i32;
        // observed: the original's DirectUI host starts 1 px in from the content card's inner
        // edge (x 58 of the frame, where the clone's GridHost is at 57); the drawn columns line
        // up already, so only the host window and the automation rectangles move
        let inset = px(1.0).max(1);
        let full = windows::Win32::Foundation::RECT { left: px(origin.X) + inset, top: px(origin.Y), right: px(origin.X + w), bottom: px(origin.Y + h) };
        let area = windows::Win32::Foundation::RECT { left: 0, top: px(origin.Y + self.header_h + 1.0) - full.top, right: full.right - full.left, bottom: full.bottom - full.top };
        let view_w = w - if v { t } else { 0.0 };
        self.view_w = view_w;
        let view_h = list_h - if hz { t } else { 0.0 };
        let content_w = self.xs().last().copied().unwrap_or(0.0);
        let content_h = *self.row_y.last().unwrap_or(&0.0);
        let vi = v.then(|| (self.scroll_y.round() as i32, view_h.max(1.0) as i32, content_h.ceil() as i32 - 1));
        let hi = hz.then(|| (self.scroll_x.round() as i32, view_w.max(1.0) as i32, content_w.ceil() as i32 - 1));
        let visible = self.visible;
        self.bars.layout(area, vi, hi, visible);
        if let Some(s) = self.sink {
            use windows::Win32::UI::WindowsAndMessaging::*;
            let shown = self.bars.shown().0;
            unsafe {
                match self.bars.rects().first().filter(|_| shown) {
                    Some(r) => {
                        let _ = SetWindowPos(s, Some(HWND_BOTTOM), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_SHOWWINDOW);
                    }
                    None => {
                        let _ = ShowWindow(s, SW_HIDE);
                    }
                }
            }
        }
        // The host covers the list; it shows only where the bars are.
        self.access.place(full, visible, self.bars.rects());
        let mut sc = windows::Win32::Foundation::POINT { x: full.left, y: full.top };
        unsafe {
            let parent = windows::Win32::UI::WindowsAndMessaging::GetAncestor(self.access.hwnd, windows::Win32::UI::WindowsAndMessaging::GA_ROOT);
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(parent, &mut sc);
        }
        let mut m = self.access.model.lock().unwrap();
        m.origin = (sc.x as f32, sc.y as f32);
        m.scale = s;
        m.size = (w - inset as f32 / s, h);
        m.header_h = self.header_h;
        m.band = self.tab.band();
        m.bios = self.bios.clone();
        m.usage = self.usage.clone();
        m.view = (view_w, view_h);
        m.scroll = (self.scroll_x, self.scroll_y);
        m.content = (content_w, content_h);
        let screen = |r: &windows::Win32::Foundation::RECT| windows::Win32::Foundation::RECT { left: r.left + sc.x, top: r.top + sc.y, right: r.right + sc.x, bottom: r.bottom + sc.y };
        let rects = self.bars.rects();
        let (sv, sh) = self.bars.shown();
        m.vbar = sv.then(|| screen(&rects[0]));
        m.hbar = sh.then(|| screen(&rects[if sv { 1 } else { 0 }]));
    }

    /// A wheel turn forwarded by the access window: 3 rows per notch vertically (the system's
    /// wheel lines), 20 DIPs horizontally.
    pub fn wheel(&mut self, delta: i16, horizontal: bool) {
        use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWHEELSCROLLCHARS, SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
        let notches = delta as f32 / 120.0;
        // observed: the original's list scrolls 10 px per wheel line (30 px a notch with the
        // default 3 lines, 10 with 1); a page per notch when the setting is "one screen".
        // Horizontal: 10 px per wheel character (inferred).
        let mut n = 3u32;
        unsafe {
            let _ = SystemParametersInfoW(if horizontal { SPI_GETWHEELSCROLLCHARS } else { SPI_GETWHEELSCROLLLINES }, 0, Some(&mut n as *mut u32 as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        }
        let page = self.surf().size().1 - self.header_h;
        let step = if n == u32::MAX { page } else { n as f32 * 10.0 };
        let (x, y) = if horizontal { (Some((self.scroll_x + notches * step).max(0.0)), None) } else { (None, Some((self.scroll_y - notches * step).max(0.0))) };
        let _ = self.uia_action(uia::Action::ScrollTo(x, y));
    }

    /// Gives the list the keyboard focus (its access window).
    pub fn focus(&self) {
        self.access.focus();
    }

    /// The window that holds the list's keyboard focus.
    pub fn focus_window(&self) -> windows::Win32::Foundation::HWND {
        self.access.hwnd
    }

    /// Rebuilds the automation snapshot from the rows.
    fn update_uia(&mut self) {
        let xs = self.xs();
        let sorted = self.sorted_col();
        let columns: Vec<uia::Col> = self
            .vis
            .iter()
            .enumerate()
            .map(|(v, &ci)| {
                let d = &self.defs[ci];
                let label = tm_res::mui(d.header).to_string();
                let total = if d.heat() { self.header_totals.get(d.cell).cloned() } else { None };
                // _UpdateColumnHeaderAccName: "%1 %2" / "%1 %2 %3" with the total and the sort
                // state, then "Press Enter to change sorting."
                let mut name = label.clone();
                if let Some(t) = &total {
                    name = format!("{name} {t}");
                }
                if ci == sorted {
                    name = format!("{name} {}", tm_res::mui(if cols::is_ascending(&self.cols[ci]) { 37150 } else { 37151 }));
                }
                let name = format!("{name}. {}", tm_res::mui(48128));
                let help = if d.tooltip != 0 { tm_res::mui(d.tooltip).to_string() } else { String::new() };
                uia::Col { id: d.element_id.to_string(), label, name, total, help, x0: xs[v], x1: xs[v + 1] }
            })
            .collect();
        let mut items: Vec<uia::Item> = Vec::new();
        let mut groups: Vec<uia::Group> = Vec::new();
        let mut top = Vec::new();
        let mut shown = Vec::new();
        let mut last_top: Option<usize> = None;
        // Each laid-out row, followed (for a collapsed item) by its hidden children.
        let mut seq: Vec<(&VRow, Option<usize>)> = Vec::with_capacity(self.rows.len());
        for (i, r) in self.rows.iter().enumerate() {
            seq.push((r, Some(i)));
            if r.expandable && !r.expanded {
                if let Some(kids) = self.hidden.get(&r.key) {
                    seq.extend(kids.iter().map(|k| (k, None)));
                }
            }
        }
        for (r, laid) in seq {
            if r.kind == VKind::Section {
                let id = match groups.len() {
                    0 => "TmGroupHeader_Apps",
                    1 => "TmGroupHeader_Background",
                    _ => "TmGroupHeader_Windows",
                };
                let name = r.cells[0].rsplit_once(" (").map(|(b, _)| b.to_string()).unwrap_or_else(|| r.cells[0].clone());
                groups.push(uia::Group { id, name, value: r.cells[0].clone(), items: Vec::new() });
                continue;
            }
            let idx = items.len();
            // "Name (N)" -> "Name. N instances." (48352).
            let name = match r.cells[0].rsplit_once(" (") {
                Some((b, n)) if n.ends_with(')') && n[..n.len() - 1].chars().all(|c| c.is_ascii_digit()) => format!("{b}. {}{}", &n[..n.len() - 1], tm_res::mui(48352)),
                _ => r.cells[0].clone(),
            };
            let flags = self.snap_types.get(&r.key).copied().unwrap_or(0);
            let id = match r.row_kind {
                RowKind::Window => r.hwnd.unwrap_or(0) as u64,
                RowKind::Group => 0xFFFF_FFFF_0000_0000 | self.group_ids.get(&r.key).copied().unwrap_or(0),
                RowKind::User => r.session.unwrap_or(0) as u64,
                RowKind::Startup => r.startup.unwrap_or(0),
                RowKind::AppHistory => r.app.unwrap_or(0),
                _ => r.pid.unwrap_or(0) as u64,
            };
            let parent = if r.depth > 0 { last_top } else { None };
            let group = if self.grouped && !groups.is_empty() { Some(groups.len() - 1) } else { None };
            items.push(uia::Item {
                key: r.key.clone(),
                name,
                aid: format!("{flags}:{id}"),
                cells: self.vis.iter().map(|&ci| r.cells[ci].clone()).collect(),
                children: Vec::new(),
                parent,
                group,
                expandable: r.expandable,
                expanded: r.expanded,
                y: laid.map_or(f32::NAN, |i| self.row_y[i]),
                h: laid.map_or(ROW_H, |i| self.row_y[i + 1] - self.row_y[i]),
                // observed: a hidden child's cells give its place among all the rows (201 for a
                // collapsed user's 201st process)
                row: if laid.is_some() { shown.len() } else { idx },
                // TmStatusIcon's help: 39012 on a group row, 39013 on a process
                status_icon: self.status_glyph(r).map(|(_, _, name, help)| (tm_res::mui(name).to_string(), tm_res::mui(if r.row_kind == RowKind::Group { help } else { help + 1 }).to_string())),
            });
            if laid.is_some() {
                shown.push(idx);
            }
            if r.depth == 0 {
                last_top = Some(idx);
                match group {
                    Some(g) => groups[g].items.push(idx),
                    None => top.push(idx),
                }
            } else if let Some(p) = parent {
                items[p].children.push(idx);
            }
        }
        let index = items.iter().enumerate().map(|(i, it)| (it.key.clone(), i)).collect();
        let selected = self.selected.as_ref().and_then(|k| items.iter().position(|it| &it.key == k));
        {
            let mut m = self.access.model.lock().unwrap();
            m.columns = columns;
            m.grouped = self.grouped;
            m.groups = groups;
            m.items = items;
            m.top = top;
            m.index = index;
            m.selected = selected;
            m.focused = self.focused;
            m.shown = shown;
            m.scroll = (self.scroll_x, self.scroll_y);
        }
        self.access.structure_changed();
    }

    /// The selection changed: tell automation clients.
    fn selection_event(&mut self) {
        self.sync_frame();
        let key = self.selected.clone();
        {
            let mut m = self.access.model.lock().unwrap();
            m.selected = key.as_ref().and_then(|k| m.index.get(k).copied());
            m.focused = self.focused;
        }
        if let Some(k) = key {
            self.access.selection_changed(&k, self.focused);
        }
    }

    /// Applies an action a UI Automation client asked for.
    pub fn uia_action(&mut self, a: uia::Action) -> Outcome {
        let mut o = Outcome::default();
        match a {
            uia::Action::Select(k) => {
                if let Some(i) = self.rows.iter().position(|r| r.key == k) {
                    self.set_cell(None);
                    o.selection_changed = self.selected.as_deref() != Some(&k);
                    self.selected = Some(k);
                    self.ensure_visible(i);
                    self.dirty = true;
                    self.selection_event();
                }
            }
            uia::Action::Reveal(k) => {
                if !self.rows.iter().any(|r| r.key == k) {
                    let parent = self.hidden.iter().find(|(_, kids)| kids.iter().any(|c| c.key == k)).map(|(p, _)| p.clone());
                    if let Some(i) = parent.and_then(|p| self.rows.iter().position(|r| r.key == p)) {
                        self.toggle(i);
                    }
                }
                if let Some(i) = self.rows.iter().position(|r| r.key == k) {
                    self.ensure_visible(i);
                }
            }
            uia::Action::Expand(k, want) => {
                if let Some(i) = self.rows.iter().position(|r| r.key == k) {
                    if self.rows[i].expandable && self.rows[i].expanded != want {
                        self.toggle(i);
                    }
                }
            }
            uia::Action::Sort(id) => {
                if let Some(ci) = self.defs.iter().position(|d| d.element_id == id) {
                    o = self.sort_by(ci);
                }
            }
            uia::Action::ScrollTo(x, y) => {
                let px = x.and_then(|v| windows::Foundation::PropertyValue::CreateDouble(v.max(0.0) as f64).ok()).and_then(|v| windows::core::Interface::cast::<windows::Foundation::IReference<f64>>(&v).ok());
                let py = y.and_then(|v| windows::Foundation::PropertyValue::CreateDouble(v.max(0.0) as f64).ok()).and_then(|v| windows::core::Interface::cast::<windows::Foundation::IReference<f64>>(&v).ok());
                let _ = self.scroller.ChangeViewWithOptionalAnimation(px.as_ref(), py.as_ref(), None, true);
            }
            uia::Action::Focus => self.focus(),
            uia::Action::FocusRows => {
                if self.hdr_focus.take().is_some() {
                    self.set_header_height();
                    self.dirty = true;
                }
            }
            uia::Action::ResetUsage => o.reset_usage = true,
        }
        o
    }

    /// App history adds every row again (Show history for all processes changed).
    pub fn reset_view(&mut self) {
        self.dirty = true;
    }

    /// The page was shown or hidden.
    pub fn set_visible(&mut self, v: bool) {
        self.visible = v;
        if v {
            self.layout_bars();
        } else {
            self.bars.hide();
            self.access.hide();
        }
    }

    pub fn set_theme(&self, dark: bool) {
        self.bars.set_theme(dark);
    }

    /// WM_VSCROLL / WM_HSCROLL from one of this list's bars; false if `bar` isn't one of them.
    pub fn on_scrollbar(&mut self, bar: windows::Win32::Foundation::HWND, code: u32) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GetScrollInfo, SB_CTL, SCROLLINFO, SIF_ALL};
        let Some(vertical) = self.bars.owns(bar) else { return false };
        let mut si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_ALL, ..Default::default() };
        unsafe {
            let _ = GetScrollInfo(bar, SB_CTL, &mut si);
        }
        let max = (si.nMax + 1 - si.nPage as i32) as f32;
        let (pos, line) = if vertical { (self.scroll_y, ROW_H) } else { (self.scroll_x, 20.0) };
        let t = crate::scrollbars::target(code, pos, line, si.nPage as f32, max, si.nTrackPos);
        let v = windows::Foundation::PropertyValue::CreateDouble(t as f64).ok().and_then(|v| windows::core::Interface::cast::<windows::Foundation::IReference<f64>>(&v).ok());
        let _ = if vertical {
            self.scroller.ChangeViewWithOptionalAnimation(None, v.as_ref(), None, true)
        } else {
            self.scroller.ChangeViewWithOptionalAnimation(v.as_ref(), None, None, true)
        };
        true
    }

    /// Reads the ScrollViewer offsets; returns true when they changed.
    pub fn sync_scroll(&mut self) -> bool {
        let x = self.scroller.HorizontalOffset().unwrap_or(0.0) as f32;
        let y = self.scroller.VerticalOffset().unwrap_or(0.0) as f32;
        if x != self.scroll_x || y != self.scroll_y {
            self.scroll_x = x;
            self.scroll_y = y;
            self.dirty = true;
            self.layout_bars();
            self.rehover();
            return true;
        }
        false
    }

    pub fn on_resize(&mut self) {
        self.update_extent();
        self.dirty = true;
    }

    fn row_at(&self, content_y: f32) -> Option<usize> {
        if content_y < 0.0 || self.rows.is_empty() {
            return None;
        }
        let i = self.row_y.partition_point(|&t| t <= content_y);
        (i >= 1 && i - 1 < self.rows.len()).then(|| i - 1)
    }

    // ---- rows -------------------------------------------------------------------------------

    /// Pointer position in ScrollContent coordinates (already includes the scroll offset).
    pub fn pointer_moved(&mut self, x: f32, y: f32) {
        let h = self.row_hit(x, y);
        if h != self.hover {
            self.hover = h;
            self.dirty = true;
        }
    }

    /// XAML says the pointer left the rows. The island also says so while the pointer rests on
    /// a row (after a refresh changed the layout under it), so the hover goes only when the
    /// cursor really is off the rows.
    pub fn pointer_exited(&mut self) {
        self.rehover();
    }

    /// The hover follows the row under the cursor without a pointer move: after a refresh, a
    /// scroll or an exit.
    fn rehover(&mut self) {
        let h = if self.drag.is_none() { self.cursor_point().and_then(|(x, y)| self.row_hit(x, y)) } else { None };
        if h != self.hover {
            self.hover = h;
            self.dirty = true;
        }
    }

    /// The cursor in ScrollContent coordinates while it is over the rows: over this window's
    /// island inside the scroller's viewport, not over a scroll bar (the access host's), the
    /// header, a menu or another window.
    fn cursor_point(&self) -> Option<(f32, f32)> {
        use tm_xaml::Windows::UI::Xaml::UIElement;
        use windows::Win32::Foundation::POINT;
        use windows::Win32::Graphics::Gdi::ScreenToClient;
        use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GetCursorPos, IsChild, WindowFromPoint, GA_ROOT};
        if !self.visible {
            return None;
        }
        let scale = self.surface.as_ref()?.scale;
        let mut pt = POINT::default();
        unsafe {
            GetCursorPos(&mut pt).ok()?;
            let root = GetAncestor(self.access.hwnd, GA_ROOT);
            let hit = WindowFromPoint(pt);
            if hit.is_invalid() || GetAncestor(hit, GA_ROOT) != root || hit == self.access.host || IsChild(self.access.host, hit).as_bool() {
                return None;
            }
            let _ = ScreenToClient(root, &mut pt);
        }
        let origin = |e: &UIElement| e.TransformToVisual(None).ok()?.TransformPoint(windows::Foundation::Point { X: 0.0, Y: 0.0 }).ok();
        let sv: UIElement = windows::core::Interface::cast(&self.scroller).ok()?;
        let sfe: FrameworkElement = windows::core::Interface::cast(&self.scroller).ok()?;
        let content: UIElement = windows::core::Interface::cast(&self.content).ok()?;
        let (v, c) = (origin(&sv)?, origin(&content)?);
        content_point((pt.x, pt.y), scale, (v.X, v.Y, sfe.ActualWidth().ok()? as f32, sfe.ActualHeight().ok()? as f32), (c.X, c.Y))
    }

    /// Selects the row, or toggles it when the chevron was hit.
    pub fn pointer_pressed(&mut self, x: f32, y: f32) -> Outcome {
        let mut o = Outcome::default();
        if self.cues {
            self.cues = false;
            self.dirty = true;
        }
        let hit = self.row_hit(x, y).filter(|&i| self.rows[i].kind != VKind::Section);
        // observed (Users, the same AtmView): a click on the chevron selects the item as well
        let chevron_hit = hit.is_some_and(|i| self.rows[i].expandable && x - self.scroll_x.min(0.0) < ICON_X + self.rows[i].depth as f32 * INDENT);
        self.leave_header();
        // observed: a click beyond the last column focuses the list and keeps the selection
        let Some(i) = hit else { return o };
        self.set_cell(None);
        let key = self.rows[i].key.clone();
        if chevron_hit {
            self.toggle(i);
        }
        o.selection_changed = self.selected.as_deref() != Some(&key);
        self.selected = Some(key);
        self.dirty = true;
        if o.selection_changed {
            self.selection_event();
        }
        o
    }

    /// Right-click on a row: select it and ask for its menu.
    pub fn right_tapped(&mut self, x: f32, y: f32) -> Outcome {
        let mut o = self.pointer_pressed(x.max(ICON_X + 1.0), y);
        // observed (Users): the row's focus rectangle shows behind its menu
        self.cues = true;
        o.row_menu = self.has_selection();
        o
    }

    pub fn double_tapped(&mut self, x: f32, y: f32) {
        if let Some(i) = self.row_hit(x, y) {
            if self.rows[i].expandable {
                self.toggle(i);
            }
        }
    }

    fn toggle(&mut self, i: usize) {
        let key = self.rows[i].key.clone();
        let expanding = !self.expanded.remove(&key);
        if expanding {
            self.expanded.insert(key.clone());
        }
        self.rebuild();
        if expanding {
            self.reveal_children(&key);
        }
        // Narrator says "expanded" / "collapsed" (observed on the original)
        self.access.expand_changed(&key, expanding);
    }

    /// After an expand the original scrolls the new children into view, as far as keeping the
    /// parent row at the top allows (observed with Firefox's 40 children).
    fn reveal_children(&mut self, key: &str) {
        let Some(p) = self.rows.iter().position(|r| r.key == key) else { return };
        let depth = self.rows[p].depth;
        let mut last = p;
        while last + 1 < self.rows.len() && self.rows[last + 1].depth > depth {
            last += 1;
        }
        if last == p {
            return;
        }
        let view_h = self.surf().size().1 - self.header_h - 1.0;
        let bottom = self.row_y[last + 1];
        if bottom <= self.scroll_y + view_h {
            return;
        }
        let y = (bottom - view_h).min(self.row_y[p]);
        if let Ok(e) = windows::core::Interface::cast::<tm_xaml::Windows::UI::Xaml::UIElement>(&self.scroller) {
            let _ = e.UpdateLayout();
        }
        let v = windows::Foundation::PropertyValue::CreateDouble(y as f64)
            .ok()
            .and_then(|v| windows::core::Interface::cast::<windows::Foundation::IReference<f64>>(&v).ok());
        let _ = self.scroller.ChangeViewWithOptionalAnimation(None, v.as_ref(), None, true);
    }

    fn leave_header(&mut self) {
        if self.hdr_focus.take().is_some() {
            self.set_header_height();
            self.dirty = true;
        }
    }

    // ---- header -----------------------------------------------------------------------------

    /// (visible index, on the column's right-edge resizer) for a header x in view coordinates.
    fn header_hit(&self, x: f32) -> Option<(usize, bool)> {
        let cx = x + self.scroll_x;
        let xs = self.xs();
        for v in 0..self.vis.len() {
            if (cx - xs[v + 1]).abs() <= RESIZE_SLOP {
                return Some((v, true));
            }
        }
        (0..self.vis.len()).find(|&v| cx >= xs[v] && cx < xs[v + 1]).map(|v| (v, false))
    }

    /// Whether a header position is over a column resizer (for the cursor).
    pub fn header_resizer_at(&self, x: f32, y: f32) -> bool {
        !self.no_results && y < self.header_h && (matches!(self.drag, Some(Drag::Resize { .. })) || self.header_hit(x).is_some_and(|h| h.1))
    }

    /// Pointer over the header (GridHost coordinates).
    pub fn header_moved(&mut self, x: f32, y: f32) -> Outcome {
        let mut o = Outcome::default();
        match self.drag {
            Some(Drag::Resize { col, x: x0, width }) => {
                let min = self.cols[col].min_width as f32;
                let w = (width + x - x0).max(min).round() as u32;
                if w != self.cols[col].width {
                    self.cols[col].width = w;
                    self.update_extent();
                    self.dirty = true;
                    o.columns_changed = true;
                }
                return o;
            }
            // observed: the ghost moves with the pointer from where the drag began (a 6 px jump
            // leaves it in its slot; 5 px then 6 moves it 1 px)
            Some(Drag::Press { col, x: x0 }) if (x - x0).abs() > DRAG_SLOP && col != 0 => {
                let start = x;
                self.drag = Some(Drag::Move { col, x, start });
                self.slides.clear();
                let (order, _) = self.drop_order(col, x, start);
                self.retarget_slides(&order);
                self.dirty = true;
                return o;
            }
            Some(Drag::Move { col, start, .. }) => {
                self.drag = Some(Drag::Move { col, x, start });
                let (order, _) = self.drop_order(col, x, start);
                self.retarget_slides(&order);
                self.dirty = true;
                return o;
            }
            _ => {}
        }
        let h = if y < self.header_h { self.header_hit(x).map(|h| h.0) } else { None };
        if h != self.hdr_hover {
            self.hdr_hover = h;
            self.dirty = true;
        }
        o
    }

    pub fn header_exited(&mut self) {
        if self.drag.is_none() && self.hdr_hover.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn header_pressed(&mut self, x: f32, y: f32) {
        if y >= self.header_h || self.no_results {
            return;
        }
        let Some((v, resizer)) = self.header_hit(x) else { return };
        let col = self.vis[v];
        self.drag = Some(if resizer { Drag::Resize { col, x, width: self.cols[col].width as f32 } } else { Drag::Press { col, x } });
        if !resizer {
            // observed: the pressed item takes the header focus, shown as its fill only
            self.hdr_focus = Some(v);
            self.hdr_mouse = true;
            self.set_header_height();
            self.dirty = true;
        }
    }

    /// Left button released over the header: a click sorts, a drag moves the column.
    pub fn header_released(&mut self, x: f32, _y: f32) -> Outcome {
        let mut o = Outcome::default();
        match self.drag.take() {
            Some(Drag::Press { col, .. }) => {
                o = self.sort_by(col);
            }
            Some(Drag::Move { col, x: px, start }) => {
                // The order the header showed while dragging; the rows follow now.
                let (order, _) = self.drop_order(col, px, start);
                self.slides.clear();
                self.apply_visible_order(&order);
                // observed: the moved column keeps the focus at its new place
                if self.hdr_focus.is_some() {
                    self.hdr_focus = self.vis.iter().position(|&i| i == col);
                    self.set_header_height();
                }
                o.columns_changed = true;
                let _ = x;
            }
            Some(Drag::Resize { .. }) => o.columns_changed = true,
            None => {}
        }
        self.dirty = true;
        o
    }

    pub fn header_right_tapped(&mut self, _x: f32, y: f32) -> Outcome {
        Outcome { header_menu: y < self.header_h && !self.no_results, ..Default::default() }
    }

    /// Renumbers `ColOrder`: the given visible order first, hidden columns after in their
    /// previous order.
    fn apply_visible_order(&mut self, visible: &[usize]) {
        let mut hidden: Vec<usize> = (0..self.cols.len()).filter(|i| !visible.contains(i)).collect();
        hidden.sort_by_key(|&i| self.cols[i].order);
        for (o, &i) in visible.iter().chain(hidden.iter()).enumerate() {
            self.cols[i].order = o as u32;
        }
        self.update_visible();
        self.update_extent();
    }

    /// `HandleColumnHeaderClicked` + `_UpdateSortOnSelectedColumnHeader`.
    fn sort_by(&mut self, col: usize) -> Outcome {
        let mut o = Outcome { columns_changed: true, ..Default::default() };
        cols::click_sort(&mut self.cols, &self.defs, col);
        // Sorting by Name shows the groups again when Group by type is on; any other column
        // hides them while it is the sort column.
        let grouped = self.grouping_setting && col == 0;
        if grouped != self.grouped {
            self.grouped = grouped;
            o.grouping_changed = true;
        }
        self.rebuild();
        o
    }

    /// Header menu result: toggles a column (catalog index).
    pub fn toggle_column(&mut self, col: usize) -> bool {
        if col == 0 || col >= self.cols.len() || self.cols[col].flags & flags::UNAVAILABLE != 0 {
            return false;
        }
        self.cols[col].flags ^= flags::HIDDEN;
        if cols::is_hidden(&self.cols[col]) && cols::is_sorted(&self.cols[col]) {
            // Hiding the sort column sorts by Name.
            self.cols[col].flags &= !flags::SORTED;
            self.cols[0].flags |= flags::SORTED;
        }
        self.update_visible();
        if self.hdr_focus.is_some_and(|v| v >= self.vis.len()) {
            self.hdr_focus = self.sorted_visible();
        }
        self.set_header_height();
        self.rebuild();
        true
    }

    // ---- keyboard ---------------------------------------------------------------------------

    /// Header: Left/Right move between items, Enter/Space sort, Down enters the rows. Rows:
    /// Up/Down/PageUp/PageDown/Home/End move the selection, Right/Left expand/collapse, Up
    /// from the first row enters the header. Returns what changed.
    pub fn key(&mut self, vk: u16) -> Outcome {
        if !self.cues {
            self.cues = true;
            self.dirty = true;
        }
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SPACE, VK_UP};
        let mut o = Outcome::default();
        let k = windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk);
        if let Some(v) = self.hdr_focus {
            self.hdr_mouse = false;
            match k {
                VK_LEFT => self.hdr_focus = Some(v.saturating_sub(1)),
                VK_RIGHT => self.hdr_focus = Some((v + 1).min(self.vis.len().saturating_sub(1))),
                VK_HOME => self.hdr_focus = Some(0),
                VK_END => self.hdr_focus = Some(self.vis.len().saturating_sub(1)),
                VK_RETURN | VK_SPACE => {
                    let col = self.vis[v];
                    o = self.sort_by(col);
                    self.hdr_focus = self.vis.iter().position(|&i| i == col);
                }
                VK_DOWN => {
                    self.leave_header();
                    if self.selected.is_none() {
                        if let Some(t) = self.rows.iter().position(|r| r.kind == VKind::Item) {
                            self.selected = Some(self.rows[t].key.clone());
                            self.ensure_visible(t);
                            o.selection_changed = true;
                        }
                    }
                }
                _ => return o,
            }
            self.set_header_height();
            self.dirty = true;
            return o;
        }
        if self.rows.is_empty() {
            return o;
        }
        let cur = self.selected.as_ref().and_then(|k| self.rows.iter().position(|r| &r.key == k));
        let up_at_group = std::mem::take(&mut self.up_at_group);
        let view_h = self.surf().size().1 - self.header_h;
        let page = (view_h / ROW_H).max(1.0) as isize;
        let target: isize = match k {
            VK_DOWN => cur.map(|c| c as isize + 1).unwrap_or(0),
            VK_UP => {
                let first_item = self.rows.iter().position(|r| r.kind == VKind::Item);
                if cur.is_some() && cur == first_item && cur.is_some_and(|c| c > 0 && self.rows[c - 1].kind == VKind::Section) && !up_at_group {
                    self.up_at_group = true;
                    return o;
                }
                // observed on Users and Startup apps (no group header): Up on the first row
                // does nothing
                if cur.is_some() && cur == first_item && matches!(self.tab, Tab::Users | Tab::Startup | Tab::AppHistory) {
                    return o;
                }
                if cur.is_none() || cur == first_item {
                    self.hdr_focus = self.sorted_visible().or(Some(0));
                    self.hdr_mouse = false;
                    self.set_header_height();
                    self.dirty = true;
                    return o;
                }
                cur.map(|c| c as isize - 1).unwrap_or(0)
            }
            VK_NEXT => cur.map(|c| c as isize + page).unwrap_or(0),
            VK_PRIOR => cur.map(|c| c as isize - page).unwrap_or(0),
            // observed: Home and End land on the first and last process rows, past the group
            // headers
            // on Users Home skips the user rows too (observed: the first process under the user)
            VK_HOME if self.tab == Tab::Users => self.rows.iter().position(|r| r.row_kind == RowKind::Process).or_else(|| self.rows.iter().position(|r| r.kind == VKind::Item)).unwrap_or(0) as isize,
            VK_HOME => self.rows.iter().position(|r| r.kind == VKind::Item).unwrap_or(0) as isize,
            VK_END => self.rows.iter().rposition(|r| r.kind == VKind::Item).unwrap_or(self.rows.len() - 1) as isize,
            VK_RIGHT => {
                let Some(c) = cur else { return o };
                if self.rows[c].expandable && !self.rows[c].expanded {
                    self.toggle(c);
                    return o;
                }
                // Into the cells, skipping Name; nothing past the last one.
                let next = match self.cell {
                    None | Some(0) => 1,
                    Some(i) => i + 1,
                };
                if next < self.vis.len() {
                    self.set_cell(Some(next));
                }
                return o;
            }
            VK_LEFT => {
                let Some(c) = cur else { return o };
                if let Some(i) = self.cell.filter(|&i| i > 0) {
                    self.set_cell(Some(i - 1));
                    return o;
                }
                // On the row (or its Name cell): collapse, else up to the parent row, which
                // keeps the Name cell focused if this row had it (observed "Name, <parent>").
                if self.rows[c].expandable && self.rows[c].expanded {
                    self.set_cell(None);
                    self.toggle(c);
                    return o;
                }
                let d = self.rows[c].depth;
                if d == 0 {
                    return o;
                }
                match self.rows[..c].iter().rposition(|r| r.depth < d) {
                    Some(p) => p as isize,
                    None => return o,
                }
            }
            _ => return o,
        };
        let mut t = target.clamp(0, self.rows.len() as isize - 1) as usize;
        // Skip section headers in the direction of travel.
        while self.rows[t].kind == VKind::Section {
            let down = cur.is_none_or(|c| t >= c);
            if down && t + 1 < self.rows.len() {
                t += 1;
            } else if !down && t > 0 {
                t -= 1;
            } else {
                break;
            }
        }
        o.selection_changed = cur != Some(t);
        // Moving to another row leaves the cells; Left to the parent keeps the Name cell.
        // Observed on Users: from a process row without a focused cell too.
        let keep = if k == VK_LEFT { if self.tab == Tab::Users { Some(0) } else { self.cell.filter(|&i| i == 0) } } else { None };
        self.cell = None;
        self.selected = Some(self.rows[t].key.clone());
        self.ensure_visible(t);
        self.dirty = true;
        if o.selection_changed {
            self.selection_event();
        }
        if keep.is_some() {
            self.set_cell(keep);
        } else {
            self.cell_event();
        }
        o
    }

    /// Focuses a cell of the selected row (None: the row) and tells automation clients.
    fn set_cell(&mut self, c: Option<usize>) {
        if self.cell != c {
            self.cell = c;
            self.dirty = true;
            self.cell_event();
        }
    }

    /// Tab and Shift+Tab inside the list, as in the original: the header comes before the
    /// rows (Shift+Tab from a row focuses the sorted column's header item, Tab from the header
    /// the selected row). Returns where the focus leaves the list to: Some(false) forward to
    /// the XAML content's first element, Some(true) backward to its last.
    pub fn tab(&mut self, back: bool) -> Option<bool> {
        if self.hdr_focus.is_some() {
            if back {
                return Some(true);
            }
            self.leave_header();
            if self.selected.is_none() {
                if let Some(t) = self.rows.iter().position(|r| r.kind == VKind::Item) {
                    self.selected = Some(self.rows[t].key.clone());
                    self.ensure_visible(t);
                    self.selection_event();
                }
            }
            self.dirty = true;
            return None;
        }
        if back {
            self.hdr_focus = self.sorted_visible().or(Some(0));
            self.hdr_mouse = false;
            self.set_header_height();
            self.dirty = true;
            return None;
        }
        self.leave_cells();
        Some(false)
    }

    /// Tab from the XAML content reached the list: forward lands on the header (the sorted
    /// column's item), backward on the rows.
    pub fn enter(&mut self, header: bool) {
        if header {
            self.hdr_focus = self.sorted_visible().or(Some(0));
            self.hdr_mouse = false;
        } else {
            self.hdr_focus = None;
        }
        self.set_header_height();
        self.dirty = true;
    }

    /// The focus left the list for the XAML content: the cells are left too (observed: back in
    /// the list, Right starts again at Status).
    pub fn leave_cells(&mut self) {
        self.set_cell(None);
    }

    /// The focused cell's accessible name on the selected row: "<header label>, <cell text>"
    /// (observed: "Status, ", "Memory, 161.9 MB", "Name, Discord").
    fn cell_event(&mut self) {
        let name = self.cell.and_then(|c| {
            let ci = *self.vis.get(c)?;
            let r = self.rows.iter().find(|r| Some(&r.key) == self.selected.as_ref())?;
            // observed: a user row's empty Status cell is named by its header alone ("Status"),
            // a process row's "Status, "
            if r.row_kind == RowKind::User && r.cells[ci].is_empty() {
                return Some(tm_res::mui(self.defs[ci].header).to_string());
            }
            Some(format!("{}, {}", tm_res::mui(self.defs[ci].header), r.cells[ci]))
        });
        let key = self.selected.clone();
        let changed = {
            let mut m = self.access.model.lock().unwrap();
            let changed = m.cell_name != name;
            m.cell_name = name;
            changed
        };
        if changed {
            if let Some(k) = key {
                self.access.name_changed(&k);
            }
        }
    }

    /// The last row of the framed item (its block) when the rows below it are pushed down:
    /// observed on App history, the row focus frame's border is part of the item's extent, so
    /// the rows below are 2 px lower; the same is assumed for Startup apps, which shares the
    /// layout (Processes and Users overlap the next row instead). Written to the automation
    /// model too, before focus events, so their rectangles are the framed ones.
    fn sync_frame(&mut self) -> Option<usize> {
        let push_after = if self.focused && self.active && self.cues && self.hdr_focus.is_none() && self.cell.filter(|&c| c > 0).is_none() && self.tab.short_header() {
            self.selected.as_ref().and_then(|k| self.rows.iter().position(|r| &r.key == k)).map(|i| self.item_block(i).map_or(i, |(_, z)| z))
        } else {
            None
        };
        let framed = push_after.and(self.selected.clone());
        let from = push_after.map(|z| self.row_y[z + 1]);
        let mut m = self.access.model.lock().unwrap();
        if m.framed != framed || m.push_from != from {
            m.framed = framed;
            m.push_from = from;
        }
        push_after
    }

    fn ensure_visible(&mut self, i: usize) {
        let top = self.row_y[i];
        let bottom = self.row_y[i + 1];
        let view_h = self.surf().size().1 - self.header_h - 1.0;
        let target = if top < self.scroll_y {
            Some(top)
        } else if bottom > self.scroll_y + view_h {
            Some(bottom - view_h)
        } else {
            None
        };
        if let Some(y) = target {
            // the ScrollViewer reports the new offset later; focus events raised before then
            // must already give the scrolled rectangles (observed: the original's do)
            self.scroll_y = y;
            self.access.model.lock().unwrap().scroll.1 = y;
            // sync_scroll will find the offset unchanged, so the bars follow here
            self.layout_bars();
            self.dirty = true;
            let v = windows::Foundation::PropertyValue::CreateDouble(y as f64)
                .ok()
                .and_then(|v| windows::core::Interface::cast::<windows::Foundation::IReference<f64>>(&v).ok());
            let _ = self.scroller.ChangeViewWithOptionalAnimation(None, v.as_ref(), None, true);
        }
    }

    // ---- drawing ----------------------------------------------------------------------------

    pub fn render(&mut self, gfx: &Gfx, pal: &Palette, icons: &mut IconCache) -> Result<()> {
        self.dirty = false;
        self.render_band(gfx, pal)?;
        let scale = self.surf().scale;
        let mut text = std::mem::take(&mut self.text);
        let xs = self.xs();
        let (sx, sy) = (self.scroll_x, self.scroll_y);
        let hh = self.header_h;
        let icon_px = (16.0 * scale).round() as u32;
        let mut surface = self.surface.take().expect("grid surface");
        let push_after = self.sync_frame();
        let push = |i: usize| if push_after.is_some_and(|z| i > z) { 2.0 } else { 0.0 };
        let s = &*self;
        let res = surface.draw(gfx, |dc, w, h| unsafe {
            dc.Clear(Some(&pal.background.d2d()));
            if s.no_results {
                return Ok(());
            }
            let brush = dc.CreateSolidColorBrush(&pal.text.d2d(), None)?;
            let set = |c: Rgba| brush.SetColor(&c.d2d());
            let f_left = gfx.format(FONT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, true);
            let f_right = gfx.format(FONT, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, true);
            let f_group = gfx.format(16.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, true);
            let f_total = gfx.format(16.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, false);
            let f_chevron = gfx.icon_format(12.0);
            // observed: 16 x 14 px of leaf ink, 15 x 15 of pause
            let f_leaf = gfx.icon_format(16.0);
            // Measured: a 9 x 5 px chevron with 2 px strokes (`SortAscending` is extra bold),
            // which Segoe Fluent Icons draws at 11 px.
            // Startup apps' shorter header: a 9 x 4 px chevron (measured), 10 px
            let f_arrow = gfx.icon_format_weight(if s.tab.short_header() { 10.0 } else { 11.0 }, DWRITE_FONT_WEIGHT_EXTRA_BOLD);

            // Rows, clipped to the area the scroll bars leave.
            let top = hh + 1.0;
            let (bv, bh) = s.bars.shown();
            let bt = s.bar_dip();
            let (rw, rh_) = (w - if bv { bt } else { 0.0 }, h - if bh { bt } else { 0.0 });
            if bv && bh {
                set(pal.scroll_corner);
                dc.FillRectangle(&rect(rw, rh_, w, h), &brush);
            }
            let (w, h) = (rw, rh_);
            dc.PushAxisAlignedClip(&rect(0.0, top, w, h), D2D1_ANTIALIAS_MODE_ALIASED);
            // observed: with the pointer over any row of an expanded item, the item and all its
            // rows take one hover layer; the hovered or selected row a second one (they don't
            // stack with each other)
            let hover_block = s.hover.and_then(|hv| {
                let mut a = hv;
                while a > 0 && s.rows[a].depth > 0 {
                    a -= 1;
                }
                let mut last = a;
                while last + 1 < s.rows.len() && s.rows[last + 1].depth > 0 {
                    last += 1;
                }
                (last > a && s.rows[a].kind == VKind::Item).then_some((a, last))
            });
            // observed: a selected expanded item takes the selection layer and the focus
            // rectangle over all its rows
            let sel_index = s.selected.as_ref().and_then(|k| s.rows.iter().position(|r| &r.key == k));
            let sel_block = sel_index.and_then(|i| s.item_block(i));
            let (top_l, top_r) = s.item_span(0);
            let mut focus_rect = None;
            let first = s.row_at(sy).unwrap_or(0);
            // observed: while the list has the focus on a row (not a cell), the selected item
            // is drawn as a box 2 px taller than its rows with a 1 px border, its contents 1 px
            // lower (the Name column's also 1 px right), over the next row's first pixel row;
            // so its rows are drawn last
            let row_focus = s.focused && s.active && s.hdr_focus.is_none() && s.cell.filter(|&c| c > 0).is_none();
            let lifted = |i: usize| row_focus && (sel_index == Some(i) || sel_block.is_some_and(|(a, z)| (a..=z).contains(&i)));
            let mut order: Vec<(usize, bool)> = Vec::new();
            for i in first..s.rows.len() {
                if top + s.row_y[i] - sy > h {
                    break;
                }
                if !lifted(i) {
                    order.push((i, false));
                }
            }
            if let Some(si) = sel_index {
                let (a, z) = sel_block.unwrap_or((si, si));
                order.extend((a..=z).filter(|&i| lifted(i)).map(|i| (i, true)));
            }
            for (i, shift) in order {
                let r = &s.rows[i];
                let slot = top + s.row_y[i] - sy + push(i);
                let dy = if shift { 1.0 } else { 0.0 };
                let y = slot + dy;
                let rh = s.row_y[i + 1] - s.row_y[i];
                // measured on every grid page: the text's top 3 px below the 16 px icon's (the
                // original's Processes text was the same in an October capture; the clone's
                // Processes and Users text had been 1 px higher since GDI-classic measuring)
                let (ty, tb) = (y, y + rh);
                // fills cover the item's columns (see item_span), a block's rows the top
                // item's
                let in_block = |b: Option<(usize, usize)>| b.is_some_and(|(a, z)| (a..=z).contains(&i));
                let (il, ir) = if in_block(sel_block) || in_block(hover_block) || r.depth == 0 { (top_l, top_r) } else { s.item_span(r.depth) };
                let item_rect = |l: f32, r: f32| rect(l - sx, y, r + 1.0 - sx, y + rh);
                if in_block(hover_block) {
                    set(pal.row_hover);
                    dc.FillRectangle(&item_rect(top_l, top_r), &brush);
                }
                let selected = sel_index == Some(i) || in_block(sel_block);
                if selected {
                    set(pal.row_selected);
                    if shift {
                        // inside the border
                        dc.FillRectangle(&rect(il + 1.0 - sx, y, ir - sx, y + rh), &brush);
                    } else {
                        dc.FillRectangle(&item_rect(il, ir), &brush);
                    }
                    // observed: the border on the item's outer columns from its slot's top to
                    // 2 px past its last row's slot; on a focused cell a rectangle on the
                    // cell's columns (separator included) along the slot's top and bottom
                    if s.focused && s.active && s.hdr_focus.is_none() && sel_index == Some(i) {
                        let bottom = match sel_block {
                            Some((_, z)) => top + s.row_y[z + 1] - sy,
                            None => slot + rh,
                        };
                        focus_rect = Some(match s.cell.filter(|&c| c > 0 && c < s.vis.len()) {
                            Some(c) => rect(xs[c] + 1.0 - sx + 0.5, slot + 0.5, xs[c + 1] - sx + 0.5, slot + rh - 0.5),
                            None => rect(il - sx + 0.5, slot + 0.5, ir - sx + 0.5, bottom + 1.5),
                        });
                    }
                } else if s.hover == Some(i) && r.kind == VKind::Item {
                    set(pal.row_hover);
                    dc.FillRectangle(&item_rect(il, ir), &brush);
                }
                // observed: the heat tint goes over the hover and selection layers (a hovered
                // heat cell is the tint over #343434, not white over the tinted cell)
                for (v, &ci) in s.vis.iter().enumerate() {
                    let val = r.heat[ci];
                    if val.is_nan() {
                        continue;
                    }
                    set(pal.heat[heat_level(val, s.defs[ci].cell == "Memory")]);
                    dc.FillRectangle(&rect(xs[v] - sx, y, xs[v + 1] - sx, y + rh), &brush);
                }
                if r.kind == VKind::Section {
                    // TmGroupHeaderName: padding left 14 + the list's 3 px, top 10, bottom 7.
                    set(pal.text);
                    utf16(&r.cells[0], &mut text);
                    dc.DrawText(&text, &f_group, &rect(17.0 - sx, y + 10.0, w, y + rh - 7.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    continue;
                }
                for (v, &ci) in s.vis.iter().enumerate() {
                    let (l, rr) = (xs[v] - sx, xs[v + 1] - sx);
                    if rr < 0.0 || l > w {
                        continue;
                    }
                    let def = &s.defs[ci];
                    let cell = &r.cells[ci];
                    if ci == 0 {
                        let l = l + dy;
                        // observed: a Users child row's icon and name stay under its user's
                        let indent = if s.tab == Tab::Users { 0.0 } else { r.depth as f32 * INDENT };
                        if r.expandable {
                            // observed: ChevronRightSmall / ChevronDownSmall at 12 px with
                            // grayscale antialiasing (the pixel pattern matches exactly)
                            set(pal.chevron);
                            utf16(if r.expanded { "\u{E96E}" } else { "\u{E970}" }, &mut text);
                            let cx = l + CHEVRON_X + indent;
                            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
                            dc.DrawText(&text, &f_chevron, &rect(cx - 6.0, y - 0.5, cx + 12.0, y + rh - 0.5), &brush, D2D1_DRAW_TEXT_OPTIONS_NO_SNAP, DWRITE_MEASURING_MODE_NATURAL);
                            dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
                        }
                        if let Some(path) = r.icon.as_deref() {
                            if let Some(bmp) = icons.get(if r.row_kind == RowKind::Service { "" } else { path }, icon_px) {
                                // observed on Users: the icon stays put when its row has the
                                // focus (the text moves 1 px right and down)
                                let still = if s.tab == Tab::Users { dy } else { 0.0 };
                                let ix = (l - still + ICON_X + indent).round();
                                let iy = (y - still + (rh - 16.0) / 2.0).round();
                                dc.DrawBitmap(&bmp, Some(&rect(ix, iy, ix + 16.0, iy + 16.0)), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
                            }
                        }
                        set(pal.text);
                        // DirectUI's DT_END_ELLIPSIS cut, "..." after the longest prefix that fits
                        utf16(&crate::uia::fit_text(cell, rr - PAD - (l + TEXT_X + indent)), &mut text);
                        dc.DrawText(&text, &f_left, &rect(l + TEXT_X + indent, ty, rr - PAD, tb), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_GDI_CLASSIC);
                        continue;
                    }
                    let status = def.cell == "Status";
                    if !cell.is_empty() {
                        let lvl = if r.heat[ci].is_nan() { 0 } else { heat_level(r.heat[ci], def.cell == "Memory") };
                        set(if lvl >= 4 { pal.heat_text_strong } else if status { pal.text_secondary } else { pal.text });
                        utf16(&crate::uia::fit_text(cell, rr - PAD - (l + PAD + 1.0)), &mut text);
                        let f = if def.left_aligned() { &f_left } else { &f_right };
                        dc.DrawText(&text, f, &rect(l + PAD + 1.0, ty, rr - PAD, tb), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_GDI_CLASSIC);
                    }
                    if let Some((glyph, (light, dark), _, _)) = s.status_glyph(r).filter(|_| status) {
                        // The glyph at the right edge of the Status cell (observed for the leaf).
                        set(Rgba::hex(if pal.mode == Mode::Light { light } else { dark }));
                        utf16(glyph, &mut text);
                        dc.DrawText(&text, &f_leaf, &rect(rr - 29.0, y, rr - 7.0, y + rh), &brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                    }
                }
            }
            // Column separators through the rows, on each column's last pixel; observed: not
            // below the last row (the Users list with one row).
            set(pal.divider);
            let rows_end = h.min(top + s.row_y.last().copied().unwrap_or(0.0) - sy + if push_after.is_some() { 2.0 } else { 0.0 });
            // observed: one after the last column as well
            for v in 1..=s.vis.len() {
                let x = (xs[v] - sx).floor() + 0.5;
                if x > 0.0 && x < w && rows_end > top {
                    dc.DrawLine(Vector2 { X: x, Y: top }, Vector2 { X: x, Y: rows_end }, &brush, 1.0, None);
                }
            }
            if let Some(fr) = focus_rect.filter(|_| s.cues) {
                set(pal.focus);
                dc.DrawRectangle(&fr, &brush, 1.0, None);
            }
            dc.PopAxisAlignedClip();

            // Header (it runs over the vertical bar's column).
            let w = w + if bv { bt } else { 0.0 };
            dc.PushAxisAlignedClip(&rect(0.0, 0.0, w, top), D2D1_ANTIALIAS_MODE_ALIASED);
            let sorted = s.sorted_col();
            let mut box_rect = None;
            // observed while a column is dragged: the other items slide to the places the drop
            // would give them, the dragged column's place stays empty, and the item itself
            // follows the pointer as a ghost with the focus fill and no border, over the rest
            // (the original's white border on a ghost is the leftover rectangle of an earlier
            // drag, Known bugs); the rows don't move
            let dragging = match s.drag {
                Some(Drag::Move { col, x, start }) => Some((col, x, start)),
                _ => None,
            };
            let lefts = if dragging.is_some() { s.slide_lefts() } else { HashMap::new() };
            // (visible index, catalog index, left, right, ghost)
            let mut items: Vec<(usize, usize, f32, f32, bool)> = Vec::with_capacity(s.vis.len() + 1);
            for (v, &ci) in s.vis.iter().enumerate() {
                let wd = xs[v + 1] - xs[v];
                match dragging {
                    Some((dcol, _, _)) if dcol == ci => {}
                    Some(_) => {
                        let l = lefts.get(&ci).copied().unwrap_or(xs[v]) - sx;
                        items.push((v, ci, l, l + wd, false));
                    }
                    None => items.push((v, ci, xs[v] - sx, xs[v + 1] - sx, false)),
                }
            }
            if let Some((dcol, x, start)) = dragging {
                let (_, left) = s.drop_order(dcol, x, start);
                if let Some(v) = s.vis.iter().position(|&i| i == dcol) {
                    items.push((v, dcol, left - sx, left - sx + (xs[v + 1] - xs[v]), true));
                }
            }
            // The keyboard focus is boxed; focus from a press shows only the fill (observed:
            // a pressed header item takes the focus, and Right then boxes the next item).
            let key_box = |v: usize| s.focused && !s.hdr_mouse && s.hdr_focus == Some(v);
            // Separators first, then the translucent hover, focus and ghost fills over them
            // (observed: #2D2D2D -> #3A3A3A under a fill), then the labels, then the focus
            // border. A boxed item's separator moves 1 px in with its content. The empty slot
            // of a dragged column has none. In a contrast theme the fills are opaque and the
            // separators go over them.
            let seps: Vec<f32> = items.iter().map(|&(v, _, _, rr, ghost)| rr.floor() + 0.5 - if !ghost && key_box(v) { 1.0 } else { 0.0 }).collect();
            let hc = pal.mode == Mode::HighContrast;
            // observed in High Contrast Black: the keyboard-focused item has its border only
            // (the fill's alpha comes from GetThemeAlphaValue, 0 in a contrast theme)
            let fills: Vec<_> = items
                .iter()
                .filter(|&&(v, _, _, _, ghost)| ghost || (s.focused && s.hdr_focus == Some(v) && !(hc && key_box(v))) || (dragging.is_none() && s.hdr_hover == Some(v)))
                .map(|&(_, _, l, rr, _)| rect(l + 1.0, 0.0, rr + 1.0, hh))
                .collect();
            for pass in 0..2 {
                if (pass == 0) != hc {
                    set(pal.divider);
                    for &x in &seps {
                        if x > 0.0 && x < w {
                            dc.DrawLine(Vector2 { X: x, Y: 0.0 }, Vector2 { X: x, Y: top }, &brush, 1.0, None);
                        }
                    }
                } else {
                    set(pal.header_hover);
                    for f in &fills {
                        dc.FillRectangle(f, &brush);
                    }
                }
            }
            for &(v, ci, l, rr, ghost) in &items {
                if rr < 0.0 || l > w {
                    continue;
                }
                let def = &s.defs[ci];
                let boxed = !ghost && key_box(v);
                if boxed {
                    // observed: the header item spans the column's pixels from 1 px right of
                    // the clone's column edge through the separator (the original's DirectUI
                    // host is 1 px further in); the border goes over the separator's pixel
                    box_rect = Some(rect(l + 1.5, 0.5, rr + 0.5, hh - 0.5));
                }
                let two_line = def.heat();
                // The focus border sits inside the item and pushes its content in by 1 px: the
                // bottom-anchored label up and right, the top-anchored total down.
                let b = if boxed { 1.0 } else { 0.0 };
                set(pal.text_secondary);
                let lpad = if ci == 0 { 16.0 } else { PAD + 1.0 };
                // observed on Startup apps' narrow columns: GDI's end ellipsis, as in the cells
                // ("Disk I...", "Running ..." with its trailing space)
                utf16(&crate::uia::fit_text(tm_res::mui(def.header), (rr - PAD - b) - (l + lpad + b)), &mut text);
                let f = if def.left_aligned() { &f_left } else { &f_right };
                dc.DrawText(&text, f, &rect(l + lpad + b, hh - 22.0 - b, rr - PAD - b, hh - 2.0 - b), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                if two_line {
                    if let Some(t) = s.header_totals.get(def.cell) {
                        set(pal.text);
                        utf16(t, &mut text);
                        dc.DrawText(&text, &f_total, &rect(l + PAD, 4.0 + b, rr - PAD - b, 26.0 + b), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    }
                }
                if ci == sorted {
                    // SortArrow: top centre of a left-aligned column's label area; on the
                    // right-aligned columns it sits 15 px from the left edge (observed).
                    let cx = if def.left_aligned() { ((l + 4.0) + (rr - 13.0)) / 2.0 } else { l + 15.0 };
                    set(pal.text_secondary);
                    utf16(if cols::is_ascending(&s.cols[ci]) { "\u{E70E}" } else { "\u{E70D}" }, &mut text);
                    // measured on Startup apps: the smaller chevron 1 px further right and on
                    // App history's 371 px Name column 1 px further left; on both it moves
                    // down with the focus box's border, not sideways (measured on App history)
                    let (ax, ay) = match s.tab {
                        Tab::Startup => (1.0, b),
                        Tab::AppHistory => (-1.0, b),
                        _ => (0.0, 0.0),
                    };
                    dc.DrawText(&text, &f_arrow, &rect(cx - 10.0 + ax, -1.0 + ay, cx + 10.0 + ax, 19.0 + ay), &brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                }
            }
            set(pal.divider);
            dc.DrawLine(Vector2 { X: 0.0, Y: hh + 0.5 }, Vector2 { X: w, Y: hh + 0.5 }, &brush, 1.0, None);
            if let Some(b) = box_rect {
                set(pal.focus);
                dc.DrawRectangle(&b, &brush, 1.0, None);
                if hc {
                    // observed in High Contrast Black: 2 px of white, the item's own 1 px
                    // WindowText frame (its pressed look) inside the focus border, as on the
                    // Performance page's sidebar entries; the label stays 1 px in
                    dc.DrawRectangle(&rect(b.left + 1.0, b.top + 1.0, b.right - 1.0, b.bottom - 1.0), &brush, 1.0, None);
                }
            }
            dc.PopAxisAlignedClip();
            Ok(())
        });
        self.surface = Some(surface);
        self.text = text;
        res.map(|_| ())
    }
}

/// A top-level row and its children (the next rows with greater depth).
fn top_items(rows: &[Row]) -> Vec<(&Row, Vec<&Row>)> {
    let mut out: Vec<(&Row, Vec<&Row>)> = Vec::new();
    for r in rows {
        if r.depth == 0 {
            out.push((r, Vec::new()));
        } else if let Some(last) = out.last_mut() {
            last.1.push(r);
        }
    }
    out
}

fn name_of(r: &Row) -> &str {
    r.cells.get("Name").map(|c| c.text.as_str()).unwrap_or("")
}

/// `TmListSorter::CompareWorker`: strings compare linguistically with digits as numbers
/// (`CompareStringEx(..., SORT_DIGITSASNUMBERS)`), numbers by value. No secondary key: ties
/// keep the list's order (`Grid::order_rank`).
fn compare_rows(a: &Row, b: &Row, cell: &str, ascending: bool) -> Ordering {
    let (ca, cb) = (a.cells.get(cell), b.cells.get(cell));
    let o = match (ca.and_then(|c| c.value), cb.and_then(|c| c.value)) {
        (Some(x), Some(y)) if cell != "Name" => x.partial_cmp(&y).unwrap_or(Ordering::Equal),
        _ => compare_text(ca.map(|c| c.text.as_str()).unwrap_or(""), cb.map(|c| c.text.as_str()).unwrap_or("")),
    };
    if ascending {
        o
    } else {
        o.reverse()
    }
}

pub fn compare_text(a: &str, b: &str) -> Ordering {
    use windows::Win32::Globalization::{CompareStringEx, COMPARE_STRING_FLAGS};
    let wa: Vec<u16> = a.encode_utf16().collect();
    let wb: Vec<u16> = b.encode_utf16().collect();
    // SORT_DIGITSASNUMBERS (8).
    match unsafe { CompareStringEx(windows::core::PCWSTR::null(), COMPARE_STRING_FLAGS(8), &wa, &wb, None, None, None) } {
        windows::Win32::Globalization::COMPARESTRING_RESULT(1) => Ordering::Less,
        windows::Win32::Globalization::COMPARESTRING_RESULT(3) => Ordering::Greater,
        _ => Ordering::Equal,
    }
}

/// Filter box: name, publisher or PID (`TaskManager_EmptyListExperience_FilterSuggestion`).
/// Case-insensitive substring on Name, Publisher, Process name and Description; PID matches
/// as a prefix of the decimal PID.
pub fn matches(r: &Row, needle: &str) -> bool {
    // an App history entity carries the name its row had when it was made
    if r.kind == RowKind::AppHistory {
        return r.cells.get("Filter name").is_some_and(|c| c.text.to_lowercase().contains(needle));
    }
    for k in ["Name", "Publisher", "Process name", "Description"] {
        if r.cells.get(k).is_some_and(|c| c.text.to_lowercase().contains(needle)) {
            return true;
        }
    }
    // a startup item's entity also carries its command line (`CreateEntityForStartupInfo`
    // 0x14005f238: name, publisher, command line; observed: "exe" keeps every row)
    if r.kind == RowKind::Startup && r.cells.get("Command line").is_some_and(|c| c.text.to_lowercase().contains(needle)) {
        return true;
    }
    if let Some(pid) = r.pid {
        if needle.chars().all(|c| c.is_ascii_digit()) && pid.to_string().starts_with(needle) {
            return true;
        }
    }
    false
}

/// `WdcAppHistoryMonitor::_RefreshLastUpdatedText` 0x140057484: the begin time as the local
/// short date (`GetDateFormatEx` with `DATE_SHORTDATE | DATE_AUTOLAYOUT`, so with U+200E marks)
/// in "Resource usage since %1!s! for current user and system accounts." (38508) with Show
/// history for all processes and `IsUserAdmin`, else "... for current user account." (38513).
pub fn usage_line(begin: u64, all_accounts: bool) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::Globalization::GetDateFormatEx;
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let date = unsafe {
        let f = FILETIME { dwLowDateTime: begin as u32, dwHighDateTime: (begin >> 32) as u32 };
        let (mut utc, mut local) = (SYSTEMTIME::default(), SYSTEMTIME::default());
        if FileTimeToSystemTime(&f, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err() {
            String::new()
        } else {
            let mut buf = [0u16; 100];
            let n = GetDateFormatEx(windows::core::PCWSTR::null(), windows::Win32::Globalization::ENUM_DATE_FORMATS_FLAGS(0x41), Some(&local), windows::core::PCWSTR::null(), Some(&mut buf), windows::core::PCWSTR::null());
            String::from_utf16_lossy(&buf[..(n.max(1) - 1) as usize])
        }
    };
    tm_res::mui(if all_accounts { 38508 } else { 38513 }).replace("%1!s!", &date)
}

pub fn row_key(r: &Row) -> String {
    match r.kind {
        RowKind::Group => format!("g:{}", r.members.first().copied().unwrap_or(0)),
        RowKind::Process => format!("p:{}", r.pid.unwrap_or(0)),
        RowKind::Window => format!("w:{}", r.hwnd.unwrap_or(0)),
        RowKind::Service => format!("s:{}:{}", r.pid.unwrap_or(0), name_of(r)),
        RowKind::User => format!("u:{}", r.session.unwrap_or(0)),
        RowKind::Startup => format!("st:{}", r.startup.unwrap_or(0)),
        RowKind::AppHistory => format!("ah:{}", r.app.unwrap_or(0)),
    }
}

/// Heat values (columns.md section 4): CPU is the percent shown; Memory, Disk and Network are
/// the row's share of the column total scaled by the system utilization of that resource
/// (`PROCRESUSAGE[5..7]`; the memory form is inferred by analogy with disk).
struct HeatCtx {
    mem_total: f64,
    mem_load: f64,
    disk_total: f64,
    disk_pct: f64,
    net_total: f64,
    net_pct: f64,
}

impl HeatCtx {
    fn new(d: &UiData) -> Self {
        let s = &d.snap;
        HeatCtx {
            mem_total: s.processes.iter().map(|p| p.private_working_set as f64 / 1048576.0).sum(),
            mem_load: s.totals.memory,
            disk_total: s.processes.iter().map(|p| p.disk_bps / 1048576.0).sum(),
            disk_pct: s.totals.disk,
            net_total: s.processes.iter().map(|p| p.net_bps * 8.0 / 1048576.0).sum(),
            net_pct: s.totals.network,
        }
    }

    fn heat(&self, col: &str, r: &Row) -> f64 {
        let v = r.cells.get(col).and_then(|c| c.value).unwrap_or(0.0);
        let share = |total: f64, pct: f64| if total > 0.0 { (v / total * pct).min(100.0) } else { 0.0 };
        match col {
            "CPU" => v,
            "Memory" => share(self.mem_total, self.mem_load),
            "Disk" => share(self.disk_total, self.disk_pct),
            "Network" => share(self.net_total, self.net_pct),
            _ => v,
        }
    }
}

/// A cursor position in the main window's client pixels (the island's root is at its client
/// origin) as ScrollContent coordinates, in DIPs, when it falls inside the scroller's viewport
/// (`view`: left, top, width, height); `content` is ScrollContent's origin, which scrolling
/// moves above and left of the viewport's.
fn content_point(client: (i32, i32), scale: f32, view: (f32, f32, f32, f32), content: (f32, f32)) -> Option<(f32, f32)> {
    let s = scale.max(0.5);
    let (x, y) = (client.0 as f32 / s, client.1 as f32 / s);
    let (l, t, w, h) = view;
    (x >= l && x < l + w && y >= t && y < t + h).then(|| (x - content.0, y - content.1))
}

#[cfg(test)]
mod tests {
    use super::content_point;

    #[test]
    fn cursor_inside_the_viewport_maps_to_content() {
        // viewport at (57, 200), 800 x 400 DIPs; scrolled 300 down, so the content starts 300
        // above it
        let view = (57.0, 200.0, 800.0, 400.0);
        assert_eq!(content_point((100, 250), 1.0, view, (57.0, -100.0)), Some((43.0, 350.0)));
        // 150 %: client pixels are DIPs times 1.5
        assert_eq!(content_point((150, 375), 1.5, view, (57.0, -100.0)), Some((43.0, 350.0)));
    }

    #[test]
    fn cursor_outside_the_viewport_has_no_row() {
        let view = (57.0, 200.0, 800.0, 400.0);
        // on the header above the rows, left of the list, at the right and bottom edges
        for p in [(100, 199), (56, 250), (857, 250), (100, 600)] {
            assert_eq!(content_point(p, 1.0, view, (57.0, 200.0)), None, "{p:?}");
        }
    }
}
