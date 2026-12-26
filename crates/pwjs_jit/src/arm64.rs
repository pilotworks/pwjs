//! Encodes the ARM64 instructions that the JIT needs.

/// A general register. 31 is the zero register, or the stack pointer in addresses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reg(pub u8);

/// A floating point register.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Float(pub u8);

pub const ZERO: Reg = Reg(31);
/// The stack pointer, for addresses and for adding constants.
pub const SP: Reg = Reg(31);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Cond {
    Eq = 0,
    Ne = 1,
    /// Unsigned: at least.
    Hs = 2,
    /// Unsigned: less.
    Lo = 3,
    /// Negative. After comparing floats: less, and false for NaN.
    Mi = 4,
    Vs = 6,
    Vc = 7,
    /// Unsigned: greater.
    Hi = 8,
    /// Unsigned: at most. After comparing floats, false for NaN.
    Ls = 9,
    Ge = 10,
    Lt = 11,
    Gt = 12,
    Le = 13,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Label(usize);

#[derive(Default)]
pub struct Assembler {
    code: Vec<u32>,
    /// Where each label is, in instructions.
    labels: Vec<Option<usize>>,
    /// Branches to complete, with whether they have a condition.
    branches: Vec<(usize, Label, bool)>,
}

macro_rules! three_registers {
    ($($(#[$meta:meta])* $name:ident($type:ident) = $bits:literal;)*) => {
        $(
            $(#[$meta])*
            pub fn $name(&mut self, dst: $type, a: $type, b: $type) {
                let (dst, a, b) = (u32::from(dst.0), u32::from(a.0), u32::from(b.0));
                self.code.push($bits | b << 16 | a << 5 | dst);
            }
        )*
    };
}

impl Cond {
    /// Returns the condition for the opposite, also if one of the floats was NaN.
    pub fn negate(self) -> u32 {
        self as u32 ^ 1
    }
}

impl Assembler {
    three_registers! {
        add(Reg) = 0x8B00_0000;
        sub(Reg) = 0xCB00_0000;
        and(Reg) = 0x8A00_0000;
        or(Reg) = 0xAA00_0000;
        /// Compares with [`ZERO`] as the destination.
        subs(Reg) = 0xEB00_0000;
        adds32(Reg) = 0x2B00_0000;
        subs32(Reg) = 0x6B00_0000;
        and32(Reg) = 0x0A00_0000;
        or32(Reg) = 0x2A00_0000;
        xor32(Reg) = 0x4A00_0000;
        /// Shifts use the lowest 5 bits, as in JS.
        shl32(Reg) = 0x1AC0_2000;
        shr_unsigned32(Reg) = 0x1AC0_2400;
        shr32(Reg) = 0x1AC0_2800;
        /// The full product of two 32-bit numbers.
        mul32_to64(Reg) = 0x9B20_7C00;
        fadd(Float) = 0x1E60_2800;
        fsub(Float) = 0x1E60_3800;
        fmul(Float) = 0x1E60_0800;
        fdiv(Float) = 0x1E60_1800;
        /// Like `Math.max`, also for -0 and NaN.
        fmax(Float) = 0x1E60_4800;
        fmin(Float) = 0x1E60_5800;
        /// Rounds towards zero.
        div32(Reg) = 0x1AC0_0C00;
    }

    pub fn position(&self) -> usize {
        self.code.len()
    }

    pub fn label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() - 1)
    }

    pub fn bind(&mut self, label: Label) {
        self.labels[label.0] = Some(self.code.len());
    }

    pub fn mov(&mut self, dst: Reg, src: Reg) {
        self.or(dst, ZERO, src);
    }

    /// Loads a constant in as few instructions as parts of it are not zero.
    pub fn mov_imm(&mut self, dst: Reg, value: u64) {
        let mut opcode = 0xD280_0000;
        for part in 0..4 {
            let bits = (value >> (part * 16)) as u32 & 0xFFFF;
            if bits != 0 {
                self.code
                    .push(opcode | part << 21 | bits << 5 | u32::from(dst.0));
                opcode = 0xF280_0000;
            }
        }
        if value == 0 {
            self.code.push(opcode | u32::from(dst.0));
        }
    }

    /// The offsets of variables get large in functions with thousands of them.
    fn memory(&mut self, opcode: u32, register: u8, base: Reg, offset: usize, size: usize) {
        let scaled = offset / size;
        assert!(offset.is_multiple_of(size), "offset {offset}");
        if scaled >= 4096 {
            // Moves the base there and back, so this needs no other register. `is_base` is
            // whether an integer register is also the base.
            const IS_FLOAT: u32 = 1 << 26;
            const IS_LOAD: u32 = 1 << 22;
            let is_base = opcode & IS_FLOAT == 0 && register == base.0;
            // Something could use the memory below the stack pointer in between.
            assert!(base != SP, "offset {offset} on the stack");
            assert!(
                !is_base || opcode & IS_LOAD != 0,
                "a register in its own place"
            );
            let far = (offset >> 12) as u32;
            self.add_pages(base, far);
            self.memory(opcode, register, base, offset & 0xFFF, size);
            if !is_base {
                self.sub_pages(base, far);
            }
            return;
        }
        let base = u32::from(base.0) << 5;
        self.code
            .push(opcode | (scaled as u32) << 10 | base | u32::from(register));
    }

    /// Adds `pages * 4096`.
    fn add_pages(&mut self, register: Reg, pages: u32) {
        assert!(pages < 4096);
        let register = u32::from(register.0);
        self.code
            .push(0x9140_0000 | pages << 10 | register << 5 | register);
    }

    fn sub_pages(&mut self, register: Reg, pages: u32) {
        assert!(pages < 4096);
        let register = u32::from(register.0);
        self.code
            .push(0xD140_0000 | pages << 10 | register << 5 | register);
    }

    pub fn load(&mut self, dst: Reg, base: Reg, offset: usize) {
        self.memory(0xF940_0000, dst.0, base, offset, 8);
    }

    pub fn store(&mut self, src: Reg, base: Reg, offset: usize) {
        self.memory(0xF900_0000, src.0, base, offset, 8);
    }

    pub fn load32(&mut self, dst: Reg, base: Reg, offset: usize) {
        self.memory(0xB940_0000, dst.0, base, offset, 4);
    }

    pub fn store32(&mut self, src: Reg, base: Reg, offset: usize) {
        self.memory(0xB900_0000, src.0, base, offset, 4);
    }

    /// Loads a byte.
    pub fn load8(&mut self, dst: Reg, base: Reg, offset: usize) {
        self.memory(0x3940_0000, dst.0, base, offset, 1);
    }

    /// Moves the upper bits down, filling with zeros.
    pub fn shr_imm(&mut self, dst: Reg, src: Reg, bits: u32) {
        let src = u32::from(src.0) << 5;
        self.code
            .push(0xD340_FC00 | bits << 16 | src | u32::from(dst.0));
    }

    /// Compares two registers.
    pub fn cmp(&mut self, a: Reg, b: Reg) {
        self.subs(ZERO, a, b);
    }

    pub fn cmp32(&mut self, a: Reg, b: Reg) {
        self.subs32(ZERO, a, b);
    }

    pub fn fcmp(&mut self, a: Float, b: Float) {
        self.code
            .push(0x1E60_2000 | u32::from(b.0) << 16 | u32::from(a.0) << 5);
    }

    /// Stores 1 if the condition holds, and 0 otherwise.
    pub fn set_if(&mut self, dst: Reg, cond: Cond) {
        let inverted = cond as u32 ^ 1;
        self.code
            .push(0x9A9F_07E0 | inverted << 12 | u32::from(dst.0));
    }

    fn convert(&mut self, opcode: u32, dst: u8, src: u8) {
        self.code
            .push(opcode | u32::from(src) << 5 | u32::from(dst));
    }

    /// Copies the bits.
    pub fn to_float_bits(&mut self, dst: Float, src: Reg) {
        self.convert(0x9E67_0000, dst.0, src.0);
    }

    /// Copies the bits.
    pub fn from_float_bits(&mut self, dst: Reg, src: Float) {
        self.convert(0x9E66_0000, dst.0, src.0);
    }

    pub fn int32_to_float(&mut self, dst: Float, src: Reg) {
        self.convert(0x1E62_0000, dst.0, src.0);
    }

    /// Rounds towards zero, and to the closest int32 if the number does not fit.
    pub fn float_to_int32(&mut self, dst: Reg, src: Float) {
        self.convert(0x1E78_0000, dst.0, src.0);
    }

    /// Converts like `|` in JS, for any number. Every ARM64 Mac has this.
    pub fn float_to_int32_modulo(&mut self, dst: Reg, src: Float) {
        self.convert(0x1E7E_0000, dst.0, src.0);
    }

    pub fn unsigned32_to_float(&mut self, dst: Float, src: Reg) {
        self.convert(0x1E63_0000, dst.0, src.0);
    }

    pub fn fabs(&mut self, dst: Float, src: Float) {
        self.convert(0x1E60_C000, dst.0, src.0);
    }

    pub fn fsqrt(&mut self, dst: Float, src: Float) {
        self.convert(0x1E61_C000, dst.0, src.0);
    }

    pub fn round_down(&mut self, dst: Float, src: Float) {
        self.convert(0x1E65_4000, dst.0, src.0);
    }

    pub fn round_up(&mut self, dst: Float, src: Float) {
        self.convert(0x1E64_C000, dst.0, src.0);
    }

    pub fn round_to_zero(&mut self, dst: Float, src: Float) {
        self.convert(0x1E65_C000, dst.0, src.0);
    }

    /// Calculates `c - a * b`.
    pub fn multiply_subtract32(&mut self, dst: Reg, a: Reg, b: Reg, c: Reg) {
        let (dst, a, b, c) = (dst.0, a.0, b.0, c.0);
        let sources = u32::from(b) << 16 | u32::from(c) << 10 | u32::from(a) << 5;
        self.code.push(0x1B00_8000 | sources | u32::from(dst));
    }

    pub fn load_float(&mut self, dst: Float, base: Reg, offset: usize) {
        self.memory(0xFD40_0000, dst.0, base, offset, 8);
    }

    pub fn store_float(&mut self, src: Float, base: Reg, offset: usize) {
        self.memory(0xFD00_0000, src.0, base, offset, 8);
    }

    pub fn jump(&mut self, label: Label) {
        self.branches.push((self.code.len(), label, false));
        self.code.push(0x1400_0000);
    }

    pub fn jump_if(&mut self, cond: Cond, label: Label) {
        self.branches.push((self.code.len(), label, true));
        self.code.push(0x5400_0000 | cond as u32);
    }

    /// Jumps unless the condition holds.
    pub fn jump_unless(&mut self, cond: Cond, label: Label) {
        self.branches.push((self.code.len(), label, true));
        self.code.push(0x5400_0000 | cond.negate());
    }

    /// Jumps to the address in a register.
    pub fn jump_to(&mut self, address: Reg) {
        self.code.push(0xD61F_0000 | u32::from(address.0) << 5);
    }

    /// Calls the function at the address in a register.
    pub fn call(&mut self, address: Reg) {
        self.code.push(0xD63F_0000 | u32::from(address.0) << 5);
    }

    /// Loads the word at `base + index * 8`.
    pub fn load_indexed(&mut self, dst: Reg, base: Reg, index: Reg) {
        let (dst, base, index) = (u32::from(dst.0), u32::from(base.0), u32::from(index.0));
        self.code.push(0xF860_7800 | index << 16 | base << 5 | dst);
    }

    /// Stores to `base + index * 8`.
    pub fn store_indexed(&mut self, src: Reg, base: Reg, index: Reg) {
        let (src, base, index) = (u32::from(src.0), u32::from(base.0), u32::from(index.0));
        self.code.push(0xF820_7800 | index << 16 | base << 5 | src);
    }

    /// Loads a word that is up to 32 words below `base`.
    pub fn load_below(&mut self, dst: Reg, base: Reg, words: usize) {
        assert!((1..=32).contains(&words));
        let offset = (-(words as i32 * 8)) as u32 & 0x1FF;
        let base = u32::from(base.0) << 5;
        self.code
            .push(0xF840_0000 | offset << 12 | base | u32::from(dst.0));
    }

    /// Stores a word up to 32 words below `base`.
    pub fn store_below(&mut self, src: Reg, base: Reg, words: usize) {
        assert!((1..=32).contains(&words));
        let offset = (-(words as i32 * 8)) as u32 & 0x1FF;
        let base = u32::from(base.0) << 5;
        self.code
            .push(0xF800_0000 | offset << 12 | base | u32::from(src.0));
    }

    /// Adds a small constant.
    pub fn add_imm(&mut self, dst: Reg, src: Reg, value: u32) {
        assert!(value < 4096);
        let src = u32::from(src.0) << 5;
        self.code
            .push(0x9100_0000 | value << 10 | src | u32::from(dst.0));
    }

    /// Calculates `base + index * 8`.
    pub fn add_scaled(&mut self, dst: Reg, base: Reg, index: Reg) {
        let (base, index) = (u32::from(base.0) << 5, u32::from(index.0) << 16);
        self.code
            .push(0x8B00_0C00 | index | base | u32::from(dst.0));
    }

    /// Copies 32 bytes at an offset. Uses the float registers 16 and 17.
    pub fn copy_32(&mut self, dst: Reg, src: Reg, offset: usize) {
        assert!(offset.is_multiple_of(16) && offset < 1024);
        let operands = (offset as u32 / 16) << 15 | 17 << 10 | 16;
        self.code
            .push(0xAD40_0000 | operands | u32::from(src.0) << 5);
        self.code
            .push(0xAD00_0000 | operands | u32::from(dst.0) << 5);
    }

    /// Subtracts a small constant.
    pub fn sub_imm(&mut self, dst: Reg, src: Reg, value: u32) {
        assert!(value < 4096);
        let src = u32::from(src.0) << 5;
        self.code
            .push(0xD100_0000 | value << 10 | src | u32::from(dst.0));
    }

    pub fn sign_extend32(&mut self, dst: Reg, src: Reg) {
        self.convert(0x9340_7C00, dst.0, src.0);
    }

    pub fn zero_extend32(&mut self, dst: Reg, src: Reg) {
        // Any 32-bit operation clears the upper half.
        self.or32(dst, src, src);
    }

    /// Creates a stack frame, and saves the registers from 19 to 24 in it.
    pub fn save_registers(&mut self) {
        self.code
            .extend([0xA9BC_7BFD, 0xA901_53F3, 0xA902_5BF5, 0xA903_63F7]);
    }

    pub fn restore_registers(&mut self) {
        self.code
            .extend([0xA943_63F7, 0xA942_5BF5, 0xA941_53F3, 0xA8C4_7BFD]);
    }

    /// Like [`Self::save_registers`], for all registers that belong to the caller.
    pub fn save_all_registers(&mut self) {
        self.code.extend([
            0xA9B5_7BFD, // stp x29, x30, [sp, #-176]!
            0xA901_53F3, // stp x19, x20, [sp, #16]
            0xA902_5BF5, // stp x21, x22, [sp, #32]
            0xA903_63F7, // stp x23, x24, [sp, #48]
            0xA904_6BF9, // stp x25, x26, [sp, #64]
            0xA905_73FB, // stp x27, x28, [sp, #80]
            0x6D06_27E8, // stp d8, d9, [sp, #96]
            0x6D07_2FEA, // stp d10, d11, [sp, #112]
            0x6D08_37EC, // stp d12, d13, [sp, #128]
            0x6D09_3FEE, // stp d14, d15, [sp, #144]
        ]);
    }

    pub fn restore_all_registers(&mut self) {
        self.code.extend([
            0x6D49_3FEE,
            0x6D48_37EC,
            0x6D47_2FEA,
            0x6D46_27E8,
            0xA945_73FB,
            0xA944_6BF9,
            0xA943_63F7,
            0xA942_5BF5,
            0xA941_53F3,
            0xA8CB_7BFD,
        ]);
    }

    pub fn fmov(&mut self, dst: Float, src: Float) {
        self.convert(0x1E60_4000, dst.0, src.0);
    }

    pub fn ret(&mut self) {
        self.code.push(0xD65F_03C0);
    }

    /// Returns the code, or `None` if a branch is too long for its instruction.
    ///
    /// # Panics
    ///
    /// Panics if a label that is used was never bound.
    pub fn finish(mut self) -> Option<Vec<u32>> {
        for (at, label, is_conditional) in self.branches {
            let target = self.labels[label.0].expect("every label used is bound");
            let distance = target as i64 - at as i64;
            let (bits, shift) = if is_conditional { (19, 5) } else { (26, 0) };
            let limit = 1_i64 << (bits - 1);
            if !(-limit..limit).contains(&distance) {
                return None;
            }
            self.code[at] |= (distance as u32 & ((1 << bits) - 1)) << shift;
        }
        Some(self.code)
    }
}
