// pattern: Functional Core

use crate::{
    BindingCodecProfile, DecodedJocBindingFacts, DecodedJocBindingProfile, ObjectScene,
    ProgrammeLayout, ProgrammeLayoutError, SampleRange, SceneBuildError, SceneBuilder,
    StreamingSceneSummary, admit_decoded_joc_binding,
};
use openjoc_joc::{
    DecodedJocFrame, JocDecodeError, JocDecoderState, JocFrame, ParsedJocProof,
    ReconstructionBasis, ReconstructionStageTiming, parse_joc_payload,
};
use openjoc_oamd::{
    OAMD_PAYLOAD_ID, OamdDecoderConfig, OamdError, OamdParseProfile, OamdPayload, ParsedOamdProof,
    ReferenceScreen, parse_oamd_payload_with_config, parse_oamd_payload_with_profile,
};
use std::fmt;

/// Low-level frame boundary required by the engineering specification.
#[derive(Clone, Copy, Debug)]
pub struct JocFrameInput<'a> {
    pub sample_rate: u32,
    pub downmix_pcm: &'a [Vec<f64>],
    pub base_lfe_pcm: Option<&'a [f64]>,
    pub joc_payload: &'a [u8],
    pub oamd_payload: &'a [u8],
    pub frame_index: u64,
}

/// Decoder-interface configuration not carried by the two payloads.
#[derive(Clone, Copy, Debug)]
pub struct PayloadDecoderConfig {
    pub reference_screen: Option<ReferenceScreen>,
    pub oamd: OamdDecoderConfig,
}

/// Retained syntax and reconstruction stages for one decoded payload frame.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedPayloadFrame {
    /// Sequential codec-frame identity, retained independently of metadata
    /// object identity.
    pub frame_index: u64,
    pub sample_rate: u32,
    /// Absolute half-open PCM interval for this committed frame.
    pub sample_range: SampleRange,
    pub joc: JocFrame,
    pub oamd: OamdPayload,
    pub decoded: DecodedJocFrame,
    pub programme_layout: ProgrammeLayout,
    /// Scoped common-profile token minted only when codec/OAMD/JOC facts and
    /// the required Base-LFE PCM plane all pass clean-room admission.
    #[doc(hidden)]
    pub decoded_joc_binding: Option<DecodedJocBindingProfile>,
}

fn flat7_qmf_frame(joc: &JocFrame, sample_rate: u32, samples: u64) -> bool {
    joc.header.downmix_index == 1
        && joc.header.channel_count == 7
        && sample_rate == 48_000
        && samples == 1536
}

// This is only a structural family; the coefficients and reset boundary are
// checked separately. Never infer a speaker permutation from a row count.
fn spliced_standard_bed(joc: &JocFrame, oamd: &OamdPayload, layout: &ProgrammeLayout) -> bool {
    use openjoc_oamd::{
        BedAssignment, ContentDescription, Gain, GlobalTrim, OamdElement, WarpMode,
    };
    let ContentDescription::Mixed {
        beds,
        intermediate_spatial_format: None,
        dynamic_objects: None,
        ..
    } = &oamd.prefix.content
    else {
        return false;
    };
    if !matches!(beds.as_slice(), [BedAssignment::StandardV111(_)])
        || joc.sequence_count != 0
        || joc.header.downmix_index != 3
        || layout.lfe_count != 1
        || layout.bed_count == 0
        || usize::from(joc.header.object_count) != layout.bed_count
    {
        return false;
    }
    let Some(entry) = layout
        .bindings
        .iter()
        .find(|e| e.anchor == crate::ProgrammeAnchor::Speaker(crate::SpeakerLabel::RcLfe))
    else {
        return false;
    };
    let Some((first, rest)) = oamd.elements.split_first() else {
        return false;
    };
    let OamdElement::Objects(objects) = &first.element else {
        return false;
    };
    // The bypass below does not implement a gain ramp or custom trims for LFE.
    matches!(objects.timing.blocks.as_slice(), [t] if t.start_sample == 0)
        && matches!(objects.objects.get(entry.oamd_index).map(Vec::as_slice),
            Some([u]) if u.active && u.basic.gain == Gain::Decibels(0))
        && rest.iter().all(|elem| matches!(&elem.element, OamdElement::Trim(t)
            if t.warp_mode == WarpMode::None && matches!(t.global_trim, GlobalTrim::Default | GlobalTrim::Disabled)))
}

