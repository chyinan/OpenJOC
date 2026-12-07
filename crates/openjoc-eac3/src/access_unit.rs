// pattern: Functional Core

//! TS 103 420 E-AC-3 access-unit audio assembly.

use crate::paired_dither::PairedDitherBank;
use crate::{
    AccessUnitIndex, AudioPcmSynthesizer, BitstreamInformation, DecodedAudioPcm, DialnormMode,
    DialnormSegment, DialnormState, DownmixMetadata, DynamicRangeControl, Eac3DecodeStageTiming,
    Eac3Error, GENERAL_MAX_DEPENDENT_SUBSTREAMS, InternalBasePolicy, StreamType,
    SyncframeIndexEntry,
    audio_block::{DynamicRangeOverride, decode_audio_frame_pcm_with_policy_override_and_timing},
    inspect_audio_block_carriers, parse_audio_frame, parse_bsi,
    validate_short_access_unit_convsync,
};
use std::time::Instant;

/// Selects the normative substream-count boundary applied by the JOC
/// decoder-contract validator.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[doc(hidden)]
pub enum JocAccessUnitProfile {
    /// General Enhanced AC-3 carriage: I0 plus D0 through D7.
    General,
    /// TS 103 420 Annex E CMAF carriage: I0 plus optional D0 only.
    Cmaf,
}

impl JocAccessUnitProfile {
    fn maximum_dependents(self) -> usize {
        match self {
            Self::General => GENERAL_MAX_DEPENDENT_SUBSTREAMS,
            Self::Cmaf => crate::CMAF_MAX_DEPENDENT_SUBSTREAMS,
        }
    }
}

struct AccessUnitFrames<'a> {
    independent: SyncframeIndexEntry,
    dependents: &'a [SyncframeIndexEntry],
    program_sets: Vec<ProgramSet<'a>>,
}

#[derive(Clone, Copy, Debug)]
struct ProgramSet<'a> {
    first_frame: usize,
    independent: SyncframeIndexEntry,
    dependents: &'a [SyncframeIndexEntry],
}

/// Channel-major PCM and timing emitted by one JOC elementary-stream access unit.
///
/// Full-bandwidth channels are ordered as TS 103 420 Table 47: L, R, C, Ls,
/// Rs, followed by the optional 7.X or 5.X+2 pair. LFE is retained separately
/// because the JOC tool bypasses it.
#[derive(Clone, Debug, PartialEq)]
pub struct DecodedAccessUnitPcm {
    pub sample_rate: u32,
    pub samples: u16,
    /// Canonical logical location for each entry in [`Self::channels`].
    pub channel_locations: Vec<ChannelLocation>,
    pub channels: Vec<Vec<f64>>,
    /// Logical LFE location retained in [`Self::lfe`], when present.
    pub lfe_location: Option<ChannelLocation>,
    pub lfe: Option<Vec<f64>>,
    /// E-AC-3 mixing metadata owned by this decoded programme frame.
    pub downmix: DownmixMetadata,
    /// Calibration from the first independent BSI in this access unit.
    pub dialnorm: DialnormState,
    /// Later independent-syncframe calibration changes, in strictly increasing
    /// sample order, with offsets greater than zero and less than `samples`.
    /// The initial `dialnorm` covers sample zero up to the first change; the
    /// final change covers the rest. Empty for a constant-dialnorm access unit.
    pub dialnorm_segments: Vec<DialnormSegment>,
}

/// The two distinct PCM meanings carried by one decoded JOC access unit.
///
/// `compatibility_pcm` is decoded only from the independent I0 presentation.
/// `joc_input_pcm` is the Table-47 reconstruction input assembled from I0 and
/// all admitted dependents. Keeping them as separately owned values prevents a
/// 7.X reconstruction input from being mistaken for a compatibility downmix.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub struct DecodedJocAccessUnitPcm {
    pub compatibility_pcm: DecodedAccessUnitPcm,
    pub joc_input_pcm: DecodedAccessUnitPcm,
}

impl DecodedAccessUnitPcm {
    /// Returns a copy with the frame's prepared dialnorm timeline applied to
    /// every decoded Base plane, including the retained LFE plane.
    ///
    /// ReconstructionBasis rows are owned by the JOC frame and are scaled by
    /// the shared renderer beside this copy so the complete program receives
    /// one common gain per independent-syncframe interval exactly once.
    #[must_use]
    pub fn with_dialnorm_applied(&self) -> Self {
        let mut calibrated = self.clone();
        for channel in &mut calibrated.channels {
            self.apply_dialnorm_to_samples(channel);
        }
        if let Some(lfe) = calibrated.lfe.as_mut() {
            self.apply_dialnorm_to_samples(lfe);
        }
        calibrated
    }

    /// Applies the same per-syncframe calibration to one aligned program plane,
    /// including a JOC reconstruction row. The plane begins at access-unit
    /// sample zero. PCM remains unscaled until this step. Offsets beyond a
    /// shorter plane are clipped; manually supplied out-of-order offsets are
    /// clamped to the preceding offset, so no sample is skipped or scaled twice.
    pub fn apply_dialnorm_to_samples(&self, samples: &mut [f64]) {
        let mut start = 0;
        let mut state = self.dialnorm;
        for segment in &self.dialnorm_segments {
            let end = usize::from(segment.start_sample)
                .min(samples.len())
                .max(start);
            state.apply_to_samples(&mut samples[start..end]);
            start = end;
            state = segment.state;
        }
        state.apply_to_samples(&mut samples[start..]);
    }

    /// Validates the channel sets admitted by TS 103 420 Table 47.
    ///
    /// The lower-level E-AC-3 assembler intentionally remains able to
    /// represent every public Table E.1.4 location for diagnostics. The
    /// complete JOC payload path calls this stricter admission boundary.
    ///
    /// # Errors
    /// Returns [`Eac3Error::UnsupportedJocChannelTopology`] for a channel set
    /// outside 5.X, 7.X, or 5.X+2, including an LFE2-only presentation.
    pub fn validate_joc_topology(&self) -> Result<(), Eac3Error> {
        const FIVE: &[ChannelLocation] = &[
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
        ];
        const SEVEN_REAR: &[ChannelLocation] = &[
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
            ChannelLocation::LeftBack,
            ChannelLocation::RightBack,
        ];
        const SEVEN_HEIGHT: &[ChannelLocation] = &[
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
            ChannelLocation::TopFrontLeft,
            ChannelLocation::TopFrontRight,
        ];
        let full_band_valid = matches!(
            self.channel_locations.as_slice(),
            FIVE | SEVEN_REAR | SEVEN_HEIGHT
        );
        let lfe_valid = self
            .lfe_location
            .is_none_or(|location| location == ChannelLocation::Lfe(0))
            && self.lfe.is_some() == self.lfe_location.is_some();
        if !full_band_valid || !lfe_valid || self.channel_locations.len() != self.channels.len() {
            return Err(Eac3Error::UnsupportedJocChannelTopology {
                full_band_channels: self.channel_locations.len(),
                lfe_present: self.lfe.is_some(),
            });
        }
        Ok(())
    }

    /// Binds the standards-defined flat-7.X JOC identity to its exact rear
    /// Table-47 input topology. Other valid JOC downmix indices retain their
    /// existing count-based decoder behavior and are not labeled flat-7.X.
    ///
    /// # Errors
    /// Returns [`Eac3Error::UnsupportedJocChannelTopology`] when index 1 is
    /// paired with anything other than `L R C Ls Rs Lrs Rrs`, when index 0 or 3
    /// is paired with anything other than 5.X, or when index 2 or 4 is paired
    /// with anything other than `L R C Ls Rs Tfl Tfr`. Reserved indices are
    /// rejected instead of being mapped to the closest known configuration.
    pub fn validate_joc_downmix_topology(&self, downmix_index: u8) -> Result<(), Eac3Error> {
        const FIVE: &[ChannelLocation] = &[
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
        ];
        const HEIGHT_SEVEN: &[ChannelLocation] = &[
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
            ChannelLocation::TopFrontLeft,
            ChannelLocation::TopFrontRight,
        ];
        const REAR_SEVEN: &[ChannelLocation] = &[
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
            ChannelLocation::LeftBack,
            ChannelLocation::RightBack,
        ];
        let expected = match downmix_index {
            0 | 3 => Some(FIVE),
            1 => Some(REAR_SEVEN),
            2 | 4 => Some(HEIGHT_SEVEN),
            _ => None,
        };
        if expected != Some(self.channel_locations.as_slice()) {
            return Err(Eac3Error::UnsupportedJocChannelTopology {
                full_band_channels: self.channel_locations.len(),
                lfe_present: self.lfe.is_some(),
            });
        }
        Ok(())
    }

    /// Whether this PCM plane has the exact standards-defined idx=1 flat-7.X
    /// identity and rear-channel ordering.
    #[must_use]
    pub fn is_standard_flat7x_joc_input(&self, downmix_index: u8) -> bool {
        downmix_index == 1 && self.has_flat7x_rear_topology()
    }

    fn has_flat7x_rear_topology(&self) -> bool {
        const FLAT_SEVEN: &[ChannelLocation] = &[
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
            ChannelLocation::LeftBack,
            ChannelLocation::RightBack,
        ];
        self.channel_locations.as_slice() == FLAT_SEVEN
    }
}

/// Validates that a complete compressed AU is consumable by the native audio
/// frontend and that its assembled Table-47 topology matches the admitted JOC
/// header, without synthesizing PCM or creating renderer state.
#[doc(hidden)]
pub fn validate_joc_access_unit_decoder_contract(
    stream: &[u8],
    frames: &[SyncframeIndexEntry],
    unit: AccessUnitIndex,
    downmix_index: u8,
    joc_channel_count: u8,
) -> Result<(), Eac3Error> {
    validate_joc_access_unit_decoder_contract_for_profile(
        stream,
        frames,
        unit,
        downmix_index,
        joc_channel_count,
        JocAccessUnitProfile::General,
    )
}

