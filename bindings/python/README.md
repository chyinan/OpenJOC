# OpenJOC for Python

The wheel bundles OpenJOC's native C ABI. Installing the platform wheel does not require Cargo, an SDK, an external executable, FFmpeg, or a compiler. NumPy is the only Python runtime dependency.

```python
import openjoc
track = openjoc.decode_file("input.ec3", layout="7.1.4")
print(track.pcm.shape, track.sample_rate, track.channel_labels)
# Long files: do not assemble an entire track in memory.
for frame in openjoc.iter_file("input.ec3", mode="binaural", hrtf="D2"):
    consume(frame.pcm)
```

`Decoder().feed(bytes)` accepts arbitrary fragments of a *raw* E-AC-3 JOC stream; it returns a list of zero or more frames. Use modest chunks (e.g. 32 KiB) for bounded caller memory. Process **all** frames from `finish()` at EOF, including DSP tails. Use a context manager or `close()`. `flush()` instead discards staging, pending output and timestamps; use it to restart after seeking to a valid independent frame. Native error codes (including NOT_JOC and unsupported formats) raise `DecodeError`. Python frames own the copied PCM bytes and survive subsequent calls, reset or close; streamed arrays are read-only. Access to one decoder's native operations is serialized. The caller must still supply chunks in stream order.

Arrays are native-endian IEEE float32, `(samples_per_channel, channels)`, in the returned semantic channel-label order. `pts_samples` is a source sample timestamp or None; raw EC3 does not carry a movie's container start offset. For demuxed bytes with a known AU-boundary timestamp, pass `feed(data, pts_samples=...)` at the first timed packet (1/48000 s units). Missing subsequent anchors are continued by the native decoder. An untimed segment cannot acquire a late timestamp without flush. No resampling or downcasting. Default config comes from the SDK; examples opt into a layout or one of the D1/D2 binaural HRTFs. No automatic demuxing of MP4/M4A/MKV, metadata export, custom SOFA, or orientation controls in this initial binding. Input is not generic AC-3 or an already-decoded PCM file.

## Build a local candidate

On the native platform, extract a matching official OpenJOC SDK archive, checking it against the release's SHA256SUMS first. From the OpenJOC checkout with the matching header, run `python bindings/python/build_wheel.py --sdk <extracted-directory> --out dist`. Build dependencies: Python 3.10+, pip, setuptools >=77, wheel. The script validates platform, header and SDK file digests, bundles the native library, SDK provenance, licence and data attribution, and records the SDK version as a development version. Run `python -m pip install <path-to-wheel>` in a clean environment and import outside this source directory. No scripts run to download a runtime during import or install. These are local platform wheels, not automatically manylinux-qualified distribution artifacts. Check PyPI for actual availability; a source checkout does not imply a release.

Before publishing: test native Windows x64 and macOS ARM64 in clean hosts including dependency closure; audit/repair Linux wheel under a supported manylinux baseline; run install/stream/flush/PCM-equality smoke tests on each platform. Do not mislabel the wheel, assume results from another OS, or publish an incomplete source distribution. Keep PyPI name/owner and OIDC workflow/environment configuration separate from tests and verify on TestPyPI first.

### Reproduce the Linux acceptance check

```sh
SDK=/absolute/path/to/extracted/sdk
cc -Wall -Wextra -Werror -I "$SDK/include" bindings/python/tests/reference.c \
  -L "$SDK/lib" -Wl,-rpath,"$SDK/lib" -lopenjoc_capi -o /tmp/openjoc-reference
OPENJOC_REFERENCE=/tmp/openjoc-reference python bindings/python/tests/test_installed.py -v
```

Run with the installed wheel and the SDK used to build it. The small repository-provided, generated JOC lifecycle fixture is not commercial audio. The C and Python paths are compared byte-for-byte, including drain, frame metadata and channel order.

## Maintainer release procedure

GitHub's existing `.github/workflows/release.yml` handles stable `vX.Y.Z` tag creation. Its read-only `python-wheels.yml` builds source and SDKs at that exact commit, verifies both Cargo package versions, installs each wheel into a clean Python 3.12 environment and compares the PCM/labels/timestamps with an independently compiled SDK C consumer. Build targets: Linux manylinux_2_28 x86_64, Windows x64, macOS ARM64 and native macOS x86_64. The last target currently uses the macos-15-intel runner; don't drop that wheel silently if the runner goes away. An aggregate check rejects missing, duplicate, wrong-platform or wrong-commit artifacts. The GitHub release and wheels must both succeed before the separate publish job.

One-time setup by the maintainer:
1. In PyPI Publishing (pending publisher for a new project), project **openjoc**, GitHub owner **chyinan**, repository **OpenJOC**, workflow filename **release.yml**, environment **pypi**. Select the *calling publish workflow*, not the reusable build workflow. A PyPI project lookup returning 404 does not reserve a name.
   See [PyPI’s pending publisher documentation](https://docs.pypi.org/trusted-publishers/creating-a-project-through-oidc/).
2. Create the GitHub environment **pypi**, restrict deployment to protected release tags, and use any required reviewers. Protect tag creation; set repository variable **PUBLISH_PYPI=true** when ready. No long-lived API token is needed; only the isolated publish job receives `id-token: write`. Initial ownership/pending-publisher approval must be completed on PyPI.
3. In Actions, manually run **Build and verify Python wheels** to rehearse candidate builds without uploading. This runs no publish job, even on a tag. A qualifying new GitHub tag subsequently publishes the **same version** as Cargo, with no `.dev0` suffix. PR/dispatch candidates are never uploaded to PyPI.
4. If the index already has that version, do not overwrite, yank, skip blindly or retag. Compare the expected filenames and digests with PyPI and resolve any mismatch before a separately authorized retry.

After a verified public release, consumers on supported platforms can use `python -m pip install openjoc`. Until the initial release, install a tested candidate wheel by filename instead. Setting up TestPyPI, if desired, requires a separate trusted publisher/environment; manual runs of this workflow upload to neither index.
