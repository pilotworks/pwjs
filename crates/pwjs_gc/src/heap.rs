use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::collections::HashSet;
use std::ptr::NonNull;

use crate::cell::{AnyGc, Cell, CellInfo, FREE, Gc, GcBox, Header};

/// Blocks are aligned to their size, so that masking an address finds the block.
const BLOCK_SIZE: usize = 16 * 1024;
/// Space for [`BlockHeader`], which keeps the cells aligned.
const FIRST_CELL: usize = 16;
const CELL_SIZES: [usize; 10] = [32, 48, 64, 96, 128, 192, 256, 384, 512, 1024];

/// How much gets allocated at least between two collections.
const MIN_BUDGET: usize = 8 * 1024 * 1024;

const BLOCK_LAYOUT: Layout = match Layout::from_size_align(BLOCK_SIZE, BLOCK_SIZE) {
    Ok(layout) => layout,
    Err(_) => panic!("the block layout is valid"),
};

struct BlockHeader {
    cell_size: usize,
}

/// What a cell holds while it is not in use, after its header.
#[repr(C)]
struct FreeCell {
    header: Header,
    next: Option<NonNull<FreeCell>>,
}

static FREE_INFO: CellInfo = CellInfo {
    trace: |_, _| unreachable!("a free cell was traced"),
    clear_weak: None,
    trace_ephemerons: None,
    extra_bytes: |_| 0,
    drop: |_| unreachable!("a free cell was dropped"),
};

/// Owns all cells, and frees the ones that nothing reaches.
pub struct Heap {
    blocks: Vec<NonNull<BlockHeader>>,
    /// The addresses of all blocks, to check whether a word points into one.
    block_addrs: HashSet<usize>,
    free: [Option<NonNull<FreeCell>>; CELL_SIZES.len()],
    /// Bytes allocated since the last collection.
    allocated: usize,
    /// How many bytes to allocate until the next one.
    budget: usize,
    /// Bytes in use after the last collection.
    live: usize,
    /// Collect after this many allocations, for testing.
    stress: Option<u32>,
    allocations: u32,
}

impl Default for Heap {
    fn default() -> Self {
        Self::new()
    }
}

impl Heap {
    pub fn new() -> Self {
        Self {
            blocks: Vec::new(),
            block_addrs: HashSet::new(),
            free: [None; CELL_SIZES.len()],
            allocated: 0,
            budget: MIN_BUDGET,
            live: 0,
            stress: None,
            allocations: 0,
        }
    }

    /// Makes [`Self::should_collect`] return `true` for every `interval`th
    /// allocation. Slow, but it finds missing roots.
    pub fn set_stress(&mut self, interval: Option<u32>) {
        self.stress = interval;
    }

    /// Whether to collect before the next allocation.
    #[inline]
    pub fn should_collect(&self) -> bool {
        self.allocated >= self.budget
            || self
                .stress
                .is_some_and(|interval| self.allocations >= interval)
    }

    /// Returns roughly how many bytes are in use, garbage included.
    pub fn bytes(&self) -> usize {
        self.live + self.allocated
    }

    /// Records that a cell got bigger outside the heap.
    #[inline]
    pub fn add_bytes(&mut self, bytes: usize) {
        self.allocated += bytes;
    }

    /// Moves `value` to the heap. Never collects.
    ///
    /// # Safety
    ///
    /// The result, and everything made from it, must not be used after the heap
    /// is dropped, nor after a collection that did not reach the cell.
    pub unsafe fn alloc<T: Cell>(&mut self, value: T) -> Gc<T> {
        const { assert!(align_of::<GcBox<T>>() <= FIRST_CELL) };
        let class = const { size_class(size_of::<GcBox<T>>()) };
        self.allocated += CELL_SIZES[class] + value.extra_bytes();
        self.allocations = self.allocations.saturating_add(1);
        if self.free[class].is_none() {
            self.add_block(class);
        }
        let cell = self.free[class].expect("the new block has free cells");
        // SAFETY: the list only holds free cells, which are big enough for this
        // class.
        unsafe {
            self.free[class] = cell.as_ref().next;
            let cell = cell.cast::<GcBox<T>>();
            cell.write(GcBox::new(value));
            Gc { ptr: cell }
        }
    }

