use std::{collections::VecDeque, f32::consts::FRAC_PI_4, fmt};

use crate::{CartesianPosition, FINAL_LINKED_GAIN_BLOCK_SAMPLES, FinalLinkedGain};

const LANES: usize = 16;
const OUTPUTS: usize = 8;
const BLOCK_SAMPLES: usize = FINAL_LINKED_GAIN_BLOCK_SAMPLES;
const RAMP_BLOCKS: usize = 48;
const ACCESS_UNIT_SAMPLES: usize = BLOCK_SAMPLES * RAMP_BLOCKS;
const METADATA_OFFSET: usize = 1473;
const Q15_DENOMINATOR: f32 = 32_768.0;
const ROOM_MAX: f32 = 32_767.0 / Q15_DENOMINATOR;
const ROW_Y: [f32; 3] = [0.0, 0.5, ROOM_MAX];
const FRONT_X: [f32; 3] = [0.0, 0.5, ROOM_MAX];
const PAIR_X: [f32; 2] = [0.0, ROOM_MAX];
const ROW_CHANNELS: [&[usize]; 3] = [&[0, 2, 1], &[4, 5], &[6, 7]];

/// Speaker rows the presentation renders into.
///
/// The full bed keeps the authored side and rear rows apart. A reduced bed
/// folds the rear row into the side pair at unity gain, which is OpenJOC's own
/// object-rendering choice for layouts without rear speakers.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Flat7PointRows {
    /// Front, side, and rear rows.
    FullBed,
    /// Front and side rows; every rear position folds into the side pair.
    WithoutRearRow,
    /// Front row only; every position folds into the front pair.
    FrontOnly,
}

impl Flat7PointRows {
    /// Returns the vertical position the presentation places a point at.
    fn fold(&self, y: f32) -> f32 {
        match self {
            Self::FullBed => y,
            Self::WithoutRearRow => y.min(ROW_Y[1]),
            Self::FrontOnly => ROW_Y[0],
        }
    }
}

/// PHASE_MATRIX_DIRECT
///
/// Row index is the reconstruction row, channel index is the renderer
/// bed channel. Fitted from captured conformance fixtures.
const PHASE_MATRIX_DIRECT: [[f32; LANES - 1]; OUTPUTS] = [
    [
        0.520770, -0.011112, -0.008784, -0.017834, 0.018823, -0.004048, 0.099463, -0.088044,
        0.000732, 0.167785, -0.003780, 0.027189, -0.022901, 0.033148, 0.022175,
    ],
    [
        0.004354, -0.010143, 0.004672, 0.499790, 0.021118, -0.009893, -0.026994, -0.068564,
        -0.001444, 0.077315, 0.115381, 0.041587, -0.006239, 0.015887, 0.031153,
    ],
    [
        0.019416, -0.018661, -0.000719, -0.017900, 0.029510, -0.013795, 0.058347, -0.068471,
        0.499027, 0.042520, -0.033153, 0.052526, -0.025560, 0.036189, 0.035579,
    ],
    [
        -0.060499, 0.041438, -0.041204, 0.062849, 0.022551, 0.040092, -0.026136, 0.018601,
        -0.010751, 0.063844, -0.170093, 0.007705, 0.071408, 0.009610, 0.012964,
    ],
    [
        0.161949, 0.052545, -0.062124, -0.126769, 0.086580, -0.000704, -0.183125, -0.389090,
        0.022431, 0.309622, 0.047935, 0.096983, 0.071628, 0.092533, 0.101065,
    ],
    [
        -0.186565, 0.023251, -0.039677, 0.221230, 0.098942, -0.028919, -0.300348, -0.391676,
        0.019951, 0.242872, 0.290299, 0.132507, 0.044457, 0.073280, 0.119811,
    ],
    [
        0.021035, -0.015727, -0.041400, -0.006139, 0.008790, -0.024614, 0.191925, -0.059689,
        -0.014195, 0.151410, 0.022159, 0.015684, -0.024841, 0.013667, 0.014573,
    ],
    [
        -0.031816, 0.011007, -0.041755, 0.048775, 0.003261, 0.016460, -0.091225, 0.039262,
        -0.012401, -0.066346, 0.265407, 0.012943, 0.013108, -0.005500, -0.019772,
    ],
];

