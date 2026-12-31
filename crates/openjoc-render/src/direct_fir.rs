//! Shared scalar and adjacent-output kernels for direct binaural FIR.
//!
//! Each lane is a separate output sample, initialized with the preceding
//! sources' accumulated output. Tap order and gain/multiply/add rounding stay
//! identical to the scalar loop. The history prefix may use AVX; incomplete
//! groups stay scalar.

use crate::{BinauralRegisteredSource, OutputChannel};

// The same SIMD implementation specializes for the existing static source and
// for a borrowed dynamic kernel, without changing static call sites or allocating.
pub(crate) trait FirKernel {
    fn left_taps(&self) -> &[f64];
    fn right_taps(&self) -> &[f64];
    fn gain(&self) -> f64;
}

impl FirKernel for BinauralRegisteredSource {
    #[inline]
    fn left_taps(&self) -> &[f64] {
        &self.left_taps
    }

    #[inline]
    fn right_taps(&self) -> &[f64] {
        &self.right_taps
    }

    #[inline]
    fn gain(&self) -> f64 {
        self.definition.gain
    }
}

struct BorrowedKernel<'a> {
    taps: (&'a [f64], &'a [f64]),
    gain: f64,
}

impl FirKernel for BorrowedKernel<'_> {
    #[inline]
    fn left_taps(&self) -> &[f64] {
        self.taps.0
    }

    #[inline]
    fn right_taps(&self) -> &[f64] {
        self.taps.1
    }

    #[inline]
    fn gain(&self) -> f64 {
        self.gain
    }
}

/// Accumulates one source in ascending tap order, starting at the given offset.
/// History holds gained samples and may be longer than this filter.
#[inline]
pub(crate) fn accumulate_source<const ACCELERATE: bool>(
    taps: (&[f64], &[f64]),
    gain: f64,
    history: &[f64],
    samples: &[f64],
    left: &mut [f64],
    right: &mut [f64],
    mut offset: usize,
) -> Result<(), (OutputChannel, usize)> {
    let block_length = samples.len();
    let interior_start = offset.max(taps.0.len() - 1);
    if ACCELERATE {
        offset = accumulate_prefix(taps, gain, history, samples, left, right, offset)?;
    }
    while offset < block_length {
        if ACCELERATE && offset == interior_start && block_length - offset >= 4 {
            offset =
                accumulate_interior(&BorrowedKernel { taps, gain }, samples, left, right, offset)?;
            if offset == block_length {
                break;
            }
        }
        accumulate_sample(
            taps,
            (samples, gain),
            history,
            offset,
            &mut left[offset],
            &mut right[offset],
        );
        if !left[offset].is_finite() {
            return Err((OutputChannel::Left, offset));
        }
        if !right[offset].is_finite() {
            return Err((OutputChannel::Right, offset));
        }
        offset += 1;
    }
    Ok(())
}

/// Scalar accumulation for one sample in a block with input.
#[inline]
pub(crate) fn accumulate_sample(
    (left_taps, right_taps): (&[f64], &[f64]),
    (samples, gain): (&[f64], f64),
    history: &[f64],
    offset: usize,
    left: &mut f64,
    right: &mut f64,
) {
    let current_taps = left_taps.len().min(offset + 1);
    // Keep ascending tap order across both ranges. Current-block samples
    // need gain; history already contains gained samples.
    for tap_index in 0..current_taps {
        let input = samples[offset - tap_index] * gain;
        *left += input * left_taps[tap_index];
        *right += input * right_taps[tap_index];
    }
    for tap_index in current_taps..left_taps.len() {
        let input = history[history.len() - (tap_index - offset)];
        *left += input * left_taps[tap_index];
        *right += input * right_taps[tap_index];
    }
}

