//! The compiler's back end: an [`Expr`] tree to x86-64 machine code, with
//! dynasm-rs.
//!
//! A baseline compiler: one pass over the tree, each expression leaving
//! its value in `rax`. Variables and temporaries live in slots of the
//! function's Lisp stack frame, never only in a register across anything
//! that might allocate, which is what keeps the collector precise
//! (`stack.rs`). No register allocation yet.
//!
//! # Registers
//!
//! | Register | Holds                                                   |
//! |----------|---------------------------------------------------------|
//! | `rax`    | the value of the expression just compiled               |
//! | `r12`    | the [`Ctx`]                                             |
//! | `r13`    | the frame: slot `i` is at `[r13 + 8*i]`                 |
//! | `r14`    | the function running (from `args[-1]`)                  |
//! | `rbx`    | the arguments (`args`)                                  |
//!
//! All four are callee-saved in the System V ABI, so they survive calls
//! into Rust.
//!
//! # A function
//!
//! ```text
//! entry:  push rbp, rbx, r12, r13, r14     ; keeps rsp 16-byte aligned
//!         r12 = cx, r14 = args[-1], rbx = args
//!         r13 = Lisp stack pointer
//!         check the machine stack and the interrupt flag
//!         check the number of arguments (rdx)
//!         take the frame (stack overflow is an error); zero it
//!         copy the arguments into the parameters' slots; &rest list
//!         body                             ; value in rax
//! ret:    give the frame back, pop, ret    ; rax: the value, or EXIT
//! cold:   the paths that end in an error, out of the way
//! ```
//!
//! After every call the result is compared with [`Value::EXIT`]; if it's
//! an exit, a cold path records the call's source location (if no inner
//! frame did) and jumps, with `rax` still `EXIT`, to the innermost
//! handler around the call in this function, or to `ret`.
//!
//! # Handlers
//!
//! `condition-case`, `unwind-protect` and `catch` are labels their body's
//! exits jump to. Since slots are addressed from `r13` and the body pushes
//! nothing on the machine stack, there's nothing to unwind: the handler
//! asks the runtime whether the exit is its business (a matching
//! condition, its tag), and either handles it or jumps on to the next
//! handler out. `unwind-protect` keeps the exit in its frame while its
//! cleanup runs, then makes it the exit under way again.
//!
//! # Variables
//!
//! A variable the function binds lives in a slot of its frame. One it
//! captured from an enclosing function is in the closure, at `r14`. Either
//! place holds the value, or for a [boxed](Var::boxed) variable a cons
//! whose car is the value.
//!
//! # Dynamic binding
//!
//! A dynamic binding ([`Expr::Dynamic`]) swaps the new value, from its
//! hidden variable's slot, with the value in the symbol's value cell, so
//! the slot keeps the outer value. The body runs with a handler that
//! swaps it back, which every way out of the body passes through: the
//! end of the body, and every exit (an error, a `throw`, `quit`). Emacs
//! needs a separate stack of saved values (the specpdl) for this, since
//! its `longjmp` skips frames; exits here return through every frame, so
//! the outer value can stay in the frame, where the collector already
//! sees it.
//!
//! Each `lambda` gets its own code object. The enclosing function's code
//! embeds the lambda's template (a function object with nothing captured)
//! as a constant; making a closure copies it and appends the captured
//! values. A lambda that captures nothing is just its template.
//!
//! # Open-coded primitives
//!
//! Calls of a few primitives ([`Inline`]) compile to a fast path in line:
//! fixnum arithmetic and comparison on the tagged words, `car`/`cdr` of a
//! cons, `eq`, `null`, and `cons` popping the heap's free list. When it
//! doesn't apply (a float, overflow, a wrong type, time to collect), an
//! out-of-line path calls the primitive with the arguments the fast path
//! left in a call frame, so every error and every other case is the
//! primitive's.

use std::collections::HashSet;
use std::mem::offset_of;
use std::rc::Rc;

use dynasmrt::x64::{Assembler, Rq};
use dynasmrt::{AssemblyOffset, DynamicLabel, DynasmApi, DynasmLabelApi, ExecutableBuffer, dynasm};

use crate::compile::{Callee, Expr, Handler, Inline, Lambda, LocId, Var, VarId};
use crate::heap::{self, Root};
use crate::object::{
    CONS_CAR, CONS_CDR, CONSTANT, Cons, FUNCTION_CAPTURED, FUNCTION_ENTRY, Function, MANY, ObjType,
    SYMBOL_FLAGS, SYMBOL_FUNCTION, SYMBOL_VALUE,
};
use crate::reader::Pos;
use crate::runtime::{self, Ctx, Location};
use crate::value::{Tag, Value};

/// Machine code, owned by a code object (`heap.rs` frees it with the
/// object).
pub(crate) struct CodeBlock {
    #[expect(dead_code, reason = "owns the memory the code is in")]
    buffer: ExecutableBuffer,
    file: Option<Rc<str>>,
    /// The position of each [`LocId`] used in the code.
    locations: Vec<Option<Pos>>,
}

/// A function's address, for compiled code to call.
fn address(f: *const ()) -> i64 {
    f as i64
}

macro_rules! asm {
    ($ops:expr; $($t:tt)*) => {
        dynasm!($ops ; .arch x64 ; $($t)*)
    };
}

/// Offsets into the [`Ctx`] for compiled code.
const SP: i32 = offset_of!(Ctx, heap.stack.sp) as i32;
const STACK_END: i32 = offset_of!(Ctx, heap.stack.end) as i32;
const FREE_CONSES: i32 = (offset_of!(Ctx, heap.free) + 8 * heap::CONS) as i32;
const ALLOCATED: i32 = offset_of!(Ctx, heap.allocated) as i32;
const LIMIT: i32 = offset_of!(Ctx, heap.limit) as i32;
const CONS_SIZE: i32 = size_of::<Cons>() as i32;
const NATIVE_LIMIT: i32 = offset_of!(Ctx, native_limit) as i32;
const INTERRUPT: i32 = offset_of!(Ctx, interrupt_flag) as i32;

