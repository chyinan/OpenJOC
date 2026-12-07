//! Single-precision TDAC for the legacy AC-3 / E-AC-3 Flat7 carrier path.
//!
//! Keep each product and sum separate so the transform and overlap round at
//! the same points on targets with and without fused multiply-add support.

use std::f64::consts::PI;
use std::sync::LazyLock;

const BINS: usize = 256;
const HALF: usize = BINS / 2;
const RADIX4: [usize; 4] = [0, 2, 1, 3];
const RADIX8: [usize; 8] = [0, 4, 2, 6, 1, 5, 3, 7];
type Complex = (f32, f32);

fn add(a: Complex, b: Complex) -> Complex {
    (a.0 + b.0, a.1 + b.1)
}

fn sub(a: Complex, b: Complex) -> Complex {
    (a.0 - b.0, a.1 - b.1)
}

fn radix4([even_head, odd_head, even_tail, odd_tail]: [Complex; 4]) -> [Complex; 4] {
    let even = add(even_head, even_tail);
    let odd = add(odd_head, odd_tail);
    let even_difference = sub(even_head, even_tail);
    let (real, imaginary) = sub(odd_head, odd_tail);
    let odd_difference = (imaginary, -real);
    [
        add(even, odd),
        sub(even, odd),
        add(even_difference, odd_difference),
        sub(even_difference, odd_difference),
    ]
}

fn radix8(x: [Complex; 8]) -> [Complex; 8] {
    let even = radix4([x[0], x[2], x[4], x[6]]);
    let odd = radix4([x[1], x[3], x[5], x[7]]);
    let scale = std::f32::consts::FRAC_1_SQRT_2;
    let (r1, i1) = (odd[2].0 * scale, odd[2].1 * scale);
    let (r3, i3) = (odd[3].0 * scale, odd[3].1 * scale);
    let turns = [
        odd[0],
        (odd[1].1, -odd[1].0),
        (r1 + i1, i1 - r1),
        (i3 - r3, -(i3 + r3)),
    ];
    std::array::from_fn(|i| {
        let k = i / 2;
        if i % 2 == 0 {
            add(even[k], turns[k])
        } else {
            sub(even[k], turns[k])
        }
    })
}

struct Rotations {
    before: [Complex; HALF],
    fft: [Complex; HALF],
    after: [Complex; HALF],
}

impl Rotations {
    fn new(size: usize) -> Self {
        Self {
            before: std::array::from_fn(|k| {
                let theta = PI * (k as f64 + 0.25) / (2 * size) as f64;
                ((0.5 * theta.sin()) as f32, (0.5 * theta.cos()) as f32)
            }),
            fft: std::array::from_fn(|k| {
                let theta = -2.0 * PI * k as f64 / size as f64;
                let quarter = size / 4;
                if k % quarter == 0 {
                    [(1.0, 0.0), (0.0, -1.0), (-1.0, 0.0), (0.0, 1.0)][(k / quarter) % 4]
                } else {
                    (theta.cos() as f32, theta.sin() as f32)
                }
            }),
            after: std::array::from_fn(|k| {
                let theta = PI * k as f64 / (2 * size) as f64;
                let complement = PI * (size as f64 - k as f64) / (2 * size) as f64;
                (theta.sin() as f32, complement.sin() as f32)
            }),
        }
    }
}

static LONG: LazyLock<Rotations> = LazyLock::new(|| Rotations::new(128));
static SHORT: LazyLock<Rotations> = LazyLock::new(|| Rotations::new(64));

fn rotate((r, i): Complex, (a, b): Complex) -> Complex {
    (r * a - i * b, i * a + r * b)
}

