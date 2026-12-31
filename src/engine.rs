#[cfg(any(test, not(target_os = "linux")))]
#[path = "engine/rate.rs"]
mod rate;
// Shared signal graph and real-time processing. Backend callbacks supply
// interleaved mono or stereo samples. All buffers are allocated at setup.
#[cfg(target_os = "linux")]
#[path = "engine/pipewire.rs"]
mod backend;
#[cfg(not(target_os = "linux"))]
#[path = "engine/native.rs"]
mod backend;
use anyhow::Result;
pub use backend::{channel, run, Sender};
use backend::{connect, Core, Node};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Instant;

use crate::config::Config;
use crate::dsp::chain::MicChain;
use crate::dsp::{block_peak, db_to_lin};
use crate::shared::{Channel, LinkInfo, NodeInfo, Shared};

/// Ring capacity per channel in frames. Generous: it only costs memory.
const RING_FRAMES: usize = 1 << 15;
/// Largest block we will ever process per callback (frames).
const MAX_BLOCK: usize = 8192;
/// A bus that produced data within this window is "live": an empty ring is an underrun.
const ACTIVE_WINDOW_NS: u64 = 250_000_000;

use crate::layout::{Graph, Kind, Layout};
use crate::session::Session;
use std::sync::atomic::AtomicBool;

pub enum Command {
    Quit,
    Reconcile,
    SetDefault(NodeInfo),
    MixerOnly(NodeInfo, bool),
    Apply {
        layout: Layout,
        profile: Option<Session>,
        path: std::path::PathBuf,
        reply: std::sync::mpsc::Sender<Result<()>>,
    },
}

struct SendTap {
    dest: Arc<Channel>,
    enabled: Arc<AtomicBool>,
    prod: HeapProd<f32>,
}
struct ReceiveTap {
    src: Arc<Channel>,
    enabled: Arc<AtomicBool>,
    cons: HeapCons<f32>,
}
// Two SPSC queues transfer ownership in opposite directions. The control
// thread frees retired audio rings, never the real-time callback.
struct Control<T> {
    add: HeapProd<T>,
    retired: HeapCons<T>,
    outstanding: usize,
}
struct Audio<T> {
    pending: HeapCons<T>,
    retire: HeapProd<T>,
    active: Vec<T>,
}
fn taps<T>() -> (Control<T>, Audio<T>) {
    let (add, pending) = HeapRb::new(2 * MAX_PEERS).split();
    let (retire, retired) = HeapRb::new(2 * MAX_PEERS).split();
    (
        Control {
            add,
            retired,
            outstanding: 0,
        },
        Audio {
            pending,
            retire,
            active: Vec::with_capacity(2 * MAX_PEERS),
        },
    )
}
impl<T> Control<T> {
    fn collect(&mut self) -> usize {
        while self.retired.try_pop().is_some() {
            self.outstanding -= 1;
        }
        self.outstanding
    }
    fn push(&mut self, tap: T) {
        assert!(self.add.try_push(tap).is_ok());
        self.outstanding += 1;
    }
}
impl<T> Audio<T> {
    fn refresh(&mut self, alive: impl Fn(&T) -> bool) {
        while let Some(tap) = self.pending.try_pop() {
            self.active.push(tap);
        }
        for i in (0..self.active.len()).rev() {
            if !alive(&self.active[i]) {
                let old = self.active.swap_remove(i);
                // At most 2 * MAX_PEERS are ever outstanding, including retired taps.
                if let Err(old) = self.retire.try_push(old) {
                    self.active.push(old);
                }
            }
        }
    }
}
enum Socket {
    In(Control<SendTap>),
    Out(Control<ReceiveTap>),
}
struct Data {
    shared: Arc<Shared>,
    ch: Arc<Channel>,
    block: Vec<f32>,
    tmp: Vec<f32>,
    chain: Option<MicChain>,
    rack: crate::effects::Rack,
    sends: Audio<SendTap>,
    receives: Audio<ReceiveTap>,
}
type Live = std::collections::BTreeMap<String, Node>;
const MAX_PEERS: usize = 256;