    fn add_block(&mut self, class: usize) {
        // SAFETY: the layout is not empty.
        let block = unsafe { alloc(BLOCK_LAYOUT) };
        let Some(block) = NonNull::new(block.cast::<BlockHeader>()) else {
            handle_alloc_error(BLOCK_LAYOUT);
        };
        // `Value` has room for 48 bits.
        assert!(block.addr().get() >> 48 == 0, "heap address out of range");
        let cell_size = CELL_SIZES[class];
        // SAFETY: the block is new, and all of this is inside it.
        unsafe {
            block.write(BlockHeader { cell_size });
            for index in (0..cells_per_block(cell_size)).rev() {
                self.add_free_cell(class, cell_at(block, cell_size, index));
            }
        }
        block.as_ptr().expose_provenance();
        self.block_addrs.insert(block.addr().get());
        self.blocks.push(block);
    }

    /// # Safety
    ///
    /// `cell` must be in a block of this class and not be in use.
    unsafe fn add_free_cell(&mut self, class: usize, cell: NonNull<Header>) {
        let free = FreeCell {
            header: Header {
                info: &FREE_INFO,
                kind: FREE,
                is_marked: std::cell::Cell::new(false),
            },
            next: self.free[class],
        };
        let cell = cell.cast::<FreeCell>();
        // SAFETY: every cell size has room for this.
        unsafe { cell.write(free) };
        self.free[class] = Some(cell);
    }

    /// Returns the cell that `word` points to, or into, if there is one in use.
    fn find_cell(&self, word: usize) -> Option<AnyGc> {
        let block = word & !(BLOCK_SIZE - 1);
        if !self.block_addrs.contains(&block) {
            return None;
        }
        let block: *mut BlockHeader = std::ptr::with_exposed_provenance_mut(block);
        let block = NonNull::new(block)?;
        // SAFETY: this is one of our blocks, and `index` is checked before use.
        unsafe {
            let cell_size = block.as_ref().cell_size;
            let index = (word % BLOCK_SIZE).checked_sub(FIRST_CELL)? / cell_size;
            if index >= cells_per_block(cell_size) {
                return None;
            }
            let cell = cell_at(block, cell_size, index);
            (cell.as_ref().kind != FREE).then_some(AnyGc(cell))
        }
    }

