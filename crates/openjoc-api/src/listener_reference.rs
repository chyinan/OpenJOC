//! Optional, device-independent reference calibration for listener orientation.
//!
//! This control-side helper accepts already mapped OpenJOC orientations. It
//! does not read a clock, acquire samples, prepare filters, or render audio.
//! The caller owns sample delivery, playback state and stream/resource epochs.

use crate::ListenerOrientation;
use std::{fmt, time::Duration};

/// Which component of the reference rotation may adapt after stillness.
///
/// Both modes use the complete 3D orientation when determining stillness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecenterScope {
    /// Adapt the horizontal heading around the scene's +Z axis. Preserve
    /// the tilt of the calibrated reference; do not infer gravity or a screen.
    Heading,
    /// Adapt the reference along the shortest three-dimensional rotation.
    Full,
}

/// Reference policy chosen explicitly by the caller. No session uses this
/// helper by default.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ListenerReferenceMode {
    /// Keep the initial or most recent manually calibrated reference.
    WorldLocked,
    /// Adapt only during continuous active playout and fresh, still samples.
    Adaptive {
        scope: RecenterScope,
        /// Continuous stillness required before adaptation, in monotonic time.
        dwell: Duration,
        /// Exponential adaptation time constant.
        time_constant: Duration,
        /// Maximum angular departure from the stillness anchor, in radians.
        stillness_angle: f64,
    },
}

/// Invalid parameters or inconsistent clock/sample input. Rejected calls leave
/// the controller unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ListenerReferenceError {
    ZeroPoseAge,
    ZeroDwell,
    ZeroTimeConstant,
    InvalidStillnessAngle,
    ClockWentBackwards,
    FutureSample,
    StaleSample,
    NonIncreasingSample,
    SampleBeforeDiscontinuity,
    SampleBeforeRecenter,
    InvalidRecenterTime,
}

impl fmt::Display for ListenerReferenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ZeroPoseAge => "maximum pose age must be nonzero",
            Self::ZeroDwell => "adaptive dwell must be nonzero",
            Self::ZeroTimeConstant => "adaptive time constant must be nonzero",
            Self::InvalidStillnessAngle => "stillness angle must be finite and strictly between zero and pi radians",
            Self::ClockWentBackwards => "host monotonic time went backwards",
            Self::FutureSample => "pose sample is in the future",
            Self::StaleSample => "pose sample exceeds maximum age",
            Self::NonIncreasingSample => "pose sample time did not increase",
            Self::SampleBeforeDiscontinuity => "pose sample predates the playout discontinuity",
            Self::SampleBeforeRecenter => "pose sample predates the manual recenter request",
            Self::InvalidRecenterTime => "manual recenter time is outside the current interval or is not newer than the previous request",
        })
    }
}

impl std::error::Error for ListenerReferenceError {}

#[derive(Clone, Copy, Debug)]
struct TimedPose {
    at: Duration,
    pose: ListenerOrientation,
}

/// Stores a physical reference separately from any rendering session.
///
/// All time values use the same caller-supplied monotonic timebase, unrelated
/// to media PTS, decode-ahead, or audio sample count. No pose is fabricated
/// before calibration or after samples become stale. The caller may hold the
/// last applied renderer orientation or explicitly disable tracking when this
/// helper reports unavailability.
///
/// Input must already be an active listener-local-to-scene rotation in
/// OpenJOC axes (+X right, +Y forward, +Z up). For heading adaptation, +Z must
/// be the desired vertical reference. Device/coordinate mapping, sample
/// freshness watchdogs, prepared-update submission and resource retirement
/// remain caller responsibilities.
#[derive(Debug)]
pub struct ListenerReferenceController {
    mode: ListenerReferenceMode,
    max_pose_age: Duration,
    reference: Option<ListenerOrientation>,
    latest: Option<TimedPose>,
    last_sample_time: Option<Duration>,
    still_anchor: Option<TimedPose>,
    playing_since: Option<Duration>,
    last_host_time: Option<Duration>,
    sample_floor: Option<Duration>,
    pending_center: Option<Duration>,
    last_center_request: Option<Duration>,
}

