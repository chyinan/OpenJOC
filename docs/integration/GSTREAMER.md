# GStreamer integration

OpenJOC provides an experimental native Rust GStreamer plugin named
`gst-plugin-openjoc`. It registers `openjocclassify` as a `GstBaseParse`
classifier and `openjocdec` as a `GstAudioDecoder` subclass:

```text
container/demuxer -> openjocclassify -> decoder -> raw interleaved F32 PCM
```

`openjocclassify` is registered at rank 258, just above the installed
`ac3parse` rank of 257. It buffers only enough compressed data for one admitted
I0/[D0] access unit, reuses OpenJOC's public E-AC-3/JOC admission parser, and
emits an explicit classification before decoder autoplugging.

`openjocdec` is registered at `GST_RANK_PRIMARY`, but its sink caps are
JOC-only. Ordinary E-AC-3 remains on the normal GStreamer decoder path before
OpenJOC consumes any ordinary data. The exact design/source audit is recorded
in [the autoplug design note](../research/GSTREAMER_JOC_AUTOPLUG_DESIGN.md),
and the output-side framework audit is in
[the output-target negotiation note](../research/GSTREAMER_OUTPUT_TARGET_NEGOTIATION.md).

## Version and build matrix

The first adapter uses the stable GStreamer 1.x API baseline below:

| Item | Choice |
|---|---|
| Minimum GStreamer | 1.20 |
| Tested targets | 1.28.6 (Homebrew macOS SDK), 1.26.2 and 1.28.10 (Linux native regressions) |
| gstreamer-rs | 0.24.5 |
| Rust MSRV | OpenJOC workspace MSRV 1.89 |

The `v1_20` Rust feature is sufficient for this adapter. No 1.28-only
API is required. gstreamer-rs 0.24.5
was selected while OpenJOC supported Rust 1.85. Updating the binding line is a
separate plugin compatibility change and is not required by this adapter.

Install the matching GStreamer runtime and development packages for the host,
including GStreamer core, GStreamer Base, and GStreamer Audio. The plugin does
not modify a global GStreamer installation.

On macOS, CI tests the plugin before exporting the minimal FFmpeg SDK's
library path. Otherwise the host's `gst-libav` can load the SDK's stripped-down
libraries instead of its own. Run `sh scripts/verify-gstreamer-host.sh` from
the repository root in a clean host environment to check `avdec_eac3` and
autoplugging with synthetic JOC and ordinary E-AC-3. This check requires the
host FFmpeg CLI and gst-libav; it does not force a decoder preference.

Build the loadable artifact with:

```sh
gstreamer_target="${OPENJOC_GSTREAMER_TARGET_DIR:-$PWD/target-gstreamer}"
CARGO_TARGET_DIR="$gstreamer_target" cargo build -p gst-plugin-openjoc --release --features gstreamer
```

Without an explicit Cargo build target, the resulting library is
`$gstreamer_target/release/libgstopenjoc.dylib` on macOS,
`$gstreamer_target/release/libgstopenjoc.so` on Linux, and the corresponding
Windows DLL artifact. An explicit target, including the host triple, adds a
`<target-triple>` directory before `release`. Keep this feature-enabled artifact
isolated from the generic workspace `target/release` output. The local
`verify-gstreamer*.sh` scripts require Python 3 and select the unique existing
cdylib reported by their Cargo build, rather than assuming an output layout.
This does not make a cross-compiled plugin loadable by the host runtime.
For development or manual loading with the default target layout, point
GStreamer at the isolated artifact directory:

```sh
GST_PLUGIN_PATH="$gstreamer_target/release" gst-inspect-1.0 openjocclassify
GST_PLUGIN_PATH="$gstreamer_target/release" gst-inspect-1.0 openjocdec
```

## Input and access-unit contract

`openjocclassify` accepts generic E-AC-3 input:

```text
audio/x-eac3
```

After one complete access unit it emits one of these experimental classified
caps contracts:

```text
ordinary: audio/x-eac3, framed=true, alignment=frame, openjoc-joc=false
JOC:      audio/x-eac3(openjoc:joc), framed=true, alignment=frame, openjoc-joc=true
```

`openjoc:joc` is an OpenJOC-scoped caps feature, not an upstream GStreamer
standard. It is the safety discriminator: generic E-AC-3 caps and ordinary
classified caps cannot intersect the `openjocdec` sink template. The boolean
field makes the result visible in `gst-inspect-1.0`.

