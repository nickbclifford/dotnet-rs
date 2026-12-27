use super::{
    BOUNDARY_ASSEMBLIES, IntrinsicRegistry, Major, MetadataSet, MethodIntrinsicId,
    boundary_metadata_sets, classify_intrinsic, declared_method_indices, effectively_public,
    is_extension_group, is_hardware_instruction_set_type, outermost_type_name,
};
use dotnet_assemblies::AssemblyLoader;
use dotnet_types::{
    TypeDescription,
    generics::GenericLookup,
    members::{FieldDescription, MethodDescription},
    resolution::ResolutionS,
};
use dotnetdll::{
    prelude::{
        Accessibility, BaseType, FieldReferenceParent, FieldSource, Instruction, Kind,
        MemberAccessibility, MemberType, MethodIndex, MethodReferenceParent, MethodSource,
        MethodType, ParameterType, ResolvedDebug, TypeSource, UserMethod, UserType,
    },
    resolved::members::VtableLayout,
};
use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet},
};

/// An index into [`ClassLibrary::methods`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct MethodId(usize);

/// A vertex of the call graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Vertex {
    /// This exact method runs.
    Body(MethodId),
    /// The slot this method declares is called through a receiver whose type is unknown.
    Dispatch(MethodId),
}

impl Vertex {
    fn method(self) -> MethodId {
        match self {
            Self::Body(id) | Self::Dispatch(id) => id,
        }
    }

    fn index(self) -> usize {
        match self {
            Self::Body(id) => id.0 * 2,
            Self::Dispatch(id) => id.0 * 2 + 1,
        }
    }
}

#[derive(Clone, Copy)]
struct Edge {
    to: Vertex,
    /// Leads from a slot to an override of the method that declares it.
    is_override: bool,
}

/// One way a virtual slot can be filled, usable once `owner` has instances.
#[derive(Clone, Copy)]
struct Implementation {
    declaration: MethodId,
    implementation: MethodId,
    owner: TypeDescription,
}

/// The method definitions of CoreLib and the support assembly, and how calls between them bind.
struct ClassLibrary<'a> {
    loader: &'a AssemblyLoader,
    corelib: ResolutionS,
    types: Vec<TypeDescription>,
    methods: Vec<MethodDescription>,
    ids: HashMap<(ResolutionS, MethodIndex), MethodId>,
    by_name: HashMap<TypeDescription, HashMap<&'static str, Vec<MethodId>>>,
    type_names: HashMap<TypeDescription, String>,
    by_type_name: HashMap<String, TypeDescription>,
    /// CoreLib types the support assembly replaces, with their replacements.
    stubbed: HashMap<TypeDescription, TypeDescription>,
    implementations: Vec<Implementation>,
    by_declaration: HashMap<MethodId, Vec<usize>>,
    by_owner: HashMap<TypeDescription, Vec<usize>>,
}

/// Unlike `TypeDescription::type_name`, names every encloser, so it is unique in an assembly.
fn full_type_name(ty: TypeDescription) -> String {
    let resolution = ty.resolution.definition();
    let mut definition = ty.definition();
    let mut name = definition.name.to_string();
    while let Some(encloser) = definition.encloser {
        definition = &resolution[encloser];
        name = format!("{}/{name}", definition.name);
    }
    match definition.namespace.as_deref() {
        Some(namespace) if !namespace.is_empty() => format!("{namespace}.{name}"),
        _ => name,
    }
}

impl<'a> ClassLibrary<'a> {
    fn new(loader: &'a AssemblyLoader, corelib: ResolutionS, support: ResolutionS) -> Self {
        let mut this = Self {
            loader,
            corelib,
            types: vec![],
            methods: vec![],
            ids: HashMap::new(),
            by_name: HashMap::new(),
            type_names: HashMap::new(),
            by_type_name: HashMap::new(),
            stubbed: HashMap::new(),
            implementations: vec![],
            by_declaration: HashMap::new(),
            by_owner: HashMap::new(),
        };
        for resolution in [corelib, support] {
            for (index, _) in resolution.definition().enumerate_type_definitions() {
                let ty = TypeDescription::new(resolution, index);
                this.types.push(ty);
                let raw = full_type_name(ty);
                let name = loader.canonical_type_name(&raw).to_owned();
                if resolution == corelib {
                    this.by_type_name.insert(name.clone(), ty);
                } else if let Some(original) = this.by_type_name.get(&name) {
                    this.stubbed.insert(*original, ty);
                }
                this.type_names.insert(ty, name);
                for member in declared_method_indices(&ty) {
                    let method = MethodDescription::new(ty, GenericLookup::default(), member);
                    let id = MethodId(this.methods.len());
                    this.ids.insert((resolution, method.method_index()), id);
                    this.by_name
                        .entry(ty)
                        .or_default()
                        .entry(method.method().name.as_ref())
                        .or_default()
                        .push(id);
                    this.methods.push(method);
                }
            }
        }
        this.collect_implementations();
        this
    }

    fn method(&self, id: MethodId) -> &MethodDescription {
        &self.methods[id.0]
    }

    fn named(&self, ty: TypeDescription, name: &str) -> &[MethodId] {
        self.by_name
            .get(&ty)
            .and_then(|members| members.get(name))
            .map_or(&[], Vec::as_slice)
    }

    fn locate(&self, resolution: ResolutionS, ty: UserType) -> Option<TypeDescription> {
        self.loader.locate_type(resolution, ty).ok()
    }

    /// A type's spelling, comparable between the two assemblies.
    fn render(&self, ty: &MethodType, resolution: ResolutionS, args: &[String]) -> String {
        let base = match ty {
            MethodType::TypeGeneric(index) => {
                return args
                    .get(*index)
                    .cloned()
                    .unwrap_or_else(|| format!("!{index}"));
            }
            MethodType::MethodGeneric(index) => return format!("!!{index}"),
            MethodType::Base(base) => base,
        };
        let user = |user: UserType| match self.locate(resolution, user) {
            Some(ty) => self
                .type_names
                .get(&ty)
                .cloned()
                .unwrap_or_else(|| full_type_name(ty)),
            None => user.type_name(resolution.definition()),
        };
        match &**base {
            BaseType::Type { source, .. } => match source {
                TypeSource::User(ty) => user(*ty),
                TypeSource::Generic { base, parameters } => format!(
                    "{}<{}>",
                    user(*base),
                    parameters
                        .iter()
                        .map(|p| self.render(p, resolution, args))
                        .collect::<Vec<_>>()
                        .join(",")
                ),
            },
            BaseType::Vector(_, element) => format!("{}[]", self.render(element, resolution, args)),
            BaseType::Array(element, shape) => {
                format!("{}[{}]", self.render(element, resolution, args), shape.rank)
            }
            BaseType::ValuePointer(_, Some(target)) => {
                format!("{}*", self.render(target, resolution, args))
            }
            BaseType::ValuePointer(_, None) => "void*".to_owned(),
            BaseType::FunctionPointer(_) => "fnptr".to_owned(),
            primitive => format!("{primitive:?}"),
        }
    }

    /// Everything but the name that selects an override, with the declaring type's generic
    /// parameters replaced by `args`.
    fn shape(&self, id: MethodId, args: &[String]) -> String {
        let method = self.method(id);
        let signature = method.signature();
        let resolution = method.resolution();
        self.signature_shape(
            signature,
            method.method().generic_parameters.len(),
            resolution,
            args,
        )
    }

