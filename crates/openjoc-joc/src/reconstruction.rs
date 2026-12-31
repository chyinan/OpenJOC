// pattern: Functional Core

use crate::{QuantMode, Slope};
use num_complex::Complex64;
use std::{cmp::Ordering, fmt};

const QMF_SUBBANDS: usize = 64;
pub(crate) const MATRIX_TIMESLOTS: usize = 24;

#[derive(Clone, Copy)]
pub(crate) enum MatrixTiming {
    Conformance,
    SinglePrecision { previous_available: bool },
}

/// The eight parameter-band resolutions from TS 103 420 table 50.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JocBandCount {
    One,
    Three,
    Five,
    Seven,
    Nine,
    Twelve,
    Fifteen,
    TwentyThree,
}

impl JocBandCount {
    /// All allowed values, in table 50 signalling order.
    pub const ALL: [Self; 8] = [
        Self::One,
        Self::Three,
        Self::Five,
        Self::Seven,
        Self::Nine,
        Self::Twelve,
        Self::Fifteen,
        Self::TwentyThree,
    ];

    /// Returns the number of parameter bands.
    #[must_use]
    pub const fn value(self) -> u8 {
        match self {
            Self::One => 1,
            Self::Three => 3,
            Self::Five => 5,
            Self::Seven => 7,
            Self::Nine => 9,
            Self::Twelve => 12,
            Self::Fifteen => 15,
            Self::TwentyThree => 23,
        }
    }
}

impl TryFrom<u8> for JocBandCount {
    type Error = ReconstructionError;

    fn try_from(value: u8) -> Result<Self, Self::Error> {
        match value {
            1 => Ok(Self::One),
            3 => Ok(Self::Three),
            5 => Ok(Self::Five),
            7 => Ok(Self::Seven),
            9 => Ok(Self::Nine),
            12 => Ok(Self::Twelve),
            15 => Ok(Self::Fifteen),
            23 => Ok(Self::TwentyThree),
            value => Err(ReconstructionError::InvalidBandCount { count: value }),
        }
    }
}

/// Validation failures in the normative reconstruction stages.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReconstructionError {
    InvalidBandCount { count: u8 },
    InvalidSubband { subband: u8 },
    InvalidChannel { index: u8, channel_count: u8 },
    InvalidChannelCount { count: usize },
    QuantizedValueOutOfRange { value: u16, steps: u16 },
    DimensionMismatch { context: &'static str },
    InvalidDataPointCount { count: usize },
    InvalidTimeslotCount { count: usize },
}

impl fmt::Display for ReconstructionError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBandCount { count } => write!(formatter, "invalid JOC band count {count}"),
            Self::InvalidSubband { subband } => write!(formatter, "invalid QMF subband {subband}"),
            Self::InvalidChannel {
                index,
                channel_count,
            } => write!(
                formatter,
                "invalid channel index {index} for {channel_count} channels"
            ),
            Self::InvalidChannelCount { count } => {
                write!(formatter, "invalid channel count {count}")
            }
            Self::QuantizedValueOutOfRange { value, steps } => {
                write!(formatter, "quantized value {value} exceeds {steps} steps")
            }
            Self::DimensionMismatch { context } => {
                write!(formatter, "dimension mismatch in {context}")
            }
            Self::InvalidDataPointCount { count } => {
                write!(formatter, "invalid data point count {count}")
            }
            Self::InvalidTimeslotCount { count } => {
                write!(formatter, "invalid timeslot count {count}")
            }
        }
    }
}

impl std::error::Error for ReconstructionError {}

/// Output of clause 6.6.5, including the state carried into the next frame.
#[derive(Clone, Debug, PartialEq)]
pub struct InterpolatedMatrix {
    /// Matrix layout is `[timeslot][channel][subband]`.
    pub matrix: Vec<Vec<[f64; QMF_SUBBANDS]>>,
    /// Final data-point coefficients carried forward as the next frame's
    /// previous matrix, with layout `[channel][subband]`. The public field name
    /// is retained for compatibility; prefer [`Self::carry_forward_coefficients`].
    pub next_previous: Vec<[f64; QMF_SUBBANDS]>,
}

