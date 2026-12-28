//! Stopping scripts from outside, and limits for how much memory they use.
//!
//! A script checks whether to stop at each round of a loop and at each call, and regular
//! expressions do while they match. Other functions of the engine finish first.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::error::{Error, ErrorKind, Pending, Throw};
use crate::vm::Vm;

const STOPPED: u8 = 1;
const OUT_OF_MEMORY: u8 = 2;

/// Stops the scripts of a runtime. Works from any thread.
#[derive(Debug, Clone)]
pub struct Interrupt(Arc<AtomicU8>);

impl Interrupt {
    pub(crate) fn new() -> Self {
        Self(Arc::new(AtomicU8::new(0)))
    }

    /// Makes the script that is running end with [`ErrorKind::Interrupted`], which it cannot
    /// catch. If there is none, the next one ends right away.
    pub fn interrupt(&self) {
        self.0.fetch_or(STOPPED, Ordering::Relaxed);
    }

    /// Where the byte is that is not 0 if the script has to stop. For the JIT.
    pub(crate) fn address(&self) -> *const u8 {
        self.0.as_ptr()
    }

    /// The same byte, for regular expressions.
    pub(crate) fn flag(&self) -> &AtomicU8 {
        &self.0
    }

    pub(crate) fn run_out_of_memory(&self) {
        self.0.fetch_or(OUT_OF_MEMORY, Ordering::Relaxed);
    }

    #[inline(always)]
    pub(crate) fn is_set(&self) -> bool {
        self.0.load(Ordering::Relaxed) != 0
    }

    pub(crate) fn reset(&self) {
        self.0.store(0, Ordering::Relaxed);
    }
}

impl Vm {
    /// Gets the VM ready for the next script, after one ended with this error.
    pub(crate) fn finish_interrupt(&mut self, error: Option<&Error>) {
        let is_stopped = error.is_some_and(|error| {
            matches!(error.kind, ErrorKind::Interrupted | ErrorKind::OutOfMemory)
        });
        if is_stopped {
            // Whatever the script still wanted to do could be what took so long.
            self.jobs.clear();
            self.waiters.clear();
            self.interrupt.reset();
        } else {
            self.interrupt
                .0
                .fetch_and(!OUT_OF_MEMORY, Ordering::Relaxed);
        }
    }

    /// Returns what stops the scripts of this VM.
    pub fn interrupt_handle(&self) -> Interrupt {
        self.interrupt.clone()
    }

    /// Fails if the script has to stop.
    #[inline(always)]
    pub(crate) fn check_interrupt(&mut self) -> Result<(), Throw> {
        if self.interrupt.is_set() {
            return Err(self.throw_interrupt());
        }
        Ok(())
    }

    /// The interrupt stays until the host gets the error, so that no other code runs on the
    /// way there.
    #[cold]
    pub(crate) fn throw_interrupt(&mut self) -> Throw {
        let is_memory = self.interrupt.0.load(Ordering::Relaxed) & OUT_OF_MEMORY != 0;
        let (kind, message) = if is_memory {
            (ErrorKind::OutOfMemory, "the script uses too much memory")
        } else {
            (ErrorKind::Interrupted, "the host stopped the script")
        };
        let error = Error::new(kind, message, self.position());
        self.pending = Some(Pending::Fatal(error));
        Throw
    }

    /// Sets how many bytes objects may take up. A script that needs more ends with
    /// [`ErrorKind::OutOfMemory`], which it cannot catch. It can go over the limit for a
    /// moment.
    pub fn set_memory_limit(&mut self, limit: Option<usize>) {
        self.heap.set_max_bytes(limit);
    }

    /// Fails if the heap has no room for this many bytes more. For what a script can ask for
    /// all at once.
    pub(crate) fn check_memory(&mut self, bytes: usize) -> Result<(), Throw> {
        let limit = self.heap.max_bytes();
        if limit.is_none_or(|limit| self.heap.bytes().saturating_add(bytes) <= limit) {
            return Ok(());
        }
        self.interrupt.run_out_of_memory();
        Err(self.throw_interrupt())
    }
}
