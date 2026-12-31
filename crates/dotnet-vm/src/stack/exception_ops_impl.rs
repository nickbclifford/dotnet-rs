use super::call_ops_impl::FrameEntry;
use crate::{
    StepResult,
    error::{ExecutionError, VmError},
    stack::{
        context::VesContext,
        ops::{EvalStackOps, ExceptionOps, VmStackOps},
    },
};
use dotnet_types::{
    TypeDescription, WellKnown, generics::GenericLookup, members::MethodDescription,
};
use dotnet_value::{
    StackValue,
    object::{HeapStorage, ObjectRef},
    string::CLRString,
};
use dotnet_vm_data::{
    ExceptionState, FrameAddress, FrameReturnDestination, HandlerAddress, SearchState, UnwindState,
    UnwindTarget, exceptions::HandlerKind,
};
use dotnet_vm_ops::MemoryOps;
use dotnet_vm_ops::VesInternals;
use dotnetdll::prelude::MethodMemberIndex;

/// `HResult` that every constructor of the CoreLib exception type `name` stores, read from
/// `new T().HResult` on .NET 10.0. A type that is not listed gets the value of
/// `System.Exception`.
fn constructor_hresult(name: &str) -> i32 {
    let value: u32 = match name {
        "System.SystemException" => 0x8013_1501,
        "System.AccessViolationException"
        | "System.ArgumentNullException"
        | "System.NullReferenceException" => 0x8000_4003,
        "System.ApplicationException" => 0x8013_1600,
        "System.ArgumentException" => 0x8007_0057,
        "System.ArgumentOutOfRangeException" => 0x8013_1502,
        "System.ArithmeticException" => 0x8007_0216,
        "System.ArrayTypeMismatchException" => 0x8013_1503,
        "System.BadImageFormatException" => 0x8007_000B,
        "System.DataMisalignedException" => 0x8013_1541,
        "System.DivideByZeroException" => 0x8002_0012,
        "System.DllNotFoundException" => 0x8013_1524,
        "System.DuplicateWaitObjectException" => 0x8013_1529,
        "System.EntryPointNotFoundException" => 0x8013_1523,
        "System.FieldAccessException" => 0x8013_1507,
        "System.FormatException" => 0x8013_1537,
        "System.IndexOutOfRangeException" => 0x8013_1508,
        "System.InvalidCastException" => 0x8000_4002,
        "System.InvalidOperationException" => 0x8013_1509,
        "System.InvalidProgramException" => 0x8013_153A,
        "System.IO.FileLoadException" => 0x8013_1621,
        "System.MemberAccessException" => 0x8013_151A,
        "System.MethodAccessException" => 0x8013_1510,
        "System.MissingFieldException" => 0x8013_1511,
        "System.MissingMemberException" => 0x8013_1512,
        "System.MissingMethodException" => 0x8013_1513,
        "System.NotImplementedException" => 0x8000_4001,
        "System.NotSupportedException" => 0x8013_1515,
        "System.ObjectDisposedException" => 0x8013_1622,
        "System.OutOfMemoryException" => 0x8007_000E,
        "System.OverflowException" => 0x8013_1516,
        "System.PlatformNotSupportedException" => 0x8013_1539,
        "System.RankException" => 0x8013_1517,
        "System.Runtime.CompilerServices.RuntimeWrappedException" => 0x8013_153E,
        "System.Reflection.AmbiguousMatchException" => 0x8000_211D,
        "System.Reflection.TargetException" => 0x8013_1603,
        "System.Reflection.TargetInvocationException" => 0x8013_1604,
        "System.Reflection.TargetParameterCountException" => 0x8002_000E,
        "System.Runtime.Serialization.SerializationException" => 0x8013_150C,
        "System.Threading.SynchronizationLockException" => 0x8013_1518,
        "System.Threading.ThreadInterruptedException" => 0x8013_1519,
        "System.Threading.ThreadStateException" => 0x8013_1520,
        "System.TypeInitializationException" => 0x8013_1534,
        "System.TypeLoadException" => 0x8013_1522,
        _ => 0x8013_1500,
    };
    value.cast_signed()
}

