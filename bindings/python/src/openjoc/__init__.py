"""Streaming raw E-AC-3 JOC decoding using OpenJOC's native stream API."""
import ctypes as c
import json
import math
import os
from pathlib import Path
import threading
import weakref
from dataclasses import dataclass

import numpy as np

from . import _native as n

__all__ = ["Decoder", "Speaker", "PcmFrame", "DecodeError", "decode_file", "iter_file", "classify_file"]
_NO_PTS = -(1 << 63)
_BLOCK = 32768
_STATUS = ("OK", "NEED_MORE_INPUT", "FRAME_AVAILABLE", "END_OF_STREAM",
           "OUTPUT_PENDING", "UNSUPPORTED", "INVALID_ARGUMENT", "DECODE_ERROR",
           "RENDER_ERROR", "FORMAT_CHANGED", "REQUIRE_RESET", "NOT_JOC",
           "OUT_OF_MEMORY", "EXTERNAL_ERROR")


class DecodeError(RuntimeError):
    """Native status and human-readable message; flush or discard the decoder."""
    def __init__(self, status, detail=None):
        self.status = status
        name = _STATUS[status] if 0 <= status < len(_STATUS) else str(status)
        super().__init__(f"{name}: {detail}" if detail else name)


@dataclass(frozen=True)
class PcmFrame:
    pcm: np.ndarray          # time x channels, float32; owns its backing bytes
    sample_rate: int
    pts_samples: int | None
    layout: str
    channel_labels: tuple[str, ...]


@dataclass(frozen=True)
class Speaker:
    """Custom speaker: degrees, +azimuth toward the left; role full_range or lfe."""
    name: str
    azimuth: float
    elevation: float
    role: str = "full_range"


def _choice(name, value, options):
    if value not in options:
        raise ValueError(f"{name} must be one of {', '.join(options)}")
    return options.index(value)


def _text(name, value):
    if not isinstance(value, str) or not value.strip() or "\x00" in value:
        raise ValueError(f"{name} must be a non-empty string without NUL")
    return value.encode("utf-8")


def _custom_layout(name, speakers):
    if not 2 <= len(speakers) <= 64:
        raise ValueError("provide between 2 and 64 speakers; native geometry validation also applies")
    entries = (n.Speaker * len(speakers))()
    for i, speaker in enumerate(speakers):
        if not isinstance(speaker, Speaker):
            raise TypeError("speakers must contain Speaker objects")
        az, el = float(speaker.azimuth), float(speaker.elevation)
        if not (math.isfinite(az) and -180 <= az <= 180 and
                math.isfinite(el) and -90 <= el <= 90):
            raise ValueError("speaker azimuth/elevation must be finite and within ±180/±90 degrees")
        # ctypes retains the encoded name in the array; the native create copies
        # both names and geometry before returning.
        entries[i] = n.Speaker(c.sizeof(n.Speaker), _text("speaker name", speaker.name), az, el,
                               _choice("speaker role", speaker.role, ("full_range", "lfe")))
    return n.SpeakerLayout(c.sizeof(n.SpeakerLayout), 1, _text("custom layout name", name),
                           entries, len(entries))