impl InterpolatedMatrix {
    /// Borrows the coefficients carried into the next frame, without copying
    /// or changing their `[channel][subband]` layout.
    #[must_use]
    pub fn carry_forward_coefficients(&self) -> &[[f64; QMF_SUBBANDS]] {
        &self.next_previous
    }
}

/// Differentially decodes sparse symbols into quantized coefficient matrices.
///
/// Based on clause 6.6.2 pseudocode 2, with zero gain on unselected channels.
/// The output layout is `[channel][band]`;
/// the coefficients still require dequantization.
///
/// # Errors
///
/// Returns [`ReconstructionError`] for invalid channels, dimensions, or symbols.
pub fn decode_sparse_coefficients(
    channel_count: u8,
    mode: QuantMode,
    initial_channel: u8,
    channel_deltas: &[u16],
    vector_symbols: &[u16],
) -> Result<Vec<Vec<u16>>, ReconstructionError> {
    if !matches!(channel_count, 5 | 7) {
        return Err(ReconstructionError::InvalidChannelCount {
            count: usize::from(channel_count),
        });
    }
    if initial_channel >= channel_count {
        return Err(ReconstructionError::InvalidChannel {
            index: initial_channel,
            channel_count,
        });
    }
    if vector_symbols.is_empty() || channel_deltas.len() + 1 != vector_symbols.len() {
        return Err(ReconstructionError::DimensionMismatch {
            context: "sparse differential data",
        });
    }
    let steps = mode.steps();
    validate_symbols(vector_symbols, steps)?;
    for &delta in channel_deltas {
        if delta >= u16::from(channel_count) {
            return Err(ReconstructionError::InvalidChannel {
                index: u8::try_from(delta).unwrap_or(u8::MAX),
                channel_count,
            });
        }
    }

    let bands = vector_symbols.len();
    let offset = match mode {
        QuantMode::Coarse96 => 50,
        QuantMode::Fine192 => 100,
    };
    let channels = usize::from(channel_count);
    let mut selected = usize::from(initial_channel);
    let mut matrix = vec![vec![steps / 2; bands]; channels];
    let mut previous_channel = None;
    for band in 0..bands {
        if band > 0 {
            selected = (selected + usize::from(channel_deltas[band - 1])) % channels;
        }
        // On a channel change the old matrix held offset in the previous band.
        let predictor = if previous_channel == Some(selected) {
            matrix[selected][band - 1]
        } else {
            offset
        };
        matrix[selected][band] = (predictor + vector_symbols[band]) % steps;
        previous_channel = Some(selected);
    }
    Ok(matrix)
}

/// Differentially decodes full-matrix symbols into quantized coefficients.
///
/// Applies clause 6.6.2 pseudocode 3. The output layout is `[channel][band]`;
/// the coefficients still require dequantization.
///
/// # Errors
///
/// Returns [`ReconstructionError`] for empty/ragged matrices or invalid symbols.
pub fn decode_full_coefficients(
    mode: QuantMode,
    matrix_symbols: &[Vec<u16>],
) -> Result<Vec<Vec<u16>>, ReconstructionError> {
    let Some(first) = matrix_symbols.first() else {
        return Err(ReconstructionError::InvalidChannelCount { count: 0 });
    };
    if first.is_empty()
        || matrix_symbols
            .iter()
            .any(|channel| channel.len() != first.len())
    {
        return Err(ReconstructionError::DimensionMismatch {
            context: "full differential data",
        });
    }
    let steps = mode.steps();
    let offset = steps / 2;
    let mut output = Vec::with_capacity(matrix_symbols.len());
    for symbols in matrix_symbols {
        validate_symbols(symbols, steps)?;
        let mut channel = Vec::with_capacity(symbols.len());
        for (band, symbol) in symbols.iter().copied().enumerate() {
            let previous = if band == 0 { offset } else { channel[band - 1] };
            channel.push((previous + symbol) % steps);
        }
        output.push(channel);
    }
    Ok(output)
}

