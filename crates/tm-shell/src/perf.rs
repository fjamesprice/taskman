//! Performance page: the sidebar of resources (`performancetab_graphs`) and the selected
//! resource's view (`performancetab_tables`), laid out with the original's DirectUI measures
//! (UIFILE 30001 plus the element rectangles of the real app read over UI Automation) and
//! drawn with Direct2D into one surface. The charts are drawn the original's way, with
//! GDI/GDI+ (`chartv.rs`), and copied in as bitmaps. Findings: `taskmgr-exe.md` section 15.

use crate::chartv::{self, Canvas, Chart, ChartColors, Grid, Reference, Secondary, POINTS};
use crate::perfuia::{El, Kind as Ax};
use crate::data::{GpuHistory, Series, UiData};
use crate::scale::{self, AutoScale};
use crate::gfx::{rect, utf16, Gfx, Surface};
use crate::theme::{Mode, Palette, Rgba};
use std::collections::HashMap;
use std::sync::Arc;
use tm_data::cpuinfo::CpuStatic;
use tm_data::diskinfo::DiskStatic;
use tm_data::netadapter::{Text as NetText, FLAG_DOMAIN, KIND_WIFI};
use tm_model::NumberFormat;
use tm_res::{fmt, mui};
use tm_settings::RefreshRate;
use tm_xaml::Windows::UI::Xaml::FrameworkElement;
use windows::core::{w, Result};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::UI::Controls::{CloseThemeData, GetThemeColor, GetThemeInt, OpenThemeData, THEME_PROPERTY_SYMBOL_ID};

// Geometry in DIPs, relative to the page host (the content area under the command bar,
// frame x 242 / y 104 at 100 %). Sidebar page: 1 px in, 218 wide; its scroll viewer
// (rect(3rp,7rp,0,0)) shows 210 px (an 8 px divider graphic follows); buttons 204 wide
// (padding rect(10rp,5rp,9rp,10rp)); charts 60 x 40, or 60 x 46 with three text lines.
//
// DirectUI lays the page out in device pixels (measured at 150 %, `taskmgr-exe.md` section 15
// "Scaling"): every rp length is MulDiv(v, dpi, 96) on its own, so sums of rp lengths are sums
// of rounded parts; a theme font of h px is MulDiv(h, dpi, 96) truncated to whole points and
// back (29 gives 28 px at 100 % and 44 at 150 %); a text element is as tall as the GDI
// tmHeight of its font. The functions below give those lengths in DIPs of the current scale
// (`set_dui_scale`), so at 100 % they are the measured constants.
thread_local! {
    static DUI_SCALE: std::cell::Cell<f32> = const { std::cell::Cell::new(1.0) };
    static DUI_LINES: std::cell::RefCell<HashMap<i32, i32>> = std::cell::RefCell::new(HashMap::new());
}

fn set_dui_scale(s: f32) {
    DUI_SCALE.with(|c| c.set(s.max(1.0)));
}

fn dui_scale() -> f32 {
    DUI_SCALE.with(|c| c.get())
}

fn dui_dpi() -> i64 {
    (96.0 * dui_scale() as f64).round() as i64
}

/// MulDiv: a x b / c rounded to the nearest, halves away from zero.
fn mul_div(a: i64, b: i64, c: i64) -> i64 {
    ((a as f64 * b as f64) / c as f64).round() as i64
}

/// An rp length (`MulDiv(v, dpi, 96)` device pixels) in DIPs.
fn rp(v: f32) -> f32 {
    mul_div(v as i64, dui_dpi(), 96) as f32 / dui_scale()
}

/// The device pixel size DirectUI draws a theme font of `h` px (at 96 DPI) with.
fn font_px(h: f32) -> i64 {
    let d = dui_dpi();
    let hd = mul_div(h as i64, d, 96);
    mul_div(hd * 72 / d, d, 72)
}

/// That font's size in DIPs.
fn fsize(h: f32) -> f32 {
    font_px(h) as f32 / dui_scale()
}

/// A text element's height for that font (GDI tmHeight of Segoe UI), in DIPs.
fn lh(h: f32) -> f32 {
    tm_line(font_px(h) as i32)
}

/// A font given in points in the UIFILE ("10pt"): its size in DIPs.
fn pt_size(pt: f32) -> f32 {
    mul_div(pt as i64, dui_dpi(), 72) as f32 / dui_scale()
}

/// That font's line height in DIPs.
fn pt_lh(pt: f32) -> f32 {
    tm_line(mul_div(pt as i64, dui_dpi(), 72) as i32)
}

/// GDI tmHeight of Segoe UI at `px` device pixels, in DIPs.
fn tm_line(px: i32) -> f32 {
    let tm = DUI_LINES.with(|m| {
        *m.borrow_mut().entry(px).or_insert_with(|| unsafe {
            use windows::Win32::Graphics::Gdi::*;
            let dc = GetDC(None);
            let f = CreateFontW(-px, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI"));
            let old = SelectObject(dc, f.into());
            let mut tm = TEXTMETRICW::default();
            let _ = GetTextMetricsW(dc, &mut tm);
            SelectObject(dc, old);
            let _ = DeleteObject(f.into());
            ReleaseDC(None, dc);
            if tm.tmHeight > 0 { tm.tmHeight } else { (px as f32 * 1.33).round() as i32 }
        })
    });
    tm as f32 / dui_scale()
}

/// The DirectUI root's offset in the page host: 2 px right of the content area, whose card
/// border the page host is inside (1 px at 100 %, 2 px at 150 %), so 1 px at 100 % and 0 at
/// 150 % (measured).
#[allow(non_snake_case)]
fn SB_X() -> f32 {
    let s = dui_scale();
    (2.0 - (s as f64).round() as f32).max(0.0) / s
}
#[allow(non_snake_case)]
fn SB_W() -> f32 {
    rp(218.0)
}
#[allow(non_snake_case)]
fn SB_VIEW_R() -> f32 {
    SB_X() + rp(210.0)
}
#[allow(non_snake_case)]
fn BTN_X() -> f32 {
    SB_X() + rp(3.0)
}
#[allow(non_snake_case)]
fn BTN_Y() -> f32 {
    rp(7.0)
}
/// The viewer less the 3 rp margins on both sides (305 px at 150 %).
#[allow(non_snake_case)]
fn BTN_W() -> f32 {
    rp(210.0) - 2.0 * rp(3.0)
}
/// The button's 10 rp padding, the 60 rp chart and its 10 rp margin.
#[allow(non_snake_case)]
fn SB_TEXT_X() -> f32 {
    rp(10.0) + rp(60.0) + rp(10.0)
}
/// Tables page: from the sidebar's right edge to the host's right edge; its content
/// (`detailInfo`, rect(0rp,10rp,24rp,20rp) inside a 17 px left padding).
#[allow(non_snake_case)]
fn TB_X() -> f32 {
    SB_X() + SB_W()
}
#[allow(non_snake_case)]
fn PAD_L() -> f32 {
    rp(17.0)
}
#[allow(non_snake_case)]
fn PAD_R() -> f32 {
    rp(24.0)
}
#[allow(non_snake_case)]
fn PAD_B() -> f32 {
    rp(20.0)
}
#[allow(non_snake_case)]
fn TITLE_Y() -> f32 {
    rp(10.0)
}
/// The title element: the theme's 29 px font's line (38 px at 100 %, 60 at 150 %).
#[allow(non_snake_case)]
fn TITLE_H() -> f32 {
    lh(29.0)
}
/// chartInfo starts 5 px under the title row and ends 10 px over the info blocks.
#[allow(non_snake_case)]
fn CHART_Y() -> f32 {
    TITLE_Y() + TITLE_H() + rp(5.0)
}
#[allow(non_snake_case)]
fn INFO_GAP() -> f32 {
    rp(10.0)
}
/// Dynamic block: label rows 15 px, value rows 28 px, 8 px between the pairs, 20 px between
/// columns; static block: 18 px rows, 10 px in and 10 px between label and value columns.
#[allow(non_snake_case)]
fn DYN_LABEL_H() -> f32 {
    lh(12.0)
}
#[allow(non_snake_case)]
fn DYN_VALUE_H() -> f32 {
    lh(21.0)
}
#[allow(non_snake_case)]
fn DYN_PAIR_GAP() -> f32 {
    rp(8.0)
}
#[allow(non_snake_case)]
fn DYN_ROW() -> f32 {
    DYN_LABEL_H() + DYN_VALUE_H() + DYN_PAIR_GAP()
}
#[allow(non_snake_case)]
fn DYN_GAP() -> f32 {
    rp(20.0)
}
/// A static row: the 12 px font's line and 3 rp (18 px at 100 %, 30 at 150 %).
#[allow(non_snake_case)]
fn STAT_ROW() -> f32 {
    lh(12.0) + rp(3.0)
}
/// detailInfo's width in the UIFILE (402rp): narrower tables pages keep it and scroll
/// horizontally (`AtmDashboard::AdjustDashboardLayout`).
#[allow(non_snake_case)]
fn MIN_CONTENT_W() -> f32 {
    rp(402.0)
}
/// Scroll steps: an arrow click 10 px, a wheel line 10 px (the system's 3 lines a notch).
#[allow(non_snake_case)]
fn SCROLL_LINE() -> f32 {
    rp(10.0)
}
/// Chart titles and min/max labels: the 11 px font's line (13 px at 100 %), the chart 3 px
/// under the title.
#[allow(non_snake_case)]
fn LABEL_H() -> f32 {
    lh(11.0)
}
/// The title and the dynamic values: the theme's parts 14 and 19 give 29 and 21 px fonts,
/// drawn with 28 and 20 px at 100 % (measured: "CPU" 49 px wide, "4.75 GHz" 79) and 44 and
/// 32 at 150 %.
#[allow(non_snake_case)]
fn TITLE_FONT() -> f32 {
    fsize(29.0)
}
#[allow(non_snake_case)]
fn VALUE_FONT() -> f32 {
    fsize(21.0)
}
/// Vertical offset of the drawn text in its box (none with GDI-classic measuring).
const TEXT_DY: f32 = 0.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    Cpu,
    Memory,
    Disk,
    Network,
    Gpu,
}

impl Kind {
    /// CHART_TYPE, the row of the chart theme-part table at 0x1402e2190.
    fn chart_type(self) -> usize {
        match self {
            Kind::Cpu => 0,
            Kind::Memory => 1,
            Kind::Disk => 2,
            Kind::Network => 3,
            Kind::Gpu => 4,
        }
    }
}

/// CHARTVIEW parts per chart type: background, border, grid, line, fill, second line,
/// second fill, scale reference line, its text (`DAT_1402e2190`, 9 ints a row).
const CHART_PARTS: [[i32; 9]; 5] =
    [[1, 2, 3, 4, 5, 6, 7, 35, 36], [8, 9, 10, 11, 12, 13, 14, 37, 38], [15, 16, 17, 18, 19, 20, 21, 39, 40], [22, 23, 24, 25, 26, 27, 28, 41, 42], [43, 44, 45, 46, 47, 48, 49, 50, 51]];

/// One text run of a sidebar line: text and the run's left padding (the CPU speed and GPU
/// temperature elements have rect(5rp,0,0,0)).
type Run = (String, f32);

#[derive(Clone)]
struct Entry {
    kind: Kind,
    /// Position of the resource in its snapshot list (disks, adapters, GPUs).
    slot: usize,
    /// What keeps the selection on the same resource when the list changes: the disk number,
    /// the adapter's LUID.
    key: u64,
    name: String,
    lines: Vec<Vec<Run>>,
    series: [f64; POINTS],
    /// The sidebar chart's second series (network sends, dotted) and its scale reference line.
    second: Option<[f64; POINTS]>,
    reference: Option<(u16, String)>,
    /// The first line is the adapter name, which `UpdateSideBarWidth` sizes (network, GPU).
    adapter_line: bool,
    max: f64,
}

/// `ATM_CPU_CHART_MODE`, saved as `CpuMode` (the discriminant).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CpuMode {
    Overall,
    Logical,
    Numa,
    /// The logical processors as a heat map (`CpuHeatMap`), shown instead of the logical charts
    /// from 64 processors on (`AtmDashboard::ShowLogicalHeatMap`).
    HeatMap,
}

impl CpuMode {
    /// `CpuMode` in settings.json: 0 overall, 1 logical processors, 2 NUMA nodes, 3 heat map.
    pub fn from_setting(v: Option<u64>) -> Self {
        match v {
            Some(1) => CpuMode::Logical,
            Some(2) => CpuMode::Numa,
            Some(3) => CpuMode::HeatMap,
            _ => CpuMode::Overall,
        }
    }

    /// `AtmCpuView::InitializeChart`: a saved mode the machine can't show falls back. The heat
    /// map below 64 processors becomes the logical view, which needs 2-63 processors; NUMA
    /// needs two nodes; anything else shows the overall chart.
    pub fn initial(self, logical: usize, nodes: usize) -> Self {
        match self {
            CpuMode::HeatMap if logical >= 64 => CpuMode::HeatMap,
            CpuMode::HeatMap | CpuMode::Logical if (2..=63).contains(&logical) => CpuMode::Logical,
            CpuMode::Numa if nodes >= 2 => CpuMode::Numa,
            _ => CpuMode::Overall,
        }
    }
}

/// The summary view (`WdcMonitor::SnapMonitor`, `AtmDashboard::SnapDashboard`): the window shows
/// only the sidebar (a double-click in it, or Summary view on its menu) or only the selected
/// view's title and charts (a double-click on the view, or Graph summary view).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Snap {
    Sidebar,
    Tables,
}

/// A chart to draw this frame: key, rectangle in DIPs, what to draw.
struct ChartJob {
    key: String,
    r: D2D_RECT_F,
    kind: Kind,
    sidebar: bool,
    data: [f64; POINTS],
    /// The second series and whether it is filled: CPU kernel times (filled), disk writes (a
    /// dashed line).
    second: Option<([f64; POINTS], bool)>,
    max: f64,
    /// Auto-scaled charts: the reference line's position and text.
    reference: Option<(u16, String)>,
}

/// One value of the dynamic block: label, value, and for the disk and network speeds the
/// legend bar in front of them (`TmLegendElement`; true when dashed).
type Dyn = (String, String, Option<bool>);

fn dy(label: &str, value: String) -> Dyn {
    (label.to_string(), value, None)
}

pub struct PerfPage {
    surface: Surface,
    data: Option<Arc<UiData>>,
    selected: usize,
    hover: Option<usize>,
    entries: Vec<Entry>,
    cpu: Option<CpuStatic>,
    cpu_mode: CpuMode,
    /// `InitializeChart` has checked the saved mode against the machine.
    cpu_mode_checked: bool,
    kernel_times: bool,
    rate: RefreshRate,
    canvas: Option<Canvas>,
    /// One bitmap per chart size, reused by every chart of that size.
    bitmaps: HashMap<(i32, i32), ID2D1Bitmap1>,
    /// Grid animation counters per main chart: (counter, interval it was counted for).
    grids: HashMap<String, (u32, u32)>,
    last_seq: u64,
    colors: HashMap<(usize, bool, u8), ChartColors>,
    formats: HashMap<(u32, i32), IDWriteTextFormat>,
    /// Texts cut with an ellipsis: (text, size, width) to what is drawn.
    ellipsis: HashMap<(String, u32, u32), String>,
    /// Measured text widths: (text, size, scale) to DIPs.
    widths: HashMap<(String, u32, u32), f32>,
    text: Vec<u16>,
    /// chartInfo of the last frame, where a right click offers "Show kernel times".
    chart_info: D2D_RECT_F,
    /// Static facts of the snapshot's disks, read again when the set of disks changes.
    disks: Vec<DiskStatic>,
    /// Transfer-rate chart scale per disk number, from the first time its view was shown.
    disk_scales: HashMap<u32, AutoScale>,
    /// Throughput chart scales per adapter LUID: the view's chart (from the first time it was
    /// shown) and the sidebar's (from when the entry was added).
    net_scales: HashMap<u64, AutoScale>,
    net_sb_scales: HashMap<u64, AutoScale>,
    /// Widest dynamic block each view has had (`AtmDashboard::OnListenedPropertyChanged` sets
    /// the block's minimum size to every extent it takes, so it never shrinks).
    dyn_min: HashMap<Kind, f32>,
    /// And its tallest (the minimum size covers both; the GPU view's block has two or three
    /// rows by adapter).
    dyn_min_h: HashMap<Kind, f32>,
    /// The adapter entries that were there at a window resize or a navigation to the page
    /// (`AtmDashboard::OnWindowResize`, also called by `OnNavigateTo`): their adapter names have
    /// the width `GetAvailableSideBarTextWidth` gives; an entry added since keeps its text's
    /// width until the next one.
    sized: HashMap<(Kind, u64), f32>,
    /// Signal strength icons (Taskmgr.exe 30658-30663) drawn over the page background, per bar
    /// count, scale and background.
    icons: HashMap<(u8, u32, u32), ID2D1Bitmap1>,
    /// The engine selectors' expander (`gpuExpanderStyle`), per theme mode, scale and
    /// background.
    expanders: HashMap<(u8, u32, u32), ID2D1Bitmap1>,
    /// GPU view: single engine (`ATM_GPU_ENGINE_VIEW` 1) or multiple engines (0, the start
    /// mode; the original keeps it in a global, not in the settings).
    gpu_single_view: bool,
    /// Per adapter: the engines of the multi-engine charts (`ATM_GPU_DATA+0xa8c`, the first of
    /// the engine list when the view first showed the adapter) and of the single-engine chart
    /// (`+0xa88`, engine 0 at first).
    gpu_engines: HashMap<u64, Vec<u32>>,
    gpu_single: HashMap<u64, u32>,
    /// The engine selectors of the last frame: their button, the adapter and the chart (None
    /// for the single-engine chart).
    gpu_selectors: Vec<(D2D_RECT_F, u64, Option<usize>)>,
    pressed_selector: Option<usize>,
    /// The elements with a tooltip in the last frame (logical and NUMA charts, heat-map
    /// blocks): rectangle, key and text (`UpdateChartTooltips`,
    /// `UpdateHeatMapTooltipsAndParking`).
    tips: Vec<(D2D_RECT_F, String, String)>,
    tip: crate::tooltip::Tip,
    /// Charts whose grid stands still (`WdcChart::TurnOffGridAnimation`: `SwitchChart` turns it
    /// off on more than 8 logical or NUMA charts).
    static_grids: std::collections::HashSet<String>,
    /// The heat map's colours per level (`CpuHeatMap::RefreshColors`) for a theme mode.
    heat_colors: Option<(Mode, [Rgba; 6])>,
    /// High contrast: the sidebar entries' hover and selection backgrounds (`hc_list_colors`).
    hc_list: Option<[(Rgba, Rgba); 2]>,
    /// The parking state per processor as of the refresh before the latest: `AtmCpuView::Update`
    /// runs `CpuHeatMap::UpdateData` (the borders) before `UpdateCPUParkingStatus` updates the
    /// bits it reads.
    parked_prev: Vec<bool>,
    /// Refreshes seen: the original's history position (the slot order of its rings).
    samples: u64,
    nf: NumberFormat,
    /// The UI Automation tree (`perfuia`), served from the bar host's DirectUIHWND (dropped
    /// before it).
    access: Option<crate::perfuia::Access>,
    /// The sidebar's vertical and the tables page's horizontal `CCVScrollBar`/`CCHScrollBar`.
    bar_host: Option<crate::scrollbars::BarHost>,
    bars: Option<crate::scrollbars::ScrollBars>,
    /// The tables page's vertical bar (a second set, made when a view first overflows; its
    /// horizontal bar stays hidden).
    tb_bars: Option<crate::scrollbars::ScrollBars>,
    dark: bool,
    visible: bool,
    /// Sidebar scroll offset (down) and tables scroll offset (right), DIPs.
    sb_scroll: f32,
    tb_scroll: f32,
    /// Tables page scroll offset down, and (viewport, content) when the view's content is taller
    /// than the page (the GPU view's charts have a minimum height).
    tb_vscroll: f32,
    tb_vover: Option<(f32, f32)>,
    /// Last layout: sidebar entry widths, (viewport, content) of the sidebar and of the tables
    /// page when they overflow.
    entry_w: Vec<f32>,
    sb_over: Option<(f32, f32)>,
    tb_over: Option<(f32, f32)>,
    /// Width of the navigation pane while it lies over the page (DIPs from the window's left).
    overlay: Option<f32>,
    /// The summary view, while the window shows it.
    snap: Option<Snap>,
    /// Hide graphs (`AtmDashboard::ToggleSidebarCharts`): the sidebar shows a dot per entry
    /// instead of its chart. `SidebarChartTurnedOff` (DAT_14052ec6c), the automatic switch-off
    /// (DAT_14053454e: a server, or more than 12 entries at start) and `SidebarChartDisableOverridden`
    /// (DAT_14052ec6d), which keeps the automatic switch-off away once the user turned the graphs on.
    charts_turned_off: bool,
    charts_auto_off: bool,
    charts_override: bool,
    /// `CreateSidebar` has looked at the entry count.
    charts_checked: bool,
    /// The GPU entries that show their dot while the graphs are hidden (see `dotted`).
    gpu_dots: std::collections::HashSet<u64>,
    /// The dot icons (Taskmgr.exe PNG resources 31213-31240) by resource id.
    dots: HashMap<u32, Option<ID2D1Bitmap1>>,
    /// Bottom of the view's charts in the last layout (chartAndTitle's height, `CalculateSnapSize`).
    chart_bottom: f32,
    /// DirectUI's keyboard focus on the page, whether the focused element shows the focus border
    /// (`SetBorderUponNavigatingIntoElement` after keyboard navigation; mouse input and Tab clear
    /// it, `ClearAllKeyboardFocusBorders`), and whether the page's DirectUIHWND has the window
    /// focus.
    kfocus: Option<KFocus>,
    kborder: bool,
    kwindow: bool,
    /// The spoken names of the sidebar entries whose view has been current
    /// (`SetSidebarAccessibleName` renames the current view's entry each render; the name stays
    /// when the view changes). Others are named by their title.
    acc_names: HashMap<(Kind, u64), String>,
    /// The elements being built this frame (`render`), and chartInfo's index in them.
    ax: crate::perfuia::Builder,
    ax_ci: usize,
    /// The top of chartInfo's content (1 px lower while chartInfo shows the focus border).
    ci_top: f32,
    /// Fills drawn over the images (the focused selector's frames).
    over_fills: Vec<(D2D_RECT_F, Rgba)>,
    /// The resource title's description, set by the GPU view and kept.
    title_desc: String,
    /// The last press on the page (a focus it gives is not bordered).
    last_press: Option<std::time::Instant>,
    dirty: bool,
}

/// DirectUI's keyboard focus on the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KFocus {
    /// A sidebar entry, by resource.
    Entry(Kind, u64),
    /// chartInfo ("Resource Chart View").
    Chart,
    /// The GPU view's k-th engine selector (in layout order).
    Selector(usize),
}

/// What a key press on the page asks of the shell.
pub enum PerfKey {
    None,
    /// Tab past the page's last element (false) or Shift+Tab past its first (true): the focus
    /// goes on to the XAML content (`TMSetFocusOnWindow`).
    Leave(bool),
    /// The context menu key or Shift+F10: the menu for the focused element, at its bottom left
    /// (`WdcMonitor::OnInput` posts 0x4e3 with `DUI_GetElementBounds`), host DIPs.
    Menu(f32, f32),
    /// Enter or Space on an engine selector: its menu (`open_selector`).
    Selector(usize),
}

/// A setting changed from the page's context menus, for the shell to save, or a command for the
/// shell to carry out.
pub enum PerfChange {
    CpuMode(CpuMode),
    KernelTimes(bool),
    /// Copy (30445): the shell puts `copy_report` on the clipboard.
    Copy,
    /// Summary view (30552) or Graph summary view (30557): `SnapMonitor` with that part.
    Snap(Snap),
    /// Show graphs (30553) or Hide graphs (30555): the new `SidebarChartTurnedOff` and
    /// `SidebarChartDisableOverridden`.
    Graphs { turned_off: bool, overridden: bool },
}

/// What `details` gives the view: title, resource name, the dynamic values (rows, or columns
/// for the GPU view), the static rows and the signal strength icon's bars.
struct Details {
    title: String,
    name: String,
    dynamic: Vec<Vec<Dyn>>,
    columns: bool,
    statics: Vec<(String, String)>,
    signal: Option<u8>,
}

fn duration(t100ns: i64) -> String {
    let s = (t100ns / 10_000_000).max(0);
    format!("{}:{:02}:{:02}:{:02}", s / 86400, (s / 3600) % 24, (s / 60) % 60, s % 60)
}

/// `AtmBaseView::DashboardResourceValuePicker` for a value in MB: MB below 1024 (one decimal
/// between 0.1 and 100), GB below 1024 GB, then TB, PB; one decimal below 100.
fn mb_value(mb: f64) -> (f64, usize, &'static str) {
    let r = (mb + 0.5) as u64;
    if r < 1024 {
        (mb, if mb < 100.0 && mb > 0.1 { 1 } else { 0 }, "MB")
    } else if r < 0x10_0000 {
        let v = mb / 1024.0;
        (v, (v < 100.0) as usize, "GB")
    } else if r < 0x4000_0000 {
        let v = mb / 1048576.0;
        (v, (v < 100.0) as usize, "TB")
    } else {
        let v = mb / 1073741824.0;
        (v, (v < 100.0) as usize, "PB")
    }
}

fn bytes_text(b: u64) -> String {
    let (v, d, u) = mb_value(b as f64 / 1048576.0);
    format!("{v:.d$} {u}")
}

/// "a/b GB": both in the unit of `b` (`MatchResourceUnit`, one decimal below 1).
fn pair_text(a: u64, b: u64) -> String {
    let (vb, db, u) = mb_value(b as f64 / 1048576.0);
    let scale = match u {
        "MB" => 1.0,
        "GB" => 1024.0,
        "TB" => 1048576.0,
        _ => 1073741824.0,
    };
    let va = a as f64 / 1048576.0 / scale;
    let da = if va < 1.0 { 1 } else { db };
    format!("{va:.da$}/{vb:.db$} {u}")
}

/// SMBIOS type 17 memory type and form factor names, the original's tables at 0x14041a070
/// and 0x419dc0 (code, name).
fn memory_type_name(t: u8) -> &'static str {
    const T: [&str; 36] = [
        "", "Other", "Unknown", "DRAM", "EDRAM", "VRAM", "SRAM", "RAM", "ROM", "FLASH", "EEPROM", "FEPROM", "EPROM", "CDRAM", "3DRAM", "SDRAM", "SGRAM", "RDRAM", "DDR", "DDR2", "DDR2 FB-DIMM", "Reserved", "Reserved",
        "Reserved", "DDR3", "FBD2", "DDR4", "LPDDR", "LPDDR2", "LPDDR3", "LPDDR4", "Logical non-volatile device", "HBM", "HBM2", "DDR5", "LPDDR5",
    ];
    match t {
        0x24 => "HBM3",
        1..=0x23 => T[t as usize],
        _ => "Not Found",
    }
}

fn form_factor_name(f: u8) -> &'static str {
    const F: [&str; 18] = ["", "Other", "Unknown", "SIMM", "SIP", "Chip", "DIP", "ZIP", "Proprietary Card", "DIMM", "TSOP", "Row of chips", "RIMM", "SODIMM", "SRIMM", "FB-DIMM", "Die", "CAMM"];
    match f {
        1..=0x11 => F[f as usize],
        _ => "Not Found",
    }
}

fn pct(v: f64) -> String {
    format!("{}%", v.round() as i64)
}

