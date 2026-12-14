//! The per-thread shadow of the guest stack and of the activities above it.
//!
//! Only the owning thread writes a shadow, and only that thread's `SIGPROF` handler reads it. The
//! handler interrupts the writer between two instructions, so the protocol needs compiler
//! ordering, not inter-thread synchronization: entries are stored before the depth that exposes
//! them, with a `compiler_fence` between, and a shrinking rewrite first lowers the depth to the
//! prefix it keeps. Every field is an atomic so that the handler's reads are defined behaviour;
//! relaxed accesses compile to plain moves.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering, compiler_fence};

use crate::{GuestFrame, Position};

/// Guest entries kept per thread. A deeper stack keeps its bottom entries and marks the sample.
pub(crate) const GUEST_CAPACITY: usize = 1024;

/// Activities kept per thread. Deeper scopes are counted but not recorded.
pub(crate) const ACTIVITY_CAPACITY: usize = 64;

/// Low bit of [`Shadow::anchor`]: the anchor belongs to a driver transition rather than to
/// `step_normal`. Frame addresses are 16-byte aligned, so the bit is free.
pub(crate) const ANCHOR_TRANSITION: usize = 1;

/// [`Shadow::anchor`] while the scheduler is parked on the wait at the top of the published
/// stack: the guest stack is current and no native frames belong to it. No stack frame lives at
/// this address.
pub(crate) const ANCHOR_PARKED: usize = 2;

/// Low half of a guest entry word at or above this value marks a native activation; the
/// difference is its [`crate::ActivationKind`]. Instruction indices stay far below it.
pub(crate) const ACTIVATION_POSITION: u32 = 0xffff_ff00;

/// Bit of an activity word: the activity was opened outside any execution segment, so a guest
/// region published later runs inside it rather than under it.
pub(crate) const ACTIVITY_ENCLOSING: u64 = 1 << 48;

pub(crate) struct Shadow {
    /// Published guest depth, activations included. May exceed [`GUEST_CAPACITY`].
    pub(crate) depth: AtomicUsize,
    /// Method of the top frame, kept separately so an overflowed sample still names it.
    pub(crate) top_method: AtomicU32,
    /// Next instruction index of the top frame.
    pub(crate) top_ip: AtomicU32,
    /// Frame address of the Rust function that owns the guest region, tagged with
    /// [`ANCHOR_TRANSITION`]; zero outside any execution segment.
    pub(crate) anchor: AtomicUsize,
    /// Identity of the published top frame and of the innermost published native activation;
    /// the fast path compares all three.
    top_segment: AtomicU64,
    top_frame: AtomicU64,
    top_native: AtomicU64,
    /// `(segment, frame)` identity of each published entry; read by the owner only.
    keys: Box<[(AtomicU64, AtomicU64)]>,
    /// `method << 32 | position` of each published entry; the handler copies these.
    pub(crate) words: Box<[AtomicU64]>,
    /// Open activities, outermost first. May exceed [`ACTIVITY_CAPACITY`].
    pub(crate) activity_depth: AtomicUsize,
    /// `kind << 56 | flags | detail` of each open activity.
    pub(crate) activity_words: Box<[AtomicU64]>,
    /// Frame address of the Rust function that opened each activity.
    pub(crate) activity_anchors: Box<[AtomicUsize]>,
}

impl Shadow {
    pub(crate) fn new() -> Self {
        Self {
            depth: AtomicUsize::new(0),
            top_method: AtomicU32::new(0),
            top_ip: AtomicU32::new(0),
            anchor: AtomicUsize::new(0),
            top_segment: AtomicU64::new(0),
            top_frame: AtomicU64::new(0),
            top_native: AtomicU64::new(0),
            keys: (0..GUEST_CAPACITY)
                .map(|_| (AtomicU64::new(0), AtomicU64::new(0)))
                .collect(),
            words: (0..GUEST_CAPACITY).map(|_| AtomicU64::new(0)).collect(),
            activity_depth: AtomicUsize::new(0),
            activity_words: (0..ACTIVITY_CAPACITY).map(|_| AtomicU64::new(0)).collect(),
            activity_anchors: (0..ACTIVITY_CAPACITY)
                .map(|_| AtomicUsize::new(0))
                .collect(),
        }
    }

