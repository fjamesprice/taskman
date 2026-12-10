//! The shell: XAML island in the main window, NavigationView with the pages, filter box,
//! command bars, settings view model, theme following, data updates and the message loop.
//!
//! XAML event handlers never touch the shell state directly: they push an `Ev` onto a queue
//! and post `WM_APP_EVENTS`; the window procedure drains the queue with the state borrowed.
//! That keeps XAML re-entrancy (events raised while we call into XAML) away from the RefCell.

use crate::data::{DataPump, UiData, WM_APP_DATA};
use crate::gfx::{Gfx, IconCache};
use crate::grid::{Grid, Outcome};
use crate::listview::{DetailsList, ListEvent, ListKind};
use crate::menus;
use crate::perf::PerfPage;
use crate::theme::{self, AppTheme, Mode, Palette};
use crate::vm::{self, Vm};
use crate::window;
use crate::{log, mdd, xamlapp};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use tm_settings::{keys, RefreshRate, Settings};
use tm_xaml::Microsoft::UI::Xaml::Controls::{
    NavigationView, NavigationViewItemBase, NavigationViewItemInvokedEventArgs, NavigationViewSelectionChangedEventArgs, XamlControlsResources,
};
use tm_xaml::Windows::UI::Xaml::Controls::Primitives::ButtonBase;
use tm_xaml::Windows::UI::Xaml::Controls::{ColumnDefinition, MenuFlyoutItem, Grid as XGrid, Panel, ScrollViewer, ScrollViewerViewChangedEventArgs, TextBox, TextChangedEventArgs, TextChangedEventHandler, ToggleMenuFlyoutItem, ToolTip};
use tm_xaml::Windows::UI::Xaml::Hosting::{DesktopWindowXamlSource, WindowsXamlManager};
use tm_xaml::Windows::UI::Xaml::Input::{
    DoubleTappedEventHandler, DoubleTappedRoutedEventArgs, KeyEventHandler, KeyRoutedEventArgs, PointerEventHandler, PointerRoutedEventArgs, RightTappedEventHandler,
    RightTappedRoutedEventArgs,
};
use tm_xaml::Windows::UI::Xaml::Markup::XamlReader;
use tm_xaml::Windows::UI::Xaml::Media::CompositionTarget;
use tm_xaml::Windows::UI::Xaml::{
    Application, ElementTheme, FocusState, FrameworkElement, GridLength, GridUnitType, ResourceDictionary, RoutedEventHandler, SizeChangedEventHandler, UIElement, Visibility, XamlRoot,
    XamlRootChangedEventArgs,
};
use tm_xaml::Windows::Win32::System::WinRT::Xaml::{IDesktopWindowXamlSourceNative, IDesktopWindowXamlSourceNative2};
use windows::core::{Interface, Result, HSTRING};
use windows::Foundation::{EventHandler, TypedEventHandler};
use windows::Win32::Foundation::*;
use windows::Win32::System::WinRT::{RoInitialize, RO_INIT_SINGLETHREADED};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus, VK_CONTROL, VK_F, VK_F5, VK_MENU, VK_SHIFT, VK_TAB};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_core::{IInspectable, Ref};

const WM_APP_EVENTS: u32 = WM_APP + 2;
const WM_APP_ICONS: u32 = WM_APP + 3;
/// Single-instance activation (`SingleInstance::CheckForOtherInstance`): wParam is the tab id
/// to show (or `u32::MAX`), and the running instance replies 0x4D3.
pub const WM_TM_ACTIVATE: u32 = 0x4D3;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PageId {
    Processes,
    Performance,
    AppHistory,
    StartupApps,
    Users,
    Details,
    Services,
    Settings,
}

impl PageId {
    pub const NAV: [PageId; 7] = [PageId::Processes, PageId::Performance, PageId::AppHistory, PageId::StartupApps, PageId::Users, PageId::Details, PageId::Services];

    pub fn tag(self) -> &'static str {
        match self {
            PageId::Processes => "Processes",
            PageId::Performance => "Performance",
            PageId::AppHistory => "AppHistory",
            PageId::StartupApps => "StartupApps",
            PageId::Users => "Users",
            PageId::Details => "Details",
            PageId::Services => "Services",
            PageId::Settings => "Settings",
        }
    }

    /// Case-insensitive tag lookup (`--page details`).
    pub fn from_name(t: &str) -> Option<Self> {
        PageId::NAV.into_iter().chain([PageId::Settings]).find(|p| p.tag().eq_ignore_ascii_case(t))
    }

    fn from_tag(t: &str) -> Option<Self> {
        PageId::NAV.into_iter().chain([PageId::Settings]).find(|p| p.tag() == t)
    }

    fn item_name(self) -> &'static str {
        match self {
            PageId::Processes => "ProcessesPage_Title",
            PageId::Performance => "PerformancePage_Title",
            PageId::AppHistory => "AppHistoryPage_Title",
            PageId::StartupApps => "StartupAppsPage_Title",
            PageId::Users => "UsersPage_Title",
            PageId::Details => "DetailsPage_Title",
            PageId::Services => "ServicesPage_Title",
            PageId::Settings => "",
        }
    }

    fn xaml(self) -> &'static str {
        use tm_res::xaml::*;
        match self {
            PageId::Processes => PROCESSES,
            PageId::Performance => PERFORMANCE,
            PageId::AppHistory => APP_HISTORY,
            PageId::StartupApps => STARTUP_APPS,
            PageId::Users => USERS,
            PageId::Details => DETAILS,
            PageId::Services => SERVICES,
            PageId::Settings => SETTINGS,
        }
    }

    /// wParam of the 0x4D3 activation message: the navigation index, 7 for Settings.
    pub fn activation_id(self) -> usize {
        if self == PageId::Settings {
            7
        } else {
            self.index() as usize
        }
    }

    /// Index in the Default start page combo box and in the `DefaultStartPage` setting
    /// (`SettingsPage_DefaultPage_Option*Page2` order).
    pub fn from_index(i: u64) -> Option<Self> {
        PageId::NAV.get(i as usize).copied()
    }

    pub fn index(self) -> u64 {
        PageId::NAV.iter().position(|p| *p == self).unwrap_or(0) as u64
    }
}

pub struct Config {
    pub settings_path: PathBuf,
    /// Page from the command line (`startup`) or the activation message.
    pub start_page: Option<PageId>,
    pub always_on_top: bool,
    pub exit_after: Option<f64>,
    pub self_pid: u32,
    pub show_cmd: SHOW_WINDOW_CMD,
}

#[derive(Debug)]
enum Ev {
    Navigate(PageId),
    SelectNav(PageId),
    Invoked(String),
    PaneOpened(bool),
    FilterChanged,
    ResetFilter,
    FocusFilter,
    FilterFocus(bool),
    Activation,
    Scroll(PageId),
    Resize(PageId),
    Pointer(PageId, PtrKind, f32, f32),
    /// Mouse wheel over a list: delta, horizontal.
    Wheel(PageId, i16, bool),
    /// Mouse wheel over the Performance page: delta and position.
    PerfWheel(i16, f32, f32),
    /// A key in the Performance page's DirectUIHWND: virtual key, Shift held.
    PerfKey(u16, bool),
    Header(PageId, PtrKind, f32, f32),
    GridFocus(PageId, bool),
    /// Tab from the XAML content reached the page's list (true: forward, onto its header).
    EnterList(bool),
    /// Tab (true) or Shift+Tab past the end of the island's tab order.
    IslandBoundary(bool),
    /// Tab out of the list: focus the XAML element it leaves to (true: backward).
    FocusAfterList(bool),
    List(ListEvent),
    /// The Select columns dialog closed (true: OK).
    ColumnsDialogDone(bool),
    /// A ContentDialog opened, or its card changed size: cut the card's hole in the page's list
    /// window (`open_dialog`).
    DialogLayout,
    /// The ContentDialog in `open_dialog` closed.
    DialogClosed,
    Key(PageId, u16),
    GroupByType,
    ExpandAll(bool),
    VmSet(String, IInspectable),
    TitleLayout,
    DpiChanged,
    RunNewTask,
    /// The Performance page's Copy (command bar, Ctrl+C).
    PerfCopy,
    /// Open Resource Monitor (command bar).
    ResourceMonitor,
    /// A Services command bar button (the row menu's command id).
    ServiceCmd(u32),
    /// A Users command bar button (the row menu's command id).
    UserCmd(u32),
    /// A Startup apps command bar button (the row menu's command id).
    StartupCmd(u32),
    /// App history's Open app (Switch to) or a row menu command.
    AppHistoryCmd(u32),
    /// A press released in App history's band above the header, at (x, y) DIPs.
    BandClick(f32, f32),
    /// The Disconnect or Sign off confirmation was accepted: (command, session).
    UserConfirmed(u32, u32),
    /// End task's confirmation for a system process was accepted (`pending_end_task`).
    EndTaskConfirmed,
    /// The Details list's End process or End process tree confirmation was accepted
    /// (`pending_details_end`).
    DetailsEndConfirmed,
    /// The Delete accelerator (Taskmgr.exe.mui RT_ACCELERATOR 26100: WM_COMMAND 0x76F3).
    DeleteKey,
    /// A Processes or Details command bar button (End task, Restart task, Efficiency mode):
    /// (page, command).
    PageCmd(PageId, u32),
    /// The Efficiency mode confirmation closed: OK (command 0x7763 on its page) or not.
    EcoModeDialogDone(bool),
    /// The Set priority confirmation closed: Change priority (`pending_priority`) or not.
    PriorityDone(bool),
    /// A Processor affinity check box was clicked: its index (0 is All Processors).
    AffinityClick(usize),
    /// The Processor affinity group dropdown picked another group.
    AffinityGroup,
    /// The Processor affinity dialog closed: OK (0x7765 on the Details selection) or not.
    AffinityDone(bool),
    /// The memory dump dialog of dump job `.0` opened.
    DumpDialogOpened(u32),
    /// It closed with this ContentDialogResult (0 none, 1 primary, 2 secondary).
    DumpDialogClosed(u32, i32),
    /// Its Copy path button.
    DumpCopyPath,
    /// Change memory dump settings: focus the dump options once Settings shows.
    FocusDumpSettings,
    Rendering,
}

/// The open memory dump dialog (`LiveKernelDumpDialog`) and the parts `dump::look` sets.
struct DumpDialog {
    dlg: tm_xaml::Windows::UI::Xaml::Controls::ContentDialog,
    title: tm_xaml::Windows::UI::Xaml::Controls::TextBlock,
    description: tm_xaml::Windows::UI::Xaml::Controls::TextBlock,
    copy: UIElement,
    progress: UIElement,
}

impl DumpDialog {
    /// The bindings of the original's dialog: title, text, the buttons (an empty primary text
    /// hides that button), the Copy path button and the bar.
    fn apply(&self, l: &crate::dump::Look) -> Result<()> {
        self.title.SetText(&HSTRING::from(l.title.as_str()))?;
        self.description.SetText(&HSTRING::from(l.description.as_str()))?;
        self.dlg.SetPrimaryButtonText(&HSTRING::from(l.primary.as_deref().unwrap_or("")))?;
        self.dlg.SetSecondaryButtonText(&HSTRING::from(l.secondary.as_str()))?;
        let vis = |on: bool| if on { Visibility::Visible } else { Visibility::Collapsed };
        self.copy.SetVisibility(vis(l.copy_path))?;
        self.progress.SetVisibility(vis(l.progress))?;
        Ok(())
    }
}

/// The open Processor affinity dialog (`AffinityDialogViewModel`): its model, the panel whose
/// third child is the check box list, the boxes, the group dropdown, its ScrollViewer and the
/// offset to put it at once it is open.
struct AffinityDialog {
    model: crate::affinity::Model,
    dlg: tm_xaml::Windows::UI::Xaml::Controls::ContentDialog,
    panel: Panel,
    boxes: Vec<tm_xaml::Windows::UI::Xaml::Controls::CheckBox>,
    combo: tm_xaml::Windows::UI::Xaml::Controls::ComboBox,
    scroll: ScrollViewer,
    restore: Option<f64>,
}

/// The window as it was before the Performance page's summary view (`WdcMonitor` +0x1ec and
/// +0x1e8 keep its size; the settings keep its rectangle).
#[derive(Clone, Copy)]
struct SnapSaved {
    w: i32,
    h: i32,
    rect: RECT,
}

/// The stock error icon (IDI_ERROR, Windows 11's orange-red circle with a white X) at `px`
/// pixels as a XAML image source: drawn into a 32-bpp DIB (premultiplied BGRA) and copied into a
/// SoftwareBitmap.
fn error_icon_source(px: i32) -> Result<tm_xaml::Windows::UI::Xaml::Media::ImageSource> {
    use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
    use windows::Storage::Streams::DataWriter;
    use windows::Win32::Graphics::Gdi::*;
    let px = px.max(16);
    let bytes = unsafe {
        let icon = windows::Win32::UI::Controls::LoadIconWithScaleDown(None, IDI_ERROR, px, px)?;
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: px, biHeight: -px, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let dc = CreateCompatibleDC(None);
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(Some(dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0);
        let out = bmp.as_ref().ok().map(|bmp| {
            let old = SelectObject(dc, (*bmp).into());
            let _ = DrawIconEx(dc, 0, 0, icon, px, px, 0, None, DI_NORMAL);
            let v = std::slice::from_raw_parts(bits as *const u8, (px * px * 4) as usize).to_vec();
            SelectObject(dc, old);
            v
        });
        if let Ok(b) = bmp {
            let _ = DeleteObject(b.into());
        }
        let _ = DeleteDC(dc);
        let _ = DestroyIcon(icon);
        out.ok_or_else(|| windows::core::Error::from(E_FAIL))?
    };
    let dw = DataWriter::new()?;
    dw.WriteBytes(&bytes)?;
    let sb = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(&dw.DetachBuffer()?, BitmapPixelFormat::Bgra8, px, px, BitmapAlphaMode::Premultiplied)?;
    let src = tm_xaml::Windows::UI::Xaml::Media::Imaging::SoftwareBitmapSource::new()?;
    let _ = src.SetBitmapAsync(&sb)?;
    src.cast()
}

/// The original's DialogsPage dialogs that `Shell::show_dialog` builds (the Efficiency mode
/// and Select columns dialogs have their own XAML).
#[derive(Debug, Clone, Copy)]
enum Dialog {
    Confirmation,
    ErrorMessage,
    Logoff,
    Disconnect,
}

impl Dialog {
    /// The dialog's x:Name stem: `<stem>Dialog`, `DialogPage_<stem>DialogTitle`, ...
    fn name(self) -> &'static str {
        match self {
            Dialog::Confirmation => "ConfirmationDialog",
            Dialog::ErrorMessage => "ErrorMessageDialog",
            Dialog::Logoff => "LogoffDialog",
            Dialog::Disconnect => "DisconnectDialog",
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum PtrKind {
    Moved,
    Pressed,
    Released,
    Exited,
    DoubleTap,
    RightTap,
}

enum Content {
    Grid(Grid),
    Details(DetailsList),
    Perf(PerfPage),
    Plain,
}

struct Page {
    root: FrameworkElement,
    content: Content,
}

/// The XAML caption buttons and their state (input arrives as non-client messages).
struct Caption {
    borders: [tm_xaml::Windows::UI::Xaml::Controls::Border; 3],
    glyphs: [tm_xaml::Windows::UI::Xaml::Controls::FontIcon; 3],
    hover: Option<u32>,
    pressed: Option<u32>,
    active: bool,
    maximized: Option<bool>,
}

struct Shell {
    hwnd: HWND,
    island: HWND,
    source: DesktopWindowXamlSource,
    native2: IDesktopWindowXamlSourceNative2,
    _app: Application,
    _manager: WindowsXamlManager,
    root: FrameworkElement,
    nav: NavigationView,
    page_host: Panel,
    filter: TextBox,
    /// The filter box's tooltip, opened by the filter glass window on hover (the glass covers
    /// the box, so XAML's own pointer-driven tooltip never sees the pointer).
    filter_tip: Option<ToolTip>,
    placeholder_trimmed: bool,
    /// Set when focus is moved into the filter box on purpose (see Ev::FilterFocus).
    filter_focus_requested: bool,
    title_bar: FrameworkElement,
    caption: Caption,
    glass: window::Glass,
    gfx: Gfx,
    icons: IconCache,
    title_icon: crate::gfx::Surface,
    /// `PageCommandBarGapBrush` (Styles.xaml): the 1 px gap under each page's command bar.
    gap_brush: Option<tm_xaml::Windows::UI::Xaml::Media::SolidColorBrush>,
    title_icon_drawn: bool,
    mode: Mode,
    palette: Palette,
    app_theme: AppTheme,
    pages: HashMap<PageId, Page>,
    current: Option<PageId>,
    pump: DataPump,
    data: Option<Arc<UiData>>,
    settings: Settings,
    settings_path: PathBuf,
    page_vm: Vm,
    settings_vm: Vm,
    rate: RefreshRate,
    rendering_token: Option<i64>,
    /// Go to details: the PID to select once the Details page has data.
    pending_details_pid: Option<u32>,
    /// End task waiting for its confirmation: the PIDs to end.
    pending_end_task: Vec<u32>,
    /// Details End process (false) or End process tree (true) waiting for its confirmation.
    pending_details_end: (Vec<u32>, bool),
    /// Set priority waiting for its confirmation, with the opened process.
    pending_priority: Option<crate::priority::Pending>,
    /// `EcoMode`: the throttled set and the deny list.
    eco: crate::ecomode::EcoMode,
    /// `EcoModeDialogViewModel::HideEcoModeDialog`, the confirmation's check box: set to
    /// !ShowEcoModeDialog at startup and by the setting (`UpdateShowEcoModeDialog`), kept from
    /// one confirmation to the next otherwise (a box checked before Cancel stays checked).
    eco_hide: bool,
    /// The open Efficiency mode confirmation: its page and its check box.
    eco_dialog: Option<(PageId, tm_xaml::Windows::UI::Xaml::Controls::CheckBox)>,
    /// The open Processor affinity dialog.
    affinity_dialog: Option<AffinityDialog>,
    /// The running Create memory dump file or live kernel dump command, and its open dialog.
    dump_job: Option<crate::dump::Job>,
    dump_dialog: Option<DumpDialog>,
    /// Where the last Processor affinity dialog's list was scrolled to: the original shows one
    /// dialog instance every time, so the next opening keeps the offset (observed).
    affinity_scroll: f64,
    filter_focused: bool,
    /// The navigation view is in Minimal mode (window narrower than 540 DIPs).
    minimal: bool,
    /// Minimal mode: the search button was used, so the box shows in its place.
    search_expanded: bool,
    /// The open Select columns dialog and its check boxes (column bit per box).
    columns_dialog: Option<(tm_xaml::Windows::UI::Xaml::Controls::ContentDialog, Vec<(u32, tm_xaml::Windows::UI::Xaml::Controls::CheckBox)>)>,
    /// The open ContentDialog, whose card needs a hole in the Details or Services list window:
    /// the list is a child window above the XAML island, so without one the dialog is hidden
    /// behind it (the original's dialogs are on their own island above its list).
    open_dialog: Option<tm_xaml::Windows::UI::Xaml::Controls::ContentDialog>,
    /// `open_dialog`'s card has its SizeChanged handler.
    open_dialog_sized: bool,
    /// The list's access window had the keyboard focus when the window was deactivated.
    list_had_focus: bool,
    /// Tab out of the list is under way: XAML's focus restore lands on the list's
    /// ScrollViewer when the island takes the focus, which must not send it back to the list.
    leaving_list: bool,
    first_frame_ms: Option<f64>,
    populated_ms: Option<f64>,
    data_count: u64,
    /// The Performance page's ContentArea and its GridHost, which the summary view moves over
    /// the whole window.
    perf_host: Option<(Panel, FrameworkElement)>,
    /// The summary view is on.
    snap: Option<SnapSaved>,
    /// The last left press on the Performance page (tick, client pixels) for double-clicks, and
    /// whether it may start a window drag (not after a double-click, `WdcMonitor` +0x1f2).
    last_press: Option<(u32, i32, i32)>,
    may_drag: bool,
    /// A summary-view drag under way: the cursor and window positions at the press, and whether
    /// it passed the drag threshold.
    drag: Option<(POINT, POINT, bool)>,
}

thread_local! {
    static SHELL: RefCell<Option<Shell>> = const { RefCell::new(None) };
    static EVENTS: RefCell<VecDeque<Ev>> = const { RefCell::new(VecDeque::new()) };
    static MAIN_HWND: std::cell::Cell<HWND> = const { std::cell::Cell::new(HWND(std::ptr::null_mut())) };
}

fn post(ev: Ev) {
    let was_empty = EVENTS.with(|q| {
        let mut q = q.borrow_mut();
        let e = q.is_empty();
        q.push_back(ev);
        e
    });
    if was_empty {
        let h = MAIN_HWND.with(|c| c.get());
        if !h.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(h), WM_APP_EVENTS, WPARAM(0), LPARAM(0));
            }
        }
    }
}

/// `WdcDataMonitor::InfoFind` 0x14002a2d0 for a key the monitor doesn't have:
/// HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND).
const INFO_FIND_MISSING: i32 = 0x8007_0002u32 as i32;

fn find<T: Interface>(root: &FrameworkElement, name: &str) -> Result<T> {
    root.FindName(&HSTRING::from(name))?.cast::<T>()
}

/// Set once the main window is on screen; startup errors before that get a message box.
pub static WINDOW_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Runs the shell until the window closes. Returns the process exit code.
pub fn run(cfg: Config) -> Result<i32> {
    log!("shell start");
    let profiler = crate::profile::Profiler::start();
    unsafe { RoInitialize(RO_INIT_SINGLETHREADED)? };
    let mut settings = Settings::load(&cfg.settings_path).unwrap_or_default();
    let rate = settings.refresh_rate();
    // The sampler starts first so its first snapshot overlaps XAML initialization.
    let pump = DataPump::start(rate, cfg.self_pid);
    log!("sampler started at {:?}", rate);

    if !mdd::has_package_identity() {
        mdd::add_winui()?;
        mdd::check_island_compat();
    }
    let app = xamlapp::create_app()?;
    log!("XAML application created");
    let manager = WindowsXamlManager::InitializeForCurrentThread()?;
    // App::OnLaunched 0x1400b571c: no automatic high-contrast text backplates.
    app.SetHighContrastAdjustment(tm_xaml::Windows::UI::Xaml::ApplicationHighContrastAdjustment::None)?;
    log!("XAML initialized");
    let xcr: ResourceDictionary = XamlControlsResources::new()?.cast()?;
    let merged = app.Resources()?.MergedDictionaries()?;
    merged.Append(&xcr)?;
    let styles: ResourceDictionary = XamlReader::Load(&HSTRING::from(tm_res::localize(tm_res::xaml::STYLES)))?.cast()?;
    merged.Append(&styles)?;
    let gap_brush = styles
        .Lookup(&windows::Foundation::PropertyValue::CreateString(&HSTRING::from("PageCommandBarGapBrush"))?)
        .ok()
        .and_then(|b| b.cast::<tm_xaml::Windows::UI::Xaml::Media::SolidColorBrush>().ok());

    window::register_class(Some(wndproc))?;
    let placement = window::Placement {
        rect: settings.full_position().map(|r| RECT { left: r.left, top: r.top, right: r.right, bottom: r.bottom }),
        topmost: cfg.always_on_top || settings.get_bool(keys::ALWAYS_ON_TOP).unwrap_or(false),
    };
    let hwnd = window::create(&placement, tm_res::mui(32420))?;
    MAIN_HWND.with(|c| c.set(hwnd));
    pump.set_window(hwnd);

    let app_theme = AppTheme::from_index(settings.get_u64(keys::APP_THEME).unwrap_or(0) as i32);
    let mode = theme::resolve(app_theme);
    menus::set_immersive(mode != Mode::HighContrast);
    window::set_preferred_app_mode(app_theme.index());
    window::set_dark(hwnd, mode == Mode::Dark);

    let source = DesktopWindowXamlSource::new()?;
    let native: IDesktopWindowXamlSourceNative = source.cast()?;
    unsafe { native.AttachToWindow(hwnd)? };
    let island = unsafe { native.WindowHandle()? };
    let native2: IDesktopWindowXamlSourceNative2 = source.cast()?;

    let root: FrameworkElement = XamlReader::Load(&HSTRING::from(tm_res::localize(tm_res::xaml::SHELL)))?.cast()?;
    root.SetRequestedTheme(element_theme(mode))?;
    source.SetContent(&root)?;
    // Tab past the island's last element or Shift+Tab past its first: on into the page's list,
    // its header forward and its rows backward (see on_getting_focus).
    source.TakeFocusRequested(&TypedEventHandler::new(|_: Ref<DesktopWindowXamlSource>, a: Ref<tm_xaml::Windows::UI::Xaml::Hosting::DesktopWindowXamlSourceTakeFocusRequestedEventArgs>| {
        use tm_xaml::Windows::UI::Xaml::Hosting::XamlSourceFocusNavigationReason;
        if let Some(r) = a.as_ref().and_then(|a| a.Request().ok()).and_then(|r| r.Reason().ok()) {
            // Into the list: take the focus now, before the island hands it to the frame.
            let into_list = TAB_STOPS.with(|t| {
                let t = t.borrow();
                let focused = |e: &Option<tm_xaml::Windows::UI::Xaml::DependencyObject>| e.as_ref().and_then(|e| e.cast::<tm_xaml::Windows::UI::Xaml::Controls::Control>().ok()).and_then(|c| c.FocusState().ok()).is_some_and(|f| f != FocusState::Unfocused);
                (t.list && !focused(&t.filter) && !focused(&t.proxy)).then_some(t.list_window)
            });
            if let Some(h) = into_list.filter(|h| !h.is_invalid()) {
                unsafe {
                    let _ = SetFocus(Some(h));
                }
            }
            post(Ev::IslandBoundary(r != XamlSourceFocusNavigationReason::Last));
        }
        Ok(())
    }))?;
    log!("shell XAML loaded");

    let nav: NavigationView = find(&root, "Nav")?;
    let page_host: Panel = find(&root, "PageHost")?;
    let filter: TextBox = find(&root, "FilterControl_AutoSuggestBox")?;
    let title_bar: FrameworkElement = find(&root, "TitleBar")?;
    nav.SetIsPaneOpen(settings.get_bool(keys::IS_NAVIGATION_MENU_OPENED).unwrap_or(false))?;

    let is_admin = tm_data::collector::is_elevated();
    let admin_items = tm_data::collector::admin_menu_items_shown();
    let shown = |b: bool| if b { Visibility::Visible } else { Visibility::Collapsed };
    find::<UIElement>(&root, "RunAsAdmin_Title")?.SetVisibility(shown(admin_items && !is_admin))?;
    find::<UIElement>(&root, "AdminMode_Title")?.SetVisibility(shown(admin_items && is_admin))?;

    let gfx = Gfx::new(&root)?;
    let hwnd_bits = hwnd.0 as isize;
    let icons = IconCache::new(move || unsafe {
        let _ = PostMessageW(Some(HWND(hwnd_bits as *mut _)), WM_APP_ICONS, WPARAM(0), LPARAM(0));
    });

    wire_shell(&root, &nav, &filter, &title_bar)?;

    let page_vm = Vm::new();
    page_vm.set_bool("CanEndTask", false);
    page_vm.set_bool("CanStartService", false);
    page_vm.set_bool("CanStopService", false);
    page_vm.set_bool("CanEfficiencyMode", false);
    page_vm.set_bool("HasSelection", false);
    page_vm.set_bool("CanEnableStartup", false);
    page_vm.set_bool("CanDisableStartup", false);
    let settings_vm = Vm::new();
    settings_vm.set_i32("AppThemeIndex", app_theme.index());
    let start_index = settings.get_u64(keys::DEFAULT_START_PAGE).and_then(PageId::from_index).unwrap_or(PageId::Processes).index();
    settings_vm.set_i32("DefaultStartPageIndex", start_index as i32);
    settings_vm.set_i32("UpdateSpeedIndex", rate_index(rate));
    for (name, key, dflt) in [
        ("AlwaysOnTop", keys::ALWAYS_ON_TOP, false),
        ("MinimizeOnUse", keys::MINIMIZE_ON_USE, true),
        ("HideWhenMinimized", keys::HIDE_WHEN_MIN, false),
        ("ShowFullAccountName", keys::SHOW_FULL_ACCOUNT_NAME, false),
        // observed: checked in the original with no AppHistoryShowAllProcesses key stored
        ("ShowHistory", keys::APP_HISTORY_SHOW_ALL, true),
        ("ShowEcoModeDialog", keys::SHOW_ECO_MODE_DIALOG, true),
    ] {
        settings_vm.set_bool(name, settings.get_bool(key).unwrap_or(dflt));
    }
    tm_data::sessions::set_full_name(settings.get_bool(keys::SHOW_FULL_ACCOUNT_NAME).unwrap_or(false));
    // `JsonToUserSettings` -> `SetEfficiencyModeObjectDenyList`; wWinMain ->
    // `UpdateShowEcoModeDialog` (the confirmation's box starts as !ShowEcoModeDialog)
    // The original's list arrives from the cloud (`RefreshDenyListFromCloud`) and is kept in
    // its settings.json (78 entries here, Explorer among them); the clone can't fetch it, so
    // without a list of its own it reads the real Task Manager's file (observed: Efficiency
    // mode greyed on Explorer in the original, enabled in the clone without this).
    let eco_deny = settings.efficiency_mode_deny_list().or_else(|| tm_settings::Settings::system_path().and_then(|p| tm_settings::Settings::load(&p).ok()).and_then(|s| s.efficiency_mode_deny_list()));
    let eco_hide = !settings.get_bool(keys::SHOW_ECO_MODE_DIALOG).unwrap_or(true);
    tm_data::apphistory::set_show_all(settings.get_bool(keys::APP_HISTORY_SHOW_ALL).unwrap_or(true));
    tm_data::apphistory::set_last_reset(settings.get_u64(keys::APP_HISTORY_LAST_RESET).unwrap_or(0));
    // observed defaults: only "Abort if insufficient memory" is checked (dump::lkd_options)
    for (name, on) in [("LkdAbortIfMemoryInsufficient", true), ("LkdCaptureHypervisorPages", false), ("LkdIncludeNonEssentialPages", false), ("LkdCaptureUserPages", false)] {
        settings_vm.set_bool(name, on);
    }
    settings_vm.on_set(|name, v| post(Ev::VmSet(name.to_string(), v.clone())));
    let _ = &mut settings;

    let start = cfg.start_page.or_else(|| settings.get_u64(keys::DEFAULT_START_PAGE).and_then(PageId::from_index)).unwrap_or(PageId::Processes);

    let rendering_token = CompositionTarget::Rendering(&EventHandler::<IInspectable>::new(|_, _| {
        post(Ev::Rendering);
        Ok(())
    }))
    .ok();

    let shell = Shell {
        hwnd,
        island,
        source,
        native2,
        _app: app,
        _manager: manager,
        root: root.clone(),
        nav: nav.clone(),
        page_host,
        filter_tip: filter_tooltip(&filter),
        placeholder_trimmed: false,
        filter_focus_requested: false,
        filter,
        title_bar,
        glass: window::Glass::create(hwnd)?,
        caption: Caption {
            borders: [find(&root, "CaptionMin")?, find(&root, "CaptionMax")?, find(&root, "CaptionClose")?],
            glyphs: [find(&root, "CaptionMinGlyph")?, find(&root, "CaptionMaxGlyph")?, find(&root, "CaptionCloseGlyph")?],
            hover: None,
            pressed: None,
            active: true,
            maximized: None,
        },
        title_icon: crate::gfx::Surface::new(&gfx, &find::<FrameworkElement>(&root, "AppIconHost")?)?,
        gap_brush,
        title_icon_drawn: false,
        gfx,
        icons,
        mode,
        palette: Palette::new(mode),
        app_theme,
        pages: HashMap::new(),
        current: None,
        pump,
        data: None,
        settings,
        settings_path: cfg.settings_path.clone(),
        page_vm,
        settings_vm,
        rate,
        rendering_token,
        pending_details_pid: None,
        pending_end_task: Vec::new(),
        pending_details_end: (Vec::new(), false),
        pending_priority: None,
        eco: crate::ecomode::EcoMode::new(crate::ecomode::deny_list(eco_deny)),
        eco_hide,
        eco_dialog: None,
        affinity_dialog: None,
        dump_job: None,
        dump_dialog: None,
        affinity_scroll: 0.0,
        filter_focused: false,
        minimal: false,
        search_expanded: false,
        columns_dialog: None,
        open_dialog: None,
        open_dialog_sized: false,
        list_had_focus: true,
        leaving_list: false,
        first_frame_ms: None,
        populated_ms: None,
        data_count: 0,
        perf_host: None,
        snap: None,
        last_press: None,
        may_drag: false,
        drag: None,
    };
    SHELL.with(|s| *s.borrow_mut() = Some(shell));

    // Selecting the item fires SelectionChanged, which loads the page. The Settings item only
    // exists once the NavigationView template is applied, so that selection waits for Loaded.
    if start == PageId::Settings {
        post(Ev::SelectNav(start));
    } else {
        select_nav_item(&root, &nav, start)?;
    }

    unsafe {
        let mut rc = RECT::default();
        GetClientRect(hwnd, &mut rc)?;
        SetWindowPos(island, None, 0, 0, rc.right, rc.bottom, SWP_SHOWWINDOW | SWP_NOZORDER)?;
        let _ = ShowWindow(hwnd, cfg.show_cmd);
        WINDOW_SHOWN.store(true, std::sync::atomic::Ordering::Relaxed);
        let _ = SetForegroundWindow(hwnd);
    }
    with_shell(|sh| {
        sh.glass.layout(sh.hwnd);
        // WM_ACTIVATE only arrives if the window actually became active (it doesn't when an
        // elevated window holds the foreground), so take the caption state from the foreground.
        sh.caption.active = unsafe { GetForegroundWindow() } == sh.hwnd;
        sh.caption_visuals();
    });
    log!("window shown");
    if let Some(p) = profiler {
        p.finish();
    }
    if let Some(s) = cfg.exit_after {
        unsafe {
            SetTimer(Some(hwnd), 1, (s * 1000.0) as u32, None);
        }
    }

    let code = message_loop();
    log!("message loop ended");
    SHELL.with(|s| {
        if let Some(sh) = s.borrow_mut().take() {
            let _ = sh.source.Close();
            drop(sh);
        }
    });
    log::flush();
    Ok(code)
}

