//! Noise gate with hysteresis, hold and smoothed gain ramp.

use super::time_coef;

#[derive(Debug, Clone, Copy)]
pub struct GateParams {
    pub threshold_db: f32,
    pub hysteresis_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub hold_ms: f32,
}

impl Default for GateParams {
    fn default() -> Self {
        Self {
            threshold_db: -45.0,
            hysteresis_db: 6.0,
            attack_ms: 1.0,
            release_ms: 120.0,
            hold_ms: 150.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Gate {
    open_thr: f32,
    close_thr: f32,
    env: f32,
    env_att: f32,
    env_rel: f32,
    gain: f32,
    gain_att: f32,
    gain_rel: f32,
    hold_samples: u32,
    hold_left: u32,
    pub open: bool,
}

impl Gate {
    pub fn new(p: GateParams, rate: f32) -> Self {
        let open_thr = super::db_to_lin(p.threshold_db);
        let close_thr = super::db_to_lin(p.threshold_db - p.hysteresis_db);
        Self {
            open_thr,
            close_thr,
            env: 0.0,
            // Envelope follower: fast attack so transients open the gate,
            // moderate release so it tracks speech level.
            env_att: time_coef(0.5, rate),
            env_rel: time_coef(30.0, rate),
            gain: 0.0,
            gain_att: time_coef(p.attack_ms, rate),
            gain_rel: time_coef(p.release_ms, rate),
            hold_samples: (p.hold_ms * 0.001 * rate) as u32,
            hold_left: 0,
            open: false,
        }
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let a = x.abs();
        let coef = if a > self.env { self.env_att } else { self.env_rel };
        self.env = a + coef * (self.env - a);

        if self.env > self.open_thr {
            self.open = true;
            self.hold_left = self.hold_samples;
        } else if self.env < self.close_thr {
            if self.hold_left > 0 {
                self.hold_left -= 1;
            } else {
                self.open = false;
            }
        }

        let target = if self.open { 1.0 } else { 0.0 };
        let coef = if target > self.gain { self.gain_att } else { self.gain_rel };
        self.gain = target + coef * (self.gain - target);
        x * self.gain
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gate_closes_on_noise_opens_on_signal() {
        let rate = 48000.0;
        let mut g = Gate::new(GateParams::default(), rate);
        // -60 dB noise: must stay closed.
        let noise = super::super::db_to_lin(-60.0);
        let mut out = 0.0f32;
        for n in 0..4800 {
            out = g.process(if n % 2 == 0 { noise } else { -noise });
        }
        assert!(!g.open);
        assert!(out.abs() < 1e-6);
        // -20 dB tone: opens within a few ms.
        let sig = super::super::db_to_lin(-20.0);
        for _ in 0..480 {
            out = g.process(sig);
        }
        assert!(g.open);
        assert!(out > sig * 0.9, "gate not fully open: {out}");
    }
}
