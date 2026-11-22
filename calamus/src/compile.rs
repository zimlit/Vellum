//! The compiler's front end: a form to an [`Expr`] tree, with special
//! forms recognized, `cond` turned into `if`, and every variable resolved
//! to a lexical binding or a global. `jit.rs` turns the tree into machine
//! code.
//!
//! Each top-level form becomes a function of no arguments, which the
//! runtime calls once.
//!
//! The tree refers to parts of the form (constants, symbols), which stay
//! alive because the caller keeps the form rooted while compiling.

use std::collections::HashMap;
use std::rc::Rc;

use crate::heap::{Heap, Root, Type};
use crate::jit;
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
    ]
    .into_iter()
    .map(|(name, form)| (heap.intern(name), form))
    .collect()
}

/// A lexical variable, by its index in [`Lambda::vars`].
pub(crate) type VarId = usize;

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
    While(Box<Expr>, Vec<Expr>),
    Prog1(Box<Expr>, Vec<Expr>),
    /// Bind the variables in order, each to its expression's value, then
    /// evaluate the body. (`let` and `let*` differ only in scope, which
    /// is settled by now.)
    Let(Vec<(VarId, Expr)>, Vec<Expr>),
    /// Call the function in `function`'s function cell.
    Call {
        function: Value,
        args: Vec<Expr>,
        loc: LocId,
    },
}

/// A function to compile.
pub(crate) struct Lambda {
    /// How many lexical variables it binds.
    pub(crate) vars: usize,
    pub(crate) body: Expr,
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
        vars: 0,
        locations: Vec::new(),
    };
    let body = c.expr(form)?;
    let lambda = Lambda {
        vars: c.vars,
        body,
        locations: c.locations,
        file,
    };
    Ok(jit::assemble(cx, &lambda))
}

struct Compiler<'a> {
    cx: &'a Ctx,
    positions: &'a dyn Fn(Value) -> Option<Pos>,
    file: Option<Rc<str>>,
    /// The position of the innermost form being compiled that has one.
    pos: Option<Pos>,
    /// The lexical variables in scope, innermost last.
    scope: Vec<(Value, VarId)>,
    /// Variables bound so far.
    vars: usize,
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
        if let Some(&(_, id)) = self.scope.iter().rev().find(|&&(name, _)| name == symbol) {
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

    fn list(&mut self, form: Value) -> Result<Expr, Exit> {
        let heap = &self.cx.heap;
        let head = heap.as_cons(form).unwrap().car();
        let args = self.elements(form)?.split_off(1);
        if let Some(&special) = self.cx.special_forms.get(&head) {
            return self.special(special, head, &args);
        }
        if heap.as_symbol(head).is_none() {
            return Err(self.fail(self.cx.syms.invalid_function, &[head]));
        }
        let loc = self.loc();
        let args = args
            .iter()
            .map(|&arg| self.expr(arg))
            .collect::<Result<_, _>>()?;
        Ok(Expr::Call {
            function: head,
            args,
            loc,
        })
    }

    fn special(&mut self, special: Special, name: Value, args: &[Value]) -> Result<Expr, Exit> {
        let n = args.len();
        let (min, max) = match special {
            Special::Quote | Special::Function => (1, Some(1)),
            Special::If => (2, None),
            Special::Let | Special::LetStar | Special::While | Special::Prog1 => (1, None),
            _ => (0, None),
        };
        if n < min || max.is_some_and(|max| n > max) {
            return Err(self.wrong_args(name, n));
        }
        Ok(match special {
            Special::Quote => Expr::Const(args[0]),
            Special::Function => {
                if self.cx.heap.as_symbol(args[0]).is_none() {
                    return Err(self.fail_message("Closures aren't supported yet"));
                }
                Expr::Const(args[0])
            }
            Special::If => Expr::If(
                Box::new(self.expr(args[0])?),
                Box::new(self.expr(args[1])?),
                Box::new(Expr::Progn(self.exprs(&args[2..])?)),
            ),
            Special::Progn => Expr::Progn(self.exprs(args)?),
            Special::Let => self.let_form(args, false)?,
            Special::LetStar => self.let_form(args, true)?,
            Special::Setq => self.setq(name, args)?,
            Special::While => Expr::While(Box::new(self.expr(args[0])?), self.exprs(&args[1..])?),
            Special::And => Expr::And(self.exprs(args)?),
            Special::Or => Expr::Or(self.exprs(args)?),
            Special::Cond => self.cond(args)?,
            Special::Prog1 => Expr::Prog1(Box::new(self.expr(args[0])?), self.exprs(&args[1..])?),
        })
    }

    fn exprs(&mut self, forms: &[Value]) -> Result<Vec<Expr>, Exit> {
        forms.iter().map(|&f| self.expr(f)).collect()
    }

    /// `(let BINDINGS BODY...)`: each binding is `VAR`, `(VAR)` or
    /// `(VAR VALUE)`. With `sequential` (`let*`), each value sees the
    /// variables bound before it.
    fn let_form(&mut self, args: &[Value], sequential: bool) -> Result<Expr, Exit> {
        let outer = self.scope.len();
        let mut bindings = Vec::new();
        let mut names = Vec::new();
        for binding in self.elements(args[0])? {
            let (name, value) = if self.cx.heap.as_cons(binding).is_some() {
                match self.elements(binding)?[..] {
                    [name] => (name, Expr::Const(Value::NIL)),
                    [name, value] => (name, self.expr(value)?),
                    _ => {
                        return Err(
                            self.fail_message("`let' bindings can have only one value-form")
                        );
                    }
                }
            } else {
                (binding, Expr::Const(Value::NIL))
            };
            self.check_bindable(name)?;
            let id = self.vars;
            self.vars += 1;
            if sequential {
                self.scope.push((name, id));
            } else {
                names.push((name, id));
            }
            bindings.push((id, value));
        }
        self.scope.extend(names);
        let body = self.exprs(&args[1..]);
        self.scope.truncate(outer);
        Ok(Expr::Let(bindings, body?))
    }

    /// Whether `name` can be bound as a lexical variable.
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
        if sym.is_special() {
            return Err(self.fail_message("Dynamic binding isn't supported yet"));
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
                Expr::Local(id) => Expr::SetLocal(id, value),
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
        if self.locations.last() != Some(&self.pos) {
            self.locations.push(self.pos);
        }
        (self.locations.len() - 1) as LocId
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
