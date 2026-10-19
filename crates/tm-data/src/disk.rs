//! Physical disks (`WdcDiskMonitor::Query`) and the "FileSystem Disk Activity" PCW set that
//! `CRUMPCHelper` uses to attribute non-file-system traffic to the System process.

use serde::Serialize;
use tm_sys::disk::PhysicalDisk;
use tm_sys::pcw::{self, filesystem_disk_activity as fsa};

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Disk {
    pub index: u32,
    /// `(1 - idle delta / query time delta) * 100`, clamped to 0..100.
    pub active_time: f64,
    pub read_bps: f64,
    pub write_bps: f64,
    /// "Average response time" in ms: the interval's read and write time divided by the
    /// number of reads alone, or not divided when there were none (`WdcDiskMonitor::Query`).
    pub avg_response_ms: f64,
    pub queue_depth: u32,
}

struct DiskState {
    disk: PhysicalDisk,
    prev: Option<tm_sys::disk::DiskPerformance>,
}

pub struct DiskCollector {
    disks: Vec<DiskState>,
    fs: Option<pcw::Query>,
    fs_prev: Option<(u64, u64)>,
    fs_samples: u64,
}

impl DiskCollector {
    pub fn new() -> Self {
        // File-backed virtual disks are left out, as `ShouldIncludeDisk` does.
        let disks = (0..32)
            .filter_map(PhysicalDisk::open)
            .filter(|d| !crate::diskinfo::excluded(d.facts().bus_type))
            .map(|disk| DiskState { disk, prev: None })
            .collect();
        let fs = pcw::Query::new(fsa::SET, "*", fsa::MASK).ok();
        DiskCollector { disks, fs, fs_prev: None, fs_samples: 0 }
    }

    pub fn sample(&mut self) -> Vec<Disk> {
        let mut out = Vec::with_capacity(self.disks.len());
        for d in &mut self.disks {
            let Some(p) = d.disk.performance() else { continue };
            let mut r = Disk { index: d.disk.index, queue_depth: p.QueueDepth, ..Default::default() };
            if let Some(q) = d.prev {
                let dt = p.QueryTime - q.QueryTime;
                if dt > 0 {
                    let idle = (p.IdleTime - q.IdleTime) as f64;
                    r.active_time = ((1.0 - idle / dt as f64) * 100.0).clamp(0.0, 100.0);
                    let secs = dt as f64 / 1e7;
                    r.read_bps = (p.BytesRead - q.BytesRead) as f64 / secs;
                    r.write_bps = (p.BytesWritten - q.BytesWritten) as f64 / secs;
                    let mut ms = ((p.WriteTime - q.WriteTime) - q.ReadTime + p.ReadTime) as f64 / 10000.0;
                    let reads = p.ReadCount.wrapping_sub(q.ReadCount);
                    if reads != 0 {
                        ms /= reads as f64;
                    }
                    r.avg_response_ms = ms.max(0.0);
                }
            }
            d.prev = Some(p);
            out.push(r);
        }
        out
    }

    /// `UpdateFSUtilization`: file-system bytes moved in this interval, only when the current
    /// and previous samples each have exactly one instance named "default"; 0 otherwise or
    /// when the sum wrapped.
    pub fn fs_bytes(&mut self) -> u64 {
        let Some(q) = self.fs.as_mut() else { return 0 };
        if q.collect().is_err() {
            return 0;
        }
        let insts: Vec<_> = q.instances().collect();
        let cur = if insts.len() == 1 && insts[0].name() == "default" {
            Some((insts[0].counter(fsa::BYTES_READ).unwrap_or(0), insts[0].counter(fsa::BYTES_WRITTEN).unwrap_or(0)))
        } else {
            None
        };
        let prev = std::mem::replace(&mut self.fs_prev, cur);
        self.fs_samples += 1;
        match (prev, cur) {
            (Some((pr, pw)), Some((cr, cw))) if cr >= pr && cw >= pw => (cr - pr) + (cw - pw),
            _ => 0,
        }
    }
}

/// Average active time over all disks (`GetOverallDiskActiveTime`), clamped (header Disk).
pub fn overall_active_time(disks: &[Disk]) -> f64 {
    if disks.is_empty() {
        0.0
    } else {
        (disks.iter().map(|d| d.active_time).sum::<f64>() / disks.len() as f64).clamp(0.0, 100.0)
    }
}

/// `GetOverallDiskReadWriteBytes`: sum of the current read and write rates, bytes/s.
pub fn overall_read_write_bps(disks: &[Disk]) -> f64 {
    disks.iter().map(|d| d.read_bps + d.write_bps).sum()
}
