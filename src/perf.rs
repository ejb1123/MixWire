//! Non-RT performance probes: thread scheduling policy, CPU usage, memory lock.

use std::time::Instant;

#[derive(Debug, Clone, serde::Serialize)]
pub struct ThreadSched {
    pub comm: String,
    pub policy: String,
    pub rt_prio: u32,
}

/// Scheduling policy of every thread in this process, read from /proc.
#[cfg(not(target_os = "linux"))]
pub fn thread_sched() -> Vec<ThreadSched> {
    Vec::new()
}
#[cfg(target_os = "linux")]
pub fn thread_sched() -> Vec<ThreadSched> {
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir("/proc/self/task") else {
        return out;
    };
    for ent in rd.flatten() {
        let Ok(stat) = std::fs::read_to_string(ent.path().join("stat")) else {
            continue;
        };
        // comm may contain spaces; it is bracketed by the first '(' and last ')'.
        let (Some(l), Some(r)) = (stat.find('('), stat.rfind(')')) else {
            continue;
        };
        let comm = stat[l + 1..r].to_string();
        let rest: Vec<&str> = stat[r + 1..].split_whitespace().collect();
        // Fields after comm: state is index 0 (field 3). rt_priority is field 40,
        // policy is field 41 -> indices 37 and 38 here.
        let rt_prio = rest.get(37).and_then(|s| s.parse().ok()).unwrap_or(0);
        let policy = match rest.get(38).and_then(|s| s.parse::<u32>().ok()) {
            Some(0) => "OTHER",
            Some(1) => "FIFO",
            Some(2) => "RR",
            Some(3) => "BATCH",
            Some(5) => "IDLE",
            Some(6) => "DEADLINE",
            _ => "?",
        }
        .to_string();
        out.push(ThreadSched {
            comm,
            policy,
            rt_prio,
        });
    }
    out.sort_by(|a, b| b.rt_prio.cmp(&a.rt_prio).then(a.comm.cmp(&b.comm)));
    out
}

/// Summary of the real-time situation for display: "data-loop.0 RR/20" or "no RT thread".
#[cfg(not(target_os = "linux"))]
pub fn rt_summary() -> String {
    if cfg!(windows) {
        "WASAPI"
    } else {
        "Core Audio"
    }
    .into()
}
#[cfg(target_os = "linux")]
pub fn rt_summary() -> String {
    let rt: Vec<String> = thread_sched()
        .into_iter()
        .filter(|t| t.policy == "FIFO" || t.policy == "RR")
        .map(|t| format!("{} {}/{}", t.comm, t.policy, t.rt_prio))
        .collect();
    if rt.is_empty() {
        "NO RT THREAD (rtkit denied?)".into()
    } else {
        rt.join(", ")
    }
}

/// Process CPU usage sampler.
pub struct CpuSampler {
    last_ticks: u64,
    last_at: Instant,
    ticks_per_sec: f64,
    pub percent: f64,
}

impl CpuSampler {
    pub fn new() -> Self {
        #[cfg(not(target_os = "linux"))]
        let tps = 1_000_000;
        #[cfg(target_os = "linux")]
        let tps = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        Self {
            last_ticks: read_cpu_ticks().unwrap_or(0),
            last_at: Instant::now(),
            ticks_per_sec: if tps > 0 { tps as f64 } else { 100.0 },
            percent: 0.0,
        }
    }

    pub fn sample(&mut self) -> f64 {
        let now = Instant::now();
        let dt = now.duration_since(self.last_at).as_secs_f64();
        if dt < 0.5 {
            return self.percent;
        }
        if let Some(t) = read_cpu_ticks() {
            let dticks = t.saturating_sub(self.last_ticks) as f64;
            self.percent = 100.0 * (dticks / self.ticks_per_sec) / dt;
            self.last_ticks = t;
            self.last_at = now;
        }
        self.percent
    }
}

#[cfg(not(target_os = "linux"))]
fn read_cpu_ticks() -> Option<u64> {
    static START: std::sync::OnceLock<cpu_time::ProcessTime> = std::sync::OnceLock::new();
    Some(
        START
            .get_or_init(cpu_time::ProcessTime::now)
            .elapsed()
            .as_micros() as u64,
    )
}
#[cfg(target_os = "linux")]
fn read_cpu_ticks() -> Option<u64> {
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let r = stat.rfind(')')?;
    let rest: Vec<&str> = stat[r + 1..].split_whitespace().collect();
    // utime = field 14, stime = field 15 -> indices 11, 12 after comm.
    let u: u64 = rest.get(11)?.parse().ok()?;
    let s: u64 = rest.get(12)?.parse().ok()?;
    Some(u + s)
}

/// Lock all current and future pages so the RT path never page-faults.
/// Returns false if RLIMIT_MEMLOCK is too small (default 8 MB is usually too small).
#[cfg(target_os = "linux")]
pub fn lock_memory() -> bool {
    unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) == 0 }
}

#[cfg(not(target_os = "linux"))]
pub fn memlock_limit_kb() -> Option<u64> {
    None
}
#[cfg(target_os = "linux")]
pub fn memlock_limit_kb() -> Option<u64> {
    let mut rl = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    let r = unsafe { libc::getrlimit(libc::RLIMIT_MEMLOCK, &mut rl) };
    (r == 0).then_some(if rl.rlim_cur == libc::RLIM_INFINITY {
        u64::MAX
    } else {
        rl.rlim_cur / 1024
    })
}

#[cfg(not(target_os = "linux"))]
pub fn rtprio_limit() -> Option<u64> {
    None
}
#[cfg(target_os = "linux")]
pub fn rtprio_limit() -> Option<u64> {
    let mut rl = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    let r = unsafe { libc::getrlimit(libc::RLIMIT_RTPRIO, &mut rl) };
    (r == 0).then_some(rl.rlim_cur)
}
