//! Python rewrites: rendering a template at a match, and splicing it in.
//!
//! **The splice range is the matched node's own range** (D132's effective
//! range). A statement's runs from its first token to its last, so a `;`
//! sibling and a trailing comment stay. A statement template replaces an
//! expression only where it is a whole statement, and then replaces that
//! statement. ruff's expression range excludes enclosing
//! parentheses, so `(a + b)` keeps its parentheses whatever replaces `a + b`,
//! and no splice can unbalance or double them. rwr adds parentheses of its own
//! in exactly one case: when a reparse proves the bare text binds differently
//! where it lands (`x.add(y) * 2` -> `x + y * 2`) or where a capture lands in
//! the template (`$X * 2` with `a + b`). Then it adds one pair, and the reparse
//! decides again.
//!
//! **Every site re-renders whole.** The template is written over the matched
//! range with each capture's own source text spliced in, so a capture keeps
//! its bytes and its internal layout. What the template spells out is written
//! the template's way. A site whose rendering is AST-equal to what is there is
//! a no-op and is left byte-identical.
//!
//! **Indentation is Python's heredoc** (D132). A multi-line template has every
//! line after its first indented to the line the match starts on, except a
//! line that begins inside a string: there the indentation would be part of
//! the string's value, and the result would still parse.
//!
//! **Verified, then verified again.** A rendering must match its own template
//! with every capture AST-equal to what it captured; the rewritten file must
//! reparse to the original module with only the sites replaced by their
//! renderings. Anything else refuses the file, and the refusal is reported.

use super::matcher::{self, Bound, Hit, Node, Span};
use super::pattern::{Arity, Pattern, PatternError, Root};
use crate::splat::{self, Slot, Splat};
use ruff_python_ast::comparable::{ComparableExpr, ComparableStmt};
use ruff_python_ast::token::{TokenKind, Tokens};
use ruff_python_ast::visitor::source_order::{
    SourceOrderVisitor, walk_expr, walk_interpolated_string_element, walk_stmt,
};
use ruff_python_ast::visitor::transformer::{
    Transformer, walk_body as walk_body_mut, walk_expr as walk_expr_mut, walk_stmt as walk_stmt_mut,
};
use ruff_python_ast::{
    Expr, ExprList, ExprSet, ExprTuple, InterpolatedStringElement, ModModule, Stmt,
};
use ruff_python_parser::{
    Mode, ParseOptions, Parsed, parse_expression, parse_module, parse_unchecked,
};
use ruff_text_size::{Ranged, TextRange, TextSize};
use std::cell::Cell;
use std::collections::HashMap;

/// A `rewrite:` template, prepared against the pattern it rewrites.
#[derive(Debug)]
pub(crate) struct Template {
    pattern: Pattern,
    /// The template spelled with CRLF line endings, for a CRLF file: ruff
    /// keeps a string's `\r\n` in its value where CPython reads `\n`, so
    /// the rendering is checked against the same spelling it was written in.
    crlf: Option<Pattern>,
    /// The template is the pattern itself, so every site is already what it
    /// would become. Spelled-out text would re-render to the template's
    /// layout; an identity rule must leave every byte alone.
    identity: bool,
    /// What the template itself writes, captures aside, holds a quote,
    /// backslash, `#` or newline: inside an f-string's braces, Python before
    /// 3.12 rejects those. A capture's own text was already valid there.
    unsafe_in_fstring: bool,
    /// Each plain capture the template writes, and the slot it lands in.
    slots: Vec<(String, Slot)>,
}

/// Why a Python rewrite was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// Keyword arguments matched in another order than the template writes
    /// them, so re-rendering would change what evaluates first (D127).
    Reordered { at: usize },
    /// A capture's parts are not adjacent, so no one range is its text.
    Scattered { capture: String, at: usize },
    /// A comment inside the match is in no capture the template writes back.
    /// `trailing` when it follows every capture the match bound, as one after a
    /// call's last argument does.
    Commented { at: usize, trailing: bool },
    /// A template would write a quote, backslash, `#` or newline of its own
    /// into an f-string's replacement field, which Python before 3.12 rejects.
    InsideFString { at: usize },
    /// The match is inside an f-string's `{expr=}` field, which prints its
    /// own source text: any edit there changes the program's output.
    DebugField { at: usize },
    /// The rendering is not its template with the captures put back: valid
    /// Python that means something other than the rule says.
    TemplateMismatch {
        at: usize,
        text: String,
        /// The parse error, when the rendering is not Python at all.
        error: Option<String>,
    },
    /// The edit parses alone but, spliced in, does not stand as one
    /// expression equal to its rendering, even in parentheses.
    DoesNotStand {
        at: usize,
        text: String,
        /// The parse error, when the spliced file does not parse.
        error: Option<String>,
    },
    /// Every edit stands alone, but together they change code outside the
    /// matched sites.
    Disturbed { at: usize },
    /// The rewritten source does not parse.
    VerifyFailed { message: String },
    /// The rewritten source parses, but an edit put `yield` or `await` where
    /// CPython will not compile it.
    Uncompilable { message: String, at: usize },
    /// A statement template, at a match that is part of a larger expression
    /// rather than a whole statement.
    NotAStatement { at: usize },
    /// Two edits overlap partially (D15). Unreachable for expression ranges,
    /// which nest or are disjoint; kept so a bug refuses rather than corrupts.
    Overlap { at: usize },
    /// A capture holding a starred element is written where it does not spread.
    Splat {
        capture: String,
        text: String,
        at: usize,
    },
}

impl Refusal {
    /// Where the refusal is, as an offset into the text `plan` was given.
    pub(crate) fn offset(&self) -> Option<usize> {
        match self {
            Refusal::Reordered { at }
            | Refusal::Scattered { at, .. }
            | Refusal::Commented { at, .. }
            | Refusal::InsideFString { at }
            | Refusal::DebugField { at }
            | Refusal::TemplateMismatch { at, .. }
            | Refusal::DoesNotStand { at, .. }
            | Refusal::Disturbed { at }
            | Refusal::Overlap { at }
            | Refusal::NotAStatement { at }
            | Refusal::Uncompilable { at, .. }
            | Refusal::Splat { at, .. } => Some(*at),
            Refusal::VerifyFailed { .. } => None,
        }
    }

    /// The refusal as reported, its place written `line N:C` from `locate`,
    /// which maps an offset in the text `plan` was given to the file's own
    /// line and column -- an earlier rule may have rewritten that text.
    pub(crate) fn describe(&self, locate: impl Fn(usize) -> (usize, usize)) -> String {
        let reason = Reason(self);
        match self.offset() {
            Some(at) => {
                let (line, col) = locate(at);
                format!("line {line}:{col}: {reason}")
            }
            None => reason.to_string(),
        }
    }
}

/// A refusal's reason, without its place.
struct Reason<'a>(&'a Refusal);

