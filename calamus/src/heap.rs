//! The heap and its garbage collector: precise, non-moving mark-sweep.
//!
//! Memory comes in 64 KiB blocks aligned to their size, so the block an
//! object is in is its address with the low 16 bits cleared. A block holds
//! cells of one size: conses (16 bytes), symbols (48), or other objects in
//! size classes from 16 to 4096 bytes. A bigger object gets a block of its
//! own. Each size has a free list threaded through its free cells (the
//! link is a free cell's second word). The block header has a mark bit for
//! every 16-byte granule.
//!
//! A collection marks everything reachable from the roots, tracing with an
//! explicit stack (no recursion, so long lists are fine), then sweeps every
//! block: unmarked cells go on the free lists, which are rebuilt from
//! scratch, and blocks left empty go back to the system allocator. Objects
//! never move, so JIT code can embed their addresses.
//!
//! Collections happen only inside allocation: when the bytes allocated
//! since the last one pass a threshold (twice the live size, at least
//! 1 MiB), or at every allocation in stress mode. The roots are the
//! interned symbols, [`Root`] handles, the Lisp stack (`stack.rs`), and
//! the values an allocation is building its object from.
//!
//! Compiled code allocates conses itself, doing what [`Heap::cons`] does
//! when no collection is due and the free list isn't empty (`jit.rs`).
//!
//! Code objects own machine code outside the heap. The heap keeps a list
//! of them, and after marking frees the machine code of those that died.
//!
//! In debug builds freed cells are filled with an invalid value, so using
//! a dangling [`Value`] panics instead of reading garbage. That catches it
//! only while the cell's block is still around; a block released to the
//! system is plain freed memory.

use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;
use std::ptr::{self, NonNull};

use crate::jit::CodeBlock;
use crate::object::{self, CODE_FIELDS, Cons, Function, HEADER_BYTES, ObjType, Symbol};
use crate::stack::Stack;
use crate::value::{Tag, Value};

const BLOCK: usize = 1 << 16;
const GRANULE: usize = 16;
const MARK_WORDS: usize = BLOCK / GRANULE / 64;
/// Where the first cell of a block starts.
const HEADER: usize = size_of::<Block>().next_multiple_of(GRANULE);

/// Cell sizes, one free list each: conses, symbols, then other objects.
const CLASSES: [usize; 18] = [
    16, 48, 16, 32, 48, 64, 96, 128, 192, 256, 384, 512, 768, 1024, 1536, 2048, 3072, 4096,
];
pub(crate) const CONS: usize = 0;
const SYMBOL: usize = 1;
const FIRST_OBJECT: usize = 2;
/// The class of a block holding one large object.
const LARGE: usize = usize::MAX;

const MIN_THRESHOLD: usize = 1 << 20;

/// What freed cells are filled with in debug builds: an immediate that
/// isn't `nil` or `t`, so [`Heap::type_of`] rejects it, and a header type
/// that doesn't exist.
#[cfg(debug_assertions)]
const POISON: u64 = 0x00de_adde_adde_ad00;

const _: () = assert!(size_of::<Cons>() == CLASSES[CONS]);
const _: () = assert!(size_of::<Symbol>() <= CLASSES[SYMBOL]);

#[repr(C)]
struct Block {
    /// Index into [`CLASSES`], or [`LARGE`].
    class: usize,
    /// Bytes allocated for the block (more than [`BLOCK`] when large).
    size: usize,
    /// One bit per granule: set if the object starting there is marked.
    marks: [Cell<u64>; MARK_WORDS],
}

/// What a value is, as Lisp's type predicates see it. `nil` and `t` are
/// symbols.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Type {
    Symbol,
    Fixnum,
    Float,
    Cons,
    String,
    Vector,
    Function,
    /// Machine code; only functions refer to it.
    Code,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub collections: u64,
    /// Bytes in live objects after the last collection.
    pub live_bytes: usize,
    /// Bytes in blocks taken from the system.
    pub heap_bytes: usize,
}

