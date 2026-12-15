//! The compile errors ruff's `SemanticSyntaxChecker` finds that `scope.rs`
//! does not: future imports, `import *` outside a module, annotated
//! `global`/`nonlocal` names, writes to `__debug__` and repeated keywords.
//!
//! The checker leaves traversal and scope tracking to its caller. Only the
//! kinds listed in `cpython` are kept: each depends on nothing but the node
//! and the scope facts this walk provides exactly (module scope, a scope's
//! `global`/`nonlocal` names). The rest of the context answers permissively,
//! because `scope.rs` owns yield, await, return and loops.

use std::cell::RefCell;

use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_body, walk_expr, walk_stmt};
use ruff_python_ast::{Expr, ModModule, PythonVersion, Stmt};
use ruff_python_parser::semantic_errors::{
    LazyImportContext, SemanticSyntaxChecker, SemanticSyntaxContext, SemanticSyntaxError,
    SemanticSyntaxErrorKind as Kind, WriteToDebugKind,
};
use ruff_text_size::{Ranged, TextRange};

/// Each compile error the checker finds in `module`: its start, and CPython's
/// message.
pub(super) fn errors(source: &str, module: &ModModule) -> Vec<(usize, String)> {
    let mut walk = Walk {
        checker: SemanticSyntaxChecker::new(),
        ctx: Ctx {
            source,
            frames: vec![Frame::new(Body::Module, &module.body)],
            found: RefCell::new(Vec::new()),
        },
    };
    walk_body(&mut walk, &module.body);
    walk.ctx.found.into_inner()
}

/// CPython 3.15's message for a kind this module keeps.
fn cpython(kind: &Kind) -> Option<String> {
    Some(match kind {
        Kind::LateFutureImport => {
            "from __future__ imports must occur at the beginning of the file".into()
        }
        Kind::FutureFeatureNotDefined(name) if name == "braces" => "not a chance".into(),
        Kind::FutureFeatureNotDefined(name) => format!("future feature {name} is not defined"),
        Kind::NonModuleImportStar(_) => "import * only allowed at module level".into(),
        Kind::AnnotatedGlobal(name) => format!("annotated name '{name}' can't be global"),
        Kind::AnnotatedNonlocal(name) => format!("annotated name '{name}' can't be nonlocal"),
        Kind::WriteToDebug(WriteToDebugKind::Store | WriteToDebugKind::AugAssignAttribute) => {
            "cannot assign to __debug__".into()
        }
        Kind::WriteToDebug(WriteToDebugKind::Delete | WriteToDebugKind::DeleteAttribute) => {
            "cannot delete __debug__".into()
        }
        Kind::DuplicateKeywordArgument(name) => format!("keyword argument repeated: {name}"),
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Body {
    Module,
    Function,
    Class,
}

/// A module, function or class body, with the names it declares `global` or
/// `nonlocal` anywhere in its own statements.
struct Frame {
    kind: Body,
    globals: Vec<(String, TextRange)>,
    nonlocals: Vec<String>,
}

impl Frame {
    fn new(kind: Body, body: &[Stmt]) -> Self {
        let mut d = Declarations {
            globals: Vec::new(),
            nonlocals: Vec::new(),
        };
        walk_body(&mut d, body);
        Frame {
            kind,
            globals: d.globals,
            nonlocals: d.nonlocals,
        }
    }
}

/// `global` and `nonlocal` statements in a body, not in the functions and
/// classes it defines.
struct Declarations {
    globals: Vec<(String, TextRange)>,
    nonlocals: Vec<String>,
}

impl<'a> SourceOrderVisitor<'a> for Declarations {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Global(g) => {
                for name in &g.names {
                    self.globals.push((name.id.to_string(), g.range()));
                }
            }
            Stmt::Nonlocal(n) => {
                for name in &n.names {
                    self.nonlocals.push(name.id.to_string());
                }
            }
            Stmt::FunctionDef(_) | Stmt::ClassDef(_) => {}
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, _: &'a Expr) {}
}

struct Ctx<'s> {
    source: &'s str,
    frames: Vec<Frame>,
    found: RefCell<Vec<(usize, String)>>,
}

impl Ctx<'_> {
    fn frame(&self) -> &Frame {
        self.frames.last().expect("the module frame")
    }
}

impl SemanticSyntaxContext for Ctx<'_> {
    fn future_annotations_or_stub(&self) -> bool {
        false
    }
    fn lazy_import_context(&self) -> Option<LazyImportContext> {
        None
    }
    fn python_version(&self) -> PythonVersion {
        PythonVersion::PY315
    }
    fn source(&self) -> &str {
        self.source
    }
    fn global(&self, name: &str) -> Option<TextRange> {
        self.frame()
            .globals
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, r)| *r)
    }
    fn has_nonlocal_binding(&self, _: &str) -> bool {
        true
    }
    fn in_async_context(&self) -> bool {
        true
    }
    fn in_await_allowed_context(&self) -> bool {
        true
    }
    fn in_yield_allowed_context(&self) -> bool {
        true
    }
    fn in_sync_comprehension(&self) -> bool {
        false
    }
    fn in_class_body_comprehension(&self) -> bool {
        false
    }
    fn in_module_scope(&self) -> bool {
        self.frame().kind == Body::Module
    }
    fn in_function_scope(&self) -> bool {
        true
    }
    fn in_generator_context(&self) -> bool {
        false
    }
    fn in_notebook(&self) -> bool {
        false
    }
    fn report_semantic_error(&self, error: SemanticSyntaxError) {
        if let Some(message) = cpython(&error.kind) {
            self.found
                .borrow_mut()
                .push((error.range.start().to_usize(), message));
        }
    }
    fn in_loop_context(&self) -> bool {
        true
    }
    fn is_bound_parameter(&self, _: &str) -> bool {
        false
    }
}

