# JOC spatial reconstruction bridge

## JOC Spatial Bridge

The stable functional API is `openjoc_scene::JocSpatialBridge`. Its current
implementation maturity is **experimental**; its codec-domain spatial
operator remains **unresolved**; and its official runtime validation oracle
is **not independently confirmed**. This unresolved state concerns the
time-varying renderer operator and authored-source semantics. It does not
contradict the separate scoped ADM export gate, which can bind decoded JOC
object audio to decoded OAMD movement metadata for one exact carrier profile.
The bridge is opt-in and is not selected by
`ETSI_STRICT`, `OBSERVED_VENDOR_COMPAT`, or `AUTO`: those remain validation and
profile-selection policies upstream of this spatial layer. A caller must
construct the bridge, provide a `SpatialTopologySnapshot` (or reuse the current
binding), provide a validated `SpatialLayout`, and call
`render_coordinates` or `render_codec_basis_frame` into caller-owned output
planes. It is therefore opt-in and cannot silently alter the existing decode
path.

The bridge's Base-plus-ReconstructionBasis accumulation is a codec-basis
diagnostic/rendering path, not an admitted proof that both domains are
independent final-delivery contributions. Base full-band is known to feed the
JOC reconstruction domain; its separate survival into the final scene remains
unresolved until the public scene-composition operator and double-counting gate
are established. Base C energy or an original authored Bed observation cannot
substitute for that proof.

The bridge implements the supported ordinary release domain:

- deterministic explicit-group/fixed-layout/dynamic-record flattening with
  persistent `(topology_epoch, ordinal)` binding state and selective
  inheritance;
- public active non-LFE layout channels, full normalized `(x, y, signed-z)` point
  coordinates, data-driven layer/row/anchor topology, row-local equal-power X
  interpolation, and plane-local equal-power Y interpolation. An admitted
  semantic Pair state is rendered as two symmetric horizontal point endpoints
  around the authored center; each endpoint uses the generic point projector,
  the two targets are added and guarded-L2 normalized, and the result enters
  the existing Q32 scheduler. Pair is not ordinary Extent or a continuous
  spread field. Pair with non-default Region, active ChannelLock, simultaneous
  nonzero Extent, malformed state, or more than two populated layers remains
  fail-closed. The caller-defined `SpatialPairedGeometry` vector API remains
  separate and is not reinterpreted as semantic Pair state. Spread and
  Fixed/Named routing remain separate contracts;
- ordinary dynamic Region/Zone states are resolved into a constrained
  layer/row/anchor topology before point projection. The default/no-region
  state retains the complete canonical topology; points outside selected
  support use the selected topology's normal endpoint clamp rather than being
  muted, and region target changes use the existing Q32 scheduler;
- ordinary metadata-driven Dynamic Extent is honored for the eleven admitted
  5.1/7.1/9.1-family layouts. XYZ size metadata reduces to one isotropic Q15
  scalar, uses the clean five-knot radius transfer and cached compact field,
  preserves point identity at zero, and submits changed targets through the
  existing Q32 scheduler;
- Dynamic point ChannelLock is evaluated after ordinary point projection and
  takes precedence over ordinary Extent target generation. Region selects the
  effective topology before point projection and ChannelLock candidate
  selection; the current maximum active non-LFE output is mapped to its
  topology anchor; a strict full-XYZ squared-distance test below `0.04`
  produces an exclusive one-hot target and a local effective-position snap.
  Extent semantic state is retained while its current target branch is
  bypassed, and ordinary, locked, and switched targets all use the existing
  Q32 scheduler. `effective_position` is a `LOCAL_ONLY` outcome of the
  ChannelLock evaluation; it is not propagated into Region, Extent, or Q32
  state;
- Fixed and Named use one mutually exclusive discrete route branch. Fixed
  accepts neutral validated family/member identities and exact route rows for
  the current layout. Named accepts neutral IDs `named/<0..15>` for the
  admitted eleven public layouts: supplied direct rows are copied unchanged,
  while the closed fallback families derive semantic target vectors from the
  current active layout. Both branches ignore authored coordinates, preserve
  supplied route magnitudes, exclude LFE, and use the existing Q32 scheduler.
  The eleven explicit LFE-target cells, malformed identities, missing direct
  rows, zero-survivor fallback families, friendly names, and Dynamic-control
  compositions fail closed; no nearest-speaker or Dynamic fallback is used;