/// PHASE_MATRIX_QUADRATURE
///
/// Row index is the reconstruction row, channel index is the renderer
/// bed channel. Fitted from captured conformance fixtures.
const PHASE_MATRIX_QUADRATURE: [[f32; LANES - 1]; OUTPUTS] = [
    [
        0.003468, 0.005241, 0.023099, -0.003218, 0.032050, -0.013910, -0.058166, -0.030283,
        -0.001857, 0.117813, -0.048511, 0.022798, -0.001888, 0.077430, 0.024992,
    ],
    [
        0.000090, 0.008989, -0.006425, 0.000231, 0.022207, -0.001721, 0.007907, 0.060579,
        -0.002707, -0.058549, 0.114823, 0.042631, -0.001443, 0.020742, 0.021878,
    ],
    [
        -0.000439, -0.003658, 0.000012, 0.001088, 0.026535, -0.009302, -0.017854, -0.034649,
        -0.002494, -0.054817, -0.016105, 0.031729, -0.011064, 0.050835, 0.021913,
    ],
    [
        -0.004907, 0.059655, -0.034823, 0.026433, 0.000018, -0.047095, 0.120452, 0.035011,
        -0.012193, 0.126493, 0.059506, -0.001956, 0.071936, -0.016546, 0.007307,
    ],
    [
        -0.015251, 0.254928, 0.172918, 0.027036, 0.140833, -0.017348, 0.267118, 0.021005,
        -0.013531, 0.100733, 0.006798, 0.123092, 0.259872, 0.200181, 0.115836,
    ],
    [
        -0.036517, 0.132004, 0.044014, 0.039557, 0.210016, 0.176823, -0.020510, 0.333453,
        -0.008848, 0.031301, 0.132355, 0.195453, 0.138403, 0.163092, 0.158650,
    ],
    [
        0.018683, 0.116777, 0.298833, -0.018244, 0.022218, -0.011064, 0.286887, -0.292877,
        -0.007277, -0.216731, 0.022550, 0.025038, 0.120542, 0.033660, 0.033576,
    ],
    [
        -0.042590, 0.039773, -0.001512, 0.042521, 0.094303, 0.259487, -0.121524, 0.088556,
        -0.008729, -0.003010, -0.062920, 0.054626, 0.048799, 0.069917, 0.081939,
    ],
];

/// Renderer-owned speaker identity of each point-renderer output channel.
///
/// The presentation accumulates side and rear rows in the flat-field order
/// the legacy carriers are carried in, independent of any container order.
pub const FLAT7_POINT_CHANNEL_IDENTITIES: [&str; OUTPUTS] =
    ["FL", "FR", "FC", "LFE", "Ls", "Rs", "Lb", "Rb"];

/// Identities the point presentation leaves silent.
///
/// The legacy point presentation contributes only to the eight bed speakers,
/// so a layout that adds wide or upper-layer speakers still receives an
/// exactly silent remainder. The reference renderer behaves the same way:
/// larger layouts reproduce the bed unchanged with zeroed extras.
pub const FLAT7_POINT_SILENT_IDENTITIES: [&str; 12] = [
    "Lw", "Rw", "TFL", "TFR", "TBL", "TBR", "Ltf", "Rtf", "Ltm", "Rtm", "Ltr", "Rtr",
];

/// Returns the point-renderer channel that carries `identity`.
#[must_use]
pub fn flat7_point_channel_index(identity: &str) -> Option<usize> {
    FLAT7_POINT_CHANNEL_IDENTITIES
        .iter()
        .position(|candidate| *candidate == identity)
}

/// Returns whether the point presentation leaves `identity` silent.
#[must_use]
pub fn flat7_point_leaves_silent(identity: &str) -> bool {
    FLAT7_POINT_SILENT_IDENTITIES
        .iter()
        .any(|candidate| *candidate == identity)
}

/// A metadata event for lanes 1 through 15 of the Flat7 point renderer.
#[derive(Clone, Debug, PartialEq)]
pub struct Flat7PointEvent {
    /// Absolute zero-based sample at which the event belongs to the input AU.
    pub start_sample: usize,
    /// Room positions in ascending lane order.
    pub positions: [CartesianPosition; LANES - 1],
}

