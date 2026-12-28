//! Threading intrinsic handlers for monitor/lock and atomic runtime operations.
//!
//! This crate contains `#[dotnet_intrinsic]` handlers for
//! `System.Threading.Monitor`, `System.Threading.Interlocked`, and
//! `System.Threading.Volatile` call paths.
//!
//! Atomic/interlocked handlers call the following [`RawMemoryOps`] methods
//! directly: [`RawMemoryOps::compare_exchange_atomic`],
//! [`RawMemoryOps::exchange_atomic`], [`RawMemoryOps::exchange_add_atomic`],
//! [`RawMemoryOps::load_atomic`], and [`RawMemoryOps::store_atomic`].
//!
//! ## Host Trait
//!
//! VM contexts integrate this crate through [`ThreadingIntrinsicHost<'gc>`],
//! which composes [`ThreadingBaseOps<'gc>`], [`MonitorHost<'gc>`], [`RawMemoryOps<'gc>`],
//! [`StackSlotWriteHost<'gc>`], [`ManagedThreadHost<'gc>`], and [`PoolHost<'gc>`].
//!
//! [`MonitorHost<'gc>`] defines the monitor-specific synchronization hooks used
//! by `Monitor.Enter`/`TryEnter`/`Exit` handlers: sync-block lookup/creation
//! (`monitor_get_sync_block_for_object`,
//! `monitor_get_or_create_sync_block_for_object`), acquisition (`monitor_try_enter`), and release
//! (`monitor_exit`).
//!
//! See `docs/BUILD_TIME_CODE_GENERATION.md` for how intrinsic handlers are
//! discovered and wired into generated dispatch tables.

use dotnet_types::TypeDescription;
use dotnet_utils::{ArenaId, gc::GCHandle};
use dotnet_value::{StackValue, object::ObjectRef};
use dotnet_vm_ops::ops::{RawMemoryOps, ThreadingBaseOps};

/// Turns a failed atomic access into the exception the CLR raises for it. A `ref T` target can be an
/// unmanaged address, which may be null.
pub(crate) fn memory_access_failure<'gc, T: ThreadingIntrinsicHost<'gc>>(
    ctx: &mut T,
    error: dotnet_types::error::MemoryAccessError,
) -> dotnet_vm_data::StepResult {
    use dotnet_types::error::MemoryAccessError;
    match error {
        MemoryAccessError::NullPointer(_) => ctx.throw_by_name_with_message(
            "System.NullReferenceException",
            "Object reference not set to an instance of an object.",
        ),
        MemoryAccessError::UnalignedAccess(_) => ctx.throw_by_name_with_message(
            "System.DataMisalignedException",
            "Object accessed by unaligned reference.",
        ),
        error => dotnet_vm_data::StepResult::Error(error.into()),
    }
}

/// Unwraps an atomic access result, or returns from the handler with [`memory_access_failure`].
macro_rules! try_memory {
    ($ctx:expr, $result:expr) => {
        match $result {
            Ok(value) => value,
            Err(error) => return $crate::memory_access_failure($ctx, error),
        }
    };
}
pub(crate) use try_memory;

pub(crate) mod atomic_dispatch;
pub mod events;
pub mod interlocked;
pub mod low_level_lock;
pub mod monitor;
pub mod pool;
pub mod thread;
pub mod volatile;

pub trait MonitorHost<'gc> {
    type SyncBlock: Clone;

    fn monitor_get_sync_block_for_object(&self, object: ObjectRef<'gc>) -> Option<Self::SyncBlock>;

    fn monitor_get_or_create_sync_block_for_object(
        &self,
        object: ObjectRef<'gc>,
        gc: GCHandle<'gc>,
    ) -> Self::SyncBlock;

    fn monitor_try_enter(&self, sync_block: &Self::SyncBlock, thread_id: ArenaId) -> bool;

    fn monitor_exit(&self, sync_block: &Self::SyncBlock, thread_id: ArenaId) -> bool;
    fn monitor_is_owned(&self, sync_block: &Self::SyncBlock, thread_id: ArenaId) -> bool;
    fn monitor_pulse(&self, sync_block: &Self::SyncBlock, thread_id: ArenaId, all: bool) -> bool;
}

pub trait StackSlotWriteHost<'gc> {
    fn threading_set_stack_slot(
        &mut self,
        index: dotnet_utils::StackSlotIndex,
        value: StackValue<'gc>,
    );
}

/// VM-local lifecycle operations for the deliberately small managed-`Thread` subset.
///
/// The intrinsic crate owns the public stack contract while the VM owns the parent-arena
/// registry and worker-executor lifecycle. Implementations must root transferred references in
/// their owning arenas for as long as a worker can use them.
pub trait ManagedThreadHost<'gc> {
    fn threading_current_thread(
        &mut self,
        thread_type: TypeDescription,
    ) -> dotnet_vm_data::StepResult;

    /// Registers an unstarted thread for a `Thread` object whose constructor is running.
    fn threading_initialize_thread(&mut self, thread: ObjectRef<'gc>)
    -> dotnet_vm_data::StepResult;

    /// Runs the thread's `StartHelper` on a new worker.
    fn threading_start_managed_thread(
        &mut self,
        thread: ObjectRef<'gc>,
    ) -> dotnet_vm_data::StepResult;

    /// Pushes the thread's `ThreadState` flags.
    fn threading_state(&mut self, thread: ObjectRef<'gc>) -> dotnet_vm_data::StepResult;

    fn threading_interrupt(&mut self, thread: ObjectRef<'gc>) -> dotnet_vm_data::StepResult;

    fn threading_set_priority(
        &mut self,
        thread: ObjectRef<'gc>,
        priority: i32,
    ) -> dotnet_vm_data::StepResult;

    fn threading_managed_id(&mut self, thread: ObjectRef<'gc>) -> dotnet_vm_data::StepResult;

    fn threading_background(
        &mut self,
        thread: ObjectRef<'gc>,
        value: Option<bool>,
    ) -> dotnet_vm_data::StepResult;
}

/// VM-owned accounting and worker lifecycle for CoreLib's managed work queue.
pub trait PoolHost<'gc> {
    fn pool_request(&mut self) -> dotnet_vm_data::StepResult;
    fn pool_placeholder(&mut self) -> dotnet_vm_data::StepResult;
    fn pool_complete(&self);
    fn pool_completed_count(&self) -> i64;
    fn pool_worker_count(&self) -> i32;
    fn pool_set_min(&self, worker: i32, io: i32) -> bool;
    fn pool_set_max(&self, worker: i32, io: i32) -> bool;
    fn pool_min(&self) -> (i32, i32);
    fn pool_max(&self) -> (i32, i32);
    fn pool_available(&self) -> (i32, i32);
}

dotnet_vm_ops::trait_alias! {
    pub trait ThreadingIntrinsicHost<'gc> =
        ThreadingBaseOps<'gc>
        + MonitorHost<'gc>
        + RawMemoryOps<'gc>
        + StackSlotWriteHost<'gc>
        + ManagedThreadHost<'gc>
        + PoolHost<'gc>;
}
