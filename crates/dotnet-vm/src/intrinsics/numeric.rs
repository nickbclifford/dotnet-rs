use crate::{StepResult, stack::ops::VesOps};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{generics::GenericLookup, members::MethodDescription};
use dotnetdll::prelude::{BaseType, MethodMemberIndex};

#[dotnet_intrinsic("static T System.Double::ConvertToIntegerNative<T>(double)")]
#[dotnet_intrinsic("static T System.Single::ConvertToIntegerNative<T>(float)")]
pub fn intrinsic_numeric_convert_to_integer_native<'gc, T: VesOps<'gc>>(
    ctx: &mut T,
    method: MethodDescription,
    generics: &GenericLookup,
) -> StepResult {
    let target = dotnet_vm_ops::vm_try!(method.cloned_own_method_arg(generics, 0));
    match target.get() {
        BaseType::Int8
        | BaseType::UInt8
        | BaseType::Int16
        | BaseType::UInt16
        | BaseType::Int32
        | BaseType::UInt32
        | BaseType::Int64
        | BaseType::UInt64
        | BaseType::IntPtr
        | BaseType::UIntPtr => {
            dotnet_intrinsics_core::math::intrinsic_numeric_convert_to_integer_native(
                ctx, method, generics,
            )
        }
        BaseType::Type { .. } => {
            // The non-primitive branch in CoreLib uses TInteger.CreateSaturating,
            // exactly like ConvertToInteger. Let its IL resolve the static interface call.
            let Some(index) = method
                .parent
                .definition()
                .methods
                .iter()
                .position(|candidate| {
                    candidate.name == "ConvertToInteger" && candidate.generic_parameters.len() == 1
                })
            else {
                return StepResult::not_implemented(
                    "CoreLib ConvertToInteger<TInteger> is missing",
                );
            };
            let conversion = MethodDescription::new(
                method.parent.clone(),
                GenericLookup::default(),
                method.resolution(),
                MethodMemberIndex::Method(index),
            );
            ctx.redirect_method(conversion, generics.clone())
        }
        unsupported => StepResult::not_implemented(format!(
            "ConvertToIntegerNative unsupported destination: {unsupported:?}"
        )),
    }
}
