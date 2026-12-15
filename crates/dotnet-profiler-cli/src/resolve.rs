//! Turns a capture's per-thread stack tables into named mixed stacks.
//!
//! A resolved stack is root first: activities that enclose the guest region, guest method frames
//! and native activations, then the entry the thread was executing (an opcode, a driver
//! transition, driver code or host code), then the Rust frames under that entry with the
//! activities that were open among them. Two rewrites make the Rust part readable:
//!
//! - **Plumbing.** The outermost native address lies in the function that owns the anchor
//!   (`step_normal`, or the function `drive_segment` was inlined into). Its inline chain repeats
//!   what the VM entry already says, so the chain is cut after its last plumbing frame. Under a
//!   transition the cut is at the last plumbing frame anywhere in the first run of Rust frames:
//!   between publishing a transition and its own publication, `step_normal` runs under the
//!   transition's anchor.
//! - **Collapse.** A run of consecutive frames outside the workspace (std, hashbrown, libc) is
//!   kept as its outermost frame, the call the VM made. Drop glue for a workspace type ends a
//!   run: a VM's teardown can run entirely through it, and would otherwise fold into the
//!   process's start-up frames as `_start`. `--all-rust-frames` keeps every frame. An activity
//!   ends a run.
//!
//! Off-CPU, allocation and event stacks were captured by the profiler itself, in ordinary code,
//! so their innermost `dotnet_profiler` frames are dropped.

use std::collections::HashMap;
use std::rc::Rc;

use dotnet_profiler::format::{Capture, DETAIL_TEXT, Frame, Thread};

use crate::symbols::Symbolizer;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    /// A managed method.
    Guest,
    /// A native activation: Rust code running a managed method between two guest frames.
    Activation,
    /// Guest frames omitted because the stack exceeded the shadow capacity.
    Overflow,
    /// The instruction executing in the top guest frame.
    Opcode,
    /// A driver transition other than an instruction.
    Transition,
    /// Driver code between steps.
    Driver,
    /// The scheduler parked on the guest wait above it.
    Parked,
    /// Code outside any execution segment.
    Host,
    /// VM work on behalf of the frames above it; indexes `Capture::activities`.
    Activity(u8),
    /// A Rust (or other native) function.
    Rust,
}

