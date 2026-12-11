// pattern: Imperative Shell

//! Thin browser-facing orchestration around the existing OpenJOC session.

mod ffi;
mod performance;
mod stream;

use openjoc_api::{
    BinauralConfig, BinauralLfePolicy, BuiltinHrtf, DialnormMode, DownmixPolicy, DrcPolicy,
    OpenJocConfig, OpenJocError, OpenJocPcmFrame, OpenJocSession, OpenJocStatus, RenderMode,
    SofaLoadLimits, ValidationProfile,
};
use performance::{TimingSample, summarize};
use std::{collections::VecDeque, sync::OnceLock};
use stream::{ElementaryStreamFramer, FramingError, FramingStatus};

const MAX_QUEUED_PCM_FRAMES: usize = 8;
const MAX_TIMING_SAMPLES: usize = 4096;
/// f64 values per exported object-position record:
/// `[object_index, start_sample, ramp_samples, x, y, z, active]`.
pub const OBJECT_POSITION_STRIDE: usize = 7;
/// Bound on buffered object-position values between two caller clears
/// (records × stride); records beyond it are dropped, never the audio.
const MAX_BUFFERED_OBJECT_POSITION_VALUES: usize = 262_144 * OBJECT_POSITION_STRIDE;
const WASM_CUSTOM_SOFA_LOAD_LIMITS: SofaLoadLimits = SofaLoadLimits {
    max_file_bytes: 16 * 1024 * 1024,
    max_measurements: 4096,
    max_fir_samples: 8192,
    max_delay_samples: 8192,
    max_total_coefficients: 1_000_000,
    max_metadata_bytes: 1_048_576,
};

pub const BINAURAL_VIRTUAL_LAYOUT: &str = "7.1.4";
pub const BINAURAL_HRTF_SOURCE: &str = "Built-in SADIE II D1";
const STEREO_LAYOUT: &str = "2.0";

/// Stable browser codes for the physical speaker layouts this bridge renders
/// discretely. The order is part of the raw ABI, so append only; `Stereo`
/// keeps its own 2.0 route and is not listed here.
///
/// `2.0` is appended last rather than placed first: code 0 already means "5.1"
/// to deployed pages, and a discrete 2.0 speaker layout is *not* the same
/// rendering as the stereo downmix (`RenderMode::Stereo`).
pub const SPEAKER_LAYOUT_PRESETS: &[&str] =
    &["5.1", "7.1", "5.1.4", "7.1.4", "9.1.4", "22.2", "2.0"];

/// Resolves one speaker-layout ABI code to its preset name.
#[must_use]
pub fn speaker_layout_for_code(code: u32) -> Option<&'static str> {
    usize::try_from(code)
        .ok()
        .and_then(|index| SPEAKER_LAYOUT_PRESETS.get(index).copied())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WasmRenderer {
    Stereo,
    Binaural,
    /// Discrete speaker rendering: the decoded layout is written as-is instead of being
    /// downmixed or spatialised, so the caller receives every programme channel.
    Speaker,
}

impl WasmRenderer {
    fn render_mode(self) -> RenderMode {
        match self {
            Self::Stereo => RenderMode::Stereo,
            Self::Binaural => RenderMode::Binaural,
            Self::Speaker => RenderMode::Speaker,
        }
    }

    pub const fn code(self) -> u32 {
        match self {
            Self::Stereo => 0,
            Self::Binaural => 1,
            Self::Speaker => 2,
        }
    }
}

/// Result categories intentionally stay small and stable at the browser boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FailureCategory {
    InvalidInput,
    Decode,
    Render,
    Lifecycle,
    Internal,
}

/// Non-error result of a browser bridge operation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DecoderStatus {
    NeedMoreInput,
    FrameAvailable,
    OutputPending,
    EndOfStream,
    Error,
}

/// Bounded user-facing bridge error.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecoderError {
    pub category: FailureCategory,
    pub detail: String,
}

