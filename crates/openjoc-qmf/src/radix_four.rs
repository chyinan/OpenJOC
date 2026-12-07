use num_complex::Complex32;
use std::{f64::consts::PI, sync::OnceLock};

use crate::{QMF_BANDS, QMF_LENGTH, generated::PROT64};

const WINDOW_SLOTS: usize = QMF_LENGTH / QMF_BANDS;
const RADIX: usize = 4;
const QUARTER: usize = QMF_BANDS / RADIX;
// The butterfly places its even-frequency outputs before its odd outputs.
const DIGIT_ORDER: [usize; RADIX] = [0, 2, 1, 3];

/// Stateful 64-band radix-4 QMF with single-precision arithmetic.
#[derive(Clone, Debug)]
pub struct SinglePrecisionQmf64 {
    analysis_history: [[f32; QMF_BANDS]; WINDOW_SLOTS],
    synthesis_history: [[f32; WINDOW_SLOTS - 1]; QMF_BANDS],
}

impl Default for SinglePrecisionQmf64 {
    fn default() -> Self {
        Self::new()
    }
}

impl SinglePrecisionQmf64 {
    /// Creates a filterbank with both histories initialized to zero.
    #[must_use]
    pub fn new() -> Self {
        Self {
            analysis_history: [[0.0; QMF_BANDS]; WINDOW_SLOTS],
            synthesis_history: [[0.0; WINDOW_SLOTS - 1]; QMF_BANDS],
        }
    }

    /// Analyzes one slot of PCM whose samples have already been divided by 16.
    #[must_use]
    pub fn analyze_slot(&mut self, pcm: &[f32; QMF_BANDS]) -> [Complex32; QMF_BANDS] {
        self.analysis_history.copy_within(1.., 0);
        self.analysis_history[WINDOW_SLOTS - 1] = *pcm;
        let phase = modulation_phases();
        let input = std::array::from_fn(|index| {
            let sample = QMF_BANDS - 1 - index;
            let windowed = |slot: usize| {
                self.analysis_history[slot][sample]
                    * PROT64[(WINDOW_SLOTS - 1 - slot) * QMF_BANDS + index]
            };
            let mut odd = windowed(3) + windowed(1);
            let mut even = windowed(2) + windowed(0);
            for slot in [5, 7, 9] {
                odd += windowed(slot);
            }
            for slot in [4, 6, 8] {
                even += windowed(slot);
            }
            let Complex32 {
                re: sine,
                im: cosine,
            } = phase[index];
            let real = even * sine - odd * cosine;
            let imag = odd * sine + even * cosine;
            Complex32::new(real / QMF_BANDS as f32, imag / QMF_BANDS as f32)
        });
        let transformed = fft(&input);
        std::array::from_fn(|band| {
            if band % 2 == 0 {
                transformed[band / 2].conj()
            } else {
                transformed[QMF_BANDS - 1 - band / 2]
            }
        })
    }

    /// Synthesizes one slot, leaving output gain of 16 and clipping to the caller.
    #[must_use]
    pub fn synthesize_slot(&mut self, subbands: &[Complex32; QMF_BANDS]) -> [f32; QMF_BANDS] {
        let input = std::array::from_fn(|index| {
            if index < QMF_BANDS / 2 {
                subbands[2 * index].conj()
            } else {
                subbands[2 * (QMF_BANDS - 1 - index) + 1]
            }
        });
        let transformed = fft(&input);
        let phase = modulation_phases();
        std::array::from_fn(|sample| {
            let value = transformed[sample];
            let Complex32 {
                re: sine,
                im: cosine,
            } = phase[sample];
            let even = 2.0 * (value.re * cosine + value.im * sine);
            let odd = 2.0 * (value.im * cosine - value.re * sine);
            let history = &mut self.synthesis_history[sample];
            let output = 2.0 * (even * PROT64[sample] + history[0]);
            for tap in 1..WINDOW_SLOTS - 1 {
                let sample_value = if tap % 2 == 0 { even } else { odd };
                history[tap - 1] = sample_value * PROT64[tap * QMF_BANDS + sample] + history[tap];
            }
            history[WINDOW_SLOTS - 2] = odd * PROT64[(WINDOW_SLOTS - 1) * QMF_BANDS + sample];
            output
        })
    }
}

