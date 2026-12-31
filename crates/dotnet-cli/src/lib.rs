//! # dotnet-rs
//!
//! An experimental .NET runtime interpreter written in Rust.
//!
//! ## Feature Flags
//!
//! - `multithreading`: Enables OS-thread execution support (including .NET `Thread`,
//!   `Monitor`, and stop-the-world GC coordination across per-thread arenas). Pulls in
//!   `parking_lot`.

use clap::Parser;
use dotnet_types::{TypeDescription, members::MethodDescription};
use dotnet_vm::{self as vm, ExecutorResult};
use dotnetdll::prelude::*;
use std::{path::PathBuf, process::ExitCode};
use vm::{state, sync::Arc};

#[derive(Parser, Debug)]
#[command(
    author,
    version,
    about = "An experimental interpreter for the .NET runtime"
)]
pub struct Args {
    #[arg(short, long, value_name = "FOLDER", required = false)]
    pub assemblies: Option<String>,
    #[arg(value_name = "DLL")]
    pub entrypoint: String,
}

/// Stops the entry executor's GC participation, shuts the workers down, and only then frees the
/// entry arena (or leaks it, if a thread was abandoned in native code). Statics and other arenas
/// can still reference its objects until every retired owner has drained, so its storage must
/// outlive them (as in the integration harness).
fn finish_executor(executor: vm::Executor, shared: &Arc<state::SharedGlobalState>) {
    {
        let _teardown = dotnet_profiler::phase(dotnet_profiler::HostPhase::Teardown);
        #[cfg(feature = "multithreading")]
        let arena = executor.extract_arena();
        drop(executor);
        shared.shutdown_workers();
        #[cfg(feature = "multithreading")]
        drop(arena);
        // Worker traces may have been emitted after the entry executor's flush.
        shared.tracer.flush();
    }
    // Every VM thread has stopped or is abandoned in native code, so the capture is complete.
    dotnet_profiler::finish();
}

// A test-only environment switch exercises the ordinary CLI VM-error branch after guest output.
#[cfg(debug_assertions)]
fn inject_post_execution_error(result: ExecutorResult) -> ExecutorResult {
    let requested =
        std::env::var("DOTNET_RS_DEBUG_TEST_POST_EXECUTION_ERROR").is_ok_and(|value| value == "1");
    if requested && matches!(&result, ExecutorResult::Exited(_)) {
        ExecutorResult::Error(vm::error::VmError::Intrinsic(
            vm::error::IntrinsicError::Static("debug test requested a post-execution failure"),
        ))
    } else {
        result
    }
}

/// Initialize the rayon global thread pool to a bounded size before any assembly parsing begins.
///
/// dotnetdll fans each per-assembly metadata table across all CPU cores via rayon. On many-core
/// hosts the fork/join + work-stealing coordination dominates actual decode work (measured: >50%
/// of one-shot CPU in rayon/crossbeam machinery). A small pool is ~12% faster end-to-end than
/// all-cores and ~30% faster than single-threaded. The VM and lazy on-demand decode are
/// single-threaded and unaffected. Respects RAYON_NUM_THREADS if set.
fn init_rayon_pool() {
    let n = std::env::var("RAYON_NUM_THREADS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map(|n| n.get().min(4))
                .unwrap_or(1)
        });
    thread_local! {
        /// Keeps a metadata worker registered with the profiler until the worker exits.
        static PROFILING: std::cell::Cell<Option<dotnet_profiler::ThreadRegistration>> =
            const { std::cell::Cell::new(None) };
    }
    // build_global() errors if already initialized; first-call-wins is fine.
    let _ = rayon::ThreadPoolBuilder::new()
        .num_threads(n)
        .thread_name(|index| format!("dotnet metadata {index}"))
        .start_handler(|_| PROFILING.set(Some(dotnet_profiler::register_thread())))
        .build_global();
}

