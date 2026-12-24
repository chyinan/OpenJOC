// pattern: Functional Core

//! Complex QMF analysis and synthesis from ETSI TS 103 420 clause 7.

use num_complex::Complex64;
use std::f64::consts::PI;
use std::sync::OnceLock;

mod radix_four;

pub use radix_four::SinglePrecisionQmf64;

/// Number of complex QMF subbands mandated by clause 7.4.
pub const QMF_BANDS: usize = 64;
/// Fixed causal latency of the normative analysis/synthesis identity path.
pub const QMF_ROUNDTRIP_LATENCY_SAMPLES: usize = 577;
/// Length of the normative prototype and analysis state.
pub const QMF_LENGTH: usize = 640;
const SYNTHESIS_LENGTH: usize = 2 * QMF_LENGTH;
const ANALYSIS_TILE_WIDTH: usize = 8;
const SYNTHESIS_TILE_WIDTH: usize = 8;
const PHASE_TABLE_LENGTH: usize = QMF_BANDS * (2 * QMF_BANDS);

#[allow(dead_code)]
mod generated {
    include!("generated_etsi_tables.rs");
}

fn prototype_f64() -> &'static [f64] {
    static PROTOTYPE: OnceLock<Box<[f64]>> = OnceLock::new();
    PROTOTYPE.get_or_init(|| {
        generated::PROT64
            .iter()
            .copied()
            .map(f64::from)
            .collect::<Vec<_>>()
            .into_boxed_slice()
    })
}

fn analysis_phase(subband: usize, folded_index: usize) -> Complex64 {
    let angle = PI * (subband as f64 + 0.5) * (folded_index as f64 - 0.5) / QMF_BANDS as f64;
    Complex64::from_polar(1.0, angle)
}

fn analysis_phases() -> &'static [[Complex64; ANALYSIS_TILE_WIDTH]] {
    static PHASES: OnceLock<Box<[[Complex64; ANALYSIS_TILE_WIDTH]]>> = OnceLock::new();
    PHASES.get_or_init(|| {
        let mut phases =
            vec![[Complex64::ZERO; ANALYSIS_TILE_WIDTH]; PHASE_TABLE_LENGTH / ANALYSIS_TILE_WIDTH]
                .into_boxed_slice();
        for (tile_index, tile) in phases.chunks_exact_mut(2 * QMF_BANDS).enumerate() {
            for (folded_index, row) in tile.iter_mut().enumerate() {
                for (lane, phase) in row.iter_mut().enumerate() {
                    *phase = analysis_phase(tile_index * ANALYSIS_TILE_WIDTH + lane, folded_index);
                }
            }
        }
        phases
    })
}

fn modulate_analysis(folded: &[f64; 2 * QMF_BANDS], subbands: &mut [Complex64; QMF_BANDS]) {
    #[cfg(target_arch = "x86_64")]
    if std::is_x86_feature_detected!("avx") {
        // SAFETY: the runtime check includes OS support for AVX. The helper
        // uses only safe slice operations; no special alignment is required.
        #[allow(unsafe_code)]
        return unsafe { modulate_analysis_avx(folded, subbands) };
    }
    modulate_analysis_ordered(folded, subbands);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx")]
fn modulate_analysis_avx(folded: &[f64; 2 * QMF_BANDS], subbands: &mut [Complex64; QMF_BANDS]) {
    modulate_analysis_ordered(folded, subbands);
}

// Only independent subbands are vectorized; each still adds samples in order.
#[expect(
    clippy::inline_always,
    reason = "a plain inline hint leaves the AVX entry point calling the baseline kernel on MSRV"
)]
#[inline(always)]
fn modulate_analysis_ordered(folded: &[f64; 2 * QMF_BANDS], subbands: &mut [Complex64; QMF_BANDS]) {
    for (outputs, tile) in subbands
        .chunks_exact_mut(ANALYSIS_TILE_WIDTH)
        .zip(analysis_phases().chunks_exact(folded.len()))
    {
        let mut sums = [Complex64::ZERO; ANALYSIS_TILE_WIDTH];
        for (sample, phases) in folded.iter().copied().zip(tile) {
            for (output, phase) in sums.iter_mut().zip(phases) {
                *output += Complex64::new(sample * phase.re, sample * phase.im);
            }
        }
        outputs.copy_from_slice(&sums);
    }
}