fn make_data(shared: &Arc<Shared>, cfg: &Config, ch: &Arc<Channel>) -> (Socket, Data) {
    let (send_tx, sends) = taps();
    let (recv_tx, receives) = taps();
    let data = Data {
        shared: shared.clone(),
        ch: ch.clone(),
        block: vec![0.; MAX_BLOCK * 2],
        tmp: vec![0.; MAX_BLOCK * 2],
        rack: crate::effects::Rack::new(cfg.rate as f32),
        chain: ch
            .port
            .process
            .then(|| MicChain::new(cfg.dsp.chain_params(), cfg.rate as f32)),
        sends,
        receives,
    };
    (
        if ch.port.kind.input() {
            Socket::In(send_tx)
        } else {
            Socket::Out(recv_tx)
        },
        data,
    )
}
fn apply(
    core: &Core,
    shared: &Arc<Shared>,
    cfg: &Config,
    live: &mut Live,
    layout: Layout,
    profile: Option<Session>,
    path: &std::path::Path,
) -> Result<()> {
    let restored = profile.as_ref().map(|s| s.graph(shared)).transpose()?;
    let layout = restored.as_ref().map(Graph::layout).unwrap_or(layout);
    layout.validate()?;
    let next = Graph::build(&layout, &shared.graph.lock().unwrap());
    let state = profile.unwrap_or_else(|| {
        let mut state = Session::capture(shared, &next);
        state.assign_hardware(&layout);
        state
    });
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (core, cfg, live);
        state.save(path)?;
    }
    #[cfg(target_os = "linux")]
    install(core, shared, cfg, live, &next, || state.save(path))?;
    if let Some(saved) = restored {
        for (ch, old) in next.channels.iter().zip(&saved.channels) {
            ch.gain_db.store(old.gain_db.load());
            ch.muted.store(old.muted.load(Relaxed), Relaxed);
            ch.fx.store(old.fx.load());
            *ch.position.lock().unwrap() = *old.position.lock().unwrap();
        }
        for (key, edge) in &next.edges {
            edge.store(saved.edges[key].load(Relaxed), Relaxed);
        }
    }
    state.apply_settings(shared);
    #[cfg(not(target_os = "linux"))]
    {
        *shared.graph.lock().unwrap() = next;
    }
    Ok(())
}
// Keep unchanged nodes, their links, DSP state and buffered audio.
fn install(
    core: &Core,
    shared: &Arc<Shared>,
    cfg: &Config,
    live: &mut Live,
    graph: &Graph,
    save: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let current = shared.graph.lock().unwrap().clone();
    let mut staged = Live::new();
    for ch in graph.active() {
        let unchanged = current.active().any(|old| Arc::ptr_eq(old, ch));
        let reusable = live.get_mut(&ch.node_name).is_some_and(|node| {
            let count = match &mut node.socket {
                Socket::In(q) => q.collect(),
                Socket::Out(q) => q.collect(),
            };
            // A paused node may not have drained any previous edits. Reserve
            // room for an entire generation before committing an update.
            count <= MAX_PEERS
        });
        if !unchanged || !reusable {
            staged.insert(ch.node_name.clone(), connect(core, shared, cfg, ch)?);
        }
    }
    let mut taps = Vec::new();
    for a in graph.active().filter(|c| c.port.kind.input()) {
        for b in graph.active().filter(|c| !c.port.kind.input()) {
            // Never construct a tap to the endpoint we are capturing. This
            // also covers later atomic send toggles between device scans.
            #[cfg(not(target_os = "linux"))]
            {
                let endpoint = |ch: &Channel| {
                    staged
                        .get(&ch.node_name)
                        .or_else(|| live.get(&ch.node_name))
                        .and_then(|n| n.target.as_deref())
                };
                if feedback(a.port.kind, b.port.kind, endpoint(a), endpoint(b)) {
                    if graph.edge(a, b).swap(false, Relaxed) {
                        shared
                            .push_error(format!("Blocked feedback from {} to {}", a.name, b.name));
                    }
                    continue;
                }
            }
            if !staged.contains_key(&a.node_name) && !staged.contains_key(&b.node_name) {
                continue;
            }
            let (prod, cons) = HeapRb::new(RING_FRAMES * 2).split();
            let enabled = graph.edge(a, b);
            taps.push((
                a,
                b,
                SendTap {
                    dest: b.clone(),
                    enabled: enabled.clone(),
                    prod,
                },
                ReceiveTap {
                    src: a.clone(),
                    enabled,
                    cons,
                },
            ));
        }
    }
    save()?;
    live.retain(|id, _| !staged.contains_key(id) && graph.active().any(|ch| ch.node_name == *id));
    live.append(&mut staged);
    // The validated peer count bounds both pending queues and callback vectors.
    for (a, b, send, receive) in taps {
        if let Socket::In(tx) = &mut live.get_mut(&a.node_name).unwrap().socket {
            tx.push(send);
        }
        if let Socket::Out(tx) = &mut live.get_mut(&b.node_name).unwrap().socket {
            tx.push(receive);
        }
    }
    *shared.graph.lock().unwrap() = graph.clone();
    Ok(())
}