    /// The per-instruction fast path: if `(segment, frame)` is the published top frame and
    /// `native` the published innermost activation, record the position and anchor and return
    /// `true`. Otherwise the caller must republish.
    #[inline(always)]
    pub(crate) fn touch(
        &self,
        segment: u64,
        frame: u64,
        native: u64,
        ip: usize,
        anchor: usize,
    ) -> bool {
        // Frame identities are nonzero, so an empty shadow (top identity zero) never matches.
        if self.top_frame.load(Ordering::Relaxed) != frame
            || self.top_segment.load(Ordering::Relaxed) != segment
            || self.top_native.load(Ordering::Relaxed) != native
        {
            return false;
        }
        self.top_ip.store(ip as u32, Ordering::Relaxed);
        self.anchor.store(anchor, Ordering::Relaxed);
        true
    }

    /// Rewrites the entries that differ from `entries` (bottom first) and publishes the new top.
    /// `native` is the identity of the innermost native activation, or zero.
    ///
    /// Entry identities are never reused, and entries below a live entry cannot change while it
    /// lives. An entry whose identity matches therefore has an unchanged prefix below it, so the
    /// search runs from the top down and a call or return costs one comparison.
    pub(crate) fn republish(
        &self,
        len: usize,
        entry: impl Fn(usize) -> GuestFrame,
        native: u64,
        anchor: usize,
    ) {
        let old = self.depth.load(Ordering::Relaxed).min(GUEST_CAPACITY);
        let new = len;
        let mut kept = old.min(new).min(GUEST_CAPACITY);
        while kept > 0 && !self.key_matches(kept - 1, &entry(kept - 1)) {
            kept -= 1;
        }
        // The highest kept entry is refreshed as well: it was the top when published, and its
        // call-site position has moved since.
        let rewrite_from = kept.saturating_sub(1);
        self.depth.store(rewrite_from, Ordering::Relaxed);
        compiler_fence(Ordering::Release);
        for index in rewrite_from..new.min(GUEST_CAPACITY) {
            let entry = entry(index);
            self.keys[index].0.store(entry.segment, Ordering::Relaxed);
            self.keys[index].1.store(entry.frame, Ordering::Relaxed);
            self.words[index].store(entry_word(&entry), Ordering::Relaxed);
        }
        let top = (0..new)
            .rev()
            .map(&entry)
            .find_map(|entry| match entry.position {
                Position::Instruction(ip) => Some((entry, ip)),
                Position::Activation(_) => None,
            });
        match top {
            Some((top, ip)) => {
                self.top_segment.store(top.segment, Ordering::Relaxed);
                self.top_frame.store(top.frame, Ordering::Relaxed);
                self.top_method.store(top.method.0, Ordering::Relaxed);
                self.top_ip.store(ip as u32, Ordering::Relaxed);
            }
            None => {
                self.top_segment.store(0, Ordering::Relaxed);
                self.top_frame.store(0, Ordering::Relaxed);
            }
        }
        self.top_native.store(native, Ordering::Relaxed);
        self.anchor.store(anchor, Ordering::Relaxed);
        compiler_fence(Ordering::Release);
        self.depth.store(new, Ordering::Relaxed);
    }

    fn key_matches(&self, index: usize, entry: &GuestFrame) -> bool {
        self.keys[index].1.load(Ordering::Relaxed) == entry.frame
            && self.keys[index].0.load(Ordering::Relaxed) == entry.segment
    }

    /// Opens an activity and returns the depth to truncate to when it closes.
    pub(crate) fn push_activity(&self, word: u64, anchor: usize) -> usize {
        let depth = self.activity_depth.load(Ordering::Relaxed);
        let word = if self.anchor.load(Ordering::Relaxed) == 0 {
            word | ACTIVITY_ENCLOSING
        } else {
            word
        };
        if depth < ACTIVITY_CAPACITY {
            self.activity_words[depth].store(word, Ordering::Relaxed);
            self.activity_anchors[depth].store(anchor, Ordering::Relaxed);
        }
        compiler_fence(Ordering::Release);
        self.activity_depth.store(depth + 1, Ordering::Relaxed);
        depth
    }