impl std::fmt::Display for Reason<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            Refusal::Reordered { .. } => write!(
                f,
                "the call's arguments matched out of source order, so re-rendering it would \
                 change what evaluates first"
            ),
            Refusal::Scattered { capture, .. } => write!(
                f,
                "what {capture} captured is split by another argument, so it has no one span to \
                 write back"
            ),
            Refusal::Commented {
                trailing: false, ..
            } => write!(
                f,
                "a comment inside the match is in no capture the template writes back, so the \
                 rewrite would delete it"
            ),
            Refusal::Commented { trailing: true, .. } => write!(
                f,
                "a comment after the last capture is in none of them, so the rewrite would \
                 delete it -- move the comment out of the match or rewrite this site by hand"
            ),
            Refusal::InsideFString { .. } => write!(
                f,
                "the template would write a quote, backslash, `#` or newline inside an \
                 f-string's braces, which Python before 3.12 cannot parse -- rewrite this site by \
                 hand, or use a template without them"
            ),
            Refusal::DebugField { .. } => write!(
                f,
                "the match is inside an f-string's `=` field, which prints its own source text, \
                 so rewriting it would change the output -- drop the `=` or rewrite this site by \
                 hand"
            ),
            Refusal::TemplateMismatch {
                text,
                error: Some(error),
                ..
            } => write!(
                f,
                "the template renders here as `{text}`, which is not valid Python ({error}) -- \
                 change the template so its captures land where this site's text can go"
            ),
            Refusal::TemplateMismatch {
                text, error: None, ..
            } => write!(
                f,
                "the template renders here as `{text}`, which Python reads as a different \
                 expression than the template, even with its captures parenthesized"
            ),
            Refusal::DoesNotStand { text, error, .. } => {
                write!(
                    f,
                    "`{text}` cannot stand where the match was, even in parentheses"
                )?;
                match error {
                    Some(error) => write!(f, " ({error})"),
                    None => write!(f, " -- the code around it would read it differently"),
                }
            }
            Refusal::Disturbed { .. } => write!(
                f,
                "the rewritten file does not read as the original with only the matched sites \
                 changed"
            ),
            Refusal::VerifyFailed { message } => {
                write!(f, "the rewritten source did not verify: {message}")
            }
            Refusal::Uncompilable { message, .. } => {
                write!(f, "the rewritten source did not verify: {message}")
            }
            Refusal::Overlap { .. } => write!(f, "two edits overlap"),
            Refusal::NotAStatement { .. } => write!(
                f,
                "the template is a statement, and this match is not a whole statement -- it sits \
                 inside a larger expression, where no statement can go; rewrite this site by hand"
            ),
            Refusal::Splat { capture, text, .. } => {
                f.write_str(&splat::refusal(capture, text, Splat::Positional))
            }
        }
    }
}

/// One replacement of a source span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Edit {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) text: String,
}

/// A rule's edits to one source, verified.
#[derive(Debug)]
pub(crate) struct Planned {
    /// Disjoint and sorted, against the source `plan` was given.
    pub(crate) edits: Vec<Edit>,
    /// The source with every edit applied.
    pub(crate) text: String,
    /// Matches dropped because a wider edit covered them (D15).
    pub(crate) dropped: usize,
}

impl Template {
    /// The template as written into a file whose lines end in `eol`.
    fn spelled(&self, eol: &str) -> &Pattern {
        match &self.crlf {
            Some(crlf) if eol == "\r\n" => crlf,
            _ => &self.pattern,
        }
    }

    /// Refuses, before any file is read, what could only render wrongly.
    pub(crate) fn prepare(text: &str, matched: &Pattern) -> Result<Template, String> {
        // Surrounding whitespace means nothing in an expression, and YAML's
        // `|` adds a trailing newline that would otherwise be spliced in.
        let text = text.trim();
        if text.is_empty() {
            return Err(
                "an empty `rewrite:` deletes, and deleting a Python expression needs \
                        statement-level edits, which rwr does not make yet"
                    .to_string(),
            );
        }
        let pattern = Pattern::prepare(text).map_err(|e| match e {
            PatternError::BareYield(y) => format!(
                "in `rewrite:`, a bare `yield` is not a Python template -- write `({y})`, \
                 which writes the same yield as a parenthesized expression"
            ),
            e => format!("in `rewrite:`, {e}"),
        })?;
        let keyword = match pattern.stmt() {
            Some(Stmt::Global(_)) => Some("global"),
            Some(Stmt::Nonlocal(_)) => Some("nonlocal"),
            _ => None,
        };
        if let Some(keyword) = keyword {
            return Err(format!(
                "`rewrite:` writes a `{keyword}` statement, which changes what a name means \
                 throughout its scope -- rwr does not write one"
            ));
        }
        if comments_outside_brackets(pattern.source()) {
            return Err(
                "`rewrite:` has a comment outside its brackets, which would comment out the \
                 code after each site on its line -- drop the comment, or put it inside the \
                 template's own parentheses"
                    .to_string(),
            );
        }
        for v in pattern.vars() {
            let Some(name) = &v.name else {
                return Err(
                    "`rewrite:` writes `_`, which names nothing to write back -- name \
                            the capture in `match:` and use the name"
                        .to_string(),
                );
            };
            let Some(bound) = matched
                .vars()
                .iter()
                .find(|m| m.name.as_deref() == Some(name))
            else {
                return Err(format!(
                    "`rewrite:` uses ${name}, which `match:` never captures"
                ));
            };
            if bound.arity != v.arity {
                let says = |a: Arity| match a {
                    Arity::One => format!("${name}"),
                    Arity::Many => format!("*${name}"),
                    Arity::Keywords => format!("**${name}"),
                };
                return Err(format!(
                    "`rewrite:` writes {}, but `match:` binds {}",
                    says(v.arity),
                    says(bound.arity)
                ));
            }
        }
        let identity = pattern.vars().len() == matched.vars().len()
            && pattern
                .vars()
                .iter()
                .zip(matched.vars())
                .all(|(t, m)| t.name == m.name && t.arity == m.arity)
            && pattern.root().same(matched.root());
        let source = pattern.source();
        let mut cursor = 0;
        let mut written = String::with_capacity(source.len());
        for v in pattern.vars() {
            written.push_str(&source[cursor..usize::from(v.at.start())]);
            cursor = usize::from(v.at.end());
        }
        written.push_str(&source[cursor..]);
        let unsafe_in_fstring = written.contains(['\'', '"', '\\', '#', '\n']);
        let crlf = text
            .contains('\n')
            .then(|| Pattern::prepare(&text.replace("\r\n", "\n").replace('\n', "\r\n")))
            .transpose()
            .map_err(|e| format!("in `rewrite:`, {e}"))?;
        let slots = slots(&pattern);
        Ok(Template {
            pattern,
            crlf,
            identity,
            unsafe_in_fstring,
            slots,
        })
    }
}

/// Each named plain capture in `template`, and the slot it lands in. An
/// attribute name is not an expression, so it is never found spreading.
fn slots(template: &Pattern) -> Vec<(String, Slot)> {
    #[derive(Default)]
    struct Spreading(Vec<(TextRange, Slot)>);
    impl<'a> SourceOrderVisitor<'a> for Spreading {
        fn visit_expr(&mut self, expr: &'a Expr) {
            match expr {
                Expr::List(ExprList { elts, .. })
                | Expr::Tuple(ExprTuple { elts, .. })
                | Expr::Set(ExprSet { elts, .. }) => {
                    self.0
                        .extend(elts.iter().map(|e| (e.range(), Slot::Element)));
                }
                Expr::Call(c) => {
                    let last = c.arguments.iter_source_order().last().map(|a| a.range());
                    self.0.extend(c.arguments.args.iter().map(|a| {
                        let last = Some(a.range()) == last;
                        (a.range(), Slot::Argument { last })
                    }));
                }
                _ => {}
            }
            walk_expr(self, expr);
        }
    }
    let mut spreading = Spreading::default();
    template.root().walk(&mut spreading);
    template
        .vars()
        .iter()
        .filter(|v| v.arity == Arity::One)
        .filter_map(|v| {
            let slot = spreading
                .0
                .iter()
                .find(|(r, _)| *r == v.at)
                .map_or(Slot::Other, |(_, s)| *s);
            Some((v.name.clone()?, slot))
        })
        .collect()
}