    fn signature_shape(
        &self,
        signature: &dotnetdll::prelude::ManagedMethod<MethodType>,
        generic_arity: usize,
        resolution: ResolutionS,
        args: &[String],
    ) -> String {
        let parameter = |ty: &ParameterType<MethodType>| match ty {
            ParameterType::Value(ty) => self.render(ty, resolution, args),
            ParameterType::Ref(ty) => format!("{}&", self.render(ty, resolution, args)),
            ParameterType::TypedReference => "typedref".to_owned(),
        };
        format!(
            "{}{generic_arity}({}){}",
            if signature.instance { "I" } else { "S" },
            signature
                .parameters
                .iter()
                .map(|p| parameter(&p.1))
                .collect::<Vec<_>>()
                .join(","),
            signature
                .return_type
                .1
                .as_ref()
                .map_or_else(|| "void".to_owned(), parameter)
        )
    }

    fn base(&self, ty: TypeDescription, args: &[String]) -> Option<(TypeDescription, Vec<String>)> {
        self.instantiate(ty.definition().extends.as_ref()?, ty.resolution, args)
    }

    fn instantiate(
        &self,
        source: &TypeSource<MemberType>,
        resolution: ResolutionS,
        args: &[String],
    ) -> Option<(TypeDescription, Vec<String>)> {
        let (base, parameters) = match source {
            TypeSource::User(base) => (*base, vec![]),
            TypeSource::Generic { base, parameters } => (
                *base,
                parameters
                    .iter()
                    .map(|p| self.render(&MethodType::from(p.clone()), resolution, args))
                    .collect(),
            ),
        };
        Some((self.locate(resolution, base)?, parameters))
    }

    /// Appends every interface `ty` declares, directly or through another interface.
    fn interfaces(
        &self,
        ty: TypeDescription,
        args: &[String],
        out: &mut Vec<(TypeDescription, Vec<String>)>,
    ) {
        for (_, source) in &ty.definition().implements {
            if let Some(interface) = self.instantiate(source, ty.resolution, args)
                && !out.contains(&interface)
            {
                out.push(interface.clone());
                self.interfaces(interface.0, &interface.1, out);
            }
        }
    }

    fn is_interface(ty: TypeDescription) -> bool {
        matches!(ty.definition().flags.kind, Kind::Interface)
    }

    fn is_value_type(&self, ty: TypeDescription) -> bool {
        self.base(ty, &[]).is_some_and(|(base, _)| {
            matches!(
                self.type_names.get(&base).map(String::as_str),
                Some("System.ValueType" | "System.Enum")
            )
        }) && self.type_names.get(&ty).map(String::as_str) != Some("System.Enum")
    }

    /// Records every override and interface implementation, matched the way the CLR matches them:
    /// `.override` entries first, then name and signature with the bases' type arguments applied.
    fn collect_implementations(&mut self) {
        let mut found = Vec::new();
        for &ty in &self.types {
            let definition = ty.definition();
            let identity = (0..definition.generic_parameters.len())
                .map(|index| format!("!{index}"))
                .collect::<Vec<_>>();

            let mut explicit = HashSet::new();
            for entry in &definition.overrides {
                if let ([declaration], [implementation]) = (
                    self.resolve(ty.resolution, entry.declaration).as_slice(),
                    self.resolve(ty.resolution, entry.implementation).as_slice(),
                ) {
                    explicit.insert(*declaration);
                    found.push(Implementation {
                        declaration: *declaration,
                        implementation: *implementation,
                        owner: ty,
                    });
                }
            }
            if Self::is_interface(ty) {
                continue;
            }

            let mut chain = vec![(ty, identity)];
            while let Some(base) = self.base(chain.last().unwrap().0, &chain.last().unwrap().1) {
                chain.push(base);
            }

            for member in declared_method_indices(&ty) {
                let method = MethodDescription::new(ty, GenericLookup::default(), member);
                let metadata = method.method();
                if !metadata.virtual_member
                    || matches!(metadata.vtable_layout, VtableLayout::NewSlot)
                    || !method.signature().instance
                {
                    continue;
                }
                let id = self.ids[&(ty.resolution, method.method_index())];
                let shape = self.shape(id, &chain[0].1);
                'bases: for (base, args) in &chain[1..] {
                    for &candidate in self.named(*base, &metadata.name) {
                        let declared = self.method(candidate).method();
                        if declared.virtual_member && self.shape(candidate, args) == shape {
                            found.push(Implementation {
                                declaration: candidate,
                                implementation: id,
                                owner: ty,
                            });
                            if matches!(declared.vtable_layout, VtableLayout::NewSlot) {
                                break 'bases;
                            }
                        }
                    }
                }
            }

            let mut interfaces = Vec::new();
            self.interfaces(ty, &chain[0].1, &mut interfaces);
            for (interface, args) in interfaces {
                for member in declared_method_indices(&interface) {
                    let method =
                        MethodDescription::new(interface, GenericLookup::default(), member);
                    if !method.method().virtual_member {
                        continue;
                    }
                    let Some(&declaration) =
                        self.ids.get(&(interface.resolution, method.method_index()))
                    else {
                        continue;
                    };
                    if explicit.contains(&declaration) {
                        continue;
                    }
                    let mut shape = None;
                    let implementation = chain.iter().find_map(|(class, class_args)| {
                        self.named(*class, &method.method().name)
                            .iter()
                            .copied()
                            .find(|&candidate| {
                                self.method(candidate).method().accessibility
                                    == MemberAccessibility::Access(Accessibility::Public)
                                    && self.shape(candidate, class_args)
                                        == *shape
                                            .get_or_insert_with(|| self.shape(declaration, &args))
                            })
                    });
                    if let Some(implementation) = implementation {
                        found.push(Implementation {
                            declaration,
                            implementation,
                            owner: ty,
                        });
                    }
                }
            }
        }
        for (index, entry) in found.iter().enumerate() {
            self.by_declaration
                .entry(entry.declaration)
                .or_default()
                .push(index);
            self.by_owner.entry(entry.owner).or_default().push(index);
        }
        self.implementations = found;
    }

    /// The support assembly's version of a method of a type it replaces.
    fn replacement(&self, id: MethodId) -> Option<MethodId> {
        let method = self.method(id);
        let stub = *self.stubbed.get(&method.parent)?;
        let shape = self.shape(id, &[]);
        self.named(stub, &method.method().name)
            .iter()
            .copied()
            .find(|&candidate| self.shape(candidate, &[]) == shape)
    }

    /// The type whose members a token on `ty` names; `None` for arrays, pointers and parameters.
    fn user_type(&self, ty: &MethodType, resolution: ResolutionS) -> Option<TypeDescription> {
        let MethodType::Base(base) = ty else {
            return None;
        };
        let primitive = match &**base {
            BaseType::Type { source, .. } => {
                let (TypeSource::User(base) | TypeSource::Generic { base, .. }) = source;
                return self.locate(resolution, *base);
            }
            BaseType::Boolean => "Boolean",
            BaseType::Char => "Char",
            BaseType::Int8 => "SByte",
            BaseType::UInt8 => "Byte",
            BaseType::Int16 => "Int16",
            BaseType::UInt16 => "UInt16",
            BaseType::Int32 => "Int32",
            BaseType::UInt32 => "UInt32",
            BaseType::Int64 => "Int64",
            BaseType::UInt64 => "UInt64",
            BaseType::Float32 => "Single",
            BaseType::Float64 => "Double",
            BaseType::IntPtr => "IntPtr",
            BaseType::UIntPtr => "UIntPtr",
            BaseType::Object => "Object",
            BaseType::String => "String",
            _ => return None,
        };
        self.by_type_name
            .get(&format!("System.{primitive}"))
            .copied()
    }

    /// The method definitions a token can name; more than one only if the overload is ambiguous.
    fn resolve(&self, resolution: ResolutionS, method: UserMethod) -> Vec<MethodId> {
        match method {
            UserMethod::Definition(index) => {
                let parent = TypeDescription::new(resolution, index.parent_type());
                // `locate_method` sends these two types' definitions to their support stubs.
                if self.stubbed.contains_key(&parent)
                    && matches!(
                        self.type_names[&parent].as_str(),
                        "System.RuntimeType" | "System.Array"
                    )
                    && let Ok(target) = self.loader.locate_method(
                        resolution,
                        method,
                        &GenericLookup::default(),
                        None,
                    )
                {
                    return vec![self.ids[&(target.resolution(), target.method_index())]];
                }
                vec![self.ids[&(resolution, index)]]
            }
            UserMethod::Reference(index) => {
                let definition = resolution.definition();
                let reference = &definition[index];
                let MethodReferenceParent::Type(parent) = &reference.parent else {
                    return vec![];
                };
                let Some(mut ty) = self.user_type(parent, resolution) else {
                    return vec![];
                };
                let Ok(signature) = definition.method_ref_signature(index) else {
                    return vec![];
                };
                loop {
                    let candidates = self
                        .named(ty, &reference.name)
                        .iter()
                        .copied()
                        .filter(|&id| {
                            let candidate = self.method(id).signature();
                            candidate.instance == signature.instance
                                && candidate.parameters.len() == signature.parameters.len()
                        })
                        .collect::<Vec<_>>();
                    if candidates.len() > 1 {
                        let exact = candidates
                            .iter()
                            .copied()
                            .filter(|&id| {
                                let arity = self.method(id).method().generic_parameters.len();
                                self.shape(id, &[])
                                    == self.signature_shape(signature, arity, resolution, &[])
                            })
                            .collect::<Vec<_>>();
                        return if exact.is_empty() { candidates } else { exact };
                    }
                    if !candidates.is_empty() {
                        return candidates;
                    }
                    // A support stub leaves the members it does not declare to CoreLib.
                    if ty.resolution != self.corelib
                        && let Some(name) = self.type_names.get(&ty)
                        && let Some(original) = self.by_type_name.get(name)
                    {
                        ty = *original;
                        continue;
                    }
                    match self.base(ty, &[]) {
                        Some((base, _)) => ty = base,
                        None => return vec![],
                    }
                }
            }
        }
    }
}

