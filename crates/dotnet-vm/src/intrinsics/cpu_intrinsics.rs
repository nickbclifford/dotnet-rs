//! Hardware instruction-set probes.
//!
//! CoreLib guards every use of `System.Runtime.Intrinsics.X86`, `.Arm` and `.Wasm` behind the
//! type's static `IsSupported` property. The IL body of each getter only calls itself, because a
//! JIT is expected to replace it with a constant, so running one recurses without bound. This VM
//! implements none of those instruction sets, and every probe answers `false`: the classifier
//! routes all of them to [`intrinsic_hardware_instruction_set_is_supported`] by rule (see
//! `metadata::is_hardware_instruction_set_probe`), so a type added by a later CoreLib is covered
//! without a registration of its own.
use crate::{StepResult, stack::ops::TypedStackOps};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};

/// The registration whose handler serves every instruction-set probe.
pub(crate) const PROBE_REGISTRATION_KEY: &str =
    "M:System.Runtime.Intrinsics.X86.X86Base::get_IsSupported#0:S";

#[dotnet_intrinsic("static bool System.Runtime.Intrinsics.X86.X86Base::get_IsSupported()")]
pub fn intrinsic_hardware_instruction_set_is_supported<'gc, T: TypedStackOps<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    ctx.push_i32(0);
    StepResult::Continue
}
