//! # dotnet-vm
//!
//! The core virtual machine implementation for the `dotnet-rs` runtime.
//! This crate implements the Virtual Execution System (VES) as defined by ECMA-335.
//!
//! ## Subsystems
//!
//! - **Stack System** (`stack/`): Evaluation stack, call frames, and operational traits.
//! - **Instruction Set** (`instructions/`): Handlers for CIL instructions.
//! - **Intrinsics** (`intrinsics/`): Native implementations of BCL methods.
//! - **GC Coordination** (`gc/`): Stop-the-world coordinator and per-thread arena management.
//!   Heap allocation and memory access services are provided by the `dotnet-runtime-memory` crate.
//! - **Dispatch** (`dispatch/`): Method resolution and execution engine.
//! - **Threading** (`threading/`): Support for multi-threaded execution.

use dotnetdll::prelude::*;
use std::sync::Arc;

#[macro_use]
mod macros;

#[cfg(test)]
mod array_accessor_tests;
#[cfg(test)]
mod array_ops_tests;
pub(crate) mod branch_hint;
pub(crate) mod cache;
pub mod context;
#[cfg(test)]
mod conversion_regression_tests;
pub mod dispatch;
pub mod error;
mod executor;
#[cfg(test)]
mod fault_tests;
mod frame_homes;
#[cfg(feature = "fuzzing")]
pub mod fuzzing;
pub mod gc;
mod instructions;
pub(crate) mod intrinsics;
#[cfg(test)]
mod intrinsics_codegen_guard_tests;
#[cfg(test)]
mod jmp_tests;
pub mod layout;
#[cfg(test)]
mod pointer_provenance_tests;
mod process;
pub mod resolution;
pub mod resolver;
mod stack;
pub mod state;
pub mod statics;
pub mod sync;
#[cfg(test)]
mod tail_calls_tests;
#[cfg(test)]
mod test_utils;
pub mod threading;
#[doc(hidden)]
pub mod wake;

pub use dispatch::DriverOutcome;
pub use dotnet_metrics::RuntimeMetricsSnapshot;
pub use dotnet_types::{generics::GenericLookup, members::MethodDescription};
pub use dotnet_utils::{ArenaId, ArgumentIndex, ByteOffset, LocalIndex, StackSlotIndex};
pub use dotnet_vm_data::{CollectableMethodDescription, MethodInfo, MethodState, StepResult};
pub use executor::{Executor, ExecutorResult};
pub use stack::{
    ArgumentOps, BasePointer, CallArgumentBufferOps, CallStack, EvalStackOps, EvaluationStack,
    ExceptionContext, ExceptionOps, ExceptionState, FrameStack, GCArena, GCArenaRoot,
    HeapManagedPtrDecodeCache, HeapManagedPtrDecodeCacheStats, HeapOps, IntrinsicDispatchOps,
    LoaderOps, LocalOps, PInvokeContext, PinnedLocals, RawMemoryOps, ReflectionLookupOps,
    ReflectionOps, ResolutionOps, StackFrame, StackOps, ThreadContext, ThreadOps, TypedStackOps,
    VariableOps, VesBaseOps, VesContext, VesInternals, VesOps, VmCallOps, VmLoaderOps,
    VmRawMemoryOps, VmReflectionOps, VmResolutionOps, VmStackOps, VmStaticsOps, ops,
};
pub use state::ReflectionRegistry;

#[cfg(feature = "multithreading")]
pub use executor::ArenaGuard;

use context::ResolutionContext;
use state::SharedGlobalState;

#[cfg(feature = "multithreading")]
mod finalizers;

/// Classifies a method that has a CIL body under the runtime-async rules (draft ECMA-335
/// I.8.4.5, `docs/design/specs/runtime-async.md` in dotnet/runtime).
///
/// The flag has no effect unless the declared return type is `Task`, `Task<T>`, `ValueTask` or
/// `ValueTask<T>`; the type is judged as written, before generic substitution. Combined with
/// `Synchronized` or a vararg signature the flag is invalid.
fn classify_async_return(
    method: &MethodDescription,
    ctx: &ResolutionContext<'_>,
) -> Result<Option<dotnet_vm_data::AsyncReturn>, error::TypeResolutionError> {
    use dotnet_vm_data::AsyncReturn;
    use dotnetdll::prelude::{BaseType, CallingConvention, MethodType, ParameterType, TypeSource};

    let definition = method.method();
    if !definition.runtime_async {
        return Ok(None);
    }
    let signature = method.signature();
    let invalid = if definition.synchronized {
        Some("Async cannot be combined with Synchronized")
    } else if matches!(signature.calling_convention, CallingConvention::Vararg) {
        Some("Async cannot be applied to a vararg method")
    } else {
        None
    };
    if let Some(reason) = invalid {
        return Err(error::TypeResolutionError::InvalidAsyncMethod(
            format!("{method:?}: {reason}").into(),
        ));
    }

    let Some(ParameterType::Value(MethodType::Base(base))) = &signature.return_type.1 else {
        return Ok(None);
    };
    let BaseType::Type { source, .. } = &**base else {
        return Ok(None);
    };
    let (user_type, candidates) = match source {
        TypeSource::User(user_type) => (
            *user_type,
            [
                ("System.Threading.Tasks.Task", AsyncReturn::Task),
                ("System.Threading.Tasks.ValueTask", AsyncReturn::ValueTask),
            ],
        ),
        TypeSource::Generic { base, .. } => (
            *base,
            [
                ("System.Threading.Tasks.Task`1", AsyncReturn::TaskOf),
                (
                    "System.Threading.Tasks.ValueTask`1",
                    AsyncReturn::ValueTaskOf,
                ),
            ],
        ),
    };
    let returned = ctx.locate_type(user_type)?;
    for (name, kind) in candidates {
        if returned == ctx.state.loader.corlib_type(name)? {
            return Ok(Some(kind));
        }
    }
    Ok(None)
}

