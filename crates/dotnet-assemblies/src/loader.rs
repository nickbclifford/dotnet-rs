#![allow(unexpected_cfgs)]
use crate::{
    error::AssemblyLoadError,
    host::{
        HostError, derive_managed_probing_paths, derive_native_search_dirs,
        nuget_global_packages_dir, parse_deps_json, parse_runtimeconfig,
        resolve_framework_from_runtimeconfig,
    },
    support_contract::SupportSlotRegistry,
};
use dashmap::DashMap;
use dotnet_types::{
    TypeDescription, WellKnown,
    comparer::TypeComparer,
    generics::{ConcreteType, GenericLookup},
    members::MethodDescription,
    resolution::{MetadataArena, ResolutionS},
};
use dotnet_utils::sync::{AtomicU64, Mutex, RwLock};
use dotnetdll::prelude::*;
use gc_arena::static_collect;
use hashbrown::DefaultHashBuilder;
use std::{
    collections::HashMap,
    fs,
    hash::Hash,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) const SUPPORT_LIBRARY: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/support.dll"));
pub const SUPPORT_ASSEMBLY: &str = "__dotnetrs_support";

#[derive(Debug, Clone, Copy, Default)]
pub struct BindingRedirect {
    pub from_version_start: Version,
    pub from_version_end: Version,
    pub to_version: Version,
}

impl BindingRedirect {
    pub fn matches(&self, version: &Version) -> bool {
        version_ge(version, &self.from_version_start) && version_ge(&self.from_version_end, version)
    }
}

pub fn versions_equal(v1: &Version, v2: &Version) -> bool {
    v1.major == v2.major
        && v1.minor == v2.minor
        && v1.build == v2.build
        && v1.revision == v2.revision
}

pub fn version_ge(v1: &Version, v2: &Version) -> bool {
    if v1.major > v2.major {
        return true;
    }
    if v1.major < v2.major {
        return false;
    }
    if v1.minor > v2.minor {
        return true;
    }
    if v1.minor < v2.minor {
        return false;
    }
    if v1.build > v2.build {
        return true;
    }
    if v1.build < v2.build {
        return false;
    }
    v1.revision >= v2.revision
}

pub fn parse_version(s: &str) -> Option<Version> {
    let parts: Vec<_> = s.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    Some(Version {
        major: parts[0].parse().ok()?,
        minor: parts[1].parse().ok()?,
        build: parts[2].parse().ok()?,
        revision: parts[3].parse().ok()?,
    })
}

#[inline]
fn cache_map_len<K, V, S>(map: &DashMap<K, V, S>) -> usize
where
    K: Eq + Hash,
    S: std::hash::BuildHasher + Clone,
{
    // `DashMap::len` locks all shards; centralize use for cache metrics call paths.
    map.len()
}

