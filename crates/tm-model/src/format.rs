//! Number formatting exactly as `columns.md` section 3 describes it, through the same
//! `GetNumberFormatW` call so locale behavior matches.

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Globalization::{
    GetLocaleInfoEx, GetLocaleInfoW, GetNumberFormatW, LOCALE_SDECIMAL, LOCALE_SGROUPING, LOCALE_SPERCENT, LOCALE_STHOUSAND, NUMBERFMTW,
};

const LOCALE_USER_DEFAULT: u32 = 0x0400;

pub struct NumberFormat {
    decimal: Vec<u16>,
    thousand: Vec<u16>,
    grouping: u32,
    percent: String,
}

fn locale_ex(lctype: u32, fallback: &str) -> Vec<u16> {
    let mut buf = [0u16; 16];
    let n = unsafe { GetLocaleInfoEx(PCWSTR::null(), lctype, Some(&mut buf)) };
    if n > 1 {
        buf[..n as usize].to_vec()
    } else {
        fallback.encode_utf16().chain(Some(0)).collect()
    }
}

impl NumberFormat {
    /// `WdcDataMonitor` ctor / `RunTimeSettings::InitializeSettings`.
    pub fn from_user_locale() -> Self {
        let mut buf = [0u16; 16];
        let n = unsafe { GetLocaleInfoW(LOCALE_USER_DEFAULT, LOCALE_SGROUPING, Some(&mut buf)) };
        // _wtoi("3;0") == 3; 3 on failure.
        let grouping = if n > 0 {
            let s = String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)]);
            let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
            digits.parse().unwrap_or(0)
        } else {
            3
        };
        let pct = locale_ex(LOCALE_SPERCENT, "%");
        NumberFormat {
            decimal: locale_ex(LOCALE_SDECIMAL, "."),
            thousand: locale_ex(LOCALE_STHOUSAND, ","),
            grouping,
            percent: String::from_utf16_lossy(&pct[..pct.len().saturating_sub(1)]),
        }
    }

    /// `GetNumberFormatW(LOCALE_USER_DEFAULT, 0, s, &fmt)` with this format.
    pub fn number(&self, s: &str, digits: u32, leading_zero: u32) -> String {
        let src: Vec<u16> = s.encode_utf16().chain(Some(0)).collect();
        let mut dec = self.decimal.clone();
        let mut th = self.thousand.clone();
        let fmt = NUMBERFMTW {
            NumDigits: digits,
            LeadingZero: leading_zero,
            Grouping: self.grouping,
            lpDecimalSep: PWSTR(dec.as_mut_ptr()),
            lpThousandSep: PWSTR(th.as_mut_ptr()),
            NegativeOrder: 0,
        };
        let mut out = [0u16; 128];
        let n = unsafe { GetNumberFormatW(LOCALE_USER_DEFAULT, 0, PCWSTR(src.as_ptr()), Some(&fmt), Some(&mut out)) };
        if n > 0 {
            String::from_utf16_lossy(&out[..n as usize - 1])
        } else {
            s.to_string()
        }
    }

    /// `TmPrintOrFormatBuffer` as the Processes tab uses it: values in (0, 0.1) become 0.1,
    /// `%.1f`, then grouped with one decimal when positive and none when zero
    /// (LeadingZero 1, the `WdcApplicationsMonitor` copy).
    pub fn one_decimal(&self, v: f64) -> String {
        let v = if v > 0.0 && v < 0.1 { 0.1 } else { v };
        let s = format!("{v:.1}");
        self.number(&s, if v > 0.0 { 1 } else { 0 }, 1)
    }

    /// `%1.0f` grouped with the base NUMBERFMT (NumDigits 0, LeadingZero 0).
    pub fn grouped_int(&self, v: f64) -> String {
        self.number(&format!("{v:.0}"), 0, 0)
    }

    /// `TmFormatMemDataForDisplay_K`: KiB with the user locale's default number format, cut
    /// at the decimal separator, then " K".
    pub fn kib(&self, kib: u64) -> String {
        let src: Vec<u16> = kib.to_string().encode_utf16().chain(Some(0)).collect();
        let mut out = [0u16; 128];
        let n = unsafe { GetNumberFormatW(LOCALE_USER_DEFAULT, 0, PCWSTR(src.as_ptr()), None, Some(&mut out)) };
        let s = if n > 0 { String::from_utf16_lossy(&out[..n as usize - 1]) } else { kib.to_string() };
        let dec = String::from_utf16_lossy(&self.decimal[..self.decimal.len().saturating_sub(1)]);
        let s = match s.find(&dec) {
            Some(i) if !dec.is_empty() => s[..i].to_string(),
            _ => s,
        };
        format!("{s} K")
    }

    /// Header totals: `%d` of the value rounded half away from zero, then `%1%2` with the
    /// locale percent symbol.
    pub fn header_percent(&self, v: f64) -> String {
        format!("{}{}", v.round() as i64, self.percent)
    }
}

/// Details CPU/GPU/NPU: `%02.0f ` (two digits, trailing space).
pub fn cpu2(v: f64) -> String {
    format!("{:02.0} ", v)
}

/// `TmFormatCPUTimeForDisplay`: h:mm:ss from 100 ns, hours include days * 24.
pub fn cpu_time(t100ns: i64) -> String {
    let secs = (t100ns.max(0) / 10_000_000) as u64;
    let (h, m, s) = (secs / 3600, (secs / 60) % 60, secs % 60);
    format!("{h}:{m:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_decimal_rules() {
        let f = NumberFormat::from_user_locale();
        assert_eq!(f.one_decimal(0.0), "0");
        assert_eq!(f.one_decimal(0.04), "0.1");
        assert_eq!(f.one_decimal(0.1), "0.1");
        assert_eq!(f.one_decimal(12.34), "12.3");
        assert_eq!(f.one_decimal(1234.5), "1,234.5");
    }

    #[test]
    fn other_formats() {
        let f = NumberFormat::from_user_locale();
        assert_eq!(f.kib(12345), "12,345 K");
        assert_eq!(f.kib(0), "0 K");
        assert_eq!(cpu2(7.4), "07 ");
        assert_eq!(cpu2(0.0), "00 ");
        assert_eq!(cpu2(100.0), "100 ");
        assert_eq!(cpu_time(83 * 10_000_000), "0:01:23");
        assert_eq!(cpu_time((26 * 3600 + 5) * 10_000_000), "26:00:05");
        assert_eq!(f.header_percent(11.5), "12%");
        assert_eq!(f.grouped_int(1234567.0), "1,234,567");
    }
}
