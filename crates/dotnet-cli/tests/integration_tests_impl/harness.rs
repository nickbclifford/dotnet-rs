use dotnet_assemblies as assemblies;
use dotnet_types::{TypeDescription, members::MethodDescription, resolution::ResolutionS};
use dotnet_vm::{self as vm, state};
use dotnetdll::prelude::*;
use std::{
    io,
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    time::Duration,
};

const MANAGED_EXCEPTION_EXIT_CODE: u8 = 254;

pub fn get_test_timeout(default_secs: u64) -> Duration {
    let secs = std::env::var("DOTNET_TEST_TIMEOUT_SECS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(default_secs);
    Duration::from_secs(secs)
}

#[cfg(not(feature = "fuzzing"))]
thread_local! {
    static PATH_EVENT_CAPTURE: std::cell::RefCell<Option<tracing::Dispatch>> =
        const { std::cell::RefCell::new(None) };
}

/// Whether `metadata` is a reflection-invocation path event captured by the tail-call probe.
#[cfg(not(feature = "fuzzing"))]
fn is_path_event(metadata: &tracing::Metadata<'_>) -> bool {
    metadata.is_event() && metadata.fields().field("reflection_invoke_path").is_some()
}

/// Global subscriber layer that forwards path-selection events to this thread's capture.
#[cfg(not(feature = "fuzzing"))]
struct PathEventForward;

#[cfg(not(feature = "fuzzing"))]
impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for PathEventForward {
    fn register_callsite(
        &self,
        metadata: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        if is_path_event(metadata) {
            tracing::subscriber::Interest::sometimes()
        } else {
            tracing::subscriber::Interest::never()
        }
    }

    fn enabled(
        &self,
        metadata: &tracing::Metadata<'_>,
        _: tracing_subscriber::layer::Context<'_, S>,
    ) -> bool {
        is_path_event(metadata) && PATH_EVENT_CAPTURE.with(|capture| capture.borrow().is_some())
    }

    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        PATH_EVENT_CAPTURE.with(|capture| {
            if let Some(dispatch) = capture.borrow().as_ref()
                && dispatch.enabled(event.metadata())
            {
                dispatch.event(event);
            }
        });
    }
}

/// Runs `f` while path-selection events emitted on this thread reach `subscriber`.
///
/// A scoped `with_default` subscriber is not reliable here. `tracing` caches each callsite's
/// interest process-wide and recomputes it whenever a dispatcher is created, so a parallel
/// test that creates or drops one can leave a counted callsite cached as uninteresting (the
/// tail-call trace probe then saw zero events for its first fixture). One permanent global
/// dispatcher, interested in exactly the counted callsites, never changes that answer.
/// Rebuilding once per call repairs a callsite that was mid-registration when it was installed.
#[cfg(not(feature = "fuzzing"))]
pub fn with_counting_subscriber<S, R>(subscriber: S, f: impl FnOnce() -> R) -> R
where
    S: tracing::Subscriber + Send + Sync + 'static,
{
    use tracing_subscriber::layer::SubscriberExt;
    static INSTALL: std::sync::Once = std::sync::Once::new();
    INSTALL.call_once(|| {
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry().with(PathEventForward),
        )
        .expect("no other global tracing subscriber in the integration tests");
    });
    tracing::callsite::rebuild_interest_cache();
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            PATH_EVENT_CAPTURE.with(|capture| capture.borrow_mut().take());
        }
    }
    PATH_EVENT_CAPTURE.with(|capture| {
        *capture.borrow_mut() = Some(tracing::Dispatch::new(subscriber));
    });
    let _reset = Reset;
    f()
}