    /// Closes every activity at or above `depth`. A scope that outlives its enclosing scope finds
    /// itself already closed, and must not reopen the slots above.
    pub(crate) fn truncate_activities(&self, depth: usize) {
        if self.activity_depth.load(Ordering::Relaxed) > depth {
            self.activity_depth.store(depth, Ordering::Relaxed);
        }
    }

    /// Every published entry, bottom first, for consistency checks.
    #[cfg(test)]
    pub(crate) fn published(&self) -> Vec<(u64, u64, u64)> {
        let depth = self.depth.load(Ordering::Relaxed).min(GUEST_CAPACITY);
        (0..depth)
            .map(|index| {
                (
                    self.keys[index].0.load(Ordering::Relaxed),
                    self.keys[index].1.load(Ordering::Relaxed),
                    self.words[index].load(Ordering::Relaxed),
                )
            })
            .collect()
    }
}

pub(crate) fn entry_word(entry: &GuestFrame) -> u64 {
    let position = match entry.position {
        Position::Instruction(ip) => {
            (ip as u64 & 0xffff_ffff).min(u64::from(ACTIVATION_POSITION) - 1)
        }
        Position::Activation(kind) => u64::from(ACTIVATION_POSITION) + kind as u64,
    };
    (u64::from(entry.method.0) << 32) | position
}

pub(crate) fn activity_word(kind: crate::Activity, detail: u32) -> u64 {
    ((kind as u64) << 56) | u64::from(detail)
}

#[cfg(test)]
mod tests {
    use super::{ACTIVITY_ENCLOSING, GUEST_CAPACITY, Shadow, entry_word};
    use crate::{ActivationKind, GuestFrame, MethodId, Position};
    use std::sync::atomic::Ordering;

    #[derive(Clone, Copy)]
    struct Fake {
        segment: u64,
        frame: u64,
        method: u32,
        position: Position,
    }

    fn describe(fake: &Fake) -> GuestFrame {
        GuestFrame {
            segment: fake.segment,
            frame: fake.frame,
            method: MethodId(fake.method),
            position: fake.position,
        }
    }

    fn expected(frames: &[Fake]) -> Vec<(u64, u64, u64)> {
        frames
            .iter()
            .map(|fake| (fake.segment, fake.frame, entry_word(&describe(fake))))
            .collect()
    }

    fn frame(frame: u64, ip: usize) -> Fake {
        Fake {
            segment: 1,
            frame,
            method: frame as u32 * 10,
            position: Position::Instruction(ip),
        }
    }

    fn activation(id: u64) -> Fake {
        Fake {
            segment: 0,
            frame: id,
            method: 7,
            position: Position::Activation(ActivationKind::Intrinsic),
        }
    }

    fn publish(shadow: &Shadow, entries: &[Fake], native: u64, anchor: usize) {
        shadow.republish(
            entries.len(),
            |index| describe(&entries[index]),
            native,
            anchor,
        );
    }

    fn set_ip(fake: &mut Fake, ip: usize) {
        fake.position = Position::Instruction(ip);
    }

