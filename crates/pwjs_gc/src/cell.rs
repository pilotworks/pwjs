use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::ptr::NonNull;

use crate::heap::Tracer;

/// Something that holds pointers to cells.
///
/// # Safety
///
/// `trace` must report every `Gc` and `AnyGc` that the value holds. The collector
/// frees cells that are not reported.
pub unsafe trait Trace {
    fn trace(&self, tracer: &mut Tracer<'_>);
}

/// A type that can live in the heap.
///
/// Its `Drop` must not touch other cells, which may be gone already.
///
/// # Safety
///
/// No two types may have the same `KIND`, because [`AnyGc::downcast`] relies on
/// it. It must not be 255, which marks free cells.
pub unsafe trait Cell: Trace + 'static {
    const KIND: u8;

    /// Whether [`Self::clear_weak`] does anything.
    const HAS_WEAK: bool = false;

    /// Drops pointers to cells that did not survive. This is for pointers that
    /// `trace` leaves out on purpose. Runs once marking is complete.
    fn clear_weak(&self, _tracer: &Tracer<'_>) {}

    /// Whether [`Self::trace_ephemerons`] does anything.
    const HAS_EPHEMERONS: bool = false;

    /// Reports pointers that only count if certain other cells are marked. Runs again
    /// whenever more cells were marked.
    fn trace_ephemerons(&self, _tracer: &mut Tracer<'_>) {}

    /// Whether [`Self::can_change`] can be true.
    const HAS_CHANGING: bool = false;

    /// Whether the cell can get a pointer to another cell without a call of [`remember`].
    /// Every minor collection traces such cells. Must not become true later.
    fn can_change(&self) -> bool {
        false
    }

    /// How much memory outside the heap belongs to this cell, roughly.
    fn extra_bytes(&self) -> usize {
        0
    }
}

/// The kind of cells that are not in use.
pub(crate) const FREE: u8 = u8::MAX;

/// What the collector needs to know about a type.
pub(crate) struct CellInfo {
    pub trace: unsafe fn(NonNull<Header>, &mut Tracer<'_>),
    pub clear_weak: Option<unsafe fn(NonNull<Header>, &Tracer<'_>)>,
    pub trace_ephemerons: Option<unsafe fn(NonNull<Header>, &mut Tracer<'_>)>,
    pub can_change: Option<unsafe fn(NonNull<Header>) -> bool>,
    pub extra_bytes: unsafe fn(NonNull<Header>) -> usize,
    pub drop: unsafe fn(NonNull<Header>),
}

/// What the last collections found out about a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Age {
    /// Allocated since the last collection, or not reached so far by this one.
    Young,
    /// Reached by the current collection.
    Reached,
    /// Survived a collection. Only a major one looks at it again.
    Old,
}

pub(crate) struct Header {
    pub info: &'static CellInfo,
    pub kind: u8,
    pub age: std::cell::Cell<Age>,
}

/// The header comes first, so that a pointer to the cell is one to the header.
#[repr(C)]
pub(crate) struct GcBox<T> {
    pub header: Header,
    pub value: T,
}

impl<T: Cell> GcBox<T> {
    const INFO: CellInfo = CellInfo {
        trace: |cell, tracer| {
            // SAFETY: the header of a cell of this type leads here.
            unsafe { cell.cast::<Self>().as_ref() }.value.trace(tracer);
        },
        clear_weak: if T::HAS_WEAK {
            Some(|cell, tracer| {
                // SAFETY: as above.
                unsafe { cell.cast::<Self>().as_ref() }
                    .value
                    .clear_weak(tracer);
            })
        } else {
            None
        },
        trace_ephemerons: if T::HAS_EPHEMERONS {
            Some(|cell, tracer| {
                // SAFETY: as above.
                unsafe { cell.cast::<Self>().as_ref() }
                    .value
                    .trace_ephemerons(tracer);
            })
        } else {
            None
        },
        can_change: if T::HAS_CHANGING {
            Some(|cell| {
                // SAFETY: as above.
                unsafe { cell.cast::<Self>().as_ref() }.value.can_change()
            })
        } else {
            None
        },
        extra_bytes: |cell| {
            // SAFETY: as above.
            unsafe { cell.cast::<Self>().as_ref() }.value.extra_bytes()
        },
        drop: |cell| {
            // SAFETY: as above. The heap calls this once, before reusing the
            // memory.
            unsafe { cell.cast::<Self>().drop_in_place() }
        },
    };

    pub fn new(value: T) -> Self {
        Self {
            header: Header {
                info: &Self::INFO,
                kind: T::KIND,
                age: std::cell::Cell::new(Age::Young),
            },
            value,
        }
    }
}

/// A pointer to a cell.
///
/// Local variables that are still going to be used keep the cell alive, since
/// the collector scans the native stack. Copies elsewhere need to be traced.
///
/// Gives out shared references only. Fields that change use `Cell` or
/// `UnsafeCell`.
pub struct Gc<T: Cell> {
    // Not a tuple field, as `cell.0` should lead to the contents.
    pub(crate) ptr: NonNull<GcBox<T>>,
}

impl<T: Cell> Gc<T> {
    /// Where the value starts, in bytes from the address of a pointer. For the JIT.
    pub const VALUE_OFFSET: usize = std::mem::offset_of!(GcBox<T>, value);

    /// Where the byte with [`Cell::KIND`] is, in bytes from the address of a pointer.
    pub const KIND_OFFSET: usize =
        std::mem::offset_of!(GcBox<T>, header) + std::mem::offset_of!(Header, kind);

    /// Keeps the cell alive up to this point.
    ///
    /// Needed after using a reference to memory that the cell owns outside the
    /// heap, such as the contents of a `Box`. The compiler may have dropped the
    /// pointer to the cell itself by then.
    #[inline(always)]
    pub fn keep_alive(self) {
        // SAFETY: this does nothing, but the compiler has to assume that it uses
        // the pointer.
        unsafe {
            std::arch::asm!("/* {0} */", in(reg) self.ptr.as_ptr(), options(nostack, preserves_flags));
        }
    }
}

impl<T: Cell> Clone for Gc<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: Cell> Copy for Gc<T> {}

impl<T: Cell> PartialEq for Gc<T> {
    /// Compares identity.
    fn eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }
}

impl<T: Cell> Eq for Gc<T> {}

impl<T: Cell> Hash for Gc<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.ptr.hash(state);
    }
}

impl<T: Cell> Deref for Gc<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the caller of `Heap::alloc` promised that the cell is alive
        // whenever a `Gc` to it is used. Nobody hands out `&mut` to a cell.
        unsafe { &self.ptr.as_ref().value }
    }
}

