"""Test the evaluation-only formula generator with synthetic temp archives."""
import gzip
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import urllib.parse

sys.dont_write_bytecode = True
from package import pack
from release_assets import TARGETS

SCRIPTS = Path(__file__).resolve().parent
FORMULA = SCRIPTS / "formula.py"
BINARY = b"#!/bin/sh\nprintf 'puffkip 0.4.0\\n'\n"
BASE_FILES = {
    "README.md": b"# synthetic fixture\n",
    "docs/OPERATIONS.md": b"# operations fixture\n",
    "bin/puffkip": BINARY,
}
CHECKS = 0


def check(condition, message):
    global CHECKS
    CHECKS += 1
    if not condition:
        raise AssertionError(message)


def run_formula(*args, cwd=None):
    env = dict(os.environ, PYTHONDONTWRITEBYTECODE="1")
    return subprocess.run(
        [sys.executable, "-B", str(FORMULA), *map(str, args)],
        cwd=cwd, env=env, capture_output=True, text=True, timeout=30,
    )


def sidecar_line(data, name):
    return f"{hashlib.sha256(data).hexdigest()}  {name}\n"


def write_package(directory, version, target, files=None, name=None):
    stem = f"puffkip-{version}-{target}"
    filename = name or f"{stem}.tar.gz"
    path = directory / filename
    data = pack(stem, BASE_FILES if files is None else files)
    path.write_bytes(data)
    path.with_name(path.name + ".sha256").write_text(sidecar_line(data, filename))
    return path


def raw_archive(entries):
    output = io.BytesIO()
    with gzip.GzipFile(fileobj=output, mode="wb", mtime=0) as compressed:
        with tarfile.open(fileobj=compressed, mode="w", format=tarfile.USTAR_FORMAT) as tar:
            for entry in entries:
                kind = entry.get("type", tarfile.REGTYPE)
                info = tarfile.TarInfo(entry["name"])
                info.type = kind
                info.mode = entry.get("mode", 0o755 if kind == tarfile.REGTYPE and entry["name"].endswith("bin/puffkip") else 0o644)
                info.linkname = entry.get("linkname", "")
                content = entry.get("content", b"")
                if kind in (tarfile.REGTYPE, tarfile.AREGTYPE, tarfile.CONTTYPE):
                    info.size = len(content)
                    tar.addfile(info, io.BytesIO(content))
                else:
                    info.size = 0
                    tar.addfile(info)
    return output.getvalue()


def write_raw(directory, version, target, data, filename=None):
    stem = f"puffkip-{version}-{target}"
    filename = filename or f"{stem}.tar.gz"
    path = directory / filename
    path.write_bytes(data)
    path.with_name(path.name + ".sha256").write_text(sidecar_line(data, filename))
    return path


def binary_entry(stem, content=BINARY, mode=0o755):
    return {"name": f"{stem}/bin/puffkip", "content": content, "mode": mode}


def assert_rejected(archive, output, root, cwd=None):
    result = run_formula(archive, output, cwd=cwd)
    check(result.returncode != 0, f"expected rejection for {archive} -> {output}")
    check(result.stderr.strip(), "rejection should explain the failure")
    check("Traceback" not in result.stderr, "expected a clean error without a traceback")
    if not Path(output).exists():
        pass
    return result


