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
//! frame did) and jumps to `ret` with `rax` still `EXIT`.
//!
//! # Variables
//!
//! A variable the function binds lives in a slot of its frame. One it
//! captured from an enclosing function is in the closure, at `r14`. Either
//! place holds the value, or for a [boxed](Var::boxed) variable a cons
//! whose car is the value.
//!
//! Each `lambda` gets its own code object. The enclosing function's code
//! embeds the lambda's template (a function object with nothing captured)
//! as a constant; making a closure copies it and appends the captured
//! values. A lambda that captures nothing is just its template.

use std::collections::HashSet;
use std::mem::offset_of;
use std::rc::Rc;

use dynasmrt::x64::{Assembler, Rq};
use dynasmrt::{AssemblyOffset, DynamicLabel, DynasmApi, DynasmLabelApi, ExecutableBuffer, dynasm};

use crate::compile::{Callee, Expr, Lambda, LocId, Var, VarId};
use crate::heap::Root;
use crate::object::{
    CONS_CAR, CONSTANT, FUNCTION_CAPTURED, FUNCTION_ENTRY, Function, MANY, ObjType, SYMBOL_FLAGS,
    SYMBOL_FUNCTION, SYMBOL_VALUE,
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
const CAR: i32 = CONS_CAR as i32 - Tag::CONS_BITS;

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

/// A path that ends in an error, compiled after the function's body.
enum Cold {
    /// A call returned `EXIT`.
    Exit(DynamicLabel, LocId),
    VoidVariable(DynamicLabel, Value, LocId),
    SettingConstant(DynamicLabel, Value, LocId),
    /// Called with too few or too many arguments (before the frame
    /// exists, with the number still in `rdx`).
    WrongArgs(DynamicLabel),
    /// No room on the Lisp stack for the frame.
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
        );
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
        for cold in std::mem::take(&mut self.cold) {
            self.cold(cold);
        }

        let slots = self.max_depth as i32;
        let mut patch = self.ops.alter_uncommitted();
        patch.goto(frame_size);
        asm!(patch; mov ecx, DWORD slots);
        entry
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
                self.cold.push(Cold::VoidVariable(void, *symbol, *loc));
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
            Expr::While(test, body) => {
                let (top, end) = (self.ops.new_dynamic_label(), self.ops.new_dynamic_label());
                asm!(self.ops; =>top);
                self.expr(test);
                asm!(self.ops; test rax, rax; jz =>end);
                self.body(body);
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
            Expr::Call {
                function,
                args,
                loc,
            } => self.call(function, args, *loc),
            Expr::Closure(lambda) => self.closure(lambda),
        }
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
        self.cold.push(Cold::SettingConstant(constant, symbol, loc));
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

    /// After a call: on `EXIT`, record `loc` and return.
    fn check_exit(&mut self, loc: LocId) {
        let exit = self.ops.new_dynamic_label();
        asm!(self.ops; cmp rax, EXIT; je =>exit);
        self.cold.push(Cold::Exit(exit, loc));
    }

    /// A cold path: signal its error (unless a call already did), record
    /// the location, return `EXIT`.
    fn cold(&mut self, cold: Cold) {
        let loc = match cold {
            Cold::Exit(label, loc) => {
                asm!(self.ops; =>label);
                loc
            }
            Cold::VoidVariable(label, symbol, loc) => {
                asm!(self.ops; =>label);
                self.call_helper(rt_void_variable as *const (), Some(symbol));
                loc
            }
            Cold::SettingConstant(label, symbol, loc) => {
                asm!(self.ops; =>label);
                self.call_helper(rt_setting_constant as *const (), Some(symbol));
                loc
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
        let note = address(rt_note_location as *const ());
        let loc = loc as i32;
        asm!(self.ops
            ; mov rdi, r12
            ; mov rsi, r14
            ; mov edx, loc
            ; mov rax, QWORD note
            ; call rax
            ; mov rax, EXIT
            ; jmp =>self.ret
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

unsafe extern "sysv64" fn rt_stack_overflow(cx: *const Ctx) -> Value {
    // SAFETY: compiled code passes its context.
    let cx = unsafe { &*cx };
    let _ = cx.signal(cx.syms.excessive_lisp_nesting, Value::NIL);
    Value::EXIT
}
