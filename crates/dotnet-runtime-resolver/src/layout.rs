use crate::{ResolverExecutionContext, ResolverService};
use dotnet_assemblies::support_contract::RuntimeSlotId;
use dotnet_types::{
    TypeDescription,
    error::TypeResolutionError,
    generics::{ConcreteType, GenericLookup},
    members::FieldDescription,
    resolution::ResolutionS,
};
use dotnet_utils::ByteOffset;
use dotnet_value::{
    layout::{
        ArrayLayoutManager, FieldKey, FieldLayout, FieldLayoutManager, GcDesc, HasLayout,
        LayoutManager, Scalar, align_up,
    },
    object::ObjectRef,
};
use dotnetdll::{binary::signature::attribute::IntegralParam, prelude::*};
use std::sync::Arc;
use tracing::trace;

pub struct LayoutFactory;

/// Which fields of a type a layout is for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Members {
    Instance,
    Static,
}

impl LayoutFactory {
    fn inline_array_length<C, L>(
        resolver: &ResolverService<C, L>,
        td: &TypeDescription,
    ) -> Option<usize>
    where
        C: crate::ResolverCacheAdapter,
        L: crate::ResolverLayoutAdapter,
    {
        fn integral_to_usize(value: &IntegralParam) -> Option<usize> {
            use dotnetdll::binary::signature::attribute::IntegralParam;
            let signed = match value {
                IntegralParam::Int8(v) => i64::from(*v),
                IntegralParam::Int16(v) => i64::from(*v),
                IntegralParam::Int32(v) => i64::from(*v),
                IntegralParam::Int64(v) => *v,
                IntegralParam::UInt8(v) => i64::from(*v),
                IntegralParam::UInt16(v) => i64::from(*v),
                IntegralParam::UInt32(v) => i64::from(*v),
                IntegralParam::UInt64(v) => i64::try_from(*v).ok()?,
            };
            if signed <= 0 {
                None
            } else {
                usize::try_from(signed).ok()
            }
        }

        for attr in td
            .resolution
            .definition()
            .type_attributes(td.index)
            .unwrap_or_default()
        {
            let Ok(ctor) = resolver.loader.locate_attribute(td.resolution, &attr) else {
                continue;
            };
            if !ctor
                .parent
                .has_type_name("System.Runtime.CompilerServices.InlineArrayAttribute")
            {
                continue;
            }

            let Ok(data) =
                attr.instantiation_data(&resolver.loader.as_ref(), td.resolution.definition())
            else {
                continue;
            };

            if let Some(FixedArg::Integral(length)) = data.constructor_args.first()
                && let Some(length) = integral_to_usize(length)
            {
                return Some(length);
            }
        }

        None
    }

    pub fn populate_gc_desc(layout: &LayoutManager, base_offset: usize, desc: &mut GcDesc) {
        let ptr_size = ObjectRef::SIZE;
        match layout {
            LayoutManager::Scalar(Scalar::ObjectRef) => {
                desc.set_offset(base_offset);
            }
            LayoutManager::Field(m) => {
                m.gc_desc.for_each_word_index(|word_idx| {
                    desc.set_offset(base_offset + (word_idx * ptr_size));
                });
                for offset in &m.gc_desc.unaligned_offsets {
                    desc.set_offset(base_offset + *offset);
                }
            }
            LayoutManager::Array(arr) => {
                let elem_size = arr.element_layout.size();
                if arr.element_layout.is_or_contains_refs() {
                    for i in 0..arr.length {
                        Self::populate_gc_desc(
                            &arr.element_layout,
                            base_offset + (elem_size * i).as_usize(),
                            desc,
                        );
                    }
                }
            }
            _ => {}
        }
    }

