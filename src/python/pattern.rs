//! Python pattern preparation: metavariable scanning, substitution, validation.
//!
//! The spelling is D32's, so an agent learns one: `$NAME` binds a node, `*$NAME`
//! a run, `_` and `*_` match without binding. `**$NAME` / `**_` bind the
//! keyword arguments a call has beyond the ones the pattern names. As in D18,
//! each metavariable becomes a placeholder identifier before ruff sees the
//! pattern, and the placeholder is recognised in the tree afterwards.

use ruff_python_ast::comparable::{ComparableExpr, ComparableStmt};
use ruff_python_ast::token::TokenKind;
use ruff_python_ast::visitor::source_order::SourceOrderVisitor;
use ruff_python_ast::{Expr, Stmt};
use ruff_python_parser::{Mode, ParseOptions, parse_expression, parse_module, parse_unchecked};
use ruff_text_size::{Ranged, TextRange};
use std::collections::HashMap;

/// Every placeholder starts with this; a pattern containing it is refused, so
/// a placeholder can never be confused with something the author wrote.
const PREFIX: &str = "__rwr_";

/// How many nodes a metavariable stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Arity {
    /// `$NAME` / `_`.
    One,
    /// `*$NAME` / `*_` -- a run of positional elements.
    Many,
    /// `**$NAME` / `**_` -- the keyword arguments the pattern does not name.
    Keywords,
}

/// One metavariable occurrence, after substitution.
#[derive(Debug, Clone)]
pub(crate) struct Var {
    /// Binding slot shared by every occurrence of one name; `None` when anonymous.
    pub(crate) slot: Option<usize>,
    pub(crate) arity: Arity,
    /// The capture name, sigil and `$` excluded; `None` when anonymous.
    pub(crate) name: Option<String>,
    /// The placeholder in the substituted source. Its sigil, if any, sits
    /// immediately before it as Python's own `*` / `**`.
    pub(crate) at: TextRange,
    /// As written, sigil included, for diagnostics.
    text: String,
}

/// A metavariable found by the lexical scan, in the pattern as written.
#[derive(Debug, Clone)]
struct Scanned {
    name: Option<String>,
    arity: Arity,
    /// The sigil's start: what a diagnostic quotes.
    sigil_start: usize,
    /// The binder (`$NAME` or `_`), which is what substitution replaces. The
    /// sigil stays in the source as Python's own `*` / `**`.
    start: usize,
    end: usize,
}

/// Why a pattern cannot be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PatternError {
    /// Neither a Python expression nor a statement.
    Syntax(String),
    /// A statement where only an expression is taken. Not silently read as
    /// something else.
    Statement,
    /// Well-formed, but a metavariable sits where the matcher cannot honour it.
    Unsupported(String),
}

impl std::fmt::Display for PatternError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PatternError::Syntax(e) => write!(f, "not valid Python: {e}"),
            PatternError::Statement => write!(
                f,
                "a Python pattern must be a single expression -- statements (`def`, `class`, \
                 assignments, `import` ...) are not supported yet"
            ),
            PatternError::Unsupported(why) => write!(f, "{why}"),
        }
    }
}

/// What a pattern is: an expression, or one simple statement.
#[derive(Debug)]
pub(crate) enum Root {
    Expr(Expr),
    Stmt(Stmt),
}

impl Root {
    /// Walk the root with `visitor`, whichever kind it is.
    pub(crate) fn walk<'a>(&'a self, visitor: &mut impl SourceOrderVisitor<'a>) {
        match self {
            Root::Expr(e) => visitor.visit_expr(e),
            Root::Stmt(s) => visitor.visit_stmt(s),
        }
    }

    /// Location-free structural equality.
    pub(crate) fn same(&self, other: &Root) -> bool {
        match (self, other) {
            (Root::Expr(a), Root::Expr(b)) => ComparableExpr::from(a) == ComparableExpr::from(b),
            (Root::Stmt(a), Root::Stmt(b)) => ComparableStmt::from(a) == ComparableStmt::from(b),
            _ => false,
        }
    }
}

/// A prepared pattern: placeholder-substituted source and its parsed root.
///
/// Owned and `Sync`, so one prepared pattern serves every worker thread.
#[derive(Debug)]
pub(crate) struct Pattern {
    source: String,
    root: Root,
    vars: Vec<Var>,
    slots: usize,
}

