<p align="center">
  <img src="docs/site/assets/openjoc-header.png" alt="OpenJOC — open-source E-AC-3 JOC decoder and renderer" width="100%">
</p>

# OpenJOC

OpenJOC is an independent, clean-room E-AC-3 JOC decoder and spatial renderer written in Rust. It performs **E-AC-3 JOC object decoding directly from supported Dolby Atmos streams**, extracting in-band EMDF, decoding OAMD object metadata and JOC reconstruction data, and reconstructing carrier-local object signals for speaker, binaural, and ADM workflows.

Decoded JOC Objects are carrier-local reconstruction outputs, not recovery of the original authored Atmos objects or source stems.

Download the [latest release](https://github.com/chyinan/OpenJOC/releases/latest). OpenJOC is not affiliated with, endorsed by, or sponsored by Dolby Laboratories.

## Documentation

**[Read the OpenJOC documentation site](https://chyinan.github.io/OpenJOC/)** · **[阅读简体中文文档](https://chyinan.github.io/OpenJOC/zh/)**

## What it supports

- E-AC-3 JOC object decoding from supported in-band EMDF, including the supported OAMD metadata prefix/timeline, JOC reconstruction data, and carrier-local reconstructed object signals;
- supported speaker presets from `2.0` through `22.2` and custom geometry up to 64 output channels;
- two-channel virtual-speaker binaural rendering with SADIE II D1/KU100 (default) and D2/KEMAR built-in profiles, or a supported local SOFA file;
- experimental, device-independent 3DoF head-tracking interface for dynamic binaural rendering, accepting external head orientation through the Rust/C APIs (opt-in);
- reconstructed ADM BWF interoperability export for decoded JOC Objects with supported OAMD movement, within an exact documented profile;
- [Rust crates](docs/site/reference/rust-api.md), the [versioned C ABI](docs/site/reference/c-abi.md), and the [Python binding](bindings/python/README.md) for embedding (raw EC-3 to NumPy PCM in Python);
- project-provided FFmpeg, GStreamer, mpv, and Windows DirectShow/LAV integrations.

Read the [capability matrix](docs/site/project/capabilities.md) for the evidence boundary behind each claim.

## Quick start

Install the CLI from crates.io, or add the library to a Rust project:

```sh
cargo install openjoc-cli --locked
openjoc --version
cargo add openjoc-api
```

For Python projects, see the [Python installation and API guide](bindings/python/README.md) for platform wheels and the conditional PyPI installation path.

The default CLI install embeds the SADIE II D1/KU100 and D2/KEMAR HRTFs. No extra HRTF download is required for binaural rendering. `openjoc-cli` is the package name; `openjoc` is the command.

Download the ordinary platform archive for the standalone CLI (with the
built-in HRTFs, documentation and third-party notices). C ABI integrations
should download the matching `openjoc-sdk-*` archive instead; the CLI does not
require that SDK. Alternatively, build from a checkout, then render a JOC
programme:

```sh
openjoc render-joc input.m4a --layout 7.1.4 --output output.wav
openjoc render-joc input.m4a --binaural --output headphones.wav
openjoc export-adm input.m4a --output reconstructed.wav
openjoc validate-adm reconstructed.wav
```

Use `openjoc inspect input.ec3` to inspect a carrier before rendering. The [quick-start guide](docs/site/getting-started/quick-start.md) covers the first render and points to the detailed output contracts.

For custom geometry, use `--layout-file LAYOUT.json`; the documented limit is 64 output channels.

## Stream Inspector

Inspect ordinary E-AC-3 or JOC without rendering audio:

```sh
openjoc inspect input.ec3
openjoc inspect input.mp4 --json
openjoc inspect input.ec3 --aus --objects --emdf
openjoc export-positions input.ec3 -o positions.jsonl
```

The inspector reports in-band topology, block partitions, JOC profiles, EMDF payload census, strict and deployed compatibility results, and observed object metadata changes. Versioned JSON can be attached to bug reports or consumed by tools. See the [Stream Inspector guide](docs/stream-inspector.md) for the schema, Rust API, and inspection limits.

## Interoperability / conformance evidence

In the published 20-probe JOCForge census using OpenJOC commit
`a52c35d21e68e18dbaa8fa18accfbfea44087367`, OpenJOC fully parsed all probes
classified `SUPPORTED_PASS` in JOCForge's modeled public capability
space and passed the inspection/render-or-container-decode gate: 19 raw probes
rendered and 1 CMAF probe passed container decode. The canonical detailed
report is maintained in the JOCForge repository at
`docs/interop-census.md`; this README does not duplicate the corpus table.

## Windows playback

The optional Windows package provides an isolated OpenJOC-enabled LAV Audio Decoder. It installs beside stock LAV and does not change PotPlayer automatically:

1. Extract the package from the [OpenJOC releases page](https://github.com/chyinan/OpenJOC/releases).
2. Run `install.bat`, then require `verify.bat` to report **PASS**.
3. In PotPlayer, add **LAV Audio Decoder (OpenJOC)** in **Filter Control** → **Filter Priority (Overall)** and set it to **Prefer**.

The default package keeps this one-click audio-only installation and removal flow. An explicitly selected `full` package additionally contains LAV Video, LAV Splitter, and QuickSync; it has separate manual registration controls and is not a drop-in replacement for the default installer. See [optional full LAV packaging](docs/release/LAV_FULL_PACKAGE.md).

The [Windows LAV / PotPlayer guide](docs/site/using/windows-lav-potplayer.md) documents the eight fixed PCM policies, including Binaural (Headphones), passthrough behavior, rollback, and hardware boundary.

## Important boundaries

The JOC speaker/binaural bridge remains experimental and profile-bounded. Its codec-domain operator `T(t)` is resolved only inside a declared scope: the legacy AC-3 / E-AC-3 Flat7 carrier-pair point presentation, where reconstruction and rendering reproduce the conformance fixture set exactly on the bed channels. Outside that scope — other object counts, ramp durations, object size or divergence, non-legacy JOC streams, binaural virtualization, and every authored-object identity claim — the operator remains unresolved. Reconstructed ADM is an interoperability-oriented representation of the decoded JOC object scene. It is not recovery of the original authored Atmos master. OpenJOC does not recover original authoring identity, source-stem PCM, unquantized automation, Dolby authoring provenance, or a lossless JOC-to-ADM round trip.

The [decoded Objects vs authored Objects](docs/site/concepts/decoded-vs-authored-objects.md) page explains the identity boundary. The [renderer-equivalence limitation](docs/site/compatibility/renderer-equivalence.md) explains why a generic ADM renderer is not guaranteed to localize exactly like native JOC playback.

## API and integrations

- [Rust API](docs/site/reference/rust-api.md) — serial `OpenJocSession` lifecycle and owned interleaved `f32` output.
- [Python binding](bindings/python/README.md) — installation, API and examples for raw EC3 files or incremental byte chunks to NumPy PCM.
- [C ABI](docs/site/reference/c-abi.md) — opaque handles, bounded stream decoding, custom geometry, and panic containment.
- [Integration overview](docs/site/project/integrations.md) — current FFmpeg, GStreamer, mpv, player-bundle, and Windows contracts.

## Build from source

Use the Rust toolchain declared in `Cargo.toml`:

```sh
cargo build -p openjoc-cli --release --locked
./target/release/openjoc --version
```

Contributors should follow [CONTRIBUTING.md](CONTRIBUTING.md) and run the workspace quality gates before committing.

## Help wanted

OpenJOC is usable today, but several research and validation problems remain
open. Contributions are especially welcome around native-renderer equivalence,
reconstructed-PCM headroom, and physical multichannel hardware validation.

See [Open Problems & Contribution Opportunities](docs/site/project/open-problems.md)
before starting work on codec or renderer semantics. For difficult research,
starting a Discussion first is recommended so work does not repeat an already
investigated path.

## License and notices

OpenJOC core code is licensed under [Apache-2.0](LICENSE). Integration bundles may include components under additional terms; see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) and package-specific notices. Dolby, Dolby Atmos, SADIE, FFmpeg, GStreamer, mpv, LAV Filters, PotPlayer, Windows, and related names are marks of their respective owners.