    fn place_fields_sequentially(
        fields: Vec<(TypeDescription, &str, Option<usize>, Arc<LayoutManager>)>,
        base_size: usize,
        base_alignment: usize,
        packing_size: usize,
    ) -> (
        hashbrown::HashMap<FieldKey, FieldLayout>,
        usize,
        usize,
        GcDesc,
        bool,
    ) {
        let mut mapping = hashbrown::HashMap::new();
        let mut gc_desc = GcDesc::default();
        let mut has_ref_fields = false;
        let mut max_alignment = base_alignment.max(1);
        let mut offset = base_size;

        for (owner, name, _, layout) in fields {
            let field_align = layout.alignment().min(packing_size);
            max_alignment = max_alignment.max(field_align);

            let aligned_offset = align_up(offset, field_align);

            Self::populate_gc_desc(&layout, aligned_offset, &mut gc_desc);
            if layout.has_managed_ptrs() {
                has_ref_fields = true;
            }

            mapping.insert(
                FieldKey {
                    owner,
                    name: name.to_string(),
                },
                FieldLayout {
                    position: ByteOffset::new(aligned_offset),
                    layout: layout.clone(),
                },
            );
            offset = aligned_offset + layout.size().as_usize();
        }

        let total_size = align_up(offset, max_alignment);

        (mapping, total_size, max_alignment, gc_desc, has_ref_fields)
    }

    pub fn create_field_layout<'a>(
        fields: impl IntoIterator<Item = (TypeDescription, &'a str, Option<usize>, Arc<LayoutManager>)>,
        layout: Layout,
        base_size: usize,
        base_alignment: usize,
    ) -> Result<FieldLayoutManager, TypeResolutionError> {
        let fields: Vec<_> = fields.into_iter().collect();

        let (mapping, total_size, max_alignment, gc_desc, has_ref_fields) = match layout {
            Layout::Automatic => {
                Self::place_fields_sequentially(fields, base_size, base_alignment, usize::MAX)
            }
            Layout::Sequential(s) => {
                let (packing_size, class_size) = match s {
                    None => (8, 0),
                    Some(SequentialLayout {
                        packing_size,
                        class_size,
                    }) => (if packing_size == 0 { 8 } else { packing_size }, class_size),
                };

                let (mapping, total_size, max_alignment, gc_desc, has_ref_fields) =
                    Self::place_fields_sequentially(
                        fields,
                        base_size,
                        base_alignment,
                        packing_size,
                    );

                (
                    mapping,
                    total_size.max(base_size + class_size),
                    max_alignment,
                    gc_desc,
                    has_ref_fields,
                )
            }
            Layout::Explicit(e) => {
                let mut mapping = hashbrown::HashMap::new();
                let mut gc_desc = GcDesc::default();
                let mut has_ref_fields = false;
                let mut max_alignment = base_alignment.max(1);
                let mut offset = base_size;
                let mut placed_fields: Vec<(usize, usize, Arc<LayoutManager>)> = Vec::new();

                for (owner, name, o, layout) in fields {
                    max_alignment = max_alignment.max(layout.alignment());
                    if layout.has_managed_ptrs() {
                        has_ref_fields = true;
                    }
                    match o {
                        None => {
                            return Err(TypeResolutionError::InvalidLayout(
                                "explicit field layout requires all fields to have defined offsets"
                                    .into(),
                            ));
                        }
                        Some(o) => {
                            let actual_offset = base_size + o;
                            let size = layout.size();
                            let actual_end = actual_offset + size.as_usize();

                            for (prev_start, prev_end, prev_layout) in &placed_fields {
                                let overlap = actual_offset < *prev_end && *prev_start < actual_end;
                                if overlap
                                    && (layout.is_or_contains_refs()
                                        || prev_layout.is_or_contains_refs())
                                {
                                    let same_range =
                                        actual_offset == *prev_start && actual_end == *prev_end;
                                    let both_gc_ptrs =
                                        layout.is_gc_ptr() && prev_layout.is_gc_ptr();

                                    if same_range && both_gc_ptrs {
                                        continue;
                                    }

                                    let type_name = owner.type_name();
                                    if type_name
                                        .contains("System.Runtime.CompilerServices.MethodTable")
                                    {
                                        trace!(
                                            "WARNING: Explicit field layout overlaps reference type fields in type '{}'. Field '{}' (offset {}) overlaps with previous field (range {}-{}). Ignoring.",
                                            type_name, name, actual_offset, prev_start, prev_end
                                        );
                                    } else {
                                        return Err(TypeResolutionError::InvalidLayout(
                                            format!(
                                                "explicit field layout overlaps reference type fields in type '{}'. Field '{}' (offset {}) overlaps with previous field (range {}-{}).",
                                                type_name, name, actual_offset, prev_start, prev_end
                                            )
                                            .into(),
                                        ));
                                    }
                                }
                            }
                            placed_fields.push((actual_offset, actual_end, layout.clone()));

                            Self::populate_gc_desc(&layout, actual_offset, &mut gc_desc);

                            mapping.insert(
                                FieldKey {
                                    owner,
                                    name: name.to_string(),
                                },
                                FieldLayout {
                                    position: ByteOffset::new(actual_offset),
                                    layout: layout.clone(),
                                },
                            );
                            offset = offset.max(actual_end);
                        }
                    };
                }
                let total_size = match e {
                    Some(ExplicitLayout { class_size, .. }) => (base_size + class_size).max(offset),
                    None => offset,
                };

                (mapping, total_size, max_alignment, gc_desc, has_ref_fields)
            }
        };

        if total_size > 0x1000_0000 {
            return Err(TypeResolutionError::MassiveAllocation(
                format!("massive field layout detected: {} bytes", total_size).into(),
            ));
        }

        Ok(FieldLayoutManager {
            fields: mapping,
            total_size,
            alignment: max_alignment,
            gc_desc,
            has_ref_fields,
        })
    }

