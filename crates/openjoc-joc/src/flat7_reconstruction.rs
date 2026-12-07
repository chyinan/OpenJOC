//! Causal single-precision reconstruction for six-block Flat7 access units.

use crate::ReconstructionBasis;
use num_complex::{Complex32, Complex64};
use openjoc_qmf::{QMF_BANDS, QMF_ROUNDTRIP_LATENCY_SAMPLES, SinglePrecisionQmf64};

const CARRIER_DELAY_SLOTS: usize = 10;
const CARRIER_SCALE: f32 = 16.0;

/// Carrier displacement applied before the Flat7 analysis filterbank.
pub const FLAT7_CARRIER_DELAY_SAMPLES: usize = CARRIER_DELAY_SLOTS * QMF_BANDS;

/// Causal latency of the Flat7 reconstruction path in samples.
pub const FLAT7_QMF_LATENCY_SAMPLES: usize =
    FLAT7_CARRIER_DELAY_SAMPLES + QMF_ROUNDTRIP_LATENCY_SAMPLES;

#[derive(Clone, Debug)]
struct CarrierAnalysis {
    qmf: SinglePrecisionQmf64,
    delay: [[f32; QMF_BANDS]; CARRIER_DELAY_SLOTS],
    cursor: usize,
}

impl Default for CarrierAnalysis {
    fn default() -> Self {
        Self {
            qmf: SinglePrecisionQmf64::default(),
            delay: [[0.0; QMF_BANDS]; CARRIER_DELAY_SLOTS],
            cursor: 0,
        }
    }
}

impl CarrierAnalysis {
    fn analyze(&mut self, input: &[f64]) -> [Complex64; QMF_BANDS] {
        // Flat7 carries the same ten-slot displacement on every lane. The two
        // side lanes delay the unchanged subbands in the receiver, which
        // commutes with the linear, zero-initialized analysis filter.
        let slot = self.delay[self.cursor];
        for (sample, &value) in self.delay[self.cursor].iter_mut().zip(input) {
            *sample = value as f32 / CARRIER_SCALE;
        }
        self.cursor = (self.cursor + 1) % CARRIER_DELAY_SLOTS;
        self.qmf
            .analyze_slot(&slot)
            .map(|v| Complex64::new(f64::from(v.re), f64::from(v.im)))
    }
}

#[derive(Clone, Debug)]
pub(crate) struct Flat7Reconstruction {
    analysis: Vec<CarrierAnalysis>,
    synthesis: Vec<SinglePrecisionQmf64>,
    clip_gain: f32,
}

impl Flat7Reconstruction {
    pub(crate) fn new(carriers: usize, objects: usize) -> Self {
        Self {
            analysis: vec![CarrierAnalysis::default(); carriers],
            synthesis: vec![SinglePrecisionQmf64::default(); objects],
            clip_gain: 1.0,
        }
    }

    pub(crate) fn analyze(&mut self, downmix: &[Vec<f64>]) -> Vec<Vec<[Complex64; QMF_BANDS]>> {
        downmix
            .iter()
            .zip(&mut self.analysis)
            .map(|(channel, analysis)| {
                channel
                    .chunks_exact(QMF_BANDS)
                    .map(|slot| analysis.analyze(slot))
                    .collect()
            })
            .collect()
    }

    pub(crate) fn reconstruct(
        &mut self,
        inputs: &[Vec<[Complex64; QMF_BANDS]>],
        matrices: &[Vec<Vec<[f64; QMF_BANDS]>>],
        clip_gain: f64,
    ) -> (Vec<Vec<[Complex64; QMF_BANDS]>>, ReconstructionBasis) {
        self.clip_gain = clip_gain as f32;
        let slots = inputs.first().map_or(0, Vec::len);
        let mut qmf = Vec::with_capacity(matrices.len());
        let mut rows = Vec::with_capacity(matrices.len());
        for (matrix, synthesis) in matrices.iter().zip(&mut self.synthesis) {
            let mut lane_qmf = Vec::with_capacity(slots);
            let mut lane_pcm = Vec::with_capacity(slots * QMF_BANDS);
            for slot in 0..slots {
                let bands = matrix_slot(
                    inputs
                        .iter()
                        .zip(matrix)
                        .map(|(input, weights)| (&input[slot], &weights[slot])),
                    self.clip_gain,
                );
                lane_qmf.push(bands.map(|v| Complex64::new(f64::from(v.re), f64::from(v.im))));
                append_pcm(synthesis, &bands, &mut lane_pcm);
            }
            qmf.push(lane_qmf);
            rows.push(lane_pcm);
        }
        (qmf, ReconstructionBasis { rows })
    }

