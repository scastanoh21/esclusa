"""Check a real pseudo-terminal without loading a service, user config or host data."""
import fcntl
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import tempfile
import termios
import time

BINARY = Path(__file__).resolve().parents[1] / "target/debug/puffkip"


def session(width, height, color):
    with tempfile.TemporaryDirectory() as home:
        env = {"HOME": home, "TERM": "xterm-256color", "COLORTERM": "truecolor"}
        if not color:
            env["NO_COLOR"] = "1"
        master, slave = pty.openpty()
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", height, width, 0, 0))
        initial = termios.tcgetattr(slave)
        proc = subprocess.Popen([BINARY, "top", "--demo"], cwd=home, env=env,
                                stdin=slave, stdout=slave, stderr=slave)

        def until(marker):
            data = bytearray()
            end = time.monotonic() + 6
            while marker not in data:
                assert time.monotonic() < end, (marker, data[-200:])
                if select.select([master], [], [], 0.1)[0]:
                    data.extend(os.read(master, 65536))
                elif proc.poll() is not None:
                    raise RuntimeError(f"dashboard exited before {marker!r}")
            return data

        try:
            frame = until(b"quit")
            header = frame.split(b"\x1b[2;", 1)[0]
            assert b"synthetic" in header and b"READ-ONLY" in header, header
            assert b"Puffkip" in header and b"Swimming" in frame
            if color:
                for rgb in (b"105;223;179", b"100;206;231", b"16;54;72", b"255;247;218", b"255;129;105"):
                    assert rgb in frame, rgb
            else:
                assert b"38;2;" not in frame and b"48;2;" not in frame
            assert b"daemon" in header and b"external" in frame
            assert b"CPU" in frame and b"PSI" in frame and b"load" in frame
            assert b"Swap" in frame and b"swapout" in frame
            os.write(master, b"e")
            until(b"External builds:")
            os.write(master, b"e")
            os.write(master, b"i")
            until(b"COVERAGE")
            os.write(master, b"i")
            os.write(master, b"d")
            until(b"MEASUREMENTS")
            os.write(master, b"d")
            os.write(master, b"?")
            until(b"NAVIGATION")
            os.write(master, b"?jq")
            until(b"\x1b[?1049l")
            assert proc.wait(timeout=4) == 0
            assert termios.tcgetattr(slave) == initial
            assert not list(Path(home).iterdir())
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()
            os.close(slave)
            os.close(master)
        print(f"PTY {width}x{height}, color={color}, external builds, swap, diagnostics, help and restoration OK")


if __name__ == "__main__":
    session(120, 36, True)
    session(104, 28, True)
    session(100, 28, True)
    session(80, 24, True)
    session(80, 24, False)