/// Constructs a [`MethodInfo`] from a resolved method descriptor.
///
/// This factory function lives in `dotnet-vm` rather than `dotnet-vm-ops` because it
/// requires access to [`ResolutionContext`], [`SharedGlobalState`], and
/// [`dotnet_exceptions::parse`] — all of which are internal to this crate.
pub fn build_method_info(
    method: MethodDescription,
    generics: &GenericLookup,
    shared: Arc<SharedGlobalState>,
) -> Result<MethodInfo<'static>, error::TypeResolutionError> {
    let _profile = dotnet_profiler::activity(
        dotnet_profiler::Activity::MethodInfoBuild,
        dotnet_profiler::Detail::NONE,
    );
    let loader = shared.loader.clone();
    let ctx = ResolutionContext::for_method(
        method.clone(),
        loader.clone(),
        generics,
        shared.caches.clone(),
        Some(Arc::downgrade(&shared)),
    );

    if let Some(body) = method.body() {
        let mut exceptions: &[body::Exception] = &[];
        for sec in &body.data_sections {
            use body::DataSection::*;
            match sec {
                Unrecognized { .. } => {}
                ExceptionHandlers(e) => {
                    exceptions = e;
                }
            }
        }

        let sig = method.signature();
        let synchronized = method.method().synchronized;
        let async_return = classify_async_return(&method, &ctx)?;
        // Synchronized entry is a frame transition, not synthetic IL. Keep the body's original
        // instruction indices and exception ranges intact for dispatch, debugging and EH.
        let instructions = body.instructions.as_slice();
        let max_stack = body.header.maximum_stack_size;
        let profile_id = profiler_method(&method, generics);
        Ok(MethodInfo {
            is_cctor: method.method().runtime_special_name
                && method.method().name == ".cctor"
                && !sig.instance
                && sig.parameters.is_empty(),
            synchronized,
            async_return,
            signature: sig,
            locals: &body.header.local_variables,
            max_stack,
            exceptions: dotnet_exceptions::parse(exceptions, &ctx)?
                .into_iter()
                .map(Arc::new)
                .collect(),
            instructions,
            homes: frame_homes::build_frame_homes(
                &method,
                &body.header.local_variables,
                instructions,
                &ctx,
            )?,
            profile_id,
            source: method,
        })
    } else {
        Ok(MethodInfo {
            is_cctor: false,
            synchronized: false,
            async_return: None,
            signature: method.signature(),
            locals: &[],
            max_stack: 0,
            exceptions: vec![],
            instructions: &[],
            homes: None,
            profile_id: profiler_method(&method, generics),
            source: method,
        })
    }
}

/// The profiler's ID for a method instantiation. Its opcode table comes from the method's body
/// whichever path interns it first: a method can run as a native activation (an intrinsic or an
/// operation) before its IL body runs, and both share one ID.
pub(crate) fn profiler_method(
    method: &MethodDescription,
    generics: &GenericLookup,
) -> dotnet_profiler::MethodId {
    dotnet_profiler::intern_method(
        || dotnet_profiler::key_of(&(method, generics)),
        || profiler_method_name(method, generics),
        || {
            method.body().into_iter().flat_map(|body| {
                body.instructions
                    .iter()
                    .map(|instruction| instruction.name())
            })
        },
    )
}

/// The profiler's name for a method instantiation: `Type<targs>::Method<margs>(params)`.
fn profiler_method_name(method: &MethodDescription, generics: &GenericLookup) -> String {
    use std::fmt::Write;
    fn arguments(out: &mut String, types: &[dotnet_types::generics::ConcreteType]) {
        if let Some((first, rest)) = types.split_first() {
            let _ = write!(out, "<{first:?}");
            for argument in rest {
                let _ = write!(out, ", {argument:?}");
            }
            out.push('>');
        }
    }
    let mut name = method.parent.type_name();
    arguments(&mut name, &generics.type_generics);
    name.push_str("::");
    if method.resolution().is_null() {
        name.push_str("(unresolved)");
        return name;
    }
    name.push_str(&method.method().name);
    arguments(&mut name, &generics.method_generics);
    name.push('(');
    name.push_str(
        &method
            .signature()
            .show_parameters(method.resolution().definition()),
    );
    name.push(')');
    name
}
