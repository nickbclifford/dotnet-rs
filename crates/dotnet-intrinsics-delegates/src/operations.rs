//! Delegate invocation support for runtime-managed delegate methods.
//!
//! Delegates have methods (ctor, Invoke, BeginInvoke, EndInvoke) with no CIL body -
//! they are implemented by the runtime (ECMA-335 §II.14.6).
use crate::{DelegateInvokeHost, helpers::*};
use dotnet_macros::dotnet_intrinsic;
use dotnet_types::{
    WellKnown,
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
};
use dotnet_value::{StackValue, object::ObjectRef};
use dotnet_vm_data::StepResult;
use dotnet_vm_ops::{
    intrinsic_args::{ArgPolicy, pop_object_ref},
    ops::{
        EvalStackOps, ExceptionOps, LoaderOps, MemoryOps, ReflectionOps, ResolutionOps,
        TypedStackOps,
    },
};

dotnet_vm_ops::trait_alias! {
    pub trait DelegateEqualsHost<'gc> =
        EvalStackOps<'gc>
        + TypedStackOps<'gc>
        + ExceptionOps<'gc>
        + LoaderOps
        + ResolutionOps<'gc>
        + ReflectionOps<'gc>
        + MemoryOps<'gc>;
}

fn read_invocation_list_delegate<'gc, T: MemoryOps<'gc>>(
    ctx: &T,
    invocation_list: ObjectRef<'gc>,
    index: usize,
) -> ObjectRef<'gc> {
    invocation_list.as_vector(|v| {
        let gc = ctx.gc_with_token(&ctx.no_active_borrows_token());
        v.object_ref_elements(&gc)
            .nth(index)
            .expect("invocation list index must be in bounds")
    })
}

fn push_delegate_with_invocation_list<'gc, T: DelegateEqualsHost<'gc>>(
    ctx: &mut T,
    source: ObjectRef<'gc>,
    invocation_list: &[ObjectRef<'gc>],
) -> StepResult {
    let new_delegate = ctx.clone_object(source);

    let delegate_type = dotnet_vm_ops::vm_try!(ctx.loader().corlib_wkt(WellKnown::Delegate));
    let delegate_concrete = ConcreteType::from(delegate_type);
    let array_v = dotnet_vm_ops::vm_try!(ctx.new_vector(delegate_concrete, invocation_list.len()));
    let array_obj = ctx.alloc_vec_ref(ctx.gc_with_token(&ctx.no_active_borrows_token()), array_v);

    array_obj.as_vector_mut(ctx.gc_with_token(&ctx.no_active_borrows_token()), |v| {
        v.write_object_ref_elements_mut(invocation_list);
    });

    DelegateViewMut::new(ctx, new_delegate).set_multicast_targets(array_obj);

    ctx.push_obj(new_delegate);
    StepResult::Continue
}

#[dotnet_intrinsic("object System.Delegate::get_Target()")]
pub fn delegate_get_target<'gc, T: DelegateEqualsHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let this = match pop_object_ref(ctx, ArgPolicy::ManagedNullNre) {
        Ok(this) => this,
        Err(step) => return step,
    };

    let target = DelegateView::new(ctx, this).target();

    ctx.push_obj(target);
    StepResult::Continue
}

/// The entry at an index of the invocation list, or null past the last. CoreLib walks a list
/// with it, for `Delegate.EnumerateInvocationList`. Its own body reads fields that the VM's
/// delegates do not have.
#[dotnet_intrinsic("System.Delegate System.MulticastDelegate::TryGetAt(int)")]
pub fn multicast_delegate_try_get_at<'gc, T: DelegateEqualsHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let index = ctx.pop_i32();
    let this = match pop_object_ref(ctx, ArgPolicy::ManagedNullNre) {
        Ok(this) => this,
        Err(step) => return step,
    };

    let entry = match (usize::try_from(index), get_multicast_targets_ref(ctx, this)) {
        (Ok(index), Some(list)) if index < list.as_vector(|v| v.layout.length) => {
            read_invocation_list_delegate(ctx, list, index)
        }
        (Ok(0), None) => this,
        _ => ObjectRef(None),
    };
    ctx.push_obj(entry);
    StepResult::Continue
}