pub fn run_cli() -> ExitCode {
    init_rayon_pool();
    let args = Args::parse();
    let entrypoint_path = PathBuf::from(&args.entrypoint);
    // Registered before loading so that setup on this thread is sampled too; the process exits
    // without dropping it, after `finish_executor` has written the capture.
    let _profiling = dotnet_profiler::register_thread();
    let setup = dotnet_profiler::phase(dotnet_profiler::HostPhase::Setup);

    // Fail loudly on inputs that carry no usable IL, rather than surfacing a
    // confusing downstream parse error. ReadyToRun images keep a CLI header and
    // are classified as Managed.
    match dotnet_assemblies::probe_entry_kind(&entrypoint_path) {
        dotnet_assemblies::EntryKind::Managed => {}
        dotnet_assemblies::EntryKind::NativeAot => {
            eprintln!(
                "error: '{}' appears to be a NativeAOT native image, which is not supported \
                 (it contains no IL). Use a framework-dependent or ReadyToRun build instead.",
                entrypoint_path.display(),
            );
            return ExitCode::from(1);
        }
        dotnet_assemblies::EntryKind::SingleFileBundle => {
            eprintln!(
                "error: '{}' is a single-file bundle, which is not supported. \
                 Publish without -p:PublishSingleFile=true instead.",
                entrypoint_path.display(),
            );
            return ExitCode::from(1);
        }
    }

    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "AssemblyLoader remains thread-confined while Arc provides a uniform ownership model"
    )]
    let loader = match args.assemblies {
        Some(assemblies_dir) => match dotnet_assemblies::AssemblyLoader::new(assemblies_dir) {
            Ok(l) => Arc::new(l),
            Err(e) => {
                eprintln!("Error initializing assembly loader: {}", e);
                return ExitCode::from(1);
            }
        },
        None => {
            let runtimeconfig_path = entrypoint_path.with_extension("runtimeconfig.json");
            if !runtimeconfig_path.exists() {
                let runtimeconfig_name = runtimeconfig_path.file_name().map_or_else(
                    || runtimeconfig_path.display().to_string(),
                    |name| name.to_string_lossy().into_owned(),
                );

                eprintln!(
                    "error: no --assemblies flag and no {} found next to {}",
                    runtimeconfig_name,
                    entrypoint_path.display(),
                );
                return ExitCode::from(1);
            }

            match dotnet_assemblies::AssemblyLoader::new_from_host(&entrypoint_path, None) {
                Ok(l) => Arc::new(l),
                Err(e) => {
                    eprintln!("Error initializing assembly loader: {}", e);
                    return ExitCode::from(1);
                }
            }
        }
    };

    let resolution = match loader.load_resolution_from_file(&entrypoint_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("Error loading entry point: {}", e);
            return ExitCode::from(1);
        }
    };

    let entry_method = match resolution.entry_point {
        Some(EntryPoint::Method(m)) => m,
        Some(EntryPoint::File(f)) => {
            eprintln!(
                "Entry-point files are not supported: {}",
                resolution[f].name
            );
            return ExitCode::from(1);
        }
        None => {
            eprintln!("Expected input module to have an entry point, received one without");
            return ExitCode::from(1);
        }
    };

    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the no-MT CLI executor confines shared state to its run thread"
    )]
    let shared = Arc::new(state::SharedGlobalState::new(loader));
    #[cfg(feature = "multithreading")]
    shared.set_exit_hook(end_process_from_worker);
    let mut executor = vm::Executor::new(shared.clone());

    let td = TypeDescription::new(resolution, entry_method.parent_type());
    let Some(method_index) = td
        .definition()
        .methods
        .iter()
        .position(|m| std::ptr::eq(m, &resolution.definition()[entry_method]))
    else {
        eprintln!("Internal VM error: failed to locate entry method index");
        finish_executor(executor, &shared);
        return ExitCode::from(1);
    };

    let entrypoint = MethodDescription::new(
        td,
        vm::GenericLookup::default(),
        MethodMemberIndex::Method(method_index),
    );
    if let Err(e) = executor.entrypoint(entrypoint) {
        eprintln!("Internal VM error: {}", e);
        executor.wait_for_foreground_workers();
        finish_executor(executor, &shared);
        return ExitCode::from(1);
    }

    setup.end();
    let run = dotnet_profiler::phase(dotnet_profiler::HostPhase::Run);
    let result = executor.run();
    run.end();
    finish_executor(executor, &shared);
    end_process(result)
}

/// Ends the process while the main thread is in a native call that need not return. Every other VM
/// thread has stopped or is abandoned in native code.
#[cfg(feature = "multithreading")]
fn end_process_from_worker(result: ExecutorResult) -> ! {
    dotnet_profiler::finish();
    end_process(result)
}

/// Reports `result` as the CLR would, and exits.
fn end_process(result: ExecutorResult) -> ! {
    #[cfg(debug_assertions)]
    let result = inject_post_execution_error(result);
    match result {
        ExecutorResult::Exited(i) => exit_fast(i as i32),
        ExecutorResult::Threw(exc) => {
            eprintln!("{}", exc);
            exit_fast(1);
        }
        // The CLR reports stack exhaustion with this line and aborts; a shell sees 128 + SIGABRT.
        ExecutorResult::Error(vm::error::VmError::Execution(
            vm::error::ExecutionError::StackOverflow { .. },
        )) => {
            eprintln!("Stack overflow.");
            exit_fast(STACK_OVERFLOW_EXIT_CODE);
        }
        ExecutorResult::Error(e) => {
            eprintln!("Internal VM error: {}", e);
            exit_fast(1);
        }
    }
}

/// Exit status of a process the CLR aborted for stack overflow, as a shell reports it.
const STACK_OVERFLOW_EXIT_CODE: i32 = 134;

/// Flush stdio and exit without running destructors.
///
/// The entry executor and workers have already shut down; remaining process-global caches
/// need not be dropped in a one-shot CLI process. The in-process harness does not use this path.
fn exit_fast(code: i32) -> ! {
    use std::io::Write as _;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    std::process::exit(code)
}
