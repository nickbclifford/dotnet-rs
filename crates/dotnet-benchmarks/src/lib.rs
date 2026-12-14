//! # dotnet-benchmarks
//!
//! Criterion benchmark harness and fixture pipeline for end-to-end runtime performance measurement.
//!
//! ## Benchmark Cases
//!
//! - [`JSON_BENCHMARK`]: JSON parsing and serialization throughput.
//! - [`ARITHMETIC_BENCHMARK`]: Tight arithmetic loop — baseline execution throughput.
//! - [`GC_BENCHMARK`]: Allocation pressure and GC throughput.
//! - [`GC_HANDLE_OPS_BENCHMARK`], [`WEAK_REFERENCE_GET_BENCHMARK`],
//!   [`CONDITIONAL_WEAK_TABLE_BENCHMARK`]: GC handle, weak reference and dependent-handle operations.
//! - [`EXCEPTION_MESSAGES_BENCHMARK`]: Repeated thrown exceptions and default message lookup.
//! - [`RESOURCE_COLD_LOAD_BENCHMARK`]: First resource lookups in a fresh VM.
//! - [`RESOURCE_WARM_LOOKUP_BENCHMARK`]: Repeated lookups in an initialized VM.
//! - [`ASYNC_AWAIT_BENCHMARK`]: TaskCompletionSource suspension and completed ValueTask awaits.
//!
//! See `docs/BENCHMARK_WORKFLOW.md` for PGO and profile guidance.
use dotnet_types::{TypeDescription, members::MethodDescription};
use dotnet_vm::{self as vm, ExecutorResult, state, sync::Arc};
use dotnetdll::prelude::{EntryPoint, MethodMemberIndex, ReadOptions};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Clone, Copy, Debug)]
pub struct BenchmarkCase {
    pub name: &'static str,
    pub fixture: BenchmarkFixture,
    pub expected_exit_code: u8,
}

/// How a benchmark fixture is compiled before it is executed by the interpreter.
///
/// Most fixtures are self-contained source files built through `SingleFile.csproj`.
/// Package-backed applications instead retain their own project so their `.deps.json`
/// graph is available to the host-aware assembly loader.
#[derive(Clone, Copy, Debug)]
pub enum BenchmarkFixture {
    SingleFile {
        source: &'static str,
    },
    Project {
        project: &'static str,
        output_dll: &'static str,
    },
}

pub const JSON_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "json",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/json/JsonBenchmark_0.cs",
    },
    expected_exit_code: 0,
};

pub const ARITHMETIC_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "arithmetic",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/arithmetic/TightLoop_0.cs",
    },
    expected_exit_code: 0,
};

pub const GC_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "gc",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/gc/AllocationPressure_0.cs",
    },
    expected_exit_code: 0,
};

pub const GC_HANDLE_OPS_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "gc_handle_ops",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/gc_handles/GcHandleOps_0.cs",
    },
    expected_exit_code: 0,
};

pub const WEAK_REFERENCE_GET_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "weak_reference_get",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/gc_handles/WeakReferenceGet_0.cs",
    },
    expected_exit_code: 0,
};

pub const CONDITIONAL_WEAK_TABLE_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "conditional_weak_table_ops",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/gc_handles/ConditionalWeakTableOps_0.cs",
    },
    expected_exit_code: 0,
};

pub const ALLOC_THROUGHPUT_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "alloc_throughput",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/gc/AllocationThroughput_0.cs",
    },
    expected_exit_code: 0,
};

pub const GC_CROSS_ARENA_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "gc_cross_arena",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/gc_cross_arena/CrossArenaGcPressure_0.cs",
    },
    expected_exit_code: 0,
};

pub const DISPATCH_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "dispatch",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/dispatch/VirtualDispatchStress_0.cs",
    },
    expected_exit_code: 0,
};

pub const GENERICS_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "generics",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/generics/GenericsStress_0.cs",
    },
    expected_exit_code: 0,
};

