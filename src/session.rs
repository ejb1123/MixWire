//! Only stable names go on disk. Object serials are valid for one graph lifetime.
use crate::shared::{NodeInfo, Shared};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, path::Path, sync::atomic::Ordering::Relaxed};

#[derive(Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    layout: Option<crate::layout::Layout>,
    routes: BTreeMap<String, String>,
    strips: BTreeMap<String, Strip>,
    monitor_db: f32,
}

#[derive(PartialEq, Serialize, Deserialize)]
struct Strip {
    gain_db: f32,
    muted: bool,
    #[serde(default)]
    main: bool,
    #[serde(default)]
    stream: bool,
}

impl Session {
    pub fn current(shared: &Shared) -> Self {
        Self::capture(shared, &shared.graph.lock().unwrap())
    }

    pub fn save_changes(&mut self, shared: &Shared, path: &Path, force: bool) -> Result<bool> {
        let next = Self::current(shared);
        if !force && *self == next {
            return Ok(false);
        }
        next.save(path)?;
        *self = next;
        Ok(true)
    }

    pub fn capture(shared: &Shared, graph: &crate::layout::Graph) -> Self {
        let mut state = Self {
            layout: Some(graph.layout()),
            routes: shared.routes.lock().unwrap().clone(),
            monitor_db: shared.monitor_gain_db.load(),
            ..Default::default()
        };
        for ch in &graph.channels {
            state.strips.insert(
                ch.node_name.clone(),
                Strip {
                    gain_db: ch.gain_db.load(),
                    muted: ch.muted.load(Relaxed),
                    main: false,
                    stream: false,
                },
            );
        }
        state
    }
    pub fn assign_hardware(&mut self, layout: &crate::layout::Layout) {
        self.routes.retain(|key, _| {
            !key.starts_with("Stream/Input/Audio|voicemeter.")
                && !key.starts_with("Stream/Output/Audio|voicemeter.")
        });
        for p in layout.ports.iter().filter(|p| !p.kind.virtual_device()) {
            if !p.target.is_empty() {
                self.routes.insert(p.route_key(), p.target.clone());
            }
        }
    }
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(tmp, path)?;
        Ok(())
    }
    pub fn read(path: &Path) -> Result<Self> {
        serde_json::from_slice(&fs::read(path)?).context("Invalid mixer profile")
    }
    pub fn graph(&self, shared: &Shared) -> Result<crate::layout::Graph> {
        use crate::layout::{Graph, Kind};
        let layout = self
            .layout
            .clone()
            .unwrap_or_else(|| shared.graph.lock().unwrap().layout());
        layout.validate()?;
        let graph = Graph::build(&layout, &Graph::default());
        for ch in &graph.channels {
            if let Some(s) = self.strips.get(&ch.node_name) {
                ch.gain_db.store(s.gain_db.clamp(-60., 12.));
                ch.muted.store(s.muted, Relaxed);
                if self.layout.is_none() {
                    let src = if ch.node_name == "voicemeter.mic" {
                        "voicemeter.mic-in"
                    } else {
                        &ch.node_name
                    };
                    for (id, on) in [
                        (
                            "voicemeter.master",
                            s.main && ch.port.kind == Kind::PlaybackBus,
                        ),
                        ("voicemeter.stream", s.stream),
                    ] {
                        if let Some(edge) = graph.edges.get(&(src.to_owned(), id.into())) {
                            edge.store(on, Relaxed);
                        }
                    }
                }
            }
        }
        Ok(graph)
    }
    pub fn apply_settings(&self, shared: &Shared) {
        *shared.routes.lock().unwrap() = self.routes.clone();
        shared
            .monitor_gain_db
            .store(self.monitor_db.clamp(-60., 12.));
    }
}
impl Shared {
    // A virtual system default cannot also be the mixer's physical endpoint.
    // Keep the device currently in use instead of letting policy pick a different card.
    pub fn pin_hardware(&self, direction: &str) {
        use crate::layout::Kind;
        let kind = if direction == "source" {
            Kind::Capture
        } else {
            Kind::Speakers
        };
        for ch in self.all_channels().iter().filter(|ch| ch.port.kind == kind) {
            let id = ch.node_id.load(Relaxed);
            let peer = if kind == Kind::Capture {
                self.source_of(id)
            } else {
                self.destination_of(id)
            };
            let Some(peer) = peer else { continue };
            let nodes = self.nodes.lock().unwrap();
            let Some(device) = nodes.get(&peer) else {
                continue;
            };
            if device.is_ours()
                || device.name.is_empty()
                || device.default_direction() != Some(direction)
            {
                continue;
            }
            let mut routes = self.routes.lock().unwrap();
            let key = ch.port.route_key();
            let target = routes.get(&key).unwrap_or(&ch.port.target);
            if target.is_empty() || target == "-1" {
                routes.insert(key, device.name.clone());
            }
        }
    }
    pub fn load_session(&self, path: &Path) -> Result<()> {
        if !path.try_exists()? {
            return Ok(());
        }
        let session = Session::read(path)?;
        let graph = session.graph(self)?;
        session.apply_settings(self);
        *self.graph.lock().unwrap() = graph;
        Ok(())
    }
    pub fn save_session(&self, path: &Path) -> Result<()> {
        Session::capture(self, &self.graph.lock().unwrap()).save(path)
    }
}

