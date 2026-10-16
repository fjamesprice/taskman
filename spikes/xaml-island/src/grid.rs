//! Spike B: a Direct2D/DirectWrite-drawn grid living inside the XAML tree.
//!
//! D3D11 device -> D2D device -> CompositionGraphicsDevice (ICompositorInterop on the island's
//! own Compositor) -> CompositionDrawingSurface -> SpriteVisual -> SetElementChildVisual(GridHost).
//! Every CompositionTarget::Rendering tick the visible rows are redrawn at a new scroll offset.

use crate::bindings::Windows::UI::Xaml::FrameworkElement;
use crate::bindings::Windows::UI::Xaml::Hosting::ElementCompositionPreview;
use crate::log;
use windows::core::{Interface, Result};
use windows::Foundation::Size;
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Composition::{
    ICompositionDrawingSurfaceInterop, ICompositorInterop,
};
use windows::UI::Composition::{CompositionDrawingSurface, Compositor, SpriteVisual};
use windows_numerics::{Matrix3x2, Vector2};

pub const ROWS: usize = 500;
const ROW_H: f32 = 22.0; // DIPs
const HEADER_H: f32 = 40.0;
const SCROLL_DIPS_PER_SEC: f64 = 240.0;

struct Column {
    name: &'static str,
    width: f32,
    numeric: bool,
}

const COLUMNS: [Column; 8] = [
    Column { name: "Name", width: 260.0, numeric: false },
    Column { name: "Status", width: 110.0, numeric: false },
    Column { name: "PID", width: 70.0, numeric: true },
    Column { name: "CPU", width: 80.0, numeric: true },
    Column { name: "Memory", width: 100.0, numeric: true },
    Column { name: "Disk", width: 90.0, numeric: true },
    Column { name: "Network", width: 90.0, numeric: true },
    Column { name: "GPU", width: 70.0, numeric: true },
];

const NAMES: [&str; 12] = [
    "Microsoft Edge", "Explorer", "Service Host: Local System", "Desktop Window Manager",
    "Antimalware Service Executable", "Windows Shell Experience Host", "Visual Studio Code",
    "System", "Client Server Runtime Process", "Runtime Broker", "Search", "Task Manager",
];

pub struct DGrid {
    host: FrameworkElement,
    compositor: Compositor,
    graphics: windows::UI::Composition::CompositionGraphicsDevice,
    surface: Option<CompositionDrawingSurface>,
    visual: SpriteVisual,
    fmt_left: IDWriteTextFormat,
    fmt_right: IDWriteTextFormat,
    fmt_header: IDWriteTextFormat,
    brush: Option<ID2D1SolidColorBrush>,
    px_w: i32,
    px_h: i32,
    scale: f32,
    pub scroll: f64,
}

fn color(r: u8, g: u8, b: u8) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }
}

/// Task Manager style heat-map: light yellow at 0 to orange at 100.
fn heat(v: f32) -> D2D1_COLOR_F {
    let t = (v / 100.0).clamp(0.0, 1.0);
    let lerp = |a: f32, b: f32| (a + (b - a) * t) / 255.0;
    D2D1_COLOR_F { r: lerp(255.0, 255.0), g: lerp(244.0, 140.0), b: lerp(196.0, 0.0), a: 1.0 }
}

fn cpu_value(row: usize, frame: u64) -> f32 {
    // Deterministic but changing values so the heat map has visible variation.
    let x = (row as u64).wrapping_mul(2654435761) ^ (frame / 30);
    ((x % 1000) as f32 / 10.0) * if row % 3 == 0 { 1.0 } else { 0.15 }
}

