//! The compile errors ruff's `SemanticSyntaxChecker` finds that `scope.rs`
//! does not: future imports, `import *` outside a module, `global` and
//! `nonlocal` misuse, walrus targets in comprehensions, writes to
//! `__debug__` (keyword arguments included), repeated keywords and
//! parameters, `lazy` imports, match patterns and type parameters.
//!
//! The checker leaves traversal and scope tracking to its caller. Its verdict
//! fails closed: every kind it reports refuses, in CPython's words where they
//! are mapped and in ruff's otherwise. The exceptions are the kinds in
//! `scope_rs_owns`, whose context (function, async, loop, comprehension kind)
//! this walk answers permissively because `scope.rs` owns those questions.

use std::cell::{Cell, RefCell};

use ruff_python_ast::visitor::source_order::{
    SourceOrderVisitor, walk_annotation, walk_body, walk_except_handler, walk_expr, walk_keyword,
    walk_pattern, walk_stmt, walk_type_params,
};
use ruff_python_ast::{
    Alias, Comprehension, ExceptHandler, Expr, ExprContext, IrrefutablePatternKind, Keyword,
    ModModule, Parameters, Pattern, PythonVersion, Stmt, TypeParams,
};
use ruff_python_parser::semantic_errors::{
    InvalidExpressionPosition as Position, LazyImportContext, SemanticSyntaxChecker,
    SemanticSyntaxContext, SemanticSyntaxError, SemanticSyntaxErrorKind as Kind, WriteToDebugKind,
};
use ruff_text_size::{Ranged, TextRange};

/// Each compile error the checker finds in `module`: its start, and CPython's
/// message.
pub(super) fn errors(source: &str, module: &ModModule) -> Vec<(usize, String)> {
    let mut walk = Walk {
        checker: SemanticSyntaxChecker::new(),
        ctx: Ctx {
            source,
            frames: vec![Frame::new(Body::Module, &module.body, None)],
            lambdas: 0,
            nested: 0,
            store: Cell::new(false),
            found: RefCell::new(Vec::new()),
        },
    };
    walk_body(&mut walk, &module.body);
    walk.ctx.found.into_inner()
}

/// Kinds that turn on whether a position is in a function, an async function,
/// a loop or a sync comprehension. This walk answers those permissively, so a
/// report of one is not evidence; `scope.rs` decides them.
fn scope_rs_owns(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::YieldOutsideFunction(_)
            | Kind::ReturnOutsideFunction
            | Kind::AwaitOutsideAsyncFunction(_)
            | Kind::YieldFromInAsyncFunction
            | Kind::BreakOutsideLoop
            | Kind::ContinueOutsideLoop
            | Kind::AsyncComprehensionInSyncComprehension(_)
    )
}