impl Pattern {
    pub(crate) fn prepare(pattern: &str) -> Result<Pattern, PatternError> {
        if pattern.contains(PREFIX) {
            return Err(PatternError::Unsupported(format!(
                "`{PREFIX}` is reserved for rwr's placeholders"
            )));
        }
        let mut scanned = scan(pattern);
        let (mut source, mut ranges) = substitute(pattern, &scanned);
        // A `_` or `$X` inside a string or comment is text, not a metavariable:
        // `"_".join(parts)` must match the literal `"_"`.
        let keep = outside_strings(&source, &ranges);
        if keep.iter().any(|k| !k) {
            let mut k = keep.iter();
            scanned.retain(|_| *k.next().unwrap_or(&true));
            (source, ranges) = substitute(pattern, &scanned);
        }

        // An expression first, so every expression pattern means what it did.
        let root = match parse_expression(&source) {
            Ok(parsed) => Root::Expr(*parsed.into_syntax().body),
            Err(e) => {
                let syntax = || PatternError::Syntax(e.error.to_string());
                // The module's error: an expression's complaint about a
                // statement keyword would miss the point.
                let module =
                    parse_module(&source).map_err(|m| PatternError::Syntax(m.error.to_string()))?;
                let mut body = module.into_syntax().body;
                match body.len() {
                    0 => return Err(syntax()),
                    1 => {}
                    _ => {
                        return Err(PatternError::Unsupported(
                            "a Python pattern must be one statement -- a sequence of statements \
                             is not supported"
                                .to_string(),
                        ));
                    }
                }
                let stmt = body.remove(0);
                if matches!(stmt, Stmt::Expr(_)) {
                    // Not an expression alone (`yield x`), so not one here.
                    return Err(syntax());
                }
                if is_compound(&stmt) {
                    return Err(PatternError::Unsupported(
                        "compound statements (`def`, `class`, `if`, `try`, `with`, `for` ...) are \
                         not supported in Python patterns yet -- a pattern is one expression or \
                         one simple statement"
                            .to_string(),
                    ));
                }
                Root::Stmt(stmt)
            }
        };

        let mut slot_of: HashMap<&str, usize> = HashMap::new();
        let vars: Vec<Var> = scanned
            .iter()
            .zip(&ranges)
            .map(|(s, at)| {
                let slot = s.name.as_deref().map(|n| {
                    let next = slot_of.len();
                    *slot_of.entry(n).or_insert(next)
                });
                Var {
                    slot,
                    arity: s.arity,
                    name: s.name.clone(),
                    at: *at,
                    text: pattern[s.sigil_start..s.end].to_string(),
                }
            })
            .collect();
        let slots = slot_of.len();

        let pattern = Pattern {
            source,
            root,
            vars,
            slots,
        };
        pattern.validate()?;
        Ok(pattern)
    }

    pub(crate) fn root(&self) -> &Root {
        &self.root
    }

    /// The root statement, for a statement pattern.
    pub(crate) fn stmt(&self) -> Option<&Stmt> {
        match &self.root {
            Root::Stmt(s) => Some(s),
            Root::Expr(_) => None,
        }
    }

    /// This pattern, where the caller takes only an expression.
    pub(crate) fn require_expression(self) -> Result<Pattern, PatternError> {
        match self.root {
            Root::Expr(_) => Ok(self),
            Root::Stmt(_) => Err(PatternError::Statement),
        }
    }

    /// The pattern with every metavariable replaced by its placeholder.
    pub(crate) fn source(&self) -> &str {
        &self.source
    }

    /// Every metavariable occurrence, in source order.
    pub(crate) fn vars(&self) -> &[Var] {
        &self.vars
    }

    /// The binding slot of the capture called `name`, sigil excluded.
    pub(crate) fn slot(&self, name: &str) -> Option<usize> {
        self.vars
            .iter()
            .find(|v| v.name.as_deref() == Some(name))
            .and_then(|v| v.slot)
    }

    pub(crate) fn slots(&self) -> usize {
        self.slots
    }

    /// Whether a subtree of the pattern holds any metavariable. Read from the
    /// substituted text: a placeholder is an identifier no author can write.
    pub(crate) fn has_meta(&self, range: TextRange) -> bool {
        self.source[range].contains(PREFIX)
    }