- Q32 gain scheduling with persistent phase across blocks, reset only for
  layout/route-shape rebuilds, and linear `Y = Σ G X` accumulation. Source
  class and discrete identity changes remain ordinary target events;
- finite-value, dimension, duplicate, unsupported-class, and malformed-input
  rejection.

The descriptor's raw warp-3 field is preserved as opaque data and is never
used as a projection input. Its public semantic meaning remains unresolved.
Authored-object semantics and vendor-renderer fidelity require independent
validation.
The bridge tracks projection state separately from the carrier-local
decoded-object binding used by physical speaker panning and reconstructed
ADM export. The `render-joc` speaker session derives bridge control from
decoded JOC/OAMD metadata. A complete topology sidecar selects the diagnostic
renderer for an explicit override. Unsupported branches, preprocessing, and
malformed-input recovery remain outside the declared scope. The admitted Region/Zone subset is
limited to the six named horizontal states and ordinary Top-Bottom inclusion or
exclusion on validated one- or two-plane layouts. On those admitted topologies,
non-default Region and ordinary nonzero Extent compose through the selected
effective topology before the existing Extent crossover, normalization, and
Q32 scheduler when ChannelLock is inactive. With ChannelLock active, the
target reduces to the Region-first ChannelLock branch; retained Extent state
resumes through the existing Extent path when ChannelLock is released. Non-
point ChannelLock sources, special selector-6 behavior, arbitrary region
algebra, and unadmitted layer/fallback combinations remain fail-closed.

The admitted target-generation precedence is therefore:

```text
Region -> effective topology
  standalone Pair active -> two Point endpoints -> sum -> Pair L2 -> Q32
  ChannelLock active -> exclusive ChannelLock target; bypass Extent target path
  otherwise Extent active -> Extent target
  otherwise -> ordinary Point target
```

For semantic Pair, the Q15 half-span `q` maps to `q / 32768.0` and is capped
once against the nearest normalized X wall before endpoints are constructed.
The authored center remains the midpoint; no recentering, reflection, or
independent endpoint clamping is used. A zero or wall-collapsed span is an
ordinary Point identity.

Ordinary dynamic point projection is one generic full-XYZ operator. Layout
names select channel identities and topology data; they do not select separate
projection mathematics. The validated topology can store multiple layers,
rows, and unequal X anchor sets, while active layer semantics remain limited to
the admitted bed/top policy. The current public presets use this engine, and
internal clean fixtures cover only the explicitly supported topology family.
The data model does not imply arbitrary-layout product policy or 22.2
projection fidelity; LFE remains outside geometric point projection.

The machine-readable implementation input is not part of the public runtime
contract; the repository exposes only the resulting spatial API, tests, and
this boundary description.

OpenJOC's primary product path is E-AC-3 JOC input, not WAV scene input:

```text
E-AC-3 JOC
    ↓
decoder Base + ReconstructionBasis + OAMD
    ├── supported JOC row and OAMD position binding
    │       ├── physical speaker panning on the target geometry
    │       └── reconstructed ADM Objects (exact export profile)
    │
    └── JOC spatial reconstruction operator T(t)   ← resolved in scope
            ↓
        ExplicitSpatialScene / matrix-domain renderer composition
            ↓
        speaker or binaural PCM
```

Speaker panning and ADM export each check their supported bindings. The lower
branch resolves `T(t)` inside the legacy Flat7 presentation scope below.
These bindings describe audio reconstructed from the carrier.

## Resolved operator scope

`JocSpatialOperatorState` has one resolved variant, and it always carries the
scope it was admitted under:

```text
state: resolved
scope: flat7_legacy_carrier_point_presentation
```