struct Walk<'s> {
    checker: SemanticSyntaxChecker,
    ctx: Ctx<'s>,
}

impl Walk<'_> {
    fn body(&mut self, kind: Body, body: &[Stmt]) {
        self.ctx.frames.push(Frame::new(kind, body));
        walk_body(self, body);
        self.ctx.frames.pop();
    }
}

impl<'a> SourceOrderVisitor<'a> for Walk<'_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        self.checker.visit_stmt(stmt, &self.ctx);
        // The checker has the kind but never reports it.
        if let Stmt::AnnAssign(a) = stmt
            && let Expr::Name(name) = a.target.as_ref()
            && self.ctx.frame().kind != Body::Module
            && self
                .ctx
                .frame()
                .nonlocals
                .iter()
                .any(|n| n == name.id.as_str())
        {
            self.ctx.report_semantic_error(SemanticSyntaxError {
                kind: Kind::AnnotatedNonlocal(name.id.to_string()),
                range: name.range(),
                python_version: PythonVersion::PY315,
            });
        }
        // Decorators, parameters, annotations and bases belong to the
        // enclosing scope; only the body is the definition's own.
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
                self.body(Body::Function, &def.body);
            }
            Stmt::ClassDef(class) => {
                for d in &class.decorator_list {
                    self.visit_decorator(d);
                }
                if let Some(t) = &class.type_params {
                    self.visit_type_params(t);
                }
                if let Some(a) = &class.arguments {
                    self.visit_arguments(a);
                }
                self.body(Body::Class, &class.body);
            }
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        self.checker.visit_expr(expr, &self.ctx);
        walk_expr(self, expr);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn judge(src: &str) -> Option<String> {
        let parsed = ruff_python_parser::parse_module(src).expect("parses");
        errors(src, parsed.syntax())
            .into_iter()
            .next()
            .map(|(_, m)| m)
    }

    /// Each case checked against CPython 3.15's `compile()`.
    #[test]
    fn finds_what_cpython_will_not_compile() {
        let late = "from __future__ imports must occur at the beginning of the file";
        let global = "annotated name 'x' can't be global";
        for (src, want) in [
            (
                "import os\nfrom __future__ import annotations\n",
                Some(late),
            ),
            (
                "'''a'''\n'''b'''\nfrom __future__ import annotations\n",
                Some(late),
            ),
            (
                "def f():\n    from __future__ import annotations\n",
                Some(late),
            ),
            (
                "from __future__ import nope\n",
                Some("future feature nope is not defined"),
            ),
            ("from __future__ import braces\n", Some("not a chance")),
            (
                "def f():\n    from os import *\n",
                Some("import * only allowed at module level"),
            ),
            (
                "class K:\n    from os import *\n",
                Some("import * only allowed at module level"),
            ),
            ("def f():\n    global x\n    x: int = 1\n", Some(global)),
            ("def f():\n    x: int = 1\n    global x\n", Some(global)),
            (
                "def f():\n    global x\n    if 1:\n        x: int = 1\n",
                Some(global),
            ),
            ("x: int = 1\nglobal x\n", Some(global)),
            (
                "def f():\n    x = 0\n    def g():\n        x: int = 1\n        nonlocal x\n",
                Some("annotated name 'x' can't be nonlocal"),
            ),
            ("__debug__ = 1\n", Some("cannot assign to __debug__")),
            ("__debug__ += 1\n", Some("cannot assign to __debug__")),
            ("x.__debug__ += 1\n", Some("cannot assign to __debug__")),
            (
                "for __debug__ in y: pass\n",
                Some("cannot assign to __debug__"),
            ),
            ("del __debug__\n", Some("cannot delete __debug__")),
            ("del x.__debug__\n", Some("cannot delete __debug__")),
            ("f(**a, k=1, k=2)\n", Some("keyword argument repeated: k")),
            (
                "class K(k=1, k=2): pass\n",
                Some("keyword argument repeated: k"),
            ),
            // Accepted by CPython.
            (
                "'''doc'''\nfrom __future__ import annotations\nimport os\n",
                None,
            ),
            ("from .__future__ import nope\n", None),
            ("from os import *\n", None),
            ("global x\nx: int = 1\n", None),
            (
                "def f():\n    global x\n    def g():\n        x: int = 1\n",
                None,
            ),
            (
                "def f():\n    global x\n    class K:\n        x: int = 1\n",
                None,
            ),
            ("def f():\n    global x\n    x.y: int = 1\n", None),
            ("x = __debug__\n", None),
            ("f(k=1, **{'k': 2})\n", None),
            // `scope.rs` owns these; the checker's answer is not taken.
            ("return 1\n", None),
            ("break\n", None),
            ("x = await y\n", None),
            ("x = (yield)\n", None),
        ] {
            assert_eq!(judge(src).as_deref(), want, "{src}");
        }
    }
}