pub struct Heap {
    blocks: RefCell<Vec<NonNull<Block>>>,
    /// Free list heads by class (0: empty). Compiled code pops conses.
    pub(crate) free: [Cell<usize>; CLASSES.len()],
    /// Bytes allocated since the last collection.
    pub(crate) allocated: Cell<usize>,
    /// An allocation collects first once `allocated` reaches this: the
    /// threshold, or 0 in stress mode. One comparison, for compiled code.
    pub(crate) limit: Cell<usize>,
    threshold: Cell<usize>,
    stress: Cell<bool>,
    stats: Cell<Stats>,
    roots: RefCell<Roots>,
    pub(crate) stack: Stack,
    /// Every code object, live or not yet found dead.
    pub(crate) codes: RefCell<Vec<Value>>,
    pub(crate) obarray: RefCell<HashMap<Box<str>, Value>>,
    /// The symbol objects behind the immediates `nil` and `t`.
    pub(crate) nil_symbol: Cell<Value>,
    pub(crate) t_symbol: Cell<Value>,
}

impl Default for Heap {
    fn default() -> Self {
        Self::new()
    }
}

impl Heap {
    pub fn new() -> Heap {
        let heap = Heap {
            blocks: RefCell::default(),
            free: std::array::from_fn(|_| Cell::new(0)),
            allocated: Cell::new(0),
            limit: Cell::new(0),
            threshold: Cell::new(MIN_THRESHOLD),
            stress: Cell::new(false),
            stats: Cell::default(),
            roots: RefCell::default(),
            stack: Stack::new(),
            codes: RefCell::default(),
            obarray: RefCell::default(),
            nil_symbol: Cell::new(Value::NIL),
            t_symbol: Cell::new(Value::NIL),
        };
        heap.set_gc_stress(std::env::var_os("CALAMUS_GC_STRESS").is_some_and(|v| v != "0"));
        crate::symbol::init(&heap);
        heap
    }

    /// Collect at every allocation (slow; for flushing out unrooted
    /// values).
    pub fn set_gc_stress(&self, on: bool) {
        self.stress.set(on);
        self.update_limit();
    }

    fn update_limit(&self) {
        let limit = if self.stress.get() {
            0
        } else {
            self.threshold.get()
        };
        self.limit.set(limit);
    }

    pub fn stats(&self) -> Stats {
        self.stats.get()
    }

    // ---- Constructors ----

    pub fn cons(&self, car: Value, cdr: Value) -> Value {
        self.cons_protecting(car, cdr, &[])
    }

    pub fn list(&self, items: &[Value]) -> Value {
        self.list_star(items, Value::NIL)
    }

    /// `items` consed onto `tail`: `(a b . tail)`.
    pub fn list_star(&self, items: &[Value], tail: Value) -> Value {
        let mut list = tail;
        for &item in items.iter().rev() {
            list = self.cons_protecting(item, list, items);
        }
        list
    }

    pub fn string(&self, s: &str) -> Value {
        let p = self.alloc_object(ObjType::String, s.len(), s.len(), &[]);
        // SAFETY: the cell has room for the bytes after the header.
        unsafe { ptr::copy_nonoverlapping(s.as_ptr(), p.add(HEADER_BYTES), s.len()) };
        Value::from_ptr(p, Tag::Object)
    }

    pub fn float(&self, x: f64) -> Value {
        let p = self.alloc_object(ObjType::Float, 0, 8, &[]);
        // SAFETY: the cell has room for the float after the header.
        unsafe { (p.add(HEADER_BYTES) as *mut f64).write(x) };
        Value::from_ptr(p, Tag::Object)
    }

    pub fn vector(&self, items: &[Value]) -> Value {
        let p = self.alloc_object(ObjType::Vector, items.len(), 8 * items.len(), &[items]);
        // SAFETY: the cell has room for the elements after the header.
        unsafe {
            ptr::copy_nonoverlapping(
                items.as_ptr(),
                p.add(HEADER_BYTES) as *mut Value,
                items.len(),
            )
        };
        Value::from_ptr(p, Tag::Object)
    }

    pub fn make_vector(&self, len: usize, init: Value) -> Value {
        let bytes = len.checked_mul(8).expect("vector too large");
        let p = self.alloc_object(ObjType::Vector, len, bytes, &[&[init]]);
        // SAFETY: the cell has room for the elements after the header.
        unsafe {
            let elements = p.add(HEADER_BYTES) as *mut Value;
            for i in 0..len {
                elements.add(i).write(init);
            }
        }
        Value::from_ptr(p, Tag::Object)
    }

    /// An uninterned symbol (what `make-symbol` makes).
    pub fn make_symbol(&self, name: &str) -> Value {
        let name = self.string(name);
        let p = self.alloc(SYMBOL, &[&[name]]);
        // SAFETY: a fresh cell of the symbol class.
        unsafe { (p as *mut Symbol).write(Symbol::new(name)) };
        Value::from_ptr(p, Tag::Symbol)
    }

