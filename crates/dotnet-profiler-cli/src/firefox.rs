//! Firefox Profiler export.
//!
//! Guest frames carry `IS_JS`; activations, activities and VM entries carry `IS_RELEVANT_FOR_JS`,
//! so the call tree's "JavaScript" filter shows the VM stack alone and "All frames" shows the
//! mixed stack. Each activity category is a profiler category, and Rust frames take the category
//! of the nearest activity or VM entry above them with a `Rust` subcategory, so the activity
//! graph colours each sample by what the VM was doing.
//!
//! Off-CPU intervals become samples with no CPU time and no weight, one per sampling interval:
//! the stack chart shows the wait's stack, while call-tree totals stay CPU time. Markers show
//! marked activities, host phases, benchmark iterations and thrown exceptions. A thread with
//! benchmark iterations also gets a synthetic thread whose samples are re-based to the start of
//! their iteration, so all iterations overlay on one time axis.
//!
//! Allocation samples and events become synthetic threads too: `<thread> allocated bytes`,
//! weighted by the bytes each sample stands for, and one per event kind (`<thread> cache
//! misses`), one sample per event. The record's detail (the allocated type, the cache, the loaded
//! type) is the leaf frame, so the inverted call tree groups by it.

use std::collections::HashMap;

use dotnet_profiler::format::{Capture, MarkerKind, Thread};
use fxprof_processed_profile::{
    CategoryColor, CategoryHandle, CategoryPairHandle, CpuDelta, Frame, FrameFlags, FrameInfo,
    MarkerFieldFlags, MarkerFieldFormat, MarkerLocations, MarkerTiming, Profile,
    ReferenceTimestamp, SamplingInterval, StackHandle, StaticSchemaMarker, StaticSchemaMarkerField,
    StringHandle, ThreadHandle, Timestamp, WeightType,
};

use crate::resolve::{Entry, Kind, Names, ResolvedThread, event_label, event_leaf};

/// Off-CPU samples per interval are capped; a longer wait gets sparser samples.
const MAX_OFF_CPU_SAMPLES: u64 = 2_000;

struct Categories {
    managed: CategoryPairHandle,
    interpreter: CategoryPairHandle,
    interpreter_rust: CategoryPairHandle,
    driver: CategoryPairHandle,
    driver_rust: CategoryPairHandle,
    host: CategoryHandle,
    host_rust: CategoryPairHandle,
    /// Indexed by activity kind: the activity's category and its `Rust` subcategory.
    activities: Vec<(CategoryHandle, CategoryPairHandle)>,
    /// Activity categories by name.
    named: HashMap<String, CategoryHandle>,
}

impl Categories {
    fn new(profile: &mut Profile, capture: &Capture) -> Self {
        let managed = profile.add_category("Managed", CategoryColor::Yellow);
        let interpreter = profile.add_category("Interpreter", CategoryColor::Orange);
        let driver = profile.add_category("Driver", CategoryColor::Blue);
        let host = profile.add_category("Host", CategoryColor::Gray);
        let mut by_name: HashMap<&str, (CategoryHandle, CategoryPairHandle)> = HashMap::new();
        let activities = capture
            .activities
            .iter()
            .map(|activity| {
                let name = activity.category.as_str();
                *by_name.entry(name).or_insert_with(|| {
                    let category = profile.add_category(name, category_color(name));
                    (category, profile.add_subcategory(category, "Rust"))
                })
            })
            .collect();
        let named = by_name
            .into_iter()
            .map(|(name, (category, _))| (name.to_owned(), category))
            .collect();
        Self {
            managed: managed.into(),
            interpreter: interpreter.into(),
            interpreter_rust: profile.add_subcategory(interpreter, "Rust"),
            driver: driver.into(),
            driver_rust: profile.add_subcategory(driver, "Rust"),
            host,
            host_rust: profile.add_subcategory(host, "Rust"),
            activities,
            named,
        }
    }

    fn activity(&self, kind: u8) -> Option<(CategoryHandle, CategoryPairHandle)> {
        self.activities.get(usize::from(kind)).copied()
    }

