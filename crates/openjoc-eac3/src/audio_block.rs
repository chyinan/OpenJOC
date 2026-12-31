// pattern: Functional Core

//! Bounded Enhanced AC-3 audio-block syntax traversal.

use crate::paired_dither::PairedDitherBank;
use openjoc_bitio::{BitRead, BitReader};
use std::time::Instant;

use crate::aht::decode_aht_element_mantissas_with_information;
use crate::dynamic_range::{
    DynamicRangeControl, apply_dynamic_range_gains, effective_dynamic_range_gain,
};
use crate::mantissa::{
    MantissaDecodeTrace, MantissaGroupingState, decode_mantissas_with_state_and_trace,
};
use crate::rematrix::rematrix_channels;
use crate::transform::{
    inverse_transform, inverse_transform_with_trace, overlap_add, overlap_add_with_trace,
};
use crate::{
    AudioFrameInformation, AuxiliaryData, Eac3DecodeStageTiming, Eac3Error, MantissaElement,
    StreamType, apply_delta_bit_allocation, bit_allocation_band_for_bin, channel_end_mantissa,
    channel_exponent_group_count, compute_element_bap, compute_excitation,
    compute_high_efficiency_element_bap, compute_masking_curve, decode_bit_allocation_parameters,
    decode_exponents, exponents_to_psd, integrate_psd, mantissa_quantizer, parse_audio_frame,
    shift_mantissa, snr_offsets_are_zero, spx_subband_range, synthesize_spectral_extension,
};

const ENHANCED_COUPLING_SUBBAND_MANTISSA: [usize; 23] = [
    13, 19, 25, 31, 37, 49, 61, 73, 85, 97, 109, 121, 133, 145, 157, 169, 181, 193, 205, 217, 229,
    241, 253,
];
const SPX_SUBBAND_MANTISSA: [usize; 18] = [
    25, 37, 49, 61, 73, 85, 97, 109, 121, 133, 145, 157, 169, 181, 193, 205, 217, 229,
];

const DEFAULT_SPX_BAND_STRUCTURE: [bool; 17] = [
    false, false, false, false, false, false, false, false, true, false, true, false, true, false,
    true, false, true,
];
const DEFAULT_STANDARD_COUPLING_STRUCTURE: [bool; 18] = [
    false, false, false, false, false, false, false, false, true, false, true, true, false, true,
    true, true, true, true,
];
const DEFAULT_ENHANCED_COUPLING_STRUCTURE: [bool; 22] = [
    false, false, false, false, false, false, false, false, false, true, false, true, false, true,
    false, true, true, true, false, true, true, true,
];

/// E.1.2.4 fields through the optional skip field in the first block.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioBlockPrefix {
    pub block_switch: Vec<bool>,
    pub dither: Vec<bool>,
    pub dynamic_range: Option<u8>,
    pub dynamic_range_2: Option<u8>,
    pub spectral_extension: Option<SpectralExtensionInformation>,
    pub coupling: Option<CouplingInformation>,
    pub rematrix_flags: Vec<bool>,
    pub channel_bandwidth_codes: Vec<Option<u8>>,
    pub coupling_exponents: Option<ExponentInformation>,
    pub channel_exponents: Vec<Option<ExponentInformation>>,
    pub lfe_exponents: Option<ExponentInformation>,
    pub bit_allocation_parameters: Option<BitAllocationParameters>,
    pub snr_offsets: Option<SnrOffsets>,
    pub fast_gain_codes: Option<FastGainCodes>,
    pub converter_snr_offset: Option<u16>,
    pub coupling_leak: Option<CouplingLeak>,
    pub delta_bit_allocation: Option<DeltaBitAllocation>,
    pub skip_field: Option<AuxiliaryData>,
    /// Frame-relative bit offset at the first bit of `skipfld` data.
    pub skip_field_start_offset_bits: Option<usize>,
    /// Absolute frame bit offset immediately after the optional skip field.
    pub next_offset_bits: usize,
}

/// Effective DRC metadata supplied by the owning E-AC-3 programme when a
/// dependent substream carries the complete-mix control words.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DynamicRangeOverride {
    pub primary: Vec<u8>,
    pub secondary: Vec<u8>,
    pub compr: Option<u8>,
    pub compr_2: Option<u8>,
}

/// Selects whether optional presentation dynamic-range metadata is applied
/// while producing the internal base PCM.
///
/// Prefer [`InternalBasePolicy::DynamicRange`] with an explicit
/// [`DynamicRangeControl`]. The default decoding functions use Line DRC.
/// The historical variants and `Default` identity remain compatible: all
/// policies leave normative coefficient, coupling, spectral-extension, and
/// transform stages intact and do not change spatial/JOC processing.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InternalBasePolicy {
    /// Historical name for `DynamicRange(DynamicRangeControl::Line)`.
    /// Retained as the `Default` variant for compatibility.
    #[default]
    CurrentDefault,
    /// Historical name for `DynamicRange(DynamicRangeControl::Disabled)`.
    /// Only optional presentation DRC gain is held at unity.
    CodecCore,
    /// Explicit presentation DRC policy; the canonical form for new callers.
    DynamicRange(DynamicRangeControl),
}

impl InternalBasePolicy {
    fn dynamic_range_control(self) -> DynamicRangeControl {
        match self {
            Self::CurrentDefault => DynamicRangeControl::Line,
            Self::CodecCore => DynamicRangeControl::Disabled,
            Self::DynamicRange(control) => control,
        }
    }
}

/// One audio-block carrier reached by the parse-only side-information walker.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioBlockCarrier {
    /// Zero-based block index within the syncframe.
    pub block_index: usize,
    /// Optional bounded `skipfld` bytes declared by this block.
    pub skip_field: Option<AuxiliaryData>,
    /// Frame-relative bit offset at the first bit of `skipfld` data.
    pub skip_field_start_offset_bits: Option<usize>,
    /// Absolute frame bit offset where this block's side information starts.
    pub prefix_start_offset_bits: usize,
    /// Effective primary `dynrng` word for this block after presence/reuse
    /// inheritance. Block zero is always represented as `Some(0)` when absent.
    pub dynamic_range: Option<u8>,
    /// Effective dual-mono channel-2 `dynrng2` word for this block.
    pub dynamic_range_2: Option<u8>,
    /// Absolute frame bit offset immediately after this block's `skipfld`.
    pub next_offset_bits: usize,
}

/// One fixed-width mantissa code that was bounded by the syntax walker but
/// failed the Table 6.17/6.18 code-domain check. The walker still advances by
/// the declared width so later `audblk` prefixes remain independently bounded;
/// callers must treat the report as malformed rather than PCM-valid.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioBlockMantissaFailure {
    pub block_index: usize,
    pub element: MantissaElement,
    pub channel: Option<u8>,
    pub bin_index: usize,
    pub bap: u8,
    pub raw_code: u16,
    pub bit_width: u8,
    pub grouped: bool,
    pub bit_offset_bits: usize,
    pub error: Eac3Error,
}

/// Result of the parse-only audio-block carrier walk.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioBlockCarrierReport {
    /// Number of blocks whose side-information prefix was completely reached.
    pub examined_blocks: usize,
    /// Number of blocks not reached because the preceding mantissa cursor could
    /// not be proven.
    pub unresolved_blocks: usize,
    /// Number of bounded mantissa codewords outside their normative domain.
    pub malformed_mantissa_count: usize,
    /// First malformed codeword in syntax traversal order, if any.
    pub first_mantissa_failure: Option<AudioBlockMantissaFailure>,
}

#[allow(clippy::struct_excessive_bools)] // Independent syntax features are reported verbatim.
#[derive(Clone, Copy, Debug, Default)]
struct MantissaFeatureState {
    spx_active: bool,
    coupling_active: bool,
    enhanced_coupling_active: bool,
    rematrix_active: bool,
    aht_active: bool,
}

#[derive(Clone, Copy)]
#[allow(clippy::struct_excessive_bools)] // Diagnostic state mirrors independent syntax flags.
struct MantissaDiagnosticInput<'a> {
    baps: &'a [u8],
    exponents: &'a [u8],
    information: &'a ExponentInformation,
    parameter_codes: BitAllocationParameters,
    fast_gain_code: u8,
    fscod: u8,
    delta: Option<&'a DeltaBitAllocationElement>,
    coupling_leaks: Option<(u8, u8)>,
    zero_bap: bool,
    mantissa_start_offset_bits: usize,
    block_start_offset_bits: usize,
    dither: bool,
    block_switch: bool,
    exponent_reused: bool,
    grouping_state: MantissaGroupingState,
}

fn mantissa_position(
    baps: &[u8],
    start_offset_bits: usize,
    target_offset_bits: usize,
    grouping_state: MantissaGroupingState,
) -> Option<(usize, u8)> {
    let mut offset = start_offset_bits;
    let mut grouping = grouping_state;
    let mut index = 0_usize;
    while index < baps.len() {
        let bap = baps[index];
        let (width, group_position) = grouping.next_width(bap).ok()?;
        if width > 0 && offset == target_offset_bits {
            return Some((index, group_position));
        }
        offset = offset.checked_add(usize::from(width))?;
        index += 1;
    }
    None
}

fn allocation_diagnostic(
    input: MantissaDiagnosticInput<'_>,
    bin_index: usize,
) -> (Option<i16>, Option<i16>) {
    if input.zero_bap {
        return (None, None);
    }
    let Ok(full_exponents) = full_exponents(input.information) else {
        return (None, None);
    };
    let Ok(psd) = exponents_to_psd(&full_exponents) else {
        return (None, None);
    };
    let Ok(bndpsd) = integrate_psd(
        &psd,
        input.information.start_mantissa,
        input.information.end_mantissa,
    ) else {
        return (None, None);
    };
    let Ok(parameters) =
        decode_bit_allocation_parameters(input.parameter_codes, input.fast_gain_code)
    else {
        return (None, None);
    };
    let initial_leaks = input.coupling_leaks.map(|(fast_code, slow_code)| {
        (
            (i16::from(fast_code) << 8) + 768,
            (i16::from(slow_code) << 8) + 768,
        )
    });
    let Ok(excite) = compute_excitation(
        &psd,
        &bndpsd,
        input.information.start_mantissa,
        input.information.end_mantissa,
        parameters,
        initial_leaks,
    ) else {
        return (psd.get(bin_index).copied(), None);
    };
    let Ok(mut mask) = compute_masking_curve(
        &bndpsd,
        &excite,
        input.information.start_mantissa,
        input.information.end_mantissa,
        input.fscod,
        parameters.db_per_bit,
    ) else {
        return (psd.get(bin_index).copied(), None);
    };
    if let Some(delta) = input.delta {
        mask = match apply_delta_bit_allocation(&mask, delta) {
            Ok(values) => values,
            Err(_) => return (psd.get(bin_index).copied(), None),
        };
    }
    let mask_value = u16::try_from(bin_index)
        .ok()
        .and_then(|bin| bit_allocation_band_for_bin(bin).ok())
        .and_then(|band| mask.get(usize::from(band)).copied());
    (psd.get(bin_index).copied(), mask_value)
}

/// One newly transmitted E.1.2.4 exponent payload and its decoded bins.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExponentInformation {
    pub strategy: u8,
    pub initial_exponent: u8,
    pub grouped_exponents: Vec<u8>,
    pub start_mantissa: usize,
    pub end_mantissa: usize,
    pub decoded: Vec<u8>,
    pub gain_range: Option<u8>,
}

/// First-block conventional mantissas decoded after the complete side-info
/// prefix. Coupling is emitted once, at the first participating channel, in
/// the same order as clause E.1.2.4's mantissa syntax.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedAudioBlock {
    /// Zero-based audio-block index within the syncframe.
    pub block_index: usize,
    pub prefix: AudioBlockPrefix,
    pub channel_baps: Vec<Vec<u8>>,
    pub channel_mantissas: Vec<Vec<f64>>,
    pub coupling_bap: Option<Vec<u8>>,
    pub coupling_mantissas: Option<Vec<f64>>,
    /// Enhanced-coupling channel coefficients reconstructed from the coupling
    /// channel, when enhanced coupling is active in this block.
    pub enhanced_coupling: Option<EnhancedCouplingReconstruction>,
    pub lfe_bap: Option<Vec<u8>>,
    pub lfe_mantissas: Option<Vec<f64>>,
    /// AHT quantizer metadata decoded in this block's first AHT syntax pass.
    pub channel_aht: Vec<Option<AhtQuantizationInformation>>,
    pub coupling_aht: Option<AhtQuantizationInformation>,
    pub lfe_aht: Option<AhtQuantizationInformation>,
    /// Absolute frame bit offset immediately after conventional mantissas.
    pub mantissa_end_offset_bits: usize,
}

/// Conventional mantissa trace for one audio element.
#[derive(Clone, Debug, PartialEq)]
pub struct MantissaElementTrace {
    pub element: MantissaElement,
    pub channel: Option<u8>,
    pub block_index: usize,
    pub baps: Vec<u8>,
    pub exponents: Vec<u8>,
    pub dither: bool,
    pub decode: MantissaDecodeTrace,
}

/// PCM channels reconstructed from one or more decoded E-AC-3 audio blocks.
///
/// Full-bandwidth channels are returned first. The optional LFE channel is
/// kept separate because it is not part of `nfchans` and has a fixed
/// seven-coefficient spectrum in each block.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedAudioPcm {
    /// `[full_bandwidth_channel][sample]`, 256 samples per audio block.
    pub channels: Vec<Vec<f64>>,
    /// Optional LFE PCM, also 256 samples per audio block.
    pub lfe: Option<Vec<f64>>,
}

/// AHT gain-adaptive quantizer state carried by one audio element.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AhtQuantizationInformation {
    pub mode: u8,
    pub gain_words: Vec<u8>,
    pub gains: Vec<u8>,
    pub hebaps: Vec<u8>,
}

#[derive(Clone, Debug)]
struct AhtElementState {
    hebaps: Vec<u8>,
    coefficients: Vec<[f64; 6]>,
}

/// E.1.2.4 bit-allocation parameter codes effective in this block.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BitAllocationParameters {
    pub slow_decay_code: u8,
    pub fast_decay_code: u8,
    pub slow_gain_code: u8,
    pub db_per_bit_code: u8,
    pub floor_code: u8,
}

/// Newly transmitted block SNR-offset codes.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SnrOffsets {
    pub coarse_code: u8,
    pub coupling_fine_code: Option<u8>,
    pub channel_fine_codes: Vec<u8>,
    pub lfe_fine_code: Option<u8>,
}

/// Effective E.1.2.4 fast-gain codes for the active spectral elements.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FastGainCodes {
    pub coupling: Option<u8>,
    pub channels: Vec<u8>,
    pub lfe: Option<u8>,
}

/// First-block coupling leak initialization codes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CouplingLeak {
    pub fast_code: u8,
    pub slow_code: u8,
}

/// Raw delta-bit-allocation segment syntax for one spectral element.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeltaBitAllocationElement {
    pub strategy: u8,
    pub segments: Vec<DeltaBitAllocationSegment>,
}

/// One raw delta-bit-allocation segment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeltaBitAllocationSegment {
    pub offset: u8,
    pub length: u8,
    pub delta: u8,
}

/// Coupling and full-bandwidth-channel delta-bit-allocation state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DeltaBitAllocation {
    pub coupling: Option<DeltaBitAllocationElement>,
    pub channels: Vec<DeltaBitAllocationElement>,
}

/// First-block spectral-extension strategy and coordinate syntax.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpectralExtensionInformation {
    pub channel_in_use: Vec<bool>,
    pub start_copy_frequency_code: u8,
    pub begin_frequency_code: u8,
    pub begin_subband: u8,
    pub end_subband: u8,
    pub band_structure: [bool; 17],
    pub band_count: u8,
    pub coordinates: Vec<Option<SpectralExtensionCoordinates>>,
}

/// Raw E.1.3.3.10 through E.1.3.3.13 SPX coordinate fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpectralExtensionCoordinates {
    pub blend: u8,
    pub master: u8,
    pub bands: Vec<(u8, u8)>,
}

/// Standard or enhanced E.1.2.4 coupling state.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum CouplingInformation {
    Standard(StandardCouplingInformation),
    Enhanced(EnhancedCouplingInformation),
}

/// Raw standard-coupling strategy and coordinate fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StandardCouplingInformation {
    pub channel_in_use: Vec<bool>,
    pub phase_flags_in_use: bool,
    pub begin_frequency_code: u8,
    pub end_frequency_code: i8,
    pub subband_count: u8,
    /// Active entries are relative to `begin_frequency_code`; entry zero is false.
    pub band_structure: [bool; 18],
    pub band_count: u8,
    pub coordinates: Vec<Option<StandardCouplingCoordinates>>,
    pub phase_flags: Vec<bool>,
}

/// Raw standard-coupling coordinate fields for one participating channel.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StandardCouplingCoordinates {
    pub master: u8,
    pub bands: Vec<(u8, u8)>,
}

/// Raw enhanced-coupling strategy and amplitude fields.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnhancedCouplingInformation {
    pub channel_in_use: Vec<bool>,
    pub begin_frequency_code: u8,
    pub begin_subband: u8,
    pub end_subband: u8,
    pub band_structure: [bool; 22],
    pub band_count: u8,
    pub amplitudes: Vec<Option<Vec<u8>>>,
}

/// Reconstructed transform coefficients for the active enhanced-coupling
/// region. Each participating channel contains one coefficient per bin in
/// `[begin_mantissa, end_mantissa)`; channels not in enhanced coupling are
/// represented by `None`.
#[derive(Clone, Debug, PartialEq)]
pub struct EnhancedCouplingReconstruction {
    pub begin_mantissa: usize,
    pub end_mantissa: usize,
    pub channels: Vec<Option<Vec<f64>>>,
}

/// Reconstructs individual channel coefficients from an enhanced-coupling
/// channel and its E.2.5.5 amplitude coordinates.
///
/// The amplitude table and sub-band starts are Table E.2.10 and Table E.2.9
/// of ETSI TS 102 366 V1.4.1. The returned vectors are limited to the active
/// enhanced-coupling region; callers combine them with the independently
/// decoded low-frequency channel bins using `begin_mantissa`.
///
/// # Errors
///
/// Returns an E-AC-3 syntax or dimension error if the active sub-band range,
/// coupling amplitudes, or mantissa count is inconsistent.
pub fn reconstruct_enhanced_coupling(
    coupling: &EnhancedCouplingInformation,
    coupling_mantissas: &[f64],
) -> Result<EnhancedCouplingReconstruction, Eac3Error> {
    let begin = usize::from(coupling.begin_subband);
    let end = usize::from(coupling.end_subband);
    if begin >= end || end >= ENHANCED_COUPLING_SUBBAND_MANTISSA.len() {
        return Err(Eac3Error::InvalidCouplingRange {
            begin: i16::from(coupling.begin_subband),
            end: i16::from(coupling.end_subband),
        });
    }
    let begin_mantissa = ENHANCED_COUPLING_SUBBAND_MANTISSA[begin];
    let end_mantissa = ENHANCED_COUPLING_SUBBAND_MANTISSA[end];
    let expected_mantissas = end_mantissa
        .checked_sub(begin_mantissa)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    if coupling_mantissas.len() != expected_mantissas {
        return Err(Eac3Error::MantissaExponentLengthMismatch {
            baps: expected_mantissas,
            exponents: coupling_mantissas.len(),
        });
    }
    if coupling_mantissas.iter().any(|value| !value.is_finite()) {
        return Err(Eac3Error::NonFiniteCouplingCoefficient);
    }
    if coupling.channel_in_use.len() != coupling.amplitudes.len() {
        return Err(Eac3Error::FrameSizeOverflow);
    }

    let structure = &coupling.band_structure[begin..end];
    let expected_band_count = usize::from(count_unmerged(structure)?);
    if expected_band_count != usize::from(coupling.band_count) {
        return Err(Eac3Error::FrameSizeOverflow);
    }

    let mut channel_gains = Vec::with_capacity(coupling.amplitudes.len());
    for (in_use, amplitudes) in coupling
        .channel_in_use
        .iter()
        .copied()
        .zip(&coupling.amplitudes)
    {
        if !in_use {
            if amplitudes.is_some() {
                return Err(Eac3Error::FrameSizeOverflow);
            }
            channel_gains.push(None);
            continue;
        }
        let amplitudes = amplitudes.as_ref().ok_or(Eac3Error::FrameSizeOverflow)?;
        if amplitudes.len() != expected_band_count {
            return Err(Eac3Error::FrameSizeOverflow);
        }
        let gains = amplitudes
            .iter()
            .copied()
            .map(enhanced_coupling_amplitude)
            .collect::<Result<Vec<_>, _>>()?;
        channel_gains.push(Some(gains));
    }

    let mut channels = vec![None; coupling.channel_in_use.len()];
    for (channel, in_use) in coupling.channel_in_use.iter().copied().enumerate() {
        if !in_use {
            continue;
        }
        let gains = channel_gains[channel]
            .as_ref()
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let mut reconstructed = Vec::with_capacity(expected_mantissas);
        let mut band = None;
        for sbnd in begin..end {
            if !coupling.band_structure[sbnd] {
                let next = band.map_or(0, |value| value + 1);
                band = Some(next);
            }
            let band = band.ok_or(Eac3Error::FrameSizeOverflow)?;
            let start = ENHANCED_COUPLING_SUBBAND_MANTISSA[sbnd] - begin_mantissa;
            let stop = ENHANCED_COUPLING_SUBBAND_MANTISSA[sbnd + 1] - begin_mantissa;
            let gain = *gains.get(band).ok_or(Eac3Error::FrameSizeOverflow)?;
            reconstructed.extend(
                coupling_mantissas[start..stop]
                    .iter()
                    .map(|mantissa| *mantissa * gain),
            );
        }
        if reconstructed.len() != expected_mantissas {
            return Err(Eac3Error::FrameSizeOverflow);
        }
        channels[channel] = Some(reconstructed);
    }

    Ok(EnhancedCouplingReconstruction {
        begin_mantissa,
        end_mantissa,
        channels,
    })
}

/// Reconstructs complete 256-bin channel spectra from standard coupling.
///
/// The input channel vectors contain the independently coded low-frequency
/// bins; the coupling vector contains the contiguous coupled region beginning
/// at transform coefficient `37 + 12 * cplbegf`. Coordinates are expanded from
/// coupling bands to sub-bands according to `cplbndstrc` before applying the
/// clause 6.4.3 scale and the clause 6.4.4 factor of eight.
pub fn reconstruct_standard_coupling(
    coupling: &StandardCouplingInformation,
    coupling_mantissas: &[f64],
    channel_mantissas: &[Vec<f64>],
) -> Result<Vec<Vec<f64>>, Eac3Error> {
    if coupling.channel_in_use.len() != channel_mantissas.len()
        || coupling.coordinates.len() != coupling.channel_in_use.len()
    {
        return Err(Eac3Error::InvalidCouplingCoordinateDimensions {
            expected: coupling.channel_in_use.len(),
            actual: channel_mantissas.len(),
        });
    }
    let subbands = usize::from(coupling.subband_count);
    if subbands == 0 || subbands > 18 || usize::from(coupling.begin_frequency_code) > 17 {
        return Err(Eac3Error::InvalidCouplingRange {
            begin: i16::from(coupling.begin_frequency_code),
            end: i16::from(coupling.end_frequency_code),
        });
    }
    let begin_mantissa = 37_usize
        .checked_add(
            usize::from(coupling.begin_frequency_code)
                .checked_mul(12)
                .ok_or(Eac3Error::FrameSizeOverflow)?,
        )
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let end_mantissa = begin_mantissa
        .checked_add(
            subbands
                .checked_mul(12)
                .ok_or(Eac3Error::FrameSizeOverflow)?,
        )
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    if end_mantissa > 253 {
        return Err(Eac3Error::InvalidCouplingRange {
            begin: i16::try_from(begin_mantissa).unwrap_or(i16::MAX),
            end: i16::try_from(end_mantissa).unwrap_or(i16::MAX),
        });
    }
    let expected_mantissas = end_mantissa
        .checked_sub(begin_mantissa)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    if coupling_mantissas.len() != expected_mantissas {
        return Err(Eac3Error::MantissaExponentLengthMismatch {
            baps: expected_mantissas,
            exponents: coupling_mantissas.len(),
        });
    }
    if coupling_mantissas.iter().any(|value| !value.is_finite()) {
        return Err(Eac3Error::NonFiniteCouplingCoefficient);
    }
    let structure = &coupling.band_structure[..subbands];
    if usize::from(coupling.band_count) != usize::from(count_unmerged(structure)?) {
        return Err(Eac3Error::InvalidCouplingCoordinateDimensions {
            expected: usize::from(count_unmerged(structure)?),
            actual: usize::from(coupling.band_count),
        });
    }
    if structure.first().copied() != Some(false) {
        return Err(Eac3Error::InvalidCouplingRange {
            begin: i16::from(coupling.begin_frequency_code),
            end: i16::from(coupling.end_frequency_code),
        });
    }
    if !coupling.phase_flags.is_empty()
        && coupling.phase_flags.len() != usize::from(coupling.band_count)
    {
        return Err(Eac3Error::InvalidCouplingCoordinateDimensions {
            expected: usize::from(coupling.band_count),
            actual: coupling.phase_flags.len(),
        });
    }

    let mut coordinates = Vec::with_capacity(coupling.channel_in_use.len());
    for (channel, in_use) in coupling.channel_in_use.iter().copied().enumerate() {
        if !in_use {
            coordinates.push(None);
            continue;
        }
        let coordinate = coupling.coordinates[channel]
            .as_ref()
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        if coordinate.bands.len() != usize::from(coupling.band_count) {
            return Err(Eac3Error::InvalidCouplingCoordinateDimensions {
                expected: usize::from(coupling.band_count),
                actual: coordinate.bands.len(),
            });
        }
        coordinates.push(Some(
            coordinate
                .bands
                .iter()
                .map(|&(exponent, mantissa)| {
                    standard_coupling_coordinate(exponent, mantissa, coordinate.master)
                })
                .collect::<Result<Vec<_>, _>>()?,
        ));
    }

    let mut output = channel_mantissas
        .iter()
        .map(|channel| {
            if channel.len() > 256 {
                return Err(Eac3Error::InvalidCouplingCoordinateDimensions {
                    expected: 256,
                    actual: channel.len(),
                });
            }
            if channel.iter().any(|value| !value.is_finite()) {
                return Err(Eac3Error::NonFiniteCouplingCoefficient);
            }
            let mut expanded = vec![0.0; 256];
            let count = channel.len().min(expanded.len());
            expanded[..count].copy_from_slice(&channel[..count]);
            Ok(expanded)
        })
        .collect::<Result<Vec<_>, Eac3Error>>()?;
    let mut band = None;
    for subband in 0..subbands {
        if !structure[subband] {
            band = Some(band.map_or(0, |value| value + 1));
        }
        let band = band.ok_or(Eac3Error::FrameSizeOverflow)?;
        let start = subband * 12;
        let stop = start + 12;
        for channel in 0..output.len() {
            if !coupling.channel_in_use[channel] {
                continue;
            }
            let coordinate = coordinates[channel]
                .as_ref()
                .and_then(|values| values.get(band))
                .copied()
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            let phase = channel == 1 && coupling.phase_flags.get(band).copied().unwrap_or(false);
            for bin in start..stop {
                let value = coupling_mantissas[bin] * coordinate * 8.0;
                output[channel][begin_mantissa + bin] = if phase { -value } else { value };
            }
        }
    }
    Ok(output)
}

