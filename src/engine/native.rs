//! Core Audio and WASAPI devices. Only this control thread owns streams.
//! Virtual strips use user-selected external cable endpoints. They must
//! never fall back to an arbitrary microphone or the desktop speakers.
use super::*;
use anyhow::{ensure, Context};
use cpal::{
    traits::{DeviceTrait, HostTrait, StreamTrait},
    Device, FromSample, Sample, SampleFormat, SizedSample, StreamConfig,
};
pub use mpsc::channel;
use std::{collections::BTreeMap, sync::mpsc, time::Duration};
pub type Sender = mpsc::Sender<Command>;

struct Endpoint {
    device: Device,
    info: NodeInfo,
    loopback: bool,
}
pub(super) struct Core {
    devices: BTreeMap<String, Endpoint>,
    defaults: BTreeMap<&'static str, String>,
}
impl Core {
    fn scan(host: &cpal::Host, sh: &Shared) -> Result<Self> {
        let mut devices = BTreeMap::new();
        let mut nodes = BTreeMap::new();
        for dev in host.devices()? {
            let Ok(id) = dev.id() else { continue };
            let label = dev
                .description()
                .map(|d| d.name().to_owned())
                .unwrap_or_else(|_| id.to_string());
            let output = dev.supports_output();
            for (prefix, class, enabled) in [
                ("in", "Audio/Source", dev.supports_input()),
                ("out", "Audio/Sink", output),
                ("loop", "Audio/Source/Virtual", cfg!(windows) && output),
            ] {
                if !enabled {
                    continue;
                }
                let key = format!("{prefix}:{id}");
                let loopback = prefix == "loop";
                let info = NodeInfo {
                    id: nodes.len() as u32 + 1,
                    serial: key.clone(),
                    name: key.clone(),
                    media_class: class.into(),
                    description: if loopback {
                        format!("Desktop audio · {label}")
                    } else {
                        label.clone()
                    },
                    app_name: String::new(),
                };
                nodes.insert(info.id, info.clone());
                devices.insert(
                    key,
                    Endpoint {
                        device: dev.clone(),
                        info,
                        loopback,
                    },
                );
            }
        }
        let mut defaults = BTreeMap::new();
        for (kind, prefix, dev) in [
            ("source", "in", host.default_input_device()),
            ("sink", "out", host.default_output_device()),
        ] {
            if let Some(id) = dev.and_then(|d| d.id().ok()) {
                defaults.insert(kind, format!("{prefix}:{id}"));
            }
        }
        *sh.nodes.lock().unwrap() = nodes;
        *sh.defaults.lock().unwrap() = defaults.clone();
        Ok(Self { devices, defaults })
    }
    fn resolve(&self, sh: &Shared, ch: &Channel) -> Option<String> {
        let rules = sh.routes.lock().unwrap();
        let target = rules
            .get(&ch.port.route_key())
            .map(String::as_str)
            .unwrap_or(&ch.port.target);
        if target.is_empty() || target == "-1" {
            if ch.port.kind.virtual_device() {
                return None;
            }
            return self
                .defaults
                .get(if ch.port.kind.input() {
                    "source"
                } else {
                    "sink"
                })
                .cloned();
        }
        Some(target.into())
    }
}

