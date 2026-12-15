//! Where CPython's compiler, not its parser, rejects `yield`, `await`,
//! `return`, `break` and `continue`.
//!
//! ruff parses `x = (yield 1)` or `break` at module level as readily as
//! `ast.parse` does; only `compile()` refuses them. This is the subset of
//! those checks a template can trip: the scope a `yield`, `yield from` or
//! `await` it wrote lands in (annotations and type parameters included), a
//! written `return` outside a function or `break`/`continue` outside a loop,
//! the `return <value>` a written `yield` makes
//! illegal in an `async def` (or the reverse), and an `await` that makes a
//! comprehension asynchronous where no `async def` holds it.

use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_body, walk_expr, walk_stmt};
use ruff_python_ast::{Comprehension, Expr, ModModule, Stmt, StmtTry, TypeParam};
use ruff_text_size::{Ranged, TextRange, TextSize};

const EXCEPT_STAR: &str = "'break', 'continue' and 'return' cannot appear in an except* block";

#[derive(Clone, Copy)]
enum Scope {
    Module,
    Class,
    Function {
        is_async: bool,
    },
    Lambda,
    Comprehension {
        generator: bool,
    },
    /// An annotation, a type alias or a type parameter's bound or default,
    /// where CPython takes no `yield` or `await` at all: CPython's messages.
    Annotation {
        yield_: &'static str,
        await_: &'static str,
    },
}

/// The annotation-like scope CPython names `$what` in its message.
macro_rules! annotation {
    ($what:literal) => {
        Scope::Annotation {
            yield_: concat!("yield expression cannot be used within ", $what),
            await_: concat!("await expression cannot be used within ", $what),
        }
    };
}

/// The first `yield`/`await` inside one of `within` that CPython would refuse
/// to compile where it stands: its start, and CPython's own message.
pub(super) fn misplaced(module: &ModModule, within: &[TextRange]) -> Option<(usize, &'static str)> {
    let mut walk = Walk {
        within,
        scopes: vec![Scope::Module],
        loops: vec![0],
        stars: vec![None],
        generators: Vec::new(),
        found: None,
    };
    walk_body(&mut walk, &module.body);
    walk.found
}

struct Walk<'r> {
    within: &'r [TextRange],
    scopes: Vec<Scope>,
    /// Enclosing loop bodies, per function or class body: a loop outside one
    /// does not hold a `break` inside it.
    loops: Vec<usize>,
    /// Per function or class body, the loop depth at the innermost `except*`
    /// handler it is inside: a loop opened within the handler holds a `break`.
    stars: Vec<Option<usize>>,
    /// One per enclosing `async def`, innermost last.
    generators: Vec<AsyncBody>,
    found: Option<(usize, &'static str)>,
}

/// The `yield`s and value `return`s an `async def` holds in its own scope:
/// their starts, each marked whether an edit wrote it.
#[derive(Default)]
struct AsyncBody {
    yields: Vec<(usize, bool)>,
    returns: Vec<(usize, bool)>,
}