impl PerfPage {
    #[allow(clippy::too_many_arguments)]
    pub fn new(gfx: &Gfx, host: &FrameworkElement, main: windows::Win32::Foundation::HWND, dark: bool, cpu_mode: CpuMode, kernel_times: bool, charts_turned_off: bool, charts_override: bool) -> Result<Self> {
        let bar_host = crate::scrollbars::BarHost::new(main).ok();
        let bars = bar_host.as_ref().map(|h| crate::scrollbars::ScrollBars::new(h.hwnd, dark));
        let access = bar_host.as_ref().map(|h| crate::perfuia::Access::new(h.hwnd));
        Ok(PerfPage {
            surface: Surface::new_opaque(gfx, host)?,
            data: None,
            selected: 0,
            hover: None,
            entries: Vec::new(),
            cpu: None,
            cpu_mode,
            cpu_mode_checked: false,
            kernel_times,
            rate: RefreshRate::Normal,
            canvas: None,
            bitmaps: HashMap::new(),
            grids: HashMap::new(),
            last_seq: 0,
            colors: HashMap::new(),
            formats: HashMap::new(),
            ellipsis: HashMap::new(),
            widths: HashMap::new(),
            text: Vec::new(),
            chart_info: rect(0.0, 0.0, 0.0, 0.0),
            disks: Vec::new(),
            disk_scales: HashMap::new(),
            net_scales: HashMap::new(),
            net_sb_scales: HashMap::new(),
            dyn_min: HashMap::new(),
            dyn_min_h: HashMap::new(),
            sized: Default::default(),
            icons: HashMap::new(),
            expanders: HashMap::new(),
            gpu_single_view: false,
            gpu_engines: HashMap::new(),
            gpu_single: HashMap::new(),
            gpu_selectors: Vec::new(),
            pressed_selector: None,
            tips: Vec::new(),
            tip: crate::tooltip::Tip::new(main),
            static_grids: Default::default(),
            heat_colors: None,
            hc_list: None,
            parked_prev: Vec::new(),
            samples: 0,
            nf: NumberFormat::from_user_locale(),
            bar_host,
            bars,
            tb_bars: None,
            dark,
            visible: true,
            sb_scroll: 0.0,
            tb_scroll: 0.0,
            tb_vscroll: 0.0,
            tb_vover: None,
            entry_w: Vec::new(),
            sb_over: None,
            tb_over: None,
            overlay: None,
            snap: None,
            charts_turned_off,
            charts_auto_off: false,
            charts_override,
            charts_checked: false,
            gpu_dots: Default::default(),
            dots: HashMap::new(),
            chart_bottom: 0.0,
            kfocus: None,
            kborder: false,
            kwindow: false,
            acc_names: HashMap::new(),
            access,
            ax: Default::default(),
            ax_ci: 0,
            ci_top: CHART_Y(),
            over_fills: Vec::new(),
            title_desc: String::new(),
            last_press: None,
            dirty: true,
        })
    }

    /// The sidebar shows dots instead of charts.
    fn charts_off(&self) -> bool {
        self.charts_turned_off || self.charts_auto_off
    }

    /// An entry shows its dot: with the graphs hidden, except a GPU entry made after the last
    /// toggle (`AtmGpuView::ToggleSidebarCharts` only switches the entries that exist, and at
    /// start `CreateSidebar` hides the graphs before the GPU entries are made: observed, the
    /// original starts with the GPU charts shown and dots everywhere else).
    fn dotted(&self, e: &Entry) -> bool {
        self.charts_off() && (e.kind != Kind::Gpu || self.gpu_dots.contains(&e.key))
    }

    /// Show graphs / Hide graphs (`ToggleSidebarCharts(true)`): an automatic switch-off is
    /// overridden for good, otherwise the user's choice flips.
    fn toggle_graphs(&mut self) -> PerfChange {
        if self.charts_auto_off {
            self.charts_override = true;
        } else {
            self.charts_turned_off = !self.charts_turned_off;
        }
        self.charts_auto_off = false;
        self.gpu_dots = if self.charts_off() { self.entries.iter().filter(|e| e.kind == Kind::Gpu).map(|e| e.key).collect() } else { Default::default() };
        self.rebuild_entries();
        PerfChange::Graphs { turned_off: self.charts_turned_off, overridden: self.charts_override }
    }

    fn rebuild_entries(&mut self) {
        if let Some(d) = self.data.clone() {
            self.set_data(d);
        }
        self.dirty = true;
    }

    pub fn snap(&self) -> Option<Snap> {
        self.snap
    }

    /// The page host's size in DIPs.
    pub fn host_size(&self) -> (f32, f32) {
        self.surface.size()
    }

    /// The part a double-click at (x, y) snaps to: the sidebar when it is shown and the point
    /// is in it (`SnapDashboard`: `IsDescendent(performancetab_graphs, element)`).
    pub fn snap_target(&self, x: f32) -> Snap {
        match self.snap {
            Some(s) => s,
            None if x < TB_X() => Snap::Sidebar,
            None => Snap::Tables,
        }
    }

    pub fn set_snap(&mut self, s: Option<Snap>) {
        if self.snap != s {
            self.snap = s;
            self.hover = None;
            self.sb_scroll = 0.0;
            self.tb_scroll = 0.0;
            self.tb_vscroll = 0.0;
            self.tip.hide();
            self.dirty = true;
        }
    }

    /// `CalculateSnapSize` for a part, from the last layout: its width, and the height of its
    /// content (the sidebar's entries, or chartAndTitle) plus 35 when that fits in the part,
    /// else the part's height (DIPs). The sidebar part is 218 wide; the tables part is the rest
    /// of the original's DirectUI host, which starts 1 px right of this page's host.
    pub fn snap_size(&self, s: Snap) -> (f32, f32) {
        let (w, h) = self.surface.size();
        match s {
            Snap::Sidebar => {
                let entries: f32 = self.entries.iter().map(|e| entry_h(e, self.dotted(e))).sum();
                (SB_W(), if entries <= h { entries + 35.0 } else { h })
            }
            Snap::Tables => {
                let content = self.chart_bottom;
                (w - TB_X(), if content <= h { content + 35.0 } else { h })
            }
        }
    }

    /// `_SetNextScale`: at the Low and Paused speeds the scale goes straight to its target.
    fn jump_scale(&self) -> bool {
        matches!(self.rate, RefreshRate::Low | RefreshRate::Paused)
    }

    pub fn needs_redraw(&self) -> bool {
        self.dirty
    }

    pub fn invalidate(&mut self) {
        self.colors.clear();
        self.heat_colors = None;
        self.hc_list = None;
        self.dirty = true;
    }

    pub fn set_rate(&mut self, r: RefreshRate) {
        if self.rate != r {
            self.rate = r;
            self.dirty = true;
        }
    }

    pub fn set_data(&mut self, d: Arc<UiData>) {
        let new_sample = d.snap.seq != self.last_seq;
        if new_sample {
            if let Some(old) = &self.data {
                self.parked_prev = old.snap.cpu.per_cpu.iter().map(|c| c.3).collect();
            }
        }
        self.last_seq = d.snap.seq;
        let numbers: Vec<u32> = d.snap.disks.iter().map(|x| x.index).collect();
        if !numbers.iter().eq(self.disks.iter().map(|x| &x.index)) {
            self.disks = tm_data::diskinfo::disk_static(&numbers);
        }
        if new_sample {
            // The grid moves one sample left per new sample (WdcChart::Render unpauses the
            // animation only when the history position changed).
            for (c, _) in self.grids.values_mut() {
                *c += 1;
            }
            // Each refresh renders the disk charts created so far and then counts their trend
            // down (TmTraceControl::ForceRenderUI: WdcMonitor::Render, then DecrementTrend).
            self.samples += 1;
            let jump = self.jump_scale();
            for (num, sc) in self.disk_scales.iter_mut() {
                if let Some(i) = d.snap.disks.iter().position(|x| x.index == *num) {
                    let (a, b) = disk_rings(&d, i, self.samples);
                    sc.render(&scale::DISK_RATE, 0, &a, Some(&b), jump);
                }
                sc.decrement();
            }
            // The network charts: the sidebar's of every connected adapter (created with the
            // entry and rendered at once) and the view's created so far; a disconnected
            // adapter's charts are not rendered (`EnableNetworkChart` turns auto-render off).
            for a in &d.snap.network.adapters {
                if a.connected && !self.net_sb_scales.contains_key(&a.luid) {
                    self.net_sb_scales.insert(a.luid, AutoScale::default());
                }
            }
            for (map, table) in [(&mut self.net_sb_scales, &scale::NET_RATE), (&mut self.net_scales, &scale::NET_RATE)] {
                for (luid, sc) in map.iter_mut() {
                    match d.snap.network.adapters.iter().position(|a| a.luid == *luid) {
                        Some(i) if d.snap.network.adapters[i].connected => {
                            let (recv, send) = net_rings(&d, i, self.samples);
                            sc.render(table, 0, &recv, Some(&send), jump);
                        }
                        _ => sc.non_render(table.len()),
                    }
                    sc.decrement();
                }
            }
        }
        if !self.charts_checked {
            // AtmDashboard::CreateSidebar: unless overridden, a server or more than 12 entries
            // (disks, network adapters, GPUs, CPU and memory) start with the graphs hidden.
            self.charts_checked = true;
            let n = d.snap.disks.len() + d.snap.network.adapters.len() + d.snap.gpu.adapters.len() + 2;
            #[cfg(target_arch = "x86_64")]
            let server = tm_data::cpuinfo::is_server();
            #[cfg(not(target_arch = "x86_64"))]
            let server = false;
            self.charts_auto_off = !self.charts_override && (server || n > 12);
        }
        let was = self.entries.get(self.selected).map(|e| (e.kind, e.key));
        self.entries = build_entries(&d, &self.disks, &self.net_sb_scales, &self.nf, self.charts_off());
        // The selection stays on its resource; a network view whose adapter went away shows the
        // first connected adapter (`ShowActiveNetwork`), else the CPU (`AutoSwitchToCpuView`).
        self.selected = match was {
            Some((k, key)) => self
                .entries
                .iter()
                .position(|e| e.kind == k && e.key == key)
                .or_else(|| (k == Kind::Network).then(|| self.entries.iter().position(|e| e.kind == Kind::Network)).flatten())
                .unwrap_or(0),
            None => 0,
        };
        self.data = Some(d);
        self.dirty = true;
    }

    pub fn set_visible(&mut self, on: bool) {
        if self.visible != on {
            self.visible = on;
            self.dirty = true;
            if !on {
                self.tip.hide();
                if let Some(b) = self.tb_bars.as_mut() {
                    b.hide();
                }
                if let (Some(h), Some(b)) = (self.bar_host.as_mut(), self.bars.as_mut()) {
                    b.hide();
                    h.place(windows::Win32::Foundation::RECT::default(), false, &[]);
                }
            }
        }
    }

    /// The navigation pane opened over the page (its width) or closed: the bars, being
    /// windows, would show through it, so its area is cut out of their region.
    pub fn set_overlay(&mut self, pane: Option<f32>) {
        if self.overlay != pane {
            self.overlay = pane;
            self.dirty = true;
        }
    }

    /// `AtmDashboard::OnWindowResize` (the window resized while the page shows, or the page
    /// navigated to): `UpdateSideBarWidth` sizes the adapter names of the entries there now.
    /// `width` is the client width in pixels for a resize (the summary view sizes the names to
    /// it), None for a navigation.
    pub fn window_resized(&mut self, width: Option<i32>) {
        let scale = self.surface.scale.max(1.0);
        let w = sidebar_text_width(scale, width.filter(|_| self.snap.is_some()));
        self.sized.extend(self.entries.iter().filter(|e| e.adapter_line).map(|e| ((e.kind, e.key), w)));
        self.dirty = true;
    }

    pub fn set_theme(&mut self, dark: bool) {
        self.dark = dark;
        for b in [&self.bars, &self.tb_bars].into_iter().flatten() {
            b.set_theme(dark);
        }
        self.invalidate();
    }

    /// Sidebar entries (scrolled), each as wide as the last layout made it.
    /// The entry with the focus border, which is 2 px taller (the 1 px border is added to its
    /// extent, observed) and moves the entries under it down.
    fn bordered_entry(&self) -> Option<usize> {
        if self.kborder {
            self.focus_entry()
        } else {
            None
        }
    }