/// Whether `src`, a template, has a comment no bracket of its own closes off:
/// spliced mid-line, everything after it on the line becomes comment.
fn comments_outside_brackets(src: &str) -> bool {
    let parsed = parse_unchecked(src, ParseOptions::from(Mode::Module));
    let mut depth = 0usize;
    parsed.tokens().iter().any(|t| {
        match t.kind() {
            TokenKind::Lpar | TokenKind::Lsqb | TokenKind::Lbrace => depth += 1,
            TokenKind::Rpar | TokenKind::Rsqb | TokenKind::Rbrace => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
        depth == 0 && t.kind() == TokenKind::Comment
    })
}

/// Whether a capture spliced into a template could bind differently than it
/// did where it stood, so that wrapping it in parentheses could matter.
fn may_need_parens(bound: &Bound<'_>) -> bool {
    let Bound::Node(e) = bound else { return false };
    !matches!(
        e,
        Expr::Name(_)
            | Expr::Attribute(_)
            | Expr::Call(_)
            | Expr::Subscript(_)
            | Expr::Starred(_)
            | Expr::Slice(_)
            | Expr::List(_)
            | Expr::Dict(_)
            | Expr::Set(_)
            | Expr::ListComp(_)
            | Expr::SetComp(_)
            | Expr::DictComp(_)
            | Expr::StringLiteral(_)
            | Expr::BytesLiteral(_)
            | Expr::FString(_)
            | Expr::TString(_)
            | Expr::IpyEscapeCommand(_)
    ) && !matches!(e, Expr::Tuple(t) if t.parenthesized)
        && !matches!(e, Expr::Generator(g) if g.parenthesized)
}

/// Whether a capture, in a rendering that did not read back bare, should be
/// written in parentheses of its own. A run or keyword rest is not an
/// expression and never is, with one exception: a generator that was a
/// call's sole argument borrowed the call's parentheses.
fn wants_parens(bound: &Bound<'_>, text: &str) -> bool {
    match bound {
        // A starred element is not an expression: `(*xs)` does not parse.
        Bound::Node(Expr::Starred(_)) => false,
        // A node whose lines were joined by brackets it sat in needs brackets
        // of its own wherever it lands.
        Bound::Node(_) => text.contains('\n') || may_need_parens(bound),
        Bound::Run { elts, keywords, .. } => {
            keywords.is_empty() && matches!(elts, [Expr::Generator(g)] if !g.parenthesized)
        }
        Bound::Ident(_) | Bound::Keywords { .. } => false,
    }
}

/// Spans of `src` that are string literals: a line starting strictly inside
/// one is part of the string's value. An f-string or t-string counts whole,
/// replacement fields included: its content token ends exactly where its
/// closing quote begins, so a line starting there is still inside (D132).
fn string_spans(src: &str, mode: Mode) -> Vec<TextRange> {
    let parsed = parse_unchecked(src, ParseOptions::from(mode));
    let mut spans = Vec::new();
    let mut open: Vec<TextSize> = Vec::new();
    for t in parsed.tokens().iter() {
        match t.kind() {
            TokenKind::String => spans.push(t.range()),
            TokenKind::FStringStart | TokenKind::TStringStart => open.push(t.start()),
            TokenKind::FStringEnd | TokenKind::TStringEnd => {
                if let Some(start) = open.pop() {
                    spans.push(TextRange::new(start, t.end()));
                }
            }
            _ => {}
        }
    }
    spans
}

/// The offsets of every line start in `src` after the first that does not
/// begin inside a string literal: where a re-indenter may insert.
fn indentable_line_starts(src: &str) -> Vec<usize> {
    let spans = string_spans(src, Mode::Module);
    src.match_indices('\n')
        .map(|(i, _)| i + 1)
        .filter(|&o| {
            let o = TextSize::try_from(o).unwrap_or_default();
            !spans.iter().any(|s| s.start() < o && o < s.end())
        })
        .collect()
}

/// The line ending of the line holding `offset`, or else of the file's first.
fn line_ending(src: &str, offset: usize) -> &'static str {
    let newline = src[offset..]
        .find('\n')
        .map(|n| offset + n)
        .or_else(|| src.find('\n'));
    match newline {
        Some(n) if src[..n].ends_with('\r') => "\r\n",
        _ => "\n",
    }
}

/// The leading whitespace of the line holding `offset`.
fn indentation(src: &str, offset: usize) -> &str {
    let start = src[..offset].rfind('\n').map_or(0, |n| n + 1);
    let line = &src[start..];
    &line[..line.len() - line.trim_start_matches([' ', '\t']).len()]
}

/// Whether two bindings are the same capture: AST-equal, where a name that
/// is an attribute in one place and an expression in the other still counts.
fn equivalent(a: &Bound<'_>, b: &Bound<'_>) -> bool {
    matcher::same(a, b)
        || matches!(
            (a, b),
            (Bound::Ident(_), Bound::Node(Expr::Name(_)))
                | (Bound::Node(Expr::Name(_)), Bound::Ident(_))
        ) && a.identifier() == b.identifier()
}

/// A template rendered at one match, and what it parses to alone: an
/// expression, or a statement where the site is one.
struct Rendered {
    text: String,
    root: Root,
}

impl Rendered {
    /// Whether the rendering is AST-equal to what the site already holds.
    fn same_as(&self, node: Node<'_>) -> bool {
        match (&self.root, node) {
            (Root::Expr(r), Node::Expr(e)) => ComparableExpr::from(r) == ComparableExpr::from(e),
            (Root::Stmt(r), Node::Stmt(s)) => ComparableStmt::from(r) == ComparableStmt::from(s),
            _ => false,
        }
    }
}

struct Site<'a, 't> {
    src: &'a str,
    /// The line ending the template's own newlines are written in.
    eol: &'static str,
    tokens: &'a Tokens,
    hit: &'a Hit<'t>,
    /// What the edit replaces: the match, or the expression statement a
    /// statement template replaces it with.
    node: Node<'t>,
    matched: &'a Pattern,
    template: &'a Template,
}

