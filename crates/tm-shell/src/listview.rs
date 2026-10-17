//! The Details list: a SysListView32, as in the original (`WdcListView`, a DirectUI-hosted
//! common control; `taskmgr-exe.md` 14). Owner-data (virtual) rows, report view with the
//! original's extended styles (header drag-drop, full-row select, label tips, double buffer),
//! the list themed `DarkMode_Explorer`/`Explorer` and its header `DarkMode_ItemsView`/
//! `ItemsView`, sort arrows on the header, process icons in an image list.
//!
//! The list lives in the original's window chain (`duihost`; observed with hwnd-tree.ps1):
//! a layered `NativeHWNDHost` "TaskManagerMain" placed over the page's GridHost element (a
//! plain child window would draw into the main window's redirection bitmap, which the XAML
//! island covers), and a `DirectUIHWND` that serves the page's automation tree
//! (`uia::details_*`), paints the list's 1 px inset and is the list's parent. The original has
//! a `CtrlNotifySink` between the DirectUIHWND and the list; UI Automation asks a window's
//! direct parent for the provider that turns it into the DataGrid element, so here the list
//! sits right in the DirectUIHWND (with a sink, focus events came from a second, bare "Process
//! details list" element and Narrator read every row two or three times). Display strings sit
//! in a buffer shared with that window's procedure, so LVN_GETDISPINFO (sent while painting)
//! never needs the shell's state; other notifications are handed to the shell through
//! `notify`.