    fn entry_rects(&self) -> Vec<D2D_RECT_F> {
        let mut y = BTN_Y() - self.sb_scroll;
        let b = self.bordered_entry();
        self.entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let h = entry_h(e, self.dotted(e)) + if b == Some(i) { 2.0 * px1() } else { 0.0 };
                let r = rect(BTN_X(), y, BTN_X() + self.entry_w.get(i).copied().unwrap_or(BTN_W()), y + h);
                y += h;
                r
            })
            .collect()
    }

    /// The sidebar viewer's right edge: 210 px from the sidebar's left, or in the sidebar's
    /// summary view the page's (`SnapDashboard` makes the sidebar as wide as it can be).
    fn sb_view_r(&self) -> f32 {
        match self.snap {
            Some(Snap::Sidebar) => self.surface.size().0,
            _ => SB_VIEW_R(),
        }
    }

    /// The tables page's left edge: after the sidebar, or in the view's summary view where the
    /// original's DirectUI host starts (the sidebar is not laid out).
    fn tb_x(&self) -> f32 {
        match self.snap {
            Some(Snap::Tables) => SB_X(),
            _ => TB_X(),
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        let bar = if self.sb_over.is_some() { self.bar_dip() } else { 0.0 };
        if self.snap == Some(Snap::Tables) || x < SB_X() || x >= self.sb_view_r() - bar || y < BTN_Y() {
            return None;
        }
        self.entry_rects().iter().position(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    }

    /// Pointer press in host coordinates: selects a sidebar entry, or presses an engine
    /// selector.
    pub fn pointer_pressed(&mut self, x: f32, y: f32) {
        self.pressed_selector = None;
        self.tip.hide();
        if let Some(i) = self.hit(x, y) {
            if i != self.selected {
                self.selected = i;
                self.dirty = true;
            }
            self.press_focus(Some(i), x);
            return;
        }
        self.press_focus(None, x);
        self.pressed_selector = self.selector_at(x, y);
    }

    /// Pointer release: a click on an engine selector (pressed and released over it) opens its
    /// menu.
    pub fn pointer_released(&mut self, hwnd: windows::Win32::Foundation::HWND, x: f32, y: f32) {
        let Some(k) = self.pressed_selector.take() else { return };
        if self.selector_at(x, y) == Some(k) {
            let (r, key, chart) = self.gpu_selectors[k];
            self.engine_menu(hwnd, r, key, chart);
        }
    }

    fn selector_at(&self, x: f32, y: f32) -> Option<usize> {
        self.gpu_selectors.iter().position(|(r, ..)| x >= r.left && x < r.right && y >= r.top && y < r.bottom)
    }

    /// `WdcMonitor::DashboardEngineMenu`: the adapter's engines (`GetEngineNames`) in a popup at
    /// the selector's bottom left; the choice goes to that chart (`AtmGpuView::SwitchEngine`).
    fn engine_menu(&mut self, hwnd: windows::Win32::Foundation::HWND, r: D2D_RECT_F, key: u64, chart: Option<usize>) {
        use windows::Win32::UI::WindowsAndMessaging::{AppendMenuW, CreatePopupMenu, MF_STRING};
        let Some(a) = self.data.as_ref().and_then(|d| d.snap.gpu.adapters.iter().find(|a| a.key() == key).cloned()) else { return };
        let Some(origin) = windows::core::Interface::cast::<tm_xaml::Windows::UI::Xaml::UIElement>(self.surface.host())
            .ok()
            .and_then(|e| e.TransformToVisual(None).ok())
            .and_then(|tr| tr.TransformPoint(windows::Foundation::Point { X: 0.0, Y: 0.0 }).ok())
        else {
            return;
        };
        let s = self.surface.scale.max(0.5);
        let mut pt = windows::Win32::Foundation::POINT { x: ((origin.X + r.left) * s).round() as i32, y: ((origin.Y + r.bottom) * s).round() as i32 };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut pt);
            let Ok(m) = CreatePopupMenu() else { return };
            for (i, e) in a.engines.iter().enumerate() {
                let _ = AppendMenuW(m, MF_STRING, i + 1, &windows::core::HSTRING::from(e.name.as_str()));
            }
            let cmd = crate::menus::track_at(hwnd, m, pt.x, pt.y) as usize;
            let Some(e) = cmd.checked_sub(1).and_then(|i| a.engines.get(i)) else { return };
            match chart {
                Some(k) => {
                    if let Some(v) = self.gpu_engines.get_mut(&key).and_then(|v| v.get_mut(k)) {
                        *v = e.id;
                    }
                }
                None => {
                    self.gpu_single.insert(key, e.id);
                }
            }
        }
        self.dirty = true;
    }

    pub fn pointer_moved(&mut self, x: f32, y: f32) {
        let h = self.hit(x, y);
        if h != self.hover {
            self.hover = h;
            self.dirty = true;
        }
        self.update_tip(x, y);
    }

    /// The page host's origin in the main window's client area, DIPs.
    fn host_origin(&self) -> Option<(f32, f32)> {
        let o = windows::core::Interface::cast::<tm_xaml::Windows::UI::Xaml::UIElement>(self.surface.host())
            .ok()
            .and_then(|e| e.TransformToVisual(None).ok())
            .and_then(|tr| tr.TransformPoint(windows::Foundation::Point { X: 0.0, Y: 0.0 }).ok())?;
        Some((o.X, o.Y))
    }

    /// DirectUI shows the hovered element's accessible description as a tooltip: the logical
    /// and NUMA charts' "CPU 3", "NUMA node 0" (" - Parked" added while parked) and the heat
    /// map's blocks.
    fn update_tip(&mut self, x: f32, y: f32) {
        let hit = self.tips.iter().find(|(r, ..)| x >= r.left && x < r.right && y >= r.top && y < r.bottom).cloned();
        let hit = hit.and_then(|(r, key, text)| {
            let (ox, oy) = self.host_origin()?;
            let s = self.surface.scale.max(0.5);
            let px = |v: f32| (v * s).round() as i32;
            Some((key, text, windows::Win32::Foundation::RECT { left: px(ox + r.left), top: px(oy + r.top), right: px(ox + r.right), bottom: px(oy + r.bottom) }))
        });
        self.tip.hover(self.dark, hit);
    }

    /// Bar thickness in DIPs.
    fn bar_dip(&self) -> f32 {
        let px = self.bar_host.as_ref().map(|h| crate::scrollbars::ScrollBars::thickness(h.hwnd)).unwrap_or(17);
        px as f32 / self.surface.scale.max(0.5)
    }

    /// A wheel turn over the page: the sidebar, or the tables page when its content is taller
    /// than the page, scrolls 10 px per wheel line (a page with the "one screen" setting); the
    /// tables page does not scroll sideways with the wheel.
    pub fn wheel(&mut self, delta: i16, x: f32) {
        use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
        // AtmDashboard::OnInput (the wheel) clears the focus borders.
        if std::mem::take(&mut self.kborder) {
            self.dirty = true;
        }
        let tables = x >= self.tb_x() && self.snap != Some(Snap::Sidebar);
        let Some((view, content)) = (if tables { self.tb_vover } else { self.sb_over }) else { return };
        let mut n = 3u32;
        unsafe {
            let _ = SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, Some(&mut n as *mut u32 as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        }
        let step = if n == u32::MAX { view } else { n as f32 * SCROLL_LINE() };
        let pos = if tables { &mut self.tb_vscroll } else { &mut self.sb_scroll };
        let t = (*pos - delta as f32 / 120.0 * step).clamp(0.0, (content - view).max(0.0));
        if t != *pos {
            *pos = t;
            self.hover = None;
            self.dirty = true;
        }
    }

    /// WM_VSCROLL / WM_HSCROLL from one of the page's bars; false if `bar` isn't one of them.
    pub fn on_scrollbar(&mut self, bar: windows::Win32::Foundation::HWND, code: u32) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GetScrollInfo, SB_CTL, SCROLLINFO, SIF_ALL};
        // 0 the sidebar's bar, 1 the tables page's horizontal bar, 2 its vertical bar.
        let which = match self.bars.as_ref().and_then(|b| b.owns(bar)) {
            Some(v) => if v { 0 } else { 1 },
            None if self.tb_bars.as_ref().and_then(|b| b.owns(bar)) == Some(true) => 2,
            None => return false,
        };
        let mut si = SCROLLINFO { cbSize: std::mem::size_of::<SCROLLINFO>() as u32, fMask: SIF_ALL, ..Default::default() };
        unsafe {
            let _ = GetScrollInfo(bar, SB_CTL, &mut si);
        }
        let s = self.surface.scale.max(0.5);
        let over = [self.sb_over, self.tb_over, self.tb_vover][which];
        let Some((view, content)) = over else { return true };
        let pos = [&mut self.sb_scroll, &mut self.tb_scroll, &mut self.tb_vscroll].into_iter().nth(which).unwrap();
        *pos = crate::scrollbars::target(code, *pos * s, SCROLL_LINE() * s, view * s, (content - view).max(0.0) * s, si.nTrackPos) / s;
        self.dirty = true;
        true
    }

    /// Places the bars over the page (main-window client pixels) after a layout.
    fn update_bars(&mut self, w: f32, h: f32) {
        let sb_r = self.sb_view_r();
        let tb_x = self.tb_x();
        let (Some(host), Some(bars)) = (self.bar_host.as_mut(), self.bars.as_mut()) else { return };
        let Some(origin) = windows::core::Interface::cast::<tm_xaml::Windows::UI::Xaml::UIElement>(self.surface.host())
            .ok()
            .and_then(|e| e.TransformToVisual(None).ok())
            .and_then(|tr| tr.TransformPoint(windows::Foundation::Point { X: 0.0, Y: 0.0 }).ok())
        else {
            return;
        };
        let s = self.surface.scale.max(0.5);
        let px = |d: f32| (d * s).round() as i32;
        // The DirectUI host starts 1 px right of the page host (measured: TmWindow at the
        // sidebar page's left edge); the bars' rectangles are relative to it.
        let off = (SB_X() * s).round() as i32;
        let full = windows::Win32::Foundation::RECT { left: px(origin.X) + off, top: px(origin.Y), right: px(origin.X + w), bottom: px(origin.Y + h) };
        let t = crate::scrollbars::ScrollBars::thickness(host.hwnd);
        let r = |l: f32, tp: f32, rt: f32, b: f32| windows::Win32::Foundation::RECT { left: px(l) - off, top: px(tp), right: px(rt) - off, bottom: px(b) };
        // The sidebar's bar: the viewer's right 17 px, from its top to the page bottom.
        let v = self.sb_over.map(|(view, content)| {
            let rc = r(sb_r - t as f32 / s, BTN_Y(), sb_r, h);
            (rc, (px(self.sb_scroll), px(view).max(1), px(content) - 1))
        });
        // The tables page's bar: under its viewer (17 px in) along the page bottom.
        let hb = self.tb_over.map(|(view, content)| {
            let rc = r(tb_x + PAD_L(), h - t as f32 / s, w, h);
            (rc, (px(self.tb_scroll), px(view).max(1), px(content) - 1))
        });
        bars.place(v, hb, self.visible);
        // Its vertical bar: the page's right 17 px, from the page top to its bottom (measured).
        let vb = self.tb_vover.map(|(view, content)| {
            let bottom = if self.tb_over.is_some() { h - t as f32 / s } else { h };
            (r(w - t as f32 / s, 0.0, w, bottom), (px(self.tb_vscroll), px(view).max(1), px(content) - 1))
        });
        let mut all: Vec<windows::Win32::Foundation::RECT> = bars.rects().to_vec();
        if vb.is_some() && self.tb_bars.is_none() {
            self.tb_bars = Some(crate::scrollbars::ScrollBars::new(host.hwnd, self.dark));
        }
        if let Some(tb) = self.tb_bars.as_mut() {
            tb.place(vb, None, self.visible);
            all.extend_from_slice(tb.rects());
        }
        let cut = self.overlay.map(|p| px(p - origin.X) - off).unwrap_or(i32::MIN);
        let shown: Vec<windows::Win32::Foundation::RECT> = all.iter().map(|r| windows::Win32::Foundation::RECT { left: r.left.max(cut), ..*r }).filter(|r| r.left < r.right).collect();
        host.place(full, self.visible, &shown);
    }

    pub fn pointer_exited(&mut self) {
        self.tip.hide();
        if self.hover.take().is_some() {
            self.dirty = true;
        }
    }

    fn format(&mut self, gfx: &Gfx, size: f32, align: DWRITE_TEXT_ALIGNMENT) -> IDWriteTextFormat {
        self.formats
            .entry((size.to_bits(), align.0))
            .or_insert_with(|| unsafe {
                let f = gfx.dwrite.CreateTextFormat(w!("Segoe UI"), None, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us")).expect("CreateTextFormat");
                let _ = f.SetTextAlignment(align);
                let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
                let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                f
            })
            .clone()
    }

    /// DirectUI's endellipsis (DrawTextW with DT_END_ELLIPSIS): a text wider than `avail` keeps
    /// as many characters as fit in front of "..." (a space before it stays).
    fn end_ellipsis(&mut self, gfx: &Gfx, s: &str, size: f32, avail: f32) -> String {
        let key = (s.to_string(), size.to_bits(), avail.to_bits());
        if let Some(v) = self.ellipsis.get(&key) {
            return v.clone();
        }
        let mut out = s.to_string();
        if avail <= 0.0 {
            // An element pushed past the page's edge has no width and shows nothing (observed:
            // the narrow GPU view's values when "Hardware reserved memory:" fills the row).
            out.clear();
        } else if self.measure(gfx, s, size) > avail {
            let chars: Vec<char> = s.chars().collect();
            let mut n = chars.len();
            loop {
                out = chars[..n].iter().collect::<String>() + "...";
                if n == 0 || self.measure(gfx, &out, size) <= avail {
                    break;
                }
                n -= 1;
            }
        }
        if self.ellipsis.len() > 64 {
            self.ellipsis.clear();
        }
        self.ellipsis.insert(key, out.clone());
        out
    }

    fn chart_colors(&mut self, kind: Kind, sidebar: bool, pal: &Palette) -> ChartColors {
        let key = (kind.chart_type(), sidebar, pal.mode as u8);
        if let Some(c) = self.colors.get(&key) {
            return *c;
        }
        let c = theme_chart_colors(kind.chart_type(), sidebar, pal.mode);
        self.colors.insert(key, c);
        c
    }

    /// `WdcMonitor::DashboardContextMenu`: menu 30207 over the sidebar, else the dashboard
    /// menu (48449 with feature 57481746, else 30206) set up for the selected view. Returns a
    /// setting the shell should save.
    pub fn context_menu(&mut self, hwnd: windows::Win32::Foundation::HWND, x: f32, y: f32) -> Option<PerfChange> {
        use crate::menus::{self, State};
        // DashboardContextMenu: the sidebar's menu when the click is inside the shown sidebar.
        let sidebar = match self.snap {
            Some(Snap::Sidebar) => true,
            Some(Snap::Tables) => false,
            None => x >= SB_X() && x < TB_X(),
        };
        let id = if sidebar {
            30207
        } else if tm_sys::feature::configured_state(57481746) == tm_sys::feature::ConfiguredState::Enabled {
            48449
        } else {
            30206
        };
        let menu = tm_res::menu(id)?;
        let kind = self.entries.get(self.selected).map(|e| e.kind).unwrap_or(Kind::Cpu);
        let d = self.data.clone();
        let has = |k: Kind| self.entries.iter().any(|e| e.kind == k);
        // `WdcGpuMonitor::UpdateGpuHeaders` grays View > GPU without a visible GPU (with feature
        // 56966776 NPUs and compute accelerators don't count) and View > NPU without a visible
        // NPU; both flags start clear, and the NPU one is only set with that feature.
        let npu_feature = d.as_ref().is_some_and(|d| d.snap.features.npu.enabled);
        let hw_type = |e: &Entry| d.as_ref().and_then(|d| d.snap.gpu.adapters.get(e.slot)).map(|a| a.hw_type).unwrap_or(0);
        let is_npu = |e: &Entry| e.kind == Kind::Gpu && hw_type(e) == 1;
        let has_gpu = self.entries.iter().any(|e| e.kind == Kind::Gpu && !(npu_feature && is_npu(e)));
        let no_npu = npu_feature && !d.as_ref().is_some_and(|d| d.snap.gpu.has_npu);
        let npu_view = id == 48449 && self.entries.get(self.selected).is_some_and(is_npu);
        let logical = d.as_ref().map(|d| d.snap.cpu.per_cpu.len()).unwrap_or(0);
        let nodes = d.as_ref().map(|d| d.snap.cpu.per_node.len()).unwrap_or(0);
        let ci = self.chart_info;
        let in_chart = x > ci.left && x < ci.right && y > ci.top && y < ci.bottom;
        let (mode, kernel) = (self.cpu_mode, self.kernel_times);
        let (snapped, charts_off) = (self.snap.is_some(), self.charts_off());
        let view_ids = [30446u32, 30447, 30448, 30449, 41029, 48448];
        let current_view = match kind {
            Kind::Cpu => 30446,
            Kind::Memory => 30447,
            Kind::Disk => 30448,
            Kind::Network => 30449,
            // UpdateViewRadioButtonIndex: with feature 57481746 an NPU on the GPU view checks NPU.
            Kind::Gpu if npu_view => 48448,
            Kind::Gpu => 41029,
        };
        let state = |c: u32| -> State {
            let radio = |on: bool| State { checked: on, radio: true, ..State::SHOW };
            match c {
                // Change graph to: the engine modes on the GPU view, else the CPU modes (NUMA
                // needs two nodes; logical needs 2-63 processors, or 64 and more for the heat
                // map, which checks the same item).
                30442..=30444 if kind == Kind::Gpu => State::HIDE,
                30442 => radio(mode == CpuMode::Overall),
                30443 if !(2..=63).contains(&logical) && logical < 64 => State::DISABLED,
                30443 => radio(matches!(mode, CpuMode::Logical | CpuMode::HeatMap)),
                30444 if nodes < 2 => State::DISABLED,
                30444 => radio(mode == CpuMode::Numa),
                41030 if kind == Kind::Gpu => radio(self.gpu_single_view),
                41031 if kind == Kind::Gpu => radio(!self.gpu_single_view),
                41030 | 41031 => State::HIDE,
                30550 if kind == Kind::Cpu && in_chart => State { checked: kernel, ..State::SHOW },
                30550 => State::HIDE,
                // Graph summary view and the sidebar's Summary view: checked in the summary view.
                30557 | 30552 => State { checked: snapped, ..State::SHOW },
                30449 if !has(Kind::Network) => State::DISABLED,
                41029 if !has_gpu => State::DISABLED,
                48448 if no_npu => State::DISABLED,
                c if view_ids.contains(&c) => radio(c == current_view),
                30551 if kind == Kind::Network => State::SHOW,
                30551 => State::HIDE,
                // Sidebar menu: Show graphs while the graphs are hidden, else Hide graphs.
                30553 if !charts_off => State::HIDE,
                30555 if charts_off => State::HIDE,
                _ => State::SHOW,
            }
        };
        let submenu = |c: u32| c != 30558 || kind == Kind::Cpu || kind == Kind::Gpu;
        let m = menus::build(&menu, &state, &submenu, &[]);
        let cmd = menus::track(hwnd, m);
        let change = match cmd {
            30442 => Some(CpuMode::Overall),
            // AtmDashboard::ShowLogicalHeatMap: 64 processors or more.
            30443 if logical >= 64 => Some(CpuMode::HeatMap),
            30443 => Some(CpuMode::Logical),
            30444 => Some(CpuMode::Numa),
            _ => None,
        };
        if let Some(m) = change {
            self.cpu_mode = m;
            self.dirty = true;
            return Some(PerfChange::CpuMode(m));
        }
        if cmd == 41030 || cmd == 41031 {
            // AtmDashboard::SwitchEngineView.
            self.gpu_single_view = cmd == 41030;
            self.dirty = true;
            return None;
        }
        if cmd == 30550 {
            self.kernel_times = !self.kernel_times;
            self.dirty = true;
            return Some(PerfChange::KernelTimes(self.kernel_times));
        }
        match cmd {
            30445 => return Some(PerfChange::Copy),
            // SnapMonitor with chartInfo (the view) or the sidebar.
            30557 => return Some(PerfChange::Snap(Snap::Tables)),
            30552 => return Some(PerfChange::Snap(Snap::Sidebar)),
            30553 | 30555 => return Some(self.toggle_graphs()),
            _ => {}
        }
        // SwitchDashboardView(4, ..., adapter view): with feature 57481746 GPU selects the first
        // adapter that is not an NPU, NPU the first NPU (`UpdateSidebarFocusForHardwareType`);
        // without it GPU selects the first adapter.
        let target = match cmd {
            30446 => self.entries.iter().position(|e| e.kind == Kind::Cpu),
            30447 => self.entries.iter().position(|e| e.kind == Kind::Memory),
            30448 => self.entries.iter().position(|e| e.kind == Kind::Disk),
            30449 => self.entries.iter().position(|e| e.kind == Kind::Network),
            41029 if id == 48449 => self.entries.iter().position(|e| e.kind == Kind::Gpu && !is_npu(e)),
            41029 => self.entries.iter().position(|e| e.kind == Kind::Gpu),
            48448 => self.entries.iter().position(is_npu),
            _ => None,
        };
        if let Some(i) = target {
            self.selected = i;
            self.dirty = true;
        }
        None
    }

    pub fn render(&mut self, gfx: &Gfx, pal: &Palette) -> Result<()> {
        self.dirty = false;
        if self.cpu.is_none() {
            self.cpu = Some(tm_data::cpuinfo::cpu_static());
        }
        if !self.cpu_mode_checked {
            // InitializeChart runs with RunTimeSettings' counts from GetLogicalProcessorInformationEx.
            let st = self.cpu.as_ref().unwrap();
            self.cpu_mode = self.cpu_mode.initial(st.logical as usize, st.nodes as usize);
            self.cpu_mode_checked = true;
        }
        self.tips.clear();
        self.static_grids.clear();
        let (w, h) = self.surface.size();
        let h_full = h;
        let scale = self.surface.scale.max(1.0);
        set_dui_scale(scale);
        let sized = self.sized.clone();
        let name_w = |e: &Entry| sized.get(&(e.kind, e.key)).copied();
        let dpi = (96.0 * scale).round() as u32;
        // Overflow: the sidebar scrolls when its entries are taller than the viewer (7 px
        // down to the page bottom), and its entries then leave room for the bar; each entry is
        // as wide as the viewer allows or as its text needs (80 px in, 9 px padding).
        // In a summary view only one part is laid out: the sidebar over the whole page, or the
        // tables page from the host's left.
        let snap = self.snap;
        let sb_shown = snap != Some(Snap::Tables);
        let tb_shown = snap != Some(Snap::Sidebar);
        let sb_view_r = self.sb_view_r();
        let tb_x = self.tb_x();
        let dots: Vec<bool> = self.entries.iter().map(|e| self.dotted(e)).collect();
        // With the graphs hidden the text follows the dot element (measured 38 px further left).
        let text_x = |dot: bool| if dot { SB_TEXT_X() - rp(38.0) } else { SB_TEXT_X() };
        let bar = self.bar_dip();
        let sb_view = (h - BTN_Y()).max(0.0);
        let sb_content: f32 = self.entries.iter().zip(&dots).map(|(e, d)| entry_h(e, *d)).sum::<f32>() + if self.bordered_entry().is_some() { 2.0 * px1() } else { 0.0 };
        self.sb_over = (sb_shown && sb_content > sb_view).then_some((sb_view, sb_content));
        self.sb_scroll = self.sb_scroll.clamp(0.0, (sb_content - sb_view).max(0.0));
        let avail = sb_view_r - BTN_X() - (SB_VIEW_R() - BTN_X() - BTN_W()) - if self.sb_over.is_some() { bar } else { 0.0 };
        let entries = std::mem::take(&mut self.entries);
        // Each entry's text column, as wide as its widest line, gives its width.
        let cols: Vec<f32> = entries
            .iter()
            .map(|e| {
                let mut col = self.measure(gfx, &e.name, 16.0);
                for (k, l) in e.lines.iter().enumerate() {
                    let lw: f32 = match name_w(e) {
                        Some(nw) if k == 0 && e.adapter_line => nw,
                        _ => l.iter().map(|(s, pad)| rp(*pad) + self.measure(gfx, s, 12.0)).sum(),
                    };
                    col = col.max(lw);
                }
                ceil_px(col)
            })
            .collect();
        self.entry_w = cols.iter().zip(&dots).map(|(col, dot)| avail.max(ceil_px(text_x(*dot) + col + rp(9.0)))).collect();
        self.entries = entries;
        // The tables page keeps detailInfo's 402 px and scrolls under its viewer (17 px in).
        let tb_view = (w - tb_x - PAD_L()).max(0.0);
        self.tb_over = (tb_shown && tb_view < MIN_CONTENT_W()).then_some((tb_view, MIN_CONTENT_W()));
        self.tb_scroll = self.tb_scroll.clamp(0.0, (MIN_CONTENT_W() - tb_view).max(0.0));
        let tb_h = h - if self.tb_over.is_some() { bar } else { 0.0 };
        let sb_bar = self.sb_over.is_some();
        let mut texts: Vec<Text> = Vec::new();
        let mut jobs: Vec<ChartJob> = Vec::new();
        let mut fills: Vec<(D2D_RECT_F, Rgba)> = Vec::new();
        let mut images: Vec<(D2D_RECT_F, ID2D1Bitmap1)> = Vec::new();
        // Measured: dark #FFFFFF / #CDCDCD text and a #272727 hover/selection fill, light
        // #000000 / #646464 and #F6F6F6.
        let (primary, secondary, sel_fill) = match pal.mode {
            Mode::Dark => (Rgba::hex(0xFFFFFF), Rgba::hex(0xCDCDCD), Rgba::hex(0x272727)),
            Mode::Light => (Rgba::hex(0x000000), Rgba::hex(0x646464), Rgba::hex(0xF6F6F6)),
            Mode::HighContrast => (pal.text, pal.text, pal.row_selected),
        };

        // UI Automation: the DirectUI root (1 px right of the page host) and its pages.
        let mut focus_el: Option<usize> = None;
        let focus_idx = self.focus_entry();
        // Only while a UI Automation client is around (`perfuia::wanted`).
        let mut ax = crate::perfuia::Builder { on: crate::perfuia::wanted(), ..Default::default() };
        ax.els[0].rect = [SB_X(), 0.0, w, h_full];
        let graphs = (sb_shown && ax.on).then(|| ax.add(0, El::new(Ax::Page, mui(34223), "performancetab_graphs", [SB_X(), 0.0, if snap == Some(Snap::Sidebar) { w } else { SB_X() + SB_W() }, h_full])));

        // Sidebar.
        let rects = self.entry_rects();
        let bordered = self.bordered_entry();
        // A key-focused entry takes the selection colour while the page has the window focus
        // (`SetSelectionColorForButton` on KeyFocused).
        let key_entry = if self.kwindow { self.focus_entry() } else { None };
        // `SetSidebarAccessibleName`: the current view's entry is renamed each render, without a
        // name-change event (observed: Narrator reads the focused CPU entry once, though its name
        // changes every second).
        if let Some(e) = self.entries.get(self.selected) {
            let n = self.spoken_name(e);
            self.acc_names.insert((e.kind, e.key), n);
        }
        let entries = std::mem::take(&mut self.entries);
        let mut sb_images: Vec<(D2D_RECT_F, ID2D1Bitmap1)> = Vec::new();
        for (i, (e, r)) in entries.iter().zip(&rects).enumerate() {
            // The focus border moves the content 1 px right and down.
            let (bx, by) = if bordered == Some(i) { (px1(), px1()) } else { (0.0, 0.0) };
            if let Some(g) = graphs {
                let ids = self.entry_ids(e);
                let name = self.acc_names.get(&(e.kind, e.key)).cloned().unwrap_or_else(|| e.name.clone());
                let mut be = El::new(Ax::Button, &name, &ids.button, [r.left, r.top, r.right, r.bottom]).help(&ids.help);
                be.offscreen = r.bottom <= BTN_Y() || r.top >= h;
                let b = ax.add(g, be);
                if focus_idx == Some(i) {
                    focus_el = Some(b);
                }
                let off = r.bottom <= BTN_Y() || r.top >= h;
                if !dots[i] {
                    let (cx, cy) = (r.left + rp(10.0) + bx, r.top + rp(5.0) + rp(5.0) + by);
                    let mut c = El::new(Ax::Chart, &ids.chart_name, &ids.chart, [cx, cy, cx + rp(60.0), cy + chart_h(e)]).help(&ids.chart_help);
                    c.offscreen = off;
                    ax.add(b, c);
                }
                let tx = r.left + text_x(dots[i]) + bx;
                let ty = r.top + rp(5.0) + by;
                // Element widths (measured against GDI's): a line element without left padding
                // is its text plus 1 px, one with padding the padding plus its text; the title
                // and the single-element lines span the widest line.
                let mut run_w: Vec<Vec<f32>> = Vec::new();
                for line in &e.lines {
                    let mut v = Vec::new();
                    for (s, pad) in line {
                        let tw = ceil_px(self.measure(gfx, s, 12.0));
                        v.push(if *pad > 0.0 { rp(*pad) + tw } else { tw + rp(1.0) });
                    }
                    run_w.push(v);
                }
                let mut col = ceil_px(self.measure(gfx, &e.name, 16.0));
                for (k, v) in run_w.iter().enumerate() {
                    col = col.max(match name_w(e) {
                        Some(nw) if k == 0 && e.adapter_line => nw,
                        _ => v.iter().sum(),
                    });
                }
                let mut t = El::new(Ax::Text, &e.name, &ids.name, [tx, ty, tx + col, ty + lh(16.0)]);
                // The original reports a title equal to its adapter name as not a content element.
                t.content = e.lines.first().and_then(|l| l.first()).is_none_or(|f| f.0 != e.name);
                t.offscreen = off;
                ax.add(b, t);
                for (k, line) in e.lines.iter().enumerate() {
                    let y = ty + lh(16.0) + lh(12.0) * k as f32;
                    let mut x = tx;
                    for (n, (s, _)) in line.iter().enumerate() {
                        let aid = ids.lines.get(k).and_then(|l| l.get(n)).cloned().unwrap_or_default();
                        let x1 = if line.len() == 1 { tx + col } else { x + run_w[k][n] };
                        let mut v = El::new(Ax::Edit, s, &aid, [x, y, x1, y + lh(12.0)]);
                        v.offscreen = off;
                        ax.add(b, v);
                        x = x1;
                    }
                }
            }
            if !sb_shown || r.bottom <= BTN_Y() || r.top >= h {
                continue;
            }
            let chosen = i == self.selected || key_entry == Some(i);
            if pal.mode == Mode::HighContrast && (chosen || self.hover == Some(i)) {
                // The entry's background is a DTB of Explorer::ListView part 1 (hover state 2,
                // selection state 3: a 1 px WindowText frame around Highlight in High Contrast
                // Black), drawn inside the focus border (observed: 2 px of white around a
                // focused selected entry). A key-focused entry that isn't selected has the
                // hover look here (observed), not the selection colour.
                let lc = *self.hc_list.get_or_insert_with(hc_list_colors);
                let (frame, fill) = lc[(i == self.selected) as usize];
                let k = if bordered == Some(i) { px1() } else { 0.0 };
                let px = px1();
                let (l, t, rr, b) = (r.left + k, r.top + k, r.right.min(sb_view_r) - k, r.bottom - k);
                fills.push((rect(l, t, rr, b), frame));
                fills.push((rect(l + px, t + px, rr - px, b - px), fill));
            } else if chosen || self.hover == Some(i) {
                fills.push((rect(r.left, r.top, r.right.min(sb_view_r), r.bottom), sel_fill));
            }
            // High contrast: the selected entry's text is HighlightText (observed), a hovered one
            // keeps WindowText.
            let (primary, secondary) = if pal.mode == Mode::HighContrast && i == self.selected { (pal.selected_text, pal.selected_text) } else { (primary, secondary) };
            if bordered == Some(i) {
                // SetBorderUponNavigatingIntoElement: 1 px of palette colour 0x15.
                let q = px1();
                for b in [rect(r.left, r.top, r.right, r.top + q), rect(r.left, r.bottom - q, r.right, r.bottom), rect(r.left, r.top, r.left + q, r.bottom), rect(r.right - q, r.top, r.right, r.bottom)] {
                    fills.push((b, pal.focus));
                }
            }
            let r = &rect(r.left + bx, r.top + by, r.right, r.bottom);
            if dots[i] {
                // The entry's dot (`DotIconStyle`: 16 x 16, 5 px down in the button's padding).
                let inactive = e.kind == Kind::Network && self.data.as_ref().and_then(|d| d.snap.network.adapters.get(e.slot)).is_some_and(|a| !a.connected);
                if let Some(b) = self.dot(gfx, dot_id(e.kind, inactive, pal.mode)) {
                    let x = ((r.left + rp(10.0)) * scale).round() / scale;
                    let y = ((r.top + rp(5.0) + rp(5.0)) * scale).round() / scale;
                    sb_images.push((rect(x, y, x + rp(16.0), y + rp(16.0)), b));
                }
            } else {
                let ch = chart_h(e);
                jobs.push(ChartJob {
                    key: format!("sb{i}"),
                    r: rect(r.left + rp(10.0), r.top + rp(5.0) + rp(5.0), r.left + rp(10.0) + rp(60.0), r.top + rp(5.0) + rp(5.0) + ch),
                    kind: e.kind,
                    sidebar: true,
                    data: e.series,
                    second: e.second.map(|s| (s, false)),
                    max: e.max,
                    reference: e.reference.clone(),
                });
            }
            let tx = r.left + text_x(dots[i]);
            // The value lines are drawn 1 px right of their elements (measured).
            texts.push(Text::new(&e.name, 16.0, tx, r.top + rp(5.0), sb_view_r, primary));
            let mut y = r.top + rp(5.0) + lh(16.0);
            for (k, line) in e.lines.iter().enumerate() {
                let mut x = tx + 1.0;
                for (s, pad) in line {
                    x += pad;
                    let mut t = Text::new(s, 12.0, x, y, sb_view_r, secondary);
                    if let (Some(nw), 0, true) = (name_w(e), k, e.adapter_line) {
                        // A sized adapter name ends in an ellipsis at its element's edge.
                        t.r = tx + nw;
                        t.trim = true;
                    }
                    x += self.measure(gfx, s, 12.0);
                    texts.push(t);
                }
                y += lh(12.0);
            }
        }
        self.entries = entries;

        let sidebar_items = (texts.len(), jobs.len(), fills.len());
        let tables = (tb_shown && ax.on).then(|| ax.add(0, El::new(Ax::Page, mui(34224), "performancetab_tables", [tb_x, 0.0, w, h_full])));
        let ax_tables = ax.els.len();

        // Selected resource.
        let left = tb_x + PAD_L() - self.tb_scroll;
        let mut right = if self.tb_over.is_some() { left + MIN_CONTENT_W() - PAD_R() } else { (w - PAD_R()).max(left + 100.0) };
        let h = tb_h;
        self.tb_vover = None;
        if let (true, Some(e), Some(d)) = (tb_shown, self.entries.get(self.selected).cloned(), self.data.clone()) {
            let Details { title, name, dynamic, columns, statics, signal } = self.details(&e, &d);
            // The view's summary view hides dataInfo: the charts reach down to the page's
            // padding.
            let (dynamic, statics, signal) = if snap.is_some() { (Vec::new(), Vec::new(), None) } else { (dynamic, statics, signal) };
            // Info blocks: as tall as the taller of the two.
            // The signal strength row is the icon element's 19 px.
            // The signal icon's row: the 16 rp icon and 3 rp (19 px at 100 %, 29 at 150 %), at
            // least a text row.
            let signal_h = rp(16.0) + rp(3.0);
            let stat_h = statics.len() as f32 * STAT_ROW() + if signal.is_some() { STAT_ROW().max(signal_h) } else { 0.0 };
            let rows = if columns { dynamic.iter().map(Vec::len).max().unwrap_or(0) } else { dynamic.len() };
            let dyn_h = rows as f32 * DYN_ROW() - DYN_PAIR_GAP();
            let dyn_h = {
                let m = self.dyn_min_h.entry(e.kind).or_insert(0.0);
                *m = m.max(dyn_h);
                *m
            };
            let info_h = if snap.is_some() { 0.0 } else { ceil_px(dyn_h.max(stat_h)) };
            // A view whose charts have a minimum height and don't fit: the page keeps the
            // content's height and scrolls, its bar taking the right 17 px.
            let min_chart = self.min_chart_height(&e, &d);
            let content_h = CHART_Y() + min_chart + INFO_GAP() + info_h + PAD_B();
            let lay_h = if min_chart > 0.0 && content_h > h {
                self.tb_vover = Some((h, content_h));
                right -= bar;
                content_h
            } else {
                h
            };
            self.tb_vscroll = self.tb_vscroll.clamp(0.0, (lay_h - h).max(0.0));
            texts.push(Text::new(&title, TITLE_FONT(), left, TITLE_Y(), right, primary));
            let title_w = self.measure(gfx, &title, TITLE_FONT());
            texts.push(Text::right(&name, 16.0, left + title_w + rp(15.0), TITLE_Y() + TITLE_H() - rp(3.0) - lh(16.0), right, primary));
            // The title element is as wide as the title's 28 px text (measured against GDI's
            // extents); the resource name fills the rest of the row, 15 px after it. The GPU
            // view's title has the hardware type's title as description.
            let tp = tables.unwrap_or(0);
            let tw = ceil_px(title_w);
            // `AtmGpuView::ResetStaticContent` sets the shared title element's description to the
            // hardware type's title and no other view clears it (observed: "GPU" on the CPU view
            // after a GPU view was shown).
            if e.kind == Kind::Gpu {
                self.title_desc = title.clone();
            }
            let help = self.title_desc.clone();
            ax.add(tp, El::new(Ax::Text, &title, "resourceTitle", [left, TITLE_Y(), left + tw, TITLE_Y() + TITLE_H()]).help(&help));
            ax.add(tp, El::new(Ax::Text, &name, "resourceName", [left + tw + rp(15.0), TITLE_Y(), right, TITLE_Y() + TITLE_H()]));
            let cc = self.chart_colors(e.kind, false, pal);
            let legend = |dashed: bool| legend_color(pal.mode, e.kind, Rgba::from_colorref(if dashed { cc.line2 } else { cc.line }));
            let info_top = floor_px(lay_h - PAD_B() - info_h);
            let chart_bottom = info_top - INFO_GAP();
            self.chart_info = rect(left, CHART_Y(), right, chart_bottom);
            self.chart_bottom = chart_bottom;
            let ci = ax.add(tp, El::new(Ax::Group, mui(34494), "chartInfo", [left, CHART_Y(), right, chart_bottom]));
            if self.kfocus == Some(KFocus::Chart) {
                focus_el = Some(ci);
            }
            let inner = left + rp(2.0);
            let mut dyn_right = inner;
            // dynamicInfo and staticInfo, as tall as the taller of the two (hidden in the view's
            // summary view); their widths are known after the rows.
            let dyn_el = (snap.is_none() && ax.on).then(|| ax.add(tp, El::new(Ax::Pane, mui(34492), "dynamicInfo", [inner, info_top, inner, info_top + info_h])));
            let mut y = info_top;
            // The GPU view's values stand in columns, each as wide as its widest label or value.
            let mut col_x = inner;
            for col in dynamic.iter().filter(|_| columns) {
                let cw = ceil_px(col.iter().map(|(l, v, _)| self.measure(gfx, l, 12.0).max(self.measure(gfx, v, VALUE_FONT()))).fold(0.0, f32::max));
                for (k, (label, value, _)) in col.iter().enumerate() {
                    let ty = info_top + k as f32 * DYN_ROW();
                    texts.push(Text::new(label, 12.0, col_x, ty, col_x + cw + 1.0, secondary));
                    texts.push(Text::new(value, VALUE_FONT(), col_x, ty + DYN_LABEL_H(), col_x + cw + 1.0, primary));
                    if let Some(p) = dyn_el {
                        let (la, va, _, help) = dyn_ids(e.kind, label);
                        ax.add(p, El::new(Ax::Text, label, la, [col_x, ty, col_x + cw, ty + DYN_LABEL_H()]).help(if help { label.as_str() } else { "" }));
                        ax.add(p, El::new(Ax::Edit, value, va, [col_x, ty + DYN_LABEL_H(), col_x + cw, ty + DYN_LABEL_H() + DYN_VALUE_H()]));
                    }
                }
                col_x += cw + DYN_GAP();
                dyn_right = dyn_right.max(col_x - DYN_GAP());
            }
            for row in dynamic.iter().filter(|_| !columns) {
                let mut x = inner;
                for (label, value, dashed) in row {
                    let (la, va, lg, _) = dyn_ids(e.kind, label);
                    if let (Some(p), Some(_)) = (dyn_el, dashed) {
                        let mut l = El::new(Ax::Legend, "", lg, [x, y, x + rp(2.0), y + DYN_LABEL_H() + DYN_VALUE_H()]);
                        l.content = false;
                        ax.add(p, l);
                    }
                    // The legend bar: 2 px wide, from 3 px under the label's top to the end of
                    // the value (40 px), solid or in 3 px dashes; the text starts 8 px further.
                    if let Some(dashed) = dashed {
                        if *dashed {
                            for k in 0..7 {
                                let t = y + rp(3.0) + rp(6.0) * k as f32;
                                fills.push((rect(x, t, x + rp(2.0), t + rp(3.0)), legend(true)));
                            }
                        } else {
                            fills.push((rect(x, y + rp(3.0), x + rp(2.0), y + rp(43.0)), legend(false)));
                        }
                        x += rp(8.0);
                    }
                    let cw = ceil_px(self.measure(gfx, label, 12.0).max(self.measure(gfx, value, VALUE_FONT())));
                    texts.push(Text::new(label, 12.0, x, y, x + cw + 1.0, secondary));
                    texts.push(Text::new(value, VALUE_FONT(), x, y + DYN_LABEL_H(), x + cw + 1.0, primary));
                    if let Some(p) = dyn_el {
                        ax.add(p, El::new(Ax::Text, label, la, [x, y, x + cw, y + DYN_LABEL_H()]));
                        ax.add(p, El::new(Ax::Edit, value, va, [x, y + DYN_LABEL_H(), x + cw, y + DYN_LABEL_H() + DYN_VALUE_H()]));
                    }
                    x += cw + DYN_GAP();
                    dyn_right = dyn_right.max(x - DYN_GAP());
                }
                y += DYN_ROW();
            }
            // The dynamic block keeps the widest extent its view has had.
            let min = self.dyn_min.entry(e.kind).or_insert(0.0);
            *min = min.max(dyn_right - inner);
            let dyn_right = inner + *min;
            // Static labels and values are drawn 2 px into elements 4 px wider than their text.
            let signal_label = mui(34564);
            let label_w = statics.iter().map(|(l, _)| l.as_str()).chain(signal.map(|_| signal_label)).map(|l| ceil_px(self.measure(gfx, l, 12.0))).fold(0.0, f32::max) + rp(4.0);
            if let Some(p) = dyn_el {
                ax.els[p].rect[2] = dyn_right;
            }
            let stat_el = (snap.is_none() && ax.on).then(|| ax.add(tp, El::new(Ax::Pane, mui(34493), "staticInfo", [dyn_right, info_top, right, info_top + info_h])));
            let sx = dyn_right + rp(10.0);
            let vx = sx + label_w + rp(10.0);
            for (k, (l, v)) in statics.iter().enumerate() {
                let y = info_top + k as f32 * STAT_ROW();
                if let Some(p) = stat_el {
                    let (la, va) = static_ids(l);
                    let lw = ceil_px(self.measure(gfx, l, 12.0)) + rp(4.0);
                    ax.add(p, El::new(Ax::Text, l, la, [sx, y, sx + lw, y + STAT_ROW()]));
                    let vw = (ceil_px(self.measure(gfx, v, 12.0)) + rp(4.0)).min((right - vx).max(0.0));
                    ax.add(p, El::new(Ax::Edit, v, va, [vx, y, vx + vw, y + STAT_ROW()]).help(&self.static_help(e.kind, l)));
                }
                // The labels end in an ellipsis the same way (observed: "Hardware reserved ...").
                let mut t = Text::new(l, 12.0, sx + rp(2.0), y, right - rp(2.0), secondary);
                t.trim = true;
                texts.push(t);
                // A value too long for the page ends in an ellipsis inside its element, which
                // is capped at the page's edge and draws its text 2 px in from each side
                // (measured: "3.50 GHz" whole at 700 px, where the text ends 2-3 px before the
                // edge; the narrow GPU view's values end in "..." up to 4 px inside it).
                let mut t = Text::new(v, 12.0, vx + rp(2.0), y, right - rp(2.0), primary);
                t.trim = true;
                texts.push(t);
            }
            // "Signal strength:" and its icon, at the value element's top left.
            if let Some(bars) = signal {
                let y = info_top + statics.len() as f32 * STAT_ROW();
                if let Some(p) = stat_el {
                    let lw = ceil_px(self.measure(gfx, signal_label, 12.0)) + rp(4.0);
                    ax.add(p, El::new(Ax::Text, signal_label, "signal_Label", [sx, y, sx + lw, y + STAT_ROW()]));
                    ax.add(p, El::new(Ax::Edit, "", "signal", [vx, y, vx + rp(16.0), y + rp(16.0) + rp(3.0)]));
                }
                texts.push(Text::new(signal_label, 12.0, sx + rp(2.0), y, right, secondary));
                let key = (bars, dpi, pal.background.d2d().r.to_bits() ^ pal.background.d2d().g.to_bits().rotate_left(8) ^ pal.background.d2d().b.to_bits().rotate_left(16));
                if !self.icons.contains_key(&key) {
                    if let Some((b, _)) = signal_icon(gfx, bars, dpi, pal.background) {
                        self.icons.insert(key, b);
                    }
                }
                if let Some(b) = self.icons.get(&key) {
                    let px = unsafe { b.GetPixelSize() };
                    let x = (vx * scale).round() / scale;
                    let yy = (y * scale).round() / scale;
                    images.push((rect(x, yy, x + px.width as f32 / scale, yy + px.height as f32 / scale), b.clone()));
                }
            }
            self.gpu_selectors.clear();
            // chartInfo with the focus border: 1 px of palette colour 0x15 inside its edges, its
            // content laid out 1 px in on every side (measured).
            let ci_border = self.kborder && self.kfocus == Some(KFocus::Chart);
            let i = if ci_border { px1() } else { 0.0 };
            if ci_border {
                let q = px1();
                for b in [rect(left, CHART_Y(), right, CHART_Y() + q), rect(left, chart_bottom - q, right, chart_bottom), rect(left, CHART_Y(), left + q, chart_bottom), rect(right - q, CHART_Y(), right, chart_bottom)] {
                    fills.push((b, pal.focus));
                }
            }
            self.ci_top = CHART_Y() + i;
            self.ax = std::mem::take(&mut ax);
            self.ax_ci = ci;
            self.layout_charts(gfx, &e, &d, left + i, right - i, chart_bottom - i, pal, secondary, &mut texts, &mut jobs, &mut fills, &mut images);
            ax = std::mem::take(&mut self.ax);
            if let Some(KFocus::Selector(j)) = self.kfocus {
                focus_el = ax.els.iter().enumerate().filter(|(_, x)| x.aid.starts_with("sel_eng_")).nth(j).map(|(k, _)| k);
            }
        }

        // The tables page scrolled down.
        let dy = self.tb_vscroll;
        if dy != 0.0 && self.tb_vover.is_some() {
            let up = |r: &mut D2D_RECT_F| {
                r.top -= dy;
                r.bottom -= dy;
            };
            texts[sidebar_items.0..].iter_mut().for_each(|t| t.y -= dy);
            jobs[sidebar_items.1..].iter_mut().for_each(|j| up(&mut j.r));
            fills[sidebar_items.2..].iter_mut().for_each(|f| up(&mut f.0));
            images.iter_mut().for_each(|i| up(&mut i.0));
            self.gpu_selectors.iter_mut().for_each(|s| up(&mut s.0));
            self.tips.iter_mut().for_each(|s| up(&mut s.0));
            self.over_fills.iter_mut().for_each(|s| up(&mut s.0));
            up(&mut self.chart_info);
            for el in ax.els.iter_mut().skip(ax_tables) {
                el.rect[1] -= dy;
                el.rect[3] -= dy;
            }
        }
        // Elements outside the tables viewer are offscreen.
        for el in ax.els.iter_mut().skip(ax_tables) {
            if el.rect[3] <= 0.0 || el.rect[1] >= h || el.rect[2] <= tb_x + PAD_L() || el.rect[0] >= w {
                el.offscreen = true;
            }
        }
        self.publish_access(ax, focus_el);

        // Charts: drawn with GDI/GDI+ at device pixels while the frame is drawn, each copied into
        // a bitmap shared by every chart of its size (Direct2D flushes before a bitmap that a
        // pending DrawBitmap uses is overwritten).
        let mut charts: Vec<(D2D_RECT_F, i32, i32, ChartColors, Option<Grid>, usize)> = Vec::new();
        for (k, j) in jobs.iter().enumerate() {
            let pw = ((j.r.right - j.r.left) * scale).round() as i32;
            let ph = ((j.r.bottom - j.r.top) * scale).round() as i32;
            let colors = self.chart_colors(j.kind, j.sidebar, pal);
            let grid = if j.sidebar {
                None
            } else {
                let interval = chartv::grid_interval(pw - 1, dpi);
                let g = self.grids.entry(j.key.clone()).or_insert((0, interval));
                if g.1 != interval {
                    *g = (0, interval);
                }
                // A chart whose animation was turned off right after it was made keeps its
                // first grid position.
                Some(Grid { counter: if self.static_grids.contains(&j.key) { 0 } else { g.0 % interval } })
            };
            charts.push((rect(j.r.left, j.r.top, j.r.left + pw as f32 / scale, j.r.top + ph as f32 / scale), pw, ph, colors, grid, k));
        }
        let mut canvas = self.canvas.take().unwrap_or_else(Canvas::new);
        let mut bitmaps = std::mem::take(&mut self.bitmaps);

        for t in texts.iter_mut().filter(|t| t.trim) {
            t.s = self.end_ellipsis(gfx, &t.s, t.size, t.r - t.x);
        }
        let mut formats: HashMap<(u32, bool), IDWriteTextFormat> = HashMap::new();
        for t in &texts {
            let k = (t.size.to_bits(), t.right_aligned);
            if !formats.contains_key(&k) {
                let f = self.format(gfx, t.size, if t.right_aligned { DWRITE_TEXT_ALIGNMENT_TRAILING } else { DWRITE_TEXT_ALIGNMENT_LEADING });
                formats.insert(k, f);
            }
        }
        let mut buf = std::mem::take(&mut self.text);
        let over_fills = std::mem::take(&mut self.over_fills);
        let r = self.surface.draw(gfx, |dc, _w, _h| unsafe {
            dc.Clear(Some(&pal.background.d2d()));
            let brush = dc.CreateSolidColorBrush(&pal.text.d2d(), None)?;
            // The sidebar draws inside its viewer (7 px down, to the bar), the tables page
            // inside its own (17 px in, above its bar).
            let clips = [rect(SB_X(), BTN_Y(), sb_view_r - if sb_bar { bar } else { 0.0 }, h_full), rect(tb_x + PAD_L(), 0.0, w, h)];
            let group = |k: usize, split: usize| (k >= split) as usize;
            for (k, (r, c)) in fills.iter().enumerate() {
                dc.PushAxisAlignedClip(&clips[group(k, sidebar_items.2)], D2D1_ANTIALIAS_MODE_ALIASED);
                brush.SetColor(&c.d2d());
                dc.FillRectangle(r, &brush);
                dc.PopAxisAlignedClip();
            }
            for (r, pw, ph, colors, grid, k) in &charts {
                let j = &jobs[*k];
                dc.PushAxisAlignedClip(&clips[group(*k, sidebar_items.1)], D2D1_ANTIALIAS_MODE_ALIASED);
                let chart = Chart {
                    w: *pw,
                    h: *ph,
                    colors: *colors,
                    grid: *grid,
                    data: &j.data,
                    secondary: j.second.as_ref().map(|(d, filled)| Secondary { data: d, dotted: j.sidebar, filled: *filled }),
                    max: j.max,
                    dpi,
                    reference: j.reference.as_ref().map(|(pos, text)| Reference { pos: *pos, text }),
                };
                let Some(px) = canvas.draw(&chart) else { continue };
                let bmp = match bitmaps.get(&(*pw, *ph)) {
                    Some(b) => {
                        let _ = b.CopyFromMemory(None, px.as_ptr() as *const _, (*pw * 4) as u32);
                        b.clone()
                    }
                    None => {
                        let Some(b) = gfx.bitmap_from_pbgra(*pw as u32, *ph as u32, px) else { continue };
                        bitmaps.insert((*pw, *ph), b.clone());
                        b
                    }
                };
                dc.DrawBitmap(&bmp, Some(r), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
                dc.PopAxisAlignedClip();
            }
            for (k, list) in [&sb_images, &images].into_iter().enumerate() {
                for (r, b) in list {
                    dc.PushAxisAlignedClip(&clips[k], D2D1_ANTIALIAS_MODE_ALIASED);
                    dc.DrawBitmap(b, Some(r), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);
                    dc.PopAxisAlignedClip();
                }
            }
            for (r, c) in &over_fills {
                dc.PushAxisAlignedClip(&clips[1], D2D1_ANTIALIAS_MODE_ALIASED);
                brush.SetColor(&c.d2d());
                dc.FillRectangle(r, &brush);
                dc.PopAxisAlignedClip();
            }
            for (k, t) in texts.iter().enumerate() {
                dc.PushAxisAlignedClip(&clips[group(k, sidebar_items.0)], D2D1_ANTIALIAS_MODE_ALIASED);
                brush.SetColor(&t.color.d2d());
                utf16(&t.s, &mut buf);
                let f = &formats[&(t.size.to_bits(), t.right_aligned)];
                dc.DrawText(&buf, f, &rect(t.x, t.y + TEXT_DY, t.r, t.y + TEXT_DY + t.size * 2.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_GDI_CLASSIC);
                dc.PopAxisAlignedClip();
            }
            Ok(())
        });
        self.text = buf;
        self.canvas = Some(canvas);
        self.bitmaps = bitmaps;
        self.update_bars(w, h_full);
        r.map(|_| ())
    }

    /// A dot icon of the hidden-graphs sidebar, decoded once.
    fn dot(&mut self, gfx: &Gfx, id: u32) -> Option<ID2D1Bitmap1> {
        self.dots.entry(id).or_insert_with(|| png_resource(id).and_then(|png| decode_png(&png)).and_then(|(w, h, px)| gfx.bitmap_from_pbgra(w, h, &px))).clone()
    }

    /// `AtmDashboard::OnCopy` and the views' `OnCopy`: the selected view's report as
    /// `AtmBaseView::FormatTitle` and `FormatTable` build it in a 1024-character buffer, with
    /// `AtmBaseView::OnCopy`'s closing "\r\n". None when that no longer fits (the original then
    /// copies nothing).
    pub fn copy_report(&self) -> Option<Vec<u16>> {
        let e = self.entries.get(self.selected)?;
        let d = self.data.as_ref()?;
        let s = &d.snap;
        let mut r = Report::default();
        let row = |r: &mut Report, id: u32, v: &str| r.row(mui(id), v, false);
        match e.kind {
            Kind::Cpu => {
                // The static rows shown (`s_Static` in UIFILE order), then the dynamic table at
                // 0x14041b318 in its order.
                let c = &s.cpu;
                let st = self.cpu.clone().unwrap_or_default();
                r.title(mui(33873), Some(&st.name));
                for (l, v) in cpu_statics(&st) {
                    r.row(&l, &v, false);
                }
                let dynamic = [
                    (34270, pct(c.utilization)),
                    (34271, format!("{:.2} GHz", c.speed_ghz)),
                    (34272, duration(c.uptime_100ns)),
                    (34273, c.process_count.to_string()),
                    (34274, c.thread_count.to_string()),
                    (34275, c.handle_count.to_string()),
                ];
                for (k, (id, v)) in dynamic.iter().enumerate() {
                    r.row(mui(*id), v, k == 0);
                }
            }
            Kind::Memory => {
                // The shown static rows, then the dynamic table at 0x14041a608.
                let m = &s.memory;
                let det = self.details(e, d);
                r.title(mui(33876), Some(&det.name));
                for (l, v) in &det.statics {
                    r.row(l, v, false);
                }
                let in_use = if m.compression_enabled { format!("{} ({})", bytes_text(m.in_use), bytes_text(m.compressed_in_use)) } else { bytes_text(m.in_use) };
                let dynamic = [
                    (34352, bytes_text(m.available)),
                    (34353, bytes_text(m.cached)),
                    (34354, pair_text(m.committed, m.commit_limit)),
                    (34356, bytes_text(m.paged_pool)),
                    (34358, bytes_text(m.nonpaged_pool)),
                    (34399, in_use),
                ];
                for (k, (id, v)) in dynamic.iter().enumerate() {
                    r.row(mui(*id), v, k == 0);
                }
            }
            Kind::Disk => {
                // Capacity (when known), Formatted, System disk, Page file, the type without
                // its bus (`_GetDiskTypeResourceId`), then the dynamic table at 0x14041bdf8.
                let disk = s.disks.get(e.slot).cloned().unwrap_or_default();
                let st = self.disks.iter().find(|x| x.index == disk.index).cloned().unwrap_or_default();
                r.title(&e.name, Some(&st.name));
                if st.capacity > 0 {
                    row(&mut r, 34453, &size_text(&self.nf, st.capacity));
                }
                row(&mut r, 34454, &size_text(&self.nf, st.formatted));
                row(&mut r, 34455, mui(if st.system { 32280 } else { 32281 }));
                row(&mut r, 34456, mui(if st.page_file { 32280 } else { 32281 }));
                row(&mut r, 34451, &disk_kind_text(&st));
                let dynamic = [
                    (34457, speed_text(&self.nf, disk.read_bps)),
                    (34458, speed_text(&self.nf, disk.write_bps)),
                    (34461, pct(disk.active_time)),
                    (34459, ms_text(&self.nf, disk.avg_response_ms)),
                ];
                for (k, (id, v)) in dynamic.iter().enumerate() {
                    r.row(mui(*id), v, k == 0);
                }
            }
            Kind::Network => {
                // The adapter's own fields (no "-" for a missing address, no signal strength),
                // then Receive and Send with no blank line before them.
                let a = s.network.adapters.get(e.slot).cloned().unwrap_or_default();
                let text = |t: &NetText| match t {
                    NetText::Id(id) => mui(*id).to_string(),
                    NetText::Str(s) => s.clone(),
                };
                r.title(&e.name, Some(&a.description));
                if !a.alias.is_empty() {
                    row(&mut r, 34549, &a.alias);
                }
                if let Some(ssid) = a.ssid.as_ref().filter(|_| a.flags & KIND_WIFI == KIND_WIFI) {
                    row(&mut r, 34558, ssid);
                }
                if !a.dns_name.is_empty() {
                    let label = if a.flags & 8 != 0 { 34557 } else if a.flags & FLAG_DOMAIN != 0 { 34555 } else { 34554 };
                    row(&mut r, label, &text(&a.dns_name));
                }
                if let Some(t) = &a.conn_type {
                    row(&mut r, 34551, &text(t));
                }
                if !a.ipv4.is_empty() {
                    row(&mut r, 34552, &a.ipv4);
                }
                if !a.ipv6.is_empty() {
                    row(&mut r, 34553, &a.ipv6);
                }
                row(&mut r, 34561, &net_speed_text(&self.nf, a.receive_bps));
                row(&mut r, 34562, &net_speed_text(&self.nf, a.send_bps));
            }
            Kind::Gpu => {
                // The four static strings whether shown or not, then `s_Dynamic`: utilization,
                // dedicated, shared and total memory.
                let a = s.gpu.adapters.get(e.slot)?;
                let hw = HwStrings::of(a.hw_type);
                let [util, ded, shr, total] = gpu_values(&self.nf, a, d.history.gpu.iter().find(|x| x.key == a.key()));
                r.title(&e.name, Some(&a.name));
                row(&mut r, 41001, &a.driver_version);
                row(&mut r, 41002, &a.driver_date);
                row(&mut r, 41003, &a.dx_version);
                row(&mut r, 41032, &a.location);
                // The original's `s_Dynamic` is shared by all adapters, and a value an adapter
                // doesn't show is never written: an adapter without dedicated memory reported the
                // last adapter's (a bug, "Known bugs in the original"). Here it stays empty, as
                // when that adapter is the first one shown.
                for (k, (id, v)) in [(41004, util), (hw.dedicated, ded), (hw.shared, shr), (hw.total, total)].iter().enumerate() {
                    r.row(mui(*id), v, k == 0);
                }
            }
        }
        r.finish()
    }

    /// Text width with GDI-compatible (hinted, whole-pixel) advances, as DirectUI measures it.
    /// Remembered per text, size and scale: most of a frame's texts are the last frame's.
    fn measure(&mut self, gfx: &Gfx, s: &str, size: f32) -> f32 {
        let scale = self.surface.scale.max(1.0);
        let key = (s.to_string(), size.to_bits(), scale.to_bits());
        if let Some(w) = self.widths.get(&key) {
            return *w;
        }
        let _ = gfx;
        // DirectUI measures with GDI (GetTextExtentPoint32 of Segoe UI at the device size);
        // DirectWrite's GDI-classic widths agree at 100 % but come out 1 px short for some
        // strings at 150 % ("Paged pool" 91 px against GDI's 92).
        let px = (size * scale).round() as i32;
        let w = gdi_text_width(s, px) as f32 / scale;
        if self.widths.len() > 256 {
            self.widths.clear();
        }
        self.widths.insert(key, w);
        w
    }

    /// Title, resource name, dynamic rows (label, value), static rows of the view, and the
    /// signal strength icon's bars.
    fn details(&self, e: &Entry, d: &UiData) -> Details {
        let rows = |title: String, name: String, dynamic: Vec<Vec<Dyn>>, statics: Vec<(String, String)>, signal: Option<u8>| Details { title, name, dynamic, columns: false, statics, signal };
        let s = &d.snap;
        match e.kind {
            Kind::Cpu => {
                let c = &s.cpu;
                let st = self.cpu.clone().unwrap_or_default();
                let dynamic = vec![
                    vec![dy(mui(34270), pct(c.utilization)), dy(mui(34271), format!("{:.2} GHz", c.speed_ghz))],
                    vec![dy(mui(34273), c.process_count.to_string()), dy(mui(34274), c.thread_count.to_string()), dy(mui(34275), c.handle_count.to_string())],
                    vec![dy(mui(34272), duration(c.uptime_100ns))],
                ];
                let statics = cpu_statics(&st);
                rows(mui(33845).into(), st.name, dynamic, statics, None)
            }
            Kind::Memory => {
                let m = &s.memory;
                let in_use = if m.compression_enabled { format!("{} ({})", bytes_text(m.in_use), bytes_text(m.compressed_in_use)) } else { bytes_text(m.in_use) };
                let dynamic = vec![
                    vec![dy(mui(34399), in_use), dy(mui(34352), bytes_text(m.available))],
                    vec![dy(mui(34354), pair_text(m.committed, m.commit_limit)), dy(mui(34353), bytes_text(m.cached))],
                    vec![dy(mui(34356), bytes_text(m.paged_pool)), dy(mui(34358), bytes_text(m.nonpaged_pool))],
                ];
                let statics = vec![
                    (mui(34349).to_string(), fmt(mui(48192), &[&m.ram_speed.to_string()]).replace("%u", &m.ram_speed.to_string())),
                    (mui(34350).to_string(), format!("{} of {}", m.slots_used, m.total_slots)),
                    (mui(34380).to_string(), form_factor_name(m.form_factor).to_string()),
                    (mui(34381).to_string(), bytes_text(m.hardware_reserved)),
                ];
                rows(mui(33855).into(), format!("{} {}", bytes_text(m.installed.max(m.total)), memory_type_name(m.memory_type)), dynamic, statics, None)
            }
            Kind::Disk => {
                // AtmDiskView::Update (dynamic) and ResetStaticContent (static).
                let disk = s.disks.get(e.slot).cloned().unwrap_or_default();
                let st = self.disks.iter().find(|x| x.index == disk.index).cloned().unwrap_or_default();
                let dynamic = vec![
                    vec![dy(mui(34461), pct(disk.active_time)), dy(mui(34459), ms_text(&self.nf, disk.avg_response_ms))],
                    vec![(mui(34457).to_string(), speed_text(&self.nf, disk.read_bps), Some(false)), (mui(34458).to_string(), speed_text(&self.nf, disk.write_bps), Some(true))],
                ];
                let mut statics = Vec::new();
                if st.capacity > 0 {
                    statics.push((mui(34453).to_string(), size_text(&self.nf, st.capacity)));
                }
                statics.push((mui(34454).to_string(), size_text(&self.nf, st.formatted)));
                statics.push((mui(34455).to_string(), mui(if st.system { 32280 } else { 32281 }).to_string()));
                statics.push((mui(34456).to_string(), mui(if st.page_file { 32280 } else { 32281 }).to_string()));
                statics.push((mui(34451).to_string(), disk_type_text(&st)));
                rows(e.name.clone(), st.name.clone(), dynamic, statics, None)
            }
            Kind::Network => {
                // AtmNetworkView::Update (dynamic), Reset (title and resource name) and
                // ShowAdapterDetails (static): rows without a value are left out; the IP
                // addresses show "-" when unknown.
                let a = s.network.adapters.get(e.slot).cloned().unwrap_or_default();
                let dynamic = vec![vec![(mui(34562).to_string(), net_speed_text(&self.nf, a.send_bps), Some(true))], vec![(mui(34561).to_string(), net_speed_text(&self.nf, a.receive_bps), Some(false))]];
                let text = |t: &NetText| match t {
                    NetText::Id(id) => mui(*id).to_string(),
                    NetText::Str(s) => s.clone(),
                };
                let mut statics = Vec::new();
                if !a.alias.is_empty() {
                    statics.push((mui(34549).to_string(), a.alias.clone()));
                }
                if let Some(ssid) = a.ssid.as_ref().filter(|_| a.flags & KIND_WIFI == KIND_WIFI) {
                    statics.push((mui(34558).to_string(), ssid.clone()));
                }
                if !a.dns_name.is_empty() {
                    let label = if a.flags & 8 != 0 { 34557 } else if a.flags & FLAG_DOMAIN != 0 { 34555 } else { 34554 };
                    statics.push((mui(label).to_string(), text(&a.dns_name)));
                }
                if let Some(t) = &a.conn_type {
                    statics.push((mui(34551).to_string(), text(t)));
                }
                let or_dash = |v: &str| if v.is_empty() { "-".to_string() } else { v.to_string() };
                statics.push((mui(34552).to_string(), or_dash(&a.ipv4)));
                statics.push((mui(34553).to_string(), or_dash(&a.ipv6)));
                rows(e.name.clone(), a.description.clone(), dynamic, statics, a.signal_bars)
            }
            Kind::Gpu => match s.gpu.adapters.get(e.slot) {
                Some(a) => gpu_details(&self.nf, a, d.history.gpu.iter().find(|x| x.key == a.key())),
                None => rows(mui(33877).into(), String::new(), Vec::new(), Vec::new(), None),
            },
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn layout_charts(
        &mut self,
        gfx: &Gfx,
        e: &Entry,
        d: &UiData,
        left: f32,
        right: f32,
        bottom: f32,
        pal: &Palette,
        secondary: Rgba,
        texts: &mut Vec<Text>,
        jobs: &mut Vec<ChartJob>,
        fills: &mut Vec<(D2D_RECT_F, Rgba)>,
        images: &mut Vec<(D2D_RECT_F, ID2D1Bitmap1)>,
    ) {
        let (rate_label, over_title) = match self.rate {
            RefreshRate::High => (mui(33840), mui(34277)),
            RefreshRate::Low => (mui(33838), mui(34276)),
            RefreshRate::Paused => (mui(33837), mui(34282)),
            RefreshRate::Normal => (mui(33839), mui(34279)),
        };
        let h = &d.history;
        // The chart hosts (overallCpuHost, logicalCpuHost, the memory chart) start 2 px in.
        let left = left + rp(2.0);
        match e.kind {
            Kind::Cpu if self.cpu_mode == CpuMode::HeatMap && !d.snap.cpu.per_cpu.is_empty() => {
                self.layout_heat_map(d, left, right, bottom, pal, texts, fills);
            }
            Kind::Cpu if matches!(self.cpu_mode, CpuMode::Logical | CpuMode::Numa) && !(if self.cpu_mode == CpuMode::Numa { &h.per_node } else { &h.per_cpu }).is_empty() => {
                // logicalCpuHost and numaCpuHost: 2 px in (cpu_theader rect(2rp,0,2rp,1rp));
                // cells 4 px apart in a GridLayout of GetDimension (per processor, or per NUMA
                // node); a 13 px empty label row (cpuBottom) 2 px under the grid.
                let numa = self.cpu_mode == CpuMode::Numa;
                let (series, kernels, list) = if numa { (&h.per_node, &h.per_node_kernel, &d.snap.cpu.per_node) } else { (&h.per_cpu, &h.per_cpu_kernel, &d.snap.cpu.per_cpu) };
                let (l, r) = (left + rp(2.0), right - rp(2.0));
                texts.push(Text::new(over_title, fsize(11.0), l, self.ci_top, r, secondary));
                texts.push(Text::right(mui(33836), fsize(11.0), l, self.ci_top, r, secondary));
                let host = self.ax.add(self.ax_ci, El::new(Ax::Pane, mui(if numa { 34483 } else { 34482 }), if numa { "numaCpuHost" } else { "logicalCpuHost" }, [left, self.ci_top, right, bottom]));
                self.ax_row(gfx, host, (over_title, if numa { "CpuChartTitleNuma" } else { "CpuChartTitleLogical" }), (mui(33836), if numa { "cpuMaxLabelNuma" } else { "cpuMaxLabelLogical" }), l, r, self.ci_top);
                let n = series.len();
                let (rows, cols) = dimension(n);
                let top = self.ci_top + LABEL_H() + rp(3.0);
                let gb_ = bottom - LABEL_H() - rp(2.0);
                let (gw, gh) = (r - l, gb_ - top);
                let nodes = d.snap.cpu.per_node.len();
                for k in 0..n {
                    let (row, col) = (k / cols, k % cols);
                    let x0 = l + floor_px((col as f32 * (gw + rp(4.0))) / cols as f32);
                    let x1 = l + floor_px(((col + 1) as f32 * (gw + rp(4.0))) / cols as f32) - rp(4.0);
                    let y0 = top + floor_px((row as f32 * (gh + rp(4.0))) / rows as f32);
                    let y1 = top + floor_px(((row + 1) as f32 * (gh + rp(4.0))) / rows as f32) - rp(4.0);
                    let kernel = self.kernel_times.then(|| kernels[k].points());
                    let key = if numa { format!("numa{k}") } else { format!("cpu{k}") };
                    if n > 8 {
                        self.static_grids.insert(key.clone());
                    }
                    let tip = list.get(k).map(|item| cpu_tip(item, nodes, numa)).unwrap_or_default();
                    if list.get(k).is_some() {
                        self.tips.push((rect(x0, y0, x1, y1), key.clone(), tip.clone()));
                    }
                    // The charts are named by their processor ("CPU" index node), or node.
                    let cname = match list.get(k) {
                        Some(item) if !numa => {
                            let (node, index) = tm_data::cpu::numa_id(&item.0);
                            format!("CPU{index}{node}")
                        }
                        _ => format!("NUMA{k}"),
                    };
                    self.ax.add(host, El::new(Ax::Chart, &cname, &cname, [x0, y0, x1, y1]).help(&tip));
                    jobs.push(ChartJob { key, r: rect(x0, y0, x1, y1), kind: Kind::Cpu, sidebar: false, data: series[k].points(), second: kernel.map(|k| (k, true)), max: 100.0, reference: None });
                }
                self.ax.add(host, El::new(Ax::Text, " ", "cpuBottom", [l, bottom - LABEL_H(), r, bottom]));
            }
            Kind::Cpu => {
                texts.push(Text::new(mui(34280), fsize(11.0), left, self.ci_top, right, secondary));
                texts.push(Text::right(mui(33836), fsize(11.0), left, self.ci_top, right, secondary));
                let cb = bottom - LABEL_H() - rp(2.0);
                let kernel = self.kernel_times.then(|| h.cpu_kernel.points());
                jobs.push(ChartJob { key: "cpu".into(), r: rect(left, self.ci_top + LABEL_H() + rp(3.0), right, cb), kind: Kind::Cpu, sidebar: false, data: e.series, second: kernel.map(|k| (k, true)), max: 100.0, reference: None });
                texts.push(Text::new(rate_label, fsize(11.0), left, cb + rp(2.0), right, secondary));
                texts.push(Text::right(mui(33824), fsize(11.0), left, cb + rp(2.0), right, secondary));
                let host = self.ax.add(self.ax_ci, El::new(Ax::Pane, mui(34481), "overallCpuHost", [left, self.ci_top, right, bottom]));
                self.ax_row(gfx, host, (mui(34280), "cpuChartTitle"), (mui(33836), "cpuMaxLabel"), left, right, self.ci_top);
                self.ax.add(host, El::new(Ax::Chart, mui(33845), "primaryCpuChart", [left, self.ci_top + LABEL_H() + rp(3.0), right, cb]).help(mui(34650)));
                self.ax_row(gfx, host, (rate_label, "RateLabelCpu"), (mui(33824), "cpuMinLabel"), left, right, cb + rp(2.0));
            }
            Kind::Memory => {
                let m = &d.snap.memory;
                texts.push(Text::new(mui(34360), fsize(11.0), left, self.ci_top, right, secondary));
                texts.push(Text::right(&bytes_text(m.total), fsize(11.0), left, self.ci_top, right, secondary));
                // memAvailabilityBar: 84 px at the bottom of chartInfo, 6 px under the rate
                // label: an 18 px title row, then the 52 px bar box (rect(1rp,1rp,1rp,1rp)).
                let bar_top = bottom - (LABEL_H() + rp(5.0) + rp(52.0) + rp(14.0));
                let rate_y = bar_top - rp(6.0) - LABEL_H();
                let cb = rate_y - rp(2.0);
                jobs.push(ChartJob { key: "mem".into(), r: rect(left, self.ci_top + LABEL_H() + rp(3.0), right, cb), kind: Kind::Memory, sidebar: false, data: e.series, second: None, max: 100.0, reference: None });
                texts.push(Text::new(rate_label, fsize(11.0), left, rate_y, right, secondary));
                texts.push(Text::right(mui(33818), fsize(11.0), left, rate_y, right, secondary));
                texts.push(Text::new(mui(34361), fsize(11.0), left, bar_top, right, secondary));
                let ci = self.ax_ci;
                self.ax_row(gfx, ci, (mui(34360), "memoryUsageTitle"), (bytes_text(m.total).as_str(), "memory_size"), left, right, self.ci_top);
                self.ax.add(ci, El::new(Ax::Chart, mui(34360), "memoryUsageGraph", [left, self.ci_top + LABEL_H() + rp(3.0), right, cb]).help(mui(34355)));
                self.ax_row(gfx, ci, (rate_label, "RateLabelMem"), (mui(33818), "memoryMinLabel"), left, right, rate_y);
                let bar = self.ax.add(ci, El::new(Ax::Pane, mui(33803), "memAvailabilityBar", [left, bar_top, right, bottom]));
                self.ax.add(bar, El::new(Ax::Text, mui(34361), "BarTopLabel", [left, bar_top, right, bar_top + LABEL_H() + rp(5.0)]));
                // BarchartMemoryHolder: a 1 px box (TASKMANAGER part 23) below the 18 px title;
                // inside it In use, Modified, Standby and Free (`SetBarWidths`: each
                // round(width x share), Free the rest), In use and Modified filled with parts 21
                // and 22, the others with part 20; each segment's last column is a separator.
                let (bx0, by0, bx1, by1) = (left, bar_top + LABEL_H() + rp(5.0), right, bar_top + LABEL_H() + rp(5.0) + rp(52.0));
                let [bg, use_fill, mod_fill, border] = memory_bar_colors(pal.mode);
                // The holder's 1 rp border on each side (2 px at 150 %); the split is in pixels.
                let s = dui_scale();
                let b1 = rp(1.0);
                let cx = (((bx1 - bx0) * s).round() - 2.0 * (b1 * s).round()) as f64;
                let total = m.total.max(1) as f64;
                let used = m.total.saturating_sub(m.modified + m.standby + m.free) as f64;
                let round = |v: f64| (v + 0.5).floor() as f32;
                let w_use = round(cx * used / total);
                let w_mod = round(cx * m.modified as f64 / total);
                let w_sb = round(cx * m.standby as f64 / total);
                let w_free = cx as f32 - w_use - w_mod - w_sb;
                let (w_use, w_mod, w_sb, w_free) = (w_use / s, w_mod / s, w_sb / s, w_free / s);
                fills.push((rect(bx0, by0, bx1, by1), border));
                let mut x = bx0 + b1;
                // The segments' elements and their descriptions (shown as tooltips): the sizes in
                // MB, with the compression store's figures for In use.
                let mb = |b: u64| ((b + 524288) / 1048576).to_string();
                // Line breaks as the string table has them (CR LF).
                let crlf = |s: String| s.replace("\r\n", "\n").replace('\n', "\r\n");
                let in_use_help = if m.compression_enabled {
                    fmt(mui(33617), &[&mb(m.in_use), &mb(m.compressed_in_use), &mb(m.compressed_data), &mb(m.compressed_data.saturating_sub(m.compressed_in_use))])
                } else {
                    fmt(mui(33611), &[&mb(m.in_use), "0"])
                };
                let segs = [(33852, "BarchartInuse", crlf(in_use_help)), (33841, "BarchartModified", crlf(fmt(mui(33612), &[&mb(m.modified)]))), (33853, "BarchartStandby", crlf(fmt(mui(33613), &[&mb(m.standby)]))), (33854, "BarchartFree", crlf(fmt(mui(33614), &[&mb(m.free)])))];
                let mut sx = x;
                for ((id, aid, help), wseg) in segs.iter().zip([w_use, w_mod, w_sb, w_free]) {
                    self.ax.add(bar, El::new(Ax::Image, mui(*id), aid, [sx, by0 + b1, sx + wseg.max(0.0), by1 - b1]).help(help));
                    sx += wseg.max(0.0);
                }
                for (k, (wseg, fill)) in [(w_use, use_fill), (w_mod, mod_fill), (w_sb, bg), (w_free, bg)].into_iter().enumerate() {
                    if wseg <= 0.0 {
                        continue;
                    }
                    let inner_r = if k < 3 { x + wseg - px1() } else { x + wseg };
                    fills.push((rect(x, by0 + b1, inner_r, by1 - b1), pal.background));
                    fills.push((rect(x, by0 + b1, inner_r, by1 - b1), fill));
                    x += wseg;
                }
            }
            Kind::Disk => {
                // disk_chart: the active time chart, then the transfer rate chart, 67 px high
                // (secondaryChart 67rp), each with a 13 px title row 3 px above it and a rate
                // label row 2 px under it; 6 px between the first label row and the second title.
                let num = d.snap.disks.get(e.slot).map(|x| x.index).unwrap_or(0);
                let rate_label_y = bottom - LABEL_H();
                let rate_bottom = rate_label_y - rp(2.0);
                let rate_top = rate_bottom - rp(67.0);
                let rate_title_y = rate_top - LABEL_H() - rp(3.0);
                let time_label_y = rate_title_y - rp(6.0) - LABEL_H();
                texts.push(Text::new(mui(34461), fsize(11.0), left, self.ci_top, right, secondary));
                texts.push(Text::right(mui(34462), fsize(11.0), left, self.ci_top, right, secondary));
                jobs.push(ChartJob { key: format!("diskt{num}"), r: rect(left, self.ci_top + LABEL_H() + rp(3.0), right, time_label_y - rp(2.0)), kind: Kind::Disk, sidebar: false, data: e.series, second: None, max: 100.0, reference: None });
                texts.push(Text::new(rate_label, fsize(11.0), left, time_label_y, right, secondary));
                texts.push(Text::right(mui(34478), fsize(11.0), left, time_label_y, right, secondary));
                let ci = self.ax_ci;
                self.ax_row(gfx, ci, (mui(34461), "diskTimeTitle"), (mui(34462), "diskMaxLabel"), left, right, self.ci_top);
                self.ax.add(ci, El::new(Ax::Chart, mui(34461), &format!("disk_time_{num}"), [left, self.ci_top + LABEL_H() + rp(3.0), right, time_label_y - rp(2.0)]).help(mui(34653)));
                self.ax_row(gfx, ci, (rate_label, "RateLabelDiskTime"), (mui(34478), "diskMinLabel"), left, right, time_label_y);
                // The chart is created when the view is first shown and rendered at once.
                if !self.disk_scales.contains_key(&num) {
                    let mut sc = AutoScale::default();
                    let (a, b) = disk_rings(d, e.slot, self.samples);
                    sc.render(&scale::DISK_RATE, 0, &a, Some(&b), self.jump_scale());
                    self.disk_scales.insert(num, sc);
                }
                let sc = scale::DISK_RATE[self.disk_scales[&num].current.unwrap_or(0)];
                texts.push(Text::new(mui(34460), fsize(11.0), left, rate_title_y, right, secondary));
                texts.push(Text::right(mui(sc.label), fsize(11.0), left, rate_title_y, right, secondary));
                self.ax_row(gfx, ci, (mui(34460), "diskRateTitle"), (mui(sc.label), "disk_rate_unit"), left, right, rate_title_y);
                self.ax.add(ci, El::new(Ax::Chart, mui(34460), &format!("disk_util_{num}"), [left, rate_top, right, rate_bottom]).help(mui(34652)));
                self.ax_row(gfx, ci, (rate_label, "RateLabelDiskRate"), (mui(34478), "diskRateMinLabel"), left, right, rate_label_y);
                let f = sc.factor();
                let read = h.disk_read.get(e.slot).map(Series::points).unwrap_or([0.0; POINTS]).map(|v| v * f);
                let write = h.disk_write.get(e.slot).map(Series::points).unwrap_or([0.0; POINTS]).map(|v| v * f);
                let text = if sc.reference != 0 { mui(sc.reference).to_string() } else { String::new() };
                jobs.push(ChartJob {
                    key: format!("diskr{num}"),
                    r: rect(left, rate_top, right, rate_bottom),
                    kind: Kind::Disk,
                    sidebar: false,
                    data: read,
                    second: Some((write, false)),
                    max: 100.0,
                    reference: Some((sc.pos, text)),
                });
                texts.push(Text::new(rate_label, fsize(11.0), left, rate_label_y, right, secondary));
                texts.push(Text::right(mui(34478), fsize(11.0), left, rate_label_y, right, secondary));
            }
            Kind::Network => {
                // net_chart: "Throughput" and the scale's label over the chart, the rate label
                // and "0" under it; receive filled, send a dashed line (SetPlotTypes(receive,
                // send)), both times the scale's factor, with the scale reference line.
                let luid = e.key;
                if !self.net_scales.contains_key(&luid) {
                    // AddNetworkChart: created when the adapter's view is first shown.
                    let mut sc = AutoScale::default();
                    let (r, s) = net_rings(d, e.slot, self.samples);
                    sc.render(&scale::NET_RATE, 0, &r, Some(&s), self.jump_scale());
                    self.net_scales.insert(luid, sc);
                }
                let sc = scale::NET_RATE[self.net_scales[&luid].current.unwrap_or(0)];
                texts.push(Text::new(mui(34560), fsize(11.0), left, self.ci_top, right, secondary));
                texts.push(Text::right(mui(sc.label), fsize(11.0), left, self.ci_top, right, secondary));
                let cb = bottom - LABEL_H() - rp(2.0);
                let ci = self.ax_ci;
                let ad = d.snap.network.adapters.get(e.slot);
                let bluetooth = ad.is_some_and(|a| a.flags & 8 != 0);
                let index = ad.map_or(e.slot as u32, |a| a.index);
                self.ax_row(gfx, ci, (mui(34560), "netChartTitle"), (mui(sc.label), "netChartMax"), left, right, self.ci_top);
                self.ax.add(ci, El::new(Ax::Chart, mui(34560), &format!("net_activity_{index}"), [left, self.ci_top + LABEL_H() + rp(3.0), right, cb]).help(mui(if bluetooth { 34656 } else { 34654 })));
                self.ax_row(gfx, ci, (rate_label, "RateLabelNet"), (mui(33819), "netChartMin"), left, right, cb + rp(2.0));
                let f = sc.factor();
                let nh = h.net.iter().find(|x| x.luid == luid);
                let recv = nh.map(|x| x.recv.points()).unwrap_or([0.0; POINTS]).map(|v| v * f);
                let send = nh.map(|x| x.send.points()).unwrap_or([0.0; POINTS]).map(|v| v * f);
                let text = if sc.reference != 0 { mui(sc.reference).to_string() } else { String::new() };
                jobs.push(ChartJob {
                    key: format!("net{luid}"),
                    r: rect(left, self.ci_top + LABEL_H() + rp(3.0), right, cb),
                    kind: Kind::Network,
                    sidebar: false,
                    data: recv,
                    second: Some((send, false)),
                    max: 100.0,
                    reference: Some((sc.pos, text)),
                });
                texts.push(Text::new(rate_label, fsize(11.0), left, cb + rp(2.0), right, secondary));
                texts.push(Text::right(mui(33819), fsize(11.0), left, cb + rp(2.0), right, secondary));
            }
            Kind::Gpu => {
                self.layout_gpu(gfx, e, d, left - 2.0, right, bottom, pal, secondary, texts, jobs, fills, images);
            }
        }
    }

    /// The GPU view's charts (`gpu_chart`): the engine charts (`gpuPrimaryCharts`: the
    /// multi-engine grid, `GridLayout` 2 x 2, 1 x 2 or 1 x 1 by engine count, or the single
    /// engine chart), and under them the dedicated and shared memory charts (`gpuMemoryCharts`,
    /// each shown when its cap is not 0). `l` is chartInfo's left edge.
    #[allow(clippy::too_many_arguments)]
    fn layout_gpu(&mut self, gfx: &Gfx, e: &Entry, d: &UiData, l: f32, r: f32, bottom: f32, pal: &Palette, secondary: Rgba, texts: &mut Vec<Text>, jobs: &mut Vec<ChartJob>, fills: &mut Vec<(D2D_RECT_F, Rgba)>, images: &mut Vec<(D2D_RECT_F, ID2D1Bitmap1)>) {
        let Some(a) = d.snap.gpu.adapters.get(e.slot).cloned() else { return };
        let key = a.key();
        let h = d.history.gpu.iter().find(|x| x.key == key).cloned().unwrap_or_default();
        // Memory charts (measured): 5 px over the first title, each a 13 px title row, the 67 px
        // chart 3 px under it, 4 px between the two, 2 px over chartInfo's bottom; titles 4 px in,
        // charts from 4 px in to 2 px from the right, the cap right-aligned in the title row.
        let hw = HwStrings::of(a.hw_type);
        let mem: Vec<(u32, u64, &Series, &str)> = [(hw.dedicated, a.dedicated_cap(), &h.dedicated, "ded"), (hw.shared, a.shared_system, &h.shared, "shr")].into_iter().filter(|m| m.1 > 0).collect();
        let mem_row = LABEL_H() + rp(3.0) + rp(67.0);
        let mem_h = if mem.is_empty() { 0.0 } else { rp(5.0) + rp(2.0) + mem_row * mem.len() as f32 + rp(4.0) * (mem.len() - 1) as f32 };
        let grid_top = self.ci_top + rp(2.0);
        let grid_bottom = bottom - mem_h;
        let mut y = grid_bottom + rp(5.0);
        let ids = format!("{}_{}_{}", a.phys, a.luid >> 32, a.luid & 0xffff_ffff);
        // The engine grid's pane (`gpu_chart_m_...`): from 2 px in to chartInfo's right edge, 2
        // px over the memory block (measured); its elements are added after the memory charts'
        // in the tree order below.
        let pane = self.ax.add(self.ax_ci, El::new(Ax::Pane, mui(if self.gpu_single_view { 41027 } else { 41028 }), &format!("gpu_chart_{}_{ids}", if self.gpu_single_view { "s" } else { "m" }), [l + rp(2.0), self.ci_top, r, grid_bottom - rp(2.0)]));
        let mut mem_els = Vec::new();
        for (title, cap, series, tag) in mem {
            texts.push(Text::new(mui(title), fsize(11.0), l + rp(4.0), y, r - rp(2.0), secondary));
            texts.push(Text::right(&gpu_size_text(&self.nf, cap), fsize(11.0), l + rp(4.0), y, r - rp(2.0), secondary));
            jobs.push(ChartJob { key: format!("gpu{tag}{key}"), r: rect(l + rp(4.0), y + LABEL_H() + rp(3.0), r - rp(2.0), y + mem_row), kind: Kind::Gpu, sidebar: false, data: series.points(), second: None, max: 100.0, reference: None });
            // The elements keep the UIFILE's names ("Dedicated GPU memory usage") and take the
            // hardware type's label as description.
            let (name, aid) = if tag == "ded" { (41012, "gpuMemUsageTitle") } else { (41013, "gpuMemUsageShared") };
            mem_els.push((mui(name), aid, mui(title), gpu_size_text(&self.nf, cap), format!("{tag}_mem_{ids}"), y));
            y += mem_row + rp(4.0);
        }
        // Engine charts: the grid from 2 px in to chartInfo's right edge, cells split evenly,
        // each with 2 px padding; in a cell the selector row (17 px) and the chart 5 px under it,
        // 2 px further in, 6 px over the cell's bottom. The single-engine chart (measured) has
        // its selector at chartInfo's top 2 px in, the rate at its right edge, and ends 4 px over
        // the memory charts.
        let (rows, cols, ids): (usize, usize, Vec<Option<u32>>) = if self.gpu_single_view {
            let id = self.gpu_single.get(&key).copied().filter(|id| a.engines.iter().any(|x| x.id == *id)).unwrap_or(0);
            (1, 1, vec![a.engines.iter().any(|x| x.id == id).then_some(id)])
        } else {
            let n = a.engines.len();
            let (rows, cols) = if n < 2 { (1, 1) } else if n < 4 { (1, 2) } else { (2, 2) };
            let ids = self.gpu_engines.entry(key).or_insert_with(|| a.engines.iter().take(rows * cols).map(|x| x.id).collect());
            (rows, cols, (0..rows * cols).map(|k| ids.get(k).copied()).collect())
        };
        let (gx, gw, gh) = (l + rp(2.0), r - (l + rp(2.0)), grid_bottom - grid_top);
        let scale = self.surface.scale.max(1.0);
        let expander = self.expander(gfx, pal, scale);
        let engine_ids = ids;
        let ids = format!("{}_{}", a.phys, a.luid & 0xffff_ffff);
        // The focused selector with the border: 2 px wider and taller, its content 1 px in,
        // its chart 2 px lower (measured).
        let focused_sel = match self.kfocus {
            Some(KFocus::Selector(j)) if self.kborder => Some(j),
            _ => None,
        };
        for (k, id) in engine_ids.iter().enumerate() {
            let Some(id) = *id else { continue };
            let Some(eng) = a.engines.iter().find(|x| x.id == id) else { continue };
            let (row, col) = (k / cols, k % cols);
            let (x0, x1, y0, y1, gap) = if self.gpu_single_view {
                (l + rp(2.0), r, self.ci_top, grid_bottom, rp(4.0))
            } else {
                let x0 = gx + floor_px(col as f32 * gw / cols as f32) + rp(2.0);
                let x1 = gx + floor_px((col + 1) as f32 * gw / cols as f32) - rp(2.0);
                (x0, x1, grid_top + floor_px(row as f32 * gh / rows as f32), grid_top + floor_px((row + 1) as f32 * gh / rows as f32), rp(6.0))
            };
            let j = self.gpu_selectors.len();
            let fb = if focused_sel == Some(j) { px1() } else { 0.0 };
            // Selector: the expander (13 px, the header sort arrow centred in it), the engine
            // name, and the engine's utilization right-aligned.
            let ex = if fb > 0.0 { self.expander_on(gfx, pal, scale, selector_colors(pal, self.hc_list).1) } else { expander.clone() };
            if let Some((b, w, hh)) = ex {
                images.push((rect(x0 + fb, y0 + fb, x0 + fb + w, y0 + fb + hh), b));
            }
            // engineTitle: 10 pt; the rate 11 px, 1 px lower (measured).
            // The expander element: 13 px, 19 at 150 % (measured; the theme part's size, not an
            // rp length).
            let tx = x0 + floor_px(13.0) + rp(2.0);
            texts.push(Text::new(&eng.name, pt_size(10.0), tx + fb, y0 + fb, x1, secondary));
            let tw = self.measure(gfx, &eng.name, pt_size(10.0));
            // The selector element: the expander, 2 px, the name, 2 px (measured with GDI); as
            // tall as the name's 10 pt line (17 px at 100 %).
            let sel_r = rect(x0, y0, tx + ceil_px(tw) + rp(2.0) + 2.0 * fb, y0 + pt_lh(10.0) + 2.0 * fb);
            if fb > 0.0 {
                // SetBorderUponNavigatingIntoElement over the button's keyfocused look.
                let mut over = std::mem::take(&mut self.over_fills);
                self.selector_focus_look(pal, sel_r, fills, &mut over);
                self.over_fills = over;
            }
            self.gpu_selectors.push((sel_r, key, (!self.gpu_single_view).then_some(k)));
            let rate = format!("{:.0}%", eng.utilization);
            texts.push(Text::right(&rate, fsize(11.0), x0, y0 + rp(2.0) + fb, x1, secondary));
            let data = h.engine(id).map(Series::points).unwrap_or([0.0; POINTS]);
            let cr = rect(x0 + rp(2.0), y0 + pt_lh(10.0) + rp(5.0) + 2.0 * fb, x1 - rp(2.0), y1 - gap);
            jobs.push(ChartJob { key: format!("gpue{key}_{k}_{}", self.gpu_single_view as u8), r: cr, kind: Kind::Gpu, sidebar: false, data, second: None, max: 100.0, reference: None });
            if self.ax.on {
                let rw = ceil_px(self.measure(gfx, &rate, fsize(11.0)));
                self.ax.add(pane, El::new(Ax::Button, &eng.name, &format!("sel_eng_{ids}_{id}"), [sel_r.left, sel_r.top, sel_r.right, sel_r.bottom]));
                self.ax.add(pane, El::new(Ax::Text, &rate, "engineUtilizationRate", [x1 - rw, y0, x1, sel_r.bottom]));
                self.ax.add(pane, El::new(Ax::Chart, "", &format!("{}_eng_{ids}_{id}", if self.gpu_single_view { "sin" } else { "mul" }), [cr.left, cr.top, cr.right, cr.bottom]));
            }
        }
        let ci = self.ax_ci;
        let on = self.ax.on;
        for (name, aid, help, cap, chart, y) in mem_els.into_iter().filter(|_| on) {
            let cw = ceil_px(self.measure(gfx, &cap, fsize(11.0)));
            self.ax.add(ci, El::new(Ax::Text, name, aid, [l + rp(4.0), y, r - rp(2.0) - cw, y + LABEL_H()]).help(help));
            self.ax.add(ci, El::new(Ax::Text, &cap, "gpuMemoryMax", [r - rp(2.0) - cw, y, r - rp(2.0), y + LABEL_H()]));
            self.ax.add(ci, El::new(Ax::Chart, name, &chart, [l + rp(4.0), y + LABEL_H() + rp(3.0), r - rp(2.0), y + LABEL_H() + rp(3.0) + rp(67.0)]).help(help));
        }
    }

    /// `CpuHeatMap` (decompiled `Initialize`, `LayoutCpuBlocks`, `GetBlockWidth`, `UpdateData`,
    /// `GetBlockColors`, `SetBlockData`, `RefreshColors`; measured on the original with its
    /// processor count raised to 64 in memory): heatMapCpuHost's title "Logical processors"
    /// over cpuHeatGrid, which fills chartInfo's width and its height to 2 px above its
    /// bottom, with a 1 px border (TASKMANAGER part 38) and one cpuBlock per processor. Each
    /// block has a 1 px separator at its right (part 39) and bottom (part 40, over the right one
    /// where they meet), then cpuBlockData: a 1 px border (palette colour 5 while the processor
    /// was parked at the previous refresh, else the block's colour, opaque), the level's colour
    /// with its alpha, and the value right-aligned 5 px inside, centred vertically (Segoe UI 11
    /// px, part 25).
    #[allow(clippy::too_many_arguments)]
    fn layout_heat_map(&mut self, d: &UiData, left: f32, right: f32, bottom: f32, pal: &Palette, texts: &mut Vec<Text>, fills: &mut Vec<(D2D_RECT_F, Rgba)>) {
        let list = &d.snap.cpu.per_cpu;
        let scale = self.surface.scale.max(1.0);
        let dpi = (96.0 * scale).round() as u32;
        // The grid ends 2 px above chartInfo's bottom (measured: its border at 846 where the
        // overall chart's frame ends at 833 with its 15 px label row under it).
        let top = self.ci_top + LABEL_H() + rp(3.0);
        let (w, h) = (right - left, bottom - 2.0 - top);
        let block_w = heat_block_width(dpi, self.kernel_times) as f32 / scale;
        let (_, _, cells) = heat_cells(list.len(), w, h, block_w);
        let colors = match self.heat_colors {
            Some((m, c)) if m == pal.mode => c,
            _ => {
                let c = crate::theme::cpu_heat_colors(pal.mode);
                self.heat_colors = Some((pal.mode, c));
                c
            }
        };
        let text_color = match pal.mode {
            Mode::Dark => Rgba::hex(0xFFFFFF),
            Mode::Light => Rgba::hex(0x000000),
            Mode::HighContrast => pal.text,
        };
        // Unlike the other chart titles, this one is in the text colour (measured: #FFFFFF in
        // dark, #000000 in light).
        texts.push(Text::new(mui(34278), fsize(11.0), left, self.ci_top, right, text_color));
        let host = self.ax.add(self.ax_ci, El::new(Ax::Pane, "", "heatMapCpuHost", [left, self.ci_top, right, bottom]));
        self.ax.add(host, El::new(Ax::Text, mui(34278), "heatMapTitle", [left, self.ci_top, right, self.ci_top + LABEL_H()]));
        // cpuHeatGrid's border and the blocks' separators: TASKMANAGER parts 38, 39 and 40
        // (fill colours); in high contrast also the blocks' backgrounds (parts 26-31) and parked
        // borders (32-37) with their alpha levels (`RefreshColors`).
        let hc = (pal.mode == Mode::HighContrast).then(hc_heat_colors);
        let (outline, sep_r, sep_b) = match &hc {
            Some(c) => (c.frame[0], c.frame[1], c.frame[2]),
            None => (Rgba::hex(0x117DBB), Rgba::hex(0xDFE7EB), Rgba::hex(0xBFCFDF)),
        };
        fills.push((rect(left, top, right, top + h), outline));
        fills.push((rect(left + 1.0, top + 1.0, right - 1.0, top + h - 1.0), pal.background));
        let nodes = d.snap.cpu.per_node.len();
        let (il, it) = (left + 1.0, top + 1.0);
        for (k, (item, c)) in list.iter().zip(&cells).enumerate() {
            let (x0, y0, x1, y1) = (il + c[0], it + c[1], il + c[2], it + c[3]);
            fills.push((rect(x1 - 1.0, y0, x1, y1), sep_r));
            fills.push((rect(x0, y1 - 1.0, x1, y1), sep_b));
            let busy = heat_percent(item.1);
            let level = heat_block_level(busy);
            let parked = self.parked_prev.get(k).copied().unwrap_or(false);
            let (back, parked_border) = match &hc {
                Some(c) => (c.back[level], c.border[level]),
                None => (colors[level], crate::theme::palette5(pal.mode)),
            };
            let border = if parked { parked_border.with_alpha(1.0) } else { back.with_alpha(1.0) };
            fills.push((rect(x0, y0, x1 - 1.0, y1 - 1.0), border));
            // DirectUI blends the colour over the page with 8-bit rounding (level 1 over
            // #191919 is #1E1F22; Direct2D's blend gives #1E1F23).
            fills.push((rect(x0 + 1.0, y0 + 1.0, x1 - 2.0, y1 - 2.0), crate::theme::blend_over(pal.background, back)));
            let value = if self.kernel_times {
                fmt(mui(34291), &[&busy.to_string(), "%", &heat_percent(item.2).to_string(), "%"])
            } else {
                fmt(mui(34290), &[&busy.to_string(), "%"])
            };
            // Middle-centred: the font's 15 px line in the block less its top border (measured:
            // ink 80 px under a 168 px row's top, 38 under an 84 px one's); right-aligned 5 px
            // inside the border (the ink ends 9 px before the next cell).
            let ty = y0 + 1.0 + ((y1 - y0 - 1.0 - 15.0) / 2.0).floor();
            texts.push(Text::right(&value, fsize(11.0), x0 + 6.0, ty, x1 - 8.0, text_color));
            self.tips.push((rect(x0, y0, x1 - 1.0, y1 - 1.0), format!("heat{k}"), cpu_tip(item, nodes, false)));
        }
    }

    /// chartInfo's minimum height (0: no minimum). The GPU view's engine charts are at least
    /// 76 px (the `gpuchart` style: 80 px with 2 px padding), so a cell is at least 104 px (102
    /// for the single-engine chart), under the memory charts' fixed block.
    fn min_chart_height(&self, e: &Entry, d: &UiData) -> f32 {
        let Some(a) = d.snap.gpu.adapters.get(e.slot).filter(|_| e.kind == Kind::Gpu) else { return 0.0 };
        let mem = (a.dedicated_cap() > 0) as usize + (a.shared_system > 0) as usize;
        let mem_row = LABEL_H() + rp(3.0) + rp(67.0);
        let mem_h = if mem == 0 { 0.0 } else { rp(5.0) + rp(2.0) + mem_row * mem as f32 + rp(4.0) * (mem - 1) as f32 };
        if self.gpu_single_view {
            pt_lh(10.0) + rp(5.0) + rp(76.0) + rp(4.0) + mem_h
        } else {
            let rows = if a.engines.len() < 4 { 1.0 } else { 2.0 };
            rp(2.0) + rows * (pt_lh(10.0) + rp(5.0) + rp(76.0) + rp(6.0)) + mem_h
        }
    }

    /// The engine selector's expander: `SetElementWithContent_SortArrowDown` (a DTB fill of
    /// part 4, state 2 of DarkMode_ItemsView::Header, ItemsView::Header or, in high contrast,
    /// Header) in a 13 x 17 element over the page background. Returns the bitmap and its size
    /// in DIPs.
    fn expander(&mut self, gfx: &Gfx, pal: &Palette, scale: f32) -> Option<(ID2D1Bitmap1, f32, f32)> {
        self.expander_on(gfx, pal, scale, pal.background)
    }

    /// The expander drawn over `background` (the keyfocused selector's fill).
    fn expander_on(&mut self, gfx: &Gfx, pal: &Palette, scale: f32, background: Rgba) -> Option<(ID2D1Bitmap1, f32, f32)> {
        let (w, h) = ((13.0 * scale).floor() as i32, (pt_lh(10.0) * scale).round() as i32);
        let bg = background.d2d();
        let key = (pal.mode as u8, scale.to_bits(), bg.r.to_bits() ^ bg.g.to_bits().rotate_left(8) ^ bg.b.to_bits().rotate_left(16));
        if !self.expanders.contains_key(&key) {
            let class = match pal.mode {
                Mode::HighContrast => w!("Header"),
                Mode::Dark => w!("DarkMode_ItemsView::Header"),
                Mode::Light => w!("ItemsView::Header"),
            };
            let b = theme_part_bitmap(gfx, class, 4, 2, w, h, background)?;
            self.expanders.insert(key, b);
        }
        self.expanders.get(&key).map(|b| (b.clone(), w as f32 / scale, h as f32 / scale))
    }
}

/// Keyboard focus (`WdcMonitor::OnInput`, `AtmDashboard::OnInput`, `HandleTabNavigation`,
/// `OnSidebarUpDownNavigationEvent`, `UpdateDashboardKeyFocus`, `SetSelectionOnSidebar`,
/// `ClearAllKeyboardFocusBorders`, `SetBorderUponNavigatingIntoElement`; observed on the real app
/// with `tm-parity keys`, `taskmgr-exe.md` section 15 "Keyboard").
impl PerfPage {
    /// The page's DirectUIHWND, which holds the page's keyboard focus.
    pub fn focus_window(&self) -> windows::Win32::Foundation::HWND {
        self.bar_host.as_ref().map(|h| h.hwnd).unwrap_or_default()
    }

    /// Publishes the keyboard focus to UI Automation at once (the elements are those of the last
    /// render; the next render publishes it again).
    fn sync_focus(&self) {
        let Some(acc) = self.access.as_ref() else { return };
        let key = {
            let Ok(m) = acc.model.lock() else { return };
            let aid = match self.kfocus {
                Some(KFocus::Entry(..)) => self.focus_entry().and_then(|i| self.entries.get(i)).map(|e| self.entry_ids(e).button),
                Some(KFocus::Chart) => Some("chartInfo".to_string()),
                Some(KFocus::Selector(j)) => m.els.iter().filter(|e| e.aid.starts_with("sel_eng_")).nth(j).map(|e| e.aid.clone()),
                None => None,
            };
            aid.and_then(|a| m.els.iter().find(|e| e.aid == a && matches!(e.kind, Ax::Button | Ax::Group)).map(|e| e.key.clone()))
        };
        acc.set_focus(key);
    }

    /// Gives the DirectUIHWND the window focus.
    pub fn focus(&self) {
        self.sync_focus();
        let h = self.focus_window();
        if !h.is_invalid() {
            unsafe {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(h));
            }
        }
    }

    /// A UI Automation client turned up: the next render builds the element list.
    pub fn access_wanted(&mut self) {
        self.dirty = true;
    }

    /// The DirectUIHWND gained or lost the window focus. Losing it clears the borders; gaining
    /// it other than by a press on the page (the window activated, Alt+Tab, the title bar)
    /// borders the focused element (observed: the CPU entry 62 px tall after a title-bar click).
    pub fn set_window_focus(&mut self, on: bool) {
        if self.kwindow != on {
            self.kwindow = on;
            let pressed = self.last_press.is_some_and(|t| t.elapsed().as_millis() < 500);
            self.kborder = on && !pressed && self.kfocus.is_some();
            self.dirty = true;
        }
    }

    /// `AtmDashboard::OnNavigateTo` and a click on the sidebar: the selected entry takes the
    /// keyboard focus, without the border (`SetSelectionOnSidebar`).
    pub fn focus_selected(&mut self) {
        self.kfocus = self.entries.get(self.selected).map(|e| KFocus::Entry(e.kind, e.key));
        self.kborder = false;
        self.dirty = true;
    }

    fn focus_entry(&self) -> Option<usize> {
        match self.kfocus {
            Some(KFocus::Entry(k, key)) => self.entries.iter().position(|e| e.kind == k && e.key == key),
            _ => None,
        }
    }

    /// Tab from the XAML content into the page (`TMSetFocusOnWindow` back to DirectUI): forward
    /// to the first sidebar entry, backward to the last element (the last engine selector, or
    /// chartInfo), with the border.
    pub fn enter(&mut self, forward: bool) {
        self.kfocus = if forward {
            self.entries.first().map(|e| KFocus::Entry(e.kind, e.key))
        } else if !self.gpu_selectors.is_empty() {
            Some(KFocus::Selector(self.gpu_selectors.len() - 1))
        } else {
            Some(KFocus::Chart)
        };
        self.kborder = self.kfocus.is_some();
        self.dirty = true;
    }

    /// The sidebar's tab groups as observed: Tab and Shift+Tab move between the CPU, Memory and
    /// disk entries, between the network entries and between the GPU entries, and stop at a
    /// group's end, except that Tab goes on from the last entry to chartInfo and Shift+Tab from
    /// the first entry to the XAML content.
    fn tab_group(k: Kind) -> u8 {
        match k {
            Kind::Cpu | Kind::Memory | Kind::Disk => 0,
            Kind::Network => 1,
            Kind::Gpu => 2,
        }
    }

    /// A key press on the page (`vk`, Shift held or not).
    pub fn key(&mut self, vk: u16, shift: bool) -> PerfKey {
        let out = self.key_inner(vk, shift);
        self.sync_focus();
        out
    }

    fn key_inner(&mut self, vk: u16, shift: bool) -> PerfKey {
        use windows::Win32::UI::Input::KeyboardAndMouse::*;
        let k = VIRTUAL_KEY(vk);
        if k == VK_APPS || (k == VK_F10 && shift) {
            return self.menu_point().map_or(PerfKey::None, |(x, y)| PerfKey::Menu(x, y));
        }
        let Some(focus) = self.kfocus else {
            // Nothing focused yet: the selected entry takes it.
            self.focus_selected();
            return PerfKey::None;
        };
        let n = self.entries.len();
        let at = self.focus_entry();
        match k {
            VK_TAB => {
                // In the summary view the tab keys do nothing (observed).
                if self.snap.is_some() {
                    return PerfKey::None;
                }
                // AtmDashboard::OnInput clears every border first; a move sets it on the new
                // element.
                self.kborder = false;
                self.dirty = true;
                let sel = self.gpu_selectors.len();
                let groups: Vec<u8> = self.entries.iter().map(|e| Self::tab_group(e.kind)).collect();
                let entry = |j: usize| Some(KFocus::Entry(self.entries[j].kind, self.entries[j].key));
                let to = match (focus, shift) {
                    (KFocus::Entry(..), back) => match at.map(|i| sidebar_tab(&groups, i, back)) {
                        Some(SidebarTab::Entry(j)) => entry(j),
                        Some(SidebarTab::Chart) => Some(KFocus::Chart),
                        Some(SidebarTab::Leave) => return PerfKey::Leave(true),
                        Some(SidebarTab::Stay) | None => None,
                    },
                    (KFocus::Chart, false) if sel > 0 => Some(KFocus::Selector(0)),
                    (KFocus::Chart, false) => return PerfKey::Leave(false),
                    (KFocus::Chart, true) => self.entries.last().map(|e| KFocus::Entry(e.kind, e.key)),
                    (KFocus::Selector(j), false) if j + 1 < sel => Some(KFocus::Selector(j + 1)),
                    (KFocus::Selector(_), false) => return PerfKey::Leave(false),
                    (KFocus::Selector(0), true) => Some(KFocus::Chart),
                    (KFocus::Selector(j), true) => Some(KFocus::Selector(j - 1)),
                };
                if let Some(t) = to {
                    self.kfocus = Some(t);
                    self.kborder = true;
                }
                PerfKey::None
            }
            // DirectUI's KeyboardNavigate up and down on a sidebar entry (the next entry in the
            // sidebar, stopping at the ends; `OnSidebarUpDownNavigationEvent` takes the border off
            // the entry left); left and right are swallowed.
            VK_UP | VK_DOWN => {
                if let Some(i) = at {
                    let j = if k == VK_UP { i.checked_sub(1) } else { (i + 1 < n).then_some(i + 1) };
                    if let Some(j) = j {
                        self.kfocus = Some(KFocus::Entry(self.entries[j].kind, self.entries[j].key));
                    }
                    self.kborder = true;
                    self.dirty = true;
                }
                PerfKey::None
            }
            // Enter (`SwitchDashboardView` on the focused element) and Space (the button's
            // click) switch to a focused entry's view; on a selector they open its menu.
            VK_RETURN | VK_SPACE => {
                if let KFocus::Selector(j) = focus {
                    return PerfKey::Selector(j);
                }
                if let Some(i) = at {
                    if i != self.selected {
                        self.selected = i;
                        self.dirty = true;
                    }
                }
                PerfKey::None
            }
            _ => PerfKey::None,
        }
    }

    /// A chart's title row (or label row) as elements: the left text from `l` to the right
    /// label, which is as wide as its text and ends at `r` (13 px rows; measured "% Utilization"
    /// 675 px and "100%" 27 px on a 702 px chart).
    #[allow(clippy::too_many_arguments)]
    fn ax_row(&mut self, gfx: &Gfx, parent: usize, title: (&str, &str), label: (&str, &str), l: f32, r: f32, y: f32) {
        if !self.ax.on {
            return;
        }
        let w = self.measure(gfx, label.0, fsize(11.0)).ceil();
        self.ax.add(parent, El::new(Ax::Text, title.0, title.1, [l, y, r - w, y + LABEL_H()]));
        self.ax.add(parent, El::new(Ax::Text, label.0, label.1, [r - w, y, r, y + LABEL_H()]));
    }

    /// The automation ids of a sidebar entry's elements, as `AddSidebarEntry` names them: the
    /// button, its chart, the title and each line's elements, and the descriptions.
    fn entry_ids(&self, e: &Entry) -> EntryIds {
        let s = |v: &str| v.to_string();
        let d = self.data.as_ref();
        match e.kind {
            Kind::Cpu => EntryIds { button: s("dashSidebarCpuButton"), chart: s("dashSidebarCpuChart"), chart_name: s(mui(33845)), chart_help: String::new(), name: s("sidebar_cpu_name"), lines: vec![vec![s("sidebar_cpu_util"), s("sidebar_cpu_speed")]], help: s(mui(34650)) },
            Kind::Memory => EntryIds { button: s("dashSidebarMemoryButton"), chart: s("dashSidebarMemoryChart"), chart_name: s(mui(33855)), chart_help: String::new(), name: s("sidebar_mem_name"), lines: vec![vec![s("sidebar_mem_util")]], help: s(mui(34355)) },
            Kind::Disk => {
                let n = e.key;
                EntryIds { button: format!("disk_entry_{n}"), chart: format!("dashSidebarDiskChart_{n}"), chart_name: s(mui(33847)), chart_help: String::new(), name: format!("sidebar_disk_name_{n}"), lines: vec![vec![s("sidebar_disk_type")], vec![format!("sidebar_disk_util_{n}")]], help: s(mui(34653)) }
            }
            Kind::Network => {
                // The adapter's index in the original's adapter table.
                let a = d.and_then(|d| d.snap.network.adapters.get(e.slot));
                let n = a.map_or(e.slot as u32, |a| a.index);
                let bluetooth = a.is_some_and(|a| a.flags & 8 != 0);
                EntryIds {
                    button: format!("net_entry_{n}"),
                    chart: format!("dashSidebarNetChart_{n}"),
                    chart_name: s(mui(33859)),
                    chart_help: String::new(),
                    name: format!("sidebar_net_name_{n}"),
                    lines: vec![vec![format!("sidebar_net_adapter_name_{n}")], vec![s("sidebar_net_s"), format!("sidebar_net_send_{n}"), s("sidebar_net_r"), format!("sidebar_net_recv_{n}")]],
                    help: s(mui(if bluetooth { 34656 } else { 34654 })),
                }
            }
            Kind::Gpu => {
                let a = d.and_then(|d| d.snap.gpu.adapters.get(e.slot));
                let (phys, luid, hw) = a.map(|a| (a.phys, a.luid, a.hw_type)).unwrap_or_default();
                let ids = format!("{phys}_{}_{}", luid >> 32, luid & 0xffff_ffff);
                // The description and the chart's name by hardware type (34655/45009/45014,
                // 33860/45000/45011); the chart has the description too.
                let help = s(mui(match hw {
                    1 => 45009,
                    2 => 45014,
                    _ => 34655,
                }));
                let chart_name = s(mui(match hw {
                    1 => 45000,
                    2 => 45011,
                    _ => 33860,
                }));
                EntryIds { button: format!("gpu_entry_{ids}"), chart: format!("dashSidebarGpuChart_{ids}"), chart_name, chart_help: help.clone(), name: s("sidebar_gpu_name"), lines: vec![vec![s("sidebar_gpu_adapter")], vec![s("sidebar_gpu_util"), s("sidebar_gpu_temp")]], help }
            }
        }
    }

    /// A static value's description: on "Slots used" each memory slot in SMBIOS order, "Slot
    /// %1!u!: empty" (34386) or "Slot %1!u!: %2!s!, %3!hu! MT/s" (48193), a line each.
    fn static_help(&self, kind: Kind, label: &str) -> String {
        if kind != Kind::Memory || label != mui(34350) {
            return String::new();
        }
        let Some(m) = self.data.as_ref().map(|d| &d.snap.memory) else { return String::new() };
        let lines: Vec<String> = m
            .slots
            .iter()
            .enumerate()
            .map(|(i, &(kb, speed))| {
                let n = (i + 1).to_string();
                if kb == 0 {
                    fmt(mui(34386), &[&n])
                } else {
                    fmt(mui(48193), &[&n, &bytes_text(kb * 1024), &speed.to_string()])
                }
            })
            .collect();
        lines.join("\r\n")
    }

    /// The engine selector's keyfocused look as measured: the expander (its glyph over #1D3746)
    /// and the name (over #1B2931) each in a 1 px accent frame (#0078D4) sharing a column, and
    /// the 1 px focus border around both. The frames are drawn over the expander's bitmap
    /// (`over`, drawn after the images).
    fn selector_focus_look(&self, pal: &Palette, r: D2D_RECT_F, fills: &mut Vec<(D2D_RECT_F, Rgba)>, over: &mut Vec<(D2D_RECT_F, Rgba)>) {
        let (accent, _, fill_t) = selector_colors(pal, self.hc_list);
        let q = px1();
        let i = rect(r.left + q, r.top + q, r.right - q, r.bottom - q);
        let ex = floor_px(13.0);
        fills.push((rect(i.left + ex, i.top + q, i.right - q, i.bottom - q), fill_t));
        let outline = |o: &mut Vec<(D2D_RECT_F, Rgba)>, b: D2D_RECT_F, c: Rgba| {
            for l in [rect(b.left, b.top, b.right, b.top + q), rect(b.left, b.bottom - q, b.right, b.bottom), rect(b.left, b.top, b.left + q, b.bottom), rect(b.right - q, b.top, b.right, b.bottom)] {
                o.push((l, c));
            }
        };
        outline(over, r, pal.focus);
        outline(over, i, accent);
        over.push((rect(i.left + ex - q, i.top, i.left + ex, i.bottom), accent));
    }

    /// Publishes the frame's elements to UI Automation and moves its focus.
    fn publish_access(&mut self, els: crate::perfuia::Builder, focus_el: Option<usize>) {
        if !els.on {
            return;
        }
        let Some(origin) = self.host_origin() else { return };
        let s = self.surface.scale.max(0.5);
        let main = self.bar_host.as_ref().map(|h| unsafe { windows::Win32::UI::WindowsAndMessaging::GetAncestor(h.hwnd, windows::Win32::UI::WindowsAndMessaging::GA_ROOT) });
        let mut pt = windows::Win32::Foundation::POINT { x: 0, y: 0 };
        if let Some(m) = main {
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::ClientToScreen(m, &mut pt);
            }
        }
        let screen = (pt.x as f32 + origin.0 * s, pt.y as f32 + origin.1 * s);
        // The chart windows sit in the DirectUIHWND, which starts SB_X right of the page host
        // (1 px at 100 %, 0 at 150 %).
        let off = (SB_X() * s).round();
        let visible = self.visible;
        let Some(acc) = self.access.as_mut() else { return };
        acc.publish(els.els, screen, (off as i32, 0), s, visible);
        let key = focus_el.and_then(|i| acc.model.lock().ok().and_then(|m| m.els.get(i).map(|e| e.key.clone())));
        acc.set_focus(key);
    }

    /// The focused selector whose menu Enter or Space opens: its button, adapter and chart.
    pub fn focused_selector(&self) -> Option<usize> {
        match self.kfocus {
            Some(KFocus::Selector(j)) if j < self.gpu_selectors.len() => Some(j),
            _ => None,
        }
    }

    /// Opens the engine menu of selector `j` (a key press or UI Automation Invoke).
    pub fn open_selector(&mut self, hwnd: windows::Win32::Foundation::HWND, j: usize) {
        if let Some(&(r, key, chart)) = self.gpu_selectors.get(j) {
            self.engine_menu(hwnd, r, key, chart);
        }
    }

    /// The focused element's bottom left in host DIPs, where the keyboard's context menu opens.
    fn menu_point(&self) -> Option<(f32, f32)> {
        match self.kfocus? {
            KFocus::Entry(..) => {
                let i = self.focus_entry()?;
                let r = self.entry_rects().get(i).copied()?;
                Some((r.left, r.bottom))
            }
            KFocus::Chart => Some((self.chart_info.left, self.chart_info.bottom - 1.0)),
            KFocus::Selector(j) => self.gpu_selectors.get(j).map(|s| (s.0.left, s.0.bottom)),
        }
    }

    /// A press on the page (`WdcMonitor::OnInput` -> `UpdateDashboardKeyFocus`): on the sidebar the
    /// pressed entry, anywhere else chartInfo, takes the keyboard focus; mouse input clears the
    /// borders.
    fn press_focus(&mut self, entry: Option<usize>, x: f32) {
        self.last_press = Some(std::time::Instant::now());
        self.kfocus = match entry {
            Some(i) => self.entries.get(i).map(|e| KFocus::Entry(e.kind, e.key)),
            // Elsewhere in the sidebar: `SetSelectionOnSidebar`, the selected entry.
            None if self.snap == Some(Snap::Sidebar) || (self.snap.is_none() && x < TB_X()) => self.entries.get(self.selected).map(|e| KFocus::Entry(e.kind, e.key)),
            None => Some(KFocus::Chart),
        };
        self.kborder = false;
        self.dirty = true;
    }

    /// UI Automation actions: Invoke on a sidebar entry switches the view (and focuses it, as a
    /// button's click does, with the border: Invoke is not mouse input), on a selector opens its
    /// menu; SetFocus moves the keyboard focus.
    pub fn uia_action(&mut self, hwnd: windows::Win32::Foundation::HWND, a: crate::perfuia::Action) {
        use crate::perfuia::Action;
        let key = match &a {
            Action::Invoke(k) | Action::Focus(k) => k.clone(),
        };
        let Some(target) = self.ax_target(&key) else { return };
        match (a, target) {
            (Action::Invoke(_), KFocus::Entry(k, rk)) => {
                if let Some(i) = self.entries.iter().position(|e| e.kind == k && e.key == rk) {
                    self.selected = i;
                    self.kfocus = Some(KFocus::Entry(k, rk));
                    self.kborder = true;
                    self.dirty = true;
                }
            }
            (Action::Invoke(_), KFocus::Selector(j)) => self.open_selector(hwnd, j),
            (Action::Focus(_), t) => {
                self.kfocus = Some(t);
                self.kborder = true;
                self.focus();
                self.dirty = true;
            }
            _ => {}
        }
    }

    /// The focus target an element key names (a sidebar button, chartInfo, a selector).
    fn ax_target(&self, key: &str) -> Option<KFocus> {
        let m = self.access.as_ref()?.model.lock().ok()?;
        let i = *m.index.get(key)?;
        let e = m.els.get(i)?;
        if e.aid == "chartInfo" {
            return Some(KFocus::Chart);
        }
        if e.aid.starts_with("sel_eng_") {
            let sels: Vec<usize> = m.els.iter().enumerate().filter(|(_, x)| x.aid.starts_with("sel_eng_")).map(|(k, _)| k).collect();
            return sels.iter().position(|&k| k == i).map(KFocus::Selector);
        }
        let buttons: Vec<usize> = m.els.iter().enumerate().filter(|(_, x)| x.kind == crate::perfuia::Kind::Button && !x.aid.starts_with("sel_eng_")).map(|(k, _)| k).collect();
        let n = buttons.iter().position(|&k| k == i)?;
        self.entries.get(n).map(|e| KFocus::Entry(e.kind, e.key))
    }

    /// `SetSidebarAccessibleName` for the current view's entry: CPU "%1 %2 %3" (title,
    /// utilization, speed), Memory and Disk "%1 %2" (title, the sidebar's value), Network
    /// "%1 %2 %3 %4 %5" (title, "Send", the view's send rate, "Receive", its receive rate), GPU
    /// "%1 %2 %3" (name, adapter, utilization).
    fn spoken_name(&self, e: &Entry) -> String {
        let line = |k: usize, r: usize| e.lines.get(k).and_then(|l| l.get(r)).map(|x| x.0.clone()).unwrap_or_default();
        match e.kind {
            Kind::Cpu => fmt(mui(36106), &[&e.name, &line(0, 0), &line(0, 1)]),
            Kind::Memory => fmt(mui(36105), &[&e.name, &line(0, 0)]),
            Kind::Disk => fmt(mui(36105), &[&e.name, &line(1, 0)]),
            Kind::Network => {
                let a = self.data.as_ref().and_then(|d| d.snap.network.adapters.get(e.slot).cloned()).unwrap_or_default();
                fmt(mui(36107), &[&e.name, mui(34562), &net_speed_text(&self.nf, a.send_bps), mui(34561), &net_speed_text(&self.nf, a.receive_bps)])
            }
            Kind::Gpu => fmt(mui(36106), &[&e.name, &line(0, 0), &line(1, 0)]),
        }
    }
}

/// The keyfocused selector's colours: accent frame, expander fill, name fill (measured in dark
/// and light mode; in high contrast the ListView hover state's frame and fill, observed: white
/// frames around #202020 in High Contrast Black).
fn selector_colors(pal: &Palette, hc: Option<[(Rgba, Rgba); 2]>) -> (Rgba, Rgba, Rgba) {
    match pal.mode {
        Mode::HighContrast => {
            let (frame, fill) = hc.unwrap_or_else(hc_list_colors)[0];
            let fill = if fill.3 == 0.0 { pal.background } else { fill };
            (frame, fill, fill)
        }
        Mode::Dark => (Rgba::hex(0x0078D4), Rgba::hex(0x1D3746), Rgba::hex(0x1B2931)),
        _ => (Rgba::hex(0x0078D4), Rgba::hex(0xCEE8F7), Rgba::hex(0xE5F3FB)),
    }
}

/// Where Tab (or Shift+Tab) goes from a sidebar entry.
#[derive(Debug, PartialEq, Eq)]
enum SidebarTab {
    Entry(usize),
    /// On to chartInfo (Tab from the last entry).
    Chart,
    /// Back to the XAML content (Shift+Tab from the first entry).
    Leave,
    /// Nowhere: the end of a tab group (observed: the last disk, the last network adapter going
    /// forward, the first network or GPU entry going back).
    Stay,
}

/// The sidebar's Tab moves from entry `i`, `groups` giving each entry's tab group
/// (`PerfPage::tab_group`).
fn sidebar_tab(groups: &[u8], i: usize, back: bool) -> SidebarTab {
    let n = groups.len();
    if back {
        match i {
            0 => SidebarTab::Leave,
            _ if groups[i - 1] == groups[i] => SidebarTab::Entry(i - 1),
            _ => SidebarTab::Stay,
        }
    } else if i + 1 == n {
        SidebarTab::Chart
    } else if groups[i + 1] == groups[i] {
        SidebarTab::Entry(i + 1)
    } else {
        SidebarTab::Stay
    }
}

/// The automation ids and descriptions of a sidebar entry's elements (`entry_ids`).
struct EntryIds {
    button: String,
    chart: String,
    chart_name: String,
    chart_help: String,
    name: String,
    lines: Vec<Vec<String>>,
    help: String,
}

/// A dynamic value's automation ids by its label: the label's (most have none), the value's,
/// the legend bar's, and whether the label has itself as description (the GPU memory labels).
fn dyn_ids(kind: Kind, label: &str) -> (&'static str, &'static str, &'static str, bool) {
    let is = |id: u32| label == mui(id);
    match kind {
        Kind::Cpu if is(34270) => ("", "cpuUsage", "", false),
        Kind::Cpu if is(34271) => ("", "cpuSpeed", "", false),
        Kind::Cpu if is(34273) => ("", "process", "", false),
        Kind::Cpu if is(34274) => ("", "thread", "", false),
        Kind::Cpu if is(34275) => ("", "handle", "", false),
        Kind::Cpu if is(34272) => ("", "cpuUptime", "", false),
        Kind::Memory if is(34399) => ("", "memory_inuse", "", false),
        Kind::Memory if is(34352) => ("", "memory_avai", "", false),
        Kind::Memory if is(34354) => ("", "memory_commit", "", false),
        Kind::Memory if is(34353) => ("", "memory_cache", "", false),
        Kind::Memory if is(34356) => ("", "memory_paged", "", false),
        Kind::Memory if is(34358) => ("", "memory_non_paged", "", false),
        Kind::Disk if is(34461) => ("", "disk_time", "", false),
        Kind::Disk if is(34459) => ("", "disk_response", "", false),
        Kind::Disk if is(34457) => ("", "disk_read", "diskReadLegend", false),
        Kind::Disk if is(34458) => ("", "disk_write", "diskWriteLegend", false),
        Kind::Network if is(34562) => ("", "netSend", "netSendLegend", false),
        Kind::Network if is(34561) => ("", "netReceive", "netReceiveLegend", false),
        Kind::Gpu if is(41004) => ("", "gpuUsage", "", false),
        Kind::Gpu if is(45024) => ("", "gpuTemperatureValue", "", false),
        Kind::Gpu if is(41011) || is(45010) => ("totalMemory", "memValue", "", true),
        Kind::Gpu if is(41034) || is(45005) => ("gpuDedicatedMemLabel", "memValue", "", true),
        Kind::Gpu if is(41035) || is(45006) => ("gpuSharedMemLabel", "memValue", "", true),
        _ => ("", "", "", false),
    }
}

/// A static row's automation ids (label, value) by its label (`s_Static` and the views'
/// tables; `ShowStaticEntry` finds a label as the value's id plus "_Label", case-insensitively,
/// so the rows not seen on this machine take that form).
fn static_ids(label: &str) -> (&'static str, &'static str) {
    const T: [(u32, &str, &str); 30] = [
        (34250, "maxspeed_label", "maxspeed"),
        (34251, "socket_label", "socket"),
        (34264, "core_Label", "core"),
        (34252, "logicalproc_label", "logicalproc"),
        (34254, "hostLogical_Label", "hostLogical"),
        (34255, "virtual_Label", "virtual"),
        (34266, "hyperV_Label", "hyperV"),
        (34265, "vProc_Label", "vProc"),
        (34256, "vm_Label", "vm"),
        (34257, "l1_label", "l1"),
        (34258, "l2_Label", "l2"),
        (34259, "l3_Label", "l3"),
        (34349, "memory_speed_Label", "memory_speed"),
        (34350, "slot_used_Label", "slot_used"),
        (34380, "form_factor_Label", "form_factor"),
        (34381, "reserved_Label", "reserved"),
        (34453, "disk_capacity_Label", "disk_capacity"),
        (34454, "disk_formatted_label", "disk_formatted"),
        (34455, "disk_sys_label", "disk_sys"),
        (34456, "disk_pagefile_label", "disk_pagefile"),
        (34451, "disk_type_label", "disk_type"),
        (34549, "adapter_Label", "adapter"),
        (34558, "wifi_Label", "wifi"),
        (34551, "netType_label", "netType"),
        (34552, "ipv4_Label", "ipv4"),
        (34553, "ipv6_Label", "ipv6"),
        (41001, "gpudriverversion_label", "gpudriverversion"),
        (41002, "gpudriverdate_label", "gpudriverdate"),
        (41003, "gpudxversion_label", "gpudxversion"),
        (41032, "gpulocation_label", "gpulocation"),
    ];
    if let Some(&(_, l, v)) = T.iter().find(|(id, ..)| label == mui(*id)) {
        return (l, v);
    }
    // The DNS, domain and device name rows share one element; hardware reserved GPU memory.
    if [34554, 34555, 34557].iter().any(|&id| label == mui(id)) {
        return ("netname_Label", "netname");
    }
    if label == mui(41033) {
        return ("gpuhwreservedmem_label", "gpuhwreservedmem");
    }
    ("", "")
}

/// `AtmCpuView::GetDimension`: (rows, columns) for `n` charts; 32, 40 and 60 are fixed.
fn dimension(n: usize) -> (usize, usize) {
    match n {
        32 => (4, 8),
        40 => (5, 8),
        60 => (6, 10),
        _ => {
            let a = ((n as f32).sqrt().floor() as usize).max(1);
            let mut b = n / a;
            let mut a2 = a;
            if n % a != 0 {
                if (a + 1) * b < (b + 1) * a {
                    a2 = a + 1;
                } else {
                    b += 1;
                }
            }
            (a2.min(b), a2.max(b))
        }
    }
}

/// The CPU view's static rows (`AtmCpuView::GetProcNumbers`, `GetVirtualizationState`,
/// `Initialize`; the `s_Static` table at 0x14041b6c0 holds each row's element, label and a flag
/// that shows it, rows in UIFILE order). Base speed, Sockets and L1 cache always show. A guest
/// (status 1) hides Cores, Logical processors, Virtualization, L2 and L3 and shows Virtual
/// processors, Virtual machine: Yes and L1 cache: N/A. In the root partition of the Microsoft
/// hypervisor (2) Cores and Logical processors are the hypervisor's counts of the machine, and
/// Host logical processors (the partition's own) shows when it has fewer. Capable but disabled
/// virtualization adds Hyper-V support: Yes (5, SLAT or a server, and NX) or No (6). L2 and L3
/// show when not 0.
fn cpu_statics(st: &CpuStatic) -> Vec<(String, String)> {
    let cache = |b: u64| if b >= 1048576 { format!("{:.1} MB", b as f64 / 1048576.0) } else { format!("{} KB", b / 1024) };
    let guest = st.status == 1;
    let (cores, logical) = match st.hypervisor {
        Some((l, c)) if st.status == 2 => (c, l),
        _ => (st.cores, st.logical),
    };
    let mut rows: Vec<(u32, String)> = vec![(34250, format!("{:.2} GHz", st.max_mhz as f64 / 1000.0)), (34251, st.sockets.to_string())];
    if !guest {
        rows.push((34264, cores.to_string()));
        rows.push((34252, logical.to_string()));
    }
    if st.status == 2 && st.logical < logical {
        rows.push((34254, st.logical.to_string()));
    }
    if !guest {
        rows.push((34255, mui(st.virtualization.string_id()).to_string()));
    }
    match st.status {
        5 => rows.push((34266, mui(32280).to_string())),
        6 => rows.push((34266, mui(32281).to_string())),
        _ => {}
    }
    if guest {
        rows.push((34265, st.logical.to_string()));
        rows.push((34256, mui(32280).to_string()));
        rows.push((34257, mui(34664).to_string()));
    } else {
        rows.push((34257, cache(st.l1)));
        if st.l2 != 0 {
            rows.push((34258, cache(st.l2)));
        }
        if st.l3 != 0 {
            rows.push((34259, cache(st.l3)));
        }
    }
    rows.into_iter().map(|(id, v)| (mui(id).to_string(), v)).collect()
}

/// The tooltip of a logical or NUMA chart or heat-map block, `item` being its "Processor
/// Information" entry: `WdcNumaCpuList::GetName` gives "CPU %d" (the index) with one NUMA node,
/// else "CPU %1!d! (Node %2!d!)"; `WdcNumaNodeList::GetName` "NUMA node %d"; while the parking
/// status is not 0 `UpdateChartTooltips` makes it "%s - Parked".
fn cpu_tip(item: &(String, f64, f64, bool), nodes: usize, numa: bool) -> String {
    let (node, index) = tm_data::cpu::numa_id(&item.0);
    let name = if numa {
        mui(34288).replace("%d", &node.to_string())
    } else if nodes == 1 {
        mui(34286).replace("%d", &index.to_string())
    } else {
        fmt(mui(34287), &[&index.to_string(), &node.to_string()])
    };
    if item.3 {
        mui(34289).replace("%s", &name)
    } else {
        name
    }
}

/// `CpuHeatMap::GetBlockWidth`: by the first DPI threshold reached (96, 120, 144), 40, 50 or 60
/// px, or 75, 94 or 105 with kernel times shown.
fn heat_block_width(dpi: u32, kernel: bool) -> u32 {
    const T: [(u32, u32, u32); 3] = [(0, 75, 40), (120, 94, 50), (144, 105, 60)];
    let e = T.iter().rev().find(|t| dpi >= t.0).unwrap_or(&T[0]);
    if kernel {
        e.1
    } else {
        e.2
    }
}

/// `CpuHeatMap::GetCpuUsageData`: clamped to 0-100 and rounded half away from zero.
fn heat_percent(v: f64) -> i32 {
    (v.clamp(0.0, 100.0) + 0.5) as i32
}

/// `CpuHeatMap::GetBlockColors`: the first threshold (81, 61, 41, 21, 1, else) the value reaches
/// gives level 5 down to 0.
fn heat_block_level(v: i32) -> usize {
    match v {
        81.. => 5,
        61.. => 4,
        41.. => 3,
        21.. => 2,
        1.. => 1,
        _ => 0,
    }
}

/// `CpuHeatMap::LayoutCpuBlocks`: a `GridLayout` of as many columns as blocks fit in the grid
/// element's width (`GetExtent` / `GetBlockWidth`) and as many rows as the blocks need, filling
/// the inside of its 1 px border with cell edges at floor(i x size / count). Returns the
/// columns, the rows and each block's cell (left, top, right, bottom) relative to the inside.
fn heat_cells(n: usize, w: f32, h: f32, block_w: f32) -> (usize, usize, Vec<[f32; 4]>) {
    let cols = ((w / block_w).floor() as usize).max(1);
    let rows = n.div_ceil(cols).max(1);
    let (iw, ih) = (w - 2.0, h - 2.0);
    let edge = |i: usize, size: f32, count: usize| floor_px(i as f32 * size / count as f32);
    let cells = (0..n)
        .map(|k| {
            let (r, c) = (k / cols, k % cols);
            [edge(c, iw, cols), edge(r, ih, rows), edge(c + 1, iw, cols), edge(r + 1, ih, rows)]
        })
        .collect();
    (cols, rows, cells)
}

/// Sidebar entry height: 5 px padding, the chart, 5 px, and 10 px (60 or 66 px).
/// A sidebar entry's height: the button's padding around the chart (40 or 46 px), or with the
/// graphs hidden around the text (a 21 px title and 15 px lines; measured 51 and 66 px).
/// A sidebar entry: as tall as its text (5 rp padding, the name's and the lines' font lines,
/// 10 rp padding) or, with its chart, at least the chart's 5 + 5 + 40 + 10 rp (60 px at 100 %,
/// 91 at 150 %; three text lines give 66 and 105).
fn entry_h(e: &Entry, dot: bool) -> f32 {
    let text = rp(5.0) + lh(16.0) + lh(12.0) * e.lines.len() as f32 + rp(10.0);
    if dot {
        text
    } else {
        text.max(rp(5.0) + rp(5.0) + rp(40.0) + rp(10.0))
    }
}

/// The chart fills the entry inside its padding (40 or 46 px tall at 100 %).
fn chart_h(e: &Entry) -> f32 {
    entry_h(e, false) - rp(5.0) - rp(5.0) - rp(10.0)
}

/// One device pixel in DIPs (the focus border and its offsets are 1 px at every scale,
/// measured at 150 %).
fn px1() -> f32 {
    1.0 / dui_scale()
}

/// The GDI width of `s` in Segoe UI at `px` device pixels (a memory DC and the fonts kept per
/// size on the UI thread).
fn gdi_text_width(s: &str, px: i32) -> i32 {
    use windows::Win32::Graphics::Gdi::*;
    thread_local! {
        static GDI: std::cell::RefCell<(HDC, HashMap<i32, HFONT>)> = std::cell::RefCell::new((unsafe { CreateCompatibleDC(None) }, HashMap::new()));
    }
    GDI.with(|g| {
        let mut g = g.borrow_mut();
        let dc = g.0;
        let f = *g.1.entry(px).or_insert_with(|| unsafe { CreateFontW(-px, 0, 0, 0, 400, 0, 0, 0, DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Segoe UI")) });
        let mut b = Vec::new();
        utf16(s, &mut b);
        let mut sz = windows::Win32::Foundation::SIZE::default();
        unsafe {
            let old = SelectObject(dc, f.into());
            let _ = GetTextExtentPoint32W(dc, &b, &mut sz);
            SelectObject(dc, old);
        }
        sz.cx
    })
}

/// A length rounded down to whole device pixels (DirectUI's layouts divide in pixels).
fn floor_px(v: f32) -> f32 {
    let s = dui_scale();
    (v * s + 0.01).floor() / s
}

/// A width rounded up to whole device pixels (`measure` gives whole pixels in DIPs, which
/// `ceil` would round to whole DIPs at 150 %).
fn ceil_px(v: f32) -> f32 {
    let s = dui_scale();
    (v * s - 0.01).ceil() / s
}

struct Text {
    s: String,
    size: f32,
    x: f32,
    y: f32,
    r: f32,
    color: Rgba,
    right_aligned: bool,
    /// Cut at `r` with an ellipsis (DirectUI's endellipsis).
    trim: bool,
}

impl Text {
    fn new(s: &str, size: f32, x: f32, y: f32, r: f32, color: Rgba) -> Self {
        Text { s: s.to_string(), size, x, y, r, color, right_aligned: false, trim: false }
    }

    fn right(s: &str, size: f32, x: f32, y: f32, r: f32, color: Rgba) -> Self {
        Text { s: s.to_string(), size, x, y, r, color, right_aligned: true, trim: false }
    }
}

/// Reads a chart type's colours from the CHARTVIEW theme class (DARKMODE::CHARTVIEW in dark
/// mode), as `WdcMonitor::RefreshThemeData` opens it and `WdcChart` reads it. Sidebar charts
/// in dark mode take the palette's colour 2 as background (#292929, measured).
pub(crate) fn theme_chart_colors(chart_type: usize, sidebar: bool, mode: Mode) -> ChartColors {
    let parts = CHART_PARTS[chart_type];
    let dark = mode == Mode::Dark;
    let hc = mode == Mode::HighContrast;
    unsafe {
        let theme = OpenThemeData(None, if dark { w!("DARKMODE::CHARTVIEW") } else { w!("CHARTVIEW") });
        let color = |p: i32, prop: u32, dflt: u32| GetThemeColor(theme, p, 0, THEME_PROPERTY_SYMBOL_ID(prop)).map(|c| c.0).unwrap_or(dflt);
        // GetThemeGDIAlphaValue gives 255 - alpha level (0 in high contrast); the surfaces
        // draw with 255 minus that, i.e. the alpha level itself.
        let alpha = |p: i32| if hc { 255 } else { GetThemeInt(theme, p, 0, THEME_PROPERTY_SYMBOL_ID(2402)).map(|v| v.clamp(0, 255) as u8).unwrap_or(255) };
        let fill_alpha = |p: i32| if hc { 0 } else { alpha(p) };
        let c = ChartColors {
            background: if dark && sidebar { 0x292929 } else { color(parts[0], 3802, 0xFEF5D9) },
            background_alpha: if dark && sidebar { 255 } else { alpha(parts[0]) },
            border: color(parts[1], 3802, 0xF8EABD),
            grid: color(parts[2], 3802, 0xFEF5D9),
            line: color(parts[3], 3802, 0xCF5B26),
            fill: color(parts[4], 3802, 0xC39705),
            fill_alpha: fill_alpha(parts[4]),
            line2: color(parts[5], 3802, 0xCF5B26),
            fill2: color(parts[6], 3802, 0xC39705),
            fill2_alpha: fill_alpha(parts[6]),
            // `_GetScaleReferenceLineColor` (default #A4DE9A) and the text colour that
            // `SetChartScaleReferenceStyle` reads (TMT_TEXTCOLOR, default #707070).
            reference: color(parts[7], 3802, 0x9ADEA4),
            reference_text: color(parts[8], 3803, 0x707070),
        };
        if !theme.is_invalid() {
            let _ = CloseThemeData(theme);
        }
        c
    }
}

/// The heat map's high-contrast colours (`CpuHeatMap::RefreshColors` without the rejuvenated
/// colours: TASKMANAGER parts 26-31 and 32-37 with their alpha levels; the UIFILE's
/// cpuHeatGrid, cpuBlockStyleR and cpuBlockStyleB fill colours, parts 38, 39 and 40).
struct HcHeat {
    back: [Rgba; 6],
    border: [Rgba; 6],
    frame: [Rgba; 3],
}

fn hc_heat_colors() -> HcHeat {
    unsafe {
        let theme = OpenThemeData(None, w!("TASKMANAGER"));
        let color = |p: i32| Rgba::from_colorref(GetThemeColor(theme, p, 0, THEME_PROPERTY_SYMBOL_ID(3802)).map(|c| c.0).unwrap_or(0));
        let alpha = |p: i32| GetThemeInt(theme, p, 0, THEME_PROPERTY_SYMBOL_ID(2402)).unwrap_or(0).clamp(0, 255) as f32 / 255.0;
        let c = HcHeat {
            back: std::array::from_fn(|i| color(26 + i as i32).with_alpha(alpha(26 + i as i32))),
            border: std::array::from_fn(|i| color(32 + i as i32).with_alpha(alpha(32 + i as i32))),
            frame: [color(38), color(39), color(40)],
        };
        if !theme.is_invalid() {
            let _ = CloseThemeData(theme);
        }
        c
    }
}

/// High contrast: the sidebar entries' backgrounds, Explorer::ListView part 1 states 2 (hover)
/// and 3 (selected), as (frame, fill): each state drawn into a small DIB over a marker colour and
/// read back (a fill left at the marker is transparent).
fn hc_list_colors() -> [(Rgba, Rgba); 2] {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::Controls::DrawThemeBackground;
    const MARK: [u8; 4] = [0x01, 0xFE, 0x02, 0xFF];
    let mut out = [(Rgba::hex(0xFFFFFF), Rgba::hex(0).with_alpha(0.0)); 2];
    unsafe {
        let theme = OpenThemeData(None, w!("Explorer::ListView"));
        if theme.is_invalid() {
            return out;
        }
        let dc = CreateCompatibleDC(None);
        let (w, h) = (8i32, 8i32);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        if let Ok(dib) = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            let old = SelectObject(dc, dib.into());
            let px = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
            let at = |px: &[u8], x: i32, y: i32| {
                let i = ((y * w + x) * 4) as usize;
                let p = [px[i], px[i + 1], px[i + 2], px[i + 3]];
                if p[..3] == MARK[..3] {
                    Rgba::hex(0).with_alpha(0.0)
                } else {
                    Rgba::from_colorref(p[2] as u32 | (p[1] as u32) << 8 | (p[0] as u32) << 16)
                }
            };
            for (k, state) in [2, 3].into_iter().enumerate() {
                for p in px.chunks_exact_mut(4) {
                    p.copy_from_slice(&MARK);
                }
                let r = windows::Win32::Foundation::RECT { left: 0, top: 0, right: w, bottom: h };
                let _ = DrawThemeBackground(theme, dc, 1, state, &r, None);
                let _ = GdiFlush();
                out[k] = (at(px, 0, h / 2), at(px, w / 2, h / 2));
            }
            SelectObject(dc, old);
            let _ = DeleteObject(dib.into());
        }
        let _ = DeleteDC(dc);
        let _ = CloseThemeData(theme);
    }
    out
}

/// Memory composition colours: TASKMANAGER (DARKMODE::TASKMANAGER in dark mode) parts 20
/// (background), 21 (In use), 22 (Modified) and 23 (outline and separators), with their
/// alpha levels.
fn memory_bar_colors(mode: Mode) -> [Rgba; 4] {
    unsafe {
        let theme = OpenThemeData(None, if mode == Mode::Dark { w!("DARKMODE::TASKMANAGER") } else { w!("TASKMANAGER") });
        let get = |p: i32, dflt: u32| {
            let c = GetThemeColor(theme, p, 0, THEME_PROPERTY_SYMBOL_ID(3802)).map(|c| c.0).unwrap_or(dflt);
            // `GetThemeAlphaValue`: 0 in high contrast, so the fills vanish there (observed);
            // DirectUI draws the border colour opaque.
            let a = if mode == Mode::HighContrast { 0 } else { GetThemeInt(theme, p, 0, THEME_PROPERTY_SYMBOL_ID(2402)).unwrap_or(255).clamp(0, 255) };
            Rgba::from_colorref(c).with_alpha(a as f32 / 255.0)
        };
        let mut r = [get(20, 0xFFFFFF), get(21, 0xFF9A4C), get(22, 0xFF9A4C), get(23, 0xDE5B09)];
        r[3] = r[3].with_alpha(1.0);
        if !theme.is_invalid() {
            let _ = CloseThemeData(theme);
        }
        r
    }
}

/// The disk's read and write histories in the original's ring slot order.
fn disk_rings(d: &UiData, slot: usize, samples: u64) -> ([f64; POINTS], [f64; POINTS]) {
    let h = &d.history;
    let a = h.disk_read.get(slot).map(Series::points).unwrap_or([0.0; POINTS]);
    let b = h.disk_write.get(slot).map(Series::points).unwrap_or([0.0; POINTS]);
    (scale::ring(&a, samples), scale::ring(&b, samples))
}

/// `TmPrintOrFormatBuffer`: `%.1f`, then `GetNumberFormatW` with `digits` decimals.
fn tm_print(nf: &NumberFormat, v: f64, digits: u32) -> String {
    nf.number(&format!("{v:.1}"), digits, 1)
}

/// A size in bytes as the Disk view shows it: whole MB through `DashboardResourceValuePicker`.
fn size_text(nf: &NumberFormat, bytes: u64) -> String {
    let (v, d, u) = mb_value((bytes / 1048576) as f64);
    format!("{} {u}", tm_print(nf, v, d as u32))
}

/// Read and write speed (`AtmBaseView::GetBestFitUnit` with the scale table at 0x1402e5df0):
/// KB/s up to 999999 B/s, then MB/s and GB/s, in powers of 1000; one decimal from 0.05 to
/// below 100.
fn speed_text(nf: &NumberFormat, bps: f64) -> String {
    const SCALES: [(f64, f64, u32); 3] = [(999999.0, 0.001, 32880), (999999999.0, 1e-6, 32881), (999999999999.0, 1e-9, 32882)];
    let i = if bps == 0.0 { 0 } else { SCALES.iter().position(|s| bps <= s.0).unwrap_or(0) };
    let v = bps * SCALES[i].1;
    let digits = (0.05..100.0).contains(&v) as u32;
    fmt(mui(34563), &[&tm_print(nf, v, digits), mui(SCALES[i].2)])
}

/// Average response time: "%s ms", one decimal from 0.05 to below 99.95.
fn ms_text(nf: &NumberFormat, ms: f64) -> String {
    let digits = (0.05..99.95).contains(&ms) as u32;
    mui(34466).replace("%s", &tm_print(nf, ms, digits))
}

/// "Disk 0 (C: D:)", or "Disk 0" when the disk has no drive (`AtmDiskView::GetDisplayName`).
fn disk_name(index: u32, st: Option<&DiskStatic>) -> String {
    match st.and_then(|s| s.drives.as_deref()) {
        Some(drives) => fmt(mui(34450), &[&index.to_string(), drives]),
        None => mui(34463).replace("%d", &index.to_string()),
    }
}

/// `_GetDiskTypeResourceId`: the disk type alone ("SSD").
fn disk_kind_text(st: &DiskStatic) -> String {
    mui(match st.kind {
        1 => 34470,
        2 => 34469,
        3 => 34471,
        4 => 34474,
        5 => 34473,
        6 => 34472,
        _ => 34477,
    })
    .to_string()
}

/// The copy report's text, built as the original's fixed buffers build it: each row is
/// formatted into 128 characters and appended to 1024 (`StringCchPrintfW`, `StringCchCatW`
/// truncate).
#[derive(Default)]
struct Report {
    buf: Vec<u16>,
}

impl Report {
    const CAP: usize = 0x400 - 1;

    fn cat(&mut self, s: &[u16]) {
        let room = Self::CAP.saturating_sub(self.buf.len());
        self.buf.extend_from_slice(&s[..s.len().min(room)]);
    }

    /// `FormatTitle`: "%s\r\n\r\n\t%s\r\n\r\n", or "%s\r\n\r\n" without a name.
    fn title(&mut self, title: &str, name: Option<&str>) {
        self.buf.clear();
        let s = match name {
            Some(n) => format!("{title}\r\n\r\n\t{n}\r\n\r\n"),
            None => format!("{title}\r\n\r\n"),
        };
        self.cat(&s.encode_utf16().collect::<Vec<_>>());
    }

    /// `FormatTable`: "\t%s\t%s\r\n", with a blank line before the first dynamic row.
    fn row(&mut self, label: &str, value: &str, first: bool) {
        let s = format!("{}\t{label}\t{value}\r\n", if first { "\r\n" } else { "" });
        let mut w: Vec<u16> = s.encode_utf16().collect();
        w.truncate(0x80 - 1);
        self.cat(&w);
    }

    /// `AtmBaseView::OnCopy`: "\r\n" appended, or a failure when it doesn't fit.
    fn finish(mut self) -> Option<Vec<u16>> {
        if self.buf.len() + 2 > Self::CAP {
            return None;
        }
        self.buf.extend_from_slice(&[13, 10]);
        Some(self.buf)
    }
}

/// The hidden-graphs sidebar's dot (`SetClassForSidebarIcon`: the `...DotIcon` classes with
/// "LightMode"/"DarkMode" appended outside high contrast; the PNGs measured against the
/// original's sidebar): CPU, memory, disk, network (connected or not), GPU.
fn dot_id(kind: Kind, inactive: bool, mode: Mode) -> u32 {
    let k = match kind {
        Kind::Cpu => 0,
        Kind::Memory => 1,
        Kind::Disk => 2,
        Kind::Network if inactive => 5,
        Kind::Network => 3,
        Kind::Gpu => 4,
    };
    let table: [u32; 6] = match mode {
        Mode::Dark => [31229, 31230, 31231, 31232, 31233, 31234],
        Mode::Light => [31235, 31236, 31237, 31238, 31239, 31240],
        // In high contrast every entry shows `DotIconStyle`'s own content, the dark mode's
        // disconnected dot (observed: a white ring at alpha 63 on every entry; the classes'
        // 31213-31217 and 31221 never show).
        Mode::HighContrast => [31234; 6],
    };
    table[k]
}

/// A PNG resource of Taskmgr.exe (its resources live in SystemResources\Taskmgr.exe.mun).
fn png_resource(id: u32) -> Option<Vec<u8>> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{FindResourceW, LoadLibraryExW, LoadResource, LockResource, SizeofResource, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE};
    use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
    unsafe {
        let mut dir = [0u16; 260];
        let n = GetWindowsDirectoryW(Some(&mut dir)) as usize;
        let base = String::from_utf16_lossy(&dir[..n]);
        for file in ["SystemResources\\Taskmgr.exe.mun", "System32\\Taskmgr.exe"] {
            let path = utf16_z(&format!("{base}\\{file}"));
            let Ok(m) = LoadLibraryExW(PCWSTR(path.as_ptr()), None, LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE) else { continue };
            let out = Some(FindResourceW(Some(m), PCWSTR(id as usize as *const u16), w!("PNG"))).filter(|r| !r.is_invalid()).and_then(|r| {
                let size = SizeofResource(Some(m), r) as usize;
                let g = LoadResource(Some(m), r).ok()?;
                let p = LockResource(g) as *const u8;
                (!p.is_null()).then(|| std::slice::from_raw_parts(p, size).to_vec())
            });
            let _ = FreeLibrary(m);
            if out.is_some() {
                return out;
            }
        }
        None
    }
}

fn utf16_z(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A PNG decoded to premultiplied BGRA.
fn decode_png(png: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let stream = wic.CreateStream().ok()?;
        stream.InitializeFromMemory(png).ok()?;
        let dec = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand).ok()?;
        let frame = dec.GetFrame(0).ok()?;
        let conv = wic.CreateFormatConverter().ok()?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom).ok()?;
        let (mut w, mut h) = (0u32, 0u32);
        conv.GetSize(&mut w, &mut h).ok()?;
        let mut px = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px).ok()?;
        Some((w, h, px))
    }
}

