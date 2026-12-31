//! VM-owned native workers and their managed completion states.

#[cfg(feature = "multithreading")]
use super::control::ThreadControl;
use crate::ExecutorResult;
#[cfg(feature = "multithreading")]
use crate::wake::{WakeEndpoint, WakeSource, WakeSubscription, WakeTicket};
#[cfg(feature = "multithreading")]
use dotnet_utils::sync::{Arc, Mutex};
#[cfg(feature = "multithreading")]
use dotnet_value::object::ObjectPtr;
#[cfg(all(feature = "multithreading", loom))]
use loom::thread::{self, JoinHandle};
#[cfg(feature = "multithreading")]
use std::collections::HashMap;
#[cfg(feature = "multithreading")]
use std::sync::{Arc as StdArc, atomic::AtomicBool};
#[cfg(all(feature = "multithreading", not(loom)))]
use std::thread::{self, JoinHandle};

type Outcome = std::thread::Result<ExecutorResult>;

/// A worker's thread as the end of the VM sees it.
#[cfg(feature = "multithreading")]
pub(crate) trait NativeCaller: Send + Sync {
    /// Gives the thread up if it is in native code, and returns whether it was. The thread then
    /// never runs managed code or uses its arena again.
    fn abandon(&self) -> bool;
}

/// Ends the process of the host with the result that [`crate::Executor::run`] cannot return, because
/// the entry thread is in native code. See [`crate::state::SharedGlobalState::set_exit_hook`].
#[cfg(feature = "multithreading")]
pub type ExitHook = fn(ExecutorResult) -> !;

/// Whether the VM can end without the thread that runs the entry point.
#[cfg(feature = "multithreading")]
#[derive(Default)]
enum EntryState {
    /// The host has no hook, so the end of the VM waits until the entry point stops.
    #[default]
    Unhooked,
    /// The entry point has not started, or has ended.
    Hooked(ExitHook),
    /// The entry point runs on this thread.
    Running(ExitHook, Arc<dyn NativeCaller>),
    /// The thread is abandoned. Whoever did that has the hook.
    Abandoned,
}

/// The thread that runs the entry point, as the end of the VM sees it. It is not a worker: the host
/// owns it.
#[cfg(feature = "multithreading")]
#[derive(Default)]
pub(crate) struct EntryThread(Mutex<EntryState>);

#[cfg(feature = "multithreading")]
impl EntryThread {
    /// `Unhooked → Hooked`.
    pub(crate) fn set_hook(&self, hook: ExitHook) {
        let mut state = self.0.lock();
        assert!(
            matches!(*state, EntryState::Unhooked),
            "a VM has one exit hook"
        );
        *state = EntryState::Hooked(hook);
    }

    /// `Hooked → Running`, until the guard is dropped. Does nothing without a hook.
    pub(crate) fn run(&self, caller: Arc<dyn NativeCaller>) -> RunningEntry<'_> {
        let mut state = self.0.lock();
        match *state {
            EntryState::Unhooked => {}
            EntryState::Hooked(hook) => *state = EntryState::Running(hook, caller),
            EntryState::Running(..) | EntryState::Abandoned => {
                panic!("a VM with an exit hook runs one entry point at a time")
            }
        }
        RunningEntry(self)
    }

    /// `Running → Abandoned`, if the thread is in native code. The caller has seen the abort
    /// request, and must end the process with the hook that this returns. At most one caller gets
    /// it. If the thread is not in native code, it sees the request before it calls, so `run`
    /// returns.
    pub(crate) fn abandon(&self) -> Option<ExitHook> {
        let mut state = self.0.lock();
        let EntryState::Running(hook, caller) = &*state else {
            return None;
        };
        let hook = *hook;
        if !caller.abandon() {
            return None;
        }
        *state = EntryState::Abandoned;
        Some(hook)
    }
}

/// Dropping it is `Running → Hooked`. An abandoned thread never does.
#[cfg(feature = "multithreading")]
pub(crate) struct RunningEntry<'a>(&'a EntryThread);

#[cfg(feature = "multithreading")]
impl Drop for RunningEntry<'_> {
    fn drop(&mut self) {
        let mut state = self.0.0.lock();
        if let EntryState::Running(hook, _) = *state {
            *state = EntryState::Hooked(hook);
        }
    }
}

/// What a worker is for.
#[cfg(feature = "multithreading")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WorkerRole {
    /// Runs a managed `Thread`.
    Thread,
    /// Runs thread pool work.
    Pool,
    /// Runs the finalizers of the whole VM.
    Finalizer,
    /// Allocates canonical objects for the whole VM. It runs no managed code.
    CanonicalService,
}

#[cfg(feature = "multithreading")]
impl WorkerRole {
    /// Shows in debuggers, panic messages and profiler captures.
    pub(crate) fn thread_name(self) -> &'static str {
        match self {
            Self::Thread => "dotnet thread",
            Self::Pool => "dotnet pool worker",
            Self::Finalizer => "dotnet finalizer",
            Self::CanonicalService => "dotnet canonical",
        }
    }

    /// Whether the worker runs for as long as the VM does. The decision to exit ignores it.
    fn is_service(self) -> bool {
        matches!(self, Self::Finalizer | Self::CanonicalService)
    }

    /// Whether the arena can be freed before the VM ends, once it is empty.
    fn releases_arena(self) -> bool {
        self == Self::Thread
    }
}

#[cfg(feature = "multithreading")]
enum Lifecycle {
    /// The thread is absent until it has an executor. A worker that runs finalizers never sets
    /// it, because exit waits for a finalizer in native code. The canonical service makes no
    /// native calls.
    Running(Option<Arc<dyn NativeCaller>>),
    Completed(Option<Outcome>),
    Retired(Option<Outcome>),
    Finalizing(Option<Outcome>),
    Releasing(Option<Outcome>),
    Released(Option<Outcome>),
    ShuttingDown(Option<Outcome>),
    Drained(Option<Outcome>),
    Leaked(Option<Outcome>),
}

