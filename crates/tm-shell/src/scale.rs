//! Auto-scaled charts, Taskmgr's side (`WdcChart::_SetNextScale`, `DataAutoScale`,
//! `DecrementTrend`, `NonRender`, `ScaleContext::FindBestFit`): CHARTV.dll always draws 0-100;
//! Taskmgr picks a scale from a table, multiplies the data by its factor, and sends the scale's
//! reference line (message 0x419) and its label. Findings: `taskmgr-exe.md` section 15.

use crate::chartv::POINTS;

/// One entry of a scale table (`ScaleContext` entries, 0x20 bytes): label string id (the
/// value at the top, "100 KB/s"), the reference line's string id, the data factor, the value at
/// the top, and the reference line position in percent.
#[derive(Clone, Copy, Debug)]
pub struct Scale {
    pub label: u32,
    pub reference: u32,
    pub mult: f64,
    pub max: f64,
    pub pos: u16,
}

impl Scale {
    pub fn factor(&self) -> f64 {
        self.mult
    }
}

/// An entry whose stored factor is exactly 100 / max (all of the disk table's).
const fn s(label: u32, reference: u32, max: f64, pos: u16) -> Scale {
    Scale { label, reference, mult: 100.0 / max, max, pos }
}

const fn m(label: u32, reference: u32, mult: f64, max: f64, pos: u16) -> Scale {
    Scale { label, reference, mult, max, pos }
}

/// Disk transfer rate, bytes/s (table at 0x1402ff1a0, ten entries, default 0): 100 KB/s to
/// 100 GB/s, each with the previous step's value as reference line ("450 KB/s" at 90 %).
pub const DISK_RATE: [Scale; 10] = [
    s(32840, 0, 102400.0, 100),
    s(32841, 32850, 512000.0, 90),
    s(32842, 32851, 1048576.0, 80),
    s(32843, 32852, 10485760.0, 70),
    s(32844, 32853, 104857600.0, 60),
    s(32845, 32854, 262144000.0, 50),
    s(32846, 32855, 524288000.0, 40),
    s(32847, 32856, 1073741824.0, 30),
    s(32848, 32857, 10737418240.0, 20),
    s(32849, 32858, 107374182400.0, 10),
];

/// Network throughput, bits/s (`PTR_DAT_1402d1d80`, table at 0x1402ff7c0, 13 entries,
/// default 0; the main and sidebar charts both use it): 100 Kbps to 100 Gbps. Several stored
/// factors are not exactly 100 / max (1.9999999999999998e-05 for 5 Mbps).
pub const NET_RATE: [Scale; 13] = [
    m(32820, 0, 0.001, 100000.0, 100),
    m(32821, 32830, 0.00019999999999999998, 500000.0, 90),
    m(32822, 32831, 9.999999999999999e-05, 1000000.0, 80),
    m(32884, 32887, 1.9999999999999998e-05, 5000000.0, 75),
    m(32823, 32832, 9.090909090909091e-06, 11000000.0, 70),
    m(32885, 32888, 3.846153846153846e-06, 26000000.0, 65),
    m(32824, 32833, 1.8518518518518519e-06, 54000000.0, 60),
    m(32825, 32834, 1e-06, 100000000.0, 50),
    m(32886, 32889, 4.0000000000000003e-07, 250000000.0, 45),
    m(32826, 32835, 2.0000000000000002e-07, 500000000.0, 40),
    m(32827, 32836, 1.0000000000000001e-07, 1000000000.0, 30),
    m(32828, 32837, 1e-08, 10000000000.0, 20),
    m(32829, 32838, 9.999999999999999e-10, 100000000000.0, 10),
];

/// `ScaleContext::FindBestFit`: for each non-zero value the first scale whose top holds it
/// (value x factor <= 100), the largest such index over all values, starting from the
/// default; 0 when every value is 0, the default when that index is out of range. Values past
/// the last scale leave the result unchanged.
pub fn find_best_fit(table: &[Scale], default: usize, values: &[f64]) -> usize {
    let mut best = default;
    let mut all_zero = true;
    for &v in values {
        if v != 0.0 {
            all_zero = false;
            if let Some(i) = table.iter().position(|sc| v * sc.factor() <= 100.0) {
                best = best.max(i);
            }
        }
    }
    if all_zero {
        0
    } else if best >= table.len() {
        default
    } else {
        best
    }
}

/// The scale state of one chart (`WdcChart` +0x178 countdown, +0x198 target, +0x19c current,
/// flag 8 of +0x1d4).
#[derive(Clone, Copy, Debug)]
pub struct AutoScale {
    /// None until the first render (-1 in the original).
    pub current: Option<usize>,
    target: usize,
    countdown: i32,
    resumed: bool,
}

impl Default for AutoScale {
    fn default() -> Self {
        AutoScale { current: None, target: 0, countdown: 0, resumed: false }
    }
}

