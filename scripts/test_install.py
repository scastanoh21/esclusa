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
    name = f"puffkip-{version}-{target}"
    path = directory / (name + ".tar.gz")
    data = pack(name, {"bin/puffkip": binary.read_bytes()})
    path.write_bytes(data)
    Path(str(path) + ".sha256").write_text(f"{hashlib.sha256(data).hexdigest()}  {path.name}\n")
    return path


def test(home):
    native = subprocess.check_output(["rustc", "-vV"], text=True)
    target = next(s.split()[1] for s in native.splitlines() if s.startswith("host: "))
    home.mkdir(mode=0o700)
    state = home / ".puffkip"
    state.mkdir(mode=0o700)
    marker = state / "keep"
    marker.write_text("fixture")
    shim = home / "shims"
    shim.mkdir()
    env = {"HOME": str(home), "PATH": f"{shim}:/usr/bin:/bin", "TMPDIR": str(home),
           "PUFFKIP_HOME": str(state), "GH_TOKEN": "fixture-must-never-be-printed"}
    entry = home / ".local/bin/puffkip"
    installer = ["/bin/sh", ROOT / "install.sh"]

    def invoke(*args, ok=True):
        result = subprocess.run(args, cwd=home, env=env, stdin=subprocess.DEVNULL,
                                capture_output=True, timeout=25, text=True)
        assert env["GH_TOKEN"] not in result.stdout + result.stderr
        assert (result.returncode == 0) == ok, (args, result.stderr, result.stdout)
        return result.stdout

    first = artifact(home, ROOT / "target/debug/puffkip", target)
    second = artifact(shim, ROOT / "target/release/puffkip", target)
    gh = shim / "gh"
    gh.write_text("#!/bin/sh\nexit 97\n")
    gh.chmod(0o700)
    # Fail before touching new directories or invoking a real service manager.
    old = home / ".esclusa"
    old.mkdir(mode=0o700)
    history = old / "state.json"
    history.write_text("untouched")
    pristine = home / "other-runtime"
    env["PUFFKIP_HOME"] = str(pristine)
    invoke(*installer, "--from", second, ok=False)
    assert not entry.is_symlink() and not (home / ".local").exists()
    cli = ROOT / "target/debug/puffkip"
    env["PATH"] = str(shim)
    for args in (["daemon"], ["service", "start"], ["service", "restart"],
                 ["init", "--non-interactive", "--yes", "--skill"], ["doctor"]):
        invoke(cli, *args, ok=False)
    assert not pristine.exists() and history.read_text() == "untouched"
    assert not (home / ".agents").exists()
    old.rename(home / "retained-backup")
    env["ESCLUSA_HOME"] = str(home / "retained-backup")
    invoke(cli, "daemon", ok=False)
    del env["ESCLUSA_HOME"]
    env["PUFFKIP_HOME"] = str(old)
    invoke(cli, "daemon", ok=False)
    assert not old.exists()
    env["PUFFKIP_HOME"] = str(pristine)
    for filename in ["Library/LaunchAgents/io.esclusa.daemon.plist",
                     ".config/systemd/user/io.esclusa.daemon.service",
                     ".config/systemd/user/default.target.wants/io.esclusa.daemon.service"]:
        link = home / filename
        link.parent.mkdir(parents=True, exist_ok=True)
        link.symlink_to(home / "missing")
        invoke(cli, "daemon", ok=False)
        assert not pristine.exists() and link.is_symlink()
        link.unlink()
    env["PUFFKIP_HOME"] = str(state)
    env["PATH"] = f"{shim}:/usr/bin:/bin"
    invoke(*installer, "--from", first)
    assert json.loads(invoke(entry, "doctor", "--json"))["daemon"] == "offline"
    original = entry.resolve(strict=True)
    assert original.read_bytes() == (ROOT / "target/debug/puffkip").read_bytes()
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
    agy = home / ".gemini/config/mcp_config.json"
    agy.parent.mkdir(parents=True)
    agy.write_text('{"other":42}')
    invoke(entry, "integrations", "enable", "agy", "--host", "a" * 32, "--yes")
    invoke(entry, "integrations", "enable", "pi", "--host", "a" * 32, "--yes")
    invoke(entry, "shims", "enable", "--yes")
    managed = home / ".agents/skills/puffkip/SKILL.md"
    content = managed.read_bytes()
    managed.write_text("customized")
    invoke(entry, "update", "--from", second, ok=False)
    assert managed.read_text() == "customized" and entry.resolve() == original
    managed.unlink()
    invoke(entry, "update", "--from", second)
    assert managed.read_bytes() == content
    assert (home / ".local/share/puffkip/shims/tsc").resolve() == entry.resolve()
    assert json.loads((home / ".pi/agent/mcp.json").read_text())["mcpServers"]["puffkip"]["command"] == str(entry)
    updated = entry.resolve(strict=True)
    assert updated != original
    invoke(entry, "rollback")
    assert entry.resolve(strict=True) == original
    invoke(entry, "rollback")
    assert entry.resolve(strict=True) == updated
    invoke(entry, "integrations", "disable", "pi", "--yes")
    # Antigravity still owns a reference to the shared skill.
    assert managed.read_bytes() == content
    assert "puffkip" in json.loads(agy.read_text())["mcpServers"]
    invoke(entry, "integrations", "disable", "agy", "--yes")
    assert not managed.exists()
    assert json.loads(agy.read_text()).get("other") == 42
    assert "puffkip" not in json.loads(agy.read_text()).get("mcpServers", {})
    # A previous binary modified after installation is never activated.
    original.write_bytes(b"changed")
    invoke(entry, "rollback", ok=False)
    assert entry.resolve(strict=True) == updated
    original.write_bytes((ROOT / "target/debug/puffkip").read_bytes())
    # Fake gh implements both a release and a run in the native artifact layout.
    env["FIXTURE"] = str(artifact(shim, ROOT / "target/release/puffkip",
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
    assert rc.read_text().count(">>> puffkip shell") == 1
    skill = home / ".agents/skills/puffkip/SKILL.md"
    assert "name: puffkip" in skill.read_text()
    config = home / ".config/puffkip"
    assert "command puffkip adapt cargo" in (config / "adapters.zsh").read_text()
    assert json.loads((config / "mcp.json").read_text())["mcpServers"] == {
        "puffkip": {"command": "puffkip", "args": ["mcp", "--host", "a" * 32]}
    }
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
    assert definition.name in {"io.puffkip.daemon.plist", "io.puffkip.daemon.service"}
    assert "PUFFKIP_HOME" in definition.read_text()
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
    assert json.loads(agy.read_text()).get("other") == 42
    assert "puffkip" not in json.loads(agy.read_text()).get("mcpServers", {})
    assert not entry.is_symlink() and not updated.exists() and not original.exists()
    assert marker.read_text() == "fixture" and skill.read_text() == "edited"
    assert not (home / ".local/share/puffkip/shims/tsc").is_symlink()
    assert not (state / "integrations.json").exists()
    assert rc.read_text() == "export EXAMPLE=yes\n"
    entry.symlink_to(marker)
    invoke(*installer, "--from", second, ok=False)
    assert entry.resolve(strict=True) == marker.resolve(strict=True) and marker.read_text() == "fixture"
    print("Offline update, rollback, legacy guards, download fixtures and safe uninstall passed")


if __name__ == "__main__":
    # Keep the Unix socket path below macOS SUN_LEN even with a long runner TMPDIR.
    with tempfile.TemporaryDirectory(dir="/tmp") as directory:
        test(Path(directory) / "home with spaces & punctuation")
