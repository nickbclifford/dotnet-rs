use criterion::{Criterion, criterion_group, criterion_main};
use dotnet_benchmarks::{
    ALLOC_THROUGHPUT_BENCHMARK, ARITHMETIC_BENCHMARK, ASYNC_AWAIT_BENCHMARK, BenchHarness,
    CANONICAL_OBJECTS_BENCHMARK, CONDITIONAL_WEAK_TABLE_BENCHMARK, DISPATCH_BENCHMARK,
    EF_INMEMORY_BENCHMARK, EVENT_READY_BENCHMARK, EXCEPTION_MESSAGES_BENCHMARK, GC_BENCHMARK,
    GC_CROSS_ARENA_BENCHMARK, GC_HANDLE_OPS_BENCHMARK, GENERICS_BENCHMARK, HEAP_ACCESS_BENCHMARK,
    JSON_BENCHMARK, JSON_DOM_BENCHMARK, LINQ_PIPELINE_BENCHMARK, MEMORY_BENCHMARK,
    REFLECTION_BENCHMARK, RESOURCE_COLD_LOAD_BENCHMARK, RESOURCE_WARM_LOOKUP_BENCHMARK,
    SPAN_BENCHMARK, SPAN_EQUALITY_BENCHMARK, STACK_BENCHMARK, STRING_BENCHMARK,
    UNSAFE_BUFFER_BENCHMARK, WEAK_REFERENCE_GET_BENCHMARK,
};
#[cfg(feature = "multithreading")]
use dotnet_benchmarks::{EVENT_HANDOFF_BENCHMARK, WORKER_JOIN_BENCHMARK};

#[cfg(feature = "bench-instrumentation")]
use criterion::{
    BenchmarkGroup, Throughput,
    measurement::{Measurement, ValueFormatter},
};
#[cfg(feature = "bench-instrumentation")]
use dotnet_benchmarks::{bench_metrics_output_base, write_bench_metrics_snapshot};
#[cfg(feature = "bench-instrumentation")]
use std::path::PathBuf;

#[cfg(feature = "bench-instrumentation")]
#[path = "support/pause_reporting.rs"]
mod pause_reporting;

#[cfg(feature = "bench-instrumentation")]
const GC_PAUSE_P99_BOUND_ENV: &str = "DOTNET_GC_PAUSE_P99_MAX_US";
#[cfg(feature = "bench-instrumentation")]
const DEFAULT_GC_PAUSE_P99_BOUND_US: u64 = 250_000;

fn run_case(c: &mut Criterion, case: dotnet_benchmarks::BenchmarkCase) {
    let harness = BenchHarness::new();
    let mut prepared = None;
    #[cfg(feature = "bench-instrumentation")]
    let mut latest_run = None;

    c.bench_function(case.name, |b| {
        let fixture = prepared.get_or_insert_with(|| harness.prepare_case(case));
        b.iter(|| {
            #[cfg(feature = "bench-instrumentation")]
            let run = harness.run_prepared_with_metrics(fixture);
            #[cfg(not(feature = "bench-instrumentation"))]
            let exit_code = harness.run_prepared(fixture);
            #[cfg(feature = "bench-instrumentation")]
            let exit_code = run.exit_code;
            assert_eq!(
                exit_code, case.expected_exit_code,
                "benchmark fixture {} returned unexpected exit code",
                case.name
            );
            #[cfg(feature = "bench-instrumentation")]
            {
                latest_run = Some(run);
            }
        });
    });

    #[cfg(feature = "bench-instrumentation")]
    if let Some(run) = latest_run.as_ref()
        && let Err(err) = write_bench_metrics_snapshot(case.name, run)
    {
        panic!(
            "failed to write metrics snapshot for {}: {}",
            case.name, err
        );
    }
}

fn run_warm_resource_case(c: &mut Criterion) {
    let case = RESOURCE_WARM_LOOKUP_BENCHMARK;
    let harness = BenchHarness::new();
    c.bench_function(case.name, |b| {
        let fixture = harness.prepare_case(case);
        let mut vm = harness.prepare_repeated(&fixture);
        // ResourceManager and both keys must already be loaded before timing begins.
        assert_eq!(vm.run(), case.expected_exit_code);
        b.iter(|| assert_eq!(vm.run(), case.expected_exit_code));
    });
}

