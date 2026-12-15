#!/usr/bin/env python3
"""Packages a jactionlint binary as a Python wheel, for pip, pipx and uv.

v2 builds its wheels with go-to-wheel, which compiles the Go code. v3, the Rust port, packages the binaries that
.github/workflows/release-v3.yaml builds, in the layout of go-to-wheel's wheels, so that an install of either works
the same way: the package `jactionlint` holds the binary in `jactionlint/bin` and the console script `jactionlint`
runs it.

USAGE: binary-to-wheel.py --version 3.0.0-alpha.1 --platform linux_amd64 --binary path/to/jactionlint \
           --readme README.md --out-dir dist

It needs nothing but the standard library of Python 3.10.
"""

import argparse
import base64
import hashlib
import io
import os
import re
import sys
import zipfile

# The platforms of the wheels of v2, by the name of the archive of the release (os_arch), and their wheel tags. The
# Linux binaries are static (musl), so manylinux_2_17 is as low as pip goes for v2's tags. Rust's minimum macOS is
# 10.12 for x86_64 and 11.0 for arm64.
PLATFORMS = {
    "linux_amd64": "manylinux_2_17_x86_64",
    "linux_arm64": "manylinux_2_17_aarch64",
    "darwin_amd64": "macosx_10_12_x86_64",
    "darwin_arm64": "macosx_11_0_arm64",
    "windows_amd64": "win_amd64",
    "windows_arm64": "win_arm64",
}

SUMMARY = "Static checker for GitHub Actions workflow files"
URL = "https://github.com/jdx/jactionlint"

INIT_PY = '''"""The jactionlint binary packaged as a Python wheel."""

import os
import stat
import subprocess
import sys

__version__ = "{version}"


def get_binary_path():
    """Return the path to the bundled binary."""
    binary = os.path.join(os.path.dirname(__file__), "bin", "{exe}")

    # Ensure binary is executable on Unix
    if sys.platform != "win32":
        current_mode = os.stat(binary).st_mode
        if not (current_mode & stat.S_IXUSR):
            os.chmod(binary, current_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)

    return binary


def main():
    """Execute the bundled binary."""
    binary = get_binary_path()

    if sys.platform == "win32":
        # On Windows, use subprocess to properly handle signals
        sys.exit(subprocess.call([binary] + sys.argv[1:]))
    else:
        # On Unix, exec replaces the process
        os.execvp(binary, [binary] + sys.argv[1:])
'''

MAIN_PY = "from . import main\nmain()\n"


def pep440(version: str) -> str:
    """The PEP 440 form of a SemVer version: 3.0.0-alpha.1 is 3.0.0a1, -beta.N bN and -rc.N rcN."""
    m = re.fullmatch(r"(\d+\.\d+\.\d+)(?:-(alpha|beta|rc)\.(\d+))?", version)
    if not m:
        raise SystemExit(f"version {version!r} is neither X.Y.Z nor X.Y.Z-alpha.N, -beta.N or -rc.N")
    release, pre, n = m.groups()
    if pre is None:
        return release
    return release + {"alpha": "a", "beta": "b", "rc": "rc"}[pre] + n


def record_hash(data: bytes) -> str:
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode()
    return f"sha256={digest}"


def build(version: str, platform: str, binary: str, readme: str, out_dir: str) -> str:
    tag = PLATFORMS[platform]
    pyversion = pep440(version)
    exe = "jactionlint.exe" if platform.startswith("windows_") else "jactionlint"
    dist_info = f"jactionlint-{pyversion}.dist-info"
    with open(binary, "rb") as f:
        binary_data = f.read()
    with open(readme, encoding="utf-8") as f:
        description = f.read()

    metadata = (
        "Metadata-Version: 2.1\n"
        "Name: jactionlint\n"
        f"Version: {pyversion}\n"
        f"Summary: {SUMMARY}\n"
        "License: MIT\n"
        f"Home-page: {URL}\n"
        "Requires-Python: >=3.10\n"
        "Description-Content-Type: text/markdown\n"
        "\n"
        f"{description}"
    )
    wheel = (
        "Wheel-Version: 1.0\n"
        "Generator: jactionlint scripts/binary-to-wheel.py\n"
        "Root-Is-Purelib: false\n"
        f"Tag: py3-none-{tag}\n"
    )
    files = [
        ("jactionlint/__init__.py", INIT_PY.format(version=pyversion, exe=exe).encode(), 0o644),
        ("jactionlint/__main__.py", MAIN_PY.encode(), 0o644),
        (f"jactionlint/bin/{exe}", binary_data, 0o755),
        (f"{dist_info}/METADATA", metadata.encode(), 0o644),
        (f"{dist_info}/WHEEL", wheel.encode(), 0o644),
        (f"{dist_info}/entry_points.txt", b"[console_scripts]\njactionlint = jactionlint:main\n", 0o644),
    ]
    record = io.StringIO()
    for name, data, _ in files:
        record.write(f"{name},{record_hash(data)},{len(data)}\n")
    record.write(f"{dist_info}/RECORD,,\n")
    files.append((f"{dist_info}/RECORD", record.getvalue().encode(), 0o644))

    os.makedirs(out_dir, exist_ok=True)
    path = os.path.join(out_dir, f"jactionlint-{pyversion}-py3-none-{tag}.whl")
    with zipfile.ZipFile(path, "w", compression=zipfile.ZIP_DEFLATED) as z:
        for name, data, mode in files:
            # A fixed date makes the wheel depend only on its files
            info = zipfile.ZipInfo(name, date_time=(1980, 1, 1, 0, 0, 0))
            info.external_attr = (0o100000 | mode) << 16
            info.compress_type = zipfile.ZIP_DEFLATED
            z.writestr(info, data)
    return path


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--version", required=True, help="the version of the release, such as 3.0.0-alpha.1")
    p.add_argument("--platform", required=True, choices=sorted(PLATFORMS), help="os_arch, as in the archive names")
    p.add_argument("--binary", required=True, help="the jactionlint executable for the platform")
    p.add_argument("--readme", required=True, help="the long description of the package (README.md)")
    p.add_argument("--out-dir", required=True, help="the directory to write the wheel into")
    a = p.parse_args()
    print(build(a.version, a.platform, a.binary, a.readme, a.out_dir))


if __name__ == "__main__":
    sys.exit(main())
