# JOC speaker and binaural rendering

This document owns the current `render-joc` renderer, output-container,
timeline, and output-level contract. Current support status belongs to
[capability matrix](../project/capabilities.md); custom JSON/API geometry belongs to
[custom speaker layouts](custom-speaker-layouts.md).

`render-joc` decodes E-AC-3 JOC audio and in-band object audio metadata
(OAMD) into physical speaker or binaural PCM. For physical speakers it
projects reconstructed audio rows onto the chosen layout when the decoder
can bind those rows to dynamic OAMD positions. Other supported material uses
the compatibility renderer. Binaural output virtualizes a speaker field
through an HRTF.

## Input memory and preflight

The CLI scans raw EC-3 or seekable ordinary ISO BMFF input in bounded access
units, then reopens the input for rendering. The complete preflight preserves
profile selection and progress totals; output starts after that scan. This
applies to ordinary rendering, profiling, partitioned binaural output, and
peak normalization. Compressed programmes no longer have a 512 MiB total-size
cap. ISO BMFF retains its 512 MiB limit per container sample.
Output container limits still apply: ordinary WAV uses 32-bit RIFF sizes;
use CAF for output that would exceed that limit.

Incremental input preserves decoder state, DSP precision, operation order, and
complete output tails. Peak normalization retains its existing renderer-native
intermediate. Profiling still retains per-AU timing records, and FFprobe owns
its container tables separately; the input bound is not a constant-memory
claim for every process or optional report.

## Ordinary speaker workflow

Choose a speaker layout and an output filename. The extension selects WAV or
CAF. For example, these commands write 12-channel and 16-channel CAF files.

```text
openjoc render-joc input.m4a --layout 7.1.4 -o speakers-714.caf
openjoc render-joc input.m4a --layout 9.1.6 -o speakers-916.caf
```

With `OPENJOC_POINT_PANNING` unset, supported object positions drive the
floor, wide, and height speakers available in the target layout. Each bound
full-band row is mixed once. LFE follows its own route. The render summary
identifies the panning used for the last rendered frame. Peak normalization
and performance reporting use the same native speaker session.

On standard 5.1.x, 7.1.x and 9.1.x height presets, automatic panning also
recognizes a narrow 48 kHz, 5.X + Phase (index 3) point presentation: an
independent LFE and fifteen active full-band room points updated together
at the AU boundary with the supported 1,536-sample ramp. The projected rows
carry the full-band sound; the decoder does not add the same downmix again.
A matching AU without new object updates retains that presentation. This
does not change forced modes, custom layouts, 22.2 or semantic object IDs.

Set `OPENJOC_POINT_PANNING` before starting the render to override the default.

| Value | Physical speaker behavior |
| --- | --- |
| `objects` | Require a supported binding to OAMD positions. The render reports the frame index if the binding is unavailable. |
| `legacy` | Use the previous speaker renderer, including the Flat7 bed-plane presentation where supported. Standard 5.1.x, 7.1.x, and 9.1.x height layouts use the spatial projector, not the bed-only Flat7 plan. |
| `phase` | Select the fitted Flat7 phase matrix for supported phase-signaled streams. |

The current presets are:

- `2.0`
- `5.1`, `5.1.2`, `5.1.4`
- `7.1`, `7.1.2`, `7.1.4`, `7.1.6`
- `9.1`, `9.1.2`, `9.1.4`, `9.1.6`
- `22.2`

A preset defines speaker identities, geometry, LFE destinations, and PCM
channel order. Object panning uses the same XYZ projector across presets.

`2.0` means physical `FL, FR` speakers. With object panning, a centered point
feeds both speakers equally and LFE follows the stream's downmix coefficient.
The compatibility stereo path uses the selected E-AC-3 downmix policy.

```text
openjoc render-joc input.m4a --layout 2.0 --downmix auto -o stereo.wav
openjoc render-joc input.m4a --layout 2.0 --downmix loro -o stereo-loro.wav
openjoc render-joc input.m4a --layout 2.0 --downmix ltrt -o stereo-ltrt.wav
```

For diagnostics, `--topology bridge-control.json` supplies complete bridge
control. This option and isolated contribution modes (`base-only` or
`reconstruction-only`) select the diagnostic renderer and require the
`objects` override to be unset.

