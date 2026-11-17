//! Theme state for the Direct2D content: light, dark or high contrast, and the colors the grid
//! and charts use in each. XAML follows `RequestedTheme` on the root element; this module
//! mirrors the same decision for the pixels XAML doesn't draw.

use windows::UI::ViewManagement::{UIColorType, UISettings};
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Gdi::{GetSysColor, COLOR_BTNFACE, COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_HOTLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
    HighContrast,
}

/// Settings > App theme, persisted as `AppTheme` (0 system, 1 light, 2 dark; the order of
/// `SettingsPage_AppTheme_Option*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AppTheme {
    #[default]
    System,
    Light,
    Dark,
}

impl AppTheme {
    pub fn from_index(i: i32) -> Self {
        match i {
            1 => AppTheme::Light,
            2 => AppTheme::Dark,
            _ => AppTheme::System,
        }
    }
    pub fn index(self) -> i32 {
        self as i32
    }
}

pub fn high_contrast() -> bool {
    let mut hc = HIGHCONTRASTW { cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    unsafe {
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, hc.cbSize, Some(&mut hc as *mut _ as *mut _), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)).is_ok()
            && (hc.dwFlags & HCF_HIGHCONTRASTON) == HCF_HIGHCONTRASTON
    }
}

/// `AppsUseLightTheme` (0 = dark), the value Settings > Personalization > Colors writes.
pub fn system_uses_dark() -> bool {
    let mut v = 1u32;
    let mut size = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            windows::core::w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            windows::core::w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut size),
        )
    };
    r.is_ok() && v == 0
}

