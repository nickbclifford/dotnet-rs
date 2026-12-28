use crate::{
    TypeDescription, TypeResolver,
    error::TypeResolutionError,
    resolution::{MetadataEpoch, ResolutionS},
};
use dotnetdll::prelude::{
    Accessibility, BaseType, Kind, MemberAccessibility, MethodType, Resolution, ResolvedDebug,
    TypeSource, UserType,
};
use gc_arena::static_collect;
use lru::LruCache;
use std::{
    cell::RefCell,
    collections::{HashSet, hash_map::DefaultHasher},
    fmt::{Debug, Display, Formatter},
    hash::{Hash, Hasher},
    num::NonZeroUsize,
    sync::Arc,
};

#[cfg(feature = "generic-constraint-validation")]
use dotnetdll::resolved::generic::Generic;

#[cfg(feature = "fuzzing")]
use arbitrary::Arbitrary;

// Cap per-thread cache at 512 entries — enough to cover commonly recurring closed generics.
const MAKE_LOOKUP_CACHE_CAPACITY: usize = 512;

/// `ConcreteType::make_lookup` results, with the epoch they were cached in.
type MakeLookupCache = (MetadataEpoch, LruCache<ConcreteType, Arc<[ConcreteType]>>);

thread_local! {
    /// Emptied whenever a metadata arena is dropped: the keys hold handles that do not own their
    /// arena, and this thread-local outlives any one loader.
    static MAKE_LOOKUP_CACHE: RefCell<MakeLookupCache> =
        RefCell::new((
            MetadataEpoch::new(),
            LruCache::new(
                NonZeroUsize::new(MAKE_LOOKUP_CACHE_CAPACITY)
                    .expect("MAKE_LOOKUP_CACHE_CAPACITY is a nonzero constant"),
            ),
        ));
}

/// A fully specialized runtime type with immutable structural identity.
///
/// The structural hash is computed eagerly and excludes `BaseType::Type::value_kind`, which is a
/// derived class/value-type annotation. The source and base representation remain immutable so
/// the memoized hash cannot be invalidated after construction.
#[derive(Clone)]
pub struct ConcreteType {
    source: ResolutionS,
    base: Arc<BaseType<Self>>,
    hash: u64,
}

#[cfg(feature = "fuzzing")]
impl<'a> Arbitrary<'a> for ConcreteType {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        let source: ResolutionS = u.arbitrary()?;
        // Use a simple base type to avoid complex dotnetdll dependencies
        Ok(Self::new(source, BaseType::Int32))
    }
}

static_collect!(ConcreteType);

impl From<TypeDescription> for ConcreteType {
    fn from(td: TypeDescription) -> Self {
        Self::new(
            td.resolution,
            BaseType::Type {
                source: TypeSource::User(UserType::Definition(td.index)),
                value_kind: None,
            },
        )
    }
}

impl ConcreteType {
    /// Constructs a descriptor and eagerly computes its structural hash.
    pub fn new(source: ResolutionS, base: BaseType<Self>) -> Self {
        let mut hasher = DefaultHasher::new();
        source.hash(&mut hasher);
        hash_base_type_without_value_kind(&base, &mut hasher);

        ConcreteType {
            source,
            base: Arc::new(base),
            hash: hasher.finish(),
        }
    }

    pub fn get(&self) -> &BaseType<Self> {
        &self.base
    }

    /// The kind and element type of an array type, or `None` for any other type.
    pub fn as_array(&self) -> Option<(ArrayKind, &Self)> {
        match self.get() {
            BaseType::Vector(_, element) => Some((ArrayKind::Vector, element)),
            BaseType::Array(element, shape) => {
                Some((ArrayKind::General { rank: shape.rank }, element))
            }
            _ => None,
        }
    }

    pub fn is_class(&self, loader: &impl TypeResolver) -> bool {
        if self.is_value_type(loader) {
            return false;
        }
        matches!(
            self.base.as_ref(),
            BaseType::Type { .. }
                | BaseType::Object
                | BaseType::String
                | BaseType::Vector(_, _)
                | BaseType::Array(_, _)
        )
    }

    /// Tolerant classifier for callers that only need a Boolean kind check.
    /// Resolution failures are reported as `false`; use [`Self::try_is_value_type`] when the
    /// caller must propagate malformed or unavailable metadata.
    pub fn is_value_type(&self, loader: &impl TypeResolver) -> bool {
        self.try_is_value_type(loader).unwrap_or(false)
    }