    /// Category and flags for `entry`, given the nearest activity or VM entry above it.
    fn of(&self, entry: Kind, context: Option<Kind>) -> (CategoryPairHandle, FrameFlags) {
        let relevant = FrameFlags::IS_RELEVANT_FOR_JS;
        match entry {
            Kind::Guest => (self.managed, FrameFlags::IS_JS),
            Kind::Activation | Kind::Overflow => (self.managed, relevant),
            Kind::Opcode => (self.interpreter, relevant),
            Kind::Transition | Kind::Driver => (self.driver, relevant),
            Kind::Parked | Kind::Host => (self.host.into(), relevant),
            Kind::Activity(kind) => match self.activity(kind) {
                Some((category, _)) => (category.into(), relevant),
                None => (self.host.into(), relevant),
            },
            Kind::Rust => match context {
                Some(Kind::Opcode) => (self.interpreter_rust, FrameFlags::empty()),
                Some(Kind::Transition | Kind::Driver) => (self.driver_rust, FrameFlags::empty()),
                Some(Kind::Activity(kind)) => match self.activity(kind) {
                    Some((_, rust)) => (rust, FrameFlags::empty()),
                    None => (self.host_rust, FrameFlags::empty()),
                },
                _ => (self.host_rust, FrameFlags::empty()),
            },
        }
    }
}

/// Colours for the recorder's activity categories; an unknown category is grey.
fn category_color(name: &str) -> CategoryColor {
    match name {
        "Loader" => CategoryColor::Brown,
        "TypeSystem" => CategoryColor::Purple,
        "Init" => CategoryColor::Green,
        "Call" => CategoryColor::LightBlue,
        "Exceptions" => CategoryColor::Red,
        "GC" => CategoryColor::Magenta,
        "Wait" => CategoryColor::Transparent,
        "Reflection" => CategoryColor::LightGreen,
        _ => CategoryColor::Gray,
    }
}

/// Every recorded marker uses this one schema: a name, a category and an optional detail.
struct VmMarker {
    name: StringHandle,
    category: CategoryHandle,
    detail: StringHandle,
}

impl StaticSchemaMarker for VmMarker {
    const UNIQUE_MARKER_TYPE_NAME: &'static str = "DotnetRsVm";
    const LOCATIONS: MarkerLocations = MarkerLocations::MARKER_CHART
        .union(MarkerLocations::MARKER_TABLE)
        .union(MarkerLocations::TIMELINE_OVERVIEW);
    const CHART_LABEL: Option<&'static str> = Some("{marker.data.detail}");
    const TOOLTIP_LABEL: Option<&'static str> = Some("{marker.name} {marker.data.detail}");
    const TABLE_LABEL: Option<&'static str> = Some("{marker.data.detail}");
    const FIELDS: &'static [StaticSchemaMarkerField] = &[StaticSchemaMarkerField {
        key: "detail",
        label: "Detail",
        format: MarkerFieldFormat::String,
        flags: MarkerFieldFlags::SEARCHABLE,
    }];

    fn name(&self, _profile: &mut Profile) -> StringHandle {
        self.name
    }

    fn category(&self, _profile: &mut Profile) -> CategoryHandle {
        self.category
    }

    fn string_field_value(&self, _field_index: u32) -> StringHandle {
        self.detail
    }

    fn number_field_value(&self, _field_index: u32) -> f64 {
        unreachable!("the schema has no number fields")
    }
}

