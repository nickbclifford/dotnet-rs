//! Exception handling runtime for two-pass ECMA-335-style structured exception handling.
//!
//! The runtime follows the ECMA-335 two-pass model:
//! 1. **Search pass** scans enclosing protected sections to find a matching `catch`/`filter`.
//! 2. **Unwind pass** runs `finally`/`fault` handlers while unwinding frames toward the target.
//!
//! [`ExceptionHandlingSystem`] drives these transitions via [`ExceptionHandlingSystem::handle_exception`],
//! with internal phase entry points in `begin_throwing`, `search_for_handler`, and `unwind`.
//!
//! This crate also parses and executes exception metadata using core VES data types from
//! `dotnet-vm-data`, including [`ExceptionState`], [`ProtectedSection`], and [`Handler`].
//! See `docs/EXCEPTION_HANDLING.md` for a full design walkthrough.

use dotnet_types::{
    TypeDescription, WellKnown,
    error::{MemoryAccessError, TypeResolutionError, VmError},
    members::MethodDescription,
};
use dotnet_utils::{StackSlotIndex, gc::GCHandle};
use dotnet_value::{
    StackValue,
    layout::{LayoutManager, Scalar},
    object::{HeapStorage, Object, ObjectRef},
    pointer::PointerOrigin,
    string::CLRString,
};
use dotnet_vm_data::{
    AsyncEntry, AsyncReceiver, ExceptionState, FilterState, FrameAddress, HandlerAddress,
    ManagedException, ProtectedSection, SearchState, StepResult, UnwindState, UnwindTarget,
    exceptions::{Handler, HandlerKind},
};
use dotnet_vm_ops::ops::{ExceptionContext, ResolutionOps};
use dotnetdll::prelude::*;
use std::{cmp::Reverse, collections::HashMap, ops::Range};

pub mod trace;

fn read_exception_string_field<'gc>(
    obj: &Object<'gc>,
    _gc: &GCHandle<'gc>,
    exception_type: &TypeDescription,
    field_name: &str,
) -> Option<String> {
    if !obj.instance_storage.has_field(*exception_type, field_name) {
        return None;
    }

    let field = obj
        .instance_storage
        .field::<ObjectRef<'gc>>(*exception_type, field_name)
        .expect("Exception string field must be an object reference");
    // SAFETY: F1.GcHandleRooted — the live exception traces its string field, and the
    // current GC handle carries the lifetime of the decoded reference.
    let field_ref = unsafe { field.read_reference() };
    let field_inner = field_ref.0?;

    let storage = &field_inner.borrow().storage;
    if let HeapStorage::Str(clr_str) = storage {
        Some(clr_str.as_string())
    } else {
        None
    }
}

fn write_exception_reference<'gc>(
    ctx: &mut dyn ExceptionContext<'gc>,
    exception: ObjectRef<'gc>,
    exception_type: TypeDescription,
    field_name: &str,
    value: impl FnOnce(&dyn ExceptionContext<'gc>) -> ObjectRef<'gc>,
) -> Result<(), MemoryAccessError> {
    let offset = exception.as_object(|obj| {
        let field = obj
            .instance_storage
            .layout()
            .get_field(exception_type, field_name)?;
        assert!(matches!(
            field.layout.as_ref(),
            LayoutManager::Scalar(Scalar::ObjectRef)
        ));
        Some(field.position)
    });
    let Some(offset) = offset else {
        return Ok(());
    };

    let origin = PointerOrigin::Heap(exception);
    #[cfg(feature = "multithreading")]
    let origin = match exception.as_ptr_info() {
        Some((ptr, owner)) if owner != dotnet_utils::sync::get_current_thread_id() => {
            let lease = dotnet_utils::gc::try_acquire_lease(owner)
                .ok_or(MemoryAccessError::CrossArenaViolation)?;
            // SAFETY: F1.ArenaGenerationMatch; F1.GcHandleRooted — exception is live in this
            // mutation, and the lease pins the registration of its recorded owner.
            let origin = unsafe { dotnet_value::pointer::CrossArenaOrigin::new(ptr, &lease) };
            PointerOrigin::CrossArenaObjectRef(origin)
        }
        _ => origin,
    };

    let value = StackValue::ObjectRef(value(ctx));
    // SAFETY: F10.RawMemoryAccessValid — the live exception's layout identifies this exact
    // reference slot. The VM memory operation takes the write guard and applies the barrier.
    unsafe { ctx.write_unaligned(origin, offset, value, &Scalar::ObjectRef.into()) }
}

