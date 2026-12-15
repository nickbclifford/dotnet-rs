#!/usr/bin/env python3
"""Pack benchmark and profiling run directories in place, keeping a manifest of the originals.

A run directory (one `profile_perf.sh` capture, one `bench.fish` corpus, one baseline run) is a
*unit*. `pack` compresses its files by the ordered rule table `RULES` and records each original's
size, mode, modification time and SHA-256 in the unit's `artifacts.json`, keyed by the original's
path relative to the unit. An original is removed only after its stored copy decodes to the same
SHA-256, so an interrupted pack leaves every file readable. A subdirectory with its own
`artifacts.json` is a separate unit; `pack` leaves it alone.

Commands:
  pack [--codec auto|zstd|gzip] [--zstd-level N] [--min-size BYTES] DIR...
  verify DIR...          decode every stored copy in every manifest under DIR and check it
  unpack DIR [NAME...]   restore the originals (all, or the named ones) of the unit DIR
  locate DIR NAME        print the file that holds NAME now: NAME itself or its stored copy
  inventory [ROOT...]    size, newest change and packable bytes of each directory under ROOT
                         (default: target/perf-traces)

zstd comes from the `zstd` CLI; without it `--codec auto` falls back to gzip. Files Firefox
Profiler opens are always gzipped, because it does not decode zstd. Only the standard library is
used, and Python 3.12 is supported (no `compression.zstd`).
"""
import argparse
import enum
import fnmatch
import gzip
import hashlib
import json
import os
import shutil
import stat
import subprocess
import sys
import tarfile
import time
import zlib
from dataclasses import dataclass
from pathlib import Path, PurePosixPath

MANIFEST = "artifacts.json"
FORMAT = "dotnet-rs-artifacts-v1"
# Below this a file is kept plain: compressing it saves little and costs a decode to read it.
MIN_SIZE = 64 * 1024
# The knee of the size/time curve on a 191 MB perf.script (plans/37-compact-artifacts.md).
ZSTD_LEVEL = 12
GZIP_LEVEL = 6
# A stored copy is written under this suffix and renamed once its digest is verified.
PARTIAL = ".packing"
CHUNK = 1 << 20
DEFAULT_INVENTORY_ROOT = Path(__file__).resolve().parents[1] / "target" / "perf-traces"


class PackError(Exception):
    pass


class Codec(enum.Enum):
    ZSTD = "zstd"
    GZIP = "gzip"

    @property
    def suffix(self):
        return ".zst" if self is Codec.ZSTD else ".gz"

    @staticmethod
    def default():
        return Codec.ZSTD if shutil.which("zstd") else Codec.GZIP

    def writer(self, out, level):
        """A sink that compresses into the open binary file `out`."""
        if self is Codec.GZIP:
            # No name and a zero timestamp in the header, so equal input packs to equal bytes.
            return gzip.GzipFile(filename="", mode="wb", compresslevel=GZIP_LEVEL, fileobj=out,
                                 mtime=0)
        return _ZstdWriter(out, level)

    def reader(self, path):
        """A binary stream of `path` decompressed."""
        if self is Codec.GZIP:
            return gzip.open(path, "rb")
        return _ZstdReader(path)


def _zstd():
    exe = shutil.which("zstd")
    if not exe:
        raise PackError("the zstd CLI is needed to read or write .zst artifacts")
    return exe


class _ZstdWriter:
    def __init__(self, out, level):
        self._process = subprocess.Popen([_zstd(), "-q", f"-{level}", "-T0", "-c"],
                                         stdin=subprocess.PIPE, stdout=out)

    def write(self, data):
        self._process.stdin.write(data)
        return len(data)

    def close(self):
        self._process.stdin.close()
        if self._process.wait() != 0:
            raise PackError(f"zstd exited with status {self._process.returncode}")

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        if exc[0] is None:
            self.close()
        else:
            self._process.kill()
            self._process.wait()


