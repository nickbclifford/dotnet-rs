//! Cold-start end-to-end benchmark.
//!
//! `end_to_end` reuses a single `AssemblyLoader` across iterations, so the `System.Private.CoreLib`
//! parse + type/method resolution land once in warmup and are never re-measured. Each iteration
//! here starts a fresh process and builds a fresh loader ([`cold_run`]). Process startup and
//! teardown are included, as are parsing, resolution and execution. The process boundary bounds
//! process-global managed-pointer metadata without invalidating live handles.
//!
//! The arithmetic and json fixtures bracket execution-heavy and load-heavy workloads; the
//! load-dominated fixture exercises a broad framework working set with trivial execution.

use criterion::{Criterion, criterion_group};
use dotnet_benchmarks::{
    ARITHMETIC_BENCHMARK, BenchHarness, BenchmarkCase, JSON_BENCHMARK, LOAD_DOMINATED_BENCHMARK,
    assemblies_path, cold_run,
};
use dotnetdll::prelude::ReadOptions;
use std::{path::Path, process::Command};

fn lazy_opts() -> ReadOptions {
    dotnet_assemblies::default_read_options()
}

fn eager_opts() -> ReadOptions {
    ReadOptions::default()
}

fn isolated_run(assemblies: &str, dll: &Path, mode: &str, expected: u8) {
    let status = Command::new(std::env::current_exe().expect("benchmark executable path"))
        .arg("--cold-worker")
        .arg(assemblies)
        .arg(dll)
        .arg(mode)
        .arg(expected.to_string())
        .status()
        .expect("failed to start cold benchmark process");
    assert!(status.success(), "cold benchmark process failed: {status}");
}

fn run_case(c: &mut Criterion, case: BenchmarkCase) {
    // Compile the fixture once (slow `dotnet build`); this is setup, not measured.
    let harness = BenchHarness::new();
    let dll = harness.ensure_fixture_dll(case);
    let assemblies = assemblies_path();

    let mut group = c.benchmark_group(format!("cold_start/{}", case.name));
    // Each iteration re-parses the 12 MB corlib, so keep sample counts bounded.
    group.sample_size(20);

    group.bench_function("lazy", |b| {
        b.iter(|| {
            isolated_run(&assemblies, &dll, "lazy", case.expected_exit_code);
        });
    });

    group.bench_function("eager", |b| {
        b.iter(|| {
            isolated_run(&assemblies, &dll, "eager", case.expected_exit_code);
        });
    });

    group.finish();
}

fn cold_start(c: &mut Criterion) {
    run_case(c, ARITHMETIC_BENCHMARK);
    run_case(c, JSON_BENCHMARK);
    run_case(c, LOAD_DOMINATED_BENCHMARK);
}

criterion_group! {
    name = cold_start_group;
    config = Criterion::default().configure_from_args();
    targets = cold_start
}

fn main() {
    let mut args = std::env::args_os();
    let _executable = args.next();
    if args.next().as_deref() == Some(std::ffi::OsStr::new("--cold-worker")) {
        let assemblies = args.next().expect("missing assembly path");
        let dll = args.next().expect("missing fixture path");
        let mode = args.next().expect("missing decode mode");
        let expected: u8 = args
            .next()
            .expect("missing expected exit code")
            .to_str()
            .expect("invalid expected exit code")
            .parse()
            .expect("invalid expected exit code");
        assert!(args.next().is_none(), "unexpected cold worker argument");
        let options = match mode.to_str() {
            Some("lazy") => lazy_opts(),
            Some("eager") => eager_opts(),
            _ => panic!("invalid cold worker decode mode"),
        };
        let code = cold_run(
            assemblies.to_str().expect("assembly path must be UTF-8"),
            Path::new(&dll),
            options,
        );
        assert_eq!(code, expected, "unexpected cold benchmark exit code");
        return;
    }
    cold_start_group();
    Criterion::default().configure_from_args().final_summary();
}
