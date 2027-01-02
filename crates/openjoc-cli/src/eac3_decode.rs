// pattern: Functional Core

use crate::performance::DecodeStageTiming;
use openjoc_adm::AdmSourceEpoch;
use openjoc_api::classify_binding_codec_profile_for_frame;
use openjoc_container::{InputMediaError, RawEac3AccessUnit, RawEac3AccessUnitReader};
use openjoc_eac3::{
    DecodedAccessUnitPcm, DecodedJocAccessUnitPcm, DialnormMode, Eac3Error, InternalBasePolicy,
    JocAccessUnitPcmDecoder, JocMetadataFrame, extract_joc_access_unit_for_profile,
    extract_joc_addbsi_access_unit, group_access_units, index_syncframes, parse_bsi,
    parse_joc_access_unit, validate_complexity_index, validate_joc_access_unit,
};
use openjoc_emdf::{JocValidationProfile, OAMD_PAYLOAD_ID};
use openjoc_joc::{
    AlignedReconstructionOutput, JocParseError, ReconstructionBasis, ReconstructionOutputTimeline,
    parse_joc_payload,
};
use openjoc_oamd::{
    OamdDecoderConfig, OamdError, OamdParseProfile, ParsedOamdProof,
    parse_oamd_payload_with_config, parse_oamd_payload_with_profile,
};
use openjoc_scene::{
    BindingCodecProfile, DecodedJocBindingFacts, DecodedPayloadFrame, JocFrameInput, ObjectScene,
    PayloadDecodeError, PayloadDecoder, PayloadDecoderConfig, StreamingSceneSummary,
    admit_decoded_joc_binding, metadata_updates_for_frame,
};
use openjoc_wave::WavePcm;
use sha2::{Digest, Sha256};
use std::{fmt, io::Read, time::Instant};

/// User-facing profile selection policy. The selected value passed downstream
/// is always one of the two existing validation profiles.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ValidationProfileRequest {
    Auto,
    EtsiStrict,
    ObservedVendorCompat,
}

impl ValidationProfileRequest {
    #[must_use]
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "AUTO",
            Self::EtsiStrict => "ETSI_STRICT",
            Self::ObservedVendorCompat => "OBSERVED_VENDOR_COMPAT",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct StreamTiming {
    pub(crate) access_units: u64,
    pub(crate) samples: u64,
    pub(crate) sample_rate: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AdmStreamPreflight {
    pub(crate) access_units: u64,
    pub(crate) duration_samples: u64,
    pub(crate) sample_rate: u32,
    pub(crate) base_lfe_present: bool,
    pub(crate) max_frame_samples: usize,
    pub(crate) max_au_bytes: usize,
    pub(crate) source_sha256: [u8; 32],
    pub(crate) source_epochs: Vec<AdmSourceEpoch>,
    pub(crate) peak_buffered_samples: usize,
}

#[cfg(test)]
pub(crate) fn stream_timing(stream: &[u8]) -> Result<StreamTiming, DecodeEac3Error> {
    let frames = index_syncframes(stream)?;
    let units = group_access_units(&frames)?;
    let first = units.first().ok_or(DecodeEac3Error::EmptyStream)?;
    let samples = units.iter().try_fold(0_u64, |total, unit| {
        total
            .checked_add(u64::from(unit.samples))
            .ok_or(DecodeEac3Error::SampleCountOverflow)
    })?;
    Ok(StreamTiming {
        access_units: u64::try_from(units.len())
            .map_err(|_| DecodeEac3Error::SampleCountOverflow)?,
        samples,
        sample_rate: first.sample_rate,
    })
}

/// Resolves a profile before the stateful decoder is created. AUTO evaluates
/// strict validation first and uses compatibility only when the existing
/// compatibility validator accepts every deviation.
pub(crate) fn resolve_profile_for_stream(
    stream: &[u8],
    config: PayloadDecoderConfig,
    request: ValidationProfileRequest,
) -> Result<JocValidationProfile, DecodeEac3Error> {
    match request {
        ValidationProfileRequest::EtsiStrict => Ok(JocValidationProfile::EtsiStrict),
        ValidationProfileRequest::ObservedVendorCompat => {
            Ok(JocValidationProfile::ObservedVendorCompat)
        }
        ValidationProfileRequest::Auto => {
            let frames = index_syncframes(stream)?;
            let units = group_access_units(&frames)?;
            if units.is_empty() {
                return Err(DecodeEac3Error::EmptyStream);
            }
            let mut selected = JocValidationProfile::EtsiStrict;
            for (access_unit, unit) in units.into_iter().enumerate() {
                let Some(parsed) = parse_joc_access_unit(stream, &frames, unit)? else {
                    match extract_joc_addbsi_access_unit(stream, &frames, unit)? {
                        Some(extension) => {
                            return Err(DecodeEac3Error::JocExtensionWithoutMetadata {
                                access_unit,
                                complexity_index: extension.complexity_index,
                            });
                        }
                        None => return Err(DecodeEac3Error::MissingMetadata { access_unit }),
                    }
                };
                let metadata =
                    match validate_joc_access_unit(&parsed, JocValidationProfile::EtsiStrict) {
                        Ok(metadata) => metadata,
                        Err(strict_error) => match validate_joc_access_unit(
                            &parsed,
                            JocValidationProfile::ObservedVendorCompat,
                        ) {
                            Ok(metadata) => {
                                selected = JocValidationProfile::ObservedVendorCompat;
                                metadata
                            }
                            Err(_) => return Err(strict_error.into()),
                        },
                    };
                let oamd_strict = parse_oamd_for_profile(
                    &metadata.oamd,
                    config.oamd,
                    JocValidationProfile::EtsiStrict,
                );
                if oamd_strict.is_err() {
                    parse_oamd_for_profile(
                        &metadata.oamd,
                        config.oamd,
                        JocValidationProfile::ObservedVendorCompat,
                    )?;
                    selected = JocValidationProfile::ObservedVendorCompat;
                }
            }
            Ok(selected)
        }
    }
}

/// Resolves a single payload profile for `decode-payload`.
pub(crate) fn resolve_profile_for_oamd(
    payload: &[u8],
    config: OamdDecoderConfig,
    request: ValidationProfileRequest,
) -> Result<OamdParseProfile, OamdError> {
    match request {
        ValidationProfileRequest::EtsiStrict => Ok(OamdParseProfile::EtsiStrict),
        ValidationProfileRequest::ObservedVendorCompat => {
            Ok(OamdParseProfile::ObservedVendorCompat)
        }
        ValidationProfileRequest::Auto => {
            match parse_oamd_for_profile(payload, config, JocValidationProfile::EtsiStrict) {
                Ok(_) => Ok(OamdParseProfile::EtsiStrict),
                Err(strict_error) => parse_oamd_for_profile(
                    payload,
                    config,
                    JocValidationProfile::ObservedVendorCompat,
                )
                .map(|_| OamdParseProfile::ObservedVendorCompat)
                .map_err(|_| strict_error),
            }
        }
    }
}

#[derive(Debug)]
pub enum DecodeEac3Error {
    Input(InputMediaError),
    Eac3(Eac3Error),
    Oamd(OamdError),
    Payload(PayloadDecodeError),
    JocPayload(JocParseError),
    EmptyStream,
    SampleCountOverflow,
    InvalidPcmLength {
        expected: usize,
    },
    SampleRateMismatch {
        pcm: u32,
        stream: u32,
    },
    MissingMetadata {
        access_unit: usize,
    },
    JocExtensionWithoutMetadata {
        access_unit: usize,
        complexity_index: u8,
    },
    Sink(String),
    FrameIndexOverflow,
}

impl fmt::Display for DecodeEac3Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Input(error) => {
                write!(formatter, "failed to read E-AC-3 input/container: {error}")
            }
            Self::Eac3(error) => write!(formatter, "failed to decode E-AC-3 frontend: {error}"),
            Self::Oamd(error) => write!(formatter, "failed to validate OAMD profile: {error}"),
            Self::Payload(error) => {
                write!(formatter, "failed to reconstruct JOC basis frame: {error}")
            }
            Self::JocPayload(error) => write!(formatter, "failed to parse JOC payload: {error}"),
            Self::EmptyStream => formatter.write_str("empty E-AC-3 stream"),
            Self::SampleCountOverflow => formatter.write_str("E-AC-3 sample count overflow"),
            Self::InvalidPcmLength { expected } => write!(
                formatter,
                "decoded downmix does not contain exactly {expected} aligned samples per channel"
            ),
            Self::SampleRateMismatch { pcm, stream } => write!(
                formatter,
                "decoded downmix rate {pcm} Hz does not match access-unit rate {stream} Hz"
            ),
            Self::MissingMetadata { access_unit } => {
                write!(
                    formatter,
                    "JOC metadata is absent from access unit {access_unit}"
                )
            }
            Self::JocExtensionWithoutMetadata {
                access_unit,
                complexity_index,
            } => write!(
                formatter,
                "JOC extension complexity index {complexity_index} is signaled in access unit {access_unit}, but its required OAMD/JOC EMDF metadata is absent"
            ),
            Self::Sink(message) => {
                write!(
                    formatter,
                    "failed to write streaming decode artifact: {message}"
                )
            }
            Self::FrameIndexOverflow => formatter.write_str("E-AC-3 frame index overflow"),
        }
    }
}