fn transform(track: &[f32], output: &mut [f32]) {
    let size = track.len() / 2;
    let (rotations, order): (&Rotations, &[usize]) = if size == HALF {
        (&LONG, &RADIX8)
    } else {
        (&SHORT, &RADIX4)
    };
    let result: [Complex; HALF] = std::array::from_fn(|k| {
        if k >= size {
            return (0.0, 0.0);
        }
        let (a, b) = rotations.before[k];
        let u = track[2 * k];
        let v = track[2 * size - 1 - 2 * k];
        (v * a + u * b, v * b - u * a)
    });
    let mut columns = [(0.0, 0.0); HALF];
    for i in 0..16 {
        if size == HALF {
            let lanes = radix8(std::array::from_fn(|k| result[i + 16 * k]));
            for (group, value) in lanes.into_iter().enumerate() {
                columns[i + 16 * group] = value;
            }
        } else {
            let lanes = radix4(std::array::from_fn(|k| result[i + 16 * k]));
            for (group, value) in lanes.into_iter().enumerate() {
                columns[i + 16 * group] = value;
            }
        }
    }
    for (group, &digit) in order.iter().enumerate() {
        let base = group * 16;
        for column in 0..4 {
            let values = radix4(std::array::from_fn(|k| {
                let input = columns[base + column + 4 * k];
                if group == 0 || k == 0 {
                    input
                } else {
                    rotate(input, rotations.fft[digit * 4 * k])
                }
            }));
            for (lane, value) in values.into_iter().enumerate() {
                columns[base + column + 4 * lane] = value;
            }
        }
    }
    for (group, &digit) in order.iter().enumerate() {
        for (row, &radix_digit) in RADIX4.iter().enumerate() {
            let frequency = digit + order.len() * radix_digit;
            let base = group * 16 + row * 4;
            let values = radix4(std::array::from_fn(|k| {
                let input = columns[base + k];
                if k == 0 {
                    input
                } else {
                    rotate(input, rotations.fft[(frequency * k) % size])
                }
            }));
            for ((x, y), lane) in values.into_iter().zip(RADIX4) {
                let k = frequency + 4 * order.len() * lane;
                let (a, b) = rotations.after[k];
                output[2 * k] = 2.0 * (x * b + y * a);
                output[2 * size - 1 - 2 * k] = 2.0 * (x * a - y * b);
            }
        }
    }
}

fn fullband_fold(coefficients: &[f64; BINS], short: bool) -> [f32; BINS] {
    let mut folded = [0.0; BINS];
    let partitions = if short { 2 } else { 1 };
    let size = BINS / partitions;
    let mut track = [0.0_f32; BINS];
    let mut output = [0.0_f32; BINS];
    for part in 0..partitions {
        for (k, value) in track[..size].iter_mut().enumerate() {
            let index = BINS - partitions + part - k * partitions;
            let coefficient = coefficients[index] as f32;
            *value = if k % 2 == 0 {
                coefficient
            } else {
                -coefficient
            };
        }
        transform(&track[..size], &mut output[..size]);
        for k in 0..size / 2 {
            folded[part * size / 2 + k] = output[2 * k];
            folded[BINS - 1 - part * size / 2 - k] = output[2 * k + 1];
        }
    }
    folded
}

static SINE: LazyLock<[f32; 4096]> =
    LazyLock::new(|| std::array::from_fn(|i| (PI * i as f64 / 2048.0).sin() as f32));

fn lfe_fold(coefficients: &[f64; BINS]) -> [f32; BINS] {
    let mut real = [0.0; HALF];
    let mut imaginary = [0.0; HALF];
    for k in 0..64 {
        let phase = |j: usize| 4 * j + 1 + 2 * (j % 2) + 32 * j.div_ceil(2) * k;
        let real_term =
            |j: usize| coefficients[j] as f32 * SINE[(phase(j) + 2048 * (j % 2)) & 4095];
        let imag_term = |j: usize| coefficients[j] as f32 * SINE[(phase(j) + 3072) & 4095];
        let a = ((real_term(4) + real_term(0)) + real_term(7)) + real_term(3);
        let b = ((real_term(2) + real_term(6)) + real_term(5)) + real_term(1);
        real[k] = b + a;
        real[k + 64] = a - b;
        let a = ((imag_term(4) + imag_term(0)) + imag_term(7)) + imag_term(3);
        let b = ((imag_term(6) + imag_term(2)) + imag_term(5)) + imag_term(1);
        imaginary[k] = b + a;
        imaginary[k + 64] = a - b;
    }
    let mut folded = [0.0; BINS];
    for k in 0..HALF {
        let (x, y) = (real[k], imaginary[k]);
        let (a, b) = (SINE[2049 + k * 8], SINE[3073 + k * 8]);
        folded[k] = x * b - y * a;
        folded[k + HALF] = x * a + y * b;
    }
    folded
}

