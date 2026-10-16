//! Direct2D/DirectWrite drawing into composition surfaces inside the XAML tree (phase 0 spike B):
//! D3D11 device -> D2D device -> `CompositionGraphicsDevice` on the island's compositor ->
//! `CompositionDrawingSurface` -> `SpriteVisual` set as an element's child visual. Also the
//! text formats and the process icon cache shared by the grid and the charts.

use crate::log;
use std::collections::HashMap;
use tm_xaml::Windows::UI::Xaml::FrameworkElement;
use tm_xaml::Windows::UI::Xaml::Hosting::ElementCompositionPreview;
use windows::core::{w, Interface, Result, HSTRING};
use windows::Foundation::Size;
use windows::Graphics::DirectX::{DirectXAlphaMode, DirectXPixelFormat};
use windows::Graphics::SizeInt32;
use windows::UI::Composition::{CompositionDrawingSurface, CompositionGraphicsDevice, Compositor, SpriteVisual};
use windows::Win32::Foundation::{HMODULE, POINT};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED};
use windows::Win32::System::WinRT::Composition::{ICompositionDrawingSurfaceInterop, ICompositorInterop};
use windows::Win32::UI::Shell::{SHDefExtractIconW, SHGetStockIconInfo, SHGSI_ICONLOCATION, SHSTOCKICONINFO, SIID_APPLICATION};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
use windows_numerics::{Matrix3x2, Vector2};

pub struct Gfx {
    pub d2d_device: ID2D1Device,
    pub dwrite: IDWriteFactory,
    pub compositor: Compositor,
    pub graphics: CompositionGraphicsDevice,
    /// Device context used only to create bitmaps outside BeginDraw/EndDraw.
    resource_dc: ID2D1DeviceContext,
    formats: std::cell::RefCell<HashMap<(u8, u32, i32, i32, bool), IDWriteTextFormat>>,
}

impl Gfx {
    /// Creates the devices on the compositor that hosts `any_element`.
    pub fn new(any_element: &FrameworkElement) -> Result<Self> {
        unsafe {
            let mut d3d: Option<ID3D11Device> = None;
            // No driver worker threads: the NVIDIA driver otherwise starts ~25 threads per device
            // for this small 2D workload (observed: 51 of 77 threads in nvwgf2umx.dll).
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
            let hw = D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None);
            if hw.is_err() {
                log!("hardware D3D11 device failed ({hw:?}); using WARP");
                D3D11CreateDevice(None, D3D_DRIVER_TYPE_WARP, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut d3d), None, None)?;
            }
            let dxgi: IDXGIDevice = d3d.unwrap().cast()?;
            let factory: ID2D1Factory1 = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let d2d_device = factory.CreateDevice(&dxgi)?;
            let compositor = ElementCompositionPreview::GetElementVisual(any_element)?.Compositor()?;
            let interop: ICompositorInterop = compositor.cast()?;
            let graphics = interop.CreateGraphicsDevice(&d2d_device)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let resource_dc = d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)?;
            Ok(Gfx { d2d_device, dwrite, compositor, graphics, resource_dc, formats: Default::default() })
        }
    }

    /// A cached text format: Segoe UI at `size` DIPs, `weight`, left/right/center aligned,
    /// vertically centered, no wrapping, trimmed with an ellipsis.
    pub fn format(&self, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT, ellipsis: bool) -> IDWriteTextFormat {
        self.format_in(0, size, weight, align, ellipsis)
    }

    /// Segoe Fluent Icons at `size`, centered, for glyphs (chevrons, status icons).
    pub fn icon_format(&self, size: f32) -> IDWriteTextFormat {
        self.format_in(1, size, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_TEXT_ALIGNMENT_CENTER, false)
    }

    /// Segoe Fluent Icons at `size` and `weight` (DirectWrite emboldens it), centered.
    pub fn icon_format_weight(&self, size: f32, weight: DWRITE_FONT_WEIGHT) -> IDWriteTextFormat {
        self.format_in(1, size, weight, DWRITE_TEXT_ALIGNMENT_CENTER, false)
    }

    fn format_in(&self, family: u8, size: f32, weight: DWRITE_FONT_WEIGHT, align: DWRITE_TEXT_ALIGNMENT, ellipsis: bool) -> IDWriteTextFormat {
        let key = (family, size.to_bits(), weight.0, align.0, ellipsis);
        if let Some(f) = self.formats.borrow().get(&key) {
            return f.clone();
        }
        let f = unsafe {
            let f = self
                .dwrite
                .CreateTextFormat(if family == 1 { w!("Segoe Fluent Icons") } else { w!("Segoe UI") }, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, size, w!("en-us"))
                .expect("CreateTextFormat");
            let _ = f.SetTextAlignment(align);
            let _ = f.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = f.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            if ellipsis {
                if let Ok(sign) = self.dwrite.CreateEllipsisTrimmingSign(&f) {
                    let t = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                    let _ = f.SetTrimming(&t, &sign);
                }
            }
            f
        };
        self.formats.borrow_mut().insert(key, f.clone());
        f
    }

    /// The width of `text` in DIPs with `format`.
    pub fn text_width(&self, text: &[u16], format: &IDWriteTextFormat) -> f32 {
        unsafe {
            match self.dwrite.CreateTextLayout(text, format, 10000.0, 100.0) {
                Ok(l) => {
                    let mut m = DWRITE_TEXT_METRICS::default();
                    if l.GetMetrics(&mut m).is_ok() {
                        m.widthIncludingTrailingWhitespace
                    } else {
                        0.0
                    }
                }
                Err(_) => 0.0,
            }
        }
    }

    pub fn bitmap_from_pbgra(&self, w: u32, h: u32, pixels: &[u8]) -> Option<ID2D1Bitmap1> {
        unsafe {
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                dpiX: 96.0,
                dpiY: 96.0,
                bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
                colorContext: std::mem::ManuallyDrop::new(None),
            };
            self.resource_dc
                .CreateBitmap(D2D_SIZE_U { width: w, height: h }, Some(pixels.as_ptr() as *const _), w * 4, &props)
                .ok()
        }
    }
}

