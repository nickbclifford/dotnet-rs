//! What the VM reads from the metadata and IL of a runtime-async method before it runs one
//! (draft ECMA-335 I.8.4.5, `docs/design/specs/runtime-async.md` in dotnet/runtime).
use crate::{ResolutionContext, error::TypeResolutionError, sync::Arc};
use dotnet_types::{TypeDescription, members::MethodDescription, resolution::ResolutionS};
use dotnet_vm_data::{
    AsyncBody, AsyncReturn, AwaitSite, ContinueOn, ProtectedSection,
    exceptions::{Handler, HandlerKind},
};
use dotnetdll::prelude::*;
use dotnetdll::resolved::members::MethodReferenceParent;
use std::collections::BTreeSet;

const ASYNC_HELPERS: &str = "System.Runtime.CompilerServices.AsyncHelpers";
const CONFIGURE_AWAIT_OPTIONS: &str = "System.Threading.Tasks.ConfigureAwaitOptions";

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
    let Some(returns) = task_kind(return_type, method.resolution(), &TASKS, ctx)? else {
        return Ok(None);
    };
    Ok(Some(AsyncBody {
        returns,
        await_sites: await_sites(instructions, exceptions, ctx),
        runs_directly: !instructions
            .iter()
            .any(|instruction| matches!(instruction, Instruction::Jump(_))),
    }))
}

/// A type for each of the four task types.
type TaskTypes = [(&'static str, AsyncReturn); 4];

const TASKS: TaskTypes = [
    ("System.Threading.Tasks.Task", AsyncReturn::Task),
    ("System.Threading.Tasks.Task`1", AsyncReturn::TaskOf),
    ("System.Threading.Tasks.ValueTask", AsyncReturn::ValueTask),
    (
        "System.Threading.Tasks.ValueTask`1",
        AsyncReturn::ValueTaskOf,
    ),
];

/// What `ConfigureAwait` returns for each of them.
const CONFIGURED_TASKS: TaskTypes = [
    (
        "System.Runtime.CompilerServices.ConfiguredTaskAwaitable",
        AsyncReturn::Task,
    ),
    (
        "System.Runtime.CompilerServices.ConfiguredTaskAwaitable`1",
        AsyncReturn::TaskOf,
    ),
    (
        "System.Runtime.CompilerServices.ConfiguredValueTaskAwaitable",
        AsyncReturn::ValueTask,
    ),
    (
        "System.Runtime.CompilerServices.ConfiguredValueTaskAwaitable`1",
        AsyncReturn::ValueTaskOf,
    ),
];

/// Which of `types` the type `ty`, written in `resolution`, is.
fn task_kind(
    ty: &MethodType,
    resolution: ResolutionS,
    types: &TaskTypes,
    ctx: &ResolutionContext<'_>,
) -> Result<Option<AsyncReturn>, TypeResolutionError> {
    let MethodType::Base(base) = ty else {
        return Ok(None);
    };
    let BaseType::Type { source, .. } = &**base else {
        return Ok(None);
    };
    let (TypeSource::User(user_type)
    | TypeSource::Generic {
        base: user_type, ..
    }) = source;
    let located = ctx.resolver().locate_type(resolution, *user_type)?;
    located_task_kind(&located, types, ctx)
}

fn located_task_kind(
    ty: &TypeDescription,
    types: &TaskTypes,
    ctx: &ResolutionContext<'_>,
) -> Result<Option<AsyncReturn>, TypeResolutionError> {
    for (name, kind) in types {
        if *ty == ctx.loader().corlib_type(name)? {
            return Ok(Some(*kind));
        }
    }
    Ok(None)
}

/// Finds the calls whose task the next instructions await. CoreCLR's JIT matches the same shapes
/// (`impMatchTaskAwaitPattern`), within one basic block.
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
            .any(|handler| (handler_start(handler)..handler.instructions.end).contains(&ip))
    };
    let mut sites: Vec<_> = (0..instructions.len())
        .filter(|&call| is_call(&instructions[call]) && !in_handler(call))
        .filter_map(|call| await_site(call, instructions, ctx))
        .collect();
    if !sites.is_empty() {
        let starts = block_starts(instructions, exceptions);
        sites.retain(|site| starts.range(site.call + 1..=site.awaited).next().is_none());
    }
    sites.into()
}

/// The first instruction of the handler, including its filter block, which ends where the handler
/// itself starts (ECMA-335 II.19).
fn handler_start(handler: &Handler) -> usize {
    match handler.kind {
        HandlerKind::Filter { clause_offset } => clause_offset,
        HandlerKind::Catch(_) | HandlerKind::Finally | HandlerKind::Fault => {
            handler.instructions.start
        }
    }
}

/// The instructions that control can reach other than from the one before, and those where a
/// protected region or a handler begins or ends.
fn block_starts(
    instructions: &[Instruction],
    exceptions: &[Arc<ProtectedSection>],
) -> BTreeSet<usize> {
    let targets = instructions.iter().flat_map(branch_targets).copied();
    let regions = exceptions.iter().flat_map(|section| {
        let handlers = section.handlers.iter().flat_map(|handler| {
            [
                handler_start(handler),
                handler.instructions.start,
                handler.instructions.end,
            ]
        });
        [section.instructions.start, section.instructions.end]
            .into_iter()
            .chain(handlers)
    });
    targets.chain(regions).collect()
}

