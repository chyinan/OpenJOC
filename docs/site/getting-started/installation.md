# Installation

You can install from crates.io, use a release archive, or build the CLI from the repository. The crates.io route needs Cargo and Rust 1.89 or newer, the minimum version the workspace declares.

For Python applications, use the native Python wheel rather than the CLI or C SDK archive.

## Python package

Install an available version from [PyPI](https://pypi.org/project/openjoc/) with `python -m pip install openjoc`, or use a compatible wheel supplied by the project. The package requires Python 3.10+ and NumPy; it includes the native decoder and both built-in HRTFs. Registry publication is separate from GitHub Releases, so check availability before installing. See the [Python API guide](../reference/python-api.md) for platforms, examples and limitations.

## crates.io

The CLI and its library crates use the same release version. Check [crates.io](https://crates.io/crates/openjoc-cli) for the available versions; a GitHub Release can precede registry publication.

### Install the CLI

```sh
cargo install openjoc-cli --locked
openjoc --version
```

`openjoc-cli` is the crates.io package and `openjoc` is the installed command. `openjoc --version` prints the installed version.

A default installation embeds both SADIE II presets, D1/KU100 and D2/KEMAR, so binaural rendering does not download an HRTF. `--locked` uses the `Cargo.lock` shipped inside the published package, which is the dependency set the release was verified against.

To pin a published version (for example, 0.21.1) or replace an existing build:

```sh
cargo install openjoc-cli --version 0.21.1 --locked
cargo install openjoc-cli --locked --force
```

### Install without the embedded HRTFs

```sh
cargo install openjoc-cli --locked --no-default-features
```

Disable the `embedded-builtin-hrtf` feature only when a build should omit those resources. Binaural rendering in such a build reports a missing built-in asset and needs `--sofa FILE` with a local SimpleFreeFieldHRIR file; speaker rendering is unaffected.

### Add the library crates

```sh
cargo add openjoc-api
```

`openjoc-api` is the headless session interface documented in [Rust API](../reference/rust-api.md) and on [docs.rs](https://docs.rs/openjoc-api). It declares two optional features: `orientation-profile` for the opt-in 3DoF control path, and `allocation-profile`, which enables allocation-timing instrumentation in the repository probe and adds no dependency.

The CLI uses the following library crates:

| Crate | Role |
| --- | --- |
| `openjoc-api` | Headless streaming session |
| `openjoc-eac3`, `openjoc-emdf`, `openjoc-joc`, `openjoc-oamd` | E-AC-3 syntax, EMDF, JOC payload, OAMD metadata |
| `openjoc-qmf` | QMF analysis and synthesis |
| `openjoc-scene`, `openjoc-render`, `openjoc-render-scene` | Scene assembly, speaker renderer, explicit render-scene |
| `openjoc-sofa`, `openjoc-hrtf-distribution`, `openjoc-hrtf-sadie-ii-d1-ku100`, `openjoc-hrtf-sadie-ii-d2-kemar` | SOFA ingestion and the built-in HRTF payloads |
| `openjoc-container`, `openjoc-ffmpeg` | Raw E-AC-3 and ISO BMFF input, FFmpeg bridge |
| `openjoc-wave`, `openjoc-adm`, `openjoc-inspect`, `openjoc-bitio` | WAV output, ADM export, inspection, bit reader |

Not every workspace member is published. `openjoc-capi` (C ABI), `openjoc-wasm` (WebAssembly bridge), `gst-plugin-openjoc` (GStreamer plugin) and the `import-etsi-tables` tool stay in the repository; build them from a checkout:

```sh
cargo build -p openjoc-capi --release
```

If `cargo install` finishes but the shell cannot find `openjoc`, add `$HOME/.cargo/bin` (`%USERPROFILE%\.cargo\bin` on Windows) to `PATH`.

## Release archive

Download the matching platform asset from the [OpenJOC releases page](https://github.com/chyinan/OpenJOC/releases). Extract it into a directory you control and put the CLI on your `PATH`, or invoke it by its full path.

The release workflow targets macOS arm64, Windows x86_64, and GNU/Linux x86_64.
The ordinary `openjoc-<version>-<target>` archive contains the CLI executable
(with both built-in HRTFs), documentation and license notices. Starting after
v0.23.0, it no longer duplicates C ABI libraries and headers. For native
integration, download the same-version `openjoc-sdk-<version>-<platform>`
archive separately; see [C ABI](../reference/c-abi.md).
Existing CLI invocations and optional FFmpeg/ffprobe requirements are unchanged.
Other ecosystem packages have their own runtime and licensing boundaries; use
the package quick-start material that ships with each archive.

## Build from source

The workspace declares the Rust edition, version, repository, and minimum supported Rust version in the root `Cargo.toml`. From a clean checkout:

```sh
cargo build -p openjoc-cli --release --locked
./target/release/openjoc --version
```

On Windows, run the equivalent binary from `target\\release\\openjoc.exe`.

To install into a chosen prefix:

```sh
cargo install --path crates/openjoc-cli --locked --root /path/to/prefix
```

## Input tools

Raw E-AC-3 input is handled by OpenJOC's bounded reader. Seekable ordinary MP4/M4A input uses the repository's container boundary and may require `ffprobe` or `ffmpeg`. Non-seekable and fragmented MP4 input is not admitted for the documented streaming path.

## Windows LAV package

Windows playback through DirectShow is a separate optional package. It installs an OpenJOC-owned filter beside stock LAV and does not modify PotPlayer automatically. Follow [Windows LAV / PotPlayer](../using/windows-lav-potplayer.md) after extracting that package.

## Check the installation

```sh
openjoc --help
openjoc self-test
```

The ADM check uses a small scene built into the CLI and runs from any directory.
`C_ABI` is `NOT_APPLICABLE` because the CLI does not link or test the C ABI.
Without an optional public JOC fixture, the fixture-dependent checks also report
`NOT_APPLICABLE`, not a pass.
