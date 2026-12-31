//! External FFmpeg-facing packet/frame bridge for OpenJOC.
//!
//! This crate is not a libavcodec plugin. Its core accepts borrowed compressed
//! packet bytes plus an `AVStream.time_base` equivalent, assembles bounded
//! AC-3/E-AC-3 JOC access units, positively admits JOC, and drives
//! `OpenJocSession`.
//! With the `ffmpeg` feature it also owns real, public-API-allocated AVFrames
//! and exposes a small libavformat demux helper.

#![cfg_attr(feature = "ffmpeg", allow(unsafe_code))]

// pattern: Mixed (unavoidable)
// Reason: this existing crate keeps the production FFmpeg bridge and its test-only deterministic fixture exporters together.

use openjoc_api::{
    AppliedBinauralUpdate, BinauralUpdateAcceptance, BinauralUpdateApplyFailure,
    FINAL_LINKED_GAIN_LATENCY_SAMPLES, ListenerOrientationPreparer, OpenJocConfig, OpenJocError,
    OpenJocObjectPositionEvent, OpenJocObjectPositionStatus, OpenJocPacket, OpenJocPcmFrame,
    OpenJocSession, PreparedBinauralUpdate, QMF_LATENCY_SAMPLES, RenderError, RenderMode,
};
pub use openjoc_container::cmaf::{
    CmafJocTrack, CmafTrackMetadata, Ec3SpecificBox, Ec3SubstreamConfig, parse_ec3_specific_box,
};
use openjoc_eac3::{
    AccessUnitIndex, AccessUnitParse, GENERAL_MAX_ACCESS_UNIT_BYTES,
    GENERAL_MAX_ACCESS_UNIT_FRAMES, StreamType, index_syncframes, parse_access_unit_bounds,
};
pub use openjoc_inspect::{LiveInspectionObserver, LiveInspectionSnapshot};
use openjoc_scene::SpeakerLayoutPreset;
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
    time::{Duration, Instant},
};

#[cfg(feature = "ffmpeg")]
mod ffi;
#[cfg(feature = "ffmpeg")]
pub use ffi::{
    AvFrame, DemuxPacket, Demuxer, FfmpegLibraryVersions, LibraryVersion, ReceiveAvOutcome,
};

/// OpenJOC's fixed decoded sample rate and the AVFrame time base used here.
pub const SAMPLE_RATE: u32 = 48_000;
/// `AV_NOPTS_VALUE`, represented without requiring libavutil at core-build time.
pub const AV_NOPTS_VALUE: i64 = i64::MIN;
/// E-AC-3 syncframes are bounded to 4096 bytes by the coded frame-size field.
pub const MAX_SYNCFRAME_BYTES: usize = 4096;
/// OpenJOC admits six one-block temporal sets, each with I0 plus D0..D7.
pub const MAX_ACCESS_UNIT_FRAMES: usize = GENERAL_MAX_ACCESS_UNIT_FRAMES;
/// Maximum compressed size of one admitted General-profile access unit.
pub const MAX_ACCESS_UNIT_BYTES: usize = GENERAL_MAX_ACCESS_UNIT_BYTES;
/// Maximum compressed data retained across calls. This is 16 maximum AUs.
pub const MAX_COMPRESSED_STAGING_BYTES: usize = MAX_ACCESS_UNIT_BYTES * 16;

/// A checked rational number. FFmpeg packet timestamps use the stream time base.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rational {
    pub numerator: i32,
    pub denominator: i32,
}

impl Rational {
    pub const SAMPLE_TIME_BASE: Self = Self {
        numerator: 1,
        denominator: 48_000,
    };

    pub const fn new(numerator: i32, denominator: i32) -> Self {
        Self {
            numerator,
            denominator,
        }
    }

    fn validate(self) -> Result<(), BridgeError> {
        if self.numerator <= 0 || self.denominator <= 0 {
            return Err(BridgeError::new(
                BridgeErrorKind::InvalidTimestamp,
                format!(
                    "invalid rational time base {}/{}",
                    self.numerator, self.denominator
                ),
            ));
        }
        Ok(())
    }
}

/// Equivalent to FFmpeg's nearest, ties-away-from-zero `av_rescale_q` policy,
/// but reports overflow and invalid rationals instead of saturating.
pub fn rescale_q_checked(
    value: i64,
    source: Rational,
    destination: Rational,
) -> Result<i64, BridgeError> {
    if value == AV_NOPTS_VALUE {
        return Err(BridgeError::new(
            BridgeErrorKind::InvalidTimestamp,
            "AV_NOPTS_VALUE must be handled as an absent timestamp",
        ));
    }
    source.validate()?;
    destination.validate()?;
    let numerator = i128::from(value)
        .checked_mul(i128::from(source.numerator))
        .and_then(|scaled| scaled.checked_mul(i128::from(destination.denominator)))
        .ok_or_else(|| {
            BridgeError::new(
                BridgeErrorKind::InvalidTimestamp,
                "timestamp numerator overflow",
            )
        })?;
    let denominator = i128::from(source.denominator)
        .checked_mul(i128::from(destination.numerator))
        .ok_or_else(|| {
            BridgeError::new(
                BridgeErrorKind::InvalidTimestamp,
                "timestamp denominator overflow",
            )
        })?;
    let negative = numerator.is_negative();
    let magnitude = numerator.abs();
    let mut rounded = magnitude / denominator;
    let remainder = magnitude % denominator;
    if remainder.saturating_mul(2) >= denominator {
        rounded = rounded.checked_add(1).ok_or_else(|| {
            BridgeError::new(
                BridgeErrorKind::InvalidTimestamp,
                "timestamp rounding overflow",
            )
        })?;
    }
    let signed = if negative { -rounded } else { rounded };
    i64::try_from(signed).map_err(|_| {
        BridgeError::new(
            BridgeErrorKind::InvalidTimestamp,
            "rescaled timestamp is outside i64",
        )
    })
}

/// Which compressed timestamp may anchor the presentation timeline.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum TimestampPolicy {
    /// Use presentation timestamps only. Missing PTS stays missing.
    #[default]
    PtsOnly,
    /// Explicitly permit DTS only when PTS is absent.
    PtsThenDts,
}

/// The timestamp selected for a packet/AU trace.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TimestampSource {
    Pts,
    DtsFallback,
    Synthesized,
    Absent,
}

/// Borrowed input corresponding to the relevant public AVPacket fields.
/// Bytes are copied only if they must survive this call.
#[derive(Clone, Copy, Debug)]
pub struct PacketRef<'a> {
    pub data: &'a [u8],
    pub pts: Option<i64>,
    pub dts: Option<i64>,
    pub duration: Option<i64>,
    pub time_base: Rational,
    pub stream_index: i32,
    pub discontinuity: bool,
    pub preroll: bool,
}

/// Positive admission state. Ordinary E-AC-3 is not an OpenJOC fallback.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum JocClassification {
    #[default]
    Unknown,
    ConfirmedJoc,
    ConfirmedNonJoc,
    InvalidOrUnsupported,
}

impl JocClassification {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "UNKNOWN",
            Self::ConfirmedJoc => "CONFIRMED_JOC",
            Self::ConfirmedNonJoc => "CONFIRMED_NON_JOC",
            Self::InvalidOrUnsupported => "INVALID_OR_UNSUPPORTED",
        }
    }
}

/// Bounded, decode-free classifier for a compressed E-AC-3 stream.
///
/// This shares the packet-to-access-unit parser and positive JOC admission
/// rules with [`FfmpegDecoder`], but never creates an `OpenJocSession`. It is
/// intended for framework adapters that must choose a decoder before sending
/// the first packet to a renderer.
#[derive(Debug, Default)]
pub struct JocClassifier {
    staging: Vec<u8>,
    classification: JocClassification,
    inspected_bytes: usize,
}

impl JocClassifier {
    /// Creates an empty stream classifier.
    pub const fn new() -> Self {
        Self {
            staging: Vec::new(),
            classification: JocClassification::Unknown,
            inspected_bytes: 0,
        }
    }

    /// Returns the current positive-admission state.
    pub const fn classification(&self) -> JocClassification {
        self.classification
    }

    /// Returns compressed bytes retained while waiting for a complete AU.
    pub fn staged_bytes(&self) -> usize {
        self.staging.len()
    }

    /// Returns compressed bytes examined by the classifier.
    pub const fn inspected_bytes(&self) -> usize {
        self.inspected_bytes
    }

    /// Discards the current bounded probe state.
    pub fn reset(&mut self) {
        self.staging.clear();
        self.classification = JocClassification::Unknown;
        self.inspected_bytes = 0;
    }

    /// Supplies a borrowed compressed chunk without decoding or rendering it.
    pub fn send_chunk(&mut self, data: &[u8]) -> Result<JocClassification, BridgeError> {
        if data.is_empty() {
            return Err(BridgeError::new(
                BridgeErrorKind::InvalidData,
                "empty classifier chunk",
            ));
        }
        if self.classification != JocClassification::Unknown {
            return Ok(self.classification);
        }

        let new_len = self.staging.len().checked_add(data.len()).ok_or_else(|| {
            BridgeError::new(BridgeErrorKind::InvalidData, "classifier staging overflow")
        })?;
        if new_len > MAX_COMPRESSED_STAGING_BYTES {
            self.classification = JocClassification::InvalidOrUnsupported;
            return Err(BridgeError::new(
                BridgeErrorKind::OutputPending,
                format!("classifier staging would exceed {MAX_COMPRESSED_STAGING_BYTES} bytes"),
            ));
        }
        self.staging.extend_from_slice(data);

        let size = match parse_access_unit(&self.staging, false)? {
            AccessUnitParse::NeedMore => return Ok(JocClassification::Unknown),
            AccessUnitParse::Complete(size) => size,
        };
        let inspected = inspect_complete_access_unit(&self.staging[..size])?;
        self.inspected_bytes = self.inspected_bytes.saturating_add(size);
        self.staging.drain(..size);
        self.classification = inspected.classification;
        Ok(self.classification)
    }

    /// Closes the bounded probe and classifies a final complete AU when the
    /// stream does not contain a following independent syncframe.
    pub fn finish(&mut self) -> Result<JocClassification, BridgeError> {
        if self.classification != JocClassification::Unknown {
            return Ok(self.classification);
        }
        let size = match parse_access_unit(&self.staging, true)? {
            AccessUnitParse::NeedMore => return Ok(JocClassification::Unknown),
            AccessUnitParse::Complete(size) => size,
        };
        let inspected = inspect_complete_access_unit(&self.staging[..size])?;
        self.inspected_bytes = self.inspected_bytes.saturating_add(size);
        self.staging.drain(..size);
        self.classification = inspected.classification;
        Ok(self.classification)
    }
}

/// Non-error send/drain status with bounded backpressure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BridgeStatus {
    Ok,
    NeedMoreInput,
    FrameAvailable,
    WouldBlock,
    EndOfStream,
    NotJoc,
}

/// Result of one receive call.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, PartialEq)]
pub enum ReceiveOutcome {
    Frame(FfmpegFrame),
    NeedMoreInput,
    EndOfStream,
    NotJoc,
}

/// Stable error category suitable for a future native libavcodec mapping.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BridgeErrorKind {
    InvalidConfig,
    InvalidData,
    InvalidTimestamp,
    Unsupported,
    OutputPending,
    EndOfStream,
    Ffmpeg,
    InternalPanic,
    ResetRequired,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BridgeError {
    pub kind: BridgeErrorKind,
    pub message: String,
}

impl BridgeError {
    pub fn new(kind: BridgeErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
}

impl fmt::Display for BridgeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}", self.message)
    }
}

impl std::error::Error for BridgeError {}

/// One deterministic packet-to-AU audit record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AccessUnitTrace {
    pub index: u64,
    pub byte_length: usize,
    pub sha256: String,
    pub pts_samples: Option<i64>,
    pub timestamp_source: TimestampSource,
    pub sample_count: u16,
    pub sample_rate: u32,
    pub independent_frame_count: usize,
    pub dependent_frame_count: usize,
}

/// Cumulative instance-local stage timings for integration benchmarking.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct BridgeTimings {
    pub packet_staging_nanos: u128,
    pub au_assembly_and_admission_nanos: u128,
    pub openjoc_session_nanos: u128,
    pub channel_reorder_nanos: u128,
    pub avframe_allocation_nanos: u128,
}

impl BridgeTimings {
    fn add_packet_staging(&mut self, elapsed: Duration) {
        self.packet_staging_nanos = self.packet_staging_nanos.saturating_add(elapsed.as_nanos());
    }

    fn add_assembly(&mut self, elapsed: Duration) {
        self.au_assembly_and_admission_nanos = self
            .au_assembly_and_admission_nanos
            .saturating_add(elapsed.as_nanos());
    }

    fn add_session(&mut self, elapsed: Duration) {
        self.openjoc_session_nanos = self
            .openjoc_session_nanos
            .saturating_add(elapsed.as_nanos());
    }

    fn add_reorder(&mut self, elapsed: Duration) {
        self.channel_reorder_nanos = self
            .channel_reorder_nanos
            .saturating_add(elapsed.as_nanos());
    }
}

/// FFmpeg channel semantics and the exact transport permutation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FfmpegChannelLayout {
    pub name: String,
    pub standard_layout: Option<String>,
    pub custom: bool,
    pub openjoc_order: Vec<String>,
    pub ffmpeg_order: Vec<String>,
    /// For each FFmpeg output channel, the matching OpenJOC input index.
    pub permutation: Vec<usize>,
}

impl FfmpegChannelLayout {
    pub fn inverse_permutation(&self) -> Result<Vec<usize>, BridgeError> {
        let mut inverse = vec![usize::MAX; self.permutation.len()];
        for (output, &input) in self.permutation.iter().enumerate() {
            let slot = inverse.get_mut(input).ok_or_else(|| {
                BridgeError::new(
                    BridgeErrorKind::InvalidConfig,
                    "channel permutation index is outside the layout",
                )
            })?;
            if *slot != usize::MAX {
                return Err(BridgeError::new(
                    BridgeErrorKind::InvalidConfig,
                    "channel permutation contains a duplicate input",
                ));
            }
            *slot = output;
        }
        if inverse.contains(&usize::MAX) {
            return Err(BridgeError::new(
                BridgeErrorKind::InvalidConfig,
                "channel permutation omits an input",
            ));
        }
        Ok(inverse)
    }
}

/// Owned packed/interleaved float output with AVFrame-compatible semantics.
#[derive(Clone, Debug, PartialEq)]
pub struct FfmpegFrame {
    pub format: &'static str,
    pub sample_rate: u32,
    pub nb_samples: usize,
    /// In [`Rational::SAMPLE_TIME_BASE`], without latency pre-shifting.
    pub pts: Option<i64>,
    /// In [`Rational::SAMPLE_TIME_BASE`].
    pub duration: i64,
    pub channel_layout: FfmpegChannelLayout,
    pub interleaved_f32: Vec<f32>,
}

#[derive(Clone, Copy, Debug)]
struct Boundary {
    byte_offset: usize,
    timestamp: Option<i64>,
    source: TimestampSource,
    preroll: bool,
}

#[derive(Clone, Copy, Debug)]
enum Timeline {
    Unset,
    Timed { next_pts: i64 },
    Untimed,
}

enum PumpResult {
    Idle,
    Frame,
    NotJoc,
    Eof,
}

struct PositionObservation {
    enabled: bool,
    stream_epoch: u64,
}

/// Reusable, instance-owned external decoder-like wrapper.
pub struct FfmpegDecoder {
    config: OpenJocConfig,
    config_descriptor: String,
    config_fingerprint: String,
    latency_samples: usize,
    layout: FfmpegChannelLayout,
    timestamp_policy: TimestampPolicy,
    orientation_pull_samples: Option<usize>,
    orientation_preparer: Option<ListenerOrientationPreparer>,
    static_binaural_preparer: Option<StaticBinauralPreparation>,
    orientation_stream_epoch: u64,
    last_accepted_orientation_sequence: u64,
    pending_orientation_update: Option<PreparedBinauralUpdate>,
    session: Option<OpenJocSession>,
    position_observation: PositionObservation,
    staging: Vec<u8>,
    boundaries: VecDeque<Boundary>,
    output: VecDeque<FfmpegFrame>,
    traces: Option<Vec<AccessUnitTrace>>,
    classification: JocClassification,
    timeline: Timeline,
    next_au_index: u64,
    drain_requested: bool,
    session_drained: bool,
    poisoned: bool,
    timings: BridgeTimings,
    inspection: LiveInspectionObserver,
}

impl fmt::Debug for FfmpegDecoder {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FfmpegDecoder")
            .field("layout", &self.layout.name)
            .field("classification", &self.classification)
            .field("staging_bytes", &self.staging.len())
            .field("output_frames", &self.output.len())
            .field("drain_requested", &self.drain_requested)
            .finish_non_exhaustive()
    }
}

// The same immutable handle and the exact custom SOFA limits accompany every
// admission/reconstruction of this particular wrapper.
struct StaticBinauralPreparation {
    preparer: openjoc_api::StaticBinauralPreparer,
    load_limits: openjoc_api::SofaLoadLimits,
}

impl StaticBinauralPreparation {
    fn new_session(&self, config: OpenJocConfig) -> Result<OpenJocSession, OpenJocError> {
        OpenJocSession::new_with_static_binaural_preparer(
            config,
            self.preparer.clone(),
            self.load_limits,
        )
    }
}

impl FfmpegDecoder {
    pub fn new(config: OpenJocConfig) -> Result<Self, BridgeError> {
        Self::with_options(config, TimestampPolicy::PtsOnly, None, None)
    }

    pub fn with_timestamp_policy(
        config: OpenJocConfig,
        timestamp_policy: TimestampPolicy,
    ) -> Result<Self, BridgeError> {
        Self::with_options(config, timestamp_policy, None, None)
    }

    /// Creates a stream bridge with opt-in bounded pull-side binauralization.
    pub fn new_with_listener_orientation_pull(
        config: OpenJocConfig,
        max_pull_samples: usize,
    ) -> Result<Self, BridgeError> {
        Self::with_options(
            config,
            TimestampPolicy::PtsOnly,
            Some(max_pull_samples),
            None,
        )
    }

    /// Timestamp-policy variant of [`Self::new_with_listener_orientation_pull`].
    pub fn with_timestamp_policy_and_listener_orientation_pull(
        config: OpenJocConfig,
        timestamp_policy: TimestampPolicy,
        max_pull_samples: usize,
    ) -> Result<Self, BridgeError> {
        Self::with_options(config, timestamp_policy, Some(max_pull_samples), None)
    }

    /// Opt-in static bridge using an immutable caller-prepared HRIR layout and
    /// the same custom SOFA limits that authorized its original load.
    /// Each session establishes new DSP state and its own selected timestamp
    /// policy. No prepared resource is retained globally or by default.
    pub fn with_static_binaural_preparer(
        config: OpenJocConfig,
        timestamp_policy: TimestampPolicy,
        preparer: openjoc_api::StaticBinauralPreparer,
        load_limits: openjoc_api::SofaLoadLimits,
    ) -> Result<Self, BridgeError> {
        if config.render_mode != RenderMode::Binaural {
            return Err(BridgeError::new(
                BridgeErrorKind::InvalidConfig,
                "static preparation requires binaural rendering",
            ));
        }
        Self::with_options(
            config,
            timestamp_policy,
            None,
            Some(StaticBinauralPreparation {
                preparer,
                load_limits,
            }),
        )
    }

    fn with_options(
        config: OpenJocConfig,
        timestamp_policy: TimestampPolicy,
        orientation_pull_samples: Option<usize>,
        static_binaural_preparer: Option<StaticBinauralPreparation>,
    ) -> Result<Self, BridgeError> {
        config
            .validate()
            .map_err(|error| BridgeError::new(BridgeErrorKind::InvalidConfig, error.to_string()))?;
        let (session, orientation_preparer, config_descriptor, config_fingerprint, latency_samples) =
            if let Some(max_pull_samples) = orientation_pull_samples {
                let binaural = config.binaural.as_ref().ok_or_else(|| {
                    BridgeError::new(
                        BridgeErrorKind::InvalidConfig,
                        "listener-orientation pull requires a binaural configuration",
                    )
                })?;
                let preparer = ListenerOrientationPreparer::new(binaural).map_err(|error| {
                    BridgeError::new(BridgeErrorKind::InvalidConfig, error.to_string())
                })?;
                let preflight = OpenJocSession::new_with_listener_orientation_pull_using_preparer(
                    config.clone(),
                    max_pull_samples,
                    0,
                    preparer.clone(),
                )
                .map_err(|error| {
                    BridgeError::new(BridgeErrorKind::InvalidConfig, error.to_string())
                })?;
                let descriptor = preflight.effective_config_descriptor();
                let fingerprint = preflight.effective_config_fingerprint();
                let latency = preflight.latency_samples();
                drop(preflight);
                (None, Some(preparer), descriptor, fingerprint, latency)
            } else {
                let latency = if config.render_mode == RenderMode::Binaural {
                    if let Some(preparer) = static_binaural_preparer.as_ref() {
                        preparer.new_session(config.clone())
                    } else {
                        OpenJocSession::new(config.clone())
                    }
                    .map_err(|error| {
                        BridgeError::new(BridgeErrorKind::InvalidConfig, error.to_string())
                    })?
                    .latency_samples()
                } else {
                    QMF_LATENCY_SAMPLES + FINAL_LINKED_GAIN_LATENCY_SAMPLES
                };
                (
                    None,
                    None,
                    config.effective_config_descriptor(),
                    config.effective_config_fingerprint(),
                    latency,
                )
            };
        let layout = channel_layout_for_config(&config)?;
        Ok(Self {
            config,
            config_descriptor,
            config_fingerprint,
            latency_samples,
            layout,
            timestamp_policy,
            orientation_pull_samples,
            orientation_preparer,
            static_binaural_preparer,
            orientation_stream_epoch: 0,
            last_accepted_orientation_sequence: 0,
            pending_orientation_update: None,
            session,
            position_observation: PositionObservation {
                enabled: false,
                stream_epoch: 1,
            },
            staging: Vec::new(),
            boundaries: VecDeque::new(),
            output: VecDeque::new(),
            traces: Some(Vec::new()),
            classification: JocClassification::Unknown,
            timeline: Timeline::Unset,
            next_au_index: 0,
            drain_requested: false,
            session_drained: false,
            poisoned: false,
            timings: BridgeTimings::default(),
            inspection: LiveInspectionObserver::new(),
        })
    }

    #[must_use]
    pub fn listener_orientation_preparer(&self) -> Option<ListenerOrientationPreparer> {
        self.orientation_preparer.clone()
    }

    #[must_use]
    pub const fn listener_orientation_stream_epoch(&self) -> Option<u64> {
        if self.orientation_pull_samples.is_some() {
            Some(self.orientation_stream_epoch)
        } else {
            None
        }
    }

    pub fn apply_prepared_listener_orientation(
        &mut self,
        update: PreparedBinauralUpdate,
    ) -> Result<BinauralUpdateAcceptance, BinauralUpdateApplyFailure> {
        if self.poisoned {
            return Err(BinauralUpdateApplyFailure {
                error: RenderError::BinauralRequiresReset,
                update,
            });
        }
        if self.drain_requested || self.session_drained {
            return Err(BinauralUpdateApplyFailure {
                error: RenderError::BinauralInputAfterTailStart,
                update,
            });
        }
        let Some(preparer) = self.orientation_preparer.as_ref() else {
            return match self.session.as_mut() {
                Some(session) => session.apply_prepared_listener_orientation(update),
                None => Err(BinauralUpdateApplyFailure {
                    error: RenderError::BinauralOrientationNotEnabled,
                    update,
                }),
            };
        };
        if let Some(session) = self.session.as_mut() {
            return match session.apply_prepared_listener_orientation(update) {
                Ok(accepted) => {
                    self.last_accepted_orientation_sequence = accepted.accepted_sequence;
                    Ok(accepted)
                }
                Err(failure) => Err(failure),
            };
        }
        if let Err(error) = preparer.validate_prepared_update(
            &update,
            self.orientation_stream_epoch,
            self.last_accepted_orientation_sequence,
        ) {
            return Err(BinauralUpdateApplyFailure { error, update });
        }
        let accepted_sequence = update.sequence();
        let superseded_sequence = self
            .pending_orientation_update
            .as_ref()
            .map(PreparedBinauralUpdate::sequence);
        let retired_kernels = self
            .pending_orientation_update
            .take()
            .map_or_else(Vec::new, PreparedBinauralUpdate::into_kernels);
        self.pending_orientation_update = Some(update);
        self.last_accepted_orientation_sequence = accepted_sequence;
        Ok(BinauralUpdateAcceptance {
            accepted_sequence,
            superseded_sequence,
            retired_kernels,
        })
    }

    #[must_use]
    pub fn last_applied_listener_orientation(&self) -> Option<AppliedBinauralUpdate> {
        self.session
            .as_ref()
            .and_then(OpenJocSession::last_applied_listener_orientation)
    }

    #[must_use]
    pub fn pending_listener_orientation_sequence(&self) -> Option<u64> {
        self.session
            .as_ref()
            .and_then(OpenJocSession::pending_listener_orientation_sequence)
            .or_else(|| {
                self.pending_orientation_update
                    .as_ref()
                    .map(PreparedBinauralUpdate::sequence)
            })
    }

    #[must_use]
    pub fn pending_binaural_input_samples(&self) -> Option<usize> {
        self.orientation_pull_samples.map(|_| {
            self.session
                .as_ref()
                .and_then(OpenJocSession::pending_binaural_input_samples)
                .unwrap_or(0)
        })
    }

    #[must_use]
    pub const fn classification(&self) -> JocClassification {
        self.classification
    }

    #[must_use]
    pub fn channel_layout(&self) -> &FfmpegChannelLayout {
        &self.layout
    }

    #[must_use]
    pub fn effective_config_descriptor(&self) -> &str {
        &self.config_descriptor
    }

    #[must_use]
    pub fn effective_config_fingerprint(&self) -> &str {
        &self.config_fingerprint
    }

    /// Returns the active session delay, falling back to preflight before admission.
    #[must_use]
    pub fn latency_samples(&self) -> usize {
        self.session
            .as_ref()
            .map_or(self.latency_samples, OpenJocSession::latency_samples)
    }

    #[must_use]
    pub fn latency_time(&self) -> (i64, Rational) {
        (
            i64::try_from(self.latency_samples()).unwrap_or(i64::MAX),
            Rational::SAMPLE_TIME_BASE,
        )
    }

    #[must_use]
    pub fn staged_bytes(&self) -> usize {
        self.staging.len()
    }

    #[must_use]
    pub fn queued_frames(&self) -> usize {
        self.output.len()
    }

    #[must_use]
    pub const fn timings(&self) -> BridgeTimings {
        self.timings
    }

    /// Enables or disables per-access-unit diagnostic history. Enabled by default
    /// for compatibility; callers retaining it should regularly call `take_traces`.
    /// Disabling releases existing history and skips future trace/hash allocation.
    /// Live inspection and PCM output are unaffected. This setting survives reset.
    pub fn set_trace_collection_enabled(&mut self, enabled: bool) {
        if enabled {
            self.traces.get_or_insert_with(Vec::new);
        } else {
            self.traces = None;
        }
    }

    /// Removes all retained traces, in access-unit order.
    pub fn take_traces(&mut self) -> Vec<AccessUnitTrace> {
        self.traces.as_mut().map(std::mem::take).unwrap_or_default()
    }

    /// Opt-in position capture; survives lazy session creation and stream resets.
    pub fn enable_object_positions(&mut self) -> Result<(), BridgeError> {
        self.guard(|decoder| {
            decoder.position_observation.enabled = true;
            if let Some(session) = decoder.session.as_mut() {
                session.enable_object_positions();
            }
            Ok(())
        })
    }

    /// Position observations are from the decoded source, not the playout clock.
    /// The bridge owns an epoch independent of its lazy underlying session.
    pub fn object_position_status(&self) -> Result<OpenJocObjectPositionStatus, BridgeError> {
        if self.poisoned {
            return Err(BridgeError::new(
                BridgeErrorKind::ResetRequired,
                "position observer requires reset",
            ));
        }
        let mut status = self
            .session
            .as_ref()
            .map(OpenJocSession::object_position_status)
            .unwrap_or_default();
        status.stream_epoch = self.position_observation.stream_epoch;
        status.enabled = self.position_observation.enabled;
        Ok(status)
    }

