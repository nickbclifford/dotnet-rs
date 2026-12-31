#[cfg(not(feature = "fuzzing"))]
fn output_with_deadline(
    command: &mut std::process::Command,
    timeout: std::time::Duration,
) -> (std::process::Output, bool) {
    use std::{io::Read, process::Stdio, time::Instant};

    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to start fixture process");
    // Drain both pipes while the child runs, including when its output exceeds pipe capacity.
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let stdout_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stdout.read_to_end(&mut bytes).expect("read fixture stdout");
        bytes
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).expect("read fixture stderr");
        bytes
    });
    let deadline = Instant::now() + timeout;
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait().expect("wait for fixture") {
            break (status, false);
        }
        if Instant::now() >= deadline {
            // The process may have exited between try_wait and kill.
            if let Err(error) = child.kill()
                && child.try_wait().expect("wait for fixture").is_none()
            {
                panic!("failed to kill timed-out fixture: {error}");
            }
            break (child.wait().expect("reap fixture"), true);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    (
        std::process::Output {
            status,
            stdout: stdout_reader
                .join()
                .expect("fixture stdout reader panicked"),
            stderr: stderr_reader
                .join()
                .expect("fixture stderr reader panicked"),
        },
        timed_out,
    )
}

#[cfg(not(feature = "fuzzing"))]
/// `dotnet <dll>` in invariant globalization mode, which is the only mode the VM has
/// (`System.Globalization.Invariant` in `SharedGlobalState`). Without it the CLR formats with
/// the host's culture and culture-sensitive output differs for a reason that is not a VM defect.
pub(super) fn clr_command(dll: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new("dotnet");
    command
        .arg(dll)
        .env("DOTNET_SYSTEM_GLOBALIZATION_INVARIANT", "1");
    command
}

#[cfg(not(feature = "fuzzing"))]
pub(super) fn fixture_output(
    command: &mut std::process::Command,
    runtime: &str,
) -> std::process::Output {
    let timeout = crate::integration_tests_impl::harness::get_test_timeout(120);
    let (output, timed_out) = output_with_deadline(command, timeout);
    assert!(
        !timed_out,
        "{runtime} fixture timed out after {timeout:?}\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

#[cfg(all(not(feature = "fuzzing"), debug_assertions))]
fn output_with_file_stdout_deadline(
    command: &mut std::process::Command,
    stdout_path: &std::path::Path,
    timeout: std::time::Duration,
) -> (std::process::Output, bool) {
    use std::{fs::File, io::Read, process::Stdio, time::Instant};

    let mut child = command
        .stdout(Stdio::from(
            File::create(stdout_path).expect("create captured stdout file"),
        ))
        .stderr(Stdio::piped())
        .spawn()
        .expect("failed to start fixture process");
    let mut stderr = child.stderr.take().unwrap();
    let stderr_reader = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        stderr.read_to_end(&mut bytes).expect("read fixture stderr");
        bytes
    });
    let deadline = Instant::now() + timeout;
    let (status, timed_out) = loop {
        if let Some(status) = child.try_wait().expect("wait for fixture") {
            break (status, false);
        }
        if Instant::now() >= deadline {
            if let Err(error) = child.kill()
                && child.try_wait().expect("wait for fixture").is_none()
            {
                panic!("failed to kill timed-out fixture: {error}");
            }
            break (child.wait().expect("reap fixture"), true);
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let output = std::process::Output {
        status,
        stdout: std::fs::read(stdout_path).expect("read captured stdout file"),
        stderr: stderr_reader
            .join()
            .expect("fixture stderr reader panicked"),
    };
    (output, timed_out)
}

#[cfg(all(test, not(feature = "fuzzing"), unix))]
#[test]
fn fixture_deadline_captures_partial_output_and_drains_pipes() {
    use std::{process::Command, time::Duration};
    let (output, timed_out) = output_with_deadline(
        Command::new("sh").args([
            "-c",
            "head -c 131072 /dev/zero; printf 'partial stdout'; printf 'partial stderr' >&2; exec sleep 30",
        ]),
        Duration::from_secs(2),
    );
    assert!(timed_out);
    assert!(output.stdout.ends_with(b"partial stdout"));
    assert_eq!(output.stderr, b"partial stderr");
}

#[cfg(all(not(feature = "fuzzing"), debug_assertions))]
#[test]
fn stdout_is_preserved_on_internal_error_exit_with_pipe_and_file_capture() {
    use crate::integration_tests_impl::harness::TestHarness;
    use std::{
        path::{Path, PathBuf},
        process::Output,
        time::{SystemTime, UNIX_EPOCH},
    };

    const EXPECTED_STDOUT: &[u8] = b"stdout written before return\nwithout trailing newline";
    const EXPECTED_STDERR: &[u8] =
        b"Internal VM error: Intrinsic error: Intrinsic error: debug test requested a post-execution failure\n";

    // Stderr is compared exactly, so the child must not inherit the GC trace that some CI lanes
    // enable through DOTNET_TRACE_GC_PTR_READ.
    fn internal_error_command(harness: &TestHarness, dll_path: &Path) -> std::process::Command {
        let mut command = harness.cli_command(dll_path);
        command
            .env("DOTNET_RS_DEBUG_TEST_POST_EXECUTION_ERROR", "1")
            .env_remove("DOTNET_TRACE_GC_PTR_READ");
        command
    }

    fn assert_internal_error_output(output: Output) {
        assert_eq!(output.status.code(), Some(1));
        assert_eq!(output.stdout, EXPECTED_STDOUT);
        assert_eq!(output.stderr, EXPECTED_STDERR);
    }

    struct RemoveFileOnDrop(PathBuf);
    impl Drop for RemoveFileOnDrop {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    let harness = TestHarness::get();
    let dll_path = harness.ensure_dll(Path::new(
        "tests/fixtures/basic/stdout_before_internal_error_42.cs",
    ));

    let mut pipe_command = internal_error_command(&harness, &dll_path);
    assert_internal_error_output(fixture_output(&mut pipe_command, "VM pipe capture"));

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock is after Unix epoch")
        .as_nanos();
    let stdout_path = std::env::temp_dir().join(format!(
        "dotnet-rs-stdout-error-{}-{nonce}.out",
        std::process::id()
    ));
    let _remove_stdout_file = RemoveFileOnDrop(stdout_path.clone());
    let mut file_command = internal_error_command(&harness, &dll_path);
    let (file_output, timed_out) = output_with_file_stdout_deadline(
        &mut file_command,
        &stdout_path,
        crate::integration_tests_impl::harness::get_test_timeout(120),
    );
    assert!(!timed_out, "VM file capture timed out");
    assert_internal_error_output(file_output);
}

macro_rules! diff_test {
    ($name:ident, $fixture_path:expr) => {
        diff_test!($name, $fixture_path, 42);
    };
    ($name:ident, $fixture_path:expr, $expected_exit_code:expr) => {
        #[cfg(not(feature = "fuzzing"))]
        #[test]
        fn $name() {
            use crate::integration_tests_impl::harness::TestHarness;
            use std::path::Path;

            let harness = TestHarness::get();
            let dll_path = harness.ensure_dll(Path::new($fixture_path));

            let dotnet_output = fixture_output(&mut clr_command(&dll_path), "CLR");
            let dotnet_exit_code = dotnet_output.status.code().unwrap_or(255) as u8;
            let dotnet_stdout = String::from_utf8_lossy(&dotnet_output.stdout).to_string();

            let vm_output = fixture_output(&mut harness.cli_command(&dll_path), "VM");
            let dotnet_rs_exit_code = vm_output.status.code().unwrap_or(255) as u8;
            let dotnet_rs_stdout = String::from_utf8_lossy(&vm_output.stdout);
            let vm_stderr = String::from_utf8_lossy(&vm_output.stderr);

            assert_eq!(
                dotnet_exit_code,
                $expected_exit_code,
                "sanity check failed: unexpected dotnet exit code; CLR stderr: {}",
                String::from_utf8_lossy(&dotnet_output.stderr)
            );
            assert_eq!(
                dotnet_rs_exit_code, dotnet_exit_code,
                "dotnet-rs exit code diverged from dotnet; VM stderr: {vm_stderr}"
            );
            assert_eq!(
                dotnet_rs_stdout, dotnet_stdout,
                "dotnet-rs stdout diverged from dotnet; VM stderr: {vm_stderr}"
            );
        }
    };
}

macro_rules! diff_test_exit_code {
    ($name:ident, $fixture_path:expr, $expected_exit_code:expr) => {
        #[cfg(not(feature = "fuzzing"))]
        #[test]
        fn $name() {
            use crate::integration_tests_impl::harness::TestHarness;
            use std::path::Path;

            let harness = TestHarness::get();
            let dll_path = harness.ensure_dll(Path::new($fixture_path));

            let dotnet_output = fixture_output(&mut clr_command(&dll_path), "CLR");
            let dotnet_exit_code = dotnet_output.status.code().unwrap_or(255) as u8;

            let vm_output = fixture_output(&mut harness.cli_command(&dll_path), "VM");
            let dotnet_rs_exit_code = vm_output.status.code().unwrap_or(255) as u8;
            let expected_exit_code: u8 = $expected_exit_code;

            assert_eq!(
                dotnet_exit_code,
                expected_exit_code,
                "sanity check failed: dotnet should return fixture exit code {}; CLR stderr: {}",
                expected_exit_code,
                String::from_utf8_lossy(&dotnet_output.stderr)
            );
            assert_eq!(
                dotnet_rs_exit_code,
                dotnet_exit_code,
                "dotnet-rs exit code diverged from dotnet; VM stderr: {}",
                String::from_utf8_lossy(&vm_output.stderr)
            );
        }
    };
}

#[cfg(feature = "multithreading")]
diff_test!(
    memmove_overlap_gc_matches_dotnet,
    "tests/fixtures/unsafe/memmove_overlap_gc_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    bulk_fill_gc_matches_dotnet,
    "tests/fixtures/unsafe/bulk_fill_gc_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    string_equality_gc_matches_dotnet,
    "tests/fixtures/strings/equality_gc_42.cs"
);

// The in-process fixture tests end the VM. These also end the process.
#[cfg(feature = "multithreading")]
diff_test!(
    exit_during_call_matches_dotnet,
    "tests/fixtures/pinvoke/exit_during_call_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    environment_exit_during_call_matches_dotnet,
    "tests/fixtures/pinvoke/environment_exit_during_call_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    foreground_call_outlives_main_matches_dotnet,
    "tests/fixtures/pinvoke/foreground_call_outlives_main_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    exit_race_matches_dotnet,
    "tests/fixtures/pinvoke/exit_race_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    socket_exit_matches_dotnet,
    "tests/fixtures/pinvoke/socket_exit_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    exit_race_with_main_matches_dotnet,
    "tests/fixtures/pinvoke/exit_race_with_main_42.cs"
);

// The main thread does not come back in these, so only a host with an exit hook can end them.
#[cfg(feature = "multithreading")]
diff_test!(
    exit_while_main_is_in_native_code_matches_dotnet,
    "tests/debug_fixtures/exit_main_in_native_call_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    exit_while_main_reads_a_line_matches_dotnet,
    "tests/debug_fixtures/exit_main_in_read_line_42.cs"
);

/// The exit code differs from the one of `dotnet`, as for every unhandled exception.
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
#[test]
fn unhandled_exception_while_main_is_in_native_code_ends_the_process() {
    use crate::integration_tests_impl::harness::TestHarness;
    use std::path::Path;

    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new(
        "tests/debug_fixtures/throw_main_in_native_call.cs",
    ));
    let expected = fixture_output(&mut clr_command(&dll), "CLR");
    let actual = fixture_output(&mut harness.cli_command(&dll), "VM");
    let stderr = String::from_utf8_lossy(&actual.stderr);
    assert_eq!(String::from_utf8_lossy(&expected.stdout), "throwing\n");
    assert_eq!(actual.stdout, expected.stdout, "{stderr}");
    assert_eq!(actual.status.code(), Some(1), "{stderr}");
    for output in [&expected, &actual] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("System.InvalidOperationException: boom"),
            "{stderr}"
        );
    }
}

