# Quick start

This guide takes a supported JOC programme from input to a first file render.

## Render a speaker layout

```text
openjoc render-joc input.m4a \\
  --layout 7.1.4 \\
  --output output.wav
```

The output extension selects the container. Standard layouts can use WAV when their channel identities are representable by `WAVEFORMATEXTENSIBLE`; use CAF when semantic channel descriptions are required.

## Try stereo or binaural output

```text
openjoc render-joc input.m4a --layout 2.0 --output stereo.wav
openjoc render-joc input.m4a --binaural --output headphones.wav
```

The default binaural virtual field is 7.1.4 and the default LFE policy is `exclude`. A custom SOFA file and a different virtual layout are available through the options documented in the [CLI reference](../reference/cli-reference.md).

## Inspect before rendering

```sh
openjoc inspect input.ec3
openjoc --help
```

Use `inspect` to see whether the input is admitted as a JOC carrier and which profile or rejection boundary applies. Use `decode` when you need metadata manifests or diagnostic ReconstructionBasis row WAVs rather than a final speaker render.

## Inspect E-AC-3 JOC object metadata

```sh
openjoc inspect input.ec3 --aus --objects --emdf
```

`--objects` adds per-OAMD-slot statistics and `--emdf` expands the parsed EMDF configuration for the traversed carrier. These are inspection metadata, not decoded object PCM or an object-audio export. See [Decode and inspect](../using/decode-inspect.md) for report fields and limits. The [E-AC-3 JOC overview](../concepts/eac3-joc-overview.md) explains how supported OAMD metadata and JOC reconstruction data are decoded from the same carrier.

## Export a reconstructed ADM file

```sh
openjoc export-adm input.m4a --output reconstructed.wav
openjoc validate-adm reconstructed.wav
```

The exporter also writes an adjacent `.adm-report.json`. Read [Reconstructed ADM export](../using/reconstructed-adm-export.md) before using the file in a DAW or interchange workflow.

## Decode from Python

With a compatible [Python package](../reference/python-api.md) installed, decode a raw EC-3 file directly to a NumPy array:

```python
import openjoc
track = openjoc.decode_file("input.ec3", layout="7.1.4")
print(track.pcm.shape, track.channel_labels)
```

Use `iter_file` for long inputs. In the Python binding, MP4/M4A must be demuxed by the caller; the CLI examples above use the native container path.

## Pick the right next page

- Speaker setup: [Speaker rendering](../using/speaker-rendering.md)
- Custom geometry: [Custom speaker layouts](../using/custom-speaker-layouts.md)
- Headphones or SOFA: [Binaural and SOFA](../using/binaural-sofa.md)
- Windows playback: [Windows LAV / PotPlayer](../using/windows-lav-potplayer.md)
- Output semantics: [Output formats](../reference/output-formats.md)