fn synthesis_phase(sample_index: usize, subband: usize) -> Complex64 {
    // Clause 7.3 centers the synthesis index at j - 128 + 1/2.
    let angle = PI / 256.0 * (2 * subband + 1) as f64 * (2.0 * sample_index as f64 - 255.0);
    Complex64::from_polar(1.0, angle)
}

struct SynthesisPhaseTile {
    real: [f64; SYNTHESIS_TILE_WIDTH],
    imag: [f64; SYNTHESIS_TILE_WIDTH],
}

fn synthesis_phases() -> &'static [SynthesisPhaseTile] {
    static PHASES: OnceLock<Vec<SynthesisPhaseTile>> = OnceLock::new();
    PHASES.get_or_init(|| {
        (0..PHASE_TABLE_LENGTH / SYNTHESIS_TILE_WIDTH)
            .map(|index| {
                let sample_start = index / QMF_BANDS * SYNTHESIS_TILE_WIDTH;
                let band = index % QMF_BANDS;
                let phases: [Complex64; SYNTHESIS_TILE_WIDTH] =
                    std::array::from_fn(|lane| synthesis_phase(sample_start + lane, band));
                SynthesisPhaseTile {
                    real: phases.map(|phase| phase.re),
                    imag: phases.map(|phase| phase.im),
                }
            })
            .collect()
    })
}

fn synthesize_samples(subbands: &[Complex64; QMF_BANDS], output: &mut [f64]) {
    // With finite phases, an all-zero slot produces only +0 accumulators.
    // The caller still advances and folds the synthesis history.
    if subbands.iter().all(|value| *value == Complex64::ZERO) {
        output.fill(0.0);
        return;
    }
    // Adjacent lanes accumulate independent samples, allowing SIMD without
    // changing the subband addition order of any individual sample.
    for (samples, phases) in output
        .chunks_exact_mut(SYNTHESIS_TILE_WIDTH)
        .zip(synthesis_phases().chunks_exact(QMF_BANDS))
    {
        let mut sums = [0.0; SYNTHESIS_TILE_WIDTH];
        for (value, row) in subbands.iter().zip(phases) {
            for (lane, sample) in sums.iter_mut().enumerate() {
                *sample += (value.re * row.real[lane] - value.im * row.imag[lane]) / 64.0;
            }
        }
        samples.copy_from_slice(&sums);
    }
}

/// Stateful, direct-equation f64 implementation of the clause 7 transform pair.
#[derive(Clone, Debug)]
pub struct ReferenceQmf64F64 {
    analysis_state: [f64; QMF_LENGTH],
    synthesis_state: [f64; SYNTHESIS_LENGTH],
}

impl ReferenceQmf64F64 {
    /// Creates a transform with both normative history buffers initialized to zero.
    #[must_use]
    pub fn new() -> Self {
        Self {
            analysis_state: [0.0; QMF_LENGTH],
            synthesis_state: [0.0; SYNTHESIS_LENGTH],
        }
    }

    /// Clears both analysis and synthesis history, for stream discontinuities.
    pub fn reset(&mut self) {
        self.analysis_state.fill(0.0);
        self.synthesis_state.fill(0.0);
    }

    /// Applies clauses 7.2 pseudocode 8 through 12 to one 64-sample block.
    #[must_use]
    pub fn analyze(&mut self, pcm: &[f64; QMF_BANDS]) -> [Complex64; QMF_BANDS] {
        self.analysis_state
            .copy_within(0..QMF_LENGTH - QMF_BANDS, QMF_BANDS);
        for (destination, sample) in self.analysis_state[..QMF_BANDS]
            .iter_mut()
            .zip(pcm.iter().rev())
        {
            *destination = *sample;
        }

        let mut folded = [0.0; 2 * QMF_BANDS];
        for (state, window) in self
            .analysis_state
            .chunks_exact(folded.len())
            .zip(prototype_f64().chunks_exact(folded.len()))
        {
            for ((output, &sample), &weight) in folded.iter_mut().zip(state).zip(window) {
                *output += sample * weight;
            }
        }

        let mut subbands = [Complex64::ZERO; QMF_BANDS];
        if folded.iter().all(|&sample| sample == 0.0) {
            return subbands;
        }
        modulate_analysis(&folded, &mut subbands);
        subbands
    }

