use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use dotnet_benchmarks::{BenchHarness, BenchmarkCase, BenchmarkFixture};

const CASES: [(&str, &str); 3] = [
    ("load", "fixtures/static_fields/ColdLoad_0.cs"),
    ("store", "fixtures/static_fields/ColdStore_0.cs"),
    ("address", "fixtures/static_fields/ColdAddress_0.cs"),
];

fn benchmarks(c: &mut Criterion) {
    let harness = BenchHarness::new();

    for (operation, source) in CASES {
        let case = BenchmarkCase {
            name: operation,
            fixture: BenchmarkFixture::SingleFile { source },
            expected_exit_code: 0,
        };
        let mut prepared = None;

        c.bench_function(&format!("cold_setup_{operation}"), |b| {
            let fixture = prepared.get_or_insert_with(|| harness.prepare_case(case));
            b.iter_custom(|iterations| {
                let mut elapsed = Duration::ZERO;
                for _ in 0..iterations {
                    let start = Instant::now();
                    let repeated = harness.prepare_repeated(fixture);
                    elapsed += start.elapsed();
                    drop(repeated);
                }
                elapsed
            });
        });

        c.bench_function(&format!("cold_first_use_{operation}"), |b| {
            let fixture = prepared.get_or_insert_with(|| harness.prepare_case(case));
            b.iter_custom(|iterations| {
                let mut elapsed = Duration::ZERO;
                for _ in 0..iterations {
                    // A fresh VM gives each timed access uninitialized static state. VM setup
                    // is measured separately under cold_setup_*.
                    let mut repeated = harness.prepare_repeated(fixture);
                    let start = Instant::now();
                    assert_eq!(repeated.run(), case.expected_exit_code);
                    elapsed += start.elapsed();
                }
                elapsed
            });
        });
    }
}

criterion_group!(benches, benchmarks);
criterion_main!(benches);
