//! First-pass tree grid for the Processes and Details pages, drawn with Direct2D into a
//! composition surface behind a transparent XAML ScrollViewer (which supplies scroll bars,
//! wheel and touch scrolling, and pointer input). Column ids, headers, default widths,
//! alignment and the heat map come from columns.md; geometry was measured on screenshots of
//! the real app at 100 % (re\shots). Column resizing, sorting, the column chooser and UI
//! Automation providers are phase 3.

use crate::data::UiData;
use crate::gfx::{rect, utf16, Gfx, IconCache, Surface};
use crate::theme::{heat_level, Palette, Rgba};
use std::collections::{HashMap, HashSet};
use tm_model::views::{Row, RowKind};
use tm_xaml::Windows::UI::Xaml::Controls::{Canvas, ScrollViewer};
use tm_xaml::Windows::UI::Xaml::FrameworkElement;
use windows::core::Result;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Vector2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GridKind {
    Processes,
    Details,
}

#[derive(Clone, Debug)]
pub struct Column {
    /// Key into `Row::cells` (tm-model column id).
    pub id: &'static str,
    pub header: String,
    /// Width in DIPs at 100 % (DirectUI rp or LVCOLUMN cx). 0 = takes the remaining width.
    pub width: f32,
    pub right: bool,
    pub heat: bool,
}

/// Processes defaults (`g_TmDefaultSettingsWithNPU`, shown columns): Name 234, Status 120,
/// CPU/Memory/Disk/Network 73 rp, heat-mapped and right aligned.
fn processes_columns() -> Vec<Column> {
    let c = |id, hdr: u32, width, right, heat| Column { id, header: tm_res::mui(hdr).to_string(), width, right, heat };
    vec![
        c("Name", 37001, 234.0, false, false),
        c("Status", 37004, 120.0, false, false),
        c("CPU", 37008, 73.0, true, true),
        c("Memory", 37009, 73.0, true, true),
        c("Disk", 37010, 73.0, true, true),
        c("Network", 37011, 73.0, true, true),
    ]
}

/// Details defaults: mask 0x1200000409D with LVCOLUMN cx widths and formats (columns.md 5).
/// Description has cx 0, so it takes the remaining width.
fn details_columns() -> Vec<Column> {
    let c = |id, hdr: u32, width, right| Column { id, header: tm_res::mui(hdr).to_string(), width, right, heat: false };
    vec![
        c("Name", 32003, 145.0, false),
        c("PID", 32004, 50.0, false),
        c("Status", 32035, 100.0, false),
        c("User name", 32005, 80.0, false),
        c("CPU", 32007, 40.0, true),
        c("Memory (active private working set)", 32013, 80.0, true),
        c("Architecture", 32054, 60.0, false),
        c("Description", 32038, 0.0, false),
    ]
}

struct Geometry {
    header_h: f32,
    row_h: f32,
    /// Name column: chevron, icon and text offsets from the column's left edge.
    chevron_x: f32,
    icon_x: f32,
    text_x: f32,
    indent: f32,
    pad: f32,
    font: f32,
}

const PROCESSES_GEOMETRY: Geometry = Geometry { header_h: 50.0, row_h: 28.0, chevron_x: 20.0, icon_x: 37.0, text_x: 59.0, indent: 22.0, pad: 6.0, font: 12.0 };
const DETAILS_GEOMETRY: Geometry = Geometry { header_h: 32.0, row_h: 24.0, chevron_x: 0.0, icon_x: 8.0, text_x: 30.0, indent: 0.0, pad: 7.0, font: 12.0 };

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
    cells: Vec<String>,
    /// Heat value per column; NaN = no tint.
    heat: Vec<f64>,
    icon: Option<String>,
    efficiency: bool,
    pid: Option<u32>,
}

pub struct Grid {
    pub kind: GridKind,
    geo: &'static Geometry,
    columns: Vec<Column>,
    surface: Surface,
    scroller: ScrollViewer,
    content: Canvas,
    empty_state: FrameworkElement,
    rows: Vec<VRow>,
    header_totals: HashMap<&'static str, String>,
    expanded: HashSet<String>,
    selected: Option<String>,
    hover: Option<usize>,
    grouped: bool,
    filter: String,
    data: Option<std::sync::Arc<UiData>>,
    scroll_x: f32,
    scroll_y: f32,
    extent: (f32, f32),
    text: Vec<u16>,
    dirty: bool,
}

