//! Node volume controls live on the PipeWire main loop, never the audio thread.
use crate::{
    dsp::{db_to_lin, lin_to_db},
    layout::Kind,
    shared::{Channel, Shared},
};
use pipewire::{
    node::{Node, NodeListener},
    spa::{
        param::ParamType,
        pod::{
            deserialize::PodDeserializer, serialize::PodSerializer, Object, Pod, Property, Value,
            ValueArray,
        },
        sys,
    },
};
use serde::{Deserialize, Serialize};
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    rc::Rc,
    sync::{atomic::Ordering::Relaxed, Arc},
    time::{Duration, Instant},
};

#[derive(Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub devices: BTreeSet<String>,
    /// Exact desktop playback bus and speaker strip. Never commandeer a new default.
    pub desktop: Option<(String, String)>,
}

#[derive(Default, Clone)]
struct Props {
    volumes: Vec<f32>,
    muted: bool,
    limits: Option<[f32; 2]>,
}
impl Props {
    fn read(&mut self, pod: &Pod) {
        let Ok((_, Value::Object(obj))) = PodDeserializer::deserialize_any_from(pod.as_bytes())
        else {
            return;
        };
        for p in obj.properties {
            match (p.key, p.value) {
                (sys::SPA_PROP_channelVolumes, Value::ValueArray(ValueArray::Float(v)))
                    if !v.is_empty() && v.iter().all(|x| x.is_finite() && *x >= 0.) =>
                {
                    self.volumes = v
                }
                (sys::SPA_PROP_mute, Value::Bool(v)) => self.muted = v,
                (sys::SPA_PROP_params, Value::Struct(params)) => {
                    let get = |key: &str| {
                        params.chunks_exact(2).find_map(|a| match a {
                            [Value::String(k), Value::Float(x)] if k == key => Some(*x),
                            _ => None,
                        })
                    };
                    if let (Some(min), Some(max)) =
                        (get("channelmix.min-volume"), get("channelmix.max-volume"))
                    {
                        self.limits = Some([min, max]);
                    }
                }
                _ => {}
            }
        }
    }
    fn peak(&self) -> f32 {
        self.volumes.iter().copied().fold(0., f32::max)
    }
    fn unity(&self) -> bool {
        !self.volumes.is_empty() && self.volumes.iter().all(|x| (*x - 1.).abs() < 0.0001)
    }
}
struct Watch {
    _listener: NodeListener,
    node: Node,
    props: Rc<RefCell<Props>>,
    restore: Option<Vec<f32>>,
    attempted: Option<(Vec<f32>, Instant)>,
}
impl Watch {
    fn new(node: Node) -> Self {
        let props = Rc::new(RefCell::new(Props::default()));
        let state = props.clone();
        let listener = node
            .add_listener_local()
            .param(move |_, kind, _, _, pod| {
                if kind == ParamType::Props {
                    if let Some(pod) = pod {
                        state.borrow_mut().read(pod);
                    }
                }
            })
            .register();
        node.subscribe_params(&[ParamType::Props]);
        Self {
            _listener: listener,
            node,
            props,
            restore: None,
            attempted: None,
        }
    }

    /// Only change channel gains. Never write either mute property.
    fn write(&self, volumes: Vec<f32>, limits: Option<[f32; 2]>) {
        let mut properties = vec![Property::new(
            sys::SPA_PROP_channelVolumes,
            Value::ValueArray(ValueArray::Float(volumes)),
        )];
        if let Some([min, max]) = limits {
            properties.push(Property::new(
                sys::SPA_PROP_params,
                Value::Struct(vec![
                    Value::String("channelmix.min-volume".into()),
                    Value::Float(min),
                    Value::String("channelmix.max-volume".into()),
                    Value::Float(max),
                ]),
            ));
        }
        let obj = Object {
            type_: sys::SPA_TYPE_OBJECT_Props,
            id: sys::SPA_PARAM_Props,
            properties,
        };
        if let Ok((buf, _)) =
            PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &Value::Object(obj))
        {
            if let Some(pod) = Pod::from_bytes(buf.get_ref()) {
                self.node.set_param(ParamType::Props, 0, pod);
            }
        }
    }

    fn lock(&mut self, on: bool) {
        let p = self.props.borrow();
        if !on {
            if let Some(old) = self.restore.take() {
                if p.unity() && old.len() == p.volumes.len() && old != p.volumes {
                    self.write(old, None);
                }
            }
            self.attempted = None;
        } else if !p.volumes.is_empty() {
            self.restore.get_or_insert_with(|| p.volumes.clone());
            if p.unity() {
                self.attempted = None;
            } else if self
                .attempted
                .as_ref()
                .is_none_or(|(last, t)| last != &p.volumes || t.elapsed() > Duration::from_secs(2))
            {
                self.write(vec![1.; p.volumes.len()], None);
                self.attempted = Some((p.volumes.clone(), Instant::now()));
            }
        }
    }
}

struct Link {
    bus: u32,
    master: Arc<Channel>,
    original: Props,
    last: f32,
    db: f32,
    started: Instant,
}