pub const SPAN_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "span",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/span/SpanEquality_0.cs",
    },
    expected_exit_code: 0,
};

pub const SPAN_EQUALITY_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "span_equality",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/span_equality/SpanEqualityFocused_0.cs",
    },
    expected_exit_code: 0,
};

pub const MEMORY_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "memory",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/memory/MemoryBulkOps_0.cs",
    },
    expected_exit_code: 0,
};

pub const HEAP_ACCESS_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "heap_access",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/heap_access/HeapAccessOps_0.cs",
    },
    expected_exit_code: 0,
};

pub const UNSAFE_BUFFER_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "unsafe_buffer",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/unsafe_buffer/UnsafeBufferOps_0.cs",
    },
    expected_exit_code: 0,
};

pub const STRING_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "string",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/string/StringOpsSimd_0.cs",
    },
    expected_exit_code: 0,
};

pub const STACK_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "stack",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/stack/StackOpsStress_0.cs",
    },
    expected_exit_code: 0,
};

pub const REFLECTION_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "reflection",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/reflection/ReflectionEnumeration_0.cs",
    },
    expected_exit_code: 0,
};

/// Load-dominated fixture: forces the full framework working set (System.Text.Json + deps) but
/// executes almost nothing. Cold − warm ≈ pure metadata-load cost. Primary regression guard for
/// rayon thread-pool tuning (P1).
pub const LOAD_DOMINATED_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "load_dominated",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/load_dominated/LoadDominated_0.cs",
    },
    expected_exit_code: 0,
};

/// Real `System.Text.Json` DOM traversal rather than hand-written string scanning.
pub const JSON_DOM_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "json_dom",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/json_dom/JsonDomBenchmark_0.cs",
    },
    expected_exit_code: 0,
};

/// LINQ's deferred filtering, projection, grouping, ordering, and aggregation pipeline.
pub const LINQ_PIPELINE_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "linq_pipeline",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/linq_pipeline/LinqPipelineBenchmark_0.cs",
    },
    expected_exit_code: 0,
};

/// EF Core's model creation, change tracking, save, and translated in-memory query path.
pub const EF_INMEMORY_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "ef_inmemory",
    fixture: BenchmarkFixture::Project {
        project: "fixtures/ef_inmemory/EfInMemory.csproj",
        output_dll: "EfInMemory.dll",
    },
    expected_exit_code: 0,
};

/// Core task and value-task await paths, including a caller-completed suspension.
pub const ASYNC_AWAIT_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "async_await",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/async_await/AsyncAwaitBenchmark_0.cs",
    },
    expected_exit_code: 0,
};

pub const EXCEPTION_MESSAGES_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "exception_messages",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/exception_messages/ExceptionMessages_0.cs",
    },
    expected_exit_code: 0,
};

/// First lookups of the two exception messages in a fresh VM.
pub const RESOURCE_COLD_LOAD_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "resource_cold_load",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/exception_messages/ResourceColdLoad_0.cs",
    },
    expected_exit_code: 0,
};

/// Repeated lookups of the same exception messages after VM initialization.
pub const RESOURCE_WARM_LOOKUP_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "resource_warm_lookup",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/exception_messages/ResourceWarmLookup_0.cs",
    },
    expected_exit_code: 0,
};

/// Repeated ready-path auto-reset event Set/WaitOne operations.
pub const EVENT_READY_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "event_ready",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/threading/EventReady_0.cs",
    },
    expected_exit_code: 0,
};

/// Fixed-work event notification handoffs between managed workers, available only in MT.
pub const EVENT_HANDOFF_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "event_handoff",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/threading/EventHandoff_0.cs",
    },
    expected_exit_code: 0,
};

/// Fixed-work managed worker dispatch and Join, available only in the MT benchmark lane.
pub const WORKER_JOIN_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "worker_join",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/threading/WorkerJoin_0.cs",
    },
    expected_exit_code: 0,
};

