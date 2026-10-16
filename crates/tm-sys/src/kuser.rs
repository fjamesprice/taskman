//! `KUSER_SHARED_DATA.SystemTime` at 0x7FFE0014.
//!
//! Task Manager and the DataLayer time their intervals with this value (`FUN_18005b3b8`,
//! `kuser_system_time` in the notes): UTC FILETIME in 100 ns, updated at the clock tick, the
//! same value `GetSystemTimeAsFileTime` returns. Reading it directly avoids a call.

const SYSTEM_TIME: usize = 0x7FFE_0014;

/// Reads the `KSYSTEM_TIME` with the High1/High2 retry loop the kernel requires.
#[inline]
pub fn system_time() -> i64 {
    unsafe {
        let p = SYSTEM_TIME as *const u32;
        loop {
            let hi1 = core::ptr::read_volatile(p.add(1));
            let lo = core::ptr::read_volatile(p);
            let hi2 = core::ptr::read_volatile(p.add(2));
            if hi1 == hi2 {
                return ((hi1 as u64) << 32 | lo as u64) as i64;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn matches_get_system_time_as_file_time() {
        let a = super::system_time();
        let ft = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
        let b = ((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64) as i64;
        assert!((b - a).abs() < 1_000_000, "{a} vs {b}");
    }
}
