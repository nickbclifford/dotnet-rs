#!/usr/bin/env python3
"""Exercise the capture CLI and recorder without building or sampling a workload."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'profile_perf.sh'


class PerfRecorderTests(unittest.TestCase):
    def test_slice_output_is_joined_in_order(self):
        source = SCRIPT.read_text().split('\nparse_args "$@"\n')[0]
        with tempfile.TemporaryDirectory() as directory:
            command = source + r'''
OUTPUT_DIR="$1"
TMPDIR="$1"
export TMPDIR PROFILE_PERF_INLINE_JOBS=4
PERF_EVENT=cycles
emit_perf_script() {
    if [[ ${2:-} == --time ]]; then
        i=${3#*/}
        printf 'worker 1/1 %s.000: 100 cycles:\n\n' "$i"
    else
        for i in 1 2 3 4; do printf 'worker 1/1 %s.000: 100 cycles:\n\n' "$i"; done
    fi
}
inferno-collapse-perf() { cat "$1"; }
inferno-flamegraph() { :; }
postprocess_perf_data
'''
            result = subprocess.run(['bash', '-c', command, str(SCRIPT), directory],
                                    capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn('retrying inline expansion sequentially', result.stderr)
            physical = (Path(directory) / 'perf.script').read_text()
            self.assertEqual((Path(directory) / 'perf.inline.script').read_text(), physical)

    def test_slice_mismatch_retries_inline_sequentially(self):
        source = SCRIPT.read_text().split('\nparse_args "$@"\n')[0]
        with tempfile.TemporaryDirectory() as directory:
            command = source + r'''
OUTPUT_DIR="$1"
TMPDIR="$1"
export TMPDIR PROFILE_PERF_INLINE_JOBS=4
PERF_EVENT=cycles
emit_perf_script() {
    if [[ ${2:-} == --time ]]; then
        printf 'worker 1/1 1.000: 100 cycles:\n\n'
    else
        printf 'worker 1/1 1.000: 100 cycles:\n\n'
    fi
}
inferno-collapse-perf() { cat "$1"; }
inferno-flamegraph() { :; }
postprocess_perf_data
'''
            result = subprocess.run(['bash', '-c', command, str(SCRIPT), directory],
                                    capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('retrying inline expansion sequentially', result.stderr)
            physical = (Path(directory) / 'perf.script').read_text()
            self.assertEqual((Path(directory) / 'perf.inline.script').read_text(), physical)

    def test_postprocess_runs_both_passes_and_falls_back_on_inline_failure(self):
        source = SCRIPT.read_text().split('\nparse_args "$@"\n')[0]
        with tempfile.TemporaryDirectory() as directory:
            command = source + r'''
OUTPUT_DIR="$1"
PERF_EVENT=cycles
emit_perf_script() {
    if [[ ${2:-} == --no-inline ]]; then
        touch "$OUTPUT_DIR/physical-started"
        for i in {1..100}; do
            [[ -e "$OUTPUT_DIR/inline-started" ]] && break
            sleep .02
        done
        [[ -e "$OUTPUT_DIR/inline-started" ]] || return 1
        echo physical
    else
        touch "$OUTPUT_DIR/inline-started"
        return 1
    fi
}
inferno-collapse-perf() { cat "$1"; }
inferno-flamegraph() { cat "$3" >/dev/null; }
postprocess_perf_data
'''
            result = subprocess.run(['bash', '-c', command, 'test', directory],
                                    cwd=directory, capture_output=True, text=True,
                                    timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('inline-expanded perf script failed', result.stderr)
            self.assertEqual((Path(directory) / 'perf.script').read_text(), 'physical\n')

    def test_user_callchains_and_workload_arguments(self):
        # Load the script's functions; exercise the actual recorder with a fake perf.
        source = SCRIPT.read_text().split('\nparse_args "$@"\n')[0]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            perf = root / 'perf'
            perf.write_text('#!/bin/bash\nprintf "%s\\n" "$@" > "$ARGS_FILE"\n')
            perf.chmod(0o755)
            env = dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}',
                       ARGS_FILE=str(root / 'args'))
            command = source + '''
write_metadata() { :; }
python3() { :; }
process_recording() { :; }
OUTPUT_DIR="$1"
PERF_EVENT=cycles
FREQUENCY=3997
CALL_GRAPH=fp
run_perf /tmp/benchmark arithmetic --bench arithmetic --exact
'''
            subprocess.run(['bash', '-c', command, 'test', directory], env=env,
                           check=True, capture_output=True, text=True)
            self.assertEqual((root / 'args').read_text().splitlines(), [
                'record', '-o', str(root / 'perf.data'), '-e', 'cycles',
                '-F', '3997', '-m', '128', '--call-graph', 'fp',
                '--user-callchains', '--', '/tmp/benchmark', '--bench',
                'arithmetic', '--exact'])


class ProfileCliTests(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.bin = self.root / 'bin'
        self.bin.mkdir()
        self.log = self.root / 'calls.jsonl'
        self.env = dict(os.environ, PATH=f'{self.bin}:{os.environ["PATH"]}',
                        PROFILE_TEST_ROOT=str(self.root))
        self._program('cargo', r"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
root = Path(os.environ['PROFILE_TEST_ROOT'])
with (root / 'calls.jsonl').open('a') as f:
    f.write(json.dumps(['cargo', *sys.argv[1:]]) + '\n')
args = sys.argv[1:]
if args[0] == 'test':
    print(json.dumps({'executable': str(root / 'integration_tests-fake')}, separators=(',', ':')))
else:
    target = args[args.index('--bench') + 1]
    def artifact(name, package, kind, exe):
        return {'reason':'compiler-artifact', 'package_id': package,
                'target': {'name':name, 'kind':[kind]}, 'executable':str(root / exe)}
    pkg = 'path+file:///workspace/crates/dotnet-benchmarks#0.1.0'
    print(json.dumps(artifact(target, pkg, 'bench', 'selected')))
    print(json.dumps(artifact(target + '_extra', pkg, 'bench', 'decoy')))
    print(json.dumps(artifact(target, 'path+file:///workspace/other#0.1.0', 'bench', 'decoy')))
    print(json.dumps(artifact(target, pkg, 'test', 'decoy')))
""")
        self._program('samply', r"""#!/usr/bin/env python3
import json, os, subprocess, sys
from pathlib import Path
root = Path(os.environ['PROFILE_TEST_ROOT'])
if '--version' in sys.argv:
    print('fake samply')
    sys.exit()
args = sys.argv[1:]
with (root / 'calls.jsonl').open('a') as f:
    f.write(json.dumps(['samply', *args]) + '\n')
subprocess.run(args[args.index('--') + 1:], check=True)
""")
        executable = r"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