    /// Resolves whether this type is a value type, preserving metadata lookup failures.
    pub fn try_is_value_type(
        &self,
        loader: &impl TypeResolver,
    ) -> Result<bool, TypeResolutionError> {
        match self.base.as_ref() {
            BaseType::Type {
                value_kind: Some(dotnetdll::prelude::ValueKind::ValueType),
                ..
            } => Ok(true),
            BaseType::Boolean
            | BaseType::Char
            | BaseType::Int8
            | BaseType::UInt8
            | BaseType::Int16
            | BaseType::UInt16
            | BaseType::Int32
            | BaseType::UInt32
            | BaseType::Int64
            | BaseType::UInt64
            | BaseType::Float32
            | BaseType::Float64
            | BaseType::IntPtr
            | BaseType::UIntPtr => Ok(true),
            BaseType::Type { .. } => {
                let mut curr = self.clone();
                let mut seen: HashSet<*const BaseType<ConcreteType>> = HashSet::new();
                while seen.insert(Arc::as_ptr(&curr.base)) {
                    let td = loader.find_concrete_type(curr.clone())?;
                    let def = td.definition();
                    let is_system = def.namespace.as_deref() == Some("System");
                    // ECMA-335 I.8.9.10: `System.ValueType` and `System.Enum` are themselves
                    // classes. Only the types deriving from them are value types.
                    if seen.len() == 1 && is_system && matches!(&*def.name, "ValueType" | "Enum") {
                        return Ok(false);
                    }
                    if is_system && def.name == "ValueType" {
                        return Ok(true);
                    }
                    if let Some(base_source) = &def.extends {
                        let lookup = curr.make_lookup();
                        let base = lookup.make_concrete(
                            td.resolution,
                            member_to_method_type(base_source),
                            loader,
                        )?;
                        curr = base;
                        continue;
                    }
                    break;
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }

    pub fn resolution(&self) -> ResolutionS {
        self.source
    }

    pub fn is_interface(&self, loader: &impl TypeResolver) -> bool {
        loader
            .find_concrete_type(self.clone())
            .map(|td| matches!(td.definition().flags.kind, Kind::Interface))
            .unwrap_or(false)
    }

    pub fn is_nullable(&self, loader: &impl TypeResolver) -> bool {
        loader
            .find_concrete_type(self.clone())
            .map(|td| {
                let def = td.definition();
                def.name == "Nullable`1" && def.namespace.as_deref() == Some("System")
            })
            .unwrap_or(false)
    }

    pub fn has_default_constructor(&self, loader: &impl TypeResolver) -> bool {
        if self.is_value_type(loader) {
            return true;
        }

        if let Ok(td) = loader.find_concrete_type(self.clone()) {
            let def = td.definition();
            if def.flags.abstract_type {
                return false;
            }

            for (idx, method) in def.methods.iter().enumerate() {
                if method.name == ".ctor"
                    && method.accessibility == MemberAccessibility::Access(Accessibility::Public)
                {
                    let desc = crate::members::MethodDescription::new(
                        td,
                        GenericLookup::default(),
                        dotnetdll::prelude::MethodMemberIndex::Method(idx),
                    );
                    if desc.signature().parameters.is_empty() {
                        return true;
                    }
                }
            }
        }
        false
    }

    pub fn make_lookup(&self) -> GenericLookup {
        if let BaseType::Type {
            source: TypeSource::Generic { parameters, .. },
            ..
        } = self.get()
        {
            let type_generics = MAKE_LOOKUP_CACHE.with(|cache| {
                let (epoch, cache) = &mut *cache.borrow_mut();
                if epoch.changed() {
                    cache.clear();
                }
                if let Some(cached) = cache.get(self) {
                    return cached.clone();
                }
                let arc: Arc<[ConcreteType]> = parameters.clone().into();
                cache.put(self.clone(), arc.clone());
                arc
            });
            GenericLookup::from_type_arc(type_generics.into())
        } else {
            GenericLookup::default()
        }
    }
}

/// Which array type an array has, apart from its element type (ECMA-335 I.8.9.1).
///
/// `General { rank: 1 }` is `T[*]`, a different type from the vector `T[]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArrayKind {
    /// `T[]`: one dimension with lower bound 0.
    Vector,
    /// `T[*]`, `T[,]`, `T[,,]`: `rank` dimensions, each with its own lower bound.
    General { rank: usize },
}

impl ArrayKind {
    pub fn rank(self) -> usize {
        match self {
            Self::Vector => 1,
            Self::General { rank } => rank,
        }
    }

    /// Whether an array of this kind can be an instance of an array type of kind `target`, given
    /// compatible element types. The ranks must be equal, and a vector is also an instance of the
    /// one-dimensional `T[*]`; the converse does not hold.
    pub fn is_compatible_with(self, target: Self) -> bool {
        self == target || (self == Self::Vector && target == Self::General { rank: 1 })
    }
}

impl Display for ArrayKind {
    /// The suffix `Type.ToString()` puts after the element type.
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Vector => f.write_str("[]"),
            Self::General { rank: 1 } => f.write_str("[*]"),
            Self::General { rank } => write!(f, "[{}]", ",".repeat(rank.saturating_sub(1))),
        }
    }
}

impl PartialEq for ConcreteType {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
            && (Arc::ptr_eq(&self.base, &other.base)
                || base_type_eq_without_value_kind(self.base.as_ref(), other.base.as_ref()))
    }
}

impl Eq for ConcreteType {}

impl Hash for ConcreteType {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

fn base_type_eq_without_value_kind(
    left: &BaseType<ConcreteType>,
    right: &BaseType<ConcreteType>,
) -> bool {
    use BaseType::*;

    match (left, right) {
        (Type { source: left, .. }, Type { source: right, .. }) => left == right,
        (Boolean, Boolean)
        | (Char, Char)
        | (Int8, Int8)
        | (UInt8, UInt8)
        | (Int16, Int16)
        | (UInt16, UInt16)
        | (Int32, Int32)
        | (UInt32, UInt32)
        | (Int64, Int64)
        | (UInt64, UInt64)
        | (Float32, Float32)
        | (Float64, Float64)
        | (IntPtr, IntPtr)
        | (UIntPtr, UIntPtr)
        | (Object, Object)
        | (String, String) => true,
        (Vector(left_modifiers, left_type), Vector(right_modifiers, right_type)) => {
            left_modifiers == right_modifiers && left_type == right_type
        }
        (Array(left_type, left_shape), Array(right_type, right_shape)) => {
            // Only the rank identifies an array type. Metadata can also carry sizes and lower
            // bounds, which the CLR ignores: C# writes `int[,]` as `int32[0..., 0...]`, and
            // `MakeArrayType(2)` builds it without bounds.
            left_type == right_type && left_shape.rank == right_shape.rank
        }
        (ValuePointer(left_modifiers, left_type), ValuePointer(right_modifiers, right_type)) => {
            left_modifiers == right_modifiers && left_type == right_type
        }
        (FunctionPointer(left_signature), FunctionPointer(right_signature)) => {
            left_signature == right_signature
        }
        _ => false,
    }
}

fn hash_base_type_without_value_kind<H: Hasher>(base: &BaseType<ConcreteType>, state: &mut H) {
    use BaseType::*;

    match base {
        Type { source, .. } => {
            0u8.hash(state);
            source.hash(state);
        }
        Boolean => 1u8.hash(state),
        Char => 2u8.hash(state),
        Int8 => 3u8.hash(state),
        UInt8 => 4u8.hash(state),
        Int16 => 5u8.hash(state),
        UInt16 => 6u8.hash(state),
        Int32 => 7u8.hash(state),
        UInt32 => 8u8.hash(state),
        Int64 => 9u8.hash(state),
        UInt64 => 10u8.hash(state),
        Float32 => 11u8.hash(state),
        Float64 => 12u8.hash(state),
        IntPtr => 13u8.hash(state),
        UIntPtr => 14u8.hash(state),
        Object => 15u8.hash(state),
        String => 16u8.hash(state),
        Vector(modifiers, inner) => {
            17u8.hash(state);
            modifiers.hash(state);
            inner.hash(state);
        }
        Array(inner, shape) => {
            18u8.hash(state);
            inner.hash(state);
            shape.rank.hash(state);
        }
        ValuePointer(modifiers, inner) => {
            19u8.hash(state);
            modifiers.hash(state);
            inner.hash(state);
        }
        FunctionPointer(signature) => {
            20u8.hash(state);
            signature.hash(state);
        }
    }
}

impl Debug for ConcreteType {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        if self.source.is_null() {
            write!(f, "ConcreteType(No Resolution)")
        } else {
            write!(f, "{}", self.show(&self.source))
        }
    }
}