pub struct AssemblyLoader {
    pub(crate) assembly_root: String,
    pub(crate) external: RwLock<HashMap<String, Option<ResolutionS>>>,
    pub(crate) probing_paths: DashMap<String, PathBuf>,
    pub(crate) native_search_dirs: RwLock<Vec<PathBuf>>,
    /// Mapping of canonical BCL names (e.g., "System.Delegate") to their implementation
    /// in the support library (e.g., "DotnetRs.Delegate").
    pub(crate) stubs: HashMap<String, TypeDescription>,
    /// Reverse mapping from support library type names to their canonical BCL names.
    /// Used for name normalization during intrinsic dispatch.
    /// E.g., "DotnetRs.Delegate" → "System.Delegate"
    pub(crate) reverse_stubs: HashMap<String, String>,
    /// Validated ABI slots exposed to runtime consumers through
    /// [`SupportSlotOps`](crate::support_contract::SupportSlotOps).
    pub(crate) support_slot_registry: SupportSlotRegistry,
    /// Lazily resolved descriptors indexed by [`WellKnown`] discriminant.
    pub(crate) wkt_table: Vec<std::sync::OnceLock<TypeDescription>>,
    /// String-keyed cache reserved for runtime-provided corlib names.
    pub(crate) dynamic_corlib_cache: DashMap<String, TypeDescription>,
    pub(crate) type_cache: DashMap<(ResolutionS, UserType), TypeDescription>,
    pub(crate) method_cache: DashMap<
        (ResolutionS, UserMethod, GenericLookup, Option<ConcreteType>),
        MethodDescription,
        DefaultHashBuilder,
    >,
    pub type_cache_hits: AtomicU64,
    pub type_cache_misses: AtomicU64,
    pub method_cache_hits: AtomicU64,
    pub method_cache_misses: AtomicU64,
    /// Owns the metadata of every assembly this loader parses or registers. Descriptors do not
    /// keep it alive: dropping the loader frees it, and descriptors must not be used after that
    /// (`F9.MetadataArenaOutlivesDescriptors`).
    pub(crate) metadata: Arc<MetadataArena>,
    /// The one-assembly arenas of DynamicMethods registered with
    /// [`Self::register_dynamic_assembly`]. They live as long as the loader; nothing evicts them.
    pub(crate) dynamic_arenas: Mutex<Vec<Arc<MetadataArena>>>,
    pub(crate) redirects: DashMap<String, Vec<BindingRedirect>>,
    pub(crate) strict_versioning: bool,
    /// `ReadOptions` applied to every assembly parsed via `load_resolution_from_file`.
    /// Defaults to lazy bodies/attributes with eager method signatures; see `default_read_options`.
    pub(crate) read_options: ReadOptions,
}

/// The default parse options. A VM run typically executes only a fraction of the
/// methods in a loaded assembly, so deferring body, property-signature and attribute decoding
/// avoids parsing metadata that is never touched. Property signatures can be read through
/// `Resolution::property_signature`; the VM's reflection paths use accessor signatures.
///
/// Under Miri, metadata heap strings and blobs are copied into owned values. Thousands of live
/// borrows into one input buffer make Tree Borrows checks super-linear (dotnetdll 0.4.0
/// measured `p00_smoke` at 271 s borrowed vs 35 s owned); native runs keep zero-copy parsing.
pub fn default_read_options() -> ReadOptions {
    ReadOptions::new()
        .with_lazy_method_bodies(true)
        .with_lazy_method_signatures(false)
        .with_lazy_property_signatures(true)
        .with_lazy_attributes(true)
        .with_own_heap_values(cfg!(miri))
}
static_collect!(AssemblyLoader);

// Keep auto-traits field-derived because no-MT compat locks are deliberately not thread-safe.

impl AssemblyLoader {
    #[inline]
    fn redirects_snapshot(&self, name: &str) -> Option<Vec<BindingRedirect>> {
        // Clone redirect rules so the DashMap guard is dropped before later cache operations.
        let redirects = self.redirects.get(name)?;
        Some(redirects.value().clone())
    }

    pub fn new(assembly_root: String) -> Result<Self, AssemblyLoadError> {
        Self::new_with_read_options(assembly_root, default_read_options())
    }

    /// Creates a loader with initial parse options applied before the embedded support assembly
    /// and any assemblies loaded during initialization are parsed.
    ///
    /// Support-library method signatures are lazy except constructors, which are retained for
    /// attribute decoding; its attributes are distributed eagerly for schema validation. Other
    /// options apply to support and later assemblies. [`Self::new`] uses production defaults.
    pub fn new_with_read_options(
        assembly_root: String,
        read_options: ReadOptions,
    ) -> Result<Self, AssemblyLoadError> {
        let resolutions: HashMap<_, _> = fs::read_dir(&assembly_root)?
            .filter_map(|e| {
                let name = e.ok()?.file_name();
                let path = Path::new(&name);
                if path.extension()? == "dll" {
                    Some((path.file_stem()?.to_string_lossy().into_owned(), None))
                } else {
                    None
                }
            })
            .collect();

        Self::new_internal(assembly_root, resolutions, read_options)
    }

    /// Creates a new `AssemblyLoader` without scanning the assembly root for DLLs.
    /// This is useful for testing or when all assemblies are registered manually.
    pub fn new_bare(assembly_root: String) -> Result<Self, AssemblyLoadError> {
        Self::new_internal(assembly_root, HashMap::new(), default_read_options())
    }