impl Grid {
    pub fn new(gfx: &Gfx, page: &FrameworkElement, kind: GridKind) -> Result<Self> {
        let find = |n: &str| page.FindName(&windows::core::HSTRING::from(n));
        let host: FrameworkElement = windows::core::Interface::cast(&find("GridHost")?)?;
        let scroller: ScrollViewer = windows::core::Interface::cast(&find("Scroller")?)?;
        let content: Canvas = windows::core::Interface::cast(&find("ScrollContent")?)?;
        let empty_state: FrameworkElement = windows::core::Interface::cast(&find("EmptyState")?)?;
        let geo = if kind == GridKind::Processes { &PROCESSES_GEOMETRY } else { &DETAILS_GEOMETRY };
        let sfe: FrameworkElement = windows::core::Interface::cast(&scroller)?;
        sfe.SetMargin(tm_xaml::Windows::UI::Xaml::Thickness { Left: 0.0, Top: geo.header_h as f64 + 1.0, Right: 0.0, Bottom: 0.0 })?;
        let surface = Surface::new(gfx, &host)?;
        Ok(Grid {
            kind,
            geo,
            columns: if kind == GridKind::Processes { processes_columns() } else { details_columns() },
            surface,
            scroller,
            content,
            empty_state,
            rows: Vec::new(),
            header_totals: HashMap::new(),
            expanded: HashSet::new(),
            selected: None,
            hover: None,
            grouped: true,
            filter: String::new(),
            data: None,
            scroll_x: 0.0,
            scroll_y: 0.0,
            extent: (0.0, 0.0),
            text: Vec::with_capacity(128),
            dirty: true,
        })
    }

    pub fn scroller(&self) -> &ScrollViewer {
        &self.scroller
    }

    pub fn content(&self) -> &Canvas {
        &self.content
    }

    pub fn set_data(&mut self, data: std::sync::Arc<UiData>) {
        self.data = Some(data);
        self.rebuild();
    }

    pub fn set_filter(&mut self, f: &str) {
        if self.filter != f {
            self.filter = f.to_string();
            self.rebuild();
        }
    }

    pub fn set_grouped(&mut self, g: bool) {
        if self.grouped != g {
            self.grouped = g;
            self.rebuild();
        }
    }

    pub fn grouped(&self) -> bool {
        self.grouped
    }

    pub fn expand_all(&mut self, expand: bool) {
        if expand {
            for r in &self.rows {
                if r.expandable {
                    self.expanded.insert(r.key.clone());
                }
            }
            // Rows hidden under collapsed parents are not in `rows`; take them from the data.
            if let Some(d) = self.data.clone() {
                for s in &d.processes.sections {
                    let mut i = 0;
                    while i < s.rows.len() {
                        if s.rows.get(i + 1).is_some_and(|n| n.depth > s.rows[i].depth) {
                            self.expanded.insert(row_key(&s.rows[i]));
                        }
                        i += 1;
                    }
                }
            }
        } else {
            self.expanded.clear();
        }
        self.rebuild();
    }

    pub fn needs_redraw(&self) -> bool {
        self.dirty
    }

    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    /// The selected process row's PID, if any.
    pub fn selected_pid(&self) -> Option<u32> {
        let key = self.selected.as_ref()?;
        self.rows.iter().find(|r| &r.key == key).and_then(|r| r.pid)
    }

    pub fn has_selection(&self) -> bool {
        self.selected.as_ref().is_some_and(|k| self.rows.iter().any(|r| &r.key == k && r.kind == VKind::Item))
    }

    /// The selected row is a process or group row (End task applies).
    pub fn selection_is_process(&self) -> bool {
        self.selected.as_ref().is_some_and(|k| self.rows.iter().any(|r| &r.key == k && matches!(r.row_kind, RowKind::Process | RowKind::Group)))
    }

