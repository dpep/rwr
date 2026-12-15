//! Structural matching of a prepared Python pattern against ruff's AST.
//!
//! A pattern subtree with no metavariable is compared with `ComparableExpr`,
//! ruff's location-free structural equality. A subtree holding one is matched
//! field by field; `Pattern::prepare` has already refused any metavariable
//! inside a construct this module does not descend into.

use super::pattern::{Arity, Pattern, Root, Var};
use ruff_python_ast::comparable::{ComparableExpr, ComparableKeyword, ComparableStmt};
use ruff_python_ast::token::{Tokens, parentheses_iterator, parenthesized_range};
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr, walk_stmt};
use ruff_python_ast::{
    AnyNodeRef, Arguments, Expr, ExprLambda, Identifier, Keyword, ModModule, Stmt,
};
use ruff_python_parser::Parsed;
use ruff_text_size::{Ranged, TextRange};

/// What a capture holds.
#[derive(Debug, Clone)]
pub(crate) enum Bound<'t> {
    Node(&'t Expr),
    /// A `*$NAME` run: its positional elements, plus the call's keyword
    /// arguments when it is the trailing run of a call pattern naming none.
    Run {
        elts: &'t [Expr],
        keywords: &'t [Keyword],
        /// The call the run sits in, when it is one: what a span must not
        /// reach across.
        call: Option<&'t Arguments>,
    },
    Ident(&'t Identifier),
    /// What a `**$NAME` took: the keyword arguments the pattern did not name.
    Keywords {
        left: Vec<&'t Keyword>,
        call: &'t Arguments,
    },
}

/// Where a capture's source text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Span {
    At(TextRange),
    /// A run or keyword rest that took nothing.
    Empty,
    /// Its parts are not adjacent in the source -- another argument sits
    /// between them -- so no one range is the capture.
    Scattered,
}

/// D16: a repeated metavariable binds AST-equal values, never textual ones.
pub(crate) fn same(a: &Bound<'_>, b: &Bound<'_>) -> bool {
    let keywords_equal = |x: &mut dyn ExactSizeIterator<Item = &Keyword>,
                          y: &mut dyn ExactSizeIterator<Item = &Keyword>| {
        x.len() == y.len()
            && x.zip(y)
                .all(|(x, y)| ComparableKeyword::from(x) == ComparableKeyword::from(y))
    };
    match (a, b) {
        (Bound::Node(x), Bound::Node(y)) => ComparableExpr::from(*x) == ComparableExpr::from(*y),
        (
            Bound::Run {
                elts: x,
                keywords: xk,
                ..
            },
            Bound::Run {
                elts: y,
                keywords: yk,
                ..
            },
        ) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|(x, y)| ComparableExpr::from(x) == ComparableExpr::from(y))
                && keywords_equal(&mut xk.iter(), &mut yk.iter())
        }
        (Bound::Ident(x), Bound::Ident(y)) => x.as_str() == y.as_str(),
        (Bound::Keywords { left: x, .. }, Bound::Keywords { left: y, .. }) => {
            keywords_equal(&mut x.iter().copied(), &mut y.iter().copied())
        }
        _ => false,
    }
}

/// The range covering `parts` (as `widened`), unless some argument of `call`
/// that is not one of them lies inside it.
fn contiguous(parts: Vec<TextRange>, widened: Vec<TextRange>, call: Option<&Arguments>) -> Span {
    let Some(cover) = widened.into_iter().reduce(TextRange::cover) else {
        return Span::Empty;
    };
    let foreign = call.is_some_and(|args| {
        args.iter_source_order()
            .map(|a| a.range())
            .filter(|r| !parts.contains(r))
            .any(|r| cover.contains_range(r))
    });
    if foreign {
        Span::Scattered
    } else {
        Span::At(cover)
    }
}

