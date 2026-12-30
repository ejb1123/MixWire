//! State shared between the PipeWire real-time thread and the UI thread.
//! Everything the RT thread touches is lock-free (atomics + SPSC rings).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::dsp::db_to_lin;

/// f32 stored as bits in an AtomicU32.
pub struct AtomicF32(AtomicU32);

impl AtomicF32 {
    pub fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    #[inline]
    pub fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Relaxed))
    }
    #[inline]
    pub fn store(&self, v: f32) {
        self.0.store(v.to_bits(), Relaxed)
    }
    #[inline]
    pub fn swap(&self, v: f32) -> f32 {
        f32::from_bits(self.0.swap(v.to_bits(), Relaxed))
    }
    /// Lock-free max for non-negative floats (their bit order equals numeric order).
    #[inline]
    pub fn fetch_max_nonneg(&self, v: f32) {
        self.0.fetch_max(v.max(0.0).to_bits(), Relaxed);
    }
}

/// Per-stream performance counters, updated from the RT callback.
#[derive(Default)]
pub struct StreamPerf {
    pub calls: AtomicU64,
    pub total_ns: AtomicU64,
    pub max_ns: AtomicU64,
    pub frames: AtomicU64,
    pub last_frames: AtomicU32,
    pub underruns: AtomicU64,
    pub overruns: AtomicU64,
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct PerfSnapshot {
    pub calls: u64,
    pub avg_us: f64,
    pub max_us: f64,
    pub frames_per_call: u32,
    pub underruns: u64,
    pub overruns: u64,
}

impl StreamPerf {
    #[inline]
    pub fn record(&self, elapsed_ns: u64, frames: u32) {
        self.calls.fetch_add(1, Relaxed);
        self.total_ns.fetch_add(elapsed_ns, Relaxed);
        self.max_ns.fetch_max(elapsed_ns, Relaxed);
        self.frames.fetch_add(frames as u64, Relaxed);
        self.last_frames.store(frames, Relaxed);
    }

    pub fn snapshot(&self) -> PerfSnapshot {
        let calls = self.calls.load(Relaxed);
        let total = self.total_ns.load(Relaxed);
        PerfSnapshot {
            calls,
            avg_us: if calls == 0 {
                0.0
            } else {
                total as f64 / calls as f64 / 1000.0
            },
            max_us: self.max_ns.load(Relaxed) as f64 / 1000.0,
            frames_per_call: self.last_frames.load(Relaxed),
            underruns: self.underruns.load(Relaxed),
            overruns: self.overruns.load(Relaxed),
        }
    }

    pub fn reset(&self) {
        self.calls.store(0, Relaxed);
        self.total_ns.store(0, Relaxed);
        self.max_ns.store(0, Relaxed);
        self.frames.store(0, Relaxed);
        self.underruns.store(0, Relaxed);
        self.overruns.store(0, Relaxed);
    }
}

/// One mixer strip: a bus, the master, or a mic leg.
pub struct Channel {
    pub port: crate::layout::Port,
    pub name: String,
    pub node_name: String,
    pub gain_db: AtomicF32,
    pub muted: AtomicBool,
    pub desktop_mute: AtomicBool,
    pub fx: crate::effects::Controls,
    pub position: Mutex<Option<[f32; 2]>>,
    /// Block peak, max-accumulated by RT, swapped to 0 by the UI.
    pub peak: AtomicF32,
    pub perf: StreamPerf,
    /// Last time the RT side saw data on this channel (ns since Shared::start).
    pub last_active_ns: AtomicU64,
    /// PipeWire stream state, written from the main-loop thread (not RT).
    pub state: Mutex<String>,
    /// PipeWire global id of this stream's node (0 until connected).
    pub node_id: AtomicU32,
}

impl Channel {
    pub fn new(port: crate::layout::Port) -> Arc<Self> {
        Arc::new(Self {
            name: port.name.clone(),
            node_name: port.id.clone(),
            port,
            gain_db: AtomicF32::new(0.0),
            muted: AtomicBool::new(false),
            desktop_mute: AtomicBool::new(false),
            fx: Default::default(),
            position: Mutex::new(None),
            peak: AtomicF32::new(0.0),
            perf: StreamPerf::default(),
            last_active_ns: AtomicU64::new(0),
            state: Mutex::new("init".into()),
            node_id: AtomicU32::new(0),
        })
    }

    #[inline]
    pub fn gain_lin(&self) -> f32 {
        if self.muted.load(Relaxed) || self.desktop_mute.load(Relaxed) {
            0.0
        } else {
            db_to_lin(self.gain_db.load())
        }
    }

    #[inline]
    pub fn touch(&self, now_ns: u64) {
        self.last_active_ns.store(now_ns, Relaxed);
    }

    #[inline]
    pub fn active_within(&self, now_ns: u64, window_ns: u64) -> bool {
        let last = self.last_active_ns.load(Relaxed);
        last != 0 && now_ns.saturating_sub(last) < window_ns
    }