fn standard_coupling_coordinate(exponent: u8, mantissa: u8, master: u8) -> Result<f64, Eac3Error> {
    if exponent > 15 || mantissa > 15 || master > 3 {
        return Err(Eac3Error::InvalidCouplingCoordinate {
            exponent,
            mantissa,
            master,
        });
    }
    let temporary = if exponent == 15 {
        f64::from(mantissa) / 16.0
    } else {
        f64::from(mantissa + 16) / 32.0
    };
    Ok(temporary / 2_f64.powi(i32::from(exponent) + 3 * i32::from(master)))
}

fn enhanced_coupling_amplitude(code: u8) -> Result<f64, Eac3Error> {
    const EXPONENT: [u8; 31] = [
        0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7,
    ];
    const MANTISSA: [u8; 31] = [
        0x20, 0x1b, 0x17, 0x13, 0x10, 0x1b, 0x17, 0x13, 0x10, 0x1b, 0x17, 0x13, 0x10, 0x1b, 0x17,
        0x13, 0x10, 0x1b, 0x17, 0x13, 0x10, 0x1b, 0x17, 0x13, 0x10, 0x1b, 0x17, 0x13, 0x10, 0x1b,
        0x17,
    ];
    if code == 31 {
        return Ok(0.0);
    }
    let index = usize::from(code);
    let mantissa = *MANTISSA.get(index).ok_or(Eac3Error::FrameSizeOverflow)?;
    let exponent = *EXPONENT.get(index).ok_or(Eac3Error::FrameSizeOverflow)?;
    Ok(f64::from(mantissa) / 32.0 / 2_f64.powi(i32::from(exponent)))
}

/// Applies the six-point inverse AHT DCT from clause E.2.4.5.
///
/// Each input array contains the six AHT transform values for one spectral
/// bin, ordered by transform index `j`. The output contains the six MDCT
/// block coefficients ordered by block index `m`.
///
/// # Errors
/// Returns [`Eac3Error::NonFiniteAhtCoefficient`] when any input coefficient
/// is NaN or infinite.
pub fn inverse_aht_dct(spectrum: &[[f64; 6]]) -> Result<Vec<[f64; 6]>, Eac3Error> {
    let scale = 2.0_f64.sqrt();
    let r0 = 0.5_f64.sqrt();
    let mut coefficients = Vec::with_capacity(spectrum.len());
    for input in spectrum {
        if input.iter().any(|value| !value.is_finite()) {
            return Err(Eac3Error::NonFiniteAhtCoefficient);
        }
        let mut output = [0.0_f64; 6];
        for (m, value) in output.iter_mut().enumerate() {
            let mut sum = 0.0_f64;
            for (j, coefficient) in input.iter().enumerate() {
                let r = if j == 0 { r0 } else { 1.0 };
                let angle = (j as f64) * ((2 * m + 1) as f64) * core::f64::consts::PI / 12.0;
                sum += r * coefficient * angle.cos();
            }
            *value = scale * sum;
        }
        coefficients.push(output);
    }
    Ok(coefficients)
}

/// Parses the first `audblk` through the optional skip field.
///
/// This is the first stateful stage of full E.1.2.4 traversal. The returned
/// offset identifies the quantized-mantissa boundary without scanning.
///
/// # Errors
/// Returns an error for malformed frame syntax, truncation, invalid SPX,
/// coupling, or exponent dimensions, or checked cursor arithmetic failure.
pub fn parse_first_audio_block_prefix(bytes: &[u8]) -> Result<AudioBlockPrefix, Eac3Error> {
    let mut frame = parse_audio_frame(bytes)?;
    if frame.bsi.header.stream_type == StreamType::LegacyIndependent {
        crate::validate_ac3_crc(bytes)?;
    }
    let frame_bytes = &bytes[..frame.bsi.header.frame_size];
    let mut bits = BitReader::new(frame_bytes);
    let _consumed = bits.take_bits(frame.audio_blocks_offset_bits)?;
    if frame.bsi.header.stream_type == StreamType::LegacyIndependent {
        let mut state = AudioBlockState::new(usize::from(frame.full_bandwidth_channels));
        parse_ac3_audio_block_prefix_reader(&mut bits, &mut frame, 0, &mut state)
    } else {
        parse_first_prefix_reader(&mut bits, &frame)
    }
}