type Result<T> = std::result::Result<T, ListenerReferenceError>;

fn validate_mode(mode: ListenerReferenceMode) -> Result<()> {
    if let ListenerReferenceMode::Adaptive {
        dwell,
        time_constant,
        stillness_angle,
        ..
    } = mode
    {
        if dwell.is_zero() {
            return Err(ListenerReferenceError::ZeroDwell);
        }
        if time_constant.is_zero() {
            return Err(ListenerReferenceError::ZeroTimeConstant);
        }
        if !stillness_angle.is_finite()
            || stillness_angle <= 0.0
            || stillness_angle >= std::f64::consts::PI
        {
            return Err(ListenerReferenceError::InvalidStillnessAngle);
        }
    }
    Ok(())
}

impl ListenerReferenceController {
    /// Create an uncalibrated controller. The first accepted pose becomes
    /// the reference. `max_pose_age` bounds both sample age and the interval
    /// between consecutive samples that can count toward stillness.
    pub fn new(mode: ListenerReferenceMode, max_pose_age: Duration) -> Result<Self> {
        if max_pose_age.is_zero() {
            return Err(ListenerReferenceError::ZeroPoseAge);
        }
        validate_mode(mode)?;
        Ok(Self {
            mode,
            max_pose_age,
            reference: None,
            latest: None,
            last_sample_time: None,
            still_anchor: None,
            playing_since: None,
            last_host_time: None,
            sample_floor: None,
            pending_center: None,
            last_center_request: None,
        })
    }

    fn check_time(&self, now: Duration) -> Result<()> {
        if self.last_host_time.is_some_and(|last| now < last) {
            return Err(ListenerReferenceError::ClockWentBackwards);
        }
        Ok(())
    }

    /// Explicitly change the reference policy without changing the calibrated
    /// reference. A new policy starts a new stillness interval; it never
    /// recalibrates or emits a different pose just because it was selected.
    pub fn set_mode(&mut self, mode: ListenerReferenceMode, now: Duration) -> Result<()> {
        self.check_time(now)?;
        validate_mode(mode)?;
        if self.mode != mode {
            self.mode = mode;
            self.still_anchor = None;
            if self.playing_since.is_some() {
                self.playing_since = Some(now);
            }
        }
        self.last_host_time = Some(now);
        Ok(())
    }

    /// Report actual playout activity. Pausing or resuming clears the current
    /// stillness interval but preserves reference and last pose. Repeated
    /// notifications of the same state do not restart the interval.
    pub fn set_playout_active(&mut self, active: bool, now: Duration) -> Result<()> {
        self.check_time(now)?;
        if self.playing_since.is_some() != active {
            self.playing_since = active.then_some(now);
            self.still_anchor = None;
        }
        self.last_host_time = Some(now);
        Ok(())
    }

    /// Recalibrate on the first subsequent accepted sample at or after
    /// `requested_at`. Older samples cannot satisfy the request, even if
    /// delivered later. The caller must fence previously prepared updates.
    /// Until a matching pose arrives, `orientation_at` reports unavailable.
    pub fn request_recenter(&mut self, requested_at: Duration, now: Duration) -> Result<()> {
        self.check_time(now)?;
        if requested_at > now
            || self.sample_floor.is_some_and(|floor| requested_at < floor)
            || self
                .last_center_request
                .is_some_and(|last| requested_at <= last)
        {
            return Err(ListenerReferenceError::InvalidRecenterTime);
        }
        self.pending_center = Some(requested_at);
        self.last_center_request = Some(requested_at);
        self.last_host_time = Some(now);
        Ok(())
    }