    /// A function object: `f`'s fields, then `captured`.
    pub(crate) fn function(&self, f: Function, captured: &[Value]) -> Value {
        let len = captured.len();
        let payload = size_of::<Function>() - HEADER_BYTES + 8 * len;
        let fields = [f.code, f.name.get()];
        let p = self.alloc_object(ObjType::Function, len, payload, &[&fields, captured]);
        // SAFETY: the cell has room for the fields and the captured values.
        unsafe {
            (p as *mut Function).write(f);
            let rest = p.add(size_of::<Function>()) as *mut Value;
            ptr::copy_nonoverlapping(captured.as_ptr(), rest, len);
        }
        Value::from_ptr(p, Tag::Object)
    }

    /// A code object owning `block`, keeping `constants` alive for it.
    pub(crate) fn code(&self, block: Box<CodeBlock>, constants: &[Value]) -> Value {
        let len = constants.len();
        let payload = CODE_FIELDS + 8 * len;
        let p = self.alloc_object(ObjType::Code, len, payload, &[constants]);
        // SAFETY: the cell has room for the pointer and the constants.
        unsafe {
            (p.add(HEADER_BYTES) as *mut *mut CodeBlock).write(Box::into_raw(block));
            let rest = p.add(HEADER_BYTES + CODE_FIELDS) as *mut Value;
            ptr::copy_nonoverlapping(constants.as_ptr(), rest, len);
        }
        let code = Value::from_ptr(p, Tag::Object);
        self.codes.borrow_mut().push(code);
        code
    }

    fn cons_protecting(&self, car: Value, cdr: Value, extra: &[Value]) -> Value {
        let p = self.alloc(CONS, &[&[car, cdr], extra]);
        // SAFETY: a fresh cell of the cons class.
        unsafe { (p as *mut Cons).write(Cons::new(car, cdr)) };
        Value::from_ptr(p, Tag::Cons)
    }

    // ---- Access ----

    pub fn type_of(&self, v: Value) -> Type {
        match v.tag() {
            Tag::Fixnum => Type::Fixnum,
            Tag::Immediate => {
                check_immediate(v);
                Type::Symbol
            }
            Tag::Cons => Type::Cons,
            Tag::Symbol => Type::Symbol,
            // SAFETY: a value with the object tag points to an object (or,
            // after a rooting bug, a freed cell, which panics).
            Tag::Object => match unsafe { object::header_type(v.ptr()) } {
                ObjType::String => Type::String,
                ObjType::Vector => Type::Vector,
                ObjType::Float => Type::Float,
                ObjType::Function => Type::Function,
                ObjType::Code => Type::Code,
            },
        }
    }

    pub fn as_cons(&self, v: Value) -> Option<&Cons> {
        // SAFETY: a value with the cons tag points to a cons.
        (v.tag() == Tag::Cons).then(|| unsafe { &*(v.ptr() as *const Cons) })
    }

    /// The symbol `v` is, including `nil` and `t`.
    pub fn as_symbol(&self, v: Value) -> Option<&Symbol> {
        let v = match v.tag() {
            Tag::Symbol => v,
            Tag::Immediate if v == Value::NIL => self.nil_symbol.get(),
            Tag::Immediate if v == Value::T => self.t_symbol.get(),
            Tag::Immediate => {
                check_immediate(v);
                return None;
            }
            _ => return None,
        };
        // SAFETY: a value with the symbol tag points to a symbol.
        Some(unsafe { &*(v.ptr() as *const Symbol) })
    }

    pub fn as_str(&self, v: Value) -> Option<&str> {
        // SAFETY: checked to be a string.
        (self.object_type(v) == Some(ObjType::String)).then(|| unsafe { object::str_at(v.ptr()) })
    }

    pub fn as_vector(&self, v: Value) -> Option<&[Cell<Value>]> {
        // SAFETY: checked to be a vector.
        (self.object_type(v) == Some(ObjType::Vector))
            .then(|| unsafe { object::vector_at(v.ptr()) })
    }

    pub fn as_float(&self, v: Value) -> Option<f64> {
        // SAFETY: checked to be a float.
        (self.object_type(v) == Some(ObjType::Float)).then(|| unsafe { object::float_at(v.ptr()) })
    }

    /// A function's fields and captured values.
    pub(crate) fn as_function(&self, v: Value) -> Option<(&Function, &[Value])> {
        // SAFETY: checked to be a function.
        (self.object_type(v) == Some(ObjType::Function))
            .then(|| unsafe { object::function_at(v.ptr()) })
    }

