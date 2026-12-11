//! `MethodImplOptions.Synchronized` methods (ECMA-335 §II.23.1.11, §I.12.4.1.5).
//!
//! Entry runs as a frame transition before the first body instruction. The native monitor probe
//! publishes ownership on the identified frame in the same non-suspending transition that wins
//! acquisition; ordinary frame return and unwind release the published level.

#[cfg(not(feature = "multithreading"))]
use crate::stack::ops::ReflectionLookupOps;
use crate::{
    StepResult,
    error::VmError,
    stack::{
        context::VesContext,
        native_effects::NativeEntry,
        ops::{ArgumentOps, EvalStackOps, ExceptionOps, ThreadOps},
    },
};
use dotnet_types::runtime::{RuntimeType, runtime_type_from_concrete};
use dotnet_utils::ArgumentIndex;
use dotnet_value::{StackValue, object::ObjectRef};
use dotnet_vm_data::StackFrame;
use dotnet_vm_data::{FrameAddress, SynchronizedEntryState};
use dotnet_vm_ops::NULL_REF_MSG;

impl<'a, 'gc> VesContext<'a, 'gc> {
    fn synchronized_runtime_type(&self) -> Result<RuntimeType, StepResult> {
        let frame = self.frame_stack.current_frame();
        let parent = frame.state.info_handle.source.parent.clone();
        let arity = parent.definition().generic_parameters.len();
        let runtime_type = if arity == 0 {
            RuntimeType::Type(parent)
        } else {
            let arguments = frame
                .generic_inst
                .type_generics
                .iter()
                .take(arity)
                .map(|argument| runtime_type_from_concrete(self.shared.loader.as_ref(), argument))
                .collect::<Option<Vec<_>>>()
                .ok_or_else(|| {
                    StepResult::internal_error("synchronized method on an unresolved generic type")
                })?;
            RuntimeType::Generic(parent, arguments)
        };
        Ok(runtime_type)
    }

    /// Start entry for the current synchronized frame. This is called by the common driver, not
    /// by an instruction in the method body.
    pub(crate) fn start_synchronized_frame_entry(&mut self) -> StepResult {
        let frame = self.frame_stack.current_frame();
        if !frame.state.info_handle.synchronized
            || !matches!(frame.sync_entry, SynchronizedEntryState::NotEntered)
        {
            return StepResult::internal_error("invalid synchronized frame-entry transition");
        }
        let method = frame.state.info_handle.source.clone();
        let lookup = frame.generic_inst.clone();
        let instance = frame.state.info_handle.signature.instance;
        let (key, count): (Option<dotnet_vm_ops::effects::CanonicalKey>, usize) = if instance {
            let receiver = match self.get_argument(ArgumentIndex::new(0)) {
                StackValue::ObjectRef(receiver) => receiver,
                _ => {
                    self.frame_stack.current_frame_mut().sync_entry =
                        SynchronizedEntryState::Failed;
                    return StepResult::internal_error(
                        "synchronized instance receiver is not an object",
                    );
                }
            };
            if receiver.0.is_none() {
                self.frame_stack.current_frame_mut().sync_entry = SynchronizedEntryState::Failed;
                return self
                    .throw_by_name_with_message("System.NullReferenceException", NULL_REF_MSG);
            }
            self.push(StackValue::ObjectRef(receiver));
            (None, 1)
        } else {
            let runtime_type = match self.synchronized_runtime_type() {
                Ok(runtime_type) => runtime_type,
                Err(step) => {
                    self.frame_stack.current_frame_mut().sync_entry =
                        SynchronizedEntryState::Failed;
                    return step;
                }
            };
            #[cfg(feature = "multithreading")]
            {
                (
                    Some(dotnet_vm_ops::effects::CanonicalKey::Type(runtime_type)),
                    0,
                )
            }
            #[cfg(not(feature = "multithreading"))]
            {
                let object = self.get_runtime_type(runtime_type);
                self.push(StackValue::ObjectRef(object));
                (None, 1)
            }
        };

        self.start_native_inner(
            method,
            &lookup,
            None,
            None,
            NativeEntry::SynchronizedEntry {
                count,
                body: Box::new(move |mut effects| {
                    Box::pin(async move {
                        let object = if let Some(key) = key {
                            effects.0.await_canonical(key).await?
                        } else {
                            let mut vm = effects.0.vm().await?;
                            vm.pop_object()?
                        };
                        if effects.0.monitor_enter(object, None).await? {
                            Ok(())
                        } else {
                            Err(dotnet_vm_ops::effects::NativeFailure::Host(
                                dotnet_types::error::ExecutionError::InternalError(
                                    "synchronized monitor entry did not acquire".into(),
                                )
                                .into(),
                            ))
                        }
                    })
                }),
            },
            dotnet_vm_ops::effects::NativeDispatchMode::Call,
        )
    }