/// Stable status snapshot consumed by the local player and browser QA.
#[derive(Clone, Debug, PartialEq)]
pub struct DecoderStatusSnapshot {
    pub decoder: &'static str,
    pub input: &'static str,
    pub profile: Option<String>,
    pub objects: Option<u16>,
    pub complexity_index: Option<u8>,
    pub renderer: &'static str,
    pub virtual_layout: Option<&'static str>,
    pub hrtf: Option<&'static str>,
    pub latency_samples: usize,
    pub sample_rate: Option<u32>,
    pub output_channels: usize,
    pub queued_audio_ms: f64,
    pub underrun_count: u64,
    pub preroll_ms: u32,
    pub native_dolby_decoder_used: bool,
    pub decoded_access_units: usize,
    pub output_frames: usize,
    pub output_samples: u64,
    pub error: Option<DecoderError>,
    /// Timing metrics cover the most recent 4096 access units; frame/sample counters are cumulative.
    pub decode_mean_ms: f64,
    pub decode_p95_ms: f64,
    pub decode_max_ms: f64,
    pub render_mean_ms: f64,
    pub render_p95_ms: f64,
    pub render_max_ms: f64,
    pub binaural_mean_ms: f64,
    pub binaural_p95_ms: f64,
    pub binaural_max_ms: f64,
    pub total_mean_ms: f64,
    pub total_p95_ms: f64,
    pub total_max_ms: f64,
    pub realtime_factor: Option<f64>,
}

/// Stateful, bounded raw-E-AC-3/CMAF-sample-to-PCM bridge.
pub struct Decoder {
    session: OpenJocSession,
    /// Physical layout requested for discrete speaker output; `None` for the
    /// binaural virtual layout and always `"2.0"` for the stereo downmix.
    speaker_layout: Option<&'static str>,
    hrtf: Option<BuiltinHrtf>,
    custom_hrtf: bool,
    framer: ElementaryStreamFramer,
    output: VecDeque<OpenJocPcmFrame>,
    current_pcm: Option<OpenJocPcmFrame>,
    profile: Option<String>,
    objects: Option<u16>,
    complexity_index: Option<u8>,
    decoded_access_units: usize,
    output_frames: usize,
    output_samples: u64,
    timing_samples: Vec<TimingSample>,
    next_timing_sample: usize,
    timing_summary: OnceLock<performance::PerformanceSummary>,
    input_seen: bool,
    end_of_stream: bool,
    last_error: Option<DecoderError>,
    /// Flattened dynamic-object positions (see [`OBJECT_POSITION_STRIDE`]);
    /// filled only after [`Decoder::enable_object_positions`].
    object_positions: Vec<f64>,
}

impl Decoder {
    /// Creates the default Stereo (Speakers) session.
    pub fn new() -> Result<Self, DecoderError> {
        Self::new_with_dialnorm_and_renderer(DialnormMode::Default, WasmRenderer::Stereo)
    }

    /// Creates a Stereo session with the existing OpenJOC dialnorm policy.
    pub fn new_with_dialnorm(dialnorm: DialnormMode) -> Result<Self, DecoderError> {
        Self::new_with_dialnorm_and_renderer(dialnorm, WasmRenderer::Stereo)
    }

    /// Creates a renderer session with fixed Browser-safe configuration.
    pub fn new_with_dialnorm_and_renderer(
        dialnorm: DialnormMode,
        renderer: WasmRenderer,
    ) -> Result<Self, DecoderError> {
        Self::new_with_dialnorm_renderer_and_hrtf(dialnorm, renderer, BuiltinHrtf::SadieD1Ku100)
    }

    /// Creates a renderer session with an explicit built-in HRTF preset.
    pub fn new_with_dialnorm_renderer_and_hrtf(
        dialnorm: DialnormMode,
        renderer: WasmRenderer,
        hrtf: BuiltinHrtf,
    ) -> Result<Self, DecoderError> {
        Self::new_with_hrtf_asset(dialnorm, renderer, STEREO_LAYOUT, hrtf, None)
    }

    /// Creates a renderer session using an externally supplied built-in asset.
    pub fn new_with_dialnorm_renderer_and_hrtf_asset(
        dialnorm: DialnormMode,
        renderer: WasmRenderer,
        hrtf: BuiltinHrtf,
        asset: &[u8],
    ) -> Result<Self, DecoderError> {
        Self::new_with_hrtf_asset(dialnorm, renderer, STEREO_LAYOUT, hrtf, Some(asset))
    }