/// Offsets of fields from a tagged pointer: the tag is part of the
/// displacement, so loading a field needs no untagging.
const SYMBOL: i32 = Tag::SYMBOL_BITS;
const VALUE_CELL: i32 = SYMBOL_VALUE as i32 - SYMBOL;
const FUNCTION_CELL: i32 = SYMBOL_FUNCTION as i32 - SYMBOL;
const FLAGS: i32 = SYMBOL_FLAGS as i32 - SYMBOL;
const OBJECT: i32 = Tag::OBJECT_BITS;
const HEADER_TYPE: i32 = -OBJECT;
const ENTRY: i32 = FUNCTION_ENTRY as i32 - OBJECT;
const CAPTURED: i32 = FUNCTION_CAPTURED as i32 - OBJECT;
const CONS: i32 = Tag::CONS_BITS;
const CAR: i32 = CONS_CAR as i32 - CONS;
const CDR: i32 = CONS_CDR as i32 - CONS;
/// The free list link in a free cell (`heap.rs`).
const FREE_LINK: i32 = 8;

const FUNCTION_TYPE: i8 = ObjType::Function as i8;
const CONSTANT_FLAG: i8 = CONSTANT as i8;

const EXIT: i32 = Value::EXIT.bits() as i32;
const UNBOUND: i32 = Value::UNBOUND.bits() as i32;

/// Compile `lambda` to a function object: its template, if it captures
/// anything. `vars` is the table of the variables of the whole top-level
/// form.
pub(crate) fn assemble<'c>(cx: &'c Ctx, vars: &[Var], lambda: &Lambda) -> Root<'c> {
    let mut ops = Assembler::new().expect("mapping memory for code");
    let ret = ops.new_dynamic_label();
    let mut e = Emitter {
        cx,
        vars,
        captures: &lambda.captures,
        ops,
        constants: Vec::new(),
        seen: HashSet::new(),
        templates: Vec::new(),
        slots: vec![None; vars.len()],
        depth: 0,
        max_depth: 0,
        cold: Vec::new(),
        ret,
        handler: ret,
    };
    let entry = e.function(lambda);
    // The templates stay rooted until the code object holds them.
    let Emitter {
        ops,
        constants,
        templates: _templates,
        ..
    } = e;
    let buffer = ops.finalize().expect("no executors");
    #[cfg(feature = "disasm")]
    crate::disasm::dump(&buffer, &[entry]);

    let heap = &cx.heap;
    let entry = buffer.ptr(entry) as usize;
    let block = Box::new(CodeBlock {
        buffer,
        file: lambda.file.clone(),
        locations: lambda.locations.clone(),
    });
    let code = heap.root(heap.code(block, &constants));
    let arity = (lambda.min_args, lambda.max_args);
    let function = Function::new(0, entry, code.get(), Value::NIL, arity, None);
    heap.root(heap.function(function, &[]))
}

/// A path out of the way, compiled after the function's body. Those that
/// end in an exit jump to `target`: the handler around where they came
/// from, or `ret`.
enum Cold {
    /// A call returned `EXIT`.
    Exit {
        label: DynamicLabel,
        loc: LocId,
        target: DynamicLabel,
    },
    /// An open-coded primitive's fast path didn't apply: call the
    /// primitive, its arguments already in the frame, and go back.
    Primitive {
        label: DynamicLabel,
        back: DynamicLabel,
        function: Value,
        /// The callee's slot; the arguments follow.
        callee: i32,
        nargs: usize,
        loc: LocId,
        target: DynamicLabel,
    },
    VoidVariable {
        label: DynamicLabel,
        symbol: Value,
        loc: LocId,
        target: DynamicLabel,
    },
    SettingConstant {
        label: DynamicLabel,
        symbol: Value,
        loc: LocId,
        target: DynamicLabel,
    },
    /// The interrupt flag is set: at function entry (no location), or
    /// at the end of a loop iteration.
    Interrupt {
        label: DynamicLabel,
        loc: Option<LocId>,
        target: DynamicLabel,
    },
    /// Called with too few or too many arguments (before the frame
    /// exists, with the number still in `rdx`).
    WrongArgs(DynamicLabel),
    /// No room on the Lisp stack for the frame, or on the machine stack.
    StackOverflow(DynamicLabel),
}

struct Emitter<'a> {
    cx: &'a Ctx,
    vars: &'a [Var],
    /// The variables in the closure, in order.
    captures: &'a [VarId],
    ops: Assembler,
    /// Heap objects the code embeds the addresses of; the code object
    /// keeps them alive.
    constants: Vec<Value>,
    seen: HashSet<Value>,
    /// The templates of the lambdas inside, which are among `constants`
    /// but need rooting until the code object exists: assembling the next
    /// one allocates.
    templates: Vec<Root<'a>>,
    /// The slot (as its displacement from `r13`) of each variable this
    /// function binds, once bound.
    slots: Vec<Option<i32>>,
    /// Slots in use, and the most ever in use: the frame size.
    depth: usize,
    max_depth: usize,
    cold: Vec<Cold>,
    ret: DynamicLabel,
    /// Where an exit in the code being compiled goes: the innermost
    /// handler, or `ret`.
    handler: DynamicLabel,
}