    /// The metavariable an identifier stands for, if it is a placeholder.
    pub(crate) fn var(&self, ident: &str) -> Option<&Var> {
        ident
            .strip_prefix(PREFIX)
            .and_then(|i| i.parse::<usize>().ok())
            .and_then(|i| self.vars.get(i))
    }

    /// The metavariable an expression *is*, when it is a bare placeholder.
    pub(crate) fn var_at(&self, e: &Expr) -> Option<&Var> {
        match e {
            Expr::Name(n) => self.var(n.id.as_str()),
            _ => None,
        }
    }

    /// The `*$NAME` run a sequence element is, if any.
    pub(crate) fn run_at(&self, e: &Expr) -> Option<&Var> {
        match e {
            Expr::Starred(s) => self.var_at(&s.value).filter(|v| v.arity == Arity::Many),
            _ => None,
        }
    }

    /// Refuse, up front, a metavariable the matcher would not honour exactly.
    fn validate(&self) -> Result<(), PatternError> {
        let mut seen = vec![false; self.vars.len()];
        let mut validator = Validator {
            pattern: self,
            seen: &mut seen,
        };
        match &self.root {
            Root::Expr(e) => validator.expr(e)?,
            Root::Stmt(s) => validator.stmt(s)?,
        }
        if let Some(i) = seen.iter().position(|s| !s) {
            return Err(PatternError::Unsupported(format!(
                "`{}` sits where a Python pattern cannot match a metavariable yet -- a keyword \
                 argument's name, a lambda parameter, or another non-expression position",
                self.vars[i].text
            )));
        }
        Ok(())
    }
}

struct Validator<'a> {
    pattern: &'a Pattern,
    seen: &'a mut [bool],
}

