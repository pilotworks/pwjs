//! The optimizing compiler. It works on one loop at a time, in these steps:
//!
//! 1. `nodes` lists the instructions of the loop. Small functions that it calls become a part
//!    of it. Then it finds out which registers hold numbers, starting from a guess: the types
//!    that they have when the loop gets compiled.
//! 2. `build` turns that into a graph in SSA form. Everything that an instruction checks
//!    becomes an operation of its own.
//! 3. `simplify` removes operations whose result is known, and moves those that give the same
//!    result in every round out of the loop.
//! 4. `registers` decides where each value lives.
//! 5. `emit` writes the machine code.
//!
//! While the loop runs, its values are only in registers of the processor and on the native
//! stack, where the GC finds them. Where a guess turns out to be wrong, the code writes them
//! to the frame and returns to the interpreter. What to write is in a `Snapshot`. Nothing has
//! to be undone, as an instruction checks everything before it changes anything.
//!
//! The registers of functions inside of the loop are where those of a real frame would be,
//! right after the frame of the caller. So to go on in such a function, the interpreter only
//! needs the headers of the frames in addition.

mod build;
mod emit;
mod graph;
mod live;
mod nodes;
mod registers;
mod simplify;

use pwjs_runtime::jit::{LoopRequest, OptimizedLoop};

/// Returns `None` if the loop has instructions that this cannot translate.
pub fn compile(request: &LoopRequest<'_>) -> Option<OptimizedLoop> {
    let program = nodes::Program::new(request)?;
    let mut graph = build::build(&program)?;
    simplify::simplify(&program, &mut graph);
    emit::emit(&program, &graph)
}