    fn rebuild(&mut self) {
        let Some(data) = self.data.clone() else { return };
        self.header_totals.clear();
        for (k, c) in &data.processes.headers {
            self.header_totals.insert(*k, c.text.clone());
        }
        let needle = self.filter.trim().to_lowercase();
        let ctx = HeatCtx::new(&data);
        let paths: HashMap<u32, &str> = data.snap.processes.iter().map(|p| (p.pid, p.info.image_path.as_str())).collect();
        let mut out = Vec::with_capacity(512);
        match self.kind {
            GridKind::Processes => {
                for sec in &data.processes.sections {
                    let items = top_items(&sec.rows);
                    let mut sec_rows = Vec::new();
                    let mut sorted = items;
                    sorted.sort_by_key(|(r, _)| name_of(r).to_lowercase());
                    for (top, children) in sorted {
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
                        sec_rows.push(self.vrow(top, key, 0, expandable, expanded, &ctx, &paths));
                        if expanded {
                            let mut kids = child_match;
                            kids.sort_by_key(|r| name_of(r).to_lowercase());
                            for c in kids {
                                let k = row_key(c);
                                sec_rows.push(self.vrow(c, k, 1, false, false, &ctx, &paths));
                            }
                        }
                    }
                    if self.grouped {
                        let n = sec_rows.iter().filter(|r| r.depth == 0).count();
                        if n == 0 {
                            continue;
                        }
                        let mut cells = vec![String::new(); self.columns.len()];
                        cells[0] = format!("{} ({})", sec.group, n);
                        out.push(VRow {
                            key: format!("h:{}", sec.group),
                            kind: VKind::Section,
                            row_kind: RowKind::Group,
                            depth: 0,
                            expandable: false,
                            expanded: false,
                            cells,
                            heat: vec![f64::NAN; self.columns.len()],
                            icon: None,
                            efficiency: false,
                            pid: None,
                        });
                    }
                    out.extend(sec_rows);
                }
                if !self.grouped {
                    // Flat list: one name-sorted list of the top-level items with their children.
                    let mut blocks: Vec<Vec<VRow>> = Vec::new();
                    for r in out.drain(..) {
                        if r.depth == 0 {
                            blocks.push(vec![r]);
                        } else if let Some(b) = blocks.last_mut() {
                            b.push(r);
                        }
                    }
                    blocks.sort_by_key(|b| b[0].cells[0].to_lowercase());
                    out = blocks.into_iter().flatten().collect();
                }
            }
            GridKind::Details => {
                let mut rows: Vec<&Row> = data.details.iter().filter(|r| needle.is_empty() || matches(r, &needle)).collect();
                rows.sort_by_key(|r| name_of(r).to_lowercase());
                for r in rows {
                    let k = row_key(r);
                    out.push(self.vrow(r, k, 0, false, false, &ctx, &paths));
                }
            }
        }
        self.rows = out;
        let _ = self.empty_state.SetVisibility(if self.rows.is_empty() && !needle.is_empty() {
            tm_xaml::Windows::UI::Xaml::Visibility::Visible
        } else {
            tm_xaml::Windows::UI::Xaml::Visibility::Collapsed
        });
        self.hover = None;
        self.update_extent();
        self.dirty = true;
    }

    #[allow(clippy::too_many_arguments)]
    fn vrow(&self, r: &Row, key: String, depth: u8, expandable: bool, expanded: bool, ctx: &HeatCtx, paths: &HashMap<u32, &str>) -> VRow {
        let cells: Vec<String> = self.columns.iter().map(|c| r.cells.get(c.id).map(|x| x.text.clone()).unwrap_or_default()).collect();
        let heat: Vec<f64> = self
            .columns
            .iter()
            .map(|c| if c.heat && !matches!(r.kind, RowKind::Window | RowKind::Service) { ctx.heat(c.id, r) } else { f64::NAN })
            .collect();
        let icon_pid = match r.kind {
            RowKind::Group => r.members.first().copied(),
            _ => r.pid,
        };
        let icon = icon_pid.and_then(|p| paths.get(&p).map(|s| s.to_string()));
        let efficiency = r.cells.get("Status").is_some_and(|c| c.text == tm_res::mui(36016));
        VRow { key, kind: VKind::Item, row_kind: r.kind, depth, expandable, expanded, cells, heat, icon, efficiency, pid: r.pid }
    }