/// A composition surface covering one XAML element, redrawn on demand.
pub struct Surface {
    host: FrameworkElement,
    visual: SpriteVisual,
    surface: Option<CompositionDrawingSurface>,
    px_w: i32,
    px_h: i32,
    pub scale: f32,
    /// Fully painted every frame: alpha is ignored, which lets DirectWrite use ClearType
    /// (the original's grid text has ClearType's colored fringes).
    opaque: bool,
}

impl Surface {
    pub fn new(gfx: &Gfx, host: &FrameworkElement) -> Result<Self> {
        let visual = gfx.compositor.CreateSpriteVisual()?;
        ElementCompositionPreview::SetElementChildVisual(host, &visual)?;
        Ok(Surface { host: host.clone(), visual, surface: None, px_w: 0, px_h: 0, scale: 1.0, opaque: false })
    }

    /// A surface whose every pixel the caller paints opaquely; text uses ClearType.
    pub fn new_opaque(gfx: &Gfx, host: &FrameworkElement) -> Result<Self> {
        let mut s = Self::new(gfx, host)?;
        s.opaque = true;
        Ok(s)
    }

    pub fn host(&self) -> &FrameworkElement {
        &self.host
    }

    /// Size of the host element in DIPs.
    pub fn size(&self) -> (f32, f32) {
        (self.host.ActualWidth().unwrap_or(0.0) as f32, self.host.ActualHeight().unwrap_or(0.0) as f32)
    }

