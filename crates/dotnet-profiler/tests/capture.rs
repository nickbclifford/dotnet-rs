//! Records a capture in a child process and checks what reaches the file.
//!
//! A process records at most one capture, configured from its environment, so each test runs its
//! recording half in a child: this test binary again, filtered to one `record_*` test, with
//! `DOTNET_RS_PROFILE` set. Without that variable the `record_*` tests do nothing.

#![cfg(feature = "profiler")]

use std::path::Path;
use std::process::Command;

use dotnet_profiler::format::{Capture, DETAIL_TEXT, Frame, Thread};
use dotnet_profiler::{Activity, Detail, EventKind};

const EVENTS: usize = 1_000;
const ALLOCATIONS: usize = 20_000;
const ALLOCATION_SIZE: usize = 1_024;
const ALLOCATION_INTERVAL: u64 = 4_096;
const SHORT_REGISTRATIONS: usize = 20_000;
const SHORT_CPU_NS: u64 = 50_000;
const CALIBRATION_CPU_NS: u64 = 300_000_000;

#[test]
fn record_child() {
    if std::env::var_os("DOTNET_RS_PROFILE").is_none() {
        return;
    }
    let registration = dotnet_profiler::register_thread();
    for _ in 0..EVENTS {
        dotnet_profiler::event(EventKind::CacheMiss, || {
            dotnet_profiler::static_text("layout")
        });
    }
    for _ in 0..ALLOCATIONS {
        dotnet_profiler::allocation(ALLOCATION_SIZE, || {
            dotnet_profiler::text(|| "Test.Allocated".to_owned())
        });
    }
    {
        let _wait = dotnet_profiler::activity(Activity::Park, Detail::NONE);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    drop(registration);
    assert!(dotnet_profiler::finish().is_some(), "capture not written");
}

/// Registers the thread 20,000 times for 50 us of CPU each, a twentieth of the default sampling
/// interval, after a calibration thread spends 300 ms in one registration.
#[test]
fn record_short_registrations() {
    if std::env::var_os("DOTNET_RS_PROFILE").is_none() {
        return;
    }
    std::thread::Builder::new()
        .name("calibration".to_owned())
        .spawn(|| {
            let _registration = dotnet_profiler::register_thread();
            spin(CALIBRATION_CPU_NS);
        })
        .unwrap()
        .join()
        .unwrap();
    for _ in 0..SHORT_REGISTRATIONS {
        let _registration = dotnet_profiler::register_thread();
        spin(SHORT_CPU_NS);
    }
    assert!(dotnet_profiler::finish().is_some(), "capture not written");
}

fn thread_cpu_ns() -> u64 {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: F10.RawMemoryAccessValid — `now` is live, writable storage of the type the call
    // writes.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut now) };
    assert_eq!(status, 0);
    now.tv_sec as u64 * 1_000_000_000 + now.tv_nsec as u64
}

/// Uses `cpu_ns` of this thread's CPU time.
fn spin(cpu_ns: u64) {
    let start = thread_cpu_ns();
    while thread_cpu_ns() - start < cpu_ns {
        std::hint::spin_loop();
    }
}

fn detail_text(capture: &Capture, detail: u32) -> &str {
    assert_ne!(detail & DETAIL_TEXT, 0, "detail {detail:#x} is not a text");
    &capture.texts[(detail & !DETAIL_TEXT) as usize]
}

/// The frames of `node`'s stack, root first.
fn stack(thread: &Thread, node: u32) -> Vec<Frame> {
    let mut frames = Vec::new();
    let mut next = Some(node);
    while let Some(index) = next {
        let node = thread.stacks[index as usize];
        frames.push(thread.frames[node.1 as usize]);
        next = node.0;
    }
    frames.reverse();
    frames
}

fn record(child: &str, path: &Path) -> Capture {
    let status = Command::new(std::env::current_exe().unwrap())
        .args([child, "--exact", "--nocapture", "--test-threads=1"])
        .env("DOTNET_RS_PROFILE", path)
        .env(
            "DOTNET_RS_PROFILE_ALLOC_BYTES",
            ALLOCATION_INTERVAL.to_string(),
        )
        .status()
        .unwrap();
    assert!(status.success(), "recording child failed: {status}");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn events_allocations_and_waits_reach_the_capture() {
    let directory = std::env::temp_dir().join(format!("dnprof-capture-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("capture.json");
    let capture = record("record_child", &path);
    std::fs::remove_dir_all(&directory).unwrap();

    assert_eq!(
        capture.header.allocation_interval_bytes,
        ALLOCATION_INTERVAL
    );
    assert_eq!(capture.event_kinds, ["CacheMiss", "TypeLoad"]);
    let [thread] = capture.threads.as_slice() else {
        panic!("expected one thread, got {}", capture.threads.len());
    };
    assert_eq!(thread.quality.dropped_events, 0);

    assert_eq!(thread.events.len(), EVENTS);
    for event in &thread.events {
        assert_eq!(event.1, EventKind::CacheMiss as u8);
        assert_eq!(detail_text(&capture, event.2), "layout");
        // Outside any execution segment: a host stack, with the profiler's caller below it.
        let frames = stack(thread, event.3);
        assert_eq!(frames.first(), Some(&Frame::Host), "{frames:?}");
        assert!(matches!(frames.last(), Some(Frame::Native { .. })));
    }

    let allocated = (ALLOCATIONS * ALLOCATION_SIZE) as f64;
    let estimated: u64 = thread.allocations.iter().map(|sample| sample.1).sum();
    let error = (estimated as f64 - allocated).abs() / allocated;
    assert!(
        error < 0.1,
        "{} samples estimate {estimated} bytes for {allocated}",
        thread.allocations.len()
    );
    for sample in &thread.allocations {
        assert_eq!(sample.1 % ALLOCATION_INTERVAL, 0);
        assert_eq!(sample.2, ALLOCATION_SIZE as u64);
        assert_eq!(detail_text(&capture, sample.3), "Test.Allocated");
    }

    let [wait] = thread.off_cpu.as_slice() else {
        panic!("expected one off-CPU interval, got {:?}", thread.off_cpu);
    };
    assert!(wait.1 - wait.0 >= 2_000_000, "{wait:?}");
    let frames = stack(thread, wait.2);
    assert!(
        frames.contains(&Frame::Activity {
            kind: Activity::Park as u8,
            detail: 0
        }),
        "{frames:?}"
    );
}

/// A registration shorter than the sampling interval is sampled in proportion to its CPU time.
/// The expected weight is relative to the calibration thread's: thread CPU-time timers fire on
/// the scheduler tick, so on a kernel whose tick is slower than the default 1 kHz every sample
/// stands for more CPU time than a registration shorter than one tick gets.
#[test]
fn short_registrations_are_sampled_in_proportion_to_their_cpu_time() {
    let directory = std::env::temp_dir().join(format!("dnprof-short-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let path = directory.join("capture.json");
    let capture = record("record_short_registrations", &path);
    std::fs::remove_dir_all(&directory).unwrap();

    let weight = |thread: &Thread| thread.samples.iter().map(|sample| sample.1).sum::<u64>();
    let delivered = |thread: &Thread| thread.samples.len() as u64 * capture.header.interval_ns;
    let calibration = capture
        .threads
        .iter()
        .find(|thread| thread.name == "calibration")
        .expect("calibration thread");
    let short = capture
        .threads
        .iter()
        .find(|thread| thread.name != "calibration")
        .expect("registering thread");
    // The share of the CPU time that arrives as separate samples: 1 when the tick is no slower
    // than the interval.
    let delivered_share = delivered(calibration) as f64 / weight(calibration) as f64;
    let expected = (SHORT_REGISTRATIONS as u64 * SHORT_CPU_NS) as f64 * delivered_share;
    let measured = weight(short) as f64;
    assert!(
        (measured - expected).abs() / expected < 0.3,
        "{} samples weigh {measured} ns; expected about {expected} ns \
         (calibration: {} samples, {} ns)",
        short.samples.len(),
        calibration.samples.len(),
        weight(calibration)
    );
}
