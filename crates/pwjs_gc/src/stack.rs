//! Scanning the native stack.
//!
//! This is outside what Rust's memory model covers, so it is kept small and reads
//! memory in assembly, which the compiler cannot make assumptions about. That
//! also keeps AddressSanitizer from checking these reads, which touch the gaps
//! between variables.
//!
//! It works because a `Gc` that is still needed after a call has to be somewhere:
//! in the frame of the function that needs it, or in a callee-saved register.
//! Those end up in the frame of a function called later, or are still in place
//! when the scan starts, which stores them itself.

use std::arch::asm;

use crate::heap::Tracer;

/// The end of the part of the native stack that may hold pointers to cells.
#[derive(Clone, Copy)]
pub struct StackBase(usize);

impl StackBase {
    /// Calls `f` with a base for everything on the stack from there on. Pointers
    /// to cells in the caller are not covered.
    #[inline(never)]
    pub fn enter<R>(f: impl FnOnce(Self) -> R) -> R {
        let marker = 0_usize;
        // The frame of `f` is below this one, as stacks grow down everywhere we
        // support. `marker` may be anywhere in this frame, and nothing here holds
        // pointers to cells.
        let base = Self(std::hint::black_box(&raw const marker).addr());
        call(f, base)
    }
}

/// Makes sure that `f` gets a frame of its own.
#[inline(never)]
fn call<R>(f: impl FnOnce(StackBase) -> R, base: StackBase) -> R {
    f(base)
}

impl Tracer<'_> {
    /// Marks the cells that anything on the native stack points to, from here up
    /// to `base`, and in the CPU registers.
    ///
    /// Must be called on the thread that created `base`, before `enter` returns.
    #[inline(never)]
    pub fn mark_native_stack(&mut self, base: StackBase) {
        let mut registers = [0_usize; REGISTERS];
        let stack_pointer = save_registers(&mut registers);
        for word in registers {
            self.mark_word(word);
        }
        let mut addr = stack_pointer.next_multiple_of(size_of::<usize>());
        while addr < base.0 {
            // SAFETY: all of this is on the stack of this thread, in frames that
            // have not returned.
            self.mark_word(unsafe { read_word(addr) });
            addr += size_of::<usize>();
        }
    }
}

#[cfg(target_arch = "aarch64")]
const REGISTERS: usize = 20;

/// Stores the registers that functions have to preserve, and returns the stack
/// pointer.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn save_registers(registers: &mut [usize; REGISTERS]) -> usize {
    let stack_pointer;
    // SAFETY: writes exactly the array.
    unsafe {
        asm!(
            "stp x19, x20, [{0}]",
            "stp x21, x22, [{0}, #16]",
            "stp x23, x24, [{0}, #32]",
            "stp x25, x26, [{0}, #48]",
            "stp x27, x28, [{0}, #64]",
            "stp x29, x30, [{0}, #80]",
            // The compiler may keep integers in these too.
            "stp d8, d9, [{0}, #96]",
            "stp d10, d11, [{0}, #112]",
            "stp d12, d13, [{0}, #128]",
            "stp d14, d15, [{0}, #144]",
            "mov {1}, sp",
            in(reg) registers.as_mut_ptr(),
            out(reg) stack_pointer,
            options(nostack, preserves_flags),
        );
    }
    stack_pointer
}

/// # Safety
///
/// `addr` must be readable and aligned.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
unsafe fn read_word(addr: usize) -> usize {
    let word;
    // SAFETY: according to the caller.
    unsafe {
        asm!("ldr {0}, [{1}]", out(reg) word, in(reg) addr,
            options(nostack, preserves_flags, readonly));
    }
    word
}

#[cfg(target_arch = "x86_64")]
const REGISTERS: usize = 6;

/// Stores the registers that functions have to preserve, and returns the stack
/// pointer.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn save_registers(registers: &mut [usize; REGISTERS]) -> usize {
    let stack_pointer;
    // SAFETY: writes exactly the array.
    unsafe {
        asm!(
            "mov [{0}], rbx",
            "mov [{0} + 8], rbp",
            "mov [{0} + 16], r12",
            "mov [{0} + 24], r13",
            "mov [{0} + 32], r14",
            "mov [{0} + 40], r15",
            "mov {1}, rsp",
            in(reg) registers.as_mut_ptr(),
            out(reg) stack_pointer,
            options(nostack, preserves_flags),
        );
    }
    stack_pointer
}

