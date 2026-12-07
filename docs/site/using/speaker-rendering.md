# JOC speaker and binaural rendering

This document owns the current `render-joc` renderer, output-container,
timeline, and output-level contract. Current support status belongs to
[capability matrix](../project/capabilities.md); custom JSON/API geometry belongs to
[custom speaker layouts](custom-speaker-layouts.md).

`render-joc` decodes admitted E-AC-3 JOC input from the carrier: it extracts in-band EMDF, decodes the supported OAMD prefix/timeline and JOC reconstruction payload, and reconstructs carrier-local `ReconstructionBasis` PCM. It aligns Base and reconstruction PCM, assembles bridge control from decoded JOC/OAMD state, and renders one semantic speaker layout or a binaural virtualization:

```text
raw EC-3 / seekable ordinary ISO BMFF
  -> bounded E-AC-3 access units
  -> Base + RcLfe + JOC/OAMD decode
  -> Base/RB timeline alignment
  -> automatic bridge-control assembly
  -> persistent JocSpatialBridge
  -> speaker FinalLinkedGain or SOFA binaural convolution
  -> transactional WAV/CAF output
```

The bridge is an admitted ordinary-domain projection with experimental
maturity. It does not resolve authored-object identity; the codec-domain
operator `T(t)` is resolved only inside the declared legacy Flat7 point
presentation scope, and stays unresolved everywhere else.
`ReconstructionBasis` rows remain decoder coordinates, not verified object
stems.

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

Use a preset for normal rendering:

```text
openjoc render-joc input.m4a --layout 7.1.4 -o output.wav
```

The current presets are:

- `2.0`
- `5.1`, `5.1.2`, `5.1.4`
- `7.1`, `7.1.2`, `7.1.4`, `7.1.6`
- `9.1`, `9.1.2`, `9.1.4`, `9.1.6`
- `22.2`

All presets use the same generic full-XYZ, multi-layer projector. A preset
defines semantic speaker identities, geometry, LFE ownership, and ordered PCM
channels; it does not select a separate renderer implementation.

`2.0` means physical `FL, FR` speakers and is not binaural. Base channels use
the selected E-AC-3 stereo downmix policy while reconstructed contributions
project to the physical stereo layout:

```text
openjoc render-joc input.m4a --layout 2.0 --downmix auto -o stereo.wav
openjoc render-joc input.m4a --layout 2.0 --downmix loro -o stereo-loro.wav
openjoc render-joc input.m4a --layout 2.0 --downmix ltrt -o stereo-ltrt.wav
```

The ordinary path derives complete bridge control from decoded metadata and
component state. `--topology bridge-control.json` is an advanced complete
override/test input. Automatic and explicit control are never implicitly
merged.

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
processing. It supports boost or attenuation. It is not DRC, dialnorm, a
limiter, compressor, LUFS normalization, or true-peak normalization; an
inter-sample peak may exceed the target.

`--diagnostic-contribution base-only|reconstruction-only` isolates one
contribution for engineering evidence. It is diagnostic-only and must not be
described as an authored bed or object stem.

## Timeline, latency, drain, and reset

Logical PTS remains in the decoded 48 kHz sample domain and is not shifted to
hide renderer availability delay:

- speaker output reports 609 samples: 577 samples of QMF/Base-RB alignment
  plus the admitted 32-sample causal FinalLinkedGain block;
- binaural output reports 577 samples plus the common HRIR conversion delay
  when sample rates differ; the finite SOFA FIR tail is drained separately;
- dialnorm and static file normalization add zero audio-sample latency.

Drain emits all QMF/reconstruction, FinalLinkedGain, and binaural FIR tails.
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