pub struct TestHarness {
    pub loader: Arc<assemblies::AssemblyLoader>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionResult {
    pub exit_code: u8,
    pub stderr: Option<String>,
}

impl TestHarness {
    fn fixtures_base_dir() -> PathBuf {
        PathBuf::from(env!("DOTNET_FIXTURES_BASE"))
    }

    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the integration harness is confined to this thread-local test cache"
    )]
    pub fn get() -> Arc<Self> {
        thread_local! {
            static INSTANCE: Arc<TestHarness> = Arc::new(TestHarness::new());
        }
        INSTANCE.with(|i| i.clone())
    }

    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the AssemblyLoader fixture is confined to this thread-local integration harness"
    )]
    pub(crate) fn new() -> Self {
        let assemblies_path = assemblies::find_dotnet_app_path()
            .expect("could not find .NET shared path")
            .to_str()
            .unwrap()
            .to_string();
        let loader = assemblies::AssemblyLoader::new(assemblies_path)
            .expect("Failed to create AssemblyLoader");
        Self {
            loader: Arc::new(loader),
        }
    }

    pub fn build(&self, fixture_path: &Path) -> io::Result<PathBuf> {
        let file_name = fixture_path.file_stem().unwrap().to_str().unwrap();
        let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let output_dir = Self::fixtures_base_dir().join("adhoc").join(file_name);

        let fixture_path_abs = if fixture_path.is_absolute() {
            fixture_path.to_path_buf()
        } else {
            manifest_dir.join(fixture_path)
        };

        let absolute_file = std::fs::canonicalize(&fixture_path_abs)?;
        let dll_path = output_dir.join("SingleFile.dll");

        if dll_path.exists() {
            let source_mtime = std::fs::metadata(&fixture_path_abs)?.modified()?;
            let dll_mtime = std::fs::metadata(&dll_path)?.modified()?;
            if source_mtime <= dll_mtime {
                return Ok(dll_path);
            }
        }

        let status = Command::new("dotnet")
            .args([
                "build",
                manifest_dir
                    .join("tests/SingleFile.csproj")
                    .to_str()
                    .unwrap(),
                "-p:AllowUnsafeBlocks=true",
                &format!("-p:TestFile={}", absolute_file.display()),
                "-o",
                output_dir.to_str().unwrap(),
                &format!(
                    "-p:BaseIntermediateOutputPath={}/",
                    output_dir.join("obj").display()
                ),
                "-v:q",
                "--nologo",
            ])
            .status()?;
        assert!(
            status.success(),
            "dotnet build failed for {:?}",
            fixture_path
        );
        Ok(dll_path)
    }

    pub fn ensure_dll(&self, fixture_path: &Path) -> PathBuf {
        let prebuilt = self.prebuilt_dll_path(fixture_path);
        if prebuilt.exists() {
            return prebuilt;
        }

        eprintln!(
            "WARNING: Prebuilt DLL missing at {:?}. Lazy compiling {:?} using SingleFile.csproj...",
            prebuilt, fixture_path
        );
        self.build(fixture_path)
            .expect("failed to lazy compile fixture")
    }

    pub fn prebuilt_dll_path(&self, fixture_path: &Path) -> PathBuf {
        let fixtures_base = Self::fixtures_base_dir();
        let file_name = fixture_path.file_stem().unwrap().to_str().unwrap();
        if let Ok(relative_path) = fixture_path.strip_prefix("tests/fixtures") {
            let parent = relative_path.parent().unwrap_or_else(|| Path::new(""));
            fixtures_base
                .join(parent)
                .join(file_name)
                .join("SingleFile.dll")
        } else {
            // Not a standard fixture path, just return something that won't exist
            fixtures_base
                .join("non-existent")
                .join(file_name)
                .join("SingleFile.dll")
        }
    }

    pub fn run_with_timeout(&self, dll_path: &Path, timeout: Duration) -> ExecutionResult {
        let resolution = self.loader.load_resolution_from_file(dll_path).unwrap();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the no-MT harness keeps shared state on its sole executor"
        )]
        let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&self.loader)));
        self.run_with_shared_timeout(resolution, shared, timeout)
    }

    pub fn run_with_shared_timeout(
        &self,
        resolution: ResolutionS,
        shared: Arc<state::SharedGlobalState>,
        timeout: Duration,
    ) -> ExecutionResult {
        self.run_with_shared_timeout_observed(resolution, shared, timeout, |_, _, _| {})
    }

    pub(super) fn run_with_shared_timeout_observed<F>(
        &self,
        resolution: ResolutionS,
        shared: Arc<state::SharedGlobalState>,
        timeout: Duration,
        observe: F,
    ) -> ExecutionResult
    where
        F: FnOnce(&state::SharedGlobalState, TypeDescription, &ExecutionResult),
    {
        let (completion_tx, completion_rx) = std::sync::mpsc::channel();
        let abort_signal = shared.abort_signal();
        let timeout_waiter =
            std::thread::spawn(move || match completion_rx.recv_timeout(timeout) {
                Ok(()) => false,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    abort_signal.request_abort();
                    true
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => false,
            });

        let result = self.run_with_shared_internal(resolution, shared, observe, |_| {}, true);
        let _ = completion_tx.send(());
        if timeout_waiter.join().expect("Timeout waiter panicked") {
            panic!("Execution timed out after {:?}", timeout);
        }
        result
    }

    pub fn run(&self, dll_path: &Path) -> u8 {
        let resolution = self.loader.load_resolution_from_file(dll_path).unwrap();
        #[allow(
            clippy::arc_with_non_send_sync,
            reason = "the no-MT harness keeps shared state on its sole executor"
        )]
        let shared = Arc::new(state::SharedGlobalState::new(Arc::clone(&self.loader)));
        self.run_with_shared(resolution, shared).exit_code
    }

    pub fn run_with_shared(
        &self,
        resolution: ResolutionS,
        shared: Arc<state::SharedGlobalState>,
    ) -> ExecutionResult {
        self.run_with_shared_internal(resolution, shared, |_, _, _| {}, |_| {}, true)
    }

    #[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
    pub fn run_with_shared_observed<O>(
        &self,
        resolution: ResolutionS,
        shared: Arc<state::SharedGlobalState>,
        observe: O,
    ) -> ExecutionResult
    where
        O: FnOnce(&state::SharedGlobalState, TypeDescription, &ExecutionResult),
    {
        self.run_with_shared_internal(resolution, shared, observe, |_| {}, true)
    }

    #[cfg(feature = "multithreading")]
    pub fn run_with_shared_signal_then_wait<F>(
        &self,
        resolution: ResolutionS,
        shared: Arc<state::SharedGlobalState>,
        release_gate: &Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        on_result: F,
    ) where
        F: FnOnce(ExecutionResult),
    {
        self.run_with_shared_internal(
            resolution,
            shared,
            |_, _, _| {},
            |result| {
                on_result(result);
                let (lock, condvar) = &**release_gate;
                let mut released = lock.lock().expect("release gate lock poisoned");
                while !*released {
                    released = condvar
                        .wait(released)
                        .expect("release gate wait lock poisoned");
                }
            },
            false,
        );
    }

    /// `shutdown` performs process teardown (`shutdown_workers`) after this executor. Callers
    /// that run several entry executors over one shared VM pass `false` and shut down once,
    /// after the last executor, because shutdown cancels every remaining executor.
    fn run_with_shared_internal<F, O>(
        &self,
        resolution: ResolutionS,
        shared: Arc<state::SharedGlobalState>,
        observe: O,
        on_complete: F,
        shutdown: bool,
    ) -> ExecutionResult
    where
        F: FnOnce(ExecutionResult),
        O: FnOnce(&state::SharedGlobalState, TypeDescription, &ExecutionResult),
    {
        let mut executor = vm::Executor::new(shared.clone());
        let entry_method = match resolution.entry_point {
            Some(EntryPoint::Method(m)) => m,
            Some(EntryPoint::File(f)) => todo!("find entry point in file {}", resolution[f].name),
            None => panic!("expected input module to have an entry point, received one without"),
        };
        let td = TypeDescription::new(resolution, entry_method.parent_type());
        let method_index = td
            .definition()
            .methods
            .iter()
            .position(|m| std::ptr::eq(m, &resolution.definition()[entry_method]))
            .unwrap();

        let method = MethodDescription::new(
            td,
            vm::GenericLookup::default(),
            MethodMemberIndex::Method(method_index),
        );
        if let Err(e) = executor.entrypoint(method) {
            let msg = format!("Entrypoint setup error: {:?}", e);
            eprintln!("{}", msg);
            executor.wait_for_foreground_workers();
            drop(executor);
            if shutdown {
                shared.shutdown_workers();
            }
            let result = ExecutionResult {
                exit_code: 255,
                stderr: Some(msg),
            };
            on_complete(result.clone());
            return result;
        }

        let result = match executor.run() {
            vm::ExecutorResult::Exited(code) => ExecutionResult {
                exit_code: code,
                stderr: None,
            },
            vm::ExecutorResult::Threw(e) => {
                let msg = format!("Execution threw: {:?}", e);
                eprintln!("{}", msg);
                ExecutionResult {
                    exit_code: MANAGED_EXCEPTION_EXIT_CODE,
                    stderr: Some(msg),
                }
            }
            vm::ExecutorResult::Error(e) => {
                let msg = format!("Execution error: {:?}", e);
                eprintln!("{}", msg);
                ExecutionResult {
                    exit_code: 255,
                    stderr: Some(msg),
                }
            }
        };

        // Observe scalars before the executor or its arena is torn down. This callback
        // must never block: the executor is still registered with the GC coordinator.
        observe(&shared, td, &result);

        // In multithreading mode, extract the arena BEFORE dropping the executor.
        // Other threads may still be executing and accessing shared static references
        // that point into this arena's memory, so we must keep it alive until after
        // the on_complete callback (and any gate waits) finish.
        #[cfg(feature = "multithreading")]
        let arena_guard = executor.extract_arena();

        // Drop the executor BEFORE calling on_complete to avoid STW deadlocks.
        //
        // Executor::drop unregisters the arena from the GC coordinator first, then
        // unregisters the thread. If we kept the executor alive across on_complete, a
        // caller that blocks inside on_complete (e.g. run_with_shared_signal_then_wait
        // waiting on the release-gate condvar) would leave this thread still registered
        // with the GC coordinator. Any concurrent arena that triggers a collection would
        // then dispatch GCCommand::MarkAll to this thread's ArenaHandle; the blocked
        // thread never calls safe_point again, so wait_on_other_arenas hangs forever.
        //
        // The arena has already been extracted above (in multithreading mode), so
        // Executor::drop releases only its reservation; the thread-affine guard
        // independently owns storage and drains its exact registration below.
        drop(executor);
        if shutdown {
            shared.shutdown_workers();
        }

        on_complete(result.clone());

        // In multithreading mode, drop the arena AFTER on_complete (and any gate waits) finish.
        #[cfg(feature = "multithreading")]
        drop(arena_guard);

        result
    }

    /// Runs the CLI binary as a subprocess and captures its output.
    #[cfg(not(feature = "fuzzing"))]
    pub fn cli_command(&self, dll_path: &Path) -> Command {
        let assemblies_path =
            assemblies::find_dotnet_app_path().expect("could not find .NET shared path");
        // Spawn the VM itself, so a deadline can kill it and close its output pipes.
        let bin_path = std::env::var_os("CARGO_BIN_EXE_dotnet-rs")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_dotnet-rs").into());
        let mut command = Command::new(bin_path);
        command.args([
            "-a",
            assemblies_path.to_str().unwrap(),
            dll_path.to_str().unwrap(),
        ]);
        command
    }

    /// The CLI binary run on `dll_path` with no `-a`: it takes the shared framework from the
    /// runtimeconfig next to the assembly, as `dotnet` does.
    #[cfg(not(feature = "fuzzing"))]
    pub fn cli_command_from_runtimeconfig(dll_path: &Path) -> Command {
        let bin_path = std::env::var_os("CARGO_BIN_EXE_dotnet-rs")
            .unwrap_or_else(|| env!("CARGO_BIN_EXE_dotnet-rs").into());
        let mut command = Command::new(bin_path);
        command.arg(dll_path);
        command
    }

    #[cfg(not(feature = "fuzzing"))]
    pub fn run_cli(&self, dll_path: &Path) -> (u8, String) {
        let output = crate::integration_tests_impl::diff_harness::fixture_output(
            &mut self.cli_command(dll_path),
            "VM",
        );

        let exit_code = output.status.code().unwrap_or(255) as u8;
        let stdout = String::from_utf8_lossy(&output.stdout).to_string();

        (exit_code, stdout)
    }

    /// Orchestrates a multi-arena test with the given fixture.
    #[cfg(feature = "multithreading")]
    pub fn run_multi_arena_fixture(
        self: &Arc<Self>,
        dll_path: &Path,
        thread_count: usize,
        expected_exit_code: u8,
        timeout: Duration,
        test_name: &str,
    ) {
        use std::sync::mpsc;
        use std::thread;

        let resolution = self
            .loader
            .load_resolution_from_file(dll_path)
            .expect("Failed to load assembly");

        let (tx, rx) = mpsc::channel();
        let mut abort_flags = Vec::new();
        let mut handles = Vec::new();
        let release_gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));

        let shared = Arc::new(state::SharedGlobalState::new(self.loader.clone()));
        for _ in 0..thread_count {
            let harness = self.clone();
            let tx = tx.clone();
            let shared = Arc::clone(&shared);
            let release_gate = Arc::clone(&release_gate);
            abort_flags.push(shared.abort_signal());

            let handle = thread::spawn(move || {
                harness.run_with_shared_signal_then_wait(
                    resolution,
                    shared,
                    &release_gate,
                    move |result| {
                        let _ = tx.send(result);
                    },
                );
            });
            handles.push(handle);
        }
        drop(tx);

        let start = std::time::Instant::now();
        let mut test_error = None;

        for _ in 0..thread_count {
            let remaining = timeout.saturating_sub(start.elapsed());
            match rx.recv_timeout(remaining) {
                Ok(result) => {
                    if result.exit_code != expected_exit_code {
                        test_error = Some(format!(
                            "Multi-arena test {} failed: expected exit code {}, got {}. Stderr: {:?}",
                            test_name, expected_exit_code, result.exit_code, result.stderr
                        ));
                        break;
                    }
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                    for flag in &abort_flags {
                        flag.request_abort();
                    }
                    test_error = Some(format!("TIMEOUT in {}", test_name));
                    break;
                }
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                    test_error = Some(format!(
                        "Multi-arena test {test_name} worker exited without an entry result"
                    ));
                    break;
                }
            }
        }

        if let Some(err) = test_error {
            for flag in &abort_flags {
                flag.request_abort();
            }
            {
                let (lock, condvar) = &*release_gate;
                let mut released = lock.lock().expect("release gate lock poisoned");
                *released = true;
                condvar.notify_all();
            }
            let worker_result = join_multi_arena_workers(handles, test_name);
            // Process teardown runs once, after the last entry executor.
            shared.shutdown_workers();
            if let Err(worker_error) = worker_result {
                panic!("{err}; {worker_error}");
            }
            panic!("{err}");
        }

        {
            let (lock, condvar) = &*release_gate;
            let mut released = lock.lock().expect("release gate lock poisoned");
            *released = true;
            condvar.notify_all();
        }
        let worker_result = join_multi_arena_workers(handles, test_name);
        // Process teardown runs once, after the last entry executor.
        shared.shutdown_workers();
        if let Err(error) = worker_result {
            panic!("{error}");
        }
    }
}