impl Emitter<'_> {
    /// The whole function; returns its entry.
    fn function(&mut self, lambda: &Lambda) -> AssemblyOffset {
        let entry = self.ops.offset();
        let overflow = self.ops.new_dynamic_label();
        asm!(self.ops
            ; push rbp
            ; mov rbp, rsp
            ; push rbx
            ; push r12
            ; push r13
            ; push r14
            ; mov r12, rdi
            ; mov r14, [rsi - 8]
            ; mov rbx, rsi
            ; mov r13, [r12 + SP]
            ; cmp rsp, [r12 + NATIVE_LIMIT]
            ; jb =>overflow
        );
        self.check_interrupt(None);
        self.check_arity(lambda);
        // The frame size isn't known until the body is compiled, so this
        // is patched afterwards (`mov r32, imm32` has one encoding, so the
        // patch is the same length).
        let frame_size = self.ops.offset();
        asm!(self.ops
            ; mov ecx, DWORD 0
            ; lea rax, [r13 + rcx * 8]
            ; cmp rax, [r12 + STACK_END]
            ; ja =>overflow
            ; mov [r12 + SP], rax
            ; mov rdi, r13
            ; xor eax, eax
            ; rep stosq
        );
        self.cold.push(Cold::StackOverflow(overflow));

        self.params(lambda);
        self.body(&lambda.body);

        asm!(self.ops
            ; =>self.ret
            ; mov [r12 + SP], r13
            ; pop r14
            ; pop r13
            ; pop r12
            ; pop rbx
            ; pop rbp
            ; ret
        );
        // A cold path can add another (a call's exit check).
        while let Some(cold) = self.cold.pop() {
            self.cold(cold);
        }

        let slots = self.max_depth as i32;
        let mut patch = self.ops.alter_uncommitted();
        patch.goto(frame_size);
        asm!(patch; mov ecx, DWORD slots);
        entry
    }

    /// If the interrupt flag is set, signal `quit`.
    fn check_interrupt(&mut self, loc: Option<LocId>) {
        let label = self.ops.new_dynamic_label();
        asm!(self.ops
            ; mov rax, [r12 + INTERRUPT]
            ; cmp BYTE [rax], 0
            ; jne =>label
        );
        self.cold.push(Cold::Interrupt {
            label,
            loc,
            target: self.handler,
        });
    }

    /// Compare the number of arguments, in `rdx`, with what `lambda`
    /// takes.
    fn check_arity(&mut self, lambda: &Lambda) {
        let wrong = self.ops.new_dynamic_label();
        let (min, max) = (lambda.min_args as i32, lambda.max_args as i32);
        if min > 0 {
            asm!(self.ops; cmp rdx, min; jb =>wrong);
        }
        if lambda.max_args != MANY {
            asm!(self.ops; cmp rdx, max; ja =>wrong);
        }
        if min > 0 || lambda.max_args != MANY {
            self.cold.push(Cold::WrongArgs(wrong));
        }
    }

    /// Give the parameters their slots and the arguments' values (`nil`
    /// for an optional one with no argument: the frame starts zeroed).
    /// Then the `&rest` list, then boxes for the parameters that need
    /// them.
    fn params(&mut self, lambda: &Lambda) {
        let done = self.ops.new_dynamic_label();
        for (i, &id) in lambda.params.iter().enumerate() {
            let slot = self.bind_slot(id);
            if i as u32 >= lambda.min_args {
                // An optional one: if this argument is missing, so are
                // the rest.
                asm!(self.ops; cmp rdx, i as i32; jbe =>done);
            }
            let arg = 8 * i as i32;
            asm!(self.ops
                ; mov rax, [rbx + arg]
                ; mov [r13 + slot], rax
            );
        }
        asm!(self.ops; =>done);
        if let Some(id) = lambda.rest {
            let slot = self.bind_slot(id);
            let from = lambda.params.len() as i32;
            asm!(self.ops
                ; mov rdi, r12
                ; mov rsi, rbx
                ; mov ecx, from
            );
            self.call_rust(rt_rest as *const ());
            asm!(self.ops; mov [r13 + slot], rax);
        }
        for &id in lambda.params.iter().chain(&lambda.rest) {
            if self.vars[id].boxed() {
                let slot = self.slots[id].unwrap();
                asm!(self.ops; mov rax, [r13 + slot]);
                self.box_rax();
                asm!(self.ops; mov [r13 + slot], rax);
            }
        }
    }

    fn expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Const(v) => self.constant(*v),
            Expr::Local(id) => {
                self.load_place(Rq::RAX, *id);
                if self.vars[*id].boxed() {
                    asm!(self.ops; mov rax, [rax + CAR]);
                }
            }
            Expr::Global { symbol, loc } => {
                let void = self.ops.new_dynamic_label();
                self.load(Rq::RCX, *symbol);
                asm!(self.ops
                    ; mov rax, [rcx + VALUE_CELL]
                    ; cmp rax, UNBOUND
                    ; je =>void
                );
                self.cold.push(Cold::VoidVariable {
                    label: void,
                    symbol: *symbol,
                    loc: *loc,
                    target: self.handler,
                });
            }
            Expr::SetLocal(id, value) => {
                self.expr(value);
                if self.vars[*id].boxed() {
                    self.load_place(Rq::RCX, *id);
                    asm!(self.ops; mov [rcx + CAR], rax);
                } else {
                    // Not captured (a captured variable that's set is
                    // boxed), so it's in this frame.
                    let slot = self.slots[*id].expect("bound here");
                    asm!(self.ops; mov [r13 + slot], rax);
                }
            }
            Expr::SetGlobal { symbol, value, loc } => self.set_global(*symbol, value, *loc),
            Expr::If(test, then, otherwise) => {
                let (alternative, end) =
                    (self.ops.new_dynamic_label(), self.ops.new_dynamic_label());
                self.expr(test);
                asm!(self.ops; test rax, rax; jz =>alternative);
                self.expr(then);
                asm!(self.ops; jmp =>end; =>alternative);
                self.expr(otherwise);
                asm!(self.ops; =>end);
            }
            Expr::Progn(body) => self.body(body),
            Expr::And(exprs) => self.and_or(exprs, true),
            Expr::Or(exprs) => self.and_or(exprs, false),
            Expr::While(test, body, loc) => {
                let (top, end) = (self.ops.new_dynamic_label(), self.ops.new_dynamic_label());
                asm!(self.ops; =>top);
                self.expr(test);
                asm!(self.ops; test rax, rax; jz =>end);
                self.body(body);
                self.check_interrupt(Some(*loc));
                // `while` is nil, which rax is when the test fails.
                asm!(self.ops; jmp =>top; =>end);
            }
            Expr::Prog1(first, rest) => {
                self.expr(first);
                let slot = self.push_slots(1);
                asm!(self.ops; mov [r13 + slot], rax);
                for e in rest {
                    self.expr(e);
                }
                asm!(self.ops; mov rax, [r13 + slot]);
                self.pop_slots(1);
            }
            Expr::Let(bindings, body) => {
                for (id, value) in bindings {
                    self.expr(value);
                    if self.vars[*id].boxed() {
                        self.box_rax();
                    }
                    let slot = self.bind_slot(*id);
                    asm!(self.ops; mov [r13 + slot], rax);
                }
                self.body(body);
                self.pop_slots(bindings.len());
            }
            Expr::Dynamic(bindings, body) => self.dynamic(bindings, body),
            Expr::Defvar { symbol, value } => self.defvar(*symbol, value),
            Expr::Call {
                function,
                args,
                loc,
            } => self.call(function, args, *loc),
            Expr::Inline {
                op,
                function,
                args,
                loc,
            } => self.inline(*op, *function, args, *loc),
            Expr::Closure(lambda) => self.closure(lambda),
            Expr::ConditionCase {
                var,
                body,
                handlers,
                success,
            } => self.condition_case(*var, body, handlers, success.as_deref()),
            Expr::UnwindProtect(body, cleanup) => self.unwind_protect(body, cleanup),
            Expr::Catch(tag, body) => self.catch(tag, body),
        }
    }

    /// Bind each symbol in `bindings` to the value in its variable's slot
    /// for the body (see the module docs).
    fn dynamic(&mut self, bindings: &[(Value, VarId)], body: &[Expr]) {
        for &(symbol, id) in bindings {
            self.swap_value(symbol, id);
        }
        let unbind = self.ops.new_dynamic_label();
        let outer = std::mem::replace(&mut self.handler, unbind);
        self.body(body);
        self.handler = outer;
        // `rax` is the body's value or `EXIT`; restoring calls nothing,
        // so it stays.
        asm!(self.ops; =>unbind);
        for &(symbol, id) in bindings.iter().rev() {
            self.swap_value(symbol, id);
        }
        asm!(self.ops
            ; cmp rax, EXIT
            ; je =>outer
        );
    }

    /// Swap the value in `symbol`'s value cell with the one in variable
    /// `id`'s slot. Leaves `rax` alone.
    #[inline]
    fn swap_value(&mut self, symbol: Value, id: VarId) {
        let slot = self.slots[id].expect("bound here");
        self.load(Rq::RCX, symbol);
        asm!(self.ops
            ; mov rdx, [r13 + slot]
            ; mov rsi, [rcx + VALUE_CELL]
            ; mov [rcx + VALUE_CELL], rdx
            ; mov [r13 + slot], rsi
        );
    }

    /// `(defvar SYMBOL VALUE)`: evaluate and set the value only if the
    /// symbol is void; the symbol.
    fn defvar(&mut self, symbol: Value, value: &Expr) {
        let bound = self.ops.new_dynamic_label();
        self.load(Rq::RCX, symbol);
        asm!(self.ops
            ; cmp QWORD [rcx + VALUE_CELL], UNBOUND
            ; jne =>bound
        );
        self.expr(value);
        self.load(Rq::RCX, symbol);
        asm!(self.ops
            ; mov [rcx + VALUE_CELL], rax
            ; =>bound
        );
        self.load(Rq::RAX, symbol);
    }

    /// `condition-case`: the body runs with this as its handler. On an
    /// exit, each handler asks the runtime whether it handles it; one
    /// that does takes the condition and runs.
    fn condition_case(
        &mut self,
        var: Option<VarId>,
        body: &Expr,
        handlers: &[Handler],
        success: Option<&[Expr]>,
    ) {
        if let Some(id) = var {
            self.bind_slot(id);
        }
        let (caught, done) = (self.ops.new_dynamic_label(), self.ops.new_dynamic_label());
        let outer = std::mem::replace(&mut self.handler, caught);
        self.expr(body);
        self.handler = outer;
        if let Some(success) = success {
            self.set_var(var);
            self.body(success);
        }
        asm!(self.ops; jmp =>done; =>caught);
        for handler in handlers {
            let next = self.ops.new_dynamic_label();
            asm!(self.ops; mov rdi, r12);
            self.load(Rq::RSI, handler.conditions);
            self.call_rust(rt_handles as *const ());
            asm!(self.ops
                ; test al, al
                ; jz =>next
                ; mov rdi, r12
            );
            self.call_rust(rt_take_condition as *const ());
            self.set_var(var);
            self.body(&handler.body);
            asm!(self.ops; jmp =>done; =>next);
        }
        // Not this one's: on to the next handler out.
        asm!(self.ops
            ; mov rax, EXIT
            ; jmp =>outer
            ; =>done
        );
        if var.is_some() {
            self.pop_slots(1);
        }
    }

    /// Bind `var`, if any, to `rax` (in its slot, already taken).
    fn set_var(&mut self, var: Option<VarId>) {
        let Some(id) = var else {
            return;
        };
        if self.vars[id].boxed() {
            self.box_rax();
        }
        let slot = self.slots[id].unwrap();
        asm!(self.ops; mov [r13 + slot], rax);
    }

    /// `unwind-protect`: however the body ends, its value or `EXIT` goes
    /// in a slot, and an exit's details in three more, while the cleanup
    /// runs. Then the value, or the exit again.
    fn unwind_protect(&mut self, body: &Expr, cleanup: &[Expr]) {
        let value = self.push_slots(4);
        let exit = value + 8;
        let (unwind, run, done) = (
            self.ops.new_dynamic_label(),
            self.ops.new_dynamic_label(),
            self.ops.new_dynamic_label(),
        );
        let outer = std::mem::replace(&mut self.handler, unwind);
        self.expr(body);
        self.handler = outer;
        asm!(self.ops
            ; =>unwind
            ; mov [r13 + value], rax
            ; cmp rax, EXIT
            ; jne =>run
            ; mov rdi, r12
            ; lea rsi, [r13 + exit]
        );
        self.call_rust(rt_save_exit as *const ());
        asm!(self.ops; =>run);
        // An exit from the cleanup itself replaces the saved one.
        for e in cleanup {
            self.expr(e);
        }
        asm!(self.ops
            ; mov rax, [r13 + value]
            ; cmp rax, EXIT
            ; jne =>done
            ; mov rdi, r12
            ; lea rsi, [r13 + exit]
        );
        self.call_rust(rt_restore_exit as *const ());
        asm!(self.ops
            ; mov rax, EXIT
            ; jmp =>outer
            ; =>done
        );
        self.pop_slots(4);
    }

    /// `catch`: the tag is kept in a slot and registered with the runtime
    /// while the body runs. However the body ends, the runtime unregisters
    /// it and turns a throw to it into the thrown value.
    fn catch(&mut self, tag: &Expr, body: &[Expr]) {
        self.expr(tag);
        let slot = self.push_slots(1);
        asm!(self.ops
            ; mov [r13 + slot], rax
            ; mov rdi, r12
            ; mov rsi, rax
        );
        self.call_rust(rt_push_catch as *const ());
        let end = self.ops.new_dynamic_label();
        let outer = std::mem::replace(&mut self.handler, end);
        self.body(body);
        self.handler = outer;
        asm!(self.ops
            ; =>end
            ; mov rdi, r12
            ; mov rsi, rax
        );
        self.call_rust(rt_end_catch as *const ());
        asm!(self.ops
            ; cmp rax, EXIT
            ; je =>outer
        );
        self.pop_slots(1);
    }

    /// An open-coded primitive. The arguments go in a call frame, as for
    /// a call, so the slow path can call the primitive with them. Each
    /// fast path starts with the last argument in `rax` and, with two,
    /// the first at `[r13 + first]`; it leaves the result in `rax` or
    /// jumps to `slow`.
    fn inline(&mut self, op: Inline, function: Value, args: &[Expr], loc: LocId) {
        let callee = self.push_slots(1 + args.len());
        let first = callee + 8;
        for (i, arg) in args.iter().enumerate() {
            self.expr(arg);
            let slot = first + 8 * i as i32;
            asm!(self.ops; mov [r13 + slot], rax);
        }
        let (slow, done) = (self.ops.new_dynamic_label(), self.ops.new_dynamic_label());
        match op {
            Inline::Eq => self.eq(first),
            Inline::Null => self.null(),
            Inline::Car => self.list_field(CAR, slow, done),
            Inline::Cdr => self.list_field(CDR, slow, done),
            Inline::Cons => self.inline_cons(first, slow),
            Inline::Add1 => self.add_immediate(2, slow),
            Inline::Sub1 => self.add_immediate(-2, slow),
            Inline::Sub if args.len() == 1 => self.negate(slow),
            Inline::Add => self.add(first, slow),
            Inline::Sub => self.subtract(first, slow),
            Inline::Lt => self.compare(first, slow, |ops| asm!(ops; setl al)),
            Inline::Gt => self.compare(first, slow, |ops| asm!(ops; setg al)),
            Inline::Le => self.compare(first, slow, |ops| asm!(ops; setle al)),
            Inline::Ge => self.compare(first, slow, |ops| asm!(ops; setge al)),
            Inline::NumEq => self.compare(first, slow, |ops| asm!(ops; sete al)),
        }
        asm!(self.ops; =>done);
        // `eq` and `null` always take the fast path.
        if !matches!(op, Inline::Eq | Inline::Null) {
            self.cold.push(Cold::Primitive {
                label: slow,
                back: done,
                function,
                callee,
                nargs: args.len(),
                loc,
                target: self.handler,
            });
        }
        self.pop_slots(1 + args.len());
    }

    #[inline]
    fn eq(&mut self, first: i32) {
        asm!(self.ops
            ; cmp [r13 + first], rax
            ; sete al
        );
        self.boolean();
    }

    #[inline]
    fn null(&mut self) {
        asm!(self.ops
            ; test rax, rax
            ; sete al
        );
        self.boolean();
    }

    /// The car or cdr (`field`) of a cons; `nil`'s are `nil`.
    #[inline]
    fn list_field(&mut self, field: i32, slow: DynamicLabel, done: DynamicLabel) {
        asm!(self.ops
            ; test rax, rax
            ; jz =>done
            ; mov ecx, eax
            ; and ecx, 7
            ; cmp ecx, CONS
            ; jne =>slow
            ; mov rax, [rax + field]
        );
    }

    // Fixnums are `2n + 1`, so these work on them tagged: the tagged
    // words compare as the numbers do, adding `2k` adds `k`, and the
    // processor's overflow flag is exactly fixnum overflow.

    /// `1+` (`delta` 2) or `1-` (-2).
    #[inline]
    fn add_immediate(&mut self, delta: i32, slow: DynamicLabel) {
        asm!(self.ops
            ; test al, 1
            ; jz =>slow
            ; add rax, delta
            ; jo =>slow
        );
    }

    /// `2 - (2n + 1)` is `-n` tagged.
    #[inline]
    fn negate(&mut self, slow: DynamicLabel) {
        asm!(self.ops
            ; test al, 1
            ; jz =>slow
            ; mov ecx, 2
            ; sub rcx, rax
            ; jo =>slow
            ; mov rax, rcx
        );
    }

    /// `(2a + 1) - 1 + (2b + 1)` is `a + b` tagged.
    #[inline]
    fn add(&mut self, first: i32, slow: DynamicLabel) {
        self.both_fixnums(first, slow);
        asm!(self.ops
            ; sub rcx, 1
            ; add rcx, rax
            ; jo =>slow
            ; mov rax, rcx
        );
    }

    /// `(2a + 1) - (2b + 1) + 1` is `a - b` tagged.
    #[inline]
    fn subtract(&mut self, first: i32, slow: DynamicLabel) {
        self.both_fixnums(first, slow);
        asm!(self.ops
            ; sub rcx, rax
            ; jo =>slow
            ; lea rax, [rcx + 1]
        );
    }

    /// Compare the arguments; `set` sets `al` from the flags.
    #[inline]
    fn compare(&mut self, first: i32, slow: DynamicLabel, set: fn(&mut Assembler)) {
        self.both_fixnums(first, slow);
        asm!(self.ops; cmp rcx, rax);
        set(&mut self.ops);
        self.boolean();
    }

    /// Load the first argument into `rcx`; unless it and `rax` are both
    /// fixnums (their AND is odd), go to `slow`.
    #[inline]
    fn both_fixnums(&mut self, first: i32, slow: DynamicLabel) {
        asm!(self.ops
            ; mov rcx, [r13 + first]
            ; mov edx, ecx
            ; and edx, eax
            ; test dl, 1
            ; jz =>slow
        );
    }

    /// `rax` = `t` if `al` is 1, `nil` if 0.
    #[inline]
    fn boolean(&mut self) {
        const _: () = assert!(Value::NIL.bits() == 0 && Value::T.bits() == 8);
        asm!(self.ops
            ; movzx eax, al
            ; shl eax, 3
        );
    }

    /// A cons of the value at `car` and `rax`, popped off the heap's free
    /// list as `Heap::alloc` would, unless the list is empty or it's time
    /// to collect: then `slow`.
    #[inline]
    fn inline_cons(&mut self, car: i32, slow: DynamicLabel) {
        let (car_field, cdr_field) = (CONS_CAR as i32, CONS_CDR as i32);
        asm!(self.ops
            ; mov rcx, [r12 + FREE_CONSES]
            ; test rcx, rcx
            ; jz =>slow
            ; mov rdx, [r12 + ALLOCATED]
            ; cmp rdx, [r12 + LIMIT]
            ; jae =>slow
            ; add rdx, CONS_SIZE
            ; mov [r12 + ALLOCATED], rdx
            ; mov rdx, [rcx + FREE_LINK]
            ; mov [r12 + FREE_CONSES], rdx
            ; mov [rcx + cdr_field], rax
            ; mov rdx, [r13 + car]
            ; mov [rcx + car_field], rdx
            ; lea rax, [rcx + CONS]
        );
    }

    /// Put what variable `id`'s place holds (its value, or its box) in
    /// `reg`.
    fn load_place(&mut self, reg: Rq, id: VarId) {
        if let Some(slot) = self.slots[id] {
            asm!(self.ops; mov Rq(reg), [r13 + slot]);
        } else {
            let k = self.captures.iter().position(|&c| c == id);
            let disp = CAPTURED + 8 * k.expect("captured") as i32;
            asm!(self.ops; mov Rq(reg), [r14 + disp]);
        }
    }

    /// Replace `rax` with a box holding it.
    fn box_rax(&mut self) {
        asm!(self.ops
            ; mov rdi, r12
            ; mov rsi, rax
        );
        self.call_rust(rt_box as *const ());
    }

    /// A closure of `lambda`, capturing the current places of its
    /// variables.
    fn closure(&mut self, lambda: &Lambda) {
        let template = assemble(self.cx, self.vars, lambda);
        let t = template.get();
        self.templates.push(template);
        let n = lambda.captures.len();
        if n == 0 {
            self.constant(t);
            return;
        }
        // The captured values in a row of slots, for the helper to copy.
        let first = self.push_slots(n);
        for (k, &id) in lambda.captures.iter().enumerate() {
            self.load_place(Rq::RAX, id);
            let slot = first + 8 * k as i32;
            asm!(self.ops; mov [r13 + slot], rax);
        }
        asm!(self.ops; mov rdi, r12);
        self.load(Rq::RSI, t);
        asm!(self.ops
            ; lea rdx, [r13 + first]
            ; mov ecx, n as i32
        );
        self.call_rust(rt_make_closure as *const ());
        self.pop_slots(n);
    }

    fn body(&mut self, body: &[Expr]) {
        if body.is_empty() {
            self.constant(Value::NIL);
        }
        for e in body {
            self.expr(e);
        }
    }

    /// `and` stops at the first nil, `or` at the first non-nil; either
    /// way that value is the result, as is the last one's.
    fn and_or(&mut self, exprs: &[Expr], and: bool) {
        let Some((last, init)) = exprs.split_last() else {
            self.constant(if and { Value::T } else { Value::NIL });
            return;
        };
        let end = self.ops.new_dynamic_label();
        for e in init {
            self.expr(e);
            asm!(self.ops; test rax, rax);
            if and {
                asm!(self.ops; jz =>end);
            } else {
                asm!(self.ops; jnz =>end);
            }
        }
        self.expr(last);
        asm!(self.ops; =>end);
    }

    fn set_global(&mut self, symbol: Value, value: &Expr, loc: LocId) {
        self.expr(value);
        let constant = self.ops.new_dynamic_label();
        self.cold.push(Cold::SettingConstant {
            label: constant,
            symbol,
            loc,
            target: self.handler,
        });
        if symbol == Value::NIL || symbol == Value::T {
            // Immediates, with no cells to store into.
            asm!(self.ops; jmp =>constant);
            return;
        }
        self.load(Rq::RCX, symbol);
        asm!(self.ops
            ; test BYTE [rcx + FLAGS], CONSTANT_FLAG
            ; jnz =>constant
            ; mov [rcx + VALUE_CELL], rax
        );
    }

    /// Call `function` with `args`.
    ///
    /// The frame gets a slot for the callee and one per argument, in
    /// order, which become the callee's `args[-1..n]`. A function object
    /// (in the symbol's function cell, or computed) is called directly;
    /// anything else (void, an alias, a symbol computed) goes through
    /// [`runtime::call`], which sorts it out.
    fn call(&mut self, function: &Callee, args: &[Expr], loc: LocId) {
        let callee = self.push_slots(1 + args.len());
        let first_arg = callee + 8;
        if let Callee::Computed(f) = function {
            // The function before the arguments, as `funcall` has it.
            self.expr(f);
            asm!(self.ops; mov [r13 + callee], rax);
        }
        for (i, arg) in args.iter().enumerate() {
            self.expr(arg);
            let slot = first_arg + 8 * i as i32;
            asm!(self.ops; mov [r13 + slot], rax);
        }
        let nargs = args.len() as i32;
        let (general, done) = (self.ops.new_dynamic_label(), self.ops.new_dynamic_label());
        // `rax`: what to give `runtime::call`; `rcx`: maybe a function
        // object.
        let direct = match function {
            Callee::Named(symbol) => {
                self.load(Rq::RAX, *symbol);
                let direct = *symbol != Value::NIL && *symbol != Value::T;
                if direct {
                    asm!(self.ops; mov rcx, [rax + FUNCTION_CELL]);
                }
                direct
            }
            Callee::Computed(_) => {
                asm!(self.ops
                    ; mov rax, [r13 + callee]
                    ; mov rcx, rax
                );
                true
            }
        };
        if direct {
            asm!(self.ops
                ; mov edx, ecx
                ; and edx, 7
                ; cmp edx, OBJECT
                ; jne =>general
                ; cmp BYTE [rcx + HEADER_TYPE], FUNCTION_TYPE
                ; jne =>general
                ; mov [r13 + callee], rcx
                ; mov rdi, r12
                ; lea rsi, [r13 + first_arg]
                ; mov edx, nargs
                ; call QWORD [rcx + ENTRY]
                ; jmp =>done
            );
        }
        let call = address(runtime::call as *const ());
        asm!(self.ops
            ; =>general
            ; mov [r13 + callee], rax
            ; mov rdi, r12
            ; lea rsi, [r13 + first_arg]
            ; mov edx, nargs
            ; mov rax, QWORD call
            ; call rax
            ; =>done
        );
        self.check_exit(loc);
        self.pop_slots(1 + args.len());
    }

    /// After a call: on `EXIT`, record `loc` and go to the handler.
    fn check_exit(&mut self, loc: LocId) {
        self.check_exit_to(loc, self.handler);
    }

    fn check_exit_to(&mut self, loc: LocId, target: DynamicLabel) {
        let label = self.ops.new_dynamic_label();
        asm!(self.ops; cmp rax, EXIT; je =>label);
        self.cold.push(Cold::Exit { label, loc, target });
    }

    /// A cold path. Those that end in an exit signal their error (unless
    /// a call already did), record the location if they have one, and go
    /// to their target with `EXIT`.
    fn cold(&mut self, cold: Cold) {
        let (loc, target) = match cold {
            Cold::Exit { label, loc, target } => {
                asm!(self.ops; =>label);
                (Some(loc), target)
            }
            Cold::VoidVariable {
                label,
                symbol,
                loc,
                target,
            } => {
                asm!(self.ops; =>label);
                self.call_helper(rt_void_variable as *const (), Some(symbol));
                (Some(loc), target)
            }
            Cold::SettingConstant {
                label,
                symbol,
                loc,
                target,
            } => {
                asm!(self.ops; =>label);
                self.call_helper(rt_setting_constant as *const (), Some(symbol));
                (Some(loc), target)
            }
            Cold::Interrupt { label, loc, target } => {
                asm!(self.ops; =>label);
                self.call_helper(rt_quit as *const (), None);
                (loc, target)
            }
            Cold::Primitive {
                label,
                back,
                function,
                callee,
                nargs,
                loc,
                target,
            } => {
                asm!(self.ops; =>label);
                self.load(Rq::RCX, function);
                let first_arg = callee + 8;
                asm!(self.ops
                    ; mov [r13 + callee], rcx
                    ; mov rdi, r12
                    ; lea rsi, [r13 + first_arg]
                    ; mov edx, nargs as i32
                    ; call QWORD [rcx + ENTRY]
                );
                self.check_exit_to(loc, target);
                asm!(self.ops; jmp =>back);
                return;
            }
            // Before the frame exists: no location to record (the caller
            // records where the call was).
            Cold::WrongArgs(label) => {
                asm!(self.ops
                    ; =>label
                    ; mov rdi, r12
                    ; mov rsi, r14
                );
                self.call_rust(rt_wrong_args as *const ());
                asm!(self.ops; jmp =>self.ret);
                return;
            }
            Cold::StackOverflow(label) => {
                asm!(self.ops; =>label);
                self.call_helper(rt_stack_overflow as *const (), None);
                asm!(self.ops; jmp =>self.ret);
                return;
            }
        };
        if let Some(loc) = loc {
            asm!(self.ops
                ; mov rdi, r12
                ; mov rsi, r14
                ; mov edx, loc as i32
            );
            self.call_rust(rt_note_location as *const ());
        }
        asm!(self.ops
            ; mov rax, EXIT
            ; jmp =>target
        );
    }

    /// Call `helper(cx)` or `helper(cx, v)`.
    fn call_helper(&mut self, helper: *const (), v: Option<Value>) {
        asm!(self.ops; mov rdi, r12);
        if let Some(v) = v {
            self.load(Rq::RSI, v);
        }
        self.call_rust(helper);
    }

    /// Call `f`, its arguments already in registers.
    fn call_rust(&mut self, f: *const ()) {
        let f = address(f);
        asm!(self.ops
            ; mov rax, QWORD f
            ; call rax
        );
    }

    fn constant(&mut self, v: Value) {
        if v.is_nil() {
            asm!(self.ops; xor eax, eax);
        } else {
            self.load(Rq::RAX, v);
        }
    }

    /// Put the constant `v` in `reg`.
    fn load(&mut self, reg: Rq, v: Value) {
        self.note_constant(v);
        let bits = v.bits() as i64;
        asm!(self.ops; mov Rq(reg), QWORD bits);
    }

    fn note_constant(&mut self, v: Value) {
        if matches!(v.tag(), Tag::Cons | Tag::Symbol | Tag::Object) && self.seen.insert(v) {
            self.constants.push(v);
        }
    }

    /// Take `n` slots; the displacement of the first from `r13`.
    fn push_slots(&mut self, n: usize) -> i32 {
        let first = self.depth;
        self.depth += n;
        self.max_depth = self.max_depth.max(self.depth);
        8 * first as i32
    }

    fn pop_slots(&mut self, n: usize) {
        self.depth -= n;
    }

    /// Take a slot for variable `id`.
    fn bind_slot(&mut self, id: VarId) -> i32 {
        let slot = self.push_slots(1);
        self.slots[id] = Some(slot);
        slot
    }
}