    /// Frees every cell that `trace_roots` does not lead to. `clear_weak` runs
    /// after marking, to drop weak pointers from outside the heap.
    ///
    /// # Safety
    ///
    /// The roots must include every cell that is still going to be used.
    pub unsafe fn collect(
        &mut self,
        trace_roots: impl FnOnce(&mut Tracer<'_>),
        clear_weak: impl FnOnce(&Tracer<'_>),
    ) {
        let mut tracer = Tracer {
            heap: self,
            pending: Vec::new(),
            weak: Vec::new(),
            ephemerons: Vec::new(),
        };
        trace_roots(&mut tracer);
        tracer.trace_all();
        clear_weak(&tracer);
        for (cell, clear) in &tracer.weak {
            // SAFETY: the cell is marked, and the function comes from its header.
            unsafe { clear(*cell, &tracer) };
        }
        // SAFETY: all cells to keep are marked.
        unsafe { self.sweep() };
        self.allocated = 0;
        self.allocations = 0;
        self.budget = self.live.max(MIN_BUDGET);
    }

    /// Frees the cells that are not marked, and removes the marks.
    ///
    /// # Safety
    ///
    /// Cells without a mark must not be used again.
    unsafe fn sweep(&mut self) {
        self.live = 0;
        self.free = [None; CELL_SIZES.len()];
        for block in std::mem::take(&mut self.blocks) {
            // SAFETY: `block` is one of ours, and the indices are in bounds.
            unsafe {
                let cell_size = block.as_ref().cell_size;
                let class = size_class(cell_size);
                let cells = (0..cells_per_block(cell_size)).rev();
                let cells = cells.map(|index| cell_at(block, cell_size, index));
                let mut in_use = 0;
                let free = self.free[class];
                for cell in cells {
                    let header = cell.as_ref();
                    if header.is_marked.replace(false) {
                        in_use += 1;
                        self.live += cell_size + (header.info.extra_bytes)(cell);
                        continue;
                    }
                    if header.kind != FREE {
                        (header.info.drop)(cell);
                        poison(cell, cell_size);
                    }
                    self.add_free_cell(class, cell);
                }
                if in_use > 0 {
                    self.blocks.push(block);
                } else {
                    // Forget the cells that were just added.
                    self.free[class] = free;
                    self.block_addrs.remove(&block.addr().get());
                    dealloc(block.as_ptr().cast(), BLOCK_LAYOUT);
                }
            }
        }
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        // SAFETY: nothing is marked, so this frees everything. The caller of
        // `alloc` promised not to use the cells anymore.
        unsafe { self.sweep() };
    }
}

/// Overwrites a cell in debug builds, so that using it after it was freed does
/// not go unnoticed.
///
/// # Safety
///
/// The cell must not be in use.
unsafe fn poison(cell: NonNull<Header>, cell_size: usize) {
    if cfg!(debug_assertions) {
        // SAFETY: the cell has this size.
        unsafe { cell.cast::<u8>().write_bytes(0xDB, cell_size) };
    }
}

const fn size_class(size: usize) -> usize {
    let mut class = 0;
    while CELL_SIZES[class] < size {
        class += 1;
        assert!(class < CELL_SIZES.len(), "the type is too big for a cell");
    }
    class
}

const fn cells_per_block(cell_size: usize) -> usize {
    (BLOCK_SIZE - FIRST_CELL) / cell_size
}

/// # Safety
///
/// `index` must be less than [`cells_per_block`], and `block` one of the heap.
unsafe fn cell_at(block: NonNull<BlockHeader>, cell_size: usize, index: usize) -> NonNull<Header> {
    // SAFETY: that is inside the block.
    unsafe { block.byte_add(FIRST_CELL + index * cell_size).cast() }
}

type ClearWeak = unsafe fn(NonNull<Header>, &Tracer<'_>);
type TraceEphemerons = unsafe fn(NonNull<Header>, &mut Tracer<'_>);

/// Marks the cells that are in use.
pub struct Tracer<'h> {
    heap: &'h Heap,
    /// Marked cells whose contents still have to be traced. A list instead of
    /// recursion, as cells can form long chains.
    pending: Vec<NonNull<Header>>,
    weak: Vec<(NonNull<Header>, ClearWeak)>,
    ephemerons: Vec<(NonNull<Header>, TraceEphemerons)>,
}

impl Tracer<'_> {
    /// Marks a cell, and later everything it leads to.
    pub fn mark(&mut self, cell: AnyGc) {
        // SAFETY: cells that are reached must be alive. The check below notices
        // most cases where that went wrong before.
        let header = unsafe { cell.0.as_ref() };
        assert!(header.kind != FREE, "a pointer to a freed cell was found");
        if header.is_marked.replace(true) {
            return;
        }
        self.pending.push(cell.0);
        if let Some(clear) = header.info.clear_weak {
            self.weak.push((cell.0, clear));
        }
        if let Some(trace) = header.info.trace_ephemerons {
            self.ephemerons.push((cell.0, trace));
        }
    }

    /// Marks the cell that `word` points to or into, if any.
    pub fn mark_word(&mut self, word: usize) {
        if let Some(cell) = self.heap.find_cell(word) {
            self.mark(cell);
        }
    }

    /// Whether the cell stays alive. Before marking is complete, `false` only means that
    /// nothing led to it yet.
    pub fn is_marked(&self, cell: AnyGc) -> bool {
        // SAFETY: nothing is freed before the weak pointers are cleared.
        unsafe { cell.0.as_ref() }.is_marked.get()
    }

    fn trace_pending(&mut self) {
        while let Some(cell) = self.pending.pop() {
            // SAFETY: the cell is alive, and the function comes from its header.
            unsafe { (cell.as_ref().info.trace)(cell, self) };
        }
    }

    /// Marks everything there is to mark. An ephemeron can lead to a cell that completes
    /// another one, so this goes on until nothing changes.
    fn trace_all(&mut self) {
        self.trace_pending();
        loop {
            for index in 0..self.ephemerons.len() {
                let (cell, trace) = self.ephemerons[index];
                // SAFETY: the cell is marked, and the function comes from its header.
                unsafe { trace(cell, self) };
            }
            if self.pending.is_empty() {
                return;
            }
            self.trace_pending();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell as StdCell;
    use std::rc::Rc;

    use super::*;
    use crate::Trace;

    struct Node {
        next: StdCell<Option<Gc<Node>>>,
        weak: StdCell<Option<Gc<Node>>>,
        token: Rc<()>,
    }

    struct Number(u64);

    // SAFETY: reports `next`. `weak` is cleared below.
    unsafe impl Trace for Node {
        fn trace(&self, tracer: &mut Tracer<'_>) {
            self.next.get().trace(tracer);
        }
    }
    // SAFETY: the kinds differ.
    unsafe impl Cell for Node {
        const KIND: u8 = 1;
        const HAS_WEAK: bool = true;

        fn clear_weak(&self, tracer: &Tracer<'_>) {
            let weak = self.weak.get();
            self.weak
                .set(weak.filter(|cell| tracer.is_marked((*cell).into())));
        }
    }
    // SAFETY: holds no pointers.
    unsafe impl Trace for Number {
        fn trace(&self, _: &mut Tracer<'_>) {}
    }
    // SAFETY: the kinds differ.
    unsafe impl Cell for Number {
        const KIND: u8 = 2;
    }

    fn node(heap: &mut Heap, token: &Rc<()>) -> Gc<Node> {
        let node = Node {
            next: StdCell::new(None),
            weak: StdCell::new(None),
            token: token.clone(),
        };
        // SAFETY: the tests only use nodes that they trace.
        unsafe { heap.alloc(node) }
    }

    fn collect(heap: &mut Heap, roots: &[Gc<Node>]) {
        // SAFETY: as above.
        unsafe { heap.collect(|tracer| roots.trace(tracer), |_| {}) };
    }

    #[test]
    fn downcast_checks_the_type() {
        let mut heap = Heap::new();
        // SAFETY: nothing outlives `heap`.
        let number = unsafe { heap.alloc(Number(7)) };
        let any = AnyGc::from(number);
        assert!(any.downcast::<Node>().is_none());
        assert!(any.downcast::<Number>() == Some(number));
        // SAFETY: the cell is alive.
        let again = unsafe { AnyGc::from_addr(any.addr()) };
        assert_eq!(again.downcast::<Number>().map(|n| n.0), Some(7));
    }

    #[test]
    fn only_reachable_cells_survive() {
        let token = Rc::new(());
        let mut heap = Heap::new();
        // Enough for several blocks, in a chain too long for recursion.
        let first = node(&mut heap, &token);
        let mut last = first;
        for _ in 0..100_000 {
            node(&mut heap, &token);
            let next = node(&mut heap, &token);
            last.next.set(Some(next));
            last = next;
        }
        // A cycle does not keep itself alive.
        let (a, b) = (node(&mut heap, &token), node(&mut heap, &token));
        a.next.set(Some(b));
        b.next.set(Some(a));
        assert_eq!(Rc::strong_count(&token), 200_004);

        collect(&mut heap, &[first]);
        assert_eq!(Rc::strong_count(&token), 100_002);
        assert!(Rc::ptr_eq(&last.token, &token));
        let bytes = heap.bytes();
        collect(&mut heap, &[last]);
        assert_eq!(Rc::strong_count(&token), 2);
        assert!(heap.bytes() < bytes / 1000);
        // Nearly all blocks are gone.
        assert_eq!(heap.blocks.len(), 1);
        drop(heap);
        assert_eq!(Rc::strong_count(&token), 1);
    }

    #[test]
    fn freed_cells_are_reused() {
        let token = Rc::new(());
        let mut heap = Heap::new();
        let root = node(&mut heap, &token);
        for _ in 0..10 {
            for _ in 0..1000 {
                node(&mut heap, &token);
            }
            collect(&mut heap, &[root]);
        }
        assert!(heap.blocks.len() < 10);
    }

    #[test]
    fn weak_pointers_are_cleared() {
        let token = Rc::new(());
        let mut heap = Heap::new();
        let (root, kept, dropped) = (
            node(&mut heap, &token),
            node(&mut heap, &token),
            node(&mut heap, &token),
        );
        root.next.set(Some(kept));
        root.weak.set(Some(kept));
        kept.weak.set(Some(dropped));
        collect(&mut heap, &[root]);
        assert!(root.weak.get() == Some(kept));
        assert!(kept.weak.get().is_none());
    }

    #[test]
    fn words_that_point_into_cells_are_found() {
        let token = Rc::new(());
        let mut heap = Heap::new();
        let cell = AnyGc::from(node(&mut heap, &token));
        let addr = cell.addr();
        let block = addr & !(BLOCK_SIZE - 1);
        assert!(heap.find_cell(addr) == Some(cell));
        assert!(heap.find_cell(addr + 1) == Some(cell));
        assert!(heap.find_cell(addr + 31) == Some(cell));
        // The header of the block, a free cell, the unused end, other memory.
        let unused = (addr + BLOCK_SIZE / 2) % BLOCK_SIZE + block;
        for word in [
            block,
            block + 15,
            unused,
            block + BLOCK_SIZE,
            0,
            7,
            usize::MAX,
        ] {
            assert!(heap.find_cell(word).is_none(), "{word:#x}");
        }
    }

    #[test]
    fn the_budget_follows_the_live_size() {
        let mut heap = Heap::new();
        assert!(!heap.should_collect());
        heap.add_bytes(MIN_BUDGET);
        assert!(heap.should_collect());
        collect(&mut heap, &[]);
        assert!(!heap.should_collect());
        heap.set_stress(Some(2));
        let token = Rc::new(());
        node(&mut heap, &token);
        assert!(!heap.should_collect());
        node(&mut heap, &token);
        assert!(heap.should_collect());
    }
}