static WINDOW: LazyLock<[f32; BINS]> = LazyLock::new(|| {
    let weights: [f64; BINS + 1] = std::array::from_fn(|k| {
        let u = k as f64 / 128.0 - 1.0;
        let x = 5.0 * PI * (1.0 - u * u).sqrt();
        let mut term = 1.0;
        let mut total = term;
        for j in 1..=40 {
            term *= (x * x / 4.0) / (j * j) as f64;
            total += term;
        }
        total
    });
    let total: f64 = weights.iter().sum();
    let mut accumulated = 0.0;
    let mut window: [f32; BINS] = std::array::from_fn(|i| {
        accumulated += weights[i];
        (accumulated / total).sqrt() as f32
    });
    // Last-place rounding differences against the measured Flat7 synthesis window.
    for i in [21, 24, 27, 34, 194] {
        window[i] = f32::from_bits(window[i].to_bits() + 1);
    }
    for i in [57, 74, 76, 80, 89, 93, 105] {
        window[i] = f32::from_bits(window[i].to_bits() - 1);
    }
    window
});

pub(crate) fn synthesize(
    coefficients: &[f64; BINS],
    delay: &mut [f64],
    short: bool,
    lfe: bool,
) -> [f64; BINS] {
    let folded = if lfe {
        lfe_fold(coefficients)
    } else {
        fullband_fold(coefficients, short)
    };
    let folded = folded.map(|x| x.clamp(-1.0, 1.0));
    let mut output = [0.0; BINS];
    let scaled = |x: f32| f64::from(2.0 * x.clamp(-1.0, 1.0));
    for i in 0..64 {
        let j = 2 * i;
        let t = 255 - j;
        let x = folded[192 + i];
        let y = delay[i] as f32;
        output[j] = scaled(-(y * WINDOW[t]) - x * WINDOW[j]);
        output[t] = scaled(x * WINDOW[t] - y * WINDOW[j]);

        let j = j + 1;
        let t = t - 1;
        let x = folded[63 - i];
        let y = delay[127 - i] as f32;
        output[j] = scaled(x * WINDOW[j] + y * WINDOW[t]);
        output[t] = scaled(y * WINDOW[j] - x * WINDOW[t]);
    }
    for (slot, &value) in delay.iter_mut().zip(&folded[64..192]) {
        *slot = f64::from(value);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sampled_bits(pcm: &[f64; BINS]) -> [u32; 6] {
        [0, 31, 63, 127, 192, 255].map(|i| (pcm[i] as f32).to_bits())
    }

    #[test]
    fn fullband_and_lfe_synthesis_match_independent_single_precision_replay() {
        let mut coefficients = [0.0; BINS];
        for (i, value) in [
            (0, 0.1),
            (1, -0.04),
            (2, 0.013),
            (3, -0.024),
            (5, 0.0625),
            (6, -0.017578125),
            (43, 0.0234375),
            (176, -0.03125),
            (255, 0.0185546875),
        ] {
            coefficients[i] = value;
        }

        let mut delay = [0.0; HALF];
        let long = synthesize(&coefficients, &mut delay, false, false);
        let short = synthesize(&coefficients, &mut delay, true, false);
        let lfe = synthesize(&coefficients, &mut [0.0; HALF], false, true);

        assert_eq!(
            sampled_bits(&long),
            [
                0xb7ba_2d0e,
                0x3a81_5301,
                0xbd04_df1e,
                0x3d9a_bcaf,
                0x3e72_a8bf,
                0x3e27_1ddc
            ]
        );
        assert_eq!(
            sampled_bits(&short),
            [
                0x3cc2_fa8b,
                0x3eac_6710,
                0x3daf_d46a,
                0x3e3a_af03,
                0x3d58_b92e,
                0x3e25_a131
            ]
        );
        assert_eq!(
            sampled_bits(&lfe),
            [
                0xb731_9838,
                0xbafc_b2fd,
                0xbd3d_b939,
                0x3b02_c8ce,
                0x3ead_3e3a,
                0x3d9f_69eb
            ]
        );
    }
}
