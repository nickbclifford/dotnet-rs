#!/usr/bin/env python3
"""Validate the retained final static-field Tree Borrows matrix logs."""

from pathlib import Path
import re

root = Path(__file__).resolve().parents[1]
report = (root / 'docs/plans/evidence/29-static-field-bridge.md').read_text()
matrix = report.split('## Final real-context Tree Borrows matrix', 1)[1]
workflow = (root / '.github/workflows/ci.yml').read_text()
logs = root / 'target/miri-plan29-final'


def require(condition, message):
    if not condition:
        raise SystemExit(message)


require('nightly-2026-05-27' in matrix
        and '-Zmiri-tree-borrows -Zmiri-disable-isolation -Zmiri-ignore-leaks' in matrix,
        'final matrix must identify the pinned Tree Borrows configuration')

thread_byref = 'executor::native_substring_tests::operation_thread_static_byref_rejects_retired_owner_and_lease'
object_ref = 'executor::native_substring_tests::static_reference_field_round_trip_and_trace'
thread_rows = re.findall(
    rf'^\| ([^|]+) \| `{re.escape(thread_byref)}` \| ([^|]+) \| ([^|]+) \|$', matrix, re.M)
object_rows = re.findall(
    rf'^\| ([^|]+) \| `{re.escape(object_ref)}` \| ([^|]+) \| ([^|]+) \|$', matrix, re.M)
require(thread_rows == [(
    'Operation-produced thread-static byref through retirement and lease cleanup', '—', '1 passed')],
    'thread-static byref must remain a separate MT-only result row')
require(object_rows == [(
    'Bounded exact-ObjectRef static slot round-trip and tracing', '1 passed', '1 passed')],
    'bounded ObjectRef result must remain a separate ST/MT row')
require('only for exact `Scalar::ObjectRef` static slots' in matrix
        and 'not ObjectRef provenance evidence' in matrix,
        'ObjectRef evidence must retain its bounded scope')

for lane, configuration, expected in [('ST', 'no-features', 26), ('MT', 'multithreading', 27)]:
    seen = set()
    for selector, st, mt in re.findall(r'\| `([^`]+)` \| (1 passed|—) \| (1 passed|—) \|', matrix):
        if (st if lane == 'ST' else mt) == '—':
            continue
        require(selector not in seen, f'{lane}: duplicate {selector}')
        seen.add(selector)
        require(len(re.findall(rf'^\s*- \{{ configuration: {configuration}, group: (?:vm-native|native-bridge), .*selector: {re.escape(selector)} \}}$', workflow, re.M)) == 1,
                f'{lane}: expected one CI entry for {selector}')
        name = selector.rsplit('::', 1)[-1]
        matches = list((logs / lane).glob(f'*-{name}.log'))
        matches += list((logs / 'native-bridge/all').glob(f'{lane}-*-{name}.log'))
        require(len(matches) == 1, f'{lane}: expected one log for {selector}')
        output = matches[0].read_text()
        results = re.findall(r'^test result: (.*)$', output, re.M)
        require(re.findall(r'^running (.*)$', output, re.M) == ['1 test']
                and re.findall(r'^test (\S+) \.\.\.', output, re.M) == [selector]
                and len(results) == 1
                and results[0].startswith('ok. 1 passed; 0 failed; 0 ignored; 0 measured;'),
                f'{matches[0]}: expected exactly one passing test named {selector}')
    require(len(seen) == expected, f'{lane}: expected {expected} selectors, got {len(seen)}')
    print(f'{lane}: verified {expected} exact one-test passes')
