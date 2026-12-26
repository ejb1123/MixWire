//! The mic processing chain: trim -> highpass -> gate -> compressor.

use super::biquad::Biquad;
use super::compressor::{Compressor, CompressorParams};
use super::gate::{Gate, GateParams};

#[derive(Debug, Clone, Copy)]
pub struct ChainParams {
    pub highpass_hz: f32,
    pub gate: GateParams,
    pub comp: CompressorParams,
}

impl Default for ChainParams {
    fn default() -> Self {
        Self {
            highpass_hz: 80.0,
            gate: GateParams::default(),
            comp: CompressorParams::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct BlockReport {
    pub peak_in: f32,
    pub peak_out: f32,
    pub gate_open: bool,
    pub max_gr_db: f32,
}

#[derive(Debug, Clone)]
pub struct MicChain {
    hp: Option<Biquad>,
    gate: Gate,
    comp: Compressor,
}

impl MicChain {
    pub fn new(p: ChainParams, rate: f32) -> Self {
        Self {
            hp: (p.highpass_hz > 0.0).then(|| Biquad::highpass(rate, p.highpass_hz, 0.707)),
            gate: Gate::new(p.gate, rate),
            comp: Compressor::new(p.comp, rate),
        }
    }

    /// Process a mono block in place. `trim` is linear input gain.
    #[inline]
    pub fn process_block(&mut self, block: &mut [f32], trim: f32) -> BlockReport {
        let mut r = BlockReport::default();
        for s in block.iter_mut() {
            let mut x = *s * trim;
            r.peak_in = r.peak_in.max(x.abs());
            if let Some(hp) = self.hp.as_mut() {
                x = hp.process(x);
            }
            x = self.gate.process(x);
            x = self.comp.process(x);
            r.max_gr_db = r.max_gr_db.max(self.comp.gr_db);
            r.peak_out = r.peak_out.max(x.abs());
            *s = x;
        }
        r.gate_open = self.gate.open;
        r
    }
}