impl Bound<'_> {
    /// The source a capture covers. A run that took keywords covers its
    /// elements and the keywords together, from the first to the last in
    /// source order: they are the tail of the argument list, so the span is
    /// contiguous and a splice through it replaces every argument it took.
    pub(crate) fn span(&self, tokens: &Tokens) -> Span {
        match self {
            Bound::Node(e) => Span::At(e.range()),
            Bound::Ident(i) => Span::At(i.range()),
            Bound::Run {
                elts,
                keywords,
                call,
            } => {
                let parts: Vec<TextRange> = elts
                    .iter()
                    .map(Ranged::range)
                    .chain(keywords.iter().map(Ranged::range))
                    .collect();
                // A run's text must carry its elements' own parentheses: a
                // cover from `(a)`'s inside to `b`'s end is `a), b`.
                let widened = elts
                    .iter()
                    .map(|e| {
                        let parens = match call {
                            Some(args) => {
                                parenthesized_range(e.into(), AnyNodeRef::from(*args), tokens)
                            }
                            // A list, set or tuple brings no `(` of its own
                            // that an element could be mistaken to own.
                            None => parentheses_iterator(e.into(), None, tokens).last(),
                        };
                        parens.unwrap_or_else(|| e.range())
                    })
                    .chain(keywords.iter().map(Ranged::range))
                    .collect();
                contiguous(parts, widened, *call)
            }
            Bound::Keywords { left, call } => {
                let parts: Vec<TextRange> = left.iter().map(|k| k.range()).collect();
                contiguous(parts.clone(), parts, Some(call))
            }
        }
    }

    /// The identifier a capture is, when it is one: an attribute's name, or a
    /// bare name standing as an expression.
    pub(crate) fn identifier(&self) -> Option<&str> {
        match self {
            Bound::Ident(i) => Some(i.as_str()),
            Bound::Node(Expr::Name(n)) => Some(n.id.as_str()),
            _ => None,
        }
    }
}

/// What a capture must satisfy beyond matching structurally: the
/// language-neutral half of a rule's `where:`.
#[derive(Debug, Default)]
pub(crate) struct Check {
    pub(crate) name: Option<Vec<String>>,
    pub(crate) name_not: Option<Vec<String>>,
    /// Literals, each compared as `match:` compares a literal written in the
    /// capture's place (D131).
    pub(crate) value: Option<Vec<Expr>>,
    pub(crate) prefix: Option<Vec<String>>,
}

/// Which predicate declined a binding, and why.
#[derive(Debug, Clone)]
pub(crate) struct Declined {
    pub(crate) constraint: &'static str,
    pub(crate) detail: String,
}

impl Check {
    pub(crate) fn admits(&self, bound: &Bound<'_>) -> Result<(), Declined> {
        let ident = bound.identifier();
        if let Some(names) = &self.name
            && !ident.is_some_and(|i| names.iter().any(|n| n == i))
        {
            return Err(Declined {
                constraint: "name",
                detail: format!(
                    "wanted one of [{}], got {}",
                    names.join(", "),
                    ident.map_or("no identifier".to_string(), |i| format!("`{i}`"))
                ),
            });
        }
        // Passes when there is no identifier: nothing that is not one can be
        // one of the excluded ones.
        if let (Some(names), Some(i)) = (&self.name_not, ident)
            && names.iter().any(|n| n == i)
        {
            return Err(Declined {
                constraint: "name_not",
                detail: format!("`{i}` is excluded"),
            });
        }
        if let Some(values) = &self.value {
            let hit = match bound {
                Bound::Node(e) => {
                    let e = ComparableExpr::from(*e);
                    values.iter().any(|v| ComparableExpr::from(v) == e)
                }
                _ => false,
            };
            if !hit {
                return Err(Declined {
                    constraint: "value",
                    detail: "not one of the listed literals".to_string(),
                });
            }
        }
        if let Some(prefixes) = &self.prefix {
            // `"a" "b"` is one `StringLiteral`; an f-string or bytes is another
            // node.
            let value = match bound {
                Bound::Node(Expr::StringLiteral(s)) => Some(s.value.to_str()),
                _ => None,
            };
            if !value.is_some_and(|v| prefixes.iter().any(|p| v.starts_with(p.as_str()))) {
                return Err(Declined {
                    constraint: "prefix",
                    detail: match value {
                        Some(v) => format!(
                            "`{v}` starts with none of `prefix: [{}]`",
                            prefixes.join(", ")
                        ),
                        None => "not a string literal without interpolation, so `prefix:` \
                                 cannot apply"
                            .to_string(),
                    },
                });
            }
        }
        Ok(())
    }
}