/// Advances over complete adjacent-output groups, or leaves `offset` unchanged
/// when no group accelerator is available. Errors retain sample-then-ear order.
pub(crate) fn accumulate_interior(
    source: &impl FirKernel,
    samples: &[f64],
    left: &mut [f64],
    right: &mut [f64],
    offset: usize,
) -> Result<usize, (OutputChannel, usize)> {
    #[cfg(target_arch = "aarch64")]
    let offset = if samples.len() - offset >= 8 {
        accumulate_eight(source, samples, left, right, offset)?
    } else {
        offset
    };
    #[cfg(any(target_arch = "aarch64", target_arch = "wasm32"))]
    if samples.len() - offset >= 4 {
        return accumulate_adjacent_four(source, samples, left, right, offset);
    }
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if samples.len() - offset >= 4 && std::is_x86_feature_detected!("avx") {
        // SAFETY: AVX and OS support were detected above. The helper checks all
        // slice/bounds invariants before its first raw-pointer operation.
        #[allow(unsafe_code)]
        return unsafe { accumulate_avx(source, samples, left, right, offset) };
    }
    // Other architectures retain the original scalar implementation.
    let _ = (source, samples, left, right);
    Ok(offset)
}

// AArch64 can keep four independent f64x2 accumulators per ear in registers.
// Unroll across time, never across taps: each output keeps the portable
// kernel's exact multiply/multiply/add sequence (including the source gain).
#[cfg(target_arch = "aarch64")]
#[inline(never)]
fn accumulate_eight(
    source: &impl FirKernel,
    samples: &[f64],
    left: &mut [f64],
    right: &mut [f64],
    mut offset: usize,
) -> Result<usize, (OutputChannel, usize)> {
    let (lt, rt) = (source.left_taps(), source.right_taps());
    assert!(!lt.is_empty() && lt.len() == rt.len() && offset >= lt.len() - 1);
    assert_eq!(samples.len(), left.len());
    assert_eq!(samples.len(), right.len());
    let gain = source.gain();
    let (left_blocks, _) = left[offset..].as_chunks_mut::<8>();
    let (right_blocks, _) = right[offset..].as_chunks_mut::<8>();
    for (left_block, right_block) in left_blocks.iter_mut().zip(right_blocks) {
        let (mut l, mut r) = (*left_block, *right_block);
        for (tap, (&l_tap, &r_tap)) in lt.iter().zip(rt).enumerate() {
            let input = samples[offset - tap..].first_chunk::<8>().unwrap();
            for lane in 0..8 {
                let x = input[lane] * gain;
                l[lane] += x * l_tap;
                r[lane] += x * r_tap;
            }
        }
        *left_block = l;
        *right_block = r;
        for lane in 0..8 {
            if !l[lane].is_finite() {
                return Err((OutputChannel::Left, offset + lane));
            }
            if !r[lane].is_finite() {
                return Err((OutputChannel::Right, offset + lane));
            }
        }
        offset += 8;
    }
    Ok(offset)
}

// Keep the four output samples independent while exposing enough instruction
// level parallelism for AArch64 and WebAssembly without changing the arithmetic
// graph. Each lane starts from its existing accumulator and visits every tap in
// ascending order; gain multiplication, tap multiplication, and addition remain
// separate operations. This is deliberately safe Rust and does not require
// WebAssembly SIMD support.
#[cfg(any(target_arch = "aarch64", target_arch = "wasm32"))]
#[inline(never)]
fn accumulate_adjacent_four(
    source: &impl FirKernel,
    samples: &[f64],
    left: &mut [f64],
    right: &mut [f64],
    mut offset: usize,
) -> Result<usize, (OutputChannel, usize)> {
    let tap_count = source.left_taps().len();
    assert!(tap_count > 0);
    assert_eq!(tap_count, source.right_taps().len());
    assert_eq!(samples.len(), left.len());
    assert_eq!(samples.len(), right.len());
    assert!(offset >= tap_count - 1 && offset <= samples.len());
    let gain = source.gain();
    while samples.len() - offset >= 4 {
        let mut left_0 = left[offset];
        let mut right_0 = right[offset];
        let mut left_1 = left[offset + 1];
        let mut right_1 = right[offset + 1];
        let mut left_2 = left[offset + 2];
        let mut right_2 = right[offset + 2];
        let mut left_3 = left[offset + 3];
        let mut right_3 = right[offset + 3];
        for tap_index in 0..tap_count {
            let left_tap = source.left_taps()[tap_index];
            let right_tap = source.right_taps()[tap_index];

            let input_0 = samples[offset - tap_index] * gain;
            left_0 += input_0 * left_tap;
            right_0 += input_0 * right_tap;

            let input_1 = samples[offset - tap_index + 1] * gain;
            left_1 += input_1 * left_tap;
            right_1 += input_1 * right_tap;

            let input_2 = samples[offset - tap_index + 2] * gain;
            left_2 += input_2 * left_tap;
            right_2 += input_2 * right_tap;

            let input_3 = samples[offset - tap_index + 3] * gain;
            left_3 += input_3 * left_tap;
            right_3 += input_3 * right_tap;
        }
        left[offset] = left_0;
        right[offset] = right_0;
        left[offset + 1] = left_1;
        right[offset + 1] = right_1;
        left[offset + 2] = left_2;
        right[offset + 2] = right_2;
        left[offset + 3] = left_3;
        right[offset + 3] = right_3;
        for lane in 0..4 {
            if !left[offset + lane].is_finite() {
                return Err((OutputChannel::Left, offset + lane));
            }
            if !right[offset + lane].is_finite() {
                return Err((OutputChannel::Right, offset + lane));
            }
        }
        offset += 4;
    }
    Ok(offset)
}