impl Site<'_, '_> {
    fn bound(&self, name: &str) -> Option<&Bound<'_>> {
        self.matched
            .slot(name)
            .and_then(|slot| self.hit.bindings.get(slot))
    }

    /// The template's text with every capture written back, re-indented to
    /// `indent`. `wrap(i)` parenthesizes the `i`th capture if it might need it.
    fn render(&self, indent: &str, wrap: impl Fn(usize) -> bool) -> Result<String, Refusal> {
        let template = self.template.spelled(self.eol);
        let t = template.source();
        let mut replacements: Vec<(usize, usize, String)> = Vec::new();
        for (i, var) in template.vars().iter().enumerate() {
            let name = var.name.as_deref().unwrap_or_default();
            let sigil = match var.arity {
                Arity::One => 0,
                Arity::Many => 1,
                Arity::Keywords => 2,
            };
            let mut start = usize::from(var.at.start()) - sigil;
            let mut end = usize::from(var.at.end());
            let bound = self.bound(name);
            let span = bound.map_or(Span::Empty, |b| b.span(self.tokens));
            let text = match span {
                Span::At(r) => {
                    let text = &self.src[r];
                    if wrap(i) && bound.is_some_and(|b| wants_parens(b, text)) {
                        format!("({text})")
                    } else {
                        text.to_string()
                    }
                }
                Span::Scattered => {
                    return Err(Refusal::Scattered {
                        capture: format!("${name}"),
                        at: self.node.start().to_usize(),
                    });
                }
                // An empty run must not leave a separator dangling on either
                // side: `f($A, *$R)` with nothing in `$R` renders `f(a)`.
                Span::Empty => {
                    let head = t[..start].trim_end();
                    if head.ends_with(',') {
                        start = head.len() - 1;
                    } else if let Some(rest) = t[end..].trim_start().strip_prefix(',') {
                        end = t.len() - rest.trim_start().len();
                    }
                    String::new()
                }
            };
            replacements.push((start, end, text));
        }
        replacements.sort_by_key(|r| r.0);

        let inserts: Vec<usize> = indentable_line_starts(t)
            .into_iter()
            .filter(|&o| !replacements.iter().any(|(s, e, _)| *s < o && o < *e))
            .collect();
        let mut out = String::with_capacity(t.len() + 16);
        let mut cursor = 0;
        let mut ins = inserts.iter().peekable();
        for (start, end, text) in &replacements {
            while let Some(&&o) = ins.peek()
                && o <= *start
            {
                out.push_str(&t[cursor..o]);
                out.push_str(indent);
                cursor = o;
                ins.next();
            }
            out.push_str(&t[cursor..*start]);
            out.push_str(text);
            cursor = *end;
            while ins.peek().is_some_and(|&&o| o < *end) {
                ins.next();
            }
        }
        for &o in ins {
            out.push_str(&t[cursor..o]);
            out.push_str(indent);
            cursor = o;
        }
        out.push_str(&t[cursor..]);
        Ok(out)
    }

    /// Whether `text` parses alone to the template with every capture
    /// AST-equal to what it captured here: as an expression, or as one
    /// statement where the site is one.
    fn reads_back(&self, text: &str) -> Option<Root> {
        let root = match self.node {
            Node::Expr(_) => Root::Expr(*parse_expression(text).ok()?.into_syntax().body),
            Node::Stmt(_) => {
                let mut body = parse_module(text).ok()?.into_syntax().body;
                if body.len() != 1 {
                    return None;
                }
                Root::Stmt(body.remove(0))
            }
        };
        let ok = {
            let template = self.template.spelled(self.eol);
            let node = match (&root, template.root()) {
                (Root::Expr(e), _) => Node::Expr(e),
                // An expression template at a statement site is that
                // expression, standing as a statement.
                (Root::Stmt(Stmt::Expr(s)), Root::Expr(_)) => Node::Expr(&s.value),
                (Root::Stmt(s), _) => Node::Stmt(s),
            };
            let b = matcher::match_at(template, node)?;
            template.vars().iter().all(|v| {
                let name = v.name.as_deref().unwrap_or_default();
                let got = v.slot.and_then(|s| b.get(s));
                match (self.bound(name), got) {
                    (Some(want), Some(got)) => equivalent(want, got),
                    _ => false,
                }
            })
        };
        ok.then_some(root)
    }

    fn rendered(&self, indent: &str) -> Result<Rendered, Refusal> {
        let bare = self.render(indent, |_| false)?;
        if let Some(root) = self.reads_back(&bare) {
            return Ok(Rendered { text: bare, root });
        }
        let mut wrap = vec![true; self.template.spelled(self.eol).vars().len()];
        let wrapped = self.render(indent, |i| wrap[i])?;
        match self.reads_back(&wrapped) {
            Some(mut root) => {
                // Then unwrap each capture whose pair the reading does not need.
                let mut text = wrapped;
                for i in 0..wrap.len() {
                    wrap[i] = false;
                    let fewer = self.render(indent, |j| wrap[j])?;
                    if fewer == text {
                        continue;
                    }
                    match self.reads_back(&fewer) {
                        Some(r) => (text, root) = (fewer, r),
                        None => wrap[i] = true,
                    }
                }
                Ok(Rendered { text, root })
            }
            None => Err(Refusal::TemplateMismatch {
                at: self.node.start().to_usize(),
                error: match self.node {
                    Node::Expr(_) => parse_expression(&bare).err().map(|e| e.error.to_string()),
                    Node::Stmt(_) => parse_module(&bare).err().map(|e| e.error.to_string()),
                },
                text: bare,
            }),
        }
    }

    /// The source spans of the captures the template writes back.
    fn written_back(&self) -> Vec<TextRange> {
        self.spans(&self.template.pattern)
    }

    /// The source spans of every capture the match bound.
    fn captured(&self) -> Vec<TextRange> {
        self.spans(self.matched)
    }

    /// The source spans of what `pattern`'s captures bound in this match.
    fn spans(&self, pattern: &Pattern) -> Vec<TextRange> {
        pattern
            .vars()
            .iter()
            .filter_map(|v| self.bound(v.name.as_deref()?))
            .filter_map(|b| match b.span(self.tokens) {
                Span::At(r) => Some(r),
                _ => None,
            })
            .collect()
    }
}

/// Ranges in the module that constrain an edit inside them.
#[derive(Default)]
struct Literals {
    /// Every f-string and t-string.
    strings: Vec<TextRange>,
    /// The expression of every `{expr=}` field, whose text is printed.
    debug: Vec<TextRange>,
}

impl<'a> SourceOrderVisitor<'a> for Literals {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if matches!(expr, Expr::FString(_) | Expr::TString(_)) {
            self.strings.push(expr.range());
        }
        walk_expr(self, expr);
    }

    fn visit_interpolated_string_element(&mut self, element: &'a InterpolatedStringElement) {
        if let InterpolatedStringElement::Interpolation(i) = element
            && i.debug_text.is_some()
        {
            self.debug.push(i.expression.range());
        }
        walk_interpolated_string_element(self, element);
    }
}

/// One proposed edit and what it must read back as in place.
struct Proposed {
    edit: Edit,
    expected: Root,
}

/// Every expression statement, by its expression's range: where a statement
/// template may replace an expression match. The statement's own range takes
/// in any parentheses around the expression.
#[derive(Default)]
struct ExpressionStatements<'t>(HashMap<TextRange, &'t Stmt>);

impl<'t> SourceOrderVisitor<'t> for ExpressionStatements<'t> {
    fn visit_stmt(&mut self, stmt: &'t Stmt) {
        if let Stmt::Expr(e) = stmt {
            self.0.insert(e.value.range(), stmt);
        }
        walk_stmt(self, stmt);
    }
}

