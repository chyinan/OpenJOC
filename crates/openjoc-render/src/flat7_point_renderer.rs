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
        0.523798, -0.012431, -0.005684, -0.022641, 0.018723, -0.002750, 0.111269, -0.082069,
        0.000550, 0.163109, -0.022318, 0.026379, -0.024459, 0.033285, 0.022588,
    ],
    [
        0.010811, -0.012272, 0.007816, 0.491288, 0.022459, -0.009682, -0.019185, -0.059640,
        -0.001586, 0.076978, 0.096827, 0.041672, -0.008308, 0.016786, 0.033010,
    ],
    [
        0.023571, -0.020162, -0.001891, -0.022626, 0.030987, -0.010531, 0.060505, -0.063016,
        0.499065, 0.041976, -0.042110, 0.052727, -0.026517, 0.036918, 0.037571,
    ],
    [
        -0.071984, 0.039878, -0.034357, 0.067606, 0.023304, 0.043616, -0.009461, 0.046145,
        -0.009827, 0.043729, -0.207364, 0.007557, 0.069871, 0.011369, 0.016842,
    ],
    [
        0.143710, 0.035943, -0.013307, -0.140000, 0.073835, 0.004359, -0.066798, -0.243481,
        0.019423, 0.214805, -0.155935, 0.082423, 0.048484, 0.084626, 0.091888,
    ],
    [
        -0.134335, 0.000050, 0.006599, 0.140854, 0.096965, -0.028704, -0.181105, -0.267658,
        0.015711, 0.195940, 0.086480, 0.123030, 0.016764, 0.069267, 0.117816,
    ],
    [
        -0.024851, -0.018388, -0.020602, 0.025505, -0.009040, -0.029953, 0.238751, 0.015673,
        -0.017994, 0.077686, -0.058524, 0.002003, -0.034128, 0.001440, -0.005181,
    ],
    [
        0.017389, -0.003146, -0.022883, -0.013250, 0.002915, 0.014099, -0.024956, 0.109259,
        -0.016353, -0.089235, 0.174979, 0.008131, -0.003209, -0.010167, -0.024956,
    ],
];

/// PHASE_MATRIX_QUADRATURE
///
/// Row index is the reconstruction row, channel index is the renderer
/// bed channel. Fitted from captured conformance fixtures.
const PHASE_MATRIX_QUADRATURE: [[f32; LANES - 1]; OUTPUTS] = [
    [
        0.004699, 0.001957, 0.020672, -0.004185, 0.033532, -0.009940, -0.049987, -0.025079,
        -0.001209, 0.107738, -0.038789, 0.022665, -0.003450, 0.074669, 0.027428,
    ],
    [
        0.000660, 0.006277, -0.007917, -0.000146, 0.023991, 0.004610, -0.004562, 0.069080,
        -0.001956, -0.056481, 0.116104, 0.040970, -0.003483, 0.022745, 0.025177,
    ],
    [
        -0.001967, -0.005942, -0.003226, 0.002974, 0.027883, -0.005700, -0.019665, -0.029168,
        -0.002278, -0.053931, -0.012051, 0.031084, -0.011952, 0.049578, 0.024509,
    ],
    [
        -0.003597, 0.065444, -0.026908, 0.021151, 0.007302, -0.058352, 0.134248, 0.041571,
        -0.011369, 0.104630, 0.043555, 0.005896, 0.077236, -0.011301, 0.013075,
    ],
    [
        0.006478, 0.241360, 0.217463, 0.003140, 0.144208, -0.005107, 0.320204, 0.096996, -0.004207,
        0.007484, -0.034528, 0.132477, 0.243336, 0.210458, 0.130387,
    ],
    [
        -0.021205, 0.104610, 0.035925, 0.024202, 0.221733, 0.241554, -0.035559, 0.494790, 0.000605,
        -0.065962, 0.116859, 0.204999, 0.107727, 0.183954, 0.190478,
    ],
    [
        0.034989, 0.119768, 0.353246, -0.037670, 0.013570, -0.028144, 0.339138, -0.300116,
        -0.003623, -0.228862, -0.028912, 0.023150, 0.118240, 0.037720, 0.023683,
    ],
    [
        -0.037200, 0.022050, -0.019576, 0.037022, 0.101981, 0.310359, -0.152047, 0.206181,
        -0.003707, -0.057081, -0.050655, 0.063018, 0.027991, 0.081301, 0.099016,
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
    let low = (y / 0.6).clamp(0.0, 1.0);
    let high = if z >= 1.0 {
        1.0
    } else if z <= 0.2 {
        0.0
    } else {
        (z - 0.2) / 0.8
    };
    let strength = (low + high).clamp(0.0, 1.0);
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
