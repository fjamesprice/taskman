//! The Performance page's line charts, drawn the way the original's CHARTV.dll draws them
//! (`CvLineChart` with `CvPaintSurface`, the GDI+ surface Taskmgr selects with
//! CV_RENDER_GRAPHICS 2 and render quality 2): GDI+ with SmoothingModeAntiAlias for the
//! rectangles and lines, plain GDI for the grid, into a memory bitmap. Calling the same APIs
//! with the same coordinates gives the original's pixels, antialiasing included. Findings in
//! `re\phase0-notes\taskmgr-exe.md` section 15.

use std::sync::Once;
use windows::Win32::Foundation::COLORREF;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Graphics::GdiPlus::{self as gp, GpBrush, GpGraphics, GpPen, GpSolidFill, Point};

/// Points per chart (`CvCreateDataSource(0, VT_R8, 60)` in `WdcChart::AddDataSource`).
pub const POINTS: usize = 60;

/// Colours of one chart, from the CHARTVIEW theme parts of its chart type
/// (`WdcChart::SetChartBackgroundAndGridColors`, `SetChartLineColors`). COLORREFs
/// (0x00BBGGRR); alphas are GDI+ alphas (255 opaque), i.e. the theme's alpha level.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChartColors {
    pub background: u32,
    pub background_alpha: u8,
    pub border: u32,
    pub grid: u32,
    pub line: u32,
    pub fill: u32,
    pub fill_alpha: u8,
    pub line2: u32,
    pub fill2: u32,
    pub fill2_alpha: u8,
    /// Scale reference line and its text (parts 7 and 8 of the chart type,
    /// `_GetScaleReferenceLineColor`, `SetChartScaleReferenceStyle`).
    pub reference: u32,
    pub reference_text: u32,
}

/// The scale reference line (element 7) of an auto-scaled chart: `pos` percent of the plot
/// height from the bottom (message 0x419), with its text right-aligned above it. Nothing is
/// drawn at 0 or 100.
#[derive(Clone, Copy)]
pub struct Reference<'a> {
    pub pos: u16,
    pub text: &'a str,
}

/// Grid of a main chart (`CvCategoryAxis::LayoutGrid` with grid animation on,
/// `CvCategoryAxis::LayoutLineChart`, `CvValueAxis::Layout`). Sidebar charts have none.
#[derive(Clone, Copy, Debug, Default)]
pub struct Grid {
    /// The animation counter (`+0x1d4`): advances by one per new sample, wraps at the
    /// interval, and restarts at 0 when the interval changes.
    pub counter: u32,
}

/// Samples per vertical grid line for a plot `plot_w` pixels wide (`LayoutGrid`, animating
/// branch: 60/20, 60/15 or 60/6 lines' worth of samples, DPI-scaled thresholds 30 and 28).
pub fn grid_interval(plot_w: i32, dpi: u32) -> u32 {
    let md = |v: i32| (v as i64 * dpi as i64 / 96) as i32;
    let w = plot_w.max(0) as u32;
    let per = if (w / 20) as i32 >= md(30) {
        20
    } else if (w / 15) as i32 >= md(28) {
        15
    } else {
        6
    };
    POINTS as u32 / per
}

/// The second series (CPU kernel time): dashed (main chart) or dotted (sidebar), filled
/// when the chart was set up with the fill flag.
#[derive(Clone, Copy)]
pub struct Secondary<'a> {
    pub data: &'a [f64; POINTS],
    pub dotted: bool,
    pub filled: bool,
}

pub struct Chart<'a> {
    pub w: i32,
    pub h: i32,
    pub colors: ChartColors,
    pub grid: Option<Grid>,
    /// Oldest first; the newest sample is the last point, on the right edge.
    pub data: &'a [f64; POINTS],
    pub secondary: Option<Secondary<'a>>,
    /// Value at the top of the plot (the value axis runs from 0).
    pub max: f64,
    pub dpi: u32,
    pub reference: Option<Reference<'a>>,
}

/// A reusable memory bitmap the charts are drawn into.
pub struct Canvas {
    dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    bits: *mut u8,
    w: i32,
    h: i32,
    pen: *mut GpPen,
    brush: *mut GpSolidFill,
    /// The reference line's 8 pt font (`CvDraftSurface::ApplyStyle`), created on first use.
    font: HFONT,
}