/// Turn a rule's matches in `src` into verified edits, or `None` when none
/// changes anything. Outermost wins on nesting; a contained match is dropped
/// and counted (D15).
pub(crate) fn plan<'t>(
    src: &str,
    parsed: &'t Parsed<ModModule>,
    hits: &[Hit<'t>],
    matched: &Pattern,
    template: &Template,
) -> Result<Option<Planned>, Refusal> {
    if template.identity || hits.is_empty() {
        return Ok(None);
    }
    let comments: Vec<TextRange> = parsed
        .tokens()
        .iter()
        .filter(|t| t.kind() == TokenKind::Comment)
        .map(Ranged::range)
        .collect();
    let mut literals = Literals::default();
    literals.visit_body(&parsed.syntax().body);

    // Outermost first, so a match inside an edit already made is dropped and
    // counted without being rendered: rendering every level of a deeply
    // nested match would cost the square of its depth. It counts whether or
    // not it would have changed anything, which can only overstate the work
    // a rerun has left.
    let statements = template.pattern.stmt().is_some().then(|| {
        let mut s = ExpressionStatements::default();
        s.visit_body(&parsed.syntax().body);
        s.0
    });
    let mut order: Vec<(Node<'t>, &Hit<'t>)> = Vec::with_capacity(hits.len());
    for hit in hits {
        let node = match (hit.node, &statements) {
            (Node::Expr(e), Some(statements)) => match statements.get(&e.range()) {
                Some(s) => Node::Stmt(s),
                None => {
                    return Err(Refusal::NotAStatement {
                        at: e.start().to_usize(),
                    });
                }
            },
            (node, _) => node,
        };
        order.push((node, hit));
    }
    order.sort_by_key(|(n, _)| (n.start(), std::cmp::Reverse(n.end())));
    let mut kept: Vec<Proposed> = Vec::new();
    let mut dropped = 0;
    for (node, hit) in order {
        let range = node.range();
        let start = range.start().to_usize();
        if let Some(prev) = kept.last()
            && start < prev.edit.end
        {
            if range.end().to_usize() <= prev.edit.end {
                dropped += 1;
                continue;
            }
            return Err(Refusal::Overlap { at: start });
        }
        if hit.bindings.reordered() {
            return Err(Refusal::Reordered { at: start });
        }
        for (name, slot) in &template.slots {
            if let Some(Bound::Node(e @ Expr::Starred(_))) =
                matched.slot(name).and_then(|s| hit.bindings.get(s))
                && !slot.admits(Splat::Positional)
            {
                return Err(Refusal::Splat {
                    capture: name.clone(),
                    text: src[e.range()].to_string(),
                    at: e.start().to_usize(),
                });
            }
        }
        let site = Site {
            src,
            eol: line_ending(src, start),
            tokens: parsed.tokens(),
            hit,
            node,
            matched,
            template,
        };
        let rendered = site.rendered(indentation(src, start))?;
        if rendered.same_as(node) {
            continue;
        }
        let written = site.written_back();
        let captured = site.captured();
        if let Some(c) = comments
            .iter()
            .filter(|c| range.contains_range(**c))
            .find(|c| !written.iter().any(|k| k.contains_range(**c)))
        {
            return Err(Refusal::Commented {
                at: c.start().to_usize(),
                trailing: !captured.is_empty() && captured.iter().all(|k| k.end() <= c.start()),
            });
        }
        if literals.debug.iter().any(|d| d.contains_range(range)) {
            return Err(Refusal::DebugField { at: start });
        }
        if literals
            .strings
            .iter()
            .any(|l| l.contains_range(range) && *l != range)
            && template.unsafe_in_fstring
        {
            return Err(Refusal::InsideFString { at: start });
        }
        kept.push(Proposed {
            edit: Edit {
                start,
                end: range.end().to_usize(),
                text: rendered.text,
            },
            expected: rendered.root,
        });
    }

    if kept.is_empty() {
        return Ok(if dropped == 0 {
            None
        } else {
            Some(Planned {
                edits: Vec::new(),
                text: src.to_string(),
                dropped,
            })
        });
    }

    let (edits, text) = splice_verified(src, parsed.syntax(), &kept)?;
    compiles_in_place(src, parsed.syntax(), &text, &edits)?;
    Ok(Some(Planned {
        edits,
        text,
        dropped,
    }))
}

/// Whether the rewritten `text` compiles where ruff's parse does not check:
/// each `yield`/`await`/`return`/loop jump the edits wrote, and any compile
/// error the checker finds that the original did not have.
fn compiles_in_place(
    src: &str,
    original: &ModModule,
    text: &str,
    edits: &[Edit],
) -> Result<(), Refusal> {
    // Each edit's span in `text`: edits are sorted and disjoint.
    let mut shift = 0isize;
    let written: Vec<(TextRange, usize)> = edits
        .iter()
        .map(|e| {
            let start = e.start.saturating_add_signed(shift);
            shift += e.text.len() as isize - (e.end - e.start) as isize;
            let start = TextSize::try_from(start).unwrap_or_default();
            (TextRange::at(start, TextSize::of(e.text.as_str())), e.start)
        })
        .collect();
    let parsed = ruff_python_parser::parse_module(text).map_err(|e| Refusal::VerifyFailed {
        message: e.error.to_string(),
    })?;
    let ranges: Vec<TextRange> = written.iter().map(|(r, _)| *r).collect();
    // An offset in `text` as one in `src`: an edit's start when it was written.
    let back = |at: usize| {
        let at_ = TextSize::try_from(at).unwrap_or_default();
        let mut shift = 0isize;
        for ((r, start), e) in written.iter().zip(edits) {
            if r.contains(at_) {
                return (*start, true);
            }
            if r.end() <= at_ {
                shift += e.text.len() as isize - (e.end - e.start) as isize;
            }
        }
        (at.saturating_add_signed(-shift), false)
    };
    if let Some((at, message)) = super::scope::misplaced(parsed.syntax(), &ranges) {
        return Err(Refusal::Uncompilable {
            message: message.to_string(),
            at: back(at).0,
        });
    }
    // Code beside an edit can become the error (a future import made late),
    // so an error outside every edit counts unless the original had it.
    let before = super::semantic::errors(src, original);
    for (at, message) in super::semantic::errors(text, parsed.syntax()) {
        let (at, wrote) = back(at);
        if wrote || !before.iter().any(|(b, m)| *b == at && *m == message) {
            return Err(Refusal::Uncompilable { message, at });
        }
    }
    Ok(())
}

/// Apply the edits (disjoint, sorted) to `src`, wrapping those `wrap` marks.
fn apply(src: &str, proposed: &[&Proposed], wrap: &[bool]) -> String {
    let mut out = String::with_capacity(src.len());
    let mut cursor = 0;
    for (p, &w) in proposed.iter().zip(wrap) {
        out.push_str(&src[cursor..p.edit.start]);
        if w {
            out.push('(');
        }
        out.push_str(&p.edit.text);
        if w {
            out.push(')');
        }
        cursor = p.edit.end;
    }
    out.push_str(&src[cursor..]);
    out
}

/// Replaces each proposed site in a copy of the original tree with the
/// expression it was rendered as.
struct Substitute<'a> {
    /// Sorted by start, as edits are.
    sites: &'a [&'a Proposed],
    replaced: Cell<usize>,
}

impl Substitute<'_> {
    /// The site spanning exactly `range`, if any.
    fn at(&self, range: TextRange) -> Option<&Proposed> {
        let (start, end) = (range.start().to_usize(), range.end().to_usize());
        let i = self
            .sites
            .binary_search_by_key(&start, |p| p.edit.start)
            .ok()?;
        (self.sites[i].edit.end == end).then_some(self.sites[i])
    }
}

impl Transformer for Substitute<'_> {
    fn visit_stmt(&self, stmt: &mut Stmt) {
        if let Some(Root::Stmt(expected)) = self.at(stmt.range()).map(|p| &p.expected) {
            *stmt = expected.clone();
            self.replaced.set(self.replaced.get() + 1);
        } else {
            walk_stmt_mut(self, stmt);
        }
    }

    fn visit_expr(&self, expr: &mut Expr) {
        if let Some(Root::Expr(expected)) = self.at(expr.range()).map(|p| &p.expected) {
            *expr = expected.clone();
            self.replaced.set(self.replaced.get() + 1);
        } else {
            walk_expr_mut(self, expr);
        }
    }
}

/// How a rewritten text reads against the original module.
#[derive(Debug, PartialEq, Eq)]
enum Reread {
    /// The original with exactly the proposed sites changed.
    Same,
    /// Something else changed; the offset of the first original top-level
    /// statement that differs.
    Differs(usize),
    /// The text does not parse.
    Unparsed(String),
}