pub fn export(capture: &Capture, threads: &[ResolvedThread<'_>], counter_detail: bool) -> Profile {
    let header = &capture.header;
    let mut profile = Profile::new(
        &product_name(capture),
        ReferenceTimestamp::from_millis_since_unix_epoch(header.start_unix_ns as f64 / 1e6),
        SamplingInterval::from_nanos(header.interval_ns),
    );
    let categories = Categories::new(&mut profile, capture);
    let names = Names::new(capture);
    let process = profile.add_process(
        &product_name(capture),
        header.pid,
        Timestamp::from_nanos_since_reference(0),
    );

    // Firefox Profiler hides threads it judges idle, which would hide every derived track (they
    // carry no CPU time). List the visible ones instead: each thread with at least 5% of the
    // busiest thread's CPU, and the tracks derived from it.
    let cpu = |resolved: &ResolvedThread<'_>| -> u64 {
        resolved.thread.samples.iter().map(|sample| sample.1).sum()
    };
    let busiest = threads.iter().map(cpu).max().unwrap_or(0);

    for (index, resolved) in threads.iter().enumerate() {
        let thread = resolved.thread;
        let mut tracks = Vec::new();
        let handle = profile.add_thread(
            process,
            thread.tid,
            Timestamp::from_nanos_since_reference(thread.registered_ns),
            index == 0,
        );
        profile.set_thread_name(handle, &format!("{} ({})", thread.name, thread.tid));
        tracks.push(handle);
        if let Some(end) = thread.unregistered_ns {
            profile.set_thread_end_time(handle, Timestamp::from_nanos_since_reference(end));
        }
        let stacks: Vec<Option<StackHandle>> = resolved
            .stacks
            .iter()
            .map(|stack| intern_stack(&mut profile, handle, &categories, stack))
            .collect();

        let mut samples = cpu_samples(capture, resolved, Some);
        samples.extend(off_cpu_samples(capture, resolved));
        samples.sort_by_key(|sample| sample.time);
        add_samples(&mut profile, handle, &stacks, &samples);

        let iterations = add_markers(&mut profile, handle, &categories, &names, thread);
        if !thread.markers.is_empty() {
            profile.set_thread_show_markers_in_timeline(handle, true);
        }
        if iterations.len() > 1 {
            tracks.push(add_folded_iterations(
                &mut profile,
                process,
                &categories,
                capture,
                resolved,
                &iterations,
            ));
        }
        for track in event_tracks(resolved, &names) {
            tracks.push(add_event_track(
                &mut profile,
                process,
                &categories,
                resolved,
                &track,
            ));
        }
        if cpu(resolved) * 20 >= busiest {
            for track in tracks {
                profile.add_initial_visible_thread(track);
            }
        }
    }

    for track in counter_tracks(capture, counter_detail) {
        let handle = profile.add_counter(
            process,
            &track.name,
            &track.group,
            "Increase since the previous sample",
        );
        for (&time, &delta) in &track.samples {
            profile.add_counter_sample(
                handle,
                Timestamp::from_nanos_since_reference(time),
                delta as f64,
                delta.min(u64::from(u32::MAX)) as u32,
            );
        }
    }
    profile
}

struct CounterTrack {
    name: String,
    group: String,
    /// Increase by time.
    samples: std::collections::BTreeMap<u64, u64>,
}

/// One counter track per group, its breakdown summed, or one per counter with `detail`.
fn counter_tracks(capture: &Capture, detail: bool) -> Vec<CounterTrack> {
    let mut tracks: Vec<CounterTrack> = Vec::new();
    for counter in &capture.counters {
        let name = if detail && !counter.name.is_empty() {
            format!("{}: {}", counter.group, counter.name)
        } else {
            counter.group.clone()
        };
        let at = match tracks.iter().position(|track| track.name == name) {
            Some(at) => at,
            None => {
                tracks.push(CounterTrack {
                    name,
                    group: counter.group.clone(),
                    samples: Default::default(),
                });
                tracks.len() - 1
            }
        };
        for &(time, delta) in &counter.samples {
            *tracks[at].samples.entry(time).or_default() += delta;
        }
    }
    tracks
}

/// A sample to add: nanoseconds after start, a stack index (`None` for no stack), CPU
/// nanoseconds and a weight.
#[derive(Clone, Copy)]
struct Sample {
    time: u64,
    stack: Option<usize>,
    cpu_ns: u64,
    weight: i32,
}

/// The thread's CPU samples, with times mapped by `rebase` (`None` drops the sample).
fn cpu_samples(
    capture: &Capture,
    resolved: &ResolvedThread<'_>,
    rebase: impl Fn(u64) -> Option<u64>,
) -> Vec<Sample> {
    let interval = capture.header.interval_ns.max(1);
    resolved
        .thread
        .samples
        .iter()
        .zip(&resolved.sample_stacks)
        .filter_map(|(sample, &stack)| {
            Some(Sample {
                time: rebase(sample.0)?,
                stack: Some(stack),
                cpu_ns: sample.1,
                weight: (sample.1 / interval).clamp(1, i32::MAX as u64) as i32,
            })
        })
        .collect()
}

/// Zero-CPU samples through each off-CPU interval, and an empty one at its end: the stack chart
/// draws a sample until the next one, so without it a short wait would show until the next CPU
/// sample.
fn off_cpu_samples(capture: &Capture, resolved: &ResolvedThread<'_>) -> Vec<Sample> {
    let interval = capture.header.interval_ns.max(1);
    let mut out = Vec::new();
    for (wait, &stack) in resolved.thread.off_cpu.iter().zip(&resolved.off_cpu_stacks) {
        let (start, end) = (wait.0, wait.1.max(wait.0));
        let step = interval.max((end - start) / MAX_OFF_CPU_SAMPLES);
        let mut time = start;
        loop {
            out.push(Sample {
                time,
                stack: Some(stack),
                cpu_ns: 0,
                weight: 0,
            });
            time += step;
            if time >= end {
                break;
            }
        }
        out.push(Sample {
            time: end,
            stack: None,
            cpu_ns: 0,
            weight: 0,
        });
    }
    out
}

