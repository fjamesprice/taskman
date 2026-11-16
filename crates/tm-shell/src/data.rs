//! Live data for the UI: tm-data's Sampler on its own thread, and a model thread that turns
//! each snapshot into ready-to-draw rows (tree, formatted cells, history rings) and posts a
//! window message. The UI thread only swaps an `Arc` and redraws, so a slow refresh never
//! blocks input or painting.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Arc, Mutex};
use tm_data::{Features, Options, Sampler, Snapshot};
use tm_model::views::{self, ProcessesView, Row};
use tm_model::NumberFormat;
use tm_settings::RefreshRate;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

/// Posted to the main window when a new `UiData` is ready.
pub const WM_APP_DATA: u32 = WM_APP + 1;

/// 60-sample rings for the Performance page graphs (the original keeps 60 slots).
pub const HISTORY: usize = 60;

#[derive(Clone, Default)]
pub struct Series(pub VecDeque<f64>);

impl Series {
    /// The last 60 samples, oldest first, zero before the first sample (the original fills
    /// every chart's 60 points with 0.0 when it creates it).
    pub fn points(&self) -> [f64; HISTORY] {
        let mut p = [0.0; HISTORY];
        let n = self.0.len();
        for (i, v) in self.0.iter().enumerate() {
            p[HISTORY - n + i] = *v;
        }
        p
    }

    fn push(&mut self, v: f64) {
        if self.0.len() == HISTORY {
            self.0.pop_front();
        }
        self.0.push_back(v);
    }
}

#[derive(Clone, Default)]
pub struct History {
    pub cpu: Series,
    /// Kernel share of the total CPU, for "Show kernel times".
    pub cpu_kernel: Series,
    /// Per logical processor in PCW instance order: busy % and kernel %.
    pub per_cpu: Vec<Series>,
    pub per_cpu_kernel: Vec<Series>,
    /// Per NUMA node in node order: busy % and kernel %.
    pub per_node: Vec<Series>,
    pub per_node_kernel: Vec<Series>,
    pub memory: Series,
    /// Per physical disk (index order of the snapshot), active time %.
    pub disks: Vec<Series>,
    /// Per physical disk, read and write bytes per second.
    pub disk_read: Vec<Series>,
    pub disk_write: Vec<Series>,
    /// Per adapter (snapshot order, kept by LUID, connected or not, as `CAdapter::Update`
    /// records them): send and receive bits per second.
    pub net: Vec<NetHistory>,
    /// Per GPU adapter (kept by `GpuAdapter::key`, as `WdcGpuMonitor::UpdateHistory` keeps
    /// them).
    pub gpu: Vec<GpuHistory>,
}

#[derive(Clone, Default)]
pub struct NetHistory {
    pub luid: u64,
    pub send: Series,
    pub recv: Series,
}

/// `ATM_GPU_HISTORY`: utilization (the busiest engine), dedicated and shared memory in percent
/// of their caps, and each engine's utilization by DXCore engine index.
#[derive(Clone, Default)]
pub struct GpuHistory {
    pub key: u64,
    pub utilization: Series,
    pub dedicated: Series,
    pub shared: Series,
    pub engines: Vec<(u32, Series)>,
}

impl GpuHistory {
    pub fn engine(&self, id: u32) -> Option<&Series> {
        self.engines.iter().find(|(e, _)| *e == id).map(|(_, s)| s)
    }
}

pub struct UiData {
    pub snap: Arc<Snapshot>,
    pub processes: ProcessesView,
    pub details: Vec<Row>,
    /// The Services rows (only while the Services page shows; `services::set_all_wanted`).
    pub services: Vec<Row>,
    /// The Users rows (only while the Users page shows; `sessions::set_wanted`).
    pub users: ProcessesView,
    /// The Startup apps rows (only while the Startup apps page shows; `startup::set_wanted`).
    pub startup: ProcessesView,
    /// The App history rows (only while its page shows; `apphistory::set_wanted`).
    pub app_history: ProcessesView,
    pub history: History,
    /// False when the sample was taken while no list page was shown: `processes` and
    /// `details` are then empty (see `DataPump::set_lists_wanted`).
    pub has_views: bool,
    /// Time the model thread spent building views, microseconds.
    pub build_us: u64,
}

pub struct DataPump {
    sampler: Sampler,
    latest: Arc<Mutex<Option<Arc<UiData>>>>,
    hwnd: Arc<AtomicIsize>,
    lists: Arc<AtomicBool>,
    self_pid: u32,
}

