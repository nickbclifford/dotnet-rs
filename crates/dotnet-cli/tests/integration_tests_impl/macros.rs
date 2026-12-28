// used in generated tests from build.rs
macro_rules! fixture_test {
    ($(#[$attr:meta])* $name:ident, $dll_path:expr, $expected:expr) => {
        fixture_test!($(#[$attr])* $name, $dll_path, $expected, None);
    };
    ($(#[$attr:meta])* $name:ident, $dll_path:expr, $expected:expr, $source_path:expr) => {
        #[test]
        $(#[$attr])*
        fn $name() {
            use crate::integration_tests_impl::harness::{TestHarness, get_test_timeout};
            let harness = TestHarness::get();
            let source_path: Option<&str> = $source_path;
            let dll_path = if let Some(source) = source_path {
                harness.ensure_dll(std::path::Path::new(source))
            } else {
                std::path::PathBuf::from($dll_path)
            };
            let result = harness.run_with_timeout(&dll_path, get_test_timeout(60));

            assert_eq!(
                result.exit_code,
                $expected,
                "Test {} failed: expected exit code {}, got {}. Stderr: {:?}",
                stringify!($name),
                $expected,
                result.exit_code,
            result.stderr
            );
        }
    };
}

/// Macro for multi-arena tests that run the same fixture across multiple threads.
macro_rules! multi_arena_test {
    ($(#[$attr:meta])* $name:ident, $fixture:expr, $thread_count:expr, $expected:expr) => {
        multi_arena_test!($(#[$attr])* $name, $fixture, $thread_count, $expected, $fixture);
    };
    ($(#[$attr:meta])* $name:ident, $fixture:expr, $thread_count:expr, $expected:expr, $source_path:expr) => {
        #[test]
        #[cfg(feature = "multithreading")]
        $(#[$attr])*
        fn $name() {
            use crate::integration_tests_impl::fixtures::setup_multi_arena_fixture;
            use crate::integration_tests_impl::harness::{TestHarness, get_test_timeout};

            let dll_path = setup_multi_arena_fixture($source_path);
            let harness = TestHarness::get();
            harness.run_multi_arena_fixture(
                &dll_path,
                $thread_count,
                $expected,
                get_test_timeout(60),
                stringify!($name),
            );
        }
    };
}

/// A fixture built for net11.0 with runtime-async methods: runs under `dotnet` and under the
/// CLI, each choosing the 11.x shared framework from the fixture's runtimeconfig, and
/// compares exit code and stdout.
macro_rules! net11_diff_test {
    ($(#[$attr:meta])* $name:ident, $dll_path:expr, $expected:expr) => {
        #[cfg(not(feature = "fuzzing"))]
        #[test]
        $(#[$attr])*
        fn $name() {
            use crate::integration_tests_impl::{
                diff_harness::{clr_command, fixture_output},
                harness::TestHarness,
            };
            use std::path::Path;

            let dll_path = Path::new($dll_path);
            let clr = fixture_output(&mut clr_command(dll_path), "CLR");
            let vm = fixture_output(&mut TestHarness::cli_command_from_runtimeconfig(dll_path), "VM");
            let vm_stderr = String::from_utf8_lossy(&vm.stderr);

            let expected: i32 = $expected;
            assert_eq!(
                clr.status.code(),
                Some(expected),
                "sanity check failed: unexpected dotnet exit code; CLR stderr: {}",
                String::from_utf8_lossy(&clr.stderr)
            );
            assert_eq!(
                vm.status.code(),
                clr.status.code(),
                "dotnet-rs exit code diverged from dotnet; VM stderr: {vm_stderr}"
            );
            assert_eq!(
                String::from_utf8_lossy(&vm.stdout),
                String::from_utf8_lossy(&clr.stdout),
                "dotnet-rs stdout diverged from dotnet; VM stderr: {vm_stderr}"
            );
        }
    };
}