impl Validator<'_> {
    fn index(&self, ident: &str) -> Option<usize> {
        ident
            .strip_prefix(PREFIX)
            .and_then(|i| i.parse::<usize>().ok())
    }

    /// A placeholder standing as a single node.
    fn one(&mut self, ident: &str) -> Result<(), PatternError> {
        let Some(i) = self.index(ident) else {
            return Ok(());
        };
        let var = &self.pattern.vars[i];
        match var.arity {
            Arity::One => {
                self.seen[i] = true;
                Ok(())
            }
            Arity::Many => Err(PatternError::Unsupported(format!(
                "`{}` is a run, which can stand only as an element of a call's arguments, a \
                 list, a tuple or a set -- for multiplication, put a space after the `*`",
                var.text
            ))),
            Arity::Keywords => Err(PatternError::Unsupported(format!(
                "`{}` can stand only among a call's keyword arguments",
                var.text
            ))),
        }
    }

    fn opt(&mut self, e: Option<&Expr>) -> Result<(), PatternError> {
        e.map_or(Ok(()), |e| self.expr(e))
    }

    fn seq(&mut self, elts: &[Expr]) -> Result<(), PatternError> {
        for e in elts {
            if let Expr::Starred(s) = e
                && let Expr::Name(n) = s.value.as_ref()
                && let Some(i) = self.index(n.id.as_str())
                && self.pattern.vars[i].arity == Arity::Many
            {
                self.seen[i] = true;
                continue;
            }
            self.expr(e)?;
        }
        Ok(())
    }

    fn unsupported(&self, e: &Expr, what: &str) -> Result<(), PatternError> {
        if self.pattern.has_meta(e.range()) {
            return Err(PatternError::Unsupported(format!(
                "a metavariable inside {what} is not supported in Python patterns yet"
            )));
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), PatternError> {
        match s {
            Stmt::Assign(a) => {
                a.targets.iter().try_for_each(|t| self.expr(t))?;
                self.expr(&a.value)
            }
            Stmt::AugAssign(a) => {
                self.expr(&a.target)?;
                self.expr(&a.value)
            }
            Stmt::AnnAssign(a) => {
                self.expr(&a.target)?;
                self.expr(&a.annotation)?;
                self.opt(a.value.as_deref())
            }
            Stmt::Return(r) => self.opt(r.value.as_deref()),
            Stmt::Raise(r) => {
                self.opt(r.exc.as_deref())?;
                self.opt(r.cause.as_deref())
            }
            Stmt::Assert(a) => {
                self.expr(&a.test)?;
                self.opt(a.msg.as_deref())
            }
            Stmt::Delete(d) => d.targets.iter().try_for_each(|t| self.expr(t)),
            Stmt::Pass(_) | Stmt::Break(_) | Stmt::Continue(_) => Ok(()),
            Stmt::Import(_) | Stmt::ImportFrom(_) => self.literal_only(s, "an `import` statement"),
            Stmt::Global(_) => self.literal_only(s, "a `global` statement"),
            Stmt::Nonlocal(_) => self.literal_only(s, "a `nonlocal` statement"),
            Stmt::TypeAlias(_) => self.literal_only(s, "a `type` statement"),
            _ => self.literal_only(s, "this statement"),
        }
    }

    /// A statement matched only as written, compared with `ComparableStmt`.
    fn literal_only(&self, s: &Stmt, what: &str) -> Result<(), PatternError> {
        if self.pattern.has_meta(s.range()) {
            return Err(PatternError::Unsupported(format!(
                "a metavariable inside {what} is not supported in Python patterns yet -- write it \
                 out literally"
            )));
        }
        Ok(())
    }

    fn expr(&mut self, e: &Expr) -> Result<(), PatternError> {
        match e {
            Expr::Name(n) => self.one(n.id.as_str()),
            Expr::Attribute(a) => {
                self.expr(&a.value)?;
                self.one(a.attr.as_str())
            }
            Expr::Call(c) => {
                self.expr(&c.func)?;
                self.seq(&c.arguments.args)?;
                let mut rest = 0;
                for kw in &c.arguments.keywords {
                    if kw.arg.is_none()
                        && let Expr::Name(n) = &kw.value
                        && let Some(i) = self.index(n.id.as_str())
                        && self.pattern.vars[i].arity == Arity::Keywords
                    {
                        self.seen[i] = true;
                        rest += 1;
                        continue;
                    }
                    // A placeholder keyword *name* is left unseen, and refused.
                    self.expr(&kw.value)?;
                }
                if rest > 1 {
                    return Err(PatternError::Unsupported(
                        "a call can carry at most one `**` metavariable".to_string(),
                    ));
                }
                Ok(())
            }
            Expr::List(l) => self.seq(&l.elts),
            Expr::Tuple(t) => self.seq(&t.elts),
            Expr::Set(s) => self.seq(&s.elts),
            Expr::Starred(s) => self.expr(&s.value),
            Expr::Subscript(s) => {
                self.expr(&s.value)?;
                self.expr(&s.slice)
            }
            Expr::Slice(s) => {
                self.opt(s.lower.as_deref())?;
                self.opt(s.upper.as_deref())?;
                self.opt(s.step.as_deref())
            }
            Expr::BinOp(b) => {
                self.expr(&b.left)?;
                self.expr(&b.right)
            }
            Expr::UnaryOp(u) => self.expr(&u.operand),
            Expr::BoolOp(b) => b.values.iter().try_for_each(|v| self.expr(v)),
            Expr::Compare(c) => c.operands.iter().try_for_each(|v| self.expr(v)),
            Expr::Dict(d) => d.items.iter().try_for_each(|item| {
                self.opt(item.key.as_ref())?;
                self.expr(&item.value)
            }),
            Expr::If(i) => {
                self.expr(&i.test)?;
                self.expr(&i.body)?;
                self.expr(&i.orelse)
            }
            Expr::Await(a) => self.expr(&a.value),
            Expr::Named(n) => {
                self.expr(&n.target)?;
                self.expr(&n.value)
            }
            Expr::Yield(y) => self.opt(y.value.as_deref()),
            Expr::YieldFrom(y) => self.expr(&y.value),
            Expr::Lambda(l) => {
                if let Some(params) = &l.parameters
                    && self.pattern.has_meta(params.range())
                {
                    return Err(PatternError::Unsupported(
                        "a metavariable in a lambda's parameters is not supported in Python \
                         patterns yet"
                            .to_string(),
                    ));
                }
                self.expr(&l.body)
            }
            Expr::ListComp(_) | Expr::SetComp(_) | Expr::DictComp(_) | Expr::Generator(_) => {
                self.unsupported(e, "a comprehension")
            }
            Expr::FString(_) | Expr::TString(_) => self.unsupported(e, "an f-string"),
            Expr::IpyEscapeCommand(_) => self.unsupported(e, "an IPython escape"),
            Expr::StringLiteral(_)
            | Expr::BytesLiteral(_)
            | Expr::NumberLiteral(_)
            | Expr::BooleanLiteral(_)
            | Expr::NoneLiteral(_)
            | Expr::EllipsisLiteral(_) => Ok(()),
        }
    }
}