    fn column_widths(&self, view_w: f32) -> Vec<f32> {
        let fixed: f32 = self.columns.iter().map(|c| c.width).sum();
        self.columns
            .iter()
            .map(|c| if c.width > 0.0 { c.width } else { (view_w - fixed).max(100.0) })
            .collect()
    }

    fn update_extent(&mut self) {
        let (w, _) = self.surface.size();
        // Rows are highlighted and clickable across the whole viewport, so the hit-test canvas
        // is at least as wide as the view.
        let total_w: f32 = (self.column_widths(w).iter().sum::<f32>() + 1.0).max(w);
        let total_h = self.rows.len() as f32 * self.geo.row_h;
        if (total_w, total_h) != self.extent {
            self.extent = (total_w, total_h);
            let fe: FrameworkElement = windows::core::Interface::cast(&self.content).unwrap();
            let _ = fe.SetWidth(total_w as f64);
            let _ = fe.SetHeight(total_h as f64);
        }
    }

    /// Reads the ScrollViewer offsets; returns true when they changed.
    pub fn sync_scroll(&mut self) -> bool {
        let x = self.scroller.HorizontalOffset().unwrap_or(0.0) as f32;
        let y = self.scroller.VerticalOffset().unwrap_or(0.0) as f32;
        if x != self.scroll_x || y != self.scroll_y {
            self.scroll_x = x;
            self.scroll_y = y;
            self.dirty = true;
            return true;
        }
        false
    }

    pub fn on_resize(&mut self) {
        self.update_extent();
        self.dirty = true;
    }

    fn row_at(&self, content_y: f32) -> Option<usize> {
        if content_y < 0.0 {
            return None;
        }
        let i = (content_y / self.geo.row_h) as usize;
        (i < self.rows.len()).then_some(i)
    }

    /// Pointer position in ScrollContent coordinates (already includes the scroll offset).
    pub fn pointer_moved(&mut self, _x: f32, y: f32) {
        let h = self.row_at(y);
        if h != self.hover {
            self.hover = h;
            self.dirty = true;
        }
    }

    pub fn pointer_exited(&mut self) {
        if self.hover.is_some() {
            self.hover = None;
            self.dirty = true;
        }
    }

    /// Selects the row, or toggles it when the chevron was hit. Returns true if the
    /// selection changed.
    pub fn pointer_pressed(&mut self, x: f32, y: f32) -> bool {
        let Some(i) = self.row_at(y) else { return false };
        let r = &self.rows[i];
        if r.kind == VKind::Section {
            return false;
        }
        let chevron_hit = r.expandable && x < self.geo.icon_x;
        if chevron_hit {
            self.toggle(i);
            return false;
        }
        let changed = self.selected.as_deref() != Some(&r.key);
        self.selected = Some(r.key.clone());
        self.dirty = true;
        changed
    }

    pub fn double_tapped(&mut self, _x: f32, y: f32) {
        if let Some(i) = self.row_at(y) {
            if self.rows[i].expandable {
                self.toggle(i);
            }
        }
    }

    fn toggle(&mut self, i: usize) {
        let key = self.rows[i].key.clone();
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
        self.rebuild();
    }

