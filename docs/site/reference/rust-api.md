# Headless Rust streaming API

`openjoc-api` provides the current high-level embeddable interface. It remains
experimental, with decoder and renderer semantics bounded by the current
capability and limitation contracts.

For Python applications that need raw EC-3 streaming and NumPy PCM, use the [Python API](python-api.md); it wraps the bounded C stream decoder rather than the Rust complete-AU packet API.

## Lifecycle

```rust
use openjoc_api::{OpenJocConfig, OpenJocPacket, OpenJocSession};

let mut session = OpenJocSession::new(OpenJocConfig::default())?;
let status = session.push_packet(OpenJocPacket {
    data: complete_access_unit,
    pts_samples: Some(0),
    discontinuity: false,
    preroll: false,
})?;
while let Some(frame) = session.receive_frame() {
    consume_interleaved_f32(frame.interleaved_f32, frame.sample_rate);
}
let _ = session.drain()?;
while let Some(frame) = session.receive_frame() {
    consume_interleaved_f32(frame.interleaved_f32, frame.sample_rate);
}
# Ok::<(), Box<dyn std::error::Error>>(())
```

The session is serially accessed. Separate sessions are independent and may
run concurrently. Immutable configuration is copied into the session; no
process-global decoder, layout, SOFA object, or error buffer exists.

## Optional reference screen (Rust)

`OpenJocSession::new(config)` does not provide a reference screen. To render
screen-anchored OAMD positions (ETSI TS 103 420 V1.2.1 §§4.2.1, 4.2.2,
5.2.1.3), a Rust host can supply its geometry at construction:

```rust
use openjoc_api::{OpenJocConfig, OpenJocSession, Position3, ReferenceScreen};

let screen = ReferenceScreen {
    bottom_left: Position3 { x: 0.1, y: 0.0, z: -0.5 },
    width: 0.8,
    height: 1.0,
};
let session = OpenJocSession::new_with_reference_screen(OpenJocConfig::default(), Some(screen))?;
# Ok::<(), openjoc_api::OpenJocError>(())
```

All values are finite, normalized room coordinates, not metres or pixels.
The x axis runs left to right, y front to back, and z floor (−1) to ceiling (+1).
`bottom_left` is the bottom-left corner (negative components are allowed);
width and height are non-negative, including zero. Invalid geometry is
reported at construction. The host may explicitly choose `(0, 0, -1)` with
width `1`, height `2`: this neutral mapping preserves the coded coordinates
mathematically. It is not a screen measurement, an inferred default or a
guarantee of audible equivalence to a particular renderer.