// This is the only unsafe DSP boundary. No global CPU target flags, FMA,
// horizontal reductions, alignment assumptions, or floating-point mode changes.
#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
#[allow(unsafe_code)]
#[target_feature(enable = "avx")]
unsafe fn accumulate_avx(
    source: &impl FirKernel,
    samples: &[f64],
    left: &mut [f64],
    right: &mut [f64],
    mut offset: usize,
) -> Result<usize, (OutputChannel, usize)> {
    #[cfg(target_arch = "x86")]
    use std::arch::x86::{
        _mm256_add_pd, _mm256_loadu_pd, _mm256_mul_pd, _mm256_set1_pd, _mm256_storeu_pd,
    };
    #[cfg(target_arch = "x86_64")]
    use std::arch::x86_64::{
        _mm256_add_pd, _mm256_loadu_pd, _mm256_mul_pd, _mm256_set1_pd, _mm256_storeu_pd,
    };

    let tap_count = source.left_taps().len();
    assert!(tap_count > 0);
    assert_eq!(tap_count, source.right_taps().len());
    assert_eq!(samples.len(), left.len());
    assert_eq!(samples.len(), right.len());
    assert!(offset >= tap_count - 1 && offset <= samples.len());
    let gain = _mm256_set1_pd(source.gain());
    while samples.len() - offset >= 4 {
        // SAFETY: offset + 3 < every output length. loadu/storeu accept any
        // alignment; the distinct mutable slices cannot alias each other/input.
        let (mut left_acc, mut right_acc) = unsafe {
            (
                _mm256_loadu_pd(left.as_ptr().add(offset)),
                _mm256_loadu_pd(right.as_ptr().add(offset)),
            )
        };
        for tap_index in 0..tap_count {
            // SAFETY: offset >= tap_count - 1 >= tap_index, and the last
            // loaded lane is offset - tap_index + 3 <= offset + 3 < len.
            let input = unsafe { _mm256_loadu_pd(samples.as_ptr().add(offset - tap_index)) };
            let input = _mm256_mul_pd(input, gain);
            left_acc = _mm256_add_pd(
                left_acc,
                _mm256_mul_pd(input, _mm256_set1_pd(source.left_taps()[tap_index])),
            );
            right_acc = _mm256_add_pd(
                right_acc,
                _mm256_mul_pd(input, _mm256_set1_pd(source.right_taps()[tap_index])),
            );
        }
        // SAFETY: the same four in-bounds output elements loaded above.
        unsafe {
            _mm256_storeu_pd(left.as_mut_ptr().add(offset), left_acc);
            _mm256_storeu_pd(right.as_mut_ptr().add(offset), right_acc);
        }
        // Computing later lanes ahead is unobservable: public numeric failure
        // clears both output slices, leaves histories intact, and requires reset.
        for lane in 0..4 {
            if !left[offset + lane].is_finite() {
                return Err((OutputChannel::Left, offset + lane));
            }
            if !right[offset + lane].is_finite() {
                return Err((OutputChannel::Right, offset + lane));
            }
        }
        offset += 4;
    }
    Ok(offset)
}

