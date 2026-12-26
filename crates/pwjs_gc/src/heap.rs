use std::alloc::{Layout, alloc, dealloc, handle_alloc_error};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::mem::{MaybeUninit, offset_of};
use std::ptr::NonNull;

use crate::cell::{Age, AnyGc, Cell, CellInfo, FREE, Gc, GcBox, Header};

/// Blocks are aligned to their size, so that masking an address finds the block.
const BLOCK_SIZE: usize = 16 * 1024;
/// Space for [`BlockHeader`], which keeps the cells aligned.
const FIRST_CELL: usize = 16;
const CELL_SIZES: [usize; 11] = [32, 48, 64, 96, 128, 160, 192, 256, 384, 512, 1024];

/// How much gets allocated at least between two collections.
const MIN_BUDGET: usize = 8 * 1024 * 1024;

/// See [`Heap::next_collection`].
const MAJOR_FACTOR: usize = 2;
const MAX_MINOR_FACTOR: usize = 32;

const BLOCK_LAYOUT: Layout = match Layout::from_size_align(BLOCK_SIZE, BLOCK_SIZE) {
    Ok(layout) => layout,
    Err(_) => panic!("the block layout is valid"),
};

struct BlockHeader {
    cell_size: u32,
    /// Whether all cells were in use and old after the last collection. Then a minor one
    /// has nothing to free here.
    is_full: bool,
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
    can_change: None,
    extra_bytes: |_| 0,
    drop: |_| unreachable!("a free cell was dropped"),
};

thread_local! {
    /// Addresses in old cells that changed, of all heaps of this thread.
    static REMEMBERED: RefCell<Vec<usize>> = const { RefCell::new(Vec::new()) };
}

/// The write barrier. Must be called when a cell that was traced before gets a pointer to
/// another cell, with any address inside the cell.
#[cold]
pub fn remember(address: usize) {
    REMEMBERED.with_borrow_mut(|remembered| remembered.push(address));
}

/// How much of the heap a collection looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Collection {
    /// Only frees cells from after the last collection. Cells that survived one count as
    /// old, and stay whether anything uses them or not.
    Minor,
    Major,
}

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
    /// The same for machine code, which leaves allocations to [`Self::alloc`] from there on.
    /// 0 while testing with [`Self::set_stress`].
    limit: usize,
    /// Bytes in use after the last collection.
    live: usize,
    /// Bytes allocated since the last major collection, up to the last collection.
    since_major: usize,
    /// How many of those make a major collection due.
    major_budget: usize,
    collections: u32,
    /// The sizes of old cells that changed since the last major collection, by address.
    grown: HashMap<usize, usize>,
    /// The old cells that every collection has to look at.
    watched: Vec<NonNull<Header>>,
    /// How many bytes the host allows.
    max_bytes: Option<usize>,
    /// Whether to look for cells that lack a write barrier, for testing.
    verifies: bool,
    /// Collect after this many allocations, for testing.
    stress: Option<u32>,
    allocations: u32,
}

/// What machine code needs to know to allocate cells like [`Heap::alloc`]: take the first
/// cell from the list, copy an image from [`cell_image`] into it, and add its size to the
/// allocated bytes, unless those have reached the limit.
impl Heap {
    pub const ALLOCATED: usize = offset_of!(Self, allocated);
    pub const LIMIT: usize = offset_of!(Self, limit);
    /// Where a free cell has the address of the next one, or 0.
    pub const NEXT_FREE: usize = offset_of!(FreeCell, next);

    /// Where the address of the first free cell for a type is, or 0.
    pub const fn first_free<T: Cell>() -> usize {
        let class = size_class(size_of::<GcBox<T>>());
        offset_of!(Self, free) + class * size_of::<Option<NonNull<FreeCell>>>()
    }

    pub const fn cell_size<T: Cell>() -> usize {
        CELL_SIZES[size_class(size_of::<GcBox<T>>())]
    }
}

