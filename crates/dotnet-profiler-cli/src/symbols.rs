//! Offline symbolization of native addresses against the objects the capture recorded.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;

use addr2line::Loader;
use dotnet_profiler::format::LoadedObject;
use object::Object;

/// Function names for one native address, outermost inline frame first.
pub type InlineChain = Rc<[Rc<str>]>;

pub struct Symbolizer<'a> {
    objects: &'a [LoadedObject],
    loaders: HashMap<usize, Option<Loader>>,
    cache: HashMap<u64, InlineChain>,
    pub failed_objects: Vec<String>,
}

impl<'a> Symbolizer<'a> {
    pub fn new(objects: &'a [LoadedObject]) -> Self {
        Self {
            objects,
            loaders: HashMap::new(),
            cache: HashMap::new(),
            failed_objects: Vec::new(),
        }
    }

    pub fn resolve(&mut self, addr: u64) -> InlineChain {
        if let Some(chain) = self.cache.get(&addr) {
            return Rc::clone(chain);
        }
        let chain = self.lookup(addr);
        self.cache.insert(addr, Rc::clone(&chain));
        chain
    }

    fn lookup(&mut self, addr: u64) -> InlineChain {
        let Some(index) = self.objects.iter().position(|object| {
            object
                .ranges
                .iter()
                .any(|&(start, end)| (start..end).contains(&addr))
        }) else {
            return Rc::from([Rc::from(format!("{addr:#x}"))]);
        };
        let object = &self.objects[index];
        let probe = addr - object.bias;
        let fallback = || {
            let file = object.path.rsplit('/').next().unwrap_or(&object.path);
            Rc::from([Rc::from(format!("{file}+{probe:#x}"))])
        };
        // The kernel's vDSO (`clock_gettime` and friends) has no file to read symbols from.
        if object.path.starts_with("linux-vdso") {
            return Rc::from([Rc::from("[vdso]")]);
        }
        let failed = &mut self.failed_objects;
        let Some(loader) = self.loaders.entry(index).or_insert_with(|| {
            // A separate debug file has the full symbol table that a stripped system library
            // lacks; its addresses match the library's.
            let path = debug_file(&object.path).unwrap_or_else(|| PathBuf::from(&object.path));
            match Loader::new(&path) {
                Ok(loader) => Some(loader),
                Err(error) => {
                    failed.push(format!("{}: {error}", path.display()));
                    None
                }
            }
        }) else {
            return fallback();
        };

        let mut names: Vec<Rc<str>> = Vec::new();
        if let Ok(mut frames) = loader.find_frames(probe) {
            // `find_frames` yields the innermost inline frame first.
            while let Ok(Some(frame)) = frames.next() {
                if let Some(name) = frame.function.as_ref().and_then(|f| f.raw_name().ok()) {
                    names.push(Rc::from(demangle(&name)));
                }
            }
        }
        if names.is_empty()
            && let Some(symbol) = loader.find_symbol(probe)
        {
            names.push(Rc::from(demangle(symbol)));
        }
        if names.is_empty() {
            return fallback();
        }
        names.reverse();
        Rc::from(names)
    }
}

/// Demangles Rust symbols without their hash suffix; leaves other names unchanged.
fn demangle(name: &str) -> String {
    match rustc_demangle::try_demangle(name) {
        Ok(demangled) => format!("{demangled:#}"),
        Err(_) => name.to_owned(),
    }
}

/// A separate debug file for the object at `path`, found by build ID in the debuginfod client
/// cache or under `/usr/lib/debug/.build-id`. Never downloads: run `debuginfod-find debuginfo
/// <object>` first to fetch one.
fn debug_file(path: &str) -> Option<PathBuf> {
    let file = std::fs::File::open(path).ok()?;
    let cache = object::ReadCache::new(file);
    let build_id = object::File::parse(&cache).ok()?.build_id().ok()??;
    let hex: String = build_id.iter().map(|byte| format!("{byte:02x}")).collect();
    let debuginfod = std::env::var_os("DEBUGINFOD_CACHE_PATH")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_CACHE_HOME")
                .map(|cache| PathBuf::from(cache).join("debuginfod_client"))
        })
        .or_else(|| {
            std::env::var_os("HOME")
                .map(|home| PathBuf::from(home).join(".cache/debuginfod_client"))
        });
    let mut candidates = Vec::new();
    if let Some(debuginfod) = debuginfod {
        candidates.push(debuginfod.join(&hex).join("debuginfo"));
    }
    if hex.len() > 2 {
        candidates.push(PathBuf::from(format!(
            "/usr/lib/debug/.build-id/{}/{}.debug",
            &hex[..2],
            &hex[2..]
        )));
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}
