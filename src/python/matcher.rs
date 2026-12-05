//! Structural matching of a prepared Python pattern against ruff's AST.
//!
//! A pattern subtree with no metavariable is compared with `ComparableExpr`,
//! ruff's location-free structural equality. A subtree holding one is matched
//! field by field; `Pattern::prepare` has already refused any metavariable
//! inside a construct this module does not descend into.

use super::pattern::{Arity, Pattern, Var};
use ruff_python_ast::comparable::{ComparableExpr, ComparableKeyword};
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr};
use ruff_python_ast::{Expr, ExprLambda, Identifier, Keyword, ModModule};
use ruff_text_size::{Ranged, TextRange};

/// What a capture holds.
#[derive(Debug, Clone)]
enum Bound<'t> {
    Node(&'t Expr),
    /// A `*$NAME` run: its positional elements, plus the call's keyword
    /// arguments when it is the trailing run of a call pattern naming none.
    Run {
        elts: &'t [Expr],
        keywords: &'t [Keyword],
    },
    Ident(&'t str),
    Keywords(Vec<&'t Keyword>),
}

/// D16: a repeated metavariable binds AST-equal values, never textual ones.
fn same(a: &Bound<'_>, b: &Bound<'_>) -> bool {
    match (a, b) {
        (Bound::Node(x), Bound::Node(y)) => ComparableExpr::from(*x) == ComparableExpr::from(*y),
        (
            Bound::Run {
                elts: x,
                keywords: xk,
            },
            Bound::Run {
                elts: y,
                keywords: yk,
            },
        ) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|(x, y)| ComparableExpr::from(x) == ComparableExpr::from(y))
                && xk.len() == yk.len()
                && xk
                    .iter()
                    .zip(yk.iter())
                    .all(|(x, y)| ComparableKeyword::from(x) == ComparableKeyword::from(y))
        }
        (Bound::Ident(x), Bound::Ident(y)) => x == y,
        (Bound::Keywords(x), Bound::Keywords(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|(x, y)| ComparableKeyword::from(*x) == ComparableKeyword::from(*y))
        }
        _ => false,
    }
}

impl Bound<'_> {
    /// The source a capture covers. A run that took keywords covers its
    /// elements and the keywords together, from the first to the last in
    /// source order: they are the tail of the argument list, so the span is
    /// contiguous and a splice through it replaces every argument it took.
    #[cfg(test)]
    fn span(&self) -> Option<TextRange> {
        match self {
            Bound::Node(e) => Some(e.range()),
            Bound::Run { elts, keywords } => elts
                .iter()
                .map(Ranged::range)
                .chain(keywords.iter().map(Ranged::range))
                .reduce(TextRange::cover),
            Bound::Ident(_) | Bound::Keywords(_) => None,
        }
    }
}

type Bindings<'t> = Vec<Option<Bound<'t>>>;

fn bind<'t>(b: &mut Bindings<'t>, var: &Var, value: Bound<'t>) -> bool {
    let Some(slot) = var.slot else { return true };
    match &b[slot] {
        Some(existing) => same(existing, &value),
        None => {
            b[slot] = Some(value);
            true
        }
    }
}

/// The range of every expression in `module` the pattern matches, nested
/// matches included (D15), in source order.
pub(crate) fn search(pattern: &Pattern, module: &ModModule) -> Vec<TextRange> {
    let mut search = Search {
        matcher: Matcher { pattern },
        hits: Vec::new(),
    };
    search.visit_body(&module.body);
    search.hits
}

struct Search<'p> {
    matcher: Matcher<'p>,
    hits: Vec<TextRange>,
}

impl<'a> SourceOrderVisitor<'a> for Search<'_> {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if self.matcher.matches(expr) {
            self.hits.push(expr.range());
        }
        walk_expr(self, expr);
    }
}

struct Matcher<'p> {
    pattern: &'p Pattern,
}