impl std::error::Error for DecodeEac3Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Input(error) => Some(error),
            Self::Eac3(error) => Some(error),
            Self::Oamd(error) => Some(error),
            Self::Payload(error) => Some(error),
            Self::JocPayload(error) => Some(error),
            _ => None,
        }
    }
}

impl From<InputMediaError> for DecodeEac3Error {
    fn from(value: InputMediaError) -> Self {
        Self::Input(value)
    }
}

impl From<Eac3Error> for DecodeEac3Error {
    fn from(value: Eac3Error) -> Self {
        Self::Eac3(value)
    }
}

impl From<OamdError> for DecodeEac3Error {
    fn from(value: OamdError) -> Self {
        Self::Oamd(value)
    }
}

impl From<PayloadDecodeError> for DecodeEac3Error {
    fn from(value: PayloadDecodeError) -> Self {
        Self::Payload(value)
    }
}

impl From<JocParseError> for DecodeEac3Error {
    fn from(value: JocParseError) -> Self {
        Self::JocPayload(value)
    }
}

/// Restores programme-relative diagnostics when a parser sees one local AU.
/// Only frame indices are local; the raw reader already reports global byte offsets.
pub(crate) fn rebase_frame_error(mut error: DecodeEac3Error, offset: usize) -> DecodeEac3Error {
    if let DecodeEac3Error::Eac3(error)
    | DecodeEac3Error::Input(InputMediaError::InvalidDemuxedEac3(error)) = &mut error
    {
        match error {
            Eac3Error::MissingIndependentSubstreamZero { frame }
            | Eac3Error::DependentAfterConvertedSubstream { frame }
            | Eac3Error::SubstreamTimingMismatch { frame }
            | Eac3Error::MissingJocAddbsi { frame }
            | Eac3Error::MissingJocCarrier {
                required_frame: frame,
            } => {
                *frame = frame.saturating_add(offset);
            }
            Eac3Error::InvalidJocCarrierPlacement {
                carrier_frame,
                required_frame,
            } => {
                *carrier_frame = carrier_frame.saturating_add(offset);
                *required_frame = required_frame.saturating_add(offset);
            }
            _ => {}
        }
    }
    error
}

fn required_metadata(
    stream: &[u8],
    frames: &[openjoc_eac3::SyncframeIndexEntry],
    unit: openjoc_eac3::AccessUnitIndex,
    access_unit: usize,
    validation_profile: JocValidationProfile,
) -> Result<JocMetadataFrame, DecodeEac3Error> {
    if let Some(metadata) =
        extract_joc_access_unit_for_profile(stream, frames, unit, validation_profile)?
    {
        return Ok(metadata);
    }
    match extract_joc_addbsi_access_unit(stream, frames, unit)? {
        Some(extension) => Err(DecodeEac3Error::JocExtensionWithoutMetadata {
            access_unit,
            complexity_index: extension.complexity_index,
        }),
        None => Err(DecodeEac3Error::MissingMetadata { access_unit }),
    }
}

fn select_metadata_for_request(
    stream: &[u8],
    frames: &[openjoc_eac3::SyncframeIndexEntry],
    unit: openjoc_eac3::AccessUnitIndex,
    access_unit: usize,
    request: ValidationProfileRequest,
) -> Result<(JocMetadataFrame, JocValidationProfile), DecodeEac3Error> {
    match request {
        ValidationProfileRequest::EtsiStrict => Ok((
            required_metadata(
                stream,
                frames,
                unit,
                access_unit,
                JocValidationProfile::EtsiStrict,
            )?,
            JocValidationProfile::EtsiStrict,
        )),
        ValidationProfileRequest::ObservedVendorCompat => Ok((
            required_metadata(
                stream,
                frames,
                unit,
                access_unit,
                JocValidationProfile::ObservedVendorCompat,
            )?,
            JocValidationProfile::ObservedVendorCompat,
        )),
        ValidationProfileRequest::Auto => {
            let Some(parsed) = parse_joc_access_unit(stream, frames, unit)? else {
                match extract_joc_addbsi_access_unit(stream, frames, unit)? {
                    Some(extension) => {
                        return Err(DecodeEac3Error::JocExtensionWithoutMetadata {
                            access_unit,
                            complexity_index: extension.complexity_index,
                        });
                    }
                    None => return Err(DecodeEac3Error::MissingMetadata { access_unit }),
                }
            };
            match validate_joc_access_unit(&parsed, JocValidationProfile::EtsiStrict) {
                Ok(metadata) => Ok((metadata, JocValidationProfile::EtsiStrict)),
                Err(strict_error) => {
                    match validate_joc_access_unit(
                        &parsed,
                        JocValidationProfile::ObservedVendorCompat,
                    ) {
                        Ok(metadata) => Ok((metadata, JocValidationProfile::ObservedVendorCompat)),
                        Err(_) => Err(strict_error.into()),
                    }
                }
            }
        }
    }
}

