//! Keeps recursion from overflowing the native stack.
//!
//! The parser, the compiler and the runtime recurse, and scripts control how deeply. Counting
//! levels does not work well, as frames differ a lot in size between builds and functions.
//! This measures how much of the stack is in use instead.

use std::cell::Cell;
use std::hint::black_box;

/// How much of the stack the engine uses at most.
///
/// Sized for a 2 MiB stack, the default for Rust threads. The rest is for the caller, and
/// for functions that do not check because they only nest a few levels.
const BUDGET: usize = 1_400 * 1024;

thread_local! {
    /// Where the stack was when the engine was entered, or 0 outside of it.
    static BASE: Cell<usize> = const { Cell::new(0) };
}

fn position() -> usize {
    let local = 0_u8;
    black_box(&raw const local).addr()
}

/// Runs `f`, which may call [`is_exhausted`]. If this is nested, the outermost call counts.
pub fn enter<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(usize);

    impl Drop for Restore {
        fn drop(&mut self) {
            BASE.set(self.0);
        }
    }

    let _restore = Restore(BASE.get());
    if BASE.get() == 0 {
        BASE.set(position());
    }
    f()
}

/// Whether a function that recurses has to give up.
#[inline]
pub fn is_exhausted() -> bool {
    let base = BASE.get();
    base != 0 && base.abs_diff(position()) > BUDGET
}