#[cfg(feature = "multithreading")]
fn join_multi_arena_workers(
    handles: Vec<std::thread::JoinHandle<()>>,
    test_name: &str,
) -> Result<(), String> {
    let mut panicked = Vec::new();
    for (index, handle) in handles.into_iter().enumerate() {
        if handle.join().is_err() {
            panicked.push(index);
        }
    }
    if panicked.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "Multi-arena test {test_name} worker(s) {panicked:?} panicked after entry execution"
        ))
    }
}

#[cfg(all(test, feature = "multithreading"))]
#[test]
fn multi_arena_worker_panic_after_release_is_reported() {
    use std::{sync::mpsc, time::Duration};

    let (result_tx, result_rx) = mpsc::channel();
    let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
    let worker_gate = Arc::clone(&gate);
    let handle = std::thread::spawn(move || {
        result_tx.send(()).unwrap();
        let (lock, condvar) = &*worker_gate;
        let mut released = lock.lock().unwrap();
        while !*released {
            released = condvar.wait(released).unwrap();
        }
        panic!("injected arena teardown panic");
    });

    result_rx
        .recv_timeout(Duration::from_secs(1))
        .expect("worker entry result");
    {
        let (lock, condvar) = &*gate;
        *lock.lock().unwrap() = true;
        condvar.notify_all();
    }

    let error = join_multi_arena_workers(vec![handle], "teardown control").unwrap_err();
    assert!(error.contains("worker(s) [0] panicked"), "{error}");
}

#[test]
fn fixtures_base_is_not_crate_local() {
    let fixtures_base = TestHarness::fixtures_base_dir();
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));

    assert!(
        !fixtures_base.starts_with(&manifest_dir),
        "expected DOTNET_FIXTURES_BASE to be outside the crate directory; base={:?} manifest={:?}",
        fixtures_base,
        manifest_dir
    );
}
