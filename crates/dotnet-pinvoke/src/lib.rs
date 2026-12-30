//! P/Invoke marshalling and native-call bridge for `dotnet-rs`.
//!
//! This crate resolves unmanaged libraries/symbols, marshals stack values into
//! native ABI arguments, invokes functions through `libffi`, and translates
//! outcomes back into VM-visible [`dotnet_vm_data::StepResult`] values. The VM runs these as
//! separate steps, so that no arena is borrowed while native code runs.
//!
//! Key public entry points:
//! - [`prepare_call`] and [`prepare_indirect_call`], [`NativeCall::invoke`] and [`finish_call`]:
//!   the steps of a P/Invoke or an unmanaged `calli`.
//! - [`NativeLibraries`]: dynamic library loader/cache built on `libloading`,
//!   with optional sandbox policy enforcement.
//! - [`PInvokeSandbox`] and [`DefaultSandbox`]: allow/deny policy hooks for
//!   library and symbol resolution in runtime environments.
//! - `DenySandbox` (feature `fuzzing`): sandbox implementation that rejects
//!   all native calls so fuzz targets can exercise managed code paths without
//!   executing host-native functions.

mod call;
mod call_types;
mod loader;
mod marshal;
mod native_call;
mod sandbox;

pub use call::{prepare_call, prepare_indirect_call};
pub use loader::NativeLibraries;
pub use native_call::{NativeCall, NativeCallCompletion, PreparedCall, finish_call};
#[cfg(feature = "fuzzing")]
pub use sandbox::DenySandbox;
pub use sandbox::{DefaultSandbox, PInvokeSandbox};