/// What a match bound, by slot.
#[derive(Debug, Clone)]
pub(crate) struct Bindings<'t> {
    slots: Vec<Option<Bound<'t>>>,
    /// Some call in the match had its arguments matched out of source order:
    /// keywords by name in another order, or a positional argument written
    /// after a keyword. Harmless to `find`; a rewrite that re-renders the call
    /// would change what evaluates first, so it must refuse (D127).
    reordered: bool,
}

impl<'t> Bindings<'t> {
    fn new(slots: usize) -> Self {
        Bindings {
            slots: vec![None; slots],
            reordered: false,
        }
    }

    pub(crate) fn get(&self, slot: usize) -> Option<&Bound<'t>> {
        self.slots.get(slot).and_then(Option::as_ref)
    }

    pub(crate) fn reordered(&self) -> bool {
        self.reordered
    }
}

/// What a pattern matched: an expression, or a statement for a statement
/// pattern.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Node<'t> {
    Expr(&'t Expr),
    Stmt(&'t Stmt),
}

impl Ranged for Node<'_> {
    fn range(&self) -> TextRange {
        match self {
            Node::Expr(e) => e.range(),
            Node::Stmt(s) => s.range(),
        }
    }
}

/// A match: the node, and what each capture bound in it.
#[derive(Debug)]
pub(crate) struct Hit<'t> {
    pub(crate) node: Node<'t>,
    pub(crate) bindings: Bindings<'t>,
}

/// A site the pattern matched, then a `where:` predicate declined.
#[derive(Debug)]
pub(crate) struct Rejected {
    pub(crate) range: TextRange,
    pub(crate) slot: usize,
    pub(crate) bound: Option<TextRange>,
    pub(crate) why: Declined,
}

/// The range of every node in `parsed` the pattern matches, nested matches
/// included (D15), in source order.
pub(crate) fn search(pattern: &Pattern, parsed: &Parsed<ModModule>) -> Vec<TextRange> {
    hits(pattern, parsed, &[], false)
        .0
        .into_iter()
        .map(|h| h.node.range())
        .collect()
}

/// Every match, with its bindings, in source order (D15). `checks` is per
/// slot and applied inside the search, so a declined binding drives
/// backtracking to another rather than discarding the site. Under `explain`,
/// a site only a check stopped is reported as rejected.
pub(crate) fn hits<'t>(
    pattern: &Pattern,
    parsed: &'t Parsed<ModModule>,
    checks: &[Option<Check>],
    explain: bool,
) -> (Vec<Hit<'t>>, Vec<Rejected>) {
    hits_where(pattern, parsed, checks, None, explain)
}

/// [`hits`], keeping only matches whose chain position is `last_link:`.
pub(crate) fn hits_where<'t>(
    pattern: &Pattern,
    parsed: &'t Parsed<ModModule>,
    checks: &[Option<Check>],
    last_link: Option<bool>,
    explain: bool,
) -> (Vec<Hit<'t>>, Vec<Rejected>) {
    let mut search = Search {
        constrained: Matcher { pattern, checks },
        explain,
        tokens: parsed.tokens(),
        last_link,
        receivers: std::collections::HashSet::new(),
        hits: Vec::new(),
        rejected: Vec::new(),
    };
    search.visit_body(&parsed.syntax().body);
    (search.hits, search.rejected)
}

/// The bindings `pattern` makes at `target` itself, or `None` when it does
/// not match there. No checks: this answers what a template rendered to.
pub(crate) fn match_at<'t>(pattern: &Pattern, target: Node<'t>) -> Option<Bindings<'t>> {
    Matcher {
        pattern,
        checks: &[],
    }
    .matches_node(target)
}

