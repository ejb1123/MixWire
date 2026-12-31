#[cfg(unix)]
use std::os::unix::{
    fs::MetadataExt,
    net::{UnixListener, UnixStream},
};
#[cfg(windows)]
use uds_windows::{UnixListener, UnixStream};
// Local control plane. Only the engine process connects to PipeWire.
// The socket is inside the user's private runtime directory, never on TCP.
use crate::{
    engine::Command,
    layout::Layout,
    perf,
    session::Session,
    shared::{LinkInfo, NodeInfo, PerfSnapshot, Shared},
};
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{atomic::Ordering::Relaxed, mpsc, Arc},
    time::{Duration, Instant},
};

#[derive(Serialize, Deserialize)]
enum Op {
    Default(NodeInfo),
    Policy(NodeInfo, bool),
    Layout(Layout, Option<Session>),
    Reset,
}
#[derive(Serialize, Deserialize)]
enum Request {
    Frame {
        changes: Option<Box<(Session, Session)>>,
        ops: Vec<Op>,
        save: bool,
    },
    Action(Action),
    Check(PathBuf),
}
#[derive(Serialize, Deserialize, Clone, Copy, clap::ValueEnum, Debug)]
pub enum Action {
    Status,
    Stop,
    Mute,
    VolumeUp,
    VolumeDown,
    TalkStart,
    TalkEnd,
    Show,
}
#[derive(Serialize, Deserialize)]
struct Meter {
    id: u32,
    peak: f32,
    active: bool,
    perf: PerfSnapshot,
    state: String,
}
#[derive(Serialize, Deserialize)]
struct Frame {
    session: Session,
    meters: Vec<Meter>,
    nodes: BTreeMap<u32, NodeInfo>,
    links: BTreeMap<u32, LinkInfo>,
    defaults: BTreeMap<String, String>,
    policy: Option<String>,
    errors: Vec<String>,
    rt: String,
    cpu: f64,
    locked: bool,
    gate: bool,
    reduction: f32,
    unity_status: BTreeMap<String, String>,
    shortcuts: String,
    blocked: bool,
    focus: bool,
    saved: bool,
    save_error: Option<String>,
}
#[derive(Serialize, Deserialize)]
enum Response {
    State(Box<Frame>),
    Message(String),
    Error(String),
}
fn socket() -> Result<PathBuf> {
    #[cfg(windows)]
    let dir =
        PathBuf::from(std::env::var_os("LOCALAPPDATA").context("No local app data directory")?)
            .join("MixWire");
    #[cfg(windows)]
    fs::create_dir_all(&dir)?;
    #[cfg(target_os = "macos")]
    let dir = {
        use std::os::unix::fs::DirBuilderExt;
        let path = std::env::temp_dir().join("mixwire");
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&path)?;
        path
    };
    #[cfg(target_os = "linux")]
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").context("No XDG_RUNTIME_DIR")?);
    #[cfg(unix)]
    let meta = dir.metadata()?;
    #[cfg(unix)]
    ensure!(
        meta.uid() == unsafe { libc::geteuid() } && meta.mode() & 0o077 == 0,
        "Expected a private runtime directory"
    );
    Ok(dir.join("mixwire-v1.sock"))
}
fn call(req: Request) -> Result<Response> {
    let mut stream = UnixStream::connect(socket()?).context("MixWire engine unavailable")?;
    stream.set_read_timeout(Some(Duration::from_secs(4)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(&serde_json::to_vec(&req)?)?;
    stream.shutdown(std::net::Shutdown::Write)?;
    let mut bytes = Vec::new();
    stream.take(16 << 20).read_to_end(&mut bytes)?;
    match serde_json::from_slice(&bytes)? {
        Response::Error(e) => anyhow::bail!("{e}"),
        r => Ok(r),
    }
}
pub fn control(action: Action) -> Result<()> {
    if let Response::Message(s) = call(Request::Action(action))? {
        println!("{s}");
    }
    Ok(())
}
pub fn bind() -> Result<(UnixListener, fs::File)> {
    let path = socket()?;
    let lock = fs::File::create(path.with_extension("lock"))?;
    lock.try_lock().context("MixWire engine already running")?;
    if path.exists() {
        fs::remove_file(&path)?;
    }
    Ok((UnixListener::bind(path)?, lock))
}
pub fn window_lock() -> Result<Option<fs::File>> {
    let file = fs::File::create(socket()?.with_extension("window"))?;
    if file.try_lock().is_ok() {
        return Ok(Some(file));
    }
    control(Action::Show)?;
    Ok(None)
}
pub fn ensure_running(config: Option<&Path>) -> Result<()> {
    let config_path = config
        .map(Path::to_path_buf)
        .or_else(crate::config::Config::default_path)
        .context("Missing config path")?;
    let path = std::path::absolute(config_path.with_extension("session.json"))?;
    if call(Request::Action(Action::Status)).is_ok() {
        call(Request::Check(path))?;
        return Ok(());
    }
    #[cfg(unix)]
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new(crate::desktop::launcher()?);
    #[cfg(unix)]
    cmd.process_group(0);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    cmd.arg("--engine");
    if let Some(p) = config {
        cmd.arg("--config").arg(p);
    }
    let log = fs::File::create(socket()?.with_extension("log"))?;
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(log)
        .spawn()?;
    for _ in 0..150 {
        std::thread::sleep(Duration::from_millis(40));
        if call(Request::Action(Action::Status)).is_ok() {
            call(Request::Check(path))?;
            return Ok(());
        }
        if child.try_wait()?.is_some() {
            break;
        }
    }
    anyhow::bail!(
        "Could not start MixWire. See {}",
        socket()?.with_extension("log").display()
    )
}

pub struct Client {
    pub tx: mpsc::Sender<Command>,
    rx: mpsc::Receiver<Command>,
    last: Session,
    pub rt: String,
    pub cpu: f64,
    pub focus: bool,
    pub reset: bool,
    pub save_error: Option<String>,
}
impl Client {
    pub fn open(sh: &Shared) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let mut c = Self {
            tx,
            rx,
            last: Session::current(sh),
            rt: String::new(),
            cpu: 0.,
            focus: false,
            reset: false,
            save_error: None,
        };
        c.sync(sh, false)?;
        Ok(c)
    }
    pub fn sync(&mut self, sh: &Shared, save: bool) -> Result<(bool, bool)> {
        let mut ops = vec![];
        if std::mem::take(&mut self.reset) {
            ops.push(Op::Reset);
        }
        let mut reply = None;
        for cmd in self.rx.try_iter() {
            match cmd {
                Command::SetDefault(n) => ops.push(Op::Default(n)),
                Command::MixerOnly(n, on) => ops.push(Op::Policy(n, on)),
                Command::Apply {
                    layout,
                    profile,
                    reply: r,
                    ..
                } => {
                    ops.push(Op::Layout(layout, profile));
                    reply = Some(r);
                }
                Command::Reconcile | Command::Quit => {}
            }
        }
        let current = Session::current(sh);
        let changes = (current != self.last).then(|| Box::new((self.last.clone(), current)));
        let result = call(Request::Frame { changes, ops, save });
        if let Some(reply) = reply {
            let _ = reply.send(
                result
                    .as_ref()
                    .map(|_| ())
                    .map_err(|e| anyhow::anyhow!("{e}")),
            );
        }
        let Response::State(frame) = result? else {
            anyhow::bail!("Unexpected engine response")
        };
        let changed = frame.session.controls(sh, None).is_err();
        if changed {
            *sh.graph.lock().unwrap() = frame.session.graph(sh)?;
            frame.session.apply_settings(sh);
        }
        self.last = frame.session;
        self.rt = frame.rt;
        self.cpu = frame.cpu;
        self.focus = frame.focus;
        self.save_error = frame.save_error;
        *sh.nodes.lock().unwrap() = frame.nodes;
        *sh.links.lock().unwrap() = frame.links;
        *sh.defaults.lock().unwrap() = ["source", "sink"]
            .into_iter()
            .filter_map(|k| frame.defaults.get(k).map(|v| (k, v.clone())))
            .collect();
        *sh.mic_policy.lock().unwrap() = frame.policy;
        *sh.unity_status.lock().unwrap() = frame.unity_status;
        *sh.shortcut_status.lock().unwrap() = frame.shortcuts;
        sh.talk_blocked.store(frame.blocked, Relaxed);
        for e in frame.errors {
            sh.push_error(e);
        }
        sh.mlocked.store(frame.locked, Relaxed);
        sh.gate_open.store(frame.gate, Relaxed);
        sh.gain_reduction_db.fetch_max_nonneg(frame.reduction);
        let now = sh.now_ns();
        for (ch, m) in sh.all_channels().iter().zip(frame.meters) {
            ch.node_id.store(m.id, Relaxed);
            ch.peak.fetch_max_nonneg(m.peak);
            ch.last_active_ns
                .store(if m.active { now } else { 0 }, Relaxed);
            ch.set_state(m.state);
            ch.perf.calls.store(m.perf.calls, Relaxed);
            ch.perf.total_ns.store(
                (m.perf.avg_us * 1000. * m.perf.calls as f64) as u64,
                Relaxed,
            );
            ch.perf
                .max_ns
                .store((m.perf.max_us * 1000.) as u64, Relaxed);
            ch.perf.last_frames.store(m.perf.frames_per_call, Relaxed);
            ch.perf.underruns.store(m.perf.underruns, Relaxed);
            ch.perf.overruns.store(m.perf.overruns, Relaxed);
        }
        Ok((changed, frame.saved))
    }
}

pub fn handle(sh: &Shared, action: Action) {
    use crate::layout::Kind;
    let channels = sh.all_channels();
    match action {
        Action::Mute => {
            sh.mic_mute.fetch_xor(true, Relaxed);
        }
        Action::VolumeUp | Action::VolumeDown => {
            let step = if matches!(action, Action::VolumeUp) {
                1.
            } else {
                -1.
            };
            let link = sh.unity.lock().unwrap().desktop.clone();
            let target = link
                .as_ref()
                .filter(|(bus, _)| sh.defaults.lock().unwrap().get("sink") == Some(bus))
                .map(|(_, out)| out);
            for ch in channels.iter().filter(|c| {
                c.port.kind == Kind::Speakers && target.is_none_or(|id| &c.node_name == id)
            }) {
                ch.gain_db
                    .store((ch.gain_db.load() + step).clamp(-60., 12.));
            }
        }
        Action::TalkStart if sh.ptt.load(Relaxed) => sh.talk_blocked.store(false, Relaxed),
        Action::TalkEnd if sh.ptt.load(Relaxed) => sh.talk_blocked.store(true, Relaxed),
        _ => {}
    }
}

pub fn serve(
    listener: UnixListener,
    sh: Arc<Shared>,
    tx: crate::engine::Sender,
    path: &Path,
    thread: &std::thread::JoinHandle<Result<()>>,
) -> Result<()> {
    #[cfg(target_os = "linux")]
    use std::os::fd::AsRawFd;
    let mut saved = Session::current(&sh);
    let mut last_save = Instant::now();
    let mut error = None;
    let mut notify = false;
    let mut cpu = perf::CpuSampler::new();
    let mut probe = Instant::now();
    let mut rt = perf::rt_summary();
    let mut focus = false;
    let mut running = true;
    #[cfg(target_os = "linux")]
    crate::desktop::start(sh.clone());
    #[cfg(not(target_os = "linux"))]
    let mut desktop = crate::desktop::Desktop::new(&sh);
    #[cfg(not(target_os = "linux"))]
    listener.set_nonblocking(true)?;
    while running && !thread.is_finished() {
        if probe.elapsed() >= Duration::from_secs(1) {
            rt = perf::rt_summary();
            cpu.sample();
            probe = Instant::now();
        }
        if last_save.elapsed() >= Duration::from_millis(250) {
            match saved.save_changes(&sh, path, false) {
                Ok(written) => {
                    notify |= written;
                    error = None;
                }
                Err(e) => error = Some(e.to_string()),
            }
            last_save = Instant::now();
        }
        #[cfg(not(target_os = "linux"))]
        let (mut stream, _) = {
            if let Some(a) = desktop.tick(&sh) {
                if matches!(a, Action::Stop) {
                    break;
                }
                handle(&sh, a);
            }
            match listener.accept() {
                Ok(pair) => {
                    pair.0.set_nonblocking(false)?;
                    pair
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(4));
                    continue;
                }
                Err(e) => return Err(e.into()),
            }
        };
        #[cfg(target_os = "linux")]
        let (mut stream, _) = {
            let mut poll = libc::pollfd {
                fd: listener.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            if unsafe { libc::poll(&mut poll, 1, 100) } <= 0 {
                continue;
            }
            listener.accept()?
        };
        stream.set_read_timeout(Some(Duration::from_secs(2)))?;
        stream.set_write_timeout(Some(Duration::from_secs(2)))?;
        let response = (|| -> Result<Response> {
            let mut bytes = vec![];
            (&stream).take(16 << 20).read_to_end(&mut bytes)?;
            let req: Request = serde_json::from_slice(&bytes)?;
            let send = |cmd| {
                tx.send(cmd)
                    .map_err(|_| anyhow::anyhow!("Audio engine disconnected"))
            };
            match req {
                Request::Check(p) => {
                    ensure!(
                        std::path::absolute(path)? == p,
                        "The running engine uses {}. Stop it before changing configs.",
                        path.display()
                    );
                    return Ok(Response::Message("Ready".into()));
                }
                Request::Action(a) => {
                    match a {
                        Action::Show => focus = true,
                        Action::Stop => running = false,
                        _ => handle(&sh, a),
                    }
                    return Ok(Response::Message(format!(
                        "MixWire engine {} · {} channels · {:?}",
                        std::process::id(),
                        sh.all_channels().len(),
                        a
                    )));
                }
                Request::Frame { changes, ops, save } => {
                    if let Some(pair) = changes {
                        let (prev, next) = *pair;
                        if next.controls(&sh, Some(&prev))? {
                            send(Command::Reconcile)?;
                        }
                    }
                    for op in ops {
                        match op {
                            Op::Default(n) => send(Command::SetDefault(n))?,
                            Op::Policy(n, v) => send(Command::MixerOnly(n, v))?,
                            Op::Reset => sh.reset_perf(),
                            Op::Layout(layout, profile) => {
                                let (reply, rx) = mpsc::channel();
                                send(Command::Apply {
                                    layout,
                                    profile,
                                    path: path.to_owned(),
                                    reply,
                                })?;
                                rx.recv_timeout(Duration::from_secs(3))??;
                            }
                        }
                    }
                    if save {
                        saved.save_changes(&sh, path, true)?;
                        notify = true;
                        error = None;
                    }
                }
            }
            let now = sh.now_ns();
            Ok(Response::State(Box::new(Frame {
                session: Session::current(&sh),
                meters: sh
                    .all_channels()
                    .iter()
                    .map(|ch| Meter {
                        id: ch.node_id.load(Relaxed),
                        peak: ch.peak.swap(0.),
                        active: ch.active_within(now, 250_000_000),
                        perf: ch.perf.snapshot(),
                        state: ch.state(),
                    })
                    .collect(),
                defaults: sh
                    .defaults
                    .lock()
                    .unwrap()
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.clone()))
                    .collect(),
                nodes: sh.nodes.lock().unwrap().clone(),
                links: sh.links.lock().unwrap().clone(),
                policy: sh.mic_policy.lock().unwrap().clone(),
                unity_status: sh.unity_status.lock().unwrap().clone(),
                shortcuts: sh.shortcut_status.lock().unwrap().clone(),
                blocked: sh.talk_blocked.load(Relaxed),
                errors: std::mem::take(&mut *sh.errors.lock().unwrap()),
                locked: sh.mlocked.load(Relaxed),
                rt: rt.clone(),
                cpu: cpu.percent,
                gate: sh.gate_open.load(Relaxed),
                reduction: sh.gain_reduction_db.swap(0.),
                focus: std::mem::take(&mut focus),
                saved: std::mem::take(&mut notify),
                save_error: error.clone(),
            })))
        })()
        .unwrap_or_else(|e| Response::Error(e.to_string()));
        let _ = stream.write_all(&serde_json::to_vec(&response)?);
    }
    let _ = fs::remove_file(socket()?);
    saved.save_changes(&sh, path, false)?;
    Ok(())
}
