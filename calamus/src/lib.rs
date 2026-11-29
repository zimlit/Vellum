//! Calamus: an Emacs-Lisp-like language, compiled straight to x86-64.
//!
//! Emacs Lisp semantics with lexical binding always on: symbols have
//! separate value and function cells, `defvar` makes a variable special,
//! `nil` is both the empty list and false. Vellum uses it for its config,
//! but the crate knows nothing about vellum.
//!
//! So far (step 8, parts A and B):
//! - [`Value`]: the tagged word every Lisp value is (`value.rs`).
//! - [`Heap`]: allocation and a precise, non-moving mark-sweep garbage
//!   collector (`heap.rs`); object layouts in `object.rs`; interned
//!   symbols in `symbol.rs`; the Lisp stack in `stack.rs`.
//! - [`Reader`] and [`prin1`] / [`princ`]: source text to data and back,
//!   in Emacs Lisp's syntax.
//! - [`Runtime`]: evaluation. Each top-level form is compiled to x86-64
//!   machine code and run; there is no interpreter. `compile.rs` turns
//!   forms into an expression tree (deciding how closures hold their
//!   variables), `jit.rs` turns that into machine code with dynasm-rs,
//!   and `runtime.rs` has the calling convention, errors, and the API. Primitives (Lisp functions in Rust) are in
//!   `primitives.rs`. With the `disasm` feature, `CALAMUS_DISASM=1`
//!   prints the generated code.
//! - [`InterruptHandle`]: stops running Lisp from another thread.
//! - `examples/repl.rs`: a REPL to try it in.
//!
//! # Values and the garbage collector
//!
//! A [`Value`] is a plain word, not a smart pointer: copying one doesn't
//! keep its object alive. The collector runs only inside calls that
//! allocate, and it keeps only what it can reach from its roots: interned
//! symbols, [`Root`] handles, and the values an allocation is building its
//! new object from. So the rule for Rust code is: **a `Value` held across
//! a call that can allocate must be rooted, or reachable from something
//! that is.** Breaking it leaves a dangling reference, which the type
//! system can't catch. Debug builds fill freed memory with an invalid
//! value so a dangling `Value` panics when used, and the stress mode
//! ([`Heap::set_gc_stress`], or `CALAMUS_GC_STRESS=1`) collects at every
//! allocation to make such bugs show up at once.
//!
//! JIT-compiled code (part B) follows the same rule by keeping every live
//! value in a slot of a runtime-owned stack across calls.

mod compile;
#[cfg(feature = "disasm")]
mod disasm;
mod heap;
mod jit;
mod list;
mod native_stack;
mod object;
mod primitives;
mod print;
mod reader;
mod runtime;
mod stack;
mod symbol;
mod value;

pub use heap::{Heap, Root, Stats, Type};
pub use object::{Cons, Symbol};
pub use print::{prin1, princ};
pub use reader::{Pos, ReadError, Reader};
pub use runtime::{Ctx, Error, Exit, InterruptHandle, Location, Primitive, Runtime};
pub use value::{MOST_NEGATIVE_FIXNUM, MOST_POSITIVE_FIXNUM, Value};