    fn collect_fields<C, L>(
        resolver: &ResolverService<C, L>,
        td: TypeDescription,
        resolution: ResolutionS,
        generics: &GenericLookup,
        members: Members,
        include_base: bool,
    ) -> Result<FieldLayoutManager, TypeResolutionError>
    where
        C: crate::ResolverCacheAdapter,
        L: crate::ResolverLayoutAdapter,
    {
        let ancestors: Vec<_> = resolver.loader.ancestors(td).collect();

        let base_layout = if include_base && ancestors.len() > 1 {
            let (base_td, _) = &ancestors[1];
            // The generic parameters used to instantiate the base type come from
            // ancestors[0] (the current type's own extends clause), not from ancestors[1]
            // (which holds the base type's extends params for ITS parent).
            let (_, extends_generics) = &ancestors[0];
            let new_lookup = GenericLookup::new(
                extends_generics
                    .iter()
                    .map(|t| resolver.make_concrete(resolution, generics, *t))
                    .collect::<Result<Vec<_>, _>>()?,
            );

            Some(Self::collect_fields(
                resolver,
                *base_td,
                base_td.resolution,
                &new_lookup,
                members,
                include_base,
            )?)
        } else {
            None
        };

        let (base_size, base_alignment) = base_layout
            .as_ref()
            .map(|l| (l.total_size, l.alignment))
            .unwrap_or((0, 1));

        let mut current_type_fields = vec![];

        for (i, f) in td.definition().fields.iter().enumerate() {
            if f.static_member != (members == Members::Static) {
                continue;
            }

            let layout = match resolver
                .loader
                .support_slot_id_for_field(&td, f.name.as_ref())
            {
                // INVARIANT: F2.HandleValueOverride — only these three generated semantic IDs
                // select the GC-traced ObjectRef representation for `nint` metadata fields.
                // The registry maps field metadata only after exact declaring-descriptor
                // equality, so a same-named field in another assembly cannot enter this arm.
                Some(
                    RuntimeSlotId::RuntimeTypeHandleValue
                    | RuntimeSlotId::RuntimeFieldHandleValue
                    | RuntimeSlotId::RuntimeMethodHandleValue,
                ) => Arc::new(Scalar::ObjectRef.into()),
                // ECMA-335 §II.14.4.2: a managed pointer may be stored only in a byref-like
                // type, which itself lives only in locals, arguments and the evaluation stack.
                _ if f.by_ref && !resolver.is_byref_like(&td) => {
                    return Err(TypeResolutionError::InvalidLayout(
                        format!(
                            "ref field '{}' is declared by '{}', which is not a byref-like type",
                            f.name,
                            td.type_name()
                        )
                        .into(),
                    ));
                }
                _ if f.by_ref => Arc::new(Scalar::ManagedPtr.into()),
                _ => {
                    let t = resolver.get_field_type(
                        resolution,
                        generics,
                        FieldDescription::new(td, i),
                    )?;
                    resolver.type_layout_cached_with_lookup(t, resolution, generics)?
                }
            };

            current_type_fields.push((td, f.name.as_ref(), f.offset, layout));
        }

        let mut result = Self::create_field_layout(
            current_type_fields,
            match members {
                Members::Instance => td.definition().flags.layout,
                // The layout a type declares is that of its instances (ECMA-335 II.10.1.2). A
                // static field has no offset, also in a type with explicit layout.
                Members::Static => Layout::Automatic,
            },
            base_size,
            base_alignment,
        )?;

        if let Some(base_layout) = base_layout {
            for (key, field_layout) in base_layout.fields.clone() {
                result.fields.insert(key, field_layout);
            }
            result.gc_desc.merge(&base_layout.gc_desc);
            result.has_ref_fields |= base_layout.has_ref_fields;
        }

        if let Some(inline_len) = Self::inline_array_length(resolver, &td)
            && inline_len > 1
        {
            let mut first_field: Option<&FieldLayout> = None;
            for (key, field_layout) in &result.fields {
                if key.owner == td {
                    let is_earlier = match first_field {
                        None => true,
                        Some(current) => field_layout.position < current.position,
                    };
                    if is_earlier {
                        first_field = Some(field_layout);
                    }
                }
            }

            if let Some(field_layout) = first_field {
                let elem_size = field_layout.layout.size().as_usize();
                let base_offset = field_layout.position.as_usize();
                let inline_total = base_offset.saturating_add(elem_size.saturating_mul(inline_len));
                result.total_size = align_up(inline_total, result.alignment.max(1));

                if field_layout.layout.is_or_contains_refs() {
                    let mut inline_gc_desc = GcDesc::default();
                    for i in 0..inline_len {
                        let offset = base_offset.saturating_add(elem_size.saturating_mul(i));
                        Self::populate_gc_desc(&field_layout.layout, offset, &mut inline_gc_desc);
                    }
                    result.gc_desc = inline_gc_desc;
                    result.has_ref_fields = true;
                }
            }
        }

        Ok(result)
    }