struct Search<'p, 't> {
    constrained: Matcher<'p>,
    explain: bool,
    tokens: &'t Tokens,
    last_link: Option<bool>,
    /// Expressions a `.` or `[` follows, recorded by their parent before the
    /// walk reaches them.
    receivers: std::collections::HashSet<TextRange>,
    hits: Vec<Hit<'t>>,
    rejected: Vec<Rejected>,
}

impl<'t> Search<'_, 't> {
    fn consider(&mut self, node: Node<'t>) {
        if let Some(wanted) = self.last_link
            && self.receivers.contains(&node.range()) == wanted
        {
            return;
        }
        match self.constrained.matches_node(node) {
            Some(bindings) => self.hits.push(Hit { node, bindings }),
            None if self.explain && !self.constrained.checks.is_empty() => {
                let free = Matcher {
                    pattern: self.constrained.pattern,
                    checks: &[],
                };
                if let Some(b) = free.matches_node(node) {
                    let declined =
                        self.constrained
                            .checks
                            .iter()
                            .enumerate()
                            .find_map(|(slot, check)| {
                                let bound = b.get(slot)?;
                                let why = check.as_ref()?.admits(bound).err()?;
                                Some((slot, bound, why))
                            });
                    if let Some((slot, bound, why)) = declined {
                        self.rejected.push(Rejected {
                            range: node.range(),
                            slot,
                            bound: match bound.span(self.tokens) {
                                Span::At(r) => Some(r),
                                _ => None,
                            },
                            why,
                        });
                    }
                }
            }
            None => {}
        }
    }
}

impl<'t> SourceOrderVisitor<'t> for Search<'_, 't> {
    fn visit_stmt(&mut self, stmt: &'t Stmt) {
        if self.constrained.pattern.stmt().is_some() {
            self.consider(Node::Stmt(stmt));
        }
        walk_stmt(self, stmt);
    }

    fn visit_expr(&mut self, expr: &'t Expr) {
        if self.constrained.pattern.stmt().is_none() {
            self.consider(Node::Expr(expr));
        }
        match expr {
            Expr::Attribute(a) => {
                self.receivers.insert(a.value.range());
            }
            Expr::Subscript(s) => {
                self.receivers.insert(s.value.range());
            }
            // A called attribute or name is the call itself, as one call node
            // is in Ruby; any other callee is a value called on, Ruby's `.()`.
            Expr::Call(c)
                if !matches!(*c.func, Expr::Attribute(_) | Expr::Name(_))
                    || self.receivers.contains(&c.range()) =>
            {
                self.receivers.insert(c.func.range());
            }
            _ => {}
        }
        walk_expr(self, expr);
    }
}

struct Matcher<'p> {
    pattern: &'p Pattern,
    /// Per slot; empty when nothing is constrained.
    checks: &'p [Option<Check>],
}

