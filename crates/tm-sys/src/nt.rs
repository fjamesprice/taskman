//! ntdll entry points and NTSTATUS helpers.

use core::ffi::c_void;

pub type NtStatus = i32;

pub const STATUS_SUCCESS: NtStatus = 0;
pub const STATUS_INFO_LENGTH_MISMATCH: NtStatus = 0xC000_0004_u32 as i32;
pub const STATUS_BUFFER_TOO_SMALL: NtStatus = 0xC000_0023_u32 as i32;
pub const STATUS_BUFFER_OVERFLOW: NtStatus = 0x8000_0005_u32 as i32;
pub const STATUS_NOT_FOUND: NtStatus = 0xC000_0225_u32 as i32;

#[inline]
pub fn nt_success(st: NtStatus) -> bool {
    st >= 0
}

/// System information classes used by Task Manager.
pub mod class {
    pub const SYSTEM_BASIC_INFORMATION: u32 = 0;
    pub const SYSTEM_PERFORMANCE_INFORMATION: u32 = 2;
    pub const SYSTEM_PROCESS_INFORMATION: u32 = 5;
    pub const SYSTEM_PROCESSOR_PERFORMANCE_INFORMATION: u32 = 8;
    pub const SYSTEM_KERNEL_DEBUGGER_INFORMATION: u32 = 0x23;
    pub const SYSTEM_SUPERFETCH_INFORMATION: u32 = 79;
    pub const SYSTEM_STORE_INFORMATION: u32 = 109;
    pub const SYSTEM_MEMORY_USAGE_INFORMATION: u32 = 182;
}

/// `PROCESSINFOCLASS` values used by the collectors.
pub mod process_class {
    pub const PROCESS_BASIC_INFORMATION: u32 = 0;
    pub const PROCESS_BREAK_ON_TERMINATION: u32 = 0x1D;
    pub const PROCESS_COMMAND_LINE_INFORMATION: u32 = 60;
}

pub const THREAD_CYCLE_TIME: u32 = 0x17;

#[link(name = "ntdll", kind = "raw-dylib")]
extern "system" {
    pub fn NtQuerySystemInformation(
        class: u32,
        info: *mut c_void,
        len: u32,
        ret_len: *mut u32,
    ) -> NtStatus;

    pub fn NtQuerySystemInformationEx(
        class: u32,
        input: *const c_void,
        input_len: u32,
        info: *mut c_void,
        len: u32,
        ret_len: *mut u32,
    ) -> NtStatus;

    /// Fills an OSVERSIONINFOW or OSVERSIONINFOEXW (by its size field).
    pub fn RtlGetVersion(info: *mut c_void) -> NtStatus;

    pub fn NtQueryInformationProcess(
        process: *mut c_void,
        class: u32,
        info: *mut c_void,
        len: u32,
        ret_len: *mut u32,
    ) -> NtStatus;

    pub fn NtQueryInformationThread(
        thread: *mut c_void,
        class: u32,
        info: *mut c_void,
        len: u32,
        ret_len: *mut u32,
    ) -> NtStatus;

    pub fn NtQueryTimerResolution(
        maximum: *mut u32,
        minimum: *mut u32,
        current: *mut u32,
    ) -> NtStatus;

    pub fn RtlQueryFeatureConfiguration(
        feature_id: u32,
        kind: u32,
        change_stamp: *mut u64,
        config: *mut crate::feature::RtlFeatureConfiguration,
    ) -> NtStatus;

    pub fn RtlQueryElevationFlags(flags: *mut u32) -> NtStatus;
}

/// Calls `NtQuerySystemInformation` for a fixed-size struct.
///
/// # Safety
/// `T` must be the plain-data layout the kernel writes for `class`.
pub unsafe fn query_fixed<T: Default>(class: u32) -> Result<T, NtStatus> {
    let mut v = T::default();
    let mut ret = 0u32;
    let st = NtQuerySystemInformation(
        class,
        &mut v as *mut T as *mut c_void,
        core::mem::size_of::<T>() as u32,
        &mut ret,
    );
    if nt_success(st) {
        Ok(v)
    } else {
        Err(st)
    }
}

/// `ThreadCycleTime` for the current thread: `{AccumulatedCycles, CurrentCycleCount}`.
/// Task Manager's `WdcGetTimeStampCounter` keeps the second value, the current TSC.
pub fn current_thread_tsc() -> u64 {
    let mut v = [0u64; 2];
    // GetCurrentThread() pseudo handle is -2.
    let st = unsafe {
        NtQueryInformationThread(
            -2isize as *mut c_void,
            THREAD_CYCLE_TIME,
            v.as_mut_ptr() as *mut c_void,
            16,
            core::ptr::null_mut(),
        )
    };
    if nt_success(st) {
        v[1]
    } else {
        0
    }
}

/// `NtQueryTimerResolution` maximum, in 100 ns. `CalcPercentage` uses it in its wrap term.
pub fn timer_resolution_max() -> u32 {
    let (mut max, mut min, mut cur) = (0u32, 0u32, 0u32);
    unsafe { NtQueryTimerResolution(&mut max, &mut min, &mut cur) };
    max
}