#[cfg(feature = "multithreading")]
struct Entry {
    lifecycle: Lifecycle,
    handle: Option<JoinHandle<()>>,
    background: bool,
    role: WorkerRole,
}

#[cfg(feature = "multithreading")]
#[derive(Default)]
struct RegistryState {
    entries: Vec<Entry>,
    reap_ready: Vec<usize>,
    joins_in_progress: usize,
    #[cfg(test)]
    joins_completed: usize,
    wake_source: Arc<WakeSource>,
    // Keys are inert: their allocations remain rooted by arena-local records while the worker
    // can use them, and the registry never dereferences them.
    // Completed entries may outlive their allocations and are replaced on address reuse.
    threads: HashMap<ObjectPtr, ManagedThreadMetadata>,
}

#[cfg(feature = "multithreading")]
#[derive(Clone)]
pub(crate) struct ManagedThreadMetadata {
    pub(crate) id: i32,
    pub(crate) started: bool,
    pub(crate) background: bool,
    pub(crate) completion_index: Option<usize>,
    pub(crate) retained: StdArc<AtomicBool>,
    pub(crate) control: StdArc<ThreadControl>,
}

/// Where a managed thread is in its life.
#[cfg(feature = "multithreading")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ThreadPhase {
    Unstarted,
    Running,
    Stopped,
}

/// The completion and the handle share one lifecycle lock, but only the registry owns handles.
#[cfg(feature = "multithreading")]
#[derive(Default)]
pub(crate) struct WorkerRegistry {
    state: Arc<Mutex<RegistryState>>,
}

#[cfg(feature = "multithreading")]
#[derive(Clone)]
pub(crate) struct WorkerCompletion {
    state: Arc<Mutex<RegistryState>>,
    index: usize,
}

#[cfg(feature = "multithreading")]
impl WorkerCompletion {
    pub(crate) fn is_finished(&self) -> bool {
        matches!(
            self.state.lock().entries[self.index].lifecycle,
            Lifecycle::Completed(_)
                | Lifecycle::Retired(_)
                | Lifecycle::Finalizing(_)
                | Lifecycle::Releasing(_)
                | Lifecycle::Released(_)
                | Lifecycle::ShuttingDown(_)
                | Lifecycle::Drained(_)
                | Lifecycle::Leaked(_)
        )
    }

    pub(crate) fn take_outcome(&self) -> Option<Outcome> {
        match &mut self.state.lock().entries[self.index].lifecycle {
            Lifecycle::Running(_) => None,
            Lifecycle::Completed(outcome)
            | Lifecycle::Retired(outcome)
            | Lifecycle::Finalizing(outcome)
            | Lifecycle::Releasing(outcome)
            | Lifecycle::Released(outcome)
            | Lifecycle::ShuttingDown(outcome)
            | Lifecycle::Drained(outcome)
            | Lifecycle::Leaked(outcome) => outcome.take(),
        }
    }

    #[cfg(test)]
    pub(crate) fn index(&self) -> usize {
        self.index
    }

    #[cfg(test)]
    pub(crate) fn is_joined(&self) -> bool {
        let state = self.state.lock();
        state.entries[self.index].handle.is_none() && state.joins_in_progress == 0
    }

    #[cfg(test)]
    pub(crate) fn phase(&self) -> &'static str {
        match self.state.lock().entries[self.index].lifecycle {
            Lifecycle::Running(_) => "running",
            Lifecycle::Completed(_) => "completed",
            Lifecycle::Retired(_) => "retired",
            Lifecycle::Finalizing(_) => "finalizing",
            Lifecycle::Releasing(_) => "releasing",
            Lifecycle::Released(_) => "released",
            Lifecycle::ShuttingDown(_) => "shutting down",
            Lifecycle::Drained(_) => "drained",
            Lifecycle::Leaked(_) => "leaked",
        }
    }
}

#[cfg(feature = "multithreading")]
impl WorkerRegistry {
    #[cfg(test)]
    pub(crate) fn wake_subscriber_count(&self) -> usize {
        self.state.lock().wake_source.subscriber_count()
    }

    pub(crate) fn subscribe_wake(&self, notify: Arc<dyn Fn() + Send + Sync>) -> WakeSubscription {
        let source = Arc::clone(&self.state.lock().wake_source);
        source.subscribe_notify(notify)
    }

    fn subscribe_shutdown_wake(&self) -> (Arc<WakeEndpoint>, WakeSubscription) {
        let endpoint = Arc::new(WakeEndpoint::new());
        let notify_endpoint = Arc::clone(&endpoint);
        let subscription = self.subscribe_wake(Arc::new(move || notify_endpoint.notify()));
        (endpoint, subscription)
    }

    pub(crate) fn register_managed_thread(
        &self,
        thread: ObjectPtr,
        metadata: ManagedThreadMetadata,
    ) {
        self.state.lock().threads.insert(thread, metadata);
    }

    pub(crate) fn managed_thread(&self, thread: ObjectPtr) -> Option<ManagedThreadMetadata> {
        self.state.lock().threads.get(&thread).cloned()
    }

    pub(crate) fn thread_phase(&self, thread: ObjectPtr) -> Option<ThreadPhase> {
        let state = self.state.lock();
        let metadata = state.threads.get(&thread)?;
        Some(match metadata.completion_index {
            _ if !metadata.started => ThreadPhase::Unstarted,
            Some(index) if !matches!(state.entries[index].lifecycle, Lifecycle::Running(_)) => {
                ThreadPhase::Stopped
            }
            // The entry thread has no worker, and a thread being started has none yet.
            Some(_) | None => ThreadPhase::Running,
        })
    }