/// The finalizer thread never returns from native code. The program still loads literals and
/// `Type` objects that it had not used before, and `Main` returns, but the process does not exit.
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
#[test]
fn finalizer_that_never_returns_from_native_code_matches_dotnet() {
    use crate::integration_tests_impl::harness::{TestHarness, get_test_timeout};
    use std::{
        io::{BufRead, BufReader},
        path::Path,
        process::{Child, Command, Stdio},
        sync::mpsc,
        time::{Duration, Instant},
    };

    struct KillOnDrop(Child);
    impl Drop for KillOnDrop {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn output_of_running_process(mut command: Command, runtime: &str) -> Vec<String> {
        let mut child = KillOnDrop(command.stdout(Stdio::piped()).spawn().unwrap());
        let stdout = BufReader::new(child.0.stdout.take().unwrap());
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                let _ = sender.send(line);
            }
        });
        let deadline = Instant::now() + get_test_timeout(120);
        let mut output = Vec::new();
        while output.last().is_none_or(|line| line != "returning") {
            match lines.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(line) => output.push(line),
                Err(error) => panic!("{runtime} stopped printing after {output:?}: {error}"),
            }
        }
        std::thread::sleep(Duration::from_millis(500));
        let status = child.0.try_wait().unwrap();
        assert!(status.is_none(), "{runtime} exited: {status:?}");
        output.extend(lines.try_iter());
        output
    }

    let harness = TestHarness::get();
    let dll = harness.ensure_dll(Path::new("tests/debug_fixtures/finalizer_never_returns.cs"));
    let expected = output_of_running_process(clr_command(&dll), "CLR");
    assert_eq!(expected.len(), 4, "{expected:?}");
    let actual = output_of_running_process(harness.cli_command(&dll), "VM");
    assert_eq!(actual, expected);
}

diff_test!(
    stdout_before_internal_error_matches_dotnet,
    "tests/fixtures/basic/stdout_before_internal_error_42.cs"
);

diff_test!(
    intrinsic_estimates_match_dotnet,
    "tests/fixtures/arithmetic/intrinsic_estimates_42.cs"
);
diff_test!(
    unsafe_copy_unbox_matches_dotnet,
    "tests/fixtures/unsafe/unsafe_copy_unbox_42.cs"
);
diff_test!(
    volatile_barriers_match_dotnet,
    "tests/fixtures/threading/volatile_barriers_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    volatile_barrier_publication_matches_dotnet,
    "tests/fixtures/threading/volatile_barrier_publication_mt_42.cs"
);