impl<T: Cell + fmt::Debug> fmt::Debug for Gc<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (**self).fmt(f)
    }
}

// SAFETY: reports the one pointer.
unsafe impl<T: Cell> Trace for Gc<T> {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        tracer.mark((*self).into());
    }
}

impl<T: Cell> From<Gc<T>> for AnyGc {
    fn from(cell: Gc<T>) -> Self {
        Self(cell.ptr.cast())
    }
}

/// A pointer to a cell of any type.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AnyGc(pub(crate) NonNull<Header>);

impl AnyGc {
    pub fn kind(self) -> u8 {
        // SAFETY: the cell is alive, as for `Gc::deref`.
        unsafe { self.0.as_ref().kind }
    }

    pub fn downcast<T: Cell>(self) -> Option<Gc<T>> {
        (self.kind() == T::KIND).then(|| Gc { ptr: self.0.cast() })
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

macro_rules! trace_each {
    ($($type:ty),*) => {
        $(
            // SAFETY: reports every element.
            unsafe impl<T: Trace> Trace for $type {
                fn trace(&self, tracer: &mut Tracer<'_>) {
                    self.iter().for_each(|value| value.trace(tracer));
                }
            }
        )*
    };
}

trace_each!(Option<T>, [T], Box<[T]>, Vec<T>);

// SAFETY: reports both parts.
unsafe impl<A: Trace, B: Trace> Trace for (A, B) {
    fn trace(&self, tracer: &mut Tracer<'_>) {
        self.0.trace(tracer);
        self.1.trace(tracer);
    }
}
