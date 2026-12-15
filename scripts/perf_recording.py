#!/usr/bin/env python3
"""Record and verify the files perf and the resolver can use for one trace."""
import datetime
import hashlib
import json
import os
import re
from pathlib import Path
import shutil
import subprocess
import sys

from pack_artifacts import original_digest


def digest(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for block in iter(lambda: f.read(1024 * 1024), b''):
            h.update(block)
    return h.hexdigest()


def run(args, **kw):
    return subprocess.run(args, text=True, capture_output=True, **kw)


def atomic(path, value):
    tmp = path.with_name(path.name + '.tmp')
    tmp.write_text(json.dumps(value, indent=2) + '\n')
    os.replace(tmp, path)


def identity(path):
    p = Path(path)
    return digest(p) if p.is_file() else None


def check_build_id(path, expected):
    if not path or not Path(path).is_file():
        return
    result = run(['readelf', '-n', str(path)], check=True)
    match = re.search(r'Build ID:\s*([0-9a-fA-F]+)', result.stdout)
    if not match or match.group(1).lower() != expected.lower():
        sys.exit(f'build ID mismatch: {path}')


def symbols(raw):
    result = run(['perf', 'buildid-list', '-i', str(raw)], check=True)
    entries = []
    for line in result.stdout.splitlines():
        parts = line.split(None, 1)
        if len(parts) != 2 or not parts[1].startswith('/'):
            continue
        bid, path = parts
        debug = None
        if shutil.which('debuginfod-find'):
            # Resolve once at recording time. Replay checks the same cache-only result.
            res = run(['debuginfod-find', 'debuginfo', bid], env=dict(os.environ, DEBUGINFOD_URLS=''))
            if res.returncode == 0 and Path(res.stdout.strip()).is_file():
                debug = res.stdout.strip()
        cache = Path.home() / '.debug' / '.build-id' / bid[:2] / bid[2:]
        if not Path(path).is_file() and not cache.is_file():
            sys.exit(f'missing recorded symbol: {path} ({bid})')
        for candidate in (path, debug, cache):
            check_build_id(candidate, bid)
        entries.append({'build_id': bid, 'path': path, 'sha256': identity(path),
                        'perf_cache': str(cache), 'perf_cache_sha256': identity(cache),
                        'debug': debug, 'debug_sha256': identity(debug) if debug else None})
    return entries


def main():
    action = sys.argv[1]
    if action == 'record':
        directory, exe, comm, event, started, *argv = sys.argv[2:]
        directory = Path(directory).resolve()
        raw = directory / 'perf.data'
        if not raw.is_file() or raw.stat().st_size == 0:
            sys.exit('empty or missing perf.data')
        # Parsing the header also rejects nonempty truncated recordings.
        run(['perf', 'report', '--header-only', '-i', str(raw)], check=True)
        entries = symbols(raw)
        # Retain immutable copies for recovery; replay verifies the live paths as perf
        # consumes them. Content-addressing also deduplicates common debug files.
        archive = directory / 'symbols'
        archive.mkdir(exist_ok=True)
        for path, sha in [(str(Path(exe).resolve()), digest(exe))] + [
                (p, h) for e in entries for p, h in
                ((e['path'], e['sha256']), (e['debug'], e['debug_sha256']), (e['perf_cache'], e['perf_cache_sha256'])) if p and h]:
            dest = archive / sha
            if not dest.exists():
                shutil.copyfile(path, dest)
                if digest(dest) != sha:
                    sys.exit(f'symbol changed during copy: {path}')
                dest.chmod(0o444)
        def output(args):
            try:
                return run(args).stdout.strip()
            except OSError:
                return '<unavailable>'
        git_patch = run(['git', 'diff', '--binary', 'HEAD']).stdout
        (directory / 'source.patch').write_text(git_patch)
        meta = {'format': 'dotnet-rs-perf-recording-v2', 'raw': str(raw),
                'raw_sha256': digest(raw), 'executable': str(Path(exe).resolve()),
                'executable_sha256': digest(exe), 'target_comm': comm, 'event': event,
                'argv': argv, 'started_utc': started,
                'completed_utc': datetime.datetime.now(datetime.timezone.utc).isoformat(),
                'git_revision': output(['git', 'rev-parse', 'HEAD']),
                'git_status': output(['git', 'status', '--short']),
                'source_patch_sha256': digest(directory / 'source.patch'),
                'environment': {k: os.environ[k] for k in ('RUSTFLAGS', 'CARGO_ENCODED_RUSTFLAGS', 'CARGO_BUILD_JOBS', 'RAYON_NUM_THREADS', 'TMPDIR', 'DEBUGINFOD_URLS', 'DEBUGINFOD_CACHE_PATH', 'PROFILE_PERF_INLINE_JOBS', 'PROFILE_PERF_PRE_CAPTURE_HOOK') if k in os.environ}, 'kernel': output(['uname', '-a']),
                'cpu_topology': output(['lscpu']), 'affinity': output(['taskset', '-pc', str(os.getpid())]),
                'cgroup': Path('/proc/self/cgroup').read_text(),
                'cgroup_limits': {p: Path('/sys/fs/cgroup', p).read_text().strip() for p in ('memory.high', 'memory.max', 'memory.current', 'memory.events') if Path('/sys/fs/cgroup', p).is_file()},
                'command_metadata_sha256': digest(directory / 'command.txt'),
                'recording_helper_sha256': digest(Path(__file__)),
                'profile_script_sha256': digest(Path(__file__).with_name('profile_perf.sh')),
                'pre_capture_hook_sha256': identity(directory / 'pre-capture-hook.log'),
                'perf_version': output(['perf', '--version']), 'symbols': entries}
        atomic(directory / 'recording.json', meta)
    elif action == 'verify':
        m = json.loads(Path(sys.argv[2]).read_text())
        if m.get('format') != 'dotnet-rs-perf-recording-v2':
            sys.exit('unsupported recording manifest')
        for path, expected in [(m['raw'], m['raw_sha256']), (m['executable'], m['executable_sha256'])]:
            if identity(path) != expected:
                sys.exit(f'checksum mismatch: {path}')
        # Retained copies may be packed (scripts/pack_artifacts.py); read them through the manifest.
        recording = Path(sys.argv[2]).resolve().parent
        if original_digest(recording, f"symbols/{m['executable_sha256']}") != m['executable_sha256']:
            sys.exit('missing or changed retained executable')
        env = dict(os.environ, DEBUGINFOD_URLS='')
        for item in m['symbols']:
            for h in (item['sha256'], item['debug_sha256'], item['perf_cache_sha256']):
                if h and original_digest(recording, f'symbols/{h}') != h:
                    sys.exit(f'missing or changed retained symbol: {h}')
            if identity(item['perf_cache']) != item['perf_cache_sha256']:
                sys.exit(f"perf symbol cache mismatch: {item['perf_cache']}")
            if identity(item['path']) != item['sha256']:
                sys.exit(f"symbol mismatch: {item['path']}")
            found = None
            if shutil.which('debuginfod-find'):
                res = run(['debuginfod-find', 'debuginfo', item['build_id']], env=env)
                if res.returncode == 0 and Path(res.stdout.strip()).is_file():
                    found = identity(res.stdout.strip())
            if found != item['debug_sha256']:
                sys.exit(f"debug symbol mismatch: {item['path']}")
        print(m['raw'])
        print(m['target_comm'])
        print(m['event'])
    elif action == 'processed':
        manifest, directory = Path(sys.argv[2]), Path(sys.argv[3])
        files = {p.name: digest(p) for p in directory.iterdir() if p.is_file() and p.name != 'processed.json'}
        atomic(directory / 'processed.json', {'format': 'dotnet-rs-perf-processed-v1',
               'recording_sha256': digest(manifest), 'resolver_sha256': digest(Path(__file__).with_name('resolve_perf_syms.py')),
               'inline_jobs': os.environ.get('PROFILE_PERF_INLINE_JOBS', '1'),
               'slice_ranges': ['25%/1', '25%/2', '25%/3', '25%/4'] if os.environ.get('PROFILE_PERF_INLINE_JOBS') == '4' else [],
               'outputs': files})


if __name__ == '__main__':
    main()
