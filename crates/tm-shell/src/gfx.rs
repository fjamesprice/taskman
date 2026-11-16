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
    let mut resolver = None;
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
        let mut pixels = wic.as_ref().and_then(|w| {
            if let Some(aumid) = key.strip_prefix(LOGO) {
                tm_data::appname::start_menu_logo_path(aumid).and_then(|f| load_image(w, &f, size))
            } else if let Some(sid) = key.strip_prefix(USER) {
                user_tile_path(sid).and_then(|f| load_image(w, &f, size))
            } else if let Some(exe) = key.strip_prefix(APP) {
                shortcut_icon(w, &mut resolver, exe, size).or_else(|| extract(w, exe, size))
            } else if let Some(img) = key.strip_prefix(IMAGE) {
                load_image(w, img, size)
            } else if let Some(file) = key.strip_prefix(FILE) {
                file_icon(w, &mut resolver, file, size)
            } else if let Some(hex) = key.strip_prefix(FILL) {
                u32::from_str_radix(hex, 16).ok().map(|c| (0..size * size).flat_map(|_| [c as u8, (c >> 8) as u8, (c >> 16) as u8, 0xFF]).collect())
            } else {
                extract(w, &path, size)
            }
        });
        if pixels.is_none() && !fallback.is_empty() && path != fallback {
            pixels = wic.as_ref().and_then(|w| extract(w, &fallback, size));
        }
        shared.results.lock().unwrap().push(IconResult { key, size, pixels });
        (shared.notify)();
    }
    drop(wic);
    drop(resolver);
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

/// Icon key prefix: the immersive app's logo for the AUMID that follows
/// (`tm_data::appname::start_menu_logo_path`).
pub const LOGO: &str = "logo:";
/// Icon key prefix: a desktop process by image path, shown with its Start menu shortcut's icon
/// when it has one, else the file's own.
pub const APP: &str = "app:";
/// Icon key prefix: the account picture of the user whose SID string follows (Users rows).
pub const USER: &str = "user:";
/// Icon key prefix: an image file, loaded as a logo (packaged startup tasks).
pub const IMAGE: &str = "img:";
/// Icon key prefix: a file's Start menu shortcut icon or its own icon, or for a file that
/// doesn't exist the icon of its type
/// (Startup apps rows; observed: a missing .exe shows the generic program icon, a path without
/// an extension the blank document).
pub const FILE: &str = "file:";
/// Icon key prefix: a solid square of the RGB hex color that follows (App history's packages
/// of several apps: observed a 16 px #404040 square, the original's logo load leaving the
/// icon empty).
pub const FILL: &str = "fill:";

fn file_icon(wic: &IWICImagingFactory, resolver: &mut Option<windows::core::IUnknown>, path: &str, size: u32) -> Option<Vec<u8>> {
    use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
    use windows::Win32::UI::Shell::{PathFileExistsW, SHGetFileInfoW, SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES};
    unsafe {
        if !path.starts_with(r"\\") && PathFileExistsW(&HSTRING::from(path)).is_ok() {
            // observed: as for a desktop process, the Start menu shortcut's icon first
            // (Folding@home's HideConsole.exe shows its shortcut's icon)
            if let Some(p) = shortcut_icon(wic, resolver, path, size).or_else(|| extract(wic, path, size)) {
                return Some(p);
            }
        }
        let mut info = SHFILEINFOW::default();
        let w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let ok = SHGetFileInfoW(windows::core::PCWSTR(w.as_ptr()), FILE_ATTRIBUTE_NORMAL, Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES);
        if ok == 0 || info.hIcon.is_invalid() {
            return None;
        }
        let out = icon_pixels(wic, info.hIcon, size);
        let _ = DestroyIcon(info.hIcon);
        out
    }
}

/// The account picture's file (`WdcUserMonitor::_SetSessionIcon` 0x1400888f8):
/// `CLSID_UserTileStore` {09c5dd34-009d-40fa-bcb9-0165ad0c15d4} as
/// {fb69bc98-66a0-47ba-8b1d-f79b9e842bbc}, vtable slot 0x30 with the SID string, which returns
/// the image's path; the original loads it as it loads a logo (`_SetIcon` -> `QueueIconRequest`).
fn user_tile_path(sid: &str) -> Option<String> {
    use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};
    const CLSID: GUID = GUID::from_u128(0x09c5dd34_009d_40fa_bcb9_0165ad0c15d4);
    const IID: GUID = GUID::from_u128(0xfb69bc98_66a0_47ba_8b1d_f79b9e842bbc);
    type GetTile = unsafe extern "system" fn(*mut core::ffi::c_void, PCWSTR, *mut PWSTR) -> HRESULT;
    if sid.is_empty() {
        return None;
    }
    unsafe {
        let unk: windows::core::IUnknown = CoCreateInstance(&CLSID, None, CLSCTX_INPROC_SERVER).ok()?;
        let mut store = std::ptr::null_mut();
        unk.query(&IID, &mut store).ok().ok()?;
        let store = windows::core::IUnknown::from_raw(store);
        let raw = store.as_raw();
        let get: GetTile = std::mem::transmute(*(*(raw as *const *const usize)).add(0x30 / 8));
        let w: Vec<u16> = sid.encode_utf16().chain(Some(0)).collect();
        let mut path = PWSTR::null();
        let hr = get(raw, PCWSTR(w.as_ptr()), &mut path);
        if hr.is_err() || path.is_null() {
            return None;
        }
        let out = path.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(path.0 as *const _));
        out
    }
}

