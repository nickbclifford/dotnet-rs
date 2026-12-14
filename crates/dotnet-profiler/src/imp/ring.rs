//! Single-producer, single-consumer ring of 64-bit words.
//!
//! The producer is the owning thread's `SIGPROF` handler and the consumer is the drain thread.
//! Writing allocates nothing and takes no lock, so it is async-signal-safe. A record is a header
//! word holding the record's length in words (itself included), followed by its payload.

use std::sync::atomic::{AtomicU64, Ordering};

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

    /// Appends one record of `len` payload words written by `fill`, or returns `false` without
    /// writing when the ring lacks room. `fill` must write exactly `len` words.
    pub(crate) fn push(&self, len: usize, fill: impl FnOnce(&mut RingWriter<'_>)) -> bool {
        let total = len as u64 + 1;
        let head = self.head.load(Ordering::Relaxed);
        // Acquire pairs with the consumer's release of `tail`: the slots it has finished reading
        // are free to overwrite.
        let tail = self.tail.load(Ordering::Acquire);
        if head - tail + total > self.words.len() as u64 {
            return false;
        }
        self.slot(head).store(total, Ordering::Relaxed);
        let mut writer = RingWriter {
            ring: self,
            at: head + 1,
            end: head + total,
        };
        fill(&mut writer);
        debug_assert_eq!(writer.at, writer.end, "record length mismatch");
        // Release publishes the record's words before the consumer can observe the new head.
        self.head.store(head + total, Ordering::Release);
        true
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

/// Writes the payload of one record reserved by [`Ring::push`].
pub(crate) struct RingWriter<'a> {
    ring: &'a Ring,
    at: u64,
    end: u64,
}

impl RingWriter<'_> {
    pub(crate) fn put(&mut self, word: u64) {
        if self.at < self.end {
            self.ring.slot(self.at).store(word, Ordering::Relaxed);
            self.at += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Ring;

    fn push(ring: &Ring, words: &[u64]) -> bool {
        ring.push(words.len(), |writer| {
            words.iter().for_each(|&word| writer.put(word))
        })
    }

    fn drained(ring: &Ring) -> Vec<Vec<u64>> {
        let mut out = Vec::new();
        ring.drain(&mut Vec::new(), |record| out.push(record.to_vec()));
        out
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