root = Path(os.environ['PROFILE_TEST_ROOT'])
with (root / 'calls.jsonl').open('a') as f:
    f.write(json.dumps([Path(sys.argv[0]).name, *sys.argv[1:]]) + '\n')
if '--list' in sys.argv:
    print('fixture_match: test')
"""
        for name in ('selected', 'decoy', 'integration_tests-fake'):
            path = self.root / name
            path.write_text(executable)
            path.chmod(0o755)

    def _program(self, name, content):
        path = self.bin / name
        path.write_text(content)
        path.chmod(0o755)

    def run_cli(self, *args):
        return subprocess.run([str(SCRIPT), *args], cwd=self.root, env=self.env,
                              capture_output=True, text=True)

    def calls(self):
        return [json.loads(line) for line in self.log.read_text().splitlines()]

    def test_pre_capture_hook_runs_after_prewarm_and_can_abort(self):
        hook = self.bin / 'idle-check'
        self._program('idle-check', '''#!/usr/bin/env python3
import json, os
from pathlib import Path
with (Path(os.environ['PROFILE_TEST_ROOT']) / 'calls.jsonl').open('a') as f:
    f.write(json.dumps(['idle-check']) + '\\n')
raise SystemExit(1)
''')
        self.env['PROFILE_PERF_PRE_CAPTURE_HOOK'] = str(hook)
        result = self.run_cli('bench', '--name', 'json', '--backend', 'samply')
        self.assertNotEqual(result.returncode, 0)
        calls = self.calls()
        self.assertEqual([call[0] for call in calls], ['cargo', 'selected', 'idle-check'])

    def test_target_selection_features_prewarm_and_forwarding(self):
        result = self.run_cli('bench', '--bench-target', 'metadata_load', '--name',
                              'load_corlib/lazy', '--backend', 'samply', '--features',
                              'bench-instrumentation', '--no-default-features', '--',
                              '--exact', '--measurement-time', '10')
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.calls()
        cargo = calls[0]
        self.assertEqual(cargo[cargo.index('--bench') + 1], 'metadata_load')
        self.assertIn('--no-default-features', cargo)
        self.assertEqual(cargo[cargo.index('--features') + 1], 'bench-instrumentation')
        self.assertEqual([c for c in calls if c[0] == 'selected'], [
            ['selected', 'load_corlib/lazy', '--warm-up-time', '0.3',
             '--measurement-time', '0.3', '--sample-size', '10'],
            ['selected', '--bench', 'load_corlib/lazy', '--sample-size', '30',
             '--exact', '--measurement-time', '10']])
        self.assertFalse(any(c[0] == 'decoy' for c in calls))
        dirs = list((self.root / 'target/perf-traces/bench-metadata_load-load_corlib_lazy').iterdir())
        self.assertEqual(len(dirs), 1)
        metadata = (dirs[0] / 'command.txt').read_text()
        self.assertIn('bench_target: metadata_load\n', metadata)
        self.assertIn(f'executable: {self.root / "selected"}\n', metadata)

    def fake_perf(self):
        self._program('debuginfod-find', '#!/bin/sh\nexit 1\n')
        self._program('readelf', '#!/bin/sh\necho "Build ID: 1234"\n')
        self._program('perf', r"""#!/usr/bin/env python3