// Private BCL fields may be absent; parameter names, when present, must be reference slots.
pub(crate) enum ExceptionStringField {
    Message,
    ParameterName,
}

impl<'a, 'gc> VesContext<'a, 'gc> {
    pub(crate) fn initialize_exception_string(
        &mut self,
        exception: ObjectRef<'gc>,
        owner: TypeDescription,
        field: ExceptionStringField,
        value: &str,
    ) {
        if matches!(field, ExceptionStringField::Message) && value.is_empty() {
            return;
        }
        let gc = self.gc;
        let text = StackValue::string(gc, CLRString::from(value)).as_object_ref();
        self.register_new_object(&text);
        exception.as_object_mut(gc, |obj| match field {
            ExceptionStringField::Message => {
                if let Some(slot) = obj.instance_storage.field::<ObjectRef>(owner, "_message") {
                    // SAFETY: F1.GcHandleRooted — text is live in this mutation and the
                    // exception's mutable GC borrow barriers its new message reference.
                    unsafe { slot.write_reference(text) };
                }
            }
            ExceptionStringField::ParameterName => {
                if obj.instance_storage.has_field(owner, "_paramName") {
                    let slot = obj
                        .instance_storage
                        .field::<ObjectRef>(owner, "_paramName")
                        .expect("ArgumentException._paramName must be an object-reference field");
                    // SAFETY: F1.GcHandleRooted — the exception write borrow barriers
                    // this field, and the parameter text is live in the same mutation.
                    unsafe { slot.write_reference(text) };
                }
            }
        });
    }

    /// Calls `DotnetRs.Process.NotifyUnhandledException(exception)` on top of the current frame,
    /// on behalf of the unwind that ends the thread. The unwind goes on in the current frame when
    /// the call returns. False, with no call made, if the core library has no
    /// `System.AppContext`, which holds the event: unit tests build such libraries.
    pub(super) fn notify_unhandled(&mut self, exception: ObjectRef<'gc>) -> Result<bool, VmError> {
        let loader = &self.shared.loader;
        let (Ok(process), Ok(_)) = (
            loader.corlib_type("DotnetRs.Process"),
            loader.corlib_type("System.AppContext"),
        ) else {
            return Ok(false);
        };
        let Some(index) = process
            .definition()
            .methods
            .iter()
            .position(|method| method.name == "NotifyUnhandledException")
        else {
            return Err(ExecutionError::InternalError(
                "support method DotnetRs.Process.NotifyUnhandledException not found".into(),
            )
            .into());
        };
        let generics = GenericLookup::default();
        let notify = self.method_info_for_dispatch(
            MethodDescription::new(process, generics.clone(), MethodMemberIndex::Method(index)),
            &generics,
        )?;
        let frame = self.frame_stack.current_frame();
        let caller = FrameAddress {
            segment: frame.segment,
            frame: frame.identity,
        };
        let argument_base = self.evaluation_stack.top_of_stack();
        self.push(StackValue::ObjectRef(exception));
        self.install_invocation_frame(
            notify,
            generics,
            argument_base,
            FrameReturnDestination::Unwind { caller },
            FrameEntry::Call,
        )?;
        Ok(true)
    }

