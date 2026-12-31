// pattern: Functional Core

use crate::flat7_reconstruction::Flat7Reconstruction;
use crate::{
    InterpolatedMatrix, JocBandCount, JocFrame, JocParseError, JocPayloadData, ReconstructionError,
    decode_full_coefficients, decode_sparse_coefficients, dequantize, joc_clip_gain,
    parse_joc_payload,
    reconstruction::{MATRIX_TIMESLOTS, MatrixTiming, interpolate_matrix_with_timing},
};
use num_complex::Complex64;
use openjoc_qmf::{QMF_ROUNDTRIP_LATENCY_SAMPLES, ReferenceQmf64F64};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    time::{Duration, Instant},
};

const QMF_SUBBANDS: usize = 64;

/// Opt-in timing for the reconstruction stages that make up one JOC decode.
///
/// This is diagnostic state only. It is disabled on the normal render path and
/// therefore does not add clock reads to ordinary decoding.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReconstructionStageTiming {
    pub payload_parsing: Duration,
    pub coefficient_decode: Duration,
    pub dequantization: Duration,
    pub qmf_analysis: Duration,
    pub interpolation: Duration,
    pub matrix_reconstruction: Duration,
    pub qmf_synthesis: Duration,
    pub output_assembly: Duration,
    pub buffer_initialization: Duration,
}

impl ReconstructionStageTiming {
    pub fn add_assign(&mut self, other: &Self) {
        self.payload_parsing += other.payload_parsing;
        self.coefficient_decode += other.coefficient_decode;
        self.dequantization += other.dequantization;
        self.qmf_analysis += other.qmf_analysis;
        self.interpolation += other.interpolation;
        self.matrix_reconstruction += other.matrix_reconstruction;
        self.qmf_synthesis += other.qmf_synthesis;
        self.output_assembly += other.output_assembly;
        self.buffer_initialization += other.buffer_initialization;
    }
}

/// Retained values at each normative matrix reconstruction stage.
#[derive(Clone, Debug, PartialEq)]
pub struct ReconstructionRowStages {
    /// `[data_point][channel][parameter_band]`.
    pub quantized: Vec<Vec<Vec<u16>>>,
    /// `[data_point][channel][parameter_band]`.
    pub dequantized: Vec<Vec<Vec<f64>>>,
    /// `[timeslot][channel][subband]`.
    pub interpolated: Vec<Vec<[f64; QMF_SUBBANDS]>>,
}

/// Output of one stateful JOC frame decode.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedJocFrame {
    /// QMF output indexed by reconstruction row, not authored object.
    pub reconstruction_qmf: Vec<Vec<[Complex64; QMF_SUBBANDS]>>,
    /// PCM rows emitted by the JOC reconstruction basis.
    pub reconstruction_basis: ReconstructionBasis,
    /// Alternative PCM rows for the experimental phase-matrix presentation.
    ///
    /// For downmix index 3, these are synthesized from the same reconstruction
    /// subbands multiplied by -j. Other indices leave the row set empty.
    pub quadrature_basis: ReconstructionBasis,
    pub stages: Vec<Option<ReconstructionRowStages>>,
    pub state_reset: bool,
}

/// PCM emitted by JOC reconstruction before any semantic authored-object
/// binding. A row has only a structural index; it intentionally carries no
/// authored object identity.
#[derive(Clone, Debug, Default, Deserialize, PartialEq, Serialize)]
pub struct ReconstructionBasis {
    pub rows: Vec<Vec<f64>>,
}

/// Stable identity for one decoder reconstruction-basis coordinate.
///
/// This index is local to the decoded basis. It is deliberately not an
/// authored-object ID, OAMD slot, or output-channel identity.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct ReconstructionBasisRowIndex(pub usize);

/// Borrowed PCM for one decoder reconstruction-basis coordinate.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReconstructionBasisRow<'a> {
    pub index: ReconstructionBasisRowIndex,
    pub pcm: &'a [f64],
}

