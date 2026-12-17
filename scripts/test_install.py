"""Offline distribution acceptance. Uses only synthetic homes, archives and gh."""
import fcntl
import hashlib
import json
from pathlib import Path
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
from package import ROOT, pack


def artifact(directory, binary, target):
    version = subprocess.check_output([binary, "--version"], text=True).split()[1]
    name = f"esclusa-{version}-{target}"
    path = directory / (name + ".tar.gz")
    data = pack(name, {"bin/esclusa": binary.read_bytes()})
    path.write_bytes(data)
    Path(str(path) + ".sha256").write_text(f"{hashlib.sha256(data).hexdigest()}  {path.name}\n")
    return path


def test(home):
    native = subprocess.check_output(["rustc", "-vV"], text=True)
    target = next(s.split()[1] for s in native.splitlines() if s.startswith("host: "))
    home.mkdir(mode=0o700)
    state = home / ".esclusa"
    state.mkdir(mode=0o700)
    marker = state / "keep"
    marker.write_text("fixture")
    shim = home / "shims"
    shim.mkdir()
    env = {"HOME": str(home), "PATH": f"{shim}:/usr/bin:/bin", "TMPDIR": str(home),
           "ESCLUSA_HOME": str(state), "GH_TOKEN": "fixture-must-never-be-printed"}
    entry = home / ".local/bin/esclusa"
    installer = ["/bin/sh", ROOT / "install.sh"]

    def invoke(*args, ok=True):
        result = subprocess.run(args, cwd=home, env=env, stdin=subprocess.DEVNULL,
                                capture_output=True, timeout=25, text=True)
        assert env["GH_TOKEN"] not in result.stdout + result.stderr
        assert (result.returncode == 0) == ok, (args, result.stderr, result.stdout)
        return result.stdout

    first = artifact(home, ROOT / "target/debug/esclusa", target)
    second = artifact(shim, ROOT / "target/release/esclusa", target)
    gh = shim / "gh"
    gh.write_text("#!/bin/sh\nexit 97\n")
    gh.chmod(0o700)
    invoke(*installer, "--from", first)
    assert json.loads(invoke(entry, "doctor", "--json"))["daemon"] == "offline"
    original = entry.resolve(strict=True)
    assert original.read_bytes() == (ROOT / "target/debug/esclusa").read_bytes()
    # Corruption, incompatible platforms and untrusted links must fail closed.
    with first.open("ab") as stream:
        stream.write(b"corruption")
    invoke(entry, "update", "--from", first, ok=False)
    assert entry.resolve(strict=True) == original
    with (state / "lock").open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        invoke(entry, "update", "--from", second, ok=False)
        invoke(entry, "uninstall", "--yes", ok=False)
    assert entry.resolve(strict=True) == original
    invoke(entry, "update", "--from", second)
    updated = entry.resolve(strict=True)
    assert updated != original
    invoke(entry, "rollback")
    assert entry.resolve(strict=True) == original
    invoke(entry, "rollback")
    assert entry.resolve(strict=True) == updated
    # A previous binary modified after installation is never activated.
    original.write_bytes(b"changed")
    invoke(entry, "rollback", ok=False)
    assert entry.resolve(strict=True) == updated
    original.write_bytes((ROOT / "target/debug/esclusa").read_bytes())
    # Fake gh implements both a release and a run in the native artifact layout.
    env["FIXTURE"] = str(artifact(shim, ROOT / "target/release/esclusa",
                                  target.replace("-gnu", "-musl")))
    env["FIXTURE_TAG"] = "v" + invoke(entry, "--version").split()[1]
    gh.write_text("""#!/bin/sh
set -eu
echo "$GH_TOKEN" >&2
case "$1 $2" in
  'release view') echo "$FIXTURE_TAG"; exit 0 ;;
  'release download') test "$3" = "$FIXTURE_TAG" ;;
  'run download') test "$3" = 123 ;;
  *) exit 98 ;;
esac
while [ "$1" != -D ]; do shift; done
cp "$FIXTURE" "$FIXTURE.sha256" "$2/"
""")
    invoke(entry, "update", "--repo", "sample/project")
    invoke(entry, "update", "--repo", "sample/project", "--run", "123")
    invoke(entry, "update", "--repo", "sample/project", "--run", "456", ok=False)
    rc = home / ".zshrc"
    rc.write_text("export EXAMPLE=yes\n")
    setup = [entry, "init", "--shell", "zsh", "--skill", "--mcp", "--host", "a" * 32,
             "--non-interactive"]
    invoke(*setup)
    assert rc.read_text() == "export EXAMPLE=yes\n"
    invoke(*setup, "--yes")
    invoke(*setup, "--yes")
    assert rc.read_text().count(">>> esclusa shell") == 1
    skill = home / ".agents/skills/esclusa/SKILL.md"
    skill.write_text("edited")
    # Restrict manager lookups to an isolated PATH. No launchctl or systemctl
    # command on the host is reachable even on a failed assertion.
    saved_path = env["PATH"]
    env["PATH"] = str(shim)
    for manager in ("launchctl", "systemctl"):
        fake = shim / manager
        fake.write_text("""#!/bin/sh
echo "$*" >> "$HOME/commands"
case "$*" in
  'print '*) echo 'state = running' ;;
  '--user is-active '*) echo active ;;
esac
""")
        fake.chmod(0o700)
    log = home / "commands"
    plan = json.loads(invoke(entry, "service", "start", "--dry-run", "--json"))
    definition = Path(plan["definition"])
    assert not definition.exists() and not log.exists()
    invoke(entry, "service", "start")
    assert definition.exists() and log.exists()
    assert json.loads(invoke(entry, "service", "status", "--json"))["running"]
    invoke(entry, "service", "restart")
    invoke(entry, "service", "stop")
    invoke(entry, "uninstall", "--yes", ok=False)
    invoke(entry, "service", "remove")
    assert not definition.exists()
    env["PATH"] = saved_path
    invoke(entry, "uninstall")
    assert entry.exists()
    invoke(entry, "uninstall", "--yes")
    assert not entry.is_symlink() and not updated.exists() and not original.exists()
    assert marker.read_text() == "fixture" and skill.read_text() == "edited"
    assert rc.read_text() == "export EXAMPLE=yes\n"
    entry.symlink_to(marker)
    invoke(*installer, "--from", second, ok=False)
    assert entry.resolve(strict=True) == marker.resolve(strict=True) and marker.read_text() == "fixture"
    print("Offline update, rollback, private download fixtures and safe uninstall passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as directory:
        test(Path(directory) / "home with spaces & punctuation")