fn modulation_phases() -> &'static [Complex32; QMF_BANDS] {
    static PHASES: OnceLock<[Complex32; QMF_BANDS]> = OnceLock::new();
    PHASES.get_or_init(|| {
        let mut phase = std::array::from_fn(|index| {
            let angle = PI * index as f64 / (2 * QMF_BANDS) as f64;
            Complex32::new((0.5 * angle.sin()) as f32, (0.5 * angle.cos()) as f32)
        });
        phase[0].re = -0.0;
        phase
    })
}

fn fft_twiddles() -> &'static [Complex32; QMF_BANDS] {
    static TWIDDLES: OnceLock<[Complex32; QMF_BANDS]> = OnceLock::new();
    TWIDDLES.get_or_init(|| {
        std::array::from_fn(|index| match index {
            0 => Complex32::new(1.0, 0.0),
            16 => Complex32::new(0.0, -1.0),
            32 => Complex32::new(-1.0, 0.0),
            48 => Complex32::new(0.0, 1.0),
            _ => {
                let angle = -2.0 * PI * index as f64 / QMF_BANDS as f64;
                Complex32::new(angle.cos() as f32, angle.sin() as f32)
            }
        })
    })
}

fn rotate(value: Complex32, phase: Complex32) -> Complex32 {
    Complex32::new(
        phase.re * value.re - phase.im * value.im,
        phase.re * value.im + phase.im * value.re,
    )
}

fn butterfly([a, b, c, d]: [Complex32; RADIX]) -> [Complex32; RADIX] {
    let even_sum = a + c;
    let odd_sum = b + d;
    let even_diff = a - c;
    let odd_diff = b - d;
    [
        even_sum + odd_sum,
        even_sum - odd_sum,
        Complex32::new(even_diff.re + odd_diff.im, even_diff.im - odd_diff.re),
        Complex32::new(even_diff.re - odd_diff.im, even_diff.im + odd_diff.re),
    ]
}

fn fft(input: &[Complex32; QMF_BANDS]) -> [Complex32; QMF_BANDS] {
    let twiddles = fft_twiddles();
    let mut first = [Complex32::ZERO; QMF_BANDS];
    for column in 0..QUARTER {
        let terms = std::array::from_fn(|row| input[column + QUARTER * row]);
        for (row, value) in butterfly(terms).into_iter().enumerate() {
            first[column + QUARTER * row] = value;
        }
    }
    let mut second = [Complex32::ZERO; QMF_BANDS];
    for (group, digit) in DIGIT_ORDER.into_iter().enumerate() {
        for column in 0..RADIX {
            let base = group * QUARTER + column;
            let terms = std::array::from_fn(|row| {
                let value = first[base + RADIX * row];
                if group == 0 || row == 0 {
                    value
                } else {
                    rotate(value, twiddles[digit * RADIX * row])
                }
            });
            for (row, value) in butterfly(terms).into_iter().enumerate() {
                second[base + RADIX * row] = value;
            }
        }
    }
    let mut output = [Complex32::ZERO; QMF_BANDS];
    for (group, low_digit) in DIGIT_ORDER.into_iter().enumerate() {
        for (row, middle_digit) in DIGIT_ORDER.into_iter().enumerate() {
            let bin = low_digit + RADIX * middle_digit;
            let base = group * QUARTER + row * RADIX;
            let terms = std::array::from_fn(|index| {
                let value = second[base + index];
                if index == 0 {
                    value
                } else {
                    rotate(value, twiddles[(bin * index) % QMF_BANDS])
                }
            });
            for (digit, value) in DIGIT_ORDER.into_iter().zip(butterfly(terms)) {
                output[bin + QUARTER * digit] = value;
            }
        }
    }
    output
}