/// Repeated reflection type/member access through canonical metadata objects.
pub const CANONICAL_OBJECTS_BENCHMARK: BenchmarkCase = BenchmarkCase {
    name: "canonical_objects",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/threading/CanonicalObjects_0.cs",
    },
    expected_exit_code: 0,
};

pub const BENCHMARK_CASES: [BenchmarkCase; 30] = [
    JSON_BENCHMARK,
    ARITHMETIC_BENCHMARK,
    GC_BENCHMARK,
    GC_HANDLE_OPS_BENCHMARK,
    WEAK_REFERENCE_GET_BENCHMARK,
    CONDITIONAL_WEAK_TABLE_BENCHMARK,
    ALLOC_THROUGHPUT_BENCHMARK,
    GC_CROSS_ARENA_BENCHMARK,
    DISPATCH_BENCHMARK,
    GENERICS_BENCHMARK,
    SPAN_BENCHMARK,
    SPAN_EQUALITY_BENCHMARK,
    MEMORY_BENCHMARK,
    HEAP_ACCESS_BENCHMARK,
    UNSAFE_BUFFER_BENCHMARK,
    STRING_BENCHMARK,
    STACK_BENCHMARK,
    REFLECTION_BENCHMARK,
    LOAD_DOMINATED_BENCHMARK,
    JSON_DOM_BENCHMARK,
    LINQ_PIPELINE_BENCHMARK,
    EF_INMEMORY_BENCHMARK,
    ASYNC_AWAIT_BENCHMARK,
    EXCEPTION_MESSAGES_BENCHMARK,
    RESOURCE_COLD_LOAD_BENCHMARK,
    RESOURCE_WARM_LOOKUP_BENCHMARK,
    EVENT_READY_BENCHMARK,
    EVENT_HANDOFF_BENCHMARK,
    WORKER_JOIN_BENCHMARK,
    CANONICAL_OBJECTS_BENCHMARK,
];

pub struct BenchHarness {
    loader: Arc<dotnet_assemblies::AssemblyLoader>,
}

/// A compiled benchmark fixture and the assembly loader that resolves its dependencies.
pub struct PreparedBenchmark {
    dll_path: PathBuf,
    loader: Arc<dotnet_assemblies::AssemblyLoader>,
}

#[derive(Debug, Clone)]
pub struct BenchRunResult {
    pub exit_code: u8,
    pub metrics: vm::RuntimeMetricsSnapshot,
}

impl Default for BenchHarness {
    fn default() -> Self {
        Self::new()
    }
}