/// `AtmDiskView::SetDiskType`: the type ("SSD"), with the bus in parentheses when both are
/// known ("SSD (NVMe)"); bus names from `_GetDiskBusTypeResourceId`'s map.
fn disk_type_text(st: &DiskStatic) -> String {
    let kind = mui(match st.kind {
        1 => 34470,
        2 => 34469,
        3 => 34471,
        4 => 34474,
        5 => 34473,
        6 => 34472,
        _ => 34477,
    });
    if st.kind == 0 || st.bus == 0 {
        return kind.to_string();
    }
    let bus = match st.bus {
        1..=14 => 48271 + st.bus,
        15 => 48285,
        16..=19 => 48270 + st.bus,
        _ => 34477,
    };
    fmt(mui(48304), &[kind, mui(bus)])
}

/// Legend bars of the disk and network speeds (`TmLegendElement::LoadColors`): dark mode takes
/// the chart type's entry of the table at 0x1402e9f10 (disk #218B8B, network #EF8CCB),
/// otherwise the series' line part (TMT_FILLCOLOR of CHARTVIEW parts 18 and 20 for the disk,
/// 25 and 27 for the network; observed: #4A7500 on the light Disk view).
fn legend_color(mode: Mode, kind: Kind, line: Rgba) -> Rgba {
    const DARK: [u32; 5] = [0xCDB031, 0xF18D76, 0x8B8B21, 0xCB8CEF, 0xC983A0];
    match mode {
        Mode::Dark => Rgba::from_colorref(DARK[kind.chart_type()]),
        _ => line,
    }
}