diff_test!(
    default_comparers_matches_dotnet,
    "tests/fixtures/generics/default_comparers_42.cs"
);
diff_test!(
    value_type_equality_matches_dotnet,
    "tests/fixtures/structs/value_type_equality_42.cs"
);
diff_test!(
    inline_array_heap_field_matches_dotnet,
    "tests/fixtures/structs/inline_array_heap_field_42.cs"
);
diff_test!(
    inline_array_static_copy_matches_dotnet,
    "tests/fixtures/structs/inline_array_static_copy_42.cs"
);
diff_test!(
    inline_array_static_fields_match_dotnet,
    "tests/fixtures/structs/inline_array_static_fields_42.cs"
);
diff_test!(
    covariant_store_check_matches_dotnet,
    "tests/fixtures/arrays/covariant_store_check_42.cs"
);
diff_test!(
    array_get_value_boxes_matches_dotnet,
    "tests/fixtures/arrays/get_value_boxes_42.cs"
);
diff_test!(
    get_type_by_name_matches_dotnet,
    "tests/fixtures/reflection/get_type_by_name_42.cs"
);
diff_test!(
    array_copy_conversions_matches_dotnet,
    "tests/fixtures/arrays/copy_conversions_42.cs"
);
diff_test!(
    general_array_elements_matches_dotnet,
    "tests/fixtures/arrays/general_array_elements_42.cs"
);
diff_test!(
    general_array_refs_matches_dotnet,
    "tests/fixtures/arrays/general_array_refs_42.cs"
);
diff_test!(
    general_array_readonly_address_matches_dotnet,
    "tests/fixtures/arrays/general_array_readonly_address_42.cs"
);
diff_test!(
    general_array_set_checks_type_matches_dotnet,
    "tests/fixtures/arrays/general_array_set_checks_type_42.cs"
);
diff_test!(
    general_array_index_range_matches_dotnet,
    "tests/fixtures/arrays/general_array_index_range_42.cs"
);
diff_test!(
    general_array_foreach_matches_dotnet,
    "tests/fixtures/arrays/general_array_foreach_42.cs"
);
diff_test!(
    general_array_allocation_limits_matches_dotnet,
    "tests/fixtures/arrays/general_array_allocation_limits_42.cs"
);
diff_test!(
    array_as_generic_list_matches_dotnet,
    "tests/fixtures/arrays/array_as_generic_list_42.cs"
);
diff_test!(
    general_array_get_set_value_matches_dotnet,
    "tests/fixtures/arrays/general_array_get_set_value_42.cs"
);
diff_test!(
    general_array_rank_checks_matches_dotnet,
    "tests/fixtures/arrays/general_array_rank_checks_42.cs"
);
diff_test!(
    array_set_value_conversions_matches_dotnet,
    "tests/fixtures/arrays/set_value_conversions_42.cs"
);
diff_test!(
    array_copy_checks_matches_dotnet,
    "tests/fixtures/arrays/copy_checks_42.cs"
);
diff_test!(
    array_structural_hash_matches_dotnet,
    "tests/fixtures/arrays/structural_hash_42.cs"
);
diff_test!(
    array_structural_comparison_matches_dotnet,
    "tests/fixtures/arrays/structural_comparison_42.cs"
);
diff_test!(
    array_buffer_block_copy_matches_dotnet,
    "tests/fixtures/arrays/buffer_block_copy_42.cs"
);
diff_test!(
    array_create_instance_matches_dotnet,
    "tests/fixtures/arrays/create_instance_42.cs"
);
diff_test!(
    array_create_instance_checks_matches_dotnet,
    "tests/fixtures/arrays/create_instance_checks_42.cs"
);
diff_test!(
    array_reflection_constructors_matches_dotnet,
    "tests/fixtures/arrays/reflection_constructors_42.cs"
);
diff_test!(
    array_reflection_methods_matches_dotnet,
    "tests/fixtures/arrays/reflection_methods_42.cs"
);
diff_test!(
    reflection_inherited_members_matches_dotnet,
    "tests/fixtures/reflection/inherited_members_42.cs"
);
diff_test!(
    reflection_activator_arguments_matches_dotnet,
    "tests/fixtures/reflection/activator_arguments_42.cs"
);
diff_test!(
    reflection_is_assignable_from_matches_dotnet,
    "tests/fixtures/reflection/is_assignable_from_42.cs"
);
diff_test!(
    array_type_members_matches_dotnet,
    "tests/fixtures/reflection/array_type_members_42.cs"
);
diff_test!(
    closure_capture_field_handle_matches_dotnet,
    "tests/fixtures/expressions/closure_capture_field_handle_42.cs"
);
diff_test!(
    json_deserialize_array_matches_dotnet,
    "tests/fixtures/reflection/json_deserialize_array_42.cs"
);
diff_test!(
    enum_base_array_store_matches_dotnet,
    "tests/fixtures/arrays/enum_base_array_store_42.cs"
);
diff_test!(
    alternate_lookup_matches_dotnet,
    "tests/fixtures/generics/alternate_lookup_42.cs"
);
diff_test!(
    gc_collect_negative_generation_matches_dotnet,
    "tests/fixtures/exceptions/gc_collect_negative_count_smoke_42.cs"
);
diff_test!(
    fresh_string_storage_unshared_matches_dotnet,
    "tests/fixtures/strings/fresh_string_storage_unshared_42.cs"
);
diff_test!(flags_format_42, "tests/fixtures/enums/flags_format_42.cs");
#[cfg(feature = "multithreading")]
diff_test!(
    enum_info_cache_mt_42,
    "tests/fixtures/enums/enum_info_cache_mt_42.cs"
);

diff_test!(
    string_char_repeat_matches_dotnet,
    "tests/fixtures/strings/string_char_repeat_42.cs"
);

diff_test!(
    string_interning_matches_dotnet,
    "tests/fixtures/strings/string_interning_42.cs"
);