/// A statement with a body of statements.
fn is_compound(s: &Stmt) -> bool {
    matches!(
        s,
        Stmt::FunctionDef(_)
            | Stmt::ClassDef(_)
            | Stmt::If(_)
            | Stmt::While(_)
            | Stmt::For(_)
            | Stmt::With(_)
            | Stmt::Try(_)
            | Stmt::Match(_)
    )
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// Metavariables in pattern source, in order. Pure lexical scanning; strings
/// are sorted out afterwards with ruff's own tokens.
fn scan(pattern: &str) -> Vec<Scanned> {
    let b = pattern.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let stars = b[i..].iter().take(2).take_while(|c| **c == b'*').count();
        let j = i + stars;
        if let Some((name, end)) = binder(b, j) {
            let arity = match stars {
                0 => Arity::One,
                1 => Arity::Many,
                _ => Arity::Keywords,
            };
            out.push(Scanned {
                name,
                arity,
                sigil_start: i,
                start: j,
                end,
            });
            i = end;
        } else if is_ident(b[i]) {
            // A whole identifier at once, so the `_` in `foo_bar` or `1_000`
            // is never seen alone.
            while i < b.len() && is_ident(b[i]) {
                i += 1;
            }
        } else {
            i += stars.max(1);
        }
    }
    out
}

