//! Optional Linux desktop integration. The audio server also runs without D-Bus.
use crate::{
    service::{self, Action},
    shared::Shared,
};
use anyhow::{ensure, Context, Result};
use futures_util::StreamExt;
use ksni::blocking::TrayMethods;
use std::{
    fs,
    path::PathBuf,
    sync::{atomic::Ordering::Relaxed, Arc},
    time::Duration,
};

pub fn launcher() -> Result<PathBuf> {
    Ok(std::env::var_os("APPIMAGE")
        .or_else(|| std::env::var_os("MIXWIRE_LAUNCHER"))
        .map(PathBuf::from)
        .unwrap_or(std::env::current_exe()?))
}

pub struct Tray;
impl Tray {
    fn open(&self) {
        std::thread::spawn(|| {
            if let Ok(exe) = launcher() {
                let mut cmd = std::process::Command::new(exe);
                if let Ok(args) = <crate::Cli as clap::Parser>::try_parse() {
                    if let Some(p) = args.config {
                        cmd.arg("--config").arg(p);
                    }
                }
                let _ = cmd.status();
            }
        });
    }
}
impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "mixwire".into()
    }
    fn title(&self) -> String {
        "MixWire".into()
    }
    fn icon_name(&self) -> String {
        "audio-input-microphone".into()
    }
    fn activate(&mut self, _: i32, _: i32) {
        self.open();
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        use ksni::menu::StandardItem;
        let item = |label: &str, a| {
            StandardItem {
                label: label.into(),
                activate: Box::new(move |_: &mut Self| {
                    let _ = service::control(a);
                }),
                ..Default::default()
            }
            .into()
        };
        vec![
            StandardItem {
                label: "Open MixWire".into(),
                activate: Box::new(|t: &mut Self| t.open()),
                ..Default::default()
            }
            .into(),
            item("Toggle microphone mute", Action::Mute),
            item("Output +1 dB", Action::VolumeUp),
            item("Output −1 dB", Action::VolumeDown),
            ksni::MenuItem::Separator,
            item("Stop audio engine", Action::Stop),
        ]
    }
}

fn autostart_path() -> Result<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".config")))
        .context("Cannot find config directory")?;
    Ok(base.join("autostart/io.github.ejb1123.MixWire.desktop"))
}
pub fn autostart() -> bool {
    autostart_path().is_ok_and(|p| p.is_file())
}
pub fn set_autostart(on: bool) -> Result<()> {
    ensure!(
        !std::path::Path::new("/.flatpak-info").exists(),
        "Use your desktop's Startup Applications for the Flatpak"
    );
    let path = autostart_path()?;
    if !on {
        ensure!(
            fs::read_to_string(&path)?.contains("X-MixWire-Managed=true"),
            "This startup entry is managed externally"
        );
        fs::remove_file(path)?;
        return Ok(());
    }
    let bin = launcher()?;
    let bin = bin.to_str().context("Invalid executable path")?;
    ensure!(
        !bin.contains(['\n', '\r', '"', '`', '$', '\\']),
        "Unsupported characters in executable path"
    );
    let entry=format!("[Desktop Entry]\nType=Application\nName=MixWire\nExec=\"{}\" --engine\nTerminal=false\nX-MixWire-Managed=true\n",bin.replace('%',"%%"));
    fs::create_dir_all(path.parent().unwrap())?;
    use std::io::Write;
    fs::File::create_new(path)?.write_all(entry.as_bytes())?;
    Ok(())
}
pub fn start(sh: Arc<Shared>) {
    std::thread::spawn(move || {
        let tray = Tray
            .disable_dbus_name(std::path::Path::new("/.flatpak-info").exists())
            .spawn();
        if let Err(e) = &tray {
            sh.push_error(format!("Tray unavailable: {e}"));
        }
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        loop {
            if sh.shortcuts.load(Relaxed) {
                *sh.shortcut_status.lock().unwrap() = "Waiting for desktop approval…".into();
                let result = rt.block_on(shortcuts(&sh));
                if let Err(e) = result {
                    *sh.shortcut_status.lock().unwrap() = format!("Shortcuts unavailable: {e}");
                    sh.shortcuts.store(false, Relaxed);
                }
                if sh.ptt.load(Relaxed) {
                    sh.talk_blocked.store(true, Relaxed);
                }
            }
            std::thread::sleep(Duration::from_millis(150));
        }
    });
}
async fn shortcuts(sh: &Shared) -> Result<()> {
    use ashpd::desktop::global_shortcuts::{GlobalShortcuts, NewShortcut};
    let portal = GlobalShortcuts::new().await?;
    let session = portal.create_session().await?;
    let path = serde_json::to_value(&session)?;
    let mut down = portal.receive_activated().await?;
    let mut up = portal.receive_deactivated().await?;
    let mut closed = session.receive_closed().await?;
    let bindings = [
        ("mute", "Toggle microphones", "CTRL+ALT+m"),
        ("up", "Raise outputs", "CTRL+ALT+Up"),
        ("down", "Lower outputs", "CTRL+ALT+Down"),
        ("talk", "Hold to talk", "CTRL+ALT+space"),
    ]
    .map(|(id, label, key)| NewShortcut::new(id, label).preferred_trigger(key));
    let response = portal
        .bind_shortcuts(&session, &bindings, None)
        .await?
        .response()?;
    let info = response
        .shortcuts()
        .iter()
        .map(|s| format!("{}  {}", s.description(), s.trigger_description()))
        .collect::<Vec<_>>()
        .join("  ·  ");
    ensure!(!info.is_empty(), "Desktop did not assign shortcuts");
    *sh.shortcut_status.lock().unwrap() = info;
    while sh.shortcuts.load(Relaxed) {
        tokio::select! {
            Some(event)=down.next()=>{
                if path.as_str()!=Some(event.session_handle().as_str()){continue;}
                match event.shortcut_id(){
                    "mute"=>service::handle(sh,Action::Mute),
                    "up"=>service::handle(sh,Action::VolumeUp),
                    "down"=>service::handle(sh,Action::VolumeDown),
                    "talk" if sh.ptt.load(Relaxed)=>service::handle(sh,Action::TalkStart),
                    _=>{}
                }
            }
            Some(event)=up.next()=>{
                if path.as_str()==Some(event.session_handle().as_str()) && event.shortcut_id()=="talk" && sh.ptt.load(Relaxed){service::handle(sh,Action::TalkEnd);}
            }
            _=closed.next()=>anyhow::bail!("Desktop ended the shortcut session"),
            _=tokio::time::sleep(Duration::from_millis(150))=>{}
        }
    }
    *sh.shortcut_status.lock().unwrap() = String::new();
    session.close().await?;
    Ok(())
}