There is one height-bearing exception to the legacy point-layout rule:
when an access unit qualifies for the causal point renderer, the session's
built-in `22.2` map copies seven floor channels and LFE1; the other 16 outputs
are zero on that path. This does not mean the source has no height content.
Ordinary height presets such as `7.1.4` do not use this map. The diagnostic
renderer does not select the causal point path for stereo or `22.2`, and
explicit topology always uses the supplied bridge control.

An initial or rebuilt automatic topology installs the pre-event state. Timed
metadata takes effect at its quantized event boundary; the frame-end metadata
state is retained for the next frame. Resetting the renderer does not apply a
future event early.

## Custom speaker geometry

Advanced users may replace the preset with versioned JSON:

```sh
openjoc render-joc input.m4a \
  --layout-file studio-layout.json \
  -o studio.caf
```

`--layout` and `--layout-file` are mutually exclusive. Custom layouts use the
same renderer and support up to 64 ordered output channels. The JSON
`speakers` array is the semantic label order and interleaved PCM order. LFE
entries remain logical outputs outside the spatial projector.

Custom geometry and channel order also apply with `--topology`,
`--performance-report`, contribution diagnostics, and peak normalization.
These options use the custom layout definition rather than resolving its
display name as a preset.

Coordinate ranges, validation, projection coverage, Rust construction, C ABI
1.4 descriptors, and examples are canonical in
[custom speaker layouts](custom-speaker-layouts.md). Renderer support does
not imply that a player, framework, audio device, or container accepts the
same arbitrary geometry.

## WAV and CAF truthfulness

The destination extension selects the container. Both `.wav` and `.caf`
support `22.2`; the table shows how each container records that layout:

| Layout | WAV (`.wav`) | CAF (`.caf`) |
|---|---|---|
| Standard presets representable by a WAVEFORMATEXTENSIBLE mask | WAVEFORMATEXTENSIBLE with truthful identities and mask | Semantic channel labels |
| `7.1.6` or `9.1.x` | Unsupported; WAV fails closed | Semantic channel labels |
| `22.2` | 24-channel PCM in canonical order, with no channel mask | Semantic output: standard CAF channel labels where available and coordinate descriptions for remaining positions preserve the complete 22.2 channel identity |
| Custom layout | Unmasked PCM in declared order | Semantic channel labels; custom geometry uses coordinate descriptions |

No channel identity is substituted and no fabricated WAV mask is written.
Container order never changes the renderer's canonical semantic order.

The 22.2 preset is ITU-R BS.2051 Sound System H with 22 spatial speakers and
two semantic LFE destinations. LFE channels are never projection vertices.

## Binaural and SOFA

`--binaural` renders a virtual speaker field to two output channels. With no
SOFA path, OpenJOC uses the bundled offline SADIE II D1 generic HRTF. The
default virtual layout is 7.1.4:

```text
openjoc render-joc input.m4a --binaural -o headphones.wav
openjoc render-joc input.m4a \
  --binaural --virtual-layout 9.1.6 \
  -o headphones-916.wav
```

Use `--sofa` for a user-provided dataset:

```text
openjoc render-joc input.m4a \
  --binaural --sofa listener.sofa --virtual-layout 7.1.4 \
  --lfe-policy exclude -o custom-headphones.wav
```

The loader accepts local `SimpleFreeFieldHRIR` in CDF-1 or NetCDF-4/HDF5
files. Every non-LFE virtual direction must be exact or safely interpolatable.
`sofa inspect` reports the source sample rate; HRIRs are converted to 48 kHz
before rendering. Unsupported direction coverage fails closed.

The LFE policy is explicit: `exclude` or `equal-power-dual-mono`. The CLI
defaults to `exclude`. Binaural output is always two-channel speaker
virtualization; it is not a direct-object or proprietary renderer-fidelity
claim.

`--backend direct|partitioned` selects the admitted convolution backend.
Direct FIR is the numerical reference. Partitioned convolution uses the
requested fixed power-of-two partition and preserves complete final partial
input and FIR-tail behavior.