fn zero_contribution_at_splice(frame: &DecodedJocFrame, first: bool) -> bool {
    // Every stage must be explicitly transmitted. Check the actual interpolated
    // matrices, not whether this frame happened to contain quiet/silent PCM.
    // A zero matrix does not prove that the synthesis bank has no residual.
    // Preserve both planes on any disagreement, including a single tiny sample.
    let silent = |basis: &ReconstructionBasis| {
        !basis.rows.is_empty() && basis.rows.iter().flatten().all(|v| *v == 0.0)
    };
    (first || frame.state_reset)
        && silent(&frame.reconstruction_basis)
        && silent(&frame.quadrature_basis)
        && !frame.stages.is_empty()
        && frame.stages.iter().all(|stage| {
            stage.as_ref().is_some_and(|stage| {
                !stage.interpolated.is_empty()
                    && stage
                        .interpolated
                        .iter()
                        .flatten()
                        .flatten()
                        .all(|value| *value == 0.0)
            })
        })
}

impl DecodedPayloadFrame {
    /// A new epoch with no non-LFE essence under §6.6.6; this does not
    /// identify or supply a general binding for nonzero fixed-bed rows.
    #[doc(hidden)]
    #[must_use]
    pub fn is_null_spliced_standard_bed(&self) -> bool {
        spliced_standard_bed(&self.joc, &self.oamd, &self.programme_layout)
            && zero_contribution_at_splice(&self.decoded, self.frame_index == 0)
    }

    /// Whether this access unit has the Flat7 single-precision filterbank timing.
    #[must_use]
    pub fn uses_flat7_qmf(&self) -> bool {
        flat7_qmf_frame(
            &self.joc,
            self.sample_rate,
            self.sample_range
                .end_sample
                .saturating_sub(self.sample_range.start_sample),
        )
    }

    /// Physical stereo uses the independently decoded compatibility mix for the
    /// established leading-LFE plus fifteen-dynamic-object presentation.
    /// Smaller admitted populations still participate in object reconstruction.
    #[must_use]
    pub fn uses_i0_compatibility_stereo(&self) -> bool {
        self.admitted_decoded_joc_binding()
            .is_some_and(|profile| profile.joc_object_count() == 15)
    }

    /// Returns the exact common-profile admission token retained at decode.
    #[must_use]
    #[doc(hidden)]
    pub const fn admitted_decoded_joc_binding(&self) -> Option<&DecodedJocBindingProfile> {
        self.decoded_joc_binding.as_ref()
    }
}

/// Failures in the raw payload-to-scene orchestration boundary.
#[derive(Debug)]
pub enum PayloadDecodeError {
    Joc(JocDecodeError),
    Oamd(OamdError),
    Scene(SceneBuildError),
    ProgrammeLayout(ProgrammeLayoutError),
    UnexpectedFrameIndex { expected: u64, actual: u64 },
    SampleRateChanged { expected: u32, actual: u32 },
    FrameIndexOverflow,
    SampleRangeOverflow,
    EmptyStream,
}