impl Kind {
    /// Whether this kind is a VM entry: the leaf of the VM stack, which the Rust frames below it
    /// are attributed to.
    pub fn is_entry(self) -> bool {
        matches!(
            self,
            Kind::Opcode | Kind::Transition | Kind::Driver | Kind::Parked | Kind::Host
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Entry {
    pub kind: Kind,
    pub name: Rc<str>,
}

/// One thread's records with resolved stacks.
pub struct ResolvedThread<'a> {
    pub thread: &'a Thread,
    /// Resolved stack of each sample, root first; indexes into `stacks`.
    pub sample_stacks: Vec<usize>,
    /// Resolved stack of each off-CPU interval; indexes into `stacks`.
    pub off_cpu_stacks: Vec<usize>,
    /// Resolved stack of each allocation sample; indexes into `stacks`.
    pub allocation_stacks: Vec<usize>,
    /// Resolved stack of each event; indexes into `stacks`.
    pub event_stacks: Vec<usize>,
    pub stacks: Vec<Rc<[Entry]>>,
}

pub struct Options {
    pub all_rust_frames: bool,
}

/// Counts of anomalies found while resolving, for the quality report.
#[derive(Default)]
pub struct ResolveQuality {
    /// VM-entry samples with more than one native frame whose outermost chain contained no
    /// plumbing frame to cut at, which means the walk did not end at the anchor function. A
    /// lone leaf without plumbing is expected: a direct callee of `step_normal` caught in its
    /// prologue has not pushed its frame record yet.
    pub uncut_roots: u64,
    /// Opcode samples with a plumbing frame left among the spliced Rust frames, which means an
    /// anchor was wrong.
    pub plumbing_left: u64,
    /// Samples whose top guest frame has no opcode or transition leaf.
    pub publication_gaps: u64,
}

/// Function-name fragments that identify the VM's own driver plumbing.
const PLUMBING: &[&str] = &[
    "::step_normal",
    "::run_instruction_burst",
    "::drive_segment",
    "dispatch::DriverHost>::driver_",
    "InstructionRegistry::dispatch",
    "dispatch_monomorphic",
    "ExecutionEngine::run_outcome",
    "ExecutionEngine::step_outcome",
    "Executor::run_inner",
];

pub fn is_plumbing(name: &str) -> bool {
    PLUMBING.iter().any(|fragment| name.contains(fragment))
}

/// Whether a demangled name belongs to a workspace crate (or `dotnetdll` and `gc_arena`, which
/// the VM's hot paths live in).
pub fn is_workspace(name: &str) -> bool {
    let name = name.trim_start_matches(['<', '&', '*', '(', '[']);
    let name = name
        .strip_prefix("mut ")
        .or_else(|| name.strip_prefix("const "))
        .or_else(|| name.strip_prefix("dyn "))
        .unwrap_or(name);
    name.starts_with("dotnet") || name.starts_with("gc_arena")
}

/// Whether a demangled name is the profiler's own code, as at the leaf of an off-CPU stack.
fn is_profiler(name: &str) -> bool {
    let name = name.trim_start_matches(['<', '&']);
    name.starts_with("dotnet_profiler")
        || name.starts_with("core::ptr::drop_in_place<dotnet_profiler")
}

/// Whether a name belongs to the profiler or to the VM's publication module, which only calls
/// into the profiler and back through `describe`.
fn is_publication(name: &str) -> bool {
    is_profiler(name)
        || name
            .trim_start_matches(['<', '&'])
            .starts_with("dotnet_vm::dispatch::profile::")
}

/// Removes profiler frames that the line tables, not calls, put into a native run.
///
/// Publication and activity openers are inlined just before the call they precede, and LLVM
/// sometimes gives that call their debug location, so the call's inline chain ends in profiler
/// frames and the std code inlined into them. The profiler calls back into workspace code only
/// through closures it is handed, so a profiler frame whose next workspace frame outside the
/// profiler is any other workspace function did not call it: the frames from it up to that
/// function are dropped.
fn drop_misattributed(stack: Vec<Entry>) -> Vec<Entry> {
    let skipped = |entry: &Entry| {
        entry.kind == Kind::Rust && (!is_workspace(&entry.name) || is_publication(&entry.name))
    };
    let mut keep = vec![true; stack.len()];
    let mut index = 0;
    while index < stack.len() {
        let entry = &stack[index];
        if entry.kind == Kind::Rust && is_publication(&entry.name) {
            let next = index
                + 1
                + stack[index + 1..]
                    .iter()
                    .take_while(|entry| skipped(entry))
                    .count();
            if let Some(callee) = stack.get(next)
                && callee.kind == Kind::Rust
                && !is_publication(&callee.name)
                && !callee.name.contains("{{closure}}")
            {
                keep[index..next].fill(false);
                index = next;
                continue;
            }
        }
        index += 1;
    }
    let mut keep = keep.into_iter();
    stack
        .into_iter()
        .filter(|_| keep.next().unwrap_or(true))
        .collect()
}

pub fn resolve<'a>(
    capture: &'a Capture,
    symbols: &mut Symbolizer<'_>,
    options: &Options,
    quality: &mut ResolveQuality,
) -> Vec<ResolvedThread<'a>> {
    let mut names = Names::new(capture);
    capture
        .threads
        .iter()
        .map(|thread| {
            let mut by_node: HashMap<(u32, bool), usize> = HashMap::new();
            let mut stacks = Vec::new();
            // `recorded_by_profiler`: the stack was captured in ordinary code by the profiler.
            let mut intern = |node: u32,
                              recorded_by_profiler: bool,
                              quality: &mut ResolveQuality| {
                *by_node
                    .entry((node, recorded_by_profiler))
                    .or_insert_with(|| {
                        let mut stack =
                            resolve_stack(thread, node, &mut names, symbols, options, quality);
                        if recorded_by_profiler {
                            let keep = stack.len()
                                - stack
                                    .iter()
                                    .rev()
                                    .take_while(|e| e.kind == Kind::Rust && is_profiler(&e.name))
                                    .count();
                            stack.truncate(keep);
                        }
                        stacks.push(Rc::<[Entry]>::from(stack));
                        stacks.len() - 1
                    })
            };
            let sample_stacks = thread
                .samples
                .iter()
                .map(|sample| intern(sample.2, false, quality))
                .collect::<Vec<_>>();
            // Resolve quality counts describe samples only.
            let off_cpu_stacks = thread
                .off_cpu
                .iter()
                .map(|interval| intern(interval.2, true, &mut ResolveQuality::default()))
                .collect();
            let allocation_stacks = thread
                .allocations
                .iter()
                .map(|allocation| intern(allocation.4, true, &mut ResolveQuality::default()))
                .collect();
            let event_stacks = thread
                .events
                .iter()
                .map(|event| intern(event.3, true, &mut ResolveQuality::default()))
                .collect();
            // Quality counts are per sample, not per distinct stack.
            for &index in &sample_stacks {
                count_sample_quality(&stacks[index], quality);
            }
            ResolvedThread {
                thread,
                sample_stacks,
                off_cpu_stacks,
                allocation_stacks,
                event_stacks,
                stacks,
            }
        })
        .collect()
}

