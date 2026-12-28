//! Runtime resolver services for type, method, and field lookups.
//!
//! This crate centralizes metadata-driven resolution and caching that the VM
//! depends on while executing IL. Internally, functionality is split across
//! `types.rs` (type hierarchy and trait/value-type queries), `methods.rs`
//! (method dispatch and override resolution), `array_accessor.rs` (the members the
//! VES supplies for array types), `layout.rs` (instance/type layout
//! caching), and `factory.rs` (construction helpers). The public `resolution`
//! module exposes resolution data structures used by call sites.
//!
//! `LayoutFactory` is re-exported as the crate's layout-construction entry point,
//! and `ResolverThreadSafety` provides a feature-gated thread-safety boundary:
//! with `multithreading`, adapters must be `Send + Sync`; otherwise the bound is
//! relaxed for single-threaded configurations.
//!
//! For design context and cache behavior details, see
//! `docs/TYPE_RESOLUTION_AND_CACHING.md`.

use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{
    TypeDescription,
    generics::{ConcreteType, GenericLookup},
    members::{FieldDescription, MethodDescription},
    resolution::ResolutionS,
};
use dotnet_value::layout::{FieldLayoutManager, LayoutManager};
use dotnetdll::prelude::{FieldIndex, FieldRefIndex, MethodType, UserMethod};
use std::{collections::HashMap, sync::Arc};

mod array_accessor;
mod factory;
mod layout;
mod methods;
pub mod resolution;
mod types;

pub use array_accessor::{ArrayAccessor, ArrayAccessorTarget, MAX_ARRAY_RANK, MethodTokenTarget};
pub use layout::LayoutFactory;

#[cfg(feature = "multithreading")]
pub trait ResolverThreadSafety: Send + Sync {}
#[cfg(feature = "multithreading")]
impl<T: Send + Sync> ResolverThreadSafety for T {}

#[cfg(not(feature = "multithreading"))]
pub trait ResolverThreadSafety {}
#[cfg(not(feature = "multithreading"))]
impl<T> ResolverThreadSafety for T {}

pub trait IntrinsicCacheAdapter: ResolverThreadSafety + 'static {
    /// Whether `method` has a native implementation. The adapter owns the cache, because it keeps
    /// the full classification and this answer is derived from it.
    fn is_intrinsic(&self, method: &MethodDescription, loader: &AssemblyLoader) -> bool;

    fn get_intrinsic_field_cached(&self, field: &FieldDescription) -> Option<bool>;
    fn set_intrinsic_field_cached(&self, field: FieldDescription, is_intrinsic: bool);
    fn compute_is_intrinsic_field(&self, field: FieldDescription, loader: &AssemblyLoader) -> bool;
}

pub trait VmtCacheAdapter: ResolverThreadSafety + 'static {
    fn get_vmt_cached(
        &self,
        base_method: &MethodDescription,
        this_type: &TypeDescription,
        generics: &GenericLookup,
    ) -> Option<MethodDescription>;
    fn set_vmt_cached(
        &self,
        base_method: MethodDescription,
        this_type: TypeDescription,
        generics: GenericLookup,
        method: MethodDescription,
    );
    fn record_vmt_key_clones(&self, _count: u64) {}

    fn get_overrides_cached(
        &self,
        key: &(TypeDescription, GenericLookup),
    ) -> Option<Arc<HashMap<MethodDescription, MethodDescription>>>;
    fn set_overrides_cached(
        &self,
        key: (TypeDescription, GenericLookup),
        overrides: Arc<HashMap<MethodDescription, MethodDescription>>,
    );
}

/// The only currently supported static constrained call form. Keeping the call kind in the key
/// makes a later static constrained form opt in explicitly instead of accidentally sharing a
/// metadata result with different dispatch semantics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StaticConstrainedCallKind {
    Call,
}

/// Exact, loader-owned key for metadata that is invariant for a static constrained call.
///
/// This deliberately contains no receiver, managed pointer, delegate target, or tail-call state.
/// `GenericLookup` equality is structural, so equivalent generic slices from separate frames
/// share only when they describe the same closed source instantiation.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct StaticConstrainedCacheKey {
    pub kind: StaticConstrainedCallKind,
    pub constraint: ConcreteType,
    pub base_method: MethodDescription,
    pub source_lookup: GenericLookup,
}

pub trait StaticConstrainedCacheAdapter: ResolverThreadSafety + 'static {
    fn get_static_constrained_cached(
        &self,
        key: &StaticConstrainedCacheKey,
    ) -> Option<MethodDescription>;
    fn set_static_constrained_cached(
        &self,
        key: StaticConstrainedCacheKey,
        method: MethodDescription,
    );
    fn record_static_constrained_key_clones(&self, _count: u64) {}
}

/// Owned key for one method token resolved under one caller instantiation.
///
/// A token's result is a function of the resolution it appears in, the token, and the caller's
/// exact `GenericLookup`: the callee's lookup starts as a copy of the caller's, and a parent
/// `TypeSpec` or a `MethodSpec` argument can mention the caller's type variables. An instruction
/// offset is not part of the key, so shared generic code under two caller lookups cannot share an
/// entry.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct MethodTokenCacheKey {
    pub resolution: ResolutionS,
    pub base: UserMethod,
    /// Hash of a `MethodSpec`'s generic arguments, or `None` for a token without them. The
    /// arguments themselves are in [`MethodTokenCacheEntry::instantiation`], so a lookup does
    /// not have to copy them to build its key.
    pub instantiation_hash: Option<u64>,
    pub caller: GenericLookup,
}