    pub(crate) fn mark_synchronized_entry_pending(
        &mut self,
        address: FrameAddress,
        lock: ObjectRef<'gc>,
    ) -> Result<(), VmError> {
        let Some(frame) = self.frame_stack.frame_by_address_mut(address) else {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "synchronized entry target frame is no longer live".into(),
            )
            .into());
        };
        if !frame.state.info_handle.synchronized
            || !matches!(frame.sync_entry, SynchronizedEntryState::NotEntered)
            || lock.0.is_none()
        {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "invalid synchronized entry ownership transition".into(),
            )
            .into());
        }
        frame.sync_entry = SynchronizedEntryState::Pending(lock);
        Ok(())
    }

    /// Publish the single acquired monitor level on the requested frame. The caller has just
    /// won `SyncBlock::try_enter` and must not suspend between acquisition and this write.
    pub(crate) fn publish_synchronized_entry(
        &mut self,
        address: FrameAddress,
    ) -> Result<(), VmError> {
        let Some(frame) = self.frame_stack.frame_by_address_mut(address) else {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "synchronized entry target frame is no longer live".into(),
            )
            .into());
        };
        let SynchronizedEntryState::Pending(lock) = frame.sync_entry else {
            return Err(dotnet_types::error::ExecutionError::InternalError(
                "synchronized entry acquired without a pending frame".into(),
            )
            .into());
        };
        frame.sync_entry = SynchronizedEntryState::Entered(lock);
        Ok(())
    }

    pub(crate) fn fail_synchronized_entry(&mut self, address: FrameAddress) {
        if let Some(frame) = self.frame_stack.frame_by_address_mut(address)
            && !matches!(frame.sync_entry, SynchronizedEntryState::Entered(_))
        {
            frame.sync_entry = SynchronizedEntryState::Failed;
        }
    }

    pub(crate) fn cancel_synchronized_entry(&mut self, address: FrameAddress) {
        if let Some(frame) = self.frame_stack.frame_by_address_mut(address)
            && matches!(frame.sync_entry, SynchronizedEntryState::Pending(_))
        {
            frame.sync_entry = SynchronizedEntryState::NotEntered;
        }
    }

    pub(crate) fn synchronized_entry_is_owned(&self, address: FrameAddress) -> bool {
        self.frame_stack
            .frames
            .iter()
            .chain(self.frame_stack.suspended_frames.iter())
            .find(|frame| frame.segment == address.segment && frame.identity == address.frame)
            .is_some_and(|frame| matches!(frame.sync_entry, SynchronizedEntryState::Entered(_)))
    }

    /// Releases the monitor a synchronized frame owns, after its handlers have run.
    pub(crate) fn release_synchronized_lock(&mut self, frame: &mut StackFrame<'gc>) {
        let released = release_frame_monitor(self.shared, ThreadOps::thread_id(self), frame);
        debug_assert!(released, "synchronized frame lost its monitor");
    }
}

/// Retire a frame's recorded monitor level. Abandoned frames may already have released their
/// level as part of an interrupted Monitor.Wait, so teardown does not require a successful exit.
pub(crate) fn release_frame_monitor(
    shared: &crate::state::SharedGlobalState,
    owner: dotnet_utils::ArenaId,
    frame: &mut StackFrame<'_>,
) -> bool {
    use crate::sync::{SyncBlockOps, SyncManagerOps};

    let entry = std::mem::take(&mut frame.sync_entry);
    let SynchronizedEntryState::Entered(lock) = entry else {
        return true;
    };
    lock.sync_block_index()
        .and_then(|index| shared.sync_blocks.get_sync_block(index))
        .is_some_and(|block| block.exit(owner))
}