    /// Applies clauses 7.3 pseudocode 13 through 17 to one complex timeslot.
    #[must_use]
    pub fn synthesize(&mut self, subbands: &[Complex64; QMF_BANDS]) -> [f64; QMF_BANDS] {
        self.synthesis_state
            .copy_within(0..SYNTHESIS_LENGTH - 2 * QMF_BANDS, 2 * QMF_BANDS);

        synthesize_samples(subbands, &mut self.synthesis_state[..2 * QMF_BANDS]);

        let mut pcm = [0.0; QMF_BANDS];
        let prototype = prototype_f64();
        for (timeslot, output) in pcm.iter_mut().enumerate() {
            for fold in 0..QMF_LENGTH / QMF_BANDS {
                let window_index = fold * QMF_BANDS + timeslot;
                let synthesis_index = if fold % 2 == 0 {
                    2 * fold * QMF_BANDS + timeslot
                } else {
                    2 * (fold - 1) * QMF_BANDS + 3 * QMF_BANDS + timeslot
                };
                *output += self.synthesis_state[synthesis_index] * prototype[window_index];
            }
        }
        pcm
    }
}

impl Default for ReferenceQmf64F64 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IMPULSE_POSITIONS: [usize; 5] = [0, 1, 31, 32, 63];

    #[cfg(target_arch = "x86_64")]
    #[test]
    fn avx_phase_modulation_matches_portable_bits() {
        if !std::is_x86_feature_detected!("avx") {
            return;
        }
        let mut expected = [Complex64::ZERO; QMF_BANDS];
        let mut actual = [Complex64::ZERO; QMF_BANDS];
        for offset in [0, 17, 91] {
            let folded = std::array::from_fn(|i| match (i + offset) % 7 {
                0 => -0.0,
                1 => 0.0,
                _ => (((i * 19 + offset) % 127) as f64 - 63.0) / 64.0,
            });
            modulate_analysis_ordered(&folded, &mut expected);
            modulate_analysis(&folded, &mut actual);
            for (band, (got, want)) in actual.iter().zip(&expected).enumerate() {
                assert_eq!(
                    (got.re.to_bits(), got.im.to_bits()),
                    (want.re.to_bits(), want.im.to_bits()),
                    "offset {offset}, subband {band}"
                );
            }
        }
    }

    fn analyze_indexed_reference(
        qmf: &mut ReferenceQmf64F64,
        pcm: &[f64; QMF_BANDS],
    ) -> [Complex64; QMF_BANDS] {
        qmf.analysis_state
            .copy_within(0..QMF_LENGTH - QMF_BANDS, QMF_BANDS);
        for (destination, sample) in qmf.analysis_state[..QMF_BANDS]
            .iter_mut()
            .zip(pcm.iter().rev())
        {
            *destination = *sample;
        }

        let mut folded = [0.0; 2 * QMF_BANDS];
        let prototype = prototype_f64();
        for (index, value) in folded.iter_mut().enumerate() {
            for fold in 0..QMF_LENGTH / (2 * QMF_BANDS) {
                let window_index = index + fold * 2 * QMF_BANDS;
                *value += qmf.analysis_state[window_index] * prototype[window_index];
            }
        }

        let mut subbands = [Complex64::ZERO; QMF_BANDS];
        for (subband, output) in subbands.iter_mut().enumerate() {
            for (index, sample) in folded.iter().copied().enumerate() {
                let phase = analysis_phase(subband, index);
                *output += Complex64::new(sample * phase.re, sample * phase.im);
            }
        }
        subbands
    }

    fn deterministic_block(block_index: usize) -> [f64; QMF_BANDS] {
        std::array::from_fn(|sample_index| {
            let residue = (block_index * 73 + sample_index * 19) % 503;
            let value = (residue as f64 - 251.0) / 256.0;
            if (block_index + sample_index) % 2 == 0 {
                value
            } else {
                -value
            }
        })
    }

    fn compare_block(
        candidate: &mut ReferenceQmf64F64,
        reference: &mut ReferenceQmf64F64,
        pcm: &[f64; QMF_BANDS],
        block_index: usize,
    ) {
        let expected = analyze_indexed_reference(reference, pcm);
        let actual = candidate.analyze(pcm);
        for (subband, (actual, expected)) in actual.iter().zip(expected.iter()).enumerate() {
            assert_eq!(
                actual.re.to_bits(),
                expected.re.to_bits(),
                "real component differs at block {block_index}, subband {subband}"
            );
            assert_eq!(
                actual.im.to_bits(),
                expected.im.to_bits(),
                "imaginary component differs at block {block_index}, subband {subband}"
            );
        }
    }

    fn compare_zero_flush(
        candidate: &mut ReferenceQmf64F64,
        reference: &mut ReferenceQmf64F64,
        next_block_index: &mut usize,
    ) {
        let alternating_signed_zero =
            std::array::from_fn(|index| if index % 2 == 0 { -0.0 } else { 0.0 });
        compare_block(
            candidate,
            reference,
            &alternating_signed_zero,
            *next_block_index,
        );
        *next_block_index += 1;
        compare_block(candidate, reference, &[-0.0; QMF_BANDS], *next_block_index);
        *next_block_index += 1;
        for _ in 2..16 {
            compare_block(candidate, reference, &[0.0; QMF_BANDS], *next_block_index);
            *next_block_index += 1;
        }
    }

    #[test]
    fn tiled_synthesis_matches_original_sample_order_bits() {
        let mut output = [0.0; 2 * QMF_BANDS];
        for block_index in 0..128 {
            let real = deterministic_block(block_index);
            let imaginary = deterministic_block(block_index + 173);
            let subbands = std::array::from_fn(|band| match block_index {
                0 => Complex64::new(-0.0, 0.0),
                1 => Complex64::new(real[band] * f64::MIN_POSITIVE, imaginary[band]),
                2 => Complex64::new(real[band], imaginary[band] * f64::MIN_POSITIVE),
                _ => Complex64::new(real[band], imaginary[band]),
            });
            synthesize_samples(&subbands, &mut output);

            for (sample_index, actual) in output.iter().enumerate() {
                let mut expected = 0.0;
                for (band, value) in subbands.iter().enumerate() {
                    expected += (value * synthesis_phase(sample_index, band)).re / 64.0;
                }
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "synthesis bits at block {block_index}, sample {sample_index}"
                );
            }
        }
    }

    #[test]
    fn tiled_analysis_matches_original_indexed_f64_bits() {
        let mut candidate = ReferenceQmf64F64::new();
        let mut reference = ReferenceQmf64F64::new();
        let mut block_index = 0;

        for history_index in 0..32 {
            compare_block(
                &mut candidate,
                &mut reference,
                &deterministic_block(history_index),
                block_index,
            );
            block_index += 1;
        }
        candidate.reset();
        reference.reset();
        compare_zero_flush(&mut candidate, &mut reference, &mut block_index);

        for signal_index in 0..256 {
            compare_block(
                &mut candidate,
                &mut reference,
                &deterministic_block(signal_index),
                block_index,
            );
            block_index += 1;
        }

        for (impulse_index, position) in IMPULSE_POSITIONS.iter().copied().enumerate() {
            let amplitude = if impulse_index % 2 == 0 { 1.0 } else { -0.5 };
            let mut impulse = [0.0; QMF_BANDS];
            impulse[position] = amplitude;
            compare_block(&mut candidate, &mut reference, &impulse, block_index);
            block_index += 1;
        }
        compare_zero_flush(&mut candidate, &mut reference, &mut block_index);

        candidate.reset();
        reference.reset();
        for (impulse_index, position) in IMPULSE_POSITIONS.iter().copied().enumerate() {
            let amplitude = if impulse_index % 2 == 0 { -1.0 } else { 0.25 };
            let mut impulse = [0.0; QMF_BANDS];
            impulse[position] = amplitude;
            compare_block(&mut candidate, &mut reference, &impulse, block_index);
            block_index += 1;
        }
        compare_zero_flush(&mut candidate, &mut reference, &mut block_index);

        assert_eq!(block_index, 346, "the regression corpus size changed");
    }
}