/// Validates a complete compressed AU against a selected General or CMAF
/// substream-count contract without synthesizing PCM or creating renderer
/// state.
#[doc(hidden)]
pub fn validate_joc_access_unit_decoder_contract_for_profile(
    stream: &[u8],
    frames: &[SyncframeIndexEntry],
    unit: AccessUnitIndex,
    downmix_index: u8,
    joc_channel_count: u8,
    profile: JocAccessUnitProfile,
) -> Result<(), Eac3Error> {
    let structure = validate_access_unit_frames(frames, unit, profile)?;
    let first = structure.independent;
    if first.header.stream_type == StreamType::LegacyIndependent
        && (structure.dependents.is_empty()
            || !matches!(first.header.bitstream_id, 6 | 8)
            || first.header.sample_rate != 48_000)
    {
        return Err(Eac3Error::UnsupportedJocAccessUnitFrameCount {
            actual: unit.frame_count,
        });
    }

    let mut expected_topology = None;
    for (set_index, set) in structure.program_sets.iter().enumerate() {
        let mut information = Vec::with_capacity(set.dependents.len() + 1);
        for entry in std::iter::once(set.independent).chain(set.dependents.iter().copied()) {
            let end = entry
                .offset
                .checked_add(entry.header.frame_size)
                .ok_or(Eac3Error::FrameSizeOverflow)?;
            let bytes = stream
                .get(entry.offset..end)
                .ok_or(Eac3Error::TruncatedFrame {
                    offset: entry.offset,
                    declared: entry.header.frame_size,
                    available: stream.len().saturating_sub(entry.offset),
                })?;
            let frame = parse_audio_frame(bytes)?;
            let report = inspect_audio_block_carriers(bytes, |_| {})?;
            if report.examined_blocks != usize::from(entry.header.audio_blocks)
                || report.unresolved_blocks != 0
            {
                return Err(Eac3Error::AudioBlockCarrierTraversalUnresolved {
                    examined_blocks: report.examined_blocks,
                    unresolved_blocks: report.unresolved_blocks,
                });
            }
            validate_channel_description(&frame.bsi, frame.full_bandwidth_channels)?;
            information.push(frame.bsi);
        }
        if set.independent.header.audio_blocks < 6
            && information[0].convsync != Some(set_index == 0)
        {
            return Err(Eac3Error::InvalidAccessUnitRange);
        }
        validate_dependent_channel_semantics(information.iter().skip(1))?;
        let topology = assembled_channel_topology(&information[0], &information[1..])?;
        if expected_topology
            .as_ref()
            .is_some_and(|expected| expected != &topology)
        {
            return Err(Eac3Error::SubstreamTimingMismatch {
                frame: set.first_frame,
            });
        }
        expected_topology = Some(topology);
        if set_index == 0
            && first.header.stream_type == StreamType::LegacyIndependent
            && information[0].audio_coding_mode == 0
        {
            return Err(Eac3Error::UnsupportedAc3CodingTool {
                tool: "Annex-J dual-mono core",
            });
        }
    }
    let (channel_locations, lfe_location) =
        expected_topology.ok_or(Eac3Error::InvalidAccessUnitRange)?;
    let topology = DecodedAccessUnitPcm {
        sample_rate: unit.sample_rate,
        samples: unit.samples,
        channels: vec![Vec::new(); channel_locations.len()],
        channel_locations,
        lfe: lfe_location.map(|_| Vec::new()),
        lfe_location,
        downmix: DownmixMetadata::default(),
        dialnorm: DialnormState::default(),
        dialnorm_segments: Vec::new(),
    };
    topology.validate_joc_topology()?;
    topology.validate_joc_downmix_topology(downmix_index)?;
    if topology.channel_locations.len() != usize::from(joc_channel_count) {
        return Err(Eac3Error::UnsupportedJocChannelTopology {
            full_band_channels: topology.channel_locations.len(),
            lfe_present: topology.lfe.is_some(),
        });
    }
    Ok(())
}

/// Logical channel location from TS 102 366 Table E.1.4.
///
/// OpenJOC keeps the table's paired locations distinct after expanding a
/// `chanmap` bit. `Other(n)` is a stable internal ordering identifier whose
/// exact public table label is returned by [`Self::label`].
#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub enum ChannelLocation {
    Left,
    Right,
    Centre,
    LeftSurround,
    RightSurround,
    LeftBack,
    RightBack,
    TopFrontLeft,
    TopFrontRight,
    Other(u8),
    Lfe(u8),
}

impl ChannelLocation {
    /// Returns the exact short label used by the public channel-map table.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Left => "L",
            Self::Right => "R",
            Self::Centre => "C",
            Self::LeftSurround => "Ls",
            Self::RightSurround => "Rs",
            Self::LeftBack => "Lrs",
            Self::RightBack => "Rrs",
            Self::TopFrontLeft => "Vhl",
            Self::TopFrontRight => "Vhr",
            Self::Other(1) => "Lc",
            Self::Other(2) => "Rc",
            Self::Other(3) => "Cs",
            Self::Other(4) => "Ts",
            Self::Other(5) => "Lsd",
            Self::Other(6) => "Rsd",
            Self::Other(7) => "Lw",
            Self::Other(8) => "Rw",
            Self::Other(9) => "Vhc",
            Self::Other(10) => "Lts",
            Self::Other(11) => "Rts",
            Self::Other(_) => "unknown",
            Self::Lfe(0) => "LFE",
            Self::Lfe(1) => "LFE2",
            Self::Lfe(_) => "unknown-LFE",
        }
    }
}

/// Returns the canonical observed programme layout while keeping LFE outside
/// the JOC reconstruction-input channel set.
#[must_use]
pub fn programme_layout_name(
    full_band: &[ChannelLocation],
    lfe: Option<ChannelLocation>,
) -> String {
    let base = match full_band {
        [ChannelLocation::Left, ChannelLocation::Right] => Some("2.0"),
        [ChannelLocation::Centre] => Some("1.0"),
        [
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
        ] => Some("5.0"),
        [
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
            ChannelLocation::LeftBack,
            ChannelLocation::RightBack,
        ] => Some("7.0"),
        [
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
            ChannelLocation::TopFrontLeft,
            ChannelLocation::TopFrontRight,
        ] => Some("5.0.2"),
        _ => None,
    };
    match (base, lfe) {
        (Some(base), None) => base.to_owned(),
        (Some("2.0"), Some(ChannelLocation::Lfe(0))) => "2.1".to_owned(),
        (Some("1.0"), Some(ChannelLocation::Lfe(0))) => "1.1".to_owned(),
        (Some(base), Some(ChannelLocation::Lfe(0))) => base.replacen(".0", ".1", 1),
        _ => {
            let mut labels = full_band
                .iter()
                .map(|location| location.label().to_owned())
                .collect::<Vec<_>>();
            if let Some(location) = lfe {
                labels.push(format!("+ {}", location.label()));
            }
            if labels.is_empty() {
                "Unknown".to_owned()
            } else {
                format!("Extended ({})", labels.join(" "))
            }
        }
    }
}