class _ZstdReader:
    def __init__(self, path):
        # zstd -q writes at most a line or two to stderr, so the pipe cannot fill.
        self._process = subprocess.Popen([_zstd(), "-q", "-dc", "--", str(path)],
                                         stdout=subprocess.PIPE, stderr=subprocess.PIPE)

    def read(self, size=-1):
        return self._process.stdout.read(size)

    def close(self):
        self._process.stdout.close()
        message = self._process.stderr.read().decode(errors="replace").strip()
        self._process.stderr.close()
        if self._process.wait() != 0:
            raise PackError(message or f"zstd exited with status {self._process.returncode}")

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        if exc[0] is None:
            self.close()
        else:
            self._process.kill()
            self._process.wait()
            self._process.stdout.close()
            self._process.stderr.close()


class Digest:
    """SHA-256 and length of a byte stream, fed as it is written or read."""

    def __init__(self):
        self.sha = hashlib.sha256()
        self.size = 0

    def update(self, data):
        self.sha.update(data)
        self.size += len(data)

    @property
    def hex(self):
        return self.sha.hexdigest()


class _Tee:
    """A write-only stream that digests what passes through to `sink` (None discards it)."""

    def __init__(self, digest, sink=None):
        self.digest = digest
        self.sink = sink

    def write(self, data):
        self.digest.update(data)
        if self.sink is not None:
            self.sink.write(data)
        return len(data)


class _DigestingReader:
    def __init__(self, stream, digest):
        self.stream = stream
        self.digest = digest

    def read(self, size=-1):
        data = self.stream.read(size)
        self.digest.update(data)
        return data


class Action(enum.Enum):
    KEEP = "keep"
    GZIP = "gzip"          # gzip whatever the default codec is
    COMPRESS = "compress"  # the default codec
    BUNDLE = "bundle"      # a directory, as one tar in the default codec


@dataclass(frozen=True)
class Rule:
    name: str
    action: Action
    files: tuple = ()    # fnmatch patterns on a file's name
    dirs: tuple = ()     # fnmatch patterns on a directory's name
    floor: bool = False  # files smaller than --min-size fall through to later rules


COMPRESSED = ("*.gz", "*.zst", "*.xz", "*.bz2", "*.lz4", "*.br", "*.zip", "*.7z", "*.png",
              "*.jpg", "*.jpeg", "*.webp")

# First match wins. A file no rule takes is kept as `small`.
RULES = (
    # recording.json hashes perf.data for replay; `perf record -z` compresses it at record time.
    Rule("raw-perf-recording", Action.KEEP, files=("perf.data",)),
    # Read by name: replay manifests, run metadata, this manifest and driver indexes.
    Rule("index", Action.KEEP,
         files=("recording.json", "processed.json", "command.txt", MANIFEST, "*.tsv")),
    Rule("browser", Action.KEEP, files=("*.svg", "*.html")),
    # Text reports people read with `cat`; a cold-start run's quality.txt lists every process.
    Rule("report", Action.KEEP, files=("quality.txt", "summary.txt", "*.summary.txt")),
    Rule("compressed", Action.KEEP, files=COMPRESSED),
    # Firefox Profiler loads gzip directly ("Load a profile from file") but not zstd.
    Rule("firefox-profiler", Action.GZIP, files=("perf.script", "*.firefox.json"), floor=True),
    # Many small JSON files: one stream compresses 8.3×, each file alone 2.3×.
    Rule("criterion-home", Action.BUNDLE, dirs=("criterion", "criterion.*", "criterion-*")),
    Rule("large", Action.COMPRESS, files=("*",), floor=True),
)
SMALL = Rule("small", Action.KEEP)


def classify_file(name, size, min_size):
    for rule in RULES:
        if any(fnmatch.fnmatchcase(name, p) for p in rule.files):
            if rule.floor and size < min_size:
                continue
            return rule
    return SMALL


def classify_dir(name):
    for rule in RULES:
        if any(fnmatch.fnmatchcase(name, p) for p in rule.dirs):
            return rule
    return None


