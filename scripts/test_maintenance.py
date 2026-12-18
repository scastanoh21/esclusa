"""Exercise native daemons in a private HOME with fake service managers and no network."""
from pathlib import Path
import json
import os
import shutil
import subprocess as sp
import sys
import tempfile
import threading
import time

sys.dont_write_bytecode = True
from test_install import artifact, ROOT


def exercise(home, target, legacy):
    home.mkdir(mode=0o700)
    bin_dir = home / "mock tools"
    bin_dir.mkdir()
    for name in "cat chmod cp grep gzip mkdir mktemp mv rm tar uname shasum sha256sum sleep".split():
        exe = shutil.which(name, path="/usr/bin:/bin")
        if exe:
            (bin_dir / name).symlink_to(exe)
    env = dict(PUFFKIP_NO_PROCESS_SCAN="1", HOME=str(home), PATH=str(bin_dir), TMPDIR=str(home))
    entry = home / ".local/bin/puffkip"
    pidfile = home / "pid"
    request = home / "action"
    failed = home / "fail-start"
    trace = []
    for manager in ("launchctl", "systemctl"):
        script = bin_dir / manager
        script.write_text("""#!/bin/sh
set -eu
cd "$HOME"
case "$*" in
    'print '*|'--user show '*) if test -f armed; then echo ready > inspected; fi ;;
esac
case "$*" in
    *io.puffkip.sched*) exit 0 ;;
    'print '*)
        if test -f pid; then
          echo 'state = running'
          echo "pid = $(cat pid)"
        else
          echo 'Could not find service' >&2
          exit 113
        fi
        exit 0 ;;
    '--user show '*) if test -f pid; then cat pid; else echo 0; fi; exit 0 ;;
    'bootstrap '*|'--user start '*)
        if test -f fail-start; then rm fail-start; exit 31; fi
        echo start > pending ;;
    'bootout '*|'--user stop '*) echo stop > pending ;;
    *) exit 0 ;;
esac
mv pending action
while test -e action; do sleep .02; done
""")
        script.chmod(0o700)

    def cli(*args, ok=True):
        result = sp.run([entry, *args], env=env, cwd=home, capture_output=True, text=True, timeout=30)
        assert (result.returncode == 0) == ok, (args, result.stderr, result.stdout)
        return result.stdout if ok else result.stderr

    def status():
        obj = json.loads(cli("status", "--json"))
        return obj["host"], obj["result"]["Status"]["draining"]

    curl = bin_dir / "curl"
    curl.write_text("""#!/bin/sh
echo checked >> "$HOME/lookups"
echo '{"tag_name":"v9.0.0","draft":false,"prerelease":false}'
""")
    curl.chmod(0o700)
    stop = threading.Event()
    errors = []

    def manage():
        daemon = None
        try:
            while not stop.wait(.01):
                if not request.exists():
                    continue
                action = request.read_text().strip()
                trace.append(action)
                if action == "start":
                    assert daemon is None
                    daemon = sp.Popen([entry, "daemon"], env=env, cwd=home, stdin=sp.DEVNULL)
                    pidfile.write_text(str(daemon.pid))
                    for _ in range(150):
                        assert daemon.poll() is None
                        if sp.run([entry, "status"], cwd=home, env=env, capture_output=True, timeout=4).returncode == 0:
                            break
                        time.sleep(.02)
                    else:
                        raise AssertionError("private daemon did not start")
                else:
                    assert action == "stop" and daemon is not None
                    daemon.terminate()
                    daemon.wait(timeout=4)
                    daemon = None
                    pidfile.unlink()
                request.unlink()
        except BaseException as exc:
            errors.append(exc)
        finally:
            if daemon is not None and daemon.poll() is None:
                daemon.terminate()
                daemon.wait(timeout=5)

    first = artifact(home, ROOT / "target/debug/puffkip", target)
    second = artifact(bin_dir, ROOT / "target/release/puffkip", target)
    install = ["/bin/sh", ROOT / "install.sh", "--from"]
    if legacy:
        old = artifact(home, Path(legacy).resolve(), target)
        sp.run([*install, old], env=env, check=True, stdout=sp.DEVNULL)
    sp.run([*install, first], env=env, check=True, stdout=sp.DEVNULL)
    original = entry.resolve()
    thread = threading.Thread(target=manage)
    thread.start()
    try:
        cli("service", "start")
        host, drained = status()
        assert not drained
        if legacy:
            cli("updates", "enable", "--mode", "notify", "--yes")
            cli("rollback", ok=False)
            assert trace == ["start"] and status() == (host, False)
            cli("updates", "disable", "--yes")
            cli("rollback", ok=False)
            cli("drain")
            cli("service", "stop")
            cli("db", "export-legacy", "--yes")
            cli("rollback")
            cli("service", "start")
            cli("resume")
            assert "0.5.0" in cli("--version") and status() == (host, False)
            print("Stopped JSON rollback restored open admission after disabling timer")
            return
        # A previous-version fixture must be rejected before drain or stop.
        previous = original.parent / "previous"
        old = original.with_name("puffkip-0.10.0-" + original.name.split("-")[-1])
        shutil.copy2(original, old)
        previous.symlink_to(old)
        cli("policy", "set", "--serial", "--fair", "--yes")
        policy = home / ".puffkip/policy.json"
        saved = policy.read_bytes()
        original_pid = pidfile.read_text()
        assert "--no-fair" in cli("rollback", ok=False)
        assert trace == ["start"] and status() == (host, False)
        assert entry.resolve() == original and previous.resolve() == old
        assert pidfile.read_text() == original_pid and policy.read_bytes() == saved
        cli("policy", "set", "--no-fair", "--yes")
        previous.unlink()
        old.unlink()
        cli("__scheduled", "apply", ok=False)
        cli("updates", "enable", "--mode", "notify", "--dry-run")
        cli("updates", "enable", "--mode", "notify", "--yes")
        assert json.loads(cli("updates", "status", "--json"))["mode"] == "notify"
        cli("__scheduled", "apply", ok=False)
        assert not (home / "lookups").exists()
        cli("__scheduled", "notify")
        assert "9.0.0 available" in cli("doctor")
        cli("updates", "disable", "--yes")
        assert not (home / ".puffkip/update-notice.json").exists()
        cli("updates", "enable", "--mode", "apply", "--yes")
        update = ["update", "--from", second]
        correct = pidfile.read_text()
        pidfile.write_text(str(os.getpid()))
        cli(*update, ok=False)
        pidfile.write_text(correct)
        assert trace == ["start"] and status() == (host, False)
        # A failed start must restore the original binary, service and drain.
        failed.touch()
        cli(*update, ok=False)
        assert entry.resolve() == original and status() == (host, False) and trace == ["start", "stop", "start"], trace
        cli("drain")
        cli(*update)
        assert entry.resolve() != original and status() == (host, True)
        cli("rollback")
        assert entry.resolve() == original and status() == (host, True)
        cli("resume")
        job = sp.Popen([entry, "run", "--mib", "32", "--", "/bin/sh", "-c",
                        "echo started > running; n=0; while [ ! -f release ]; do "
                        "n=$((n+1)); [ $n -le 1800 ] || exit 98; sleep .05; done; "
                        "echo done > completed"], cwd=home, env=env)
        waiting = None
        release = home / "release"
        try:
            for _ in range(250):
                if (home / "running").exists():
                    break
                time.sleep(.05)
            assert (home / "running").exists()
            before = list(trace)
            assert "Skipped" in cli("__scheduled", "apply")
            assert (home / "lookups").read_text().splitlines() == ["checked"]
            assert "queue still busy" in cli(*update, "--wait-seconds", "0", ok=False)
            assert trace == before and status() == (host, False)
            assert entry.resolve() == original and job.poll() is None
            (home / "armed").touch()
            waiting = sp.Popen([entry, *update, "--wait-seconds", "12"],
                               cwd=home, env=env, stdout=sp.PIPE, stderr=sp.PIPE, text=True)
            deadline = time.monotonic() + 25
            while not (home / "inspected").exists():
                assert time.monotonic() < deadline and waiting.poll() is None
                assert entry.resolve() == original and job.poll() is None and trace == before
                time.sleep(.05)
            assert entry.resolve() == original and trace == before and job.poll() is None
            release.touch()
            out, err = waiting.communicate(timeout=25)
            assert waiting.returncode == 0 and entry.resolve() != original, (out, err)
            assert job.wait(timeout=4) == 0 and (home / "completed").exists()
            assert status() == (host, False) and trace == before + ["stop", "start"]
        finally:
            release.touch(exist_ok=True)
            if waiting is not None and waiting.poll() is None:
                waiting.communicate(timeout=30)
            if job.poll() is None:
                job.wait(timeout=10)
        cli("updates", "disable", "--yes")
        print("Managed PID guard, start failure rollback, drain preservation and bounded wait passed")
    finally:
        stop.set()
        thread.join(10)
        assert not thread.is_alive() and not errors, errors


if __name__ == "__main__":
    native = sp.check_output(["rustc", "-vV"], text=True)
    target = next(line.split()[1] for line in native.splitlines() if line.startswith("host: "))
    with tempfile.TemporaryDirectory(dir="/tmp") as directory:
        exercise(Path(directory).resolve() / "home with spaces & files", target,
                 sys.argv[1] if len(sys.argv) > 1 else None)
