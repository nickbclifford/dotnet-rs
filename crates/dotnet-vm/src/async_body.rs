//! What the VM reads from the metadata and IL of a runtime-async method before it runs one
//! (draft ECMA-335 I.8.4.5, `docs/design/specs/runtime-async.md` in dotnet/runtime).
use crate::{ResolutionContext, error::TypeResolutionError, sync::Arc};
use dotnet_types::{members::MethodDescription, resolution::ResolutionS};
use dotnet_vm_data::{
    AsyncBody, AsyncReturn, AwaitSite, ProtectedSection, exceptions::HandlerKind,
};
use dotnetdll::prelude::*;
use dotnetdll::resolved::members::MethodReferenceParent;

const ASYNC_HELPERS: &str = "System.Runtime.CompilerServices.AsyncHelpers";

/// Classifies a method that has a CIL body. `None` means the `Async` flag is absent or has no
/// effect.
///
/// The flag has no effect unless the declared return type is `Task`, `Task<T>`, `ValueTask` or
/// `ValueTask<T>`; the type is judged as written, before generic substitution. Combined with
/// `Synchronized` or a vararg signature the flag is invalid.
pub(crate) fn build(
    method: &MethodDescription,
    instructions: &[Instruction],
    exceptions: &[Arc<ProtectedSection>],
    ctx: &ResolutionContext<'_>,
) -> Result<Option<AsyncBody>, TypeResolutionError> {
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
        return Err(TypeResolutionError::InvalidAsyncMethod(
            format!("{method:?}: {reason}").into(),
        ));
    }

    let Some(ParameterType::Value(return_type)) = &signature.return_type.1 else {
        return Ok(None);
    };
    let Some(returns) = task_kind(return_type, method.resolution(), ctx)? else {
        return Ok(None);
    };
    Ok(Some(AsyncBody {
        returns,
        await_sites: await_sites(instructions, exceptions, ctx),
        runs_directly: !instructions.iter().any(|instruction| {
            matches!(instruction, Instruction::Jump(_))
                || named_method(instruction)
                    .is_some_and(|source| names_async_helpers(source, ctx.resolution))
        }),
    }))
}

/// Which of the four task types `ty`, written in `resolution`, is.
fn task_kind(
    ty: &MethodType,
    resolution: ResolutionS,
    ctx: &ResolutionContext<'_>,
) -> Result<Option<AsyncReturn>, TypeResolutionError> {
    let MethodType::Base(base) = ty else {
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
    let located = ctx.resolver().locate_type(resolution, user_type)?;
    for (name, kind) in candidates {
        if located == ctx.loader().corlib_type(name)? {
            return Ok(Some(kind));
        }
    }
    Ok(None)
}

/// Finds the calls whose task the next instruction awaits. CoreCLR's JIT matches the same shape
/// (`impMatchTaskAwaitPattern`).
///
/// A site inside a handler or filter is left out. An await that suspends there is an error, and
/// it is reported from this method only if the callee has a task of its own.
fn await_sites(
    instructions: &[Instruction],
    exceptions: &[Arc<ProtectedSection>],
    ctx: &ResolutionContext<'_>,
) -> Box<[AwaitSite]> {
    let in_handler = |ip: usize| {
        exceptions
            .iter()
            .flat_map(|section| &section.handlers)
            .any(|handler| {
                let start = match handler.kind {
                    // The filter block ends where its handler starts (ECMA-335 II.19).
                    HandlerKind::Filter { clause_offset } => clause_offset,
                    HandlerKind::Catch(_) | HandlerKind::Finally | HandlerKind::Fault => {
                        handler.instructions.start
                    }
                };
                (start..handler.instructions.end).contains(&ip)
            })
    };
    instructions
        .windows(2)
        .enumerate()
        .filter(|(call, pair)| is_call(&pair[0]) && !in_handler(*call))
        .filter_map(|(call, pair)| {
            Some(AwaitSite {
                call,
                awaited: call + 1,
                expects: awaited_task(&pair[1], ctx)?,
            })
        })
        .collect()
}

/// The task type `instruction` awaits, if it calls one of the `AsyncHelpers.Await` overloads that
/// take a task.
fn awaited_task(instruction: &Instruction, ctx: &ResolutionContext<'_>) -> Option<AsyncReturn> {
    let Instruction::Call { param0: source, .. } = instruction else {
        return None;
    };
    if !names_async_helpers(source, ctx.resolution) {
        return None;
    }
    // A token that does not resolve is not an await. Executing it reports the error.
    let helper = ctx
        .locate_method(user_method(source), ctx.generics, None)
        .ok()?;
    if helper.method().name != "Await"
        || helper.parent != ctx.loader().corlib_type(ASYNC_HELPERS).ok()?
    {
        return None;
    }
    let [Parameter(_, ParameterType::Value(task))] = helper.signature().parameters.as_slice()
    else {
        return None;
    };
    task_kind(task, helper.resolution(), ctx).ok()?
}

fn is_call(instruction: &Instruction) -> bool {
    use Instruction::*;
    matches!(
        instruction,
        Call { .. }
            | CallConstrained(..)
            | CallConstrainedTail(..)
            | CallIndirect { .. }
            | CallVirtual { .. }
            | CallVirtualTail(..)
            | CallVirtualConstrained(..)
            | CallVirtualConstrainedTail(..)
    )
}

/// The method an instruction names, for every instruction that names one.
pub(crate) fn named_method(instruction: &Instruction) -> Option<&MethodSource> {
    use Instruction::*;
    match instruction {
        Call { param0, .. }
        | CallReadonly(param0)
        | CallVirtual { param0, .. }
        | CallVirtualTail(param0)
        | CallVirtualReadonly(param0)
        | CallConstrained(_, param0)
        | CallConstrainedTail(_, param0)
        | CallVirtualConstrained(_, param0)
        | CallVirtualConstrainedTail(_, param0)
        | LoadMethodPointer(param0)
        | LoadVirtualMethodPointer { param0, .. }
        | LoadTokenMethod(param0)
        | Jump(param0) => Some(param0),
        _ => None,
    }
}

fn user_method(source: &MethodSource) -> UserMethod {
    match source {
        MethodSource::User(user) => *user,
        MethodSource::Generic(generic) => generic.base,
    }
}

/// Whether the declaring type of `source`, as written, has the name of `AsyncHelpers`. This
/// resolves nothing, so it is cheap to ask about every call in a body.
fn names_async_helpers(source: &MethodSource, resolution: ResolutionS) -> bool {
    let definition = resolution.definition();
    match user_method(source) {
        UserMethod::Definition(method) => {
            definition[method.parent_type()].type_name() == ASYNC_HELPERS
        }
        UserMethod::Reference(method) => {
            let MethodReferenceParent::Type(MethodType::Base(base)) = &definition[method].parent
            else {
                return false;
            };
            matches!(&**base, BaseType::Type { source: TypeSource::User(ty), .. }
                if ty.type_name(definition) == ASYNC_HELPERS)
        }
    }
}