fn process_input(d: &mut Data, samples: &[f32], n: usize, t: Instant) {
    let gain = d.ch.gain_lin();
    let block = &mut d.block[..n * 2];
    if d.ch.port.mono {
        let tmp = &mut d.tmp[..n];
        tmp.copy_from_slice(samples);
        if let Some(chain) = &mut d.chain {
            let report = chain.process_block(tmp, gain);
            d.shared.gate_open.store(report.gate_open, Relaxed);
            d.shared
                .gain_reduction_db
                .fetch_max_nonneg(report.max_gr_db);
        } else {
            for v in tmp.iter_mut() {
                *v *= gain;
            }
        }
        for (frame, sample) in block.chunks_exact_mut(2).zip(tmp) {
            frame.fill(*sample);
        }
    } else {
        for (dest, src) in block.iter_mut().zip(samples) {
            *dest = *src * gain;
        }
    }
    d.rack.run(block, 2, d.ch.fx.load());
    if d.ch.muted.load(Relaxed)
        || (d.ch.port.kind == Kind::Capture
            && (d.shared.talk_blocked.load(Relaxed) || d.shared.mic_mute.load(Relaxed)))
    {
        block.fill(0.);
    }
    d.ch.peak.fetch_max_nonneg(block_peak(block));
    let now = d.shared.now_ns();
    for tap in &mut d.sends.active {
        if tap.enabled.load(Relaxed)
            && tap.dest.active_within(now, ACTIVE_WINDOW_NS)
            && tap.prod.push_slice(block) < block.len()
        {
            d.ch.perf.overruns.fetch_add(1, Relaxed);
        }
    }
    d.ch.touch(now);
    d.ch.perf.record(t.elapsed().as_nanos() as u64, n as u32);
}

fn process_output(d: &mut Data, out: &mut [f32], n: usize, t: Instant) {
    let stride = if d.ch.port.mono { 4 } else { 8 };
    let now = d.shared.now_ns();
    let resuming = !d.ch.active_within(now, ACTIVE_WINDOW_NS);
    let mix = &mut d.block[..n * 2];
    mix.fill(0.);
    for tap in &mut d.receives.active {
        if resuming || !tap.enabled.load(Relaxed) {
            tap.cons.clear();
            continue;
        }
        let got = tap.cons.pop_slice(&mut d.tmp[..2 * n]);
        if got < 2 * n && tap.src.active_within(now, ACTIVE_WINDOW_NS) {
            d.ch.perf.underruns.fetch_add(1, Relaxed);
        }
        let gain = if tap.src.port.kind == Kind::Capture && d.ch.port.kind == Kind::Speakers {
            db_to_lin(d.shared.monitor_gain_db.load())
        } else {
            1.
        };
        for (out, v) in mix.iter_mut().zip(&d.tmp[..got]) {
            *out += gain * *v;
        }
    }
    let gain = d.ch.gain_lin();
    if d.ch.port.mono {
        for (v, pair) in out.iter_mut().zip(mix.chunks_exact(2)) {
            *v = (pair[0] + pair[1]) * 0.5 * gain;
        }
    } else {
        for (v, s) in out.iter_mut().zip(mix) {
            *v = *s * gain;
        }
    }
    d.rack.run(out, stride / 4, d.ch.fx.load());
    if d.ch.muted.load(Relaxed) || d.ch.desktop_mute.load(Relaxed) {
        out.fill(0.);
    }
    d.ch.peak.fetch_max_nonneg(block_peak(out));
    d.ch.touch(now);
    d.ch.perf.record(t.elapsed().as_nanos() as u64, n as u32);
}