impl BenchHarness {
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the benchmark harness is single-threaded and Arc preserves the runtime ownership model"
    )]
    pub fn new() -> Self {
        let assemblies_path = dotnet_assemblies::find_dotnet_app_path()
            .expect("could not find .NET shared path")
            .to_str()
            .expect("failed to convert path to UTF-8")
            .to_string();

        let loader = dotnet_assemblies::AssemblyLoader::new(assemblies_path)
            .expect("failed to create AssemblyLoader");

        Self {
            loader: Arc::new(loader),
        }
    }

    pub fn ensure_fixture_dll(&self, case: BenchmarkCase) -> PathBuf {
        match case.fixture {
            BenchmarkFixture::SingleFile { source } => {
                let source_path = fixture_path(source);
                let fixture_stem = source_path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .expect("fixture file stem is not valid UTF-8");
                let category = source_path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|s| s.to_str())
                    .expect("fixture category directory is invalid");
                let output_dir = fixture_output_base().join(category).join(fixture_stem);
                let dll_path = output_dir.join("SingleFile.dll");

                if dll_is_fresh(&source_path, &dll_path) {
                    return dll_path;
                }

                fs::create_dir_all(&output_dir).expect("failed to create fixture output directory");

                let project = single_file_project_path();
                let status = Command::new("dotnet")
                    .args([
                        "build",
                        project.to_str().expect("invalid SingleFile.csproj path"),
                        "-p:AllowUnsafeBlocks=true",
                        &format!("-p:TestFile={}", source_path.display()),
                        "-o",
                        output_dir.to_str().expect("invalid output directory"),
                        &format!(
                            "-p:BaseIntermediateOutputPath={}/",
                            output_dir.join("obj").display()
                        ),
                        "-v:q",
                        "--nologo",
                    ])
                    .status()
                    .expect("failed to run dotnet build for benchmark fixture");

                assert!(
                    status.success(),
                    "dotnet build failed for benchmark fixture {}",
                    source_path.display()
                );

                dll_path
            }
            BenchmarkFixture::Project {
                project,
                output_dll,
            } => {
                let project_path = fixture_path(project);
                let output_dir = fixture_output_base().join(case.name);
                let dll_path = output_dir.join(output_dll);

                if project_is_fresh(&project_path, &dll_path) {
                    return dll_path;
                }

                fs::create_dir_all(&output_dir).expect("failed to create fixture output directory");

                let status = Command::new("dotnet")
                    .args([
                        "build",
                        project_path.to_str().expect("invalid project fixture path"),
                        "-o",
                        output_dir.to_str().expect("invalid output directory"),
                        &format!(
                            "-p:BaseIntermediateOutputPath={}/",
                            output_dir.join("obj").display()
                        ),
                        "-v:q",
                        "--nologo",
                    ])
                    .status()
                    .expect("failed to run dotnet build for project benchmark fixture");

                assert!(
                    status.success(),
                    "dotnet build failed for benchmark project fixture {}",
                    project_path.display()
                );

                dll_path
            }
        }
    }

    /// Compiles a fixture if necessary and attaches the right dependency-aware loader to it.
    pub fn prepare_case(&self, case: BenchmarkCase) -> PreparedBenchmark {
        let dll_path = self.ensure_fixture_dll(case);
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the no-MT benchmark harness confines its feature-neutral loader to one run thread"
        )]
        let loader = match case.fixture {
            BenchmarkFixture::SingleFile { .. } => Arc::clone(&self.loader),
            BenchmarkFixture::Project { .. } => Arc::new(
                dotnet_assemblies::AssemblyLoader::new_from_host(&dll_path, None)
                    .expect("failed to create host-aware loader for benchmark project"),
            ),
        };

        PreparedBenchmark { dll_path, loader }
    }

    pub fn run_case(&self, case: BenchmarkCase) -> u8 {
        let prepared = self.prepare_case(case);
        self.run_prepared(&prepared)
    }

    pub fn run_case_with_metrics(&self, case: BenchmarkCase) -> BenchRunResult {
        let prepared = self.prepare_case(case);
        self.run_prepared_with_metrics(&prepared)
    }

    pub fn run_prepared(&self, prepared: &PreparedBenchmark) -> u8 {
        self.run_prepared_with_metrics(prepared).exit_code
    }

    pub fn run_prepared_with_metrics(&self, prepared: &PreparedBenchmark) -> BenchRunResult {
        let mut run = self.prepare_repeated(prepared);
        let exit_code = run.run();
        BenchRunResult {
            exit_code,
            metrics: run
                .executor
                .executor
                .as_ref()
                .unwrap()
                .get_runtime_metrics_snapshot(),
        }
    }

    /// Prepare a reusable VM. When calling repeatedly, the fixture must have a void entry point
    /// so return values do not accumulate on the evaluation stack. The caller warms it up.
    pub fn prepare_repeated(&self, prepared: &PreparedBenchmark) -> RepeatedBenchmark {
        // Registered first so that setup is sampled; released after teardown.
        let profiling = dotnet_profiler::register_thread();
        let _setup = dotnet_profiler::phase(dotnet_profiler::HostPhase::Setup);
        let resolution = prepared
            .loader
            .load_resolution_from_file(&prepared.dll_path)
            .expect("failed to load benchmark fixture assembly");

        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the no-MT benchmark executor confines shared state to its run thread"
        )]
        let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&prepared.loader)));
        let executor = BenchmarkExecutor {
            executor: Some(vm::Executor::new(Arc::clone(&shared))),
            shared,
            _profiling: profiling,
        };

        let entry_method = match resolution.entry_point {
            Some(EntryPoint::Method(m)) => m,
            Some(EntryPoint::File(f)) => {
                panic!(
                    "expected entry-point method, found file: {}",
                    resolution[f].name
                )
            }
            None => panic!("expected benchmark fixture to contain an entry point"),
        };

        let td = TypeDescription::new(resolution.clone(), entry_method.parent_type());
        let method_index = td
            .definition()
            .methods
            .iter()
            .position(|m| std::ptr::eq(m, &resolution.definition()[entry_method]))
            .expect("failed to locate entry method index");

        let entrypoint = MethodDescription::new(
            td,
            vm::GenericLookup::default(),
            resolution,
            MethodMemberIndex::Method(method_index),
        );
        RepeatedBenchmark {
            executor,
            entrypoint,
        }
    }
}