    /// Stop counting stillness and invalidate pre-discontinuity observations
    /// (for example at a seek), preserving the physical reference. Caller
    /// resumes playout explicitly and reapplies a fresh pose in the new
    /// renderer stream epoch. A previously requested manual recenter remains
    /// pending until satisfied by a fresh post-discontinuity sample.
    pub fn playout_discontinuity(&mut self, now: Duration) -> Result<()> {
        self.check_time(now)?;
        self.playing_since = None;
        self.still_anchor = None;
        self.latest = None;
        self.sample_floor = Some(now);
        self.last_host_time = Some(now);
        Ok(())
    }

    /// Explicitly clear the calibration and all observations. Keeps mode and
    /// age limit. Establishes a new timebase on the next call. Before using
    /// this after a source change, the caller must fence old sample callbacks
    /// and prepared HRIR updates. No device or renderer handle is retained.
    pub fn clear_reference(&mut self) {
        self.reference = None;
        self.latest = None;
        self.last_sample_time = None;
        self.still_anchor = None;
        self.playing_since = None;
        self.last_host_time = None;
        self.sample_floor = None;
        self.pending_center = None;
        self.last_center_request = None;
    }

    /// Current calibrated reference, if any.
    #[must_use]
    pub const fn reference(&self) -> Option<ListenerOrientation> {
        self.reference
    }

    /// Accept one pose, with its acquisition time and current host time in
    /// the same timebase. The returned pose uses the calibrated reference as
    /// scene coordinates. Call from a control path, not a render callback.
    pub fn observe(
        &mut self,
        pose: ListenerOrientation,
        sampled_at: Duration,
        now: Duration,
    ) -> Result<ListenerOrientation> {
        self.check_time(now)?;
        let age = now
            .checked_sub(sampled_at)
            .ok_or(ListenerReferenceError::FutureSample)?;
        if age > self.max_pose_age {
            return Err(ListenerReferenceError::StaleSample);
        }
        if self
            .last_sample_time
            .is_some_and(|previous| sampled_at <= previous)
        {
            return Err(ListenerReferenceError::NonIncreasingSample);
        }
        if self.sample_floor.is_some_and(|floor| sampled_at < floor) {
            return Err(ListenerReferenceError::SampleBeforeDiscontinuity);
        }
        if self
            .pending_center
            .is_some_and(|request| sampled_at < request)
        {
            return Err(ListenerReferenceError::SampleBeforeRecenter);
        }

        let current = TimedPose {
            at: sampled_at,
            pose,
        };
        let previous = self.latest;
        let playing = self.playing_since.is_some_and(|since| sampled_at >= since);
        self.latest = Some(current);
        self.last_sample_time = Some(sampled_at);
        self.last_host_time = Some(now);

        let Some(mut reference) = self.reference.filter(|_| self.pending_center.is_none()) else {
            self.reference = Some(pose);
            self.pending_center = None;
            self.still_anchor = playing.then_some(current);
            return Ok(ListenerOrientation::IDENTITY);
        };
        if !playing {
            self.still_anchor = None;
        } else if let ListenerReferenceMode::Adaptive {
            scope,
            dwell,
            time_constant,
            stillness_angle,
        } = self.mode
        {
            let continuous = previous
                .and_then(|p| sampled_at.checked_sub(p.at))
                .is_some_and(|gap| gap <= self.max_pose_age);
            if !continuous
                || self
                    .still_anchor
                    .is_none_or(|anchor| angular_distance(anchor.pose, pose) >= stillness_angle)
            {
                self.still_anchor = Some(current);
            } else if let (Some(anchor), Some(previous)) = (self.still_anchor, previous) {
                // Credit only the portion of a fresh interval after the
                // stillness deadline. Decoder time and absent samples cannot
                // advance the adaptation.
                let start = previous.at.max(anchor.at.saturating_add(dwell));
                let elapsed = sampled_at.saturating_sub(start);
                if !elapsed.is_zero() {
                    let fraction = -(-elapsed.as_secs_f64() / time_constant.as_secs_f64()).exp_m1();
                    reference = adapt(reference, pose, fraction, scope);
                    self.reference = Some(reference);
                }
            }
        }
        Ok(relative(reference, pose))
    }

