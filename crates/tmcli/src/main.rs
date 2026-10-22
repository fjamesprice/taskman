//! tmcli: prints the clone's Processes, Details and Performance numbers as JSON.
//!
//! ```text
//! tmcli [show] [--rate high|normal|low] [--samples N] [--self-pid PID] [--tab processes|details|performance|raw]...
//! tmcli serve [--self-pid PID]      one JSON line per "sample" line on stdin ("quit" ends)
//! tmcli bench [--rate R] [--seconds S]  sampling cost on the background thread
//! tmcli run [--rate R] [--seconds S]    sampler + view building, no output (perf workload)
//! tmcli features                    WIL feature states and the CPU path they select
//! ```

use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::time::{Duration, Instant};
use tm_data::{Collector, Features, Options, Snapshot};
use tm_model::views;
use tm_model::NumberFormat;
use tm_settings::RefreshRate;

struct Args {
    cmd: String,
    rate: RefreshRate,
    samples: u32,
    self_pid: u32,
    tabs: Vec<String>,
    seconds: u64,
    features: Vec<(u32, bool)>,
    opts: Options,
    pretty: bool,
}

fn parse_args() -> Args {
    let mut a = Args {
        cmd: "show".into(),
        rate: tm_settings::Settings::load_or_default().refresh_rate(),
        samples: 2,
        self_pid: std::process::id(),
        tabs: Vec::new(),
        seconds: 30,
        features: Vec::new(),
        opts: Options::default(),
        pretty: true,
    };
    let mut it = std::env::args().skip(1).peekable();
    if let Some(c) = it.peek() {
        if !c.starts_with('-') {
            a.cmd = it.next().unwrap();
        }
    }
    while let Some(x) = it.next() {
        match x.as_str() {
            "--rate" => a.rate = it.next().and_then(|v| RefreshRate::parse(&v)).unwrap_or(a.rate),
            "--samples" => a.samples = it.next().and_then(|v| v.parse().ok()).unwrap_or(2).max(1),
            "--self-pid" => a.self_pid = it.next().and_then(|v| v.parse().ok()).unwrap_or(a.self_pid),
            "--tab" => a.tabs.extend(it.next()),
            "--seconds" => a.seconds = it.next().and_then(|v| v.parse().ok()).unwrap_or(30),
            "--feature" => {
                if let Some((id, on)) = it.next().and_then(|v| v.split_once('=').map(|(i, o)| (i.to_string(), o.to_string()))) {
                    if let Ok(id) = id.parse() {
                        a.features.push((id, on == "on" || on == "1" || on == "enabled"));
                    }
                }
            }
            "--no-gpu" => a.opts.gpu = false,
            "--no-network" => a.opts.network = false,
            "--no-static" => a.opts.static_info = false,
            "--no-windows" => a.opts.windows = false,
            "--minimal" => {
                // Default-visible columns only (Processes + Details defaults); the cost model
                // for `tm-parity perf`.
                a.opts.gpu = false;
                a.opts.dynamic_info = false;
            }
            "--compact" => a.pretty = false,
            "-h" | "--help" => {
                eprintln!("{}", include_str!("usage.txt"));
                std::process::exit(0);
            }
            other => {
                eprintln!("tmcli: unknown argument {other}");
                std::process::exit(2);
            }
        }
    }
    if a.tabs.is_empty() {
        a.tabs = vec!["processes".into(), "details".into(), "performance".into()];
    }
    a
}

fn performance(s: &Snapshot) -> Value {
    let m = &s.memory;
    let gb = |b: u64| b as f64 / 1073741824.0;
    json!({
        "cpu": {
            "utilization": s.cpu.utilization,
            "utilization_text": format!("{}%", s.cpu.utilization.round() as i64),
            "kernel": s.cpu.kernel,
            "speed_ghz": s.cpu.speed_ghz,
            "speed_text": format!("{:.2} GHz", s.cpu.speed_ghz),
            "processes": s.cpu.process_count,
            "threads": s.cpu.thread_count,
            "handles": s.cpu.handle_count,
            "uptime_100ns": s.cpu.uptime_100ns,
            "processor_utility": s.cpu.processor_utility,
            "dpc_isr_pct": s.cpu.dpc_isr_pct,
            "logical_processors": s.logical_processors,
            "per_cpu": s.cpu.per_cpu,
        },
        "memory": {
            "in_use_gb": gb(m.in_use),
            "available_gb": gb(m.available),
            "available_original_gb": gb(m.available_original),
            "committed_gb": gb(m.committed),
            "commit_limit_gb": gb(m.commit_limit),
            "cached_gb": gb(m.cached),
            "paged_pool_gb": gb(m.paged_pool),
            "nonpaged_pool_gb": gb(m.nonpaged_pool),
            "compressed_gb": gb(m.compressed_in_use),
            "in_use_rate": m.in_use_rate,
            "memory_load": m.memory_load,
            "speed_mts": m.ram_speed,
            "slots_used": m.slots_used,
            "total_slots": m.total_slots,
            "form_factor": m.form_factor,
            "hardware_reserved_mb": m.hardware_reserved as f64 / 1048576.0,
            "raw": m,
        },
        "disks": s.disks,
        "network": s.network,
        "gpu": s.gpu,
    })
}