fn parse_oamd_for_profile(
    payload: &[u8],
    config: OamdDecoderConfig,
    validation_profile: JocValidationProfile,
) -> Result<openjoc_oamd::OamdPayload, OamdError> {
    match validation_profile {
        JocValidationProfile::EtsiStrict => parse_oamd_payload_with_config(payload, config),
        JocValidationProfile::ObservedVendorCompat => parse_oamd_payload_with_profile(
            payload,
            config,
            OamdParseProfile::ObservedVendorCompat,
            OAMD_PAYLOAD_ID,
        ),
    }
}

/// Aligns five non-LFE JOC input channels with a separately supplied base LFE.
/// The LFE is never sent to the JOC QMF matrix; it is bound to an OAMD
/// speaker-anchored entry at the scene boundary.
pub fn decode_aligned_eac3_with_sink_and_lfe<S>(
    stream: &[u8],
    downmix: &WavePcm,
    base_lfe: Option<&WavePcm>,
    config: PayloadDecoderConfig,
    validation_profile: JocValidationProfile,
    mut sink: S,
) -> Result<(ObjectScene, ReconstructionBasis), DecodeEac3Error>
where
    S: FnMut(usize, &JocMetadataFrame, &DecodedPayloadFrame) -> Result<(), DecodeEac3Error>,
{
    let frame_index = index_syncframes(stream)?;
    let units = group_access_units(&frame_index)?;
    if units.is_empty() {
        return Err(DecodeEac3Error::EmptyStream);
    }
    let expected_samples = units.iter().try_fold(0_usize, |total, unit| {
        total
            .checked_add(usize::from(unit.samples))
            .ok_or(DecodeEac3Error::SampleCountOverflow)
    })?;
    if downmix.channels.is_empty()
        || downmix
            .channels
            .iter()
            .any(|channel| channel.len() != expected_samples)
    {
        return Err(DecodeEac3Error::InvalidPcmLength {
            expected: expected_samples,
        });
    }
    if let Some(lfe) = base_lfe {
        if lfe.channels.len() != 1
            || lfe.sample_rate != downmix.sample_rate
            || lfe.channels[0].len() != expected_samples
        {
            return Err(DecodeEac3Error::Payload(PayloadDecodeError::from(
                openjoc_scene::ProgrammeLayoutError::BaseLfeLengthMismatch {
                    expected: expected_samples,
                    actual: lfe.channels.first().map_or(0, Vec::len),
                },
            )));
        }
    }

    let oamd_profile = match validation_profile {
        JocValidationProfile::EtsiStrict => OamdParseProfile::EtsiStrict,
        JocValidationProfile::ObservedVendorCompat => OamdParseProfile::ObservedVendorCompat,
    };
    let mut decoder = PayloadDecoder::with_oamd_profile(config, oamd_profile);
    let mut sample_offset = 0_usize;
    for (unit_index, unit) in units.into_iter().enumerate() {
        if unit.sample_rate != downmix.sample_rate {
            return Err(DecodeEac3Error::SampleRateMismatch {
                pcm: downmix.sample_rate,
                stream: unit.sample_rate,
            });
        }
        let metadata =
            required_metadata(stream, &frame_index, unit, unit_index, validation_profile)?;
        let parsed_oamd = parse_oamd_for_profile(&metadata.oamd, config.oamd, validation_profile)?;
        validate_complexity_index(metadata.complexity_index, parsed_oamd.prefix.object_count)?;
        let binding_profile = classify_binding_codec_profile_for_frame(
            &metadata,
            &parsed_oamd,
            validation_profile,
            oamd_profile,
        );
        let end = sample_offset
            .checked_add(usize::from(unit.samples))
            .ok_or(DecodeEac3Error::SampleCountOverflow)?;
        let frame_pcm = downmix
            .channels
            .iter()
            .map(|channel| channel[sample_offset..end].to_vec())
            .collect::<Vec<_>>();
        let frame_lfe = base_lfe.map(|lfe| &lfe.channels[0][sample_offset..end]);
        let frame_number =
            u64::try_from(unit_index).map_err(|_| DecodeEac3Error::FrameIndexOverflow)?;
        decoder.decode_frame_with_profile_and_binding_profile(
            JocFrameInput {
                sample_rate: unit.sample_rate,
                downmix_pcm: &frame_pcm,
                base_lfe_pcm: frame_lfe,
                joc_payload: &metadata.joc,
                oamd_payload: &metadata.oamd,
                frame_index: frame_number,
            },
            oamd_profile,
            binding_profile,
            |frame| sink(unit_index, &metadata, frame),
        )?;
        sample_offset = end;
    }
    Ok(decoder.finish_with_reconstruction_tail()?)
}

/// Explicit-policy variant of the internal base decoder. The policy is
/// carried through the E-AC-3 decoder boundary and is never inferred from
/// input bytes or validation profile.
pub fn decode_internal_eac3_with_base_sink_and_policy<S, B>(
    stream: &[u8],
    config: PayloadDecoderConfig,
    validation_profile: JocValidationProfile,
    dither_values: &[f64],
    base_policy: InternalBasePolicy,
    sink: S,
    base_sink: B,
) -> Result<(ObjectScene, ReconstructionBasis), DecodeEac3Error>
where
    S: FnMut(usize, &JocMetadataFrame, &DecodedPayloadFrame) -> Result<(), DecodeEac3Error>,
    B: FnMut(usize, &DecodedAccessUnitPcm) -> Result<(), DecodeEac3Error>,
{
    decode_internal_eac3_core(
        stream,
        config,
        validation_profile,
        dither_values,
        base_policy,
        DialnormMode::Default,
        false,
        sink,
        base_sink,
        |_, _, _, _, _| Ok(()),
        PayloadDecoder::finish_with_reconstruction_tail,
        None,
    )
}

