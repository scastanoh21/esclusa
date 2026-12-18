"""Exercise first-run setup on a PTY with fake managers and a private daemon."""
import fcntl
import hashlib
import shutil
import json
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import tempfile
import termios
import time

BINARY = (Path(__file__).resolve().parents[1] / "target/debug/puffkip").resolve()


def exercise(home):
    tools = home / "original tools"
    tools.mkdir()
    entry = home / ".local/bin/puffkip"
    entry.parent.mkdir(parents=True)
    # Use the verified managed layout, not a foreign executable at the stable path.
    target = home / ".local/opt/puffkip" / ("puffkip-0.11.0-" + hashlib.sha256(BINARY.read_bytes()).hexdigest())
    target.parent.mkdir(parents=True)
    shutil.copy2(BINARY, target)
    entry.symlink_to(target)
    env = dict(HOME=str(home), TERM="xterm-256color", PATH=str(tools), SHELL="/bin/bash",
               PUFFKIP_NO_PROCESS_SCAN="1", PUFFKIP_ADAPTER_MIB="32", NO_COLOR="1")
    for tool, body in {
        "systemctl": 'echo invoked > "$HOME/started"',
        "launchctl": 'echo invoked > "$HOME/started"\necho "state = running"',
        "pnpm": 'echo "pnpm $*" >> calls\ntsc -b',
        "tsc": 'echo "tsc $*" >> calls',
    }.items():
        path = tools / tool
        path.write_text("#!/bin/sh\n" + body + "\n")
        path.chmod(0o700)

    def cli(*args):
        return subprocess.check_output([entry, *args], env=env, cwd=home, timeout=10, text=True)

    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
    original = termios.tcgetattr(slave)
    proc = subprocess.Popen([entry, "init"], env=env, cwd=home, stdin=slave, stdout=slave, stderr=slave)
    daemon = None

    def until(marker):
        data = bytearray()
        end = time.monotonic() + 8
        while marker not in data:
            assert time.monotonic() < end, (marker, data[-350:])
            if select.select([master], [], [], 0.1)[0]:
                data.extend(os.read(master, 65536))
        return data

    try:
        until(b"shared skill")
        os.write(master, b" \r\r")
        until(b"Install and start this user service now?")
        assert not (home / "started").exists()
        os.write(master, b"y\n")
        for _ in range(100):
            if (home / "started").exists():
                break
            time.sleep(.025)
        assert (home / "started").exists()
        daemon = subprocess.Popen([entry, "daemon"], env=env, cwd=home)
        until(b"Apply all selected changes?")
        assert not (home / ".claude.json").exists()
        os.write(master, b"y\n")
        assert proc.wait(timeout=6) == 0
        assert original == termios.tcgetattr(slave)
        status = json.loads(cli("status", "--json"))
        cfg = json.loads((home / ".claude.json").read_text())
        assert cfg["mcpServers"]["puffkip"]["args"] == ["mcp", "--host", status["host"]]
        assert not (home / ".claude/CLAUDE.md").exists()
        cli("shims", "enable", "standard", "--yes")
        env["PATH"] = str(home / ".local/share/puffkip/shims") + ":" + str(tools)
        subprocess.run(["pnpm", "build"], env=env, cwd=home, check=True, timeout=50)
        assert (home / "calls").read_text() == "pnpm build\ntsc -b\n"
        assert json.loads(cli("status", "--json"))["result"]["Status"]["total"] == 1
        print("First-run PTY, separate manager approval, local host discovery and one nested reservation passed")
    finally:
        for child in (proc, daemon):
            if child is not None and child.poll() is None:
                child.terminate()
                child.wait(timeout=5)
        os.close(slave)
        os.close(master)


with tempfile.TemporaryDirectory(dir="/tmp") as directory:
    exercise(Path(directory).resolve())