fn count_sample_quality(stack: &[Entry], quality: &mut ResolveQuality) {
    let Some(entry) = stack.iter().position(|e| e.kind.is_entry()) else {
        quality.publication_gaps += 1;
        return;
    };
    let first_run = stack[entry + 1..]
        .iter()
        .take_while(|e| e.kind == Kind::Rust);
    if stack[entry].kind == Kind::Opcode && first_run.clone().any(|e| is_plumbing(&e.name)) {
        quality.plumbing_left += 1;
    }
}

/// One run of native addresses (root first) between two VM frames.
struct NativeRun {
    addresses: Vec<u64>,
}

enum Item {
    Vm(Entry),
    Native(NativeRun),
}

fn resolve_stack(
    thread: &Thread,
    leaf: u32,
    names: &mut Names<'_>,
    symbols: &mut Symbolizer<'_>,
    options: &Options,
    quality: &mut ResolveQuality,
) -> Vec<Entry> {
    let mut raw = Vec::new();
    let mut node = Some(leaf);
    while let Some(index) = node {
        let stack_node = thread.stacks[index as usize];
        raw.push(thread.frames[stack_node.1 as usize]);
        node = stack_node.0;
    }
    raw.reverse();

    let mut items: Vec<Item> = Vec::new();
    let mut entry_kind = None;
    for frame in raw {
        match frame {
            Frame::Native { addr } => match items.last_mut() {
                Some(Item::Native(run)) => run.addresses.push(addr),
                _ => items.push(Item::Native(NativeRun {
                    addresses: vec![addr],
                })),
            },
            other => {
                let entry = names.entry(other);
                if entry.kind.is_entry() {
                    entry_kind = Some(entry.kind);
                }
                items.push(Item::Vm(entry));
            }
        }
    }

    let mut out = Vec::new();
    let mut first_run = true;
    for item in items {
        match item {
            Item::Vm(entry) => out.push(entry),
            Item::Native(run) => {
                let mut rust: Vec<Rc<str>> = Vec::new();
                let mut cut = None;
                for (position, &addr) in run.addresses.iter().enumerate() {
                    let chain = symbols.resolve(addr);
                    if first_run {
                        let plumbing = chain.iter().rposition(|name| is_plumbing(name));
                        match (entry_kind, position, plumbing) {
                            (Some(Kind::Opcode | Kind::Driver), 0, Some(last))
                            | (Some(Kind::Transition), _, Some(last)) => {
                                cut = Some(rust.len() + last + 1);
                            }
                            (Some(Kind::Opcode | Kind::Driver | Kind::Transition), 0, None)
                                if run.addresses.len() > 1 =>
                            {
                                quality.uncut_roots += 1;
                            }
                            _ => {}
                        }
                    }
                    rust.extend(chain.iter().cloned());
                }
                first_run = false;
                let rust = rust.split_off(cut.unwrap_or(0));
                let rust = if options.all_rust_frames {
                    rust
                } else {
                    collapse_outside(rust)
                };
                out.extend(rust.into_iter().map(|name| Entry {
                    kind: Kind::Rust,
                    name,
                }));
            }
        }
    }
    drop_misattributed(out)
}

/// Keeps the outermost frame of each run of frames outside the workspace (see the module
/// documentation). Drop glue for a workspace type counts as inside.
fn collapse_outside(rust: Vec<Rc<str>>) -> Vec<Rc<str>> {
    let mut previous_outside = false;
    rust.into_iter()
        .filter(|name| {
            let outside = !is_workspace(name) && !is_workspace_drop(name);
            let keep = !(outside && previous_outside);
            previous_outside = outside;
            keep
        })
        .collect()
}

