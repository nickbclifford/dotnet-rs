//! Ordering of byte transfers on published storage.
//!
//! Storage is published once it is reachable from a `Gc`, a static or a frame home.
//! Two guest threads can then name the same bytes, one through the owner and one
//! through an address the VM issued for it, and the address carries none of the
//! owner's locks. Every function that moves bytes of guest storage therefore takes a
//! [`TransferGuard`], and a guard for storage whose address has been issued holds the
//! VM's [`TransferLock`].
//!
//! The three types split the decision:
//!
//! - [`TransferLock`] is the one mutex of a VM.
//! - [`TransferPermit`] is the right to acquire it. The VM hands one to the memory
//!   layer for the duration of an operation.
//! - [`TransferGuard`] is an acquisition. It is taken for the byte transfer alone:
//!   bounds checks come before it and decoding after it, because every other
//!   transfer on exposed storage in the process waits for it.
//!
//! The transfer guard is a leaf. Nothing else may be locked, and no safepoint may be
//! polled, while one is held; debug builds check this with [`assert_not_transferring`].

use std::marker::PhantomData;

/// Whether an address for a block of storage has been issued.
///
/// An object, a static block and a frame home block each carry a sticky flag that is
/// set when the VM hands out an address for bytes in it. Storage behind a
/// `PointerOrigin::Unmanaged` address is always exposed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exposure {
    /// No address exists. Every access goes through the owner, whose own guards order
    /// them, so a transfer takes no lock.
    Unexposed,
    /// An address may exist. Transfers take the [`TransferLock`].
    Exposed,
}

impl Exposure {
    #[inline]
    pub const fn from_flag(exposed: bool) -> Self {
        if exposed {
            Self::Exposed
        } else {
            Self::Unexposed
        }
    }
}

/// The sticky [`Exposure`] of one object, static block or frame home block.
///
/// The owner's guard synchronizes it: [`Self::expose`] is called under the owner's
/// write guard, before the address is issued, and [`Self::get`] under any guard of the
/// owner that is then held until the transfer ends. A frame home block has no guard and
/// needs none, because only its own thread reaches it through the owner.
#[derive(Debug, Default)]
pub struct ExposureFlag(super::AtomicBool);

impl ExposureFlag {
    pub fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub fn get(&self) -> Exposure {
        Exposure::from_flag(self.0.load(super::Ordering::Relaxed))
    }

    #[inline]
    pub fn expose(&self) {
        self.0.store(true, super::Ordering::Relaxed);
    }
}

/// The mutex that orders transfers on exposed storage. One per VM.
///
/// It is the `MemoryTransfer` level of the lock-order DAG (`lock_order::levels`), a leaf:
/// it is taken under object, static and descriptor guards and nothing is taken under it.
#[derive(Default)]
pub struct TransferLock {
    #[cfg(feature = "multithreading")]
    mutex: super::Mutex<()>,
}

impl TransferLock {
    pub fn new() -> Self {
        Self::default()
    }

    /// The right to acquire this lock. Only the VM context and tests that own a lock
    /// call this.
    #[inline]
    pub fn permit(&self) -> TransferPermit<'_> {
        TransferPermit {
            lock: self,
            _not_send: PhantomData,
        }
    }
}

/// The right to acquire one VM's [`TransferLock`] on the current thread.
#[derive(Clone, Copy)]
pub struct TransferPermit<'a> {
    lock: &'a TransferLock,
    _not_send: PhantomData<*const ()>,
}

impl<'a> TransferPermit<'a> {
    /// Acquires a guard for one transfer on storage with the given exposure.
    ///
    /// Read the exposure while holding the owner's guard, and keep that guard until the
    /// returned guard is dropped: the flag is set under the owner's write guard, so an
    /// owner that saw `Unexposed` finishes before an address exists.
    #[inline]
    pub fn acquire(&self, exposure: Exposure) -> TransferGuard<'a> {
        let _mark = HeldMark::set();
        #[cfg(all(debug_assertions, not(loom)))]
        if exposure == Exposure::Exposed {
            EXPOSED_TRANSFERS.with(|count| count.set(count.get() + 1));
        }
        #[cfg(feature = "multithreading")]
        let held = match exposure {
            Exposure::Exposed => Some(self.lock.mutex.lock()),
            Exposure::Unexposed => None,
        };
        #[cfg(not(feature = "multithreading"))]
        let _ = (exposure, self.lock);
        TransferGuard {
            #[cfg(feature = "multithreading")]
            _held: held,
            _mark,
            _not_send: PhantomData,
        }
    }
}

