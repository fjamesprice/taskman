//! Reads a SysListView32 in another process with LVM_GETITEMTEXTW / HDM_GETITEMW through a
//! buffer allocated in the target. The Details page is a Win32 ListView whose MSAA proxy
//! takes about 4 s for 8 columns over UI Automation; this path reads all columns in well
//! under a second.

use crate::grid::{Grid, GridRow, RowKind};
use core::ffi::c_void;
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::Debug::{ReadProcessMemory, WriteProcessMemory};
use windows::Win32::System::Memory::{VirtualAllocEx, VirtualFreeEx, MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE};
use windows::Win32::System::Threading::{OpenProcess, PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE};
use windows::Win32::UI::Controls::{HDITEMW, HDI_TEXT, HDM_GETITEMCOUNT, HDM_GETITEMW, LVIF_TEXT, LVITEMW, LVM_GETHEADER, LVM_GETITEMCOUNT, LVM_GETITEMTEXTW};
use windows::Win32::UI::WindowsAndMessaging::{EnumChildWindows, GetClassNameW, GetWindowThreadProcessId, IsWindowVisible, SendMessageW};

const TEXT_CHARS: usize = 1024;

struct Remote {
    proc: HANDLE,
    base: *mut c_void,
}

impl Drop for Remote {
    fn drop(&mut self) {
        unsafe {
            let _ = VirtualFreeEx(self.proc, self.base, 0, MEM_RELEASE);
            let _ = CloseHandle(self.proc);
        }
    }
}

impl Remote {
    fn new(pid: u32, size: usize) -> Option<Self> {
        unsafe {
            let proc = OpenProcess(PROCESS_VM_OPERATION | PROCESS_VM_READ | PROCESS_VM_WRITE, false, pid).ok()?;
            let base = VirtualAllocEx(proc, None, size, MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE);
            if base.is_null() {
                let _ = CloseHandle(proc);
                return None;
            }
            Some(Remote { proc, base })
        }
    }
    fn write<T>(&self, off: usize, v: &T) -> bool {
        unsafe { WriteProcessMemory(self.proc, (self.base as usize + off) as *const c_void, v as *const T as *const c_void, core::mem::size_of::<T>(), None).is_ok() }
    }
    fn read_text(&self, off: usize, chars: usize) -> String {
        let mut buf = vec![0u16; chars.min(TEXT_CHARS)];
        unsafe {
            let _ = ReadProcessMemory(self.proc, (self.base as usize + off) as *const c_void, buf.as_mut_ptr() as *mut c_void, buf.len() * 2, None);
        }
        let n = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..n])
    }
    fn addr(&self, off: usize) -> usize {
        self.base as usize + off
    }
}

/// Visible SysListView32 children of `top`.
pub fn find_listviews(top: HWND) -> Vec<HWND> {
    let mut v: Vec<HWND> = Vec::new();
    unsafe extern "system" fn cb(h: HWND, l: LPARAM) -> windows::core::BOOL {
        let v = &mut *(l.0 as *mut Vec<HWND>);
        let mut cls = [0u16; 64];
        let n = GetClassNameW(h, &mut cls);
        if String::from_utf16_lossy(&cls[..n.max(0) as usize]) == "SysListView32" && IsWindowVisible(h).as_bool() {
            v.push(h);
        }
        true.into()
    }
    unsafe {
        let _ = EnumChildWindows(Some(top), Some(cb), LPARAM(&mut v as *mut _ as isize));
    }
    v
}

pub fn read(lv: HWND) -> Option<Grid> {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(lv, Some(&mut pid)) };
    let item_off = 0usize;
    let text_off = 0x100usize;
    let r = Remote::new(pid, 0x100 + TEXT_CHARS * 2)?;
    let mut g = Grid::default();
    unsafe {
        let header = HWND(SendMessageW(lv, LVM_GETHEADER, None, None).0 as *mut c_void);
        let ncols = SendMessageW(header, HDM_GETITEMCOUNT, None, None).0.max(0) as usize;
        for i in 0..ncols {
            let hd = HDITEMW { mask: HDI_TEXT, pszText: windows::core::PWSTR(r.addr(text_off) as *mut u16), cchTextMax: TEXT_CHARS as i32, ..Default::default() };
            r.write(item_off, &hd);
            SendMessageW(header, HDM_GETITEMW, Some(WPARAM(i)), Some(LPARAM(r.addr(item_off) as isize)));
            g.columns.push(r.read_text(text_off, TEXT_CHARS));
        }
        let nitems = SendMessageW(lv, LVM_GETITEMCOUNT, None, None).0.max(0) as usize;
        for i in 0..nitems {
            let mut cells = Vec::with_capacity(ncols);
            for j in 0..ncols {
                let it = LVITEMW {
                    mask: LVIF_TEXT,
                    iItem: i as i32,
                    iSubItem: j as i32,
                    pszText: windows::core::PWSTR(r.addr(text_off) as *mut u16),
                    cchTextMax: TEXT_CHARS as i32,
                    ..Default::default()
                };
                r.write(item_off, &it);
                let n = SendMessageW(lv, LVM_GETITEMTEXTW, Some(WPARAM(i)), Some(LPARAM(r.addr(item_off) as isize))).0.max(0) as usize;
                cells.push(if n == 0 { String::new() } else { r.read_text(text_off, n + 1) });
            }
            g.rows.push(GridRow { name: cells.first().cloned().unwrap_or_default(), kind: RowKind::Other, cells, ..Default::default() });
        }
    }
    Some(g)
}