/// Loads an image file the way the original loads an immersive app's logo
/// (`RuntimeIconFactory::LoadImageFileAsIcon` 0x140076128 -> `LoadBitmapFromFileEx` ->
/// `ConvertWICBitmapToHBITMAP` 0x14007674c): decoded to 32bpp BGRA with straight alpha, then
/// fitted into `size` x `size` keeping its aspect (`ScaleWICBitmapSource` 0x140076974, MulDiv
/// on the shorter side) with the Fant scaler, at the top left of the image list's cell.
fn load_image(wic: &IWICImagingFactory, path: &str, size: u32) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::GENERIC_READ;
    unsafe {
        (|| -> Result<Vec<u8>> {
            let dec = wic.CreateDecoderFromFilename(&HSTRING::from(path), None, GENERIC_READ, WICDecodeMetadataCacheOnDemand)?;
            let frame = dec.GetFrame(0)?;
            let conv = wic.CreateFormatConverter()?;
            conv.Initialize(&frame, &GUID_WICPixelFormat32bppBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            let (mut w0, mut h0) = (0u32, 0u32);
            conv.GetSize(&mut w0, &mut h0)?;
            let muldiv = |a: u32, b: u32, c: u32| ((a as u64 * b as u64 + c as u64 / 2) / c.max(1) as u64).max(1) as u32;
            let (w, h) = if w0 > h0 { (size, muldiv(size, h0, w0)) } else { (muldiv(size, w0, h0), size) };
            let scaler = wic.CreateBitmapScaler()?;
            scaler.Initialize(&conv, w, h, WICBitmapInterpolationModeFant)?;
            let pre = wic.CreateFormatConverter()?;
            pre.Initialize(&scaler, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            let mut img = vec![0u8; (w * h * 4) as usize];
            pre.CopyPixels(std::ptr::null(), w * 4, &mut img)?;
            let mut buf = vec![0u8; (size * size * 4) as usize];
            for y in 0..h.min(size) as usize {
                let n = (w.min(size) * 4) as usize;
                buf[y * size as usize * 4..][..n].copy_from_slice(&img[y * w as usize * 4..][..n]);
            }
            Ok(buf)
        })()
        .ok()
    }
}

/// The icon of the Start menu shortcut for an executable, as the original's desktop rows get
/// it (`RuntimeIconFactory::GetShortcutIcon` 0x14001c990 with no process id): the
/// `IAppResolver_8` of `CLSID_StartMenuCacheAndAppResolver` finds the best shortcut for the
/// path (vtable slot 0x48, `GetBestShortcutAndAppIDForAppPath`), and its icon comes from the
/// system image list (`SHGetFileInfoW(SHGFI_PIDL | SHGFI_SYSICONINDEX)`, `SHIL_SMALL`). A
/// packaged app's entry carries the package logo (Windows Terminal). None without a shortcut.
fn shortcut_icon(wic: &IWICImagingFactory, resolver: &mut Option<windows::core::IUnknown>, exe: &str, size: u32) -> Option<Vec<u8>> {
    use windows::core::{GUID, HRESULT, PCWSTR, PWSTR};
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Controls::{IImageList, ILD_TRANSPARENT};
    use windows::Win32::UI::Shell::{SHGetFileInfoW, SHGetIDListFromObject, SHGetImageList, IShellItem, SHFILEINFOW, SHGFI_PIDL, SHGFI_SYSICONINDEX, SHIL_EXTRALARGE, SHIL_JUMBO, SHIL_LARGE, SHIL_SMALL};
    const CLSID: GUID = GUID::from_u128(0x660b90c8_73a9_4b58_8cae_355b7f55341b);
    const IID_APP_RESOLVER_8: GUID = GUID::from_u128(0xde25675a_72de_44b4_9373_05170450c140);
    type BestShortcut = unsafe extern "system" fn(*mut core::ffi::c_void, PCWSTR, *mut *mut core::ffi::c_void, *mut PWSTR) -> HRESULT;
    unsafe {
        if resolver.is_none() {
            let unk: windows::core::IUnknown = CoCreateInstance(&CLSID, None, CLSCTX_INPROC_SERVER).ok()?;
            let mut r = std::ptr::null_mut();
            unk.query(&IID_APP_RESOLVER_8, &mut r).ok().ok()?;
            *resolver = Some(windows::core::IUnknown::from_raw(r));
        }
        let r = resolver.as_ref()?.as_raw();
        let get: BestShortcut = std::mem::transmute(*(*(r as *const *const usize)).add(0x48 / 8));
        let w: Vec<u16> = exe.encode_utf16().chain(Some(0)).collect();
        let (mut item, mut appid) = (std::ptr::null_mut(), PWSTR::null());
        let hr = get(r, PCWSTR(w.as_ptr()), &mut item, &mut appid);
        if !appid.is_null() {
            CoTaskMemFree(Some(appid.0 as *const _));
        }
        if hr.is_err() || item.is_null() {
            return None;
        }
        let item = IShellItem::from_raw(item);
        let pidl = SHGetIDListFromObject(&item).ok()?;
        let mut info = SHFILEINFOW::default();
        let ok = SHGetFileInfoW(PCWSTR(pidl as *const u16), Default::default(), Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32, SHGFI_PIDL | SHGFI_SYSICONINDEX);
        CoTaskMemFree(Some(pidl as *const _));
        if ok == 0 {
            return None;
        }
        // the original is system DPI aware and always takes the small list; other sizes take
        // the next list up and scale
        let small = windows::Win32::UI::WindowsAndMessaging::GetSystemMetrics(windows::Win32::UI::WindowsAndMessaging::SM_CXSMICON) as u32;
        let which = if size <= small { SHIL_SMALL } else if size <= 32 { SHIL_LARGE } else if size <= 48 { SHIL_EXTRALARGE } else { SHIL_JUMBO };
        let list: IImageList = SHGetImageList(which as i32).ok()?;
        let icon = list.GetIcon(info.iIcon, ILD_TRANSPARENT.0).ok()?;
        let out = icon_pixels(wic, icon, size);
        let _ = DestroyIcon(icon);
        out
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
        let out = icon_pixels(wic, icon, size);
        let _ = DestroyIcon(icon);
        out
    }
}

/// Which pixels of a `size` x `size` color icon its AND mask makes transparent.
fn icon_mask(icon: HICON, size: u32) -> Option<Vec<bool>> {
    use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS};
    use windows::Win32::UI::WindowsAndMessaging::{GetIconInfo, ICONINFO};
    unsafe {
        let mut ii = ICONINFO::default();
        GetIconInfo(icon, &mut ii).ok()?;
        let out = (|| {
            if ii.hbmMask.is_invalid() || ii.hbmColor.is_invalid() {
                return None;
            }
            let dc = CreateCompatibleDC(None);
            let mut bi = BITMAPINFO::default();
            bi.bmiHeader = BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: size as i32, biHeight: -(size as i32), biPlanes: 1, biBitCount: 32, ..Default::default() };
            let mut px = vec![0u32; (size * size) as usize];
            let n = GetDIBits(dc, ii.hbmMask, 0, size, Some(px.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
            let _ = DeleteDC(dc);
            (n == size as i32).then(|| px.iter().map(|&p| p & 0xFFFFFF != 0).collect())
        })();
        let _ = DeleteObject(ii.hbmMask.into());
        if !ii.hbmColor.is_invalid() {
            let _ = DeleteObject(ii.hbmColor.into());
        }
        out
    }
}

/// An icon handle's PBGRA pixels at `size`, with its own WIC factory (for one-off icons such as
/// the Services list's).
pub fn hicon_pixels(icon: HICON, size: u32) -> Option<Vec<u8>> {
    let wic: IWICImagingFactory = unsafe { windows::Win32::System::Com::CoCreateInstance(&CLSID_WICImagingFactory, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER) }.ok()?;
    icon_pixels(&wic, icon, size)
}

/// An icon's PBGRA pixels at `size` (scaled when the icon has another size).
fn icon_pixels(wic: &IWICImagingFactory, icon: HICON, size: u32) -> Option<Vec<u8>> {
    unsafe {
        let out = (|| -> Result<Vec<u8>> {
            let bmp = wic.CreateBitmapFromHICON(icon)?;
            let conv = wic.CreateFormatConverter()?;
            conv.Initialize(&bmp, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
            let (mut w, mut h) = (0u32, 0u32);
            conv.GetSize(&mut w, &mut h)?;
            let mut buf = vec![0u8; (size * size * 4) as usize];
            if w == size && h == size {
                conv.CopyPixels(std::ptr::null(), size * 4, &mut buf)?;
                // observed: where the icon's AND mask is set the original shows nothing, even
                // under a partly opaque alpha (Discord's edge pixels at 51/255)
                if let Some(mask) = icon_mask(icon, size) {
                    for (i, px) in buf.chunks_exact_mut(4).enumerate() {
                        if mask[i] {
                            px.fill(0);
                        }
                    }
                }
            } else {
                let scaler = wic.CreateBitmapScaler()?;
                scaler.Initialize(&conv, size, size, WICBitmapInterpolationModeHighQualityCubic)?;
                scaler.CopyPixels(std::ptr::null(), size * 4, &mut buf)?;
            }
            Ok(buf)
        })();
        out.ok()
    }
}