    /// Up/Down move the selection, Right/Left expand/collapse. Returns true if handled.
    pub fn key(&mut self, vk: u16) -> bool {
        use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_END, VK_HOME, VK_LEFT, VK_NEXT, VK_PRIOR, VK_RIGHT, VK_UP};
        if self.rows.is_empty() {
            return false;
        }
        let cur = self.selected.as_ref().and_then(|k| self.rows.iter().position(|r| &r.key == k));
        let page = ((self.surface.size().1 - self.geo.header_h) / self.geo.row_h).max(1.0) as isize;
        let target: isize = match windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk) {
            VK_DOWN => cur.map(|c| c as isize + 1).unwrap_or(0),
            VK_UP => cur.map(|c| c as isize - 1).unwrap_or(0),
            VK_NEXT => cur.map(|c| c as isize + page).unwrap_or(0),
            VK_PRIOR => cur.map(|c| c as isize - page).unwrap_or(0),
            VK_HOME => 0,
            VK_END => self.rows.len() as isize - 1,
            VK_RIGHT | VK_LEFT => {
                let Some(c) = cur else { return true };
                let want = vk == VK_RIGHT.0;
                if self.rows[c].expandable && self.rows[c].expanded != want {
                    self.toggle(c);
                    return true;
                }
                // Left on a child row moves the selection to its parent row.
                let d = self.rows[c].depth;
                if want || d == 0 {
                    return true;
                }
                match self.rows[..c].iter().rposition(|r| r.depth < d) {
                    Some(p) => p as isize,
                    None => return true,
                }
            }
            _ => return false,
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
        self.selected = Some(self.rows[t].key.clone());
        self.ensure_visible(t);
        self.dirty = true;
        true
    }

    fn ensure_visible(&mut self, i: usize) {
        let top = i as f32 * self.geo.row_h;
        let view_h = self.surface.size().1 - self.geo.header_h - 1.0;
        let target = if top < self.scroll_y {
            Some(top)
        } else if top + self.geo.row_h > self.scroll_y + view_h {
            Some(top + self.geo.row_h - view_h)
        } else {
            None
        };
        if let Some(y) = target {
            let v = windows::Foundation::PropertyValue::CreateDouble(y as f64)
                .ok()
                .and_then(|v| windows::core::Interface::cast::<windows::Foundation::IReference<f64>>(&v).ok());
            let _ = self.scroller.ChangeViewWithOptionalAnimation(None, v.as_ref(), None, true);
        }
    }

    pub fn render(&mut self, gfx: &Gfx, pal: &Palette, icons: &mut IconCache) -> Result<()> {
        self.dirty = false;
        let scale = self.surface.scale;
        let mut text = std::mem::take(&mut self.text);
        let rows = &self.rows;
        let columns = &self.columns;
        let geo = self.geo;
        let (sx, sy) = (self.scroll_x, self.scroll_y);
        let hover = self.hover;
        let selected = self.selected.clone();
        let totals = &self.header_totals;
        let kind = self.kind;
        let icon_px = (16.0 * scale).round() as u32;
        let widths_holder = std::cell::RefCell::new(Vec::new());
        let res = self.surface.draw(gfx, |dc, w, h| unsafe {
            let widths = {
                let fixed: f32 = columns.iter().map(|c| c.width).sum();
                columns.iter().map(|c| if c.width > 0.0 { c.width } else { (w - fixed).max(100.0) }).collect::<Vec<f32>>()
            };
            *widths_holder.borrow_mut() = widths.clone();
            dc.Clear(Some(&pal.background.d2d()));
            let brush = dc.CreateSolidColorBrush(&pal.text.d2d(), None)?;
            let set = |c: Rgba| brush.SetColor(&c.d2d());
            let f_left = gfx.format(geo.font, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, true);
            let f_right = gfx.format(geo.font, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, true);
            let f_section = gfx.format(14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, true);
            let f_total = gfx.format(16.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, false);
            let f_glyph = gfx.icon_format(10.0);
            let f_leaf = gfx.icon_format(14.0);

            // Column x positions in content space.
            let mut xs = Vec::with_capacity(columns.len() + 1);
            let mut x = 0.0f32;
            for wcol in &widths {
                xs.push(x);
                x += wcol;
            }
            xs.push(x);

            // Rows.
            let top = geo.header_h + 1.0;
            dc.PushAxisAlignedClip(&rect(0.0, top, w, h), D2D1_ANTIALIAS_MODE_ALIASED);
            let first = (sy / geo.row_h).floor().max(0.0) as usize;
            let visible = ((h - top) / geo.row_h).ceil() as usize + 1;
            for i in first..(first + visible).min(rows.len()) {
                let r = &rows[i];
                let y = top + i as f32 * geo.row_h - sy;
                let row_rect = rect(0.0, y, w, y + geo.row_h);
                // Text sits 1 px above the row centre (observed).
                let (ty, tb) = (y - 1.0, y + geo.row_h - 1.0);
                // Heat cells first, then the hover/selection overlay over the whole row.
                for (ci, _) in columns.iter().enumerate() {
                    let v = r.heat[ci];
                    if v.is_nan() {
                        continue;
                    }
                    let lvl = heat_level(v, columns[ci].id == "Memory");
                    set(pal.heat[lvl]);
                    dc.FillRectangle(&rect(xs[ci] - sx, y, xs[ci + 1] - sx, y + geo.row_h), &brush);
                }
                if selected.as_deref() == Some(r.key.as_str()) {
                    set(pal.row_selected);
                    dc.FillRectangle(&row_rect, &brush);
                } else if hover == Some(i) && r.kind == VKind::Item {
                    set(pal.row_hover);
                    dc.FillRectangle(&row_rect, &brush);
                }
                if r.kind == VKind::Section {
                    set(pal.text);
                    utf16(&r.cells[0], &mut text);
                    dc.DrawText(&text, &f_section, &rect(17.0 - sx, y, w, y + geo.row_h), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    continue;
                }
                for (ci, col) in columns.iter().enumerate() {
                    let (l, rr) = (xs[ci] - sx, xs[ci + 1] - sx);
                    if rr < 0.0 || l > w {
                        continue;
                    }
                    let s = &r.cells[ci];
                    if ci == 0 && kind == GridKind::Processes {
                        let indent = r.depth as f32 * geo.indent;
                        if r.expandable {
                            set(pal.chevron);
                            utf16(if r.expanded { "\u{E70D}" } else { "\u{E76C}" }, &mut text);
                            let cx = l + geo.chevron_x + indent;
                            dc.DrawText(&text, &f_glyph, &rect(cx - 6.0, y, cx + 12.0, y + geo.row_h), &brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                        }
                        if let Some(path) = r.icon.as_deref() {
                            if let Some(bmp) = icons.get(if r.row_kind == RowKind::Service { "" } else { path }, icon_px) {
                                let ix = (l + geo.icon_x + indent).round();
                                let iy = (y + (geo.row_h - 16.0) / 2.0).round();
                                dc.DrawBitmap(&bmp, Some(&rect(ix, iy, ix + 16.0, iy + 16.0)), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
                            }
                        }
                        set(pal.text);
                        utf16(s, &mut text);
                        dc.DrawText(&text, &f_left, &rect(l + geo.text_x + indent, ty, rr - geo.pad, tb), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                        continue;
                    }
                    if ci == 0 && kind == GridKind::Details {
                        if let Some(path) = r.icon.as_deref() {
                            if let Some(bmp) = icons.get(path, icon_px) {
                                let ix = (l + geo.icon_x).round();
                                let iy = (y + (geo.row_h - 16.0) / 2.0).round();
                                dc.DrawBitmap(&bmp, Some(&rect(ix, iy, ix + 16.0, iy + 16.0)), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
                            }
                        }
                        set(pal.text);
                        utf16(s, &mut text);
                        dc.DrawText(&text, &f_left, &rect(l + geo.text_x, ty, rr - geo.pad, tb), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                        continue;
                    }
                    if s.is_empty() && !(col.id == "Status" && r.efficiency) {
                        continue;
                    }
                    let lvl = if r.heat[ci].is_nan() { 0 } else { heat_level(r.heat[ci], col.id == "Memory") };
                    let secondary = col.id == "Status" && kind == GridKind::Processes;
                    set(if lvl >= 4 { pal.heat_text_strong } else if secondary { pal.text_secondary } else { pal.text });
                    utf16(s, &mut text);
                    let f = if col.right { &f_right } else { &f_left };
                    dc.DrawText(&text, f, &rect(l + geo.pad + 1.0, ty, rr - geo.pad, tb), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    if col.id == "Status" && r.efficiency {
                        // The green leaf at the right edge of the Status cell (observed).
                        set(Rgba::hex(if pal.mode == crate::theme::Mode::Light { 0x0F7B0F } else { 0x6CCB5F }));
                        utf16("\u{F1E8}", &mut text);
                        dc.DrawText(&text, &f_leaf, &rect(rr - 30.0, y, rr - 8.0, y + geo.row_h), &brush, D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
                    }
                }
            }
            // Column separators through the rows.
            set(pal.divider);
            for (ci, _) in columns.iter().enumerate().skip(1) {
                let x = (xs[ci] - sx).floor() + 0.5;
                if x > 0.0 && x < w {
                    dc.DrawLine(Vector2 { X: x, Y: top }, Vector2 { X: x, Y: h }, &brush, 1.0, None);
                }
            }
            dc.PopAxisAlignedClip();

            // Header.
            dc.PushAxisAlignedClip(&rect(0.0, 0.0, w, top), D2D1_ANTIALIAS_MODE_ALIASED);
            for (ci, col) in columns.iter().enumerate() {
                let (l, rr) = (xs[ci] - sx, xs[ci + 1] - sx);
                if rr < 0.0 || l > w {
                    continue;
                }
                let two_line = kind == GridKind::Processes && col.heat;
                let label_rect = if kind == GridKind::Processes { rect(l, geo.header_h - 23.0, rr, geo.header_h - 3.0) } else { rect(l, 0.0, rr, geo.header_h) };
                set(pal.text_secondary);
                utf16(&col.header, &mut text);
                let lpad = if ci == 0 && kind == GridKind::Processes { 16.0 } else { geo.pad + 1.0 };
                let f = if col.right { &f_right } else { &f_left };
                dc.DrawText(&text, f, &rect(label_rect.left + lpad, label_rect.top, label_rect.right - geo.pad, label_rect.bottom), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                if two_line {
                    if let Some(t) = totals.get(col.id) {
                        set(pal.text);
                        utf16(t, &mut text);
                        dc.DrawText(&text, &f_total, &rect(l + geo.pad, 5.0, rr - geo.pad, 27.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    }
                }
            }
            set(pal.divider);
            for (ci, _) in columns.iter().enumerate().skip(1) {
                let x = (xs[ci] - sx).floor() + 0.5;
                if x > 0.0 && x < w {
                    dc.DrawLine(Vector2 { X: x, Y: 0.0 }, Vector2 { X: x, Y: top }, &brush, 1.0, None);
                }
            }
            dc.DrawLine(Vector2 { X: 0.0, Y: geo.header_h + 0.5 }, Vector2 { X: w, Y: geo.header_h + 0.5 }, &brush, 1.0, None);
            dc.PopAxisAlignedClip();
            Ok(())
        });
        self.text = text;
        res.map(|_| ())
    }

    pub fn icon_count_hint(&self) -> usize {
        self.rows.len()
    }
}

fn _unused(_: D2D1_COLOR_F) {}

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

/// Filter box: name, publisher or PID (`TaskManager_EmptyListExperience_FilterSuggestion`).
/// Case-insensitive substring on Name, Publisher, Process name and Description; PID matches
/// as a prefix of the decimal PID.
fn matches(r: &Row, needle: &str) -> bool {
    for k in ["Name", "Publisher", "Process name", "Description"] {
        if r.cells.get(k).is_some_and(|c| c.text.to_lowercase().contains(needle)) {
            return true;
        }
    }
    if let Some(pid) = r.pid {
        if needle.chars().all(|c| c.is_ascii_digit()) && pid.to_string().starts_with(needle) {
            return true;
        }
    }
    false
}

fn row_key(r: &Row) -> String {
    match r.kind {
        RowKind::Group => format!("g:{}", r.members.first().copied().unwrap_or(0)),
        RowKind::Process => format!("p:{}", r.pid.unwrap_or(0)),
        RowKind::Window => format!("w:{}", r.hwnd.unwrap_or(0)),
        RowKind::Service => format!("s:{}:{}", r.pid.unwrap_or(0), name_of(r)),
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
        let mem_total: f64 = s.processes.iter().map(|p| p.private_working_set as f64 / 1048576.0).sum();
        let disk_total: f64 = s.processes.iter().map(|p| p.disk_bps / 1048576.0).sum();
        let net_total: f64 = s.processes.iter().map(|p| p.net_bps * 8.0 / 1048576.0).sum();
        HeatCtx {
            mem_total,
            mem_load: s.totals.memory,
            disk_total,
            disk_pct: s.totals.disk,
            net_total,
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