// ---- Helpers compiled code calls ----

/// Record the location `index` of the running function's code as where
/// the exit under way came from.
unsafe extern "sysv64" fn rt_note_location(cx: *const Ctx, function: Value, index: u32) {
    // SAFETY: compiled code passes its context.
    let cx = unsafe { &*cx };
    let (f, _) = cx.heap.as_function(function).expect("a function");
    let (block, _) = cx.heap.as_code(f.code).expect("compiled");
    if let Some(pos) = block.locations[index as usize] {
        cx.note_location(Location {
            file: block.file.clone(),
            pos,
        });
    }
}

unsafe extern "sysv64" fn rt_void_variable(cx: *const Ctx, symbol: Value) -> Value {
    // SAFETY: compiled code passes its context.
    let cx = unsafe { &*cx };
    let _ = cx.signal_with(cx.syms.void_variable, &[symbol]);
    Value::EXIT
}

unsafe extern "sysv64" fn rt_setting_constant(cx: *const Ctx, symbol: Value) -> Value {
    // SAFETY: compiled code passes its context.
    let cx = unsafe { &*cx };
    let _ = cx.signal_with(cx.syms.setting_constant, &[symbol]);
    Value::EXIT
}

unsafe extern "sysv64" fn rt_wrong_args(cx: *const Ctx, function: Value, nargs: usize) -> Value {
    // SAFETY: compiled code passes its context.
    let cx = unsafe { &*cx };
    let _ = cx.wrong_args(function, nargs);
    Value::EXIT
}

