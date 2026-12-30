//! The PipeWire engine. Runs its own main loop on a dedicated thread; all audio
//! callbacks run on libpipewire's RT data loop and touch only atomics and SPSC rings.
//!
//! Every enabled input/output pair has a stereo SPSC ring and a send switch.
use anyhow::Result;
use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::stream::{Stream, StreamFlags, StreamRef};
use ringbuf::traits::{Consumer, Observer, Producer, Split};
use ringbuf::{HeapCons, HeapProd, HeapRb};
use std::cell::RefCell;
use std::rc::Rc;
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
struct Node {
    socket: Socket,
    _listener: Box<dyn std::any::Any>,
    _stream: Stream,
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
fn connect(
    core: &pw::core::Core,
    shared: &Arc<Shared>,
    cfg: &Config,
    ch: &Arc<Channel>,
) -> Result<Node> {
    let p = &ch.port;
    let input = p.kind.input();
    let channels = if p.mono { 1 } else { 2 };
    let desc = p.description();
    let latency = format!("{}/{}", cfg.quantum, cfg.rate);
    let mut props = properties! {
        "media.type"=>"Audio",
        "node.name"=>p.id.as_str(),
        "node.description"=>desc.as_str(),
        "application.name"=>"MixWire",
        "node.link-group"=>"voicemeter",
        "node.latency"=>latency.as_str(),
        "node.linger"=>"true",
    };
    props.insert("media.category", if input { "Capture" } else { "Playback" });
    props.insert(
        "media.role",
        if p.process || p.mono {
            "Communication"
        } else {
            "Music"
        },
    );
    let mut flags = StreamFlags::MAP_BUFFERS | StreamFlags::RT_PROCESS;
    if p.kind.virtual_device() {
        props.insert(
            "media.class",
            if input { "Audio/Sink" } else { "Audio/Source" },
        );
        props.insert(
            "audio.position",
            if p.mono { "[ MONO ]" } else { "[ FL FR ]" },
        );
        props.insert("node.virtual", "true");
        props.insert("priority.session", "1");
    } else {
        flags |= StreamFlags::AUTOCONNECT;
        if !p.target.is_empty() {
            props.insert("target.object", p.target.as_str());
        }
    }
    let stream = Stream::new(core, &p.id, props)?;
    let (send_tx, sends) = taps();
    let (recv_tx, receives) = taps();
    let data = Data {
        shared: shared.clone(),
        ch: ch.clone(),
        block: vec![0.; MAX_BLOCK * 2],
        tmp: vec![0.; MAX_BLOCK * 2],
        rack: crate::effects::Rack::new(cfg.rate as f32),
        chain: p
            .process
            .then(|| MicChain::new(cfg.dsp.chain_params(), cfg.rate as f32)),
        sends,
        receives,
    };
    let listener = stream
        .add_local_listener_with_user_data(data)
        .state_changed(|s, ud, _, new| {
            ud.ch.node_id.store(s.node_id(), Relaxed);
            if !matches!(new, pw::stream::StreamState::Streaming) {
                ud.ch.last_active_ns.store(0, Relaxed);
            }
            if let pw::stream::StreamState::Error(ref msg) = new {
                ud.shared.push_error(format!("{}: {msg}", ud.ch.name));
            }
            ud.ch.set_state(format!("{new:?}"));
        })
        .process(move |s, d| if input { capture(s, d) } else { playback(s, d) })
        .register()?;
    let bytes = format_pod(channels, cfg.rate);
    let mut params = [spa::pod::Pod::from_bytes(&bytes).expect("format")];
    stream.connect(
        if input {
            spa::utils::Direction::Input
        } else {
            spa::utils::Direction::Output
        },
        None,
        flags,
        &mut params,
    )?;
    Ok(Node {
        socket: if input {
            Socket::In(send_tx)
        } else {
            Socket::Out(recv_tx)
        },
        _listener: Box::new(listener),
        _stream: stream,
    })
}

// Keep unchanged PipeWire nodes, their links, DSP state and buffered audio.
fn install(
    core: &pw::core::Core,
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

pub fn run(cfg: Config, shared: Arc<Shared>, rx: pw::channel::Receiver<Command>) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoop::new(None)?;
    let context = pw::context::Context::new(&mainloop)?;
    let core = context.connect(None)?;

    // WirePlumber's "default" metadata object: where routing (target.object) is set.
    type Binding = (pw::metadata::MetadataListener, pw::metadata::Metadata);
    let metadata: Rc<RefCell<Option<Binding>>> = Rc::new(RefCell::new(None));
    let system = metadata.clone();

    let router = Rc::new(RefCell::new(crate::session::Router::default()));
    let refresh = {
        let router = router.clone();
        let md = metadata.clone();
        let sh = shared.clone();
        move || {
            if let Some((_, m)) = md.borrow().as_ref() {
                router.borrow_mut().reconcile(&sh, |id, serial| {
                    m.set_property(id, "target.object", Some("Spa:Id"), serial);
                });
            }
        }
    };
    let update = refresh.clone();
    let ml = mainloop.clone();

    let sh = shared.clone();
    let _core_listener = core
        .add_listener_local()
        .error(move |id, seq, res, msg| {
            sh.push_error(format!("core error id={id} seq={seq} res={res}: {msg}"));
        })
        .register();

    // Registry mirror: nodes and links for the routing UI, plus the metadata bind.
    let unity = Rc::new(RefCell::new(crate::unity::Manager::default()));
    // A stream and a client setting its Props cannot share a core. The
    // server waits for the stream owner to acknowledge the client's write.
    let volume_core = context.connect(None)?;
    let volumes = Rc::new(volume_core.get_registry()?);
    let _volume_listener = {
        let add = unity.clone();
        let remove = unity.clone();
        let weak = Rc::downgrade(&volumes);
        volumes
            .add_listener_local()
            .global(move |global| {
                if global.type_ != pw::types::ObjectType::Node {
                    return;
                }
                let Some(props) = global.props else { return };
                if !matches!(
                    props.get("media.class"),
                    Some("Audio/Sink" | "Audio/Source" | "Audio/Source/Virtual")
                ) && !props
                    .get("node.name")
                    .is_some_and(|s| s.starts_with("voicemeter."))
                {
                    return;
                }
                if let Some(reg) = weak.upgrade() {
                    if let Ok(node) = reg.bind::<pw::node::Node, _>(global) {
                        add.borrow_mut().add(global.id, node);
                    }
                }
            })
            .global_remove(move |id| remove.borrow_mut().remove(id))
            .register()
    };
    // Drain pending restores before the control connection goes away. Bound
    // the wait in case the server has already stopped servicing requests.
    let stopping = Rc::new(std::cell::Cell::new(None));
    let pending = Rc::new(std::cell::Cell::new(None));
    let _drained = {
        let pending = pending.clone();
        let ml = mainloop.clone();
        volume_core
            .add_listener_local()
            .done(move |id, seq| {
                if id == 0 && pending.get() == Some(seq) {
                    ml.quit();
                }
            })
            .register()
    };
    let timer = {
        let stopping = stopping.clone();
        let ml = mainloop.clone();
        let manager = unity.clone();
        let state = shared.clone();
        mainloop.loop_().add_timer(move |_| {
            if let Some(deadline) = stopping.get() {
                if Instant::now() >= deadline {
                    ml.quit();
                }
            } else {
                manager.borrow_mut().update(&state);
            }
        })
    };
    let interval = Some(std::time::Duration::from_millis(40));
    timer.update_timer(interval, interval).into_result()?;
    let registry = Rc::new(core.get_registry()?);
    let _registry_listener = {
        let registry_weak = Rc::downgrade(&registry);
        let md = metadata.clone();
        let sh = shared.clone();
        let sh_rm = shared.clone();
        let router_add = router.clone();
        let removed = refresh.clone();
        registry
            .add_listener_local()
            .global(move |global| match global.type_ {
                pw::types::ObjectType::Node => {
                    let Some(props) = global.props else { return };
                    let get = |k: &str| props.get(k).unwrap_or("").to_string();
                    let info = NodeInfo {
                        id: global.id,
                        serial: get("object.serial"),
                        name: get("node.name"),
                        description: get("node.description"),
                        media_class: get("media.class"),
                        app_name: get("application.name"),
                    };
                    if let Ok(mut m) = sh.nodes.lock() {
                        m.insert(global.id, info);
                    }
                    refresh();
                }
                pw::types::ObjectType::Link => {
                    let Some(props) = global.props else { return };
                    let num = |k: &str| props.get(k).and_then(|v| v.parse::<u32>().ok());
                    if let (Some(o), Some(i)) = (num("link.output.node"), num("link.input.node")) {
                        if let Ok(mut m) = sh.links.lock() {
                            m.insert(
                                global.id,
                                LinkInfo {
                                    output_node: o,
                                    input_node: i,
                                },
                            );
                        }
                    }
                }
                pw::types::ObjectType::Metadata => {
                    let name = global
                        .props
                        .and_then(|p| p.get("metadata.name"))
                        .unwrap_or("");
                    if name == "default" {
                        if let Some(reg) = registry_weak.upgrade() {
                            match reg.bind::<pw::metadata::Metadata, _>(global) {
                                Ok(m) => {
                                    let state = sh.clone();
                                    let listener = m
                                        .add_listener_local()
                                        .property(move |subject, key, _, value| {
                                            if subject != 0 {
                                                return 0;
                                            }
                                            if key == Some("voicemeter.policy") || key.is_none() {
                                                *state.mic_policy.lock().unwrap() =
                                                    value.map(str::to_owned);
                                            }
                                            let direction = match key {
                                                Some("default.audio.sink") => "sink",
                                                Some("default.audio.source") => "source",
                                                None => {
                                                    state.defaults.lock().unwrap().clear();
                                                    return 0;
                                                }
                                                _ => return 0,
                                            };
                                            let mut defaults = state.defaults.lock().unwrap();
                                            if let Some(name) = value
                                                .and_then(|v| {
                                                    serde_json::from_str::<serde_json::Value>(v)
                                                        .ok()
                                                })
                                                .and_then(|v| v["name"].as_str().map(str::to_owned))
                                            {
                                                defaults.insert(direction, name);
                                            } else {
                                                defaults.remove(direction);
                                            }
                                            0
                                        })
                                        .register();
                                    *md.borrow_mut() = Some((listener, m));
                                    router_add.borrow_mut().metadata_id = Some(global.id);
                                    refresh();
                                }
                                Err(e) => sh.push_error(format!("bind metadata: {e}")),
                            }
                        }
                    }
                }
                _ => {}
            })
            .global_remove(move |id| {
                if router.borrow().metadata_id == Some(id) {
                    *metadata.borrow_mut() = None;
                    sh_rm.defaults.lock().unwrap().clear();
                    *sh_rm.mic_policy.lock().unwrap() = None;
                    *router.borrow_mut() = Default::default();
                }
                if sh_rm.nodes.lock().unwrap().remove(&id).is_some() {
                    removed();
                }
                if let Ok(mut m) = sh_rm.links.lock() {
                    m.remove(&id);
                }
            })
            .register()
    };

    let mut nodes = Live::new();
    let initial = shared.graph.lock().unwrap().clone();
    initial.layout().validate()?;
    install(&core, &shared, &cfg, &mut nodes, &initial, || Ok(()))?;
    shared.mlocked.store(crate::perf::lock_memory(), Relaxed);
    let live = RefCell::new(nodes);
    let _rx =
        rx.attach(mainloop.loop_(), move |cmd| match cmd {
            Command::Quit => {
                stopping.set(Some(Instant::now() + std::time::Duration::from_millis(500)));
                unity.borrow_mut().release();
                match volume_core.sync(0) {
                    Ok(seq) => pending.set(Some(seq)),
                    Err(_) => ml.quit(),
                }
            }
            Command::Reconcile => update(),
            Command::MixerOnly(node, enable) => {
                if !shared.all_channels().iter().any(|ch| {
                    ch.port.kind == Kind::Recording && ch.node_id.load(Relaxed) == node.id
                }) || !shared
                    .nodes
                    .lock()
                    .unwrap()
                    .get(&node.id)
                    .is_some_and(|n| n.serial == node.serial)
                {
                    shared.push_error("Recording device changed. Select it again.".into());
                    return;
                }
                if let Some((_, m)) = system.borrow().as_ref() {
                    m.set_property(
                        node.id,
                        "voicemeter.mixer-only",
                        Some("Spa:String"),
                        Some(if enable { node.serial.as_str() } else { "off" }),
                    );
                }
            }
            Command::SetDefault(node) => {
                let Some(direction) = node.default_direction() else {
                    return;
                };
                if node.name.is_empty()
                    || !shared.nodes.lock().unwrap().get(&node.id).is_some_and(|n| {
                        n.serial == node.serial
                            && n.name == node.name
                            && n.default_direction() == Some(direction)
                    })
                {
                    shared.push_error("Device disconnected before the default could change".into());
                    return;
                }
                if let Some((_, m)) = system.borrow().as_ref() {
                    if node.is_ours() {
                        shared.pin_hardware(direction);
                        update();
                    }
                    let value = serde_json::json!({"name":node.name}).to_string();
                    m.set_property(
                        0,
                        &format!("default.configured.audio.{direction}"),
                        Some("Spa:String:JSON"),
                        Some(&value),
                    );
                } else {
                    shared.push_error("System defaults unavailable. Check WirePlumber.".into());
                }
            }
            Command::Apply {
                layout,
                profile,
                path,
                reply,
            } => {
                let result = (|| -> Result<()> {
                    let restored = profile.as_ref().map(|s| s.graph(&shared)).transpose()?;
                    let layout = restored.as_ref().map(Graph::layout).unwrap_or(layout);
                    layout.validate()?;
                    let next = Graph::build(&layout, &shared.graph.lock().unwrap());
                    let state = profile.unwrap_or_else(|| {
                        let mut state = Session::capture(&shared, &next);
                        state.assign_hardware(&layout);
                        state
                    });
                    install(&core, &shared, &cfg, &mut live.borrow_mut(), &next, || {
                        state.save(&path)
                    })?;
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
                    state.apply_settings(&shared);
                    update();
                    Ok(())
                })();
                let _ = reply.send(result);
            }
        });
    mainloop.run();
    Ok(())
}

/// EnumFormat pod for interleaved F32 at the given channel count and rate.
fn format_pod(channels: u32, rate: u32) -> Vec<u8> {
    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(rate);
    info.set_channels(channels);
    let mut pos = [0u32; spa::param::audio::MAX_CHANNELS];
    if channels == 1 {
        pos[0] = spa::sys::SPA_AUDIO_CHANNEL_MONO;
    } else {
        pos[0] = spa::sys::SPA_AUDIO_CHANNEL_FL;
        pos[1] = spa::sys::SPA_AUDIO_CHANNEL_FR;
    }
    info.set_position(pos);
    let obj = spa::pod::Object {
        type_: spa::sys::SPA_TYPE_OBJECT_Format,
        id: spa::sys::SPA_PARAM_EnumFormat,
        properties: info.into(),
    };
    spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .expect("serialize format pod")
    .0
    .into_inner()
}

#[inline]
fn as_f32(bytes: &[u8]) -> Option<&[f32]> {
    bytemuck::try_cast_slice(bytes).ok()
}

#[inline]
fn as_f32_mut(bytes: &mut [u8]) -> Option<&mut [f32]> {
    bytemuck::try_cast_slice_mut(bytes).ok()
}

// ---------------------------------------------------------------------------------
// RT callbacks. Rules: no allocation, no locks, no syscalls other than clock reads.
// ---------------------------------------------------------------------------------

fn capture(stream: &StreamRef, d: &mut Data) {
    let t = Instant::now();
    d.sends.refresh(|tap| tap.prod.read_is_held());
    let Some(mut buf) = stream.dequeue_buffer() else {
        return;
    };
    let Some(data) = buf.datas_mut().first_mut() else {
        return;
    };
    let off = data.chunk().offset() as usize;
    let size = data.chunk().size() as usize;
    let Some(bytes) = data.data() else { return };
    if off > bytes.len() {
        return;
    }
    let stride = if d.ch.port.mono { 4 } else { 8 };
    let n = (size.min(bytes.len() - off) / stride).min(MAX_BLOCK);
    let Some(samples) = as_f32(&bytes[off..off + n * stride]) else {
        return;
    };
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
fn playback(stream: &StreamRef, d: &mut Data) {
    let t = Instant::now();
    d.receives.refresh(|tap| tap.cons.write_is_held());
    let Some(mut buf) = stream.dequeue_buffer() else {
        return;
    };
    let requested = buf.requested() as usize;
    let Some(data) = buf.datas_mut().first_mut() else {
        return;
    };
    let Some(bytes) = data.data() else { return };
    let stride = if d.ch.port.mono { 4 } else { 8 };
    let cap = (bytes.len() / stride).min(MAX_BLOCK);
    let n = if requested == 0 {
        cap
    } else {
        requested.min(cap)
    };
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
    let Some(out) = as_f32_mut(&mut bytes[..n * stride]) else {
        return;
    };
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
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = stride as i32;
    *chunk.size_mut() = (n * stride) as u32;
    d.ch.touch(now);
    d.ch.perf.record(t.elapsed().as_nanos() as u64, n as u32);
}

#[cfg(test)]
mod tests {
    use super::*;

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
