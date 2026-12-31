//! Frame-owned, non-moving allocations and their per-frame and per-thread budgets.

use std::{cell::Cell, ptr::NonNull};

use dotnet_utils::raw_block::{RawBlock, RawBlockError};

thread_local! {
    static THREAD_BYTES: Cell<usize> = const { Cell::new(0) };
}

/// Limits for a single request and for cumulative frame and thread allocations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameBudget {
    pub max_request: usize,
    pub per_frame: usize,
    pub per_thread: usize,
}

impl FrameBudget {
    /// The standard localloc limits: 128 MiB per request and frame, 512 MiB per thread.
    pub const DEFAULT: Self = Self {
        max_request: 0x800_0000,
        per_frame: 0x800_0000,
        per_thread: 0x2000_0000,
    };

    /// Check the requested payload size, before accounting for the minimum charge.
    pub fn check_request(&self, size: usize) -> Result<(), FrameAllocationError> {
        if size > self.max_request {
            return Err(FrameAllocationError::RequestTooLarge);
        }
        Ok(())
    }
}

impl Default for FrameBudget {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// A rejected localloc request or failure to obtain host storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameAllocationError {
    NegativeSize,
    RequestTooLarge,
    FrameBudgetExceeded,
    ThreadBudgetExceeded,
    HostAllocationFailed(RawBlockError),
}

/// Raw blocks retained for the lifetime of a single method frame.
#[derive(Debug, Default)]
pub struct FrameAllocations {
    blocks: Vec<RawBlock>,
    used: usize,
}

impl FrameAllocations {
    /// Convert a signed guest request without accepting negative sizes.
    pub fn request_size(size: isize) -> Result<usize, FrameAllocationError> {
        usize::try_from(size).map_err(|_| FrameAllocationError::NegativeSize)
    }

    /// Allocate under the standard limits.
    pub fn allocate(&mut self, size: usize) -> Result<NonNull<u8>, FrameAllocationError> {
        self.allocate_within(size, &FrameBudget::DEFAULT)
    }

    /// Allocate a zero-filled, at least 16-byte-aligned block under the given limits.
    ///
    /// Even a zero-sized payload has a distinct live allocation. Accounting charges
    /// at least 64 bytes per block, independently of the requested payload size.
    pub fn allocate_within(
        &mut self,
        size: usize,
        budget: &FrameBudget,
    ) -> Result<NonNull<u8>, FrameAllocationError> {
        self.blocks.try_reserve(1).map_err(|_| {
            FrameAllocationError::HostAllocationFailed(RawBlockError::AllocationFailed)
        })?;
        let block = self.allocate_external(size, 16, budget)?;
        let base = block.base();
        self.blocks.push(block);
        Ok(base)
    }

    /// Allocate a block owned by another component of this same frame. Its charge remains
    /// in this ledger until frame teardown, even if that component drops the block earlier.
    pub(crate) fn allocate_external(
        &mut self,
        size: usize,
        alignment: usize,
        budget: &FrameBudget,
    ) -> Result<RawBlock, FrameAllocationError> {
        budget.check_request(size)?;
        let charge = size.max(64);
        let frame_bytes = self
            .used
            .checked_add(charge)
            .filter(|&total| total <= budget.per_frame)
            .ok_or(FrameAllocationError::FrameBudgetExceeded)?;
        let thread_bytes = THREAD_BYTES.with(|bytes| {
            bytes
                .get()
                .checked_add(charge)
                .filter(|&total| total <= budget.per_thread)
                .ok_or(FrameAllocationError::ThreadBudgetExceeded)
        })?;
        let block = RawBlock::zeroed(size, alignment)
            .map_err(FrameAllocationError::HostAllocationFailed)?;
        debug_assert_eq!(charge, block.accounted_bytes());
        self.used = frame_bytes;
        THREAD_BYTES.set(thread_bytes);
        Ok(block)
    }

    pub(crate) fn release_external_charge(&mut self, charge: usize) {
        self.used -= charge;
        THREAD_BYTES.set(THREAD_BYTES.get() - charge);
    }