fn consume_conventional_mantissas(
    bits: &mut BitReader<'_>,
    grouping: &mut MantissaGroupingState,
    baps: &[u8],
    information: &ExponentInformation,
    element: MantissaElement,
    channel: Option<u8>,
    block_index: usize,
    frame_bits: usize,
    malformed_mantissa_count: &mut usize,
    first_mantissa_failure: &mut Option<AudioBlockMantissaFailure>,
) -> Result<bool, Eac3Error> {
    if baps.len() != information.decoded.len() {
        return Err(Eac3Error::MantissaExponentLengthMismatch {
            baps: baps.len(),
            exponents: information.decoded.len(),
        });
    }
    let mut index = 0_usize;
    while index < baps.len() {
        let bap = baps[index];
        let quantizer = mantissa_quantizer(bap)?;
        if bap == 0 {
            index += 1;
            continue;
        }
        let bit_offset_bits = frame_bits
            .checked_sub(bits.bits_remaining())
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let code = match grouping.next_code(bits, bap) {
            Ok(code) => code,
            Err(
                error @ (Eac3Error::InvalidMantissaCode { .. }
                | Eac3Error::InvalidMantissaGroupCode { .. }),
            ) => {
                *malformed_mantissa_count = malformed_mantissa_count
                    .checked_add(1)
                    .ok_or(Eac3Error::FrameSizeOverflow)?;
                if first_mantissa_failure.is_none() {
                    let (Eac3Error::InvalidMantissaCode {
                        actual: raw_code, ..
                    }
                    | Eac3Error::InvalidMantissaGroupCode {
                        actual: raw_code, ..
                    }) = error
                    else {
                        unreachable!("matched mantissa error");
                    };
                    *first_mantissa_failure = Some(AudioBlockMantissaFailure {
                        block_index,
                        element,
                        channel,
                        bin_index: information.start_mantissa + index,
                        bap,
                        raw_code,
                        bit_width: quantizer.group_bits,
                        grouped: quantizer.group_size > 1,
                        bit_offset_bits,
                        error,
                    });
                }
                return Ok(false);
            }
            Err(error) => return Err(error),
        };
        let _ = code;
        index += 1;
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
fn consume_audio_block_mantissas(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    state: &mut AudioBlockState,
    bap_cache: &mut ConventionalBapCacheBank,
    block_index: usize,
    parameter_codes: BitAllocationParameters,
    snr: &SnrOffsets,
    fscod: u8,
    zero_bap: bool,
    frame_bits: usize,
    malformed_mantissa_count: &mut usize,
    first_mantissa_failure: &mut Option<AudioBlockMantissaFailure>,
) -> Result<bool, Eac3Error> {
    let fast_gain = state
        .fast_gain_codes
        .clone()
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let mut coupling_decoded = false;
    let mut grouping = MantissaGroupingState::default();
    for channel in 0..usize::from(frame.full_bandwidth_channels) {
        let information = state
            .channel_exponents
            .get(channel)
            .and_then(Option::as_ref)
            .ok_or(Eac3Error::FrameSizeOverflow)?
            .clone();
        let fine = *snr
            .channel_fine_codes
            .get(channel)
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let delta = state
            .delta_bit_allocation
            .as_ref()
            .and_then(|value| value.channels.get(channel));
        let fast_gain_code = *fast_gain
            .channels
            .get(channel)
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        if frame
            .channel_aht_in_use
            .get(channel)
            .copied()
            .ok_or(Eac3Error::FrameSizeOverflow)?
        {
            let baps = high_efficiency_element_baps(
                state.channel_aht[channel].as_ref(),
                &information,
                parameter_codes,
                fast_gain_code,
                snr.coarse_code,
                fine,
                fscod,
                delta,
                None,
                zero_bap,
            )?;
            // AHT's Annex-E word syntax is consumed and retained in its
            // per-element state, but no PCM/TDAC synthesis is performed.
            let _ = decode_aht_values(
                bits,
                state
                    .channel_aht
                    .get_mut(channel)
                    .ok_or(Eac3Error::FrameSizeOverflow)?,
                &baps,
                &information.decoded,
                block_index,
            )?;
        } else {
            let baps = cached_element_baps(
                &mut bap_cache.channels[channel],
                &information,
                parameter_codes,
                fast_gain_code,
                snr.coarse_code,
                fine,
                fscod,
                delta,
                None,
                zero_bap,
            )?;
            let (baps, _) = active_baps_and_exponents(&information, baps)?;
            if !consume_conventional_mantissas(
                bits,
                &mut grouping,
                &baps,
                &information,
                MantissaElement::Channel,
                u8::try_from(channel).ok(),
                block_index,
                frame_bits,
                malformed_mantissa_count,
                first_mantissa_failure,
            )? {
                return Ok(false);
            }
        }

        if !coupling_decoded && channel_uses_coupling(state.coupling.as_ref(), channel) {
            let information = state
                .coupling_exponents
                .clone()
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            let leaks = state
                .coupling_leak
                .map(|leak| (leak.fast_code, leak.slow_code));
            let delta = state
                .delta_bit_allocation
                .as_ref()
                .and_then(|value| value.coupling.as_ref());
            let fast_gain_code = fast_gain.coupling.ok_or(Eac3Error::FrameSizeOverflow)?;
            if frame.coupling_aht_in_use {
                let baps = high_efficiency_element_baps(
                    state.coupling_aht.as_ref(),
                    &information,
                    parameter_codes,
                    fast_gain_code,
                    snr.coarse_code,
                    snr.coupling_fine_code.ok_or(Eac3Error::FrameSizeOverflow)?,
                    fscod,
                    delta,
                    leaks,
                    zero_bap,
                )?;
                let _ = decode_aht_values(
                    bits,
                    &mut state.coupling_aht,
                    &baps,
                    &information.decoded,
                    block_index,
                )?;
            } else {
                let baps = cached_element_baps(
                    &mut bap_cache.coupling,
                    &information,
                    parameter_codes,
                    fast_gain_code,
                    snr.coarse_code,
                    snr.coupling_fine_code.ok_or(Eac3Error::FrameSizeOverflow)?,
                    fscod,
                    delta,
                    leaks,
                    zero_bap,
                )?;
                let (baps, _) = active_baps_and_exponents(&information, baps)?;
                if !consume_conventional_mantissas(
                    bits,
                    &mut grouping,
                    &baps,
                    &information,
                    MantissaElement::Coupling,
                    u8::try_from(channel).ok(),
                    block_index,
                    frame_bits,
                    malformed_mantissa_count,
                    first_mantissa_failure,
                )? {
                    return Ok(false);
                }
            }
            coupling_decoded = true;
        }
    }

    if !coupling_decoded {
        bap_cache.coupling = None;
    }
    if let Some(information) = state.lfe_exponents.clone() {
        let fast_gain_code = fast_gain.lfe.ok_or(Eac3Error::FrameSizeOverflow)?;
        if frame.lfe_aht_in_use {
            let baps = high_efficiency_element_baps(
                state.lfe_aht.as_ref(),
                &information,
                parameter_codes,
                fast_gain_code,
                snr.coarse_code,
                snr.lfe_fine_code.ok_or(Eac3Error::FrameSizeOverflow)?,
                fscod,
                None,
                None,
                zero_bap,
            )?;
            let _ = decode_aht_values(
                bits,
                &mut state.lfe_aht,
                &baps,
                &information.decoded,
                block_index,
            )?;
        } else {
            let baps = cached_element_baps(
                &mut bap_cache.lfe,
                &information,
                parameter_codes,
                fast_gain_code,
                snr.coarse_code,
                snr.lfe_fine_code.ok_or(Eac3Error::FrameSizeOverflow)?,
                fscod,
                None,
                None,
                zero_bap,
            )?;
            let (baps, _) = active_baps_and_exponents(&information, baps)?;
            if !consume_conventional_mantissas(
                bits,
                &mut grouping,
                &baps,
                &information,
                MantissaElement::Lfe,
                None,
                block_index,
                frame_bits,
                malformed_mantissa_count,
                first_mantissa_failure,
            )? {
                return Ok(false);
            }
        }
    }
    if state.lfe_exponents.is_none() {
        bap_cache.lfe = None;
    }
    Ok(true)
}

/// Walks each reachable `audblk` side-information prefix and its bounded
/// mantissa syntax without synthesizing PCM.
///
/// A block is reported through `callback` only after its prefix, including a
/// declared `skipfld`, has been reached. If a bounded mantissa code is outside
/// its normative domain, or the mantissa syntax is truncated, traversal stops
/// at that block and all later blocks remain explicitly unresolved. No failed
/// cursor is reused to claim carrier absence.
///
/// # Errors
/// Returns an error if the acquisition/frame or first block side-information
/// syntax cannot be proven within the declared syncframe boundary.
pub fn inspect_audio_block_carriers<F>(
    bytes: &[u8],
    mut callback: F,
) -> Result<AudioBlockCarrierReport, Eac3Error>
where
    F: FnMut(&AudioBlockCarrier),
{
    let mut frame = parse_audio_frame(bytes)?;
    if frame.bsi.header.stream_type == StreamType::LegacyIndependent {
        crate::validate_ac3_crc(bytes)?;
    }
    let frame_bytes = &bytes[..frame.bsi.header.frame_size];
    let mut bits = BitReader::new(frame_bytes);
    bits.take_bits(frame.audio_blocks_offset_bits)?;
    let mut state = AudioBlockState::new(usize::from(frame.full_bandwidth_channels));
    let mut bap_cache = ConventionalBapCacheBank::new(usize::from(frame.full_bandwidth_channels));
    let frame_bits = frame
        .bsi
        .header
        .frame_size
        .checked_mul(8)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let fscod = match frame.bsi.header.sample_rate {
        48_000 => 0,
        44_100 => 1,
        32_000 => 2,
        _ => return Err(Eac3Error::ReservedSampleRate),
    };
    let mut examined_blocks = 0_usize;
    let mut malformed_mantissa_count = 0_usize;
    let mut first_mantissa_failure = None;
    for block_index in 0..usize::from(frame.bsi.header.audio_blocks) {
        let prefix_start_offset_bits = frame_bits
            .checked_sub(bits.bits_remaining())
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let prefix = if frame.bsi.header.stream_type == StreamType::LegacyIndependent {
            parse_ac3_audio_block_prefix_reader(&mut bits, &mut frame, block_index, &mut state)
                .map_err(|source| Eac3Error::Ac3AudioBlock {
                    block: block_index,
                    source: Box::new(source),
                })?
        } else {
            parse_audio_block_prefix_reader(&mut bits, &frame, block_index, &mut state)?
        };
        let parameter_codes = state
            .bit_allocation_parameters
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let snr = state
            .snr_offsets
            .clone()
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let mut fine_codes = Vec::with_capacity(usize::from(frame.full_bandwidth_channels) + 2);
        if let Some(code) = snr.coupling_fine_code {
            fine_codes.push(code);
        }
        fine_codes.extend_from_slice(&snr.channel_fine_codes);
        if let Some(code) = snr.lfe_fine_code {
            fine_codes.push(code);
        }
        let zero_bap = snr_offsets_are_zero(snr.coarse_code, &fine_codes)?;
        callback(&AudioBlockCarrier {
            block_index,
            skip_field: prefix.skip_field,
            skip_field_start_offset_bits: prefix.skip_field_start_offset_bits,
            prefix_start_offset_bits,
            dynamic_range: state.dynamic_range,
            dynamic_range_2: state.dynamic_range_2,
            next_offset_bits: prefix.next_offset_bits,
        });
        examined_blocks += 1;
        if !consume_audio_block_mantissas(
            &mut bits,
            &frame,
            &mut state,
            &mut bap_cache,
            block_index,
            parameter_codes,
            &snr,
            fscod,
            zero_bap,
            frame_bits,
            &mut malformed_mantissa_count,
            &mut first_mantissa_failure,
        )? {
            break;
        }
    }
    Ok(AudioBlockCarrierReport {
        examined_blocks,
        unresolved_blocks: usize::from(frame.bsi.header.audio_blocks)
            .saturating_sub(examined_blocks),
        malformed_mantissa_count,
        first_mantissa_failure,
    })
}

/// Decodes the first audio block's bit allocation and mantissas.
///
/// This function starts at `AudioBlockPrefix::next_offset_bits`, computes the
/// normative BAP array for every active element, and then consumes mantissa
/// codewords in the syntax order: each full-bandwidth channel, one coupling
/// channel at the first participating channel, and finally LFE. AHT payloads
/// use the Annex E high-efficiency pointer, gain/VQ syntax, and six-block
/// inverse transform before exponent shifts.
///
/// `dither_values` is a deterministic caller-owned sequence used only for
/// channel dither flags. Values are consumed in channel/LFE syntax order.
///
/// # Errors
/// Returns a checked parser, bit-allocation, or mantissa error. A failure does
/// not expose a partially decoded block.
pub fn decode_first_audio_block(
    bytes: &[u8],
    dither_values: &[f64],
) -> Result<DecodedAudioBlock, Eac3Error> {
    decode_first_audio_block_with_policy(
        bytes,
        dither_values,
        InternalBasePolicy::DynamicRange(DynamicRangeControl::Line),
    )
}

/// Decodes the first block with an explicit internal-base policy.
pub fn decode_first_audio_block_with_policy(
    bytes: &[u8],
    dither_values: &[f64],
    policy: InternalBasePolicy,
) -> Result<DecodedAudioBlock, Eac3Error> {
    decode_audio_blocks_until(
        bytes,
        dither_values,
        1,
        policy,
        None,
        None,
        None,
        None,
        None,
    )?
    .into_iter()
    .next()
    .ok_or(Eac3Error::FrameSizeOverflow)
}

/// Decodes every audio block in one E-AC-3 syncframe.
///
/// State carried by the normative `reuse` syntax is maintained only within
/// this syncframe.  The returned blocks are committed atomically: a malformed
/// later block returns an error rather than exposing an earlier partial frame.
/// AHT element state is decoded once and reused across the six block outputs,
/// as required by clause E.1.2.4.
pub fn decode_audio_blocks(
    bytes: &[u8],
    dither_values: &[f64],
) -> Result<Vec<DecodedAudioBlock>, Eac3Error> {
    decode_audio_blocks_with_policy(
        bytes,
        dither_values,
        InternalBasePolicy::DynamicRange(DynamicRangeControl::Line),
    )
}

/// Decodes every block with an explicit internal-base policy.
pub fn decode_audio_blocks_with_policy(
    bytes: &[u8],
    dither_values: &[f64],
    policy: InternalBasePolicy,
) -> Result<Vec<DecodedAudioBlock>, Eac3Error> {
    decode_audio_blocks_until(
        bytes,
        dither_values,
        usize::MAX,
        policy,
        None,
        None,
        None,
        None,
        None,
    )
}

/// Decodes every audio block and records conventional mantissa stages.
///
/// This is a diagnostic-only opt-in. The trace is populated from the same
/// cursor and grouping state used by production decoding; the normal API does
/// not allocate it and no decoder state is exposed for mutation.
pub fn decode_audio_blocks_with_diagnostic_trace(
    bytes: &[u8],
    dither_values: &[f64],
    policy: InternalBasePolicy,
    trace: &mut Vec<MantissaElementTrace>,
) -> Result<Vec<DecodedAudioBlock>, Eac3Error> {
    decode_audio_blocks_until(
        bytes,
        dither_values,
        usize::MAX,
        policy,
        Some(trace),
        None,
        None,
        None,
        None,
    )
}

/// Diagnostic variant that accepts a frame already parsed by the caller.
/// This keeps inventory emission on the same parser traversal without a
/// second bitstream parse.
pub fn decode_audio_blocks_with_parsed_frame(
    bytes: &[u8],
    frame: &AudioFrameInformation,
    dither_values: &[f64],
    policy: InternalBasePolicy,
) -> Result<Vec<DecodedAudioBlock>, Eac3Error> {
    decode_audio_blocks_until(
        bytes,
        dither_values,
        usize::MAX,
        policy,
        None,
        Some(frame.clone()),
        None,
        None,
        None,
    )
}

/// Decodes one complete E-AC-3 syncframe and emits its full-bandwidth/LFE PCM.
///
/// The caller owns the [`AudioPcmSynthesizer`] so overlap history can continue
/// across syncframes. The state is not advanced when syntax or synthesis fails.
///
/// # Errors
/// Returns a checked E-AC-3 syntax, coefficient, dimension, or transform error.
pub fn decode_audio_frame_pcm(
    bytes: &[u8],
    dither_values: &[f64],
    synthesizer: &mut AudioPcmSynthesizer,
) -> Result<DecodedAudioPcm, Eac3Error> {
    decode_audio_frame_pcm_with_policy(
        bytes,
        dither_values,
        synthesizer,
        InternalBasePolicy::DynamicRange(DynamicRangeControl::Line),
    )
}

/// Decodes one syncframe with an explicit internal-base policy.
pub fn decode_audio_frame_pcm_with_policy(
    bytes: &[u8],
    dither_values: &[f64],
    synthesizer: &mut AudioPcmSynthesizer,
    policy: InternalBasePolicy,
) -> Result<DecodedAudioPcm, Eac3Error> {
    let blocks = decode_audio_blocks_with_policy(bytes, dither_values, policy)?;
    synthesizer.synthesize(&blocks)
}

pub(crate) fn decode_audio_frame_pcm_with_policy_override_and_timing(
    bytes: &[u8],
    dither_values: &[f64],
    synthesizer: &mut AudioPcmSynthesizer,
    policy: InternalBasePolicy,
    drc_override: Option<&DynamicRangeOverride>,
    paired_dither: Option<&mut PairedDitherBank>,
    mut timing: Option<&mut Eac3DecodeStageTiming>,
) -> Result<DecodedAudioPcm, Eac3Error> {
    let single_precision = paired_dither.is_some()
        && matches!(
            policy.dynamic_range_control(),
            DynamicRangeControl::Disabled
        );
    let blocks = decode_audio_blocks_until(
        bytes,
        dither_values,
        usize::MAX,
        policy,
        None,
        None,
        timing.as_deref_mut(),
        drc_override,
        paired_dither,
    )?;
    if synthesizer.single_precision != single_precision {
        synthesizer.reset();
        synthesizer.single_precision = single_precision;
    }
    synthesizer.synthesize_internal(&blocks, None, timing)
}

/// Stateful inverse-transform and overlap/add processor for E-AC-3 blocks.
///
/// The delay history is retained across calls so consecutive syncframes remain
/// TDAC-continuous. A failed call leaves both the histories and the channel
/// configuration unchanged.
#[derive(Clone, Debug, Default)]
pub struct AudioPcmSynthesizer {
    channel_delays: Vec<Vec<f64>>,
    single_precision: bool,
    lfe_delay: Vec<f64>,
    lfe_present: Option<bool>,
    previous_block_switch: Vec<bool>,
    previous_lfe_block_switch: bool,
}

/// Opt-in contribution trace for one full-band or LFE transform block.
///
/// The arrays are deliberately owned so a diagnostic sink can serialize them
/// after the decoder returns.  No production decode path allocates this
/// representation unless [`AudioPcmSynthesizer::synthesize_with_trace`] is
/// explicitly selected by the caller.
#[derive(Clone, Debug, PartialEq)]
pub struct TdacContribution {
    pub block_index: usize,
    pub channel_index: usize,
    pub lfe: bool,
    pub previous_block_switch: bool,
    pub block_switch: bool,
    pub pre_window_imdct: Vec<f64>,
    pub pre_window_imdct_head: Vec<f64>,
    pub pre_window_imdct_tail: Vec<f64>,
    pub window_coefficients_head: Vec<f64>,
    pub window_coefficients_tail: Vec<f64>,
    pub windowed_head: Vec<f64>,
    pub windowed_tail: Vec<f64>,
    pub carry_in: Vec<f64>,
    pub output_sum: Vec<f64>,
    pub output: Vec<f64>,
    pub carry_out: Vec<f64>,
}

impl AudioPcmSynthesizer {
    /// Creates a processor with zero overlap history.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all overlap history and channel configuration.
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Applies clauses 5.2.10-5.2.11 and 6.9 to one decoded block sequence.
    ///
    /// Each full-bandwidth channel uses its own `blksw[ch]` flag. The LFE
    /// channel has no block-switch flag in the syntax and therefore always
    /// uses the long transform; its seven decoded coefficients are zero-padded
    /// to the 256-bin transform input.
    ///
    /// # Errors
    /// Returns an error if blocks disagree about channel or LFE dimensions, if
    /// the sequence changes after initialization, or if a spectrum contains
    /// more than the 256 transform coefficients permitted by clause 6.9.
    pub fn synthesize(
        &mut self,
        blocks: &[DecodedAudioBlock],
    ) -> Result<DecodedAudioPcm, Eac3Error> {
        self.synthesize_internal(blocks, None, None)
    }

    /// Synthesizes blocks while sending a deterministic, read-only TDAC
    /// contribution to `sink` for every channel and block.
    ///
    /// This is a diagnostic API.  It does not alter transform, overlap, or
    /// commit semantics; the same staged state is committed only after all
    /// blocks succeed.  A sink cannot reset or replace decoder state.
    pub fn synthesize_with_trace(
        &mut self,
        blocks: &[DecodedAudioBlock],
        sink: &mut dyn FnMut(TdacContribution),
    ) -> Result<DecodedAudioPcm, Eac3Error> {
        self.synthesize_internal(blocks, Some(sink), None)
    }

    fn synthesize_internal(
        &mut self,
        blocks: &[DecodedAudioBlock],
        mut sink: Option<&mut dyn FnMut(TdacContribution)>,
        mut timing: Option<&mut Eac3DecodeStageTiming>,
    ) -> Result<DecodedAudioPcm, Eac3Error> {
        let Some(first) = blocks.first() else {
            return Ok(DecodedAudioPcm {
                channels: Vec::new(),
                lfe: self
                    .lfe_present
                    .filter(|present| *present)
                    .map(|_| Vec::new()),
            });
        };
        let channel_count = first.channel_mantissas.len();
        let lfe_present = first.lfe_mantissas.is_some();
        if !self.channel_delays.is_empty() && self.channel_delays.len() != channel_count {
            return Err(Eac3Error::InvalidAudioBlockChannelCount {
                expected: self.channel_delays.len(),
                actual: channel_count,
            });
        }
        if let Some(expected) = self.lfe_present {
            if expected != lfe_present {
                return Err(Eac3Error::InvalidAudioBlockLfePresence {
                    expected,
                    actual: lfe_present,
                });
            }
        }

        let allocation_start = timing.is_some().then(Instant::now);
        let mut channel_delays = if self.channel_delays.is_empty() {
            vec![vec![0.0; 256]; channel_count]
        } else {
            self.channel_delays.clone()
        };
        let mut previous_block_switch = if self.previous_block_switch.len() == channel_count {
            self.previous_block_switch.clone()
        } else {
            vec![false; channel_count]
        };
        let mut previous_lfe_block_switch = self.previous_lfe_block_switch;
        let mut lfe_delay = if lfe_present {
            if self.lfe_delay.is_empty() {
                vec![0.0; 256]
            } else {
                self.lfe_delay.clone()
            }
        } else {
            Vec::new()
        };
        let mut channels = vec![Vec::with_capacity(blocks.len() * 256); channel_count];
        let mut lfe = lfe_present.then(|| Vec::with_capacity(blocks.len() * 256));
        if let (Some(timing), Some(start)) = (timing.as_deref_mut(), allocation_start) {
            timing.allocation_and_copy += start.elapsed();
        }

        for block in blocks {
            if block.channel_mantissas.len() != channel_count {
                return Err(Eac3Error::InvalidAudioBlockChannelCount {
                    expected: channel_count,
                    actual: block.channel_mantissas.len(),
                });
            }
            if block.prefix.block_switch.len() != channel_count {
                return Err(Eac3Error::InvalidAudioBlockSwitchCount {
                    expected: channel_count,
                    actual: block.prefix.block_switch.len(),
                });
            }
            if block.lfe_mantissas.is_some() != lfe_present {
                return Err(Eac3Error::InvalidAudioBlockLfePresence {
                    expected: lfe_present,
                    actual: block.lfe_mantissas.is_some(),
                });
            }

            for channel in 0..channel_count {
                if let Some(timing) = timing.as_deref_mut() {
                    if block.prefix.block_switch[channel] {
                        timing.short_transforms += 1;
                    } else {
                        timing.long_transforms += 1;
                    }
                }
                let coefficients =
                    padded_transform_coefficients(&block.channel_mantissas[channel])?;
                if let Some(sink) = sink.as_deref_mut() {
                    let transform = Eac3DecodeStageTiming::measure(
                        timing.as_deref_mut(),
                        |timing| &mut timing.inverse_transform,
                        || {
                            inverse_transform_with_trace(
                                &coefficients,
                                block.prefix.block_switch[channel],
                            )
                        },
                    )?;
                    let overlap = Eac3DecodeStageTiming::measure(
                        timing.as_deref_mut(),
                        |timing| &mut timing.window_and_overlap_add,
                        || {
                            overlap_add_with_trace(
                                &transform.windowed,
                                &mut channel_delays[channel],
                            )
                        },
                    )?;
                    let assembly_start = timing.is_some().then(Instant::now);
                    channels[channel].extend_from_slice(&overlap.output);
                    if let (Some(timing), Some(start)) = (timing.as_deref_mut(), assembly_start) {
                        timing.pcm_assembly += start.elapsed();
                    }
                    sink(TdacContribution {
                        block_index: block.block_index,
                        channel_index: channel,
                        lfe: false,
                        previous_block_switch: previous_block_switch[channel],
                        block_switch: transform.block_switch,
                        pre_window_imdct: transform.pre_window.clone(),
                        pre_window_imdct_head: overlap_head(&transform.pre_window),
                        pre_window_imdct_tail: overlap_tail(&transform.pre_window),
                        window_coefficients_head: overlap_head(&transform.window_coefficients),
                        window_coefficients_tail: overlap_tail(&transform.window_coefficients),
                        windowed_head: overlap.current_head,
                        windowed_tail: overlap.carry_out.clone(),
                        carry_in: overlap.carry_in,
                        output_sum: overlap.output_sum,
                        output: overlap.output,
                        carry_out: overlap.carry_out,
                    });
                } else if self.single_precision {
                    let pcm = Eac3DecodeStageTiming::measure(
                        timing.as_deref_mut(),
                        |timing| &mut timing.inverse_transform,
                        || {
                            Ok::<_, Eac3Error>(crate::single_precision_transform::synthesize(
                                &coefficients,
                                &mut channel_delays[channel],
                                block.prefix.block_switch[channel],
                                false,
                            ))
                        },
                    )?;
                    channels[channel].extend_from_slice(&pcm);
                } else {
                    let windowed = Eac3DecodeStageTiming::measure(
                        timing.as_deref_mut(),
                        |timing| &mut timing.inverse_transform,
                        || inverse_transform(&coefficients, block.prefix.block_switch[channel]),
                    )?;
                    let pcm = Eac3DecodeStageTiming::measure(
                        timing.as_deref_mut(),
                        |timing| &mut timing.window_and_overlap_add,
                        || overlap_add(&windowed, &mut channel_delays[channel]),
                    )?;
                    let assembly_start = timing.is_some().then(Instant::now);
                    channels[channel].extend_from_slice(&pcm);
                    if let (Some(timing), Some(start)) = (timing.as_deref_mut(), assembly_start) {
                        timing.pcm_assembly += start.elapsed();
                    }
                }
                previous_block_switch[channel] = block.prefix.block_switch[channel];
            }

            if let (Some(lfe_output), Some(lfe_coefficients)) = (&mut lfe, &block.lfe_mantissas) {
                if let Some(timing) = timing.as_deref_mut() {
                    timing.long_transforms += 1;
                }
                let coefficients = padded_transform_coefficients(lfe_coefficients)?;
                if let Some(sink) = sink.as_deref_mut() {
                    let transform = Eac3DecodeStageTiming::measure(
                        timing.as_deref_mut(),
                        |timing| &mut timing.inverse_transform,
                        || inverse_transform_with_trace(&coefficients, false),
                    )?;
                    let overlap = Eac3DecodeStageTiming::measure(
                        timing.as_deref_mut(),
                        |timing| &mut timing.window_and_overlap_add,
                        || overlap_add_with_trace(&transform.windowed, &mut lfe_delay),
                    )?;
                    let assembly_start = timing.is_some().then(Instant::now);
                    lfe_output.extend_from_slice(&overlap.output);
                    if let (Some(timing), Some(start)) = (timing.as_deref_mut(), assembly_start) {
                        timing.pcm_assembly += start.elapsed();
                    }
                    sink(TdacContribution {
                        block_index: block.block_index,
                        channel_index: 0,
                        lfe: true,
                        previous_block_switch: previous_lfe_block_switch,
                        block_switch: false,
                        pre_window_imdct: transform.pre_window.clone(),
                        pre_window_imdct_head: overlap_head(&transform.pre_window),
                        pre_window_imdct_tail: overlap_tail(&transform.pre_window),
                        window_coefficients_head: overlap_head(&transform.window_coefficients),
                        window_coefficients_tail: overlap_tail(&transform.window_coefficients),
                        windowed_head: overlap.current_head,
                        windowed_tail: overlap.carry_out.clone(),
                        carry_in: overlap.carry_in,
                        output_sum: overlap.output_sum,
                        output: overlap.output,
                        carry_out: overlap.carry_out,
                    });
                } else if self.single_precision {
                    let pcm = Eac3DecodeStageTiming::measure(
                        timing.as_deref_mut(),
                        |timing| &mut timing.inverse_transform,
                        || {
                            Ok::<_, Eac3Error>(crate::single_precision_transform::synthesize(
                                &coefficients,
                                &mut lfe_delay,
                                false,
                                true,
                            ))
                        },
                    )?;
                    lfe_output.extend_from_slice(&pcm);
                } else {
                    let windowed = Eac3DecodeStageTiming::measure(
                        timing.as_deref_mut(),
                        |timing| &mut timing.inverse_transform,
                        || inverse_transform(&coefficients, false),
                    )?;
                    let pcm = Eac3DecodeStageTiming::measure(
                        timing.as_deref_mut(),
                        |timing| &mut timing.window_and_overlap_add,
                        || overlap_add(&windowed, &mut lfe_delay),
                    )?;
                    let assembly_start = timing.is_some().then(Instant::now);
                    lfe_output.extend_from_slice(&pcm);
                    if let (Some(timing), Some(start)) = (timing.as_deref_mut(), assembly_start) {
                        timing.pcm_assembly += start.elapsed();
                    }
                }
                previous_lfe_block_switch = false;
            }
        }

        let commit_start = timing.is_some().then(Instant::now);
        self.channel_delays = channel_delays;
        self.lfe_delay = lfe_delay;
        self.lfe_present = Some(lfe_present);
        self.previous_block_switch = previous_block_switch;
        self.previous_lfe_block_switch = previous_lfe_block_switch;
        if let (Some(timing), Some(start)) = (timing, commit_start) {
            timing.decoder_state_commit += start.elapsed();
        }
        Ok(DecodedAudioPcm { channels, lfe })
    }
}

fn overlap_head(values: &[f64]) -> Vec<f64> {
    values[..256].to_vec()
}

fn overlap_tail(values: &[f64]) -> Vec<f64> {
    values[256..512].to_vec()
}

/// Applies the inverse transform and overlap/add stages to one block sequence
/// with a fresh zero delay history.
///
/// # Errors
/// Returns the same checked dimension and coefficient errors as
/// [`AudioPcmSynthesizer::synthesize`].
pub fn synthesize_audio_blocks(blocks: &[DecodedAudioBlock]) -> Result<DecodedAudioPcm, Eac3Error> {
    AudioPcmSynthesizer::new().synthesize(blocks)
}

fn padded_transform_coefficients(coefficients: &[f64]) -> Result<[f64; 256], Eac3Error> {
    if coefficients.len() > 256 {
        return Err(Eac3Error::InvalidTransformCoefficientLength {
            expected: 256,
            actual: coefficients.len(),
        });
    }
    let mut padded = [0.0; 256];
    padded[..coefficients.len()].copy_from_slice(coefficients);
    Ok(padded)
}

fn decode_audio_blocks_until(
    bytes: &[u8],
    dither_values: &[f64],
    max_blocks: usize,
    policy: InternalBasePolicy,
    mut trace_sink: Option<&mut Vec<MantissaElementTrace>>,
    preparsed_frame: Option<AudioFrameInformation>,
    mut timing: Option<&mut Eac3DecodeStageTiming>,
    drc_override: Option<&DynamicRangeOverride>,
    mut paired_dither: Option<&mut PairedDitherBank>,
) -> Result<Vec<DecodedAudioBlock>, Eac3Error> {
    let mut frame = match preparsed_frame {
        Some(frame) => frame,
        None => Eac3DecodeStageTiming::measure(
            timing.as_deref_mut(),
            |timing| &mut timing.syncframe_and_header_parsing,
            || parse_audio_frame(bytes),
        )?,
    };
    if frame.bsi.header.stream_type == StreamType::LegacyIndependent {
        crate::validate_ac3_crc(bytes)?;
    }
    let frame_bytes = &bytes[..frame.bsi.header.frame_size];
    let fscod = match frame.bsi.header.sample_rate {
        48_000 => 0,
        44_100 => 1,
        32_000 => 2,
        _ => return Err(Eac3Error::ReservedSampleRate),
    };

    let mut bits = BitReader::new(frame_bytes);
    let _ = bits.take_bits(frame.audio_blocks_offset_bits)?;
    let mut dither_index = 0_usize;
    let frame_bits = frame
        .bsi
        .header
        .frame_size
        .checked_mul(8)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let allocation_start = timing.is_some().then(Instant::now);
    let mut state = AudioBlockState::new(usize::from(frame.full_bandwidth_channels));
    let mut bap_cache = ConventionalBapCacheBank::new(usize::from(frame.full_bandwidth_channels));
    let block_count = usize::from(frame.bsi.header.audio_blocks).min(max_blocks);
    let mut blocks = Vec::with_capacity(block_count);
    if let Some(timing) = timing.as_deref_mut() {
        timing.syncframes += 1;
        timing.audio_blocks += u64::try_from(block_count).unwrap_or(u64::MAX);
        timing.full_bandwidth_channel_blocks += u64::from(frame.full_bandwidth_channels)
            * u64::try_from(block_count).unwrap_or(u64::MAX);
        if frame.bsi.lfe_on {
            timing.lfe_blocks += u64::try_from(block_count).unwrap_or(u64::MAX);
        }
    }
    if let (Some(timing), Some(start)) = (timing.as_deref_mut(), allocation_start) {
        timing.allocation_and_copy += start.elapsed();
    }
    for block_index in 0..block_count {
        let block_start_offset_bits = frame_bits
            .checked_sub(bits.bits_remaining())
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let prefix = Eac3DecodeStageTiming::measure(
            timing.as_deref_mut(),
            |timing| &mut timing.audio_block_syntax_and_exponents,
            || {
                if frame.bsi.header.stream_type == StreamType::LegacyIndependent {
                    parse_ac3_audio_block_prefix_reader(
                        &mut bits,
                        &mut frame,
                        block_index,
                        &mut state,
                    )
                    .map_err(|source| Eac3Error::Ac3AudioBlock {
                        block: block_index,
                        source: Box::new(source),
                    })
                } else {
                    parse_audio_block_prefix_reader(&mut bits, &frame, block_index, &mut state)
                }
            },
        )?;
        if let Some(timing) = timing.as_deref_mut() {
            timing.coupling_blocks += u64::from(prefix.coupling.is_some());
            timing.spx_blocks += u64::from(prefix.spectral_extension.is_some());
        }
        let allocation_start = timing.is_some().then(Instant::now);
        let parameter_codes = state
            .bit_allocation_parameters
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let snr = state
            .snr_offsets
            .clone()
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let fast_gain = state
            .fast_gain_codes
            .clone()
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let mut fine_codes = Vec::with_capacity(frame.full_bandwidth_channels as usize + 2);
        if let Some(code) = snr.coupling_fine_code {
            fine_codes.push(code);
        }
        fine_codes.extend_from_slice(&snr.channel_fine_codes);
        if let Some(code) = snr.lfe_fine_code {
            fine_codes.push(code);
        }
        if let (Some(timing), Some(start)) = (timing.as_deref_mut(), allocation_start) {
            timing.allocation_and_copy += start.elapsed();
        }
        let zero_bap = snr_offsets_are_zero(snr.coarse_code, &fine_codes)?;
        let mut grouping = MantissaGroupingState::default();
        let channel_block = decode_channel_mantissas(
            &mut bits,
            &frame,
            &prefix,
            &mut state,
            &mut bap_cache,
            block_index,
            parameter_codes,
            &snr,
            fscod,
            dither_values,
            &mut dither_index,
            paired_dither.as_deref_mut(),
            zero_bap,
            frame_bits,
            block_start_offset_bits,
            &mut grouping,
            trace_sink.as_deref_mut(),
            timing.as_deref_mut(),
        )?;
        let tools_start = timing.is_some().then(Instant::now);
        let channel_mantissas = if frame.bsi.audio_coding_mode == 2 {
            rematrix_channels(
                &channel_block.channel_mantissas,
                &prefix.rematrix_flags,
                prefix.coupling.as_ref(),
                prefix.spectral_extension.as_ref(),
            )?
        } else {
            channel_block.channel_mantissas.clone()
        };
        let channel_mantissas = channel_mantissas;
        let primary_code = drc_override
            .and_then(|override_value| override_value.primary.get(block_index).copied())
            .or(state.dynamic_range);
        let secondary_code = drc_override
            .and_then(|override_value| override_value.secondary.get(block_index).copied())
            .or(state.dynamic_range_2);
        let primary_compr = drc_override
            .and_then(|override_value| override_value.compr)
            .or(frame.bsi.compr);
        let secondary_compr = drc_override
            .and_then(|override_value| override_value.compr_2)
            .or(frame.bsi.compr_2);
        let control = policy.dynamic_range_control();
        let primary_gain = effective_dynamic_range_gain(control, primary_code, primary_compr);
        let secondary_gain = effective_dynamic_range_gain(control, secondary_code, secondary_compr);
        let channel_gains = if frame.bsi.audio_coding_mode == 0 {
            vec![primary_gain, secondary_gain]
        } else {
            vec![primary_gain; channel_mantissas.len()]
        };
        let mut channel_mantissas = apply_dynamic_range_gains(&channel_mantissas, &channel_gains)?;
        let coupling_mantissas = channel_block
            .coupling_mantissas
            .as_deref()
            .map(|mantissas| apply_dynamic_range_gains(&[mantissas.to_vec()], &[primary_gain]))
            .transpose()?
            .map(|mut values| values.pop().ok_or(Eac3Error::FrameSizeOverflow))
            .transpose()?;
        let enhanced_coupling = match prefix.coupling.as_ref() {
            Some(CouplingInformation::Enhanced(info)) => coupling_mantissas
                .as_deref()
                .map(|mantissas| reconstruct_enhanced_coupling(info, mantissas))
                .transpose()?,
            _ => None,
        };
        if let Some(coupling) = prefix.coupling.as_ref() {
            channel_mantissas = match (coupling, coupling_mantissas.as_deref()) {
                (CouplingInformation::Standard(info), Some(mantissas)) => {
                    reconstruct_standard_coupling(info, mantissas, &channel_mantissas)?
                }
                (CouplingInformation::Enhanced(_), _) => {
                    merge_enhanced_coupling(&channel_mantissas, enhanced_coupling.as_ref())?
                }
                (_, None) => channel_mantissas,
            };
        }
        apply_spectral_extension(
            &mut channel_mantissas,
            prefix.spectral_extension.as_ref(),
            &frame.spx_attenuation_codes,
            &mut state.spx_noise_seed,
        )?;
        if let (Some(timing), Some(start)) = (timing.as_deref_mut(), tools_start) {
            timing.coupling_rematrix_and_spx += start.elapsed();
        }
        let (lfe_bap, lfe_mantissas, lfe_aht) = decode_lfe_mantissas(
            &mut bits,
            &frame,
            &mut state,
            &mut bap_cache.lfe,
            block_index,
            parameter_codes,
            &snr,
            &fast_gain,
            fscod,
            zero_bap,
            frame_bits,
            frame.lfe_aht_in_use,
            block_start_offset_bits,
            &mut grouping,
            trace_sink.as_deref_mut(),
            timing.as_deref_mut(),
            paired_dither.is_some(),
        )?;
        let tools_start = timing.is_some().then(Instant::now);
        let lfe_mantissas = lfe_mantissas
            .as_deref()
            .map(|mantissas| apply_dynamic_range_gains(&[mantissas.to_vec()], &[primary_gain]))
            .transpose()?
            .map(|mut values| values.pop().ok_or(Eac3Error::FrameSizeOverflow))
            .transpose()?;
        if let (Some(timing), Some(start)) = (timing.as_deref_mut(), tools_start) {
            timing.coupling_rematrix_and_spx += start.elapsed();
        }
        let mantissa_end_offset_bits = frame_bits
            .checked_sub(bits.bits_remaining())
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let assembly_start = timing.is_some().then(Instant::now);
        blocks.push(DecodedAudioBlock {
            block_index,
            prefix,
            channel_baps: channel_block.channel_baps,
            channel_mantissas,
            coupling_bap: channel_block.coupling_bap,
            coupling_mantissas,
            enhanced_coupling,
            lfe_bap,
            lfe_mantissas,
            channel_aht: channel_block.channel_aht,
            coupling_aht: channel_block.coupling_aht,
            lfe_aht,
            mantissa_end_offset_bits,
        });
        if let (Some(timing), Some(start)) = (timing.as_deref_mut(), assembly_start) {
            timing.pcm_assembly += start.elapsed();
        }
    }
    Ok(blocks)
}

// One successful conventional allocation per spectral element, scoped to a
// single syncframe and traversal. Keep this outside AudioBlockState: its
// previous-prefix snapshot is cloned during syntax inheritance. AHT already
// owns a distinct first-block allocation and does not use this cache.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct ConventionalBapControls {
    start: usize,
    end: usize,
    parameter_codes: BitAllocationParameters,
    fast_gain_code: u8,
    coarse_snr_code: u8,
    fine_snr_code: u8,
    fscod: u8,
    coupling_leaks: Option<(u8, u8)>,
}

struct CachedConventionalBap {
    controls: ConventionalBapControls,
    decoded_exponents: Vec<u8>,
    delta: Option<DeltaBitAllocationElement>,
    baps: Vec<u8>,
}

struct ConventionalBapCacheBank {
    channels: Vec<Option<CachedConventionalBap>>,
    coupling: Option<CachedConventionalBap>,
    lfe: Option<CachedConventionalBap>,
}

impl ConventionalBapCacheBank {
    fn new(channels: usize) -> Self {
        Self {
            channels: std::iter::repeat_with(|| None).take(channels).collect(),
            coupling: None,
            lfe: None,
        }
    }
}

#[allow(clippy::too_many_arguments)] // Mirrors the complete normative allocation inputs.
fn cached_element_baps(
    cache: &mut Option<CachedConventionalBap>,
    information: &ExponentInformation,
    parameter_codes: BitAllocationParameters,
    fast_gain_code: u8,
    coarse_snr_code: u8,
    fine_snr_code: u8,
    fscod: u8,
    delta: Option<&DeltaBitAllocationElement>,
    coupling_leaks: Option<(u8, u8)>,
    zero_bap: bool,
) -> Result<Vec<u8>, Eac3Error> {
    // The all-zero SNR path is already cheap; preserve its exact validation
    // order and don't retain or reuse a previous nonzero allocation across it.
    if zero_bap {
        *cache = None;
        return element_baps(
            information,
            parameter_codes,
            fast_gain_code,
            coarse_snr_code,
            fine_snr_code,
            fscod,
            delta,
            coupling_leaks,
            true,
        );
    }
    let controls = ConventionalBapControls {
        start: information.start_mantissa,
        end: information.end_mantissa,
        parameter_codes,
        fast_gain_code,
        coarse_snr_code,
        fine_snr_code,
        fscod,
        coupling_leaks,
    };
    if let Some(previous) = cache.as_ref()
        && previous.controls == controls
        && previous.decoded_exponents == information.decoded
        && previous.delta.as_ref() == delta
    {
        // All inputs to the pure normative BAP computation are identical to
        // a prior successful call. No fingerprint collisions, no assumptions
        // about exponents being transmitted/reused. The owned block output
        // still receives its own array; all mantissa reads are unchanged.
        return Ok(previous.baps.clone());
    }
    let baps = element_baps(
        information,
        parameter_codes,
        fast_gain_code,
        coarse_snr_code,
        fine_snr_code,
        fscod,
        delta,
        coupling_leaks,
        false,
    )?;
    // Failed allocation never initializes or overwrites a cache entry.
    if let Some(previous) = cache.as_mut() {
        previous.controls = controls;
        previous.decoded_exponents.clone_from(&information.decoded);
        previous.delta = delta.cloned();
        previous.baps.clone_from(&baps);
    } else {
        *cache = Some(CachedConventionalBap {
            controls,
            decoded_exponents: information.decoded.clone(),
            delta: delta.cloned(),
            baps: baps.clone(),
        });
    }
    Ok(baps)
}

fn element_baps(
    information: &ExponentInformation,
    parameter_codes: BitAllocationParameters,
    fast_gain_code: u8,
    coarse_snr_code: u8,
    fine_snr_code: u8,
    fscod: u8,
    delta: Option<&DeltaBitAllocationElement>,
    coupling_leaks: Option<(u8, u8)>,
    zero_bap: bool,
) -> Result<Vec<u8>, Eac3Error> {
    let exponents = full_exponents(information)?;
    if zero_bap {
        return Ok(vec![0; information.end_mantissa]);
    }
    compute_element_bap(
        &exponents,
        information.start_mantissa,
        information.end_mantissa,
        parameter_codes,
        fast_gain_code,
        coarse_snr_code,
        fine_snr_code,
        fscod,
        delta,
        coupling_leaks,
    )
}

fn apply_spectral_extension(
    channels: &mut [Vec<f64>],
    information: Option<&SpectralExtensionInformation>,
    attenuation_codes: &[Option<u8>],
    noise_seed: &mut u32,
) -> Result<(), Eac3Error> {
    let Some(information) = information else {
        return Ok(());
    };
    if information.channel_in_use.len() != channels.len()
        || attenuation_codes.len() != channels.len()
        || information.coordinates.len() != channels.len()
    {
        return Err(Eac3Error::InvalidSpectralExtensionCoordinateDimensions {
            expected: channels.len(),
            actual: information.channel_in_use.len(),
        });
    }
    let begin = *SPX_SUBBAND_MANTISSA
        .get(usize::from(information.begin_subband))
        .ok_or(Eac3Error::InvalidSpectralExtensionRange {
            begin: information.begin_subband,
            end: information.end_subband,
        })?;
    let end = *SPX_SUBBAND_MANTISSA
        .get(usize::from(information.end_subband))
        .ok_or(Eac3Error::InvalidSpectralExtensionRange {
            begin: information.begin_subband,
            end: information.end_subband,
        })?;
    let noise_count = end.checked_sub(begin).ok_or(Eac3Error::FrameSizeOverflow)?;
    // The bounded syntax fixture includes a zero-width synthetic copy region
    // (spxstrtf == spxbegf). Annex E's translation loop has no source
    // coefficient in that malformed case; preserve parsed low-frequency data
    // until a conformance vector with a non-empty region is available.
    if usize::from(information.start_copy_frequency_code) >= usize::from(information.begin_subband)
    {
        return Ok(());
    }
    for channel in 0..channels.len() {
        if !information.channel_in_use[channel] {
            continue;
        }
        let coordinates = information.coordinates[channel]
            .as_ref()
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let noise = spectral_extension_noise(noise_seed, noise_count);
        channels[channel] = synthesize_spectral_extension(
            &channels[channel],
            information,
            coordinates,
            attenuation_codes[channel],
            &noise,
        )?;
    }
    Ok(())
}

fn merge_enhanced_coupling(
    channels: &[Vec<f64>],
    reconstruction: Option<&EnhancedCouplingReconstruction>,
) -> Result<Vec<Vec<f64>>, Eac3Error> {
    let Some(reconstruction) = reconstruction else {
        return Ok(channels.to_vec());
    };
    if reconstruction.channels.len() != channels.len()
        || reconstruction.begin_mantissa > reconstruction.end_mantissa
        || reconstruction.end_mantissa > 256
    {
        return Err(Eac3Error::InvalidCouplingCoordinateDimensions {
            expected: channels.len(),
            actual: reconstruction.channels.len(),
        });
    }
    let region_len = reconstruction
        .end_mantissa
        .checked_sub(reconstruction.begin_mantissa)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let mut output = Vec::with_capacity(channels.len());
    for (channel, source) in channels.iter().enumerate() {
        if source.len() > 256 {
            return Err(Eac3Error::InvalidCouplingCoordinateDimensions {
                expected: 256,
                actual: source.len(),
            });
        }
        if source.iter().any(|value| !value.is_finite()) {
            return Err(Eac3Error::NonFiniteCouplingCoefficient);
        }
        let mut expanded = vec![0.0; 256];
        expanded[..source.len()].copy_from_slice(source);
        if let Some(region) = reconstruction.channels[channel].as_ref() {
            if region.len() != region_len {
                return Err(Eac3Error::InvalidCouplingCoordinateDimensions {
                    expected: region_len,
                    actual: region.len(),
                });
            }
            expanded[reconstruction.begin_mantissa..reconstruction.end_mantissa]
                .copy_from_slice(region);
        }
        output.push(expanded);
    }
    Ok(output)
}

fn spectral_extension_noise(seed: &mut u32, count: usize) -> Vec<f64> {
    let scale = 3.0_f64.sqrt();
    (0..count)
        .map(|_| {
            *seed ^= seed.wrapping_shl(13);
            *seed ^= seed.wrapping_shr(17);
            *seed ^= seed.wrapping_shl(5);
            let unit = f64::from(*seed) / f64::from(u32::MAX);
            (2.0 * unit - 1.0) * scale
        })
        .collect()
}

fn full_exponents(information: &ExponentInformation) -> Result<Vec<u8>, Eac3Error> {
    if information.start_mantissa > information.end_mantissa
        || information.decoded.len()
            != information
                .end_mantissa
                .saturating_sub(information.start_mantissa)
    {
        return Err(Eac3Error::MantissaExponentLengthMismatch {
            baps: information
                .end_mantissa
                .saturating_sub(information.start_mantissa),
            exponents: information.decoded.len(),
        });
    }
    let mut exponents = vec![0_u8; information.end_mantissa];
    exponents[information.start_mantissa..information.end_mantissa]
        .copy_from_slice(&information.decoded);
    Ok(exponents)
}

fn active_baps_and_exponents(
    information: &ExponentInformation,
    baps: Vec<u8>,
) -> Result<(Vec<u8>, Vec<u8>), Eac3Error> {
    let start = information.start_mantissa;
    let end = information.end_mantissa;
    let active_baps = baps
        .get(start..end)
        .ok_or(Eac3Error::MantissaExponentLengthMismatch {
            baps: baps.len(),
            exponents: end.saturating_sub(start),
        })?
        .to_vec();
    Ok((active_baps, information.decoded.clone()))
}

fn high_efficiency_element_baps(
    retained: Option<&AhtElementState>,
    information: &ExponentInformation,
    parameter_codes: BitAllocationParameters,
    fast_gain_code: u8,
    coarse_snr_code: u8,
    fine_snr_code: u8,
    fscod: u8,
    delta: Option<&DeltaBitAllocationElement>,
    coupling_leaks: Option<(u8, u8)>,
    zero_bap: bool,
) -> Result<Vec<u8>, Eac3Error> {
    // All six AHT coefficients were unpacked using the first block's allocation.
    // Later allocation changes can affect other elements without changing it.
    if let Some(retained) = retained {
        return Ok(retained.hebaps.clone());
    }
    let exponents = full_exponents(information)?;
    let baps = if zero_bap {
        vec![0; information.end_mantissa]
    } else {
        compute_high_efficiency_element_bap(
            &exponents,
            information.start_mantissa,
            information.end_mantissa,
            parameter_codes,
            fast_gain_code,
            coarse_snr_code,
            fine_snr_code,
            fscod,
            delta,
            coupling_leaks,
        )?
    };
    active_baps_and_exponents(information, baps).map(|(baps, _)| baps)
}

fn decode_aht_values(
    bits: &mut BitReader<'_>,
    state: &mut Option<AhtElementState>,
    hebaps: &[u8],
    exponents: &[u8],
    block_index: usize,
) -> Result<(Vec<f64>, Option<AhtQuantizationInformation>), Eac3Error> {
    let metadata = if state.is_none() {
        let mode = read_u8(bits, 2)?;
        let decoded = decode_aht_element_mantissas_with_information(bits, hebaps, mode)?;
        let coefficients = inverse_aht_dct(&decoded.values)?;
        let information = AhtQuantizationInformation {
            mode,
            gain_words: decoded.gain_words,
            gains: decoded.gains,
            hebaps: hebaps.to_vec(),
        };
        *state = Some(AhtElementState {
            hebaps: information.hebaps.clone(),
            coefficients,
        });
        Some(information)
    } else {
        None
    };
    let element = state.as_ref().ok_or(Eac3Error::FrameSizeOverflow)?;
    if element.coefficients.len() != exponents.len() {
        return Err(Eac3Error::MantissaExponentLengthMismatch {
            baps: element.coefficients.len(),
            exponents: exponents.len(),
        });
    }
    let mut values = Vec::with_capacity(exponents.len());
    for (coefficient, exponent) in element.coefficients.iter().zip(exponents) {
        let value = *coefficient
            .get(block_index)
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        values.push(shift_mantissa(value, *exponent)?);
    }
    Ok((values, metadata))
}

fn round_symmetric_mantissas(values: &mut [f64], baps: &[u8], exponents: &[u8]) {
    for ((value, &bap), &exponent) in values.iter_mut().zip(baps).zip(exponents) {
        if (1..=5).contains(&bap) {
            let scale = 32768.0 * 2.0_f64.powi(i32::from(exponent));
            *value = (*value * scale).round() / scale;
        }
    }
}

fn decode_element_mantissas(
    bits: &mut BitReader<'_>,
    baps: &[u8],
    exponents: &[u8],
    dither: bool,
    dither_values: &[f64],
    dither_index: &mut usize,
    grouping: &mut MantissaGroupingState,
    trace: Option<&mut MantissaDecodeTrace>,
) -> Result<Vec<f64>, Eac3Error> {
    let dither_flags = vec![dither; baps.len()];
    let needed = if dither {
        baps.iter().filter(|bap| **bap == 0).count()
    } else {
        0
    };
    let end = dither_index
        .checked_add(needed)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let values = dither_values
        .get(*dither_index..end)
        .ok_or(Eac3Error::MissingDitherValue {
            index: *dither_index,
        })?;
    let decoded = decode_mantissas_with_state_and_trace(
        bits,
        baps,
        exponents,
        &dither_flags,
        values,
        grouping,
        trace,
    )?;
    *dither_index = end;
    Ok(decoded)
}

fn mantissa_error_context(
    error: Eac3Error,
    bits: &BitReader<'_>,
    frame_bits: usize,
    block: usize,
    element: MantissaElement,
    channel: Option<u8>,
    features: MantissaFeatureState,
    input: MantissaDiagnosticInput<'_>,
) -> Eac3Error {
    let (bap, actual, grouped) = match error {
        Eac3Error::InvalidMantissaCode { bap, actual } => (bap, actual, false),
        Eac3Error::InvalidMantissaGroupCode { bap, actual } => (bap, actual, true),
        other => return other,
    };
    let Ok(quantizer) = mantissa_quantizer(bap) else {
        return error;
    };
    let bit_width = quantizer.group_bits;
    let bit_offset_bits = frame_bits
        .saturating_sub(bits.bits_remaining())
        .saturating_sub(usize::from(bit_width));
    let Some((local_bin_index, group_position)) = mantissa_position(
        input.baps,
        input.mantissa_start_offset_bits,
        bit_offset_bits,
        input.grouping_state,
    ) else {
        return error;
    };
    let bin_index = input
        .information
        .start_mantissa
        .saturating_add(local_bin_index);
    let exponent = input.exponents.get(local_bin_index).copied().unwrap_or(0);
    let (psd, mask) = allocation_diagnostic(input, bin_index);
    Eac3Error::InvalidMantissaDiagnostic {
        element,
        channel,
        block,
        bap,
        actual,
        bit_width,
        bit_offset_bits,
        grouped,
        spx_active: features.spx_active,
        coupling_active: features.coupling_active,
        enhanced_coupling_active: features.enhanced_coupling_active,
        rematrix_active: features.rematrix_active,
        aht_active: features.aht_active,
        bin_index,
        exponent,
        psd,
        mask,
        quantizer_levels: quantizer.levels,
        quantizer_group_size: quantizer.group_size,
        quantizer_group_bits: quantizer.group_bits,
        quantizer_symmetric: quantizer.symmetric,
        group_position,
        dither: input.dither,
        block_switch: input.block_switch,
        exponent_strategy: input.information.strategy,
        exponent_reused: input.exponent_reused,
        block_start_offset_bits: input.block_start_offset_bits,
        element_start_offset_bits: input.mantissa_start_offset_bits,
    }
}

fn channel_uses_coupling(coupling: Option<&CouplingInformation>, channel: usize) -> bool {
    match coupling {
        Some(CouplingInformation::Standard(info)) => info.channel_in_use[channel],
        Some(CouplingInformation::Enhanced(info)) => info.channel_in_use[channel],
        None => false,
    }
}

struct ChannelMantissaBlock {
    channel_baps: Vec<Vec<u8>>,
    channel_mantissas: Vec<Vec<f64>>,
    channel_aht: Vec<Option<AhtQuantizationInformation>>,
    coupling_bap: Option<Vec<u8>>,
    coupling_mantissas: Option<Vec<f64>>,
    coupling_aht: Option<AhtQuantizationInformation>,
}

#[derive(Clone, Debug)]
struct AudioBlockState {
    dynamic_range: Option<u8>,
    dynamic_range_2: Option<u8>,
    spectral_extension: Option<SpectralExtensionInformation>,
    coupling: Option<CouplingInformation>,
    // Absolute boundaries survive strategy/range changes and inactive blocks.
    standard_coupling_structure: [bool; 18],
    first_spx_coordinates: Vec<bool>,
    first_coupling_coordinates: Vec<bool>,
    first_coupling_leak: bool,
    channel_bandwidth_codes: Vec<Option<u8>>,
    channel_end_mantissas: Vec<usize>,
    coupling_exponents: Option<ExponentInformation>,
    channel_exponents: Vec<Option<ExponentInformation>>,
    lfe_exponents: Option<ExponentInformation>,
    bit_allocation_parameters: Option<BitAllocationParameters>,
    snr_offsets: Option<SnrOffsets>,
    fast_gain_codes: Option<FastGainCodes>,
    coupling_leak: Option<CouplingLeak>,
    delta_bit_allocation: Option<DeltaBitAllocation>,
    rematrix_flags: Vec<bool>,
    channel_aht: Vec<Option<AhtElementState>>,
    coupling_aht: Option<AhtElementState>,
    lfe_aht: Option<AhtElementState>,
    spx_noise_seed: u32,
}

impl AudioBlockState {
    fn new(channels: usize) -> Self {
        Self {
            dynamic_range: None,
            dynamic_range_2: None,
            spectral_extension: None,
            coupling: None,
            standard_coupling_structure: DEFAULT_STANDARD_COUPLING_STRUCTURE,
            first_spx_coordinates: vec![true; channels],
            first_coupling_coordinates: vec![true; channels],
            first_coupling_leak: true,
            channel_bandwidth_codes: vec![None; channels],
            channel_end_mantissas: vec![0; channels],
            coupling_exponents: None,
            channel_exponents: vec![None; channels],
            lfe_exponents: None,
            bit_allocation_parameters: None,
            snr_offsets: None,
            fast_gain_codes: None,
            coupling_leak: None,
            delta_bit_allocation: None,
            rematrix_flags: Vec::new(),
            channel_aht: vec![None; channels],
            coupling_aht: None,
            lfe_aht: None,
            spx_noise_seed: 0x6d2b_79f5,
        }
    }

    fn seed_first(
        &mut self,
        prefix: &AudioBlockPrefix,
        frame: &AudioFrameInformation,
    ) -> Result<(), Eac3Error> {
        self.dynamic_range = prefix.dynamic_range.or(Some(0));
        self.dynamic_range_2 = if frame.bsi.audio_coding_mode == 0 {
            prefix.dynamic_range_2.or(Some(0))
        } else {
            None
        };
        self.spectral_extension = prefix.spectral_extension.clone();
        self.coupling = prefix.coupling.clone();
        self.standard_coupling_structure = DEFAULT_STANDARD_COUPLING_STRUCTURE;
        if let Some(CouplingInformation::Standard(info)) = &prefix.coupling {
            let begin = usize::from(info.begin_frequency_code);
            let count = usize::from(info.subband_count);
            // The implicit first active boundary is only a relative view; it
            // must not overwrite a boundary exposed by a later range change.
            self.standard_coupling_structure[begin + 1..begin + count]
                .copy_from_slice(&info.band_structure[1..count]);
        }
        self.channel_bandwidth_codes = prefix.channel_bandwidth_codes.clone();
        self.channel_end_mantissas = prefix
            .channel_exponents
            .iter()
            .map(|information| {
                information
                    .as_ref()
                    .map_or(Err(Eac3Error::FrameSizeOverflow), |value| {
                        Ok(value.end_mantissa)
                    })
            })
            .collect::<Result<Vec<_>, Eac3Error>>()?;
        self.coupling_exponents = prefix.coupling_exponents.clone();
        self.channel_exponents = prefix.channel_exponents.clone();
        self.lfe_exponents = prefix.lfe_exponents.clone();
        self.bit_allocation_parameters =
            prefix
                .bit_allocation_parameters
                .or(Some(BitAllocationParameters {
                    slow_decay_code: 2,
                    fast_decay_code: 1,
                    slow_gain_code: 1,
                    db_per_bit_code: 2,
                    floor_code: 7,
                }));
        self.snr_offsets = prefix.snr_offsets.clone().or_else(|| {
            frame
                .frame_coarse_snr_code
                .zip(frame.frame_fine_snr_code)
                .map(|(coarse_code, fine)| SnrOffsets {
                    coarse_code,
                    coupling_fine_code: prefix.coupling.as_ref().map(|_| fine),
                    channel_fine_codes: vec![fine; usize::from(frame.full_bandwidth_channels)],
                    lfe_fine_code: frame.bsi.lfe_on.then_some(fine),
                })
        });
        self.fast_gain_codes = prefix.fast_gain_codes.clone();
        self.coupling_leak = prefix.coupling_leak;
        self.first_coupling_leak = prefix.coupling.is_none();
        self.delta_bit_allocation = prefix.delta_bit_allocation.clone();
        self.rematrix_flags = prefix.rematrix_flags.clone();
        self.first_spx_coordinates = prefix
            .spectral_extension
            .as_ref()
            .map(|value| value.coordinates.iter().map(Option::is_none).collect())
            .unwrap_or_else(|| vec![true; usize::from(frame.full_bandwidth_channels)]);
        self.first_coupling_coordinates = prefix
            .coupling
            .as_ref()
            .map(|value| match value {
                CouplingInformation::Standard(info) => {
                    info.coordinates.iter().map(Option::is_none).collect()
                }
                CouplingInformation::Enhanced(info) => {
                    info.channel_in_use.iter().map(|in_use| !in_use).collect()
                }
            })
            .unwrap_or_else(|| vec![true; usize::from(frame.full_bandwidth_channels)]);
        Ok(())
    }
}

fn decode_channel_mantissas(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    prefix: &AudioBlockPrefix,
    state: &mut AudioBlockState,
    bap_cache: &mut ConventionalBapCacheBank,
    block_index: usize,
    parameter_codes: BitAllocationParameters,
    snr: &SnrOffsets,
    fscod: u8,
    dither_values: &[f64],
    dither_index: &mut usize,
    mut paired_dither: Option<&mut PairedDitherBank>,
    zero_bap: bool,
    frame_bits: usize,
    block_start_offset_bits: usize,
    grouping: &mut MantissaGroupingState,
    mut trace_sink: Option<&mut Vec<MantissaElementTrace>>,
    mut timing: Option<&mut Eac3DecodeStageTiming>,
) -> Result<ChannelMantissaBlock, Eac3Error> {
    let allocation_start = timing.is_some().then(Instant::now);
    let fast_gain = state
        .fast_gain_codes
        .clone()
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let mut channel_baps = Vec::with_capacity(usize::from(frame.full_bandwidth_channels));
    let mut channel_mantissas = Vec::with_capacity(usize::from(frame.full_bandwidth_channels));
    let mut channel_aht = Vec::with_capacity(usize::from(frame.full_bandwidth_channels));
    let mut coupling_bap = None;
    let mut coupling_mantissas = None;
    let mut coupling_aht = None;
    let mut coupling_decoded = false;
    if let (Some(timing), Some(start)) = (timing.as_deref_mut(), allocation_start) {
        timing.allocation_and_copy += start.elapsed();
    }

    for channel in 0..usize::from(frame.full_bandwidth_channels) {
        let allocation_start = timing.is_some().then(Instant::now);
        let information = state.channel_exponents[channel]
            .clone()
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let fine = *snr
            .channel_fine_codes
            .get(channel)
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let use_aht = *frame
            .channel_aht_in_use
            .get(channel)
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        if let Some(timing) = timing.as_deref_mut() {
            timing.aht_elements += u64::from(use_aht);
        }
        if let (Some(timing), Some(start)) = (timing.as_deref_mut(), allocation_start) {
            timing.allocation_and_copy += start.elapsed();
        }
        let (baps, mantissas, aht_information) = if use_aht {
            let baps = Eac3DecodeStageTiming::measure(
                timing.as_deref_mut(),
                |timing| &mut timing.bit_allocation,
                || {
                    high_efficiency_element_baps(
                        state.channel_aht[channel].as_ref(),
                        &information,
                        parameter_codes,
                        *fast_gain
                            .channels
                            .get(channel)
                            .ok_or(Eac3Error::FrameSizeOverflow)?,
                        snr.coarse_code,
                        fine,
                        fscod,
                        state
                            .delta_bit_allocation
                            .as_ref()
                            .and_then(|delta| delta.channels.get(channel)),
                        None,
                        zero_bap,
                    )
                },
            )?;
            let (mantissas, metadata) = Eac3DecodeStageTiming::measure(
                timing.as_deref_mut(),
                |timing| &mut timing.mantissa_unpack_and_dequantization,
                || {
                    decode_aht_values(
                        bits,
                        state
                            .channel_aht
                            .get_mut(channel)
                            .ok_or(Eac3Error::FrameSizeOverflow)?,
                        &baps,
                        &information.decoded,
                        block_index,
                    )
                },
            )?;
            (baps, mantissas, metadata)
        } else {
            let delta = state
                .delta_bit_allocation
                .as_ref()
                .and_then(|value| value.channels.get(channel));
            let fast_gain_code = *fast_gain
                .channels
                .get(channel)
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            let baps = Eac3DecodeStageTiming::measure(
                timing.as_deref_mut(),
                |timing| &mut timing.bit_allocation,
                || {
                    cached_element_baps(
                        &mut bap_cache.channels[channel],
                        &information,
                        parameter_codes,
                        fast_gain_code,
                        snr.coarse_code,
                        fine,
                        fscod,
                        delta,
                        None,
                        zero_bap,
                    )
                },
            )?;
            let (baps, exponents) = active_baps_and_exponents(&information, baps)?;
            let dither = *prefix
                .dither
                .get(channel)
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            let mantissa_start_offset_bits = frame_bits
                .checked_sub(bits.bits_remaining())
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            let diagnostic_input = MantissaDiagnosticInput {
                baps: &baps,
                exponents: &exponents,
                information: &information,
                parameter_codes,
                fast_gain_code,
                fscod,
                delta,
                coupling_leaks: None,
                zero_bap,
                mantissa_start_offset_bits,
                block_start_offset_bits,
                dither,
                block_switch: prefix.block_switch.get(channel).copied().unwrap_or(false),
                exponent_reused: frame
                    .channel_exponent_strategy
                    .get(block_index)
                    .and_then(|strategies| strategies.get(channel))
                    .copied()
                    == Some(0),
                grouping_state: *grouping,
            };
            let mut element_trace = trace_sink.as_ref().map(|_| MantissaDecodeTrace::default());
            let mut mantissas = Eac3DecodeStageTiming::measure(
                timing.as_deref_mut(),
                |timing| &mut timing.mantissa_unpack_and_dequantization,
                || {
                    let mut generated = Vec::new();
                    let mut generated_index = 0;
                    let (values, index) = if let Some(bank) = paired_dither.as_deref_mut()
                        && dither
                    {
                        generated.resize(baps.iter().filter(|&&bap| bap == 0).count(), 0.0);
                        bank.fill(block_index, channel, &mut generated);
                        (generated.as_slice(), &mut generated_index)
                    } else {
                        (dither_values, &mut *dither_index)
                    };
                    decode_element_mantissas(
                        bits,
                        &baps,
                        &exponents,
                        dither,
                        values,
                        index,
                        grouping,
                        element_trace.as_mut(),
                    )
                    .map_err(|error| {
                        mantissa_error_context(
                            error,
                            bits,
                            frame_bits,
                            block_index,
                            MantissaElement::Channel,
                            u8::try_from(channel).ok(),
                            MantissaFeatureState {
                                spx_active: prefix.spectral_extension.is_some(),
                                coupling_active: prefix.coupling.is_some(),
                                enhanced_coupling_active: matches!(
                                    prefix.coupling.as_ref(),
                                    Some(CouplingInformation::Enhanced(_))
                                ),
                                rematrix_active: prefix.rematrix_flags.iter().any(|flag| *flag),
                                aht_active: use_aht,
                            },
                            diagnostic_input,
                        )
                    })
                },
            )?;
            if paired_dither.is_some() {
                round_symmetric_mantissas(&mut mantissas, &baps, &exponents);
            }
            if let (Some(sink), Some(decode)) = (trace_sink.as_deref_mut(), element_trace) {
                sink.push(MantissaElementTrace {
                    element: MantissaElement::Channel,
                    channel: u8::try_from(channel).ok(),
                    block_index,
                    baps: baps.clone(),
                    exponents: exponents.clone(),
                    dither,
                    decode,
                });
            }
            (baps, mantissas, None)
        };
        channel_baps.push(baps);
        channel_mantissas.push(mantissas);
        channel_aht.push(aht_information);

        if !coupling_decoded && channel_uses_coupling(state.coupling.as_ref(), channel) {
            let information = state
                .coupling_exponents
                .clone()
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            let leaks = state
                .coupling_leak
                .map(|leak| (leak.fast_code, leak.slow_code));
            let use_aht = frame.coupling_aht_in_use;
            if let Some(timing) = timing.as_deref_mut() {
                timing.aht_elements += u64::from(use_aht);
            }
            let (baps, mantissas, metadata) = if use_aht {
                let baps = Eac3DecodeStageTiming::measure(
                    timing.as_deref_mut(),
                    |timing| &mut timing.bit_allocation,
                    || {
                        high_efficiency_element_baps(
                            state.coupling_aht.as_ref(),
                            &information,
                            parameter_codes,
                            fast_gain.coupling.ok_or(Eac3Error::FrameSizeOverflow)?,
                            snr.coarse_code,
                            snr.coupling_fine_code.ok_or(Eac3Error::FrameSizeOverflow)?,
                            fscod,
                            state
                                .delta_bit_allocation
                                .as_ref()
                                .and_then(|delta| delta.coupling.as_ref()),
                            leaks,
                            zero_bap,
                        )
                    },
                )?;
                let (mantissas, metadata) = Eac3DecodeStageTiming::measure(
                    timing.as_deref_mut(),
                    |timing| &mut timing.mantissa_unpack_and_dequantization,
                    || {
                        decode_aht_values(
                            bits,
                            &mut state.coupling_aht,
                            &baps,
                            &information.decoded,
                            block_index,
                        )
                    },
                )?;
                (baps, mantissas, metadata)
            } else {
                let delta = state
                    .delta_bit_allocation
                    .as_ref()
                    .and_then(|value| value.coupling.as_ref());
                let fast_gain_code = fast_gain.coupling.ok_or(Eac3Error::FrameSizeOverflow)?;
                let baps = Eac3DecodeStageTiming::measure(
                    timing.as_deref_mut(),
                    |timing| &mut timing.bit_allocation,
                    || {
                        cached_element_baps(
                            &mut bap_cache.coupling,
                            &information,
                            parameter_codes,
                            fast_gain_code,
                            snr.coarse_code,
                            snr.coupling_fine_code.ok_or(Eac3Error::FrameSizeOverflow)?,
                            fscod,
                            delta,
                            leaks,
                            zero_bap,
                        )
                    },
                )?;
                let (baps, exponents) = active_baps_and_exponents(&information, baps)?;
                let dither_flags = vec![false; baps.len()];
                let mantissa_start_offset_bits = frame_bits
                    .checked_sub(bits.bits_remaining())
                    .ok_or(Eac3Error::FrameSizeOverflow)?;
                let diagnostic_input = MantissaDiagnosticInput {
                    baps: &baps,
                    exponents: &exponents,
                    information: &information,
                    parameter_codes,
                    fast_gain_code,
                    fscod,
                    delta,
                    coupling_leaks: leaks,
                    zero_bap,
                    mantissa_start_offset_bits,
                    block_start_offset_bits,
                    dither: false,
                    block_switch: false,
                    exponent_reused: frame.coupling_exponent_strategy.get(block_index).copied()
                        == Some(0),
                    grouping_state: *grouping,
                };
                let mut element_trace = trace_sink.as_ref().map(|_| MantissaDecodeTrace::default());
                let mantissas = Eac3DecodeStageTiming::measure(
                    timing.as_deref_mut(),
                    |timing| &mut timing.mantissa_unpack_and_dequantization,
                    || {
                        decode_mantissas_with_state_and_trace(
                            bits,
                            &baps,
                            &exponents,
                            &dither_flags,
                            &[],
                            grouping,
                            element_trace.as_mut(),
                        )
                        .map_err(|error| {
                            mantissa_error_context(
                                error,
                                bits,
                                frame_bits,
                                block_index,
                                MantissaElement::Coupling,
                                u8::try_from(channel).ok(),
                                MantissaFeatureState {
                                    spx_active: prefix.spectral_extension.is_some(),
                                    coupling_active: true,
                                    enhanced_coupling_active: matches!(
                                        prefix.coupling.as_ref(),
                                        Some(CouplingInformation::Enhanced(_))
                                    ),
                                    rematrix_active: prefix.rematrix_flags.iter().any(|flag| *flag),
                                    aht_active: use_aht,
                                },
                                diagnostic_input,
                            )
                        })
                    },
                )?;
                if let (Some(sink), Some(decode)) = (trace_sink.as_deref_mut(), element_trace) {
                    sink.push(MantissaElementTrace {
                        element: MantissaElement::Coupling,
                        channel: u8::try_from(channel).ok(),
                        block_index,
                        baps: baps.clone(),
                        exponents: exponents.clone(),
                        dither: false,
                        decode,
                    });
                }
                (baps, mantissas, None)
            };
            coupling_bap = Some(baps);
            coupling_mantissas = Some(mantissas);
            coupling_aht = metadata;
            coupling_decoded = true;
        }
    }
    if !coupling_decoded {
        bap_cache.coupling = None;
    }
    Ok(ChannelMantissaBlock {
        channel_baps,
        channel_mantissas,
        channel_aht,
        coupling_bap,
        coupling_mantissas,
        coupling_aht,
    })
}

fn decode_lfe_mantissas(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    state: &mut AudioBlockState,
    bap_cache: &mut Option<CachedConventionalBap>,
    block_index: usize,
    parameter_codes: BitAllocationParameters,
    snr: &SnrOffsets,
    fast_gain: &FastGainCodes,
    fscod: u8,
    zero_bap: bool,
    frame_bits: usize,
    aht_active: bool,
    block_start_offset_bits: usize,
    grouping: &mut MantissaGroupingState,
    trace_sink: Option<&mut Vec<MantissaElementTrace>>,
    mut timing: Option<&mut Eac3DecodeStageTiming>,
    round_to_q15: bool,
) -> Result<
    (
        Option<Vec<u8>>,
        Option<Vec<f64>>,
        Option<AhtQuantizationInformation>,
    ),
    Eac3Error,
> {
    let Some(information) = state.lfe_exponents.clone() else {
        *bap_cache = None;
        return Ok((None, None, None));
    };
    let (baps, mantissas, metadata) = if frame.lfe_aht_in_use {
        if let Some(timing) = timing.as_deref_mut() {
            timing.aht_elements += 1;
        }
        let baps = Eac3DecodeStageTiming::measure(
            timing.as_deref_mut(),
            |timing| &mut timing.bit_allocation,
            || {
                high_efficiency_element_baps(
                    state.lfe_aht.as_ref(),
                    &information,
                    parameter_codes,
                    fast_gain.lfe.ok_or(Eac3Error::FrameSizeOverflow)?,
                    snr.coarse_code,
                    snr.lfe_fine_code.ok_or(Eac3Error::FrameSizeOverflow)?,
                    fscod,
                    None,
                    None,
                    zero_bap,
                )
            },
        )?;
        let (mantissas, metadata) = Eac3DecodeStageTiming::measure(
            timing.as_deref_mut(),
            |timing| &mut timing.mantissa_unpack_and_dequantization,
            || {
                decode_aht_values(
                    bits,
                    &mut state.lfe_aht,
                    &baps,
                    &information.decoded,
                    block_index,
                )
            },
        )?;
        (baps, mantissas, metadata)
    } else {
        let fine = snr.lfe_fine_code.ok_or(Eac3Error::FrameSizeOverflow)?;
        let fast_gain_code = fast_gain.lfe.ok_or(Eac3Error::FrameSizeOverflow)?;
        let baps = Eac3DecodeStageTiming::measure(
            timing.as_deref_mut(),
            |timing| &mut timing.bit_allocation,
            || {
                cached_element_baps(
                    bap_cache,
                    &information,
                    parameter_codes,
                    fast_gain_code,
                    snr.coarse_code,
                    fine,
                    fscod,
                    None,
                    None,
                    zero_bap,
                )
            },
        )?;
        let (baps, exponents) = active_baps_and_exponents(&information, baps)?;
        let dither_flags = vec![false; baps.len()];
        let mantissa_start_offset_bits = frame_bits
            .checked_sub(bits.bits_remaining())
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        let diagnostic_input = MantissaDiagnosticInput {
            baps: &baps,
            exponents: &exponents,
            information: &information,
            parameter_codes,
            fast_gain_code,
            fscod,
            delta: None,
            coupling_leaks: None,
            zero_bap,
            mantissa_start_offset_bits,
            block_start_offset_bits,
            dither: false,
            block_switch: false,
            exponent_reused: frame.lfe_exponent_strategy.get(block_index).copied() == Some(false),
            grouping_state: *grouping,
        };
        let mut element_trace = trace_sink.as_ref().map(|_| MantissaDecodeTrace::default());
        let mut mantissas = Eac3DecodeStageTiming::measure(
            timing,
            |timing| &mut timing.mantissa_unpack_and_dequantization,
            || {
                decode_mantissas_with_state_and_trace(
                    bits,
                    &baps,
                    &exponents,
                    &dither_flags,
                    &[],
                    grouping,
                    element_trace.as_mut(),
                )
                .map_err(|error| {
                    mantissa_error_context(
                        error,
                        bits,
                        frame_bits,
                        block_index,
                        MantissaElement::Lfe,
                        None,
                        MantissaFeatureState {
                            aht_active,
                            ..MantissaFeatureState::default()
                        },
                        diagnostic_input,
                    )
                })
            },
        )?;
        if round_to_q15 {
            round_symmetric_mantissas(&mut mantissas, &baps, &exponents);
        }
        if let (Some(sink), Some(decode)) = (trace_sink, element_trace) {
            sink.push(MantissaElementTrace {
                element: MantissaElement::Lfe,
                channel: None,
                block_index,
                baps: baps.clone(),
                exponents: exponents.clone(),
                dither: false,
                decode,
            });
        }
        (baps, mantissas, None)
    };
    let _ = frame;
    Ok((Some(baps), Some(mantissas), metadata))
}

fn parse_audio_block_prefix_reader(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    block_index: usize,
    state: &mut AudioBlockState,
) -> Result<AudioBlockPrefix, Eac3Error> {
    if block_index == 0 {
        let prefix = parse_first_prefix_reader(bits, frame)?;
        state.seed_first(&prefix, frame)?;
        return Ok(prefix);
    }
    let previous = state.clone();
    let channels = usize::from(frame.full_bandwidth_channels);
    let block_switch = read_flags_or_default(bits, channels, frame.syntax.block_switch(), false)?;
    let dither = read_flags_or_default(bits, channels, frame.syntax.dither(), true)?;
    let dynamic_range = read_optional_u8(bits, 8)?;
    let dynamic_range_2 = if frame.bsi.audio_coding_mode == 0 {
        read_optional_u8(bits, 8)?
    } else {
        None
    };
    state.dynamic_range = dynamic_range.or(previous.dynamic_range).or(Some(0));
    state.dynamic_range_2 = if frame.bsi.audio_coding_mode == 0 {
        dynamic_range_2.or(previous.dynamic_range_2).or(Some(0))
    } else {
        None
    };

    let spectral_extension = if bits.read_bit()? {
        if bits.read_bit()? {
            let value = parse_following_spx(
                bits,
                frame,
                channels,
                previous.spectral_extension.as_ref(),
                &mut state.first_spx_coordinates,
            )?;
            Some(value)
        } else {
            state.first_spx_coordinates = vec![true; channels];
            None
        }
    } else {
        let mut reused = previous.spectral_extension.clone();
        if let Some(spx) = reused.as_mut() {
            // E.1.2.4 carries coordinate flags whenever SPX is active,
            // independently of whether the block changed its strategy.
            spx.coordinates = parse_following_spx_coordinates(
                bits,
                &spx.channel_in_use,
                spx.band_count,
                previous.spectral_extension.as_ref(),
                &mut state.first_spx_coordinates,
            )?;
        }
        reused
    };
    state.spectral_extension = spectral_extension.clone();

    let coupling = if frame.coupling_in_use[block_index] {
        let value = if frame.coupling_strategy_exists[block_index] {
            let value = parse_following_coupling_strategy(
                bits,
                frame,
                channels,
                spectral_extension.as_ref(),
                &mut state.standard_coupling_structure,
            )?;
            merge_reusable_coupling(value, previous.coupling.as_ref())
        } else {
            previous
                .coupling
                .clone()
                .ok_or(Eac3Error::FrameSizeOverflow)?
        };
        let value = parse_following_coupling_coordinates(
            bits,
            frame,
            value,
            &mut state.first_coupling_coordinates,
        )?;
        Some(value)
    } else {
        state.first_coupling_coordinates = vec![true; channels];
        None
    };
    state.coupling = coupling.clone();

    let rematrix_flags = if frame.bsi.audio_coding_mode == 2 {
        let rematrix_exists = bits.read_bit()?;
        if rematrix_exists {
            read_flags_or_default(
                bits,
                usize::from(rematrix_band_count(
                    coupling.as_ref(),
                    spectral_extension.as_ref(),
                )),
                true,
                false,
            )?
        } else {
            previous.rematrix_flags.clone()
        }
    } else {
        Vec::new()
    };
    state.rematrix_flags = rematrix_flags.clone();

    let (channel_bandwidth_codes, channel_end_mantissas) = parse_following_channel_bandwidths(
        bits,
        frame,
        block_index,
        coupling.as_ref(),
        spectral_extension.as_ref(),
        &previous,
    )?;
    let coupling_exponents = parse_following_coupling_exponents(
        bits,
        frame,
        block_index,
        coupling.as_ref(),
        previous.coupling_exponents.as_ref(),
    )?;
    let channel_exponents = parse_following_channel_exponents(
        bits,
        frame,
        block_index,
        &channel_end_mantissas,
        &previous.channel_exponents,
    )?;
    let lfe_exponents =
        parse_following_lfe_exponents(bits, frame, block_index, previous.lfe_exponents.as_ref())?;
    let bit_allocation_parameters = parse_bit_allocation_parameters(bits, frame)?;
    let effective_parameters = bit_allocation_parameters
        .or(previous.bit_allocation_parameters)
        .or(Some(BitAllocationParameters {
            slow_decay_code: 2,
            fast_decay_code: 1,
            slow_gain_code: 1,
            db_per_bit_code: 2,
            floor_code: 7,
        }));
    let snr_offsets = parse_following_snr_offsets(
        bits,
        frame,
        block_index,
        coupling.as_ref(),
        channels,
        previous.snr_offsets.as_ref(),
    )?;
    let effective_snr = snr_offsets.clone().or(previous.snr_offsets).or_else(|| {
        frame
            .frame_coarse_snr_code
            .zip(frame.frame_fine_snr_code)
            .map(|(coarse_code, fine)| SnrOffsets {
                coarse_code,
                coupling_fine_code: coupling.as_ref().map(|_| fine),
                channel_fine_codes: vec![fine; channels],
                lfe_fine_code: frame.bsi.lfe_on.then_some(fine),
            })
    });
    let fast_gain_codes = parse_fast_gain_codes(bits, frame, coupling.as_ref(), channels)?;
    let converter_snr_offset = parse_converter_snr_offset(bits, frame)?;
    let coupling_leak = parse_following_coupling_leak(
        bits,
        coupling.as_ref(),
        previous.first_coupling_leak,
        previous.coupling_leak,
    )?;
    let delta_bit_allocation = parse_following_delta_bit_allocation(
        bits,
        frame,
        coupling.as_ref(),
        channels,
        previous.delta_bit_allocation.as_ref(),
    )?;
    let (skip_field, skip_field_start_offset_bits) = parse_skip_field(bits, frame)?;
    let frame_bits = frame
        .bsi
        .header
        .frame_size
        .checked_mul(8)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let next_offset_bits = frame_bits
        .checked_sub(bits.bits_remaining())
        .ok_or(Eac3Error::FrameSizeOverflow)?;

    state.channel_bandwidth_codes = channel_bandwidth_codes
        .iter()
        .enumerate()
        .map(|(channel, code)| code.or(previous.channel_bandwidth_codes[channel]))
        .collect();
    state.channel_end_mantissas = channel_end_mantissas;
    state.coupling_exponents = coupling_exponents.clone();
    state.channel_exponents = channel_exponents.clone();
    state.lfe_exponents = lfe_exponents.clone();
    state.bit_allocation_parameters = effective_parameters;
    state.snr_offsets = effective_snr;
    state.fast_gain_codes = fast_gain_codes.clone();
    state.coupling_leak = coupling_leak;
    state.first_coupling_leak = coupling.is_none();
    state.delta_bit_allocation = delta_bit_allocation.clone();

    Ok(AudioBlockPrefix {
        block_switch,
        dither,
        dynamic_range,
        dynamic_range_2,
        spectral_extension,
        coupling,
        rematrix_flags,
        channel_bandwidth_codes,
        coupling_exponents,
        channel_exponents,
        lfe_exponents,
        bit_allocation_parameters,
        snr_offsets,
        fast_gain_codes,
        converter_snr_offset,
        coupling_leak: state.coupling_leak,
        delta_bit_allocation,
        skip_field,
        skip_field_start_offset_bits,
        next_offset_bits,
    })
}

fn parse_ac3_audio_block_prefix_reader(
    bits: &mut BitReader<'_>,
    frame: &mut AudioFrameInformation,
    block_index: usize,
    state: &mut AudioBlockState,
) -> Result<AudioBlockPrefix, Eac3Error> {
    let previous = state.clone();
    let channels = usize::from(frame.full_bandwidth_channels);
    let block_switch = read_flags_or_default(bits, channels, true, false)?;
    let dither = read_flags_or_default(bits, channels, true, false)?;
    let dynamic_range = read_optional_u8(bits, 8)?;
    let dynamic_range_2 = if frame.bsi.audio_coding_mode == 0 {
        read_optional_u8(bits, 8)?
    } else {
        None
    };
    state.dynamic_range = dynamic_range.or(previous.dynamic_range).or(Some(0));
    state.dynamic_range_2 = if frame.bsi.audio_coding_mode == 0 {
        dynamic_range_2.or(previous.dynamic_range_2).or(Some(0))
    } else {
        None
    };

    let coupling_strategy_exists = bits.read_bit()?;
    if block_index == 0 && !coupling_strategy_exists {
        return Err(Eac3Error::UnsupportedAc3CodingTool {
            tool: "block-zero coupling strategy reuse",
        });
    }
    let coupling_in_use = if coupling_strategy_exists {
        bits.read_bit()?
    } else {
        previous.coupling.is_some()
    };
    frame.coupling_strategy_exists[block_index] = coupling_strategy_exists;
    frame.coupling_in_use[block_index] = coupling_in_use;
    let coupling = if coupling_in_use {
        if frame.bsi.audio_coding_mode < 2 {
            return Err(Eac3Error::InvalidAc3Syntax {
                field: "coupling in mono/dual-mono",
            });
        }
        let mut information = if coupling_strategy_exists {
            let channel_in_use = read_flags_or_default(bits, channels, true, false)?;
            if !channel_in_use.iter().any(|value| *value) {
                return Err(Eac3Error::InvalidCouplingRange { begin: 0, end: 0 });
            }
            let phase_flags_in_use = frame.bsi.audio_coding_mode == 2 && bits.read_bit()?;
            let begin_frequency_code = read_u8(bits, 4)?;
            let end_frequency_code =
                i8::try_from(read_u8(bits, 4)?).map_err(|_| Eac3Error::FrameSizeOverflow)?;
            let subband_count =
                3_i16 + i16::from(end_frequency_code) - i16::from(begin_frequency_code);
            if !(1..=18).contains(&subband_count) {
                return Err(Eac3Error::InvalidCouplingRange {
                    begin: i16::from(begin_frequency_code),
                    end: i16::from(end_frequency_code),
                });
            }
            let subband_count =
                u8::try_from(subband_count).map_err(|_| Eac3Error::FrameSizeOverflow)?;
            let mut band_structure = [false; 18];
            for band in 1..subband_count {
                band_structure[usize::from(band)] = bits.read_bit()?;
            }
            let band_count = count_unmerged(&band_structure[..usize::from(subband_count)])?;
            StandardCouplingInformation {
                channel_in_use,
                phase_flags_in_use,
                begin_frequency_code,
                end_frequency_code,
                subband_count,
                band_structure,
                band_count,
                coordinates: vec![None; channels],
                phase_flags: Vec::new(),
            }
        } else {
            match previous.coupling.clone() {
                Some(CouplingInformation::Standard(value)) => value,
                _ => return Err(Eac3Error::FrameSizeOverflow),
            }
        };
        let previous_standard = match previous.coupling.as_ref() {
            Some(CouplingInformation::Standard(value)) => Some(value),
            _ => None,
        };
        let mut any_new_coordinates = false;
        for (channel, in_use) in information.channel_in_use.iter().copied().enumerate() {
            if !in_use {
                information.coordinates[channel] = None;
                continue;
            }
            if bits.read_bit()? {
                any_new_coordinates = true;
                let master = read_u8(bits, 2)?;
                let bands = (0..information.band_count)
                    .map(|_| Ok((read_u8(bits, 4)?, read_u8(bits, 4)?)))
                    .collect::<Result<Vec<_>, Eac3Error>>()?;
                information.coordinates[channel] =
                    Some(StandardCouplingCoordinates { master, bands });
            } else {
                information.coordinates[channel] = previous_standard
                    .and_then(|value| value.coordinates.get(channel).cloned().flatten())
                    .ok_or(Eac3Error::FrameSizeOverflow)
                    .map(Some)?;
            }
        }
        information.phase_flags = if information.phase_flags_in_use && any_new_coordinates {
            read_flags_or_default(bits, usize::from(information.band_count), true, false)?
        } else {
            previous_standard
                .map(|value| value.phase_flags.clone())
                .unwrap_or_default()
        };
        Some(CouplingInformation::Standard(information))
    } else {
        None
    };
    state.coupling = coupling.clone();
    state.spectral_extension = None;

    let rematrix_flags = if frame.bsi.audio_coding_mode == 2 {
        if bits.read_bit()? {
            read_flags_or_default(
                bits,
                usize::from(rematrix_band_count(coupling.as_ref(), None)),
                true,
                false,
            )?
        } else if block_index == 0 {
            vec![false; 4]
        } else {
            previous.rematrix_flags.clone()
        }
    } else {
        Vec::new()
    };
    state.rematrix_flags = rematrix_flags.clone();

    if coupling.is_some() {
        frame.coupling_exponent_strategy[block_index] = read_u8(bits, 2)?;
    }
    for channel in 0..channels {
        frame.channel_exponent_strategy[block_index][channel] = read_u8(bits, 2)?;
    }
    if frame.bsi.lfe_on {
        frame.lfe_exponent_strategy[block_index] = bits.read_bit()?;
    }

    let (channel_bandwidth_codes, channel_end_mantissas) = if block_index == 0 {
        parse_channel_bandwidths(bits, coupling.as_ref(), None, channels)?
    } else {
        parse_following_channel_bandwidths(
            bits,
            frame,
            block_index,
            coupling.as_ref(),
            None,
            &previous,
        )?
    };
    let coupling_exponents = if block_index == 0 {
        parse_coupling_exponents(bits, frame, coupling.as_ref()).map_err(|source| {
            Eac3Error::Ac3SyntaxField {
                field: "coupling exponents",
                source: Box::new(source),
            }
        })?
    } else {
        parse_following_coupling_exponents(
            bits,
            frame,
            block_index,
            coupling.as_ref(),
            previous.coupling_exponents.as_ref(),
        )
        .map_err(|source| Eac3Error::Ac3SyntaxField {
            field: "coupling exponents",
            source: Box::new(source),
        })?
    };
    let channel_exponents = if block_index == 0 {
        parse_channel_exponents(bits, frame, &channel_end_mantissas).map_err(|source| {
            Eac3Error::Ac3SyntaxField {
                field: "channel exponents",
                source: Box::new(source),
            }
        })?
    } else {
        parse_following_channel_exponents(
            bits,
            frame,
            block_index,
            &channel_end_mantissas,
            &previous.channel_exponents,
        )
        .map_err(|source| Eac3Error::Ac3SyntaxField {
            field: "channel exponents",
            source: Box::new(source),
        })?
    };
    let lfe_exponents = if block_index == 0 {
        parse_lfe_exponents(bits, frame).map_err(|source| Eac3Error::Ac3SyntaxField {
            field: "LFE exponents",
            source: Box::new(source),
        })?
    } else {
        parse_following_lfe_exponents(bits, frame, block_index, previous.lfe_exponents.as_ref())
            .map_err(|source| Eac3Error::Ac3SyntaxField {
                field: "LFE exponents",
                source: Box::new(source),
            })?
    };
    let bit_allocation_parameters = parse_bit_allocation_parameters(bits, frame)?;
    if block_index == 0 && bit_allocation_parameters.is_none() {
        return Err(Eac3Error::InvalidAc3Syntax {
            field: "block-zero bit allocation reuse",
        });
    }

    let (snr_offsets, fast_gain_codes) = if bits.read_bit()? {
        let coarse_code = read_u8(bits, 6)?;
        let coupling_fine_code = coupling.as_ref().map(|_| read_u8(bits, 4)).transpose()?;
        let coupling_fast_gain_code = coupling.as_ref().map(|_| read_u8(bits, 3)).transpose()?;
        let mut channel_fine_codes = Vec::with_capacity(channels);
        let mut channel_fast_gain_codes = Vec::with_capacity(channels);
        for _ in 0..channels {
            channel_fine_codes.push(read_u8(bits, 4)?);
            channel_fast_gain_codes.push(read_u8(bits, 3)?);
        }
        let lfe_fine_code = frame.bsi.lfe_on.then(|| read_u8(bits, 4)).transpose()?;
        let lfe_fast_gain_code = frame.bsi.lfe_on.then(|| read_u8(bits, 3)).transpose()?;
        (
            Some(SnrOffsets {
                coarse_code,
                coupling_fine_code,
                channel_fine_codes,
                lfe_fine_code,
            }),
            Some(FastGainCodes {
                coupling: coupling_fast_gain_code,
                channels: channel_fast_gain_codes,
                lfe: lfe_fast_gain_code,
            }),
        )
    } else {
        (None, None)
    };
    if block_index == 0 && snr_offsets.is_none() {
        return Err(Eac3Error::InvalidAc3Syntax {
            field: "block-zero SNR offset reuse",
        });
    }
    let coupling_leak = if coupling.is_some() {
        if bits.read_bit()? {
            Some(CouplingLeak {
                fast_code: read_u8(bits, 3)?,
                slow_code: read_u8(bits, 3)?,
            })
        } else {
            previous
                .coupling_leak
                .ok_or(Eac3Error::FrameSizeOverflow)
                .map(Some)?
        }
    } else {
        None
    };
    let delta_bit_allocation = parse_ac3_delta_bit_allocation(
        bits,
        coupling.as_ref(),
        channels,
        previous.delta_bit_allocation.as_ref(),
    )?;
    let (skip_field, skip_field_start_offset_bits) = parse_skip_field(bits, frame)?;
    let frame_bits = frame
        .bsi
        .header
        .frame_size
        .checked_mul(8)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let next_offset_bits = frame_bits
        .checked_sub(bits.bits_remaining())
        .ok_or(Eac3Error::FrameSizeOverflow)?;

    state.channel_bandwidth_codes = channel_bandwidth_codes
        .iter()
        .enumerate()
        .map(|(channel, code)| code.or(previous.channel_bandwidth_codes[channel]))
        .collect();
    state.channel_end_mantissas = channel_end_mantissas;
    state.coupling_exponents = coupling_exponents.clone();
    state.channel_exponents = channel_exponents.clone();
    state.lfe_exponents = lfe_exponents.clone();
    state.bit_allocation_parameters = bit_allocation_parameters
        .or(previous.bit_allocation_parameters)
        .or(Some(BitAllocationParameters {
            slow_decay_code: 2,
            fast_decay_code: 1,
            slow_gain_code: 1,
            db_per_bit_code: 2,
            floor_code: 7,
        }));
    state.snr_offsets = snr_offsets.clone().or(previous.snr_offsets);
    state.fast_gain_codes = fast_gain_codes.clone().or(previous.fast_gain_codes);
    state.coupling_leak = coupling_leak;
    state.delta_bit_allocation = delta_bit_allocation
        .clone()
        .or(previous.delta_bit_allocation);

    Ok(AudioBlockPrefix {
        block_switch,
        dither,
        dynamic_range,
        dynamic_range_2,
        spectral_extension: None,
        coupling,
        rematrix_flags,
        channel_bandwidth_codes,
        coupling_exponents,
        channel_exponents,
        lfe_exponents,
        bit_allocation_parameters,
        snr_offsets,
        fast_gain_codes,
        converter_snr_offset: None,
        coupling_leak,
        delta_bit_allocation,
        skip_field,
        skip_field_start_offset_bits,
        next_offset_bits,
    })
}

fn parse_ac3_delta_bit_allocation(
    bits: &mut BitReader<'_>,
    coupling: Option<&CouplingInformation>,
    channels: usize,
    previous: Option<&DeltaBitAllocation>,
) -> Result<Option<DeltaBitAllocation>, Eac3Error> {
    if !bits.read_bit()? {
        return Ok(None);
    }
    let coupling_strategy = coupling.map(|_| read_u8(bits, 2)).transpose()?;
    let channel_strategies = (0..channels)
        .map(|_| read_u8(bits, 2))
        .collect::<Result<Vec<_>, _>>()?;
    let resolve = |bits: &mut BitReader<'_>,
                   strategy: u8,
                   prior: Option<&DeltaBitAllocationElement>|
     -> Result<DeltaBitAllocationElement, Eac3Error> {
        match strategy {
            0 => prior
                .cloned()
                .ok_or(Eac3Error::InvalidDeltaBitAllocationStrategy { actual: strategy }),
            1 | 2 => parse_delta_element(bits, strategy),
            actual => Err(Eac3Error::InvalidDeltaBitAllocationStrategy { actual }),
        }
    };
    let coupling = coupling_strategy
        .map(|strategy| {
            resolve(
                bits,
                strategy,
                previous.and_then(|value| value.coupling.as_ref()),
            )
        })
        .transpose()?;
    let channel_elements = channel_strategies
        .into_iter()
        .enumerate()
        .map(|(channel, strategy)| {
            resolve(
                bits,
                strategy,
                previous.and_then(|value| value.channels.get(channel)),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(DeltaBitAllocation {
        coupling,
        channels: channel_elements,
    }))
}

fn merge_reusable_coupling(
    current: CouplingInformation,
    previous: Option<&CouplingInformation>,
) -> CouplingInformation {
    match (current, previous) {
        (
            CouplingInformation::Standard(mut current),
            Some(CouplingInformation::Standard(previous)),
        ) if current.band_count == previous.band_count
            && current.subband_count == previous.subband_count
            && current.begin_frequency_code == previous.begin_frequency_code
            && current.end_frequency_code == previous.end_frequency_code =>
        {
            current.coordinates = previous.coordinates.clone();
            current.phase_flags = previous.phase_flags.clone();
            CouplingInformation::Standard(current)
        }
        (
            CouplingInformation::Enhanced(mut current),
            Some(CouplingInformation::Enhanced(previous)),
        ) if current.band_count == previous.band_count
            && current.begin_subband == previous.begin_subband
            && current.end_subband == previous.end_subband =>
        {
            current.amplitudes = previous.amplitudes.clone();
            CouplingInformation::Enhanced(current)
        }
        (current, _) => current,
    }
}

fn parse_following_spx(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    channels: usize,
    previous: Option<&SpectralExtensionInformation>,
    first_coordinates: &mut [bool],
) -> Result<SpectralExtensionInformation, Eac3Error> {
    let channel_in_use = if frame.bsi.audio_coding_mode == 1 {
        vec![true]
    } else {
        read_flags_or_default(bits, channels, true, false)?
    };
    let start_copy_frequency_code = read_u8(bits, 2)?;
    let begin_code = read_u8(bits, 3)?;
    let end_code = read_u8(bits, 3)?;
    let (begin_subband, end_subband) = spx_subband_range(begin_code, end_code)?;
    let mut band_structure = previous
        .filter(|value| value.begin_subband == begin_subband && value.end_subband == end_subband)
        .map_or(DEFAULT_SPX_BAND_STRUCTURE, |value| value.band_structure);
    if bits.read_bit()? {
        for subband in begin_subband + 1..end_subband {
            band_structure[usize::from(subband)] = bits.read_bit()?;
        }
    }
    let band_count =
        count_unmerged(&band_structure[usize::from(begin_subband)..usize::from(end_subband)])?;
    let coordinates = parse_following_spx_coordinates(
        bits,
        &channel_in_use,
        band_count,
        previous,
        first_coordinates,
    )?;
    Ok(SpectralExtensionInformation {
        channel_in_use,
        start_copy_frequency_code,
        begin_frequency_code: begin_code,
        begin_subband,
        end_subband,
        band_structure,
        band_count,
        coordinates,
    })
}

fn parse_following_spx_coordinates(
    bits: &mut BitReader<'_>,
    channel_in_use: &[bool],
    band_count: u8,
    previous: Option<&SpectralExtensionInformation>,
    first_coordinates: &mut [bool],
) -> Result<Vec<Option<SpectralExtensionCoordinates>>, Eac3Error> {
    let mut coordinates = vec![None; channel_in_use.len()];
    for channel in 0..channel_in_use.len() {
        if channel_in_use[channel] {
            let exists = if first_coordinates[channel] {
                true
            } else {
                bits.read_bit()?
            };
            coordinates[channel] = if exists {
                Some(read_spx_coordinates(bits, band_count)?)
            } else {
                previous
                    .and_then(|value| value.coordinates.get(channel).cloned().flatten())
                    .ok_or(Eac3Error::FrameSizeOverflow)
                    .map(Some)?
            };
            first_coordinates[channel] = false;
        } else {
            first_coordinates[channel] = true;
        }
    }
    Ok(coordinates)
}

fn parse_following_coupling_strategy(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    channels: usize,
    spx: Option<&SpectralExtensionInformation>,
    standard_structure: &mut [bool; 18],
) -> Result<CouplingInformation, Eac3Error> {
    let enhanced = bits.read_bit()?;
    let channel_in_use = if frame.bsi.audio_coding_mode == 2 {
        vec![true, true]
    } else {
        read_flags_or_default(bits, channels, true, false)?
    };
    if enhanced {
        let begin_frequency_code = read_u8(bits, 4)?;
        let begin_subband = if begin_frequency_code < 3 {
            begin_frequency_code * 2
        } else if begin_frequency_code < 13 {
            begin_frequency_code + 2
        } else {
            begin_frequency_code * 2 - 10
        };
        let end_subband = if let Some(spx) = spx {
            if spx.begin_frequency_code < 6 {
                spx.begin_frequency_code + 5
            } else {
                spx.begin_frequency_code * 2
            }
        } else {
            read_u8(bits, 4)? + 7
        };
        if begin_subband >= end_subband || end_subband > 22 {
            return Err(Eac3Error::InvalidCouplingRange {
                begin: i16::from(begin_subband),
                end: i16::from(end_subband),
            });
        }
        let mut band_structure = DEFAULT_ENHANCED_COUPLING_STRUCTURE;
        if bits.read_bit()? {
            for subband in (begin_subband + 1).max(9)..end_subband {
                band_structure[usize::from(subband)] = bits.read_bit()?;
            }
        }
        read_zero_bits(bits, 1)?;
        Ok(CouplingInformation::Enhanced(EnhancedCouplingInformation {
            channel_in_use,
            begin_frequency_code,
            begin_subband,
            end_subband,
            band_structure,
            band_count: count_unmerged(
                &band_structure[usize::from(begin_subband)..usize::from(end_subband)],
            )?,
            amplitudes: vec![None; channels],
        }))
    } else {
        let phase_flags_in_use = frame.bsi.audio_coding_mode == 2 && bits.read_bit()?;
        let begin_frequency_code = read_u8(bits, 4)?;
        let end_frequency_code = if let Some(spx) = spx {
            let code =
                i8::try_from(spx.begin_frequency_code).map_err(|_| Eac3Error::FrameSizeOverflow)?;
            if code < 6 { code - 2 } else { code * 2 - 7 }
        } else {
            i8::try_from(read_u8(bits, 4)?).map_err(|_| Eac3Error::FrameSizeOverflow)?
        };
        let begin = i16::from(begin_frequency_code);
        let end = i16::from(end_frequency_code);
        let subband_count = 3_i16 + end - begin;
        if !(1..=18).contains(&subband_count) {
            return Err(Eac3Error::InvalidCouplingRange { begin, end });
        }
        let subband_count =
            u8::try_from(subband_count).map_err(|_| Eac3Error::FrameSizeOverflow)?;
        let mut band_structure = standard_coupling_structure(
            standard_structure,
            begin_frequency_code,
            end_frequency_code,
            subband_count,
        )?;
        if bits.read_bit()? {
            for band in 1..subband_count {
                let merged = bits.read_bit()?;
                band_structure[usize::from(band)] = merged;
                standard_structure[usize::from(begin_frequency_code) + usize::from(band)] = merged;
            }
        }
        Ok(CouplingInformation::Standard(StandardCouplingInformation {
            channel_in_use,
            phase_flags_in_use,
            begin_frequency_code,
            end_frequency_code,
            subband_count,
            band_structure,
            band_count: count_unmerged(&band_structure[..usize::from(subband_count)])?,
            coordinates: vec![None; channels],
            phase_flags: Vec::new(),
        }))
    }
}

fn parse_following_coupling_coordinates(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    coupling: CouplingInformation,
    first_coordinates: &mut [bool],
) -> Result<CouplingInformation, Eac3Error> {
    match coupling {
        CouplingInformation::Standard(mut info) => {
            let mut coordinate_exists = false;
            for channel in 0..info.channel_in_use.len() {
                if info.channel_in_use[channel] {
                    let exists = if first_coordinates[channel] {
                        true
                    } else {
                        bits.read_bit()?
                    };
                    coordinate_exists |= exists;
                    info.coordinates[channel] = if exists {
                        let master = read_u8(bits, 2)?;
                        let mut bands = Vec::with_capacity(usize::from(info.band_count));
                        for _ in 0..info.band_count {
                            bands.push((read_u8(bits, 4)?, read_u8(bits, 4)?));
                        }
                        Some(StandardCouplingCoordinates { master, bands })
                    } else {
                        Some(
                            info.coordinates[channel]
                                .clone()
                                .ok_or(Eac3Error::FrameSizeOverflow)?,
                        )
                    };
                    first_coordinates[channel] = false;
                } else {
                    first_coordinates[channel] = true;
                }
            }
            if frame.bsi.audio_coding_mode == 2 && info.phase_flags_in_use && coordinate_exists {
                info.phase_flags =
                    read_flags_or_default(bits, usize::from(info.band_count), true, false)?;
            }
            Ok(CouplingInformation::Standard(info))
        }
        CouplingInformation::Enhanced(mut info) => {
            let first_channel = info
                .channel_in_use
                .iter()
                .position(|in_use| *in_use)
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            for channel in 0..info.channel_in_use.len() {
                if info.channel_in_use[channel] {
                    let was_first = first_coordinates[channel];
                    let exists = if was_first { true } else { bits.read_bit()? };
                    let reserved_fields =
                        channel > first_channel && (was_first || bits.read_bit()?);
                    if exists {
                        let values = (0..info.band_count)
                            .map(|_| read_u8(bits, 5))
                            .collect::<Result<Vec<_>, _>>()?;
                        info.amplitudes[channel] = Some(values);
                    } else if info.amplitudes[channel].is_none() {
                        return Err(Eac3Error::FrameSizeOverflow);
                    }
                    if reserved_fields {
                        let reserved = usize::from(info.band_count.saturating_sub(1))
                            .checked_mul(9)
                            .ok_or(Eac3Error::FrameSizeOverflow)?;
                        read_zero_bits(bits, reserved)?;
                    }
                    if channel > first_channel {
                        read_zero_bits(bits, 1)?;
                    }
                    first_coordinates[channel] = false;
                } else {
                    first_coordinates[channel] = true;
                }
            }
            Ok(CouplingInformation::Enhanced(info))
        }
    }
}

fn parse_following_channel_bandwidths(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    block_index: usize,
    coupling: Option<&CouplingInformation>,
    spx: Option<&SpectralExtensionInformation>,
    previous: &AudioBlockState,
) -> Result<(Vec<Option<u8>>, Vec<usize>), Eac3Error> {
    let channels = usize::from(frame.full_bandwidth_channels);
    let mut codes = Vec::with_capacity(channels);
    let mut ends = Vec::with_capacity(channels);
    for channel in 0..channels {
        let coupled = channel_uses_coupling(coupling, channel);
        let spx_active = spx
            .and_then(|value| value.channel_in_use.get(channel))
            .copied()
            .unwrap_or(false);
        if frame.channel_exponent_strategy[block_index][channel] != 0 && !coupled && !spx_active {
            let code = read_u8(bits, 6)?;
            codes.push(Some(code));
            ends.push(channel_end_mantissa(code)?);
        } else if coupled {
            let end = coupling_end_mantissa(coupling, channel)?;
            codes.push(None);
            ends.push(end);
        } else if spx_active {
            let end = spx_end_mantissa(spx, channel)?;
            codes.push(None);
            ends.push(end);
        } else {
            codes.push(None);
            ends.push(
                *previous
                    .channel_end_mantissas
                    .get(channel)
                    .ok_or(Eac3Error::FrameSizeOverflow)?,
            );
        }
    }
    Ok((codes, ends))
}

fn coupling_end_mantissa(
    coupling: Option<&CouplingInformation>,
    channel: usize,
) -> Result<usize, Eac3Error> {
    let Some(coupling) = coupling else {
        return Err(Eac3Error::FrameSizeOverflow);
    };
    let active = match coupling {
        CouplingInformation::Standard(info) => info.channel_in_use[channel],
        CouplingInformation::Enhanced(info) => info.channel_in_use[channel],
    };
    if !active {
        return Err(Eac3Error::FrameSizeOverflow);
    }
    match coupling {
        // E.2.3.3 uses 6.1.3 for standard coupling: coupled full-bandwidth channel
        // exponents stop at cplstrtmant, in both AC-3 and E-AC-3.
        CouplingInformation::Standard(info) => usize::from(info.begin_frequency_code)
            .checked_mul(12)
            .and_then(|value| value.checked_add(37))
            .ok_or(Eac3Error::InvalidCouplingRange {
                begin: i16::from(info.begin_frequency_code),
                end: i16::from(info.end_frequency_code),
            }),
        CouplingInformation::Enhanced(info) => ENHANCED_COUPLING_SUBBAND_MANTISSA
            .get(usize::from(info.end_subband))
            .copied()
            .ok_or(Eac3Error::InvalidCouplingRange {
                begin: i16::from(info.begin_subband),
                end: i16::from(info.end_subband),
            }),
    }
}

fn spx_end_mantissa(
    spx: Option<&SpectralExtensionInformation>,
    channel: usize,
) -> Result<usize, Eac3Error> {
    let Some(spx) = spx else {
        return Err(Eac3Error::FrameSizeOverflow);
    };
    if !spx.channel_in_use.get(channel).copied().unwrap_or(false) {
        return Err(Eac3Error::FrameSizeOverflow);
    }
    SPX_SUBBAND_MANTISSA
        .get(usize::from(spx.begin_subband))
        .copied()
        .ok_or(Eac3Error::InvalidSpectralExtensionRange {
            begin: spx.begin_subband,
            end: spx.end_subband,
        })
}

fn parse_following_coupling_exponents(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    block_index: usize,
    coupling: Option<&CouplingInformation>,
    previous: Option<&ExponentInformation>,
) -> Result<Option<ExponentInformation>, Eac3Error> {
    let Some(coupling) = coupling else {
        return Ok(None);
    };
    if frame.coupling_exponent_strategy[block_index] == 0 {
        return previous
            .cloned()
            .map(Some)
            .ok_or(Eac3Error::FrameSizeOverflow);
    }
    parse_coupling_exponents_for_strategy(
        bits,
        frame.coupling_exponent_strategy[block_index],
        coupling,
    )
    .map(Some)
}

fn parse_coupling_exponents_for_strategy(
    bits: &mut BitReader<'_>,
    strategy: u8,
    coupling: &CouplingInformation,
) -> Result<ExponentInformation, Eac3Error> {
    let (start_mantissa, end_mantissa) = match coupling {
        CouplingInformation::Standard(value) => {
            let start = usize::from(value.begin_frequency_code)
                .checked_mul(12)
                .and_then(|value| value.checked_add(37))
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            let end_code = i16::from(value.end_frequency_code) + 3;
            let end_code =
                usize::try_from(end_code).map_err(|_| Eac3Error::InvalidCouplingRange {
                    begin: i16::from(value.begin_frequency_code),
                    end: i16::from(value.end_frequency_code),
                })?;
            let end = end_code
                .checked_mul(12)
                .and_then(|value| value.checked_add(37))
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            (start, end)
        }
        CouplingInformation::Enhanced(value) => (
            *ENHANCED_COUPLING_SUBBAND_MANTISSA
                .get(usize::from(value.begin_subband))
                .ok_or(Eac3Error::InvalidCouplingRange {
                    begin: i16::from(value.begin_subband),
                    end: i16::from(value.end_subband),
                })?,
            *ENHANCED_COUPLING_SUBBAND_MANTISSA
                .get(usize::from(value.end_subband))
                .ok_or(Eac3Error::InvalidCouplingRange {
                    begin: i16::from(value.begin_subband),
                    end: i16::from(value.end_subband),
                })?,
        ),
    };
    let initial_exponent = read_u8(bits, 4)?
        .checked_mul(2)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let length =
        end_mantissa
            .checked_sub(start_mantissa)
            .ok_or(Eac3Error::InvalidCouplingRange {
                begin: i16::try_from(start_mantissa).unwrap_or(i16::MAX),
                end: i16::try_from(end_mantissa).unwrap_or(i16::MAX),
            })?;
    let decoded_length = length.checked_add(1).ok_or(Eac3Error::FrameSizeOverflow)?;
    let group_count = channel_exponent_group_count(decoded_length, strategy)?;
    let grouped_exponents = read_grouped_exponents(bits, group_count)?;
    let mut decoded = decode_exponents(
        initial_exponent,
        &grouped_exponents,
        strategy,
        decoded_length,
    )?;
    decoded.remove(0);
    Ok(ExponentInformation {
        strategy,
        initial_exponent,
        grouped_exponents,
        start_mantissa,
        end_mantissa,
        decoded,
        gain_range: None,
    })
}

fn parse_following_channel_exponents(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    block_index: usize,
    end_mantissas: &[usize],
    previous: &[Option<ExponentInformation>],
) -> Result<Vec<Option<ExponentInformation>>, Eac3Error> {
    end_mantissas
        .iter()
        .copied()
        .enumerate()
        .map(|(channel, end_mantissa)| {
            let strategy = frame.channel_exponent_strategy[block_index][channel];
            if strategy == 0 {
                return previous
                    .get(channel)
                    .and_then(Clone::clone)
                    .map(Some)
                    .ok_or(Eac3Error::FrameSizeOverflow);
            }
            let initial_exponent = read_u8(bits, 4)?;
            let group_count = channel_exponent_group_count(end_mantissa, strategy)?;
            let grouped_exponents = read_grouped_exponents(bits, group_count)?;
            let decoded =
                decode_exponents(initial_exponent, &grouped_exponents, strategy, end_mantissa)?;
            let gain_range = read_u8(bits, 2)?;
            Ok(Some(ExponentInformation {
                strategy,
                initial_exponent,
                grouped_exponents,
                start_mantissa: 0,
                end_mantissa,
                decoded,
                gain_range: Some(gain_range),
            }))
        })
        .collect()
}

fn parse_following_lfe_exponents(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    block_index: usize,
    previous: Option<&ExponentInformation>,
) -> Result<Option<ExponentInformation>, Eac3Error> {
    if !frame.bsi.lfe_on {
        return Ok(None);
    }
    if !frame.lfe_exponent_strategy[block_index] {
        return previous
            .cloned()
            .map(Some)
            .ok_or(Eac3Error::FrameSizeOverflow);
    }
    let initial_exponent = read_u8(bits, 4)?;
    let grouped_exponents = read_grouped_exponents(bits, 2)?;
    let decoded = decode_exponents(initial_exponent, &grouped_exponents, 1, 7)?;
    Ok(Some(ExponentInformation {
        strategy: 1,
        initial_exponent,
        grouped_exponents,
        start_mantissa: 0,
        end_mantissa: 7,
        decoded,
        gain_range: None,
    }))
}

fn parse_following_snr_offsets(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    block_index: usize,
    coupling: Option<&CouplingInformation>,
    channels: usize,
    previous: Option<&SnrOffsets>,
) -> Result<Option<SnrOffsets>, Eac3Error> {
    if frame.snr_offset_strategy == 0 {
        return Ok(None);
    }
    let exists = if block_index == 0 {
        true
    } else {
        bits.read_bit()?
    };
    if !exists {
        return Ok(None);
    }
    let coarse_code = read_u8(bits, 6)?;
    let (coupling_fine_code, channel_fine_codes, lfe_fine_code) = if frame.snr_offset_strategy == 1
    {
        let fine = read_u8(bits, 4)?;
        (
            coupling.map(|_| fine),
            vec![fine; channels],
            frame.bsi.lfe_on.then_some(fine),
        )
    } else {
        let coupling_fine = coupling.map(|_| read_u8(bits, 4)).transpose()?;
        let channel_fine = (0..channels)
            .map(|_| read_u8(bits, 4))
            .collect::<Result<Vec<_>, _>>()?;
        let lfe_fine = frame.bsi.lfe_on.then(|| read_u8(bits, 4)).transpose()?;
        (coupling_fine, channel_fine, lfe_fine)
    };
    let value = SnrOffsets {
        coarse_code,
        coupling_fine_code,
        channel_fine_codes,
        lfe_fine_code,
    };
    if block_index > 0 && previous.is_none() {
        return Err(Eac3Error::FrameSizeOverflow);
    }
    Ok(Some(value))
}

fn parse_following_coupling_leak(
    bits: &mut BitReader<'_>,
    coupling: Option<&CouplingInformation>,
    first_leak: bool,
    previous: Option<CouplingLeak>,
) -> Result<Option<CouplingLeak>, Eac3Error> {
    let Some(_) = coupling else {
        return Ok(None);
    };
    if first_leak || bits.read_bit()? {
        Ok(Some(CouplingLeak {
            fast_code: read_u8(bits, 3)?,
            slow_code: read_u8(bits, 3)?,
        }))
    } else {
        previous.ok_or(Eac3Error::FrameSizeOverflow).map(Some)
    }
}

fn parse_following_delta_bit_allocation(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    coupling: Option<&CouplingInformation>,
    channels: usize,
    previous: Option<&DeltaBitAllocation>,
) -> Result<Option<DeltaBitAllocation>, Eac3Error> {
    if !frame.syntax.delta_bit_allocation() {
        return Ok(None);
    }
    if !bits.read_bit()? {
        return Ok(Some(no_delta_allocation_for(coupling, channels)));
    }
    let coupling_strategy = coupling.map(|_| read_u8(bits, 2)).transpose()?;
    let channel_strategies = (0..channels)
        .map(|_| read_u8(bits, 2))
        .collect::<Result<Vec<_>, _>>()?;
    let coupling = coupling_strategy
        .map(|strategy| {
            parse_following_delta_element(
                bits,
                strategy,
                previous.and_then(|v| v.coupling.as_ref()),
            )
        })
        .transpose()?
        .flatten();
    let channels = channel_strategies
        .into_iter()
        .enumerate()
        .map(|(channel, strategy)| {
            parse_following_delta_element(
                bits,
                strategy,
                previous.and_then(|value| value.channels.get(channel)),
            )
        })
        .collect::<Result<Vec<Option<_>>, _>>()?
        .into_iter()
        .map(|value| value.ok_or(Eac3Error::FrameSizeOverflow))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(DeltaBitAllocation { coupling, channels }))
}

fn parse_following_delta_element(
    bits: &mut BitReader<'_>,
    strategy: u8,
    previous: Option<&DeltaBitAllocationElement>,
) -> Result<Option<DeltaBitAllocationElement>, Eac3Error> {
    match strategy {
        0 => previous
            .cloned()
            .map(Some)
            .ok_or(Eac3Error::FrameSizeOverflow),
        1 => parse_delta_element(bits, strategy).map(Some),
        2 => Ok(Some(no_delta_allocation())),
        actual => Err(Eac3Error::InvalidDeltaBitAllocationStrategy { actual }),
    }
}

fn no_delta_allocation_for(
    coupling: Option<&CouplingInformation>,
    channels: usize,
) -> DeltaBitAllocation {
    DeltaBitAllocation {
        coupling: coupling.map(|_| no_delta_allocation()),
        channels: (0..channels).map(|_| no_delta_allocation()).collect(),
    }
}

fn parse_first_prefix_reader(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
) -> Result<AudioBlockPrefix, Eac3Error> {
    let channels = usize::from(frame.full_bandwidth_channels);
    let block_switch = read_flags_or_default(bits, channels, frame.syntax.block_switch(), false)?;
    let dither = read_flags_or_default(bits, channels, frame.syntax.dither(), true)?;
    let dynamic_range = read_optional_u8(bits, 8)?;
    let dynamic_range_2 = if frame.bsi.audio_coding_mode == 0 {
        read_optional_u8(bits, 8)?
    } else {
        None
    };
    let spectral_extension = if bits.read_bit()? {
        Some(parse_first_spx(bits, frame, channels)?)
    } else {
        None
    };
    let coupling = if frame.coupling_in_use[0] {
        Some(parse_first_coupling(
            bits,
            frame,
            channels,
            spectral_extension.as_ref(),
        )?)
    } else {
        None
    };
    let rematrix_flags = if frame.bsi.audio_coding_mode == 2 {
        read_flags_or_default(
            bits,
            usize::from(rematrix_band_count(
                coupling.as_ref(),
                spectral_extension.as_ref(),
            )),
            true,
            false,
        )?
    } else {
        Vec::new()
    };
    let (channel_bandwidth_codes, channel_end_mantissas) = parse_channel_bandwidths(
        bits,
        coupling.as_ref(),
        spectral_extension.as_ref(),
        channels,
    )?;
    let coupling_exponents = parse_coupling_exponents(bits, frame, coupling.as_ref())?;
    let channel_exponents = parse_channel_exponents(bits, frame, &channel_end_mantissas)?;
    let lfe_exponents = parse_lfe_exponents(bits, frame)?;
    let bit_allocation_parameters = parse_bit_allocation_parameters(bits, frame)?;
    let snr_offsets = parse_snr_offsets(bits, frame, coupling.as_ref(), channels)?;
    let fast_gain_codes = parse_fast_gain_codes(bits, frame, coupling.as_ref(), channels)?;
    let converter_snr_offset = parse_converter_snr_offset(bits, frame)?;
    let coupling_leak = parse_first_coupling_leak(bits, coupling.as_ref())?;
    let delta_bit_allocation =
        parse_delta_bit_allocation(bits, frame, coupling.as_ref(), channels)?;
    let (skip_field, skip_field_start_offset_bits) = parse_skip_field(bits, frame)?;
    let frame_bits = frame
        .bsi
        .header
        .frame_size
        .checked_mul(8)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let next_offset_bits = frame_bits
        .checked_sub(bits.bits_remaining())
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    Ok(AudioBlockPrefix {
        block_switch,
        dither,
        dynamic_range,
        dynamic_range_2,
        spectral_extension,
        coupling,
        rematrix_flags,
        channel_bandwidth_codes,
        coupling_exponents,
        channel_exponents,
        lfe_exponents,
        bit_allocation_parameters,
        snr_offsets,
        fast_gain_codes,
        converter_snr_offset,
        coupling_leak,
        delta_bit_allocation,
        skip_field,
        skip_field_start_offset_bits,
        next_offset_bits,
    })
}

fn parse_channel_bandwidths(
    bits: &mut BitReader<'_>,
    coupling: Option<&CouplingInformation>,
    spx: Option<&SpectralExtensionInformation>,
    channels: usize,
) -> Result<(Vec<Option<u8>>, Vec<usize>), Eac3Error> {
    let mut codes = Vec::with_capacity(channels);
    let mut end_mantissas = Vec::with_capacity(channels);
    for channel in 0..channels {
        let coupling_end = match coupling {
            Some(CouplingInformation::Standard(value)) if value.channel_in_use[channel] => Some(
                usize::from(value.begin_frequency_code)
                    .checked_mul(12)
                    .and_then(|value| value.checked_add(37))
                    .ok_or(Eac3Error::FrameSizeOverflow)?,
            ),
            Some(CouplingInformation::Enhanced(value)) if value.channel_in_use[channel] => Some(
                *ENHANCED_COUPLING_SUBBAND_MANTISSA
                    .get(usize::from(value.begin_subband))
                    .ok_or(Eac3Error::InvalidCouplingRange {
                        begin: i16::from(value.begin_subband),
                        end: i16::from(value.end_subband),
                    })?,
            ),
            Some(CouplingInformation::Standard(_) | CouplingInformation::Enhanced(_)) | None => {
                None
            }
        };
        let spx_end = spx.and_then(|information| {
            information
                .channel_in_use
                .get(channel)
                .copied()
                .filter(|in_use| *in_use)
                .and_then(|_| {
                    SPX_SUBBAND_MANTISSA
                        .get(usize::from(information.begin_subband))
                        .copied()
                })
        });
        if let Some(end_mantissa) = coupling_end.or(spx_end) {
            codes.push(None);
            end_mantissas.push(end_mantissa);
        } else {
            let code = read_u8(bits, 6)?;
            codes.push(Some(code));
            end_mantissas.push(channel_end_mantissa(code)?);
        }
    }
    Ok((codes, end_mantissas))
}

fn parse_coupling_exponents(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    coupling: Option<&CouplingInformation>,
) -> Result<Option<ExponentInformation>, Eac3Error> {
    let Some(coupling) = coupling else {
        return Ok(None);
    };
    let strategy = frame.coupling_exponent_strategy[0];
    let (start_mantissa, end_mantissa) = match coupling {
        CouplingInformation::Standard(value) => {
            let start = usize::from(value.begin_frequency_code)
                .checked_mul(12)
                .and_then(|value| value.checked_add(37))
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            let end_code = i16::from(value.end_frequency_code) + 3;
            let end_code =
                usize::try_from(end_code).map_err(|_| Eac3Error::InvalidCouplingRange {
                    begin: i16::from(value.begin_frequency_code),
                    end: i16::from(value.end_frequency_code),
                })?;
            let end = end_code
                .checked_mul(12)
                .and_then(|value| value.checked_add(37))
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            (start, end)
        }
        CouplingInformation::Enhanced(value) => (
            *ENHANCED_COUPLING_SUBBAND_MANTISSA
                .get(usize::from(value.begin_subband))
                .ok_or(Eac3Error::InvalidCouplingRange {
                    begin: i16::from(value.begin_subband),
                    end: i16::from(value.end_subband),
                })?,
            *ENHANCED_COUPLING_SUBBAND_MANTISSA
                .get(usize::from(value.end_subband))
                .ok_or(Eac3Error::InvalidCouplingRange {
                    begin: i16::from(value.begin_subband),
                    end: i16::from(value.end_subband),
                })?,
        ),
    };
    let initial_exponent = read_u8(bits, 4)?
        .checked_mul(2)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let length =
        end_mantissa
            .checked_sub(start_mantissa)
            .ok_or(Eac3Error::InvalidCouplingRange {
                begin: i16::try_from(start_mantissa).unwrap_or(i16::MAX),
                end: i16::try_from(end_mantissa).unwrap_or(i16::MAX),
            })?;
    let decoded_length = length.checked_add(1).ok_or(Eac3Error::FrameSizeOverflow)?;
    let group_count = channel_exponent_group_count(decoded_length, strategy)?;
    let grouped_exponents = read_grouped_exponents(bits, group_count)?;
    let mut decoded = decode_exponents(
        initial_exponent,
        &grouped_exponents,
        strategy,
        decoded_length,
    )?;
    decoded.remove(0);
    Ok(Some(ExponentInformation {
        strategy,
        initial_exponent,
        grouped_exponents,
        start_mantissa,
        end_mantissa,
        decoded,
        gain_range: None,
    }))
}

fn parse_channel_exponents(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    end_mantissas: &[usize],
) -> Result<Vec<Option<ExponentInformation>>, Eac3Error> {
    end_mantissas
        .iter()
        .copied()
        .enumerate()
        .map(|(channel, end_mantissa)| {
            let strategy = frame.channel_exponent_strategy[0][channel];
            let initial_exponent = read_u8(bits, 4)?;
            let group_count = channel_exponent_group_count(end_mantissa, strategy)?;
            let grouped_exponents = read_grouped_exponents(bits, group_count)?;
            let decoded =
                decode_exponents(initial_exponent, &grouped_exponents, strategy, end_mantissa)?;
            let gain_range = read_u8(bits, 2)?;
            Ok(Some(ExponentInformation {
                strategy,
                initial_exponent,
                grouped_exponents,
                start_mantissa: 0,
                end_mantissa,
                decoded,
                gain_range: Some(gain_range),
            }))
        })
        .collect()
}

fn parse_lfe_exponents(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
) -> Result<Option<ExponentInformation>, Eac3Error> {
    if !frame.bsi.lfe_on {
        return Ok(None);
    }
    if !frame.lfe_exponent_strategy[0] {
        return Err(Eac3Error::InvalidExponentStrategy { actual: 0 });
    }
    let strategy = 1;
    let initial_exponent = read_u8(bits, 4)?;
    let grouped_exponents = read_grouped_exponents(bits, 2)?;
    let decoded = decode_exponents(initial_exponent, &grouped_exponents, strategy, 7)?;
    Ok(Some(ExponentInformation {
        strategy,
        initial_exponent,
        grouped_exponents,
        start_mantissa: 0,
        end_mantissa: 7,
        decoded,
        gain_range: None,
    }))
}

fn read_grouped_exponents(bits: &mut BitReader<'_>, count: usize) -> Result<Vec<u8>, Eac3Error> {
    (0..count).map(|_| read_u8(bits, 7)).collect()
}

fn parse_bit_allocation_parameters(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
) -> Result<Option<BitAllocationParameters>, Eac3Error> {
    if !frame.syntax.bit_allocation() {
        return Ok(Some(BitAllocationParameters {
            slow_decay_code: 2,
            fast_decay_code: 1,
            slow_gain_code: 1,
            db_per_bit_code: 2,
            floor_code: 7,
        }));
    }
    if !bits.read_bit()? {
        return Ok(None);
    }
    Ok(Some(BitAllocationParameters {
        slow_decay_code: read_u8(bits, 2)?,
        fast_decay_code: read_u8(bits, 2)?,
        slow_gain_code: read_u8(bits, 2)?,
        db_per_bit_code: read_u8(bits, 2)?,
        floor_code: read_u8(bits, 3)?,
    }))
}

fn parse_snr_offsets(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    coupling: Option<&CouplingInformation>,
    channels: usize,
) -> Result<Option<SnrOffsets>, Eac3Error> {
    let strategy = frame.snr_offset_strategy;
    if strategy == 0 {
        return Ok(None);
    }
    let coarse_code = read_u8(bits, 6)?;
    let (coupling_fine_code, channel_fine_codes, lfe_fine_code) = if strategy == 1 {
        let fine = read_u8(bits, 4)?;
        (
            coupling.map(|_| fine),
            vec![fine; channels],
            frame.bsi.lfe_on.then_some(fine),
        )
    } else {
        let coupling_fine = coupling.map(|_| read_u8(bits, 4)).transpose()?;
        let channel_fine = (0..channels)
            .map(|_| read_u8(bits, 4))
            .collect::<Result<Vec<_>, _>>()?;
        let lfe_fine = frame.bsi.lfe_on.then(|| read_u8(bits, 4)).transpose()?;
        (coupling_fine, channel_fine, lfe_fine)
    };
    Ok(Some(SnrOffsets {
        coarse_code,
        coupling_fine_code,
        channel_fine_codes,
        lfe_fine_code,
    }))
}

fn parse_fast_gain_codes(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    coupling: Option<&CouplingInformation>,
    channels: usize,
) -> Result<Option<FastGainCodes>, Eac3Error> {
    let new_codes = frame.syntax.frame_fast_gain() && bits.read_bit()?;
    if !new_codes {
        return Ok(Some(FastGainCodes {
            coupling: coupling.map(|_| 4),
            channels: vec![4; channels],
            lfe: frame.bsi.lfe_on.then_some(4),
        }));
    }
    let coupling_code = coupling.map(|_| read_u8(bits, 3)).transpose()?;
    let channel_codes = (0..channels)
        .map(|_| read_u8(bits, 3))
        .collect::<Result<Vec<_>, _>>()?;
    let lfe_code = frame.bsi.lfe_on.then(|| read_u8(bits, 3)).transpose()?;
    Ok(Some(FastGainCodes {
        coupling: coupling_code,
        channels: channel_codes,
        lfe: lfe_code,
    }))
}

fn parse_converter_snr_offset(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
) -> Result<Option<u16>, Eac3Error> {
    if frame.bsi.header.stream_type != StreamType::Independent || !bits.read_bit()? {
        return Ok(None);
    }
    u16::try_from(bits.read_bits(10)?)
        .map(Some)
        .map_err(|_| Eac3Error::FrameSizeOverflow)
}

fn parse_first_coupling_leak(
    bits: &mut BitReader<'_>,
    coupling: Option<&CouplingInformation>,
) -> Result<Option<CouplingLeak>, Eac3Error> {
    if coupling.is_none() {
        return Ok(None);
    }
    Ok(Some(CouplingLeak {
        fast_code: read_u8(bits, 3)?,
        slow_code: read_u8(bits, 3)?,
    }))
}

fn parse_delta_bit_allocation(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    coupling: Option<&CouplingInformation>,
    channels: usize,
) -> Result<Option<DeltaBitAllocation>, Eac3Error> {
    if !frame.syntax.delta_bit_allocation() {
        return Ok(None);
    }
    if !bits.read_bit()? {
        return Ok(Some(DeltaBitAllocation {
            coupling: coupling.map(|_| no_delta_allocation()),
            channels: (0..channels).map(|_| no_delta_allocation()).collect(),
        }));
    }
    let coupling_strategy = coupling.map(|_| read_delta_strategy(bits)).transpose()?;
    let channel_strategies = (0..channels)
        .map(|_| read_delta_strategy(bits))
        .collect::<Result<Vec<_>, _>>()?;
    let coupling = coupling_strategy
        .map(|strategy| parse_delta_element(bits, strategy))
        .transpose()?;
    let channels = channel_strategies
        .into_iter()
        .map(|strategy| parse_delta_element(bits, strategy))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Some(DeltaBitAllocation { coupling, channels }))
}

fn read_delta_strategy(bits: &mut BitReader<'_>) -> Result<u8, Eac3Error> {
    let strategy = read_u8(bits, 2)?;
    if !matches!(strategy, 1 | 2) {
        return Err(Eac3Error::InvalidDeltaBitAllocationStrategy { actual: strategy });
    }
    Ok(strategy)
}

fn parse_delta_element(
    bits: &mut BitReader<'_>,
    strategy: u8,
) -> Result<DeltaBitAllocationElement, Eac3Error> {
    let segments = if strategy == 1 {
        let count = usize::from(read_u8(bits, 3)?) + 1;
        let mut segments = Vec::with_capacity(count);
        let mut previous_end = 0;
        for _ in 0..count {
            let segment = DeltaBitAllocationSegment {
                offset: read_u8(bits, 5)?,
                length: read_u8(bits, 4)?,
                delta: read_u8(bits, 3)?,
            };
            previous_end = segment.band_range(previous_end)?.end;
            segments.push(segment);
        }
        segments
    } else {
        Vec::new()
    };
    Ok(DeltaBitAllocationElement { strategy, segments })
}

fn no_delta_allocation() -> DeltaBitAllocationElement {
    DeltaBitAllocationElement {
        strategy: 2,
        segments: Vec::new(),
    }
}

fn parse_skip_field(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
) -> Result<(Option<AuxiliaryData>, Option<usize>), Eac3Error> {
    if !frame.syntax.skip_field() || !bits.read_bit()? {
        return Ok((None, None));
    }
    let byte_len = usize::try_from(bits.read_bits(9)?).map_err(|_| Eac3Error::FrameSizeOverflow)?;
    let frame_bits = frame
        .bsi
        .header
        .frame_size
        .checked_mul(8)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let start_offset_bits = frame_bits
        .checked_sub(bits.bits_remaining())
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let bit_len = byte_len
        .checked_mul(8)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let bytes = (0..byte_len)
        .map(|_| read_u8(bits, 8))
        .collect::<Result<Vec<_>, _>>()?;
    Ok((
        Some(AuxiliaryData { bit_len, bytes }),
        Some(start_offset_bits),
    ))
}

fn rematrix_band_count(
    coupling: Option<&CouplingInformation>,
    spx: Option<&SpectralExtensionInformation>,
) -> u8 {
    match coupling {
        Some(CouplingInformation::Enhanced(info)) => match info.begin_frequency_code {
            0 => 0,
            1 => 1,
            2 => 2,
            3 | 4 => 3,
            _ => 4,
        },
        Some(CouplingInformation::Standard(info)) => match info.begin_frequency_code {
            0 => 2,
            1 | 2 => 3,
            _ => 4,
        },
        None => match spx {
            Some(info) if info.begin_frequency_code < 2 => 3,
            Some(_) | None => 4,
        },
    }
}

fn parse_first_spx(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    channels: usize,
) -> Result<SpectralExtensionInformation, Eac3Error> {
    let channel_in_use = if frame.bsi.audio_coding_mode == 1 {
        vec![true]
    } else {
        read_flags_or_default(bits, channels, true, false)?
    };
    let start_copy_frequency_code = read_u8(bits, 2)?;
    let begin_code = read_u8(bits, 3)?;
    let end_code = read_u8(bits, 3)?;
    let (begin_subband, end_subband) = spx_subband_range(begin_code, end_code)?;
    let mut band_structure = DEFAULT_SPX_BAND_STRUCTURE;
    if bits.read_bit()? {
        for subband in begin_subband + 1..end_subband {
            band_structure[usize::from(subband)] = bits.read_bit()?;
        }
    }
    let additional_bands = (begin_subband + 1..end_subband)
        .filter(|subband| !band_structure[usize::from(*subband)])
        .count();
    let band_count = u8::try_from(additional_bands)
        .map_err(|_| Eac3Error::FrameSizeOverflow)?
        .checked_add(1)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let mut coordinates = vec![None; channels];
    for (channel, in_use) in channel_in_use.iter().copied().enumerate() {
        if in_use {
            coordinates[channel] = Some(read_spx_coordinates(bits, band_count)?);
        }
    }
    Ok(SpectralExtensionInformation {
        channel_in_use,
        start_copy_frequency_code,
        begin_frequency_code: begin_code,
        begin_subband,
        end_subband,
        band_structure,
        band_count,
        coordinates,
    })
}

fn parse_first_coupling(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    channels: usize,
    spx: Option<&SpectralExtensionInformation>,
) -> Result<CouplingInformation, Eac3Error> {
    let enhanced = bits.read_bit()?;
    let channel_in_use = if frame.bsi.audio_coding_mode == 2 {
        vec![true, true]
    } else {
        read_flags_or_default(bits, channels, true, false)?
    };
    if enhanced {
        parse_enhanced_coupling(bits, channel_in_use, spx).map(CouplingInformation::Enhanced)
    } else {
        parse_standard_coupling(bits, frame, channel_in_use, spx).map(CouplingInformation::Standard)
    }
}

// Table E.1.12 is indexed by absolute subband; StandardCouplingInformation
// stores the active structure relative to cplbegf. Its first band always starts
// independently, without changing the cached boundary at the active origin.
// E.1.3.3.15 retains earlier boundaries when cplbndstrce is zero.
fn standard_coupling_structure(
    absolute: &[bool; 18],
    begin: u8,
    end: i8,
    subband_count: u8,
) -> Result<[bool; 18], Eac3Error> {
    let start = usize::from(begin);
    let count = usize::from(subband_count);
    let boundaries = absolute
        .get(start..start + count)
        .ok_or(Eac3Error::InvalidCouplingRange {
            begin: i16::from(begin),
            end: i16::from(end),
        })?;
    let mut relative = [false; 18];
    relative[1..count].copy_from_slice(&boundaries[1..]);
    Ok(relative)
}

fn parse_standard_coupling(
    bits: &mut BitReader<'_>,
    frame: &AudioFrameInformation,
    channel_in_use: Vec<bool>,
    spx: Option<&SpectralExtensionInformation>,
) -> Result<StandardCouplingInformation, Eac3Error> {
    let phase_flags_in_use = frame.bsi.audio_coding_mode == 2 && bits.read_bit()?;
    let begin_frequency_code = read_u8(bits, 4)?;
    let end_frequency_code = if let Some(spx) = spx {
        let code =
            i8::try_from(spx.begin_frequency_code).map_err(|_| Eac3Error::FrameSizeOverflow)?;
        if code < 6 { code - 2 } else { code * 2 - 7 }
    } else {
        i8::try_from(read_u8(bits, 4)?).map_err(|_| Eac3Error::FrameSizeOverflow)?
    };
    let begin = i16::from(begin_frequency_code);
    let end = i16::from(end_frequency_code);
    let subband_count = 3_i16 + end - begin;
    if !(1..=18).contains(&subband_count) {
        return Err(Eac3Error::InvalidCouplingRange { begin, end });
    }
    let subband_count = u8::try_from(subband_count).map_err(|_| Eac3Error::FrameSizeOverflow)?;
    let mut band_structure = standard_coupling_structure(
        &DEFAULT_STANDARD_COUPLING_STRUCTURE,
        begin_frequency_code,
        end_frequency_code,
        subband_count,
    )?;
    if bits.read_bit()? {
        for band in 1..subband_count {
            band_structure[usize::from(band)] = bits.read_bit()?;
        }
    }
    let band_count = count_unmerged(&band_structure[..usize::from(subband_count)])?;
    let mut coordinates = vec![None; channel_in_use.len()];
    for (channel, in_use) in channel_in_use.iter().copied().enumerate() {
        if in_use {
            let master = read_u8(bits, 2)?;
            let mut bands = Vec::with_capacity(usize::from(band_count));
            for _ in 0..band_count {
                bands.push((read_u8(bits, 4)?, read_u8(bits, 4)?));
            }
            coordinates[channel] = Some(StandardCouplingCoordinates { master, bands });
        }
    }
    let phase_flags = if phase_flags_in_use && coordinates.iter().any(Option::is_some) {
        read_flags_or_default(bits, usize::from(band_count), true, false)?
    } else {
        Vec::new()
    };
    Ok(StandardCouplingInformation {
        channel_in_use,
        phase_flags_in_use,
        begin_frequency_code,
        end_frequency_code,
        subband_count,
        band_structure,
        band_count,
        coordinates,
        phase_flags,
    })
}

fn parse_enhanced_coupling(
    bits: &mut BitReader<'_>,
    channel_in_use: Vec<bool>,
    spx: Option<&SpectralExtensionInformation>,
) -> Result<EnhancedCouplingInformation, Eac3Error> {
    let begin_frequency_code = read_u8(bits, 4)?;
    let begin_subband = if begin_frequency_code < 3 {
        begin_frequency_code * 2
    } else if begin_frequency_code < 13 {
        begin_frequency_code + 2
    } else {
        begin_frequency_code * 2 - 10
    };
    let end_subband = if let Some(spx) = spx {
        if spx.begin_frequency_code < 6 {
            spx.begin_frequency_code + 5
        } else {
            spx.begin_frequency_code * 2
        }
    } else {
        read_u8(bits, 4)? + 7
    };
    if begin_subband >= end_subband || end_subband > 22 {
        return Err(Eac3Error::InvalidCouplingRange {
            begin: i16::from(begin_subband),
            end: i16::from(end_subband),
        });
    }
    let mut band_structure = DEFAULT_ENHANCED_COUPLING_STRUCTURE;
    if bits.read_bit()? {
        for subband in (begin_subband + 1).max(9)..end_subband {
            band_structure[usize::from(subband)] = bits.read_bit()?;
        }
    }
    let band_count =
        count_unmerged(&band_structure[usize::from(begin_subband)..usize::from(end_subband)])?;
    read_zero_bits(bits, 1)?;
    let first_channel = channel_in_use.iter().position(|in_use| *in_use).ok_or(
        Eac3Error::InvalidCouplingRange {
            begin: i16::from(begin_subband),
            end: i16::from(end_subband),
        },
    )?;
    let mut amplitudes = vec![None; channel_in_use.len()];
    for (channel, in_use) in channel_in_use.iter().copied().enumerate() {
        if in_use {
            let mut values = Vec::with_capacity(usize::from(band_count));
            for _ in 0..band_count {
                values.push(read_u8(bits, 5)?);
            }
            amplitudes[channel] = Some(values);
            if channel > first_channel {
                let reserved = usize::from(band_count.saturating_sub(1))
                    .checked_mul(9)
                    .ok_or(Eac3Error::FrameSizeOverflow)?;
                read_zero_bits(bits, reserved)?;
                read_zero_bits(bits, 1)?;
            }
        }
    }
    Ok(EnhancedCouplingInformation {
        channel_in_use,
        begin_frequency_code,
        begin_subband,
        end_subband,
        band_structure,
        band_count,
        amplitudes,
    })
}

fn count_unmerged(structure: &[bool]) -> Result<u8, Eac3Error> {
    u8::try_from(structure.iter().filter(|merged| !**merged).count())
        .map_err(|_| Eac3Error::FrameSizeOverflow)
}

fn read_zero_bits(bits: &mut BitReader<'_>, count: usize) -> Result<(), Eac3Error> {
    for _ in 0..count {
        if bits.read_bit()? {
            return Err(Eac3Error::NonzeroReservedData);
        }
    }
    Ok(())
}

fn read_spx_coordinates(
    bits: &mut BitReader<'_>,
    band_count: u8,
) -> Result<SpectralExtensionCoordinates, Eac3Error> {
    let blend = read_u8(bits, 5)?;
    let master = read_u8(bits, 2)?;
    let mut bands = Vec::with_capacity(usize::from(band_count));
    for _ in 0..band_count {
        bands.push((read_u8(bits, 4)?, read_u8(bits, 2)?));
    }
    Ok(SpectralExtensionCoordinates {
        blend,
        master,
        bands,
    })
}

fn read_flags_or_default(
    bits: &mut BitReader<'_>,
    count: usize,
    encoded: bool,
    default: bool,
) -> Result<Vec<bool>, Eac3Error> {
    if !encoded {
        return Ok(vec![default; count]);
    }
    (0..count)
        .map(|_| bits.read_bit().map_err(Eac3Error::from))
        .collect()
}

fn read_optional_u8(bits: &mut BitReader<'_>, width: u8) -> Result<Option<u8>, Eac3Error> {
    if bits.read_bit()? {
        Ok(Some(read_u8(bits, width)?))
    } else {
        Ok(None)
    }
}

fn read_u8(bits: &mut BitReader<'_>, width: u8) -> Result<u8, Eac3Error> {
    u8::try_from(bits.read_bits(width)?).map_err(|_| Eac3Error::FrameSizeOverflow)
}

#[cfg(test)]
mod tests {
    use super::{AudioBlockMantissaFailure, ExponentInformation, consume_conventional_mantissas};
    use crate::{Eac3Error, MantissaElement};
    use openjoc_bitio::{BitRead, BitReader};

    fn coupling_test_bits(fields: &[(u64, u8)]) -> Vec<u8> {
        let mut bits = Vec::new();
        for &(value, width) in fields {
            for shift in (0..width).rev() {
                bits.push((value >> shift) & 1 != 0);
            }
        }
        let mut bytes = vec![0; bits.len().div_ceil(8)];
        for (index, bit) in bits.into_iter().enumerate() {
            bytes[index / 8] |= u8::from(bit) << (7 - index % 8);
        }
        bytes
    }

    #[test]
    fn standard_coupling_retains_explicit_structure_when_omitted() {
        let frame =
            crate::parse_audio_frame(include_bytes!("../tests/fixtures/coupling/acmod5.eac3"))
                .unwrap();
        let mut structure = super::DEFAULT_STANDARD_COUPLING_STRUCTURE;
        let explicit = coupling_test_bits(&[(0, 1), (15, 4), (7, 4), (9, 4), (1, 1), (0b0101, 4)]);
        let omitted = coupling_test_bits(&[(0, 1), (15, 4), (7, 4), (9, 4), (0, 1)]);
        let super::CouplingInformation::Standard(first) = super::parse_following_coupling_strategy(
            &mut BitReader::new(&explicit),
            &frame,
            4,
            None,
            &mut structure,
        )
        .unwrap() else {
            panic!("standard coupling")
        };
        let super::CouplingInformation::Standard(next) = super::parse_following_coupling_strategy(
            &mut BitReader::new(&omitted),
            &frame,
            4,
            None,
            &mut structure,
        )
        .unwrap() else {
            panic!("standard coupling")
        };
        assert_eq!(
            &first.band_structure[..5],
            &[false, false, true, false, true]
        );
        assert_eq!(next.band_structure, first.band_structure);
    }

    fn check_following_standard_structure(
        structure: &mut [bool; 18],
        begin: u8,
        end: u8,
        explicit: Option<&[bool]>,
        expected: &[bool],
    ) {
        let frame =
            crate::parse_audio_frame(include_bytes!("../tests/fixtures/coupling/acmod5.eac3"))
                .unwrap();
        let bands = expected.iter().filter(|&&merged| !merged).count();
        let mut fields = vec![
            (0, 1),
            (15, 4), // standard; four participating channels
            (u64::from(begin), 4),
            (u64::from(end), 4),
            (u64::from(explicit.is_some()), 1),
        ];
        if let Some(flags) = explicit {
            assert_eq!(flags.len(), expected.len() - 1);
            fields.extend(flags.iter().map(|&flag| (u64::from(flag), 1)));
        }
        for _ in 0..4 {
            fields.push((1, 1)); // cplcoe: replace coordinates after a strategy change
            fields.push((2, 2)); // master
            fields.extend((0..bands).map(|band| (0x30 + band as u64, 8)));
        }
        fields.push((0x5a, 8)); // next syntax field, not coordinate data
        let bytes = coupling_test_bits(&fields);
        let mut bits = BitReader::new(&bytes);
        let value = super::parse_following_coupling_strategy(&mut bits, &frame, 4, None, structure)
            .unwrap();
        let super::CouplingInformation::Standard(info) =
            super::parse_following_coupling_coordinates(&mut bits, &frame, value, &mut [false; 4])
                .unwrap()
        else {
            panic!("standard coupling");
        };
        assert_eq!(&info.band_structure[..expected.len()], expected);
        assert_eq!(usize::from(info.band_count), bands);
        for coordinate in info.coordinates.iter().flatten() {
            assert_eq!(coordinate.master, 2);
            assert_eq!(
                coordinate.bands,
                (0..bands).map(|band| (3, band as u8)).collect::<Vec<_>>()
            );
        }
        assert_eq!(bits.read_bits(8).unwrap(), 0x5a);
        let consumed: usize = fields.iter().map(|&(_, width)| usize::from(width)).sum();
        assert_eq!(bits.bits_remaining(), bytes.len() * 8 - consumed);
    }

    #[test]
    fn standard_coupling_retains_absolute_boundaries_across_range_changes() {
        let mut structure = super::DEFAULT_STANDARD_COUPLING_STRUCTURE;
        check_following_standard_structure(
            &mut structure,
            7,
            9,
            Some(&[false, true, false, true]),
            &[false, false, true, false, true],
        );
        check_following_standard_structure(&mut structure, 8, 9, None, &[false, true, false, true]);
        // Absolute boundary 9 is implicitly independent in this view only.
        check_following_standard_structure(&mut structure, 9, 9, None, &[false, false, true]);
        check_following_standard_structure(&mut structure, 8, 9, None, &[false, true, false, true]);
        check_following_standard_structure(&mut structure, 7, 7, None, &[false, false, true]);
        check_following_standard_structure(
            &mut structure,
            7,
            9,
            None,
            &[false, false, true, false, true],
        );
        // Newly exposed boundaries still have their Table E.1.12 defaults.
        check_following_standard_structure(
            &mut structure,
            6,
            10,
            None,
            &[false, false, false, true, false, true, false],
        );
    }

    #[test]
    fn standard_coupling_explicit_update_changes_only_transmitted_boundaries() {
        let mut structure = super::DEFAULT_STANDARD_COUPLING_STRUCTURE;
        check_following_standard_structure(
            &mut structure,
            7,
            9,
            Some(&[false, true, false, true]),
            &[false, false, true, false, true],
        );
        check_following_standard_structure(
            &mut structure,
            9,
            9,
            Some(&[true, false]),
            &[false, true, false],
        );
        check_following_standard_structure(
            &mut structure,
            7,
            9,
            None,
            &[false, false, true, true, false],
        );
        // A one-subband explicit structure carries no boundaries to replace.
        check_following_standard_structure(&mut structure, 9, 7, Some(&[]), &[false]);
        check_following_standard_structure(
            &mut structure,
            7,
            9,
            None,
            &[false, false, true, true, false],
        );
    }

    #[test]
    fn standard_coupling_cache_is_seeded_independently_of_active_coupling() {
        let bytes = include_bytes!("../tests/fixtures/coupling/acmod5.eac3");
        let frame = crate::parse_audio_frame(bytes).unwrap();
        let mut prefix = super::parse_first_audio_block_prefix(bytes).unwrap();
        let mut state = super::AudioBlockState::new(4);
        // First use may occur after initially inactive blocks.
        check_following_standard_structure(
            &mut state.standard_coupling_structure,
            7,
            9,
            None,
            &[false, true, false, true, true],
        );
        let Some(super::CouplingInformation::Standard(info)) = &mut prefix.coupling else {
            panic!("standard coupling");
        };
        info.begin_frequency_code = 7;
        info.end_frequency_code = 9;
        info.subband_count = 5;
        info.band_structure = [false; 18];
        info.band_structure[2] = true;
        info.band_structure[4] = true;
        info.band_count = 3;
        state.seed_first(&prefix, &frame).unwrap();
        // Model the inactive coupling state without running unrelated exponent
        // syntax. This specifically tests the cache's independent lifetime.
        state.coupling = None;
        state.first_coupling_coordinates.fill(true);
        check_following_standard_structure(
            &mut state.standard_coupling_structure,
            7,
            9,
            None,
            &[false, false, true, false, true],
        );
        // Seeding must also preserve the implicit origin's absolute default.
        // Absolute boundary 8 is one even though every relative view starts zero.
        let Some(super::CouplingInformation::Standard(info)) = &mut prefix.coupling else {
            panic!("standard coupling");
        };
        info.begin_frequency_code = 8;
        info.subband_count = 4;
        state.seed_first(&prefix, &frame).unwrap();
        check_following_standard_structure(
            &mut state.standard_coupling_structure,
            7,
            9,
            None,
            &[false, true, false, true, false],
        );
        // Seeding a fresh frame resets the cache even if its block zero is off.
        prefix.coupling = None;
        state.seed_first(&prefix, &frame).unwrap();
        check_following_standard_structure(
            &mut state.standard_coupling_structure,
            7,
            9,
            None,
            &[false, true, false, true, true],
        );
    }

    #[test]
    fn default_coupling_parsers_use_absolute_table_at_every_legal_origin() {
        // Independent transcription of Table E.1.12, indexed by absolute
        // subband. Exercise both parser entry points, all legal ranges, and
        // explicit overrides (including origins whose table entry is one).
        let defaults = [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1, 1, 0, 1, 1, 1, 1, 1];
        let frame =
            crate::parse_audio_frame(include_bytes!("../tests/fixtures/coupling/acmod5.eac3"))
                .unwrap();
        for begin in 0_u8..=15 {
            for end in 0_u8..=15 {
                if end + 3 <= begin {
                    continue;
                }
                let count = usize::from(end + 3 - begin);
                for explicit in [false, true] {
                    let expected = (0..count)
                        .map(|relative| {
                            relative != 0
                                && if explicit {
                                    relative % 2 == 1
                                } else {
                                    defaults[usize::from(begin) + relative] != 0
                                }
                        })
                        .collect::<Vec<_>>();
                    let bands = expected.iter().filter(|&&merged| !merged).count();
                    for following in [false, true] {
                        let mut fields = Vec::new();
                        if following {
                            fields.extend([(0, 1), (15, 4)]); // standard; four participants
                        }
                        fields.extend([
                            (u64::from(begin), 4),
                            (u64::from(end), 4),
                            (u64::from(explicit), 1),
                        ]);
                        if explicit {
                            fields.extend(expected[1..].iter().map(|&flag| (u64::from(flag), 1)));
                        }
                        let strategy_bits: usize =
                            fields.iter().map(|&(_, width)| usize::from(width)).sum();
                        if !following {
                            for _ in 0..4 {
                                fields.push((0, 2));
                                fields.extend((0..bands).map(|_| (0, 8)));
                            }
                        }
                        let bytes = coupling_test_bits(&fields);
                        let mut bits = BitReader::new(&bytes);
                        let mut structure = super::DEFAULT_STANDARD_COUPLING_STRUCTURE;
                        let info = if following {
                            let super::CouplingInformation::Standard(info) =
                                super::parse_following_coupling_strategy(
                                    &mut bits,
                                    &frame,
                                    4,
                                    None,
                                    &mut structure,
                                )
                                .unwrap()
                            else {
                                panic!("standard coupling");
                            };
                            info
                        } else {
                            super::parse_standard_coupling(&mut bits, &frame, vec![true; 4], None)
                                .unwrap()
                        };
                        assert_eq!(
                            &info.band_structure[..count],
                            expected,
                            "begin={begin}, end={end}, explicit={explicit}, following={following}"
                        );
                        assert_eq!(usize::from(info.band_count), bands);
                        let consumed =
                            strategy_bits + if following { 0 } else { 4 * (2 + bands * 8) };
                        assert_eq!(bits.bits_remaining(), bytes.len() * 8 - consumed);
                    }
                }
            }
        }
    }

    #[test]
    fn parse_only_mantissa_cursor_reports_invalid_code_without_inventing_pcm() {
        let mut bits = BitReader::new(&[0b1110_0000]);
        let information = ExponentInformation {
            strategy: 1,
            initial_exponent: 0,
            grouped_exponents: Vec::new(),
            start_mantissa: 0,
            end_mantissa: 1,
            decoded: vec![0],
            gain_range: None,
        };
        let mut malformed = 0;
        let mut first = None;
        let mut grouping = super::MantissaGroupingState::default();
        let reached = consume_conventional_mantissas(
            &mut bits,
            &mut grouping,
            &[3],
            &information,
            MantissaElement::Channel,
            Some(0),
            2,
            8,
            &mut malformed,
            &mut first,
        )
        .expect("fixed-width code is bounded");

        assert!(!reached);
        assert_eq!(malformed, 1);
        assert_eq!(bits.bits_remaining(), 5);
        assert_eq!(
            first,
            Some(AudioBlockMantissaFailure {
                block_index: 2,
                element: MantissaElement::Channel,
                channel: Some(0),
                bin_index: 0,
                bap: 3,
                raw_code: 7,
                bit_width: 3,
                grouped: false,
                bit_offset_bits: 0,
                error: Eac3Error::InvalidMantissaCode { bap: 3, actual: 7 },
            })
        );
    }

    #[test]
    fn parse_only_mantissa_cursor_consumes_one_packed_group() {
        let mut bits = BitReader::new(&[0b1101_0000]);
        let information = ExponentInformation {
            strategy: 1,
            initial_exponent: 0,
            grouped_exponents: Vec::new(),
            start_mantissa: 0,
            end_mantissa: 3,
            decoded: vec![0; 3],
            gain_range: None,
        };
        let mut malformed = 0;
        let mut first = None;
        let mut grouping = super::MantissaGroupingState::default();
        let reached = consume_conventional_mantissas(
            &mut bits,
            &mut grouping,
            &[1, 1, 1],
            &information,
            MantissaElement::Channel,
            Some(0),
            0,
            8,
            &mut malformed,
            &mut first,
        )
        .expect("grouped code is bounded");
        assert!(reached);
        assert_eq!(malformed, 0);
        assert!(first.is_none());
        assert_eq!(bits.bits_remaining(), 3);
    }

    #[test]
    fn parse_only_mantissa_cursor_reports_truncation_without_advancing_domain() {
        let mut bits = BitReader::new(&[]);
        let information = ExponentInformation {
            strategy: 1,
            initial_exponent: 0,
            grouped_exponents: Vec::new(),
            start_mantissa: 0,
            end_mantissa: 1,
            decoded: vec![0],
            gain_range: None,
        };
        let mut malformed = 0;
        let mut first = None;
        let mut grouping = super::MantissaGroupingState::default();
        let error = consume_conventional_mantissas(
            &mut bits,
            &mut grouping,
            &[3],
            &information,
            MantissaElement::Channel,
            Some(0),
            0,
            0,
            &mut malformed,
            &mut first,
        )
        .expect_err("truncated mantissa must remain a structured error");
        assert!(matches!(error, Eac3Error::Bit(_)));
        assert_eq!(malformed, 0);
        assert!(first.is_none());
    }

    #[test]
    fn parse_only_mantissa_cursor_carries_group_across_exponent_sets() {
        // The first exponent set consumes the five-bit bap=1 packed word and
        // leaves two of its three values pending. The next exponent set
        // interleaves a three-bit bap=3 code before consuming those pending
        // values without reading another bap=1 word.
        let mut bits = BitReader::new(&[0b1101_0011]);
        let first_information = ExponentInformation {
            strategy: 1,
            initial_exponent: 0,
            grouped_exponents: Vec::new(),
            start_mantissa: 0,
            end_mantissa: 1,
            decoded: vec![0],
            gain_range: None,
        };
        let second_information = ExponentInformation {
            strategy: 1,
            initial_exponent: 0,
            grouped_exponents: Vec::new(),
            start_mantissa: 0,
            end_mantissa: 3,
            decoded: vec![0; 3],
            gain_range: None,
        };
        let mut malformed = 0;
        let mut first = None;
        let mut grouping = super::MantissaGroupingState::default();

        assert!(
            consume_conventional_mantissas(
                &mut bits,
                &mut grouping,
                &[1],
                &first_information,
                MantissaElement::Channel,
                Some(0),
                0,
                8,
                &mut malformed,
                &mut first,
            )
            .expect("first exponent set is bounded")
        );
        assert!(
            consume_conventional_mantissas(
                &mut bits,
                &mut grouping,
                &[3, 1, 1],
                &second_information,
                MantissaElement::Channel,
                Some(0),
                0,
                8,
                &mut malformed,
                &mut first,
            )
            .expect("continued exponent set is bounded")
        );

        assert_eq!(bits.bits_remaining(), 0);
        assert_eq!(malformed, 0);
        assert!(first.is_none());
    }
}

#[cfg(test)]
mod conventional_bap_cache_tests {
    use super::*;

    #[derive(Clone)]
    struct AllocationCase {
        info: ExponentInformation,
        parameters: BitAllocationParameters,
        fast: u8,
        coarse: u8,
        fine: u8,
        rate: u8,
        delta: Option<DeltaBitAllocationElement>,
        leaks: Option<(u8, u8)>,
        zero: bool,
    }

    fn coupled_case() -> AllocationCase {
        AllocationCase {
            info: ExponentInformation {
                strategy: 1,
                initial_exponent: 8,
                grouped_exponents: Vec::new(),
                start_mantissa: 37,
                end_mantissa: 121,
                decoded: vec![8; 84],
                gain_range: None,
            },
            parameters: BitAllocationParameters {
                slow_decay_code: 2,
                fast_decay_code: 1,
                slow_gain_code: 1,
                db_per_bit_code: 2,
                floor_code: 7,
            },
            fast: 2,
            coarse: 15,
            fine: 4,
            rate: 0,
            delta: Some(DeltaBitAllocationElement {
                strategy: 1,
                segments: vec![DeltaBitAllocationSegment {
                    offset: 0,
                    length: 1,
                    delta: 3,
                }],
            }),
            leaks: Some((1, 2)),
            zero: false,
        }
    }

    impl AllocationCase {
        fn oracle(&self) -> Result<Vec<u8>, Eac3Error> {
            element_baps(
                &self.info,
                self.parameters,
                self.fast,
                self.coarse,
                self.fine,
                self.rate,
                self.delta.as_ref(),
                self.leaks,
                self.zero,
            )
        }
        fn cached(&self, entry: &mut Option<CachedConventionalBap>) -> Result<Vec<u8>, Eac3Error> {
            cached_element_baps(
                entry,
                &self.info,
                self.parameters,
                self.fast,
                self.coarse,
                self.fine,
                self.rate,
                self.delta.as_ref(),
                self.leaks,
                self.zero,
            )
        }
    }

    #[test]
    fn exact_key_hit_ignores_only_irrelevant_transmitted_exponent_syntax() {
        let case = coupled_case();
        let mut entry = None;
        assert_eq!(case.cached(&mut entry), case.oracle());
        let previous = entry.as_mut().expect("real successful allocation");
        previous.baps.fill(0xfe);
        let mut same = case.clone();
        same.info.strategy = 0;
        same.info.initial_exponent = 3;
        same.info.grouped_exponents.push(100);
        same.info.gain_range = Some(2);
        assert_eq!(
            same.cached(&mut entry),
            Ok(vec![0xfe; case.info.end_mantissa])
        );
    }

    #[test]
    fn all_effective_key_fields_miss_even_if_numeric_result_happens_to_match() {
        let base = coupled_case();
        let mutations: &[(&str, fn(&mut AllocationCase))] = &[
            ("decoded exponent", |c| c.info.decoded[0] += 1),
            ("range start", |c| {
                c.info.start_mantissa += 1;
                c.info.decoded.pop();
            }),
            ("range end", |c| {
                c.info.end_mantissa += 1;
                c.info.decoded.push(8);
            }),
            ("slow decay", |c| c.parameters.slow_decay_code ^= 1),
            ("fast decay", |c| c.parameters.fast_decay_code ^= 1),
            ("slow gain", |c| c.parameters.slow_gain_code ^= 1),
            ("db per bit", |c| c.parameters.db_per_bit_code ^= 1),
            ("floor", |c| c.parameters.floor_code ^= 1),
            ("fast gain", |c| c.fast ^= 1),
            ("coarse SNR", |c| c.coarse ^= 1),
            ("fine SNR", |c| c.fine ^= 1),
            ("fscod", |c| c.rate ^= 1),
            ("delta presence", |c| c.delta = None),
            ("delta strategy", |c| c.delta.as_mut().unwrap().strategy = 2),
            ("delta segment offset", |c| {
                c.delta.as_mut().unwrap().segments[0].offset += 1;
            }),
            ("delta segment length", |c| {
                c.delta.as_mut().unwrap().segments[0].length += 1;
            }),
            ("delta segment value", |c| {
                c.delta.as_mut().unwrap().segments[0].delta += 1;
            }),
            ("leak presence", |c| c.leaks = None),
            ("leak fast", |c| c.leaks.as_mut().unwrap().0 ^= 1),
            ("leak slow", |c| c.leaks.as_mut().unwrap().1 ^= 1),
        ];
        for (name, mutate) in mutations {
            let mut entry = None;
            assert_eq!(base.cached(&mut entry), base.oracle());
            entry.as_mut().unwrap().baps.fill(0xfe);
            let mut changed = base.clone();
            mutate(&mut changed);
            assert_eq!(changed.cached(&mut entry), changed.oracle(), "{name}");
        }
    }

    #[test]
    fn failures_do_not_replace_prior_success_and_zero_path_stays_uncached() {
        let base = coupled_case();
        let invalid_cases: &[fn(&mut AllocationCase)] = &[
            |c| {
                c.info.decoded.pop();
            },
            |c| c.info.decoded[0] = 25,
            |c| c.parameters.fast_decay_code = 8,
            |c| c.fast = 9,
            |c| c.coarse = 64,
            |c| c.fine = 16,
            |c| c.rate = 3,
            |c| c.delta.as_mut().unwrap().strategy = 3,
            |c| c.leaks = Some((8, 2)),
            |c| c.leaks = Some((1, 8)),
        ];
        let mut entry = None;
        let expected = base.oracle().unwrap();
        assert_eq!(base.cached(&mut entry), Ok(expected.clone()));
        for invalidate in invalid_cases {
            let mut bad = base.clone();
            invalidate(&mut bad);
            let failure = bad.oracle();
            assert!(failure.is_err());
            assert_eq!(bad.cached(&mut entry), failure);
            let previous = entry.as_ref().unwrap();
            assert_eq!(previous.baps, expected);
            assert_eq!(previous.decoded_exponents, base.info.decoded);
            assert_eq!(previous.delta, base.delta);
        }
        let mut zero = base.clone();
        zero.zero = true;
        assert_eq!(zero.cached(&mut entry), zero.oracle());
        assert!(entry.is_none());
        zero.info.decoded.pop();
        assert_eq!(zero.cached(&mut entry), zero.oracle());
        assert!(entry.is_none());
        assert_eq!(base.cached(&mut entry), Ok(expected));
    }

    #[test]
    fn independent_elements_and_new_syncframe_start_empty() {
        let mut first = ConventionalBapCacheBank::new(5);
        let mut base = coupled_case();
        base.info.start_mantissa = 0;
        base.info.end_mantissa = 253;
        base.info.decoded = vec![8; 253];
        base.leaks = None;
        assert_eq!(base.cached(&mut first.channels[0]), base.oracle());
        first.channels[0].as_mut().unwrap().baps.fill(0xfe);
        assert_eq!(base.cached(&mut first.channels[1]), base.oracle());
        assert!(first.channels[2..].iter().all(Option::is_none));
        assert!(first.coupling.is_none());
        let mut lfe = base.clone();
        lfe.info.end_mantissa = 7;
        lfe.info.decoded.truncate(7);
        lfe.delta = None;
        assert_eq!(lfe.cached(&mut first.lfe), lfe.oracle());
        let second = ConventionalBapCacheBank::new(5);
        assert!(second.channels.iter().all(Option::is_none));
        assert!(second.coupling.is_none());
        assert!(second.lfe.is_none());
    }
}