/// Returns the contents of a new cell with `value`, which `WORDS` must be the size of. The
/// value never gets dropped.
pub fn cell_image<T: Cell, const WORDS: usize>(value: T) -> Box<[MaybeUninit<u64>; WORDS]> {
    const { assert!(size_of::<GcBox<T>>() == WORDS * size_of::<u64>()) };
    let mut image = Box::new([MaybeUninit::uninit(); WORDS]);
    // SAFETY: the size is right, and cells need no more alignment than a word.
    unsafe {
        image
            .as_mut_ptr()
            .cast::<GcBox<T>>()
            .write_unaligned(GcBox::new(value));
    }
    image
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
            limit: MIN_BUDGET,
            live: 0,
            since_major: 0,
            major_budget: MIN_BUDGET * MAJOR_FACTOR,
            collections: 0,
            grown: HashMap::new(),
            watched: Vec::new(),
            max_bytes: None,
            verifies: false,
            stress: None,
            allocations: 0,
        }
    }

    /// Makes [`Self::should_collect`] return `true` for every `interval`th
    /// allocation. Slow, but it finds missing roots.
    pub fn set_stress(&mut self, interval: Option<u32>) {
        self.stress = interval;
        self.set_limit();
    }

    /// Sets how many bytes may be in use. The heap only tells when there are more, with
    /// [`Self::is_over_max`].
    pub fn set_max_bytes(&mut self, max_bytes: Option<usize>) {
        self.max_bytes = max_bytes;
        self.set_budget();
    }

    pub fn max_bytes(&self) -> Option<usize> {
        self.max_bytes
    }

    pub fn is_over_max(&self) -> bool {
        self.max_bytes.is_some_and(|max| self.bytes() > max)
    }

    fn set_budget(&mut self) {
        self.budget = (self.live / 4).max(MIN_BUDGET);
        if let Some(max) = self.max_bytes {
            // The next collection is due when the limit is reached, but not all the time if
            // there is little room left.
            let room = max.saturating_sub(self.live);
            self.budget = self.budget.min(room.max(MIN_BUDGET / 16));
        }
        self.set_limit();
    }

    fn set_limit(&mut self) {
        self.limit = if self.stress.is_some() {
            0
        } else {
            self.budget
        };
    }

    /// Makes every minor collection check that no old cell leads to one it did not reach.
    pub fn set_verify(&mut self, verifies: bool) {
        self.verifies = verifies;
    }

    /// Returns what the next collection should be. A major one is due once old cells take up
    /// twice as much as after the last one. In case that misses something, one is also due
    /// after the program has allocated many times as much.
    pub fn next_collection(&self) -> Collection {
        let is_due = self.live >= self.major_budget
            || self.since_major >= self.major_budget.saturating_mul(MAX_MINOR_FACTOR);
        let for_stress = self.stress.is_some() && self.collections.is_multiple_of(16);
        if is_due || for_stress {
            Collection::Major
        } else {
            Collection::Minor
        }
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
            block.write(BlockHeader {
                cell_size: cell_size as u32,
                is_full: false,
            });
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
                age: std::cell::Cell::new(Age::Young),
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
            let cell_size = block.as_ref().cell_size as usize;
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
        collection: Collection,
        trace_roots: impl FnOnce(&mut Tracer<'_>),
        clear_weak: impl FnOnce(&Tracer<'_>),
    ) {
        let remembered = self.take_remembered();
        let mut growth = 0;
        for address in &remembered {
            if let Some(cell) = self.find_cell(*address) {
                // SAFETY: nothing was freed since the last collection, and the function comes
                // from the header.
                let size = unsafe { (cell.0.as_ref().info.extra_bytes)(cell.0) };
                let before = self.grown.insert(cell.addr(), size);
                growth += size.saturating_sub(before.unwrap_or(0));
            }
        }
        self.live += growth;
        let mut tracer = Tracer {
            heap: self,
            pending: Vec::new(),
            weak: Vec::new(),
            ephemerons: Vec::new(),
            waiting: HashMap::new(),
            verifies: false,
        };
        if collection == Collection::Major {
            for cell in self.cells() {
                // SAFETY: the cell is in one of our blocks.
                unsafe { cell.as_ref() }.age.set(Age::Young);
            }
        } else {
            for &cell in &self.watched {
                tracer.add_weak(cell);
                // SAFETY: old cells are only freed by a major collection, which starts the
                // list again. The function comes from the header.
                let can_change = unsafe {
                    let can_change = cell.as_ref().info.can_change;
                    can_change.is_some_and(|can_change| can_change(cell))
                };
                if can_change {
                    tracer.pending.push(cell);
                }
            }
            let is_old = |cell: &AnyGc| {
                // SAFETY: nothing was freed since the last collection.
                unsafe { cell.0.as_ref() }.age.get() == Age::Old
            };
            let cells = remembered
                .iter()
                .filter_map(|address| self.find_cell(*address));
            tracer
                .pending
                .extend(cells.filter(is_old).map(|cell| cell.0));
        }
        trace_roots(&mut tracer);
        tracer.trace_all();
        if self.verifies {
            tracer.verifies = true;
            for cell in self.cells() {
                // SAFETY: as above.
                unsafe {
                    if cell.as_ref().age.get() != Age::Young {
                        (cell.as_ref().info.trace)(cell, &mut tracer);
                    }
                }
            }
        }
        clear_weak(&tracer);
        for (cell, clear) in &tracer.weak {
            // SAFETY: the cell is marked, and the function comes from its header.
            unsafe { clear(*cell, &tracer) };
        }
        // SAFETY: all cells to keep are marked.
        unsafe { self.sweep(collection) };
        self.collections = self.collections.wrapping_add(1);
        self.since_major += self.allocated;
        if collection == Collection::Major {
            self.since_major = 0;
            self.grown.clear();
            self.major_budget = self.live.max(MIN_BUDGET).saturating_mul(MAJOR_FACTOR);
        }
        self.allocated = 0;
        self.allocations = 0;
        // Minor collections are cheap, but not free if the heap is big.
        self.set_budget();
    }

    /// Returns the addresses that [`remember`] got for this heap.
    fn take_remembered(&self) -> Vec<usize> {
        let is_ours = |address: &mut usize| {
            let block = *address & !(BLOCK_SIZE - 1);
            self.block_addrs.contains(&block)
        };
        REMEMBERED.with_borrow_mut(|all| all.extract_if(.., is_ours).collect())
    }

    /// Returns all places for cells, used or not.
    fn cells(&self) -> impl Iterator<Item = NonNull<Header>> {
        self.blocks.iter().flat_map(|block| {
            // SAFETY: `block` is one of ours, and the indices are in bounds.
            let cell_size = unsafe { block.as_ref() }.cell_size as usize;
            let cells = 0..cells_per_block(cell_size);
            // SAFETY: as above.
            cells.map(move |index| unsafe { cell_at(*block, cell_size, index) })
        })
    }

    /// Frees the cells that were not reached. The others are old from now on.
    ///
    /// # Safety
    ///
    /// Cells without a mark must not be used again.
    unsafe fn sweep(&mut self, collection: Collection) {
        let is_major = collection == Collection::Major;
        if is_major {
            self.live = 0;
            self.watched.clear();
        }
        self.free = [None; CELL_SIZES.len()];
        for mut block in std::mem::take(&mut self.blocks) {
            // SAFETY: `block` is one of ours.
            if !is_major && unsafe { block.as_ref() }.is_full {
                self.blocks.push(block);
                continue;
            }
            // SAFETY: `block` is one of ours, and the indices are in bounds.
            unsafe {
                let cell_size = block.as_ref().cell_size as usize;
                let class = size_class(cell_size);
                let cells = (0..cells_per_block(cell_size)).rev();
                let cells = cells.map(|index| cell_at(block, cell_size, index));
                let mut in_use = 0;
                let free = self.free[class];
                for cell in cells {
                    let header = cell.as_ref();
                    let age = header.age.replace(Age::Old);
                    if age != Age::Young {
                        in_use += 1;
                        if age == Age::Old {
                            // Counted before.
                            continue;
                        }
                        let info = header.info;
                        // SAFETY: the function comes from the header.
                        if info.clear_weak.is_some()
                            || info.trace_ephemerons.is_some()
                            || info.can_change.is_some_and(|can_change| can_change(cell))
                        {
                            self.watched.push(cell);
                        }
                        self.live += cell_size + (header.info.extra_bytes)(cell);
                        continue;
                    }
                    if header.kind != FREE {
                        (header.info.drop)(cell);
                        poison(cell, cell_size);
                    }
                    self.add_free_cell(class, cell);
                }
                block.as_mut().is_full = in_use == cells_per_block(cell_size);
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
        self.take_remembered();
        for cell in self.cells() {
            // SAFETY: the cell is in one of our blocks.
            unsafe { cell.as_ref() }.age.set(Age::Young);
        }
        // SAFETY: nothing counts as reached, so this frees everything. The caller of
        // `alloc` promised not to use the cells anymore.
        unsafe { self.sweep(Collection::Major) };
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
    /// What to mark once something else leads to the key.
    waiting: HashMap<NonNull<Header>, Vec<AnyGc>>,
    /// Whether everything should be marked already.
    verifies: bool,
}

impl Tracer<'_> {
    /// Marks a cell, and later everything it leads to.
    pub fn mark(&mut self, cell: AnyGc) {
        // SAFETY: cells that are reached must be alive. The check below notices
        // most cases where that went wrong before.
        let header = unsafe { cell.0.as_ref() };
        assert!(header.kind != FREE, "a pointer to a freed cell was found");
        if header.age.get() != Age::Young {
            return;
        }
        assert!(
            !self.verifies,
            "a write barrier is missing: kind {}",
            header.kind
        );
        header.age.set(Age::Reached);
        self.pending.push(cell.0);
        self.add_weak(cell.0);
    }

    /// Marks `value` if something else leads to `key`, now or later.
    pub fn mark_ephemeron(&mut self, key: AnyGc, value: AnyGc) {
        if self.is_marked(key) {
            self.mark(value);
        } else {
            self.waiting.entry(key.0).or_default().push(value);
        }
    }

    /// Notes a cell that will be kept, if it has weak pointers.
    fn add_weak(&mut self, cell: NonNull<Header>) {
        // SAFETY: the cell is alive.
        let info = unsafe { cell.as_ref() }.info;
        if let Some(clear) = info.clear_weak {
            self.weak.push((cell, clear));
        }
        if let Some(trace) = info.trace_ephemerons {
            self.ephemerons.push((cell, trace));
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
        unsafe { cell.0.as_ref() }.age.get() != Age::Young
    }

    fn trace_pending(&mut self) {
        while let Some(cell) = self.pending.pop() {
            // SAFETY: the cell is alive, and the function comes from its header.
            unsafe { (cell.as_ref().info.trace)(cell, self) };
            if !self.waiting.is_empty()
                && let Some(values) = self.waiting.remove(&cell)
            {
                values.into_iter().for_each(|value| self.mark(value));
            }
        }
    }

    /// Marks everything there is to mark. Each table is only looked at once, as the entries
    /// whose key is not marked yet wait for that.
    fn trace_all(&mut self) {
        self.trace_pending();
        let mut index = 0;
        while let Some(&(cell, trace)) = self.ephemerons.get(index) {
            index += 1;
            // SAFETY: the cell is marked, and the function comes from its header.
            unsafe { trace(cell, self) };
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
        const HAS_CHANGING: bool = true;

        fn can_change(&self) -> bool {
            true
        }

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
        unsafe { heap.collect(Collection::Major, |tracer| roots.trace(tracer), |_| {}) };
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

    #[test]
    fn minor_collections_keep_old_cells() {
        let token = Rc::new(());
        let mut heap = Heap::new();
        heap.set_verify(true);
        let minor = |heap: &mut Heap, roots: &[Gc<Node>]| {
            // SAFETY: as in `collect`.
            unsafe { heap.collect(Collection::Minor, |tracer| roots.trace(tracer), |_| {}) };
        };
        let (root, old) = (node(&mut heap, &token), node(&mut heap, &token));
        root.next.set(Some(old));
        minor(&mut heap, &[root]);
        // Garbage that is old stays, and an old cell keeps a new one alive.
        root.next.set(None);
        let new = node(&mut heap, &token);
        old.next.set(Some(new));
        old.weak.set(Some(node(&mut heap, &token)));
        node(&mut heap, &token);
        minor(&mut heap, &[root]);
        assert_eq!(Rc::strong_count(&token), 4);
        assert!(old.weak.get().is_none());
        collect(&mut heap, &[root]);
        assert_eq!(Rc::strong_count(&token), 2);
    }

    struct Forgetful(StdCell<Option<Gc<Number>>>);

    // SAFETY: reports the pointer.
    unsafe impl Trace for Forgetful {
        fn trace(&self, tracer: &mut Tracer<'_>) {
            self.0.get().trace(tracer);
        }
    }
    // SAFETY: the kinds differ. That it has no write barrier is what the test is about.
    unsafe impl Cell for Forgetful {
        const KIND: u8 = 3;
    }

    #[test]
    #[should_panic(expected = "a write barrier is missing")]
    fn missing_barriers_are_found() {
        let mut heap = Heap::new();
        heap.set_verify(true);
        // SAFETY: nothing outlives `heap`.
        let cell = unsafe { heap.alloc(Forgetful(StdCell::new(None))) };
        for _ in 0..2 {
            // SAFETY: the pointer in the cell is not used after this.
            unsafe { heap.collect(Collection::Minor, |tracer| cell.trace(tracer), |_| {}) };
            // SAFETY: as above.
            cell.0.set(Some(unsafe { heap.alloc(Number(1)) }));
        }
    }
}