/// CPython 3.15's message for `error`. `store` says whether the name it is
/// about is written rather than read.
fn cpython(error: &SemanticSyntaxError, source: &str, store: bool) -> String {
    // Kinds that carry no name report the name's own range.
    let named = || {
        source[error.range]
            .trim_start_matches('*')
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .next()
            .unwrap_or_default()
            .to_string()
    };
    let before = |name: &str, declaration: &str| {
        if store {
            format!("name '{name}' is assigned to before {declaration} declaration")
        } else {
            format!("name '{name}' is used prior to {declaration} declaration")
        }
    };
    match &error.kind {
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
        Kind::NamedExpressionInComprehensionIterable => {
            "assignment expression cannot be used in a comprehension iterable expression".into()
        }
        Kind::NamedExpressionInClassBodyComprehension => {
            "assignment expression within a comprehension cannot be used in a class body".into()
        }
        Kind::ReboundComprehensionVariable => format!(
            "assignment expression cannot rebind comprehension iteration variable '{}'",
            named()
        ),
        Kind::LoadBeforeGlobalDeclaration { name, .. } => before(name, "global"),
        Kind::LoadBeforeNonlocalDeclaration { name, .. } => before(name, "nonlocal"),
        Kind::NonlocalWithoutBinding(name) => format!("no binding for nonlocal '{name}' found"),
        Kind::GlobalParameter(name) => format!("name '{name}' is parameter and global"),
        Kind::NonlocalParameter(name) => format!("name '{name}' is parameter and nonlocal"),
        Kind::NonlocalDeclarationAtModuleLevel => {
            "nonlocal declaration not allowed at module level".into()
        }
        Kind::DuplicateParameter(name) => {
            format!("duplicate parameter '{name}' in function definition")
        }
        Kind::DuplicateTypeParameter => format!("duplicate type parameter '{}'", named()),
        Kind::TypeParameterDefaultOrder(name) => {
            format!("non-default type parameter '{name}' follows default type parameter")
        }
        Kind::InvalidExpression(kind, position) => {
            let within = match position {
                Position::TypeVarBound => "a TypeVar bound",
                Position::TypeVarDefault => "a TypeVar default",
                Position::TypeVarTupleDefault => "a TypeVarTuple default",
                Position::ParamSpecDefault => "a ParamSpec default",
                Position::TypeAnnotation => "an annotation",
                Position::GenericDefinition => "the definition of a generic",
                Position::TypeAlias => "a type alias",
            };
            format!("{kind} cannot be used within {within}")
        }
        Kind::InvalidStarExpression => "can't use starred expression here".into(),
        Kind::SingleStarredAssignment => {
            "starred assignment target must be in a list or tuple".into()
        }
        Kind::MultipleStarredExpressions => "multiple starred expressions in assignment".into(),
        Kind::MultipleCaseAssignment(name) => {
            format!("multiple assignments to name '{name}' in pattern")
        }
        Kind::MultipleStarredNamesInSequencePattern => {
            "multiple starred names in sequence pattern".into()
        }
        Kind::IrrefutableCasePattern(IrrefutablePatternKind::Name(name)) => {
            format!("name capture '{name}' makes remaining patterns unreachable")
        }
        Kind::IrrefutableCasePattern(IrrefutablePatternKind::Wildcard) => {
            "wildcard makes remaining patterns unreachable".into()
        }
        Kind::DuplicateMatchKey(key) => format!("mapping pattern checks duplicate key ({key})"),
        Kind::DuplicateMatchClassAttribute(name) => {
            format!("attribute name repeated in class pattern: {name}")
        }
        Kind::DifferentMatchPatternBindings => "alternative patterns bind different names".into(),
        Kind::ReturnInGenerator => "'return' with value in async generator".into(),
        // ruff's words, which for the `lazy` import kinds are CPython's too.
        _ => error.to_string(),
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Body {
    Module,
    Function,
    Class,
}

/// A module, function or class body: what its own statements declare and
/// bind, not counting the functions and classes it defines.
struct Frame {
    kind: Body,
    globals: Vec<(String, TextRange)>,
    nonlocals: Vec<(String, TextRange)>,
    /// Names the body binds, over-counted rather than under: a name missing
    /// here is a false "no binding for nonlocal" refusal.
    bindings: Vec<String>,
    params: Vec<String>,
    /// `try` statements open around the current position.
    tries: usize,
}

impl Frame {
    fn new(kind: Body, body: &[Stmt], params: Option<&Parameters>) -> Self {
        let mut d = Declarations::default();
        walk_body(&mut d, body);
        Frame {
            kind,
            globals: d.globals,
            nonlocals: d.nonlocals,
            bindings: d.bindings,
            params: params
                .into_iter()
                .flat_map(|p| p.iter().map(|p| p.name().id.to_string()))
                .collect(),
            tries: 0,
        }
    }

    fn binds(&self, name: &str) -> bool {
        let has = |names: &[String]| names.iter().any(|n| n == name);
        (has(&self.bindings) || has(&self.params) || self.nonlocals.iter().any(|(n, _)| n == name))
            && !self.globals.iter().any(|(n, _)| n == name)
    }
}

#[derive(Default)]
struct Declarations {
    globals: Vec<(String, TextRange)>,
    nonlocals: Vec<(String, TextRange)>,
    bindings: Vec<String>,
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
                    self.nonlocals.push((name.id.to_string(), n.range()));
                }
            }
            Stmt::FunctionDef(def) => self.bindings.push(def.name.id.to_string()),
            Stmt::ClassDef(class) => self.bindings.push(class.name.id.to_string()),
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        match expr {
            Expr::Name(n) if n.ctx != ExprContext::Load => self.bindings.push(n.id.to_string()),
            // A lambda's names are its own.
            Expr::Lambda(_) => {}
            _ => walk_expr(self, expr),
        }
    }

    fn visit_alias(&mut self, alias: &'a Alias) {
        let name = alias.asname.as_ref().unwrap_or(&alias.name);
        let bound = name.id.split('.').next().unwrap_or_default();
        self.bindings.push(bound.to_string());
    }

    fn visit_except_handler(&mut self, handler: &'a ExceptHandler) {
        let ExceptHandler::ExceptHandler(h) = handler;
        if let Some(name) = &h.name {
            self.bindings.push(name.id.to_string());
        }
        walk_except_handler(self, handler);
    }

    fn visit_pattern(&mut self, pattern: &'a Pattern) {
        let name = match pattern {
            Pattern::MatchAs(p) => p.name.as_ref(),
            Pattern::MatchStar(p) => p.name.as_ref(),
            Pattern::MatchMapping(p) => p.rest.as_ref(),
            _ => None,
        };
        if let Some(name) = name {
            self.bindings.push(name.id.to_string());
        }
        walk_pattern(self, pattern);
    }
}

