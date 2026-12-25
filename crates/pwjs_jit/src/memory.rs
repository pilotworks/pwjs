//! Memory for machine code.
//!
//! macOS only allows memory that can be both written and executed with `MAP_JIT`, and each
//! thread switches between the two.

use std::ptr::NonNull;

unsafe extern "C" {
    fn sys_icache_invalidate(start: *mut libc::c_void, length: usize);
}

/// Machine code that can run. Freed when this is dropped.
pub struct CodeMemory {
    start: NonNull<u32>,
    bytes: usize,
}

impl CodeMemory {
    /// Returns `None` if the system does not allow it.
    pub fn new(code: &[u32]) -> Option<Self> {
        let bytes = size_of_val(code).max(1);
        // SAFETY: asks for new memory, which affects nothing else.
        let start = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                bytes,
                libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                libc::MAP_PRIVATE | libc::MAP_ANON | libc::MAP_JIT,
                -1,
                0,
            )
        };
        if start == libc::MAP_FAILED {
            return None;
        }
        let start = NonNull::new(start.cast::<u32>())?;
        // SAFETY: the memory is new and big enough. This thread runs no code from such
        // memory before it switches back.
        unsafe {
            libc::pthread_jit_write_protect_np(0);
            start.copy_from_nonoverlapping(NonNull::from(code).cast(), code.len());
            libc::pthread_jit_write_protect_np(1);
            sys_icache_invalidate(start.as_ptr().cast(), bytes);
        }
        Some(Self { start, bytes })
    }

    /// Returns the address of the instruction at `index`.
    pub fn address(&self, index: usize) -> *const u32 {
        assert!(index * 4 < self.bytes);
        // SAFETY: in bounds, as just checked.
        unsafe { self.start.as_ptr().add(index) }
    }
}