fn benchmarks(c: &mut Criterion) {
    run_case(c, JSON_BENCHMARK);
    run_case(c, ARITHMETIC_BENCHMARK);
    run_case(c, GC_BENCHMARK);
    run_case(c, ALLOC_THROUGHPUT_BENCHMARK);
    run_case(c, GC_CROSS_ARENA_BENCHMARK);
    run_case(c, GC_HANDLE_OPS_BENCHMARK);
    run_case(c, WEAK_REFERENCE_GET_BENCHMARK);
    run_case(c, CONDITIONAL_WEAK_TABLE_BENCHMARK);
    run_case(c, DISPATCH_BENCHMARK);
    run_case(c, GENERICS_BENCHMARK);
    run_case(c, STACK_BENCHMARK);
    run_case(c, SPAN_BENCHMARK);
    run_case(c, SPAN_EQUALITY_BENCHMARK);
    run_case(c, MEMORY_BENCHMARK);
    run_case(c, HEAP_ACCESS_BENCHMARK);
    run_case(c, UNSAFE_BUFFER_BENCHMARK);
    run_case(c, STRING_BENCHMARK);
    run_case(c, REFLECTION_BENCHMARK);
    run_case(c, JSON_DOM_BENCHMARK);
    run_case(c, LINQ_PIPELINE_BENCHMARK);
    run_case(c, EF_INMEMORY_BENCHMARK);
    run_case(c, ASYNC_AWAIT_BENCHMARK);
    run_case(c, EVENT_READY_BENCHMARK);
    run_case(c, CANONICAL_OBJECTS_BENCHMARK);
    #[cfg(feature = "multithreading")]
    run_case(c, EVENT_HANDOFF_BENCHMARK);
    #[cfg(feature = "multithreading")]
    run_case(c, WORKER_JOIN_BENCHMARK);
    run_case(c, EXCEPTION_MESSAGES_BENCHMARK);
    run_case(c, RESOURCE_COLD_LOAD_BENCHMARK);
    run_warm_resource_case(c);
}

#[cfg(feature = "bench-instrumentation")]
struct GcPauseP99Formatter;

#[cfg(feature = "bench-instrumentation")]
impl ValueFormatter for GcPauseP99Formatter {
    fn scale_values(&self, _typical_value: f64, _values: &mut [f64]) -> &'static str {
        "gc_pause_p99_us"
    }

    fn scale_throughputs(
        &self,
        _typical_value: f64,
        _throughput: &Throughput,
        _values: &mut [f64],
    ) -> &'static str {
        "gc_pause_p99_us"
    }

    fn scale_for_machines(&self, _values: &mut [f64]) -> &'static str {
        "gc_pause_p99_us"
    }
}

#[cfg(feature = "bench-instrumentation")]
struct GcPauseP99Measurement;

#[cfg(feature = "bench-instrumentation")]
const GC_PAUSE_P99_FORMATTER: GcPauseP99Formatter = GcPauseP99Formatter;

#[cfg(feature = "bench-instrumentation")]
impl Measurement for GcPauseP99Measurement {
    type Intermediate = ();
    type Value = u64;

    fn start(&self) -> Self::Intermediate {}

    fn end(&self, _intermediate: Self::Intermediate) -> Self::Value {
        0
    }

    fn add(&self, left: &Self::Value, right: &Self::Value) -> Self::Value {
        left.saturating_add(*right)
    }

    fn zero(&self) -> Self::Value {
        0
    }

    fn to_f64(&self, value: &Self::Value) -> f64 {
        *value as f64
    }

    fn formatter(&self) -> &dyn ValueFormatter {
        &GC_PAUSE_P99_FORMATTER
    }
}

#[cfg(feature = "bench-instrumentation")]
fn gc_pause_p99_bound_us() -> u64 {
    std::env::var(GC_PAUSE_P99_BOUND_ENV)
        .map(|raw| {
            raw.parse::<u64>().unwrap_or_else(|err| {
                panic!("failed to parse {GC_PAUSE_P99_BOUND_ENV}={raw:?} as u64: {err}")
            })
        })
        .unwrap_or(DEFAULT_GC_PAUSE_P99_BOUND_US)
}