impl NodeInfo {
    pub fn route_key(&self) -> Option<String> {
        let identity = if self.is_ours() || self.app_name.is_empty() {
            &self.name
        } else {
            &self.app_name
        };
        (!identity.is_empty()).then(|| format!("{}|{}", self.media_class, identity))
    }

    fn accepts(&self, target: &NodeInfo) -> bool {
        !(self.is_ours() && target.is_ours())
            && !target.name.is_empty()
            && !target.serial.is_empty()
            && matches!(
                (self.media_class.as_str(), target.media_class.as_str()),
                ("Stream/Output/Audio", "Audio/Sink")
                    | (
                        "Stream/Input/Audio",
                        "Audio/Source" | "Audio/Source/Virtual"
                    )
            )
    }
}

#[derive(Default)]
pub struct Router {
    // Stream serial -> target serial. Reapply only when an endpoint changes.
    applied: BTreeMap<String, String>,
    pub metadata_id: Option<u32>,
}

impl Router {
    pub fn reconcile(&mut self, shared: &Shared, mut set: impl FnMut(u32, Option<&str>)) {
        let nodes = shared.nodes.lock().unwrap();
        let routes = shared.routes.lock().unwrap();
        let mut next = BTreeMap::new();
        for stream in nodes
            .values()
            .filter(|n| n.media_class.starts_with("Stream/") && !n.serial.is_empty())
        {
            let Some(key) = stream.route_key() else {
                continue;
            };
            let old = self.applied.get(&stream.serial);
            if let Some(name) = routes.get(&key) {
                if name == "-1" {
                    if old != Some(name) {
                        set(stream.id, Some("-1"));
                    }
                    next.insert(stream.serial.clone(), name.clone());
                } else if let Some(target) = nodes
                    .values()
                    .find(|n| n.name == *name && stream.accepts(n))
                {
                    if old != Some(&target.serial) {
                        set(stream.id, Some(&target.serial));
                    }
                    next.insert(stream.serial.clone(), target.serial.clone());
                }
            } else if old.is_some() {
                set(stream.id, None);
            }
        }
        self.applied = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: u32, class: &str, name: &str) -> NodeInfo {
        NodeInfo {
            id,
            serial: (id + 100).to_string(),
            media_class: class.into(),
            name: name.into(),
            ..Default::default()
        }
    }