The legacy Flat7 point presentation admits streams by metadata form and speaker
layout. It uses one point update per lane and takes the base delay from the
frame's filterbank timing. The verified
scope below covers a legacy AC-3 / E-AC-3 Flat7 carrier pair whose OAMD carries
one point update per lane sharing a single ramp, with zero divergence, zero
object size, no channel lock, and 0 dB trim. Inside it the reconstruction and
the following point presentation reproduce the conformance fixture set exactly:

| Claim | Evidence |
| --- | --- |
| Reconstruction rows | 11,796,480 samples over 512 access units, matches fixtures |
| 8-channel bed render | 786,432 frames × 8 channels, matches fixtures |
| Rendered RF64 file | stable across the captured conformance fixtures |
| 7.1.2 / 7.1.4 / 7.1.6 | bed matches fixtures, upper layer exactly silent, 10 / 12 / 14 channels |
| 9.1 / 9.1.4 | bed matches fixtures, wide and upper layers exactly silent, 10 / 14 channels |
| 5.1.4 | reduced bed with the rear row folded into the side pair, matches fixtures, 10 channels |

### Object panning for physical speakers

The default physical speaker renderer uses object panning when the decoder
binds reconstructed JOC rows to dynamic OAMD positions. The binding comes
from either the supported decoded JOC/OAMD object profile or the supported
Flat7 form with a leading LFE and fifteen point lanes. The renderer aligns
the rows with their OAMD events and sums each full-band row once. On
2.0 the center between FL and FR is a phantom center with equal-power gains.
On layouts with height speakers the object's elevation participates in
projection. The separate RcLfe plane goes to the LFE output or, in stereo,
to both channels with the stream's selected LFE downmix coefficient.

On a fresh physical speaker or stereo timeline, a programme with a leading
RcLfe followed only by dynamic slots can have LFE in the assembled JOC input
but not in the independent I0 mix. If neither binding is available, the
automatic renderer then uses the decoded channels without summing the
unbound reconstruction rows or applying their object updates. This preserves
actual front-height channels; a floor-only input does not acquire heights
from the unbound positions.
This path uses the aligned timeline and drains the same 32-frame linked
limiter tail. It does not change an already-running causal presentation
before a splice, or redefine the no-LFE-anchor compatibility profile.

Other supported material uses the compatibility renderer. Set
`OPENJOC_POINT_PANNING=objects` to require object panning and report the
frame index if a binding is unavailable. Set `OPENJOC_POINT_PANNING=legacy`
to select the previous speaker renderer, including its causal Flat7 point
presentation where applicable. Binaural output uses the virtual-speaker
and HRTF path.

An object-panned render uses the reconstruction timeline and adds 32 PCM
frames at end of stream to drain the linked limiter's lookahead. The native
CLI uses the same speaker session for ordinary renders, peak normalization,
and performance reports. Its summary labels the panning of the last
rendered frame. The fixture comparisons above apply to the legacy Flat7
presentation.

Four channel-routing probes covered 7.1.4 and 9.1.6 with JOC downmix indices
3 and 4. In all 56 channel checks, the intended speaker received at least
99.71% of the output energy. All four default renders matched the previous
explicit `objects` renders sample for sample.

### Phase-matrix experiment

`OPENJOC_POINT_PANNING=phase` selects the fitted matrix for index 3 streams.
It applies fixed speaker weights to each numbered reconstruction row and its
quadrature plane. The quadrature filter carries its synthesis history between
access units. `OPENJOC_POINT_SCALE_FRONT` and `OPENJOC_POINT_SCALE_SURROUND`
scale the matrix, with defaults of 2.0 and 2.25.

The fitted coefficients describe one stream's assignment of signals to rows.
In a six-second excerpt of another track, the original fitted renderer put the
left channel 8.75 dB above the right, compared with 0.30 dB for a stereo render
of the source ADM. Position-based object panning measured 0.36 dB on the same
excerpt. Select `legacy` to reproduce bed-plane placement for this presentation.

### Legacy point presentation on reduced beds

The legacy point renderer folds the rear row into the side pair at unity
gain when the layout has no rear speakers.

- `5.1.4` matches the conformance fixture set exactly, because the reference
  also renders objects for that bed.