#[dotnet_intrinsic("System.Reflection.MethodInfo System.Delegate::get_Method()")]
pub fn delegate_get_method<'gc, T: DelegateEqualsHost<'gc> + DelegateInvokeHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    #[cfg(feature = "multithreading")]
    if let StackValue::ObjectRef(receiver) = ctx.peek_stack_at(0)
        && receiver.0.is_some()
    {
        let method_index = DelegateView::new(ctx, receiver).method_index();
        let (target_method, target_lookup) = ctx.delegate_lookup_method_by_index(method_index);
        if let Some(step) = ctx.await_runtime_method_object(&target_method, &target_lookup) {
            return step;
        }
    }
    let this = match pop_object_ref(ctx, ArgPolicy::ManagedNullNre) {
        Ok(this) => this,
        Err(step) => return step,
    };

    let method_index = DelegateView::new(ctx, this).method_index();

    let (target_method, target_lookup) = ctx.delegate_lookup_method_by_index(method_index);
    let method_obj = ctx.delegate_runtime_method_obj(target_method, target_lookup);
    ctx.push_obj(method_obj);
    StepResult::Continue
}

#[dotnet_intrinsic("bool System.Delegate::Equals(object)")]
#[dotnet_intrinsic("bool System.MulticastDelegate::Equals(object)")]
pub fn delegate_equals<'gc, T: DelegateEqualsHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let other_val = ctx.pop();
    let this_obj = match pop_object_ref(ctx, ArgPolicy::ManagedNullNre) {
        Ok(this_obj) => this_obj,
        Err(step) => return step,
    };

    let other_obj = match other_val {
        StackValue::ObjectRef(obj) => obj,
        _ => {
            ctx.push_i32(0);
            return StepResult::Continue;
        }
    };

    if other_obj.0.is_none() {
        ctx.push_i32(0);
        return StepResult::Continue;
    }

    if this_obj == other_obj {
        ctx.push_i32(1);
        return StepResult::Continue;
    }

    // Check if other is a delegate
    if !is_delegate_type(
        ctx,
        dotnet_vm_ops::vm_try!(ctx.get_heap_description(other_obj)),
    ) {
        ctx.push_i32(0);
        return StepResult::Continue;
    }

    // Compare targets and methods
    let (this_target, this_index) = get_delegate_info(ctx, this_obj);
    let (other_target, other_index) = get_delegate_info(ctx, other_obj);

    if this_index != other_index || this_target != other_target {
        ctx.push_i32(0);
        return StepResult::Continue;
    }

    // If they are multicast, we should ideally compare invocation lists.
    // However, ECMA-335 says for MulticastDelegate they are equal if they have the same invocation list.
    // Our MulticastDelegate stub uses 'targets' array.
    let this_invocation_list_ref = get_multicast_targets_ref(ctx, this_obj);
    let other_invocation_list_ref = get_multicast_targets_ref(ctx, other_obj);

    match (this_invocation_list_ref, other_invocation_list_ref) {
        (Some(this_ref), Some(other_ref)) => {
            let this_len = this_ref.as_vector(|v| v.layout.length);
            let other_len = other_ref.as_vector(|v| v.layout.length);
            if this_len != other_len {
                ctx.push_i32(0);
            } else {
                let mut equal = true;
                for i in 0..this_len {
                    let t1 = read_invocation_list_delegate(ctx, this_ref, i);
                    let t2 = read_invocation_list_delegate(ctx, other_ref, i);
                    // We should probably call Equals recursively or compare info
                    // For now, let's just compare info of elements
                    let (i1, idx1) = get_delegate_info(ctx, t1);
                    let (i2, idx2) = get_delegate_info(ctx, t2);
                    if i1 != i2 || idx1 != idx2 {
                        equal = false;
                        break;
                    }
                }
                ctx.push_i32(if equal { 1 } else { 0 });
            }
        }
        (None, None) => ctx.push_i32(1), // Already compared basic info
        _ => ctx.push_i32(0),
    }

    StepResult::Continue
}

