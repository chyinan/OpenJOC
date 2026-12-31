"""Narrow, version-checked projection of openjoc.h. No decoding in Python."""
import ctypes as c
import sys
from pathlib import Path

U, B, N, P, S = c.c_uint32, c.c_uint8, c.c_size_t, c.c_void_p, c.c_char_p

class Config(c.Structure):
    _fields_ = [
        ("struct_size", U), ("render_mode", U), ("speaker_layout", S),
        ("downmix", U), ("drc", U), ("boost", B), ("cut", B),
        ("validation_profile", U), ("sofa_data", P), ("sofa_size", N),
        ("virtual_layout", S), ("lfe_policy", U), ("dialnorm_mode", U),
        ("custom_speaker_layout", P), ("hrtf_preset", U), ("reserved", U),
        ("listener_orientation_pull_samples", U),
    ]

class Frame(c.Structure):
    _fields_ = [
        ("struct_size", U), ("sample_format", U), ("sample_rate", U),
        ("channels", U), ("samples", N), ("pts", c.c_int64), ("data", P),
        ("data_len", N), ("layout", S), ("labels", P), ("label_count", N),
    ]

_native_name = {"linux": "libopenjoc_capi.so", "darwin": "libopenjoc_capi.dylib",
                "win32": "openjoc_capi.dll"}.get(sys.platform)
if _native_name is None:
    raise ImportError(f"unsupported OpenJOC wheel platform: {sys.platform}")
try:
    _lib = c.CDLL(str(Path(__file__).parent.resolve() / "_lib" / _native_name))
except OSError as exc:
    raise ImportError(f"cannot load bundled OpenJOC native library: {exc}") from exc

def proto(name, result, *args):
    f = getattr(_lib, "openjoc_" + name)
    f.argtypes, f.restype = args, result
    return f

abi = proto("get_abi_version", U)()
if abi >> 16 != 1 or abi & 0xffff < 7:
    raise ImportError(f"OpenJOC C ABI 1.7+ required; found {abi >> 16}.{abi & 0xffff}")
init = proto("decoder_config_init_v1_7", c.c_int, c.POINTER(Config))
init_frame = proto("pcm_frame_init", c.c_int, c.POINTER(Frame))
create = proto("stream_decoder_create", c.c_int, c.POINTER(Config), c.POINTER(P))
destroy = proto("stream_decoder_destroy", None, P)
send = proto("stream_decoder_send_chunk", c.c_int, P, S, N, c.c_int64, U)
receive = proto("stream_decoder_receive_frame", c.c_int, P, c.POINTER(Frame))
drain = proto("stream_decoder_drain", c.c_int, P)
flush = proto("stream_decoder_flush", c.c_int, P)
label = proto("stream_decoder_get_channel_label", S, P, N)
error = proto("stream_decoder_last_error", S, P)