impl Matcher<'_> {
    fn matches<'t>(&self, target: &'t Expr) -> Option<Bindings<'t>> {
        let mut b = Bindings::new(self.pattern.slots());
        let Root::Expr(root) = self.pattern.root() else {
            return None;
        };
        self.expr(root, target, &mut b).then_some(b)
    }

    fn matches_node<'t>(&self, target: Node<'t>) -> Option<Bindings<'t>> {
        match target {
            Node::Expr(e) => self.matches(e),
            Node::Stmt(s) => {
                let root = self.pattern.stmt()?;
                let mut b = Bindings::new(self.pattern.slots());
                self.stmt(root, s, &mut b).then_some(b)
            }
        }
    }

    /// The simple statements `Pattern::prepare` takes with a metavariable in
    /// them; any other kind it took holds none, and compares whole.
    fn stmt<'t>(&self, p: &Stmt, t: &'t Stmt, b: &mut Bindings<'t>) -> bool {
        if !self.pattern.has_meta(p.range()) {
            return ComparableStmt::from(p) == ComparableStmt::from(t);
        }
        match (p, t) {
            (Stmt::Assign(p), Stmt::Assign(t)) => {
                self.all(&p.targets, &t.targets, b) && self.expr(&p.value, &t.value, b)
            }
            (Stmt::AugAssign(p), Stmt::AugAssign(t)) => {
                p.op == t.op
                    && self.expr(&p.target, &t.target, b)
                    && self.expr(&p.value, &t.value, b)
            }
            (Stmt::AnnAssign(p), Stmt::AnnAssign(t)) => {
                p.simple == t.simple
                    && self.expr(&p.target, &t.target, b)
                    && self.expr(&p.annotation, &t.annotation, b)
                    && self.opt(p.value.as_deref(), t.value.as_deref(), b)
            }
            (Stmt::Return(p), Stmt::Return(t)) => {
                self.opt(p.value.as_deref(), t.value.as_deref(), b)
            }
            (Stmt::Raise(p), Stmt::Raise(t)) => {
                self.opt(p.exc.as_deref(), t.exc.as_deref(), b)
                    && self.opt(p.cause.as_deref(), t.cause.as_deref(), b)
            }
            (Stmt::Assert(p), Stmt::Assert(t)) => {
                self.expr(&p.test, &t.test, b) && self.opt(p.msg.as_deref(), t.msg.as_deref(), b)
            }
            (Stmt::Delete(p), Stmt::Delete(t)) => self.all(&p.targets, &t.targets, b),
            _ => false,
        }
    }

    fn bind<'t>(&self, b: &mut Bindings<'t>, var: &Var, value: Bound<'t>) -> bool {
        let Some(slot) = var.slot else { return true };
        match &b.slots[slot] {
            Some(existing) => same(existing, &value),
            None => {
                if let Some(Some(check)) = self.checks.get(slot)
                    && check.admits(&value).is_err()
                {
                    return false;
                }
                b.slots[slot] = Some(value);
                true
            }
        }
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
            Some(var) => self.bind(b, var, Bound::Ident(t)),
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
            // A starred element binds too; the template decides where it may
            // be written (`crate::splat`).
            return self.bind(b, var, Bound::Node(t));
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
                // `f(k=1, *a)` evaluates `1` first, and any re-rendering puts
                // positional arguments first.
                if let Some(first) = t.arguments.keywords.first()
                    && t.arguments.args.iter().any(|a| a.start() > first.start())
                {
                    b.reordered = true;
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
                        Some(&t.arguments),
                        b,
                    );
                }
                self.keywords(&p.arguments.keywords, &t.arguments, b)
                    && self.seq(
                        &p.arguments.args,
                        &t.arguments.args,
                        &[],
                        Some(&t.arguments),
                        b,
                    )
            }
            (Expr::List(p), Expr::List(t)) => self.seq(&p.elts, &t.elts, &[], None, b),
            (Expr::Tuple(p), Expr::Tuple(t)) => self.seq(&p.elts, &t.elts, &[], None, b),
            (Expr::Set(p), Expr::Set(t)) => self.seq(&p.elts, &t.elts, &[], None, b),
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
        call: Option<&'t Arguments>,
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
                    call,
                };
                if self.bind(&mut trial, var, run)
                    && self.seq(rest, &ts[k..], tail, call, &mut trial)
                {
                    *b = trial;
                    return true;
                }
            }
            return false;
        }
        let Some((t, trest)) = ts.split_first() else {
            return false;
        };
        self.expr(p, t, b) && self.seq(rest, trest, tail, call, b)
    }

    /// Keyword arguments match by name, in any order: they are a mapping, and
    /// `f(a=1, b=2)` and `f(b=2, a=1)` are the same call to anyone asking where
    /// `f` is called with `a`. `**x` unpackings keep their relative order. A
    /// keyword the pattern does not name fails the match unless the pattern
    /// has a `**` metavariable to take it.
    fn keywords<'t>(&self, ps: &[Keyword], call: &'t Arguments, b: &mut Bindings<'t>) -> bool {
        let ts = &call.keywords[..];
        let mut used = vec![false; ts.len()];
        let mut rest = None;
        let mut next_unpack = 0;
        // Which target each pattern keyword took, in pattern order; `None`
        // stands for whatever the `**` metavariable takes.
        let mut order: Vec<Option<usize>> = Vec::with_capacity(ps.len());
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
                    order.push(Some(j));
                }
                None => {
                    if let Some(var) = self.pattern.var_at(&kw.value)
                        && var.arity == Arity::Keywords
                    {
                        rest = Some(var);
                        order.push(None);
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
                    order.push(Some(j));
                }
            }
        }
        let left: Vec<usize> = (0..ts.len()).filter(|&j| !used[j]).collect();
        let sequence: Vec<usize> = order
            .iter()
            .flat_map(|o| match o {
                Some(j) => vec![*j],
                None => left.clone(),
            })
            .collect();
        if sequence.windows(2).any(|w| w[0] > w[1]) {
            b.reordered = true;
        }
        match rest {
            Some(var) => self.bind(
                b,
                var,
                Bound::Keywords {
                    left: left.iter().map(|&j| &ts[j]).collect(),
                    call,
                },
            ),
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

    fn first_expr(parsed: &ruff_python_parser::Parsed<ModModule>) -> &Expr {
        let Stmt::Expr(stmt) = &parsed.syntax().body[0] else {
            panic!("an expression")
        };
        &stmt.value
    }

    /// What `$NAME` binds against the first statement of `src`, as text.
    fn captured(pattern: &str, src: &str, slot: usize) -> String {
        let pattern = Pattern::prepare(pattern).expect("valid");
        let parsed = ruff_python_parser::parse_module(src).expect("parses");
        let b = match_at(&pattern, Node::Expr(first_expr(&parsed))).expect("matches");
        let Span::At(span) = b.get(slot).expect("bound").span(parsed.tokens()) else {
            panic!("a span")
        };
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
        // Its elements' own parentheses come along; the call's never do.
        assert_eq!(captured("f($X, *$A)", "f(1, (2), (3))", 1), "(2), (3)");
        assert_eq!(captured("f(*$A)", "f((2))", 0), "(2)");
        assert_eq!(captured("[$X, *$A]", "[1, (2)]", 1), "(2)");
    }

    /// A keyword rest whose parts another argument separates has no one span:
    /// splicing a cover would carry the named argument along twice.
    #[test]
    fn a_keyword_rest_split_by_a_named_keyword_is_scattered() {
        let pattern = Pattern::prepare("f(a=$A, **$K)").expect("valid");
        let cases = [
            ("f(c=3, a=1, d=4)", None),
            ("f(a=1, c=3, d=4)", Some("c=3, d=4")),
            ("f(a=1)", Some("")),
        ];
        for (src, want) in cases {
            let parsed = ruff_python_parser::parse_module(src).expect("parses");
            let b = match_at(&pattern, Node::Expr(first_expr(&parsed))).expect("matches");
            let got = match b.get(1).expect("bound").span(parsed.tokens()) {
                Span::At(r) => Some(&src[r]),
                Span::Empty => Some(""),
                Span::Scattered => None,
            };
            assert_eq!(got, want, "{src}");
        }
    }

    /// Reordering is recorded wherever a re-rendering would change what
    /// evaluates first, and nowhere else.
    #[test]
    fn keyword_order_is_recorded() {
        let cases = [
            ("f(a=$A, b=$B)", "f(a=1, b=2)", false),
            ("f(a=$A, b=$B)", "f(b=2, a=1)", true),
            ("f(a=$A, **$K)", "f(a=1, c=3)", false),
            ("f(a=$A, **$K)", "f(c=3, a=1)", true),
            ("f(*$A)", "f(k=1, *a)", true),
            ("f(*$A)", "f(1, k=2)", false),
        ];
        for (pattern, src, want) in cases {
            let p = Pattern::prepare(pattern).expect("valid");
            let parsed = ruff_python_parser::parse_module(src).expect("parses");
            let b = match_at(&p, Node::Expr(first_expr(&parsed))).expect("matches");
            assert_eq!(b.reordered(), want, "{pattern} over {src}");
        }
    }

    /// A plain capture binds a starred element (`*xs`) as one node, as Ruby's
    /// `$A` binds a splat; where it may be written is the template's question.
    /// A `**kw` is a keyword argument, which a positional capture never takes.
    #[test]
    fn a_single_capture_binds_a_starred_element() {
        let cases = [
            ("f($A)", "f(*xs)", true),
            ("f(_)", "f(*xs)", true),
            ("[$A, $B]", "[*a, b]", true),
            ("($A, $B)", "(a, *b)", true),
            ("{$A}", "{*a}", true),
            ("f($A)", "f(**kw)", false),
            ("f($A)", "f(k=1)", false),
            ("f(*$A)", "f(*xs)", true),
            ("f(*_, $B)", "f(*a, b)", true),
            ("f($A)", "f(a)", true),
        ];
        for (pattern, src, want) in cases {
            let p = Pattern::prepare(pattern).expect("valid");
            let parsed = ruff_python_parser::parse_module(src).expect("parses");
            let (hits, _) = hits(&p, &parsed, &[], false);
            assert_eq!(!hits.is_empty(), want, "{pattern} over {src}");
        }
        assert_eq!(captured("f($A)", "f(*xs)", 0), "*xs");
    }

    /// `last_link:` reads the same as in Ruby: a `.` or `[` after the match
    /// makes it chained; an operator or a call's argument does not.
    #[test]
    fn last_link_tells_a_chain_end_from_a_receiver() {
        let cases = [
            ("s.to_return()\n", true),
            ("x = s.to_return()\n", true),
            ("f(s.to_return())\n", true),
            ("s.to_return() + 1\n", true),
            ("s.to_return().then()\n", false),
            ("s.to_return()[0]\n", false),
            ("s.to_return().x = 1\n", false),
            ("(s.to_return()).then()\n", false),
        ];
        let p = Pattern::prepare("$S.to_return()").expect("valid");
        for (src, is_last) in cases {
            let parsed = ruff_python_parser::parse_module(src).expect("parses");
            let (last, _) = hits_where(&p, &parsed, &[], Some(true), false);
            let (inner, _) = hits_where(&p, &parsed, &[], Some(false), false);
            assert_eq!(
                last.len(),
                usize::from(is_last),
                "last_link: true on {src:?}"
            );
            assert_eq!(
                inner.len(),
                usize::from(!is_last),
                "last_link: false on {src:?}"
            );
        }
    }

    /// An attribute match that is called stands for the call: chained when the
    /// call is, and calling the call's result is a link, Ruby's `.()`.
    #[test]
    fn last_link_reads_a_called_attribute_as_its_call() {
        let cases = [
            ("s.to_return\n", true),
            ("s.to_return(1)\n", true),
            ("x = s.to_return(1)\n", true),
            ("s.to_return(1).times(2)\n", false),
            ("s.to_return(1)[0]\n", false),
            ("s.to_return(1)()\n", false),
            ("(s.to_return)(1).then\n", false),
            ("f(s.to_return).then\n", true),
        ];
        let p = Pattern::prepare("$S.to_return").expect("valid");
        for (src, is_last) in cases {
            let parsed = ruff_python_parser::parse_module(src).expect("parses");
            let (last, _) = hits_where(&p, &parsed, &[], Some(true), false);
            let (inner, _) = hits_where(&p, &parsed, &[], Some(false), false);
            assert_eq!(last.len(), usize::from(is_last), "true on {src:?}");
            assert_eq!(inner.len(), usize::from(!is_last), "false on {src:?}");
        }
    }

    /// A check runs inside the backtracking: a declined split is retried.
    #[test]
    fn a_check_drives_backtracking() {
        let p = Pattern::prepare("f(*$A, $X, *$B)").expect("valid");
        let slot = p.slot("X").expect("bound");
        let mut checks: Vec<Option<Check>> = (0..p.slots()).map(|_| None).collect();
        checks[slot] = Some(Check {
            name: Some(vec!["b".to_string()]),
            ..Check::default()
        });
        let parsed = ruff_python_parser::parse_module("f(a, b, c)\n").expect("parses");
        let (hits, _) = hits(&p, &parsed, &checks, false);
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].bindings.get(slot).and_then(Bound::identifier),
            Some("b")
        );
    }
}