    pub(crate) fn begin_managed_thread(&self, thread: ObjectPtr) -> Option<ManagedThreadMetadata> {
        let mut state = self.state.lock();
        let metadata = state.threads.get_mut(&thread)?;
        if metadata.started {
            return None;
        }
        metadata.started = true;
        Some(metadata.clone())
    }

    pub(crate) fn set_background(&self, thread: ObjectPtr, background: bool) -> bool {
        let wake_source = {
            let mut state = self.state.lock();
            let Some(metadata) = state.threads.get_mut(&thread) else {
                return false;
            };
            metadata.background = background;
            if let Some(index) = metadata.completion_index {
                state.entries[index].background = background;
            }
            Arc::clone(&state.wake_source)
        };
        wake_source.notify();
        true
    }

    pub(crate) fn managed_completion(&self, thread: ObjectPtr) -> Option<WorkerCompletion> {
        let state = self.state.lock();
        let index = state.threads.get(&thread)?.completion_index?;
        Some(WorkerCompletion {
            state: self.state.clone(),
            index,
        })
    }
    #[cfg(test)]
    pub(crate) fn spawn_owner(
        &self,
        run: impl FnOnce(RunningWorker) + Send + 'static,
    ) -> WorkerCompletion {
        self.spawn_owner_inner(None, WorkerRole::Thread, run)
    }

    pub(crate) fn spawn_managed_owner(
        &self,
        thread: ObjectPtr,
        run: impl FnOnce(RunningWorker) + Send + 'static,
    ) -> WorkerCompletion {
        self.spawn_owner_inner(Some(thread), WorkerRole::Thread, run)
    }

    pub(crate) fn spawn_pool_owner(
        &self,
        run: impl FnOnce(RunningWorker) + Send + 'static,
    ) -> WorkerCompletion {
        self.spawn_owner_inner(None, WorkerRole::Pool, run)
    }

    pub(crate) fn spawn_service_owner(
        &self,
        role: WorkerRole,
        run: impl FnOnce(RunningWorker) + Send + 'static,
    ) -> WorkerCompletion {
        debug_assert!(role.is_service());
        self.spawn_owner_inner(None, role, run)
    }

    fn spawn_owner_inner(
        &self,
        thread: Option<ObjectPtr>,
        role: WorkerRole,
        run: impl FnOnce(RunningWorker) + Send + 'static,
    ) -> WorkerCompletion {
        let mut state = self.state.lock();
        let index = state.entries.len();
        let background = role != WorkerRole::Thread
            || thread.is_some_and(|thread| {
                let metadata = state.threads.get_mut(&thread).expect("registered thread");
                metadata.completion_index = Some(index);
                metadata.background
            });
        let published = Arc::clone(&self.state);
        let name = role.thread_name();
        let spawned = thread::Builder::new().name(name.to_owned()).spawn(move || {
            let token = RunningWorker {
                state: Arc::clone(&published),
                index,
            };
            // A panic must update the registry to Leaked; otherwise shutdown sees Running forever.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(token)));
            if let Err(panic) = result {
                let mut state = published.lock();
                let outcome = match &mut state.entries[index].lifecycle {
                    Lifecycle::Running(_) => Some(Err(panic)),
                    Lifecycle::Completed(outcome)
                    | Lifecycle::Retired(outcome)
                    | Lifecycle::Finalizing(outcome)
                    | Lifecycle::Releasing(outcome)
                    | Lifecycle::Released(outcome)
                    | Lifecycle::ShuttingDown(outcome)
                    | Lifecycle::Drained(outcome)
                    | Lifecycle::Leaked(outcome) => outcome.take(),
                };
                state.entries[index].lifecycle = Lifecycle::Leaked(outcome);
                let wake_source = Arc::clone(&state.wake_source);
                drop(state);
                wake_source.notify();
            }
            let mut state = published.lock();
            if matches!(state.entries[index].lifecycle, Lifecycle::Released(_)) {
                state.reap_ready.push(index);
            }
        });
        // `thread::spawn` panics on failure too.
        let handle = spawned.expect("failed to spawn thread");
        state.entries.push(Entry {
            lifecycle: Lifecycle::Running(None),
            handle: Some(handle),
            background,
            role,
        });
        let wake_source = Arc::clone(&state.wake_source);
        drop(state);
        wake_source.notify();
        WorkerCompletion {
            state: Arc::clone(&self.state),
            index,
        }
    }

    #[cfg(test)]
    pub(crate) fn spawn_with_completion_hook(
        &self,
        run: impl FnOnce() -> ExecutorResult + Send + 'static,
        after_publish: impl FnOnce() + Send + 'static,
    ) -> WorkerCompletion {
        self.spawn_owner(move |running| {
            let completed = running.complete(run());
            after_publish();
            completed.retire();
        })
    }

    #[cfg(all(test, not(loom)))]
    fn spawn(&self, run: impl FnOnce() -> ExecutorResult + Send + 'static) -> WorkerCompletion {
        self.spawn_with_completion_hook(run, || {})
    }

    #[cfg(all(test, not(loom)))]
    pub(crate) fn has_running(&self) -> bool {
        self.state
            .lock()
            .entries
            .iter()
            .any(|entry| matches!(entry.lifecycle, Lifecycle::Running(_)))
    }

    // The included-source model uses this; the separately compiled VM lib test does not.
    #[cfg(all(test, loom))]
    #[allow(dead_code)]
    pub(crate) fn unjoined_count(&self) -> usize {
        self.state
            .lock()
            .entries
            .iter()
            .filter(|entry| entry.handle.is_some())
            .count()
    }

    #[cfg(test)]
    pub(crate) fn joins_in_progress(&self) -> usize {
        self.state.lock().joins_in_progress
    }

    #[cfg(test)]
    pub(crate) fn joins_completed(&self) -> usize {
        self.state.lock().joins_completed
    }