    /// A code object's machine code and constants.
    pub(crate) fn as_code(&self, v: Value) -> Option<(&CodeBlock, &[Value])> {
        // SAFETY: checked to be a code object, which owns its block.
        (self.object_type(v) == Some(ObjType::Code)).then(|| unsafe {
            let (block, constants) = object::code_at(v.ptr());
            (&*block, constants)
        })
    }

    fn object_type(&self, v: Value) -> Option<ObjType> {
        // SAFETY: as in `type_of`.
        (v.tag() == Tag::Object).then(|| unsafe { object::header_type(v.ptr()) })
    }

    // ---- Roots ----

    /// Keep `v` alive until the handle is dropped.
    pub fn root(&self, v: Value) -> Root<'_> {
        let slot = self.roots.borrow_mut().alloc(v);
        Root { heap: self, slot }
    }

    /// A root slot that lasts as long as the heap, for the runtime's own
    /// state. Read and write it with [`Heap::slot`] and [`Heap::set_slot`].
    pub(crate) fn permanent_root(&self, v: Value) -> usize {
        self.roots.borrow_mut().alloc(v)
    }

    pub(crate) fn slot(&self, slot: usize) -> Value {
        self.roots.borrow().slots[slot]
    }

    pub(crate) fn set_slot(&self, slot: usize, v: Value) {
        self.roots.borrow_mut().slots[slot] = v;
    }

    // ---- Allocation ----

    /// A zeroed cell of `class`, collecting first if it's time. `protect`:
    /// values the caller holds unrooted (the new object's contents).
    fn alloc(&self, class: usize, protect: &[&[Value]]) -> *mut u8 {
        self.maybe_collect(protect);
        let size = CLASSES[class];
        self.allocated.set(self.allocated.get() + size);
        if self.free[class].get() == 0 {
            self.add_block(class);
        }
        let cell = self.free[class].get();
        // SAFETY: free cells are `size` bytes in a block we own; the
        // second word links to the next free cell.
        unsafe {
            self.free[class].set(*(cell as *const usize).add(1));
            ptr::write_bytes(cell as *mut u8, 0, size);
        }
        cell as *mut u8
    }

    /// A zeroed object with a header, `payload` bytes after it.
    fn alloc_object(
        &self,
        ty: ObjType,
        len: usize,
        payload: usize,
        protect: &[&[Value]],
    ) -> *mut u8 {
        let size = HEADER_BYTES.checked_add(payload).expect("object too large");
        let p = match CLASSES[FIRST_OBJECT..].iter().position(|&c| c >= size) {
            Some(i) => self.alloc(FIRST_OBJECT + i, protect),
            None => {
                self.maybe_collect(protect);
                self.allocated.set(self.allocated.get() + size);
                let total = (HEADER + size).next_multiple_of(BLOCK);
                // SAFETY: the object starts right after the header.
                unsafe {
                    self.new_block(LARGE, total)
                        .as_ptr()
                        .cast::<u8>()
                        .add(HEADER)
                }
            }
        };
        // SAFETY: the cell starts with room for the header.
        unsafe { (p as *mut u64).write(object::header(ty, len)) };
        p
    }

    fn maybe_collect(&self, protect: &[&[Value]]) {
        if self.allocated.get() >= self.limit.get() {
            self.collect_with(protect);
        }
    }

    /// A zeroed block, aligned to [`BLOCK`], with its header written.
    fn new_block(&self, class: usize, size: usize) -> NonNull<Block> {
        let layout = Layout::from_size_align(size, BLOCK).expect("block layout");
        // SAFETY: the layout has a nonzero size.
        let Some(block) = NonNull::new(unsafe { alloc_zeroed(layout) }.cast::<Block>()) else {
            handle_alloc_error(layout)
        };
        // SAFETY: fresh memory, big enough and aligned for the header.
        unsafe {
            block.write(Block {
                class,
                size,
                marks: std::array::from_fn(|_| Cell::new(0)),
            })
        };
        self.blocks.borrow_mut().push(block);
        let mut stats = self.stats.get();
        stats.heap_bytes += size;
        self.stats.set(stats);
        block
    }

    /// A new block of `class` cells, all on the free list.
    fn add_block(&self, class: usize) {
        let size = CLASSES[class];
        let base = self.new_block(class, BLOCK).as_ptr() as usize + HEADER;
        let mut head = self.free[class].get();
        for i in (0..(BLOCK - HEADER) / size).rev() {
            let cell = base + i * size;
            // SAFETY: the cell is in the new block.
            unsafe { *(cell as *mut usize).add(1) = head };
            head = cell;
        }
        self.free[class].set(head);
    }

    // ---- Collection ----

    /// Collect now (`garbage-collect`).
    pub fn collect(&self) {
        self.collect_with(&[]);
    }

    fn collect_with(&self, extra: &[&[Value]]) {
        let mut marker = Marker::default();
        for v in extra.iter().copied().flatten() {
            marker.mark(*v);
        }
        for &v in &self.roots.borrow().slots {
            marker.mark(v);
        }
        for &v in self.stack.live() {
            marker.mark(v);
        }
        for &v in self.obarray.borrow().values() {
            marker.mark(v);
        }
        marker.mark(self.nil_symbol.get());
        marker.mark(self.t_symbol.get());
        marker.trace();

        self.codes.borrow_mut().retain(|&code| {
            if is_marked(code) {
                return true;
            }
            // SAFETY: the code object is dead, so nothing can run its
            // machine code any more; it's dropped once.
            unsafe { drop(Box::from_raw(object::code_at(code.ptr()).0)) };
            false
        });
        let live = self.sweep();
        let mut stats = self.stats.get();
        stats.collections += 1;
        stats.live_bytes = live;
        self.stats.set(stats);
        self.allocated.set(0);
        self.threshold.set(live.max(MIN_THRESHOLD) * 2);
        self.update_limit();
    }

    /// Free every unmarked cell and clear the marks. Returns the live
    /// bytes.
    fn sweep(&self) -> usize {
        for head in &self.free {
            head.set(0);
        }
        let mut live = 0;
        let mut heap_bytes = 0;
        self.blocks.borrow_mut().retain(|&block| {
            // SAFETY: every block in the list is ours and valid.
            match unsafe { self.sweep_block(block) } {
                Some(bytes) => {
                    live += bytes;
                    // SAFETY: as above.
                    heap_bytes += unsafe { block.as_ref() }.size;
                    true
                }
                None => {
                    // SAFETY: nothing in the block is live, and the block
                    // leaves the list.
                    unsafe { release(block) };
                    false
                }
            }
        });
        let mut stats = self.stats.get();
        stats.heap_bytes = heap_bytes;
        self.stats.set(stats);
        live
    }

    /// Sweep one block: its live bytes, or `None` if nothing in it is live
    /// (the caller releases it).
    ///
    /// # Safety
    /// `block` is one of ours.
    unsafe fn sweep_block(&self, block: NonNull<Block>) -> Option<usize> {
        // SAFETY: the caller's.
        let b = unsafe { block.as_ref() };
        let base = block.as_ptr() as usize;
        if b.class == LARGE {
            return take_mark(b, HEADER).then_some(b.size - HEADER);
        }
        let size = CLASSES[b.class];
        let (mut head, mut tail, mut live) = (0, 0, 0);
        for i in (0..(BLOCK - HEADER) / size).rev() {
            let offset = HEADER + i * size;
            if take_mark(b, offset) {
                live += size;
                continue;
            }
            let cell = base + offset;
            // SAFETY: an unmarked cell is garbage or already free; either
            // way it's ours to overwrite.
            unsafe {
                poison(cell, size);
                *(cell as *mut usize).add(1) = head;
            }
            if head == 0 {
                tail = cell;
            }
            head = cell;
        }
        if live == 0 {
            return None;
        }
        if head != 0 {
            // SAFETY: `tail` is the last free cell of this block.
            unsafe { *(tail as *mut usize).add(1) = self.free[b.class].get() };
            self.free[b.class].set(head);
        }
        Some(live)
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        for &code in self.codes.get_mut().iter() {
            // SAFETY: as in `collect_with`: nothing runs any more.
            unsafe { drop(Box::from_raw(object::code_at(code.ptr()).0)) };
        }
        for &block in self.blocks.get_mut().iter() {
            // SAFETY: the heap is going away, and every value with it.
            unsafe { release(block) };
        }
    }
}

