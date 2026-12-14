#!/bin/sh
# Run from the repository root before adding the minimal FFmpeg SDK to the
# loader path. Homebrew's gst-libav needs its own full FFmpeg libraries.
set -eu

work=$(mktemp -d "${TMPDIR:-/tmp}/openjoc-gstreamer.XXXXXX")
trap 'rm -rf "$work"' EXIT
export GST_REGISTRY_1_0="$work/registry.bin" LC_ALL=C
gst-inspect-1.0 --version
gst-inspect-1.0 avdec_eac3 >/dev/null

# Exercise gst-libav explicitly even if another host decoder wins autoplug.
ffmpeg -nostdin -v error -f lavfi -i "sine=frequency=440:duration=0.64:sample_rate=48000" \
    -ac 2 -c:a eac3 -b:a 192k -f eac3 "$work/ordinary.ec3"
gst-launch-1.0 -q filesrc location="$work/ordinary.ec3" ! ac3parse ! \
    avdec_eac3 ! filesink location="$work/ordinary.pcm"
test -s "$work/ordinary.pcm"

# Reuse the locked release build in the existing two-way autoplug verifier.
export OPENJOC_GSTREAMER_TARGET_DIR="${OPENJOC_GSTREAMER_TARGET_DIR:-$PWD/target-gstreamer}"
cargo build -p gst-plugin-openjoc --release --features gstreamer --locked \
    --target-dir "$OPENJOC_GSTREAMER_TARGET_DIR"
scripts/verify-gstreamer-autoplug.sh \
    crates/openjoc-api/tests/fixtures/joc.lifecycle.ec3 "$work/ordinary.ec3"
