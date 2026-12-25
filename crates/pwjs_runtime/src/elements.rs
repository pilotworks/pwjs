//! Properties whose key is an array index.

use std::cell::{Cell, UnsafeCell};
use std::collections::BTreeMap;
use std::mem::ManuallyDrop;
use std::ops::{Deref, DerefMut};
use std::ptr::NonNull;

use crate::property::{Attributes, Slot};
use crate::value::Value;

/// How far past its end a dense vector may grow in one step. Beyond that, filling
/// the gap with holes would waste too much.
const MAX_GAP: usize = 1024;

/// The layout is fixed, as machine code reads and writes dense elements.
#[repr(C, u8)]
pub(crate) enum Elements {
    /// Values by index, all with the default attributes. Holes are empty.
    Dense(Values) = 0,
    Sparse(BTreeMap<u32, Slot>) = 1,
}

/// A `Vec` with a fixed layout.
#[repr(C)]
pub(crate) struct Values {
    start: NonNull<Value>,
    length: usize,
    capacity: usize,
}

impl Values {
    const fn new() -> Self {
        Self {
            start: NonNull::dangling(),
            length: 0,
            capacity: 0,
        }
    }

    fn take(&mut self) -> Vec<Value> {
        let old = ManuallyDrop::new(std::mem::replace(self, Self::new()));
        // SAFETY: the parts are from a vector, see `from`, and nothing else has them now.
        unsafe { Vec::from_raw_parts(old.start.as_ptr(), old.length, old.capacity) }
    }

    /// Changes the list with the methods of a vector.
    fn edit<R>(&mut self, f: impl FnOnce(&mut Vec<Value>) -> R) -> R {
        let mut values = self.take();
        let result = f(&mut values);
        *self = values.into();
        result
    }
}

impl From<Vec<Value>> for Values {
    fn from(values: Vec<Value>) -> Self {
        let mut values = ManuallyDrop::new(values);
        Self {
            // SAFETY: a vector is never at address 0.
            start: unsafe { NonNull::new_unchecked(values.as_mut_ptr()) },
            length: values.len(),
            capacity: values.capacity(),
        }
    }
}

impl Drop for Values {
    fn drop(&mut self) {
        drop(self.take());
    }
}

impl Deref for Values {
    type Target = [Value];

    fn deref(&self) -> &[Value] {
        // SAFETY: the parts are from a vector, whose first `length` values are initialized.
        unsafe { std::slice::from_raw_parts(self.start.as_ptr(), self.length) }
    }
}

impl DerefMut for Values {
    fn deref_mut(&mut self) -> &mut [Value] {
        // SAFETY: as above.
        unsafe { std::slice::from_raw_parts_mut(self.start.as_ptr(), self.length) }
    }
}

/// Like `RefCell`, with a fixed layout: the value comes first.
#[repr(C)]
#[derive(Default)]
pub(crate) struct ElementsCell {
    value: UnsafeCell<Elements>,
    /// How many references there are, or -1 for a mutable one.
    borrows: Cell<isize>,
}

pub(crate) struct ElementsRef<'a>(&'a ElementsCell);
pub(crate) struct ElementsMut<'a>(&'a ElementsCell);

impl ElementsCell {
    /// Where the parts are, for machine code: the tag, which is 0 for dense elements, their
    /// address and their number. Machine code only runs while there are no references.
    pub const TAG: usize = 0;
    pub const START: usize = align_of::<Elements>() + std::mem::offset_of!(Values, start);
    pub const LENGTH: usize = align_of::<Elements>() + std::mem::offset_of!(Values, length);

    #[inline(always)]
    pub fn borrow(&self) -> ElementsRef<'_> {
        let borrows = self.borrows.get();
        assert!(borrows >= 0, "the elements are being changed");
        self.borrows.set(borrows + 1);
        ElementsRef(self)
    }

    #[inline(always)]
    pub fn borrow_mut(&self) -> ElementsMut<'_> {
        assert!(self.borrows.get() == 0, "the elements are in use");
        self.borrows.set(-1);
        ElementsMut(self)
    }
}

impl Deref for ElementsRef<'_> {
    type Target = Elements;

    #[inline(always)]
    fn deref(&self) -> &Elements {
        // SAFETY: as long as this exists, there is no mutable reference.
        unsafe { &*self.0.value.get() }
    }
}

impl Drop for ElementsRef<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.0.borrows.set(self.0.borrows.get() - 1);
    }
}

impl Deref for ElementsMut<'_> {
    type Target = Elements;

    #[inline(always)]
    fn deref(&self) -> &Elements {
        // SAFETY: as long as this exists, there is no other reference.
        unsafe { &*self.0.value.get() }
    }
}

impl DerefMut for ElementsMut<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Elements {
        // SAFETY: as above.
        unsafe { &mut *self.0.value.get() }
    }
}

impl Drop for ElementsMut<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.0.borrows.set(0);
    }
}

impl Default for Elements {
    fn default() -> Self {
        Self::Dense(Values::new())
    }
}

impl Elements {
    pub fn of(values: Vec<Value>) -> Self {
        Self::Dense(values.into())
    }

    pub fn get(&self, index: u32) -> Option<Slot> {
        match self {
            Self::Dense(_) => self.dense(index).map(|value| Slot {
                value,
                attributes: Attributes::DEFAULT,
            }),
            Self::Sparse(slots) => slots.get(&index).copied(),
        }
    }

    /// Returns the value at `index` if that takes no further checks.
    #[inline]
    pub fn dense(&self, index: u32) -> Option<Value> {
        match self {
            Self::Dense(values) => {
                let value = *values.get(index as usize)?;
                (!value.is_empty()).then_some(value)
            }
            Self::Sparse(_) => None,
        }
    }