impl fmt::Display for PayloadDecodeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Joc(error) => write!(formatter, "failed to decode JOC frame: {error}"),
            Self::Oamd(error) => write!(formatter, "failed to decode OAMD frame: {error}"),
            Self::Scene(error) => write!(formatter, "failed to assemble object scene: {error}"),
            Self::ProgrammeLayout(error) => {
                write!(
                    formatter,
                    "failed to bind OAMD/JOC programme layout: {error}"
                )
            }
            Self::UnexpectedFrameIndex { expected, actual } => {
                write!(
                    formatter,
                    "expected frame {expected}, received frame {actual}"
                )
            }
            Self::SampleRateChanged { expected, actual } => write!(
                formatter,
                "sample rate changed from {expected} Hz to {actual} Hz without reset"
            ),
            Self::FrameIndexOverflow => formatter.write_str("payload frame index overflow"),
            Self::SampleRangeOverflow => formatter.write_str("payload sample range overflow"),
            Self::EmptyStream => formatter.write_str("cannot finish an empty payload stream"),
        }
    }
}

impl std::error::Error for PayloadDecodeError {}

impl From<JocDecodeError> for PayloadDecodeError {
    fn from(value: JocDecodeError) -> Self {
        Self::Joc(value)
    }
}

impl From<OamdError> for PayloadDecodeError {
    fn from(value: OamdError) -> Self {
        Self::Oamd(value)
    }
}

impl From<SceneBuildError> for PayloadDecodeError {
    fn from(value: SceneBuildError) -> Self {
        Self::Scene(value)
    }
}

impl From<ProgrammeLayoutError> for PayloadDecodeError {
    fn from(value: ProgrammeLayoutError) -> Self {
        Self::ProgrammeLayout(value)
    }
}

/// Stateful, atomic decoder for aligned downmix/JOC/OAMD frames.
#[derive(Clone, Debug)]
pub struct PayloadDecoder {
    config: PayloadDecoderConfig,
    oamd_profile: OamdParseProfile,
    joc: JocDecoderState,
    splice_tail: Option<ReconstructionBasis>,
    builder: Option<SceneBuilder>,
    streaming: bool,
    sample_rate: Option<u32>,
    next_frame_index: u64,
    next_sample: u64,
    binding_profile: Option<BindingCodecProfile>,
    binding_admitted: bool,
    reconstruction_timing_enabled: bool,
    last_reconstruction_timing: ReconstructionStageTiming,
}

impl PayloadDecoder {
    /// Creates an empty payload decoder with normative zero matrix/QMF state.
    #[must_use]
    pub fn new(config: PayloadDecoderConfig) -> Self {
        Self {
            config,
            oamd_profile: OamdParseProfile::EtsiStrict,
            joc: JocDecoderState::new(),
            splice_tail: None,
            builder: None,
            streaming: false,
            sample_rate: None,
            next_frame_index: 0,
            next_sample: 0,
            binding_profile: None,
            binding_admitted: true,
            reconstruction_timing_enabled: false,
            last_reconstruction_timing: ReconstructionStageTiming::default(),
        }
    }

    /// Creates a decoder with an explicit OAMD parser profile. The default
    /// [`Self::new`] constructor remains ETSI strict.
    #[must_use]
    pub fn with_oamd_profile(config: PayloadDecoderConfig, profile: OamdParseProfile) -> Self {
        Self {
            oamd_profile: profile,
            ..Self::new(config)
        }
    }

    /// Creates a decoder that validates and emits each frame without
    /// retaining programme-duration scene history.
    #[must_use]
    pub fn streaming(config: PayloadDecoderConfig) -> Self {
        Self {
            streaming: true,
            ..Self::new(config)
        }
    }

    /// Streaming constructor with an explicit OAMD validation profile.
    #[must_use]
    pub fn streaming_with_oamd_profile(
        config: PayloadDecoderConfig,
        profile: OamdParseProfile,
    ) -> Self {
        Self {
            streaming: true,
            ..Self::with_oamd_profile(config, profile)
        }
    }

    /// Enables opt-in JOC reconstruction stage timing for performance reports.
    /// The normal decode path leaves this disabled.
    pub fn enable_reconstruction_timing(&mut self) {
        self.reconstruction_timing_enabled = true;
        self.joc.enable_reconstruction_timing();
        self.last_reconstruction_timing = ReconstructionStageTiming::default();
    }

