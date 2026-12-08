# Plan 30 final review

The review fixes follow `a483a62c`, the runtime measured in
[the matched ST/MT matrix](30-direct-path-attribution.md). Those measurements and the earlier
full and committed-invocation checks do not validate the changed runtime.

- An initializer activation now owns its parked redirect packet. Its `.cctor` can queue a
  second redirect without colliding with the outer invocation, and the outer operands stay
  traced through collection. Resuming a queued synchronous result advances the caller inside
  production `step`, not in test or caller code.
- `ExecutionEngine::run`, `ExecutionEngine::step` and `VesOps::run` enter the same bounded
  loop. The engine still publishes its instruction ring when yielding or terminating. Abort
  and GC stops are checked before the next non-instruction action or instruction burst.
- Native delivery verifies the exact active caller and return window before rooting the
  reply. The destination test rejects a wrong segment, delivery before a managed child has
  returned, and duplicate delivery; it is selected in both Miri lanes.

`./check.sh --fast` passed on the review runtime: 1,220 ST, 1,568 MT and 1,584 MT
`validation-all` tests. This includes the real managed-caller allocation negative control and
its native positive control. Pinned `nightly-2026-05-27` Tree Borrows passed the nested
initializer redirect, late synchronous yield, and native-destination regressions in both lanes
(6/6). The isolated async intrinsic wiring probe passed both generated dispatch tests in ST and
MT, as well as the scanner diagnostic checks. The CI selector manifest, selector names in compiled
ST/MT test lists, formatting, doc drift and diff checks passed. Regenerating the earlier performance table
from the retained Criterion estimates and fixed-work logs reproduced all 18 rows, and the four
measured binaries matched their SHA-256 and build IDs. The deleted raw Callgrind captures were
not reprocessed.

## Remaining exit work

The slow paths retain committed operands and do not replay the source IL, but they still
re-materialize the operand window and call `dispatch_resolved_method` again after a synchronous
backend yields (`dispatch_pending_invocation`, `dispatch_prepared_call` and
`dispatch_pending_native_call`). A synchronous body may need to retry at its own safepoint;
this should resume the already selected backend, rather than repeat call dispatch. Direct
synchronous intrinsic and P/Invoke success also still flows through instruction-local
`Continue` instead of the destination-driven completion used by the queued and native paths.

Finish the synchronous handoff without changing the synchronous intrinsic facade or allocating
native state for ordinary managed calls. Then run the full matrix and committed-invocation
checks separately on the resulting tree and refresh the matched benchmark evidence before
closing the plan.