/// Who implements a native, which decides what the VM does when a call gets to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Provider {
    /// The CLR itself: an `InternalCall`, or an import from the pseudo-library `QCall`. With no
    /// handler, the first ends the VM with "no body in executing method" and the second throws
    /// `DllNotFoundException`, because no such library exists.
    Runtime,
    /// A shared library shipped next to CoreLib. `dotnet-pinvoke` loads it and calls the export.
    Library(&'static str),
}

/// How the shortest path from a root gets to a vertex.
struct Step {
    from: Option<Vertex>,
    /// Overrides chosen by receiver type, then calls. Compared in that order, so a path that
    /// needs no assumption about the receiver wins over a shorter one that does.
    cost: (usize, usize),
}

/// Natives of one provider that belong to the same managed type.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct ClusterKey {
    provider: Provider,
    owner: String,
}

/// The part of the call graph that public CoreLib methods can reach.
struct Reachability<'a> {
    library: ClassLibrary<'a>,
    registry: IntrinsicRegistry,
    roots: Vec<MethodId>,
    /// Outgoing edges, by [`Vertex::index`].
    edges: Vec<Vec<Edge>>,
    /// The same edges reversed, by the index of the vertex they lead to.
    callers: Vec<Vec<Edge>>,
    reached: Vec<bool>,
    work: Vec<Vertex>,
    /// Types that can have instances, with their base types.
    live: HashSet<TypeDescription>,
    hooked: usize,
    natives: BTreeSet<MethodId>,
    /// `[Intrinsic]` bodies that only a JIT can run and that have no handler.
    placeholders: BTreeSet<MethodId>,
    /// CoreLib call tokens this analysis could not bind to one definition.
    unresolved: BTreeSet<String>,
}

impl<'a> Reachability<'a> {
    fn new(metadata: &'a MetadataSet) -> Self {
        // Not `resolutions[0]`, a separate parse of the same file: the support assembly's
        // references resolve to the loader's own copy.
        let corelib = metadata
            .loader
            .get_assembly(BOUNDARY_ASSEMBLIES[0])
            .unwrap();
        let support = metadata
            .loader
            .get_assembly(dotnet_assemblies::SUPPORT_ASSEMBLY)
            .unwrap();
        let library = ClassLibrary::new(&metadata.loader, corelib, support);
        let vertices = library.methods.len() * 2;
        let mut this = Self {
            library,
            registry: IntrinsicRegistry::initialize(),
            roots: vec![],
            edges: vec![vec![]; vertices],
            callers: vec![vec![]; vertices],
            reached: vec![false; vertices],
            work: vec![],
            live: HashSet::new(),
            hooked: 0,
            natives: BTreeSet::new(),
            placeholders: BTreeSet::new(),
            unresolved: BTreeSet::new(),
        };
        // Value types need no `newobj`, and the VM creates support objects itself.
        for ty in this.library.types.clone() {
            if ty.resolution == support
                || ClassLibrary::is_interface(ty)
                || this.library.is_value_type(ty)
            {
                this.make_live(ty);
            }
        }
        for id in (0..this.library.methods.len()).map(MethodId) {
            let method = this.library.method(id);
            if method.resolution() != corelib
                || method.method().accessibility
                    != MemberAccessibility::Access(Accessibility::Public)
                || !effectively_public(&corelib, method.parent.index)
                || is_extension_group(&method.parent, &metadata.loader)
            {
                continue;
            }
            // User code that names a replaced type gets the replacement's member if it has one.
            let id = this.library.replacement(id).unwrap_or(id);
            let method = this.library.method(id);
            let parent = method.parent;
            if method.method().name == ".ctor" && !parent.definition().flags.abstract_type {
                this.make_live(parent);
            }
            this.roots.push(id);
            this.reach(this.dispatch_vertex(id));
        }
        while let Some(vertex) = this.work.pop() {
            match vertex {
                Vertex::Dispatch(id) => this.visit_dispatch(id),
                Vertex::Body(id) => this.visit_body(id),
            }
        }
        this
    }

    /// What a call through a receiver of unknown type gets to, public roots included.
    fn dispatch_vertex(&self, id: MethodId) -> Vertex {
        if self.library.method(id).method().virtual_member {
            Vertex::Dispatch(id)
        } else {
            Vertex::Body(id)
        }
    }

    fn reach(&mut self, vertex: Vertex) {
        if !std::mem::replace(&mut self.reached[vertex.index()], true) {
            self.work.push(vertex);
        }
    }

    fn edge(&mut self, from: Vertex, to: Vertex, is_override: bool) {
        self.edges[from.index()].push(Edge { to, is_override });
        self.callers[to.index()].push(Edge {
            to: from,
            is_override,
        });
        self.reach(to);
    }

