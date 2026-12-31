use crate::{service::Action, shared::Shared};
#[cfg(windows)]
use anyhow::ensure;
#[cfg(target_os = "macos")]
use anyhow::Context;
use anyhow::Result;
use global_hotkey::{
    hotkey::{Code, HotKey, Modifiers},
    GlobalHotKeyEvent, GlobalHotKeyManager, HotKeyState,
};
use std::{path::PathBuf, sync::atomic::Ordering::Relaxed, time::Duration};
use tray_icon::{
    menu::{Menu, MenuEvent, MenuItem},
    TrayIcon, TrayIconBuilder,
};
use winit::{
    application::ApplicationHandler,
    event_loop::{ActiveEventLoop, EventLoop},
    platform::pump_events::EventLoopExtPumpEvents,
};
pub fn launcher() -> Result<PathBuf> {
    Ok(std::env::current_exe()?)
}

#[cfg(windows)]
const RUN: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
#[cfg(windows)]
fn registry() -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let mut cmd = std::process::Command::new("reg.exe");
    cmd.creation_flags(0x08000000);
    cmd
}
#[cfg(windows)]
pub fn autostart() -> bool {
    registry()
        .args(["query", RUN, "/v", "MixWire"])
        .output()
        .is_ok_and(|o| o.status.success())
}
#[cfg(windows)]
pub fn set_autostart(on: bool) -> Result<()> {
    let output = if on {
        registry()
            .args([
                "add",
                RUN,
                "/v",
                "MixWire",
                "/t",
                "REG_SZ",
                "/d",
                &format!("\"{}\" --engine", launcher()?.display()),
                "/f",
            ])
            .output()?
    } else {
        registry()
            .args(["delete", RUN, "/v", "MixWire", "/f"])
            .output()?
    };
    ensure!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(())
}
#[cfg(target_os = "macos")]
fn agent() -> Result<PathBuf> {
    Ok(
        PathBuf::from(std::env::var_os("HOME").context("Missing home directory")?)
            .join("Library/LaunchAgents/io.github.ejb1123.MixWire.plist"),
    )
}
#[cfg(target_os = "macos")]
pub fn autostart() -> bool {
    agent().is_ok_and(|p| p.is_file())
}
#[cfg(target_os = "macos")]
pub fn set_autostart(on: bool) -> Result<()> {
    use std::{fs, io::Write};
    let file = agent()?;
    if !on {
        fs::remove_file(file)?;
        return Ok(());
    }
    fs::create_dir_all(file.parent().unwrap())?;
    let exe = launcher()?
        .display()
        .to_string()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<plist version="1.0"><dict>
<key>Label</key><string>io.github.ejb1123.MixWire</string>
<key>ProgramArguments</key><array><string>{exe}</string><string>--engine</string></array>
<key>RunAtLoad</key><true/>
</dict></plist>"#
    );
    fs::File::create_new(file)?.write_all(plist.as_bytes())?;
    Ok(())
}
pub fn sound_settings() -> Result<()> {
    #[cfg(windows)]
    std::process::Command::new("explorer.exe")
        .arg("ms-settings:sound")
        .spawn()?;
    #[cfg(target_os = "macos")]
    std::process::Command::new("open")
        .arg("x-apple.systempreferences:com.apple.Sound-Settings.extension")
        .spawn()?;
    Ok(())
}
fn tray() -> Result<TrayIcon> {
    let menu = Menu::new();
    for (id, label) in [
        ("open", "Open MixWire"),
        ("mute", "Toggle microphone mute"),
        ("up", "Output +1 dB"),
        ("down", "Output −1 dB"),
        ("stop", "Stop audio engine"),
    ] {
        menu.append(&MenuItem::with_id(id, label, true, None))?;
    }
    let app = crate::icon::window();
    let icon = tray_icon::Icon::from_rgba(app.rgba, app.width, app.height)?;
    Ok(TrayIconBuilder::new()
        .with_tooltip("MixWire")
        .with_icon(icon)
        .with_menu(Box::new(menu))
        .build()?)
}
#[derive(Default)]
struct App {
    tray: Option<TrayIcon>,
    error: Option<String>,
}
impl ApplicationHandler for App {
    fn resumed(&mut self, _: &ActiveEventLoop) {
        if self.tray.is_none() {
            match tray() {
                Ok(t) => self.tray = Some(t),
                Err(e) => self.error = Some(e.to_string()),
            }
        }
    }
    fn window_event(
        &mut self,
        _: &ActiveEventLoop,
        _: winit::window::WindowId,
        _: winit::event::WindowEvent,
    ) {
    }
}
struct Bindings {
    manager: GlobalHotKeyManager,
    keys: Vec<HotKey>,
}
impl Drop for Bindings {
    fn drop(&mut self) {
        let _ = self.manager.unregister_all(&self.keys);
    }
}
fn register() -> Result<Bindings> {
    let mut b = Bindings {
        manager: GlobalHotKeyManager::new()?,
        keys: vec![],
    };
    for code in [Code::KeyM, Code::ArrowUp, Code::ArrowDown, Code::Space] {
        let key = HotKey::new(Some(Modifiers::CONTROL | Modifiers::ALT), code);
        b.manager.register(key)?;
        b.keys.push(key);
    }
    Ok(b)
}
pub struct Desktop {
    events: Option<EventLoop<()>>,
    app: App,
    keys: Option<Bindings>,
}
impl Desktop {
    pub fn new(sh: &Shared) -> Self {
        let mut builder = EventLoop::builder();
        #[cfg(target_os = "macos")]
        {
            use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
            builder.with_activation_policy(ActivationPolicy::Accessory);
        }
        let events = builder
            .build()
            .map_err(|e| sh.push_error(format!("Desktop unavailable: {e}")))
            .ok();
        Self {
            events,
            app: App::default(),
            keys: None,
        }
    }
    pub fn tick(&mut self, sh: &Shared) -> Option<Action> {
        self.events
            .as_mut()?
            .pump_app_events(Some(Duration::ZERO), &mut self.app);
        if let Some(e) = self.app.error.take() {
            sh.push_error(e);
        }
        if sh.shortcuts.load(Relaxed) && self.keys.is_none() {
            match register() {
                Ok(b) => {
                    self.keys = Some(b);
                    *sh.shortcut_status.lock().unwrap() =
                        "Ctrl+Alt with M, ↑, ↓ or Space to talk".into();
                }
                Err(e) => {
                    sh.shortcuts.store(false, Relaxed);
                    *sh.shortcut_status.lock().unwrap() =
                        format!("Shortcut registration failed: {e}");
                }
            }
        } else if !sh.shortcuts.load(Relaxed) && self.keys.take().is_some() {
            if sh.ptt.load(Relaxed) {
                sh.talk_blocked.store(true, Relaxed);
            }
            sh.shortcut_status.lock().unwrap().clear();
        }
        if let Some(b) = &self.keys {
            while let Ok(event) = GlobalHotKeyEvent::receiver().try_recv() {
                let pressed = event.state() == HotKeyState::Pressed;
                match b.keys.iter().position(|key| key.id() == event.id()) {
                    Some(0) if pressed => return Some(Action::Mute),
                    Some(1) if pressed => return Some(Action::VolumeUp),
                    Some(2) if pressed => return Some(Action::VolumeDown),
                    Some(3) => {
                        return Some(if pressed {
                            Action::TalkStart
                        } else {
                            Action::TalkEnd
                        })
                    }
                    _ => {}
                }
            }
        }
        let event = MenuEvent::receiver().try_recv().ok()?;
        match event.id.0.as_str() {
            "open" => {
                std::thread::spawn(|| {
                    if let Ok(bin) = launcher() {
                        let mut cmd = std::process::Command::new(bin);
                        if let Some(path) = <crate::Cli as clap::Parser>::parse().config {
                            cmd.arg("--config").arg(path);
                        }
                        let _ = cmd.status();
                    }
                });
                None
            }
            "mute" => Some(Action::Mute),
            "up" => Some(Action::VolumeUp),
            "down" => Some(Action::VolumeDown),
            "stop" => Some(Action::Stop),
            _ => None,
        }
    }
}