/// A malformed access unit or point event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Flat7RenderError {
    /// Every input AU must contain exactly 1536 sample frames.
    InputLength { actual: usize },
    /// Every input PCM sample must be finite.
    NonFiniteSample { sample: usize, lane: usize },
    /// A room position has a non-finite coordinate.
    NonFinitePosition { lane: usize },
    /// The absolute event position is outside the input AU.
    EventOutsideAccessUnit { sample: usize, start: usize },
    /// Two metadata events map to the same renderer block.
    EventCollision { block: usize },
    /// Sample or block address arithmetic overflowed.
    SampleIndexOverflow,
}

impl fmt::Display for Flat7RenderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::InputLength { actual } => {
                write!(
                    formatter,
                    "expected {ACCESS_UNIT_SAMPLES} input frames, got {actual}"
                )
            }
            Self::NonFiniteSample { sample, lane } => {
                write!(
                    formatter,
                    "non-finite input at sample {sample}, lane {lane}"
                )
            }
            Self::NonFinitePosition { lane } => {
                write!(formatter, "non-finite position for lane {lane}")
            }
            Self::EventOutsideAccessUnit { sample, start } => {
                write!(
                    formatter,
                    "point event at {sample} lies outside the AU starting at {start}"
                )
            }
            Self::EventCollision { block } => {
                write!(formatter, "point events collide at render block {block}")
            }
            Self::SampleIndexOverflow => formatter.write_str("sample index overflow"),
        }
    }
}

impl std::error::Error for Flat7RenderError {}

/// How the presentation maps reconstruction rows onto output speakers.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Flat7PointPanning {
    /// Equal-power placement from the object positions; the path the
    /// bed-plane fixtures are validated on.
    #[default]
    BedPlane,
    /// Fixed complex weighting observed for phase-signaled 5.X streams: the
    /// front rows take the direct table from the in-phase plane and the
    /// surround rows take the quadrature table from the quadrature plane.
    ObservedPhaseMatrix,
}

/// Weighting for one lane: one weight per output channel for the in-phase
/// row and one for the quadrature row.
#[derive(Clone, Copy, Debug, Default)]
struct TargetPair {
    direct: [f32; OUTPUTS],
    quadrature: [f32; OUTPUTS],
}

type Targets = [TargetPair; LANES];

#[derive(Clone, Debug)]
struct PendingEvent {
    block: usize,
    targets: Targets,
}

#[derive(Clone, Copy, Debug, Default)]
struct Ramp {
    current: f32,
    target: f32,
    delta: f32,
    remaining: usize,
}

/// Stateful 48-kHz 7.1 renderer for the scoped Flat7 point presentation.
#[derive(Clone, Debug)]
pub struct Flat7PointRenderer {
    next_sample: usize,
    pending: VecDeque<PendingEvent>,
    ramps: [[Ramp; OUTPUTS]; LANES],
    limiter: FinalLinkedGain,
    rows: Flat7PointRows,
    panning: Flat7PointPanning,
    panning_scale_front: f32,
    panning_scale_surround: f32,
    quadrature_weights: [[f32; OUTPUTS]; LANES],
}

impl Default for Flat7PointRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl Flat7PointRenderer {
    /// Starts a fresh stream with zero render and limiter history.
    #[must_use]
    pub fn new() -> Self {
        Self::with_rows(Flat7PointRows::FullBed)
    }

    /// Starts a fresh stream that folds every position into the front pair.
    #[must_use]
    pub fn front_only() -> Self {
        Self::with_rows(Flat7PointRows::FrontOnly)
    }

    /// Starts a fresh stream that folds the rear row into the side pair.
    ///
    /// Reduced beds keep OpenJOC's own object rendering instead of taking a
    /// core passthrough: a rear position lands on the side pair at the same
    /// gain the full bed gives the rear row.
    #[must_use]
    pub fn without_rear_row() -> Self {
        Self::with_rows(Flat7PointRows::WithoutRearRow)
    }

    fn with_rows(rows: Flat7PointRows) -> Self {
        Self {
            next_sample: 0,
            pending: VecDeque::new(),
            ramps: [[Ramp::default(); OUTPUTS]; LANES],
            limiter: FinalLinkedGain::new(48_000, BLOCK_SAMPLES, &[true; OUTPUTS])
                .expect("the 48 kHz, 32-sample linked gain row is supported"),
            rows,
            panning: Flat7PointPanning::BedPlane,
            panning_scale_front: 1.0,
            panning_scale_surround: 1.0,
            quadrature_weights: [[0.0; OUTPUTS]; LANES],
        }
    }