impl ResolvedDebug for ConcreteType {
    /// Formats against this type's own resolution when it has one. A generic argument can come from
    /// a different assembly than the type containing it, so the caller's `res` would index the
    /// wrong module's tables.
    fn show(&self, res: &Resolution) -> String {
        if self.source.is_null() {
            self.base.show(res)
        } else {
            self.base.show(&self.source)
        }
    }
}

pub fn member_to_method_type(src: &TypeSource<dotnetdll::prelude::MemberType>) -> MethodType {
    match src {
        TypeSource::User(h) => MethodType::Base(Box::new(BaseType::Type {
            source: TypeSource::User(*h),
            value_kind: None,
        })),
        TypeSource::Generic { base, parameters } => MethodType::Base(Box::new(BaseType::Type {
            source: TypeSource::Generic {
                base: *base,
                parameters: parameters.iter().cloned().map(MethodType::from).collect(),
            },
            value_kind: None,
        })),
    }
}

/// An immutable, cheaply cloned list of generic arguments.
///
/// Most lookups carry no arguments, and those are cloned and dropped on every call and field
/// access. The empty list is therefore stored without an allocation or a reference count; only a
/// non-empty list shares an `Arc`. The type dereferences to `[ConcreteType]`, and equality and
/// hashing are the slice's.
#[derive(Clone, Default)]
pub struct GenericArgs(Option<Arc<[ConcreteType]>>);

impl GenericArgs {
    /// The empty argument list.
    pub const EMPTY: Self = Self(None);

    /// Whether both lists are the same allocation, or both are empty.
    pub fn ptr_eq(this: &Self, other: &Self) -> bool {
        match (&this.0, &other.0) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}

impl std::ops::Deref for GenericArgs {
    type Target = [ConcreteType];

    #[inline]
    fn deref(&self) -> &[ConcreteType] {
        match &self.0 {
            Some(args) => args,
            None => &[],
        }
    }
}

impl From<Arc<[ConcreteType]>> for GenericArgs {
    fn from(args: Arc<[ConcreteType]>) -> Self {
        if args.is_empty() {
            Self(None)
        } else {
            Self(Some(args))
        }
    }
}

impl From<Vec<ConcreteType>> for GenericArgs {
    fn from(args: Vec<ConcreteType>) -> Self {
        if args.is_empty() {
            Self(None)
        } else {
            Self(Some(args.into()))
        }
    }
}

impl<const N: usize> From<Arc<[ConcreteType; N]>> for GenericArgs {
    fn from(args: Arc<[ConcreteType; N]>) -> Self {
        if N == 0 { Self(None) } else { Self(Some(args)) }
    }
}

impl From<&[ConcreteType]> for GenericArgs {
    fn from(args: &[ConcreteType]) -> Self {
        if args.is_empty() {
            Self(None)
        } else {
            Self(Some(args.into()))
        }
    }
}

impl FromIterator<ConcreteType> for GenericArgs {
    fn from_iter<I: IntoIterator<Item = ConcreteType>>(iter: I) -> Self {
        iter.into_iter().collect::<Vec<_>>().into()
    }
}

impl<'a> IntoIterator for &'a GenericArgs {
    type Item = &'a ConcreteType;
    type IntoIter = std::slice::Iter<'a, ConcreteType>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl PartialEq for GenericArgs {
    fn eq(&self, other: &Self) -> bool {
        Self::ptr_eq(self, other) || **self == **other
    }
}

impl Eq for GenericArgs {}

impl Hash for GenericArgs {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (**self).hash(state);
    }
}

impl Debug for GenericArgs {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        (**self).fmt(f)
    }
}

static_collect!(GenericArgs);

/// Type and method arguments used when specializing metadata descriptors.
///
/// The argument lists remain public for read compatibility, but their values form the input to
/// a private memoized hash. Replace them only through [`Self::set_type_generics`] and
/// [`Self::set_method_generics`]; direct field assignment would leave that hash stale.
#[derive(Clone)]
pub struct GenericLookup {
    /// Type-level generic arguments. Use [`Self::set_type_generics`] to replace this list.
    pub type_generics: GenericArgs,
    /// Method-level generic arguments. Use [`Self::set_method_generics`] to replace this list.
    pub method_generics: GenericArgs,
    hash: u64,
}

impl Default for GenericLookup {
    fn default() -> Self {
        Self::from_arcs(GenericArgs::EMPTY, GenericArgs::EMPTY)
    }
}

impl PartialEq for GenericLookup {
    fn eq(&self, other: &Self) -> bool {
        self.type_generics == other.type_generics && self.method_generics == other.method_generics
    }
}

impl Eq for GenericLookup {}

impl Hash for GenericLookup {
    fn hash<H: Hasher>(&self, state: &mut H) {
        state.write_u64(self.hash);
    }
}

#[cfg(feature = "fuzzing")]
impl<'a> Arbitrary<'a> for GenericLookup {
    fn arbitrary(u: &mut arbitrary::Unstructured<'a>) -> arbitrary::Result<Self> {
        let type_generics: Vec<ConcreteType> = u.arbitrary()?;
        let method_generics: Vec<ConcreteType> = u.arbitrary()?;
        Ok(Self::from_arcs(
            type_generics.into(),
            method_generics.into(),
        ))
    }
}

static_collect!(GenericLookup);

impl GenericLookup {
    pub fn new(type_generics: Vec<ConcreteType>) -> Self {
        Self::from_type_arc(type_generics.into())
    }

    /// Construct a lookup from an already-owned `Arc<[ConcreteType]>`, avoiding the
    /// `Vec → Arc` allocation that `new` incurs. Method arguments are empty.
    pub fn from_type_arc(type_generics: GenericArgs) -> Self {
        Self::from_arcs(type_generics, GenericArgs::EMPTY)
    }

    /// Constructs a lookup from already-owned type and method argument slices.
    ///
    /// The memoized hash is computed eagerly from both slices.
    pub fn from_arcs(type_generics: GenericArgs, method_generics: GenericArgs) -> Self {
        let hash = Self::compute_hash(&type_generics, &method_generics);
        Self {
            type_generics,
            method_generics,
            hash,
        }
    }

    /// Replaces the type-level arguments and refreshes the memoized hash.
    ///
    /// Use this instead of assigning to [`Self::type_generics`] directly.
    pub fn set_type_generics(&mut self, type_generics: GenericArgs) {
        self.hash = Self::compute_hash(&type_generics, &self.method_generics);
        self.type_generics = type_generics;
    }