/// Stateful decoder for the bounded I0 plus D0..D7 JOC elementary-stream shape.
///
/// General TS 102 366 carriage permits up to eight sequential dependents. The
/// dependent channel data replaces matching I0 locations and supplements the
/// base 5.X channels for the 7.X and 5.X+2 configurations. Transform delay is
/// retained independently for I0 and each dependent ID across grouped access
/// units and their short syncframes.
#[derive(Clone, Debug, Default)]
pub struct JocAccessUnitPcmDecoder {
    independent: AudioPcmSynthesizer,
    dependent_synthesizers: [Option<AudioPcmSynthesizer>; GENERAL_MAX_DEPENDENT_SUBSTREAMS],
    independent_configuration: Option<SubstreamPcmConfiguration>,
    dependent_configurations: [Option<SubstreamPcmConfiguration>; GENERAL_MAX_DEPENDENT_SUBSTREAMS],
    legacy_flat7_dither: bool,
    paired_dither: Option<[PairedDitherBank; 2]>,
    dialnorm_mode: DialnormMode,
    dialnorm_state: DialnormState,
    stage_timing_enabled: bool,
    last_stage_timing: Eac3DecodeStageTiming,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SubstreamPcmConfiguration {
    stream_type: StreamType,
    bitstream_id: u8,
    bitstream_mode: Option<u8>,
    sample_rate: u32,
    audio_coding_mode: u8,
    lfe_on: bool,
    channel_map: Option<u16>,
}

impl From<&BitstreamInformation> for SubstreamPcmConfiguration {
    fn from(info: &BitstreamInformation) -> Self {
        // TS 102 366 E.1.3.1.7/E.1.3.1.8: when chanmape is absent, acmod
        // and lfeon imply these Table E.1.4 locations in the same coded-channel
        // order. Use that explicit identity so equivalent syntax retains TDAC
        // history. Keep acmod separately: dual mono and stereo are distinct.
        const STANDARD_CHANNEL_MAPS: [u16; 8] = [
            0xa000, 0x4000, 0xa000, 0xe000, 0xa100, 0xe100, 0xb800, 0xf800,
        ];
        let channel_map = info.channel_map.or_else(|| {
            STANDARD_CHANNEL_MAPS
                .get(usize::from(info.audio_coding_mode))
                .map(|map| map | u16::from(info.lfe_on))
        });
        Self {
            stream_type: info.header.stream_type,
            bitstream_id: info.bitstream_id,
            bitstream_mode: info.bitstream_mode,
            sample_rate: info.header.sample_rate,
            audio_coding_mode: info.audio_coding_mode,
            lfe_on: info.lfe_on,
            channel_map,
        }
    }
}

fn validate_access_unit_frames(
    frames: &[SyncframeIndexEntry],
    unit: AccessUnitIndex,
    profile: JocAccessUnitProfile,
) -> Result<AccessUnitFrames<'_>, Eac3Error> {
    let unit_end = unit
        .first_frame
        .checked_add(unit.frame_count)
        .ok_or(Eac3Error::InvalidAccessUnitRange)?;
    if unit.frame_count == 0 || unit_end > frames.len() {
        return Err(Eac3Error::InvalidAccessUnitRange);
    }
    let independent = frames[unit.first_frame];
    if !matches!(
        independent.header.stream_type,
        StreamType::LegacyIndependent | StreamType::Independent
    ) || independent.header.substream_id != 0
    {
        return Err(Eac3Error::MissingIndependentSubstreamZero {
            frame: unit.first_frame,
        });
    }
    let mut program_sets = Vec::new();
    let mut index = unit.first_frame;
    let mut total_blocks = 0_u8;
    let mut expected_dependent_count = None;
    while index < unit_end {
        let set_first_frame = index;
        let set_independent = frames[index];
        if (index != unit.first_frame
            && (set_independent.header.stream_type != StreamType::Independent
                || set_independent.header.substream_id != 0))
            || set_independent.header.sample_rate != unit.sample_rate
        {
            return Err(Eac3Error::MissingIndependentSubstreamZero { frame: index });
        }
        if set_independent.header.stream_type == StreamType::LegacyIndependent
            && set_independent.header.audio_blocks != 6
        {
            return Err(Eac3Error::UnsupportedJocAudioBlockCount {
                actual: set_independent.header.audio_blocks,
            });
        }
        total_blocks = total_blocks
            .checked_add(set_independent.header.audio_blocks)
            .ok_or(Eac3Error::FrameSizeOverflow)?;
        if total_blocks > 6 {
            return Err(Eac3Error::SubstreamTimingMismatch { frame: index });
        }
        index += 1;
        let dependent_start = index;
        let mut expected_id = 0_u8;
        while index < unit_end && frames[index].header.stream_type == StreamType::Dependent {
            let entry = frames[index];
            let maximum_dependents =
                if set_independent.header.stream_type == StreamType::LegacyIndependent {
                    profile.maximum_dependents().min(1)
                } else {
                    profile.maximum_dependents()
                };
            if index - dependent_start >= maximum_dependents {
                return Err(Eac3Error::UnsupportedJocAccessUnitFrameCount {
                    actual: unit.frame_count,
                });
            }
            if entry.header.substream_id != expected_id {
                return Err(Eac3Error::NonsequentialDependentSubstream {
                    expected: expected_id,
                    actual: entry.header.substream_id,
                });
            }
            if entry.header.sample_rate != set_independent.header.sample_rate
                || entry.header.samples != set_independent.header.samples
                || entry.header.audio_blocks != set_independent.header.audio_blocks
            {
                return Err(Eac3Error::SubstreamTimingMismatch { frame: index });
            }
            expected_id = expected_id.saturating_add(1);
            index += 1;
        }
        let dependents = &frames[dependent_start..index];
        if let Some(expected) = expected_dependent_count {
            if expected != dependents.len() {
                return Err(Eac3Error::SubstreamTimingMismatch { frame: index });
            }
        } else {
            expected_dependent_count = Some(dependents.len());
        }
        program_sets.push(ProgramSet {
            first_frame: set_first_frame,
            independent: set_independent,
            dependents,
        });
        if index < unit_end && frames[index].header.stream_type != StreamType::Independent {
            return Err(Eac3Error::UnsupportedJocAccessUnitFrameCount {
                actual: unit.frame_count,
            });
        }
    }
    if total_blocks != 6 || unit.samples != 1536 {
        return Err(Eac3Error::InvalidAccessUnitRange);
    }
    if profile == JocAccessUnitProfile::Cmaf
        && (independent.header.stream_type != StreamType::Independent
            || program_sets.len() != 1
            || independent.header.audio_blocks != 6)
    {
        return Err(Eac3Error::UnsupportedJocAccessUnitFrameCount {
            actual: unit.frame_count,
        });
    }
    let dependents = program_sets[0].dependents;
    Ok(AccessUnitFrames {
        independent,
        dependents,
        program_sets,
    })
}

impl JocAccessUnitPcmDecoder {
    /// Creates a decoder with zero TDAC history.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears all substream TDAC history.
    pub fn reset(&mut self) {
        let stage_timing_enabled = self.stage_timing_enabled;
        let legacy_flat7_dither = self.legacy_flat7_dither;
        *self = Self::default();
        self.stage_timing_enabled = stage_timing_enabled;
        self.legacy_flat7_dither = legacy_flat7_dither;
    }

    /// Enables persistent dither for the observed 48 kHz legacy AC-3 / E-AC-3 Flat7 pair.
    ///
    /// Other layouts continue to use the caller's dither sequence.
    pub fn enable_legacy_flat7_dither(&mut self) {
        self.legacy_flat7_dither = true;
    }

    /// Selects the internal dialnorm branch for conformance tests.
    ///
    /// The public OpenJocSession intentionally keeps the automatic Default
    /// policy and does not expose this as a user configuration option.
    pub fn set_dialnorm_mode(&mut self, mode: DialnormMode) {
        self.dialnorm_mode = mode;
        self.dialnorm_state = DialnormState::new(mode, self.dialnorm_state.encoded_value());
    }

    /// Returns the currently committed semantic dialnorm state.
    #[must_use]
    pub const fn dialnorm_state(&self) -> DialnormState {
        self.dialnorm_state
    }

    /// Enables opt-in core stage timing. Normal decoding performs no timing
    /// clock reads unless this diagnostic mode is selected.
    pub fn enable_stage_timing(&mut self) {
        self.stage_timing_enabled = true;
        self.last_stage_timing = Eac3DecodeStageTiming::default();
    }

    /// Takes the most recent successful access-unit timing record.
    pub fn take_stage_timing(&mut self) -> Eac3DecodeStageTiming {
        std::mem::take(&mut self.last_stage_timing)
    }

    /// Decodes and assembles one indexed JOC access unit.
    ///
    /// `dither_values` is a deterministic sequence supplied by the caller and
    /// is reused from the start for each source substream. This keeps the
    /// normative decoder boundary pure while permitting any ETSI-allowed
    /// random dither sequence to be injected by an application.
    ///
    /// # Errors
    /// Returns a checked indexing, channel-map, audio-block, transform, or
    /// access-unit PCM alignment error. Decoder state is committed only after
    /// both source frames and the channel merge succeed.
    pub fn decode(
        &mut self,
        stream: &[u8],
        frames: &[SyncframeIndexEntry],
        unit: AccessUnitIndex,
        dither_values: &[f64],
    ) -> Result<DecodedAccessUnitPcm, Eac3Error> {
        self.decode_with_policy(
            stream,
            frames,
            unit,
            dither_values,
            InternalBasePolicy::DynamicRange(DynamicRangeControl::Line),
        )
    }

    /// Decodes and assembles one access unit with an explicit internal-base
    /// presentation policy. The default [`Self::decode`] behavior is kept
    /// unchanged for existing callers.
    pub fn decode_with_policy(
        &mut self,
        stream: &[u8],
        frames: &[SyncframeIndexEntry],
        unit: AccessUnitIndex,
        dither_values: &[f64],
        policy: InternalBasePolicy,
    ) -> Result<DecodedAccessUnitPcm, Eac3Error> {
        self.decode_pcm_planes_with_policy(stream, frames, unit, dither_values, policy)
            .map(|planes| planes.joc_input_pcm)
    }