    /// Replaces the value at `index` if that takes no further checks.
    #[inline]
    pub fn replace_dense(&mut self, index: u32, new: Value) -> bool {
        if let Self::Dense(values) = self
            && let Some(value) = values.get_mut(index as usize)
            && !value.is_empty()
        {
            *value = new;
            return true;
        }
        false
    }

    pub fn set(&mut self, index: u32, slot: Slot) {
        if let Self::Dense(values) = self {
            let position = index as usize;
            let fits = position <= values.len() + MAX_GAP.max(values.len() / 4);
            if fits && slot.attributes == Attributes::DEFAULT {
                if position >= values.len() {
                    values.edit(|values| values.resize(position + 1, Value::EMPTY));
                }
                values[position] = slot.value;
                return;
            }
        }
        self.sparse().insert(index, slot);
    }

    fn sparse(&mut self) -> &mut BTreeMap<u32, Slot> {
        if let Self::Dense(values) = self {
            let slots = values.take().into_iter().zip(0..);
            let slots = slots.filter(|(value, _)| !value.is_empty());
            let attributes = Attributes::DEFAULT;
            let slots = slots.map(|(value, index)| (index, Slot { value, attributes }));
            *self = Self::Sparse(slots.collect());
        }
        match self {
            Self::Sparse(slots) => slots,
            Self::Dense(_) => unreachable!("just converted"),
        }
    }

    pub fn remove(&mut self, index: u32) {
        match self {
            Self::Dense(values) => {
                if let Some(value) = values.get_mut(index as usize) {
                    *value = Value::EMPTY;
                }
            }
            Self::Sparse(slots) => {
                slots.remove(&index);
            }
        }
    }

    /// Removes the elements from `length` on, starting with the last. Stops at
    /// one that is not configurable, and returns its index.
    pub fn truncate(&mut self, length: u32) -> Result<(), u32> {
        match self {
            Self::Dense(values) => values.edit(|values| values.truncate(length as usize)),
            Self::Sparse(slots) => {
                while let Some(entry) = slots.last_entry()
                    && *entry.key() >= length
                {
                    if !entry.get().attributes.has(Attributes::CONFIGURABLE) {
                        return Err(*entry.key());
                    }
                    entry.remove();
                }
            }
        }
        Ok(())
    }

    /// Appends a value if the elements are dense and end there.
    #[inline]
    pub fn push_dense(&mut self, index: u32, new: Value) -> bool {
        match self {
            Self::Dense(values) if values.len() == index as usize => {
                values.edit(|values| values.push(new));
                true
            }
            _ => false,
        }
    }

    /// Removes and returns the first element and moves the others down. Returns
    /// `None` if that takes more than moving values.
    pub fn shift(&mut self) -> Option<Value> {
        match self {
            Self::Dense(values) if !values.is_empty() && !values.iter().any(|v| v.is_empty()) => {
                Some(values.edit(|values| values.remove(0)))
            }
            _ => None,
        }
    }

    /// Returns the number of values if they are dense, holes included.
    pub fn dense_len(&self) -> Option<usize> {
        match self {
            Self::Dense(values) => Some(values.len()),
            Self::Sparse(_) => None,
        }
    }

    /// Returns the values of an array that was filled from the start, and that
    /// scripts cannot see.
    pub fn dense_values(&self) -> &[Value] {
        match self {
            Self::Dense(values) => values,
            Self::Sparse(_) => unreachable!("appending keeps the values dense"),
        }
    }

    /// Returns roughly how much memory this takes up.
    pub fn bytes(&self) -> usize {
        match self {
            Self::Dense(values) => values.len() * size_of::<Value>(),
            Self::Sparse(slots) => slots.len() * (size_of::<(u32, Slot)>() * 3 / 2),
        }
    }

    /// Returns the indices in use, in ascending order.
    pub fn indices(&self) -> Vec<u32> {
        match self {
            Self::Dense(values) => {
                let used = values
                    .iter()
                    .zip(0..)
                    .filter(|(value, _)| !value.is_empty());
                used.map(|(_, index)| index).collect()
            }
            Self::Sparse(slots) => slots.keys().copied().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn slot(value: i32, attributes: Attributes) -> Slot {
        Slot {
            value: Value::from_i32(value),
            attributes,
        }
    }

    #[test]
    fn gaps_and_attributes_decide_the_kind() {
        let mut elements = Elements::default();
        elements.set(0, slot(1, Attributes::DEFAULT));
        elements.set(5, slot(2, Attributes::DEFAULT));
        assert_eq!(elements.dense_len(), Some(6));
        assert!(elements.get(3).is_none());
        assert_eq!(elements.indices(), [0, 5]);
        elements.set(1_000_000, slot(3, Attributes::DEFAULT));
        assert_eq!(elements.dense_len(), None);
        assert_eq!(elements.indices(), [0, 5, 1_000_000]);

        let mut elements = Elements::default();
        elements.set(0, slot(1, Attributes::NONE));
        assert_eq!(elements.dense_len(), None);
    }

    #[test]
    fn truncation_stops_at_fixed_elements() {
        let mut elements = Elements::default();
        for index in 0..5 {
            let fixed = index == 2;
            let attributes = if fixed {
                Attributes::NONE
            } else {
                Attributes::DEFAULT
            };
            elements.set(index, slot(0, attributes));
        }
        assert_eq!(elements.truncate(4), Ok(()));
        assert_eq!(elements.truncate(0), Err(2));
        assert_eq!(elements.indices(), [0, 1, 2]);
    }
}
