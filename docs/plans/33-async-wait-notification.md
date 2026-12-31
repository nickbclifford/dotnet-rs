# Consolidate VM wait registration and notification

**Status:** Complete; the measured affinity-dependent performance tradeoff is accepted.

The wait handoff and correctness implementation is validated. The maintainer accepted the repeatable one-core contended synchronization slowdown in light of the measured four-core improvement and notification/progress benefits; its root cause remains unresolved. No safe, isolated optimization has been shown to remove its cost without weakening notification ordering or scheduler progress. The measurements, limits and decision are recorded in [the Plan 33 scheduling exit evidence](evidence/33-scheduling-exit.md).

**Outcome:** A parked executor wakes when its registered condition, deadline or scheduler
service needs attention, without relying on periodic polling for ordinary progress; only
the authoritative VM probe can complete the outstanding effect.

**Dependencies:** plans 29–31 establish the operation/invocation protocol; plan 32 makes
the engine publish owned park tickets and scheduling outcomes. Use that boundary rather
than reintroducing executor inspection of activation stacks. Plan 34 owns optional measured
performance improvements to the resulting runtime.

## Problem and scope

The async runtime review (`docs/async-runtime-review.html`, deleted after plans 29–35 completed; last present at commit `5ff1f750`)
proposes combining notification and wait registration while leaving individual condition
semantics with their owners. Today `PendingWait::sleep_action` and `NativeWaitSleep::wait`
in `stack/native_effects.rs` select monitor and event epochs, deadline sleeps, blind
finalizer sleeps and `NativeInitSleeper` implementations (also used by thread joins and
canonical requests). `Executor::run_inner` clips these waits to a 1–10 ms interval.
In particular, a `ThreadCompletionSleeper` with no published completion polls for one
millisecond; the idle finalizer owner waits on the canonical queue even though finalizer
publication, abort or a GC stop can also require attention. Worker foreground waiting and
pool idle waiting also poll. These intervals supply liveness for notifications that do not
reach the wait currently in use; deleting the intervals without providing those wake paths
would introduce hangs.

Consolidate host parking for VM effects and the scheduler's idle paths. Preserve the
condition protocols established by [plan 08 slice 5](08-async-effects/slice-5-condition-waits.md),
[plan 10](10-async-effects-hardening.md), [plan 12](12-managed-threading-intrinsics.md),
[plan 20](20-gc-handles-and-finalizer-thread.md) and
[plan 26](26-thread-lifecycle-and-multicast-fallback.md). In particular, this is not a
unified monitor/event arbitration algorithm, a change to ownership or fairness, a new
guest threading feature, an arbitrary host-future executor, a host I/O implementation, or
migration of managed threads between OS threads. Keep the single outstanding effect per
operation, generation-checked replies and restricted polling/VM-access premises. No Tokio
or other external scheduler. Keep ST and MT guest behavior (including ST deadlock reporting).
Do not redesign STW or retired-arena ownership; their existing locked handshakes remain
authoritative and receive the necessary scheduler wake integration.

## Design

Use one host wake endpoint per executor and a small owned subscription to it at each
relevant notification source. A source may be an existing service-wide change stream
(e.g. the worker registry) rather than one subscription per object. Prefer source-local
fanout over broadcasting every uncontended monitor exit to every executor. Use the
`dotnet_utils::sync` synchronization/feature adapters; integrate the synchronization
state into their Loom model. The following names describe proposed roles, not existing
interfaces:

- **Wake endpoint:** plain host state, a mutex protecting a monotonic change sequence and
  a condvar. Notification increments the sequence (checked, not wrapping) under this
  mutex, then signals. Duplicate/coalesced wakes only cause rechecks. Keep the mutex
  independent of GC and service state; the sleeper never acquires a service lock while
  holding it. A closing endpoint cannot be reused as another executor's wake identity.