    /// Creates a discrete speaker session that writes `layout` as-is instead of
    /// downmixing to stereo, so the caller receives every programme channel.
    pub fn new_with_speaker_layout(
        dialnorm: DialnormMode,
        layout: &'static str,
    ) -> Result<Self, DecoderError> {
        Self::new_with_hrtf_asset(
            dialnorm,
            WasmRenderer::Speaker,
            layout,
            BuiltinHrtf::SadieD1Ku100,
            None,
        )
    }

    /// Creates a binaural session from caller-owned SOFA bytes.
    pub fn new_with_dialnorm_renderer_and_custom_sofa(
        dialnorm: DialnormMode,
        renderer: WasmRenderer,
        sofa_bytes: &[u8],
    ) -> Result<Self, DecoderError> {
        if renderer != WasmRenderer::Binaural {
            return Err(DecoderError {
                category: FailureCategory::InvalidInput,
                detail: String::from("custom SOFA requires the binaural renderer"),
            });
        }
        let binaural = BinauralConfig::from_sofa_bytes(
            sofa_bytes.to_vec(),
            BINAURAL_VIRTUAL_LAYOUT,
            BinauralLfePolicy::Exclude,
        );
        let config = OpenJocConfig {
            render_mode: RenderMode::Binaural,
            speaker_layout: BINAURAL_VIRTUAL_LAYOUT.to_owned(),
            downmix: DownmixPolicy::Auto,
            drc: DrcPolicy::Line,
            dialnorm,
            validation_profile: ValidationProfile::Auto,
            binaural: Some(binaural),
            ..OpenJocConfig::default()
        };
        let session =
            OpenJocSession::new_with_sofa_load_limits(config, WASM_CUSTOM_SOFA_LOAD_LIMITS)
                .map_err(|error| map_openjoc_error(&error))?;
        Ok(Self::from_session(session, None, None, true))
    }

    fn new_with_hrtf_asset(
        dialnorm: DialnormMode,
        renderer: WasmRenderer,
        speaker_layout: &'static str,
        hrtf: BuiltinHrtf,
        asset: Option<&[u8]>,
    ) -> Result<Self, DecoderError> {
        let render_mode = renderer.render_mode();
        let binaural = (renderer == WasmRenderer::Binaural)
            .then(|| BinauralConfig::builtin(hrtf, BINAURAL_VIRTUAL_LAYOUT));
        let config = OpenJocConfig {
            render_mode,
            speaker_layout: if renderer == WasmRenderer::Binaural {
                BINAURAL_VIRTUAL_LAYOUT.to_owned()
            } else {
                speaker_layout.to_owned()
            },
            downmix: DownmixPolicy::Auto,
            drc: DrcPolicy::Line,
            dialnorm,
            validation_profile: ValidationProfile::Auto,
            binaural,
            ..OpenJocConfig::default()
        };
        let session = match asset {
            Some(asset) => OpenJocSession::new_with_hrtf_asset(config, asset),
            None => OpenJocSession::new(config),
        }
        .map_err(|error| map_openjoc_error(&error))?;
        Ok(Self::from_session(
            session,
            match renderer {
                WasmRenderer::Stereo => Some(STEREO_LAYOUT),
                WasmRenderer::Speaker => Some(speaker_layout),
                WasmRenderer::Binaural => None,
            },
            (renderer == WasmRenderer::Binaural).then_some(hrtf),
            false,
        ))
    }

    fn from_session(
        mut session: OpenJocSession,
        speaker_layout: Option<&'static str>,
        hrtf: Option<BuiltinHrtf>,
        custom_hrtf: bool,
    ) -> Self {
        session.enable_stage_timing();
        Self {
            session,
            speaker_layout,
            hrtf,
            custom_hrtf,
            framer: ElementaryStreamFramer::new(),
            output: VecDeque::new(),
            current_pcm: None,
            profile: None,
            objects: None,
            complexity_index: None,
            decoded_access_units: 0,
            output_frames: 0,
            output_samples: 0,
            timing_samples: Vec::new(),
            next_timing_sample: 0,
            timing_summary: OnceLock::new(),
            input_seen: false,
            end_of_stream: false,
            last_error: None,
            object_positions: Vec::new(),
        }
    }