impl DGrid {
    pub fn new(host: FrameworkElement) -> Result<Self> {
        unsafe {
            let mut d3d: Option<ID3D11Device> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
            let d3d = d3d.unwrap();
            let dxgi: IDXGIDevice = d3d.cast()?;
            if let Ok(desc) = dxgi.GetAdapter().and_then(|a| a.GetDesc()) {
                let n = desc.Description.iter().position(|c| *c == 0).unwrap_or(128);
                log!("D3D11 adapter: {}", String::from_utf16_lossy(&desc.Description[..n]));
            }
            let d2d_factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = d2d_factory.CreateDevice(&dxgi)?;

            let host_visual = ElementCompositionPreview::GetElementVisual(&host)?;
            let compositor = host_visual.Compositor()?;
            let interop: ICompositorInterop = compositor.cast()?;
            let graphics = interop.CreateGraphicsDevice(&d2d_device)?;
            log!("CompositionGraphicsDevice created from D2D device");

            let visual = compositor.CreateSpriteVisual()?;
            ElementCompositionPreview::SetElementChildVisual(&host, &visual)?;

            let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let mk = |size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT| -> Result<IDWriteTextFormat> {
                let f = dw.CreateTextFormat(
                    windows::core::w!("Segoe UI"),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    windows::core::w!("en-us"),
                )?;
                f.SetTextAlignment(align)?;
                f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
                f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
                Ok(f)
            };
            let fmt_left = mk(12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_LEADING)?;
            let fmt_right = mk(12.0, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_TRAILING)?;
            let fmt_header = mk(12.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_TEXT_ALIGNMENT_LEADING)?;

            Ok(Self {
                host,
                compositor,
                graphics,
                surface: None,
                visual,
                fmt_left,
                fmt_right,
                fmt_header,
                brush: None,
                px_w: 0,
                px_h: 0,
                scale: 1.0,
                scroll: 0.0,
            })
        }
    }

    /// (Re)creates the drawing surface when the host element size or DPI changes.
    fn ensure_surface(&mut self) -> Result<bool> {
        let w = self.host.ActualWidth()? as f32;
        let h = self.host.ActualHeight()? as f32;
        if w < 1.0 || h < 1.0 {
            return Ok(false);
        }
        let scale = self.host.XamlRoot()?.RasterizationScale()? as f32;
        let px_w = (w * scale).ceil() as i32;
        let px_h = (h * scale).ceil() as i32;
        if self.surface.is_some() && px_w == self.px_w && px_h == self.px_h && scale == self.scale {
            return Ok(true);
        }
        let surface = self.graphics.CreateDrawingSurface(
            Size { Width: px_w as f32, Height: px_h as f32 },
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            DirectXAlphaMode::Premultiplied,
        )?;
        let brush = self.compositor.CreateSurfaceBrushWithSurface(&surface)?;
        self.visual.SetBrush(&brush)?;
        self.visual.SetSize(Vector2 { X: w, Y: h })?;
        self.surface = Some(surface);
        self.px_w = px_w;
        self.px_h = px_h;
        self.scale = scale;
        log!("drawing surface {px_w}x{px_h} px, scale {scale}, {w}x{h} DIPs");
        Ok(true)
    }