/// A single VM and entry point reused across calls, including its managed static state.
pub struct RepeatedBenchmark {
    executor: BenchmarkExecutor,
    entrypoint: MethodDescription,
}

impl RepeatedBenchmark {
    pub fn run(&mut self) -> u8 {
        let _iteration = dotnet_profiler::iteration();
        let executor = self
            .executor
            .executor
            .as_mut()
            .expect("benchmark executor is present");
        executor
            .entrypoint(self.entrypoint.clone())
            .expect("failed to initialize benchmark entrypoint");
        match executor.run() {
            ExecutorResult::Exited(code) => code,
            ExecutorResult::Threw(exc) => {
                panic!("benchmark fixture threw managed exception: {exc}")
            }
            ExecutorResult::Error(err) => panic!("benchmark fixture failed with VM error: {err}"),
        }
    }
}

/// Preserve the entry arena until the runtime's workers have stopped and drained.
struct BenchmarkExecutor {
    executor: Option<vm::Executor>,
    shared: Arc<state::SharedGlobalState>,
    /// Keeps the thread registered through teardown; fields drop after `Drop::drop` runs.
    _profiling: dotnet_profiler::ThreadRegistration,
}

impl Drop for BenchmarkExecutor {
    fn drop(&mut self) {
        let _teardown = dotnet_profiler::phase(dotnet_profiler::HostPhase::Teardown);
        if let Some(executor) = self.executor.take() {
            #[cfg(feature = "multithreading")]
            let arena = executor.extract_arena();
            drop(executor);
            self.shared.shutdown_workers();
            #[cfg(feature = "multithreading")]
            drop(arena);
        }
    }
}

/// Cold-start run: builds a *fresh* `AssemblyLoader` (so `System.Private.CoreLib` and every
/// framework dependency are re-parsed and re-resolved from scratch), parses the entry DLL with
/// the given `options`, and executes to completion. Unlike [`BenchHarness::run_prepared`], the
/// loader is not reused. Thread-local caches and process-global pointer metadata may outlive the
/// call; the cold-start benchmark runs each call in its own process to bound their lifetime.
/// Options are installed before support and CoreLib initialization; support method signatures
/// remain eager for support-contract validation.
#[allow(
    clippy::arc_with_non_send_sync,
    reason = "cold-start benchmarks execute on one thread while retaining the runtime Arc ownership model"
)]
pub fn cold_run(assemblies_path: &str, dll_path: &Path, options: ReadOptions) -> u8 {
    cold_run_observed(assemblies_path, dll_path, options, |_, _, _| {})
}