class Decoder:
    """Use as a context manager; feed() returns complete frames, finish() emits tails."""
    def __init__(self, *, mode="speaker", layout=None, hrtf=None,
                 downmix=None, drc=None, drc_boost_percent=None, drc_cut_percent=None,
                 dialnorm=None, validation_profile=None, lfe_policy=None,
                 virtual_layout=None, sofa=None, speakers=None):
        # Protect against accidental duplicate initialization of a live handle.
        if hasattr(self, "_guard"):
            raise RuntimeError("decoder already initialized")
        render_mode = _choice("mode", mode, ("speaker", "stereo", "binaural"))
        if mode != "binaural" and any(v is not None for v in (hrtf, lfe_policy, virtual_layout, sofa)):
            raise ValueError("hrtf, lfe_policy, virtual_layout and sofa require binaural mode")
        if hrtf is not None and sofa is not None:
            raise ValueError("choose either a built-in hrtf or caller-provided sofa")
        if speakers is not None and (mode != "speaker" or layout is None):
            raise ValueError("custom speakers require speaker mode and a custom layout name")
        if drc != "custom" and (drc_boost_percent is not None or drc_cut_percent is not None):
            raise ValueError("DRC boost/cut parameters require drc='custom'")

        self._guard = threading.Lock()  # ctypes releases the GIL in native calls
        cfg = n.Config()
        self._check(n.init(c.byref(cfg)))
        cfg.render_mode = render_mode
        if layout is not None:
            cfg.speaker_layout = _text("layout", layout)
        for key, value, options in (
            ("downmix", downmix, ("auto", "loro", "ltrt")),
            ("drc", drc, ("disabled", "line", "rf", "custom")),
            ("dialnorm_mode", dialnorm, ("default", "digital", "analog")),
            ("validation_profile", validation_profile, ("auto", "etsi_strict", "observed_vendor_compat")),
            ("lfe_policy", lfe_policy, ("exclude", "equal_power_dual_mono")),
            ("hrtf_preset", hrtf, ("D1", "D2")),
        ):
            if value is not None:
                setattr(cfg, key, _choice(key, value, options))
        for key, value in (("boost", drc_boost_percent), ("cut", drc_cut_percent)):
            if value is not None:
                if type(value) is not int or not 0 <= value <= 255:
                    raise ValueError("DRC percentages must be uint8 integers (0..255)")
                setattr(cfg, key, value)
        if virtual_layout is not None:
            cfg.virtual_layout = _text("virtual_layout", virtual_layout)
        if sofa is not None:
            payload = Path(sofa).read_bytes() if isinstance(sofa, (str, os.PathLike)) else bytes(memoryview(sofa))
            if not payload:
                raise ValueError("an explicit SOFA must not be empty")
            sofa_buffer = c.create_string_buffer(payload, len(payload))
            cfg.sofa_data = c.cast(sofa_buffer, n.P)
            cfg.sofa_size = len(payload)
        if speakers is not None:
            geometry = _custom_layout(layout, speakers)
            cfg.custom_speaker_layout = c.pointer(geometry)
        # Backing objects are live until create returns; the C ABI copies both
        # the strict SOFA input bytes and custom speaker layout during create.
        handle = n.P()
        self._check(n.create(c.byref(cfg), c.byref(handle)))
        self._handle = handle
        self._release = weakref.finalize(self, n.destroy, handle)
        self._ended = False

    def __copy__(self):
        raise TypeError("decoder handles cannot be copied")

    def __deepcopy__(self, memo):
        raise TypeError("decoder handles cannot be copied")

    def _check(self, status, accepted=(0,)):
        if status not in accepted:
            handle = getattr(self, "_handle", None)
            detail = n.error(handle) if handle else None
            raise DecodeError(status, detail.decode("utf-8", "replace") if detail else None)

    def _open(self):
        if not self._handle:
            raise RuntimeError("decoder is closed")

    def _receive(self):
        frames = []
        f = n.Frame()
        self._check(n.init_frame(c.byref(f)))
        while True:
            status = n.receive(self._handle, c.byref(f))
            self._check(status, (1, 2, 3))
            if status != 2:
                return frames, status
            # Never expose borrowed native memory past another FFI call.
            if (f.sample_format != 1 or not f.channels or not f.data
                    or f.label_count != f.channels
                    or f.data_len != 4 * f.samples * f.channels):
                raise RuntimeError("invalid native float32 frame dimensions")
            buf = c.string_at(f.data, f.data_len)
            pcm = np.frombuffer(buf, dtype=np.float32).reshape(f.samples, f.channels)
            layout = f.layout.decode() if f.layout is not None else ""
            labels = tuple(n.label(self._handle, i).decode() for i in range(f.channels))
            frames.append(PcmFrame(pcm, f.sample_rate, None if f.pts == _NO_PTS else f.pts,
                                   layout, labels))

    def feed(self, data, *, pts_samples=None):
        """Submit bytes from a continuous raw EC3 stream; empty chunks are no-ops."""
        with self._guard:
            self._open()
            if self._ended:
                raise RuntimeError("already finished; call flush() before feeding another stream")
            pts = _NO_PTS if pts_samples is None else pts_samples
            if pts_samples is not None and (type(pts) is not int or not _NO_PTS < pts < 1 << 63):
                raise ValueError("pts_samples must be None or a representable int64 sample timestamp")
            view = memoryview(data).cast("B")
            if not len(view) and pts_samples is not None:
                raise ValueError("a timestamp must belong to a non-empty packet")

            out = []
            for pos in range(0, len(view), _BLOCK):
                chunk = bytes(view[pos:pos + _BLOCK])  # immutable across native calls
                status = n.send(self._handle, chunk, len(chunk), pts if pos == 0 else _NO_PTS, 0)
                self._check(status, (0, 1, 2))
                frames, _ = self._receive()
                out.extend(frames)
            return out

    def finish(self):
        """Finish input and drain all delayed output. Safe to call twice."""
        with self._guard:
            self._open()
            if self._ended:
                return []
            self._check(n.drain(self._handle), (0, 1, 2, 3, 4))
            frames, status = self._receive()
            if status != 3:
                raise DecodeError(7, "input ended before a complete access unit")
            self._ended = True
            return frames

    def flush(self):
        """Discard buffered input, timing and tails, preserving the configuration."""
        with self._guard:
            self._open()
            self._check(n.flush(self._handle))
            self._ended = False

    @property
    def config_descriptor(self):
        """Native effective configuration, useful for integrations and diagnostics."""
        with self._guard:
            self._open()
            return n.config_descriptor(self._handle).decode("utf-8")

    def inspect(self):
        """Return the native live-decode snapshot (schema v1), not object tracks."""
        with self._guard:
            self._open()
            size = n.N()
            self._check(n.inspect_json(self._handle, None, 0, c.byref(size)), (4,))
            if not 0 < size.value <= 1024 * 1024:
                raise RuntimeError("invalid native live-inspection size")
            buf = c.create_string_buffer(size.value)
            self._check(n.inspect_json(self._handle, buf, len(buf), c.byref(size)))
            return json.loads(buf.value)

    def close(self):
        with self._guard:
            if self._handle:
                self._release()
                self._handle = None

    def __enter__(self):
        self._open()
        return self

    def __exit__(self, *exc):
        self.close()