    #[test]
    fn calls_returns_and_segment_swaps_match_the_frame_stack() {
        let shadow = Shadow::new();
        let mut frames = vec![frame(1, 0)];
        publish(&shadow, &frames, 0, 16);
        assert_eq!(shadow.published(), expected(&frames));
        assert!(shadow.touch(1, 1, 0, 3, 16));

        // A call moves the caller to its call site and pushes the callee.
        set_ip(&mut frames[0], 3);
        frames.push(frame(2, 0));
        assert!(!shadow.touch(1, 2, 0, 0, 16));
        publish(&shadow, &frames, 0, 16);
        assert_eq!(shadow.published(), expected(&frames));

        // A return exposes the caller again; its entry is refreshed with the new position.
        frames.pop();
        set_ip(&mut frames[0], 4);
        assert!(!shadow.touch(1, 1, 0, 4, 16));
        publish(&shadow, &frames, 0, 16);
        assert_eq!(shadow.published(), expected(&frames));
        assert_eq!(shadow.top_ip.load(Ordering::Relaxed), 4);

        // A finalizer segment replaces the whole stack.
        let finalizer = vec![Fake {
            segment: 9,
            frame: 1,
            method: 99,
            position: Position::Instruction(0),
        }];
        assert!(!shadow.touch(9, 1, 0, 0, 16));
        publish(&shadow, &finalizer, 0, 16);
        assert_eq!(shadow.published(), expected(&finalizer));

        publish(&shadow, &frames, 0, 16);
        assert_eq!(shadow.published(), expected(&frames));
        publish(&shadow, &[], 0, 16);
        assert!(shadow.published().is_empty());
        assert!(
            !shadow.touch(1, 1, 0, 4, 16),
            "an empty shadow never matches"
        );
    }

    #[test]
    fn activations_change_the_key_without_changing_the_top_frame() {
        let shadow = Shadow::new();
        let mut entries = vec![frame(1, 2)];
        publish(&shadow, &entries, 0, 16);

        // A native activation starts above the caller: the top frame is unchanged, but the
        // innermost activation differs, so the fast path refuses.
        entries.push(activation(5));
        assert!(!shadow.touch(1, 1, 5, 2, 16));
        publish(&shadow, &entries, 5, 16);
        assert_eq!(shadow.published(), expected(&entries));
        assert_eq!(
            shadow.top_method.load(Ordering::Relaxed),
            10,
            "names the frame"
        );
        assert!(shadow.touch(1, 1, 5, 2, 16));

        // The activation calls back into managed code.
        entries.push(frame(2, 0));
        publish(&shadow, &entries, 5, 16);
        assert_eq!(shadow.published(), expected(&entries));

        // Completing the activation returns to the caller with the same top frame.
        entries.truncate(1);
        assert!(!shadow.touch(1, 1, 0, 3, 16));
        set_ip(&mut entries[0], 3);
        publish(&shadow, &entries, 0, 16);
        assert_eq!(shadow.published(), expected(&entries));
    }

    #[test]
    fn activities_record_whether_they_enclose_the_guest_region() {
        let shadow = Shadow::new();
        assert_eq!(shadow.push_activity(1, 100), 0);
        publish(&shadow, &[frame(1, 0)], 0, 16);
        assert_eq!(shadow.push_activity(2, 50), 1);
        assert_eq!(
            shadow.activity_words[0].load(Ordering::Relaxed),
            1 | ACTIVITY_ENCLOSING
        );
        assert_eq!(shadow.activity_words[1].load(Ordering::Relaxed), 2);
        shadow.truncate_activities(1);
        assert_eq!(shadow.activity_depth.load(Ordering::Relaxed), 1);
        // The outer scope closes first; the inner one's later close must not reopen it.
        shadow.push_activity(3, 40);
        shadow.truncate_activities(0);
        shadow.truncate_activities(1);
        assert_eq!(shadow.activity_depth.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn overflow_keeps_the_bottom_and_names_the_top() {
        let shadow = Shadow::new();
        let frames: Vec<Fake> = (1..=GUEST_CAPACITY as u64 + 5)
            .map(|id| frame(id, 1))
            .collect();
        publish(&shadow, &frames, 0, 16);
        assert_eq!(shadow.depth.load(Ordering::Relaxed), GUEST_CAPACITY + 5);
        assert_eq!(
            shadow.published(),
            expected(&frames[..GUEST_CAPACITY]),
            "bottom entries are kept"
        );
        let top = frames.last().unwrap();
        assert_eq!(shadow.top_method.load(Ordering::Relaxed), top.method);
        assert!(shadow.touch(1, top.frame, 0, 2, 16));
    }
}
