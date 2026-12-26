//! Feed-forward peak compressor with soft knee, log-domain smoothing.

use super::{db_to_lin, lin_to_db, time_coef};

#[derive(Debug, Clone, Copy)]
pub struct CompressorParams {
    pub threshold_db: f32,
    pub ratio: f32,
    pub knee_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
}

impl Default for CompressorParams {
    fn default() -> Self {
        Self {
            threshold_db: -18.0,
            ratio: 3.0,
            knee_db: 6.0,
            attack_ms: 5.0,
            release_ms: 80.0,
            makeup_db: 4.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Compressor {
    thr: f32,
    slope: f32, // 1 - 1/ratio
    knee: f32,
    att: f32,
    rel: f32,
    makeup: f32,
    /// Smoothed gain reduction in dB (positive number).
    pub gr_db: f32,
}

impl Compressor {
    pub fn new(p: CompressorParams, rate: f32) -> Self {
        Self {
            thr: p.threshold_db,
            slope: 1.0 - 1.0 / p.ratio.max(1.0),
            knee: p.knee_db.max(0.0),
            att: time_coef(p.attack_ms, rate),
            rel: time_coef(p.release_ms, rate),
            makeup: db_to_lin(p.makeup_db),
            gr_db: 0.0,
        }
    }

    #[inline]
    fn gain_computer(&self, level_db: f32) -> f32 {
        let over = level_db - self.thr;
        let half = self.knee * 0.5;
        if over <= -half {
            0.0
        } else if over >= half || self.knee == 0.0 {
            over * self.slope
        } else {
            let t = over + half;
            self.slope * t * t / (2.0 * self.knee)
        }
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let level_db = lin_to_db(x.abs()).max(-120.0);
        let gr = self.gain_computer(level_db);
        let coef = if gr > self.gr_db { self.att } else { self.rel };
        self.gr_db = gr + coef * (self.gr_db - gr);
        x * db_to_lin(-self.gr_db) * self.makeup
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reduces_loud_leaves_quiet() {
        let rate = 48000.0;
        let p = CompressorParams { makeup_db: 0.0, ..Default::default() };
        let mut c = Compressor::new(p, rate);
        let loud = db_to_lin(-6.0);
        let mut y = 0.0;
        for _ in 0..4800 {
            y = c.process(loud);
        }
        // 12 dB over threshold at 3:1 -> 8 dB of reduction.
        let got = lin_to_db(y);
        assert!((got - (-14.0)).abs() < 0.5, "expected ~-14 dBFS, got {got}");

        let mut c = Compressor::new(p, rate);
        let quiet = db_to_lin(-40.0);
        for _ in 0..4800 {
            y = c.process(quiet);
        }
        assert!((lin_to_db(y) - (-40.0)).abs() < 0.1);
    }
}