- **Subscription:** a removable, unique registration in a source's state/notification
  list, with a weak endpoint reference or otherwise bounded lifetime. A source publishes
  its state before notification; subscriber snapshots taken under its state lock include
  existing registrations. Notification can run after dropping that lock if it uses a
  snapshot taken before release. No callback enters the engine. Registration/removal and
  publication have defined ordering under source synchronization; a publisher racing
  removal may signal the old endpoint, harmlessly. No source retains an activation,
  `Gc`, branded pointer or live arena lease. Avoid a reference cycle between service
  state and endpoint. No listener allocation or wake mutex traffic on the uncontended
  ready path when there are no subscribers.
- **Park ticket:** plan 32's non-GC-owned ticket becomes a wake endpoint reference,
  observed sequence and optional absolute `Instant` deadline, with identity for the
  originating segment/activation and effect generation. The driver still owns
  `PendingWait` (including semantic registration, rooted operands and subscription).
  The executor cannot complete a suspended operation by consuming a ticket. A new
  activation/effect or segment switch invalidates the old ticket; never interpret an
  old notification as a grant. Scheduler/idle tickets use the same endpoint with
  explicitly enumerated service predicates instead of an effect result.

Observe the sequence *before* probing the predicates of the turn, including GC, abort,
runnable finalizer/canonical work and the pending condition. For a condition's first
failed probe, subscribe and recheck the condition before publishing Park; a publisher
before subscription is caught by the recheck, one after registration by the endpoint.
For subsequent probes, retain the subscription and sample before checking again.
This is equivalent to the existing probe/register/recheck protocol, not a readiness
check followed by an unconditional sleep. The control sources needed by that executor
are registered before the first observation. Ensure service work checked earlier in the
turn is either exhausted, explicitly runnable on the next turn, or represented by a
source that will notify; a bounded service batch with remaining items cannot park.

The host wait locks the endpoint and blocks only while the observed sequence still
matches and the deadline has not expired, with the condvar atomically releasing that
mutex. Notification between the final check and host sleep changes the sequence; after
the check inside the mutex it cannot miss the atomic release-and-wait. Return to the
scheduler on a change, timeout or spurious wake; check stop, abort and service work
again before running guest work or emitting an effect reply. Do not reset the deadline
after notification, GC or finalizer interruption. Where a service phase changes the
applicable deadline (monitor reacquisition), derive the sleep deadline from that phase,
not from a new timeout. Expiration is a reason to recheck, not a synthetic result.

Only the endpoint's internal condvar mutex may be held for the wait; all service locks,
mutation, GC guards, poll access, foreign references and arena leases have ended. Lock
order is service state to endpoint for notification (or notify from snapshots without
the source lock); never endpoint to service. Use existing synchronization and trace
root ownership, not unchecked Send/Sync or lifetime erasure. `NativeControl` remains
the reply authority. On completion, cancellation, host error, terminal budget exhaustion or
engine teardown, drop subscriptions and the actual wait registration independently;
a wake racing disposal cannot reinsert a wait or modify a mailbox. On a GC stop,
`release_initializer_waits` must drop initializer wait-graph edges, including the
parked finalizer caller's edges, before entering `safe_point`. Re-probe the initializer
cycle and state after resumption, rather than treating the stop or subscription drop
as successful initialization. Retain the current stop/reprobe contract for joins and
canonical waits, including their unchanged deadlines and interest cleanup. Other
semantic waits stay rooted through collection as today.

The ST host parker has no concurrent guest producer. It may sleep to a finite deadline
or await an external abort for an admissible sleep; runnable finalizer or other
scheduler work takes precedence. Preserve ST's existing logical finalizer identity,
restrictions on automatic finalizers, forced-finalizer behavior and impossible
monitor/event/initializer deadlock errors; don't replace these with an unbounded host
wait or declare a wait successful because no producer exists. `AbortSignal` is Send/Sync
even in ST: its notification must use an actual host-thread-safe signal (the ST guest
lock/condvar stand-ins are insufficient). Keep this boundary narrow in the host
synchronization adapter and test its MT/Loom equivalent.

## Enabled implementation slices

### 1. Control wake sources and deadline sleeps

