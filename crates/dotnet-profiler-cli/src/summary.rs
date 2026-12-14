//! `dnprof summary`: fixed text tables for the terminal and for agents.
//!
//! Every share is of total sampled CPU time across threads.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;
use std::rc::Rc;

use dotnet_profiler::format::{Capture, MarkerKind};

use crate::resolve::{Entry, Kind, Names, ResolveQuality, ResolvedThread, is_workspace};

pub struct Options {
    pub top: usize,
    pub width: usize,
}

/// Accumulates CPU nanoseconds per key.
struct Tally<K>(HashMap<K, u64>);

impl<K: std::hash::Hash + Eq + Clone + Ord> Tally<K> {
    fn new() -> Self {
        Self(HashMap::new())
    }

    fn add(&mut self, key: K, ns: u64) {
        *self.0.entry(key).or_default() += ns;
    }

    fn get(&self, key: &K) -> u64 {
        self.0.get(key).copied().unwrap_or(0)
    }

    /// Keys by descending time, ties broken by key so output is stable.
    fn ranked(&self) -> Vec<(K, u64)> {
        let mut rows: Vec<_> = self.0.iter().map(|(k, &v)| (k.clone(), v)).collect();
        rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        rows
    }
}

pub fn render(
    capture: &Capture,
    threads: &[ResolvedThread<'_>],
    resolve_quality: &ResolveQuality,
    failed_objects: &[String],
    options: &Options,
) -> String {
    let mut out = String::new();
    let total: u64 = threads
        .iter()
        .flat_map(|t| t.thread.samples.iter())
        .map(|s| s.1)
        .sum();
    let samples: u64 = threads.iter().map(|t| t.thread.quality.samples).sum();
    let pct = |ns: u64| {
        if total == 0 {
            0.0
        } else {
            ns as f64 * 100.0 / total as f64
        }
    };
    let header = &capture.header;
    let _ = writeln!(
        out,
        "capture  {}  hz={}  duration={:.1}ms  threads={}  samples={}  cpu={:.1}ms",
        header.command.join(" "),
        1_000_000_000 / header.interval_ns.max(1),
        header.duration_ns as f64 / 1e6,
        threads.len(),
        samples,
        total as f64 / 1e6,
    );
    if header.debug_assertions {
        let _ = writeln!(
            out,
            "warning  debug_assertions build: timings are not representative"
        );
    }
    quality(
        &mut out,
        capture,
        threads,
        resolve_quality,
        failed_objects,
        samples,
    );

    let names = Names::new(capture);
    // Self time by VM entry, and the Rust leaf under each entry.
    let mut by_category = Tally::new();
    let mut activity_inclusive = Tally::new();
    let mut activity_callers = Tally::new();
    let mut activity_rust = Tally::new();
    let mut by_entry_kind = Tally::new();
    let mut by_entry = Tally::new();
    let mut hot_rust = Tally::new();
    let mut guest_inclusive = Tally::new();
    let mut guest_self = Tally::new();
    let mut rust_inclusive = Tally::new();
    let mut rust_self = Tally::new();
    let mut per_thread = Vec::new();
    for resolved in threads {
        let mut thread_total = 0;
        for (sample, &stack) in resolved.thread.samples.iter().zip(&resolved.sample_stacks) {
            let ns = sample.1;
            thread_total += ns;
            let stack = &resolved.stacks[stack];
            by_category.add(sample_category(stack, &names), ns);
            let mut seen = HashSet::new();
            for (at, e) in stack.iter().enumerate() {
                let Kind::Activity(kind) = e.kind else {
                    continue;
                };
                let name: Rc<str> = Rc::from(names.activity(kind));
                if seen.insert(kind) {
                    activity_inclusive.add(name.clone(), ns);
                    activity_callers.add((name.clone(), guest_caller(stack, at)), ns);
                }
                // Self time under the innermost activity only, so nested activities' Rust is
                // not counted twice.
                if innermost_activity(stack).is_some_and(|(inner, _)| inner == at) {
                    activity_rust.add((name, rust_leaf(&stack[at + 1..])), ns);
                }
            }
            let entry = stack.iter().position(|e| e.kind.is_entry());
            if let Some(entry) = entry {
                by_entry_kind.add(entry_group(stack[entry].kind), ns);
                by_entry.add(stack[entry].name.clone(), ns);
                hot_rust.add(
                    (stack[entry].name.clone(), rust_leaf(&stack[entry + 1..])),
                    ns,
                );
            }
            let mut seen = HashSet::new();
            for e in stack.iter().filter(|e| e.kind == Kind::Guest) {
                if seen.insert(&e.name) {
                    guest_inclusive.add(e.name.clone(), ns);
                }
            }
            if let Some(top) = stack.iter().rev().find(|e| e.kind == Kind::Guest) {
                guest_self.add(top.name.clone(), ns);
            }
            let mut seen = HashSet::new();
            for e in stack.iter().filter(|e| e.kind == Kind::Rust) {
                if seen.insert(&e.name) {
                    rust_inclusive.add(e.name.clone(), ns);
                }
            }
            if let Some(leaf) = stack.last().filter(|e| e.kind == Kind::Rust) {
                rust_self.add(leaf.name.clone(), ns);
            }
        }
        per_thread.push((resolved.thread, thread_total));
    }

    let _ = writeln!(
        out,
        "\nthreads                              samples      cpu    share"
    );
    for (thread, ns) in &per_thread {
        let name = format!("{} ({})", thread.name, thread.tid);
        let _ = writeln!(
            out,
            "  {:<34} {:>7} {:>7.1}ms {:>6.1}%",
            name,
            thread.quality.samples,
            *ns as f64 / 1e6,
            pct(*ns)
        );
    }

    let _ = writeln!(
        out,
        "\ncategory (innermost activity, else VM entry)   share"
    );
    for (category, ns) in by_category.ranked() {
        let _ = writeln!(out, "  {:<44} {:>6.1}%", short(&category, 44), pct(ns));
    }

    let _ = writeln!(
        out,
        "\nactivities (inclusive)                         share   top guest callers"
    );
    for (activity, ns) in activity_inclusive.ranked().into_iter().take(options.top) {
        let callers: Vec<_> = activity_callers
            .ranked()
            .into_iter()
            .filter(|((a, _), _)| *a == activity)
            .take(2)
            .map(|((_, caller), caller_ns)| format!("{} {:.1}", short(&caller, 44), pct(caller_ns)))
            .collect();
        let _ = writeln!(
            out,
            "  {:<44} {:>6.1}%   {}",
            activity,
            pct(ns),
            callers.join(" · ")
        );
    }

    let _ = writeln!(out, "\nhot Rust under innermost activity (self)");
    for ((activity, leaf), ns) in activity_rust.ranked().into_iter().take(options.top) {
        let _ = writeln!(
            out,
            "  {:<22} {:<w$} {:>6.1}%",
            short(&activity, 22),
            short(&leaf, options.width),
            pct(ns),
            w = options.width
        );
    }

    let _ = writeln!(
        out,
        "\nVM entry (self, with the Rust below it)        share"
    );
    for (group, ns) in by_entry_kind.ranked() {
        let _ = writeln!(out, "  {:<44} {:>6.1}%", group, pct(ns));
    }

    let _ = writeln!(
        out,
        "\ntop entries (inclusive of Rust below)          share   hottest Rust leaves"
    );
    for (entry, ns) in by_entry.ranked().into_iter().take(options.top) {
        let mut leaves: Vec<_> = hot_rust
            .ranked()
            .into_iter()
            .filter(|((e, _), _)| *e == entry)
            .take(2)
            .map(|((_, leaf), leaf_ns)| format!("{} {:.1}", short(&leaf, 48), pct(leaf_ns)))
            .collect();
        if leaves.is_empty() {
            leaves.push(String::new());
        }
        let _ = writeln!(
            out,
            "  {:<44} {:>6.1}%   {}",
            short(&entry, 44),
            pct(ns),
            leaves.join(" · ")
        );
    }

    let _ = writeln!(out, "\nhot Rust under VM entry (self)");
    for ((entry, leaf), ns) in hot_rust.ranked().into_iter().take(options.top) {
        let _ = writeln!(
            out,
            "  {:<22} {:<w$} {:>6.1}%",
            short(&entry, 22),
            short(&leaf, options.width),
            pct(ns),
            w = options.width
        );
    }

    let _ = writeln!(
        out,
        "\nRust functions                                 inclusive   self"
    );
    for (name, ns) in rust_inclusive
        .ranked()
        .into_iter()
        .filter(|(name, _)| is_workspace(name))
        .take(options.top)
    {
        let _ = writeln!(
            out,
            "  {:<w$} {:>6.1}% {:>6.1}%",
            short(&name, options.width + 23),
            pct(ns),
            pct(rust_self.get(&name)),
            w = options.width + 23
        );
    }

    let _ = writeln!(
        out,
        "\nguest methods                                  inclusive   self"
    );
    for (name, ns) in guest_inclusive.ranked().into_iter().take(options.top) {
        let _ = writeln!(
            out,
            "  {:<w$} {:>6.1}% {:>6.1}%",
            short(&name, options.width + 23),
            pct(ns),
            pct(guest_self.get(&name)),
            w = options.width + 23
        );
    }

    phases(&mut out, threads, &names);
    iterations(&mut out, threads, &names, options);
    off_cpu(&mut out, threads, options);
    markers(&mut out, threads, &names);
    counters(&mut out, capture, options);
    out
}

/// CPU time of `thread`'s samples in `[start, end)`.
fn cpu_between(resolved: &ResolvedThread<'_>, start: u64, end: u64) -> u64 {
    resolved
        .thread
        .samples
        .iter()
        .filter(|s| (start..end).contains(&s.0))
        .map(|s| s.1)
        .sum()
}

/// Host phases by thread, in order of first appearance: count, wall time and CPU time.
fn phases(out: &mut String, threads: &[ResolvedThread<'_>], names: &Names<'_>) {
    let mut rows: Vec<(&str, String, u64, u64, u64)> = Vec::new();
    for resolved in threads {
        let thread = format!("{} ({})", resolved.thread.name, resolved.thread.tid);
        for marker in &resolved.thread.markers {
            let MarkerKind::Phase(phase) = marker.kind else {
                continue;
            };
            let phase = names.phase(phase);
            let at = match rows.iter().position(|r| r.0 == phase && r.1 == thread) {
                Some(at) => at,
                None => {
                    rows.push((phase, thread.clone(), 0, 0, 0));
                    rows.len() - 1
                }
            };
            let row = &mut rows[at];
            row.2 += 1;
            row.3 += marker.end_ns - marker.start_ns;
            row.4 += cpu_between(resolved, marker.start_ns, marker.end_ns);
        }
    }
    if rows.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "\nhost phases                                    count       wall        cpu"
    );
    for (phase, thread, count, wall, cpu) in rows {
        let _ = writeln!(
            out,
            "  {:<12} {:<30} {:>6} {:>8.1}ms {:>8.1}ms",
            phase,
            short(&thread, 30),
            count,
            wall as f64 / 1e6,
            cpu as f64 / 1e6,
        );
    }
}

/// First iteration against the rest, per category: the first-use versus steady-state split.
fn iterations(
    out: &mut String,
    threads: &[ResolvedThread<'_>],
    names: &Names<'_>,
    options: &Options,
) {
    for resolved in threads {
        let iterations: Vec<(u64, u64)> = resolved
            .thread
            .markers
            .iter()
            .filter(|m| m.kind == MarkerKind::Iteration)
            .map(|m| (m.start_ns, m.end_ns))
            .collect();
        let Some(&(first_start, first_end)) = iterations.first() else {
            continue;
        };
        let mut first = Tally::new();
        let mut rest = Tally::new();
        let (mut first_total, mut rest_total) = (0, 0);
        for (sample, &stack) in resolved.thread.samples.iter().zip(&resolved.sample_stacks) {
            let Some(index) = iterations
                .iter()
                .position(|&(start, end)| (start..end).contains(&sample.0))
            else {
                continue;
            };
            let category = sample_category(&resolved.stacks[stack], names);
            if index == 0 {
                first.add(category, sample.1);
                first_total += sample.1;
            } else {
                rest.add(category, sample.1);
                rest_total += sample.1;
            }
        }
        let mut walls: Vec<u64> = iterations[1..].iter().map(|(s, e)| e - s).collect();
        walls.sort_unstable();
        let median = walls.get(walls.len() / 2).copied().unwrap_or(0);
        let _ = writeln!(
            out,
            "\niterations on {} ({}): {}  first wall={:.1}ms cpu={:.1}ms  later median wall={:.1}ms \
             cpu/iteration={:.1}ms",
            resolved.thread.name,
            resolved.thread.tid,
            iterations.len(),
            (first_end - first_start) as f64 / 1e6,
            first_total as f64 / 1e6,
            median as f64 / 1e6,
            rest_total as f64 / 1e6 / walls.len().max(1) as f64,
        );
        let _ = writeln!(
            out,
            "  category                                      first   later"
        );
        let share = |ns: u64, total: u64| ns as f64 * 100.0 / total.max(1) as f64;
        let mut keys: Vec<Rc<str>> = first.0.keys().chain(rest.0.keys()).cloned().collect();
        keys.sort_by(|a, b| rest.get(b).cmp(&rest.get(a)).then_with(|| a.cmp(b)));
        keys.dedup();
        for key in keys.into_iter().take(options.top) {
            let _ = writeln!(
                out,
                "  {:<44} {:>6.1}% {:>6.1}%",
                short(&key, 44),
                share(first.get(&key), first_total),
                share(rest.get(&key), rest_total),
            );
        }
    }
}

/// Wall time spent waiting, by the activity that waited and the guest code above it.
fn off_cpu(out: &mut String, threads: &[ResolvedThread<'_>], options: &Options) {
    let mut waits = Tally::new();
    let mut callers = Tally::new();
    let mut counts: HashMap<Rc<str>, u64> = HashMap::new();
    for resolved in threads {
        for (wait, &stack) in resolved.thread.off_cpu.iter().zip(&resolved.off_cpu_stacks) {
            let stack = &resolved.stacks[stack];
            // The activity frame's name carries its detail.
            let (activity, caller) = match innermost_activity(stack) {
                Some((at, _)) => (stack[at].name.clone(), guest_caller(stack, at)),
                None => (Rc::from("(no activity)"), Rc::from("(no guest frame)")),
            };
            let ns = wait.1.saturating_sub(wait.0);
            waits.add(activity.clone(), ns);
            callers.add((activity.clone(), caller), ns);
            *counts.entry(activity).or_default() += 1;
        }
    }
    if waits.0.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "\noff-CPU (wall)                                    total    count   top guest callers"
    );
    let callers = callers.ranked();
    for (activity, ns) in waits.ranked().into_iter().take(options.top) {
        let top: Vec<_> = callers
            .iter()
            .filter(|((a, _), _)| *a == activity)
            .take(2)
            .map(|((_, caller), caller_ns)| {
                format!("{} {:.1}ms", short(caller, 48), *caller_ns as f64 / 1e6)
            })
            .collect();
        let _ = writeln!(
            out,
            "  {:<44} {:>8.1}ms {:>7}   {}",
            short(&activity, 44),
            ns as f64 / 1e6,
            counts[&activity],
            top.join(" · "),
        );
    }
}

/// Marker counts and durations by kind, with the longest details.
fn markers(out: &mut String, threads: &[ResolvedThread<'_>], names: &Names<'_>) {
    let mut durations = Tally::new();
    let mut counts: HashMap<Rc<str>, u64> = HashMap::new();
    let mut details = Tally::new();
    for resolved in threads {
        for marker in &resolved.thread.markers {
            let kind: Rc<str> = match marker.kind {
                MarkerKind::Activity(kind) => Rc::from(names.activity(kind)),
                MarkerKind::Phase(_) | MarkerKind::Iteration => continue,
                MarkerKind::ExceptionThrown => Rc::from("ExceptionThrown"),
            };
            let duration = marker.end_ns - marker.start_ns;
            durations.add(kind.clone(), duration);
            *counts.entry(kind.clone()).or_default() += 1;
            if let Some(detail) = names.detail(marker.detail) {
                details.add((kind, Rc::<str>::from(detail)), duration.max(1));
            }
        }
    }
    if counts.is_empty() {
        return;
    }
    let _ = writeln!(
        out,
        "\nmarkers                                         count       wall   longest details"
    );
    for (kind, ns) in durations.ranked() {
        let longest: Vec<_> = details
            .ranked()
            .into_iter()
            .filter(|((k, _), _)| *k == kind)
            .take(2)
            .map(|((_, detail), detail_ns)| {
                format!("{} {:.1}ms", short(&detail, 36), detail_ns as f64 / 1e6)
            })
            .collect();
        let _ = writeln!(
            out,
            "  {:<44} {:>6} {:>8.1}ms   {}",
            kind,
            counts[&kind],
            ns as f64 / 1e6,
            longest.join(" · ")
        );
    }
}

/// Counter totals by group, each group's breakdown below it, largest first.
fn counters(out: &mut String, capture: &Capture, options: &Options) {
    struct Group<'a> {
        name: &'a str,
        total: u64,
        parts: Vec<(&'a str, u64)>,
    }
    let mut groups: Vec<Group<'_>> = Vec::new();
    for counter in &capture.counters {
        let total: u64 = counter.samples.iter().map(|s| s.1).sum();
        if total == 0 {
            continue;
        }
        let at = match groups.iter().position(|g| g.name == counter.group) {
            Some(at) => at,
            None => {
                groups.push(Group {
                    name: &counter.group,
                    total: 0,
                    parts: Vec::new(),
                });
                groups.len() - 1
            }
        };
        groups[at].total += total;
        if !counter.name.is_empty() {
            groups[at].parts.push((&counter.name, total));
        }
    }
    if groups.is_empty() {
        return;
    }
    let _ = writeln!(out, "\ncounters (total over the capture)");
    for Group {
        name: group,
        total,
        mut parts,
    } in groups
    {
        let _ = writeln!(out, "  {:<44} {:>12}", short(group, 44), total);
        parts.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(b.0)));
        for (name, part) in parts.into_iter().take(options.top) {
            let _ = writeln!(out, "    {:<42} {:>12}", short(name, 42), part);
        }
    }
}

fn quality(
    out: &mut String,
    capture: &Capture,
    threads: &[ResolvedThread<'_>],
    resolve_quality: &ResolveQuality,
    failed_objects: &[String],
    samples: u64,
) {
    let sum = |f: fn(&dotnet_profiler::format::ThreadQuality) -> u64| -> u64 {
        threads.iter().map(|t| f(&t.thread.quality)).sum()
    };
    let dropped = sum(|q| q.dropped);
    let share = |n: u64| {
        if samples == 0 {
            0.0
        } else {
            n as f64 * 100.0 / samples as f64
        }
    };
    let _ = writeln!(
        out,
        "quality  dropped={} ({:.1}%)  broken-chains={:.1}%  native-truncated={:.1}%  \
         overflowed={:.1}%  host={:.1}%  driver={:.1}%",
        dropped,
        dropped as f64 * 100.0 / (samples + dropped).max(1) as f64,
        share(sum(|q| q.broken_chains)),
        share(sum(|q| q.native_truncated)),
        share(sum(|q| q.overflowed)),
        share(sum(|q| q.host)),
        share(sum(|q| q.driver)),
    );
    let _ = writeln!(
        out,
        "         uncut-roots={}  plumbing-left={}  publication-gaps={}  timer-failures={}{}{}",
        resolve_quality.uncut_roots,
        resolve_quality.plumbing_left,
        resolve_quality.publication_gaps,
        capture.quality.timer_failures,
        if capture.quality.sample_cap_reached {
            "  sample-cap-reached"
        } else {
            ""
        },
        if capture.quality.handler_replaced {
            "  SIGPROF-handler-replaced"
        } else {
            ""
        },
    );
    for failed in failed_objects {
        let _ = writeln!(out, "         unsymbolized object: {failed}");
    }
}

/// The group label of a VM entry kind; each fits the 44-column label of the summary tables.
fn entry_group(kind: Kind) -> &'static str {
    match kind {
        Kind::Opcode => "Interpreter (opcodes)",
        Kind::Transition => "Transition (native, exception, invoke steps)",
        Kind::Driver => "Driver (between steps)",
        Kind::Parked => "Parked (scheduler waiting on a guest wait)",
        Kind::Host => "Host (outside any segment)",
        Kind::Guest | Kind::Activation | Kind::Overflow | Kind::Activity(_) | Kind::Rust => "other",
    }
}

/// The category a sample counts toward: its innermost activity's category, or else the group
/// of its VM entry.
fn sample_category<'a>(stack: &[Entry], names: &Names<'a>) -> Rc<str> {
    match innermost_activity(stack) {
        Some((_, kind)) => Rc::from(names.activity_category(kind)),
        None => Rc::from(
            stack
                .iter()
                .find(|e| e.kind.is_entry())
                .map_or("other", |e| entry_group(e.kind)),
        ),
    }
}