/// Proof that the current thread may move bytes of guest storage now.
///
/// It is neither `Send` nor `Clone`, and zero-sized without `multithreading`. The type
/// shows that a caller decided how the transfer is ordered; it does not show that the
/// decision fits the storage, which stays the caller's obligation.
pub struct TransferGuard<'a> {
    #[cfg(feature = "multithreading")]
    _held: Option<super::MutexGuard<'a, ()>>,
    _mark: HeldMark,
    _not_send: PhantomData<(&'a TransferLock, *const ())>,
}

impl TransferGuard<'static> {
    /// A guard for private storage: a value on the evaluation stack, one under
    /// construction, or a copy taken out of published storage. No address for it
    /// exists and only the current thread can reach it, so nothing is locked.
    #[inline]
    pub fn private() -> Self {
        TransferGuard {
            #[cfg(feature = "multithreading")]
            _held: None,
            _mark: HeldMark::set(),
            _not_send: PhantomData,
        }
    }
}

#[cfg(all(debug_assertions, not(loom)))]
thread_local! {
    static TRANSFERRING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static EXPOSED_TRANSFERS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The number of guards this thread has acquired for exposed storage, in debug builds.
///
/// Tests use it to check that an access took the [`TransferLock`] or did not. It counts
/// in both feature configurations, although only `multithreading` has a mutex to take.
#[cfg(all(debug_assertions, not(loom)))]
pub fn exposed_transfers_on_this_thread() -> u64 {
    EXPOSED_TRANSFERS.with(std::cell::Cell::get)
}

/// Set while a [`TransferGuard`] lives on this thread, in debug builds.
struct HeldMark;

impl HeldMark {
    #[inline]
    fn set() -> Self {
        #[cfg(all(debug_assertions, not(loom)))]
        TRANSFERRING.with(|held| {
            assert!(
                !held.replace(true),
                "a transfer guard is already held on this thread"
            );
        });
        HeldMark
    }
}

#[cfg(all(debug_assertions, not(loom)))]
impl Drop for HeldMark {
    fn drop(&mut self) {
        TRANSFERRING.with(|held| held.set(false));
    }
}

/// Panics in debug builds if a [`TransferGuard`] is held on this thread. Called where
/// another lock is taken or a safepoint is polled.
#[inline]
pub fn assert_not_transferring() {
    #[cfg(all(debug_assertions, not(loom)))]
    TRANSFERRING.with(|held| {
        assert!(
            !held.get(),
            "a lock was taken or a safepoint polled while a transfer guard was held"
        );
    });
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn guards_follow_one_another() {
        let lock = TransferLock::new();
        let permit = lock.permit();
        {
            let _guard = permit.acquire(Exposure::Exposed);
        }
        {
            let _guard = permit.acquire(Exposure::Unexposed);
        }
        {
            let _guard = TransferGuard::private();
        }
        {
            let _guard = permit.acquire(Exposure::Exposed);
        }
        assert_not_transferring();
    }

    #[test]
    #[cfg(debug_assertions)]
    fn only_exposed_acquisitions_are_counted() {
        let lock = TransferLock::new();
        let permit = lock.permit();
        let before = exposed_transfers_on_this_thread();
        {
            let _guard = permit.acquire(Exposure::Unexposed);
        }
        {
            let _guard = TransferGuard::private();
        }
        assert_eq!(exposed_transfers_on_this_thread(), before);
        {
            let _guard = permit.acquire(Exposure::Exposed);
        }
        assert_eq!(exposed_transfers_on_this_thread(), before + 1);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "already held")]
    fn second_guard_on_a_thread_is_reported() {
        let lock = TransferLock::new();
        let permit = lock.permit();
        let _first = permit.acquire(Exposure::Unexposed);
        let _second = permit.acquire(Exposure::Exposed);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "while a transfer guard was held")]
    fn lock_under_a_guard_is_reported() {
        let _guard = TransferGuard::private();
        assert_not_transferring();
    }

    #[test]
    #[cfg(feature = "multithreading")]
    fn exposed_guards_exclude_each_other() {
        let lock = TransferLock::new();
        let permit = lock.permit();
        let guard = permit.acquire(Exposure::Exposed);
        assert!(lock.mutex.try_lock().is_none());
        drop(guard);
        let unexposed = permit.acquire(Exposure::Unexposed);
        assert!(lock.mutex.try_lock().is_some());
        drop(unexposed);
    }
}