/// Applies clause 6.6.4 pseudocode 5 for one quantized coefficient.
///
/// # Errors
///
/// Returns [`ReconstructionError`] if `quantized` is outside the selected mode.
pub fn dequantize(quantized: u16, mode: QuantMode) -> Result<f64, ReconstructionError> {
    let steps = mode.steps();
    if quantized >= steps {
        return Err(ReconstructionError::QuantizedValueOutOfRange {
            value: quantized,
            steps,
        });
    }
    Ok((f64::from(quantized) - f64::from(steps) / 2.0) * 820.0
        / (4096.0 * (1.0 + f64::from(mode.index()))))
}

/// Maps one QMF subband through the exact grouped ranges of table 54.
///
/// # Errors
///
/// Returns [`ReconstructionError`] for subband indices above 63.
pub fn qmf_subband_to_parameter_band(
    count: JocBandCount,
    subband: u8,
) -> Result<u8, ReconstructionError> {
    if subband >= 64 {
        return Err(ReconstructionError::InvalidSubband { subband });
    }
    let widths: &[u8] = match count {
        JocBandCount::One => &[64],
        JocBandCount::Three => &[3, 11, 50],
        JocBandCount::Five => &[1, 2, 6, 14, 41],
        JocBandCount::Seven => &[1, 1, 2, 4, 6, 9, 41],
        JocBandCount::Nine => &[1, 1, 1, 2, 2, 2, 5, 9, 41],
        JocBandCount::Twelve => &[1, 1, 1, 1, 2, 2, 3, 3, 4, 5, 12, 29],
        JocBandCount::Fifteen => &[1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 3, 4, 5, 12, 29],
        JocBandCount::TwentyThree => &[
            1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 4, 5, 6, 7, 16,
        ],
    };
    let mut boundary = 0_u8;
    for (band, width) in widths.iter().copied().enumerate() {
        boundary += width;
        if subband < boundary {
            return Ok(u8::try_from(band).unwrap_or(u8::MAX));
        }
    }
    Err(ReconstructionError::InvalidSubband { subband })
}

/// Applies clause 6.6.5 and returns both this frame's matrix and next state.
///
/// # Errors
///
/// Returns [`ReconstructionError`] for invalid point, channel, band, offset, or
/// previous-state dimensions.
pub fn interpolate_matrix(
    points: &[Vec<Vec<f64>>],
    previous: &[[f64; QMF_SUBBANDS]],
    slope: Slope,
    offsets: &[Option<u8>],
    band_count: JocBandCount,
    timeslots: usize,
) -> Result<InterpolatedMatrix, ReconstructionError> {
    interpolate_matrix_with_timing(
        points,
        previous,
        slope,
        offsets,
        band_count,
        timeslots,
        MatrixTiming::Conformance,
    )
}

