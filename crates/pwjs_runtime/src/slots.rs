//! The values of the properties of an object.

use std::alloc::{Layout, alloc, dealloc, handle_alloc_error, realloc};
use std::cell::Cell;
use std::ptr::NonNull;

use pwjs_gc::{Trace, Tracer, remember};

use crate::value::Value;

/// A list of values that only grows at the end. Machine code reads and writes it directly,
/// so the layout is fixed: first the address of the values, then how many there are.
#[repr(C)]
pub(crate) struct Slots {
    values: Cell<NonNull<Cell<Value>>>,
    length: Cell<u32>,
    capacity: Cell<u32>,
    /// The write barrier of the cell with these slots: whether the GC has not traced it
    /// yet, or knows already that it changed since.
    dirty: Cell<bool>,
}

impl Slots {
    /// Where the flag is, for machine code.
    pub const DIRTY: usize = std::mem::offset_of!(Self, dirty);

    const FIRST_CAPACITY: u32 = 4;

    pub const fn new() -> Self {
        Self {
            values: Cell::new(NonNull::dangling()),
            length: Cell::new(0),
            capacity: Cell::new(0),
            dirty: Cell::new(true),
        }
    }

    /// Must be called when another part of the cell changes.
    #[inline(always)]
    pub fn mark_dirty(&self) {
        if !self.dirty.get() {
            self.dirty.set(true);
            remember((&raw const *self).addr());
        }
    }

    pub fn trace(&self, tracer: &mut Tracer<'_>) {
        self.dirty.set(false);
        self.iter().for_each(|value| value.trace(tracer));
    }

    pub fn len(&self) -> usize {
        self.length.get() as usize
    }

    fn values(&self) -> &[Cell<Value>] {
        // SAFETY: the first `length` values are initialized. Callers in this file do not
        // keep the result while the list grows.
        unsafe { std::slice::from_raw_parts(self.values.get().as_ptr(), self.len()) }
    }

    #[inline(always)]
    pub fn get(&self, slot: usize) -> Value {
        self.values()[slot].get()
    }

    #[inline(always)]
    pub fn set(&self, slot: usize, value: Value) {
        self.mark_dirty();
        self.values()[slot].set(value);
    }

    #[inline]
    pub fn push(&self, value: Value) {
        self.mark_dirty();
        let length = self.length.get();
        if length == self.capacity.get() {
            self.grow();
        }
        // SAFETY: there is room for one more after the last value.
        unsafe {
            self.values
                .get()
                .add(length as usize)
                .write(Cell::new(value))
        };
        self.length.set(length + 1);
    }

    fn layout(capacity: u32) -> Layout {
        Layout::array::<Value>(capacity as usize).expect("objects do not have this many slots")
    }

    #[cold]
    fn grow(&self) {
        let old = self.capacity.get();
        let new = old
            .checked_mul(2)
            .expect("the capacity fits")
            .max(Self::FIRST_CAPACITY);
        let layout = Self::layout(new);
        // SAFETY: the layout is not empty, and `values` was allocated here with the layout
        // of the old capacity if that is not 0.
        let values = unsafe {
            if old == 0 {
                alloc(layout)
            } else {
                realloc(
                    self.values.get().as_ptr().cast(),
                    Self::layout(old),
                    layout.size(),
                )
            }
        };
        let Some(values) = NonNull::new(values) else {
            handle_alloc_error(layout);
        };
        self.values.set(values.cast());
        self.capacity.set(new);
    }

    /// Keeps only the values in these slots, in this order.
    pub fn keep(&self, slots: &[usize]) {
        let kept: Vec<_> = slots.iter().map(|slot| self.get(*slot)).collect();
        for (slot, value) in kept.iter().enumerate() {
            self.set(slot, *value);
        }
        self.length.set(kept.len() as u32);
    }

    pub fn iter(&self) -> impl Iterator<Item = Value> {
        self.values().iter().map(Cell::get)
    }
}

impl Drop for Slots {
    fn drop(&mut self) {
        let capacity = self.capacity.get();
        if capacity > 0 {
            // SAFETY: allocated in `grow` with this layout. Values need no drop.
            unsafe { dealloc(self.values.get().as_ptr().cast(), Self::layout(capacity)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grows_and_keeps() {
        let slots = Slots::new();
        for i in 0..100 {
            slots.push(Value::from_i32(i));
        }
        slots.set(3, Value::TRUE);
        assert_eq!((slots.len(), slots.get(3)), (100, Value::TRUE));
        assert_eq!(slots.get(99), Value::from_i32(99));
        slots.keep(&[1, 3, 99]);
        slots.push(Value::NULL);
        let expected = [
            Value::from_i32(1),
            Value::TRUE,
            Value::from_i32(99),
            Value::NULL,
        ];
        assert!(slots.iter().eq(expected));
    }
}