/// Drop glue for a type that names a workspace crate anywhere in it:
/// `core::ptr::drop_in_place<alloc::sync::Arc<dotnet_vm::state::SharedGlobalState>>`.
fn is_workspace_drop(name: &str) -> bool {
    name.trim_start_matches(['<', '&'])
        .strip_prefix("core::ptr::drop_in_place<")
        .is_some_and(|dropped| dropped.contains("dotnet") || dropped.contains("gc_arena"))
}

/// The plural label of an event kind, for track and table titles.
pub fn event_label(kind: &str) -> String {
    match kind {
        "CacheMiss" => "cache misses".into(),
        "TypeLoad" => "type loads".into(),
        other => format!("{other} events"),
    }
}

/// The leaf frame naming an event's detail: `miss layout`, `load System.String`.
pub fn event_leaf(kind: &str, detail: Option<&str>) -> String {
    let verb = match kind {
        "CacheMiss" => "miss",
        "TypeLoad" => "load",
        other => other,
    };
    match detail {
        Some(detail) => format!("{verb} {detail}"),
        None => verb.to_owned(),
    }
}

/// Names for the capture's non-native frames.
pub struct Names<'a> {
    capture: &'a Capture,
    cache: HashMap<Frame, Entry>,
}

impl<'a> Names<'a> {
    pub fn new(capture: &'a Capture) -> Self {
        Self {
            capture,
            cache: HashMap::new(),
        }
    }

