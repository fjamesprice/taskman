//! Minimal Performance page (phase 2): a sidebar of resources (CPU, Memory, each disk, each
//! connected adapter, each GPU) with sparklines and summary values, and the selected
//! resource's 60-second chart with its main numbers. Everything is drawn with Direct2D into
//! one composition surface, as the original draws this page with DirectUI. Full parity
//! (logical processor grid, memory composition, every detail field) is phase 4.

use crate::data::{Series, UiData, HISTORY};
use crate::gfx::{rect, utf16, Gfx, Surface};
use crate::theme::{Palette, Rgba};
use std::sync::Arc;
use tm_res::{fmt, mui};
use tm_xaml::Windows::UI::Xaml::FrameworkElement;
use windows::core::Result;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN};
use windows_numerics::Vector2 as D2D_POINT_2F;
fn pt2(x: f32, y: f32) -> D2D_POINT_2F {
    D2D_POINT_2F { X: x, Y: y }
}
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Vector2;

const SIDEBAR_W: f32 = 240.0;
const ITEM_H: f32 = 68.0;

#[derive(Clone)]
struct Item {
    title: String,
    subtitle: String,
    value: String,
    series: Series,
    /// Full scale of the series (100 for percentages, or the max seen for throughput).
    scale: f64,
    color: fn(&Palette) -> Rgba,
    /// Main panel: (label, value) pairs.
    stats: Vec<(String, String)>,
    chart_label: String,
}

pub struct PerfPage {
    surface: Surface,
    data: Option<Arc<UiData>>,
    selected: usize,
    items: Vec<Item>,
    text: Vec<u16>,
    dirty: bool,
}

fn gb(b: u64) -> f64 {
    b as f64 / 1073741824.0
}

fn bits(bps: f64) -> String {
    // Throughput shown with the largest unit that keeps the number >= 1, one decimal.
    let (v, u) = if bps >= 1e9 { (bps / 1e9, "Gbps") } else if bps >= 1e6 { (bps / 1e6, "Mbps") } else { (bps / 1e3, "Kbps") };
    format!("{v:.1} {u}")
}

fn duration(t100ns: i64) -> String {
    let s = (t100ns / 10_000_000).max(0);
    format!("{}:{:02}:{:02}:{:02}", s / 86400, (s / 3600) % 24, (s / 60) % 60, s % 60)
}

impl PerfPage {
    pub fn new(gfx: &Gfx, host: &FrameworkElement) -> Result<Self> {
        Ok(PerfPage { surface: Surface::new(gfx, host)?, data: None, selected: 0, items: Vec::new(), text: Vec::new(), dirty: true })
    }

    pub fn needs_redraw(&self) -> bool {
        self.dirty
    }

    pub fn invalidate(&mut self) {
        self.dirty = true;
    }

    pub fn set_data(&mut self, d: Arc<UiData>) {
        self.items = build_items(&d);
        if self.selected >= self.items.len() {
            self.selected = 0;
        }
        self.data = Some(d);
        self.dirty = true;
    }

    /// Pointer press in host coordinates: selects a sidebar item.
    pub fn pointer_pressed(&mut self, x: f32, y: f32) {
        if x < SIDEBAR_W {
            let i = ((y - 8.0) / ITEM_H).floor();
            if i >= 0.0 && (i as usize) < self.items.len() && self.selected != i as usize {
                self.selected = i as usize;
                self.dirty = true;
            }
        }
    }