- `5.1` and `5.1.2` do **not** match. For `5.1` the fixture set emits the
  encoded 5.1 core instead of rendering objects; OpenJOC deliberately keeps
  object rendering, because a decoder that only re-emits the core adds nothing.
  For `5.1.2` the reference applies a layout-specific fold gain; OpenJOC keeps
  the single unity fold so the rule is identical across reduced beds.

`2.0` renders through the same engine: every position folds into the front
pair, and the base stereo downmix is summed with the objects, so a 2.0 render
keeps object imaging instead of collapsing to a downmix. That also sets its
level convention, which is deliberately not a core-downmix level: the objects
carry their own energy, the base sits on top, and the metadata-selected LFE
coefficient folds in when the stream enables it. On the music fixture the
result measures about 1.8 dB above the fixtures' own 2.0 downmix, and that gap
is the object and bed content the downmix drops rather than a gain error.

Everything outside the declared scope stays
`Unresolved`: other object counts, ramp durations, object size or divergence,
channel lock, trim, non-legacy JOC streams, and binaural virtualization.
`current()` still returns `Unresolved`, so a decoded stream never claims the
operator on its own; only a renderer that actually took the point presentation
reports the scope.

The `render-scene` command and the `openjoc-render` crate remain useful
caller-bound WAV/reference workflows. They are independent renderer oracles;
the `render-joc` composition also does not convert decoded JOC rows into
authored objects.

## Codec-domain bridge

`openjoc-scene` now exposes the borrowed
`openjoc.joc-spatial-reconstruction.v1` boundary:

- `CodecBasisBlock` carries explicitly labelled Base full-band PCM, indexed
  `ReconstructionBasis` rows, and separate `RcLfe` PCM.
- `JocSpatialMetadataFrame` carries the current OAMD payload and structural
  `ProgrammeLayout` without treating its entries as audio bindings.
- `SampleRange` gives every committed payload frame an absolute half-open
  sample interval. It is not reconstructed later from vector lengths.
- `JocSpatialOperatorState::Unresolved` remains the only production state for
  this bridge. `JocSpatialFrameBridge::frame` borrows the current frame and
  allocates no duration-sized copy. This does not revoke the separate
  carrier-local decoded-object binding used by reconstructed ADM.

The bridge validates finite values, coordinate cardinality, row/channel
lengths, `RcLfe` separation, and absolute timing before a consumer can inspect
the frame. `require_resolved_operator()` is an explicit hard gate and fails
while the operator is unresolved. There is no automatic conversion to
`ExplicitSpatialScene`, no `ReconstructionBasis row == authored object`
assumption, and no default matrix or permutation.

## Readiness census

The machine-readable census is
[`joc_reconstruction_readiness.json`](joc_reconstruction_readiness.json).
It records the implemented decoder inputs, the typed unresolved reasons, the
existing-fixture observations, and the one remaining operator fact. The
current classification is
`J5R10_JOC_MATRIX_BRIDGE_FOUNDATION_ADMITTED_OPERATOR_UNRESOLVED`.

That J5R10 record is history, not the current state: the readiness file now
reports `resolved` inside `flat7_legacy_carrier_point_presentation` and keeps
`unresolved` for everything outside it (see “Resolved operator scope” above).

The remaining fact is not “which row is object 1.” It is the part of the
time-varying operator `T(t)` that the declared scope does not cover — other
object counts, ramps, size, divergence, and wide or binaural layouts. J4R8
and J4R9 already rule out a common fixed row/object transfer model. Widening
the scope still requires authorized clean-room evidence; this stage adds no
vendor warp rule and no new producer media.

## J5R11 local-column discriminator

The first source-locked test on the frozen J4R8 B/C corpus is deliberately
negative and bounded. With the exact authored 2003 Hz companion PCM and the
fixed 1536-sample source/decoder alignment, the B/C `ReconstructionBasis`
delta remains strongly low-rank in each of W1/W2/W3, while the Base 997 Hz
null remains within its inherited envelope. The source-locked instantaneous
model `ΔRB_w[n] = a_w s_companion[n]` does not meet its predeclared fit and
holdout gates. The only authorized two-tap fallback also fails those gates.