@dataclass(frozen=True)
class Item:
    """One file or bundled directory of a unit, with the rule that decides its storage."""
    path: PurePosixPath  # relative to the unit
    rule: Rule
    is_dir: bool
    size: int            # bytes of the file, or of every file under the directory


def is_unit(directory):
    return (Path(directory) / MANIFEST).is_file()


def tree_files(directory):
    """Every regular file under `directory`, sorted, without following links."""
    found = []
    for dirpath, dirnames, filenames in os.walk(directory):
        dirnames.sort()
        for name in sorted(filenames):
            path = Path(dirpath) / name
            if path.is_file() and not path.is_symlink():
                found.append(path)
    return found


def plan(root, min_size, nested=False):
    """The items of the unit `root`. With `nested`, also those of the units inside it."""
    root = Path(root)
    items = []

    def walk(rel):
        with os.scandir(root / rel) as entries:
            entries = sorted(entries, key=lambda e: e.name)
        for entry in entries:
            path = rel / entry.name
            if entry.is_symlink():
                continue
            if entry.is_dir():
                if is_unit(entry.path) and not nested:
                    continue
                rule = None if is_unit(entry.path) else classify_dir(entry.name)
                if rule:
                    size = sum(p.stat().st_size for p in tree_files(entry.path))
                    items.append(Item(path, rule, True, size))
                else:
                    walk(path)
            elif entry.is_file() and not entry.name.endswith(PARTIAL):
                size = entry.stat().st_size
                items.append(Item(path, classify_file(entry.name, size, min_size), False, size))

    walk(PurePosixPath())
    return items


class Manifest:
    def __init__(self, root):
        self.root = Path(root)
        self.path = self.root / MANIFEST
        self.entries = {}
        if self.path.is_file():
            value = json.loads(self.path.read_text())
            if value.get("format") != FORMAT:
                raise PackError(f"{self.path}: unsupported manifest format {value.get('format')!r}")
            self.entries = value["entries"]

    def save(self):
        partial = self.path.with_name(self.path.name + PARTIAL)
        partial.write_text(json.dumps({"format": FORMAT, "entries": self.entries}, indent=2,
                                      sort_keys=True) + "\n")
        os.replace(partial, self.path)

    def remove(self):
        self.path.unlink(missing_ok=True)


def _normalized(info):
    # Owner names and ids are host details; modes and times are kept.
    info.uid = info.gid = 0
    info.uname = info.gname = ""
    return info


def write_tree(directory, sink):
    """Write `directory` as an uncompressed tar stream into `sink`; return its file count.

    Entries are sorted and owner-free, so an unchanged directory always gives the same stream.
    Symbolic links are stored as links; any other special file is refused rather than dropped.
    """
    directory = Path(directory)
    count = 0
    with tarfile.open(fileobj=sink, mode="w|", format=tarfile.PAX_FORMAT) as tar:
        tar.add(directory, arcname=directory.name, recursive=False, filter=_normalized)
        for dirpath, dirnames, filenames in os.walk(directory):
            dirnames.sort()
            base = Path(dirpath)
            for name in dirnames + sorted(filenames):
                path = base / name
                if not (path.is_symlink() or path.is_dir() or path.is_file()):
                    raise PackError(f"{path}: cannot archive a special file")
                arcname = PurePosixPath(directory.name) / path.relative_to(directory).as_posix()
                tar.add(path, arcname=str(arcname), recursive=False, filter=_normalized)
                count += path.is_file() and not path.is_symlink()
    return count


def digest_original(path, is_dir):
    digest = Digest()
    if is_dir:
        write_tree(path, _Tee(digest))
    else:
        with open(path, "rb") as stream:
            for block in iter(lambda: stream.read(CHUNK), b""):
                digest.update(block)
    return digest


def digest_stored(path, codec):
    digest = Digest()
    with codec.reader(path) as stream:
        for block in iter(lambda: stream.read(CHUNK), b""):
            digest.update(block)
    return digest