    /// Whether no worker can run managed code: none is `Running` or `Finalizing`, and
    /// `finalizers_idle` holds. The predicate runs under the same registry lock that
    /// `begin_finalizing` takes, so a retired owner cannot start finalizing between the
    /// two observations, and a finalizer cannot start another worker after this returns.
    pub(crate) fn is_quiescent(&self, finalizers_idle: impl FnOnce() -> bool) -> bool {
        let state = self.state.lock();
        Self::quiescent_locked(&state) && finalizers_idle()
    }

    /// Decide process exit and request cancellation while holding the lifecycle lock, so
    /// background changes and worker publication cannot race the decision.
    pub(crate) fn foreground_quiescent(
        &self,
        finalizers_idle: impl FnOnce() -> bool,
        cancel_background: impl FnOnce(),
    ) -> bool {
        let state = self.state.lock();
        if state.entries.iter().any(|entry| {
            !entry.role.is_service()
                && (matches!(entry.lifecycle, Lifecycle::Finalizing(_))
                    || matches!(entry.lifecycle, Lifecycle::Running(_)) && !entry.background)
        }) || !finalizers_idle()
        {
            return false;
        }
        if state.entries.iter().any(|entry| {
            matches!(entry.lifecycle, Lifecycle::Running(_)) && !entry.role.is_service()
        }) {
            cancel_background();
        }
        true
    }

    /// Stops waiting for the workers that are in native code: `Running → Leaked`. The caller has
    /// requested the abort. A worker that is not in native code yet sees the request before it
    /// calls, so it completes.
    pub(crate) fn abandon_native_callers(&self) {
        let wake_source = {
            let mut state = self.state.lock();
            let mut abandoned = false;
            for entry in &mut state.entries {
                if let Lifecycle::Running(Some(caller)) = &entry.lifecycle
                    && caller.abandon()
                {
                    entry.lifecycle = Lifecycle::Leaked(None);
                    // The thread stays until the process exits, so nobody may join it.
                    entry.handle = None;
                    abandoned = true;
                }
            }
            if !abandoned {
                return;
            }
            Arc::clone(&state.wake_source)
        };
        wake_source.notify();
    }

    fn quiescent_locked(state: &RegistryState) -> bool {
        !state.entries.iter().any(|entry| {
            matches!(
                entry.lifecycle,
                Lifecycle::Running(_) | Lifecycle::Finalizing(_)
            )
        })
    }

    /// Join released owners only after their worker closure has finished all arena work.
    /// Taking handles and accounting for joins share the shutdown lock; joining itself does not.
    pub(crate) fn reap_released(&self) {
        let handles = {
            let mut state = self.state.lock();
            let ready = std::mem::take(&mut state.reap_ready);
            let mut handles = Vec::new();
            for index in ready {
                let entry = &mut state.entries[index];
                if let Some(handle) = entry.handle.as_ref() {
                    if handle.thread().id() != thread::current().id() && join_ready(handle) {
                        handles.push(entry.handle.take().expect("observed handle"));
                    } else {
                        state.reap_ready.push(index);
                    }
                }
            }
            state.joins_in_progress += handles.len();
            handles
        };
        for handle in handles {
            let _ = handle.join();
            let wake_source = {
                let mut state = self.state.lock();
                state.joins_in_progress -= 1;
                #[cfg(test)]
                {
                    state.joins_completed += 1;
                }
                Arc::clone(&state.wake_source)
            };
            wake_source.notify();
        }
    }

    /// The caller has requested the abort. Abandons the workers in native code, waits until no
    /// other worker can run managed code, signals the retired owners, then joins every
    /// native thread, including workers that a retired owner starts while finishing finalizers
    /// after the signal. Concurrent shutdown callers also wait for each other's claimed joins.
    pub(crate) fn shutdown(&self, signal: impl FnOnce()) {
        let mut endpoint = None;
        let mut subscription = None;
        let quiescent = || {
            self.abandon_native_callers();
            Self::quiescent_locked(&self.state.lock())
        };

        // The caller has stopped being a GC participant before waiting here. A `Finalizing`
        // worker can start another worker, so it must finish before the handle set is final.
        loop {
            if endpoint.is_none() {
                if quiescent() {
                    break;
                }
                let (next_endpoint, next_subscription) = self.subscribe_shutdown_wake();
                endpoint = Some(next_endpoint);
                subscription = Some(next_subscription);
                continue;
            }
            let endpoint = endpoint.as_ref().expect("shutdown endpoint was installed");
            let ticket = WakeTicket::observe(endpoint, None);
            if quiescent() {
                break;
            }
            ticket.wait(endpoint);
        }
        signal();
        loop {
            let ticket = endpoint
                .as_ref()
                .map(|endpoint| WakeTicket::observe(endpoint, None));
            let (handles, done) = {
                let mut state = self.state.lock();
                let handles = state
                    .entries
                    .iter_mut()
                    .filter_map(|entry| entry.handle.take())
                    .collect::<Vec<_>>();
                // Account for the claim atomically with removal so another shutdown cannot
                // observe an empty registry and return before these joins complete.
                state.joins_in_progress += handles.len();
                let done = handles.is_empty() && state.joins_in_progress == 0;
                (handles, done)
            };
            if done {
                break;
            }
            if handles.is_empty() {
                if let Some(endpoint) = &endpoint {
                    ticket
                        .expect("installed shutdown endpoint has a wake ticket")
                        .wait(endpoint);
                } else {
                    let (next_endpoint, next_subscription) = self.subscribe_shutdown_wake();
                    endpoint = Some(next_endpoint);
                    subscription = Some(next_subscription);
                }
                continue;
            }
            for handle in handles {
                let _ = handle.join();
                let wake_source = {
                    let mut state = self.state.lock();
                    state.joins_in_progress -= 1;
                    #[cfg(test)]
                    {
                        state.joins_completed += 1;
                    }
                    Arc::clone(&state.wake_source)
                };
                wake_source.notify();
            }
        }
        drop(subscription);
    }
}

