//! # dotnet-vm-ops
//!
//! Core VES operation traits for the `dotnet-rs` Virtual Execution System (VES).
//!
//! Runtime execution data types are hosted in `dotnet-vm-data`.
//! Canonical imports should come from `dotnet_vm_data` directly.
//! This crate is intentionally separate from `dotnet-vm-data` to allow downstream
//! crates to depend on operation traits without depending on the VM implementation.
pub mod array_allocation;
pub mod array_assignability;
pub mod effects;
pub mod instance_of;
pub mod intrinsic_args;
mod macros;
pub mod ops;
pub mod prepared_call;

pub const NULL_REF_MSG: &str = "Object reference not set to an instance of an object.";

pub use dotnet_macros::trait_alias;
pub use ops::{
    ArgumentOps, CallArgumentBufferOps, DelegateIntrinsicHost, EvalStackOps, ExceptionContext,
    ExceptionOps, LoaderOps, LocalOps, MemoryOps, PInvokeContext, RawMemoryOps, ReflectionBaseOps,
    ReflectionOps, ResolutionOps, SimdCapabilityOps, SimdIntrinsicHost, SpanBaseOps, StackOps,
    StringIntrinsicHost, StringStackOps, SupportSlotOps, ThreadOps, ThreadingBaseOps,
    TypeLayoutOps, TypedStackOps, UnsafeBaseOps, VariableOps, VesBaseOps, VesInternals,
};

pub mod primitive_widening;