    /// Takes the most recent JOC reconstruction stage timing record.
    pub fn take_reconstruction_timing(&mut self) -> ReconstructionStageTiming {
        std::mem::take(&mut self.last_reconstruction_timing)
    }

    /// Parses and decodes one aligned payload frame, committing only on success.
    ///
    /// # Errors
    /// Returns [`PayloadDecodeError`] for syntax, reconstruction, alignment,
    /// configuration, or scene-invariant failures.
    pub fn decode_frame(
        &mut self,
        input: JocFrameInput<'_>,
    ) -> Result<DecodedPayloadFrame, PayloadDecodeError> {
        self.decode_frame_inner(input, binding_codec_profile(self.oamd_profile), None, None)
    }

    fn decode_frame_inner(
        &mut self,
        input: JocFrameInput<'_>,
        binding_profile: BindingCodecProfile,
        joc_proof: Option<ParsedJocProof>,
        oamd_proof: Option<ParsedOamdProof>,
    ) -> Result<DecodedPayloadFrame, PayloadDecodeError> {
        if input.frame_index != self.next_frame_index {
            return Err(PayloadDecodeError::UnexpectedFrameIndex {
                expected: self.next_frame_index,
                actual: input.frame_index,
            });
        }
        if let Some(expected) = self.sample_rate {
            if input.sample_rate != expected {
                return Err(PayloadDecodeError::SampleRateChanged {
                    expected,
                    actual: input.sample_rate,
                });
            }
        }
        let parse_start = self
            .reconstruction_timing_enabled
            .then(std::time::Instant::now);
        // Keep the original syntax-stage timing boundary. A reusable proof
        // measures exact-byte verification here, not a fictional second parse.
        let joc = match joc_proof.and_then(|proof| proof.into_matching_frame(input.joc_payload)) {
            Some(parsed) => parsed,
            None => parse_joc_payload(input.joc_payload).map_err(JocDecodeError::Parse)?,
        };
        let payload_parsing =
            parse_start.map_or(std::time::Duration::ZERO, |start| start.elapsed());
        let payload_id = match self.oamd_profile {
            OamdParseProfile::EtsiStrict => None,
            OamdParseProfile::ObservedVendorCompat => Some(OAMD_PAYLOAD_ID),
        };
        let oamd = match oamd_proof.and_then(|proof| {
            proof.into_matching_payload(
                input.oamd_payload,
                self.config.oamd,
                self.oamd_profile,
                payload_id,
            )
        }) {
            Some(parsed) => parsed,
            None => match self.oamd_profile {
                OamdParseProfile::EtsiStrict => {
                    parse_oamd_payload_with_config(input.oamd_payload, self.config.oamd)?
                }
                OamdParseProfile::ObservedVendorCompat => parse_oamd_payload_with_profile(
                    input.oamd_payload,
                    self.config.oamd,
                    OamdParseProfile::ObservedVendorCompat,
                    OAMD_PAYLOAD_ID,
                )?,
            },
        };
        let layout = ProgrammeLayout::from_prefix(&oamd.prefix)?;
        let null_bed_candidate = self.streaming
            && input.base_lfe_pcm.is_some()
            && spliced_standard_bed(&joc, &oamd, &layout);
        if !null_bed_candidate {
            layout.validate_reconstruction_basis(usize::from(joc.header.object_count))?;
        }

        let mut next_joc = self.joc.clone();
        let flat7 = flat7_qmf_frame(
            &joc,
            input.sample_rate,
            input.downmix_pcm.first().map_or(0, Vec::len) as u64,
        );
        next_joc.set_single_precision_matrix_timing(
            flat7
                || (self.oamd_profile == OamdParseProfile::ObservedVendorCompat
                    && matches!(joc.header.downmix_index, 1 | 3)),
        );
        let decoded = if flat7 {
            next_joc.decode_flat7_pcm_frame(&joc, input.downmix_pcm)?
        } else {
            next_joc.decode_pcm_frame(&joc, input.downmix_pcm)?
        };
        if null_bed_candidate && !zero_contribution_at_splice(&decoded, self.next_frame_index == 0)
        {
            layout.validate_reconstruction_basis(usize::from(joc.header.object_count))?;
        }
        let binding_facts = DecodedJocBindingFacts::from_programme_layout_with_profile(
            binding_profile,
            usize::from(joc.header.object_count),
            decoded.reconstruction_basis.rows.len(),
            &layout,
        );
        let decoded_joc_binding = input
            .base_lfe_pcm
            .and_then(|_| admit_decoded_joc_binding(&binding_facts).ok())
            .filter(|binding| {
                // Streaming playback starts a new binding history with the JOC
                // decoder epoch. Captured scenes certify the entire programme.
                (self.streaming && decoded.state_reset)
                    || (self.binding_admitted
                        && self
                            .binding_profile
                            .is_none_or(|expected| expected == binding.codec_profile()))
            });
        let mut reconstruction_timing = next_joc.take_reconstruction_timing();
        reconstruction_timing.payload_parsing += payload_parsing;
        self.last_reconstruction_timing = reconstruction_timing;
        let frame_samples = input.downmix_pcm.first().map_or(0, Vec::len);
        let sample_range_end = self
            .next_sample
            .checked_add(
                u64::try_from(frame_samples)
                    .map_err(|_| PayloadDecodeError::SampleRangeOverflow)?,
            )
            .ok_or(PayloadDecodeError::SampleRangeOverflow)?;
        let sample_range = SampleRange::new(self.next_sample, sample_range_end)
            .map_err(|_| PayloadDecodeError::SampleRangeOverflow)?;
        let next_frame_index = self
            .next_frame_index
            .checked_add(1)
            .ok_or(PayloadDecodeError::FrameIndexOverflow)?;
        if let Some(builder) = self.builder.as_mut() {
            builder.append_validated_payload_frame(
                &decoded.reconstruction_basis.rows,
                input.base_lfe_pcm,
                &oamd,
                self.config.reference_screen,
                &layout,
                usize::from(joc.header.object_count),
                binding_profile,
                null_bed_candidate,
                joc.sequence_count == 0,
            )?;
        } else {
            let mut builder = if self.streaming {
                SceneBuilder::new_streaming(input.sample_rate, &oamd.prefix)?
            } else {
                SceneBuilder::new(input.sample_rate, &oamd.prefix)?
            };
            builder.append_validated_payload_frame(
                &decoded.reconstruction_basis.rows,
                input.base_lfe_pcm,
                &oamd,
                self.config.reference_screen,
                &layout,
                usize::from(joc.header.object_count),
                binding_profile,
                null_bed_candidate,
                joc.sequence_count == 0,
            )?;
            self.builder = Some(builder);
        }

        // A zero count explicitly marks a splice. Close the old programme
        // interval with its own filter history before replacing decoder state.
        self.splice_tail = (decoded.state_reset && joc.sequence_count == 0)
            .then(|| self.joc.flush_reconstruction());
        self.joc = next_joc;
        self.sample_rate = Some(input.sample_rate);
        self.next_frame_index = next_frame_index;
        self.next_sample = sample_range_end;
        self.binding_profile = decoded_joc_binding
            .as_ref()
            .map(DecodedJocBindingProfile::codec_profile);
        self.binding_admitted = decoded_joc_binding.is_some();
        Ok(DecodedPayloadFrame {
            frame_index: input.frame_index,
            sample_rate: input.sample_rate,
            sample_range,
            joc,
            oamd,
            decoded,
            programme_layout: layout,
            decoded_joc_binding,
        })
    }