/// Streaming internal-base decode with a combined render sink and an
/// explicit decoder dialnorm policy. The rendering order and dialnorm math
/// remain owned by the existing decoder/renderer stages.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_internal_eac3_streaming_with_render_sink_and_policy_and_dialnorm<S, B>(
    stream: impl Read,
    config: PayloadDecoderConfig,
    validation_profile: JocValidationProfile,
    dither_values: &[f64],
    base_policy: InternalBasePolicy,
    dialnorm_mode: DialnormMode,
    sink: S,
    base_sink: B,
    timing: Option<&mut DecodeStageTiming>,
) -> Result<(StreamingSceneSummary, ReconstructionBasis), DecodeEac3Error>
where
    S: FnMut(
        usize,
        &JocMetadataFrame,
        &DecodedPayloadFrame,
        &DecodedJocAccessUnitPcm,
        Option<&ReconstructionBasis>,
    ) -> Result<(), DecodeEac3Error>,
    B: FnMut(usize, &DecodedAccessUnitPcm) -> Result<(), DecodeEac3Error>,
{
    decode_internal_eac3_core(
        stream,
        config,
        validation_profile,
        dither_values,
        base_policy,
        dialnorm_mode,
        true,
        |_frame_index, _metadata, _frame| Ok(()),
        base_sink,
        sink,
        PayloadDecoder::finish_streaming_with_reconstruction_tail,
        timing,
    )
}

fn access_unit_topology(
    access_unit: &RawEac3AccessUnit,
) -> Result<Vec<(u8, bool, Option<u16>)>, DecodeEac3Error> {
    access_unit
        .frames
        .iter()
        .map(|frame| {
            let end = frame
                .offset
                .checked_add(frame.header.frame_size)
                .ok_or(DecodeEac3Error::SampleCountOverflow)?;
            let bytes = access_unit.bytes.get(frame.offset..end).ok_or(
                DecodeEac3Error::InvalidPcmLength {
                    expected: frame.header.frame_size,
                },
            )?;
            let bsi = parse_bsi(bytes)?;
            Ok((bsi.audio_coding_mode, bsi.lfe_on, bsi.channel_map))
        })
        .collect()
}

/// One native compressed access unit, prepared identically for diagnostic
/// streaming and source-time ADM export.
struct PreparedAccessUnit {
    unit_index: usize,
    metadata: JocMetadataFrame,
    pcm: DecodedJocAccessUnitPcm,
    oamd_profile: OamdParseProfile,
    binding_profile: BindingCodecProfile,
    joc_sequence: u16,
    topology: Vec<(u8, bool, Option<u16>)>,
    byte_count: usize,
}

#[allow(clippy::too_many_arguments)]
fn visit_prepared_access_units<R: Read>(
    reader: R,
    max_frame_bytes: usize,
    config: PayloadDecoderConfig,
    validation_profile: ValidationProfileRequest,
    dither_values: &[f64],
    base_policy: InternalBasePolicy,
    mut observe: impl FnMut(&RawEac3AccessUnit) -> Result<(), DecodeEac3Error>,
    mut visit: impl FnMut(PreparedAccessUnit) -> Result<(), DecodeEac3Error>,
) -> Result<[u8; 32], DecodeEac3Error> {
    let mut audio_decoder = JocAccessUnitPcmDecoder::new();
    audio_decoder.enable_legacy_flat7_dither();
    let mut access_units = RawEac3AccessUnitReader::new(reader, max_frame_bytes);
    let mut unit_index = 0_usize;
    let mut source_digest = Sha256::new();
    while let Some(access_unit) = access_units.next_access_unit()? {
        source_digest.update(&access_unit.bytes);
        observe(&access_unit)?;
        let pcm_planes = audio_decoder.decode_pcm_planes_with_policy(
            &access_unit.bytes,
            &access_unit.frames,
            access_unit.unit,
            dither_values,
            base_policy,
        )?;
        let pcm = &pcm_planes.joc_input_pcm;
        pcm.validate_joc_topology()?;
        if pcm.sample_rate != access_unit.unit.sample_rate
            || pcm.samples != access_unit.unit.samples
            || pcm.channels.is_empty()
            || pcm
                .channels
                .iter()
                .any(|channel| channel.len() != usize::from(access_unit.unit.samples))
        {
            return Err(DecodeEac3Error::InvalidPcmLength {
                expected: usize::from(access_unit.unit.samples),
            });
        }
        let (mut metadata, joc_profile) = select_metadata_for_request(
            &access_unit.bytes,
            &access_unit.frames,
            access_unit.unit,
            unit_index,
            validation_profile,
        )?;
        let oamd_profile =
            resolve_profile_for_oamd(&metadata.oamd, config.oamd, validation_profile)?;
        let selected_profile = if joc_profile == JocValidationProfile::ObservedVendorCompat
            || oamd_profile == OamdParseProfile::ObservedVendorCompat
        {
            JocValidationProfile::ObservedVendorCompat
        } else {
            JocValidationProfile::EtsiStrict
        };
        metadata.validation_profile = selected_profile;
        let parsed_joc = parse_joc_payload(&metadata.joc)?;
        pcm.validate_joc_downmix_topology(parsed_joc.header.downmix_index)?;
        let parsed_oamd = parse_oamd_for_profile(&metadata.oamd, config.oamd, selected_profile)?;
        validate_complexity_index(metadata.complexity_index, parsed_oamd.prefix.object_count)?;
        let frame_binding_profile = classify_binding_codec_profile_for_frame(
            &metadata,
            &parsed_oamd,
            joc_profile,
            oamd_profile,
        );
        visit(PreparedAccessUnit {
            unit_index,
            metadata,
            pcm: pcm_planes,
            oamd_profile,
            binding_profile: frame_binding_profile,
            joc_sequence: parsed_joc.sequence_count,
            topology: access_unit_topology(&access_unit)?,
            byte_count: access_unit.bytes.len(),
        })?;
        unit_index = unit_index
            .checked_add(1)
            .ok_or(DecodeEac3Error::FrameIndexOverflow)?;
    }
    if unit_index == 0 {
        return Err(DecodeEac3Error::EmptyStream);
    }
    Ok(source_digest.finalize().into())
}