impl DataPump {
    pub fn start(rate: RefreshRate, self_pid: u32) -> Self {
        let opts = Options { defer_gpu: true, ..Options::default() };
        let latest: Arc<Mutex<Option<Arc<UiData>>>> = Arc::new(Mutex::new(None));
        let hwnd = Arc::new(AtomicIsize::new(0));
        let lists = Arc::new(AtomicBool::new(true));
        let (l2, h2, w2) = (latest.clone(), hwnd.clone(), lists.clone());
        let mut nf: Option<NumberFormat> = None;
        let mut history = History::default();
        // Views are built on the sampler thread right after each sample (one thread fewer than a
        // separate model thread; the UI thread only swaps the Arc).
        let sampler = Sampler::start_with(Features::read(), opts, rate, move |snap| {
            let t0 = std::time::Instant::now();
            let nf = nf.get_or_insert_with(NumberFormat::from_user_locale);
            // The process tree and the list rows are only built while a list page is shown (on
            // the Performance page they were most of the memory and a third of the CPU time).
            let has_views = w2.load(Ordering::Acquire);
            let (processes, details) = if has_views { build_views(&snap, self_pid, nf) } else { (ProcessesView::default(), Vec::new()) };
            let services = if snap.all_services.is_empty() { Vec::new() } else { views::services_rows(&snap) };
            let users = if snap.sessions.is_empty() { ProcessesView::default() } else { views::users_view(&snap, nf) };
            let startup = snap.startup.as_ref().map(|s| views::startup_view(s, nf)).unwrap_or_default();
            let app_history = snap.app_history.as_ref().map(|h| views::app_history_view(h, nf, tm_data::apphistory::show_all(), tm_data::apphistory::live_only_display())).unwrap_or_default();
            record(&mut history, &snap);
            let data = UiData { snap: snap.clone(), processes, details, services, users, startup, app_history, history: history.clone(), has_views, build_us: t0.elapsed().as_micros() as u64 };
            *l2.lock().unwrap() = Some(Arc::new(data));
            let h = h2.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(Some(HWND(h as *mut _)), WM_APP_DATA, WPARAM(0), LPARAM(0));
                }
            }
        });
        DataPump { sampler, latest, hwnd, lists, self_pid }
    }

    /// Whether samples should carry the Processes and Details rows.
    pub fn set_lists_wanted(&self, on: bool) {
        self.lists.store(on, Ordering::Release);
    }

    /// `d` with its list rows built from its own snapshot, for a list page shown after
    /// samples without them.
    pub fn with_views(&self, d: &UiData) -> Arc<UiData> {
        let t0 = std::time::Instant::now();
        let (processes, details) = build_views(&d.snap, self.self_pid, &NumberFormat::from_user_locale());
        Arc::new(UiData { snap: d.snap.clone(), processes, details, services: d.services.clone(), users: d.users.clone(), startup: d.startup.clone(), app_history: d.app_history.clone(), history: d.history.clone(), has_views: true, build_us: t0.elapsed().as_micros() as u64 })
    }

    /// Where to post `WM_APP_DATA`. Data that arrived earlier is picked up by `take`.
    pub fn set_window(&self, hwnd: HWND) {
        self.hwnd.store(hwnd.0 as isize, Ordering::Release);
        // A snapshot that arrived before the window existed was not announced.
        if self.latest.lock().unwrap().is_some() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_DATA, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// The newest data, once; None if nothing new arrived since the last call.
    pub fn take(&self) -> Option<Arc<UiData>> {
        self.latest.lock().unwrap().take()
    }

    pub fn set_rate(&self, r: RefreshRate) {
        self.sampler.set_rate(r);
    }

    pub fn refresh_now(&self) {
        self.sampler.sample_now();
    }
}

fn build_views(snap: &Snapshot, self_pid: u32, nf: &NumberFormat) -> (ProcessesView, Vec<Row>) {
    let tree = views::build_tree(snap, self_pid);
    (views::processes_view(snap, &tree, nf), views::details_rows(snap, nf))
}

fn record(h: &mut History, s: &Snapshot) {
    h.cpu.push(s.cpu.utilization);
    h.cpu_kernel.push(s.cpu.kernel);
    h.per_cpu.resize(s.cpu.per_cpu.len(), Series::default());
    h.per_cpu_kernel.resize(s.cpu.per_cpu.len(), Series::default());
    for (i, (_, busy, kernel, _)) in s.cpu.per_cpu.iter().enumerate() {
        h.per_cpu[i].push(*busy);
        h.per_cpu_kernel[i].push(*kernel);
    }
    h.per_node.resize(s.cpu.per_node.len(), Series::default());
    h.per_node_kernel.resize(s.cpu.per_node.len(), Series::default());
    for (i, (_, busy, kernel, _)) in s.cpu.per_node.iter().enumerate() {
        h.per_node[i].push(*busy);
        h.per_node_kernel[i].push(*kernel);
    }
    let m = &s.memory;
    h.memory.push(if m.total > 0 { m.in_use as f64 * 100.0 / m.total as f64 } else { 0.0 });
    h.disks.resize(s.disks.len(), Series::default());
    h.disk_read.resize(s.disks.len(), Series::default());
    h.disk_write.resize(s.disks.len(), Series::default());
    for (i, d) in s.disks.iter().enumerate() {
        h.disks[i].push(d.active_time);
        h.disk_read[i].push(d.read_bps);
        h.disk_write[i].push(d.write_bps);
    }
    let mut old = std::mem::take(&mut h.net);
    h.net = s
        .network
        .adapters
        .iter()
        .map(|a| {
            let mut n = old.iter().position(|x| x.luid == a.luid).map(|k| old.swap_remove(k)).unwrap_or(NetHistory { luid: a.luid, ..Default::default() });
            n.send.push(a.send_bps);
            n.recv.push(a.receive_bps);
            n
        })
        .collect();
    // UpdateHistory: memory as a share of its cap (0 without one), each clamped to 0-100.
    let mut old = std::mem::take(&mut h.gpu);
    h.gpu = s
        .gpu
        .adapters
        .iter()
        .map(|a| {
            let mut g = old.iter().position(|x| x.key == a.key()).map(|k| old.swap_remove(k)).unwrap_or(GpuHistory { key: a.key(), ..Default::default() });
            let share = |used: u64, cap: u64| if cap > 0 { (used as f64 / cap as f64 * 100.0).clamp(0.0, 100.0) } else { 0.0 };
            g.utilization.push(a.utilization);
            g.dedicated.push(share(a.dedicated_used, a.dedicated_cap()));
            g.shared.push(share(a.shared_used, a.shared_system));
            for e in &a.engines {
                match g.engines.iter_mut().find(|(id, _)| *id == e.id) {
                    Some((_, series)) => series.push(e.utilization),
                    None => {
                        let mut series = Series::default();
                        series.push(e.utilization);
                        g.engines.push((e.id, series));
                    }
                }
            }
            g
        })
        .collect();
}
