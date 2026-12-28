use dotnet_metrics::RuntimeMetrics;
use dotnet_utils::ArenaId;
use std::num::NonZeroUsize;

#[cfg(not(feature = "multithreading"))]
mod single_threaded;
#[cfg(feature = "multithreading")]
mod threaded;

#[cfg(all(test, not(feature = "multithreading")))]
pub(crate) use single_threaded::MONITOR_TEST_CONTENDED;
#[cfg(not(feature = "multithreading"))]
pub use single_threaded::{SyncBlock, SyncBlockManager};

#[cfg(feature = "multithreading")]
pub use threaded::{SyncBlock, SyncBlockManager};

pub trait SyncBlockOps {
    fn try_enter(&self, thread_id: ArenaId) -> bool;
    fn enter(&self, thread_id: ArenaId, metrics: &RuntimeMetrics);
    fn enter_with_timeout(
        &self,
        thread_id: ArenaId,
        timeout_ms: u64,
        metrics: &RuntimeMetrics,
    ) -> bool;
    fn exit(&self, thread_id: ArenaId) -> bool;
    fn is_owned(&self, thread_id: ArenaId) -> bool;
    fn begin_wait(
        &self,
        thread_id: ArenaId,
        deadline: Option<std::time::Instant>,
    ) -> Option<(u64, usize)>;
    fn poll_wait(&self, id: u64, deadline: Option<std::time::Instant>) -> Option<bool>;
    fn cancel_wait(&self, id: u64);
    fn restore_wait(&self, thread_id: ArenaId, recursion: usize) -> bool;
    fn pulse(&self, thread_id: ArenaId, all: bool) -> bool;
}

/// Why a `Monitor.Wait` ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WaitEnd {
    Pulsed,
    TimedOut,
    Interrupted,
}

/// Owns the queue entry until a pulse, timeout, or cancellation. No GC references.
pub(crate) struct MonitorWait {
    pub(crate) block: Arc<SyncBlock>,
    id: Option<u64>,
    recursion: usize,
    pub(crate) deadline: Option<std::time::Instant>,
    /// Set once the wait has left the queue; the monitor may still have to be acquired again.
    end: Option<WaitEnd>,
}

impl MonitorWait {
    pub(crate) fn begin(
        block: Arc<SyncBlock>,
        thread: ArenaId,
        deadline: Option<std::time::Instant>,
    ) -> Option<Self> {
        let (id, recursion) = block.begin_wait(thread, deadline)?;
        Some(Self {
            block,
            id: Some(id),
            recursion,
            deadline,
            end: None,
        })
    }
    /// `Some` once the wait has ended and `thread` owns the monitor again.
    pub(crate) fn poll(&mut self, thread: ArenaId) -> Option<WaitEnd> {
        if let Some(id) = self.id {
            let pulsed = self.block.poll_wait(id, self.deadline)?;
            self.finish(if pulsed {
                WaitEnd::Pulsed
            } else {
                WaitEnd::TimedOut
            });
        }
        self.end
            .filter(|_| self.block.restore_wait(thread, self.recursion))
    }

    /// Ends the wait early if `take_interrupt` yields an interrupt. A pulse this waiter already
    /// received wins, and then the interrupt is not taken.
    pub(crate) fn interrupt_with(&mut self, take_interrupt: impl FnOnce() -> bool) {
        let Some(id) = self.id else { return };
        if self.block.poll_wait(id, None).is_some() {
            self.finish(WaitEnd::Pulsed);
        } else if take_interrupt() {
            self.block.cancel_wait(id);
            self.finish(WaitEnd::Interrupted);
        }
    }

    fn finish(&mut self, end: WaitEnd) {
        self.id = None;
        self.end = Some(end);
    }

    #[cfg(all(test, feature = "multithreading"))]
    pub(crate) fn expire_for_test(&mut self) {
        use std::time::{Duration, Instant};

        self.deadline = Some(Instant::now() - Duration::from_secs(1));
    }
    pub(crate) fn sleep_deadline(&self) -> Option<std::time::Instant> {
        if self.id.is_some() {
            self.deadline
        } else {
            None
        }
    }
}
impl Drop for MonitorWait {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            self.block.cancel_wait(id);
        }
    }
}

pub trait SyncManagerOps {
    type Block: SyncBlockOps;

    /// Creates a sync block under a fresh index. Indices are never reused and blocks are never
    /// removed, so a published index always resolves through `get_sync_block`.
    ///
    /// Callers publish the index with `ObjectRef::get_or_assign_sync_block_index`, which assigns
    /// at most one index per object.
    fn create_sync_block(&self) -> (NonZeroUsize, Arc<Self::Block>);

    fn get_sync_block(&self, index: NonZeroUsize) -> Option<Arc<Self::Block>>;

    fn try_enter_block(
        &self,
        block: Arc<Self::Block>,
        thread_id: ArenaId,
        metrics: &RuntimeMetrics,
    ) -> bool;
}

// Re-export basic sync primitives from utils::sync.
// This allows existing code to continue using vm::sync::Arc, etc.
pub use dotnet_utils::sync::{
    AcquireAfter, Arc, AtomicBool, AtomicI8, AtomicI16, AtomicI32, AtomicI64, AtomicIsize,
    AtomicU8, AtomicU16, AtomicU32, AtomicU64, AtomicUsize, HeldLockLevel, LockLevel, OrderedMutex,
    OrderedMutexGuard, OrderedRwLock, OrderedRwLockReadGuard, OrderedRwLockWriteGuard, Ordering,
    Weak, get_current_thread_id, levels, unlocked,
};

#[cfg(feature = "multithreading")]
pub use dotnet_utils::sync::{
    Condvar, MappedRwLockReadGuard, MappedRwLockWriteGuard, Mutex, MutexGuard, RwLock,
    RwLockReadGuard, RwLockWriteGuard,
};

#[cfg(not(feature = "multithreading"))]
pub use dotnet_utils::sync::{
    Condvar, MappedRwLockReadGuard, MappedRwLockWriteGuard, Mutex, MutexGuard, RwLock,
    RwLockReadGuard, RwLockWriteGuard,
};