/// Whether `text` reads as `original` with each proposed site replaced by
/// what it was rendered as, and nothing else changed. Comparing the whole
/// module, not each edit where it landed, is what catches an edit that stands
/// but disturbs the code beside it -- a trailing comment that swallows the
/// rest of its line, or any cause not yet thought of.
fn reread(original: &ModModule, text: &str, proposed: &[&Proposed]) -> Reread {
    let rewritten = match ruff_python_parser::parse_module(text) {
        Ok(parsed) => parsed,
        Err(e) => return Reread::Unparsed(e.error.to_string()),
    };
    let mut expected = original.body.clone();
    let substitute = Substitute {
        sites: proposed,
        replaced: Cell::new(0),
    };
    walk_body_mut(&substitute, &mut expected);
    if substitute.replaced.get() != proposed.len() {
        // A site the substitution could not find: nothing to compare against.
        return Reread::Differs(proposed.first().map_or(0, |p| p.edit.start));
    }
    let got = &rewritten.syntax().body;
    let first = expected
        .iter()
        .zip(got)
        .position(|(e, g)| ComparableStmt::from(e) != ComparableStmt::from(g))
        .or_else(|| (expected.len() != got.len()).then(|| expected.len().min(got.len())));
    match first {
        None => Reread::Same,
        Some(i) => Reread::Differs(
            original
                .body
                .get(i)
                .map_or(original.end(), Ranged::start)
                .to_usize(),
        ),
    }
}

