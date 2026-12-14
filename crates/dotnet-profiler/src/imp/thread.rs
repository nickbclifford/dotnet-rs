//! Thread registration: the thread-local profile pointer that the signal handler reads.

use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::ptr;
use std::sync::Arc;

use super::ThreadProfile;
use super::recorder;

thread_local! {
    /// The registered profile of this thread, or null. Const-initialized with no destructor, so
    /// reading it from the signal handler neither allocates nor registers anything.
    static CURRENT: Cell<*const ThreadProfile> = const { Cell::new(ptr::null()) };

    static OWNER: RefCell<Owner> = const { RefCell::new(Owner::Idle { kept: None }) };
}

/// Owns this thread's reference to its profile. Several executors may share one thread (tests do),
/// so registrations are counted and the last one releases the profile. A benchmark registers once
/// per iteration, so a released profile is kept and the next registration reuses it: one thread,
/// one track.
enum Owner {
    Idle {
        /// The profile of an earlier registration during this capture.
        kept: Option<Arc<ThreadProfile>>,
    },
    Registered {
        count: usize,
        /// `None` when no capture was recording at the first registration.
        profile: Option<Arc<ThreadProfile>>,
    },
}

impl Owner {
    fn register(&mut self) {
        match self {
            Owner::Registered { count, .. } => *count += 1,
            Owner::Idle { kept } => {
                let reused = kept.take().filter(|profile| profile.mark_reregistered());
                let profile = reused.or_else(recorder::attach_current_thread);
                if let Some(profile) = &profile {
                    // INVARIANT: F12.SamplerProfileLive — published only while
                    // `Owner::Registered` holds a reference; `release` clears it before giving
                    // that reference up.
                    CURRENT.set(Arc::as_ptr(profile));
                    recorder::start_timer(profile);
                }
                *self = Owner::Registered { count: 1, profile };
            }
        }
    }

    fn unregister(&mut self) {
        if let Owner::Registered { count, profile } = self {
            *count -= 1;
            if *count == 0 {
                let kept = profile.take();
                if let Some(profile) = &kept {
                    Self::release(profile);
                }
                *self = Owner::Idle { kept };
            }
        }
    }

    fn release(profile: &ThreadProfile) {
        profile.stop_timer();
        // INVARIANT: F12.SamplerProfileLive — the pointer is cleared before this thread's
        // reference is given up, and only this thread's handler reads it.
        CURRENT.set(ptr::null());
        profile.mark_unregistered();
    }
}

impl Drop for Owner {
    /// Covers a thread that exits while still registered, so its timer never outlives it.
    fn drop(&mut self) {
        if let Owner::Registered {
            profile: Some(profile),
            ..
        } = self
        {
            Self::release(profile);
        }
    }
}

/// Keeps the calling thread registered with the profiler until dropped. Thread-affine.
#[derive(Debug)]
pub struct ThreadRegistration(PhantomData<*const ()>);

/// Registers the calling thread. While a capture is recording this creates the thread's shadow,
/// ring and CPU-time timer, or rearms those of its earlier registration; otherwise it only counts
/// the registration.
///
/// Starts the capture first if the environment requests one, so a thread that registers before
/// the runtime is constructed (a benchmark harness marking its setup phase) is recorded.
pub fn register_thread() -> ThreadRegistration {
    recorder::start_from_env();
    OWNER.with_borrow_mut(Owner::register);
    ThreadRegistration(PhantomData)
}

impl Drop for ThreadRegistration {
    fn drop(&mut self) {
        // During thread teardown the owner may already be gone; its own drop released the profile.
        let _ = OWNER.try_with(|owner| owner.borrow_mut().unregister());
    }
}

/// Runs `f` with this thread's registered profile, if any. Async-signal-safe.
#[inline(always)]
pub(crate) fn with_current<R>(f: impl FnOnce(&ThreadProfile) -> R) -> Option<R> {
    let profile = CURRENT.get();
    if profile.is_null() {
        return None;
    }
    // SAFETY: F12.SamplerProfileLive — a non-null pointer is published only while this thread's
    // `Owner` holds a reference to the profile, and only this thread reads it; a signal handler
    // runs to completion before the interrupted owner code can release that reference.
    Some(f(unsafe { &*profile }))
}