def human(size):
    for unit in ("B", "KiB", "MiB", "GiB"):
        if size < 1024 or unit == "GiB":
            return f"{size:.0f} {unit}" if unit == "B" else f"{size:.1f} {unit}"
        size /= 1024
    return f"{size:.1f} TiB"


def _store(root, item, stored, codec, level):
    """Write and verify the stored copy of `item`; return its manifest entry."""
    source = root / item.path
    target = root / stored
    partial = target.with_name(target.name + PARTIAL)
    info = source.stat()
    digest = Digest()
    files = None
    try:
        with open(partial, "wb") as out, codec.writer(out, level) as sink:
            if item.is_dir:
                files = write_tree(source, _Tee(digest, sink))
            else:
                with open(source, "rb") as stream:
                    for block in iter(lambda: stream.read(CHUNK), b""):
                        digest.update(block)
                        sink.write(block)
        check = digest_stored(partial, codec)
        if (check.hex, check.size) != (digest.hex, digest.size):
            raise PackError(f"{stored}: the stored copy does not decode to {item.path}")
        if not item.is_dir:
            partial.chmod(stat.S_IMODE(info.st_mode))
        os.utime(partial, ns=(info.st_atime_ns, info.st_mtime_ns))
        os.replace(partial, target)
    except BaseException:
        partial.unlink(missing_ok=True)
        raise
    entry = {
        "kind": "tree" if item.is_dir else "file",
        "stored": stored.as_posix(),
        "codec": codec.value,
        "rule": item.rule.name,
        "sha256": digest.hex,
        "size": digest.size,
        "stored_size": target.stat().st_size,
        "mode": stat.S_IMODE(info.st_mode),
        "mtime_ns": info.st_mtime_ns,
    }
    if files is not None:
        entry["files"] = files
        entry["content_size"] = item.size
    return entry


def _remove(path):
    if path.is_dir():
        shutil.rmtree(path)
    else:
        path.unlink()


def _clean_partials(root):
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames[:] = [d for d in dirnames if not is_unit(Path(dirpath) / d)]
        for name in dirnames + filenames:
            if name.endswith(PARTIAL):
                _remove(Path(dirpath) / name)
        dirnames[:] = [d for d in dirnames if not d.endswith(PARTIAL)]


def pack(root, codec, level, min_size, log=print):
    """Pack the unit `root`; return (original bytes, stored bytes) of what this call packed."""
    root = Path(root)
    if not root.is_dir():
        raise PackError(f"{root} is not a directory")
    _clean_partials(root)
    manifest = Manifest(root)
    before = after = 0
    for item in plan(root, min_size):
        if item.rule.action is Action.KEEP:
            continue
        key = item.path.as_posix()
        entry = manifest.entries.get(key)
        if entry is not None:
            # The original is back beside its stored copy: an interrupted pack or unpack left it,
            # or something rewrote it.
            plain = digest_original(root / item.path, item.is_dir)
            if (plain.hex, plain.size) != (entry["sha256"], entry["size"]):
                raise PackError(f"{root / key} differs from its packed copy {entry['stored']}; "
                                f"unpack or remove one of them first")
            _remove(root / item.path)
            continue
        item_codec = Codec.GZIP if item.rule.action is Action.GZIP else codec
        stored = item.path.with_name(item.path.name + (".tar" if item.is_dir else "")
                                     + item_codec.suffix)
        if (root / stored).exists():
            raise PackError(f"{root / stored} already exists and {MANIFEST} does not list it")
        entry = _store(root, item, stored, item_codec, level)
        manifest.entries[key] = entry
        manifest.save()
        _remove(root / item.path)
        before += entry["size"] if not item.is_dir else item.size
        after += entry["stored_size"]
        log(f"[pack] {root / key} -> {stored.name} ({human(item.size)} -> "
            f"{human(entry['stored_size'])}, {item_codec.value})")
    manifest.save()
    return before, after


def manifests_under(root):
    root = Path(root)
    found = []
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        if MANIFEST in filenames:
            found.append(Path(dirpath))
    return found


