//! Immutable snapshot types published by the sampler.

use crate::features::Features;
use crate::procinfo::{DynamicInfo, StaticInfo};
use serde::Serialize;
use std::sync::Arc;

#[derive(Clone, Debug, Serialize, serde::Deserialize)]
pub struct Snapshot {
    pub seq: u64,
    /// KUSER system time (UTC FILETIME, 100 ns) when collection finished.
    pub time: i64,
    /// DataLayer `elapsed` for this sample (100 ns), 0 on the first sample.
    pub elapsed: i64,
    /// RUM interval divisor (`CRUMHelper::StartCycle`): whole seconds, minimum 1.
    pub rum_div_s: u64,
    /// Actual RUM interval in seconds (clone's divisor for rates).
    pub rum_elapsed_s: f64,
    pub features: Features,
    pub logical_processors: u32,
    pub is_admin: bool,
    pub processes: Vec<Process>,
    pub cpu: SystemCpu,
    pub memory: crate::memory::Memory,
    pub disks: Vec<crate::disk::Disk>,
    pub network: crate::network::NetworkSystem,
    pub gpu: crate::gpu::GpuSystem,
    pub windows: Vec<crate::windows::WindowInfo>,
    #[serde(default)]
    pub services: Vec<crate::services::Service>,
    /// Every service, for the Services page (only while it shows; `services::set_all_wanted`).
    #[serde(default)]
    pub all_services: Vec<crate::services::ServiceEntry>,
    /// The signed-in sessions, for the Users page (only while it shows; `sessions::set_wanted`).
    #[serde(default)]
    pub sessions: Vec<crate::sessions::Session>,
    /// The startup items, for the Startup apps page (only while it shows; `startup::set_wanted`).
    #[serde(default)]
    pub startup: Option<Arc<crate::startup::Startup>>,
    /// App history, for its page (only while it shows; `apphistory::set_wanted`).
    #[serde(default)]
    pub app_history: Option<Arc<crate::apphistory::AppHistory>>,
    pub totals: Totals,
    /// CPU time the collector thread spent on this sample, 100 ns.
    pub collect_cpu_100ns: i64,
    pub collect_wall_us: u64,
    /// Wall time per collection phase, microseconds.
    #[serde(default)]
    pub phases_us: Vec<(std::borrow::Cow<'static, str>, u32)>,
}

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Process {
    pub pid: u32,
    pub parent_pid: u32,
    pub create_time: i64,
    /// Image name as in the process list (`Name` in Details).
    pub name: String,
    /// Synthetic rows: 1 "System interrupts", 0xFFFFFFFE "Transient processes".
    pub synthetic: bool,
    pub session_id: u32,
    pub job_object_id: u32,
    pub classification: u32,
    pub base_priority: i32,
    pub threads: u32,
    pub handles: u32,
    pub suspended: bool,
    pub background_moderated: bool,

    /// DataLayer `CpuUtilization`, percent of the machine.
    pub cpu: f64,
    /// What the original shows in the CPU column. Equal to `cpu` except on the System
    /// interrupts row (Known bugs 2 and 3).
    pub cpu_original: f64,
    /// DataLayer `CpuUtility` (old path only), percent.
    pub cpu_utility: f64,
    /// KernelTime + UserTime, 100 ns.
    pub cpu_time: i64,
    /// `CALC_PROCESSOR_CYCLE`, percent.
    pub cycle: f64,

    pub working_set: u64,
    pub peak_working_set: u64,
    pub working_set_delta_kb: i64,
    pub private_working_set: u64,
    pub commit: u64,
    pub paged_pool: u64,
    pub nonpaged_pool: u64,
    pub page_faults: u32,
    pub page_fault_delta: u32,
    pub io_reads: i64,
    pub io_writes: i64,
    pub io_other: i64,
    pub io_read_bytes: i64,
    pub io_write_bytes: i64,
    pub io_other_bytes: i64,

    /// Disk bytes per second over the actual interval (clone, Known bug fix).
    pub disk_bps: f64,
    /// Disk bytes per rounded second, as `Pass1CalcProcDeltas` computes it (original).
    pub disk_bps_original: f64,
    /// Network bytes per second (clone).
    pub net_bps: f64,
    /// Network bytes per rounded second (original).
    pub net_bps_original: f64,

    pub gpu: Option<crate::gpu::GpuUsage>,
    /// NPU columns (feature 56966776; `GetInfoForPid` with mask 2).
    pub npu: Option<crate::gpu::GpuUsage>,

    pub info: Arc<StaticInfo>,
    pub dynamic: DynamicInfo,
    pub user: String,
}

#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SystemCpu {
    /// Performance > CPU Utilization, chart and sidebar: with 59416109 off the previous
    /// refresh's process total (`Totals::cpu`), as `WdcCpuMonitor::Query` reads it from the
    /// DataLayer; with it on, `pcw_busy`.
    pub utilization: f64,
    /// 100 - idle % from PCW `_Total` (`UpdateQuery_BeforeCpuUtilization`).
    pub pcw_busy: f64,
    pub kernel: f64,
    pub speed_ghz: f64,
    pub per_cpu: Vec<(String, f64, f64, bool)>,
    /// Per NUMA node ("n,_Total"), the same fields.
    pub per_node: Vec<(String, f64, f64, bool)>,
    /// `_Total` % Processor Utility for the interval.
    pub processor_utility: f64,
    /// DPC + ISR share of the machine for the interval (PCW), percent.
    pub dpc_isr_pct: f64,
    /// Kernel / total from class 8 (`QueryProcessCpuSnapshot`).
    pub kernel_sppi: f64,
    pub total_sppi: f64,
    pub process_count: u32,
    pub thread_count: u32,
    pub handle_count: u32,
    pub uptime_100ns: i64,
}

/// Header totals of the Processes tab (`_UpdateSystemUtilizationColumns`).
#[derive(Clone, Debug, Default, Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Totals {
    /// `ActiveProcessesCpuUtilization` (clone: includes the System interrupts row).
    pub cpu: f64,
    /// Same, as the original computes it (no PID 1 entry when 57159351 is off).
    pub cpu_original: f64,
    pub memory: f64,
    pub disk: f64,
    pub network: f64,
    pub gpu: f64,
    pub npu: f64,
}