fn build_entries(d: &UiData, disks: &[DiskStatic], net_scales: &HashMap<u64, AutoScale>, nf: &NumberFormat, charts_off: bool) -> Vec<Entry> {
    let s = &d.snap;
    let mut items = Vec::new();
    let c = &s.cpu;
    items.push(Entry {
        kind: Kind::Cpu,
        slot: 0,
        key: 0,
        name: mui(33845).to_string(),
        lines: vec![vec![(pct(c.utilization), 0.0), (format!("{:.2} GHz", c.speed_ghz), 5.0)]],
        series: d.history.cpu.points(),
        second: None,
        reference: None,
        adapter_line: false,
        max: 100.0,
    });
    let m = &s.memory;
    let load = if m.total > 0 { m.in_use as f64 * 100.0 / m.total as f64 } else { 0.0 };
    items.push(Entry {
        kind: Kind::Memory,
        slot: 0,
        key: 0,
        name: mui(33855).to_string(),
        lines: vec![vec![(format!("{} ({})", pair_text(m.in_use, m.total), pct(load)), 0.0)]],
        series: d.history.memory.points(),
        second: None,
        reference: None,
        adapter_line: false,
        max: 100.0,
    });
    for (i, disk) in s.disks.iter().enumerate() {
        // AddSidebarEntry and SidebarRender: the name, the type line and "%.0f%%".
        let st = disks.iter().find(|x| x.index == disk.index);
        items.push(Entry {
            kind: Kind::Disk,
            slot: i,
            key: disk.index as u64,
            name: disk_name(disk.index, st),
            lines: vec![vec![(st.map(disk_type_text).unwrap_or_default(), 0.0)], vec![(format!("{:.0}%", disk.active_time), 0.0)]],
            series: d.history.disks.get(i).map(Series::points).unwrap_or([0.0; POINTS]),
            second: None,
            reference: None,
            adapter_line: false,
            max: 100.0,
        });
    }
    // AddSidebarEntry and SidebarRender: entries in table order, shown while connected
    // (`UpdateSidebarChart` hides a disconnected adapter's entry while the graphs show; with
    // the graphs hidden it shows the inactive dot over its title and connection name, observed
    // without the "Not connected" element): the title, the
    // connection name, and "S: " send "R: " receive in the larger value's unit.
    for (i, a) in s.network.adapters.iter().enumerate() {
        if !a.connected {
            if charts_off {
                items.push(Entry {
                    kind: Kind::Network,
                    slot: i,
                    key: a.luid,
                    name: mui(a.title).to_string(),
                    lines: vec![vec![(a.alias.clone(), 0.0)]],
                    series: [0.0; POINTS],
                    second: None,
                    reference: None,
                    adapter_line: true,
                    max: 100.0,
                });
            }
            continue;
        }
        let sc = scale::NET_RATE[net_scales.get(&a.luid).and_then(|x| x.current).unwrap_or(0)];
        let f = sc.factor();
        let h = d.history.net.iter().find(|x| x.luid == a.luid);
        let recv = h.map(|x| x.recv.points()).unwrap_or([0.0; POINTS]).map(|v| v * f);
        let send = h.map(|x| x.send.points()).unwrap_or([0.0; POINTS]).map(|v| v * f);
        let (st, rt) = net_pair_text(nf, a.send_bps, a.receive_bps);
        items.push(Entry {
            kind: Kind::Network,
            slot: i,
            key: a.luid,
            name: mui(a.title).to_string(),
            lines: vec![vec![(a.alias.clone(), 0.0)], vec![(mui(34569).to_string(), 0.0), (st, 0.0), (mui(34570).to_string(), 0.0), (rt, 0.0)]],
            series: recv,
            second: Some(send),
            // A sidebar chart gets its reference line without the text (`UpdateChartData`
            // sends "" while flag 2 of +0x1d4 is set).
            reference: Some((sc.pos, String::new())),
            adapter_line: true,
            max: 100.0,
        });
    }
    items.extend(gpu_entries(&s.gpu.adapters, &d.history.gpu));
    items
}

