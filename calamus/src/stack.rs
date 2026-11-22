//! The Lisp stack: a runtime-owned array of values, apart from the machine
//! stack, where compiled code keeps every value that must survive a call.
//!
//! The collector marks every slot from the bottom to the stack pointer, so
//! a value in a slot is rooted, and a value only in a machine register is
//! not. That's what makes the collector precise without stack maps: JIT
//! code holds values in registers only between calls, and stores them in
//! its frame's slots before anything that might allocate.
//!
//! Each compiled function takes a frame of slots on entry (its variables
//! and temporaries) and zeroes it, since the slots may hold stale values
//! the collector has since freed. Arguments are passed in the caller's
//! slots: `args[-1]` is the function being called and `args[0..n]` the
//! arguments, so all of them stay rooted for the duration of the call.

use std::alloc::{Layout, alloc_zeroed, dealloc, handle_alloc_error};
use std::cell::Cell;

use crate::value::Value;

/// Slots in the Lisp stack: 1 MiB.
const SLOTS: usize = 1 << 17;

pub(crate) struct Stack {
    /// The first free slot. JIT code reads and moves it directly.
    pub(crate) sp: Cell<*mut Value>,
    /// One past the last slot.
    pub(crate) end: *mut Value,
    base: *mut Value,
}

impl Stack {
    pub(crate) fn new() -> Stack {
        let layout = Layout::array::<Value>(SLOTS).expect("stack layout");
        // SAFETY: the layout has a nonzero size. Zeroed memory is all nils
        // (and the pages are mapped only when touched).
        let base = unsafe { alloc_zeroed(layout) } as *mut Value;
        if base.is_null() {
            handle_alloc_error(layout);
        }
        Stack {
            sp: Cell::new(base),
            // SAFETY: one past the end of the allocation.
            end: unsafe { base.add(SLOTS) },
            base,
        }
    }

    /// The slots in use, for the collector.
    pub(crate) fn live(&self) -> &[Value] {
        // SAFETY: base..sp is within the allocation and initialized.
        unsafe {
            let len = self.sp.get().offset_from(self.base) as usize;
            std::slice::from_raw_parts(self.base, len)
        }
    }

    /// Push a call's slots, `function` then `args`, as a frame that's
    /// popped when the guard is dropped; `None` if there's no room.
    pub(crate) fn push_call(&self, function: Value, args: &[Value]) -> Option<Frame<'_>> {
        let start = self.sp.get();
        // SAFETY: sp is within the allocation, so the difference is too.
        let room = unsafe { self.end.offset_from(start) } as usize;
        if args.len() >= room {
            return None;
        }
        // SAFETY: there's room for the function and `args` from sp on.
        unsafe {
            start.write(function);
            std::ptr::copy_nonoverlapping(args.as_ptr(), start.add(1), args.len());
            self.sp.set(start.add(1 + args.len()));
        }
        Some(Frame { stack: self, start })
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        let layout = Layout::array::<Value>(SLOTS).expect("stack layout");
        // SAFETY: allocated in `new` with this layout.
        unsafe { dealloc(self.base as *mut u8, layout) };
    }
}

/// Slots pushed by Rust code; popped on drop.
pub(crate) struct Frame<'s> {
    stack: &'s Stack,
    start: *mut Value,
}

impl Frame<'_> {
    /// Where the arguments start (the function is just before).
    pub(crate) fn args(&self) -> *mut Value {
        // SAFETY: the frame has the function's slot, then the arguments.
        unsafe { self.start.add(1) }
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        // Frames are popped in the order they were pushed: whatever ran
        // above this one restored sp to where it found it.
        debug_assert!(self.stack.sp.get() >= self.start, "Lisp stack unbalanced");
        self.stack.sp.set(self.start);
    }
}
