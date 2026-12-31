//! Stable device identities are separate from editable labels and PipeWire global IDs.
use crate::{
    config::Config,
    shared::{slug, Channel},
};
use anyhow::{ensure, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        Arc,
    },
};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum Kind {
    Capture,
    PlaybackBus,
    Speakers,
    Recording,
}
impl Kind {
    pub const ALL: [Self; 4] = [
        Self::Capture,
        Self::PlaybackBus,
        Self::Speakers,
        Self::Recording,
    ];
    pub fn input(self) -> bool {
        matches!(self, Self::Capture | Self::PlaybackBus)
    }
    pub fn uses_endpoint(self) -> bool {
        !cfg!(target_os = "linux") || !self.virtual_device()
    }
    pub fn virtual_device(self) -> bool {
        matches!(self, Self::PlaybackBus | Self::Recording)
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Capture => "Hardware input",
            Self::PlaybackBus => "Virtual input",
            Self::Speakers => "Hardware output",
            Self::Recording => "Virtual output",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Port {
    pub id: String,
    pub name: String,
    pub kind: Kind,
    pub enabled: bool,
    pub mono: bool,
    pub process: bool,
    pub target: String,
}

impl Port {
    pub fn new(name: &str, kind: Kind) -> Self {
        Self {
            id: format!("voicemeter.{}", slug(name)),
            name: name.to_owned(),
            kind,
            enabled: true,
            mono: false,
            process: false,
            target: String::new(),
        }
    }
    pub fn route_key(&self) -> String {
        let direction = if self.kind.input() { "Input" } else { "Output" };
        format!("Stream/{direction}/Audio|{}", self.id)
    }
    pub fn description(&self) -> String {
        format!("MixWire {}", self.name)
    }
}

#[derive(Clone, Default, Debug, PartialEq, Serialize, Deserialize)]
pub struct Layout {
    pub ports: Vec<Port>,
    pub sends: BTreeSet<(String, String)>,
}
impl Layout {
    pub fn starter(cfg: &Config) -> Self {
        let mut layout = Self::default();
        let mut mic = Port::new("Microphone", Kind::Capture);
        mic.id = "voicemeter.mic-in".into();
        mic.target = cfg.mic.target.clone();
        mic.mono = true;
        mic.process = true;
        layout.ports.push(mic);
        for bus in &cfg.bus {
            let port = Port::new(&bus.name, Kind::PlaybackBus);
            layout
                .sends
                .insert((port.id.clone(), "voicemeter.master".into()));
            layout.ports.push(port);
        }
        let mut main = Port::new("Main", Kind::Speakers);
        main.id = "voicemeter.master".into();
        main.target = cfg.output.target.clone();
        let mut voice = Port::new("Processed Mic", Kind::Recording);
        voice.id = "voicemeter.mic".into();
        voice.mono = true;
        let mut stream = Port::new("Stream Mix", Kind::Recording);
        stream.id = "voicemeter.stream".into();
        layout.ports.extend([main, voice, stream]);
        layout
            .sends
            .insert(("voicemeter.mic-in".into(), "voicemeter.mic".into()));
        layout
    }
    pub fn validate(&self) -> Result<()> {
        let mut ids = BTreeSet::new();
        let mut names = BTreeSet::new();
        for p in &self.ports {
            ensure!(
                p.id.starts_with("voicemeter.")
                    && p.id.len() > 11
                    && p.id
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-')
                    && ids.insert(&p.id),
                "Duplicate or invalid device ID for {}",
                p.name
            );
            ensure!(
                !p.name.trim().is_empty()
                    && !p.name.chars().any(char::is_control)
                    && names.insert(p.name.trim().to_lowercase()),
                "Give each device a unique name"
            );
            ensure!(
                !p.target.contains('\0') && !p.target.starts_with("voicemeter."),
                "Choose an external hardware device"
            );
            ensure!(
                !p.process || (p.mono && p.kind.input()),
                "Mic processing requires a mono input"
            );
        }
        let inputs = self
            .ports
            .iter()
            .filter(|p| p.enabled && p.kind.input())
            .count();
        let outputs = self
            .ports
            .iter()
            .filter(|p| p.enabled && !p.kind.input())
            .count();
        ensure!(
            inputs <= 256 && outputs <= 256 && inputs * outputs <= 1024,
            "Layout exceeds the audio buffer limit"
        );
        for (a, b) in &self.sends {
            ensure!(
                self.ports.iter().any(|p| p.id == *a && p.kind.input())
                    && self.ports.iter().any(|p| p.id == *b && !p.kind.input()),
                "Invalid patch from {a} to {b}"
            );
        }
        Ok(())
    }
    pub fn add(&mut self, name: &str, kind: Kind) -> Result<()> {
        let mut port = Port::new(name.trim(), kind);
        let base = port.id.clone();
        for n in 2.. {
            if !self.ports.iter().any(|p| p.id == port.id) {
                break;
            }
            port.id = format!("{base}-{n}");
        }
        if kind == Kind::PlaybackBus {
            if let Some(out) = self
                .ports
                .iter()
                .find(|p| p.enabled && p.kind == Kind::Speakers)
            {
                self.sends.insert((port.id.clone(), out.id.clone()));
            }
        }
        self.ports.push(port);
        self.validate()
    }
    pub fn remove(&mut self, id: &str) {
        self.ports.retain(|p| p.id != id);
        self.sends.retain(|(a, b)| a != id && b != id);
    }
}

#[derive(Clone, Default)]
pub struct Graph {
    pub channels: Vec<Arc<Channel>>,
    pub edges: BTreeMap<(String, String), Arc<AtomicBool>>,
}

impl Graph {
    pub fn build(layout: &Layout, previous: &Self) -> Self {
        let mut graph = Self::default();
        for port in &layout.ports {
            let old = previous.channels.iter().find(|c| c.node_name == port.id);
            let ch = if let Some(ch) = old.filter(|c| c.port == *port) {
                ch.clone()
            } else {
                let ch = Channel::new(port.clone());
                if let Some(old) = old {
                    ch.gain_db.store(old.gain_db.load());
                    ch.muted.store(old.muted.load(Relaxed), Relaxed);
                    ch.fx.store(old.fx.load());
                    *ch.position.lock().unwrap() = *old.position.lock().unwrap();
                }
                ch
            };
            graph.channels.push(ch);
        }
        for a in layout.ports.iter().filter(|p| p.kind.input()) {
            for b in layout.ports.iter().filter(|p| !p.kind.input()) {
                let pair = (a.id.clone(), b.id.clone());
                let edge = previous
                    .edges
                    .get(&pair)
                    .cloned()
                    .unwrap_or_else(|| Arc::new(AtomicBool::new(layout.sends.contains(&pair))));
                graph.edges.insert(pair, edge);
            }
        }
        graph
    }
    pub fn layout(&self) -> Layout {
        Layout {
            ports: self.channels.iter().map(|ch| ch.port.clone()).collect(),
            sends: self
                .edges
                .iter()
                .filter(|(_, on)| on.load(Relaxed))
                .map(|(k, _)| k.clone())
                .collect(),
        }
    }
    pub fn edge(&self, a: &Channel, b: &Channel) -> Arc<AtomicBool> {
        self.edges[&(a.node_name.clone(), b.node_name.clone())].clone()
    }
    pub fn active(&self) -> impl Iterator<Item = &Arc<Channel>> {
        self.channels.iter().filter(|ch| ch.port.enabled)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_add_preserves_stream_identity_and_routes() {
        let mut layout = Layout::starter(&Config::default());
        let graph = Graph::build(&layout, &Graph::default());
        layout.add("Podcast", Kind::Recording).unwrap();
        layout.add("Browser", Kind::PlaybackBus).unwrap();
        let new = Graph::build(&layout, &graph);
        for (old, current) in graph.channels.iter().zip(&new.channels) {
            assert!(Arc::ptr_eq(old, current));
        }
        for (key, flag) in &graph.edges {
            assert!(Arc::ptr_eq(flag, &new.edges[key]));
        }
        assert!(new
            .layout()
            .sends
            .contains(&("voicemeter.browser".into(), "voicemeter.master".into())));
        assert!(!new
            .layout()
            .sends
            .iter()
            .any(|(_, out)| out == "voicemeter.podcast"));
    }

    #[test]
    fn rejects_bad_routes_and_duplicate_devices() {
        let mut layout = Layout::default();
        layout.add("Desk", Kind::Capture).unwrap();
        assert!(layout.clone().add("desk", Kind::PlaybackBus).is_err());
        layout
            .sends
            .insert(("voicemeter.desk".into(), "voicemeter.desk".into()));
        assert!(layout.validate().is_err());
    }
}

impl Layout {
    /// Move among visible peers without moving hidden or unrelated ports.
    pub fn move_strip(&mut self, id: &str, delta: isize) -> bool {
        let Some(src) = self.ports.iter().find(|p| p.id == id && p.enabled) else {
            return false;
        };
        let indexes: Vec<_> = self
            .ports
            .iter()
            .enumerate()
            .filter_map(|(i, p)| (p.kind == src.kind && p.enabled).then_some(i))
            .collect();
        let from = indexes
            .iter()
            .position(|&i| self.ports[i].id == id)
            .unwrap();
        let to = from.saturating_add_signed(delta).min(indexes.len() - 1);
        if from < to {
            for i in from..to {
                self.ports.swap(indexes[i], indexes[i + 1]);
            }
        } else {
            for i in (to..from).rev() {
                self.ports.swap(indexes[i], indexes[i + 1]);
            }
        }
        from != to
    }
}

#[test]
fn move_keeps_live_channels_and_sends() {
    let mut layout = Layout::starter(&Default::default());
    let first = Graph::build(&layout, &Graph::default());
    let game = first
        .active()
        .find(|x| x.node_name == "voicemeter.game")
        .unwrap();
    game.fx.store(crate::effects::Fx {
        limit: -8,
        ..Default::default()
    });
    let original = layout.clone();
    assert!(!layout.move_strip(&game.node_name, -1));
    assert!(layout.move_strip(&game.node_name, 2));
    let moved = Graph::build(&layout, &first);
    assert!(Arc::ptr_eq(
        moved
            .active()
            .filter(|x| x.port.kind == Kind::PlaybackBus)
            .nth(2)
            .unwrap(),
        game
    ));
    assert_eq!(moved.layout().sends, original.sends);
    assert!(layout.move_strip(&game.node_name, -2));
    assert!(layout == original);
}