    pub fn object_position_events(&self) -> impl Iterator<Item = OpenJocObjectPositionEvent> + '_ {
        self.session
            .iter()
            .flat_map(OpenJocSession::object_position_events)
    }

    pub fn clear_object_position_events(&mut self) {
        if let Some(session) = self.session.as_mut() {
            session.clear_object_position_events();
        }
    }

    #[must_use]
    pub fn live_inspection_snapshot(&self) -> LiveInspectionSnapshot {
        self.inspection.snapshot()
    }

    pub fn send_packet(&mut self, packet: PacketRef<'_>) -> Result<BridgeStatus, BridgeError> {
        self.guard(|decoder| decoder.send_packet_inner(packet))
    }

    /// Validates one complete CMAF sample before handing its unchanged bytes
    /// to the common in-band classifier and decoder path.
    pub fn send_cmaf_sample(
        &mut self,
        track: &CmafJocTrack,
        packet: PacketRef<'_>,
    ) -> Result<BridgeStatus, BridgeError> {
        let sample = track.validate_sample(packet.data).map_err(|error| {
            BridgeError::new(
                BridgeErrorKind::InvalidData,
                format!("CMAF sample validation failed: {error}"),
            )
        })?;
        if let Some(duration) = packet.duration {
            if duration != i64::from(sample.audio_duration) {
                return Err(BridgeError::new(
                    BridgeErrorKind::InvalidTimestamp,
                    format!(
                        "CMAF sample duration must be {}, got {duration}",
                        sample.audio_duration,
                    ),
                ));
            }
        }
        let expected_time_base = Rational::new(
            1,
            i32::try_from(track.metadata().timescale).map_err(|_| {
                BridgeError::new(
                    BridgeErrorKind::InvalidTimestamp,
                    "CMAF track timescale is outside i32",
                )
            })?,
        );
        if packet.time_base != expected_time_base {
            return Err(BridgeError::new(
                BridgeErrorKind::InvalidTimestamp,
                "CMAF packet time base does not match the track timescale",
            ));
        }
        self.send_packet(packet)
    }

    pub fn receive_frame(&mut self) -> Result<ReceiveOutcome, BridgeError> {
        self.guard(Self::receive_frame_inner)
    }

    pub fn drain(&mut self) -> Result<BridgeStatus, BridgeError> {
        self.guard(Self::drain_inner)
    }

    /// Discards compressed staging, PCM, DSP history, and timing state.
    pub fn flush(&mut self) {
        self.reset_inner();
    }

    /// Alias with explicit seek/discontinuity intent.
    pub fn reset(&mut self) {
        self.reset_inner();
    }

    /// Fallible reset used by the C ABI when an epoch can no longer advance.
    pub fn try_reset(&mut self) -> Result<(), BridgeError> {
        self.reset_inner();
        if self.poisoned {
            Err(BridgeError::new(
                BridgeErrorKind::ResetRequired,
                "orientation stream reset failed; recreate the wrapper",
            ))
        } else {
            Ok(())
        }
    }

    /// Marks the bridge unusable after a panic was contained by an outer ABI
    /// boundary rather than by this wrapper's own guarded entry point.
    pub fn poison_after_outer_panic(&mut self) {
        self.poisoned = true;
    }

    fn guard<T>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<T, BridgeError>,
    ) -> Result<T, BridgeError> {
        if self.poisoned {
            return Err(BridgeError::new(
                BridgeErrorKind::InternalPanic,
                "OpenJOC FFmpeg wrapper is poisoned after an internal panic",
            ));
        }
        if let Ok(result) = catch_unwind(AssertUnwindSafe(|| operation(self))) {
            result
        } else {
            self.poisoned = true;
            Err(BridgeError::new(
                BridgeErrorKind::InternalPanic,
                "OpenJOC FFmpeg wrapper contained an internal panic",
            ))
        }
    }

    fn send_packet_inner(&mut self, packet: PacketRef<'_>) -> Result<BridgeStatus, BridgeError> {
        if self.drain_requested || self.session_drained {
            return Err(BridgeError::new(
                BridgeErrorKind::EndOfStream,
                "cannot send input after drain; reset the wrapper first",
            ));
        }
        if self.classification == JocClassification::ConfirmedNonJoc && !packet.discontinuity {
            return Ok(BridgeStatus::NotJoc);
        }
        if !self.output.is_empty() {
            return Ok(BridgeStatus::WouldBlock);
        }
        if self.pull_session_has_pending_input() {
            return Ok(BridgeStatus::WouldBlock);
        }
        if packet.discontinuity {
            self.reset_inner();
            if self.poisoned {
                return Err(BridgeError::new(
                    BridgeErrorKind::InternalPanic,
                    "orientation reset failed; wrapper requires re-creation",
                ));
            }
        }
        if packet.data.is_empty() {
            return Err(BridgeError::new(
                BridgeErrorKind::InvalidData,
                "empty AVPacket payload",
            ));
        }
        packet.time_base.validate()?;
        let new_len = self
            .staging
            .len()
            .checked_add(packet.data.len())
            .ok_or_else(|| {
                BridgeError::new(BridgeErrorKind::InvalidData, "compressed staging overflow")
            })?;
        if new_len > MAX_COMPRESSED_STAGING_BYTES {
            return Err(BridgeError::new(
                BridgeErrorKind::OutputPending,
                format!("compressed staging would exceed {MAX_COMPRESSED_STAGING_BYTES} bytes"),
            ));
        }
        let (raw_timestamp, source) = match (packet.pts, packet.dts, self.timestamp_policy) {
            (Some(pts), _, _) => (Some(pts), TimestampSource::Pts),
            (None, Some(dts), TimestampPolicy::PtsThenDts) => {
                (Some(dts), TimestampSource::DtsFallback)
            }
            _ => (None, TimestampSource::Absent),
        };
        let staging_started = Instant::now();
        let timestamp = raw_timestamp
            .map(|value| rescale_q_checked(value, packet.time_base, Rational::SAMPLE_TIME_BASE))
            .transpose()?;
        self.inspection.begin_stream(
            self.next_au_index == 0
                && self.staging.is_empty()
                && timestamp == Some(0)
                && !packet.preroll,
        );
        self.boundaries.push_back(Boundary {
            byte_offset: self.staging.len(),
            timestamp,
            source,
            preroll: packet.preroll,
        });
        self.staging.extend_from_slice(packet.data);
        self.timings.add_packet_staging(staging_started.elapsed());
        match self.pump()? {
            PumpResult::Frame => Ok(BridgeStatus::FrameAvailable),
            PumpResult::NotJoc => Ok(BridgeStatus::NotJoc),
            PumpResult::Eof => Ok(BridgeStatus::EndOfStream),
            PumpResult::Idle => Ok(BridgeStatus::NeedMoreInput),
        }
    }

    fn receive_frame_inner(&mut self) -> Result<ReceiveOutcome, BridgeError> {
        if let Some(frame) = self.output.pop_front() {
            return Ok(ReceiveOutcome::Frame(frame));
        }
        match self.pump()? {
            PumpResult::Frame => {
                // The pump can consume a staged AU and return `Frame` as a
                // signal that its pull-side PCM is ready, before it has
                // materialized a frame in `self.output`. Pull once here so a
                // receive call never reports `NeedMoreInput` while bounded
                // binaural input is queued. Keep this receive-side: send_packet
                // must not render audio as a side effect.
                if self.output.is_empty() && self.pull_session_has_pending_input() {
                    self.pull_one_binaural_frame()?;
                }
                self.output
                    .pop_front()
                    .map_or(Ok(ReceiveOutcome::NeedMoreInput), |frame| {
                        Ok(ReceiveOutcome::Frame(frame))
                    })
            }
            PumpResult::NotJoc => Ok(ReceiveOutcome::NotJoc),
            PumpResult::Eof => {
                self.inspection.mark_end_of_stream();
                Ok(ReceiveOutcome::EndOfStream)
            }
            PumpResult::Idle => Ok(ReceiveOutcome::NeedMoreInput),
        }
    }

    fn drain_inner(&mut self) -> Result<BridgeStatus, BridgeError> {
        self.drain_requested = true;
        if !self.output.is_empty() {
            return Ok(BridgeStatus::WouldBlock);
        }
        let result = match self.pump()? {
            PumpResult::Frame => BridgeStatus::FrameAvailable,
            PumpResult::NotJoc => BridgeStatus::NotJoc,
            PumpResult::Eof => BridgeStatus::EndOfStream,
            PumpResult::Idle => BridgeStatus::NeedMoreInput,
        };
        if result == BridgeStatus::EndOfStream {
            self.inspection.mark_end_of_stream();
        }
        Ok(result)
    }

    fn pump(&mut self) -> Result<PumpResult, BridgeError> {
        if !self.output.is_empty() {
            return Ok(PumpResult::Frame);
        }
        if self.classification == JocClassification::ConfirmedNonJoc {
            return Ok(PumpResult::NotJoc);
        }
        loop {
            if self.pull_session_has_pending_input() {
                return if self.pull_one_binaural_frame()? {
                    Ok(PumpResult::Frame)
                } else {
                    Ok(PumpResult::Idle)
                };
            }
            if !self.staging.is_empty() {
                let assembly_started = Instant::now();
                let size = match parse_access_unit(&self.staging, self.drain_requested) {
                    Err(error) => {
                        self.inspection.record_malformed(&error.to_string());
                        return Err(error);
                    }
                    Ok(AccessUnitParse::NeedMore) => {
                        self.timings.add_assembly(assembly_started.elapsed());
                        return Ok(PumpResult::Idle);
                    }
                    Ok(AccessUnitParse::Complete(size)) => size,
                };
                let bytes = self.staging[..size].to_vec();
                let inspection = match inspect_complete_access_unit(&bytes) {
                    Ok(value) => value,
                    Err(error) => {
                        self.inspection.record_malformed(&error.to_string());
                        return Err(error);
                    }
                };
                match inspection.classification {
                    JocClassification::ConfirmedJoc => {
                        if self.classification == JocClassification::Unknown {
                            self.classification = JocClassification::ConfirmedJoc;
                        }
                    }
                    JocClassification::ConfirmedNonJoc => {
                        if self.classification == JocClassification::ConfirmedJoc {
                            self.classification = JocClassification::InvalidOrUnsupported;
                            return Err(BridgeError::new(
                                BridgeErrorKind::InvalidData,
                                "JOC metadata disappeared after stream admission",
                            ));
                        }
                        let (pts_samples, _) =
                            self.resolve_timestamp(size, inspection.unit.samples, &bytes)?;
                        self.inspection.observe_access_unit_with_optional_timestamp(
                            &bytes,
                            &inspection.frames,
                            inspection.unit.sample_rate,
                            pts_samples
                                .map(|value| value as f64 / f64::from(inspection.unit.sample_rate)),
                            self.next_au_index,
                        );
                        self.classification = JocClassification::ConfirmedNonJoc;
                        self.staging.clear();
                        self.boundaries.clear();
                        return Ok(PumpResult::NotJoc);
                    }
                    JocClassification::InvalidOrUnsupported | JocClassification::Unknown => {
                        self.inspection.record_malformed(
                            "E-AC-3 access unit is malformed or uses an unsupported JOC profile",
                        );
                        self.classification = JocClassification::InvalidOrUnsupported;
                        return Err(BridgeError::new(
                            BridgeErrorKind::InvalidData,
                            "E-AC-3 access unit is malformed or uses an unsupported JOC profile",
                        ));
                    }
                }
                let (pts_samples, timestamp_source) =
                    self.resolve_timestamp(size, inspection.unit.samples, &bytes)?;
                let preroll = self
                    .boundaries
                    .front()
                    .is_some_and(|boundary| boundary.byte_offset == 0 && boundary.preroll);
                self.timings.add_assembly(assembly_started.elapsed());
                let session_started = Instant::now();
                if self.session.is_none() {
                    let mut session = if let Some(max_pull_samples) = self.orientation_pull_samples
                    {
                        OpenJocSession::new_with_listener_orientation_pull_using_preparer(
                            self.config.clone(),
                            max_pull_samples,
                            self.orientation_stream_epoch,
                            self.orientation_preparer.clone().ok_or_else(|| {
                                BridgeError::new(
                                    BridgeErrorKind::InvalidConfig,
                                    "listener-orientation preparer is unavailable",
                                )
                            })?,
                        )
                        .map_err(|error| {
                            BridgeError::new(BridgeErrorKind::InvalidConfig, error.to_string())
                        })?
                    } else if let Some(preparer) = self.static_binaural_preparer.as_ref() {
                        preparer.new_session(self.config.clone()).map_err(|error| {
                            BridgeError::new(BridgeErrorKind::InvalidConfig, error.to_string())
                        })?
                    } else {
                        OpenJocSession::new(self.config.clone()).map_err(|error| {
                            BridgeError::new(BridgeErrorKind::InvalidConfig, error.to_string())
                        })?
                    };
                    if let Some(update) = self.pending_orientation_update.take() {
                        match session.apply_prepared_listener_orientation(update) {
                            Ok(accepted) => debug_assert_eq!(
                                accepted.retired_kernels,
                                [] as [openjoc_api::PreparedBinauralKernel; 0]
                            ),
                            Err(failure) => {
                                self.pending_orientation_update = Some(failure.update);
                                return Err(map_openjoc_error(&OpenJocError::Render(
                                    failure.error.to_string(),
                                )));
                            }
                        }
                    }
                    if self.position_observation.enabled {
                        session.enable_object_positions();
                    }
                    self.session = Some(session);
                }
                let session = self.session.as_mut().expect("session was initialized");
                let push_status = session
                    .push_packet(OpenJocPacket {
                        data: &bytes,
                        pts_samples,
                        discontinuity: false,
                        preroll,
                    })
                    .map_err(|error| map_openjoc_error(&error))?;
                if push_status == openjoc_api::OpenJocStatus::OutputPending {
                    // `OpenJocSession::push_packet` REFUSES a packet - it does not
                    // queue it - while its own output queue is non-empty, and
                    // reports `OutputPending`. The access unit therefore was NOT
                    // consumed, so it must stay in staging and be retried after the
                    // frames produced so far have been handed to the caller.
                    //
                    // Discarding this status while still calling
                    // `consume_staging()` silently dropped the access unit. That
                    // truncated decoded audio to a quarter of the programme
                    // (measured: 49 160 of 196 640 frames for a 4.096 s stream),
                    // deterministically and independently of chunk size.
                    if self.orientation_pull_samples.is_some() {
                        let frame = session
                            .receive_binaural_frame()
                            .map_err(|error| map_openjoc_error(&error))?;
                        self.timings.add_session(session_started.elapsed());
                        let Some(frame) = frame else {
                            return Err(BridgeError::new(
                                BridgeErrorKind::InternalPanic,
                                "pull session reported OutputPending without a retrievable block",
                            ));
                        };
                        let reorder_started = Instant::now();
                        self.output.push_back(reorder_frame(frame, &self.layout)?);
                        self.timings.add_reorder(reorder_started.elapsed());
                        return Ok(PumpResult::Frame);
                    }
                    let mut pending = Vec::new();
                    while let Some(frame) = session.receive_frame() {
                        pending.push(frame);
                    }
                    self.timings.add_session(session_started.elapsed());
                    let reorder_started = Instant::now();
                    for frame in pending {
                        self.output.push_back(reorder_frame(frame, &self.layout)?);
                    }
                    self.timings.add_reorder(reorder_started.elapsed());
                    if !self.output.is_empty() {
                        return Ok(PumpResult::Frame);
                    }
                    // Nothing to hand back yet. The session queue has just been
                    // drained, so the retry below will be accepted; `continue`
                    // cannot spin.
                    continue;
                }
                self.inspection.observe_access_unit_with_optional_timestamp(
                    &bytes,
                    &inspection.frames,
                    inspection.unit.sample_rate,
                    pts_samples.map(|value| value as f64 / f64::from(inspection.unit.sample_rate)),
                    self.next_au_index,
                );
                let mut frames = Vec::new();
                while let Some(frame) = session.receive_frame() {
                    frames.push(frame);
                }
                self.timings.add_session(session_started.elapsed());
                if let Some(traces) = self.traces.as_mut() {
                    traces.push(AccessUnitTrace {
                        index: self.next_au_index,
                        byte_length: bytes.len(),
                        sha256: sha256_hex(&bytes),
                        pts_samples,
                        timestamp_source,
                        sample_count: inspection.unit.samples,
                        sample_rate: inspection.unit.sample_rate,
                        independent_frame_count: inspection.independent_frame_count,
                        dependent_frame_count: inspection.dependent_frame_count,
                    });
                }
                self.next_au_index = self.next_au_index.saturating_add(1);
                self.consume_staging(size);
                let reorder_started = Instant::now();
                for frame in frames {
                    self.output.push_back(reorder_frame(frame, &self.layout)?);
                }
                self.timings.add_reorder(reorder_started.elapsed());
                if self.orientation_pull_samples.is_some() && self.pull_session_has_pending_input()
                {
                    return Ok(PumpResult::Frame);
                }
                if !self.output.is_empty() {
                    return Ok(PumpResult::Frame);
                }
                continue;
            }

            if !self.drain_requested {
                return Ok(PumpResult::Idle);
            }
            if self.session_drained {
                return Ok(PumpResult::Eof);
            }
            if self.session.is_none() {
                self.session_drained = true;
                return Ok(PumpResult::Eof);
            }
            let session_started = Instant::now();
            let drain_status = {
                let session = self.session.as_mut().expect("session was initialized");
                session.drain().map_err(|error| map_openjoc_error(&error))?
            };
            if self.orientation_pull_samples.is_some() {
                self.timings.add_session(session_started.elapsed());
                if self.pull_one_binaural_frame()? {
                    return Ok(PumpResult::Frame);
                }
                if self
                    .session
                    .as_ref()
                    .is_some_and(OpenJocSession::is_drained)
                {
                    self.session_drained = true;
                    return Ok(PumpResult::Eof);
                }
                let _ = drain_status;
                return Ok(PumpResult::Idle);
            }
            let mut frames = Vec::new();
            let session = self.session.as_mut().expect("session was initialized");
            while let Some(frame) = session.receive_frame() {
                frames.push(frame);
            }
            self.timings.add_session(session_started.elapsed());
            self.session_drained = true;
            let reorder_started = Instant::now();
            for frame in frames {
                self.output.push_back(reorder_frame(frame, &self.layout)?);
            }
            self.timings.add_reorder(reorder_started.elapsed());
            return if self.output.is_empty() {
                Ok(PumpResult::Eof)
            } else {
                Ok(PumpResult::Frame)
            };
        }
    }

    fn pull_session_has_pending_input(&self) -> bool {
        self.orientation_pull_samples.is_some()
            && self
                .session
                .as_ref()
                .and_then(OpenJocSession::pending_binaural_input_samples)
                .is_some_and(|sample_count| sample_count > 0)
    }

    fn pull_one_binaural_frame(&mut self) -> Result<bool, BridgeError> {
        let expected_frame = self.pull_session_has_pending_input();
        let session_started = Instant::now();
        let frame = self
            .session
            .as_mut()
            .ok_or_else(|| {
                BridgeError::new(
                    BridgeErrorKind::InternalPanic,
                    "pull session is unavailable after orientation opt-in",
                )
            })?
            .receive_binaural_frame()
            .map_err(|error| map_openjoc_error(&error))?;
        self.timings.add_session(session_started.elapsed());
        let Some(frame) = frame else {
            if expected_frame {
                return Err(BridgeError::new(
                    BridgeErrorKind::InternalPanic,
                    "orientation pull queue reported samples but returned no frame",
                ));
            }
            return Ok(false);
        };
        let reorder_started = Instant::now();
        self.output.push_back(reorder_frame(frame, &self.layout)?);
        self.timings.add_reorder(reorder_started.elapsed());
        Ok(true)
    }

    fn resolve_timestamp(
        &mut self,
        au_size: usize,
        samples: u16,
        bytes: &[u8],
    ) -> Result<(Option<i64>, TimestampSource), BridgeError> {
        let start = self
            .boundaries
            .front()
            .copied()
            .filter(|entry| entry.byte_offset == 0);
        let explicit = start.and_then(|entry| entry.timestamp);
        let (pts, source) = match (self.timeline, explicit) {
            (Timeline::Unset, Some(value)) => (Some(value), start.unwrap().source),
            (Timeline::Unset | Timeline::Untimed, None) => (None, TimestampSource::Absent),
            (Timeline::Timed { next_pts }, Some(value)) if next_pts == value => {
                (Some(value), start.unwrap().source)
            }
            (Timeline::Timed { next_pts }, None) => (Some(next_pts), TimestampSource::Synthesized),
            (Timeline::Timed { next_pts }, Some(value)) => {
                return Err(BridgeError::new(
                    BridgeErrorKind::InvalidTimestamp,
                    format!("packet PTS maps to sample {value}, expected {next_pts}"),
                ));
            }
            (Timeline::Untimed, Some(_)) => {
                return Err(BridgeError::new(
                    BridgeErrorKind::InvalidTimestamp,
                    "a timestamp cannot begin after an untimestamped stream segment",
                ));
            }
        };
        let frames = index_syncframes(bytes)
            .map_err(|error| BridgeError::new(BridgeErrorKind::InvalidData, error.to_string()))?;
        let mut next_set_start = 0_i64;
        let mut current_set_start = 0_i64;
        let mut frame_starts = Vec::with_capacity(frames.len());
        for entry in &frames {
            if entry.header.stream_type != StreamType::Dependent {
                current_set_start = next_set_start;
            }
            frame_starts.push((entry.offset, current_set_start));
            if entry.header.stream_type != StreamType::Dependent {
                next_set_start = next_set_start
                    .checked_add(i64::from(entry.header.samples))
                    .ok_or_else(|| {
                        BridgeError::new(
                            BridgeErrorKind::InvalidTimestamp,
                            "sample timeline overflow",
                        )
                    })?;
            }
        }
        for boundary in self
            .boundaries
            .iter()
            .filter(|entry| entry.byte_offset > 0 && entry.byte_offset < au_size)
        {
            if let Some(value) = boundary.timestamp {
                let local_start = frame_starts
                    .iter()
                    .take_while(|(offset, _)| *offset <= boundary.byte_offset)
                    .last()
                    .map(|(_, sample)| *sample);
                let expected = pts
                    .zip(local_start)
                    .and_then(|(pts, offset)| pts.checked_add(offset));
                if expected != Some(value) {
                    return Err(BridgeError::new(
                        BridgeErrorKind::InvalidTimestamp,
                        "a packet boundary carries a conflicting mid-AU timestamp",
                    ));
                }
            }
        }
        self.timeline = if let Some(pts) = pts {
            Timeline::Timed {
                next_pts: pts.checked_add(i64::from(samples)).ok_or_else(|| {
                    BridgeError::new(
                        BridgeErrorKind::InvalidTimestamp,
                        "sample timeline overflow",
                    )
                })?,
            }
        } else {
            Timeline::Untimed
        };
        Ok((pts, source))
    }

    fn consume_staging(&mut self, bytes: usize) {
        self.staging.drain(..bytes);
        self.boundaries.retain(|entry| entry.byte_offset >= bytes);
        for boundary in &mut self.boundaries {
            boundary.byte_offset -= bytes;
        }
    }

    fn reset_inner(&mut self) {
        self.position_observation.stream_epoch =
            self.position_observation.stream_epoch.saturating_add(1);
        let mut orientation_reset_failed = false;
        if self.orientation_pull_samples.is_some() {
            if let Some(session) = self.session.as_mut() {
                match session.try_reset() {
                    Ok(()) => {
                        self.orientation_stream_epoch = session
                            .listener_orientation_stream_epoch()
                            .unwrap_or(self.orientation_stream_epoch);
                        self.last_accepted_orientation_sequence = 0;
                        self.pending_orientation_update = None;
                    }
                    Err(_) => orientation_reset_failed = true,
                }
            } else {
                match self.orientation_stream_epoch.checked_add(1) {
                    Some(epoch) => {
                        self.orientation_stream_epoch = epoch;
                        self.last_accepted_orientation_sequence = 0;
                        drop(self.pending_orientation_update.take());
                    }
                    None => orientation_reset_failed = true,
                }
            }
        } else {
            if let Some(session) = self.session.as_mut() {
                session.reset();
            }
            self.session = None;
        }
        self.staging.clear();
        self.boundaries.clear();
        self.output.clear();
        if let Some(traces) = self.traces.as_mut() {
            traces.clear();
        }
        self.classification = JocClassification::Unknown;
        self.timeline = Timeline::Unset;
        self.next_au_index = 0;
        self.drain_requested = false;
        self.session_drained = false;
        self.poisoned = orientation_reset_failed;
        self.timings = BridgeTimings::default();
        self.inspection.reset_for_discontinuity();
    }
}

struct InspectedAccessUnit {
    classification: JocClassification,
    unit: AccessUnitIndex,
    frames: Vec<openjoc_eac3::SyncframeIndexEntry>,
    independent_frame_count: usize,
    dependent_frame_count: usize,
}

/// Classifies exactly one complete access unit through OpenJOC's public parser
/// and both admitted validation profiles.
pub fn classify_complete_access_unit(bytes: &[u8]) -> JocClassification {
    inspect_complete_access_unit(bytes).map_or(JocClassification::InvalidOrUnsupported, |value| {
        value.classification
    })
}

fn inspect_complete_access_unit(bytes: &[u8]) -> Result<InspectedAccessUnit, BridgeError> {
    use openjoc_api::admission::{self, AdmissionPolicy, JocClassification as Classification};
    let inspected =
        admission::inspect_complete_access_unit(bytes, AdmissionPolicy::StrictOrObservedVendor)
            .map_err(|error| BridgeError::new(BridgeErrorKind::InvalidData, error))?;
    let classification = match inspected.classification {
        Classification::ConfirmedJoc => JocClassification::ConfirmedJoc,
        Classification::ConfirmedNonJoc => JocClassification::ConfirmedNonJoc,
        Classification::InvalidOrUnsupported => JocClassification::InvalidOrUnsupported,
    };
    Ok(InspectedAccessUnit {
        classification,
        unit: inspected.unit,
        frames: inspected.frames,
        independent_frame_count: inspected.independent_frame_count,
        dependent_frame_count: inspected.dependent_frame_count,
    })
}

fn parse_access_unit(bytes: &[u8], eos: bool) -> Result<AccessUnitParse, BridgeError> {
    parse_access_unit_bounds(bytes, eos)
        .map_err(|error| BridgeError::new(BridgeErrorKind::InvalidData, error.to_string()))
}

fn channel_layout_for_config(config: &OpenJocConfig) -> Result<FfmpegChannelLayout, BridgeError> {
    if config.render_mode == RenderMode::Binaural {
        return build_layout(
            "binaural",
            Some("binaural"),
            &["Left Ear", "Right Ear"],
            &["BIL", "BIR"],
        );
    }
    if config.render_mode == RenderMode::Speaker {
        if let Some(layout) = &config.speaker_layout_definition {
            let labels = layout.channel_labels();
            let mut channels = Vec::with_capacity(labels.len());
            for (label, role) in labels.iter().zip(layout.spatial().channels()) {
                let channel = ffmpeg_channel_for_label(label).map_err(|error| {
                    BridgeError::new(BridgeErrorKind::InvalidConfig, error.to_string())
                })?;
                if role.lfe != matches!(channel, "LFE" | "LFE2") {
                    return Err(BridgeError::new(
                        BridgeErrorKind::InvalidConfig,
                        format!(
                            "custom speaker {label} has a role incompatible with FFmpeg {channel}"
                        ),
                    ));
                }
                if channels.contains(&channel) {
                    return Err(BridgeError::new(
                        BridgeErrorKind::InvalidConfig,
                        format!("custom speakers map to duplicate FFmpeg channel {channel}"),
                    ));
                }
                channels.push(channel);
            }
            // Arbitrary validated order is carried as AV_CHANNEL_ORDER_CUSTOM.
            // Do not infer transport from the superseded preset field or name.
            return build_layout(layout.name(), None, labels, &channels);
        }
    }
    let layout_name = if config.render_mode == RenderMode::Stereo {
        "2.0"
    } else {
        config.speaker_layout.as_str()
    };
    let preset = SpeakerLayoutPreset::for_name(layout_name)
        .map_err(|error| BridgeError::new(BridgeErrorKind::InvalidConfig, error.to_string()))?;
    let labels = preset.channel_labels();
    let (standard, channels): (Option<&str>, Vec<&str>) = match layout_name {
        "2.0" => (Some("stereo"), vec!["FL", "FR"]),
        "5.1" => (Some("5.1(side)"), vec!["FL", "FR", "FC", "LFE", "SL", "SR"]),
        "5.1.2" => (
            Some("5.1.2"),
            vec!["FL", "FR", "FC", "LFE", "SL", "SR", "TFL", "TFR"],
        ),
        "5.1.4" => (
            Some("5.1.4"),
            vec![
                "FL", "FR", "FC", "LFE", "SL", "SR", "TFL", "TFR", "TBL", "TBR",
            ],
        ),
        "7.1" => (
            Some("7.1"),
            vec!["FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR"],
        ),
        "7.1.2" => (
            Some("7.1.2"),
            vec![
                "FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR", "TFL", "TFR",
            ],
        ),
        "7.1.4" => (
            Some("7.1.4"),
            vec![
                "FL", "FR", "FC", "LFE", "BL", "BR", "SL", "SR", "TFL", "TFR", "TBL", "TBR",
            ],
        ),
        "22.2" => (
            Some("22.2"),
            vec![
                "FL", "FR", "FC", "LFE", "BL", "BR", "FLC", "FRC", "BC", "SL", "SR", "TC", "TFL",
                "TFC", "TFR", "TBL", "TBC", "TBR", "LFE2", "TSL", "TSR", "BFC", "BFL", "BFR",
            ],
        ),
        _ => (
            None,
            labels
                .iter()
                .map(|label| ffmpeg_channel_for_label(label))
                .collect::<Result<Vec<_>, _>>()?,
        ),
    };
    build_layout(layout_name, standard, &labels, &channels)
}

fn build_layout(
    name: &str,
    standard_layout: Option<&str>,
    openjoc_labels: &[impl AsRef<str>],
    ffmpeg_channels: &[impl AsRef<str>],
) -> Result<FfmpegChannelLayout, BridgeError> {
    if openjoc_labels.len() != ffmpeg_channels.len() {
        return Err(BridgeError::new(
            BridgeErrorKind::InvalidConfig,
            "FFmpeg and OpenJOC channel counts differ",
        ));
    }
    let mut permutation = Vec::with_capacity(ffmpeg_channels.len());
    for channel in ffmpeg_channels {
        let channel = channel.as_ref();
        let input = openjoc_labels
            .iter()
            .position(|label| ffmpeg_channel_for_label(label.as_ref()) == Ok(channel))
            .ok_or_else(|| {
                BridgeError::new(
                    BridgeErrorKind::InvalidConfig,
                    format!("FFmpeg channel {channel} has no OpenJOC semantic peer"),
                )
            })?;
        permutation.push(input);
    }
    let layout = FfmpegChannelLayout {
        name: name.to_owned(),
        standard_layout: standard_layout.map(str::to_owned),
        custom: standard_layout.is_none(),
        openjoc_order: openjoc_labels
            .iter()
            .map(|value| value.as_ref().to_owned())
            .collect(),
        ffmpeg_order: ffmpeg_channels
            .iter()
            .map(|value| value.as_ref().to_owned())
            .collect(),
        permutation,
    };
    let _ = layout.inverse_permutation()?;
    Ok(layout)
}