#[cfg(feature = "bench-instrumentation")]
fn run_gc_pause_case(
    group: &mut BenchmarkGroup<'_, GcPauseP99Measurement>,
    case: dotnet_benchmarks::BenchmarkCase,
    gc_pause_p99_bound_us: u64,
) {
    let harness = BenchHarness::new();
    let mut prepared = None;
    let mut latest_run = None;

    // Criterion 0.8 has no API for cancelling a single measurement. Unwind only
    // our private cancellation payload before Criterion can analyze a zero or an
    // incomplete sample; propagate all real panics unchanged.
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        group.bench_function(case.name, |b| {
            let fixture = prepared.get_or_insert_with(|| harness.prepare_case(case));

            b.iter_custom(|iters| {
                let mut total = pause_reporting::PauseTotal::default();
                for _ in 0..iters {
                    let run = harness.run_prepared_with_metrics(fixture);
                    assert_eq!(
                        run.exit_code, case.expected_exit_code,
                        "GC pause benchmark fixture {} returned unexpected exit code",
                        case.name
                    );

                    let gc_pause_p99_us = run.metrics.bench.gc_pause_p99_us;
                    let samples = run.metrics.bench.gc_pause_samples;
                    latest_run = Some(run);
                    if let Err(reason) = total.add(samples, gc_pause_p99_us) {
                        std::panic::resume_unwind(Box::new(reason));
                    }
                    assert!(
                        gc_pause_p99_us < gc_pause_p99_bound_us,
                        "GC pause p99 benchmark {} exceeded bound: {} us >= {} us (configure via {})",
                        case.name,
                        gc_pause_p99_us,
                        gc_pause_p99_bound_us,
                        GC_PAUSE_P99_BOUND_ENV,
                    );
                }
                total.finish().unwrap_or_else(|reason| std::panic::resume_unwind(Box::new(reason)))
            });
        });
    }));

    if let Err(payload) = result {
        match payload.downcast::<pause_reporting::PauseUnavailable>() {
            Ok(reason) => {
                let explanation = match *reason {
                    pause_reporting::PauseUnavailable::NoObservations => {
                        "a fixture run observed no GC pauses (samples=0)"
                    }
                    pause_reporting::PauseUnavailable::ZeroSample => {
                        "observed p99 values totalled zero microseconds in a sample"
                    }
                };
                // Preserve previous unit-specific histories, but do not leave an
                // old estimate at the active ID where it could be mistaken for
                // the result of this unavailable measurement.
                let root = instrumented_output_directory();
                let active = root.join("gc_pause_p99").join(case.name);
                if active.exists() {
                    let archive = root.join("unavailable-history");
                    std::fs::create_dir_all(&archive).expect("create pause history archive");
                    let stamp = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .expect("clock before epoch")
                        .as_nanos();
                    let destination = archive.join(format!("{}-{stamp}", case.name));
                    std::fs::rename(&active, &destination)
                        .expect("archive unavailable pause history");
                    eprintln!(
                        "Archived previous GC pause history to {}",
                        destination.display()
                    );
                }
                eprintln!("No estimate for gc_pause_p99/{}: {explanation}", case.name);
            }
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    if let Some(run) = latest_run.as_ref()
        && let Err(err) = write_bench_metrics_snapshot(&format!("{}_gc_pause_p99", case.name), run)
    {
        panic!(
            "failed to write GC pause metrics snapshot for {}: {}",
            case.name, err
        );
    }
}

#[cfg(feature = "bench-instrumentation")]
fn gc_pause_benchmarks(c: &mut Criterion<GcPauseP99Measurement>) {
    let gc_pause_p99_bound_us = gc_pause_p99_bound_us();
    let mut group = c.benchmark_group("gc_pause_p99");
    run_gc_pause_case(&mut group, GC_BENCHMARK, gc_pause_p99_bound_us);
    run_gc_pause_case(&mut group, GC_CROSS_ARENA_BENCHMARK, gc_pause_p99_bound_us);
    group.finish();
}

#[cfg(feature = "bench-instrumentation")]
fn instrumented_output_directory() -> PathBuf {
    // Old instrumented runs wrote both units under the bare wall ID. A new root
    // prevents the first wall run from comparing against a retained pause estimate.
    let criterion_home = if let Some(home) = std::env::var_os("CRITERION_HOME") {
        PathBuf::from(home)
    } else if let Some(target) = std::env::var_os("CARGO_TARGET_DIR") {
        PathBuf::from(target).join("criterion")
    } else {
        let metrics = bench_metrics_output_base();
        metrics
            .parent()
            .and_then(|profile| profile.parent())
            .expect("failed to locate cargo target directory")
            .join("criterion")
    };
    criterion_home.join("end_to_end-instrumented")
}

#[cfg(feature = "bench-instrumentation")]
fn gc_pause_criterion() -> Criterion<GcPauseP99Measurement> {
    Criterion::default()
        .with_measurement(GcPauseP99Measurement)
        .output_directory(&instrumented_output_directory())
        .configure_from_args()
}

#[cfg(feature = "bench-instrumentation")]
fn wall_criterion() -> Criterion {
    Criterion::default()
        .output_directory(&instrumented_output_directory())
        .configure_from_args()
}

#[cfg(feature = "bench-instrumentation")]
criterion_group! {
    name = end_to_end;
    config = wall_criterion();
    targets = benchmarks
}

#[cfg(not(feature = "bench-instrumentation"))]
criterion_group! {
    name = end_to_end;
    config = Criterion::default().configure_from_args();
    targets = benchmarks
}

#[cfg(feature = "bench-instrumentation")]
criterion_group! {
    name = gc_pause_p99;
    config = gc_pause_criterion();
    targets = gc_pause_benchmarks
}

#[cfg(feature = "bench-instrumentation")]
criterion_main!(end_to_end, gc_pause_p99);

#[cfg(not(feature = "bench-instrumentation"))]
criterion_main!(end_to_end);