impl Walk<'_> {
    fn inside<F: FnOnce(&mut Self)>(&mut self, scope: Scope, f: F) {
        self.scopes.push(scope);
        f(self);
        self.scopes.pop();
    }

    /// A function or class body, where no enclosing loop reaches.
    fn body(&mut self, scope: Scope, body: &[Stmt]) {
        self.loops.push(0);
        self.stars.push(None);
        self.inside(scope, |w| walk_body(w, body));
        self.stars.pop();
        self.loops.pop();
    }

    /// A loop's body is inside the loop; its `else` is not.
    fn loop_body(&mut self, body: &[Stmt], orelse: &[Stmt]) {
        if let Some(n) = self.loops.last_mut() {
            *n += 1;
        }
        walk_body(self, body);
        if let Some(n) = self.loops.last_mut() {
            *n -= 1;
        }
        walk_body(self, orelse);
    }

    /// A written statement CPython's compiler refuses where it stands.
    fn place(&mut self, stmt: &Stmt) {
        let scope = *self.scopes.last().unwrap_or(&Scope::Module);
        let loops = self.loops.last().copied().unwrap_or(0);
        let in_loop = loops > 0;
        let star = self.stars.last().copied().flatten();
        let message = match stmt {
            Stmt::Return(_) if matches!(scope, Scope::Module | Scope::Class) => {
                "'return' outside function"
            }
            Stmt::Return(_) => match star {
                Some(_) => EXCEPT_STAR,
                None => return,
            },
            Stmt::Break(_) | Stmt::Continue(_) if star.is_some_and(|at| loops <= at) => EXCEPT_STAR,
            Stmt::Break(_) if !in_loop => "'break' outside loop",
            Stmt::Continue(_) if !in_loop => "'continue' not properly in loop",
            _ => return,
        };
        if self.found.is_none() && self.written(stmt.start()) {
            self.found = Some((stmt.start().to_usize(), message));
        }
    }

    /// An `except*` handler: its body may not leave it by `return`, nor by a
    /// `break`/`continue` aimed at a loop outside it.
    fn star_handlers(&mut self, try_: &StmtTry) {
        walk_body(self, &try_.body);
        for handler in &try_.handlers {
            let outer = self.stars.last().copied().flatten();
            let loops = self.loops.last().copied().unwrap_or(0);
            if let Some(s) = self.stars.last_mut() {
                *s = Some(loops);
            }
            self.visit_except_handler(handler);
            if let Some(s) = self.stars.last_mut() {
                *s = outer;
            }
        }
        walk_body(self, &try_.orelse);
        walk_body(self, &try_.finalbody);
    }

    fn written(&self, at: TextSize) -> bool {
        self.within.iter().any(|r| r.contains(at))
    }

    /// Whether the innermost comprehension may be asynchronous: a generator
    /// expression always may, and a list, set or dict comprehension only when
    /// the scope around it may, up to an `async def`.
    fn may_be_async(&self) -> bool {
        for scope in self.scopes.iter().rev() {
            match scope {
                Scope::Comprehension { generator: false } => {}
                Scope::Comprehension { generator: true } => return true,
                Scope::Function { is_async } => return *is_async,
                _ => return false,
            }
        }
        false
    }

    fn in_async_def(&self) -> bool {
        matches!(self.scopes.last(), Some(Scope::Function { is_async: true }))
    }

    /// An `async def` that yields may not return a value; only a conflict an
    /// edit took part in counts.
    fn async_def(&mut self, body: &[Stmt]) {
        self.generators.push(AsyncBody::default());
        self.body(Scope::Function { is_async: true }, body);
        let body = self.generators.pop().unwrap_or_default();
        if body.yields.is_empty() || body.returns.is_empty() || self.found.is_some() {
            return;
        }
        if let Some(&(at, _)) = body.yields.iter().chain(&body.returns).find(|(_, w)| *w) {
            self.found = Some((at, "'return' with value in async generator"));
        }
    }

    fn judge(&mut self, expr: &Expr) {
        let scope = *self.scopes.last().unwrap_or(&Scope::Module);
        if let (Expr::Yield(_), Scope::Function { is_async: true }) = (expr, scope) {
            let written = self.written(expr.start());
            if let Some(body) = self.generators.last_mut() {
                body.yields.push((expr.start().to_usize(), written));
            }
        }
        let message = match (expr, scope) {
            (Expr::Yield(_) | Expr::YieldFrom(_), Scope::Annotation { yield_, .. }) => yield_,
            (Expr::Await(_), Scope::Annotation { await_, .. }) => await_,
            (Expr::Yield(_), Scope::Module | Scope::Class) => "'yield' outside function",
            (Expr::YieldFrom(_), Scope::Module | Scope::Class) => "'yield from' outside function",
            (Expr::Yield(_) | Expr::YieldFrom(_), Scope::Comprehension { .. }) => {
                "'yield' inside comprehension"
            }
            (Expr::YieldFrom(_), Scope::Function { is_async: true }) => {
                "'yield from' inside async function"
            }
            (Expr::Await(_), Scope::Module | Scope::Class) => "'await' outside function",
            (Expr::Await(_), Scope::Function { is_async: false } | Scope::Lambda) => {
                "'await' outside async function"
            }
            (Expr::Await(_), Scope::Comprehension { .. }) if !self.may_be_async() => {
                "asynchronous comprehension outside of an asynchronous function"
            }
            _ => return,
        };
        let at = expr.start();
        if self.found.is_none() && self.written(at) {
            self.found = Some((at.to_usize(), message));
        }
    }

    /// The first iterable is evaluated in the enclosing scope; the rest of a
    /// comprehension is its own.
    fn comprehension<'a>(
        &mut self,
        generator: bool,
        generators: &'a [Comprehension],
        rest: &[&'a Expr],
    ) {
        let Some((first, others)) = generators.split_first() else {
            return;
        };
        self.visit_expr(&first.iter);
        self.inside(Scope::Comprehension { generator }, |w| {
            w.visit_expr(&first.target);
            for e in &first.ifs {
                w.visit_expr(e);
            }
            for g in others {
                w.visit_comprehension(g);
            }
            for e in rest {
                w.visit_expr(e);
            }
        });
    }
}