    /// Draws the whole surface. `f` receives the device context with the transform and DPI set
    /// so it draws in DIPs, plus the size in DIPs. Returns false when the element has no size.
    pub fn draw(&mut self, gfx: &Gfx, f: impl FnOnce(&ID2D1DeviceContext, f32, f32) -> Result<()>) -> Result<bool> {
        let (w, h) = self.size();
        if w < 1.0 || h < 1.0 {
            return Ok(false);
        }
        let scale = self.host.XamlRoot().and_then(|r| r.RasterizationScale()).unwrap_or(1.0) as f32;
        let px_w = (w * scale).ceil() as i32;
        let px_h = (h * scale).ceil() as i32;
        match &self.surface {
            Some(s) if px_w == self.px_w && px_h == self.px_h => {
                let _ = s;
            }
            Some(s) => {
                s.Resize(SizeInt32 { Width: px_w, Height: px_h })?;
            }
            None => {
                let s = gfx.graphics.CreateDrawingSurface(
                    Size { Width: px_w as f32, Height: px_h as f32 },
                    DirectXPixelFormat::B8G8R8A8UIntNormalized,
                    if self.opaque { DirectXAlphaMode::Ignore } else { DirectXAlphaMode::Premultiplied },
                )?;
                let brush = gfx.compositor.CreateSurfaceBrushWithSurface(&s)?;
                self.visual.SetBrush(&brush)?;
                self.surface = Some(s);
            }
        }
        self.px_w = px_w;
        self.px_h = px_h;
        self.scale = scale;
        self.visual.SetSize(Vector2 { X: px_w as f32 / scale, Y: px_h as f32 / scale })?;
        let interop: ICompositionDrawingSurfaceInterop = self.surface.as_ref().unwrap().cast()?;
        unsafe {
            let mut offset = POINT::default();
            let dc: ID2D1DeviceContext = interop.BeginDraw(None, &mut offset)?;
            dc.SetDpi(96.0 * scale, 96.0 * scale);
            dc.SetTransform(&Matrix3x2::translation(offset.x as f32 / scale, offset.y as f32 / scale));
            dc.SetTextAntialiasMode(if self.opaque { D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE } else { D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE });
            let r = f(&dc, w, h);
            let e = interop.EndDraw();
            r?;
            e?;
        }
        Ok(true)
    }
}

pub fn rect(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: l, top: t, right: r, bottom: b }
}

pub fn utf16(s: &str, buf: &mut Vec<u16>) {
    buf.clear();
    buf.extend(s.encode_utf16());
}

// ---------------------------------------------------------------------------------------------
// Process icons: extracted on a thread-pool thread (file I/O), turned into D2D bitmaps on the UI
// thread when the result arrives.

pub struct IconResult {
    pub key: String,
    pub size: u32,
    pub pixels: Option<Vec<u8>>,
}

pub struct IconCache {
    shared: std::sync::Arc<IconShared>,
    bitmaps: HashMap<(String, u32), Option<ID2D1Bitmap1>>,
    /// The extracted PBGRA pixels, for GDI consumers (the Details list's image list).
    pixels: HashMap<(String, u32), std::sync::Arc<Vec<u8>>>,
}

struct IconShared {
    /// Pending requests and whether a thread-pool callback is draining them.
    queue: std::sync::Mutex<(std::collections::VecDeque<(String, u32)>, bool)>,
    results: std::sync::Mutex<Vec<IconResult>>,
    notify: Box<dyn Fn() + Send + Sync>,
}

/// Drains the request queue on a system thread-pool thread (no dedicated thread).
unsafe extern "system" fn icon_worker(_: windows::Win32::System::Threading::PTP_CALLBACK_INSTANCE, ctx: *mut core::ffi::c_void) {
    let shared = unsafe { std::sync::Arc::from_raw(ctx as *const IconShared) };
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let wic: Option<IWICImagingFactory> = unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok() };
    let fallback = stock_application_icon();
    loop {
        let next = {
            let mut q = shared.queue.lock().unwrap();
            let n = q.0.pop_front();
            if n.is_none() {
                q.1 = false;
            }
            n
        };
        let Some((key, size)) = next else { break };
        let path = if key.is_empty() { fallback.clone() } else { key.clone() };
        let mut pixels = wic.as_ref().and_then(|w| extract(w, &path, size));
        if pixels.is_none() && !fallback.is_empty() && path != fallback {
            pixels = wic.as_ref().and_then(|w| extract(w, &fallback, size));
        }
        shared.results.lock().unwrap().push(IconResult { key, size, pixels });
        (shared.notify)();
    }
    drop(wic);
    unsafe { windows::Win32::System::Com::CoUninitialize() };
}

