"""Optional native advisory smoke. Needs one 32 MiB slot. No real build tools."""
import json
from pathlib import Path
import subprocess as sp
import tempfile
import time
from test_origin import CLI, daemon


def wait(check, seconds=15):
    until = time.monotonic() + seconds
    while time.monotonic() < until:
        result = check()
        if result:
            return result
        time.sleep(.05)
    raise AssertionError("fixture deadline exceeded, check local pressure and admission")


def run(home, enabled):
    root = home / "example"
    (root / ".git").mkdir(parents=True)
    (root / ".git/HEAD").write_text("ref: refs/heads/example\n")
    tool = root / "pnpm"
    tool.write_text("""#!/bin/sh
echo "$MARK" >> order
i=0
while [ ! -f release ]; do
  i=$((i+1))
  [ "$i" -lt 600 ] || exit 99
  sleep .1
done
echo "$MARK"
exit "$RESULT"
""")
    tool.chmod(0o700)
    env = dict(PATH="/usr/bin:/bin", HOME=str(home), PUFFKIP_NO_PROCESS_SCAN="1")
    if not enabled:
        env["PUFFKIP_DUPLICATE_WARNINGS"] = "0"
    procs = []

    def start(name, status):
        procs.append(sp.Popen([CLI, "run", "--id", name, "--mib", "32", "--",
                               tool, "typecheck"], env=env | dict(MARK=name, RESULT=str(status)),
                              cwd=root, stdout=sp.PIPE, stderr=sp.PIPE, text=True))

    def queued():
        r = sp.run([CLI, "why", "second", "--json"], env=env, cwd=root,
                   capture_output=True, timeout=4)
        if r.returncode == 0:
            return json.loads(r.stdout)["result"]["Job"]["job"]

    with daemon(CLI, env, root):
        try:
            start("first", 7)
            wait((root / "order").exists)
            start("second", 9)
            job = wait(queued)
            assert job["phase"] == "Queued"
            assert job.get("duplicate_of") == (1 if enabled else None)
            (root / "release").touch()
            for proc, code, name in zip(procs, (7, 9), ("first", "second")):
                out, err = proc.communicate(timeout=20)
                assert proc.returncode == code and out.strip() == name, (proc.returncode, out, err)
                assert ("Possible duplicate of ticket #1" in err) == (enabled and name == "second")
            assert "duplicate_of" not in queued()
            assert b"duplicate_of" not in (home / ".puffkip/puffkip.db").read_bytes()
            assert (root / "order").read_text().splitlines() == ["first", "second"]
        finally:
            (root / "release").touch()
            for proc in procs:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=5)


if __name__ == "__main__":
    for enabled in (True, False):
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            run(Path(tmp), enabled)
    print("Both independent launches, FIFO, exact stdout and exit codes passed with warnings on and off")
