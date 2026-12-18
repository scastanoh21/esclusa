"""Reproduce the detached Playwright webServer -> pnpm exec vite build path."""
import os
from pathlib import Path
import sqlite3
import subprocess as sp
import sys
import tempfile
import time

binary = Path(sys.argv[1]).resolve(strict=True)
baseline = "--baseline" in sys.argv
with tempfile.TemporaryDirectory(prefix="pk28-", dir="/tmp") as tmp:
    home = Path(tmp)
    tools = home / "tools"
    tools.mkdir()
    pnpm = tools / "pnpm"
    pnpm.write_text("#!/bin/sh\n[ \"$*\" = 'exec vite build --mode e2e' ] || exit 29\necho built >> payload\n")
    pnpm.chmod(0o700)
    env = dict(HOME=tmp, PATH=f"{tools}:/usr/bin:/bin", PUFFKIP_NO_PROCESS_SCAN="1",
               PUFFKIP_ADAPTER_MIB="50", PUFFKIP_AGENT="codex", PUFFKIP_SESSION="synthetic")
    opts = dict(cwd=tmp, env=env, text=True)
    sp.run([binary, "shims", "enable", "standard", "--shell", "bash", "--yes"],
           **opts, check=True, stdout=sp.DEVNULL)
    env["PATH"] = f"{tmp}/.local/share/puffkip/shims:" + env["PATH"]
    daemon = sp.Popen([binary, "daemon", "--serial", "--margin-mib", "64", "--swap-floor-mib", "1"], **opts)
    try:
        for _ in range(100):
            if (home / ".puffkip/socket").exists():
                break
            time.sleep(.05)
        # Keep a shell between the new session leader and the actual shim.
        server = """
import os, signal, subprocess, sys
child = subprocess.Popen(['/bin/sh','-c','pnpm exec vite build --mode e2e; exit $?'],
                         start_new_session=True)
try:
    sys.exit(child.wait(timeout=5))
except subprocess.TimeoutExpired:
    os.killpg(child.pid, signal.SIGKILL)
    child.wait()
    sys.exit(124)
"""
        for size in ([30] if baseline else [30, 50]):
            result = sp.run([binary, "run", "--mib", str(size), "--", sys.executable,
                             "-c", server], **opts, timeout=20, capture_output=True)
            with sqlite3.connect(f"file:{tmp}/.puffkip/puffkip.db?mode=ro", uri=True) as db:
                jobs = db.execute("select ticket,phase,bytes from jobs").fetchall()
                nested = db.execute("select count(*) from nested").fetchone()[0]
            print(size, result.returncode, jobs, nested, result.stderr[:240], flush=True)
            payload = home / "payload"
            if baseline:
                assert result.returncode == 124 and len(jobs) == 2
            elif size == 30:
                assert result.returncode and "50 MiB" in result.stderr and "30 MiB" in result.stderr
                assert len(jobs) == 1 and not payload.exists()
            else:
                assert result.returncode == 0 and payload.read_text() == "built\n"
                assert len(jobs) == 2 and nested == 1
                sp.run([binary, "origin", "2"], **opts, check=True)
    finally:
        daemon.terminate()
        daemon.wait(timeout=5)
