//! Where CPython's compiler, not its parser, rejects `yield` and `await`.
//!
//! ruff parses `x = (yield 1)` at module level as readily as `ast.parse` does;
//! only `compile()` refuses it, from the symbol table. This is the subset of
//! those checks a template can trip: the scope a `yield`, `yield from` or
//! `await` it wrote lands in. An `await` in a comprehension is left alone,
//! because whether CPython accepts it turns on the comprehension's kind and on
//! every scope around it.

use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_body, walk_expr, walk_stmt};
use ruff_python_ast::{Comprehension, Expr, ModModule, Stmt};
use ruff_text_size::{Ranged, TextRange};

#[derive(Clone, Copy)]
enum Scope {
    Module,
    Class,
    Function { is_async: bool },
    Lambda,
    Comprehension,
}

/// The first `yield`/`await` inside one of `within` that CPython would refuse
/// to compile where it stands: its start, and CPython's own message.
pub(super) fn misplaced(module: &ModModule, within: &[TextRange]) -> Option<(usize, &'static str)> {
    let mut walk = Walk {
        within,
        scopes: vec![Scope::Module],
        found: None,
    };
    walk_body(&mut walk, &module.body);
    walk.found
}

struct Walk<'r> {
    within: &'r [TextRange],
    scopes: Vec<Scope>,
    found: Option<(usize, &'static str)>,
}

impl Walk<'_> {
    fn inside<F: FnOnce(&mut Self)>(&mut self, scope: Scope, f: F) {
        self.scopes.push(scope);
        f(self);
        self.scopes.pop();
    }

    fn judge(&mut self, expr: &Expr) {
        let scope = *self.scopes.last().unwrap_or(&Scope::Module);
        let message = match (expr, scope) {
            (Expr::Yield(_), Scope::Module | Scope::Class) => "'yield' outside function",
            (Expr::YieldFrom(_), Scope::Module | Scope::Class) => "'yield from' outside function",
            (Expr::Yield(_) | Expr::YieldFrom(_), Scope::Comprehension) => {
                "'yield' inside comprehension"
            }
            (Expr::YieldFrom(_), Scope::Function { is_async: true }) => {
                "'yield from' inside async function"
            }
            (Expr::Await(_), Scope::Module | Scope::Class) => "'await' outside function",
            (Expr::Await(_), Scope::Function { is_async: false } | Scope::Lambda) => {
                "'await' outside async function"
            }
            _ => return,
        };
        let at = expr.start();
        if self.found.is_none() && self.within.iter().any(|r| r.contains(at)) {
            self.found = Some((at.to_usize(), message));
        }
    }

    /// The first iterable is evaluated in the enclosing scope; the rest of a
    /// comprehension is its own.
    fn comprehension<'a>(&mut self, generators: &'a [Comprehension], rest: &[&'a Expr]) {
        let Some((first, others)) = generators.split_first() else {
            return;
        };
        self.visit_expr(&first.iter);
        self.inside(Scope::Comprehension, |w| {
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
                self.visit_parameters(&def.parameters);
                if let Some(r) = &def.returns {
                    self.visit_annotation(r);
                }
                self.inside(
                    Scope::Function {
                        is_async: def.is_async,
                    },
                    |w| walk_body(w, &def.body),
                );
            }
            Stmt::ClassDef(class) => {
                for d in &class.decorator_list {
                    self.visit_decorator(d);
                }
                if let Some(a) = &class.arguments {
                    self.visit_arguments(a);
                }
                self.inside(Scope::Class, |w| walk_body(w, &class.body));
            }
            _ => walk_stmt(self, stmt),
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
            Expr::ListComp(c) => self.comprehension(&c.generators, &[&c.elt]),
            Expr::SetComp(c) => self.comprehension(&c.generators, &[&c.elt]),
            Expr::Generator(c) => self.comprehension(&c.generators, &[&c.elt]),
            Expr::DictComp(c) => {
                let mut rest: Vec<&Expr> = c.key.iter().map(AsRef::as_ref).collect();
                rest.push(&c.value);
                self.comprehension(&c.generators, &rest);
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
            // Accepted by CPython.
            ("def f():\n    return (yield 1)", None),
            ("async def f():\n    yield await y", None),
            ("f = lambda: (yield)", None),
            ("def f():\n    return [i for i in (yield z)]", None),
            ("def f():\n    def g(a=(yield 1)): pass", None),
            ("def f():\n    class K((yield)): pass", None),
            ("x = (await i for i in z)", None),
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
}