    /// Decodes one access unit while retaining the independent compatibility
    /// presentation separately from the assembled JOC reconstruction input.
    ///
    /// # Errors
    /// Returns the same checked decode and assembly failures as
    /// [`Self::decode_with_policy`].
    #[doc(hidden)]
    pub fn decode_pcm_planes_with_policy(
        &mut self,
        stream: &[u8],
        frames: &[SyncframeIndexEntry],
        unit: AccessUnitIndex,
        dither_values: &[f64],
        policy: InternalBasePolicy,
    ) -> Result<DecodedJocAccessUnitPcm, Eac3Error> {
        let total_start = self.stage_timing_enabled.then(Instant::now);
        let mut stage_timing = self
            .stage_timing_enabled
            .then(Eac3DecodeStageTiming::default);
        if self.stage_timing_enabled {
            self.last_stage_timing = Eac3DecodeStageTiming::default();
        }
        let structure = validate_access_unit_frames(frames, unit, JocAccessUnitProfile::General)?;
        validate_short_access_unit_convsync(stream, frames, unit)?;
        let first = structure.independent;
        if first.header.stream_type == StreamType::LegacyIndependent
            && (structure.dependents.is_empty()
                || !matches!(first.header.bitstream_id, 6 | 8)
                || first.header.sample_rate != 48_000)
        {
            return Err(Eac3Error::UnsupportedJocAccessUnitFrameCount {
                actual: unit.frame_count,
            });
        }

        let allocation_start = stage_timing.is_some().then(Instant::now);
        let mut independent_synth = self.independent.clone();
        let mut dependent_synthesizers = self.dependent_synthesizers.clone();
        let mut dependent_configurations = self.dependent_configurations;
        if let (Some(timing), Some(start)) = (stage_timing.as_mut(), allocation_start) {
            timing.allocation_and_copy += start.elapsed();
        }
        let mut paired_dither = if self.legacy_flat7_dither
            && is_legacy_flat7_pair(stream, first, structure.dependents)
        {
            Some(self.paired_dither.unwrap_or_default())
        } else {
            None
        };
        let dependent_count = structure.dependents.len();
        for index in dependent_count..GENERAL_MAX_DEPENDENT_SUBSTREAMS {
            if let Some(synthesizer) = dependent_synthesizers[index].as_mut() {
                synthesizer.reset();
            }
            dependent_configurations[index] = None;
        }

        let mut group_independent_configuration = None;
        let mut group_dependent_configurations = [None; GENERAL_MAX_DEPENDENT_SUBSTREAMS];
        let mut previous_independent_configuration = self.independent_configuration;
        let mut final_independent_configuration = self.independent_configuration;
        let mut accumulated = None;
        let mut final_dialnorm = self.dialnorm_state;
        for (set_index, set) in structure.program_sets.iter().enumerate() {
            let dependent_drc = set
                .dependents
                .last()
                .map(|entry| dependent_dynamic_range_override(stream, *entry))
                .transpose()?;
            let (independent_info, independent, independent_configuration) = decode_frame(
                stream,
                set.independent,
                dither_values,
                &mut independent_synth,
                previous_independent_configuration,
                policy,
                dependent_drc.as_ref(),
                paired_dither.as_mut().map(|banks| &mut banks[0]),
                stage_timing.as_mut(),
            )?;
            if group_independent_configuration
                .is_some_and(|previous| previous != independent_configuration)
            {
                return Err(Eac3Error::SubstreamTimingMismatch { frame: set_index });
            }
            group_independent_configuration = Some(independent_configuration);
            previous_independent_configuration = Some(independent_configuration);
            final_independent_configuration = Some(independent_configuration);
            if set_index == 0
                && first.header.stream_type == StreamType::LegacyIndependent
                && independent_info.audio_coding_mode == 0
            {
                return Err(Eac3Error::UnsupportedAc3CodingTool {
                    tool: "Annex-J dual-mono core",
                });
            }
            let mut dependent = Vec::with_capacity(set.dependents.len());
            for entry in set.dependents {
                let dependent_id = usize::from(entry.header.substream_id);
                let synthesizer = dependent_synthesizers[dependent_id]
                    .get_or_insert_with(AudioPcmSynthesizer::new);
                let decoded = decode_frame(
                    stream,
                    *entry,
                    dither_values,
                    synthesizer,
                    dependent_configurations[dependent_id],
                    policy,
                    dependent_drc.as_ref(),
                    paired_dither.as_mut().map(|banks| &mut banks[1]),
                    stage_timing.as_mut(),
                )?;
                if group_dependent_configurations[dependent_id]
                    .is_some_and(|previous| previous != decoded.2)
                {
                    return Err(Eac3Error::SubstreamTimingMismatch { frame: set_index });
                }
                group_dependent_configurations[dependent_id] = Some(decoded.2);
                dependent_configurations[dependent_id] = Some(decoded.2);
                dependent.push(decoded);
            }
            let dependent_refs = dependent
                .iter()
                .map(|(info, pcm, _)| (info, pcm))
                .collect::<Vec<_>>();
            let segment_unit = AccessUnitIndex {
                first_frame: set.first_frame,
                frame_count: set.dependents.len() + 1,
                sample_rate: set.independent.header.sample_rate,
                samples: set.independent.header.samples,
            };
            let dialnorm = DialnormState::new(self.dialnorm_mode, independent_info.dialnorm);
            final_dialnorm = dialnorm;
            let segment = Eac3DecodeStageTiming::measure(
                stage_timing.as_mut(),
                |timing| &mut timing.pcm_assembly,
                || {
                    merge_substream_pcm_planes(
                        segment_unit,
                        &independent_info,
                        independent,
                        &dependent_refs,
                        dialnorm,
                    )
                },
            )?;
            if let Some(total) = accumulated.as_mut() {
                append_decoded_pcm_planes(total, segment)?;
            } else {
                accumulated = Some(segment);
            }
        }
        let output = accumulated.ok_or(Eac3Error::InvalidAccessUnitRange)?;
        if output.compatibility_pcm.samples != unit.samples
            || output.joc_input_pcm.samples != unit.samples
        {
            return Err(Eac3Error::AccessUnitPcmSampleCountMismatch {
                expected: usize::from(unit.samples),
                actual: usize::from(output.joc_input_pcm.samples),
            });
        }

        let commit_start = stage_timing.is_some().then(Instant::now);
        self.paired_dither = paired_dither;
        self.independent = independent_synth;
        self.dependent_synthesizers = dependent_synthesizers;
        self.dependent_configurations = dependent_configurations;
        self.independent_configuration = final_independent_configuration;
        self.dialnorm_state = final_dialnorm;
        if let (Some(timing), Some(start)) = (stage_timing.as_mut(), commit_start) {
            timing.decoder_state_commit += start.elapsed();
        }
        if let (Some(mut timing), Some(start)) = (stage_timing, total_start) {
            timing.total = start.elapsed();
            self.last_stage_timing = timing;
        }
        Ok(output)
    }
}

fn append_decoded_pcm_planes(
    target: &mut DecodedJocAccessUnitPcm,
    segment: DecodedJocAccessUnitPcm,
) -> Result<(), Eac3Error> {
    let DecodedJocAccessUnitPcm {
        compatibility_pcm,
        joc_input_pcm,
    } = segment;
    append_decoded_pcm(&mut target.compatibility_pcm, compatibility_pcm)?;
    append_decoded_pcm(&mut target.joc_input_pcm, joc_input_pcm)?;
    Ok(())
}

fn append_decoded_pcm(
    target: &mut DecodedAccessUnitPcm,
    segment: DecodedAccessUnitPcm,
) -> Result<(), Eac3Error> {
    if target.sample_rate != segment.sample_rate
        || target.channel_locations != segment.channel_locations
        || target.lfe_location != segment.lfe_location
        || target.channels.len() != segment.channels.len()
        || target.lfe.is_some() != segment.lfe.is_some()
    {
        return Err(Eac3Error::SubstreamTimingMismatch { frame: 0 });
    }
    let previous = target
        .dialnorm_segments
        .last()
        .map_or(target.dialnorm, |entry| entry.state);
    if previous != segment.dialnorm {
        target.dialnorm_segments.push(DialnormSegment {
            start_sample: target.samples,
            state: segment.dialnorm,
        });
    }
    for entry in segment.dialnorm_segments {
        target.dialnorm_segments.push(DialnormSegment {
            start_sample: target
                .samples
                .checked_add(entry.start_sample)
                .ok_or(Eac3Error::FrameSizeOverflow)?,
            state: entry.state,
        });
    }
    for (target_channel, segment_channel) in target.channels.iter_mut().zip(segment.channels) {
        target_channel.extend(segment_channel);
    }
    if let (Some(target_lfe), Some(segment_lfe)) = (target.lfe.as_mut(), segment.lfe) {
        target_lfe.extend(segment_lfe);
    }
    target.samples = target
        .samples
        .checked_add(segment.samples)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    if target.downmix == DownmixMetadata::default() {
        target.downmix = segment.downmix;
    }
    Ok(())
}

fn is_legacy_flat7_pair(
    stream: &[u8],
    independent: SyncframeIndexEntry,
    dependents: &[SyncframeIndexEntry],
) -> bool {
    let [dependent] = dependents else {
        return false;
    };
    if independent.header.stream_type != StreamType::LegacyIndependent
        || independent.header.bitstream_id != 6
        || dependent.header.bitstream_id != 16
        || independent.header.sample_rate != 48_000
        || independent.header.audio_blocks != 6
        || dependent.header.audio_blocks != 6
    {
        return false;
    }
    let info = |entry: SyncframeIndexEntry| {
        let end = entry.offset.checked_add(entry.header.frame_size)?;
        parse_bsi(stream.get(entry.offset..end)?).ok()
    };
    info(independent).is_some_and(|bsi| bsi.audio_coding_mode == 7 && bsi.lfe_on)
        && info(*dependent).is_some_and(|bsi| bsi.channel_map == Some(0x1a00) && !bsi.lfe_on)
}

fn decode_frame(
    stream: &[u8],
    entry: SyncframeIndexEntry,
    dither_values: &[f64],
    synthesizer: &mut AudioPcmSynthesizer,
    previous_configuration: Option<SubstreamPcmConfiguration>,
    policy: InternalBasePolicy,
    drc_override: Option<&DynamicRangeOverride>,
    mut paired_dither: Option<&mut PairedDitherBank>,
    mut timing: Option<&mut Eac3DecodeStageTiming>,
) -> Result<
    (
        BitstreamInformation,
        DecodedAudioPcm,
        SubstreamPcmConfiguration,
    ),
    Eac3Error,
> {
    let end = entry
        .offset
        .checked_add(entry.header.frame_size)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let bytes = stream
        .get(entry.offset..end)
        .ok_or(Eac3Error::TruncatedFrame {
            offset: entry.offset,
            declared: entry.header.frame_size,
            available: stream.len().saturating_sub(entry.offset),
        })?;
    let info = Eac3DecodeStageTiming::measure(
        timing.as_deref_mut(),
        |timing| &mut timing.syncframe_and_header_parsing,
        || crate::parse_audio_frame(bytes),
    )?
    .bsi;
    let configuration = SubstreamPcmConfiguration::from(&info);
    if previous_configuration.is_some_and(|previous| previous != configuration) {
        synthesizer.reset();
        if let Some(bank) = paired_dither.as_deref_mut() {
            *bank = PairedDitherBank::default();
        }
    }
    let pcm = decode_audio_frame_pcm_with_policy_override_and_timing(
        bytes,
        dither_values,
        synthesizer,
        policy,
        drc_override,
        paired_dither,
        timing,
    )?;
    Ok((info, pcm, configuration))
}

fn dependent_dynamic_range_override(
    stream: &[u8],
    entry: SyncframeIndexEntry,
) -> Result<DynamicRangeOverride, Eac3Error> {
    let end = entry
        .offset
        .checked_add(entry.header.frame_size)
        .ok_or(Eac3Error::FrameSizeOverflow)?;
    let bytes = stream
        .get(entry.offset..end)
        .ok_or(Eac3Error::TruncatedFrame {
            offset: entry.offset,
            declared: entry.header.frame_size,
            available: stream.len().saturating_sub(entry.offset),
        })?;
    let info = parse_bsi(bytes)?;
    let mut primary = Vec::with_capacity(usize::from(entry.header.audio_blocks));
    let mut secondary = Vec::new();
    let report = inspect_audio_block_carriers(bytes, |carrier| {
        if let Some(code) = carrier.dynamic_range {
            primary.push(code);
        }
        if let Some(code) = carrier.dynamic_range_2 {
            secondary.push(code);
        }
    })?;
    if report.unresolved_blocks != 0 {
        return Err(Eac3Error::AudioBlockCarrierTraversalUnresolved {
            examined_blocks: report.examined_blocks,
            unresolved_blocks: report.unresolved_blocks,
        });
    }
    Ok(DynamicRangeOverride {
        primary,
        secondary,
        compr: info.compr,
        compr_2: info.compr_2,
    })
}

