//! Memory that several runtimes share, each in a thread of its own, and waiting for changes:
//! <https://tc39.es/ecma262/#sec-waiterlist-objects>
//!
//! Every access takes a lock. That makes shared memory slower than other buffers, but all
//! accesses are sequentially consistent, which is more than the memory model asks for.
//!
//! Locks are only held for as long as it takes to copy something, never while JS runs or
//! while taking another lock of the same kind.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};

/// How long to sleep at most before looking whether the host wants scripts to stop.
const MAX_SLEEP: Duration = Duration::from_millis(10);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nothing leaves the contents in a state that makes no sense, not even a panic.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The contents of a `SharedArrayBuffer`.
pub(crate) struct SharedMemory {
    bytes: Mutex<Vec<u8>>,
    /// Set if the buffer can grow.
    pub max_length: Option<usize>,
    /// Everything that waits, oldest first.
    waiters: Mutex<Vec<Waiter>>,
    /// How many runtimes have an object for this.
    runtimes: AtomicUsize,
}

struct Waiter {
    /// The position in the buffer.
    place: usize,
    mailbox: Arc<Mailbox>,
    /// Identifies the waiter for the owner of the mailbox.
    id: u64,
}

/// Where a runtime finds out what woke up.
#[derive(Default)]
pub(crate) struct Mailbox {
    woken: Mutex<Vec<u64>>,
    arrived: Condvar,
}

impl Mailbox {
    fn put(&self, id: u64) {
        lock(&self.woken).push(id);
        self.arrived.notify_all();
    }

    /// Returns everything that woke up, in that order.
    pub fn take(&self) -> Vec<u64> {
        std::mem::take(&mut lock(&self.woken))
    }

    fn take_one(&self, id: u64) -> bool {
        let mut woken = lock(&self.woken);
        let position = woken.iter().position(|other| *other == id);
        position.map(|position| woken.remove(position)).is_some()
    }

    /// Sleeps until something arrives, but not for long, and not after the deadline.
    pub fn sleep(&self, deadline: Option<Instant>) {
        let mut time = MAX_SLEEP;
        if let Some(deadline) = deadline {
            time = time.min(deadline.saturating_duration_since(Instant::now()));
        }
        let woken = lock(&self.woken);
        if woken.is_empty() && !time.is_zero() {
            drop(self.arrived.wait_timeout(woken, time));
        }
    }
}

impl SharedMemory {
    pub fn new(length: usize, max_length: Option<usize>) -> Arc<Self> {
        Arc::new(Self {
            bytes: Mutex::new(vec![0; length]),
            max_length,
            waiters: Mutex::default(),
            runtimes: AtomicUsize::new(0),
        })
    }

    pub fn with<R>(&self, access: impl FnOnce(&mut [u8]) -> R) -> R {
        access(&mut lock(&self.bytes))
    }

    pub fn length(&self) -> usize {
        lock(&self.bytes).len()
    }

    /// Returns by how much this grew, or `None` if it would shrink.
    pub fn grow(&self, length: usize) -> Option<usize> {
        let mut bytes = lock(&self.bytes);
        let more = length.checked_sub(bytes.len())?;
        bytes.resize(length, 0);
        Some(more)
    }

    /// Whether another runtime could wake up something here.
    pub fn is_used_elsewhere(&self) -> bool {
        self.runtimes.load(Ordering::Relaxed) > 1
    }

    /// Starts to wait if `is_expected` returns `true` for the contents.
    pub fn start_waiting(
        &self,
        place: usize,
        mailbox: &Arc<Mailbox>,
        id: u64,
        is_expected: impl FnOnce(&mut [u8]) -> bool,
    ) -> bool {
        // As long as this has the lock, a `notify` for a newer value has to wait.
        let mut waiters = lock(&self.waiters);
        if !self.with(is_expected) {
            return false;
        }
        let mailbox = mailbox.clone();
        waiters.push(Waiter { place, mailbox, id });
        true
    }

    /// Ends waiting because it takes too long. Returns `false` if something else did before.
    pub fn stop_waiting(&self, mailbox: &Arc<Mailbox>, id: u64) -> bool {
        let mut waiters = lock(&self.waiters);
        let is_it = |waiter: &Waiter| waiter.id == id && Arc::ptr_eq(&waiter.mailbox, mailbox);
        let position = waiters.iter().position(is_it);
        position.map(|position| waiters.remove(position)).is_some()
    }

    /// Blocks the thread until something wakes it up. `check` fails if it should stop.
    /// Returns `false` if the deadline came first.
    pub fn block<E>(
        &self,
        mailbox: &Arc<Mailbox>,
        id: u64,
        deadline: Option<Instant>,
        mut check: impl FnMut() -> Result<(), E>,
    ) -> Result<bool, E> {
        loop {
            if mailbox.take_one(id) {
                return Ok(true);
            }
            let is_late = deadline.is_some_and(|deadline| deadline <= Instant::now());
            if let Err(error) = check() {
                self.stop_waiting(mailbox, id);
                mailbox.take_one(id);
                return Err(error);
            }
            if is_late {
                // It may have been woken up in the meantime.
                return Ok(!self.stop_waiting(mailbox, id) && mailbox.take_one(id));
            }
            let woken = lock(&mailbox.woken);
            if !woken.contains(&id) {
                let mut time = MAX_SLEEP;
                if let Some(deadline) = deadline {
                    time = time.min(deadline.saturating_duration_since(Instant::now()));
                }
                drop(mailbox.arrived.wait_timeout(woken, time));
            }
        }
    }

    /// Wakes up at most `count` waiters. Returns how many that were.
    pub fn notify(&self, place: usize, count: f64) -> usize {
        let mut waiters = lock(&self.waiters);
        let mut woken = 0;
        waiters.retain(|waiter| {
            if waiter.place != place || woken as f64 >= count {
                return true;
            }
            waiter.mailbox.put(waiter.id);
            woken += 1;
            false
        });
        woken
    }

    /// Notes that a runtime uses this, until it drops the result.
    pub fn attach(self: &Arc<Self>) -> Attachment {
        self.runtimes.fetch_add(1, Ordering::Relaxed);
        Attachment(Arc::downgrade(self))
    }
}

/// See [`SharedMemory::attach`].
pub(crate) struct Attachment(Weak<SharedMemory>);

impl Attachment {
    pub fn is_for(&self, memory: &Arc<SharedMemory>) -> bool {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(memory))
    }

    pub fn is_unused(&self) -> bool {
        self.0.strong_count() == 0
    }
}

impl Drop for Attachment {
    fn drop(&mut self) {
        if let Some(memory) = self.0.upgrade() {
            memory.runtimes.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

/// The memory of a `SharedArrayBuffer`, to pass it to a runtime in another thread.
#[derive(Clone)]
pub struct SharedBuffer(pub(crate) Arc<SharedMemory>);

impl std::fmt::Debug for SharedBuffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedBuffer")
            .field("length", &self.0.length())
            .finish_non_exhaustive()
    }
}