/// Accumulate four adjacent output samples at a time before the history-free interior.
pub(crate) fn accumulate_prefix(
    taps: (&[f64], &[f64]),
    gain: f64,
    history: &[f64],
    samples: &[f64],
    left: &mut [f64],
    right: &mut [f64],
    offset: usize,
) -> Result<usize, (OutputChannel, usize)> {
    #[cfg(target_arch = "x86_64")]
    if samples.len().min(taps.0.len() - 1).saturating_sub(offset) >= 4
        && std::is_x86_feature_detected!("avx")
    {
        // SAFETY: Runtime AVX feature check. All input/output indices below
        // use bounds-checked Rust slices, including the three straddling taps.
        #[allow(unsafe_code)]
        return unsafe { prefix_avx(taps, gain, history, samples, left, right, offset) };
    }
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (taps, gain, history, samples, left, right);
    Ok(offset)
}

#[cfg(target_arch = "x86_64")]
#[allow(unsafe_code)]
#[target_feature(enable = "avx")]
fn prefix_avx(
    (left_taps, right_taps): (&[f64], &[f64]),
    gain: f64,
    history: &[f64],
    samples: &[f64],
    left: &mut [f64],
    right: &mut [f64],
    mut offset: usize,
) -> Result<usize, (OutputChannel, usize)> {
    use std::arch::x86_64::{
        _mm256_add_pd, _mm256_loadu_pd, _mm256_mul_pd, _mm256_set1_pd, _mm256_storeu_pd,
    };
    assert_eq!(left_taps.len(), right_taps.len());
    assert!(!left_taps.is_empty() && history.len() >= left_taps.len() - 1);
    assert_eq!(samples.len(), left.len());
    assert_eq!(samples.len(), right.len());
    let prefix_end = samples.len().min(left_taps.len() - 1);
    let vector_gain = _mm256_set1_pd(gain);
    while prefix_end.saturating_sub(offset) >= 4 {
        let (left_block, right_block) = (
            &mut left[offset..offset + 4],
            &mut right[offset..offset + 4],
        );
        let mut left_acc = unsafe { _mm256_loadu_pd(left_block.as_ptr()) };
        let mut right_acc = unsafe { _mm256_loadu_pd(right_block.as_ptr()) };
        macro_rules! add {
            ($t:expr,$input:expr) => {{
                let input_vector = $input;
                left_acc = _mm256_add_pd(
                    left_acc,
                    _mm256_mul_pd(input_vector, _mm256_set1_pd(left_taps[$t])),
                );
                right_acc = _mm256_add_pd(
                    right_acc,
                    _mm256_mul_pd(input_vector, _mm256_set1_pd(right_taps[$t])),
                );
            }};
        }
        for tap in 0..=offset {
            let four_samples = &samples[offset - tap..offset - tap + 4];
            add!(
                tap,
                _mm256_mul_pd(
                    unsafe { _mm256_loadu_pd(four_samples.as_ptr()) },
                    vector_gain
                )
            );
        }
        for tap in offset + 1..=offset + 3 {
            let mixed = std::array::from_fn::<_, 4, _>(|lane| {
                let sample_index = offset + lane;
                if sample_index >= tap {
                    samples[sample_index - tap] * gain
                } else {
                    history[history.len() - (tap - sample_index)]
                }
            });
            add!(tap, unsafe { _mm256_loadu_pd(mixed.as_ptr()) });
        }
        for tap in offset + 4..left_taps.len() {
            let history_start = history.len() - (tap - offset);
            let four_samples = &history[history_start..history_start + 4];
            add!(tap, unsafe { _mm256_loadu_pd(four_samples.as_ptr()) });
        }
        unsafe {
            _mm256_storeu_pd(left_block.as_mut_ptr(), left_acc);
            _mm256_storeu_pd(right_block.as_mut_ptr(), right_acc);
        }
        for lane in 0..4 {
            if !left_block[lane].is_finite() {
                return Err((OutputChannel::Left, offset + lane));
            }
            if !right_block[lane].is_finite() {
                return Err((OutputChannel::Right, offset + lane));
            }
        }
        offset += 4;
    }
    Ok(offset)
}
