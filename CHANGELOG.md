# Changelog

## [Unreleased]

## [0.24.1] — 2027-01-01

This stable release includes all the changes intended for v0.24.0, whose
release pipeline did not complete. The previous published stable release
is **v0.23.0**. The original v0.24.0 tag and changelog entry remain intact.

**Performance highlight:** the original v0.24.0 source benchmark measured
**39.8% to 75.1% higher decode throughput** and **28.5% to 42.9% less wall
time** versus the previous stable v0.23.0, with bit-identical WAV/PCM. See the
measurement scope and six-case comparison below.

### Added

- Call the native decoder from Python 3.10+ with `openjoc.decode_file`,
  `iter_file` or an incremental `Decoder`. Frames expose NumPy float32 PCM,
  channel labels and source timestamps. Wheels include the matching native
  library and both built-in HRTFs; supported targets are Windows x64, Linux
  x86-64 (glibc 2.28+) and macOS Apple Silicon or Intel. This API consumes
  raw E-AC-3: it does not demux movie containers or export ADM.
  ([#150](https://github.com/chyinan/OpenJOC/pull/150))
- Export source-object positions alongside reconstructed ADM in one CLI
  invocation with `export-adm --positions PATH` (JSON Lines by default;
  `--positions-format csv` for CSV). Events come from the compressed source,
  not an inferred mapping of reconstructed tracks. ADM, the report and the
  optional sidecar are staged together without overwriting existing outputs.
  ([#172](https://github.com/chyinan/OpenJOC/pull/172))
- Add an optional, device-independent Rust listener-reference controller:
  the host supplies poses and a monotonic clock, and chooses a world-locked
  reference or adaptive recentering. Existing sessions do not change their
  behavior. Rust hosts can also explicitly share immutable, budgeted static
  binaural HRIR preparation across compatible sessions; FIR history, timing
  and decoder state remain per-session.
  ([#165](https://github.com/chyinan/OpenJOC/pull/165),
  [#168](https://github.com/chyinan/OpenJOC/pull/168))
- Add opt-in C ABI 1.8 source-position events for both complete-AU and
  stream decoders. Caller-owned bounded batches carry resolved room positions,
  OAMD slot identity, announcement and effective source samples, ramp timing,
  valid-coordinate and PTS flags, topology/stream epochs and explicit drop
  counters. Existing configuration layouts, output PCM and default behavior
  are unchanged. These are decoded metadata targets, not a device-playback
  scene or measured object audio levels.

### Changed

- Keep the ordinary Windows, Linux and macOS release archives focused on the
  complete CLI, documentation and license notices. C ABI headers and libraries
  are available in the separate, matching `openjoc-sdk-*` archives instead;
  existing CLI commands, both embedded HRTFs and the C ABI itself are unchanged.
- Build the Windows mpv bundle from the native UCRT64 stack; explicitly validate
  its runtime dependencies. The optional Windows LAV packaging now resolves
  the installed MSYS2 location rather than guessing its temporary path.
  ([#145](https://github.com/chyinan/OpenJOC/pull/145),
  [#153](https://github.com/chyinan/OpenJOC/pull/153),
  [#155](https://github.com/chyinan/OpenJOC/pull/155))

### Fixed

- Fix the non-Unix ADM alias-check Clippy error that blocked the Windows
  release, preserving exact path comparison and error propagation.
  ([#174](https://github.com/chyinan/OpenJOC/pull/174))
- Compile the x86-64-only AVX FIR prefix helper and its calls only on x86-64,
  fixing the macOS ARM64 Clippy release error without changing arithmetic,
  error ordering or the scalar fallback. PR CI now exercises both Windows
  and macOS strict release Clippy commands.
- Accept `export-adm --normalize-peak=-1` as well as the existing spaced
  form; both use the same peak validator and attenuation-only exporter.
  ([#171](https://github.com/chyinan/OpenJOC/pull/171))
- Place inspected OAMD events on the source sample clock even when the EMDF
  carrier is offset within the programme interval. This changes diagnostic
  timing, not the renderer, bitstream admission or object assignment.
  ([#163](https://github.com/chyinan/OpenJOC/pull/163))

### Performance

- Avoid transposing a full coefficient matrix for each JOC object and reuse
  interpolation for runs of bit-identical coefficients. Reuse committed
  ordinary QMF synthesis history and exact conventional E-AC-3 bit
  allocation within a single syncframe. These paths preserve arithmetic
  order and do not assume that independent frames share state.
  ([#164](https://github.com/chyinan/OpenJOC/pull/164),
  [#166](https://github.com/chyinan/OpenJOC/pull/166),
  [#169](https://github.com/chyinan/OpenJOC/pull/169),
  [#170](https://github.com/chyinan/OpenJOC/pull/170))
- Reduce repeated frame copies, settled spatial-routing work, linked gain
  delay history and repeated SOFA impulse-response chunk decompression.
  Process independent outputs in parallel on eligible x86 AVX, AArch64 and
  WebAssembly decoding/rendering paths. The AVX paths retain a portable
  fallback; improvements depend on the stream, renderer and target.
  ([#147](https://github.com/chyinan/OpenJOC/pull/147),
  [#148](https://github.com/chyinan/OpenJOC/pull/148),
  [#151](https://github.com/chyinan/OpenJOC/pull/151),
  [#158](https://github.com/chyinan/OpenJOC/pull/158),
  [#159](https://github.com/chyinan/OpenJOC/pull/159),
  [#160](https://github.com/chyinan/OpenJOC/pull/160),
  [#161](https://github.com/chyinan/OpenJOC/pull/161),
  [#162](https://github.com/chyinan/OpenJOC/pull/162))

### Measured end-to-end decode performance versus the previous stable v0.23.0

Median wall time for a **complete CLI decode and render**, including startup
and writing the float32 WAV. Throughput is input seconds processed per wall
second; a 50% throughput increase means a 33% shorter wait, not 50%.

| Source | Output | v0.23.0 (previous stable) | v0.24.0 source | Less wall time | More throughput |
|---|---|---:|---:|---:|---:|
| idx3, 12.032 s | 7.1.4 speakers | 3.013 s | 2.155 s | 28.5% | +39.8% |
| idx3, 12.032 s | Binaural D1/KU100 | 3.545 s | 2.291 s | 35.4% | +54.8% |
| idx3, 12.032 s | Binaural D2/KEMAR | 3.743 s | 2.421 s | 35.3% | +54.6% |
| Flat7x, 30.048 s | 7.1.4 speakers | 6.639 s | 3.791 s | 42.9% | +75.1% |
| Flat7x, 30.048 s | Binaural D1/KU100 | 8.819 s | 5.110 s | 42.1% | +72.6% |
| Flat7x, 30.048 s | Binaural D2/KEMAR | 9.084 s | 5.626 s | 38.1% | +61.5% |

The table reports the original v0.24.0 source benchmark, carried over here
with the same decode/render algorithms. The v0.24.1 build and version fixes
do not change the arithmetic or formats in the benchmarked paths; the values
are not new timing measurements of a v0.24.1 binary.

Both measured versions used the same Rust 1.101.0 release profile, default embedded
HRTFs and one pinned CPU on a Linux x86-64 AMD EPYC 7763. For each row we
alternated the two builds over three pairs of fresh processes on the same
continuous synthetic 15-object stream. The entire WAV, PCM payload and
checked output diagnostics matched in all 36 runs. A separate session
decode with explicit source PTS also matched every PCM sample and frame
timestamp for all six pairs. These are two test streams on one machine,
not a speed guarantee for complete movies, other CPUs, or other targets.

Thanks to [@CSOCSO-FL](https://github.com/CSOCSO-FL) for the ADM CLI report
and downstream sidecar use case in [Discussion #4](https://github.com/chyinan/OpenJOC/discussions/4),
[@SakuzyPeng](https://github.com/SakuzyPeng) for identifying legacy offset
carriage, and [@sky8282](https://github.com/sky8282) for the player and HRTF
work that inspired independent FIR, SOFA and session integration improvements.

## [0.24.0] — 2027-01-01

### Added

- Call the native decoder from Python 3.10+ with `openjoc.decode_file`,
  `iter_file` or an incremental `Decoder`. Frames expose NumPy float32 PCM,
  channel labels and source timestamps. Wheels include the matching native
  library and both built-in HRTFs; supported targets are Windows x64, Linux
  x86-64 (glibc 2.28+) and macOS Apple Silicon or Intel. This API consumes
  raw E-AC-3: it does not demux movie containers or export ADM.
  ([#150](https://github.com/chyinan/OpenJOC/pull/150))
- Export source-object positions alongside reconstructed ADM in one CLI
  invocation with `export-adm --positions PATH` (JSON Lines by default;
  `--positions-format csv` for CSV). Events come from the compressed source,
  not an inferred mapping of reconstructed tracks. ADM, the report and the
  optional sidecar are staged together without overwriting existing outputs.
  ([#172](https://github.com/chyinan/OpenJOC/pull/172))
- Add an optional, device-independent Rust listener-reference controller:
  the host supplies poses and a monotonic clock, and chooses a world-locked
  reference or adaptive recentering. Existing sessions do not change their
  behavior. Rust hosts can also explicitly share immutable, budgeted static
  binaural HRIR preparation across compatible sessions; FIR history, timing
  and decoder state remain per-session.
  ([#165](https://github.com/chyinan/OpenJOC/pull/165),
  [#168](https://github.com/chyinan/OpenJOC/pull/168))
- Add opt-in C ABI 1.8 source-position events for both complete-AU and
  stream decoders. Caller-owned bounded batches carry resolved room positions,
  OAMD slot identity, announcement and effective source samples, ramp timing,
  valid-coordinate and PTS flags, topology/stream epochs and explicit drop
  counters. Existing configuration layouts, output PCM and default behavior
  are unchanged. These are decoded metadata targets, not a device-playback
  scene or measured object audio levels.

### Changed

- Keep the ordinary Windows, Linux and macOS release archives focused on the
  complete CLI, documentation and license notices. C ABI headers and libraries
  are available in the separate, matching `openjoc-sdk-*` archives instead;
  existing CLI commands, both embedded HRTFs and the C ABI itself are unchanged.
- Build the Windows mpv bundle from the native UCRT64 stack; explicitly validate
  its runtime dependencies. The optional Windows LAV packaging now resolves
  the installed MSYS2 location rather than guessing its temporary path.
  ([#145](https://github.com/chyinan/OpenJOC/pull/145),
  [#153](https://github.com/chyinan/OpenJOC/pull/153),
  [#155](https://github.com/chyinan/OpenJOC/pull/155))

### Fixed

- Accept `export-adm --normalize-peak=-1` as well as the existing spaced
  form; both use the same peak validator and attenuation-only exporter.
  ([#171](https://github.com/chyinan/OpenJOC/pull/171))
- Place inspected OAMD events on the source sample clock even when the EMDF
  carrier is offset within the programme interval. This changes diagnostic
  timing, not the renderer, bitstream admission or object assignment.
  ([#163](https://github.com/chyinan/OpenJOC/pull/163))

### Performance

- Avoid transposing a full coefficient matrix for each JOC object and reuse
  interpolation for runs of bit-identical coefficients. Reuse committed
  ordinary QMF synthesis history and exact conventional E-AC-3 bit
  allocation within a single syncframe. These paths preserve arithmetic
  order and do not assume that independent frames share state.
  ([#164](https://github.com/chyinan/OpenJOC/pull/164),
  [#166](https://github.com/chyinan/OpenJOC/pull/166),
  [#169](https://github.com/chyinan/OpenJOC/pull/169),
  [#170](https://github.com/chyinan/OpenJOC/pull/170))
- Reduce repeated frame copies, settled spatial-routing work, linked gain
  delay history and repeated SOFA impulse-response chunk decompression.
  Process independent outputs in parallel on eligible x86 AVX, AArch64 and
  WebAssembly decoding/rendering paths. The AVX paths retain a portable
  fallback; improvements depend on the stream, renderer and target.
  ([#147](https://github.com/chyinan/OpenJOC/pull/147),
  [#148](https://github.com/chyinan/OpenJOC/pull/148),
  [#151](https://github.com/chyinan/OpenJOC/pull/151),
  [#158](https://github.com/chyinan/OpenJOC/pull/158),
  [#159](https://github.com/chyinan/OpenJOC/pull/159),
  [#160](https://github.com/chyinan/OpenJOC/pull/160),
  [#161](https://github.com/chyinan/OpenJOC/pull/161),
  [#162](https://github.com/chyinan/OpenJOC/pull/162))

### Measured end-to-end decode speed versus 0.23.0

Median wall time for a **complete CLI decode and render**, including startup
and writing the float32 WAV. Throughput is input seconds processed per wall
second; a 50% throughput increase means a 33% shorter wait, not 50%.

| Source | Output | 0.23.0 | 0.24.0 | Less wall time | More throughput |
|---|---|---:|---:|---:|---:|
| idx3, 12.032 s | 7.1.4 speakers | 3.013 s | 2.155 s | 28.5% | +39.8% |
| idx3, 12.032 s | Binaural D1/KU100 | 3.545 s | 2.291 s | 35.4% | +54.8% |
| idx3, 12.032 s | Binaural D2/KEMAR | 3.743 s | 2.421 s | 35.3% | +54.6% |
| Flat7x, 30.048 s | 7.1.4 speakers | 6.639 s | 3.791 s | 42.9% | +75.1% |
| Flat7x, 30.048 s | Binaural D1/KU100 | 8.819 s | 5.110 s | 42.1% | +72.6% |
| Flat7x, 30.048 s | Binaural D2/KEMAR | 9.084 s | 5.626 s | 38.1% | +61.5% |

Both versions used the same Rust 1.101.0 release profile, default embedded
HRTFs and one pinned CPU on a Linux x86-64 AMD EPYC 7763. For each row we
alternated the two builds over three pairs of fresh processes on the same
continuous synthetic 15-object stream. The entire WAV, PCM payload and
checked output diagnostics matched in all 36 runs. A separate session
decode with explicit source PTS also matched every PCM sample and frame
timestamp for all six pairs. These are two test streams on one machine,
not a speed guarantee for complete movies, other CPUs, or other targets.

Thanks to [@CSOCSO-FL](https://github.com/CSOCSO-FL) for the ADM CLI report
and downstream sidecar use case in [Discussion #4](https://github.com/chyinan/OpenJOC/discussions/4),
[@SakuzyPeng](https://github.com/SakuzyPeng) for identifying legacy offset
carriage, and [@sky8282](https://github.com/sky8282) for the player and HRTF
work that inspired independent FIR, SOFA and session integration improvements.

## [0.23.0] — 2026-12-24

### Added

- Add `export-positions`, a bounded streaming, metadata-only CLI for raw
  E-AC-3. Schema 1 JSON Lines and CSV retain native OAMD room/screen
  coordinates, object-slot activity, gain, extents, source-sample update
  times and ramp durations, including coincident updates. No audio
  reconstruction, renderer delay, or recovery of authored ADM identities is
  implied. ([#128](https://github.com/chyinan/OpenJOC/pull/128))
- Let Rust integrations explicitly supply optional reference-screen geometry
  through `OpenJocSession::new_with_reference_screen` and the re-exported
  `ReferenceScreen` type. The existing constructor still supplies no
  geometry; the library does not invent a default screen or change existing
  missing-geometry behavior. The C ABI is unchanged.
  ([#127](https://github.com/chyinan/OpenJOC/pull/127))
- Add optional `export-adm --normalize-peak TARGET_DBFS` for a common,
  attenuation-only PCM24 sample-peak ceiling. It applies one gain to all
  reconstructed tracks and independent Base LFE, never boosts or clips,
  and reports the gain and original peak. Default export still rejects
  samples outside the PCM24 storage range.
  ([#139](https://github.com/chyinan/OpenJOC/pull/139))

### Fixed

- Route supported automatic height layouts and built-in 22.2 (System H)
  through the existing spatial projection instead of floor-only Flat7
  compatibility mapping. Decoded elevation content is preserved; these
  corrections do not synthesize height signals for ground-only input.
  ([#129](https://github.com/chyinan/OpenJOC/pull/129),
  [#135](https://github.com/chyinan/OpenJOC/pull/135))
- Avoid duplicate compatibility Base and JOC object mixing in admitted
  complete phase-height point presentations. The correction is conditional
  on the established decoded-object binding; it is not a new universal gain
  policy or per-layout normalization.
  ([#130](https://github.com/chyinan/OpenJOC/pull/130))
- Accept the verified legacy standard-bed OAMD assignment encoding in the
  existing observed-vendor compatibility profile, preserving its slot
  order without changing the primary ETSI V1.2.1 strict parser. Preserve
  real independent LFE through explicitly restarted, proven zero-output
  legacy-bed splices without guessing a mapping for nonzero bed rows.
  ([#131](https://github.com/chyinan/OpenJOC/pull/131),
  [#132](https://github.com/chyinan/OpenJOC/pull/132))
- Carry admitted deferred OAMD updates into the following access unit on
  the original sample clock; reject invalid unresolved timeline boundaries
  rather than compressing time or changing object identity.
  ([#133](https://github.com/chyinan/OpenJOC/pull/133))
- Write dynamic ADM object block starts and durations as sample-derived ADM
  timecodes, and write the Dolby profile's 250-sample jump interpolation as
  decimal seconds at the actual sample rate. Re-export earlier dynamic ADM
  files that contain the old timing syntax; the PCM timing-format corrections
  do not change the underlying samples.
  ([#122](https://github.com/chyinan/OpenJOC/pull/122),
  [#126](https://github.com/chyinan/OpenJOC/pull/126))
- Preserve the last successfully decoded JOC frame's clip gain when draining
  the reference QMF reconstruction history, including a retained splice
  tail. Only newly reconstructed subbands are scaled; the synthesis history
  already contains its original gains. Unity-gain and Flat7 reconstruction,
  ordinary frame processing, source length and timestamps are unchanged.
  ([#140](https://github.com/chyinan/OpenJOC/pull/140))
- Align direct reconstructed ADM exports to the source sample clock using the
  actual decoder tail at EOF and explicit reconstruction splices. Allocate
  separate transport tracks for independently admitted source epochs, retain
  independent LFE, and omit only proven-zero non-LFE epochs under best-effort
  policy. The sidecar records epoch and timing scope; unknown nonzero bed/ISF
  contributions remain unsupported. A new continuous capture with the actual
  tail and exact PCM precision supports the same aligned export. Older
  captures keep their supplied samples and report unverified alignment.
  Re-export from the compressed source when verified alignment is needed.
  ([#141](https://github.com/chyinan/OpenJOC/pull/141))
- Drain pending PCM before forwarding positive timed GStreamer gaps and
  re-anchor the resumed audio; keep missing presentation timestamps unknown
  in the live inspection and C API reporting paths instead of inventing
  timestamp zero. ([#123](https://github.com/chyinan/OpenJOC/pull/123),
  [#125](https://github.com/chyinan/OpenJOC/pull/125))
- Restore saved mpv gain after a temporary unity-gain cleanup and correct
  left/right azimuths in the irregular custom speaker-layout example.
  ([#121](https://github.com/chyinan/OpenJOC/pull/121),
  [#124](https://github.com/chyinan/OpenJOC/pull/124))

- Stage diagnostic capture output until successful completion, preserving
  existing output and allowing retries after a failed fixed-topology decode.
  Document the retained-scene and fixed-row streaming diagnostic limits and
  keep source-level render, ADM and position export workflows separate.
  ([#142](https://github.com/chyinan/OpenJOC/pull/142))

### Changed

- Share Flat7 point admission, row planning and channel mapping between
  playback and CLI diagnostics, removing redundant work without introducing
  a new acoustic policy. ([#134](https://github.com/chyinan/OpenJOC/pull/134))
- **Rust API migration:** the public `openjoc_oamd::BedAssignment` enum now
  includes `StandardV111` for the verified legacy assignment. Downstream
  exhaustive matches must handle the new variant. The high-level default
  reference-screen policy and the C ABI 1.7 layout remain unchanged.
  ([#131](https://github.com/chyinan/OpenJOC/pull/131))
- Remove the unavailable YASM package from Windows mpv packaging dependencies
  while retaining NASM and the build/smoke checks.
  ([#136](https://github.com/chyinan/OpenJOC/pull/136))

### Performance

- Reuse the existing direct FIR engine for steady dynamic binaural blocks;
  retain sample-ordered processing during HRTF crossfades and tail drain.
  The tested optimization preserves complete PCM output. Thanks to
  [@sky8282](https://github.com/sky8282) for the
  [original steady dynamic FIR reuse idea](https://github.com/sky8282/OpenJOC/commit/2c950a87746c65ab74e8408bd0452867b0b69df2).
  ([#137](https://github.com/chyinan/OpenJOC/pull/137))
- Use one runtime-selected AVX kernel for ordered f64 QMF analysis modulation
  on eligible x86-64 CPUs, retaining the portable path and existing unrelated
  SIMD paths. Preserve operation order and bit-exact PCM; no new instruction
  set requirement is imposed on older CPUs. The measured kernel gains are
  not a promise of the same whole-decoder speedup.
  ([#138](https://github.com/chyinan/OpenJOC/pull/138))

## [0.22.1] — 2026-12-14

### Fixed

- Preserve decoded dependent front-height channels and LFE in the automatic speaker
  fallback when the programme has a leading LFE anchor but no usable object
  binding. A ground-only input stays ground-only; this does not recreate
  missing object positions or switch an already-running causal presentation
  to a different clock midstream.
- Report the OpenJOC build version in `render-scene` version output.

## [0.22.0] — 2026-12-14

### Added

- Resolve the codec-domain JOC operator `T(t)` inside the legacy Flat7 point
  presentation. In this mode, a legacy AC-3 / E-AC-3 Flat7 carrier pair
  renders through single-precision QMF reconstruction and point panning (carrier delay,
  Q15 point gains, linked limiter, causal latency), and reproduces the
  conformance fixture set exactly: 11,796,480 reconstructed row samples over
  512 access units, the full 786,432-frame bed render, and stable
  RF64 output after the reference TPDF dither. Height-capable layouts
  (7.1.2 / 7.1.4 / 7.1.6) reuse the same bed and leave the upper layer
  silent, matching the conformance fixture set on 10, 12, and 14 channels.
- Add `JocSpatialOperatorScope` and the `JocSpatialOperatorState::Resolved`
  variant. A scope is a hard claim: the previous release could not report a
  resolved operator at all, and every session still defaults to
  `Unresolved` until a renderer admits it into a scope.
- Report the admitted scope in the render summary as
  `spatial operator: resolved (<scope>)` or `unresolved`.
- Add `fixtures/layouts/`, which carries the side-first bed order used by
  the conformance fixture set for `--layout-file` (7.1, 7.1.2, 7.1.4, 7.1.6, 9.1,
  9.1.4).
- Admit every layout that owns the eight bed identities to the legacy Flat7
  point presentation. In this mode heights and wides
  stay exactly silent, which is what the conformance fixture set produces: 7.1.2,
  7.1.4, 7.1.6, 9.1, and 9.1.4 renders match the captured fixtures on 10, 12, 14, 10, and
  14 channels.
- Render reduced beds with the legacy point engine. A layout without a rear
  pair folds the rear row into the side pair
  at unity gain, which matches the conformance fixture set for 5.1.4 exactly
  (10 channels, 7,864,320 samples over the full fixture) and removes the
  bridge's +2.4x level error.
- Admit the legacy point presentation by metadata form and speaker layout.
  Its point engine takes the base delay from each frame's
  own filterbank timing. A `5.X + Phase Signaling` (idx3) stream now renders
  at the exact input length with a sample-exact LFE and front channels that match
  the reference within 1%; its surround reconstruction is still ~0.45
  correlated with the reference, which is a reconstruction-layer gap and not a
  renderer one.
- In the legacy point presentation, `2.0` renders with object imaging and the base
  stereo downmix summed on top, which puts it about 1.8 dB above a plain core
  downmix on the music fixture by design. `22.2` now routes the presentation
  onto its floor speakers and leaves the fifteen speakers the stream never
  addresses exactly silent, and every layout reports its admitted scope.
- Add an opt-in phase profile for `5.X` (`downmix_index == 3`) streams. The
  decoder synthesizes a quadrature row set and the point renderer accumulates
  a direct and a quadrature weight per channel. Fitted weighting reproduces
  the fixtures' front channels and LFE (0.995-1.000) and holds on a later
  passage without retuning; the surround channels stay at 0.69-0.78 because
  the fixtures carry a frequency-dependent quadrature phase.
- Keep the phase profile opt-in. The fitted weighting fixes one
  object-lane-to-speaker map; on a phase-signaled music stream other than the
  one it was fitted on, it left the front right and centre channels 8 to 10 dB
  below the core and raised the surround pair by 3 to 4 dB, while bed-plane
  placement stayed within 0.2 dB of the core on every channel.
  `OPENJOC_POINT_PANNING=phase` selects the fitted profile.
- Keep legacy point rendering for `5.1` even though the fixture set emits the
  5.1 core there: OpenJOC is a decoder that renders objects, so the core
  passthrough is deliberately not adopted. `5.1.2` also keeps the unity fold
  rather than the reference's layout-specific gain, so the fold rule stays
  identical across reduced beds.

### Changed

- Update the patched FFmpeg build for the OpenJOC Player Bundle and
  standalone FFmpeg tools to 9.0.3. The native decoder patch and external
  bridge minimum (FFmpeg 9.0) are unchanged.
- Physical speaker renders now project bound JOC rows onto the requested
  layout at their dynamic OAMD positions by default. They mix LFE separately
  and drain the linked limiter's final 32 PCM frames. Other supported material
  uses the compatibility renderer. Binaural output uses the virtual-speaker
  HRTF path.
- Set `OPENJOC_POINT_PANNING=objects` to require a supported object binding,
  `legacy` to use the previous speaker renderer, or `phase` to select the
  fitted Flat7 phase profile where supported. The phase profile now carries
  its quadrature QMF state across access units.
- The Flat7 point presentation maps its channels by speaker identity, so a
  Microsoft-ordered 7.1 bed and a side-first bed both receive their own
  side and rear rows. A stream that enters the point presentation and then
  stops matching the admitted metadata form fails closed instead of silently
  switching back to the general bridge.

### Fixed

- Keep direct binaural renders on the same session path when using
  `--normalize-peak` or `--performance-report`. Profiling no longer shifts the
  audio, and normalization applies a single gain to the same waveform.
- Reserve the legacy Flat7 floor mapping for the built-in `22.2` preset.
  A custom layout named `22.2` now uses its declared speakers instead of
  silently dropping its second LFE channel.
- The decoder, `inspect`, `census` and `diagnose-oamd` now recognize an EMDF
  container split across consecutive audio-block `skipfld` fields in one
  syncframe. Every field except the last must fill the 511-byte limit, and
  the fragments must exactly match the declared length. A continuation
  that starts another complete container, even across several blocks, keeps
  the original `TruncatedContainer` error (see `docs/PROVENANCE.md`).
- AHT scalar bins (`hebap` 8–19) now read all six pre-mantissas even when
  no gain word is transmitted for the bin. This keeps subsequent channel,
  coupling, and LFE fields aligned.
- An AHT element keeps the `hebap` allocation its pre-mantissas were unpacked
  with in block zero (clause E.2.4.2). A later block that transmits new SNR
  offsets or other allocation fields no longer fails the frame with
  `MantissaExponentLengthMismatch`; the new values still apply to the
  frame's conventional elements. Newly transmitted delta allocation segments
  are checked against the 50 bit-allocation bands when read.
- `extract_joc_addbsi_access_unit` skips additional BSI whose type-A flag is
  clear. TS 102 366 additional BSI also carries non-JOC data, and only the
  TS 103 420 clause 8.3 type-A extension defines the JOC length and
  complexity fields, so such a frame no longer fails JOC detection with
  `InvalidAddbsiLength` or `MissingJocExtensionFlag`. The `census` command
  counts type-A signals separately from general additional BSI and counts
  each malformed type-A field once.

## [0.21.1] — 2026-12-06

### Added

- Publish the CLI and library crates. Install the command with
  `cargo install openjoc-cli --locked` and add the library with
  `cargo add openjoc-api`.
- Package the two built-in SADIE II HRTFs as `openjoc-hrtf-sadie-ii-d1-ku100`
  and `openjoc-hrtf-sadie-ii-d2-kemar`. The default `embedded-builtin-hrtf`
  feature still embeds both. Disabling it does not fetch either archive.

### Changed

- Store each built-in HRTF as an exact signed-24-bit distribution payload and
  restore the original `.ojhrtf` bytes at build time. Direction, delay, and
  checksum bytes stay intact, and a coefficient that is not an exact signed
  24-bit value is rejected.

## [0.21.0] — 2026-11-28

### Added

- Expose decoded OAMD dynamic-object positions for visualization through the
  Rust and WebAssembly APIs.
- Add discrete speaker layouts to WebAssembly, including discrete 2.0 as a
  separate option from ordinary stereo.
- Expose file-render progress and allow overriding the ffprobe executable.
- Accept Cartesian source coordinates and spherical listener poses and
  receiver positions in supported SimpleFreeFieldHRIR SOFA files.

### Fixed

- Preserve pending PCM at signalled JOC splices and keep unmarked gaps distinct.
- Accumulate sparse JOC channel deltas across bands and mute unselected
  inputs. Accept matching dynamic object populations with a leading LFE.
- Preserve complete ISO BMFF samples when reading multi-dependent JOC streams.
- Route front-height, rear, and height carriers onto available speakers when
  the target layout lacks those channels; keep physical stereo sources
  distinct from decoded object binding.
- Accept paired rear-meridian endpoints in spherical SOFA grids, preserve
  per-direction delays when generating virtual aliases, and emit the
  horizontal 90-degree alias only once.
- Copy verified built-in HRTF assets byte for byte rather than repacking them.
- Preserve the dither sequence after a rejected PCM chunk and reject directory
  render destinations before starting work when overwrite is enabled.

### Packaging and verification

- Stage the native FFmpeg integration from the current Cargo artifact, including
  builds with custom target directories or explicit target triples.
- Admit the workspace version bump in the frozen PCM and session checks without
  changing their reference inputs, expected outputs, or exact comparisons.

## [0.20.2] — 2026-11-16

### Fixed

- Apply JOC clip gain to reconstructed object QMF and PCM with
  `(1 + y/32) * 2^(x-4)`, the grouping used by Dolby decoders. The printed
  ETSI equation and its `[1; 8,75]` range leave the `1 +` outside the product.
  Those two statements agree with each other and disagree with production
  streams whose clip gain is not the unity code `x = 4`, `y = 0`. The bed,
  LFE, DRC, and dialnorm are unchanged. See `docs/PROVENANCE.md`.
- Restore the fixed legacy AC-3 Lt/Rt fallback weights when extended mix
  fields are absent.
- Accept extensible mono WAV source headers in explicit scenes, and keep
  simultaneous renders to distinct destinations from sharing staging directories.
- Correct explicit bridge state handling after frame assembly errors and prevent
  canonical 22.2 side speakers from being mistaken for region members.
- Accept standard CDF-1 SOFA absent-attribute-list encodings.
- Reject variable-length integer overflow in EMDF and OAMD, and report parsed
  E-AC-3 coupling bins and stereo rematrix flags accurately.
- Clean up failed peak-normalized CLI output.

### Packaging and verification

- Fix package selection and verification for the C API, GStreamer and FFmpeg;
  preserve macOS player bundle dylib aliases and check complete release checksums.
- Move GitHub Actions macOS jobs from the retired `macos-14` image to
  `macos-15`. GitHub removed the Sonoma runners on 2026-11-02, so those
  jobs failed before checkout with an unsupported runner configuration.
- Move the paired PCM oracle from `15aefe1` to `d2939cd`. `15aefe1` omitted
  clip gain, so lifecycle object PCM no longer matches it. The 0.18.0 Cargo
  allowance fixture stays on `15aefe1`. The live lock pin is the `d2939cd`
  `Cargo.lock`. Session-contract digests are the Linux x86-64 recapture from
  CI run 42488973703; Rust 1.89.0 and 1.99.0 produced the same file map.
  The allocator-profile harness overlay is a no-op on that oracle because
  the feature is already declared there. The partitioned probe is already
  tracked there too, and the gate accepts it only when it matches the candidate.

## [0.20.1] — 2026-10-18

### Fixed

- Corrected the OAMD trim custom-presence mask mapping so bit 0 selects centre,
  bit 1 surround, bit 2 height, bit 3 top/bottom Y balance, and bit 4 listener
  Y balance. This preserves the normative nine trim configurations and prevents
  subsequent configuration boundaries from becoming misaligned.

## [0.20.0] — 2026-10-15

OpenJOC 0.20 improves ordered direct-FIR processing, adds interactive mpv
settings and live output gain, and fixes decoder, custom-layout, SOFA, and
playback-state edge cases.

### Added

- Added a compact, clickable mpv OpenJOC settings panel with persistent
  settings, Unicode-safe Windows file handling, and live output gain.
- Added runtime-gated x86 AVX adjacent-output direct FIR and a safe native
  AArch64 adjacent-output unroll. Each output retains its ordered accumulation;
  covered strict PCM comparisons remain bit-exact.

### Changed

- Updated the default downstream LAV source to the tested `a876fbc` revision.
- Added an explicit full LAV packaging option with Audio, Video, Splitter, and
  QuickSync while retaining the default audio-only one-click installer. Full
  registration waits for each process and checks its actual exit code.

### Documentation

- Clarified the historical C initializer boundary on ILP32 and the LP64
  size ambiguity, with migration steps using existing versioned initializers.
  No ABI implementation, symbol, or supported build target is changed; the
  historical binary-compatibility defect is not repaired by this clarification.

### Fixed

- Corrected point projection and generated base routes for custom two-layer
  speaker layouts to clamp and blend using their actual layer heights.
  Affected custom renders change; preset and preset-derived region projections,
  the legacy `0..QMAX` arithmetic, and the separate extent law are unchanged.
- Preserved finite f64 PCM and metadata coordinates exactly when reimporting
  scene JSON, using round-trip-accurate floating-point parsing.
- Preserved custom speaker geometry and channel order in CLI renders using
  topology overrides, performance reports, or contribution diagnostics,
  including layouts whose display names match presets.
- Kept custom layouts named `2.0` in speaker mode instead of rejecting them
  as incompatible with the preset stereo path.
- Reset CLI spatial-bridge gain history on decoder discontinuities when using
  an explicit `--topology` sidecar, even when its full topology is unchanged.
- Avoided false custom-SOFA coverage errors for resolvable shallow rotated
  triangles with conservative positive-cone certification, preserving existing
  successful neighbor selections and interpolation arithmetic.
- Length-frame ordered custom speaker channel labels in effective configuration
  descriptors, distinguishing labels such as `["A,B", "C"]` and `["A", "B,C"]`.
  Custom-layout fingerprints change; preset descriptors and fingerprints remain
  unchanged. This changes configuration identity only, not rendering or PCM.


### Additional fixes

- Corrected custom CAF front/back coordinate conversion and installed the
  pre-event OAMD topology state before applying scene events.
- Preserved delayed GStreamer PCM timestamps and semantic transport layout
  metadata across the native playback boundary.
- Preserved E-AC-3 TDAC history across equivalent dependent channel maps and
  retained dialnorm changes within grouped short frames.
- Rejected antipodal sparse SOFA interpolation coverage rather than accepting
  unsupported directions.
- Reset CLI linked gain history on in-band JOC resets.
- Corrected mpv live-gain timestamp alignment, settings navigation, Cancel and
  late-readiness handling, and gain persistence across filter-context rebuilds.
- Corrected Windows Unicode package audits and native MSVC dependency setup
  for the optional LAV packaging workflow.

### Maintenance and validation

- Factored shared decoding, AU admission, session lifecycle, rendering, output,
  and packaging boundaries without changing the frozen PCM or event contracts.
- Added frozen session-contract coverage, bounded PCM failure evidence and
  provenance, cross-platform path handling, and reproducible package checks.
- Kept the historical PCM oracle and frozen expected outputs unchanged.
  Release-version metadata admission now explicitly includes 0.20.0 while
  retaining exact external dependency and internal path/version checks.

### Scope and known limitations

- Correctness fixes may change affected custom renders or previously incorrect
  decoder output. The bit-exact performance and maintenance work is separately
  gated; this release does not claim identical PCM to 0.19.0 for every input.
- FIR measurements are scoped to the documented workloads and machines.
  They do not establish universal ARM/x86 speedups, Windows/LAV playback speed,
  or physical-device latency.
- The historical unversioned C configuration initializer remains unsafe for
  older, smaller ILP32 allocations; LP64 size ambiguity also remains. Use the
  documented versioned initializers and matching headers. Documentation does
  not repair this historical binary-compatibility defect.
- Listener orientation and virtual 9.1.6 remain experimental and host-supplied.
  No sensor integration, automatic headphone detection, physical multichannel
  hardware validation, or exact native Dolby/Apple renderer equivalence is claimed.
- The main release workflow publishes CLI/library, mpv, SDK, FFmpeg and GStreamer
  packages for macOS arm64, Linux x86_64 and Windows x64. LAV builds are separate;
  the updated source pin and optional full-package tooling do not imply a
  matching 0.20.0 LAV binary has been published.
- Nonzero output gain is not clipping protection. Existing format, routing,
  SOFA coverage and platform limitations remain in force.

## [0.19.0] — 2026-10-07

OpenJOC v0.19 expands Custom SOFA and experimental listener orientation,
improves binaural processing efficiency, and fixes decoder and playback edge cases.

### Added

- Added experimental device-independent 3DoF listener orientation to the Rust
  and C APIs (C ABI 1.7), including canonical 22.2 virtual-speaker directions.
- Added bounded local NetCDF-4/HDF5 SimpleFreeFieldHRIR SOFA loading shared by
  native and WASM builds, with setup-time HRIR sample-rate conversion.
- Added independent LAV Output gain from -20.0 to +20.0 dB, with persistent
  settings and a bit-exact 0 dB bypass, in the matching v0.19.0 Windows LAV asset.
- Added frozen-baseline strict PCM regression gates, public synthetic performance
  evidence, and native/WASM and packaging regression coverage.

### Changed

- Optimized QMF phase-row indexing and static direct-FIR processing without
  changing the arithmetic order or PCM bits on the covered regression corpus.
- Read CLI render input in bounded access units after complete preflight,
  removing the 512 MiB programme cap while preserving sample order and drain behavior.
- Raised the minimum supported Rust version to 1.89 for the portable HDF5 reader.
- Updated the Windows LAV release pin to
  `d13b7cac86c5750b5d4181569d98f44ae9a1607c` and expanded native gain/settings gates.

### Fixed

- Corrected E-AC-3 standard-coupling defaults and retained band boundaries
  across blocks; bounded following-channel exponents at the coupling start.
  Corrected four SPX attenuation coefficients and diagnostic channel inventories.
- Preserved custom-HRIR conversion gain and sinc precursors, aligned bypass
  LFE with conversion delay, and accepted standard singleton/fixed-delay SOFA
  dimensions with bounded HDF5 decompression.
- Honored selected CLI HRTFs across profiling, diagnostics and partitioned
  rendering; fixed queued multi-AU PCM pulls, late timestamp anchoring,
  EOF diagnostics and bounded C trace handling.
- Corrected positioned WAV sinks, odd WAV chunk padding, scene paths containing
  spaces, custom-layout transport and ADM PCM24 output-range diagnostics.
- Preserved LAV format transitions across preroll and serialized output-gain
  persistence with runtime settings.
- Corrected portable package runtime paths, macOS library relocation and
  package metadata, and kept WASM performance metrics bounded and current.

### Scope

- Decoder correctness fixes can change affected PCM or admit previously rejected
  streams. They are separate from the bit-exact performance changes; v0.19 is
  not claimed to produce identical PCM to v0.18 for every input.
- Public synthetic Linux measurements document the performance changes and
  their controls; they do not establish Windows/LAV playback speed, low-power
  CPU performance, or physical-device latency.
- Listener orientation remains experimental and host-supplied; there is no
  sensor integration, automatic headphone detection, or real-earphone latency
  guarantee. Virtual 9.1.6 remains experimental and binaural output is two-channel.
- Physical multichannel hardware, automatic output-layout negotiation, and
  exact native Dolby/Apple binaural equivalence remain unverified or unclaimed.
- Nonzero LAV gain has no clipping protection. The LAV asset is built separately;
  use the matching v0.19.0 package rather than the older v0.18.0 package.

## [0.18.0] — 2026-09-25

OpenJOC v0.18 adds a second built-in HRTF and the WASM bridge needed by
OpenJOC Browser's local Custom SOFA importer.

### Added

- Added SADIE II D2 / KEMAR as a built-in HRTF while retaining SADIE II D1 / KU100 as the default.
- Added CLI selection for the built-in binaural HRTF preset.
- Added a bounded WASM allocator and decoder constructor for supported local SimpleFreeFieldHRIR SOFA files.

### Changed

- Updated package metadata to C ABI 1.6 and refreshed built-in HRTF documentation and provenance.
- Added the D1/D2 selector and Custom SOFA option to the LAV binaural settings.

### Fixed

- Made built-in HRTF preset matching exhaustive across the API and WASM renderer.
- Kept SOFA parsing within explicit file, measurement, FIR, delay, and coefficient limits in WASM.

## [0.17.0] — 2026-09-09

OpenJOC v0.17 is a feature release centered on standards-aware inspection and
the LAV **JOC Stream** live inspector.

### Added

- Added the versioned offline Stream Inspector and JSON contract for bounded
  raw/container traversal, ETSI Strict and Deployed Compatibility semantics,
  JOC profiles/carriers, EMDF/OAMD observations, and partial reports.
- Added a read-only LAV **JOC Stream** property page backed by the same
  in-band decoder path, with sanitized live JSON export.
- Added the C ABI 1.5 live inspection snapshot and JSON functions.
- Added WASM/Chromium Stereo bridging, timestamped CMAF packet input, and
  OpenJOC binaural rendering with the built-in SADIE II D1 HRTF.

### Changed

- Reported programme layout separately from JOC reconstruction carriers,
  including the validated Flat-7.X profile mapping.
- Labeled live inspection values as observed-so-far and scoped them to a
  decode epoch; seek, flush, and discontinuity begin a new epoch, and EOS
  after a seek remains partial.
- Updated the Windows LAV release contract to the JOC Stream-capable
  downstream revision `147c24fe1489ded5473c2a09987430ca1070a412`.

### Fixed

- Closed Flat-7.X Speaker 2.0 routing for distinct rear-surround inputs while
  preserving the existing same-side rule and overflow scaling.
- Retained the LAV admission prefix across live DirectShow chunking and
  removed live-inspector receive-lock starvation.
- Made CMAF fixture generation deterministic and isolated host media tools
  from the FFmpeg SDK environment in CI and release jobs.

### Scope

- The offline Inspector remains the full-stream forensic tool. The LAV page
  reports only the current decoder epoch and does not claim full-stream proof.
- Flat-7.X Speaker 2.0 closure does not add automatic fold-down to physical
  5.1. Existing LAV endpoint and hardware limitations remain in force.

## [0.16.0] — 2026-09-02

OpenJOC v0.16 focuses on the playback experience after v0.15's ETSI profile
and carriage work.

### Added

- Added native Binaural (Headphones) playback in the OpenJOC LAV/PotPlayer path.
- Added explicit Custom SOFA HRTF selection with validation and persistence.
- Added the experimental virtual 9.1.6 binaural layout; 7.1.4 remains the recommended default.
- Added structured OpenJOC fallback diagnostics with stable reason categories, bounded details, and AU context when known.

### Changed

- Clarified the conventional output as Stereo (Speakers), distinct from Binaural (Headphones).
- Added additive Binaural HRTF and virtual-layout settings without renumbering existing output-policy values.
- Kept final Binaural delivery as 48 kHz, 2-channel headphone PCM.

### Fixed

- Reduced OpenJOC Status meter lock contention so Stereo, Binaural, and multichannel meter updates remain smooth without changing PCM, delivery cadence, or timestamps.
- Kept ordinary AC-3 and non-JOC E-AC-3 on the stock decoder path without false fallback warnings.

### Validation

- Added/updated Custom SOFA lifecycle, 7.1.4/9.1.6 layout, output-contract, fallback-diagnostic, meter, release-packaging, and LAV provenance coverage.
- Validated the exact LAV v0.16 release pin and corresponding-source overlay against the current downstream diff.

### Known limitations

- No head tracking or automatic headphone detection; Custom SOFA is a user-selected local dataset, not personalization.
- Virtual 9.1.6 is experimental and is not claimed to be better than 7.1.4; Binaural output remains 2-channel.
- Exact native Dolby/Apple binaural equivalence is not claimed.
- Flat-7.X to physical 5.1 automatic fold-down remains unsupported.
- Status pages display only the first eight channels for outputs with more than eight channels.

## [0.15.0] — 2026-09-01

OpenJOC 0.15.0 expands the public ETSI JOC profile and carriage surface while
keeping admission fail-closed and separating validated behavior from evidence
that remains synthetic or core-level.

### Added

- Added public ETSI Table 47/48 `joc_dmx_config_idx` coverage for idx0 through
  idx4, including true Flat-7.X, 5.X+2, and the phase-signaling variants;
  reserved idx5 through idx7 remain rejected.
- Added General E-AC-3 JOC assembly for I0 with ordered D0 through D7
  dependents, plus legal 1-, 2-, 3-, and 6-block syncframe grouping into one
  1,536-sample processing unit.
- Added the constrained ETSI CMAF E-AC-3 JOC path for `ec-3`/`dec3` tracks,
  including fragmented samples, cross-validated metadata, and strict rejection
  of Type 2, D1+, and short-block CMAF inputs.
- Added the standards-defined original-syntax AC-3 I0 plus E-AC-3 D0 JOC
  frontend, with LAV admission for supported legacy-core elementary streams.

### Changed

- Raw elementary streams, ordinary containers, and CMAF samples retain the
  original compressed payload at their respective boundaries; in-band JOC
  classification remains authoritative over container labels.
- LAV keeps ordinary AC-3 and non-JOC E-AC-3 on the stock decoder path while
  confirmed JOC uses the bounded OpenJOC lane.
- Stereo composition now uses the established compatibility presentation for
  the admitted common profile, without adding a second reconstructed-object
  Stereo contribution.

### Fixed

- Explicit-channel routing now rejects semantic layouts that cannot be mapped
  to the selected output route instead of accepting an ambiguous channel shape.

### Validation / compatibility

- Synthetic end-to-end coverage exercises idx0 through idx4, full and sparse
  5- and 7-input reconstruction, General multi-dependent assembly, short-block
  grouping, legacy-core carriage, and constrained CMAF carriage.
- Raw ES and CMAF fixture PCM is bit-identical, and the CMAF compressed payload
  remains byte-exact before and after the container boundary.
- Real-media evidence is common-profile evidence for idx0, valid-tail/core
  evidence for idx1, and partial core evidence for idx4. idx2, idx3, General
  multi-dependent, short-block, and CMAF evidence remains synthetic-only.

### Known limitations

- LAV Stereo is compatibility Stereo, not binaural or HRTF spatialization.
  Select a downstream-supported output policy; OpenJOC does not infer the
  physical endpoint's speaker count.
- Flat-7.X explicit `Lb/Rb` does not automatically fold into a 5.1 route;
  incompatible explicit-channel selections fail as `UnsupportedRoute`.
- Reconstructed ADM is interoperability output, not recovery of the original
  authored identity or master, and lossless round-trip and exact native-
  renderer perceptual equivalence are not guaranteed.
- Legacy AC-3 core plus E-AC-3 D0 is supported as the bounded elementary-stream
  carriage. A legacy-core mixed MP4 mutation remains deferred and is outside
  the standard CMAF claim. Malformed streams remain fail-closed.

## [0.14.0] — 2026-08-30

OpenJOC 0.14.0 improves the Windows LAV/DirectShow playback experience with
dedicated OpenJOC controls, configurable E-AC-3 dialnorm handling, and
corrected channel metering.

### Added

- Added a dedicated **OpenJOC** settings page to the OpenJOC LAV Audio Decoder.
- Added **Calibrated (Recommended)** and **Unity / Compatibility** programme
  dialnorm policies. Calibrated respects encoded E-AC-3 dialnorm; Unity uses
  unity programme gain for compatibility with paths that do not apply the same
  calibration.

### Changed

- Moved OpenJOC output-layout selection from generic Audio Settings to the
  dedicated OpenJOC page without changing the seven fixed output policies.
- Added guidance to select a PCM layout supported by the downstream renderer;
  stereo headphones and 2.0 speakers should use Stereo.

### Fixed

- Corrected OpenJOC Status channel meters that could remain pinned near
  full-scale. Valid strict OpenJOC PCM now feeds the existing read-only LAV
  volume-statistics path; decoded PCM samples are unchanged.

### Documentation

- Updated the Windows LAV / PotPlayer guide and maintained Simplified Chinese
  translation for the new controls, dialnorm policy, and output-layout boundary.

### Known limitations

- The Status page displays at most eight channels. Physical endpoint support and
  any downstream layout conversion remain outside OpenJOC.
- Reconstructed ADM output is not claimed to be perceptually equivalent to a
  proprietary native JOC renderer.

## [0.13.0] — 2026-08-27

OpenJOC 0.13.0 adds scoped reconstructed dynamic ADM export from decoded JOC
object scenes and closes the current decoded-object semantic boundary without
claiming original ADM recovery or native-renderer parity.

### Added

- Added a typed, carrier-local decoded JOC Object ↔ decoded OAMD dynamic
  metadata binding for the exact admitted 15-object profile.
- Added reconstructed dynamic ADM Objects with decoded position events and
  explicit OAMD-to-ADM Cartesian coordinate conversion.
- Added independent decoded-scene, object-binding, coordinate, interpolation,
  BW64/CHNA, ADM-structure, deterministic-fixture, and real-media regression
  coverage for the supported export path.

### Changed

- `export-adm` now uses the admitted decoded-object mapping while preserving
  generated export identities, the legal 5.1 transport bed, and separate Base
  LFE handling.
- Signed 24-bit ADM export remains fail-closed for non-finite or out-of-range
  decoded PCM; no clipping, hidden limiting, or per-object normalization is
  introduced.
- Unsupported binding profiles remain neutral in best-effort mode or reject in
  strict mode. The generated ADM is an interoperability representation, not a
  recovered authored Atmos master.

### Known limitations

- Structural and decoded-scene correctness does not guarantee perceptually
  identical localization to a native JOC final renderer. A residual
  localization difference was observed in at least one real-world validation
  programme; native JOC playback remains the reference where exact
  native-renderer localization is required.
- Non-LFE Base full-band final-scene contribution remains inconclusive. Base C
  energy and the original authored Bed do not authorize an additional ADM
  export without a separate scene-composition and double-counting proof.
- The OpenJOC C ABI remains experimental at version 1.4; the package release
  version does not change the ABI version.

## [0.12.0] — 2026-08-25

OpenJOC 0.12.0 adds truthfully negotiated multichannel PCM transport to the
Windows DirectShow/LAV integration without widening the automatic or physical
hardware claims.

### Windows DirectShow / LAV

- Added seven explicit fixed output policies: Stereo, 5.1, 7.1, 5.1.2,
  5.1.4, 7.1.2, and 7.1.4. Each makes one exact 48 kHz
  `WAVEFORMATEXTENSIBLE` IEEE-float proposal with its semantic channel order
  and channel mask; there are no fallback masks or alternate proposals.
- Verified raw and MP4 JOC transport with actual sample delivery through a
  strict DirectShow capture sink, including exact frame sizing, checked
  10/12-channel buffers, flush, seek, EOS, reopen, and policy switching.
- Preserved ordinary E-AC-3 on the stock LAV/FFmpeg path and kept E-AC-3
  passthrough authoritative.
- Preserved lifecycle failure atomicity and reset diagnostics across decoder
  recreation and policy changes.
- Automatic downstream semantic layout discovery remains
  `AUTO_NOT_RELIABLE`; Stereo remains the default and layouts must be selected
  explicitly.
- OpenJOC does not infer layouts from device names, perform Bass Management,
  or route one logical LFE to physical subwoofers. Physical multichannel
  hardware playback remains unverified on the release machine.
- The OpenJOC C ABI remains 1.4.

## [0.11.0] — 2026-08-23

OpenJOC 0.11.0 combines the accepted arbitrary-speaker-geometry renderer with
the accepted Windows zero-friction onboarding surface.

### Renderer geometry

- Added additive arbitrary user-defined speaker geometry through
  `--layout-file`, the canonical Rust `SpeakerLayout` API, and C ABI 1.4.
- Custom layouts support up to 64 output channels, deterministic declared
  channel order, logical LFE isolation, truthful unmasked WAV, and coordinate-
  preserving CAF metadata.

### Windows onboarding

- Added the accepted OpenJOC LAV 0.11 onboarding surface with Explorer-first
  `install.bat`, `verify.bat`, `uninstall.bat`, automatic UAC handling,
  rollback, and PotPlayer quick-start documentation.
- The validated DirectShow/LAV host output remains stereo float PCM; arbitrary
  renderer geometry does not imply arbitrary DirectShow or PotPlayer output.
- The frozen Windows LAV asset is `openjoc-lav-0.11.0-windows-x64.zip`.
- The corresponding-source asset is `openjoc-lav-0.11.0-corresponding-source.zip`.
- The OpenJOC C ABI is version 1.4; ABI 1.3 callers remain compatible.

## [0.10.0] — 2026-08-22

OpenJOC 0.10.0 — Windows DirectShow / LAV Filters Integration adds an
OpenJOC-enabled LAV Audio Decoder for the Windows DirectShow ecosystem.

### Windows integration

- Added the public [LAVFilters-OpenJOC downstream fork](https://github.com/chyinan/LAVFilters-OpenJOC), based on LAV Filters 0.83 and tagged `openjoc-0.10.0`.
- Confirmed E-AC-3 JOC is positively admitted to OpenJOC while ordinary E-AC-3 remains on the stock LAV/FFmpeg path.
- Kept E-AC-3 passthrough authoritative on the existing LAV bitstream path.
- Validated raw E-AC-3 JOC and MP4 E-AC-3 JOC in PotPlayer, including seek, EOS, reopen, stop/reopen, side-by-side installation, uninstall, and stock LAV rollback.
- The OpenJOC-enabled DirectShow filter uses a separate COM identity and currently delivers stereo float PCM.

### Source and distribution

- The frozen LAV binary is `openjoc-lav-0.10.0-windows-x64.zip`.
- The corresponding-source asset is `openjoc-lav-0.10.0-corresponding-source.zip` and includes the recursive source/license closure.
- OpenJOC standalone core, CLI, SDK, and C ABI remain Apache-2.0; the downstream LAV integration follows the applicable GPL-compatible upstream terms, with the combined LAV distribution classified as GPL-3.0-only.
- This integration is not endorsed by LAV Filters, FFmpeg, PotPlayer, Dolby, Microsoft, or SADIE.

### Scope boundary

The validated DirectShow/LAV output is stereo float PCM. The standalone
OpenJOC renderer's multichannel capabilities are not claims about LAV
DirectShow output in this release.

## [0.9.2] — 2026-08-21

OpenJOC 0.9.2 delivers production-scale streaming reconstructed ADM BWF export
and closes the maintainer's real-programme acceptance gate.

### Hotfixes

- Replaced compressed-input `export-adm` scene capture with a bounded-memory
  preflight plus one sequential PCM decode that writes ReconstructionBasis rows
  and Base LFE directly into signed 24-bit interleaved PCM.
- Kept diagnostic capture limits unchanged; production ADM export no longer
  retains full-duration internal Base, JOC-input Base, LFE, reconstruction-row
  vectors, or reconstruction JSON.
- Added deterministic ADM planning, duration/track/size overflow checks,
  exact per-track sample-count enforcement, and one-AU PCM staging
  high-watermark evidence.
- Replaced the private `BW64`-only output contract after real Logic/Dolby
  interoperability rejection. Files whose sizes fit use exact `RIFF/WAVE`
  accounting and a leading 64-byte `JUNK` reserve; oversized files use
  `RF64/WAVE` with a validated first `ds64` and 64-bit size/sample semantics.
- Matched the interoperable chunk layout `JUNK|ds64`, `fmt `, `data`, `axml`,
  `chna`, `dbmd`; the generated DBMD contains only the public EBU Supplement 6
  envelope and never copies or invents reserved Atmos segment payloads.
- Rebuilt generated ADM XML with EBUCore 2016 placement, standard element ID
  syntax, audioStream/audioTrack layers, child-element IDRefs, timed neutral
  object blocks, and exact AXML↔CHNA UID/track-format/pack-format links.
- Made ADM BWF validation independent of the writer: it parses RIFF, RF64, and
  legacy BW64, seeks across `data`, bounds `axml`/`chna`, validates `ds64`, PCM
  arithmetic, chunk accounting, ADM XML IDs/IDRefs, and CHNA relationships.
- After R1 reached Atmos parsing but failed with `unsupported bed ID: 1`, added
  Dolby Atmos master profile validation and corrected object IDs to start at
  `AO_100B`. Base LFE now occupies a legal generated 5.1 bed; the other five
  channels are deterministic silence and explicitly reported as transport
  placeholders rather than recovered authored PCM.
- Made output/report publication transactional, including rollback-safe
  replacement behavior on Windows, and added interactive throttled progress
  with quiet non-TTY and `--no-progress` behavior.
- Added a project-owned synthetic interoperability-fixture generator and
  reference-independent regressions. `.wav` is the recommended name;
  `.bw64` remains a legacy filename alias and does not force a BW64 signature.
- Preserved fail-closed out-of-range PCM rejection and the unresolved
  semantic/report boundary. This is not original ADM recovery or a lossless
  conversion. R2 imports correctly in Logic as one bed plus two Objects, while
  DEE parses it and then rejects non-Dolby authoring provenance. Direct DEE
  interoperability remains unsupported and unclaimed. The verified production
  workflow is OpenJOC ADM → Logic import/re-export → Dolby Encoding Engine.

## [0.9.1] — 2026-08-21

OpenJOC 0.9.1 is a focused post-release hotfix for real compressed-input ADM
export and Windows ecosystem runtime qualification.

### Hotfixes

- Fixed `export-adm` compressed-input staging so the decoder receives an
  uncreated `root/scene` beneath an owned temporary root; decode failures and
  successful exports both clean the root without weakening overwrite safety.
- Added end-to-end compressed-input ADM export coverage, adjacent report and
  validator checks, and success/failure staging-cleanup regressions.
- Fixed Windows SDK and custom FFmpeg ecosystem packages to ship the complete
  recursive non-system PE DLL closure for their runtime roots.
- Made ecosystem verification hermetic, added Windows negative missing-DLL
  smoke coverage, recursive zero-missing closure audits, and isolated
  Linux/macOS loader-path verification.
- Made `reconstructed.wav` the primary ADM BWF filename convention while
  retaining `.bw64`; both extensions emit and validate the same BW64 WAVE-family
  container.

## [0.9.0] — 2026-08-21

OpenJOC 0.9.0 — Interchange & Ecosystem adds reconstructed ADM/BW64 export,
qualified ecosystem package surfaces, and a public self-test workflow around
the existing decoder, renderer, and player integrations.

### Reconstructed ADM/BW64

- Added `openjoc export-adm` and `openjoc validate-adm` with deterministic
  `ds64`, `fmt `, `data`, `axml`, and `chna` output plus an adjacent
  `*.adm-report.json` loss/provenance report.
- Kept the renderer-independent boundary honest: `ReconstructionBasis` rows
  are exported as neutral reconstructed signals while the unresolved
  audio-to-spatial-metadata binding is reported as `UNRESOLVED`; strict policy
  rejects it rather than guessing.
- Documented ITU-R BS.2076-3, ITU-R BS.2088-2, EBU `chna` semantics, generated
  names, loss boundaries, deterministic timing, and deferred DAW testing.

### Ecosystem and self-test

- Added deterministic SDK, custom FFmpeg, and GStreamer plugin pack builders
  with package manifests, dependency/license inventories, checksums, private
  path scans, extraction verification, and target runtime smoke gates.
- Added `openjoc self-test` and a project-owned public synthetic JOC fixture
  generation/qualification procedure.
- Preserved the experimental C ABI at 1.3; the package version does not imply
  permanent ABI stability during 0.x.

### Release limitations

- The ADM output is reconstructed interoperability metadata, not original ADM
  master recovery or a lossless JOC round trip.
- The FFmpeg archives are custom OpenJOC builds, not official upstream FFmpeg
  releases; GStreamer packs require the recorded matching runtime.
- Real DAW import testing and physical Linux/Windows multichannel hardware
  playback remain outside the automated 0.9 acceptance boundary.

## [0.8.0] — 2026-08-20

OpenJOC 0.8.0 — Cross-Platform Player Integration extends the shared OpenJOC
renderer from an embeddable library surface into a qualified cross-platform
player-capable stack. Users of 0.7.0 are encouraged to upgrade for the new
player integrations, native 22.2 output, built-in binaural resource, and
accumulated integration fixes.

### Highlights

- One OpenJOC renderer supplies the same spatial semantics to the CLI, Rust and
  C APIs, GStreamer, FFmpeg integrations, and the OpenJOC-enabled mpv bundles.
- Native 22.2 rendering follows ITU-R BS.2051-3 Sound System H with 24 PCM
  channels, 22 spatial speakers, and separate LFE1/LFE2 destinations.
- `--binaural` works offline with the bundled generic SADIE II D1 KU100 HRIR
  resource at 48 kHz and 256 taps; compatible custom SOFA input remains
  supported.

### Spatial Rendering

- Generalized the multilayer projection path for the 22.2 bottom, middle,
  upper, and top speaker layers while preserving semantic speaker identity
  equivalence and the existing DSP contracts.
- Closed the real-media 22.2 rendering path with explicit 24-channel output,
  semantic channel ordering, and LFE1/LFE2 handling.
- Preserved the distinction between physical 2.0 `FL`/`FR` rendering and
  binaural virtual-speaker rendering to Left Ear/Right Ear. Both are stereo
  PCM, but they are not the same render.

### Binaural

- Added the built-in SADIE II D1 KU100 generic HRTF with no runtime network
  dependency or personalized-HRTF claim.
- Kept the existing interpolation, integer delay alignment, direct/partitioned
  convolution, LFE policy, sample-rate checks, and custom SOFA override path.
- Added required SADIE II publisher, license, attribution, citation, and
  resource-hash records to the release notice surfaces.

### GStreamer

- Added the native Rust `gst-plugin-openjoc` integration with `openjocclassify`
  and `openjocdec`, positive JOC autoplugging, ordinary E-AC-3 isolation,
  decoder lifecycle/EOS/drain/seek handling, output-target negotiation,
  physical speaker rendering, binaural output, and semantic channel masks.
- Preserved exact frontend PCM parity by keeping OpenJOC responsible for the
  spatial DSP while GStreamer supplies buffer and device transport.

### FFmpeg

- Added the external libavformat-facing packet/frame bridge with bounded
  packet-to-access-unit assembly, rational timestamps, AVFrame output,
  channel-layout semantics, binaural/22.2 targets, drain/flush/seek handling,
  and controlled PCM parity.
- Added the native `libopenjoc` libavcodec wrapper as a reproducible source
  patch for FFmpeg 9.0.1 and the recorded master baseline. Stock `eac3` is
  preserved and the OpenJOC decoder remains explicitly named.
- Published the exact pinned FFmpeg bases, patch hashes, configure policy, and
  OpenJOC C ABI integration metadata without vendoring FFmpeg source.

### mpv / Player Integration

- Added the pinned mpv 0.41.0 OpenJOC patchset and master compatibility patch,
  including positive JOC selection, ordinary E-AC-3 isolation, explicit
  decoder overrides, passthrough separation, binaural transport, and physical
  2.0/5.1/7.1.4/9.1.6/22.2 profiles.
- Added `openjoc-mpv` extract-and-run bundles for qualified macOS arm64, Linux
  x86_64, and Windows x64 environments. Ordinary E-AC-3 continues through
  `eac3`; confirmed JOC selects `libopenjoc`.
- Release candidates are named `openjoc-mpv-0.8.0-<platform>` and record the
  exact OpenJOC commit, pinned stack, dependency closure, package checksums,
  and qualification metadata in `BUILD_INFO` and related manifests.

### Cross-Platform Packaging

- Retained the OpenJOC CLI/library platform assets, public `openjoc.h`, C ABI
  1.3 libraries, and checksums while adding the player bundle asset surface.
- Qualified macOS arm64, Linux x86_64, and Windows x64 player paths with
  reproducible archive creation, runtime/dependency audits, third-party
  notices, HRTF identity checks, and private-path scans.
- macOS packages are ad-hoc signed where required and are not Developer-ID
  signed or notarized. Linux/Windows software paths are CI-qualified; physical
  multichannel speaker playback has not been separately validated on
  Linux/Windows hardware.

### API / ABI

- Kept the experimental versioned C ABI at 1.3; the package version is 0.8.0
  and does not change the ABI major/minor.
- Preserved classifier, streaming session, native FFmpeg consumer,
  struct-size compatibility, panic containment, and multi-instance contracts.

### Fixes

- Hardened cross-platform package dependency closure, license inventory,
  runner-path sanitization, Windows DLL checks, archive/checksum naming, and
  portable synthetic qualification fixtures.
- Kept the cross-terminal CLI progress refresh fix and reconciled release
  metadata warnings without changing DSP behavior.

### Known Limitations

- The C ABI remains experimental during OpenJOC 0.x.
- FFmpeg/mpv integrations are project-provided custom source patches/builds;
  upstream FFmpeg and mpv do not officially ship OpenJOC, and the bundles are
  not official upstream distributions.
- Linux/Windows physical speaker-system playback is outside this qualification
  boundary; CI qualifies PCM generation and transport instead.
- The macOS player bundle is ad-hoc signed and not notarized. Linux packages
  target the Ubuntu 24.04/glibc baseline recorded in `BUILD_INFO`; Windows
  packages use the qualified MSYS2 MinGW-w64 extract-and-run DLL model.
- Existing packet/input, semantic-binding, custom-SOFA coverage, and other
  fail-closed limitations remain as documented in `docs/KNOWN_LIMITATIONS.md`.

### Upgrade Notes

Users of 0.7.0 should upgrade to 0.8.0 for the new GStreamer, FFmpeg, and mpv
integration surfaces, native 22.2 rendering, built-in generic binaural HRTF,
cross-platform player packages, and accumulated correctness and packaging
hardening. The 0.7.0 library and CLI contract remains the foundation of the
upgrade; the C ABI remains experimental.

## [0.7.0] — 2026-08-19

OpenJOC 0.7.0 — Library Integration & Output Fidelity makes the decode/render
engine embeddable and completes important speaker-output fidelity and level
policy work. Users of 0.6.0 are strongly encouraged to upgrade.

### Highlights

- A headless Rust `OpenJocSession` / `OpenJocConfig` API accepts one complete
  E-AC-3 JOC access unit per packet and returns owned interleaved `f32` PCM with
  sample-domain timestamps, semantic channel labels, drain, flush, reset, and
  discontinuity handling.
- The CLI continues to use the shared engine, while separate sessions remain
  independent and the core does not require CLI parsing, terminal access, or
  filesystem output.

### Library & C Integration

- Added the experimental C ABI 1.1 with public `openjoc.h`, opaque decoder
  handles, numeric status codes, instance-owned errors, panic containment, and
  `struct_size` forward compatibility. ABI 1.0-size configuration callers are
  accepted with calibrated Default dialnorm behavior.
- Extended the source integration surface to experimental ABI 1.2 with a
  framework-neutral, bounded compressed-stream decoder handle. It reuses the
  proven packet/AU bridge for fragmentation, multi-AU input, positive JOC
  admission, semantic output order, drain, and reset while preserving all ABI
  1.0/1.1 callers.
- Platform release archives now carry the public header and the generated
  static/shared C ABI libraries, including the Windows import library where
  produced.
- The Rust API reports the public output delay: 609 samples for speaker output
  and 577 samples for binaural output.

### Output Fidelity

- Corrected the real-media 2.0 spatial projection path while retaining semantic
  `FL`/`FR` speaker identities.
- Applied the public Lo/Ro and Lt/Rt overload-protection scaling for supported
  Base downmixes; Auto continues to follow `dmixmod`.
- Added common linked speaker-output headroom behavior after combined speaker
  contribution. This is output headroom behavior, not a mastering limiter.

### Dialnorm & Output-Level Policies

- Completed calibrated program-level dialnorm handling across Base, Object, and
  full-program paths. Default is the recommended calibrated decoder behavior;
  Digital explicitly selects encoded digital calibration; Analog is an
  advanced unity-dialnorm compatibility/diagnostic policy.
- Added optional `--normalize-peak TARGET_DBFS` as a disabled-by-default,
  offline post-render sample-peak normalization step using one common static
  gain. It is separate from DRC and dialnorm and is not LUFS or true-peak
  normalization.

### CLI / Developer Experience

- Unified render diagnostics identify physical speaker output separately from
  binaural Left Ear/Right Ear output and report layout, channel order, policy,
  latency, and PCM frame/sample counts.
- Documented the offline workflow:
  `openjoc render-joc input.m4a --layout 7.1.4 --normalize-peak -0.1 -o output.wav`.
- Clarified that 0.7.0 provides the foundation for external-player and media-
  framework adapters; FFmpeg, GStreamer, mpv, VLC, DirectShow/LAV, and
  PotPlayer adapters are not shipped.

### Known Limitations

- The C ABI remains experimental and may evolve during OpenJOC 0.x.
- The packet API requires exactly one complete JOC access unit per push;
  arbitrary byte fragmentation and multiple AUs per push are unsupported.
- Binaural output still requires a compatible user-provided SOFA dataset, with
  finite supported container/profile boundaries and fail-closed sparse or
  out-of-domain coverage.
- JOC clip-gain rendering semantics remain outside the public renderer.

### Upgrade Notes

OpenJOC 0.7.0 includes important corrections to stereo downmix gain staging,
final speaker-output headroom behavior, and dialnorm program-level calibration.
Users of 0.6.0 are strongly encouraged to upgrade.

## [0.6.0] — 2026-08-18

OpenJOC 0.6.0 — Stereo, Binaural & Decoder Policy expands the public
speaker, source-routing, decoder-policy, and binaural workflows. Users of
earlier 0.x releases are strongly encouraged to upgrade due to the combined
reconstruction, routing, stereo, and binaural improvements.

### Added

- Fixed source routing and Named direct routing for the admitted neutral route
  identifiers, including deterministic Named fallback families where the
  current layout supplies a valid target set.
- E-AC-3 metadata-driven dynamic-range controls: Disabled, Line, RF, and
  Custom boost/cut percentages.
- Public `2.0` speaker stereo with `Auto`, Lo/Ro, and Lt/Rt downmix policies,
  `dmixmod` selection, public mix metadata, and optional metadata-gated LFE
  fold-down.
- Deterministic SOFA HRIR interpolation for safely covered spherical segments
  and triangles, including delay/ITD-aware ear alignment.

### Changed

- Dynamic Spread/Pair projection now uses the corrected admitted pair
  geometry and deterministic fail-closed handling for unsupported combinations.
- Binaural rendering now defaults to the internal virtual speaker field
  `7.1.4`, supports larger public virtual fields when the supplied SOFA data
  covers them, and always writes two-channel Left Ear/Right Ear output.
- Physical speaker layout and binaural virtual layout are documented and
  validated as separate concepts. The simple binaural CLI form is
  `--binaural --sofa FILE`; `--virtual-layout` selects only the internal field.
- Release-facing capability, routing, decoder-policy, stereo, binaural, and
  limitation documentation now describes the 0.6.0 public contract.

### Fixed

- Corrected automatic 2.0 JOC rendering so Base channels remain on the
  normative Auto/Lo/Ro/Lt/Rt downmix path while reconstructed JOC objects use
  generic spatial projection to the physical `FL`/`FR` pair.

### Known limitations

- Binaural rendering requires a user-provided compatible SOFA file; no generic
  HRTF is bundled. The admitted SimpleFreeFieldHRIR/NetCDF CDF-1 boundary,
  sample-rate match, sparse/outside-domain fail-closed behavior, and no
  silent resampling policy remain in force.
- `2.0` Base reductions remain constrained to the publicly specified channel
  set; unsupported Base back/height combinations fail closed and no playback
  crossover or bass-management DSP is invented.
- Friendly Named display names remain unavailable; neutral route identifiers
  are used. Unsupported Named cells and malformed route inputs fail closed.
- `dialnorm` remains decoded metadata and is not applied as calibrated
  playback-level normalization.

## [0.5.0] — 2026-08-17

OpenJOC 0.5.0 is a feature release focused on reconstruction fidelity and the
generic spatial-rendering path. Users of 0.4.x are strongly encouraged to
upgrade because this release corrects reconstruction timing and synthesis
behavior in addition to adding new output and dynamic-object coverage.

### Added

- Public speaker presets for `5.1.4`, `7.1.2`, `7.1.6`, and the `9.1`, `9.1.2`,
  `9.1.4`, and `9.1.6` family, extending the admitted preset set through
  `9.1.6`.
- Semantic Core Audio Format multichannel output for layouts whose speaker
  identities cannot be represented exactly by WAVEFORMATEXTENSIBLE.
- Ordinary Dynamic Region/Zone, Dynamic Extent, and Dynamic ChannelLock
  rendering for the admitted topology family, including Region × Extent and
  the unified Region-first/ChannelLock-precedence composition.

### Changed

- The speaker path now uses one generic full-XYZ, data-driven layer/row/anchor
  projector. Layout names select topology data and semantic channel order;
  they do not select separate projection mathematics.
- Speaker output now has an explicit semantic channel-order contract. WAV
  output remains fail-closed when a standard speaker mask cannot represent the
  requested layout; CAF preserves the richer semantic channel descriptions.
- Release-facing capability, limitation, provenance, installation, and
  platform documentation now identify 0.5.0 as the current release line.

### Fixed

- Corrected QMF reconstruction synthesis behavior and retained the 577-sample
  round-trip contract.
- Corrected Base/ReconstructionBasis timeline handling so the renderer input
  has zero lag under the established R2 alignment contract.
- Corrected generic point projection across X, Y, and Z, including endpoint,
  symmetry, normalization, wide-channel, and upper-row behavior.
- Corrected 7.1 and 7.1.4 speaker identity/order so back-left/back-right
  precede side-left/side-right in the public channel sequence.
- Preserved transactional output, overwrite checks, and input/output alias
  protection, including the empty-overwrite-prompt fix.

### Performance

- Retained the landed E-AC-3 reconstruction and JOC-stage performance work,
  including invariant QMF table reuse and versioned performance diagnostics.

### Known limitations

- Authored-object binding and the codec-domain JOC operator `T(t)` remain
  unresolved. The speaker bridge is experimental and makes no Dolby or
  Reference Player equivalence claim.
- Selector-6 special behavior, Spread/Pair, Fixed/Named routing, rare Region
  fallback/tie cases, >2-layer semantics, 22.2, and broader binaural policies
  remain withheld. Binaural output remains limited to the six exact-HRIR
  layouts; 7.1.6 and the 9.1 family are CAF speaker-output paths only.
- Real-media subjective listening and long-render acceptance remain manual
  release steps; synthetic regressions do not establish realtime readiness.

## [0.4.2] — 2026-08-16

OpenJOC 0.4.2 is a focused patch release for JOC reconstruction diagnostics
and safer `render-joc` output handling. It preserves the 0.4.x feature freeze
and does not change JOC decoding or rendering semantics.

### Improved

- JOC QMF reconstruction caches invariant phase and prototype tables while
  retaining identical reconstruction output checksums.
- Versioned performance reports include opt-in JOC reconstruction-stage timing
  diagnostics, including QMF analysis/synthesis and matrix reconstruction.
- `render-joc` preflights WAV/report collisions and input/output aliases,
  prompts interactively with `[y/N]`, and supports `--overwrite` for scripts
  and non-interactive use.
- Authorized output replacement remains transactional: a failed render keeps
  the previous final output and performance report intact.

### Known limitations

- The QMF and speaker/WAV measurements are synthetic engineering diagnostics;
  representative real E-AC-3/JOC media still requires a real-media performance
  retest. These measurements do not establish realtime readiness.
- `JocSpatialBridge` remains Experimental and `SemanticBindingState` remains
  `Unresolved`; no renderer-fidelity equivalence with Dolby is claimed.

## [0.4.1] — 2026-08-16

OpenJOC 0.4.1 is a patch release focused on real-world usability, diagnostics,
and OAMD configuration correctness.

### Fixed

- Ordinary valid `render-joc` input no longer requires users to provide
  `--trim-config-count` when it is omitted. The shared normative OAMD default
  resolves `NUM_TRIM_CONFIGS` to `9`; the explicit option remains available as
  an expert override.
- OAMD configuration resolution is consistent across render, decode, and
  inspect paths without changing `AUTO` profile selection or rendering
  semantics.

### Improved

- `render-joc` provides TTY-aware terminal progress on stderr and supports
  `--no-progress` for explicit opt-out without corrupting stdout diagnostics.
- `--performance-report` writes versioned machine-readable stage timings and
  frame percentile diagnostics.
- Low-risk render and WAV allocation improvements reduce avoidable per-frame
  work while retaining the existing output contract.

### Known limitations

- Synthetic benchmarks improved substantially, but real E-AC-3/JOC performance
  still requires qualification on representative media. A real-media
  performance retest is required.
- `JocSpatialBridge` remains Experimental and `SemanticBindingState` remains
  `Unresolved`; no renderer-fidelity equivalence with Dolby is claimed.

## [0.4.0] — 2026-08-15

OpenJOC 0.4.0 is a feature release that makes the experimental JOC spatial
rendering path usable from decoded real-JOC input while preserving explicit
semantic and fidelity boundaries.

### Added

- End-to-end experimental JOC speaker rendering through the existing
  `JocSpatialBridge`, with explicit bridge-control topology, persistent AU
  state, selectable 5.1/5.1.2/7.1/7.1.4 WAV output, and truthful render
  diagnostics.
- Automatic real-JOC bridge-control assembly from decoded metadata and
  codec-coordinate state; `CONTROL.json` is now an optional complete explicit
  override/test input rather than a normal rendering requirement.
- Real-JOC SOFA-backed binaural rendering through static virtual-speaker
  directions, exact HRIR preflight, direct or partitioned convolution, complete
  causal tail draining, and an explicit renderer-level LFE policy.

### Changed

- `AUTO` remains the normal user-facing validation default. It evaluates
  `ETSI_STRICT` first and selects `OBSERVED_VENDOR_COMPAT` only for the existing
  fully admitted compatibility set; explicit `ETSI_STRICT` never falls back.
- `CONTROL.json` remains an optional complete explicit override/test input.
  Ordinary supported real-JOC rendering assembles bridge control automatically
  from decoded JOC/OAMD/reconstruction state.

### Rendering

- `render-joc` exposes deterministic `5.1`, `5.1.2`, `7.1`, and `7.1.4`
  speaker presets with stable public WAV channel order and separate LFE
  handling.
- The generic library layout engine remains broader than the admitted CLI
  preset list. Unadmitted 2.0, 5.1.4, 7.1.2, 9.1.4, 9.1.6, and 22.2 CLI
  outputs are not introduced by this release.

### Binaural

- Real JOC binaural output first renders a selected virtual speaker layout and
  then applies user-supplied exact-direction SOFA HRIR data. `direct` is the
  reference backend; `partitioned` is the efficient fixed-partition backend.
- The renderer requires an explicit LFE policy: `exclude` or
  `equal-power-dual-mono`. These are OpenJOC renderer policies, not JOC
  semantics or vendor bass-management behavior.

### Experimental

- The workflow uses the existing `AUTO`, `ETSI_STRICT`, and
  `OBSERVED_VENDOR_COMPAT` profile policy. `SemanticBindingState` remains
  `Unresolved`; no authored-object mapping or vendor-fidelity claim is added.

### Known Limitations

- The preset geometry is data consumed by the generic bridge; 2.0 remains
  blocked by unspecified LFE/bass fold-down policy. The generic library
  accepts arbitrary validated N-channel `SpatialLayout` data, including
  multi-axis and high-channel-count layouts; the CLI exposes only the four
  admitted convenience presets. 5.1.4, 7.1.2, 9.1.4, 9.1.6, and 22.2 remain
  blocked by missing admitted clean geometry. Ordinary WAV output remains
  RIFF-only without speaker-label metadata.
- JOC binaural output is stereo speaker virtualization through a user-supplied
  exact-direction SOFA bank; it makes no official vendor-fidelity or bit-exact
  reference-renderer claim, does not resolve semantic binding, and requires
  matching SOFA/input sample rates. Public real-media smoke fixtures may
  remain unavailable.

## [0.3.0] — 2026-08-15

OpenJOC 0.3.0 is a feature release focused on a spatial-rendering foundation,
an experimental JOC spatial bridge, and clearer user-facing profile selection.

### Added

- Explicit spatial-scene rendering with validated 2D speaker layouts, 3D
  explicit-triplet layouts, sample-accurate trajectories, and caller-owned
  block outputs.
- Static binaural rendering with a direct FIR reference backend, a uniform
  partitioned-convolution backend, and strict local `SimpleFreeFieldHRIR`
  SOFA import for the supported NetCDF classic CDF-1 subset.
- `JocSpatialBridge` for codec-coordinate binding, spatial projection, Q32 gain
  scheduling, and linear accumulation in the supported ordinary domain.

### Changed

- User-facing `decode` and `decode-payload` profile selection now defaults to
  `AUTO`, which tries `ETSI_STRICT` before selecting a fully admitted
  `OBSERVED_VENDOR_COMPAT` fallback.
- `ETSI_STRICT` remains explicit and strict; it never falls back. The canonical
  observed-deviation policy name is `OBSERVED_VENDOR_COMPAT`.
- Public bridge and profile names are stable functional names; maturity,
  validation evidence, and unresolved semantics are documented separately.

### Experimental

- 0.3.0 introduces an experimental implementation of the JOC spatial bridge
  for the currently specified supported domain. Its
  `SemanticBindingState` remains `Unresolved`, and official runtime-oracle
  fidelity is not independently confirmed.

### Compatibility

- `AUTO` falls back only when every blocking deviation is admitted by the
  observed-vendor compatibility whitelist. Malformed, unknown, or
  non-whitelisted failures remain failures.
- Legacy compatibility spellings remain accepted only as intentional input
  aliases where documented; canonical output uses `OBSERVED_VENDOR_COMPAT`.
- Raw warp value 3 remains opaque and preserved, excluded from ordinary
  projection arithmetic, and unresolved in meaning.

### Known Limitations

- The bridge does not claim official vendor equivalence, bit-exact reference
  renderer equivalence, or a resolved JOC semantic binding.
- The supported domain is narrower than all JOC content. Some bridge rules and
  constants remain experimentally specified rather than independently
  vendor-validated, and no official runtime reference confirmation is
  established.
- Explicit renderer workflows use caller-supplied sources and do not turn
  unresolved reconstruction rows into authored-object audio.
- Platform validation and publication remain scoped to the local Apple-silicon
  macOS release-candidate workflow; no 0.3.0 tag or remote release is created
  by this source closure.

## [0.2.0] — 2026-08-13

Prepared as a local release freeze. Tagging and publication remain separate
human-controlled actions.

### Added

- Truthful decoded-component manifests that keep Base, Base LFE, indexed
  ReconstructionBasis coordinates, and RcLfe boundaries explicit.
- Bounded-memory streaming component export and versioned machine-readable
  output contracts.
- Deterministic `openjoc --version` / `-V` output and safe create-once output
  directory behavior.

### Changed

- ReconstructionBasis terminology and semantic boundaries now explicitly
  separate diagnostic rows from authored-object identity.
- CLI and release documentation describe the current candidate line rather
  than the historical 0.1.0 release.

### Fixed / hardened

- Checked offsets, sizes, malformed-input paths, transactional failure
  behavior, and sink-error propagation across raw and container streaming.

### Known limitations

- `SemanticBindingState` remains `Unresolved`; authored-object PCM, an
  audio-bound `ObjectScene`, and renderer fidelity are not admitted.
- The active-companion ReconstructionBasis operator remains a hard research
  blocker; no vendor warp-3 semantics or raw3 compatibility rule was added.
- Platform, signing, and notarization scope remain those documented in the
  candidate capability snapshot.

## [0.1.0] — historical

The original 0.1.0 release remains the historical baseline and tag. Its
artifacts and evidence are preserved; this candidate does not rewrite that
release history.