fn render(s: &Snapshot, a: &Args, nf: &NumberFormat) -> Value {
    let mut out = json!({
        "seq": s.seq,
        "time": s.time,
        "elapsed": s.elapsed,
        "rum_div_s": s.rum_div_s,
        "rum_elapsed_s": s.rum_elapsed_s,
        "features": s.features,
        "is_admin": s.is_admin,
        "logical_processors": s.logical_processors,
        "collect_cpu_ms": s.collect_cpu_100ns as f64 / 1e4,
        "collect_wall_ms": s.collect_wall_us as f64 / 1e3,
        "phases_us": s.phases_us,
    });
    for t in &a.tabs {
        match t.as_str() {
            "processes" => {
                let tree = views::build_tree(s, a.self_pid);
                out["processes"] = serde_json::to_value(views::processes_view(s, &tree, nf)).unwrap();
            }
            "details" => out["details"] = serde_json::to_value(views::details_rows(s, nf)).unwrap(),
            "performance" => out["performance"] = performance(s),
            "raw" => out["raw"] = serde_json::to_value(s).unwrap(),
            _ => {}
        }
    }
    out
}

fn print(v: &Value, pretty: bool) {
    let mut so = std::io::stdout().lock();
    if pretty {
        serde_json::to_writer_pretty(&mut so, v).unwrap();
    } else {
        serde_json::to_writer(&mut so, v).unwrap();
    }
    let _ = writeln!(so);
    let _ = so.flush();
}

fn features(a: &Args) -> Features {
    if a.features.is_empty() {
        Features::read()
    } else {
        Features::with_overrides(&a.features)
    }
}

fn main() {
    let a = parse_args();
    let nf = NumberFormat::from_user_locale();
    match a.cmd.as_str() {
        "features" => {
            let f = features(&a);
            print(&json!({ "features": f, "cpu_path": if f.new_cpu_path.enabled { "ComputeUtilization" } else { "CpuDataSource" } }), true);
        }
        "show" => {
            let mut c = Collector::new(features(&a), a.opts);
            let iv = a.rate.interval().unwrap_or(Duration::from_secs(1));
            let mut last = c.sample();
            for _ in 1..a.samples {
                std::thread::sleep(iv.saturating_sub(Duration::from_micros(last.collect_wall_us)));
                last = c.sample();
            }
            print(&render(&last, &a, &nf), a.pretty);
        }
        "serve" => {
            // The harness writes "sample" at the real Task Manager's refresh tick and reads one
            // JSON line back. Collector creation happens before "ready" so startup cost is
            // outside the timed path.
            let mut c = Collector::new(features(&a), a.opts);
            println!("{}", json!({ "ready": true, "pid": std::process::id() }));
            let _ = std::io::stdout().flush();
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                let Ok(line) = line else { break };
                let cmd = line.trim();
                if cmd == "quit" {
                    break;
                }
                if cmd.starts_with("sample") {
                    let t0 = Instant::now();
                    let s = c.sample();
                    let mut v = if cmd == "sample-silent" { json!({ "seq": s.seq }) } else { render(&s, &a, &nf) };
                    v["latency_ms"] = json!(t0.elapsed().as_secs_f64() * 1e3);
                    print(&v, false);
                }
            }
        }
        "run" => {
            // Steady-state workload for `tm-parity perf`: the sampler thread at the refresh
            // rate, and the default Processes and Details views built from every snapshot,
            // the way the UI will consume them. Prints nothing.
            let (sampler, rx) = tm_data::Sampler::start(features(&a), a.opts, a.rate);
            let t0 = Instant::now();
            while t0.elapsed() < Duration::from_secs(a.seconds) {
                if let Ok(s) = rx.recv_timeout(Duration::from_millis(500)) {
                    let tree = views::build_tree(&s, a.self_pid);
                    let pv = views::processes_view(&s, &tree, &nf);
                    let dv = views::details_rows(&s, &nf);
                    std::hint::black_box((pv, dv));
                }
            }
            drop(sampler);
        }
        "bench" => {
            let (sampler, rx) = tm_data::Sampler::start(features(&a), a.opts, a.rate);
            let t0 = Instant::now();
            let mut n = 0u64;
            let (mut cpu, mut wall) = (0i64, 0u64);
            let mut phases: std::collections::BTreeMap<String, u64> = Default::default();
            while t0.elapsed() < Duration::from_secs(a.seconds) {
                if let Ok(s) = rx.recv_timeout(Duration::from_millis(500)) {
                    n += 1;
                    if n > 1 {
                        cpu += s.collect_cpu_100ns;
                        wall += s.collect_wall_us;
                        for (name, v) in &s.phases_us {
                            *phases.entry(name.to_string()).or_insert(0u64) += *v as u64;
                        }
                    }
                }
            }
            drop(sampler);
            let k = (n.saturating_sub(1)).max(1) as f64;
            let ph: serde_json::Map<String, Value> = phases.iter().map(|(name, v)| (name.clone(), json!(*v as f64 / 1e3 / k))).collect();
            print(&json!({ "samples": n, "avg_collect_cpu_ms": cpu as f64 / 1e4 / k, "avg_collect_wall_ms": wall as f64 / 1e3 / k, "avg_phase_ms": ph }), true);
        }
        other => {
            eprintln!("tmcli: unknown command {other}");
            std::process::exit(2);
        }
    }
}
