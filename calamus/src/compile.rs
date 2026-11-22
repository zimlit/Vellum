//! The compiler's front end: a form to an [`Expr`] tree, with special
//! forms recognized, `cond` turned into `if`, and every variable resolved
//! to a lexical binding or a global. `jit.rs` turns the tree into machine
//! code.
//!
//! Each top-level form becomes a function of no arguments, which the
//! runtime calls once.
//!
//! # Closures
//!
//! A `lambda` inside the form is a nested [`Lambda`] in the tree. Every
//! variable of the whole form gets an entry in one table ([`Var`]), which
//! records which function binds it, whether a nested function uses it
//! (*captured*) and whether anything assigns it (*mutated*). A function
//! that uses an enclosing function's variable lists it in its
//! [`Lambda::captures`], and so does every function in between, which
//! must pass it on. The back end copies a captured variable into each
//! closure, unless it's also mutated: then the variable lives in a box
//! that the closures share. Both facts are only known once the whole
//! form is compiled, which is why the tree comes first.
//!
//! The tree refers to parts of the form (constants, symbols), which stay
//! alive because the caller keeps the form rooted while compiling.
//!
//! # Dynamic variables
//!
//! Every symbol's value cell is a global variable. Binding a symbol (with
//! `let`, as a parameter, as `condition-case`'s variable) normally makes
//! a new lexical variable of that name, which the global doesn't see.
//! But a symbol declared with `defvar` or `defconst` is a dynamic
//! variable ("special", in Emacs's and Common Lisp's word): binding it
//! changes the value cell itself for as long as the binding form runs,
//! so every function called from inside sees the new value, and the old
//! one is put back afterwards however the form ends.
//!
//! The compiler marks the symbol special when it compiles the `defvar`,
//! before it runs, so code after it in the same top-level form already
//! binds it dynamically. As in Emacs, there's no way to make a symbol not
//! special again. (Emacs's `(defvar x)` with no value makes `x` special
//! only in the file or function it's in; here it's special everywhere.)
//!
//! A dynamic binding is two steps in the tree: a hidden lexical variable
//! takes the new value, as for any binding, then [`Expr::Dynamic`] swaps
//! it into the value cell for the body. So `let` computes every value
//! before it binds anything, and `let*` binds each dynamic variable as
//! soon as its value is known, with no new machinery for either.

use std::collections::HashMap;
use std::rc::Rc;

use crate::heap::{Heap, Root, Type};
use crate::jit;
use crate::object::MANY;
use crate::print::prin1;
use crate::reader::Pos;
use crate::runtime::{Ctx, Exit, Location};
use crate::value::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Special {
    Quote,
    Function,
    If,
    Progn,
    Let,
    LetStar,
    Setq,
    While,
    And,
    Or,
    Cond,
    Prog1,
    /// A macro in Emacs, `(function (lambda ...))`; special here until
    /// there are macros.
    Lambda,
    ConditionCase,
    UnwindProtect,
    Catch,
    Defvar,
    Defconst,
}

/// The special forms, by their symbols.
pub(crate) fn special_forms(heap: &Heap) -> HashMap<Value, Special> {
    [
        ("quote", Special::Quote),
        ("function", Special::Function),
        ("if", Special::If),
        ("progn", Special::Progn),
        ("let", Special::Let),
        ("let*", Special::LetStar),
        ("setq", Special::Setq),
        ("while", Special::While),
        ("and", Special::And),
        ("or", Special::Or),
        ("cond", Special::Cond),
        ("prog1", Special::Prog1),
        ("lambda", Special::Lambda),
        ("condition-case", Special::ConditionCase),
        ("unwind-protect", Special::UnwindProtect),
        ("catch", Special::Catch),
        ("defvar", Special::Defvar),
        ("defconst", Special::Defconst),
    ]
    .into_iter()
    .map(|(name, form)| (heap.intern(name), form))
    .collect()
}

/// A primitive compiled inline (open-coded), as Emacs's byte compiler
/// does: a fast path in the caller's code for the common case (fixnums,
/// conses), a call of the primitive for the rest. As in Emacs, compiled
/// code keeps the original primitive if the symbol is given another
/// function.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Inline {
    Car,
    Cdr,
    Cons,
    Eq,
    /// `null` and `not`.
    Null,
    Add,
    /// Subtraction, or with one argument negation.
    Sub,
    Add1,
    Sub1,
    Lt,
    Gt,
    Le,
    Ge,
    NumEq,
}

