# Windows DirectShow / LAV Filters integration

Current OpenJOC publishes an optional downstream LAV Audio Decoder for the
Windows DirectShow ecosystem. The primary validated host is PotPlayer.

## Public source

The source is published as [LAVFilters-OpenJOC](https://github.com/chyinan/LAVFilters-OpenJOC),
a downstream fork of [Nevcairiel/LAVFilters](https://github.com/Nevcairiel/LAVFilters).
The public integration branch is `openjoc-main`, based on LAV Filters 0.83 at
`fefb6987994ed56e4525e8a125f5fbb53707bc52`. The OpenJOC 0.18.0 package is
built from immutable LAV commit
`8f32aad51aea24602f2175316a241568be5fc4a1`, pinned by the workflow used for that release.

The historical v0.19.0 release contract used immutable LAV commit
`d13b7cac86c5750b5d4181569d98f44ae9a1607c` for
`openjoc-lav-0.19.0-windows-x64.zip`. The LAV asset is built and uploaded
separately from the core packages; check its availability on the release page.
The package carries its runtime notices and license files.

The default build uses LAV commit `81e2e5150887bd51cde69e6ce826445f686f7900`.
When a renderer accepts the original PCM channel layout at 16 bits, LAV
keeps that layout rather than trying a different one. This source change
does not replace published assets. The default is still the audio-only one-click
package; the explicit optional full variant and its registration/rollback
boundaries are described in [full LAV packaging](../release/LAV_FULL_PACKAGE.md).

## Routing behavior

- Ordinary E-AC-3 remains on stock LAV/FFmpeg decoding.
- Ordinary AC-3 remains on stock LAV/FFmpeg decoding.
- E-AC-3 passthrough remains authoritative on the existing LAV bitstream path.
- Only positively confirmed JOC is admitted to OpenJOC.
- Confirmed JOC can be decoded from raw E-AC-3 and MP4 E-AC-3 inputs.
- The standalone core, C ABI, and published LAV fork positively admit the
  standards-defined original-AC-3-I0 plus E-AC-3-D0 JOC shape through the same
  bounded classifier/decoder lane. A transparent deterministic raw fixture
  has been validated through a real DirectShow graph for Stereo and 7.1.4.
- Candidate eligibility covers both AC-3 and E-AC-3 codec identities, but
  ordinary AC-3 and non-JOC E-AC-3 are rejected by the classifier and replayed
  exactly through stock LAV/FFmpeg. Active bitstreaming and AC-3 SPDIF retain
  precedence over OpenJOC probing.
- The known malformed real-world file remains rejected at its truncated AU0
  EMDF boundary; LAV does not skip, pad, truncate, or search past that AU.
- The validated mixed-carriage claim is raw elementary-stream only. An
  AC-3-tagged MP4 wrapper produced by available public tooling rewrites the
  payload, so containerized mixed-carriage integration remains follow-up work.
- The OpenJOC-enabled filter has a separate DirectShow COM identity and can be
  installed side-by-side with stock LAV.

The accepted host checks cover seek forward/backward, EOS, reopen,
stop/reopen, side-by-side installation, uninstall, and restoration of stock
LAV. These claims describe the validated PotPlayer workflow; they do not imply
endorsement by PotPlayer, LAV Filters, FFmpeg, Dolby, Microsoft, or SADIE.

## Output scope

The public DirectShow subset contains exactly eight explicit fixed 48 kHz
IEEE-float PCM policies:

- Stereo (Speakers): 2 channels, mask `0x00000003`, conventional physical
  two-speaker rendering without HRTF;
- Binaural (Headphones): 2 channels, mask `0x00000003`, OpenJOC virtual
  speaker rendering through the selected built-in SADIE II D1 KU100 or D2
  KEMAR HRTF, or a supported local Custom SOFA dataset;
- 5.1: 6 channels, mask `0x0000060f`;
- 7.1: 8 channels, mask `0x0000063f`;
- 5.1.2: 8 channels, mask `0x0000560f`;
- 5.1.4: 10 channels, mask `0x0002d60f`;
- 7.1.2: 10 channels, mask `0x0000563f`;
- 7.1.4: 12 channels, mask `0x0002d63f`.

Each policy makes one exact semantic `WAVEFORMATEXTENSIBLE` proposal. There is
no fallback mask or alternate proposal. Raw and MP4 paths passed strict capture
with actual sample delivery, exact channel order/mask/frame sizing, checked
10/12-channel buffers, flush, seek, EOS, reopen, and policy switching.

The endpoint evidence is intentionally separate: VB-Audio WaveOut and Realtek
DirectSound delivered all 14 raw/MP4 attempts; VB-Audio DirectSound rejected
all 14 with `0x8004025C`. A virtual driver or a stereo-configured physical
endpoint does not prove physical multichannel reproduction. Physical
multichannel hardware is not verified.

Automatic downstream semantic layout discovery is `AUTO_NOT_RELIABLE`.
Stereo remains the default and all other layouts, including Binaural, require
explicit selection. Stereo and Binaural both emit two-channel IEEE-float PCM,
but they are not aliases: Binaural applies the existing OpenJOC HRTF path.
Production code does not infer semantics from endpoint/product names, perform
Bass Management, or map physical subwoofer counts to logical LFE channels.
Standalone 7.1.6, 9.1.x, 22.2, and custom-geometry support are not LAV output
claims. The full matrix is in the
[`windows-lav-multichannel-2026-08-25` result](evidence/windows-lav-multichannel-2026-08-25/OPENJOC_LAV_MULTICHANNEL_OUTPUT_RESULT.txt),
beside the machine-readable JSON evidence.

## OpenJOC property page and programme level

The side-by-side filter adds a dedicated **OpenJOC** property page. The existing
eight-policy output selector lives on that page without changing its persisted
numeric values or strict output contracts. Stock LAV has no OpenJOC page or
OpenJOC settings interfaces.

It also adds a separate read-only **JOC Stream** page. The page polls a
versioned live snapshot about every 500 ms and displays the actual in-band
programme layout separately from the JOC reconstruction carriers, plus
profile/carriers, programme topology, dependent IDs, block partition, LFE/JOC
ownership, coded object count, complexity, EMDF payloads, validation status,
dynamic-scene observation, malformed-observed count, AU count, timestamp, and
coverage. `Copy JSON` exports a sanitized `live_decode_snapshot` document
without media paths or host-private data. Opening the page does not rescan a
file, start a CLI process, alter OpenJOC settings, or decode a second stream.
Ordinary E-AC-3 remains clearly labeled as E-AC-3 with JOC not detected; its
JOC-only fields are not inferred.

The page's live/observed-so-far scope differs from the offline Inspector JSON:
the latter is the full-file forensic tool, while the LAV page reports only the
current decoder epoch. Seek/flush/discontinuity increments that epoch and
clears old counters; EOS after a seek remains partial.

**OpenJOC output** is the PCM speaker layout rendered and sent downstream. It
is a renderer target layout, not physical-endpoint detection or automatic
downmix. Select a layout supported by the downstream renderer/device: use
Stereo (Speakers) for conventional two-speaker playback, Binaural (Headphones)
for built-in-HRTF headphone rendering, 5.1 for a physical 5.1 setup,
7.1 for a physical 7.1 setup, and the corresponding height layout for a
height-capable endpoint. Selecting an unsupported multichannel layout may cause
playback failure, stuttering, or downstream conversion. Selecting 7.1.4 on a
stereo endpoint does not add OpenJOC spatialization; any later stereo downmix,
if accepted, occurs outside OpenJOC.

The page exposes exactly two Dialnorm policies. **Calibrated (Recommended)**
maps to `OPENJOC_DIALNORM_DEFAULT` and respects encoded E-AC-3 programme
dialnorm. **Unity / Compatibility** maps to `OPENJOC_DIALNORM_ANALOG`, disables
dialnorm attenuation, and may sound substantially louder. These policies use
OpenJOC's existing decoder configuration; LAV does not multiply rendered PCM.
Dialnorm policy is not normalization, DRC, a quality mode, or mastering gain.

For **Binaural (Headphones)**, the page also exposes the additive HRTF source
and virtual-layout settings. Built-in SADIE II / KU100 with **7.1.4 (Default)**
is the default; the selector also exposes SADIE II / KEMAR and **Custom SOFA**
as an explicit validated local-file choice; and
**9.1.6 (Experimental)** selects the larger virtual speaker field while the
delivered PCM remains two-channel.

**Available with the v0.19.0 LAV package:** Output gain requires `openjoc-lav-0.19.0-windows-x64.zip`; it is not included in the v0.18.0 LAV package. The description below applies to the gain-enabled source and matching v0.19.0 asset once that asset is available.

The **Output gain** control is independent of Dialnorm, Mixing, DRC, HRTF, and
the renderer configuration. It stores a signed tenths-of-a-decibel value from
-200 to +200 (displayed as -20.0 dB to +20.0 dB), defaulting to 0.0 dB. LAV
applies it once to the validated OpenJOC FP32 PCM buffer after rendering and
before queueing/strict DirectShow delivery; queue flush, normal delivery, and
tail drain only transport the already-scaled samples. Every output channel,
including LFE, uses the same multiplier. The 0 dB path returns before any
sample conversion, so the old PCM is bit-exact; nonzero values use
`10^(gain_db / 20)` and do not add clipping protection or automatic
compensation. Applying gain does not recreate the OpenJOC decoder or reload an
HRTF.

Output, Dialnorm, and Output gain settings persist only below
`Software\LAV\Audio\OpenJOC`. Dialnorm uses schema version 1 and falls back to
Calibrated for missing, future, mistyped, or invalid registry values. The new
level settings use separate versioned COM IIDs so the published
`ILAVAudioSettings` and `ILAVOpenJocSettings` vtables remain unchanged.

The standard LAV Status page receives read-only volume statistics from valid
strict OpenJOC FP32 buffers without passing those buffers through stock audio
processing. Its existing meter capacity remains eight channels; 10- and
12-channel outputs display the first eight channel indices.

The same Status page exposes OpenJOC, Stock decoder, or Stock decoder
(OpenJOC fallback). Ordinary AC-3 and non-JOC E-AC-3 are normal stock
decoding and show no warning. A real pre-admission OpenJOC failure shows a
warning with a stable reason and bounded detail, including the first failed AU
when known; the warning remains visible for that stream and clears when the
next stream is positively classified. A downstream layout rejection is shown
as Unsupported output layout while preserving the actual OpenJOC state.

## Installation and rollback

Extract the complete Windows LAV package, double-click `install.bat`, accept
UAC, and require `verify.bat` to report **PASS**. Follow the included PotPlayer
quick start, and use `uninstall.bat` to remove only OpenJOC-owned registration
and files. The package installs under an isolated OpenJOC version directory,
registers a separate filter identity, and restores the stock LAV arrangement
on uninstall. Direct PowerShell entry points remain available for automation,
but elevated-PowerShell-only onboarding is not required.

## License boundary

The OpenJOC standalone core, CLI, SDK, and C ABI remain Apache-2.0. The
downstream LAV integration is distributed under the applicable GPL-compatible
upstream terms. The bundled LAV/FFmpeg build has an effective GPL-3.0-only
combined distribution classification. See the release's third-party notices,
license files, and corresponding-source asset for the complete boundary.

## Release source identity

The release workflow uses build tooling from its workflow revision, but builds
OpenJOC CAPI from the selected `RELEASE_TAG`, not from the latest `master`.
Updating the pinned LAV revision alone does not put newer core fixes into an
existing release package. Artifact-only validation pins both repositories to
explicit commits and does not replace stable release assets. The v0.18.0 package, v0.19.0 package, and source/candidate builds are distinct
deliverables; compare their embedded source identities rather than filenames alone.

FFmpeg preparation recognizes the legacy MSVC awk dependency command and the
native `-showIncludes` dependency-flag implementation. It escapes only the
known legacy command; already-patched and native inputs remain byte-identical.
Unknown dependency forms stop the build for review. The preparation regressions
run with `python -m unittest discover -s scripts/tests -p 'test_prepare_lav_ffmpeg_configure.py' -v`.