impl ReconstructionBasis {
    /// Iterates rows in deterministic decoder-coordinate order.
    ///
    /// The returned indices carry no authored-object semantics.
    pub fn iter_rows(&self) -> impl ExactSizeIterator<Item = ReconstructionBasisRow<'_>> {
        self.rows
            .iter()
            .enumerate()
            .map(|(index, pcm)| ReconstructionBasisRow {
                index: ReconstructionBasisRowIndex(index),
                pcm,
            })
    }
}

/// Failures joining syntax, differential, interpolation, and object stages.
#[derive(Debug)]
pub enum JocDecodeError {
    Parse(JocParseError),
    Reconstruction(ReconstructionError),
    HeaderObjectCount { header: u8, actual: usize },
    InputChannelCount { expected: usize, actual: usize },
    InputTimeslotMismatch,
    InputSampleCountNotQmfAligned { samples: usize },
    MissingObjectField { object: usize, field: &'static str },
    PayloadModeMismatch { object: usize },
}

impl fmt::Display for JocDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Parse(error) => write!(formatter, "failed to parse JOC payload: {error}"),
            Self::Reconstruction(error) => {
                write!(formatter, "failed to reconstruct JOC frame: {error}")
            }
            Self::HeaderObjectCount { header, actual } => {
                write!(
                    formatter,
                    "JOC header declares {header} objects but contains {actual}"
                )
            }
            Self::InputChannelCount { expected, actual } => {
                write!(
                    formatter,
                    "JOC frame requires {expected} channels but received {actual}"
                )
            }
            Self::InputTimeslotMismatch => {
                formatter.write_str("JOC input channel timeslots differ")
            }
            Self::InputSampleCountNotQmfAligned { samples } => write!(
                formatter,
                "JOC input contains {samples} samples, not a multiple of 64"
            ),
            Self::MissingObjectField { object, field } => {
                write!(formatter, "present JOC object {object} is missing {field}")
            }
            Self::PayloadModeMismatch { object } => {
                write!(
                    formatter,
                    "JOC object {object} payload does not match sparse flag"
                )
            }
        }
    }
}

impl std::error::Error for JocDecodeError {}

impl From<JocParseError> for JocDecodeError {
    fn from(value: JocParseError) -> Self {
        Self::Parse(value)
    }
}

impl From<ReconstructionError> for JocDecodeError {
    fn from(value: ReconstructionError) -> Self {
        Self::Reconstruction(value)
    }
}

/// Cross-frame state required by clause 6.6.5 and sequence splice detection.
#[derive(Clone, Debug, Default)]
pub struct JocDecoderState {
    previous_sequence: Option<u16>,
    channel_count: Option<u8>,
    previous_matrices: Vec<Vec<[f64; QMF_SUBBANDS]>>,
    previous_matrix_available: Vec<bool>,
    previous_clip_gain_bits: Option<(u8, u8)>,
    single_precision_matrix_timing: bool,
    synthesis_states: Vec<ReferenceQmf64F64>,
    quadrature_synthesis_states: Vec<ReferenceQmf64F64>,
    analysis_states: Vec<ReferenceQmf64F64>,
    flat7_reconstruction: Option<Flat7Reconstruction>,
    reconstruction_tail_flushed: bool,
    reconstruction_timing_enabled: bool,
    last_reconstruction_timing: ReconstructionStageTiming,
}

impl JocDecoderState {
    /// Creates a decoder with the normative all-zero previous matrix.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates a decoder with single-precision matrix timing for 24-slot access units.
    ///
    /// Each row starts from its first current matrix until it has a stored
    /// matrix from a previous access unit. Other access unit lengths retain
    /// the default interpolation behavior.
    #[must_use]
    pub fn with_single_precision_matrix_timing() -> Self {
        Self {
            single_precision_matrix_timing: true,
            ..Self::default()
        }
    }

    /// Selects the blend arithmetic for subsequent access units without
    /// changing the previous matrix or reconstruction history.
    pub fn set_single_precision_matrix_timing(&mut self, enabled: bool) {
        self.single_precision_matrix_timing = enabled;
    }

