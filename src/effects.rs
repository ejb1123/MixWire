//! One coherent, lock-free parameter snapshot per audio block. The processing
//! state is private to the stream callback and shared by neither UI nor IPC.
use crate::dsp::{db_to_lin, time_coef};
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Fx {
    pub low: i8,
    pub mid: i8,
    pub high: i8,
    pub noise: i8,
    pub gate: i8,
    pub comp: i8,
    pub limit: i8,
    pub eq_last: bool,
}
impl Fx {
    fn bytes(self) -> [u8; 8] {
        [
            self.low.clamp(-12, 12) as u8,
            self.mid.clamp(-12, 12) as u8,
            self.high.clamp(-12, 12) as u8,
            self.noise.clamp(-80, 0) as u8,
            self.gate.clamp(-80, 0) as u8,
            self.comp.clamp(-48, 0) as u8,
            self.limit.clamp(-24, 0) as u8,
            self.eq_last as u8,
        ]
    }
    pub fn enabled(self) -> bool {
        self.bytes()[..7].iter().any(|&b| b != 0)
    }
    pub fn labels(self) -> Vec<&'static str> {
        let mut v = vec![];
        let eq = self.low != 0 || self.mid != 0 || self.high != 0;
        if self.noise != 0 {
            v.push("Noise reduction");
        }
        if eq && !self.eq_last {
            v.push("EQ");
        }
        if self.gate != 0 {
            v.push("Gate");
        }
        if self.comp != 0 {
            v.push("Compressor");
        }
        if eq && self.eq_last {
            v.push("EQ");
        }
        if self.limit != 0 {
            v.push("Limiter");
        }
        v
    }
}
#[derive(Default)]
pub struct Controls(AtomicU64);
impl Controls {
    pub fn store(&self, f: Fx) {
        self.0.store(u64::from_le_bytes(f.bytes()), Relaxed);
    }
    pub fn load(&self) -> Fx {
        let [low, mid, high, noise, gate, comp, limit, last] =
            self.0.load(Relaxed).to_le_bytes().map(|x| x as i8);
        Fx {
            low,
            mid,
            high,
            noise,
            gate,
            comp,
            limit,
            eq_last: last != 0,
        }
    }
}

pub struct Rack {
    cross: [f32; 2],
    filters: [[f32; 2]; 2],
    bands: [f32; 3],
    release: f32,
    attack: f32,
    envelope: f32,
    gate: f32,
    compression: f32,
    ceiling: f32,
}
impl Rack {
    pub fn new(rate: f32) -> Self {
        Self {
            cross: [180., 3500.].map(|hz| 1. - (-std::f32::consts::TAU * hz / rate).exp()),
            filters: [[0.; 2]; 2],
            bands: [0.; 3],
            release: time_coef(100., rate),
            attack: time_coef(2., rate),
            envelope: 0.,
            gate: 0.,
            compression: 1.,
            ceiling: 1.,
        }
    }
    pub fn run(&mut self, data: &mut [f32], channels: usize, fx: Fx) {
        if !fx.enabled() {
            return;
        }
        let eq = [fx.low, fx.mid, fx.high].map(|v| db_to_lin(v as f32));
        let [noise, gate, comp, limit] =
            [fx.noise, fx.gate, fx.comp, fx.limit].map(|v| db_to_lin(v as f32));
        for frame in data.chunks_exact_mut(channels) {
            let mut split = [[0.; 3]; 2];
            let mut peak = [0f32; 3];
            for (i, &sample) in frame.iter().enumerate() {
                let f = &mut self.filters[i];
                for (state, coef) in f.iter_mut().zip(self.cross) {
                    *state += coef * (sample - *state);
                }
                split[i] = [f[0], f[1] - f[0], sample - f[1]];
                for b in 0..3 {
                    peak[b] = peak[b].max(split[i][b].abs());
                }
            }
            // Linked soft expansion below a configurable noise floor per band.
            for b in 0..3 {
                self.bands[b] = peak[b].max(self.bands[b] * self.release);
                if fx.noise != 0 {
                    let reduction = (self.bands[b] / noise).clamp(0.04, 1.);
                    for side in &mut split {
                        side[b] *= reduction;
                    }
                }
            }
            let mut detector = 0f32;
            for (i, sample) in frame.iter_mut().enumerate() {
                let [l, m, h] = split[i];
                *sample = l * eq[0] + m * eq[1] + h * eq[2];
                detector = detector.max(if fx.eq_last {
                    (l + m + h).abs()
                } else {
                    sample.abs()
                });
            }
            self.envelope = detector.max(self.release * self.envelope);
            let open = if self.envelope >= gate { 1. } else { 0. };
            self.gate = open
                + (self.gate - open)
                    * if open > self.gate {
                        self.attack
                    } else {
                        self.release
                    };
            let target = if fx.comp != 0 && self.envelope > comp {
                (comp / self.envelope).powf(0.75)
            } else {
                1.
            };
            self.compression = target
                + (self.compression - target)
                    * if target < self.compression {
                        self.attack
                    } else {
                        self.release
                    };
            let gain = if fx.gate != 0 { self.gate } else { 1. }
                * if fx.comp != 0 { self.compression } else { 1. };
            let max = frame.iter().fold(0f32, |v, s| v.max(s.abs())) * gain;
            self.ceiling = if fx.limit == 0 {
                1.
            } else {
                (1. - (1. - self.ceiling) * self.release).min(limit / max.max(1e-12))
            };
            for sample in frame {
                *sample *= gain * self.ceiling;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bypass_and_stereo_ceiling() {
        let mut rack = Rack::new(48000.);
        let mut samples = [2., -1.];
        rack.run(&mut samples, 2, Fx::default());
        assert_eq!(samples, [2., -1.]);
        rack.run(
            &mut samples,
            2,
            Fx {
                limit: -6,
                ..Fx::default()
            },
        );
        assert!((samples[0] - db_to_lin(-6.)).abs() < 1e-5);
        assert!((samples[1] * 2. + samples[0]).abs() < 1e-5);
    }
    #[test]
    fn suppression_and_dynamics() {
        for fx in [
            Fx {
                gate: -30,
                ..Fx::default()
            },
            Fx {
                noise: -30,
                ..Fx::default()
            },
            Fx {
                comp: -30,
                ..Fx::default()
            },
        ] {
            let level = if fx.comp != 0 { 0.5 } else { 0.001 };
            let mut data = vec![level; 4800];
            Rack::new(48000.).run(&mut data, 1, fx);
            assert!(data[4799].abs() < level * 0.5);
        }
    }
}
