//! Python pattern preparation: metavariable scanning, substitution, validation.
//!
//! The spelling is D32's, so an agent learns one: `$NAME` binds a node, `*$NAME`
//! a run, `_` and `*_` match without binding. `**$NAME` / `**_` bind the
//! keyword arguments a call has beyond the ones the pattern names. As in D18,
//! each metavariable becomes a placeholder identifier before ruff sees the
//! pattern, and the placeholder is recognised in the tree afterwards.

use ruff_python_ast::token::TokenKind;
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
    /// Not a Python expression at all.
    Syntax(String),
    /// A statement -- `def`, `class`, an assignment. Not silently read as
    /// something else: only expressions are matched in this step.
    Statement,
    /// Well-formed, but a metavariable sits where the matcher cannot honour it.
    Unsupported(String),
}

impl std::fmt::Display for PatternError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PatternError::Syntax(e) => write!(f, "not a Python expression: {e}"),
            PatternError::Statement => write!(
                f,
                "a Python pattern must be a single expression -- statements (`def`, `class`, \
                 assignments, `import` ...) are not supported yet"
            ),
            PatternError::Unsupported(why) => write!(f, "{why}"),
        }
    }
}

/// A prepared pattern: placeholder-substituted source and its parsed root.
///
/// Owned and `Sync`, so one prepared pattern serves every worker thread.
#[derive(Debug)]
pub(crate) struct Pattern {
    source: String,
    root: Expr,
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

        let root = match parse_expression(&source) {
            Ok(parsed) => *parsed.into_syntax().body,
            Err(e) => {
                let statement = parse_module(&source)
                    .is_ok_and(|m| !matches!(m.syntax().body.as_slice(), [Stmt::Expr(_)]));
                return Err(if statement {
                    PatternError::Statement
                } else {
                    PatternError::Syntax(e.error.to_string())
                });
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

    pub(crate) fn root(&self) -> &Expr {
        &self.root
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
        Validator {
            pattern: self,
            seen: &mut seen,
        }
        .expr(&self.root)?;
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
    let parsed = parse_unchecked(source, ParseOptions::from(Mode::Expression));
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
    fn refusals_name_the_problem() {
        let cases: &[(&str, &str)] = &[
            ("def f(): pass", "statements"),
            ("x = 1", "statements"),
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