    fn make_live(&mut self, ty: TypeDescription) {
        // The VM creates the replacement, never the CoreLib type.
        if self.library.stubbed.contains_key(&ty) {
            return;
        }
        let mut next = Some(ty);
        while let Some(ty) = next {
            if !self.live.insert(ty) {
                break;
            }
            for index in self.library.by_owner.get(&ty).cloned().unwrap_or_default() {
                let entry = self.library.implementations[index];
                if self.reached[Vertex::Dispatch(entry.declaration).index()] {
                    self.add_implementation(entry);
                }
            }
            next = self.library.base(ty, &[]).map(|(base, _)| base);
        }
    }

    fn add_implementation(&mut self, entry: Implementation) {
        // An interface method's implementation can itself be overridden.
        let to = self.dispatch_vertex(entry.implementation);
        self.edge(Vertex::Dispatch(entry.declaration), to, true);
    }

    fn visit_dispatch(&mut self, id: MethodId) {
        if !self.library.method(id).method().abstract_member {
            self.edge(Vertex::Dispatch(id), Vertex::Body(id), false);
        }
        let entries = self.library.by_declaration.get(&id).cloned();
        for index in entries.unwrap_or_default() {
            let entry = self.library.implementations[index];
            if self.live.contains(&entry.owner) {
                self.add_implementation(entry);
            }
        }
    }

    fn visit_body(&mut self, id: MethodId) {
        let vertex = Vertex::Body(id);
        let method = self.library.method(id).clone();
        let metadata = method.method();
        // Reachable only behind an `IsSupported` that answers `false`.
        if is_hardware_instruction_set_type(&outermost_type_name(&method.parent)) {
            return;
        }
        // `method_initialization_target` runs a precise initializer before looking for a hook.
        if !method.parent.before_field_init()
            && metadata.name != ".cctor"
            && (!method.signature().instance
                || metadata.name == ".ctor"
                || self.library.is_value_type(method.parent))
        {
            self.initializer(vertex, method.parent);
        }
        let intrinsic = classify_intrinsic(&method, self.library.loader, Some(&self.registry));
        let native = metadata.pinvoke.is_some() || metadata.internal_call;
        match intrinsic.map(|found| found.handler) {
            Some(MethodIntrinsicId::Missing) | None if native => {
                self.natives.insert(id);
                return;
            }
            Some(MethodIntrinsicId::Missing) => {
                self.placeholders.insert(id);
                return;
            }
            Some(_) => {
                self.hooked += 1;
                return;
            }
            None => {}
        }
        // Abstract methods, and delegate members the VM runs itself.
        let Some(body) = method.body() else { return };
        let resolution = method.resolution();
        for instruction in &body.instructions {
            match instruction {
                Instruction::Call { param0, .. }
                | Instruction::LoadMethodPointer(param0)
                | Instruction::Jump(param0) => {
                    for target in self.targets(resolution, param0) {
                        self.edge(vertex, Vertex::Body(target), false);
                    }
                }
                Instruction::CallVirtual { param0, .. }
                | Instruction::CallVirtualTail(param0)
                | Instruction::LoadVirtualMethodPointer { param0, .. } => {
                    for target in self.targets(resolution, param0) {
                        self.edge(vertex, self.dispatch_vertex(target), false);
                    }
                }
                Instruction::CallConstrained(ty, source)
                | Instruction::CallConstrainedTail(ty, source)
                | Instruction::CallVirtualConstrained(ty, source)
                | Instruction::CallVirtualConstrainedTail(ty, source) => {
                    for target in self.targets(resolution, source) {
                        let to = self.constrained_target(target, ty, resolution);
                        self.edge(vertex, to, false);
                    }
                }
                Instruction::NewObject(user) => {
                    for target in self.targets(resolution, &MethodSource::User(*user)) {
                        self.make_live(self.library.method(target).parent);
                        self.edge(vertex, Vertex::Body(target), false);
                    }
                }
                // CoreLib instantiates types it names this way through `RuntimeType`.
                Instruction::LoadTokenType(ty) => {
                    if let Some(ty) = self.library.user_type(ty, resolution) {
                        self.make_live(ty);
                    }
                }
                Instruction::LoadStaticField { param0, .. }
                | Instruction::LoadStaticFieldAddress(param0)
                | Instruction::StoreStaticField { param0, .. } => {
                    self.static_field(vertex, param0, resolution);
                }
                _ => {}
            }
        }
    }

    fn targets(&mut self, resolution: ResolutionS, source: &MethodSource) -> Vec<MethodId> {
        let user = match source {
            MethodSource::User(user) => *user,
            MethodSource::Generic(generic) => generic.base,
        };
        let targets = self.library.resolve(resolution, user);
        if targets.len() != 1 && resolution == self.library.corelib {
            // The runtime supplies array accessors, so they have no definition.
            let on_array = matches!(user, UserMethod::Reference(index)
                if matches!(&resolution.definition()[index].parent,
                    MethodReferenceParent::Type(ty)
                        if self.library.user_type(ty, resolution).is_none()));
            if !on_array {
                self.unresolved.insert(format!(
                    "{} ({} candidates)",
                    user.show(resolution.definition()),
                    targets.len()
                ));
            }
        }
        targets
    }

    fn constrained_target(
        &self,
        target: MethodId,
        constraint: &MethodType,
        resolution: ResolutionS,
    ) -> Vertex {
        let mut next = self.library.user_type(constraint, resolution);
        while let Some(ty) = next {
            let entries = self.library.by_declaration.get(&target);
            if let Some(entry) = entries
                .into_iter()
                .flatten()
                .map(|&index| self.library.implementations[index])
                .find(|entry| entry.owner == ty)
            {
                // Only a value type is exactly the receiver's type.
                return if self.library.is_value_type(ty) {
                    Vertex::Body(entry.implementation)
                } else {
                    self.dispatch_vertex(entry.implementation)
                };
            }
            next = self.library.base(ty, &[]).map(|(base, _)| base);
        }
        self.dispatch_vertex(target)
    }

    fn initializer(&mut self, from: Vertex, ty: TypeDescription) {
        for id in self.library.named(ty, ".cctor").to_vec() {
            self.edge(from, Vertex::Body(id), false);
        }
    }

    fn static_field(&mut self, from: Vertex, field: &FieldSource, resolution: ResolutionS) {
        let definition = resolution.definition();
        let (parent, name) = match field {
            FieldSource::Definition(index) => (
                Some(TypeDescription::new(resolution, index.parent_type())),
                &definition[*index].name,
            ),
            FieldSource::Reference(index) => {
                let reference = &definition[*index];
                let parent = match &reference.parent {
                    FieldReferenceParent::Type(ty) => self.library.user_type(ty, resolution),
                    FieldReferenceParent::Module(_) => None,
                };
                (parent, &reference.name)
            }
        };
        let Some(parent) = parent else { return };
        let fields = &parent.definition().fields;
        let hooked = fields
            .iter()
            .position(|field| field.name == *name)
            .is_some_and(|index| {
                let field = FieldDescription::new(parent, index);
                self.registry
                    .get_field(&field, self.library.loader)
                    .is_some()
            });
        if !hooked {
            self.initializer(from, parent);
        }
    }