pub fn resolve(app: AppTheme) -> Mode {
    if high_contrast() {
        return Mode::HighContrast;
    }
    match app {
        AppTheme::Light => Mode::Light,
        AppTheme::Dark => Mode::Dark,
        AppTheme::System => {
            if system_uses_dark() {
                Mode::Dark
            } else {
                Mode::Light
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rgba(pub f32, pub f32, pub f32, pub f32);

impl Rgba {
    pub const fn hex(rgb: u32) -> Self {
        Rgba(((rgb >> 16) & 0xff) as f32 / 255.0, ((rgb >> 8) & 0xff) as f32 / 255.0, (rgb & 0xff) as f32 / 255.0, 1.0)
    }
    pub fn with_alpha(self, a: f32) -> Self {
        Rgba(self.0, self.1, self.2, a)
    }
    pub fn d2d(self) -> D2D1_COLOR_F {
        D2D1_COLOR_F { r: self.0, g: self.1, b: self.2, a: self.3 }
    }
    pub fn from_colorref(c: u32) -> Self {
        Rgba((c & 0xff) as f32 / 255.0, ((c >> 8) & 0xff) as f32 / 255.0, ((c >> 16) & 0xff) as f32 / 255.0, 1.0)
    }
    fn from_ui(c: windows::UI::Color) -> Self {
        Rgba(c.R as f32 / 255.0, c.G as f32 / 255.0, c.B as f32 / 255.0, 1.0)
    }
}

/// Colors for the Direct2D grid and charts.
#[derive(Clone, Debug)]
pub struct Palette {
    pub mode: Mode,
    pub background: Rgba,
    pub text: Rgba,
    pub text_secondary: Rgba,
    pub divider: Rgba,
    /// The header's hover, focus and drag-ghost fill: a layer over the separators.
    pub header_hover: Rgba,
    pub row_hover: Rgba,
    pub row_selected: Rgba,
    pub selected_text: Rgba,
    pub chevron: Rgba,
    pub focus: Rgba,
    /// The square between the two scroll bars.
    pub scroll_corner: Rgba,
    /// Heat-map tint per level 0-5, alpha included.
    pub heat: [Rgba; 6],
    /// Text color on a level-4/5 cell, where the tint is opaque.
    pub heat_text_strong: Rgba,
    pub accent: Rgba,
    /// A DirectUI link's text (App history's "Delete usage history"; measured #99EBFF in dark
    /// with a system accent whose third light shade is #D9E6EA, so not taken from the accent;
    /// light and High Contrast not measured).
    pub link: Rgba,
    pub chart_cpu: Rgba,
    pub chart_memory: Rgba,
    pub chart_disk: Rgba,
    pub chart_network: Rgba,
    pub chart_gpu: Rgba,
    pub chart_grid: Rgba,
}

/// Alphas of `TmGetHeatMappedColor`'s rejuvenated tables (columns.md section 4).
const HEAT_ALPHA_LIGHT: [u8; 6] = [0x00, 0x1F, 0x54, 0xA8, 0xFF, 0xE0];
const HEAT_ALPHA_DARK: [u8; 6] = [0x00, 0x2B, 0x73, 0xBA, 0xFF, 0xFF];
const HEAT_ALPHA_HC: [u8; 6] = [0x00, 0xBD, 0xBD, 0xBD, 0xFF, 0xE1];
const HEAT_RGB_HC: [u32; 6] = [0, 0x4B6F9B, 0x42628A, 0x3A5678, 0x324A67, 0x2B3F5A];

/// The original paints each heat cell twice, so a cell shows the tint at
/// `1 - (1 - a)^2` (observed: dark level 1 #22242A and level 2 #2C3240 over #191919 with
/// AccentDark2 #343C51 match alphas 0x2B and 0x73 applied twice, to within one unit).
fn doubled(a: u8) -> f32 {
    let a = a as f32 / 255.0;
    1.0 - (1.0 - a) * (1.0 - a)
}

fn accent(t: UIColorType, fallback: u32) -> Rgba {
    UISettings::new().and_then(|s| s.GetColorValue(t)).map(Rgba::from_ui).unwrap_or(Rgba::hex(fallback))
}

impl Palette {
    pub fn new(mode: Mode) -> Self {
        match mode {
            Mode::Dark => {
                // Accent fallbacks are LoadHeatMapDefaultColor's (#003D92 / #005EB7).
                let a2 = accent(UIColorType::AccentDark2, 0x003D92);
                let a1 = accent(UIColorType::AccentDark1, 0x005EB7);
                let mut heat = [Rgba(0.0, 0.0, 0.0, 0.0); 6];
                for i in 1..6 {
                    heat[i] = (if i == 5 { a1 } else { a2 }).with_alpha(doubled(HEAT_ALPHA_DARK[i]));
                }
                Palette {
                    mode,
                    background: Rgba::hex(0x191919),
                    text: Rgba::hex(0xFFFFFF),
                    text_secondary: Rgba::hex(0xCDCDCD),
                    // observed: #2D2D2D over the list, (49,50,53) over a heat cell: #3D3D3D at
                    // 142/255
                    divider: Rgba(61.0 / 255.0, 61.0 / 255.0, 61.0 / 255.0, 142.0 / 255.0),
                    // observed: #191919 -> #272727 and a separator's #2D2D2D -> #3A3A3A under it
                    header_hover: Rgba(1.0, 1.0, 1.0, 15.0 / 255.0),
                    // observed: each layer (group hover, row hover, selection) is white at
                    // 15/255 (#191919 -> #272727 -> #343434)
                    row_hover: Rgba(1.0, 1.0, 1.0, 15.0 / 255.0),
                    row_selected: Rgba(1.0, 1.0, 1.0, 15.0 / 255.0),
                    selected_text: Rgba::hex(0xFFFFFF),
                    chevron: Rgba::hex(0xD9D9D9),
                    focus: Rgba::hex(0xFFFFFF),
                    scroll_corner: Rgba::hex(0x171717),
                    heat,
                    heat_text_strong: Rgba::hex(0xFFFFFF),
                    accent: accent(UIColorType::AccentLight2, 0x60CCFE),
                    link: Rgba::hex(0x99EBFF),
                    chart_cpu: Rgba::hex(0x117DBB),
                    chart_memory: Rgba::hex(0x9B3EC4),
                    chart_disk: Rgba::hex(0x4DA60C),
                    chart_network: Rgba::hex(0xA74F01),
                    chart_gpu: Rgba::hex(0x1191C2),
                    chart_grid: Rgba(1.0, 1.0, 1.0, 0.10),
                }
            }
            Mode::Light => {
                let a2 = accent(UIColorType::AccentLight2, 0x60CCFE);
                let a1 = accent(UIColorType::AccentLight1, 0x0093F9);
                let mut heat = [Rgba(0.0, 0.0, 0.0, 0.0); 6];
                for i in 1..6 {
                    heat[i] = (if i == 5 { a1 } else { a2 }).with_alpha(doubled(HEAT_ALPHA_LIGHT[i]));
                }
                Palette {
                    mode,
                    background: Rgba::hex(0xFFFFFF),
                    // measured: the grid's cell text and App history's line are #000000 (the
                    // DirectUI theme's WindowText), on Processes as on the phase 5 pages
                    text: Rgba::hex(0x000000),
                    text_secondary: Rgba::hex(0x616161),
                    divider: Rgba::hex(0xE9E9E9),
                    // observed #F5F5F5 on white, a layer as in dark (inferred)
                    header_hover: Rgba(0.0, 0.0, 0.0, 10.0 / 255.0),
                    // observed: hover and selection both #F6F6F6 on white (black at 9/255),
                    // under the heat tint like dark's layers
                    row_hover: Rgba(0.0, 0.0, 0.0, 9.0 / 255.0),
                    row_selected: Rgba(0.0, 0.0, 0.0, 9.0 / 255.0),
                    selected_text: Rgba::hex(0x000000),
                    // observed: #8B8B8B at full coverage in light (#D9D9D9 in dark)
                    chevron: Rgba::hex(0x8B8B8B),
                    focus: Rgba::hex(0x000000),
                    scroll_corner: Rgba::hex(0xF0F0F0),
                    heat,
                    heat_text_strong: Rgba::hex(0x000000),
                    accent: accent(UIColorType::AccentDark1, 0x005EB7),
                    link: Rgba::hex(0x003E92),
                    chart_cpu: Rgba::hex(0x117DBB),
                    chart_memory: Rgba::hex(0x8B12AE),
                    chart_disk: Rgba::hex(0x4DA60C),
                    chart_network: Rgba::hex(0xA74F01),
                    chart_gpu: Rgba::hex(0x1191C2),
                    chart_grid: Rgba(0.0, 0.0, 0.0, 0.10),
                }
            }
            Mode::HighContrast => {
                let sys = |i| Rgba::from_colorref(unsafe { GetSysColor(i) });
                let mut heat = [Rgba(0.0, 0.0, 0.0, 0.0); 6];
                // painted twice as in dark and light (measured in High Contrast Black over
                // #202020: level 1 #486A93, level 2 #405E83)
                for i in 1..6 {
                    heat[i] = Rgba::hex(HEAT_RGB_HC[i]).with_alpha(doubled(HEAT_ALPHA_HC[i]));
                }
                Palette {
                    mode,
                    background: sys(COLOR_WINDOW),
                    text: sys(COLOR_WINDOWTEXT),
                    text_secondary: sys(COLOR_WINDOWTEXT),
                    // observed: WindowText for the column separators and the header's bottom line
                    divider: sys(COLOR_WINDOWTEXT),
                    header_hover: sys(COLOR_HIGHLIGHT),
                    row_hover: sys(COLOR_HOTLIGHT),
                    row_selected: sys(COLOR_HIGHLIGHT),
                    selected_text: sys(COLOR_HIGHLIGHTTEXT),
                    // measured in High Contrast Black (#6E6E6E at full coverage over #202020);
                    // not a system colour of the scheme, so its source is unknown and other
                    // contrast themes may differ
                    chevron: Rgba::hex(0x6E6E6E),
                    focus: sys(COLOR_WINDOWTEXT),
                    scroll_corner: sys(COLOR_BTNFACE),
                    heat,
                    heat_text_strong: sys(COLOR_WINDOWTEXT),
                    accent: sys(COLOR_HIGHLIGHT),
                    link: sys(COLOR_HOTLIGHT),
                    chart_cpu: sys(COLOR_HIGHLIGHT),
                    chart_memory: sys(COLOR_HIGHLIGHT),
                    chart_disk: sys(COLOR_HIGHLIGHT),
                    chart_network: sys(COLOR_HIGHLIGHT),
                    chart_gpu: sys(COLOR_HIGHLIGHT),
                    chart_grid: sys(COLOR_BTNFACE),
                }
            }
        }
    }
}

/// `CpuHeatMap::RefreshColors` (the rejuvenated view, not high contrast): each level's colour
/// from the heat table `g_heatmapColorsDarkMode`/`LightMode` (level 0 transparent black, 1-4
/// AccentDark2/AccentLight2, 5 AccentDark1/AccentLight1, as `LoadHeatMapDefaultColor` fills
/// them) with the table's alpha, painted once (measured: 30 % #252932 over #191919 with
/// AccentDark2 #343C51). In high contrast the original reads TASKMANAGER parts 26-31; the
/// clone takes the grid's contrast table (not compared).
pub fn cpu_heat_colors(mode: Mode) -> [Rgba; 6] {
    let (rgb, alpha): ([Rgba; 2], &[u8; 6]) = match mode {
        Mode::Dark => ([accent(UIColorType::AccentDark2, 0x003D92), accent(UIColorType::AccentDark1, 0x005EB7)], &HEAT_ALPHA_DARK),
        Mode::Light => ([accent(UIColorType::AccentLight2, 0x60CCFE), accent(UIColorType::AccentLight1, 0x0093F9)], &HEAT_ALPHA_LIGHT),
        Mode::HighContrast => {
            let mut out = [Rgba(0.0, 0.0, 0.0, 0.0); 6];
            for i in 1..6 {
                out[i] = Rgba::hex(HEAT_RGB_HC[i]).with_alpha(HEAT_ALPHA_HC[i] as f32 / 255.0);
            }
            return out;
        }
    };
    let mut out = [Rgba(0.0, 0.0, 0.0, 0.0); 6];
    for i in 1..6 {
        out[i] = (if i == 5 { rgb[1] } else { rgb[0] }).with_alpha(alpha[i] as f32 / 255.0);
    }
    out
}

/// `c` (with alpha) over the opaque `bg`, rounded to 8 bits per channel as GDI and DirectUI
/// blend: (c x a + bg x (255 - a)) / 255, to the nearest.
pub fn blend_over(bg: Rgba, c: Rgba) -> Rgba {
    let a = (c.3 * 255.0).round();
    let ch = |f: f32, b: f32| (((f * 255.0).round() * a + (b * 255.0).round() * (255.0 - a)) / 255.0).round() / 255.0;
    Rgba(ch(c.0, bg.0), ch(c.1, bg.1), ch(c.2, bg.2), 1.0)
}

/// `GetColorPalette` colour 5, the heat-map border of a parked processor (measured: #2C2C2C in
/// dark, #EBEBEB in light).
pub fn palette5(mode: Mode) -> Rgba {
    match mode {
        Mode::Dark => Rgba::hex(0x2C2C2C),
        Mode::Light => Rgba::hex(0xEBEBEB),
        Mode::HighContrast => Rgba::from_colorref(unsafe { GetSysColor(COLOR_WINDOWTEXT) }),
    }
}

/// `TmGetHeatMappedColor`: the first level whose threshold is >= the value; 0 % is level 1.
/// The Memory column's level-1 threshold is 2 (`SetHeatmappedColorForCell`).
pub fn heat_level(value: f64, memory: bool) -> usize {
    let t1 = if memory { 2.0 } else { 1.0 };
    let thresholds = [t1, 40.0, 60.0, 80.0, 100.0];
    for (i, t) in thresholds.iter().enumerate() {
        if value <= *t {
            return i + 1;
        }
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levels() {
        assert_eq!(heat_level(0.0, false), 1);
        assert_eq!(heat_level(1.0, false), 1);
        assert_eq!(heat_level(1.1, false), 2);
        assert_eq!(heat_level(1.9, true), 1);
        assert_eq!(heat_level(40.0, false), 2);
        assert_eq!(heat_level(60.1, false), 4);
        assert_eq!(heat_level(100.0, false), 5);
        assert_eq!(heat_level(150.0, false), 1);
    }

    #[test]
    fn doubled_alpha_matches_screenshot() {
        // AccentDark2 #343C51 over #191919: level 1 -> #22242A, level 2 -> #2C3240.
        let over = |c: f32, a: f32| (25.0 + (c - 25.0) * a).round() as i32;
        let a1 = doubled(0x2B);
        let a2 = doubled(0x73);
        let close = |got: (i32, i32, i32), want: (i32, i32, i32)| (got.0 - want.0).abs() <= 1 && (got.1 - want.1).abs() <= 1 && (got.2 - want.2).abs() <= 1;
        assert!(close((over(52.0, a1), over(60.0, a1), over(81.0, a1)), (0x22, 0x24, 0x2A)));
        assert!(close((over(52.0, a2), over(60.0, a2), over(81.0, a2)), (0x2C, 0x32, 0x40)));
    }
}
