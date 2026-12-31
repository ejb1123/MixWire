#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
mod config;
#[cfg(target_os = "linux")]
mod desktop;
#[cfg(not(target_os = "linux"))]
#[path = "native_desktop.rs"]
mod desktop;
mod dsp;
mod effects;
mod engine;
mod gui;
mod icon;
mod layout;
mod perf;
#[cfg(target_os = "linux")]
mod policy;
mod service;
mod session;
mod shared;
mod ui;
#[cfg(target_os = "linux")]
mod unity;
#[cfg(not(target_os = "linux"))]
mod unity {
    pub use crate::gain_policy::Policy;
}
mod gain_policy;

use anyhow::{Context, Result};
use clap::Parser;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use config::Config;
use shared::Shared;

/// MixWire — desktop audio mixer + mic processor with built-in RT performance instrumentation.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Cli {
    /// Override the per-user config file.
    #[arg(short, long)]
    config: Option<PathBuf>,

    /// Run the background audio service without a window.
    #[arg(long,conflicts_with_all=["headless","tui","control"])]
    engine: bool,
    /// Control the running engine from the terminal or desktop shortcuts.
    #[arg(long, value_enum)]
    control: Option<service::Action>,

    /// Run without any UI and print a performance report on exit.
    #[arg(long)]
    headless: bool,

    /// Use the terminal UI instead of the native window.
    #[arg(long)]
    tui: bool,

    /// With --headless: run for this many seconds, then exit.
    #[arg(long, default_value_t = 30)]
    duration: u64,

    /// With --headless: also write the report as JSON to this file.
    #[arg(long)]
    json: Option<PathBuf>,

    /// Print the default config as TOML and exit.
    #[arg(long)]
    print_default_config: bool,
}

#[derive(serde::Serialize)]
struct Report {
    rate: u32,
    quantum_requested: u32,
    duration_s: u64,
    cpu_percent: f64,
    memory_locked: bool,
    memlock_limit_kb: Option<u64>,
    rtprio_limit: Option<u64>,
    threads: Vec<perf::ThreadSched>,
    streams: Vec<StreamReport>,
    errors: Vec<String>,
}

#[derive(serde::Serialize)]
struct StreamReport {
    name: String,
    node: String,
    state: String,
    budget_us: f64,
    max_percent_of_budget: f64,
    #[serde(flatten)]
    perf: shared::PerfSnapshot,
}

fn main() -> Result<()> {
    #[cfg(all(windows, not(debug_assertions)))]
    if std::env::args_os().len() > 1 {
        #[link(name = "kernel32")]
        extern "system" {
            fn AttachConsole(pid: u32) -> i32;
        }
        // GUI builds have no console when opened from Explorer.
        unsafe {
            AttachConsole(u32::MAX);
        }
    }
    let cli = Cli::parse();
    if cli.print_default_config {
        print!("{}", toml::to_string_pretty(&Config::default())?);
        return Ok(());
    }
    if let Some(action) = cli.control {
        return service::control(action);
    }
    let cfg = Config::load(cli.config.as_deref())?;
    let shared = Shared::new(&cfg);
    let config_path = cli
        .config
        .clone()
        .or_else(Config::default_path)
        .context("cannot locate mixer configuration")?;
    let session_path = config_path.with_extension("session.json");
    shared
        .load_session(&session_path)
        .with_context(|| format!("reading {}", session_path.display()))?;

    if !cli.engine && !cli.headless && !cli.tui {
        service::ensure_running(cli.config.as_deref())?;
        let Some(_lock) = service::window_lock()? else {
            return Ok(());
        };
        let client = service::Client::open(&shared)?;
        return gui::run(shared, client, config_path, session_path);
    }
    let (listener, _lock) = service::bind()?;
    let listener = cli.engine.then_some(listener);
    let (tx, rx) = engine::channel::<engine::Command>();
    let engine_shared = shared.clone();
    let engine_cfg = cfg.clone();
    let engine = std::thread::Builder::new()
        .name("audio-main".into())
        .spawn(move || engine::run(engine_cfg, engine_shared, rx))
        .context("spawning engine thread")?;

    let ui_result = if cli.headless {
        headless(&cfg, &shared, cli.duration, cli.json.as_deref())
    } else if cli.tui {
        ui::run(shared.clone())
    } else {
        service::serve(
            listener.unwrap(),
            shared.clone(),
            tx.clone(),
            &session_path,
            &engine,
        )
    };

    let _ = tx.send(engine::Command::Quit);
    match engine.join() {
        Ok(r) => r.context("engine")?,
        Err(_) => anyhow::bail!("engine thread panicked"),
    }
    ui_result
}