    /// Advances the scroll position by `dt` seconds and redraws the visible rows.
    pub fn frame(&mut self, dt: f64, frame: u64) -> Result<()> {
        if !self.ensure_surface()? {
            return Ok(());
        }
        let dips_w = self.px_w as f32 / self.scale;
        let dips_h = self.px_h as f32 / self.scale;
        let total = ROWS as f64 * ROW_H as f64;
        self.scroll = (self.scroll + dt * SCROLL_DIPS_PER_SEC) % total;

        let surface = self.surface.as_ref().unwrap();
        let interop: ICompositionDrawingSurfaceInterop = surface.cast()?;
        unsafe {
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0 * self.scale, 96.0 * self.scale);
            dc.SetTransform(&Matrix3x2::translation(
                offset.x as f32 / self.scale,
                offset.y as f32 / self.scale,
            ));
            let r = self.draw(&dc, dips_w, dips_h, frame);
            let e = interop.EndDraw();
            r?;
            e?;
        }
        Ok(())
    }

    unsafe fn draw(&mut self, dc: &ID2D1DeviceContext, w: f32, h: f32, frame: u64) -> Result<()> {
        unsafe {
            if self.brush.is_none() {
                self.brush = Some(dc.CreateSolidColorBrush(&color(0, 0, 0), None)?);
            }
            let brush = self.brush.as_ref().unwrap();
            dc.Clear(Some(&color(255, 255, 255)));

            // Header
            let mut x = 0.0f32;
            brush.SetColor(&color(32, 32, 32));
            for c in &COLUMNS {
                let text: Vec<u16> = c.name.encode_utf16().collect();
                let rect = D2D_RECT_F { left: x + 8.0, top: 0.0, right: x + c.width - 8.0, bottom: HEADER_H };
                dc.DrawText(&text, &self.fmt_header, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                x += c.width;
            }
            brush.SetColor(&color(229, 229, 229));
            dc.DrawLine(Vector2 { X: 0.0, Y: HEADER_H - 0.5 }, Vector2 { X: w, Y: HEADER_H - 0.5 }, brush, 1.0, None);

            dc.PushAxisAlignedClip(&D2D_RECT_F { left: 0.0, top: HEADER_H, right: w, bottom: h }, D2D1_ANTIALIAS_MODE_ALIASED);
            let first = (self.scroll / ROW_H as f64).floor() as usize;
            let frac = (self.scroll - first as f64 * ROW_H as f64) as f32;
            let visible = ((h - HEADER_H) / ROW_H).ceil() as usize + 1;
            let mut text: Vec<u16> = Vec::with_capacity(64);
            for i in 0..visible {
                let row = (first + i) % ROWS;
                let top = HEADER_H + i as f32 * ROW_H - frac;
                if row % 2 == 1 {
                    brush.SetColor(&color(249, 249, 249));
                    dc.FillRectangle(&D2D_RECT_F { left: 0.0, top, right: w, bottom: top + ROW_H }, brush);
                }
                let cpu = cpu_value(row, frame);
                let mem = 5.0 + ((row * 7919) % 2000) as f32 / 3.0;
                let mut x = 0.0f32;
                for (ci, c) in COLUMNS.iter().enumerate() {
                    // Heat-map tint for the resource columns, strongest on CPU.
                    let tint = match ci {
                        3 => Some(heat(cpu)),
                        4 => Some(heat((mem / 700.0 * 60.0).min(100.0))),
                        5..=7 => Some(heat(0.0)),
                        _ => None,
                    };
                    if let Some(t) = tint {
                        brush.SetColor(&t);
                        dc.FillRectangle(&D2D_RECT_F { left: x, top, right: x + c.width, bottom: top + ROW_H }, brush);
                    }
                    text.clear();
                    let s = match ci {
                        0 => format!("{} #{row}", NAMES[row % NAMES.len()]),
                        1 => if row % 17 == 0 { "Suspended".into() } else { String::new() },
                        2 => format!("{}", 1000 + row * 4),
                        3 => format!("{cpu:.1}%"),
                        4 => format!("{mem:.1} MB"),
                        5 => format!("{:.1} MB/s", ((row * 31 + frame as usize / 20) % 50) as f32 / 10.0),
                        6 => format!("{:.1} Mbps", ((row * 13) % 30) as f32 / 10.0),
                        _ => format!("{}%", (row * 3) % 7),
                    };
                    text.extend(s.encode_utf16());
                    brush.SetColor(&color(26, 26, 26));
                    let rect = D2D_RECT_F { left: x + 8.0, top, right: x + c.width - 8.0, bottom: top + ROW_H };
                    let fmt = if c.numeric { &self.fmt_right } else { &self.fmt_left };
                    dc.DrawText(&text, fmt, &rect, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL);
                    x += c.width;
                }
            }
            dc.PopAxisAlignedClip();
        }
        Ok(())
    }
}