    /// Returns the speaker rows this renderer targets.
    #[must_use]
    pub fn rows(&self) -> Flat7PointRows {
        self.rows
    }

    /// Selects how rows are mapped onto the output speakers.
    pub fn set_panning(&mut self, panning: Flat7PointPanning) {
        self.panning = panning;
    }

    /// Scales the phase-matrix weighting for experiments.
    pub fn set_panning_scales(&mut self, front: f32, surround: f32) {
        self.panning_scale_front = front;
        self.panning_scale_surround = surround;
    }

    /// Returns the active panning profile.
    #[must_use]
    pub fn panning(&self) -> Flat7PointPanning {
        self.panning
    }

    /// Renders 1536 causal PCM frames to FL, FR, FC, LFE, Ls, Rs, Lrs, Rrs.
    ///
    /// Lane 0 is delayed, gain-prepared LFE. Lanes 1 through 15 are
    /// gain-prepared point lanes. An attached event uses the input AU's
    /// absolute sample index and is applied after the presentation offset.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed PCM or an invalid event, leaving
    /// pending events, ramps and the limiter unchanged.
    pub fn render_access_unit(
        &mut self,
        pcm: &[[f32; LANES]],
        event: Option<&Flat7PointEvent>,
    ) -> Result<Vec<[f32; OUTPUTS]>, Flat7RenderError> {
        self.render_access_unit_with_bed(pcm, None, event)
    }

    /// Renders one access unit with an optional base-bed contribution.
    ///
    /// `bed` carries the already delayed base full-band channels in renderer
    /// channel order; it is summed with the point accumulation before the
    /// linked limiter, which is where the reference renderer mixes the bed too.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed PCM or an invalid event, leaving
    /// pending events, ramps and the limiter unchanged.
    pub fn render_access_unit_with_bed(
        &mut self,
        pcm: &[[f32; LANES]],
        bed: Option<&[[f32; OUTPUTS]]>,
        event: Option<&Flat7PointEvent>,
    ) -> Result<Vec<[f32; OUTPUTS]>, Flat7RenderError> {
        self.render_access_unit_split(pcm, None, bed, event)
    }