// Native reapers must not park a GC participant behind a thread's TLS destructors.
#[cfg(all(feature = "multithreading", not(loom)))]
fn join_ready(handle: &JoinHandle<()>) -> bool {
    handle.is_finished()
}

// Loom has no is_finished operation. The queued worker has finished its modeled closure;
// joining may schedule its final return, which remains outside the registry lock.
#[cfg(all(feature = "multithreading", loom))]
fn join_ready(_handle: &JoinHandle<()>) -> bool {
    true
}

/// Only the owner that completed managed execution may enter the retirement service.
#[cfg(feature = "multithreading")]
pub(crate) struct RunningWorker {
    state: Arc<Mutex<RegistryState>>,
    index: usize,
}

#[cfg(feature = "multithreading")]
pub(crate) struct CompletedWorker(RunningWorker);

#[cfg(feature = "multithreading")]
pub(crate) struct RetiredWorker(RunningWorker);

#[cfg(feature = "multithreading")]
impl RunningWorker {
    /// From here on the end of the VM can abandon this worker.
    pub(crate) fn attach_native_caller(&self, caller: Arc<dyn NativeCaller>) {
        let mut state = self.state.lock();
        let Lifecycle::Running(slot) = &mut state.entries[self.index].lifecycle else {
            panic!("a completed worker makes no native calls");
        };
        *slot = Some(caller);
    }

    pub(crate) fn attach_pool_thread(&self, thread: ObjectPtr) {
        let mut state = self.state.lock();
        let metadata = state
            .threads
            .get_mut(&thread)
            .expect("registered pool thread");
        metadata.background = true;
        metadata.completion_index = Some(self.index);
    }

    pub(crate) fn complete(self, result: ExecutorResult) -> CompletedWorker {
        self.complete_with_cleanup(result, || {})
    }

    pub(crate) fn complete_with_cleanup(
        self,
        result: ExecutorResult,
        cleanup: impl FnOnce(),
    ) -> CompletedWorker {
        let wake_source = {
            let mut state = self.state.lock();
            assert!(matches!(
                state.entries[self.index].lifecycle,
                Lifecycle::Running(_)
            ));
            state.entries[self.index].lifecycle = Lifecycle::Completed(Some(Ok(result)));
            // Completion is not observable while this lock covers owner cleanup.
            cleanup();
            Arc::clone(&state.wake_source)
        };
        wake_source.notify();
        CompletedWorker(self)
    }
}

#[cfg(feature = "multithreading")]
impl CompletedWorker {
    pub(crate) fn retire(self) -> RetiredWorker {
        let mut state = self.0.state.lock();
        let wake_source = Arc::clone(&state.wake_source);
        let entry = &mut state.entries[self.0.index];
        let Lifecycle::Completed(outcome) = &mut entry.lifecycle else {
            panic!("retirement requires completed worker");
        };
        entry.lifecycle = Lifecycle::Retired(outcome.take());
        drop(state);
        wake_source.notify();
        RetiredWorker(self.0)
    }
}

#[cfg(feature = "multithreading")]
impl RetiredWorker {
    /// The caller holds collection exclusion and has rechecked a post-sweep empty arena.
    pub(crate) fn begin_release(&self) -> Option<ReleasingWorker> {
        let (releasing, wake_source) = {
            let mut state = self.0.state.lock();
            let entry = &mut state.entries[self.0.index];
            if !entry.role.releases_arena() {
                return None;
            }
            let Lifecycle::Retired(outcome) = &mut entry.lifecycle else {
                return None;
            };
            entry.lifecycle = Lifecycle::Releasing(outcome.take());
            (
                ReleasingWorker {
                    state: self.0.state.clone(),
                    index: self.0.index,
                    finished: false,
                },
                Arc::clone(&state.wake_source),
            )
        };
        wake_source.notify();
        Some(releasing)
    }

    // Evaluate abort while holding the lifecycle lock shared with quiescence checks.
    pub(crate) fn begin_finalizing(&self, aborted: impl FnOnce() -> bool) -> bool {
        let wake_source = {
            let mut state = self.0.state.lock();
            if aborted() {
                return false;
            }
            let entry = &mut state.entries[self.0.index];
            let Lifecycle::Retired(outcome) = &mut entry.lifecycle else {
                panic!("finalization requires a retired worker");
            };
            entry.lifecycle = Lifecycle::Finalizing(outcome.take());
            Arc::clone(&state.wake_source)
        };
        wake_source.notify();
        true
    }

    pub(crate) fn finish_finalizing(&self) {
        let wake_source = {
            let mut state = self.0.state.lock();
            let entry = &mut state.entries[self.0.index];
            let Lifecycle::Finalizing(outcome) = &mut entry.lifecycle else {
                panic!("finalization completion requires a finalizing worker");
            };
            entry.lifecycle = Lifecycle::Retired(outcome.take());
            Arc::clone(&state.wake_source)
        };
        wake_source.notify();
    }

    pub(crate) fn begin_shutdown(&self) {
        let wake_source = {
            let mut state = self.0.state.lock();
            let entry = &mut state.entries[self.0.index];
            let Lifecycle::Retired(outcome) = &mut entry.lifecycle else {
                panic!("shutdown requires a retired worker");
            };
            entry.lifecycle = Lifecycle::ShuttingDown(outcome.take());
            Arc::clone(&state.wake_source)
        };
        wake_source.notify();
    }

