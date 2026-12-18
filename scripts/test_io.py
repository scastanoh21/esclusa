"""Native interval smoke using one short job in a temporary state directory."""
import json
from pathlib import Path
import statistics
import subprocess as sp
import sys
import tempfile
import time
from test_origin import CLI, daemon

WORK = """
import os, time
with open('fixture','w+b', buffering=0) as f:
    for i in range(90):
        f.seek(0)
        f.write(b'x'*16384)
        os.fsync(f.fileno())
        f.seek(0)
        assert len(f.read(16384))==16384
        if os.path.exists('done'):
            break
        time.sleep(.1)
"""


def check(home):
    env = dict(PATH="/usr/bin:/bin", HOME=str(home), PUFFKIP_SESSION="synthetic-io",
               PUFFKIP_AGENT="codex")
    expected = "proc_logical" if sys.platform.startswith("linux") else "rusage_disk"
    samples = {}
    with daemon(CLI, env, home):
        job = sp.Popen([CLI, "run", "--mib", "48", "--", sys.executable, "-c", WORK],
                       cwd=home, env=env)
        try:
            until = time.monotonic() + 18
            while time.monotonic() < until and job.poll() is None:
                time.sleep(.28)
                doc = json.loads(sp.check_output([CLI, "status", "--group-by", "session", "--json"],
                                                 cwd=home, env=env, timeout=5))
                if not doc["groups"] or not doc["groups"][0]["running"]:
                    continue
                io = doc["groups"][0]["io"]
                assert io == doc["jobs"][0]["io"], doc
                if io["coverage"] == "unknown":
                    assert io["read_bytes"] is None and io["write_bytes"] is None
                    continue
                assert io["coverage"] == "complete" and io["members"] == 1, io
                assert io["source"] == expected and io["unit"] == "bytes"
                assert 0 < io["interval_ms"] <= 2000 and io["scan_us"] > 0
                assert min(io["read_bytes"], io["write_bytes"]) >= 0
                samples[io["sample"]] = io
                if len(samples) >= 5:
                    break
            assert len(samples) >= 3, samples
            if expected == "proc_logical":
                assert any(min(v["read_bytes"], v["write_bytes"]) > 0 for v in samples.values())
            (home/"done").touch()
            assert job.wait(timeout=5) == 0
        finally:
            (home/"done").touch()
            if job.poll() is None:
                job.terminate()
                job.wait(timeout=5)
    times = [v["scan_us"] for v in samples.values()]
    print(expected, "intervals", len(times), "scan median/max us", statistics.median(times),
          max(times), "missed", max(v["missed_intervals"] for v in samples.values()),
          "max write B", max(v["write_bytes"] for v in samples.values()))


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        check(Path(tmp))