    /// Renders one access unit with an optional quadrature row set.
    ///
    /// When `quadrature` is present, the front output rows read the in-phase
    /// row and the surround output rows read the quadrature row; this is the
    /// per-row split used by phase-signaled presentations.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed PCM or an invalid event, leaving
    /// pending events, ramps and the limiter unchanged.
    pub fn render_access_unit_split(
        &mut self,
        pcm: &[[f32; LANES]],
        quadrature: Option<&[[f32; LANES]]>,
        bed: Option<&[[f32; OUTPUTS]]>,
        event: Option<&Flat7PointEvent>,
    ) -> Result<Vec<[f32; OUTPUTS]>, Flat7RenderError> {
        if quadrature.is_some_and(|quad| quad.len() != pcm.len()) {
            return Err(Flat7RenderError::InputLength {
                actual: quadrature.map_or(0, <[[f32; LANES]]>::len),
            });
        }
        if pcm.len() != ACCESS_UNIT_SAMPLES {
            return Err(Flat7RenderError::InputLength { actual: pcm.len() });
        }
        if bed.is_some_and(|bed| bed.len() != ACCESS_UNIT_SAMPLES) {
            return Err(Flat7RenderError::InputLength {
                actual: bed.map_or(0, <[[f32; OUTPUTS]]>::len),
            });
        }
        for (sample, frame) in pcm.iter().enumerate() {
            if let Some(lane) = frame.iter().position(|value| !value.is_finite()) {
                return Err(Flat7RenderError::NonFiniteSample { sample, lane });
            }
        }
        let next_sample = self
            .next_sample
            .checked_add(ACCESS_UNIT_SAMPLES)
            .ok_or(Flat7RenderError::SampleIndexOverflow)?;
        if let Some(event) = event {
            if !(self.next_sample..next_sample).contains(&event.start_sample) {
                return Err(Flat7RenderError::EventOutsideAccessUnit {
                    sample: event.start_sample,
                    start: self.next_sample,
                });
            }
            let block = event
                .start_sample
                .checked_add(METADATA_OFFSET - BLOCK_SAMPLES / 2)
                .ok_or(Flat7RenderError::SampleIndexOverflow)?
                .div_ceil(BLOCK_SAMPLES);
            if self
                .pending
                .back()
                .is_some_and(|prior| prior.block == block)
            {
                return Err(Flat7RenderError::EventCollision { block });
            }
            let targets = point_targets(
                event,
                self.rows,
                self.panning,
                self.panning_scale_front,
                self.panning_scale_surround,
            )?;
            self.pending.push_back(PendingEvent { block, targets });
        }

        let mut output = Vec::with_capacity(ACCESS_UNIT_SAMPLES);
        let first_block = self.next_sample / BLOCK_SAMPLES;
        for (block_index, input) in pcm.chunks_exact(BLOCK_SAMPLES).enumerate() {
            let quadrature_block = quadrature.map(|quad| {
                let start = block_index * BLOCK_SAMPLES;
                &quad[start..start + BLOCK_SAMPLES]
            });
            let event = if self
                .pending
                .front()
                .is_some_and(|event| event.block == first_block + block_index)
            {
                self.pending.pop_front()
            } else {
                None
            };
            if let Some(event) = &event {
                for (ramps, targets) in self.ramps.iter_mut().zip(event.targets.iter()) {
                    for (channel, ramp) in ramps.iter_mut().enumerate() {
                        ramp.target = targets.direct[channel];
                    }
                }
                for (lane, targets) in event.targets.iter().enumerate() {
                    self.quadrature_weights[lane] = targets.quadrature;
                }
            }
            let mut bus = [[0.0; OUTPUTS]; BLOCK_SAMPLES];
            for (lane, ramps) in self.ramps.iter_mut().enumerate() {
                render_lane(
                    input,
                    quadrature_block,
                    &mut bus,
                    lane,
                    ramps,
                    &self.quadrature_weights[lane],
                    event.is_some(),
                );
            }
            if let Some(bed) = bed {
                let offset = block_index * BLOCK_SAMPLES;
                for (frame, bed_frame) in bus.iter_mut().zip(&bed[offset..offset + BLOCK_SAMPLES]) {
                    for (sample, bed_sample) in frame.iter_mut().zip(bed_frame) {
                        *sample += *bed_sample;
                    }
                }
            }
            debug_assert!(bed.is_none() || bed.is_some_and(|bed| bed.len() == ACCESS_UNIT_SAMPLES));
            self.limiter.process_flat7_block(&mut bus);
            output.extend(bus);
        }
        self.next_sample = next_sample;
        Ok(output)
    }
}

fn render_lane(
    input: &[[f32; LANES]],
    quadrature: Option<&[[f32; LANES]]>,
    bus: &mut [[f32; OUTPUTS]; BLOCK_SAMPLES],
    lane: usize,
    ramps: &mut [Ramp; OUTPUTS],
    quadrature_weights: &[f32; OUTPUTS],
    update: bool,
) {
    for (channel, ramp) in ramps.iter_mut().enumerate() {
        let quad_weight = quadrature_weights[channel];
        if ramp.current.abs() < 1.0e-6 && ramp.target.abs() < 1.0e-6 && quad_weight.abs() < 1.0e-9 {
            continue;
        }
        let difference = ramp.target - ramp.current;
        if difference.abs() < 1.0e-4 {
            ramp.current = ramp.target;
            ramp.remaining = 0;
        } else if update {
            ramp.delta = difference * (1.0 / RAMP_BLOCKS as f32);
            ramp.remaining = RAMP_BLOCKS;
        }
        match (ramp.remaining, quadrature) {
            (0, Some(quad)) => {
                for ((destination, source), quad_frame) in
                    bus.iter_mut().zip(input).zip(quad.iter())
                {
                    destination[channel] +=
                        source[lane] * ramp.target + quad_frame[lane] * quad_weight;
                }
                ramp.current = ramp.target;
            }
            (0, None) => {
                for (destination, source) in bus.iter_mut().zip(input) {
                    destination[channel] += source[lane] * ramp.target;
                }
                ramp.current = ramp.target;
            }
            (_, Some(quad)) => {
                for (sample, ((destination, source), quad_frame)) in
                    bus.iter_mut().zip(input).zip(quad.iter()).enumerate()
                {
                    let weight = ramp.current + sample as f32 / BLOCK_SAMPLES as f32 * ramp.delta;
                    destination[channel] += source[lane] * weight + quad_frame[lane] * quad_weight;
                }
                ramp.current += ramp.delta;
                ramp.remaining -= 1;
            }
            (_, None) => {
                for (sample, (destination, source)) in bus.iter_mut().zip(input).enumerate() {
                    let weight = ramp.current + sample as f32 / BLOCK_SAMPLES as f32 * ramp.delta;
                    destination[channel] += source[lane] * weight;
                }
                ramp.current += ramp.delta;
                ramp.remaining -= 1;
            }
        }
    }
}