pub(super) struct Node {
    pub(super) socket: Socket,
    pub(super) target: Option<String>,
    channel: Arc<Channel>,
    stream: Option<cpal::Stream>,
    failed: Arc<AtomicBool>,
}
fn open<T>(
    e: &Endpoint,
    config: StreamConfig,
    mut data: Data,
    failed: Arc<AtomicBool>,
) -> Result<cpal::Stream>
where
    T: SizedSample + Sample + FromSample<f32> + Send + 'static,
    f32: FromSample<T>,
{
    let channels = config.channels as usize;
    let rate = config.sample_rate;
    let graph_rate = data.shared.rate;
    ensure!(
        channels > 0 && (8000..=384000).contains(&rate) && (8000..=384000).contains(&graph_rate),
        "Unsupported channel count or sample rate"
    );
    let mono = data.ch.port.mono;
    let width = if mono { 1 } else { 2 };
    let mut scratch = vec![0f32; MAX_BLOCK * width];
    let err = move |_: cpal::Error| failed.store(true, Relaxed);
    let timeout = Some(Duration::from_secs(2));
    let stream = if data.ch.port.kind.input() {
        let mut convert = rate::Rate::new(rate, graph_rate);
        e.device.build_input_stream(
            config,
            move |samples: &[T], _| {
                data.sends.refresh(|t| t.prod.read_is_held());
                let mut n = 0;
                let mut start = Instant::now();
                for frame in samples.chunks_exact(channels) {
                    let l = frame[0].to_sample::<f32>();
                    let r = if channels > 1 {
                        frame[1].to_sample::<f32>()
                    } else {
                        l
                    };
                    convert.push([l, r], |[a, b]| {
                        if mono {
                            scratch[n] = (a + b) * 0.5;
                        } else {
                            scratch[2 * n] = a;
                            scratch[2 * n + 1] = b;
                        }
                        n += 1;
                        if n == MAX_BLOCK {
                            process_input(&mut data, &scratch, n, start);
                            n = 0;
                            start = Instant::now();
                        }
                    });
                }
                if n > 0 {
                    process_input(&mut data, &scratch[..n * width], n, start);
                }
            },
            err,
            timeout,
        )?
    } else {
        let mut convert = rate::Rate::new(graph_rate, rate);
        // At most 384000/8000 emitted frames per graph sample.
        let mut pending = [[0f32; 2]; 48];
        let (mut next, mut len, mut src) = (0, 0, 128);
        e.device.build_output_stream(
            config,
            move |out: &mut [T], _| {
                data.receives.refresh(|t| t.cons.write_is_held());
                for frame in out.chunks_exact_mut(channels) {
                    while next == len {
                        if src == 128 {
                            process_output(
                                &mut data,
                                &mut scratch[..128 * width],
                                128,
                                Instant::now(),
                            );
                            src = 0;
                        }
                        let a = scratch[src * width];
                        let b = if mono { a } else { scratch[src * width + 1] };
                        src += 1;
                        next = 0;
                        len = 0;
                        convert.push([a, b], |v| {
                            pending[len] = v;
                            len += 1;
                        });
                    }
                    let [a, b] = pending[next];
                    next += 1;
                    frame.fill(T::EQUILIBRIUM);
                    frame[0] = T::from_sample(
                        (if channels == 1 { (a + b) * 0.5 } else { a }).clamp(-1., 1.),
                    );
                    if channels > 1 {
                        frame[1] = T::from_sample(b.clamp(-1., 1.));
                    }
                }
            },
            err,
            timeout,
        )?
    };
    stream.play()?;
    Ok(stream)
}

fn start(e: &Endpoint, data: Data, failed: Arc<AtomicBool>) -> Result<cpal::Stream> {
    let input = data.ch.port.kind.input();
    ensure!(
        input == (e.info.default_direction() == Some("source")),
        "Wrong endpoint direction"
    );
    let spec = if input && !e.loopback {
        e.device.default_input_config()?
    } else {
        e.device.default_output_config()?
    };
    let cfg = spec.config();
    match spec.sample_format() {
        SampleFormat::F32 => open::<f32>(e, cfg, data, failed),
        SampleFormat::F64 => open::<f64>(e, cfg, data, failed),
        SampleFormat::I16 => open::<i16>(e, cfg, data, failed),
        SampleFormat::I32 => open::<i32>(e, cfg, data, failed),
        SampleFormat::U16 => open::<u16>(e, cfg, data, failed),
        other => anyhow::bail!("Unsupported device format {other:?}"),
    }
}