    /// Replaces the method-level arguments and refreshes the memoized hash.
    ///
    /// Use this instead of assigning to [`Self::method_generics`] directly.
    pub fn set_method_generics(&mut self, method_generics: GenericArgs) {
        self.hash = Self::compute_hash(&self.type_generics, &method_generics);
        self.method_generics = method_generics;
    }

    fn compute_hash(type_generics: &[ConcreteType], method_generics: &[ConcreteType]) -> u64 {
        let mut hasher = DefaultHasher::new();
        type_generics.hash(&mut hasher);
        method_generics.hash(&mut hasher);
        hasher.finish()
    }

    /// Returns a bounded reference to a type generic argument.
    ///
    /// Use this when the generic slot comes from metadata/runtime binding. If the slot is
    /// malformed or missing, this returns `TypeResolutionError::GenericIndexOutOfBounds`
    /// instead of panicking, preserving the host-error (`VmError`) path at callers.
    pub fn type_arg(&self, index: usize) -> Result<&ConcreteType, TypeResolutionError> {
        Self::bounded_generic_arg(&self.type_generics, index)
    }

    pub fn cloned_type_arg(&self, index: usize) -> Result<ConcreteType, TypeResolutionError> {
        self.type_arg(index).cloned()
    }

    /// Returns a bounded reference to a method generic argument.
    ///
    /// Like `type_arg`, this accessor classifies out-of-bounds generic slots as
    /// `TypeResolutionError::GenericIndexOutOfBounds` rather than a panic.
    pub fn method_arg(&self, index: usize) -> Result<&ConcreteType, TypeResolutionError> {
        Self::bounded_generic_arg(&self.method_generics, index)
    }

    pub fn cloned_method_arg(&self, index: usize) -> Result<ConcreteType, TypeResolutionError> {
        self.method_arg(index).cloned()
    }

    fn bounded_generic_arg(
        generics: &[ConcreteType],
        index: usize,
    ) -> Result<&ConcreteType, TypeResolutionError> {
        generics
            .get(index)
            .ok_or(TypeResolutionError::GenericIndexOutOfBounds {
                index,
                length: generics.len(),
            })
    }

    fn lookup_method_generic_with_fallback_indices(&self, i: usize) -> Option<ConcreteType> {
        let type_arity = self.type_generics.len();
        let method_arity = self.method_generics.len();
        let method_candidate_indices = [
            Some(i),
            i.checked_sub(type_arity),
            i.checked_sub(type_arity + 1),
            i.checked_sub(method_arity),
            i.checked_sub(method_arity + 1),
            i.checked_sub(1),
        ];
        for method_index in method_candidate_indices.into_iter().flatten() {
            if let Some(ty) = self.method_generics.get(method_index).cloned() {
                return Some(ty);
            }
        }

        None
    }

    pub fn make_concrete(
        &self,
        res: ResolutionS,
        t: impl Into<MethodType>,
        _loader: &impl TypeResolver,
    ) -> Result<ConcreteType, TypeResolutionError> {
        let t = t.into();

        match t {
            MethodType::Base(b) => {
                let mut err = None;
                let concrete_base = b.map(|t| match self.make_concrete(res, t, _loader) {
                    Ok(c) => c,
                    Err(e) => {
                        err = Some(e);
                        ConcreteType::new(res, BaseType::Boolean)
                    }
                });
                if let Some(e) = err {
                    Err(e)
                } else {
                    let concrete = ConcreteType::new(res, concrete_base);

                    #[cfg(feature = "generic-constraint-validation")]
                    {
                        if let BaseType::Type {
                            source: TypeSource::Generic { base, parameters },
                            ..
                        } = concrete.get()
                        {
                            // Copy/clone before releasing the borrow on `concrete`.
                            let base = *base;
                            let parameters = parameters.clone();
                            let cache_key = concrete.clone();

                            if let Some(cached_result) =
                                cached_constraint_validation_result(&cache_key)
                            {
                                cached_result?;
                                return Ok(concrete);
                            }

                            // Cycle guard: if this (resolution, type) pair is already
                            // being validated on this thread, we have a constraint cycle.
                            // Short-circuit permissively to avoid infinite recursion on
                            // valid recursive BCL constraints.
                            let key = (res, base);
                            let already_visiting =
                                CONSTRAINT_VALIDATION_VISITING.with(|v| v.borrow().contains(&key));
                            if already_visiting {
                                cache_constraint_validation_result(cache_key, Ok(()));
                                return Ok(concrete);
                            }

                            let td = _loader.locate_type(res, base)?;
                            let lookup =
                                GenericLookup::from_arcs(parameters.into(), GenericArgs::EMPTY);
                            let generic_parameters = &td.definition().generic_parameters;

                            // A zero-arity definition has nothing to validate; this occurs on
                            // some BCL canonicalization paths where a parent lookup carries
                            // generic arguments but the resolved method/type itself is non-generic.
                            if lookup.type_generics.len() != generic_parameters.len() {
                                if generic_parameters.is_empty() {
                                    cache_constraint_validation_result(cache_key, Ok(()));
                                    return Ok(concrete);
                                }
                                let err = TypeResolutionError::GenericIndexOutOfBounds {
                                    index: generic_parameters.len(),
                                    length: lookup.type_generics.len(),
                                };
                                cache_constraint_validation_result(cache_key, Err(err.clone()));
                                return Err(err);
                            }

                            // Most generic parameters in BCL shapes are unconstrained. Skip
                            // expensive assignability traversal when there is nothing to check.
                            let has_constraints = generic_parameters.iter().any(|param| {
                                param.special_constraint.reference_type
                                    || param.special_constraint.value_type
                                    || param.special_constraint.has_default_constructor
                                    || !param.type_constraints.is_empty()
                            });
                            if !has_constraints {
                                cache_constraint_validation_result(cache_key, Ok(()));
                                return Ok(concrete);
                            }

                            // Depth guard: if the nesting depth exceeds the limit,
                            // short-circuit permissively to avoid unbounded work on
                            // wide BCL interface hierarchies.
                            let depth = CONSTRAINT_VALIDATION_DEPTH.with(|d| *d.borrow());
                            if depth >= CONSTRAINT_VALIDATION_DEPTH_LIMIT {
                                cache_constraint_validation_result(cache_key, Ok(()));
                                return Ok(concrete);
                            }

                            // Mark in-progress, validate, then always clear the mark.
                            CONSTRAINT_VALIDATION_VISITING.with(|v| v.borrow_mut().insert(key));
                            CONSTRAINT_VALIDATION_DEPTH.with(|d| *d.borrow_mut() += 1);
                            let validate_result = lookup.validate_constraints(
                                td.resolution,
                                _loader,
                                generic_parameters,
                                false,
                            );
                            CONSTRAINT_VALIDATION_DEPTH.with(|d| *d.borrow_mut() -= 1);
                            CONSTRAINT_VALIDATION_VISITING.with(|v| v.borrow_mut().remove(&key));
                            cache_constraint_validation_result(cache_key, validate_result.clone());
                            validate_result?;
                        }
                    }

                    Ok(concrete)
                }
            }
            MethodType::TypeGeneric(i) => {
                if let Some(ty) = self.type_generics.get(i).cloned() {
                    Ok(ty)
                } else {
                    // Some runtime paths surface generic arguments for non-generic receiver
                    // types through method generic context even when metadata uses TypeGeneric.
                    // Mixed canonical forms observed in BCL paths can shift method indices by
                    // type arity and/or one-based offsets, so probe the small set of known
                    // encodings before failing.
                    if let Some(ty) = self.lookup_method_generic_with_fallback_indices(i) {
                        return Ok(ty);
                    }

                    let length = self.type_generics.len();
                    Err(TypeResolutionError::GenericIndexOutOfBounds { index: i, length })
                }
            }
            MethodType::MethodGeneric(i) => {
                if let Some(ty) = self.method_generics.get(i).cloned() {
                    Ok(ty)
                } else {
                    // Some BCL canonicalization paths encode method generic slots using
                    // mixed type+method numbering schemes. Probe common offset variants
                    // before failing hard.
                    if let Some(ty) = self.lookup_method_generic_with_fallback_indices(i) {
                        return Ok(ty);
                    }

                    // Some call paths carry type generic arguments while metadata reports
                    // MethodGeneric slots. Allow a fallback into type_generics for those
                    // mixed canonical forms.
                    let method_arity = self.method_generics.len();
                    let type_candidate_indices = [
                        Some(i),
                        i.checked_sub(method_arity),
                        i.checked_sub(method_arity + 1),
                        i.checked_sub(1),
                    ];
                    for type_index in type_candidate_indices.into_iter().flatten() {
                        if let Some(ty) = self.type_generics.get(type_index).cloned() {
                            return Ok(ty);
                        }
                    }

                    let length = self.method_generics.len();
                    Err(TypeResolutionError::GenericIndexOutOfBounds { index: i, length })
                }
            }
        }
    }