/// AtmGpuView::AddSidebarEntry and UpdateUtilization: "GPU 0", "NPU 0" or "Media 0" by
/// hardware type (or "GPU 0 (Link 1)" for any type), the adapter name, the utilization
/// ("%.0f%%") and the temperature ("(56 °C)", "N/A" when unknown, the element hidden then
/// without feature 60017738), in display order (`GetAdapterList`: an NPU 0 above GPU 0).
fn gpu_entries(adapters: &[tm_data::gpuinfo::GpuAdapter], history: &[GpuHistory]) -> Vec<Entry> {
    let mut items = Vec::new();
    for (i, g) in adapters.iter().enumerate() {
        let h = history.iter().find(|x| x.key == g.key());
        let util = h.and_then(|x| x.utilization.0.back().copied()).unwrap_or(0.0);
        let name = match g.link {
            Some(l) => mui(41008).replacen("%d", &g.display_id.to_string(), 1).replacen("%d", &l.to_string(), 1),
            None => mui(HwStrings::of(g.hw_type).name).replace("%d", &g.display_id.to_string()),
        };
        let mut third = vec![(format!("{util:.0}%"), 0.0)];
        if g.temperature != 0 {
            third.push((mui(41042).replace("%d", &g.temperature.to_string()), 5.0));
        } else if gpu_temperature_na() {
            third.push((mui(34664).to_string(), 5.0));
        }
        items.push(Entry {
            kind: Kind::Gpu,
            slot: i,
            key: g.key(),
            name,
            lines: vec![vec![(g.name.clone(), 0.0)], third],
            series: h.map(|x| x.utilization.points()).unwrap_or([0.0; POINTS]),
            second: None,
            reference: None,
            adapter_line: true,
            max: 100.0,
        });
    }
    items
}