/// Direct sequential diagnostic decode. The existing capture keeps causal
/// reconstruction rows; ADM export below uses the same prepared input and
/// native decoder on its explicitly source-aligned timeline.
#[allow(clippy::too_many_arguments)]
pub(crate) fn decode_internal_eac3_reader_with_base_sink_and_policy_request<R, S, B>(
    reader: R,
    max_frame_bytes: usize,
    config: PayloadDecoderConfig,
    validation_profile: ValidationProfileRequest,
    dither_values: &[f64],
    base_policy: InternalBasePolicy,
    mut sink: S,
    mut base_sink: B,
) -> Result<StreamingSceneSummary, DecodeEac3Error>
where
    R: Read,
    S: FnMut(usize, &JocMetadataFrame, &DecodedPayloadFrame) -> Result<(), DecodeEac3Error>,
    B: FnMut(usize, &DecodedAccessUnitPcm) -> Result<(), DecodeEac3Error>,
{
    let mut decoder =
        PayloadDecoder::streaming_with_oamd_profile(config, OamdParseProfile::EtsiStrict);
    visit_prepared_access_units(
        reader,
        max_frame_bytes,
        config,
        validation_profile,
        dither_values,
        base_policy,
        |_| Ok(()),
        |unit| {
            let pcm = &unit.pcm.joc_input_pcm;
            let frame_number =
                u64::try_from(unit.unit_index).map_err(|_| DecodeEac3Error::FrameIndexOverflow)?;
            decoder.decode_frame_with_profile_and_binding_profile(
                JocFrameInput {
                    sample_rate: unit.metadata.sample_rate,
                    downmix_pcm: &pcm.channels,
                    base_lfe_pcm: unit.pcm.compatibility_pcm.lfe.as_deref(),
                    joc_payload: &unit.metadata.joc,
                    oamd_payload: &unit.metadata.oamd,
                    frame_index: frame_number,
                },
                unit.oamd_profile,
                unit.binding_profile,
                |frame| {
                    sink(unit.unit_index, &unit.metadata, frame)?;
                    base_sink(unit.unit_index, pcm)
                },
            )
        },
    )?;
    Ok(decoder.finish_streaming()?)
}

// The writer's existing 64 MiB XML cap cannot hold more than this many
// position blocks (each serialized block is over 256 bytes). Bound retained
// metadata before allocation; non-admitted/zero epochs retain no trajectory.
const MAX_ADM_POSITION_UPDATES: usize = 64 * 1024 * 1024 / 256;
const MAX_ADM_SOURCE_EPOCHS: usize = MAX_ADM_POSITION_UPDATES;

struct AdmEpochDecoder {
    decoder: PayloadDecoder,
    timeline: ReconstructionOutputTimeline,
    topology: Vec<(u8, bool, Option<u16>)>,
    source: AdmSourceEpoch,
}

fn adm_error(reason: impl Into<String>) -> DecodeEac3Error {
    DecodeEac3Error::Sink(reason.into())
}

fn exact_lfe_equal(a: Option<&[f64]>, b: Option<&[f64]>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits())
        }
        _ => false,
    }
}

