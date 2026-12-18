"""Generate an evaluation-only Homebrew formula from a local Puffkip archive.

Usage: python3 scripts/formula.py ARCHIVE OUTPUT.rb

Nothing is downloaded, installed, published or run against Homebrew. The
archive and its strict .sha256 sidecar must already exist locally.
"""
import gzip
import hashlib
import io
import os
from pathlib import Path
import re
import stat
import sys
import tarfile
import tempfile
import urllib.parse
import zlib

sys.dont_write_bytecode = True

SUPPORTED_TARGETS = (
    "aarch64-apple-darwin",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
)
VERSION_RE = re.compile(r"[0-9]+\.[0-9]+\.[0-9]+")
CHUNK = 1 << 20


class FormulaError(ValueError):
    """Invalid package or output request."""


def parse_package_name(name):
    for target in SUPPORTED_TARGETS:
        suffix = f"-{target}.tar.gz"
        if name.endswith(suffix):
            prefix = name[:-len(suffix)]
            marker = "puffkip-"
            if prefix.startswith(marker):
                version = prefix[len(marker):]
                if VERSION_RE.fullmatch(version):
                    return version, target, f"puffkip-{version}-{target}"
    raise FormulaError(
        "archive filename must be puffkip-VERSION-TARGET.tar.gz for a supported target"
    )


def validate_archive(data, stem):
    try:
        uncompressed = gzip.decompress(data)
    except (OSError, EOFError, zlib.error) as exc:
        raise FormulaError("archive is not a valid gzip file") from exc
    try:
        tar = tarfile.open(fileobj=io.BytesIO(uncompressed), mode="r:")
    except (tarfile.TarError, OSError, EOFError, zlib.error) as exc:
        raise FormulaError("archive is not a valid tar file") from exc
    with tar:
        try:
            members = tar.getmembers()
        except (tarfile.TarError, OSError, EOFError, zlib.error) as exc:
            raise FormulaError("archive is not a valid gzip tar file") from exc
        names = set()
        paths = set()
        binary_count = 0
        for member in members:
            name = member.name
            if not name or name.startswith("/") or "\\" in name or "\x00" in name:
                raise FormulaError(f"unsafe archive entry name: {name!r}")
            parts = name.split("/")
            if any(part in ("", ".", "..") for part in parts):
                raise FormulaError(f"unsafe archive entry name: {name!r}")
            if len(parts) < 2 or parts[0] != stem:
                raise FormulaError(f"archive entry outside {stem}/: {name!r}")
            relative = "/".join(parts[1:])
            if name in names or relative in paths:
                raise FormulaError(f"duplicate archive entry: {name!r}")
            if not member.isfile():
                raise FormulaError(f"archive entry is not a regular file: {name!r}")
            names.add(name)
            paths.add(relative)
            if relative == "bin/puffkip":
                binary_count += 1
                if binary_count > 1:
                    raise FormulaError("archive contains bin/puffkip more than once")
                if member.size <= 0:
                    raise FormulaError("archive bin/puffkip is empty")
                if (member.mode & 0o111) == 0:
                    raise FormulaError("archive bin/puffkip is not executable")
            try:
                source = tar.extractfile(member)
                if source is None:
                    raise FormulaError(f"cannot read archive entry: {name!r}")
                total = 0
                while True:
                    chunk = source.read(CHUNK)
                    if not chunk:
                        break
                    total += len(chunk)
            except (tarfile.TarError, OSError, EOFError, zlib.error) as exc:
                raise FormulaError("archive is truncated or corrupt") from exc
            if total != member.size:
                raise FormulaError(f"archive entry has wrong size: {name!r}")
        if binary_count != 1:
            raise FormulaError("archive must contain exactly one bin/puffkip")


