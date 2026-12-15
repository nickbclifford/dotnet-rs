//! The two stores a thread's records go to before the drain thread decodes them.
//!
//! In both, a record is a word holding the record's length in words (itself included), followed
//! by its payload.
//!
//! - [`Ring`] holds samples. Its producer is the owning thread's `SIGPROF` handler, so writing
//!   allocates nothing and takes no lock.
//! - [`EventBuffer`] holds records made in ordinary code: off-CPU intervals, allocation samples
//!   and events. Those can come in bursts (a type initializer misses thousands of caches), so the
//!   buffer grows instead of dropping, up to a cap. The handler never touches it, so the handler
//!   can interrupt a write to it without harm.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Where `signal::record` appends a record.
pub(crate) trait Sink {
    /// Appends one record of `len` payload words, which `fill` writes one at a time through the
    /// function it is given, or returns `false` without writing when there is no room. `fill`
    /// must write exactly `len` words.
    fn push(&self, len: usize, fill: impl FnOnce(&mut dyn FnMut(u64))) -> bool;
}

/// Single-producer, single-consumer ring of 64-bit words.
pub(crate) struct Ring {
    words: Box<[AtomicU64]>,
    mask: u64,
    /// Total words ever written; only the producer stores it.
    head: AtomicU64,
    /// Total words ever consumed; only the consumer stores it.
    tail: AtomicU64,
}

impl Ring {
    /// `capacity` is rounded up to a power of two.
    pub(crate) fn new(capacity: usize) -> Self {
        let capacity = capacity.next_power_of_two();
        Self {
            words: (0..capacity).map(|_| AtomicU64::new(0)).collect(),
            mask: capacity as u64 - 1,
            head: AtomicU64::new(0),
            tail: AtomicU64::new(0),
        }
    }

    /// Hands every complete record to `each`, oldest first, then frees their slots.
    pub(crate) fn drain(&self, scratch: &mut Vec<u64>, mut each: impl FnMut(&[u64])) {
        let head = self.head.load(Ordering::Acquire);
        let mut at = self.tail.load(Ordering::Relaxed);
        while at < head {
            let len = self.slot(at).load(Ordering::Relaxed);
            scratch.clear();
            scratch.extend((at + 1..at + len).map(|i| self.slot(i).load(Ordering::Relaxed)));
            each(scratch);
            at += len;
        }
        self.tail.store(at, Ordering::Release);
    }

    fn slot(&self, at: u64) -> &AtomicU64 {
        &self.words[(at & self.mask) as usize]
    }
}

impl Sink for Ring {
    /// Async-signal-safe.
    fn push(&self, len: usize, fill: impl FnOnce(&mut dyn FnMut(u64))) -> bool {
        let total = len as u64 + 1;
        let head = self.head.load(Ordering::Relaxed);
        // Acquire pairs with the consumer's release of `tail`: the slots it has finished reading
        // are free to overwrite.
        let tail = self.tail.load(Ordering::Acquire);
        if head - tail + total > self.words.len() as u64 {
            return false;
        }
        self.slot(head).store(total, Ordering::Relaxed);
        let (mut at, end) = (head + 1, head + total);
        fill(&mut |word| {
            if at < end {
                self.slot(at).store(word, Ordering::Relaxed);
                at += 1;
            }
        });
        debug_assert_eq!(at, end, "record length mismatch");
        // Release publishes the record's words before the consumer can observe the new head.
        self.head.store(head + total, Ordering::Release);
        true
    }
}

/// Words an [`EventBuffer`] holds before it drops records: 32 MiB, far more than one drain
/// period's worth.
const MAX_EVENT_WORDS: usize = 1 << 22;

/// Records made in ordinary code, emptied by the drain thread.
#[derive(Default)]
pub(crate) struct EventBuffer {
    words: Mutex<Vec<u64>>,
}

impl EventBuffer {
    /// Hands every record to `each`, oldest first, and empties the buffer. `scratch` takes the
    /// buffer's words and lends the buffer its storage.
    pub(crate) fn drain(&self, scratch: &mut Vec<u64>, mut each: impl FnMut(&[u64])) {
        scratch.clear();
        std::mem::swap(&mut *self.lock(), scratch);
        let mut at = 0;
        while let Some(&len) = scratch.get(at) {
            // A length counts its own word, so it is never zero.
            let end = (at + (len as usize).max(1)).min(scratch.len());
            each(&scratch[at + 1..end]);
            at = end;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<u64>> {
        self.words
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl Sink for EventBuffer {
    fn push(&self, len: usize, fill: impl FnOnce(&mut dyn FnMut(u64))) -> bool {
        let mut words = self.lock();
        if words.len() + len + 1 > MAX_EVENT_WORDS {
            return false;
        }
        let start = words.len();
        words.push(len as u64 + 1);
        fill(&mut |word| words.push(word));
        debug_assert_eq!(words.len(), start + len + 1, "record length mismatch");
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{EventBuffer, Ring, Sink};

    fn push(sink: &impl Sink, words: &[u64]) -> bool {
        sink.push(words.len(), |put| words.iter().for_each(|&word| put(word)))
    }

    fn drained(ring: &Ring) -> Vec<Vec<u64>> {
        let mut out = Vec::new();
        ring.drain(&mut Vec::new(), |record| out.push(record.to_vec()));
        out
    }

    #[test]
    fn event_buffer_round_trips_and_empties() {
        let buffer = EventBuffer::default();
        let mut scratch = Vec::new();
        for round in 0..3u64 {
            assert!(push(&buffer, &[round, 7]));
            assert!(push(&buffer, &[]));
            assert!(push(&buffer, &[9]));
            let mut out = Vec::new();
            buffer.drain(&mut scratch, |record| out.push(record.to_vec()));
            assert_eq!(out, vec![vec![round, 7], vec![], vec![9]]);
        }
        let mut out = Vec::new();
        buffer.drain(&mut scratch, |record| out.push(record.to_vec()));
        assert!(out.is_empty());
    }

    #[test]
    fn records_round_trip_across_the_wrap() {
        let ring = Ring::new(8);
        for round in 0..10u64 {
            assert!(push(&ring, &[round, round + 1, round + 2]));
            assert!(push(&ring, &[]));
            assert_eq!(
                drained(&ring),
                vec![vec![round, round + 1, round + 2], vec![]]
            );
        }
    }

    #[test]
    fn full_ring_rejects_without_writing() {
        let ring = Ring::new(4);
        assert!(push(&ring, &[1, 2]));
        assert!(!push(&ring, &[3, 4]));
        assert_eq!(drained(&ring), vec![vec![1, 2]]);
        assert!(push(&ring, &[3, 4, 5]));
        assert_eq!(drained(&ring), vec![vec![3, 4, 5]]);
    }
}