    /// The shortest path from any root to each reached vertex, as its last step.
    fn shortest_paths(&self) -> HashMap<Vertex, Step> {
        let mut steps = HashMap::new();
        let mut heap = BinaryHeap::new();
        for &root in &self.roots {
            heap.push(Reverse((0usize, 0usize, self.dispatch_vertex(root), None)));
        }
        while let Some(Reverse((overrides, length, vertex, from))) = heap.pop() {
            if steps.contains_key(&vertex) {
                continue;
            }
            let cost = (overrides, length);
            steps.insert(vertex, Step { from, cost });
            for edge in &self.edges[vertex.index()] {
                if !steps.contains_key(&edge.to) {
                    heap.push(Reverse((
                        overrides + usize::from(edge.is_override),
                        length + 1,
                        edge.to,
                        Some(vertex),
                    )));
                }
            }
        }
        steps
    }

    fn name(&self, id: MethodId) -> String {
        let method = self.library.method(id);
        format!(
            "{}::{}",
            self.library.type_names[&method.parent],
            method.method().name
        )
    }

    /// The shortest path to `last`, then `native` if that is another method.
    fn show_path(&self, steps: &HashMap<Vertex, Step>, last: Vertex, native: MethodId) -> String {
        let mut path = vec![native];
        let mut next = Some(last);
        while let Some(vertex) = next {
            if path.last() != Some(&vertex.method()) {
                path.push(vertex.method());
            }
            next = steps[&vertex].from;
        }
        path.iter()
            .rev()
            .map(|&id| self.name(id))
            .collect::<Vec<_>>()
            .join(" -> ")
    }

    fn identity(&self, id: MethodId) -> String {
        let method = self.library.method(id);
        let signature = method.signature().show(method.resolution().definition());
        format!("{} {signature}", self.name(id))
    }

    fn provider(&self, id: MethodId) -> Provider {
        let method = self.library.method(id);
        match &method.method().pinvoke {
            None => Provider::Runtime,
            Some(import) => {
                let definition = method.resolution().definition();
                match definition[import.import_scope].name.as_ref() {
                    "QCall" => Provider::Runtime,
                    library => Provider::Library(library),
                }
            }
        }
    }

    /// The top-level types a native belongs to: its own, or for the shared import holder
    /// `Interop` each type that calls into it. Each comes with its call site nearest a root.
    fn owners(&self, native: MethodId, steps: &HashMap<Vertex, Step>) -> BTreeMap<String, Vertex> {
        let mut owners = BTreeMap::<_, Vertex>::new();
        let mut seen = HashSet::new();
        let mut work = vec![Vertex::Body(native)];
        while let Some(vertex) = work.pop() {
            if !seen.insert(vertex) {
                continue;
            }
            let owner = outermost_type_name(&self.library.method(vertex.method()).parent);
            if owner == "Interop" {
                work.extend(self.callers(vertex, false));
                continue;
            }
            let owner = self.library.loader.canonical_type_name(&owner).to_owned();
            let nearest = owners.entry(owner).or_insert(vertex);
            if (steps[&vertex].cost, vertex) < (steps[nearest].cost, *nearest) {
                *nearest = vertex;
            }
        }
        assert!(!owners.is_empty(), "no owner for {}", self.identity(native));
        owners
    }

    /// Reached natives by owner, each with the owner's call site nearest a root.
    fn clusters(
        &self,
        steps: &HashMap<Vertex, Step>,
    ) -> BTreeMap<ClusterKey, Vec<(MethodId, Vertex)>> {
        let mut clusters = BTreeMap::<_, Vec<_>>::new();
        for &native in &self.natives {
            let provider = self.provider(native);
            for (owner, call_site) in self.owners(native, steps) {
                clusters
                    .entry(ClusterKey { provider, owner })
                    .or_default()
                    .push((native, call_site));
            }
        }
        clusters
    }

    /// How many roots reach any of `call_sites`, with or without the edges from a slot to its
    /// overrides. The larger number says little: an override of `Object.ToString` or
    /// `IDisposable.Dispose` puts most of CoreLib within reach of most roots.
    fn count_roots(&self, call_sites: &[(MethodId, Vertex)], overrides: bool) -> usize {
        let mut reaches = vec![false; self.edges.len()];
        let mut work = call_sites
            .iter()
            .map(|&(_, vertex)| vertex)
            .collect::<Vec<_>>();
        while let Some(vertex) = work.pop() {
            if !std::mem::replace(&mut reaches[vertex.index()], true) {
                work.extend(self.callers(vertex, overrides));
            }
        }
        let roots = self.roots.iter();
        roots
            .filter(|&&id| reaches[self.dispatch_vertex(id).index()])
            .count()
    }

    fn callers(&self, vertex: Vertex, overrides: bool) -> impl Iterator<Item = Vertex> {
        self.callers[vertex.index()]
            .iter()
            .filter(move |caller| overrides || !caller.is_override)
            .map(|caller| caller.to)
    }
}

const RUNTIME: Provider = Provider::Runtime;
const SYSTEM: Provider = Provider::Library("libSystem.Native");
const GLOBALIZATION: Provider = Provider::Library("libSystem.Globalization.Native");
const HOSTPOLICY: Provider = Provider::Library("libhostpolicy");

