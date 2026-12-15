#!/usr/bin/env python3
"""Pack, verify, locate, unpack and inventory run directories with scripts/pack_artifacts.py."""
import gzip
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'pack_artifacts.py'
HAVE_ZSTD = shutil.which('zstd') is not None
BIG = 100 * 1024  # above the default 64 KiB floor


def text(size, seed):
    """Compressible, deterministic text of about `size` bytes."""
    line = f'sample {seed} frame dotnet_vm::dispatch::ExecutionEngine::step_normal\n'
    return (line * (size // len(line) + 1))[:size]


def snapshot(root):
    """{relative path: (sha256, mode)} for every file under root."""
    found = {}
    for path in sorted(Path(root).rglob('*')):
        if path.is_file():
            found[path.relative_to(root).as_posix()] = (
                hashlib.sha256(path.read_bytes()).hexdigest(), path.stat().st_mode & 0o777)
    return found


class PackTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.run_dir = self.root / 'run'
        self.make_run(self.run_dir)

    def make_run(self, run):
        run.mkdir()
        (run / 'perf.data').write_text(text(BIG, 'raw'))
        (run / 'recording.json').write_text(json.dumps({'padding': text(BIG, 'json')}))
        (run / 'command.txt').write_text('mode: bench\n')
        (run / 'perf.script').write_text(text(BIG, 'script'))
        (run / 'capture.firefox.json').write_text(text(BIG, 'firefox'))
        (run / 'capture.json').write_text(text(BIG, 'capture'))
        (run / 'flamegraph.svg').write_text(text(BIG, 'svg'))
        (run / 'profile.json.gz').write_bytes(gzip.compress(b'samply'))
        (run / 'runs.tsv').write_text(text(BIG, 'tsv'))
        # Above the size floor, but a report people read with `cat`.
        (run / 'quality.txt').write_text(text(BIG, 'quality'))
        (run / 'record.log').write_text('[vm] recorded\n')
        (run / 'symbols').mkdir()
        symbol = run / 'symbols' / 'abc123'
        symbol.write_text(text(BIG, 'symbol'))
        symbol.chmod(0o444)
        home = run / 'criterion' / 'json' / 'new'
        home.mkdir(parents=True)
        for i in range(20):
            (home / f'estimates{i}.json').write_text(json.dumps({'mean': i}))
        (run / 'criterion' / 'link').symlink_to('json')
        (run / 'nested').mkdir()
        (run / 'nested' / 'artifacts.json').write_text(
            json.dumps({'format': 'dotnet-rs-artifacts-v1', 'entries': {}}))
        (run / 'nested' / 'big.log').write_text(text(BIG, 'nested'))

    def cli(self, *args, env=None, check=True):
        result = subprocess.run([sys.executable, str(SCRIPT), *map(str, args)],
                                capture_output=True, text=True, env=env)
        if check:
            self.assertEqual(result.returncode, 0, result.stderr)
        return result

    def manifest(self, run=None):
        return json.loads(((run or self.run_dir) / 'artifacts.json').read_text())['entries']

    def round_trip(self, codec, suffix):
        before = snapshot(self.run_dir)
        self.cli('pack', '--codec', codec, self.run_dir)
        entries = self.manifest()
        self.assertEqual(sorted(entries), ['capture.firefox.json', 'capture.json', 'criterion',
                                           'perf.script', 'symbols/abc123'])
        rules = {key: entry['rule'] for key, entry in entries.items()}
        self.assertEqual(rules, {'capture.firefox.json': 'firefox-profiler',
                                 'capture.json': 'large', 'criterion': 'criterion-home',
                                 'perf.script': 'firefox-profiler', 'symbols/abc123': 'large'})
        # Firefox Profiler files are gzip whatever the codec; the rest follow it.
        self.assertEqual(entries['perf.script']['stored'], 'perf.script.gz')
        self.assertEqual(entries['capture.firefox.json']['stored'], 'capture.firefox.json.gz')
        self.assertEqual(entries['capture.json']['stored'], 'capture.json' + suffix)
        self.assertEqual(entries['criterion']['stored'], 'criterion.tar' + suffix)
        self.assertEqual(entries['criterion']['files'], 20)
        self.assertEqual(gzip.decompress((self.run_dir / 'perf.script.gz').read_bytes()).decode(),
                         text(BIG, 'script'))
        for kept in ('perf.data', 'recording.json', 'command.txt', 'flamegraph.svg',
                     'profile.json.gz', 'runs.tsv', 'quality.txt', 'record.log',
                     'nested/big.log'):
            self.assertTrue((self.run_dir / kept).is_file(), kept)
        for gone in ('perf.script', 'capture.json', 'criterion', 'symbols/abc123'):
            self.assertFalse((self.run_dir / gone).exists(), gone)
        self.assertEqual((self.run_dir / 'symbols' / ('abc123' + suffix)).stat().st_mode & 0o777,
                         0o444)

        # Packing again changes nothing.
        packed = snapshot(self.run_dir)
        self.cli('pack', '--codec', codec, self.run_dir)
        self.assertEqual(snapshot(self.run_dir), packed)

        self.assertIn('verified 5 stored copies in 2 units', self.cli('verify', self.run_dir).stdout)
        self.assertEqual(self.cli('locate', self.run_dir, 'perf.script').stdout.strip(),
                         str(self.run_dir / 'perf.script.gz'))
        self.assertEqual(self.cli('locate', self.run_dir, 'quality.txt').stdout.strip(),
                         str(self.run_dir / 'quality.txt'))
        self.assertNotEqual(self.cli('locate', self.run_dir, 'absent', check=False).returncode, 0)

        self.cli('unpack', self.run_dir)
        self.assertEqual(snapshot(self.run_dir), before)
        self.assertTrue((self.run_dir / 'criterion' / 'link').is_symlink())
        self.assertFalse((self.run_dir / 'artifacts.json').exists())

    @unittest.skipUnless(HAVE_ZSTD, 'zstd CLI not installed')
    def test_round_trip_zstd(self):
        self.round_trip('zstd', '.zst')

    def test_round_trip_gzip(self):
        self.round_trip('gzip', '.gz')

    def test_auto_falls_back_to_gzip_without_zstd(self):
        self.cli('pack', self.run_dir, env=dict(os.environ, PATH=''))
        self.assertEqual(self.manifest()['capture.json']['codec'], 'gzip')

    def test_gzip_output_is_deterministic(self):
        other = self.root / 'other'
        self.make_run(other)
        self.cli('pack', '--codec', 'gzip', self.run_dir, other)
        for name in ('perf.script.gz', 'capture.json.gz'):
            self.assertEqual((self.run_dir / name).read_bytes(), (other / name).read_bytes(), name)

    def test_min_size_keeps_small_files(self):
        self.cli('pack', '--codec', 'gzip', '--min-size', str(10 * BIG), self.run_dir)
        self.assertEqual(sorted(self.manifest()), ['criterion'])
        self.cli('pack', '--codec', 'gzip', '--min-size', '0', self.run_dir)
        self.assertIn('record.log', self.manifest())
        self.assertNotIn('command.txt', self.manifest())
        self.assertNotIn('quality.txt', self.manifest())

    def test_unpack_selected_names(self):
        self.cli('pack', '--codec', 'gzip', self.run_dir)
        self.cli('unpack', self.run_dir, 'perf.script')
        self.assertEqual((self.run_dir / 'perf.script').read_text(), text(BIG, 'script'))
        self.assertNotIn('perf.script', self.manifest())
        self.assertIn('capture.json', self.manifest())
        result = self.cli('unpack', self.run_dir, 'perf.script', check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('does not list perf.script', result.stderr)

    def test_identical_original_beside_its_copy_is_removed(self):
        self.cli('pack', '--codec', 'gzip', self.run_dir)
        (self.run_dir / 'capture.json').write_text(text(BIG, 'capture'))
        self.cli('pack', '--codec', 'gzip', self.run_dir)
        self.assertFalse((self.run_dir / 'capture.json').exists())

    def test_changed_original_beside_its_copy_is_refused(self):
        self.cli('pack', '--codec', 'gzip', self.run_dir)
        (self.run_dir / 'capture.json').write_text(text(BIG, 'rewritten'))
        result = self.cli('pack', '--codec', 'gzip', self.run_dir, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('differs from its packed copy', result.stderr)
        self.assertTrue((self.run_dir / 'capture.json').is_file())
        self.assertTrue((self.run_dir / 'capture.json.gz').is_file())

    def test_unlisted_stored_name_is_refused(self):
        (self.run_dir / 'capture.json.gz').write_bytes(b'someone else')
        result = self.cli('pack', '--codec', 'gzip', self.run_dir, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('does not list it', result.stderr)
        self.assertTrue((self.run_dir / 'capture.json').is_file())

    def test_verify_reports_corruption_and_missing_copies(self):
        self.cli('pack', '--codec', 'gzip', self.run_dir)
        stored = self.run_dir / 'capture.json.gz'
        stored.write_bytes(gzip.compress(b'different'))
        (self.run_dir / 'perf.script.gz').unlink()
        result = self.cli('verify', self.run_dir, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('capture.json.gz: does not decode to the recorded capture.json', result.stderr)
        self.assertIn('perf.script.gz: missing', result.stderr)
        stored.write_bytes(b'not gzip')
        result = self.cli('verify', self.run_dir, check=False)
        self.assertIn('capture.json.gz', result.stderr)

    def test_stale_partial_files_are_cleaned(self):
        (self.run_dir / 'capture.json.zst.packing').write_bytes(b'interrupted')
        self.cli('pack', '--codec', 'gzip', self.run_dir)
        self.assertFalse((self.run_dir / 'capture.json.zst.packing').exists())

    def test_inventory_reports_packable_bytes(self):
        root = self.root / 'traces'
        root.mkdir()
        shutil.move(self.run_dir, root / 'run')
        before = self.cli('inventory', root).stdout
        self.assertIn(str(root / 'run'), before)
        line = next(l for l in before.splitlines() if l.startswith(str(root / 'run')))
        self.assertNotIn(' 0 B ', line)
        self.cli('pack', '--codec', 'gzip', root / 'run', root / 'run' / 'nested')
        after = self.cli('inventory', root).stdout
        line = next(l for l in after.splitlines() if l.startswith(str(root / 'run')))
        self.assertIn(' 0 B ', line)


class OriginalDigestTests(unittest.TestCase):
    def test_reads_plain_and_packed_files(self):
        sys.path.insert(0, str(SCRIPT.parent))
        try:
            from pack_artifacts import original_digest
        finally:
            sys.path.pop(0)
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            (root / 'symbols').mkdir()
            data = text(BIG, 'exe').encode()
            (root / 'symbols' / 'exe').write_bytes(data)
            expected = hashlib.sha256(data).hexdigest()
            self.assertEqual(original_digest(root, 'symbols/exe'), expected)
            subprocess.run([sys.executable, str(SCRIPT), 'pack', '--codec', 'gzip', str(root)],
                           check=True, capture_output=True)
            self.assertFalse((root / 'symbols' / 'exe').exists())
            self.assertEqual(original_digest(root, 'symbols/exe'), expected)
            (root / 'symbols' / 'exe.gz').write_bytes(b'corrupt')
            self.assertIsNone(original_digest(root, 'symbols/exe'))
            self.assertIsNone(original_digest(root, 'symbols/absent'))


if __name__ == '__main__':
    unittest.main()