`openjocdec` accepts only the JOC-classified form above. This means the old
manual `ac3parse ! openjocdec` form is intentionally replaced by
`ac3parse ! openjocclassify ! openjocdec`.

The decoder's bounded `parse` callback verifies complete syncframes and emits
one OpenJOC access unit at a time. For short syncframes it accumulates ordered
programme sets until six cumulative audio blocks (1,536 samples), using the
same core boundary as the decoder. The General profile admits:

```text
I0 independent substream zero
D0 through D7 dependent substreams, when present and sequential
```

CMAF and the existing original-syntax AC-3 Annex-J combination remain limited
to optional D0.

It never assumes that an incoming `GstBuffer` is already an OpenJOC access
unit. A split syncframe is held until complete; a second independent substream
zero starts the next short temporal set or, after six accumulated blocks, the
next unit. Unsupported substream order, a truncated frame, an incomplete
short-block group, or more than the admitted dependent topology fails closed.
The current native
renderer path is 48 kHz only, matching the existing OpenJOC FinalLinkedGain
contract.

JOC admission is performed by the existing public E-AC-3/JOC parser and
validation path. There is no generic E-AC-3 fallback and no second JOC
detector in the plugin. For a stream that has not yet supplied enough bytes,
the classifier remains `UNKNOWN`; it never emits a premature JOC or non-JOC
decision.

### Need-data and EOS semantics