    /// Release all blocks and return their charges to the current thread.
    pub fn release_all(&mut self) {
        self.blocks.clear();
        let used = std::mem::take(&mut self.used);
        // A frame may be dropped during thread-local destruction. In that case
        // the gauge is already unavailable and cannot be observed again.
        let _ = THREAD_BYTES.try_with(|bytes| bytes.set(bytes.get() - used));
    }

    /// Number of blocks retained by this frame.
    pub fn len(&self) -> usize {
        self.blocks.len()
    }

    /// Whether this frame currently retains no blocks.
    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty()
    }
}

impl Drop for FrameAllocations {
    fn drop(&mut self) {
        self.release_all();
    }
}

#[cfg(test)]
mod tests {
    use super::{FrameAllocationError as Error, FrameAllocations, FrameBudget, THREAD_BYTES};
    use dotnet_utils::raw_block::{RawBlockError, live_blocks};

    fn bytes() -> usize {
        THREAD_BYTES.get()
    }

    fn budget(max_request: usize, per_frame: usize, per_thread: usize) -> FrameBudget {
        FrameBudget {
            max_request,
            per_frame,
            per_thread,
        }
    }

    #[test]
    fn signed_and_request_limits() {
        assert_eq!(FrameAllocations::request_size(-1), Err(Error::NegativeSize));
        assert_eq!(
            FrameAllocations::request_size(isize::MIN),
            Err(Error::NegativeSize)
        );
        let maximum = FrameAllocations::request_size(isize::MAX).unwrap();
        assert_eq!(maximum, isize::MAX as usize);
        let mut allocations = FrameAllocations::default();
        assert_eq!(allocations.allocate(maximum), Err(Error::RequestTooLarge));
        let limits = budget(65, 256, 256);
        assert!(allocations.allocate_within(65, &limits).is_ok());
        assert_eq!(
            allocations.allocate_within(66, &limits),
            Err(Error::RequestTooLarge)
        );
        assert_eq!(allocations.len(), 1);
    }

    #[test]
    fn frame_budget_and_failure_leave_state_unchanged() {
        let baseline = bytes();
        let blocks = live_blocks();
        let limits = budget(128, 129, baseline + 512);
        let mut allocations = FrameAllocations::default();
        allocations.allocate_within(64, &limits).unwrap();
        let one_short = budget(128, 128, baseline + 512);
        assert_eq!(
            allocations.allocate_within(65, &one_short),
            Err(Error::FrameBudgetExceeded)
        );
        assert_eq!(allocations.len(), 1);
        assert_eq!(allocations.used, 64);
        assert_eq!(bytes(), baseline + 64);
        allocations.allocate_within(65, &limits).unwrap();
        assert_eq!(allocations.used, 129);
        assert_eq!(bytes(), baseline + 129);
        assert_eq!(
            allocations.allocate_within(1, &limits),
            Err(Error::FrameBudgetExceeded)
        );
        assert_eq!(allocations.len(), 2);
        assert_eq!(allocations.used, 129);
        assert_eq!(bytes(), baseline + 129);
        assert_eq!(live_blocks(), blocks + 2);
    }

    #[test]
    fn external_home_blocks_share_localloc_budget_and_rollback() {
        let baseline = bytes();
        let mut ledger = FrameAllocations::default();
        let limits = budget(128, 128, baseline + 128);
        let block = ledger.allocate_external(32, 64, &limits).unwrap();
        assert_eq!(block.base().as_ptr().addr() % 64, 0);
        ledger.allocate_within(1, &limits).unwrap();
        assert_eq!(bytes(), baseline + 128);
        assert_eq!(
            ledger.allocate_within(1, &limits),
            Err(Error::FrameBudgetExceeded)
        );
        assert!(matches!(
            ledger.allocate_external(1, 64, &limits),
            Err(Error::FrameBudgetExceeded)
        ));
        drop(block);
        // Early drop does not make the frame's budget reusable.
        assert_eq!(bytes(), baseline + 128);
        ledger.release_all();
        assert_eq!(bytes(), baseline);
        assert!(matches!(
            ledger.allocate_external(1, 3, &limits),
            Err(Error::HostAllocationFailed(_))
        ));
        assert_eq!(bytes(), baseline);
        assert_eq!(ledger.used, 0);
    }