impl Drop for CodeMemory {
    fn drop(&mut self) {
        // SAFETY: `new` mapped exactly this, and nobody runs code that was dropped.
        unsafe { libc::munmap(self.start.as_ptr().cast(), self.bytes) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::arm64::{Assembler, Cond, Float, Reg, ZERO};

    /// Runs code that gets two arguments and returns a number.
    fn run(a: u64, b: u64, build: impl FnOnce(&mut Assembler)) -> u64 {
        let mut assembler = Assembler::default();
        build(&mut assembler);
        assembler.ret();
        let memory = CodeMemory::new(&assembler.finish().unwrap()).unwrap();
        // SAFETY: the code follows the C calling convention, as it only uses registers that
        // belong to the callee.
        let function: extern "C" fn(u64, u64) -> u64 =
            unsafe { std::mem::transmute(memory.address(0)) };
        function(a, b)
    }

    const A: Reg = Reg(0);
    const B: Reg = Reg(1);
    const T: Reg = Reg(9);

    #[test]
    fn integers() {
        for value in [
            0,
            1,
            0xFFFF,
            0x1_0000,
            0xFFFE_0000_0000_0000,
            u64::MAX,
            0x1234_0000_5678,
        ] {
            assert_eq!(run(0, 0, |a| a.mov_imm(A, value)), value);
        }
        assert_eq!(run(7, 5, |a| a.add(A, A, B)), 12);
        assert_eq!(run(7, 5, |a| a.sub(A, A, B)), 2);
        assert_eq!(run(6, 3, |a| a.and(A, A, B)), 2);
        assert_eq!(run(6, 3, |a| a.or(A, A, B)), 7);
        assert_eq!(run(6, 3, |a| a.xor32(A, A, B)), 5);
        assert_eq!(run(1, 33, |a| a.shl32(A, A, B)), 2);
        assert_eq!(
            run(u64::from(-8_i32 as u32), 1, |a| a.shr32(A, A, B)) as u32 as i32,
            -4
        );
        assert_eq!(
            run(u64::from(-8_i32 as u32), 1, |a| a.shr_unsigned32(A, A, B)),
            0x7FFF_FFFC
        );
        assert_eq!(
            run(-3_i32 as u32 as u64, 4, |a| a.mul32_to64(A, A, B)) as i64,
            -12
        );
        assert_eq!(run(0xFFFE << 48, 0, |a| a.shr_imm(A, A, 49)), 0x7FFF);
    }

    #[test]
    fn overflow_and_conditions() {
        let overflows = |x: i32, y: i32| {
            run(x as u32 as u64, y as u32 as u64, |a| {
                a.adds32(T, A, B);
                a.set_if(A, Cond::Vs);
            })
        };
        assert_eq!(overflows(i32::MAX, 1), 1);
        assert_eq!(overflows(i32::MAX, -1), 0);
        let less = |x: i32, y: i32| {
            run(x as u32 as u64, y as u32 as u64, |a| {
                a.cmp32(A, B);
                a.set_if(A, Cond::Lt);
            })
        };
        assert_eq!((less(-1, 1), less(1, -1), less(1, 1)), (1, 0, 0));
    }

    #[test]
    fn floats() {
        let (x, y) = (Float(0), Float(1));
        let calculate = |a: f64, b: f64, f: fn(&mut Assembler, Float, Float, Float)| {
            f64::from_bits(run(a.to_bits(), b.to_bits(), |asm| {
                asm.to_float_bits(x, A);
                asm.to_float_bits(y, B);
                f(asm, x, x, y);
                asm.from_float_bits(A, x);
            }))
        };
        assert_eq!(calculate(1.5, 2.0, Assembler::fadd), 3.5);
        assert_eq!(calculate(1.5, 2.0, Assembler::fsub), -0.5);
        assert_eq!(calculate(1.5, 2.0, Assembler::fmul), 3.0);
        assert_eq!(calculate(1.5, 2.0, Assembler::fdiv), 0.75);
        for (n, expected) in [
            (4294967298.7, 2),
            (-1.9, -1),
            (f64::NAN, 0),
            (2147483648.0, i32::MIN),
        ] {
            let result = run(f64::to_bits(n), 0, |a| {
                a.to_float_bits(x, A);
                a.float_to_int32_modulo(A, x);
            });
            assert_eq!(result as i32, expected, "{n}");
        }
        // Neither holds for NaN.
        for (a, b, expected) in [
            (1.0, 2.0, 3),
            (2.0, 2.0, 1),
            (3.0, 2.0, 0),
            (f64::NAN, 1.0, 0),
        ] {
            let result = run(f64::to_bits(a), f64::to_bits(b), |asm| {
                asm.to_float_bits(x, A);
                asm.to_float_bits(y, B);
                asm.fcmp(x, y);
                asm.set_if(A, Cond::Mi);
                asm.set_if(T, Cond::Ls);
                asm.add(A, A, A);
                asm.or(A, A, T);
            });
            assert_eq!(result, expected, "{a} {b}");
        }
        assert_eq!(
            run(5, 0, |a| {
                a.int32_to_float(x, A);
                a.float_to_int32(A, x);
            }),
            5
        );
    }

    #[test]
    fn memory_and_loops() {
        let mut values = [3_u64, 4, 5];
        let sum = run(values.as_mut_ptr() as u64, 3, |a| {
            let (again, done) = (a.label(), a.label());
            let (sum, one, eight, value) = (Reg(10), Reg(11), Reg(12), Reg(13));
            a.mov(sum, ZERO);
            a.mov_imm(one, 1);
            a.mov_imm(eight, 8);
            a.bind(again);
            a.cmp(B, ZERO);
            a.jump_if(Cond::Eq, done);
            a.load(value, A, 0);
            a.add(sum, sum, value);
            a.store(sum, A, 0);
            a.add(A, A, eight);
            a.sub(B, B, one);
            a.jump(again);
            a.bind(done);
            a.mov(A, sum);
        });
        assert_eq!((sum, values), (12, [3, 7, 12]));
    }
}