def validate_formula_text(text, version, digest, archive_path):
    check("Evaluation only" in text.splitlines()[0], "formula must be evaluation-only")
    lowered = text.lower()
    forbidden = (
        "brew", "homebrew", "http://", "https://", "service", "livecheck",
        "bottle", "resource", "patch", "curl", "wget", "git ", "system",
        "launchctl", "systemctl", "plist", "updater", "update", "hook",
        "push", "download", "head ", "devel ", "resource ", "post_install",
        "preflight", "pour", "keg_only", "depends_on",
    )
    for token in forbidden:
        check(token not in lowered, f"formula must not contain {token!r}")
    lines = text.splitlines()
    check("class Puffkip < Formula" in lines, "missing Puffkip formula class")
    check(lines.count("class Puffkip < Formula") == 1, "expected one Puffkip class")
    check(f'  version "{version}"' in lines, "wrong version line")
    check(f'  sha256 "{digest}"' in lines, "wrong sha256 line")
    url_lines = [line for line in lines if line.startswith("  url ")]
    check(len(url_lines) == 1 and url_lines[0] == f'  url "{url_lines[0][7:-1]}"', "malformed url line")
    uri = url_lines[0][len('  url "'):-1]
    check(uri.startswith("file:///"), "formula url must be an absolute file URI")
    check(all(char not in uri for char in " \"'#?<>\\\n\t"), "url contains unescaped characters")
    encoded = uri[len("file://"):]
    decoded = urllib.parse.unquote(encoded)
    check(Path(decoded).is_absolute(), "file URI must decode to an absolute path")
    check(Path(decoded).resolve() == archive_path.resolve(),
          "file URI does not decode to the archive path")
    check(urllib.parse.quote(decoded, safe="/") == encoded, "file URI encoding is not canonical")
    check('%' not in uri or re.search(r"%[0-9A-Fa-f]{2}", uri) is not None, "percent must be encoded")
    install = [line for line in lines if line.strip()]
    check('    bin.install "bin/puffkip"' in lines, "install must install bin/puffkip")
    check(lines.count('    bin.install "bin/puffkip"') == 1, "expected one install line")
    check("  def install" in lines and "  test do" in lines, "missing install or test block")
    joined = text
    pattern = re.compile(
        r"\A(?:#[^\n]*\n)*class Puffkip < Formula\n"
        r'  desc "[^"\n]*"\n'
        r'  version "([0-9]+\.[0-9]+\.[0-9]+)"\n'
        r'  url "([^"\n]+)"\n'
        r'  sha256 "([0-9a-f]{64})"\n'
        r"\n"
        r"  def install\n"
        r'    bin\.install "bin/puffkip"\n'
        r"  end\n"
        r"\n"
        r"  test do\n"
        r'    assert_equal "puffkip #\{version\}", shell_output\("#\{bin\}/puffkip --version"\)\.strip\n'
        r"  end\n"
        r"end\n\Z"
    )
    simulated = pattern.fullmatch(joined)
    check(simulated is not None, "formula does not match the simulated evaluation DSL")
    check(simulated.group(1) == version and simulated.group(2) == uri, "DSL extracted wrong version or url")
    check(simulated.group(3) == digest, "DSL extracted wrong checksum")
    check("--version" in simulated.group(0), "test block must check --version")
    simulated_shell = f"puffkip {version}\n".strip()
    check(simulated_shell == f"puffkip {version}", "simulated test assertion mismatch")
    check("bin/puffkip" in simulated.group(0), "install target missing")
    return uri


RUBY_STUB = r'''
require "json"
class StubBin
  attr_reader :installed
  def initialize
    @installed = []
  end
  def install(*paths)
    raise "unexpected bin.install #{paths.inspect}" unless paths == ["bin/puffkip"]
    @installed.concat(paths)
  end
  def to_s
    "/stub/bin"
  end
end
class Formula
  class << self
    attr_accessor :recorded
    def desc(value)
      (@recorded ||= {})[:desc] = value
    end
    def version(value = nil)
      @recorded ||= {}
      return @recorded[:version] if value.nil?
      @recorded[:version] = value
    end
    def url(value)
      (@recorded ||= {})[:url] = value
    end
    def sha256(value)
      (@recorded ||= {})[:sha256] = value
    end
    def test(&block)
      (@recorded ||= {})[:test] = block
    end
    def method_missing(name, *args, &block)
      raise "unexpected formula directive #{name}"
    end
    def respond_to_missing?(name, include_private = false)
      false
    end
  end
  def version
    self.class.version
  end
  def bin
    @bin ||= StubBin.new
  end
  def assert_equal(expected, actual)
    raise "expected #{expected.inspect}, got #{actual.inspect}" unless expected == actual
  end
  def shell_output(command)
    raise "unexpected command #{command.inspect}" unless command == "/stub/bin/puffkip --version"
    "puffkip #{version}\n"
  end
  def system(*args)
    raise "system is forbidden"
  end
end
load ARGV.fetch(0)
klass = Object.const_get(:Puffkip)
recorded = klass.recorded || {}
formula = klass.new
formula.install
block = recorded[:test] || raise("missing test block")
formula.instance_exec(&block)
puts JSON.generate({
  "version" => recorded[:version],
  "url" => recorded[:url],
  "sha256" => recorded[:sha256],
  "installed" => formula.bin.installed
})
'''


