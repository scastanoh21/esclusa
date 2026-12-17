"""Exercise SQLite cutover and retention inside an isolated disposable home."""
import json
import sqlite3
import subprocess as sp
import tempfile
import time
from contextlib import contextmanager, closing
from pathlib import Path

CLI = Path(__file__).resolve().parents[1] / "target/debug/puffkip"


def exercise(home):
    directory = home / "queue space"
    directory.mkdir(mode=0o700)
    env = dict(HOME=str(home), PUFFKIP_HOME=str(directory),
               PATH="/usr/bin:/bin", PUFFKIP_NO_PROCESS_SCAN="1")
    state = directory / "state.json"
    db = directory / "puffkip.db"
    host = "a" * 32

    def call(*args, ok=True, text=None):
        proc = sp.run([CLI, *args], env=env, cwd=home, capture_output=True,
                      input=text, text=True, timeout=8)
        assert (proc.returncode == 0) == ok, (args, proc.stderr)
        return proc.stdout

    @contextmanager
    def daemon():
        proc = sp.Popen([CLI, "daemon"], env=env, cwd=home)
        try:
            end = time.monotonic() + 10
            while proc.poll() is None and time.monotonic() < end:
                if (directory / "socket").exists():
                    try:
                        if json.loads(call("status", "--json"))["host"] == host:
                            yield_ready = True
                            break
                    except AssertionError:
                        pass
                time.sleep(.05)
            else:
                raise AssertionError("isolated daemon unavailable")
            assert yield_ready
            yield
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.wait(timeout=5)

    legacy = dict(version=1, host=host, draining=True, jobs=[], events=[])
    state.write_text(json.dumps(legacy))
    learning = directory / "learning.json"
    learning.write_text("invalid")
    call("daemon", ok=False)
    assert json.loads(state.read_text()) == legacy and not db.exists()
    learning.write_text(json.dumps(dict(mode="observe", history={"rows": {"lint": [
        dict(peak_bytes=1000, duration_ms=50, readings=4, complete=True, success=True)]}})))
    with daemon():
        call("db", "compact", ok=False)
        call("db", "export-legacy", "--yes", ok=False)
        assert db.stat().st_mode & 0o777 == 0o600
        assert json.loads(state.read_text())["version"] != 1
        assert "1000" in call("learning", "show", "lint", "--json")
        for cmd in ["stats", "incidents", "history"]:
            assert json.loads(call(cmd, "--since", "7d", "--json"))["host"] == host
    # Crash just after durable fence, before the final rename.
    db.rename(directory / "migration.next")
    with daemon():
        assert json.loads(call("status", "--json"))["result"]["Status"]["draining"]
    call("db", "compact")
    call("db", "export-legacy", "--yes")
    assert not db.exists() and json.loads(state.read_text()) == dict(json.loads(state.read_text()), **legacy)
    assert "1000" in learning.read_text()

    legacy["jobs"] = [dict(id="privateFixture" + str(t), ticket=t, bytes=2, phase={"Finished": 1})
                      for t in range(1, 4201)]
    legacy["events"] = [dict(seq=i+1, ticket=i//4+1, phase=phase)
                        for i, phase in enumerate(["Queued", "Running", "Uncertain", {"Finished": 1}] * 4200)]
    state.write_text(json.dumps(legacy))
    with daemon():
        with closing(sqlite3.connect(db)) as c:
            for table, cap in [("jobs", 4096), ("events", 16384), ("incidents", 2048)]:
                assert 0 < c.execute("SELECT COUNT(*) FROM " + table).fetchone()[0] <= cap
            seq = c.execute("SELECT min(seq) FROM events").fetchone()[0]
            assert seq > 2
        lines = [json.dumps({"jsonrpc": "2.0", "id": i, "method": "tools/call",
                             "params": {"name": "events", "arguments": {
                                 "host": host, "after": after, "limit": 1}}})
                 for i, after in enumerate([0, 1, seq])]
        result = call("mcp", "--host", host, text="\n".join(lines)+"\n")
        first, stale, current = map(json.loads, result.splitlines())
        assert json.loads(first["result"]["content"][0]["text"])["next"] == seq
        assert "after=0" in stale["error"]["message"]
        assert json.loads(current["result"]["content"][0]["text"])["next"] == seq+1
        assert "privateFixture" not in result + call("history", "--json")
    call("db", "export-legacy", "--yes", ok=False)
    with daemon():
        assert "4200" in call("why", "privateFixture4200", "--json")
    with closing(sqlite3.connect(db)) as c:
        c.execute("PRAGMA user_version=999")
    call("daemon", ok=False)
    db.write_bytes(b"corrupt")
    call("daemon", ok=False)
    assert db.read_bytes() == b"corrupt"
    print("Cutover, locks, recovery, bounded retention, cursors and corruption passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(dir="/tmp") as tmp:
        exercise(Path(tmp))