fn add_samples(
    profile: &mut Profile,
    thread: ThreadHandle,
    stacks: &[Option<StackHandle>],
    samples: &[Sample],
) {
    for sample in samples {
        profile.add_sample(
            thread,
            Timestamp::from_nanos_since_reference(sample.time),
            sample.stack.and_then(|stack| stacks[stack]),
            CpuDelta::from_nanos(sample.cpu_ns),
            sample.weight,
        );
    }
}

/// Adds the thread's markers and returns its benchmark iterations as `(start, end)`.
fn add_markers(
    profile: &mut Profile,
    thread: ThreadHandle,
    categories: &Categories,
    names: &Names<'_>,
    recorded: &Thread,
) -> Vec<(u64, u64)> {
    let mut iterations = Vec::new();
    for marker in &recorded.markers {
        let (name, category, detail) = match marker.kind {
            MarkerKind::Activity(kind) => (
                names.activity(kind).to_owned(),
                categories
                    .activity(kind)
                    .map_or(categories.host, |(category, _)| category),
                names.detail(marker.detail).unwrap_or_default().to_owned(),
            ),
            MarkerKind::Phase(phase) => (
                "Phase".to_owned(),
                categories.host,
                names.phase(phase).to_owned(),
            ),
            MarkerKind::Iteration => {
                iterations.push((marker.start_ns, marker.end_ns));
                (
                    "Iteration".to_owned(),
                    categories.host,
                    format!("#{}", iterations.len()),
                )
            }
            MarkerKind::ExceptionThrown => (
                "Exception".to_owned(),
                categories
                    .named
                    .get("Exceptions")
                    .copied()
                    .unwrap_or(categories.host),
                names.detail(marker.detail).unwrap_or_default().to_owned(),
            ),
        };
        let timing = if marker.start_ns == marker.end_ns {
            MarkerTiming::Instant(Timestamp::from_nanos_since_reference(marker.start_ns))
        } else {
            MarkerTiming::Interval(
                Timestamp::from_nanos_since_reference(marker.start_ns),
                Timestamp::from_nanos_since_reference(marker.end_ns),
            )
        };
        let vm_marker = VmMarker {
            name: profile.intern_string(&name),
            category,
            detail: profile.intern_string(&detail),
        };
        profile.add_marker(thread, timing, vm_marker);
    }
    iterations
}

/// A synthetic thread with every iteration's samples re-based to the iteration's start.
fn add_folded_iterations(
    profile: &mut Profile,
    process: fxprof_processed_profile::ProcessHandle,
    categories: &Categories,
    capture: &Capture,
    resolved: &ResolvedThread<'_>,
    iterations: &[(u64, u64)],
) -> ThreadHandle {
    let thread = resolved.thread;
    let handle = profile.add_thread(
        process,
        thread.tid,
        Timestamp::from_nanos_since_reference(0),
        false,
    );
    profile.set_thread_name(
        handle,
        &format!("{} iterations (×{})", thread.name, iterations.len()),
    );
    let stacks: Vec<Option<StackHandle>> = resolved
        .stacks
        .iter()
        .map(|stack| intern_stack(profile, handle, categories, stack))
        .collect();
    let mut samples = cpu_samples(capture, resolved, |time| {
        iterations
            .iter()
            .find(|&&(start, end)| (start..end).contains(&time))
            .map(|&(start, _)| time - start)
    });
    samples.sort_by_key(|sample| sample.time);
    add_samples(profile, handle, &stacks, &samples);
    for (index, &(start, end)) in iterations.iter().enumerate() {
        let marker = VmMarker {
            name: profile.intern_string("Iteration"),
            category: categories.host,
            detail: profile.intern_string(&format!("#{}", index + 1)),
        };
        profile.add_marker(
            handle,
            MarkerTiming::Interval(
                Timestamp::from_nanos_since_reference(0),
                Timestamp::from_nanos_since_reference(end - start),
            ),
            marker,
        );
    }
    handle
}

fn intern_stack(
    profile: &mut Profile,
    thread: ThreadHandle,
    categories: &Categories,
    stack: &[Entry],
) -> Option<StackHandle> {
    let frames = stack_frames(profile, categories, stack);
    profile.intern_stack_frames(thread, frames.into_iter())
}