    /// What `throw` raises for `thrown`: the object itself if it derives from
    /// `System.Exception`, and otherwise a new `RuntimeWrappedException` that holds it, which
    /// is what the CLR does for an assembly that has `WrapNonExceptionThrows` set, as every
    /// C# assembly has.
    fn wrap_unless_exception(&mut self, thrown: ObjectRef<'gc>) -> Result<ObjectRef<'gc>, VmError> {
        const WRAPPER: &str = "System.Runtime.CompilerServices.RuntimeWrappedException";
        let exception_type = self.shared.loader.corlib_wkt(WellKnown::Exception)?;
        let is_object = thrown.as_heap_storage(|storage| matches!(storage, HeapStorage::Obj(_)));
        if is_object {
            let thrown_type = dotnet_vm_ops::ReflectionOps::get_heap_description(self, thrown)?;
            if dotnet_vm_ops::ResolutionOps::is_a(self, thrown_type.into(), exception_type.into())?
            {
                return Ok(thrown);
            }
        }
        let wrapper = self.allocate_exception(
            WRAPPER,
            "An object that does not derive from System.Exception has been wrapped in a \
             RuntimeWrappedException.",
        )?;
        let wrapper_type = self.shared.loader.corlib_type(WRAPPER)?;
        let gc = self.gc;
        wrapper.as_object_mut(gc, |obj| {
            let slot = obj
                .instance_storage
                .field::<ObjectRef>(wrapper_type, "_wrappedException")
                .expect("RuntimeWrappedException._wrappedException must be a reference field");
            // SAFETY: F1.GcHandleRooted — thrown is live in this mutation and the new
            // wrapper has a GC write borrow covering this edge.
            unsafe { slot.write_reference(thrown) };
        });
        Ok(wrapper)
    }

    /// Allocates the CoreLib exception `name` without running a constructor, and stores what
    /// its constructors would have stored: the message and the `HResult`.
    pub(crate) fn allocate_exception(
        &mut self,
        name: &str,
        message: &str,
    ) -> Result<ObjectRef<'gc>, VmError> {
        let gc = self.gc;
        let exception_type = self.shared.loader.corlib_type(name)?;
        let instance = self.new_object(exception_type)?;
        let exception = self.alloc_obj_ref(gc, instance);
        let base_exception_type = self.shared.loader.corlib_wkt(WellKnown::Exception)?;
        self.initialize_exception_string(
            exception,
            base_exception_type,
            ExceptionStringField::Message,
            message,
        );
        let hresult = constructor_hresult(name);
        exception.as_object_mut(gc, |obj| {
            if let Some(slot) = obj
                .instance_storage
                .field::<i32>(base_exception_type, "_HResult")
            {
                slot.write(hresult);
            }
        });
        Ok(exception)
    }

    /// Throws the `System.TypeInitializationException` that reports a failed `.cctor` of
    /// `description` (ECMA-335 §II.10.5.3.3), optionally wrapping the exception the `.cctor`
    /// threw. The exception's `TypeName` is the failing type's name, as in the CLR.
    pub(crate) fn throw_type_initialization_exception(
        &mut self,
        description: &dotnet_types::TypeDescription,
        inner: Option<ObjectRef<'gc>>,
    ) -> StepResult {
        const NAME: &str = "System.TypeInitializationException";
        let type_name = description.type_name();
        let message = format!("The type initializer for '{type_name}' threw an exception.");
        let result = match inner {
            Some(inner) => self.throw_by_name_with_inner(NAME, &message, inner),
            None => self.throw_by_name_with_message(NAME, &message),
        };
        if let (StepResult::Exception, ExceptionState::Throwing(exception, _)) =
            (&result, *self.exception_mode)
        {
            let gc = self.gc;
            let exception_type = dotnet_vm_ops::vm_try!(self.shared.loader.corlib_type(NAME));
            let name_ref =
                StackValue::string(gc, CLRString::from(type_name.as_str())).as_object_ref();
            self.register_new_object(&name_ref);
            // `_typeName` is private BCL layout, so it is looked up by name and skipped if absent.
            exception.as_object_mut(gc, |obj| {
                if let Some(field) = obj
                    .instance_storage
                    .field::<ObjectRef>(exception_type, "_typeName")
                {
                    // SAFETY: F1.GcHandleRooted — name_ref is live in this mutation and
                    // the exception's GC write borrow covers the new field edge.
                    unsafe { field.write_reference(name_ref) };
                }
            });
        }
        result
    }

    /// Raises the exception a native method ended with. One that the native method let through
    /// from managed code it called keeps its stack trace; one it created has none yet.
    pub(crate) fn throw_from_native(&mut self, exception: ObjectRef<'gc>) -> StepResult {
        self.throw_continuing(exception)
    }

    /// Goes on with an unwind when the managed code it ran has finished.
    pub(super) fn continue_unwind(&mut self, state: UnwindState<'gc>) -> StepResult {
        *self.exception_mode = ExceptionState::Unwinding(state);
        self.handle_exception()
    }

