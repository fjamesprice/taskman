//! Live data for the UI: tm-data's Sampler on its own thread, and a model thread that turns
//! each snapshot into ready-to-draw rows (tree, formatted cells, history rings) and posts a
//! window message. The UI thread only swaps an `Arc` and redraws, so a slow refresh never
//! blocks input or painting.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicIsize, Ordering};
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
    pub memory: Series,
    /// Per physical disk (index order of the snapshot), active time %.
    pub disks: Vec<Series>,
    /// Per connected adapter (snapshot order), send + receive bits per second.
    pub adapters: Vec<Series>,
    pub gpus: Vec<Series>,
}

pub struct UiData {
    pub snap: Arc<Snapshot>,
    pub processes: ProcessesView,
    pub details: Vec<Row>,
    pub history: History,
    /// Time the model thread spent building views, microseconds.
    pub build_us: u64,
}

pub struct DataPump {
    sampler: Sampler,
    latest: Arc<Mutex<Option<Arc<UiData>>>>,
    hwnd: Arc<AtomicIsize>,
}

impl DataPump {
    pub fn start(rate: RefreshRate, self_pid: u32) -> Self {
        let opts = Options { defer_gpu: true, ..Options::default() };
        let latest: Arc<Mutex<Option<Arc<UiData>>>> = Arc::new(Mutex::new(None));
        let hwnd = Arc::new(AtomicIsize::new(0));
        let (l2, h2) = (latest.clone(), hwnd.clone());
        let mut nf: Option<NumberFormat> = None;
        let mut history = History::default();
        // Views are built on the sampler thread right after each sample (one thread fewer than a
        // separate model thread; the UI thread only swaps the Arc).
        let sampler = Sampler::start_with(Features::read(), opts, rate, move |snap| {
            let t0 = std::time::Instant::now();
            let nf = nf.get_or_insert_with(NumberFormat::from_user_locale);
            let tree = views::build_tree(&snap, self_pid);
            let processes = views::processes_view(&snap, &tree, nf);
            let details = views::details_rows(&snap, nf);
            record(&mut history, &snap);
            let data = UiData { snap: snap.clone(), processes, details, history: history.clone(), build_us: t0.elapsed().as_micros() as u64 };
            *l2.lock().unwrap() = Some(Arc::new(data));
            let h = h2.load(Ordering::Acquire);
            if h != 0 {
                unsafe {
                    let _ = PostMessageW(Some(HWND(h as *mut _)), WM_APP_DATA, WPARAM(0), LPARAM(0));
                }
            }
        });
        DataPump { sampler, latest, hwnd }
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

fn record(h: &mut History, s: &Snapshot) {
    h.cpu.push(s.cpu.utilization);
    h.cpu_kernel.push(s.cpu.kernel);
    h.per_cpu.resize(s.cpu.per_cpu.len(), Series::default());
    h.per_cpu_kernel.resize(s.cpu.per_cpu.len(), Series::default());
    for (i, (_, busy, kernel, _)) in s.cpu.per_cpu.iter().enumerate() {
        h.per_cpu[i].push(*busy);
        h.per_cpu_kernel[i].push(*kernel);
    }
    let m = &s.memory;
    h.memory.push(if m.total > 0 { m.in_use as f64 * 100.0 / m.total as f64 } else { 0.0 });
    h.disks.resize(s.disks.len(), Series::default());
    for (i, d) in s.disks.iter().enumerate() {
        h.disks[i].push(d.active_time);
    }
    let adapters: Vec<_> = s.network.adapters.iter().filter(|a| a.connected).collect();
    h.adapters.resize(adapters.len(), Series::default());
    for (i, a) in adapters.iter().enumerate() {
        h.adapters[i].push((a.send_bps + a.receive_bps) * 8.0);
    }
    h.gpus.resize(s.gpu.adapters.len(), Series::default());
    for (i, g) in s.gpu.adapters.iter().enumerate() {
        h.gpus[i].push(g.utilization);
    }
}