impl fmt::Debug for Heap {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Heap")
            .field("stats", &self.stats())
            .finish_non_exhaustive()
    }
}

fn check_immediate(v: Value) {
    assert!(
        v == Value::NIL || v == Value::T,
        "{v:?} is not a value (a freed object?)"
    );
}

/// The block an object at `p` is in, and its granule there.
fn locate(p: *const u8) -> (*const Block, usize) {
    let addr = p as usize;
    (
        (addr & !(BLOCK - 1)) as *const Block,
        (addr & (BLOCK - 1)) / GRANULE,
    )
}

/// Whether the object `v` points to is marked.
fn is_marked(v: Value) -> bool {
    let (block, granule) = locate(v.ptr());
    // SAFETY: a pointer value points into one of our blocks.
    let word = unsafe { &(*block).marks[granule / 64] };
    word.get() & 1 << (granule % 64) != 0
}

/// Read and clear the mark of the cell at `offset` in `b`.
fn take_mark(b: &Block, offset: usize) -> bool {
    let granule = offset / GRANULE;
    let word = &b.marks[granule / 64];
    let bit = 1 << (granule % 64);
    let marked = word.get() & bit != 0;
    word.set(word.get() & !bit);
    marked
}

/// # Safety
/// `block` is ours and nothing in it is reachable.
unsafe fn release(block: NonNull<Block>) {
    // SAFETY: the caller's; the layout is the one it was allocated with.
    unsafe {
        let layout = Layout::from_size_align_unchecked(block.as_ref().size, BLOCK);
        dealloc(block.as_ptr().cast(), layout);
    }
}