impl Matcher<'_> {
    fn matches(&self, target: &Expr) -> bool {
        let mut b: Bindings<'_> = vec![None; self.pattern.slots()];
        self.expr(self.pattern.root(), target, &mut b)
    }

    fn opt<'t>(&self, p: Option<&Expr>, t: Option<&'t Expr>, b: &mut Bindings<'t>) -> bool {
        match (p, t) {
            (None, None) => true,
            (Some(p), Some(t)) => self.expr(p, t, b),
            _ => false,
        }
    }

    fn ident<'t>(&self, p: &Identifier, t: &'t Identifier, b: &mut Bindings<'t>) -> bool {
        match self.pattern.var(p.as_str()) {
            Some(var) => bind(b, var, Bound::Ident(t.as_str())),
            None => p.as_str() == t.as_str(),
        }
    }

    fn all<'t>(&self, ps: &[Expr], ts: &'t [Expr], b: &mut Bindings<'t>) -> bool {
        ps.len() == ts.len() && ps.iter().zip(ts).all(|(p, t)| self.expr(p, t, b))
    }

    fn expr<'t>(&self, p: &Expr, t: &'t Expr, b: &mut Bindings<'t>) -> bool {
        if let Some(var) = self.pattern.var_at(p) {
            debug_assert_eq!(
                var.arity,
                Arity::One,
                "prepare places runs only in sequences"
            );
            return bind(b, var, Bound::Node(t));
        }
        if !self.pattern.has_meta(p.range()) {
            return ComparableExpr::from(p) == ComparableExpr::from(t);
        }
        match (p, t) {
            (Expr::Attribute(p), Expr::Attribute(t)) => {
                self.expr(&p.value, &t.value, b) && self.ident(&p.attr, &t.attr, b)
            }
            (Expr::Call(p), Expr::Call(t)) => {
                if !self.expr(&p.func, &t.func, b) {
                    return false;
                }
                // As in Ruby, where keywords are a trailing hash: a call
                // pattern that names no keyword and ends in a run lets the run
                // take the keywords too, so `f(*_)` is any call to `f`. Once a
                // pattern names a keyword or has `**$K`, `*` is positional only.
                let trailing_run = p
                    .arguments
                    .args
                    .last()
                    .is_some_and(|a| self.pattern.run_at(a).is_some());
                if p.arguments.keywords.is_empty() && trailing_run {
                    return self.seq(
                        &p.arguments.args,
                        &t.arguments.args,
                        &t.arguments.keywords,
                        b,
                    );
                }
                self.keywords(&p.arguments.keywords, &t.arguments.keywords, b)
                    && self.seq(&p.arguments.args, &t.arguments.args, &[], b)
            }
            (Expr::List(p), Expr::List(t)) => self.seq(&p.elts, &t.elts, &[], b),
            (Expr::Tuple(p), Expr::Tuple(t)) => self.seq(&p.elts, &t.elts, &[], b),
            (Expr::Set(p), Expr::Set(t)) => self.seq(&p.elts, &t.elts, &[], b),
            (Expr::Starred(p), Expr::Starred(t)) => self.expr(&p.value, &t.value, b),
            (Expr::Subscript(p), Expr::Subscript(t)) => {
                self.expr(&p.value, &t.value, b) && self.expr(&p.slice, &t.slice, b)
            }
            (Expr::Slice(p), Expr::Slice(t)) => {
                self.opt(p.lower.as_deref(), t.lower.as_deref(), b)
                    && self.opt(p.upper.as_deref(), t.upper.as_deref(), b)
                    && self.opt(p.step.as_deref(), t.step.as_deref(), b)
            }
            (Expr::BinOp(p), Expr::BinOp(t)) => {
                p.op == t.op && self.expr(&p.left, &t.left, b) && self.expr(&p.right, &t.right, b)
            }
            (Expr::UnaryOp(p), Expr::UnaryOp(t)) => {
                p.op == t.op && self.expr(&p.operand, &t.operand, b)
            }
            (Expr::BoolOp(p), Expr::BoolOp(t)) => p.op == t.op && self.all(&p.values, &t.values, b),
            (Expr::Compare(p), Expr::Compare(t)) => {
                p.ops == t.ops && self.all(&p.operands, &t.operands, b)
            }
            (Expr::Dict(p), Expr::Dict(t)) => {
                p.items.len() == t.items.len()
                    && p.items.iter().zip(&t.items).all(|(p, t)| {
                        self.opt(p.key.as_ref(), t.key.as_ref(), b)
                            && self.expr(&p.value, &t.value, b)
                    })
            }
            (Expr::If(p), Expr::If(t)) => {
                self.expr(&p.test, &t.test, b)
                    && self.expr(&p.body, &t.body, b)
                    && self.expr(&p.orelse, &t.orelse, b)
            }
            (Expr::Await(p), Expr::Await(t)) => self.expr(&p.value, &t.value, b),
            (Expr::Named(p), Expr::Named(t)) => {
                self.expr(&p.target, &t.target, b) && self.expr(&p.value, &t.value, b)
            }
            (Expr::Yield(p), Expr::Yield(t)) => self.opt(p.value.as_deref(), t.value.as_deref(), b),
            (Expr::YieldFrom(p), Expr::YieldFrom(t)) => self.expr(&p.value, &t.value, b),
            (Expr::Lambda(p), Expr::Lambda(t)) => {
                same_parameters(p, t) && self.expr(&p.body, &t.body, b)
            }
            // A different node kind; or, unreachable after `prepare`, a
            // metavariable inside a construct this matcher does not descend.
            _ => false,
        }
    }

    /// Positional elements, where a `*$NAME` run takes any number of them.
    /// Backtracks: every split of the run is tried until the rest matches.
    /// `tail` is what a run in last position takes besides: a call's keywords.
    fn seq<'t>(
        &self,
        ps: &[Expr],
        ts: &'t [Expr],
        tail: &'t [Keyword],
        b: &mut Bindings<'t>,
    ) -> bool {
        let Some((p, rest)) = ps.split_first() else {
            return ts.is_empty();
        };
        if let Some(var) = self.pattern.run_at(p) {
            let keywords = if rest.is_empty() { tail } else { &[] };
            for k in 0..=ts.len() {
                let mut trial = b.clone();
                let run = Bound::Run {
                    elts: &ts[..k],
                    keywords,
                };
                if bind(&mut trial, var, run) && self.seq(rest, &ts[k..], tail, &mut trial) {
                    *b = trial;
                    return true;
                }
            }
            return false;
        }
        let Some((t, trest)) = ts.split_first() else {
            return false;
        };
        self.expr(p, t, b) && self.seq(rest, trest, tail, b)
    }

    /// Keyword arguments match by name, in any order: they are a mapping, and
    /// `f(a=1, b=2)` and `f(b=2, a=1)` are the same call to anyone asking where
    /// `f` is called with `a`. `**x` unpackings keep their relative order. A
    /// keyword the pattern does not name fails the match unless the pattern
    /// has a `**` metavariable to take it.
    fn keywords<'t>(&self, ps: &[Keyword], ts: &'t [Keyword], b: &mut Bindings<'t>) -> bool {
        let mut used = vec![false; ts.len()];
        let mut rest = None;
        let mut next_unpack = 0;
        for kw in ps {
            match &kw.arg {
                Some(name) => {
                    let found = ts
                        .iter()
                        .position(|t| t.arg.as_ref().is_some_and(|a| a.as_str() == name.as_str()));
                    let Some(j) = found else { return false };
                    if used[j] || !self.expr(&kw.value, &ts[j].value, b) {
                        return false;
                    }
                    used[j] = true;
                }
                None => {
                    if let Some(var) = self.pattern.var_at(&kw.value)
                        && var.arity == Arity::Keywords
                    {
                        rest = Some(var);
                        continue;
                    }
                    let Some(j) = (next_unpack..ts.len()).find(|&j| ts[j].arg.is_none()) else {
                        return false;
                    };
                    if !self.expr(&kw.value, &ts[j].value, b) {
                        return false;
                    }
                    used[j] = true;
                    next_unpack = j + 1;
                }
            }
        }
        let left: Vec<&Keyword> = ts
            .iter()
            .zip(&used)
            .filter(|(_, u)| !**u)
            .map(|(k, _)| k)
            .collect();
        match rest {
            Some(var) => bind(b, var, Bound::Keywords(left)),
            None => left.is_empty(),
        }
    }
}