    #[test]
    fn thread_budget_is_shared_and_restored_on_drop() {
        let baseline = bytes();
        let blocks = live_blocks();
        let limits = budget(128, 256, baseline + 129);
        let mut first = FrameAllocations::default();
        first.allocate_within(64, &limits).unwrap();
        {
            let mut second = FrameAllocations::default();
            let one_short = budget(128, 256, baseline + 128);
            assert_eq!(
                second.allocate_within(65, &one_short),
                Err(Error::ThreadBudgetExceeded)
            );
            assert!(second.is_empty());
            assert_eq!(bytes(), baseline + 64);
            second.allocate_within(65, &limits).unwrap();
            assert_eq!(bytes(), baseline + 129);
            assert_eq!(
                first.allocate_within(1, &limits),
                Err(Error::ThreadBudgetExceeded)
            );
            assert_eq!(first.len(), 1);
            assert_eq!(first.used, 64);
            assert_eq!(live_blocks(), blocks + 2);
        }
        assert_eq!(bytes(), baseline + 64);
        first.allocate_within(65, &limits).unwrap();
        drop(first);
        assert_eq!(bytes(), baseline);
        assert_eq!(live_blocks(), blocks);
    }

    #[test]
    fn zero_size_blocks_are_distinct_and_charged() {
        let baseline = bytes();
        let mut allocations = FrameAllocations::default();
        let limits = budget(0, 128, baseline + 128);
        let first = allocations.allocate_within(0, &limits).unwrap();
        let second = allocations.allocate_within(0, &limits).unwrap();
        assert_ne!(first, second);
        assert_eq!(first.as_ptr().addr() % 16, 0);
        assert_eq!(second.as_ptr().addr() % 16, 0);
        assert_eq!(allocations.used, 128);
        assert_eq!(bytes(), baseline + 128);
        assert_eq!(
            allocations.allocate_within(0, &limits),
            Err(Error::FrameBudgetExceeded)
        );
    }

    #[test]
    fn allocation_order_and_markers_survive_growth() {
        let baseline = bytes();
        let mut allocations = FrameAllocations::default();
        let limits = budget(64, 64 * 40, baseline + 64 * 40);
        let mut pointers = Vec::new();
        for marker in 0..40u8 {
            let pointer = allocations.allocate_within(1, &limits).unwrap();
            // SAFETY: F10.RawMemoryAccessValid — the pointer addresses the first
            // byte of a live one-byte block owned by allocations.
            unsafe { pointer.as_ptr().write(marker) };
            pointers.push(pointer);
        }
        for (index, pointer) in pointers.iter().enumerate() {
            assert_eq!(*pointer, allocations.blocks[index].base());
            // SAFETY: F10.RawMemoryAccessValid — each pointer still addresses
            // the initialized byte of its live block in allocations.
            assert_eq!(unsafe { pointer.as_ptr().read() }, index as u8);
        }
    }

    #[test]
    fn release_all_is_idempotent_and_reusable() {
        let baseline = bytes();
        let blocks = live_blocks();
        let mut allocations = FrameAllocations::default();
        allocations.allocate(1).unwrap();
        allocations.allocate(0).unwrap();
        assert_eq!(live_blocks(), blocks + 2);
        allocations.release_all();
        assert!(allocations.is_empty());
        assert_eq!(allocations.used, 0);
        assert_eq!(bytes(), baseline);
        assert_eq!(live_blocks(), blocks);
        allocations.release_all();
        assert_eq!(bytes(), baseline);
        allocations.allocate(1).unwrap();
        drop(allocations);
        assert_eq!(bytes(), baseline);
        assert_eq!(live_blocks(), blocks);
    }

