use crate::{AssemblyLoader, error::AssemblyLoadError, loader::SUPPORT_ASSEMBLY};
use dotnet_types::{
    TypeDescription, TypeResolver, WellKnown,
    error::TypeResolutionError,
    generics::{ConcreteType, GenericLookup},
    members::{FieldDescription, MethodDescription},
    resolution::{MetadataArena, RawMethodDetails, RawMethodMetadata, ResolutionS},
};
use dotnet_utils::sync::Ordering;
use dotnetdll::prelude::{FieldSource, *};
use std::{collections::HashMap, fs, io::Read, path::Path, ptr, sync::Arc};
use thiserror::Error;

impl TypeResolver for AssemblyLoader {
    fn corlib_type(&self, name: &str) -> Result<TypeDescription, TypeResolutionError> {
        self.corlib_type(name)
    }

    fn corlib_wkt(&self, handle: WellKnown) -> Result<TypeDescription, TypeResolutionError> {
        self.corlib_wkt(handle)
    }

    fn locate_type(
        &self,
        resolution: ResolutionS,
        handle: UserType,
    ) -> Result<TypeDescription, TypeResolutionError> {
        self.locate_type(resolution, handle)
    }

    fn find_concrete_type(&self, ty: ConcreteType) -> Result<TypeDescription, TypeResolutionError> {
        self.find_concrete_type(ty)
    }

    fn canonical_type_name<'a>(&'a self, name: &'a str) -> &'a str {
        self.canonical_type_name(name)
    }
}

impl AssemblyLoader {
    fn find_exported_type(
        &self,
        resolution: ResolutionS,
        e: &ExportedType,
    ) -> Result<TypeDescription, TypeResolutionError> {
        match e.implementation {
            TypeImplementation::Nested(_) => Err(TypeResolutionError::TypeNotFound(
                format!("Nested exported type not implemented: {}", e.type_name()).into(),
            )),
            TypeImplementation::ModuleFile { .. } => Err(TypeResolutionError::TypeNotFound(
                format!(
                    "ModuleFile exported type not implemented: {}",
                    e.type_name()
                )
                .into(),
            )),
            TypeImplementation::TypeForwarder(a) => {
                self.find_in_assembly(&resolution[a], &e.type_name())
            }
        }
    }

