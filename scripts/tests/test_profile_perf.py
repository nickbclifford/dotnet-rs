#!/usr/bin/env python3
"""Exercise the capture CLI and recorder without building or sampling a workload."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

SCRIPT = Path(__file__).resolve().parents[1] / 'profile_perf.sh'
PACK = SCRIPT.with_name('pack_artifacts.py')


def path_without_collapse_tools():
    """PATH minus any directory holding a real stack-collapse tool."""
    return os.pathsep.join(
        d for d in os.environ['PATH'].split(os.pathsep)
        if not any((Path(d) / t).exists() for t in ('inferno-collapse-perf', 'stackcollapse-perf.pl')))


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
inferno-collapse-perf() { cat "$@"; }
inferno-flamegraph() { :; }
postprocess_perf_data
'''
            result = subprocess.run(['bash', '-c', command, str(SCRIPT), directory],
                                    capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertNotIn('retrying inline expansion sequentially', result.stderr)
            physical = (Path(directory) / 'perf.script').read_text()
            self.assertEqual(physical.count('cycles:'), 4)
            self.assertEqual((Path(directory) / 'stacks.folded').read_text(), physical)
            self.assertFalse((Path(directory) / 'perf.inline.script').exists())
            # Only the compressed slices and the header digests were in TMPDIR, and they are gone.
            self.assertEqual(sorted(p.name for p in Path(directory).glob('perf-*')), [])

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
inferno-collapse-perf() { cat "$@"; }
inferno-flamegraph() { :; }
postprocess_perf_data
'''
            result = subprocess.run(['bash', '-c', command, str(SCRIPT), directory],
                                    capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('retrying inline expansion sequentially', result.stderr)
            physical = (Path(directory) / 'perf.script').read_text()
            self.assertEqual((Path(directory) / 'stacks.folded').read_text(), physical)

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
inferno-collapse-perf() { cat "$@"; }
inferno-flamegraph() { cat "$3" >/dev/null; }
postprocess_perf_data
'''
            result = subprocess.run(['bash', '-c', command, 'test', directory],
                                    cwd=directory, capture_output=True, text=True,
                                    timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('inline-expanded perf script failed', result.stderr)
            self.assertEqual((Path(directory) / 'perf.script').read_text(), 'physical\n')
            self.assertEqual((Path(directory) / 'stacks.folded').read_text(), 'physical\n')

    def test_inline_pass_is_skipped_without_a_collapse_tool(self):
        source = SCRIPT.read_text().split('\nparse_args "$@"\n')[0]
        with tempfile.TemporaryDirectory() as directory:
            command = source + r'''
OUTPUT_DIR="$1"
PERF_EVENT=cycles
emit_perf_script() {
    echo "$*" >> "$OUTPUT_DIR/emitted"
    printf 'worker 1/1 1.000: 100 cycles:\n\n'
}
postprocess_perf_data
'''
            env = dict(os.environ, PATH=path_without_collapse_tools())
            result = subprocess.run(['bash', '-c', command, str(SCRIPT), directory], env=env,
                                    capture_output=True, text=True, timeout=10)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertIn('no flamegraph tool found', result.stdout)
            self.assertEqual((Path(directory) / 'emitted').read_text().split(),
                             [f'{directory}/perf.data', '--no-inline'])
            self.assertFalse((Path(directory) / 'stacks.folded').exists())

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

    def test_record_compresses_when_perf_has_zstd(self):
        source = SCRIPT.read_text().split('\nparse_args "$@"\n')[0]
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            perf = root / 'perf'
            perf.write_text('#!/bin/bash\n'
                            'if [[ $1 == version ]]; then echo "                  zstd: [ on  ]  # HAVE_ZSTD_SUPPORT"; exit; fi\n'
                            'printf "%s\\n" "$@" > "$ARGS_FILE"\n')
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
run_perf /tmp/benchmark arithmetic --bench arithmetic
'''
            subprocess.run(['bash', '-c', command, 'test', directory], env=env,
                           check=True, capture_output=True, text=True)
            args = (root / 'args').read_text().splitlines()
            self.assertEqual(args[:4], ['record', '-o', str(root / 'perf.data'), '-z'])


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
with (root / 'cargo-env.jsonl').open('a') as f:
    f.write(json.dumps({k: v for k, v in os.environ.items()
                        if k in ('DOTNET_TEST_FILTER', 'CARGO_TARGET_DIR')}) + '\n')
args = sys.argv[1:]
if args[0] == 'test':
    print(json.dumps({'executable': str(root / 'integration_tests-fake')}, separators=(',', ':')))
elif args[0] == 'build':
    print(json.dumps({'executable': str(root / 'tools' / 'dnprof')}, separators=(',', ':')))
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
with (root / 'env.jsonl').open('a') as f:
    f.write(json.dumps({k: v for k, v in os.environ.items()
                        if k.startswith(('DOTNET_RS_PROFILE', 'CARGO_TARGET_DIR', 'CRITERION_HOME'))}) + '\n')
if '--list' in sys.argv and '--bench' in sys.argv:
    print('json: benchmark\n\nlinq_pipeline: benchmark\n\nef_inmemory: benchmark\n')
elif '--list' in sys.argv:
    # libtest lists only the ignored tests under --ignored.
    variable = 'FAKE_IGNORED_TESTS' if '--ignored' in sys.argv else 'FAKE_TESTS'
    for name in filter(None, os.environ.get(variable, 'fixture_match' if variable == 'FAKE_TESTS' else '').split(',')):
        print(f'{name}: test')
    print('\n2 tests, 0 benchmarks')
# Stand in for the recorder: one capture per recording process (FAKE_CAPTURES of them).
if 'DOTNET_RS_PROFILE' in os.environ:
    for pid in range(os.getpid(), os.getpid() + int(os.environ.get('FAKE_CAPTURES', '1'))):
        Path(os.environ['DOTNET_RS_PROFILE'].replace('{pid}', str(pid))).write_text('{}')
"""
        for name in ('selected', 'decoy', 'integration_tests-fake'):
            path = self.root / name
            path.write_text(executable)
            path.chmod(0o755)

    def fake_dnprof(self):
        tools = self.root / 'tools'
        tools.mkdir()
        path = tools / 'dnprof'
        path.write_text(r"""#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
root = Path(os.environ['PROFILE_TEST_ROOT'])
with (root / 'calls.jsonl').open('a') as f:
    f.write(json.dumps(['dnprof', *sys.argv[1:]]) + '\n')
command = sys.argv[1]
capture = Path(next(a for a in sys.argv[2:] if not a.startswith('-')))
if command == 'summary':
    print(f'capture {capture.name}')
    print('quality 10 samples')
    print('         uncut-roots=0 dropped-markers=0')
    print()
    print('table row')
elif command == 'firefox':
    capture.with_name(capture.stem + '.firefox.json').write_text('{}')
elif command == 'folded':
    Path(sys.argv[sys.argv.index('-o') + 1]).write_text(os.environ.get('FAKE_FOLDED', 'main;f 1\n'))
""")
        path.chmod(0o755)
        self._program('inferno-flamegraph', '#!/bin/sh\necho "<svg/>"\n')

    def environments(self):
        return [json.loads(line) for line in (self.root / 'env.jsonl').read_text().splitlines()]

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
        self._program('inferno-collapse-perf', '#!/bin/sh\ncat "$@"\n')
        self._program('inferno-flamegraph', '#!/bin/sh\necho "<svg/>"\n')
        (self.root / 'library').write_bytes(b'library symbols')
        combined = self.root / 'combined'
        result = self.run_cli('bench', '--backend', 'perf', '--output-dir', str(combined),
                              '--name', 'arithmetic', '--', '--exact')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((combined / 'processed.json').is_file())
        self.assertTrue((combined / 'perf.script').is_file())
        self.assertTrue((combined / 'artifacts.json').is_file())
        self.assertFalse((combined / 'perf.inline.script').exists())
        processed = json.loads((combined / 'processed.json').read_text())
        self.assertIn('stacks.folded', processed['outputs'])
        self.assertNotIn('artifacts.json', processed['outputs'])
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
        self.assertEqual((combined / 'stacks.folded').read_text(), (self.root / 'retry' / 'stacks.folded').read_text())
        self.assertTrue((self.root / 'retry' / 'processed.json').is_file())

    def test_packed_recording_replays(self):
        self.fake_perf()
        (self.root / 'library').write_bytes(b'library symbols')
        record = self.root / 'record'
        result = self.run_cli('bench', '--backend', 'perf', '--record-only', '--output-dir', str(record),
                              '--name', 'arithmetic', '--', '--exact')
        self.assertEqual(result.returncode, 0, result.stderr)
        # The fake symbols are small; pack them anyway, as a real executable would be.
        subprocess.run(['python3', str(PACK), 'pack', '--min-size', '0', str(record)], check=True,
                       capture_output=True, text=True)
        stored = [p for p in (record / 'symbols').iterdir()]
        self.assertTrue(stored and all(p.suffix in ('.zst', '.gz') for p in stored), stored)
        self.assertTrue((record / 'perf.data').is_file())
        manifest = record / 'recording.json'
        result = self.run_cli('process', '--manifest', str(manifest), '--output-dir', str(self.root / 'replay'))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue((self.root / 'replay' / 'processed.json').is_file())
        stored[0].chmod(0o644)
        stored[0].write_bytes(b'corrupt')
        result = self.run_cli('process', '--manifest', str(manifest), '--output-dir', str(self.root / 'corrupt'))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('missing or changed retained', result.stderr)

    def test_vm_backend_packs_large_outputs(self):
        self.fake_dnprof()
        self.env['FAKE_FOLDED'] = 'main;f 1\n' * 10000
        output = self.root / 'packed'
        result = self.run_cli('fixture', '--backend', 'vm', '--name', 'fixture_match',
                              '--output-dir', str(output))
        self.assertEqual(result.returncode, 0, result.stderr)
        entries = json.loads((output / 'artifacts.json').read_text())['entries']
        self.assertEqual(sorted(entries), ['stacks-vm.folded', 'stacks.folded'])
        self.assertEqual(entries['stacks.folded']['rule'], 'large')
        self.assertFalse((output / 'stacks.folded').exists())
        self.assertTrue((output / entries['stacks.folded']['stored']).is_file())
        self.assertIn(f'[profile] Firefox Profiler: load {output}/capture.firefox.json', result.stdout)
        verify = subprocess.run(['python3', str(PACK), 'verify', str(output)], capture_output=True, text=True)
        self.assertEqual(verify.returncode, 0, verify.stderr)

        plain = self.root / 'plain'
        result = self.run_cli('fixture', '--backend', 'vm', '--name', 'fixture_match',
                              '--output-dir', str(plain), '--no-pack')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertFalse((plain / 'artifacts.json').exists())
        self.assertTrue((plain / 'stacks.folded').is_file())

    def test_vm_backend_refuses_a_packed_capture_directory(self):
        self.fake_dnprof()
        output = self.root / 'reused'
        output.mkdir()
        (output / 'capture.json.zst').write_bytes(b'')
        result = self.run_cli('fixture', '--backend', 'vm', '--name', 'fixture_match',
                              '--output-dir', str(output))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('recording output already exists', result.stderr)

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

    def test_vm_backend_bench_lane_and_exports(self):
        self.fake_dnprof()
        # A caller's own DOTNET_RS_PROFILE must not reach the prewarm.
        self.env['DOTNET_RS_PROFILE'] = str(self.root / 'stray.json')
        output = self.root / 'vm'
        result = self.run_cli('bench', '--backend', 'vm', '--name', 'json', '--output-dir',
                              str(output), '--', '--exact')
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.calls()
        self.assertEqual(calls[0], ['cargo', 'build', '--release', '-p', 'dotnet-profiler-cli',
                                    '--message-format=json'])
        cargo = calls[1]
        self.assertEqual(cargo[:2], ['cargo', 'bench'])
        self.assertEqual(cargo[cargo.index('--features') + 1], 'profiler')
        self.assertEqual([c for c in calls if c[0] == 'selected'], [
            ['selected', 'json', '--warm-up-time', '0.3', '--measurement-time', '0.3',
             '--sample-size', '10'],
            ['selected', '--bench', 'json', '--profile-time', '10', '--exact']])
        self.assertEqual([c[1:] for c in calls if c[0] == 'dnprof'], [
            ['summary', str(output / 'capture.json')],
            ['firefox', str(output / 'capture.json')],
            ['folded', str(output / 'capture.json'), '-o', str(output / 'stacks.folded')],
            ['folded', '--vm-only', str(output / 'capture.json'), '-o',
             str(output / 'stacks-vm.folded')]])
        lane = self.root / 'target' / 'vm-profiler'
        prewarm, capture = self.environments()
        self.assertEqual(prewarm, {'CARGO_TARGET_DIR': str(lane),
                                   'CRITERION_HOME': str(lane / 'criterion')})
        self.assertEqual(capture, {'CARGO_TARGET_DIR': str(lane),
                                   'CRITERION_HOME': str(lane / 'criterion'),
                                   'DOTNET_RS_PROFILE': str(output / 'capture-{pid}.json'),
                                   'DOTNET_RS_PROFILE_HZ': '1000'})
        for name in ('capture.json', 'capture.firefox.json', 'summary.txt', 'stacks.folded',
                     'flamegraph.svg', 'stacks-vm.folded', 'flamegraph-vm.svg', 'record.log'):
            self.assertTrue((output / name).is_file(), name)
        self.assertEqual(list(output.glob('capture-*.json')), [])
        quality = (output / 'quality.txt').read_text().splitlines()
        self.assertEqual(quality, [
            f'[quality] backend=vm capture={output}/capture.json',
            '[quality] capture capture.json',
            '[quality] quality 10 samples',
            '[quality]          uncut-roots=0 dropped-markers=0'])
        self.assertIn('[quality] quality 10 samples', result.stderr)
        metadata = (output / 'command.txt').read_text()
        for line in ('backend: vm', 'raw_artifact: capture.json',
                     'firefox_profiler_artifact: capture.firefox.json', 'frequency: 1000',
                     'features: profiler', 'profile_time: 10', 'perf_event: <not applicable>',
                     f'cargo_target_dir: {lane}', f'dnprof: {self.root / "tools" / "dnprof"}'):
            self.assertIn(line + '\n', metadata)
        self.assertFalse((self.root / 'stray.json').exists())

    def test_vm_backend_options(self):
        self.fake_dnprof()
        result = self.run_cli('bench', '--backend', 'vm', '--name', 'json', '--features',
                              'bench-instrumentation', '--frequency', '250', '--alloc-bytes',
                              '0', '--sample-size', '5', '--no-prewarm')
        self.assertEqual(result.returncode, 0, result.stderr)
        calls = self.calls()
        self.assertEqual(calls[1][calls[1].index('--features') + 1], 'bench-instrumentation,profiler')
        self.assertEqual([c for c in calls if c[0] == 'selected'],
                         [['selected', '--bench', 'json', '--sample-size', '5']])
        environment, = self.environments()
        self.assertEqual(environment['DOTNET_RS_PROFILE_HZ'], '250')
        self.assertEqual(environment['DOTNET_RS_PROFILE_ALLOC_BYTES'], '0')

    def test_vm_backend_fixture_and_several_processes(self):
        self.fake_dnprof()
        self.env['FAKE_CAPTURES'] = '2'
        output = self.root / 'fixture'
        result = self.run_cli('fixture', '--backend', 'vm', '--name', 'fixture_match',
                              '--output-dir', str(output))
        self.assertEqual(result.returncode, 0, result.stderr)
        cargo = [c for c in self.calls() if c[0] == 'cargo']
        self.assertEqual(cargo[1][:2], ['cargo', 'test'])
        self.assertEqual(cargo[1][cargo[1].index('--features') + 1], 'profiler')
        captures = sorted(output.glob('capture-*.json'))
        captures = [c for c in captures if not c.name.endswith('.firefox.json')]
        self.assertEqual(len(captures), 2)
        for capture in captures:
            stem = capture.stem
            for name in (f'{stem}.firefox.json', f'{stem}.summary.txt', f'{stem}.stacks.folded',
                         f'{stem}.stacks-vm.folded', f'{stem}.flamegraph-vm.svg'):
                self.assertTrue((output / name).is_file(), name)
        self.assertFalse((output / 'capture.json').exists())
        self.assertEqual((output / 'quality.txt').read_text().count('backend=vm'), 2)
        self.assertIn(f'[profile] Firefox Profiler: 2 profiles, one per process, in {output};',
                      result.stdout)

    def test_vm_backend_skips_flamegraphs_without_samples(self):
        self.fake_dnprof()
        self.env['FAKE_FOLDED'] = ''
        output = self.root / 'empty'
        result = self.run_cli('fixture', '--backend', 'vm', '--name', 'fixture_match',
                              '--output-dir', str(output))
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('no CPU samples', result.stdout)
        self.assertTrue((output / 'stacks.folded').is_file())
        self.assertEqual(list(output.glob('*.svg')), [])
        self.assertTrue((output / 'capture.firefox.json').is_file())

    def test_vm_backend_requires_a_capture(self):
        self.fake_dnprof()
        self.env['FAKE_CAPTURES'] = '0'
        result = self.run_cli('fixture', '--backend', 'vm', '--name', 'fixture_match')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('no capture was written', result.stderr)

    def test_vm_backend_rejects_other_backends_options(self):
        for args in [('bench', '--backend', 'vm', '--record-only'),
                     ('bench', '--backend', 'vm', '--call-graph', 'fp'),
                     ('bench', '--backend', 'vm', '--event', 'instructions'),
                     ('bench', '--backend', 'samply', '--alloc-bytes', '4096'),
                     ('bench', '--backend', 'vm', '--alloc-bytes', 'many'),
                     ('fixture', '--backend', 'vm', '--profile-time', '5'),
                     ('bench', '--backend', 'vm', '--profile-time', '5', '--sample-size', '10'),
                     ('bench', '--backend', 'vm', '--profile-time', 'long')]:
            with self.subTest(args=args):
                result = self.run_cli(*args, '--name', 'json')
                self.assertNotEqual(result.returncode, 0)
                self.assertIn('error: ', result.stderr)
                self.assertFalse(self.log.exists())

    def fixture_names(self):
        fixtures = SCRIPT.parents[1] / 'crates/dotnet-cli/tests/fixtures'
        return sorted(str(p.relative_to(fixtures).with_suffix('')) for p in fixtures.rglob('*.cs'))

    def test_list_fixtures_reads_the_source_tree(self):
        result = self.run_cli('fixture', '--list')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(), self.fixture_names())
        self.assertIn('basic/system_text_json_42', result.stdout.splitlines())
        result = self.run_cli('fixture', '--list', 'basic_42')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout.splitlines(),
                         [n for n in self.fixture_names() if 'basic_42' in n])
        self.assertIn('threading/event_basic_42', result.stdout.splitlines())
        self.assertFalse(self.log.exists())
        self.assertFalse((self.root / 'target').exists())

    def test_list_bench_cases_builds_the_target(self):
        result = self.run_cli('bench', '--bench-target', 'end_to_end', '--list', 'inmemory')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, 'ef_inmemory\n')
        calls = self.calls()
        self.assertEqual(calls[0][:2], ['cargo', 'bench'])
        self.assertEqual(calls[0][calls[0].index('--profile') + 1], 'profiling')
        self.assertEqual(calls[1:], [['selected', '--bench', '--list']])
        self.assertFalse((self.root / 'target/perf-traces').exists())
        result = self.run_cli('bench', '--backend', 'vm', '--list')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, 'json\nlinq_pipeline\nef_inmemory\n')
        cargo = self.calls()[2]
        self.assertEqual(cargo[cargo.index('--features') + 1], 'profiler')
        lane = json.loads((self.root / 'cargo-env.jsonl').read_text().splitlines()[1])
        self.assertEqual(lane['CARGO_TARGET_DIR'], str(self.root / 'target/vm-profiler'))

    def test_list_rejections(self):
        for args, message in [(('fixture', '--list', '--name', 'json'), 'not --name'),
                              (('fixture', '--list', 'no-such-fixture'), 'nothing to list'),
                              (('process', '--list'), 'process')]:
            with self.subTest(args=args):
                result = self.run_cli(*args)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertFalse(self.log.exists())

    def test_fixture_exact_selection_resolves_overlapping_names(self):
        self.env['FAKE_TESTS'] = ('integration_tests_impl::fixtures::basic_basic_42,'
                                  'integration_tests_impl::fixtures::threading_event_basic_42')
        result = self.run_cli('fixture', '--name', 'basic_42', '--backend', 'samply')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('found 2', result.stderr)
        self.assertIn('--name <category>/<name>', result.stderr)
        self.log.unlink()
        (self.root / 'cargo-env.jsonl').unlink()
        result = self.run_cli('fixture', '--name', 'basic/basic_42', '--backend', 'samply')
        self.assertEqual(result.returncode, 0, result.stderr)
        filters = [json.loads(line)['DOTNET_TEST_FILTER']
                   for line in (self.root / 'cargo-env.jsonl').read_text().splitlines()]
        self.assertEqual(filters, ['basic/basic_42'])
        runs = [c for c in self.calls() if c[0] == 'integration_tests-fake' and '--exact' in c]
        self.assertEqual([c[1] for c in runs], ['integration_tests_impl::fixtures::basic_basic_42'] * 2)
        self.assertTrue((self.root / 'target/perf-traces/fixture-basic_basic_42').is_dir())
        result = self.run_cli('fixture', '--name', 'basic/no_such_fixture_42', '--backend', 'samply')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('no fixture basic/no_such_fixture_42', result.stderr)

    def test_ignored_fixture_is_rejected_unless_requested(self):
        self.env['FAKE_IGNORED_TESTS'] = 'fixture_match'
        result = self.run_cli('fixture', '--name', 'fixture_match', '--backend', 'samply')
        self.assertNotEqual(result.returncode, 0)
        self.assertIn('#[ignore]', result.stderr)
        self.assertIn('--include-ignored', result.stderr)
        self.assertFalse(any('--exact' in c for c in self.calls()))
        result = self.run_cli('fixture', '--name', 'fixture_match', '--backend', 'samply',
                              '--', '--include-ignored')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(any('--exact' in c for c in self.calls()))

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