/// `_` or `$NAME` at `j`: the capture name (`None` when anonymous) and the end.
fn binder(b: &[u8], j: usize) -> Option<(Option<String>, usize)> {
    match b.get(j)? {
        b'_' if !b.get(j + 1).is_some_and(|c| is_ident(*c)) => Some((None, j + 1)),
        b'$' if b.get(j + 1).is_some_and(u8::is_ascii_uppercase) => {
            let mut k = j + 1;
            while b
                .get(k)
                .is_some_and(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
            {
                k += 1;
            }
            Some((Some(String::from_utf8_lossy(&b[j + 1..k]).into_owned()), k))
        }
        _ => None,
    }
}

/// The pattern with each binder replaced by its placeholder, and where each
/// placeholder landed.
fn substitute(pattern: &str, scanned: &[Scanned]) -> (String, Vec<TextRange>) {
    let mut out = String::with_capacity(pattern.len() + scanned.len() * 8);
    let mut ranges = Vec::with_capacity(scanned.len());
    let mut at = 0;
    for (i, s) in scanned.iter().enumerate() {
        out.push_str(&pattern[at..s.start]);
        let start = out.len();
        out.push_str(PREFIX);
        out.push_str(&i.to_string());
        ranges.push(TextRange::new(
            u32::try_from(start).unwrap_or(u32::MAX).into(),
            u32::try_from(out.len()).unwrap_or(u32::MAX).into(),
        ));
        at = s.end;
    }
    out.push_str(&pattern[at..]);
    (out, ranges)
}

/// For each placeholder, whether it stands outside any string or comment.
///
/// Tokenised leniently, so a pattern that does not parse still gets its
/// strings recognised and fails later with ruff's own message.
fn outside_strings(source: &str, ranges: &[TextRange]) -> Vec<bool> {
    let parsed = parse_unchecked(source, ParseOptions::from(Mode::Module));
    let tokens = parsed.tokens();
    ranges
        .iter()
        .map(|r| {
            !tokens.iter().any(|t| {
                t.range().contains(r.start())
                    && matches!(
                        t.kind(),
                        TokenKind::String
                            | TokenKind::FStringMiddle
                            | TokenKind::TStringMiddle
                            | TokenKind::Comment
                    )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(p: &str) -> Pattern {
        Pattern::prepare(p).unwrap_or_else(|e| panic!("{p}: {e}"))
    }

    #[test]
    fn scans_the_four_spellings_and_keyword_rest() {
        type Want<'a> = &'a [(Option<&'a str>, Arity)];
        let cases: &[(&str, Want<'_>)] = &[
            ("$X", &[(Some("X"), Arity::One)]),
            ("f(*$ARGS)", &[(Some("ARGS"), Arity::Many)]),
            ("f(_, *_)", &[(None, Arity::One), (None, Arity::Many)]),
            ("f(**$KW)", &[(Some("KW"), Arity::Keywords)]),
            // Not metavariables: part of an identifier, a number, a lowercase `$`.
            ("foo_bar + _x + 1_000 + $x", &[]),
        ];
        for (pattern, want) in cases {
            let got: Vec<_> = scan(pattern)
                .into_iter()
                .map(|s| (s.name, s.arity))
                .collect();
            let want: Vec<_> = want
                .iter()
                .map(|(n, a)| (n.map(str::to_string), *a))
                .collect();
            assert_eq!(got, want, "{pattern}");
        }
    }

    #[test]
    fn a_metavariable_spelling_inside_a_string_is_text() {
        let p = prepared(r#""_".join($X)"#);
        assert_eq!(p.vars.len(), 1, "only $X is a metavariable");
        assert!(p.source.starts_with(r#""_".join("#));
    }

    #[test]
    fn repeated_names_share_a_slot() {
        let p = prepared("$A + $B + $A");
        assert_eq!(p.slots(), 2);
        assert_eq!(p.vars[0].slot, p.vars[2].slot);
    }

    #[test]
    fn one_simple_statement_is_a_pattern() {
        for p in [
            "return None",
            "$V = None",
            "$A, *$B = $X",
            "$X += 1",
            "x: $T = $V",
            "raise $E from None",
            "assert $X == $Y, $M",
            "del $X[$K]",
            "pass",
            "break",
            "from widgets.old import Widget",
            "global x",
        ] {
            assert!(prepared(p).stmt().is_some(), "{p}");
        }
        // An expression stays an expression, so every existing pattern means
        // what it did.
        assert!(prepared("f($X)").stmt().is_none());
    }

    #[test]
    fn a_statement_pattern_is_not_an_expression_pattern() {
        assert_eq!(
            prepared("x = $V").require_expression().err(),
            Some(PatternError::Statement)
        );
        assert!(prepared("f($X)").require_expression().is_ok());
    }

    #[test]
    fn refusals_name_the_problem() {
        let cases: &[(&str, &str)] = &[
            ("def f(): pass", "compound statements"),
            ("if $X:\n    pass", "compound statements"),
            ("x = 1\ny = 2", "one statement"),
            ("x = 1; y = 2", "one statement"),
            ("from $M import x", "`import` statement"),
            ("import $M", "`import` statement"),
            ("global $X", "`global` statement"),
            ("type $T = int", "`type` statement"),
            ("del *$X", "not valid Python"),
            ("[$X for y in z]", "comprehension"),
            ("f\"{$X}\"", "f-string"),
            ("lambda $X: 1", "lambda's parameters"),
            ("f($K=1)", "keyword argument's name"),
            ("a *$B", "is a run"),
            ("{**$K}", "keyword arguments"),
            ("f(**_, **$K)", "at most one"),
            ("__rwr_0", "reserved"),
        ];
        for (pattern, needle) in cases {
            let e = Pattern::prepare(pattern).expect_err(pattern).to_string();
            assert!(e.contains(needle), "{pattern}: {e}");
        }
    }

    /// Pins the premise that a statement pattern reads as a fragment of a
    /// function body inside a loop: ruff, like `ast.parse`, builds these at
    /// module level and leaves the context check to the compiler.
    #[test]
    fn context_bound_statements_parse_alone_as_they_do_in_context() {
        use ruff_python_ast::comparable::ComparableStmt;
        for stmt in ["return x", "break", "continue", "nonlocal x"] {
            let alone = parse_module(stmt).unwrap_or_else(|e| panic!("{stmt}: {e}"));
            let source = format!(
                "def f():\n    x = 1\n    def g():\n        for y in z:\n            {stmt}\n"
            );
            let inside = parse_module(&source).expect("in context");
            let Stmt::FunctionDef(f) = &inside.syntax().body[0] else {
                panic!("def")
            };
            let Stmt::FunctionDef(g) = &f.body[1] else {
                panic!("def")
            };
            let Stmt::For(l) = &g.body[0] else {
                panic!("for")
            };
            assert_eq!(
                ComparableStmt::from(&alone.syntax().body[0]),
                ComparableStmt::from(&l.body[0]),
                "{stmt}"
            );
        }
    }

    #[test]
    fn a_syntax_error_is_not_a_statement() {
        assert!(matches!(
            Pattern::prepare("f(("),
            Err(PatternError::Syntax(_))
        ));
    }
}