/// Extracts human-readable information from a managed exception object.
pub fn extract_managed_exception<'gc>(
    gc: &GCHandle<'gc>,
    exception: ObjectRef<'gc>,
    ctx: &dyn ExceptionContext<'gc>,
) -> ManagedException {
    let mut message = None;
    let mut stack_trace = None;

    let _exc_ref = exception
        .0
        .expect("Extracting information from a null exception reference");
    let exc_type = ctx
        .get_heap_description(exception)
        .expect("Failed to get type description for exception object");
    let type_name = exc_type.type_name();

    let exception_type = ctx
        .loader()
        .corlib_wkt(WellKnown::Exception)
        .expect("Failed to resolve System.Exception type");

    exception.as_object(|obj| {
        message = read_exception_string_field(obj, gc, &exception_type, "_message");
        stack_trace = read_exception_string_field(obj, gc, &exception_type, "_stackTraceString");
    });

    ManagedException {
        type_name,
        message,
        stack_trace,
    }
}

/// Parses exception handler metadata from an assembly into a structured format.
pub fn parse<'a, 'gc, T>(
    source: impl IntoIterator<Item = &'a body::Exception>,
    ctx: &T,
) -> Result<Vec<ProtectedSection>, TypeResolutionError>
where
    T: ResolutionOps<'gc> + ?Sized,
{
    let mut sections: HashMap<Range<usize>, Vec<Handler>> = HashMap::new();
    for exc in source {
        use body::ExceptionKind::*;
        let try_range = exc.try_offset..exc.try_offset + exc.try_length;
        let handler_range = exc.handler_offset..exc.handler_offset + exc.handler_length;

        let kind = match &exc.kind {
            TypedException(t) => HandlerKind::Catch(ctx.make_concrete(t)?),
            Filter { offset } => HandlerKind::Filter {
                clause_offset: *offset,
            },
            Finally => HandlerKind::Finally,
            Fault => HandlerKind::Fault,
        };

        sections.entry(try_range).or_default().push(Handler {
            instructions: handler_range,
            kind,
        });
    }

    let mut v: Vec<_> = sections
        .into_iter()
        .map(|(instructions, handlers)| ProtectedSection {
            instructions,
            handlers,
        })
        .collect();

    // Sort sections such that inner blocks come before outer blocks.
    // This ensures that when searching for a handler, we find the most specific one first.
    v.sort_by_key(|s| (Reverse(s.instructions.start), s.instructions.end));
    Ok(v)
}

pub struct ExceptionHandlingSystem;