    pub fn render(&mut self, gfx: &Gfx, pal: &Palette) -> Result<()> {
        self.dirty = false;
        let items = &self.items;
        let sel = self.selected;
        let mut text = std::mem::take(&mut self.text);
        let r = self.surface.draw(gfx, |dc, w, h| unsafe {
            dc.Clear(Some(&pal.background.d2d()));
            let brush = dc.CreateSolidColorBrush(&pal.text.d2d(), None)?;
            let set = |c: Rgba| brush.SetColor(&c.d2d());
            let f_title = gfx.format(14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, true);
            let f_small = gfx.format(12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, true);
            let f_small_r = gfx.format(12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, true);
            let f_big = gfx.format(28.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING, true);
            let f_big_r = gfx.format(14.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING, true);
            let f_stat = gfx.format(20.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING, true);

            // Sidebar.
            for (i, it) in items.iter().enumerate() {
                let y = 8.0 + i as f32 * ITEM_H;
                if y > h {
                    break;
                }
                if i == sel {
                    set(pal.row_selected);
                    dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(6.0, y + 2.0, SIDEBAR_W - 6.0, y + ITEM_H - 2.0), radiusX: 4.0, radiusY: 4.0 }, &brush);
                    set(pal.accent);
                    dc.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rect(6.0, y + 22.0, 9.0, y + ITEM_H - 22.0), radiusX: 1.5, radiusY: 1.5 }, &brush);
                }
                let spark = rect(16.0, y + 10.0, 86.0, y + ITEM_H - 10.0);
                chart(dc, &brush, gfx, &it.series, it.scale, spark, (it.color)(pal), pal, false)?;
                set(pal.text);
                utf16(&it.title, &mut text);
                dc.DrawText(&text, &f_title, &rect(98.0, y + 8.0, SIDEBAR_W - 8.0, y + 28.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                set(pal.text_secondary);
                utf16(&it.subtitle, &mut text);
                dc.DrawText(&text, &f_small, &rect(98.0, y + 27.0, SIDEBAR_W - 8.0, y + 44.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                utf16(&it.value, &mut text);
                dc.DrawText(&text, &f_small, &rect(98.0, y + 43.0, SIDEBAR_W - 8.0, y + 60.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            }
            set(pal.divider);
            dc.DrawLine(Vector2 { X: SIDEBAR_W + 0.5, Y: 0.0 }, Vector2 { X: SIDEBAR_W + 0.5, Y: h }, &brush, 1.0, None);

            // Main panel.
            let Some(it) = items.get(sel) else { return Ok(()) };
            let l = SIDEBAR_W + 24.0;
            let r = (w - 24.0).max(l + 100.0);
            set(pal.text);
            utf16(&it.title, &mut text);
            dc.DrawText(&text, &f_big, &rect(l, 12.0, r, 52.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            utf16(&it.subtitle, &mut text);
            dc.DrawText(&text, &f_big_r, &rect(l, 12.0, r, 52.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            set(pal.text_secondary);
            utf16(&it.chart_label, &mut text);
            dc.DrawText(&text, &f_small, &rect(l, 56.0, r, 72.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            let scale_label = if it.scale == 100.0 { "100%".to_string() } else { bits(it.scale) };
            utf16(&scale_label, &mut text);
            dc.DrawText(&text, &f_small_r, &rect(l, 56.0, r, 72.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            let stats_h = 30.0 + 48.0 * it.stats.len().div_ceil(3) as f32;
            let chart_bottom = (h - stats_h - 24.0).max(140.0);
            let area = rect(l, 74.0, r, chart_bottom);
            chart(dc, &brush, gfx, &it.series, it.scale, area, (it.color)(pal), pal, true)?;
            set(pal.text_secondary);
            utf16(mui(33839), &mut text);
            dc.DrawText(&text, &f_small, &rect(l, chart_bottom + 2.0, r, chart_bottom + 18.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            utf16("0", &mut text);
            dc.DrawText(&text, &f_small_r, &rect(l, chart_bottom + 2.0, r, chart_bottom + 18.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            let col_w = ((r - l) / 3.0).max(120.0);
            for (k, (label, value)) in it.stats.iter().enumerate() {
                let x = l + (k % 3) as f32 * col_w;
                let y = chart_bottom + 30.0 + (k / 3) as f32 * 48.0;
                set(pal.text_secondary);
                utf16(label, &mut text);
                dc.DrawText(&text, &f_small, &rect(x, y, x + col_w - 8.0, y + 16.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                set(pal.text);
                utf16(value, &mut text);
                dc.DrawText(&text, &f_stat, &rect(x, y + 16.0, x + col_w - 8.0, y + 44.0), &brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
            }
            Ok(())
        });
        self.text = text;
        r.map(|_| ())
    }
}

/// Line-and-fill chart of the last 60 samples, newest at the right edge.
#[allow(clippy::too_many_arguments)]
unsafe fn chart(dc: &ID2D1DeviceContext, brush: &ID2D1SolidColorBrush, gfx: &Gfx, s: &Series, scale: f64, area: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F, color: Rgba, pal: &Palette, grid: bool) -> Result<()> {
    unsafe {
        let (w, h) = (area.right - area.left, area.bottom - area.top);
        if w <= 2.0 || h <= 2.0 {
            return Ok(());
        }
        if grid {
            brush.SetColor(&pal.chart_grid.d2d());
            for i in 1..10 {
                let y = (area.top + h * i as f32 / 10.0).floor() + 0.5;
                dc.DrawLine(Vector2 { X: area.left, Y: y }, Vector2 { X: area.right, Y: y }, brush, 1.0, None);
            }
            for i in 1..20 {
                let x = (area.left + w * i as f32 / 20.0).floor() + 0.5;
                dc.DrawLine(Vector2 { X: x, Y: area.top }, Vector2 { X: x, Y: area.bottom }, brush, 1.0, None);
            }
        }
        let n = s.0.len();
        if n >= 2 && scale > 0.0 {
            let step = w / (HISTORY - 1) as f32;
            let pt = |i: usize, v: f64| pt2(area.right - (n - 1 - i) as f32 * step, area.bottom - (v / scale).clamp(0.0, 1.0) as f32 * h);
            let factory = dc.GetFactory()?;
            let fill = factory.CreatePathGeometry()?;
            let sink = fill.Open()?;
            sink.BeginFigure(pt2(pt(0, 0.0).X, area.bottom), D2D1_FIGURE_BEGIN_FILLED);
            for (i, v) in s.0.iter().enumerate() {
                sink.AddLine(pt(i, *v));
            }
            sink.AddLine(pt2(area.right, area.bottom));
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            sink.Close()?;
            brush.SetColor(&color.with_alpha(0.12).d2d());
            dc.FillGeometry(&fill, brush, None);
            let line = factory.CreatePathGeometry()?;
            let sink = line.Open()?;
            sink.BeginFigure(pt(0, s.0[0]), windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_BEGIN_HOLLOW);
            for (i, v) in s.0.iter().enumerate().skip(1) {
                sink.AddLine(pt(i, *v));
            }
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            sink.Close()?;
            brush.SetColor(&color.d2d());
            dc.DrawGeometry(&line, brush, 1.0, None);
        }
        brush.SetColor(&color.d2d());
        dc.DrawRectangle(&rect(area.left + 0.5, area.top + 0.5, area.right - 0.5, area.bottom - 0.5), brush, 1.0, None);
        let _ = gfx;
        Ok(())
    }
}

fn build_items(d: &UiData) -> Vec<Item> {
    let s = &d.snap;
    let pct = |v: f64| format!("{}%", v.round() as i64);
    let mut items = Vec::new();

    let c = &s.cpu;
    items.push(Item {
        title: mui(32007).to_string(),
        subtitle: String::new(),
        value: format!("{}  {:.2} GHz", pct(c.utilization), c.speed_ghz),
        series: d.history.cpu.clone(),
        scale: 100.0,
        color: |p| p.chart_cpu,
        stats: vec![
            (mui(34270).into(), pct(c.utilization)),
            (mui(34271).into(), format!("{:.2} GHz", c.speed_ghz)),
            (mui(34272).into(), duration(c.uptime_100ns)),
            (mui(34273).into(), c.process_count.to_string()),
            (mui(34274).into(), c.thread_count.to_string()),
            (mui(34275).into(), c.handle_count.to_string()),
        ],
        chart_label: mui(34279).to_string(),
    });

    let m = &s.memory;
    let used = gb(m.in_use);
    let total = gb(m.total);
    let load = if m.total > 0 { m.in_use as f64 * 100.0 / m.total as f64 } else { 0.0 };
    items.push(Item {
        title: mui(37009).to_string(),
        subtitle: format!("{:.1} GB", gb(m.installed.max(m.total))),
        value: format!("{used:.1}/{total:.1} GB ({})", pct(load)),
        series: d.history.memory.clone(),
        scale: 100.0,
        color: |p| p.chart_memory,
        stats: vec![
            (mui(34355).into(), format!("{used:.1} GB")),
            (mui(34352).into(), format!("{:.1} GB", gb(m.available))),
            (mui(34354).into(), format!("{:.1}/{:.1} GB", gb(m.committed), gb(m.commit_limit))),
            (mui(34353).into(), format!("{:.1} GB", gb(m.cached))),
            (mui(34356).into(), format!("{:.0} MB", m.paged_pool as f64 / 1048576.0)),
            (mui(34358).into(), format!("{:.0} MB", m.nonpaged_pool as f64 / 1048576.0)),
        ],
        chart_label: mui(34360).to_string(),
    });

    for (i, disk) in s.disks.iter().enumerate() {
        let series = d.history.disks.get(i).cloned().unwrap_or_default();
        items.push(Item {
            title: format!("Disk {}", disk.index),
            subtitle: String::new(),
            value: pct(disk.active_time),
            series,
            scale: 100.0,
            color: |p| p.chart_disk,
            stats: vec![
                (mui(34461).into(), pct(disk.active_time)),
                (mui(34459).into(), format!("{:.1} ms", disk.avg_response_ms)),
                (mui(34457).into(), format!("{:.1} MB/s", disk.read_bps / 1048576.0)),
                (mui(34458).into(), format!("{:.1} MB/s", disk.write_bps / 1048576.0)),
            ],
            chart_label: mui(34461).to_string(),
        });
    }

    let adapters: Vec<_> = s.network.adapters.iter().filter(|a| a.connected).collect();
    for (i, a) in adapters.iter().enumerate() {
        let series = d.history.adapters.get(i).cloned().unwrap_or_default();
        let peak = series.0.iter().cloned().fold(0.0f64, f64::max);
        let scale = nice_scale(peak);
        let kind = if a.if_type == 71 { mui(34694) } else { mui(34693) };
        items.push(Item {
            title: kind.to_string(),
            subtitle: a.alias.clone(),
            value: format!("S: {} R: {}", bits(a.send_bps * 8.0), bits(a.receive_bps * 8.0)),
            series,
            scale,
            color: |p| p.chart_network,
            stats: vec![
                (mui(34562).into(), bits(a.send_bps * 8.0)),
                (mui(34561).into(), bits(a.receive_bps * 8.0)),
                (mui(34669).into(), bits(a.link_speed_bps as f64)),
            ],
            chart_label: mui(34560).to_string(),
        });
    }

    for (i, g) in s.gpu.adapters.iter().enumerate() {
        let series = d.history.gpus.get(i).cloned().unwrap_or_default();
        items.push(Item {
            title: format!("{} {}", mui(33860), g.index),
            subtitle: g.max_engine.clone(),
            value: pct(g.utilization),
            series,
            scale: 100.0,
            color: |p| p.chart_gpu,
            stats: vec![(fmt("%1", &[mui(34270)]), pct(g.utilization))],
            chart_label: mui(34655).to_string(),
        });
    }
    items
}

/// Chart scale for throughput: the next 1-2-5 step above the peak, at least 100 Kbps.
fn nice_scale(peak: f64) -> f64 {
    let mut s = 100e3;
    let steps = [1.0, 2.0, 5.0];
    'outer: for exp in 5..12 {
        for m in steps {
            s = m * 10f64.powi(exp);
            if s >= peak {
                break 'outer;
            }
        }
    }
    s
}