    #[test]
    fn overflow_and_invalid_layout_leave_state_unchanged() {
        let baseline = bytes();
        let blocks = live_blocks();
        let mut allocations = FrameAllocations::default();
        let unlimited = budget(usize::MAX, usize::MAX, usize::MAX);
        allocations.used = usize::MAX;
        assert_eq!(
            allocations.allocate_within(1, &unlimited),
            Err(Error::FrameBudgetExceeded)
        );
        allocations.used = 0;
        THREAD_BYTES.set(usize::MAX);
        assert_eq!(
            allocations.allocate_within(1, &unlimited),
            Err(Error::ThreadBudgetExceeded)
        );
        THREAD_BYTES.set(baseline);
        assert_eq!(
            allocations.allocate_within(isize::MAX as usize, &unlimited),
            Err(Error::HostAllocationFailed(RawBlockError::LayoutOverflow))
        );
        assert_eq!(allocations.len(), 0);
        assert_eq!(allocations.used, 0);
        assert_eq!(bytes(), baseline);
        assert_eq!(live_blocks(), blocks);
    }

    #[test]
    fn frame_blocks_survive_suspension_and_restoration() {
        use crate::{BasePointer, FrameStack, MethodInfo};
        use dotnet_types::{TypeDescription, generics::GenericLookup, members::MethodDescription};
        use dotnetdll::{binary::signature::kinds::CallingConvention, prelude::*};

        static SIGNATURE: ManagedMethod<MethodType> = ManagedMethod {
            instance: true,
            explicit_this: false,
            calling_convention: CallingConvention::Default,
            parameters: Vec::new(),
            return_type: ReturnType(Vec::new(), None),
            varargs: None,
        };
        let method = MethodInfo {
            signature: &SIGNATURE,
            locals: &[],
            max_stack: 0,
            exceptions: Vec::new(),
            instructions: &[],
            // These sentinels suffice: this test moves frames without executing metadata.
            source: MethodDescription::new(
                TypeDescription::NULL,
                GenericLookup::default(),
                MethodMemberIndex::Method(0),
            ),
            is_cctor: false,
            synchronized: false,
            async_body: None,
            homes: None,
            profile_id: dotnet_profiler::MethodId::UNKNOWN,
        };
        let baseline = live_blocks();
        let baseline_bytes = bytes();
        let mut frames = FrameStack::new();
        // A filter owned by frame 0, whose operand window starts at slot 1.
        let filter = crate::FilterState {
            exception: dotnet_value::object::ObjectRef(None),
            handler: crate::HandlerAddress {
                frame_index: 0,
                section_index: 0,
                handler_index: 0,
            },
            original_ip: 0,
            original_stack_height: dotnet_utils::StackSlotIndex::new(0),
        };
        let mut operands = crate::EvaluationStack::new();
        let ints = |operands: &crate::EvaluationStack<'_>| -> Vec<i32> {
            operands
                .stack
                .iter()
                .map(|value| match value {
                    dotnet_value::StackValue::Int32(value) => *value,
                    _ => panic!("test operands are Int32"),
                })
                .collect()
        };
        // One unwind has reached the filter's frame, the other the frame that the filter detaches.
        let unwind = |frame_index| crate::SavedHandlerUnwind {
            state: crate::UnwindState {
                exception: None,
                target: crate::UnwindTarget::FrameExit,
                cursor: filter.handler,
            },
            step: crate::UnwindStep::Call { frame_index },
        };
        let mut unwinds = vec![unwind(0), unwind(1)];
        for value in [10, 20, 30] {
            operands.push(dotnet_value::StackValue::Int32(value));
        }
        for _ in 0..2 {
            frames.push_frame(
                BasePointer::default(),
                method.clone(),
                Default::default(),
                Default::default(),
            );
        }
        frames.frames[0].base.stack = dotnet_utils::StackSlotIndex::new(1);
        let serial = frames.issue_home_serial();
        let layout = crate::frame_homes::FrameHomeLayout::new(
            dotnet_value::layout::FieldLayoutManager {
                fields: Default::default(),
                total_size: 16,
                alignment: 16,
                gc_desc: Default::default(),
                has_ref_fields: false,
            },
            Box::new([]),
            Box::new([]),
        );
        let layout = std::sync::Arc::new(layout);
        frames.frames[1].homes =
            crate::frame_homes::FrameHomes::allocate(layout.clone(), serial).unwrap();
        let temporary_serial = frames.issue_home_serial();
        let frame = &mut frames.frames[1];
        let temporary = frame
            .homes
            .allocate_temporary(layout, temporary_serial, &mut frame.state.allocations)
            .unwrap();
        let home = frames.home_block(serial).unwrap();
        let pointer = frames.frames[1].state.allocations.allocate(1).unwrap();
        // SAFETY: F10.RawMemoryAccessValid — the frame owns this live one-byte block.
        unsafe { pointer.as_ptr().write(0x5a) };