/// The open-coded primitives, by name.
pub(crate) const INLINE: &[(&str, Inline)] = &[
    ("car", Inline::Car),
    ("cdr", Inline::Cdr),
    ("cons", Inline::Cons),
    ("eq", Inline::Eq),
    ("null", Inline::Null),
    ("not", Inline::Null),
    ("+", Inline::Add),
    ("-", Inline::Sub),
    ("1+", Inline::Add1),
    ("1-", Inline::Sub1),
    ("<", Inline::Lt),
    (">", Inline::Gt),
    ("<=", Inline::Le),
    (">=", Inline::Ge),
    ("=", Inline::NumEq),
];

impl Inline {
    /// Whether a call with `n` arguments is open-coded; other calls are
    /// ordinary ones (which also report a wrong number of arguments).
    fn takes(self, n: usize) -> bool {
        match self {
            Inline::Car | Inline::Cdr | Inline::Null | Inline::Add1 | Inline::Sub1 => n == 1,
            Inline::Sub => n == 1 || n == 2,
            _ => n == 2,
        }
    }
}

/// A lexical variable, by its index in the table of [`Var`]s.
pub(crate) type VarId = usize;

/// A lexical variable.
pub(crate) struct Var {
    /// How deeply the function that binds it is nested (0: the top-level
    /// form).
    owner: usize,
    /// Used by a function nested in its owner.
    captured: bool,
    /// Assigned with `setq` somewhere.
    mutated: bool,
}

impl Var {
    /// Whether it lives in a box. A captured variable that's assigned
    /// can't be copied into closures: its owner and every closure must
    /// see the same value.
    pub(crate) fn boxed(&self) -> bool {
        self.captured && self.mutated
    }
}

/// A source location, by its index in [`Lambda::locations`].
pub(crate) type LocId = u32;

pub(crate) enum Expr {
    Const(Value),
    Local(VarId),
    /// A symbol's value cell; void is an error.
    Global {
        symbol: Value,
        loc: LocId,
    },
    SetLocal(VarId, Box<Expr>),
    SetGlobal {
        symbol: Value,
        value: Box<Expr>,
        loc: LocId,
    },
    If(Box<Expr>, Box<Expr>, Box<Expr>),
    Progn(Vec<Expr>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    /// The location is for an interrupt at the end of an iteration.
    While(Box<Expr>, Vec<Expr>, LocId),
    Prog1(Box<Expr>, Vec<Expr>),
    /// Bind the variables in order, each to its expression's value, then
    /// evaluate the body. (`let` and `let*` differ only in scope, which
    /// is settled by now.)
    Let(Vec<(VarId, Expr)>, Vec<Expr>),
    /// Bind each dynamic variable to the value of its hidden lexical
    /// variable (bound in this function), which then holds the outer
    /// value until the body ends and it's put back.
    Dynamic(Vec<(Value, VarId)>, Vec<Expr>),
    /// `(defvar SYMBOL VALUE)`: set the symbol to the value if it's void
    /// (the value isn't evaluated otherwise); the symbol.
    Defvar {
        symbol: Value,
        value: Box<Expr>,
    },
    Call {
        function: Callee,
        args: Vec<Expr>,
        loc: LocId,
    },
    /// An open-coded primitive, with `function` the primitive.
    Inline {
        op: Inline,
        function: Value,
        args: Vec<Expr>,
        loc: LocId,
    },
    /// A closure over the current values of the variables it captures.
    Closure(Box<Lambda>),
    /// `(condition-case VAR BODY HANDLERS...)`: `body`'s value, or if it
    /// signals, the first handler for the condition's value, with `var`
    /// bound to the condition. `success`, if any, runs with `var` bound
    /// to `body`'s value when it doesn't signal.
    ConditionCase {
        var: Option<VarId>,
        body: Box<Expr>,
        handlers: Vec<Handler>,
        success: Option<Vec<Expr>>,
    },
    /// `(unwind-protect BODY CLEANUP...)`: the cleanup runs however
    /// `body` ends.
    UnwindProtect(Box<Expr>, Vec<Expr>),
    /// `(catch TAG BODY...)`.
    Catch(Box<Expr>, Vec<Expr>),
}

/// A `condition-case` handler.
pub(crate) struct Handler {
    /// A condition, a list of them, or `t` for any (part of the form).
    pub(crate) conditions: Value,
    pub(crate) body: Vec<Expr>,
}

/// What a call calls.
pub(crate) enum Callee {
    /// The function in a symbol's function cell.
    Named(Value),
    /// An expression's value: `(funcall F ...)`, `((lambda ...) ...)`.
    Computed(Box<Expr>),
}

/// A function to compile.
pub(crate) struct Lambda {
    /// The required, then the `&optional` parameters.
    pub(crate) params: Vec<VarId>,
    /// The `&rest` parameter.
    pub(crate) rest: Option<VarId>,
    pub(crate) min_args: u32,
    /// [`MANY`] with `&rest`.
    pub(crate) max_args: u32,
    /// Enclosing functions' variables it uses, in the order of the
    /// closure's captured values.
    pub(crate) captures: Vec<VarId>,
    pub(crate) body: Vec<Expr>,
    /// The position of each `LocId`, if known.
    pub(crate) locations: Vec<Option<Pos>>,
    pub(crate) file: Option<Rc<str>>,
}

/// Compile `form` into a function of no arguments. `positions` gives the
/// source position of a cons in `form`, if known.
pub(crate) fn compile<'c>(
    cx: &'c Ctx,
    form: Value,
    positions: &dyn Fn(Value) -> Option<Pos>,
    file: Option<Rc<str>>,
) -> Result<Root<'c>, Exit> {
    let mut c = Compiler {
        cx,
        positions,
        file: file.clone(),
        pos: positions(form),
        scope: Vec::new(),
        vars: Vec::new(),
        functions: vec![Function::default()],
    };
    let body = c.expr(form)?;
    let top = c.functions.pop().unwrap();
    let lambda = Lambda {
        params: Vec::new(),
        rest: None,
        min_args: 0,
        max_args: 0,
        captures: top.captures,
        body: vec![body],
        locations: top.locations,
        file,
    };
    Ok(jit::assemble(cx, &c.vars, &lambda))
}