The Rust API and C ABI also offer an explicit experimental, device-independent
3DoF listener-orientation mode. It rotates the lookup directions of the fixed
virtual speakers and updates their HRIRs; it does not track or move the
speakers, change the projection/gain stage, read a sensor, or connect an audio
device. The CLI, WASM and DirectShow/LAV paths remain static. Identity-pose
regressions preserve the static HRIR set and PCM exactly. For enablement,
sequencing, bounded pull behavior and measured limits, see the [Rust API](../reference/rust-api.md)
and [C ABI](../reference/c-abi.md) references.

## DRC, dialnorm, and file level

The recommended signal order is:

```text
encoded DRC policy -> programme dialnorm -> JOC rendering
  -> speaker FinalLinkedGain (speaker only)
  -> optional static sample-peak normalization -> file
```

`--drc disabled|line|rf|custom` controls encoded E-AC-3 dynamic-range
metadata. Custom mode accepts `--drc-boost` and `--drc-cut` percentages from
0 through 100. DRC is not a generic compressor or output normalizer.

`--dialnorm default` is the recommended calibrated behavior. `digital`
explicitly selects encoded digital programme calibration. `analog` applies
unity dialnorm for advanced compatibility/diagnostics; it is not a
higher-quality, raw, lossless, or mastering mode and may drive
FinalLinkedGain more heavily on hot material.

`--normalize-peak TARGET_DBFS` is optional and disabled by default. The CLI
performs one canonical render while spooling bounded renderer-native PCM,
measures the sample peak, then applies one common static scalar after renderer
processing. Native direct binaural output uses the same session with or
without a performance report or normalization. It supports boost or attenuation. It is not DRC, dialnorm, a
limiter, compressor, LUFS normalization, or true-peak normalization; an
inter-sample peak may exceed the target.

`--diagnostic-contribution base-only|reconstruction-only` isolates one
contribution for engineering evidence. It is diagnostic-only and must not be
described as an authored bed or object stem.

## Timeline, latency, drain, and reset

Logical PTS remains in the decoded 48 kHz sample domain and is not shifted to
hide renderer availability delay:

- physical speaker latency includes the active reconstruction filterbank
  delay plus 32 samples of linked gain lookahead (609 samples for a
  577-sample filterbank delay);
- binaural output reports 577 samples plus the common HRIR conversion delay
  when sample rates differ; the finite SOFA FIR tail is drained separately;
- dialnorm and static file normalization add zero audio-sample latency.

At end of input, the object-panned speaker session drains the linked
limiter's final 32 PCM frames (about 0.67 ms at 48 kHz). A file rendered
through this path therefore contains 32 more frames than the reconstructed
programme. The causal legacy Flat7 presentation emits one output frame per
input frame. Binaural rendering drains its convolution tail.
Flush/reset/discontinuity clears access-unit, decoder, timeline, gain, and
HRTF state before the next segment. Integrations remain responsible for
container seek, preroll choice, and discard-output policy.

A decoder-signaled JOC reset also clears the CLI spatial bridge's gain history
before reapplying an explicit `--topology` sidecar, even if the topology is
unchanged. Ordinary sequence increments, including the normal `1023` to `1`
wrap, do not signal a reset and preserve this history.

## Progress, reports, and output safety

Interactive progress is written to stderr and is disabled automatically for
non-TTY output. Use `--no-progress` to disable it or
`--performance-report report.json` to record versioned stage timing and
realtime diagnostics.

Output is transactional. Existing destinations require interactive
confirmation or `--overwrite`; input/output aliasing is rejected. A failed
decode, render, validation, range check, or write does not publish a
successful-looking canonical output.

## Integration boundary

The Rust API and supported framework adapters share the same session renderer,
but each host owns its transport and layout negotiation. The validated Windows
DirectShow/LAV/PotPlayer integration exposes eight fixed 48 kHz IEEE-float PCM
policies: Stereo, Binaural, 5.1, 7.1, 5.1.2, 5.1.4, 7.1.2, and 7.1.4. Stereo
and Binaural both use two-channel PCM, but only Binaural applies HRTF
virtualization. The 64-channel renderer limit and standalone preset matrix are
not DirectShow/LAV output claims.

See [known limitations](../compatibility/known-limitations.md) for current non-claims and
[architecture](../concepts/architecture.md) for component ownership.