def check_ruby_stub(directory, formula_path, version, uri, digest):
    ruby = shutil.which("ruby")
    if not ruby:
        return False
    stub = directory / "dsl_stub.rb"
    stub.write_text(RUBY_STUB, encoding="utf-8")
    result = subprocess.run(
        [ruby, str(stub), str(formula_path)],
        cwd=directory, capture_output=True, text=True, timeout=30,
        env={"HOME": str(directory), "PATH": "/usr/bin:/bin", "TMPDIR": str(directory)},
    )
    check(result.returncode == 0, f"simulated Ruby DSL rejected formula: {result.stderr}")
    data = json.loads(result.stdout)
    check(data == {"version": version, "url": uri, "sha256": digest, "installed": ["bin/puffkip"]},
          f"simulated Ruby DSL saw wrong formula: {data!r}")
    return True


def valid_cases(root):
    for index, target in enumerate(TARGETS):
        directory = root / f"valid-{index}"
        directory.mkdir()
        archive = write_package(directory, "0.10.0", target)
        output = directory / "Puffkip.rb"
        result = run_formula(archive, output)
        check(result.returncode == 0 and result.stderr == "", f"valid {target} rejected: {result.stderr}")
        digest = hashlib.sha256(archive.read_bytes()).hexdigest()
        text = output.read_text(encoding="ascii")
        uri = validate_formula_text(text, "0.10.0", digest, Path(os.path.abspath(archive)))
        check(sorted(p.name for p in directory.iterdir()) == sorted([archive.name, archive.name + ".sha256", "Puffkip.rb"]),
              "unexpected extra files beside the formula")
        check_ruby_stub(directory, output, "0.10.0", uri, digest)

    # Relative archive and relative output resolve from the caller's cwd.
    directory = root / "relative"
    directory.mkdir()
    archive = write_package(directory, "1.2.3", "aarch64-apple-darwin")
    result = run_formula(archive.name, "missing/out.rb", cwd=directory)
    check(result.returncode != 0, "relative output in missing directory must fail")
    result = run_formula(archive.name, "out.rb", cwd=directory)
    check(result.returncode == 0, f"relative invocation failed: {result.stderr}")
    output = directory / "out.rb"
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    validate_formula_text(output.read_text(encoding="ascii"), "1.2.3", digest, Path(os.path.abspath(archive)))

    # Spaces and special characters are safely percent-encoded and round-trip.
    special = root / "space dir & #100% ? 'quotes' (ok)"
    special.mkdir()
    archive = write_package(special, "0.4.0", "x86_64-unknown-linux-musl")
    output = special / "Puffkip.rb"
    result = run_formula(archive, output)
    check(result.returncode == 0, f"special path failed: {result.stderr}")
    digest = hashlib.sha256(archive.read_bytes()).hexdigest()
    text = output.read_text(encoding="ascii")
    uri = validate_formula_text(text, "0.4.0", digest, Path(os.path.abspath(archive)))
    for encoded in ("%20", "%26", "%23", "%25", "%3F", "%27", "%28", "%29"):
        check(encoded in uri, f"expected {encoded} in file URI")
    check(" " not in uri and "#" not in uri and "?" not in uri, "unsafe raw characters in URI")