    /// Clears sequence and matrix history for an external discontinuity.
    pub fn reset(&mut self) {
        *self = Self {
            single_precision_matrix_timing: self.single_precision_matrix_timing,
            ..Self::default()
        };
    }

    /// Flushes the complete causal QMF reconstruction tail after the final
    /// decoded frame. The returned rows contain exactly the declared latency
    /// samples and are owned by reconstruction output assembly.
    #[must_use]
    pub fn flush_reconstruction(&mut self) -> ReconstructionBasis {
        if self.reconstruction_tail_flushed {
            return ReconstructionBasis::default();
        }
        if let Some(flat7) = &mut self.flat7_reconstruction {
            self.reconstruction_tail_flushed = true;
            return flat7.flush(&self.previous_matrices);
        }
        let clip_gain = self
            .previous_clip_gain_bits
            .map_or(1.0, |(x, y)| joc_clip_gain(x, y));
        let blocks = QMF_ROUNDTRIP_LATENCY_SAMPLES.div_ceil(QMF_SUBBANDS);
        let mut rows = vec![Vec::with_capacity(blocks * QMF_SUBBANDS); self.synthesis_states.len()];
        let zero_pcm = [0.0; QMF_SUBBANDS];
        for _ in 0..blocks {
            let input_subbands =
                if self.analysis_states.len() == self.channel_count.map_or(0, usize::from) {
                    self.analysis_states
                        .iter_mut()
                        .map(|analysis| analysis.analyze(&zero_pcm))
                        .collect::<Vec<_>>()
                } else {
                    vec![[Complex64::ZERO; QMF_SUBBANDS]; self.channel_count.map_or(0, usize::from)]
                };
            for (object_index, (row, synthesis)) in
                rows.iter_mut().zip(&mut self.synthesis_states).enumerate()
            {
                let mut subbands = [Complex64::ZERO; QMF_SUBBANDS];
                if let Some(object) = self.previous_matrices.get(object_index) {
                    for (channel_index, input) in input_subbands.iter().enumerate() {
                        if let Some(coefficients) = object.get(channel_index) {
                            for (subband, value) in input.iter().enumerate() {
                                subbands[subband] += *value * coefficients[subband];
                            }
                        }
                    }
                }
                // Complete the previous frame under its committed gain,
                // not a new frame gain or a unity default. The synthesis
                // history already includes the gain on the preceding slots.
                if clip_gain != 1.0 {
                    for bin in &mut subbands {
                        *bin *= clip_gain;
                    }
                }
                row.extend_from_slice(&synthesis.synthesize(&subbands));
            }
        }
        for row in &mut rows {
            row.truncate(QMF_ROUNDTRIP_LATENCY_SAMPLES);
        }
        self.reconstruction_tail_flushed = true;
        ReconstructionBasis { rows }
    }

    /// Enables collection of one reconstruction-stage timing record per
    /// successful decode. Disabled by default so ordinary decoding has no
    /// profiling clock overhead.
    pub fn enable_reconstruction_timing(&mut self) {
        self.reconstruction_timing_enabled = true;
        self.last_reconstruction_timing = ReconstructionStageTiming::default();
    }

    /// Takes the most recent stage record, or an all-zero record when timing is
    /// disabled or no frame has completed.
    pub fn take_reconstruction_timing(&mut self) -> ReconstructionStageTiming {
        std::mem::take(&mut self.last_reconstruction_timing)
    }

    fn begin_reconstruction_timing(&mut self) {
        if self.reconstruction_timing_enabled {
            self.last_reconstruction_timing = ReconstructionStageTiming::default();
        }
    }

    fn record_timing(
        &mut self,
        stage: fn(&mut ReconstructionStageTiming) -> &mut Duration,
        start: Option<Instant>,
    ) {
        if let Some(start) = start {
            *stage(&mut self.last_reconstruction_timing) += start.elapsed();
        }
    }