def read_checksum(archive_path, digest):
    sidecar = Path(str(archive_path) + ".sha256")
    try:
        info = os.lstat(sidecar)
    except FileNotFoundError as exc:
        raise FormulaError(f"missing checksum sidecar: {sidecar.name}") from exc
    except OSError as exc:
        raise FormulaError(f"cannot inspect checksum sidecar: {sidecar.name}") from exc
    if not stat.S_ISREG(info.st_mode):
        raise FormulaError("checksum sidecar must be a regular file")
    if info.st_size > 256:
        raise FormulaError("checksum sidecar is malformed")
    try:
        content = sidecar.read_bytes()
    except OSError as exc:
        raise FormulaError(f"cannot read checksum sidecar: {sidecar.name}") from exc
    expected = f"{digest}  {archive_path.name}\n".encode("ascii")
    if content != expected:
        raise FormulaError("checksum sidecar does not match archive")
    return sidecar


def validate_package(archive_arg):
    archive_path = Path(os.path.abspath(archive_arg))
    version, _target, stem = parse_package_name(archive_path.name)
    try:
        info = os.lstat(archive_path)
    except FileNotFoundError as exc:
        raise FormulaError(f"archive does not exist: {archive_path}") from exc
    except OSError as exc:
        raise FormulaError(f"cannot inspect archive: {archive_path}") from exc
    if not stat.S_ISREG(info.st_mode):
        raise FormulaError("archive must be a regular file")
    try:
        data = archive_path.read_bytes()
    except OSError as exc:
        raise FormulaError(f"cannot read archive: {archive_path}") from exc
    digest = hashlib.sha256(data).hexdigest()
    sidecar = read_checksum(archive_path, digest)
    validate_archive(data, stem)
    return version, digest, archive_path, sidecar


def file_uri(path):
    quoted = urllib.parse.quote(str(path), safe="/")
    return "file://" + quoted


def render_formula(version, digest, uri):
    return (
        "# Evaluation only: generated by scripts/formula.py for local checks.\n"
        "# Do not publish this file or evaluate it against a package manager.\n"
        "class Puffkip < Formula\n"
        '  desc "Local execution and admission for agent build queues"\n'
        f'  version "{version}"\n'
        f'  url "{uri}"\n'
        f'  sha256 "{digest}"\n'
        "\n"
        "  def install\n"
        '    bin.install "bin/puffkip"\n'
        "  end\n"
        "\n"
        "  test do\n"
        '    assert_equal "puffkip #{version}", shell_output("#{bin}/puffkip --version").strip\n'
        "  end\n"
        "end\n"
    )


def generate(archive_arg, output_arg):
    version, digest, archive_path, sidecar = validate_package(archive_arg)
    output_path = Path(os.path.abspath(output_arg))
    if str(output_path) in (str(archive_path), str(sidecar)):
        raise FormulaError("output must not overwrite the archive or sidecar")
    if output_path.exists() and output_path.is_dir():
        raise FormulaError("output path is a directory")
    parent = output_path.parent
    if not parent.is_dir():
        raise FormulaError(f"output directory does not exist: {parent}")
    text = render_formula(version, digest, file_uri(archive_path))
    fd, temporary = tempfile.mkstemp(dir=str(parent), prefix=f".{output_path.name}.", suffix=".tmp")
    try:
        with os.fdopen(fd, "w", encoding="ascii", newline="\n") as handle:
            handle.write(text)
        # A local URI may contain private directory names. Keep the output
        # private and never replace a file or dangling link chosen by mistake.
        os.link(temporary, output_path)
        os.unlink(temporary)
    except BaseException:
        try:
            os.unlink(temporary)
        except OSError:
            pass
        raise


def main(argv=None):
    args = sys.argv[1:] if argv is None else argv
    if len(args) != 2:
        print("usage: formula.py ARCHIVE OUTPUT.rb", file=sys.stderr)
        return 2
    try:
        generate(args[0], args[1])
    except FormulaError as exc:
        print(f"formula.py: {exc}", file=sys.stderr)
        return 1
    except OSError as exc:
        print(f"formula.py: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