struct Ctx<'s> {
    source: &'s str,
    frames: Vec<Frame>,
    /// Lambda bodies open in the current frame.
    lambdas: usize,
    /// Scopes open in the current frame that its `global` and `nonlocal`
    /// declarations do not reach: lambda bodies, comprehensions past their
    /// first iterable, annotations, type parameters and type alias values.
    nested: usize,
    /// Whether the expression being checked writes its name.
    store: Cell<bool>,
    found: RefCell<Vec<(usize, String)>>,
}

impl Ctx<'_> {
    fn frame(&self) -> &Frame {
        self.frames.last().expect("the module frame")
    }

    fn frame_mut(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("the module frame")
    }
}

impl SemanticSyntaxContext for Ctx<'_> {
    fn future_annotations_or_stub(&self) -> bool {
        false
    }
    fn lazy_import_context(&self) -> Option<LazyImportContext> {
        let frame = self.frame();
        if frame.tries > 0 {
            return Some(LazyImportContext::TryExceptBlocks);
        }
        match frame.kind {
            Body::Module => None,
            Body::Function => Some(LazyImportContext::Function),
            Body::Class => Some(LazyImportContext::Class),
        }
    }
    fn python_version(&self) -> PythonVersion {
        PythonVersion::PY315
    }
    fn source(&self) -> &str {
        self.source
    }
    fn global(&self, name: &str) -> Option<TextRange> {
        if self.nested > 0 {
            return None;
        }
        self.frame()
            .globals
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, r)| *r)
    }
    fn has_nonlocal_binding(&self, name: &str) -> bool {
        let enclosing = &self.frames[..self.frames.len() - 1];
        enclosing
            .iter()
            .any(|f| f.kind == Body::Function && f.binds(name))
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
        self.frame().kind == Body::Class && self.lambdas == 0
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
        if scope_rs_owns(&error.kind) {
            return;
        }
        let message = cpython(&error, self.source, self.store.get());
        let at = error.range.start().to_usize();
        let mut found = self.found.borrow_mut();
        // ruff reports a late import's unknown features first; CPython
        // reports the lateness.
        let index = if matches!(error.kind, Kind::LateFutureImport) {
            let statement = error.range.start().to_usize()..error.range.end().to_usize();
            found
                .iter()
                .rposition(|(b, _)| !statement.contains(b))
                .map_or(0, |i| i + 1)
        } else {
            found.len()
        };
        found.insert(index, (at, message));
    }
    fn in_loop_context(&self) -> bool {
        true
    }
    fn is_bound_parameter(&self, name: &str) -> bool {
        self.frame().params.iter().any(|p| p == name)
    }
}