    fn timing_start(&self) -> Option<Instant> {
        self.reconstruction_timing_enabled.then(Instant::now)
    }

    /// Parses and decodes one complete JOC payload against input channel QMF.
    ///
    /// # Errors
    ///
    /// Returns [`JocDecodeError`] for syntax or reconstruction failures.
    pub fn decode_payload(
        &mut self,
        payload: &[u8],
        inputs: &[Vec<[Complex64; QMF_SUBBANDS]>],
    ) -> Result<(JocFrame, DecodedJocFrame), JocDecodeError> {
        self.begin_reconstruction_timing();
        let parse_start = self.timing_start();
        let frame = parse_joc_payload(payload)?;
        self.record_timing(|timing| &mut timing.payload_parsing, parse_start);
        let decoded = self.decode_frame_inner(&frame, inputs, None)?;
        Ok((frame, decoded))
    }

    /// Analyzes channel-major PCM and decodes one retained JOC frame end to end.
    ///
    /// Each channel must contain the same number of samples, divisible by 64.
    /// Analysis history is committed only when reconstruction also succeeds.
    ///
    /// # Errors
    ///
    /// Returns [`JocDecodeError`] for inconsistent PCM or JOC dimensions.
    pub fn decode_pcm_frame(
        &mut self,
        frame: &JocFrame,
        downmix_pcm: &[Vec<f64>],
    ) -> Result<DecodedJocFrame, JocDecodeError> {
        self.decode_pcm_frame_inner(frame, downmix_pcm, false)
    }

    /// Uses the single-precision causal Flat7 reconstruction for a 24-slot
    /// seven-carrier PCM frame. Other reconstruction shapes retain the
    /// conformance filterbank.
    pub fn decode_flat7_pcm_frame(
        &mut self,
        frame: &JocFrame,
        downmix_pcm: &[Vec<f64>],
    ) -> Result<DecodedJocFrame, JocDecodeError> {
        self.decode_pcm_frame_inner(frame, downmix_pcm, true)
    }