#[allow(
    clippy::arc_with_non_send_sync,
    reason = "cold-start benchmarks execute on one thread while retaining the runtime Arc ownership model"
)]
fn cold_run_observed(
    assemblies_path: &str,
    dll_path: &Path,
    options: ReadOptions,
    observe: impl FnOnce(
        &Arc<dotnet_assemblies::AssemblyLoader>,
        &Arc<state::SharedGlobalState>,
        &dotnet_types::resolution::ResolutionS,
    ),
) -> u8 {
    let profiling = dotnet_profiler::register_thread();
    let setup = dotnet_profiler::phase(dotnet_profiler::HostPhase::Setup);
    let loader = dotnet_assemblies::AssemblyLoader::new_with_read_options(
        assemblies_path.to_string(),
        options,
    )
    .expect("failed to create AssemblyLoader");
    let loader = Arc::new(loader);

    let resolution = loader
        .load_resolution_from_file(dll_path)
        .expect("failed to load benchmark fixture assembly");

    let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&loader)));
    observe(&loader, &shared, &resolution);
    let mut run = BenchmarkExecutor {
        executor: Some(vm::Executor::new(Arc::clone(&shared))),
        shared,
        _profiling: profiling,
    };
    let executor = run
        .executor
        .as_mut()
        .expect("benchmark executor is present");

    let entry_method = match resolution.entry_point {
        Some(EntryPoint::Method(m)) => m,
        Some(EntryPoint::File(f)) => panic!(
            "expected entry-point method, found file: {}",
            resolution[f].name
        ),
        None => panic!("expected benchmark fixture to contain an entry point"),
    };

    let td = TypeDescription::new(resolution.clone(), entry_method.parent_type());
    let method_index = td
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &resolution.definition()[entry_method]))
        .expect("failed to locate entry method index");

    let entrypoint = MethodDescription::new(
        td,
        vm::GenericLookup::default(),
        resolution,
        MethodMemberIndex::Method(method_index),
    );
    executor
        .entrypoint(entrypoint)
        .expect("failed to initialize benchmark entrypoint");
    setup.end();

    let _run = dotnet_profiler::phase(dotnet_profiler::HostPhase::Run);
    match executor.run() {
        ExecutorResult::Exited(code) => code,
        ExecutorResult::Threw(exc) => panic!("benchmark fixture threw managed exception: {exc}"),
        ExecutorResult::Error(err) => panic!("benchmark fixture failed with VM error: {err}"),
    }
}

/// The .NET shared-framework path used by the benchmark harness.
pub fn assemblies_path() -> String {
    dotnet_assemblies::find_dotnet_app_path()
        .expect("could not find .NET shared path")
        .to_str()
        .expect("failed to convert path to UTF-8")
        .to_string()
}

pub fn case_by_name(name: &str) -> Option<BenchmarkCase> {
    BENCHMARK_CASES.into_iter().find(|c| c.name == name)
}

pub fn fixture_output_base() -> PathBuf {
    cargo_profile_dir().join("dotnet-bench-fixtures")
}

pub fn bench_metrics_output_base() -> PathBuf {
    cargo_profile_dir().join("dotnet-bench-metrics")
}

pub fn write_bench_metrics_snapshot(case_name: &str, run: &BenchRunResult) -> io::Result<PathBuf> {
    let base = bench_metrics_output_base();
    fs::create_dir_all(&base)?;
    let path = base.join(format!("{case_name}.json"));
    let payload = serde_json::to_vec_pretty(&run.metrics).expect("failed to serialize metrics");
    fs::write(&path, payload)?;
    Ok(path)
}

fn cargo_profile_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("failed to determine benchmark executable path");

    let deps_dir = exe
        .ancestors()
        .find(|p| p.file_name().is_some_and(|n| n == "deps"))
        .expect("failed to locate cargo profile deps directory");

    deps_dir
        .parent()
        .expect("failed to locate cargo profile directory")
        .to_path_buf()
}

fn fixture_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

fn single_file_project_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../dotnet-cli/tests/SingleFile.csproj")
}

fn dll_is_fresh(source: &Path, dll: &Path) -> bool {
    if !dll.exists() {
        return false;
    }

    let source_modified = source
        .metadata()
        .and_then(|m| m.modified())
        .expect("failed to read fixture source metadata");
    let dll_modified = dll
        .metadata()
        .and_then(|m| m.modified())
        .expect("failed to read fixture DLL metadata");

    source_modified <= dll_modified
}

