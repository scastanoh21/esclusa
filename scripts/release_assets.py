"""Verify the three independent downloads before staging eight release files."""
import hashlib
from pathlib import Path
import re
import sys
import tarfile

TARGETS = ("aarch64-apple-darwin", "x86_64-unknown-linux-musl", "aarch64-unknown-linux-musl")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def check_version(version, installer, ref=None):
    require(re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version), "expected X.Y.Z")
    pins = re.findall(rb"^[ \t]*PUFFKIP_VERSION=(.*)$", installer, re.M)
    require(pins == [version.encode()], "install.sh pin must equal Cargo version")
    if ref is not None:
        require(ref == f"refs/tags/v{version}", "release requires matching version tag")


def names(path):
    entries = list(path.iterdir())
    require(not any(p.is_symlink() for p in entries), "unexpected symlink")
    return {p.name for p in entries}


def stage(downloads, output, version, installer, ref):
    check_version(version, installer, ref)
    require(names(downloads) == {"puffkip-" + t for t in TARGETS}, "unexpected artifact set")
    assets = {}
    for target in TARGETS:
        folder = downloads / ("puffkip-" + target)
        stem = f"puffkip-{version}-{target}"
        archive = stem + ".tar.gz"
        files = ("install.sh", archive)
        require(names(folder) == set(files) | {f + ".sha256" for f in files},
                f"unexpected assets for {target}")
        for name in files:
            path = folder / name
            digest = folder / (name + ".sha256")
            require(path.is_file() and digest.is_file(), "expected regular assets")
            data = path.read_bytes()
            line = f"{hashlib.sha256(data).hexdigest()}  {name}\n".encode()
            require(digest.read_bytes() == line, f"invalid checksum for {name}")
            if name == "install.sh":
                require(data == installer, "installer differs from tagged checkout")
            assets[name] = data
            assets[digest.name] = line
        with tarfile.open(folder / archive, "r:gz") as tar:
            paths = tar.getnames()
            require(len(paths) == len(set(paths)) and
                    all(m.isfile() and m.name.startswith(stem + "/") and
                        ".." not in Path(m.name).parts for m in tar), "invalid archive layout")
            binary = tar.getmember(stem + "/bin/puffkip")
            require(binary.size > 0 and binary.mode == 0o755, "invalid binary")
    output.mkdir()
    for name, data in assets.items():
        (output / name).write_bytes(data)


if __name__ == "__main__":
    import json
    import subprocess
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--locked", "--no-deps", "--format-version", "1"]
    ))
    version = next(p["version"] for p in metadata["packages"] if p["name"] == "puffkip")
    stage(Path("downloads"), Path("assets-out"), version, Path("install.sh").read_bytes(),
          sys.argv[1])