#[derive(Default)]
pub struct Manager {
    nodes: BTreeMap<u32, Watch>,
    link: Option<Link>,
}
impl Manager {
    pub fn add(&mut self, id: u32, node: Node) {
        self.nodes.insert(id, Watch::new(node));
    }
    pub fn remove(&mut self, id: u32) {
        self.nodes.remove(&id);
        if self.link.as_ref().is_some_and(|l| l.bus == id) {
            self.disconnect();
        }
    }
    fn disconnect(&mut self) {
        if let Some(link) = self.link.take() {
            link.master.desktop_mute.store(false, Relaxed);
            if let Some(w) = self.nodes.get(&link.bus) {
                w.write(link.original.volumes, link.original.limits);
            }
        }
    }
    pub fn release(&mut self) {
        self.disconnect();
        for w in self.nodes.values_mut() {
            w.lock(false);
        }
    }
    pub fn update(&mut self, sh: &Shared) {
        let policy = sh.unity.lock().unwrap().clone();
        if policy.devices.is_empty()
            && policy.desktop.is_none()
            && self.link.is_none()
            && self.nodes.values().all(|w| w.restore.is_none())
        {
            sh.unity_status.lock().unwrap().clear();
            return;
        }
        let channels = sh.all_channels();
        let mut status = BTreeMap::new();
        let mut managed = BTreeSet::new();
        for ch in channels.iter().filter(|c| !c.port.kind.virtual_device()) {
            let stream = ch.node_id.load(Relaxed);
            let peer = if ch.port.kind.input() {
                sh.source_of(stream)
            } else {
                sh.destination_of(stream)
            };
            let Some(id) = peer else { continue };
            let nodes = sh.nodes.lock().unwrap();
            let Some(device) = nodes.get(&id) else {
                continue;
            };
            if device.is_ours() || device.name.is_empty() || !policy.devices.contains(&device.name)
            {
                continue;
            }
            if !self.nodes.contains_key(&stream) || !self.nodes.contains_key(&id) {
                status.insert(ch.node_name.clone(), "Controls unavailable".into());
                continue;
            }
            managed.extend([stream, id]);
            let a = self.nodes[&id].props.borrow();
            let b = self.nodes[&stream].props.borrow();
            let text = if a.muted || b.muted {
                "System muted"
            } else if a.unity() && b.unity() {
                "0 dB · device + stream"
            } else {
                "Waiting for unity"
            };
            status.insert(ch.node_name.clone(), text.into());
        }
        for (id, w) in &mut self.nodes {
            if managed.contains(id) || w.restore.is_some() {
                w.lock(managed.contains(id));
            }
        }
        let pair = policy.desktop.and_then(|(bus, out)| {
            if sh.defaults.lock().unwrap().get("sink") != Some(&bus) {
                return None;
            }
            let input = channels
                .iter()
                .find(|c| c.port.kind == Kind::PlaybackBus && c.node_name == bus)?;
            let master = channels
                .iter()
                .find(|c| c.port.kind == Kind::Speakers && c.node_name == out)?;
            Some((input.node_id.load(Relaxed), master.clone()))
        });
        if self.link.as_ref().is_some_and(|l| {
            pair.as_ref()
                .is_none_or(|(id, m)| l.bus != *id || !Arc::ptr_eq(&l.master, m))
        }) {
            self.disconnect();
            // Let the previous bus controls settle before reusing the bus.
            *sh.unity_status.lock().unwrap() = status;
            return;
        }
        if let Some((id, master)) = pair {
            let text = self.sync_master(id, master);
            status.insert("desktop".into(), text.into());
        }
        *sh.unity_status.lock().unwrap() = status;
    }
    fn sync_master(&mut self, id: u32, master: Arc<Channel>) -> &'static str {
        let Some(w) = self.nodes.get(&id) else {
            return "Waiting for desktop bus";
        };
        let p = w.props.borrow();
        if p.volumes.is_empty() || p.limits.is_none() {
            return "Volume control unavailable";
        }
        if self.link.is_none() {
            // Transfer attenuation before taking the virtual bus out of the gain path.
            let db = master
                .gain_db
                .load()
                .min(lin_to_db(p.peak()))
                .clamp(-60., 0.);
            master.gain_db.store(db);
            master
                .desktop_mute
                .store(p.muted || p.peak() == 0., Relaxed);
            let last = if p.peak() == 0. { 0. } else { db_to_lin(db) };
            w.write(vec![last; p.volumes.len()], Some([1., 1.]));
            self.link = Some(Link {
                bus: id,
                master,
                original: p.clone(),
                last,
                db,
                started: Instant::now(),
            });
            return "Linking…";
        }
        let l = self.link.as_mut().unwrap();
        if p.limits != Some([1., 1.]) {
            if l.started.elapsed() < Duration::from_millis(500) {
                return "Linking…";
            }
            l.master.desktop_mute.store(false, Relaxed);
            return "Desktop link unavailable";
        }
        let level = p.peak();
        let db = master.gain_db.load();
        if (level - l.last).abs() > 0.000001 {
            l.db = lin_to_db(level).clamp(-60., 0.);
            master.gain_db.store(l.db);
            l.last = level.min(1.);
            if level > 1. {
                w.write(vec![1.; p.volumes.len()], None);
            }
        } else if db != l.db {
            l.db = db;
            l.last = db_to_lin(db.min(0.));
            w.write(vec![l.last; p.volumes.len()], None);
        }
        let muted = p.muted || l.last == 0.;
        master.desktop_mute.store(muted, Relaxed);
        if muted {
            "System muted"
        } else {
            "Linked"
        }
    }
}