    pub(crate) fn instance_fields_with_lookup<C, L>(
        resolver: &ResolverService<C, L>,
        td: TypeDescription,
        generics: &GenericLookup,
    ) -> Result<FieldLayoutManager, TypeResolutionError>
    where
        C: crate::ResolverCacheAdapter,
        L: crate::ResolverLayoutAdapter,
    {
        let include_base = !resolver.is_value_type(td)?;
        Self::collect_fields(
            resolver,
            td,
            td.resolution,
            generics,
            Members::Instance,
            include_base,
        )
    }

    pub(crate) fn static_fields_with_lookup<C, L>(
        resolver: &ResolverService<C, L>,
        td: TypeDescription,
        generics: &GenericLookup,
    ) -> Result<FieldLayoutManager, TypeResolutionError>
    where
        C: crate::ResolverCacheAdapter,
        L: crate::ResolverLayoutAdapter,
    {
        Self::collect_fields(
            resolver,
            td,
            td.resolution,
            generics,
            Members::Static,
            false,
        )
    }

    pub(crate) fn create_array_layout_with_lookup<C, L>(
        resolver: &ResolverService<C, L>,
        element: ConcreteType,
        length: usize,
        resolution: ResolutionS,
        generics: &GenericLookup,
    ) -> Result<ArrayLayoutManager, TypeResolutionError>
    where
        C: crate::ResolverCacheAdapter,
        L: crate::ResolverLayoutAdapter,
    {
        let element_layout =
            resolver.type_layout_cached_with_lookup(element, resolution, generics)?;
        if length > 0x4000_0000
            || (length > 0 && element_layout.size().as_usize() > usize::MAX / length)
        {
            return Err(TypeResolutionError::MassiveAllocation(
                format!(
                    "massive array allocation attempt: length={}, element_size={}",
                    length,
                    element_layout.size()
                )
                .into(),
            ));
        }

        Ok(ArrayLayoutManager {
            element_layout,
            length,
        })
    }
}

