//! `System.Environment` members that act on the process, over [`crate::process::Process`].
use crate::{
    StepResult,
    process::ProcessEnd,
    stack::ops::{ExceptionOps, StringStackOps, TypedStackOps, VmCallOps, VmLoaderOps},
};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnet_value::object::{HeapStorage, ObjectRef};
use dotnet_vm_data::ManagedException;
use dotnetdll::prelude::MethodMemberIndex;

/// The argument's text, or `None` for a null reference.
fn pop_text<'gc, T: TypedStackOps<'gc>>(ctx: &mut T) -> Option<String> {
    let object = ctx.pop_obj();
    object.0?;
    object.as_heap_storage(|storage| match storage {
        HeapStorage::Str(text) => Some(text.as_string()),
        _ => None,
    })
}

/// Replaces the current call with a CoreLib or support method of that name and parameter count.
pub(crate) fn redirect_to<'gc, T: VmCallOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    type_name: &str,
    method_name: &str,
    parameters: usize,
) -> StepResult {
    let ty = dotnet_vm_ops::vm_try!(ctx.loader().corlib_type(type_name));
    let method = ty
        .definition()
        .methods
        .iter()
        .enumerate()
        .map(|(index, _)| {
            MethodDescription::new(
                ty,
                GenericLookup::default(),
                MethodMemberIndex::Method(index),
            )
        })
        .find(|method| {
            method.method().name == method_name && method.signature().parameters.len() == parameters
        });
    let Some(method) = method else {
        return StepResult::internal_error(format!("method {type_name}.{method_name} not found"));
    };
    ctx.redirect_method(method, GenericLookup::default())
}

#[dotnet_intrinsic("static string System.Environment::GetEnvironmentVariableCore(string)")]
#[dotnet_intrinsic(
    "static string System.Environment::GetEnvironmentVariableCore_NoArrayPool(string)"
)]
pub fn environment_get_variable<'gc, T: StringStackOps<'gc> + ExceptionOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let Some(name) = pop_text(ctx) else {
        return ctx
            .throw_by_name_with_message("System.ArgumentNullException", "Value cannot be null.");
    };
    match ctx.shared().process.variable(&name) {
        Some(value) => ctx.push_string(value.into()),
        None => ctx.push_obj(ObjectRef(None)),
    }
    StepResult::Continue
}

/// `Environment.SetEnvironmentVariable(string, string)` once CoreLib has checked the name.
#[dotnet_intrinsic("static void System.Environment::SetEnvironmentVariableCore(string, string)")]
pub fn environment_set_variable<'gc, T: TypedStackOps<'gc> + ExceptionOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = pop_text(ctx);
    let Some(name) = pop_text(ctx) else {
        return ctx
            .throw_by_name_with_message("System.ArgumentNullException", "Value cannot be null.");
    };
    ctx.shared().process.set_variable(&name, value.as_deref());
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static System.Collections.IDictionary System.Environment::GetEnvironmentVariables()"
)]
pub fn environment_get_variables<'gc, T: VmCallOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    redirect_to(ctx, "DotnetRs.Process", "EnvironmentVariables", 0)
}

#[dotnet_intrinsic("static string DotnetRs.Process::EnvironmentBlock()")]
pub fn process_environment_block<'gc, T: StringStackOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let block = ctx.shared().process.environment_block();
    ctx.push_string(block.into());
    StepResult::Continue
}

#[dotnet_intrinsic("static int System.Environment::get_ExitCode()")]
pub fn environment_get_exit_code<'gc, T: TypedStackOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let code = ctx.shared().process.exit_code();
    ctx.push_i32(code);
    StepResult::Continue
}

#[dotnet_intrinsic("static void System.Environment::set_ExitCode(int)")]
pub fn environment_set_exit_code<'gc, T: TypedStackOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let code = ctx.pop_i32();
    ctx.shared().process.set_exit_code(code);
    StepResult::Continue
}

#[dotnet_intrinsic("static void System.Environment::Exit(int)")]
pub fn environment_exit<'gc, T: VmCallOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    redirect_to(ctx, "DotnetRs.Process", "Exit", 1)
}

#[dotnet_intrinsic("static bool DotnetRs.Process::BeginExit(int)")]
pub fn process_begin_exit<'gc, T: TypedStackOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let code = ctx.pop_i32();
    let claimed = ctx.shared().process.begin_exit(code);
    ctx.push_i32(i32::from(claimed));
    StepResult::Continue
}

#[dotnet_intrinsic("static void DotnetRs.Process::RaiseProcessExit()")]
pub fn process_raise_process_exit<'gc, T: VmCallOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    // .NET 11 also has an unmanaged-callable overload that takes an `Exception*`.
    redirect_to(ctx, "System.AppContext", "OnProcessExit", 0)
}

#[dotnet_intrinsic("static void DotnetRs.Process::RaiseUnhandledException(object)")]
pub fn process_raise_unhandled_exception<'gc, T: VmCallOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    // .NET 11 also has an unmanaged-callable overload with two parameters.
    redirect_to(ctx, "System.AppContext", "OnUnhandledException", 1)
}

#[dotnet_intrinsic("static void DotnetRs.Process::CompleteExit()")]
pub fn process_complete_exit<T: VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    ctx.shared().end_process(ProcessEnd::Exited);
    StepResult::Continue
}

#[dotnet_intrinsic("static void DotnetRs.Process::FailExit(string, string, string)")]
pub fn process_fail_exit<'gc, T: TypedStackOps<'gc> + VmLoaderOps>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let stack_trace = pop_text(ctx);
    let message = pop_text(ctx);
    let type_name = pop_text(ctx).unwrap_or_default();
    ctx.shared()
        .end_process(ProcessEnd::Threw(ManagedException {
            type_name,
            message,
            stack_trace,
        }));
    StepResult::Continue
}