    /// Decodes one frame and lends the committed frame result to a sink.
    ///
    /// The sink is called only after the JOC state, scene state, sample rate,
    /// and frame counter have been committed. This keeps the codec's atomic
    /// retry guarantee while allowing callers to consume debug or PCM data
    /// immediately instead of retaining every frame result. A sink failure is
    /// returned to the caller; it cannot roll back an already committed codec
    /// frame, so callers should write into a transactional output directory.
    ///
    /// # Errors
    /// Returns [`PayloadDecodeError`] (converted into `E`) for decoder failure,
    /// or the sink's own error after a successful frame commit.
    pub fn decode_frame_with<S, E>(
        &mut self,
        input: JocFrameInput<'_>,
        mut sink: S,
    ) -> Result<(), E>
    where
        S: FnMut(&DecodedPayloadFrame) -> Result<(), E>,
        E: From<PayloadDecodeError>,
    {
        let frame = self.decode_frame(input).map_err(E::from)?;
        sink(&frame)
    }

    /// Decodes one frame under a caller-selected validation profile while
    /// preserving the decoder's prior profile for the next frame.
    ///
    /// This is used by a single-pass AUTO policy: the caller selects strict or
    /// compatibility after validating the current lossless carrier, without
    /// turning either profile into a spatial-rendering algorithm.
    pub fn decode_frame_with_profile<S, E>(
        &mut self,
        input: JocFrameInput<'_>,
        profile: OamdParseProfile,
        sink: S,
    ) -> Result<(), E>
    where
        S: FnMut(&DecodedPayloadFrame) -> Result<(), E>,
        E: From<PayloadDecodeError>,
    {
        self.decode_frame_with_profile_and_binding_profile(
            input,
            profile,
            binding_codec_profile(profile),
            sink,
        )
    }