impl ExceptionHandlingSystem {
    pub fn handle_exception<'gc>(
        &self,
        ctx: &mut dyn ExceptionContext<'gc>,
        gc: GCHandle<'gc>,
    ) -> StepResult {
        match *ctx.exception_mode() {
            // IMPORTANT: Never return Continue from exception handling states.
            // Returning Continue allows the optimized batch loop to keep executing
            // instructions without re-checking the current frame/exception state,
            // which can lead to corruption after stack or state transitions.
            ExceptionState::None => StepResult::Exception,
            ExceptionState::Throwing(exception, preserve) => {
                let detail = dotnet_profiler::text(|| {
                    ctx.get_heap_description(exception)
                        .map(|description| description.type_name())
                        .unwrap_or_default()
                });
                dotnet_profiler::exception_thrown(detail);
                let _profile =
                    dotnet_profiler::activity(dotnet_profiler::Activity::ExceptionThrow, detail);
                self.begin_throwing(ctx, exception, gc, preserve)
            }
            ExceptionState::Searching(state) => {
                let _profile = dotnet_profiler::activity(
                    dotnet_profiler::Activity::ExceptionSearch,
                    dotnet_profiler::Detail::NONE,
                );
                self.search_for_handler(ctx, gc, state.exception, state.cursor)
            }
            ExceptionState::Unwinding(state) => {
                let _profile = dotnet_profiler::activity(
                    dotnet_profiler::Activity::ExceptionUnwind,
                    dotnet_profiler::Detail::NONE,
                );
                self.unwind(ctx, gc, state.exception, state.target, state.cursor)
            }
            ExceptionState::Filtering(_) | ExceptionState::ExecutingHandler(_) => {
                StepResult::Exception
            }
        }
    }

    fn begin_throwing<'gc>(
        &self,
        ctx: &mut dyn ExceptionContext<'gc>,
        exception: ObjectRef<'gc>,
        gc: GCHandle<'gc>,
        preserve_stack_trace: bool,
    ) -> StepResult {
        let frame = ctx.frame_stack().current_frame();
        if ctx.tracer_enabled() {
            ctx.tracer().trace_exception(
                ctx.indent(),
                &format!("{:?}", exception),
                &format!(
                    "{:?} at IP {}",
                    frame.state.info_handle.source, frame.state.ip
                ),
            );
        }

        // Capture and store stack trace
        let exception_type = match ctx.loader().corlib_wkt(WellKnown::Exception) {
            Ok(t) => t,
            Err(e) => return StepResult::Error(e.into()),
        };

        if let Err(error) = trace::begin(ctx, gc, exception, exception_type, preserve_stack_trace) {
            return StepResult::Error(error.into());
        }

        let mut existing_trace = None;
        if preserve_stack_trace {
            exception.as_object(|obj| {
                existing_trace =
                    read_exception_string_field(obj, &gc, &exception_type, "_stackTraceString");
            });
        }

        if !preserve_stack_trace || existing_trace.is_none() {
            let mut trace = String::new();

            let format_params = |method: &MethodDescription| {
                let mut params_str = String::new();
                for (i, param) in method.signature().parameters.iter().enumerate() {
                    if i > 0 {
                        params_str.push_str(", ");
                    }
                    params_str.push_str(&param.1.show(method.resolution().definition()));
                    let Some(meta) = method.method().parameter_metadata.get(i) else {
                        continue;
                    };
                    if let Some(name) = meta.as_ref().and_then(|m| m.name.as_ref()) {
                        params_str.push(' ');
                        params_str.push_str(name);
                    }
                }
                params_str
            };

            // If we're in an intrinsic, record it first
            if let Some(intrinsic) = ctx.current_intrinsic() {
                let type_name = intrinsic.parent.type_name();
                let method_name = intrinsic.method().name.to_string();
                let params = format_params(&intrinsic);
                trace.push_str(&format!(
                    "   at {}.{}({}) [Intrinsic]\n",
                    type_name, method_name, params
                ));
            }

            let boundaries = ctx.native_boundaries();
            for frame in ctx.frame_stack().frames.iter().rev() {
                let address = dotnet_vm_data::FrameAddress {
                    segment: frame.segment,
                    frame: frame.identity,
                };
                for (_, id, method, ip) in boundaries
                    .iter()
                    .rev()
                    .filter(|(caller, _, _, _)| *caller == address)
                {
                    trace.push_str(&format!(
                        "   at {}.{}({}) [Native {}] in IP {}\n",
                        method.parent.type_name(),
                        method.method().name,
                        format_params(method),
                        id.0,
                        ip
                    ));
                }
                let method = &frame.state.info_handle.source;
                let type_name = method.parent.type_name();
                let method_name = method.method().name.to_string();
                let params = format_params(method);
                let ip = frame.state.ip;
                if method.resolution().is_dynamic_method() {
                    trace.push_str(&format!("   at {}({})\n", method_name, params));
                } else {
                    trace.push_str(&format!(
                        "   at {}.{}({}) in IP {}\n",
                        type_name, method_name, params, ip
                    ));
                }
            }

            if let Err(error) = write_exception_reference(
                ctx,
                exception,
                exception_type,
                "_stackTraceString",
                |ctx| {
                    let text = ObjectRef::new(gc, HeapStorage::Str(CLRString::from(trace)));
                    ctx.register_new_object(&text);
                    text
                },
            ) {
                return StepResult::Error(error.into());
            }
        }

        // A filter that is running stays suspended in the frame stack: if this exception is not
        // handled inside it, the search it interrupted resumes.
        let nested_filter = ctx.frame_stack().active_filter();

        *ctx.exception_mode_mut() = ExceptionState::Searching(SearchState {
            exception,
            cursor: HandlerAddress {
                frame_index: ctx.frame_stack().len() - 1,
                section_index: 0,
                handler_index: 0,
            },
            nested_filter,
        });
        self.handle_exception(ctx, gc)
    }

    fn search_for_handler<'gc>(
        &self,
        ctx: &mut dyn ExceptionContext<'gc>,
        gc: GCHandle<'gc>,
        exception: ObjectRef<'gc>,
        cursor: HandlerAddress,
    ) -> StepResult {
        let filter_frame = match ctx.exception_mode() {
            ExceptionState::Searching(state) => state.nested_filter.map(|f| f.handler.frame_index),
            _ => None,
        };
        let stop_frame = filter_frame.unwrap_or(0);

        // Search from the cursor's frame down to the stop frame
        for frame_index in (stop_frame..=cursor.frame_index).rev() {
            let caller = {
                let frame = &ctx.frame_stack().frames[frame_index];
                dotnet_vm_data::FrameAddress {
                    segment: frame.segment,
                    frame: frame.identity,
                }
            };
            if let Some(destination) = ctx.native_capture_at(caller) {
                *ctx.exception_mode_mut() = ExceptionState::Unwinding(UnwindState {
                    exception: Some(exception),
                    target: UnwindTarget::Native {
                        caller,
                        destination,
                    },
                    cursor: HandlerAddress {
                        frame_index: ctx.frame_stack().len() - 1,
                        section_index: 0,
                        handler_index: 0,
                    },
                });
                return self.handle_exception(ctx, gc);
            }
            // A filter cannot contain protected regions (ECMA-335 I.12.4.2.7).
            // Its owning frame's handlers protect the original throw, not the
            // filter exception. Only callees can handle the latter.
            if filter_frame == Some(frame_index) {
                break;
            }
            trace::visit(ctx, exception, frame_index);
            let frame = &ctx.frame_stack().frames[frame_index];
            if matches!(
                frame.sync_entry,
                dotnet_vm_data::SynchronizedEntryState::Failed
            ) {
                continue;
            }
            let ip = frame.state.ip;
            let exceptions = frame.state.info_handle.exceptions.clone();

            let section_start = if frame_index == cursor.frame_index {
                cursor.section_index
            } else {
                0
            };

            for (section_index, section) in exceptions.iter().enumerate().skip(section_start) {
                // Only consider sections that protect the current instruction pointer
                if !section.instructions.contains(&ip) {
                    continue;
                }

                let handler_start =
                    if frame_index == cursor.frame_index && section_index == cursor.section_index {
                        cursor.handler_index
                    } else {
                        0
                    };

                for (handler_index, handler) in
                    section.handlers.iter().enumerate().skip(handler_start)
                {
                    match &handler.kind {
                        HandlerKind::Catch(t) => {
                            let _exc_ref = match exception.0 {
                                Some(v) => v,
                                None => {
                                    return StepResult::Error(VmError::from(
                                        TypeResolutionError::InvalidHandle,
                                    ));
                                }
                            };
                            let exc_type = match ctx.get_heap_description(exception) {
                                Ok(v) => v,
                                Err(e) => return StepResult::Error(e.into()),
                            };
                            let catch_type = t.clone();

                            match ctx.is_a(exc_type.into(), catch_type) {
                                Ok(true) => {
                                    // Match found! Start the unwind phase towards this handler.
                                    *ctx.exception_mode_mut() =
                                        ExceptionState::Unwinding(UnwindState {
                                            exception: Some(exception),
                                            target: UnwindTarget::Handler(HandlerAddress {
                                                frame_index,
                                                section_index,
                                                handler_index,
                                            }),
                                            cursor: HandlerAddress {
                                                frame_index: ctx.frame_stack().len() - 1,
                                                section_index: 0,
                                                handler_index: 0,
                                            },
                                        });
                                    return StepResult::Exception;
                                }
                                Ok(false) => {}
                                Err(e) => return StepResult::Error(e.into()),
                            }
                        }
                        HandlerKind::Filter { clause_offset } => {
                            // Filter found! Suspend current execution and run the filter block.
                            let handler_addr = HandlerAddress {
                                frame_index,
                                section_index,
                                handler_index,
                            };
                            // Save the frame that owns the filter, not the throwing frame.
                            // Restoration expects an absolute evaluation-stack height.
                            let filter_frame = &ctx.frame_stack().frames[frame_index];
                            let original_ip = filter_frame.state.ip;
                            let original_stack_height =
                                filter_frame.base.stack + filter_frame.stack_height;

                            let filter = FilterState {
                                exception,
                                handler: handler_addr,
                                original_ip,
                                original_stack_height,
                            };
                            *ctx.exception_mode_mut() = ExceptionState::Filtering(filter);
                            ctx.suspend_for_filter(filter);

                            Self::jump_with_empty_stack(ctx, frame_index, *clause_offset);
                            ctx.frame_stack_mut().frames[frame_index]
                                .exception_stack
                                .push(exception);
                            ctx.push_obj(exception);

                            return StepResult::Exception;
                        }
                        _ => {} // finally and fault are ignored during the search phase
                    }
                }
            }

            match Self::becomes_a_task(ctx, exception, frame_index) {
                Ok(true) => {
                    *ctx.exception_mode_mut() = ExceptionState::Unwinding(UnwindState {
                        exception: Some(exception),
                        target: UnwindTarget::Task(caller),
                        cursor: HandlerAddress {
                            frame_index: ctx.frame_stack().len() - 1,
                            section_index: 0,
                            handler_index: 0,
                        },
                    });
                    return StepResult::Exception;
                }
                Ok(false) => {}
                Err(error) => return StepResult::Error(error.into()),
            }
        }

        // No handler found - the exception is unhandled.
        if filter_frame.is_some() {
            // If this exception occurred during a filter, it is swallowed by the CLI.
            // We start unwinding the filter's call stack to execute any finally blocks.
            // When the unwind completes (reaching the filter's entry point), we will
            // resume the original exception search.
            *ctx.exception_mode_mut() = ExceptionState::Unwinding(UnwindState {
                exception: Some(exception),
                target: UnwindTarget::Filter,
                cursor: HandlerAddress {
                    frame_index: ctx.frame_stack().len() - 1,
                    section_index: 0,
                    handler_index: 0,
                },
            });
            return self.handle_exception(ctx, gc);
        }

        // No handler takes the exception. `AppDomain.UnhandledException` is raised on top of
        // the frames that threw, and then they unwind, which runs their `finally` blocks.
        let unwind = UnwindState {
            exception: Some(exception),
            target: UnwindTarget::Unhandled,
            cursor: HandlerAddress {
                frame_index: ctx.frame_stack().len() - 1,
                section_index: 0,
                handler_index: 0,
            },
        };
        match ctx.notify_unhandled(exception) {
            Ok(true) => {
                *ctx.exception_mode_mut() = ExceptionState::ExecutingHandler(unwind);
                StepResult::Exception
            }
            Ok(false) => {
                *ctx.exception_mode_mut() = ExceptionState::Unwinding(unwind);
                self.handle_exception(ctx, gc)
            }
            Err(error) => StepResult::Error(error),
        }
    }

    /// Whether an exception that the frame's own handlers let through ends there: the caller of a
    /// runtime-async body that gets a task gets a faulted one, as if the call were inside
    /// `catch (Exception)`. An object of another type goes on to the caller.
    fn becomes_a_task<'gc>(
        ctx: &dyn ExceptionContext<'gc>,
        exception: ObjectRef<'gc>,
        frame_index: usize,
    ) -> Result<bool, TypeResolutionError> {
        let AsyncEntry::Body(receiver) = &ctx.frame_stack().frames[frame_index].async_entry else {
            return Ok(false);
        };
        if !matches!(**receiver, AsyncReceiver::Task(_)) {
            return Ok(false);
        }
        let exception_type = ctx.loader().corlib_wkt(WellKnown::Exception)?;
        ctx.is_a(
            ctx.get_heap_description(exception)?.into(),
            exception_type.into(),
        )
    }

    /// Continues the top frame, `frame_index`, at `ip` with an empty evaluation stack. Every
    /// handler starts this way, and so does the target of a `leave` (ECMA-335 I.12.4.2.5 and
    /// III.3.46). The operands that the frame had are discarded, including those of an
    /// intrinsic that threw; a filter's have been moved to its `SuspendedFilter` before.
    fn jump_with_empty_stack<'gc>(
        ctx: &mut dyn ExceptionContext<'gc>,
        frame_index: usize,
        ip: usize,
    ) {
        debug_assert_eq!(frame_index + 1, ctx.frame_stack().len());
        let frame = &mut ctx.frame_stack_mut().frames[frame_index];
        frame.state.ip = ip;
        frame.stack_height = StackSlotIndex::new(0);
        let operand_base = frame.base.stack;
        ctx.evaluation_stack_mut().truncate(operand_base);
    }

    /// Ends the native calls that the frame made and the exception has left. The frame's handlers
    /// can only start after that: a handler moves the instruction pointer and calls other
    /// methods, and a native call that is still active expects its call site to be current.
    fn retire_native_calls<'gc>(ctx: &mut dyn ExceptionContext<'gc>, frame_index: usize) {
        let frame = &ctx.frame_stack().frames[frame_index];
        let caller = FrameAddress {
            segment: frame.segment,
            frame: frame.identity,
        };
        ctx.unwind_native_at(caller);
    }

    fn is_exiting_section(section: &ProtectedSection, ip: usize, target: UnwindTarget) -> bool {
        let in_try = section.instructions.contains(&ip);

        match target {
            // When an exception unwinds, any 'try' block we were in is being exited.
            UnwindTarget::Handler(_)
            | UnwindTarget::Task(_)
            | UnwindTarget::Unhandled
            | UnwindTarget::Filter
            | UnwindTarget::Native { .. } => in_try,
            // When unwinding due to 'leave', we check if the target is outside the try block.
            UnwindTarget::Instruction(target_ip) => {
                let handler = section.handler_containing(ip);
                if handler.is_some_and(|handler| handler.instructions.contains(&target_ip)) {
                    return false;
                }
                (in_try || handler.is_some()) && !section.instructions.contains(&target_ip)
            }
            // Leaving the frame exits every region the instruction pointer is in.
            UnwindTarget::FrameExit => section.contains(ip),
        }
    }

    fn complete_nested_filter_unwind<'gc>(
        &self,
        ctx: &mut dyn ExceptionContext<'gc>,
        gc: GCHandle<'gc>,
    ) -> StepResult {
        // Resume the search the nested exception interrupted.
        let nested = ctx.resume_from_filter();

        // Restore state of the frame where filter ran
        let frame = &mut ctx.frame_stack_mut().frames[nested.handler.frame_index];
        frame.state.ip = nested.original_ip;
        frame.stack_height = nested
            .original_stack_height
            .saturating_sub_idx(frame.base.stack);
        frame.exception_stack.pop();

        // Result is 0 (false): Continue searching after this filter handler.
        *ctx.exception_mode_mut() = ExceptionState::Searching(SearchState {
            exception: nested.exception,
            cursor: HandlerAddress {
                frame_index: nested.handler.frame_index,
                section_index: nested.handler.section_index,
                handler_index: nested.handler.handler_index + 1,
            },
            nested_filter: ctx.frame_stack().active_filter(),
        });

        self.handle_exception(ctx, gc)
    }

    fn unwind<'gc>(
        &self,
        ctx: &mut dyn ExceptionContext<'gc>,
        gc: GCHandle<'gc>,
        exception: Option<ObjectRef<'gc>>,
        target: UnwindTarget,
        cursor: HandlerAddress,
    ) -> StepResult {
        let index_of = |address: FrameAddress| {
            ctx.frame_stack().frames.iter().position(|frame| {
                frame.segment == address.segment && frame.identity == address.frame
            })
        };
        let target_frame = match target {
            UnwindTarget::Handler(h) => h.frame_index,
            UnwindTarget::Unhandled => 0,
            UnwindTarget::Native { caller, .. } => match index_of(caller) {
                Some(index) => index + 1,
                None => return StepResult::internal_error("stale native exception destination"),
            },
            UnwindTarget::Task(body) => match index_of(body) {
                Some(index) => index,
                None => return StepResult::internal_error("stale runtime-async body"),
            },
            UnwindTarget::Filter => match ctx.frame_stack().active_filter() {
                Some(filter) => filter.handler.frame_index,
                None => return StepResult::internal_error("no filter to unwind to"),
            },
            UnwindTarget::Instruction(_) | UnwindTarget::FrameExit => cursor.frame_index,
        };
        // The filter's frame is not left: the handlers around the filter protect the exception
        // that the filter was asked about, and run when that one unwinds.
        let last_frame = match target {
            UnwindTarget::Filter => target_frame + 1,
            _ => target_frame,
        };

        // Unwind from the cursor's frame down to the last frame
        for frame_index in (last_frame..=cursor.frame_index).rev() {
            if exception.is_some() {
                Self::retire_native_calls(ctx, frame_index);
            }
            let (entry_failed, ip, exceptions) = {
                let frame = &ctx.frame_stack().frames[frame_index];
                (
                    matches!(
                        frame.sync_entry,
                        dotnet_vm_data::SynchronizedEntryState::Failed
                    ),
                    frame.state.ip,
                    frame.state.info_handle.exceptions.clone(),
                )
            };

            if !entry_failed {
                let section_start = if frame_index == cursor.frame_index {
                    cursor.section_index
                } else {
                    0
                };

                for (section_index, section) in exceptions.iter().enumerate().skip(section_start) {
                    // If we are in the target frame, stop before processing the target section or anything beyond it.
                    if let UnwindTarget::Handler(target_h) = target
                        && frame_index == target_h.frame_index
                        && section_index >= target_h.section_index
                    {
                        break;
                    }

                    if !Self::is_exiting_section(section, ip, target) {
                        continue;
                    }

                    let handler_start = if frame_index == cursor.frame_index
                        && section_index == cursor.section_index
                    {
                        cursor.handler_index
                    } else {
                        0
                    };

                    for (handler_index, handler) in
                        section.handlers.iter().enumerate().skip(handler_start)
                    {
                        let handler_kind = handler.kind.clone();
                        let handler_instructions = handler.instructions.clone();

                        // If we are currently inside this handler, we are either re-throwing
                        // or leaving it. In both cases, we don't run it again.
                        if handler_instructions.contains(&ip) {
                            // If we are leaving a catch or filter, it's no longer on the active exception stack.
                            if matches!(
                                handler_kind,
                                HandlerKind::Catch(_) | HandlerKind::Filter { .. }
                            ) {
                                ctx.frame_stack_mut().frames[frame_index]
                                    .exception_stack
                                    .pop();
                            }
                            continue;
                        }

                        // Finally blocks always run during unwind.
                        // Fault blocks only run if an exception is active.
                        let should_run = match &handler_kind {
                            HandlerKind::Finally => true,
                            HandlerKind::Fault => exception.is_some(),
                            _ => false,
                        };

                        if should_run {
                            let handler_start_ip = handler_instructions.start;

                            // Set up the cursor to resume unwinding after this handler finishes.
                            let next_cursor = if handler_index + 1 < section.handlers.len() {
                                HandlerAddress {
                                    frame_index,
                                    section_index,
                                    handler_index: handler_index + 1,
                                }
                            } else {
                                HandlerAddress {
                                    frame_index,
                                    section_index: section_index + 1,
                                    handler_index: 0,
                                }
                            };

                            *ctx.exception_mode_mut() =
                                ExceptionState::ExecutingHandler(UnwindState {
                                    exception,
                                    target,
                                    cursor: next_cursor,
                                });

                            Self::jump_with_empty_stack(ctx, frame_index, handler_start_ip);

                            return StepResult::Exception;
                        }
                    }
                }
            }

            // If we have finished all sections in this frame and it's not the target frame,
            // we pop it and continue unwinding in the caller.
            if frame_index > target_frame || matches!(target, UnwindTarget::Native { .. }) {
                ctx.discard_handler_unwinds_from(frame_index);
                let changed_contexts = ctx.unwind_frame();

                // If unwinding the frame triggered a new exception (e.g. wrapping a .cctor failure),
                // we must stop unwinding and start processing the new exception.
                if matches!(ctx.exception_mode(), ExceptionState::Throwing(_, _)) {
                    return self.handle_exception(ctx, gc);
                }

                // Restoring the caller's contexts can run `AsyncLocal` handlers, so it is a
                // managed call. The unwind goes on in the caller when it returns.
                if let Some(contexts) = changed_contexts {
                    *ctx.exception_mode_mut() = ExceptionState::ExecutingHandler(UnwindState {
                        exception,
                        target,
                        cursor: HandlerAddress {
                            frame_index: frame_index - 1,
                            section_index: 0,
                            handler_index: 0,
                        },
                    });
                    return match ctx.restore_contexts_for_unwind(contexts) {
                        Ok(()) => StepResult::Exception,
                        Err(error) => StepResult::Error(error),
                    };
                }
            }
        }

        if let UnwindTarget::Native {
            caller,
            destination,
        } = target
        {
            ctx.unwind_native_at(caller);
            return match ctx.capture_native_exception(
                destination,
                exception.expect("native capture without exception"),
            ) {
                Ok(()) => StepResult::Yield,
                Err(error) => StepResult::Error(error),
            };
        }

        // An unwind that was running code of a frame below goes on when the task is delivered.
        if matches!(target, UnwindTarget::Task(_)) {
            ctx.discard_handler_unwinds_from(target_frame);
            *ctx.exception_mode_mut() = match ctx.resume_handler_unwind(Some((target_frame, 0))) {
                Some(state) => ExceptionState::ExecutingHandler(state),
                None => ExceptionState::None,
            };
            return match ctx.fault_task(exception.expect("a faulted task without an exception")) {
                Ok(()) => StepResult::Exception,
                Err(error) => StepResult::Error(error),
            };
        }

        // We have successfully unwound to the target!
        if target == UnwindTarget::Filter {
            Self::retire_native_calls(ctx, target_frame);
            return self.complete_nested_filter_unwind(ctx, gc);
        }

        let destination = match target {
            UnwindTarget::Instruction(ip) => Some((target_frame, ip)),
            UnwindTarget::Handler(h) => Some((
                h.frame_index,
                ctx.frame_stack().frames[h.frame_index]
                    .state
                    .info_handle
                    .exceptions[h.section_index]
                    .handlers[h.handler_index]
                    .instructions
                    .start,
            )),
            _ => None,
        };
        let resumed_handler_unwind = ctx.resume_handler_unwind(destination);

        if let Some(state) = resumed_handler_unwind {
            *ctx.exception_mode_mut() = ExceptionState::ExecutingHandler(state);
        } else {
            *ctx.exception_mode_mut() = ExceptionState::None;
        }

        match target {
            UnwindTarget::Handler(target_h) => {
                let handler_start_ip = {
                    let section = &ctx.frame_stack().frames[target_h.frame_index]
                        .state
                        .info_handle
                        .exceptions[target_h.section_index];
                    let handler = &section.handlers[target_h.handler_index];
                    handler.instructions.start
                };

                Self::jump_with_empty_stack(ctx, target_h.frame_index, handler_start_ip);
                // Push the exception object onto the stack for the catch/filter handler.
                let exception = exception.expect("Target handler reached but no exception present");
                ctx.frame_stack_mut().frames[target_h.frame_index]
                    .exception_stack
                    .push(exception);
                ctx.push_obj(exception);

                // Continue execution at the handler
                StepResult::Exception
            }
            UnwindTarget::Native { .. } => unreachable!("native capture completed above"),
            UnwindTarget::Task(_) => unreachable!("the task was faulted above"),
            UnwindTarget::Filter => unreachable!("the filter was completed above"),
            UnwindTarget::Unhandled => {
                let managed_exc =
                    extract_managed_exception(&gc, exception.expect("unhandled exception"), ctx);
                ctx.frame_stack_mut().clear();
                ctx.evaluation_stack_mut().clear();
                StepResult::MethodThrew(managed_exc)
            }
            UnwindTarget::FrameExit => StepResult::Return,
            UnwindTarget::Instruction(target_ip) => {
                Self::jump_with_empty_stack(ctx, target_frame, target_ip);

                StepResult::Exception
            }
        }
    }
}
