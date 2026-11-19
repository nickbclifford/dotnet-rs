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
postprocess_perf_data() { :; }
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