fn standard_channel_locations(
    audio_coding_mode: u8,
    lfe_on: bool,
) -> Result<Vec<ChannelLocation>, Eac3Error> {
    let mut locations = match audio_coding_mode {
        0 => vec![ChannelLocation::Left, ChannelLocation::Right],
        1 => vec![ChannelLocation::Centre],
        2 => vec![ChannelLocation::Left, ChannelLocation::Right],
        3 => vec![
            ChannelLocation::Left,
            ChannelLocation::Centre,
            ChannelLocation::Right,
        ],
        4 => vec![
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Other(3), // Cs
        ],
        5 => vec![
            ChannelLocation::Left,
            ChannelLocation::Centre,
            ChannelLocation::Right,
            ChannelLocation::Other(3), // Cs
        ],
        6 => vec![
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
        ],
        7 => vec![
            ChannelLocation::Left,
            ChannelLocation::Centre,
            ChannelLocation::Right,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
        ],
        _ => return Err(Eac3Error::FrameSizeOverflow),
    };
    if lfe_on {
        locations.push(ChannelLocation::Lfe(0));
    }
    Ok(locations)
}

fn channel_locations(info: &BitstreamInformation) -> Result<Vec<ChannelLocation>, Eac3Error> {
    let Some(map) = info.channel_map else {
        return standard_channel_locations(info.audio_coding_mode, info.lfe_on);
    };
    let mut locations = Vec::new();
    for bit in 0..16_u8 {
        if map & (1_u16 << (15 - bit)) == 0 {
            continue;
        }
        locations.extend(match bit {
            0 => vec![ChannelLocation::Left],
            1 => vec![ChannelLocation::Centre],
            2 => vec![ChannelLocation::Right],
            3 => vec![ChannelLocation::LeftSurround],
            4 => vec![ChannelLocation::RightSurround],
            5 => vec![ChannelLocation::Other(1), ChannelLocation::Other(2)], // Lc/Rc
            6 => vec![ChannelLocation::LeftBack, ChannelLocation::RightBack],
            7 => vec![ChannelLocation::Other(3)], // Cs
            8 => vec![ChannelLocation::Other(4)], // Ts
            9 => vec![ChannelLocation::Other(5), ChannelLocation::Other(6)], // Lsd/Rsd
            10 => vec![ChannelLocation::Other(7), ChannelLocation::Other(8)], // Lw/Rw
            11 => vec![
                ChannelLocation::TopFrontLeft,
                ChannelLocation::TopFrontRight,
            ],
            12 => vec![ChannelLocation::Other(9)], // Vhc
            13 => vec![ChannelLocation::Other(10), ChannelLocation::Other(11)], // Lts/Rts
            14 => vec![ChannelLocation::Lfe(1)],
            15 => vec![ChannelLocation::Lfe(0)],
            _ => unreachable!(),
        });
    }
    Ok(locations)
}

fn validate_channel_description(
    info: &BitstreamInformation,
    full_bandwidth_channels: u8,
) -> Result<(), Eac3Error> {
    let locations = channel_locations(info)?;
    let full_band = locations
        .iter()
        .filter(|location| !matches!(location, ChannelLocation::Lfe(_)))
        .count();
    let lfe = locations
        .iter()
        .filter(|location| matches!(location, ChannelLocation::Lfe(_)))
        .count();
    if lfe > 1 {
        return Err(Eac3Error::MultipleLfeChannels);
    }
    if full_band != usize::from(full_bandwidth_channels) || lfe != usize::from(info.lfe_on) {
        return Err(Eac3Error::InvalidDependentChannelMap {
            expected: usize::from(full_bandwidth_channels) + usize::from(info.lfe_on),
            actual: locations.len(),
        });
    }
    Ok(())
}

fn assembled_channel_topology(
    independent: &BitstreamInformation,
    dependents: &[BitstreamInformation],
) -> Result<(Vec<ChannelLocation>, Option<ChannelLocation>), Eac3Error> {
    let mut channels = Vec::new();
    let mut lfe_location = None;
    for info in std::iter::once(independent).chain(dependents.iter()) {
        for location in channel_locations(info)? {
            if matches!(location, ChannelLocation::Lfe(_)) {
                if lfe_location.is_some_and(|current| current != location) {
                    return Err(Eac3Error::MultipleLfeChannels);
                }
                lfe_location = Some(location);
            } else if !channels.contains(&location) {
                channels.push(location);
            }
        }
    }
    channels.sort_by_key(|location| location_rank(*location));
    Ok((channels, lfe_location))
}

/// Returns the decoder's existing channel-map interpretation without decoding audio.
pub fn inspect_channel_locations(
    info: &BitstreamInformation,
) -> Result<Vec<ChannelLocation>, Eac3Error> {
    let full_bandwidth = standard_channel_locations(info.audio_coding_mode, false)?.len() as u8;
    validate_channel_description(info, full_bandwidth)?;
    channel_locations(info)
}

/// Validates existing dependent ownership and LFE rules without decoding audio.
pub fn inspect_programme_channels(
    independent: &BitstreamInformation,
    dependents: &[BitstreamInformation],
) -> Result<(Vec<ChannelLocation>, Option<ChannelLocation>), Eac3Error> {
    validate_dependent_channel_semantics(dependents)?;
    assembled_channel_topology(independent, dependents)
}

fn validate_dependent_channel_semantics<'a>(
    dependents: impl IntoIterator<Item = &'a BitstreamInformation>,
) -> Result<(), Eac3Error> {
    let mut locations = Vec::new();
    for info in dependents {
        for location in channel_locations(info)? {
            if locations.contains(&location) {
                if matches!(location, ChannelLocation::Lfe(_)) {
                    return Err(Eac3Error::MultipleLfeChannels);
                }
                return Err(Eac3Error::ConflictingDependentChannelLocation {
                    dependent_id: info.header.substream_id,
                    location: location.label().to_owned(),
                });
            }
            locations.push(location);
        }
    }
    Ok(())
}

#[cfg(test)]
fn merge_substreams(
    unit: AccessUnitIndex,
    independent_info: &BitstreamInformation,
    independent: DecodedAudioPcm,
    dependent: Option<(&BitstreamInformation, &DecodedAudioPcm)>,
) -> Result<DecodedAccessUnitPcm, Eac3Error> {
    match dependent {
        Some(dependent) => merge_substreams_many(
            unit,
            independent_info,
            independent,
            &[dependent],
            DialnormState::default(),
        ),
        None => merge_substreams_many(
            unit,
            independent_info,
            independent,
            &[],
            DialnormState::default(),
        ),
    }
}

#[cfg(test)]
fn merge_substreams_many(
    unit: AccessUnitIndex,
    independent_info: &BitstreamInformation,
    independent: DecodedAudioPcm,
    dependents: &[(&BitstreamInformation, &DecodedAudioPcm)],
    dialnorm: DialnormState,
) -> Result<DecodedAccessUnitPcm, Eac3Error> {
    merge_substreams_with_dialnorm(unit, independent_info, independent, dependents, dialnorm)
}

fn merge_substreams_with_dialnorm(
    unit: AccessUnitIndex,
    independent_info: &BitstreamInformation,
    independent: DecodedAudioPcm,
    dependents: &[(&BitstreamInformation, &DecodedAudioPcm)],
    dialnorm: DialnormState,
) -> Result<DecodedAccessUnitPcm, Eac3Error> {
    let mut channels = Vec::<(ChannelLocation, Vec<f64>)>::new();
    let independent_locations = channel_locations(independent_info)?;
    insert_channels(&mut channels, independent_locations, &independent)?;
    let mut lfe = independent.lfe.clone();
    let mut lfe_location = lfe_channel_location(independent_info)?;
    validate_dependent_channel_semantics(dependents.iter().map(|(info, _)| *info))?;
    let mut dependent_lfe_seen = false;
    for (info, pcm) in dependents {
        let locations = channel_locations(info)?;
        insert_channels(&mut channels, locations, pcm)?;
        if let Some(dependent_lfe) = &pcm.lfe {
            if dependent_lfe_seen {
                return Err(Eac3Error::MultipleLfeChannels);
            }
            dependent_lfe_seen = true;
            let dependent_lfe_location =
                lfe_channel_location(info)?.ok_or(Eac3Error::InvalidDependentChannelMap {
                    expected: 1,
                    actual: 0,
                })?;
            if lfe_location.is_some_and(|current| current != dependent_lfe_location) {
                return Err(Eac3Error::MultipleLfeChannels);
            }
            lfe_location = Some(dependent_lfe_location);
            lfe = Some(dependent_lfe.clone());
        }
    }
    if let Some((_, mismatched)) = channels
        .iter()
        .find(|(_, pcm)| pcm.len() != usize::from(unit.samples))
    {
        return Err(Eac3Error::AccessUnitPcmSampleCountMismatch {
            expected: usize::from(unit.samples),
            actual: mismatched.len(),
        });
    }
    if lfe
        .as_ref()
        .is_some_and(|pcm| pcm.len() != usize::from(unit.samples))
    {
        return Err(Eac3Error::AccessUnitPcmSampleCountMismatch {
            expected: usize::from(unit.samples),
            actual: lfe.as_ref().map_or(0, Vec::len),
        });
    }
    channels.sort_by_key(|(location, _)| location_rank(*location));
    let (channel_locations, channels) = channels.into_iter().unzip();
    Ok(DecodedAccessUnitPcm {
        sample_rate: unit.sample_rate,
        samples: unit.samples,
        channel_locations,
        channels,
        lfe_location,
        lfe,
        downmix: if independent_info.downmix == DownmixMetadata::default() {
            dependents
                .iter()
                .rev()
                .map(|(info, _)| info.downmix)
                .find(|downmix| *downmix != DownmixMetadata::default())
                .unwrap_or_default()
        } else {
            independent_info.downmix
        },
        dialnorm,
        dialnorm_segments: Vec::new(),
    })
}