Introduce the endpoint and attach it to executor lifetime before registering with
the thread manager. Make `AbortSignal::request_abort` and all stop-request publication
paths in `threading/basic.rs` (including a contending collection initiator reasserting
the request) wake registered executors. Publication precedes signaling; registration
and the first probe cover already-requested stop/abort. Remove the endpoint on
unregistration and close it on teardown without taking a retained arena out of
service prematurely. Keep the GC coordinator's command/resume handshake separate.
An executor asleep in an effect is still a registered mutator until it enters the
existing safepoint protocol; sleeping is not a GC acknowledgment.

Enable this path first for `PendingWait::Sleep` with the original absolute deadline
or no deadline for infinite sleep. Include finalizer/canonical scheduler work in the
wake sources for this path (see slice 4 for their remaining idle paths); a sleeping
canonical owner must still service canonical requests, including during a managed
finalizer. Local pending-finalizer changes made by a collection must be visible on
resume from GC; separately published shared work must notify its consumer. Until a
condition has been migrated it uses plan 32's current bounded park adapter; no new
blind sleep is introduced. Test `sleep_park_participates_in_gc_and_abort` and
`sleep_invalid_timeout_throws_without_waiting` in `condition_wait_tests.rs`, plus
abort/stop before ticket publication, after publication and after host sleep, including
infinite sleep and collection while a ticket is live.

### 2. Monitors and events

Use source subscriptions with the existing `SyncBlock` release/pulse paths and
`Event` state in `threading/events.rs`; replace per-service sleep actions as they
become redundant. Preserve `advance_monitor`'s acquisition/timeout ordering,
exactly-once recursion change and no implicit exit on cancellation. For
`advance_monitor_wait`, preserve the distinct pulse-or-timeout and reacquire phases:
release all recursion at registration, serialize pulse versus timeout under the
monitor synchronization, then reacquire and restore the original recursion before
replying. A pulse is not ownership. Enter readiness remains a successful try-enter
inside the mutation. Cancellation removes the pending registration without releasing
a different owner's monitor.

For `EventWait`, keep the lock covering registration, expiration and grant selection.
Manual reset grants all eligible waiters; auto reset chooses one or stores a signal.
Do not transfer consumption into the notifier. A canceled auto-reset grant hands off
or retains the signal and must notify the newly eligible waiter; reset must not
revoke an already committed grant. No extra lockTaken writes or changes to byref
validation/rooting.

Exercise `condition_wait_registration_schedules_do_not_lose_release`,
`condition_wait_stale_release_never_grants_ownership`,
`condition_wait_executor_parks_outside_mutation_and_wakes_on_release`,
`condition_wait_executor_participates_in_real_gc_stop`,
`condition_wait_deadlines_and_notifications_are_activation_local`,
`monitor_timeout_and_pulse_are_serialized_and_cancel_removes_waiter`,
`native_monitor_wait_timeout_restores_recursion`,
`monitor_wait_infinite_in_single_thread_reports_deadlock`,
`event_wait_registration_rechecks_set`, `event_wait_parked_gc_and_signal`,
`event_wait_parked_spurious_wakes_recheck_without_grant`,
`event_wait_timeout_and_set_both_orders`,
`event_wait_cancelled_grant_hands_off_or_is_retained` and
`event_wait_single_thread_timeout_and_deadlock`.

### 3. Initializer, join and canonical completion

Replace the shared `NativeInitSleeper` convention in
`dotnet-vm-ops/src/effects.rs` with subscription and deadline access on the wait
registration. Keep `NativeInitWait`'s recheck semantics, splitting service names or
types only as needed to clarify the contract. Do not export a host parker that can
carry an arbitrary guest pointer. Subscribe initializer waits at the storage's
initialization publication boundary (`init_cond` notifications in `statics.rs`),
including success, failed/abandoned claims and host-error cleanup. Preserve the
`StaticWaitRegistration` edge's RAII removal, failure caching and cycle detection.
For `ThreadCompletion` subscribe to the worker registry before resolving
`managed_completion`: both completion-token publication (including the started-but-
not-yet-published race) and terminal lifecycle publication need to notify. Completion
still follows owner cleanup, including thread statics; observing completion does not
take a join handle. A timed join rechecks the original deadline and the outcome with
the current ordering.