    fn parse_and_find_type_definition_index<'a>(
        &self,
        resolution: &ResolutionS,
        full_name: &'a str,
        include_nested_fallback: bool,
    ) -> (&'a str, &'a str, Option<usize>) {
        let (namespace, name) = if let Some(idx) = full_name.rfind('.') {
            (&full_name[..idx], &full_name[idx + 1..])
        } else {
            ("", full_name)
        };

        if let Some(index) = resolution
            .definition()
            .type_definitions
            .iter()
            .enumerate()
            .find(|(_, t)| t.name == name && t.namespace.as_deref().unwrap_or("") == namespace)
            .map(|(index, _)| index)
        {
            return (namespace, name, Some(index));
        }

        let nested_index = if include_nested_fallback {
            self.find_nested_type_definition_index(resolution, full_name)
        } else {
            None
        };

        (namespace, name, nested_index)
    }

    fn find_nested_type_definition_index(
        &self,
        resolution: &ResolutionS,
        full_name: &str,
    ) -> Option<usize> {
        if !(full_name.contains('+') || full_name.contains('/')) {
            return None;
        }

        let normalized_target = full_name.replace('/', "+");
        for (index, t) in resolution.definition().type_definitions.iter().enumerate() {
            if t.encloser.is_some() {
                let type_index = resolution.definition().type_definition_index(index)?;
                let td = TypeDescription::new(resolution.clone(), type_index);
                if td.type_name().replace('/', "+") == normalized_target {
                    return Some(index);
                }
            }
        }

        None
    }

    pub fn find_in_assembly(
        &self,
        assembly: &ExternalAssemblyReference,
        full_name: &str,
    ) -> Result<TypeDescription, TypeResolutionError> {
        if let Some(t) = self.stubs.get(full_name) {
            return Ok(t.clone());
        }

        let res = self
            .get_assembly_with_version(assembly.name.as_ref(), Some(assembly.version))
            .map_err(|e| TypeResolutionError::AssemblyLoad(e.to_string().into()))?;

        let (namespace, name, type_def_index) =
            self.parse_and_find_type_definition_index(&res, full_name, false);

        if let Some(index) = type_def_index {
            let type_index = res
                .definition()
                .type_definition_index(index)
                .ok_or_else(|| {
                    TypeResolutionError::TypeNotFound(
                        "Internal error: invalid type definition index".into(),
                    )
                })?;
            return Ok(TypeDescription::new(res, type_index));
        }

        for e in &res.definition().exported_types {
            if e.name == name && e.namespace.as_deref().unwrap_or("") == namespace {
                return self.find_exported_type(res, e);
            }
        }

        Err(TypeResolutionError::TypeNotFound(
            format!(
                "could not find type {} in assembly {}",
                full_name, assembly.name
            )
            .into(),
        ))
    }

    /// Resolves a core-library type whose metadata name is supplied at runtime.
    pub fn corlib_type(&self, name: &str) -> Result<TypeDescription, TypeResolutionError> {
        if let Some(t) = self.dynamic_corlib_cache.get(name) {
            return Ok(t.clone());
        }

        let result = self.corlib_type_internal(name)?;
        self.dynamic_corlib_cache
            .insert(name.to_string(), result.clone());
        Ok(result)
    }

    /// Resolves and caches a statically selected core-library or support-library type.
    pub fn corlib_wkt(&self, wkt: WellKnown) -> Result<TypeDescription, TypeResolutionError> {
        let cell = &self.wkt_table[wkt as usize];
        if let Some(resolved) = cell.get() {
            return Ok(resolved.clone());
        }

        // `OnceLock::get_or_try_init` is unstable on stable Rust. Resolve before
        // setting the cell so failures remain uncached and can be retried.
        let resolved = self.corlib_type_internal_for_wkt(wkt)?;
        match cell.set(resolved.clone()) {
            Ok(()) => Ok(resolved),
            Err(_) => Ok(cell.get().cloned().unwrap_or(resolved)),
        }
    }

    fn corlib_type_internal_for_wkt(
        &self,
        wkt: WellKnown,
    ) -> Result<TypeDescription, TypeResolutionError> {
        match wkt {
            WellKnown::ExceptionDispatchState => self
                .corlib_type_internal("System.Exception/DispatchState")
                .or_else(|_| self.corlib_type_internal("System.Exception+DispatchState")),
            other => self.corlib_type_internal(other.name()),
        }
    }

    fn corlib_type_internal(&self, name: &str) -> Result<TypeDescription, TypeResolutionError> {
        if let Some(t) = self.stubs.get(name) {
            return Ok(t.clone());
        }

        let mut tried_mscorlib = false;
        if self.external.read().contains_key("mscorlib") {
            let res = self
                .get_assembly("mscorlib")
                .map_err(|e| TypeResolutionError::AssemblyLoad(e.to_string().into()))?;
            if let Some(t) = self.try_find_in_assembly(res, name) {
                return Ok(t);
            }
            tried_mscorlib = true;
        }

        if self.external.read().contains_key("System.Private.CoreLib") {
            let res = self
                .get_assembly("System.Private.CoreLib")
                .map_err(|e| TypeResolutionError::AssemblyLoad(e.to_string().into()))?;
            if let Some(t) = self.try_find_in_assembly(res, name) {
                return Ok(t);
            }
        }

        if self.external.read().contains_key(SUPPORT_ASSEMBLY) {
            let res = self
                .get_assembly(SUPPORT_ASSEMBLY)
                .map_err(|e| TypeResolutionError::AssemblyLoad(e.to_string().into()))?;
            if let Some(t) = self.try_find_in_assembly(res, name) {
                return Ok(t);
            }
        }

        // Fallback to old behavior
        if tried_mscorlib {
            Err(TypeResolutionError::TypeNotFound(
                format!("could not find type {} in corlib", name).into(),
            ))
        } else {
            self.find_in_assembly(&ExternalAssemblyReference::new("mscorlib"), name)
        }
    }

    fn try_find_in_assembly(
        &self,
        resolution: ResolutionS,
        full_name: &str,
    ) -> Option<TypeDescription> {
        let (namespace, name, type_def_index) =
            self.parse_and_find_type_definition_index(&resolution, full_name, false);

        if let Some(index) = type_def_index {
            let type_index = resolution
                .definition()
                .type_definition_index(index)
                .expect("index came from type_definition_index lookup on this same definition");
            return Some(TypeDescription::new(resolution, type_index));
        }

        for e in &resolution.definition().exported_types {
            if e.name == name && e.namespace.as_deref().unwrap_or("") == namespace {
                return self.find_exported_type(resolution, e).ok();
            }
        }

        let (_, _, nested_type_index) =
            self.parse_and_find_type_definition_index(&resolution, full_name, true);
        if let Some(index) = nested_type_index {
            let type_index = resolution
                .definition()
                .type_definition_index(index)
                .expect("index came from type_definition_index lookup on this same definition");
            return Some(TypeDescription::new(resolution, type_index));
        }

        None
    }

    pub fn locate_type(
        &self,
        resolution: ResolutionS,
        handle: UserType,
    ) -> Result<TypeDescription, TypeResolutionError> {
        let key = (resolution.clone(), handle);
        if let Some(cached) = self.type_cache.get(&key) {
            self.type_cache_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(cached.clone());
        }

        self.type_cache_misses.fetch_add(1, Ordering::Relaxed);
        let result = match handle {
            // Definition handles are already resolved against a concrete metadata table.
            // Redirecting them to support stubs can mismatch member indices and method bodies.
            UserType::Definition(d) => TypeDescription::new(resolution, d),
            UserType::Reference(r) => self.locate_type_ref(resolution, r)?,
        };

        // The CLR rejects the type itself, even when the synchronized method is static or
        // never called. Value types and enums directly extend these two CoreLib types.
        if result
            .definition()
            .methods
            .iter()
            .any(|method| method.synchronized)
            && result.definition().extends.as_ref().is_some_and(|base| {
                let parent = match base {
                    TypeSource::User(parent) | TypeSource::Generic { base: parent, .. } => parent,
                };
                matches!(
                    parent.type_name(result.resolution.definition()).as_str(),
                    "System.ValueType" | "System.Enum"
                )
            })
        {
            return Err(TypeResolutionError::SynchronizedValueType);
        }

        if dotnet_profiler::ENABLED {
            dotnet_profiler::event(dotnet_profiler::EventKind::TypeLoad, || {
                dotnet_profiler::text(|| result.type_name())
            });
        }
        self.type_cache.insert(key, result.clone());
        Ok(result)
    }

    fn locate_type_ref(
        &self,
        resolution: ResolutionS,
        r: TypeRefIndex,
    ) -> Result<TypeDescription, TypeResolutionError> {
        let type_ref = &resolution[r];

        use ResolutionScope::*;
        match &type_ref.scope {
            ExternalModule(_) => Err(TypeResolutionError::TypeNotFound(
                format!(
                    "ExternalModule scope not implemented for type: {}",
                    type_ref.type_name()
                )
                .into(),
            )),
            CurrentModule => Err(TypeResolutionError::TypeNotFound(
                format!(
                    "CurrentModule scope not implemented for type: {}",
                    type_ref.type_name()
                )
                .into(),
            )),
            Assembly(a) => self.find_in_assembly(&resolution[*a], &type_ref.type_name()),
            Exported => Err(TypeResolutionError::TypeNotFound(
                format!(
                    "Exported (type-forwarder) scope not implemented for type: {}",
                    type_ref.type_name()
                )
                .into(),
            )),
            Nested(o) => {
                let td = self.locate_type_ref(resolution.clone(), *o)?;
                let res = td.resolution.clone();
                let owner = td.definition();

                for t in &res.definition().type_definitions {
                    if let Some(enc) = t.encloser
                        && t.type_name() == type_ref.type_name()
                        && ptr::eq(&res[enc], owner)
                    {
                        let index = res
                            .definition()
                            .type_definitions
                            .iter()
                            .position(|td| ptr::eq(td, t))
                            .ok_or_else(|| {
                                TypeResolutionError::TypeNotFound("Internal error".into())
                            })?;
                        let type_index =
                            res.definition()
                                .type_definition_index(index)
                                .ok_or_else(|| {
                                    TypeResolutionError::TypeNotFound("Internal error".into())
                                })?;
                        return Ok(TypeDescription::new(res, type_index));
                    }
                }

                Err(TypeResolutionError::TypeNotFound(
                    format!(
                        "could not find type {} nested in {}",
                        type_ref.type_name(),
                        owner.type_name()
                    )
                    .into(),
                ))
            }
        }
    }

    pub fn find_concrete_type(
        &self,
        ty: ConcreteType,
    ) -> Result<TypeDescription, TypeResolutionError> {
        match ty.get() {
            BaseType::Type { source, .. } => {
                let parent = match source {
                    TypeSource::User(base) | TypeSource::Generic { base, .. } => *base,
                };

                self.locate_type(ty.resolution(), parent)
            }
            BaseType::Boolean => self.corlib_wkt(WellKnown::Boolean),
            BaseType::Char => self.corlib_wkt(WellKnown::Char),
            BaseType::Int8 => self.corlib_wkt(WellKnown::SByte),
            BaseType::UInt8 => self.corlib_wkt(WellKnown::Byte),
            BaseType::Int16 => self.corlib_wkt(WellKnown::Int16),
            BaseType::UInt16 => self.corlib_wkt(WellKnown::UInt16),
            BaseType::Int32 => self.corlib_wkt(WellKnown::Int32),
            BaseType::UInt32 => self.corlib_wkt(WellKnown::UInt32),
            BaseType::Int64 => self.corlib_wkt(WellKnown::Int64),
            BaseType::UInt64 => self.corlib_wkt(WellKnown::UInt64),
            BaseType::Float32 => self.corlib_wkt(WellKnown::Single),
            BaseType::Float64 => self.corlib_wkt(WellKnown::Double),
            BaseType::IntPtr | BaseType::ValuePointer(_, _) | BaseType::FunctionPointer(_) => {
                self.corlib_wkt(WellKnown::IntPtr)
            }
            BaseType::UIntPtr => self.corlib_wkt(WellKnown::UIntPtr),
            BaseType::Object => self.corlib_wkt(WellKnown::Object),
            BaseType::String => self.corlib_wkt(WellKnown::String),
            BaseType::Vector(_, _) | BaseType::Array(_, _) => self.corlib_wkt(WellKnown::Array),
        }
    }

    pub fn find_method_in_type_with_substitution(
        &self,
        desc: TypeDescription,
        name: &str,
        signature: &ManagedMethod<MethodType>,
        sig_res: ResolutionS,
        generics: &GenericLookup,
        allow_variance: bool,
    ) -> Result<Option<MethodDescription>, TypeResolutionError> {
        tracing::debug!(
            "find_method_in_type_with_substitution: desc={}, name={}, generics={:?}",
            desc.type_name(),
            name,
            generics
        );
        self.comparer().find_method_in_type_with_substitution(
            desc,
            name,
            signature,
            sig_res,
            generics,
            allow_variance,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn find_method_in_type_internal(
        &self,
        desc: TypeDescription,
        name: &str,
        signature: &ManagedMethod<MethodType>,
        sig_res: ResolutionS,
        sig_generics: Option<&GenericLookup>,
        type_generics: Option<&GenericLookup>,
        allow_variance: bool,
    ) -> Result<Option<MethodDescription>, TypeResolutionError> {
        self.comparer().find_method_in_type_internal(
            desc,
            name,
            signature,
            sig_res,
            sig_generics,
            type_generics,
            allow_variance,
        )
    }

    pub fn find_method_in_type(
        &self,
        desc: TypeDescription,
        name: &str,
        signature: &ManagedMethod<MethodType>,
        sig_res: ResolutionS,
    ) -> Option<MethodDescription> {
        self.comparer()
            .find_method_in_type(desc, name, signature, sig_res)
    }

    /// Recover the `MethodMemberIndex` for a `MethodIndex` by scanning all sub-collections
    /// of the parent `TypeDefinition` via pointer equality.  This is needed because
    /// `MethodIndex::member` is `pub(crate)` in dotnetdll and has no public accessor.
    fn method_member_index_from_index(
        resolution: &Resolution<'static>,
        d: MethodIndex,
    ) -> MethodMemberIndex {
        let method: *const Method = &resolution[d];
        let def = &resolution[d.parent_type()];
        for (i, m) in def.methods.iter().enumerate() {
            if ptr::eq(m as *const Method, method) {
                return MethodMemberIndex::Method(i);
            }
        }
        for (prop_idx, prop) in def.properties.iter().enumerate() {
            if let Some(getter) = &prop.getter
                && ptr::eq(getter as *const Method, method)
            {
                return MethodMemberIndex::PropertyGetter(prop_idx);
            }
            if let Some(setter) = &prop.setter
                && ptr::eq(setter as *const Method, method)
            {
                return MethodMemberIndex::PropertySetter(prop_idx);
            }
            for (other_idx, other) in prop.other.iter().enumerate() {
                if ptr::eq(other as *const Method, method) {
                    return MethodMemberIndex::PropertyOther {
                        property: prop_idx,
                        other: other_idx,
                    };
                }
            }
        }
        for (event_idx, event) in def.events.iter().enumerate() {
            if ptr::eq(&event.add_listener as *const Method, method) {
                return MethodMemberIndex::EventAdd(event_idx);
            }
            if ptr::eq(&event.remove_listener as *const Method, method) {
                return MethodMemberIndex::EventRemove(event_idx);
            }
            if let Some(raise) = &event.raise_event
                && ptr::eq(raise as *const Method, method)
            {
                return MethodMemberIndex::EventRaise(event_idx);
            }
            for (other_idx, other) in event.other.iter().enumerate() {
                if ptr::eq(other as *const Method, method) {
                    return MethodMemberIndex::EventOther {
                        event: event_idx,
                        other: other_idx,
                    };
                }
            }
        }
        // invariant: a MethodIndex must point into exactly one member sub-collection of its parent type.
        panic!(
            "method_member_index_from_index: method pointer not found in any sub-collection of parent type"
        );
    }

    fn try_resolve_method_via_corelib_fallback(
        &self,
        parent_type: &TypeDescription,
        method_ref: &ExternalMethodReference,
        method_ref_idx: MethodRefIndex,
        resolution: ResolutionS,
        lookup: &GenericLookup,
    ) -> Result<Option<MethodDescription>, TypeResolutionError> {
        let Some(corelib_res) = self.get_assembly("System.Private.CoreLib").ok() else {
            return Ok(None);
        };
        let Some(corelib_parent) = self.try_find_in_assembly(corelib_res, &parent_type.type_name())
        else {
            return Ok(None);
        };
        let Ok(sig) = resolution.definition().method_ref_signature(method_ref_idx) else {
            return Ok(None);
        };
        self.find_method_in_type_with_substitution(
            corelib_parent,
            &method_ref.name,
            sig,
            resolution,
            lookup,
            false,
        )
    }

    pub fn locate_method(
        &self,
        resolution: ResolutionS,
        handle: UserMethod,
        generic_inst: &GenericLookup,
        pre_resolved_parent: Option<ConcreteType>,
    ) -> Result<MethodDescription, TypeResolutionError> {
        tracing::debug!(
            "locate_method: handle={:?}, generics={:?}, pre_resolved_parent={:?}",
            handle,
            generic_inst,
            pre_resolved_parent
        );
        let key = (
            resolution.clone(),
            handle,
            generic_inst.clone(),
            pre_resolved_parent.clone(),
        );
        if let Some(cached) = self.method_cache.get(&key) {
            self.method_cache_hits.fetch_add(1, Ordering::Relaxed);
            return Ok(cached.clone());
        }

        self.method_cache_misses.fetch_add(1, Ordering::Relaxed);
        let result = match handle {
            UserMethod::Definition(d) => {
                let parent_type = self.locate_type(resolution.clone(), d.parent_type().into())?;
                let method = &resolution[d];

                // `MethodIndex::member` is pub(crate) in dotnetdll with no public accessor.
                // Use the ptr-scan helper to recover the correct `MethodMemberIndex` variant.
                let member_index = Self::method_member_index_from_index(resolution.definition(), d);

                // Prefer support-stub implementations for two kinds of definition-bound CoreLib
                // call, and keep every other definition dispatch on its original declaring type
                // to avoid broad behavior changes:
                // - `System.Array.Copy` (e.g., HashSet.Resize).
                // - `System.RuntimeType` methods the stub implements in IL. Every `RuntimeType`
                //   object is a `DotnetRs.RuntimeType`, which lacks CoreLib's fields (`m_handle`,
                //   `m_cache`), so a CoreLib body that reads them can't run. Virtual calls already
                //   reach stub overrides; this covers CoreLib's direct calls to non-virtual
                //   members such as `CreateInstanceImpl`.
                let parent_type_name = parent_type.type_name();
                let canonical_parent = self.canonical_type_name(&parent_type_name);
                let method_sig = MethodDescription::new(
                    parent_type.clone(),
                    GenericLookup::default(),
                    resolution.clone(),
                    member_index,
                )
                .signature();
                let should_redirect_array_copy = canonical_parent == "System.Array"
                    && method.name == "Copy"
                    && !method_sig.instance;
                let should_redirect_runtime_type = canonical_parent == "System.RuntimeType";

                if (should_redirect_array_copy || should_redirect_runtime_type)
                    && let Some(stub_type) = self.stubs.get(canonical_parent)
                    && let Some(stub_method) = self.find_method_in_type_with_substitution(
                        stub_type.clone(),
                        &method.name,
                        method_sig,
                        resolution.clone(),
                        generic_inst,
                        false,
                    )?
                    && (should_redirect_array_copy || {
                        // Has IL: method bodies may be decoded lazily, so `body` can't be used.
                        let m = stub_method.method();
                        !m.internal_call && !m.abstract_member && m.pinvoke.is_none()
                    })
                {
                    return Ok(stub_method);
                }
                let parent_arity = parent_type.definition().generic_parameters.len();
                let parent_lookup = GenericLookup::from_arcs(
                    if parent_arity == 0 {
                        Vec::new().into()
                    } else {
                        generic_inst
                            .type_generics
                            .iter()
                            .take(parent_arity)
                            .cloned()
                            .collect::<Vec<_>>()
                            .into()
                    },
                    // Method generic arguments belong to call-site lookup, not declaring-type
                    // identity. Keep parent lookup method-generics empty so definition-token and
                    // member-ref paths resolve to the same method identity.
                    Vec::new().into(),
                );

                Ok(MethodDescription::new(
                    parent_type,
                    parent_lookup,
                    resolution.clone(),
                    member_index,
                ))
            }
            UserMethod::Reference(r) => {
                let method_ref = &resolution.definition()[r];

                use MethodReferenceParent::*;
                match &method_ref.parent {
                    Type(t) => {
                        let concrete = if let Some(p) = pre_resolved_parent {
                            p
                        } else {
                            generic_inst.make_concrete(resolution.clone(), t.clone(), self)?
                        };

                        if method_ref.name == ".ctor"
                            && let BaseType::Array(_, _) = concrete.get()
                        {
                            let array_type = self.corlib_wkt(WellKnown::Array)?;
                            for (idx, method) in array_type.definition().methods.iter().enumerate()
                            {
                                if method.name == "CtorArraySentinel" {
                                    return Ok(MethodDescription::new(
                                        array_type.clone(),
                                        GenericLookup::default(),
                                        array_type.resolution.clone(),
                                        MethodMemberIndex::Method(idx),
                                    ));
                                }
                            }
                            return Err(TypeResolutionError::MethodNotFound(
                                "CtorArraySentinel not found in System.Array".into(),
                            ));
                        }

                        let parent_type: TypeDescription =
                            self.find_concrete_type(concrete.clone())?;
                        let parent_generics = concrete.make_lookup();
                        let mut lookup_for_substitution = parent_generics.clone();
                        lookup_for_substitution
                            .set_method_generics(generic_inst.method_generics.clone());
                        let ref_sig =
                            resolution
                                .definition()
                                .method_ref_signature(r)
                                .map_err(|e| {
                                    TypeResolutionError::MethodNotFound(
                                        format!("failed to decode method ref signature: {e}")
                                            .into(),
                                    )
                                })?;
                        match self.find_method_in_type_with_substitution(
                            parent_type.clone(),
                            &method_ref.name,
                            ref_sig,
                            resolution.clone(),
                            &lookup_for_substitution,
                            false,
                        )? {
                            None => {
                                // Some framework references resolve to facade assemblies where
                                // the referenced type exists but method bodies/signatures are
                                // forwarded to CoreLib. If lookup fails on the facade type, try
                                // the CoreLib type with the same full name before reporting a
                                // hard method-missing error.
                                if let Some(mut method) = self
                                    .try_resolve_method_via_corelib_fallback(
                                        &parent_type,
                                        method_ref,
                                        r,
                                        resolution.clone(),
                                        &lookup_for_substitution,
                                    )?
                                {
                                    method.parent_generics = parent_generics;
                                    return Ok(method);
                                }

                                Err(TypeResolutionError::MethodNotFound(
                                    format!(
                                        "could not find {} in type {}",
                                        ref_sig.show_with_name(
                                            resolution.definition(),
                                            &method_ref.name
                                        ),
                                        parent_type.type_name()
                                    )
                                    .into(),
                                ))
                            }
                            Some(mut m) => {
                                m.parent_generics = parent_generics;
                                Ok(m)
                            }
                        }
                    }
                    Module(_) => Err(TypeResolutionError::MethodNotFound(
                        format!(
                            "Module method references are not implemented: {}",
                            method_ref.name
                        )
                        .into(),
                    )),
                    VarargMethod(_) => Err(TypeResolutionError::MethodNotFound(
                        format!(
                            "Vararg method references are not implemented: {}",
                            method_ref.name
                        )
                        .into(),
                    )),
                }
            }
        };

        if let Ok(m) = result {
            self.method_cache.insert(key, m.clone());
            Ok(m)
        } else {
            result
        }
    }

    pub fn locate_attribute(
        &self,
        resolution: ResolutionS,
        attribute: &Attribute,
    ) -> Result<MethodDescription, TypeResolutionError> {
        self.locate_method(
            resolution,
            attribute.constructor,
            &GenericLookup::default(),
            None,
        )
    }

    pub fn locate_field(
        &self,
        resolution: ResolutionS,
        field: FieldSource,
        generic_inst: &GenericLookup,
    ) -> Result<(FieldDescription, GenericLookup), TypeResolutionError> {
        match field {
            FieldSource::Definition(d) => {
                let parent = self.locate_type(resolution.clone(), d.parent_type().into())?;
                let field = &resolution.definition()[d];
                let index = parent
                    .definition()
                    .fields
                    .iter()
                    .position(|f| ptr::eq(f, field))
                    .ok_or_else(|| {
                        TypeResolutionError::FieldNotFound(field.name.as_ref().into())
                    })?;
                Ok((
                    FieldDescription::new(parent, resolution, index),
                    generic_inst.clone(),
                ))
            }
            FieldSource::Reference(r) => {
                let field_ref = &resolution.definition()[r];

                use FieldReferenceParent::*;
                match &field_ref.parent {
                    Type(t) => {
                        let t = generic_inst.make_concrete(resolution, t.clone(), self)?;
                        let parent_type: TypeDescription = self.find_concrete_type(t.clone())?;

                        for (i, field) in parent_type.definition().fields.iter().enumerate() {
                            if field.name == field_ref.name {
                                let type_generics = if let BaseType::Type {
                                    source: TypeSource::Generic { parameters, .. },
                                    ..
                                } = t.get()
                                {
                                    parameters.clone()
                                } else {
                                    vec![]
                                };

                                return Ok((
                                    FieldDescription::new(
                                        parent_type.clone(),
                                        parent_type.resolution.clone(),
                                        i,
                                    ),
                                    GenericLookup::new(type_generics),
                                ));
                            }
                        }

                        Err(TypeResolutionError::FieldNotFound(
                            format!(
                                "could not find {}::{}",
                                parent_type.type_name(),
                                field_ref.name
                            )
                            .into(),
                        ))
                    }
                    _ => Err(TypeResolutionError::FieldNotFound(
                        format!(
                            "Field references with non-type parents are not implemented: {}",
                            field_ref.name
                        )
                        .into(),
                    )),
                }
            }
        }
    }
}

#[derive(Debug, Error)]
#[error("could not resolve attribute")]
pub struct AttrResolveError;

impl<'a> Resolver<'a> for &'a AssemblyLoader {
    type Error = AttrResolveError;

    fn find_type(
        &self,
        name: &str,
    ) -> Result<(&'a TypeDefinition<'a>, &'a Resolution<'a>), Self::Error> {
        if name.contains("=") {
            return Err(AttrResolveError);
        }
        let td = self.corlib_type(name).map_err(|_| AttrResolveError)?;
        Ok((td.definition(), td.resolution.definition()))
    }
}

