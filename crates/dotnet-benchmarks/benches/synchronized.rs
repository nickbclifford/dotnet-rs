use criterion::{Criterion, criterion_group, criterion_main};
use dotnet_benchmarks::{BenchHarness, BenchmarkCase, BenchmarkFixture};

const UNCONTENDED: BenchmarkCase = BenchmarkCase {
    name: "synchronized_uncontended",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/synchronized/UncontendedEntry_0.cs",
    },
    expected_exit_code: 0,
};

const CONTENDED_NATIVE_EFFECT: BenchmarkCase = BenchmarkCase {
    name: "synchronized_contended_native_effect",
    fixture: BenchmarkFixture::SingleFile {
        source: "fixtures/synchronized/ContendedNativeEffect_0.cs",
    },
    expected_exit_code: 0,
};

fn run_case(c: &mut Criterion, case: BenchmarkCase) {
    let harness = BenchHarness::new();
    let fixture = harness.prepare_case(case);
    c.bench_function(case.name, |b| {
        b.iter(|| {
            assert_eq!(
                harness.run_prepared(&fixture),
                case.expected_exit_code,
                "synchronized benchmark {} returned an unexpected exit code",
                case.name
            );
        });
    });
}

fn benchmarks(c: &mut Criterion) {
    run_case(c, UNCONTENDED);
    run_case(c, CONTENDED_NATIVE_EFFECT);
}

criterion_group!(benches, benchmarks);
criterion_main!(benches);
