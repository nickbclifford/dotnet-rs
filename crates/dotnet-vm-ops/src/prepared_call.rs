//! Resolved call targets and delegate argument binding.

use dotnet_types::{generics::GenericLookup, members::MethodDescription};

/// A resolved method plus generic lookup to dispatch.
#[derive(Clone)]
pub struct CallTarget {
    method: MethodDescription,
    lookup: GenericLookup,
}

impl CallTarget {
    #[must_use]
    pub fn new(method: MethodDescription, lookup: GenericLookup) -> Self {
        Self { method, lookup }
    }

    #[must_use]
    pub fn into_parts(self) -> (MethodDescription, GenericLookup) {
        (self.method, self.lookup)
    }
}

/// Whether a delegate's target object fills the first parameter slot of `method` (a closed
/// delegate) rather than the first `Invoke` argument doing so (an open one).
///
/// As in the CLR, this follows from arity, not from whether the target is null: the target is
/// bound exactly when `Invoke` takes one argument fewer than `method` does, counting `this`. So an
/// open-instance delegate (`Func<T, R>` over an instance method of `T`) passes its first argument
/// as `this`, and a static method can be closed over a null first argument.
#[must_use]
pub fn delegate_target_is_bound(method: &MethodDescription, invoke_arg_count: usize) -> bool {
    let signature = method.signature();
    let slots = signature.parameters.len() + usize::from(signature.instance);
    invoke_arg_count + 1 == slots
}
