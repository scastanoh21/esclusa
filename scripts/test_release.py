"""Exercise release staging and curl | sh without GitHub, network or real HOME."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
from package import ROOT, pack
from release_assets import TARGETS, stage

SCRIPT = (ROOT / "install.sh").read_bytes()
BINARY = ROOT / "target/release/puffkip"
VERSION = subprocess.check_output([BINARY, "--version"], text=True).split()[1]
TAG = "refs/tags/v" + VERSION


def pair(directory, name, data):
    (directory / name).write_bytes(data)
    digest = hashlib.sha256(data).hexdigest()
    (directory / (name + ".sha256")).write_text(f"{digest}  {name}\n")


def staging(root):
    downloads = root / "downloads"
    output = root / "release"
    for target in TARGETS:
        folder = downloads / ("puffkip-" + target)
        folder.mkdir(parents=True)
        pair(folder, "install.sh", SCRIPT)
        base = f"puffkip-{VERSION}-{target}"
        pair(folder, base + ".tar.gz", pack(base, {"bin/puffkip": b"fixture"}))

    def reject(tag=TAG, version=VERSION):
        try:
            stage(downloads, output, version, SCRIPT, tag)
        except ValueError:
            assert not output.exists()
            return
        raise AssertionError("invalid release accepted")

    reject("refs/heads/main")
    reject("refs/tags/v8.8.8")
    reject("refs/tags/v8.8.8", "8.8.8")
    extra = folder / "unexpected.tar.gz"
    extra.touch()
    reject()
    extra.unlink()
    pair(folder, "install.sh", SCRIPT + b"# changed")
    reject()
    pair(folder, "install.sh", SCRIPT)
    sidecar = folder / (base + ".tar.gz.sha256")
    original = sidecar.read_bytes()
    sidecar.unlink()
    reject()
    sidecar.write_bytes(original + original)
    reject()
    sidecar.write_bytes(original)
    stage(downloads, output, VERSION, SCRIPT, TAG)
    assert len(list(output.iterdir())) == 8


def simulate(home):
    home.mkdir(mode=0o700)
    tools = home / "tools"
    tools.mkdir()
    # Only the fixture downloader is reachable, including on failure paths.
    # GNU tar delegates -z to gzip in both the download and offline paths.
    for tool in ("cat chmod cp grep gzip mkdir mktemp mv rm tar uname wc tr awk sed cut "
                 "basename dirname shasum sha256sum cmp head tail od printf").split():
        path = shutil.which(tool, path="/usr/bin:/bin")
        if path:
            (tools / tool).symlink_to(path)
    curl = tools / "curl"
    curl.write_text("""#!/bin/sh
set -eu
test "$1" = -q
printf '%s\\n' "$*" >> "$HOME/requests"
out=
url=
while [ "$#" -gt 0 ]; do
    case "$1" in
      -o|--output) out=$2; shift ;;
      https://*) url=$1 ;;
    esac
    shift
done
test -n "$out"
case "$url" in
  "$EXPECTED") cp "$HOME/archive" "$out" ;;
  "$EXPECTED.sha256") cp "$HOME/checksum" "$out" ;;
  *) exit 22 ;;
esac
""")
    curl.chmod(0o700)
    host = os.uname()
    target = TARGETS[0] if host.sysname == "Darwin" else (
        TARGETS[1] if host.machine == "x86_64" else TARGETS[2])
    base = f"puffkip-{VERSION}-{target}"
    name = base + ".tar.gz"
    url = f"https://github.com/scastanoh21/puffkip/releases/download/v{VERSION}/{name}"
    env = {"HOME": str(home), "PATH": str(tools), "TMPDIR": str(home), "EXPECTED": url}
    archive = pack(base, {"bin/puffkip": BINARY.read_bytes()})
    digest = hashlib.sha256(archive).hexdigest()
    line = f"{digest}  {name}\n"
    checksum = home / "checksum"
    checksum.write_text(line)
    (home / "archive").write_bytes(archive)
    entry = home / ".local/bin/puffkip"
    requests = home / "requests"

    def pipe(*args, body=SCRIPT):
        return subprocess.run(["/bin/sh", "-s", "--", *args], input=body,
                              capture_output=True, env=env, cwd=home, timeout=20)

    for cut in (len(SCRIPT) // 2, SCRIPT.rindex(b'main "$@"') + 4, len(SCRIPT.rstrip()) - 1):
        pipe(body=SCRIPT[:cut])
        assert not requests.exists() and not entry.is_symlink()
    assert pipe("--version", "../main").returncode and not requests.exists()
    assert pipe("--version", "8.8.8").returncode
    assert "/v8.8.8/" in requests.read_text() and not entry.is_symlink()
    for bad in ("0" * 64 + "  " + name + "\n", line.replace(name, "other"), line * 2, line + "\n"):
        checksum.write_text(bad)
        assert pipe().returncode and not entry.is_symlink()
    checksum.write_text(line)
    requests.unlink()
    result = pipe()
    assert result.returncode == 0, result.stderr
    assert b"PATH" in result.stdout and b"puffkip top --demo" in result.stdout
    assert entry.read_bytes() == BINARY.read_bytes()
    calls = requests.read_text().splitlines()
    assert len(calls) == 2 and all(url in c and c.count("=https") >= 2 for c in calls)
    assert pipe("--version", "v" + VERSION).returncode == 0
    subprocess.run([entry, "update", "--version", VERSION], env=env, cwd=home,
                   check=True, stdout=subprocess.DEVNULL, timeout=20)
    assert len(requests.read_text().splitlines()) == 4
    # Match the original bootstrap PATH. No curl, gh, wc, tr or cmp.
    for tool in tools.iterdir():
        if tool.name not in {"uname", "mktemp", "rm", "cp", "grep", "tar", "gzip", "chmod",
                             "shasum", "sha256sum", "cat"}:
            tool.unlink()
    local = home / name
    local.write_bytes(archive)
    (home / (name + ".sha256")).write_text(line)
    result = pipe("--from", str(local))
    assert result.returncode == 0, result.stderr
    assert len(requests.read_text().splitlines()) == 4


if __name__ == "__main__":
    # The installer can probe a Unix socket under the synthetic home.
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        staging(Path(tmp))
        simulate(Path(tmp) / "temporary home")
    print("Release gate, eight assets, anonymous curl, truncation and pin checks passed")
