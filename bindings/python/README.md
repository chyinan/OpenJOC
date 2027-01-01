# OpenJOC for Python

The wheel bundles OpenJOC's native C ABI. Installing the platform wheel does not require Cargo, an SDK, an external executable, FFmpeg, or a compiler. NumPy is the only Python runtime dependency.

## Installation

The Python package requires Python 3.10 or newer. Wheels are built and tested on Windows
x86-64, macOS Apple Silicon and Intel, and glibc-based Linux x86-64
(manylinux_2_28). Older systems are not individually runtime-tested; pip
selects a wheel compatible with the platform and Python version.

Once a release is available on [PyPI](https://pypi.org/project/openjoc/),
install it with:

```sh
python -m pip install openjoc
```

If you are testing a compatible wheel provided by the project before it
appears on PyPI, install that wheel directly using its actual filename:

```sh
python -m pip install ./openjoc-0.24.0.dev0-py3-none-win_amd64.whl
```

## Quick start

```python
import openjoc
track = openjoc.decode_file("input.ec3", layout="7.1.4")
print(track.pcm.shape, track.sample_rate, track.channel_labels)
# Long files: do not assemble an entire track in memory.
for frame in openjoc.iter_file("input.ec3", mode="binaural", hrtf="D2"):
    consume(frame.pcm)
```

`Decoder().feed(bytes)` accepts arbitrary fragments of a *raw* E-AC-3 JOC stream; it returns a list of zero or more frames. Use modest chunks (e.g. 32 KiB) for bounded caller memory. Process **all** frames from `finish()` at EOF, including DSP tails. Use a context manager or `close()`. `flush()` instead discards staging, pending output and timestamps; use it to restart after seeking to a valid independent frame. Native error codes (including NOT_JOC and unsupported formats) raise `DecodeError`. Python frames own the copied PCM bytes and survive subsequent calls, reset or close; streamed arrays are read-only. Access to one decoder's native operations is serialized. The caller must still supply chunks in stream order.

Arrays are native-endian IEEE float32, `(samples_per_channel, channels)`, in the returned semantic channel-label order. `pts_samples` is a source sample timestamp or None; raw EC3 does not carry a movie's container start offset. For demuxed bytes with a known AU-boundary timestamp, pass `feed(data, pts_samples=...)` at the first timed packet (1/48000 s units). Missing subsequent anchors are continued by the native decoder. An untimed segment cannot acquire a late timestamp without flush. No resampling or downcasting. Default config comes from the SDK; examples opt into a layout or one of the D1/D2 binaural HRTFs. No automatic demuxing of MP4/M4A/MKV, offline object-track export, explicit reference-screen geometry, or orientation controls in this binding. Input is not generic AC-3 or an already-decoded PCM file.

## Python API

| API | Purpose |
|---|---|
| `decode_file(path, **options)` | Decode the entire raw EC3 file to a `PcmFrame`. |
| `iter_file(path, **options)` | Yield owned `PcmFrame` objects incrementally. |
| `Decoder(**options)` | Create a streaming decoder; supports a context manager. |
| `feed(data, *, pts_samples=None)` | Submit compressed bytes and return the available frames. |
| `finish()` | End input and drain delayed output. |
| `flush()` | Discard pending input/output and reset timing while retaining the configuration. |
| `close()` | Release the native handle. |
| `config_descriptor` | Read the effective native configuration from a `Decoder`. |
| `inspect()` | Return the native live inspection snapshot. |
| `classify_file(path)` | Probe a raw compressed stream without rendering PCM. |

`PcmFrame` contains `pcm`, `sample_rate`, `pts_samples`, `layout` and
`channel_labels`. The `DecodeError.status` attribute carries the native
error status.

## Decoder options and advanced use

The same keyword arguments work for `Decoder`, `decode_file`, and `iter_file`. Omitted values leave the C ABI defaults intact. The binding does not change native dynamics, mixing or HRTF algorithms.

| Option | Values and defaults |
|---|---|
| `mode` | `speaker` (default), `stereo` (physical fold-down), `binaural` |
| `layout` | Native preset name (e.g. 5.1, 7.1.4, 9.1.6, 22.2); default 5.1. In physical stereo mode the output layout is 2.0. |
| `downmix` | `auto` (default), `loro`, `ltrt`; native downmix policy |
| `drc` | `line` (default), `disabled`, `rf`, `custom` |
| `drc_boost_percent`, `drc_cut_percent` | Only with `drc="custom"`; default 100 each, native uint8 percentages 0..255 (0–100 normally used for attenuation of the encoded DRC effect) |
| `dialnorm` | `default` (default), `digital`, `analog`; independent of DRC |
| `validation_profile` | `auto` (default), `etsi_strict`, `observed_vendor_compat`; validation can reject incompatible bitstreams |
| `hrtf` | Binaural only: built-in `D1`/KU100 (default) or `D2`/KEMAR |
| `virtual_layout` | Binaural only: preset virtual speaker layout; defaults to `layout` |
| `lfe_policy` | Binaural only: `exclude` (default), `equal_power_dual_mono` |
| `sofa` | Binaural only: explicit nonempty SOFA path or bytes-like data; strict native validation. Mutually exclusive with an explicit built-in `hrtf`. |
| `speakers` | Speaker mode only: ordered sequence of `Speaker` objects with a custom `layout` name. |

```python
# Custom DRC and strict conformance.
pcm = openjoc.decode_file("input.ec3", layout="7.1.4", drc="custom",
                          drc_boost_percent=40, drc_cut_percent=60,
                          dialnorm="digital", validation_profile="etsi_strict").pcm

# Strict user-supplied HRTF, using the native SOFA parser and resampling.
for frame in openjoc.iter_file("input.ec3", mode="binaural", sofa="head.sofa",
                               virtual_layout="5.1", lfe_policy="equal_power_dual_mono"):
    consume(frame.pcm)

# Explicit custom physical outputs (front at 0°, left positive, up positive).
studio = [openjoc.Speaker("FR", -30, 0), openjoc.Speaker("FL", 30, 0)]
frame = openjoc.decode_file("input.ec3", layout="studio", speakers=studio)
assert frame.channel_labels == ("FR", "FL")
```

Speaker azimuth/elevation domains are [-180,180] and [-90,90] degrees. Roles are `full_range` (default) or `lfe`; the native geometry validator requires two or more full-range speakers and at most 64 outputs, distinct valid positions and names. The streaming ABI additionally requires **recognized transport channel labels**, so arbitrary names are not promised. Geometry and SOFA data are copied during native decoder creation; the caller need not retain their buffers.

```python
# Fast bounded classifier does not render audio or certify the entire file.
print(openjoc.classify_file("input.ec3"))
with openjoc.Decoder() as decoder:
    print(decoder.config_descriptor)  # effective native configuration
    with open("input.ec3", "rb") as stream:
        frames = decoder.feed(stream.read(32768))
        print(decoder.inspect())  # native live_decode_snapshot, schema v1
        # Continue feeding the remaining data and drain at EOF.
```

`classify_file` returns `unknown`, `confirmed_joc`, `confirmed_non_joc`, or `invalid_or_unsupported` using the native bounded probe (stopping at the first decisive result; native failures raise `DecodeError`). Live inspection is an observational snapshot of this decoder, not proof of complete metadata correctness. Neither creates an ADM project or exports all object positions. Head tracking / quaternion updates require the separate versioned preparer/pull lifecycle; not exposed here. Offline `inspect`, `export-positions`, `export-adm`, container workflows and related advanced CLI-only features remain available through the native CLI.