    /// Adds raw E-AC-3 bytes and advances at most until one PCM frame is ready.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> DecoderStatus {
        if self.end_of_stream {
            return DecoderStatus::EndOfStream;
        }
        if !self.output.is_empty() || self.current_pcm.is_some() {
            return DecoderStatus::OutputPending;
        }
        if !bytes.is_empty() {
            self.input_seen = true;
            if let Err(error) = self.framer.push(bytes) {
                return self.fail(error.into());
            }
        }
        self.pump(false)
    }

    /// Adds one complete CMAF audio sample with its media-timeline PTS.
    pub fn push_packet(
        &mut self,
        bytes: &[u8],
        pts_samples: Option<i64>,
        discontinuity: bool,
        preroll: bool,
    ) -> DecoderStatus {
        if self.end_of_stream {
            return DecoderStatus::EndOfStream;
        }
        if !self.output.is_empty() || self.current_pcm.is_some() {
            return DecoderStatus::OutputPending;
        }
        if bytes.is_empty() {
            return self.fail(DecoderError {
                category: FailureCategory::InvalidInput,
                detail: "CMAF sample is empty".to_owned(),
            });
        }
        if bytes.len() > openjoc_eac3::GENERAL_MAX_ACCESS_UNIT_BYTES {
            return self.fail(DecoderError {
                category: FailureCategory::InvalidInput,
                detail: "CMAF sample exceeds the bounded access-unit limit".to_owned(),
            });
        }
        self.input_seen = true;
        match self.decode_access_unit(bytes, pts_samples, discontinuity, preroll) {
            Ok(()) => {
                if self.output.is_empty() {
                    DecoderStatus::NeedMoreInput
                } else {
                    DecoderStatus::FrameAvailable
                }
            }
            Err(error) => self.fail(error),
        }
    }

    /// Returns one owned interleaved Float32 PCM frame.
    pub fn receive_pcm(&mut self) -> Option<OpenJocPcmFrame> {
        self.current_pcm.take().or_else(|| self.output.pop_front())
    }

    /// Completes input, flushes the existing OpenJOC delay line, and exposes its tail.
    pub fn flush(&mut self) -> Result<DecoderStatus, DecoderError> {
        if self.end_of_stream {
            return Ok(if self.current_pcm.is_some() {
                DecoderStatus::OutputPending
            } else if self.output.is_empty() {
                DecoderStatus::EndOfStream
            } else {
                DecoderStatus::FrameAvailable
            });
        }
        if !self.input_seen {
            let error = DecoderError {
                category: FailureCategory::InvalidInput,
                detail: "empty E-AC-3 JOC stream".to_owned(),
            };
            self.fail(error.clone());
            return Err(error);
        }
        if !self.output.is_empty() || self.current_pcm.is_some() {
            return Ok(DecoderStatus::OutputPending);
        }
        let status = self.pump(true);
        if let Some(error) = self.last_error.clone() {
            Err(error)
        } else {
            Ok(status)
        }
    }

    /// Resets all stream, PCM, and diagnostic state while retaining the Stereo configuration.
    pub fn reset(&mut self) {
        self.session.reset();
        self.framer.reset();
        self.output.clear();
        self.current_pcm = None;
        self.profile = None;
        self.objects = None;
        self.complexity_index = None;
        self.decoded_access_units = 0;
        self.output_frames = 0;
        self.output_samples = 0;
        self.timing_samples.clear();
        self.next_timing_sample = 0;
        self.timing_summary.take();
        self.input_seen = false;
        self.end_of_stream = false;
        self.last_error = None;
        self.object_positions.clear();
    }

    /// Returns a bounded status snapshot for UI and machine QA.
    #[must_use]
    pub fn status(&self) -> DecoderStatusSnapshot {
        let info = self.session.output_info();
        let (renderer, virtual_layout, hrtf) = match info.render_mode {
            RenderMode::Binaural => (
                "Binaural (Headphones)",
                Some(BINAURAL_VIRTUAL_LAYOUT),
                Some(if self.custom_hrtf {
                    "Custom SOFA"
                } else {
                    match self.hrtf.unwrap_or(BuiltinHrtf::SadieD1Ku100) {
                        BuiltinHrtf::SadieD1Ku100 => BINAURAL_HRTF_SOURCE,
                        preset @ BuiltinHrtf::SadieD2Kemar => preset.display_name(),
                    }
                }),
            ),
            RenderMode::Speaker => ("Speaker (Discrete)", self.speaker_layout, None),
            RenderMode::Stereo => ("Stereo (Speakers)", None, None),
        };
        let queued_samples = self
            .output
            .iter()
            .map(|frame| frame.sample_count as u64)
            .chain(
                self.current_pcm
                    .iter()
                    .map(|frame| frame.sample_count as u64),
            )
            .sum::<u64>();
        let queued_audio_ms = info.sample_rate.map_or(0.0, |sample_rate| {
            queued_samples as f64 * 1000.0 / f64::from(sample_rate)
        });
        let performance = self.performance_summary();
        DecoderStatusSnapshot {
            decoder: "OpenJOC",
            input: "E-AC-3 JOC",
            profile: self.profile.clone(),
            objects: self.objects,
            complexity_index: self.complexity_index,
            renderer,
            virtual_layout,
            hrtf,
            latency_samples: info.latency_samples,
            sample_rate: info.sample_rate,
            output_channels: info.channel_count,
            queued_audio_ms,
            underrun_count: 0,
            preroll_ms: 128,
            native_dolby_decoder_used: false,
            decoded_access_units: self.decoded_access_units,
            output_frames: self.output_frames,
            output_samples: self.output_samples,
            error: self.last_error.clone(),
            decode_mean_ms: performance.decode_mean_ms,
            decode_p95_ms: performance.decode_p95_ms,
            decode_max_ms: performance.decode_max_ms,
            render_mean_ms: performance.render_mean_ms,
            render_p95_ms: performance.render_p95_ms,
            render_max_ms: performance.render_max_ms,
            binaural_mean_ms: performance.binaural_mean_ms,
            binaural_p95_ms: performance.binaural_p95_ms,
            binaural_max_ms: performance.binaural_max_ms,
            total_mean_ms: performance.total_mean_ms,
            total_p95_ms: performance.total_p95_ms,
            total_max_ms: performance.total_max_ms,
            realtime_factor: performance.realtime_factor,
        }
    }

    fn pump(&mut self, eos: bool) -> DecoderStatus {
        loop {
            let next = match self.framer.next(eos) {
                Ok(status) => status,
                Err(error) => return self.fail(error.into()),
            };
            match next {
                FramingStatus::NeedMoreInput => return DecoderStatus::NeedMoreInput,
                FramingStatus::AccessUnit(packet) => {
                    if let Err(error) = self.decode_access_unit(&packet, None, false, false) {
                        return self.fail(error);
                    }
                    if !self.output.is_empty() {
                        return DecoderStatus::FrameAvailable;
                    }
                }
                FramingStatus::EndOfStream => {
                    if !eos {
                        return DecoderStatus::NeedMoreInput;
                    }
                    match self.session.drain() {
                        Ok(OpenJocStatus::OutputPending) => {
                            return DecoderStatus::OutputPending;
                        }
                        Ok(_) => {}
                        Err(error) => return self.fail(map_openjoc_error(&error)),
                    }
                    if let Err(error) = self.collect_session_output() {
                        return self.fail(error);
                    }
                    self.end_of_stream = true;
                    return if self.output.is_empty() {
                        DecoderStatus::EndOfStream
                    } else {
                        DecoderStatus::FrameAvailable
                    };
                }
            }
        }
    }

    fn decode_access_unit(
        &mut self,
        packet: &[u8],
        pts_samples: Option<i64>,
        discontinuity: bool,
        preroll: bool,
    ) -> Result<(), DecoderError> {
        let status = self
            .session
            .push_packet(openjoc_api::OpenJocPacket {
                data: packet,
                pts_samples,
                discontinuity,
                preroll,
            })
            .map_err(|error| map_openjoc_error(&error))?;
        if status == OpenJocStatus::OutputPending {
            return Err(DecoderError {
                category: FailureCategory::Internal,
                detail: "OpenJOC output backpressure was not drained".to_owned(),
            });
        }
        let stage_timing = self.session.take_stage_timing();
        self.collect_session_output()?;
        let diagnostics = self.session.diagnostics();
        self.profile = diagnostics.profile.map(str::to_owned);
        self.objects = diagnostics.object_count;
        self.complexity_index = diagnostics.complexity_index;
        self.decoded_access_units = self.decoded_access_units.saturating_add(1);
        let sample_rate = self.session.output_info().sample_rate.unwrap_or(48_000);
        self.record_timing(TimingSample {
            decode: stage_timing.decode.as_secs_f64() * 1000.0,
            render: stage_timing.render.as_secs_f64() * 1000.0,
            binaural: stage_timing.binaural.as_secs_f64() * 1000.0,
            total: stage_timing.total.as_secs_f64() * 1000.0,
            audio: 1536.0 * 1000.0 / f64::from(sample_rate),
        });
        Ok(())
    }

    fn record_timing(&mut self, sample: TimingSample) {
        if self.timing_samples.len() < MAX_TIMING_SAMPLES {
            if self.timing_samples.try_reserve(1).is_err() {
                return;
            }
            self.timing_samples.push(sample);
        } else {
            self.timing_samples[self.next_timing_sample] = sample;
            self.next_timing_sample = (self.next_timing_sample + 1) % MAX_TIMING_SAMPLES;
        }
        self.timing_summary.take();
    }

    fn collect_session_output(&mut self) -> Result<(), DecoderError> {
        for position in self.session.take_object_positions() {
            if self.object_positions.len() + OBJECT_POSITION_STRIDE
                > MAX_BUFFERED_OBJECT_POSITION_VALUES
            {
                break;
            }
            self.object_positions.extend_from_slice(&[
                f64::from(position.object_index),
                position.start_sample as f64,
                f64::from(position.ramp_samples),
                position.x,
                position.y,
                position.z,
                if position.active { 1.0 } else { 0.0 },
            ]);
        }
        while let Some(frame) = self.session.receive_frame() {
            if self.output.len() >= MAX_QUEUED_PCM_FRAMES {
                return Err(DecoderError {
                    category: FailureCategory::Internal,
                    detail: "PCM queue exceeded the bounded browser bridge limit".to_owned(),
                });
            }
            self.output_samples = self
                .output_samples
                .saturating_add(frame.sample_count as u64);
            self.output_frames = self.output_frames.saturating_add(1);
            self.output.push_back(frame);
        }
        Ok(())
    }

    fn fail(&mut self, error: DecoderError) -> DecoderStatus {
        self.last_error = Some(error);
        self.end_of_stream = true;
        DecoderStatus::Error
    }

    pub(crate) fn mark_internal_failure(&mut self) {
        self.fail(DecoderError {
            category: FailureCategory::Internal,
            detail: "OpenJOC WASM bridge trapped while processing input".to_owned(),
        });
    }

    pub(crate) fn last_error(&self) -> Option<&DecoderError> {
        self.last_error.as_ref()
    }

    pub(crate) fn error_category_code(&self) -> Option<u32> {
        self.last_error.as_ref().map(|error| match error.category {
            FailureCategory::InvalidInput => 0,
            FailureCategory::Decode => 1,
            FailureCategory::Render => 2,
            FailureCategory::Lifecycle => 3,
            FailureCategory::Internal => 4,
        })
    }

    pub(crate) fn profile_bytes(&self) -> Option<&[u8]> {
        self.profile.as_deref().map(str::as_bytes)
    }

    pub(crate) fn object_count(&self) -> Option<u16> {
        self.objects
    }

    /// Opt-in: also record OAMD dynamic-object positions for visualisation.
    /// Rendering and PCM are unaffected.
    pub fn enable_object_positions(&mut self) {
        self.session.enable_object_positions();
    }

    /// Flattened positions recorded since the last [`Self::clear_object_positions`],
    /// [`OBJECT_POSITION_STRIDE`] values per record.
    #[must_use]
    pub fn object_positions(&self) -> &[f64] {
        &self.object_positions
    }

    pub fn clear_object_positions(&mut self) {
        self.object_positions.clear();
    }

    pub(crate) fn downmix_index(&self) -> Option<u8> {
        self.session.diagnostics().downmix_index
    }

    pub(crate) fn complexity_index(&self) -> Option<u8> {
        self.session.diagnostics().complexity_index
    }

    pub(crate) fn renderer_code(&self) -> u32 {
        match self.session.output_info().render_mode {
            RenderMode::Binaural => WasmRenderer::Binaural.code(),
            RenderMode::Speaker => WasmRenderer::Speaker.code(),
            RenderMode::Stereo => WasmRenderer::Stereo.code(),
        }
    }

    pub(crate) fn latency_samples(&self) -> usize {
        self.session.output_info().latency_samples
    }

    pub(crate) fn performance_summary(&self) -> performance::PerformanceSummary {
        *self
            .timing_summary
            .get_or_init(|| summarize(&self.timing_samples))
    }

    pub(crate) fn expose_current_pcm(&mut self) -> Option<&OpenJocPcmFrame> {
        if self.current_pcm.is_none() {
            self.current_pcm = self.output.pop_front();
        }
        self.current_pcm.as_ref()
    }

    pub(crate) fn consume_current_pcm(&mut self) -> bool {
        self.current_pcm.take().is_some()
    }
}