    fn method(&self, id: u32) -> &'a str {
        id.checked_sub(1)
            .and_then(|index| self.capture.methods.get(index as usize))
            .map_or("<method interned before recording>", |method| {
                method.name.as_str()
            })
    }

    /// The text of a marker or activity detail, if it has one.
    pub fn detail(&self, detail: u32) -> Option<&'a str> {
        if detail & DETAIL_TEXT != 0 {
            self.capture
                .texts
                .get((detail & !DETAIL_TEXT) as usize)
                .map(String::as_str)
        } else if detail != 0 {
            Some(self.method(detail))
        } else {
            None
        }
    }

    pub fn phase(&self, phase: u8) -> &'a str {
        self.capture
            .phases
            .get(usize::from(phase))
            .map_or("<unknown phase>", String::as_str)
    }

    pub fn activity_category(&self, kind: u8) -> &'a str {
        self.capture
            .activities
            .get(usize::from(kind))
            .map_or("<unknown activity>", |activity| activity.category.as_str())
    }

    pub fn event_kind(&self, kind: u8) -> &'a str {
        self.capture
            .event_kinds
            .get(usize::from(kind))
            .map_or("<unknown event>", String::as_str)
    }

    pub fn activity(&self, kind: u8) -> &'a str {
        self.capture
            .activities
            .get(usize::from(kind))
            .map_or("<unknown activity>", |activity| activity.name.as_str())
    }

    fn entry(&mut self, frame: Frame) -> Entry {
        if let Some(entry) = self.cache.get(&frame) {
            return entry.clone();
        }
        let (kind, name): (Kind, String) = match frame {
            Frame::Guest { method } => (Kind::Guest, self.method(method).to_owned()),
            Frame::Activation { method, kind } => {
                let kind = self
                    .capture
                    .activation_kinds
                    .get(usize::from(kind))
                    .map_or("native", String::as_str);
                (
                    Kind::Activation,
                    format!("{} [{kind}]", self.method(method)),
                )
            }
            Frame::Opcode { method, ip } => {
                let opcode = method
                    .checked_sub(1)
                    .and_then(|index| self.capture.methods.get(index as usize))
                    .and_then(|method| method.opcodes.get(ip as usize))
                    .and_then(|&opcode| self.capture.opcodes.get(usize::from(opcode)));
                let name = match opcode {
                    Some(opcode) => format!("[{opcode}]"),
                    None => format!("[il {ip}]"),
                };
                (Kind::Opcode, name)
            }
            Frame::Transition => (Kind::Transition, "[transition]".into()),
            Frame::Driver => (Kind::Driver, "[driver]".into()),
            Frame::Parked => (Kind::Parked, "[parked]".into()),
            Frame::Host => (Kind::Host, "[host]".into()),
            Frame::Overflow => (Kind::Overflow, "[guest frames omitted]".into()),
            Frame::Activity { kind, detail } => {
                let name = self.activity(kind);
                let name = match self.detail(detail) {
                    Some(detail) => format!("<{name}> {detail}"),
                    None => format!("<{name}>"),
                };
                (Kind::Activity(kind), name)
            }
            Frame::Native { addr } => (Kind::Rust, format!("{addr:#x}")),
        };
        let entry = Entry {
            kind,
            name: Rc::from(name),
        };
        self.cache.insert(frame, entry.clone());
        entry
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stack(frames: &[(Kind, &str)]) -> Vec<Entry> {
        frames
            .iter()
            .map(|&(kind, name)| Entry {
                kind,
                name: Rc::from(name),
            })
            .collect()
    }

    fn names(stack: &[Entry]) -> Vec<&str> {
        stack.iter().map(|entry| &*entry.name).collect()
    }

    #[test]
    fn workspace_drop_glue_ends_a_collapsed_run() {
        // A cold VM's teardown: no frame between `_start` and libc names a workspace crate, but
        // the drop glue names the workspace types it drops.
        let frames: Vec<Rc<str>> = [
            "_start",
            "__libc_start_main",
            "std::rt::lang_start_internal",
            "core::ptr::drop_in_place<dotnet_benchmarks::BenchmarkExecutor>",
            "core::ptr::drop_in_place<alloc::sync::Arc<dotnet_vm::state::SharedGlobalState>>",
            "<alloc::sync::Arc<T,A> as core::ops::drop::Drop>::drop",
            "alloc::sync::Arc<T,A>::drop_slow",
            "core::ptr::drop_in_place<dotnet_vm::state::SharedGlobalState>",
            "core::ptr::drop_in_place<hashbrown::raw::inner::RawTable<(usize,u8)>>",
            "__GI___libc_free",
        ]
        .into_iter()
        .map(Rc::from)
        .collect();
        let collapsed = collapse_outside(frames);
        let collapsed: Vec<&str> = collapsed.iter().map(|name| &**name).collect();
        assert_eq!(
            collapsed,
            [
                "_start",
                "core::ptr::drop_in_place<dotnet_benchmarks::BenchmarkExecutor>",
                "core::ptr::drop_in_place<alloc::sync::Arc<dotnet_vm::state::SharedGlobalState>>",
                "<alloc::sync::Arc<T,A> as core::ops::drop::Drop>::drop",
                "core::ptr::drop_in_place<dotnet_vm::state::SharedGlobalState>",
                "core::ptr::drop_in_place<hashbrown::raw::inner::RawTable<(usize,u8)>>",
            ]
        );
    }

    #[test]
    fn misattributed_publication_frames_are_dropped_down_to_their_callee() {
        let dropped = drop_misattributed(stack(&[
            (Kind::Opcode, "[IsInstance]"),
            (Kind::Rust, "dotnet_vm::dispatch::profile::instruction"),
            (Kind::Rust, "dotnet_profiler::imp::frame_address"),
            (Kind::Rust, "core::hint::black_box"),
            (
                Kind::Rust,
                "dotnet_vm::instructions::objects::casting::isinst",
            ),
            (Kind::Rust, "alloc::sync::Arc<T>::clone"),
        ]));
        assert_eq!(
            names(&dropped),
            [
                "[IsInstance]",
                "dotnet_vm::instructions::objects::casting::isinst",
                "alloc::sync::Arc<T>::clone",
            ]
        );
    }

    #[test]
    fn profiler_work_and_closure_callbacks_are_kept() {
        let frames = [
            (Kind::Opcode, "[Call]"),
            (Kind::Rust, "dotnet_vm::dispatch::profile::instruction"),
            (Kind::Rust, "dotnet_profiler::imp::guest::republish"),
            (Kind::Rust, "dotnet_vm::dispatch::profile::describe"),
            (Kind::Rust, "dotnet_profiler::imp::intern_method_keyed"),
            (Kind::Rust, "dotnet_vm::profiler_method::{{closure}}"),
            (Kind::Rust, "core::hash::BuildHasher::hash_one"),
        ];
        assert_eq!(drop_misattributed(stack(&frames)), stack(&frames));
        let leaf = [
            (Kind::Opcode, "[Call]"),
            (Kind::Rust, "dotnet_profiler::imp::activity"),
            (Kind::Rust, "std::thread::local::LocalKey<T>::with"),
        ];
        assert_eq!(drop_misattributed(stack(&leaf)), stack(&leaf));
    }
}