        frames.suspend_for_filter(filter, &mut operands, &mut unwinds);
        assert_eq!(frames.frames.len(), 1);
        assert_eq!(frames.suspended_frames().count(), 1);
        assert_eq!(
            frames.suspended_filters()[0].frames()[0]
                .state
                .allocations
                .len(),
            1
        );
        assert_eq!(ints(&operands), [10]);
        assert_eq!(frames.active_filter(), Some(filter));
        assert_eq!(unwinds, []);
        unwinds.push(unwind(5));
        operands.push(dotnet_value::StackValue::Int32(40));
        assert_eq!(live_blocks(), baseline + 3);
        assert_eq!(frames.home_block(serial), Some(home));
        assert_eq!(frames.home_block(temporary_serial), Some((temporary, 16)));
        frames.frames[0].state.allocations.allocate(4096).unwrap();
        frames.push_frame(
            BasePointer::default(),
            method.clone(),
            Default::default(),
            Default::default(),
        );
        let inner_pointer = frames.frames[1].state.allocations.allocate(1).unwrap();
        // SAFETY: F10.RawMemoryAccessValid — this active frame owns the live byte.
        unsafe { inner_pointer.as_ptr().write(0x7b) };
        frames.suspend_for_filter(filter, &mut operands, &mut unwinds);
        assert_eq!(frames.suspended_frames().count(), 2);
        assert_eq!(unwinds, []);
        operands.push(dotnet_value::StackValue::Int32(50));
        assert_eq!(frames.suspended_filters().len(), 2);
        assert_eq!(frames.home_block(serial), Some(home));
        assert_eq!(
            frames.resume_from_filter(&mut operands, &mut unwinds),
            filter
        );
        // SAFETY: F10.RawMemoryAccessValid — the restored inner frame owns the byte.
        assert_eq!(unsafe { inner_pointer.as_ptr().read() }, 0x7b);
        assert_eq!(unwinds, [unwind(5)]);
        assert_eq!(ints(&operands), [10, 40]);
        frames.pop();
        assert_eq!(frames.suspended_filters().len(), 1);
        assert_eq!(frames.home_block(serial), Some(home));
        assert_eq!(
            frames.resume_from_filter(&mut operands, &mut unwinds),
            filter
        );
        assert_eq!(frames.suspended_frames().count(), 0);
        assert_eq!(frames.active_filter(), None);
        assert_eq!(unwinds, [unwind(0), unwind(1)]);
        assert_eq!(ints(&operands), [10, 20, 30]);
        assert_eq!(frames.frames.len(), 2);
        assert_eq!(frames.frames[1].state.allocations.len(), 1);
        // SAFETY: F10.RawMemoryAccessValid — the restored frame still owns the
        // initialized byte; moving frames did not move or release its allocation.
        assert_eq!(unsafe { pointer.as_ptr().read() }, 0x5a);
        assert_eq!(live_blocks(), baseline + 4);
        assert_eq!(frames.home_block(serial), Some(home));
        assert_eq!(frames.home_block(temporary_serial), Some((temporary, 16)));
        frames.suspend_for_filter(filter, &mut operands, &mut unwinds);
        frames.push_frame(
            BasePointer::default(),
            method,
            Default::default(),
            Default::default(),
        );
        frames.frames[1].state.allocations.allocate(8).unwrap();
        frames.suspend_for_filter(filter, &mut operands, &mut unwinds);
        assert_eq!(frames.suspended_filters().len(), 2);
        frames.clear_suspended();
        assert_eq!(frames.suspended_filters().len(), 0);
        assert!(frames.home_block(serial).is_none());
        assert!(frames.home_block(temporary_serial).is_none());
        frames.clear();
        assert_eq!(live_blocks(), baseline);
        assert_eq!(bytes(), baseline_bytes);
    }
}