fn ffmpeg_channel_for_label(label: &str) -> Result<&'static str, BridgeError> {
    match label {
        "FL" => Ok("FL"),
        "FR" => Ok("FR"),
        "FC" => Ok("FC"),
        "LFE" | "LFE1" => Ok("LFE"),
        "LFE2" => Ok("LFE2"),
        "Ls" | "SiL" => Ok("SL"),
        "Rs" | "SiR" => Ok("SR"),
        "Lb" | "BL" => Ok("BL"),
        "Rb" | "BR" => Ok("BR"),
        "Lw" => Ok("WL"),
        "Rw" => Ok("WR"),
        "FLc" => Ok("FLC"),
        "FRc" => Ok("FRC"),
        "BC" => Ok("BC"),
        "TFL" | "TpFL" | "Ltf" => Ok("TFL"),
        "TFR" | "TpFR" | "Rtf" => Ok("TFR"),
        "Ltm" | "TpSiL" => Ok("TSL"),
        "Rtm" | "TpSiR" => Ok("TSR"),
        "TBL" | "TpBL" | "Ltr" => Ok("TBL"),
        "TBR" | "TpBR" | "Rtr" => Ok("TBR"),
        "TpFC" => Ok("TFC"),
        "TpC" => Ok("TC"),
        "TpBC" => Ok("TBC"),
        "BtFC" => Ok("BFC"),
        "BtFL" => Ok("BFL"),
        "BtFR" => Ok("BFR"),
        "Left Ear" => Ok("BIL"),
        "Right Ear" => Ok("BIR"),
        other => Err(BridgeError::new(
            BridgeErrorKind::Unsupported,
            format!("OpenJOC channel identity {other} has no FFmpeg AVChannel mapping"),
        )),
    }
}

fn reorder_frame(
    frame: OpenJocPcmFrame,
    layout: &FfmpegChannelLayout,
) -> Result<FfmpegFrame, BridgeError> {
    if frame.sample_rate != SAMPLE_RATE
        || frame.channel_count != layout.permutation.len()
        || frame.interleaved_f32.len() != frame.sample_count.saturating_mul(frame.channel_count)
    {
        return Err(BridgeError::new(
            BridgeErrorKind::InvalidData,
            "OpenJOC PCM does not match the configured FFmpeg frame shape",
        ));
    }
    let identity = layout
        .permutation
        .iter()
        .copied()
        .eq(0..layout.permutation.len());
    let interleaved_f32 = if identity {
        frame.interleaved_f32
    } else {
        let mut output = Vec::with_capacity(frame.interleaved_f32.len());
        for sample in 0..frame.sample_count {
            let base = sample * frame.channel_count;
            for &input in &layout.permutation {
                output.push(frame.interleaved_f32[base + input]);
            }
        }
        output
    };
    Ok(FfmpegFrame {
        format: "AV_SAMPLE_FMT_FLT",
        sample_rate: frame.sample_rate,
        nb_samples: frame.sample_count,
        pts: frame.pts_samples,
        duration: i64::try_from(frame.sample_count).map_err(|_| {
            BridgeError::new(BridgeErrorKind::InvalidData, "frame duration exceeds i64")
        })?,
        channel_layout: layout.clone(),
        interleaved_f32,
    })
}

