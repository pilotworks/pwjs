//! Heap, allocation and the mark-sweep collector.
//!
//! See `docs/memory.md` for the rooting and `unsafe` rules.

mod cell;
mod heap;
mod stack;

pub use cell::{AnyGc, Cell, Gc, Trace};
pub use heap::{Heap, Tracer};
pub use stack::StackBase;