fn map_openjoc_error(error: &OpenJocError) -> DecoderError {
    let detail = bound_detail(&error.to_string());
    let category = match &error {
        OpenJocError::InvalidConfig(_)
        | OpenJocError::InvalidPacket(_)
        | OpenJocError::EmptyStream => FailureCategory::InvalidInput,
        OpenJocError::Decode(_) => FailureCategory::Decode,
        OpenJocError::Render(_) => FailureCategory::Render,
        OpenJocError::AlreadyDrained
        | OpenJocError::OutputPending
        | OpenJocError::FormatChanged { .. }
        | OpenJocError::TimestampDiscontinuity { .. }
        | OpenJocError::ProfileChanged => FailureCategory::Lifecycle,
        OpenJocError::Unsupported(_) => FailureCategory::Internal,
    };
    DecoderError { category, detail }
}

fn bound_detail(detail: &str) -> String {
    detail.chars().take(256).collect()
}

impl From<FramingError> for DecoderError {
    fn from(error: FramingError) -> Self {
        DecoderError {
            category: FailureCategory::InvalidInput,
            detail: bound_detail(&error.to_string()),
        }
    }
}

#[cfg(test)]
mod timing_tests {
    use super::*;

    #[test]
    fn timing_window_evicts_old_samples_across_multiple_wraps() {
        let mut decoder = Decoder::new().expect("decoder");
        for value in 0..(MAX_TIMING_SAMPLES * 3 + 7) {
            decoder.record_timing(TimingSample {
                total: value as f64,
                audio: 32.0,
                ..TimingSample::default()
            });
        }
        let summary = decoder.performance_summary();
        let last = (MAX_TIMING_SAMPLES * 3 + 6) as f64;
        assert_eq!(summary.sample_count, MAX_TIMING_SAMPLES);
        assert_eq!(summary.total_max_ms, last);
        assert_eq!(
            summary.total_mean_ms,
            last - (MAX_TIMING_SAMPLES - 1) as f64 / 2.0
        );
        assert_eq!(decoder.performance_summary(), summary);
        decoder.record_timing(TimingSample {
            total: 50_000.0,
            ..TimingSample::default()
        });
        assert_eq!(decoder.performance_summary().total_max_ms, 50_000.0);
    }

