//! Heap-manager operations.
//!
//! [`HeapOps`] extends `dotnet_vm_ops::ops::MemoryOps` (allocation) with access to the heap
//! manager, GC handles and finalizer bookkeeping.
use crate::heap::HeapManager;
use dotnet_vm_ops::ops::MemoryOps;

pub trait HeapOps<'gc>: MemoryOps<'gc> {
    fn heap(&self) -> &HeapManager<'gc>;
    fn gc_handles(&self) -> &crate::handles::SharedGcHandles;
    fn has_global_pending_finalizers(&self) -> bool;
    fn set_finalizer_registered(
        &self,
        object: dotnet_value::object::ObjectRef<'gc>,
        registered: bool,
    );
}