/// Clusters that public CoreLib methods are known to reach: provider, owner, the one major that has
/// it (`None` for every checked major), and the managed API to hook so that nothing does.
const KNOWN_CLUSTERS: &[(Provider, &str, Option<Major>, &str)] = &[
    (
        RUNTIME,
        "Internal.VersionResilientHashCode",
        None,
        "TypeMapping lookups: supply the maps from VM metadata at TypeMapping.GetOrCreate{External,Proxy}TypeMapping",
    ),
    (
        RUNTIME,
        "Microsoft.Win32.SafeHandles.SafeWaitHandle",
        Some(Major::Net10),
        "SafeWaitHandle.ReleaseHandle: give VM wait objects their own release. VM events pass ownsHandle: false, so they do not get here",
    ),
    (
        RUNTIME,
        "System.AppContext",
        Some(Major::Net11),
        "AppDomain.FirstChanceException add accessor (AppContext.SetFirstChanceExceptionHandler)",
    ),
    (
        RUNTIME,
        "System.Array",
        None,
        "Array.CreateInstance (all overloads) and the typed fast paths of Array.BinarySearch/IndexOf/LastIndexOf/Reverse/Sort",
    ),
    (
        RUNTIME,
        "System.Buffer",
        None,
        "Array.SetValue(object, params int[]) and Buffer.BulkMoveWithWriteBarrier",
    ),
    (
        RUNTIME,
        "System.Delegate",
        None,
        "Delegate.CreateDelegate, for the overloads that bind by name or to a MethodInfo with loose signatures",
    ),
    (
        RUNTIME,
        "System.Diagnostics.Debugger",
        None,
        "Debugger.Break, Launch, IsLogging and NotifyOfCrossThreadDependency, answered like the hooked IsAttached",
    ),
    (
        RUNTIME,
        "System.Diagnostics.StackTrace",
        None,
        "StackTrace and StackFrame constructors: build StackFrame objects from VM frames",
    ),
    (
        RUNTIME,
        "System.Diagnostics.Tracing.EventPipeInternal",
        None,
        "the public EventSource and EventListener members; what sits behind the hooked EventSource.IsSupported counts here but does not run",
    ),
    (
        RUNTIME,
        "System.Diagnostics.Tracing.NativeRuntimeEventSource",
        None,
        "NativeRuntimeEventSource's event methods; their callers ask the hooked EventSource.IsEnabled first",
    ),
    (
        RUNTIME,
        "System.Diagnostics.Tracing.XplatEventLogger",
        None,
        "EventSource.Write; XplatEventLogger is created only if the hooked IsEventSourceLoggingEnabled says so",
    ),
    (
        RUNTIME,
        "System.Environment",
        None,
        "Environment.GetEnvironmentVariables, SetEnvironmentVariable, Exit and ExitCode",
    ),
    (RUNTIME, "System.Exception", None, "Exception.TargetSite"),
    (
        RUNTIME,
        "System.GC",
        None,
        "the public GC methods that forward to these natives (GetTotalMemory, CollectionCount, GetGeneration, AllocateArray, AddMemoryPressure, TryStartNoGCRegion, ...)",
    ),
    (
        RUNTIME,
        "System.IO.FileLoadException",
        None,
        "FileLoadException.Message (FormatFileLoadExceptionMessage)",
    ),
    (
        RUNTIME,
        "System.IO.Stream",
        None,
        "Stream.HasOverriddenBeginEndRead and HasOverriddenBeginEndWrite: a method table question the VM can answer",
    ),
    (
        RUNTIME,
        "System.IO.Win32Marshal",
        Some(Major::Net10),
        "the Mutex, Semaphore and EventWaitHandle members that report Win32 errors; goes away with hooks on those",
    ),
    (
        RUNTIME,
        "System.ModuleHandle",
        None,
        "Module.Resolve{Type,Method,Field} and ModuleHandle.Resolve*Handle; RuntimeType.GetMethodBase for the module type",
    ),
    (
        RUNTIME,
        "System.Reflection.Assembly",
        None,
        "Assembly.GetEntryAssembly and GetExecutingAssembly",
    ),
    (
        RUNTIME,
        "System.Reflection.CustomAttribute",
        None,
        "MemberInfo.GetCustomAttributes and IsDefined on CoreLib's Runtime*Info and Runtime*Builder types: return support reflection objects instead",
    ),
    (
        RUNTIME,
        "System.Reflection.Emit.RuntimeAssemblyBuilder",
        None,
        "AssemblyBuilder.DefineDynamicAssembly: every other Emit cluster needs its result",
    ),
    (
        RUNTIME,
        "System.Reflection.Emit.RuntimeModuleBuilder",
        None,
        "AssemblyBuilder.DefineDynamicAssembly, or the abstract ModuleBuilder surface with a VM subclass",
    ),
    (
        RUNTIME,
        "System.Reflection.Emit.RuntimeTypeBuilder",
        None,
        "AssemblyBuilder.DefineDynamicAssembly, or the abstract TypeBuilder surface with a VM subclass",
    ),
    (
        RUNTIME,
        "System.Reflection.Metadata.AssemblyExtensions",
        None,
        "AssemblyExtensions.TryGetRawMetadata",
    ),
    (
        RUNTIME,
        "System.Reflection.Metadata.MetadataUpdater",
        None,
        "MetadataUpdater.IsSupported (false) and ApplyUpdate",
    ),
    (
        RUNTIME,
        "System.Reflection.MetadataImport",
        None,
        "the reflection entry points that produce CoreLib Runtime*Info objects (MethodBase.GetCurrentMethod, ModuleHandle.Resolve*): return support reflection objects instead",
    ),
    (
        RUNTIME,
        "System.Reflection.MethodBase",
        None,
        "MethodBase.GetCurrentMethod()",
    ),
    (
        RUNTIME,
        "System.Reflection.RuntimeAssembly",
        None,
        "TypeNameResolver.GetType, Assembly.Load and the RuntimeAssembly name accessors, beside the hooked RuntimeAssembly.GetType and GetName",
    ),
    (
        RUNTIME,
        "System.Reflection.TypeNameResolver",
        None,
        "Type.GetType overloads that end in TypeNameResolver.GetType",
    ),
    (
        RUNTIME,
        "System.Runtime.CompilerServices.CastHelpers",
        None,
        "Array.SetValue(object, params int[]) and RuntimeHelpers.Box; casts in IL never get here",
    ),
    (
        RUNTIME,
        "System.Runtime.CompilerServices.MethodTable",
        None,
        "Array.SetValue(object, params int[]), RuntimeHelpers.Box and TypedReference.ToObject",
    ),
    (
        RUNTIME,
        "System.Runtime.CompilerServices.RuntimeHelpers",
        None,
        "the public RuntimeHelpers methods themselves; GetHashCode should be hooked instead of TryGetHashCode, whose non-zero answer is all that keeps GetHashCodeSlow from running",
    ),
    (
        RUNTIME,
        "System.Runtime.CompilerServices.TypeHandle",
        None,
        "Array.ConstrainedCopy, ConstructorInvoker.Create and MethodInvoker.Create",
    ),
    (
        RUNTIME,
        "System.Runtime.ControlledExecution",
        None,
        "ControlledExecution.Run",
    ),
    (
        RUNTIME,
        "System.Runtime.DependentHandle",
        None,
        "DependentHandle's constructor and Dispose; the hooked InternalAlloc and InternalFree are all that keep the GC-transition path from running",
    ),
    (
        RUNTIME,
        "System.Runtime.GCFrameRegistration",
        None,
        "ConstructorInvoker.Invoke and MethodInvoker.Invoke",
    ),
    (
        RUNTIME,
        "System.Runtime.GCSettings",
        None,
        "the GCSettings properties",
    ),
    (
        RUNTIME,
        "System.Runtime.InteropServices.ComWrappers",
        None,
        "ComWrappers' public methods; the VM has no COM object model to put behind them yet",
    ),
    (
        RUNTIME,
        "System.Runtime.InteropServices.GCHandle",
        None,
        "RuntimeType.InitializeCache: keep CoreLib from using RuntimeType's native cache (see RuntimeTypeHandle)",
    ),
    (
        RUNTIME,
        "System.Runtime.InteropServices.Marshal",
        None,
        "the public Marshal methods (GetDelegateForFunctionPointer, GetFunctionPointerForDelegate, StructureToPtr, PtrToStructure, GetExceptionForHR, Prelink, ...)",
    ),
    (
        RUNTIME,
        "System.Runtime.InteropServices.NativeLibrary",
        None,
        "NativeLibrary.Load, TryLoad, GetExport and Free, on top of dotnet-pinvoke's NativeLibraries",
    ),
    (
        RUNTIME,
        "System.Runtime.InteropServices.TrackerObjectManager",
        None,
        "ComWrappers' public methods (see ComWrappers)",
    ),
    (
        RUNTIME,
        "System.Runtime.InteropServices.TypeMapLazyDictionary",
        None,
        "TypeMapping.GetOrCreate{External,Proxy}TypeMapping",
    ),
    (
        RUNTIME,
        "System.Runtime.JitInfo",
        None,
        "the public JitInfo methods",
    ),
    (
        RUNTIME,
        "System.Runtime.Loader.AssemblyLoadContext",
        None,
        "AssemblyLoadContext's public methods, on top of the VM's AssemblyLoader",
    ),
    (
        RUNTIME,
        "System.RuntimeFieldHandle",
        None,
        "TypedReference.MakeTypedReference",
    ),
    (
        RUNTIME,
        "System.RuntimeMethodHandle",
        None,
        "RuntimeType.GetMethodBase and MethodBase.GetMethodFromHandle: return support reflection objects, so CoreLib's Runtime*Info types never exist",
    ),
    (
        RUNTIME,
        "System.RuntimeTypeHandle",
        None,
        "Type.IsVisible, RuntimeType.InitializeCache, RuntimeHelpers.Box and the ArraySortHelper<TKey, TValue> default",
    ),
    (
        RUNTIME,
        "System.Signature",
        None,
        "MethodInvoker.Create and ParameterInfo's custom modifier queries",
    ),
    (
        RUNTIME,
        "System.String",
        None,
        "String(sbyte*, int, int, Encoding); the other constructors are hooked",
    ),
    (
        RUNTIME,
        "System.StubHelpers.MngdNativeArrayMarshaler",
        Some(Major::Net10),
        "the object-taking Marshal.Read* and Write* overloads (Marshal.ReadValueSlow and WriteValueSlow)",
    ),
    (
        RUNTIME,
        "System.Threading.EventWaitHandle",
        Some(Major::Net10),
        "EventWaitHandle's named constructors: CreateEventCore is hooked only for unnamed events",
    ),
    (
        RUNTIME,
        "System.Threading.Interlocked",
        None,
        "Interlocked.MemoryBarrierProcessWide",
    ),
    (
        RUNTIME,
        "System.Threading.Monitor",
        Some(Major::Net10),
        "Monitor.TryEnter(object) and LockContentionCount",
    ),
    (
        RUNTIME,
        "System.Threading.Mutex",
        Some(Major::Net10),
        "Mutex's constructors, OpenExisting and ReleaseMutex",
    ),
    (
        RUNTIME,
        "System.Threading.Semaphore",
        Some(Major::Net10),
        "Semaphore's constructors, OpenExisting and Release",
    ),
    (
        RUNTIME,
        "System.Threading.Thread",
        None,
        "Thread's public members beside the hooked ones: UnsafeStart(object), constructors with maxStackSize, Priority, ThreadState and Interrupt",
    ),
    (
        RUNTIME,
        "System.Threading.WaitHandle",
        Some(Major::Net10),
        "WaitHandle.WaitAny, WaitAll and SignalAndWait",
    ),
    (
        RUNTIME,
        "System.TypeLoadException",
        None,
        "TypeLoadException.Message (SetMessageField)",
    ),
    (
        GLOBALIZATION,
        "System.Globalization.CalendarData",
        None,
        "CalendarData.LoadCalendarDataFromSystemCore, GetCalendarsCore and EnumCalendarInfo",
    ),
    (
        GLOBALIZATION,
        "System.Globalization.CompareInfo",
        None,
        "CompareInfo's *Core methods (CompareStringCore, IndexOfCore, GetSortKeyCore, ...)",
    ),
    (
        GLOBALIZATION,
        "System.Globalization.CultureData",
        None,
        "CultureData.InitCultureDataCore and GetLocaleInfoCore",
    ),
    (
        GLOBALIZATION,
        "System.Globalization.GlobalizationMode",
        None,
        "GlobalizationMode.Invariant and the ICU load in its Settings",
    ),
    (
        GLOBALIZATION,
        "System.Globalization.IdnMapping",
        None,
        "IdnMapping.GetAscii and GetUnicode",
    ),
    (
        GLOBALIZATION,
        "System.Globalization.JapaneseCalendar",
        None,
        "JapaneseCalendar.GetEraInfo",
    ),
    (
        GLOBALIZATION,
        "System.Globalization.Normalization",
        None,
        "String.IsNormalized and Normalize",
    ),
    (
        GLOBALIZATION,
        "System.Globalization.OrdinalCasing",
        None,
        "OrdinalCasing.ToUpper",
    ),
    (
        GLOBALIZATION,
        "System.Globalization.TextInfo",
        None,
        "TextInfo.ChangeCaseCore",
    ),
    (
        GLOBALIZATION,
        "System.TimeZoneInfo",
        None,
        "TimeZoneInfo.GetDisplayName and the Windows/IANA id conversions",
    ),
    (
        SYSTEM,
        "Internal.Console",
        None,
        "Internal.Console.Write and Internal.Console.Error.Write",
    ),
    (
        SYSTEM,
        "Microsoft.Win32.SafeHandles.SafeFileHandle",
        None,
        "SafeFileHandle.Open and ReleaseHandle",
    ),
    (
        SYSTEM,
        "System.AppDomain",
        None,
        "Environment.CpuUsage and AppDomain.MonitoringTotalProcessorTime",
    ),
    (
        SYSTEM,
        "System.Collections.Generic.RandomizedStringEqualityComparer",
        None,
        "Interop.GetRandomBytes, called here for the hash seed",
    ),
    (SYSTEM, "System.DateTime", None, "DateTime.UtcNow"),
    (
        SYSTEM,
        "System.Diagnostics.DebugProvider",
        None,
        "DebugProvider.WriteCore",
    ),
    (
        SYSTEM,
        "System.Diagnostics.Stopwatch",
        None,
        "Stopwatch.GetTimestamp",
    ),
    (
        SYSTEM,
        "System.Environment",
        None,
        "the public Environment members (CurrentDirectory, GetFolderPath, MachineName, ProcessId, TickCount64, UserName, ...)",
    ),
    (SYSTEM, "System.Guid", None, "Guid.NewGuid"),
    (
        SYSTEM,
        "System.HashCode",
        None,
        "Interop.GetRandomBytes, called here for the hash seed",
    ),
    (
        SYSTEM,
        "System.IO.AutoReleaseFileLock",
        Some(Major::Net11),
        "SharedMemoryManager's file lock, reached through named mutexes: hook Mutex's constructors",
    ),
    (
        SYSTEM,
        "System.IO.Directory",
        None,
        "Directory.CreateTempSubdirectory",
    ),
    (
        SYSTEM,
        "System.IO.DriveInfoInternal",
        None,
        "Directory.GetLogicalDrives",
    ),
    (
        SYSTEM,
        "System.IO.Enumeration.FileSystemEnumerator`1",
        None,
        "FileSystemEnumerator.MoveNext and its directory handle",
    ),
    (
        SYSTEM,
        "System.IO.FileStatus",
        None,
        "the internal FileStatus struct behind File and FileSystemInfo attributes and times",
    ),
    (
        SYSTEM,
        "System.IO.FileSystem",
        None,
        "the internal FileSystem class behind File and Directory",
    ),
    (
        SYSTEM,
        "System.IO.MemoryMappedFileHolder",
        Some(Major::Net11),
        "named mutexes: hook Mutex's constructors",
    ),
    (
        SYSTEM,
        "System.IO.Path",
        None,
        "Path.Exists, GetFullPath, GetTempFileName and GetRandomFileName",
    ),
    (
        SYSTEM,
        "System.IO.PersistedFiles",
        None,
        "PersistedFiles.GetHomeDirectory, behind TimeZoneInfo and Environment.GetFolderPath",
    ),
    (
        SYSTEM,
        "System.IO.RandomAccess",
        None,
        "RandomAccess.ReadAtOffset, WriteAtOffset and their scatter/gather forms",
    ),
    (
        SYSTEM,
        "System.IO.SharedMemoryHelpers",
        Some(Major::Net11),
        "named mutexes: hook Mutex's constructors",
    ),
    (
        SYSTEM,
        "System.IO.SharedMemoryId",
        Some(Major::Net11),
        "named mutexes: hook Mutex's constructors",
    ),
    (
        SYSTEM,
        "System.IO.SharedMemoryProcessDataHeader`1",
        Some(Major::Net11),
        "named mutexes: hook Mutex's constructors",
    ),
    (
        SYSTEM,
        "System.IO.Strategies.FileStreamHelpers",
        None,
        "FileStreamHelpers.Seek, Lock, Unlock and FlushToDisk",
    ),
    (
        SYSTEM,
        "System.IO.Strategies.UnixFileStreamStrategy",
        Some(Major::Net11),
        "FileStream.SafeFileHandle, which moves the OS file offset first",
    ),
    // `Marvin.GenerateSeed` has a handler in fuzzing builds.
    #[cfg(not(feature = "fuzzing"))]
    (
        SYSTEM,
        "System.Marvin",
        None,
        "Marvin.GenerateSeed, hooked only for fuzzing",
    ),
    (
        SYSTEM,
        "System.Random",
        None,
        "Random's seed (Interop.GetRandomBytes)",
    ),
    (
        SYSTEM,
        "System.Runtime.InteropServices.Marshal",
        None,
        "Marshal.AllocHGlobal, FreeHGlobal, ReAllocHGlobal, GetLastSystemError and GetPInvokeErrorMessage",
    ),
    (
        SYSTEM,
        "System.Runtime.InteropServices.NativeLibrary",
        None,
        "NativeLibrary (see the Runtime entry); .NET 11 moved most of it here from QCalls",
    ),
    (
        SYSTEM,
        "System.Runtime.InteropServices.NativeMemory",
        None,
        "NativeMemory's allocation methods",
    ),
    (
        SYSTEM,
        "System.Runtime.InteropServices.PosixSignalRegistration",
        None,
        "PosixSignalRegistration.Create: native signal threads call back into managed code",
    ),
    (
        SYSTEM,
        "System.Runtime.InteropServices.RuntimeInformation",
        None,
        "RuntimeInformation.OSArchitecture and OSDescription",
    ),
    (
        SYSTEM,
        "System.Threading.Lock",
        Some(Major::Net10),
        "Lock.TryEnterSlow's thread id",
    ),
    (
        SYSTEM,
        "System.Threading.LowLevelMonitor",
        None,
        "WaitHandle, Mutex, Semaphore, EventWaitHandle and Thread.Interrupt: .NET 11's WaitSubsystem blocks in this monitor, where the VM sees no safepoint. .NET 10 reaches only its Dispose",
    ),
    (
        SYSTEM,
        "System.Threading.NamedMutexProcessDataBase",
        Some(Major::Net11),
        "named mutexes: hook Mutex's constructors",
    ),
    (
        SYSTEM,
        "System.Threading.NamedMutexProcessDataWithPThreads",
        Some(Major::Net11),
        "named mutexes: hook Mutex's constructors",
    ),
    (
        SYSTEM,
        "System.TimeZoneInfo",
        None,
        "TimeZoneInfo.Local (the /etc/localtime link)",
    ),
    (
        HOSTPOLICY,
        "System.Runtime.Loader.AssemblyDependencyResolver",
        None,
        "AssemblyDependencyResolver's constructor, on top of the VM's deps.json reader",
    ),
];