fn merge_substream_pcm_planes(
    unit: AccessUnitIndex,
    independent_info: &BitstreamInformation,
    independent: DecodedAudioPcm,
    dependents: &[(&BitstreamInformation, &DecodedAudioPcm)],
    dialnorm: DialnormState,
) -> Result<DecodedJocAccessUnitPcm, Eac3Error> {
    let mut compatibility_pcm =
        merge_substreams_with_dialnorm(unit, independent_info, independent.clone(), &[], dialnorm)?;
    let joc_input_pcm =
        merge_substreams_with_dialnorm(unit, independent_info, independent, dependents, dialnorm)?;
    // Mixing metadata remains programme-scoped: retain the established
    // independent-first, dependent-fallback selection even though the
    // compatibility audio samples themselves are strictly I0-only.
    compatibility_pcm.downmix = joc_input_pcm.downmix;
    Ok(DecodedJocAccessUnitPcm {
        compatibility_pcm,
        joc_input_pcm,
    })
}

fn lfe_channel_location(info: &BitstreamInformation) -> Result<Option<ChannelLocation>, Eac3Error> {
    let locations = channel_locations(info)?;
    let mut lfe_locations = locations
        .into_iter()
        .filter(|location| matches!(location, ChannelLocation::Lfe(_)));
    let first = lfe_locations.next();
    if lfe_locations.next().is_some() {
        return Err(Eac3Error::MultipleLfeChannels);
    }
    Ok(first)
}

fn insert_channels(
    target: &mut Vec<(ChannelLocation, Vec<f64>)>,
    locations: Vec<ChannelLocation>,
    pcm: &DecodedAudioPcm,
) -> Result<(), Eac3Error> {
    let full_locations = locations
        .iter()
        .filter(|location| !matches!(location, ChannelLocation::Lfe(_)))
        .count();
    let lfe_locations = locations
        .iter()
        .filter(|location| matches!(location, ChannelLocation::Lfe(_)))
        .count();
    if lfe_locations > 1 {
        return Err(Eac3Error::MultipleLfeChannels);
    }
    if full_locations != pcm.channels.len() || lfe_locations != usize::from(pcm.lfe.is_some()) {
        return Err(Eac3Error::InvalidDependentChannelMap {
            expected: locations.len(),
            actual: pcm.channels.len() + usize::from(pcm.lfe.is_some()),
        });
    }
    let mut channel_index = 0;
    for location in locations {
        if matches!(location, ChannelLocation::Lfe(_)) {
            continue;
        }
        let data = pcm.channels[channel_index].clone();
        channel_index += 1;
        if let Some(existing) = target.iter_mut().find(|(current, _)| *current == location) {
            existing.1 = data;
        } else {
            target.push((location, data));
        }
    }
    Ok(())
}