fn headless(
    cfg: &Config,
    shared: &Arc<Shared>,
    duration: u64,
    json: Option<&std::path::Path>,
) -> Result<()> {
    let mut cpu = perf::CpuSampler::new();
    eprintln!("MixWire headless: running {duration}s. Play audio into the MixWire sinks / talk into the mic.");
    // Let streams settle before counting.
    std::thread::sleep(Duration::from_secs(2));
    shared.reset_perf();
    cpu.sample();
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(duration) {
        std::thread::sleep(Duration::from_millis(500));
        cpu.sample();
    }
    let report = build_report(cfg, shared, duration, cpu.percent);
    print_report(&report);
    if let Some(p) = json {
        std::fs::write(p, serde_json::to_string_pretty(&report)?)
            .with_context(|| format!("writing {}", p.display()))?;
        eprintln!("wrote {}", p.display());
    }
    Ok(())
}

fn build_report(cfg: &Config, shared: &Arc<Shared>, duration: u64, cpu_percent: f64) -> Report {
    let rate = cfg.rate as f64;
    let streams = shared
        .all_channels()
        .iter()
        .map(|c| {
            let p = c.perf.snapshot();
            let budget_us = if p.frames_per_call == 0 {
                0.0
            } else {
                p.frames_per_call as f64 / rate * 1e6
            };
            StreamReport {
                name: c.name.clone(),
                node: c.node_name.clone(),
                state: c.state(),
                budget_us,
                max_percent_of_budget: if budget_us == 0.0 {
                    0.0
                } else {
                    100.0 * p.max_us / budget_us
                },
                perf: p,
            }
        })
        .collect();
    Report {
        rate: cfg.rate,
        quantum_requested: cfg.quantum,
        duration_s: duration,
        cpu_percent,
        memory_locked: shared.mlocked.load(std::sync::atomic::Ordering::Relaxed),
        memlock_limit_kb: perf::memlock_limit_kb(),
        rtprio_limit: perf::rtprio_limit(),
        threads: perf::thread_sched(),
        streams,
        errors: shared.errors.lock().map(|v| v.clone()).unwrap_or_default(),
    }
}

fn print_report(r: &Report) {
    println!(
        "rate {} Hz, requested quantum {}, {} s, CPU {:.2}%, mlock {}",
        r.rate,
        r.quantum_requested,
        r.duration_s,
        r.cpu_percent,
        if r.memory_locked { "yes" } else { "NO" }
    );
    println!(
        "limits: RLIMIT_RTPRIO={:?} RLIMIT_MEMLOCK={:?} kB",
        r.rtprio_limit, r.memlock_limit_kb
    );
    for t in &r.threads {
        if t.policy == "FIFO" || t.policy == "RR" {
            println!("RT thread: {} {}/{}", t.comm, t.policy, t.rt_prio);
        }
    }
    if cfg!(target_os = "linux")
        && !r
            .threads
            .iter()
            .any(|t| t.policy == "FIFO" || t.policy == "RR")
    {
        println!("WARNING: no real-time thread. rtkit denied or module-rt not loaded.");
    }
    println!(
        "{:<10} {:>8} {:>9} {:>9} {:>10} {:>7} {:>7} {:>6} {:>5} {:>5}  state",
        "stream", "calls", "avg µs", "max µs", "budget µs", "max %", "frames", "under", "over", ""
    );
    for s in &r.streams {
        println!(
            "{:<10} {:>8} {:>9.1} {:>9.1} {:>10.0} {:>7.1} {:>7} {:>6} {:>5} {:>5}  {}",
            s.name,
            s.perf.calls,
            s.perf.avg_us,
            s.perf.max_us,
            s.budget_us,
            s.max_percent_of_budget,
            s.perf.frames_per_call,
            s.perf.underruns,
            s.perf.overruns,
            "",
            s.state
        );
    }
    for e in &r.errors {
        println!("error: {e}");
    }
}
