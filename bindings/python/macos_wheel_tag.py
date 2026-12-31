"""Platform tag for a thin macOS Rust dylib, independent of the Python interpreter."""
import struct


def macos_wheel_tag(stream, sdk_platform):
    """Read Mach-O architecture and deployment target; refuse unsupported binaries."""
    arch, cpu, subtype = {
        "macos-arm64": ("arm64", 0x0100000C, 0),
        "macos-x86_64": ("x86_64", 0x01000007, 3),
    }[sdk_platform]
    header = stream.read(32)
    if len(header) != 32:
        raise ValueError("truncated Mach-O header")
    magic, actual_cpu, actual_subtype, kind, count, size, _, _ = struct.unpack("<8I", header)
    # Only thin little-endian 64-bit dylibs with the generic CPU subtype
    # used by the two native Rust targets. No fat/universal or arm64e/x86_64h.
    if (magic, actual_cpu, actual_subtype, kind) != (0xFEEDFACF, cpu, subtype, 6):
        raise ValueError(f"Mach-O dylib does not match {sdk_platform}")
    if not 0 < count <= size // 8 or size > 1024 * 1024:
        raise ValueError("invalid Mach-O load-command table")
    commands = stream.read(size)
    if len(commands) != size:
        raise ValueError("truncated Mach-O load-command table")
    minimum = None
    offset = 0
    for _ in range(count):
        if offset + 8 > size:
            raise ValueError("truncated Mach-O load command")
        command, length = struct.unpack_from("<2I", commands, offset)
        if length < 8 or length % 8 or offset + length > size:
            raise ValueError("invalid Mach-O load command size")
        version = None
        if command == 0x32:  # LC_BUILD_VERSION
            if length < 24:
                raise ValueError("truncated LC_BUILD_VERSION")
            target, version = struct.unpack_from("<2I", commands, offset + 8)
            if target != 1:  # PLATFORM_MACOS
                raise ValueError("Mach-O deployment target is not macOS")
        elif command == 0x24:  # LC_VERSION_MIN_MACOSX
            if length != 16:
                raise ValueError("invalid LC_VERSION_MIN_MACOSX")
            version, = struct.unpack_from("<I", commands, offset + 8)
        if version is not None:
            if minimum is not None:
                raise ValueError("multiple Mach-O deployment targets")
            minimum = version
        offset += length
    if offset != size or minimum is None:
        raise ValueError("missing or inconsistent Mach-O deployment target")
    major, minor, patch = minimum >> 16, minimum >> 8 & 0xFF, minimum & 0xFF
    if major < (11 if arch == "arm64" else 10):
        raise ValueError("invalid macOS deployment target")
    # Wheel tags cannot express a minimum patch, nor post-11 minor floors.
    # Reject those rather than claim compatibility with too-old releases.
    if patch or (major >= 11 and minor):
        raise ValueError("Mach-O deployment target requires an explicit conservative wheel floor")
    return f"macosx_{major}_{minor}_{arch}"