    /// Get the current effective orientation without advancing adaptation.
    /// Returns `None` when no fresh calibrated pose is available, a manual
    /// center is pending, or the time predates the last accepted event.
    #[must_use]
    pub fn orientation_at(&self, now: Duration) -> Option<ListenerOrientation> {
        if self.check_time(now).is_err() || self.pending_center.is_some() {
            return None;
        }
        let current = self.latest?;
        if now.checked_sub(current.at)? > self.max_pose_age {
            return None;
        }
        Some(relative(self.reference?, current.pose))
    }
}

fn inverse(pose: ListenerOrientation) -> ListenerOrientation {
    let [x, y, z, w] = pose.as_xyzw();
    // The input is already a normalized finite quaternion.
    ListenerOrientation::new(-x, -y, -z, w).expect("unit quaternion inverse")
}

fn compose(a: ListenerOrientation, b: ListenerOrientation) -> ListenerOrientation {
    let [ax, ay, az, aw] = a.as_xyzw();
    let [bx, by, bz, bw] = b.as_xyzw();
    ListenerOrientation::new(
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    )
    .expect("product of unit quaternions")
}

fn relative(reference: ListenerOrientation, current: ListenerOrientation) -> ListenerOrientation {
    if reference == current {
        ListenerOrientation::IDENTITY
    } else if reference == ListenerOrientation::IDENTITY {
        // Preserve an already normalized caller pose exactly.
        current
    } else {
        compose(inverse(reference), current)
    }
}

fn angular_distance(first: ListenerOrientation, second: ListenerOrientation) -> f64 {
    let [x, y, z, w] = relative(first, second).as_xyzw();
    2.0 * x.hypot(y).hypot(z).atan2(w.abs())
}

fn heading(q: ListenerOrientation) -> Option<f64> {
    let [x, y, _] = inverse(q).world_to_listener([0.0, 1.0, 0.0]);
    // Within about 5.7 degrees of vertical, horizontal heading is ill-
    // conditioned. Preserve the old reference rather than invent a yaw.
    (x.hypot(y) >= 0.1).then(|| (-x).atan2(y))
}

fn adapt(
    reference: ListenerOrientation,
    current: ListenerOrientation,
    fraction: f64,
    scope: RecenterScope,
) -> ListenerOrientation {
    if reference == current || fraction == 0.0 {
        return reference;
    }
    match scope {
        RecenterScope::Heading => {
            let (Some(a), Some(b)) = (heading(reference), heading(current)) else {
                return reference;
            };
            let (sin_delta, cos_delta) = (b - a).sin_cos();
            let (sin_half, cos_half) = (0.5 * fraction * sin_delta.atan2(cos_delta)).sin_cos();
            if sin_half == 0.0 {
                return reference;
            }
            // Rotate about world +Z, preserving the existing reference tilt.
            let yaw = ListenerOrientation::new(0.0, 0.0, sin_half, cos_half)
                .expect("finite yaw rotation");
            compose(yaw, reference)
        }
        RecenterScope::Full => {
            let [x, y, z, w] = relative(reference, current).as_xyzw();
            let length = x.hypot(y).hypot(z);
            if length < f64::EPSILON {
                return current;
            }
            // The relative quaternion has canonical sign. Exponentiating its
            // angle follows the shortest arc even across +/-pi and q/-q.
            let (sin, cos) = (fraction * length.atan2(w)).sin_cos();
            let step =
                ListenerOrientation::new(x / length * sin, y / length * sin, z / length * sin, cos)
                    .expect("finite unit quaternion interpolation");
            compose(reference, step)
        }
    }
}