/// Whether two lambdas take the same parameters. ruff keeps parameter
/// comparison private, so compare two lambdas that differ only in body.
fn same_parameters(p: &ExprLambda, t: &ExprLambda) -> bool {
    let shell = |l: &ExprLambda| {
        Expr::Lambda(ExprLambda {
            node_index: Default::default(),
            range: TextRange::default(),
            parameters: l.parameters.clone(),
            body: Box::new(Expr::NoneLiteral(Default::default())),
        })
    };
    ComparableExpr::from(&shell(p)) == ComparableExpr::from(&shell(t))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruff_python_ast::Stmt;

    /// What `$NAME` binds against the first statement of `src`, as text.
    fn captured(pattern: &str, src: &str, slot: usize) -> String {
        let pattern = Pattern::prepare(pattern).expect("valid");
        let parsed = ruff_python_parser::parse_module(src).expect("parses");
        let Stmt::Expr(stmt) = &parsed.syntax().body[0] else {
            panic!("an expression")
        };
        let mut b: Bindings<'_> = vec![None; pattern.slots()];
        assert!(Matcher { pattern: &pattern }.expr(pattern.root(), &stmt.value, &mut b));
        let span = b[slot].as_ref().and_then(Bound::span).expect("a span");
        src[span].to_string()
    }

    /// A trailing run that takes the keywords spans every argument it took,
    /// so a later splice through it replaces them all.
    #[test]
    fn a_trailing_run_captures_the_whole_argument_span() {
        assert_eq!(
            captured("f($X, *$A)", "f(1, 2, k=3, **m)", 1),
            "2, k=3, **m"
        );
        assert_eq!(captured("f(*$A)", "f(k=3)", 0), "k=3");
        assert_eq!(captured("f($X, *$A)", "f(1, 2)", 1), "2");
    }
}