fn check_null_rows(epoch: &AdmSourceEpoch, rows: &[Vec<f64>]) -> Result<(), DecodeEac3Error> {
    if epoch.proven_null_reconstruction
        && (rows.len() != epoch.reconstruction_signal_count
            || rows.iter().flatten().any(|sample| *sample != 0.0))
    {
        return Err(adm_error(
            "proven-null source epoch contains nonzero or inconsistent reconstruction PCM",
        ));
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn push_adm_frame(
    epoch: &mut AdmEpochDecoder,
    unit: &PreparedAccessUnit,
    frame: &DecodedPayloadFrame,
    range: (u64, u64),
    retained_updates: &mut usize,
    retain_adm_events: bool,
    reference_screen: Option<openjoc_oamd::ReferenceScreen>,
    sink: &mut impl FnMut(AlignedReconstructionOutput) -> Result<(), DecodeEac3Error>,
) -> Result<(), DecodeEac3Error> {
    let pcm = &unit.pcm.joc_input_pcm;
    if epoch.topology != unit.topology || frame.decoded.state_reset {
        return Err(adm_error(
            "source reconstruction topology/reset changed without an explicit JOC splice",
        ));
    }
    if frame.decoded.reconstruction_basis.rows.len() != epoch.source.reconstruction_signal_count
        || frame.programme_layout.total_oamd_count != epoch.source.metadata_object_count
        || frame.programme_layout.dynamic_slot_count != epoch.source.dynamic_object_count
    {
        return Err(adm_error(
            "source reconstruction/metadata population changed within the ADM epoch",
        ));
    }
    if epoch.source.proven_null_reconstruction && !frame.is_null_spliced_standard_bed() {
        return Err(adm_error(
            "null source epoch lost its admitted zero-contribution proof",
        ));
    }
    if epoch.source.binding_profile.is_some()
        && epoch.source.binding_profile.as_ref() != frame.decoded_joc_binding.as_ref()
    {
        *retained_updates -= epoch.source.metadata_timeline.len();
        epoch.source.metadata_timeline.clear();
        epoch.source.binding_profile = None;
        epoch.source.binding_reason =
            Some("decoded JOC/OAMD binding changed within source epoch".to_owned());
    }
    if epoch.source.binding_profile.is_some() || epoch.source.proven_null_reconstruction {
        if !exact_lfe_equal(
            unit.pcm.compatibility_pcm.lfe.as_deref(),
            pcm.lfe.as_deref(),
        ) {
            return Err(adm_error(
                "ADM source epoch has different independent and assembled LFE planes; binding not proved",
            ));
        }
    }
    if retain_adm_events && epoch.source.binding_profile.is_some() {
        let updates = metadata_updates_for_frame(&frame.oamd, range.0, reference_screen)
            .map_err(PayloadDecodeError::from)?;
        // Only admitted dynamic ordinals are retained for the planned XML.
        // SceneBuilder independently validates every OAMD update and carries
        // legal deferred events to its correct AU, including EOF.
        let updates = updates.into_iter().filter(|update| update.object_id != 0);
        for update in updates {
            if *retained_updates >= MAX_ADM_POSITION_UPDATES {
                return Err(adm_error(
                    "ADM source position metadata exceeds the bounded XML plan; export shorter source intervals",
                ));
            }
            epoch.source.metadata_timeline.push(update);
            *retained_updates += 1;
        }
    }
    epoch
        .timeline
        .set_flat7_qmf(frame.uses_flat7_qmf())
        .map_err(|e| adm_error(e.to_string()))?;
    check_null_rows(&epoch.source, &frame.decoded.reconstruction_basis.rows)?;
    let outputs = epoch
        .timeline
        .push_reconstruction_frame(
            u64::try_from(unit.unit_index).map_err(|_| DecodeEac3Error::FrameIndexOverflow)?,
            unit.metadata.sample_rate,
            range.0,
            range.1,
            &frame.decoded.reconstruction_basis,
            pcm.lfe.as_deref(),
            false,
        )
        .map_err(|e| adm_error(e.to_string()))?;
    for output in outputs {
        check_null_rows(&epoch.source, &output.reconstruction_basis.rows)?;
        sink(output)?;
    }
    epoch.source.access_units = epoch
        .source
        .access_units
        .checked_add(1)
        .ok_or(DecodeEac3Error::FrameIndexOverflow)?;
    epoch.source.end_sample = range.1;
    Ok(())
}

fn finish_adm_epoch(
    epoch: AdmEpochDecoder,
    epochs: &mut Vec<AdmSourceEpoch>,
    peak_buffered_samples: &mut usize,
    sink: &mut impl FnMut(usize, AlignedReconstructionOutput) -> Result<(), DecodeEac3Error>,
) -> Result<(), DecodeEac3Error> {
    let AdmEpochDecoder {
        decoder,
        mut timeline,
        mut source,
        ..
    } = epoch;
    let (summary, tail) = decoder.finish_streaming_with_reconstruction_tail()?;
    if summary.duration_samples != source.end_sample - source.start_sample
        || summary.frames != source.access_units
        || summary.max_reconstruction_rows != source.reconstruction_signal_count
        || summary.object_count != source.metadata_object_count
    {
        return Err(adm_error(
            "decoded ADM source epoch disagrees with its committed duration or topology",
        ));
    }
    check_null_rows(&source, &tail.rows)?;
    for output in timeline
        .finish(&tail)
        .map_err(|e| adm_error(e.to_string()))?
    {
        check_null_rows(&source, &output.reconstruction_basis.rows)?;
        sink(epochs.len(), output)?;
    }
    *peak_buffered_samples = (*peak_buffered_samples).max(timeline.peak_buffered_samples());
    source
        .metadata_timeline
        .sort_by_key(|update| update.start_sample);
    epochs.push(source);
    Ok(())
}

/// A single source-time reconstruction path for compressed ADM preflight,
/// normalization and writing. Explicit JOC sequence-zero starts a new
/// decoder epoch; close the previous source clock with its actual QMF tail.
/// Do not discard pending samples at an unproven discontinuity.
#[allow(clippy::too_many_arguments)]
pub(crate) fn visit_adm_reconstruction<R: Read>(
    reader: R,
    max_frame_bytes: usize,
    config: PayloadDecoderConfig,
    validation_profile: ValidationProfileRequest,
    dither_values: &[f64],
    base_policy: InternalBasePolicy,
    retain_adm_events: bool,
    observe: impl FnMut(&RawEac3AccessUnit) -> Result<(), DecodeEac3Error>,
    mut sink: impl FnMut(usize, AlignedReconstructionOutput) -> Result<(), DecodeEac3Error>,
) -> Result<AdmStreamPreflight, DecodeEac3Error> {
    let mut current: Option<AdmEpochDecoder> = None;
    let mut epochs = Vec::new();
    let mut retained_updates = 0;
    let mut access_units = 0u64;
    let mut duration_samples = 0u64;
    let mut sample_rate = None;
    let mut base_lfe_present = None;
    let mut max_frame_samples = 0;
    let mut max_au_bytes = 0;
    let mut peak_buffered_samples = 0;
    let source_sha256 = visit_prepared_access_units(
        reader,
        max_frame_bytes,
        config,
        validation_profile,
        dither_values,
        base_policy,
        observe,
        |unit| {
            let rate = unit.metadata.sample_rate;
            if sample_rate.is_some_and(|expected| expected != rate) {
                return Err(PayloadDecodeError::SampleRateChanged {
                    expected: sample_rate.unwrap_or_default(),
                    actual: rate,
                }
                .into());
            }
            sample_rate = Some(rate);
            let pcm = &unit.pcm.joc_input_pcm;
            let lfe = pcm.lfe.is_some();
            if base_lfe_present.is_some_and(|expected| expected != lfe) {
                return Err(adm_error(
                    "ADM source Base-LFE presence changed between access units",
                ));
            }
            base_lfe_present = Some(lfe);
            let start = duration_samples;
            let end = start
                .checked_add(u64::from(pcm.samples))
                .ok_or(DecodeEac3Error::SampleCountOverflow)?;
            if unit.joc_sequence == 0 {
                if let Some(epoch) = current.take() {
                    finish_adm_epoch(epoch, &mut epochs, &mut peak_buffered_samples, &mut sink)?;
                }
            }
            let frame_index = current
                .as_ref()
                .map_or(0, |epoch| epoch.source.access_units);
            let input = JocFrameInput {
                sample_rate: rate,
                downmix_pcm: &pcm.channels,
                base_lfe_pcm: unit.pcm.compatibility_pcm.lfe.as_deref(),
                joc_payload: &unit.metadata.joc,
                oamd_payload: &unit.metadata.oamd,
                frame_index,
            };
            let (mut epoch, frame) = if let Some(mut epoch) = current.take() {
                let frame = epoch
                    .decoder
                    .decode_frame_with_profile_and_binding_profile_to_frame(
                        input,
                        unit.oamd_profile,
                        unit.binding_profile,
                    )?;
                (epoch, frame)
            } else {
                if epochs.len() >= MAX_ADM_SOURCE_EPOCHS {
                    return Err(adm_error(
                        "ADM source epoch count exceeds the bounded transport report",
                    ));
                }
                let mut decoder = PayloadDecoder::streaming_with_oamd_profile(
                    config,
                    OamdParseProfile::EtsiStrict,
                );
                let frame = decoder.decode_frame_with_profile_and_binding_profile_to_frame(
                    input,
                    unit.oamd_profile,
                    unit.binding_profile,
                )?;
                let layout = &frame.programme_layout;
                let rows = frame.decoded.reconstruction_basis.rows.len();
                let facts = DecodedJocBindingFacts::from_programme_layout_with_profile(
                    unit.binding_profile,
                    usize::from(frame.joc.header.object_count),
                    rows,
                    layout,
                );
                let binding_reason = frame.decoded_joc_binding.is_none().then(|| {
                    admit_decoded_joc_binding(&facts).err().map_or_else(
                        || "Base LFE binding precondition not satisfied".to_owned(),
                        |e| e.to_string(),
                    )
                });
                let epoch = AdmEpochDecoder {
                    decoder,
                    timeline: ReconstructionOutputTimeline::new(),
                    topology: unit.topology.clone(),
                    source: AdmSourceEpoch {
                        start_sample: start,
                        end_sample: start,
                        first_access_unit: access_units,
                        access_units: 0,
                        reconstruction_signal_count: rows,
                        dynamic_object_count: layout.dynamic_slot_count,
                        metadata_object_count: layout.total_oamd_count,
                        binding_profile: frame.decoded_joc_binding.clone(),
                        binding_reason,
                        metadata_timeline: Vec::new(),
                        proven_null_reconstruction: frame.is_null_spliced_standard_bed(),
                    },
                };
                (epoch, frame)
            };
            push_adm_frame(
                &mut epoch,
                &unit,
                &frame,
                (start, end),
                &mut retained_updates,
                retain_adm_events,
                config.reference_screen,
                &mut |output| sink(epochs.len(), output),
            )?;
            current = Some(epoch);
            access_units = access_units
                .checked_add(1)
                .ok_or(DecodeEac3Error::FrameIndexOverflow)?;
            duration_samples = end;
            max_frame_samples = max_frame_samples.max(usize::from(pcm.samples));
            max_au_bytes = max_au_bytes.max(unit.byte_count);
            Ok(())
        },
    )?;
    finish_adm_epoch(
        current.ok_or(DecodeEac3Error::EmptyStream)?,
        &mut epochs,
        &mut peak_buffered_samples,
        &mut sink,
    )?;
    Ok(AdmStreamPreflight {
        access_units,
        duration_samples,
        sample_rate: sample_rate.ok_or(DecodeEac3Error::EmptyStream)?,
        base_lfe_present: base_lfe_present.ok_or(DecodeEac3Error::EmptyStream)?,
        max_frame_samples,
        max_au_bytes,
        source_sha256,
        source_epochs: epochs,
        peak_buffered_samples,
    })
}

#[allow(clippy::too_many_arguments)]
fn decode_internal_eac3_core<S, B, C, R, F>(
    stream: impl Read,
    config: PayloadDecoderConfig,
    validation_profile: JocValidationProfile,
    dither_values: &[f64],
    base_policy: InternalBasePolicy,
    dialnorm_mode: DialnormMode,
    streaming: bool,
    mut sink: S,
    mut base_sink: B,
    mut combined_sink: C,
    finish: F,
    mut timing: Option<&mut DecodeStageTiming>,
) -> Result<R, DecodeEac3Error>
where
    S: FnMut(usize, &JocMetadataFrame, &DecodedPayloadFrame) -> Result<(), DecodeEac3Error>,
    B: FnMut(usize, &DecodedAccessUnitPcm) -> Result<(), DecodeEac3Error>,
    C: FnMut(
        usize,
        &JocMetadataFrame,
        &DecodedPayloadFrame,
        &DecodedJocAccessUnitPcm,
        Option<&ReconstructionBasis>,
    ) -> Result<(), DecodeEac3Error>,
    F: FnOnce(PayloadDecoder) -> Result<R, PayloadDecodeError>,
{
    let mut units = RawEac3AccessUnitReader::new(stream, openjoc_eac3::MAX_SYNCFRAME_BYTES);
    let mut audio_decoder = JocAccessUnitPcmDecoder::new();
    audio_decoder.enable_legacy_flat7_dither();
    audio_decoder.set_dialnorm_mode(dialnorm_mode);
    let oamd_profile = match validation_profile {
        JocValidationProfile::EtsiStrict => OamdParseProfile::EtsiStrict,
        JocValidationProfile::ObservedVendorCompat => OamdParseProfile::ObservedVendorCompat,
    };
    let mut decoder = if streaming {
        PayloadDecoder::streaming_with_oamd_profile(config, oamd_profile)
    } else {
        PayloadDecoder::with_oamd_profile(config, oamd_profile)
    };
    if timing.is_some() {
        decoder.enable_reconstruction_timing();
        audio_decoder.enable_stage_timing();
    }
    let mut unit_index = 0;
    let mut frame_offset = 0_usize;
    while let Some(access_unit) = units
        .next_access_unit()
        .map_err(|error| rebase_frame_error(error.into(), frame_offset))?
    {
        let stream = access_unit.bytes.as_slice();
        let frame_index = &access_unit.frames;
        let unit = access_unit.unit;
        let frame_start = Instant::now();
        let decode_start = Instant::now();
        let pcm_planes = audio_decoder
            .decode_pcm_planes_with_policy(stream, frame_index, unit, dither_values, base_policy)
            .map_err(|error| rebase_frame_error(error.into(), frame_offset))?;
        let pcm = &pcm_planes.joc_input_pcm;
        if let Some(timing) = timing.as_mut() {
            let elapsed = decode_start.elapsed();
            timing.eac3_decode += elapsed;
            timing.record_eac3_frame(unit_index, elapsed, audio_decoder.take_stage_timing());
        }
        pcm.validate_joc_topology()?;
        if pcm.sample_rate != unit.sample_rate
            || pcm.samples != unit.samples
            || pcm.channels.is_empty()
            || pcm
                .channels
                .iter()
                .any(|channel| channel.len() != usize::from(unit.samples))
        {
            return Err(DecodeEac3Error::InvalidPcmLength {
                expected: usize::from(unit.samples),
            });
        }
        let mut metadata =
            required_metadata(stream, frame_index, unit, unit_index, validation_profile)
                .map_err(|error| rebase_frame_error(error, frame_offset))?;
        metadata.carrier_frame = metadata
            .carrier_frame
            .checked_add(frame_offset)
            .ok_or(DecodeEac3Error::FrameIndexOverflow)?;
        let parsed_joc = parse_joc_payload(&metadata.joc)?;
        pcm.validate_joc_downmix_topology(parsed_joc.header.downmix_index)?;
        let oamd_proof = match validation_profile {
            JocValidationProfile::EtsiStrict => {
                ParsedOamdProof::parse_with_config(&metadata.oamd, config.oamd)
            }
            JocValidationProfile::ObservedVendorCompat => ParsedOamdProof::parse_with_profile(
                &metadata.oamd,
                config.oamd,
                OamdParseProfile::ObservedVendorCompat,
                OAMD_PAYLOAD_ID,
            ),
        }?;
        let parsed_oamd = oamd_proof.parsed();
        validate_complexity_index(metadata.complexity_index, parsed_oamd.prefix.object_count)?;
        let binding_profile = classify_binding_codec_profile_for_frame(
            &metadata,
            parsed_oamd,
            validation_profile,
            oamd_profile,
        );
        let frame_number =
            u64::try_from(unit_index).map_err(|_| DecodeEac3Error::FrameIndexOverflow)?;
        let frame = measure_stage(
            timing
                .as_deref_mut()
                .map(|timing| &mut timing.joc_reconstruction),
            || {
                decoder.decode_frame_with_parsed_payloads_to_frame(
                    JocFrameInput {
                        sample_rate: unit.sample_rate,
                        downmix_pcm: &pcm.channels,
                        base_lfe_pcm: pcm_planes.compatibility_pcm.lfe.as_deref(),
                        joc_payload: &metadata.joc,
                        oamd_payload: &metadata.oamd,
                        frame_index: frame_number,
                    },
                    oamd_profile,
                    binding_profile,
                    // CLI v1 payload_parsing keeps measuring the real inner
                    // JOC parse. Only OAMD's duplicate syntax work is reused.
                    None,
                    Some(oamd_proof),
                )
            },
        )?;
        if let Some(timing) = timing.as_mut() {
            timing
                .reconstruction_stages
                .add_assign(&decoder.take_reconstruction_timing());
        }
        sink(unit_index, &metadata, &frame)?;
        base_sink(unit_index, pcm)?;
        let splice_tail = decoder.take_splice_reconstruction_tail();
        combined_sink(
            unit_index,
            &metadata,
            &frame,
            &pcm_planes,
            splice_tail.as_ref(),
        )?;
        if let Some(timing) = timing.as_mut() {
            if timing.collect_frame_times {
                timing.frame_times.push(frame_start.elapsed());
            }
        }
        unit_index = unit_index
            .checked_add(1)
            .ok_or(DecodeEac3Error::FrameIndexOverflow)?;
        frame_offset = frame_offset
            .checked_add(unit.frame_count)
            .ok_or(DecodeEac3Error::FrameIndexOverflow)?;
    }
    if unit_index == 0 {
        return Err(DecodeEac3Error::EmptyStream);
    }
    Ok(finish(decoder)?)
}

fn measure_stage<T, E>(
    target: Option<&mut std::time::Duration>,
    operation: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let origin = Instant::now();
    measure_stage_with_clock(target, || origin.elapsed(), operation)
}

fn measure_stage_with_clock<T, E>(
    target: Option<&mut std::time::Duration>,
    mut now: impl FnMut() -> std::time::Duration,
    operation: impl FnOnce() -> Result<T, E>,
) -> Result<T, E> {
    let start = if target.is_some() { Some(now()) } else { None };
    let result = operation();
    if let (Some(target), Some(start)) = (target, start) {
        *target += now().saturating_sub(start);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::{
        DecodeEac3Error, ValidationProfileRequest,
        decode_internal_eac3_reader_with_base_sink_and_policy_request, measure_stage_with_clock,
    };
    use openjoc_api::classify_binding_codec_profile;
    use openjoc_eac3::InternalBasePolicy;
    use openjoc_emdf::{
        JOC_PAYLOAD_ID, JocProfileDeviation, JocProfileField, JocProfileValue,
        JocValidationProfile, OAMD_PAYLOAD_ID,
    };
    use openjoc_oamd::OamdDecoderConfig;
    use openjoc_scene::{BindingCodecProfile, PayloadDecoderConfig};
    use std::{io::Cursor, time::Duration};

    #[test]
    fn reconstruction_timing_scope_excludes_the_delivery_callback() {
        let mut ticks = [Duration::from_millis(10), Duration::from_millis(17)].into_iter();
        let mut measured = Duration::ZERO;
        let mut events = Vec::new();
        let frame = measure_stage_with_clock(
            Some(&mut measured),
            || ticks.next().expect("bounded clock read"),
            || {
                events.push("decode");
                Ok::<u8, ()>(7)
            },
        )
        .expect("decode stage");
        events.push("sink");

        assert_eq!(frame, 7);
        assert_eq!(measured, Duration::from_millis(7));
        assert_eq!(events, ["decode", "sink"]);
        assert_eq!(ticks.next(), None, "sink must not read the stage clock");
    }

    #[test]
    fn reports_signaled_extension_without_emdf_as_actionable_error() {
        let error = DecodeEac3Error::JocExtensionWithoutMetadata {
            access_unit: 4,
            complexity_index: 16,
        };
        assert_eq!(
            error.to_string(),
            "JOC extension complexity index 16 is signaled in access unit 4, but its required OAMD/JOC EMDF metadata is absent"
        );
    }

    #[test]
    fn direct_reader_preserves_empty_stream_boundary() {
        let result = decode_internal_eac3_reader_with_base_sink_and_policy_request(
            Cursor::new(Vec::<u8>::new()),
            64,
            PayloadDecoderConfig {
                reference_screen: None,
                oamd: OamdDecoderConfig {
                    trim_configuration_count: None,
                },
            },
            ValidationProfileRequest::EtsiStrict,
            &[],
            InternalBasePolicy::CurrentDefault,
            |_index, _metadata, _frame| Ok(()),
            |_index, _pcm| Ok(()),
        );
        assert!(matches!(result, Err(DecodeEac3Error::EmptyStream)));
    }

    fn observed_deviations() -> Vec<JocProfileDeviation> {
        vec![
            JocProfileDeviation {
                payload_id: OAMD_PAYLOAD_ID,
                field: JocProfileField::CodecDataPresent,
                actual: JocProfileValue::Bool(false),
                expected_by_etsi: JocProfileValue::Bool(true),
            },
            JocProfileDeviation {
                payload_id: OAMD_PAYLOAD_ID,
                field: JocProfileField::PayloadFrameAligned,
                actual: JocProfileValue::Bool(false),
                expected_by_etsi: JocProfileValue::Bool(true),
            },
            JocProfileDeviation {
                payload_id: OAMD_PAYLOAD_ID,
                field: JocProfileField::CreateDuplicate,
                actual: JocProfileValue::Absent,
                expected_by_etsi: JocProfileValue::Bool(false),
            },
            JocProfileDeviation {
                payload_id: OAMD_PAYLOAD_ID,
                field: JocProfileField::RemoveDuplicate,
                actual: JocProfileValue::Absent,
                expected_by_etsi: JocProfileValue::Bool(false),
            },
            JocProfileDeviation {
                payload_id: OAMD_PAYLOAD_ID,
                field: JocProfileField::Priority,
                actual: JocProfileValue::Absent,
                expected_by_etsi: JocProfileValue::Unsigned(0),
            },
            JocProfileDeviation {
                payload_id: OAMD_PAYLOAD_ID,
                field: JocProfileField::ProcessingAllowed,
                actual: JocProfileValue::Absent,
                expected_by_etsi: JocProfileValue::Unsigned(0),
            },
            JocProfileDeviation {
                payload_id: JOC_PAYLOAD_ID,
                field: JocProfileField::CodecDataPresent,
                actual: JocProfileValue::Bool(false),
                expected_by_etsi: JocProfileValue::Bool(true),
            },
        ]
    }

    #[test]
    fn compat_binding_profile_requires_the_exact_documented_deviations_and_warp3() {
        assert_eq!(
            classify_binding_codec_profile(
                JocValidationProfile::ObservedVendorCompat,
                openjoc_oamd::OamdParseProfile::ObservedVendorCompat,
                &observed_deviations(),
                true,
            ),
            BindingCodecProfile::EAc3JocObservedOrdinaryCompatWarp3
        );

        let mut unknown = observed_deviations();
        unknown.push(JocProfileDeviation {
            payload_id: JOC_PAYLOAD_ID,
            field: JocProfileField::GroupId,
            actual: JocProfileValue::Unsigned(7),
            expected_by_etsi: JocProfileValue::Present,
        });
        assert_eq!(
            classify_binding_codec_profile(
                JocValidationProfile::ObservedVendorCompat,
                openjoc_oamd::OamdParseProfile::ObservedVendorCompat,
                &unknown,
                true,
            ),
            BindingCodecProfile::Unsupported
        );
        assert_eq!(
            classify_binding_codec_profile(
                JocValidationProfile::ObservedVendorCompat,
                openjoc_oamd::OamdParseProfile::ObservedVendorCompat,
                &observed_deviations(),
                false,
            ),
            BindingCodecProfile::Unsupported
        );
    }
}