    #[cfg(feature = "generic-constraint-validation")]
    pub fn validate_constraints<T: ResolvedDebug + Clone + Into<MethodType>>(
        &self,
        res: ResolutionS,
        loader: &impl TypeResolver,
        generic_parameters: &[Generic<'static, T>],
        is_method: bool,
    ) -> Result<(), TypeResolutionError> {
        let args = if is_method {
            &self.method_generics
        } else {
            &self.type_generics
        };

        // Zero-arity generic parameter lists require no validation. Keep strict
        // arity checks for all other cases so invalid bindings still fail fast.
        if args.len() != generic_parameters.len() {
            if generic_parameters.is_empty() {
                return Ok(());
            }
            return Err(TypeResolutionError::GenericIndexOutOfBounds {
                index: generic_parameters.len(),
                length: args.len(),
            });
        }

        let comparer = crate::comparer::TypeComparer::new(loader);

        for (arg, param) in args.iter().zip(generic_parameters.iter()) {
            // Special constraints
            if param.special_constraint.reference_type && !arg.is_class(loader) {
                return Err(TypeResolutionError::GenericConstraintViolation(
                    format!(
                        "Type {} must be a reference type to satisfy constraint on {}",
                        arg.show(arg.resolution().definition()),
                        param.name
                    )
                    .into(),
                ));
            }
            if param.special_constraint.value_type
                && (!arg.is_value_type(loader) || arg.is_nullable(loader))
            {
                return Err(TypeResolutionError::GenericConstraintViolation(
                    format!(
                        "Type {} must be a non-nullable value type to satisfy constraint on {}",
                        arg.show(arg.resolution().definition()),
                        param.name
                    )
                    .into(),
                ));
            }
            if param.special_constraint.has_default_constructor
                && !arg.has_default_constructor(loader)
            {
                return Err(TypeResolutionError::GenericConstraintViolation(
                    format!(
                        "Type {} must have a public default constructor to satisfy constraint on {}",
                        arg.show(arg.resolution().definition()),
                        param.name
                    )
                    .into(),
                ));
            }

            // Type constraints
            for constraint in &param.type_constraints {
                let constraint_type =
                    self.make_concrete(res, constraint.constraint_type.clone(), loader)?;
                if !comparer.is_assignable_to(arg, &constraint_type)? {
                    return Err(TypeResolutionError::GenericConstraintViolation(
                        format!(
                            "Type {} must be assignable to {} to satisfy constraint on {}",
                            arg.show(arg.resolution().definition()),
                            constraint_type.show(constraint_type.resolution().definition()),
                            param.name
                        )
                        .into(),
                    ));
                }
            }
        }

        Ok(())
    }
}

// Thread-local visited set used by `make_concrete` to detect and break
// cyclic generic constraint chains
// (`validate_constraints` → `make_concrete` → `validate_constraints` → …).
//
// Each entry is a `(ResolutionS, UserType)` pair representing a
// (resolution, type-handle) whose constraint validation is currently
// in progress on this thread.  Before calling `validate_constraints`
// for a resolved generic type, `make_concrete` checks whether the pair
// is already present; if so it short-circuits without re-entering
// `validate_constraints`.
//
// `CONSTRAINT_VALIDATION_DEPTH` is a secondary guard that caps the total
// nesting depth of constraint validation (across all types on the current
// call stack) so that wide BCL interface hierarchies (e.g. the many
// IEquatable<T>/IComparable<T> chains on primitive types) cannot produce
// an unbounded work explosion even when the per-type cycle guard does not
// fire.  When the depth exceeds the cap we return `Ok(concrete)`
// permissively, consistent with the cycle-guard short-circuit.
#[cfg(feature = "generic-constraint-validation")]
const CONSTRAINT_VALIDATION_DEPTH_LIMIT: usize = 64;
#[cfg(feature = "generic-constraint-validation")]
const CONSTRAINT_VALIDATION_CACHE_LIMIT: usize = 8192;

/// Constraint-validation verdicts, with the epoch they were cached in.
#[cfg(feature = "generic-constraint-validation")]
type ConstraintValidationCache = (
    MetadataEpoch,
    std::collections::HashMap<ConcreteType, Result<(), TypeResolutionError>>,
);

#[cfg(feature = "generic-constraint-validation")]
thread_local! {
    static CONSTRAINT_VALIDATION_VISITING: RefCell<HashSet<(ResolutionS, UserType)>> =
        RefCell::new(HashSet::new());
    static CONSTRAINT_VALIDATION_DEPTH: RefCell<usize> = const { RefCell::new(0) };
    /// Emptied whenever a metadata arena is dropped; see `MAKE_LOOKUP_CACHE`.
    static CONSTRAINT_VALIDATION_CACHE: RefCell<ConstraintValidationCache> =
        RefCell::new((MetadataEpoch::new(), std::collections::HashMap::new()));
}

#[cfg(feature = "generic-constraint-validation")]
fn cached_constraint_validation_result(
    key: &ConcreteType,
) -> Option<Result<(), TypeResolutionError>> {
    CONSTRAINT_VALIDATION_CACHE.with(|cache| {
        let (epoch, cache) = &mut *cache.borrow_mut();
        if epoch.changed() {
            cache.clear();
        }
        cache.get(key).cloned()
    })
}

#[cfg(feature = "generic-constraint-validation")]
fn cache_constraint_validation_result(key: ConcreteType, result: Result<(), TypeResolutionError>) {
    CONSTRAINT_VALIDATION_CACHE.with(|cache| {
        let (epoch, cache) = &mut *cache.borrow_mut();
        if epoch.changed() || cache.len() >= CONSTRAINT_VALIDATION_CACHE_LIMIT {
            cache.clear();
        }
        cache.insert(key, result);
    });
}

/// Regression tests for generic constraint cycle/self-reference behavior.
///
/// These tests target the mutual recursion between `validate_constraints` and
/// `make_concrete` that is triggered under the `generic-constraint-validation`
/// feature when a type parameter's constraint is itself a generic instantiation
/// of a type that has constraints (e.g. `T : ICyclicConstraint<T>`).
///
#[cfg(all(test, feature = "generic-constraint-validation"))]
mod constraint_cycle_tests {
    use super::*;
    use crate::error::TypeResolutionError;
    use crate::resolution::ResolutionS;
    use dotnetdll::prelude::{
        BaseType, MemberType, Module, Resolution, TypeDefinition, TypeIndex, TypeSource, UserType,
    };
    use dotnetdll::resolved::generic::{Constraint, Generic};
    use std::sync::{Arc, Mutex};

