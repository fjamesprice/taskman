//! Shell of the Task Manager clone (replaces `XamlHost`, `XamlApp`, `WindowManager`,
//! `FocusManager` and the page view models): a XAML island with WinUI 2 controls in a Win32
//! window, plus Direct2D content for the Processes, Details and Performance pages.

pub mod log;
pub mod listview;

pub mod affinity;
pub mod chartv;
pub mod data;
pub mod dump;
pub mod duihost;
pub mod ecomode;
pub mod endtask;
pub mod gfx;
pub mod immersive_menu;
pub mod grid;
pub mod mdd;
pub mod menus;
pub mod perf;
pub mod perfuia;
pub mod priority;
pub mod profile;
pub mod scale;
pub mod scrollbars;
pub mod sendmsg;
pub mod shell;
pub mod svcctl;
pub mod theme;
pub mod tooltip;
pub mod uia;
pub mod vm;
pub mod window;
pub mod xamlapp;

pub use shell::{run, Config, PageId, WM_TM_ACTIVATE};
