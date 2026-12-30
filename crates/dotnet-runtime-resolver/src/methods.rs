use crate::{
    ArrayAccessorTarget, FieldTokenCacheEntry, FieldTokenCacheKey, MethodTokenCacheEntry,
    MethodTokenCacheKey, MethodTokenTarget, ResolverExecutionContext, ResolverService,
    StaticConstrainedCacheKey, StaticConstrainedCallKind,
};
use dotnet_types::{
    TypeDescription, WellKnown,
    error::TypeResolutionError,
    generics::{ConcreteType, GenericLookup, member_to_method_type},
    members::{FieldDescription, MethodDescription},
    resolution::ResolutionS,
};
use dotnetdll::prelude::*;
use std::{
    collections::{HashSet, VecDeque, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    sync::Arc,
};

impl<C, L> ResolverService<C, L>
where
    C: crate::ResolverCacheAdapter,
    L: crate::ResolverLayoutAdapter,
{
    #[inline]
    fn is_delegate_type_in_hierarchy(&self, this_type: &TypeDescription) -> bool {
        self.loader.ancestors(*this_type).any(|(parent, _)| {
            let raw_type_name = parent.type_name();
            let type_name = self.loader.canonical_type_name(&raw_type_name);
            type_name == "System.Delegate" || type_name == "System.MulticastDelegate"
        })
    }

    #[inline]
    pub fn is_intrinsic_cached(&self, method: MethodDescription) -> bool {
        self.caches.is_intrinsic(&method, self.loader())
    }

    #[inline]
    pub fn is_intrinsic_field_cached(&self, field: FieldDescription) -> bool {
        if let Some(cached) = self.caches.get_intrinsic_field_cached(&field) {
            return cached;
        }

        let result = self.caches.compute_is_intrinsic_field(field, self.loader());
        self.caches.set_intrinsic_field_cached(field, result);
        result
    }

    /// Resolves a method token to its metadata method and the lookup the callee runs under, or to
    /// the array accessor it names.
    ///
    /// Successful results are cached per `(resolution, token, caller lookup)`; see
    /// [`MethodTokenCacheKey`]. Errors are not cached, as a failed lookup can succeed after a
    /// later assembly load. Debug builds resolve again on every hit and assert that the results
    /// match.
    pub fn find_generic_method<Ctx: ResolverExecutionContext>(
        &self,
        source: &MethodSource,
        ctx: &Ctx,
    ) -> Result<MethodTokenTarget, TypeResolutionError> {
        let (base, instantiation) = match source {
            MethodSource::User(u) => (*u, None),
            MethodSource::Generic(g) => (g.base, Some(g.parameters.as_slice())),
        };
        let key = MethodTokenCacheKey {
            resolution: *ctx.resolution(),
            base,
            instantiation_hash: instantiation.map(instantiation_hash),
            caller: ctx.generics().clone(),
        };

        match self.caches.get_method_token_cached(&key) {
            Some(entry) if entry.instantiation.as_deref() == instantiation => {
                #[cfg(debug_assertions)]
                {
                    let uncached = self.find_generic_method_uncached(source, ctx)?;
                    assert_eq!(
                        entry.target, uncached,
                        "method token cache disagreed with resolver for {key:?}"
                    );
                }
                Ok(entry.target)
            }
            // Two instantiations whose hashes collide share a key. The first one keeps the
            // entry and the other resolves every time.
            Some(_) => self.find_generic_method_uncached(source, ctx),
            None => {
                let target = self.find_generic_method_uncached(source, ctx)?;
                self.caches.set_method_token_cached(
                    key,
                    MethodTokenCacheEntry {
                        instantiation: instantiation.map(Arc::from),
                        target: target.clone(),
                    },
                );
                Ok(target)
            }
        }
    }

    fn find_generic_method_uncached<Ctx: ResolverExecutionContext>(
        &self,
        source: &MethodSource,
        ctx: &Ctx,
    ) -> Result<MethodTokenTarget, TypeResolutionError> {
        tracing::debug!(
            "find_generic_method: source={:?}, ctx.generics={:?}",
            source,
            ctx.generics()
        );
        let mut new_lookup = ctx.generics().clone();

        let method = match source {
            MethodSource::User(u) => {
                let m = *u;
                tracing::debug!("find_generic_method: User method={:?}", m);
                // Without a MethodSpec the callee has no method generics of its own; the caller's
                // must not leak into the callee's lookup (intrinsics read them as the callee's).
                new_lookup.set_method_generics(Default::default());
                m
            }
            MethodSource::Generic(g) => {
                let params: Vec<_> = g
                    .parameters
                    .iter()
                    .map(|t| self.make_concrete(*ctx.resolution(), ctx.generics(), t))
                    .collect::<Result<Vec<_>, _>>()?;
                new_lookup.set_method_generics(params.into());
                g.base
            }
        };

        let mut parent_type = None;
        if let UserMethod::Reference(r) = method
            && let MethodReferenceParent::Type(t) = &ctx.resolution()[r].parent
        {
            tracing::debug!("find_generic_method: parent_type={:?}", t);
            let parent = self.make_concrete(*ctx.resolution(), ctx.generics(), t)?;
            tracing::debug!("find_generic_method: parent_type concrete={:?}", parent);
            if matches!(source, MethodSource::User(_))
                && let Some(accessor) = self.array_accessor(*ctx.resolution(), r, &parent)?
            {
                return Ok(MethodTokenTarget::ArrayAccessor(accessor));
            }
            // Use make_lookup() which goes through the thread-local LRU cache.
            let parent_lookup = parent.make_lookup();
            let parent_arity = self
                .loader
                .find_concrete_type(parent.clone())?
                .definition()
                .generic_parameters
                .len();
            if parent_arity == 0 {
                new_lookup.set_type_generics(Default::default());
            } else if !parent_lookup.type_generics.is_empty() {
                new_lookup.set_type_generics(parent_lookup.type_generics);
            }
            parent_type = Some(parent);
        }

        let method_desc =
            self.locate_method(*ctx.resolution(), method, &new_lookup, parent_type)?;

        // A MethodDef token names its declaring type directly, so there is no parent type
        // reference to take type generics from. A callee on a non-generic type has none of its
        // own; the caller's must not stay behind in the lookup the callee runs under.
        if matches!(method, UserMethod::Definition(_))
            && method_desc
                .parent
                .definition()
                .generic_parameters
                .is_empty()
        {
            new_lookup.set_type_generics(Default::default());
        }

        #[cfg(feature = "generic-constraint-validation")]
        {
            if !method_desc.method().generic_parameters.is_empty() {
                new_lookup.validate_constraints(
                    method_desc.resolution(),
                    self.loader(),
                    &method_desc.method().generic_parameters,
                    true,
                )?;
            }
        }

        Ok(MethodTokenTarget::Method(method_desc, new_lookup))
    }

    /// The accessor `reference` names if its parent `array` is an array type, with the element type
    /// normalized.
    fn array_accessor(
        &self,
        resolution: ResolutionS,
        reference: MethodRefIndex,
        array: &ConcreteType,
    ) -> Result<Option<ArrayAccessorTarget>, TypeResolutionError> {
        if array.as_array().is_none() {
            return Ok(None);
        }
        let definition = resolution.definition();
        let signature = definition.method_ref_signature(reference).map_err(|e| {
            TypeResolutionError::MethodNotFound(
                format!("failed to decode method ref signature: {e}").into(),
            )
        })?;
        let Some(target) =
            ArrayAccessorTarget::classify(&definition[reference].name, signature, array)
        else {
            return Ok(None);
        };
        Ok(Some(ArrayAccessorTarget {
            element: self.normalize_type(target.element)?,
            ..target
        }))
    }

    /// The declaration to compare candidates in `this_type` against, for a dispatch that allows
    /// variance.
    ///
    /// When `this_type` implements the declaring interface, the declaration is rebound to the
    /// instantiation `this_type` implements it with, unless that is the instantiation the call
    /// names. `Reader<T> : ISource<bool>` called through `ISource<bool>` therefore keeps `bool`
    /// although the receiver's own argument is another type, and `List<PropertyInfo>` called
    /// through `ICollection<MemberInfo>` is searched as `ICollection<PropertyInfo>`.
    ///
    /// A type that does not list the interface (a base class whose method a derived class uses
    /// as the implementation, or the interface itself) keeps the older rule of
    /// [`Self::method_for_lookup`].
    fn interface_method_for_lookup(
        &self,
        this_type: TypeDescription,
        method: &MethodDescription,
        generics: &GenericLookup,
    ) -> Result<MethodDescription, TypeResolutionError> {
        let declared = &method.parent_generics.type_generics;
        let mut implemented = None;
        for (_, interface_source) in &this_type.definition().implements {
            let interface_type = generics.make_concrete(
                this_type.resolution,
                member_to_method_type(interface_source),
                self.loader(),
            )?;
            if self.loader.find_concrete_type(interface_type.clone())? != method.parent {
                continue;
            }
            let arguments = interface_type.make_lookup().type_generics;
            if arguments == *declared {
                let mut exact = method.clone();
                exact
                    .parent_generics
                    .set_method_generics(generics.method_generics.clone());
                return Ok(exact);
            }
            implemented.get_or_insert(arguments);
        }
        let Some(implemented) = implemented else {
            return Ok(self.method_for_lookup(method, generics, true));
        };
        let mut rebound = method.clone();
        rebound.parent_generics.set_type_generics(implemented);
        rebound
            .parent_generics
            .set_method_generics(generics.method_generics.clone());
        Ok(rebound)
    }

    fn method_for_lookup(
        &self,
        method: &MethodDescription,
        generics: &GenericLookup,
        allow_variance: bool,
    ) -> MethodDescription {
        let mut method_for_lookup = method.clone();
        if allow_variance
            && method_for_lookup.parent_generics.type_generics.len() == generics.type_generics.len()
            && method_for_lookup.parent_generics.type_generics != generics.type_generics
        {
            method_for_lookup
                .parent_generics
                .set_type_generics(generics.type_generics.clone());
        }
        method_for_lookup
            .parent_generics
            .set_method_generics(generics.method_generics.clone());
        method_for_lookup
    }

    #[allow(
        clippy::mutable_key_type,
        reason = "ConcreteType reaches Arc<MetadataArena> which has Mutex fields, but \
                  its Hash/Eq never inspect arena state; ResolutionS identifies metadata \
                  by pointer. Copy-id interning would close this lint but is deferred to \
                  preserve descriptor-owned arena lifetimes."
    )]
    fn find_override_implementation(
        &self,
        this_type: TypeDescription,
        method: &MethodDescription,
        generics: &GenericLookup,
        allow_variance: bool,
    ) -> Result<Option<MethodDescription>, TypeResolutionError> {
        let def = this_type.definition();
        if def.overrides.is_empty() {
            return Ok(None);
        }

        let method_for_lookup = if allow_variance {
            self.interface_method_for_lookup(this_type, method, generics)?
        } else {
            self.method_for_lookup(method, generics, false)
        };

        let cache_key = (this_type, generics.clone());
        let overrides = if let Some(map) = self.caches.get_overrides_cached(&cache_key) {
            map
        } else {
            let mut map = std::collections::HashMap::new();
            for ovr in def.overrides.iter() {
                let decl = self.loader.locate_method(
                    this_type.resolution,
                    ovr.declaration,
                    generics,
                    None,
                )?;
                let impl_m = self.loader.locate_method(
                    this_type.resolution,
                    ovr.implementation,
                    generics,
                    Some(this_type.into()),
                )?;
                map.insert(decl, impl_m);
            }
            let arc_map = Arc::new(map);
            self.caches.set_overrides_cached(cache_key, arc_map.clone());
            arc_map
        };

        if let Some(impl_m) = overrides
            .get(method)
            .or_else(|| overrides.get(&method_for_lookup))
        {
            return Ok(Some(impl_m.clone()));
        }

        // Bridge declaration identity across facade/CoreLib duplicates where
        // `MethodDescription` equality can miss due differing parent/resolution
        // identities despite equivalent canonical type + signature.
        for (decl, impl_m) in overrides.iter() {
            let decl_parent_name = decl.parent.type_name();
            let method_parent_name = method.parent.type_name();
            let canonical_decl = self.loader.canonical_type_name(&decl_parent_name);
            let canonical_method = self.loader.canonical_type_name(&method_parent_name);
            if canonical_decl != canonical_method || decl.method().name != method.method().name {
                continue;
            }

            let comparer = self.loader.comparer();
            let signatures_match = if allow_variance {
                comparer.signatures_compatible_with_variance(
                    &method_for_lookup.resolution(),
                    method_for_lookup.signature(),
                    Some(&method_for_lookup.parent_generics),
                    &decl.resolution(),
                    decl.signature(),
                    Some(&decl.parent_generics),
                )?
            } else {
                comparer.signatures_equal(
                    &method_for_lookup.resolution(),
                    method_for_lookup.signature(),
                    Some(&method_for_lookup.parent_generics),
                    &decl.resolution(),
                    decl.signature(),
                    Some(&decl.parent_generics),
                )
            };
            if signatures_match {
                return Ok(Some(impl_m.clone()));
            }
        }

        Ok(None)
    }

    #[allow(
        clippy::mutable_key_type,
        reason = "ConcreteType reaches Arc<MetadataArena> which has Mutex fields, but \
                  its Hash/Eq never inspect arena state; ResolutionS identifies metadata \
                  by pointer. Copy-id interning would close this lint but is deferred to \
                  preserve descriptor-owned arena lifetimes."
    )]
    fn enqueue_interface_type(
        &self,
        interface_source: &TypeSource<MemberType>,
        resolution: ResolutionS,
        lookup: &GenericLookup,
        seen: &mut HashSet<ConcreteType>,
        queue: &mut VecDeque<ConcreteType>,
    ) -> Result<(), TypeResolutionError> {
        let interface_type = lookup.make_concrete(
            resolution,
            member_to_method_type(interface_source),
            self.loader(),
        )?;
        if seen.insert(interface_type.clone()) {
            queue.push_back(interface_type);
        }
        Ok(())
    }

    #[allow(
        clippy::mutable_key_type,
        reason = "ConcreteType reaches Arc<MetadataArena> which has Mutex fields, but \
                  its Hash/Eq never inspect arena state; ResolutionS identifies metadata \
                  by pointer. Copy-id interning would close this lint but is deferred to \
                  preserve descriptor-owned arena lifetimes."
    )]
    fn find_interface_override_for_receiver(
        &self,
        receiver_type: TypeDescription,
        receiver_lookup: &GenericLookup,
        base_method: &MethodDescription,
        dispatch_generics: &GenericLookup,
    ) -> Result<Option<MethodDescription>, TypeResolutionError> {
        let mut queue = VecDeque::new();
        let mut seen = HashSet::new();

        for (_, interface_source) in &receiver_type.definition().implements {
            self.enqueue_interface_type(
                interface_source,
                receiver_type.resolution,
                receiver_lookup,
                &mut seen,
                &mut queue,
            )?;
        }

        while let Some(interface_type) = queue.pop_front() {
            let interface_desc = self.loader.find_concrete_type(interface_type.clone())?;
            let mut interface_lookup = interface_type.make_lookup();
            interface_lookup.set_method_generics(dispatch_generics.method_generics.clone());

            if let Some(interface_method) = self.find_override_implementation(
                interface_desc,
                base_method,
                &interface_lookup,
                true,
            )? {
                // Continue searching for derived-interface overrides; if none exist,
                // the caller will fall back to the base interface body.
                if interface_method != *base_method {
                    return Ok(Some(interface_method));
                }
            }

            for (_, inherited_source) in &interface_desc.definition().implements {
                self.enqueue_interface_type(
                    inherited_source,
                    interface_desc.resolution,
                    &interface_lookup,
                    &mut seen,
                    &mut queue,
                )?;
            }
        }

        Ok(None)
    }

    pub fn resolve_virtual_method<Ctx: ResolverExecutionContext>(
        &self,
        base_method: MethodDescription,
        this_type: TypeDescription,
        generics: &GenericLookup,
        _ctx: &Ctx,
    ) -> Result<MethodDescription, TypeResolutionError> {
        // `callvirt` is used for both virtual and non-virtual instance calls.
        // For non-virtual members, dispatch target is the referenced method itself.
        // Nothing is cached for them: the only VMT lookup below is reached only for
        // virtual members, so an entry keyed by a non-virtual method would never be read.
        if !base_method.method().virtual_member {
            return Ok(base_method);
        }

        // Strip method generics that exceed the base method's declared arity.
        // Callers in generic contexts (e.g. a callvirt inside a generic method) pass
        // the full calling-context lookup, which may contain spurious method generics
        // unrelated to the dispatched method. These extra generics corrupt override map
        // keys and VMT cache lookups, causing MethodNotFound for valid overrides.
        let method_generic_arity = base_method.method().generic_parameters.len();
        let trimmed_generics;
        let generics = if generics.method_generics.len() > method_generic_arity {
            trimmed_generics = GenericLookup::from_arcs(
                generics.type_generics.clone(),
                generics.method_generics[..method_generic_arity].into(),
            );
            &trimmed_generics
        } else {
            generics
        };

        if let Some(cached) = self
            .caches
            .get_vmt_cached(&base_method, &this_type, generics)
        {
            return Ok(cached);
        }
        let _profile = dotnet_profiler::activity(
            dotnet_profiler::Activity::VmtResolve,
            dotnet_profiler::Detail::NONE,
        );

        let is_interface = matches!(base_method.parent.definition().flags.kind, Kind::Interface);

        if is_interface
            && let Some(array_helper_method) =
                self.try_resolve_array_generic_interface_method(&base_method, &this_type, generics)?
        {
            self.caches.record_vmt_key_clones(3);
            self.caches.set_vmt_cached(
                base_method.clone(),
                this_type,
                generics.clone(),
                array_helper_method.clone(),
            );
            return Ok(array_helper_method);
        }

        // Delegate Invoke/BeginInvoke/EndInvoke methods are runtime-synthesized and have no
        // concrete virtual override entries in metadata tables.
        let method_name = &*base_method.method().name;
        // Order matters under lazy method-body decoding: the cheap name/type predicates are checked
        // first so `body()` (which decodes IL on first access) only fires for delegate-named methods
        // on delegate types, not on every virtual-method resolution.
        if matches!(method_name, "Invoke" | "BeginInvoke" | "EndInvoke")
            && self.is_delegate_type_in_hierarchy(&this_type)
            && base_method.body().is_none()
        {
            self.caches.record_vmt_key_clones(3);
            self.caches.set_vmt_cached(
                base_method.clone(),
                this_type,
                generics.clone(),
                base_method.clone(),
            );
            return Ok(base_method);
        }

        // Standard virtual method resolution: search ancestors.
        //
        // Each ancestor must be searched with the type-generic lookup that is valid
        // for that ancestor itself. Reusing the receiver lookup unchanged across the
        // whole chain is incorrect for inherited generic bases (e.g.
        // GroupByIterator<TSource,TKey> : Iterator<IGrouping<TKey,TSource>>), and can
        // cause fields on the base to be read with the wrong runtime type.
        let ancestors: Vec<_> = self.loader.ancestors(this_type).collect();
        let mut ancestor_lookup = generics.clone();

        for (index, (parent, extends_generics)) in ancestors.iter().enumerate() {
            if let Some(this_method) = self.find_and_cache_method(
                *parent,
                base_method.clone(),
                &ancestor_lookup,
                is_interface,
            )? {
                self.caches.record_vmt_key_clones(3);
                self.caches.set_vmt_cached(
                    base_method.clone(),
                    this_type,
                    generics.clone(),
                    this_method.clone(),
                );
                return Ok(this_method);
            }

            if is_interface
                && let Some(interface_method) = self.find_interface_override_for_receiver(
                    *parent,
                    &ancestor_lookup,
                    &base_method,
                    generics,
                )?
            {
                self.caches.record_vmt_key_clones(3);
                self.caches.set_vmt_cached(
                    base_method.clone(),
                    this_type,
                    generics.clone(),
                    interface_method.clone(),
                );
                return Ok(interface_method);
            }

            if index + 1 < ancestors.len() {
                let next_type_generics = extends_generics
                    .iter()
                    .map(|t| self.make_concrete(parent.resolution, &ancestor_lookup, *t))
                    .collect::<Result<Vec<_>, _>>()?;
                ancestor_lookup = GenericLookup::from_arcs(
                    next_type_generics.into(),
                    generics.method_generics.clone(),
                );
            }
        }

        if is_interface && base_method.body().is_some() {
            self.caches.record_vmt_key_clones(3);
            self.caches.set_vmt_cached(
                base_method.clone(),
                this_type,
                generics.clone(),
                base_method.clone(),
            );
            return Ok(base_method);
        }

        Err(TypeResolutionError::MethodNotFound(
            format!(
                "could not find virtual method implementation of {:?} in {:?} with generics {:?}",
                base_method, this_type, generics
            )
            .into(),
        ))
    }

    fn try_resolve_array_generic_interface_method(
        &self,
        base_method: &MethodDescription,
        this_type: &TypeDescription,
        generics: &GenericLookup,
    ) -> Result<Option<MethodDescription>, TypeResolutionError> {
        let this_type_name = this_type.type_name();
        if self.loader.canonical_type_name(&this_type_name) != "System.Array" {
            return Ok(None);
        }

        let parent_name = base_method.parent.type_name();
        let canonical_parent = self.loader.canonical_type_name(&parent_name);
        let supported = matches!(
            canonical_parent,
            "System.Collections.Generic.IEnumerable`1"
                | "System.Collections.Generic.ICollection`1"
                | "System.Collections.Generic.IList`1"
                | "System.Collections.Generic.IReadOnlyCollection`1"
                | "System.Collections.Generic.IReadOnlyList`1"
        );
        if !supported {
            return Ok(None);
        }

        let Some(element_type) = base_method.parent_generics.type_generics.first().cloned() else {
            return Ok(None);
        };

        let mut signature_lookup = base_method.parent_generics.clone();
        signature_lookup.set_method_generics(generics.method_generics.clone());

        let helper_generics = GenericLookup::from_arcs(vec![element_type].into(), vec![].into());

        let helper_type = self.loader.corlib_wkt(WellKnown::SupportSZArrayHelper1)?;

        self.loader.find_method_in_type_internal(
            helper_type,
            &base_method.method().name,
            base_method.signature(),
            base_method.resolution(),
            Some(&signature_lookup),
            Some(&helper_generics),
            true,
        )
    }

    fn find_and_cache_method(
        &self,
        this_type: TypeDescription,
        method: MethodDescription,
        generics: &GenericLookup,
        allow_variance: bool,
    ) -> Result<Option<MethodDescription>, TypeResolutionError> {
        // Interface dispatch can arrive with a declaration-side generic instantiation that
        // differs from the concrete receiver's instantiation (e.g. metadata-side
        // ICollection<MemberInfo>::CopyTo against a runtime List<PropertyInfo> receiver).
        // Keep using declaration generics by default, but when arity matches and receiver
        // generics are more concrete, rebind signature-side lookup to the receiver to avoid
        // false MethodNotFound on valid implementations.
        let method_for_lookup = if allow_variance {
            self.interface_method_for_lookup(this_type, &method, generics)?
        } else {
            self.method_for_lookup(&method, generics, false)
        };

        if let Some(impl_m) =
            self.find_override_implementation(this_type, &method, generics, allow_variance)?
        {
            self.caches.record_vmt_key_clones(3);
            self.caches
                .set_vmt_cached(method.clone(), this_type, generics.clone(), impl_m.clone());
            return Ok(Some(impl_m));
        }

        // Signature-side generics must follow the base declaration's declaring type
        // (e.g., Iterator<T>), while candidate-side generics follow the current
        // runtime type being searched (e.g., IteratorSelectIterator<TSource,TResult>).
        let signature_lookup = method_for_lookup.parent_generics.clone();

        let is_public_implicit_impl = |candidate: &MethodDescription| {
            candidate.method().accessibility == MemberAccessibility::Access(Accessibility::Public)
        };

        // Exact signature matches are preferred for implicit interface implementation.
        // This preserves the expected precedence where exact public implementations beat DIM.
        if let Some(this_method) = self.loader.find_method_in_type_internal(
            this_type,
            &method.method().name,
            method.signature(),
            method.resolution(),
            Some(&signature_lookup),
            Some(generics),
            false,
        )? {
            if allow_variance && !is_public_implicit_impl(&this_method) {
                return Ok(None);
            }

            self.caches.record_vmt_key_clones(3);
            self.caches
                .set_vmt_cached(method, this_type, generics.clone(), this_method.clone());
            return Ok(Some(this_method));
        }

        // If the interface declaration provides a default body (DIM), do not let
        // variance-only public wrappers shadow it. Those wrappers can recursively
        // delegate back to the interface callvirt (EF `EntityType.FindNavigation`).
        // Explicit MethodImpl mappings above remain authoritative.
        if allow_variance && method.body().is_some() {
            return Ok(None);
        }

        if allow_variance
            && let Some(this_method) = self.loader.find_method_in_type_internal(
                this_type,
                &method.method().name,
                method.signature(),
                method.resolution(),
                Some(&signature_lookup),
                Some(generics),
                true,
            )?
        {
            if !is_public_implicit_impl(&this_method) {
                return Ok(None);
            }

            self.caches.record_vmt_key_clones(3);
            self.caches
                .set_vmt_cached(method, this_type, generics.clone(), this_method.clone());
            return Ok(Some(this_method));
        }

        Ok(None)
    }

    /// Resolves a static constrained target without involving the VMT. The only cacheable result
    /// is the exact metadata method selected for the closed constraint/source pair; the caller
    /// keeps constructing its live dispatch lookup and all receiver-dependent dispatch remains in
    /// [`Self::resolve_virtual_method`].
    pub fn resolve_static_constrained_method(
        &self,
        constraint: ConcreteType,
        base_method: MethodDescription,
        source_lookup: &GenericLookup,
    ) -> Result<MethodDescription, TypeResolutionError> {
        let key = StaticConstrainedCacheKey {
            kind: StaticConstrainedCallKind::Call,
            constraint,
            base_method,
            source_lookup: source_lookup.clone(),
        };

        if !static_constrained_cache_enabled() {
            return self.resolve_static_constrained_method_uncached(&key);
        }

        // Constructing the key moves the concrete constraint and base method; only the live
        // source lookup is cloned into its owned structural key.
        self.caches.record_static_constrained_key_clones(1);
        if let Some(method) = self.caches.get_static_constrained_cached(&key) {
            if static_constrained_shadow_enabled() {
                let uncached = self.resolve_static_constrained_method_uncached(&key)?;
                assert_eq!(
                    method, uncached,
                    "static constrained cache disagreed with resolver for {key:?}"
                );
            }
            return Ok(method);
        }

        // Cold first use deliberately follows the normal resolver path. Errors are not cached:
        // a failed lookup can become meaningful after a later load, whereas a successful result
        // owns the descriptors that keep its metadata arena alive for this SharedGlobalState.
        let method = self.resolve_static_constrained_method_uncached(&key)?;
        self.caches
            .set_static_constrained_cached(key, method.clone());
        Ok(method)
    }

    fn resolve_static_constrained_method_uncached(
        &self,
        key: &StaticConstrainedCacheKey,
    ) -> Result<MethodDescription, TypeResolutionError> {
        let _profile = dotnet_profiler::activity(
            dotnet_profiler::Activity::StaticConstrainedResolve,
            dotnet_profiler::Detail::NONE,
        );
        let constraint = self.loader.find_concrete_type(key.constraint.clone())?;
        let mut constraint_lookup = key.constraint.make_lookup();
        constraint_lookup.set_method_generics(key.source_lookup.method_generics.clone());
        let declaration = self.method_for_lookup(&key.base_method, &key.source_lookup, false);

        // Resolve MethodImpl declarations against the implementing type, while comparing the
        // requested signature in its own interface context. The two instantiations may differ.
        // Reuse the resolver's exact MethodImpl map first. Besides avoiding an instruction-side
        // metadata walk, this retains the established canonical facade/CoreLib identity bridge.
        // Variance is intentionally deferred until after the exact direct and DIM routes below.
        if let Some(method) = self.find_override_implementation(
            constraint,
            &key.base_method,
            &constraint_lookup,
            false,
        )? {
            return Ok(method);
        }

        // This is the existing static constrained direct-implementation lookup. Do it before
        // widening any match so established constrained calls retain their exact route.
        if let Some(method) = self.loader.find_method_in_type_internal(
            constraint,
            &key.base_method.method().name,
            key.base_method.signature(),
            key.base_method.resolution(),
            Some(&declaration.parent_generics),
            Some(&constraint_lookup),
            false,
        )? {
            return Ok(method);
        }

        // Preserve default-interface precedence: a default body wins over a variance-only
        // wrapper, which could otherwise recursively delegate back to the interface call.
        if key.base_method.body().is_some() {
            return Ok(key.base_method.clone());
        }

        // Only unresolved non-default cases may widen through the established variance-aware
        // override and signature rules. This retains facade/CoreLib and variance support without
        // changing the exact/default routes above.
        if let Some(method) = self.find_override_implementation(
            constraint,
            &key.base_method,
            &constraint_lookup,
            true,
        )? {
            return Ok(method);
        }

        let method_for_lookup = self.method_for_lookup(&key.base_method, &key.source_lookup, true);
        let signature_lookup = method_for_lookup.parent_generics.clone();
        if let Some(method) = self.loader.find_method_in_type_internal(
            constraint,
            &key.base_method.method().name,
            key.base_method.signature(),
            key.base_method.resolution(),
            Some(&signature_lookup),
            Some(&constraint_lookup),
            true,
        )? {
            return Ok(method);
        }

        // A static interface member can provide its own default body. Returning the resolved
        // base metadata is the existing fallback and still leaves the live lookup at the caller.
        Ok(key.base_method.clone())
    }

    #[inline]
    pub fn locate_method(
        &self,
        resolution: ResolutionS,
        handle: UserMethod,
        generic_inst: &GenericLookup,
        pre_resolved_parent: Option<ConcreteType>,
    ) -> Result<MethodDescription, TypeResolutionError> {
        self.loader
            .locate_method(resolution, handle, generic_inst, pre_resolved_parent)
    }

    /// Resolves a field token to its field and the lookup it is accessed under.
    ///
    /// Successful results are cached per [`FieldTokenCacheKey`], under the same rules as
    /// [`Self::find_generic_method`].
    pub fn locate_field(
        &self,
        resolution: ResolutionS,
        field: FieldSource,
        generics: &GenericLookup,
    ) -> Result<(FieldDescription, GenericLookup), TypeResolutionError> {
        let key = match field {
            FieldSource::Definition(field) => FieldTokenCacheKey::Definition { resolution, field },
            FieldSource::Reference(field) => FieldTokenCacheKey::Reference {
                resolution,
                field,
                caller: generics.clone(),
            },
        };

        let Some(entry) = self.caches.get_field_token_cached(&key) else {
            let (description, lookup) = self.loader.locate_field(resolution, field, generics)?;
            let entry = match field {
                FieldSource::Definition(_) => FieldTokenCacheEntry::Definition(description),
                FieldSource::Reference(_) => {
                    FieldTokenCacheEntry::Reference(description, lookup.clone())
                }
            };
            self.caches.set_field_token_cached(key, entry);
            return Ok((description, lookup));
        };

        let cached = match entry {
            FieldTokenCacheEntry::Definition(description) => (description, generics.clone()),
            FieldTokenCacheEntry::Reference(description, lookup) => (description, lookup),
        };
        #[cfg(debug_assertions)]
        {
            let uncached = self.loader.locate_field(resolution, field, generics)?;
            assert_eq!(
                cached, uncached,
                "field token cache disagreed with loader for {key:?}"
            );
        }
        Ok(cached)
    }
}

/// Hashes a `MethodSpec`'s arguments for [`MethodTokenCacheKey::instantiation_hash`].
/// `DefaultHasher::new` has fixed keys, so every thread hashes the same arguments to the same key.
fn instantiation_hash(arguments: &[MethodType]) -> u64 {
    let mut hasher = DefaultHasher::new();
    arguments.hash(&mut hasher);
    hasher.finish()
}

fn static_constrained_shadow_enabled() -> bool {
    std::env::var("DOTNET_STATIC_CONSTRAINED_SHADOW").is_ok_and(|value| value == "1")
}

fn static_constrained_cache_enabled() -> bool {
    std::env::var("DOTNET_STATIC_CONSTRAINED_CACHE").map_or(true, |value| value != "0")
}
