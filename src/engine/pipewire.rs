use pipewire as pw;
use pw::properties::properties;
use pw::spa;
use pw::stream::{Stream, StreamFlags, StreamRef};
use std::cell::RefCell;
use std::rc::Rc;

use super::*;
pub(super) type Core = pw::core::Core;
pub type Sender = pw::channel::Sender<Command>;
pub use pw::channel::channel;
pub(super) struct Node {
    pub(super) socket: Socket,
    _listener: Box<dyn std::any::Any>,
    _stream: Stream,
}
pub(super) fn connect(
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
    let (socket, data) = make_data(shared, cfg, ch);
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
        socket,
        _listener: Box::new(listener),
        _stream: stream,
    })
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
                    apply(
                        &core,
                        &shared,
                        &cfg,
                        &mut live.borrow_mut(),
                        layout,
                        profile,
                        &path,
                    )?;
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
    process_input(d, samples, n, t);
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
    let Some(out) = as_f32_mut(&mut bytes[..n * stride]) else {
        return;
    };
    process_output(d, out, n, t);
    let chunk = data.chunk_mut();
    *chunk.offset_mut() = 0;
    *chunk.stride_mut() = stride as i32;
    *chunk.size_mut() = (n * stride) as u32;
}