/// Position and kind of the innermost activity in `stack`.
fn innermost_activity(stack: &[Entry]) -> Option<(usize, u8)> {
    stack
        .iter()
        .enumerate()
        .rev()
        .find_map(|(at, e)| match e.kind {
            Kind::Activity(kind) => Some((at, kind)),
            _ => None,
        })
}

/// The innermost managed method above position `at`: the guest code the work there serves.
fn guest_caller(stack: &[Entry], at: usize) -> Rc<str> {
    stack[..at]
        .iter()
        .rev()
        .find(|e| matches!(e.kind, Kind::Guest | Kind::Activation))
        .map_or_else(|| Rc::from("(no guest frame)"), |e| e.name.clone())
}

/// The Rust leaf below an entry, with its nearest workspace caller when the leaf is outside the
/// workspace (`alloc::…::clone ← find_and_cache_method`).
fn rust_leaf(below: &[Entry]) -> Rc<str> {
    let Some(leaf) = below.last() else {
        return Rc::from("(in the entry's own code)");
    };
    if is_workspace(&leaf.name) {
        return leaf.name.clone();
    }
    match below.iter().rev().skip(1).find(|e| is_workspace(&e.name)) {
        Some(caller) => Rc::from(format!("{} ← {}", leaf.name, last_segments(&caller.name))),
        None => leaf.name.clone(),
    }
}