/// The first element named `name` under `root` in the visual tree.
/// The XAML tab stops the Tab order is built around (set by the shell, read by the
/// GettingFocus handler without borrowing the shell).
#[derive(Default)]
struct TabStops {
    /// The navigation view, for its Settings item (created once its template is applied).
    nav: Option<NavigationView>,
    filter: Option<tm_xaml::Windows::UI::Xaml::DependencyObject>,
    /// The search box's second stop (FilterControl_ProxyStop).
    proxy: Option<tm_xaml::Windows::UI::Xaml::DependencyObject>,
    command_bar: Option<tm_xaml::Windows::UI::Xaml::DependencyObject>,
    /// The page has a list the order continues into.
    list: bool,
    /// The window that takes the list's keyboard focus.
    list_window: HWND,
}

thread_local! {
    static TAB_STOPS: std::cell::RefCell<TabStops> = std::cell::RefCell::new(TabStops::default());
}

fn same(a: &tm_xaml::Windows::UI::Xaml::DependencyObject, b: &tm_xaml::Windows::UI::Xaml::DependencyObject) -> bool {
    a.cast::<windows::core::IUnknown>().ok() == b.cast::<windows::core::IUnknown>().ok()
}

/// `e` is `scope` or inside it.
fn within(e: &Option<tm_xaml::Windows::UI::Xaml::DependencyObject>, scope: &Option<tm_xaml::Windows::UI::Xaml::DependencyObject>) -> bool {
    use tm_xaml::Windows::UI::Xaml::Media::VisualTreeHelper;
    let (Some(e), Some(scope)) = (e, scope) else { return false };
    let mut cur = Some(e.clone());
    while let Some(c) = cur {
        if same(&c, scope) {
            return true;
        }
        cur = VisualTreeHelper::GetParent(&c).ok();
    }
    false
}

/// Keyboard Tab order as in the original (observed with UIA focus tracking on Processes):
/// navigation toggle, the selected navigation item, Settings, the search box, the command
/// bar, then the list's header item and its row, and round to the toggle. The clone's single
/// island orders the title bar first, so the moves across those groups are redirected here;
/// leaving the command bar forward or the toggle backward enters the list.
fn on_getting_focus(a: &tm_xaml::Windows::UI::Xaml::Input::GettingFocusEventArgs) -> Result<()> {
    use tm_xaml::Windows::UI::Xaml::Input::{FocusInputDeviceKind, FocusManager, FocusNavigationDirection};
    if a.InputDevice()? != FocusInputDeviceKind::Keyboard {
        return Ok(());
    }
    let dir = a.Direction()?;
    let next = dir == FocusNavigationDirection::Next;
    if !next && dir != FocusNavigationDirection::Previous {
        return Ok(());
    }
    let old = a.OldFocusedElement().ok();
    let new = a.NewFocusedElement().ok();
    TAB_STOPS.with(|t| -> Result<()> {
        let t = t.borrow();
        let settings: Option<tm_xaml::Windows::UI::Xaml::DependencyObject> = t.nav.as_ref().and_then(|n| n.SettingsItem().ok()).and_then(|i| i.cast().ok());
        let redirect = |to: Option<tm_xaml::Windows::UI::Xaml::DependencyObject>| -> Result<()> {
            if let Some(to) = to {
                a.TrySetNewFocusedElement(&to)?;
            }
            Ok(())
        };
        // Tab into the menu items lands on the selected item (observed both ways).
        let sel: Option<tm_xaml::Windows::UI::Xaml::DependencyObject> = t.nav.as_ref().and_then(|n| n.SelectedItem().ok()).and_then(|i| i.cast().ok());
        let menu_item = |e: &Option<tm_xaml::Windows::UI::Xaml::DependencyObject>| e.as_ref().and_then(|e| e.cast::<NavigationViewItemBase>().ok()).is_some() && !within(e, &settings);
        let entering_menu = menu_item(&new) && !menu_item(&old) && sel.is_some() && !within(&new, &sel);
        // Performance and Settings have no search box (collapsed): Settings and the command bar
        // follow each other (observed on Performance: Settings, Run new task).
        let filter_on = t.filter.as_ref().and_then(|f| f.cast::<UIElement>().ok()).and_then(|e| e.Visibility().ok()).is_some_and(|v| v == Visibility::Visible);
        let bar_first = || t.command_bar.as_ref().and_then(|c| FocusManager::FindFirstFocusableElement(c).ok());
        let enter = |header: bool| -> Result<()> {
            a.TryCancel()?;
            post(Ev::EnterList(header));
            Ok(())
        };
        if entering_menu {
            redirect(sel.clone())?;
        } else if next {
            if within(&old, &settings) && !filter_on {
                redirect(bar_first())?;
            } else if within(&old, &settings) {
                redirect(t.filter.clone())?;
            } else if within(&old, &t.filter) && !within(&new, &t.proxy) {
                redirect(t.proxy.clone())?;
            } else if within(&old, &t.proxy) {
                redirect(t.command_bar.as_ref().and_then(|c| FocusManager::FindFirstFocusableElement(c).ok()))?;
            } else if within(&old, &t.command_bar) && !within(&new, &t.command_bar) && t.list {
                enter(true)?;
            }
        } else if within(&old, &t.command_bar) && !within(&new, &t.command_bar) && !filter_on {
            redirect(settings)?;
        } else if within(&old, &t.command_bar) && !within(&new, &t.command_bar) {
            redirect(t.proxy.clone())?;
        } else if within(&old, &t.proxy) && !within(&new, &t.filter) {
            redirect(t.filter.clone())?;
        } else if within(&old, &t.filter) && !within(&new, &t.filter) {
            redirect(settings)?;
        } else if old.as_ref().and_then(|o| o.cast::<FrameworkElement>().ok()).and_then(|f| f.Name().ok()).is_some_and(|n| n == "TogglePaneButton") && t.list {
            enter(false)?;
        }
        Ok(())
    })
}

fn find_descendant(root: &tm_xaml::Windows::UI::Xaml::DependencyObject, name: &str) -> Option<tm_xaml::Windows::UI::Xaml::DependencyObject> {
    use tm_xaml::Windows::UI::Xaml::Media::VisualTreeHelper;
    let n = VisualTreeHelper::GetChildrenCount(root).ok()?;
    for i in 0..n {
        let c = VisualTreeHelper::GetChild(root, i).ok()?;
        if c.cast::<FrameworkElement>().ok().and_then(|f| f.Name().ok()).is_some_and(|n| n == name) {
            return Some(c);
        }
        if let Some(t) = find_descendant(&c, name) {
            return Some(t);
        }
    }
    None
}

/// The original's box shows its placeholder with an ellipsis when it doesn't fit; the stock
/// TextBox template clips it. Returns false until the template is applied.
fn ellipsize_placeholder(filter: &TextBox) -> bool {
    use tm_xaml::Windows::UI::Xaml::{DependencyObject, Media::VisualTreeHelper, TextTrimming};
    fn walk(o: &DependencyObject) -> Option<tm_xaml::Windows::UI::Xaml::Controls::TextBlock> {
        let n = VisualTreeHelper::GetChildrenCount(o).ok()?;
        for i in 0..n {
            let c = VisualTreeHelper::GetChild(o, i).ok()?;
            if c.cast::<FrameworkElement>().ok().and_then(|f| f.Name().ok()).is_some_and(|n| n == "PlaceholderTextContentPresenter") {
                if let Ok(t) = c.cast() {
                    return Some(t);
                }
            }
            if let Some(t) = walk(&c) {
                return Some(t);
            }
        }
        None
    }
    let Ok(root) = filter.cast::<DependencyObject>() else { return false };
    match walk(&root) {
        Some(t) => t.SetTextTrimming(TextTrimming::CharacterEllipsis).is_ok(),
        None => false,
    }
}

/// Replaces the filter box's string tooltip with a ToolTip object the shell can open.
fn filter_tooltip(filter: &TextBox) -> Option<ToolTip> {
    use tm_xaml::Windows::UI::Xaml::Controls::ToolTipService;
    let el: tm_xaml::Windows::UI::Xaml::DependencyObject = filter.cast().ok()?;
    let content = ToolTipService::GetToolTip(&el).ok()?;
    let tip = ToolTip::new().ok()?;
    tip.cast::<tm_xaml::Windows::UI::Xaml::Controls::ContentControl>().ok()?.SetContent(&content).ok()?;
    ToolTipService::SetToolTip(&el, &tip).ok()?;
    Some(tip)
}

fn rate_index(r: RefreshRate) -> i32 {
    match r {
        RefreshRate::High => 0,
        RefreshRate::Normal => 1,
        RefreshRate::Low => 2,
        RefreshRate::Paused => 3,
    }
}

fn element_theme(m: Mode) -> ElementTheme {
    match m {
        Mode::Light => ElementTheme::Light,
        Mode::Dark => ElementTheme::Dark,
        Mode::HighContrast => ElementTheme::Default,
    }
}

fn select_nav_item(root: &FrameworkElement, nav: &NavigationView, p: PageId) -> Result<()> {
    let item: IInspectable = if p == PageId::Settings { nav.SettingsItem()? } else { find(root, p.item_name())? };
    nav.SetSelectedItem(&item)
}

fn wire_shell(root: &FrameworkElement, nav: &NavigationView, filter: &TextBox, title_bar: &FrameworkElement) -> Result<()> {
    nav.SelectionChanged(&TypedEventHandler::new(|_: Ref<NavigationView>, a: Ref<NavigationViewSelectionChangedEventArgs>| {
        if let Some(a) = a.as_ref() {
            let page = if a.IsSettingsSelected()? {
                Some(PageId::Settings)
            } else {
                let item: FrameworkElement = a.SelectedItem()?.cast()?;
                let tag = item.Tag().ok().and_then(|t| t.cast::<windows::Foundation::IPropertyValue>().ok()).and_then(|p| p.GetString().ok());
                tag.and_then(|t| PageId::from_tag(&t.to_string()))
            };
            if let Some(p) = page {
                post(Ev::Navigate(p));
            }
        }
        Ok(())
    }))?;
    nav.ItemInvoked(&TypedEventHandler::new(|_: Ref<NavigationView>, a: Ref<NavigationViewItemInvokedEventArgs>| {
        if let Some(a) = a.as_ref() {
            if let Ok(c) = a.InvokedItemContainer() {
                let fe: FrameworkElement = c.cast()?;
                if let Some(t) = fe.Tag().ok().and_then(|t| t.cast::<windows::Foundation::IPropertyValue>().ok()).and_then(|p| p.GetString().ok()) {
                    post(Ev::Invoked(t.to_string()));
                }
            }
        }
        Ok(())
    }))?;
    let _: Option<NavigationViewItemBase> = None;
    nav.PaneOpened(&TypedEventHandler::new(|_: Ref<NavigationView>, _: Ref<IInspectable>| {
        post(Ev::PaneOpened(true));
        Ok(())
    }))?;
    nav.PaneClosed(&TypedEventHandler::new(|_: Ref<NavigationView>, _: Ref<IInspectable>| {
        post(Ev::PaneOpened(false));
        Ok(())
    }))?;
    TAB_STOPS.with(|t| {
        let mut t = t.borrow_mut();
        t.nav = Some(nav.clone());
        t.filter = filter.cast().ok();
        t.proxy = find::<FrameworkElement>(root, "FilterControl_ProxyStop").ok().and_then(|p| p.cast().ok());
    });
    root.GettingFocus(&TypedEventHandler::new(|_: Ref<UIElement>, a: Ref<tm_xaml::Windows::UI::Xaml::Input::GettingFocusEventArgs>| {
        if let Some(a) = a.as_ref() {
            let _ = on_getting_focus(a);
        }
        Ok(())
    }))?;
    filter.TextChanged(&TextChangedEventHandler::new(|_: Ref<IInspectable>, _: Ref<TextChangedEventArgs>| {
        post(Ev::FilterChanged);
        Ok(())
    }))?;
    filter.GotFocus(&RoutedEventHandler::new(|_, _| {
        post(Ev::FilterFocus(true));
        Ok(())
    }))?;
    filter.LostFocus(&RoutedEventHandler::new(|_, _| {
        post(Ev::FilterFocus(false));
        Ok(())
    }))?;
    if let Ok(b) = find::<ButtonBase>(root, "FilterControl_SearchButton") {
        b.Click(&RoutedEventHandler::new(|_, _| {
            post(Ev::FocusFilter);
            Ok(())
        }))?;
    }
    filter.KeyDown(&KeyEventHandler::new(|_: Ref<IInspectable>, a: Ref<KeyRoutedEventArgs>| {
        if let Some(a) = a.as_ref() {
            if a.Key()? == windows::System::VirtualKey::Escape {
                a.SetHandled(true)?;
                post(Ev::ResetFilter);
            }
        }
        Ok(())
    }))?;
    title_bar.SizeChanged(&SizeChangedEventHandler::new(|_, _| {
        post(Ev::TitleLayout);
        Ok(())
    }))?;
    root.Loaded(&RoutedEventHandler::new(|_, _| {
        post(Ev::TitleLayout);
        Ok(())
    }))?;
    if let Ok(xr) = root.XamlRoot() {
        // Changed also fires on every size and visibility change of the island; only a new
        // rasterization scale is a DPI change.
        let scale = std::cell::Cell::new(xr.RasterizationScale().unwrap_or(0.0));
        let _ = xr.Changed(&TypedEventHandler::new(move |x: Ref<XamlRoot>, _: Ref<XamlRootChangedEventArgs>| {
            if let Some(x) = x.as_ref() {
                let s = x.RasterizationScale()?;
                if s != scale.replace(s) {
                    post(Ev::DpiChanged);
                }
            }
            Ok(())
        }));
    }
    Ok(())
}

fn wire_grid_page(page: PageId, root: &FrameworkElement, grid: &Grid) -> Result<()> {
    let sv: ScrollViewer = grid.scroller().clone();
    sv.ViewChanged(&EventHandler::<ScrollViewerViewChangedEventArgs>::new(move |_, _| {
        post(Ev::Scroll(page));
        Ok(())
    }))?;
    let content: UIElement = grid.content().cast()?;
    let c2 = content.clone();
    let pos = move |a: &PointerRoutedEventArgs| -> Option<(f32, f32)> {
        let p = a.GetCurrentPoint(&c2).ok()?.Position().ok()?;
        Some((p.X, p.Y))
    };
    let p1 = pos.clone();
    content.PointerMoved(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
        if let Some((x, y)) = a.as_ref().and_then(&p1) {
            post(Ev::Pointer(page, PtrKind::Moved, x, y));
        }
        Ok(())
    }))?;
    // The list scrolls by its own rule, not XAML's ScrollViewer's (observed: 132 px a notch in
    // the clone before, 30 in the original).
    content.PointerWheelChanged(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
        if let Some(a) = a.as_ref() {
            if let Ok(props) = a.GetCurrentPoint(None).and_then(|p| p.Properties()) {
                let delta = props.MouseWheelDelta().unwrap_or(0) as i16;
                let horizontal = props.IsHorizontalMouseWheel().unwrap_or(false);
                let _ = a.SetHandled(true);
                post(Ev::Wheel(page, delta, horizontal));
            }
        }
        Ok(())
    }))?;
    let p2 = pos.clone();
    content.PointerPressed(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
        if let Some(a) = a.as_ref() {
            // The right button selects through RightTapped.
            let left = a.GetCurrentPoint(None).and_then(|p| p.Properties()).and_then(|p| p.IsLeftButtonPressed()).unwrap_or(true);
            if let (true, Some((x, y))) = (left, p2(a)) {
                post(Ev::Pointer(page, PtrKind::Pressed, x, y));
            }
        }
        Ok(())
    }))?;
    let c4 = content.clone();
    content.RightTapped(&RightTappedEventHandler::new(move |_: Ref<IInspectable>, a: Ref<RightTappedRoutedEventArgs>| {
        if let Some(p) = a.as_ref().and_then(|a| a.GetPosition(&c4).ok()) {
            post(Ev::Pointer(page, PtrKind::RightTap, p.X, p.Y));
        }
        Ok(())
    }))?;
    // The header sits above the ScrollViewer, over GridHost, which takes its pointer input.
    let host: FrameworkElement = find(root, "GridHost")?;
    host.cast::<Panel>()?.SetBackground(&tm_xaml::Windows::UI::Xaml::Media::SolidColorBrush::CreateInstanceWithColor(windows::UI::Color { A: 0, R: 0, G: 0, B: 0 })?)?;
    let hel: UIElement = host.cast()?;
    let hpos = {
        let h = hel.clone();
        move |a: &PointerRoutedEventArgs| -> Option<(f32, f32)> {
            let p = a.GetCurrentPoint(&h).ok()?.Position().ok()?;
            Some((p.X, p.Y))
        }
    };
    let (h1, h2, h3) = (hpos.clone(), hpos.clone(), hpos.clone());
    hel.PointerMoved(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
        if let Some((x, y)) = a.as_ref().and_then(&h1) {
            post(Ev::Header(page, PtrKind::Moved, x, y));
        }
        Ok(())
    }))?;
    let hc = hel.clone();
    hel.PointerPressed(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
        if let Some(a) = a.as_ref() {
            let left = a.GetCurrentPoint(None).and_then(|p| p.Properties()).and_then(|p| p.IsLeftButtonPressed()).unwrap_or(false);
            if left {
                if let Ok(ptr) = a.Pointer() {
                    let _ = hc.CapturePointer(&ptr);
                }
                if let Some((x, y)) = h2(a) {
                    post(Ev::Header(page, PtrKind::Pressed, x, y));
                }
            }
        }
        Ok(())
    }))?;
    let hr = hel.clone();
    hel.PointerReleased(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
        if let Some(a) = a.as_ref() {
            if let Ok(ptr) = a.Pointer() {
                let _ = hr.ReleasePointerCapture(&ptr);
            }
            if let Some((x, y)) = h3(a) {
                post(Ev::Header(page, PtrKind::Released, x, y));
            }
        }
        Ok(())
    }))?;
    hel.PointerExited(&PointerEventHandler::new(move |_: Ref<IInspectable>, _: Ref<PointerRoutedEventArgs>| {
        post(Ev::Header(page, PtrKind::Exited, 0.0, 0.0));
        Ok(())
    }))?;
    let h4 = hel.clone();
    hel.RightTapped(&RightTappedEventHandler::new(move |_: Ref<IInspectable>, a: Ref<RightTappedRoutedEventArgs>| {
        if let Some(p) = a.as_ref().and_then(|a| a.GetPosition(&h4).ok()) {
            post(Ev::Header(page, PtrKind::RightTap, p.X, p.Y));
        }
        Ok(())
    }))?;
    let svf: UIElement = grid.scroller().cast()?;
    svf.GotFocus(&RoutedEventHandler::new(move |_, _| {
        post(Ev::GridFocus(page, true));
        Ok(())
    }))?;
    svf.LostFocus(&RoutedEventHandler::new(move |_, _| {
        post(Ev::GridFocus(page, false));
        Ok(())
    }))?;
    content.PointerExited(&PointerEventHandler::new(move |_: Ref<IInspectable>, _: Ref<PointerRoutedEventArgs>| {
        post(Ev::Pointer(page, PtrKind::Exited, 0.0, 0.0));
        Ok(())
    }))?;
    let c3 = content.clone();
    content.DoubleTapped(&DoubleTappedEventHandler::new(move |_: Ref<IInspectable>, a: Ref<DoubleTappedRoutedEventArgs>| {
        if let Some(p) = a.as_ref().and_then(|a| a.GetPosition(&c3).ok()) {
            post(Ev::Pointer(page, PtrKind::DoubleTap, p.X, p.Y));
        }
        Ok(())
    }))?;
    sv.KeyDown(&KeyEventHandler::new(move |_: Ref<IInspectable>, a: Ref<KeyRoutedEventArgs>| {
        if let Some(a) = a.as_ref() {
            let k = a.Key()?.0 as u16;
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
            if [VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_HOME, VK_END, VK_PRIOR, VK_NEXT, VK_RETURN, VK_SPACE, VK_APPS].iter().any(|v| v.0 == k) || (k == VK_F10.0 && shift) {
                a.SetHandled(true)?;
                post(Ev::Key(page, k));
            }
        }
        Ok(())
    }))?;
    host.SizeChanged(&SizeChangedEventHandler::new(move |_, _| {
        post(Ev::Resize(page));
        Ok(())
    }))?;
    if let Ok(b) = find::<ButtonBase>(root, "ResetFilter") {
        b.Click(&RoutedEventHandler::new(|_, _| {
            post(Ev::ResetFilter);
            Ok(())
        }))?;
    }
    Ok(())
}

fn wire_common(root: &FrameworkElement) -> Result<()> {
    if let Ok(b) = find::<ButtonBase>(root, "TaskManager_RunNewTaskButton") {
        b.Click(&RoutedEventHandler::new(|_, _| {
            post(Ev::RunNewTask);
            Ok(())
        }))?;
    }
    Ok(())
}