fn branch_targets(instruction: &Instruction) -> &[usize] {
    use Instruction::*;
    match instruction {
        Branch(target)
        | BranchEqual(target)
        | BranchNotEqual(target)
        | BranchGreater(_, target)
        | BranchGreaterOrEqual(_, target)
        | BranchLess(_, target)
        | BranchLessOrEqual(_, target)
        | BranchFalsy(target)
        | BranchTruthy(target)
        | Leave(target) => std::slice::from_ref(target),
        Switch(targets) => targets,
        _ => &[],
    }
}

/// The site at the call `instructions[call]`, if the instructions after it have one of the shapes
///
/// ```text
/// call Await
/// ldc.i4.0/1; callvirt Task.ConfigureAwait(bool); call Await
/// stloc x; ldloca x; ldc.i4.0/1; call ValueTask.ConfigureAwait(bool); call Await
/// ```
///
/// The second also with `ConfigureAwait(ConfigureAwaitOptions)`, where 0 is `None` and 1 is
/// `ContinueOnCapturedContext`.
///
/// Only the first shape counts after a call through a delegate or function pointer. CoreCLR
/// matches none of them there, so the third one writes its local.
fn await_site(
    call: usize,
    instructions: &[Instruction],
    ctx: &ResolutionContext<'_>,
) -> Option<AwaitSite> {
    use Instruction::{LoadConstantInt32, LoadLocalAddress, StoreLocal};
    let (through_local, next) = match &instructions[call + 1..] {
        [StoreLocal(stored), LoadLocalAddress(loaded), ..] if stored == loaded => (true, call + 3),
        _ => (false, call + 1),
    };
    match &instructions[next..] {
        [
            LoadConstantInt32(continue_on_captured_context @ (0 | 1)),
            configure,
            awaited,
            ..,
        ] => {
            let expects = configured_task(configure, ctx)?;
            if is_indirect_call(&instructions[call], ctx) {
                return None;
            }
            // `ConfigureAwait` takes a value task by address.
            let is_value = matches!(expects, AsyncReturn::ValueTask | AsyncReturn::ValueTaskOf);
            (is_value == through_local && awaited_task(awaited, &CONFIGURED_TASKS, ctx)? == expects)
                .then_some(AwaitSite {
                    call,
                    awaited: next + 2,
                    expects,
                    continue_on: if *continue_on_captured_context == 0 {
                        ContinueOn::AnyContext
                    } else {
                        ContinueOn::CapturedContext
                    },
                })
        }
        [awaited, ..] if !through_local => Some(AwaitSite {
            call,
            awaited: next,
            expects: awaited_task(awaited, &TASKS, ctx)?,
            continue_on: ContinueOn::CapturedContext,
        }),
        _ => None,
    }
}

/// The task type `instruction` configures, if it calls the `ConfigureAwait(bool)` or
/// `ConfigureAwait(ConfigureAwaitOptions)` of one.
fn configured_task(instruction: &Instruction, ctx: &ResolutionContext<'_>) -> Option<AsyncReturn> {
    let (Instruction::Call { param0: source, .. }
    | Instruction::CallVirtual { param0: source, .. }) = instruction
    else {
        return None;
    };
    if method_name(source, ctx.resolution) != "ConfigureAwait" {
        return None;
    }
    let method = ctx
        .locate_method(user_method(source), ctx.generics, None)
        .ok()?;
    let [Parameter(_, ParameterType::Value(MethodType::Base(argument)))] =
        method.signature().parameters.as_slice()
    else {
        return None;
    };
    let configures = match &**argument {
        BaseType::Boolean => true,
        // `None` is 0 and `ContinueOnCapturedContext` is 1, which ask for the same as the
        // Boolean with that value. Any other option keeps the task.
        BaseType::Type {
            source: TypeSource::User(options),
            ..
        } => {
            let located = ctx
                .resolver()
                .locate_type(method.resolution(), *options)
                .ok()?;
            located == ctx.loader().corlib_type(CONFIGURE_AWAIT_OPTIONS).ok()?
        }
        _ => false,
    };
    if !configures {
        return None;
    }
    located_task_kind(&method.parent, &TASKS, ctx).ok()?
}

/// The task type `instruction` awaits, if it calls the `AsyncHelpers.Await` overload that takes
/// one of `types`.
fn awaited_task(
    instruction: &Instruction,
    types: &TaskTypes,
    ctx: &ResolutionContext<'_>,
) -> Option<AsyncReturn> {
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
    task_kind(task, helper.resolution(), types, ctx).ok()?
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

/// Whether `instruction`, a call, goes through a function pointer or a delegate.
fn is_indirect_call(instruction: &Instruction, ctx: &ResolutionContext<'_>) -> bool {
    let source = match instruction {
        Instruction::CallIndirect { .. } => return true,
        Instruction::Call { param0: source, .. }
        | Instruction::CallVirtual { param0: source, .. }
        | Instruction::CallVirtualTail(source) => source,
        _ => return false,
    };
    if method_name(source, ctx.resolution) != "Invoke" {
        return false;
    }
    let Ok(method) = ctx.locate_method(user_method(source), ctx.generics, None) else {
        return false;
    };
    let Some(TypeSource::User(parent)) = &method.parent.definition().extends else {
        return false;
    };
    parent.type_name(method.resolution().definition()) == "System.MulticastDelegate"
}

fn user_method(source: &MethodSource) -> UserMethod {
    match source {
        MethodSource::User(user) => *user,
        MethodSource::Generic(generic) => generic.base,
    }
}

fn method_name(source: &MethodSource, resolution: ResolutionS) -> &str {
    let definition = resolution.definition();
    match user_method(source) {
        UserMethod::Definition(method) => &definition[method].name,
        UserMethod::Reference(method) => &definition[method].name,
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