`None` means geometry was **not supplied**: paths requiring it continue to
report missing geometry. The session never re-labels a screen anchor as a
room anchor. With `Some`, scene metadata, speaker projection (including
static binaural's virtual layout) and opt-in position reporting resolve the
original OAMD coordinates using the same screen and the encoded screen/depth
factors. Room anchors, object binding and special room-point presentation
admission do not change. Geometry is retained across flush, reset and splice.
Existing specialized constructors (including orientation/pull and external
HRTF assets), the C ABI and its adapters still use `None`; they have no new
configuration field.

## Input contract

`OpenJocPacket` is borrowed for the duration of `push_packet`. `data` must be
one complete General E-AC-3 JOC access unit: ordered I0/D0..D7 programme sets
covering six cumulative audio blocks (1,536 samples), within the bounded
maximum. A long six-block syncframe is the common one-set form; legal 1/2/3
block syncframes are grouped by cumulative timing and retain per-substream
synthesis state. This matches the JOC metadata, Base/RB alignment, and E-AC-3
inheritance contract. The session does not retain the compressed input buffer.
CMAF and the existing legacy AC-3 Annex-J combination remain D0-only; CMAF
also requires six blocks per syncframe.

Arbitrary byte fragmentation, file paths, MP4/Matroska demuxing, and multiple
AUs in one call are intentionally outside this first contract.

## Lower-level PCM calibration migration

`openjoc_eac3::DecodedAccessUnitPcm` now includes `dialnorm_segments`.
Downstream Rust code that constructs this public struct with a literal must add
`dialnorm_segments: Vec::new()` for a single or constant-dialnorm interval.
This is a Rust source-compatibility change; the high-level session API and C
configuration layout are unchanged.

The existing `dialnorm` field describes the first independent syncframe.
`DialnormSegment { start_sample, state }` entries describe subsequent metadata
changes at strictly increasing, nonzero access-unit-relative sample offsets
less than `samples`. An empty list retains the original single-scalar behavior.
The decoder retains raw PCM; callers that render it should use
`with_dialnorm_applied()` for Base/LFE and `apply_dialnorm_to_samples()` for
aligned reconstruction rows starting at access-unit sample zero. Applying only
`dialnorm.linear_gain()` to a whole grouped access unit loses later changes.
The decoder's `dialnorm_state()` reports the last successfully accepted
independent-syncframe state.

## Output and layout

The canonical format is interleaved IEEE-754 `f32`. Each `OpenJocPcmFrame`
owns its vector and may be retained by a Rust caller. It reports sample rate,
sample count, sample-domain PTS, render mode, layout name, and ordered semantic
channel labels. Speaker layouts use the repository's canonical public presets;
2.0 is `FL, FR`, 5.1 is `FL, FR, FC, LFE, Ls, Rs`, 22.2 is the canonical
24-channel `FL, FR, FC, LFE1, ... , BtFR` order, and binaural reports
`Left Ear, Right Ear` even when its virtual layout is multichannel.

Physical speaker sessions may also use `SpeakerLayout::custom(...)` and
`OpenJocConfig::with_speaker_layout(...)`. The custom layout keeps the caller's
speaker array order as PCM/channel order, validates finite spherical geometry,
and keeps LFE channels outside the spatial projector. The JSON/CLI form is
documented in [custom speaker layouts](../using/custom-speaker-layouts.md); it is
advanced functionality and does not widen downstream host/device channel
layout support.

For binaural sessions, `BinauralConfig::builtin_generic("7.1.4")` selects the
default offline SADIE II D1/KU100 HRTF. Use
`BinauralConfig::builtin(BuiltinHrtf::SadieD2Kemar, "7.1.4")` for D2/KEMAR,
and `BinauralConfig::from_sofa_bytes(...)` for an explicit user SOFA; strict SOFA
validation and fail-closed coverage behavior are unchanged.

`output_info()` is available before the first packet. Sample rate is `None`
until the first AU establishes the stream format.

## Time, latency, drain, and seek

PTS uses the decoded sample domain. If a first packet has PTS `P`, output for
logical sample `n` reports `P + n`; the PTS is not silently moved by the
filterbank or final linked-gain delay. If initial packets omit PTS, the first
later packet with PTS anchors the segment by subtracting the input samples
already decoded. Frames returned before that anchor remain untimestamped;
frames returned afterward, including delayed PCM from earlier packets, use the
inferred origin. Later supplied PTS must match the sample-count continuation;
omitted PTS does not clear an established anchor. An origin or expected packet
PTS outside the signed 64-bit range is rejected before decoding that packet.
An unrepresentable output-frame PTS, including during drain, returns a render
error rather than wrapping or clamping.
Reset, flush, or a discontinuity starts a new segment. This complete-AU API
permits late anchoring; the FFmpeg packet-stream wrapper retains its stricter
[untimed-segment contract](https://github.com/chyinan/OpenJOC/blob/master/docs/integration/FFMPEG.md#timestamps).

Speaker output reports a 609-sample
delay: the 577-sample QMF/Base-RB delay
plus the admitted 32-sample causal speaker-stage block. Binaural output reports
577 samples for built-in or 48 kHz custom HRIRs because it does not use the
speaker FinalLinkedGain stage. For non-48 kHz custom SOFA, `latency_samples`
also includes the resampler's common causal filter delay; source `Data.Delay`
stays in the HRIR and is not added to the reported value. These are public
synchronization contracts; dialnorm and offline static
normalization add zero audio-sample latency.
This makes availability delay explicit without forcing callers to reverse-
engineer it from frame counts.

- `drain()` flushes QMF/reconstruction state and the direct SOFA FIR tail.
- `flush()` discards pending PCM and resets stream-derived state while keeping
  configuration and prepared SOFA data.
- `reset()` has the same reusable-session semantics and is the intended seek or
  discontinuity boundary.
- A packet with `discontinuity = true` performs the stream reset before decode.
- `preroll = true` is accepted to prime decoder state; this first ABI does not
  suppress the delayed frame automatically.

The output queue is bounded. A caller must receive pending PCM before pushing
another packet; `OpenJocStatus::OutputPending` is returned otherwise.

## Seekable WAV output

`openjoc_wave::WaveWriter` starts at the sink's current byte position, including
nonzero positions in a file or `Cursor`. Basic and extensible writers patch
sizes relative to that origin and place any odd-byte PCM padding at the actual
audio-data end. `finish()` returns the sink positioned immediately after the
WAV, including padding.

The caller must own the span being written: existing bytes in that span are
overwritten, not inserted or shifted. Prefix bytes and any existing suffix
beyond the completed WAV stay untouched; the writer does not truncate the sink.
Offset arithmetic is checked before header/data writes and finalization.

## Policies

`DrcPolicy` maps directly to the existing E-AC-3 `InternalBasePolicy` and
supports disabled, line, RF, and custom boost/cut. DRC changes program
dynamics; it is not a final volume or loudness control. `DownmixPolicy`
supports auto, Lo/Ro, and Lt/Rt for stereo output. No CLI enum is reused as a
public library type.

`OpenJocConfig::dialnorm` selects the decoder/program calibration policy:
`DialnormMode::Default` (calibrated default behavior) is the default and is
recommended for normal playback/decoding. `Digital` explicitly selects
encoded digital program-level calibration. `Analog` uses a unity dialnorm
factor and is an advanced compatibility/diagnostic policy; it is not a
recommended louder-output or mastering mode. Dialnorm is separate from
`DrcPolicy`; DRC remains encoded dynamic-range metadata processing.

The selected dialnorm program scalar is applied once to the complete decoded
program before speaker projection, FinalLinkedGain, or SOFA convolution.
FinalLinkedGain is internal renderer headroom behavior, not a user mastering
control. `OpenJocSession` never performs file-export peak normalization or any
other file-oriented output transform; applications may apply their own final
gain policy after receiving PCM. The CLI's `--normalize-peak` is a separate
offline convenience: one static sample-peak gain applied after renderer
processing, not DRC, dialnorm, limiting, compression, LUFS, or true-peak
normalization. The streaming API does not perform file-export peak
normalization or spool a complete program for a file-level transform.

`BinauralConfig` accepts a complete in-memory SimpleFreeFieldHRIR SOFA buffer,
a virtual speaker layout, and an explicit LFE policy. The session does not
retain a filesystem path. The public API currently uses direct convolution;
partitioned convolution is deferred to a later ABI extension.

## Reuse prepared static binaural HRTFs

When opening multiple independent tracks with exactly the same static binaural
configuration, Rust callers can explicitly retain a `StaticBinauralPreparer`.
It resolves the selected virtual-layout HRIR pairs once; each subsequent
session gets its own independent decoder, convolution histories, and timeline.
Ordinary constructors are unchanged and do not retain a shared cache. For a
seek or discontinuity within an existing track/session, use `reset()` instead.
The experimental moving-listener path continues to use
`ListenerOrientationPreparer`, not this static preparation. These new constructors
use the existing default `None` reference screen; they do not add a combined
prepared-HRTF and explicit reference-screen constructor.

```rust
use openjoc_api::{
    BinauralConfig, OpenJocConfig, OpenJocSession, RenderMode,
    SofaLoadLimits, StaticBinauralPreparer,
};

let binaural = BinauralConfig::builtin_generic("7.1.4");
let limits = SofaLoadLimits::default();
// Application-chosen retained two-ear f64 tap payload budget.
let prepared = StaticBinauralPreparer::new(&binaural, limits, 1024 * 1024)?;
let mut config = OpenJocConfig::default();
config.render_mode = RenderMode::Binaural;
config.binaural = Some(binaural);
let first = OpenJocSession::new_with_static_binaural_preparer(
    config.clone(), prepared.clone(), limits,
)?;
let second = OpenJocSession::new_with_static_binaural_preparer(
    config, prepared.clone(), limits,
)?;
```

A clone shares the immutable selected layout, not a session's FIR state. The
caller chooses how many preparations to keep and when to drop them; there is
no global cache. For custom SOFA, use `BinauralConfig::from_sofa_bytes(...)`
and pass the same validated file bytes and exactly the same `SofaLoadLimits`
to each session. The actual content SHA-256, byte length, virtual layout,
LFE policy and target sample rate must match; a mismatch is an explicit error,
not a fallback or a pathname/mtime cache hit. A caller using a separate built-in
`.ojhrtf` asset may prepare it with `StaticBinauralPreparer::new_with_hrtf_asset`;
the existing registry size/digest checks still apply.

The supplied byte budget and `tap_payload_bytes()` cover the logical retained
f64 coefficient payload, not the original file, source parsing/resampling
memory, one in-flight pair lookup/interpolation scratch space, metadata,
allocator overhead or each session's separate renderer buffers. The budget is
checked before retaining each selected pair. Source loading still validates
all measurements and enforces its existing limits. Preparation itself consumes
CPU and memory: reuse reduces repeated startup work, not per-frame FIR cost.

The Rust packet bridge also exposes
`FfmpegDecoder::with_static_binaural_preparer` using the same handle and limits.
This is an additive Rust API only; C, Python, browser/WASM exports and the
native FFmpeg decoder wrapper do not acquire a new automatic cache or API.

## Experimental listener orientation

Canonical 22.2 is supported with 22 non-LFE virtual sources in the 24-channel
layout. Its directions are read from the shared scene topology (including
FL/FR at ±52.5°); LFE1/LFE2 are excluded from HRIR preparation. Built-in
D1/D2 identity-pose HRIRs and PCM match the static path. Tested pose coverage
does not guarantee arbitrary poses or device latency.


`OpenJocSession::new_with_listener_orientation_pull(config, pull_samples)` is
an explicit, opt-in device-independent 3DoF path. The default constructor and
all existing callers keep static listener orientation. The opt-in constructor
requires binaural mode and accepts `1..=256` output samples per pull. A
`ListenerOrientationPreparer` can be cloned to a worker thread; it resolves
every non-LFE virtual speaker's HRIR for the complete pose off the render path.
Submit its immutable update between render/pull calls:

```rust
use openjoc_api::{
    BinauralConfig, ListenerOrientation, OpenJocConfig, OpenJocSession, RenderMode,
};

let mut config = OpenJocConfig::default();
config.render_mode = RenderMode::Binaural;
config.binaural = Some(BinauralConfig::builtin_generic("7.1.4"));
let mut session = OpenJocSession::new_with_listener_orientation_pull(config, 128)?;
let preparer = session.listener_orientation_preparer().expect("enabled");
let epoch = session.listener_orientation_stream_epoch().expect("enabled");
let orientation = ListenerOrientation::new(0.0, 0.0, 0.0, 1.0)?;
let update = preparer.prepare(orientation, epoch, 1)?;
let receipt = session.apply_prepared_listener_orientation(update)
    .map_err(|failure| failure.error)?;
drop(receipt.retired_kernels); // Release/recycle away from a real-time callback.
// After push_packet, call receive_binaural_frame repeatedly. A new pose may be
// applied between returned chunks; each frame owns its interleaved f32 samples. An accepted target may wait for an active 240-sample fade to finish before its transition starts.
# Ok::<(), Box<dyn std::error::Error>>(())
```

The quaternion is finite, scale-normalized `(x, y, z, w)` and represents an
active listener-local-to-scene rotation. Speaker axes are `+Y` forward, `+X`
right and `+Z` up. Each fixed world-space speaker direction is transformed by
the inverse rotation before HRIR lookup. Sequence numbers must increase within
the stream epoch; reset advances that epoch, so an update prepared before reset
is rejected without consuming it. The acceptance receipt reports the accepted
and any superseded sequence plus retired FIR buffers; callers should release
those buffers on a control thread.

Pull mode retains at most one 1,536-sample projected virtual-speaker access
unit before binauralization. The queue count is queryable through
`pending_binaural_input_samples`. Apply before a pull to make the pose eligible for the next not-yet-rendered chunk; if a 240-sample shared crossfade is already active, the latest accepted target waits until it completes (and one waiting target may be superseded). After drain, reconstruction and FIR tails also arrive as bounded chunks. This changes when existing virtual-speaker PCM is
binauralized; it does not change speaker projection, gain, output channel
order, HRIR tap count, or sample rate. Identity-orientation regression output
is bit-exact with the static path. Non-identity HRIR preparation can still
reject uncovered directions, and overlong HRIR pairs reject the whole update;
no taps are truncated. This API has no sensor/device adapter or hard-real-time,
perceptual, or end-to-end latency guarantee. See [known limitations](../compatibility/known-limitations.md)
for measured host-only bounds.

### Optional reference calibration

The independent Rust helper `openjoc_api::listener_reference::ListenerReferenceController`
can establish a reference pose from the first valid observation, manually
recenter, or optionally adapt that reference. It neither acquires motion
samples nor modifies an `OpenJocSession`; pass the resulting orientation to
the same preparer and submission API above.

```rust
use openjoc_api::{
    ListenerOrientation,
    listener_reference::{
        ListenerReferenceController, ListenerReferenceMode, RecenterScope,
    },
};
use std::time::Duration;

// Example policy values, not library/session defaults or device-specific
// timings. WorldLocked is also available without adaptive recentering.
let mut reference = ListenerReferenceController::new(
    ListenerReferenceMode::Adaptive {
        scope: RecenterScope::Heading,
        dwell: Duration::from_secs(3),
        time_constant: Duration::from_secs(4),
        stillness_angle: 1.0_f64.to_radians(),
    },
    Duration::from_millis(250),
)?;
let now = Duration::from_millis(100); // from the host's monotonic timebase
reference.set_playout_active(true, now)?;
let orientation = reference.observe(ListenerOrientation::IDENTITY, now, now)?;
// On actual playout, use the already mapped, sampled orientation,
// acquisition time and current host time instead of these example values.
// Prepare/submit `orientation` using the session's current epoch and sequence.
# Ok::<(), Box<dyn std::error::Error>>(())
```

The first accepted observation becomes the neutral reference, not an inferred
screen position. Manual `request_recenter(requested_at, now)` waits for a
matching new observation, ignoring earlier or out-of-order samples.
`orientation_at(now)` is read-only and returns `None` while calibration is
unavailable or expired; polling cannot drive automatic adaptation. The helper
uses the caller's single monotonic timebase for acquisition and observation
times, not source-sample timestamps or decoding progress. Its age limit also
bounds gaps contributing to stillness. On active playout only, the full
3D angular displacement from a stillness anchor determines when adaptive
reference changes begin. Heading adaptation rotates around scene +Z, retaining
reference tilt and freezing when horizontal heading is ill-conditioned near
vertical; Full adaptation follows the shortest 3D rotation. No device-specific
axis mapping, policy constants, interpolation of PCM, or prediction of
head motion is implied. A caller can explicitly change policy with `set_mode` while keeping the
calibrated reference and restarting the stillness interval. Fixed orientations
may still bypass the helper and use `ListenerOrientation` directly.

At pause/resume call `set_playout_active`; on a seek or playout break call
`playout_discontinuity` and reset the rendering session independently.
A discontinuity preserves the calibrated reference but requires a fresh
sample and explicit playout resumption. `clear_reference` starts an
uncalibrated controller for an explicit change of reference or timebase.
The caller must fence callbacks and previously prepared updates on such
boundaries and on manual recenter; the session's existing epoch, sequence,
resource identity and retirement rules still apply. The helper does not submit
updates, own a worker, or guarantee sensor-to-output latency. Its Rust API does
not add a C ABI or WASM policy interface. Default static rendering remains
unchanged.

For a runnable synthetic direct-FIR trajectory and waveform comparison, use:

```sh
cargo run -p openjoc-api --example listener_orientation_trajectory -- target/orientation-evidence/trajectory
```

It writes `listener-orientation-trajectory.wav`, a fixed-identity comparison
WAV, and a summary with sequence-to-sample receipts. The example synthesizes
independent tones for the 7.1.4 virtual speakers; it is not a JOC access unit,
decoder integration, sensor capture, or headphone/device test. The recorded
run reports an exact-zero identity prefix comparison and a nonzero yaw-interval
RMS delta, demonstrating that the prepared direction updates change the
waveform while leaving the preceding identity segment unchanged.

For frontend parity audits, `OpenJocConfig::effective_config_descriptor()` and
`effective_config_fingerprint()` expose the normalized session-boundary fields.
Custom-layout descriptors include channel roles in output order and fixed/named
route vectors sorted by identity, with length-framed identities and exact IEEE-754
gain bits. This intentionally changes existing custom-layout fingerprints;
ordinary preset configurations retain their previous descriptors/fingerprints.
`trace_access_units()` records each grouped AU's exact byte length, SHA-256,
sample-domain PTS, rate, and independent/dependent frame counts.

## Errors and status

Statuses are numeric and non-error lifecycle outcomes: `NeedMoreInput`,
`FrameAvailable`, `OutputPending`, and `EndOfStream`. Rust errors are typed
`OpenJocError` values. The C adapter maps them to numeric status codes and an
instance-owned diagnostic message.

Malformed packets, format changes, timestamp discontinuities, profile changes,
and render failures are not silently converted into mismatched PCM.

## Custom-layout transport boundary

Direct Rust sessions preserve arbitrary validated custom speaker names and geometry.
The FFmpeg bridge (and C `openjoc_stream_decoder`) instead requires each name to
have an existing OpenJOC-to-AVChannel mapping. For example `Ls`/`SiL` map to `SL`
and `Rs`/`SiR` to `SR`; literal FFmpeg spellings are not automatically accepted.
Mapped identities must be unique, and each explicit LFE/full-range role must
agree with its mapped channel. Unsupported names, alias collisions, or conflicting
roles fail at construction before audio is submitted (`InvalidConfig` in Rust;
`OPENJOC_STATUS_INVALID_ARGUMENT` in the C stream API).

Representable custom definitions take precedence over the preset string and use
ordered FFmpeg CUSTOM channels, including when their name resembles a preset or
their channel count differs. PCM order is preserved; the bridge does not claim a
predefined layout or transmit the custom speaker angles. Direct C
`openjoc_decoder` retains the more general Rust-session layout support.