pub(crate) fn raw_method_metadata(
    resolution: &Resolution<'_>,
    metadata: &dotnetdll::binary::metadata::header::Header,
) -> RawMethodMetadata {
    use dotnetdll::binary::metadata::index::HasSemantics;

    let tables = &metadata.tables;
    let mut rows_by_type: Vec<Vec<usize>> = tables
        .type_def
        .iter()
        .enumerate()
        .map(|(index, ty)| {
            let end = tables
                .type_def
                .get(index + 1)
                .map_or(tables.method_def.len() + 1, |next| next.method_list.0);
            (ty.method_list.0 - 1..end - 1).collect()
        })
        .collect();
    let mut flags = HashMap::with_capacity(tables.method_def.len());
    let mut record = |ty, member, row: usize| {
        let ty = resolution
            .type_definition_index(ty)
            .expect("resolved TypeDef");
        let method = &tables.method_def[row];
        let start = method.param_list.0 - 1;
        let end = tables
            .method_def
            .get(row + 1)
            .map_or(tables.param.len(), |next| next.param_list.0 - 1);
        let params = &tables.param[start..end];
        let mut last_sequence = 0;
        let mut needs_raw = false;
        for param in params {
            if param.sequence == 0 {
                continue;
            }
            if param.sequence <= last_sequence || (param.flags as u8 & !0x13) != 0 {
                needs_raw = true;
            }
            last_sequence = param.sequence;
        }
        let parameter_flags = needs_raw.then(|| {
            params
                .iter()
                .filter(|param| param.sequence != 0)
                .map(|param| param.flags as u8)
                .collect::<Box<[_]>>()
        });
        flags.insert(
            (ty, member),
            RawMethodDetails {
                impl_flags: method.impl_flags,
                row,
                parameter_flags,
            },
        );
    };

    // The reader relocates accessors out of the ordinary method list using swap_remove.
    // Follow its extraction order on row indices, not names (overloads may share a name).
    let mut event_semantics = vec![Vec::new(); tables.event.len()];
    for (index, semantics) in tables.method_semantics.iter().enumerate() {
        if let HasSemantics::Event(row) = semantics.association {
            event_semantics[row - 1].push(index);
        }
    }
    let mut event_locations = vec![(0, 0); tables.event.len()];
    let mut event_listener = vec![false; tables.method_semantics.len()];
    for (map_index, map) in tables.event_map.iter().enumerate() {
        let ty = map.parent.0 - 1;
        let start = map.event_list.0 - 1;
        let end = tables
            .event_map
            .get(map_index + 1)
            .map_or(tables.event.len(), |next| next.event_list.0 - 1);
        for row in start..end {
            let index = row - start;
            event_locations[row] = (ty, index);
            let entries = &mut event_semantics[row];
            for (bit, member) in [
                (0x8, MethodMemberIndex::EventAdd(index)),
                (0x10, MethodMemberIndex::EventRemove(index)),
            ] {
                let pos = entries
                    .iter()
                    .position(|&i| tables.method_semantics[i].semantics & bit != 0)
                    .expect("resolved event listener");
                let semantics_index = entries.swap_remove(pos);
                event_listener[semantics_index] = true;
                let method_row = tables.method_semantics[semantics_index].method.0 - 1;
                let rows = &mut rows_by_type[ty];
                let pos = rows
                    .iter()
                    .position(|&r| r == method_row)
                    .expect("resolved event method");
                rows.swap_remove(pos);
                record(ty, member, method_row);
            }
        }
    }

    let mut property_locations = vec![(0, 0); tables.property.len()];
    for (map_index, map) in tables.property_map.iter().enumerate() {
        let start = map.property_list.0 - 1;
        let end = tables
            .property_map
            .get(map_index + 1)
            .map_or(tables.property.len(), |next| next.property_list.0 - 1);
        for (index, location) in property_locations[start..end].iter_mut().enumerate() {
            *location = (map.parent.0 - 1, index);
        }
    }

    // Other accessors are extracted in descending current slot order, then assigned to
    // properties and events in MethodSemantics order.
    let mut extracted = vec![Vec::new(); rows_by_type.len()];
    let mut property_other = vec![0; tables.property.len()];
    let mut event_other = vec![0; tables.event.len()];
    for (index, semantics) in tables.method_semantics.iter().enumerate() {
        if event_listener[index] {
            continue;
        }
        let (ty, member) = match semantics.association {
            HasSemantics::Property(row) => {
                let (ty, property) = property_locations[row - 1];
                let member = if semantics.semantics & 0x1 != 0 {
                    Some(MethodMemberIndex::PropertySetter(property))
                } else if semantics.semantics & 0x2 != 0 {
                    Some(MethodMemberIndex::PropertyGetter(property))
                } else if semantics.semantics & 0x4 != 0 {
                    let other = &mut property_other[row - 1];
                    let member = MethodMemberIndex::PropertyOther {
                        property,
                        other: *other,
                    };
                    *other += 1;
                    Some(member)
                } else {
                    None
                };
                (ty, member)
            }
            HasSemantics::Event(row) => {
                let (ty, event) = event_locations[row - 1];
                let member = if semantics.semantics & 0x20 != 0 {
                    Some(MethodMemberIndex::EventRaise(event))
                } else if semantics.semantics & 0x4 != 0 {
                    let other = &mut event_other[row - 1];
                    let member = MethodMemberIndex::EventOther {
                        event,
                        other: *other,
                    };
                    *other += 1;
                    Some(member)
                } else {
                    None
                };
                (ty, member)
            }
            HasSemantics::Null => continue,
        };
        let row = semantics.method.0 - 1;
        let slot = rows_by_type[ty]
            .iter()
            .position(|&r| r == row)
            .expect("resolved accessor method");
        extracted[ty].push(slot);
        if let Some(member) = member {
            record(ty, member, row);
        }
    }
    for (ty, (mut rows, mut extracted)) in rows_by_type.into_iter().zip(extracted).enumerate() {
        extracted.sort_unstable_by(|a, b| b.cmp(a));
        for slot in extracted {
            rows.swap_remove(slot);
        }
        for (index, row) in rows.into_iter().enumerate() {
            record(ty, MethodMemberIndex::Method(index), row);
        }
    }
    flags
}