    fn decode_pcm_frame_inner(
        &mut self,
        frame: &JocFrame,
        downmix_pcm: &[Vec<f64>],
        flat7_qmf: bool,
    ) -> Result<DecodedJocFrame, JocDecodeError> {
        self.begin_reconstruction_timing();
        let expected_channels = usize::from(frame.header.channel_count);
        if downmix_pcm.len() != expected_channels {
            return Err(JocDecodeError::InputChannelCount {
                expected: expected_channels,
                actual: downmix_pcm.len(),
            });
        }
        let samples = downmix_pcm.first().map_or(0, Vec::len);
        if downmix_pcm.iter().any(|channel| channel.len() != samples) {
            return Err(JocDecodeError::InputTimeslotMismatch);
        }
        if samples % QMF_SUBBANDS != 0 {
            return Err(JocDecodeError::InputSampleCountNotQmfAligned { samples });
        }

        if flat7_qmf
            && frame.header.downmix_index == 1
            && expected_channels == 7
            && samples == MATRIX_TIMESLOTS * QMF_SUBBANDS
        {
            let buffer_start = self.timing_start();
            let mut flat7 = if self.requires_state_reset(frame) {
                None
            } else {
                self.flat7_reconstruction.clone()
            }
            .unwrap_or_else(|| Flat7Reconstruction::new(expected_channels, frame.objects.len()));
            self.record_timing(|timing| &mut timing.buffer_initialization, buffer_start);
            let analysis_start = self.timing_start();
            let inputs = flat7.analyze(downmix_pcm);
            self.record_timing(|timing| &mut timing.qmf_analysis, analysis_start);
            let decoded = self.decode_frame_inner(frame, &inputs, Some(flat7))?;
            self.analysis_states.clear();
            return Ok(decoded);
        }

        let reset =
            self.requires_state_reset(frame) || self.analysis_states.len() != expected_channels;
        let buffer_start = self.timing_start();
        let mut analysis_states = if reset {
            vec![ReferenceQmf64F64::new(); expected_channels]
        } else {
            self.analysis_states.clone()
        };
        self.record_timing(|timing| &mut timing.buffer_initialization, buffer_start);
        let analysis_start = self.timing_start();
        let inputs = downmix_pcm
            .iter()
            .zip(&mut analysis_states)
            .map(|(channel, analysis)| {
                channel
                    .chunks_exact(QMF_SUBBANDS)
                    .map(|chunk| {
                        let mut block = [0.0; QMF_SUBBANDS];
                        block.copy_from_slice(chunk);
                        analysis.analyze(&block)
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        self.record_timing(|timing| &mut timing.qmf_analysis, analysis_start);
        let decoded = self.decode_frame_inner(frame, &inputs, None)?;
        self.analysis_states = analysis_states;
        Ok(decoded)
    }

    /// Decodes a retained JOC frame and commits state only after full success.
    ///
    /// # Errors
    ///
    /// Returns [`JocDecodeError`] for inconsistent model or QMF dimensions.
    #[allow(clippy::too_many_lines)]
    pub fn decode_frame(
        &mut self,
        frame: &JocFrame,
        inputs: &[Vec<[Complex64; QMF_SUBBANDS]>],
    ) -> Result<DecodedJocFrame, JocDecodeError> {
        self.begin_reconstruction_timing();
        self.decode_frame_inner(frame, inputs, None)
    }

    fn decode_frame_inner(
        &mut self,
        frame: &JocFrame,
        inputs: &[Vec<[Complex64; QMF_SUBBANDS]>],
        mut flat7: Option<Flat7Reconstruction>,
    ) -> Result<DecodedJocFrame, JocDecodeError> {
        if usize::from(frame.header.object_count) != frame.objects.len() {
            return Err(JocDecodeError::HeaderObjectCount {
                header: frame.header.object_count,
                actual: frame.objects.len(),
            });
        }
        let expected_channels = usize::from(frame.header.channel_count);
        if inputs.len() != expected_channels {
            return Err(JocDecodeError::InputChannelCount {
                expected: expected_channels,
                actual: inputs.len(),
            });
        }
        let timeslots = inputs.first().map_or(0, Vec::len);
        if inputs.iter().any(|channel| channel.len() != timeslots) {
            return Err(JocDecodeError::InputTimeslotMismatch);
        }

        let state_reset = self.requires_state_reset(frame)
            || (self.previous_sequence.is_some()
                && self.flat7_reconstruction.is_some() != flat7.is_some());
        let buffer_start = self.timing_start();
        let history_available = !state_reset
            && self.previous_matrices.len() == frame.objects.len()
            && self
                .previous_matrices
                .iter()
                .all(|object| object.len() == expected_channels);
        let (mut previous, mut previous_matrix_available) = if history_available {
            (
                self.previous_matrices.clone(),
                self.previous_matrix_available.clone(),
            )
        } else {
            (
                vec![vec![[0.0; QMF_SUBBANDS]; expected_channels]; frame.objects.len()],
                vec![false; frame.objects.len()],
            )
        };
        self.record_timing(|timing| &mut timing.buffer_initialization, buffer_start);

        let mut stages = Vec::with_capacity(frame.objects.len());
        for (object_index, object) in frame.objects.iter().enumerate() {
            if !object.present {
                stages.push(None);
                continue;
            }
            let mode = required(object.quant_mode, object_index, "quantization mode")?;
            let band_count_value = required(object.band_count, object_index, "band count")?;
            let band_count = JocBandCount::try_from(band_count_value)?;
            let slope = required(object.slope, object_index, "slope")?;
            let sparse = required(object.sparse, object_index, "sparse flag")?;
            let mut quantized = Vec::with_capacity(object.data_points.len());
            for data_point in &object.data_points {
                let coefficient_start = self.timing_start();
                let matrix = match (&data_point.payload, sparse) {
                    (
                        JocPayloadData::Sparse {
                            initial_channel,
                            channel_deltas,
                            vector_symbols,
                        },
                        true,
                    ) => decode_sparse_coefficients(
                        frame.header.channel_count,
                        mode,
                        *initial_channel,
                        &channel_deltas
                            .iter()
                            .map(|code| code.symbol)
                            .collect::<Vec<_>>(),
                        &vector_symbols
                            .iter()
                            .map(|code| code.symbol)
                            .collect::<Vec<_>>(),
                    )?,
                    (JocPayloadData::Full { matrix_symbols }, false) => decode_full_coefficients(
                        mode,
                        &matrix_symbols
                            .iter()
                            .map(|channel| channel.iter().map(|code| code.symbol).collect())
                            .collect::<Vec<Vec<_>>>(),
                    )?,
                    _ => {
                        return Err(JocDecodeError::PayloadModeMismatch {
                            object: object_index,
                        });
                    }
                };
                self.record_timing(|timing| &mut timing.coefficient_decode, coefficient_start);
                quantized.push(matrix);
            }
            let dequantization_start = self.timing_start();
            let dequantized = quantized
                .iter()
                .map(|point| {
                    point
                        .iter()
                        .map(|channel| {
                            channel
                                .iter()
                                .map(|value| dequantize(*value, mode))
                                .collect::<Result<Vec<_>, _>>()
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .collect::<Result<Vec<_>, _>>()?;
            self.record_timing(|timing| &mut timing.dequantization, dequantization_start);
            let offsets = object
                .data_points
                .iter()
                .map(|point| point.offset_timeslot)
                .collect::<Vec<_>>();
            let interpolation_start = self.timing_start();
            let timing = if self.single_precision_matrix_timing && timeslots == MATRIX_TIMESLOTS {
                MatrixTiming::SinglePrecision {
                    previous_available: previous_matrix_available[object_index],
                }
            } else {
                MatrixTiming::Conformance
            };
            let interpolation = interpolate_matrix_with_timing(
                &dequantized,
                &previous[object_index],
                slope,
                &offsets,
                band_count,
                timeslots,
                timing,
            )?;
            self.record_timing(|timing| &mut timing.interpolation, interpolation_start);
            let InterpolatedMatrix {
                matrix,
                next_previous: carry_forward_coefficients,
            } = interpolation;
            previous[object_index] = carry_forward_coefficients;
            previous_matrix_available[object_index] = true;
            stages.push(Some(ReconstructionRowStages {
                quantized,
                dequantized,
                interpolated: matrix,
            }));
        }
        // The public stages already own [slot][carrier][subband].  An absent
        // row references its carry coefficients unchanged for every slot.
        let matrices = stages.iter().zip(&previous).map(|(stage, carry)| {
            stage.as_ref().map_or(MatrixRow::Held(carry), |s| {
                MatrixRow::Interpolated(&s.interpolated)
            })
        });
        let mut quadrature_states = Vec::new();
        let (reconstruction_qmf, reconstruction_basis, synthesis_states, quadrature_basis) =
            if let Some(flat7) = &mut flat7 {
                let start = self.timing_start();
                let (qmf, basis) = flat7.reconstruct(
                    inputs,
                    matrices,
                    joc_clip_gain(frame.clip_gain_x_bits, frame.clip_gain_y_bits),
                );
                self.record_timing(|timing| &mut timing.matrix_reconstruction, start);
                (qmf, basis, Vec::new(), ReconstructionBasis::default())
            } else {
                let matrix_start = self.timing_start();
                if inputs.is_empty() {
                    return Err(ReconstructionError::InvalidChannelCount { count: 0 }.into());
                }
                let mut reconstruction_qmf = reconstruct_rows(inputs, matrices);
                scale_reconstruction_qmf(
                    &mut reconstruction_qmf,
                    joc_clip_gain(frame.clip_gain_x_bits, frame.clip_gain_y_bits),
                );
                self.record_timing(|timing| &mut timing.matrix_reconstruction, matrix_start);
                let buffer_start = self.timing_start();
                let mut synthesis_states =
                    if state_reset || self.synthesis_states.len() != frame.objects.len() {
                        vec![ReferenceQmf64F64::new(); frame.objects.len()]
                    } else {
                        // Fallible reconstruction has completed. Keep the
                        // existing history allocation and commit it below,
                        // just like the quadrature synthesis owner.
                        std::mem::take(&mut self.synthesis_states)
                    };
                self.record_timing(|timing| &mut timing.buffer_initialization, buffer_start);
                let mut reconstruction_rows = Vec::with_capacity(reconstruction_qmf.len());
                for (timeslots, synthesis) in reconstruction_qmf.iter().zip(&mut synthesis_states) {
                    let mut pcm = Vec::with_capacity(timeslots.len() * QMF_SUBBANDS);
                    let synthesis_start = self.timing_start();
                    for timeslot in timeslots {
                        pcm.extend_from_slice(&synthesis.synthesize(timeslot));
                    }
                    self.record_timing(|timing| &mut timing.qmf_synthesis, synthesis_start);
                    let output_start = self.timing_start();
                    reconstruction_rows.push(pcm);
                    self.record_timing(|timing| &mut timing.output_assembly, output_start);
                }
                // Keep the experimental plane on the same continuous QMF clock
                // as the direct plane. Profile changes discard its filter history.
                let quadrature_rows = if frame.header.downmix_index == 3 {
                    let buffer_start = self.timing_start();
                    quadrature_states = if state_reset
                        || self.quadrature_synthesis_states.len() != frame.objects.len()
                    {
                        vec![ReferenceQmf64F64::new(); frame.objects.len()]
                    } else {
                        std::mem::take(&mut self.quadrature_synthesis_states)
                    };
                    self.record_timing(|timing| &mut timing.buffer_initialization, buffer_start);
                    let mut rows = Vec::with_capacity(reconstruction_qmf.len());
                    for (timeslots, synthesis) in
                        reconstruction_qmf.iter().zip(&mut quadrature_states)
                    {
                        let mut pcm = Vec::with_capacity(timeslots.len() * QMF_SUBBANDS);
                        let synthesis_start = self.timing_start();
                        for timeslot in timeslots {
                            let rotated = crate::flat7_reconstruction::quadrature_bands(timeslot);
                            pcm.extend_from_slice(&synthesis.synthesize(&rotated));
                        }
                        self.record_timing(|timing| &mut timing.qmf_synthesis, synthesis_start);
                        rows.push(pcm);
                    }
                    ReconstructionBasis { rows }
                } else {
                    ReconstructionBasis::default()
                };
                (
                    reconstruction_qmf,
                    ReconstructionBasis {
                        rows: reconstruction_rows,
                    },
                    synthesis_states,
                    quadrature_rows,
                )
            };
        self.previous_sequence = Some(frame.sequence_count);
        self.channel_count = Some(frame.header.channel_count);
        self.previous_matrices = previous;
        self.previous_matrix_available = previous_matrix_available;
        self.previous_clip_gain_bits = Some((frame.clip_gain_x_bits, frame.clip_gain_y_bits));
        self.synthesis_states = synthesis_states;
        self.quadrature_synthesis_states = quadrature_states;
        self.flat7_reconstruction = flat7;
        self.reconstruction_tail_flushed = false;
        Ok(DecodedJocFrame {
            reconstruction_qmf,
            reconstruction_basis,
            quadrature_basis,
            stages,
            state_reset,
        })
    }

    fn requires_state_reset(&self, frame: &JocFrame) -> bool {
        let sequence_reset = self.previous_sequence.is_some_and(|previous| {
            let expected = if previous == 1023 { 1 } else { previous + 1 };
            frame.sequence_count == 0 || frame.sequence_count != expected
        });
        let configuration_reset = self.previous_sequence.is_some()
            && (self.channel_count != Some(frame.header.channel_count)
                || self.previous_matrices.len() != frame.objects.len());
        sequence_reset || configuration_reset
    }
}

fn scale_reconstruction_qmf(qmf: &mut [Vec<[Complex64; QMF_SUBBANDS]>], gain: f64) {
    if gain == 1.0 {
        return;
    }
    for row in qmf {
        for timeslot in row {
            for bin in timeslot {
                *bin *= gain;
            }
        }
    }
}

fn required<T: Copy>(
    value: Option<T>,
    object: usize,
    field: &'static str,
) -> Result<T, JocDecodeError> {
    value.ok_or(JocDecodeError::MissingObjectField { object, field })
}

/// Internal shape already proven by the decoder. A held row never needs an
/// expanded timeslot matrix, even if the previous AU's row was nonzero.
pub(crate) enum MatrixRow<'a> {
    Interpolated(&'a [Vec<[f64; QMF_SUBBANDS]>]),
    Held(&'a [[f64; QMF_SUBBANDS]]),
}

impl MatrixRow<'_> {
    pub(crate) fn at(&self, slot: usize) -> &[[f64; QMF_SUBBANDS]] {
        match self {
            Self::Interpolated(matrix) => &matrix[slot],
            Self::Held(row) => row,
        }
    }
}

fn reconstruct_rows<'a>(
    inputs: &[Vec<[Complex64; QMF_SUBBANDS]>],
    matrices: impl Iterator<Item = MatrixRow<'a>>,
) -> Vec<Vec<[Complex64; QMF_SUBBANDS]>> {
    matrices
        .map(|matrix| {
            (0..inputs[0].len())
                .map(|slot| {
                    let mut result = [Complex64::ZERO; QMF_SUBBANDS];
                    for (channel, weights) in inputs.iter().zip(matrix.at(slot)) {
                        for ((out, value), weight) in
                            result.iter_mut().zip(&channel[slot]).zip(weights)
                        {
                            *out += *value * *weight;
                        }
                    }
                    result
                })
                .collect()
        })
        .collect()
}

#[cfg(test)]
mod matrix_row_tests {
    use super::*;
    use crate::reconstruct_basis_qmf;

    #[test]
    fn borrowed_rows_match_the_public_transposed_matrix_oracle() {
        for channels in [5, 7] {
            for slots in [0, 1, 24] {
                let inputs = (0..channels)
                    .map(|channel| {
                        (0..slots)
                            .map(|slot| {
                                std::array::from_fn(|band| {
                                    let sample = (channel * 13 + slot * 7 + band) as f64 / 61.0;
                                    Complex64::new(sample - 0.5, -sample)
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>();
                let held = (0..channels)
                    .map(|channel| {
                        std::array::from_fn(|band| (channel * 3 + band) as f64 / 17.0 - 1.0)
                    })
                    .collect::<Vec<_>>();
                let present = (0..slots)
                    .map(|slot| {
                        (0..channels)
                            .map(|channel| {
                                std::array::from_fn(|band| {
                                    (slot + channel * 19 + band) as f64 / 31.0 - 1.0
                                })
                            })
                            .collect::<Vec<_>>()
                    })
                    .collect::<Vec<_>>();
                let held_transposed = held.iter().map(|weights| vec![*weights; slots]).collect();
                let present_transposed = (0..channels)
                    .map(|channel| present.iter().map(|slot| slot[channel]).collect())
                    .collect();
                let expected =
                    reconstruct_basis_qmf(&inputs, &[held_transposed, present_transposed])
                        .expect("valid transposed matrix");
                let actual = reconstruct_rows(
                    &inputs,
                    [MatrixRow::Held(&held), MatrixRow::Interpolated(&present)].into_iter(),
                );
                assert_eq!(actual.len(), expected.len());
                for (actual, expected) in actual.iter().zip(&expected) {
                    assert_eq!(actual.len(), expected.len());
                    for (actual, expected) in actual.iter().flatten().zip(expected.iter().flatten())
                    {
                        assert_eq!(actual.re.to_bits(), expected.re.to_bits());
                        assert_eq!(actual.im.to_bits(), expected.im.to_bits());
                    }
                }
            }
        }
    }
}