impl<'a> SourceOrderVisitor<'a> for Walk<'_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        if self.found.is_some() {
            return;
        }
        // Decorators, defaults, annotations and bases belong to the enclosing
        // scope; only the body is the definition's own.
        match stmt {
            Stmt::FunctionDef(def) => {
                for d in &def.decorator_list {
                    self.visit_decorator(d);
                }
                if let Some(t) = &def.type_params {
                    self.visit_type_params(t);
                }
                self.visit_parameters(&def.parameters);
                if let Some(r) = &def.returns {
                    self.visit_annotation(r);
                }
                if def.is_async {
                    self.async_def(&def.body);
                } else {
                    self.body(Scope::Function { is_async: false }, &def.body);
                }
            }
            Stmt::ClassDef(class) => {
                for d in &class.decorator_list {
                    self.visit_decorator(d);
                }
                match (&class.type_params, &class.arguments) {
                    (Some(t), a) => {
                        self.visit_type_params(t);
                        if let Some(a) = a {
                            self.inside(annotation!("the definition of a generic"), |w| {
                                w.visit_arguments(a);
                            });
                        }
                    }
                    (None, Some(a)) => self.visit_arguments(a),
                    (None, None) => {}
                }
                self.body(Scope::Class, &class.body);
            }
            Stmt::TypeAlias(alias) => {
                if let Some(t) = &alias.type_params {
                    self.visit_type_params(t);
                }
                self.inside(annotation!("a type alias"), |w| w.visit_expr(&alias.value));
            }
            Stmt::For(f) => {
                self.visit_expr(&f.target);
                self.visit_expr(&f.iter);
                self.loop_body(&f.body, &f.orelse);
            }
            Stmt::While(w) => {
                self.visit_expr(&w.test);
                self.loop_body(&w.body, &w.orelse);
            }
            Stmt::Try(t) if t.is_star => self.star_handlers(t),
            Stmt::Break(_) | Stmt::Continue(_) => self.place(stmt),
            Stmt::Return(ret) => {
                self.place(stmt);
                if ret.value.is_some() && self.in_async_def() {
                    let written = self.written(ret.start());
                    if let Some(body) = self.generators.last_mut() {
                        body.returns.push((ret.start().to_usize(), written));
                    }
                }
                walk_stmt(self, stmt);
            }
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_annotation(&mut self, expr: &'a Expr) {
        self.inside(annotation!("an annotation"), |w| w.visit_expr(expr));
    }

    fn visit_type_param(&mut self, param: &'a TypeParam) {
        let (bound, default, default_scope) = match param {
            TypeParam::TypeVar(t) => (
                t.bound.as_deref(),
                t.default.as_deref(),
                annotation!("a TypeVar default"),
            ),
            TypeParam::TypeVarTuple(t) => (
                None,
                t.default.as_deref(),
                annotation!("a TypeVarTuple default"),
            ),
            TypeParam::ParamSpec(t) => (
                None,
                t.default.as_deref(),
                annotation!("a ParamSpec default"),
            ),
        };
        if let Some(b) = bound {
            let scope = if b.is_tuple_expr() {
                annotation!("a TypeVar constraint")
            } else {
                annotation!("a TypeVar bound")
            };
            self.inside(scope, |w| w.visit_expr(b));
        }
        if let Some(d) = default {
            self.inside(default_scope, |w| w.visit_expr(d));
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.found.is_some() {
            return;
        }
        match expr {
            Expr::Yield(_) | Expr::YieldFrom(_) | Expr::Await(_) => {
                self.judge(expr);
                walk_expr(self, expr);
            }
            Expr::Lambda(lambda) => {
                if let Some(p) = &lambda.parameters {
                    self.visit_parameters(p);
                }
                self.inside(Scope::Lambda, |w| w.visit_expr(&lambda.body));
            }
            Expr::ListComp(c) => self.comprehension(false, &c.generators, &[&c.elt]),
            Expr::SetComp(c) => self.comprehension(false, &c.generators, &[&c.elt]),
            Expr::Generator(c) => self.comprehension(true, &c.generators, &[&c.elt]),
            Expr::DictComp(c) => {
                let mut rest: Vec<&Expr> = c.key.iter().map(AsRef::as_ref).collect();
                rest.push(&c.value);
                self.comprehension(false, &c.generators, &rest);
            }
            _ => walk_expr(self, expr),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `misplaced` says of a whole file, every expression counting as written.
    fn judge(src: &str) -> Option<&'static str> {
        let parsed = ruff_python_parser::parse_module(src).expect("parses");
        misplaced(parsed.syntax(), &[parsed.syntax().range()]).map(|(_, m)| m)
    }

    /// Each case checked against CPython 3.15's `compile()`.
    #[test]
    fn refuses_what_cpython_will_not_compile() {
        const ASYNC_COMPREHENSION: &str =
            "asynchronous comprehension outside of an asynchronous function";
        for (src, want) in [
            ("x = (yield 1)", Some("'yield' outside function")),
            ("x = (yield from y)", Some("'yield from' outside function")),
            ("x = await y", Some("'await' outside function")),
            (
                "class K:\n    a = (yield 1)",
                Some("'yield' outside function"),
            ),
            (
                "def f():\n    class K:\n        a = await y",
                Some("'await' outside function"),
            ),
            (
                "def f():\n    return [(yield i) for i in z]",
                Some("'yield' inside comprehension"),
            ),
            (
                "def f():\n    return await y",
                Some("'await' outside async function"),
            ),
            (
                "async def f():\n    g = lambda: await y",
                Some("'await' outside async function"),
            ),
            (
                "async def f():\n    yield from y",
                Some("'yield from' inside async function"),
            ),
            ("def g(a=(yield 1)): pass", Some("'yield' outside function")),
            (
                "x = [i for i in (yield z)]",
                Some("'yield' outside function"),
            ),
            (
                "async def f():\n    yield 1\n    return 2",
                Some("'return' with value in async generator"),
            ),
            (
                "async def f():\n    if z:\n        return 2\n    x = (yield 1)",
                Some("'return' with value in async generator"),
            ),
            (
                "def f():\n    def g(x: (yield)): pass",
                Some("yield expression cannot be used within an annotation"),
            ),
            (
                "def f():\n    def g() -> (yield from z): pass",
                Some("yield expression cannot be used within an annotation"),
            ),
            (
                "async def f():\n    y: (await z) = 1",
                Some("await expression cannot be used within an annotation"),
            ),
            (
                "y: (yield) = 1",
                Some("yield expression cannot be used within an annotation"),
            ),
            (
                "def f():\n    type A = (yield)",
                Some("yield expression cannot be used within a type alias"),
            ),
            (
                "def f():\n    def g[T: (yield)](): pass",
                Some("yield expression cannot be used within a TypeVar bound"),
            ),
            (
                "def f():\n    def g[T: ((yield), int)](): pass",
                Some("yield expression cannot be used within a TypeVar constraint"),
            ),
            (
                "def f():\n    def g[T=(yield)](): pass",
                Some("yield expression cannot be used within a TypeVar default"),
            ),
            (
                "def f():\n    def g[*Ts=(yield)](): pass",
                Some("yield expression cannot be used within a TypeVarTuple default"),
            ),
            (
                "def f():\n    def g[**P=(yield)](): pass",
                Some("yield expression cannot be used within a ParamSpec default"),
            ),
            (
                "def f():\n    class K[T]((yield)): pass",
                Some("yield expression cannot be used within the definition of a generic"),
            ),
            (
                "def f():\n    class K[T](metaclass=(yield)): pass",
                Some("yield expression cannot be used within the definition of a generic"),
            ),
            (
                "def f():\n    return [await x for x in y]",
                Some(ASYNC_COMPREHENSION),
            ),
            ("[await x for x in y]", Some(ASYNC_COMPREHENSION)),
            (
                "def f():\n    return [x for x in y if await x]",
                Some(ASYNC_COMPREHENSION),
            ),
            (
                "def f():\n    return {await x: 1 for x in y}",
                Some(ASYNC_COMPREHENSION),
            ),
            (
                "async def f():\n    def g():\n        return [await x for x in y]",
                Some(ASYNC_COMPREHENSION),
            ),
            (
                "async def f():\n    class K:\n        v = [await x for x in y]",
                Some(ASYNC_COMPREHENSION),
            ),
            (
                "async def f():\n    g = lambda: [await x for x in y]",
                Some(ASYNC_COMPREHENSION),
            ),
            (
                "def f():\n    return [[await x for x in y] for z in w]",
                Some(ASYNC_COMPREHENSION),
            ),
            // Accepted by CPython.
            ("async def f():\n    return [await x for x in y]", None),
            (
                "async def f():\n    return [[await x for x in y] for z in w]",
                None,
            ),
            (
                "def f():\n    return [(await x for x in y) for z in w]",
                None,
            ),
            (
                "def f():\n    return ([await x for x in y] for z in w)",
                None,
            ),
            ("def f():\n    return (yield 1)", None),
            ("async def f():\n    yield await y", None),
            ("f = lambda: (yield)", None),
            ("def f():\n    return [i for i in (yield z)]", None),
            ("def f():\n    def g(a=(yield 1)): pass", None),
            ("def f():\n    class K((yield)): pass", None),
            ("x = (await i for i in z)", None),
            ("def f():\n    y: int = (yield)", None),
            ("def f():\n    def g(x: (lambda: (yield))): pass", None),
            ("def f():\n    def g[T](x=(yield)): pass", None),
            ("def f():\n    x[(yield)]: int = 1", None),
            ("def f():\n    @(yield)\n    def g[T](): pass", None),
            ("def f():\n    type A = (lambda: (yield))", None),
            ("async def f():\n    yield 1\n    return", None),
            (
                "async def f():\n    def g():\n        return 1\n    yield 1",
                None,
            ),
            (
                "async def f():\n    g = lambda: (yield)\n    return 1",
                None,
            ),
            (
                "async def f():\n    async def g():\n        yield 1\n    return 1",
                None,
            ),
        ] {
            assert_eq!(judge(src), want, "{src}");
        }
    }

    /// A statement template can write `return`, `break` or `continue`; ruff
    /// parses each anywhere, and only CPython's compiler places them. Each case
    /// checked against CPython 3.15's `compile()`.
    #[test]
    fn refuses_a_statement_cpython_will_not_compile() {
        for (src, want) in [
            ("return 1", Some("'return' outside function")),
            ("class K:\n    return", Some("'return' outside function")),
            ("break", Some("'break' outside loop")),
            ("continue", Some("'continue' not properly in loop")),
            (
                "for x in y:\n    pass\nelse:\n    break",
                Some("'break' outside loop"),
            ),
            (
                "for x in y:\n    def f():\n        break",
                Some("'break' outside loop"),
            ),
            (
                "while x:\n    class K:\n        continue",
                Some("'continue' not properly in loop"),
            ),
            (
                "def f():\n    try:\n        pass\n    except* E:\n        return",
                Some(EXCEPT_STAR),
            ),
            (
                "def f():\n    try:\n        pass\n    except* E:\n        for x in y:\n            return",
                Some(EXCEPT_STAR),
            ),
            (
                "for z in w:\n    try:\n        pass\n    except* E:\n        continue",
                Some(EXCEPT_STAR),
            ),
            (
                "for z in w:\n    try:\n        pass\n    except* E:\n        while 1:\n            pass\n        else:\n            break",
                Some(EXCEPT_STAR),
            ),
            (
                "def f():\n    try:\n        pass\n    except* E:\n        try:\n            pass\n        except E:\n            return",
                Some(EXCEPT_STAR),
            ),
            (
                "try:\n    pass\nexcept* E:\n    return",
                Some("'return' outside function"),
            ),
            // Accepted by CPython.
            ("def f():\n    return", None),
            ("for x in y:\n    if z:\n        break", None),
            (
                "while 1:\n    for x in y:\n        pass\n    else:\n        break",
                None,
            ),
            (
                "try:\n    pass\nfinally:\n    for x in y:\n        continue",
                None,
            ),
            ("async def f():\n    async for x in y:\n        break", None),
            (
                "def f():\n    try:\n        pass\n    except* E:\n        def g():\n            return",
                None,
            ),
            (
                "def f():\n    try:\n        pass\n    except* E:\n        for x in y:\n            break",
                None,
            ),
            (
                "def f():\n    try:\n        pass\n    except* E:\n        pass\n    finally:\n        return",
                None,
            ),
            (
                "def f():\n    try:\n        return\n    except* E:\n        pass",
                None,
            ),
        ] {
            assert_eq!(judge(src), want, "{src}");
        }
    }

    #[test]
    fn only_what_was_written_is_judged() {
        let src = "x = (yield 1)\ny = (yield 2)\n";
        let parsed = ruff_python_parser::parse_module(src).expect("parses");
        let second = TextRange::new(19.into(), 26.into());
        assert_eq!(
            misplaced(parsed.syntax(), &[second]),
            Some((19, "'yield' outside function"))
        );
        assert_eq!(misplaced(parsed.syntax(), &[]), None);
    }

    /// A written `yield` and a written `return <value>` each count, wherever
    /// the other half of the conflict came from.
    #[test]
    fn an_async_generator_returning_a_value_is_judged_from_either_half() {
        let src = "async def f():\n    yield 1\n    return 2\n";
        let parsed = ruff_python_parser::parse_module(src).expect("parses");
        let message = "'return' with value in async generator";
        let yield_ = TextRange::new(19.into(), 26.into());
        let return_ = TextRange::new(31.into(), 39.into());
        assert_eq!(misplaced(parsed.syntax(), &[yield_]), Some((19, message)));
        assert_eq!(misplaced(parsed.syntax(), &[return_]), Some((31, message)));
        // Only the value under the `return` was written: the statement was
        // already a value return, so the edit did not cause the conflict.
        let value = TextRange::new(38.into(), 39.into());
        assert_eq!(misplaced(parsed.syntax(), &[value]), None);
    }
}