    #[test]
    fn performance_window_keeps_recording_after_capacity_and_resets() {
        let mut decoder = Decoder::new().expect("decoder");
        decoder.timing_samples = vec![
            TimingSample {
                decode: 1_000_000.0,
                total: 1_000_000.0,
                audio: 32.0,
                ..TimingSample::default()
            };
            MAX_TIMING_SAMPLES
        ];
        let fixture = include_bytes!("../testdata/joc.ec3");
        let openjoc_eac3::AccessUnitParse::Complete(length) =
            openjoc_eac3::parse_access_unit_bounds(fixture, false).expect("framing")
        else {
            panic!("complete AU");
        };
        assert_ne!(
            decoder.push_packet(&fixture[..length], None, false, false),
            DecoderStatus::Error
        );
        assert_eq!(decoder.timing_samples.len(), MAX_TIMING_SAMPLES);
        assert!(decoder.performance_summary().decode_mean_ms < 1_000_000.0);
        decoder.reset();
        assert_eq!(decoder.performance_summary().sample_count, 0);
        assert_eq!(decoder.performance_summary().realtime_factor, None);
        assert_ne!(
            decoder.push_packet(&fixture[..length], None, false, false),
            DecoderStatus::Error
        );
        assert_eq!(decoder.performance_summary().sample_count, 1);
    }
}