    pub(crate) fn flush(&mut self, matrix: &[Vec<[f64; QMF_BANDS]>]) -> ReconstructionBasis {
        let slots = FLAT7_QMF_LATENCY_SAMPLES.div_ceil(QMF_BANDS);
        let mut rows = vec![Vec::with_capacity(slots * QMF_BANDS); self.synthesis.len()];
        for _ in 0..slots {
            let carriers = self
                .analysis
                .iter_mut()
                .map(|analysis| analysis.analyze(&[0.0; QMF_BANDS]))
                .collect::<Vec<_>>();
            for ((weights, synthesis), output) in
                matrix.iter().zip(&mut self.synthesis).zip(&mut rows)
            {
                let bands = matrix_slot(carriers.iter().zip(weights), self.clip_gain);
                append_pcm(synthesis, &bands, output);
            }
        }
        for row in &mut rows {
            row.truncate(FLAT7_QMF_LATENCY_SAMPLES);
        }
        ReconstructionBasis { rows }
    }
}

fn matrix_slot<'a>(
    inputs: impl Iterator<Item = (&'a [Complex64; QMF_BANDS], &'a [f64; QMF_BANDS])>,
    clip_gain: f32,
) -> [Complex32; QMF_BANDS] {
    let mut result = [Complex32::ZERO; QMF_BANDS];
    for (channel, weights) in inputs {
        for ((band, input), &weight) in result.iter_mut().zip(channel).zip(weights) {
            let weight = weight as f32 / CARRIER_SCALE;
            band.re += input.re as f32 * weight;
            band.im += input.im as f32 * weight;
        }
    }
    result.map(|band| {
        Complex32::new(
            (band.re * CARRIER_SCALE) * clip_gain,
            (band.im * CARRIER_SCALE) * clip_gain,
        )
    })
}

fn append_pcm(
    synthesis: &mut SinglePrecisionQmf64,
    bands: &[Complex32; QMF_BANDS],
    pcm: &mut Vec<f64>,
) {
    pcm.extend(
        synthesis
            .synthesize_slot(bands)
            .map(|value| f64::from((value * CARRIER_SCALE).clamp(-1.0, 1.0))),
    );
}

/// Rotates every QMF subband by 90 degrees.
///
/// A `5.X + Phase Signaling` stream renders its surround rows from the
/// quadrature component of the same object signal, so a decoder that only
/// synthesizes the in-phase rows loses that contribution. Rotating in the QMF
/// domain is exact and adds no group delay, unlike a time-domain Hilbert FIR.
#[must_use]
pub fn quadrature_bands(bands: &[Complex64; QMF_BANDS]) -> [Complex64; QMF_BANDS] {
    bands.map(|band| Complex64::new(band.im, -band.re))
}

#[cfg(test)]
mod quadrature_tests {
    use super::*;

    fn reference_bands() -> [Complex64; QMF_BANDS] {
        let mut bands = [Complex64::new(0.0, 0.0); QMF_BANDS];
        for (index, band) in bands.iter_mut().enumerate() {
            let phase = index as f64 * 0.37;
            let magnitude = 1.0 + index as f64 * 0.05;
            *band = Complex64::from_polar(magnitude, phase);
        }
        bands
    }

    #[test]
    fn the_rotation_preserves_every_subband_magnitude() {
        let bands = reference_bands();
        let rotated = quadrature_bands(&bands);
        for (original, moved) in bands.iter().zip(&rotated) {
            assert!((original.norm() - moved.norm()).abs() < 1e-12);
        }
    }

    #[test]
    fn the_rotation_is_a_quarter_turn() {
        let bands = reference_bands();
        let rotated = quadrature_bands(&bands);
        for (original, moved) in bands.iter().zip(&rotated) {
            let turn = moved / original;
            assert!((turn.re).abs() < 1e-12, "rotation must be purely imaginary");
            assert!((turn.im + 1.0).abs() < 1e-12, "rotation must be -j");
        }
    }

    #[test]
    fn two_quarter_turns_negate_the_signal() {
        let bands = reference_bands();
        let once = quadrature_bands(&bands);
        let twice = quadrature_bands(&once);
        for (original, flipped) in bands.iter().zip(&twice) {
            assert!((original + flipped).norm() < 1e-12);
        }
    }
}