/// The `&rest` list: the arguments from `from` on.
///
/// # Safety
/// `args[..nargs]` are the arguments, in the caller's Lisp stack slots
/// (so they stay rooted while the list is made).
unsafe extern "sysv64" fn rt_rest(
    cx: *const Ctx,
    args: *const Value,
    nargs: usize,
    from: u32,
) -> Value {
    // SAFETY: the caller's.
    let (cx, args) = unsafe { (&*cx, std::slice::from_raw_parts(args, nargs)) };
    cx.heap.list(args.get(from as usize..).unwrap_or(&[]))
}

/// A box holding `v`.
unsafe extern "sysv64" fn rt_box(cx: *const Ctx, v: Value) -> Value {
    // SAFETY: compiled code passes its context.
    let cx = unsafe { &*cx };
    cx.heap.cons(v, Value::NIL)
}

/// A closure: a copy of `template` with `captured[..n]` appended.
///
/// # Safety
/// `template` is a function the running code keeps alive; `captured` is
/// `n` slots of the Lisp stack.
unsafe extern "sysv64" fn rt_make_closure(
    cx: *const Ctx,
    template: Value,
    captured: *const Value,
    n: usize,
) -> Value {
    // SAFETY: the caller's.
    let (cx, captured) = unsafe { (&*cx, std::slice::from_raw_parts(captured, n)) };
    let (t, _) = cx.heap.as_function(template).expect("a template");
    let arity = (t.min_args, t.max_args);
    let f = Function::new(n, t.entry, t.code, t.name.get(), arity, None);
    cx.heap.function(f, captured)
}

