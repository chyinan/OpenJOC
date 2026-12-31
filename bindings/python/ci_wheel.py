"""CI only: build a native SDK from this checkout, wheel it, test the installed distribution."""
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import venv

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
PLATFORM = sys.argv[1]
destination = Path(sys.argv[2]).resolve()
tag = os.environ.get("OPENJOC_PYPI_RELEASE_TAG", "")
run = subprocess.run
destination.mkdir(parents=True, exist_ok=True)
if list(destination.iterdir()):
    raise SystemExit("expected an empty wheel output directory")
with tempfile.TemporaryDirectory() as temp:
    tmp = Path(temp)
    env = os.environ.copy()
    # Same release profile and built-in HRTF as the SDK; no host-only CPU flags.
    run(["cargo", "build", "--locked", "--release", "-p", "openjoc-capi"], check=True, cwd=ROOT, env=env)
    target = Path(env.get("CARGO_TARGET_DIR", str(ROOT / "target"))).resolve() / "release"
    run([sys.executable, ROOT / "scripts/package-ecosystem.py", "sdk", "--platform", PLATFORM,
         "--target-dir", target, "--output", tmp / "sdk-out"], check=True, cwd=ROOT)
    archive, = [p for p in (tmp / "sdk-out").iterdir() if p.name.endswith((".tar.gz", ".zip"))]
    # This archive was generated from the checked-out sources by the immediately preceding command.
    shutil.unpack_archive(str(archive), tmp / "extract")
    sdk, = list((tmp / "extract").iterdir())
    run([sys.executable, HERE / "build_wheel.py", "--sdk", sdk, "--out", tmp / "raw",
         *(["--release-tag", tag] if tag else [])], check=True)
    raw, = list((tmp / "raw").glob("*.whl"))
    if PLATFORM == "linux-x86_64":
        run(["auditwheel", "repair", "--only-plat", "--plat", "manylinux_2_28_x86_64", "-w", destination, raw], check=True)
    else:
        shutil.copy2(raw, destination / raw.name)
    wheel, = list(destination.glob("*.whl"))
    venv.create(tmp / "consumer", with_pip=True)
    python = tmp / "consumer" / ("Scripts/python.exe" if os.name == "nt" else "bin/python")
    run([python, "-m", "pip", "install", str(wheel)], check=True, cwd=tmp)
    run([python, "-m", "pip", "check"], check=True, cwd=tmp)
    # Standalone import in an empty cwd, prior to locating the C baseline.
    run([python, "-I", "-c", "from openjoc import Decoder; Decoder().close()"], check=True, cwd=tmp)
    if os.name == "nt":
        # Put the oracle next to the SDK DLL, not on the Python import path.
        ref = sdk / "bin" / "oracle.exe"
        implib = sdk / "lib" / "openjoc_capi.dll.lib"  # Cargo MSVC cdylib import library, NOT staticlib
        run(["cl", "/nologo", "/W4", "/std:c11", f"/I{sdk / 'include'}", HERE / "tests/reference.c",
             implib, f"/Fe:{ref}"], check=True, cwd=tmp)
    else:
        ref = tmp / "oracle"
        run(["cc", "-Wall", "-Wextra", "-Werror", "-I", sdk / "include", HERE / "tests/reference.c",
             "-L", sdk / "lib", f"-Wl,-rpath,{sdk / 'lib'}", "-lopenjoc_capi", "-o", ref], check=True)
    run([python, "-I", HERE / "tests/test_installed.py", "-v"], check=True, cwd=tmp,
        env={**env, "OPENJOC_REFERENCE": str(ref)})
