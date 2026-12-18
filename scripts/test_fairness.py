"""Bounded local fairness smoke. One 32 MiB slot. No agent or service required."""
import json
from pathlib import Path
import subprocess as sp
import tempfile
import time

from test_origin import CLI, daemon
from test_duplicates import wait


def exercise(home, passes, age, expected):
    env = dict(PATH="/usr/bin:/bin", HOME=str(home), PUFFKIP_NO_PROCESS_SCAN="1")
    order = home / "order"
    release = home / "release"
    clients = []

    def ask(*args, optional=False):
        result = sp.run([CLI, *args, "--json"], env=env, cwd=home, capture_output=True, timeout=5)
        if optional and result.returncode:
            return None
        assert result.returncode == 0, (args, result.stderr)
        return json.loads(result.stdout)

    def why(name):
        response = ask("why", name, optional=True)
        if response:
            return response["result"].get("Job")

    def start(name):
        child = sp.Popen([CLI, "run", "--id", name, "--mib", "32", "--", "/bin/sh", "-c",
                          """echo "$LABEL" >> order
i=0
while [ ! -f release ]; do
  i=$((i+1))
  [ "$i" -lt 400 ] || exit 99
  sleep .1
done"""], cwd=home, env=env | dict(PUFFKIP_AGENT="codex", LABEL=name,
                                     PUFFKIP_SESSION="example-" + name[0]))
        clients.append(child)
        if len(clients) == 1:
            wait(order.exists)
        else:
            assert wait(lambda: why(name))["job"]["phase"] == "Queued"

    if passes is not None:
        ask("policy", "set", "--adaptive", "--fair", "--max-passes", str(passes),
            "--aging-seconds", str(age), "--yes")
        ask("policy", "set", "--max-active", "3", "--yes")
        ask("policy", "set", "--serial", "--yes")
    with daemon(CLI, env, home):
        try:
            policy = ask("policy", "show", "--live")["values"]["policy"]
            if passes is not None:
                assert policy["fairness"] == {"max_passes": passes, "aging_seconds": age}
            else:
                assert "fairness" not in policy
            for name in ("A1", "A2", "B1", "C1", "A3"):
                start(name)
            if age == 1 or passes == 0:
                def protected():
                    return why("A2")["decision"]["evidence"]["fairness"]["protected"]
                wait(protected, 5)
            release.touch()
            for proc in clients:
                assert proc.wait(timeout=15) == 0
            actual = order.read_text().splitlines()
            assert actual == expected.split(), actual
            print("passes", passes, "age", age, "order", *actual)
            if passes is not None:
                ask("policy", "set", "--no-fair", "--yes")
                assert "fairness" not in ask("policy", "show")
        finally:
            release.touch()
            for proc in clients:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=5)


if __name__ == "__main__":
    fifo = "A1 A2 B1 C1 A3"
    for case in [(None, None, fifo), (2, 60, "A1 B1 C1 A2 A3"), (0, 60, fifo), (2, 1, fifo)]:
        with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
            exercise(Path(tmp), *case)