pub(super) fn connect(
    core: &Core,
    sh: &Arc<Shared>,
    cfg: &Config,
    ch: &Arc<Channel>,
) -> Result<Node> {
    let (socket, data) = make_data(sh, cfg, ch);
    let target = core.resolve(sh, ch);
    let failed = Arc::new(AtomicBool::new(false));
    let mut stream = None;
    let state = match target.as_ref().and_then(|key| core.devices.get(key)) {
        Some(e) => match start(e, data, failed.clone()) {
            Ok(s) => {
                stream = Some(s);
                "Streaming".into()
            }
            Err(err) => {
                let msg = format!("{}: {err}", ch.name);
                if ch.state() != msg {
                    sh.push_error(msg.clone());
                }
                msg
            }
        },
        None if target.is_none() && ch.port.kind.virtual_device() => {
            "Choose a cable endpoint".into()
        }
        None => "Waiting for device".into(),
    };
    ch.set_state(state);
    Ok(Node {
        socket,
        target,
        stream,
        failed,
        channel: ch.clone(),
    })
}

// Keep unchanged streams open. A vanished device, hotplug, failed callback
// or changed assignment only replaces the affected channels and their taps.
fn reconcile(core: &Core, sh: &Arc<Shared>, cfg: &Config, live: &mut Live) -> Result<()> {
    let graph = sh.graph.lock().unwrap().clone();
    for ch in graph.active() {
        let target = core.resolve(sh, ch);
        let available = target
            .as_ref()
            .is_some_and(|key| core.devices.contains_key(key));
        if let Some(n) = live.get(&ch.node_name) {
            if !Arc::ptr_eq(&n.channel, ch)
                || n.target != target
                || n.failed.load(Relaxed)
                || n.stream.is_some() != available
            {
                live.remove(&ch.node_name);
            }
        }
    }
    install(core, sh, cfg, live, &graph, || Ok(()))?;
    let mut links = BTreeMap::new();
    for (idx, ch) in graph.active().enumerate() {
        let id = 1_000_000 + idx as u32;
        ch.node_id.store(id, Relaxed);
        let Some(node) = live.get_mut(&ch.node_name) else {
            continue;
        };

        if node.stream.is_none() {
            continue;
        }
        if let Some(endpoint) = node.target.as_ref().and_then(|k| core.devices.get(k)) {
            let device = endpoint.info.id;
            let (output_node, input_node) = if ch.port.kind.input() {
                (device, id)
            } else {
                (id, device)
            };
            links.insert(
                id,
                LinkInfo {
                    output_node,
                    input_node,
                },
            );
        }
    }
    *sh.links.lock().unwrap() = links;
    Ok(())
}

pub fn run(cfg: Config, sh: Arc<Shared>, rx: mpsc::Receiver<Command>) -> Result<()> {
    sh.graph.lock().unwrap().layout().validate()?;
    let host = cpal::default_host();
    let mut core = Core::scan(&host, &sh).context("Audio device enumeration failed")?;
    let mut live = Live::new();
    let mut scan = Instant::now();
    loop {
        reconcile(&core, &sh, &cfg, &mut live)?;
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok(Command::Quit) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Ok(Command::Apply {
                layout,
                profile,
                path,
                reply,
            }) => {
                let _ = reply.send(apply(&core, &sh, &cfg, &mut live, layout, profile, &path));
            }
            Ok(Command::SetDefault(_) | Command::MixerOnly(..)) => {
                sh.push_error("Use system sound settings for this control.".into())
            }
            _ => {}
        }
        if scan.elapsed() >= Duration::from_secs(2) {
            match Core::scan(&host, &sh) {
                Ok(next) => core = next,
                Err(e) => sh.push_error(e.to_string()),
            }
            scan = Instant::now();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn virtual_strips_never_fall_back_to_hardware() {
        let sh = Shared::new(&Config::default());
        let core = Core {
            devices: BTreeMap::new(),
            defaults: BTreeMap::from([("source", "in:mic".into()), ("sink", "out:main".into())]),
        };
        for ch in sh.all_channels() {
            if !ch.port.kind.virtual_device() {
                assert!(core.resolve(&sh, &ch).is_some());
                continue;
            }
            assert_eq!(core.resolve(&sh, &ch), None);
            let key = ch.port.route_key();
            sh.routes
                .lock()
                .unwrap()
                .insert(key.clone(), "missing-cable".into());
            assert_eq!(core.resolve(&sh, &ch).as_deref(), Some("missing-cable"));
            sh.routes.lock().unwrap().insert(key, "-1".into());
            assert_eq!(core.resolve(&sh, &ch), None);
        }
    }
}
