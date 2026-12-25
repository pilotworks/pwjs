//! Code for creating objects, which both compilers use.
//!
//! All of this leaves what is rare to a helper: starting a collection, getting more memory
//! from the system, structures that do not exist yet, and objects with many properties.

use pwjs_runtime::Value;
use pwjs_runtime::jit::Helpers;

use crate::arm64::{Assembler, Cond, Label, Reg, ZERO};
use crate::baseline::{NOT_CELL, VM};

/// Jumps if the value is not an object. Uses registers 9 and 12.
pub fn unless_object(asm: &mut Assembler, helpers: &Helpers, value: Reg, otherwise: Label) {
    asm.and(Reg(9), value, NOT_CELL);
    asm.cmp(Reg(9), ZERO);
    asm.jump_if(Cond::Ne, otherwise);
    // Constants such as `empty` and `false` do not all have one of those bits.
    asm.mov_imm(Reg(12), Value::UNDEFINED.to_bits());
    asm.cmp(value, Reg(12));
    asm.jump_if(Cond::Ls, otherwise);
    asm.load8(Reg(9), value, helpers.cell_kind);
    asm.mov_imm(Reg(12), helpers.object_kind.into());
    asm.cmp(Reg(9), Reg(12));
    asm.jump_if(Cond::Ne, otherwise);
}

/// Creates an object with the structure for children of the object in register 13. The result
/// is in register 0. Uses registers 9 to 14.
pub fn allocate(asm: &mut Assembler, helpers: &Helpers, slow: Label) {
    let (object, structure) = (Reg(0), Reg(14));
    asm.load(structure, Reg(13), helpers.object_children);
    asm.cmp(structure, ZERO);
    asm.jump_if(Cond::Eq, slow);
    asm.load(Reg(9), VM, helpers.vm_allocated);
    asm.load(Reg(10), VM, helpers.vm_limit);
    asm.cmp(Reg(9), Reg(10));
    asm.jump_if(Cond::Hs, slow);
    asm.load(object, VM, helpers.vm_free_object);
    asm.cmp(object, ZERO);
    asm.jump_if(Cond::Eq, slow);
    asm.add_imm(Reg(9), Reg(9), helpers.object_size as u32);
    asm.store(Reg(9), VM, helpers.vm_allocated);
    asm.load(Reg(10), object, helpers.next_free);
    asm.store(Reg(10), VM, helpers.vm_free_object);
    asm.load(Reg(11), VM, helpers.vm_object_image);
    for offset in (0..helpers.object_size).step_by(32) {
        asm.copy_32(object, Reg(11), offset);
    }
    asm.store(structure, object, helpers.object_structure);
    asm.add_imm(Reg(9), object, helpers.object_inline_slots as u32);
    asm.store(Reg(9), object, helpers.object_slots);
}

/// Creates an object like a literal does.
pub fn new_object(asm: &mut Assembler, helpers: &Helpers, slow: Label) {
    asm.load(Reg(13), VM, helpers.vm_object_prototype);
    allocate(asm, helpers, slow);
}

/// Creates the object for `new` with the function in register 10, whose code creates `this`,
/// and the cache in register 11.
pub fn new_instance(asm: &mut Assembler, helpers: &Helpers, slow: Label) {
    let (class, cache, prototype) = (Reg(10), Reg(11), Reg(13));
    asm.load(Reg(9), class, helpers.object_structure);
    asm.load(Reg(12), cache, helpers.call_ic_class);
    asm.cmp(Reg(9), Reg(12));
    asm.jump_if(Cond::Ne, slow);
    asm.load(Reg(9), cache, helpers.call_ic_prototype_slot);
    asm.load(Reg(12), class, helpers.object_slots);
    asm.load_indexed(prototype, Reg(12), Reg(9));
    unless_object(asm, helpers, prototype, slow);
    allocate(asm, helpers, slow);
}

/// Adds a property with the value in register 15 to the object in register 0, if the cache in
/// register 1 knows its structure. Uses registers 9 to 13. `depends_on_prototypes` is for
/// assignments, where a prototype could have a setter.
pub fn add_property(
    asm: &mut Assembler,
    helpers: &Helpers,
    depends_on_prototypes: bool,
    slow: Label,
) {
    let (object, cache, value) = (Reg(0), Reg(1), Reg(15));
    let (count, slots) = (Reg(10), Reg(11));
    asm.load(Reg(9), cache, helpers.ic_before);
    asm.load(Reg(12), object, helpers.object_structure);
    asm.cmp(Reg(9), Reg(12));
    asm.jump_if(Cond::Ne, slow);
    if depends_on_prototypes {
        asm.load32(Reg(9), cache, helpers.ic_epoch);
        asm.load32(Reg(12), VM, helpers.vm_prototype_epoch);
        asm.cmp(Reg(9), Reg(12));
        asm.jump_if(Cond::Ne, slow);
    }
    // The structure does not tell whether the object can change.
    for (offset, wanted) in [
        (helpers.object_is_extensible, Cond::Ne),
        (helpers.object_is_incomplete, Cond::Eq),
        (helpers.object_dirty, Cond::Ne),
        (helpers.object_slots_are_inline, Cond::Ne),
    ] {
        asm.load8(Reg(9), object, offset);
        asm.cmp(Reg(9), ZERO);
        let unwanted = if wanted == Cond::Ne {
            Cond::Eq
        } else {
            Cond::Ne
        };
        asm.jump_if(unwanted, slow);
    }
    asm.load(Reg(9), object, helpers.object_children);
    asm.cmp(Reg(9), ZERO);
    asm.jump_if(Cond::Ne, slow);
    asm.load32(count, object, helpers.object_slot_count);
    asm.load32(Reg(12), object, helpers.object_slot_capacity);
    asm.cmp(count, Reg(12));
    asm.jump_if(Cond::Hs, slow);
    asm.load(slots, object, helpers.object_slots);
    asm.store_indexed(value, slots, count);
    asm.add_imm(count, count, 1);
    asm.store32(count, object, helpers.object_slot_count);
    asm.load(Reg(9), cache, helpers.ic_after);
    asm.store(Reg(9), object, helpers.object_structure);
}