use crate::data::UiData;
use crate::gfx::IconCache;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use tm_model::columns::{DetailsColumnDef, DETAILS};
use tm_model::views::Row;
use tm_settings::TableSetting;
use tm_xaml::Windows::UI::Xaml::FrameworkElement;
use windows::core::{w, Interface, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Controls::*;
use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::*;

const SEL_FOC: LIST_VIEW_ITEM_STATE_FLAGS = LIST_VIEW_ITEM_STATE_FLAGS(LVIS_SELECTED.0 | LVIS_FOCUSED.0);

/// Posted to the main window when the list gains (WPARAM 1) or loses (0) the keyboard focus.
pub const WM_APP_LIST_FOCUS: u32 = WM_APP + 9;
/// Posted to the main window for Tab in the list (WPARAM 1: Shift+Tab; LPARAM 1: in the header).
pub const WM_APP_LIST_TAB: u32 = WM_APP + 10;

fn post_tab(from: HWND, header: bool) {
    unsafe {
        let back = windows::Win32::UI::Input::KeyboardAndMouse::GetKeyState(windows::Win32::UI::Input::KeyboardAndMouse::VK_SHIFT.0 as i32) < 0;
        let _ = PostMessageW(Some(GetAncestor(from, GA_ROOT)), WM_APP_LIST_TAB, WPARAM(back as usize), LPARAM(header as isize));
    }
}

/// The `TableSetting` layout variant this machine uses (NPU columns present).
pub const VARIANT: &str = "IsolationWithNpu";

#[derive(Clone, Copy, Debug)]
pub enum ListEvent {
    Selection,
    ColumnClick(u32),
    RowMenu,
    HeaderMenu,
    ColumnsChanged,
    Activate,
}

/// What the host window procedure reads.
struct Shared {
    /// Per visible row, the text of each shown column (in column-bit order of `shown`).
    texts: Vec<Vec<Vec<u16>>>,
    images: Vec<i32>,
    /// Programmatic selection changes don't raise Selection.
    updating: bool,
    notify: Box<dyn Fn(ListEvent)>,
}

pub struct DetailsList {
    host: HWND,
    dui: HWND,
    lv: HWND,
    header: HWND,
    xaml_host: FrameworkElement,
    shared: Rc<RefCell<Shared>>,
    /// Column bits shown, in ListView column (insertion) order = bit order.
    shown: Vec<u32>,
    widths: Vec<u32>,
    order: Vec<u32>,
    sort: u32,
    descending: bool,
    rows: Vec<RowRef>,
    filter: String,
    data: Option<std::sync::Arc<UiData>>,
    himl: HIMAGELIST,
    icon_index: HashMap<String, i32>,
    icon_px: u32,
    visible: bool,
    pending_select: Option<u32>,
}

#[derive(Clone, Debug)]
struct RowRef {
    pid: u32,
    path: String,
}

fn wstr(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

impl DetailsList {
    pub fn new(main: HWND, xaml_host: FrameworkElement, dark: bool, saved: Option<TableSetting>, notify: impl Fn(ListEvent) + 'static) -> windows::core::Result<Self> {
        unsafe {
            use crate::duihost;
            let hinst = windows::Win32::System::LibraryLoader::GetModuleHandleW(None)?;
            let shared = Rc::new(RefCell::new(Shared { texts: Vec::new(), images: Vec::new(), updating: false, notify: Box::new(notify) }));
            // observed: NativeHWNDHost 0x52000000 / WS_EX_LAYERED, DirectUIHWND 0x56000000; the
            // host's accessible name is "Task Manager"
            let host = duihost::create(duihost::NATIVE_HWND_HOST, WS_EX_LAYERED, WS_CHILD | WS_CLIPCHILDREN, w!("TaskManagerMain"), main, duihost::host_proc)?;
            let _ = SetLayeredWindowAttributes(host, COLORREF(0), 255, LWA_ALPHA);
            duihost::set_acc_name(host, tm_res::mui(32420));
            let dui = duihost::create(duihost::DIRECT_UI_HWND, WINDOW_EX_STYLE(0), WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_CLIPCHILDREN, PCWSTR::null(), host, dui_proc)?;
            SetWindowLongPtrW(dui, GWLP_USERDATA, Rc::as_ptr(&shared) as isize);
            // observed: style 0x5020004D, i.e. single selection and shared image lists (the
            // clone's list is owner-data on top)
            let style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE((LVS_REPORT | LVS_OWNERDATA | LVS_SHOWSELALWAYS | LVS_SINGLESEL | LVS_SHAREIMAGELISTS) as u32);
            let lv = CreateWindowExW(WINDOW_EX_STYLE(0), w!("SysListView32"), PCWSTR::null(), style, 0, 0, 0, 0, Some(dui), Some(HMENU(1 as _)), Some(hinst.into()), None)?;
            // UIFILE: list WdcListView, atom(cpuList) resstr(34225): the list's accessible name
            duihost::set_acc_name(lv, tm_res::mui(34225));
            crate::uia::details_attach(dui, lv);
            // WdcListView::Setup: LVS_EX_HEADERDRAGDROP | FULLROWSELECT | LABELTIP | DOUBLEBUFFER.
            let ex = (LVS_EX_HEADERDRAGDROP | LVS_EX_FULLROWSELECT | LVS_EX_LABELTIP | LVS_EX_DOUBLEBUFFER) as usize;
            SendMessageW(lv, LVM_SETEXTENDEDLISTVIEWSTYLE, Some(WPARAM(ex)), Some(LPARAM(ex as isize)));
            SendMessageW(lv, CCM_SETUNICODEFORMAT, Some(WPARAM(1)), None);
            let header = HWND(SendMessageW(lv, LVM_GETHEADER, None, None).0 as *mut _);
            let _ = SetWindowSubclass(header, Some(header_proc), 1, Rc::as_ptr(&shared) as usize);
            let _ = SetWindowSubclass(lv, Some(list_proc), 2, 0);

            let mask = saved.as_ref().map(|t| t.selected).unwrap_or(tm_model::views::DETAILS_DEFAULT_MASK) | 1;
            let shown: Vec<u32> = (0..DETAILS.len() as u32).filter(|b| mask & (1u64 << b) != 0).collect();
            let widths = saved.as_ref().filter(|t| t.widths.len() == DETAILS.len()).map(|t| t.widths.clone()).unwrap_or_else(|| DETAILS.iter().map(|d| d.lv_cx).collect());
            let order = saved.as_ref().filter(|t| t.order.len() == DETAILS.len()).map(|t| t.order.clone()).unwrap_or_else(|| (0..DETAILS.len() as u32).collect());
            let mut d = DetailsList {
                host,
                dui,
                lv,
                header,
                xaml_host,
                shared,
                shown,
                widths,
                order,
                sort: saved.as_ref().map(|t| t.sort).unwrap_or(0),
                descending: saved.as_ref().is_some_and(|t| t.descending),
                rows: Vec::new(),
                filter: String::new(),
                data: None,
                himl: HIMAGELIST::default(),
                icon_index: HashMap::new(),
                icon_px: 0,
                visible: false,
                pending_select: None,
            };
            d.set_theme(dark);
            d.make_columns();
            Ok(d)
        }
    }

    fn scale(&self) -> f32 {
        crate::window::scale_for(self.host)
    }

    fn make_columns(&mut self) {
        unsafe {
            while SendMessageW(self.lv, LVM_DELETECOLUMN, Some(WPARAM(0)), None).0 != 0 {}
            let s = self.scale();
            for (i, &b) in self.shown.iter().enumerate() {
                let def = &DETAILS[b as usize];
                let mut text = wstr(tm_res::mui(def.header));
                let w = self.widths[b as usize];
                let col = LVCOLUMNW {
                    mask: LVCF_FMT | LVCF_WIDTH | LVCF_TEXT | LVCF_SUBITEM,
                    fmt: if def.right { LVCFMT_RIGHT } else { LVCFMT_LEFT },
                    cx: if w == 0 { 100 } else { (w as f32 * s).round() as i32 },
                    pszText: PWSTR(text.as_mut_ptr()),
                    iSubItem: i as i32,
                    ..Default::default()
                };
                SendMessageW(self.lv, LVM_INSERTCOLUMNW, Some(WPARAM(i)), Some(LPARAM(&col as *const _ as isize)));
            }
            // ColumnOrder: display positions of the shown columns.
            let mut idx: Vec<usize> = (0..self.shown.len()).collect();
            idx.sort_by_key(|&i| (self.order[self.shown[i] as usize], i));
            let arr: Vec<i32> = idx.iter().map(|&i| i as i32).collect();
            SendMessageW(self.lv, LVM_SETCOLUMNORDERARRAY, Some(WPARAM(arr.len())), Some(LPARAM(arr.as_ptr() as isize)));
            // A zero width (Description's LVCOLUMN cx) fills the rest of the list.
            if let Some(i) = self.shown.iter().position(|&b| self.widths[b as usize] == 0) {
                SendMessageW(self.lv, LVM_SETCOLUMNWIDTH, Some(WPARAM(i)), Some(LPARAM(LVSCW_AUTOSIZE_USEHEADER as isize)));
            }
        }
        self.update_sort_arrow();
    }

    fn update_sort_arrow(&self) {
        unsafe {
            for (i, &b) in self.shown.iter().enumerate() {
                let mut hd = HDITEMW { mask: HDI_FORMAT, ..Default::default() };
                SendMessageW(self.header, HDM_GETITEMW, Some(WPARAM(i)), Some(LPARAM(&mut hd as *mut _ as isize)));
                let mut f = hd.fmt.0 & !(HDF_SORTUP.0 | HDF_SORTDOWN.0);
                if b == self.sort {
                    f |= if self.descending { HDF_SORTDOWN.0 } else { HDF_SORTUP.0 };
                }
                // observed (HDM_GETITEM on the original): the Name item (string 32003) also
                // carries HDF_CHECKBOX, set in WdcListView::ChangeColumns; without the header's
                // HDS_CHECKBOXES style it draws no box but moves the label 4 px right.
                if DETAILS[b as usize].header == 32003 {
                    f |= HDF_CHECKBOX.0;
                }
                hd.fmt = HEADER_CONTROL_FORMAT_FLAGS(f);
                SendMessageW(self.header, HDM_SETITEMW, Some(WPARAM(i)), Some(LPARAM(&hd as *const _ as isize)));
            }
        }
    }

    pub fn set_theme(&mut self, dark: bool) {
        unsafe {
            // GetColorPalette entries 1 (background) and 0x10 (text): the content card's colors
            // with the XAML UI (matched against the original's Details page in dark and light).
            let (bk, fg) = if crate::theme::high_contrast() {
                (GetSysColor(COLOR_WINDOW), GetSysColor(COLOR_WINDOWTEXT))
            } else if dark {
                (0x191919, 0xFFFFFF)
            } else {
                (0xFFFFFF, 0x000000)
            };
            SendMessageW(self.lv, LVM_SETBKCOLOR, None, Some(LPARAM(bk as isize)));
            SendMessageW(self.lv, LVM_SETTEXTBKCOLOR, None, Some(LPARAM(bk as isize)));
            SendMessageW(self.lv, LVM_SETTEXTCOLOR, None, Some(LPARAM(fg as isize)));
            let hc = crate::theme::high_contrast();
            if !hc {
                let list = if dark { w!("DarkMode_Explorer") } else { w!("Explorer") };
                // Without the dark-mode window property the dark header theme draws its labels
                // black (observed); the original's are white.
                crate::window::set_dark(self.lv, dark);
                crate::window::set_dark(self.header, dark);
                let _ = SetWindowTheme(self.lv, list, None);
                let _ = SetWindowTheme(self.header, if dark { w!("DarkMode_ItemsView") } else { w!("ItemsView") }, None);
                let tip = HWND(SendMessageW(self.lv, LVM_GETTOOLTIPS, None, None).0 as *mut _);
                if !tip.is_invalid() {
                    let _ = SetWindowTheme(tip, list, None);
                }
                let v: u32 = dark as u32;
                let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(self.lv, windows::Win32::Graphics::Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE, &v as *const _ as *const _, 4);
            }
            let _ = InvalidateRect(Some(self.lv), None, true);
            let _ = InvalidateRect(Some(self.header), None, true);
        }
    }

    pub fn set_visible(&mut self, v: bool) {
        self.visible = v;
        unsafe {
            if v {
                self.layout();
                let _ = ShowWindow(self.host, SW_SHOWNOACTIVATE);
            } else {
                let _ = ShowWindow(self.host, SW_HIDE);
            }
        }
    }

    /// Cuts `hole` (main-window client pixels) out of the list's window, or restores it. The
    /// original's list stays visible, undimmed, around a dialog drawn over it.
    pub fn set_hole(&self, hole: Option<RECT>) {
        unsafe {
            match hole {
                None => {
                    let _ = SetWindowRgn(self.host, None, true);
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(self.host, true);
                }
                Some(h) => {
                    let mut wr = RECT::default();
                    let _ = GetWindowRect(self.host, &mut wr);
                    let mut org = POINT { x: wr.left, y: wr.top };
                    let parent = GetParent(self.host).unwrap_or_default();
                    let _ = ScreenToClient(parent, &mut org);
                    let full = CreateRectRgn(0, 0, wr.right - wr.left, wr.bottom - wr.top);
                    let cut = CreateRectRgn(h.left - org.x, h.top - org.y, h.right - org.x, h.bottom - org.y);
                    CombineRgn(Some(full), Some(full), Some(cut), RGN_DIFF);
                    let _ = DeleteObject(cut.into());
                    // The window owns the region from here on. The dialog is modal, so the list
                    // takes no input meanwhile.
                    let _ = SetWindowRgn(self.host, Some(full), true);
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(self.host, false);
                }
            }
        }
    }

    /// Covers the GridHost element.
    pub fn layout(&self) {
        let Some(o) = self
            .xaml_host
            .cast::<tm_xaml::Windows::UI::Xaml::UIElement>()
            .ok()
            .and_then(|e| e.TransformToVisual(None).ok())
            .and_then(|t| t.TransformPoint(windows::Foundation::Point { X: 0.0, Y: 0.0 }).ok())
        else {
            return;
        };
        let w = self.xaml_host.ActualWidth().unwrap_or(0.0) as f32;
        let h = self.xaml_host.ActualHeight().unwrap_or(0.0) as f32;
        let s = self.scale();
        let (x, y) = ((o.X * s).round() as i32, (o.Y * s).round() as i32);
        let (cw, ch) = ((w * s).round() as i32, (h * s).round() as i32);
        unsafe {
            // observed: the host starts 1 px in from GridHost's left edge (x 58 of the frame),
            // and the list is inset 1 px at its top and bottom (UIFILE rect(0rp,1rp,0rp,1rp))
            let m = (s.round() as i32).max(1);
            let (x, cw) = (x + m, cw - m);
            let _ = SetWindowPos(self.host, Some(HWND_TOP), x, y, cw, ch, SWP_NOACTIVATE);
            let _ = SetWindowPos(self.dui, None, 0, 0, cw, ch, SWP_NOZORDER | SWP_NOACTIVATE);
            let _ = SetWindowPos(self.lv, None, 0, m, cw, ch - 2 * m, SWP_NOZORDER | SWP_NOACTIVATE);
            // A column whose width is still the LVCOLUMN default 0 (Description) fills the rest.
            if let Some(i) = self.shown.iter().position(|&b| self.widths[b as usize] == 0) {
                SendMessageW(self.lv, LVM_SETCOLUMNWIDTH, Some(WPARAM(i)), Some(LPARAM(LVSCW_AUTOSIZE_USEHEADER as isize)));
            }
        }
    }

    pub fn set_filter(&mut self, f: &str) -> bool {
        if self.filter != f {
            self.filter = f.to_string();
            self.rebuild_rows();
        }
        self.rows.is_empty() && !self.filter.trim().is_empty()
    }

    pub fn set_data(&mut self, data: std::sync::Arc<UiData>, icons: &mut IconCache) {
        self.data = Some(data);
        self.rebuild_rows();
        self.load_icons(icons);
        if let Some(pid) = self.pending_select.take() {
            self.select_pid(pid);
        }
    }

    /// Selects and shows a process (Go to details); applied with the next data when the list
    /// has none yet.
    pub fn select_pid(&mut self, pid: u32) {
        let Some(i) = self.rows.iter().position(|r| r.pid == pid) else {
            self.pending_select = Some(pid);
            return;
        };
        unsafe {
            self.shared.borrow_mut().updating = true;
            let clear = LVITEMW { stateMask: LVIS_SELECTED, state: LIST_VIEW_ITEM_STATE_FLAGS(0), ..Default::default() };
            SendMessageW(self.lv, LVM_SETITEMSTATE, Some(WPARAM(usize::MAX)), Some(LPARAM(&clear as *const _ as isize)));
            let set = LVITEMW { stateMask: SEL_FOC, state: SEL_FOC, ..Default::default() };
            SendMessageW(self.lv, LVM_SETITEMSTATE, Some(WPARAM(i)), Some(LPARAM(&set as *const _ as isize)));
            SendMessageW(self.lv, LVM_ENSUREVISIBLE, Some(WPARAM(i)), Some(LPARAM(0)));
            self.shared.borrow_mut().updating = false;
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.lv));
        }
        (self.shared.borrow().notify)(ListEvent::Selection);
    }

    /// The window that holds the list's keyboard focus.
    pub fn focus_window(&self) -> HWND {
        self.lv
    }

    /// Keyboard focus to the header (Tab from the command bar, Shift+Tab from the rows).
    pub fn focus_header(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.header));
        }
    }

    pub fn focus(&self) {
        unsafe {
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(self.lv));
        }
    }

    fn selected_indices(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut i: isize = -1;
        loop {
            let r = unsafe { SendMessageW(self.lv, LVM_GETNEXTITEM, Some(WPARAM(i as usize)), Some(LPARAM(LVNI_SELECTED as isize))) }.0;
            if r < 0 {
                break;
            }
            out.push(r as usize);
            i = r;
        }
        out
    }

    pub fn selected_pids(&self) -> Vec<u32> {
        self.selected_indices().into_iter().filter_map(|i| self.rows.get(i).map(|r| r.pid)).collect()
    }

    fn rebuild_rows(&mut self) {
        let Some(data) = self.data.clone() else { return };
        let sel: HashSet<u32> = self.selected_pids().into_iter().collect();
        let focus_pid = {
            let f = unsafe { SendMessageW(self.lv, LVM_GETNEXTITEM, Some(WPARAM(usize::MAX)), Some(LPARAM(LVNI_FOCUSED as isize))) }.0;
            (f >= 0).then(|| self.rows.get(f as usize).map(|r| r.pid)).flatten()
        };
        let needle = self.filter.trim().to_lowercase();
        let mut rows: Vec<&Row> = data.details.iter().filter(|r| needle.is_empty() || crate::grid::matches(r, &needle)).collect();
        let def = &DETAILS[self.sort as usize];
        rows.sort_by(|a, b| {
            let o = compare(a, b, def);
            if self.descending {
                o.reverse()
            } else {
                o
            }
        });
        let paths: HashMap<u32, &str> = data.snap.processes.iter().map(|p| (p.pid, p.info.image_path.as_str())).collect();
        self.rows = rows.iter().map(|r| RowRef { pid: r.pid.unwrap_or(0), path: paths.get(&r.pid.unwrap_or(0)).map(|s| s.to_string()).unwrap_or_default() }).collect();
        {
            let mut sh = self.shared.borrow_mut();
            sh.texts = rows
                .iter()
                .map(|r| {
                    self.shown
                        .iter()
                        .map(|&b| {
                            let t = r.cells.get(DETAILS[b as usize].cell).map(|c| c.text.as_str()).unwrap_or("");
                            t.encode_utf16().chain(std::iter::once(0)).collect()
                        })
                        .collect()
                })
                .collect();
            sh.images = self.rows.iter().map(|r| self.icon_index.get(&r.path).copied().unwrap_or(-1)).collect();
            sh.updating = true;
        }
        unsafe {
            let next = |flag: u32| SendMessageW(self.lv, LVM_GETNEXTITEM, Some(WPARAM(usize::MAX)), Some(LPARAM(flag as isize))).0 as i32;
            let (old_sel, old_foc) = (next(LVNI_SELECTED), next(LVNI_FOCUSED));
            SendMessageW(self.lv, LVM_SETITEMCOUNT, Some(WPARAM(self.rows.len())), Some(LPARAM((LVSICF_NOINVALIDATEALL | LVSICF_NOSCROLL) as isize)));
            // The states change only when the selected or focused process moved: every state
            // change raises selection and focus events, and Narrator read the row again on each
            // refresh while the clone re-applied them every time.
            let new_sel = self.rows.iter().position(|r| sel.contains(&r.pid)).map_or(-1, |i| i as i32);
            let new_foc = focus_pid.and_then(|p| self.rows.iter().position(|r| r.pid == p)).map_or(-1, |i| i as i32);
            if (old_sel, old_foc) != (new_sel, new_foc) || next(LVNI_SELECTED) != new_sel || next(LVNI_FOCUSED) != new_foc {
                let clear = LVITEMW { stateMask: SEL_FOC, state: LIST_VIEW_ITEM_STATE_FLAGS(0), ..Default::default() };
                SendMessageW(self.lv, LVM_SETITEMSTATE, Some(WPARAM(usize::MAX)), Some(LPARAM(&clear as *const _ as isize)));
                for (i, flag) in [(new_sel, LVIS_SELECTED.0), (new_foc, LVIS_FOCUSED.0)] {
                    if i >= 0 {
                        let it = LVITEMW { stateMask: LIST_VIEW_ITEM_STATE_FLAGS(flag), state: LIST_VIEW_ITEM_STATE_FLAGS(flag), ..Default::default() };
                        SendMessageW(self.lv, LVM_SETITEMSTATE, Some(WPARAM(i as usize)), Some(LPARAM(&it as *const _ as isize)));
                    }
                }
            }
            let _ = InvalidateRect(Some(self.lv), None, false);
        }
        self.shared.borrow_mut().updating = false;
    }

    /// Fills the image list with the rows' icons as they arrive from the icon cache.
    /// The image list cells are 24 DIPs with the 16 DIP icon centred (observed: icon 4 px in
    /// from the column edge, text 25 px after it, 25 px rows at 100 %).
    pub fn load_icons(&mut self, icons: &mut IconCache) {
        let px = (16.0 * self.scale()).round() as u32;
        let cell = (24.0 * self.scale()).round() as u32;
        unsafe {
            if self.icon_px != px || self.himl.is_invalid() {
                if !self.himl.is_invalid() {
                    let _ = ImageList_Destroy(Some(self.himl));
                }
                self.himl = ImageList_Create(cell as i32, cell as i32, ILC_COLOR32, 64, 64);
                SendMessageW(self.lv, LVM_SETIMAGELIST, Some(WPARAM(LVSIL_SMALL as usize)), Some(LPARAM(self.himl.0 as isize)));
                self.icon_index.clear();
                self.icon_px = px;
            }
        }
        let mut changed = false;
        let paths: HashSet<String> = self.rows.iter().map(|r| r.path.clone()).collect();
        for p in paths {
            if self.icon_index.contains_key(&p) {
                continue;
            }
            let key = if p.is_empty() { "" } else { p.as_str() };
            if let Some(pixels) = icons.pixels(key, px) {
                if let Some(i) = add_icon(self.himl, &pixels, px, cell) {
                    self.icon_index.insert(p, i);
                    changed = true;
                }
            }
        }
        if changed {
            let mut sh = self.shared.borrow_mut();
            sh.images = self.rows.iter().map(|r| self.icon_index.get(&r.path).copied().unwrap_or(-1)).collect();
            drop(sh);
            unsafe {
                let _ = InvalidateRect(Some(self.lv), None, false);
            }
        }
    }

    /// Header click: the sort column toggles, another column sorts ascending.
    pub fn click_column(&mut self, sub: u32) {
        let Some(&b) = self.shown.get(sub as usize) else { return };
        if b == self.sort {
            self.descending = !self.descending;
        } else {
            self.sort = b;
            self.descending = false;
        }
        self.update_sort_arrow();
        self.rebuild_rows();
    }

    /// Hide column (header menu 30201) on the column under `x` (list client pixels).
    pub fn column_at(&self, screen_x: i32) -> Option<u32> {
        unsafe {
            let mut pt = POINT { x: screen_x, y: 0 };
            let _ = ScreenToClient(self.header, &mut pt);
            let mut r = RECT::default();
            let _ = GetClientRect(self.header, &mut r);
            pt.y = r.bottom / 2;
            let mut hit = HDHITTESTINFO { pt, ..Default::default() };
            let i = SendMessageW(self.header, HDM_HITTEST, None, Some(LPARAM(&mut hit as *mut _ as isize))).0;
            (i >= 0).then(|| self.shown.get(i as usize).copied()).flatten()
        }
    }

    pub fn hide_column(&mut self, bit: u32) {
        if bit == 0 {
            return; // Name stays
        }
        self.capture_layout();
        self.shown.retain(|&b| b != bit);
        if self.sort == bit {
            self.sort = 0;
            self.descending = false;
        }
        self.make_columns();
        self.rebuild_rows();
    }

    pub fn set_shown(&mut self, mask: u64) {
        self.capture_layout();
        self.shown = (0..DETAILS.len() as u32).filter(|b| mask & (1u64 << b) != 0 || *b == 0).collect();
        if !self.shown.contains(&self.sort) {
            self.sort = 0;
        }
        self.make_columns();
        self.rebuild_rows();
    }

    pub fn shown_mask(&self) -> u64 {
        self.shown.iter().fold(0u64, |m, &b| m | (1u64 << b))
    }

    /// Reads the widths and display order back from the control.
    fn capture_layout(&mut self) {
        let s = self.scale();
        unsafe {
            for (i, &b) in self.shown.iter().enumerate() {
                let w = SendMessageW(self.lv, LVM_GETCOLUMNWIDTH, Some(WPARAM(i)), None).0;
                if w > 0 {
                    self.widths[b as usize] = (w as f32 / s).round() as u32;
                }
            }
            let mut arr = vec![0i32; self.shown.len()];
            if SendMessageW(self.lv, LVM_GETCOLUMNORDERARRAY, Some(WPARAM(arr.len())), Some(LPARAM(arr.as_mut_ptr() as isize))).0 != 0 {
                // Shown columns take the first display positions, hidden ones keep theirs after.
                let mut pos = 0u32;
                for &i in &arr {
                    if let Some(&b) = self.shown.get(i as usize) {
                        self.order[b as usize] = pos;
                        pos += 1;
                    }
                }
                let mut hidden: Vec<u32> = (0..DETAILS.len() as u32).filter(|b| !self.shown.contains(b)).collect();
                hidden.sort_by_key(|&b| self.order[b as usize]);
                for b in hidden {
                    self.order[b as usize] = pos;
                    pos += 1;
                }
            }
        }
    }

    pub fn table_setting(&mut self) -> TableSetting {
        self.capture_layout();
        TableSetting { selected: self.shown_mask(), widths: self.widths.clone(), order: self.order.clone(), sort: self.sort, descending: self.descending }
    }

    pub fn row_count(&self) -> usize {
        self.rows.len()
    }

    pub fn dpi_changed(&mut self, icons: &mut IconCache) {
        self.capture_layout();
        self.make_columns();
        self.load_icons(icons);
        self.layout();
    }
}

