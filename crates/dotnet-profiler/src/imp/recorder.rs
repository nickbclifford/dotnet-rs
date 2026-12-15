//! Capture lifecycle, name interning, counters, the drain thread and the capture writer.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{CStr, c_int, c_void};
use std::hash::{BuildHasherDefault, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use super::shadow::ACTIVATION_POSITION;
use super::signal::{self, FLAG_ACTIVITY_OVERFLOW, FLAG_BROKEN, FLAG_DRIVER, FLAG_HOST};
use super::signal::{FLAG_NATIVE_TRUNCATED, FLAG_OVERFLOW, FLAG_PARKED, FLAG_TRANSITION};
use super::signal::{HEADER_WORDS, RecordKind, SPLIT_ENCLOSING};
use super::{Detail, MethodId, ThreadProfile};
use crate::format;

/// Set while a capture is recording; read without locking on every interning call.
static RECORDING: AtomicBool = AtomicBool::new(false);

static CAPTURE: Mutex<Capture> = Mutex::new(Capture::Unconfigured);

static NAMES: Mutex<Option<NameTable>> = Mutex::new(None);

/// Hashes a key that is already a [`key_of`](crate::key_of) hash by passing it through.
#[derive(Default)]
struct Prehashed(u64);

impl Hasher for Prehashed {
    fn write(&mut self, _: &[u8]) {
        unreachable!("keyed maps hold u64 keys");
    }

    fn write_u64(&mut self, key: u64) {
        self.0 = key;
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

type KeyedIds = HashMap<u64, u32, BuildHasherDefault<Prehashed>>;

thread_local! {
    /// Text details this thread has interned by key; see [`intern_keyed_text`].
    static KEYED_TEXTS: RefCell<KeyedIds> = RefCell::new(KeyedIds::default());
    /// Methods this thread has interned by key; see [`intern_method`].
    static KEYED_METHODS: RefCell<KeyedIds> = RefCell::new(KeyedIds::default());
}

const DRAIN_PERIOD: Duration = Duration::from_millis(10);

/// Default mean bytes between allocation samples on each thread.
const DEFAULT_ALLOCATION_INTERVAL: u64 = 16 * 1024;

/// Whether a capture is recording.
pub(crate) fn recording() -> bool {
    RECORDING.load(Ordering::Relaxed)
}

/// A process records at most one capture.
enum Capture {
    /// `DOTNET_RS_PROFILE` has not been read yet.
    Unconfigured,
    /// `DOTNET_RS_PROFILE` was unset or the recorder could not start.
    Disabled,
    Recording(Recorder),
    /// The capture ended; holds the written file, or `None` if writing failed.
    Finished(Option<PathBuf>),
}

struct Recorder {
    path: PathBuf,
    shared: Arc<Shared>,
    drain: JoinHandle<()>,
    start_unix_ns: u64,
}

/// State shared with the drain thread.
struct Shared {
    start_ns: u64,
    interval_ns: u64,
    max_samples: u64,
    /// Mean bytes between allocation samples; zero for none.
    allocation_interval: u64,
    stop: AtomicBool,
    registry: Mutex<Registry>,
    counters: Mutex<Counters>,
}

type CounterSource =
    Box<dyn Fn(&mut dyn FnMut(&'static str, &'static str, u64)) -> bool + Send + Sync>;

/// `(group, name)` of a counter track.
type CounterKey = (&'static str, &'static str);

/// Counter sources and the tracks built from them.
#[derive(Default)]
struct Counters {
    /// Each live source with the cumulative values it last reported.
    sources: Vec<(CounterSource, HashMap<CounterKey, u64>)>,
    tracks: Vec<format::Counter>,
    track_ids: HashMap<CounterKey, usize>,
}

impl Counters {
    /// Adds one sample to every track: the increase reported by live sources since their last
    /// report. A source that reports `false` is dropped without contributing.
    fn poll(&mut self, at: u64) {
        let mut increases: HashMap<CounterKey, u64> = HashMap::new();
        self.sources.retain_mut(|(source, last)| {
            let mut seen = Vec::new();
            let live = source(&mut |group, name, value| seen.push(((group, name), value)));
            if live {
                for (key, value) in seen {
                    let previous = last.insert(key, value).unwrap_or(0);
                    *increases.entry(key).or_default() += value.saturating_sub(previous);
                }
            }
            live
        });
        for (&(group, name), &increase) in &increases {
            if increase > 0 && !self.track_ids.contains_key(&(group, name)) {
                self.track_ids.insert((group, name), self.tracks.len());
                self.tracks.push(format::Counter {
                    group: group.to_owned(),
                    name: name.to_owned(),
                    samples: Vec::new(),
                });
            }
        }
        for (&key, &track) in &self.track_ids {
            let increase = increases.get(&key).copied().unwrap_or(0);
            self.tracks[track].samples.push((at, increase));
        }
    }
}

#[derive(Default)]
struct Registry {
    threads: Vec<ThreadEntry>,
    samples: u64,
    quality: format::Quality,
}

struct ThreadEntry {
    profile: Arc<ThreadProfile>,
    stacks: StackTable,
    samples: Vec<format::Sample>,
    off_cpu: Vec<format::OffCpu>,
    allocations: Vec<format::Allocation>,
    events: Vec<format::Event>,
    quality: format::ThreadQuality,
}

/// Lock that survives a panic in another holder: the profiler must never take the VM down.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|&v| v > 0)
}

/// Reads `DOTNET_RS_PROFILE` once and starts recording if it names an output file.
pub(crate) fn start_from_env() {
    let mut capture = lock(&CAPTURE);
    if !matches!(*capture, Capture::Unconfigured) {
        return;
    }
    *capture = match std::env::var_os("DOTNET_RS_PROFILE") {
        Some(path) if !path.is_empty() => match start(expand_path(&path)) {
            Ok(recorder) => Capture::Recording(recorder),
            Err(error) => {
                eprintln!("dotnet-profiler: not recording: {error}");
                Capture::Disabled
            }
        },
        _ => Capture::Disabled,
    };
}

/// Replaces `{pid}` in the configured path, so that test runners and benchmarks that start one
/// process per case write one capture each.
fn expand_path(path: &std::ffi::OsStr) -> PathBuf {
    match path.to_str() {
        Some(text) if text.contains("{pid}") => {
            PathBuf::from(text.replace("{pid}", &std::process::id().to_string()))
        }
        _ => PathBuf::from(path),
    }
}

fn start(path: PathBuf) -> Result<Recorder, String> {
    if !signal::install_handler() {
        return Err(format!(
            "installing the SIGPROF handler failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    let hz = env_u64("DOTNET_RS_PROFILE_HZ").unwrap_or(1000).min(100_000);
    let seconds = env_u64("DOTNET_RS_PROFILE_SECONDS").unwrap_or(60);
    // Zero is meaningful here: it turns allocation sampling off.
    let allocation_interval = std::env::var("DOTNET_RS_PROFILE_ALLOC_BYTES")
        .ok()
        .and_then(|value| value.trim().parse().ok())
        .unwrap_or(DEFAULT_ALLOCATION_INTERVAL);
    let shared = Arc::new(Shared {
        start_ns: signal::monotonic_ns(),
        interval_ns: 1_000_000_000 / hz,
        max_samples: hz.saturating_mul(seconds),
        allocation_interval,
        stop: AtomicBool::new(false),
        registry: Mutex::new(Registry::default()),
        counters: Mutex::new(Counters::default()),
    });
    *lock(&NAMES) = Some(NameTable::default());
    let drain_shared = Arc::clone(&shared);
    let drain = std::thread::Builder::new()
        .name("dotnet-profiler-drain".into())
        .spawn(move || drain_loop(&drain_shared))
        .map_err(|error| format!("starting the drain thread failed: {error}"))?;
    // SAFETY: F12.ProfilerProcessHooks — registered once, while starting the only capture under
    // the capture lock; `finish_at_exit` never unwinds and runs in ordinary context at exit.
    unsafe {
        libc::atexit(finish_at_exit);
    }
    RECORDING.store(true, Ordering::Release);
    Ok(Recorder {
        path,
        shared,
        drain,
        start_unix_ns: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos() as u64),
    })
}

extern "C" fn finish_at_exit() {
    let _ = std::panic::catch_unwind(finish);
}

/// Creates the calling thread's profile and adds it to the recording capture, if there is one.
pub(crate) fn attach_current_thread() -> Option<Arc<ThreadProfile>> {
    if !RECORDING.load(Ordering::Acquire) {
        return None;
    }
    let capture = lock(&CAPTURE);
    let Capture::Recording(recorder) = &*capture else {
        return None;
    };
    let shared = &recorder.shared;
    let thread = std::thread::current();
    let profile = Arc::new(ThreadProfile::new(
        thread.name().unwrap_or("unnamed").to_owned(),
        signal::monotonic_ns().saturating_sub(shared.start_ns),
        shared.allocation_interval,
    ));
    lock(&shared.registry).threads.push(ThreadEntry {
        profile: Arc::clone(&profile),
        stacks: StackTable::default(),
        samples: Vec::new(),
        off_cpu: Vec::new(),
        allocations: Vec::new(),
        events: Vec::new(),
        quality: format::ThreadQuality::default(),
    });
    Some(profile)
}

/// Arms the calling thread's timer. Called by the owner after publishing its profile.
pub(crate) fn start_timer(profile: &ThreadProfile) {
    let capture = lock(&CAPTURE);
    let Capture::Recording(recorder) = &*capture else {
        return;
    };
    match signal::create_timer(recorder.shared.interval_ns) {
        Ok(timer) => *lock(&profile.timer) = Some(timer),
        Err(error) => {
            lock(&recorder.shared.registry).quality.timer_failures += 1;
            eprintln!(
                "dotnet-profiler: thread {} not sampled: {error}",
                profile.tid
            );
        }
    }
}

impl ThreadProfile {
    /// Readies a profile from an earlier registration of this thread for reuse; `false` once
    /// the capture has stopped recording.
    pub(crate) fn mark_reregistered(&self) -> bool {
        let capture = lock(&CAPTURE);
        if !matches!(&*capture, Capture::Recording(_)) {
            return false;
        }
        self.unregistered_ns.store(0, Ordering::Relaxed);
        true
    }

    pub(crate) fn mark_unregistered(&self) {
        let capture = lock(&CAPTURE);
        if let Capture::Recording(recorder) = &*capture {
            let at = signal::monotonic_ns().saturating_sub(recorder.shared.start_ns);
            self.unregistered_ns.store(at, Ordering::Relaxed);
        }
    }
}

/// Ends the capture and writes it. Returns the written path; later calls return it again.
pub(crate) fn finish() -> Option<PathBuf> {
    let mut capture = lock(&CAPTURE);
    match std::mem::replace(&mut *capture, Capture::Disabled) {
        Capture::Recording(recorder) => {
            RECORDING.store(false, Ordering::Release);
            let written = recorder.finish();
            *capture = Capture::Finished(written.clone());
            written
        }
        Capture::Finished(path) => {
            *capture = Capture::Finished(path.clone());
            path
        }
        other => {
            *capture = other;
            None
        }
    }
}

impl Recorder {
    fn finish(self) -> Option<PathBuf> {
        let Self {
            path,
            shared,
            drain,
            start_unix_ns,
        } = self;
        for entry in &lock(&shared.registry).threads {
            entry.profile.stop_timer();
        }
        shared.stop.store(true, Ordering::Release);
        if drain.join().is_err() {
            eprintln!("dotnet-profiler: the drain thread panicked; the capture may be incomplete");
        }
        let capture = build(&shared, start_unix_ns);
        match write_capture(&path, &capture) {
            Ok(()) => {
                let samples: u64 = capture.threads.iter().map(|t| t.quality.samples).sum();
                eprintln!(
                    "dotnet-profiler: wrote {} ({samples} samples, {} threads)",
                    path.display(),
                    capture.threads.len()
                );
                Some(path)
            }
            Err(error) => {
                eprintln!(
                    "dotnet-profiler: writing {} failed: {error}",
                    path.display()
                );
                None
            }
        }
    }
}

fn build(shared: &Shared, start_unix_ns: u64) -> format::Capture {
    let end_ns = signal::monotonic_ns();
    let names = lock(&NAMES).take().unwrap_or_default();
    let counters = std::mem::take(&mut lock(&shared.counters).tracks);
    let mut registry = lock(&shared.registry);
    let mut quality = std::mem::take(&mut registry.quality);
    quality.handler_replaced = !signal::handler_installed();
    let threads = registry
        .threads
        .drain(..)
        .map(|mut entry| {
            entry.quality.dropped = entry.profile.dropped.load(Ordering::Relaxed);
            entry.quality.dropped_markers = entry.profile.dropped_markers.load(Ordering::Relaxed);
            entry.quality.dropped_events = entry.profile.dropped_events.load(Ordering::Relaxed);
            let unregistered = entry.profile.unregistered_ns.load(Ordering::Relaxed);
            let markers = std::mem::take(&mut *lock(&entry.profile.markers))
                .into_iter()
                .map(|marker| format::Marker {
                    start_ns: marker.start_ns.saturating_sub(shared.start_ns),
                    end_ns: marker.end_ns.saturating_sub(shared.start_ns),
                    ..marker
                })
                .collect();
            format::Thread {
                tid: entry.profile.tid,
                name: entry.profile.name.clone(),
                registered_ns: entry.profile.registered_ns,
                unregistered_ns: (unregistered != 0).then_some(unregistered),
                frames: entry.stacks.frames,
                stacks: entry.stacks.nodes,
                samples: entry.samples,
                off_cpu: entry.off_cpu,
                allocations: entry.allocations,
                events: entry.events,
                markers,
                quality: entry.quality,
            }
        })
        .collect();
    format::Capture {
        version: format::FORMAT_VERSION,
        header: format::Header {
            command: std::env::args().collect(),
            pid: std::process::id(),
            interval_ns: shared.interval_ns,
            allocation_interval_bytes: shared.allocation_interval,
            start_unix_ns,
            start_monotonic_ns: shared.start_ns,
            duration_ns: end_ns.saturating_sub(shared.start_ns),
            debug_assertions: cfg!(debug_assertions),
        },
        methods: names.methods,
        opcodes: names.opcodes.iter().map(|&name| name.to_owned()).collect(),
        activities: crate::Activity::ALL
            .iter()
            .map(|activity| format::ActivityInfo {
                name: activity.name().to_owned(),
                category: activity.category().name().to_owned(),
                off_cpu: activity.off_cpu(),
            })
            .collect(),
        activation_kinds: crate::ActivationKind::ALL
            .iter()
            .map(|kind| kind.name().to_owned())
            .collect(),
        phases: crate::HostPhase::ALL
            .iter()
            .map(|phase| phase.name().to_owned())
            .collect(),
        event_kinds: crate::EventKind::ALL
            .iter()
            .map(|kind| kind.name().to_owned())
            .collect(),
        texts: names.texts,
        objects: loaded_objects(),
        threads,
        counters,
        quality,
    }
}

fn write_capture(path: &Path, capture: &format::Capture) -> std::io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    let temporary = path.with_extension("partial");
    let mut out = std::io::BufWriter::new(std::fs::File::create(&temporary)?);
    serde_json::to_writer(&mut out, capture)?;
    out.flush()?;
    drop(out);
    std::fs::rename(&temporary, path)
}

fn drain_loop(shared: &Shared) {
    let mut scratch = Scratch::default();
    loop {
        std::thread::sleep(DRAIN_PERIOD);
        let stopping = shared.stop.load(Ordering::Acquire);
        drain_all(shared, &mut scratch);
        let at = signal::monotonic_ns().saturating_sub(shared.start_ns);
        lock(&shared.counters).poll(at);
        if stopping {
            return;
        }
    }
}

/// Buffers the drain thread reuses between periods.
#[derive(Default)]
struct Scratch {
    record: Vec<u64>,
    events: Vec<u64>,
    path: Vec<format::Frame>,
}

fn drain_all(shared: &Shared, scratch: &mut Scratch) {
    let Scratch {
        record,
        events,
        path,
    } = scratch;
    let mut registry = lock(&shared.registry);
    let Registry {
        threads,
        samples,
        quality,
    } = &mut *registry;
    for entry in threads.iter_mut() {
        let profile = Arc::clone(&entry.profile);
        profile.ring.drain(record, |record| {
            if *samples >= shared.max_samples {
                quality.sample_cap_reached = true;
                return;
            }
            *samples += 1;
            entry.add(record, shared, path);
        });
        profile
            .events
            .drain(events, |record| entry.add(record, shared, path));
    }
}

impl ThreadEntry {
    /// Decodes one record (see `signal::record`) into a sample, an off-CPU interval, an
    /// allocation sample or an event.
    fn add(&mut self, record: &[u64], shared: &Shared, path: &mut Vec<format::Frame>) {
        use format::Frame;
        let Some((header, rest)) = record.split_first_chunk::<HEADER_WORDS>() else {
            return;
        };
        let [
            flags,
            timestamp,
            payload0,
            payload1,
            payload2,
            top,
            guest_len,
            activity_len,
        ] = *header;
        let Some(kind) = RecordKind::of(flags) else {
            return;
        };
        let Some((guest, rest)) = rest.split_at_checked(guest_len as usize) else {
            return;
        };
        let Some((activities, native)) = rest.split_at_checked(2 * activity_len as usize) else {
            return;
        };
        let activities: Vec<(Frame, u64)> = activities
            .chunks_exact(2)
            .map(|pair| {
                let frame = Frame::Activity {
                    kind: (pair[0] >> 56) as u8,
                    detail: pair[0] as u32,
                };
                (frame, pair[1])
            })
            .collect();
        let (top_method, top_ip) = ((top >> 32) as u32, top as u32);

        if kind == RecordKind::Sample {
            let quality = &mut self.quality;
            quality.samples += 1;
            for (flag, counter) in [
                (FLAG_HOST, &mut quality.host),
                (FLAG_DRIVER, &mut quality.driver),
                (FLAG_OVERFLOW, &mut quality.overflowed),
                (FLAG_ACTIVITY_OVERFLOW, &mut quality.activity_overflowed),
                (FLAG_BROKEN, &mut quality.broken_chains),
                (FLAG_NATIVE_TRUNCATED, &mut quality.native_truncated),
            ] {
                if flags & flag != 0 {
                    *counter += 1;
                }
            }
        }

        path.clear();
        path.extend(
            activities
                .iter()
                .filter(|(_, split)| *split == SPLIT_ENCLOSING)
                .map(|(frame, _)| *frame),
        );
        if flags & FLAG_HOST != 0 {
            path.push(Frame::Host);
        } else {
            path.extend(guest.iter().map(|&word| {
                let method = (word >> 32) as u32;
                match (word as u32).checked_sub(ACTIVATION_POSITION) {
                    Some(kind) => Frame::Activation {
                        method,
                        kind: kind as u8,
                    },
                    None => Frame::Guest { method },
                }
            }));
            if flags & FLAG_OVERFLOW != 0 {
                path.push(Frame::Overflow);
                path.push(Frame::Guest { method: top_method });
            }
            let activation_on_top = matches!(path.last(), Some(Frame::Activation { .. }));
            path.push(if flags & FLAG_PARKED != 0 {
                Frame::Parked
            } else if flags & FLAG_DRIVER != 0 {
                Frame::Driver
            } else if flags & FLAG_TRANSITION != 0 || guest_len == 0 || activation_on_top {
                Frame::Transition
            } else {
                Frame::Opcode {
                    method: top_method,
                    ip: top_ip,
                }
            });
        }
        // Native frames are leaf first; each activity holds the `split` innermost of them.
        let mut outer_end = native.len();
        for &(frame, split) in activities
            .iter()
            .filter(|(_, split)| *split != SPLIT_ENCLOSING)
        {
            let split = (split as usize).min(outer_end);
            path.extend(
                native[split..outer_end]
                    .iter()
                    .rev()
                    .map(|&addr| Frame::Native { addr }),
            );
            path.push(frame);
            outer_end = split;
        }
        path.extend(
            native[..outer_end]
                .iter()
                .rev()
                .map(|&addr| Frame::Native { addr }),
        );

        let stack = self.stacks.intern(path);
        let at = timestamp.saturating_sub(shared.start_ns);
        match kind {
            RecordKind::Sample => self.samples.push(format::Sample(
                at,
                payload0.saturating_mul(shared.interval_ns),
                stack,
            )),
            RecordKind::OffCpu => self.off_cpu.push(format::OffCpu(
                at,
                payload0.saturating_sub(shared.start_ns),
                stack,
            )),
            RecordKind::Allocation => self.allocations.push(format::Allocation(
                at,
                payload0,
                payload1,
                payload2 as u32,
                stack,
            )),
            RecordKind::Event => {
                self.events
                    .push(format::Event(at, payload0 as u8, payload1 as u32, stack));
            }
        }
    }
}

#[derive(Default)]
struct StackTable {
    frames: Vec<format::Frame>,
    frame_ids: HashMap<format::Frame, u32>,
    nodes: Vec<format::StackNode>,
    node_ids: HashMap<(Option<u32>, u32), u32>,
}

impl StackTable {
    /// Interns `path` (root first) and returns its leaf node.
    fn intern(&mut self, path: &[format::Frame]) -> u32 {
        let mut parent = None;
        for frame in path {
            let next_frame = self.frames.len() as u32;
            let frame = *self.frame_ids.entry(*frame).or_insert_with(|| {
                self.frames.push(*frame);
                next_frame
            });
            let next_node = self.nodes.len() as u32;
            let node = *self.node_ids.entry((parent, frame)).or_insert_with(|| {
                self.nodes.push(format::StackNode(parent, frame));
                next_node
            });
            parent = Some(node);
        }
        // An empty path cannot occur: every sample has a leaf entry. Map it to a root anyway.
        parent.unwrap_or_else(|| self.intern(&[format::Frame::Host]))
    }
}

#[derive(Default)]
struct NameTable {
    ids: HashMap<String, u32>,
    methods: Vec<format::Method>,
    opcode_ids: HashMap<&'static str, u16>,
    opcodes: Vec<&'static str>,
    text_ids: HashMap<String, u32>,
    texts: Vec<String>,
}

impl NameTable {
    fn text(&mut self, text: String) -> Detail {
        let next = self.texts.len() as u32;
        let index = *self.text_ids.entry(text).or_insert_with_key(|text| {
            self.texts.push(text.clone());
            next
        });
        Detail(index | format::DETAIL_TEXT)
    }
}

pub(crate) fn intern_method<K, N, O, I>(key: K, name: N, opcodes: O) -> MethodId
where
    K: FnOnce() -> u64,
    N: FnOnce() -> String,
    O: FnOnce() -> I,
    I: Iterator<Item = &'static str>,
{
    if !RECORDING.load(Ordering::Relaxed) {
        return MethodId::UNKNOWN;
    }
    let key = key();
    if let Some(id) = KEYED_METHODS.with_borrow(|methods| methods.get(&key).copied()) {
        return MethodId(id);
    }
    let id = intern_named_method(name(), opcodes);
    if id != MethodId::UNKNOWN {
        KEYED_METHODS.with_borrow_mut(|methods| methods.insert(key, id.0));
    }
    id
}

/// Finds or adds the method called `name`, so that every thread and key that names it shares
/// one ID.
fn intern_named_method<O, I>(name: String, opcodes: O) -> MethodId
where
    O: FnOnce() -> I,
    I: Iterator<Item = &'static str>,
{
    let mut table = lock(&NAMES);
    let Some(table) = table.as_mut() else {
        return MethodId::UNKNOWN;
    };
    if let Some(&id) = table.ids.get(&name) {
        return MethodId(id);
    }
    let opcodes = opcodes()
        .map(|opcode| {
            let next = table.opcodes.len() as u16;
            *table.opcode_ids.entry(opcode).or_insert_with(|| {
                table.opcodes.push(opcode);
                next
            })
        })
        .collect();
    table.methods.push(format::Method {
        name: name.clone(),
        opcodes,
    });
    let id = table.methods.len() as u32;
    table.ids.insert(name, id);
    MethodId(id)
}

pub(crate) fn intern_text(name: impl FnOnce() -> String) -> Detail {
    if !RECORDING.load(Ordering::Relaxed) {
        return Detail::NONE;
    }
    let name = name();
    lock(&NAMES)
        .as_mut()
        .map_or(Detail::NONE, |table| table.text(name))
}

pub(crate) fn intern_keyed_text(key: u64, name: impl FnOnce() -> String) -> Detail {
    if !RECORDING.load(Ordering::Relaxed) {
        return Detail::NONE;
    }
    if let Some(index) = KEYED_TEXTS.with_borrow(|texts| texts.get(&key).copied()) {
        return Detail(index);
    }
    let detail = intern_text(name);
    if detail != Detail::NONE {
        KEYED_TEXTS.with_borrow_mut(|texts| texts.insert(key, detail.0));
    }
    detail
}

pub(crate) fn register_counters<F>(source: impl FnOnce() -> F)
where
    F: Fn(&mut dyn FnMut(&'static str, &'static str, u64)) -> bool + Send + Sync + 'static,
{
    if !RECORDING.load(Ordering::Acquire) {
        return;
    }
    let capture = lock(&CAPTURE);
    if let Capture::Recording(recorder) = &*capture {
        lock(&recorder.shared.counters)
            .sources
            .push((Box::new(source()), HashMap::new()));
    }
}

/// Every loaded object with its load bias and executable ranges.
fn loaded_objects() -> Vec<format::LoadedObject> {
    let mut objects: Vec<format::LoadedObject> = Vec::new();
    // SAFETY: F10.RawMemoryAccessValid — the callback receives `objects` as live, exclusive
    // storage of the type it casts back to, and only for the duration of this call.
    unsafe {
        libc::dl_iterate_phdr(Some(visit_object), (&raw mut objects).cast::<c_void>());
    }
    let executable = std::env::current_exe()
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    for object in &mut objects {
        if object.path.is_empty() {
            object.path.clone_from(&executable);
        }
    }
    objects.retain(|object| !object.ranges.is_empty());
    objects
}

extern "C" fn visit_object(
    info: *mut libc::dl_phdr_info,
    _size: libc::size_t,
    data: *mut c_void,
) -> c_int {
    // SAFETY: F10.RawMemoryAccessValid — `dl_iterate_phdr` passes a valid `dl_phdr_info` for the
    // duration of the callback.
    let info = unsafe { &*info };
    // SAFETY: F10.RawMemoryAccessValid — `loaded_objects` passed its live, exclusively borrowed
    // vector as `data`.
    let objects = unsafe { &mut *data.cast::<Vec<format::LoadedObject>>() };
    let path = if info.dlpi_name.is_null() {
        String::new()
    } else {
        // SAFETY: F10.RawMemoryAccessValid — a non-null `dlpi_name` is a NUL-terminated string
        // owned by the dynamic loader.
        unsafe { CStr::from_ptr(info.dlpi_name) }
            .to_string_lossy()
            .into_owned()
    };
    let headers = if info.dlpi_phdr.is_null() {
        &[][..]
    } else {
        // SAFETY: F10.RawMemoryAccessValid — `dlpi_phdr` points at `dlpi_phnum` program headers
        // owned by the dynamic loader.
        unsafe { std::slice::from_raw_parts(info.dlpi_phdr, usize::from(info.dlpi_phnum)) }
    };
    let ranges = headers
        .iter()
        .filter(|header| header.p_type == libc::PT_LOAD && header.p_flags & libc::PF_X != 0)
        .map(|header| {
            let start = info.dlpi_addr + header.p_vaddr;
            (start, start + header.p_memsz)
        })
        .collect();
    objects.push(format::LoadedObject {
        path,
        bias: info.dlpi_addr,
        ranges,
    });
    0
}