    /// Raises an exception that was thrown before and keeps its stack trace.
    pub(super) fn throw_continuing(&mut self, exception: ObjectRef<'gc>) -> StepResult {
        if let ExceptionState::ExecutingHandler(state) = *self.exception_mode {
            self.push_handler_unwind(state);
        }
        *self.exception_mode = ExceptionState::Throwing(exception, true);
        self.handle_exception()
    }
}

impl<'a, 'gc> ExceptionOps<'gc> for VesContext<'a, 'gc> {
    fn throw_argument_out_of_range(&mut self, param_name: &str) -> StepResult {
        self.throw_argument_exception(
            "System.ArgumentOutOfRangeException",
            param_name,
            Some(param_name),
        )
    }

    fn throw_argument_null(&mut self, param_name: Option<&str>) -> StepResult {
        self.throw_argument_exception(
            "System.ArgumentNullException",
            "Value cannot be null.",
            param_name,
        )
    }

    fn throw_argument_exception(
        &mut self,
        name: &str,
        message: &str,
        param_name: Option<&str>,
    ) -> StepResult {
        let argument_type =
            dotnet_vm_ops::vm_try!(self.shared.loader.corlib_type("System.ArgumentException"));
        let result = self.throw_by_name_with_message(name, message);
        if let Some(param_name) = param_name
            && let (StepResult::Exception, ExceptionState::Throwing(exception, _)) =
                (&result, *self.exception_mode)
        {
            self.initialize_exception_string(
                exception,
                argument_type,
                ExceptionStringField::ParameterName,
                param_name,
            );
        }
        result
    }

    #[inline]
    fn throw_by_name_with_message(&mut self, name: &str, message: &str) -> StepResult {
        let obj_ref = dotnet_vm_ops::vm_try!(self.allocate_exception(name, message));

        if let ExceptionState::ExecutingHandler(state) = *self.exception_mode {
            self.push_handler_unwind(state);
        }
        *self.exception_mode = ExceptionState::Throwing(obj_ref, false);
        StepResult::Exception
    }

    #[inline]
    fn throw_by_name_with_inner(
        &mut self,
        name: &str,
        message: &str,
        inner: ObjectRef<'gc>,
    ) -> StepResult {
        let gc = self.gc;
        let obj_ref = dotnet_vm_ops::vm_try!(self.allocate_exception(name, message));
        let base_exception_type =
            dotnet_vm_ops::vm_try!(self.shared.loader.corlib_wkt(WellKnown::Exception));

        obj_ref.as_object_mut(gc, |obj| {
            if let Some(field) = obj
                .instance_storage
                .field::<ObjectRef>(base_exception_type, "_innerException")
            {
                // SAFETY: F1.GcHandleRooted — the inner exception is live during this
                // mutation and the wrapper's GC write borrow barriers the store.
                unsafe { field.write_reference(inner) };
            }
        });

        if let ExceptionState::ExecutingHandler(state) = *self.exception_mode {
            self.push_handler_unwind(state);
        }
        *self.exception_mode = ExceptionState::Throwing(obj_ref, false);
        StepResult::Exception
    }

    #[inline]
    fn throw(&mut self, exception: ObjectRef<'gc>) -> StepResult {
        let exception = dotnet_vm_ops::vm_try!(self.wrap_unless_exception(exception));
        if let ExceptionState::ExecutingHandler(state) = *self.exception_mode {
            self.push_handler_unwind(state);
        }
        *self.exception_mode = ExceptionState::Throwing(exception, false);
        self.handle_exception()
    }

    #[inline]
    fn rethrow(&mut self) -> StepResult {
        let Some(exception) = self.current_frame().exception_stack.last().cloned() else {
            return StepResult::Error(VmError::Execution(ExecutionError::InvalidCil(
                "rethrow without active exception".into(),
            )));
        };
        self.throw_continuing(exception)
    }

    #[inline]
    fn leave(&mut self, target_ip: usize) -> StepResult {
        let frame_index = self.frame_stack.len() - 1;
        // ECMA-335 III.3.46, III.3.35 and I.12.4.2.8.2.8 require a leave
        // inside a finally or fault to remain within that handler.
        if let ExceptionState::ExecutingHandler(state) = *self.exception_mode
            && state.cursor.frame_index <= frame_index
        {
            self.push_handler_unwind(state);
        }

        let cursor = HandlerAddress {
            frame_index,
            section_index: 0,
            handler_index: 0,
        };

        *self.exception_mode = ExceptionState::Unwinding(UnwindState {
            exception: None,
            target: UnwindTarget::Instruction(target_ip),
            cursor,
        });
        self.handle_exception()
    }

    #[inline]
    fn endfinally(&mut self) -> StepResult {
        match *self.exception_mode {
            ExceptionState::ExecutingHandler(state) => self.continue_unwind(state),
            _ => StepResult::Error(VmError::Execution(ExecutionError::InvalidCil(
                format!(
                    "endfinally called outside of handler, state: {:?}",
                    self.exception_mode
                )
                .into(),
            ))),
        }
    }

    #[inline]
    fn endfilter(&mut self, result: i32) -> StepResult {
        let (exception, handler, original_ip, original_stack_height) = match self.exception_mode {
            ExceptionState::Filtering(state) => (
                state.exception,
                state.handler,
                state.original_ip,
                state.original_stack_height,
            ),
            _ => {
                return StepResult::Error(VmError::Execution(ExecutionError::InvalidCil(
                    "EndFilter called but not in Filtering mode".into(),
                )));
            }
        };

        // Restore state of the frame where filter ran
        let frame = &mut self.frame_stack.frames[handler.frame_index];
        frame.state.ip = original_ip;
        frame.stack_height = original_stack_height.saturating_sub_idx(frame.base.stack);
        frame.exception_stack.pop();

        let resumed = self.resume_from_filter();
        assert_eq!(resumed.handler, handler, "endfilter resumed another filter");

        if result == 1 {
            // Result is 1: This handler is the one. Begin unwinding towards it.
            *self.exception_mode = ExceptionState::Unwinding(UnwindState {
                exception: Some(exception),
                target: UnwindTarget::Handler(handler),
                cursor: HandlerAddress {
                    frame_index: self.frame_stack.len() - 1,
                    section_index: 0,
                    handler_index: 0,
                },
            });
        } else {
            // Result is 0: Continue searching after this handler.
            *self.exception_mode = ExceptionState::Searching(SearchState {
                exception,
                cursor: HandlerAddress {
                    frame_index: handler.frame_index,
                    section_index: handler.section_index,
                    handler_index: handler.handler_index + 1,
                },
                nested_filter: self.frame_stack.active_filter(),
            });
        }

        StepResult::Exception
    }

    #[inline]
    fn ret(&mut self) -> StepResult {
        let frame_index = self.frame_stack.len() - 1;
        if let ExceptionState::ExecutingHandler(state) = *self.exception_mode
            && state.cursor.frame_index == frame_index
        {
            self.discard_handler_unwinds_from(frame_index);
            *self.exception_mode = ExceptionState::Unwinding(UnwindState {
                exception: state.exception,
                target: UnwindTarget::FrameExit,
                cursor: state.cursor,
            });
            return self.handle_exception();
        }

        let ip = self.current_frame().state.ip;
        let mut has_finally_blocks = false;
        for section in &self.current_frame().state.info_handle.exceptions {
            if section.instructions.contains(&ip)
                && section
                    .handlers
                    .iter()
                    .any(|h| matches!(h.kind, HandlerKind::Finally | HandlerKind::Fault))
            {
                has_finally_blocks = true;
                break;
            }
        }

        if has_finally_blocks {
            *self.exception_mode = ExceptionState::Unwinding(UnwindState {
                exception: None,
                target: UnwindTarget::FrameExit,
                cursor: HandlerAddress {
                    frame_index,
                    section_index: 0,
                    handler_index: 0,
                },
            });
            return self.handle_exception();
        }

        StepResult::Return
    }
}