#[allow(clippy::too_many_lines)]
pub(crate) fn interpolate_matrix_with_timing(
    points: &[Vec<Vec<f64>>],
    previous: &[[f64; QMF_SUBBANDS]],
    slope: Slope,
    offsets: &[Option<u8>],
    band_count: JocBandCount,
    timeslots: usize,
    timing: MatrixTiming,
) -> Result<InterpolatedMatrix, ReconstructionError> {
    if !matches!(points.len(), 1 | 2) {
        return Err(ReconstructionError::InvalidDataPointCount {
            count: points.len(),
        });
    }
    if timeslots == 0 {
        return Err(ReconstructionError::InvalidTimeslotCount { count: timeslots });
    }
    let timeslot_denominator = f64::from(
        u32::try_from(timeslots)
            .map_err(|_| ReconstructionError::InvalidTimeslotCount { count: timeslots })?,
    );
    if offsets.len() != points.len() || points.iter().any(|point| point.len() != previous.len()) {
        return Err(ReconstructionError::DimensionMismatch {
            context: "interpolation points",
        });
    }
    let bands = usize::from(band_count.value());
    if points
        .iter()
        .flat_map(|point| point.iter())
        .any(|channel| channel.len() != bands)
    {
        return Err(ReconstructionError::DimensionMismatch {
            context: "interpolation parameter bands",
        });
    }
    if slope == Slope::Steep && offsets.iter().any(Option::is_none) {
        return Err(ReconstructionError::DimensionMismatch {
            context: "steep interpolation offsets",
        });
    }

    let channels = previous.len();
    let mut matrix = vec![vec![[0.0; QMF_SUBBANDS]; channels]; timeslots];
    let mut band_for_subband = [0_usize; QMF_SUBBANDS];
    for (subband, band) in band_for_subband.iter_mut().enumerate() {
        *band = usize::from(qmf_subband_to_parameter_band(
            band_count,
            u8::try_from(subband).unwrap_or(u8::MAX),
        )?);
    }
    for channel in 0..channels {
        // A band's old subband values need not be uniform after a band-count
        // change. Only reuse arithmetic when every operand is bit-identical,
        // including the old coefficient's signed zero / NaN payload.
        let mut subband = 0;
        while subband < QMF_SUBBANDS {
            let parameter_band = band_for_subband[subband];
            let old_bits = previous[channel][subband].to_bits();
            let mut end = subband + 1;
            while end < QMF_SUBBANDS
                && band_for_subband[end] == parameter_band
                && previous[channel][end].to_bits() == old_bits
            {
                end += 1;
            }
            for (timeslot, slot) in matrix.iter_mut().enumerate() {
                if let MatrixTiming::SinglePrecision { previous_available } = timing {
                    let value = single_precision_coefficient(
                        timeslot,
                        previous_available.then_some(previous[channel][subband]),
                        points[0][channel][parameter_band],
                        points.get(1).map(|point| point[channel][parameter_band]),
                        slope,
                        offsets,
                    );
                    slot[channel][subband..end].fill(value);
                    continue;
                }
                let timeslot_one =
                    f64::from(u32::try_from(timeslot + 1).map_err(|_| {
                        ReconstructionError::InvalidTimeslotCount { count: timeslots }
                    })?);
                let value = match slope {
                    Slope::Smooth if points.len() == 1 => {
                        let delta = points[0][channel][parameter_band] - previous[channel][subband];
                        previous[channel][subband] + timeslot_one * delta / timeslot_denominator
                    }
                    Slope::Smooth => {
                        let midpoint = timeslots / 2;
                        if timeslot < midpoint {
                            let delta =
                                points[0][channel][parameter_band] - previous[channel][subband];
                            let midpoint_f64 =
                                f64::from(u32::try_from(midpoint).map_err(|_| {
                                    ReconstructionError::InvalidTimeslotCount { count: timeslots }
                                })?);
                            previous[channel][subband] + timeslot_one * delta / midpoint_f64
                        } else {
                            let delta = points[1][channel][parameter_band]
                                - points[0][channel][parameter_band];
                            let second_position = f64::from(
                                u32::try_from(timeslot - midpoint + 1).map_err(|_| {
                                    ReconstructionError::InvalidTimeslotCount { count: timeslots }
                                })?,
                            );
                            let second_length =
                                f64::from(u32::try_from(timeslots - midpoint).map_err(|_| {
                                    ReconstructionError::InvalidTimeslotCount { count: timeslots }
                                })?);
                            points[0][channel][parameter_band]
                                + second_position * delta / second_length
                        }
                    }
                    Slope::Steep if points.len() == 1 => {
                        if timeslot < usize::from(offsets[0].unwrap_or(u8::MAX)) {
                            previous[channel][subband]
                        } else {
                            points[0][channel][parameter_band]
                        }
                    }
                    Slope::Steep => {
                        if timeslot < usize::from(offsets[0].unwrap_or(u8::MAX)) {
                            previous[channel][subband]
                        } else if timeslot < usize::from(offsets[1].unwrap_or(u8::MAX)) {
                            points[0][channel][parameter_band]
                        } else {
                            points[1][channel][parameter_band]
                        }
                    }
                };
                slot[channel][subband..end].fill(value);
            }
            subband = end;
        }
    }
    let last = points
        .last()
        .ok_or(ReconstructionError::InvalidDataPointCount { count: 0 })?;
    let mut carry_forward_coefficients = vec![[0.0; QMF_SUBBANDS]; channels];
    for (channel_output, channel_last) in carry_forward_coefficients.iter_mut().zip(last) {
        for (subband, output) in channel_output.iter_mut().enumerate() {
            let parameter_band = band_for_subband[subband];
            *output = channel_last[parameter_band];
        }
    }
    Ok(InterpolatedMatrix {
        matrix,
        next_previous: carry_forward_coefficients,
    })
}