/// Execution should not reach a CoreLib native: hooks belong on the managed API above it. This
/// test lists the places where one can be reached, and fails when a new one appears.
///
/// It walks a static call graph from every effectively-public CoreLib method and stops at methods
/// `classify_intrinsic` has a handler for and at hardware instruction-set members. Bodies from the
/// support assembly take part, in place of the CoreLib members they replace. What ends the walk
/// without a handler is a native, whether the VM fails on it ([`Provider::Runtime`]) or
/// `dotnet-pinvoke` runs it ([`Provider::Library`]).
///
/// How calls bind:
/// - `call`, `newobj`, `ldftn` and `jmp` reach exactly their target. Taking a method's address
///   counts as calling it, which stands in for delegate invocation and `calli`.
/// - `callvirt`, `ldvirtftn` and public virtual roots reach the declared method and every override
///   or interface implementation in a type that can have instances (rapid type analysis): one with
///   a public constructor, a reached `newobj` or `ldtoken`, a value type, or a support type. A
///   `constrained.` call on a known value type reaches only that type's implementation.
/// - Generic methods and types are analysed once, uninstantiated.
/// - A precise static constructor runs with the calls that trigger it, even hooked ones, and any
///   static constructor with an access to its type's static fields, as in the VM.
///
/// So it over-approximates: a branch that the VM never takes, such as code behind the hooked
/// `EventSource.IsSupported`, still counts. It misses calls made through reflection and calls the
/// VM itself makes into managed code.
///
/// Entries name a cluster, not a method: around 400 natives per major are reachable, and one type's
/// natives nearly always need the same hook. The cost is that another native in a listed type goes
/// unnoticed; a new type or a new library does not. Run with `--no-capture` for every
/// native and a shortest path to it.
#[test]
fn reachable_natives_are_known() {
    let mut failures = Vec::new();
    for metadata in &boundary_metadata_sets() {
        let major = metadata.major;
        let label = format!(".NET {}", major.name());
        let graph = Reachability::new(metadata);
        let steps = graph.shortest_paths();
        let clusters = graph.clusters(&steps);
        assert!(!clusters.is_empty(), "{label}: no natives reached");
        for token in &graph.unresolved {
            failures.push(format!("{label}: unresolved call token: {token}"));
        }

        let mut unseen = KNOWN_CLUSTERS
            .iter()
            .filter(|(_, _, only, _)| only.is_none_or(|only| only == major))
            .map(|&(provider, owner, _, boundary)| {
                let owner = owner.to_owned();
                (ClusterKey { provider, owner }, boundary)
            })
            .collect::<BTreeMap<_, _>>();
        for (key, natives) in &clusters {
            let boundary = unseen.remove(key);
            let mut report = format!(
                "{label}: {:?} {}: {} natives, reached by {} roots, {} without an override",
                key.provider,
                key.owner,
                natives.len(),
                graph.count_roots(natives, true),
                graph.count_roots(natives, false)
            );
            for &(native, call_site) in natives {
                report.push_str(&format!(
                    "\n    {}\n        {}",
                    graph.identity(native),
                    graph.show_path(&steps, call_site, native)
                ));
            }
            println!("{report}");
            match boundary {
                None => failures.push(format!("unlisted: {report}")),
                Some(boundary) if boundary.trim().is_empty() => {
                    failures.push(format!("{label}: no boundary named for {key:?}"));
                }
                Some(_) => {}
            }
        }
        for key in unseen.keys() {
            failures.push(format!("{label}: stale entry: {key:?}"));
        }

        // Not natives, but just as fatal, and below the reach of
        // `non_runnable_public_intrinsics_are_handled` because they are not public.
        for &id in &graph.placeholders {
            println!(
                "{label}: JIT placeholder {}\n        {}",
                graph.identity(id),
                graph.show_path(&steps, Vertex::Body(id), id)
            );
        }
        println!(
            "reachable_natives_are_known: {label} metadata {}: {} methods, {} roots, {} reached, {} hooked stops, {} natives in {} clusters",
            metadata.directory.display(),
            graph.library.methods.len(),
            graph.roots.len(),
            (0..graph.library.methods.len())
                .filter(|&id| graph.reached[Vertex::Body(MethodId(id)).index()])
                .count(),
            graph.hooked,
            graph.natives.len(),
            clusters.len(),
        );
    }
    assert!(
        failures.is_empty(),
        "public CoreLib methods and KNOWN_CLUSTERS disagree on which natives can be reached. For \
         an unlisted one, hook the managed API above it, or list it and name that API:\n{}",
        failures.join("\n")
    );
}