    fn one_type_index() -> TypeIndex {
        crate::type_index_from_usize(1)
    }

    fn make_resolution_with_type(type_def: TypeDefinition<'static>) -> (ResolutionS, TypeIndex) {
        let mut resolution = Resolution::new(Module::new("test.dll"));
        let type_index = resolution.push_type_definition(type_def);
        // Primitive source arguments need a concrete, unconstrained class descriptor
        // when assignability walks their inheritance chain.
        resolution.push_type_definition(TypeDefinition::new(None, "ResolvedArgument"));
        (
            crate::resolution::leaked_test_resolution(resolution),
            type_index,
        )
    }

    /// Builds a `TypeDefinition<'static>` representing `ICyclicConstraint<T>` where
    /// the single generic parameter `T` carries a type constraint `ICyclicConstraint<T>`.
    /// This is the minimal structure that triggers infinite recursion in
    /// `validate_constraints` → `make_concrete` → `validate_constraints` …
    fn make_cyclic_type_def() -> TypeDefinition<'static> {
        let mut def = TypeDefinition::new(None, "ICyclicConstraint");
        let mut param: Generic<'static, MemberType> = Generic::new("T");
        // Constraint: T must implement ICyclicConstraint<T> (self-referential).
        param.type_constraints.push(Constraint {
            attributes: vec![],
            custom_modifiers: vec![],
            constraint_type: MemberType::Base(Box::new(BaseType::Type {
                value_kind: None,
                source: TypeSource::Generic {
                    base: UserType::Definition(one_type_index()),
                    parameters: vec![MemberType::TypeGeneric(0)],
                },
            })),
        });
        def.generic_parameters.push(param);
        def
    }

    fn make_cyclic_constraint_params(type_index: TypeIndex) -> Vec<Generic<'static, MemberType>> {
        let mut param: Generic<'static, MemberType> = Generic::new("T");
        param.type_constraints.push(Constraint {
            attributes: vec![],
            custom_modifiers: vec![],
            constraint_type: MemberType::Base(Box::new(BaseType::Type {
                value_kind: None,
                source: TypeSource::Generic {
                    base: UserType::Definition(type_index),
                    parameters: vec![MemberType::TypeGeneric(0)],
                },
            })),
        });