    pub(crate) fn finish_shutdown(self, drained: bool) {
        let wake_source = {
            let mut state = self.0.state.lock();
            let entry = &mut state.entries[self.0.index];
            let Lifecycle::ShuttingDown(outcome) = &mut entry.lifecycle else {
                panic!("shutdown completion requires a shutting down worker");
            };
            entry.lifecycle = if drained {
                Lifecycle::Drained(outcome.take())
            } else {
                Lifecycle::Leaked(outcome.take())
            };
            Arc::clone(&state.wake_source)
        };
        wake_source.notify();
    }
}

/// Owns the terminal transition while storage is extracted and exact leases drain.
/// Unwinding leaves a stable Leaked entry, including an already consumed outcome.
#[cfg(feature = "multithreading")]
pub(crate) struct ReleasingWorker {
    state: Arc<Mutex<RegistryState>>,
    index: usize,
    finished: bool,
}

#[cfg(feature = "multithreading")]
impl ReleasingWorker {
    pub(crate) fn finish(mut self, drained: bool) {
        self.publish(drained);
        self.finished = true;
    }

    fn publish(&self, drained: bool) {
        let wake_source = {
            let mut state = self.state.lock();
            let entry = &mut state.entries[self.index];
            let Lifecycle::Releasing(outcome) = &mut entry.lifecycle else {
                panic!("release completion requires a releasing worker");
            };
            entry.lifecycle = if drained {
                Lifecycle::Released(outcome.take())
            } else {
                Lifecycle::Leaked(outcome.take())
            };
            Arc::clone(&state.wake_source)
        };
        wake_source.notify();
    }
}

#[cfg(feature = "multithreading")]
impl Drop for ReleasingWorker {
    fn drop(&mut self) {
        if !self.finished {
            self.publish(false);
        }
    }
}

// Managed workers cannot be constructed by the single-threaded backend.
#[cfg(not(feature = "multithreading"))]
#[derive(Default)]
pub(crate) struct WorkerRegistry {}

#[cfg(not(feature = "multithreading"))]
#[derive(Clone)]
pub(crate) struct WorkerCompletion;

#[cfg(not(feature = "multithreading"))]
impl WorkerCompletion {
    pub(crate) fn is_finished(&self) -> bool {
        false
    }
    pub(crate) fn take_outcome(&self) -> Option<Outcome> {
        None
    }
}

#[cfg(not(feature = "multithreading"))]
impl WorkerRegistry {
    pub(crate) fn managed_completion(
        &self,
        _thread: dotnet_value::object::ObjectPtr,
    ) -> Option<WorkerCompletion> {
        None
    }
    pub(crate) fn is_quiescent(&self, finalizers_idle: impl FnOnce() -> bool) -> bool {
        finalizers_idle()
    }
    pub(crate) fn foreground_quiescent(
        &self,
        finalizers_idle: impl FnOnce() -> bool,
        _cancel_background: impl FnOnce(),
    ) -> bool {
        finalizers_idle()
    }
    pub(crate) fn shutdown(&self) {}
}