pub(crate) fn load_resolution_core(
    path: impl AsRef<Path>,
    arena: &Arc<MetadataArena>,
    options: ReadOptions,
) -> Result<ResolutionS, AssemblyLoadError> {
    let path_ref = path.as_ref();
    let mut file = fs::File::open(path_ref)?;

    // Read directly into an 8-byte-aligned Vec<u64>, skipping the intermediate Vec<u8>
    // that a read_to_end + copy approach would require (saves ~12 MB for corlib).
    let len = file.metadata()?.len() as usize;
    let cap = len.div_ceil(8);
    let mut aligned: Vec<u64> = vec![0u64; cap];
    // SAFETY: F10.RawMemoryAccessValid. aligned has `cap * 8 >= len` bytes; the u8 slice is valid for that range.
    let byte_buf = unsafe { std::slice::from_raw_parts_mut(aligned.as_mut_ptr() as *mut u8, len) };
    file.read_exact(byte_buf)?;

    let aligned_boxed = aligned.into_boxed_slice();
    let aligned_ptr = Box::into_raw(aligned_boxed);
    // SAFETY: F10.RawAllocationOwnership. We manually track this leaked box to reclaim it later.
    let aligned_slice: &'static mut [u64] = unsafe { &mut *aligned_ptr };
    // SAFETY: F10.RawAllocationOwnership. `aligned_ptr` is a live allocation just returned by `Box::into_raw`, and the arena
    // records ownership to reclaim it without dereferencing the pointer at this call.
    unsafe {
        arena.add_u64_slice(aligned_ptr);
    }

    // Create the byte slice view
    let byte_slice =
        // SAFETY: F10.RawMemoryAccessValid. 'aligned_slice' is valid for its entire length; it contains 'len' bytes read
        // from the file.
        unsafe { std::slice::from_raw_parts(aligned_slice.as_ptr() as *const u8, len) };

    // `options` controls lazy vs eager decoding. The default (see `AssemblyLoader::read_options`)
    // is fully lazy: a VM run typically executes only a fraction of the methods in a loaded
    // assembly (especially System.Private.CoreLib), so deferring IL decoding to first execution
    // via `Resolution::method_body` (see `MethodDescription::body`) avoids decoding bodies that
    // are never run.
    let (res, raw_metadata) = {
        let _profile = dotnet_profiler::activity(
            dotnet_profiler::Activity::MetadataParse,
            dotnet_profiler::Detail::NONE,
        );
        let dll = dotnetdll::dll::DLL::parse(byte_slice).map_err(AssemblyLoadError::from)?;
        let (_, _, _, _, metadata) = dll.get_all_streams().map_err(AssemblyLoadError::from)?;
        let resolution = dll.resolve(options).map_err(AssemblyLoadError::from)?;
        let raw_metadata = raw_method_metadata(&resolution, &metadata);
        (resolution, raw_metadata)
    };

    #[cfg(feature = "metadata-validation")]
    crate::validation::validate_metadata(&res)?;

    let res_ptr = Box::into_raw(Box::new(res));
    arena.set_raw_method_metadata(res_ptr, raw_metadata);
    arena.set_return_parameter_source(res_ptr, byte_slice, options);
    // SAFETY: F10.RawAllocationOwnership. We manually track this leaked box to reclaim it later.
    unsafe {
        arena.add_resolution(res_ptr);
    }

    Ok(ResolutionS::new(res_ptr, arena.clone()))
}