#[dotnet_intrinsic("int System.Delegate::GetHashCode()")]
#[dotnet_intrinsic("int System.MulticastDelegate::GetHashCode()")]
pub fn delegate_get_hash_code<'gc, T: DelegateEqualsHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let this = match pop_object_ref(ctx, ArgPolicy::ManagedNullNre) {
        Ok(this) => this,
        Err(step) => return step,
    };

    let (target, index) = get_delegate_info(ctx, this);
    let mut hash = index as i32;
    if let Some(t) = target.0 {
        // SAFETY: F1.GcHandleRooted — `t` is a live GC handle from the delegate target; exposing its address only
        // derives the process-local hash component and neither dereferences nor mutates it.
        hash ^= unsafe { t.as_ptr().addr() as i32 };
    }

    // For multicast, include targets?
    if let Some(list_ref) = get_multicast_targets_ref(ctx, this) {
        hash ^= list_ref.as_vector(|v| v.layout.length as i32);
    }

    ctx.push_i32(hash);
    StepResult::Continue
}

#[dotnet_intrinsic(
    "static System.Delegate System.Delegate::Combine(System.Delegate, System.Delegate)"
)]
pub fn delegate_combine<'gc, T: DelegateEqualsHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let b = ctx.pop_obj();
    let a = ctx.pop_obj();

    if a.0.is_none() {
        ctx.push_obj(b);
        return StepResult::Continue;
    }
    if b.0.is_none() {
        ctx.push_obj(a);
        return StepResult::Continue;
    }

    let list_a = get_invocation_list(ctx, a);
    let list_b = get_invocation_list(ctx, b);

    let mut combined = Vec::with_capacity(list_a.len() + list_b.len());
    combined.extend(list_a);
    combined.extend(list_b);

    push_delegate_with_invocation_list(ctx, a, &combined)
}

#[dotnet_intrinsic(
    "static System.Delegate System.Delegate::Remove(System.Delegate, System.Delegate)"
)]
pub fn delegate_remove<'gc, T: DelegateEqualsHost<'gc>>(
    ctx: &mut T,
    _method: MethodDescription,
    _generics: &GenericLookup,
) -> StepResult {
    let value = ctx.pop_obj();
    let source = ctx.pop_obj();

    if source.0.is_none() {
        ctx.push_obj(source);
        return StepResult::Continue;
    }
    if value.0.is_none() {
        ctx.push_obj(source);
        return StepResult::Continue;
    }

    let list_source = get_invocation_list(ctx, source);
    let list_value = get_invocation_list(ctx, value);

    if list_value.is_empty() {
        ctx.push_obj(source);
        return StepResult::Continue;
    }

    // Find last occurrence of list_value in list_source
    let mut found_index = None;
    if list_source.len() >= list_value.len() {
        for i in (0..=list_source.len() - list_value.len()).rev() {
            let mut match_found = true;
            for j in 0..list_value.len() {
                if !delegates_equal(ctx, list_source[i + j], list_value[j]) {
                    match_found = false;
                    break;
                }
            }
            if match_found {
                found_index = Some(i);
                break;
            }
        }
    }

    if let Some(idx) = found_index {
        let mut new_list = Vec::with_capacity(list_source.len() - list_value.len());
        new_list.extend_from_slice(&list_source[..idx]);
        new_list.extend_from_slice(&list_source[idx + list_value.len()..]);

        if new_list.is_empty() {
            ctx.push_obj(ObjectRef(None));
        } else if new_list.len() == 1 {
            ctx.push_obj(new_list[0]);
        } else {
            return push_delegate_with_invocation_list(ctx, source, &new_list);
        }
    } else {
        ctx.push_obj(source);
    }

    StepResult::Continue
}
