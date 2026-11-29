//! Walking and building lists from Rust.
//!
//! Lisp can make a list circular (`setcdr`), and a Rust loop following
//! `cdr`s would then never end: compiled code checks the interrupt flag,
//! Rust loops don't. So Rust walks lists with [`Cells`], which notices.
//! It uses Brent's algorithm: remember a cell, walk on for a while and
//! see if it comes back, then remember a later one and walk twice as far.
//! A loop is found within a few times round it, at the cost of one
//! comparison per cell and no memory.

use crate::heap::{Heap, Root};
use crate::runtime::{Ctx, Exit};
use crate::value::Value;

/// What comes next in a list.
pub(crate) enum Step {
    /// A cell.
    Cell(Value),
    /// The end: `nil`, or for a dotted list its last cdr.
    End(Value),
    /// A cell that has been walked over already.
    Loop,
}

/// The cells of a list. As an iterator, it just stops at the end, whatever
/// it is; [`Proper`] makes an improper list an error.
///
/// A cell's cdr is read when the next one is asked for, so the caller may
/// change the list in between. If it also allocates, it must keep the
/// current cell rooted.
pub(crate) struct Cells<'h> {
    heap: &'h Heap,
    /// The last cell given, if any.
    cell: Option<Value>,
    list: Value,
    /// The cell remembered, how many more to walk before remembering
    /// another, and how many that was.
    mark: Value,
    left: u64,
    lap: u64,
}

impl<'h> Cells<'h> {
    pub(crate) fn new(heap: &'h Heap, list: Value) -> Cells<'h> {
        Cells {
            heap,
            cell: None,
            list,
            // Not a cell, so nothing matches it.
            mark: Value::UNBOUND,
            left: 2,
            lap: 2,
        }
    }

    pub(crate) fn step(&mut self) -> Step {
        let next = match self.cell {
            None => self.list,
            Some(cell) => self.heap.as_cons(cell).expect("a cell").cdr(),
        };
        if self.heap.as_cons(next).is_none() {
            return Step::End(next);
        }
        if next == self.mark {
            return Step::Loop;
        }
        self.left -= 1;
        if self.left == 0 {
            self.mark = next;
            self.lap *= 2;
            self.left = self.lap;
        }
        self.cell = Some(next);
        Step::Cell(next)
    }
}

impl Iterator for Cells<'_> {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        match self.step() {
            Step::Cell(cell) => Some(cell),
            Step::End(_) | Step::Loop => None,
        }
    }
}

/// The cells of a list that should be proper: a dotted one ends with a
/// `wrong-type-argument` error, a circular one with `circular-list`. The
/// list must be rooted.
pub(crate) struct Proper<'c> {
    cx: &'c Ctx,
    cells: Cells<'c>,
}

impl<'c> Proper<'c> {
    pub(crate) fn new(cx: &'c Ctx, list: Value) -> Proper<'c> {
        Proper {
            cx,
            cells: Cells::new(&cx.heap, list),
        }
    }
}

impl Iterator for Proper<'_> {
    type Item = Result<Value, Exit>;

    fn next(&mut self) -> Option<Result<Value, Exit>> {
        let (cx, list) = (self.cx, self.cells.list);
        match self.cells.step() {
            Step::Cell(cell) => Some(Ok(cell)),
            Step::End(Value::NIL) => None,
            Step::End(_) => Some(Err(cx.wrong_type(cx.syms.listp, list))),
            Step::Loop => Some(Err(cx.signal_with(cx.syms.circular_list, &[list]))),
        }
    }
}

/// A list built front to back, rooted as it grows.
pub(crate) struct Builder<'h> {
    heap: &'h Heap,
    head: Root<'h>,
    last: Value,
}

impl<'h> Builder<'h> {
    pub(crate) fn new(heap: &'h Heap) -> Builder<'h> {
        Builder {
            heap,
            head: heap.root(Value::NIL),
            last: Value::NIL,
        }
    }

    pub(crate) fn push(&mut self, v: Value) {
        let cell = self.heap.cons(v, Value::NIL);
        self.attach(cell);
        self.last = cell;
    }

    /// The list, with `tail` as its last cdr.
    pub(crate) fn finish_with(mut self, tail: Value) -> Value {
        self.attach(tail);
        self.head.get()
    }

    pub(crate) fn finish(self) -> Value {
        self.head.get()
    }

    fn attach(&mut self, tail: Value) {
        match self.heap.as_cons(self.last) {
            Some(last) => last.set_cdr(tail),
            None => self.head.set(tail),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A list of `n` elements whose last cdr is its `back`th cell.
    fn looped(heap: &Heap, n: usize, back: usize) -> Value {
        let list = heap.list(&vec![Value::T; n]);
        let cells: Vec<Value> = Cells::new(heap, list).collect();
        heap.as_cons(cells[n - 1]).unwrap().set_cdr(cells[back]);
        list
    }

    #[test]
    fn cells_end_at_any_tail() {
        let heap = Heap::new();
        let three = Value::fixnum(3).unwrap();
        for n in 0..100 {
            let items = vec![Value::T; n];
            for tail in [Value::NIL, three] {
                let mut cells = Cells::new(&heap, heap.list_star(&items, tail));
                assert_eq!(cells.by_ref().count(), n);
                assert!(matches!(cells.step(), Step::End(v) if v == tail));
            }
        }
    }

    #[test]
    fn loops_are_found() {
        let heap = Heap::new();
        for n in 1..60 {
            for back in 0..n {
                let mut cells = Cells::new(&heap, looped(&heap, n, back));
                let walked = cells.by_ref().count();
                assert!(walked >= n, "every cell is seen");
                assert!(walked <= 6 * n, "{walked} cells of {n}");
                assert!(matches!(cells.step(), Step::Loop));
            }
        }
    }

    #[test]
    fn builder() {
        let heap = Heap::new();
        heap.set_gc_stress(true);
        let mut b = Builder::new(&heap);
        for n in 0..3 {
            b.push(Value::fixnum(n).unwrap());
        }
        let list = heap.root(b.finish_with(Value::T));
        assert_eq!(crate::print::prin1(&heap, list.get()), "(0 1 2 . t)");
        assert_eq!(Builder::new(&heap).finish(), Value::NIL);
        assert_eq!(Builder::new(&heap).finish_with(Value::T), Value::T);
    }
}