fn single_precision_coefficient(
    timeslot: usize,
    previous: Option<f64>,
    first: f64,
    second: Option<f64>,
    slope: Slope,
    offsets: &[Option<u8>],
) -> f64 {
    match slope {
        Slope::Steep => {
            // Parsed steep offsets are one-based.
            if timeslot + 1 < usize::from(offsets[0].unwrap_or(u8::MAX)) {
                previous.unwrap_or(first)
            } else if let Some(second) = second
                && timeslot + 1 >= usize::from(offsets[1].unwrap_or(u8::MAX))
            {
                second
            } else {
                first
            }
        }
        Slope::Smooth => {
            let midpoint = MATRIX_TIMESLOTS / 2;
            if let Some(second) = second {
                match timeslot.cmp(&midpoint) {
                    Ordering::Less => previous.map_or(first, |previous| {
                        single_precision_blend(previous, first, timeslot + 1, midpoint)
                    }),
                    Ordering::Equal => first,
                    Ordering::Greater => {
                        single_precision_blend(first, second, timeslot - midpoint, midpoint)
                    }
                }
            } else {
                previous.map_or(first, |previous| {
                    single_precision_blend(previous, first, timeslot + 1, MATRIX_TIMESLOTS)
                })
            }
        }
    }
}

fn single_precision_blend(previous: f64, current: f64, position: usize, span: usize) -> f64 {
    let alpha = position as f32 * (1.0 / span as f32);
    let previous = (1.0 - alpha) * previous as f32;
    let current = alpha * current as f32;
    f64::from(current + previous)
}

/// Reconstructs basis-row QMF values by clause 6.6.6 complex matrix multiplication.
///
/// Inputs use `[channel][timeslot][subband]`; matrices use
/// `[basis_row][channel][timeslot][subband]`, and outputs use
/// `[basis_row][timeslot][subband]`. Rows retain matrix order; this stage does
/// not assign authored-object identities or synthesize PCM.
///
/// # Errors
///
/// Returns [`ReconstructionError`] for any mismatched channel/timeslot shape.
pub fn reconstruct_basis_qmf(
    inputs: &[Vec<[Complex64; QMF_SUBBANDS]>],
    matrices: &[Vec<Vec<[f64; QMF_SUBBANDS]>>],
) -> Result<Vec<Vec<[Complex64; QMF_SUBBANDS]>>, ReconstructionError> {
    let Some(first_input) = inputs.first() else {
        return Err(ReconstructionError::InvalidChannelCount { count: 0 });
    };
    let timeslots = first_input.len();
    if inputs.iter().any(|channel| channel.len() != timeslots)
        || matrices.iter().any(|object| {
            object.len() != inputs.len() || object.iter().any(|channel| channel.len() != timeslots)
        })
    {
        return Err(ReconstructionError::DimensionMismatch {
            context: "object reconstruction",
        });
    }
    let mut outputs = vec![vec![[Complex64::ZERO; QMF_SUBBANDS]; timeslots]; matrices.len()];
    for (object_index, object) in matrices.iter().enumerate() {
        for (channel_index, channel_matrix) in object.iter().enumerate() {
            for (timeslot, coefficients) in channel_matrix.iter().enumerate() {
                for (subband, coefficient) in coefficients.iter().copied().enumerate() {
                    outputs[object_index][timeslot][subband] +=
                        inputs[channel_index][timeslot][subband] * coefficient;
                }
            }
        }
    }
    Ok(outputs)
}

