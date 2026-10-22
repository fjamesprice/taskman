//! Raw bindings for the undocumented APIs Task Manager reads its numbers from.
//!
//! Every struct here mirrors a layout observed in `Taskmgr.exe` 10.0.26100.8972 or
//! `TaskManagerDataLayer.dll` (see `re\phase0-notes\`), and has a layout test against the
//! offsets recorded there. Functions are linked with `raw-dylib` so no import library is
//! needed; `srumapi.dll` is loaded at runtime the way Task Manager does it.

pub mod disk;
pub mod dxcore;
pub mod feature;
pub mod kuser;
pub mod net;
pub mod nt;
pub mod pcw;
pub mod spi;
pub mod srum;
pub mod sysinfo;

pub use nt::NtStatus;
