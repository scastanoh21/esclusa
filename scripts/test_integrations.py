"""Local-only R11 migration and reversible R12 acceptance with synthetic homes."""
import json
import os
from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
BIN = (ROOT / "target/debug/puffkip").resolve()
HOST = "ab" * 16


def check(home):
    active = home / "other profile"
    env = dict(HOME=str(home), CODEX_HOME=str(active), PATH="/usr/bin:/bin")

    def cli(*args, ok=True):
        p = subprocess.run([BIN, *args], env=env, cwd=home, capture_output=True,
                           timeout=12, text=True, stdin=subprocess.DEVNULL)
        assert (p.returncode == 0) == ok, (args, p.stdout, p.stderr)
        return p.stdout if ok else p.stderr

    def write(path, data):
        path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
        path.write_text(data)

    guides = [home / ".claude/CLAUDE.md", home / ".codex/AGENTS.md", active / "AGENTS.md",
              home / ".config/opencode/AGENTS.md", home / ".pi/agent/AGENTS.md"]
    state = home / ".puffkip/integrations.json"
    claude = home / ".claude.json"
    pi = home / ".pi/agent/mcp.json"
    opencode = home / ".config/opencode/opencode.json"
    configs = [home / ".codex/config.toml", active / "config.toml"]
    skill = home / ".agents/skills/puffkip/SKILL.md"
    links = [home / ".claude/skills/puffkip", home / ".pi/agent/skills/puffkip"]
    assert "Pending local host" in cli("init", "--auto", "--dry-run")
    assert not list(home.iterdir())
    agy = home / ".gemini/config/mcp_config.json"
    write(agy, '{"other":true,"mcpServers":{"foreign":{"command":"keep"}}}')
    (home / ".gemini/antigravity-cli").mkdir()
    assert "agy · Antigravity CLI · detected" in cli("doctor")
    assert "agy.mcp" not in cli("init", "--auto", "--host", HOST, "--dry-run")
    cli("integrations", "enable", "agy", "--host", HOST, "--yes")
    cfg = json.loads(agy.read_text())
    assert cfg["mcpServers"]["puffkip"] == dict(command=str(BIN), args=["mcp","--host",HOST])
    assert skill.is_file()
    cfg["mcpServers"]["puffkip"]["args"] = ["edited"]
    original = agy.read_bytes()
    agy.write_text(json.dumps(cfg))
    cli("integrations","disable","agy","--yes",ok=False)
    assert json.loads(agy.read_text()) == cfg
    agy.write_bytes(original)
    cli("integrations","disable","antigravity","--yes")
    assert json.loads(agy.read_text()) == {"other":True,"mcpServers":{"foreign":{"command":"keep"}}}
    assert not skill.exists()
    cli("init", "--non-interactive", "--skill", "--yes")
    v1 = home / ".config/puffkip/setup-state.json"
    assert json.loads(v1.read_text())["version"] == 1
    base = dict(command=str(BIN), args=["mcp", "--host", HOST])
    write(claude, json.dumps({"untouched": 123, "mcpServers": {"puffkip": dict(base, type="stdio", env={})}}))
    write(pi, json.dumps({"mcpServers": {"puffkip": base}}))
    write(opencode, json.dumps({"mcp": {"servers": {"puffkip": {
        "type": "local", "command": [str(BIN), *base["args"]]}}}}))
    for path in configs:
        write(path, f'# retain\nmodel = "sample"\n[mcp_servers.puffkip]\ncommand = "{BIN}"\nargs = ["mcp", "--host", "{HOST}"]\n')
    for path, dest in zip(links, ["../../.agents/skills/puffkip", "../../../.agents/skills/puffkip"]):
        path.parent.mkdir(parents=True)
        path.symlink_to(dest)
        assert path.resolve() == skill.parent.resolve()
    auto = ["setup", "--auto", "--host", HOST]
    cli(*auto, "--yes", ok=False)
    cli(*auto, "--adopt", "--dry-run")
    assert not state.exists()
    before = {p: p.read_bytes() for p in (claude, pi, opencode, *configs)}
    cli(*auto, "--adopt", "--yes")
    assert all(p.read_bytes() == data for p, data in before.items())
    cli(*auto, "--yes")
    assert all(not path.exists() for path in guides)
    assert "codex-active" in cli("integrations", "list")
    del env["CODEX_HOME"]
    assert "inactive codex-active" in cli("integrations", "list")
    cli("integrations", "enable", "pi", "--instructions", "--yes")
    cli("integrations", "disable", "pi", "--instructions", "--yes")
    env["CODEX_HOME"] = str(home / "new profile")
    cli("integrations", "enable", "codex", "--host", HOST, "--yes")
    assert not (home / "new profile").exists() and configs[1].read_bytes() == before[configs[1]]
    env["CODEX_HOME"] = str(active)
    write(guides[0], "My own policy")
    cli("integrations", "enable", "all", "--instructions", "--yes")
    assert all(path.read_text().count("puffkip instructions begin") == 1 for path in guides)
    cli("integrations", "disable", "all", "--instructions", "--yes")
    assert guides[0].read_text() == "My own policy"
    assert all(not path.exists() for path in guides[1:])
    links[1].unlink()
    cli("doctor", "--fix", "--dry-run")
    assert not links[1].is_symlink()
    cli("doctor", "--fix", "--yes")
    assert links[1].is_symlink()
    saved = pi.read_bytes()
    pi.write_text(pi.read_text().replace(HOST, "ff" * 16))
    cli("integrations", "disable", "all", "--yes", ok=False)
    assert claude.read_bytes() == before[claude] and links[0].is_symlink()
    pi.write_bytes(saved)
    cli("integrations", "disable", "claude", "--yes")
    assert skill.exists() and not links[0].is_symlink()
    assert json.loads(claude.read_text())["untouched"] == 123
    cli("integrations", "disable", "all", "--yes")
    assert not state.exists() and not skill.exists()
    for path in configs:
        assert "# retain" in path.read_text() and "puffkip" not in path.read_text()
    write(opencode, '{\n// preserve\n"other": 1,\n}\n')
    cli("integrations", "enable", "all", "--yes", "--host", HOST)
    assert "// preserve" in opencode.read_text() and HOST in opencode.read_text()
    cli("integrations", "disable", "all", "--yes")
    assert "// preserve" in opencode.read_text()
    for path in (home / ".config", home / ".pi", pi.parent):
        path.chmod(0o775)
    for args in (["doctor"], ["integrations", "list"]):
        result = cli(*args)
        assert "chmod go-w" in result
        if args == ["doctor"]:
            assert str(home) not in result
    assert "chmod go-w" in cli("integrations", "enable", "pi", "--yes", "--host", HOST, ok=False)
    assert (home / ".pi").stat().st_mode & 0o777 == 0o775
    cli("integrations", "enable", "claude", "--yes", "--host", HOST)
    cli("integrations", "disable", "claude", "--yes")
    assert not state.exists()


with tempfile.TemporaryDirectory() as h:
    check(Path(h))
print("R11 adoption, profile isolation, optional guidance, repairs and rollback passed")
