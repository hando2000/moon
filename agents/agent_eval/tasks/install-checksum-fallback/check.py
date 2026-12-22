import hashlib
import io
import os
import pathlib
import platform
import subprocess
import tarfile
import tempfile

arch = "aarch64" if platform.machine() in ("aarch64", "arm64") else "x86_64"
asset = f"moon-linux-{arch}.tar.gz"
CURL = """#!/bin/sh
while [ $# -gt 0 ]; do
    case "$1" in
        -o) shift; output="$1" ;;
        http*) url="$1" ;;
    esac
    shift
done
[ -f "$RELEASE/${url##*/}" ] || exit 22
cp "$RELEASE/${url##*/}" "$output"
"""


def install(sums_name, matches):
    with tempfile.TemporaryDirectory() as folder:
        folder = pathlib.Path(folder)
        for name in ("home", "release", "bin", "temp"):
            (folder / name).mkdir()
        archive = folder / "release" / asset
        with tarfile.open(archive, "w:gz") as tar:
            for name in ("bin/moon", "share/applications/io.github.handonn2000.Moon.desktop"):
                content = b"Exec=moon"
                entry = tarfile.TarInfo("moon.app/" + name)
                entry.size = len(content)
                tar.addfile(entry, io.BytesIO(content))
        digest = hashlib.sha256(archive.read_bytes()).hexdigest() if matches else "0" * 64
        if sums_name:
            (folder / "release" / sums_name).write_text(f"{digest}  {asset}\n")
        for name, text in (("curl", CURL), ("uname", f"#!/bin/sh\n[ $1 = -m ] && echo {arch} || echo Linux\n")):
            (folder / "bin" / name).write_text(text)
            (folder / "bin" / name).chmod(0o755)
        environment = {
            "PATH": f"{folder}/bin:/usr/bin:/bin",
            "HOME": str(folder / "home"),
            "TMPDIR": str(folder / "temp"),
            "RELEASE": str(folder / "release"),
            "MOON_VERSION": "0.2.0",
        }
        process = subprocess.run(["sh", "script/install.sh"], env=environment, capture_output=True, text=True)
        installed = (folder / "home/.local/moon.app/bin/moon").exists()
        return process.returncode == 0 and installed, installed, process.stdout + process.stderr


for sums_name in ("SHA256SUMS.txt", f"SHA256SUMS-linux-{arch}.txt"):
    succeeded, _, output = install(sums_name, True)
    assert succeeded, output
    _, installed, output = install(sums_name, False)
    assert not installed, f"{sums_name} is not checked: {output}"