impl Shell {
    fn load_page(&mut self, p: PageId) -> Result<()> {
        if self.pages.contains_key(&p) {
            return Ok(());
        }
        let t0 = log::since_start_ms();
        let root: FrameworkElement = XamlReader::Load(&HSTRING::from(tm_res::localize(p.xaml())))?.cast()?;
        root.SetDataContext(&if p == PageId::Settings { self.settings_vm.as_inspectable() } else { self.page_vm.as_inspectable() })?;
        root.SetVisibility(Visibility::Collapsed)?;
        self.page_host.Children()?.Append(&root)?;
        wire_common(&root)?;
        // observed: the original's primary commands are one tab stop (Tab enters at the first,
        // Shift+Tab at the last), "More app bar" another
        if let Ok(bar) = find::<FrameworkElement>(&root, "CommandBar") {
            let b2 = bar.clone();
            bar.Loaded(&RoutedEventHandler::new(move |_, _| {
                if let Some(items) = b2.cast().ok().and_then(|d| find_descendant(&d, "PrimaryItemsControl")).and_then(|i| i.cast::<UIElement>().ok()) {
                    let _ = items.SetTabFocusNavigation(tm_xaml::Windows::UI::Xaml::Input::KeyboardNavigationMode::Once);
                }
                Ok(())
            }))?;
        }
        let content = match p {
            PageId::Processes => {
                let npu = tm_data::features::Features::read().npu.enabled;
                let pct = [keys::MEMORY_AS_PERCENTAGE, keys::DISK_AS_PERCENTAGE, keys::NETWORK_AS_PERCENTAGE].map(|k| self.settings.get_bool(k).unwrap_or(false));
                let grouping = self.settings.get_bool(keys::GROUPING_ON).unwrap_or(true);
                let g = Grid::new(&self.gfx, &root, self.hwnd, crate::grid::Tab::Processes, self.mode == Mode::Dark, npu, self.settings.list_columns(crate::grid::PROCESSES_TAB), grouping, pct)?;
                wire_grid_page(p, &root, &g)?;
                // Efficiency mode: `ProcessesPage_ToggleEfficiencyMode` 0x1402695a4 sends its command
                // kind, which ends in 0x7760 as the menu does (inferred: the XAML kind's mapping
                // was not traced). Only IsEnabled is bound
                // (`Update_ViewModel_IsToggleEfficiencyModeEnabled`); the button is a plain
                // AppBarButton (observed), so it never shows checked.
                for (name, c) in [("ProcessesPage_EndTaskButton", menus::cmd::END_TASK), ("ProcessesPage_RestartTaskButton", menus::cmd::RESTART), ("EfficiencyModeButton", menus::cmd::EFFICIENCY_MODE)] {
                    if let Ok(b) = find::<ButtonBase>(&root, name) {
                        b.Click(&RoutedEventHandler::new(move |_, _| {
                            post(Ev::PageCmd(PageId::Processes, c));
                            Ok(())
                        }))?;
                    }
                }
                {
                    let group: ToggleMenuFlyoutItem = find(&root, "ProcessesPage_View_GroupByTypeOption")?;
                    group.SetIsChecked(self.settings.get_bool(keys::GROUPING_ON).unwrap_or(true))?;
                    group.Click(&RoutedEventHandler::new(|_, _| {
                        post(Ev::GroupByType);
                        Ok(())
                    }))?;
                    find::<MenuFlyoutItem>(&root, "ProcessesPage_View_ExpandAllOption")?.Click(&RoutedEventHandler::new(|_, _| {
                        post(Ev::ExpandAll(true));
                        Ok(())
                    }))?;
                    find::<MenuFlyoutItem>(&root, "ProcessesPage_View_CollapseAllOption")?.Click(&RoutedEventHandler::new(|_, _| {
                        post(Ev::ExpandAll(false));
                        Ok(())
                    }))?;
                }
                Content::Grid(g)
            }
            PageId::Users => {
                // The original's Users page is the Processes page's DirectUI AtmView with the
                // Users columns (`TmUsersPageViewWithNpu`).
                let npu = tm_data::features::Features::read().npu.enabled;
                let pct = [keys::MEMORY_AS_PERCENTAGE, keys::DISK_AS_PERCENTAGE, keys::NETWORK_AS_PERCENTAGE].map(|k| self.settings.get_bool(k).unwrap_or(false));
                let g = Grid::new(&self.gfx, &root, self.hwnd, crate::grid::Tab::Users, self.mode == Mode::Dark, npu, self.settings.list_columns(crate::grid::USERS_TAB), false, pct)?;
                wire_grid_page(p, &root, &g)?;
                for (name, c) in [
                    ("UsersPage_DisconnectUserButton", menus::cmd::DISCONNECT),
                    ("UsersPage_ManageUserAccountsButton", menus::cmd::MANAGE_USER_ACCOUNTS),
                    ("TaskManager_OpenFileLocationButton", menus::cmd::OPEN_FILE_LOCATION),
                    ("TaskManager_SearchOnlineButton", menus::cmd::SEARCH_ONLINE),
                ] {
                    if let Ok(b) = find::<ButtonBase>(&root, name) {
                        b.Click(&RoutedEventHandler::new(move |_, _| {
                            post(Ev::UserCmd(c));
                            Ok(())
                        }))?;
                    }
                }
                Content::Grid(g)
            }
            PageId::AppHistory => {
                // The original's App history page is a DirectUI AtmView too
                // (`TmAppHistoryPageView`), with the "Resource usage since ..." line and the
                // "Delete usage history" link above the header.
                let g = Grid::new(&self.gfx, &root, self.hwnd, crate::grid::Tab::AppHistory, self.mode == Mode::Dark, false, self.settings.list_columns(crate::grid::APP_HISTORY_TAB), false, [false; 3])?;
                wire_grid_page(p, &root, &g)?;
                if let Ok(b) = find::<ButtonBase>(&root, "AppHistoryPage_OpenAppButton") {
                    b.Click(&RoutedEventHandler::new(|_, _| {
                        post(Ev::AppHistoryCmd(menus::cmd::SWITCH_TO));
                        Ok(())
                    }))?;
                }
                if let Ok(band) = find::<UIElement>(&root, "UsageHost") {
                    let b2 = band.clone();
                    band.PointerReleased(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
                        if let Some(p) = a.as_ref().and_then(|a| a.GetCurrentPoint(&b2).ok()).and_then(|p| p.Position().ok()) {
                            post(Ev::BandClick(p.X, p.Y));
                        }
                        Ok(())
                    }))?;
                }
                Content::Grid(g)
            }
            PageId::StartupApps => {
                // The original's Startup apps page is a DirectUI AtmView too
                // (`TmStartupPageView`), with the "Last BIOS time" line above the header.
                let g = Grid::new(&self.gfx, &root, self.hwnd, crate::grid::Tab::Startup, self.mode == Mode::Dark, false, self.settings.list_columns(crate::grid::STARTUP_TAB), false, [false; 3])?;
                wire_grid_page(p, &root, &g)?;
                for (name, c) in [
                    ("StartupAppsPage_EnableRunOnStartupButton", menus::cmd::ENABLE_STARTUP),
                    ("StartupAppsPage_DisableRunOnStartupButton", menus::cmd::DISABLE_STARTUP),
                    ("StartupAppsPage_PropertiesButton", menus::cmd::PROPERTIES),
                    ("TaskManager_OpenFileLocationButton", menus::cmd::OPEN_FILE_LOCATION),
                    ("TaskManager_SearchOnlineButton", menus::cmd::SEARCH_ONLINE),
                ] {
                    if let Ok(b) = find::<ButtonBase>(&root, name) {
                        b.Click(&RoutedEventHandler::new(move |_, _| {
                            post(Ev::StartupCmd(c));
                            Ok(())
                        }))?;
                    }
                }
                Content::Grid(g)
            }
            PageId::Details => {
                // The list is a SysListView32 in its own window over GridHost; the page's XAML
                // ScrollViewer isn't used.
                find::<UIElement>(&root, "Scroller")?.SetVisibility(Visibility::Collapsed)?;
                let host: FrameworkElement = find(&root, "GridHost")?;
                host.SizeChanged(&SizeChangedEventHandler::new(|_, _| {
                    post(Ev::Resize(PageId::Details));
                    Ok(())
                }))?;
                if let Ok(b) = find::<ButtonBase>(&root, "ResetFilter") {
                    b.Click(&RoutedEventHandler::new(|_, _| {
                        post(Ev::ResetFilter);
                        Ok(())
                    }))?;
                }
                // `TmCommandBar::InvokeMenu(0x76F3)` sends the list WM_COMMAND 0x76C0 (End process)
                for (name, c) in [("DetailsPage_EndTaskButton", menus::cmd::END_PROCESS), ("DetailsPage_RestartTaskButton", menus::cmd::RESTART)] {
                    if let Ok(b) = find::<ButtonBase>(&root, name) {
                        b.Click(&RoutedEventHandler::new(move |_, _| {
                            post(Ev::PageCmd(PageId::Details, c));
                            Ok(())
                        }))?;
                    }
                }
                let saved = self.settings.table(0, crate::listview::VARIANT);
                let list = DetailsList::new(ListKind::Details, self.hwnd, host, self.mode == Mode::Dark, saved, |e| post(Ev::List(e)))?;
                Content::Details(list)
            }
            PageId::Services => {
                // The original's Services page is the same WdcListView as Details.
                let host: FrameworkElement = find(&root, "GridHost")?;
                host.SizeChanged(&SizeChangedEventHandler::new(|_, _| {
                    post(Ev::Resize(PageId::Services));
                    Ok(())
                }))?;
                if let Ok(b) = find::<ButtonBase>(&root, "ResetFilter") {
                    b.Click(&RoutedEventHandler::new(|_, _| {
                        post(Ev::ResetFilter);
                        Ok(())
                    }))?;
                }
                // ServicesPage_StartService ... ServicesPage_SearchServiceOnline run the list's
                // commands (`WdcListView::OnCommand` with the row menu's ids).
                for (name, c) in [
                    ("ServicesPage_StartButton", menus::cmd::START_SERVICE),
                    ("ServicesPage_StopButton", menus::cmd::STOP_SERVICE_LIST),
                    ("ServicesPage_RestartButton", menus::cmd::RESTART_SERVICE),
                    ("ServicesPage_OpenServicesAppButton", menus::cmd::OPEN_SERVICES),
                    ("ServicesPage_SeeDetailsButton", menus::cmd::GO_TO_DETAILS),
                    ("TaskManager_SearchOnlineButton", menus::cmd::SEARCH_ONLINE_DETAILS),
                ] {
                    if let Ok(b) = find::<ButtonBase>(&root, name) {
                        b.Click(&RoutedEventHandler::new(move |_, _| {
                            post(Ev::ServiceCmd(c));
                            Ok(())
                        }))?;
                    }
                }
                let saved = self.settings.table(1, crate::listview::VARIANT);
                let list = DetailsList::new(ListKind::Services, self.hwnd, host, self.mode == Mode::Dark, saved, |e| post(Ev::List(e)))?;
                Content::Details(list)
            }
            PageId::Performance => {
                let host: FrameworkElement = find(&root, "GridHost")?;
                let host_el: UIElement = host.cast()?;
                let h2 = host_el.clone();
                // A transparent background makes the host hit-testable.
                let hg: XGrid = host.cast()?;
                hg.SetBackground(&tm_xaml::Windows::UI::Xaml::Media::SolidColorBrush::CreateInstanceWithColor(windows::UI::Color { A: 0, R: 0, G: 0, B: 0 })?)?;
                let h7 = host_el.clone();
                host_el.PointerPressed(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
                    if let Some(p) = a.as_ref().and_then(|a| a.GetCurrentPoint(&h2).ok()).and_then(|p| p.Position().ok()) {
                        // The summary view drags the window: keep the moves coming outside it.
                        if window::snapped() {
                            if let Some(ptr) = a.as_ref().and_then(|a| a.Pointer().ok()) {
                                let _ = h7.CapturePointer(&ptr);
                            }
                        }
                        post(Ev::Pointer(PageId::Performance, PtrKind::Pressed, p.X, p.Y));
                    }
                    Ok(())
                }))?;
                let h6 = host_el.clone();
                host_el.PointerReleased(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
                    if let Some(p) = a.as_ref().and_then(|a| a.GetCurrentPoint(&h6).ok()).and_then(|p| p.Position().ok()) {
                        post(Ev::Pointer(PageId::Performance, PtrKind::Released, p.X, p.Y));
                    }
                    Ok(())
                }))?;
                let h3 = host_el.clone();
                host_el.PointerMoved(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
                    if let Some(p) = a.as_ref().and_then(|a| a.GetCurrentPoint(&h3).ok()).and_then(|p| p.Position().ok()) {
                        post(Ev::Pointer(PageId::Performance, PtrKind::Moved, p.X, p.Y));
                    }
                    Ok(())
                }))?;
                host_el.PointerExited(&PointerEventHandler::new(move |_: Ref<IInspectable>, _: Ref<PointerRoutedEventArgs>| {
                    post(Ev::Pointer(PageId::Performance, PtrKind::Exited, 0.0, 0.0));
                    Ok(())
                }))?;
                let h4 = host_el.clone();
                host_el.RightTapped(&RightTappedEventHandler::new(move |_: Ref<IInspectable>, a: Ref<RightTappedRoutedEventArgs>| {
                    if let Some(p) = a.as_ref().and_then(|a| a.GetPosition(&h4).ok()) {
                        post(Ev::Pointer(PageId::Performance, PtrKind::RightTap, p.X, p.Y));
                    }
                    Ok(())
                }))?;
                let h5 = host_el.clone();
                host_el.PointerWheelChanged(&PointerEventHandler::new(move |_: Ref<IInspectable>, a: Ref<PointerRoutedEventArgs>| {
                    if let Some(p) = a.as_ref().and_then(|a| a.GetCurrentPoint(&h5).ok()) {
                        if let (Ok(pos), Ok(props)) = (p.Position(), p.Properties()) {
                            if !props.IsHorizontalMouseWheel().unwrap_or(false) {
                                post(Ev::PerfWheel(props.MouseWheelDelta().unwrap_or(0) as i16, pos.X, pos.Y));
                            }
                        }
                    }
                    Ok(())
                }))?;
                host.SizeChanged(&SizeChangedEventHandler::new(|_, _| {
                    post(Ev::Resize(PageId::Performance));
                    Ok(())
                }))?;
                // CopyDashboardReport and Open Resource Monitor (CommandKind 0x1d, 0x1e).
                if let Ok(b) = find::<ButtonBase>(&root, "PerformancePage_CopyReportButton") {
                    b.Click(&RoutedEventHandler::new(|_, _| {
                        post(Ev::PerfCopy);
                        Ok(())
                    }))?;
                }
                if let Ok(b) = find::<ButtonBase>(&root, "PerformancePage_LaunchResourceMonitorButton") {
                    b.Click(&RoutedEventHandler::new(|_, _| {
                        post(Ev::ResourceMonitor);
                        Ok(())
                    }))?;
                }
                if let Ok(area) = find::<Panel>(&root, "ContentArea") {
                    self.perf_host = Some((area, host.clone()));
                }
                let cpu_mode = crate::perf::CpuMode::from_setting(self.settings.get_u64("CpuMode"));
                let kernel = self.settings.get_bool("DashboardKernelTimeOn").unwrap_or(false);
                let charts_off = self.settings.get_bool("SidebarChartTurnedOff").unwrap_or(false);
                let charts_override = self.settings.get_bool("SidebarChartDisableOverridden").unwrap_or(false);
                let mut pp = PerfPage::new(&self.gfx, &host, self.hwnd, self.mode == Mode::Dark, cpu_mode, kernel, charts_off, charts_override)?;
                pp.set_rate(self.rate);
                Content::Perf(pp)
            }
            _ => {
                if let Ok(b) = find::<ButtonBase>(&root, "ResetFilter") {
                    b.Click(&RoutedEventHandler::new(|_, _| {
                        post(Ev::ResetFilter);
                        Ok(())
                    }))?;
                }
                Content::Plain
            }
        };
        self.pages.insert(p, Page { root, content });
        log!("page {:?} loaded in {:.1} ms", p, log::since_start_ms() - t0);
        Ok(())
    }

    fn navigate(&mut self, p: PageId) -> Result<()> {
        if self.current == Some(p) {
            return Ok(());
        }
        self.load_page(p)?;
        for (id, page) in self.pages.iter_mut() {
            page.root.SetVisibility(if *id == p { Visibility::Visible } else { Visibility::Collapsed })?;
            match &mut page.content {
                Content::Grid(g) => g.set_visible(*id == p),
                Content::Details(l) => l.set_visible(*id == p),
                Content::Perf(pp) => pp.set_visible(*id == p),
                _ => {}
            }
        }
        self.current = Some(p);
        // Only the Performance page shows GPU temperatures (see gpuinfo::set_temperatures_wanted).
        tm_data::gpuinfo::set_temperatures_wanted(p == PageId::Performance);
        // Only the Services page lists every service (see services::set_all_wanted); it gets a
        // sample right away instead of showing the rows of its last visit until the next one.
        tm_data::services::set_all_wanted(p == PageId::Services);
        // Likewise the sessions, for the Users page.
        tm_data::sessions::set_wanted(p == PageId::Users);
        // And the startup items, for Startup apps (read once, then on Run key and Startup
        // folder changes; `startup::current`).
        tm_data::startup::set_wanted(p == PageId::StartupApps);
        // And App history, whose monitor starts at the first visit (`SetView`) and then runs
        // on its own thread.
        tm_data::apphistory::set_wanted(p == PageId::AppHistory);
        if matches!(p, PageId::Services | PageId::Users | PageId::StartupApps | PageId::AppHistory) {
            self.pump.refresh_now();
        }
        // AtmDashboard::OnNavigateTo -> OnWindowResize, before the page's next data.
        if let Some(Page { content: Content::Perf(pp), .. }) = self.pages.get_mut(&p) {
            pp.window_resized(None);
        }
        if let Some(pg) = self.pages.get(&p) {
            let bar = find::<FrameworkElement>(&pg.root, "CommandBar").ok().and_then(|b| b.cast().ok());
            let list = matches!(pg.content, Content::Grid(_) | Content::Details(_) | Content::Perf(_));
            let list_window = match &pg.content {
                Content::Grid(g) => g.focus_window(),
                Content::Details(l) => l.focus_window(),
                Content::Perf(pp) => pp.focus_window(),
                _ => HWND::default(),
            };
            TAB_STOPS.with(|t| {
                let mut t = t.borrow_mut();
                t.command_bar = bar;
                t.list = list;
                t.list_window = list_window;
            });
        }
        // The page's list takes the focus, at start-up and after every navigation (observed:
        // the sorted header item on Processes and App history, the list on Details and
        // Services; Settings leaves it on the navigation item). At start-up XAML would otherwise
        // give it to the first focusable element, the filter box.
        match self.pages.get_mut(&p).map(|pg| &mut pg.content) {
            Some(Content::Grid(g)) => g.focus(),
            Some(Content::Details(l)) => l.focus(),
            // AtmDashboard::OnNavigateTo: the selected sidebar entry (observed: the Memory entry
            // focused after a navigation to its view).
            Some(Content::Perf(pp)) => {
                pp.focus_selected();
                pp.focus();
            }
            _ => {}
        }
        // Only the list pages need the process rows (see DataPump::set_lists_wanted).
        let lists = matches!(p, PageId::Processes | PageId::Details);
        self.pump.set_lists_wanted(lists);
        if lists {
            if let Some(d) = self.data.clone().filter(|d| !d.has_views) {
                self.data = Some(self.pump.with_views(&d));
            }
        }
        if let Some(d) = self.data.clone() {
            self.feed(p, d);
        }
        self.update_title_layout();
        self.apply_filter();
        self.update_commands();
        Ok(())
    }

    fn feed(&mut self, p: PageId, d: Arc<UiData>) {
        let icons = &mut self.icons;
        if let Some(page) = self.pages.get_mut(&p) {
            match &mut page.content {
                Content::Grid(g) => g.set_data(d),
                Content::Details(l) => l.set_data(d, icons),
                Content::Perf(pp) => pp.set_data(d),
                Content::Plain => {}
            }
        }
        if p == PageId::Services && self.current == Some(p) {
            // The command bar follows the selected services' states (UpdateXamlCommandBar).
            self.update_commands();
        }
        if p == PageId::StartupApps && self.current == Some(p) {
            self.update_bios_time();
            self.update_commands();
        }
        if p == PageId::Details {
            if let Some(pid) = self.pending_details_pid.take() {
                if let Some(Page { content: Content::Details(l), .. }) = self.pages.get_mut(&p) {
                    l.select_pid(pid);
                    l.focus();
                }
            }
        }
    }

    fn on_data(&mut self) {
        let Some(d) = self.pump.take() else { return };
        self.data_count += 1;
        // TM_TEST_MENU=row|header: open that menu once the second sample is in (screenshot
        // checks of the menus, which synthetic input can't open while an elevated window has
        // the foreground).
        if self.data_count == 2 {
            if let Ok(which) = std::env::var("TM_TEST_MENU") {
                unsafe {
                    SetTimer(Some(self.hwnd), match which.as_str() { "header" => 3, "columns" => 4, _ => 2 }, 300, None);
                }
            }
        }
        if self.data_count <= 2 {
            log!("data #{} (sample {} ms wall, views {} us)", self.data_count, d.snap.collect_wall_us / 1000, d.build_us);
        }
        // A sample taken just before a list page was shown has no rows yet.
        let d = if !d.has_views && matches!(self.current, Some(PageId::Processes | PageId::Details)) { self.pump.with_views(&d) } else { d };
        // `UpdateEcoMode` for every process, against the state the sample read
        let from = d.snap.time - d.snap.collect_wall_us as i64 * 10;
        for q in &d.snap.processes {
            self.eco.update(q.pid, q.dynamic.power_throttled, q.dynamic.priority_class, from);
        }
        let alive: std::collections::HashSet<u32> = d.snap.processes.iter().map(|q| q.pid).collect();
        self.eco.retain(|pid| alive.contains(&pid));
        self.data = Some(d.clone());
        if let Some(p) = self.current {
            self.feed(p, d);
        }
        self.update_commands();
    }

    fn filter_text(&self) -> String {
        self.filter.Text().map(|t| t.to_string()).unwrap_or_default()
    }

    fn update_clear_glyph(&self) {
        let shown = !self.filter_focused && !self.filter_text().is_empty() && self.filter.Visibility().is_ok_and(|v| v == Visibility::Visible);
        let _ = find::<UIElement>(&self.root, "FilterControl_ClearGlyph").and_then(|e| e.SetVisibility(if shown { Visibility::Visible } else { Visibility::Collapsed }));
    }

    fn apply_filter(&mut self) {
        self.update_clear_glyph();
        let f = self.filter_text();
        if let Some(p) = self.current {
            match self.pages.get_mut(&p) {
                Some(Page { content: Content::Grid(g), .. }) => g.set_filter(&f),
                Some(Page { content: Content::Details(l), root }) => {
                    // "No results": the XAML empty state shows where the list was.
                    let empty = l.set_filter(&f);
                    l.set_visible(!empty);
                    let _ = find::<UIElement>(root, "EmptyState").and_then(|e| e.SetVisibility(if empty { Visibility::Visible } else { Visibility::Collapsed }));
                }
                // App history, Startup apps, Users and Services have no rows until phase 5, so
                // any filter leaves them empty.
                Some(Page { content: Content::Plain, root }) => {
                    let empty = !f.is_empty();
                    let _ = find::<UIElement>(root, "EmptyState").and_then(|e| e.SetVisibility(if empty { Visibility::Visible } else { Visibility::Collapsed }));
                }
                _ => {}
            }
        }
    }

    fn grid_mut(&mut self, p: PageId) -> Option<&mut Grid> {
        match self.pages.get_mut(&p) {
            Some(Page { content: Content::Grid(g), .. }) => Some(g),
            _ => None,
        }
    }

    fn update_commands(&mut self) {
        let Some(p) = self.current else { return };
        if p == PageId::StartupApps {
            // `TmCommandBar::OnSelectedItemChanged` 0x140079f5c for tab 3:
            // StartupAppsPage_CommandBarUpdate(state == 9, state != 9, sel, sel, sel) with the
            // item's `WdcStartupMonitor::GetState` (8 enabled, 9 disabled, 0xE/0xF the same
            // that the user can't change): Enable only for a disabled item the user may
            // change, Disable for any other item (observed: Enable greyed and Disable enabled
            // on an enabled item, the reverse on a disabled one; Properties, Open file
            // location and Search online enabled for every row, packaged and missing files
            // included).
            let st = self.startup_selection().map(|(it, admin)| startup_state(&it, admin));
            self.page_vm.set_bool("CanEnableStartup", st == Some(9));
            self.page_vm.set_bool("CanDisableStartup", st.is_some_and(|s| s != 9));
            self.page_vm.set_bool("HasSelection", st.is_some());
            return;
        }
        if p == PageId::AppHistory {
            // AppHistoryPage_CommandBarUpdate(sel): Open app follows whether any row is
            // selected (observed: enabled for packaged, desktop and special rows alike)
            let sel = self.grid_mut(p).is_some_and(|g| g.has_selection());
            self.page_vm.set_bool("HasSelection", sel);
            return;
        }
        if p == PageId::Users {
            // UsersPage_CommandBarUpdate(sel, sel, sel): Disconnect, Open file location and
            // Search online follow whether any row is selected.
            let sel = self.grid_mut(p).is_some_and(|g| g.has_selection());
            self.page_vm.set_bool("HasSelection", sel);
            return;
        }
        if p == PageId::Services {
            // ServicesPage_CommandBarUpdate(start, stop, restart, see details, search online)
            let st = service_set_state(&self.service_selection());
            self.page_vm.set_bool("CanStartService", st > 1);
            self.page_vm.set_bool("CanStopService", st == 1 || st == 3);
            self.page_vm.set_bool("HasSelection", st != 0);
            return;
        }
        let sel = match self.pages.get(&p).map(|pg| &pg.content) {
            Some(Content::Grid(g)) => g.has_selection(),
            Some(Content::Details(l)) => !l.selected_pids().is_empty(),
            _ => false,
        };
        // `OnSelectedItemChanged` 0x140079bc8 -> ProcessesPage_CommandBarUpdate(end task,
        // restartable, efficiency mode): End task for a selected process, group or window row
        // that is not a kernel process (service rows: no); the item flag 0x10 (Explorer) swaps
        // End task for Restart task (inferred from the menus, which do the same). The
        // AllowEndTask policy of `RunTimeSettings::IsEndTaskAllowed` (MDM, non-administrators)
        // is not read.
        // Efficiency mode: a process item (0x650) that End task is on for, not a group (item
        // flag bit 31) and not on the deny list.
        let mut can_eco = false;
        let (can_end, restart) = match self.pages.get(&p).map(|pg| &pg.content) {
            Some(Content::Grid(g)) => match g.selection_info() {
                Some(s) if matches!(s.kind, tm_model::views::RowKind::Process | tm_model::views::RowKind::Group | tm_model::views::RowKind::Window) => {
                    let t = self.item_type(s.kind, s.pid.or(s.members.first().copied()), s.hwnd);
                    let end = t & menus::item::KERNEL == 0;
                    can_eco = end && s.kind == tm_model::views::RowKind::Process && s.pid.is_some_and(|pid| !self.eco_denied(pid));
                    (end, t & menus::item::RESTARTABLE != 0)
                }
                _ => (false, false),
            },
            Some(Content::Details(l)) => {
                let first = l.selected_pids().first().copied();
                (first.is_some(), first.is_some_and(|pid| self.item_type(tm_model::views::RowKind::Process, Some(pid), None) & menus::item::RESTARTABLE != 0))
            }
            _ => (false, false),
        };
        if let Some(pg) = self.pages.get(&p) {
            let (end, rs) = if p == PageId::Details { ("DetailsPage_EndTaskButton", "DetailsPage_RestartTaskButton") } else { ("ProcessesPage_EndTaskButton", "ProcessesPage_RestartTaskButton") };
            let vis = |on: bool| if on { Visibility::Visible } else { Visibility::Collapsed };
            if let Ok(b) = find::<UIElement>(&pg.root, end) {
                let _ = b.SetVisibility(vis(!restart));
            }
            if let Ok(b) = find::<UIElement>(&pg.root, rs) {
                let _ = b.SetVisibility(vis(restart));
            }
        }
        self.page_vm.set_bool("CanEndTask", can_end);
        self.page_vm.set_bool("CanEfficiencyMode", can_eco && p == PageId::Processes);
        self.page_vm.set_bool("HasSelection", sel);
    }

    fn render(&mut self) {
        if !self.title_icon_drawn {
            let px = (16.0 * window::scale_for(self.hwnd)).round() as u32;
            let path = format!(r"{}\System32\Taskmgr.exe", std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()));
            if let Some(bmp) = self.icons.get(&path, px) {
                let r = self.title_icon.draw(&self.gfx, |dc, w, h| unsafe {
                    dc.Clear(None);
                    dc.DrawBitmap(&bmp, Some(&crate::gfx::rect(0.0, 0.0, w, h)), 1.0, windows::Win32::Graphics::Direct2D::D2D1_INTERPOLATION_MODE_LINEAR, None, None);
                    Ok(())
                });
                self.title_icon_drawn = matches!(r, Ok(true));
            }
        }
        let Some(p) = self.current else { return };
        let pal = self.palette.clone();
        let gfx = &self.gfx;
        let icons = &mut self.icons;
        if let Some(page) = self.pages.get_mut(&p) {
            let r = match &mut page.content {
                Content::Grid(g) if g.needs_redraw() => g.render(gfx, &pal, icons),
                Content::Details(_) => Ok(()),
                Content::Perf(pp) if pp.needs_redraw() => pp.render(gfx, &pal),
                _ => Ok(()),
            };
            if let Err(e) = r {
                log!("render {:?} failed: {e:?}", p);
            }
            // A header drag's items are sliding: draw again next frame (XAML raises no
            // Rendering events while it has nothing of its own to draw).
            if matches!(&page.content, Content::Grid(g) if g.needs_redraw()) {
                unsafe {
                    SetTimer(Some(self.hwnd), ANIMATION_TIMER, 15, None);
                }
            }
        }
        if self.populated_ms.is_none() && self.data.is_some() {
            if let Some(f) = self.first_frame_ms {
                let now = log::since_start_ms();
                self.populated_ms = Some(now);
                log!("STARTUP first_frame_ms={f:.1} populated_ms={now:.1}");
                log::flush();
            }
        }
    }

    fn invalidate_all(&mut self) {
        for page in self.pages.values_mut() {
            match &mut page.content {
                Content::Grid(g) => g.invalidate(),
                Content::Perf(pp) => pp.invalidate(),
                Content::Details(_) | Content::Plain => {}
            }
        }
    }

    fn apply_theme(&mut self) {
        let mode = theme::resolve(self.app_theme);
        // Rebuild the palette even when the mode is unchanged: the accent may have changed.
        self.mode = mode;
        self.palette = Palette::new(mode);
        let _ = self.root.SetRequestedTheme(element_theme(mode));
        window::set_preferred_app_mode(self.app_theme.index());
        window::set_dark(self.hwnd, mode == Mode::Dark);
        self.caption_visuals();
        menus::set_immersive(mode != Mode::HighContrast);
        for page in self.pages.values_mut() {
            match &mut page.content {
                Content::Grid(g) => g.set_theme(mode == Mode::Dark),
                Content::Details(l) => l.set_theme(mode == Mode::Dark),
                Content::Perf(pp) => pp.set_theme(mode == Mode::Dark),
                _ => {}
            }
        }
        self.invalidate_all();
        log!("theme {:?}", mode);
    }

    /// Caption button backgrounds and glyphs for the hover/pressed/active state and theme.
    /// Colors are the Windows 11 caption button colors (close: #C42B1C).
    fn caption_visuals(&mut self) {
        use tm_xaml::Windows::UI::Xaml::Media::SolidColorBrush;
        let c = |a: u8, r: u8, g: u8, b: u8| SolidColorBrush::CreateInstanceWithColor(windows::UI::Color { A: a, R: r, G: g, B: b }).ok();
        if self.mode == Mode::HighContrast {
            self.caption_visuals_hc();
            return;
        }
        let _ = find::<UIElement>(&self.root, "HcCaptionFill").and_then(|e| e.SetVisibility(Visibility::Collapsed));
        if let Ok(b) = find::<TextBox>(&self.root, "FilterControl_AutoSuggestBox") {
            let _ = b.ClearValue(&tm_xaml::Windows::UI::Xaml::Controls::Control::BorderBrushProperty().unwrap());
        }
        if let Some(g) = &self.gap_brush {
            let v = if self.mode == Mode::Light { 0xF3 } else { 0x20 };
            let _ = g.SetColor(windows::UI::Color { A: 255, R: v, G: v, B: v });
        }
        self.show_hc_glyphs(false);
        for b in &self.caption.borders {
            let _ = b.SetMargin(tm_xaml::Windows::UI::Xaml::Thickness::default());
            let _ = b.SetBorderThickness(tm_xaml::Windows::UI::Xaml::Thickness::default());
            let _ = b.SetWidth(window::CAPTION_W_DIP as f64);
            let _ = b.SetHeight(window::CAPTION_H_DIP as f64);
        }
        let dark = self.mode != Mode::Light;
        let fg = if dark { 255 } else { 0 };
        let codes = [HTMINBUTTON, HTMAXBUTTON, HTCLOSE];
        for (i, code) in codes.iter().enumerate() {
            let hover = self.caption.hover == Some(*code);
            let pressed = hover && self.caption.pressed == Some(*code);
            let bg = if *code == HTCLOSE && hover {
                c(if pressed { 0xE6 } else { 0xFF }, 0xC4, 0x2B, 0x1C)
            } else if pressed {
                c(if dark { 0x0A } else { 0x06 }, fg, fg, fg)
            } else if hover {
                c(if dark { 0x0F } else { 0x09 }, fg, fg, fg)
            } else {
                c(0, 0, 0, 0)
            };
            if let Some(bg) = bg {
                let _ = self.caption.borders[i].SetBackground(&bg);
            }
            let glyph = if *code == HTCLOSE && hover {
                c(0xFF, 255, 255, 255)
            } else if !self.caption.active {
                // observed in light: #929292 glyphs (40 % black) when inactive
                c(if dark { 0x5D } else { 0x66 }, fg, fg, fg)
            } else {
                // observed: white in dark, pure black in light
                c(0xFF, fg, fg, fg)
            };
            if let Some(g) = glyph {
                let _ = self.caption.glyphs[i].SetForeground(&g);
            }
        }
        let max = window::is_maximized(self.hwnd);
        if self.caption.maximized != Some(max) {
            self.caption.maximized = Some(max);
            let _ = self.caption.glyphs[1].SetGlyph(&HSTRING::from(if max { "\u{E923}" } else { "\u{E922}" }));
        }
        if let Ok(t) = find::<tm_xaml::Windows::UI::Xaml::Controls::TextBlock>(&self.root, "FilterControl_AppTitleTextBlock") {
            // observed in light: black when active, #616161 (60 % black) when inactive
            let b = if self.caption.active { c(0xFF, fg, fg, fg) } else { c(if dark { 0x5D } else { 0x99 }, fg, fg, fg) };
            if let Some(b) = b {
                let _ = t.SetForeground(&b);
            }
        }
    }

    /// High contrast: the original's caption is drawn by the system, so the title band and the
    /// pane around the content take the caption color (COLOR_ACTIVECAPTION / INACTIVECAPTION),
    /// the title the caption text color, and the buttons are ButtonFace boxes with ButtonText
    /// glyphs, 45 x 28 px from y 2 in each 46 px slot. Inactive, the system draws the boxes at
    /// 40 % over the caption color and the glyphs at 40 % over the box (measured: #717171 and
    /// #AAAAAA over #A6A6A6 in a dark contrast theme). Hover and pressed use Highlight (assumed;
    /// not measured).
    fn caption_visuals_hc(&mut self) {
        use tm_xaml::Windows::UI::Xaml::Media::SolidColorBrush;
        use windows::Win32::Graphics::Gdi::{GetSysColor, SYS_COLOR_INDEX};
        let sys = |i: i32| {
            let v = unsafe { GetSysColor(SYS_COLOR_INDEX(i)) };
            [(v & 0xff) as u8, ((v >> 8) & 0xff) as u8, ((v >> 16) & 0xff) as u8]
        };
        let mix = |a: [u8; 3], b: [u8; 3], t: f32| {
            let m = |x: u8, y: u8| (x as f32 * t + y as f32 * (1.0 - t)).round() as u8;
            [m(a[0], b[0]), m(a[1], b[1]), m(a[2], b[2])]
        };
        let brush = |c: [u8; 3]| SolidColorBrush::CreateInstanceWithColor(windows::UI::Color { A: 255, R: c[0], G: c[1], B: c[2] }).ok();
        let active = self.caption.active;
        // COLOR_ACTIVECAPTION 2, INACTIVECAPTION 3, CAPTIONTEXT 9, INACTIVECAPTIONTEXT 19,
        // HIGHLIGHT 13, HIGHLIGHTTEXT 14, BTNFACE 15, BTNTEXT 18.
        let caption = sys(if active { 2 } else { 3 });
        if let Some(g) = &self.gap_brush {
            let _ = g.SetColor(windows::UI::Color { A: 255, R: caption[0], G: caption[1], B: caption[2] });
        }
        if let (Some(b), Ok(fill)) = (brush(caption), find::<tm_xaml::Windows::UI::Xaml::Controls::Border>(&self.root, "HcCaptionFill")) {
            let _ = fill.SetBackground(&b);
            let _ = fill.SetVisibility(Visibility::Visible);
        }
        let codes = [HTMINBUTTON, HTMAXBUTTON, HTCLOSE];
        for (i, code) in codes.iter().enumerate() {
            let hot = self.caption.hover == Some(*code);
            let (mut fill, mut glyph) = if hot { (sys(13), sys(14)) } else { (sys(15), sys(18)) };
            if !active && !hot {
                fill = mix(fill, caption, 0.4);
                glyph = mix(glyph, fill, 0.4);
            }
            // Measured boxes: 45, 44 and 45 px wide with 1, 2 and 2 px gaps on their left. A hot
            // (hovered or pressed) box gains a 1 px HighlightText border just outside it.
            // Maximized (observed): 1 px from the top, 27 px tall, and 2 px further from the
            // right edge.
            let (gap, w) = [(1.0, 45.0), (2.0, 44.0), (2.0, 45.0)][i];
            let o = if hot { 1.0 } else { 0.0 };
            let maxed = window::is_maximized(self.hwnd);
            let (top, h, right) = if maxed { (1.0, 27.0, if i == 2 { 2.0 } else { 0.0 }) } else { (2.0, window::CAPTION_H_DIP as f64 - 2.0, 0.0) };
            let b = &self.caption.borders[i];
            let _ = b.SetMargin(tm_xaml::Windows::UI::Xaml::Thickness { Left: gap - o, Top: top - o, Right: right - o, Bottom: 0.0 });
            let _ = b.SetWidth(w + 2.0 * o);
            let _ = b.SetHeight(h + 2.0 * o);
            let _ = b.SetBorderThickness(tm_xaml::Windows::UI::Xaml::Thickness { Left: o, Top: o, Right: o, Bottom: o });
            if let Some(bb) = brush(sys(14)) {
                let _ = b.SetBorderBrush(&bb);
            }
            if let Some(b) = brush(fill) {
                let _ = self.caption.borders[i].SetBackground(&b);
            }
            if let Some(g) = brush(glyph) {
                for name in [["CaptionMinHc", ""], ["CaptionMaxHc", "CaptionRestoreHc"], ["CaptionCloseHc", ""]][i] {
                    if let Ok(p) = find::<tm_xaml::Windows::UI::Xaml::Shapes::Shape>(&self.root, name) {
                        let _ = p.SetFill(&g);
                    }
                }
            }
        }
        // The system's aliased contrast glyphs (Shell.xaml Caption*Hc) replace the font glyphs.
        self.caption.maximized = None;
        self.show_hc_glyphs(true);
        // The filter box's outline (observed): the elevation gradient (#202020 along the
        // bottom) while the window is active, plain ButtonText all round while inactive.
        if let Ok(b) = find::<TextBox>(&self.root, "FilterControl_AutoSuggestBox") {
            let prop = tm_xaml::Windows::UI::Xaml::Controls::Control::BorderBrushProperty().unwrap();
            if active {
                let _ = b.ClearValue(&prop);
            } else if let Some(br) = brush(sys(18)) {
                let _ = b.SetBorderBrush(&br);
            }
        }
        // Title (observed in High Contrast Black with a gold caption): opaque #202020 when
        // active, the scheme's Window (= ButtonFace) color, and opaque white when inactive, its
        // WindowText (the XBF's WindowInactive state sets ApplicationSecondaryForegroundThemeBrush);
        // neither is the caption text color.
        if let Ok(t) = find::<tm_xaml::Windows::UI::Xaml::Controls::TextBlock>(&self.root, "FilterControl_AppTitleTextBlock") {
            let tc = sys(if active { 5 } else { 8 });
            let tb = SolidColorBrush::CreateInstanceWithColor(windows::UI::Color { A: 0xFF, R: tc[0], G: tc[1], B: tc[2] }).ok();
            if let Some(b) = tb {
                let _ = t.SetForeground(&b);
            }
        }
    }

    /// Switches the caption buttons between the font glyphs and the contrast-theme paths.
    fn show_hc_glyphs(&self, hc: bool) {
        let vis = |on: bool| if on { Visibility::Visible } else { Visibility::Collapsed };
        let max = window::is_maximized(self.hwnd);
        for g in &self.caption.glyphs {
            let _ = g.SetVisibility(vis(!hc));
        }
        for (name, on) in [("CaptionMinHc", hc), ("CaptionMaxHc", hc && !max), ("CaptionRestoreHc", hc && max), ("CaptionCloseHc", hc)] {
            let _ = find::<UIElement>(&self.root, name).and_then(|e| e.SetVisibility(vis(on)));
        }
    }

    /// Minimal mode and the search UI (`XamlApp::SearchUIDisplayModeChanged`), observed: no
    /// search box on Performance and Settings, the title bar's glass closing over its place;
    /// below 540 DIPs the navigation view spans the title bar (its toggle button at the left),
    /// the icon moves to x 57, the title text goes and a search button stands in for the box
    /// until it is used, the box then sitting at x 85-342 (84 DIPs in from the frame, 258 wide).
    fn update_search_ui(&mut self) -> bool {
        use tm_xaml::Microsoft::UI::Xaml::Controls::NavigationViewDisplayMode;
        let vis = |on: bool| if on { Visibility::Visible } else { Visibility::Collapsed };
        let minimal = self.nav.DisplayMode().is_ok_and(|m| m == NavigationViewDisplayMode::Minimal);
        if minimal != self.minimal {
            self.minimal = minimal;
            if !minimal {
                self.search_expanded = false;
            }
            if let Ok(nav) = self.nav.cast::<FrameworkElement>() {
                let _ = XGrid::SetRow(&nav, if minimal { 0 } else { 1 });
                let _ = XGrid::SetRowSpan(&nav, if minimal { 2 } else { 1 });
            }
            let _ = find::<UIElement>(&self.root, "FilterControl_AppTitleTextBlock").and_then(|e| e.SetVisibility(vis(!minimal)));
            let _ = find::<FrameworkElement>(&self.root, "AppIconHost").and_then(|e| e.SetMargin(tm_xaml::Windows::UI::Xaml::Thickness { Left: if minimal { 56.0 } else { 18.0 }, Top: 16.0, Right: 0.0, Bottom: 0.0 }));
        }
        let page = !matches!(self.current, Some(PageId::Performance | PageId::Settings));
        let box_on = page && (!minimal || self.search_expanded);
        let _ = self.filter.SetVisibility(vis(box_on));
        // Its second Tab stop goes with it.
        let _ = find::<UIElement>(&self.root, "FilterControl_ProxyStop").and_then(|e| e.SetVisibility(vis(box_on)));
        let _ = find::<UIElement>(&self.root, "FilterControl_SearchGlyph").and_then(|e| e.SetVisibility(vis(box_on)));
        let button = find::<FrameworkElement>(&self.root, "FilterControl_SearchButton");
        let _ = button.as_ref().map(|b| b.SetVisibility(vis(page && minimal && !self.search_expanded)));
        if !box_on {
            self.update_clear_glyph();
            // The glass leaves a hole over the toggle button (48 DIPs, the compact pane) and,
            // on pages with a search box, the search button.
            let s = window::scale_for(self.hwnd);
            let hole_w = if page { 120.0 } else { 48.0 };
            let hole = if minimal { RECT { left: 0, top: 0, right: (hole_w * s).ceil() as i32, bottom: (52.0 * s) as i32 } } else { RECT::default() };
            window::set_filter_rect(hole);
            window::set_filter_glass(false);
            self.glass.layout(self.hwnd);
            return false;
        }
        if minimal {
            let _ = find::<ColumnDefinition>(&self.root, "FilterControl_LeftPadding").and_then(|c| c.SetWidth(GridLength { Value: 84.0, GridUnitType: GridUnitType::Pixel }));
            let _ = find::<ColumnDefinition>(&self.root, "FilterControl_MiddleColumn").and_then(|c| c.SetWidth(GridLength { Value: 0.0, GridUnitType: GridUnitType::Pixel }));
            if let Ok(fe) = self.filter.cast::<FrameworkElement>() {
                let _ = fe.SetWidth(258.0);
            }
            let _ = self.root.UpdateLayout();
            let s = window::scale_for(self.hwnd);
            window::set_filter_rect(RECT { left: 0, top: 0, right: ((84.0 + 258.0) * s).ceil() as i32, bottom: (52.0 * s) as i32 });
            window::set_filter_glass(false);
            self.glass.layout(self.hwnd);
            return false;
        }
        let _ = find::<ColumnDefinition>(&self.root, "FilterControl_LeftPadding").and_then(|c| c.SetWidth(GridLength { Value: 56.0, GridUnitType: GridUnitType::Pixel }));
        window::set_filter_glass(!self.filter_focused);
        true
    }

    fn update_title_layout(&mut self) {
        if !self.update_search_ui() {
            return;
        }
        let _ = self.root.UpdateLayout();
        // FilterControl_LayoutUpdated 0x1401007d8: the box is centred in the space right of the
        // title: middle = (grid width - title width - left padding - box width) / 2. The grid
        // ends 163 DIPs before the window edge (observed at 860 px: box at x 269-559).
        let width = self.title_bar.ActualWidth().unwrap_or(0.0);
        let title_w = find::<FrameworkElement>(&self.root, "FilterControl_AppTitleTextBlock").and_then(|t| t.ActualWidth()).unwrap_or(0.0);
        let pad = 57.0;
        let avail = (width - 163.0).max(0.0);
        // XamlHost::ResizeWindow 0x1400f2c70: SearchBoxMaxWidth = min(window width / 3, 600),
        // the width being GetWindowRect's (invisible borders included) in DIPs, rounded.
        let max_w = unsafe {
            let mut r = RECT::default();
            let _ = GetWindowRect(self.hwnd, &mut r);
            ((r.right - r.left) as f64 / window::scale_for(self.hwnd) as f64).round() / 3.0
        }
        .min(600.0);
        let box_w = max_w.min((avail - title_w - pad - 16.0).max(120.0));
        let middle = ((avail - title_w - pad - box_w) / 2.0).max(8.0);
        if !self.placeholder_trimmed {
            self.placeholder_trimmed = ellipsize_placeholder(&self.filter);
        }
        if let Ok(fe) = self.filter.cast::<FrameworkElement>() {
            let _ = fe.SetWidth(box_w);
        }
        if let Ok(col) = find::<ColumnDefinition>(&self.root, "FilterControl_MiddleColumn") {
            let _ = col.SetWidth(GridLength { Value: middle, GridUnitType: GridUnitType::Pixel });
        }
        // The glass windows are placed from the box's laid-out position, so run layout now.
        let _ = self.root.UpdateLayout();
        // Layout rounding of the fractional columns can leave the box a pixel left of where the
        // original puts it (269 at an 860 px window, 325 at 1029, measured with the box width
        // rounded as it renders): move it to that target.
        let target = ((pad + title_w + avail - box_w.round()) / 2.0).round();
        let x = self.filter.cast::<UIElement>().and_then(|e| e.TransformToVisual(None)).and_then(|t| t.TransformPoint(windows::Foundation::Point { X: 0.0, Y: 0.0 })).map(|p| p.X as f64);
        if let (Ok(x), Ok(col)) = (x, find::<ColumnDefinition>(&self.root, "FilterControl_MiddleColumn")) {
            if (x - target).abs() >= 0.5 && middle > 8.0 {
                let _ = col.SetWidth(GridLength { Value: middle + target - x, GridUnitType: GridUnitType::Pixel });
                let _ = self.root.UpdateLayout();
            }
        }
        self.update_filter_rect();
    }

    /// The glass windows around the shown filter box (`update_title_layout` only calls this
    /// while the box is shown).
    fn update_filter_rect(&self) {
        let Ok(fe) = self.filter.cast::<UIElement>() else { return };
        let Ok(t) = fe.TransformToVisual(None) else { return };
        let Ok(p) = t.TransformPoint(windows::Foundation::Point { X: 0.0, Y: 0.0 }) else { return };
        let w = self.filter.cast::<FrameworkElement>().and_then(|f| f.ActualWidth()).unwrap_or(0.0) as f32;
        let h = self.filter.cast::<FrameworkElement>().and_then(|f| f.ActualHeight()).unwrap_or(0.0) as f32;
        let s = window::scale_for(self.hwnd);
        window::set_filter_rect(RECT {
            left: (p.X * s) as i32,
            top: (p.Y * s) as i32,
            right: ((p.X + w) * s).ceil() as i32,
            bottom: ((p.Y + h) * s).ceil() as i32,
        });
        self.glass.layout(self.hwnd);
    }

    /// `UpdateFilterHoverVisualState` / `ShowFilterControlToolTip`: the box's PointerOver state
    /// and tooltip, driven by the filter glass window.
    fn filter_glass(&mut self, what: window::FilterGlass) {
        use window::FilterGlass as F;
        let control: Option<tm_xaml::Windows::UI::Xaml::Controls::Control> = self.filter.cast().ok();
        let focused = control.as_ref().and_then(|c| c.FocusState().ok()).is_some_and(|f| f != FocusState::Unfocused);
        let state = |name: &str| {
            if let Some(c) = &control {
                let _ = tm_xaml::Windows::UI::Xaml::VisualStateManager::GoToState(c, &HSTRING::from(name), false);
            }
        };
        let tip = |open: bool| {
            if let Some(t) = &self.filter_tip {
                let _ = t.SetIsOpen(open);
            }
        };
        match what {
            F::Hover if !focused => state("PointerOver"),
            F::Hover => {}
            F::Leave => {
                if !focused {
                    state("Normal");
                }
                tip(false);
            }
            F::ShowToolTip => tip(true),
            F::HideToolTip => tip(false),
            F::Click => {
                tip(false);
                post(Ev::FocusFilter);
            }
        }
    }

    /// Copy (`AtmDashboard::OnCopy`): the Performance page's report on the clipboard.
    fn perf_copy(&mut self) {
        let Some(Page { content: Content::Perf(pp), .. }) = self.pages.get(&PageId::Performance) else { return };
        if let Some(text) = pp.copy_report() {
            if let Err(e) = set_clipboard_text(self.hwnd, &text) {
                log!("copy: {e}");
            }
        }
    }

    /// The keyboard focus is in a XAML text box (the filter box).
    /// A left press on the Performance page: whether it is the second press of a double-click
    /// (the system's time and distance).
    fn perf_double_click(&mut self) -> bool {
        use windows::Win32::System::SystemInformation::GetTickCount;
        use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
        let mut pt = POINT::default();
        let now = unsafe {
            let _ = GetCursorPos(&mut pt);
            GetTickCount()
        };
        let (cx, cy) = unsafe { (GetSystemMetrics(SM_CXDOUBLECLK), GetSystemMetrics(SM_CYDOUBLECLK)) };
        let double = self.last_press.is_some_and(|(t, x, y)| now.wrapping_sub(t) <= unsafe { GetDoubleClickTime() } && (pt.x - x).abs() <= cx / 2 && (pt.y - y).abs() <= cy / 2);
        self.last_press = if double { None } else { Some((now, pt.x, pt.y)) };
        self.may_drag = !double;
        double
    }

    /// A press in the summary view may become a drag of the window.
    fn drag_start(&mut self) {
        self.drag = None;
        if self.snap.is_none() || !self.may_drag {
            return;
        }
        let mut pt = POINT::default();
        let mut wr = RECT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
            let _ = GetWindowRect(self.hwnd, &mut wr);
        }
        self.drag = Some((pt, POINT { x: wr.left, y: wr.top }, false));
    }

    /// `WdcMonitor::DragMonitor`: the window follows the cursor once it has moved past the drag
    /// threshold. True while dragging.
    fn drag_move(&mut self) -> bool {
        let Some((start, origin, active)) = self.drag else { return false };
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        let (dx, dy) = (pt.x - start.x, pt.y - start.y);
        let past = active || unsafe { dx.abs() > GetSystemMetrics(SM_CXDRAG) || dy.abs() > GetSystemMetrics(SM_CYDRAG) };
        if past {
            self.drag = Some((start, origin, true));
            unsafe {
                let _ = SetWindowPos(self.hwnd, None, origin.x + dx, origin.y + dy, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
        past
    }

    /// `WdcMonitor::SnapMonitor` and `AtmDashboard::SnapDashboard`: into the summary view
    /// showing `kind` (the sidebar, or the selected view's title and charts), or back. Going in,
    /// the window keeps WS_THICKFRAME and WS_BORDER only, the XAML views are hidden and the page
    /// fills the client area, and the window takes the part's width plus the frame around the
    /// original's DirectUI host, and `CalculateSnapSize`'s height as its whole height. Coming
    /// back restores the style, the views and the size.
    fn toggle_snap(&mut self, kind: crate::perf::Snap) {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowLongPtrW, SetWindowLongPtrW, GWL_STYLE};
        let hwnd = self.hwnd;
        let Some(Page { content: Content::Perf(pp), .. }) = self.pages.get_mut(&PageId::Performance) else { return };
        // The XAML views are hidden in the summary view: the page keeps the keyboard focus (Ctrl+C
        // still copies there).
        pp.focus();
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut wr);
        }
        let mut style = unsafe { GetWindowLongPtrW(hwnd, GWL_STYLE) };
        let (cx, cy) = match self.snap.take() {
            None => {
                let s = window::scale_for(hwnd);
                let px = |v: f32| (v * s).round() as i32;
                let (part_w, part_h) = pp.snap_size(kind);
                let (host_w, _) = pp.host_size();
                let win_w = wr.right - wr.left;
                self.snap = Some(SnapSaved { w: win_w, h: wr.bottom - wr.top, rect: wr });
                style &= !0x004b_0000;
                pp.set_snap(Some(kind));
                (px(part_w) + win_w - px(host_w - 1.0), px(part_h))
            }
            Some(saved) => {
                style |= 0x00cf_0000;
                pp.set_snap(None);
                (saved.w, saved.h)
            }
        };
        let on = self.snap.is_some();
        window::set_snap(on);
        if let Err(e) = self.place_perf_host(on) {
            log!("summary view: {e}");
        }
        self.last_press = None;
        self.drag = None;
        unsafe {
            SetWindowLongPtrW(hwnd, GWL_STYLE, style);
            let _ = SetWindowPos(hwnd, None, 0, 0, cx, cy, SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
        // The WM_SIZE above found the shell borrowed.
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(hwnd, &mut rc);
        }
        self.on_size(rc.right, rc.bottom);
    }

    /// The summary view's XAML side (`TMUpdateXamlViewsVisibility`): the title bar and the
    /// navigation view (with the page's command bar) hidden, and the page's host moved over the
    /// whole window, 1 px left of the client area as the page's host is 1 px left of the
    /// original's DirectUI host.
    fn place_perf_host(&self, snap: bool) -> Result<()> {
        use tm_xaml::Windows::UI::Xaml::Controls::Canvas;
        let Some((area, host)) = self.perf_host.clone() else { return Ok(()) };
        let root: Panel = self.root.cast()?;
        let el: UIElement = host.cast()?;
        let (from, to) = if snap { (area, root) } else { (root, area) };
        let kids = from.Children()?;
        let mut i = 0u32;
        if kids.IndexOf(&el, &mut i)? {
            kids.RemoveAt(i)?;
        }
        to.Children()?.Append(&el)?;
        XGrid::SetRowSpan(&host, if snap { 2 } else { 1 })?;
        Canvas::SetZIndex(&el, if snap { 2 } else { 0 })?;
        host.SetMargin(tm_xaml::Windows::UI::Xaml::Thickness { Left: if snap { -1.0 } else { 0.0 }, ..Default::default() })?;
        let v = if snap { Visibility::Collapsed } else { Visibility::Visible };
        self.title_bar.SetVisibility(v)?;
        self.nav.SetVisibility(v)?;
        Ok(())
    }

    /// WM_SIZE: the island fills the client area. Also called directly by a resize the shell
    /// makes itself, whose WM_SIZE arrives while the shell is borrowed.
    fn on_size(&mut self, w: i32, h: i32) {
        self.caption_visuals();
        unsafe {
            let _ = SetWindowPos(self.island, None, 0, 0, w, h, SWP_NOZORDER | SWP_NOACTIVATE);
        }
        self.glass.layout(self.hwnd);
        // TmWindowProc: a resize while the Performance page shows reaches
        // AtmDashboard::OnWindowResize.
        if self.current == Some(PageId::Performance) {
            if let Some(Page { content: Content::Perf(pp), .. }) = self.pages.get_mut(&PageId::Performance) {
                pp.window_resized(Some(w));
            }
        }
    }

    fn save_settings(&mut self) {
        for p in [PageId::Details, PageId::Services] {
            if let Some(Page { content: Content::Details(l), .. }) = self.pages.get_mut(&p) {
                let t = l.table_setting();
                self.settings.set_table(l.kind().table_index(), crate::listview::VARIANT, &t);
            }
        }
        // In the summary view the saved position is the window's before it (`SnapMonitor` saves
        // it with `PersistentSettings::UpdateSize`).
        if let Some(r) = self.snap.map(|s| s.rect).or_else(|| window::normal_rect(self.hwnd)) {
            self.settings.set_full_position(tm_settings::Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom });
        }
        if let Err(e) = self.settings.save(&self.settings_path) {
            log!("saving settings failed: {e}");
        }
    }

    fn on_vm_set(&mut self, name: &str, v: &IInspectable) {
        match name {
            "UpdateSpeedIndex" => {
                let r = match vm::as_i32(v).unwrap_or(1) {
                    0 => RefreshRate::High,
                    2 => RefreshRate::Low,
                    3 => RefreshRate::Paused,
                    _ => RefreshRate::Normal,
                };
                self.rate = r;
                self.pump.set_rate(r);
                self.settings.set_refresh_rate(r);
                log!("update speed {:?}", r);
            }
            "AppThemeIndex" => {
                self.app_theme = AppTheme::from_index(vm::as_i32(v).unwrap_or(0));
                self.settings.set_u64(keys::APP_THEME, self.app_theme.index() as u64);
                self.apply_theme();
            }
            "DefaultStartPageIndex" => {
                self.settings.set_u64(keys::DEFAULT_START_PAGE, vm::as_i32(v).unwrap_or(0).max(0) as u64);
            }
            "AlwaysOnTop" => {
                let on = vm::as_bool(v).unwrap_or(false);
                self.settings.set_bool(keys::ALWAYS_ON_TOP, on);
                unsafe {
                    let _ = SetWindowPos(self.hwnd, Some(if on { HWND_TOPMOST } else { HWND_NOTOPMOST }), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                }
            }
            "MinimizeOnUse" => self.settings.set_bool(keys::MINIMIZE_ON_USE, vm::as_bool(v).unwrap_or(true)),
            "HideWhenMinimized" => self.settings.set_bool(keys::HIDE_WHEN_MIN, vm::as_bool(v).unwrap_or(false)),
            "ShowFullAccountName" => {
                // RefreshAllUserNames
                let on = vm::as_bool(v).unwrap_or(false);
                self.settings.set_bool(keys::SHOW_FULL_ACCOUNT_NAME, on);
                tm_data::sessions::set_full_name(on);
                self.pump.refresh_now();
            }
            "ShowHistory" => {
                // `ToggleShowAllProcesses`: the rows, heat map totals and line follow at once
                let on = vm::as_bool(v).unwrap_or(true);
                self.settings.set_bool(keys::APP_HISTORY_SHOW_ALL, on);
                tm_data::apphistory::set_show_all(on);
                if let Some(g) = self.grid_mut(PageId::AppHistory) {
                    g.reset_view();
                }
                self.pump.refresh_now();
            }
            "ShowEcoModeDialog" => {
                let on = vm::as_bool(v).unwrap_or(true);
                self.settings.set_bool(keys::SHOW_ECO_MODE_DIALOG, on);
                self.eco_hide = !on;
            }
            "LkdAbortIfMemoryInsufficient" | "LkdCaptureHypervisorPages" | "LkdIncludeNonEssentialPages" | "LkdCaptureUserPages" => {
                // `FUN_1401dd360`..`FUN_1401dd480`: what the next live kernel dump asks for
                crate::dump::set_lkd_option(name, vm::as_bool(v).unwrap_or(false));
            }
            _ => {}
        }
        self.save_settings();
    }

    fn handle(&mut self, ev: Ev) {
        match ev {
            Ev::Navigate(p) => {
                if let Err(e) = self.navigate(p) {
                    log!("navigate {:?} failed: {e:?}", p);
                }
            }
            Ev::SelectNav(p) => {
                if select_nav_item(&self.root, &self.nav, p).is_err() {
                    let _ = self.navigate(p);
                }
            }
            Ev::Invoked(tag) => {
                if tag == "RunAsAdmin" {
                    self.run_as_admin();
                }
            }
            Ev::PaneOpened(open) => {
                self.settings.set_bool(keys::IS_NAVIGATION_MENU_OPENED, open);
                self.save_settings();
                use tm_xaml::Microsoft::UI::Xaml::Controls::NavigationViewDisplayMode;
                let overlay = open && !self.nav.DisplayMode().is_ok_and(|m| m == NavigationViewDisplayMode::Expanded);
                let pane = self.nav.OpenPaneLength().unwrap_or(0.0) as f32;
                if let Some(Page { content: Content::Perf(pp), .. }) = self.pages.get_mut(&PageId::Performance) {
                    pp.set_overlay(overlay.then_some(pane));
                }
            }
            Ev::FilterChanged => self.apply_filter(),
            Ev::ResetFilter => {
                let _ = self.filter.SetText(&HSTRING::new());
                self.apply_filter();
            }
            Ev::FocusFilter => {
                if self.minimal && !self.search_expanded {
                    self.search_expanded = true;
                    self.update_title_layout();
                }
                self.filter_focus_requested = true;
                let _ = self.filter.cast::<tm_xaml::Windows::UI::Xaml::Controls::Control>().and_then(|c| c.Focus(FocusState::Keyboard));
                let _ = self.filter.SelectAll();
            }
            Ev::Activation => {
                // GetActiveWindow stays this window for its own thread after another process's
                // window takes the foreground (observed in a contrast theme, where the caption
                // is drawn here: active colours while another process's window was in front)
                let active = unsafe { GetForegroundWindow() } == self.hwnd;
                for pg in self.pages.values_mut() {
                    if let Content::Grid(g) = &mut pg.content {
                        g.set_active(active);
                    }
                }
                if self.caption.active != active {
                    self.caption.active = active;
                    self.caption_visuals();
                }
            }
            Ev::FilterFocus(focused) => {
                // The original's box sits in a FocusProxyButton, so XAML's own focus restore
                // (window activation, theme change) never lands in it; only Ctrl+F, a click
                // (through the filter glass) or Tab do. Other focus goes back to the page's list.
                // A focused box can report focus again (the TextBox's inner parts); only
                // transitions count.
                if focused && self.filter_focused {
                    return;
                }
                let requested = std::mem::take(&mut self.filter_focus_requested) || FILTER_TAB.with(|c| c.take());
                if focused && !requested {
                    // The page's list, or on pages without one the selected navigation item.
                    if let Some(g) = self.current.and_then(|p| self.grid_mut(p)) {
                        g.focus();
                        return;
                    }
                    let target: Option<tm_xaml::Windows::UI::Xaml::Controls::Control> = self.nav.SelectedItem().ok().and_then(|i| i.cast().ok());
                    if target.and_then(|c| c.Focus(FocusState::Programmatic).ok()).unwrap_or(false) {
                        return;
                    }
                }
                if focused {
                    // Focus is in XAML now; reactivation shouldn't send it back to the list.
                    self.list_had_focus = false;
                }
                window::set_filter_glass(!focused && !self.minimal);
                self.glass.layout(self.hwnd);
                self.filter_focused = focused;
                self.update_clear_glyph();
                if !focused && self.minimal && self.search_expanded && self.filter_text().is_empty() {
                    self.search_expanded = false;
                    self.update_title_layout();
                }
                if focused {
                    self.filter_glass(window::FilterGlass::Leave);
                }
            }
            Ev::Scroll(p) => {
                if let Some(g) = self.grid_mut(p) {
                    g.sync_scroll();
                }
            }
            Ev::Resize(p) => match self.pages.get_mut(&p).map(|pg| &mut pg.content) {
                Some(Content::Grid(g)) => g.on_resize(),
                Some(Content::Details(l)) => l.layout(),
                Some(Content::Perf(pp)) => pp.invalidate(),
                _ => {}
            },
            Ev::Pointer(p, kind, x, y) => {
                if p == PageId::Performance {
                    let hwnd = self.hwnd;
                    let mut change = None;
                    // WdcMonitor::OnInput: the second press of a double-click switches the summary
                    // view (instead of pressing what is under it); in the summary view a drag
                    // moves the window (`DragMonitor`).
                    let double = matches!(kind, PtrKind::Pressed) && self.perf_double_click();
                    if double {
                        let target = match self.pages.get(&p) {
                            Some(Page { content: Content::Perf(pp), .. }) => pp.snap_target(x),
                            _ => return,
                        };
                        self.toggle_snap(target);
                        return;
                    }
                    match kind {
                        PtrKind::Pressed => self.drag_start(),
                        PtrKind::Moved => {
                            if self.drag_move() {
                                return;
                            }
                        }
                        PtrKind::Released => self.drag = None,
                        _ => {}
                    }
                    if let Some(Page { content: Content::Perf(pp), .. }) = self.pages.get_mut(&p) {
                        match kind {
                            PtrKind::Pressed => {
                                pp.pointer_pressed(x, y);
                                pp.focus();
                            }
                            // XAML gives its island the window focus after the press; the
                            // page's DirectUIHWND takes it back.
                            PtrKind::Released => {
                                pp.pointer_released(hwnd, x, y);
                                pp.focus();
                            }
                            PtrKind::Moved => pp.pointer_moved(x, y),
                            PtrKind::Exited => pp.pointer_exited(),
                            PtrKind::RightTap => change = pp.context_menu(hwnd, x, y),
                            _ => {}
                        }
                    }
                    self.perf_change(change);
                    return;
                }
                let mut out = Outcome::default();
                if let Some(g) = self.grid_mut(p) {
                    match kind {
                        PtrKind::Moved => g.pointer_moved(x, y),
                        PtrKind::Exited => g.pointer_exited(),
                        PtrKind::Pressed | PtrKind::RightTap => {
                            out = if matches!(kind, PtrKind::RightTap) { g.right_tapped(x, y) } else { g.pointer_pressed(x, y) };
                            g.focus();
                        }
                        PtrKind::DoubleTap => g.double_tapped(x, y),
                        PtrKind::Released => {}
                    }
                }
                self.update_commands();
                self.grid_outcome(p, out);
            }
            Ev::PerfKey(vk, shift) => {
                let hwnd = self.hwnd;
                let Some(Page { content: Content::Perf(pp), .. }) = self.pages.get_mut(&PageId::Performance) else { return };
                match pp.key(vk, shift) {
                    crate::perf::PerfKey::Leave(back) => self.leave_list(back),
                    crate::perf::PerfKey::Menu(x, y) => {
                        let change = pp.context_menu(hwnd, x, y);
                        self.perf_change(change);
                    }
                    crate::perf::PerfKey::Selector(j) => pp.open_selector(hwnd, j),
                    crate::perf::PerfKey::None => {}
                }
            }
            Ev::PerfWheel(delta, x, _y) => {
                if let Some(Page { content: Content::Perf(pp), .. }) = self.pages.get_mut(&PageId::Performance) {
                    pp.wheel(delta, x);
                }
            }
            Ev::Wheel(p, delta, horizontal) => {
                if let Some(g) = self.grid_mut(p) {
                    g.wheel(delta, horizontal);
                }
            }
            Ev::Header(p, kind, x, y) => {
                let mut out = Outcome::default();
                let mut resizer = false;
                if let Some(g) = self.grid_mut(p) {
                    match kind {
                        PtrKind::Moved => out = g.header_moved(x, y),
                        // The header is part of the list (the original's DirectUI window), so a
                        // click on it leaves the keyboard focus with the list; XAML moves the
                        // focus to its island when the pointer capture ends.
                        PtrKind::Pressed => {
                            g.header_pressed(x, y);
                            g.focus();
                        }
                        PtrKind::Released => {
                            out = g.header_released(x, y);
                            g.focus();
                        }
                        PtrKind::Exited => g.header_exited(),
                        PtrKind::RightTap => out = g.header_right_tapped(x, y),
                        PtrKind::DoubleTap => {}
                    }
                    resizer = !matches!(kind, PtrKind::Exited) && g.header_resizer_at(x, y);
                }
                // XAML sets the arrow on WM_SETCURSOR before the pointer event arrives here, so
                // the resize cursor set now stays until the next move.
                if resizer {
                    unsafe {
                        if let Ok(c) = LoadCursorW(None, IDC_SIZEWE) {
                            SetCursor(Some(c));
                        }
                    }
                }
                self.grid_outcome(p, out);
            }
            Ev::List(e) => self.on_list(e),
            Ev::DialogLayout => {
                // the Processor affinity dialog opens where the last one was scrolled to, once its
                // list has been measured (the card's SizeChanged; at Opened it has no extent yet)
                if let Some(a) = self.affinity_dialog.as_mut() {
                    if let Some(y) = a.restore.filter(|_| a.scroll.ExtentHeight().unwrap_or(0.0) > 0.0) {
                        a.restore = None;
                        let v = windows::Foundation::PropertyValue::CreateDouble(y).ok().and_then(|v| v.cast::<windows::Foundation::IReference<f64>>().ok());
                        let _ = a.scroll.ChangeViewWithOptionalAnimation(None, v.as_ref(), None, true);
                    }
                }
                // Hole in the list window where the dialog's card is. At Opened the card has
                // no size yet; its SizeChanged comes back here once it has one.
                let card = self.open_dialog.as_ref().and_then(|d| d.cast::<tm_xaml::Windows::UI::Xaml::DependencyObject>().ok()).and_then(|d| find_descendant(&d, "BackgroundElement"));
                let s = window::scale_for(self.hwnd);
                let rect = card.as_ref().and_then(|c| {
                    let fe: FrameworkElement = c.cast().ok()?;
                    let p = fe.cast::<UIElement>().ok()?.TransformToVisual(None).ok()?.TransformPoint(windows::Foundation::Point { X: 0.0, Y: 0.0 }).ok()?;
                    let (w, h) = (fe.ActualWidth().ok()? as f32, fe.ActualHeight().ok()? as f32);
                    (w > 0.0 && h > 0.0).then(|| RECT { left: (p.X * s).floor() as i32, top: (p.Y * s).floor() as i32, right: ((p.X + w) * s).ceil() as i32, bottom: ((p.Y + h) * s).ceil() as i32 })
                });
                if !self.open_dialog_sized {
                    if let Some(fe) = card.and_then(|c| c.cast::<FrameworkElement>().ok()) {
                        self.open_dialog_sized = fe
                            .SizeChanged(&SizeChangedEventHandler::new(|_, _| {
                                post(Ev::DialogLayout);
                                Ok(())
                            }))
                            .is_ok();
                    }
                }
                log!("dialog card {:?}", rect.map(|r| (r.left, r.top, r.right, r.bottom)));
                if let (Some(r), Some(l)) = (rect, self.cur_list()) {
                    l.set_hole(Some(r));
                }
            }
            Ev::DialogClosed => {
                self.open_dialog = None;
                if let Some(l) = self.cur_list() {
                    l.set_hole(None);
                }
            }
            Ev::DumpDialogOpened(id) => {
                let ui = match self.dump_job.as_mut() {
                    Some(j) if j.id == id => j.opened(),
                    _ => Vec::new(),
                };
                self.dump_ui(ui);
            }
            Ev::DumpDialogClosed(id, result) => {
                if self.dump_job.as_ref().is_some_and(|j| j.id == id) {
                    self.dump_dialog = None;
                    let ui = self.dump_job.as_mut().map(|j| j.closed(result)).unwrap_or_default();
                    self.dump_ui(ui);
                }
            }
            Ev::DumpCopyPath => {
                // the Copy path button (0x14026eb3c): the bare path
                if let Some(j) = &self.dump_job {
                    let text: Vec<u16> = j.path.encode_utf16().chain([0]).collect();
                    if let Err(e) = set_clipboard_text(self.hwnd, &text) {
                        log!("copy path: {e}");
                    }
                }
            }
            Ev::FocusDumpSettings => self.focus_dump_settings(),
            Ev::ColumnsDialogDone(ok) => {
                if let Some(l) = self.cur_list() {
                    l.set_hole(None);
                }
                if let Some((_, boxes)) = self.columns_dialog.take() {
                    if ok {
                        let mask = boxes.iter().filter(|(_, c)| c.IsChecked().ok().and_then(|v| v.Value().ok()).unwrap_or(false)).fold(1u64, |m, (b, _)| m | (1u64 << b));
                        if let Some(l) = self.cur_list() {
                            l.set_shown(mask);
                        }
                        self.save_settings();
                    }
                }
                if let Some(l) = self.cur_list() {
                    l.set_visible(true);
                    l.focus();
                }
            }
            Ev::ServiceCmd(c) => self.service_command(c),
            Ev::UserCmd(c) => self.user_command(c),
            Ev::StartupCmd(c) => self.startup_command(c),
            Ev::AppHistoryCmd(c) => self.app_history_command(c),
            Ev::BandClick(x, y) => {
                if self.grid_mut(PageId::AppHistory).is_some_and(|g| g.link_hit(x, y)) {
                    self.reset_usage();
                }
            }
            Ev::UserConfirmed(c, session) => unsafe {
                // DisconnectUser / LogoffUser (WTSDisconnectSession, WTSLogoffSession, no wait)
                use windows::Win32::System::RemoteDesktop::{WTSDisconnectSession, WTSLogoffSession, WTS_CURRENT_SERVER_HANDLE};
                let r = if c == menus::cmd::DISCONNECT { WTSDisconnectSession(Some(WTS_CURRENT_SERVER_HANDLE), session, false) } else { WTSLogoffSession(Some(WTS_CURRENT_SERVER_HANDLE), session, false) };
                if let Err(e) = r {
                    log!("user command {c} on session {session} failed: {e:?}");
                }
            },
            Ev::EndTaskConfirmed => {
                let pids = std::mem::take(&mut self.pending_end_task);
                self.end_processes(&pids, false);
            }
            Ev::DetailsEndConfirmed => self.details_end_run(),
            Ev::PriorityDone(ok) => self.details_priority_run(ok),
            Ev::AffinityClick(i) => self.affinity_click(i),
            Ev::AffinityGroup => self.affinity_group(),
            Ev::AffinityDone(ok) => self.affinity_done(ok),
            Ev::EcoModeDialogDone(ok) => {
                let Some((p, cb)) = self.eco_dialog.take() else { return };
                // the box is bound two-way to HideEcoModeDialog, so Cancel keeps its state too
                let hide = cb.IsChecked().ok().and_then(|v| v.Value().ok()).unwrap_or(false);
                self.eco_hide = hide;
                if ok {
                    // `FUN_1401dac4c` for 0x7763: ShowEcoModeDialog from the box, saved (WM_COMMAND
                    // 0x96AB), then the toggle on that page's selection
                    self.settings.set_bool(keys::SHOW_ECO_MODE_DIALOG, !hide);
                    self.settings_vm.set_bool("ShowEcoModeDialog", !hide);
                    self.save_settings();
                    if let Some((pid, ct, _)) = self.eco_target(p) {
                        self.eco_toggle(pid, ct);
                    }
                }
            }
            Ev::PageCmd(p, c) => {
                if p == PageId::Details {
                    if let Some(&pid) = self.details().map(|l| l.selected_pids()).unwrap_or_default().first() {
                        self.details_command(pid, c);
                    }
                } else {
                    self.command(p, c);
                }
            }
            Ev::DeleteKey => {
                // `WdcMonitor::OnFileMenuInvoke` 0x1400bfdb8: only on the Details page (tab 5),
                // as that list's End process (0x76C0); on every other page the key does nothing
                // (the grid's own Delete handling in `AtmView::OnInput` never sees the key)
                if self.current == Some(PageId::Details) {
                    if let Some(&pid) = self.details().map(|l| l.selected_pids()).unwrap_or_default().first() {
                        self.details_command(pid, menus::cmd::END_PROCESS);
                    }
                }
            }
            Ev::IslandBoundary(forward) => {
                use tm_xaml::Windows::UI::Xaml::Controls::Control;
                // Tab from the search box's second stop (last in the clone's tree) goes on to
                // the command bar.
                let in_proxy = find::<Control>(&self.root, "FilterControl_ProxyStop").ok().and_then(|c| c.FocusState().ok()).is_some_and(|f| f != FocusState::Unfocused);
                if forward && in_proxy {
                    let first = TAB_STOPS.with(|t| t.borrow().command_bar.as_ref().and_then(|c| tm_xaml::Windows::UI::Xaml::Input::FocusManager::FindFirstFocusableElement(c).ok()));
                    if let Some(c) = first.and_then(|f| f.cast::<Control>().ok()) {
                        unsafe {
                            let _ = SetFocus(Some(self.island));
                        }
                        let _ = c.Focus(FocusState::Keyboard);
                        return;
                    }
                }
                // Shift+Tab from the search box (first in the clone's tree) goes to Settings.
                let in_filter = self.filter.cast::<Control>().ok().and_then(|c| c.FocusState().ok()).is_some_and(|f| f != FocusState::Unfocused);
                if !forward && in_filter {
                    if let Some(c) = self.nav.SettingsItem().ok().and_then(|i| i.cast::<Control>().ok()) {
                        unsafe {
                            let _ = SetFocus(Some(self.island));
                        }
                        let _ = c.Focus(FocusState::Keyboard);
                    }
                } else if TAB_STOPS.with(|t| t.borrow().list) {
                    post(Ev::EnterList(forward));
                }
            }
            Ev::FocusAfterList(back) => {
                use tm_xaml::Windows::UI::Xaml::Controls::Control;
                self.leaving_list = false;
                let target = if back {
                    TAB_STOPS.with(|t| t.borrow().command_bar.as_ref().and_then(|c| tm_xaml::Windows::UI::Xaml::Input::FocusManager::FindLastFocusableElement(c).ok()))
                } else {
                    self.nav.cast().ok().and_then(|n| find_descendant(&n, "TogglePaneButton"))
                };
                let moved = target.and_then(|t| t.cast::<Control>().ok()).is_some_and(|c| c.Focus(FocusState::Keyboard).unwrap_or(false));
                if !moved {
                    let reason = if back { tm_xaml::Windows::UI::Xaml::Hosting::XamlSourceFocusNavigationReason::Last } else { tm_xaml::Windows::UI::Xaml::Hosting::XamlSourceFocusNavigationReason::First };
                    if let Ok(r) = tm_xaml::Windows::UI::Xaml::Hosting::XamlSourceFocusNavigationRequest::CreateInstance(reason) {
                        let _ = self.source.NavigateFocus(&r);
                    }
                }
            }
            Ev::EnterList(header) => {
                match self.current.and_then(|p| self.pages.get_mut(&p)).map(|pg| &mut pg.content) {
                    Some(Content::Grid(g)) => {
                        g.enter(header);
                        g.focus();
                    }
                    Some(Content::Perf(pp)) => {
                        pp.enter(header);
                        pp.focus();
                    }
                    Some(Content::Details(l)) => {
                        if header {
                            l.focus_header();
                        } else {
                            l.focus();
                        }
                    }
                    _ => {}
                }
            }
            Ev::GridFocus(p, f) => {
                // XAML focus reached the list's ScrollViewer (a click, or XAML's restore): the
                // list's keyboard focus lives in its access window, as the original's lives in
                // its DirectUI window.
                // GotFocus comes asynchronously: act only if the ScrollViewer still has the
                // focus (on a Tab out of the list it has already moved on).
                if f && !self.leaving_list {
                    if let Some(g) = self.grid_mut(p) {
                        let still = g.scroller().cast::<tm_xaml::Windows::UI::Xaml::Controls::Control>().ok().and_then(|c| c.FocusState().ok()).is_some_and(|s| s != FocusState::Unfocused);
                        if still {
                            g.focus();
                        }
                    }
                }
            }
            Ev::Key(p, vk) => {
                use windows::Win32::UI::Input::KeyboardAndMouse::{VK_APPS, VK_F10};
                let mut out = Outcome::default();
                if let Some(g) = self.grid_mut(p) {
                    if vk == VK_APPS.0 || vk == VK_F10.0 {
                        out.row_menu = g.has_selection();
                        if out.row_menu {
                            menus::set_anchor(g.menu_anchor());
                        }
                    } else {
                        out = g.key(vk);
                    }
                }
                self.update_commands();
                self.grid_outcome(p, out);
            }
            Ev::GroupByType => {
                let on = self
                    .pages
                    .get(&PageId::Processes)
                    .and_then(|pg| find::<ToggleMenuFlyoutItem>(&pg.root, "ProcessesPage_View_GroupByTypeOption").ok())
                    .and_then(|t| t.IsChecked().ok())
                    .unwrap_or(true);
                if let Some(g) = self.grid_mut(PageId::Processes) {
                    g.set_grouping_setting(on);
                }
                self.settings.set_bool(keys::GROUPING_ON, on);
                self.save_settings();
            }
            Ev::ExpandAll(e) => {
                if let Some(g) = self.grid_mut(PageId::Processes) {
                    g.expand_all(e);
                }
            }
            Ev::VmSet(name, v) => self.on_vm_set(&name, &v),
            Ev::TitleLayout => self.update_title_layout(),
            Ev::DpiChanged => {
                self.icons.clear();
                let icons = &mut self.icons;
                for p in [PageId::Details, PageId::Services] {
                    if let Some(Page { content: Content::Details(l), .. }) = self.pages.get_mut(&p) {
                        l.dpi_changed(icons);
                    }
                }
                self.title_icon_drawn = false;
                self.invalidate_all();
                // Through the search UI state: on pages without the box, the collapsed box
                // still reports its last place, and the glass must cover it.
                self.update_title_layout();
            }
            Ev::RunNewTask => run_file_dialog(self.hwnd),
            Ev::PerfCopy => self.perf_copy(),
            Ev::ResourceMonitor => launch_resource_monitor(),
            Ev::Rendering => {
                if self.first_frame_ms.is_none() {
                    let t = log::since_start_ms();
                    self.first_frame_ms = Some(t);
                    log!("first XAML frame");
                }
                // Only the first frames are needed; per-frame callbacks would cost CPU.
                if self.populated_ms.is_some() {
                    if let Some(tok) = self.rendering_token.take() {
                        let _ = CompositionTarget::RemoveRendering(tok);
                    }
                }
            }
        }
    }

    /// Tab out of the list into the XAML content (observed): forward to the navigation toggle,
    /// backward to the command bar's last element ("More app bar").
    /// A setting or command from the Performance page's menus.
    fn perf_change(&mut self, change: Option<crate::perf::PerfChange>) {
        match change {
            Some(crate::perf::PerfChange::Copy) => self.perf_copy(),
            Some(crate::perf::PerfChange::Snap(s)) => self.toggle_snap(s),
            Some(crate::perf::PerfChange::Graphs { turned_off, overridden }) => {
                self.settings.set_bool("SidebarChartTurnedOff", turned_off);
                self.settings.set_bool("SidebarChartDisableOverridden", overridden);
                self.save_settings();
            }
            Some(crate::perf::PerfChange::CpuMode(m)) => {
                self.settings.set_u64("CpuMode", m as u64);
                self.save_settings();
            }
            Some(crate::perf::PerfChange::KernelTimes(on)) => {
                self.settings.set_bool("DashboardKernelTimeOn", on);
                self.save_settings();
            }
            None => {}
        }
    }

    /// The Performance page's DirectUIHWND has the window focus.
    fn perf_focused(&self) -> bool {
        match self.pages.get(&PageId::Performance) {
            Some(Page { content: Content::Perf(pp), .. }) => unsafe { windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == pp.focus_window() },
            _ => false,
        }
    }

    fn leave_list(&mut self, back: bool) {
        self.list_had_focus = false;
        if let Some(g) = self.current.and_then(|p| self.grid_mut(p)) {
            g.leave_cells();
        }
        self.leaving_list = true;
        unsafe {
            let _ = SetFocus(Some(self.island));
        }
        // After XAML's own focus restore, which the island runs when it gets the focus.
        post(Ev::FocusAfterList(back));
    }

    /// Actions UI Automation clients asked for.
    fn uia_actions(&mut self) {
        for (h, a) in crate::uia::take_actions() {
            let p = self.grid_page_of(h).unwrap_or(PageId::Processes);
            let mut out = Outcome::default();
            if let Some(g) = self.grid_mut(p) {
                out = g.uia_action(a);
            }
            self.update_commands();
            self.grid_outcome(p, out);
        }
    }

    /// The grid page whose UI Automation host window is `h`.
    fn grid_page_of(&self, h: isize) -> Option<PageId> {
        self.pages.iter().find_map(|(id, pg)| match &pg.content {
            Content::Grid(g) if g.focus_window().0 as isize == h => Some(*id),
            _ => None,
        })
    }

    /// The current page when it is a grid page.
    fn cur_grid_page(&self) -> Option<PageId> {
        self.current.filter(|p| matches!(self.pages.get(p).map(|pg| &pg.content), Some(Content::Grid(_))))
    }

    fn details(&mut self) -> Option<&mut DetailsList> {
        match self.pages.get_mut(&PageId::Details) {
            Some(Page { content: Content::Details(l), .. }) => Some(l),
            _ => None,
        }
    }

    /// The shown page's list (Details or Services), which is the one its events come from.
    fn cur_list(&mut self) -> Option<&mut DetailsList> {
        let p = self.current?;
        match self.pages.get_mut(&p) {
            Some(Page { content: Content::Details(l), .. }) => Some(l),
            _ => None,
        }
    }

    /// The selected services: name, display name, state, PID.
    fn service_selection(&self) -> Vec<(String, String, u32, u32)> {
        let Some(Page { content: Content::Details(l), .. }) = self.pages.get(&PageId::Services) else { return Vec::new() };
        let Some(d) = &self.data else { return Vec::new() };
        l.selected_keys()
            .iter()
            .filter_map(|k| d.snap.all_services.iter().find(|s| &s.name == k))
            .map(|s| (s.name.clone(), s.display_name.clone(), s.state, s.pid))
            .collect()
    }

    /// Menu 30202 (`WdcListView` on the Services page), its items enabled as the command bar's.
    fn services_row_menu(&mut self) {
        let sel = self.service_selection();
        if sel.is_empty() {
            return;
        }
        let st = service_set_state(&sel);
        let Some(menu) = tm_res::menu(30202) else { return };
        let state = |c: u32| {
            let on = match c {
                menus::cmd::START_SERVICE => st > 1,
                menus::cmd::STOP_SERVICE_LIST | menus::cmd::RESTART_SERVICE | menus::cmd::GO_TO_DETAILS => st == 1 || st == 3,
                _ => true,
            };
            if on {
                menus::State::SHOW
            } else {
                menus::State::DISABLED
            }
        };
        let m = menus::build(&menu, &state, &|_| true, &[]);
        let c = menus::track(self.hwnd, m);
        if c != 0 {
            self.service_command(c);
        }
    }

    /// `WdcListView::OnCommand` on the Services page: Start acts on the selected services that
    /// aren't running (`StartServiceW` skips Continuing, Running and Starting), Stop and Restart
    /// on the running ones.
    fn service_command(&mut self, c: u32) {
        use menus::cmd;
        let sel = self.service_selection();
        let names = |running: bool| sel.iter().filter(|s| tm_model::views::service_running(s.2) == running).map(|s| s.0.clone()).collect::<Vec<_>>();
        match c {
            cmd::START_SERVICE => crate::svcctl::start(names(false), Some(crate::endtask::window_sink(self.hwnd))),
            cmd::STOP_SERVICE_LIST => crate::svcctl::stop(names(true), Some(crate::endtask::window_sink(self.hwnd))),
            cmd::RESTART_SERVICE => crate::svcctl::restart(names(true)),
            cmd::OPEN_SERVICES => crate::svcctl::open_services(self.hwnd),
            cmd::SEARCH_ONLINE_DETAILS => {
                if let Some(s) = sel.first() {
                    let (a, b) = crate::svcctl::search_terms(&s.0, &s.1);
                    search_online(&a, &b);
                }
            }
            cmd::GO_TO_DETAILS => {
                let Some(pid) = sel.first().map(|s| s.3).filter(|&p| p != 0) else { return };
                self.pending_details_pid = Some(pid);
                let _ = select_nav_item(&self.root, &self.nav, PageId::Details);
                if self.current == Some(PageId::Details) {
                    if let (Some(pid), Some(l)) = (self.pending_details_pid.take(), self.details()) {
                        l.select_pid(pid);
                        l.focus();
                    }
                }
            }
            _ => log!("services command {c} is not implemented"),
        }
    }

    /// Notifications of the Details and Services lists.
    fn on_list(&mut self, e: ListEvent) {
        match e {
            ListEvent::Selection => self.update_commands(),
            ListEvent::ColumnClick(i) => {
                if let Some(l) = self.cur_list() {
                    l.click_column(i);
                }
                self.save_settings();
            }
            ListEvent::ColumnsChanged => self.save_settings(),
            ListEvent::HeaderMenu => {
                // Menu 30201: Hide column, Select columns.
                let mut pt = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut pt);
                }
                let col = self.cur_list().and_then(|l| l.column_at(pt.x));
                let Some(menu) = tm_res::menu(30201) else { return };
                let m = menus::build(&menu, &|id| if id == 30413 && col.is_none_or(|c| c == 0) { menus::State::DISABLED } else { menus::State::SHOW }, &|_| true, &[]);
                match menus::track(self.hwnd, m) {
                    30413 => {
                        if let (Some(c), Some(l)) = (col, self.cur_list()) {
                            l.hide_column(c);
                        }
                        self.save_settings();
                    }
                    30414 => self.select_columns_dialog(),
                    _ => {}
                }
            }
            ListEvent::RowMenu if self.current == Some(PageId::Services) => self.services_row_menu(),
            ListEvent::RowMenu => self.details_row_menu(),
            ListEvent::Activate => {}
        }
    }

    /// The Details row menu (`WdcListView`'s menu ids: 30218, the variant with Restart, for
    /// Explorer; 30200 otherwise), filtered like the Processes menu for a process row.
    fn details_row_menu(&mut self) {
        let pids = self.details().map(|l| l.selected_pids()).unwrap_or_default();
        let Some(&pid) = pids.first() else { return };
        let t = self.item_type(tm_model::views::RowKind::Process, Some(pid), None);
        // Set priority: greyed by `GetSelectedProcessCount` and `HasDisabledOperations`, the
        // radio from the first row's Base priority value
        let count = self.details_selected_count(&pids, false);
        let priority = self.data.as_ref().and_then(|d| d.snap.processes.iter().find(|q| q.pid == pid)).map(|q| crate::priority::command_for_class(tm_model::views::priority_class(q)));
        // `WdcListView::OnMessage` 0x1400ce4d0: greyed for a process of the deny list (the
        // first selected row, `GetSelectedItem`), checked while it is in the throttled set
        let ctx = menus::RowContext {
            item_type: t,
            pid: Some(pid),
            expandable: false,
            expanded: false,
            efficiency_on: self.eco.is_throttled(pid),
            efficiency_denied: self.eco_denied(pid),
            resource_pct: [false; 3],
            users_page: false,
            has_window: false,
            priority,
            priority_greyed: crate::priority::menu_greyed(&count, pid),
            multi_process: count.normal + count.suspended + count.missing > 1,
        };
        let id = if t & menus::item::RESTARTABLE != 0 { 30218 } else { 30200 };
        let Some(menu) = tm_res::menu(id) else { return };
        let m = menus::build(&menu, &|c| menus::details_row_state(c, &ctx), &|c| menus::processes_submenu_shown(c, &ctx), &[]);
        let c = menus::track(self.hwnd, m);
        if c != 0 {
            self.details_command(pid, c);
        }
    }

    fn details_command(&mut self, pid: u32, c: u32) {
        use menus::cmd;
        let proc_ = self.data.as_ref().and_then(|d| d.snap.processes.iter().find(|q| q.pid == pid)).cloned();
        let path = proc_.as_ref().map(|q| q.info.image_path.clone()).unwrap_or_default();
        match c {
            cmd::OPEN_FILE_LOCATION if !path.is_empty() => open_file_location(&path),
            cmd::PROPERTIES if !path.is_empty() => unsafe {
                let _ = windows::Win32::UI::Shell::SHObjectProperties(Some(self.hwnd), windows::Win32::UI::Shell::SHOP_FILEPATH, &HSTRING::from(path.as_str()), None);
            },
            cmd::SEARCH_ONLINE_DETAILS | cmd::SEARCH_ONLINE => {
                let (a, b) = proc_.map(|q| (q.name.clone(), q.info.description.clone())).unwrap_or_default();
                search_online(&a, &b);
            }
            cmd::PROVIDE_FEEDBACK => unsafe {
                let _ = windows::Win32::UI::Shell::ShellExecuteW(Some(self.hwnd), windows::core::w!("open"), windows::core::w!("feedback-hub:?tabid=2&origin=taskmanager"), None, None, SW_SHOWNORMAL);
            },
            cmd::END_PROCESS => self.details_end(false),
            cmd::END_PROCESS_TREE => self.details_end(true),
            // `WdcApplicationsMonitor::RestartExplorerByPid` 0x14018b984
            cmd::RESTART if self.item_type(tm_model::views::RowKind::Process, Some(pid), None) & menus::item::PROCESS != 0 => self.end_processes(&[pid], true),
            cmd::EFFICIENCY_MODE => self.efficiency_mode(PageId::Details),
            crate::priority::REALTIME..=crate::priority::LOW => self.details_priority(c),
            cmd::SET_AFFINITY => self.details_affinity(),
            cmd::DEBUG => self.debug_process(PageId::Details),
            cmd::CREATE_MEMORY_DUMP | cmd::CREATE_DUMP_OLD => self.create_dump(PageId::Details),
            cmd::FULL_LIVE_DUMP | cmd::KERNEL_STACKS_DUMP => self.live_dump(c == cmd::KERNEL_STACKS_DUMP),
            cmd::LIVE_DUMP_SETTINGS => self.dump_settings(),
            _ => log!("command {c} is not implemented yet (phase 6)"),
        }
    }

    /// `GetSelectedProcessCount` over the Details list's selected rows (`selected_pids`, list
    /// order) and the snapshot; `critical` asks each row's ProcessBreakOnTermination
    /// (`endtask::process_critical`) until one has it.
    fn details_selected_count(&self, pids: &[u32], critical: bool) -> crate::priority::SelectedCount {
        let procs = self.data.as_ref().map(|d| &d.snap.processes);
        let find = |pid: u32| procs.and_then(|v| v.iter().find(|q| q.pid == pid));
        let rows: Vec<crate::priority::SelectedRow> = pids
            .iter()
            .map(|&pid| crate::priority::SelectedRow {
                pid,
                // the Details Status column's Suspended (`details_rows`)
                found: find(pid).map(|q| (q.suspended && !(1..=4).contains(&q.classification), q.name.clone())),
            })
            .collect();
        crate::priority::selected_process_count(&rows, |pid| critical && find(pid).is_some_and(|q| crate::endtask::process_critical(q.pid, q.create_time)))
    }

    /// Set priority (30488-30493, `WdcListView::SetProcessPriority` 0x14016bd4c) on the first
    /// selected row: nothing when its Base priority class is already the one asked for; the
    /// process is opened before the confirmation (an open error shows at once), which is
    /// 0x76C8's while the process is in Efficiency mode, the command's otherwise.
    fn details_priority(&mut self, c: u32) {
        let pids = self.details().map(|l| l.selected_pids()).unwrap_or_default();
        let Some(&pid) = pids.first() else { return };
        // a row the snapshot doesn't have: `GetProcessPriority` fails with E_FAIL (nothing shown)
        let Some((ct, current)) = self.data.as_ref().and_then(|d| d.snap.processes.iter().find(|q| q.pid == pid)).map(|q| (q.create_time, tm_model::views::priority_class(q))) else { return };
        let p = match crate::priority::open(pid, ct, current, c, &self.eco) {
            Ok(Some(p)) => p,
            Ok(None) => return,
            Err(hr) => return self.priority_error(hr),
        };
        let count = self.details_selected_count(&pids, true);
        let cmd = if p.eco { crate::priority::CONFIRM_ECO_OFF } else { c };
        let Some((title, text, primary)) = crate::endtask::confirm_text(cmd, count.normal + count.suspended, count.critical, &crate::priority::confirm_name(&count)) else { return };
        if self.show_dialog_done(Dialog::Confirmation, &title, Some(&text), Some(&primary), tm_res::s("DialogPage_ConfirmationDialog/CloseButtonText"), |ok| post(Ev::PriorityDone(ok))) {
            self.pending_priority = Some(p);
        }
    }

    /// The Set priority confirmation closed: on Change priority, Efficiency mode off for a
    /// throttled process (then a refresh, as `eco_toggle` does), `SetPriorityClass`, and the
    /// Realtime warning (`MessageBoxW`, MB_ICONWARNING) when the class reads High afterwards.
    /// The Base priority column shows the new class at the next refresh, as in the original.
    fn details_priority_run(&mut self, ok: bool) {
        let Some(p) = self.pending_priority.take() else { return };
        if !ok {
            return;
        }
        let (pid, class, eco) = (p.pid, p.class, p.eco);
        match crate::priority::apply(p, &mut self.eco) {
            Ok(fell_back) => {
                log!("priority {class:#x} for {pid} (efficiency mode off first: {eco})");
                if eco {
                    self.pump.refresh_now();
                }
                if fell_back {
                    let (text, caption) = crate::priority::realtime_fallback_text();
                    unsafe {
                        MessageBoxW(Some(self.hwnd), &HSTRING::from(text), &HSTRING::from(caption), MB_ICONWARNING);
                    }
                }
            }
            Err(hr) => {
                // the mode went off and `SetPriorityClass` failed after it
                if eco && !self.eco.is_throttled(pid) {
                    self.pump.refresh_now();
                }
                self.priority_error(hr);
            }
        }
    }

    /// `WdcListView::OnCommand` 0x1400cdaec: `TmShowErrorMessage(.., 37230, hr)` for an error
    /// other than E_FAIL.
    fn priority_error(&mut self, hr: i32) {
        log!("set priority failed: {hr:#x}");
        if hr != crate::endtask::E_FAIL {
            self.on_end_task_event(1, hr);
        }
    }

    /// Set affinity (30410: 0x7762 on the first selected row; the menu greys it for more than
    /// one, `crate::affinity`): nothing without a row; a row the snapshot lacks is `InfoFind`'s
    /// error; an open or `GetCurrentAffinity` error shows unless it is E_FAIL; otherwise the
    /// ProcessorAffinityDialog with the process's group and mask (`LoadProcessAffinityInfo`,
    /// `InitAffinityDiag`, `DialogView::ShowDialog`).
    fn details_affinity(&mut self) {
        if self.affinity_dialog.is_some() {
            return;
        }
        let pids = self.details().map(|l| l.selected_pids()).unwrap_or_default();
        let Some(&pid) = pids.first() else { return };
        let Some((ct, name)) = self.data.as_ref().and_then(|d| d.snap.processes.iter().find(|q| q.pid == pid)).map(|q| (q.create_time, q.name.clone())) else {
            return self.affinity_error(INFO_FIND_MISSING);
        };
        let model = match crate::affinity::open(pid, ct, &name) {
            Ok(Some(m)) => m,
            Ok(None) => return,
            Err(hr) => return self.affinity_error(hr),
        };
        let r = (|| -> Result<()> {
            use tm_xaml::Windows::UI::Xaml::Controls::{ComboBox, ContentDialog, SelectionChangedEventHandler, TextBlock};
            let dlg: ContentDialog = XamlReader::Load(&HSTRING::from(tm_res::localize(tm_res::xaml::AFFINITY_DIALOG)))?.cast()?;
            let fe = dlg.cast::<FrameworkElement>()?;
            let text: TextBlock = find(&fe, "DialogPage_ProcAffinityDialogDescription")?;
            text.SetText(&HSTRING::from(model.description()))?;
            let panel: Panel = find(&fe, "AffinityPanel")?;
            // `ShowGroup`: the group dropdown only with more than one processor group
            let combo: ComboBox = find(&fe, "processGroupDropdown")?;
            if model.show_group {
                let items = combo.Items()?;
                for g in &model.groups {
                    items.Append(&windows::Foundation::PropertyValue::CreateString(&HSTRING::from(g.1.as_str()))?)?;
                }
                combo.SetSelectedIndex(model.shown as i32)?;
                combo.cast::<UIElement>()?.SetVisibility(Visibility::Visible)?;
                combo.SelectionChanged(&SelectionChangedEventHandler::new(|_, _| {
                    post(Ev::AffinityGroup);
                    Ok(())
                }))?;
            }
            dlg.cast::<UIElement>()?.SetXamlRoot(&self.root.XamlRoot()?)?;
            fe.SetRequestedTheme(element_theme(self.mode))?;
            let scroll: ScrollViewer = dlg.Content()?.cast()?;
            let restore = (self.affinity_scroll > 0.0).then_some(self.affinity_scroll);
            self.affinity_dialog = Some(AffinityDialog { model, dlg: dlg.clone(), panel, boxes: Vec::new(), combo, scroll, restore });
            self.affinity_fill()?;
            self.watch_dialog(&dlg)?;
            let op = dlg.ShowAsync()?;
            op.SetCompleted(&windows_future::AsyncOperationCompletedHandler::new(|op: Ref<windows_future::IAsyncOperation<tm_xaml::Windows::UI::Xaml::Controls::ContentDialogResult>>, _| {
                let ok = op.as_ref().and_then(|o| o.GetResults().ok()) == Some(tm_xaml::Windows::UI::Xaml::Controls::ContentDialogResult::Primary);
                post(Ev::DialogClosed);
                post(Ev::AffinityDone(ok));
                Ok(())
            }))?;
            Ok(())
        })();
        if let Err(e) = r {
            log!("processor affinity dialog failed: {e:?}");
            self.affinity_dialog = None;
        }
    }

    /// Puts the model's check boxes in the dialog, then sets OK (`IsPrimaryButtonEnabled`). The
    /// original sets a new `ProcessorList` after every click, so its list makes new boxes and
    /// the focus leaves them (observed: to OK, or to Cancel while OK is off); the clone parses
    /// a new panel of boxes in one `XamlReader::Load` and puts it in the old one's place.
    fn affinity_fill(&mut self) -> Result<()> {
        use tm_xaml::Windows::UI::Xaml::Controls::CheckBox;
        let Some(a) = self.affinity_dialog.as_mut() else { return Ok(()) };
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;");
        let mut src = String::from(r#"<StackPanel xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation">"#);
        for (name, on) in a.model.boxes() {
            // observed: 12 px below the description and between the boxes; the text is a
            // TextBlock of its own (in the UIA control view, as the original's)
            src.push_str(&format!(r#"<CheckBox IsChecked="{}" Margin="0,12,0,0"><TextBlock Text="{}" /></CheckBox>"#, if on { "True" } else { "False" }, esc(&name)));
        }
        src.push_str("</StackPanel>");
        let list: Panel = XamlReader::Load(&HSTRING::from(src))?.cast()?;
        let children = list.Children()?;
        a.boxes.clear();
        for i in 0..children.Size()? {
            let cb: CheckBox = children.GetAt(i)?.cast()?;
            let index = i as usize;
            cb.Click(&RoutedEventHandler::new(move |_, _| {
                post(Ev::AffinityClick(index));
                Ok(())
            }))?;
            a.boxes.push(cb);
        }
        a.panel.Children()?.SetAt(2, &list.cast::<UIElement>()?)?;
        a.dlg.SetIsPrimaryButtonEnabled(a.model.ok)?;
        Ok(())
    }

    /// `DialogPage_AffinityCheckboxClicked`: the box's new state into the model, then the boxes
    /// and OK again.
    fn affinity_click(&mut self, index: usize) {
        let Some(a) = self.affinity_dialog.as_mut() else { return };
        let Some(checked) = a.boxes.get(index).map(|b| b.IsChecked().ok().and_then(|v| v.Value().ok()).unwrap_or(false)) else { return };
        a.model.click(index, checked);
        if let Err(e) = self.affinity_fill() {
            log!("processor affinity boxes failed: {e:?}");
        }
    }

    /// `DialogPage_ProcessorGroupSelected`: `SelectedGroupIndex`, then `UpdateProcessorList`.
    fn affinity_group(&mut self) {
        let Some(a) = self.affinity_dialog.as_mut() else { return };
        let Ok(i) = a.combo.SelectedIndex() else { return };
        if i < 0 {
            return;
        }
        a.model.select_group(i as usize);
        if let Err(e) = self.affinity_fill() {
            log!("processor affinity boxes failed: {e:?}");
        }
    }

    /// The dialog closed. On OK, `ExecuteCommand(0x7765)`: each selected Details row in list
    /// order gets the selection (`WdcProcessMonitor::SetAffinity`), and the first error stops
    /// it and shows unless it is E_FAIL. The Details list shows no affinity, so nothing refreshes.
    fn affinity_done(&mut self, ok: bool) {
        let Some(a) = self.affinity_dialog.take() else { return };
        self.affinity_scroll = a.scroll.VerticalOffset().unwrap_or(0.0);
        if !ok {
            return;
        }
        let mask = a.model.selection;
        for pid in self.details().map(|l| l.selected_pids()).unwrap_or_default() {
            let Some(ct) = self.data.as_ref().and_then(|d| d.snap.processes.iter().find(|q| q.pid == pid)).map(|q| q.create_time) else {
                return self.affinity_error(INFO_FIND_MISSING);
            };
            match crate::affinity::apply(pid, ct, mask) {
                Ok(()) => log!("affinity {mask:#x} for {pid}"),
                Err(hr) => return self.affinity_error(hr),
            }
        }
    }

    /// `WdcListView::OnCommand`: `TmShowErrorMessage(.., 37231, hr)` for an error other than
    /// E_FAIL.
    fn affinity_error(&mut self, hr: i32) {
        log!("set affinity failed: {hr:#x}");
        if hr != crate::endtask::E_FAIL {
            self.on_end_task_event(1, hr);
        }
    }

    /// Select columns (menu 30414): the original's `SelectColumnsDialog` ContentDialog, one
    /// check box per Details column (Name can't be turned off). The list window sits over the
    /// XAML content, so it hides while the dialog is open.
    fn select_columns_dialog(&mut self) {
        if self.columns_dialog.is_some() {
            return;
        }
        let Some((mask, cols)) = self.cur_list().map(|l| (l.shown_mask(), l.kind().columns())) else { return };
        let r = (|| -> Result<()> {
            use tm_xaml::Windows::UI::Xaml::Controls::{CheckBox, ContentDialog};
            let dlg: ContentDialog = XamlReader::Load(&HSTRING::from(tm_res::localize(tm_res::xaml::SELECT_COLUMNS)))?.cast()?;
            dlg.cast::<UIElement>()?.SetXamlRoot(&self.root.XamlRoot()?)?;
            dlg.cast::<FrameworkElement>()?.SetRequestedTheme(element_theme(self.mode))?;
            let list: Panel = find(&dlg.cast::<FrameworkElement>()?, "ColumnList")?;
            let mut boxes = Vec::new();
            // observed: Name (always shown) isn't listed; the boxes are 44 px apart
            for d in cols.iter().filter(|d| d.bit != 0) {
                // Parsed rather than constructed, so the box gets the app's (WinUI) style.
                let esc = tm_res::mui(d.header).replace('&', "&amp;").replace('<', "&lt;").replace('"', "&quot;");
                let src = format!(
                    r#"<CheckBox xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" Content="{esc}" IsChecked="{}" Margin="0,6,0,6" />"#,
                    if mask & (1u64 << d.bit) != 0 { "True" } else { "False" },
                );
                let cb: CheckBox = XamlReader::Load(&HSTRING::from(src))?.cast()?;
                list.Children()?.Append(&cb.cast::<UIElement>()?)?;
                boxes.push((d.bit, cb));
            }
            self.watch_dialog(&dlg)?;
            let op = dlg.ShowAsync()?;
            op.SetCompleted(&windows_future::AsyncOperationCompletedHandler::new(|op: Ref<windows_future::IAsyncOperation<tm_xaml::Windows::UI::Xaml::Controls::ContentDialogResult>>, _| {
                let ok = op.as_ref().and_then(|o| o.GetResults().ok()) == Some(tm_xaml::Windows::UI::Xaml::Controls::ContentDialogResult::Primary);
                post(Ev::DialogClosed);
                post(Ev::ColumnsDialogDone(ok));
                Ok(())
            }))?;
            self.columns_dialog = Some((dlg, boxes));
            Ok(())
        })();
        if let Err(e) = r {
            log!("select columns dialog failed: {e:?}");
        }
    }

    /// Persists column changes and shows the menus a grid event asked for.
    fn grid_outcome(&mut self, p: PageId, o: Outcome) {
        if o.columns_changed {
            if let Some((tab, cols)) = self.grid_mut(p).map(|g| (g.tab_kind().settings_id(), g.columns().to_vec())) {
                self.settings.set_list_columns(tab, &cols);
                self.save_settings();
            }
        }
        if o.selection_changed {
            self.update_commands();
        }
        if o.header_menu {
            let Some(g) = self.grid_mut(p) else { return };
            let (defs, cols, pct) = (g.defs().to_vec(), g.columns().to_vec(), g.resource_pct());
            let c = menus::column_menu(self.hwnd, &defs, &cols, pct);
            if c >= menus::cmd::RESOURCE_FIRST {
                self.command(p, c);
            } else if c > 0 && self.grid_mut(p).is_some_and(|g| g.toggle_column(c as usize - 1)) {
                self.grid_outcome(p, Outcome { columns_changed: true, ..Default::default() });
            }
        }
        if o.row_menu {
            self.row_menu(p);
            // a menu that didn't open leaves no anchor for the next one
            menus::set_anchor(None);
        }
        if o.reset_usage {
            self.reset_usage();
        }
    }

    /// A row's `_tagTM_ITEMTYPE` (see `menus`).
    fn item_type(&self, kind: tm_model::views::RowKind, pid: Option<u32>, hwnd: Option<usize>) -> u32 {
        menus::item_type(self.data.as_ref().map(|d| &*d.snap), kind, pid, hwnd)
    }

    /// The row context menu (`TmCommandBar::LoadPopupMenu`): 30208 for process and group rows,
    /// 30209 for window rows, 30210 for service rows.
    fn row_menu(&mut self, p: PageId) {
        let Some(sel) = self.grid_mut(p).and_then(|g| g.selection_info()) else { return };
        if sel.kind == tm_model::views::RowKind::User {
            self.user_menu(p, &sel);
            return;
        }
        if sel.kind == tm_model::views::RowKind::Startup {
            self.startup_menu();
            return;
        }
        if sel.kind == tm_model::views::RowKind::AppHistory {
            self.app_history_menu();
            return;
        }
        let t = self.item_type(sel.kind, sel.pid.or(sel.members.first().copied()), sel.hwnd);
        // `_FixPopupMenu` 0x1400e3eac for 0x76C9 on a process item (0x650): greyed for a
        // process of the deny list, otherwise checked while it is in the throttled set
        let eco_pid = sel.pid.filter(|_| sel.kind == tm_model::views::RowKind::Process);
        let ctx = menus::RowContext {
            item_type: t,
            pid: sel.pid,
            expandable: sel.expandable,
            expanded: sel.expanded,
            efficiency_on: eco_pid.is_some_and(|pid| self.eco.is_throttled(pid)),
            efficiency_denied: eco_pid.is_some_and(|pid| self.eco_denied(pid)),
            resource_pct: self.grid_mut(p).map(|g| g.resource_pct()).unwrap_or_default(),
            users_page: p == PageId::Users,
            has_window: sel.pid.is_some_and(|pid| self.data.as_ref().is_some_and(|d| tm_model::views::task_manager_windows(&d.snap.windows).contains_key(&pid))),
            priority: None,
            priority_greyed: false,
            multi_process: false,
        };
        let id = match sel.kind {
            tm_model::views::RowKind::Window => 30209,
            tm_model::views::RowKind::Service => 30210,
            _ => 30208,
        };
        let Some(menu) = tm_res::menu(id) else { return };
        let m = menus::build(&menu, &|c| menus::processes_row_state(c, &ctx), &|c| menus::processes_submenu_shown(c, &ctx), &[menus::cmd::EXPAND, menus::cmd::COLLAPSE, menus::cmd::SWITCH_TO]);
        let c = menus::track(self.hwnd, m);
        if c != 0 {
            self.command(p, c);
        }
    }

    /// Menu 30211 for a user row.
    fn user_menu(&mut self, p: PageId, sel: &crate::grid::Selection) {
        let snap = self.data.as_ref().map(|d| d.snap.clone());
        let session = sel.session.and_then(|id| snap.as_ref()?.sessions.iter().find(|s| s.id == id).cloned());
        let ctx = menus::UserContext {
            expandable: sel.expandable,
            expanded: sel.expanded,
            own: session.as_ref().is_some_and(|s| s.current),
            admin: snap.as_ref().is_some_and(|s| s.is_admin),
            disconnected: session.as_ref().is_some_and(|s| s.state == tm_data::sessions::STATE_DISCONNECTED),
            can_switch: fast_user_switching(),
        };
        let Some(menu) = tm_res::menu(30211) else { return };
        let m = menus::build(&menu, &|c| menus::user_row_state(c, &ctx), &|_| true, &[menus::cmd::EXPAND, menus::cmd::COLLAPSE]);
        let c = menus::track(self.hwnd, m);
        if c != 0 {
            self.command(p, c);
        }
    }

    /// The selected startup item and whether Task Manager runs as an administrator.
    fn startup_selection(&mut self) -> Option<(tm_data::startup::Item, bool)> {
        let key = self.grid_mut(PageId::StartupApps)?.selection_info()?.startup?;
        let snap = self.data.as_ref()?.snap.clone();
        let it = snap.startup.as_ref()?.items.iter().find(|i| i.key == key)?.clone();
        Some((it, snap.is_admin))
    }

    /// Menu 30213 for a startup item (`TmCommandBar::_ItemTypeSpecificMenuItemShowCB`).
    fn startup_menu(&mut self) {
        let Some((it, admin)) = self.startup_selection() else { return };
        let ctx = menus::StartupContext { item_type: it.item_type, state: startup_state(&it, admin) };
        let Some(menu) = tm_res::menu(30213) else { return };
        let m = menus::build(&menu, &|c| menus::startup_row_state(c, &ctx), &|_| true, &[menus::cmd::EXPAND, menus::cmd::COLLAPSE]);
        let c = menus::track(self.hwnd, m);
        if c != 0 {
            self.startup_command(c);
        }
    }

    /// `WdcStartupMonitor::AtmOnProcessCommand` 0x1401b4440 on the selected item.
    fn startup_command(&mut self, c: u32) {
        use menus::cmd;
        let Some((it, _)) = self.startup_selection() else { return };
        // Open file location, Search online and Properties parse the item's raw command line
        // again (`TmGetDetailsFromCrudeCmdLine`)
        let parsed = tm_data::startup::parse_command_line(&it.raw);
        match c {
            cmd::ENABLE_STARTUP | cmd::DISABLE_STARTUP => {
                let enable = c == cmd::ENABLE_STARTUP;
                // EnableItem/DisableItem do nothing when the item already has that state
                if it.enabled != enable {
                    let ok = if it.packaged() {
                        tm_data::startup::set_packaged_enabled(it.key, &it.package_full_name, &it.task_id, enable)
                    } else {
                        match tm_data::startup::set_approval(it.key, &it.value_name, enable) {
                            Ok(()) => true,
                            Err(e) => {
                                log!("startup item {:?}: {e:?}", it.value_name);
                                false
                            }
                        }
                    };
                    log!("startup item {:?} {}: {}", it.name, if enable { "enabled" } else { "disabled" }, if ok { "ok" } else { "failed" });
                    self.pump.refresh_now();
                }
            }
            cmd::OPEN_FILE_LOCATION => {
                if let Some(p) = parsed.filter(|p| !p.app.is_empty()) {
                    open_file_location(&p.app);
                }
            }
            cmd::SEARCH_ONLINE => {
                // the application's file name and the item's name
                let file = parsed.map(|p| p.app.rsplit('\\').next().unwrap_or("").to_string()).unwrap_or_default();
                search_online(&file, &it.name);
            }
            cmd::PROPERTIES => {
                if let Some(p) = parsed.filter(|p| !p.app.is_empty()) {
                    unsafe {
                        let _ = windows::Win32::UI::Shell::SHObjectProperties(Some(self.hwnd), windows::Win32::UI::Shell::SHOP_FILEPATH, &HSTRING::from(p.app.as_str()), None);
                    }
                }
            }
            _ => self.command(PageId::StartupApps, c),
        }
    }

    /// The selected App history entry.
    fn app_history_selection(&mut self) -> Option<tm_data::apphistory::Entry> {
        let key = self.grid_mut(PageId::AppHistory)?.selection_info()?.app?;
        self.data.as_ref()?.snap.app_history.as_ref()?.entries.iter().find(|e| e.key == key).cloned()
    }

    /// Menu 30214 for an App history row.
    fn app_history_menu(&mut self) {
        let Some(e) = self.app_history_selection() else { return };
        let Some(menu) = tm_res::menu(30214) else { return };
        let m = menus::build(&menu, &|c| menus::app_history_row_state(c, e.item_type), &|_| true, &[menus::cmd::SWITCH_TO]);
        let c = menus::track(self.hwnd, m);
        if c != 0 {
            self.app_history_command(c);
        }
    }

    /// `WdcAppHistoryMonitor::AtmOnProcessCommand` 0x14019b940 on the selected entry.
    fn app_history_command(&mut self, c: u32) {
        use menus::cmd;
        let Some(e) = self.app_history_selection() else { return };
        // the mapping's primary string; System's is the kernel's image
        let path = if e.primary.eq_ignore_ascii_case("System") { expand_env(r"%windir%\system32\ntoskrnl.exe") } else { e.primary.clone() };
        match c {
            // a package with one app launches its app (`LaunchImmersiveApplication`); the
            // others do nothing
            cmd::SWITCH_TO if e.item_type & 0x40000 != 0 => {
                if let Some(aumid) = e.apps.first() {
                    launch_app(aumid);
                }
            }
            cmd::SEARCH_ONLINE => {
                let file = path.rsplit('\\').next().unwrap_or(&path).to_string();
                let name = if e.name_id != 0 { tm_res::mui(e.name_id).to_string() } else { e.name.clone() };
                search_online(&file, &name);
            }
            cmd::PROPERTIES => unsafe {
                let _ = windows::Win32::UI::Shell::SHObjectProperties(Some(self.hwnd), windows::Win32::UI::Shell::SHOP_FILEPATH, &HSTRING::from(path.as_str()), None);
            },
            _ => {}
        }
    }

    /// "Delete usage history" (`_ResetUsageData`): no confirmation; the begin time becomes now
    /// and is kept in the settings.
    fn reset_usage(&mut self) {
        let t = tm_data::apphistory::reset();
        self.settings.set_u64(keys::APP_HISTORY_LAST_RESET, t);
        self.save_settings();
        self.pump.refresh_now();
    }

    /// The Startup apps page's "Last BIOS time" line (`_SetBIOSPostTime`), shown once a POST
    /// time is known.
    fn update_bios_time(&mut self) {
        let Some(root) = self.pages.get(&PageId::StartupApps).map(|p| p.root.clone()) else { return };
        let secs = self.data.as_ref().and_then(|d| d.snap.startup.as_ref().and_then(|s| s.bios_seconds));
        let _ = (|| -> Result<()> {
            let holder: UIElement = find(&root, "BIOSPostTimeHolder")?;
            match secs {
                Some(v) => {
                    find::<tm_xaml::Windows::UI::Xaml::Controls::TextBlock>(&root, "BIOSPostTimeLabel")?.SetText(&HSTRING::from(tm_res::mui(37604)))?;
                    find::<tm_xaml::Windows::UI::Xaml::Controls::TextBlock>(&root, "BIOSPostTimeText")?.SetText(&HSTRING::from(tm_res::fmt(tm_res::mui(37605), &[&format!("{v:.1}")])))?;
                    holder.SetVisibility(Visibility::Visible)?;
                }
                None => holder.SetVisibility(Visibility::Collapsed)?,
            }
            Ok(())
        })();
    }

    /// A Users command on the selected row (`WdcUserMonitor::AtmOnProcessCommand`: the user
    /// commands act on user rows only; Open file location and Search online on process rows).
    fn user_command(&mut self, c: u32) {
        use menus::cmd;
        let sel = self.grid_mut(PageId::Users).and_then(|g| g.selection_info());
        match c {
            cmd::MANAGE_USER_ACCOUNTS => manage_user_accounts(),
            cmd::DISCONNECT | cmd::SIGN_OFF | cmd::SEND_MESSAGE | cmd::SWITCH_USER | cmd::CONNECT => {
                let Some(id) = sel.as_ref().filter(|s| s.kind == tm_model::views::RowKind::User).and_then(|s| s.session) else { return };
                match c {
                    cmd::DISCONNECT | cmd::SIGN_OFF => self.confirm_user_command(c, id),
                    cmd::SWITCH_USER => unsafe {
                        // SwitchUser: connect the session to the console
                        let _ = windows::Win32::System::RemoteDesktop::WTSConnectSessionW(id, u32::MAX, windows::core::w!(""), true);
                    },
                    cmd::SEND_MESSAGE => crate::sendmsg::show(self.hwnd, id),
                    _ => log!("Connect to session {id} is not implemented (needs the user's password)"),
                }
            }
            _ => self.command(PageId::Users, c),
        }
    }

    /// The confirmation the original shows before disconnecting or signing out a user
    /// (`DialogView::ShowDialog`: DialogPage_DisconnectDialog, DialogPage_LogoffDialog).
    fn confirm_user_command(&mut self, c: u32, session: u32) {
        let disconnect = c == menus::cmd::DISCONNECT;
        let (kind, title, text, primary, close) = if disconnect {
            (Dialog::Disconnect, "DialogPage_DisconnectDialogTitle/Text", None, "DialogPage_DisconnectDialog/PrimaryButtonText", "DialogPage_DisconnectDialog/CloseButtonText")
        } else {
            (Dialog::Logoff, "DialogPage_LogoffDialogTitle/Text", Some("DialogPage_LogoffDialogText/Text"), "DialogPage_LogoffDialog/PrimaryButtonText", "DialogPage_LogoffDialog/CloseButtonText")
        };
        self.show_dialog(kind, tm_res::s(title), text.map(tm_res::s), Some(tm_res::s(primary)), tm_res::s(close), move || post(Ev::UserConfirmed(c, session)));
    }

    /// Keeps `dlg` as the open dialog: its card cuts a hole in the page's list window from
    /// Opened (and each size change) until its ShowAsync completes.
    fn watch_dialog(&mut self, dlg: &tm_xaml::Windows::UI::Xaml::Controls::ContentDialog) -> Result<()> {
        self.open_dialog = Some(dlg.clone());
        self.open_dialog_sized = false;
        dlg.Opened(&TypedEventHandler::new(|_, _| {
            post(Ev::DialogLayout);
            Ok(())
        }))?;
        // the dialogs' ShowAsync completions post DialogClosed
        Ok(())
    }

    /// A WinUI ContentDialog over the window (`DialogView::ShowDialog`): the title, an optional
    /// description, an optional primary button and the close button; `on_primary` runs on the
    /// UI thread when the primary button closes it.
    fn show_dialog(&mut self, kind: Dialog, title: &str, text: Option<&str>, primary: Option<&str>, close: &str, on_primary: impl Fn() + Send + 'static) {
        let _ = self.show_dialog_done(kind, title, text, primary, close, move |ok| {
            if ok {
                on_primary();
            }
        });
    }

    /// `show_dialog` with `on_done` told whether the primary button closed it; false when the
    /// dialog couldn't open (another one is open, for one).
    ///
    /// The shape is the original's DialogsPage (`re\xbf\14-DialogPage.txt`, observed with UI
    /// Automation on ConfirmationDialog): the dialog named after its kind, the title a TextBlock
    /// `DialogPage_<kind>Title` and the description a TextBlock `DialogPage_<kind>Description`
    /// inside an unnamed ScrollViewer, the primary button in the accent style.
    fn show_dialog_done(&mut self, kind: Dialog, title: &str, text: Option<&str>, primary: Option<&str>, close: &str, on_done: impl Fn(bool) + Send + 'static) -> bool {
        let r = (|| -> Result<()> {
            let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\r', "&#13;").replace('\n', "&#10;");
            let name = kind.name();
            let body = text
                .map(|t| format!(r#"<ScrollViewer VerticalScrollBarVisibility="Auto"><StackPanel><TextBlock x:Name="DialogPage_{name}Description" Text="{}" TextWrapping="Wrap" /></StackPanel></ScrollViewer>"#, esc(t)))
                .unwrap_or_default();
            let primary = primary.map(|p| format!(r#" PrimaryButtonText="{}" DefaultButton="Primary""#, esc(p))).unwrap_or_default();
            // ErrorMessageDialog: the stock error icon left of the title (observed: an unnamed
            // 32 x 32 Image, the title's text 15 px right of it and 7 px below its top; the
            // dialog then has no UIA name)
            let title_xaml = if matches!(kind, Dialog::ErrorMessage) {
                format!(
                    r#"<StackPanel x:Name="DialogPage_{name}TitlePanel" Orientation="Horizontal"><Image Width="32" Height="32" Margin="0,0,12,0" VerticalAlignment="Top" /><TextBlock x:Name="DialogPage_{name}Title" Text="{}" TextWrapping="Wrap" VerticalAlignment="Top" /></StackPanel>"#,
                    esc(title)
                )
            } else {
                format!(r#"<TextBlock x:Name="DialogPage_{name}Title" Text="{}" TextWrapping="Wrap" />"#, esc(title))
            };
            let src = format!(
                r#"<ContentDialog xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml" x:Name="{name}"{primary} CloseButtonText="{}"><ContentDialog.Title>{title_xaml}</ContentDialog.Title>{body}</ContentDialog>"#,
                esc(close)
            );
            let dlg: tm_xaml::Windows::UI::Xaml::Controls::ContentDialog = XamlReader::Load(&HSTRING::from(src))?.cast()?;
            dlg.cast::<UIElement>()?.SetXamlRoot(&self.root.XamlRoot()?)?;
            dlg.cast::<FrameworkElement>()?.SetRequestedTheme(element_theme(self.mode))?;
            if matches!(kind, Dialog::ErrorMessage) {
                let panel: tm_xaml::Windows::UI::Xaml::Controls::Panel = find(&dlg.cast::<FrameworkElement>()?, "DialogPage_ErrorMessageDialogTitlePanel")?;
                let image: tm_xaml::Windows::UI::Xaml::Controls::Image = panel.Children()?.GetAt(0)?.cast()?;
                match error_icon_source((32.0 * window::scale_for(self.hwnd)).round() as i32) {
                    Ok(src) => image.SetSource(&src)?,
                    Err(e) => log!("error icon failed: {e:?}"),
                }
            }
            self.watch_dialog(&dlg)?;
            let op = dlg.ShowAsync()?;
            op.SetCompleted(&windows_future::AsyncOperationCompletedHandler::new(move |op: Ref<windows_future::IAsyncOperation<tm_xaml::Windows::UI::Xaml::Controls::ContentDialogResult>>, _| {
                post(Ev::DialogClosed);
                on_done(op.as_ref().and_then(|o| o.GetResults().ok()) == Some(tm_xaml::Windows::UI::Xaml::Controls::ContentDialogResult::Primary));
                Ok(())
            }))?;
            Ok(())
        })();
        if let Err(e) = &r {
            log!("dialog failed: {e:?}");
        }
        r.is_ok()
    }

    /// The process Efficiency mode acts on in page `p`: (PID, create time, the name in the
    /// confirmation). Processes and Users: the selected process row (`InfoFind`: WAI+0xF0,
    /// +0x508 and the row's name, WAI+0x70); Details: `GetSelectedItem`, the first selected
    /// row, with its image name (`GetSelectedProcessCount`'s name).
    fn eco_target(&mut self, p: PageId) -> Option<(u32, i64, String)> {
        let snap = self.data.as_ref()?.snap.clone();
        let (pid, name) = if p == PageId::Details {
            let pid = *self.details()?.selected_pids().first()?;
            (pid, None)
        } else {
            let sel = self.grid_mut(p)?.selection_info()?;
            if sel.kind != tm_model::views::RowKind::Process {
                return None;
            }
            (sel.pid?, Some(sel.name))
        };
        let q = snap.processes.iter().find(|q| q.pid == pid)?;
        Some((pid, q.create_time, name.unwrap_or_else(|| q.name.clone())))
    }

    /// Whether the deny list has the process (`IsProcessInDenyList` with its image name,
    /// command line and package).
    fn eco_denied(&self, pid: u32) -> bool {
        self.data.as_ref().and_then(|d| d.snap.processes.iter().find(|q| q.pid == pid)).is_some_and(|q| self.eco.is_denied(&q.name, &q.info.command_line, &q.info.package_full_name))
    }

    /// Efficiency mode (30409, which `c_oldMenuIdToRejuvenatedMenuId` turns into 0x7760 in
    /// `AtmOnProcessCommand` 0x140188ef0 and `WdcListView::OnCommand` 0x1400cdaec): a throttled
    /// process, or any with "Ask me before applying Efficiency mode" off, is toggled at once;
    /// otherwise the confirmation asks first and its OK sends 0x7763, the toggle.
    fn efficiency_mode(&mut self, p: PageId) {
        let Some((pid, ct, name)) = self.eco_target(p) else { return };
        if self.eco.is_throttled(pid) || !self.settings.get_bool(keys::SHOW_ECO_MODE_DIALOG).unwrap_or(true) {
            self.eco_toggle(pid, ct);
        } else {
            self.eco_confirm(p, &name);
        }
    }

    /// `ToggleEcoMode`, then a refresh (the original marks the row's Status cell dirty), or
    /// `TmShowErrorMessage(.., 37246, hr)` on failure.
    fn eco_toggle(&mut self, pid: u32, create_time: i64) {
        match self.eco.toggle(pid, create_time) {
            Ok(on) => {
                log!("efficiency mode {} for {pid}", if on { "on" } else { "off" });
                self.pump.refresh_now();
            }
            Err(hr) => self.on_end_task_event(1, hr),
        }
    }

    /// `EcoModeDialog::InitEcoModeDiag` + `ShowDialog`: the title is 37400 with the name
    /// (`StringCchPrintfW`, 1024 characters), the box shows `eco_hide`.
    fn eco_confirm(&mut self, p: PageId, name: &str) {
        if self.eco_dialog.is_some() {
            return;
        }
        let r = (|| -> Result<()> {
            use tm_xaml::Windows::UI::Xaml::Controls::{CheckBox, ContentDialog, TextBlock};
            let dlg: ContentDialog = XamlReader::Load(&HSTRING::from(tm_res::localize(tm_res::xaml::ECO_MODE_DIALOG)))?.cast()?;
            let fe = dlg.cast::<FrameworkElement>()?;
            let title: String = tm_res::mui(37400).replacen("%s", name, 1).chars().take(1023).collect();
            find::<TextBlock>(&fe, "DialogPage_EcoModeDialogTitle")?.SetText(&HSTRING::from(title))?;
            let cb: CheckBox = find(&fe, "DialogPage_DontAskMeAgainCheckBox")?;
            cb.SetIsChecked(&windows::Foundation::PropertyValue::CreateBoolean(self.eco_hide)?.cast::<windows::Foundation::IReference<bool>>()?)?;
            dlg.cast::<UIElement>()?.SetXamlRoot(&self.root.XamlRoot()?)?;
            fe.SetRequestedTheme(element_theme(self.mode))?;
            self.watch_dialog(&dlg)?;
            let op = dlg.ShowAsync()?;
            op.SetCompleted(&windows_future::AsyncOperationCompletedHandler::new(|op: Ref<windows_future::IAsyncOperation<tm_xaml::Windows::UI::Xaml::Controls::ContentDialogResult>>, _| {
                let ok = op.as_ref().and_then(|o| o.GetResults().ok()) == Some(tm_xaml::Windows::UI::Xaml::Controls::ContentDialogResult::Primary);
                post(Ev::DialogClosed);
                post(Ev::EcoModeDialogDone(ok));
                Ok(())
            }))?;
            self.eco_dialog = Some((p, cb));
            Ok(())
        })();
        if let Err(e) = r {
            log!("efficiency mode dialog failed: {e:?}");
        }
    }

    /// End task on the selected row of page `p` (`WdcApplicationsMonitor::_HandleEndTask`
    /// 0x14018eba4, `taskmgr-exe.md` 6.3): a window row closes the window; a process row asks
    /// first when the process is critical, then ends it, or each member of a group root (each
    /// with its frame processes, `_EndProcessAndFrames`; the clone has none); a service row
    /// stops the service.
    fn end_task(&mut self, p: PageId) {
        use menus::item;
        let Some(sel) = self.grid_mut(p).and_then(|g| g.selection_info()) else { return };
        let root = sel.pid.or(sel.members.first().copied());
        let t = self.item_type(sel.kind, root, sel.hwnd);
        if t & item::WINDOW != 0 {
            if let Some(h) = sel.hwnd {
                crate::endtask::queue_kill_window(crate::endtask::KillWindow { hwnd: h, no_report: false, refresh: true }, crate::endtask::window_sink(self.hwnd));
            }
            return;
        }
        if t & item::PROCESS != 0 {
            let pids: Vec<u32> = if sel.kind == tm_model::views::RowKind::Group { sel.members.clone() } else { sel.pid.into_iter().collect() };
            // the critical byte (WAI+0x4BC) of the row's item; for a group root, its root
            // process's (inferred)
            let critical = self.data.as_ref().is_some_and(|d| root.and_then(|pid| d.snap.processes.iter().find(|q| q.pid == pid)).is_some_and(|q| tm_model::views::is_critical_process(&d.snap, q)));
            if critical {
                let Some((title, text, primary)) = crate::endtask::confirm_text(menus::cmd::END_PROCESS, 1, true, &sel.name) else { return };
                self.pending_end_task = pids;
                self.show_dialog(Dialog::Confirmation, &title, Some(&text), Some(&primary), tm_res::s("DialogPage_ConfirmationDialog/CloseButtonText"), || post(Ev::EndTaskConfirmed));
                return;
            }
            self.end_processes(&pids, false);
            return;
        }
        if t & item::SERVICE != 0 {
            if let Some(name) = sel.service {
                crate::endtask::queue_kill_service(name, crate::endtask::window_sink(self.hwnd));
            }
        }
    }

    /// Restart (`_HandleRestartExplorer` 0x14018f174): the row's process ended with exit code 0,
    /// without a confirmation.
    fn restart_task(&mut self, p: PageId) {
        let Some(sel) = self.grid_mut(p).and_then(|g| g.selection_info()) else { return };
        let root = sel.pid.or(sel.members.first().copied());
        if self.item_type(sel.kind, root, sel.hwnd) & menus::item::PROCESS != 0 {
            if let Some(pid) = root {
                self.end_processes(&[pid], true);
            }
        }
    }

    /// `QueueKillProcess` 0x1401afa18 for each PID: the app's windows and services go with it
    /// unless the app is immersive or a broker (item flags 0x100000, 0x200000).
    fn end_processes(&self, pids: &[u32], restart: bool) {
        let Some(d) = self.data.as_ref() else { return };
        let snap = &d.snap;
        let windows = tm_model::views::task_manager_windows(&snap.windows);
        let sink = crate::endtask::window_sink(self.hwnd);
        for &pid in pids {
            let Some(q) = snap.processes.iter().find(|q| q.pid == pid) else { continue };
            let immersive = matches!(q.info.ui_context, Some(1) | Some(2));
            let (wins, svcs) = if immersive {
                (Vec::new(), Vec::new())
            } else {
                (
                    windows.get(&pid).map(|v| v.iter().map(|(h, _)| crate::endtask::KillWindow { hwnd: *h, no_report: false, refresh: false }).collect()).unwrap_or_default(),
                    snap.services.iter().filter(|s| s.pid == pid).map(|s| s.name.clone()).collect(),
                )
            };
            log!("end task {pid} (restart {restart}): {} windows, {} services", wins.len(), svcs.len());
            crate::endtask::queue_kill_process(crate::endtask::KillProcess { pid, create_time: q.create_time, windows: wins, services: svcs, restart }, sink.clone());
        }
    }

    /// Details End process (30400) and End process tree (30401) on the selected rows
    /// (`WdcListView::OnProcessCommand` 0x14016a6c0, `EndProcessTree` 0x1401680d0): always
    /// confirmed first. `GetSelectedProcessCount` gives the count (one or several), the critical
    /// state of the first selected process that is critical (`WdcGetProcessCritical`) and the
    /// name: that process's, else the only row's.
    fn details_end(&mut self, tree: bool) {
        let pids = self.details().map(|l| l.selected_pids()).unwrap_or_default();
        let Some(d) = self.data.as_ref() else { return };
        let found: Vec<&tm_data::snapshot::Process> = pids.iter().filter_map(|&pid| d.snap.processes.iter().find(|q| q.pid == pid)).collect();
        let critical = found.iter().find(|q| crate::endtask::process_critical(q.pid, q.create_time));
        let name = critical.map(|q| q.name.clone()).or_else(|| (found.len() == 1).then(|| found[0].name.clone())).unwrap_or_default();
        let c = if tree { menus::cmd::END_PROCESS_TREE } else { menus::cmd::END_PROCESS };
        let Some((title, text, primary)) = crate::endtask::confirm_text(c, found.len().min(2), critical.is_some(), &name) else { return };
        self.pending_details_end = (pids, tree);
        self.show_dialog(Dialog::Confirmation, &title, Some(&text), Some(&primary), tm_res::s("DialogPage_ConfirmationDialog/CloseButtonText"), || post(Ev::DetailsEndConfirmed));
    }

    /// The confirmed Details End process or End process tree: each selected row in list order
    /// until the first error, on the UI thread as in the original; Task Manager's own row closes
    /// the window (WM_CLOSE). The error dialog shows for any error but E_FAIL, access denied
    /// included.
    fn details_end_run(&mut self) {
        let (pids, tree) = std::mem::take(&mut self.pending_details_end);
        let Some(d) = self.data.as_ref() else { return };
        let snap = d.snap.clone();
        let hwnd = self.hwnd;
        let me = std::process::id();
        let mut kill = |pid: u32| -> i32 {
            if pid == me {
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
                return 0;
            }
            crate::endtask::end_process_now(pid, snap.processes.iter().find(|q| q.pid == pid).map(|q| q.create_time))
        };
        let procs = if tree { crate::endtask::process_list() } else { Vec::new() };
        let mut hr = 0;
        for pid in pids {
            hr = if tree && !crate::endtask::is_fake_pid(pid) {
                match procs.iter().find(|p| p.0 == pid) {
                    Some(&(_, _, ct)) => crate::endtask::kill_tree(pid, ct, &procs, &mut kill),
                    None => 0,
                }
            } else {
                kill(pid)
            };
            if hr < 0 {
                break;
            }
        }
        log!("details end process (tree {tree}): {hr:#x}");
        // `TriggerUIRefreshWorkaroundForLegacyTabs` after each kill
        self.pump.refresh_now();
        if hr < 0 && hr != crate::endtask::E_FAIL {
            self.on_end_task_event(1, hr);
        }
    }

    /// The process Debug and Create memory dump file act on: Processes and Users, the selected
    /// process row (`InfoFind`; without one nothing happens); Details, the selected row
    /// (`GetSelectedItem`). (PID, create time, image name, packaged: an immersive process or
    /// broker, WAI+0x4C8 & 0x300000 on Processes, WPI+0x760 on Details.)
    fn dump_target(&mut self, p: PageId) -> Option<(u32, i64, String, bool)> {
        let snap = self.data.as_ref()?.snap.clone();
        let pid = if p == PageId::Details {
            *self.details()?.selected_pids().first()?
        } else {
            let sel = self.grid_mut(p)?.selection_info()?;
            if sel.kind != tm_model::views::RowKind::Process {
                return None;
            }
            sel.pid?
        };
        let q = snap.processes.iter().find(|q| q.pid == pid)?;
        let packaged = self.item_type(tm_model::views::RowKind::Process, Some(pid), None) & (menus::item::IMMERSIVE | menus::item::BROKER) != 0;
        Some((pid, q.create_time, q.name.clone(), packaged))
    }

    /// An error of Debug or Create memory dump file: `TmShowErrorMessage` (37229, 37232 on
    /// Details, which skips E_FAIL; 37318 on Processes and Users).
    fn dump_error(&mut self, p: PageId, hr: i32) {
        if hr < 0 && !(p == PageId::Details && hr == crate::endtask::E_FAIL) {
            self.on_end_task_event(1, hr);
        }
    }

    /// Debug (30452, shown only with a debugger registered under AeDebug): `AttachDebugger`
    /// 0x140178fa0 (`dump::attach_debugger`).
    fn debug_process(&mut self, p: PageId) {
        let Some((pid, ct, _, _)) = self.dump_target(p) else { return };
        let hr = crate::dump::attach_debugger(pid, ct);
        log!("debug {pid}: {hr:#x}");
        self.dump_error(p, hr);
    }

    /// Create memory dump file (48064; 30453 the same): `CreateMiniDump` 0x14017a2a4
    /// (`dump::Job::process`).
    fn create_dump(&mut self, p: PageId) {
        if self.dump_job.is_some() {
            log!("a memory dump is still in progress");
            return;
        }
        let Some((pid, ct, name, packaged)) = self.dump_target(p) else { return };
        match crate::dump::Job::process(pid, ct, packaged, &name, crate::dump::window_post(self.hwnd)) {
            Ok((job, ui)) => {
                log!("dump of {pid} to {}", job.path);
                self.dump_job = Some(job);
                self.dump_ui(ui);
            }
            Err(hr) => self.dump_error(p, hr),
        }
    }

    /// The live kernel dumps (30512 full, 30513 kernel stacks): `StartLiveKernelDumpCollection`
    /// 0x1401537c8 (`dump::Job::live`); a failure shows `TmShowErrorMessage(.., 37319, hr)` on
    /// both pages.
    fn live_dump(&mut self, kernel_stacks: bool) {
        if self.dump_job.is_some() {
            log!("a memory dump is still in progress");
            return;
        }
        match crate::dump::Job::live(kernel_stacks, crate::dump::window_post(self.hwnd)) {
            Ok((job, ui)) => {
                log!("live kernel dump to {}", job.path);
                self.dump_job = Some(job);
                self.dump_ui(ui);
            }
            Err(hr) => {
                if hr < 0 {
                    self.on_end_task_event(1, hr);
                }
            }
        }
    }

    /// Change memory dump settings (30514): `TMNavigateToXamlPageAndSwitchTab` 0x14013aa40, the
    /// Settings page with "LiveKernelDumpSettings" (`XamlHost::NavigateTo(8, ..)`).
    fn dump_settings(&mut self) {
        let _ = select_nav_item(&self.root, &self.nav, PageId::Settings);
        post(Ev::FocusDumpSettings);
    }

    /// `BasePage::BasePage_Loaded` 0x140268168 with the target "LiveKernelDumpSettings" (set by
    /// `SettingsPage::OnNavigatedTo` 0x14026c810): `StartBringIntoView` on the element with that
    /// tag, the dump options' header, then keyboard focus to its first focusable element, the
    /// expander's toggle. Observed: the header scrolled up just far enough to show at the bottom
    /// of the page, the options stay expanded below it, the toggle has the focus rectangle.
    fn focus_dump_settings(&mut self) {
        let Some(pg) = self.pages.get(&PageId::Settings) else { return };
        let Ok(exp) = find::<FrameworkElement>(&pg.root, "LiveKernelDumpOptions") else { return };
        let _ = pg.root.UpdateLayout();
        let header = exp.cast::<tm_xaml::Windows::UI::Xaml::DependencyObject>().ok().and_then(|d| find_descendant(&d, "ExpanderHeader")).and_then(|h| h.cast::<tm_xaml::Windows::UI::Xaml::Controls::Control>().ok());
        match header {
            Some(h) => {
                if let Ok(u) = h.cast::<UIElement>() {
                    let _ = u.StartBringIntoView();
                }
                let _ = h.Focus(FocusState::Keyboard);
            }
            None => log!("dump settings: no expander header"),
        }
    }

    /// A dump thread's result (`dump::WM_APP_DUMP`).
    fn on_dump_thread(&mut self, id: u32, result: i32) {
        log!("dump thread {id}: {:#010x}", result as u32);
        let ui = match self.dump_job.as_mut() {
            Some(j) if j.id == id => j.thread_done(result),
            _ => return,
        };
        self.dump_ui(ui);
    }

    /// Carries out a dump job's steps; a dialog that can't open counts as closed.
    fn dump_ui(&mut self, ui: Vec<crate::dump::Ui>) {
        use crate::dump::Ui;
        for u in ui {
            match u {
                Ui::Show(status, message) => {
                    let Some(kind) = self.dump_job.as_ref().map(|j| j.kind) else { continue };
                    if let Err(e) = self.show_dump_dialog(kind, status, &message) {
                        log!("dump dialog failed: {e:?}");
                        self.dump_dialog = None;
                        let more = self.dump_job.as_mut().map(|j| j.closed(0)).unwrap_or_default();
                        self.dump_ui(more);
                    }
                }
                Ui::Update(status, message) => {
                    if let (Some(d), Some(j)) = (&self.dump_dialog, &self.dump_job) {
                        let _ = d.apply(&crate::dump::look(j.kind, status, &message));
                    }
                }
                Ui::Hide => {
                    if let Some(d) = &self.dump_dialog {
                        let _ = d.dlg.Hide();
                    }
                }
                Ui::OpenLocation(path) => open_file_location(&path),
            }
        }
        if self.dump_job.as_ref().is_some_and(|j| j.ended()) {
            self.dump_job = None;
        }
    }

    /// `DialogView::ShowDialog` for the LiveKernelDumpDialog (tm-res LiveKernelDumpDialog.xaml):
    /// its texts from `dump::look`; Opened and the result go back to the job.
    fn show_dump_dialog(&mut self, kind: crate::dump::Kind, status: crate::dump::Status, message: &str) -> Result<()> {
        use tm_xaml::Windows::UI::Xaml::Controls::{ContentDialog, ContentDialogResult, TextBlock};
        let id = self.dump_job.as_ref().map(|j| j.id).unwrap_or(0);
        let fe: FrameworkElement = XamlReader::Load(&HSTRING::from(tm_res::localize(tm_res::xaml::LIVE_KERNEL_DUMP_DIALOG)))?.cast()?;
        let dlg: ContentDialog = fe.cast()?;
        let d = DumpDialog {
            dlg: dlg.clone(),
            title: find::<TextBlock>(&fe, "DialogPage_LKD_Dialog_Title")?,
            description: find::<TextBlock>(&fe, "DialogPage_LKD_Dialog_Description")?,
            copy: find::<UIElement>(&fe, "DialogPage_LKD_CopyPathButton")?,
            progress: find::<Panel>(&fe, "DumpPanel")?.Children()?.GetAt(1)?,
        };
        d.apply(&crate::dump::look(kind, status, message))?;
        d.copy.cast::<ButtonBase>()?.Click(&RoutedEventHandler::new(|_, _| {
            post(Ev::DumpCopyPath);
            Ok(())
        }))?;
        dlg.cast::<UIElement>()?.SetXamlRoot(&self.root.XamlRoot()?)?;
        fe.SetRequestedTheme(element_theme(self.mode))?;
        self.watch_dialog(&dlg)?;
        dlg.Opened(&TypedEventHandler::new(move |_, _| {
            post(Ev::DumpDialogOpened(id));
            Ok(())
        }))?;
        let op = dlg.ShowAsync()?;
        op.SetCompleted(&windows_future::AsyncOperationCompletedHandler::new(move |op: Ref<windows_future::IAsyncOperation<ContentDialogResult>>, _| {
            post(Ev::DialogClosed);
            let r = op.as_ref().and_then(|o| o.GetResults().ok()).map(|r| r.0).unwrap_or(0);
            post(Ev::DumpDialogClosed(id, r));
            Ok(())
        }))?;
        self.dump_dialog = Some(d);
        Ok(())
    }

    /// A kill worker's result (`crate::endtask::WM_APP_ENDTASK`).
    fn on_end_task_event(&mut self, kind: usize, hr: i32) {
        if kind == 0 {
            self.pump.refresh_now();
            return;
        }
        // `TmShowErrorMessage`: the XAML ErrorDialog (DialogPage_ErrorMessageDialog)
        let admin = tm_data::collector::is_elevated();
        if let Some((title, text)) = crate::endtask::error_text(hr, admin, tm_data::collector::admin_menu_items_shown()) {
            self.show_dialog(Dialog::ErrorMessage, &title, Some(&text), None, tm_res::s("DialogPage_ErrorMessageDialog/CloseButtonText"), || {});
        }
    }

    /// Runs a menu command on the selected row of page `p`.
    fn command(&mut self, p: PageId, c: u32) {
        use menus::cmd;
        if p == PageId::Users && matches!(c, cmd::DISCONNECT | cmd::SIGN_OFF | cmd::SEND_MESSAGE | cmd::SWITCH_USER | cmd::CONNECT | cmd::MANAGE_USER_ACCOUNTS) {
            self.user_command(c);
            return;
        }
        let sel = self.grid_mut(p).and_then(|g| g.selection_info());
        let pid = sel.as_ref().and_then(|s| s.pid.or(s.members.first().copied()));
        let hwnd = sel.as_ref().and_then(|s| s.hwnd);
        let proc_ = pid.and_then(|pid| self.data.as_ref().and_then(|d| d.snap.processes.iter().find(|q| q.pid == pid)).cloned());
        let path = proc_.as_ref().map(|q| q.info.image_path.clone()).unwrap_or_default();
        match c {
            cmd::EXPAND | cmd::COLLAPSE => {
                if let Some(g) = self.grid_mut(p) {
                    g.toggle_selected();
                }
            }
            cmd::SWITCH_TO | cmd::BRING_TO_FRONT | cmd::MINIMIZE | cmd::MAXIMIZE => {
                let target = hwnd.map(|h| HWND(h as *mut _)).or_else(|| pid.and_then(main_window_of));
                if let Some(h) = target {
                    unsafe {
                        match c {
                            cmd::MINIMIZE => {
                                let _ = ShowWindowAsync(h, SW_MINIMIZE);
                            }
                            cmd::MAXIMIZE => {
                                let _ = ShowWindowAsync(h, SW_MAXIMIZE);
                            }
                            cmd::BRING_TO_FRONT => {
                                let _ = SetWindowPos(h, Some(HWND_TOP), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
                            }
                            _ => {
                                SwitchToThisWindow(h, true);
                                if self.settings.get_bool(keys::MINIMIZE_ON_USE).unwrap_or(true) {
                                    let _ = ShowWindow(self.hwnd, SW_MINIMIZE);
                                }
                            }
                        }
                    }
                }
            }
            cmd::GO_TO_DETAILS => {
                self.pending_details_pid = pid;
                let _ = select_nav_item(&self.root, &self.nav, PageId::Details);
                if self.current == Some(PageId::Details) {
                    if let (Some(pid), Some(l)) = (self.pending_details_pid.take(), self.details()) {
                        l.select_pid(pid);
                        l.focus();
                    }
                }
            }
            cmd::OPEN_FILE_LOCATION if !path.is_empty() => open_file_location(&path),
            cmd::PROPERTIES if !path.is_empty() => unsafe {
                let _ = windows::Win32::UI::Shell::SHObjectProperties(Some(self.hwnd), windows::Win32::UI::Shell::SHOP_FILEPATH, &HSTRING::from(path.as_str()), None);
            },
            cmd::SEARCH_ONLINE => {
                let (a, b) = proc_.map(|q| (q.name.clone(), q.info.description.clone())).unwrap_or_default();
                search_online(&a, &b);
            }
            cmd::PROVIDE_FEEDBACK => unsafe {
                let _ = windows::Win32::UI::Shell::ShellExecuteW(Some(self.hwnd), windows::core::w!("open"), windows::core::w!("feedback-hub:?tabid=2&origin=taskmanager"), None, None, SW_SHOWNORMAL);
            },
            cmd::RESOURCE_FIRST..=cmd::RESOURCE_LAST => {
                let which = ((c - cmd::RESOURCE_FIRST) / 2) as usize;
                let on = (c - cmd::RESOURCE_FIRST) % 2 == 0;
                let key = [keys::MEMORY_AS_PERCENTAGE, keys::DISK_AS_PERCENTAGE, keys::NETWORK_AS_PERCENTAGE][which];
                self.settings.set_bool(key, on);
                self.save_settings();
                // one setting for both lists
                for pg in [PageId::Processes, PageId::Users] {
                    if let Some(g) = self.grid_mut(pg) {
                        g.set_resource_pct(which, on);
                    }
                }
            }
            cmd::END_TASK => self.end_task(p),
            cmd::RESTART => self.restart_task(p),
            cmd::EFFICIENCY_MODE => self.efficiency_mode(p),
            cmd::DEBUG => self.debug_process(p),
            cmd::CREATE_MEMORY_DUMP | cmd::CREATE_DUMP_OLD => self.create_dump(p),
            cmd::FULL_LIVE_DUMP | cmd::KERNEL_STACKS_DUMP => self.live_dump(c == cmd::KERNEL_STACKS_DUMP),
            cmd::LIVE_DUMP_SETTINGS => self.dump_settings(),
            _ => log!("command {c} is not implemented yet (phase 6)"),
        }
    }

    fn run_as_admin(&mut self) {
        // The original relaunches itself elevated through the shell ("runas") and exits.
        let exe = std::env::current_exe().unwrap_or_default();
        let exe_h = HSTRING::from(exe.as_os_str());
        let args = HSTRING::from(format!("--relaunch-from {}", std::process::id()));
        let mut info = windows::Win32::UI::Shell::SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<windows::Win32::UI::Shell::SHELLEXECUTEINFOW>() as u32,
            hwnd: self.hwnd,
            lpVerb: windows::core::w!("runas"),
            lpFile: windows::core::PCWSTR(exe_h.as_ptr()),
            lpParameters: windows::core::PCWSTR(args.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        self.save_settings();
        let ok = unsafe { windows::Win32::UI::Shell::ShellExecuteExW(&mut info).is_ok() };
        log!("run as administrator: {}", if ok { "launched" } else { "cancelled or failed" });
        if ok {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

/// `WdcStartupMonitor::GetState` 0x1401b517c: 8 enabled, 9 disabled; without administrator
/// rights an item outside the user's own Run key, Startup folder and packaged tasks is 0xF
/// (enabled) or 0xE (disabled).
fn startup_state(it: &tm_data::startup::Item, admin: bool) -> u32 {
    let own = tm_data::startup::can_change(it.key, admin);
    match (it.enabled, own) {
        (true, true) => 8,
        (false, true) => 9,
        (true, false) => 0xF,
        (false, false) => 0xE,
    }
}

/// Run new task: the shell's Run dialog (RunFileDlg, shell32 ordinal 61) until phase 6 adds
/// the original's own "Create new task" dialog.
fn run_file_dialog(hwnd: HWND) {
    type RunFileDlg = unsafe extern "system" fn(HWND, HICON, *const u16, *const u16, *const u16, u32);
    unsafe {
        let Ok(m) = windows::Win32::System::LibraryLoader::LoadLibraryW(windows::core::w!("shell32.dll")) else { return };
        if let Some(f) = windows::Win32::System::LibraryLoader::GetProcAddress(m, windows::core::PCSTR(61 as *const u8)) {
            let f: RunFileDlg = std::mem::transmute(f);
            let title = HSTRING::from(tm_res::s("TaskManager_RunNewTaskButton/Label"));
            f(hwnd, HICON::default(), std::ptr::null(), title.as_ptr(), std::ptr::null(), 0);
        }
    }
}

/// The first visible unowned top-level window of a process.
fn main_window_of(pid: u32) -> Option<HWND> {
    struct S {
        pid: u32,
        found: Option<HWND>,
    }
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> windows_core::BOOL {
        let s = unsafe { &mut *(l.0 as *mut S) };
        let mut p = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut p)) };
        if p == s.pid && unsafe { IsWindowVisible(h) }.as_bool() && unsafe { GetWindow(h, GW_OWNER) }.is_err() {
            s.found = Some(h);
            return false.into();
        }
        true.into()
    }
    let mut s = S { pid, found: None };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut s as *mut S as isize));
    }
    s.found
}

/// Open file location: an Explorer window with the file selected.
/// Manage user accounts (`TmCommandBar::InvokeMenu` 0x7702): `IOpenControlPanel::Open(
/// "Microsoft.UserAccounts")` of `CLSID_OpenControlPanel`.
fn manage_user_accounts() {
    use windows::Win32::UI::Shell::{IOpenControlPanel, OpenControlPanel};
    unsafe {
        if let Ok(cp) = windows::Win32::System::Com::CoCreateInstance::<_, IOpenControlPanel>(&OpenControlPanel, None, windows::Win32::System::Com::CLSCTX_INPROC_SERVER) {
            let _ = cp.Open(windows::core::w!("Microsoft.UserAccounts"), windows::core::PCWSTR::null(), None);
        }
    }
}

/// `TmIsFastUserSwitchingEnabled` (inferred: the HideFastUserSwitching policy), not in a remote
/// session (`GetSystemMetrics(SM_REMOTESESSION)`).
fn fast_user_switching() -> bool {
    use windows::Win32::System::Registry::*;
    let mut v = 0u32;
    let mut n = 4u32;
    let hidden = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, windows::core::w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System"), windows::core::w!("HideFastUserSwitching"), RRF_RT_REG_DWORD, None, Some(&mut v as *mut u32 as *mut _), Some(&mut n)).is_ok() && v != 0
    };
    !hidden && unsafe { GetSystemMetrics(SM_REMOTESESSION) } == 0
}

fn expand_env(s: &str) -> String {
    let mut buf = [0u16; 520];
    let n = unsafe { windows::Win32::System::Environment::ExpandEnvironmentStringsW(&HSTRING::from(s), Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() {
        s.to_string()
    } else {
        String::from_utf16_lossy(&buf[..n - 1])
    }
}

/// `LaunchImmersiveApplication`: `IApplicationActivationManager::ActivateApplication` with the
/// app's AUMID, on a worker thread.
fn launch_app(aumid: &str) {
    let aumid = aumid.to_string();
    std::thread::spawn(move || unsafe {
        use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED};
        use windows::Win32::UI::Shell::{ApplicationActivationManager, IApplicationActivationManager, AO_NONE};
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if let Ok(m) = CoCreateInstance::<_, IApplicationActivationManager>(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER) {
            let _ = m.ActivateApplication(&HSTRING::from(aumid.as_str()), None, AO_NONE);
        }
    });
}

fn open_file_location(path: &str) {
    unsafe {
        let pidl = windows::Win32::UI::Shell::ILCreateFromPathW(&HSTRING::from(path));
        if !pidl.is_null() {
            let _ = windows::Win32::UI::Shell::SHOpenFolderAndSelectItems(pidl, None, 0);
            windows::Win32::UI::Shell::ILFree(Some(pidl));
        }
    }
}

/// Search online (`InvokeDefaultBrowserSearch`): the default browser's executable with
/// `"https://www.bing.com/search?q=<image> <description>"`, on a worker thread.
/// `GetSelectedServicesState`: 0 nothing selected, 1 all running, 2 all stopped, 3 both.
fn service_set_state(sel: &[(String, String, u32, u32)]) -> u32 {
    let running = sel.iter().filter(|s| tm_model::views::service_running(s.2)).count();
    match (sel.len(), running) {
        (0, _) => 0,
        (n, r) if r == n => 1,
        (_, 0) => 2,
        _ => 3,
    }
}

fn search_online(image: &str, description: &str) {
    let q = if image.is_empty() || description.is_empty() { format!("{image}{description}") } else { format!("{image} {description}") };
    std::thread::spawn(move || unsafe {
        use windows::Win32::UI::Shell::{AssocQueryStringW, ASSOCF_NONE, ASSOCSTR_EXECUTABLE};
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        if AssocQueryStringW(ASSOCF_NONE, ASSOCSTR_EXECUTABLE, windows::core::w!("http"), windows::core::w!("open"), Some(windows::core::PWSTR(buf.as_mut_ptr())), &mut len).is_err() {
            return;
        }
        let exe = String::from_utf16_lossy(&buf[..buf.iter().position(|&c| c == 0).unwrap_or(0)]);
        let params = format!("\"https://www.bing.com/search?q={q}\"");
        let _ = windows::Win32::UI::Shell::ShellExecuteW(None, None, &HSTRING::from(exe), &HSTRING::from(params), None, SW_SHOWNORMAL);
    });
}

fn with_shell<R>(f: impl FnOnce(&mut Shell) -> R) -> Option<R> {
    SHELL.with(|s| match s.try_borrow_mut() {
        Ok(mut g) => g.as_mut().map(f),
        Err(_) => None,
    })
}

/// Retries events the shell was too busy to take (see drain_events).
const EVENTS_RETRY_TIMER: usize = 0x7E57;
/// Redraws a grid whose header items are sliding.
const ANIMATION_TIMER: usize = 0x7E58;

fn drain_events() {
    loop {
        let ev = EVENTS.with(|q| q.borrow_mut().pop_front());
        let Some(ev) = ev else { break };
        // The shell is busy (an event raised from inside one of its own XAML calls, such as
        // TakeFocusRequested during PreTranslateMessage): keep the event and come back for it.
        if !SHELL.with(|c| c.try_borrow_mut().is_ok()) {
            EVENTS.with(|q| q.borrow_mut().push_front(ev));
            let h = MAIN_HWND.with(|c| c.get());
            unsafe {
                // a timer rather than a message, so a modal loop inside the shell doesn't spin
                SetTimer(Some(h), EVENTS_RETRY_TIMER, 10, None);
            }
            return;
        }
        if with_shell(|sh| sh.handle(ev)).is_none() {
            break;
        }
    }
    with_shell(|sh| sh.render());
}

thread_local! {
    /// Tab was pressed: keyboard navigation may move focus into the filter box.
    static FILTER_TAB: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn message_loop() -> i32 {
    unsafe {
        let mut msg = MSG::default();
        loop {
            let r = GetMessageW(&mut msg, None, 0, 0);
            if r.0 == 0 || r.0 == -1 {
                break;
            }
            // the modeless Send message dialog (keyboard navigation between its controls)
            let dlg = crate::sendmsg::current();
            if !dlg.0.is_null() && IsDialogMessageW(dlg, &msg).as_bool() {
                continue;
            }
            if msg.message == WM_KEYDOWN || msg.message == WM_SYSKEYDOWN {
                FILTER_TAB.with(|c| c.set(msg.wParam.0 == VK_TAB.0 as usize));
                if handle_accelerator(&msg) {
                    continue;
                }
            }
            // Keys for the lists' own windows skip XAML: its PreTranslateMessage takes Tab even
            // when another window has the focus and moves the focus within the island.
            let ours = (WM_KEYFIRST..=WM_KEYLAST).contains(&msg.message) && {
                let mut cls = [0u16; 32];
                let n = GetClassNameW(msg.hwnd, &mut cls);
                let c = &cls[..n.max(0) as usize];
                c == crate::duihost::DIRECT_UI_HWND.as_wide() || c == windows::core::w!("SysListView32").as_wide() || c == windows::core::w!("SysHeader32").as_wide()
            };
            let handled = !ours
                && with_shell(|sh| {
                    let mut h = windows_core::BOOL(0);
                    sh.native2.PreTranslateMessage(&msg, &mut h).is_ok() && h.as_bool()
                })
                .unwrap_or(false);
            if !handled {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

        }
        msg.wParam.0 as i32
    }
}

/// Ctrl+F focuses the filter box (`TaskManager_SearchBoxButtonHotKey`, Key F). The original's
/// accelerator table (Taskmgr.exe.mui RT_ACCELERATOR 26100) maps F5 to refresh now (0x98BC)
/// and Delete to End task (0x76F3); `FocusManager::MessageLoop` 0x1400fd3c8 translates it
/// before any window sees the key, except in the search box (`IsDeleteKeyInvokedInSearchBox`).
fn handle_accelerator(msg: &MSG) -> bool {
    let down = |vk: u16| unsafe { (GetKeyState(vk as i32) as u16 & 0x8000) != 0 };
    let ctrl = down(VK_CONTROL.0);
    let vk = msg.wParam.0 as u16;
    if vk == windows::Win32::UI::Input::KeyboardAndMouse::VK_DELETE.0 && msg.message == WM_KEYDOWN && !ctrl && !down(VK_MENU.0) && !down(VK_SHIFT.0) {
        if with_shell(|sh| sh.filter_focused).unwrap_or(true) {
            return false;
        }
        post(Ev::DeleteKey);
        return true;
    }
    if ctrl && !down(VK_MENU.0) && !down(VK_SHIFT.0) && vk == VK_F.0 {
        post(Ev::FocusFilter);
        return true;
    }
    if vk == VK_F5.0 && !ctrl {
        with_shell(|sh| sh.pump.refresh_now());
        return true;
    }
    // WdcMonitor::OnInput: Ctrl+C on the Performance page copies its report (a text box keeps
    // its own Ctrl+C).
    if ctrl && !down(VK_MENU.0) && vk == u16::from(b'C') && with_shell(|sh| sh.current == Some(PageId::Performance) && sh.perf_focused()).unwrap_or(false) {
        post(Ev::PerfCopy);
        return true;
    }
    false
}

/// `WdcMonitor::OnLaunchExe`: Resource Monitor through the shell, as the original starts it.
fn launch_resource_monitor() {
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_DOENVSUBST, SHELLEXECUTEINFOW};
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_DOENVSUBST,
        lpVerb: windows::core::w!("open"),
        lpFile: windows::core::w!("%systemroot%\\system32\\resmon.exe"),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    unsafe {
        if let Err(e) = ShellExecuteExW(&mut info) {
            log!("resmon: {e}");
        }
    }
}

/// `AtmBaseView::OnCopy`: the report as CF_UNICODETEXT, through a stream on an HGLOBAL as the
/// original writes it (the text without its terminating null).
fn set_clipboard_text(hwnd: HWND, text: &[u16]) -> Result<()> {
    use windows::Win32::System::Com::StructuredStorage::{CreateStreamOnHGlobal, GetHGlobalFromStream};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    unsafe {
        let stream = CreateStreamOnHGlobal(HGLOBAL::default(), false)?;
        stream.Write(text.as_ptr() as *const _, (text.len() * 2) as u32, None).ok()?;
        OpenClipboard(Some(hwnd))?;
        let _ = EmptyClipboard();
        let r = GetHGlobalFromStream(&stream).and_then(|h| SetClipboardData(13, Some(HANDLE(h.0))).map(|_| ()));
        let _ = CloseClipboard();
        r
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCALCSIZE => window::nc_calc_size(hwnd, wp, lp),
            WM_NCHITTEST => window::nc_hit_test(hwnd, wp, lp),
            WM_SIZE => {
                let w = (lp.0 & 0xffff) as i32;
                let h = ((lp.0 >> 16) & 0xffff) as i32;
                with_shell(|sh| sh.on_size(w, h));
                LRESULT(0)
            }
            WM_MEASUREITEM if wp.0 == 0 => {
                let mis = &mut *(lp.0 as *mut windows::Win32::UI::Controls::MEASUREITEMSTRUCT);
                if mis.CtlType == windows::Win32::UI::Controls::ODT_MENU && crate::immersive_menu::measure(mis) {
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_DRAWITEM if wp.0 == 0 => {
                let dis = &*(lp.0 as *const windows::Win32::UI::Controls::DRAWITEMSTRUCT);
                if dis.CtlType == windows::Win32::UI::Controls::ODT_MENU && crate::immersive_menu::draw(dis) {
                    return LRESULT(1);
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            // The summary view has no minimum size of its own (observed: the original's takes
            // 100 x 100).
            WM_GETMINMAXINFO if window::snapped() => DefWindowProcW(hwnd, msg, wp, lp),
            WM_GETMINMAXINFO => {
                let mmi = &mut *(lp.0 as *mut MINMAXINFO);
                let (w, h) = window::min_track_size(hwnd);
                mmi.ptMinTrackSize = POINT { x: w, y: h };
                LRESULT(0)
            }
            WM_VSCROLL | WM_HSCROLL if lp.0 != 0 => {
                let bar = HWND(lp.0 as *mut _);
                let code = (wp.0 & 0xffff) as u32;
                with_shell(|sh| {
                    for page in sh.pages.values_mut() {
                        let done = match &mut page.content {
                            Content::Grid(g) => g.on_scrollbar(bar, code),
                            Content::Perf(pp) => pp.on_scrollbar(bar, code),
                            _ => false,
                        };
                        if done {
                            break;
                        }
                    }
                });
                LRESULT(0)
            }
            WM_DPICHANGED => {
                let r = &*(lp.0 as *const RECT);
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                post(Ev::DpiChanged);
                LRESULT(0)
            }
            WM_SETFOCUS => {
                with_shell(|sh| {
                    let to_list = sh.list_had_focus;
                    match sh.current.and_then(|p| sh.pages.get(&p)).map(|pg| &pg.content) {
                        Some(Content::Grid(g)) if to_list => g.focus(),
                        Some(Content::Details(l)) if to_list => l.focus(),
                        Some(Content::Perf(pp)) if to_list => pp.focus(),
                        _ => {
                            let _ = SetFocus(Some(sh.island));
                        }
                    }
                });
                LRESULT(0)
            }
            crate::uia::WM_APP_GRID_FOCUS => {
                let on = wp.0 != 0;
                with_shell(|sh| {
                    let p = sh.grid_page_of(lp.0).unwrap_or(PageId::Processes);
                    if let Some(g) = sh.grid_mut(p) {
                        g.set_focused(on);
                    }
                    // Remember across deactivation; a focus move to XAML clears it.
                    if on {
                        sh.list_had_focus = true;
                    } else if GetForegroundWindow() == sh.hwnd {
                        sh.list_had_focus = false;
                    }
                });
                drain_events();
                LRESULT(0)
            }
            crate::listview::WM_APP_LIST_TAB => {
                let (back, in_header) = (wp.0 != 0, lp.0 != 0);
                with_shell(|sh| {
                    let Some(l) = sh.cur_list() else { return };
                    match (in_header, back) {
                        (true, false) => l.focus(),
                        (false, true) => l.focus_header(),
                        (true, true) => sh.leave_list(true),
                        (false, false) => sh.leave_list(false),
                    }
                });
                drain_events();
                LRESULT(0)
            }
            crate::listview::WM_APP_LIST_FOCUS => {
                let on = wp.0 != 0;
                with_shell(|sh| {
                    if on {
                        sh.list_had_focus = true;
                    } else if GetForegroundWindow() == sh.hwnd {
                        sh.list_had_focus = false;
                    }
                });
                LRESULT(0)
            }
            crate::uia::WM_APP_GRID_KEY => {
                let vk = wp.0 as u16;
                use windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB;
                if vk == VK_TAB.0 {
                    // Tab between the header and the rows, or out to the XAML content.
                    let back = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    with_shell(|sh| {
                        let p = sh.grid_page_of(lp.0).unwrap_or(PageId::Processes);
                        let leave = sh.grid_mut(p).and_then(|g| g.tab(back));
                        if let Some(b) = leave {
                            sh.leave_list(b);
                        }
                    });
                } else {
                    let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                    use windows::Win32::UI::Input::KeyboardAndMouse::*;
                    if [VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_HOME, VK_END, VK_PRIOR, VK_NEXT, VK_RETURN, VK_SPACE, VK_APPS].iter().any(|v| v.0 == vk) || (vk == VK_F10.0 && shift) {
                        let p = with_shell(|sh| sh.grid_page_of(lp.0)).flatten().unwrap_or(PageId::Processes);
                        post(Ev::Key(p, vk));
                    }
                }
                drain_events();
                LRESULT(0)
            }
            crate::uia::WM_APP_GRID_WHEEL => {
                let delta = ((wp.0 >> 16) & 0xffff) as u16 as i16;
                let horizontal = wp.0 & 0x8000 != 0;
                with_shell(|sh| {
                    let p = sh.cur_grid_page().unwrap_or(PageId::Processes);
                    if let Some(g) = sh.grid_mut(p) {
                        g.wheel(delta, horizontal);
                    }
                });
                LRESULT(0)
            }
            crate::perfuia::WM_APP_PERF_KEY => {
                // Keys in the Performance page's DirectUIHWND (WdcMonitor::OnInput).
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                post(Ev::PerfKey(wp.0 as u16, shift));
                drain_events();
                LRESULT(0)
            }
            crate::perfuia::WM_APP_PERF_FOCUS => {
                let on = wp.0 != 0;
                with_shell(|sh| {
                    if let Some(Page { content: Content::Perf(pp), .. }) = sh.pages.get_mut(&PageId::Performance) {
                        pp.set_window_focus(on);
                    }
                    if on {
                        sh.list_had_focus = true;
                    } else if GetForegroundWindow() == sh.hwnd {
                        sh.list_had_focus = false;
                    }
                });
                drain_events();
                LRESULT(0)
            }
            crate::perfuia::WM_APP_PERF_UIA => {
                with_shell(|sh| {
                    let hwnd = sh.hwnd;
                    if let Some(Page { content: Content::Perf(pp), .. }) = sh.pages.get_mut(&PageId::Performance) {
                        pp.access_wanted();
                        for a in crate::perfuia::take_actions() {
                            pp.uia_action(hwnd, a);
                        }
                    }
                });
                drain_events();
                LRESULT(0)
            }
            crate::uia::WM_APP_UIA => {
                with_shell(|sh| sh.uia_actions());
                drain_events();
                LRESULT(0)
            }
            WM_ACTIVATE => {
                // Posted, not handled here: WM_ACTIVATE can arrive re-entrantly while the shell
                // is borrowed (XAML pumping messages), and the state change would be lost.
                post(Ev::Activation);
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_NCMOUSEMOVE => {
                let hit = wp.0 as u32;
                let btn = matches!(hit, HTMINBUTTON | HTMAXBUTTON | HTCLOSE).then_some(hit);
                with_shell(|sh| {
                    if sh.caption.hover != btn {
                        sh.caption.hover = btn;
                        if btn.is_none() {
                            sh.caption.pressed = None;
                        }
                        sh.caption_visuals();
                    }
                });
                if btn.is_some() {
                    LRESULT(0)
                } else {
                    DefWindowProcW(hwnd, msg, wp, lp)
                }
            }
            WM_NCMOUSELEAVE => {
                with_shell(|sh| {
                    sh.caption.hover = None;
                    sh.caption.pressed = None;
                    sh.caption_visuals();
                });
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_NCLBUTTONDOWN | WM_NCLBUTTONDBLCLK if matches!(wp.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {
                with_shell(|sh| {
                    sh.caption.pressed = Some(wp.0 as u32);
                    sh.caption_visuals();
                });
                LRESULT(0)
            }
            WM_NCLBUTTONUP if matches!(wp.0 as u32, HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {
                let hit = wp.0 as u32;
                let pressed = with_shell(|sh| {
                    let p = sh.caption.pressed.take();
                    sh.caption_visuals();
                    p
                })
                .flatten();
                if pressed == Some(hit) {
                    let cmd = match hit {
                        HTMINBUTTON => SC_MINIMIZE,
                        HTMAXBUTTON if window::is_maximized(hwnd) => SC_RESTORE,
                        HTMAXBUTTON => SC_MAXIMIZE,
                        _ => SC_CLOSE,
                    };
                    let _ = PostMessageW(Some(hwnd), WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0));
                }
                LRESULT(0)
            }
            WM_NCRBUTTONUP if matches!(wp.0 as u32, HTCAPTION | HTMINBUTTON | HTMAXBUTTON | HTCLOSE) => {
                let (x, y) = ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32);
                window::show_system_menu(hwnd, x, y);
                LRESULT(0)
            }
            WM_SETTINGCHANGE => {
                let area = if lp.0 != 0 { windows::core::PCWSTR(lp.0 as *const u16).to_string().unwrap_or_default() } else { String::new() };
                if area == "ImmersiveColorSet" || wp.0 as u32 == SPI_SETHIGHCONTRAST.0 {
                    with_shell(|sh| sh.apply_theme());
                    with_shell(|sh| sh.render());
                }
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
                with_shell(|sh| sh.apply_theme());
                with_shell(|sh| sh.render());
                DefWindowProcW(hwnd, msg, wp, lp)
            }
            WM_APP_EVENTS => {
                drain_events();
                LRESULT(0)
            }
            crate::dump::WM_APP_DUMP => {
                with_shell(|sh| sh.on_dump_thread(wp.0 as u32, lp.0 as i32));
                drain_events();
                LRESULT(0)
            }
            crate::endtask::WM_APP_ENDTASK => {
                with_shell(|sh| sh.on_end_task_event(wp.0, lp.0 as i32));
                drain_events();
                LRESULT(0)
            }
            WM_TIMER if wp.0 == ANIMATION_TIMER => {
                let _ = KillTimer(Some(hwnd), ANIMATION_TIMER);
                drain_events();
                LRESULT(0)
            }
            WM_TIMER if wp.0 == EVENTS_RETRY_TIMER => {
                let _ = KillTimer(Some(hwnd), EVENTS_RETRY_TIMER);
                drain_events();
                LRESULT(0)
            }
            window::WM_APP_FILTER_GLASS => {
                if let Some(what) = window::FilterGlass::from_wparam(wp.0) {
                    with_shell(|sh| sh.filter_glass(what));
                }
                drain_events();
                LRESULT(0)
            }
            WM_APP_DATA => {
                with_shell(|sh| sh.on_data());
                drain_events();
                LRESULT(0)
            }
            WM_APP_ICONS => {
                with_shell(|sh| {
                    if sh.icons.pump(&sh.gfx) {
                        sh.invalidate_all();
                        let icons = &mut sh.icons;
                        for p in [PageId::Details, PageId::Services] {
                            if let Some(Page { content: Content::Details(l), .. }) = sh.pages.get_mut(&p) {
                                l.load_icons(icons);
                            }
                        }
                    }
                });
                drain_events();
                LRESULT(0)
            }
            WM_TM_ACTIVATE => {
                if IsIconic(hwnd).as_bool() {
                    let _ = ShowWindow(hwnd, SW_RESTORE);
                }
                let _ = SetForegroundWindow(hwnd);
                let page = if wp.0 == 7 { Some(PageId::Settings) } else { PageId::NAV.get(wp.0).copied() };
                if let Some(p) = page {
                    post(Ev::SelectNav(p));
                }
                LRESULT(WM_TM_ACTIVATE as isize)
            }
            WM_TIMER if wp.0 == 4 => {
                let _ = KillTimer(Some(hwnd), 4);
                with_shell(|sh| sh.select_columns_dialog());
                LRESULT(0)
            }
            WM_TIMER if wp.0 == 2 || wp.0 == 3 => {
                let _ = KillTimer(Some(hwnd), wp.0);
                let header = wp.0 == 3;
                with_shell(|sh| {
                    let mut out = Outcome::default();
                    let p = sh.cur_grid_page().unwrap_or(PageId::Processes);
                    if let Some(g) = sh.grid_mut(p) {
                        if header {
                            out.header_menu = true;
                        } else {
                            let _ = g.key(windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN.0);
                            let _ = g.key(windows::Win32::UI::Input::KeyboardAndMouse::VK_DOWN.0);
                            out.row_menu = true;
                        }
                    }
                    sh.render();
                    sh.grid_outcome(p, out);
                });
                LRESULT(0)
            }
            WM_TIMER if wp.0 == 1 => {
                let _ = KillTimer(Some(hwnd), 1);
                log!("exit-after reached");
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
                LRESULT(0)
            }
            WM_CLOSE => {
                with_shell(|sh| sh.save_settings());
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

#[allow(dead_code)]
fn unused(_: &XGrid) {}
