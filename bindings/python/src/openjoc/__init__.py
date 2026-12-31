"""Streaming raw E-AC-3 JOC decoding using OpenJOC's native stream API."""
import ctypes as c
import threading
import weakref
from dataclasses import dataclass

import numpy as np

from . import _native as n

__all__ = ["Decoder", "PcmFrame", "DecodeError", "decode_file", "iter_file"]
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


class Decoder:
    """Use as a context manager; feed() returns complete frames, finish() emits tails."""
    def __init__(self, *, mode="speaker", layout=None, hrtf=None):
        # Protect against accidental duplicate initialization of a live handle.
        if hasattr(self, "_guard"):
            raise RuntimeError("decoder already initialized")
        if mode not in ("speaker", "stereo", "binaural"):
            raise ValueError("mode must be speaker, stereo or binaural")
        if layout is not None and (not isinstance(layout, str) or not layout or "\x00" in layout):
            raise ValueError("layout must be a non-empty native layout name without NUL")
        if hrtf is not None and (mode != "binaural" or hrtf not in ("D1", "D2")):
            raise ValueError("hrtf must be D1 or D2 and requires binaural mode")
        self._guard = threading.Lock()  # ctypes releases the GIL in native calls
        cfg = n.Config()
        self._check(n.init(c.byref(cfg)))
        cfg.render_mode = ("speaker", "stereo", "binaural").index(mode)
        if layout is not None:
            cfg.speaker_layout = layout.encode("utf-8")
        if hrtf is not None:
            cfg.hrtf_preset = int(hrtf == "D2")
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