def iter_file(path, **options):
    """Yield owned PCM frames without reading an entire raw EC3 file into RAM."""
    with open(path, "rb") as source, Decoder(**options) as dec:
        while block := source.read(_BLOCK):
            yield from dec.feed(block)
        yield from dec.finish()


def decode_file(path, **options):
    """Read an entire raw EC3 file into one PcmFrame; use iter_file for long files."""
    frames = list(iter_file(path, **options))
    if not frames:
        raise ValueError("no decoded PCM frames")
    first = frames[0]
    if any((f.sample_rate, f.layout, f.channel_labels) !=
           (first.sample_rate, first.layout, first.channel_labels) for f in frames):
        raise ValueError("changing PCM format; use iter_file() to inspect each frame")
    return PcmFrame(np.concatenate([f.pcm for f in frames]), first.sample_rate,
                    first.pts_samples, first.layout, first.channel_labels)


def classify_file(path):
    """Probe raw EC3 without decoding PCM; stop at a decisive native classification."""
    handle = n.P()
    status = n.classifier_create(c.byref(handle))
    if status:
        raise DecodeError(status)
    result = c.c_int()
    def check(status):
        if status:
            detail = n.classifier_error(handle)
            raise DecodeError(status, detail.decode("utf-8", "replace") if detail else None)
    try:
        with open(path, "rb") as source:
            while chunk := source.read(_BLOCK):
                check(n.classifier_send(handle, chunk, len(chunk), c.byref(result)))
                if result.value != 0:
                    break
            else:
                check(n.classifier_finish(handle, c.byref(result)))
        return ("unknown", "confirmed_joc", "confirmed_non_joc", "invalid_or_unsupported")[result.value]
    finally:
        n.classifier_destroy(handle)