fn stack_frames(profile: &mut Profile, categories: &Categories, stack: &[Entry]) -> Vec<FrameInfo> {
    let mut context = None;
    stack
        .iter()
        .map(|entry| {
            if entry.kind.is_entry() || matches!(entry.kind, Kind::Activity(_)) {
                context = Some(entry.kind);
            }
            let (category_pair, flags) = categories.of(entry.kind, context);
            FrameInfo {
                frame: Frame::Label(profile.intern_string(&entry.name)),
                category_pair,
                flags,
            }
        })
        .collect()
}

/// A synthetic thread of allocation samples or of one kind of event.
struct EventTrack {
    /// Thread-name suffix, such as `cache misses`.
    label: String,
    weight_type: WeightType,
    /// `(time, stack index, leaf frame name, weight)`.
    records: Vec<(u64, usize, String, i32)>,
}

/// The allocation and event tracks of one thread, leaving out empty ones.
fn event_tracks(resolved: &ResolvedThread<'_>, names: &Names<'_>) -> Vec<EventTrack> {
    let thread = resolved.thread;
    let mut tracks = Vec::new();
    if !thread.allocations.is_empty() {
        let records = thread
            .allocations
            .iter()
            .zip(&resolved.allocation_stacks)
            .map(|(sample, &stack)| {
                let detail = names.detail(sample.3).unwrap_or("(unknown type)");
                let bytes = sample.1.min(i32::MAX as u64) as i32;
                (sample.0, stack, format!("new {detail}"), bytes)
            })
            .collect();
        tracks.push(EventTrack {
            label: "allocated bytes".into(),
            weight_type: WeightType::Bytes,
            records,
        });
    }
    let mut kinds: Vec<u8> = thread.events.iter().map(|event| event.1).collect();
    kinds.sort_unstable();
    kinds.dedup();
    for kind in kinds {
        let records = thread
            .events
            .iter()
            .zip(&resolved.event_stacks)
            .filter(|(event, _)| event.1 == kind)
            .map(|(event, &stack)| {
                let leaf = event_leaf(names.event_kind(kind), names.detail(event.2));
                (event.0, stack, leaf, 1)
            })
            .collect();
        tracks.push(EventTrack {
            label: event_label(names.event_kind(kind)),
            weight_type: WeightType::Samples,
            records,
        });
    }
    tracks
}

fn add_event_track(
    profile: &mut Profile,
    process: fxprof_processed_profile::ProcessHandle,
    categories: &Categories,
    resolved: &ResolvedThread<'_>,
    track: &EventTrack,
) -> ThreadHandle {
    let thread = resolved.thread;
    let handle = profile.add_thread(
        process,
        thread.tid,
        Timestamp::from_nanos_since_reference(thread.registered_ns),
        false,
    );
    profile.set_thread_name(handle, &format!("{} {}", thread.name, track.label));
    profile.set_thread_samples_weight_type(handle, track.weight_type.clone());
    let mut stacks: HashMap<(usize, &str), Option<StackHandle>> = HashMap::new();
    for (time, stack, leaf, weight) in &track.records {
        let handle_stack = *stacks.entry((*stack, leaf.as_str())).or_insert_with(|| {
            let mut frames = stack_frames(profile, categories, &resolved.stacks[*stack]);
            // The leaf takes its caller's category, so a track's categories split its bytes or
            // events by VM category the way the CPU track splits time.
            let category_pair = frames
                .last()
                .map_or(categories.host.into(), |frame| frame.category_pair);
            frames.push(FrameInfo {
                frame: Frame::Label(profile.intern_string(leaf)),
                category_pair,
                flags: FrameFlags::IS_RELEVANT_FOR_JS,
            });
            profile.intern_stack_frames(handle, frames.into_iter())
        });
        profile.add_sample(
            handle,
            Timestamp::from_nanos_since_reference(*time),
            handle_stack,
            CpuDelta::ZERO,
            *weight,
        );
    }
    handle
}

fn product_name(capture: &Capture) -> String {
    let command = &capture.header.command;
    let target = command
        .iter()
        .skip(1)
        .find(|arg| !arg.starts_with('-'))
        .or(command.first());
    match target {
        Some(target) => format!(
            "dotnet-rs {}",
            target.rsplit('/').next().unwrap_or(target.as_str())
        ),
        None => "dotnet-rs".into(),
    }
}