/// AtmGpuView::UpdateUtilization (dynamic: Utilization and the total memory, then the
/// dedicated and shared memory and the temperature, each hidden without a value), Reset (the
/// resource name) and ResetStaticContent (the title and memory labels by hardware type, static
/// rows shown when they have text; the DirectX version only for graphics adapters).
/// The GPU view's utilization and dedicated, shared and total memory texts; a memory the
/// adapter doesn't have is "".
fn gpu_values(nf: &NumberFormat, a: &tm_data::gpuinfo::GpuAdapter, h: Option<&GpuHistory>) -> [String; 4] {
    let last = |sr: Option<&Series>| sr.and_then(|x| x.0.back().copied()).unwrap_or(0.0);
    // RetrieveDashboardMetrics: the history's percentages of the caps, in MB.
    let ded_cap = a.dedicated_cap() as f64 / 1048576.0;
    let shr_cap = a.shared_system as f64 / 1048576.0;
    let ded = last(h.map(|x| &x.dedicated)) / 100.0 * ded_cap;
    let shr = last(h.map(|x| &x.shared)) / 100.0 * shr_cap;
    let pair = |used: f64, cap: f64| if cap > 0.0 { gpu_memory_pair(nf, used, cap) } else { String::new() };
    [format!("{:.0}%", last(h.map(|x| &x.utilization))), pair(ded, ded_cap), pair(shr, shr_cap), pair(ded + shr, ded_cap + shr_cap)]
}