struct Walk<'s> {
    checker: SemanticSyntaxChecker,
    ctx: Ctx<'s>,
}

impl Walk<'_> {
    fn body(&mut self, kind: Body, body: &[Stmt], params: Option<&Parameters>) {
        self.ctx.frames.push(Frame::new(kind, body, params));
        walk_body(self, body);
        self.ctx.frames.pop();
    }

    fn report(&self, kind: Kind, range: TextRange) {
        self.ctx.report_semantic_error(SemanticSyntaxError {
            kind,
            range,
            python_version: PythonVersion::PY315,
        });
    }

    /// A comprehension's first iterable belongs to the enclosing scope; the
    /// rest is the comprehension's own.
    fn comprehension<'a>(&mut self, elts: &[&'a Expr], generators: &'a [Comprehension]) {
        let Some((first, rest)) = generators.split_first() else {
            return;
        };
        self.visit_expr(&first.iter);
        self.ctx.nested += 1;
        for elt in elts {
            self.visit_expr(elt);
        }
        self.visit_expr(&first.target);
        for test in &first.ifs {
            self.visit_expr(test);
        }
        for generator in rest {
            self.visit_comprehension(generator);
        }
        self.ctx.nested -= 1;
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
                .any(|(n, _)| n == name.id.as_str())
        {
            self.report(Kind::AnnotatedNonlocal(name.id.to_string()), name.range());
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
                self.body(Body::Function, &def.body, Some(&def.parameters));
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
                self.body(Body::Class, &class.body, None);
            }
            Stmt::TypeAlias(alias) => {
                self.visit_expr(&alias.name);
                if let Some(t) = &alias.type_params {
                    self.visit_type_params(t);
                }
                self.ctx.nested += 1;
                self.visit_expr(&alias.value);
                self.ctx.nested -= 1;
            }
            Stmt::Try(_) => {
                self.ctx.frame_mut().tries += 1;
                walk_stmt(self, stmt);
                self.ctx.frame_mut().tries -= 1;
            }
            _ => walk_stmt(self, stmt),
        }
    }

    fn visit_expr(&mut self, expr: &'a Expr) {
        let name = match expr {
            Expr::Name(n) => Some(n),
            _ => None,
        };
        self.ctx
            .store
            .set(name.is_some_and(|n| n.ctx != ExprContext::Load));
        self.checker.visit_expr(expr, &self.ctx);
        // The checker leaves this one to its caller.
        if let Some(n) = name
            && self.ctx.nested == 0
            && let Some((_, at)) = self
                .ctx
                .frame()
                .nonlocals
                .iter()
                .find(|(m, at)| m == n.id.as_str() && at.start() > n.start())
        {
            let kind = Kind::LoadBeforeNonlocalDeclaration {
                name: n.id.to_string(),
                start: at.start(),
            };
            self.report(kind, n.range());
        }
        match expr {
            Expr::Lambda(lambda) => {
                if let Some(p) = &lambda.parameters {
                    self.visit_parameters(p);
                }
                self.ctx.lambdas += 1;
                self.ctx.nested += 1;
                self.visit_expr(&lambda.body);
                self.ctx.nested -= 1;
                self.ctx.lambdas -= 1;
            }
            Expr::ListComp(c) => self.comprehension(&[&c.elt], &c.generators),
            Expr::SetComp(c) => self.comprehension(&[&c.elt], &c.generators),
            Expr::Generator(c) => self.comprehension(&[&c.elt], &c.generators),
            Expr::DictComp(c) => {
                let elts: Vec<&Expr> = c.key.iter().map(|k| &**k).chain([&*c.value]).collect();
                self.comprehension(&elts, &c.generators);
            }
            _ => walk_expr(self, expr),
        }
    }

    fn visit_annotation(&mut self, expr: &'a Expr) {
        self.ctx.nested += 1;
        walk_annotation(self, expr);
        self.ctx.nested -= 1;
    }

    fn visit_type_params(&mut self, type_params: &'a TypeParams) {
        self.ctx.nested += 1;
        walk_type_params(self, type_params);
        self.ctx.nested -= 1;
    }

    // The checker does not look at keyword names.
    fn visit_keyword(&mut self, keyword: &'a Keyword) {
        if let Some(arg) = &keyword.arg
            && arg.id == "__debug__"
        {
            self.report(Kind::WriteToDebug(WriteToDebugKind::Store), arg.range());
        }
        walk_keyword(self, keyword);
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
        let class_walrus =
            "assignment expression within a comprehension cannot be used in a class body";
        let used_global = "name 'x' is used prior to global declaration";
        let no_binding = "no binding for nonlocal 'x' found";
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
            // CPython checks lateness before the feature.
            ("import os\nfrom __future__ import nope\n", Some(late)),
            ("import os\nfrom __future__ import braces\n", Some(late)),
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
            ("g(__debug__=1)\n", Some("cannot assign to __debug__")),
            (
                "class K(__debug__=1): pass\n",
                Some("cannot assign to __debug__"),
            ),
            ("del __debug__\n", Some("cannot delete __debug__")),
            ("del x.__debug__\n", Some("cannot delete __debug__")),
            ("f(**a, k=1, k=2)\n", Some("keyword argument repeated: k")),
            (
                "class K(k=1, k=2): pass\n",
                Some("keyword argument repeated: k"),
            ),
            (
                "class K:\n    ys = [y for y in xs if (n := len(y)) > 0]\n",
                Some(class_walrus),
            ),
            (
                "class K:\n    ys = [[(n := 1) for a in b] for c in d]\n",
                Some(class_walrus),
            ),
            (
                "out = [v for v in (s := sorted(xs))]\n",
                Some("assignment expression cannot be used in a comprehension iterable expression"),
            ),
            (
                "ok = [n for n in xs if (n := len(n)) > 0]\n",
                Some("assignment expression cannot rebind comprehension iteration variable 'n'"),
            ),
            ("def f():\n    x(1)\n    global x\n", Some(used_global)),
            (
                "def f():\n    lambda a=x: 0\n    global x\n",
                Some(used_global),
            ),
            (
                "def f():\n    [y for y in x]\n    global x\n",
                Some(used_global),
            ),
            ("def f():\n    f'{x}'\n    global x\n", Some(used_global)),
            (
                "def f():\n    x = 1\n    global x\n",
                Some("name 'x' is assigned to before global declaration"),
            ),
            (
                "def g():\n    x = 0\n    def f():\n        print(x)\n        nonlocal x\n",
                Some("name 'x' is used prior to nonlocal declaration"),
            ),
            (
                "def g():\n    x = 0\n    def f():\n        x = 1\n        nonlocal x\n",
                Some("name 'x' is assigned to before nonlocal declaration"),
            ),
            (
                "def g():\n    y = 0\n    def f():\n        nonlocal x\n",
                Some(no_binding),
            ),
            (
                "class K:\n    x = 0\n    def f():\n        nonlocal x\n",
                Some(no_binding),
            ),
            (
                "def g():\n    global x\n    x = 1\n    def f():\n        nonlocal x\n",
                Some(no_binding),
            ),
            (
                "def g(x):\n    global x\n",
                Some("name 'x' is parameter and global"),
            ),
            (
                "def g(x):\n    nonlocal x\n",
                Some("name 'x' is parameter and nonlocal"),
            ),
            (
                "nonlocal x\n",
                Some("nonlocal declaration not allowed at module level"),
            ),
            (
                "def f():\n    lazy import os\n",
                Some("lazy import not allowed inside functions"),
            ),
            (
                "class K:\n    lazy from os import path\n",
                Some("lazy from ... import not allowed inside classes"),
            ),
            (
                "try:\n    pass\nfinally:\n    lazy import os\n",
                Some("lazy import not allowed inside try/except blocks"),
            ),
            (
                "lazy from os import *\n",
                Some("lazy from ... import * is not allowed"),
            ),
            (
                "def f[T, *T](): pass\n",
                Some("duplicate type parameter 'T'"),
            ),
            (
                "def f[T=int, U](): pass\n",
                Some("non-default type parameter 'U' follows default type parameter"),
            ),
            (
                "def f(a, a): pass\n",
                Some("duplicate parameter 'a' in function definition"),
            ),
            (
                "lambda a, a: 1\n",
                Some("duplicate parameter 'a' in function definition"),
            ),
            (
                "x: (y := 1)\n",
                Some("named expression cannot be used within an annotation"),
            ),
            (
                "type Y = (x := 1)\n",
                Some("named expression cannot be used within a type alias"),
            ),
            (
                "def f[T: (y := 1)](): pass\n",
                Some("named expression cannot be used within a TypeVar bound"),
            ),
            (
                "class F[T](y := list): pass\n",
                Some("named expression cannot be used within the definition of a generic"),
            ),
            (
                "*a = (1,)\n",
                Some("starred assignment target must be in a list or tuple"),
            ),
            ("_ = *[42]\n", Some("can't use starred expression here")),
            (
                "a, *b, *c = d\n",
                Some("multiple starred expressions in assignment"),
            ),
            (
                "match x:\n    case [a, a]: pass\n",
                Some("multiple assignments to name 'a' in pattern"),
            ),
            (
                "match x:\n    case [*a, *b]: pass\n",
                Some("multiple starred names in sequence pattern"),
            ),
            (
                "match x:\n    case a: pass\n    case 1: pass\n",
                Some("name capture 'a' makes remaining patterns unreachable"),
            ),
            (
                "match x:\n    case _: pass\n    case 1: pass\n",
                Some("wildcard makes remaining patterns unreachable"),
            ),
            (
                "match x:\n    case {'a': 1, 'a': 2}: pass\n",
                Some("mapping pattern checks duplicate key ('a')"),
            ),
            (
                "match x:\n    case C(a=1, a=2): pass\n",
                Some("attribute name repeated in class pattern: a"),
            ),
            (
                "match x:\n    case [a] | [b]: pass\n",
                Some("alternative patterns bind different names"),
            ),
            (
                "async def f():\n    yield 1\n    return 2\n",
                Some("'return' with value in async generator"),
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
            ("class K:\n    f = lambda: [(n := 1) for a in b]\n", None),
            (
                "def f():\n    ys = [y for y in xs if (n := len(y)) > 0]\n",
                None,
            ),
            ("def f():\n    g = lambda: x\n    global x\n", None),
            ("def f():\n    [x for _ in y]\n    global x\n", None),
            ("def f():\n    [y for y in z if x]\n    global x\n", None),
            ("def f():\n    def g(): x\n    global x\n", None),
            ("def f():\n    def g(a: x): pass\n    global x\n", None),
            ("def f():\n    type A = x\n    global x\n", None),
            ("x: y\nglobal y\n", None),
            (
                "def g():\n    x = 0\n    class K:\n        def f():\n            nonlocal x\n",
                None,
            ),
            (
                "def g():\n    for x in y: pass\n    def f():\n        nonlocal x\n",
                None,
            ),
            (
                "def g():\n    import x.y\n    def f():\n        nonlocal x\n",
                None,
            ),
            (
                "def g():\n    match v:\n        case [x]: pass\n    def f():\n        nonlocal x\n",
                None,
            ),
            (
                "def g():\n    try: pass\n    except E as x: pass\n    def f():\n        nonlocal x\n",
                None,
            ),
            (
                "def g():\n    x: int\n    def f():\n        nonlocal x\n",
                None,
            ),
            (
                "def g():\n    x = 1\n    def f():\n        g = lambda: x\n        nonlocal x\n",
                None,
            ),
            (
                "def g(x):\n    def f():\n        nonlocal x\n        def h():\n            nonlocal x\n",
                None,
            ),
            ("lazy import os\n", None),
            ("with x:\n    lazy import os\n", None),
            ("def f[T](a=(y := 1)): pass\n", None),
            // `scope.rs` owns these; the checker's answer is not taken.
            ("return 1\n", None),
            ("break\n", None),
            ("x = await y\n", None),
            ("x = (yield)\n", None),
            ("async def f():\n    yield from x\n", None),
        ] {
            assert_eq!(judge(src).as_deref(), want, "{src}");
        }
    }
}
