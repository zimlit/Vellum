//! Equality: `eq`, `eql`, `equal`.

use std::collections::HashSet;

use crate::heap::{Heap, Type};
use crate::runtime::Ctx;
use crate::value::Value;

use super::boolean;

pub(super) fn define(cx: &Ctx) {
    cx.defun("eq", 2, Some(2), |_, a| Ok(boolean(a[0] == a[1])));
    cx.defun("eql", 2, Some(2), |cx, a| {
        Ok(boolean(eql(&cx.heap, a[0], a[1])))
    });
    cx.defun("equal", 2, Some(2), |cx, a| {
        Ok(boolean(equal(&cx.heap, a[0], a[1])))
    });
}

/// The same object, or floats with the same bits (so a NaN is `eql` to
/// itself, and `0.0` isn't to `-0.0`).
pub(super) fn eql(heap: &Heap, a: Value, b: Value) -> bool {
    a == b
        || matches!(
            (heap.as_float(a), heap.as_float(b)),
            (Some(x), Some(y)) if x.to_bits() == y.to_bits()
        )
}

/// After this many comparisons, start remembering pairs.
const CYCLE_CHECK: usize = 1000;

/// `eql`, or strings with the same text, or conses or vectors whose
/// contents are `equal`.
///
/// Works through a list of pairs still to compare instead of recursing.
/// Structure big enough to be circular has its pairs remembered: meeting
/// one again means a loop in both, and it needn't be followed again (if
/// the two differ anywhere, some other pair shows it).
pub(super) fn equal(heap: &Heap, a: Value, b: Value) -> bool {
    let mut work = vec![(a, b)];
    let mut seen = HashSet::new();
    let mut compared = 0;
    while let Some((a, b)) = work.pop() {
        if eql(heap, a, b) {
            continue;
        }
        compared += 1;
        if compared > CYCLE_CHECK && !seen.insert((a, b)) {
            continue;
        }
        match (heap.type_of(a), heap.type_of(b)) {
            (Type::Cons, Type::Cons) => {
                let (a, b) = (heap.as_cons(a).unwrap(), heap.as_cons(b).unwrap());
                work.push((a.cdr(), b.cdr()));
                work.push((a.car(), b.car()));
            }
            (Type::Vector, Type::Vector) => {
                let (a, b) = (heap.as_vector(a).unwrap(), heap.as_vector(b).unwrap());
                if a.len() != b.len() {
                    return false;
                }
                let pairs = a.iter().zip(b).map(|(a, b)| (a.get(), b.get()));
                work.extend(pairs.rev());
            }
            (Type::String, Type::String) if heap.as_str(a) == heap.as_str(b) => {}
            _ => return false,
        }
    }
    true
}
