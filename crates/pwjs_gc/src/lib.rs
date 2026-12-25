//! Heap, allocation and the mark-sweep collector.
//!
//! See `docs/memory.md` for the rooting and `unsafe` rules.
//!
//! Nothing is collected before milestone M3. Until then cells live as long as
//! their [`Heap`].

use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::ptr::NonNull;

/// A type that can live in the heap.
///
/// # Safety
///
/// No two types may have the same `KIND`, because [`AnyGc::downcast`] relies on
/// it.
pub unsafe trait Cell: 'static {
    const KIND: u8;
}

struct Header {
    kind: u8,
    free: unsafe fn(NonNull<Header>),
}

/// The header comes first, so that a pointer to the cell is one to the header.
#[repr(C)]
struct GcBox<T> {
    header: Header,
    value: T,
}

/// A pointer to a cell. Copying it does not keep the cell alive.
///
/// Gives out shared references only. Fields that change use `Cell` or
/// `UnsafeCell`.
pub struct Gc<T: Cell>(NonNull<GcBox<T>>);

impl<T: Cell> Clone for Gc<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Cell> Copy for Gc<T> {}

impl<T: Cell> PartialEq for Gc<T> {
    /// Compares identity.
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl<T: Cell> Eq for Gc<T> {}

impl<T: Cell> Hash for Gc<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}

impl<T: Cell> Deref for Gc<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the caller of `Heap::alloc` promised that the cell is alive
        // whenever a `Gc` to it is used. Nobody hands out `&mut` to a cell.
        unsafe { &self.0.as_ref().value }
    }
}

impl<T: Cell + fmt::Debug> fmt::Debug for Gc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

impl<T: Cell> From<Gc<T>> for AnyGc {
    fn from(cell: Gc<T>) -> Self {
        Self(cell.0.cast())
    }
}

/// A pointer to a cell of any type.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AnyGc(NonNull<Header>);

impl AnyGc {
    pub fn kind(self) -> u8 {
        // SAFETY: the cell is alive, as for `Gc::deref`.
        unsafe { self.0.as_ref().kind }
    }

    pub fn downcast<T: Cell>(self) -> Option<Gc<T>> {
        (self.kind() == T::KIND).then(|| Gc(self.0.cast()))
    }

    /// Returns the address, for [`Self::from_addr`].
    pub fn addr(self) -> usize {
        self.0.as_ptr().expose_provenance()
    }

    /// Turns an address back into a pointer.
    ///
    /// # Safety
    ///
    /// `addr` must come from [`Self::addr`], and the cell must still be alive.
    pub unsafe fn from_addr(addr: usize) -> Self {
        let ptr = std::ptr::with_exposed_provenance_mut(addr);
        // SAFETY: `addr` came from a `NonNull`.
        Self(unsafe { NonNull::new_unchecked(ptr) })
    }
}

/// Owns all cells and frees them when dropped.
#[derive(Default)]
pub struct Heap {
    cells: Vec<NonNull<Header>>,
}

impl Heap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Moves `value` to the heap.
    ///
    /// # Safety
    ///
    /// The result, and everything made from it, must not be used after the heap
    /// is dropped.
    pub unsafe fn alloc<T: Cell>(&mut self, value: T) -> Gc<T> {
        let header = Header {
            kind: T::KIND,
            free: free::<T>,
        };
        let cell = NonNull::from(Box::leak(Box::new(GcBox { header, value })));
        // `Value` has room for 48 bits.
        assert!(cell.addr().get() >> 48 == 0, "heap address out of range");
        self.cells.push(cell.cast());
        Gc(cell)
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        for cell in self.cells.drain(..) {
            // SAFETY: `alloc` stored the matching `free` for this cell, and
            // draining the list ensures that it runs once.
            unsafe { (cell.as_ref().free)(cell) }
        }
    }
}

/// # Safety
///
/// `cell` must come from `Heap::alloc::<T>` and must not be used again.
unsafe fn free<T>(cell: NonNull<Header>) {
    // SAFETY: `alloc` leaked a box of exactly this type.
    drop(unsafe { Box::from_raw(cell.cast::<GcBox<T>>().as_ptr()) });
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    struct A {
        _token: Rc<()>,
    }
    struct B(u64);

    // SAFETY: the kinds differ.
    unsafe impl Cell for A {
        const KIND: u8 = 1;
    }
    // SAFETY: as above.
    unsafe impl Cell for B {
        const KIND: u8 = 2;
    }

    #[test]
    fn downcast_checks_the_type() {
        let mut heap = Heap::new();
        // SAFETY: nothing outlives `heap`.
        let b = unsafe { heap.alloc(B(7)) };
        let any = AnyGc::from(b);
        assert!(any.downcast::<A>().is_none());
        assert!(any.downcast::<B>() == Some(b));
        // SAFETY: `b` is alive.
        let again = unsafe { AnyGc::from_addr(any.addr()) };
        assert_eq!(again.downcast::<B>().map(|b| (*b).0), Some(7));
    }

    #[test]
    fn dropping_the_heap_drops_the_cells() {
        let token = Rc::new(());
        let mut heap = Heap::new();
        for _ in 0..3 {
            // SAFETY: the results are not used.
            unsafe {
                heap.alloc(A {
                    _token: token.clone(),
                })
            };
        }
        assert_eq!(Rc::strong_count(&token), 4);
        drop(heap);
        assert_eq!(Rc::strong_count(&token), 1);
    }
}