fn project_is_fresh(project: &Path, dll: &Path) -> bool {
    let Ok(dll_modified) = dll.metadata().and_then(|metadata| metadata.modified()) else {
        return false;
    };
    let Some(project_dir) = project.parent() else {
        return false;
    };

    project_inputs_are_fresh(project_dir, dll_modified).unwrap_or(false)
}

fn project_inputs_are_fresh(dir: &Path, dll_modified: std::time::SystemTime) -> io::Result<bool> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;

        if file_type.is_dir() {
            if matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some("bin" | "obj")
            ) {
                continue;
            }
            if !project_inputs_are_fresh(&path, dll_modified)? {
                return Ok(false);
            }
        } else if file_type.is_file() && entry.metadata()?.modified()? > dll_modified {
            return Ok(false);
        }
    }

    Ok(true)
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;
    use std::panic::{AssertUnwindSafe, catch_unwind};

    #[test]
    fn repeated_benchmark_releases_shared_state_after_drop() {
        let harness = BenchHarness::new();
        let prepared = harness.prepare_case(RESOURCE_COLD_LOAD_BENCHMARK);
        for _ in 0..3 {
            let mut run = harness.prepare_repeated(&prepared);
            let shared = Arc::downgrade(&run.executor.shared);
            assert_eq!(run.run(), RESOURCE_COLD_LOAD_BENCHMARK.expected_exit_code);
            drop(run);
            assert!(
                shared.upgrade().is_none(),
                "workers must release shared state"
            );
        }
    }

    #[test]
    fn fresh_runs_release_runtime_and_preserve_descriptors() {
        let harness = BenchHarness::new();
        let dll = harness.ensure_fixture_dll(LOAD_DOMINATED_BENCHMARK);
        let assemblies = assemblies_path();
        for _ in 0..3 {
            let mut witness = None;
            let exit = cold_run_observed(
                &assemblies,
                &dll,
                dotnet_assemblies::default_read_options(),
                |loader, shared, resolution| {
                    witness = Some((
                        Arc::downgrade(loader),
                        Arc::downgrade(shared),
                        resolution.downgrade_arena().unwrap(),
                        resolution.clone(),
                    ));
                },
            );
            assert_eq!(exit, LOAD_DOMINATED_BENCHMARK.expected_exit_code);
            let (loader, shared, arena, descriptor) = witness.unwrap();
            assert!(
                shared.upgrade().is_none(),
                "run must release its shared state"
            );
            assert!(loader.upgrade().is_none(), "run must release its loader");
            assert!(
                arena.upgrade().is_some(),
                "retained descriptor must own metadata"
            );
            assert!(descriptor.definition().assembly.is_some());
            drop(descriptor);
            // Other owners can keep the arena live: in particular static managed-pointer
            // metadata is process-global. The benchmark bounds those owners by process exit.
        }
    }

    #[test]
    fn repeated_runs_retain_managed_static_state() {
        let harness = BenchHarness::new();
        let probe = BenchmarkCase {
            name: "repeated_state_probe",
            fixture: BenchmarkFixture::SingleFile {
                source: "fixtures/exception_messages/RepeatedStateProbe_0.cs",
            },
            expected_exit_code: 0,
        };
        let fixture = harness.prepare_case(probe);
        let mut run = harness.prepare_repeated(&fixture);
        assert_eq!(run.run(), 0);
        assert_eq!(run.run(), 0);
        let failure = catch_unwind(AssertUnwindSafe(|| run.run()))
            .expect_err("third run must observe the retained counter");
        let message = failure.downcast_ref::<String>().expect("panic message");
        assert!(message.contains("System.InvalidOperationException: state retained"));
        drop(run);

        let fixture = harness.prepare_case(RESOURCE_WARM_LOOKUP_BENCHMARK);
        let mut run = harness.prepare_repeated(&fixture);
        for _ in 0..3 {
            assert_eq!(run.run(), 0);
        }
    }
}