    pub fn new_from_host(
        entrypoint: &Path,
        nuget_global: Option<&Path>,
    ) -> Result<Self, HostError> {
        let runtimeconfig_path = entrypoint.with_extension("runtimeconfig.json");
        let config = parse_runtimeconfig(&runtimeconfig_path)?;

        let framework_dir =
            resolve_framework_from_runtimeconfig(&config, None).ok_or_else(|| {
                HostError::ResolveFramework {
                    runtimeconfig_path: runtimeconfig_path.clone(),
                }
            })?;

        let loader = Self::new(framework_dir.to_string_lossy().into_owned()).map_err(|source| {
            HostError::CreateAssemblyLoader {
                framework_dir: framework_dir.clone(),
                source,
            }
        })?;

        let app_dir = entrypoint.parent().unwrap_or_else(|| Path::new("."));
        loader
            .add_scan_root(app_dir)
            .map_err(|source| HostError::AddScanRoot {
                app_dir: app_dir.to_path_buf(),
                source,
            })?;
        loader.register_native_search_dir(app_dir.to_path_buf());

        let deps_json_path = entrypoint.with_extension("deps.json");
        if deps_json_path.exists() {
            let deps = parse_deps_json(&deps_json_path)?;
            let nuget_global_dir = nuget_global
                .map(Path::to_path_buf)
                .unwrap_or_else(nuget_global_packages_dir);

            for (assembly_name, assembly_path) in
                derive_managed_probing_paths(&deps, &nuget_global_dir)
            {
                loader.register_probing_path(&assembly_name, assembly_path);
            }

            for native_dir in derive_native_search_dirs(&deps, &nuget_global_dir) {
                loader.register_native_search_dir(native_dir);
            }
        }

        Ok(loader)
    }

    fn new_internal(
        assembly_root: String,
        resolutions: HashMap<String, Option<ResolutionS>>,
        read_options: ReadOptions,
    ) -> Result<Self, AssemblyLoadError> {
        let mut this = Self {
            assembly_root,
            external: RwLock::new(resolutions),
            probing_paths: DashMap::new(),
            native_search_dirs: RwLock::new(Vec::new()),
            stubs: HashMap::new(),
            reverse_stubs: HashMap::new(),
            support_slot_registry: SupportSlotRegistry::default(),
            wkt_table: std::iter::repeat_with(std::sync::OnceLock::new)
                .take(WellKnown::COUNT)
                .collect(),
            dynamic_corlib_cache: DashMap::new(),
            type_cache: DashMap::new(),
            method_cache: DashMap::with_hasher(DefaultHashBuilder::default()),
            type_cache_hits: AtomicU64::new(0),
            type_cache_misses: AtomicU64::new(0),
            method_cache_hits: AtomicU64::new(0),
            method_cache_misses: AtomicU64::new(0),
            metadata: Arc::new(MetadataArena::new()),
            dynamic_arenas: Mutex::new(Vec::new()),
            redirects: DashMap::new(),
            strict_versioning: std::env::var("DOTNET_STRICT_VERSIONING").is_ok(),
            read_options,
        };

        this.add_support_library()?;
        this.load_redirects()?;
        Ok(this)
    }

    pub fn get_root(&self) -> &str {
        &self.assembly_root
    }

    pub fn register_native_search_dir(&self, dir: PathBuf) {
        let mut native_search_dirs = self.native_search_dirs.write();
        if native_search_dirs.contains(&dir) {
            return;
        }

        native_search_dirs.push(dir);
    }

    pub fn native_search_dirs(&self) -> Vec<PathBuf> {
        self.native_search_dirs.read().clone()
    }

    /// Returns the canonical (System.*) name for a stubbed type,
    /// or the input unchanged for non-stub types.
    pub fn canonical_type_name<'a>(&'a self, name: &'a str) -> &'a str {
        self.reverse_stubs
            .get(name)
            .map(|s| s.as_str())
            .unwrap_or(name)
    }