import os, subprocess, sys, time
from pathlib import Path
root = Path(os.environ['PROFILE_TEST_ROOT'])
a = sys.argv[1:]
if a[0] == '--version': print('fake perf'); sys.exit()
if a[0] == 'record':
    Path(a[a.index('-o') + 1]).write_bytes(b'valid recording')
    sys.exit(subprocess.run(a[a.index('--') + 1:]).returncode)
if a[0] == 'report': sys.exit()
if a[0] == 'buildid-list':
    print('1234 ' + str(root / 'library')); sys.exit()
if a[0] == 'script':
    if (root / 'block').exists():
        (root / 'processing-started').touch()
        time.sleep(30)
    print('selected 1/1 1.000: 100 cycles:\n\t1234 foo (' + str(root / 'selected') + ')\n')
    sys.exit()
sys.exit(1)
""")

    def test_combined_and_split_replay_mismatch_and_retry(self):
        import signal
        import time
        self.fake_perf()
        (self.root / 'library').write_bytes(b'library symbols')
        combined = self.root / 'combined'
        result = self.run_cli('bench', '--backend', 'perf', '--output-dir', str(combined),
                              '--name', 'arithmetic', '--', '--exact')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((combined / 'processed.json').is_file())
        self.assertTrue((combined / 'perf.script').is_file())
        record = self.root / 'record'
        result = self.run_cli('bench', '--backend', 'perf', '--record-only', '--output-dir', str(record),
                              '--name', 'arithmetic', '--', '--exact')
        self.assertEqual(result.returncode, 0, result.stderr)
        manifest = record / 'recording.json'
        self.assertTrue(manifest.is_file())
        self.assertFalse((record / 'perf.script').exists())
        def replay(name):
            return self.run_cli('process', '--manifest', str(manifest), '--output-dir', str(self.root / name))
        raw = record / 'perf.data'
        raw.write_bytes(b'changed')
        self.assertIn('checksum mismatch', replay('bad-raw').stderr)
        raw.write_bytes(b'valid recording')
        library = self.root / 'library'
        original = library.read_bytes()
        library.write_bytes(b'changed')
        self.assertIn('symbol mismatch', replay('bad-symbol').stderr)
        library.write_bytes(original)
        (self.root / 'block').touch()
        interrupted = subprocess.Popen([str(SCRIPT), 'process', '--manifest', str(manifest),
                                        '--output-dir', str(self.root / 'interrupted')],
                                       cwd=self.root, env=self.env, stdout=subprocess.DEVNULL,
                                       stderr=subprocess.DEVNULL, start_new_session=True)
        for _ in range(100):
            if (self.root / 'processing-started').exists(): break
            time.sleep(.05)
        self.assertTrue((self.root / 'processing-started').exists())
        os.killpg(interrupted.pid, signal.SIGTERM)
        interrupted.wait(timeout=5)
        self.assertFalse((self.root / 'interrupted' / 'processed.json').exists())
        (self.root / 'block').unlink()
        result = replay('retry')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual((combined / 'perf.script').read_text(), (self.root / 'retry' / 'perf.script').read_text())
        self.assertEqual((combined / 'perf.inline.script').read_text(), (self.root / 'retry' / 'perf.inline.script').read_text())
        self.assertTrue((self.root / 'retry' / 'processed.json').is_file())

    def test_help_describes_target_selection(self):
        result = self.run_cli('--help')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('--bench-target <target>', result.stdout)
        self.assertIn('bench mode only (default: end_to_end)', result.stdout)
        self.assertIn('bench-<target>-<name>', result.stdout)
        self.assertFalse(self.log.exists())

    def test_target_with_explicit_output_dir_and_profile(self):
        output = self.root / 'chosen-output'
        result = self.run_cli('bench', '--bench-target', 'metadata_load', '--name',
                              'load_corlib/lazy', '--backend', 'samply', '--profile',
                              'bench-fat', '--output-dir', str(output), '--no-prewarm')
        self.assertEqual(result.returncode, 0, result.stderr)
        cargo = self.calls()[0]
        self.assertEqual(cargo[cargo.index('--profile') + 1], 'bench-fat')
        metadata = (output / 'command.txt').read_text()
        self.assertIn('bench_target: metadata_load\n', metadata)
        self.assertIn('cargo_profile: bench-fat\n', metadata)
        self.assertFalse((self.root / 'target/perf-traces').exists())

    def test_default_target_and_no_prewarm(self):
        result = self.run_cli('bench', '--name', 'json', '--backend', 'samply', '--no-prewarm')
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.calls()
        self.assertEqual(calls[0][calls[0].index('--bench') + 1], 'end_to_end')
        self.assertEqual(len([c for c in calls if c[0] == 'selected']), 1)
        self.assertTrue((self.root / 'target/perf-traces/bench-end_to_end-json').is_dir())

    def test_fixture_remains_available(self):
        result = self.run_cli('fixture', '--name', 'fixture_match', '--backend', 'samply',
                              '--features', 'validation-all', '--', '--ignored')
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.calls()
        self.assertEqual(calls[0][0:2], ['cargo', 'test'])
        self.assertIn('validation-all', calls[0])
        exe_calls = [c for c in calls if c[0] == 'integration_tests-fake']
        self.assertEqual(exe_calls[0][1:], ['--list'])
        self.assertEqual(exe_calls[1:], [
            ['integration_tests-fake', 'fixture_match', '--exact', '--nocapture', '--test-threads=1', '--ignored'],
            ['integration_tests-fake', 'fixture_match', '--exact', '--nocapture', '--test-threads=1', '--ignored']])

    def test_invalid_target_rejected_before_build(self):
        for args in [('bench', '--bench-target'), ('bench', '--bench-target', ''),
                     ('bench', '--bench-target', '--name', 'json'),
                     ('bench', '--bench-target', '../bad'),
                     ('fixture', '--bench-target', 'metadata_load')]:
            with self.subTest(args=args):
                result = self.run_cli(*args)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('bench', result.stderr)
                self.assertFalse(self.log.exists())

    def test_missing_or_ambiguous_artifact_is_rejected(self):
        source = SCRIPT.read_text().split('\nparse_args "$@"\n')[0]
        pkg = 'path+file:///workspace/crates/dotnet-benchmarks#0.1.0'
        artifact = lambda exe: {'reason': 'compiler-artifact', 'package_id': pkg,
                                'target': {'name': 'metadata_load', 'kind': ['bench']},
                                'executable': exe}
        for messages in [[], [artifact('/one'), artifact('/two')]]:
            path = self.root / 'artifacts.jsonl'
            path.write_text(''.join(json.dumps(m) + '\n' for m in messages))
            result = subprocess.run(['bash', '-c', source + '\nextract_bench_executable "$1" metadata_load',
                                     'test', str(path)], capture_output=True, text=True)
            self.assertNotEqual(result.returncode, 0)
            self.assertIn('expected one executable', result.stderr)


if __name__ == '__main__':
    unittest.main()