fn location_rank(location: ChannelLocation) -> (u8, u8) {
    match location {
        ChannelLocation::Left => (0, 0),
        ChannelLocation::Right => (1, 0),
        ChannelLocation::Centre => (2, 0),
        ChannelLocation::LeftSurround => (3, 0),
        ChannelLocation::RightSurround => (4, 0),
        ChannelLocation::LeftBack => (5, 0),
        ChannelLocation::RightBack => (6, 0),
        ChannelLocation::TopFrontLeft => (7, 0),
        ChannelLocation::TopFrontRight => (8, 0),
        ChannelLocation::Other(value) => (9, value),
        ChannelLocation::Lfe(value) => (10, value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn info(audio_coding_mode: u8, channel_map: Option<u16>) -> BitstreamInformation {
        info_with(audio_coding_mode, false, channel_map)
    }

    fn info_with(
        audio_coding_mode: u8,
        lfe_on: bool,
        channel_map: Option<u16>,
    ) -> BitstreamInformation {
        BitstreamInformation {
            header: crate::SyncframeHeader {
                stream_type: StreamType::Independent,
                substream_id: 0,
                bitstream_id: 16,
                frame_size: 0,
                sample_rate: 48_000,
                audio_blocks: 1,
                samples: 1,
            },
            bitstream_mode: None,
            audio_coding_mode,
            lfe_on,
            bitstream_id: 16,
            dialnorm: 31,
            dialnorm_2: None,
            compr: None,
            compr_2: None,
            downmix: DownmixMetadata::default(),
            channel_map,
            convsync: None,
            addbsi: None,
        }
    }

    fn frame_entry(stream_type: StreamType, substream_id: u8) -> SyncframeIndexEntry {
        SyncframeIndexEntry {
            offset: 0,
            header: crate::SyncframeHeader {
                stream_type,
                substream_id,
                bitstream_id: 16,
                frame_size: 16,
                sample_rate: 48_000,
                audio_blocks: 6,
                samples: 1536,
            },
        }
    }

    fn short_frame_entry() -> SyncframeIndexEntry {
        let mut entry = frame_entry(StreamType::Independent, 0);
        entry.header.audio_blocks = 1;
        entry.header.samples = 256;
        entry
    }

    #[test]
    fn general_profile_allows_two_dependents_but_cmaf_does_not() {
        let frames = [
            frame_entry(StreamType::Independent, 0),
            frame_entry(StreamType::Dependent, 0),
            frame_entry(StreamType::Dependent, 1),
        ];
        let unit = AccessUnitIndex {
            first_frame: 0,
            frame_count: frames.len(),
            sample_rate: 48_000,
            samples: 1536,
        };
        assert!(validate_access_unit_frames(&frames, unit, JocAccessUnitProfile::General).is_ok());
        assert!(matches!(
            validate_access_unit_frames(&frames, unit, JocAccessUnitProfile::Cmaf),
            Err(Eac3Error::UnsupportedJocAccessUnitFrameCount { actual: 3 })
        ));
    }

    #[test]
    fn cmaf_profile_rejects_a_grouped_short_block_unit() {
        let frames = [
            short_frame_entry(),
            short_frame_entry(),
            short_frame_entry(),
            short_frame_entry(),
            short_frame_entry(),
            short_frame_entry(),
        ];
        let unit = AccessUnitIndex {
            first_frame: 0,
            frame_count: frames.len(),
            sample_rate: 48_000,
            samples: 1536,
        };

        assert!(matches!(
            validate_access_unit_frames(&frames, unit, JocAccessUnitProfile::Cmaf),
            Err(Eac3Error::UnsupportedJocAccessUnitFrameCount { actual: 6 })
        ));
    }

    fn independent_channel_map_oracle(map: u16) -> Vec<ChannelLocation> {
        let mut locations = Vec::new();
        for bit in 0..16_u8 {
            if map & (1_u16 << (15 - bit)) == 0 {
                continue;
            }
            match bit {
                0 => locations.push(ChannelLocation::Left),
                1 => locations.push(ChannelLocation::Centre),
                2 => locations.push(ChannelLocation::Right),
                3 => locations.push(ChannelLocation::LeftSurround),
                4 => locations.push(ChannelLocation::RightSurround),
                5 => locations.extend([ChannelLocation::Other(1), ChannelLocation::Other(2)]),
                6 => locations.extend([ChannelLocation::LeftBack, ChannelLocation::RightBack]),
                7 => locations.push(ChannelLocation::Other(3)),
                8 => locations.push(ChannelLocation::Other(4)),
                9 => locations.extend([ChannelLocation::Other(5), ChannelLocation::Other(6)]),
                10 => locations.extend([ChannelLocation::Other(7), ChannelLocation::Other(8)]),
                11 => locations.extend([
                    ChannelLocation::TopFrontLeft,
                    ChannelLocation::TopFrontRight,
                ]),
                12 => locations.push(ChannelLocation::Other(9)),
                13 => locations.extend([ChannelLocation::Other(10), ChannelLocation::Other(11)]),
                14 => locations.push(ChannelLocation::Lfe(1)),
                15 => locations.push(ChannelLocation::Lfe(0)),
                _ => unreachable!(),
            }
        }
        locations
    }

    #[test]
    fn every_chanmap_value_matches_an_independent_table_e_1_4_transcription() {
        for map in 0..=u16::MAX {
            assert_eq!(
                channel_locations(&info(1, Some(map))).expect("bounded channel map"),
                independent_channel_map_oracle(map),
                "chanmap {map:#06x}"
            );
        }
    }

    #[test]
    fn implicit_configuration_matches_explicit_order_for_every_acmod_and_lfe() {
        for acmod in 0..8 {
            for lfe_on in [false, true] {
                let mut implicit = info_with(acmod, lfe_on, None);
                implicit.header.stream_type = StreamType::Dependent;
                let configuration = SubstreamPcmConfiguration::from(&implicit);
                let mut explicit = implicit.clone();
                explicit.channel_map = Some(configuration.channel_map.expect("standard map"));
                assert_eq!(
                    channel_locations(&implicit).expect("standard channel order"),
                    channel_locations(&explicit).expect("explicit channel order"),
                    "acmod={acmod}, lfeon={lfe_on}"
                );
                assert_eq!(configuration, SubstreamPcmConfiguration::from(&explicit));
            }
        }
    }

    #[test]
    fn canonical_configuration_preserves_real_reset_discriminators() {
        let mut original = info(1, None);
        original.header.stream_type = StreamType::Dependent;
        let configuration = SubstreamPcmConfiguration::from(&original);
        let mut variants = vec![original.clone(); 7];
        variants[0].header.stream_type = StreamType::Independent;
        variants[1].bitstream_id = 15;
        variants[2].bitstream_mode = Some(1);
        variants[3].header.sample_rate = 44_100;
        variants[4].audio_coding_mode = 2;
        variants[5].lfe_on = true;
        variants[6].channel_map = Some(0x8000); // Centre becomes Left
        for variant in variants {
            assert_ne!(configuration, SubstreamPcmConfiguration::from(&variant));
        }

        // Equal location lists do not make dual-mono and stereo coding equal.
        assert_ne!(
            SubstreamPcmConfiguration::from(&info(0, None)),
            SubstreamPcmConfiguration::from(&info(2, Some(0xa000)))
        );
        // An explicit LFE2 identity must not alias implicit LFE1.
        assert_ne!(
            SubstreamPcmConfiguration::from(&info_with(1, true, None)),
            SubstreamPcmConfiguration::from(&info_with(1, true, Some(0x4002)))
        );
    }

    #[test]
    fn dependent_pair_supplements_the_independent_five_channel_order() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0], vec![5.0]],
            lfe: None,
        };
        let dependent = DecodedAudioPcm {
            channels: vec![vec![6.0], vec![7.0]],
            lfe: None,
        };
        let dependent_info = info(2, Some(1 << 9)); // custom bit 6: Lb/Rb
        let output = merge_substreams(
            AccessUnitIndex {
                first_frame: 0,
                frame_count: 2,
                sample_rate: 48_000,
                samples: 1,
            },
            &info(7, None),
            independent,
            Some((&dependent_info, &dependent)),
        )
        .expect("valid 7.X channel merge");
        assert_eq!(
            output.channels,
            vec![
                vec![1.0],
                vec![3.0],
                vec![2.0],
                vec![4.0],
                vec![5.0],
                vec![6.0],
                vec![7.0]
            ]
        );
        output.validate_joc_topology().expect("Table 47 7.X");
    }

    #[test]
    fn dual_plane_assembly_preserves_i0_compatibility_and_seven_input_joc_ownership() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0], vec![5.0]],
            lfe: Some(vec![8.0]),
        };
        let dependent = DecodedAudioPcm {
            channels: vec![vec![6.0], vec![7.0]],
            lfe: None,
        };
        let mut dependent_info = info(2, Some(1 << 9));
        dependent_info.downmix.dmixmod = Some(1);
        let planes = merge_substream_pcm_planes(
            AccessUnitIndex {
                first_frame: 0,
                frame_count: 2,
                sample_rate: 48_000,
                samples: 1,
            },
            &info_with(7, true, None),
            independent,
            &[(&dependent_info, &dependent)],
            DialnormState::default(),
        )
        .expect("valid dual-plane 7.X assembly");

        assert_eq!(
            planes.compatibility_pcm.channel_locations,
            vec![
                ChannelLocation::Left,
                ChannelLocation::Right,
                ChannelLocation::Centre,
                ChannelLocation::LeftSurround,
                ChannelLocation::RightSurround,
            ]
        );
        assert_eq!(
            planes.compatibility_pcm.channels,
            vec![vec![1.0], vec![3.0], vec![2.0], vec![4.0], vec![5.0]]
        );
        assert_eq!(
            planes.joc_input_pcm.channel_locations,
            vec![
                ChannelLocation::Left,
                ChannelLocation::Right,
                ChannelLocation::Centre,
                ChannelLocation::LeftSurround,
                ChannelLocation::RightSurround,
                ChannelLocation::LeftBack,
                ChannelLocation::RightBack,
            ]
        );
        assert_eq!(planes.joc_input_pcm.channels[5], vec![6.0]);
        assert_eq!(planes.joc_input_pcm.channels[6], vec![7.0]);
        assert_eq!(planes.compatibility_pcm.downmix.dmixmod, Some(1));
        assert_ne!(
            planes.compatibility_pcm.channels[0].as_ptr(),
            planes.joc_input_pcm.channels[0].as_ptr(),
            "the two semantic planes must not alias storage"
        );
        planes
            .joc_input_pcm
            .validate_joc_topology()
            .expect("Table 47 7.X");
    }

    #[test]
    fn dependent_standard_channels_replace_matching_independent_channels() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0], vec![5.0]],
            lfe: None,
        };
        let dependent = DecodedAudioPcm {
            channels: vec![vec![9.0], vec![8.0]],
            lfe: None,
        };
        let dependent_info = info(2, None);
        let output = merge_substreams(
            AccessUnitIndex {
                first_frame: 0,
                frame_count: 2,
                sample_rate: 48_000,
                samples: 1,
            },
            &info(7, None),
            independent,
            Some((&dependent_info, &dependent)),
        )
        .expect("valid replacement merge");
        assert_eq!(
            output.channels,
            vec![vec![9.0], vec![8.0], vec![2.0], vec![4.0], vec![5.0]]
        );
    }

    #[test]
    fn custom_map_replaces_left_and_supplements_rear_pair_in_canonical_order() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0], vec![5.0]],
            lfe: None,
        };
        let dependent = DecodedAudioPcm {
            channels: vec![vec![10.0], vec![20.0], vec![21.0]],
            lfe: None,
        };
        let output = merge_substreams(
            AccessUnitIndex {
                first_frame: 0,
                frame_count: 2,
                sample_rate: 48_000,
                samples: 1,
            },
            &info(7, None),
            independent,
            Some((&info(3, Some(0x8200)), &dependent)),
        )
        .expect("replacement plus Lrs/Rrs supplement");
        assert_eq!(
            output.channels,
            vec![
                vec![10.0],
                vec![3.0],
                vec![2.0],
                vec![4.0],
                vec![5.0],
                vec![20.0],
                vec![21.0]
            ]
        );
        output.validate_joc_topology().expect("Table 47 7.X");
    }

    #[test]
    fn custom_map_supplements_the_height_pair_in_canonical_order() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0], vec![5.0]],
            lfe: None,
        };
        let dependent = DecodedAudioPcm {
            channels: vec![vec![30.0], vec![31.0]],
            lfe: None,
        };
        let output = merge_substreams(
            AccessUnitIndex {
                first_frame: 0,
                frame_count: 2,
                sample_rate: 48_000,
                samples: 1,
            },
            &info(7, None),
            independent,
            Some((&info(2, Some(0x0010)), &dependent)),
        )
        .expect("Vhl/Vhr supplement");
        assert_eq!(
            output.channels,
            vec![
                vec![1.0],
                vec![3.0],
                vec![2.0],
                vec![4.0],
                vec![5.0],
                vec![30.0],
                vec![31.0]
            ]
        );
        output.validate_joc_topology().expect("Table 47 5.X+2");
        output
            .validate_joc_downmix_topology(2)
            .expect("idx2 Table 47 5.X+2");
        output
            .validate_joc_downmix_topology(4)
            .expect("idx4 Table 47 5.X+2");
    }

    #[test]
    fn dependent_custom_map_replaces_centre_and_lfe_without_touching_other_channels() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0], vec![5.0]],
            lfe: Some(vec![6.0]),
        };
        let dependent = DecodedAudioPcm {
            channels: vec![vec![9.0]],
            lfe: Some(vec![99.0]),
        };
        let output = merge_substreams(
            AccessUnitIndex {
                first_frame: 0,
                frame_count: 2,
                sample_rate: 48_000,
                samples: 1,
            },
            &info_with(7, true, None),
            independent,
            Some((&info_with(1, true, Some(0x4001)), &dependent)),
        )
        .expect("centre and LFE replacement");
        assert_eq!(
            output.channels,
            vec![vec![1.0], vec![3.0], vec![9.0], vec![4.0], vec![5.0]]
        );
        assert_eq!(output.lfe, Some(vec![99.0]));
        output.validate_joc_topology().expect("Table 47 5.1");
    }

    #[test]
    fn sample_count_error_reports_the_actual_mismatched_channel() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0], vec![2.0]],
            lfe: None,
        };
        let dependent = DecodedAudioPcm {
            channels: vec![vec![9.0, 9.5]],
            lfe: None,
        };
        assert_eq!(
            merge_substreams(
                AccessUnitIndex {
                    first_frame: 0,
                    frame_count: 2,
                    sample_rate: 48_000,
                    samples: 1,
                },
                &info(2, None),
                independent,
                Some((&info(1, Some(0x4000)), &dependent)),
            ),
            Err(Eac3Error::AccessUnitPcmSampleCountMismatch {
                expected: 1,
                actual: 2,
            })
        );
    }

    #[test]
    fn two_lfe_locations_are_rejected_instead_of_silently_collapsing() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0]],
            lfe: None,
        };
        let dependent = DecodedAudioPcm {
            channels: Vec::new(),
            lfe: Some(vec![2.0]),
        };
        assert_eq!(
            merge_substreams(
                AccessUnitIndex {
                    first_frame: 0,
                    frame_count: 2,
                    sample_rate: 48_000,
                    samples: 1,
                },
                &info(1, None),
                independent,
                Some((&info_with(1, true, Some(0x0003)), &dependent)),
            ),
            Err(Eac3Error::MultipleLfeChannels)
        );
    }

    #[test]
    fn distinct_lfe_locations_across_substreams_are_not_conflated() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0]],
            lfe: Some(vec![2.0]),
        };
        let dependent = DecodedAudioPcm {
            channels: Vec::new(),
            lfe: Some(vec![3.0]),
        };
        assert_eq!(
            merge_substreams(
                AccessUnitIndex {
                    first_frame: 0,
                    frame_count: 2,
                    sample_rate: 48_000,
                    samples: 1,
                },
                &info_with(1, true, None),
                independent,
                Some((&info_with(1, true, Some(0x0002)), &dependent)),
            ),
            Err(Eac3Error::MultipleLfeChannels)
        );
    }

    #[test]
    fn complete_joc_boundary_rejects_non_table_47_topology() {
        let mono = DecodedAccessUnitPcm {
            sample_rate: 48_000,
            samples: 1,
            channel_locations: vec![ChannelLocation::Centre],
            channels: vec![vec![1.0]],
            lfe_location: None,
            lfe: None,
            downmix: DownmixMetadata::default(),
            dialnorm: DialnormState::default(),
            dialnorm_segments: Vec::new(),
        };
        assert_eq!(
            mono.validate_joc_topology(),
            Err(Eac3Error::UnsupportedJocChannelTopology {
                full_band_channels: 1,
                lfe_present: false,
            })
        );

        let mut lfe2 = DecodedAccessUnitPcm {
            sample_rate: 48_000,
            samples: 1,
            channel_locations: vec![
                ChannelLocation::Left,
                ChannelLocation::Right,
                ChannelLocation::Centre,
                ChannelLocation::LeftSurround,
                ChannelLocation::RightSurround,
            ],
            channels: vec![vec![1.0]; 5],
            lfe_location: Some(ChannelLocation::Lfe(1)),
            lfe: Some(vec![2.0]),
            downmix: DownmixMetadata::default(),
            dialnorm: DialnormState::default(),
            dialnorm_segments: Vec::new(),
        };
        assert!(matches!(
            lfe2.validate_joc_topology(),
            Err(Eac3Error::UnsupportedJocChannelTopology { .. })
        ));
        lfe2.lfe_location = Some(ChannelLocation::Lfe(0));
        lfe2.validate_joc_topology().expect("Table 47 5.1");
    }

    #[test]
    fn idx1_requires_rear_flat7x_while_idx4_is_not_given_that_identity() {
        let mut pcm = DecodedAccessUnitPcm {
            sample_rate: 48_000,
            samples: 1,
            channel_locations: vec![
                ChannelLocation::Left,
                ChannelLocation::Right,
                ChannelLocation::Centre,
                ChannelLocation::LeftSurround,
                ChannelLocation::RightSurround,
                ChannelLocation::TopFrontLeft,
                ChannelLocation::TopFrontRight,
            ],
            channels: vec![vec![0.0]; 7],
            lfe_location: Some(ChannelLocation::Lfe(0)),
            lfe: Some(vec![0.0]),
            downmix: DownmixMetadata::default(),
            dialnorm: DialnormState::default(),
            dialnorm_segments: Vec::new(),
        };
        assert!(pcm.validate_joc_downmix_topology(1).is_err());
        assert!(pcm.validate_joc_downmix_topology(4).is_ok());
        assert!(!pcm.is_standard_flat7x_joc_input(4));
        pcm.channel_locations[5] = ChannelLocation::LeftBack;
        pcm.channel_locations[6] = ChannelLocation::RightBack;
        assert!(pcm.validate_joc_downmix_topology(4).is_err());
        pcm.validate_joc_downmix_topology(1)
            .expect("idx1 exact flat-7.X topology");
        assert!(pcm.is_standard_flat7x_joc_input(1));
    }

    #[test]
    fn every_table_47_index_requires_its_exact_channel_topology() {
        let five = DecodedAccessUnitPcm {
            sample_rate: 48_000,
            samples: 1,
            channel_locations: vec![
                ChannelLocation::Left,
                ChannelLocation::Right,
                ChannelLocation::Centre,
                ChannelLocation::LeftSurround,
                ChannelLocation::RightSurround,
            ],
            channels: vec![vec![0.0]; 5],
            lfe_location: Some(ChannelLocation::Lfe(0)),
            lfe: Some(vec![0.0]),
            downmix: DownmixMetadata::default(),
            dialnorm: DialnormState::default(),
            dialnorm_segments: Vec::new(),
        };
        let rear = DecodedAccessUnitPcm {
            channel_locations: vec![
                ChannelLocation::Left,
                ChannelLocation::Right,
                ChannelLocation::Centre,
                ChannelLocation::LeftSurround,
                ChannelLocation::RightSurround,
                ChannelLocation::LeftBack,
                ChannelLocation::RightBack,
            ],
            channels: vec![vec![0.0]; 7],
            ..five.clone()
        };
        let height = DecodedAccessUnitPcm {
            channel_locations: vec![
                ChannelLocation::Left,
                ChannelLocation::Right,
                ChannelLocation::Centre,
                ChannelLocation::LeftSurround,
                ChannelLocation::RightSurround,
                ChannelLocation::TopFrontLeft,
                ChannelLocation::TopFrontRight,
            ],
            channels: vec![vec![0.0]; 7],
            ..five.clone()
        };

        for index in [0, 3] {
            five.validate_joc_topology().expect("5.X with LFE");
            assert!(five.validate_joc_downmix_topology(index).is_ok());
            assert!(rear.validate_joc_downmix_topology(index).is_err());
            assert!(height.validate_joc_downmix_topology(index).is_err());
        }
        rear.validate_joc_topology().expect("7.X with LFE");
        assert!(five.validate_joc_downmix_topology(1).is_err());
        assert!(rear.validate_joc_downmix_topology(1).is_ok());
        assert!(height.validate_joc_downmix_topology(1).is_err());
        for index in [2, 4] {
            height.validate_joc_topology().expect("5.X+2 with LFE");
            assert!(five.validate_joc_downmix_topology(index).is_err());
            assert!(rear.validate_joc_downmix_topology(index).is_err());
            assert!(height.validate_joc_downmix_topology(index).is_ok());
        }
        for index in [5, 6, 7] {
            assert!(five.validate_joc_downmix_topology(index).is_err());
            assert!(rear.validate_joc_downmix_topology(index).is_err());
            assert!(height.validate_joc_downmix_topology(index).is_err());
        }
    }

    #[test]
    fn standard_mono_surround_and_custom_cs_share_a_location() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0]],
            lfe: None,
        };
        let dependent = DecodedAudioPcm {
            channels: vec![vec![9.0], vec![8.0], vec![7.0]],
            lfe: None,
        };
        let dependent_info = info(4, None);
        let output = merge_substreams(
            AccessUnitIndex {
                first_frame: 0,
                frame_count: 2,
                sample_rate: 48_000,
                samples: 1,
            },
            &info(5, None),
            independent,
            Some((&dependent_info, &dependent)),
        )
        .expect("standard S channel replacement");
        assert_eq!(
            output.channels,
            vec![vec![9.0], vec![8.0], vec![2.0], vec![7.0]]
        );
    }

    #[test]
    fn multiple_dependents_replace_and_supplement_in_dependent_id_order() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0], vec![5.0]],
            lfe: None,
        };
        let dependent_zero = DecodedAudioPcm {
            channels: vec![vec![10.0]],
            lfe: None,
        };
        let dependent_one = DecodedAudioPcm {
            channels: vec![vec![20.0], vec![21.0]],
            lfe: None,
        };
        let dependent_two = DecodedAudioPcm {
            channels: vec![vec![30.0]],
            lfe: None,
        };
        let mut dependent_zero_info = info(1, Some(0x4000)); // Centre replacement
        dependent_zero_info.header.substream_id = 0;
        let mut dependent_one_info = info(2, Some(0x0200)); // Lrs/Rrs supplement
        dependent_one_info.header.substream_id = 1;
        let mut dependent_two_info = info(1, Some(0x8000)); // Left replacement
        dependent_two_info.header.substream_id = 2;
        let output = merge_substreams_many(
            AccessUnitIndex {
                first_frame: 0,
                frame_count: 4,
                sample_rate: 48_000,
                samples: 1,
            },
            &info(7, None),
            independent,
            &[
                (&dependent_zero_info, &dependent_zero),
                (&dependent_one_info, &dependent_one),
                (&dependent_two_info, &dependent_two),
            ],
            DialnormState::default(),
        )
        .expect("valid three-dependent assembly");
        assert_eq!(
            output.channel_locations,
            vec![
                ChannelLocation::Left,
                ChannelLocation::Right,
                ChannelLocation::Centre,
                ChannelLocation::LeftSurround,
                ChannelLocation::RightSurround,
                ChannelLocation::LeftBack,
                ChannelLocation::RightBack,
            ]
        );
        assert_eq!(
            output.channels,
            vec![
                vec![30.0],
                vec![3.0],
                vec![10.0],
                vec![4.0],
                vec![5.0],
                vec![20.0],
                vec![21.0],
            ]
        );
    }

    #[test]
    fn duplicate_dependent_channel_locations_are_rejected() {
        let independent = DecodedAudioPcm {
            channels: vec![vec![1.0], vec![2.0], vec![3.0], vec![4.0], vec![5.0]],
            lfe: None,
        };
        let dependent = DecodedAudioPcm {
            channels: vec![vec![9.0]],
            lfe: None,
        };
        let mut first_info = info(1, Some(0x4000));
        first_info.header.substream_id = 0;
        let mut second_info = info(1, Some(0x4000));
        second_info.header.substream_id = 1;
        assert!(matches!(
            merge_substreams_many(
                AccessUnitIndex {
                    first_frame: 0,
                    frame_count: 3,
                    sample_rate: 48_000,
                    samples: 1,
                },
                &info(7, None),
                independent,
                &[(&first_info, &dependent), (&second_info, &dependent)],
                DialnormState::default(),
            ),
            Err(Eac3Error::ConflictingDependentChannelLocation {
                dependent_id: 1,
                ..
            })
        ));
    }

    #[test]
    fn programme_layout_names_cover_idx0_to_idx4_and_keep_lfe_outside_reconstruction_inputs() {
        let five = vec![
            ChannelLocation::Left,
            ChannelLocation::Right,
            ChannelLocation::Centre,
            ChannelLocation::LeftSurround,
            ChannelLocation::RightSurround,
        ];
        let flat_seven = [
            five.clone(),
            vec![ChannelLocation::LeftBack, ChannelLocation::RightBack],
        ]
        .concat();
        let height_seven = [
            five.clone(),
            vec![
                ChannelLocation::TopFrontLeft,
                ChannelLocation::TopFrontRight,
            ],
        ]
        .concat();

        assert_eq!(programme_layout_name(&five, None), "5.0");
        assert_eq!(
            programme_layout_name(&five, Some(ChannelLocation::Lfe(0))),
            "5.1"
        );
        assert_eq!(
            programme_layout_name(&flat_seven, Some(ChannelLocation::Lfe(0))),
            "7.1"
        );
        assert_eq!(
            programme_layout_name(&height_seven, Some(ChannelLocation::Lfe(0))),
            "5.1.2"
        );
        // idx0/idx3 share the five-input programme layout; idx2/idx4 share
        // the seven-input height programme layout.
        assert_eq!(
            programme_layout_name(&five, Some(ChannelLocation::Lfe(0))),
            "5.1"
        );
        assert_eq!(
            programme_layout_name(&height_seven, Some(ChannelLocation::Lfe(0))),
            "5.1.2"
        );
        assert_eq!(
            programme_layout_name(&five, Some(ChannelLocation::Lfe(1))),
            "Extended (L R C Ls Rs + LFE2)"
        );
    }
}