struct Compiler<'a> {
    cx: &'a Ctx,
    positions: &'a dyn Fn(Value) -> Option<Pos>,
    file: Option<Rc<str>>,
    /// The position of the innermost form being compiled that has one.
    pos: Option<Pos>,
    /// The variables in scope, innermost last: lexical ones, and dynamic
    /// ones (`None`), which hide lexical ones of the same name.
    scope: Vec<(Value, Option<VarId>)>,
    /// Every variable bound so far.
    vars: Vec<Var>,
    /// The functions being compiled, the top-level form first.
    functions: Vec<Function>,
}

/// What the compiler gathers about a function while compiling its body.
#[derive(Default)]
struct Function {
    captures: Vec<VarId>,
    locations: Vec<Option<Pos>>,
}

impl Compiler<'_> {
    fn expr(&mut self, form: Value) -> Result<Expr, Exit> {
        let heap = &self.cx.heap;
        match heap.type_of(form) {
            Type::Symbol => Ok(self.variable(form)),
            Type::Cons => {
                let outer = self.pos;
                if let Some(pos) = (self.positions)(form) {
                    self.pos = Some(pos);
                }
                let expr = self.list(form);
                self.pos = outer;
                expr
            }
            // Everything else evaluates to itself.
            _ => Ok(Expr::Const(form)),
        }
    }

    fn variable(&mut self, symbol: Value) -> Expr {
        if let Some(id) = self.lexical(symbol) {
            return Expr::Local(id);
        }
        // nil, t and keywords are constants whose value is themselves.
        let sym = self.cx.heap.as_symbol(symbol).unwrap();
        if sym.is_constant() && sym.value() == Some(symbol) {
            return Expr::Const(symbol);
        }
        Expr::Global {
            symbol,
            loc: self.loc(),
        }
    }

    /// The lexical variable `symbol` names here, if any. One bound by an
    /// enclosing function is captured by each function from there to
    /// here.
    fn lexical(&mut self, symbol: Value) -> Option<VarId> {
        let &(_, id) = self.scope.iter().rev().find(|&&(name, _)| name == symbol)?;
        let id = id?;
        let owner = self.vars[id].owner;
        if owner + 1 < self.functions.len() {
            self.vars[id].captured = true;
            for f in &mut self.functions[owner + 1..] {
                if !f.captures.contains(&id) {
                    f.captures.push(id);
                }
            }
        }
        Some(id)
    }

    /// A new variable to bind `name` to; [`Compiler::enter`] puts it in
    /// scope.
    fn bind(&mut self, name: Value) -> Result<VarId, Exit> {
        self.check_bindable(name)?;
        let id = self.vars.len();
        self.vars.push(Var {
            owner: self.functions.len() - 1,
            captured: false,
            mutated: false,
        });
        Ok(id)
    }

    /// Put `name`, bound to the variable `id`, in scope. If `name` is
    /// special, `id` is a hidden variable holding the value, and
    /// `(name, id)` goes in `dynamic`, for an [`Expr::Dynamic`] around
    /// the scope's body.
    fn enter(&mut self, name: Value, id: VarId, dynamic: &mut Vec<(Value, VarId)>) {
        let sym = self.cx.heap.as_symbol(name).expect("bindable");
        if sym.is_special() {
            self.scope.push((name, None));
            dynamic.push((name, id));
        } else {
            self.scope.push((name, Some(id)));
        }
    }

    /// `body` with the dynamic variables in `dynamic` bound around it.
    fn dynamic(dynamic: Vec<(Value, VarId)>, body: Vec<Expr>) -> Vec<Expr> {
        if dynamic.is_empty() {
            body
        } else {
            vec![Expr::Dynamic(dynamic, body)]
        }
    }

    fn list(&mut self, form: Value) -> Result<Expr, Exit> {
        let heap = &self.cx.heap;
        let head = heap.as_cons(form).unwrap().car();
        let args = self.elements(form)?.split_off(1);
        if let Some(&special) = self.cx.special_forms.get(&head) {
            return self.special(special, head, &args);
        }
        if head == self.cx.syms.funcall && !args.is_empty() {
            // Open-coded, as Emacs's byte compiler does: a direct call,
            // not one through the `funcall` primitive.
            let function = self.expr(args[0])?;
            return self.call(Callee::Computed(Box::new(function)), &args[1..]);
        }
        if let Some(&(op, slot)) = self.cx.inline.get(&head)
            && op.takes(args.len())
        {
            let loc = self.loc();
            return Ok(Expr::Inline {
                op,
                function: heap.slot(slot),
                args: self.exprs(&args)?,
                loc,
            });
        }
        if heap.as_symbol(head).is_some() {
            return self.call(Callee::Named(head), &args);
        }
        if self.is_lambda(head) {
            let function = self.expr(head)?;
            return self.call(Callee::Computed(Box::new(function)), &args);
        }
        Err(self.fail(self.cx.syms.invalid_function, &[head]))
    }

    fn call(&mut self, function: Callee, args: &[Value]) -> Result<Expr, Exit> {
        let loc = self.loc();
        Ok(Expr::Call {
            function,
            args: self.exprs(args)?,
            loc,
        })
    }

    /// Whether `form` is `(lambda ...)`.
    fn is_lambda(&self, form: Value) -> bool {
        let cons = self.cx.heap.as_cons(form);
        cons.is_some_and(|c| c.car() == self.cx.syms.lambda)
    }

    fn special(&mut self, special: Special, name: Value, args: &[Value]) -> Result<Expr, Exit> {
        let n = args.len();
        let (min, max) = match special {
            Special::Quote | Special::Function => (1, Some(1)),
            Special::If | Special::ConditionCase => (2, None),
            Special::Defvar => (1, Some(3)),
            Special::Defconst => (2, Some(3)),
            Special::Let
            | Special::LetStar
            | Special::While
            | Special::Prog1
            | Special::Lambda
            | Special::UnwindProtect
            | Special::Catch => (1, None),
            _ => (0, None),
        };
        if n < min || max.is_some_and(|max| n > max) {
            return Err(self.wrong_args(name, n));
        }
        Ok(match special {
            Special::Quote => Expr::Const(args[0]),
            // `#'(lambda ...)` is a closure; anything else is quoted.
            Special::Function if self.is_lambda(args[0]) => self.expr(args[0])?,
            Special::Function => Expr::Const(args[0]),
            Special::Lambda => self.lambda(args)?,
            Special::If => Expr::If(
                Box::new(self.expr(args[0])?),
                Box::new(self.expr(args[1])?),
                Box::new(Expr::Progn(self.exprs(&args[2..])?)),
            ),
            Special::Progn => Expr::Progn(self.exprs(args)?),
            Special::Let => self.let_form(args, false)?,
            Special::LetStar => self.let_form(args, true)?,
            Special::Setq => self.setq(name, args)?,
            Special::While => {
                let loc = self.loc();
                Expr::While(Box::new(self.expr(args[0])?), self.exprs(&args[1..])?, loc)
            }
            Special::And => Expr::And(self.exprs(args)?),
            Special::Or => Expr::Or(self.exprs(args)?),
            Special::Cond => self.cond(args)?,
            Special::Prog1 => Expr::Prog1(Box::new(self.expr(args[0])?), self.exprs(&args[1..])?),
            Special::ConditionCase => self.condition_case(args)?,
            Special::UnwindProtect => {
                Expr::UnwindProtect(Box::new(self.expr(args[0])?), self.exprs(&args[1..])?)
            }
            Special::Catch => Expr::Catch(Box::new(self.expr(args[0])?), self.exprs(&args[1..])?),
            Special::Defvar | Special::Defconst => self.defvar(special, args)?,
        })
    }

    /// `(defvar SYMBOL [VALUE [DOC]])` and `(defconst SYMBOL VALUE [DOC])`:
    /// make `SYMBOL` special (now, as it's compiled) and give it the
    /// value: `defconst` always, `defvar` only if it's void. Both give
    /// `SYMBOL`. As in Emacs, a `defconst` can still be set; it only
    /// documents that it shouldn't be. `DOC` is ignored.
    fn defvar(&mut self, special: Special, args: &[Value]) -> Result<Expr, Exit> {
        let symbol = args[0];
        self.check_bindable(symbol)?;
        self.cx.heap.as_symbol(symbol).unwrap().set_special(true);
        let Some(&value) = args.get(1) else {
            return Ok(Expr::Const(symbol));
        };
        let value = Box::new(self.expr(value)?);
        Ok(match special {
            Special::Defconst => Expr::Progn(vec![
                Expr::SetGlobal {
                    symbol,
                    value,
                    loc: self.loc(),
                },
                Expr::Const(symbol),
            ]),
            _ => Expr::Defvar { symbol, value },
        })
    }

    /// `(condition-case VAR BODY HANDLERS...)`: each handler is
    /// `(CONDITIONS BODY...)`, or `(:success BODY...)`. `VAR` (unless
    /// `nil`) is in scope in the handlers, not in `BODY`.
    fn condition_case(&mut self, args: &[Value]) -> Result<Expr, Exit> {
        let body = Box::new(self.expr(args[1])?);
        let outer = self.scope.len();
        let mut dynamic = Vec::new();
        let var = if args[0].is_nil() {
            None
        } else {
            let id = self.bind(args[0])?;
            self.enter(args[0], id, &mut dynamic);
            Some(id)
        };
        let handlers = self.handlers(&args[2..], &dynamic);
        self.scope.truncate(outer);
        let (handlers, success) = handlers?;
        Ok(Expr::ConditionCase {
            var,
            body,
            handlers,
            success,
        })
    }

    /// `condition-case`'s handlers, and its `:success` body if it has one,
    /// each body with `dynamic` (a dynamic `VAR`, if that's what it is)
    /// bound around it.
    fn handlers(
        &mut self,
        forms: &[Value],
        dynamic: &[(Value, VarId)],
    ) -> Result<(Vec<Handler>, Option<Vec<Expr>>), Exit> {
        let mut handlers = Vec::new();
        let mut success = None;
        for &form in forms {
            if self.cx.heap.as_cons(form).is_none() {
                let message = format!("Invalid condition handler: {}", prin1(&self.cx.heap, form));
                return Err(self.fail_message(&message));
            }
            let parts = self.elements(form)?;
            let body = Self::dynamic(dynamic.to_vec(), self.exprs(&parts[1..])?);
            if parts[0] == self.cx.syms.success {
                success = Some(body);
            } else {
                handlers.push(Handler {
                    conditions: parts[0],
                    body,
                });
            }
        }
        Ok((handlers, success))
    }

    fn exprs(&mut self, forms: &[Value]) -> Result<Vec<Expr>, Exit> {
        forms.iter().map(|&f| self.expr(f)).collect()
    }

    /// `(let BINDINGS BODY...)`: each binding is `VAR`, `(VAR)` or
    /// `(VAR VALUE)`. With `sequential` (`let*`), each value sees the
    /// variables bound before it.
    fn let_form(&mut self, args: &[Value], sequential: bool) -> Result<Expr, Exit> {
        let outer = self.scope.len();
        let form = self.let_scoped(args, sequential);
        self.scope.truncate(outer);
        form
    }

    /// [`Compiler::let_form`], leaving its variables in scope.
    ///
    /// The bindings come in groups: an [`Expr::Let`] binds each group's
    /// variables, then an [`Expr::Dynamic`] inside it the dynamic ones
    /// among them, around the next group. `let` has one group, so every
    /// value is known before any dynamic variable is bound; `let*` starts
    /// a new group after each dynamic variable, so the values after it
    /// see it bound.
    fn let_scoped(&mut self, args: &[Value], sequential: bool) -> Result<Expr, Exit> {
        let mut groups = vec![(Vec::new(), Vec::new())];
        let mut names = Vec::new();
        for binding in self.elements(args[0])? {
            let (name, value) = self.let_binding(binding)?;
            let id = self.bind(name)?;
            if groups
                .last()
                .is_some_and(|(_, dynamic)| !dynamic.is_empty())
            {
                groups.push((Vec::new(), Vec::new()));
            }
            let (bindings, dynamic) = groups.last_mut().unwrap();
            bindings.push((id, value));
            if sequential {
                self.enter(name, id, dynamic);
            } else {
                names.push((name, id));
            }
        }
        let dynamic = &mut groups.last_mut().unwrap().1;
        for (name, id) in names {
            self.enter(name, id, dynamic);
        }
        let mut body = self.exprs(&args[1..])?;
        for (bindings, dynamic) in groups.into_iter().rev() {
            body = vec![Expr::Let(bindings, Self::dynamic(dynamic, body))];
        }
        Ok(body.pop().expect("a group"))
    }

    /// A binding of `let`: its variable and its value.
    fn let_binding(&mut self, binding: Value) -> Result<(Value, Expr), Exit> {
        if self.cx.heap.as_cons(binding).is_none() {
            return Ok((binding, Expr::Const(Value::NIL)));
        }
        match self.elements(binding)?[..] {
            [name] => Ok((name, Expr::Const(Value::NIL))),
            [name, value] => Ok((name, self.expr(value)?)),
            _ => Err(self.fail_message("`let' bindings can have only one value-form")),
        }
    }

    /// `(lambda ARGS BODY...)`: a closure.
    fn lambda(&mut self, args: &[Value]) -> Result<Expr, Exit> {
        let outer = self.scope.len();
        self.functions.push(Function::default());
        let mut dynamic = Vec::new();
        let parts = self
            .arglist(args[0], &mut dynamic)
            .and_then(|(params, rest, min)| Ok((params, rest, min, self.exprs(&args[1..])?)));
        self.scope.truncate(outer);
        let function = self.functions.pop().unwrap();
        let (params, rest, min_args, body) = parts?;
        let max_args = if rest.is_some() {
            MANY
        } else {
            params.len() as u32
        };
        Ok(Expr::Closure(Box::new(Lambda {
            params,
            rest,
            min_args,
            max_args,
            captures: function.captures,
            body: Self::dynamic(dynamic, body),
            locations: function.locations,
            file: self.file.clone(),
        })))
    }

    /// Bind the parameters in `list`, `(A B &optional C &rest D)`: the
    /// required and optional ones, the rest one, how many are required.
    /// Dynamic ones go in `dynamic`, to be bound around the body.
    fn arglist(
        &mut self,
        list: Value,
        dynamic: &mut Vec<(Value, VarId)>,
    ) -> Result<(Vec<VarId>, Option<VarId>, u32), Exit> {
        let (optional, rest) = (self.cx.syms.and_optional, self.cx.syms.and_rest);
        let names = self.elements(list)?;
        let mut params = Vec::new();
        let mut rest_param = None;
        let mut required = None;
        let mut names = names.into_iter();
        while let Some(name) = names.next() {
            if name == rest {
                // One name, and nothing after it.
                match (names.next(), names.next()) {
                    (Some(name), None) if name != optional && name != rest => {
                        rest_param = Some(self.param(name, dynamic)?);
                    }
                    _ => return Err(self.malformed_arglist(list)),
                }
            } else if name == optional {
                if required.is_some() {
                    return Err(self.malformed_arglist(list));
                }
                required = Some(params.len());
            } else {
                params.push(self.param(name, dynamic)?);
            }
        }
        let min = required.unwrap_or(params.len()) as u32;
        Ok((params, rest_param, min))
    }

    fn param(&mut self, name: Value, dynamic: &mut Vec<(Value, VarId)>) -> Result<VarId, Exit> {
        let id = self.bind(name)?;
        self.enter(name, id, dynamic);
        Ok(id)
    }

    fn malformed_arglist(&self, list: Value) -> Exit {
        self.fail_message(&format!(
            "Malformed arglist: {}",
            prin1(&self.cx.heap, list)
        ))
    }

    /// Whether `name` can be bound as a variable.
    fn check_bindable(&self, name: Value) -> Result<(), Exit> {
        let Some(sym) = self.cx.heap.as_symbol(name) else {
            return Err(self.fail(
                self.cx.syms.wrong_type_argument,
                &[self.cx.syms.symbolp, name],
            ));
        };
        if sym.is_constant() {
            return Err(self.fail(self.cx.syms.setting_constant, &[name]));
        }
        Ok(())
    }

    /// `(setq VAR VALUE VAR VALUE ...)`: the last value.
    fn setq(&mut self, name: Value, args: &[Value]) -> Result<Expr, Exit> {
        if !args.len().is_multiple_of(2) {
            return Err(self.wrong_args(name, args.len()));
        }
        let mut sets = Vec::new();
        for pair in args.chunks(2) {
            let (var, value) = (pair[0], pair[1]);
            if self.cx.heap.as_symbol(var).is_none() {
                return Err(self.fail(
                    self.cx.syms.wrong_type_argument,
                    &[self.cx.syms.symbolp, var],
                ));
            }
            let value = Box::new(self.expr(value)?);
            sets.push(match self.variable(var) {
                Expr::Local(id) => {
                    self.vars[id].mutated = true;
                    Expr::SetLocal(id, value)
                }
                // A constant comes back as `Const`; setting one is an
                // error at run time, as in Emacs.
                _ => Expr::SetGlobal {
                    symbol: var,
                    value,
                    loc: self.loc(),
                },
            });
        }
        Ok(Expr::Progn(sets))
    }

    /// `(cond (TEST BODY...) ...)` as nested `if`s. A clause with no body
    /// gives the test's value: `(or TEST rest)`.
    fn cond(&mut self, clauses: &[Value]) -> Result<Expr, Exit> {
        let mut expr = Expr::Const(Value::NIL);
        for &clause in clauses.iter().rev() {
            if self.cx.heap.as_cons(clause).is_none() {
                return Err(self.fail(
                    self.cx.syms.wrong_type_argument,
                    &[self.cx.syms.listp, clause],
                ));
            }
            let forms = self.elements(clause)?;
            let test = self.expr(forms[0])?;
            expr = if forms.len() == 1 {
                Expr::Or(vec![test, expr])
            } else {
                Expr::If(
                    Box::new(test),
                    Box::new(Expr::Progn(self.exprs(&forms[1..])?)),
                    Box::new(expr),
                )
            };
        }
        Ok(expr)
    }

    /// The elements of the proper list `list`.
    fn elements(&self, list: Value) -> Result<Vec<Value>, Exit> {
        let heap = &self.cx.heap;
        let mut out = Vec::new();
        let mut tail = list;
        while let Some(cons) = heap.as_cons(tail) {
            out.push(cons.car());
            tail = cons.cdr();
        }
        if !tail.is_nil() {
            return Err(self.fail(
                self.cx.syms.wrong_type_argument,
                &[self.cx.syms.listp, list],
            ));
        }
        Ok(out)
    }

    /// A location for the code being compiled now.
    fn loc(&mut self) -> LocId {
        let locations = &mut self.functions.last_mut().unwrap().locations;
        if locations.last() != Some(&self.pos) {
            locations.push(self.pos);
        }
        (locations.len() - 1) as LocId
    }

    /// Signal `symbol` with `data` at the current form.
    fn fail(&self, symbol: Value, data: &[Value]) -> Exit {
        let exit = self.cx.signal_with(symbol, data);
        if let Some(pos) = self.pos {
            self.cx.note_location(Location {
                file: self.file.clone(),
                pos,
            });
        }
        exit
    }

    fn fail_message(&self, message: &str) -> Exit {
        let message = self.cx.heap.string(message);
        self.fail(self.cx.syms.error, &[message])
    }

    fn wrong_args(&self, name: Value, n: usize) -> Exit {
        let n = Value::fixnum(n as i64).unwrap();
        self.fail(self.cx.syms.wrong_number_of_arguments, &[name, n])
    }
}