For `CanonicalWait`, subscribe at the `Completion` publication boundary; close,
failure and successful canonical table publication notify after the authoritative
outcome is committed. Keep the interest-count cancellation and cached failure semantics;
a notification is not a canonical object, and the requester still resolves the
authoritative table in a fresh mutation.

Exercise `native_initializer_wait_rechecks_cycle_after_real_collection`,
`native_initializer_wait_replies_before_collection_when_owner_is_busy`,
`native_initializer_wait_abort_removes_graph_edge`,
`native_initializer_executor_wait_wakes_after_registration` and
`trigger_initializer_host_error_releases_waiter` in `native_tests/initialization.rs`;
`completion_observation_waits_for_owner_cleanup` and
`completion_wait_wakes_on_publication_and_after_publication` in
`threading/workers.rs`; and `canonical_homing_finalizer_wait_and_join_race`
in `canonical_homing_tests.rs`. Add a controlled join publication-gap test that
parks before token publication and also receives completion before it can recheck,
and a canonical shutdown test with a suspended owner and requester.

### 4. Finalizer completion and idle scheduler work

Make `advance_finalizers` subscribe to the `Finalizers` generation-completion
predicate (MT dedicated finalizer), and to the existing pending/in-progress state
publication where that predicate is not in use. A finalizer self-wait remains an
immediate return; cancellation or an unrelated completion cannot manufacture
readiness for the requested generation. Preserve `publish_finalizers` accounting
and root retention; notification carries no object handles. The idle finalizer owner
listens for both queue publication and canonical `request`/open/close events, plus
GC stop, abort and `finalizer_shutdown`. Use the same endpoint during an active
parked managed finalizer as during idle service. Preserve canonical batch servicing
on every scheduler turn; a finalizer blocked on Join/monitor must not block a
canonical request needed by that other thread. Startup's `wait_settled` observes
admission or shutdown and continues to prohibit guest entry before settlement.

Move `ThreadPool::claim_or_wait` to the common idle parker while preserving
reservation/request/idle accounting under the pool lock; notify when request work
becomes claimable, and keep idle registration scoped to the actual wait. Do not
create extra workers or consume extra requests on spurious wakes. For
`wait_for_foreground_workers`, observe lifecycle/quiescence changes, local finalizer
work, stop and abort; preserve waiting for owner cleanup, the foreground-to-background
shutdown transition and fatal-result precedence. Retired owners keep
`ThreadManager::wait_retired` and the collection-exclusion lifecycle protocol;
wire collection completion/session release, lifecycle changes and shutdown into any
scheduler backoff removed there. Do not remove the retry after collection-exclusion
failure without providing a wake on session exit (not just another sweep), or sleep
while holding the exclusion or a lease. The ST scheduler never waits in a host idle
loop in lieu of running eligible finalizers.

Exercise `condition_wait_executor_runs_pending_finalizer_before_resuming`,
`finalizer_wait_from_finalizer_triggered_cctor_returns_immediately`,
`finalizer_wait_rechecks_after_another_owner_finishes`,
`condition_wait_cancel_does_not_manufacture_finalizer_readiness`,
`pool_worker_parks_participates_in_gc_reuses_executor_and_shuts_down`,
`requests_between_probe_registration_and_park_are_not_lost` in
`threading/pool.rs`, and
`shutdown_waits_for_finalizing_worker_and_joins_workers_it_starts` in
`executor_teardown_tests.rs`. Test idle canonical arrival, finalizer publication
with an idle canonical queue, queue arrival while the owner is parked inside a
guest finalizer, and shutdown/abort while each idle service is asleep. Require
progress via the matching notification, not via expiration of a periodic interval.

### 5. Remove redundant sleep adapters and validate