    #[test]
    fn autosave_retries_and_restores_only_mix_changes() {
        let shared = Shared::new(&Default::default());
        let mut last = Session::current(&shared);
        let dir = std::env::temp_dir().join(format!("vm-autosave-{}", std::process::id()));
        let path = dir.join("mix.json");
        let ch = shared.all_channels()[0].clone();
        ch.peak.store(0.7);
        assert!(!last.save_changes(&shared, &path, false).unwrap());
        ch.muted.store(true, Relaxed);
        ch.gain_db.store(-11.);
        shared.monitor_gain_db.store(-14.);
        shared.routes.lock().unwrap().insert(
            "Stream/Output/Audio|Player".into(),
            "voicemeter.game".into(),
        );
        shared
            .graph
            .lock()
            .unwrap()
            .edges
            .values()
            .next()
            .unwrap()
            .fetch_xor(true, Relaxed);
        fs::write(&dir, b"blocked").unwrap();
        assert!(last.save_changes(&shared, &path, false).is_err());
        fs::remove_file(&dir).unwrap();
        assert!(last.save_changes(&shared, &path, false).unwrap());
        assert!(!last.save_changes(&shared, &path, false).unwrap());
        let reopened = Shared::new(&Default::default());
        reopened.load_session(&path).unwrap();
        assert!(Session::current(&reopened) == last);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn virtual_default_keeps_current_hardware_and_respects_explicit_routes() {
        let shared = Shared::new(&Default::default());
        let main = shared
            .all_channels()
            .into_iter()
            .find(|ch| ch.node_name == "voicemeter.master")
            .unwrap();
        main.node_id.store(40, Relaxed);
        shared
            .nodes
            .lock()
            .unwrap()
            .insert(9, node(9, "Audio/Sink", "headphones"));
        shared.links.lock().unwrap().insert(
            1,
            crate::shared::LinkInfo {
                output_node: 40,
                input_node: 9,
            },
        );
        shared.pin_hardware("source");
        assert!(shared.routes.lock().unwrap().is_empty());
        shared.pin_hardware("sink");
        let key = main.port.route_key();
        assert_eq!(shared.routes.lock().unwrap()[&key], "headphones");
        shared
            .routes
            .lock()
            .unwrap()
            .insert(key.clone(), "other".into());
        shared.pin_hardware("sink");
        assert_eq!(shared.routes.lock().unwrap()[&key], "other");
    }

    #[test]
    fn reconnect_updates_serial_without_rewriting_unrelated_routes() {
        let shared = Shared::new(&Default::default());
        let mut router = Router::default();
        let mut app = node(5, "Stream/Output/Audio", "player-1");
        app.app_name = "Player".into();
        shared
            .routes
            .lock()
            .unwrap()
            .insert(app.route_key().unwrap(), "speakers".into());
        shared.nodes.lock().unwrap().insert(5, app.clone());
        let mut events = vec![];
        let mut update = || {
            router.reconcile(&shared, |id, target| {
                events.push((id, target.map(str::to_owned)))
            });
            std::mem::take(&mut events)
        };
        assert!(update().is_empty());
        shared
            .nodes
            .lock()
            .unwrap()
            .insert(8, node(8, "Audio/Sink", "speakers"));
        assert_eq!(update(), [(5, Some("108".into()))]);
        assert!(update().is_empty());
        shared.nodes.lock().unwrap().remove(&8);
        update();
        shared
            .nodes
            .lock()
            .unwrap()
            .insert(9, node(9, "Audio/Sink", "speakers"));
        assert_eq!(update(), [(5, Some("109".into()))]);
        app.name = "player-2".into();
        app.serial = "200".into();
        shared.nodes.lock().unwrap().insert(5, app);
        assert_eq!(update(), [(5, Some("109".into()))]);
        shared.routes.lock().unwrap().clear();
        assert_eq!(update(), [(5, None)]);
    }

    #[test]
    fn direction_and_feedback_guards() {
        let master = node(1, "Stream/Output/Audio", "voicemeter.master");
        let mic = node(2, "Stream/Input/Audio", "voicemeter.mic-in");
        assert!(!master.accepts(&node(3, "Audio/Sink", "voicemeter.game")));
        assert!(!master.accepts(&node(4, "Audio/Source", "mic")));
        assert!(!mic.accepts(&node(5, "Audio/Source", "voicemeter.stream")));
        assert!(mic.accepts(&node(6, "Audio/Source", "mic")));
    }

    #[test]
    fn custom_devices_and_connections_roundtrip() {
        use crate::layout::{Graph, Kind, Layout};
        let shared = Shared::new(&Default::default());
        let mut layout = Layout::default();
        layout.add("Browser", Kind::PlaybackBus).unwrap();
        layout.add("Podcast", Kind::Recording).unwrap();
        layout
            .sends
            .insert(("voicemeter.browser".into(), "voicemeter.podcast".into()));
        layout.ports[0].name = "Web".into();
        layout.ports[1].enabled = false;
        let graph = Graph::build(&layout, &Graph::default());
        graph.channels[0].gain_db.store(-8.);
        graph.channels[1].muted.store(true, Relaxed);
        let bytes = serde_json::to_vec(&Session::capture(&shared, &graph)).unwrap();
        let restored = serde_json::from_slice::<Session>(&bytes)
            .unwrap()
            .graph(&shared)
            .unwrap();
        assert_eq!(restored.layout().ports, layout.ports);
        assert_eq!(restored.layout().sends, layout.sends);
        assert_eq!(restored.channels[0].gain_db.load(), -8.);
        assert!(restored.channels[1].muted.load(Relaxed));
        assert_eq!(restored.active().count(), 1);
        layout.remove("voicemeter.podcast");
        assert!(layout.sends.is_empty());
        layout.remove("voicemeter.browser");
        layout.validate().unwrap();
    }
}