impl<C, L> ResolverService<C, L>
where
    C: crate::ResolverCacheAdapter,
    L: crate::ResolverLayoutAdapter,
{
    pub fn type_layout_cached<Ctx: ResolverExecutionContext>(
        &self,
        t: ConcreteType,
        ctx: &Ctx,
    ) -> Result<Arc<LayoutManager>, TypeResolutionError> {
        self.type_layout_cached_with_lookup(t, *ctx.resolution(), ctx.generics())
    }

    pub fn type_layout_cached_with_lookup(
        &self,
        t: ConcreteType,
        resolution: ResolutionS,
        generics: &GenericLookup,
    ) -> Result<Arc<LayoutManager>, TypeResolutionError> {
        let t = self.normalize_type(t)?;

        if let Some(cached) = self.layout.get_layout_cached(&t) {
            return Ok(cached);
        }

        let result = {
            let _profile = dotnet_profiler::activity(
                dotnet_profiler::Activity::Layout,
                dotnet_profiler::text(|| format!("{t:?}")),
            );
            Arc::new(self.type_layout_internal(t.clone(), resolution, generics)?)
        };
        self.layout.set_layout_cached(t, Arc::clone(&result));
        Ok(result)
    }

    pub fn instance_fields<Ctx: ResolverExecutionContext>(
        &self,
        td: TypeDescription,
        ctx: &Ctx,
    ) -> Result<FieldLayoutManager, TypeResolutionError> {
        self.instance_fields_with_lookup(td, ctx.generics())
    }

    pub fn instance_fields_with_lookup(
        &self,
        td: TypeDescription,
        generics: &GenericLookup,
    ) -> Result<FieldLayoutManager, TypeResolutionError> {
        LayoutFactory::instance_fields_with_lookup(self, td, generics)
    }

    pub fn instance_field_layout_cached<Ctx: ResolverExecutionContext>(
        &self,
        td: TypeDescription,
        ctx: &Ctx,
    ) -> Result<Arc<FieldLayoutManager>, TypeResolutionError> {
        self.instance_field_layout_cached_with_lookup(td, ctx.generics())
    }

    pub fn instance_field_layout_cached_with_lookup(
        &self,
        td: TypeDescription,
        generics: &GenericLookup,
    ) -> Result<Arc<FieldLayoutManager>, TypeResolutionError> {
        let key = (td, generics.clone());

        if let Some(cached) = self.layout.get_instance_field_layout_cached(&key) {
            return Ok(cached);
        }

        let result = Arc::new(self.instance_fields_with_lookup(td, &key.1)?);
        self.layout
            .set_instance_field_layout_cached(key, Arc::clone(&result));
        Ok(result)
    }

    pub fn static_fields<Ctx: ResolverExecutionContext>(
        &self,
        td: TypeDescription,
        ctx: &Ctx,
    ) -> Result<FieldLayoutManager, TypeResolutionError> {
        self.static_fields_with_lookup(td, ctx.generics())
    }

    pub fn static_fields_with_lookup(
        &self,
        td: TypeDescription,
        generics: &GenericLookup,
    ) -> Result<FieldLayoutManager, TypeResolutionError> {
        LayoutFactory::static_fields_with_lookup(self, td, generics)
    }

    pub fn create_array_layout<Ctx: ResolverExecutionContext>(
        &self,
        element: ConcreteType,
        length: usize,
        ctx: &Ctx,
    ) -> Result<ArrayLayoutManager, TypeResolutionError> {
        self.create_array_layout_with_lookup(element, length, *ctx.resolution(), ctx.generics())
    }

    pub fn create_array_layout_with_lookup(
        &self,
        element: ConcreteType,
        length: usize,
        resolution: ResolutionS,
        generics: &GenericLookup,
    ) -> Result<ArrayLayoutManager, TypeResolutionError> {
        LayoutFactory::create_array_layout_with_lookup(self, element, length, resolution, generics)
    }

    fn type_layout_internal(
        &self,
        t: ConcreteType,
        _resolution: ResolutionS,
        _generics: &GenericLookup,
    ) -> Result<LayoutManager, TypeResolutionError> {
        let resolution = t.resolution();

        Ok(match t.get() {
            BaseType::Boolean | BaseType::UInt8 => Scalar::UInt8.into(),
            BaseType::Int8 => Scalar::Int8.into(),
            BaseType::Char | BaseType::UInt16 => Scalar::UInt16.into(),
            BaseType::Int16 => Scalar::Int16.into(),
            BaseType::Int32 | BaseType::UInt32 => Scalar::Int32.into(),
            BaseType::Int64 | BaseType::UInt64 => Scalar::Int64.into(),
            BaseType::IntPtr
            | BaseType::UIntPtr
            | BaseType::FunctionPointer(_)
            | BaseType::ValuePointer(_, _) => Scalar::NativeInt.into(),
            BaseType::Float32 => Scalar::Float32.into(),
            BaseType::Float64 => Scalar::Float64.into(),
            BaseType::Type {
                value_kind: Some(ValueKind::ValueType),
                source,
            } => {
                let mut type_generics = vec![];
                let t = match source {
                    TypeSource::User(u) => self.locate_type(resolution, *u)?,
                    TypeSource::Generic { base, parameters } => {
                        type_generics = parameters.clone();
                        self.locate_type(resolution, *base)?
                    }
                };

                let name = t.type_name();
                trace!("Computing layout for: {}", name);
                if name == "System.TypedReference" {
                    return Err(TypeResolutionError::InvalidLayout(
                        "ECMA-335 typedref values may only occupy parameters and locals".into(),
                    ));
                }
                if name == "System.ByReference`1"
                    || name == "System.ReadOnlyByReference`1"
                    || name == "System.ByReference"
                    || name == "System.Runtime.CompilerServices.ByReference`1"
                    || name == "System.Runtime.CompilerServices.ReadOnlyByReference`1"
                {
                    return Ok(Scalar::ManagedPtr.into());
                }

                let new_lookup = GenericLookup::new(type_generics);

                if let Some(inner) = t.is_enum() {
                    (*self.type_layout_cached_with_lookup(
                        self.make_concrete(resolution, &new_lookup, inner)?,
                        resolution,
                        &new_lookup,
                    )?)
                    .clone()
                } else {
                    LayoutFactory::instance_fields_with_lookup(self, t, &new_lookup)?.into()
                }
            }
            BaseType::Type { .. }
            | BaseType::Object
            | BaseType::String
            | BaseType::Vector(_, _)
            | BaseType::Array(_, _) => Scalar::ObjectRef.into(),
        })
    }
}