impl Drop for DetailsList {
    fn drop(&mut self) {
        unsafe {
            SetWindowLongPtrW(self.dui, GWLP_USERDATA, 0);
            crate::uia::details_detach(self.dui);
            let _ = DestroyWindow(self.host);
            if !self.himl.is_invalid() {
                let _ = ImageList_Destroy(Some(self.himl));
            }
        }
    }
}

/// Numbers by value (PID, CPU, memory...), text with `CompareStringEx(SORT_DIGITSASNUMBERS)`.
fn compare(a: &Row, b: &Row, def: &DetailsColumnDef) -> std::cmp::Ordering {
    let (ca, cb) = (a.cells.get(def.cell), b.cells.get(def.cell));
    let kind = def.data_flags >> 28;
    let numeric = matches!(kind & 0x7, 2 | 4) && !matches!(def.data_flags & 0x0F00_0000, 0x0200_0000);
    let o = match (numeric, ca.and_then(|c| c.value), cb.and_then(|c| c.value)) {
        (true, Some(x), Some(y)) => x.partial_cmp(&y).unwrap_or(std::cmp::Ordering::Equal),
        _ => crate::grid::compare_text(ca.map(|c| c.text.as_str()).unwrap_or(""), cb.map(|c| c.text.as_str()).unwrap_or("")),
    };
    o.then_with(|| a.pid.cmp(&b.pid))
}