Retire the remaining per-condition sleeper interface and bounded polling adapters
after all producers for each path are accounted for. Do not replace unrelated
STW command/lease handshakes or their existing synchronization models in this plan.
If a remaining scheduler/host path genuinely cannot provide a notification within
scope, document the specific producer, reason, bounded retry policy, measured
idle overhead and worst-case latency in evidence; keep it explicit and isolated.
A fallback is not a remedy for a known registration or notification race. If it
requires an architectural change, revise the plan before claiming notification-
driven progress. Update threading/architecture and invariant registry docs where
contracts changed, without putting plan identifiers into source comments.

## Verification and exit conditions

- For every migrated condition run deterministic schedule-controlled tests at the
  failed probe, subscription, second probe, published ticket and actual host wait;
  signal before, between and after those points. Exercise duplicate, spurious and
  stale notification after cancellation or segment/generation change; assert no
  extra reply, acquisition, grant or queue consumption. Use barriers/hooks and
  watchdogs rather than sleeps to force interleavings; with the period disabled,
  demonstrate the actual notification causes progress. Test stop and abort with
  infinite waits and deadline survival through repeated wakes and collection.
- Model the production endpoint's check/wait/publication protocol with Loom, along
  with subscribe versus publish, cancellation versus notification, and scheduler
  stop/abort notification racing park. Use notification-only modeled waits (Loom
  has no timeout). Exercise the existing `loom_stw.rs` and `loom_workers.rs`
  models; extend the model of actual synchronization whose ordering changes.
  Register new focused tests in the appropriate CI selection, not a stand-in
  imitation of the production mutex protocol. No claim that Loom models GC roots.
- Run affected VM suites in ST and MT and CLR differential fixtures under the
  project's existing configurations: monitor/event/thread/async, initializer
  and finalizer cases, including `async_blocking_worker_tcs_42.cs`,
  `gc/finalizer_cctor_self_wait_42.cs`, `gc/finalizer_lock_deferral_42.cs`,
  and the debug fixtures `managed_thread_lifecycle_42.cs`,
  `finalizer_thread_blocking_42.cs` and `retired_finalizer_abort.cs` under
  their own contract (not a CLR comparison for VM-specific error outcomes).
  Preserve existing deadlock/unsupported-case expectations. Run focused pinned
  Miri controls for retained rooted waits and byref ownership, e.g.
  `monitor_static_timed_wait_survives_collection_and_writes_result`,
  `condition_wait_foreign_monitor_owner_survives_collection` and
  `event_wait_deadline_survives_collection` in supported configurations; preserve
  ST and MT pointer/control registrations and run selected deep lanes if unsafe
  premises change. Use [CI](../CI.md) and [CONTRIBUTING](../../CONTRIBUTING.md)
  for exact commands, enabled controls and the shared matrix; no zero-match
  pass or new ignored tests.
- Capture comparable baseline and changed-run measurements: host idle CPU/wake
  counts for long finite and infinite waits, notification-to-reprobe latency,
  deadline overshoot, throughput for contended and uncontended monitor/event
  workloads, worker dispatch/join and canonical allocation, ordinary IL and
  ready native-operation paths. Use fixed workloads with repeated samples and
  [the benchmark methodology](../TRACING_FINDINGS.md#reproduction), preserving feature and
  instrumentation parity; record environment, variance and allocation/lock
  overhead. Expect removal of periodic idle wakeups on notified paths without a
  meaningful unexplained hot-path or latency regression. If contention or
  fanout dominates, narrow source subscriptions instead of changing semantics;
  no new performance result is assumed by this plan.
- Done when every supported park/idle reason has an owned non-GC ticket and a
  race-free wake or original deadline, all replies still require the authoritative
  probe, cancellation and stop cleanup release the correct registrations, tests
  and validation above pass, and any surviving bounded fallback has explicit
  evidence and scope. No general-purpose async runtime or guest behavior change.

Ask the maintainer only if preserving a supported wait's behavior requires a different
guest completion/timeout/deadlock policy, a new cross-thread ownership/GC premise,
or a scheduler/lifecycle redesign outside this scope; agree on an explicit tradeoff
before accepting a measured regression or a fallback that prevents the outcome.
