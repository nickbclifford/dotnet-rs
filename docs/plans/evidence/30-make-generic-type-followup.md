# Plan 30: MakeGenericType safepoint follow-up

The closure audit of the measured commit `922bae1e53bbf54dfd5c5aa966066dc2f58c0956`
found that synchronous `System.Type.MakeGenericType(Type[])` could consume both operands before
observing a GC stop. With a primed canonical result, a late stop would return `Yield` from the
handler with a shrunken window, which the invocation dispatcher correctly rejected.

The handler now checks readiness before consuming either operand; the dispatcher and its exact
destination/window validation are unchanged. The registered synchronous intrinsic paths that
call `check_gc_safe_point` are this handler and `GetGenericArguments`, which already restores
its receiver on either yield path.

The production direct-IL regression `direct_make_generic_type_resumes_across_gc` primes the
canonical constructed type, invokes the real registered handler with an open generic receiver
and a one-element `Type[]`, forces the existing synchronous safepoint hook, and checks that both
operands are parked without advancing the instruction. It performs a full collection and checks
one backend selection, one driver-owned IP advance, and one correctly constructed type result.
Before the fix the exact MT test failed with `yielded synchronous intrinsic changed its operand
window`; after the fix it passed in ST and MT, natively and under pinned nightly-2026-05-27
Tree Borrows, including the expected safepoint and completion assertions.

The selector is registered in both CI Miri lanes and `scripts/check_committed_invocations.sh`.
The selector manifest, doc-drift, formatting and diff checks passed. The shared
`./check.sh --fast` check, including fixture generation, Clippy and the three shared feature
lanes, exited 0: 1,224 ST, 1,572 MT and 1,588 MT validation-all tests passed. The runtime/test
patch against the measured commit had SHA-256
`c6d4e720f9139abc0245d981f3f0f41d15adb175f451dc4671ca065f488b0d45` before and after checking.
Raw red/green, native/Miri and shared-check logs and the patch are retained host-locally under
`.refactor-orchestrator/plan30-final-artifacts/make-generic-followup/`.

The maintainer approved focused revalidation for this isolated correctness fix instead of
repeating the full 18-pair benchmark matrix. The full shared matrix, previous safety and
allocation gates, and matched performance results in
[the measured-tree evidence](30-step20-final-performance.md) remain evidence for the previous
commit; they are not a new benchmark measurement of this follow-up. The ordinary invocation
dispatch, completion and allocation paths were not changed. The final source was checked with
the focused ST/MT, pinned Miri and shared matrix described above.
