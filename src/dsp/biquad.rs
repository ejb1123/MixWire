//! RBJ biquad, transposed direct form II.

#[derive(Debug, Clone, Copy)]
pub struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    pub fn highpass(rate: f32, fc: f32, q: f32) -> Self {
        let w0 = 2.0 * std::f32::consts::PI * fc / rate;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: ((1.0 + cos) / 2.0) / a0,
            b1: (-(1.0 + cos)) / a0,
            b2: ((1.0 + cos) / 2.0) / a0,
            a1: (-2.0 * cos) / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    pub fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highpass_blocks_dc_passes_hf() {
        let rate = 48000.0;
        let mut hp = Biquad::highpass(rate, 80.0, 0.707);
        let mut dc_out = 0.0f32;
        for _ in 0..48000 {
            dc_out = hp.process(1.0);
        }
        assert!(dc_out.abs() < 1e-3, "DC leaked: {dc_out}");

        let mut hp = Biquad::highpass(rate, 80.0, 0.707);
        let mut peak = 0.0f32;
        for n in 0..48000 {
            let x = (2.0 * std::f32::consts::PI * 1000.0 * n as f32 / rate).sin();
            let y = hp.process(x);
            if n > 4800 {
                peak = peak.max(y.abs());
            }
        }
        assert!(peak > 0.95, "1 kHz attenuated: {peak}");
    }
}