def verify(root, log=print):
    """Check every stored copy under `root`; return the list of problems."""
    problems = []
    units = manifests_under(root)
    if not units:
        return [f"{root}: no {MANIFEST} found"]
    checked = 0
    for unit in units:
        try:
            manifest = Manifest(unit)
        except PackError as error:
            problems.append(str(error))
            continue
        except (ValueError, KeyError) as error:
            problems.append(f"{unit / MANIFEST}: unreadable ({error})")
            continue
        for key, entry in sorted(manifest.entries.items()):
            stored = unit / entry["stored"]
            if not stored.is_file():
                problems.append(f"{stored}: missing")
                continue
            try:
                digest = digest_stored(stored, Codec(entry["codec"]))
            except (PackError, OSError, EOFError, zlib.error) as error:
                problems.append(f"{stored}: {error}")
                continue
            if (digest.hex, digest.size) != (entry["sha256"], entry["size"]):
                problems.append(f"{stored}: does not decode to the recorded {key}")
            checked += 1
            if (unit / key).exists():
                log(f"[pack] note: {unit / key} is present beside its stored copy; "
                    f"`pack` removes it if it is identical")
    log(f"[pack] verified {checked} stored copies in {len(units)} units under {root}")
    return problems


def unpack(root, names=(), log=print):
    root = Path(root)
    manifest = Manifest(root)
    if not manifest.path.is_file():
        raise PackError(f"{root} has no {MANIFEST}")
    keys = list(names) or sorted(manifest.entries)
    for key in keys:
        entry = manifest.entries.get(key)
        if entry is None:
            raise PackError(f"{MANIFEST} in {root} does not list {key}")
        original = root / key
        if original.exists():
            raise PackError(f"{original} already exists")
        stored = root / entry["stored"]
        codec = Codec(entry["codec"])
        digest = Digest()
        partial = original.with_name(original.name + PARTIAL)
        try:
            with codec.reader(stored) as stream:
                if entry["kind"] == "tree":
                    partial.mkdir()
                    with tarfile.open(fileobj=_DigestingReader(stream, digest), mode="r|") as tar:
                        tar.extractall(partial, filter="tar")
                    # Drain the end-of-archive padding into the digest.
                    for block in iter(lambda: stream.read(CHUNK), b""):
                        digest.update(block)
                else:
                    with open(partial, "wb") as out:
                        for block in iter(lambda: stream.read(CHUNK), b""):
                            digest.update(block)
                            out.write(block)
            if (digest.hex, digest.size) != (entry["sha256"], entry["size"]):
                raise PackError(f"{stored}: does not decode to the recorded {key}")
            if entry["kind"] == "tree":
                os.replace(partial / original.name, original)
                partial.rmdir()
            else:
                partial.chmod(entry["mode"])
                os.utime(partial, ns=(time.time_ns(), entry["mtime_ns"]))
                os.replace(partial, original)
        except BaseException:
            if partial.exists():
                _remove(partial)
            raise
        stored.unlink()
        del manifest.entries[key]
        manifest.save()
        log(f"[pack] restored {original}")
    if not manifest.entries:
        manifest.remove()


def locate(root, name):
    root = Path(root)
    if (root / name).exists():
        return root / name
    manifest = Manifest(root)
    entry = manifest.entries.get(PurePosixPath(name).as_posix())
    return root / entry["stored"] if entry else None