fn validate_symbols(symbols: &[u16], steps: u16) -> Result<(), ReconstructionError> {
    for &value in symbols {
        if value >= steps {
            return Err(ReconstructionError::QuantizedValueOutOfRange { value, steps });
        }
    }
    Ok(())
}

#[cfg(test)]
mod interpolation_run_tests {
    use super::*;

    // Independent pre-broadcast scalar oracle: visit every subband using its own
    // previous coefficient and original arithmetic. Only the unchanged binary32
    // helper is shared; do not use run discovery in the oracle.
    fn conformance_scalar(
        old: f64,
        points: &[f64],
        slot: usize,
        slots: usize,
        slope: Slope,
        offsets: &[Option<u8>],
    ) -> f64 {
        let one = (slot + 1) as f64;
        match slope {
            Slope::Smooth if points.len() == 1 => old + one * (points[0] - old) / slots as f64,
            Slope::Smooth => {
                let midpoint = slots / 2;
                if slot < midpoint {
                    old + one * (points[0] - old) / midpoint as f64
                } else {
                    points[0]
                        + (slot - midpoint + 1) as f64 * (points[1] - points[0])
                            / (slots - midpoint) as f64
                }
            }
            Slope::Steep => {
                if slot < usize::from(offsets[0].unwrap()) {
                    old
                } else if points.len() == 2 && slot >= usize::from(offsets[1].unwrap()) {
                    points[1]
                } else {
                    points[0]
                }
            }
        }
    }

    fn assert_sample_bits(actual: f64, expected: f64) {
        if expected.is_nan() {
            // NaN payload propagation is not a cross-platform PCM contract.
            assert!(actual.is_nan());
        } else {
            assert_eq!(actual.to_bits(), expected.to_bits());
        }
    }