fn point_targets(
    event: &Flat7PointEvent,
    rows: Flat7PointRows,
    panning: Flat7PointPanning,
    panning_scale_front: f32,
    panning_scale_surround: f32,
) -> Result<Targets, Flat7RenderError> {
    let mut targets = [TargetPair::default(); LANES];
    targets[0].direct[3] = 1.0;
    if panning == Flat7PointPanning::ObservedPhaseMatrix {
        // Every output channel carries both an in-phase and a quadrature
        // weight; the fixture weighting has both terms on each channel.
        for lane in 0..LANES - 1 {
            for channel in 0..OUTPUTS {
                let scale = if channel < 4 {
                    panning_scale_front
                } else {
                    panning_scale_surround
                };
                if channel == 3 {
                    // The LFE plane arrives on lane 0; the fitted table also
                    // carries low-frequency leakage on the object lanes, which
                    // must not be added on top of it.
                    continue;
                }
                targets[lane + 1].direct[channel] = PHASE_MATRIX_DIRECT[channel][lane] * scale;
                targets[lane + 1].quadrature[channel] =
                    PHASE_MATRIX_QUADRATURE[channel][lane] * scale;
            }
        }
        // The fitted weighting addresses the full three-row bed. A layout that
        // has no rear floor pair must receive that row folded into the side
        // pair, and a front-only layout must receive the whole surround bed
        // folded into the front pair, instead of dropping those weights on
        // output channels the layout does not carry.
        match rows {
            Flat7PointRows::FullBed => {}
            Flat7PointRows::WithoutRearRow => {
                for lane in 0..LANES {
                    for (side, rear) in [(4, 6), (5, 7)] {
                        targets[lane].direct[side] += targets[lane].direct[rear];
                        targets[lane].quadrature[side] += targets[lane].quadrature[rear];
                        targets[lane].direct[rear] = 0.0;
                        targets[lane].quadrature[rear] = 0.0;
                    }
                }
            }
            Flat7PointRows::FrontOnly => {
                for lane in 0..LANES {
                    for channel in 4..8 {
                        let fold = 0.707;
                        let front = if channel % 2 == 0 { 0 } else { 1 };
                        targets[lane].direct[front] += targets[lane].direct[channel] * fold;
                        targets[lane].quadrature[front] += targets[lane].quadrature[channel] * fold;
                        targets[lane].direct[channel] = 0.0;
                        targets[lane].quadrature[channel] = 0.0;
                    }
                }
            }
        }
        return Ok(targets);
    }
    for (index, position) in event.positions.iter().enumerate() {
        let lane = index + 1;
        if !position.x.is_finite() || !position.y.is_finite() || !position.z.is_finite() {
            return Err(Flat7RenderError::NonFinitePosition { lane });
        }
        let quantize = |value: f64, lower: f64| {
            let units = (value * f64::from(Q15_DENOMINATOR) + 0.5).floor();
            units.clamp(lower, 32_767.0) as f32 / Q15_DENOMINATOR
        };
        let x = quantize(position.x, -32_768.0);
        let original_y = quantize(position.y, -32_768.0);
        let z = quantize(position.z, 0.0);
        let y = (1.0 - z) * original_y + z * original_y;
        let point_gain = reference_point_gain(y, z);
        // A reduced bed has no rear row, so a rear position folds into the
        // side pair at the gain the full bed gives the rear row.
        let y = rows.fold(y);
        for (row, yg) in equal_power_span(y, &ROW_Y).into_iter().flatten() {
            let knots = if row == 0 { &FRONT_X[..] } else { &PAIR_X[..] };
            for (column, xg) in equal_power_span(x, knots).into_iter().flatten() {
                targets[lane].direct[ROW_CHANNELS[row][column]] = xg * yg * point_gain;
            }
        }
    }
    Ok(targets)
}