#[cfg(all(test, feature = "multithreading", not(loom)))]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn completion_observation_waits_for_owner_cleanup() {
        use std::sync::{
            atomic::{AtomicBool, Ordering},
            mpsc,
        };
        let registry = WorkerRegistry::default();
        let closed = StdArc::new(AtomicBool::new(false));
        let worker_closed = closed.clone();
        let (entered, inside) = mpsc::channel();
        let (release, held) = mpsc::channel();
        let completion = registry.spawn_owner(move |running| {
            let completed = running.complete_with_cleanup(ExecutorResult::Exited(0), || {
                entered.send(()).unwrap();
                held.recv().unwrap();
                worker_closed.store(true, Ordering::Release);
            });
            completed.retire();
        });
        inside.recv_timeout(Duration::from_secs(5)).unwrap();
        let observer = completion.clone();
        let observed_closed = closed.clone();
        let (ready, started) = mpsc::channel();
        let (done, result) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            ready.send(()).unwrap();
            done.send((
                observer.is_finished(),
                observed_closed.load(Ordering::Acquire),
            ))
            .unwrap();
        });
        started.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(result.recv_timeout(Duration::from_millis(20)).is_err());
        release.send(()).unwrap();
        assert_eq!(
            result.recv_timeout(Duration::from_secs(5)).unwrap(),
            (true, true)
        );
        thread.join().unwrap();
        registry.shutdown(|| {});
    }

    #[test]
    fn completion_wait_wakes_on_publication_and_after_publication() {
        use crate::wake::WakeEndpoint;

        let registry = WorkerRegistry::default();
        let (release, held) = std::sync::mpsc::channel();
        let (published, publication) = std::sync::mpsc::channel();
        // Retirement also notifies subscribers; hold it until the late-subscription check.
        let (retire, retirement) = std::sync::mpsc::channel();
        let completion = registry.spawn_owner(move |running| {
            held.recv().unwrap();
            let completed = running.complete(ExecutorResult::Exited(0));
            published.send(()).unwrap();
            retirement.recv().unwrap();
            completed.retire();
        });
        let endpoint = Arc::new(WakeEndpoint::new());
        let observed = endpoint.observe();
        let notify_endpoint = endpoint.clone();
        let _subscription = registry.subscribe_wake(Arc::new(move || notify_endpoint.notify()));
        assert!(!completion.is_finished());
        release.send(()).unwrap();
        endpoint.wait(observed, Some(Instant::now() + Duration::from_secs(5)));
        assert_ne!(
            endpoint.observe(),
            observed,
            "publication wakes subscribers"
        );
        assert!(completion.is_finished());
        publication.recv_timeout(Duration::from_secs(5)).unwrap();

        // Subscribe after terminal publication, then recheck before deciding whether to park.
        let late_endpoint = Arc::new(WakeEndpoint::new());
        let late_observed = late_endpoint.observe();
        let notify_late_endpoint = late_endpoint.clone();
        let _late_subscription =
            registry.subscribe_wake(Arc::new(move || notify_late_endpoint.notify()));
        assert!(completion.is_finished());
        assert_eq!(late_endpoint.observe(), late_observed);
        retire.send(()).unwrap();
        registry.shutdown(|| {});
    }

    #[test]
    fn completed_outcomes_remain_consumable_after_retirement() {
        use crate::error::{ExecutionError, VmError};
        use dotnet_vm_data::ManagedException;

        let results = [
            ExecutorResult::Exited(42),
            ExecutorResult::Threw(ManagedException {
                type_name: "Exception".into(),
                message: None,
                stack_trace: None,
            }),
            ExecutorResult::Error(VmError::Execution(ExecutionError::Aborted("test".into()))),
        ];
        for (index, result) in results.into_iter().enumerate() {
            let state = Arc::new(Mutex::new(RegistryState {
                entries: vec![Entry {
                    lifecycle: Lifecycle::Running(None),
                    handle: None,
                    background: false,
                    role: WorkerRole::Thread,
                }],
                ..RegistryState::default()
            }));
            let completion = WorkerCompletion {
                state: state.clone(),
                index: 0,
            };
            let completed = RunningWorker { state, index: 0 }.complete(result);
            assert!(completion.is_finished());
            if index == 1 {
                assert!(matches!(
                    completion.take_outcome(),
                    Some(Ok(ExecutorResult::Threw(_)))
                ));
            }
            completed.retire();
            assert!(matches!(
                completion.state.lock().entries[0].lifecycle,
                Lifecycle::Retired(_)
            ));
            match index {
                0 => assert!(matches!(
                    completion.take_outcome(),
                    Some(Ok(ExecutorResult::Exited(42)))
                )),
                1 => assert!(completion.take_outcome().is_none()),
                _ => assert!(matches!(
                    completion.take_outcome(),
                    Some(Ok(ExecutorResult::Error(_)))
                )),
            }
        }
    }

    #[test]
    fn abort_prevents_retired_worker_from_starting_finalizers() {
        let state = Arc::new(Mutex::new(RegistryState {
            entries: vec![Entry {
                lifecycle: Lifecycle::Running(None),
                handle: None,
                background: false,
                role: WorkerRole::Thread,
            }],
            ..RegistryState::default()
        }));
        let retired = RunningWorker {
            state: state.clone(),
            index: 0,
        }
        .complete(ExecutorResult::Exited(42))
        .retire();
        let loader =
            dotnet_assemblies::AssemblyLoader::new_bare("worker-abort-test".into()).unwrap();
        let shared = crate::state::SharedGlobalState::new(Arc::new(loader));
        shared.abort_signal().request_abort();
        assert!(!retired.begin_finalizing(|| shared.is_abort_requested()));
        assert!(matches!(
            state.lock().entries[0].lifecycle,
            Lifecycle::Retired(_)
        ));
    }

    #[test]
    fn finalizing_preserves_managed_completion() {
        let state = Arc::new(Mutex::new(RegistryState {
            entries: vec![Entry {
                lifecycle: Lifecycle::Running(None),
                handle: None,
                background: false,
                role: WorkerRole::Thread,
            }],
            ..RegistryState::default()
        }));
        let completion = WorkerCompletion {
            state: state.clone(),
            index: 0,
        };
        let retired = RunningWorker { state, index: 0 }
            .complete(ExecutorResult::Exited(42))
            .retire();
        let loader =
            dotnet_assemblies::AssemblyLoader::new_bare("worker-finalizing-test".into()).unwrap();
        let shared = crate::state::SharedGlobalState::new(Arc::new(loader));
        assert!(retired.begin_finalizing(|| shared.is_abort_requested()));
        assert!(completion.is_finished());
        assert!(matches!(
            completion.take_outcome(),
            Some(Ok(ExecutorResult::Exited(42)))
        ));
        retired.finish_finalizing();
        assert!(matches!(
            completion.state.lock().entries[0].lifecycle,
            Lifecycle::Retired(None)
        ));
    }

    #[test]
    fn shutdown_requires_retirement_and_records_failed_drain() {
        let state = Arc::new(Mutex::new(RegistryState {
            entries: vec![Entry {
                lifecycle: Lifecycle::Running(None),
                handle: None,
                background: false,
                role: WorkerRole::Thread,
            }],
            ..RegistryState::default()
        }));
        let completion = WorkerCompletion {
            state: state.clone(),
            index: 0,
        };
        let retired = RunningWorker { state, index: 0 }
            .complete(ExecutorResult::Exited(42))
            .retire();
        let loader =
            dotnet_assemblies::AssemblyLoader::new_bare("worker-shutdown-test".into()).unwrap();
        let shared = crate::state::SharedGlobalState::new(Arc::new(loader));
        assert!(retired.begin_finalizing(|| shared.is_abort_requested()));
        let rejected =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| retired.begin_shutdown()));
        assert!(rejected.is_err());
        retired.finish_finalizing();
        retired.begin_shutdown();
        let rejected =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| retired.begin_shutdown()));
        assert!(rejected.is_err());
        retired.finish_shutdown(false);
        assert_eq!(completion.phase(), "leaked");
        assert!(matches!(
            completion.take_outcome(),
            Some(Ok(ExecutorResult::Exited(42)))
        ));
    }

    #[test]
    fn quiescence_requires_no_running_or_finalizing_worker_and_idle_finalizers() {
        let registry = WorkerRegistry::default();
        registry.state.lock().entries.push(Entry {
            lifecycle: Lifecycle::Running(None),
            handle: None,
            background: false,
            role: WorkerRole::Thread,
        });
        assert!(!registry.is_quiescent(|| true));
        let running = RunningWorker {
            state: Arc::clone(&registry.state),
            index: 0,
        };
        let completed = running.complete(ExecutorResult::Exited(0));
        assert!(registry.is_quiescent(|| true));
        assert!(!registry.is_quiescent(|| false));
        let retired = completed.retire();
        assert!(registry.is_quiescent(|| true));
        let loader =
            dotnet_assemblies::AssemblyLoader::new_bare("worker-quiescence-test".into()).unwrap();
        let shared = crate::state::SharedGlobalState::new(Arc::new(loader));
        assert!(retired.begin_finalizing(|| shared.is_abort_requested()));
        // The finalizer predicate must not decide the answer while a worker can still run.
        assert!(!registry.is_quiescent(|| true));
        retired.finish_finalizing();
        assert!(registry.is_quiescent(|| true));
    }

    #[test]
    fn foreground_exit_cancels_only_after_foreground_and_finalizers_are_idle() {
        use std::cell::Cell;

        let registry = WorkerRegistry::default();
        registry.state.lock().entries.push(Entry {
            lifecycle: Lifecycle::Running(None),
            handle: None,
            background: false,
            role: WorkerRole::Thread,
        });
        let canceled = Cell::new(false);
        assert!(!registry.foreground_quiescent(|| true, || canceled.set(true)));
        registry.state.lock().entries[0].background = true;
        assert!(!registry.foreground_quiescent(|| false, || canceled.set(true)));
        assert!(!canceled.get());
        assert!(registry.foreground_quiescent(|| true, || canceled.set(true)));
        assert!(canceled.get());
        assert!(!registry.is_quiescent(|| true));
    }

    #[test]
    fn service_threads_do_not_cancel_other_entrypoints() {
        use std::cell::Cell;
        let registry = WorkerRegistry::default();
        for role in [WorkerRole::Finalizer, WorkerRole::CanonicalService] {
            registry.state.lock().entries.push(Entry {
                lifecycle: Lifecycle::Running(None),
                handle: None,
                background: true,
                role,
            });
        }
        let canceled = Cell::new(false);
        assert!(registry.foreground_quiescent(|| true, || canceled.set(true)));
        assert!(!canceled.get());
        assert!(!registry.is_quiescent(|| true));
    }

    #[test]
    fn shutdown_waits_for_worker_quiescence_notification() {
        use std::sync::mpsc;

        let registry = Arc::new(WorkerRegistry::default());
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        registry.spawn_owner(move |running| {
            let _ = entered_tx.send(());
            release_rx.recv().unwrap();
            let _ = running.complete(ExecutorResult::Exited(0)).retire();
        });
        entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let (signal_tx, signal_rx) = mpsc::channel();
        let shutdown_registry = Arc::clone(&registry);
        let shutdown = std::thread::spawn(move || {
            shutdown_registry.shutdown(|| signal_tx.send(()).unwrap());
        });
        assert!(signal_rx.recv_timeout(Duration::from_millis(20)).is_err());
        release_tx.send(()).unwrap();
        signal_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        shutdown.join().unwrap();
    }

    #[test]
    fn shutdown_joins_worker_started_after_signal() {
        use std::sync::mpsc;

        let registry = Arc::new(WorkerRegistry::default());
        let (retired_tx, retired_rx) = mpsc::channel();
        let (start_tx, start_rx) = mpsc::channel();
        let (late_tx, late_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let parent_registry = registry.clone();
        registry.spawn_owner(move |running| {
            let _retired = running.complete(ExecutorResult::Exited(0)).retire();
            let _ = retired_tx.send(());
            if start_rx.recv_timeout(Duration::from_secs(10)).is_ok() {
                parent_registry.spawn_owner(move |running| {
                    let _ = late_tx.send(());
                    let _ = release_rx.recv_timeout(Duration::from_secs(10));
                    let _ = running.complete(ExecutorResult::Exited(0)).retire();
                });
            }
        });
        let retired = retired_rx.recv_timeout(Duration::from_secs(10)).is_ok();
        let (signal_tx, signal_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let shutdown_registry = registry.clone();
        let shutdown = std::thread::spawn(move || {
            shutdown_registry.shutdown(|| {
                let _ = signal_tx.send(());
            });
            let _ = done_tx.send(());
        });
        let signaled = signal_rx.recv_timeout(Duration::from_secs(10)).is_ok();
        let deadline = Instant::now() + Duration::from_secs(10);
        while registry.state.lock().entries[0].handle.is_some() && Instant::now() < deadline {
            std::thread::yield_now();
        }
        let first_taken = registry.state.lock().entries[0].handle.is_none();
        let _ = start_tx.send(());
        let late_started = late_rx.recv_timeout(Duration::from_secs(10)).is_ok();
        let returned_early = done_rx.recv_timeout(Duration::from_millis(200)).is_ok();
        let _ = release_tx.send(());
        let completed = returned_early || done_rx.recv_timeout(Duration::from_secs(10)).is_ok();
        shutdown.join().unwrap();
        registry.shutdown(|| {});
        assert!(retired && signaled && first_taken && late_started && completed);
        assert!(
            !returned_early,
            "shutdown returned before joining the late worker"
        );
    }

    #[test]
    fn worker_registry_publishes_and_reaps_success_and_panic() {
        let registry = WorkerRegistry::default();
        let success = registry.spawn(|| ExecutorResult::Exited(42));
        let panic = registry.spawn(|| panic!("worker failure"));
        let deadline = Instant::now() + Duration::from_secs(5);
        while registry.has_running() {
            assert!(Instant::now() < deadline);
            std::thread::yield_now();
        }
        assert!(matches!(
            success.take_outcome(),
            Some(Ok(ExecutorResult::Exited(42)))
        ));
        assert!(success.is_finished());
        assert!(success.take_outcome().is_none());
        assert!(matches!(
            panic.state.lock().entries[panic.index].lifecycle,
            Lifecycle::Leaked(_)
        ));
        assert!(matches!(panic.take_outcome(), Some(Err(_))));
        registry.shutdown(|| {});
        registry.shutdown(|| {});
    }
}