static GDIPLUS: Once = Once::new();

impl Canvas {
    pub fn new() -> Self {
        GDIPLUS.call_once(|| unsafe {
            let mut token = 0usize;
            let input = gp::GdiplusStartupInput { GdiplusVersion: 1, ..Default::default() };
            let _ = gp::GdiplusStartup(&mut token, &input, std::ptr::null_mut());
        });
        unsafe {
            let dc = CreateCompatibleDC(None);
            let mut pen = std::ptr::null_mut();
            let _ = gp::GdipCreatePen1(0, 0.0, gp::UnitWorld, &mut pen);
            let mut brush = std::ptr::null_mut();
            let _ = gp::GdipCreateSolidFill(0, &mut brush);
            Canvas { dc, bmp: HBITMAP::default(), old: HGDIOBJ::default(), bits: std::ptr::null_mut(), w: 0, h: 0, pen, brush, font: HFONT::default() }
        }
    }

    fn ensure(&mut self, w: i32, h: i32) -> bool {
        if w == self.w && h == self.h && !self.bits.is_null() {
            return true;
        }
        unsafe {
            if !self.bmp.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bmp.into());
            }
            let bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            match CreateDIBSection(Some(self.dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => {
                    self.bmp = b;
                    self.old = SelectObject(self.dc, b.into());
                    self.bits = bits as *mut u8;
                    self.w = w;
                    self.h = h;
                    true
                }
                Err(_) => {
                    self.bits = std::ptr::null_mut();
                    false
                }
            }
        }
    }

    /// Draws `c` and returns its pixels: top-down BGRA, opaque, `c.w * 4` bytes per row.
    pub fn draw(&mut self, c: &Chart) -> Option<&[u8]> {
        if c.w < 2 || c.h < 2 || !self.ensure(c.w, c.h) {
            return None;
        }
        unsafe {
            std::ptr::write_bytes(self.bits, 0, (c.w * c.h) as usize * 4);
            let mut g = std::ptr::null_mut();
            if gp::GdipCreateFromHDC(self.dc, &mut g) != gp::Status(0) {
                return None;
            }
            gp::GdipSetSmoothingMode(g, gp::SmoothingModeAntiAlias);
            let (w, h) = (c.w, c.h);
            // CvChart::LayoutPlot: the plot is the client rectangle less one pixel at the right
            // and bottom; with every decoration hidden the background element has the same one.
            let (l, t, r, b) = (0, 0, w - 1, h - 1);
            // Element 1 (whole chart): white fill and white outline, pen width 0; element 3
            // (plot): background fill and border. The original keeps one bitmap per chart window
            // and draws each frame over the last, and the antialiased top corners blend with
            // what is underneath; drawing the two rectangles twice gives the settled corners
            // (#828282 in dark) without keeping the last frame.
            for _ in 0..2 {
                self.rect(g, l, t, r, b, 0xFFFFFF, 255, 0xFFFFFF, 0.0);
                self.rect(g, l, t, r, b, c.colors.background, c.colors.background_alpha, c.colors.border, 0.0);
            }
            let pts = points(c.data, c.max, (l, t, r, b));
            let pts2 = c.secondary.map(|s| points(s.data, c.max, (l, t, r, b)));
            if let Some(grid) = c.grid {
                // The category axis takes the x of its lines from the last series added.
                self.grid(c, grid, (l, t, r, b), pts2.as_deref().unwrap_or(&pts));
            }
            // Element 7 is drawn after the axes and before the series (CvLineChart::Render).
            if let Some(rf) = c.reference {
                self.reference(g, c, rf, (l, t, r, b));
            }
            // CvLineChart::Render clips to the plot, 4 px higher (lines over the maximum reach
            // 4 px above the plot).
            gp::GdipSetClipRectI(g, l, t - 4, r - l, b - t + 4, gp::CombineModeReplace);
            self.series(g, &pts, b, c.colors.line, Some((c.colors.fill, c.colors.fill_alpha)), 0);
            if let (Some(s), Some(pts2)) = (c.secondary, pts2) {
                let fill = s.filled.then_some((c.colors.fill2, c.colors.fill2_alpha));
                self.series(g, &pts2, b, c.colors.line2, fill, if s.dotted { 2 } else { 1 });
            }
            gp::GdipResetClip(g);
            gp::GdipDeleteGraphics(g);
            let _ = GdiFlush();
            let n = (w * h) as usize * 4;
            let px = std::slice::from_raw_parts_mut(self.bits, n);
            for a in px.iter_mut().skip(3).step_by(4) {
                *a = 255;
            }
            Some(px)
        }
    }

    /// `CvPaintSurface::Rectangle`: FillRectangleI then DrawRectangleI on the same rectangle.
    unsafe fn rect(&self, g: *mut GpGraphics, l: i32, t: i32, r: i32, b: i32, fill: u32, fill_alpha: u8, line: u32, width: f32) {
        unsafe {
            gp::GdipSetPenColor(self.pen, argb(line, 255));
            gp::GdipSetPenWidth(self.pen, width);
            gp::GdipSetPenDashStyle(self.pen, gp::DashStyleSolid);
            gp::GdipSetSolidFillColor(self.brush, argb(fill, fill_alpha));
            gp::GdipFillRectangleI(g, self.brush as *mut GpBrush, l, t, r - l, b - t);
            gp::GdipDrawRectangleI(g, self.pen, l, t, r - l, b - t);
        }
    }

    /// Grid lines, each a two-point GDI polyline (`CvPaintSurface::Polyline` hands axis-aligned
    /// two-point lines to `CvDraftSurface`): MoveToEx + LineTo with a 0-width solid pen, so the
    /// end point is not drawn.
    unsafe fn grid(&self, c: &Chart, grid: Grid, (l, t, r, b): (i32, i32, i32, i32), line: &[Point]) {
        unsafe {
            let pen = CreatePen(PS_SOLID, 0, COLORREF(c.colors.grid));
            let old = SelectObject(self.dc, pen.into());
            // Value axis (CvValueAxis::LayoutGrid + Layout): range 100 gives an interval of 10
            // at every height the page uses; lines from left + 1 to right - 1, the top one
            // dropped when it falls on the border.
            let height = b - t;
            let scale = height as f64 / 100.0;
            for k in 1..=10 {
                let y = b - (k as f64 * 10.0 * scale) as i32;
                if k == 10 && y <= t + 1 {
                    break;
                }
                let _ = MoveToEx(self.dc, l + 1, y, None);
                let _ = LineTo(self.dc, r - 1, y);
            }
            // Category axis: a line every `interval` samples, starting at interval - counter from
            // the left, from bottom - 1 up to the top. Its x is that of the line's point with the
            // same index, so the points added where a line leaves the plot's top shift the grid
            // lines after them (as in CvCategoryAxis::LayoutLineChart); past the line's last
            // point, x is computed.
            let interval = grid_interval(r - l, c.dpi) as i32;
            let mut i = interval - (grid.counter as i32 % interval);
            if i < 1 {
                i = interval;
            }
            let step = (r - l) as f64 / (POINTS - 1) as f64;
            while (i as usize) < POINTS {
                let x = match line.get(i as usize) {
                    Some(p) => p.X,
                    None => l + round(i as f64 * step),
                };
                if x >= r {
                    break;
                }
                let _ = MoveToEx(self.dc, x, b - 1, None);
                let _ = LineTo(self.dc, x, t);
                i += interval;
            }
            SelectObject(self.dc, old);
            let _ = DeleteObject(pen.into());
        }
    }

    /// Element 7 (`CvLineChart::LayoutChart`, `CvElement::Render` kind 5): a two-point line
    /// from left + 1 to right - 1 at (100 - pos) % of the height, drawn with GDI+ (a 1 px solid
    /// antialiased line, so both end pixels are partly covered; unlike the grid lines it does
    /// not take the GDI path, as the pixel test shows), and the text in an 8 pt ClearType "Segoe UI" (`CreateFontW`
    /// in `CvDraftSurface::ApplyStyle`) with `DrawTextW(DT_END_ELLIPSIS)`, its box ending 3 px
    /// left of the line's end and 3 px above it, or 3 px below when it would reach the top.
    unsafe fn reference(&mut self, g: *mut GpGraphics, c: &Chart, rf: Reference, (l, t, r, b): (i32, i32, i32, i32)) {
        if rf.pos == 0 || rf.pos == 100 {
            return;
        }
        unsafe {
            let y = ((100 - rf.pos as u32) * (b - t) as u32 / 100) as i32;
            gp::GdipSetPenColor(self.pen, argb(c.colors.reference, 255));
            gp::GdipSetPenWidth(self.pen, 1.0);
            gp::GdipSetPenDashStyle(self.pen, gp::DashStyleSolid);
            let line = [Point { X: l + 1, Y: y }, Point { X: r - 1, Y: y }];
            gp::GdipDrawLinesI(g, self.pen, line.as_ptr(), 2);
            if rf.text.is_empty() {
                return;
            }
            if self.font.is_invalid() {
                // MulDiv(8, LOGPIXELSY, 72), rounded half away from zero.
                let height = (8 * GetDeviceCaps(Some(self.dc), LOGPIXELSY) + 36) / 72;
                self.font = CreateFontW(-height, 0, 0, 0, 400, 0, 0, 0, FONT_CHARSET(0), FONT_OUTPUT_PRECISION(0), FONT_CLIP_PRECISION(0), FONT_QUALITY(5), 0, windows::core::w!("Segoe UI"));
            }
            let old = SelectObject(self.dc, self.font.into());
            let mut text: Vec<u16> = rf.text.encode_utf16().collect();
            let mut size = windows::Win32::Foundation::SIZE::default();
            let _ = GetTextExtentPoint32W(self.dc, &text, &mut size);
            let mut rc = windows::Win32::Foundation::RECT { left: (r - 1 - size.cx) - 3, top: (y - size.cy) - 3, right: r - 4, bottom: y - 3 };
            if rc.top <= t {
                rc.top = y + 3;
                rc.bottom = rc.top + size.cy;
            }
            SetTextColor(self.dc, COLORREF(c.colors.reference_text));
            SetBkMode(self.dc, TRANSPARENT);
            DrawTextW(self.dc, &mut text, &mut rc, DT_END_ELLIPSIS);
            SelectObject(self.dc, old);
        }
    }

    /// `CvLine::Render` -> `CvPaintSurface::Polyline`: a filled series is the polygon of its
    /// points closed along the plot bottom, filled and then outlined with the line pen; an
    /// unfilled one is DrawLinesI. Dash styles: 0 solid, 1 dash, 2 dot (flat dash caps).
    unsafe fn series(&self, g: *mut GpGraphics, pts: &[Point], bottom: i32, line: u32, fill: Option<(u32, u8)>, dash: i32) {
        unsafe {
            gp::GdipSetPenColor(self.pen, argb(line, 255));
            gp::GdipSetPenWidth(self.pen, 1.0);
            gp::GdipSetPenDashStyle(self.pen, gp::DashStyle(dash));
            if dash == 1 {
                gp::GdipSetPenDashCap197819(self.pen, gp::DashCapFlat);
            }
            match fill {
                Some((color, alpha)) => {
                    let mut poly = Vec::with_capacity(pts.len() + 2);
                    poly.extend_from_slice(pts);
                    poly.push(Point { X: pts[pts.len() - 1].X, Y: bottom });
                    poly.push(Point { X: pts[0].X, Y: bottom });
                    gp::GdipSetSolidFillColor(self.brush, argb(color, alpha));
                    gp::GdipFillPolygonI(g, self.brush as *mut GpBrush, poly.as_ptr(), poly.len() as i32, gp::FillModeAlternate);
                    gp::GdipDrawPolygonI(g, self.pen, poly.as_ptr(), poly.len() as i32);
                }
                None => {
                    gp::GdipDrawLinesI(g, self.pen, pts.as_ptr(), pts.len() as i32);
                }
            }
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            gp::GdipDeletePen(self.pen);
            gp::GdipDeleteBrush(self.brush as *mut GpBrush);
            if !self.font.is_invalid() {
                let _ = DeleteObject(self.font.into());
            }
            if !self.bmp.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bmp.into());
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

/// `CvLine::Layout`: x = left + round(i * (right - left) / 59), y = bottom - trunc(value *
/// (bottom - top) / max). A run of values past the top is drawn 4 px above the plot: the
/// first sample of the run moves to where the line from the previous point crosses that
/// height, and on the way back down a point is inserted where the line crosses it again.
fn points(data: &[f64; POINTS], max: f64, (l, t, r, b): (i32, i32, i32, i32)) -> Vec<Point> {
    let step = (r - l) as f64 / (POINTS - 1) as f64;
    let height = b - t;
    let scale = if max > 0.0 { height as f64 / max } else { 0.0 };
    let n = POINTS;
    let mut out = Vec::with_capacity(n + 4);
    // Previous point (x, y offset), the last point over the top, and whether we are over.
    let (mut prev_x, mut prev_dy) = (0i32, 0i32);
    let (mut over_x, mut over_dy) = (0i32, 0i32);
    let mut over = false;
    // x where the line from (x0, dy0) with `slope` reaches `dy`, as the original computes it.
    let cross = |x0: i32, dy0: i32, slope: f64, dy: i32| (((x0 as f64 * slope) as i32 - dy0 + dy) as f64 / slope) as i32;
    for (i, &v) in data.iter().enumerate() {
        let x = round(i as f64 * step);
        let mut dy = if v <= 0.0 { 0 } else { (v * scale) as i32 };
        let (mut px, pdy);
        if dy > height {
            pdy = height + 4;
            px = x;
            if i < n - 1 {
                if dy <= pdy {
                    dy = pdy;
                }
                over_dy = dy;
                over_x = x;
                if !over {
                    let slope = if prev_x == x || prev_dy == dy { 0.0 } else { (dy - prev_dy) as f64 / (x - prev_x) as f64 };
                    if slope != 0.0 {
                        px = prev_x.max(cross(prev_x, prev_dy, slope, pdy));
                    } else {
                        px = prev_x;
                    }
                    over = true;
                }
            }
        } else {
            let mut ydy = dy;
            px = x;
            if over {
                let top = height + 4;
                let slope = if over_x == x || over_dy == dy { 0.0 } else { (dy - over_dy) as f64 / (x - over_x) as f64 };
                let ex = if slope != 0.0 { over_x.max(cross(over_x, over_dy, slope, top)) } else { over_x };
                if over_x < ex {
                    out.push(Point { X: l + ex, Y: b - top });
                } else {
                    // No exit point: this point keeps the crossing values.
                    ydy = top;
                    px = ex;
                }
                over = false;
            }
            pdy = ydy;
        }
        prev_x = px;
        prev_dy = pdy;
        out.push(Point { X: l + px, Y: b - pdy });
    }
    out
}

/// Rounding as the original does it: add or subtract 0.5, then truncate.
fn round(v: f64) -> i32 {
    if v <= 0.0 {
        (v - 0.5) as i32
    } else {
        (v + 0.5) as i32
    }
}

/// GDI+ ARGB from a COLORREF and an alpha (`CvPaintSurface::ApplyStyle` takes 255 minus the
/// style's transparency).
fn argb(c: u32, alpha: u8) -> u32 {
    (alpha as u32) << 24 | (c & 0xFF) << 16 | (c & 0xFF00) | (c >> 16) & 0xFF
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals() {
        // Logical-processor charts (100 px), the overall/memory chart (524 px), wide window.
        assert_eq!(grid_interval(99, 96), 10);
        assert_eq!(grid_interval(523, 96), 4);
        assert_eq!(grid_interval(700, 96), 3);
    }

    #[test]
    fn draws() {
        let mut cv = Canvas::new();
        let mut d = [0.0; POINTS];
        d[59] = 50.0;
        let c = Chart { w: 100, h: 164, colors: dark_cpu(), grid: Some(Grid::default()), data: &d, secondary: None, max: 100.0, dpi: 96, reference: None };
        let px = cv.draw(&c).unwrap();
        let at = |x: usize, y: usize| {
            let i = (y * 100 + x) * 4;
            (px[i + 2], px[i + 1], px[i])
        };
        assert_eq!(at(0, 50), (0x75, 0x75, 0x75));
        assert_eq!(at(52, 52), (0x19, 0x19, 0x19));
        assert_eq!(at(50, 52), (0x2C, 0x2C, 0x2C));
    }

    /// One chart set up the way Taskmgr sets up its charts.
    struct Case<'a> {
        w: i32,
        h: i32,
        colors: ChartColors,
        sidebar: bool,
        data: &'a [f64; POINTS],
        /// Second series and whether it is filled (CPU kernel times: filled; disk writes and
        /// network sends: a dashed line).
        second: Option<(&'a [f64; POINTS], bool)>,
        /// Auto-scaled charts: the reference line (`SetChartScaleReferenceStyle` with more than
        /// one scale) and the position and text sent with 0x419.
        reference: Option<(u16, &'a str)>,
    }

    /// Drives the system's CHARTV.dll the way Taskmgr's `WdcChart::SetChartStyle`,
    /// `SetChartLineColors`, `SetChartScaleReferenceStyle`, `SetChartBackgroundAndGridColors`
    /// and `UpdateChartData` do, renders it with WM_PRINTCLIENT and compares its pixels with
    /// `Canvas::draw` on the same data. Returns the number of differing pixels, or None when
    /// CHARTV.dll is missing.
    fn chartv_dll_diff(k: &Case) -> Option<usize> {
        use windows::core::{s, w};
        use windows::Win32::Foundation::{LPARAM, WPARAM};
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryW};
        use windows::Win32::UI::WindowsAndMessaging::*;
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Font {
            size: i32,
            weight: i32,
            color: u32,
            face: [u16; 32],
        }
        #[repr(C)]
        #[derive(Clone, Copy)]
        struct Style {
            flags: u32,
            font: Font,
            width: i32,
            line_transparency: i32,
            line: u32,
            dash: i32,
            fill_transparency: i32,
            fill: u32,
        }
        #[repr(C)]
        struct Var {
            vt: u16,
            r: [u16; 3],
            v: f64,
            p: u64,
        }
        assert_eq!(std::mem::size_of::<Style>(), 0x68);
        let (w, h, c, sidebar) = (k.w, k.h, &k.colors, k.sidebar);
        let style = |flags: u32| Style { flags, font: Font { size: 0, weight: 0, color: 0, face: [0; 32] }, width: 0, line_transparency: 0, line: 0, dash: 0, fill_transparency: 0, fill: 0 };
        unsafe {
            let lib = LoadLibraryW(w!("chartv.dll")).ok()?;
            let init: extern "C" fn() -> i32 = std::mem::transmute(GetProcAddress(lib, s!("CvInitialize"))?);
            let create: extern "C" fn(u32, u16, u32, *mut u64) -> i32 = std::mem::transmute(GetProcAddress(lib, s!("CvCreateDataSource"))?);
            let set: extern "C" fn(u64, u32, *const Var) -> i32 = std::mem::transmute(GetProcAddress(lib, s!("CvSetData"))?);
            init();
            let inst = GetModuleHandleW(None).ok()?;
            let hwnd = CreateWindowExW(WINDOW_EX_STYLE(0), w!("CvChartWindow"), w!(""), WS_POPUP, -20000, -20000, w, h, None, None, Some(inst.into()), None).ok()?;
            let send = |m: u32, wp: usize, lp: isize| SendMessageW(hwnd, m, Some(WPARAM(wp)), Some(LPARAM(lp)));
            send(0x411, 0, 2);
            send(0x40e, 0, 2);
            send(0x409, 0, 1);
            let source = || {
                let mut hs = 0u64;
                create(0, 5, 60, &mut hs);
                for i in 0..60 {
                    set(hs, i, &Var { vt: 5, r: [0; 3], v: 0.0, p: 0 });
                }
                hs
            };
            let primary = source();
            send(0x401, 0, primary as isize);
            let mut st = style(3);
            st.width = 1;
            st.line = c.line;
            st.fill_transparency = 255 - c.fill_alpha as i32;
            st.fill = c.fill;
            send(0x405, primary as usize, &st as *const _ as isize);
            let mut second = 0;
            if let Some((_, filled)) = k.second {
                second = source();
                send(0x401, 0, second as isize);
                let mut st = style(if filled { 3 } else { 1 });
                st.width = 1;
                st.line = c.line2;
                st.dash = if sidebar { 2 } else { 1 };
                if filled {
                    st.fill_transparency = 255 - c.fill2_alpha as i32;
                    st.fill = c.fill2;
                }
                send(0x405, second as usize, &st as *const _ as isize);
            }
            let scale1 = [0.0f64, 59.0, 0.0, 0.0];
            let scale2 = [0.0f64, 100.0, 0.0, 0.0];
            send(0x403, 1, scale1.as_ptr() as isize);
            send(0x403, 2, scale2.as_ptr() as isize);
            if k.reference.is_some() {
                let mut st = style(5);
                st.font.size = 8;
                st.font.weight = 400;
                st.font.color = c.reference_text;
                for (i, ch) in "Segoe UI".encode_utf16().enumerate() {
                    st.font.face[i] = ch;
                }
                st.width = 1;
                st.line = c.reference;
                send(0x407, 7, &st as *const _ as isize);
            } else {
                send(0x407, 7, &style(0x1001) as *const _ as isize);
            }
            let mut cat = 0u64;
            create(1, 5, 60, &mut cat);
            send(0x401, 0, cat as isize);
            let mut e1 = style(3);
            e1.line = 0xFFFFFF;
            e1.fill = 0xFFFFFF;
            send(0x407, 1, &e1 as *const _ as isize);
            let mut plot = style(3);
            plot.line = c.border;
            plot.fill_transparency = 255 - c.background_alpha as i32;
            plot.fill = c.background;
            send(0x407, 3, &plot as *const _ as isize);
            let mut grid = style(0x1001);
            grid.line = c.grid;
            send(0x407, 0x10004, &grid as *const _ as isize);
            send(0x407, 0x20004, &grid as *const _ as isize);
            send(0x40b, 0, 0);
            send(0x417, 0, 0);
            if sidebar {
                send(0x415, 0, 0);
            } else {
                send(0x41b, 0, 1);
            }
            for e in [6usize, 2, 0x10004, 0x20004] {
                send(0x407, e, &style(0x1000) as *const _ as isize);
            }
            send(0x410, 0, 0);
            for i in 0..60u32 {
                set(primary, i, &Var { vt: 5, r: [0; 3], v: k.data[i as usize], p: 0 });
                if let Some((d, _)) = k.second {
                    set(second, i, &Var { vt: 5, r: [0; 3], v: d[i as usize], p: 0 });
                }
            }
            let text: Vec<u16> = k.reference.map(|r| r.1).unwrap_or("").encode_utf16().chain([0]).collect();
            if let Some((pos, _)) = k.reference {
                send(0x419, pos as usize, text.as_ptr() as isize);
            }
            send(0x41d, 0, 0);
            send(0x410, 0, 0);
            let mut cv = Canvas::new();
            cv.ensure(w, h);
            let mut theirs = vec![0u8; (w * h * 4) as usize];
            // Two frames: the second is drawn over the first, as on screen.
            send(0x410, 0, 0);
            send(0x318, cv.dc.0 as usize, 4);
            send(0x410, 0, 0);
            send(0x318, cv.dc.0 as usize, 4);
            let _ = GdiFlush();
            theirs.copy_from_slice(std::slice::from_raw_parts(cv.bits, (w * h * 4) as usize));
            let _ = DestroyWindow(hwnd);
            // Each layout advances the grid animation, so the second frame has counter 1.
            let chart = Chart {
                w,
                h,
                colors: *c,
                grid: (!sidebar).then_some(Grid { counter: 1 }),
                data: k.data,
                secondary: k.second.map(|(d, filled)| Secondary { data: d, dotted: sidebar, filled }),
                max: 100.0,
                dpi: 96,
                reference: k.reference.map(|(pos, text)| Reference { pos, text }),
            };
            let ours = cv.draw(&chart)?.to_vec();
            let mut n = 0;
            for i in 0..(w * h) as usize {
                if (0..3).any(|k| ours[i * 4 + k] != theirs[i * 4 + k]) {
                    if n < 8 {
                        println!("  {w}x{h} ({}, {}): ours {:?} chartv {:?}", i as i32 % w, i as i32 / w, &ours[i * 4..i * 4 + 3], &theirs[i * 4..i * 4 + 3]);
                    }
                    n += 1;
                }
            }
            if n > 0 {
                if let Some((pos, _)) = k.reference {
                    let y = ((100 - pos as u32) * (h - 1) as u32 / 100) as usize;
                    let row = |v: &[u8], x: usize| format!("{:02x}{:02x}{:02x}", v[(y * w as usize + x) * 4 + 2], v[(y * w as usize + x) * 4 + 1], v[(y * w as usize + x) * 4]);
                    let xs: Vec<usize> = vec![0, 1, 2, 3, w as usize - 4, w as usize - 3, w as usize - 2, w as usize - 1];
                    println!("  ref {:06x} y {y} ours {:?} theirs {:?}", c.reference, xs.iter().map(|&x| row(&ours, x)).collect::<Vec<_>>(), xs.iter().map(|&x| row(&theirs, x)).collect::<Vec<_>>());
                }
            }
            Some(n)
        }
    }

    fn dark_cpu() -> ChartColors {
        ChartColors {
            background: 0x191919,
            background_alpha: 255,
            border: 0x757575,
            grid: 0x2C2C2C,
            line: 0xE3B839,
            fill: 0x6E5600,
            fill_alpha: 102,
            line2: 0xE3B839,
            fill2: 0x6E5600,
            fill2_alpha: 102,
            reference: 0x9ADEA4,
            reference_text: 0x707070,
        }
    }

    /// Dark disk colours (DARKMODE::CHARTVIEW parts 15-21, 39 and 40), read from the theme.
    fn disk_colors(light: bool) -> ChartColors {
        crate::perf::theme_chart_colors(2, false, if light { crate::theme::Mode::Light } else { crate::theme::Mode::Dark })
    }

    fn wave(seed: u32) -> [f64; POINTS] {
        let mut d = [0.0; POINTS];
        let mut x = seed;
        for v in d.iter_mut() {
            x = x.wrapping_mul(1103515245).wrapping_add(12345);
            *v = ((x >> 16) % 1000) as f64 / 10.0;
        }
        if seed == 3 {
            // The top of the plot and past it (CvLine::Layout's clamp).
            d[30] = 100.0;
            d[31] = 130.0;
            d[59] = 100.0;
        }
        d
    }

    #[test]
    fn same_pixels_as_chartv_dll() {
        let c = dark_cpu();
        let mut bad = 0;
        for (w, h, sidebar) in [(100, 164, false), (524, 668, false), (60, 40, true), (524, 578, false)] {
            for seed in 1..4 {
                let d = wave(seed);
                let k: [f64; POINTS] = std::array::from_fn(|i| d[i] * 0.4);
                let case = Case { w, h, colors: c, sidebar, data: &d, second: None, reference: None };
                let Some(n) = chartv_dll_diff(&case) else { return };
                let n2 = chartv_dll_diff(&Case { second: Some((&k, true)), ..case }).unwrap();
                println!("{w}x{h} sidebar {sidebar} seed {seed}: {n} / with kernel {n2}");
                bad += n + n2;
            }
        }
        assert_eq!(bad, 0);
    }

    /// The disk transfer-rate chart (716 x 67 on the original's page, and a taller one): read
    /// filled, write as a dashed line, the reference line with its text above it, below it
    /// near the top, and hidden at 0 and 100.
    #[test]
    fn same_pixels_as_chartv_dll_auto_scaled() {
        let mut bad = 0;
        for light in [false, true] {
            let c = disk_colors(light);
            for (w, h) in [(716, 67), (524, 300), (60, 46)] {
                for (pos, text) in [(90u16, "450 KB/s"), (50, "125 MB/s"), (10, "10 GB/s"), (100, ""), (95, "2 GB/s")] {
                    let d = wave(pos as u32);
                    let wr: [f64; POINTS] = std::array::from_fn(|i| wave(7)[i] * 0.6);
                    let sidebar = w == 60;
                    let case = Case { w, h, colors: c, sidebar, data: &d, second: Some((&wr, false)), reference: Some((pos, text)) };
                    let Some(n) = chartv_dll_diff(&case) else { return };
                    println!("{w}x{h} light {light} ref {pos} {text:?}: {n}");
                    bad += n;
                }
            }
        }
        assert_eq!(bad, 0);
    }
}