    pub fn load_resolution_from_file(
        &self,
        path: impl AsRef<Path>,
    ) -> Result<ResolutionS, AssemblyLoadError> {
        crate::resolution::load_resolution_core(path, &self.metadata, self.read_options)
    }

    pub fn set_strict_versioning(&mut self, strict: bool) {
        self.strict_versioning = strict;
    }

    /// Returns the `ReadOptions` applied to assemblies parsed by this loader.
    pub fn read_options(&self) -> ReadOptions {
        self.read_options
    }

    /// Overrides the `ReadOptions` used for subsequent `load_resolution_from_file` calls.
    /// Primarily a benchmarking/diagnostics knob for comparing lazy vs eager decoding.
    pub fn set_read_options(&mut self, options: ReadOptions) {
        self.read_options = options;
    }

    pub fn register_probing_path(&self, name: &str, path: PathBuf) {
        let mut external = self.external.write();
        if external.contains_key(name) {
            return;
        }

        self.probing_paths.insert(name.to_string(), path);
        external.insert(name.to_string(), None);
    }

    pub fn add_scan_root(&self, root: &Path) -> Result<(), AssemblyLoadError> {
        for entry in fs::read_dir(root)? {
            let path = entry?.path();
            if path.extension().is_some_and(|ext| ext == "dll")
                && let Some(name) = path
                    .file_stem()
                    .map(|stem| stem.to_string_lossy().into_owned())
            {
                self.register_probing_path(&name, path);
            }
        }

        Ok(())
    }