    pub fn set_state(&self, s: String) {
        if let Ok(mut g) = self.state.lock() {
            *g = s;
        }
    }

    pub fn state(&self) -> String {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

/// A PipeWire node seen in the registry (written by the main-loop thread, read by the UI).
#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct NodeInfo {
    pub id: u32,
    pub serial: String,
    pub name: String,
    pub description: String,
    pub media_class: String,
    pub app_name: String,
}

impl NodeInfo {
    pub fn default_direction(&self) -> Option<&'static str> {
        match self.media_class.as_str() {
            "Audio/Sink" => Some("sink"),
            "Audio/Source" | "Audio/Source/Virtual" => Some("source"),
            _ => None,
        }
    }
    pub fn is_ours(&self) -> bool {
        self.name.starts_with("voicemeter.")
    }
    /// Best human label: app name for streams, description for devices.
    pub fn label(&self) -> &str {
        if self.media_class.starts_with("Stream/") && !self.app_name.is_empty() {
            &self.app_name
        } else if !self.description.is_empty() {
            &self.description
        } else {
            &self.name
        }
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct LinkInfo {
    pub output_node: u32,
    pub input_node: u32,
}

pub struct Shared {
    pub start: Instant,
    pub graph: Mutex<crate::layout::Graph>,
    pub gate_open: AtomicBool,
    pub mic_mute: AtomicBool,
    pub talk_blocked: AtomicBool,
    pub ptt: AtomicBool,
    pub unity: Mutex<crate::unity::Policy>,
    pub unity_status: Mutex<BTreeMap<String, String>>,
    pub shortcuts: AtomicBool,
    pub shortcut_status: Mutex<String>,
    pub gain_reduction_db: AtomicF32,
    /// Mic monitoring (sidetone): processed mic mixed into the master output.
    pub monitor_gain_db: AtomicF32,
    /// Preferred mixer strip width in UI points. Zero fits the window.
    pub strip_width: AtomicU32,
    pub rate: u32,
    pub mlocked: AtomicBool,
    pub errors: Mutex<Vec<String>>,
    /// Registry mirror for the routing UI. Non-RT only.
    pub routes: Mutex<BTreeMap<String, String>>,
    pub mic_policy: Mutex<Option<String>>,
    pub defaults: Mutex<BTreeMap<&'static str, String>>,
    pub nodes: Mutex<BTreeMap<u32, NodeInfo>>,
    pub links: Mutex<BTreeMap<u32, LinkInfo>>,
}

impl Shared {
    pub fn new(cfg: &crate::config::Config) -> Arc<Self> {
        let graph =
            crate::layout::Graph::build(&crate::layout::Layout::starter(cfg), &Default::default());
        Arc::new(Self {
            start: Instant::now(),
            graph: Mutex::new(graph),
            gate_open: AtomicBool::new(false),
            mic_mute: AtomicBool::new(false),
            talk_blocked: AtomicBool::new(false),
            ptt: AtomicBool::new(false),
            unity: Default::default(),
            unity_status: Default::default(),
            shortcuts: AtomicBool::new(false),
            shortcut_status: Mutex::new(String::new()),
            gain_reduction_db: AtomicF32::new(0.0),
            monitor_gain_db: AtomicF32::new(-6.0),
            strip_width: AtomicU32::new(0),
            rate: cfg.rate,
            mlocked: AtomicBool::new(false),
            errors: Mutex::new(Vec::new()),
            routes: Mutex::new(BTreeMap::new()),
            mic_policy: Mutex::new(None),
            defaults: Mutex::new(BTreeMap::new()),
            nodes: Mutex::new(BTreeMap::new()),
            links: Mutex::new(BTreeMap::new()),
        })
    }

    /// Node that `node_id` currently sends audio to (first link found).
    pub fn destination_of(&self, node_id: u32) -> Option<u32> {
        self.links
            .lock()
            .ok()?
            .values()
            .find(|l| l.output_node == node_id)
            .map(|l| l.input_node)
    }

    /// Node that `node_id` currently receives audio from (first link found).
    pub fn source_of(&self, node_id: u32) -> Option<u32> {
        self.links
            .lock()
            .ok()?
            .values()
            .find(|l| l.input_node == node_id)
            .map(|l| l.output_node)
    }

    #[inline]
    pub fn now_ns(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64
    }

    pub fn push_error(&self, e: String) {
        if let Ok(mut v) = self.errors.lock() {
            v.push(e);
            if v.len() > 20 {
                v.remove(0);
            }
        }
    }

    pub fn all_channels(&self) -> Vec<Arc<Channel>> {
        self.graph.lock().unwrap().active().cloned().collect()
    }

    pub fn reset_perf(&self) {
        for c in self.all_channels() {
            c.perf.reset();
        }
    }
}

pub(crate) fn slug(s: &str) -> String {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect()
}