    /// Decodes one frame under explicit syntax and independently admitted
    /// binding profiles, returning the committed frame to a bounded caller.
    pub fn decode_frame_with_profile_and_binding_profile_to_frame(
        &mut self,
        input: JocFrameInput<'_>,
        profile: OamdParseProfile,
        binding_profile: BindingCodecProfile,
    ) -> Result<DecodedPayloadFrame, PayloadDecodeError> {
        self.decode_frame_with_profile_and_binding_profile_and_oamd_proof_to_frame(
            input,
            profile,
            binding_profile,
            None,
        )
    }

    /// Decodes with an optional reusable OAMD syntax parse, without bypassing
    /// scene or binding admission. Only exact byte/config/profile/identifier
    /// matches reuse the proof; every mismatch follows the original parser.
    /// Frame-index, sample-rate and JOC checks retain their original priority.
    pub fn decode_frame_with_profile_and_binding_profile_and_oamd_proof_to_frame(
        &mut self,
        input: JocFrameInput<'_>,
        profile: OamdParseProfile,
        binding_profile: BindingCodecProfile,
        oamd_proof: Option<ParsedOamdProof>,
    ) -> Result<DecodedPayloadFrame, PayloadDecodeError> {
        self.decode_frame_with_parsed_payloads_to_frame(
            input,
            profile,
            binding_profile,
            None,
            oamd_proof,
        )
    }

    /// Decodes with optional immutable syntax proofs for the exact input bytes.
    /// Every mismatch uses the original parser, and all scene, reconstruction
    /// and binding admission remains mandatory. Frame and sample-rate checks
    /// run before either proof is inspected, followed by JOC then OAMD syntax.
    ///
    /// When timing is enabled, `payload_parsing` measures the original JOC
    /// syntax-stage boundary: actual parsing on a miss or byte verification on
    /// a hit. It does not include the caller's earlier proof construction.
    pub fn decode_frame_with_parsed_payloads_to_frame(
        &mut self,
        input: JocFrameInput<'_>,
        profile: OamdParseProfile,
        binding_profile: BindingCodecProfile,
        joc_proof: Option<ParsedJocProof>,
        oamd_proof: Option<ParsedOamdProof>,
    ) -> Result<DecodedPayloadFrame, PayloadDecodeError> {
        let previous = self.oamd_profile;
        self.oamd_profile = profile;
        let result =
            self.decode_frame_with_binding_profile(input, binding_profile, joc_proof, oamd_proof);
        self.oamd_profile = previous;
        result
    }