fn map_openjoc_error(error: &openjoc_api::OpenJocError) -> BridgeError {
    use openjoc_api::OpenJocError;
    let kind = match error {
        OpenJocError::InvalidConfig(_) => BridgeErrorKind::InvalidConfig,
        OpenJocError::Unsupported(_) | OpenJocError::FormatChanged { .. } => {
            BridgeErrorKind::Unsupported
        }
        OpenJocError::OutputPending => BridgeErrorKind::OutputPending,
        OpenJocError::AlreadyDrained => BridgeErrorKind::EndOfStream,
        OpenJocError::TimestampDiscontinuity { .. } => BridgeErrorKind::InvalidTimestamp,
        _ => BridgeErrorKind::InvalidData,
    };
    BridgeError::new(kind, error.to_string())
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut result = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write as _;
        let _ = write!(result, "{byte:02x}");
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use openjoc_api::{BinauralConfig, ListenerOrientation, OpenJocStatus, ValidationProfile};
    use openjoc_inspect::{InspectionOptions, inspect_reader};
    use std::collections::HashSet;
    use std::thread;
    use std::{
        fs,
        path::Path,
        process::Command,
        time::{SystemTime, UNIX_EPOCH},
    };

    mod complete_access_unit_cases {
        include!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../openjoc-api/tests/support/complete_access_unit_cases.rs"
        ));
    }

    #[test]
    fn complete_access_unit_classification_contract() {
        complete_access_unit_cases::verify("ffmpeg", |bytes| {
            let inspected = inspect_complete_access_unit(bytes).unwrap();
            let expected_frames = index_syncframes(bytes).unwrap();
            let expected_units = openjoc_eac3::group_access_units(&expected_frames).unwrap();
            assert_eq!(inspected.frames, expected_frames);
            assert_eq!(inspected.unit, expected_units[0]);
            let independent = expected_frames
                .iter()
                .filter(|frame| {
                    matches!(
                        frame.header.stream_type,
                        StreamType::LegacyIndependent | StreamType::Independent
                    )
                })
                .count();
            assert_eq!(inspected.independent_frame_count, independent);
            assert_eq!(
                inspected.dependent_frame_count,
                expected_frames.len() - independent
            );
            format!("{:?}", classify_complete_access_unit(bytes))
        });
    }

    #[derive(Default)]
    struct Bits(Vec<bool>);

    impl Bits {
        fn push(&mut self, value: u64, width: u8) {
            for shift in (0..width).rev() {
                self.0.push(value & (1_u64 << shift) != 0);
            }
        }

        fn set(&mut self, position: usize, value: u64, width: u8) {
            for index in 0..usize::from(width) {
                let shift = usize::from(width) - index - 1;
                self.0[position + index] = (value >> shift) & 1 != 0;
            }
        }

        fn padded_bytes(mut self) -> Vec<u8> {
            while self.0.len() % 8 != 0 {
                self.0.push(false);
            }
            let size = self.0.len() / 8;
            self.bytes(size)
        }

        fn bytes(self, size: usize) -> Vec<u8> {
            let mut bytes = vec![0_u8; size];
            for (index, bit) in self.0.into_iter().enumerate() {
                if bit {
                    bytes[index / 8] |= 0x80 >> (index % 8);
                }
            }
            bytes
        }
    }

    fn push(bits: &mut Vec<bool>, value: u64, width: u8) {
        for shift in (0..width).rev() {
            bits.push(value & (1_u64 << shift) != 0);
        }
    }

    fn pack(mut bits: Vec<bool>) -> Vec<u8> {
        while bits.len() % 8 != 0 {
            bits.push(false);
        }
        let mut bytes = vec![0_u8; bits.len() / 8];
        for (index, bit) in bits.into_iter().enumerate() {
            if bit {
                bytes[index / 8] |= 0x80 >> (index % 8);
            }
        }
        bytes
    }

    fn joc_emdf(oamd: &[u8], joc: &[u8]) -> Vec<u8> {
        let mut container = Bits::default();
        container.push(0, 2);
        container.push(0, 3);
        for (id, payload) in [(11, oamd), (14, joc)] {
            assert!(payload.len() <= u8::MAX.into(), "EMDF payload too large");
            container.push(id, 5);
            container.push(0, 1);
            container.push(0, 1);
            container.push(1, 1);
            container.push(1, 2);
            container.push(0, 1);
            container.push(1, 1);
            container.push(0, 8);
            container.push(0, 1);
            container.push(1, 1);
            container.push(0, 1);
            container.push(0, 1);
            container.push(0, 5);
            container.push(0, 2);
            container.push(u64::try_from(payload.len()).expect("payload length"), 8);
            container.push(0, 1);
            for byte in payload {
                container.push(u64::from(*byte), 8);
            }
        }
        container.push(0, 5);
        container.push(1, 2);
        container.push(0, 2);
        container.push(0, 8);
        let container = container.padded_bytes();
        let mut emdf = vec![0x58, 0x38];
        emdf.extend_from_slice(
            &u16::try_from(container.len())
                .expect("container length")
                .to_be_bytes(),
        );
        emdf.extend_from_slice(&container);
        emdf
    }

    fn inactive_oamd() -> Vec<u8> {
        let mut bits = Vec::new();
        for (value, width) in [
            (0, 2),
            (0, 5),
            (1, 1),
            (0, 1),
            (0, 1),
            (1, 4),
            (1, 4),
            (2, 4),
            (0, 1),
            (0, 1),
            (0, 2),
            (0, 3),
            (0, 6),
            (0, 2),
            (1, 1),
            (1, 1),
            (0, 1),
            (0, 7),
        ] {
            push(&mut bits, value, width);
        }
        pack(bits)
    }

    fn five_channel_audio_frame_with_exponent_codes(
        emdf: &[u8],
        joc_extension: bool,
        exponent_delta_codes: [u8; 5],
        lfe_grouped_mantissa_codes: Option<[[u8; 3]; 6]>,
    ) -> Vec<u8> {
        assert!(exponent_delta_codes.iter().all(|code| *code < 125));
        assert!(
            lfe_grouped_mantissa_codes
                .iter()
                .flatten()
                .flatten()
                .all(|code| *code < 27)
        );
        let lfe_on = lfe_grouped_mantissa_codes.is_some();
        let size = 4096;
        let mut bits = Bits::default();
        for (value, width) in [
            (0x0b77, 16),
            (0, 2),
            (0, 3),
            (2047, 11),
            (0, 2),
            (3, 2),
            (7, 3),
            (u64::from(lfe_on), 1),
            (16, 5),
            (31, 5),
            (0, 1),
            (0, 1),
            (0, 1),
            (u64::from(joc_extension), 1),
        ] {
            bits.push(value, width);
        }
        if joc_extension {
            bits.push(1, 6);
            bits.push(0x01, 8);
            bits.push(1, 8);
        }
        bits.push(1, 1);
        bits.push(0, 1);
        bits.push(if lfe_on { 2 } else { 0 }, 2);
        bits.push(0, 1);
        bits.push(0, 7);
        bits.push(0, 1);
        for _ in 1..6 {
            bits.push(0, 1);
        }
        for block in 0..6 {
            for _ in 0..5 {
                bits.push(u64::from(block == 0), 2);
            }
        }
        if lfe_on {
            bits.push(1, 1);
            for _ in 1..6 {
                bits.push(0, 1);
            }
        }
        for _ in 0..5 {
            bits.push(0, 5);
        }
        if !lfe_on {
            bits.push(0, 6);
            bits.push(0, 4);
        }
        bits.push(0, 1);
        bits.push(0, 1);
        bits.push(0, 1);
        for _ in 0..5 {
            bits.push(0, 6);
        }
        for exponent_delta_code in exponent_delta_codes {
            bits.push(if lfe_on { 15 } else { 0 }, 4);
            for _ in 0..24 {
                bits.push(u64::from(exponent_delta_code), 7);
            }
            bits.push(0, 2);
        }
        if let Some(lfe_codes) = lfe_grouped_mantissa_codes {
            bits.push(0, 4); // LFE initial exponent
            bits.push(62, 7);
            bits.push(62, 7);
            bits.push(5, 6); // coarse SNR: beds BAP 0, LFE BAP 1
            for _ in 0..5 {
                bits.push(0, 4); // five bed fine SNR codes
            }
            bits.push(15, 4); // LFE fine SNR code
            bits.push(0, 1); // converter SNR offset absent
            for code in lfe_codes[0] {
                bits.push(u64::from(code), 5);
            }
            for block_codes in &lfe_codes[1..] {
                bits.push(0, 1); // dynamic range absent
                bits.push(0, 1); // SPX strategy reused
                bits.push(0, 1); // SNR offsets reused
                bits.push(0, 1); // converter SNR offset absent
                for code in block_codes {
                    bits.push(u64::from(*code), 5);
                }
            }
        } else {
            bits.push(0, 1);
            for _ in 1..6 {
                bits.push(0, 1);
                bits.push(0, 1);
                bits.push(0, 1);
            }
        }
        bits.0.resize(size * 8, false);
        if joc_extension {
            let auxdatae_position = size * 8 - 18;
            let length_position = auxdatae_position - 14;
            bits.set(
                length_position,
                u64::try_from(emdf.len() * 8).expect("EMDF bit length"),
                14,
            );
            bits.set(auxdatae_position, 1, 1);
            let start = length_position - emdf.len() * 8;
            for (index, byte) in emdf.iter().copied().enumerate() {
                bits.set(start + index * 8, u64::from(byte), 8);
            }
        }
        bits.bytes(size)
    }

    fn five_channel_audio_frame(emdf: &[u8], joc_extension: bool) -> Vec<u8> {
        five_channel_audio_frame_with_exponent_codes(emdf, joc_extension, [62; 5], None)
    }

    fn short_five_channel_audio_frame(emdf: Option<&[u8]>, blocks: u8, convsync: bool) -> Vec<u8> {
        assert!((1..=3).contains(&blocks));
        let block_code = match blocks {
            1 => 0,
            2 => 1,
            3 => 2,
            _ => unreachable!(),
        };
        let size = 4096;
        let mut bits = Bits::default();
        for (value, width) in [
            (0x0b77, 16),
            (0, 2),
            (0, 3),
            (2047, 11),
            (0, 2),
            (block_code, 2),
            (7, 3),
            (0, 1),
            (16, 5),
            (31, 5),
            (0, 1),
            (0, 1),
            (0, 1),
        ] {
            bits.push(value, width);
        }
        bits.push(u64::from(convsync), 1);
        bits.push(u64::from(emdf.is_some()), 1);
        if emdf.is_some() {
            bits.push(1, 6);
            bits.push(0x01, 8);
            bits.push(16, 8);
        }
        bits.push(0, 2); // frame SNR strategy
        bits.push(0, 1); // no transient processing
        bits.push(0, 7); // compact syntax flags
        bits.push(0, 1); // coupling off in block zero
        for _ in 1..blocks {
            bits.push(0, 1); // coupling strategy reused
        }
        for block in 0..blocks {
            for _ in 0..5 {
                bits.push(u64::from(block == 0), 2);
            }
        }
        bits.push(0, 1); // converter exponent strategy absent
        bits.push(0, 6); // frame coarse SNR offset
        bits.push(0, 4); // frame fine SNR offset
        if blocks > 1 {
            bits.push(0, 1); // no block-start information
        }
        bits.push(0, 1); // dynamic range absent
        bits.push(0, 1); // SPX not in use
        for _ in 0..5 {
            bits.push(0, 6); // channel bandwidth code
        }
        for _ in 0..5 {
            bits.push(0, 4); // channel initial exponent
            for _ in 0..24 {
                bits.push(62, 7); // neutral mantissas
            }
            bits.push(0, 2); // gain range
        }
        bits.push(0, 1); // converter SNR offset absent
        for _ in 1..blocks {
            bits.push(0, 1); // dynamic range absent
            bits.push(0, 1); // SPX strategy reused
            bits.push(0, 1); // converter SNR offset absent
        }
        bits.0.resize(size * 8, false);
        if let Some(emdf) = emdf {
            let auxdatae_position = size * 8 - 18;
            let length_position = auxdatae_position - 14;
            bits.set(
                length_position,
                u64::try_from(emdf.len() * 8).expect("EMDF bit length"),
                14,
            );
            bits.set(auxdatae_position, 1, 1);
            let start = length_position - emdf.len() * 8;
            for (index, byte) in emdf.iter().copied().enumerate() {
                bits.set(start + index * 8, u64::from(byte), 8);
            }
        }
        bits.bytes(size)
    }

    fn short_two_channel_dependent_audio_frame(
        emdf: Option<&[u8]>,
        dependent_id: u8,
        channel_map: u16,
        blocks: u8,
    ) -> Vec<u8> {
        assert!(dependent_id < 8 && (1..=3).contains(&blocks));
        let block_code = match blocks {
            1 => 0,
            2 => 1,
            3 => 2,
            _ => unreachable!(),
        };
        let size = 4096;
        let mut bits = Bits::default();
        for (value, width) in [
            (0x0b77, 16),
            (1, 2),
            (u64::from(dependent_id), 3),
            (2047, 11),
            (0, 2),
            (block_code, 2),
            (2, 3),
            (0, 1),
            (16, 5),
            (31, 5),
            (0, 1),
            (1, 1),
            (u64::from(channel_map), 16),
            (0, 1),
            (0, 1),
            (u64::from(emdf.is_some()), 1),
        ] {
            bits.push(value, width);
        }
        if emdf.is_some() {
            bits.push(1, 6);
            bits.push(0x01, 8);
            bits.push(16, 8);
        }
        bits.push(0, 2); // frame SNR strategy
        bits.push(0, 1); // no transient processing
        bits.push(0, 7); // compact syntax flags
        bits.push(0, 1); // coupling off in block zero
        for _ in 1..blocks {
            bits.push(0, 1); // coupling strategy reused
        }
        for block in 0..blocks {
            for _ in 0..2 {
                bits.push(u64::from(block == 0), 2);
            }
        }
        bits.push(0, 6); // frame coarse SNR offset
        bits.push(0, 4); // frame fine SNR offset
        if blocks > 1 {
            bits.push(0, 1); // no block-start information
        }
        bits.push(0, 1); // dynamic range absent
        bits.push(0, 1); // SPX not in use
        for _ in 0..4 {
            bits.push(0, 1); // stereo rematrix flags disabled
        }
        for _ in 0..2 {
            bits.push(0, 6); // channel bandwidth code
        }
        for exponent_delta_code in [82_u8, 86] {
            bits.push(15, 4); // channel initial exponent
            for _ in 0..24 {
                bits.push(u64::from(exponent_delta_code), 7);
            }
            bits.push(0, 2); // gain range
        }
        for _ in 1..blocks {
            bits.push(0, 1); // dynamic range absent
            bits.push(0, 1); // SPX strategy reused
            bits.push(0, 1); // rematrix strategy reused
        }
        bits.0.resize(size * 8, false);
        if let Some(emdf) = emdf {
            let auxdatae_position = size * 8 - 18;
            let length_position = auxdatae_position - 14;
            bits.set(
                length_position,
                u64::try_from(emdf.len() * 8).expect("EMDF bit length"),
                14,
            );
            bits.set(auxdatae_position, 1, 1);
            let start = length_position - emdf.len() * 8;
            for (index, byte) in emdf.iter().copied().enumerate() {
                bits.set(start + index * 8, u64::from(byte), 8);
            }
        }
        bits.bytes(size)
    }

    fn short_flat7x_access_unit(sequence_count: u16) -> Vec<u8> {
        short_joc_access_unit(1, sequence_count)
    }

    fn short_joc_access_unit(downmix_index: u8, sequence_count: u16) -> Vec<u8> {
        short_joc_access_unit_with_partition(downmix_index, sequence_count, &[1; 6])
    }

    fn short_joc_access_unit_with_partition(
        downmix_index: u8,
        sequence_count: u16,
        partition: &[u8],
    ) -> Vec<u8> {
        assert_ne!(partition, &[] as &[u8]);
        assert_eq!(
            partition
                .iter()
                .map(|blocks| u16::from(*blocks))
                .sum::<u16>(),
            6
        );
        assert!(partition.iter().all(|blocks| (1..=3).contains(blocks)));
        let joc = if downmix_index == 1 {
            fifteen_object_flat7x_joc_with_sequence(sequence_count)
        } else {
            fifteen_object_idx234_joc_with_sequence(downmix_index, sequence_count)
        };
        let emdf = joc_emdf(&common_profile_oamd(), &joc);
        let channel_map = match downmix_index {
            1 => 0x0200,
            3 => 0xc000,
            _ => 0x0010,
        };
        let mut bytes = Vec::new();
        for (index, blocks) in partition.iter().copied().enumerate() {
            bytes.extend(short_five_channel_audio_frame(None, blocks, index == 0));
            bytes.extend(short_two_channel_dependent_audio_frame(
                (index + 1 == partition.len()).then_some(emdf.as_slice()),
                0,
                channel_map,
                blocks,
            ));
        }
        bytes
    }

    fn two_channel_dependent_audio_frame(emdf: &[u8]) -> Vec<u8> {
        two_channel_dependent_audio_frame_with(Some(emdf), 0, 0x0200)
    }

    fn two_channel_dependent_audio_frame_with(
        emdf: Option<&[u8]>,
        dependent_id: u8,
        channel_map: u16,
    ) -> Vec<u8> {
        assert!(dependent_id < 8);
        let size = 4096;
        let mut bits = Bits::default();
        for (value, width) in [
            (0x0b77, 16),
            (1, 2), // dependent substream
            (u64::from(dependent_id), 3),
            (2047, 11), // 4096-byte frame
            (0, 2),     // 48 kHz
            (3, 2),     // six blocks
            (2, 3),     // two full-band channels
            (0, 1),     // no LFE
            (16, 5),    // E-AC-3
            (31, 5),    // dialnorm
            (0, 1),     // no compression metadata
            (1, 1),     // custom channel map present
            (u64::from(channel_map), 16),
            (0, 1),                         // no mixing metadata
            (0, 1),                         // no informational metadata
            (u64::from(emdf.is_some()), 1), // addbsi present for the carrier
        ] {
            bits.push(value, width);
        }
        if emdf.is_some() {
            bits.push(1, 6); // two addbsi bytes
            bits.push(0x01, 8); // JOC extension type
            bits.push(16, 8); // complexity index for 16 OAMD objects
        }
        for (value, width) in [
            (1, 1), // per-block exponent strategies
            (0, 1), // no AHT
            (0, 2), // frame SNR offsets
            (0, 1), // no transient processing
            (0, 7), // no optional syntax flags
            (0, 1), // coupling off in block zero
        ] {
            bits.push(value, width);
        }
        for _ in 1..6 {
            bits.push(0, 1); // reuse coupling strategy
        }
        for block in 0..6 {
            for _ in 0..2 {
                bits.push(u64::from(block == 0), 2); // D15 then reuse
            }
        }
        bits.push(0, 6); // coarse SNR
        bits.push(0, 4); // fine SNR
        bits.push(0, 1); // block-start information absent
        bits.push(0, 1); // dynamic range absent
        bits.push(0, 1); // SPX absent
        for _ in 0..4 {
            bits.push(0, 1); // stereo rematrix flags disabled
        }
        for _ in 0..2 {
            bits.push(0, 6); // chbwcod
        }
        for exponent_delta_code in [82_u8, 86] {
            bits.push(15, 4); // initial exponent
            for _ in 0..24 {
                bits.push(u64::from(exponent_delta_code), 7);
            }
            bits.push(0, 2); // gain range
        }
        bits.push(0, 1); // no new bit-allocation parameters
        for _ in 1..6 {
            bits.push(0, 1); // dynamic range absent
            bits.push(0, 1); // SPX strategy reused
            bits.push(0, 1); // rematrix strategy reused
            bits.push(0, 1); // bit-allocation parameters reused
        }
        bits.0.resize(size * 8, false);
        if let Some(emdf) = emdf {
            let auxdatae_position = size * 8 - 18;
            let length_position = auxdatae_position - 14;
            bits.set(
                length_position,
                u64::try_from(emdf.len() * 8).expect("EMDF bit length"),
                14,
            );
            bits.set(auxdatae_position, 1, 1);
            let start = length_position - emdf.len() * 8;
            for (index, byte) in emdf.iter().copied().enumerate() {
                bits.set(start + index * 8, u64::from(byte), 8);
            }
        }
        bits.bytes(size)
    }

    fn common_profile_oamd() -> Vec<u8> {
        let mut body = Bits::default();
        body.push(0, 1); // discard unknown
        body.push(0, 2); // sample offset
        body.push(0, 3); // one metadata block
        body.push(0, 6); // block offset factor
        body.push(0, 2); // zero ramp
        body.push(1, 1); // no reserved object-element data
        for _ in 0..16 {
            body.push(1, 1); // Base-LFE/dynamic object inactive
            body.push(0, 1); // no additional table data
        }
        let body = body.padded_bytes();

        let mut payload = Bits::default();
        payload.push(0, 2); // syntax version
        payload.push(15, 5); // 16 total objects
        payload.push(1, 1); // dynamic-only programme
        payload.push(1, 1); // Base LFE present
        payload.push(0, 1); // no alternate object data
        payload.push(1, 4); // one element
        payload.push(1, 4); // object element
        payload.push(u64::try_from(body.len() - 1).expect("OAMD body size"), 4);
        payload.push(0, 1); // no size continuation
        for byte in body {
            payload.push(u64::from(byte), 8);
        }
        payload.padded_bytes()
    }

    fn synthetic_joc_frame() -> Vec<u8> {
        five_channel_audio_frame(&joc_emdf(&inactive_oamd(), &one_object_joc()), true)
    }

    #[test]
    fn export_complete_au_classification_fixtures_when_requested() {
        let Some(directory) = std::env::var_os("OPENJOC_CLASSIFICATION_FIXTURE_DIR") else {
            return;
        };
        for (name, bytes) in [
            ("legacy-flat7x", standard_legacy_flat7x_access_unit(1)),
            (
                "short-flat7x",
                short_joc_access_unit_with_partition(1, 1, &[3, 3]),
            ),
            ("idx2", standard_idx234_access_unit(2, 1)),
            ("idx3", standard_idx234_access_unit(3, 1)),
            ("idx4", standard_idx234_access_unit(4, 1)),
        ] {
            use std::io::Write as _;
            assert_eq!(
                classify_complete_access_unit(&bytes),
                JocClassification::ConfirmedJoc
            );
            std::fs::File::create_new(Path::new(&directory).join(format!("{name}.ec3")))
                .unwrap()
                .write_all(&bytes)
                .unwrap();
        }
    }

    #[test]
    fn listener_orientation_session_preserves_output_pending_and_drain_contracts() {
        let config = OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: "7.1.4".to_owned(),
            binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let mut static_session = OpenJocSession::new(config.clone()).unwrap();
        let mut dynamic_session = OpenJocSession::new_with_listener_orientation(config).unwrap();
        let fixture = synthetic_joc_lifecycle_stream();
        assert_eq!(fixture.len() % 4096, 0);

        let blocked = (0..8_usize)
            .find_map(|index| {
                let pts = i64::try_from(index * 1536).unwrap();
                let start = index * 4096;
                let frame = &fixture[start..start + 4096];
                let packet = OpenJocPacket {
                    data: frame,
                    pts_samples: Some(pts),
                    discontinuity: false,
                    preroll: false,
                };
                let static_status = static_session.push_packet(packet).unwrap();
                let dynamic_status = dynamic_session.push_packet(packet).unwrap();
                assert_eq!(static_status, dynamic_status);
                (dynamic_status == OpenJocStatus::OutputPending).then_some((frame, pts))
            })
            .expect("generated JOC access units should fill the bounded session output queue");
        let (blocked_frame, blocked_pts) = blocked;

        let preparer = dynamic_session.listener_orientation_preparer().unwrap();
        let yaw = 4.0_f64.to_radians();
        let first_update = preparer
            .prepare(
                ListenerOrientation::new(0.0, 0.0, (yaw * 0.5).sin(), (yaw * 0.5).cos()).unwrap(),
                dynamic_session.listener_orientation_stream_epoch().unwrap(),
                1,
            )
            .unwrap();
        let accepted = dynamic_session
            .apply_prepared_listener_orientation(first_update)
            .unwrap();
        drop(accepted.retired_kernels);
        assert_eq!(
            dynamic_session.pending_listener_orientation_sequence(),
            Some(1)
        );

        let blocked_packet = OpenJocPacket {
            data: blocked_frame,
            pts_samples: Some(blocked_pts),
            discontinuity: false,
            preroll: false,
        };
        assert_eq!(
            static_session.push_packet(blocked_packet).unwrap(),
            OpenJocStatus::OutputPending
        );
        assert_eq!(
            dynamic_session.push_packet(blocked_packet).unwrap(),
            OpenJocStatus::OutputPending
        );

        let mut static_queued = Vec::new();
        while let Some(frame) = static_session.receive_frame() {
            static_queued.push(frame);
        }
        let mut dynamic_queued = Vec::new();
        while let Some(frame) = dynamic_session.receive_frame() {
            dynamic_queued.push(frame);
        }
        assert_ne!(static_queued, Vec::new());
        assert_eq!(static_queued.len(), dynamic_queued.len());
        for (static_frame, dynamic_frame) in static_queued.iter().zip(&dynamic_queued) {
            assert_eq!(static_frame.pts_samples, dynamic_frame.pts_samples);
            assert_eq!(static_frame.sample_count, dynamic_frame.sample_count);
            assert_eq!(static_frame.interleaved_f32, dynamic_frame.interleaved_f32);
        }
        assert_eq!(
            dynamic_session.pending_listener_orientation_sequence(),
            Some(1)
        );

        // The AU whose earlier push returned OutputPending is still available
        // and can be retried at the same PTS after the queued frames are read.
        let static_status = static_session.push_packet(blocked_packet).unwrap();
        let dynamic_status = dynamic_session.push_packet(blocked_packet).unwrap();
        assert_eq!(static_status, dynamic_status);
        assert_ne!(dynamic_status, OpenJocStatus::OutputPending);

        let second_yaw = 8.0_f64.to_radians();
        let second_update = preparer
            .prepare(
                ListenerOrientation::new(
                    0.0,
                    0.0,
                    (second_yaw * 0.5).sin(),
                    (second_yaw * 0.5).cos(),
                )
                .unwrap(),
                dynamic_session.listener_orientation_stream_epoch().unwrap(),
                2,
            )
            .unwrap();
        let accepted = dynamic_session
            .apply_prepared_listener_orientation(second_update)
            .unwrap();
        drop(accepted.retired_kernels);
        assert_eq!(
            dynamic_session.pending_listener_orientation_sequence(),
            Some(2)
        );

        while static_session.receive_frame().is_some() {}
        while dynamic_session.receive_frame().is_some() {}
        let _ = static_session.drain().unwrap();
        let _ = dynamic_session.drain().unwrap();
        while static_session.receive_frame().is_some() {}
        while dynamic_session.receive_frame().is_some() {}
        assert_eq!(
            dynamic_session.pending_listener_orientation_sequence(),
            Some(2)
        );
        assert_eq!(
            dynamic_session
                .last_applied_listener_orientation()
                .map(|receipt| receipt.sequence),
            Some(1)
        );
        let rejected_after_drain = preparer
            .prepare(
                ListenerOrientation::IDENTITY,
                dynamic_session.listener_orientation_stream_epoch().unwrap(),
                3,
            )
            .unwrap();
        assert_eq!(
            dynamic_session
                .apply_prepared_listener_orientation(rejected_after_drain)
                .unwrap_err()
                .error,
            openjoc_api::RenderError::BinauralInputAfterTailStart
        );
    }

    #[test]
    fn listener_orientation_pull_preserves_static_pcm_and_one_au_backpressure() {
        let config = OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: "7.1.4".to_owned(),
            binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let mut static_session = OpenJocSession::new(config.clone()).unwrap();
        let mut pull_session =
            OpenJocSession::new_with_listener_orientation_pull(config, 128).unwrap();
        let fixture = synthetic_joc_lifecycle_stream();
        let mut static_output = Vec::new();
        let mut pull_output = Vec::new();
        for index in 0..8_usize {
            let pts = i64::try_from(index * 1536).unwrap();
            let start = index * 4096;
            let packet = OpenJocPacket {
                data: &fixture[start..start + 4096],
                pts_samples: Some(pts),
                discontinuity: false,
                preroll: false,
            };
            let static_status = static_session.push_packet(packet).unwrap();
            let pull_status = pull_session.push_packet(packet).unwrap();
            assert_eq!(static_status, pull_status);
            if pull_status == OpenJocStatus::FrameAvailable {
                // A second AU cannot overtake projected speaker PCM waiting for
                // pull-side binauralization. Retry after every chunk is consumed.
                assert_eq!(
                    pull_session.push_packet(packet).unwrap(),
                    OpenJocStatus::OutputPending
                );
            }
            while let Some(frame) = static_session.receive_frame() {
                static_output.push(frame);
            }
            while let Some(frame) = pull_session.receive_binaural_frame().unwrap() {
                assert!(frame.sample_count <= 128);
                pull_output.push(frame);
            }
        }

        assert_eq!(
            static_session.drain().unwrap(),
            OpenJocStatus::FrameAvailable
        );
        assert_eq!(pull_session.drain().unwrap(), OpenJocStatus::FrameAvailable);
        let queued_reconstruction_samples = pull_session
            .pending_binaural_input_samples()
            .expect("pull mode reports queued input size");
        assert!(queued_reconstruction_samples <= 1536);
        if queued_reconstruction_samples > 0 {
            assert_eq!(pull_session.drain().unwrap(), OpenJocStatus::OutputPending);
        }
        while let Some(frame) = static_session.receive_frame() {
            static_output.push(frame);
        }
        while pull_session.pending_binaural_input_samples().unwrap() > 0 {
            let frame = pull_session
                .receive_binaural_frame()
                .unwrap()
                .expect("queued reconstruction input is available");
            assert!(frame.sample_count <= 128);
            pull_output.push(frame);
        }
        assert_eq!(pull_session.drain().unwrap(), OpenJocStatus::FrameAvailable);
        while let Some(frame) = pull_session.receive_binaural_frame().unwrap() {
            assert!(frame.sample_count <= 128);
            pull_output.push(frame);
        }
        assert!(pull_session.is_drained());
        assert_eq!(pull_session.drain().unwrap(), OpenJocStatus::EndOfStream);

        let index_frames = |frames: &[OpenJocPcmFrame]| {
            let mut indexed = Vec::new();
            for frame in frames {
                assert_eq!(frame.channel_count, 2);
                let start = frame.pts_samples.expect("synthetic stream has sample PTS");
                for sample in 0..frame.sample_count {
                    let offset = sample * 2;
                    indexed.push((
                        start + i64::try_from(sample).expect("bounded output sample index"),
                        frame.interleaved_f32[offset].to_bits(),
                        frame.interleaved_f32[offset + 1].to_bits(),
                    ));
                }
            }
            indexed
        };
        assert_ne!(static_output, Vec::new());
        assert_eq!(index_frames(&pull_output), index_frames(&static_output));
    }

    fn listener_orientation_pull_bridge_multiau_config() -> OpenJocConfig {
        OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: "7.1.4".to_owned(),
            binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        }
    }

    fn collect_bridge_sample_pairs(
        decoder: &mut FfmpegDecoder,
        drained: bool,
        max_frame_samples: Option<usize>,
        backpressure_probe: Option<&[u8]>,
    ) -> Vec<(i64, u32, u32)> {
        let mut samples = Vec::new();
        let mut checked_backpressure = false;
        loop {
            match decoder.receive_frame().unwrap() {
                ReceiveOutcome::Frame(frame) => {
                    let frame_start = i64::try_from(samples.len()).unwrap();
                    assert_eq!(frame.pts, Some(frame_start));
                    assert_eq!(frame.sample_rate, 48_000);
                    assert_eq!(frame.duration, i64::try_from(frame.nb_samples).unwrap());
                    if let Some(max_samples) = max_frame_samples {
                        assert!(frame.nb_samples > 0 && frame.nb_samples <= max_samples);
                    }
                    assert_eq!(frame.interleaved_f32.len(), frame.nb_samples * 2);
                    assert!(
                        frame
                            .interleaved_f32
                            .iter()
                            .all(|sample| sample.is_finite())
                    );

                    for (sample_index, pair) in frame.interleaved_f32.chunks_exact(2).enumerate() {
                        let pts = frame_start + i64::try_from(sample_index).unwrap();
                        samples.push((pts, pair[0].to_bits(), pair[1].to_bits()));
                    }

                    // At this point the first chunk for AU 2 was returned at
                    // PTS 1536. Its remaining samples must still enforce the
                    // pull queue's bounded input backpressure.
                    if !checked_backpressure && frame_start == 1536 {
                        if let Some(backpressure_probe) = backpressure_probe {
                            assert_eq!(decoder.pending_binaural_input_samples(), Some(1536 - 128));
                            let retry = decoder
                                .send_packet(packet(backpressure_probe, Some(8 * 1536)))
                                .unwrap();
                            assert_eq!(retry, BridgeStatus::WouldBlock);
                            checked_backpressure = true;
                        }
                    }
                }
                ReceiveOutcome::NeedMoreInput => {
                    assert!(!drained, "drained pull stream stopped before EOF");
                    if max_frame_samples.is_some() {
                        assert_eq!(decoder.pending_binaural_input_samples(), Some(0));
                    }
                    break;
                }
                ReceiveOutcome::EndOfStream => {
                    assert!(drained, "undrained stream reported EOF");
                    break;
                }
                ReceiveOutcome::NotJoc => panic!("unexpected non-JOC bridge result"),
            }
        }
        if backpressure_probe.is_some() {
            assert!(checked_backpressure, "AU 2 was not pulled");
        }
        samples
    }

    fn assert_listener_orientation_pull_bridge_multiau_matches_static(drain: bool) {
        let config = listener_orientation_pull_bridge_multiau_config();
        let fixture = synthetic_joc_lifecycle_stream();
        let eight_access_units = &fixture[..8 * 4096];
        let ninth_access_unit = &fixture[8 * 4096..9 * 4096];
        let mut static_decoder = FfmpegDecoder::new(config.clone()).unwrap();
        let mut pull_decoder =
            FfmpegDecoder::new_with_listener_orientation_pull(config, 128).unwrap();

        assert_eq!(
            static_decoder
                .send_packet(packet(eight_access_units, Some(0)))
                .unwrap(),
            BridgeStatus::FrameAvailable
        );
        assert_eq!(
            pull_decoder
                .send_packet(packet(eight_access_units, Some(0)))
                .unwrap(),
            BridgeStatus::FrameAvailable
        );
        assert_eq!(
            pull_decoder.output.len(),
            0,
            "send must not render pull PCM"
        );
        assert_eq!(pull_decoder.pending_binaural_input_samples(), Some(1536));

        if drain {
            assert_eq!(static_decoder.drain().unwrap(), BridgeStatus::WouldBlock);
            assert_eq!(pull_decoder.drain().unwrap(), BridgeStatus::FrameAvailable);
        }

        let static_pcm = collect_bridge_sample_pairs(&mut static_decoder, drain, None, None);
        let pull_pcm = collect_bridge_sample_pairs(
            &mut pull_decoder,
            drain,
            Some(128),
            (!drain).then_some(ninth_access_unit),
        );
        assert_ne!(pull_pcm.len(), 0);
        assert_eq!(pull_pcm, static_pcm);
        if drain {
            for decoder in [&static_decoder, &pull_decoder] {
                assert_eq!(
                    decoder.live_inspection_snapshot().coverage,
                    "complete_continuous"
                );
            }
            assert!(
                pull_pcm.len() > 8 * 1536,
                "drain must emit the reconstruction tail after the submitted AUs"
            );
        }
    }

    #[test]
    fn listener_orientation_pull_bridge_multiau_receive_preserves_pcm_pts_and_backpressure() {
        assert_listener_orientation_pull_bridge_multiau_matches_static(false);
    }

    #[test]
    fn listener_orientation_pull_bridge_multiau_drain_preserves_pcm_pts() {
        assert_listener_orientation_pull_bridge_multiau_matches_static(true);
    }

    #[test]
    fn listener_orientation_pull_applies_pose_at_next_chunk_boundary() {
        let config = OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: "7.1.4".to_owned(),
            binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let mut session = OpenJocSession::new_with_listener_orientation_pull(config, 128).unwrap();
        let preparer = session.listener_orientation_preparer().unwrap();
        let fixture = synthetic_joc_lifecycle_stream();
        let mut first_end = None;
        let mut receipt_confirmed = false;
        for index in 0..8_usize {
            let pts = i64::try_from(index * 1536).unwrap();
            let start = index * 4096;
            session
                .push_packet(OpenJocPacket {
                    data: &fixture[start..start + 4096],
                    pts_samples: Some(pts),
                    discontinuity: false,
                    preroll: false,
                })
                .unwrap();
            while let Some(frame) = session.receive_binaural_frame().unwrap() {
                if let Some(expected_end) = first_end {
                    if session
                        .last_applied_listener_orientation()
                        .is_some_and(|receipt| receipt.sequence == 1)
                    {
                        let actual_start =
                            frame.pts_samples.expect("synthetic stream has sample PTS");
                        assert_eq!(actual_start, expected_end);
                        receipt_confirmed = true;
                        break;
                    }
                } else {
                    first_end = Some(
                        frame.pts_samples.expect("synthetic stream has sample PTS")
                            + i64::try_from(frame.sample_count)
                                .expect("bounded output frame sample count"),
                    );
                    let angle = 5.0_f64.to_radians();
                    let update = preparer
                        .prepare(
                            ListenerOrientation::new(
                                0.0,
                                0.0,
                                (angle * 0.5).sin(),
                                (angle * 0.5).cos(),
                            )
                            .unwrap(),
                            session.listener_orientation_stream_epoch().unwrap(),
                            1,
                        )
                        .unwrap();
                    let accepted = session.apply_prepared_listener_orientation(update).unwrap();
                    assert_eq!(accepted.accepted_sequence, 1);
                    drop(accepted.retired_kernels);
                }
            }
            if receipt_confirmed {
                break;
            }
        }
        assert!(receipt_confirmed, "pose did not apply on a subsequent pull");
        assert_eq!(
            session
                .last_applied_listener_orientation()
                .map(|receipt| receipt.logical_start_sample),
            first_end.map(|sample| u64::try_from(sample).expect("nonnegative synthetic PTS"))
        );
    }

    #[test]
    fn lazy_pull_bridge_transfers_one_queued_pose_and_fences_reset_epoch() {
        let config = OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: "7.1.4".to_owned(),
            binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let mut decoder = FfmpegDecoder::new_with_listener_orientation_pull(config, 128).unwrap();
        assert!(decoder.session.is_none());
        let preparer = decoder.listener_orientation_preparer().unwrap();
        let first_update = preparer
            .prepare(ListenerOrientation::IDENTITY, 0, 1)
            .unwrap();
        let first = decoder
            .apply_prepared_listener_orientation(first_update)
            .unwrap();
        assert_eq!(first.superseded_sequence, None);
        assert_eq!(
            first.retired_kernels,
            [] as [openjoc_api::PreparedBinauralKernel; 0]
        );
        let yaw = 7.0_f64.to_radians();
        let second_update = preparer
            .prepare(
                ListenerOrientation::new(0.0, 0.0, (yaw * 0.5).sin(), (yaw * 0.5).cos()).unwrap(),
                0,
                2,
            )
            .unwrap();
        let replaced = decoder
            .apply_prepared_listener_orientation(second_update)
            .unwrap();
        assert_eq!(replaced.superseded_sequence, Some(1));
        assert_eq!(replaced.retired_kernels.len(), preparer.source_count());
        drop(replaced.retired_kernels);
        assert_eq!(decoder.pending_listener_orientation_sequence(), Some(2));
        assert!(decoder.session.is_none());

        let fixture = synthetic_joc_lifecycle_stream();
        let mut frame_available = false;
        for index in 0..8_usize {
            let start = index * 4096;
            let data = &fixture[start..start + 4096];
            match decoder
                .send_packet(packet(data, Some(i64::try_from(index * 1536).unwrap())))
                .unwrap()
            {
                BridgeStatus::FrameAvailable => {
                    frame_available = true;
                    break;
                }
                BridgeStatus::NeedMoreInput => {}
                status => panic!("unexpected pull send status: {status:?}"),
            }
        }
        assert!(frame_available);
        assert!(
            decoder.session.is_some(),
            "JOC admission creates the session"
        );
        assert!(
            decoder.output.is_empty(),
            "send does not render a pull chunk"
        );
        assert!(decoder.pending_binaural_input_samples().unwrap() > 0);
        assert_eq!(decoder.pending_listener_orientation_sequence(), Some(2));

        let first_frame = match decoder.receive_frame().unwrap() {
            ReceiveOutcome::Frame(frame) => frame,
            outcome => panic!("expected a pull-rendered frame, got {outcome:?}"),
        };
        assert!(first_frame.nb_samples <= 128);
        assert_eq!(
            decoder
                .last_applied_listener_orientation()
                .map(|receipt| receipt.sequence),
            Some(2)
        );
        assert_eq!(
            decoder
                .last_applied_listener_orientation()
                .map(|receipt| receipt.logical_start_sample),
            first_frame
                .pts
                .map(|pts| u64::try_from(pts).expect("nonnegative fixture PTS"))
        );
        assert_eq!(
            decoder.pending_binaural_input_samples().unwrap(),
            1536 - first_frame.nb_samples
        );

        let stale = preparer
            .prepare(ListenerOrientation::IDENTITY, 0, 3)
            .unwrap();
        decoder.reset();
        assert_eq!(decoder.listener_orientation_stream_epoch(), Some(1));
        assert!(
            decoder.session.is_some(),
            "active pull session resets in place"
        );
        let failure = decoder
            .apply_prepared_listener_orientation(stale)
            .unwrap_err();
        assert!(failure.error.to_string().contains("epoch mismatch"));
    }

    fn active_object_oamd(x: u8, y: u8, z: i8) -> Vec<u8> {
        assert!(x <= 62 && y <= 62 && (-15..=15).contains(&z));
        let positions = [
            (x, y, z),
            (15, 4, 15),
            (47, 5, 12),
            (13, 55, 10),
            (50, 52, 14),
        ];

        let mut body = Bits::default();
        body.push(0, 1); // discard_unknown
        body.push(0, 2); // sample offset
        body.push(
            u64::try_from(positions.len() - 1).expect("OAMD block count"),
            3,
        );
        for factor in [0, 9, 18, 27, 36] {
            body.push(factor, 6);
            body.push(0, 2); // zero ramp
        }
        body.push(1, 1); // no reserved object-element data
        for (block, (x, y, z)) in positions.into_iter().enumerate() {
            body.push(0, 1); // active object
            if block == 0 {
                body.push(0, 2); // 0 dB object gain
                body.push(1, 1); // default priority
            } else {
                body.push(2, 2); // reuse basic information
                body.push(3, 2); // update selected render information
                body.push(8, 4); // position only
                body.push(0, 1); // absolute position
            }
            body.push(u64::from(x), 6);
            body.push(u64::from(y), 6);
            body.push(u64::from(z >= 0), 1);
            body.push(u64::from(z.unsigned_abs()), 4);
            body.push(0, 1); // inside-room distance
            if block == 0 {
                body.push(0, 3); // include horizontal zones
                body.push(1, 1); // include elevation zone
                body.push(0, 2); // point object
                body.push(0, 1); // room anchored
            }
            body.push(0, 1); // channel lock disabled
            body.push(0, 1); // no additional table data
        }
        let body = body.padded_bytes();
        assert_ne!(body, [] as [u8; 0]);
        assert!(body.len() <= 31);

        let mut payload = Bits::default();
        payload.push(0, 2); // syntax version
        payload.push(0, 5); // one object
        payload.push(1, 1); // dynamic-only programme assignment
        payload.push(0, 1); // no LFE object
        payload.push(0, 1); // no alternate object data
        payload.push(1, 4); // one element
        payload.push(1, 4); // object element
        let size_minus_one = body.len() - 1;
        if size_minus_one < 16 {
            payload.push(u64::try_from(size_minus_one).expect("OAMD body size"), 4);
            payload.push(0, 1);
        } else {
            payload.push(0, 4);
            payload.push(1, 1);
            payload.push(
                u64::try_from(size_minus_one - 16).expect("continued OAMD body size"),
                4,
            );
            payload.push(0, 1);
        }
        for byte in body {
            payload.push(u64::from(byte), 8);
        }
        payload.padded_bytes()
    }

    fn synthetic_joc_fingerprint_stream() -> Vec<u8> {
        const POSITIONS: [(u8, u8, i8); 12] = [
            (15, 4, 15),
            (53, 7, 3),
            (4, 11, -12),
            (60, 39, -4),
            (9, 26, 8),
            (42, 61, -9),
            (29, 4, 15),
            (56, 20, 1),
            (14, 47, -15),
            (37, 15, 11),
            (2, 33, -2),
            (48, 52, 6),
        ];
        let mut stream = Vec::with_capacity(POSITIONS.len() * 4096);
        for (index, (x, y, z)) in POSITIONS.into_iter().enumerate() {
            let _index = u8::try_from(index).expect("bounded fingerprint frame index");
            // Each base channel receives a distinct, valid grouped D15
            // exponent path. Every non-zero path returns to exponent zero
            // within one group, so all 24 groups remain in range. With the
            // syntax's enabled zero-BAP dither this yields five distinct,
            // bounded bed excitation time series without private media.
            let exponent_delta_codes = [62, 82, 86, 102, 106];
            let lfe_codes = std::array::from_fn(|block| {
                std::array::from_fn(|group| {
                    u8::try_from((index * 7 + block * 3 + group) % 27)
                        .expect("bounded LFE grouped mantissa code")
                })
            });
            let frame = five_channel_audio_frame_with_exponent_codes(
                &joc_emdf(&active_object_oamd(x, y, z), &one_object_joc()),
                true,
                exponent_delta_codes,
                Some(lfe_codes),
            );
            stream.extend_from_slice(&frame);
        }
        stream
    }

    const SYNTHETIC_JOC_LIFECYCLE_FRAME_COUNT: usize = 128;

    fn synthetic_joc_lifecycle_stream() -> Vec<u8> {
        synthetic_joc_lifecycle_stream_with_count(SYNTHETIC_JOC_LIFECYCLE_FRAME_COUNT)
    }

    fn synthetic_joc_lifecycle_stream_with_count(frame_count: usize) -> Vec<u8> {
        const JOC_SEQUENCE_MAX: usize = 1023;
        const JOC_SEQUENCE_FIRST: usize = 1;
        let mut stream = Vec::with_capacity(frame_count * 4096);
        for index in 0..frame_count {
            let x = u8::try_from((index * 17 + 15) % 63).expect("bounded lifecycle x");
            let y = u8::try_from((index * 29 + 4) % 63).expect("bounded lifecycle y");
            let z = i8::try_from((index * 11) % 31).expect("bounded lifecycle z") - 15;
            let lfe_codes = std::array::from_fn(|block| {
                std::array::from_fn(|group| {
                    u8::try_from((index * 13 + block * 5 + group * 3) % 27)
                        .expect("bounded lifecycle LFE code")
                })
            });
            let sequence_count = u16::try_from(index % JOC_SEQUENCE_MAX + JOC_SEQUENCE_FIRST)
                .expect("JOC lifecycle sequence count wraps from 1023 to 1");
            stream.extend_from_slice(&five_channel_audio_frame_with_exponent_codes(
                &joc_emdf(
                    &active_object_oamd(x, y, z),
                    &one_object_joc_with_sequence(sequence_count),
                ),
                true,
                [62, 82, 86, 102, 106],
                Some(lfe_codes),
            ));
        }
        stream
    }

    fn assert_lifecycle_payload_sequence_contract(frame_count: usize) {
        use openjoc_scene::{JocFrameInput, PayloadDecoder, PayloadDecoderConfig};

        let mut decoder = PayloadDecoder::streaming(PayloadDecoderConfig {
            reference_screen: None,
            oamd: openjoc_oamd::OamdDecoderConfig::default(),
        });
        let downmix = vec![vec![0.0_f64; 1536]; 5];
        let mut callbacks = 0usize;
        for index in 0..frame_count {
            let sequence_count = u16::try_from(index % 1023 + 1).expect("JOC sequence 1..=1023");
            let joc_payload = one_object_joc_with_sequence(sequence_count);
            let parsed = openjoc_joc::parse_joc_payload(&joc_payload).expect("parse lifecycle JOC");
            assert_eq!(parsed.sequence_count, sequence_count);
            let oamd_payload = active_object_oamd(
                u8::try_from((index * 17 + 15) % 63).expect("bounded lifecycle x"),
                u8::try_from((index * 29 + 4) % 63).expect("bounded lifecycle y"),
                i8::try_from((index * 11) % 31).expect("bounded lifecycle z") - 15,
            );
            decoder
                .decode_frame_with(
                    JocFrameInput {
                        sample_rate: SAMPLE_RATE,
                        downmix_pcm: &downmix,
                        base_lfe_pcm: None,
                        joc_payload: &joc_payload,
                        oamd_payload: &oamd_payload,
                        frame_index: u64::try_from(index).expect("bounded frame index"),
                    },
                    |frame| {
                        callbacks += 1;
                        assert_eq!(frame.frame_index, u64::try_from(index).unwrap());
                        assert_eq!(frame.sample_range.start_sample, (index * 1536) as u64);
                        assert_eq!(frame.sample_range.end_sample, ((index + 1) * 1536) as u64);
                        assert!(!frame.decoded.state_reset);
                        assert_ne!(
                            frame.decoded.reconstruction_basis.rows,
                            Vec::<Vec<f64>>::new()
                        );
                        assert!(
                            frame
                                .decoded
                                .reconstruction_basis
                                .rows
                                .iter()
                                .all(|row| row.len() == 1536
                                    && row.iter().all(|value| value.is_finite()))
                        );
                        Ok::<(), openjoc_scene::PayloadDecodeError>(())
                    },
                )
                .expect("decode lifecycle payload frame");
        }
        assert_eq!(callbacks, frame_count);
        decoder
            .finish_streaming()
            .expect("finish lifecycle payload stream");
    }

    fn assert_lifecycle_fixture_streaming_contract(stream: &[u8]) {
        let expected_access_units = stream.len() / 4096;
        assert!(expected_access_units > 0);
        assert_eq!(stream.len(), expected_access_units * 4096);
        assert_lifecycle_payload_sequence_contract(expected_access_units);
        let config = OpenJocConfig {
            render_mode: RenderMode::Stereo,
            speaker_layout: "2.0".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let mut session = OpenJocSession::new(config).expect("lifecycle fixture session");
        let mut metadata_changes = 0_usize;
        let mut excitation_changes = 0_usize;
        let mut sequence_changes = 0_usize;
        let mut sequence_wraps = 0_usize;
        let mut distinct_positions = std::collections::HashSet::new();
        let mut previous_position = None;
        let mut previous_excitation = None;
        let mut previous_sequence = None;
        for index in 0..expected_access_units {
            let position = (
                (index * 17 + 15) % 63,
                (index * 29 + 4) % 63,
                (index * 11) % 31,
            );
            let excitation = (0..18)
                .map(|code| (index * 13 + (code / 3) * 5 + (code % 3) * 3) % 27)
                .collect::<Vec<_>>();
            let sequence = u16::try_from(index % 1023 + 1).expect("JOC sequence 1..=1023");
            distinct_positions.insert(position);
            metadata_changes +=
                usize::from(previous_position.is_some_and(|previous| previous != position));
            excitation_changes += usize::from(
                previous_excitation
                    .as_ref()
                    .is_some_and(|previous| *previous != excitation),
            );
            sequence_changes +=
                usize::from(previous_sequence.is_some_and(|previous| previous != sequence));
            sequence_wraps +=
                usize::from(previous_sequence.is_some_and(|previous| previous > sequence));
            previous_position = Some(position);
            previous_excitation = Some(excitation);
            previous_sequence = Some(sequence);
        }
        eprintln!(
            "lifecycle corpus audit: aus={expected_access_units} metadata_position_changes={metadata_changes} distinct_positions={} excitation_changes={excitation_changes} sequence_changes={sequence_changes} sequence_wraps={sequence_wraps}",
            distinct_positions.len(),
        );
        assert_eq!(metadata_changes, expected_access_units.saturating_sub(1));
        assert_eq!(excitation_changes, expected_access_units.saturating_sub(1));
        assert_eq!(sequence_changes, expected_access_units.saturating_sub(1));
        let expected_samples = expected_access_units * 1536 + FINAL_LINKED_GAIN_LATENCY_SAMPLES;

        for segment_origin in [0_i64, 480_000_i64] {
            let mut output = Vec::new();
            for (index, frame) in stream.chunks_exact(4096).enumerate() {
                session
                    .push_packet(OpenJocPacket {
                        data: frame,
                        pts_samples: Some(
                            segment_origin + i64::try_from(index * 1536).expect("lifecycle PTS"),
                        ),
                        discontinuity: false,
                        preroll: false,
                    })
                    .expect("decode lifecycle fixture access unit");
                while let Some(frame) = session.receive_frame() {
                    output.push(frame);
                }
            }
            session.drain().expect("drain lifecycle fixture");
            while let Some(frame) = session.receive_frame() {
                output.push(frame);
            }

            assert_ne!(output, Vec::new(), "lifecycle fixture produced no PCM");
            assert!(output.iter().all(|frame| {
                frame.sample_rate == SAMPLE_RATE
                    && frame.channel_count == 2
                    && frame.interleaved_f32.len() == frame.sample_count * frame.channel_count
                    && frame.interleaved_f32.iter().all(|value| value.is_finite())
            }));
            assert_eq!(
                output.iter().map(|frame| frame.sample_count).sum::<usize>(),
                expected_samples,
                "continuous lifecycle input must conserve programme samples plus the declared linked-gain tail"
            );
            let mut expected_pts = segment_origin;
            for frame in &output {
                assert_eq!(
                    frame.pts_samples,
                    Some(expected_pts),
                    "lifecycle PCM PTS must be contiguous within a segment"
                );
                expected_pts += i64::try_from(frame.sample_count).expect("bounded PCM frame");
            }
            assert_eq!(
                expected_pts,
                segment_origin + i64::try_from(expected_samples).expect("bounded sample count")
            );
            assert!(session.is_drained());
            assert!(session.receive_frame().is_none());

            session.reset();
        }
    }

    fn decode_policy_channel_fingerprints(
        stream: &[u8],
        render_mode: RenderMode,
        layout: &str,
    ) -> Vec<String> {
        assert_eq!(stream.len() % 4096, 0);
        let config = OpenJocConfig {
            render_mode,
            speaker_layout: layout.to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let mut session = OpenJocSession::new(config).expect("fingerprint fixture policy session");
        let mut channels: Option<Vec<Vec<u8>>> = None;
        for (index, frame) in stream.chunks_exact(4096).enumerate() {
            session
                .push_packet(OpenJocPacket {
                    data: frame,
                    pts_samples: Some(
                        i64::try_from(index * 1536).expect("fingerprint fixture PTS"),
                    ),
                    discontinuity: false,
                    preroll: false,
                })
                .expect("decode fingerprint fixture access unit");
            while let Some(frame) = session.receive_frame() {
                let output = channels.get_or_insert_with(|| vec![Vec::new(); frame.channel_count]);
                assert_eq!(output.len(), frame.channel_count);
                assert_eq!(
                    frame.interleaved_f32.len(),
                    frame.sample_count * frame.channel_count
                );
                for sample in frame.interleaved_f32.chunks_exact(frame.channel_count) {
                    for (channel, value) in sample.iter().enumerate() {
                        assert!(value.is_finite());
                        output[channel].extend_from_slice(&value.to_bits().to_le_bytes());
                    }
                }
            }
        }
        session.drain().expect("drain fingerprint fixture");
        while let Some(frame) = session.receive_frame() {
            let output = channels.get_or_insert_with(|| vec![Vec::new(); frame.channel_count]);
            assert_eq!(output.len(), frame.channel_count);
            for sample in frame.interleaved_f32.chunks_exact(frame.channel_count) {
                for (channel, value) in sample.iter().enumerate() {
                    assert!(value.is_finite());
                    output[channel].extend_from_slice(&value.to_bits().to_le_bytes());
                }
            }
        }
        channels
            .expect("fingerprint fixture must produce PCM")
            .into_iter()
            .map(|bytes| {
                assert_ne!(bytes, [] as [u8; 0]);
                sha256_hex(&bytes)
            })
            .collect()
    }

    fn assert_fingerprint_fixture_distinguishes_every_policy(stream: &[u8]) {
        const POLICIES: [(RenderMode, &str, usize); 7] = [
            (RenderMode::Stereo, "2.0", 2),
            (RenderMode::Speaker, "5.1", 6),
            (RenderMode::Speaker, "7.1", 8),
            (RenderMode::Speaker, "5.1.2", 8),
            (RenderMode::Speaker, "5.1.4", 10),
            (RenderMode::Speaker, "7.1.2", 10),
            (RenderMode::Speaker, "7.1.4", 12),
        ];
        for (mode, layout, channel_count) in POLICIES {
            let first = decode_policy_channel_fingerprints(stream, mode, layout);
            let second = decode_policy_channel_fingerprints(stream, mode, layout);
            assert_eq!(
                first, second,
                "{layout} channel fingerprints must be stable"
            );
            assert_eq!(first.len(), channel_count, "{layout} channel count");
            assert_eq!(
                first.iter().collect::<HashSet<_>>().len(),
                channel_count,
                "{layout} channel fingerprints must be pairwise distinct: {first:?}"
            );
        }
    }

    #[test]
    fn fingerprint_fixture_snr_separates_bed_dither_from_lfe_mantissas() {
        const EXPONENT_CODES: [u8; 5] = [62, 82, 86, 102, 106];

        let parameters = openjoc_eac3::BitAllocationParameters {
            slow_decay_code: 2,
            fast_decay_code: 1,
            slow_gain_code: 1,
            db_per_bit_code: 2,
            floor_code: 7,
        };
        for code in EXPONENT_CODES {
            let exponents = openjoc_eac3::decode_exponents(15, &[code; 24], 1, 73)
                .expect("bed exponent fixture");
            let baps = openjoc_eac3::compute_element_bap(
                &exponents, 0, 73, parameters, 4, 5, 0, 0, None, None,
            )
            .expect("bed BAP fixture");
            assert!(baps.iter().all(|bap| *bap == 0));
        }
        let lfe_baps =
            openjoc_eac3::compute_element_bap(&[0; 7], 0, 7, parameters, 4, 5, 15, 0, None, None)
                .expect("LFE BAP fixture");
        assert_eq!(lfe_baps, [1; 7]);
    }

    #[test]
    fn export_synthetic_joc_fixture_when_requested() {
        let Some(path) = std::env::var_os("OPENJOC_SYNTHETIC_JOC_PATH") else {
            return;
        };
        let frame = synthetic_joc_frame();
        assert_eq!(
            sha256_hex(&frame),
            "54b48754b915cef97c13752de5eace4a219da6599cdfcf26f92b5b6fffc6e3e4",
            "the established single-AU compatibility fixture must remain byte-stable"
        );
        let mut stream = Vec::with_capacity(frame.len() * 8);
        for _ in 0..8 {
            stream.extend_from_slice(&frame);
        }
        std::fs::write(path, stream).expect("write requested synthetic JOC fixture");
    }

    #[test]
    fn export_synthetic_joc_fingerprint_fixture_when_requested() {
        let Some(path) = std::env::var_os("OPENJOC_FINGERPRINT_JOC_PATH") else {
            return;
        };
        let stream = synthetic_joc_fingerprint_stream();
        assert_fingerprint_fixture_distinguishes_every_policy(&stream);
        std::fs::write(path, stream).expect("write requested fingerprint JOC fixture");
    }

    #[test]
    fn export_synthetic_joc_lifecycle_fixture_when_requested() {
        let Some(path) = std::env::var_os("OPENJOC_LIFECYCLE_JOC_PATH") else {
            return;
        };
        let frame_count = std::env::var("OPENJOC_LIFECYCLE_JOC_FRAME_COUNT")
            .ok()
            .map_or(Ok(SYNTHETIC_JOC_LIFECYCLE_FRAME_COUNT), |value| {
                value.parse::<usize>()
            })
            .expect("OPENJOC_LIFECYCLE_JOC_FRAME_COUNT must be an integer");
        assert!(
            frame_count > 0,
            "lifecycle fixture must contain access units"
        );
        let stream = synthetic_joc_lifecycle_stream_with_count(frame_count);
        assert_lifecycle_fixture_streaming_contract(&stream);
        std::fs::write(path, stream).expect("write requested lifecycle JOC fixture");
    }

    #[test]
    fn export_synthetic_legacy_core_joc_fixture_when_requested() {
        let Some(path) = std::env::var_os("OPENJOC_LEGACY_CORE_JOC_PATH") else {
            return;
        };
        let mut stream = Vec::with_capacity(8 * MAX_ACCESS_UNIT_BYTES);
        for sequence in 1..=8_u16 {
            let access_unit = standard_legacy_flat7x_access_unit(sequence);
            assert_eq!(
                classify_complete_access_unit(&access_unit),
                JocClassification::ConfirmedJoc,
                "legacy-core fixture access unit must remain positively classified"
            );
            stream.extend_from_slice(&access_unit);
        }
        std::fs::write(path, stream).expect("write requested legacy-core JOC fixture");
    }

    #[test]
    fn export_synthetic_ordinary_eac3_fixture_when_requested() {
        let Some(path) = std::env::var_os("OPENJOC_SYNTHETIC_ORDINARY_EAC3_PATH") else {
            return;
        };
        let frame =
            five_channel_audio_frame_with_exponent_codes(&[], false, [62, 63, 64, 65, 66], None);
        let mut stream = Vec::with_capacity(frame.len() * 128);
        for _ in 0..128 {
            stream.extend_from_slice(&frame);
        }
        std::fs::write(path, stream).expect("write requested synthetic ordinary E-AC-3 fixture");
    }

    fn huffman_codeword_for(nodes: &[[i16; 2]], wanted: u16) -> Vec<bool> {
        fn visit(nodes: &[[i16; 2]], node: usize, wanted: u16, path: &mut Vec<bool>) -> bool {
            for branch in 0..2 {
                path.push(branch != 0);
                let child = nodes[node][branch];
                if child > 0 {
                    if visit(
                        nodes,
                        usize::try_from(child).expect("Huffman node"),
                        wanted,
                        path,
                    ) {
                        return true;
                    }
                } else if u16::try_from(-i32::from(child) - 1) == Ok(wanted) {
                    return true;
                }
                path.pop();
            }
            false
        }
        let mut path = Vec::new();
        assert!(visit(nodes, 0, wanted, &mut path));
        path
    }

    fn one_object_joc_with_sequence(sequence_count: u16) -> Vec<u8> {
        assert!(sequence_count <= 1023);
        let mut bits = Vec::new();
        for (value, width) in [
            (0, 3),
            (0, 6),
            (0, 3),
            (2, 3),
            (17, 5),
            (u64::from(sequence_count), 10),
        ] {
            push(&mut bits, value, width);
        }
        push(&mut bits, 1, 1);
        push(&mut bits, 0, 3);
        push(&mut bits, 0, 1);
        push(&mut bits, 0, 1);
        push(&mut bits, 0, 1);
        push(&mut bits, 0, 1);
        let codeword = huffman_codeword_for(openjoc_joc::all_huffman_tables()[0].nodes, 48);
        for _ in 0..5 {
            bits.extend_from_slice(&codeword);
        }
        pack(bits)
    }

    fn one_object_joc() -> Vec<u8> {
        one_object_joc_with_sequence(42)
    }

    fn fifteen_object_flat7x_joc_with_sequence(sequence_count: u16) -> Vec<u8> {
        assert!(sequence_count <= 1023);
        let mut bits = Vec::new();
        for (value, width) in [
            (1, 3), // flat 7.X downmix index
            (14, 6),
            (0, 3),
            (2, 3),
            (17, 5),
            (u64::from(sequence_count), 10),
        ] {
            push(&mut bits, value, width);
        }
        for _ in 0..15 {
            push(&mut bits, 1, 1); // present
            push(&mut bits, 0, 3); // one parameter band
            push(&mut bits, 1, 1); // sparse vector
            push(&mut bits, 0, 1); // coarse quantization
            push(&mut bits, 0, 1); // smooth
            push(&mut bits, 0, 1); // one data point
        }
        let table = openjoc_joc::all_huffman_tables()[2];
        let zero = huffman_codeword_for(table.nodes, 48);
        let positive = huffman_codeword_for(table.nodes, 95);
        for object in 0..15 {
            let initial_channel = if object == 0 {
                5
            } else if object == 1 {
                6
            } else {
                0
            };
            push(&mut bits, initial_channel, 3);
            bits.extend_from_slice(if object < 2 { &positive } else { &zero });
        }
        pack(bits)
    }

    fn fifteen_object_idx234_joc_with_sequence(downmix_index: u8, sequence_count: u16) -> Vec<u8> {
        assert!((2..=4).contains(&downmix_index));
        assert!(sequence_count <= 1023);
        let channel_count = if downmix_index == 3 { 5 } else { 7 };
        let mut bits = Vec::new();
        for (value, width) in [
            (u64::from(downmix_index), 3),
            (14, 6),
            (0, 3),
            (2, 3),
            (17, 5),
            (u64::from(sequence_count), 10),
        ] {
            push(&mut bits, value, width);
        }
        for _ in 0..15 {
            push(&mut bits, 1, 1); // present
            push(&mut bits, 3, 3); // seven parameter bands
            push(&mut bits, 1, 1); // sparse vector
            push(&mut bits, 0, 1); // coarse quantization
            push(&mut bits, 0, 1); // smooth
            push(&mut bits, 0, 1); // one data point
        }

        let tables = openjoc_joc::all_huffman_tables();
        let position_table = tables[4 + usize::from(channel_count == 7)];
        let coefficient = huffman_codeword_for(tables[2].nodes, 95);
        for _ in 0..15 {
            push(&mut bits, 0, 3); // initial channel
            let mut previous_raw = 0_u8;
            for band in 1..7_u8 {
                let raw = if band < channel_count {
                    (band + channel_count - previous_raw) % channel_count
                } else {
                    0
                };
                bits.extend_from_slice(&huffman_codeword_for(position_table.nodes, u16::from(raw)));
                previous_raw = raw;
            }
            for _ in 0..7 {
                bits.extend_from_slice(&coefficient);
            }
        }
        pack(bits)
    }

    fn standard_idx234_access_unit(downmix_index: u8, sequence_count: u16) -> Vec<u8> {
        let joc = fifteen_object_idx234_joc_with_sequence(downmix_index, sequence_count);
        let emdf = joc_emdf(&common_profile_oamd(), &joc);
        let channel_map = if downmix_index == 3 { 0xc000 } else { 0x0010 };
        [
            five_channel_audio_frame_with_exponent_codes(
                &[],
                false,
                [62, 82, 86, 102, 106],
                Some([[0, 1, 2]; 6]),
            ),
            two_channel_dependent_audio_frame_with(Some(&emdf), 0, channel_map),
        ]
        .concat()
    }

    fn standard_flat7x_access_unit(sequence_count: u16) -> Vec<u8> {
        let emdf = joc_emdf(
            &common_profile_oamd(),
            &fifteen_object_flat7x_joc_with_sequence(sequence_count),
        );
        [
            five_channel_audio_frame_with_exponent_codes(
                &[],
                false,
                [62, 82, 86, 102, 106],
                Some([[0, 1, 2]; 6]),
            ),
            two_channel_dependent_audio_frame(&emdf),
        ]
        .concat()
    }

    fn crc16_update(mut register: u16, input: bool) -> u16 {
        let feedback = ((register >> 15) != 0) ^ input;
        register <<= 1;
        if feedback {
            register ^= 0x8005;
        }
        register
    }

    fn crc16(bytes: &[u8]) -> u16 {
        bytes.iter().fold(0_u16, |mut register, byte| {
            for shift in (0..8).rev() {
                register = crc16_update(register, byte & (1 << shift) != 0);
            }
            register
        })
    }

    fn crc16_reverse(register: u16, input: bool) -> u16 {
        for top in [false, true] {
            let feedback = top ^ input;
            let shifted = register ^ if feedback { 0x8005 } else { 0 };
            if shifted & 1 == 0 {
                let previous = (shifted >> 1) | (u16::from(top) << 15);
                if crc16_update(previous, input) == register {
                    return previous;
                }
            }
        }
        panic!("CRC reverse transition");
    }

    fn two_bytes_for_crc_target(target: u16) -> [u8; 2] {
        (0..=u16::MAX)
            .map(u16::to_be_bytes)
            .find(|bytes| crc16(bytes) == target)
            .expect("CRC preimage")
    }

    fn finalize_ac3_crc(frame: &mut [u8]) {
        let five_eighth_bytes = (((frame.len() / 2) >> 1) + ((frame.len() / 2) >> 3)) * 2;
        let required =
            frame[4..five_eighth_bytes]
                .iter()
                .rev()
                .fold(0_u16, |mut register, byte| {
                    for shift in 0..8 {
                        register = crc16_reverse(register, byte & (1 << shift) != 0);
                    }
                    register
                });
        frame[2..4].copy_from_slice(&two_bytes_for_crc_target(required));
        let end = frame.len();
        frame[end - 2] = 0;
        frame[end - 1] = 0;
        let prefix_state = frame[2..end - 2].iter().fold(0_u16, |mut register, byte| {
            for shift in (0..8).rev() {
                register = crc16_update(register, byte & (1 << shift) != 0);
            }
            register
        });
        let crc2 = (0..=u16::MAX)
            .find(|value| {
                value
                    .to_be_bytes()
                    .iter()
                    .fold(prefix_state, |mut register, byte| {
                        for shift in (0..8).rev() {
                            register = crc16_update(register, byte & (1 << shift) != 0);
                        }
                        register
                    })
                    == 0
            })
            .expect("CRC2 preimage");
        frame[end - 2..].copy_from_slice(&crc2.to_be_bytes());
    }

    fn legacy_ac3_core_frame() -> Vec<u8> {
        const SIZE: usize = 2560;
        let mut bits = Bits::default();
        for (value, width) in [
            (0x0b77, 16),
            (0, 16),
            (0, 2),
            (36, 6),
            (8, 5),
            (0, 3),
            (7, 3),
            (0, 2),
            (0, 2),
            (1, 1),
            (31, 5),
            (0, 1),
            (0, 1),
            (0, 1),
            (0, 1),
            (1, 1),
            (0, 1),
            (0, 1),
            (0, 1),
        ] {
            bits.push(value, width);
        }
        for block in 0..6 {
            for _ in 0..5 {
                bits.push(0, 1);
            }
            for _ in 0..5 {
                bits.push(1, 1);
            }
            bits.push(0, 1);
            bits.push(u64::from(block == 0), 1);
            if block == 0 {
                bits.push(0, 1);
            }
            for _ in 0..5 {
                bits.push(u64::from(block == 0), 2);
            }
            bits.push(u64::from(block == 0), 1);
            if block == 0 {
                for _ in 0..5 {
                    bits.push(0, 6);
                }
                for code in [62_u8, 82, 86, 102, 106] {
                    bits.push(15, 4);
                    for _ in 0..24 {
                        bits.push(u64::from(code), 7);
                    }
                    bits.push(0, 2);
                }
                bits.push(0, 4);
                bits.push(62, 7);
                bits.push(62, 7);
            }
            bits.push(u64::from(block == 0), 1);
            if block == 0 {
                for (value, width) in [(2, 2), (1, 2), (1, 2), (2, 2), (7, 3)] {
                    bits.push(value, width);
                }
            }
            bits.push(u64::from(block == 0), 1);
            if block == 0 {
                bits.push(5, 6);
                for _ in 0..5 {
                    bits.push(0, 4);
                    bits.push(4, 3);
                }
                bits.push(15, 4);
                bits.push(4, 3);
            }
            bits.push(0, 1);
            bits.push(0, 1);
            for group in 0..3 {
                bits.push(u64::try_from((block * 3 + group) % 27).unwrap(), 5);
            }
        }
        let mut frame = bits.bytes(SIZE);
        finalize_ac3_crc(&mut frame);
        frame
    }

    fn standard_legacy_flat7x_access_unit(sequence_count: u16) -> Vec<u8> {
        let emdf = joc_emdf(
            &common_profile_oamd(),
            &fifteen_object_flat7x_joc_with_sequence(sequence_count),
        );
        [
            legacy_ac3_core_frame(),
            two_channel_dependent_audio_frame(&emdf),
        ]
        .concat()
    }

    fn standard_general_multi_dependent_access_unit(sequence_count: u16) -> Vec<u8> {
        let emdf = joc_emdf(
            &common_profile_oamd(),
            &fifteen_object_flat7x_joc_with_sequence(sequence_count),
        );
        [
            five_channel_audio_frame_with_exponent_codes(
                &[],
                false,
                [62, 82, 86, 102, 106],
                Some([[0, 1, 2]; 6]),
            ),
            two_channel_dependent_audio_frame_with(None, 0, 0xc000),
            two_channel_dependent_audio_frame_with(None, 1, 0x3000),
            two_channel_dependent_audio_frame_with(Some(&emdf), 2, 0x0200),
        ]
        .concat()
    }

    fn ordinary_eac3_frame() -> Vec<u8> {
        five_channel_audio_frame(&[], false)
    }

    fn packet(data: &[u8], pts: Option<i64>) -> PacketRef<'_> {
        PacketRef {
            data,
            pts,
            dts: pts,
            duration: Some(1536),
            time_base: Rational::SAMPLE_TIME_BASE,
            stream_index: 0,
            discontinuity: false,
            preroll: false,
        }
    }

    fn indexed_syncframe(stream_type: u8, size: usize) -> Vec<u8> {
        let mut bytes = vec![0_u8; size];
        let mut cursor = 0;
        for (value, width) in [
            (0x0b77_u64, 16_usize),
            (u64::from(stream_type), 2),
            (0, 3),
            (u64::try_from(size / 2 - 1).expect("frame words"), 11),
            (0, 2),
            (3, 2),
            (2, 3),
            (0, 1),
            (16, 5),
        ] {
            for shift in (0..width).rev() {
                if value & (1_u64 << shift) != 0 {
                    bytes[cursor / 8] |= 0x80 >> (cursor % 8);
                }
                cursor += 1;
            }
        }
        bytes
    }

    fn collect_wrapper(
        config: OpenJocConfig,
        first: &[u8],
        second: &[u8],
    ) -> (FfmpegDecoder, Vec<FfmpegFrame>) {
        let mut decoder = FfmpegDecoder::new(config).expect("wrapper");
        let split = first.len() / 3;
        assert_eq!(
            decoder
                .send_packet(packet(&first[..split], Some(0)))
                .expect("first fragment"),
            BridgeStatus::NeedMoreInput
        );
        assert_eq!(
            decoder
                .send_packet(packet(&first[split..], None))
                .expect("second fragment"),
            BridgeStatus::NeedMoreInput
        );
        assert!(matches!(
            decoder
                .send_packet(packet(second, Some(1536)))
                .expect("grouped boundary"),
            BridgeStatus::NeedMoreInput | BridgeStatus::FrameAvailable
        ));
        let mut output = Vec::new();
        loop {
            match decoder.receive_frame().expect("receive before drain") {
                ReceiveOutcome::Frame(frame) => output.push(frame),
                ReceiveOutcome::NeedMoreInput => break,
                other => panic!("unexpected receive state {other:?}"),
            }
        }
        let _ = decoder.drain().expect("request drain");
        loop {
            match decoder.receive_frame().expect("receive drain") {
                ReceiveOutcome::Frame(frame) => output.push(frame),
                ReceiveOutcome::EndOfStream => break,
                ReceiveOutcome::NeedMoreInput => {}
                ReceiveOutcome::NotJoc => panic!("synthetic fixture classified non-JOC"),
            }
        }
        (decoder, output)
    }

    fn collect_direct(config: OpenJocConfig, first: &[u8], second: &[u8]) -> Vec<OpenJocPcmFrame> {
        let mut session = OpenJocSession::new(config).expect("direct session");
        let mut output = Vec::new();
        for (index, data) in [first, second].into_iter().enumerate() {
            session
                .push_packet(OpenJocPacket {
                    data,
                    pts_samples: Some(i64::try_from(index * 1536).expect("PTS")),
                    discontinuity: false,
                    preroll: false,
                })
                .expect("direct push");
            while let Some(frame) = session.receive_frame() {
                output.push(frame);
            }
        }
        let _ = session.drain().expect("direct drain");
        while let Some(frame) = session.receive_frame() {
            output.push(frame);
        }
        output
    }

    fn wrapper_in_openjoc_order(frames: &[FfmpegFrame]) -> Vec<(Option<i64>, Vec<f32>)> {
        frames
            .iter()
            .map(|frame| {
                let inverse = frame
                    .channel_layout
                    .inverse_permutation()
                    .expect("inverse permutation");
                let channels = inverse.len();
                let mut pcm = Vec::with_capacity(frame.interleaved_f32.len());
                for sample in 0..frame.nb_samples {
                    let base = sample * channels;
                    for &output_channel in &inverse {
                        pcm.push(frame.interleaved_f32[base + output_channel]);
                    }
                }
                (frame.pts, pcm)
            })
            .collect()
    }

    #[test]
    fn rational_timestamp_conversion_is_exact_and_drift_free() {
        for (time_base, step) in [
            (Rational::new(1, 48_000), 1536_i64),
            (Rational::new(1, 90_000), 2880),
            (Rational::new(1, 1000), 32),
            (Rational::new(1001, 30_000), 960),
        ] {
            for index in [0_i64, 1, 10, 10_000, 1_000_000] {
                let timestamp = index * step;
                let converted = rescale_q_checked(timestamp, time_base, Rational::SAMPLE_TIME_BASE)
                    .expect("rescale");
                let expected = rescale_q_checked(timestamp, time_base, Rational::SAMPLE_TIME_BASE)
                    .expect("independent rescale");
                assert_eq!(converted, expected);
                if time_base != Rational::new(1001, 30_000) {
                    assert_eq!(converted, index * 1536);
                }
            }
        }
        assert_eq!(
            rescale_q_checked(-2880, Rational::new(1, 90_000), Rational::SAMPLE_TIME_BASE)
                .expect("negative rescale"),
            -1536
        );
        assert!(
            rescale_q_checked(
                AV_NOPTS_VALUE,
                Rational::new(1, 90_000),
                Rational::SAMPLE_TIME_BASE
            )
            .is_err()
        );

        let mut maximum = indexed_syncframe(0, 16);
        for dependent_id in 0..openjoc_eac3::GENERAL_MAX_DEPENDENT_SUBSTREAMS {
            let mut dependent = indexed_syncframe(1, 16);
            dependent[2] =
                (dependent[2] & 0xc7) | (u8::try_from(dependent_id).expect("dependent ID") << 3);
            maximum.extend_from_slice(&dependent);
        }
        assert!(matches!(
            parse_access_unit(&maximum, false).expect("maximum AU waits for boundary"),
            AccessUnitParse::NeedMore
        ));
        assert_eq!(
            parse_access_unit(&maximum, true).expect("maximum AU at EOF"),
            AccessUnitParse::Complete((1 + openjoc_eac3::GENERAL_MAX_DEPENDENT_SUBSTREAMS) * 16,)
        );
        let mut over_limit = maximum;
        over_limit.push(0);
        assert!(parse_access_unit(&over_limit, true).is_err());
    }

    #[test]
    fn assembler_handles_independent_dependent_fragmentation_and_grouping() {
        let independent = indexed_syncframe(0, 16);
        let dependent = indexed_syncframe(1, 16);
        let next = indexed_syncframe(0, 16);
        assert!(matches!(
            parse_access_unit(&independent, false).expect("pending independent"),
            AccessUnitParse::NeedMore
        ));
        assert!(matches!(
            parse_access_unit(&[independent.clone(), dependent.clone()].concat(), false)
                .expect("I0 plus D0"),
            AccessUnitParse::NeedMore
        ));
        assert!(matches!(
            parse_access_unit(&[independent, dependent, next].concat(), false)
                .expect("next AU proves boundary"),
            AccessUnitParse::Complete(32)
        ));
        assert!(
            parse_access_unit(
                &[
                    indexed_syncframe(0, 16),
                    indexed_syncframe(1, 16)[..4].to_vec()
                ]
                .concat(),
                true
            )
            .is_err()
        );
    }

    #[test]
    fn every_public_layout_has_exact_semantic_roundtrip() {
        for name in openjoc_scene::SPEAKER_LAYOUT_PRESET_NAMES {
            let decoder = FfmpegDecoder::new(OpenJocConfig {
                render_mode: RenderMode::Speaker,
                speaker_layout: name.to_owned(),
                ..OpenJocConfig::default()
            })
            .expect("layout wrapper");
            let layout = decoder.channel_layout();
            assert_eq!(layout.openjoc_order.len(), layout.ffmpeg_order.len());
            let inverse = layout.inverse_permutation().expect("semantic inverse");
            for (input, &output) in inverse.iter().enumerate() {
                assert_eq!(layout.permutation[output], input);
                assert_eq!(
                    ffmpeg_channel_for_label(&layout.openjoc_order[input]).expect("mapped channel"),
                    layout.ffmpeg_order[output]
                );
            }
        }
        let binaural = FfmpegDecoder::new(OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: "7.1.4".to_owned(),
            binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
            ..OpenJocConfig::default()
        })
        .expect("binaural wrapper");
        assert_eq!(binaural.channel_layout().ffmpeg_order, ["BIL", "BIR"]);
        assert_eq!(
            binaural.channel_layout().standard_layout.as_deref(),
            Some("binaural")
        );
    }

    #[test]
    fn binaural_stream_configuration_preflights_semantically_invalid_sofa() {
        let error = FfmpegDecoder::new(OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: "7.1.4".to_owned(),
            binaural: Some(BinauralConfig::from_sofa_bytes(
                b"not SOFA".to_vec(),
                "7.1.4",
                openjoc_api::BinauralLfePolicy::Exclude,
            )),
            ..OpenJocConfig::default()
        })
        .expect_err("invalid binaural SOFA must fail during stream creation");
        assert_eq!(error.kind, BridgeErrorKind::InvalidConfig);
        assert!(error.message.contains("unsupported SOFA container"));
    }

    #[test]
    fn twenty_two_two_uses_verified_ffmpeg_native_order() {
        let decoder = FfmpegDecoder::new(OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "22.2".to_owned(),
            ..OpenJocConfig::default()
        })
        .expect("22.2 wrapper");
        assert_eq!(
            decoder.channel_layout().permutation,
            [
                0, 1, 2, 3, 4, 5, 6, 7, 8, 10, 11, 15, 12, 14, 13, 16, 20, 17, 9, 18, 19, 21, 22,
                23
            ]
        );
        assert_eq!(
            decoder.channel_layout().standard_layout.as_deref(),
            Some("22.2")
        );
    }

    #[test]
    fn admission_distinguishes_joc_ordinary_and_invalid_data() {
        let joc = synthetic_joc_frame();
        let ordinary = ordinary_eac3_frame();
        assert_eq!(
            classify_complete_access_unit(&joc),
            JocClassification::ConfirmedJoc
        );
        assert_eq!(
            classify_complete_access_unit(&ordinary),
            JocClassification::ConfirmedNonJoc
        );
        let mut ordinary_decoder = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        assert_eq!(
            ordinary_decoder.send_packet(packet(&ordinary, Some(0))),
            Ok(BridgeStatus::NeedMoreInput)
        );
        assert_eq!(ordinary_decoder.drain(), Ok(BridgeStatus::NotJoc));
        assert_eq!(
            classify_complete_access_unit(&[0xde, 0xad, 0xbe, 0xef]),
            JocClassification::InvalidOrUnsupported
        );

        let mut classifier = JocClassifier::new();
        let mut result = JocClassification::Unknown;
        for chunk in joc.chunks(5) {
            result = classifier.send_chunk(chunk).expect("classify JOC chunk");
            if result != JocClassification::Unknown {
                break;
            }
        }
        if result == JocClassification::Unknown {
            result = classifier.finish().expect("finish JOC classification");
        }
        assert_eq!(result, JocClassification::ConfirmedJoc);
        assert_eq!(classifier.inspected_bytes(), joc.len());

        let mut classifier = JocClassifier::new();
        assert_eq!(
            classifier
                .send_chunk(&ordinary)
                .expect("classify ordinary chunk"),
            JocClassification::Unknown
        );
        assert_eq!(
            classifier.finish().expect("finish ordinary classification"),
            JocClassification::ConfirmedNonJoc
        );
        assert_eq!(classifier.staged_bytes(), 0);

        let mut decoder = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        assert_eq!(
            decoder.send_packet(packet(&ordinary, Some(0))),
            Ok(BridgeStatus::NeedMoreInput)
        );
        assert_eq!(decoder.drain(), Ok(BridgeStatus::NotJoc));
        assert_eq!(decoder.classification(), JocClassification::ConfirmedNonJoc);
        assert!(decoder.session.is_none());
        assert!(decoder.output.is_empty());
    }

    #[test]
    fn annex_j_legacy_core_d0_fixture_is_streaming_confirmed_joc() {
        let access_unit = standard_legacy_flat7x_access_unit(1);
        assert_eq!(
            classify_complete_access_unit(&access_unit),
            JocClassification::ConfirmedJoc
        );
        let mut classifier = JocClassifier::new();
        let pending = classifier
            .send_chunk(&access_unit)
            .expect("streaming mixed-carriage classification");
        assert_eq!(pending, JocClassification::Unknown);
        let classification = classifier
            .finish()
            .expect("finish mixed-carriage classification");
        assert_eq!(classification, JocClassification::ConfirmedJoc);

        let mut bsid6 = standard_legacy_flat7x_access_unit(1);
        for bit in 40..45 {
            bsid6[bit / 8] &= !(0x80 >> (bit % 8));
        }
        bsid6[42 / 8] |= 0x80 >> (42 % 8);
        bsid6[43 / 8] |= 0x80 >> (43 % 8);
        let core_size = legacy_ac3_core_frame().len();
        finalize_ac3_crc(&mut bsid6[..core_size]);
        assert_eq!(
            classify_complete_access_unit(&bsid6),
            JocClassification::ConfirmedJoc
        );
    }

    #[test]
    fn general_multi_dependent_fixture_decodes_all_dependents_and_reconstructs() {
        let access_unit = standard_general_multi_dependent_access_unit(1);
        assert_eq!(
            classify_complete_access_unit(&access_unit),
            JocClassification::ConfirmedJoc
        );
        let mut classifier = JocClassifier::new();
        for chunk in access_unit.chunks(1) {
            assert_eq!(
                classifier
                    .send_chunk(chunk)
                    .expect("one-byte classifier chunk"),
                JocClassification::Unknown
            );
        }
        assert_eq!(
            classifier
                .finish()
                .expect("finish one-byte classifier chunks"),
            JocClassification::ConfirmedJoc
        );
        let frames = openjoc_eac3::index_syncframes(&access_unit).expect("multi index");
        let unit = openjoc_eac3::group_access_units(&frames).expect("multi grouping")[0];
        assert_eq!(unit.frame_count, 4);
        let dither_values = vec![0.5; 4096];
        let planes = openjoc_eac3::JocAccessUnitPcmDecoder::new()
            .decode_pcm_planes_with_policy(
                &access_unit,
                &frames,
                unit,
                &dither_values,
                openjoc_eac3::InternalBasePolicy::CodecCore,
            )
            .expect("decode all dependent PCM");
        let pcm = &planes.joc_input_pcm;
        assert_eq!(
            pcm.channel_locations,
            vec![
                openjoc_eac3::ChannelLocation::Left,
                openjoc_eac3::ChannelLocation::Right,
                openjoc_eac3::ChannelLocation::Centre,
                openjoc_eac3::ChannelLocation::LeftSurround,
                openjoc_eac3::ChannelLocation::RightSurround,
                openjoc_eac3::ChannelLocation::LeftBack,
                openjoc_eac3::ChannelLocation::RightBack,
            ]
        );
        let metadata = openjoc_eac3::extract_joc_access_unit_for_profile(
            &access_unit,
            &frames,
            unit,
            openjoc_emdf::JocValidationProfile::EtsiStrict,
        )
        .expect("multi JOC extraction")
        .expect("multi JOC metadata");
        assert_eq!(metadata.carrier_frame, 3);
        let mut payload =
            openjoc_scene::PayloadDecoder::streaming(openjoc_scene::PayloadDecoderConfig {
                reference_screen: None,
                oamd: openjoc_oamd::OamdDecoderConfig::default(),
            });
        let decoded = payload
            .decode_frame(openjoc_scene::JocFrameInput {
                sample_rate: unit.sample_rate,
                downmix_pcm: &pcm.channels,
                base_lfe_pcm: planes.compatibility_pcm.lfe.as_deref(),
                joc_payload: &metadata.joc,
                oamd_payload: &metadata.oamd,
                frame_index: 0,
            })
            .expect("reconstruct multi-dependent JOC input");
        assert_eq!(decoded.decoded.reconstruction_basis.rows.len(), 15);
    }

    #[test]
    fn general_multi_dependent_speaker_51_renders_rear_pair() {
        let mut session = OpenJocSession::new(OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "5.1".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        })
        .expect("General multi-dependent narrow-layout session");
        let access_unit = standard_general_multi_dependent_access_unit(1);
        assert_eq!(
            session
                .push_packet(OpenJocPacket {
                    data: &access_unit,
                    pts_samples: Some(0),
                    discontinuity: false,
                    preroll: false,
                })
                .expect("multi-dependent AU is decoded before timeline release"),
            openjoc_api::OpenJocStatus::NeedMoreInput
        );
        session
            .drain()
            .expect("downmix rear carriers to the 5.1 layout");
        assert!(session.receive_frame().is_some());
    }

    #[test]
    fn annex_j_fixture_proves_dual_planes_idx1_seven_inputs_and_oamd_binding() {
        let access_unit = standard_legacy_flat7x_access_unit(1);
        let frames = openjoc_eac3::index_syncframes(&access_unit).expect("mixed index");
        let unit = openjoc_eac3::group_access_units(&frames).expect("mixed grouping")[0];
        let mut audio = openjoc_eac3::JocAccessUnitPcmDecoder::new();
        let planes = audio
            .decode_pcm_planes_with_policy(
                &access_unit,
                &frames,
                unit,
                &vec![0.25; 32_768],
                openjoc_eac3::InternalBasePolicy::CodecCore,
            )
            .expect("native mixed PCM");
        assert_eq!(planes.compatibility_pcm.channels.len(), 5);
        assert_eq!(planes.joc_input_pcm.channels.len(), 7);
        assert!(planes.joc_input_pcm.is_standard_flat7x_joc_input(1));
        assert_ne!(
            planes.compatibility_pcm.channels[0].as_ptr(),
            planes.joc_input_pcm.channels[0].as_ptr()
        );

        let metadata = openjoc_eac3::extract_joc_access_unit_for_profile(
            &access_unit,
            &frames,
            unit,
            openjoc_emdf::JocValidationProfile::EtsiStrict,
        )
        .expect("mixed JOC extraction")
        .expect("mixed JOC metadata");
        let joc = openjoc_joc::parse_joc_payload(&metadata.joc).expect("idx1 payload");
        assert_eq!(joc.header.downmix_index, 1);
        assert_eq!(joc.header.channel_count, 7);
        let mut payload =
            openjoc_scene::PayloadDecoder::streaming(openjoc_scene::PayloadDecoderConfig {
                reference_screen: None,
                oamd: openjoc_oamd::OamdDecoderConfig::default(),
            });
        let decoded = payload
            .decode_frame(openjoc_scene::JocFrameInput {
                sample_rate: unit.sample_rate,
                downmix_pcm: &planes.joc_input_pcm.channels,
                base_lfe_pcm: planes.compatibility_pcm.lfe.as_deref(),
                joc_payload: &metadata.joc,
                oamd_payload: &metadata.oamd,
                frame_index: 0,
            })
            .expect("legacy-core seven-input reconstruction");
        assert_eq!(decoded.decoded.reconstruction_basis.rows.len(), 15);
        assert!(decoded.admitted_decoded_joc_binding().is_some());
        assert!(decoded.decoded.stages[0].as_ref().unwrap().quantized[0][5][0] > 48);
        assert!(decoded.decoded.stages[1].as_ref().unwrap().quantized[0][6][0] > 48);
        assert!(
            decoded
                .decoded
                .reconstruction_basis
                .rows
                .iter()
                .flatten()
                .all(|sample| sample.is_finite())
        );
    }

    #[test]
    fn synthetic_idx234_carriage_closes_topology_binding_and_speaker_rendering() {
        for downmix_index in [2, 3, 4] {
            let access_unit = standard_idx234_access_unit(downmix_index, 1);
            assert_eq!(
                classify_complete_access_unit(&access_unit),
                JocClassification::ConfirmedJoc,
                "idx {downmix_index} synthetic carriage must be admitted"
            );
            let frames = openjoc_eac3::index_syncframes(&access_unit).expect("idx234 index");
            let unit = openjoc_eac3::group_access_units(&frames).expect("idx234 grouping")[0];
            let mut audio = openjoc_eac3::JocAccessUnitPcmDecoder::new();
            let planes = audio
                .decode_pcm_planes_with_policy(
                    &access_unit,
                    &frames,
                    unit,
                    &vec![0.25; 32_768],
                    openjoc_eac3::InternalBasePolicy::CodecCore,
                )
                .expect("idx234 synthetic PCM");
            let expected_locations = if downmix_index == 3 {
                vec![
                    openjoc_eac3::ChannelLocation::Left,
                    openjoc_eac3::ChannelLocation::Right,
                    openjoc_eac3::ChannelLocation::Centre,
                    openjoc_eac3::ChannelLocation::LeftSurround,
                    openjoc_eac3::ChannelLocation::RightSurround,
                ]
            } else {
                vec![
                    openjoc_eac3::ChannelLocation::Left,
                    openjoc_eac3::ChannelLocation::Right,
                    openjoc_eac3::ChannelLocation::Centre,
                    openjoc_eac3::ChannelLocation::LeftSurround,
                    openjoc_eac3::ChannelLocation::RightSurround,
                    openjoc_eac3::ChannelLocation::TopFrontLeft,
                    openjoc_eac3::ChannelLocation::TopFrontRight,
                ]
            };
            assert_eq!(planes.compatibility_pcm.channels.len(), 5);
            assert_eq!(
                planes.compatibility_pcm.lfe.as_ref().map(Vec::len),
                Some(1536)
            );
            assert_eq!(planes.joc_input_pcm.channel_locations, expected_locations);
            assert_eq!(
                planes.joc_input_pcm.channels.len(),
                if downmix_index == 3 { 5 } else { 7 }
            );
            assert!(planes.joc_input_pcm.lfe.is_some());
            planes
                .joc_input_pcm
                .validate_joc_topology()
                .expect("Table 47 topology");
            planes
                .joc_input_pcm
                .validate_joc_downmix_topology(downmix_index)
                .expect("exact Table 47 index binding");

            let metadata = openjoc_eac3::extract_joc_access_unit_for_profile(
                &access_unit,
                &frames,
                unit,
                openjoc_emdf::JocValidationProfile::EtsiStrict,
            )
            .expect("idx234 metadata extraction")
            .expect("idx234 metadata");
            let joc = openjoc_joc::parse_joc_payload(&metadata.joc).expect("idx234 payload");
            assert_eq!(joc.header.downmix_index, downmix_index);
            assert_eq!(
                joc.header.channel_count,
                if downmix_index == 3 { 5 } else { 7 }
            );
            assert_eq!(joc.header.object_count, 15);

            let mut payload =
                openjoc_scene::PayloadDecoder::streaming(openjoc_scene::PayloadDecoderConfig {
                    reference_screen: None,
                    oamd: openjoc_oamd::OamdDecoderConfig::default(),
                });
            let decoded = payload
                .decode_frame(openjoc_scene::JocFrameInput {
                    sample_rate: unit.sample_rate,
                    downmix_pcm: &planes.joc_input_pcm.channels,
                    base_lfe_pcm: planes.compatibility_pcm.lfe.as_deref(),
                    joc_payload: &metadata.joc,
                    oamd_payload: &metadata.oamd,
                    frame_index: 0,
                })
                .expect("idx234 JOC/OAMD reconstruction");
            assert_eq!(decoded.decoded.reconstruction_basis.rows.len(), 15);
            assert!(decoded.admitted_decoded_joc_binding().is_some());
            assert!(
                decoded
                    .decoded
                    .reconstruction_basis
                    .rows
                    .iter()
                    .flatten()
                    .all(|sample| sample.is_finite())
            );

            if downmix_index != 3 {
                for (channel_index, channel_name) in [(5, "sixth"), (6, "seventh")] {
                    let height_channel = &planes.joc_input_pcm.channels[channel_index];
                    assert!(
                        height_channel.iter().all(|sample| sample.is_finite()),
                        "idx {downmix_index} assembled {channel_name} height channel must be finite"
                    );
                    assert!(
                        height_channel.iter().any(|sample| sample.abs() > 1.0e-12),
                        "idx {downmix_index} assembled {channel_name} height channel must be materially nonzero"
                    );

                    let mut muted_channels = planes.joc_input_pcm.channels.clone();
                    muted_channels[channel_index].fill(0.0);
                    let mut muted_payload = openjoc_scene::PayloadDecoder::streaming(
                        openjoc_scene::PayloadDecoderConfig {
                            reference_screen: None,
                            oamd: openjoc_oamd::OamdDecoderConfig::default(),
                        },
                    );
                    let muted = muted_payload
                        .decode_frame(openjoc_scene::JocFrameInput {
                            sample_rate: unit.sample_rate,
                            downmix_pcm: &muted_channels,
                            base_lfe_pcm: planes.compatibility_pcm.lfe.as_deref(),
                            joc_payload: &metadata.joc,
                            oamd_payload: &metadata.oamd,
                            frame_index: 0,
                        })
                        .expect("muted idx234 height-channel reconstruction");
                    assert_ne!(
                        decoded.decoded.reconstruction_basis.rows,
                        muted.decoded.reconstruction_basis.rows,
                        "idx {downmix_index} assembled {channel_name} height channel must be causally reconstructed"
                    );
                }
            }

            let layout = if downmix_index == 3 { "5.1" } else { "7.1.4" };
            let mut session = OpenJocSession::new(OpenJocConfig {
                render_mode: RenderMode::Speaker,
                speaker_layout: layout.to_owned(),
                validation_profile: ValidationProfile::EtsiStrict,
                ..OpenJocConfig::default()
            })
            .expect("idx234 speaker session");
            session
                .push_packet(OpenJocPacket {
                    data: &access_unit,
                    pts_samples: Some(0),
                    discontinuity: false,
                    preroll: false,
                })
                .expect("idx234 speaker packet");
            session.drain().expect("idx234 speaker render");
            let mut rendered = Vec::new();
            while let Some(frame) = session.receive_frame() {
                rendered.extend(frame.interleaved_f32);
            }
            assert_ne!(rendered, Vec::<f32>::new());
            assert!(rendered.iter().all(|sample| sample.is_finite()));
        }
    }

    #[test]
    fn ordinary_and_crc_invalid_legacy_ac3_are_not_admitted_as_openjoc() {
        let ordinary = legacy_ac3_core_frame();
        assert_eq!(
            classify_complete_access_unit(&ordinary),
            JocClassification::ConfirmedNonJoc
        );

        let mut malformed = standard_legacy_flat7x_access_unit(1);
        malformed[64] ^= 0x01;
        assert_eq!(
            classify_complete_access_unit(&malformed),
            JocClassification::InvalidOrUnsupported
        );
        let mut malformed_emdf = joc_emdf(
            &common_profile_oamd(),
            &fifteen_object_flat7x_joc_with_sequence(1),
        );
        malformed_emdf.pop();
        let malformed_legacy = [
            legacy_ac3_core_frame(),
            two_channel_dependent_audio_frame(&malformed_emdf),
        ]
        .concat();
        assert_eq!(
            classify_complete_access_unit(&malformed_legacy),
            JocClassification::InvalidOrUnsupported
        );

        let unrelated = [
            legacy_ac3_core_frame(),
            two_channel_dependent_audio_frame_with(None, 0, 0x0200),
        ]
        .concat();
        assert_eq!(
            classify_complete_access_unit(&unrelated),
            JocClassification::ConfirmedNonJoc
        );

        let mut timing_mismatch = standard_legacy_flat7x_access_unit(1);
        timing_mismatch[legacy_ac3_core_frame().len() + 4] |= 0x40; // D0 at 44.1 kHz
        assert_eq!(
            classify_complete_access_unit(&timing_mismatch),
            JocClassification::InvalidOrUnsupported
        );

        let mut invalid_chanmap = standard_legacy_flat7x_access_unit(1);
        let d0 = legacy_ac3_core_frame().len();
        for bit in 0..16 {
            let position = d0 * 8 + 52 + bit;
            let mask = 0x80 >> (position % 8);
            invalid_chanmap[position / 8] &= !mask;
            if 0x4000 & (1 << (15 - bit)) != 0 {
                invalid_chanmap[position / 8] |= mask;
            }
        }
        assert_eq!(
            classify_complete_access_unit(&invalid_chanmap),
            JocClassification::InvalidOrUnsupported
        );

        let mut idx1_topology_mismatch = standard_legacy_flat7x_access_unit(1);
        for bit in 0..16 {
            let position = d0 * 8 + 52 + bit;
            let mask = 0x80 >> (position % 8);
            idx1_topology_mismatch[position / 8] &= !mask;
            if 0xa000 & (1 << (15 - bit)) != 0 {
                idx1_topology_mismatch[position / 8] |= mask;
            }
        }
        assert_eq!(
            classify_complete_access_unit(&idx1_topology_mismatch),
            JocClassification::InvalidOrUnsupported
        );

        let too_many = [
            standard_legacy_flat7x_access_unit(1),
            two_channel_dependent_audio_frame(&[]),
        ]
        .concat();
        assert_eq!(
            classify_complete_access_unit(&too_many),
            JocClassification::InvalidOrUnsupported
        );
    }

    fn assert_legacy_flat7x_session_output(
        render_mode: RenderMode,
        layout: &str,
        expected_channels: usize,
    ) {
        let mut session = OpenJocSession::new(OpenJocConfig {
            render_mode,
            speaker_layout: layout.to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        })
        .expect("legacy-core JOC session");
        let mut output = Vec::new();
        for sequence in 1..=4_u16 {
            let access_unit = standard_legacy_flat7x_access_unit(sequence);
            session
                .push_packet(OpenJocPacket {
                    data: &access_unit,
                    pts_samples: Some(i64::from(sequence - 1) * 1536),
                    discontinuity: false,
                    preroll: false,
                })
                .expect("push legacy-core JOC access unit");
            while let Some(frame) = session.receive_frame() {
                output.push(frame);
            }
        }
        session.drain().expect("drain legacy-core JOC session");
        while let Some(frame) = session.receive_frame() {
            output.push(frame);
        }
        assert_ne!(output, Vec::new());
        assert!(output.iter().all(|frame| {
            frame.channel_count == expected_channels
                && frame.interleaved_f32.len() == frame.sample_count * expected_channels
                && frame
                    .interleaved_f32
                    .iter()
                    .all(|sample| sample.is_finite())
        }));
    }

    #[test]
    fn annex_j_legacy_core_d0_fixture_reaches_stereo_and_seven_one_four() {
        assert_legacy_flat7x_session_output(RenderMode::Stereo, "2.0", 2);
        assert_legacy_flat7x_session_output(RenderMode::Speaker, "7.1.4", 12);
    }

    #[test]
    fn switching_between_eac3_i0_and_legacy_core_requires_session_reset() {
        let mut session = OpenJocSession::new(OpenJocConfig {
            render_mode: RenderMode::Stereo,
            speaker_layout: "2.0".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        })
        .expect("profile-change session");
        let eac3 = standard_flat7x_access_unit(1);
        session
            .push_packet(OpenJocPacket {
                data: &eac3,
                pts_samples: Some(0),
                discontinuity: false,
                preroll: false,
            })
            .expect("initial E-AC-3 I0 profile");
        while session.receive_frame().is_some() {}
        let legacy = standard_legacy_flat7x_access_unit(2);

        assert_eq!(
            session.push_packet(OpenJocPacket {
                data: &legacy,
                pts_samples: Some(1536),
                discontinuity: false,
                preroll: false,
            }),
            Err(openjoc_api::OpenJocError::ProfileChanged)
        );

        session.reset();
        let legacy_after_reset = standard_legacy_flat7x_access_unit(0);
        assert!(
            session
                .push_packet(OpenJocPacket {
                    data: &legacy_after_reset,
                    pts_samples: Some(0),
                    discontinuity: false,
                    preroll: false,
                })
                .is_ok()
        );
        // A new timeline must not inherit the previous Flat7 carrier delay.
        assert_eq!(session.output_info().latency_samples, 1249);
        session.reset();
        assert_eq!(session.qmf_latency_samples(), 577);
        assert_eq!(session.output_info().latency_samples, 609);
    }

    #[test]
    fn standard_i0_d0_idx1_fixture_preserves_both_planes_and_all_seven_inputs() {
        let access_unit = standard_flat7x_access_unit(1);
        let frames = openjoc_eac3::index_syncframes(&access_unit).expect("index I0+D0");
        let units = openjoc_eac3::group_access_units(&frames).expect("group I0+D0");
        assert_eq!(frames.len(), 2);
        assert_eq!(units.len(), 1);
        for entry in &frames {
            openjoc_eac3::parse_audio_frame(&access_unit[entry.offset..])
                .expect("parse complete I0/D0 audio frame");
        }
        openjoc_eac3::parse_first_audio_block_prefix(&access_unit[frames[1].offset..])
            .expect("parse D0 first audio block");
        let mut audio = openjoc_eac3::JocAccessUnitPcmDecoder::new();
        let planes = audio
            .decode_pcm_planes_with_policy(
                &access_unit,
                &frames,
                units[0],
                &vec![0.25; 32_768],
                openjoc_eac3::InternalBasePolicy::CurrentDefault,
            )
            .expect("decode standard I0+D0 PCM planes");
        assert_eq!(planes.compatibility_pcm.channels.len(), 5);
        assert_eq!(
            planes
                .compatibility_pcm
                .channel_locations
                .iter()
                .map(|location| location.label())
                .collect::<Vec<_>>(),
            ["L", "R", "C", "Ls", "Rs"]
        );
        assert_eq!(
            planes
                .joc_input_pcm
                .channel_locations
                .iter()
                .map(|location| location.label())
                .collect::<Vec<_>>(),
            ["L", "R", "C", "Ls", "Rs", "Lrs", "Rrs"]
        );
        assert!(
            planes.joc_input_pcm.channels[5]
                .iter()
                .any(|value| *value != 0.0)
        );
        assert!(
            planes.joc_input_pcm.channels[6]
                .iter()
                .any(|value| *value != 0.0)
        );

        let metadata = openjoc_eac3::extract_joc_access_unit_for_profile(
            &access_unit,
            &frames,
            units[0],
            openjoc_emdf::JocValidationProfile::EtsiStrict,
        )
        .expect("extract standard metadata")
        .expect("JOC metadata");
        assert_eq!(
            classify_complete_access_unit(&access_unit),
            JocClassification::ConfirmedJoc
        );
        let joc = openjoc_joc::parse_joc_payload(&metadata.joc).expect("idx1 JOC");
        assert_eq!(joc.header.downmix_index, 1);
        assert_eq!(joc.header.channel_count, 7);
        assert_eq!(joc.header.object_count, 15);
        let oamd = openjoc_oamd::parse_oamd_payload(&metadata.oamd).expect("common OAMD");
        assert_eq!(oamd.prefix.object_count, 16);
        assert_eq!(oamd.object_classes.len(), 16);
        assert_eq!(oamd.object_classes[0], openjoc_oamd::ObjectClass::BedOrIsf);
        assert!(
            oamd.object_classes[1..]
                .iter()
                .all(|class| *class == openjoc_oamd::ObjectClass::Dynamic)
        );

        let mut payload =
            openjoc_scene::PayloadDecoder::streaming(openjoc_scene::PayloadDecoderConfig {
                reference_screen: None,
                oamd: openjoc_oamd::OamdDecoderConfig::default(),
            });
        let mut wrong_dimension =
            openjoc_scene::PayloadDecoder::streaming(openjoc_scene::PayloadDecoderConfig {
                reference_screen: None,
                oamd: openjoc_oamd::OamdDecoderConfig::default(),
            });
        assert!(
            wrong_dimension
                .decode_frame(openjoc_scene::JocFrameInput {
                    sample_rate: 48_000,
                    downmix_pcm: &planes.joc_input_pcm.channels[..5],
                    base_lfe_pcm: planes.compatibility_pcm.lfe.as_deref(),
                    joc_payload: &metadata.joc,
                    oamd_payload: &metadata.oamd,
                    frame_index: 0,
                })
                .is_err(),
            "idx1 must reject a reconstruction dimension other than seven"
        );
        let frame = payload
            .decode_frame(openjoc_scene::JocFrameInput {
                sample_rate: 48_000,
                downmix_pcm: &planes.joc_input_pcm.channels,
                base_lfe_pcm: planes.compatibility_pcm.lfe.as_deref(),
                joc_payload: &metadata.joc,
                oamd_payload: &metadata.oamd,
                frame_index: 0,
            })
            .expect("seven-input reconstruction");
        assert_eq!(frame.decoded.reconstruction_basis.rows.len(), 15);
        assert!(frame.admitted_decoded_joc_binding().is_some());
        assert!(frame.decoded.stages[0].as_ref().unwrap().quantized[0][5][0] > 48);
        assert!(frame.decoded.stages[1].as_ref().unwrap().quantized[0][6][0] > 48);
        let mut muted_channels = planes.joc_input_pcm.channels.clone();
        muted_channels[5].fill(0.0);
        muted_channels[6].fill(0.0);
        let mut muted_payload =
            openjoc_scene::PayloadDecoder::streaming(openjoc_scene::PayloadDecoderConfig {
                reference_screen: None,
                oamd: openjoc_oamd::OamdDecoderConfig::default(),
            });
        let muted_frame = muted_payload
            .decode_frame(openjoc_scene::JocFrameInput {
                sample_rate: 48_000,
                downmix_pcm: &muted_channels,
                base_lfe_pcm: planes.compatibility_pcm.lfe.as_deref(),
                joc_payload: &metadata.joc,
                oamd_payload: &metadata.oamd,
                frame_index: 0,
            })
            .expect("muted rear-input control reconstruction");
        assert_ne!(
            frame.decoded.reconstruction_basis.rows[0],
            muted_frame.decoded.reconstruction_basis.rows[0],
            "muting input 6 must change its explicitly bound reconstruction row"
        );
        assert_ne!(
            frame.decoded.reconstruction_basis.rows[1],
            muted_frame.decoded.reconstruction_basis.rows[1],
            "muting input 7 must change its explicitly bound reconstruction row"
        );
        assert!(
            frame
                .decoded
                .reconstruction_basis
                .rows
                .iter()
                .flatten()
                .all(|value| value.is_finite())
        );
    }

    fn assert_standard_flat7x_session_output(
        render_mode: RenderMode,
        layout: &str,
        expected_channels: usize,
    ) {
        let mut session = OpenJocSession::new(OpenJocConfig {
            render_mode,
            speaker_layout: layout.to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        })
        .expect("standard flat-7.X session");
        let mut output = Vec::new();
        for sequence in 1..=4_u16 {
            let access_unit = standard_flat7x_access_unit(sequence);
            session
                .push_packet(OpenJocPacket {
                    data: &access_unit,
                    pts_samples: Some(i64::from(sequence - 1) * 1536),
                    discontinuity: false,
                    preroll: false,
                })
                .expect("push standard flat-7.X access unit");
            while let Some(frame) = session.receive_frame() {
                output.push(frame);
            }
        }
        session.drain().expect("drain standard flat-7.X session");
        while let Some(frame) = session.receive_frame() {
            output.push(frame);
        }
        assert_ne!(output, Vec::new());
        assert!(output.iter().all(|frame| {
            frame.channel_count == expected_channels
                && frame.interleaved_f32.len() == frame.sample_count * expected_channels
                && frame.interleaved_f32.iter().all(|value| value.is_finite())
        }));
    }

    #[test]
    fn standard_i0_d0_idx1_fixture_reaches_stereo_and_seven_one_four() {
        assert_standard_flat7x_session_output(RenderMode::Stereo, "2.0", 2);
        assert_standard_flat7x_session_output(RenderMode::Speaker, "7.1.4", 12);
    }

    #[test]
    fn flat7x_speaker_51_renders_rear_pair() {
        let mut session = OpenJocSession::new(OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "5.1".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        })
        .expect("narrow Flat-7.X session");
        let first = standard_flat7x_access_unit(1);
        assert_eq!(
            session
                .push_packet(OpenJocPacket {
                    data: &first,
                    pts_samples: Some(0),
                    discontinuity: false,
                    preroll: false,
                })
                .expect("first Flat-7.X AU is accepted before timeline release"),
            openjoc_api::OpenJocStatus::NeedMoreInput
        );

        let second = standard_flat7x_access_unit(2);
        session
            .push_packet(OpenJocPacket {
                data: &second,
                pts_samples: Some(1536),
                discontinuity: false,
                preroll: false,
            })
            .expect("downmix rear carriers to the 5.1 layout");
        assert!(session.receive_frame().is_some());
    }

    #[test]
    fn in_band_joc_splice_keeps_every_input_interval_and_only_one_output_tail() {
        for fixture in [
            short_splice_fixture as fn(u16) -> Vec<u8>,
            standard_legacy_flat7x_access_unit,
        ] {
            for layout in ["2.0", "7.1.4"] {
                let mut session = OpenJocSession::new(OpenJocConfig {
                    render_mode: RenderMode::Speaker,
                    speaker_layout: layout.to_owned(),
                    ..OpenJocConfig::default()
                })
                .expect("speaker session");
                let mut trace = Vec::new();
                for (index, sequence) in [0, 1, 0, 1].into_iter().enumerate() {
                    let bytes = fixture(sequence);
                    session
                        .push_packet(OpenJocPacket {
                            data: &bytes,
                            pts_samples: Some(i64::try_from(index).unwrap() * 1536),
                            discontinuity: false,
                            preroll: false,
                        })
                        .expect("complete packet");
                    while let Some(f) = session.receive_frame() {
                        trace.push((f.pts_samples, f.sample_count));
                    }
                }
                session.drain().expect("drain");
                while let Some(f) = session.receive_frame() {
                    trace.push((f.pts_samples, f.sample_count));
                }
                assert_eq!(
                    trace,
                    [
                        (Some(0), 1536),
                        (Some(1536), 1536),
                        (Some(3072), 1536),
                        (Some(4608), 1536),
                        (Some(6144), 32)
                    ],
                    "layout {layout}"
                );
                assert!(session.is_drained());
            }
        }
    }

    fn short_splice_fixture(sequence: u16) -> Vec<u8> {
        short_joc_access_unit_with_partition(1, sequence, &[3, 3])
    }

    #[test]
    fn short_block_idx1_joc_is_classified_and_decoded_end_to_end() {
        let access_unit = short_flat7x_access_unit(1);
        let frames = openjoc_eac3::index_syncframes(&access_unit).expect("short index");
        let units = openjoc_eac3::group_access_units(&frames).expect("short grouping");
        assert_eq!(frames.len(), 12);
        assert_eq!(units.len(), 1);
        assert_eq!(units[0].samples, 1536);
        let mut audio = openjoc_eac3::JocAccessUnitPcmDecoder::new();
        let planes = audio
            .decode_pcm_planes_with_policy(
                &access_unit,
                &frames,
                units[0],
                &vec![0.25; 32_768],
                openjoc_eac3::InternalBasePolicy::CurrentDefault,
            )
            .expect("decode short I0+D0 PCM planes");
        assert_eq!(planes.compatibility_pcm.samples, 1536);
        assert_eq!(planes.joc_input_pcm.samples, 1536);
        assert_eq!(planes.compatibility_pcm.channels.len(), 5);
        assert_eq!(planes.joc_input_pcm.channels.len(), 7);
        assert!(
            planes
                .joc_input_pcm
                .channels
                .iter()
                .all(|channel| channel.len() == 1536)
        );

        let metadata = openjoc_eac3::extract_joc_access_unit_for_profile(
            &access_unit,
            &frames,
            units[0],
            openjoc_emdf::JocValidationProfile::EtsiStrict,
        )
        .expect("extract short metadata")
        .expect("short metadata");
        assert_eq!(metadata.carrier_frame, 11);
        assert_eq!(
            classify_complete_access_unit(&access_unit),
            JocClassification::ConfirmedJoc
        );

        let mut session = OpenJocSession::new(OpenJocConfig {
            speaker_layout: "7.1.4".to_owned(),
            ..OpenJocConfig::default()
        })
        .expect("short session");
        session
            .push_packet(OpenJocPacket {
                data: &access_unit,
                pts_samples: Some(0),
                discontinuity: false,
                preroll: false,
            })
            .expect("push short JOC AU");
        session.drain().expect("drain short session");
        let mut output = Vec::new();
        while let Some(frame) = session.receive_frame() {
            output.push(frame);
        }
        assert_ne!(output, Vec::new());
        assert_eq!(
            output.iter().map(|frame| frame.sample_count).sum::<usize>(),
            1536 + FINAL_LINKED_GAIN_LATENCY_SAMPLES
        );
    }

    #[test]
    fn short_block_idx234_joc_reuses_the_same_grouped_frontend() {
        for downmix_index in [2, 3, 4] {
            let access_unit = short_joc_access_unit(downmix_index, 1);
            let frames = openjoc_eac3::index_syncframes(&access_unit).expect("short idx index");
            let unit = openjoc_eac3::group_access_units(&frames)
                .expect("short idx grouping")
                .into_iter()
                .next()
                .expect("short idx unit");
            let mut audio = openjoc_eac3::JocAccessUnitPcmDecoder::new();
            let planes = audio
                .decode_pcm_planes_with_policy(
                    &access_unit,
                    &frames,
                    unit,
                    &vec![0.25; 32_768],
                    openjoc_eac3::InternalBasePolicy::CurrentDefault,
                )
                .expect("decode short idx PCM planes");
            let expected_channels = if downmix_index == 3 { 5 } else { 7 };
            assert_eq!(planes.joc_input_pcm.channels.len(), expected_channels);
            assert!(
                planes
                    .joc_input_pcm
                    .channels
                    .iter()
                    .all(|channel| channel.len() == 1536)
            );
            let metadata = openjoc_eac3::extract_joc_access_unit_for_profile(
                &access_unit,
                &frames,
                unit,
                openjoc_emdf::JocValidationProfile::EtsiStrict,
            )
            .expect("short idx metadata")
            .expect("short idx JOC metadata");
            let joc = openjoc_joc::parse_joc_payload(&metadata.joc).expect("short idx payload");
            assert_eq!(joc.header.downmix_index, downmix_index);
            assert_eq!(metadata.carrier_frame, 11);
            assert_eq!(
                classify_complete_access_unit(&access_unit),
                JocClassification::ConfirmedJoc
            );
        }
    }

    #[test]
    fn short_block_pure_two_and_three_block_partitions_are_end_to_end_valid() {
        for partition in [[2, 2, 2].as_slice(), [3, 3].as_slice()] {
            let access_unit = short_joc_access_unit_with_partition(1, 1, partition);
            let frames = openjoc_eac3::index_syncframes(&access_unit).expect("pure short index");
            let unit = openjoc_eac3::group_access_units(&frames)
                .expect("pure short grouping")
                .into_iter()
                .next()
                .expect("pure short unit");
            let mut audio = openjoc_eac3::JocAccessUnitPcmDecoder::new();
            let planes = audio
                .decode_pcm_planes_with_policy(
                    &access_unit,
                    &frames,
                    unit,
                    &vec![0.25; 32_768],
                    openjoc_eac3::InternalBasePolicy::CurrentDefault,
                )
                .expect("decode pure short partition");
            assert_eq!(planes.joc_input_pcm.samples, 1536);
            assert!(
                planes
                    .joc_input_pcm
                    .channels
                    .iter()
                    .all(|channel| channel.len() == 1536)
            );
            assert_eq!(
                classify_complete_access_unit(&access_unit),
                JocClassification::ConfirmedJoc
            );
        }
    }

    #[test]
    fn classifier_waits_for_a_complete_short_group_and_boundary() {
        let first = short_flat7x_access_unit(1);
        let second = short_flat7x_access_unit(2);
        let mut classifier = JocClassifier::new();

        assert_eq!(
            classifier
                .send_chunk(&first[..first.len() / 12])
                .expect("first short syncframe"),
            JocClassification::Unknown
        );
        assert_eq!(
            classifier
                .send_chunk(&first[first.len() / 12..])
                .expect("rest of first short group"),
            JocClassification::Unknown
        );
        assert_eq!(
            classifier.send_chunk(&second).expect("next short group"),
            JocClassification::ConfirmedJoc
        );
        assert_eq!(classifier.classification(), JocClassification::ConfirmedJoc);
    }

    #[test]
    fn flat7x_fixture_malformed_emdf_and_truncated_d0_fail_closed() {
        let mut malformed_emdf = joc_emdf(
            &common_profile_oamd(),
            &fifteen_object_flat7x_joc_with_sequence(1),
        );
        malformed_emdf.pop();
        let malformed = [
            five_channel_audio_frame_with_exponent_codes(
                &[],
                false,
                [62, 82, 86, 102, 106],
                Some([[0, 1, 2]; 6]),
            ),
            two_channel_dependent_audio_frame(&malformed_emdf),
        ]
        .concat();
        assert_eq!(
            classify_complete_access_unit(&malformed),
            JocClassification::InvalidOrUnsupported
        );

        let mut truncated_d0 = standard_flat7x_access_unit(1);
        truncated_d0.pop();
        assert_eq!(
            classify_complete_access_unit(&truncated_d0),
            JocClassification::InvalidOrUnsupported
        );
    }

    #[test]
    fn partial_eof_bad_sync_and_staging_limit_fail_without_panics() {
        let joc = synthetic_joc_frame();
        let mut partial = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        partial
            .send_packet(packet(&joc[..100], Some(0)))
            .expect("partial send");
        let error = partial.drain().expect_err("partial EOF");
        assert_eq!(error.kind, BridgeErrorKind::InvalidData);

        let mut bad = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        let error = bad
            .send_packet(packet(&[0_u8; 16], Some(0)))
            .expect_err("bad sync");
        assert_eq!(error.kind, BridgeErrorKind::InvalidData);

        let mut bounded = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        let oversized = vec![0_u8; MAX_COMPRESSED_STAGING_BYTES + 1];
        let error = bounded
            .send_packet(packet(&oversized, Some(0)))
            .expect_err("staging bound");
        assert_eq!(error.kind, BridgeErrorKind::OutputPending);
    }

    #[test]
    fn flush_discards_partial_bytes_output_timing_and_classification() {
        let frame = synthetic_joc_frame();
        let mut decoder = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        decoder
            .send_packet(packet(&frame[..100], Some(48_000)))
            .expect("partial send");
        assert_eq!(decoder.staged_bytes(), 100);
        decoder.reset();
        assert_eq!(decoder.staged_bytes(), 0);
        assert_eq!(decoder.queued_frames(), 0);
        assert_eq!(decoder.classification(), JocClassification::Unknown);
        assert!(matches!(decoder.timeline, Timeline::Unset));
    }

    #[test]
    fn discontinuity_restarts_admission_after_non_joc() {
        let mut decoder = FfmpegDecoder::new(OpenJocConfig::default()).unwrap();
        let ordinary = ordinary_eac3_frame().repeat(2);
        for pts in [0, 3072] {
            assert_eq!(
                decoder.send_packet(packet(&ordinary, Some(pts))),
                Ok(BridgeStatus::NotJoc)
            );
        }
        let before = decoder.live_inspection_snapshot();
        assert_eq!(before.observed_au_count, 1);
        assert!(!before.joc_present);

        let joc = synthetic_joc_lifecycle_stream_with_count(4);
        let mut next = packet(&joc, Some(480_000));
        next.discontinuity = true;
        assert_eq!(decoder.send_packet(next), Ok(BridgeStatus::FrameAvailable));
        let after = decoder.live_inspection_snapshot();
        assert_eq!(after.observation_epoch, before.observation_epoch + 1);
        assert!(after.joc_present);
        let ReceiveOutcome::Frame(frame) = decoder.receive_frame().unwrap() else {
            panic!("new JOC segment must yield PCM");
        };
        assert_eq!(frame.pts, Some(480_000));
    }

    #[test]
    fn grouped_packets_preserve_bounded_send_receive_backpressure() {
        let frame = synthetic_joc_frame();
        let grouped = [frame.clone(), frame.clone(), frame.clone()].concat();
        let mut decoder = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        assert!(matches!(
            decoder
                .send_packet(packet(&grouped, Some(0)))
                .expect("grouped packet"),
            BridgeStatus::NeedMoreInput | BridgeStatus::FrameAvailable
        ));
        let mut received = 0;
        loop {
            match decoder.receive_frame().expect("receive") {
                ReceiveOutcome::Frame(_) => received += 1,
                ReceiveOutcome::NeedMoreInput => break,
                other => panic!("unexpected receive state {other:?}"),
            }
        }
        let _ = decoder.drain().expect("drain");
        loop {
            match decoder.receive_frame().expect("drain receive") {
                ReceiveOutcome::Frame(_) => received += 1,
                ReceiveOutcome::EndOfStream => break,
                ReceiveOutcome::NeedMoreInput => {}
                ReceiveOutcome::NotJoc => panic!("JOC became non-JOC"),
            }
        }
        assert!(received > 0);
        assert_eq!(decoder.take_traces().len(), 3);

        let mut blocked = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        blocked.output.push_back(FfmpegFrame {
            format: "AV_SAMPLE_FMT_FLT",
            sample_rate: SAMPLE_RATE,
            nb_samples: 1,
            pts: Some(0),
            duration: 1,
            channel_layout: blocked.layout.clone(),
            interleaved_f32: vec![0.0; blocked.layout.ffmpeg_order.len()],
        });
        assert_eq!(
            blocked
                .send_packet(packet(&frame, Some(0)))
                .expect("backpressure"),
            BridgeStatus::WouldBlock
        );
        assert_eq!(blocked.staged_bytes(), 0);
    }

    #[test]
    fn timestamp_discontinuity_and_explicit_dts_fallback_are_distinct() {
        let frame = synthetic_joc_frame();
        let mut conflicting = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        conflicting
            .send_packet(packet(&frame, Some(0)))
            .expect("first packet");
        conflicting
            .send_packet(packet(&frame, Some(2000)))
            .expect("second packet");
        let error = conflicting
            .send_packet(packet(&frame, Some(4000)))
            .expect_err("conflicting timestamp");
        assert_eq!(error.kind, BridgeErrorKind::InvalidTimestamp);

        let mut fallback = FfmpegDecoder::with_timestamp_policy(
            OpenJocConfig::default(),
            TimestampPolicy::PtsThenDts,
        )
        .expect("DTS wrapper");
        for (index, dts) in [0_i64, 1536, 3072].into_iter().enumerate() {
            let status = fallback
                .send_packet(PacketRef {
                    data: &frame,
                    pts: None,
                    dts: Some(dts),
                    duration: Some(1536),
                    time_base: Rational::SAMPLE_TIME_BASE,
                    stream_index: 0,
                    discontinuity: false,
                    preroll: index == 0,
                })
                .expect("DTS packet");
            if status == BridgeStatus::FrameAvailable {
                while matches!(
                    fallback.receive_frame().expect("receive DTS"),
                    ReceiveOutcome::Frame(_)
                ) {}
            }
        }
        let _ = fallback.drain().expect("DTS drain");
        while !matches!(
            fallback.receive_frame().expect("DTS drain receive"),
            ReceiveOutcome::EndOfStream
        ) {}
        let traces = fallback.take_traces();
        assert_eq!(traces.len(), 3);
        assert!(
            traces
                .iter()
                .all(|trace| trace.timestamp_source == TimestampSource::DtsFallback)
        );
    }

    #[test]
    fn wrapper_pcm_matches_direct_session_for_binaural_and_speakers() {
        let first = synthetic_joc_frame();
        let second = synthetic_joc_frame();
        let configs = [
            OpenJocConfig {
                render_mode: RenderMode::Binaural,
                speaker_layout: "7.1.4".to_owned(),
                binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
                validation_profile: ValidationProfile::EtsiStrict,
                ..OpenJocConfig::default()
            },
            OpenJocConfig {
                render_mode: RenderMode::Speaker,
                speaker_layout: "7.1.4".to_owned(),
                validation_profile: ValidationProfile::EtsiStrict,
                ..OpenJocConfig::default()
            },
            OpenJocConfig {
                render_mode: RenderMode::Speaker,
                speaker_layout: "22.2".to_owned(),
                validation_profile: ValidationProfile::EtsiStrict,
                ..OpenJocConfig::default()
            },
        ];
        for config in configs {
            let direct_fingerprint = config.effective_config_fingerprint();
            let direct = collect_direct(config.clone(), &first, &second);
            let (mut wrapper, bridged) = collect_wrapper(config, &first, &second);
            assert_eq!(wrapper.effective_config_fingerprint(), direct_fingerprint);
            assert_eq!(wrapper.classification(), JocClassification::ConfirmedJoc);
            let direct_pcm: Vec<_> = direct
                .iter()
                .map(|frame| (frame.pts_samples, frame.interleaved_f32.clone()))
                .collect();
            assert_eq!(wrapper_in_openjoc_order(&bridged), direct_pcm);
            let trace = wrapper.take_traces();
            let common =
                openjoc_api::trace_access_units(&[first.clone(), second.clone()].concat(), Some(0))
                    .expect("shared trace");
            assert_eq!(trace.len(), common.len());
            for (bridge, direct) in trace.iter().zip(common) {
                assert_eq!(bridge.sha256, direct.sha256);
                assert_eq!(bridge.pts_samples, direct.pts_samples);
                assert_eq!(bridge.byte_length, direct.byte_length);
            }
        }
    }

    #[test]
    fn short_wrapper_pcm_matches_direct_session_across_packet_boundaries() {
        let first = short_flat7x_access_unit(1);
        let second = short_flat7x_access_unit(2);
        let config = OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let direct = collect_direct(config.clone(), &first, &second);
        let (mut wrapper, bridged) = collect_wrapper(config, &first, &second);

        assert_eq!(wrapper.classification(), JocClassification::ConfirmedJoc);
        let direct_pcm = direct
            .iter()
            .map(|frame| (frame.pts_samples, frame.interleaved_f32.clone()))
            .collect::<Vec<_>>();
        assert_eq!(wrapper_in_openjoc_order(&bridged), direct_pcm);
        assert_eq!(wrapper.take_traces().len(), 2);
    }

    #[test]
    fn short_wrapper_accepts_header_and_payload_split_syncframes() {
        let first = short_flat7x_access_unit(1);
        let second = short_flat7x_access_unit(2);
        let stream = [first.clone(), second.clone()].concat();
        let indexed = openjoc_eac3::index_syncframes(&stream).expect("short split index");
        let mut chunks = Vec::new();
        let mut next_set_start = 0_i64;
        let mut current_set_start = 0_i64;
        for entry in indexed {
            let start = entry.offset;
            let end = start + entry.header.frame_size;
            if entry.header.stream_type != StreamType::Dependent {
                current_set_start = next_set_start;
                next_set_start += i64::from(entry.header.samples);
            }
            chunks.push((&stream[start..=start], Some(current_set_start)));
            chunks.push((&stream[start + 1..start + 8], Some(current_set_start)));
            chunks.push((&stream[start + 8..end], Some(current_set_start)));
        }

        let config = OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let direct = collect_direct(config.clone(), &first, &second);
        let mut decoder = FfmpegDecoder::new(config).expect("split wrapper");
        let mut output = Vec::new();
        for (chunk, pts) in chunks {
            loop {
                let status = decoder
                    .send_packet(PacketRef {
                        data: chunk,
                        pts,
                        dts: None,
                        duration: None,
                        time_base: Rational::SAMPLE_TIME_BASE,
                        stream_index: 0,
                        discontinuity: false,
                        preroll: false,
                    })
                    .expect("split chunk");
                if status == BridgeStatus::WouldBlock {
                    while let ReceiveOutcome::Frame(frame) =
                        decoder.receive_frame().expect("split receive")
                    {
                        output.push(frame);
                    }
                    continue;
                }
                while let ReceiveOutcome::Frame(frame) =
                    decoder.receive_frame().expect("split receive")
                {
                    output.push(frame);
                }
                break;
            }
        }
        let _ = decoder.drain().expect("split drain");
        loop {
            match decoder.receive_frame().expect("split drain receive") {
                ReceiveOutcome::Frame(frame) => output.push(frame),
                ReceiveOutcome::EndOfStream => break,
                ReceiveOutcome::NeedMoreInput => {}
                ReceiveOutcome::NotJoc => panic!("short split classified non-JOC"),
            }
        }

        let direct_pcm = direct
            .iter()
            .map(|frame| (frame.pts_samples, frame.interleaved_f32.clone()))
            .collect::<Vec<_>>();
        assert_eq!(wrapper_in_openjoc_order(&output), direct_pcm);
        assert_eq!(decoder.take_traces().len(), 2);
    }

    #[test]
    fn legacy_core_wrapper_pcm_matches_the_common_direct_session() {
        let first = standard_legacy_flat7x_access_unit(1);
        let second = standard_legacy_flat7x_access_unit(2);
        let config = OpenJocConfig {
            render_mode: RenderMode::Stereo,
            speaker_layout: "2.0".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let direct = collect_direct(config.clone(), &first, &second);
        let (mut wrapper, bridged) = collect_wrapper(config, &first, &second);
        assert_eq!(wrapper.classification(), JocClassification::ConfirmedJoc);
        let direct_pcm = direct
            .iter()
            .map(|frame| (frame.pts_samples, frame.interleaved_f32.clone()))
            .collect::<Vec<_>>();
        assert_eq!(wrapper_in_openjoc_order(&bridged), direct_pcm);
        // 577 QMF + ten 64-sample Flat7 carrier slots + 32 linked gain.
        assert_eq!(wrapper.latency_samples(), 1249);
        assert_eq!(wrapper.latency_time(), (1249, Rational::SAMPLE_TIME_BASE));
        wrapper.reset();
        assert_eq!(wrapper.latency_samples(), 609);
    }

    #[test]
    fn independent_instances_can_decode_on_separate_threads() {
        let stream = synthetic_joc_frame();
        let tasks: Vec<_> = (0..2)
            .map(|_| {
                let first = stream.clone();
                let second = stream.clone();
                thread::spawn(move || {
                    let (_, frames) = collect_wrapper(OpenJocConfig::default(), &first, &second);
                    frames
                        .into_iter()
                        .flat_map(|frame| frame.interleaved_f32)
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let outputs: Vec<_> = tasks
            .into_iter()
            .map(|task| task.join().expect("decode thread"))
            .collect();
        assert_eq!(outputs[0], outputs[1]);
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn actual_avframe_owns_packed_float_and_truthful_binaural_layout() {
        let layout = channel_layout_for_config(&OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: "7.1.4".to_owned(),
            binaural: Some(BinauralConfig::builtin_generic("7.1.4")),
            ..OpenJocConfig::default()
        })
        .expect("layout");
        let samples = vec![0.25_f32, -0.25, 0.5, -0.5];
        let frame = FfmpegFrame {
            format: "AV_SAMPLE_FMT_FLT",
            sample_rate: SAMPLE_RATE,
            nb_samples: 2,
            pts: Some(1234),
            duration: 2,
            channel_layout: layout,
            interleaved_f32: samples.clone(),
        };
        let avframe = AvFrame::from_frame(&frame).expect("AVFrame");
        assert!(avframe.is_packed_float());
        assert_eq!(avframe.sample_rate(), 48_000);
        assert_eq!(avframe.nb_samples(), 2);
        assert_eq!(avframe.channel_count(), 2);
        assert_eq!(avframe.pts(), Some(1234));
        assert_eq!(avframe.duration(), 2);
        assert_eq!(avframe.interleaved_f32(), samples);
        assert_eq!(
            avframe.layout_description().expect("description"),
            "binaural"
        );
        assert_ne!(avframe.as_ptr(), std::ptr::null());
    }

    #[cfg(feature = "ffmpeg")]
    fn decode_demuxed(path: &str) -> (JocClassification, usize, usize) {
        let mut demuxer = Demuxer::open(path).expect("open synthetic container");
        let target = demuxer.target_stream_index();
        let mut decoder = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        let mut packets = 0;
        let mut frames = 0;
        while let Some(packet) = demuxer.read_packet().expect("read packet") {
            if packet.stream_index != target {
                continue;
            }
            packets += 1;
            let input = PacketRef {
                data: packet.data,
                pts: packet.pts,
                dts: packet.dts,
                duration: packet.duration,
                time_base: packet.time_base,
                stream_index: packet.stream_index,
                discontinuity: false,
                preroll: false,
            };
            assert_ne!(
                decoder.send_packet(input).expect("send packet"),
                BridgeStatus::NotJoc
            );
            loop {
                match decoder.receive_avframe().expect("receive AVFrame") {
                    ReceiveAvOutcome::Frame(frame) => {
                        assert!(frame.is_packed_float());
                        frames += 1;
                    }
                    ReceiveAvOutcome::NeedMoreInput => break,
                    ReceiveAvOutcome::EndOfStream => panic!("EOF before drain"),
                    ReceiveAvOutcome::NotJoc => panic!("synthetic JOC classified ordinary"),
                }
            }
        }
        let _ = decoder.drain().expect("drain");
        loop {
            match decoder.receive_avframe().expect("receive drain AVFrame") {
                ReceiveAvOutcome::Frame(frame) => {
                    assert!(frame.is_packed_float());
                    frames += 1;
                }
                ReceiveAvOutcome::EndOfStream => break,
                ReceiveAvOutcome::NeedMoreInput => {}
                ReceiveAvOutcome::NotJoc => panic!("synthetic JOC classified ordinary"),
            }
        }
        (decoder.classification(), packets, frames)
    }

    #[cfg(feature = "ffmpeg")]
    fn classify_demuxed_non_joc(path: &str) -> JocClassification {
        let mut demuxer = Demuxer::open(path).expect("open ordinary container");
        let target = demuxer.target_stream_index();
        let mut decoder = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        while let Some(packet) = demuxer.read_packet().expect("read packet") {
            if packet.stream_index != target {
                continue;
            }
            let status = decoder
                .send_packet(PacketRef {
                    data: packet.data,
                    pts: packet.pts,
                    dts: packet.dts,
                    duration: packet.duration,
                    time_base: packet.time_base,
                    stream_index: packet.stream_index,
                    discontinuity: false,
                    preroll: false,
                })
                .expect("classify ordinary packet");
            if status == BridgeStatus::NotJoc {
                return decoder.classification();
            }
            assert_eq!(
                decoder.receive_frame().expect("ordinary receive"),
                ReceiveOutcome::NeedMoreInput
            );
        }
        assert_eq!(
            decoder.drain().expect("ordinary drain"),
            BridgeStatus::NotJoc
        );
        decoder.classification()
    }

    fn synthetic_cmaf_joc_track(lfe_on: bool) -> openjoc_container::cmaf::CmafJocTrack {
        synthetic_cmaf_joc_track_with(1, lfe_on, Some(2))
    }

    fn synthetic_cmaf_joc_track_with(
        dependent_substreams: u8,
        lfe_on: bool,
        chan_loc: Option<u16>,
    ) -> openjoc_container::cmaf::CmafJocTrack {
        synthetic_cmaf_joc_track_config(dependent_substreams, lfe_on, chan_loc, 16)
    }

    fn synthetic_cmaf_joc_track_config(
        dependent_substreams: u8,
        lfe_on: bool,
        chan_loc: Option<u16>,
        complexity_index_type_a: u8,
    ) -> openjoc_container::cmaf::CmafJocTrack {
        use openjoc_container::cmaf::{
            CmafJocTrack, CmafTrackMetadata, Ec3SpecificBox, Ec3SubstreamConfig,
        };

        CmafJocTrack::new(CmafTrackMetadata {
            sample_entry: *b"ec-3",
            timescale: 48_000,
            sample_rate: 48_000,
            decoder_config: Some(Ec3SpecificBox {
                data_rate_kbps: 768,
                independent_substreams: vec![Ec3SubstreamConfig {
                    fscod: 0,
                    bsid: 16,
                    asvc: false,
                    bsmod: 0,
                    acmod: 7,
                    lfe_on,
                    dependent_substreams,
                    chan_loc,
                }],
                flag_ec3_extension_type_a: true,
                complexity_index_type_a,
            }),
            compatibility_brands: vec![*b"ceao"],
        })
        .expect("synthetic CMAF track")
    }

    #[test]
    fn cmaf_sample_gate_keeps_in_band_classifier_authoritative() {
        let track = synthetic_cmaf_joc_track(false);
        let ordinary = [
            five_channel_audio_frame(&[], false),
            two_channel_dependent_audio_frame_with(None, 0, 0x0200),
        ]
        .concat();
        let mut decoder = FfmpegDecoder::new(OpenJocConfig::default()).expect("wrapper");
        assert_eq!(
            decoder
                .send_cmaf_sample(&track, packet(&ordinary, Some(0)))
                .expect("CMAF sample gate"),
            BridgeStatus::NeedMoreInput
        );
        assert_eq!(
            decoder.drain().expect("ordinary CMAF drain"),
            BridgeStatus::NotJoc
        );
        assert_eq!(decoder.classification(), JocClassification::ConfirmedNonJoc);
    }

    #[test]
    fn cmaf_sample_gate_admits_valid_joc_and_requires_sample_duration() {
        let track = synthetic_cmaf_joc_track(true);
        let sample = standard_flat7x_access_unit(1);
        let config = OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let mut decoder = FfmpegDecoder::new(config.clone()).expect("wrapper");
        assert_ne!(
            decoder
                .send_cmaf_sample(&track, packet(&sample, Some(0)))
                .expect("valid CMAF sample"),
            BridgeStatus::NotJoc
        );
        assert_ne!(
            decoder.drain().expect("valid CMAF drain"),
            BridgeStatus::NotJoc
        );
        assert_eq!(decoder.classification(), JocClassification::ConfirmedJoc);

        let mut contradictory_metadata = track.metadata().clone();
        contradictory_metadata
            .decoder_config
            .as_mut()
            .expect("dec3")
            .complexity_index_type_a = 15;
        let contradictory_track = CmafJocTrack::new(contradictory_metadata)
            .expect("track metadata remains structurally valid");
        let mut contradictory_decoder = FfmpegDecoder::new(OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        })
        .expect("wrapper");
        assert!(
            contradictory_decoder
                .send_cmaf_sample(&contradictory_track, packet(&sample, Some(0)))
                .is_err()
        );

        let mut wrong_duration = FfmpegDecoder::new(config.clone()).expect("wrapper");
        let mut input = packet(&sample, Some(0));
        input.duration = Some(1280);
        assert_eq!(
            wrong_duration
                .send_cmaf_sample(&track, input)
                .expect_err("duration gate")
                .kind,
            BridgeErrorKind::InvalidTimestamp
        );

        let mut wrong_time_base = FfmpegDecoder::new(config).expect("wrapper");
        let mut input = packet(&sample, Some(0));
        input.time_base = Rational::new(1, 90_000);
        assert_eq!(
            wrong_time_base
                .send_cmaf_sample(&track, input)
                .expect_err("time-base gate")
                .kind,
            BridgeErrorKind::InvalidTimestamp
        );
    }

    #[test]
    fn cmaf_sample_gate_preserves_idx0_and_idx2_positive_admission() {
        let cases = [
            (
                synthetic_joc_frame(),
                synthetic_cmaf_joc_track_config(0, false, None, 1),
            ),
            (
                standard_idx234_access_unit(2, 1),
                synthetic_cmaf_joc_track_config(1, true, Some(64), 16),
            ),
        ];
        for (sample, track) in cases {
            let config = OpenJocConfig {
                render_mode: RenderMode::Speaker,
                speaker_layout: "7.1.4".to_owned(),
                validation_profile: ValidationProfile::EtsiStrict,
                ..OpenJocConfig::default()
            };
            let mut decoder = FfmpegDecoder::new(config).expect("wrapper");
            assert_ne!(
                decoder
                    .send_cmaf_sample(&track, packet(&sample, Some(0)))
                    .expect("CMAF positive sample"),
                BridgeStatus::NotJoc
            );
            assert_ne!(
                decoder.drain().expect("CMAF positive drain"),
                BridgeStatus::NotJoc
            );
            assert_eq!(decoder.classification(), JocClassification::ConfirmedJoc);
        }
    }

    #[test]
    fn cmaf_gate_pcm_matches_direct_raw_session() {
        let first = standard_flat7x_access_unit(1);
        let second = standard_flat7x_access_unit(2);
        let config = OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let direct = collect_direct(config.clone(), &first, &second);
        let track = synthetic_cmaf_joc_track(true);
        let mut decoder = FfmpegDecoder::new(config).expect("CMAF decoder");
        let mut bridged = Vec::new();
        for (index, sample) in [&first, &second].into_iter().enumerate() {
            decoder
                .send_cmaf_sample(
                    &track,
                    packet(sample, Some(i64::try_from(index * 1536).expect("PTS"))),
                )
                .expect("CMAF sample");
            while let ReceiveOutcome::Frame(frame) = decoder.receive_frame().expect("receive") {
                bridged.push(frame);
            }
        }
        let _ = decoder.drain().expect("CMAF drain");
        loop {
            match decoder.receive_frame().expect("drain receive") {
                ReceiveOutcome::Frame(frame) => bridged.push(frame),
                ReceiveOutcome::EndOfStream => break,
                ReceiveOutcome::NeedMoreInput => {}
                ReceiveOutcome::NotJoc => panic!("CMAF JOC became non-JOC"),
            }
        }
        let direct_pcm = direct
            .iter()
            .map(|frame| (frame.pts_samples, frame.interleaved_f32.clone()))
            .collect::<Vec<_>>();
        assert_eq!(wrapper_in_openjoc_order(&bridged), direct_pcm);
        assert_eq!(decoder.classification(), JocClassification::ConfirmedJoc);
    }

    #[test]
    fn cmaf_gate_supports_stereo_rendering_without_hijacking_the_track() {
        let sample = standard_flat7x_access_unit(1);
        let config = OpenJocConfig {
            render_mode: RenderMode::Stereo,
            speaker_layout: "2.0".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let mut decoder = FfmpegDecoder::new(config).expect("stereo CMAF decoder");
        decoder
            .send_cmaf_sample(&synthetic_cmaf_joc_track(true), packet(&sample, Some(0)))
            .expect("stereo CMAF sample");
        let _ = decoder.drain().expect("stereo CMAF drain");
        let mut frames = Vec::new();
        loop {
            match decoder.receive_frame().expect("stereo receive") {
                ReceiveOutcome::Frame(frame) => frames.push(frame),
                ReceiveOutcome::EndOfStream => break,
                ReceiveOutcome::NeedMoreInput => {}
                ReceiveOutcome::NotJoc => panic!("stereo CMAF became non-JOC"),
            }
        }
        assert_ne!(frames, Vec::new());
        assert!(frames.iter().all(|frame| {
            frame.channel_layout.openjoc_order.len() == 2
                && frame
                    .interleaved_f32
                    .iter()
                    .all(|sample| sample.is_finite())
        }));
        assert_eq!(decoder.classification(), JocClassification::ConfirmedJoc);
    }

    #[test]
    fn cmaf_gate_fails_closed_when_common_in_band_syntax_is_malformed() {
        let mut malformed = standard_flat7x_access_unit(1);
        let emdf = malformed
            .windows(2)
            .position(|window| window == [0x58, 0x38])
            .expect("synthetic EMDF");
        malformed[emdf + 4] ^= 1;
        let config = OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let mut decoder = FfmpegDecoder::new(config).expect("decoder");
        decoder
            .send_cmaf_sample(&synthetic_cmaf_joc_track(true), packet(&malformed, Some(0)))
            .expect("structural CMAF gate");
        assert!(decoder.drain().is_err());
    }

    fn cmaf_bmff_box(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
        let size = u32::try_from(payload.len() + 8).expect("BMFF box size");
        let mut output = size.to_be_bytes().to_vec();
        output.extend_from_slice(&kind);
        output.extend_from_slice(payload);
        output
    }

    fn cmaf_bmff_full_box(kind: [u8; 4], flags: u32, payload: &[u8]) -> Vec<u8> {
        let mut full = flags.to_be_bytes().to_vec();
        full.extend_from_slice(payload);
        cmaf_bmff_box(kind, &full)
    }

    fn cmaf_dec3_box() -> Vec<u8> {
        let mut bits = Bits::default();
        for (value, width) in [
            (768, 13), // data_rate
            (0, 3),    // num_ind_sub: one independent substream
            (0, 2),    // fscod: 48 kHz
            (16, 5),   // bsid
            (0, 1),    // reserved
            (0, 1),    // asvc
            (0, 3),    // bsmod
            (7, 3),    // acmod
            (1, 1),    // lfeon
            (0, 3),    // reserved
            (1, 4),    // num_dep_sub: D0
            (2, 9),    // chan_loc: Lrs/Rrs
            (0, 7),    // reserved
            (1, 1),    // flag_ec3_extension_type_a
            (16, 8),   // complexity_index_type_a
        ] {
            bits.push(value, width);
        }
        let payload = bits.padded_bytes();
        let size = u32::try_from(payload.len() + 8).expect("dec3 size");
        [size.to_be_bytes().as_slice(), b"dec3", payload.as_slice()].concat()
    }

    fn cmaf_init_segment_for_e2e(dec3: &[u8]) -> Vec<u8> {
        cmaf_init_segment_for_e2e_with_entry(Some(dec3))
    }

    #[cfg(feature = "ffmpeg")]
    fn cmaf_init_segment_without_dec3_for_e2e() -> Vec<u8> {
        cmaf_init_segment_for_e2e_with_entry(None)
    }

    fn cmaf_audio_sample_entry(dec3: Option<&[u8]>) -> Vec<u8> {
        let mut payload = vec![0_u8; 6];
        payload.extend_from_slice(&1_u16.to_be_bytes());
        payload.extend_from_slice(&[0_u8; 8]);
        payload.extend_from_slice(&2_u16.to_be_bytes());
        payload.extend_from_slice(&16_u16.to_be_bytes());
        payload.extend_from_slice(&[0_u8; 4]);
        payload.extend_from_slice(&(48_000_u32 << 16).to_be_bytes());
        if let Some(dec3) = dec3 {
            payload.extend_from_slice(dec3);
        }
        cmaf_bmff_box(*b"ec-3", &payload)
    }

    fn cmaf_init_segment_for_e2e_with_entry(dec3: Option<&[u8]>) -> Vec<u8> {
        let mut ftyp = Vec::new();
        ftyp.extend_from_slice(b"cmfc");
        ftyp.extend_from_slice(&0_u32.to_be_bytes());
        for brand in [b"isom", b"iso6", b"cmfc", b"ceao"] {
            ftyp.extend_from_slice(brand);
        }

        let mut movie_fields = vec![0_u8; 96];
        movie_fields[8..12].copy_from_slice(&48_000_u32.to_be_bytes());
        let movie_header_box = cmaf_bmff_full_box(*b"mvhd", 0, &movie_fields);
        let mut track_fields = vec![0_u8; 80];
        track_fields[8..12].copy_from_slice(&1_u32.to_be_bytes());
        let tkhd = cmaf_bmff_full_box(*b"tkhd", 7, &track_fields);
        let mut media_fields = vec![0_u8; 20];
        media_fields[8..12].copy_from_slice(&48_000_u32.to_be_bytes());
        let media_header_box = cmaf_bmff_full_box(*b"mdhd", 0, &media_fields);
        let mut handler_fields = vec![0_u8; 20];
        handler_fields[4..8].copy_from_slice(b"soun");
        handler_fields.extend_from_slice(b"SoundHandler\0");
        let hdlr = cmaf_bmff_full_box(*b"hdlr", 0, &handler_fields);
        let smhd = cmaf_bmff_full_box(*b"smhd", 0, &[0_u8; 4]);
        let url = cmaf_bmff_full_box(*b"url ", 1, &[]);
        let dref = cmaf_bmff_full_box(
            *b"dref",
            0,
            &[1_u32.to_be_bytes().as_slice(), &url].concat(),
        );
        let dinf = cmaf_bmff_box(*b"dinf", &dref);
        let entry = cmaf_audio_sample_entry(dec3);
        let stsd = cmaf_bmff_full_box(
            *b"stsd",
            0,
            &[1_u32.to_be_bytes().as_slice(), &entry].concat(),
        );
        let stbl = cmaf_bmff_box(*b"stbl", &stsd);
        let minf = cmaf_bmff_box(*b"minf", &[smhd, dinf, stbl].concat());
        let mdia = cmaf_bmff_box(*b"mdia", &[media_header_box, hdlr, minf].concat());
        let trak = cmaf_bmff_box(*b"trak", &[tkhd, mdia].concat());
        let trex_fields = [
            1_u32.to_be_bytes().as_slice(),
            1_u32.to_be_bytes().as_slice(),
            1536_u32.to_be_bytes().as_slice(),
            0_u32.to_be_bytes().as_slice(),
            0_u32.to_be_bytes().as_slice(),
        ]
        .concat();
        let trex = cmaf_bmff_full_box(*b"trex", 0, &trex_fields);
        let mvex = cmaf_bmff_box(*b"mvex", &trex);
        let moov = cmaf_bmff_box(*b"moov", &[movie_header_box, trak, mvex].concat());
        [cmaf_bmff_box(*b"ftyp", &ftyp), moov].concat()
    }

    fn cmaf_fragment_for_e2e(sample: &[u8], sequence: u32, decode_time: u64) -> Vec<u8> {
        let mfhd = cmaf_bmff_full_box(*b"mfhd", 0, &sequence.to_be_bytes());
        let tfhd_fields = [
            1_u32.to_be_bytes().as_slice(),
            1536_u32.to_be_bytes().as_slice(),
        ]
        .concat();
        let tfhd = cmaf_bmff_full_box(*b"tfhd", 0x0002_0008, &tfhd_fields);
        let tfdt = cmaf_bmff_full_box(*b"tfdt", 0x0100_0000, &decode_time.to_be_bytes());
        let mut trun_fields = Vec::new();
        trun_fields.extend_from_slice(&1_u32.to_be_bytes());
        trun_fields.extend_from_slice(&0_u32.to_be_bytes());
        trun_fields.extend_from_slice(&1536_u32.to_be_bytes());
        trun_fields.extend_from_slice(
            &u32::try_from(sample.len())
                .expect("sample size")
                .to_be_bytes(),
        );
        let trun = cmaf_bmff_full_box(*b"trun", 0x0000_0301, &trun_fields);
        let traf = cmaf_bmff_box(*b"traf", &[tfhd, tfdt, trun].concat());
        let moof = cmaf_bmff_box(*b"moof", &[mfhd, traf].concat());
        let data_offset = u32::try_from(moof.len() + 8).expect("data offset");
        let mut patched_trun_fields = Vec::new();
        patched_trun_fields.extend_from_slice(&1_u32.to_be_bytes());
        patched_trun_fields.extend_from_slice(&data_offset.to_be_bytes());
        patched_trun_fields.extend_from_slice(&1536_u32.to_be_bytes());
        patched_trun_fields.extend_from_slice(
            &u32::try_from(sample.len())
                .expect("sample size")
                .to_be_bytes(),
        );
        let patched_trun = cmaf_bmff_full_box(*b"trun", 0x0000_0301, &patched_trun_fields);
        let patched_tfhd_fields = [
            1_u32.to_be_bytes().as_slice(),
            1536_u32.to_be_bytes().as_slice(),
        ]
        .concat();
        let patched_tfhd = cmaf_bmff_full_box(*b"tfhd", 0x0002_0008, &patched_tfhd_fields);
        let patched_tfdt = cmaf_bmff_full_box(*b"tfdt", 0x0100_0000, &decode_time.to_be_bytes());
        let patched_traf = cmaf_bmff_box(
            *b"traf",
            &[patched_tfhd, patched_tfdt, patched_trun].concat(),
        );
        let patched_moof = cmaf_bmff_box(
            *b"moof",
            &[
                cmaf_bmff_full_box(*b"mfhd", 0, &sequence.to_be_bytes()),
                patched_traf,
            ]
            .concat(),
        );
        [patched_moof, cmaf_bmff_box(*b"mdat", sample)].concat()
    }

    #[test]
    fn fragmented_cmaf_demux_to_decoder_matches_direct_es_pcm() {
        if Command::new("ffprobe").arg("-version").status().is_err() {
            eprintln!("skipping fragmented CMAF decoder test: ffprobe is unavailable");
            return;
        }
        let first = standard_flat7x_access_unit(1);
        let second = standard_flat7x_access_unit(2);
        let source_sample_sha256 = sha256_hex(&first);
        assert_eq!(
            source_sample_sha256,
            "2106c7c5ae83ae7997bee431a9be6415982d2be08119274fb06309d8e8e8b1cc"
        );
        let init = cmaf_init_segment_for_e2e(&cmaf_dec3_box());
        let file = [
            init,
            cmaf_fragment_for_e2e(&first, 1, 0),
            cmaf_fragment_for_e2e(&second, 2, 1536),
        ]
        .concat();
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openjoc-cmaf-e2e-{nonce}.mp4"));
        fs::write(&path, file).expect("write fragmented CMAF");
        let mut reader = openjoc_container::open_seekable_iso_bmff(
            &path,
            Path::new("ffprobe"),
            MAX_ACCESS_UNIT_BYTES,
        )
        .expect("open CMAF fixture");
        let track = synthetic_cmaf_joc_track(true);
        let config = OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let direct = collect_direct(config.clone(), &first, &second);
        let mut decoder = FfmpegDecoder::new(config).expect("CMAF decoder");
        let mut bridged = Vec::new();
        for (index, expected) in [&first, &second].into_iter().enumerate() {
            let sample = reader
                .next_cmaf_sample(&track)
                .expect("read CMAF sample")
                .expect("CMAF sample present");
            assert_eq!(&sample, expected);
            assert_eq!(sha256_hex(&sample), sha256_hex(expected));
            decoder
                .send_cmaf_sample(
                    &track,
                    packet(&sample, Some(i64::try_from(index * 1536).expect("PTS"))),
                )
                .expect("send CMAF sample");
            while let ReceiveOutcome::Frame(frame) = decoder.receive_frame().expect("receive") {
                bridged.push(frame);
            }
        }
        let _ = decoder.drain().expect("drain CMAF decoder");
        loop {
            match decoder.receive_frame().expect("drain receive") {
                ReceiveOutcome::Frame(frame) => bridged.push(frame),
                ReceiveOutcome::EndOfStream => break,
                ReceiveOutcome::NeedMoreInput => {}
                ReceiveOutcome::NotJoc => panic!("CMAF JOC became non-JOC"),
            }
        }
        assert_eq!(
            wrapper_in_openjoc_order(&bridged),
            direct
                .iter()
                .map(|frame| (frame.pts_samples, frame.interleaved_f32.clone()))
                .collect::<Vec<_>>()
        );
        assert_eq!(reader.next_cmaf_sample(&track).expect("CMAF EOF"), None);
        fs::remove_file(path).expect("remove fragmented CMAF");
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn libavformat_demuxes_raw_and_container_controls_without_libavcodec_decode() {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let directory = std::env::temp_dir().join(format!(
            "openjoc-ffmpeg-demux-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&directory).expect("create temp directory");
        let raw = directory.join("synthetic.ec3");
        let stream = [
            synthetic_joc_frame(),
            synthetic_joc_frame(),
            synthetic_joc_frame(),
        ]
        .concat();
        fs::write(&raw, stream).expect("write synthetic raw stream");
        let raw_result = decode_demuxed(raw.to_str().expect("UTF-8 temp path"));
        assert_eq!(raw_result.0, JocClassification::ConfirmedJoc);
        assert!(raw_result.1 >= 1);
        assert!(raw_result.2 >= 1);

        let ordinary = directory.join("ordinary.ec3");
        let encoded = Command::new("ffmpeg")
            .env_remove("DYLD_LIBRARY_PATH")
            .env_remove("LD_LIBRARY_PATH")
            .args([
                "-v",
                "error",
                "-y",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                "-t",
                "0.12",
                "-c:a",
                "eac3",
                "-f",
                "eac3",
            ])
            .arg(&ordinary)
            .status()
            .expect("encode ordinary E-AC-3 control");
        assert!(encoded.success());
        assert_eq!(
            classify_demuxed_non_joc(ordinary.to_str().expect("UTF-8 temp path")),
            JocClassification::ConfirmedNonJoc
        );

        for (extension, format) in [("mp4", "mp4"), ("mkv", "matroska")] {
            let output = directory.join(format!("synthetic.{extension}"));
            let status = Command::new("ffmpeg")
                .env_remove("DYLD_LIBRARY_PATH")
                .env_remove("LD_LIBRARY_PATH")
                .args(["-v", "error", "-y", "-f", "eac3", "-i"])
                .arg(&ordinary)
                .args(["-map", "0:a:0", "-c:a", "copy", "-f", format])
                .arg(&output)
                .status()
                .expect("run FFmpeg remux");
            assert!(status.success(), "FFmpeg could not create {format} fixture");
            let mut seekable = Demuxer::open(output.to_str().expect("UTF-8 temp path"))
                .expect("open seekable container");
            seekable.seek(0).expect("seek container to stream start");
            assert!(seekable.read_packet().expect("read after seek").is_some());
            assert_eq!(
                classify_demuxed_non_joc(output.to_str().expect("UTF-8 temp path")),
                JocClassification::ConfirmedNonJoc
            );
        }
        fs::remove_dir_all(&directory).expect("remove temp directory");
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn read_packet_keeps_each_stream_time_base() {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("openjoc-two-rates-{nonce}.mp4"));
        let status = Command::new("ffmpeg")
            .env_remove("DYLD_LIBRARY_PATH")
            .env_remove("LD_LIBRARY_PATH")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo:d=0.16",
            ])
            .args([
                "-map", "0:a", "-map", "0:a", "-c:a", "eac3", "-ar:a:1", "44100",
            ])
            .arg(&path)
            .status()
            .expect("encode two audio tracks");
        assert!(status.success());

        let mut demuxer = Demuxer::open(path.to_str().expect("UTF-8 path")).expect("open MP4");
        let expected = [Rational::SAMPLE_TIME_BASE, Rational::new(1, 44_100)];
        assert_eq!(demuxer.target_stream_index(), 0);
        let mut seen = [false; 2];
        while let Some(packet) = demuxer.read_packet().expect("read packet") {
            let index = usize::try_from(packet.stream_index).expect("stream index");
            assert_eq!(packet.time_base, expected[index]);
            seen[index] = true;
        }
        assert_eq!(seen, [true, true]);
        assert_eq!(demuxer.time_base(), expected[0]);
        drop(demuxer);
        fs::remove_file(path).expect("remove MP4");
    }

    #[cfg(feature = "ffmpeg")]
    #[test]
    fn cmaf_mp4_packets_preserve_joc_samples_and_decode_through_common_path() {
        let nonce = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let directory =
            std::env::temp_dir().join(format!("openjoc-cmaf-demux-{}-{nonce}", std::process::id()));
        fs::create_dir(&directory).expect("create temp directory");
        let first = standard_flat7x_access_unit(1);
        let second = standard_flat7x_access_unit(2);
        let container = directory.join("joc.mp4");
        // Keep dec3 absent so this test also covers explicit metadata failure;
        // the validated track below is supplied independently by the caller.
        let fixture = [
            cmaf_init_segment_without_dec3_for_e2e(),
            cmaf_fragment_for_e2e(&first, 1, 0),
            cmaf_fragment_for_e2e(&second, 2, 1536),
        ]
        .concat();
        fs::write(&container, fixture).expect("write deterministic CMAF fixture");
        let config = OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            validation_profile: ValidationProfile::EtsiStrict,
            ..OpenJocConfig::default()
        };
        let track = synthetic_cmaf_joc_track(true);
        let metadata_demux = Demuxer::open(container.to_str().expect("UTF-8 container path"))
            .expect("open metadata fixture");
        assert!(metadata_demux.cmaf_joc_track().is_err());
        let mut demuxer = Demuxer::open(container.to_str().expect("UTF-8 container path"))
            .expect("open CMAF fixture");
        let mut decoder = FfmpegDecoder::new(config).expect("decoder");
        let mut packets = Vec::new();
        let mut packet_index = 0_i64;
        while let Some(packet) = demuxer.read_cmaf_sample(&track).expect("read CMAF packet") {
            assert!(packet.pts.is_some());
            assert!(packet.dts.is_some());
            assert_eq!(packet.duration, Some(1536));
            let validated = track
                .validate_sample(packet.data)
                .expect("CMAF packet is one complete JOC sample");
            packets.push(packet.data.to_vec());
            decoder
                .send_cmaf_sample(
                    &track,
                    PacketRef {
                        data: validated.bytes,
                        // Normalize container timestamps at the decoder seam so
                        // this test covers sample carriage only.
                        pts: Some(packet_index),
                        dts: Some(packet_index),
                        duration: packet.duration,
                        time_base: packet.time_base,
                        stream_index: packet.stream_index,
                        discontinuity: false,
                        preroll: false,
                    },
                )
                .expect("send CMAF sample");
            packet_index += 1536;
        }
        assert_eq!(packet_index, 3072);
        assert_eq!(packets, vec![first, second]);
        assert_ne!(
            decoder.drain().expect("drain CMAF decoder"),
            BridgeStatus::NotJoc
        );
        assert_eq!(decoder.classification(), JocClassification::ConfirmedJoc);
        drop(demuxer);
        drop(metadata_demux);
        fs::remove_dir_all(&directory).expect("remove CMAF temp directory");
    }

    #[test]
    fn live_inspection_snapshot_tracks_decoded_joc_and_resets_on_seek() {
        let mut decoder = FfmpegDecoder::new(OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            ..OpenJocConfig::default()
        })
        .expect("decoder");
        let access_unit = standard_flat7x_access_unit(1);

        decoder
            .send_packet(packet(&access_unit, Some(0)))
            .expect("send JOC access unit");
        decoder.drain().expect("drain JOC access unit");
        while !matches!(
            decoder.receive_frame().expect("receive frame"),
            ReceiveOutcome::NeedMoreInput | ReceiveOutcome::EndOfStream
        ) {}

        let snapshot = decoder.live_inspection_snapshot();
        assert!(snapshot.stream_present);
        assert!(snapshot.joc_present);
        assert_eq!(snapshot.observed_au_count, 1);
        assert_eq!(snapshot.observation_epoch, 1);
        assert_eq!(snapshot.current_decode_sequence, 0);
        assert_eq!(snapshot.format, "eac3_joc");
        assert_eq!(snapshot.sample_rate_hz, Some(48_000));
        assert_eq!(
            snapshot.current_profile.as_ref().map(|p| p.profile_index),
            Some(1)
        );
        assert_eq!(
            snapshot.reconstruction_carriers,
            ["L", "R", "C", "Ls", "Rs", "Lrs", "Rrs"]
        );
        assert_eq!(snapshot.programme_topology, ["I0", "D0"]);
        assert_eq!(snapshot.dependent_ids, [0]);
        assert_eq!(snapshot.block_partition, [6]);
        assert_eq!(snapshot.lfe_owner.as_deref(), Some("I0"));
        assert_eq!(snapshot.joc_owner.as_deref(), Some("D0"));
        assert_eq!(snapshot.object_count, Some(15));
        assert_eq!(snapshot.complexity, Some(16));
        assert_eq!(snapshot.emdf_payloads, [11, 14]);
        assert_eq!(snapshot.dynamic_scene_observed, Some(false));
        assert_eq!(snapshot.malformed_observed_count, 0);

        decoder.reset();
        let reset = decoder.live_inspection_snapshot();
        assert_eq!(reset.observation_epoch, 2);
        assert!(!reset.stream_present);
        assert_eq!(reset.observed_au_count, 0);
    }

    #[test]
    fn live_inspection_snapshot_distinguishes_ordinary_eac3() {
        let mut decoder = FfmpegDecoder::new(OpenJocConfig::default()).expect("decoder");
        let ordinary = ordinary_eac3_frame();

        decoder
            .send_packet(packet(&ordinary, Some(0)))
            .expect("send ordinary E-AC-3");
        assert_eq!(
            decoder.drain().expect("drain ordinary E-AC-3"),
            BridgeStatus::NotJoc
        );

        let snapshot = decoder.live_inspection_snapshot();
        assert!(snapshot.stream_present);
        assert!(!snapshot.joc_present);
        assert_eq!(snapshot.format, "eac3");
        assert_eq!(snapshot.observed_au_count, 1);
    }

    #[test]
    fn ordinary_eac3_live_snapshot_preserves_missing_pts() {
        let mut decoder = FfmpegDecoder::new(OpenJocConfig::default()).unwrap();
        decoder
            .send_packet(packet(&ordinary_eac3_frame(), None))
            .unwrap();
        assert_eq!(decoder.drain().unwrap(), BridgeStatus::NotJoc);
        let snapshot = decoder.live_inspection_snapshot();
        assert_eq!(snapshot.observed_au_count, 1);
        assert_eq!(snapshot.current_timestamp_seconds, None);
    }

    #[test]
    fn trace_opt_out_preserves_pcm_and_inspection_across_receive_eof_and_reset() {
        let fixture = synthetic_joc_lifecycle_stream();
        let mut traced = FfmpegDecoder::new(OpenJocConfig::default()).unwrap();
        let mut untraced = FfmpegDecoder::new(OpenJocConfig::default()).unwrap();
        untraced.set_trace_collection_enabled(false);
        for cycle in 0..2 {
            for (index, bytes) in fixture
                .chunks_exact(4096)
                .take(16)
                .cycle()
                .take(256)
                .enumerate()
            {
                let packet = packet(bytes, Some(i64::try_from((index + cycle) * 1536).unwrap()));
                assert_eq!(
                    traced.send_packet(packet).unwrap(),
                    untraced.send_packet(packet).unwrap()
                );
                loop {
                    match (
                        traced.receive_frame().unwrap(),
                        untraced.receive_frame().unwrap(),
                    ) {
                        (ReceiveOutcome::Frame(a), ReceiveOutcome::Frame(b)) => {
                            assert_eq!(a, b);
                            assert!(
                                a.interleaved_f32
                                    .iter()
                                    .zip(&b.interleaved_f32)
                                    .all(|(a, b)| a.to_bits() == b.to_bits())
                            );
                        }
                        (ReceiveOutcome::NeedMoreInput, ReceiveOutcome::NeedMoreInput) => break,
                        other => panic!("unexpected receive pair: {other:?}"),
                    }
                }
            }
            assert_eq!(traced.drain().unwrap(), untraced.drain().unwrap());
            loop {
                match (
                    traced.receive_frame().unwrap(),
                    untraced.receive_frame().unwrap(),
                ) {
                    (ReceiveOutcome::Frame(a), ReceiveOutcome::Frame(b)) => assert_eq!(a, b),
                    (ReceiveOutcome::EndOfStream, ReceiveOutcome::EndOfStream) => break,
                    other => panic!("unexpected drain pair: {other:?}"),
                }
            }
            let snapshot = traced.live_inspection_snapshot();
            assert_eq!(
                format!("{snapshot:?}"),
                format!("{:?}", untraced.live_inspection_snapshot())
            );
            assert_eq!(
                snapshot.coverage,
                if cycle == 0 {
                    "complete_continuous"
                } else {
                    "partial"
                }
            );
            assert_eq!(snapshot.observed_au_count, 256);
            assert!(matches!(
                untraced.receive_frame().unwrap(),
                ReceiveOutcome::EndOfStream
            ));
            assert_eq!(untraced.drain().unwrap(), BridgeStatus::EndOfStream);
            assert_eq!(
                format!("{snapshot:?}"),
                format!("{:?}", untraced.live_inspection_snapshot())
            );
            assert_eq!(traced.take_traces().len(), 256);
            assert!(untraced.traces.is_none());
            assert_eq!(untraced.take_traces(), [] as [AccessUnitTrace; 0]);
            traced.reset();
            untraced.reset();
        }
        // Turning collection off releases already retained history too.
        traced
            .send_packet(packet(&fixture[..8192], Some(0)))
            .unwrap();
        assert_ne!(
            traced.traces.as_ref().unwrap().as_slice(),
            [] as [AccessUnitTrace; 0]
        );
        traced.set_trace_collection_enabled(false);
        assert!(traced.traces.is_none());
        traced.set_trace_collection_enabled(true);
        traced.reset();
        traced
            .send_packet(packet(&fixture[..8192], Some(0)))
            .unwrap();
        assert_ne!(traced.take_traces(), [] as [AccessUnitTrace; 0]);
    }

    #[test]
    fn live_inspection_snapshot_marks_eos_complete_only_after_continuous_zero_start() {
        let mut decoder = FfmpegDecoder::new(OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            ..OpenJocConfig::default()
        })
        .expect("decoder");
        let access_unit = standard_flat7x_access_unit(1);
        decoder
            .send_packet(packet(&access_unit, Some(0)))
            .expect("send JOC access unit");

        loop {
            match decoder.drain().expect("drain continuous stream") {
                BridgeStatus::FrameAvailable | BridgeStatus::WouldBlock => {
                    while matches!(
                        decoder.receive_frame().expect("receive drained frame"),
                        ReceiveOutcome::Frame(_)
                    ) {}
                }
                BridgeStatus::EndOfStream => break,
                other => panic!("unexpected drain status: {other:?}"),
            }
        }
        assert_eq!(
            decoder.live_inspection_snapshot().coverage,
            "complete_continuous"
        );

        decoder.reset();
        decoder
            .send_packet(packet(&access_unit, Some(1536)))
            .expect("send seeked JOC access unit");
        loop {
            match decoder.drain().expect("drain seeked stream") {
                BridgeStatus::FrameAvailable | BridgeStatus::WouldBlock => {
                    while matches!(
                        decoder.receive_frame().expect("receive seeked frame"),
                        ReceiveOutcome::Frame(_)
                    ) {}
                }
                BridgeStatus::EndOfStream => break,
                other => panic!("unexpected seeked drain status: {other:?}"),
            }
        }
        assert_eq!(decoder.live_inspection_snapshot().coverage, "partial");
    }

    #[test]
    fn live_final_snapshot_matches_offline_inspector_semantics() {
        let access_unit = standard_flat7x_access_unit(1);
        let offline = inspect_reader(access_unit.as_slice(), InspectionOptions::default());
        let mut decoder = FfmpegDecoder::new(OpenJocConfig {
            render_mode: RenderMode::Speaker,
            speaker_layout: "7.1.4".to_owned(),
            ..OpenJocConfig::default()
        })
        .expect("decoder");
        decoder
            .send_packet(packet(&access_unit, Some(0)))
            .expect("send AU");
        while decoder.drain().expect("drain AU") != BridgeStatus::EndOfStream {
            while matches!(
                decoder.receive_frame().expect("receive AU"),
                ReceiveOutcome::Frame(_)
            ) {}
        }
        let live = decoder.live_inspection_snapshot();
        assert_eq!(live.joc_present, offline.joc.present);
        assert_eq!(
            live.current_profile
                .as_ref()
                .map(|value| value.profile_index),
            offline
                .joc
                .profiles
                .first()
                .map(|value| value.value.profile_index)
        );
        assert_eq!(live.programme_topology, offline.eac3.topologies[0].value);
        assert_eq!(
            live.programme_layout.as_deref(),
            offline
                .eac3
                .programme_layouts
                .first()
                .map(|value| value.value.as_str())
        );
        assert_eq!(live.block_partition, offline.eac3.block_partitions[0].value);
        assert_eq!(
            live.lfe_semantics.as_deref(),
            Some(offline.eac3.lfe_ownership[0].value.as_str())
        );
        assert_eq!(
            live.joc_owner.as_deref(),
            offline.carriage.joc_owners.first().map(String::as_str)
        );
        assert_eq!(
            live.object_count,
            offline.joc.coded_object_counts.first().copied()
        );
        assert_eq!(
            live.emdf_payloads,
            offline
                .emdf
                .payloads
                .iter()
                .map(|value| value.id)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn prepared_static_bridge_still_requires_positive_joc_admission() {
        use openjoc_api::{
            BinauralConfig, BinauralLfePolicy, SofaLoadLimits, StaticBinauralPreparer,
        };
        let config = OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: "5.1".into(),
            binaural: Some(BinauralConfig::from_sofa_bytes(
                include_bytes!("../tests/fixtures/sofa-latency/48000.sofa").to_vec(),
                "5.1",
                BinauralLfePolicy::Exclude,
            )),
            ..OpenJocConfig::default()
        };
        let prep = StaticBinauralPreparer::new(
            config.binaural.as_ref().unwrap(),
            SofaLoadLimits::default(),
            1 << 20,
        )
        .unwrap();
        let mut cached = FfmpegDecoder::with_static_binaural_preparer(
            config.clone(),
            TimestampPolicy::PtsOnly,
            prep,
            SofaLoadLimits::default(),
        )
        .unwrap();
        let mut ordinary = FfmpegDecoder::new(config).unwrap();
        let bytes = ordinary_eac3_frame().repeat(2);
        assert_eq!(
            ordinary.send_packet(packet(&bytes, Some(0))),
            cached.send_packet(packet(&bytes, Some(0)))
        );
        assert_eq!(cached.classification(), JocClassification::ConfirmedNonJoc);
        assert!(cached.session.is_none());
        assert_eq!(cached.receive_frame().unwrap(), ReceiveOutcome::NotJoc);
        cached.try_reset().unwrap();
        assert_eq!(cached.classification(), JocClassification::Unknown);
        assert!(cached.session.is_none());
    }
}