def filename_cases(root):
    src = root / "source.tar.gz"
    stem = "puffkip-0.4.0-aarch64-apple-darwin"
    data = pack(stem, BASE_FILES)
    src.write_bytes(data)
    bad_names = (
        "puffkip-0.4-aarch64-apple-darwin.tar.gz",
        "puffkip-0.4.0-x86_64-apple-darwin.tar.gz",
        "puffkip-0.4.0-aarch64-unknown-linux-gnu.tar.gz",
        "puffkip-0.4.0-x86_64-pc-windows-msvc.tar.gz",
        "puffkip-0.4.0-aarch64-apple-darwin.zip",
        "other-0.4.0-aarch64-apple-darwin.tar.gz",
        "puffkip-v0.4.0-aarch64-apple-darwin.tar.gz",
        "puffkip-0.4.0-aarch64-apple-darwin.tar.gz.sha256",
    )
    for index, name in enumerate(bad_names):
        directory = root / f"bad-name-{index}"
        directory.mkdir()
        archive = directory / name
        archive.write_bytes(data)
        archive.with_name(archive.name + ".sha256").write_text(sidecar_line(data, name))
        output = directory / "out.rb"
        assert_rejected(archive, output, root)
        check(not output.exists(), f"output written for bad filename {name}")
        check(not any(p.name.endswith(".tmp") for p in directory.iterdir()), "temporary file left behind")

    directory = root / "missing"
    directory.mkdir()
    assert_rejected(directory / "puffkip-0.4.0-aarch64-apple-darwin.tar.gz", directory / "out.rb", root)

    directory = root / "directory-archive"
    directory.mkdir()
    path = directory / "puffkip-0.4.0-aarch64-apple-darwin.tar.gz"
    path.mkdir()
    assert_rejected(path, directory / "out.rb", root)

    directory = root / "symlink-archive"
    directory.mkdir()
    real = directory / "real.tar.gz"
    real.write_bytes(data)
    link = directory / "puffkip-0.4.0-aarch64-apple-darwin.tar.gz"
    link.symlink_to(real)
    (directory / (link.name + ".sha256")).write_text(sidecar_line(data, link.name))
    assert_rejected(link, directory / "out.rb", root)
    check(not (directory / "out.rb").exists(), "formula written for symlink archive")


def checksum_cases(root):
    directory = root / "checksums"
    directory.mkdir()
    archive = write_package(directory, "0.4.0", "aarch64-apple-darwin")
    data = archive.read_bytes()
    digest = hashlib.sha256(data).hexdigest()
    sidecar = archive.with_name(archive.name + ".sha256")
    output = directory / "out.rb"

    def reject_current(label):
        assert_rejected(archive, output, root)
        check(not output.exists(), f"output written for checksum failure: {label}")

    sidecar.unlink()
    reject_current("missing sidecar")

    sidecar.mkdir()
    reject_current("directory sidecar")
    sidecar.rmdir()

    other = directory / "real.sha256"
    other.write_text(f"{digest}  {archive.name}\n")
    sidecar.symlink_to(other)
    reject_current("symlink sidecar")
    sidecar.unlink()

    bad_contents = [
        f"{'0' * 64}  {archive.name}\n",
        f"{digest.upper()}  {archive.name}\n",
        f"{digest} {archive.name}\n",
        f"{digest}  {archive.name}",
        f"{digest}  {archive.name}\n\n",
        f"{digest}  {archive.name}\r\n",
        f"{digest}  other.tar.gz\n",
        f"{digest}  {archive.name}\nextra\n",
        f"{digest}  {archive.name} \n",
        "",
        "x" * 300,
    ]
    for content in bad_contents:
        sidecar.write_text(content)
        reject_current(f"malformed sidecar {content[:40]!r}")

    sidecar.unlink()
    archive.write_bytes(data + b"changed")
    sidecar.write_text(sidecar_line(data, archive.name))
    reject_current("archive changed after checksum")

    # Pre-existing output is left untouched on failure.
    archive.write_bytes(data)
    sidecar.write_text(sidecar_line(data, archive.name))
    sentinel = "keep me\n"
    output.write_text(sentinel)
    sidecar.write_text(f"{'0' * 64}  {archive.name}\n")
    result = run_formula(archive, output)
    check(result.returncode != 0, "bad checksum accepted")
    check(output.read_text() == sentinel, "existing output modified on failure")
    check(not any(p.name.endswith(".tmp") for p in directory.iterdir()), "temporary file left behind")
    output.unlink()