`GstAudioDecoder` has no separate `NEED_DATA` return value. While the bounded
adapter contains an incomplete syncframe or a complete I0 whose possible D0..Dn
has not arrived, `openjocdec` returns Rust `FlowError::Eos`. The GStreamer base
class maps that to `GST_FLOW_EOS` internally, interprets it as “no frame yet,”
keeps the adapter contents, and returns to the upstream chain without emitting
an EOS event or transitioning the pipeline to EOS. This is the documented
`GstAudioDecoder` parser contract, not end-of-stream signalling; see the
[official decoder source](https://gitlab.freedesktop.org/gstreamer/gstreamer/-/blob/1.28/subprojects/gst-plugins-base/gst-libs/gst/audio/gstaudiodecoder.c)
and [decoder API documentation](https://gstreamer.freedesktop.org/documentation/audio/gstaudiodecoder.html).

Genuine upstream EOS sets the decoder parse-state EOS flag. A complete
independent-only unit is then finalized and drained. A partial syncframe or
partial dependent frame fails closed with a decoder error; it is not silently
converted into an independent-only unit. The GStreamer base class clears its
adapter during flush/reset, while the plugin flushes the OpenJOC session, so a
flush, seek, or discontinuity cannot retain compressed AU bytes or renderer
history. The focused framing tests cover independent-only input, I0/D0 across
buffers, consecutive AUs, partial EOS, flush, and discontinuity reset.

## Decoder lifecycle

The element maps the GStreamer lifecycle as follows:

| GStreamer callback | OpenJOC operation |
|---|---|
| `start` | Create an instance-owned `OpenJocSession`, enable drainability |
| `set_format` | Require framed E-AC-3 and flush the session for the new format |
| `parse` | Assemble one complete General I0+D0..Dn access unit |
| `handle_frame(Some)` | Convert the input PTS, push one AU, copy owned PCM to GStreamer buffers |
| `handle_frame(None)` | Call `OpenJocSession::drain` and emit every tail buffer with the GStreamer forced-drain frame completion semantics |
| `flush` | Flush/reset QMF, reconstruction, dialnorm, speaker, and SOFA/FIR state |
| `stop` | Release the session and output state |

The plugin uses one session per element instance and no adapter-global lock.
GStreamer callback access is serialized by the element state mutex.

## Output modes and channel positions

The focused property surface is:

```text
render-mode=speaker|stereo|binaural|auto   (default speaker)
speaker-layout=2.0|5.1|...|22.2           (default 5.1)
virtual-layout=5.1|7.1.4|...|22.2        (default 7.1.4; binaural only)
drc=disabled|line|rf|custom                (default line)
drc-boost=0..100, drc-cut=0..100           (custom only; default 100/100)
dialnorm=default|digital|analog           (default default)
validation-profile=auto|etsi-strict|observed-vendor-compat
downmix=auto|loro|ltrt                    (stereo only)
lfe-policy=exclude|equal-power-dual-mono (binaural only)
```

In binaural mode, `virtual-layout` is the effective speaker field sent to the
session; `speaker-layout` remains the ordinary speaker/stereo property. The
default `7.1.4` matches `openjoc render-joc --binaural`.

An automatically created `openjocdec` uses its existing decoder defaults:
`render-mode=speaker` and `speaker-layout=5.1`. Autoplug selection does not
change output-layout policy. Applications that require deterministic two
channel binaural output should set `render-mode=binaural` and, when needed,
`virtual-layout=7.1.4` on the created decoder, or use the explicit classified
engineering pipeline shown below.

The output target policy is intentionally separate from JOC autoplugging:

| Product intent | OpenJOC configuration | PCM result |
|---|---|---|
| Headphones / Binaural | `render-mode=binaural`, `virtual-layout=7.1.4` | OpenJOC SADIE II HRTF, 2 channels: Left Ear / Right Ear |
| Stereo Speakers (2.0) | `render-mode=speaker`, `speaker-layout=2.0` | OpenJOC native FL / FR speaker rendering, 2 channels |
| Physical Speakers | `render-mode=speaker`, `speaker-layout=5.1`, `7.1.4`, `9.1.6`, `22.2`, or another admitted preset | OpenJOC native N-channel speaker rendering |

`virtual-layout` is a binaural-only virtual speaker topology. `speaker-layout`
is a physical multichannel PCM topology. Two-channel transport caps do not
identify headphones; the player must supply headphone/binaural intent. No
device-name heuristic, operating-system spatial renderer, or platform device
enumeration is used by OpenJOC.

The opt-in `render-mode=auto` is deliberately narrower than device discovery.
On the first admitted JOC access unit it queries the downstream source-pad peer
once. If the peer exposes one `audio/x-raw` structure with a fixed channel
count and a fixed semantic `channel-mask`, it recognizes the current native
OpenJOC presets and selects the matching `speaker` configuration. The special
two-channel caps convention is treated as physical `2.0`, never as headphones.
Broad ranges, multiple structures, missing multichannel masks, and unrecognized
positions remain ambiguous and fail with `GST_FLOW_NOT_NEGOTIATED`; they do not
silently select binaural or a fallback layout. `auto` therefore does not claim
to detect the final hardware device through `audioconvert` or an audio sink.

The current native preset set is `2.0`, `5.1`, `5.1.2`, `5.1.4`, `7.1`,
`7.1.2`, `7.1.4`, `7.1.6`, `9.1`, `9.1.2`, `9.1.4`, `9.1.6`, and `22.2`.
OpenJOC emits its semantic order. The adapter supplies the corresponding
GStreamer channel positions and performs only the canonical transport reorder
needed by `GstAudioInfo`; it does not mix or spatially downmix channels.

No offline peak/LUFS/true-peak normalization is exposed. Custom SOFA loading
is deferred; `render-mode=binaural` uses the existing built-in SADIE II generic
HRTF without a filesystem or network dependency.

Output is `audio/x-raw`, `format=F32LE`, `layout=interleaved`, 48 kHz, with
truthful channel positions. OpenJOC's semantic channel order is retained and
mapped once at the adapter boundary; only the transport order is canonicalized
where GStreamer requires a different positional order:

- `2.0` and binaural use Front Left / Front Right transport positions;
- `5.1` uses Front Left, Front Right, Front Center, LFE1, Side Left, Side Right;
- `7.1.4` uses Rear Left/Right for `Lb`/`Rb`, Side Left/Right for `Ls`/`Rs`,
  and the standard top-front/top-rear positions;
- `9.1.6` maps the wide channels to Wide Left/Right and the middle-height
  channels to Top Side Left/Right;
- `22.2` maps the OpenJOC BS.2051-3 H identities independently to GStreamer
  positions, including both LFE positions, top-side positions, and bottom
  positions.

For binaural, Front Left/Right are ordinary two-channel transport positions;
they are not a claim that the decoded signal is physical FL/FR loudspeaker
rendering. The semantic identities remain Left Ear and Right Ear inside
OpenJOC.

## Timing, latency, flush, and EOS

GStreamer nanosecond timestamps are converted to sample positions with checked
integer arithmetic at the admitted sample rate. `GstAudioDecoder` then owns the
output timestamp timeline and derives each output PTS from the input segment
origin plus samples already pushed. Buffer durations and latency are converted
with rational rounding; timestamps are never shifted by decoder latency. The
decoder reports latency separately through `GstAudioDecoder::set_latency`:

- speaker/stereo: 609 samples, 12,687,500 ns at 48 kHz;
- binaural with the supported built-in HRIRs: 577 samples, 12,020,833 ns at 48 kHz.

The core API also adds a common conversion delay for non-48 kHz custom SOFA
HRIRs; this element does not yet expose custom SOFA properties. Source
`Data.Delay` is not added to the API's reported latency.

`drain` emits the reconstruction tail and the built-in binaural FIR tail. The
tail is not added to steady-state latency. A flush clears pending parser state,
OpenJOC reconstruction history, FinalLinkedGain state, dialnorm state, and
binaural convolution state before the next segment.

The adapter retains each compressed AU in GstAudioDecoder's pending queue
until its declared samples have been emitted. Renderer warm-up with no PCM
does not complete an AU: the delayed first PCM must retain the first input's
timestamp. PCM fragments use `finish_subframe(buffer)`, followed by
`finish_subframe(NULL)` only at the corresponding AU sample boundary. Short
syncframe groups use the complete grouped AU's duration, not the first
syncframe's duration.

Drain follows the same accounting for delayed AU samples. Only after all
pending AUs are completed does additional renderer tail use
`finish_frame(buffer, -1)`, which permits output with an empty pending queue.
An empty drain returns without a dummy completion call. Flush also resets
this accounting, including a hard flush during warm-up before the first PCM.

The native timestamp regression uses the checked-in valid JOC fixture through
`appsrc -> openjocdec -> appsink`. It checks zero/nonzero origins, single-AU
EOS, speaker and binaural tails, unchanged reported latency, warm-up flush,
caps changes, discontinuities, finite-segment clipping, and bitwise PCM against
the core session:

```sh
cargo test -p gst-plugin-openjoc --features gstreamer --test timestamps -- --test-threads=1
```

The output buffer owns one copied PCM representation. This is required because
OpenJOC's Rust frame is owned by the session and must not be borrowed beyond
the next session operation.

For an exact-target path, link the decoder directly to a capsfilter or an
appsink/fakesink. Do not put an unconstrained `audioconvert` between the
decoder and a sink when the result must remain exact: `audioconvert` is allowed
to perform channel reordering, upmixing, or downmixing when its negotiated caps
require it. Sample-format conversion is harmless only when the channel count
and semantic positions remain unchanged.

## Explicit pipeline

For a raw/framed `.ec3` or `.eac3` elementary stream:

```sh
GST_PLUGIN_PATH="${OPENJOC_GSTREAMER_TARGET_DIR:-$PWD/target-gstreamer}/release" gst-launch-1.0 -e \
  filesrc location=/path/to/joc.ec3 ! \
  ac3parse ! openjocclassify ! \
  openjocdec render-mode=binaural ! \
  audioconvert ! audioresample ! autoaudiosink
```

The explicit native physical path can be tested without physical speakers. This
example fixes a truthful 7.1.4 target and terminates in `fakesink`; `auto`
selects OpenJOC speaker `7.1.4`, which produces 12-channel PCM before the sink:

```sh
GST_PLUGIN_PATH="${OPENJOC_GSTREAMER_TARGET_DIR:-$PWD/target-gstreamer}/release" \
gst-launch-1.0 -e -v \
  filesrc location=/path/to/joc.ec3 ! ac3parse ! openjocclassify ! \
  openjocdec render-mode=auto ! \
  audio/x-raw,format=F32LE,rate=48000,layout=interleaved,channels=12,channel-mask=\(bitmask\)0x33c3f ! \
  fakesink sync=false
```

For a physical stereo target use `render-mode=speaker speaker-layout=2.0`.
For headphones use `render-mode=binaural virtual-layout=7.1.4`; both paths
transport two channels, but their PCM is produced by different OpenJOC
renderers.

For automatic JOC-aware decoder selection, the application does not name
`openjocdec`:

```sh
GST_PLUGIN_PATH="${OPENJOC_GSTREAMER_TARGET_DIR:-$PWD/target-gstreamer}/release" gst-launch-1.0 -e \
  filesrc location=/path/to/joc.ec3 ! decodebin ! \
  audioconvert ! audioresample ! autoaudiosink
```

The same classifier is available through `decodebin3`, `uridecodebin3`, and
`playbin3` where those playback elements are installed. Use the repository
helper for a private real-media test that inspects both `openjocclassify` and
the automatically instantiated `openjocdec`:

```sh
scripts/verify-gstreamer-autoplug.sh /path/to/private-joc.ec3 /path/to/ordinary.eac3
```

For a container, use its standard demuxer before `ac3parse`; demuxing is not
part of `openjocdec`. The repository helper runs `gst-inspect-1.0` and an EOS
smoke pipeline:

```sh
scripts/verify-gstreamer.sh /path/to/joc.ec3
```

For a caps-driven physical-target smoke test, use:

```sh
scripts/verify-gstreamer-output-targets.sh /path/to/joc.ec3
```

This runs exact 2.0, 5.1, and 7.1.4 capsfilter/fakesink pipelines and checks
the OpenJOC debug selection log. It is a deterministic renderer/caps test, not
a claim that the host audio device has those speakers.

### Application configuration

For `playbin`/`playbin3`, the clean integration surface is the documented
`element-setup` signal. The application may set properties on the
automatically-created `openjocdec` before the pipeline is played:

```rust,ignore
playbin.connect("element-setup", false, move |values| {
    let element = values[1].get::<gst::Element>().ok()?;
    if element.factory().is_some_and(|factory| factory.name() == "openjocdec") {
        element.set_property("render-mode", "binaural");
        element.set_property("virtual-layout", "7.1.4");
        // For a player-selected physical system instead:
        // element.set_property("render-mode", "speaker");
        // element.set_property("speaker-layout", "7.1.4");
    }
    None
});
```

The exact Rust closure signature can vary with the `glib` binding version; the
policy is the important part: the player selects headphones or a physical
layout, and OpenJOC performs the spatial rendering. `gst-launch-1.0` cannot
reliably set a property on a decoder that `decodebin` or `playbin` creates
internally, so use the explicit classified pipeline when a command-line test
must configure `openjocdec` directly.

The repository does not include a commercial or private programme fixture.
The helper therefore requires a user-supplied legal/public JOC file. A
successful explicit run demonstrates plugin loading, classified caps
negotiation, JOC admission, PCM flow, EOS drain, and clean pipeline
termination; the autoplug helper additionally proves the decoder was
instantiated by the playback stack.

## Known limitations and next phase

- The JOC caps feature is OpenJOC-specific and experimental; it is not an
  upstream GStreamer media-type convention.
- It is explicitly 48 kHz only because the current OpenJOC speaker-stage
  latency implementation is 48 kHz constrained.
- Preroll data is decoded as normal session input; the current public session
  API does not expose an output discard policy for preroll-origin frames.
- Custom SOFA properties remain deferred.
- Live device-layout switching is not performed inside an active session. Stop,
  reconfigure the target properties or caps, and restart/new-stream negotiate;
  this guarantees that binaural and speaker renderer state cannot cross a
  target change.
- Cross-platform builds use the same platform-neutral Rust code, but the
  platform SDK/runtime package must be installed for each target.

The repository's CI checks the workspace and feature-enabled plugin on Linux,
macOS, and Windows. The Windows package uses the recorded MSYS2 MinGW-w64
GStreamer development/runtime set; no Windows-specific decoder code is used.

The feature-enabled `gst-plugin-openjoc` build is the authoritative plugin
artifact surface. It is built with `--features gstreamer` and validated with
`gst-inspect-1.0`; the feature-disabled workspace stub is never a release
plugin. The current ecosystem pack is built by
`scripts/package-ecosystem.py`; users still provide the matching host GStreamer
runtime and its component-specific notices.

The autoplug contract does not claim support for a specific commercial player.
FFmpeg, mpv, and DirectShow/LAV are implemented through their separate adapter
contracts and do not share GStreamer caps or lifecycle state.

OpenJOC remains Apache-2.0. The GStreamer Rust bindings are MIT or
Apache-2.0; the host GStreamer libraries retain their upstream LGPL licensing.
SADIE II attribution remains governed by the existing
`THIRD_PARTY_NOTICES.md`.