        vec![param]
    }

    /// A mock `TypeResolver` that counts every `locate_type` call and terminates
    /// the recursion by returning `Err` once `max_calls` is exceeded.  This lets
    /// the tests observe unbounded recursion without causing an actual stack overflow.
    struct CountingMockResolver {
        call_count: Arc<Mutex<usize>>,
        max_calls: usize,
        type_index: TypeIndex,
        fallback_type_index: TypeIndex,
    }

    impl TypeResolver for CountingMockResolver {
        fn corlib_type(&self, _name: &str) -> Result<TypeDescription, TypeResolutionError> {
            Err(TypeResolutionError::TypeNotFound(
                "corlib_type not supported in CountingMockResolver".into(),
            ))
        }

        fn locate_type(
            &self,
            res: ResolutionS,
            _handle: UserType,
        ) -> Result<TypeDescription, TypeResolutionError> {
            let mut count = self.call_count.lock().unwrap();
            *count += 1;
            if *count > self.max_calls {
                return Err(TypeResolutionError::TypeNotFound(
                    format!(
                        "locate_type call limit {} exceeded — \
                     unbounded recursion detected in constraint validation",
                        self.max_calls
                    )
                    .into(),
                ));
            }
            drop(count);
            Ok(TypeDescription::new(res, self.type_index))
        }

        fn find_concrete_type(
            &self,
            ty: ConcreteType,
        ) -> Result<TypeDescription, TypeResolutionError> {
            let type_index = if matches!(ty.get(), BaseType::Type { .. }) {
                self.type_index
            } else {
                self.fallback_type_index
            };
            Ok(TypeDescription::new(ty.resolution(), type_index))
        }
    }

    // -------------------------------------------------------------------------
    // Baseline: no constraints on a single generic parameter → Ok(())
    // -------------------------------------------------------------------------

    /// Baseline sanity check: a generic parameter with no type constraints should
    /// pass validation without ever calling `locate_type`.
    #[test]
    fn test_validate_constraints_no_type_constraints_returns_ok() {
        let (res, type_index) = make_resolution_with_type(TypeDefinition::new(None, "SimpleType"));
        let call_count = Arc::new(Mutex::new(0usize));
        let resolver = CountingMockResolver {
            call_count: Arc::clone(&call_count),
            max_calls: 0,
            type_index,
            fallback_type_index: crate::type_index_from_usize(2),
        };

        let arg = ConcreteType::new(res, BaseType::Boolean);
        let lookup = GenericLookup::new(vec![arg]);

        let param: Generic<'static, MemberType> = Generic::new("T");
        let params: Vec<Generic<'static, MemberType>> = vec![param];

        let result = lookup.validate_constraints(res, &resolver, &params, false);

        assert!(
            result.is_ok(),
            "validate_constraints with no constraints must return Ok(()), got {:?}",
            result
        );
        assert_eq!(
            *call_count.lock().unwrap(),
            0,
            "locate_type must not be called when there are no type constraints"
        );
    }

    #[test]
    fn test_validate_constraints_zero_arity_mismatch_is_ignored() {
        let (res, type_index) = make_resolution_with_type(TypeDefinition::new(None, "SimpleType"));
        let call_count = Arc::new(Mutex::new(0usize));
        let resolver = CountingMockResolver {
            call_count: Arc::clone(&call_count),
            max_calls: 0,
            type_index,
            fallback_type_index: crate::type_index_from_usize(2),
        };

        let arg = ConcreteType::new(res, BaseType::Boolean);
        let lookup = GenericLookup::new(vec![arg]);
        let params: Vec<Generic<'static, MemberType>> = vec![];

        let result = lookup.validate_constraints(res, &resolver, &params, false);
        assert!(
            result.is_ok(),
            "zero-arity generic parameter lists should skip validation, got {:?}",
            result
        );
        assert_eq!(
            *call_count.lock().unwrap(),
            0,
            "zero-arity validation skip must not resolve any types"
        );
    }

    #[test]
    fn test_validate_constraints_non_zero_arity_mismatch_errors() {
        let (res, type_index) = make_resolution_with_type(TypeDefinition::new(None, "SimpleType"));
        let call_count = Arc::new(Mutex::new(0usize));
        let resolver = CountingMockResolver {
            call_count: Arc::clone(&call_count),
            max_calls: 0,
            type_index,
            fallback_type_index: crate::type_index_from_usize(2),
        };

        let arg = ConcreteType::new(res, BaseType::Boolean);
        let lookup = GenericLookup::new(vec![arg]);
        let params: Vec<Generic<'static, MemberType>> = vec![Generic::new("T"), Generic::new("U")];

        let result = lookup.validate_constraints(res, &resolver, &params, false);
        assert_eq!(
            result,
            Err(TypeResolutionError::GenericIndexOutOfBounds {
                index: 2,
                length: 1,
            })
        );
        assert_eq!(
            *call_count.lock().unwrap(),
            0,
            "arity mismatch should fail before any type-resolution work"
        );
    }

    // -------------------------------------------------------------------------
    // Self-reference via TypeGeneric — does NOT trigger recursion
    // -------------------------------------------------------------------------

    /// A direct `TypeGeneric(0)` constraint on param 0 resolves immediately in
    /// `make_concrete` (returns `type_generics[0]` without entering the
    /// `TypeSource::Generic` branch).  `locate_type` must never be called.
    #[test]
    fn test_direct_type_generic_self_reference_does_not_recurse() {
        let (res, type_index) = make_resolution_with_type(TypeDefinition::new(None, "FlatType"));
        let call_count = Arc::new(Mutex::new(0usize));
        let resolver = CountingMockResolver {
            call_count: Arc::clone(&call_count),
            max_calls: 1,
            type_index,
            fallback_type_index: crate::type_index_from_usize(2),
        };

        let arg = ConcreteType::new(res, BaseType::Boolean);
        let lookup = GenericLookup::new(vec![arg]);

        // Constraint: T must implement T itself (TypeGeneric(0) — direct self-reference).
        let mut param: Generic<'static, MemberType> = Generic::new("T");
        param.type_constraints.push(Constraint {
            attributes: vec![],
            custom_modifiers: vec![],
            constraint_type: MemberType::TypeGeneric(0),
        });
        let params: Vec<Generic<'static, MemberType>> = vec![param];

        let result = lookup.validate_constraints(res, &resolver, &params, false);

        assert!(
            result.is_ok(),
            "a direct self constraint accepts its own argument, got {result:?}"
        );

        assert_eq!(
            *call_count.lock().unwrap(),
            0,
            "locate_type must not be called for a direct TypeGeneric constraint; \
             make_concrete resolves TypeGeneric immediately from type_generics[]"
        );
    }

    // -------------------------------------------------------------------------
    // Cyclic constraint via TypeSource::Generic — triggers unbounded recursion
    // -------------------------------------------------------------------------

    /// The recursive interface constraint is finite to validate, then Boolean is rejected because
    /// it does not implement that interface. A low resolver limit makes runaway recursion fail
    /// with a different error instead of passing as a generic-constraint mismatch.
    #[test]
    fn test_cyclic_generic_constraint_rejects_incompatible_argument_and_terminates() {
        let (res, type_index) = make_resolution_with_type(make_cyclic_type_def());
        let call_count = Arc::new(Mutex::new(0usize));
        let max_calls = 5usize;
        let resolver = CountingMockResolver {
            call_count: Arc::clone(&call_count),
            max_calls,
            type_index,
            fallback_type_index: crate::type_index_from_usize(2),
        };

        let arg = ConcreteType::new(res, BaseType::Boolean);
        let lookup = GenericLookup::new(vec![arg]);

        // Outer param T with constraint ICyclicConstraint<T> — creates the cycle.
        let params = make_cyclic_constraint_params(type_index);

        let result = lookup.validate_constraints(res, &resolver, &params, false);

        assert!(
            matches!(
                &result,
                Err(TypeResolutionError::GenericConstraintViolation(_))
            ),
            "an incompatible argument must produce a generic constraint violation, got {result:?}"
        );
    }

    #[test]
    fn test_non_cyclic_constraint_violations_still_error() {
        let (res, type_index) = make_resolution_with_type(TypeDefinition::new(None, "RefTypeOnly"));
        let call_count = Arc::new(Mutex::new(0usize));
        let resolver = CountingMockResolver {
            call_count: Arc::clone(&call_count),
            max_calls: 1,
            type_index,
            fallback_type_index: crate::type_index_from_usize(2),
        };

        // bool is a value type; it should fail a reference-type constraint.
        let arg = ConcreteType::new(res, BaseType::Boolean);
        let lookup = GenericLookup::new(vec![arg]);

        let mut param: Generic<'static, MemberType> = Generic::new("T");
        param.special_constraint.reference_type = true;
        let params: Vec<Generic<'static, MemberType>> = vec![param];

        let result = lookup.validate_constraints(res, &resolver, &params, false);
        assert!(
            matches!(
                result,
                Err(TypeResolutionError::GenericConstraintViolation(_))
            ),
            "non-cyclic constraint violations must still return GenericConstraintViolation, got {:?}",
            result
        );
        assert_eq!(
            *call_count.lock().unwrap(),
            0,
            "special-constraint validation should not require locate_type calls"
        );
    }
}