// Rejected candidates: structs/interlocked_misaligned_1 (intentional ECMA alignment
// divergence);
// exceptions/unhandled_exception_254 (the in-process fixture oracle is reserved code 254, while
// the unchanged subprocess behavior is real .NET exit 134 versus dotnet-rs CLI exit 1 for
// unhandled exceptions); exceptions/gc_collect_negative_count_smoke_42 (kept exit-only because
// the CLR rejects the argument while the VM's known behavior differs);
// structs/explicit_layout_0 (real .NET exits 134); unsafe/managed_ptr_size_0 (fat pointer
// representation); and threading/threading_*_0 (exit-code-only comparison has no signal).
// The original expression-compilation case is retained while the canonical set expands coverage.
#[cfg(all(feature = "multithreading", not(feature = "fuzzing"), unix))]
#[test]
fn threading_fatal_exceptions_match_dotnet() {
    use crate::integration_tests_impl::harness::TestHarness;
    use std::{
        os::unix::process::ExitStatusExt,
        path::Path,
        process::{Command, Output, Stdio},
        time::{Duration, Instant},
    };

    fn output_with_timeout(command: &mut Command) -> Output {
        let mut child = command
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if child.try_wait().unwrap().is_some() {
                return child.wait_with_output().unwrap();
            }
            if Instant::now() >= deadline {
                child.kill().unwrap();
                let output = child.wait_with_output().unwrap();
                panic!(
                    "fixture timed out: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    let harness = TestHarness::get();
    for (fixture, expected_stdout, expected_message) in [
        ("pool_callback", "before worker\n", "worker failure"),
        ("worker_joined", "before worker\n", "worker failure"),
        ("worker_unjoined", "before worker\n", "worker failure"),
        ("worker_after_return", "before worker\n", "worker failure"),
        ("worker_computation", "before worker\n", "worker failure"),
        ("entry_locked", "before entry failure\n", "entry failure"),
        ("entry_sleeping", "before entry failure\n", "entry failure"),
    ] {
        let source = format!("tests/debug_fixtures/fatal_{fixture}.cs");
        let dll = harness.ensure_dll(Path::new(&source));
        let clr = output_with_timeout(&mut clr_command(&dll));
        let vm = output_with_timeout(&mut harness.cli_command(&dll));
        assert_eq!(
            clr.status.signal(),
            Some(6),
            "CLR {fixture}: {:?}",
            clr.status
        );
        assert_eq!(
            vm.status.code(),
            Some(1),
            "VM {fixture}: {}",
            String::from_utf8_lossy(&vm.stderr)
        );
        assert_eq!(vm.stdout, clr.stdout, "{fixture} stdout");
        assert_eq!(
            vm.stdout,
            expected_stdout.as_bytes(),
            "{fixture} continued after throw"
        );
        let clr_stderr = String::from_utf8_lossy(&clr.stderr);
        assert!(
            clr_stderr.contains("System.InvalidOperationException")
                && clr_stderr.contains(expected_message),
            "CLR {fixture}: {clr_stderr}"
        );
        let stderr = String::from_utf8_lossy(&vm.stderr);
        assert!(
            stderr.contains("System.InvalidOperationException")
                && stderr.contains(expected_message),
            "VM {fixture}: {stderr}"
        );
    }
}

diff_test!(
    statics_cctor_filter_matches_dotnet,
    "tests/fixtures/statics/cctor_filter_42.cs"
);
diff_test!(
    statics_cctor_filter_newobj_matches_dotnet,
    "tests/fixtures/statics/cctor_filter_newobj_42.cs"
);
diff_test!(
    statics_cctor_filter_call_matches_dotnet,
    "tests/fixtures/statics/cctor_filter_call_42.cs"
);
diff_test!(
    statics_cctor_filter_delegate_matches_dotnet,
    "tests/fixtures/statics/cctor_filter_delegate_42.cs"
);
diff_test!(
    statics_cctor_filter_delegate_multicast_matches_dotnet,
    "tests/fixtures/statics/cctor_filter_delegate_multicast_42.cs"
);
diff_test!(
    statics_cctor_filter_reflection_matches_dotnet,
    "tests/fixtures/statics/cctor_filter_reflection_42.cs"
);
diff_test!(
    statics_cctor_filter_run_class_constructor_matches_dotnet,
    "tests/fixtures/statics/cctor_filter_run_class_constructor_42.cs"
);
diff_test!(
    statics_cctor_run_class_constructor_matches_dotnet,
    "tests/fixtures/statics/cctor_run_class_constructor_42.cs"
);
diff_test!(
    statics_cctor_generic_handle_matches_dotnet,
    "tests/fixtures/statics/cctor_generic_handle_42.cs"
);
diff_test!(
    statics_cctor_field_operations_matches_dotnet,
    "tests/fixtures/statics/cctor_field_operations_42.cs"
);
diff_test!(
    statics_cctor_failure_matches_dotnet,
    "tests/fixtures/statics/cctor_failure_42.cs"
);
diff_test!(
    statics_circular_init_matches_dotnet,
    "tests/fixtures/statics/circular_init_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
#[test]
fn statics_circular_init_mt_matches_dotnet() {
    use crate::integration_tests_impl::harness::TestHarness;
    use std::{path::Path, time::Duration};

    let harness = TestHarness::get();
    let fixture = harness.ensure_dll(Path::new("tests/fixtures/statics/circular_init_mt_42.cs"));
    let launcher = harness
        .build(Path::new(
            "tests/debug_fixtures/circular_init_mt_clr_driver.cs",
        ))
        .expect("build CLR circular-initialization driver");

    // Invoke both entry points in one CLR process so their type initialization state is shared,
    // matching the VM's two-entry multi-arena control.
    let (clr, timed_out) =
        output_with_deadline(clr_command(&launcher).arg(&fixture), Duration::from_secs(5));
    assert!(
        !timed_out,
        "CLR cross-thread type initialization timed out; stdout: {}, stderr: {}",
        String::from_utf8_lossy(&clr.stdout),
        String::from_utf8_lossy(&clr.stderr)
    );
    assert_eq!(
        clr.status.code(),
        Some(42),
        "CLR stderr: {}",
        String::from_utf8_lossy(&clr.stderr)
    );
    assert_eq!(clr.stdout, b"42,42\n");

    harness.run_multi_arena_fixture(
        &fixture,
        2,
        42,
        crate::integration_tests_impl::harness::get_test_timeout(60),
        "statics_circular_init_mt_matches_dotnet",
    );
}
#[cfg(feature = "multithreading")]
diff_test!(
    statics_cctor_wait_success_matches_dotnet,
    "tests/fixtures/statics/cctor_wait_success_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    statics_cctor_wait_failure_matches_dotnet,
    "tests/fixtures/statics/cctor_wait_failure_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    statics_cctor_wait_triggers_success_matches_dotnet,
    "tests/fixtures/statics/cctor_wait_triggers_success_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    statics_cctor_wait_triggers_failure_matches_dotnet,
    "tests/fixtures/statics/cctor_wait_triggers_failure_42.cs"
);
diff_test!(
    statics_cctor_recursive_triggers_matches_dotnet,
    "tests/fixtures/statics/cctor_recursive_triggers_42.cs"
);
diff_test!(
    statics_cctor_success_triggers_matches_dotnet,
    "tests/fixtures/statics/cctor_success_triggers_42.cs"
);
diff_test!(
    statics_cctor_generic_method_call_matches_dotnet,
    "tests/fixtures/statics/cctor_generic_method_call_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    reflection_invoke_argument_race_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_argument_race_42.cs"
);
diff_test!(
    reflection_invoke_reference_byref_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_reference_byref_42.cs"
);
diff_test!(
    reflection_invoke_fallback_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_fallback_42.cs"
);
diff_test!(
    reflection_invoke_values_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_values_42.cs"
);
diff_test!(
    reflection_invoke_byref_like_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_byref_like_42.cs"
);
diff_test!(
    reflection_invoke_target_validation_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_target_validation_42.cs"
);
diff_test!(
    reflection_invoke_argument_count_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_argument_count_42.cs"
);
diff_test!(
    reflection_invoke_argument_types_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_argument_types_42.cs"
);
diff_test!(
    delegates_multicast_values_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_values_42.cs"
);
diff_test!(
    delegates_invocation_list_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_invocation_list_42.cs"
);
diff_test!(
    delegates_dynamic_invoke_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_dynamic_invoke_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    delegates_multicast_contended_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_contended_42.cs"
);
diff_test!(
    delegates_multicast_unmanaged_ref_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_unmanaged_ref_42.cs"
);
diff_test!(
    delegates_multicast_typed_reference_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_typed_reference_42.cs"
);
diff_test!(
    delegates_multicast_byref_return_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_byref_return_42.cs"
);
diff_test!(
    delegates_multicast_ref_struct_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_ref_struct_42.cs"
);
diff_test!(
    delegates_multicast_span_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_span_42.cs"
);
diff_test!(
    delegates_multicast_pointer_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_pointer_42.cs"
);
diff_test!(
    reflection_invoke_constructors_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_constructors_42.cs"
);
diff_test!(
    reflection_invoke_wrapping_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_wrapping_42.cs"
);
diff_test!(
    reflection_invoke_results_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_results_42.cs"
);
diff_test!(
    reflection_invoke_intrinsic_value_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_intrinsic_value_42.cs"
);
diff_test!(
    reflection_invoke_byref_gc_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_byref_gc_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    reflection_invoke_byref_foreign_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_byref_foreign_42.cs"
);
diff_test!(
    reflection_invoke_collect_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_collect_42.cs"
);
diff_test!(
    fields_enum_frame_homes_42_matches_dotnet,
    "tests/fixtures/fields/enum_frame_homes_42.cs"
);
diff_test!(
    delegates_multicast_static_ref_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_static_ref_42.cs"
);
diff_test!(
    delegates_multicast_many_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_many_42.cs"
);
diff_test!(
    delegates_multicast_scalar_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_scalar_42.cs"
);
diff_test!(
    delegates_multicast_aggregate_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_aggregate_42.cs"
);
diff_test!(
    delegates_multicast_nested_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_nested_42.cs"
);
diff_test!(
    delegates_multicast_reflection_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_reflection_42.cs"
);
diff_test!(
    delegates_multicast_finalizers_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_finalizers_42.cs"
);
diff_test!(
    delegates_multicast_filters_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_filters_42.cs"
);
diff_test!(
    delegates_multicast_static_ref_filters_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_static_ref_filters_42.cs"
);
diff_test!(
    delegates_multicast_refs_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_refs_42.cs"
);
diff_test!(
    delegates_multicast_ref_cctor_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_ref_cctor_42.cs"
);
diff_test!(
    delegates_multicast_cctor_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_cctor_42.cs"
);
diff_test!(
    delegates_multicast_static_ref_cctor_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_static_ref_cctor_42.cs"
);
diff_test!(
    delegates_multicast_gc_collect_42_matches_dotnet,
    "tests/fixtures/delegates/delegate_multicast_gc_collect_42.cs"
);
diff_test!(
    strings_substring_chunks_42_matches_dotnet,
    "tests/fixtures/strings/substring_chunks_42.cs"
);
diff_test!(
    strings_substring_fallback_42_matches_dotnet,
    "tests/fixtures/strings/substring_fallback_42.cs"
);
diff_test!(
    strings_ctor_char_array_range_42_matches_dotnet,
    "tests/fixtures/strings/ctor_char_array_range_42.cs"
);
diff_test!(
    expressions_expression_compile_42_matches_dotnet,
    "tests/fixtures/expressions/expression_compile_42.cs"
);
diff_test!(
    arithmetic_arithmetic_operations_42_matches_dotnet,
    "tests/fixtures/arithmetic/arithmetic_operations_42.cs"
);
diff_test!(
    arithmetic_math_extern_42_matches_dotnet,
    "tests/fixtures/arithmetic/math_extern_42.cs"
);
diff_test!(
    arrays_array_fill_42_matches_dotnet,
    "tests/fixtures/arrays/array_fill_42.cs"
);
diff_test!(
    exceptions_exception_batch_42_matches_dotnet,
    "tests/fixtures/exceptions/exception_batch_42.cs"
);
diff_test!(
    exceptions_nested_exceptions_42_matches_dotnet,
    "tests/fixtures/exceptions/nested_exceptions_42.cs"
);

diff_test!(
    exceptions_stack_trace_no_params_matches_dotnet,
    "tests/fixtures/exceptions/stack_trace_no_params_42.cs"
);

diff_test!(
    exceptions_stack_trace_params_matches_dotnet,
    "tests/fixtures/exceptions/stack_trace_params_42.cs"
);

diff_test!(
    exceptions_stack_trace_generic_matches_dotnet,
    "tests/fixtures/exceptions/stack_trace_generic_42.cs"
);
diff_test!(
    memory_nullable_boxing_42_matches_dotnet,
    "tests/fixtures/memory/nullable_boxing_42.cs"
);
diff_test!(
    threading_interlocked_42_matches_dotnet,
    "tests/fixtures/threading/interlocked_42.cs"
);
diff_test!(
    threading_interlocked_native_memory_42_matches_dotnet,
    "tests/fixtures/threading/interlocked_native_memory_42.cs"
);
diff_test!(
    threading_volatile_intrinsics_42_matches_dotnet,
    "tests/fixtures/threading/volatile_intrinsics_42.cs"
);
diff_test_exit_code!(
    gc_collect_negative_count_smoke_42_matches_dotnet_exit_code,
    "tests/fixtures/exceptions/gc_collect_negative_count_smoke_42.cs",
    42
);

diff_test_exit_code!(
    nested_filter_42_matches_dotnet,
    "tests/fixtures/exceptions/nested_filter_42.cs",
    42
);

diff_test!(
    nested_filter_catches_matches_dotnet,
    "tests/fixtures/exceptions/nested_filter_catches_42.cs"
);

diff_test!(
    nested_filter_throws_matches_dotnet,
    "tests/fixtures/exceptions/nested_filter_throws_42.cs"
);

diff_test!(
    nested_filter_depth_matches_dotnet,
    "tests/fixtures/exceptions/nested_filter_depth_42.cs"
);

diff_test!(
    nested_filter_byref_matches_dotnet,
    "tests/fixtures/exceptions/nested_filter_byref_42.cs"
);

diff_test!(
    nested_filter_rethrow_matches_dotnet,
    "tests/fixtures/exceptions/nested_filter_rethrow_42.cs"
);

diff_test_exit_code!(
    exceptions_exception_filter_7_matches_dotnet,
    "tests/fixtures/exceptions/exception_filter_7.cs",
    7
);

diff_test_exit_code!(
    exceptions_filter_throws_keeps_original_matches_dotnet,
    "tests/fixtures/exceptions/filter_throws_keeps_original_42.cs",
    42
);

#[cfg(feature = "multithreading")]
diff_test!(
    array_type_members_mt_matches_dotnet,
    "tests/fixtures/threading/array_type_members_mt_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    canonical_type_objects_42_matches_dotnet,
    "tests/fixtures/threading/canonical_type_objects_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    canonical_member_objects_42_matches_dotnet,
    "tests/fixtures/threading/canonical_member_objects_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    string_interning_mt_42_matches_dotnet,
    "tests/fixtures/threading/string_interning_mt_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    canonical_token_mt_42_matches_dotnet,
    "tests/fixtures/threading/canonical_token_mt_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    canonical_assembly_mt_42_matches_dotnet,
    "tests/fixtures/threading/canonical_assembly_mt_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    canonical_strings_mt_42_matches_dotnet,
    "tests/fixtures/threading/canonical_strings_mt_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    canonical_reflection_mt_42_matches_dotnet,
    "tests/fixtures/threading/canonical_reflection_mt_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    canonical_field_access_mt_42_matches_dotnet,
    "tests/fixtures/threading/canonical_field_access_mt_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    canonical_join_race_mt_42_matches_dotnet,
    "tests/fixtures/threading/canonical_join_race_mt_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    threading_monitor_contended_lock_42_matches_dotnet,
    "tests/fixtures/threading/monitor_contended_lock_42.cs"
);

diff_test!(
    threading_synchronized_entry_single_42_matches_dotnet,
    "tests/fixtures/threading/synchronized_entry_single_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    threading_synchronized_method_42_matches_dotnet,
    "tests/fixtures/threading/synchronized_method_42.cs"
);

diff_test!(
    threading_synchronized_value_type_42_matches_dotnet,
    "tests/fixtures/threading/synchronized_value_type_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    threading_monitor_fresh_object_race_42_matches_dotnet,
    "tests/fixtures/threading/monitor_fresh_object_race_42.cs"
);

diff_test!(
    threading_monitor_byref_origins_42_matches_dotnet,
    "tests/fixtures/threading/monitor_byref_origins_42.cs"
);

diff_test!(
    threading_monitor_argument_validation_matches_dotnet,
    "tests/fixtures/threading/monitor_argument_validation_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    threading_foreground_worker_42_matches_dotnet,
    "tests/fixtures/threading/foreground_worker_42.cs"
);

diff_test!(
    weak_reference_liveness_matches_dotnet,
    "tests/fixtures/gc/weak_reference_liveness_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    retired_arena_cycles_matches_dotnet,
    "tests/fixtures/gc/retired_arena_cycles_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    retired_arena_static_matches_dotnet,
    "tests/debug_fixtures/retired_arena_static_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    retired_finalizer_matches_dotnet,
    "tests/debug_fixtures/retired_finalizer_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    retired_finalizer_monitor_matches_dotnet,
    "tests/debug_fixtures/retired_finalizer_monitor_42.cs"
);
diff_test!(
    finalizer_thread_identity_matches_dotnet,
    "tests/debug_fixtures/finalizer_thread_identity_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    finalizer_thread_blocking_matches_dotnet,
    "tests/debug_fixtures/finalizer_thread_blocking_42.cs"
);
diff_test!(
    finalizer_thread_static_identity_matches_dotnet,
    "tests/fixtures/gc/finalizer_thread_static_identity_42.cs"
);
diff_test!(
    finalizer_monitor_wrong_owner_matches_dotnet,
    "tests/fixtures/gc/finalizer_monitor_wrong_owner_42.cs"
);
diff_test!(
    finalizer_lock_deferral_matches_dotnet,
    "tests/fixtures/gc/finalizer_lock_deferral_42.cs"
);
diff_test!(
    finalizer_cctor_deferral_matches_dotnet,
    "tests/fixtures/gc/finalizer_cctor_deferral_42.cs"
);
diff_test!(
    finalizer_collect_matches_dotnet,
    "tests/fixtures/gc/finalizer_collect_42.cs"
);

diff_test_exit_code!(
    finalizer_after_entrypoint_matches_dotnet,
    "tests/fixtures/gc/finalizer_after_entrypoint_0.cs",
    0
);
diff_test!(
    finalizer_self_wait_matches_dotnet,
    "tests/fixtures/gc/finalizer_self_wait_42.cs"
);
diff_test!(
    finalizer_cctor_self_wait_matches_dotnet,
    "tests/fixtures/gc/finalizer_cctor_self_wait_42.cs"
);

diff_test!(
    finalizer_allocation_matches_dotnet,
    "tests/fixtures/gc/finalizer_allocation_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    retired_finalizer_collect_matches_dotnet,
    "tests/debug_fixtures/retired_finalizer_collect_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    global_finalizer_wait_matches_dotnet,
    "tests/debug_fixtures/global_finalizer_wait_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    live_finalizer_wait_matches_dotnet,
    "tests/debug_fixtures/live_finalizer_wait_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    foreground_finalizer_wait_matches_dotnet,
    "tests/debug_fixtures/foreground_finalizer_wait_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    thread_finalization_matches_dotnet,
    "tests/debug_fixtures/thread_finalization_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    thread_retired_creator_finalization_matches_dotnet,
    "tests/debug_fixtures/thread_retired_creator_finalization_42.cs"
);

diff_test!(
    exceptions_handlers_inside_handlers_matches_dotnet,
    "tests/fixtures/exceptions/handlers_inside_handlers_42.cs"
);
diff_test!(
    exceptions_handler_entry_operands_matches_dotnet,
    "tests/fixtures/exceptions/handler_entry_operands_42.cs"
);
diff_test!(
    exceptions_filter_throws_inside_finally_matches_dotnet,
    "tests/fixtures/exceptions/filter_throws_inside_finally_42.cs"
);
diff_test!(
    exceptions_filter_inside_finally_matches_dotnet,
    "tests/fixtures/exceptions/filter_inside_finally_42.cs"
);
diff_test!(
    exceptions_invoke_initializer_failure_matches_dotnet,
    "tests/fixtures/exceptions/invoke_initializer_failure_42.cs"
);
diff_test!(
    exceptions_nested_finally_replacement_matches_dotnet,
    "tests/fixtures/exceptions/nested_finally_42.cs"
);

// C# has no fault clause. Generate the IL so the same cases run on the CLR and VM.
#[cfg(not(feature = "fuzzing"))]
#[test]
fn exceptions_fault_inside_finally_matches_dotnet() {
    use crate::integration_tests_impl::harness::TestHarness;
    use dotnetdll::prelude::*;
    use std::{fs, path::Path};

    let harness = TestHarness::get();
    let reference =
        harness.ensure_dll(Path::new("tests/fixtures/exceptions/exception_batch_42.cs"));
    let runtime_config = fs::read(reference.with_extension("runtimeconfig.json"))
        .expect("read fixture runtime configuration");
    let dir = std::env::temp_dir().join(format!("dotnet-rs-fault-fixture-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("create fixture directory");

    for pending in [false, true] {
        let name = if pending {
            "fault_pending"
        } else {
            "fault_normal"
        };
        let mut resolution = Resolution::new(Module::new(format!("{name}.dll")));
        resolution.assembly = Some(Assembly::new(name));
        let core = resolution.push_assembly_reference(ExternalAssemblyReference::new("mscorlib"));
        let object = resolution.push_type_reference(ExternalTypeReference::new(
            Some("System".into()),
            "Object",
            ResolutionScope::Assembly(core),
        ));
        let exception = resolution.push_type_reference(ExternalTypeReference::new(
            Some("System".into()),
            "Exception",
            ResolutionScope::Assembly(core),
        ));
        let exception_type: MethodType = BaseType::class(exception).into();
        let ctor = resolution.push_method_reference(ExternalMethodReference {
            parent: MethodReferenceParent::Type(exception_type.clone()),
            name: ".ctor".into(),
            signature: ManagedMethod::instance(ReturnType::VOID, vec![]),
            attributes: vec![],
        });
        let program = resolution.push_type_definition(TypeDefinition::new(None, "Program"));
        resolution[program].set_extends(object);

        let (
            mut instructions,
            outer_try,
            outer_finally,
            inner_try,
            inner_fault,
            inner_catch,
            outer_end,
            outer_catch,
            done,
        ) = asm! {
            LoadConstantInt32 0;
            StoreLocal 0;
            +outer_try NoOperation;
            NoOperation;
            +outer_finally NoOperation;
            +inner_try NewObject UserMethod::Reference(ctor);
            Throw;
            +inner_fault LoadConstantInt32 40;
            StoreLocal 0;
            EndFinally;
            +inner_catch Pop;
            Leave outer_end;
            +outer_end LoadLocal 0;
            LoadConstantInt32 1;
            Add;
            StoreLocal 0;
            EndFinally;
            +outer_catch Pop;
            LoadLocal 0;
            LoadConstantInt32 1;
            Add;
            StoreLocal 0;
            Leave done;
            +done LoadLocal 0;
            Return;
        };
        if pending {
            instructions[outer_try] = Instruction::NewObject(UserMethod::Reference(ctor));
            instructions[outer_try + 1] = Instruction::Throw;
        } else {
            instructions[outer_try] = Instruction::Leave(done);
            instructions[outer_try + 1] = Instruction::Leave(done);
        }
        let clauses = vec![
            body::Exception {
                kind: body::ExceptionKind::Fault,
                try_offset: inner_try,
                try_length: inner_fault - inner_try,
                handler_offset: inner_fault,
                handler_length: inner_catch - inner_fault,
            },
            body::Exception {
                kind: body::ExceptionKind::TypedException(exception_type.clone()),
                try_offset: inner_try,
                try_length: inner_catch - inner_try,
                handler_offset: inner_catch,
                handler_length: outer_end - inner_catch,
            },
            body::Exception {
                kind: body::ExceptionKind::Finally,
                try_offset: outer_try,
                try_length: outer_finally - outer_try,
                handler_offset: outer_finally,
                handler_length: outer_catch - outer_finally,
            },
            body::Exception {
                kind: body::ExceptionKind::TypedException(exception_type),
                try_offset: outer_try,
                try_length: outer_catch - outer_try,
                handler_offset: outer_catch,
                handler_length: done - outer_catch,
            },
        ];
        let main = resolution.push_method(
            program,
            Method::new(
                Accessibility::Public,
                ManagedMethod::static_member(
                    ReturnType::value(MethodType::Base(Box::new(BaseType::Int32))),
                    vec![],
                ),
                "Main",
                Some(body::Method {
                    data_sections: vec![body::DataSection::ExceptionHandlers(clauses)],
                    ..body::Method::with_locals(
                        vec![LocalVariable::new(MethodType::Base(Box::new(
                            BaseType::Int32,
                        )))],
                        instructions,
                    )
                }),
            ),
        );
        resolution.set_entry_point(main);
        let bytes = resolution
            .write(WriteOptions {
                is_32_bit: false,
                is_executable: true,
            })
            .expect("write fault fixture");
        let dll = dir.join(format!("{name}.dll"));
        fs::write(&dll, bytes).expect("write fault fixture");
        fs::write(dll.with_extension("runtimeconfig.json"), &runtime_config)
            .expect("write runtime configuration");
        let clr = fixture_output(&mut clr_command(&dll), "CLR");
        let expected = if pending { 42 } else { 41 };
        assert_eq!(
            clr.status.code(),
            Some(expected),
            "CLR {name}: {}",
            String::from_utf8_lossy(&clr.stderr)
        );
        let (vm_exit, vm_stdout) = harness.run_cli(&dll);
        assert_eq!(vm_exit, expected as u8, "VM {name} exit code");
        assert_eq!(vm_stdout.as_bytes(), clr.stdout, "{name} stdout");
    }
    fs::remove_dir_all(dir).expect("remove fixture directory");
}

diff_test!(
    threading_sleep_yield_42_matches_dotnet,
    "tests/fixtures/threading/thread_sleep_yield_42.cs"
);
diff_test!(
    threading_current_identity_42_matches_dotnet,
    "tests/fixtures/threading/thread_current_identity_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    threading_identity_start_42_matches_dotnet,
    "tests/fixtures/threading/thread_identity_start_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    threading_cross_start_42_matches_dotnet,
    "tests/fixtures/threading/thread_cross_start_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    threading_retired_creator_42_matches_dotnet,
    "tests/fixtures/threading/thread_retired_creator_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    threading_sleep_gc_42_matches_dotnet,
    "tests/fixtures/threading/thread_sleep_gc_42.cs"
);

diff_test!(
    threading_background_current_42_matches_dotnet,
    "tests/fixtures/threading/thread_background_current_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    threading_background_42_matches_dotnet,
    "tests/fixtures/threading/thread_background_42.cs"
);

diff_test!(
    monitor_static_flags_single_matches_dotnet,
    "tests/fixtures/threading/monitor_static_flags_single_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    monitor_static_flags_contended_matches_dotnet,
    "tests/fixtures/threading/monitor_static_flags_42.cs"
);

diff_test!(
    threading_monitor_wait_single_matches_dotnet,
    "tests/fixtures/threading/monitor_wait_single_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    threading_monitor_wait_threads_matches_dotnet,
    "tests/fixtures/threading/monitor_wait_threads_42.cs"
);

diff_test!(
    delegate_sleep_42_matches_dotnet,
    "tests/fixtures/threading/delegate_sleep_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    delegate_monitor_enter_42_matches_dotnet,
    "tests/fixtures/threading/delegate_monitor_enter_42.cs"
);
diff_test!(
    delegate_substring_chunks_42_matches_dotnet,
    "tests/fixtures/strings/delegate_substring_chunks_42.cs"
);

#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    async_pool_asynclocal_task_run_matches_dotnet,
    "tests/fixtures/async/async_pool_asynclocal_task_run_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    async_pool_asynclocal_yield_matches_dotnet,
    "tests/fixtures/async/async_pool_asynclocal_yield_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    threading_pool_asynclocal_isolation_matches_dotnet,
    "tests/fixtures/threading/threading_pool_asynclocal_isolation_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    threading_pool_asynclocal_safe_matches_dotnet,
    "tests/fixtures/threading/threading_pool_asynclocal_safe_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    threading_pool_asynclocal_unsafe_matches_dotnet,
    "tests/fixtures/threading/threading_pool_asynclocal_unsafe_42.cs"
);

diff_test!(
    threading_event_basic_matches_dotnet,
    "tests/fixtures/threading/event_basic_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    threading_event_workers_matches_dotnet,
    "tests/fixtures/threading/event_workers_42.cs"
);
diff_test!(
    threading_wait_handles_matches_dotnet,
    "tests/fixtures/threading/wait_handles_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    threading_wait_handles_workers_matches_dotnet,
    "tests/fixtures/threading/wait_handles_workers_42.cs"
);

#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    async_task_delay_elapsed_matches_dotnet,
    "tests/fixtures/async/async_task_delay_elapsed_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    async_task_delay_cancel_after_matches_dotnet,
    "tests/fixtures/async/async_task_delay_cancel_after_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    async_task_when_any_timeout_matches_dotnet,
    "tests/fixtures/async/async_task_when_any_timeout_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    threading_timer_callback_pool_thread_matches_dotnet,
    "tests/fixtures/threading/threading_timer_callback_pool_thread_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    threading_timer_idle_background_exit_matches_dotnet,
    "tests/fixtures/threading/threading_timer_idle_background_exit_42.cs"
);

// The VM can construct a Transient pointer from an eval-stack struct, but the CLR rejects
// this candidate before Monitor receives it. Reflection.Emit supplies the handwritten IL.
#[cfg(not(feature = "fuzzing"))]
#[test]
fn monitor_transient_stack_value_il_is_rejected_by_clr() {
    use crate::integration_tests_impl::harness::TestHarness;
    let dll = TestHarness::get().ensure_dll(std::path::Path::new(
        "tests/debug_fixtures/monitor_transient_il_42.cs",
    ));
    let output = fixture_output(&mut clr_command(dll), "CLR");
    assert_eq!(output.status.code(), Some(42));
    assert_eq!(output.stdout, b"rejected\n");
}

diff_test!(
    jagged_interface_cast_matches_dotnet,
    "tests/fixtures/arrays/jagged_interface_cast_42.cs"
);

diff_test!(
    enum_type_reflection_matches_dotnet,
    "tests/fixtures/enums/enum_type_reflection_42.cs"
);

diff_test!(
    reflection_method_assembly_dispatch_matches_dotnet,
    "tests/fixtures/reflection/method_assembly_dispatch_42.cs"
);

diff_test!(
    reflection_constructor_binder_matches_dotnet,
    "tests/fixtures/reflection/constructor_binder_42.cs"
);

diff_test!(
    reflection_typeinfo_identity_matches_dotnet,
    "tests/fixtures/reflection/typeinfo_identity_42.cs"
);

diff_test!(
    reflection_type_delegator_matches_dotnet,
    "tests/fixtures/reflection/type_delegator_42.cs"
);

diff_test!(
    type_names_match_dotnet,
    "tests/fixtures/reflection/type_names_42.cs"
);

diff_test!(
    reflection_events_matches_dotnet,
    "tests/fixtures/reflection/events_42.cs"
);

#[cfg(not(feature = "fuzzing"))]
#[test]
fn reflection_event_raise_matches_dotnet() {
    use crate::integration_tests_impl::harness::TestHarness;
    use std::{path::PathBuf, process::Command};

    let project = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/reflection/event_raise/EventRaise.vbproj");
    let output = std::env::temp_dir().join(format!("dotnet-rs-event-raise-{}", std::process::id()));
    std::fs::create_dir_all(&output).expect("create event fixture directory");
    let intermediate = output.join("obj");
    let build = Command::new("dotnet")
        .arg("build")
        .arg(project)
        .arg("-o")
        .arg(&output)
        .arg(format!(
            "-p:BaseIntermediateOutputPath={}/",
            intermediate.display()
        ))
        .arg("--nologo")
        .output()
        .expect("build event raise fixture");
    assert!(
        build.status.success(),
        "{}",
        String::from_utf8_lossy(&build.stdout)
    );
    let dll = output.join("EventRaise.dll");
    let clr = fixture_output(&mut clr_command(&dll), "CLR");
    let vm = fixture_output(&mut TestHarness::get().cli_command(&dll), "VM");
    assert_eq!(
        clr.status.code(),
        Some(42),
        "{}",
        String::from_utf8_lossy(&clr.stderr)
    );
    assert_eq!(
        vm.status.code(),
        clr.status.code(),
        "{}",
        String::from_utf8_lossy(&vm.stderr)
    );
    assert_eq!(vm.stdout, clr.stdout);
    std::fs::remove_dir_all(output).expect("remove event fixture directory");
}

#[cfg(feature = "multithreading")]
diff_test!(
    reflection_events_threads_matches_dotnet,
    "tests/fixtures/reflection/events_threads_42.cs"
);

diff_test!(
    reflection_type_member_queries_42_matches_dotnet,
    "tests/fixtures/reflection/type_member_queries_42.cs"
);

diff_test!(
    reflection_type_guid_shapes_match_dotnet,
    "tests/fixtures/reflection/type_guid_shapes_42.cs"
);

diff_test!(
    reflection_interface_guids_match_dotnet,
    "tests/fixtures/reflection/interface_guids_42.cs"
);

diff_test!(
    reflection_method_flags_42_matches_dotnet,
    "tests/fixtures/reflection/method_flags_42.cs"
);

diff_test!(
    reflection_inherited_member_contract_matches_dotnet,
    "tests/fixtures/reflection/inherited_member_contract_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    reflection_custom_attribute_threads_matches_dotnet,
    "tests/fixtures/reflection/custom_attribute_threads_42.cs"
);

diff_test!(
    array_set_value_boxed_matches_dotnet,
    "tests/fixtures/arrays/set_value_boxed_42.cs"
);

diff_test!(
    reflection_custom_attribute_data_matches_dotnet,
    "tests/fixtures/reflection/custom_attribute_data_42.cs"
);

diff_test!(
    reflection_custom_attribute_pseudo_matches_dotnet,
    "tests/fixtures/reflection/custom_attribute_pseudo_42.cs"
);

diff_test!(
    reflection_custom_attribute_types_matches_dotnet,
    "tests/fixtures/reflection/custom_attribute_types_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    reflection_custom_attribute_types_threads_matches_dotnet,
    "tests/fixtures/reflection/custom_attribute_types_threads_42.cs"
);

diff_test!(
    reflection_method_body_matches_dotnet,
    "tests/fixtures/reflection/method_body_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    reflection_method_body_threads_matches_dotnet,
    "tests/fixtures/reflection/method_body_threads_42.cs"
);

diff_test!(
    reflection_return_parameter_attributes_match_dotnet,
    "tests/fixtures/reflection/return_parameter_attributes_42.cs"
);

diff_test!(
    reflection_invoke_member_42_matches_dotnet,
    "tests/fixtures/reflection/invoke_member_42.cs"
);

diff_test!(
    generics_enum_equality_comparer_42_matches_dotnet,
    "tests/fixtures/generics/enum_equality_comparer_42.cs"
);

diff_test!(
    is_byref_like_matches_dotnet,
    "tests/fixtures/reflection/is_byref_like_42.cs"
);

diff_test!(
    dynamic_method_gc_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_gc_42.cs"
);

diff_test!(
    dynamic_method_stack_trace_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_stack_trace_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    dynamic_method_concurrent_matches_dotnet,
    "tests/fixtures/threading/dynamic_method_concurrent_42.cs"
);

diff_test!(
    dynamic_method_reflection_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_reflection_42.cs"
);

diff_test!(
    dynamic_method_generic_type_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_generic_type_42.cs"
);

diff_test!(
    dynamic_method_generic_method_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_generic_method_42.cs"
);

diff_test!(
    dynamic_method_nested_type_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_nested_type_42.cs"
);

diff_test!(
    dynamic_method_byref_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_byref_42.cs"
);

diff_test!(
    dynamic_method_generic_members_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_generic_members_42.cs"
);

diff_test!(
    dynamic_method_byref_return_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_byref_return_42.cs"
);

diff_test!(
    dynamic_method_array_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_array_42.cs"
);

diff_test!(
    dynamic_method_branch_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_branch_42.cs"
);

diff_test!(
    dynamic_method_short_branch_range_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_short_branch_range_42.cs"
);

diff_test!(
    dynamic_method_calli_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_calli_42.cs"
);

diff_test!(
    dynamic_method_catch_finally_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_catch_finally_42.cs"
);

diff_test!(
    dynamic_method_constrained_tail_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_constrained_tail_42.cs"
);

diff_test!(
    dynamic_method_emitcall_vararg_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_emitcall_vararg_42.cs"
);
diff_test!(
    dynamic_method_explicit_this_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_explicit_this_42.cs"
);

diff_test!(
    dynamic_method_fault_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_fault_42.cs"
);

diff_test!(
    dynamic_method_field_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_field_42.cs"
);

diff_test!(
    dynamic_method_filter_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_filter_42.cs"
);

diff_test!(
    dynamic_method_iloffset_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_iloffset_42.cs"
);

diff_test!(
    dynamic_method_maxstack_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_maxstack_42.cs"
);

diff_test!(
    dynamic_method_pinned_local_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_pinned_local_42.cs"
);

diff_test!(
    dynamic_method_pinned_signature_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_pinned_signature_42.cs"
);

diff_test!(
    dynamic_method_signature_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_signature_42.cs"
);

diff_test!(
    dynamic_method_signature_edge_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_signature_edge_42.cs"
);

diff_test!(
    dynamic_method_signature_helpers_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_signature_helpers_42.cs"
);

diff_test!(
    dynamic_method_signature_middle_sentinel_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_signature_middle_sentinel_42.cs"
);

diff_test!(
    dynamic_method_signature_reference_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_signature_reference_42.cs"
);

diff_test!(
    dynamic_method_static_constrained_tail_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_static_constrained_tail_42.cs"
);

diff_test!(
    dynamic_method_switch_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_switch_42.cs"
);

#[cfg(target_os = "linux")]
diff_test!(
    dynamic_method_unmanaged_calli_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_unmanaged_calli_42.cs"
);

diff_test!(
    dynamic_method_validation_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_validation_42.cs"
);

diff_test!(
    dynamic_method_vararg_calli_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_vararg_calli_42.cs"
);

diff_test!(
    reflection_byref_return_matches_dotnet,
    "tests/fixtures/reflection/invoke_byref_return_42.cs"
);

diff_test!(
    reflection_invoke_byref_exception_matches_dotnet,
    "tests/fixtures/reflection/invoke_byref_exception_42.cs"
);
diff_test!(
    reflection_invoke_nullable_matches_dotnet,
    "tests/fixtures/reflection/invoke_nullable_42.cs"
);
diff_test!(
    reflection_invoke_byref_matches_dotnet,
    "tests/fixtures/reflection/invoke_byref_42.cs"
);
diff_test!(
    reflection_invoke_byref_writethrough_matches_dotnet,
    "tests/fixtures/reflection/invoke_byref_writethrough_42.cs"
);

diff_test!(
    reflection_invoke_array_binding_matches_dotnet,
    "tests/fixtures/reflection/invoke_array_binding_42.cs"
);

diff_test!(
    activator_create_instance_args_matches_dotnet,
    "tests/fixtures/reflection/activator_create_instance_args_42.cs"
);
diff_test!(
    get_constructor_types_matches_dotnet,
    "tests/fixtures/reflection/get_constructor_types_42.cs"
);
diff_test!(
    reflection_invoke_matches_dotnet,
    "tests/fixtures/reflection/reflection_invoke_42.cs"
);
diff_test!(
    reflection_custom_attr_matches_dotnet,
    "tests/fixtures/reflection/reflection_custom_attr_42.cs"
);
diff_test!(
    reflection_enum_values_underlying_linq_matches_dotnet,
    "tests/fixtures/reflection/reflection_enum_values_underlying_linq_42.cs"
);
diff_test!(
    reflection_field_getvalue_instance_matches_dotnet,
    "tests/fixtures/reflection/reflection_field_getvalue_instance_42.cs"
);
diff_test!(
    reflection_field_setvalue_instance_matches_dotnet,
    "tests/fixtures/reflection/reflection_field_setvalue_instance_42.cs"
);
diff_test!(
    reflection_getmember_matches_dotnet,
    "tests/fixtures/reflection/reflection_getmember_42.cs"
);
diff_test!(
    reflection_getmethod_byref_param_matches_dotnet,
    "tests/fixtures/reflection/reflection_getmethod_byref_param_42.cs"
);
diff_test!(
    reflection_getmethod_generic_arity_matches_dotnet,
    "tests/fixtures/reflection/reflection_getmethod_generic_arity_42.cs"
);
diff_test!(
    reflection_getruntime_method_object_matches_dotnet,
    "tests/fixtures/reflection/reflection_getruntime_method_object_42.cs"
);
diff_test!(
    reflection_index_wrappers_matches_dotnet,
    "tests/fixtures/reflection/reflection_index_wrappers_42.cs"
);
diff_test!(
    reflection_makearray_matches_dotnet,
    "tests/fixtures/reflection/reflection_makearray_42.cs"
);
diff_test!(
    reflection_makebyref_matches_dotnet,
    "tests/fixtures/reflection/reflection_makebyref_42.cs"
);
diff_test!(
    reflection_method_via_attr_matches_dotnet,
    "tests/fixtures/reflection/reflection_method_via_attr_42.cs"
);
diff_test!(
    reflection_queryable_first_method_identity_matches_dotnet,
    "tests/fixtures/reflection/reflection_queryable_first_method_identity_42.cs"
);
diff_test!(
    reflection_runtimehelpers_getuninitializedobject_matches_dotnet,
    "tests/fixtures/reflection/reflection_runtimehelpers_getuninitializedobject_42.cs"
);
diff_test!(
    reflection_smoke_matches_dotnet,
    "tests/fixtures/reflection/reflection_smoke_42.cs"
);

diff_test!(
    conditional_weak_table_matches_dotnet,
    "tests/fixtures/gc/conditional_weak_table_42.cs"
);

diff_test!(
    gc_resurrection_42_matches_dotnet,
    "tests/fixtures/gc/gc_resurrection_42.cs"
);
diff_test!(
    gc_resurrection_0_matches_dotnet,
    "tests/fixtures/gc/gc_resurrection_0.cs",
    0
);
diff_test!(
    weak_handle_matches_dotnet,
    "tests/fixtures/gc/weak_handle_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    cross_thread_handles_match_dotnet,
    "tests/fixtures/gc/cross_thread_handles_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    cross_thread_dependent_handles_match_dotnet,
    "tests/fixtures/gc/cross_thread_dependent_handles_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    cross_arena_resurrection_matches_dotnet,
    "tests/fixtures/gc/cross_arena_resurrection_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    finalizer_wait_producer_matches_dotnet,
    "tests/fixtures/gc/finalizer_wait_producer_42.cs"
);

diff_test!(
    conditional_weak_table_growth_matches_dotnet,
    "tests/fixtures/gc/conditional_weak_table_growth_42.cs"
);

diff_test!(
    pointer_slot_writes_match_dotnet,
    "tests/fixtures/pointers/pointer_slot_writes_42.cs"
);

diff_test!(
    pointer_static_fields_match_dotnet,
    "tests/fixtures/pointers/static_pointer_fields_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    threading_lock_contended_matches_dotnet,
    "tests/fixtures/threading/lock_contended_42.cs"
);

diff_test!(
    memory_span_copyto_overlap_42_matches_dotnet,
    "tests/fixtures/memory/span_copyto_overlap_42.cs"
);

diff_test!(
    unsafe_byref_negative_offset_42_matches_dotnet,
    "tests/fixtures/unsafe/byref_negative_offset_42.cs"
);

diff_test!(
    generic_callee_context_matches_dotnet,
    "tests/fixtures/generics/callee_gets_own_generic_context_42.cs"
);

diff_test!(
    generic_intrinsic_context_matches_dotnet,
    "tests/fixtures/generics/intrinsic_generic_context_42.cs"
);

diff_test!(
    generic_constrained_context_matches_dotnet,
    "tests/fixtures/generics/constrained_context_42.cs"
);

diff_test!(
    generic_resumed_intrinsic_context_matches_dotnet,
    "tests/fixtures/generics/resumed_intrinsic_context_42.cs"
);

diff_test!(
    reflection_static_fields_match_dotnet,
    "tests/fixtures/reflection/reflection_static_fields_42.cs"
);

#[cfg(feature = "multithreading")]
diff_test!(
    reflection_thread_static_match_dotnet,
    "tests/fixtures/reflection/reflection_thread_static_42.cs"
);

diff_test!(
    expression_byref_wide_matches_dotnet,
    "tests/fixtures/expressions/expression_byref_wide_42.cs"
);

diff_test!(
    dynamic_method_constructor_name_matches_dotnet,
    "tests/fixtures/reflection/dynamic_method_constructor_name_42.cs"
);

diff_test!(
    json_serializer_poco_matches_dotnet,
    "tests/fixtures/reflection/json_serializer_poco_42.cs"
);

diff_test!(
    object_array_delegate_shapes_match_dotnet,
    "tests/fixtures/expressions/object_array_delegate_shapes_42.cs"
);

#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    thread_static_gc_matches_dotnet,
    "tests/fixtures/threading/thread_static_gc_42.cs"
);
#[cfg(all(feature = "multithreading", not(feature = "fuzzing")))]
diff_test!(
    thread_local_lifetime_matches_dotnet,
    "tests/fixtures/threading/thread_local_lifetime_42.cs"
);
diff_test!(
    dependent_handle_matches_dotnet,
    "tests/fixtures/gc/dependent_handle_42.cs"
);
diff_test!(
    runtime_helpers_hash_code_matches_dotnet,
    "tests/fixtures/basic/runtime_helpers_hash_code_42.cs"
);
diff_test!(
    environment_variables_matches_dotnet,
    "tests/fixtures/basic/environment_variables_42.cs"
);
diff_test!(
    environment_exit_matches_dotnet,
    "tests/fixtures/basic/environment_exit_42.cs"
);
diff_test!(
    environment_exit_code_matches_dotnet,
    "tests/fixtures/basic/environment_exit_code_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    environment_exit_worker_matches_dotnet,
    "tests/fixtures/threading/environment_exit_worker_42.cs"
);
diff_test!(
    thread_current_state_matches_dotnet,
    "tests/fixtures/threading/thread_current_state_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    thread_start_members_matches_dotnet,
    "tests/fixtures/threading/thread_start_members_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    thread_state_matches_dotnet,
    "tests/fixtures/threading/thread_state_42.cs"
);
#[cfg(feature = "multithreading")]
diff_test!(
    thread_interrupt_matches_dotnet,
    "tests/fixtures/threading/thread_interrupt_42.cs"
);
diff_test!(
    stack_trace_matches_dotnet,
    "tests/fixtures/exceptions/stack_trace_42.cs"
);
diff_test!(
    exception_stack_trace_matches_dotnet,
    "tests/fixtures/exceptions/exception_stack_trace_42.cs"
);