    /// Decodes one frame under explicit syntax and independently admitted
    /// binding profiles. Compatibility syntax never mints a binding profile
    /// implicitly; production callers must supply the separately verified
    /// scoped profile.
    pub fn decode_frame_with_profile_and_binding_profile<S, E>(
        &mut self,
        input: JocFrameInput<'_>,
        profile: OamdParseProfile,
        binding_profile: BindingCodecProfile,
        mut sink: S,
    ) -> Result<(), E>
    where
        S: FnMut(&DecodedPayloadFrame) -> Result<(), E>,
        E: From<PayloadDecodeError>,
    {
        self.decode_frame_with_profile_and_binding_profile_to_frame(input, profile, binding_profile)
            .map_err(E::from)
            .and_then(|frame| sink(&frame))
    }

    fn decode_frame_with_binding_profile(
        &mut self,
        input: JocFrameInput<'_>,
        binding_profile: BindingCodecProfile,
        joc_proof: Option<ParsedJocProof>,
        oamd_proof: Option<ParsedOamdProof>,
    ) -> Result<DecodedPayloadFrame, PayloadDecodeError> {
        self.decode_frame_inner(input, binding_profile, joc_proof, oamd_proof)
    }

    /// Takes the old reconstruction tail produced by the last successful
    /// frame if it signalled an in-band JOC splice. This is not an EOS tail for
    /// the output; it closes the previous epoch's already admitted intervals.
    pub fn take_splice_reconstruction_tail(&mut self) -> Option<ReconstructionBasis> {
        self.splice_tail.take()
    }

    /// Finalizes the accumulated renderer-independent object scene.
    ///
    /// # Errors
    /// Returns [`PayloadDecodeError::EmptyStream`] before any successful frame,
    /// or a scene error if final validation fails.
    pub fn finish(self) -> Result<ObjectScene, PayloadDecodeError> {
        self.builder
            .ok_or(PayloadDecodeError::EmptyStream)?
            .finish()
            .map_err(Into::into)
    }

    /// Finishes a retained diagnostic scene without altering its causal
    /// reconstruction rows, returning the actual terminal QMF tail separately.
    /// A caller aligning a capture must keep source epoch boundaries and the
    /// active filterbank timing; this tail closes only the final epoch.
    pub fn finish_with_reconstruction_tail(
        mut self,
    ) -> Result<(ObjectScene, ReconstructionBasis), PayloadDecodeError> {
        let tail = self.joc.flush_reconstruction();
        Ok((self.finish()?, tail))
    }

    /// Finalizes a streaming decoder without materializing a full scene.
    pub fn finish_streaming(self) -> Result<StreamingSceneSummary, PayloadDecodeError> {
        self.builder
            .ok_or(PayloadDecodeError::EmptyStream)?
            .finish_streaming()
            .map_err(Into::into)
    }

    /// Finishes the streaming scene and returns the reconstruction-owned QMF
    /// tail needed to close the Base/ReconstructionBasis logical interval.
    pub fn finish_streaming_with_reconstruction_tail(
        mut self,
    ) -> Result<(StreamingSceneSummary, ReconstructionBasis), PayloadDecodeError> {
        let tail = self.joc.flush_reconstruction();
        let summary = self.finish_streaming()?;
        Ok((summary, tail))
    }
}

fn binding_codec_profile(profile: OamdParseProfile) -> BindingCodecProfile {
    match profile {
        OamdParseProfile::EtsiStrict => BindingCodecProfile::EAc3JocObservedOrdinary,
        // Compatibility parsing is deliberately outside the one admitted
        // clean-room carrier profile. The structural scene remains usable,
        // but no decoded-object semantic binding is minted.
        OamdParseProfile::ObservedVendorCompat => BindingCodecProfile::Unsupported,
    }
}
