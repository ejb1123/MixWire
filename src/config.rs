use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

use crate::dsp::chain::ChainParams;
use crate::dsp::compressor::CompressorParams;
use crate::dsp::gate::GateParams;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Sample rate to negotiate with PipeWire. Match your graph rate.
    pub rate: u32,
    /// Requested quantum in frames (node.latency). PipeWire's min-quantum caps this.
    pub quantum: u32,
    pub output: Output,
    pub mic: Mic,
    pub bus: Vec<Bus>,
    pub dsp: Dsp,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Output {
    /// PipeWire node.name of the hardware sink. Empty = default sink.
    pub target: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Mic {
    /// PipeWire node.name of the hardware mic. Empty = default source.
    pub target: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Bus {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Dsp {
    pub highpass_hz: f32,
    pub gate_threshold_db: f32,
    pub gate_hysteresis_db: f32,
    pub gate_attack_ms: f32,
    pub gate_release_ms: f32,
    pub gate_hold_ms: f32,
    pub comp_threshold_db: f32,
    pub comp_ratio: f32,
    pub comp_knee_db: f32,
    pub comp_attack_ms: f32,
    pub comp_release_ms: f32,
    pub comp_makeup_db: f32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            rate: 48000,
            quantum: 128,
            output: Output::default(),
            mic: Mic::default(),
            bus: ["Game", "Music", "Chat"]
                .iter()
                .map(|n| Bus {
                    name: n.to_string(),
                })
                .collect(),
            dsp: Dsp::default(),
        }
    }
}

impl Default for Dsp {
    fn default() -> Self {
        let g = GateParams::default();
        let c = CompressorParams::default();
        Self {
            highpass_hz: 80.0,
            gate_threshold_db: g.threshold_db,
            gate_hysteresis_db: g.hysteresis_db,
            gate_attack_ms: g.attack_ms,
            gate_release_ms: g.release_ms,
            gate_hold_ms: g.hold_ms,
            comp_threshold_db: c.threshold_db,
            comp_ratio: c.ratio,
            comp_knee_db: c.knee_db,
            comp_attack_ms: c.attack_ms,
            comp_release_ms: c.release_ms,
            comp_makeup_db: c.makeup_db,
        }
    }
}

impl Dsp {
    pub fn chain_params(&self) -> ChainParams {
        ChainParams {
            highpass_hz: self.highpass_hz,
            gate: GateParams {
                threshold_db: self.gate_threshold_db,
                hysteresis_db: self.gate_hysteresis_db,
                attack_ms: self.gate_attack_ms,
                release_ms: self.gate_release_ms,
                hold_ms: self.gate_hold_ms,
            },
            comp: CompressorParams {
                threshold_db: self.comp_threshold_db,
                ratio: self.comp_ratio,
                knee_db: self.comp_knee_db,
                attack_ms: self.comp_attack_ms,
                release_ms: self.comp_release_ms,
                makeup_db: self.comp_makeup_db,
            },
        }
    }
}

impl Config {
    pub fn default_path() -> Option<PathBuf> {
        #[cfg(windows)]
        return std::env::var_os("APPDATA")
            .map(|home| PathBuf::from(home).join("MixWire/config.toml"));
        #[cfg(target_os = "macos")]
        return std::env::var_os("HOME").map(|home| {
            PathBuf::from(home).join("Library/Application Support/MixWire/config.toml")
        });
        #[cfg(target_os = "linux")]
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .map(|d| {
                let path = d.join("mixwire").join("config.toml");
                let legacy = d.join("voicemeter").join("config.toml");
                let configured = |p: &Path| p.exists() || p.with_extension("session.json").exists();
                if !configured(&path) && configured(&legacy) {
                    legacy
                } else {
                    path
                }
            })
    }

    pub fn load(path: Option<&Path>) -> Result<Self> {
        let path = match path {
            Some(p) => p.to_path_buf(),
            None => match Self::default_path() {
                Some(p) if p.exists() => p,
                _ => return Ok(Self::default()),
            },
        };
        let text = std::fs::read_to_string(&path)
            .with_context(|| format!("reading {}", path.display()))?;
        let cfg: Config =
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?;

        let mut used = std::collections::BTreeSet::from([
            "master".to_owned(),
            "stream".into(),
            "mic".into(),
            "mic-in".into(),
        ]);
        for bus in &cfg.bus {
            anyhow::ensure!(
                !bus.name.trim().is_empty() && used.insert(crate::shared::slug(&bus.name)),
                "empty, duplicate or reserved mixer bus name {:?}",
                bus.name
            );
        }
        Ok(cfg)
    }
}