impl AutoScale {
    /// `_SetNextScale` with `DataAutoScale`, once per render of the chart. `a` and `b` are the
    /// two series' 60-slot history rings in the original's slot order (see `ring`); `jump` is
    /// true at the Low and Paused update speeds, where the scale goes straight to its target
    /// instead of one step per render. Returns whether the scale changed (the original then
    /// sends the reference line and the new label).
    pub fn render(&mut self, table: &[Scale], default: usize, a: &[f64; POINTS], b: Option<&[f64; POINTS]>, jump: bool) -> bool {
        let prev = self.current;
        if table.len() < 2 {
            if self.current.is_none() {
                self.current = Some(default);
                return true;
            }
            return false;
        }
        // DataAutoScale: a new target every fifth render (the countdown is reset to 5 and
        // decremented once per refresh); after the chart was hidden, the slots of the samples
        // it missed are left out.
        let skip = if self.countdown >= 1 && self.resumed { 5 - self.countdown } else { 0 };
        if self.countdown < 1 || (self.resumed && (0..POINTS as i32).contains(&skip)) {
            let skip = skip as usize;
            let fa = find_best_fit(table, default, &a[skip..]);
            let mut t = fa;
            if let Some(b) = b {
                let fb = find_best_fit(table, default, &b[skip..]);
                if fb != fa && table[fb].max > table[fa].max {
                    t = fb;
                }
            }
            self.resumed = false;
            if self.countdown < 1 {
                self.countdown = 5;
            }
            self.target = t;
        }
        let cur = match self.current {
            None => 0,
            Some(c) if c < self.target => {
                if jump {
                    self.target
                } else {
                    c + 1
                }
            }
            Some(c) if c > self.target => {
                if jump {
                    self.target
                } else {
                    c - 1
                }
            }
            Some(c) => c,
        };
        self.current = Some(cur);
        self.current != prev
    }

    /// `WdcChart::DecrementTrend`, once per refresh after the charts were rendered.
    pub fn decrement(&mut self) {
        if self.countdown > 0 {
            self.countdown -= 1;
        }
    }

    /// `WdcChart::NonRender`: a refresh that did not render the chart.
    pub fn non_render(&mut self, table_len: usize) {
        if self.countdown == 0 && table_len > 1 {
            self.resumed = true;
            self.countdown = 5;
        }
    }
}

/// A 60-sample history (oldest first) in the original's ring slot order: the newest sample
/// of refresh number `count` is in slot (-count) mod 60 and older samples follow it
/// (`WdcChart::UpdateChartData` reads slot (i - count) mod 60 for the sample i refreshes old).
pub fn ring(points: &[f64; POINTS], count: u64) -> [f64; POINTS] {
    let mut r = [0.0; POINTS];
    let n = POINTS as u64;
    for age in 0..POINTS {
        let slot = ((age as u64 + n - count % n) % n) as usize;
        r[slot] = points[POINTS - 1 - age];
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn best_fit() {
        let t = &DISK_RATE;
        assert_eq!(find_best_fit(t, 0, &[0.0; 60]), 0);
        assert_eq!(find_best_fit(t, 0, &[50_000.0]), 0);
        assert_eq!(find_best_fit(t, 0, &[102_400.0]), 0);
        assert_eq!(find_best_fit(t, 0, &[102_401.0]), 1);
        assert_eq!(find_best_fit(t, 0, &[300_000.0, 2_000_000.0, 0.0]), 3);
        // Past 100 GB/s: no scale holds it, the others decide.
        assert_eq!(find_best_fit(t, 0, &[1e12, 600_000.0]), 2);
    }

    #[test]
    fn steps() {
        let t = &DISK_RATE;
        let mut a = [0.0; POINTS];
        a[59] = 50e6; // 50 MB/s: scale 4 (100 MB/s)
        let mut s = AutoScale::default();
        // First render: scale 0 and a change; the target is computed but not yet reached.
        assert!(s.render(t, 0, &a, None, false));
        assert_eq!(s.current, Some(0));
        for want in 1..=4 {
            s.decrement();
            assert!(s.render(t, 0, &a, None, false));
            assert_eq!(s.current, Some(want));
        }
        s.decrement();
        assert!(!s.render(t, 0, &a, None, false));
        // Low speed jumps straight to a new target, once the countdown has run out.
        let zero = [0.0; POINTS];
        let mut changed = false;
        for _ in 0..5 {
            s.decrement();
            changed |= s.render(t, 0, &zero, None, true);
        }
        assert!(changed);
        assert_eq!(s.current, Some(0));
    }

    #[test]
    fn ring_slots() {
        let p: [f64; POINTS] = std::array::from_fn(|i| i as f64);
        let r = ring(&p, 1);
        assert_eq!(r[59], 59.0);
        assert_eq!(r[0], 58.0);
        let r = ring(&p, 0);
        assert_eq!(r[0], 59.0);
    }
}