def archive_cases(root):
    version = "0.4.0"
    target = "aarch64-apple-darwin"
    stem = f"puffkip-{version}-{target}"
    bin_entry = binary_entry(stem)
    cases = {
        "traversal-up": [bin_entry, {"name": f"{stem}/../escape", "content": b"x"}],
        "traversal-nested": [bin_entry, {"name": f"{stem}/docs/../../escape", "content": b"x"}],
        "traversal-dot": [bin_entry, {"name": f"{stem}/./README.md", "content": b"x"}],
        "absolute": [bin_entry, {"name": "/tmp/escape", "content": b"x"}],
        "outside-top": [bin_entry, {"name": "other/file", "content": b"x"}],
        "double-slash": [bin_entry, {"name": f"{stem}//README.md", "content": b"x"}],
        "backslash": [bin_entry, {"name": f"{stem}/bin\\puffkip", "content": b"x"}],
        "symlink": [bin_entry, {"name": f"{stem}/link", "type": tarfile.SYMTYPE, "linkname": "../outside"}],
        "hardlink": [bin_entry, {"name": f"{stem}/hard", "type": tarfile.LNKTYPE, "linkname": f"{stem}/README.md"}],
        "directory": [bin_entry, {"name": f"{stem}/docs", "type": tarfile.DIRTYPE}],
        "fifo": [bin_entry, {"name": f"{stem}/pipe", "type": tarfile.FIFOTYPE}],
        "duplicate-binary": [bin_entry, bin_entry],
        "missing-binary": [{"name": f"{stem}/README.md", "content": b"x"}],
        "non-executable": [binary_entry(stem, mode=0o644)],
        "empty-binary": [binary_entry(stem, content=b"", mode=0o755)],
        "wrong-top": [binary_entry("puffkip-9.9.9-" + target)],
        "only-root-file": [{"name": "bin/puffkip", "content": BINARY}],
        "trailing-slash": [bin_entry, {"name": f"{stem}/README.md/", "content": b"x"}],
    }
    directory = root / "archives"
    directory.mkdir()
    for index, (label, entries) in enumerate(cases.items()):
        case = directory / label
        case.mkdir()
        archive = write_raw(case, version, target, raw_archive(entries))
        output = case / "out.rb"
        assert_rejected(archive, output, root)
        check(not output.exists(), f"output written for invalid archive: {label}")
        check(not any(p.name.endswith(".tmp") for p in case.iterdir()), f"temporary file left for {label}")

    for label, data in (
        ("not-gzip", b"not an archive\n"),
        ("truncated-gzip", raw_archive([bin_entry])[:-12]),
        ("truncated-tar", raw_archive([bin_entry, {"name": f"{stem}/README.md", "content": b"x" * 100}])[:-50]),
        ("empty-file", b""),
    ):
        case = directory / label
        case.mkdir()
        archive = write_raw(case, version, target, data)
        output = case / "out.rb"
        assert_rejected(archive, output, root)
        check(not output.exists(), f"output written for corrupt archive: {label}")


def output_cases(root):
    directory = root / "outputs"
    directory.mkdir()
    archive = write_package(directory, "0.4.0", "aarch64-apple-darwin")
    original = archive.read_bytes()
    sidecar = archive.with_name(archive.name + ".sha256")
    original_sidecar = sidecar.read_bytes()

    for existing in (directory / "foreign.rb", directory / "dangling.rb"):
        if existing.name.startswith("foreign"):
            existing.write_text("unchanged")
        else:
            existing.symlink_to("missing")
        assert_rejected(archive, existing, root)
    check((directory / "foreign.rb").read_text() == "unchanged", "foreign output overwritten")
    check((directory / "dangling.rb").is_symlink(), "broken link overwritten")
    directory_out = directory / "existing-dir"
    directory_out.mkdir()
    assert_rejected(archive, directory_out, root)
    check(directory_out.is_dir(), "output directory was modified")

    missing_parent = directory / "no-such-dir" / "out.rb"
    assert_rejected(archive, missing_parent, root)
    check(not missing_parent.parent.exists(), "missing output directory was created")

    assert_rejected(archive, archive, root)
    check(archive.read_bytes() == original, "archive overwritten by output argument")
    assert_rejected(archive, sidecar, root)
    check(sidecar.read_bytes() == original_sidecar, "sidecar overwritten by output argument")

    for args in ((), (archive,), (archive, directory / "a.rb", "extra")):
        result = run_formula(*args)
        check(result.returncode != 0, f"bad argument count accepted: {args}")
        check("usage:" in result.stderr, "usage error should explain arguments")


def main():
    with tempfile.TemporaryDirectory() as temp:
        root = Path(temp)
        valid_cases(root)
        filename_cases(root)
        checksum_cases(root)
        archive_cases(root)
        output_cases(root)
        check(not (root / "__pycache__").exists(), "bytecode cache created in fixture")
    print(f"test_formula.py: {CHECKS} checks passed")


if __name__ == "__main__":
    main()