unsafe extern "sysv64" fn rt_quit(cx: *const Ctx) -> Value {
    // SAFETY: compiled code passes its context.
    let cx = unsafe { &*cx };
    let _ = cx.quit();
    Value::EXIT
}

/// Whether a `condition-case` handler for `conditions` handles the exit
/// under way.
unsafe extern "sysv64" fn rt_handles(cx: *const Ctx, conditions: Value) -> bool {
    // SAFETY: compiled code passes its context.
    unsafe { &*cx }.handles(conditions)
}

unsafe extern "sysv64" fn rt_take_condition(cx: *const Ctx) -> Value {
    // SAFETY: compiled code passes its context.
    unsafe { &*cx }.take_condition()
}

/// Save the exit under way in `out[..3]`.
///
/// # Safety
/// `out` is three slots of the running frame.
unsafe extern "sysv64" fn rt_save_exit(cx: *const Ctx, out: *mut [Value; 3]) {
    // SAFETY: the caller's; the slots are written after `save_exit` has
    // done its allocating.
    unsafe { *out = (*cx).save_exit() };
}

/// # Safety
/// `saved` is three slots `rt_save_exit` filled.
unsafe extern "sysv64" fn rt_restore_exit(cx: *const Ctx, saved: *const [Value; 3]) {
    // SAFETY: the caller's.
    unsafe { (*cx).restore_exit(&*saved) };
}

unsafe extern "sysv64" fn rt_push_catch(cx: *const Ctx, tag: Value) {
    // SAFETY: compiled code passes its context.
    unsafe { &*cx }.push_catch(tag);
}

unsafe extern "sysv64" fn rt_end_catch(cx: *const Ctx, value: Value) -> Value {
    // SAFETY: compiled code passes its context.
    unsafe { &*cx }.end_catch(value)
}

unsafe extern "sysv64" fn rt_stack_overflow(cx: *const Ctx) -> Value {
    // SAFETY: compiled code passes its context.
    let cx = unsafe { &*cx };
    let _ = cx.signal(cx.syms.excessive_lisp_nesting, Value::NIL);
    Value::EXIT
}