/// # Safety
/// The `size` bytes at `cell` are a freed cell.
#[cfg(debug_assertions)]
unsafe fn poison(cell: usize, size: usize) {
    for i in 0..size / 8 {
        // SAFETY: the caller's.
        unsafe { *(cell as *mut u64).add(i) = POISON };
    }
}

#[cfg(not(debug_assertions))]
unsafe fn poison(_cell: usize, _size: usize) {}

#[derive(Default)]
struct Marker {
    /// Marked objects whose children aren't marked yet.
    gray: Vec<Value>,
}

impl Marker {
    fn mark(&mut self, v: Value) {
        if !matches!(v.tag(), Tag::Cons | Tag::Symbol | Tag::Object) {
            return;
        }
        let (block, granule) = locate(v.ptr());
        // SAFETY: a pointer value points into one of our blocks.
        let word = unsafe { &(*block).marks[granule / 64] };
        let bit = 1 << (granule % 64);
        if word.get() & bit == 0 {
            word.set(word.get() | bit);
            self.gray.push(v);
        }
    }

    fn trace(&mut self) {
        while let Some(v) = self.gray.pop() {
            // SAFETY: only live objects are marked, so these point to
            // objects of the type their tag says.
            unsafe {
                match v.tag() {
                    Tag::Cons => {
                        let cons = &*(v.ptr() as *const Cons);
                        self.mark(cons.car());
                        self.mark(cons.cdr());
                    }
                    Tag::Symbol => {
                        for child in (*(v.ptr() as *const Symbol)).children() {
                            self.mark(child);
                        }
                    }
                    _ => match object::header_type(v.ptr()) {
                        ObjType::Vector => {
                            for element in object::vector_at(v.ptr()) {
                                self.mark(element.get());
                            }
                        }
                        ObjType::Function => {
                            let (f, captured) = object::function_at(v.ptr());
                            self.mark(f.code);
                            self.mark(f.name.get());
                            for &c in captured {
                                self.mark(c);
                            }
                        }
                        ObjType::Code => {
                            for &c in object::code_at(v.ptr()).1 {
                                self.mark(c);
                            }
                        }
                        ObjType::String | ObjType::Float => {}
                    },
                }
            }
        }
    }
}

#[derive(Default)]
struct Roots {
    slots: Vec<Value>,
    free: Vec<usize>,
}

impl Roots {
    /// A slot holding `v`, reusing a freed one if there is one.
    fn alloc(&mut self, v: Value) -> usize {
        match self.free.pop() {
            Some(slot) => {
                self.slots[slot] = v;
                slot
            }
            None => {
                self.slots.push(v);
                self.slots.len() - 1
            }
        }
    }
}

/// A value the collector keeps alive while this handle exists.
pub struct Root<'h> {
    heap: &'h Heap,
    slot: usize,
}

impl Root<'_> {
    pub fn get(&self) -> Value {
        self.heap.roots.borrow().slots[self.slot]
    }

    pub fn set(&self, v: Value) {
        self.heap.roots.borrow_mut().slots[self.slot] = v;
    }
}

impl Drop for Root<'_> {
    fn drop(&mut self) {
        let mut roots = self.heap.roots.borrow_mut();
        roots.slots[self.slot] = Value::NIL;
        roots.free.push(self.slot);
    }
}

impl fmt::Debug for Root<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Root").field(&self.get()).finish()
    }
}

#[cfg(test)]
mod tests;