#[cfg(any(test, not(target_os = "linux")))]
fn feedback(input: Kind, output: Kind, src: Option<&str>, dst: Option<&str>) -> bool {
    let (Some(src), Some(dst)) = (src, dst.and_then(|v| v.strip_prefix("out:"))) else {
        return false;
    };
    src.strip_prefix("loop:") == Some(dst)
        || ((input.virtual_device() || output.virtual_device())
            && src.strip_prefix("in:") == Some(dst))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn feedback_guard() {
        use Kind::*;
        assert!(feedback(
            PlaybackBus,
            Speakers,
            Some("loop:A"),
            Some("out:A")
        ));
        assert!(feedback(
            PlaybackBus,
            Recording,
            Some("in:B"),
            Some("out:B")
        ));
        assert!(!feedback(
            PlaybackBus,
            Speakers,
            Some("loop:A"),
            Some("out:B")
        ));
        assert!(!feedback(Capture, Speakers, Some("in:A"), Some("out:A")));
    }
    #[test]
    fn stereo_audio_follows_send_gain_and_mute() {
        let cfg = Config::default();
        let sh = Shared::new(&cfg);
        let graph = sh.graph.lock().unwrap().clone();
        let src = graph
            .active()
            .find(|c| c.port.kind == Kind::PlaybackBus)
            .unwrap();
        let dest = graph
            .active()
            .find(|c| c.port.kind == Kind::Speakers)
            .unwrap();
        let enabled = graph.edge(src, dest);
        let (_, mut input) = make_data(&sh, &cfg, src);
        let (_, mut output) = make_data(&sh, &cfg, dest);
        let (prod, cons) = HeapRb::new(32).split();
        input.sends.active.push(SendTap {
            dest: dest.clone(),
            enabled: enabled.clone(),
            prod,
        });
        output.receives.active.push(ReceiveTap {
            src: src.clone(),
            enabled: enabled.clone(),
            cons,
        });
        let mut samples = [0.; 4];
        process_output(&mut output, &mut samples, 2, Instant::now());
        let mut render = || {
            process_input(&mut input, &[0.25, -0.5, 0.125, -0.25], 2, Instant::now());
            process_output(&mut output, &mut samples, 2, Instant::now());
            samples
        };
        assert_eq!(render(), [0.25, -0.5, 0.125, -0.25]);
        assert_eq!(dest.peak.load(), 0.5);
        dest.gain_db.store(-6.0206);
        assert!((render()[1] + 0.25).abs() < 0.00001);
        src.muted.store(true, Relaxed);
        assert_eq!(render(), [0.; 4]);
        src.muted.store(false, Relaxed);
        enabled.store(false, Relaxed);
        assert_eq!(render(), [0.; 4]);
    }

    #[test]
    fn disconnected_taps_are_reclaimed_by_control_thread() {
        let (mut control, mut audio) = taps::<HeapProd<f32>>();
        let (keep, reader) = HeapRb::<f32>::new(4).split();
        control.push(keep);
        for _ in 0..MAX_PEERS * 3 {
            let (temporary, other) = HeapRb::<f32>::new(4).split();
            control.push(temporary);
            audio.refresh(|t| t.read_is_held());
            assert_eq!(audio.active.len(), 2);
            drop(other);
            audio.refresh(|t| t.read_is_held());
            assert_eq!(audio.active.len(), 1);
            assert_eq!(control.collect(), 1);
        }
        drop(reader);
        audio.refresh(|t| t.read_is_held());
        assert_eq!(control.collect(), 0);
    }
}