impl Debug for GenericLookup {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        struct GenericIndexFormatter(char, usize);
        impl Debug for GenericIndexFormatter {
            fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
                write!(f, "{}{}", self.0, self.1)
            }
        }

        f.debug_map()
            .entries(
                self.type_generics
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (GenericIndexFormatter('T', i), t)),
            )
            .entries(
                self.method_generics
                    .iter()
                    .enumerate()
                    .map(|(i, t)| (GenericIndexFormatter('M', i), t)),
            )
            .finish()
    }
}

#[cfg(test)]
mod generic_lookup_arg_tests {
    use super::*;

    fn sample_type() -> ConcreteType {
        ConcreteType::new(ResolutionS::NULL, BaseType::Int32)
    }

    fn sample_method_type() -> ConcreteType {
        ConcreteType::new(ResolutionS::NULL, BaseType::UInt32)
    }

    #[test]
    fn type_arg_returns_requested_slot() {
        let ty = sample_type();
        let lookup = GenericLookup::from_arcs(vec![ty.clone()].into(), GenericArgs::EMPTY);

        assert_eq!(lookup.type_arg(0), Ok(&ty));
        assert_eq!(lookup.cloned_type_arg(0), Ok(ty));
    }

    #[test]
    fn method_arg_returns_requested_slot() {
        let ty = sample_method_type();
        let lookup = GenericLookup::from_arcs(GenericArgs::EMPTY, vec![ty.clone()].into());

        assert_eq!(lookup.method_arg(0), Ok(&ty));
        assert_eq!(lookup.cloned_method_arg(0), Ok(ty));
    }

    fn lookup_hash(lookup: &GenericLookup) -> u64 {
        let mut hasher = DefaultHasher::new();
        lookup.hash(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn setters_recompute_the_memoized_hash() {
        let type_generic = sample_type();
        let method_generic = sample_method_type();
        let expected = GenericLookup::from_arcs(
            vec![type_generic.clone()].into(),
            vec![method_generic.clone()].into(),
        );

        let mut lookup = GenericLookup::default();
        lookup.set_type_generics(vec![type_generic].into());
        lookup.set_method_generics(vec![method_generic].into());

        assert_eq!(lookup, expected);
        assert_eq!(lookup_hash(&lookup), lookup_hash(&expected));
    }

    #[test]
    fn structural_equality_checks_both_argument_slices_despite_hash_collisions() {
        let mut type_only = GenericLookup::new(vec![sample_type()]);
        let mut method_only =
            GenericLookup::from_arcs(GenericArgs::EMPTY, vec![sample_type()].into());
        let different_type = GenericLookup::new(vec![sample_method_type()]);
        type_only.hash = different_type.hash;
        method_only.hash = different_type.hash;

        assert_ne!(type_only, different_type);
        assert_ne!(type_only, method_only);
        assert_eq!(lookup_hash(&type_only), lookup_hash(&method_only));
    }

    #[test]
    fn bounded_accessors_return_generic_index_out_of_bounds() {
        let lookup = GenericLookup::default();

        assert_eq!(
            lookup.type_arg(0),
            Err(TypeResolutionError::GenericIndexOutOfBounds {
                index: 0,
                length: 0,
            })
        );
        assert_eq!(
            lookup.method_arg(1),
            Err(TypeResolutionError::GenericIndexOutOfBounds {
                index: 1,
                length: 0,
            })
        );
    }
}

#[cfg(test)]
mod concrete_type_identity_tests {
    use super::*;
    use dotnetdll::prelude::{TypeIndex, ValueKind};

    fn type_with_value_kind(value_kind: Option<ValueKind>) -> ConcreteType {
        ConcreteType::new(
            ResolutionS::NULL,
            BaseType::Type {
                source: TypeSource::User(UserType::Definition(crate::type_index_from_usize(0))),
                value_kind,
            },
        )
    }

    fn concrete_type_hash(ty: &ConcreteType) -> u64 {
        let mut hasher = DefaultHasher::new();
        ty.hash(&mut hasher);
        hasher.finish()
    }

    /// Builds a leaked resolution holding `type_names` and returns it with the index of the last
    /// name pushed.
    fn leaked_resolution(
        module: &'static str,
        type_names: &[&'static str],
    ) -> (ResolutionS, TypeIndex) {
        use dotnetdll::prelude::{Module, TypeDefinition};

        let mut resolution = Resolution::new(Module::new(module));
        let mut last = None;
        for name in type_names {
            last = Some(resolution.push_type_definition(TypeDefinition::new(None, *name)));
        }
        (
            crate::resolution::leaked_test_resolution(resolution),
            last.expect("type_names is not empty"),
        )
    }

    #[test]
    fn debug_formats_nested_types_against_their_own_resolution() {
        // `Inner` sits past the end of the enclosing module's type table, so formatting it
        // against the enclosing resolution would index out of bounds.
        let (outer_res, _) = leaked_resolution("outer.dll", &["Outer"]);
        let (inner_res, inner_index) = leaked_resolution("inner.dll", &["Pad0", "Pad1", "Inner"]);
        let inner = ConcreteType::new(
            inner_res,
            BaseType::Type {
                source: TypeSource::User(UserType::Definition(inner_index)),
                value_kind: None,
            },
        );
        let vector = ConcreteType::new(outer_res, BaseType::Vector(vec![], inner));

        let shown = format!("{vector:?}");
        assert!(shown.contains("Inner"), "{shown}");
    }

    #[test]
    fn value_kind_does_not_affect_identity_or_hashing() {
        let unspecified = type_with_value_kind(None);
        let class = type_with_value_kind(Some(ValueKind::Class));
        let value_type = type_with_value_kind(Some(ValueKind::ValueType));

        assert_eq!(unspecified, class);
        assert_eq!(unspecified, value_type);
        assert_eq!(concrete_type_hash(&unspecified), concrete_type_hash(&class));
        assert_eq!(
            concrete_type_hash(&unspecified),
            concrete_type_hash(&value_type)
        );
    }
}