impl IconCache {
    /// `notify` runs on a pool thread after each result (it posts a window message).
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = std::sync::Arc::new(IconShared {
            queue: std::sync::Mutex::new((std::collections::VecDeque::new(), false)),
            results: std::sync::Mutex::new(Vec::new()),
            notify: Box::new(notify),
        });
        IconCache { shared, bitmaps: HashMap::new(), pixels: HashMap::new() }
    }

    fn request(&self, key: String, size: u32) {
        let start = {
            let mut q = self.shared.queue.lock().unwrap();
            q.0.push_back((key, size));
            let start = !q.1;
            q.1 = true;
            start
        };
        if start {
            let ctx = std::sync::Arc::into_raw(self.shared.clone()) as *mut core::ffi::c_void;
            unsafe {
                if windows::Win32::System::Threading::TrySubmitThreadpoolCallback(Some(icon_worker), Some(ctx), None).is_err() {
                    drop(std::sync::Arc::from_raw(ctx as *const IconShared));
                    self.shared.queue.lock().unwrap().1 = false;
                }
            }
        }
    }

    /// The bitmap for an image path at `size` pixels, or None while it is loading. An empty
    /// path stands for the stock application icon.
    pub fn get(&mut self, path: &str, size: u32) -> Option<ID2D1Bitmap1> {
        let k = (path.to_string(), size);
        match self.bitmaps.get(&k) {
            Some(b) => b.clone(),
            None => {
                self.bitmaps.insert(k, None);
                self.request(path.to_string(), size);
                None
            }
        }
    }

    /// Takes finished extractions; returns true if any arrived.
    pub fn pump(&mut self, gfx: &Gfx) -> bool {
        let mut any = false;
        let results = std::mem::take(&mut *self.shared.results.lock().unwrap());
        for r in results {
            any = true;
            let bmp = r.pixels.as_ref().and_then(|p| gfx.bitmap_from_pbgra(r.size, r.size, p));
            if let Some(p) = r.pixels {
                self.pixels.insert((r.key.clone(), r.size), std::sync::Arc::new(p));
            }
            self.bitmaps.insert((r.key, r.size), bmp);
        }
        any
    }

    /// The icon's PBGRA pixels at `size`, or None while it is loading (requests it).
    pub fn pixels(&mut self, path: &str, size: u32) -> Option<std::sync::Arc<Vec<u8>>> {
        if let Some(p) = self.pixels.get(&(path.to_string(), size)) {
            return Some(p.clone());
        }
        let _ = self.get(path, size);
        None
    }

    /// Drops every bitmap (DPI change).
    pub fn clear(&mut self) {
        self.bitmaps.clear();
        self.pixels.clear();
    }
}

fn stock_application_icon() -> String {
    unsafe {
        let mut info = SHSTOCKICONINFO { cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32, ..Default::default() };
        if SHGetStockIconInfo(SIID_APPLICATION, SHGSI_ICONLOCATION, &mut info).is_ok() {
            let n = info.szPath.iter().position(|c| *c == 0).unwrap_or(0);
            let p = String::from_utf16_lossy(&info.szPath[..n]);
            // SHDefExtractIconW takes the index through iIcon; encode it after a comma.
            return format!("{p},{}", info.iIcon);
        }
        String::new()
    }
}

fn extract(wic: &IWICImagingFactory, path: &str, size: u32) -> Option<Vec<u8>> {
    let (file, index) = match path.rsplit_once(',') {
        Some((f, i)) if i.trim_start_matches('-').chars().all(|c| c.is_ascii_digit()) && !i.is_empty() => (f, i.parse().unwrap_or(0)),
        _ => (path, 0),
    };
    unsafe {
        let mut icon = HICON::default();
        let hr = SHDefExtractIconW(&HSTRING::from(file), index, 0, Some(&mut icon), None, size);
        if hr.is_err() || icon.is_invalid() {
            return None;
        }
        let out = (|| -> Result<Vec<u8>> {
            let bmp = wic.CreateBitmapFromHICON(icon)?;
            let conv = wic.CreateFormatConverter()?;
            conv.Initialize(&bmp, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            let (mut w, mut h) = (0u32, 0u32);
            conv.GetSize(&mut w, &mut h)?;
            let mut buf = vec![0u8; (size * size * 4) as usize];
            if w == size && h == size {
                conv.CopyPixels(std::ptr::null(), size * 4, &mut buf)?;
            } else {
                let scaler = wic.CreateBitmapScaler()?;
                scaler.Initialize(&conv, size, size, WICBitmapInterpolationModeHighQualityCubic)?;
                scaler.CopyPixels(std::ptr::null(), size * 4, &mut buf)?;
            }
            Ok(buf)
        })();
        let _ = DestroyIcon(icon);
        out.ok()
    }
}