/// # Safety
///
/// `addr` must be readable and aligned.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
unsafe fn read_word(addr: usize) -> usize {
    let word;
    // SAFETY: according to the caller.
    unsafe {
        asm!("mov {0}, [{1}]", out(reg) word, in(reg) addr,
            options(nostack, preserves_flags, readonly));
    }
    word
}

#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
compile_error!("scanning the native stack is not implemented for this architecture");

#[cfg(test)]
mod tests {
    use std::cell::Cell as StdCell;
    use std::hint::black_box;
    use std::rc::Rc;

    use super::*;
    use crate::{Cell, Gc, Heap, Trace};

    struct Counted(
        u64,
        #[expect(dead_code, reason = "counts the cells")] Rc<()>,
    );

    // SAFETY: holds no pointers.
    unsafe impl Trace for Counted {
        fn trace(&self, _: &mut Tracer<'_>) {}
    }
    // SAFETY: the only kind here.
    unsafe impl Cell for Counted {
        const KIND: u8 = 1;
    }

    #[inline(never)]
    fn collect(heap: &mut Heap, base: StackBase) {
        // SAFETY: the tests hold all cells they use in local variables.
        unsafe {
            heap.collect(
                crate::Collection::Major,
                |tracer: &mut Tracer<'_>| tracer.mark_native_stack(base),
                |_| {},
            )
        };
    }

    #[inline(never)]
    fn new_cell(heap: &mut Heap, n: u64, token: &Rc<()>) -> Gc<Counted> {
        // SAFETY: as above.
        unsafe { heap.alloc(Counted(n, token.clone())) }
    }

    /// Overwrites what earlier calls left behind on the stack.
    #[inline(never)]
    fn clear_stack() {
        black_box([0_usize; 512]);
    }

    #[test]
    fn local_variables_are_roots() {
        let token = Rc::new(());
        let mut heap = Heap::new();
        StackBase::enter(|base| {
            // More than there are registers.
            let cells: [Gc<Counted>; 40] =
                std::array::from_fn(|n| new_cell(&mut heap, n as u64, &token));
            let one = new_cell(&mut heap, 100, &token);
            collect(&mut heap, base);
            assert_eq!(one.0, 100);
            for (cell, n) in black_box(cells).iter().zip(0..) {
                assert_eq!(cell.0, n);
            }
        });
        // Nothing in use anymore, apart from leftovers.
        StackBase::enter(|base| {
            clear_stack();
            collect(&mut heap, base);
        });
        assert!(Rc::strong_count(&token) < 10);
    }

    /// Holds a cell in each frame of a recursion, some of them in registers.
    #[inline(never)]
    fn recurse(heap: &mut Heap, base: StackBase, token: &Rc<()>, depth: u64) -> u64 {
        let a = new_cell(heap, depth, token);
        let b = new_cell(heap, depth * 2, token);
        if depth == 0 {
            collect(heap, base);
            return 0;
        }
        let rest = recurse(heap, base, token, depth - 1);
        assert_eq!((a.0, b.0), (depth, depth * 2));
        rest + a.0
    }

    #[test]
    fn frames_further_up_are_scanned() {
        let token = Rc::new(());
        let mut heap = Heap::new();
        let sum = StackBase::enter(|base| recurse(&mut heap, base, &token, 200));
        assert_eq!(sum, 200 * 201 / 2);
    }

    #[test]
    fn garbage_in_a_loop_is_freed() {
        let token = Rc::new(());
        let mut heap = Heap::new();
        let most = StdCell::new(0);
        StackBase::enter(|base| {
            for n in 0..1000 {
                black_box(new_cell(&mut heap, n, &token));
                collect(&mut heap, base);
                most.set(most.get().max(Rc::strong_count(&token)));
            }
        });
        assert!(most.get() < 10, "{}", most.get());
    }
}