    pub fn load_redirects(&self) -> Result<(), AssemblyLoadError> {
        // Miri's isolation mode blocks all filesystem syscalls (including `statx` from
        // `Path::exists`). Since no `redirects.txt` will be present in Miri test
        // environments, returning early is semantically identical to the normal
        // "file not found → Ok(())" path and keeps Miri coverage unblocked.
        #[cfg(miri)]
        return Ok(());

        #[cfg(not(miri))]
        {
            let mut file = PathBuf::from(&self.assembly_root);
            file.push("redirects.txt");
            if !file.exists() {
                return Ok(());
            }

            let content = fs::read_to_string(file)?;

            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() || line.starts_with('#') {
                    continue;
                }

                let parts: Vec<_> = line.split_whitespace().collect();
                if parts.len() != 3 {
                    continue; // Skip invalid lines
                }

                let name = parts[0];
                let range: Vec<_> = parts[1].split('-').collect();
                if range.len() != 2 {
                    continue;
                }

                if let (Some(start), Some(end), Some(to)) = (
                    parse_version(range[0]),
                    parse_version(range[1]),
                    parse_version(parts[2]),
                ) {
                    let redirect = BindingRedirect {
                        from_version_start: start,
                        from_version_end: end,
                        to_version: to,
                    };
                    self.redirects
                        .entry(name.to_string())
                        .or_default()
                        .push(redirect);
                }
            }

            Ok(())
        }
    }

    fn load_and_register(
        &self,
        name: &str,
        check_exists: bool,
    ) -> Result<ResolutionS, AssemblyLoadError> {
        let _profile = dotnet_profiler::activity(
            dotnet_profiler::Activity::AssemblyLoad,
            dotnet_profiler::text(|| name.to_owned()),
        );
        let probing_path = self
            .probing_paths
            .get(name)
            .map(|path| path.value().clone());

        let file = probing_path.clone().unwrap_or_else(|| {
            let mut file = PathBuf::from(&self.assembly_root);
            file.push(format!("{name}.dll"));
            file
        });

        if check_exists && !file.exists() {
            if probing_path.is_some() {
                return Err(AssemblyLoadError::FileNotFound(
                    format!("could not find assembly {name} at {}", file.display()).into(),
                ));
            }

            return Err(AssemblyLoadError::FileNotFound(
                format!(
                    "could not find assembly {name} in root {}",
                    self.assembly_root
                )
                .into(),
            ));
        }

        let resolution = self.load_resolution_from_file(file)?;
        match &resolution.assembly {
            None => Err(AssemblyLoadError::InvalidFormat(
                "no assembly present in external module".into(),
            )),
            Some(a) => {
                let mut external = self.external.write();
                // Multiple threads may have parsed the same assembly concurrently. Publish and
                // return one resolution so types from all callers share metadata identity.
                let winner = external
                    .get(a.name.as_ref())
                    .and_then(Clone::clone)
                    .or_else(|| external.get(name).and_then(Clone::clone))
                    .unwrap_or(resolution.clone());
                external.insert(a.name.to_string(), Some(winner.clone()));
                if a.name.as_ref() != name {
                    external.insert(name.to_string(), Some(winner.clone()));
                }
                Ok(winner)
            }
        }
    }

    pub fn get_assembly(&self, name: &str) -> Result<ResolutionS, AssemblyLoadError> {
        self.get_assembly_with_version(name, None)
    }

    pub fn get_assembly_with_version(
        &self,
        name: &str,
        requested_version: Option<Version>,
    ) -> Result<ResolutionS, AssemblyLoadError> {
        let mut requested_version = requested_version;

        // Apply redirects
        if let Some((version, redirects)) = requested_version.zip(self.redirects_snapshot(name)) {
            for redirect in &redirects {
                if redirect.matches(&version) {
                    requested_version = Some(redirect.to_version);
                    break;
                }
            }
        }

        let res = { self.external.read().get(name).cloned() };
        let resolution = match res {
            None => self.load_and_register(name, true)?,
            Some(None) => self.load_and_register(name, false)?,
            Some(Some(res)) => res,
        };

        // Check version compatibility
        if let Some((requested, a)) = requested_version.zip(resolution.assembly.as_ref()) {
            let actual = a.version;
            // ECMA-335 binding: Major versions MUST match exactly.
            // Minor versions intended to be backward compatible.
            // Conforming implementations can be stricter.
            // For now: require same Major/Minor, and Actual >= Requested.
            // This is a reasonable "strong" binding for a VM implementation.
            let mut error = None;
            if actual.major != requested.major || actual.minor != requested.minor {
                error = Some(format!(
                    "assembly {} has version {}.{}.{}.{}, but {}.{}.{}.{} was requested (and no redirect matched)",
                    name,
                    actual.major,
                    actual.minor,
                    actual.build,
                    actual.revision,
                    requested.major,
                    requested.minor,
                    requested.build,
                    requested.revision
                ));
            } else if !version_ge(&actual, &requested) {
                error = Some(format!(
                    "assembly {} has version {}.{}.{}.{}, which is older than the requested {}.{}.{}.{}",
                    name,
                    actual.major,
                    actual.minor,
                    actual.build,
                    actual.revision,
                    requested.major,
                    requested.minor,
                    requested.build,
                    requested.revision
                ));
            }

            if let Some(msg) = error {
                if self.strict_versioning {
                    return Err(AssemblyLoadError::InvalidFormat(msg.into()));
                } else {
                    tracing::warn!("Binding mismatch: {}", msg);
                }
            }
        }

        Ok(resolution)
    }

    pub fn assemblies(&self) -> Vec<ResolutionS> {
        self.external.read().values().flatten().cloned().collect()
    }

    pub fn type_cache_size(&self) -> usize {
        cache_map_len(&self.type_cache)
    }

    pub fn method_cache_size(&self) -> usize {
        cache_map_len(&self.method_cache)
    }

    pub fn register_assembly(&self, resolution: ResolutionS) {
        if let Some(a) = &resolution.assembly {
            self.external
                .write()
                .insert(a.name.to_string(), Some(resolution));
        }
    }

    /// Returns a name that `get_assembly` resolves to exactly `resolution`, for assembly references
    /// in metadata the VM builds itself. An assembly the loader has not registered under its own
    /// name (the entry assembly, which is loaded from a file) or one whose name is taken by another
    /// copy gets a private alias, so the reference never loads a second copy from disk.
    pub fn reference_name_for(&self, resolution: &ResolutionS) -> Option<String> {
        let name = resolution.assembly.as_ref()?.name.to_string();
        let mut external = self.external.write();
        if let Some(Some(registered)) = external.get(&name)
            && registered == resolution
        {
            return Some(name);
        }
        let alias_prefix = format!("{name}#");
        if let Some(alias) = external.iter().find_map(|(key, value)| {
            (key.starts_with(&alias_prefix) && value.as_ref() == Some(resolution))
                .then(|| key.clone())
        }) {
            return Some(alias);
        }
        let mut index = 0usize;
        let alias = loop {
            let candidate = format!("{alias_prefix}{index}");
            if !external.contains_key(&candidate) {
                break candidate;
            }
            index += 1;
        };
        external.insert(alias.clone(), Some(resolution.clone()));
        Some(alias)
    }

    /// Takes ownership of a manually constructed `Resolution` and registers it.
    /// The memory will be reclaimed when this `AssemblyLoader` is dropped.
    pub fn register_owned_assembly(&self, res: Resolution<'static>) -> ResolutionS {
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. `self.metadata` is owned by this loader,
        // which outlives every dereference of the handles it hands out.
        let res_s = unsafe { self.metadata.adopt_resolution(res) };
        self.register_assembly(res_s.clone());
        res_s
    }

    /// Registers a synthetic dynamic-method assembly in its own metadata arena.
    pub fn register_dynamic_assembly(&self, res: Resolution<'static>) -> ResolutionS {
        let arena = Arc::new(MetadataArena::dynamic_method());
        // SAFETY: F9.MetadataArenaOutlivesDescriptors. The arena is pushed onto
        // `dynamic_arenas` below and so lives as long as this loader, which outlives every
        // dereference of the handles it hands out.
        let resolution = unsafe { arena.adopt_resolution(res) };
        self.dynamic_arenas.lock().push(arena);
        self.register_assembly(resolution.clone());
        resolution
    }

    pub fn comparer(&self) -> TypeComparer<'_, Self> {
        TypeComparer::new(self)
    }
}