fn gpu_details(nf: &NumberFormat, a: &tm_data::gpuinfo::GpuAdapter, h: Option<&GpuHistory>) -> Details {
    let hw = HwStrings::of(a.hw_type);
    let [util, ded, shr, total] = gpu_values(nf, a, h);
    let mut first = vec![dy(mui(41004), util)];
    if !total.is_empty() {
        first.push(dy(mui(hw.total), total));
    }
    let mut second = Vec::new();
    if !ded.is_empty() {
        second.push(dy(mui(hw.dedicated), ded));
    }
    if !shr.is_empty() {
        second.push(dy(mui(hw.shared), shr));
    }
    if a.temperature != 0 {
        second.push(dy(mui(45024), mui(41041).replace("%d", &a.temperature.to_string())));
    } else if gpu_temperature_na() {
        second.push(dy(mui(45024), mui(34664).to_string()));
    }
    let mut statics = Vec::new();
    for (label, value) in [(41001, &a.driver_version), (41002, &a.driver_date)] {
        if !value.is_empty() {
            statics.push((mui(label).to_string(), value.clone()));
        }
    }
    if a.graphics && !a.dx_version.is_empty() {
        statics.push((mui(41003).to_string(), a.dx_version.clone()));
    }
    if !a.location.is_empty() {
        statics.push((mui(41032).to_string(), a.location.clone()));
    }
    if a.hw_reserved != 0 {
        statics.push((mui(41033).to_string(), gpu_size_text(nf, a.hw_reserved)));
    }
    Details { title: mui(hw.title).into(), name: a.name.clone(), dynamic: vec![first, second], columns: true, statics, signal: None }
}

/// Feature 60017738 (on unless configured off): an unknown GPU temperature shows as "N/A";
/// without it the temperature elements are hidden.
fn gpu_temperature_na() -> bool {
    tm_sys::feature::configured_state(60017738) != tm_sys::feature::ConfiguredState::Disabled
}

/// The GPU view's strings by hardware type (0 GPU, 1 NPU or compute accelerator, 2 media
/// accelerator): `AtmGpuView`'s maps initialized at start-up (`FUN_140004460` and its
/// neighbours). The accessible descriptions (0x14053c750: 34655 "GPU activity", 45009, 45014)
/// and the sidebar chart labels (0x14053c690: 33860, 45000, 45011) wait for UI Automation.
struct HwStrings {
    /// Sidebar name, 0x14053c6d0: "GPU %d", "NPU %d", "Media %d".
    name: u32,
    /// resourceTitle, 0x14053c710: "GPU", "NPU", "Media".
    title: u32,
    /// Dedicated memory chart title and dynamic label, 0x14053c790.
    dedicated: u32,
    /// Shared memory chart title and dynamic label, 0x14053c7d0.
    shared: u32,
    /// totalMemory, 0x14053c810: "GPU Memory", "Total memory".
    total: u32,
}

impl HwStrings {
    fn of(hw_type: u32) -> Self {
        match hw_type {
            1 => HwStrings { name: 45002, title: 45001, dedicated: 45005, shared: 45006, total: 45010 },
            2 => HwStrings { name: 45013, title: 45012, dedicated: 45005, shared: 45006, total: 45010 },
            _ => HwStrings { name: 41007, title: 33877, dedicated: 41034, shared: 41035, total: 41011 },
        }
    }
}

/// `AtmGpuView::SetStaticMemoryString`: bytes as MB below 1024 MB (one decimal between 0.1 and
/// 100), then GB, TB, PB with one decimal below 100 ("16.0 GB", "334 MB").
fn gpu_size_text(nf: &NumberFormat, bytes: u64) -> String {
    let (v, digits, id) = gpu_unit(bytes as f64 / 1048576.0, [34391, 34392, 34393, 34394]);
    mui(id).replace("%s", &tm_print(nf, v, digits))
}

/// The unit `SetStaticMemoryString` and `SetMemoryUsageString` pick for a value in MB (rounded to
/// whole MB): the value in it, its decimals and the string of `ids` for it (MB, GB, TB, PB).
fn gpu_unit(mb: f64, ids: [u32; 4]) -> (f64, u32, u32) {
    let r = (mb + if mb <= 0.0 { -0.5 } else { 0.5 }) as i64 as u64;
    if r < 0x400 {
        (mb, (mb < 100.0 && mb > 0.1) as u32, ids[0])
    } else if r < 0x10_0000 {
        let v = mb / 1024.0;
        (v, (v < 100.0) as u32, ids[1])
    } else if r < 0x4000_0000 {
        let v = mb / 1048576.0;
        (v, (v < 100.0) as u32, ids[2])
    } else {
        let v = mb / 1073741824.0;
        (v, (v < 100.0) as u32, ids[3])
    }
}

/// `AtmGpuView::SetMemoryUsageString`: "used/cap" in the cap's unit ("3.6/16.0 GB"), the used
/// value with one decimal below 1.
fn gpu_memory_pair(nf: &NumberFormat, used_mb: f64, cap_mb: f64) -> String {
    let (cap, digits, id) = gpu_unit(cap_mb, [34376, 34378, 34390, 34394]);
    let used = if cap_mb > 0.0 { used_mb * cap / cap_mb } else { used_mb };
    let used_digits = if used < 1.0 { 1 } else { digits };
    fmt(mui(id), &[&tm_print(nf, used, used_digits), &tm_print(nf, cap, digits)])
}

/// A theme part drawn with DrawThemeBackground over a background colour, as DirectUI paints a
/// DTB fill, in a bitmap of `w` x `h` pixels.
fn theme_part_bitmap(gfx: &Gfx, class: windows::core::PCWSTR, part: i32, state: i32, w: i32, h: i32, bg: Rgba) -> Option<ID2D1Bitmap1> {
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::UI::Controls::DrawThemeBackground;
    unsafe {
        let theme = OpenThemeData(None, class);
        let dc = CreateCompatibleDC(None);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let out = match CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(dib) => {
                let old = SelectObject(dc, dib.into());
                let px = std::slice::from_raw_parts_mut(bits as *mut u8, (w * h * 4) as usize);
                let c = |v: f32| (v * 255.0).round() as u8;
                for p in px.chunks_exact_mut(4) {
                    p.copy_from_slice(&[c(bg.2), c(bg.1), c(bg.0), 255]);
                }
                let r = windows::Win32::Foundation::RECT { left: 0, top: 0, right: w, bottom: h };
                if !theme.is_invalid() {
                    let _ = DrawThemeBackground(theme, dc, part, state, &r, None);
                }
                let _ = GdiFlush();
                let mut copy = px.to_vec();
                for p in copy.chunks_exact_mut(4) {
                    p[3] = 255;
                }
                SelectObject(dc, old);
                let _ = DeleteObject(dib.into());
                gfx.bitmap_from_pbgra(w as u32, h as u32, &copy)
            }
            Err(_) => None,
        };
        let _ = DeleteDC(dc);
        if !theme.is_invalid() {
            let _ = CloseThemeData(theme);
        }
        out
    }
}

/// `ATM_INSTANT_VALUE_SCALE` of the network values (0x1402dc0d0): Kbps up to 999999 bits/s,
/// then Mbps and Gbps, in powers of 1000.
const NET_UNITS: [(f64, f64, u32); 3] = [(999999.0, 0.001, 32876), (999999999.0, 1e-6, 32877), (999999999999.0, 1e-9, 32878)];

/// `ChooseScaleIndexForValue`: the first unit whose limit holds the value (0 for 0).
fn unit_index(units: &[(f64, f64, u32)], v: f64) -> usize {
    if v == 0.0 {
        0
    } else {
        units.iter().position(|s| v <= s.0).unwrap_or(0)
    }
}

/// A value in a unit as `GetBestFitUnit` prints it: one decimal from 0.05 to below 100.
fn unit_number(nf: &NumberFormat, v: f64) -> String {
    tm_print(nf, v, (0.05..100.0).contains(&v) as u32)
}

/// The view's "Send" and "Receive" values: "%1!s! %2!s!" in each value's own unit.
fn net_speed_text(nf: &NumberFormat, bps: f64) -> String {
    let i = unit_index(&NET_UNITS, bps);
    fmt(mui(34563), &[&unit_number(nf, bps * NET_UNITS[i].1), mui(NET_UNITS[i].2)])
}

/// The sidebar's send and receive (`SidebarRender`, client): both in the unit of the larger,
/// the send as "%1!s! " without it and the receive as "%1!s! %2!s! ".
fn net_pair_text(nf: &NumberFormat, send: f64, recv: f64) -> (String, String) {
    let i = unit_index(&NET_UNITS, send.max(recv));
    let (f, unit) = (NET_UNITS[i].1, mui(NET_UNITS[i].2));
    (fmt(mui(34566), &[&unit_number(nf, send * f)]), fmt(mui(34567), &[&unit_number(nf, recv * f), unit]))
}

/// The adapter's receive and send histories in the original's ring slot order.
fn net_rings(d: &UiData, slot: usize, samples: u64) -> ([f64; POINTS], [f64; POINTS]) {
    let luid = d.snap.network.adapters[slot].luid;
    let h = d.history.net.iter().find(|x| x.luid == luid);
    let r = h.map(|x| x.recv.points()).unwrap_or([0.0; POINTS]);
    let s = h.map(|x| x.send.points()).unwrap_or([0.0; POINTS]);
    (scale::ring(&r, samples), scale::ring(&s, samples))
}

/// `AtmBaseView::GetAvailableSideBarTextWidth(chart width, width)` in DIPs: the sidebar's 218
/// DIPs in pixels (in the summary view the resize's width), less 96 / dpi x 10 (pixels, as
/// written), the 60 DIP chart and 40, at least 40.
fn sidebar_text_width(scale: f32, width: Option<i32>) -> f32 {
    let base = width.unwrap_or((scale * 218.0) as i32);
    let w = base - ((1.0 / scale) * 10.0) as i32 - (60.0 * scale).round() as i32 - 40;
    w.max(40) as f32 / scale
}

/// The "Signal strength:" icon: Taskmgr.exe's icon 30658 + bars at the small icon size
/// (`CAdapter::GetWirelessBarsIcon`), drawn with `DrawIconEx` over the page background as
/// DirectUI paints an icon element. Returns the bitmap and its size in pixels.
fn signal_icon(gfx: &Gfx, bars: u8, dpi: u32, bg: Rgba) -> Option<(ID2D1Bitmap1, i32)> {
    use windows::core::PCWSTR;
    use windows::Win32::Graphics::Gdi::*;
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::{LoadLibraryExW, LOAD_LIBRARY_AS_DATAFILE, LOAD_LIBRARY_AS_IMAGE_RESOURCE};
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    use windows::Win32::UI::HiDpi::GetSystemMetricsForDpi;
    use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, DrawIconEx, LoadImageW, DI_NORMAL, HICON, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXSMICON};
    unsafe {
        let mut dir = [0u16; 260];
        let n = GetSystemDirectoryW(Some(&mut dir)) as usize;
        let mut path: Vec<u16> = dir[..n].to_vec();
        path.extend("\\Taskmgr.exe\0".encode_utf16());
        let m = LoadLibraryExW(PCWSTR(path.as_ptr()), None, LOAD_LIBRARY_AS_DATAFILE | LOAD_LIBRARY_AS_IMAGE_RESOURCE).ok()?;
        let cx = GetSystemMetricsForDpi(SM_CXSMICON, dpi);
        let icon = LoadImageW(Some(m.into()), PCWSTR((30658 + bars as usize) as *const u16), IMAGE_ICON, cx, cx, LR_DEFAULTCOLOR);
        let _ = FreeLibrary(m);
        let icon = HICON(icon.ok()?.0);
        let dc = CreateCompatibleDC(None);
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: cx, biHeight: -cx, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut bits = std::ptr::null_mut();
        let out = match CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(dib) => {
                let old = SelectObject(dc, dib.into());
                let px = std::slice::from_raw_parts_mut(bits as *mut u8, (cx * cx * 4) as usize);
                let c = |v: f32| (v * 255.0).round() as u8;
                for p in px.chunks_exact_mut(4) {
                    p.copy_from_slice(&[c(bg.2), c(bg.1), c(bg.0), 255]);
                }
                let _ = DrawIconEx(dc, 0, 0, icon, cx, cx, 0, None, DI_NORMAL);
                let _ = GdiFlush();
                let mut copy = px.to_vec();
                for p in copy.chunks_exact_mut(4) {
                    p[3] = 255;
                }
                SelectObject(dc, old);
                let _ = DeleteObject(dib.into());
                gfx.bitmap_from_pbgra(cx as u32, cx as u32, &copy).map(|b| (b, cx))
            }
            Err(_) => None,
        };
        let _ = DeleteDC(dc);
        let _ = DestroyIcon(icon);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The sidebar's Tab order as observed on the original with UI Automation focus tracking:
    /// CPU, Memory and the disks form one group, the network adapters another, the GPUs a
    /// third; Tab stops at the end of the first two, goes on from the last GPU to chartInfo,
    /// Shift+Tab leaves from CPU and stops at the start of the other groups.
    #[test]
    fn sidebar_tab_order() {
        // CPU, Memory, 4 disks, 2 adapters, 2 GPUs
        let g = [0u8, 0, 0, 0, 0, 0, 1, 1, 2, 2];
        assert_eq!(sidebar_tab(&g, 0, false), SidebarTab::Entry(1));
        assert_eq!(sidebar_tab(&g, 4, false), SidebarTab::Entry(5));
        assert_eq!(sidebar_tab(&g, 5, false), SidebarTab::Stay);
        assert_eq!(sidebar_tab(&g, 6, false), SidebarTab::Entry(7));
        assert_eq!(sidebar_tab(&g, 7, false), SidebarTab::Stay);
        assert_eq!(sidebar_tab(&g, 8, false), SidebarTab::Entry(9));
        assert_eq!(sidebar_tab(&g, 9, false), SidebarTab::Chart);
        assert_eq!(sidebar_tab(&g, 2, true), SidebarTab::Entry(1));
        assert_eq!(sidebar_tab(&g, 0, true), SidebarTab::Leave);
        assert_eq!(sidebar_tab(&g, 7, true), SidebarTab::Entry(6));
        assert_eq!(sidebar_tab(&g, 6, true), SidebarTab::Stay);
        assert_eq!(sidebar_tab(&g, 8, true), SidebarTab::Stay);
    }

    /// Automation ids of the views' dynamic and static rows, by their labels.
    #[test]
    fn element_ids() {
        assert_eq!(dyn_ids(Kind::Cpu, mui(34270)), ("", "cpuUsage", "", false));
        assert_eq!(dyn_ids(Kind::Disk, mui(34458)), ("", "disk_write", "diskWriteLegend", false));
        assert_eq!(dyn_ids(Kind::Network, mui(34562)), ("", "netSend", "netSendLegend", false));
        assert_eq!(dyn_ids(Kind::Gpu, mui(41011)), ("totalMemory", "memValue", "", true));
        assert_eq!(static_ids(mui(34250)), ("maxspeed_label", "maxspeed"));
        assert_eq!(static_ids(mui(34350)), ("slot_used_Label", "slot_used"));
        assert_eq!(static_ids(mui(34554)), ("netname_Label", "netname"));
        assert_eq!(static_ids(mui(41033)), ("gpuhwreservedmem_label", "gpuhwreservedmem"));
    }

    #[test]
    fn dimensions() {
        assert_eq!(dimension(20), (4, 5));
        assert_eq!(dimension(16), (4, 4));
        assert_eq!(dimension(12), (3, 4));
        assert_eq!(dimension(32), (4, 8));
    }

    /// A simulated NPU beside the GPU, in `GetAdapterList` order (NPU 0 above GPU 0): the
    /// entries are named by hardware type, the view's title and memory labels come from the
    /// NPU's string maps, and the GPU's stay as they were.
    #[test]
    fn npu_names_and_labels() {
        use tm_data::gpuinfo::GpuAdapter;
        let gib = 1u64 << 30;
        let npu = GpuAdapter { luid: 0xB000, hw_type: 1, compute_only: true, name: "NPU device".into(), dedicated_system: 0, shared_system: 8 * gib, ..Default::default() };
        let gpu = GpuAdapter { luid: 0xA000, name: "GPU device".into(), dedicated_adapter: 16 * gib, shared_system: 32 * gib, temperature: 50, ..Default::default() };
        let media = GpuAdapter { luid: 0xC000, hw_type: 2, display_id: 0, ..Default::default() };
        let linked = GpuAdapter { luid: 0xD000, hw_type: 1, display_id: 1, link: Some(1), ..Default::default() };
        let e = gpu_entries(&[npu.clone(), gpu.clone(), media.clone(), linked], &[]);
        let names: Vec<&str> = e.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["NPU 0", "GPU 0", "Media 0", "GPU 1 (Link 1)"]);
        assert_eq!(e[0].lines[0][0].0, "NPU device");
        let nf = NumberFormat::from_user_locale();
        let labels = |d: &Details| d.dynamic.iter().flatten().map(|x| x.0.clone()).collect::<Vec<_>>();
        let n = gpu_details(&nf, &npu, None);
        assert_eq!(n.title, "NPU");
        // No dedicated memory: only the shared memory row and chart, under the NPU's labels.
        assert_eq!(labels(&n)[..3], ["Utilization", "Total memory", "Shared memory"]);
        let g = gpu_details(&nf, &gpu, None);
        assert_eq!(g.title, "GPU");
        assert_eq!(labels(&g)[..4], ["Utilization", "GPU Memory", "Dedicated GPU memory", "Shared GPU memory"]);
        assert_eq!(gpu_details(&nf, &media, None).title, "Media");
        assert_eq!(mui(HwStrings::of(1).dedicated), "Dedicated memory");
        assert_eq!(mui(HwStrings::of(2).name), "Media %d");
    }

    /// The heat map as measured on the original at 1029 x 1032 (cpuHeatGrid 702 x 674): 17
    /// columns of 41-42 px in 4 rows of 168 for 64 processors, 9 columns in 8 rows with kernel
    /// times.
    #[test]
    fn heat_map_layout() {
        assert_eq!(heat_block_width(96, false), 40);
        assert_eq!(heat_block_width(96, true), 75);
        assert_eq!(heat_block_width(120, false), 50);
        assert_eq!(heat_block_width(168, true), 105);
        let (cols, rows, cells) = heat_cells(64, 702.0, 674.0, 40.0);
        assert_eq!((cols, rows), (17, 4));
        let lefts: Vec<f32> = cells[..17].iter().map(|c| 289.0 + c[0]).collect();
        assert_eq!(lefts, [289.0, 330.0, 371.0, 412.0, 453.0, 494.0, 536.0, 577.0, 618.0, 659.0, 700.0, 741.0, 783.0, 824.0, 865.0, 906.0, 947.0]);
        assert_eq!(cells[16][2], 700.0);
        assert_eq!(cells.iter().step_by(17).map(|c| 174.0 + c[1]).collect::<Vec<_>>(), [174.0, 342.0, 510.0, 678.0]);
        let (cols, rows, cells) = heat_cells(64, 702.0, 674.0, 75.0);
        assert_eq!((cols, rows), (9, 8));
        assert_eq!(cells[..4].iter().map(|c| 289.0 + c[0]).collect::<Vec<_>>(), [289.0, 366.0, 444.0, 522.0]);
        assert_eq!([heat_percent(0.4), heat_percent(0.5), heat_percent(100.7), heat_percent(-3.0)], [0, 1, 100, 0]);
        assert_eq!([0, 1, 20, 21, 40, 41, 60, 61, 80, 81, 100].map(heat_block_level), [0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5]);
    }

    #[test]
    fn cpu_modes_and_tips() {
        assert_eq!(CpuMode::from_setting(Some(3)), CpuMode::HeatMap);
        assert_eq!(CpuMode::HeatMap.initial(64, 1), CpuMode::HeatMap);
        assert_eq!(CpuMode::HeatMap.initial(20, 1), CpuMode::Logical);
        assert_eq!(CpuMode::HeatMap.initial(1, 1), CpuMode::Overall);
        assert_eq!(CpuMode::Logical.initial(64, 1), CpuMode::Overall);
        assert_eq!(CpuMode::Numa.initial(20, 1), CpuMode::Overall);
        assert_eq!(CpuMode::Numa.initial(20, 2), CpuMode::Numa);
        let cpu = |n: &str, parked: bool| (n.to_string(), 0.0, 0.0, parked);
        assert_eq!(cpu_tip(&cpu("0,3", false), 1, false), "CPU 3");
        assert_eq!(cpu_tip(&cpu("0,3", true), 1, false), "CPU 3 - Parked");
        assert_eq!(cpu_tip(&cpu("1,3", false), 2, false), "CPU 3 (Node 1)");
        assert_eq!(cpu_tip(&cpu("1", false), 2, true), "NUMA node 1");
        assert_eq!(dimension(2), (1, 2));
    }

    #[test]
    fn copy_report_format() {
        // FormatTitle, FormatTable (a blank line before the first dynamic row) and OnCopy's
        // closing line, as the original's CPU report.
        let mut r = Report::default();
        r.title("CPU", Some("13th Gen"));
        r.row("Base speed:", "3.50 GHz", false);
        r.row("Utilization", "20%", true);
        let s = String::from_utf16(&r.finish().unwrap()).unwrap();
        assert_eq!(s, "CPU\r\n\r\n\t13th Gen\r\n\r\n\tBase speed:\t3.50 GHz\r\n\r\n\tUtilization\t20%\r\n\r\n");
        // A row is cut at 127 characters (its 128-character buffer), the report at 1023; a report
        // with no room for the closing line copies nothing.
        let mut r = Report::default();
        r.title("T", None);
        r.row(&"x".repeat(200), "v", false);
        assert_eq!(r.buf.len(), "T\r\n\r\n".len() + 127);
        for _ in 0..10 {
            r.row(&"y".repeat(120), "", false);
        }
        assert_eq!(r.buf.len(), 1023);
        assert!(r.finish().is_none());
    }

    #[test]
    fn hidden_graphs_and_summary_geometry() {
        let e = |lines: usize| Entry {
            kind: Kind::Disk,
            slot: 0,
            key: 0,
            name: String::new(),
            lines: vec![Vec::new(); lines],
            series: [0.0; POINTS],
            second: None,
            reference: None,
            adapter_line: false,
            max: 100.0,
        };
        // Measured: 60/66 px with charts, 51/66 with dots.
        assert_eq!((entry_h(&e(1), false), entry_h(&e(2), false)), (60.0, 66.0));
        assert_eq!((entry_h(&e(1), true), entry_h(&e(2), true)), (51.0, 66.0));
        // Adapter names: 108 px normally, the client width's share in the summary view (268 px
        // client: 158).
        assert_eq!(sidebar_text_width(1.0, None), 108.0);
        assert_eq!(sidebar_text_width(1.0, Some(268)), 158.0);
        assert_eq!(dot_id(Kind::Cpu, false, Mode::Dark), 31229);
        assert_eq!(dot_id(Kind::Network, true, Mode::Light), 31240);
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_MULTITHREADED);
        }
        assert!(png_resource(31229).and_then(|p| decode_png(&p)).is_some_and(|(w, h, _)| (w, h) == (16, 16)));
    }

    #[test]
    fn cpu_static_rows() {
        let base = CpuStatic { max_mhz: 3500, sockets: 1, cores: 14, logical: 20, l1: 1228800, l2: 20 << 20, l3: 24 << 20, nodes: 1, ..Default::default() };
        let rows = |st: &CpuStatic| cpu_statics(st).into_iter().map(|(l, v)| format!("{l} {v}")).collect::<Vec<_>>();
        // This machine: the root partition, which sees every processor.
        let root = CpuStatic { status: 2, hypervisor: Some((20, 14)), ..base.clone() };
        assert_eq!(rows(&root), ["Base speed: 3.50 GHz", "Sockets: 1", "Cores: 14", "Logical processors: 20", "Virtualization: Enabled", "L1 cache: 1.2 MB", "L2 cache: 20.0 MB", "L3 cache: 24.0 MB"]);
        // A root partition limited to 4 processors (minroot).
        let minroot = CpuStatic { status: 2, logical: 4, cores: 4, hypervisor: Some((20, 14)), ..base.clone() };
        assert_eq!(rows(&minroot)[2..5], ["Cores: 14", "Logical processors: 20", "Host logical processors: 4"]);
        let guest = CpuStatic { status: 1, logical: 8, ..base.clone() };
        assert_eq!(rows(&guest), ["Base speed: 3.50 GHz", "Sockets: 1", "Virtual processors: 8", "Virtual machine: Yes", "L1 cache: N/A"]);
        let off = CpuStatic { status: 5, virtualization: tm_data::cpuinfo::Virtualization::of_status(5), l3: 0, ..base.clone() };
        assert_eq!(rows(&off)[4..], ["Virtualization: Disabled", "Hyper-V support: Yes", "L1 cache: 1.2 MB", "L2 cache: 20.0 MB"]);
        assert_eq!(tm_data::cpuinfo::Virtualization::of_status(4), tm_data::cpuinfo::Virtualization::Disabled);
    }

    #[test]
    fn values() {
        let gib = |v: f64| (v * 1073741824.0) as u64;
        assert_eq!(bytes_text(gib(25.0)), "25.0 GB");
        assert_eq!(bytes_text(216 * 1048576), "216 MB");
        assert_eq!(bytes_text(gib(150.0)), "150 GB");
        assert_eq!(pair_text(gib(37.8), gib(67.8)), "37.8/67.8 GB");
        assert_eq!(pair_text(gib(0.5), gib(2.0)), "0.5/2.0 GB");
        assert_eq!(memory_type_name(0x22), "DDR5");
        assert_eq!(form_factor_name(9), "DIMM");
    }
}
