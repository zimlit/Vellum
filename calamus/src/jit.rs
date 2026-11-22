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
//!         r13 = Lisp stack pointer; take the frame (stack overflow is an
//!         error); zero it
//!         body                             ; value in rax
//! ret:    give the frame back, pop, ret    ; rax: the value, or EXIT
//! cold:   the paths that end in an error, out of the way
//! ```
//!
//! After every call the result is compared with [`Value::EXIT`]; if it's
//! an exit, a cold path records the call's source location (if no inner
//! frame did) and jumps to `ret` with `rax` still `EXIT`.

use std::collections::HashSet;
use std::mem::offset_of;
use std::rc::Rc;

use dynasmrt::x64::{Assembler, Rq};
use dynasmrt::{AssemblyOffset, DynamicLabel, DynasmApi, DynasmLabelApi, ExecutableBuffer, dynasm};

use crate::compile::{Expr, Lambda, LocId};
use crate::heap::Root;
use crate::object::{
    CONSTANT, FUNCTION_ENTRY, Function, ObjType, SYMBOL_FLAGS, SYMBOL_FUNCTION, SYMBOL_VALUE,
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

const FUNCTION_TYPE: i8 = ObjType::Function as i8;
const CONSTANT_FLAG: i8 = CONSTANT as i8;

const EXIT: i32 = Value::EXIT.bits() as i32;
const UNBOUND: i32 = Value::UNBOUND.bits() as i32;

/// Compile `lambda` to a function object.
pub(crate) fn assemble<'c>(cx: &'c Ctx, lambda: &Lambda) -> Root<'c> {
    let mut ops = Assembler::new().expect("mapping memory for code");
    let ret = ops.new_dynamic_label();
    let mut e = Emitter {
        ops,
        constants: Vec::new(),
        seen: HashSet::new(),
        slots: vec![None; lambda.vars],
        depth: 0,
        max_depth: 0,
        cold: Vec::new(),
        ret,
    };
    let entry = e.function(&lambda.body);
    let constants = e.constants;
    let buffer = e.ops.finalize().expect("no executors");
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
    let function = Function::new(0, entry, code.get(), Value::NIL, (0, 0), None);
    heap.root(heap.function(function, &[]))
}

/// A path that ends in an error, compiled after the function's body.
enum Cold {
    /// A call returned `EXIT`.
    Exit(DynamicLabel, LocId),
    VoidVariable(DynamicLabel, Value, LocId),
    SettingConstant(DynamicLabel, Value, LocId),
    /// No room on the Lisp stack for the frame.
    StackOverflow(DynamicLabel),
}

struct Emitter {
    ops: Assembler,
    /// Heap objects the code embeds the addresses of; the code object
    /// keeps them alive.
    constants: Vec<Value>,
    seen: HashSet<Value>,
    /// Each variable's slot (as its displacement from `r13`), once bound.
    slots: Vec<Option<i32>>,
    /// Slots in use, and the most ever in use: the frame size.
    depth: usize,
    max_depth: usize,
    cold: Vec<Cold>,
    ret: DynamicLabel,
}

impl Emitter {
    /// The whole function; returns its entry.
    fn function(&mut self, body: &Expr) -> AssemblyOffset {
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

        self.expr(body);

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

    fn expr(&mut self, expr: &Expr) {
        match expr {
            Expr::Const(v) => self.constant(*v),
            Expr::Local(id) => {
                let slot = self.slot_of(*id);
                asm!(self.ops; mov rax, [r13 + slot]);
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
                let slot = self.slot_of(*id);
                asm!(self.ops; mov [r13 + slot], rax);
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
                    let slot = self.push_slots(1);
                    self.slots[*id] = Some(slot);
                    asm!(self.ops; mov [r13 + slot], rax);
                }
                self.body(body);
                self.pop_slots(bindings.len());
            }
            Expr::Call {
                function,
                args,
                loc,
            } => self.call(*function, args, *loc),
        }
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

    /// Call the function in `function`'s function cell with `args`.
    ///
    /// The frame gets a slot for the callee and one per argument, in
    /// order, which become the callee's `args[-1..n]`. If the cell holds
    /// a function object, it's called directly; anything else (void, an
    /// alias) goes through [`runtime::call`], with the symbol in the
    /// callee's slot.
    fn call(&mut self, function: Value, args: &[Expr], loc: LocId) {
        let callee = self.push_slots(1 + args.len());
        let first_arg = callee + 8;
        for (i, arg) in args.iter().enumerate() {
            self.expr(arg);
            let slot = first_arg + 8 * i as i32;
            asm!(self.ops; mov [r13 + slot], rax);
        }
        let nargs = args.len() as i32;
        let (general, done) = (self.ops.new_dynamic_label(), self.ops.new_dynamic_label());
        self.load(Rq::RAX, function);
        if function != Value::NIL && function != Value::T {
            asm!(self.ops
                ; mov rcx, [rax + FUNCTION_CELL]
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
            Cold::StackOverflow(label) => {
                // Before the frame exists: no location to record.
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
        let helper = address(helper);
        asm!(self.ops
            ; mov rax, QWORD helper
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

    fn slot_of(&self, id: usize) -> i32 {
        self.slots[id].expect("bound before use")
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

unsafe extern "sysv64" fn rt_stack_overflow(cx: *const Ctx) -> Value {
    // SAFETY: compiled code passes its context.
    let cx = unsafe { &*cx };
    let _ = cx.signal(cx.syms.excessive_lisp_nesting, Value::NIL);
    Value::EXIT
}