/// A function name without module paths: `a::b::Type::method` → `Type::method`, and
/// `<a::Type as core::clone::Clone>::clone` → `Type::clone`.
fn last_segments(name: &str) -> String {
    if let Some(rest) = name.strip_prefix('<')
        && let Some(close) = top_level(rest, |c, _| c == '>')
    {
        let inner = &rest[..close];
        let self_type = match top_level(inner, |_, tail| tail.starts_with(" as ")) {
            Some(at) => &inner[..at],
            None => inner,
        };
        return format!("{}{}", last_segment(self_type), &rest[close + 1..]);
    }
    let cuts = path_cuts(name);
    match cuts.len() {
        0 => name.to_owned(),
        1 => name[cuts[0]..].to_owned(),
        n => name[cuts[n - 2]..].to_owned(),
    }
}

fn last_segment(path: &str) -> &str {
    path_cuts(path).last().map_or(path, |&cut| &path[cut..])
}

/// Byte offsets just after each `::` outside angle brackets.
fn path_cuts(name: &str) -> Vec<usize> {
    let mut cuts = Vec::new();
    let mut depth = 0usize;
    let bytes = name.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'<' => depth += 1,
            b'>' => depth = depth.saturating_sub(1),
            b':' if depth == 0 && bytes.get(i + 1) == Some(&b':') => {
                cuts.push(i + 2);
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    cuts
}

/// The first byte offset outside angle brackets where `matches(char, rest)` holds.
fn top_level(text: &str, matches: impl Fn(char, &str) -> bool) -> Option<usize> {
    let mut depth = 0usize;
    for (at, c) in text.char_indices() {
        if depth == 0 && matches(c, &text[at..]) {
            return Some(at);
        }
        match c {
            '<' => depth += 1,
            '>' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    None
}

/// Shortens `name` to `width` characters, keeping the tail, which names the function.
fn short(name: &str, width: usize) -> String {
    let count = name.chars().count();
    if count <= width {
        return name.to_owned();
    }
    let tail: String = name.chars().skip(count + 1 - width).collect();
    format!("…{tail}")
}

#[cfg(test)]
mod tests {
    use super::{entry_group, last_segments};
    use crate::resolve::Kind;

    #[test]
    fn entry_groups_fit_the_label_column() {
        for kind in [
            Kind::Opcode,
            Kind::Transition,
            Kind::Driver,
            Kind::Parked,
            Kind::Host,
        ] {
            let label = entry_group(kind);
            assert!(label.chars().count() <= 44, "{label}");
        }
    }

    #[test]
    fn caller_labels_keep_the_type() {
        assert_eq!(
            last_segments(
                "<dotnet_types::members::MethodDescription as core::clone::Clone>::clone"
            ),
            "MethodDescription::clone"
        );
        assert_eq!(
            last_segments("<alloc::sync::Arc<T,A> as core::ops::drop::Drop>::drop"),
            "Arc<T,A>::drop"
        );
        assert_eq!(
            last_segments("dotnet_vm::state::GlobalCaches::get_method_info"),
            "GlobalCaches::get_method_info"
        );
        assert_eq!(
            last_segments(
                "dotnet_vm::stack::call_ops_impl::<impl dotnet_vm::stack::context::VesContext>::unified_dispatch_common"
            ),
            "<impl dotnet_vm::stack::context::VesContext>::unified_dispatch_common"
        );
    }
}