def inventory(roots, min_size, log=print):
    rows = []
    for root in map(Path, roots):
        if not root.is_dir():
            log(f"[pack] {root}: not a directory")
            continue
        children = sorted(p for p in root.iterdir() if p.is_dir() and not p.is_symlink())
        loose = [p for p in root.iterdir() if p.is_file() and not p.is_symlink()]
        for child in children:
            files = tree_files(child)
            size = sum(p.stat().st_size for p in files)
            newest = max((p.stat().st_mtime for p in files), default=child.stat().st_mtime)
            packable = sum(i.size for i in plan(child, min_size, nested=True)
                           if i.rule.action is not Action.KEEP)
            rows.append((child, size, packable, len(manifests_under(child)), newest))
        if loose:
            size = sum(p.stat().st_size for p in loose)
            newest = max(p.stat().st_mtime for p in loose)
            packable = sum(p.stat().st_size for p in loose
                           if classify_file(p.name, p.stat().st_size, min_size).action
                           is not Action.KEEP)
            rows.append((root / "(files)", size, packable, 0, newest))
    rows.sort(key=lambda row: -row[1])
    width = max([len(str(row[0])) for row in rows] + [9])
    log(f"{'directory':<{width}}  {'size':>10}  {'packable':>10}  {'units':>5}  newest change")
    for path, size, packable, units, newest in rows:
        log(f"{str(path):<{width}}  {human(size):>10}  {human(packable):>10}  {units:>5}  "
            f"{time.strftime('%Y-%m-%d %H:%M', time.localtime(newest))}")
    log(f"{'total':<{width}}  {human(sum(r[1] for r in rows)):>10}  "
        f"{human(sum(r[2] for r in rows)):>10}")


def original_digest(root, name):
    """SHA-256 of NAME's original bytes in the unit `root`, read through its stored copy if it
    is packed; None when neither exists."""
    root = Path(root)
    path = root / name
    if path.is_file():
        return digest_original(path, False).hex
    if not (root / MANIFEST).is_file():
        return None
    entry = Manifest(root).entries.get(PurePosixPath(name).as_posix())
    if entry is None or entry["kind"] != "file" or not (root / entry["stored"]).is_file():
        return None
    try:
        return digest_stored(root / entry["stored"], Codec(entry["codec"])).hex
    except (PackError, OSError, EOFError, zlib.error):
        return None


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    commands = parser.add_subparsers(dest="command", required=True)
    pack_command = commands.add_parser("pack", help="compress run directories in place")
    pack_command.add_argument("--codec", choices=("auto", "zstd", "gzip"), default="auto")
    pack_command.add_argument("--zstd-level", type=int, default=ZSTD_LEVEL)
    pack_command.add_argument("--min-size", type=int, default=MIN_SIZE)
    pack_command.add_argument("dirs", nargs="+", type=Path)
    verify_command = commands.add_parser("verify", help="check every stored copy")
    verify_command.add_argument("dirs", nargs="+", type=Path)
    unpack_command = commands.add_parser("unpack", help="restore originals")
    unpack_command.add_argument("dir", type=Path)
    unpack_command.add_argument("names", nargs="*")
    locate_command = commands.add_parser("locate", help="print the file holding NAME")
    locate_command.add_argument("dir", type=Path)
    locate_command.add_argument("name")
    inventory_command = commands.add_parser("inventory", help="report sizes under evidence roots")
    inventory_command.add_argument("--min-size", type=int, default=MIN_SIZE)
    inventory_command.add_argument("roots", nargs="*", type=Path)
    args = parser.parse_args(argv)

    try:
        if args.command == "pack":
            if not 1 <= args.zstd_level <= 19:
                raise PackError("--zstd-level must be between 1 and 19")
            codec = Codec.default() if args.codec == "auto" else Codec(args.codec)
            for directory in args.dirs:
                before, after = pack(directory, codec, args.zstd_level, args.min_size)
                if before:
                    print(f"[pack] {directory}: {human(before)} -> {human(after)}")
        elif args.command == "verify":
            problems = [p for d in args.dirs for p in verify(d)]
            for problem in problems:
                print(f"[pack] FAILED {problem}", file=sys.stderr)
            return 1 if problems else 0
        elif args.command == "unpack":
            unpack(args.dir, args.names)
        elif args.command == "locate":
            found = locate(args.dir, args.name)
            if found is None:
                print(f"[pack] {args.dir} holds no {args.name}", file=sys.stderr)
                return 1
            print(found)
        elif args.command == "inventory":
            inventory(args.roots or [DEFAULT_INVENTORY_ROOT], args.min_size)
    except PackError as error:
        print(f"[pack] error: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
