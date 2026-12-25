//! The values of the properties of an object.

use std::alloc::{Layout, alloc, dealloc, handle_alloc_error, realloc};
use std::cell::{Cell, UnsafeCell};
use std::mem::MaybeUninit;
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
    /// Whether the values are in an [`InlineSlots`] instead of memory of their own.
    is_inline: Cell<bool>,
}

/// Room for a few values in the cell itself.
#[repr(transparent)]
pub(crate) struct InlineSlots(UnsafeCell<[MaybeUninit<Value>; InlineSlots::COUNT]>);

impl InlineSlots {
    /// As many as fit without making objects bigger.
    pub const COUNT: usize = 6;

    pub const fn new() -> Self {
        Self(UnsafeCell::new(
            [const { MaybeUninit::uninit() }; Self::COUNT],
        ))
    }
}

impl Slots {
    /// Where the flag is, for machine code.
    pub const DIRTY: usize = std::mem::offset_of!(Self, dirty);

    pub const VALUES: usize = std::mem::offset_of!(Self, values);
    pub const LENGTH: usize = std::mem::offset_of!(Self, length);
    pub const CAPACITY: usize = std::mem::offset_of!(Self, capacity);
    pub const IS_INLINE: usize = std::mem::offset_of!(Self, is_inline);

    const FIRST_CAPACITY: u32 = 4;

    pub const fn new() -> Self {
        Self {
            values: Cell::new(NonNull::dangling()),
            length: Cell::new(0),
            capacity: Cell::new(0),
            dirty: Cell::new(true),
            is_inline: Cell::new(false),
        }
    }

    /// Makes an empty list keep its first values in `room`.
    ///
    /// # Safety
    ///
    /// `room` must be in the same cell, which means that both never move and go away
    /// together. Nothing else may use it.
    #[inline]
    pub unsafe fn use_inline(&self, room: &InlineSlots) {
        debug_assert!(self.capacity.get() == 0);
        // SAFETY: a reference is not null.
        self.values
            .set(unsafe { NonNull::new_unchecked(room.0.get().cast()) });
        self.capacity.set(InlineSlots::COUNT as u32);
        self.is_inline.set(true);
    }

    pub fn capacity(&self) -> u32 {
        self.capacity.get()
    }

    /// Returns how much memory the values take up outside of the cell.
    pub fn bytes(&self) -> usize {
        if self.is_inline.get() {
            0
        } else {
            self.len() * size_of::<Value>()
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
        // of the old capacity if that is not 0 and they are not inline.
        let values = unsafe {
            if self.is_inline.get() {
                let values = alloc(layout);
                if !values.is_null() {
                    let old_values = self.values.get().as_ptr();
                    values
                        .cast::<Cell<Value>>()
                        .copy_from_nonoverlapping(old_values, self.len());
                }
                values
            } else if old == 0 {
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
        self.is_inline.set(false);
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
        if capacity > 0 && !self.is_inline.get() {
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

    #[test]
    fn leaves_the_room_in_the_cell() {
        let (slots, room) = (Slots::new(), InlineSlots::new());
        // SAFETY: neither of the two moves, and nothing else uses `room`.
        unsafe { slots.use_inline(&room) };
        let count = InlineSlots::COUNT as i32;
        (0..count).for_each(|i| slots.push(Value::from_i32(i)));
        assert_eq!((slots.bytes(), slots.capacity()), (0, count as u32));
        (count..20).for_each(|i| slots.push(Value::from_i32(i)));
        assert!(slots.iter().eq((0..20).map(Value::from_i32)));
        assert_eq!(slots.bytes(), 20 * size_of::<Value>());
    }
}
