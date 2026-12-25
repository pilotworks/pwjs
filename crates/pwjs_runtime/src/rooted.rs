//! Lists of values for native code.

use std::cell::{Ref, RefCell};

use pwjs_gc::Gc;

use crate::value::Value;
use crate::vm::Vm;

/// The cell behind a [`RootedVec`].
#[derive(Default)]
pub(crate) struct ValueList(RefCell<Vec<Value>>);

/// A list of values that the GC can see, unlike a `Vec<Value>`.
///
/// The values are in a cell. Holding on to the list keeps that cell alive, as the
/// GC scans the native stack.
#[derive(Clone, Copy)]
pub(crate) struct RootedVec(Gc<ValueList>);

impl RootedVec {
    pub fn new(vm: &mut Vm) -> Self {
        Self(vm.alloc(ValueList::default()))
    }

    pub fn push(self, value: Value) {
        self.0.0.borrow_mut().push(value);
    }

    pub fn extend(self, values: &[Value]) {
        self.0.0.borrow_mut().extend_from_slice(values);
    }

    pub fn len(self) -> usize {
        self.0.0.borrow().len()
    }

    pub fn get(self, index: usize) -> Value {
        self.0.0.borrow()[index]
    }

    /// Returns all values. The list must not change while they are in use.
    pub fn values(&self) -> Ref<'_, [Value]> {
        Ref::map(self.0.0.borrow(), Vec::as_slice)
    }
}