/// Splice the edits, parenthesizing exactly those whose bare text binds
/// differently where it lands, and verify the whole result.
fn splice_verified(
    src: &str,
    original: &ModModule,
    kept: &[Proposed],
) -> Result<(Vec<Edit>, String), Refusal> {
    let all: Vec<&Proposed> = kept.iter().collect();
    let text = apply(src, &all, &vec![false; all.len()]);
    if reread(original, &text, &all) == Reread::Same {
        return Ok((kept.iter().map(|p| p.edit.clone()).collect(), text));
    }

    // Decided one edit at a time, alone: disjoint edits do not change the
    // tokens around one another, so the decisions compose -- and the combined
    // result is verified again regardless.
    let mut wrap = Vec::with_capacity(all.len());
    for p in &all {
        let alone = [*p];
        if reread(original, &apply(src, &alone, &[false]), &alone) == Reread::Same {
            wrap.push(false);
            continue;
        }
        // A statement cannot be parenthesized; it stands bare or not at all.
        if matches!(p.expected, Root::Stmt(_)) {
            return Err(Refusal::Disturbed { at: p.edit.start });
        }
        match reread(original, &apply(src, &alone, &[true]), &alone) {
            Reread::Same => wrap.push(true),
            outcome => {
                return Err(Refusal::DoesNotStand {
                    at: p.edit.start,
                    text: p.edit.text.clone(),
                    error: match outcome {
                        Reread::Unparsed(error) => Some(error),
                        _ => None,
                    },
                });
            }
        }
    }
    let text = apply(src, &all, &wrap);
    match reread(original, &text, &all) {
        Reread::Same => Ok((
            all.iter()
                .zip(&wrap)
                .map(|(p, &w)| Edit {
                    start: p.edit.start,
                    end: p.edit.end,
                    text: if w {
                        format!("({})", p.edit.text)
                    } else {
                        p.edit.text.clone()
                    },
                })
                .collect(),
            text,
        )),
        Reread::Differs(at) => Err(Refusal::Disturbed { at }),
        Reread::Unparsed(message) => Err(Refusal::VerifyFailed { message }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rewrite every match of `pattern` in `src` with `template`.
    fn rewrite(pattern: &str, template: &str, src: &str) -> Result<String, Refusal> {
        let p = Pattern::prepare(pattern).expect("pattern");
        let t = Template::prepare(template, &p).expect("template");
        let parsed = ruff_python_parser::parse_module(src).expect("source parses");
        let (hits, _) = matcher::hits(&p, &parsed, &[], false);
        Ok(plan(src, &parsed, &hits, &p, &t)?.map_or_else(|| src.to_string(), |pl| pl.text))
    }

    #[test]
    fn rewrites() {
        let cases: &[(&str, &str, &str, &str)] = &[
            // Captures keep their own bytes.
            ("$X.has_key($K)", "$K in $X", "d.has_key( k )\n", "k in d\n"),
            // Enclosing parentheses stay where they were, never doubled.
            ("$A.add($B)", "$A + $B", "y = (a.add(b))\n", "y = (a + b)\n"),
            // A bare splice that would bind differently gets one pair.
            (
                "$A.add($B)",
                "$A + $B",
                "y = a.add(b) * 2\n",
                "y = (a + b) * 2\n",
            ),
            ("$A.add($B)", "$A + $B", "a.add(b).c\n", "(a + b).c\n"),
            // A capture that would bind differently in the template, too.
            ("double($X)", "$X * 2", "double(a + b)\n", "(a + b) * 2\n"),
            ("double($X)", "$X * 2", "double(a)\n", "a * 2\n"),
            // Only the capture that would bind differently gets a pair.
            (
                "self.assertEqual($A, $B)",
                "assert $A == $B",
                "self.assertEqual(x < y, True)\n",
                "assert (x < y) == True\n",
            ),
            (
                "$V = $X",
                "$V = g($X)",
                "a, b = 1, 2\n",
                "a, b = g((1, 2))\n",
            ),
            // A capture continued across lines by its enclosing brackets.
            (
                "not $X",
                "$X is False",
                "y = (\n    not a\n    .b\n)\n",
                "y = (\n    (a\n    .b) is False\n)\n",
            ),
            // Runs: their whole span, or nothing and no dangling comma.
            (
                "f($X, *$A)",
                "g($X, *$A)",
                "f(1, 2, k=3)\nf(1)\n",
                "g(1, 2, k=3)\ng(1)\n",
            ),
            // A run keeps its elements' own parentheses.
            (
                "f($X, *$A)",
                "g($X, *$A)",
                "f(a, (b if c else d), (e))\n",
                "g(a, (b if c else d), (e))\n",
            ),
            // Keyword rest, contiguous.
            (
                "f(a=$A, **$K)",
                "g(**$K, a=$A)",
                "f(a=1, b=2)\n",
                "g(b=2, a=1)\n",
            ),
            // Nested matches: outermost wins, the inner one is left for a rerun.
            ("f($X)", "g($X)", "f(f(1))\n", "g(f(1))\n"),
            // An attribute-name capture written back as a name.
            ("$O.$M()", "call($O, $M)", "a.b()\n", "call(a, b)\n"),
            // Text a capture already had inside an f-string's braces stays
            // valid there; only what the template writes is checked.
            (
                "old($X)",
                "new($X)",
                "print(f\"{old('a')}\")\nold(c)\n",
                "print(f\"{new('a')}\")\nnew(c)\n",
            ),
            (
                "old(*$A)",
                "new(*$A)",
                "f\"\"\"{old(a,\n    b)}\"\"\"\n",
                "f\"\"\"{new(a,\n    b)}\"\"\"\n",
            ),
            // A template's own enclosing parentheses: kept, and the root
            // inside them is what must stand.
            ("old($X)", "($X + 1)", "y = old(a)\n", "y = (a + 1)\n"),
            ("old($X)", "(b := $X)", "f(old(a))\n", "f((b := a))\n"),
            (
                "f($X)",
                "(\n    $X\n    .strip()\n)",
                "if x:\n    y = f(a)\n",
                "if x:\n    y = (\n        a\n        .strip()\n    )\n",
            ),
            // A bare tuple gets the one pair a position needs.
            ("old($X)", "$X, 1", "x = old(a)\n", "x = a, 1\n"),
            ("old($X)", "$X, 1", "f(old(a))\n", "f((a, 1))\n"),
            ("old($X)", "$X, 1", "[old(a), 2]\n", "[(a, 1), 2]\n"),
            ("old($X)", "$X, 1", "{1: old(a)}\n", "{1: (a, 1)}\n"),
            (
                "old($X)",
                "$X, 1",
                "assert old(a), 'm'\n",
                "assert (a, 1), 'm'\n",
            ),
            (
                "old($X)",
                "$X, 1",
                "for i in old(a), 2:\n    pass\n",
                "for i in (a, 1), 2:\n    pass\n",
            ),
            ("old($X)", "$X, 1", "y = (old(a))\n", "y = (a, 1)\n"),
            // A run is never wrapped, multi-line or not: `(k=1,\n j=2)` is
            // not an expression.
            (
                "fmt9($X, *$A)",
                "$X.format(*$A)",
                "fmt9(a + b, k=1,\n    j=2)\n",
                "(a + b).format(k=1,\n    j=2)\n",
            ),
            // A generator that borrowed its call's parentheses needs its own
            // once it is no longer the sole argument.
            (
                "$F(*$A)",
                "call9($F, *$A)",
                "Counter(x for x in y)\n",
                "call9(Counter, (x for x in y))\n",
            ),
            (
                "$F(*$A)",
                "g(*$A)",
                "f(x for x in y)\n",
                "g(x for x in y)\n",
            ),
            // A multi-line template takes the file's line ending.
            (
                "old($X)",
                "new(\n  $X,\n  1,\n)",
                "if x:\r\n    old(a)\r\n",
                "if x:\r\n    new(\r\n      a,\r\n      1,\r\n    )\r\n",
            ),
            (
                "old($X)",
                "new(\n  \"\"\"a\nb\"\"\",\n  $X,\n)",
                "old(a)\r\n",
                "new(\r\n  \"\"\"a\r\nb\"\"\",\r\n  a,\r\n)\r\n",
            ),
            // A `=` field's format spec is not part of the printed text.
            (
                "old($X)",
                "new($X)",
                "f\"{x=:{old(a)}}\"\n",
                "f\"{x=:{new(a)}}\"\n",
            ),
            // A comment the template's own brackets close off is written.
            (
                "old($X)",
                "new(\n    $X,  # why\n)",
                "y = old(a).b\n",
                "y = new(\n    a,  # why\n).b\n",
            ),
        ];
        for (pattern, template, src, want) in cases {
            assert_eq!(
                rewrite(pattern, template, src).as_deref(),
                Ok(*want),
                "{pattern} -> {template} over {src:?}"
            );
        }
    }

    /// A template equal to its pattern leaves every byte alone, layout and
    /// keyword order included.
    #[test]
    fn statement_rewrites() {
        let cases: &[(&str, &str, &str, &str)] = &[
            // A statement for a statement, at any depth; a `;` sibling and a
            // trailing comment stay.
            (
                "assert $X == None",
                "assert $X is None",
                "def f():\n    assert a == None; g()  # note\n",
                "def f():\n    assert a is None; g()  # note\n",
            ),
            ("$V = $V + 1", "$V += 1", "x = x + 1\n", "x += 1\n"),
            (
                "from a.old import X",
                "from a.new import X",
                "if t:\n    from a.old import X\n",
                "if t:\n    from a.new import X\n",
            ),
            // An expression template where a statement stood.
            (
                "raise $E from None",
                "fail($E)",
                "raise E from None\n",
                "fail(E)\n",
            ),
            // A statement template at an expression that is a whole statement,
            // its parentheses included.
            (
                "eq_($A, $B)",
                "assert $A == $B",
                "def t():\n    eq_(a, b)\n    (eq_(c, d))\n",
                "def t():\n    assert a == b\n    assert c == d\n",
            ),
            // Captures land at their own precedence.
            (
                "eq_($A, $B)",
                "assert $A == $B",
                "eq_(a or b, c)\n",
                "assert (a or b) == c\n",
            ),
            // Continuation lines inside brackets are indented to the site.
            (
                "eq_($A, $B)",
                "assert $A == [\n    $B,\n]",
                "def t():\n    eq_(a, b)\n",
                "def t():\n    assert a == [\n        b,\n    ]\n",
            ),
        ];
        for (pattern, template, src, want) in cases {
            assert_eq!(
                rewrite(pattern, template, src).as_deref(),
                Ok(*want),
                "{pattern} -> {template}"
            );
        }
        // The identity rewrite of a statement writes nothing.
        let src = "x  =  None\n";
        assert_eq!(rewrite("$V = None", "$V = None", src).as_deref(), Ok(src));
    }

    #[test]
    fn statement_refusals() {
        for (pattern, template, src, needle) in [
            // Only a whole statement can become one.
            (
                "eq_($A, $B)",
                "assert $A == $B",
                "x = eq_(a, b)\n",
                "not a whole statement",
            ),
            // Verification cannot see these: ruff parses them anywhere.
            ("fail()", "return", "fail()\n", "'return' outside function"),
            (
                "stop()",
                "break",
                "def f():\n    stop()\n",
                "'break' outside loop",
            ),
        ] {
            let e = rewrite(pattern, template, src).expect_err(pattern);
            let e = e.describe(|_| (1, 1));
            assert!(e.contains(needle), "{pattern} -> {template}: {e}");
        }
    }

    #[test]
    fn identity_is_byte_identical() {
        for (pattern, src) in [
            ("f($X)", "f( 1 )\n"),
            ("f(a=$A, b=$B)", "f(b=2, a=1)\n"),
            (
                "$X.filter(*$A).first()",
                "q.filter(\n    a,  # why\n    b,\n).first()\n",
            ),
        ] {
            assert_eq!(
                rewrite(pattern, pattern, src).as_deref(),
                Ok(src),
                "{pattern}"
            );
        }
        // An equivalent spelling is a no-op too: nothing changes in the tree.
        assert_eq!(
            rewrite("f($X)", "f( $X )", "f(1)\n").as_deref(),
            Ok("f(1)\n")
        );
    }

    #[test]
    fn refusals() {
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "f(a=$A, b=$B)",
                "g(a=$A, b=$B)",
                "f(b=2, a=1)\n",
                "out of source order",
            ),
            (
                "f(a=$A, **$K)",
                "g(a=$A, **$K)",
                "f(c=3, a=1, d=4)\n",
                "out of source order",
            ),
            (
                "f($X, $Y)",
                "g($X)",
                "f(\n    1,  # one\n    2,\n)\n",
                "comment",
            ),
            (
                "$X.upper()",
                "str.upper($X, \"x\")",
                "f\"{a.upper()}\"\n",
                "f-string",
            ),
            // A `=` field prints its own source text, so any edit inside
            // changes the output, and both verifications compare trees.
            (
                "$D.has_key($K)",
                "$K in $D",
                "print(f\"{d.has_key(k)=}\")\n",
                "`=` field",
            ),
            ("old($X)", "new($X)", "t\"{ g(old(a)) = }\"\n", "`=` field"),
            // Each refusal says which half failed, and why.
            (
                "f($X, *$A)",
                "g(*$A, $X)",
                "f(a, k=1)\n",
                "renders here as `g(k=1, a)`, which is not valid Python",
            ),
            (
                "$D[$K]",
                "$D.get($K)",
                "d[k] = 1\n",
                "cannot stand where the match was",
            ),
            // `with (a, 1):` is two context managers, so one pair cannot make
            // a bare tuple stand there.
            (
                "old($X)",
                "$X, 1",
                "with old(a):\n    pass\n",
                "cannot stand where the match was",
            ),
        ];
        for (pattern, template, src, needle) in cases {
            let p = Pattern::prepare(pattern).expect("pattern");
            let t = Template::prepare(template, &p).expect("template");
            let parsed = ruff_python_parser::parse_module(src).expect("parses");
            let (hits, _) = matcher::hits(&p, &parsed, &[], false);
            let e = plan(src, &parsed, &hits, &p, &t)
                .expect_err(pattern)
                .describe(|o| crate::source::line_col(src.as_bytes(), o));
            assert!(e.contains(needle), "{pattern}: {e}");
        }
        // A comment inside a capture the template writes back survives.
        assert_eq!(
            rewrite("f($X)", "g($X)", "f([\n    1,  # one\n])\n").as_deref(),
            Ok("g([\n    1,  # one\n])\n")
        );
    }

    /// A capture bound to a splat is written only where a splat spreads: a
    /// call argument or a list, tuple or set element. Anywhere else it would
    /// read with another meaning, or not at all, so the file is refused.
    #[test]
    fn a_splat_capture_lands_only_where_it_spreads() {
        let allowed = [
            ("f($A)", "g(h9($A))", "f(*xs)\n", "g(h9(*xs))\n"),
            ("f($A)", "g($A, 1)", "f(*xs)\n", "g(*xs, 1)\n"),
            ("f($A)", "[$A]", "y = f(*xs)\n", "y = [*xs]\n"),
            ("f($A)", "($A, 1)", "y = f(*xs)\n", "y = (*xs, 1)\n"),
            ("f($A)", "{$A}", "y = f(*xs)\n", "y = {*xs}\n"),
            ("[$A, $B]", "[$B, $A]", "y = [*a, b]\n", "y = [b, *a]\n"),
            // A starred element is never parenthesized, even multi-line when
            // another capture needs a pair.
            (
                "$F($A)",
                "$F(h9($A))",
                "y = (a * b)(\n    *[\n        x\n    ]\n)\n",
                "y = (a * b)(h9(*[\n        x\n    ]))\n",
            ),
            // Not a splat: every slot is open to it, as before.
            ("f($A)", "$A + 1", "f(x)\n", "x + 1\n"),
        ];
        for (pattern, template, src, want) in allowed {
            assert_eq!(
                rewrite(pattern, template, src).as_deref(),
                Ok(want),
                "{pattern} -> {template} over {src:?}"
            );
        }
        let refused = [
            "$A + 1",
            "$A",
            "$A.strip()",
            "x.$A",
            "{'k': $A}",
            "d[$A]",
            "g(k=$A)",
            "$A if c else None",
            "not $A",
            "g(h9($A), $A + 1)",
        ];
        for template in refused {
            let p = Pattern::prepare("f($A)").expect("pattern");
            let t = Template::prepare(template, &p).expect("template");
            let src = "y = 1\nf(*xs)\n";
            let parsed = ruff_python_parser::parse_module(src).expect("parses");
            let (hits, _) = matcher::hits(&p, &parsed, &[], false);
            let e = plan(src, &parsed, &hits, &p, &t)
                .expect_err(template)
                .describe(|o| crate::source::line_col(src.as_bytes(), o));
            assert!(
                e.starts_with("line 2:3:") && e.contains("$A") && e.contains("splat"),
                "{template}: {e}"
            );
        }
    }

    /// Whatever an edit's text holds, the file must read back as the original
    /// with only the matched sites changed. An edit that stands where it
    /// landed but comments out the code after it is refused.
    #[test]
    fn code_outside_the_sites_must_survive() {
        for src in [
            "resp = old(url).json()\n",
            "if ok: old(url); cleanup()\n",
            "x = old(url) if c else d\n",
        ] {
            let parsed = ruff_python_parser::parse_module(src).expect("parses");
            let start = src.find("old").expect("a site");
            let end = start + "old(url)".len();
            let expected = *parse_expression("new(url)")
                .expect("parses")
                .into_syntax()
                .body;
            let proposed = Proposed {
                edit: Edit {
                    start,
                    end,
                    text: "new(url)  # note".to_string(),
                },
                expected: Root::Expr(expected),
            };
            let got = splice_verified(src, parsed.syntax(), &[proposed]);
            assert!(got.is_err(), "{src:?} -> {:?}", got.map(|(_, t)| t));
        }
    }

    #[test]
    fn templates_refuse_what_cannot_render() {
        let p = Pattern::prepare("f($X, *$A)").expect("pattern");
        for (template, needle) in [
            ("", "deletes"),
            ("g(_)", "`_`"),
            ("g($Y)", "never captures"),
            ("g($A)", "binds *$A"),
            ("if $X:\n    pass", "compound statements"),
            ("x = $X\ny = 1", "in `rewrite:`, a sequence of statements"),
            ("global x", "`global`"),
            ("nonlocal x", "`nonlocal`"),
            // A comment outside every bracket would swallow the rest of
            // each site's line.
            ("g($X)  # note", "comment"),
            ("(g($X))  # note", "comment"),
            ("yield from $X", "write `(yield from $X)`"),
        ] {
            let e = Template::prepare(template, &p).expect_err(template);
            assert!(e.contains(needle), "{template}: {e}");
            // Pattern advice does not belong to a template.
            assert!(!e.contains("matches"), "{template}: {e}");
        }
    }

    /// D132's hazard, pinned: prefixing every line of a template changes the
    /// value of a triple-quoted string inside it and still parses. The
    /// string-aware re-indenter leaves those lines alone.
    #[test]
    fn reindentation_skips_lines_inside_strings() {
        let template = "f(\n    \"\"\"one\ntwo\n\"\"\",\n    $X,\n)";
        let p = Pattern::prepare("old($X)").expect("pattern");
        let t = Template::prepare(template, &p).expect("template");
        let src = "class A:\n    def m(self):\n        return old(1)\n";
        let parsed = ruff_python_parser::parse_module(src).expect("parses");
        let (hits, _) = matcher::hits(&p, &parsed, &[], false);
        let out = plan(src, &parsed, &hits, &p, &t)
            .expect("plans")
            .expect("edits")
            .text;
        assert_eq!(
            out,
            "class A:\n    def m(self):\n        return f(\n            \"\"\"one\ntwo\n\"\"\",\n            1,\n        )\n"
        );

        // Naive: every line start, strings or not. Parses, and is wrong.
        let tree = |code: &str| *parse_expression(code).expect("parses").into_syntax().body;
        let filled = template.replace("$X", "1");
        let naive = tree(&filled.replace('\n', "\n        "));
        let aware = tree(&out[out.find("f(").expect("a call")..out.len() - 1]);
        let want = tree(&filled);
        assert_ne!(ComparableExpr::from(&naive), ComparableExpr::from(&want));
        assert_eq!(ComparableExpr::from(&aware), ComparableExpr::from(&want));

        // The f-string boundary: a line starting exactly at the closing quote.
        let f = "f\"\"\"{a}\n\"\"\"";
        assert_eq!(indentable_line_starts(f), Vec::<usize>::new());
        assert_eq!(indentable_line_starts("g(\n1)"), vec![3]);
    }
}