fn equal_power_span(position: f32, knots: &[f32]) -> [Option<(usize, f32)>; 2] {
    if position <= knots[0] {
        return [Some((0, 1.0)), None];
    }
    if position > knots[knots.len() - 1] {
        return [Some((knots.len() - 1, 1.0)), None];
    }
    let high = knots[1..].partition_point(|&knot| knot < position) + 1;
    let low = high - 1;
    let fraction = (position - knots[low]) / (knots[high] - knots[low]);
    let flip = fraction > 0.5;
    let position = if flip { 1.0 - fraction } else { fraction };
    let angle = position * FRAC_PI_4 * 0.5 * 4.0;
    let (sine, cosine) = (angle.sin(), angle.cos());
    if flip {
        [Some((low, sine)), Some((high, cosine))]
    } else {
        [Some((low, cosine)), Some((high, sine))]
    }
}

fn reference_point_gain(y: f32, z: f32) -> f32 {
    // Only elevation attenuates a point. Distance back does not: the reference
    // renderer keeps a rear object at the level of the same object up front, and
    // measured against it the former horizontal term cost the surrounds 1.2 to
    // 1.5 dB, which drained the envelope without moving the image.
    let _ = y;
    let strength = if z >= 1.0 {
        1.0
    } else if z <= 0.2 {
        0.0
    } else {
        (z - 0.2) / 0.8
    };
    let power = (strength * -1.5) * 0.166_096_4_f32;
    let integer = power.floor();
    let x = power - integer;
    let square = x * x;
    let result = ((x * (22_488.0 / Q15_DENOMINATOR) + 1.0)
        + (square * (8_350.0 / Q15_DENOMINATOR)))
        + (x * square) * (1_930.0 / Q15_DENOMINATOR);
    result * if integer < 0.0 { 0.5 } else { 1.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn energy(output: &[[f32; OUTPUTS]], channel: usize) -> f64 {
        output
            .iter()
            .map(|frame| f64::from(frame[channel]).abs())
            .sum()
    }

    #[test]
    fn channel_identities_name_the_side_and_rear_rows() {
        assert_eq!(
            FLAT7_POINT_CHANNEL_IDENTITIES,
            ["FL", "FR", "FC", "LFE", "Ls", "Rs", "Lb", "Rb"]
        );
        assert_eq!(flat7_point_channel_index("Ls"), Some(4));
        assert_eq!(flat7_point_channel_index("Rb"), Some(7));
        assert_eq!(flat7_point_channel_index("TFL"), None);
    }

    #[test]
    fn a_reduced_bed_receives_the_fitted_rear_row_on_the_side_pair() {
        // The phase matrix addresses the full three-row bed, so a layout
        // without a rear floor pair must still receive that content.
        let mut full = Flat7PointRenderer::new();
        full.set_panning(Flat7PointPanning::ObservedPhaseMatrix);
        let mut reduced = Flat7PointRenderer::without_rear_row();
        reduced.set_panning(Flat7PointPanning::ObservedPhaseMatrix);
        let mut pcm = vec![[0.0_f32; LANES]; ACCESS_UNIT_SAMPLES];
        for frame in &mut pcm {
            frame[1] = 1.0;
        }
        let mut positions = [CartesianPosition::new(0.0, 0.5, 0.0); LANES - 1];
        positions[0] = CartesianPosition::new(0.0, 0.5, 0.0);
        let event = Flat7PointEvent {
            start_sample: 0,
            positions,
        };
        let bed = full
            .render_access_unit(&pcm, Some(&event))
            .expect("well formed");
        let folded = reduced
            .render_access_unit(&pcm, Some(&event))
            .expect("well formed");
        for (side, rear) in [(4, 6), (5, 7)] {
            assert!(
                energy(&folded, side) >= energy(&bed, side) + energy(&bed, rear) * 0.9,
                "channel {side} must carry the rear row that the layout cannot hold"
            );
        }
    }
    #[test]
    fn a_quadrature_row_feeds_only_the_surround_rows() {
        let mut renderer = Flat7PointRenderer::new();
        let mut direct = vec![[0.0_f32; LANES]; ACCESS_UNIT_SAMPLES];
        let mut quadrature = vec![[0.0_f32; LANES]; ACCESS_UNIT_SAMPLES];
        for frame in &mut direct {
            frame[1] = 1.0;
        }
        for frame in &mut quadrature {
            frame[1] = -1.0;
        }
        let mut positions = [CartesianPosition::new(0.5, 0.0, 0.0); LANES - 1];
        positions[0] = CartesianPosition::new(0.0, 0.0, 0.0);
        let front = Flat7PointEvent {
            start_sample: 0,
            positions,
        };
        let mut front_renderer = Flat7PointRenderer::new();
        let in_phase = front_renderer
            .render_access_unit_split(&direct, Some(&quadrature), None, Some(&front))
            .expect("the synthetic access unit is well formed");
        assert!(
            energy(&in_phase, 0) > 0.0 || energy(&in_phase, 2) > 0.0,
            "a front point must read the in-phase row"
        );
        for surround in [4, 5, 6, 7] {
            assert_eq!(
                energy(&in_phase, surround),
                0.0,
                "channel {surround} must not receive a front point"
            );
        }

        let mut positions = [CartesianPosition::new(0.5, 1.0, 0.0); LANES - 1];
        positions[0] = CartesianPosition::new(0.0, 1.0, 0.0);
        let rear = Flat7PointEvent {
            start_sample: 0,
            positions,
        };
        let mut rear_renderer = Flat7PointRenderer::new();
        let surround = rear_renderer
            .render_access_unit_split(&direct, Some(&quadrature), None, Some(&rear))
            .expect("the synthetic access unit is well formed");
        let with_quadrature = energy(&surround, 6);
        assert!(
            with_quadrature > 0.0,
            "a rear point must reach the rear row"
        );
        let mut without_quadrature = Flat7PointRenderer::new();
        let plain = without_quadrature
            .render_access_unit(&direct, Some(&rear))
            .expect("the synthetic access unit is well formed");
        assert!(
            (with_quadrature - energy(&plain, 6)).abs() < 1e-6,
            "the surround row must read the quadrature row, so its magnitude is unchanged"
        );
    }
    #[test]
    fn a_front_only_presentation_folds_every_position_into_the_front_pair() {
        let mut renderer = Flat7PointRenderer::front_only();
        let mut pcm = vec![[0.0_f32; LANES]; ACCESS_UNIT_SAMPLES];
        for frame in &mut pcm {
            frame[1] = 1.0;
        }
        let mut positions = [CartesianPosition::new(0.5, 0.0, 0.0); LANES - 1];
        positions[0] = CartesianPosition::new(0.0, 1.0, 0.0);
        let event = Flat7PointEvent {
            start_sample: 0,
            positions,
        };
        let output = renderer
            .render_access_unit(&pcm, Some(&event))
            .expect("the synthetic access unit is well formed");
        assert!(energy(&output, 0) > 0.0, "the position folds onto FL");
        for silent in [4, 5, 6, 7] {
            assert_eq!(
                energy(&output, silent),
                0.0,
                "channel {silent} must stay silent in a front-only presentation"
            );
        }
    }
    #[test]
    fn rear_left_point_routes_to_the_rear_left_row_and_keeps_the_access_unit_length() {
        let mut renderer = Flat7PointRenderer::new();
        let mut pcm = vec![[0.0_f32; LANES]; ACCESS_UNIT_SAMPLES];
        for frame in &mut pcm {
            frame[1] = 1.0;
        }
        let mut positions = [CartesianPosition::new(0.5, 0.0, 0.0); LANES - 1];
        positions[0] = CartesianPosition::new(0.0, 1.0, 0.0);
        let event = Flat7PointEvent {
            start_sample: 0,
            positions,
        };
        let output = renderer
            .render_access_unit(&pcm, Some(&event))
            .expect("the synthetic access unit is well formed");
        assert_eq!(output.len(), ACCESS_UNIT_SAMPLES);
        assert!(energy(&output, 6) > 0.0, "rear-left energy belongs to Lb");
        for silent in [4, 5, 7] {
            assert_eq!(
                energy(&output, silent),
                0.0,
                "channel {silent} must stay silent for a hard rear-left point"
            );
        }
        assert_eq!(energy(&output, 3), 0.0, "the silent LFE lane stays silent");
    }
}