    #[test]
    fn coefficient_runs_match_scalar_oracle_across_changed_band_grids() {
        let mut previous = vec![[0.0; QMF_SUBBANDS]; 2];
        // Advance the same carry state through every grid. Both a prior coarse
        // grid subdivided by a new grid and a new wider band with unequal
        // previous subbands must behave exactly like individual calculations.
        for old_grid in JocBandCount::ALL {
            let old_bands = usize::from(old_grid.value());
            let old_point = vec![
                (0..2)
                    .map(|c| {
                        (0..old_bands)
                            .map(|b| (c * 5 + b) as f64 / 9.0 - 1.0)
                            .collect()
                    })
                    .collect(),
            ];
            previous = interpolate_matrix_with_timing(
                &old_point,
                &previous,
                Slope::Smooth,
                &[None],
                old_grid,
                24,
                MatrixTiming::Conformance,
            )
            .unwrap()
            .next_previous;
            for new_grid in JocBandCount::ALL {
                let bands = usize::from(new_grid.value());
                for slope in [Slope::Smooth, Slope::Steep] {
                    for count in [1, 2] {
                        let points: Vec<Vec<Vec<f64>>> = (0..count)
                            .map(|n| {
                                (0..2)
                                    .map(|c| {
                                        (0..bands)
                                            .map(|b| (n * 3 + c * 5 + b) as f64 / 11.0 - 1.0)
                                            .collect()
                                    })
                                    .collect()
                            })
                            .collect();
                        let offsets = if count == 1 {
                            vec![Some(8)]
                        } else {
                            vec![Some(8), Some(17)]
                        };
                        for timing in [
                            MatrixTiming::Conformance,
                            MatrixTiming::SinglePrecision {
                                previous_available: false,
                            },
                            MatrixTiming::SinglePrecision {
                                previous_available: true,
                            },
                        ] {
                            let actual = interpolate_matrix_with_timing(
                                &points, &previous, slope, &offsets, new_grid, 24, timing,
                            )
                            .unwrap();
                            for (c, row) in previous.iter().enumerate() {
                                for (subband, old) in row.iter().copied().enumerate() {
                                    let b = usize::from(
                                        qmf_subband_to_parameter_band(new_grid, subband as u8)
                                            .unwrap(),
                                    );
                                    let scalar_points =
                                        points.iter().map(|p| p[c][b]).collect::<Vec<_>>();
                                    assert_sample_bits(
                                        actual.next_previous[c][subband],
                                        *scalar_points.last().unwrap(),
                                    );
                                    for (slot, actual_slot) in actual.matrix.iter().enumerate() {
                                        let expected = match timing {
                                            MatrixTiming::Conformance => conformance_scalar(
                                                old,
                                                &scalar_points,
                                                slot,
                                                24,
                                                slope,
                                                &offsets,
                                            ),
                                            MatrixTiming::SinglePrecision {
                                                previous_available,
                                            } => single_precision_coefficient(
                                                slot,
                                                previous_available.then_some(old),
                                                scalar_points[0],
                                                scalar_points.get(1).copied(),
                                                slope,
                                                &offsets,
                                            ),
                                        };
                                        assert_sample_bits(actual_slot[c][subband], expected);
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn coefficient_runs_do_not_confuse_signed_zeros_special_values_or_unequal_previous() {
        let values = [
            -0.0,
            0.0,
            f64::from_bits(1),
            -f64::from_bits(1),
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::from_bits(0x7ff8_0000_0000_0034),
            f64::from_bits(0x7ff8_0000_0000_0035),
            1.0,
            -1.0,
        ];
        let previous = [std::array::from_fn(|i| values[(i / 2) % values.len()])];
        for slope in [Slope::Smooth, Slope::Steep] {
            for count in [1, 2] {
                let points: Vec<Vec<Vec<f64>>> =
                    (0..count).map(|n| vec![vec![values[n]]]).collect();
                let offsets = if count == 1 {
                    vec![Some(8)]
                } else {
                    vec![Some(8), Some(17)]
                };
                for timing in [
                    MatrixTiming::Conformance,
                    MatrixTiming::SinglePrecision {
                        previous_available: false,
                    },
                    MatrixTiming::SinglePrecision {
                        previous_available: true,
                    },
                ] {
                    for slots in [1, 7, 24] {
                        if !matches!(timing, MatrixTiming::Conformance) && slots != 24 {
                            continue;
                        }
                        let actual = interpolate_matrix_with_timing(
                            &points,
                            &previous,
                            slope,
                            &offsets,
                            JocBandCount::One,
                            slots,
                            timing,
                        )
                        .unwrap();
                        for (subband, old) in previous[0].iter().copied().enumerate() {
                            assert_sample_bits(actual.next_previous[0][subband], values[count - 1]);
                            for (slot, actual_slot) in actual.matrix.iter().enumerate() {
                                let expected = match timing {
                                    MatrixTiming::Conformance => conformance_scalar(
                                        old,
                                        &values[..count],
                                        slot,
                                        slots,
                                        slope,
                                        &offsets,
                                    ),
                                    MatrixTiming::SinglePrecision { previous_available } => {
                                        single_precision_coefficient(
                                            slot,
                                            previous_available.then_some(old),
                                            values[0],
                                            values.get(1).copied().filter(|_| count == 2),
                                            slope,
                                            &offsets,
                                        )
                                    }
                                };
                                assert_sample_bits(actual_slot[0][subband], expected);
                            }
                        }
                    }
                }
            }
        }
    }
}