The resulting classification is
`J5R11_EXISTING_CORPUS_INSUFFICIENT_TO_IDENTIFY_OPERATOR_TEMPORAL_CLASS`.
This does not mean that the companion has no codec-basis effect; it means the
existing corpus does not identify whether that effect is an instantaneous
source-locked column or the permitted two-tap temporal class. No coefficient
is an object identifier, no RB row is an authored object, and no inverse
`T(t)` or renderer scene is admitted.

## J5R12 codec-grid temporal discriminator

J5R12 kept the same frozen B0/B1/C0/C1 carriers, exact companion PCM, 1536
sample alignment, and W1/W2/W3 windows. It tested only the two predeclared
codec grids: complete 1536-sample access units, followed (because the AU
model failed) by complete 256-sample codec audio blocks. Each segment used
the bounded source-locked pair `s[n]` and `s[n-1]`, with even absolute
samples for fitting and odd samples held out.

The AU model failed in all three windows. The block model also failed: its
normalized full/holdout RB residuals were approximately 0.000455/0.000454 in
W1, 0.003965/0.003965 in W2, and 0.000512/0.000511 in W3, while the frozen
absolute holdout guard is `1e-3`. The B/C repeats were stable and the
Base 997 Hz null remained inside its inherited envelope, so this is not an
alignment or corpus-integrity failure.

The resulting classification is
`J5R12_CODEC_BLOCK_MODEL_INSUFFICIENT_TEMPORAL_STATE_UNRESOLVED`.
The existing corpus therefore does not identify an AU- or 256-sample
block-synchronous source-locked transfer. No finer segmentation, longer FIR,
production empirical coefficient table, RB-row/object binding, or warp-3
interpretation was attempted.

## J5R13 fixed codec-phase template discriminator

J5R13 tested the remaining two globally anchored periodic hypotheses on the
same B0/B1/C0/C1 corpus: a single 256-phase `alpha/beta` template, followed
only after that failure by a single 1536-phase (six-block AU) template. Phase
origin was the absolute decoder sample timeline; no window reset, phase shift,
period search, or smaller-period fallback was used.

The 256-phase template failed its global and per-window holdout gates (global
holdout approximately 0.00321; W1 0.000106, W2 0.005589, W3 0.000281), and
did not meet the four-times improvement or full-coordinate checks against the
J5R12 block baseline. The conditional 1536-phase template also failed (global
holdout approximately 0.001096; W1 0.000999, W2 0.001200, W3 0.001064), with
the full RB coordinate checks failing as well. Repeated templates were
numerically identical, while Base null and corpus integrity remained valid.

The resulting classification is
`J5R13_FIXED_CODEC_PHASE_TEMPLATE_INSUFFICIENT_EXISTING_CORPUS_EXHAUSTED`.
Within this single-tone controlled corpus, fixed 256- or 1536-sample
cyclostationarity is insufficient to explain the remaining source-to-codec
basis temporal behavior. The stop-loss is intentional: no P128/P64/P32/P16,
per-sample template, longer FIR, or empirical production correction was added.
The next choice is a separately authorized new discriminator, a specific
normative investigation, or freezing this blocker; it is not an implicit
RB-row/object or renderer semantic result.

## Boundaries retained

- The bridge's `JocSpatialOperatorState` remains `Unresolved`; the separate
  ADM decoded-object gate does not resolve the bridge's renderer operator.
- `RcLfe` remains separate from dynamic RB rows.
- Dynamic-object count matching RB row count is dimensional compatibility only.
- `ETSI_STRICT` still treats observed OAMD `warp=3` as
  `ReservedWarpMode { raw: 3 }`.
- No proprietary decoder, renderer, or vendor semantic source is used.
- No automatic authored-object mapping or direct-object binaural rendering is
  admitted by this bridge. The explicit `render-joc` composition is
  experimental and covers the documented eleven speaker presets; binaural
  virtual layouts are dataset-dependent and require exact or safely
  interpolatable SOFA coverage.