impl Drop for AssemblyLoader {
    fn drop(&mut self) {
        // Every assembly this loader parses lives in `metadata`; the synthetic DynamicMethod
        // assemblies in their own arenas declare no fields, so they have no static-pointer ids.
        // Releasing the ids drops the registry's descriptors before the arenas they point into.
        dotnet_value::pointer::release_static_ids(&self.metadata);
        // The arenas drop with the fields after this body returns. Each drop advances
        // `MetadataEpoch`, which empties every thread's descriptor caches on that thread's next
        // access; this thread cannot reach other threads' thread-locals.
    }
}

#[cfg(test)]
mod tests {
    use super::{AssemblyLoader, default_read_options};
    #[cfg(not(miri))]
    use crate::test_fixtures::fixture_probe_dir;
    #[cfg(not(miri))]
    use dotnet_types::resolution::ResolutionS;
    #[cfg(not(miri))]
    use dotnetdll::prelude::ReadOptions;
    #[cfg(not(miri))]
    use std::{
        fs,
        path::PathBuf,
        time::{SystemTime, UNIX_EPOCH},
    };

    #[cfg(not(miri))]
    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock drift")
            .as_nanos();
        std::env::temp_dir().join(format!("dotnet_rs_loader_{label}_{nanos}"))
    }

    #[cfg(not(miri))]
    fn assert_body_decode_mode(resolution: &ResolutionS, eager: bool) {
        let definition = resolution.definition();
        for (type_position, ty) in definition.type_definitions.iter().enumerate() {
            let type_index = definition
                .type_definition_index(type_position)
                .expect("type definition index");
            for (method_position, method) in ty.methods.iter().enumerate() {
                let method_index = definition
                    .method_index(type_index, method_position)
                    .expect("method index");
                if definition.method_body(method_index).is_ok() {
                    assert_eq!(
                        method.body.is_some(),
                        eager,
                        "raw method body must reflect the selected parse mode"
                    );
                    return;
                }
            }
        }
        panic!("resolution has no decodable method body");
    }

    #[test]
    fn bare_constructor_keeps_production_read_defaults() {
        let loader = AssemblyLoader::new_bare("read-options-defaults".to_owned())
            .expect("embedded support assembly should satisfy its ABI contract");
        let options = loader.read_options();
        let defaults = default_read_options();
        assert_eq!(options.lazy_method_bodies, defaults.lazy_method_bodies);
        assert_eq!(
            options.lazy_method_signatures,
            defaults.lazy_method_signatures
        );
        assert_eq!(
            options.lazy_property_signatures,
            defaults.lazy_property_signatures
        );
        assert_eq!(options.lazy_attributes, defaults.lazy_attributes);
        assert_eq!(options.own_heap_values, defaults.own_heap_values);
    }

    #[test]
    #[cfg(not(miri))]
    fn initial_read_options_reach_support_corelib_and_later_assemblies() {
        let runtime_root = crate::find_dotnet_app_path().expect("installed CoreLib path");
        let lazy_options = default_read_options().with_lazy_method_signatures(true);
        let cases = [(lazy_options, false), (ReadOptions::default(), true)];

        for (options, eager_bodies) in cases {
            let loader = AssemblyLoader::new_with_read_options(
                runtime_root.to_string_lossy().into_owned(),
                options,
            )
            .expect("loader should validate and initialize support/CoreLib");
            assert_eq!(loader.read_options().lazy_method_bodies, !eager_bodies);

            let support = loader
                .assemblies()
                .into_iter()
                .find(|resolution| {
                    resolution
                        .definition()
                        .assembly
                        .as_ref()
                        .is_some_and(|assembly| assembly.name.as_ref() == "support")
                })
                .expect("support assembly should be registered");
            assert_body_decode_mode(&support, eager_bodies);
            let resolution = support.definition();
            let methods: Vec<_> = resolution
                .enumerate_type_definitions()
                .flat_map(|(index, _)| resolution.enumerate_methods(index))
                .collect();
            assert!(
                methods.iter().any(|(_, method)| {
                    method.name != ".ctor" && method.signature == Default::default()
                }),
                "support non-constructor signatures should be lazy"
            );
            for (index, method) in methods.iter().filter(|(_, method)| method.name == ".ctor") {
                assert_eq!(
                    &method.signature,
                    resolution.method_signature(*index).unwrap()
                );
                assert!(method.signature.instance);
            }
            for (index, method) in resolution
                .enumerate_method_references()
                .filter(|(_, method)| method.name == ".ctor")
            {
                assert_eq!(
                    &method.signature,
                    resolution.method_ref_signature(index).unwrap()
                );
                assert!(method.signature.instance);
            }

            let corelib = loader
                .get_assembly("System.Private.CoreLib")
                .expect("CoreLib should be initialized by support validation");
            assert_body_decode_mode(&corelib, eager_bodies);

            let dependency = loader
                .get_assembly("System.Console")
                .expect("framework dependency should be loadable");
            assert_body_decode_mode(&dependency, eager_bodies);
        }
    }

    #[test]
    #[cfg(not(miri))]
    fn register_probing_path_adds_lazy_external_entry() {
        let root = unique_temp_dir("register_probing_path");
        fs::create_dir_all(&root).expect("create root");

        let loader = AssemblyLoader::new_bare(root.to_string_lossy().into_owned()).expect("loader");
        let path = root.join("MyAssembly.dll");

        loader.register_probing_path("MyAssembly", path.clone());

        assert!(matches!(
            loader.external.read().get("MyAssembly"),
            Some(None)
        ));
        assert_eq!(
            loader
                .probing_paths
                .get("MyAssembly")
                .map(|entry| entry.value().clone()),
            Some(path),
        );

        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    #[cfg(not(miri))]
    fn register_probing_path_keeps_existing_external_registration() {
        let root = unique_temp_dir("register_probing_path_collision");
        fs::create_dir_all(&root).expect("create root");

        let loader = AssemblyLoader::new_bare(root.to_string_lossy().into_owned()).expect("loader");
        loader
            .external
            .write()
            .insert("MyAssembly".to_string(), None);

        loader.register_probing_path("MyAssembly", root.join("OtherPath.dll"));

        assert!(loader.probing_paths.get("MyAssembly").is_none());
        assert!(matches!(
            loader.external.read().get("MyAssembly"),
            Some(None)
        ));

        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    #[cfg(not(miri))]
    fn add_scan_root_registers_dll_entries() {
        let root = unique_temp_dir("add_scan_root");
        fs::create_dir_all(&root).expect("create root");

        let scan_root = root.join("scan");
        fs::create_dir_all(&scan_root).expect("create scan root");
        fs::write(scan_root.join("One.dll"), b"not a real dll").expect("write One.dll");
        fs::write(scan_root.join("Two.txt"), b"ignore").expect("write Two.txt");

        let loader = AssemblyLoader::new_bare(root.to_string_lossy().into_owned()).expect("loader");
        loader.add_scan_root(&scan_root).expect("scan root");

        assert!(matches!(loader.external.read().get("One"), Some(None)));
        assert!(loader.external.read().get("Two").is_none());
        assert_eq!(
            loader
                .probing_paths
                .get("One")
                .map(|entry| entry.value().clone()),
            Some(scan_root.join("One.dll")),
        );

        fs::remove_dir_all(&root).expect("cleanup");
    }

    #[test]
    #[cfg(not(miri))]
    fn new_from_host_uses_fixture_runtimeconfig_and_app_scan_root() {
        let fixture_dir = fixture_probe_dir();
        let entrypoint = fixture_dir.join("SingleFile.dll");
        assert!(
            entrypoint.exists(),
            "missing fixture entrypoint at {}; build fixtures first",
            entrypoint.display()
        );

        let loader = AssemblyLoader::new_from_host(&entrypoint, None)
            .expect("new_from_host should initialize loader");

        assert!(loader.external.read().contains_key("SingleFile"));
        assert_eq!(
            loader
                .probing_paths
                .get("SingleFile")
                .map(|entry| entry.value().clone()),
            Some(entrypoint.clone()),
        );
        assert!(loader.native_search_dirs().contains(&fixture_dir));
    }

    #[test]
    #[cfg(not(miri))]
    fn new_from_host_registers_native_dirs_from_deps_assets() {
        let app_dir = unique_temp_dir("new_from_host_native_dirs");
        fs::create_dir_all(&app_dir).expect("create app dir");

        let entrypoint = app_dir.join("App.dll");
        fs::write(&entrypoint, b"not a managed assembly").expect("write entrypoint placeholder");

        fs::write(
            app_dir.join("App.runtimeconfig.json"),
            r#"{
  "runtimeOptions": {
    "tfm": "net10.0",
    "framework": {
      "name": "Microsoft.NETCore.App",
      "version": "10.0.0"
    }
  }
}"#,
        )
        .expect("write runtimeconfig");

        fs::write(
            app_dir.join("App.deps.json"),
            r#"{
  "runtimeTarget": { "name": ".NETCoreApp,Version=v10.0" },
  "targets": {
    ".NETCoreApp,Version=v10.0": {
      "SQLitePCLRaw.lib.e_sqlite3/2.1.6": {
        "native": {
          "runtimes/linux-x64/native/libe_sqlite3.so": {}
        }
      }
    }
  },
  "libraries": {
    "SQLitePCLRaw.lib.e_sqlite3/2.1.6": {
      "type": "package",
      "path": "sqlitepclraw.lib.e_sqlite3/2.1.6"
    }
  }
}"#,
        )
        .expect("write deps");

        let nuget_root = unique_temp_dir("new_from_host_native_dirs_nuget");
        fs::create_dir_all(&nuget_root).expect("create nuget root");

        let loader = AssemblyLoader::new_from_host(&entrypoint, Some(&nuget_root))
            .expect("new_from_host should initialize loader");

        let native_dirs = loader.native_search_dirs();
        assert!(native_dirs.contains(&app_dir));
        assert!(
            native_dirs.contains(
                &nuget_root
                    .join("sqlitepclraw.lib.e_sqlite3/2.1.6")
                    .join("runtimes/linux-x64/native")
            )
        );

        fs::remove_dir_all(&app_dir).expect("cleanup app dir");
        fs::remove_dir_all(&nuget_root).expect("cleanup nuget root");
    }
}