/// What a method token resolves to: a metadata method, or an accessor of an array type.
///
/// This is `find_generic_method`'s result and nothing later. Virtual, constrained and delegate
/// targets are selected from it afterwards, and the VMT remains the only virtual-target cache.
#[derive(Clone, Debug)]
pub struct MethodTokenCacheEntry {
    /// The `MethodSpec` arguments this entry was resolved for. A hit compares them with the
    /// token's, because the key holds only their hash.
    pub instantiation: Option<Arc<[MethodType]>>,
    pub target: MethodTokenTarget,
}

/// Owned key for one field token.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FieldTokenCacheKey {
    /// A `FieldDef` names its field directly, whatever the caller's instantiation.
    Definition {
        resolution: ResolutionS,
        field: FieldIndex,
    },
    /// A `FieldRef`'s parent can mention the caller's type variables.
    Reference {
        resolution: ResolutionS,
        field: FieldRefIndex,
        caller: GenericLookup,
    },
}

/// What a field token resolves to.
#[derive(Clone, Debug)]
pub enum FieldTokenCacheEntry {
    /// A `FieldDef`'s field, which is accessed under the caller's own lookup.
    Definition(FieldDescription),
    /// A `FieldRef`'s field and its declaring type's instantiation.
    Reference(FieldDescription, GenericLookup),
}

pub trait TokenCacheAdapter: ResolverThreadSafety + 'static {
    fn get_method_token_cached(&self, key: &MethodTokenCacheKey) -> Option<MethodTokenCacheEntry>;
    fn set_method_token_cached(&self, key: MethodTokenCacheKey, entry: MethodTokenCacheEntry);

    fn get_field_token_cached(&self, key: &FieldTokenCacheKey) -> Option<FieldTokenCacheEntry>;
    fn set_field_token_cached(&self, key: FieldTokenCacheKey, entry: FieldTokenCacheEntry);
}

pub trait TypePropertyCacheAdapter: ResolverThreadSafety + 'static {
    fn get_hierarchy_cached(&self, child: &ConcreteType, parent: &ConcreteType) -> Option<bool>;
    fn set_hierarchy_cached(&self, child: ConcreteType, parent: ConcreteType, is_match: bool);
    fn record_hierarchy_key_clones(&self, _count: u64) {}

    fn get_value_type_cached(&self, td: &TypeDescription) -> Option<bool>;
    fn set_value_type_cached(&self, td: TypeDescription, is_value_type: bool);

    fn get_has_finalizer_cached(&self, td: &TypeDescription) -> Option<bool>;
    fn set_has_finalizer_cached(&self, td: TypeDescription, has_finalizer: bool);
}

pub trait ResolverCacheAdapter:
    IntrinsicCacheAdapter
    + VmtCacheAdapter
    + StaticConstrainedCacheAdapter
    + TokenCacheAdapter
    + TypePropertyCacheAdapter
{
}

impl<
    T: IntrinsicCacheAdapter
        + VmtCacheAdapter
        + StaticConstrainedCacheAdapter
        + TokenCacheAdapter
        + TypePropertyCacheAdapter,
> ResolverCacheAdapter for T
{
}

pub trait ResolverLayoutAdapter: ResolverThreadSafety + Clone + 'static {
    fn get_layout_cached(&self, key: &ConcreteType) -> Option<Arc<LayoutManager>>;
    fn set_layout_cached(&self, key: ConcreteType, layout: Arc<LayoutManager>);

    fn get_instance_field_layout_cached(
        &self,
        key: &(TypeDescription, GenericLookup),
    ) -> Option<Arc<FieldLayoutManager>>;
    fn set_instance_field_layout_cached(
        &self,
        key: (TypeDescription, GenericLookup),
        layout: Arc<FieldLayoutManager>,
    );
}

pub trait ResolverExecutionContext {
    fn generics(&self) -> &GenericLookup;
    fn resolution(&self) -> &ResolutionS;
}

pub trait ResolverProvider: ResolverExecutionContext {
    type Caches: ResolverCacheAdapter;
    type Layout: ResolverLayoutAdapter;

    fn resolver_service(&self) -> &ResolverService<Self::Caches, Self::Layout>;
}

#[derive(Clone)]
pub struct ResolverService<C: ResolverCacheAdapter, L: ResolverLayoutAdapter> {
    pub loader: Arc<AssemblyLoader>,
    pub caches: Arc<C>,
    pub layout: L,
}

impl<C: ResolverCacheAdapter, L: ResolverLayoutAdapter> std::fmt::Debug for ResolverService<C, L> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolverService").finish_non_exhaustive()
    }
}

impl<C: ResolverCacheAdapter, L: ResolverLayoutAdapter> ResolverService<C, L> {
    pub fn from_parts(loader: Arc<AssemblyLoader>, caches: Arc<C>, layout: L) -> Self {
        Self {
            loader,
            caches,
            layout,
        }
    }

    pub fn loader(&self) -> &AssemblyLoader {
        &self.loader
    }
}
