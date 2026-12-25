//! Lists of values for native code.

use std::cell::{Ref, RefCell};
use std::rc::{Rc, Weak};

use pwjs_gc::{Trace, Tracer};

use crate::value::Value;
use crate::vm::Vm;

/// A list that the GC can see, unlike a `Vec<Value>`. Its contents stay alive
/// until it is dropped.
pub(crate) struct RootedVec<T = Value>(Rc<RefCell<Vec<T>>>);

impl<T: Trace + Copy + 'static> RootedVec<T> {
    pub fn new(vm: &mut Vm) -> Self {
        let list = Rc::new(RefCell::new(Vec::new()));
        vm.root_lists.register(Rc::downgrade(&list) as _);
        Self(list)
    }

    pub fn push(&self, value: T) {
        self.0.borrow_mut().push(value);
    }

    pub fn extend(&self, values: &[T]) {
        self.0.borrow_mut().extend_from_slice(values);
    }

    pub fn truncate(&self, length: usize) {
        self.0.borrow_mut().truncate(length);
    }

    pub fn len(&self) -> usize {
        self.0.borrow().len()
    }

    pub fn get(&self, index: usize) -> T {
        self.0.borrow()[index]
    }

    /// Returns all values. The list must not change while they are in use.
    pub fn values(&self) -> Ref<'_, [T]> {
        Ref::map(self.0.borrow(), Vec::as_slice)
    }
}

/// Goes through the list while keeping all of it alive.
pub(crate) struct RootedIter<T> {
    list: RootedVec<T>,
    next: usize,
}

impl<T: Trace + Copy + 'static> IntoIterator for RootedVec<T> {
    type Item = T;
    type IntoIter = RootedIter<T>;

    fn into_iter(self) -> RootedIter<T> {
        let next = 0;
        RootedIter { list: self, next }
    }
}

impl<T: Trace + Copy + 'static> Iterator for RootedIter<T> {
    type Item = T;

    fn next(&mut self) -> Option<T> {
        let value = self.list.0.borrow().get(self.next).copied();
        self.next += 1;
        value
    }
}

trait TraceList {
    fn trace_list(&self, tracer: &mut Tracer<'_>);
}

impl<T: Trace> TraceList for RefCell<Vec<T>> {
    fn trace_list(&self, tracer: &mut Tracer<'_>) {
        self.borrow().trace(tracer);
    }
}

/// All the lists that exist.
#[derive(Default)]
pub(crate) struct RootLists {
    lists: Vec<Weak<dyn TraceList>>,
    /// Remove dropped lists once there are this many entries.
    limit: usize,
}

impl RootLists {
    fn register(&mut self, list: Weak<dyn TraceList>) {
        if self.lists.len() >= self.limit {
            self.lists.retain(|list| list.strong_count() > 0);
            self.limit = (self.lists.len() * 2).max(64);
        }
        self.lists.push(list);
    }

    pub fn trace(&self, tracer: &mut Tracer<'_>) {
        for list in self.lists.iter().filter_map(Weak::upgrade) {
            list.trace_list(tracer);
        }
    }
}