fn add_icon(himl: HIMAGELIST, pbgra: &[u8], px: u32, cell: u32) -> Option<i32> {
    unsafe {
        let bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cell as i32,
                biHeight: -(cell as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let hbm = CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        // The DIB section starts zeroed (transparent); copy the icon into its centre.
        let off = ((cell - px) / 2) as usize;
        for y in 0..px as usize {
            let src = pbgra.as_ptr().add(y * px as usize * 4);
            let dst = (bits as *mut u8).add(((y + off) * cell as usize + off) * 4);
            std::ptr::copy_nonoverlapping(src, dst, px as usize * 4);
        }
        let i = ImageList_Add(himl, hbm, None);
        let _ = DeleteObject(hbm.into());
        (i >= 0).then_some(i)
    }
}

/// The `DirectUIHWND`: serves the automation tree, paints the 1 px the list is inset by and
/// takes the list's notifications.
unsafe extern "system" fn dui_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let shared = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<Shared>;
    match msg {
        // The inset shows the list's own background (observed: #191919 in dark, white in
        // light), not black.
        WM_ERASEBKGND => unsafe {
            let hdc = HDC(wp.0 as *mut _);
            let lv = GetDlgItem(Some(hwnd), 1).unwrap_or_default();
            let bk = SendMessageW(lv, LVM_GETBKCOLOR, None, None).0 as u32;
            let br = CreateSolidBrush(COLORREF(bk));
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            FillRect(hdc, &rc, br);
            let _ = DeleteObject(br.into());
            LRESULT(1)
        },
        WM_GETOBJECT => crate::uia::details_get_object(hwnd, wp, lp).unwrap_or_else(|| unsafe { DefWindowProcW(hwnd, msg, wp, lp) }),
        WM_NOTIFY if !shared.is_null() => {
            let shared = unsafe { &*shared };
            let hdr = unsafe { &*(lp.0 as *const NMHDR) };
            match hdr.code {
                LVN_GETDISPINFOW => {
                    let di = unsafe { &mut *(lp.0 as *mut NMLVDISPINFOW) };
                    let Ok(sh) = shared.try_borrow() else { return LRESULT(0) };
                    let row = di.item.iItem as usize;
                    if di.item.mask & LVIF_TEXT != LIST_VIEW_ITEM_FLAGS(0) && !di.item.pszText.is_null() && di.item.cchTextMax > 0 {
                        let cch = di.item.cchTextMax as usize;
                        // The strings carry their terminating zero.
                        match sh.texts.get(row).and_then(|r| r.get(di.item.iSubItem as usize)) {
                            Some(t) => unsafe {
                                let n = t.len().min(cch);
                                std::ptr::copy_nonoverlapping(t.as_ptr(), di.item.pszText.0, n);
                                if n == cch {
                                    *di.item.pszText.0.add(cch - 1) = 0;
                                }
                            },
                            None => unsafe { *di.item.pszText.0 = 0 },
                        }
                    }
                    if di.item.mask & LVIF_IMAGE != LIST_VIEW_ITEM_FLAGS(0) && di.item.iSubItem == 0 {
                        di.item.iImage = sh.images.get(row).copied().unwrap_or(-1);
                    }
                    LRESULT(0)
                }
                LVN_ITEMCHANGED => {
                    let nm = unsafe { &*(lp.0 as *const NMLISTVIEW) };
                    if (nm.uChanged & LVIF_STATE) != LIST_VIEW_ITEM_FLAGS(0) && ((nm.uNewState ^ nm.uOldState) & LVIS_SELECTED.0) != 0 {
                        if let Ok(sh) = shared.try_borrow() {
                            if !sh.updating {
                                (sh.notify)(ListEvent::Selection);
                            }
                        }
                    }
                    LRESULT(0)
                }
                LVN_COLUMNCLICK => {
                    let nm = unsafe { &*(lp.0 as *const NMLISTVIEW) };
                    if let Ok(sh) = shared.try_borrow() {
                        (sh.notify)(ListEvent::ColumnClick(nm.iSubItem as u32));
                    }
                    LRESULT(0)
                }
                NM_RCLICK => {
                    if let Ok(sh) = shared.try_borrow() {
                        (sh.notify)(ListEvent::RowMenu);
                    }
                    LRESULT(1)
                }
                LVN_ITEMACTIVATE => {
                    if let Ok(sh) = shared.try_borrow() {
                        (sh.notify)(ListEvent::Activate);
                    }
                    LRESULT(0)
                }
                HDN_ENDTRACKW | HDN_ENDDRAG | HDN_DIVIDERDBLCLICKW => {
                    if let Ok(sh) = shared.try_borrow() {
                        (sh.notify)(ListEvent::ColumnsChanged);
                    }
                    LRESULT(0)
                }
                _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
            }
        }
        // The menu key and Shift+F10 on the list.
        WM_CONTEXTMENU if !shared.is_null() => {
            let shared = unsafe { &*shared };
            if let Ok(sh) = shared.try_borrow() {
                (sh.notify)(ListEvent::RowMenu);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// `WdcListViewProc` 0x1400cfd40: the list answers its header's NM_CUSTOMDRAW. Items are drawn
/// with a transparent background and the list's text colour (palette entry 0x10, white in
/// dark; the header theme alone would draw them grey), and after painting the focused header
/// item gets a focus rectangle while the header has the keyboard focus.
unsafe extern "system" fn list_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, _data: usize) -> LRESULT {
    // The shell remembers whether the list had the focus, to give it back on reactivation.
    if msg == WM_SETFOCUS || msg == WM_KILLFOCUS {
        unsafe {
            let _ = PostMessageW(Some(GetAncestor(hwnd, GA_ROOT)), WM_APP_LIST_FOCUS, WPARAM((msg == WM_SETFOCUS) as usize), LPARAM(0));
        }
    }
    // observed: Tab goes from the header to the rows and on out of the list; Shift+Tab back
    if msg == WM_KEYDOWN && wp.0 as u16 == windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB.0 {
        post_tab(hwnd, false);
        return LRESULT(0);
    }
    if msg == WM_NOTIFY {
        let nm = unsafe { &*(lp.0 as *const NMHDR) };
        let header = HWND(unsafe { SendMessageW(hwnd, LVM_GETHEADER, None, None) }.0 as *mut _);
        if nm.code == NM_CUSTOMDRAW && nm.hwndFrom == header {
            let cd = unsafe { &*(lp.0 as *const NMCUSTOMDRAW) };
            match cd.dwDrawStage {
                CDDS_PREPAINT => return LRESULT((CDRF_NOTIFYITEMDRAW | CDRF_NOTIFYPOSTPAINT) as isize),
                CDDS_POSTPAINT => unsafe {
                    if windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == header {
                        let i = SendMessageW(header, HDM_GETFOCUSEDITEM, None, None).0 as i32;
                        let mut rc = RECT::default();
                        if i >= 0 && SendMessageW(header, HDM_GETITEMRECT, Some(WPARAM(i as usize)), Some(LPARAM(&mut rc as *mut _ as isize))).0 != 0 {
                            let _ = DrawFocusRect(cd.hdc, &rc);
                        }
                    }
                    return LRESULT(CDRF_DODEFAULT as isize);
                },
                CDDS_ITEMPREPAINT => unsafe {
                    SetBkMode(cd.hdc, TRANSPARENT);
                    let fg = SendMessageW(hwnd, LVM_GETTEXTCOLOR, None, None).0 as u32;
                    SetTextColor(cd.hdc, COLORREF(fg));
                    return LRESULT(CDRF_NEWFONT as isize);
                },
                _ => {}
            }
        }
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}

/// The original subclasses the header (`WdcListViewHeaderProc`) for its right-click menu.
unsafe extern "system" fn header_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM, _id: usize, data: usize) -> LRESULT {
    if msg == WM_KEYDOWN && wp.0 as u16 == windows::Win32::UI::Input::KeyboardAndMouse::VK_TAB.0 {
        post_tab(hwnd, true);
        return LRESULT(0);
    }
    if msg == WM_SETFOCUS || msg == WM_KILLFOCUS {
        unsafe {
            let _ = PostMessageW(Some(GetAncestor(hwnd, GA_ROOT)), WM_APP_LIST_FOCUS, WPARAM((msg == WM_SETFOCUS) as usize), LPARAM(0));
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(Some(hwnd), None, false);
        }
    }
    if msg == WM_CONTEXTMENU || msg == WM_RBUTTONUP {
        let shared = data as *const RefCell<Shared>;
        if !shared.is_null() {
            if let Ok(sh) = unsafe { &*shared }.try_borrow() {
                (sh.notify)(ListEvent::HeaderMenu);
            }
        }
        return LRESULT(0);
    }
    unsafe { DefSubclassProc(hwnd, msg, wp, lp) }
}
