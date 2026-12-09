//! Edit computation and splicing.
//!
//! The conflict unit is the *edit* range, not the match range (D15). Because
//! edits are minimal, nested matches usually produce disjoint edits and both
//! apply cleanly; only genuine overlap aborts.
//!
//! Splicing goes through [`effective_range`] only (D14). A heredoc body lives
//! far from its `<<~FOO` token, and detaching one still *parses*, so no
//! downstream check would catch the mistake.

mod origin;
mod seam;
pub(crate) mod sequence;

pub(crate) use origin::Origin;

use crate::pattern::compare::{self, Atom};
use crate::pattern::generated;
use crate::pattern::matcher::{self, Bound, Env, Match};
use crate::pattern::metavar::{self, Arity};
use crate::pattern::prepare::{self, Prepared};
use crate::pattern::slots;
use ruby_prism::Node;
use std::cell::RefCell;

/// One replacement of a source span.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Edit {
    pub start: usize,
    pub end: usize,
    pub text: String,
}

/// Why a rewrite was refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// A deletion whose match does not occupy whole lines of its own.
    ///
    /// Removing it would leave a hole in an expression, and the result can
    /// still parse -- `x = a.name` becomes `x = ` and swallows the next line.
    PartialDeletion { text: String },
    /// Two edits overlap partially, so neither can be applied without
    /// corrupting the other (D15).
    Overlap { first: Edit, second: Edit },
    /// The rewritten source no longer parses, or parses to something other than
    /// intended. The whole transformation is discarded (DESIGN.md §7).
    VerifyFailed { message: String },
    /// A rewrite template applies an unknown transform to a sequence, e.g.
    /// `*$ITEMS.srot`. Emitting it as literal text would be a silent wrong
    /// rewrite, so it is reported (D33).
    UnknownTransform { name: String },
    /// Reordering a sequence would move a comment that shares a line with
    /// several elements, so it has no unambiguous owner (D35).
    AmbiguousComment,
    /// The rewritten site does not match the template it was written from.
    ///
    /// The splice produced valid Ruby that means something other than the rule
    /// asked for, which a reparse alone cannot see.
    TemplateMismatch { text: String, template: String },
    /// A metavariable holds different source text after the rewrite than it did
    /// before. The shape is right and the wrong bytes are inside it.
    CaptureMoved {
        capture: String,
        was: String,
        now: String,
    },
    /// A capture being spliced contains a heredoc, whose content is
    /// *discontiguous*: the `<<~FOO` token sits inline while the body lives
    /// after the enclosing line. Splicing it by range would drag along text
    /// belonging to the enclosing expression.
    ///
    /// `effective_range` stops an edit being truncated; it cannot make a
    /// heredoc movable. Until edits are computed as a structural diff -- where
    /// a capture that does not move is never spliced at all -- refusing is the
    /// honest answer (principle 2).
    DiscontiguousCapture { at: usize },
    /// A hash matched with its entries in another order than the pattern's, and
    /// the template cannot be applied by editing them in place. Re-rendering
    /// would replace the source's order with the template's -- changing what
    /// evaluates first and the order the hash iterates in -- so it is refused
    /// rather than guessed (D127).
    Reordered { what: &'static str, at: usize },
    /// rwr computed an edit that does not describe a span of the source. A bug
    /// in rwr, refused rather than applied or allowed to abort the run.
    Malformed { edit: Edit },
    /// A deletion would take or strand a comment, which may describe the
    /// deleted code or its neighbour -- no placement of it is safe to guess.
    Commented { at: usize },
    /// A deletion shares lines with a heredoc whose body sits elsewhere, and no
    /// single edit removes the one without the other.
    HeredocBeside { at: usize },
    /// The template's `_` would have to be written out, and it names nothing
    /// to write: it keeps what it matched only where the pattern has `_` in the
    /// same place.
    AnonymousRendered,
    /// Every site is what the template describes, but the rewritten file
    /// changed code outside them, starting at `at`.
    Disturbed { at: usize },
    /// A capture holding a splat, which starts at `at`, is written where it
    /// does not spread (`crate::splat`).
    Splat {
        capture: String,
        text: String,
        splat: crate::splat::Splat,
        at: usize,
    },
}

/// Where a refusal points, as the one-based line and column a reader looks up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Position {
    pub line: usize,
    pub col: usize,
}

impl Position {
    pub(crate) fn of(source: &[u8], offset: usize) -> Self {
        let (line, col) = crate::source::line_col(source, offset);
        Position { line, col }
    }
}

impl Refusal {
    /// The refusal as a reader sees it, its place found by `pos` from the
    /// offset the plan recorded -- which is in the text the rule read, and
    /// may not be the file's own after an earlier rule's rewrite.
    pub(crate) fn locate(&self, pos: impl Fn(usize) -> Position) -> crate::engine::Refusal {
        let at = match self {
            Refusal::Reordered { at, .. }
            | Refusal::Commented { at }
            | Refusal::HeredocBeside { at }
            | Refusal::Disturbed { at }
            | Refusal::Splat { at, .. } => Some(pos(*at)),
            // No place, or only a byte offset: a guessed line is worse than none.
            Refusal::PartialDeletion { .. }
            | Refusal::Overlap { .. }
            | Refusal::VerifyFailed { .. }
            | Refusal::UnknownTransform { .. }
            | Refusal::AmbiguousComment
            | Refusal::TemplateMismatch { .. }
            | Refusal::CaptureMoved { .. }
            | Refusal::DiscontiguousCapture { .. }
            | Refusal::Malformed { .. }
            | Refusal::AnonymousRendered => None,
        };
        crate::engine::Refusal {
            line: at.map(|p| p.line),
            reason: Shown { refusal: self, at }.to_string(),
        }
    }
}

impl std::fmt::Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line {}:{}", self.line, self.col)
    }
}

/// A refusal is a *product*, not a diagnostic: refusing rather than guessing is
/// the whole contract, and it costs the caller a round trip -- so it has to say
/// what happened in a sentence they can act on. These were being printed with
/// `{:?}`, so a typo'd sequence transform read `UnknownTransform { name: "srot" }`.
/// A refusal and the place it names.
struct Shown<'a> {
    refusal: &'a Refusal,
    at: Option<Position>,
}

impl std::fmt::Display for Shown<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let at = self.at.map(|p| p.to_string()).unwrap_or_default();
        match self.refusal {
            Refusal::PartialDeletion { text } => write!(
                f,
                "deleting `{text}` would leave a hole in the expression around it, \
                 and the result can still parse"
            ),
            Refusal::Overlap { first, second } => write!(
                f,
                "two edits overlap and neither can apply without corrupting the other \
                 ({}..{} and {}..{})",
                first.start, first.end, second.start, second.end
            ),
            Refusal::VerifyFailed { message } => {
                write!(f, "the rewritten source did not verify: {message}")
            }
            Refusal::UnknownTransform { name } => write!(
                f,
                "`.{name}` is not a sequence transform -- expected `.sort`, `.uniq` or \
                 `.reverse`. Emitting it as literal text would write `.{name}` into your source"
            ),
            Refusal::AmbiguousComment => write!(
                f,
                "a comment shares a line with elements being reordered and could describe \
                 either neighbour, so there is no way to say which it belongs to"
            ),
            Refusal::TemplateMismatch { text, template } => write!(
                f,
                "the rewrite produced `{text}`, which is not what `{template}` describes -- valid \
                 Ruby, and not the transformation the rule asked for"
            ),
            Refusal::CaptureMoved { capture, was, now } => write!(
                f,
                "the rewrite moved ${capture}: it captured `{was}` before and `{now}` after, so \
                 the result has the right shape around the wrong code"
            ),
            Refusal::DiscontiguousCapture { at } => write!(
                f,
                "a capture at byte {at} contains a heredoc, whose body sits outside the \
                 expression -- splicing it by range would drag along surrounding text"
            ),
            Refusal::Reordered { what, .. } => write!(
                f,
                "the {what} at {at} lists its entries in another order than the pattern, and \
                 the template cannot be applied without moving them -- write the template's \
                 entries in the pattern's order so each is edited where it stands"
            ),
            Refusal::Commented { .. } => write!(
                f,
                "a comment at {at} sits beside code this rewrite would delete, and may \
                 describe it or its neighbour -- rwr will not delete or move it; edit this site \
                 by hand"
            ),
            Refusal::HeredocBeside { .. } => write!(
                f,
                "the code to delete at {at} shares its lines with a heredoc whose body sits \
                 further down, and no single edit removes one without the other -- edit this \
                 site by hand"
            ),
            Refusal::Splat {
                capture,
                text,
                splat,
                ..
            } => write!(f, "{at}: {}", crate::splat::refusal(capture, text, *splat)),
            Refusal::AnonymousRendered => write!(
                f,
                "the template's `_` would have to be written out here, and `_` names nothing \
                 to write -- it keeps what it matched only where the pattern has `_` in the \
                 same place; name it (`$B`) on both sides instead"
            ),
            Refusal::Disturbed { .. } => write!(
                f,
                "{at}: the rewritten file does not read as the original with only the matched \
                 sites changed"
            ),
            Refusal::Malformed { edit } => write!(
                f,
                "rwr computed an edit it cannot apply (bytes {}..{}) -- a bug in rwr; the \
                 file is left as it was",
                edit.start, edit.end
            ),
        }
    }
}

/// The span a node truly occupies, including content its own location excludes.
///
/// A heredoc's `closing_loc` sits past its body, so unioning every location the
/// node and its descendants carry extends the range over content that
/// `node.location()` stops short of. Only the end extends: heredoc bodies
/// always follow their opening token, never precede it.
///
/// It stops *short* of one byte, though: see [`heredoc_closing`].
pub(crate) fn effective_range(node: &Node<'_>) -> (usize, usize) {
    let base = node.location();
    let start = base.start_offset();
    let mut end = base.end_offset();

    let mut stack = vec![generated::dup(node)];
    while let Some(current) = stack.pop() {
        end = end.max(current.location().end_offset());
        let terminator = heredoc_closing(&current);
        for (s, e) in generated::locations(&current) {
            // The terminator is taken below, without its line break.
            if terminator.as_ref().is_some_and(|t| t.start_offset() == s) {
                continue;
            }
            end = end.max(e);
        }
        if let Some(t) = &terminator {
            end = end.max(t.start_offset() + without_line_break(t.as_slice()).len());
        }
        stack.extend(generated::children(&current));
    }
    (start, end)
}

/// A heredoc's terminator location -- `EOS` plus the newline ending its line.
///
/// `None` for a quoted string, whose closing delimiter sits inside the node's
/// own span; a heredoc is exactly the string whose terminator does not.
///
/// That trailing newline is the one thing `effective_range` must *not* cover.
/// It ends the line the edit leaves behind, not the heredoc: swallow it and
/// `foo(<<~EOS) ... EOS` / `baz` rewrites to `barbaz`, two statements fused
/// into one and `baz` now an argument. Which still parses, so nothing
/// downstream notices (D14).
fn heredoc_closing<'pr>(node: &Node<'pr>) -> Option<ruby_prism::Location<'pr>> {
    let closing = match node {
        Node::StringNode { .. } => node.as_string_node()?.closing_loc()?,
        Node::InterpolatedStringNode { .. } => node.as_interpolated_string_node()?.closing_loc()?,
        Node::XStringNode { .. } => node.as_x_string_node()?.closing_loc(),
        Node::InterpolatedXStringNode { .. } => node.as_interpolated_x_string_node()?.closing_loc(),
        _ => return None,
    };
    (closing.end_offset() > node.location().end_offset()).then_some(closing)
}

/// `bytes` without the line break that ends it, if it has one.
fn without_line_break(bytes: &[u8]) -> &[u8] {
    let trimmed = bytes.strip_suffix(b"\n").unwrap_or(bytes);
    trimmed.strip_suffix(b"\r").unwrap_or(trimmed)
}

/// Whether a node's content runs past its own location -- true exactly when it
/// contains a heredoc, whose body sits outside the span the node reports.
fn is_discontiguous(node: &Node<'_>) -> bool {
    effective_range(node).1 > node.location().end_offset()
}

/// A node's own span, excluding any heredoc body that trails it.
fn own_range(node: &Node<'_>) -> (usize, usize) {
    let loc = node.location();
    (loc.start_offset(), loc.end_offset())
}

/// Whether a heredoc *opens* anywhere in `[start, end)`.
///
/// Deleting such a region strands the body further down the file as bare
/// statements -- text that usually still parses, so neither a reparse nor
/// [`template_holds`] would see it.
fn heredoc_opens_within(node: &Node<'_>, start: usize, end: usize) -> bool {
    let mut stack = vec![generated::dup(node)];
    while let Some(current) = stack.pop() {
        let at = current.location().start_offset();
        if (start..end).contains(&at) && heredoc_closing(&current).is_some() {
            return true;
        }
        stack.extend(generated::children(&current));
    }
    false
}

/// Whether a heredoc body or terminator lies anywhere in `[start, end)`.
///
/// A heredoc opened before the range keeps its body after its opening line, so
/// a deletion from that line reaching a later one would take the body with it.
fn heredoc_body_within(node: &Node<'_>, source: &[u8], start: usize, end: usize) -> bool {
    let mut stack = vec![generated::dup(node)];
    while let Some(current) = stack.pop() {
        if heredoc_closing(&current).is_some() {
            let (_, body_end) = effective_range(&current);
            let opened = current.location().end_offset();
            let body_start = source[opened..]
                .iter()
                .position(|b| *b == b'\n')
                .map_or(source.len(), |n| opened + n + 1);
            if body_start < end && start < body_end {
                return true;
            }
        }
        stack.extend(generated::children(&current));
    }
    false
}

/// The source text a capture stands for, preserving its original formatting.
fn captured_text<'a>(bound: &Bound<'_>, source: &'a [u8]) -> Result<Option<&'a [u8]>, Refusal> {
    match bound {
        Bound::One(node) => {
            if is_discontiguous(node) {
                return Err(Refusal::DiscontiguousCapture {
                    at: node.location().start_offset(),
                });
            }
            let (s, e) = effective_range(node);
            Ok(Some(&source[s..e]))
        }
        Bound::Many(nodes) => {
            if nodes.iter().any(is_discontiguous) {
                let at = nodes
                    .iter()
                    .find(|n| is_discontiguous(n))
                    .map_or(0, |n| n.location().start_offset());
                return Err(Refusal::DiscontiguousCapture { at });
            }
            let (Some(first), Some(last)) = (nodes.first(), nodes.last()) else {
                return Ok(None);
            };
            // Span the whole run rather than re-joining the elements, so the
            // separators and layout the author wrote survive untouched.
            Ok(Some(
                &source[effective_range(first).0..effective_range(last).1],
            ))
        }
        Bound::Name(_) => Ok(None),
    }
}

/// Render a rewrite template, substituting captures with their original source.
///
/// The captured subtrees keep their exact formatting; the template governs
/// everything around them.
/// Whether two nodes' atoms mean the same thing.
///
/// A metavariable substitutes to a *different placeholder identifier* in the
/// pattern and the template -- `$P` may be `rwr_mv_2` in one and `rwr_mv_1` in
/// the other -- so comparing atom bytes reports a difference where there is
/// none, and alignment gives up on every pattern with a metavariable in a name
/// position. Placeholders are compared by the metavariable they stand for.
fn atoms_correspond(
    pattern: &Node<'_>,
    template: &Node<'_>,
    prepared: &Prepared,
    t_prepared: &Prepared,
) -> bool {
    let (p_atoms, t_atoms) = (generated::atoms(pattern), generated::atoms(template));
    if p_atoms.len() != t_atoms.len() {
        return false;
    }
    p_atoms.iter().zip(&t_atoms).all(|(p, t)| match (p, t) {
        (Atom::Name(pn), Atom::Name(tn)) => {
            let meta = |bytes: &[u8], prep: &Prepared| {
                std::str::from_utf8(bytes)
                    .ok()
                    .and_then(|s| prep.bindings.get(s))
                    .and_then(|b| b.name.clone())
            };
            match (meta(pn, prepared), meta(tn, t_prepared)) {
                (Some(a), Some(b)) => a == b,
                (None, None) => pn == tn,
                // A placeholder on one side only is a genuine difference.
                _ => false,
            }
        }
        _ => p == t,
    })
}

/// Align a template against one of the pattern's children, deleting whatever
/// surrounded it in the target.
///
/// Conservative: it takes the first child that aligns, and alignment already
/// requires matching shape and corresponding metavariables, so an accidental
/// match is unlikely. Failing returns `None` and the caller replaces the whole
/// span -- correct, merely non-minimal.
fn unwrap_to_subtree(
    d: &Diff<'_, '_>,
    p_kids: &[Node<'_>],
    template: &Node<'_>,
    x_kids: &[Node<'_>],
    target: &Node<'_>,
) -> Option<Vec<Edit>> {
    if p_kids.len() != x_kids.len() {
        return None;
    }
    for (p_child, x_child) in p_kids.iter().zip(x_kids) {
        let Some(mut edits) = structural_diff(d, p_child, template, x_child) else {
            continue;
        };
        // What surrounds the subtree is measured by the nodes' *own* spans, not
        // their effective ones. A heredoc inside the subtree pushes both
        // effective ends onto the terminator line, so they compare equal and
        // the trailing element is left standing -- `select { }.size` became
        // `count { }.size`, exit 0, no diagnostic.
        let (outer_start, outer_end) = own_range(target);
        let (inner_start, inner_end) = own_range(x_child);
        if outer_start > inner_start || inner_end > outer_end {
            continue;
        }
        // A heredoc opening in what is being deleted is a different problem:
        // the body would be stranded, and no contiguous edit can express the
        // fix. Give up here and let the caller re-render the whole node, which
        // either covers the heredoc entire or refuses on the capture.
        if heredoc_opens_within(target, outer_start, inner_start)
            || heredoc_opens_within(target, inner_end, outer_end)
        {
            return None;
        }
        if outer_start < inner_start {
            edits.push(Edit {
                start: outer_start,
                end: inner_start,
                text: String::new(),
            });
        }
        if inner_end < outer_end {
            edits.push(Edit {
                start: inner_end,
                end: outer_end,
                text: String::new(),
            });
        }
        return Some(edits);
    }
    None
}

/// A container's span between its delimiters, for sequence transforms.
fn inner_span(node: &Node<'_>) -> Option<(usize, usize)> {
    let (open, close) = match node {
        Node::ArrayNode { .. } => {
            let a = node.as_array_node()?;
            (a.opening_loc()?, a.closing_loc()?)
        }
        Node::HashNode { .. } => {
            let h = node.as_hash_node()?;
            (h.opening_loc(), h.closing_loc())
        }
        _ => return None,
    };
    Some((open.end_offset(), close.start_offset()))
}

/// Whether a template's text ends inside a comment, so that spliced mid-line
/// it comments out the rest of each site's line. A comment with template
/// after it is closed off by its line break (`new($X) # why` / `.then`), which
/// is why the test is where the text ends, not which brackets enclose it.
pub(crate) fn ends_in_comment(template: &str, constants: &[String]) -> bool {
    let source = prepare::prepare_with(template, constants)
        .map_or_else(|_| template.to_string(), |p| p.source);
    let end = source.trim_end().len();
    ruby_prism::parse(source.as_bytes())
        .comments()
        .any(|c| c.location().end_offset() >= end)
}

/// A `.name` suffix directly after a metavariable in a template.
fn transform_suffix(template: &str, at: usize) -> Option<(&str, usize)> {
    let rest = template.get(at..)?.strip_prefix('.')?;
    let len = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .unwrap_or(rest.len());
    (len > 0).then(|| (&rest[..len], at + 1 + len))
}

pub(crate) fn render(
    template: &str,
    env: &Env<'_>,
    source: &[u8],
    inner: (usize, usize),
) -> Result<String, Refusal> {
    let vars = metavar::scan(template);
    let mut out = String::with_capacity(template.len());
    let mut cursor = 0;

    for var in &vars {
        let mut start = var.start;
        let mut end = var.end;

        // A transform is recognised only on a *sequence* capture: `$X.sort` on a
        // single capture is legitimate literal output, so arity disambiguates
        // (D33).
        let mut transformed: Option<String> = None;
        if var.arity == Arity::Many
            && let Some((name, after)) = transform_suffix(template, var.end)
        {
            let Some(transform) = sequence::Transform::parse(name) else {
                return Err(Refusal::UnknownTransform {
                    name: name.to_string(),
                });
            };
            let nodes = match var.name.as_ref().and_then(|n| env.get(n)) {
                Some(Bound::Many(nodes)) => nodes.as_slice(),
                _ => &[],
            };
            let Some(text) = sequence::render(source, nodes, transform, inner) else {
                return Err(Refusal::AmbiguousComment);
            };
            transformed = Some(text);
            end = after;
        }
        let replacement: Option<String> = match var.name.as_ref().and_then(|n| env.get(n)) {
            None => None,
            Some(Bound::Name(bytes)) => Some(String::from_utf8_lossy(bytes).into_owned()),
            Some(bound) => {
                captured_text(bound, source)?.map(|b| String::from_utf8_lossy(b).into_owned())
            }
        };

        let text = match transformed.or(replacement) {
            Some(text) => text,
            // An empty sequence: drop a separator that would otherwise dangle,
            // so `foo($A, *$REST)` with nothing left renders `foo(a)`.
            None if var.arity == Arity::Many => {
                // An empty sequence must not leave a dangling separator on
                // either side: `foo($A, *$R)` renders `foo(a)`, and
                // `{**$B, $K:}` renders `{k:}` rather than `{, k:}`.
                let head = &template[..var.start];
                let trimmed = head.trim_end();
                if trimmed.ends_with(',') {
                    start = trimmed.len() - 1;
                } else {
                    let tail = &template[end..];
                    let stripped = tail.trim_start();
                    if let Some(rest) = stripped.strip_prefix(',') {
                        end = template.len() - rest.trim_start().len();
                    }
                }
                String::new()
            }
            None if var.name.is_none() => return Err(Refusal::AnonymousRendered),
            None => String::new(),
        };

        out.push_str(&template[cursor..start.max(cursor)]);
        out.push_str(&text);
        cursor = end;
    }
    out.push_str(&template[cursor..]);
    Ok(out)
}

/// Turn matches into edits, keeping outermost on conflict and refusing on
/// partial overlap (D15).
pub(crate) fn plan(
    matches: &[Match<'_>],
    pattern_root: &Node<'_>,
    pattern_prepared: &Prepared,
    template: &str,
    source: &[u8],
    constants: &[String],
) -> Result<Planned, Refusal> {
    // The template is prepared and parsed once so its tree can be aligned
    // against the pattern's. Placeholder ids differ between the two, but both
    // resolve to the same metavariable names, which is what alignment keys on.
    // Seeded identically to the pattern, or the two trees would not align:
    // `$C = [...]` is a constant write on one side and a local write on the
    // other, and the diff would see a shape change that is not there.
    let t_prepared = prepare::prepare_with(template, constants).ok();
    let t_parsed = t_prepared
        .as_ref()
        .map(|p| ruby_prism::parse(p.source.as_bytes()));
    let t_node = t_parsed.as_ref().map(ruby_prism::ParseResult::node);
    // A template comment is in no node, so diffing would leave it out:
    // such a template is written whole.
    let t_root = t_node.as_ref().and_then(matcher::pattern_root).filter(|_| {
        t_parsed
            .as_ref()
            .is_some_and(|p| p.comments().next().is_none())
    });
    let slots = match (&t_node, &t_prepared) {
        (Some(program), Some(tp)) => slots::slots(program, tp),
        _ => Vec::new(),
    };

    // Each edit remembers which match produced it: a shape-changing rewrite
    // emits several edits for one site, so edits cannot stand in for sites.
    let mut edits: Vec<(usize, Edit)> = Vec::new();
    let comments = Comments::default();
    for (index, m) in matches.iter().enumerate() {
        // Minimal first: where pattern and template agree in shape, edit only
        // what differs and leave every untouched subtree's bytes alone.
        let minimal = match (&t_root, &t_prepared) {
            (Some(root), Some(tp)) => {
                let d = Diff {
                    prepared: pattern_prepared,
                    t_prepared: tp,
                    template_src: tp.source.as_bytes(),
                    env: &m.env,
                    source,
                    refusal: RefCell::new(None),
                    comments: &comments,
                };
                let found = structural_diff(&d, pattern_root, root, &m.node);
                if let Some(refusal) = d.refusal.into_inner() {
                    return Err(refusal);
                }
                found
            }
            _ => None,
        };
        match minimal {
            Some(found) if !found.is_empty() => {
                edits.extend(found.into_iter().map(|e| (index, e)));
            }
            // No difference at all: the rule is a no-op here.
            Some(_) => {}
            // An empty template is a deletion, and deletion means the *unit*:
            // the node, the comments written directly above it, and the line it
            // ends on. Replacing only the node's own bytes leaves its comment
            // stranded above a blank gap, which is not what anyone means by
            // deleting a method (D66).
            _ if template.trim().is_empty() => {
                let Some((start, end)) = sequence::unit_range(source, &m.node) else {
                    return Err(Refusal::PartialDeletion {
                        text: String::from_utf8_lossy(
                            &source[effective_range(&m.node).0..effective_range(&m.node).1],
                        )
                        .into_owned(),
                    });
                };
                edits.push((
                    index,
                    Edit {
                        start,
                        end,
                        text: String::new(),
                    },
                ));
            }
            // Re-rendering would write the template's order over the source's.
            None if !matcher::matches_in_order(pattern_root, &m.node, pattern_prepared, &m.env) => {
                return Err(Refusal::Reordered {
                    what: if m.node.as_def_node().is_some() {
                        "parameter list"
                    } else {
                        "hash"
                    },
                    at: m.node.location().start_offset(),
                });
            }
            // Shapes diverge, so fall back to replacing the whole span. Correct,
            // merely non-minimal.
            None => {
                let (start, end) = effective_range(&m.node);
                edits.push((
                    index,
                    Edit {
                        start,
                        end,
                        text: render(
                            template,
                            &m.env,
                            source,
                            inner_span(&m.node).unwrap_or_else(|| {
                                let l = m.node.location();
                                (l.start_offset(), l.end_offset())
                            }),
                        )?,
                    },
                ));
            }
        }
    }

    if let Some((_, edit)) = edits
        .iter()
        .find(|(_, e)| e.start > e.end || e.end > source.len())
    {
        return Err(Refusal::Malformed { edit: edit.clone() });
    }
    // An edit that writes the bytes already there changes nothing, so it is no
    // site; kept, a wider one would also swallow the real edits inside it.
    edits.retain(|(_, e)| source[e.start..e.end] != *e.text.as_bytes());

    // Outermost first: a wider edit that contains a narrower one wins, and the
    // contained match is dropped rather than applied against stale offsets.
    edits.sort_by_key(|(_, e)| (e.start, std::cmp::Reverse(e.end)));
    let mut dropped = 0usize;

    let mut kept: Vec<(usize, Edit)> = Vec::new();
    for (index, edit) in edits {
        match kept.last().map(|(_, e)| e) {
            Some(previous) if edit.start < previous.end => {
                if edit.end <= previous.end {
                    // Contained in a wider edit. Dropping it is correct -- its
                    // offsets are stale the moment the outer edit applies -- but
                    // the caller must be told, or a rule that needed two passes
                    // looks like one that finished (D15).
                    dropped += 1;
                    continue;
                }
                return Err(Refusal::Overlap {
                    first: previous.clone(),
                    second: edit,
                });
            }
            _ => kept.push((index, edit)),
        }
    }

    // Only a site that writes: one the template leaves alone, or one a wider
    // edit swallowed, puts no splat anywhere (a rerun meets the latter).
    if let Some((capture, splat, node)) = kept
        .iter()
        .find_map(|(i, _)| slots::misplaced(&slots, &matches[*i].env))
    {
        let (start, end) = effective_range(node);
        return Err(Refusal::Splat {
            capture: capture.to_string(),
            text: String::from_utf8_lossy(&source[start..end]).into_owned(),
            splat,
            at: start,
        });
    }

    // Tidy each seam, bounded by its neighbours so no edit reaches another (D128).
    let bounds: Vec<(usize, usize)> = (0..kept.len())
        .map(|k| {
            let floor = k.checked_sub(1).map_or(0, |p| kept[p].1.end);
            let ceil = kept.get(k + 1).map_or(source.len(), |(_, e)| e.start);
            (floor, ceil)
        })
        .collect();
    for ((_, edit), (floor, ceil)) in kept.iter_mut().zip(bounds) {
        *edit = seam::tidy(source, edit, floor, ceil);
    }

    // Whatever path produced an edit, a comment it covers must come out in its
    // text: a re-rendered span keeps only the comments inside its captures. An
    // empty template deletes a unit, doc comment and all (D66).
    for (_, edit) in kept.iter().filter(|_| !template.trim().is_empty()) {
        if let Some(at) = comments
            .all_within(source, edit.start, edit.end)
            .find(|&at| !edit.text.contains(comment_text(source, at)))
        {
            return Err(Refusal::Commented { at });
        }
    }

    // A site counts once however many edits it took, and only if one survived.
    let mut sites: Vec<usize> = kept.iter().map(|(i, _)| *i).collect();
    sites.sort_unstable();
    sites.dedup();
    // Where each change sits, and what its lines become.
    //
    // A count tells a reader how much there is; a location tells a CI annotation
    // where to point; and the replacement text is what lets a review comment
    // carry an *applicable* suggestion rather than a description of one.
    //
    // Expanded to whole lines because that is the unit a suggestion replaces --
    // GitHub's `suggestion` block substitutes the commented lines entire, so a
    // byte-range replacement would need the rest of the line reconstructed
    // anyway. Which is also why the grouping is by *line* and not by match: two
    // pairs of one hash are two sites sharing one line, and rendering each
    // against the untouched line makes applying either revert the other.
    let mut spans: Vec<(usize, usize, Vec<&Edit>)> = Vec::new();
    for (_, edit) in &kept {
        let from = source[..edit.start]
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |n| n + 1);
        let to = source[edit.end..]
            .iter()
            .position(|b| *b == b'\n')
            .map_or(source.len(), |n| edit.end + n);
        match spans.last_mut() {
            // `kept` is ordered by start, so only the previous group can reach
            // this edit's lines.
            Some(last) if from <= last.1 => {
                last.1 = last.1.max(to);
                last.2.push(edit);
            }
            _ => spans.push((from, to, vec![edit])),
        }
    }
    let at: Vec<Site> = spans
        .into_iter()
        .map(|(from, to, mut mine)| {
            // Applied back to front so each edit's offsets stay valid.
            mine.sort_by_key(|e| std::cmp::Reverse(e.start));
            let mut text = source[from..to].to_vec();
            for edit in mine {
                let (a, b) = (edit.start - from, edit.end - from);
                text.splice(a..b, edit.text.bytes());
            }
            Site {
                start: from,
                end: to,
                replacement: String::from_utf8_lossy(&text).into_owned(),
            }
        })
        .collect();
    let mut paired: Vec<SiteCaptures> = sites
        .iter()
        .filter_map(|index| {
            let m = matches.get(*index)?;
            Some((effective_range(&m.node), captured_texts(&m.env, source)))
        })
        .collect();
    paired.sort_by_key(|(span, _)| *span);
    let (matched, captures): (Vec<_>, Vec<_>) = paired.into_iter().unzip();
    Ok(Planned {
        sites: sites.len(),
        at,
        edits: kept.into_iter().map(|(_, e)| e).collect(),
        dropped,
        matched,
        captures,
    })
}

/// One changed site, as whole lines and their replacement.
#[derive(Debug, Clone)]
pub(crate) struct Site {
    pub start: usize,
    pub end: usize,
    /// What `source[start..end]` becomes -- directly usable as the body of a
    /// GitHub `suggestion` block.
    pub replacement: String,
}

/// Edits to apply, and how many matches were dropped as contained.
#[derive(Debug)]
pub(crate) struct Planned {
    pub edits: Vec<Edit>,
    /// Matched sites that changed. A shape-changing rewrite emits several edits
    /// for one site, so reporting `edits.len()` overstates what a reader sees
    /// in the diff.
    pub sites: usize,
    /// Each changed run of lines and what it becomes -- one per suggestion, so
    /// sites sharing a line are one entry and `at.len() <= sites`.
    pub at: Vec<Site>,
    /// Matches skipped because a wider edit covered them. Non-zero means a
    /// rerun will make further progress -- the retryable outcome (exit 4).
    pub dropped: usize,
    /// Each changed site's matched node, as a span in the *pre-edit* source.
    ///
    /// Kept so the result can be checked against the template it came from:
    /// shifted by the edits, this is where the rewritten node lands.
    pub matched: Vec<(usize, usize)>,
    /// What each site's metavariables captured, as source text, aligned with
    /// `matched`. Compared against what they capture in the *result*, which is
    /// how a correct shape wrapped around the wrong capture is caught.
    pub captures: Vec<Vec<Capture>>,
}

/// Apply edits to source. Edits must be disjoint and sorted, as [`plan`] leaves
/// them.
pub(crate) fn apply(source: &[u8], edits: &[Edit]) -> String {
    let mut out = String::with_capacity(source.len());
    let mut cursor = 0;
    for edit in edits {
        out.push_str(&String::from_utf8_lossy(&source[cursor..edit.start]));
        out.push_str(&edit.text);
        cursor = edit.end;
    }
    out.push_str(&String::from_utf8_lossy(&source[cursor..]));
    out
}

/// Every check a rule's rewritten text must pass before it replaces
/// `original`'s source, or the whole transformation is discarded (DESIGN.md
/// §7): it parses, each site is what the template describes, and nothing
/// outside the sites changed. One parse serves all three.
///
/// The site check cannot see a splice that disturbs its neighbours, and the
/// outside check cannot see a wrong-but-valid splice inside a site, which is
/// what `effective_range` and [`template_holds`] are for.
pub(crate) fn check(
    original: &Node<'_>,
    rewritten: &str,
    planned: &Planned,
    template: &str,
    constants: &[String],
) -> Result<(), Refusal> {
    let parsed = ruby_prism::parse(rewritten.as_bytes());
    if let Some(e) = parsed.errors().next() {
        return Err(Refusal::VerifyFailed {
            message: e.message().to_string(),
        });
    }
    let tree = parsed.node();
    template_holds(
        &tree,
        rewritten,
        &planned.matched,
        &planned.captures,
        &planned.edits,
        template,
        constants,
    )?;
    let sites = Sites {
        spans: &planned.matched,
        deleted: template.trim().is_empty(),
    };
    match sites.first_difference(original, &tree) {
        None => Ok(()),
        Some(at) => Err(Refusal::Disturbed { at }),
    }
}

/// The matched sites of one rule, as spans of the source it read. The only
/// places the rewritten tree may differ from the original.
struct Sites<'a> {
    /// Sorted by start, as [`Planned::matched`] is.
    spans: &'a [(usize, usize)],
    /// The template is empty, so each site is gone rather than replaced.
    deleted: bool,
}

impl Sites<'_> {
    fn holds(&self, node: &Node<'_>) -> bool {
        let start = node.location().start_offset();
        let from = self.spans.partition_point(|(s, _)| *s < start);
        let mut here = self.spans[from..].iter().take_while(|(s, _)| *s == start);
        // `effective_range` walks the subtree, so only for a node that starts
        // where a site does.
        here.next().is_some_and(|first| {
            let span = effective_range(node);
            *first == span || here.any(|s| *s == span)
        })
    }

    /// Whether a deletion leaves no trace of `node` in the rewritten tree:
    /// it is a site, or a list every element of which is.
    fn vanishes(&self, node: &Node<'_>) -> bool {
        self.deleted
            && (self.holds(node)
                || (is_list(node) && {
                    let children = generated::children(node);
                    !children.is_empty() && children.iter().all(|c| self.vanishes(c))
                }))
    }

    /// Where `original` first differs from `rewritten` outside the sites, as
    /// an offset into the original source: structural equality ([`compare`],
    /// locations ignored) with each site a hole. A site's own content is
    /// [`template_holds`]'s to judge.
    ///
    /// This is what catches an edit that is right where it lands and wrong
    /// beside it -- a template comment swallowing the rest of its line, an
    /// operator rebinding its neighbour -- whatever the cause.
    fn first_difference(&self, original: &Node<'_>, rewritten: &Node<'_>) -> Option<usize> {
        // Iterative: a tree nested deeper than the stack is valid input.
        let mut stack = vec![(generated::dup(original), generated::dup(rewritten))];
        while let Some((o, r)) = stack.pop() {
            if self.holds(&o) {
                continue;
            }
            let oc: Vec<Node<'_>> = generated::children(&o)
                .into_iter()
                .filter(|c| !is_empty_list(c) && !self.vanishes(c))
                .collect();
            let rc: Vec<Node<'_>> = generated::children(&r)
                .into_iter()
                .filter(|c| !is_empty_list(c))
                .collect();
            if std::mem::discriminant(&o) != std::mem::discriminant(&r)
                || generated::atoms(&o) != generated::atoms(&r)
                || oc.len() != rc.len()
            {
                return Some(o.location().start_offset());
            }
            stack.extend(oc.into_iter().zip(rc).rev());
        }
        None
    }
}

/// A node that only holds a list, and is left out of the tree once the list
/// is empty: `foo(\n  x\n)` without `x` has no arguments node at all.
fn is_list(node: &Node<'_>) -> bool {
    matches!(
        node,
        Node::StatementsNode { .. } | Node::ArgumentsNode { .. } | Node::KeywordHashNode { .. }
    )
}

/// An empty list, which some places keep (a program's statements) and others
/// drop: either way it holds no code.
fn is_empty_list(node: &Node<'_>) -> bool {
    is_list(node) && generated::children(node).is_empty()
}

/// One site's matched span paired with what its metavariables captured.
type SiteCaptures = ((usize, usize), Vec<Capture>);

/// What one metavariable held, and where it held it.
///
/// The span is in pre-edit coordinates and is what makes a *nested* rewrite
/// distinguishable from a corrupted splice: another site sitting inside this
/// span rewrote the capture legitimately, and comparing text across that is
/// comparing two different questions.
#[derive(Debug, Clone)]
pub(crate) struct Capture {
    pub name: String,
    pub text: String,
    pub start: usize,
    pub end: usize,
}

/// What each metavariable captured, as source text and span.
///
/// A capture rwr cannot render contiguously -- a heredoc -- yields nothing and
/// is simply absent, so it is never compared rather than compared wrongly. A
/// bare name binding has no span and is likewise absent.
fn captured_texts(env: &Env<'_>, source: &[u8]) -> Vec<Capture> {
    let mut out: Vec<Capture> = env
        .iter()
        .filter_map(|(name, bound)| {
            let text = captured_text(bound, source).ok()??;
            let (start, end) = match bound {
                Bound::One(node) => effective_range(node),
                Bound::Many(nodes) => (
                    effective_range(nodes.first()?).0,
                    effective_range(nodes.last()?).1,
                ),
                Bound::Name(_) => return None,
            };
            Some(Capture {
                name: name.clone(),
                text: String::from_utf8_lossy(text).into_owned(),
                start,
                end,
            })
        })
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Check that each rewritten site is now what the template said it would be.
///
/// A reparse catches a splice that produces invalid Ruby. It
/// cannot catch one that produces *valid* Ruby meaning something else, and its
/// own comment says so: `!$X.empty?` -> `$X.any?` once wrote `any?xs`, which
/// Ruby reads as `any?(xs)`, and every check passed. This is the one that
/// notices, by asking the obvious question afterwards -- does the node we just
/// wrote match the template we wrote it from?
///
/// **Conservative by construction.** Anything it cannot check it skips, and a
/// skip is never a failure: refusing a correct rewrite is worse than missing an
/// incorrect one, because the first breaks a working run and the second leaves
/// things exactly as they were before this existed. It declines to judge an
/// empty template (a deletion has no shape to check), a template carrying a
/// sequence transform (`*$ITEMS.sort` is an instruction, not output), one that
/// is not a single expression, and any site whose node it cannot locate again.
///
/// Only the *shape* is checked, not the bindings: metavariables match freely
/// here. A splice that puts the right shape around the wrong capture is a
/// narrower bug than one that mangles the shape, and this is the cheap half.
fn template_holds(
    tree: &Node<'_>,
    rewritten: &str,
    matched: &[(usize, usize)],
    captures: &[Vec<Capture>],
    edits: &[Edit],
    template: &str,
    constants: &[String],
) -> Result<(), Refusal> {
    if template.trim().is_empty()
        || metavar::scan(template)
            .iter()
            .any(|v| v.arity != Arity::One)
    {
        return Ok(());
    }
    let Some(prepared) = prepare::prepare_with(template, constants).ok() else {
        return Ok(());
    };
    let parsed_pattern = ruby_prism::parse(prepared.source.as_bytes());
    let pattern_node = parsed_pattern.node();
    let Some(root) = matcher::pattern_root(&pattern_node) else {
        return Ok(());
    };

    for (index, (start, end)) in matched.iter().enumerate() {
        let (from, to) = (shifted(edits, *start), shifted(edits, *end));
        let Some(node) = node_at(tree, from, to) else {
            continue;
        };
        let found = matcher::search(&root, &node, &prepared, &matcher::Criteria::none());
        let text = || {
            rewritten
                .get(from..to)
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        // The match rooted at the node itself, not one nested inside it: a
        // template that also matches a sub-expression would otherwise be checked
        // against the wrong thing.
        let Some(whole) = found
            .iter()
            .find(|m| effective_range(&m.node) == (from, to))
        else {
            return Err(Refusal::TemplateMismatch {
                text: text(),
                template: template.trim().to_string(),
            });
        };

        // Shape agrees. Now the captures: a metavariable the template carries
        // over from the pattern must hold the same source text afterwards,
        // because a capture is spliced verbatim. This is what catches the right
        // shape wrapped around the wrong bytes -- `foo($A, $B)` emitted with the
        // arguments swapped matches its own template perfectly.
        let after = captured_texts(&whole.env, rewritten.as_bytes());
        let Some(before) = captures.get(index) else {
            continue;
        };
        for capture in before {
            // A *different* site sitting inside this capture rewrote it, and
            // legitimately: `$R.freeze` over `x.freeze.freeze` captures
            // `x.freeze` on the outer match and rewrites it on the inner one, so
            // the text differs for a reason that is the rule working. Comparing
            // across that refused a correct rewrite outright.
            //
            // The site's own edits never land inside its own captures -- a
            // capture is carried over verbatim -- so an edit there is still a
            // corrupted splice and is still caught.
            if matched
                .iter()
                .enumerate()
                .any(|(other, (s, e))| other != index && *s >= capture.start && *e <= capture.end)
            {
                continue;
            }
            let Some(now) = after.iter().find(|c| c.name == capture.name) else {
                // Dropped by the template, or not renderable on one side. Either
                // way there is nothing to compare, and inventing a comparison is
                // how a checker starts refusing correct work.
                continue;
            };
            if now.text != capture.text {
                return Err(Refusal::CaptureMoved {
                    capture: capture.name.clone(),
                    was: capture.text.clone(),
                    now: now.text.clone(),
                });
            }
        }
    }
    Ok(())
}

/// Where an offset lands once `edits` are applied.
///
/// Edits are disjoint and sorted, so an offset is displaced by every edit that
/// finishes at or before it -- the site's own edits included, which is what puts
/// its end in the right place.
fn shifted(edits: &[Edit], offset: usize) -> usize {
    let delta: isize = edits
        .iter()
        .filter(|e| e.end <= offset)
        .map(|e| e.text.len() as isize - (e.end - e.start) as isize)
        .sum();
    (offset as isize + delta).max(0) as usize
}

/// The node occupying exactly `from..to`, if one does.
///
/// Exact rather than containing: a node that merely spans the range is the
/// enclosing statement, and matching a template against that asks a different
/// question than the one intended.
fn node_at<'pr>(tree: &Node<'pr>, from: usize, to: usize) -> Option<Node<'pr>> {
    let mut stack = vec![generated::dup(tree)];
    while let Some(node) = stack.pop() {
        let (s, e) = effective_range(&node);
        if s == from && e == to {
            return Some(node);
        }
        if s <= from && e >= to {
            stack.extend(generated::children(&node));
        }
    }
    None
}

/// The source's comment spans, parsed only once a `#` makes them worth asking.
#[derive(Default)]
struct Comments(std::cell::OnceCell<Vec<(usize, usize)>>);

impl Comments {
    /// The start of the first comment overlapping `[from, to)`.
    fn within(&self, source: &[u8], from: usize, to: usize) -> Option<usize> {
        self.all_within(source, from, to).next()
    }

    /// The start of each comment overlapping `[from, to)`.
    fn all_within<'s>(
        &'s self,
        source: &[u8],
        from: usize,
        to: usize,
    ) -> impl Iterator<Item = usize> + 's {
        let worth_asking = from < to
            && source
                .get(from..to)
                .is_some_and(|text| text.contains(&b'#'));
        let spans: &[(usize, usize)] = if worth_asking {
            self.0.get_or_init(|| {
                ruby_prism::parse(source)
                    .comments()
                    .map(|c| (c.location().start_offset(), c.location().end_offset()))
                    .collect()
            })
        } else {
            &[]
        };
        spans
            .iter()
            .filter(move |&&(s, e)| s < to && from < e)
            .map(|&(s, _)| s)
    }
}

/// The comment starting at `at`, to the end of its line.
fn comment_text(source: &[u8], at: usize) -> &str {
    let len = source[at..]
        .iter()
        .position(|b| *b == b'\n')
        .unwrap_or(source.len() - at);
    std::str::from_utf8(&source[at..at + len])
        .unwrap_or_default()
        .trim_end()
}

/// What a structural diff reads, and the refusal it may record.
struct Diff<'a, 'pr> {
    prepared: &'a Prepared,
    t_prepared: &'a Prepared,
    template_src: &'a [u8],
    env: &'a Env<'pr>,
    source: &'a [u8],
    /// Why the site must not be edited at all, once some part of the diff has
    /// found a reason -- a comment or heredoc a deletion would take. Recorded
    /// rather than returned as `None`, which would let a coarser path re-render
    /// over the very thing that declined.
    refusal: RefCell<Option<Refusal>>,
    comments: &'a Comments,
}

impl Diff<'_, '_> {
    /// Where the first comment overlapping `[from, to)` starts.
    fn comment_within(&self, from: usize, to: usize) -> Option<usize> {
        self.comments.within(self.source, from, to)
    }

    /// Record why this site is refused, keeping the first reason found.
    fn refuse(&self, refusal: Refusal) {
        self.refusal.borrow_mut().get_or_insert(refusal);
    }
}

/// Structural-diff editing: emit edits only where pattern and template differ.
///
/// Rendering a whole template re-imposes its layout on everything it covers,
/// which is why a multiline chain collapses and a `do ... end` block comes back
/// as braces. Aligning the two trees instead means an unchanged subtree is
/// never spliced, so its formatting -- and any heredoc inside it -- survives.
///
/// Deliberately conservative: it descends only while the two trees agree in
/// shape and gives up the moment they diverge, leaving the caller to replace the
/// whole span. Giving up is always *correct*, merely non-minimal, which is the
/// right direction to be wrong in.
///
/// **Scope today:** same-shape rewrites, where pattern and template differ only
/// in atoms. That covers renames, the largest rule family. A shape-changing
/// rewrite -- `$R.select { .. }.first` -> `$R.detect { .. }`, which drops an
/// enclosing call -- still falls back to full replacement.
/// The metavariable a body-position lone placeholder stands for.
///
/// `def foo; $B; end` parses its body as a `StatementsNode` holding one
/// placeholder. The matcher binds that to the target's whole body whatever shape
/// it has (D73), so the diff has to recognise the same thing or it will call the
/// body diverged.
fn lone_placeholder(node: &Node<'_>, prepared: &Prepared) -> Option<String> {
    if !matches!(node, Node::StatementsNode { .. }) {
        return None;
    }
    let kids = generated::children(node);
    let [only] = kids.as_slice() else {
        return None;
    };
    matcher::placeholder_name(only, prepared)
}

fn structural_diff(
    d: &Diff<'_, '_>,
    pattern: &Node<'_>,
    template: &Node<'_>,
    target: &Node<'_>,
) -> Option<Vec<Edit>> {
    let Diff {
        prepared,
        t_prepared,
        template_src,
        env,
        source,
        ..
    } = *d;
    // Each side resolves placeholders through its *own* mapping: the pattern
    // and template are prepared separately, so `rwr_mv_1` may be `$SEL` in one
    // and `$P` in the other. Sharing one mapping silently misaligned them.
    let p_meta = matcher::placeholder_name(pattern, prepared);
    let t_meta = matcher::placeholder_name(template, t_prepared);

    // The same metavariable on both sides: this subtree is carried across
    // untouched, so emit nothing and let the original bytes stand.
    if let (Some(p), Some(t)) = (&p_meta, &t_meta) {
        return (p == t).then(Vec::new);
    }
    // A placeholder on one side only means the subtree is introduced or
    // dropped; there is no correspondence to edit through.
    if p_meta.is_some() || t_meta.is_some() {
        return None;
    }
    // `_` in the same place on both sides keeps whatever it matched, as a named
    // metavariable would; a body that is a lone `_` likewise.
    if (matcher::is_anonymous(pattern, prepared) && matcher::is_anonymous(template, t_prepared))
        || (matcher::is_anonymous_body(pattern, prepared)
            && matcher::is_anonymous_body(template, t_prepared))
    {
        return Some(Vec::new());
    }

    // A hash is diffed by key first, which deletes a dropped entry rather than
    // re-rendering its neighbours. Entries matched out of order have no other
    // correspondence: `unwrap_to_subtree` and `align` pair children by position.
    // Parameters likewise: keywords match by name, and `*`/`**` runs may sit
    // anywhere, so pairing by position would misalign them (D129).
    if matches!(pattern, Node::ParametersNode { .. }) {
        return entry_diff(d, pattern, template, target);
    }
    if matcher::is_hash(pattern) {
        let by_key = entry_diff(d, pattern, template, target);
        if by_key.is_some() || !matcher::matches_in_order(pattern, target, prepared, env) {
            return by_key;
        }
    }

    // An endless `def` is a different form, not a different atom. A target
    // already in the template's form has none to change.
    if endless(pattern) != endless(template) && endless(target) != endless(template) {
        return None;
    }

    let (p_kids, t_kids, x_kids) = (
        generated::children(pattern),
        generated::children(template),
        generated::children(target),
    );

    if let (Some(pd), Some(td), Some(_)) = (
        pattern.as_def_node(),
        template.as_def_node(),
        target.as_def_node(),
    ) && pd.parameters().is_some()
        && td.parameters().is_none()
        && pd.receiver().is_none()
        && td.receiver().is_none()
    {
        return parameters_dropped(d, pattern, template, target);
    }

    // Shapes differ. Before giving up, check whether the template corresponds to
    // a *subtree* of the pattern -- which is what a rewrite that unwraps looks
    // like. `$R.select { .. }.first -> $R.detect { .. }` drops an enclosing
    // call, so the template aligns with the pattern's receiver, and the edit is
    // that subtree's own differences plus deleting what surrounded it.
    if std::mem::discriminant(pattern) != std::mem::discriminant(template)
        || p_kids.len() != t_kids.len()
        || name_slot(pattern) != name_slot(template)
    {
        return unwrap_to_subtree(d, &p_kids, template, &x_kids, target);
    }

    // A body that is the same lone metavariable on both sides is carried across
    // untouched, whatever shape the target's body has. A `def` carrying `rescue`
    // has a `BeginNode` body rather than a `StatementsNode`, so without this the
    // diff called the body diverged, localized to the whole `def`, and emitted a
    // second edit that *contained* the correct one -- which was then dropped as
    // nested, leaving the file unchanged while the run claimed a rewrite and
    // asked to be run again forever.
    if let (Some(p_body), Some(t_body)) = (
        lone_placeholder(pattern, prepared),
        lone_placeholder(template, t_prepared),
    ) && p_body == t_body
    {
        return Some(Vec::new());
    }

    // The pattern's bare `widget` and the target's local-variable `widget` are
    // the same identifier under two node kinds (see `matcher::same_identifier`).
    // They correspond, so a rename reaches them and an untouched one emits
    // nothing; without this the receiver was re-rendered on every such site.
    if std::mem::discriminant(pattern) != std::mem::discriminant(target)
        && !matcher::same_identifier(pattern, target)
    {
        return None;
    }

    // Same shape, different name: the template may still be one of the
    // pattern's children (`$S.with(*$W).done` -> `$S.with(*$W)`). Carried across
    // as a subtree it keeps its bytes; aligned as a rename it re-renders.
    if !atoms_correspond(pattern, template, prepared, t_prepared)
        && let Some(edits) = unwrap_to_subtree(d, &p_kids, template, &x_kids, target)
    {
        return Some(edits);
    }

    // A sequence placeholder stands for a *run* of target children, so the two
    // child lists need not be the same length. Without this, every rule using
    // `*$REST` or `**$REST` fell straight through to whole-node replacement --
    // which is how hash shorthand reflowed multiline hashes onto one line.
    let aligned = align(&p_kids, &t_kids, &x_kids, prepared, t_prepared, env)?;

    let mut edits = Vec::new();

    // Atoms differing between pattern and template are the interesting case: a
    // method rename is exactly this, and it is one small edit over the name.
    if !atoms_correspond(pattern, template, prepared, t_prepared) {
        let (from, to) = (name_span(target)?, name_text(template, template_src)?);
        edits.push(Edit {
            start: from.0,
            end: from.1,
            text: to,
        });
    }

    // Not an atom, so the comparison above cannot see it.
    let operator = |n: &Node<'_>| matcher::call_operator(n).map(|l| l.as_slice().to_vec());
    match (operator(pattern), operator(template)) {
        (Some(p), Some(t)) if p != t => {
            let x = matcher::call_operator(target)?;
            if x.as_slice() != t.as_slice() {
                edits.push(Edit {
                    start: x.start_offset(),
                    end: x.end_offset(),
                    text: String::from_utf8_lossy(&t).into_owned(),
                });
            }
        }
        (p, t) if p.is_some() != t.is_some() => return None,
        _ => {}
    }

    for (p, t, x) in aligned {
        edits.extend(diff_child(d, p, t, x)?);
    }
    close_argument_gaps(d, target, &mut edits)?;
    drop_emptied_parentheses(target, source, &mut edits);
    Some(edits)
}

/// A definition whose template drops every parameter: delete the target's
/// parameter list -- with its parentheses unless the template writes `()` --
/// rename if asked, and diff the bodies, so the body keeps its bytes and the
/// definition its form. Pairing children by position cannot see this: the
/// pattern has a parameters child the template lacks.
fn parameters_dropped(
    d: &Diff<'_, '_>,
    pattern: &Node<'_>,
    template: &Node<'_>,
    target: &Node<'_>,
) -> Option<Vec<Edit>> {
    let Diff {
        prepared,
        t_prepared,
        template_src,
        ..
    } = *d;
    let (pd, td, xd) = (
        pattern.as_def_node()?,
        template.as_def_node()?,
        target.as_def_node()?,
    );
    let mut edits = Vec::new();
    if !atoms_correspond(pattern, template, prepared, t_prepared) {
        let (from, to) = (name_span(target)?, name_text(template, template_src)?);
        edits.push(Edit {
            start: from.0,
            end: from.1,
            text: to,
        });
    }

    let keep_parens = td.lparen_loc().is_some();
    let deletion = match (xd.lparen_loc(), xd.rparen_loc(), xd.parameters()) {
        (Some(open), Some(close), _) if keep_parens => (open.end_offset() < close.start_offset())
            .then(|| (open.end_offset(), close.start_offset(), String::new())),
        (Some(open), Some(close), _) => {
            Some((open.start_offset(), close.end_offset(), String::new()))
        }
        (None, None, Some(params)) => Some((
            xd.name_loc().end_offset(),
            effective_range(&params.as_node()).1,
            if keep_parens { "()" } else { "" }.to_string(),
        )),
        (None, None, None) if keep_parens => {
            let at = xd.name_loc().end_offset();
            Some((at, at, "()".to_string()))
        }
        (None, None, None) => None,
        _ => return None,
    };
    if let Some((start, end, text)) = deletion {
        if let Some(at) = d.comment_within(start, end) {
            d.refuse(Refusal::Commented { at });
            return None;
        }
        if heredoc_opens_within(target, start, end) {
            d.refuse(Refusal::HeredocBeside { at: start });
            return None;
        }
        edits.push(Edit { start, end, text });
    }

    match (pd.body(), td.body(), xd.body()) {
        // The same `_` or `$B` body on both sides keeps the target's, or its
        // absence.
        (Some(pb), Some(tb), _)
            if (matcher::is_anonymous_body(&pb, prepared)
                && matcher::is_anonymous_body(&tb, t_prepared))
                || lone_placeholder(&pb, prepared)
                    .is_some_and(|p| lone_placeholder(&tb, t_prepared) == Some(p)) => {}
        (Some(pb), Some(tb), Some(xb)) => edits.extend(diff_child(d, &pb, &tb, &xb)?),
        (None, None, None) => {}
        _ => return None,
    }
    Some(edits)
}

/// Widen each deletion of whole arguments over the separator they leave, so
/// `foo 1, status: 200` loses `, status: 200` and not just the entry -- a
/// stranded comma there makes the next line an argument. The separator is the
/// comma before the run, or after it when the run leads; a run that empties
/// the list takes a trailing comma too, and a call without parentheses its
/// space -- or, without a receiver, becomes `foo()`, since a bare `foo` may read
/// as a local variable and a bare `super` forwards everything. A comment or heredoc body in the separator refuses the
/// site.
fn close_argument_gaps(d: &Diff<'_, '_>, target: &Node<'_>, edits: &mut [Edit]) -> Option<()> {
    let source = d.source;
    // The arguments, whether the list is parenthesised, where a paren-less
    // list's leading space starts, and whether an emptied one needs `()` to
    // stay this call: a bare `foo` may be a local, and a bare `super` forwards
    // every argument the method received.
    let (arguments, block, parenthesised, name_end, needs_parens) =
        if let Some(call) = target.as_call_node() {
            (
                call.arguments(),
                call.block(),
                call.opening_loc().is_some(),
                call.message_loc().map(|m| m.end_offset()),
                call.receiver().is_none(),
            )
        } else if let Some(sup) = target.as_super_node() {
            (
                sup.arguments(),
                sup.block(),
                sup.lparen_loc().is_some(),
                Some(sup.keyword_loc().end_offset()),
                true,
            )
        } else {
            return Some(());
        };
    let mut items: Vec<Node<'_>> = arguments
        .map(|a| a.arguments().iter().collect())
        .unwrap_or_default();
    if let Some(block) = block
        && matches!(block, Node::BlockArgumentNode { .. })
    {
        items.push(block);
    }
    let n = items.len();
    let start = |i: usize| own_range(&items[i]).0;
    let end = |i: usize| {
        let effective = effective_range(&items[i]).1;
        match items.get(i + 1) {
            Some(next) if effective > own_range(next).0 => own_range(&items[i]).1,
            _ => effective,
        }
    };
    let blank = |a: usize, b: usize| a <= b && source[a..b].iter().all(u8::is_ascii_whitespace);
    // Whitespace and exactly one comma.
    let separator = |a: usize, b: usize| {
        a <= b
            && source[a..b].iter().filter(|c| **c == b',').count() == 1
            && source[a..b]
                .iter()
                .all(|c| c.is_ascii_whitespace() || *c == b',')
    };
    for edit in edits.iter_mut().filter(|e| e.text.is_empty()) {
        let Some(i) = (0..n).find(|&i| start(i) >= edit.start) else {
            continue;
        };
        let Some(j) = (0..n).rev().find(|&j| end(j) <= edit.end) else {
            continue;
        };
        if i > j || !blank(edit.start, start(i)) || !blank(end(j), edit.end) {
            continue;
        }
        let gap = if i > 0 {
            (end(i - 1), edit.start)
        } else if j + 1 < n {
            (edit.end, start(j + 1))
        } else {
            // A trailing comma, up to the closer or the end of the line.
            let to = closer_on_line(source, edit.end).unwrap_or_else(|| {
                let skip = source[edit.end..]
                    .iter()
                    .position(|b| !b.is_ascii_whitespace() && *b != b',')
                    .unwrap_or(source.len() - edit.end);
                edit.end + skip
            });
            (edit.end, to)
        };
        if let Some(at) = d.comment_within(gap.0, gap.1) {
            d.refuse(Refusal::Commented { at });
            return None;
        }
        if heredoc_body_within(target, source, gap.0, gap.1) {
            d.refuse(Refusal::HeredocBeside { at: edit.start });
            return None;
        }
        if i > 0 || j + 1 < n {
            if !separator(gap.0, gap.1) {
                return None;
            }
            edit.start = edit.start.min(gap.0);
            edit.end = edit.end.max(gap.1);
            continue;
        }
        // The list empties: a trailing comma goes with it.
        if let Some(comma) = source[gap.0..gap.1].iter().position(|c| *c == b',') {
            edit.end = gap.0 + comma + 1;
        }
        if !parenthesised {
            edit.start = name_end?;
            if needs_parens {
                edit.text = "()".to_string();
            }
        }
    }
    Some(())
}

/// Widen an edit that empties an explicit receiver's argument list over its
/// parentheses, so `x.foo(status: 200)` becomes `x.foo` rather than `x.foo()`.
///
/// Only with a receiver: a bare `foo` may read as a local variable. And only
/// where what follows `)` cannot become an argument once the parentheses are
/// gone -- `x.foo() -1` would turn into `x.foo(-1)`, and `x.foo() [1]` into
/// `x.foo([1])`.
fn drop_emptied_parentheses(target: &Node<'_>, source: &[u8], edits: &mut [Edit]) {
    // A definition's parentheses hold only its parameters, so they always go.
    let (open, close) = if let Some(def) = target.as_def_node() {
        let (Some(open), Some(close)) = (def.lparen_loc(), def.rparen_loc()) else {
            return;
        };
        (open, close)
    } else {
        let Some(call) = target.as_call_node() else {
            return;
        };
        let (Some(_), Some(open), Some(close)) =
            (call.receiver(), call.opening_loc(), call.closing_loc())
        else {
            return;
        };
        // Only after `.` or `&.` does a bare name stay a call: `X::Foo` is a
        // constant, and `x.()` has no name to leave behind.
        let dotted = call
            .call_operator_loc()
            .is_some_and(|op| matches!(op.as_slice(), b"." | b"&."));
        if !dotted
            || call.message_loc().is_none()
            || !ends_an_argumentless_call(&source[close.end_offset()..])
        {
            return;
        }
        (open, close)
    };
    // Whitespace alone may lie between the parentheses and what is deleted.
    let blank = |a: usize, b: usize| a <= b && source[a..b].iter().all(u8::is_ascii_whitespace);
    if let Some(edit) = edits.iter_mut().find(|e| {
        e.text.is_empty() && blank(open.end_offset(), e.start) && blank(e.end, close.start_offset())
    }) {
        edit.start = open.start_offset();
        edit.end = close.end_offset();
    }
}

/// Whether `rest`, the source after a call's `)`, cannot be read as that call's
/// argument once the parentheses go.
fn ends_an_argumentless_call(rest: &[u8]) -> bool {
    match rest.first() {
        None | Some(b'\n' | b'\r' | b'.' | b')' | b']' | b'}' | b',' | b';') => true,
        Some(b'&') => rest.get(1) == Some(&b'.'),
        Some(b' ' | b'\t') => {
            let word = rest.trim_ascii_start();
            let keyword = |k: &[u8]| {
                word.starts_with(k)
                    && !word
                        .get(k.len())
                        .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
            };
            matches!(word.first(), None | Some(b'{' | b'#' | b')' | b']' | b'}'))
                || [&b"do"[..], b"if", b"unless", b"and", b"or"]
                    .iter()
                    .any(|k| keyword(k))
        }
        _ => false,
    }
}

/// Diff a hash entry by entry, pairing them by key rather than position: each
/// entry the template keeps is edited where it stands and each it drops is
/// deleted with its separator, so the source's order and layout survive (D127).
///
/// `None` -- and so a re-render, which the caller refuses for an out-of-order
/// match -- when the template adds an entry or lists its entries in another
/// order than the pattern's. A deletion that would take or strand a comment or
/// a heredoc body refuses the site outright, so no coarser path re-renders it.
fn entry_diff(
    d: &Diff<'_, '_>,
    pattern: &Node<'_>,
    template: &Node<'_>,
    target: &Node<'_>,
) -> Option<Vec<Edit>> {
    let Diff {
        prepared,
        t_prepared,
        env,
        source,
        ..
    } = *d;
    if std::mem::discriminant(pattern) != std::mem::discriminant(template) {
        return None;
    }
    let (p_kids, t_kids, x_kids) = (
        generated::children(pattern),
        generated::children(template),
        generated::children(target),
    );

    // Which pattern entry each target entry belongs to: a named rest's from the
    // environment, a keyed entry's by the one entry it matches, and an
    // anonymous rest's by elimination.
    let mut owner: Vec<Option<usize>> = vec![None; x_kids.len()];
    let mut anonymous = None;
    for (pi, p) in p_kids.iter().enumerate() {
        if !matcher::is_rest(p, prepared) {
            continue;
        }
        let Some(name) = matcher::splat_placeholder_name(p, prepared) else {
            if anonymous.replace(pi).is_some() {
                return None;
            }
            continue;
        };
        let Some(Bound::Many(nodes)) = env.get(&name) else {
            return None;
        };
        for node in nodes {
            let xi = x_kids
                .iter()
                .position(|x| own_range(x) == own_range(node))?;
            if owner[xi].replace(pi).is_some() {
                return None;
            }
        }
    }
    for (pi, p) in p_kids.iter().enumerate() {
        if matcher::is_rest(p, prepared) {
            continue;
        }
        let mut candidates = (0..x_kids.len())
            .filter(|&xi| owner[xi].is_none())
            .filter(|&xi| matcher::matches_under(p, &x_kids[xi], prepared, env));
        let (Some(xi), None) = (candidates.next(), candidates.next()) else {
            return None;
        };
        owner[xi] = Some(pi);
    }
    for slot in &mut owner {
        if slot.is_none() {
            *slot = Some(anonymous?);
        }
    }

    // Which pattern entry each template entry keeps, in the pattern's order.
    let mut kept: Vec<(usize, usize)> = Vec::with_capacity(t_kids.len());
    for (ti, t) in t_kids.iter().enumerate() {
        let pi = p_kids
            .iter()
            .position(|p| entries_correspond(p, t, prepared, t_prepared))?;
        if kept.last().is_some_and(|&(last, _)| last >= pi) {
            return None;
        }
        kept.push((pi, ti));
    }

    let mut edits = Vec::new();
    for &(pi, ti) in &kept {
        if matcher::is_rest(&p_kids[pi], prepared) {
            continue;
        }
        let xi = owner.iter().position(|o| *o == Some(pi))?;
        edits.extend(diff_child(d, &p_kids[pi], &t_kids[ti], &x_kids[xi])?);
    }

    let dropped: Vec<bool> = owner
        .iter()
        .map(|o| !kept.iter().any(|&(pi, _)| *o == Some(pi)))
        .collect();
    if x_kids.is_empty() {
        return Some(edits);
    }
    let start = |i: usize| own_range(&x_kids[i]).0;
    // Where an entry's text ends before the next one: past its heredoc body,
    // unless the next entry shares the heredoc's opening line and so precedes it.
    let end = |i: usize| {
        let effective = effective_range(&x_kids[i]).1;
        match x_kids.get(i + 1) {
            Some(next) if effective > own_range(next).0 => own_range(&x_kids[i]).1,
            _ => effective,
        }
    };
    let mut i = 0;
    while i < x_kids.len() {
        if !dropped[i] {
            i += 1;
            continue;
        }
        let mut j = i;
        while j + 1 < x_kids.len() && dropped[j + 1] {
            j += 1;
        }
        // Take the separator before the run, or after it when the run leads.
        // An emptied list leaves its container to the caller and the seam.
        // A run that opens its own line and shares its last line with the next
        // entry takes the separator after it, so that entry keeps its line.
        let opens_line = |k: usize| source[end(k - 1)..start(k)].contains(&b'\n');
        let shares_next =
            |k: usize| k + 1 < x_kids.len() && !source[end(k)..start(k + 1)].contains(&b'\n');
        let (from, to) = if i > 0 && !(opens_line(i) && shares_next(j)) {
            (end(i - 1), end(j))
        } else if j + 1 < x_kids.len() {
            (start(i), start(j + 1))
        } else {
            (start(i), end(j))
        };
        // A comment beside a dropped entry may describe it or its neighbour.
        // A trailing run's comment may sit past the hash, before the closer; one
        // after the closer describes the whole call.
        let after = match x_kids.get(j + 1) {
            Some(_) => start(j + 1),
            None => closer_on_line(source, end(j)).unwrap_or_else(|| {
                source[end(j)..]
                    .iter()
                    .position(|b| *b == b'\n')
                    .map_or(source.len(), |n| end(j) + n)
            }),
        };
        // A leading run's comment may sit on the lines above it.
        let before = (i == 0).then(|| (lead_in(source, start(0)), start(0)));
        let commented = (i.max(1)..=j)
            .map(|k| (end(k - 1), start(k)))
            .chain(std::iter::once((end(j), after)))
            .chain(before)
            .find_map(|(a, b)| d.comment_within(a, b));
        if let Some(at) = commented {
            d.refuse(Refusal::Commented { at });
            return None;
        }
        // The separator before a run starts at the kept entry's own end, so a
        // heredoc body between it and the run sits inside what must go.
        let separator_from = if i > 0 {
            own_range(&x_kids[i - 1]).1
        } else {
            from
        };
        if heredoc_opens_within(target, from, to)
            || heredoc_body_within(target, source, separator_from, to)
        {
            d.refuse(Refusal::HeredocBeside { at: start(i) });
            return None;
        }
        edits.push(Edit {
            start: from,
            end: to,
            text: String::new(),
        });
        i = j + 1;
    }
    Some(edits)
}

/// Where the text leading up to `at` begins: the line before when `at` opens
/// its own line, since a comment there describes what follows it; otherwise
/// the start of `at`'s line.
fn lead_in(source: &[u8], at: usize) -> usize {
    let line_start = |to: usize| {
        source[..to]
            .iter()
            .rposition(|b| *b == b'\n')
            .map_or(0, |n| n + 1)
    };
    let own = line_start(at);
    if own > 0 && source[own..at].iter().all(|b| matches!(b, b' ' | b'\t')) {
        line_start(own - 1)
    } else {
        own
    }
}

/// Where a closing delimiter starts, if only spaces and a trailing comma lie
/// between `from` and it on the same line.
fn closer_on_line(source: &[u8], from: usize) -> Option<usize> {
    let skip = source
        .get(from..)?
        .iter()
        .position(|b| !matches!(b, b' ' | b'\t' | b','))?;
    matches!(source[from + skip], b')' | b']' | b'}').then_some(from + skip)
}

/// Whether a template entry is the pattern entry it keeps: the same rest, or the
/// same key -- the same metavariable, or the same literal key.
fn entries_correspond(
    p: &Node<'_>,
    t: &Node<'_>,
    prepared: &Prepared,
    t_prepared: &Prepared,
) -> bool {
    if matcher::is_rest(p, prepared) || matcher::is_rest(t, t_prepared) {
        let name = matcher::splat_placeholder_name(p, prepared);
        return name.is_some() && name == matcher::splat_placeholder_name(t, t_prepared);
    }
    // A parameter is the same parameter by kind and name.
    if !matches!(p, Node::AssocNode { .. } | Node::AssocSplatNode { .. }) {
        return std::mem::discriminant(p) == std::mem::discriminant(t)
            && atoms_correspond(p, t, prepared, t_prepared);
    }
    let (Some(p), Some(t)) = (p.as_assoc_node(), t.as_assoc_node()) else {
        return false;
    };
    let (pk, tk) = (p.key(), t.key());
    match (
        matcher::key_metavariable(&pk, prepared),
        matcher::key_metavariable(&tk, t_prepared),
    ) {
        (Some(a), Some(b)) => a == b,
        (None, None) => compare::node_eq(&pk, &tk),
        _ => false,
    }
}

/// One corresponding child's edits.
fn diff_child(d: &Diff<'_, '_>, p: &Node<'_>, t: &Node<'_>, x: &Node<'_>) -> Option<Vec<Edit>> {
    let Diff { prepared, env, .. } = *d;
    if let Some(found) = structural_diff(d, p, t, x) {
        return Some(found);
    }
    // This child diverges. Replacing *it* is still minimal -- every sibling
    // keeps its bytes -- so localize here rather than propagate the failure up
    // and re-render the whole node. Unless it holds entries matched out of
    // order: re-rendering them writes the template's order over the source's.
    if !matcher::matches_in_order(p, x, prepared, env) {
        return None;
    }
    Some(vec![localized(d, t, x)?])
}

/// Pair pattern children with template and target children, one triple per
/// position that needs diffing.
///
/// A sequence placeholder matched on both sides is carried across untouched and
/// yields no triple; it only advances the target cursor by however many nodes it
/// captured. Anything else is one-to-one.
#[allow(clippy::type_complexity)]
fn align<'a, 'pr>(
    p_kids: &'a [Node<'pr>],
    t_kids: &'a [Node<'pr>],
    x_kids: &'a [Node<'pr>],
    prepared: &Prepared,
    t_prepared: &Prepared,
    env: &Env<'_>,
) -> Option<Vec<(&'a Node<'pr>, &'a Node<'pr>, &'a Node<'pr>)>> {
    if p_kids.len() != t_kids.len() {
        return None;
    }
    let mut triples = Vec::with_capacity(p_kids.len());
    let mut cursor = 0;
    for (p, t) in p_kids.iter().zip(t_kids) {
        // `def foo(*$P)` carries the parameter list across untouched, and when
        // the target has none it accounts for zero target children -- the same
        // treatment a sequence placeholder gets, which is what it is here.
        // Without this the alignment overran, the diff gave up, and the whole
        // `def` was re-rendered: `def full_name()` with the body reflowed.
        if let Some(name) = matcher::lone_rest_placeholder(p, prepared) {
            if matcher::lone_rest_placeholder(t, t_prepared).as_deref() != Some(&name) {
                return None;
            }
            match env.get(&name) {
                Some(Bound::Many(nodes)) => cursor += nodes.len(),
                Some(Bound::One(_)) => cursor += 1,
                _ => return None,
            }
            continue;
        }
        // `def foo; $B; end` against a method whose body is empty. Prism gives
        // such a `def` no body node, so the matcher let `$B` absorb nothing and
        // the slot accounts for zero target children here too. Without it the
        // alignment overran, the diff gave up, and the whole `def` came back
        // re-rendered from the template (D121).
        if let Some(name) = matcher::lone_body_placeholder(p, prepared)
            && let Some(Bound::Many(absorbed)) = env.get(&name)
            && absorbed.is_empty()
        {
            if matcher::lone_body_placeholder(t, t_prepared).as_deref() != Some(&name) {
                return None;
            }
            continue;
        }
        // The same for a lone `_` body, which leaves no binding to ask: a body
        // is a definition's last child, so a target that has run out has none.
        if matcher::is_anonymous_body(p, prepared)
            && matcher::is_anonymous_body(t, t_prepared)
            && cursor == x_kids.len()
        {
            continue;
        }
        // `$R.foo(*$A)` does the same for an argument list. `$A` binds the
        // *arguments*, but the list holding them is one target child -- or none
        // at all, since Prism gives a call without arguments no `ArgumentsNode`
        // rather than an empty one.
        if let Some(name) = matcher::lone_splat_placeholder(p, prepared) {
            if matcher::lone_splat_placeholder(t, t_prepared).as_deref() != Some(&name) {
                return None;
            }
            match env.get(&name) {
                Some(Bound::Many(nodes)) => cursor += usize::from(!nodes.is_empty()),
                _ => return None,
            }
            continue;
        }
        match matcher::splat_placeholder_name(p, prepared) {
            Some(name) => {
                // The same sequence must sit at the same position in the
                // template, or the rule is reordering and there is no
                // correspondence to edit through.
                if matcher::splat_placeholder_name(t, t_prepared).as_deref() != Some(&name) {
                    return None;
                }
                match env.get(&name) {
                    Some(Bound::Many(nodes)) => cursor += nodes.len(),
                    _ => return None,
                }
            }
            None => {
                // Equal arity is not evidence that the lists line up.
                // `children()` drops absent optional slots, so `.first($A)` and
                // `.detect { |$P| $B }` are both two-child calls -- one holding
                // an argument list where the other holds a block. Pairing those
                // by index splices the block's text into the argument's span,
                // and nothing downstream can tell: `verify` reported a parse
                // error about a hash literal, on source with no hash in it.
                if diverges(p, t, prepared, t_prepared) {
                    return None;
                }
                triples.push((p, t, x_kids.get(cursor)?));
                cursor += 1;
            }
        }
    }
    // Every target child must be accounted for; a leftover means the alignment
    // is a guess rather than a correspondence.
    (cursor == x_kids.len()).then_some(triples)
}

/// Whether two children that `align` would pair are different kinds of thing,
/// and so cannot be the same slot of their parent.
///
/// A metavariable stands for any node, so it never diverges -- which is what
/// keeps this from rejecting every rule that rewrites one shape into another.
fn diverges(p: &Node<'_>, t: &Node<'_>, prepared: &Prepared, t_prepared: &Prepared) -> bool {
    matcher::placeholder_name(p, prepared).is_none()
        && matcher::placeholder_name(t, t_prepared).is_none()
        && std::mem::discriminant(p) != std::mem::discriminant(t)
}

/// Replace one target node with its corresponding template node, rendered.
///
/// The template is held in *prepared* form -- metavariables already substituted
/// for placeholder identifiers -- so it is restored to `$NAME` spelling before
/// rendering, which is what [`render`] understands.
fn localized(d: &Diff<'_, '_>, template: &Node<'_>, target: &Node<'_>) -> Option<Edit> {
    let Diff {
        t_prepared,
        template_src,
        env,
        source,
        ..
    } = *d;
    // The value half of `{foo:}` is an ImplicitNode, which borrows the *key's*
    // location rather than having one of its own -- so it has no text to
    // localize to, and rendering its span writes the key over the value. The
    // parent handles the assoc as a whole instead.
    if matches!(template, Node::ImplicitNode { .. }) {
        return None;
    }
    let loc = template.location();
    let fragment = template_src.get(loc.start_offset()..loc.end_offset())?;
    if fragment.is_empty() {
        return None;
    }
    let restored = restore(std::str::from_utf8(fragment).ok()?, t_prepared)?;
    let (start, end) = effective_range(target);
    let text = render(
        &restored,
        env,
        source,
        inner_span(target).unwrap_or((start, end)),
    )
    .ok()?;
    Some(Edit { start, end, text })
}

/// Turn placeholder identifiers back into `$NAME` metavariable spelling.
///
/// `None` when a placeholder is anonymous (`_`), since there is no name to write
/// and nothing in the environment to substitute for it.
fn restore(fragment: &str, prepared: &Prepared) -> Option<String> {
    let mut out = String::with_capacity(fragment.len());
    let bytes = fragment.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if !is_ident_start(bytes[i]) {
            out.push(bytes[i] as char);
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && is_ident_byte(bytes[i]) {
            i += 1;
        }
        let word = &fragment[start..i];
        match prepared.bindings.get(word) {
            None => out.push_str(word),
            Some(binding) => {
                let name = binding.name.as_ref()?;
                // A bare sigil is already in the fragment, before its
                // placeholder: `**rwr_mv_1` restores to `**`.
                if !metavar::is_bare(name) {
                    out.push('$');
                    out.push_str(name);
                }
            }
        }
    }
    Some(out)
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// The span of the identifier a node is named by, when it has one that can be
/// edited in isolation.
///
/// Covers the shapes a rename touches: a call's message, a definition's name,
/// and an instance variable's assignments. Without the definition case,
/// renaming `def foo` falls back to replacing the whole method and collapses
/// its body onto one line; without the variable cases, `@a   = 1` loses its
/// alignment.
fn name_span(node: &Node<'_>) -> Option<(usize, usize)> {
    let loc = match node {
        Node::CallNode { .. } => node.as_call_node()?.message_loc()?,
        Node::DefNode { .. } => node.as_def_node()?.name_loc(),
        Node::InstanceVariableWriteNode { .. } => {
            node.as_instance_variable_write_node()?.name_loc()
        }
        Node::InstanceVariableOperatorWriteNode { .. } => {
            node.as_instance_variable_operator_write_node()?.name_loc()
        }
        Node::InstanceVariableOrWriteNode { .. } => {
            node.as_instance_variable_or_write_node()?.name_loc()
        }
        Node::InstanceVariableAndWriteNode { .. } => {
            node.as_instance_variable_and_write_node()?.name_loc()
        }
        _ => return None,
    };
    Some((loc.start_offset(), loc.end_offset()))
}

/// Where a call writes its name, relative to its receiver.
///
/// `!x` and `x.any?` both hold their name in `message_loc`, so the rename
/// branch of [`structural_diff`] would write `any?` over the `!` of
/// `!xs.empty?` and leave `xs.empty?` standing -- `any?xs`, which Ruby parses
/// as `any?(xs)`. Valid, silent, and the opposite of what the rule asked for.
/// The two names are not the same slot, and only a slot-for-slot pair is a
/// rename; anything else has to unwrap or re-render.
///
/// `None` is "no receiver-relative slot at all" -- a bare `foo($X)`, or a node
/// that is not a call -- which likewise does not correspond to one that has one.
fn name_slot(node: &Node<'_>) -> Option<Slot> {
    let call = node.as_call_node()?;
    let message = call.message_loc()?;
    let receiver = call.receiver()?;
    Some(
        if message.start_offset() < receiver.location().start_offset() {
            Slot::BeforeReceiver
        } else {
            Slot::AfterReceiver
        },
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// `!x`, `-x`, `not x`
    BeforeReceiver,
    /// `x.any?`, `a + b`, `xs[0]`
    AfterReceiver,
}

/// Whether a definition is written `def m = body`; `None` for anything else.
fn endless(node: &Node<'_>) -> Option<bool> {
    Some(node.as_def_node()?.equal_loc().is_some())
}

/// The identifier the template calls for.
fn name_text(node: &Node<'_>, src: &[u8]) -> Option<String> {
    let (start, end) = name_span(node)?;
    Some(String::from_utf8_lossy(&src[start..end]).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pattern::{matcher, prepare};

    /// Whether `rewritten` parses.
    fn verify(rewritten: &str) -> Result<(), Refusal> {
        match ruby_prism::parse(rewritten.as_bytes()).errors().next() {
            None => Ok(()),
            Some(e) => Err(Refusal::VerifyFailed {
                message: e.message().to_string(),
            }),
        }
    }

    fn verify_template(
        rewritten: &str,
        matched: &[(usize, usize)],
        captures: &[Vec<Capture>],
        edits: &[Edit],
        template: &str,
        constants: &[String],
    ) -> Result<(), Refusal> {
        let parsed = ruby_prism::parse(rewritten.as_bytes());
        let tree = parsed.node();
        template_holds(
            &tree, rewritten, matched, captures, edits, template, constants,
        )
    }

    /// Rewrite `source` with `pattern` -> `template`, or report the refusal.
    fn rewrite(pattern: &str, template: &str, source: &str) -> Result<String, Refusal> {
        let prepared = prepare::prepare(pattern).expect("pattern prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let p_root = matcher::pattern_root(&p_node).expect("single expression");

        let parsed = ruby_prism::parse(source.as_bytes());
        assert_eq!(parsed.errors().count(), 0, "source does not parse");
        let hits = matcher::search(
            &p_root,
            &parsed.node(),
            &prepared,
            &matcher::Criteria::none(),
        );

        let planned = plan(&hits, &p_root, &prepared, template, source.as_bytes(), &[])?;
        let out = apply(source.as_bytes(), &planned.edits);
        check(&parsed.node(), &out, &planned, template, &[])?;
        Ok(out)
    }

    /// A template that is the pattern's receiver keeps the receiver's bytes,
    /// even when its method name differs from the call being dropped.
    #[test]
    fn unwrapping_to_a_receiver_keeps_its_layout() {
        let source = "s.with(\n  headers: { \"A\" => \"b\" },\n).done(1)\n";
        assert_eq!(
            rewrite("$S.with(*$W).done(1)", "$S.with(*$W)", source).as_deref(),
            Ok("s.with(\n  headers: { \"A\" => \"b\" },\n)\n")
        );
    }

    /// A comment in the template is text the author wrote, so a template that
    /// has one is written whole rather than diffed down to the parts that
    /// differ from the pattern, which would leave the comment out.
    #[test]
    fn a_template_comment_is_written() {
        for (template, want) in [
            ("new(\n  $X, # why\n)", "y = new(\n  a, # why\n).b\n"),
            ("h.new(\n  $X, # why\n)", "y = h.new(\n  a, # why\n).b\n"),
            ("new($X) # why\n  .then", "y = new(a) # why\n  .then.b\n"),
        ] {
            assert_eq!(
                rewrite("old($X)", template, "y = old(a).b\n").as_deref(),
                Ok(want),
                "{template:?}"
            );
        }
    }

    /// Whatever an edit's text holds, the file must read back as the original
    /// with only the matched sites changed. A template's trailing comment
    /// stands where it lands and comments out the code after it.
    #[test]
    fn code_outside_the_sites_must_survive() {
        for src in [
            "resp = old(url).json\n",
            "old(url).each { |x| x }\n",
            "old(url); cleanup\n",
            "x = c ? old(url) : d\n",
            "old(url) && go\n",
            "if ok then old(url); cleanup end\n",
        ] {
            let got = rewrite("old($U)", "http.get($U)  # note", src);
            assert!(got.is_err(), "{src:?} -> {got:?}");
        }
        // Nothing after the site on its line: the comment disturbs nothing.
        assert_eq!(
            rewrite("old($U)", "http.get($U)  # note", "x = old(url)\n").as_deref(),
            Ok("x = http.get(url)  # note\n")
        );
    }

    /// A deletion removes its site and nothing else, wherever the site sits.
    #[test]
    fn a_deletion_leaves_the_rest_of_the_tree_alone() {
        for (src, want) in [
            ("debug(1)\nputs(2)\n", "puts(2)\n"),
            ("debug(1)\n", ""),
            ("def f\n  debug(1)\nend\n", "def f\nend\n"),
            ("foo(\n  a,\n  debug(1)\n)\n", "foo(\n  a,\n)\n"),
            ("foo(\n  debug(1)\n)\n", "foo()\n"),
            ("x = [\n  debug(1)\n]\n", "x = []\n"),
            (
                "if x\n  y\nelse\n  debug(1)\nend\n",
                "if x\n  y\nelse\nend\n",
            ),
        ] {
            assert_eq!(
                rewrite("debug($X)", "", src).as_deref(),
                Ok(want),
                "{src:?}"
            );
        }
    }

    /// The Prism fact the heredoc arithmetic rests on: a heredoc's terminator
    /// location carries the newline that ends its line, and a quoted string's
    /// closing delimiter sits inside the node's own span.
    #[test]
    fn a_heredoc_terminator_carries_its_line_break() {
        let src: &[u8] = b"foo(<<~EOS)\n  body\nEOS\nbaz\n";
        let parsed = ruby_prism::parse(src);
        let node = parsed.node();
        let program = node.as_program_node().expect("root is a program");
        let first = program
            .statements()
            .body()
            .iter()
            .next()
            .expect("one statement");
        let call = first.as_call_node().expect("statement is a call");
        let heredoc = call
            .arguments()
            .expect("call has arguments")
            .arguments()
            .iter()
            .next()
            .expect("first argument");

        let closing = heredoc_closing(&heredoc).expect("the argument is a heredoc");
        assert_eq!(closing.as_slice(), b"EOS\n");
        assert_eq!(without_line_break(closing.as_slice()), b"EOS");

        // And a quoted string is not a heredoc, however similar the node kind.
        let quoted = ruby_prism::parse(b"foo(\"x\")\n");
        let quoted_node = quoted.node();
        assert!(!heredoc_opens_within(&quoted_node, 0, 8));
    }

    /// Replacing a call whose argument is a heredoc must leave the line break
    /// after the terminator alone. Covering it fused the next statement onto
    /// the replacement -- `barbaz`, valid Ruby, `baz` now an argument to `bar`.
    #[test]
    fn deleting_a_heredoc_argument_keeps_the_next_statement_apart() {
        let out = rewrite("foo($X)", "bar", "foo(<<~EOS)\n  body\nEOS\nbaz\n");
        assert_eq!(out.as_deref(), Ok("bar\nbaz\n"));

        // The control, which was always right, still is.
        let plain = rewrite("foo($X)", "bar", "foo(1)\nbaz\n");
        assert_eq!(plain.as_deref(), Ok("bar\nbaz\n"));
    }

    /// A rewrite that unwraps -- pattern wider than template -- has to delete
    /// the trailing element. Measured by effective range, the inner and outer
    /// nodes both ended on the heredoc's terminator, so nothing was deleted and
    /// `.size` stayed, applied to the result of `count`.
    #[test]
    fn unwrapping_around_a_heredoc_still_deletes_the_trailing_element() {
        let out = rewrite(
            "$R.select { |$P| $B }.size",
            "$R.count { |$P| $B }",
            "a = <<~TXT.lines.select { |l| l.ok? }.size\n  -a\nTXT\n",
        );
        assert_eq!(
            out.as_deref(),
            Ok("a = <<~TXT.lines.count { |l| l.ok? }\n  -a\nTXT\n")
        );
    }

    /// The other half, and why measuring the surround by own span needs a
    /// guard: here the heredoc opens in the part being *deleted*, so its body
    /// has to go with it. A `.join(<<~T)` snipped by own span alone would leave
    /// the body behind as bare statements -- which parse, so nothing else
    /// would have noticed.
    #[test]
    fn unwrapping_takes_a_heredoc_in_what_it_deletes() {
        let out = rewrite(
            "$R.lines.join($A)",
            "$R.lines",
            "a = xs.lines.join(<<~T)\n  -a\nT\nbaz\n",
        );
        assert_eq!(out.as_deref(), Ok("a = xs.lines\nbaz\n"));
    }

    /// The plan itself, for assertions about sites and suggestions rather than
    /// about the rewritten text.
    fn planned(pattern: &str, template: &str, source: &str) -> Planned {
        let prepared = prepare::prepare(pattern).expect("pattern prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let p_root = matcher::pattern_root(&p_node).expect("single expression");

        let parsed = ruby_prism::parse(source.as_bytes());
        assert_eq!(parsed.errors().count(), 0, "source does not parse");
        let hits = matcher::search(
            &p_root,
            &parsed.node(),
            &prepared,
            &matcher::Criteria::none(),
        );
        plan(&hits, &p_root, &prepared, template, source.as_bytes(), &[]).expect("plans")
    }

    /// A prefix operator's name and a `.method` name are both `message_loc`,
    /// and treating them as one slot wrote `any?` over the `!` and left the
    /// receiver's own call standing: `!xs.empty?` became `any?xs`, which parses
    /// as `any?(xs)`. Valid Ruby, so `verify` passed it; the wrong program, so
    /// nothing else would have.
    /// The check that notices a splice which parses and still means something
    /// else. Reconstructed from the real failure: `!$X.empty?` -> `$X.any?`
    /// once wrote `any?xs`, which Ruby reads as `any?(xs)` -- so `verify`
    /// passed it, and every other check was silent.
    #[test]
    fn a_valid_but_wrong_splice_is_caught() {
        // `a = !xs.empty?` with the `!` overwritten by `any?` and the receiver's
        // own call replaced by `xs` -- exactly the edits the bug emitted.
        let edits = [
            Edit {
                start: 4,
                end: 5,
                text: "any?".into(),
            },
            Edit {
                start: 5,
                end: 14,
                text: "xs".into(),
            },
        ];
        let rewritten = apply(b"a = !xs.empty?\n", &edits);
        assert_eq!(rewritten, "a = any?xs\n");
        // It parses, which is why this needed a second check at all.
        assert!(verify(&rewritten).is_ok());

        let matched = [(4usize, 14usize)];
        let out = verify_template(&rewritten, &matched, &[], &edits, "$X.any?", &[]);
        assert!(
            matches!(out, Err(Refusal::TemplateMismatch { .. })),
            "{out:?}"
        );

        // And the correct rewrite passes, so this is not simply always refusing.
        let good = [Edit {
            start: 4,
            end: 14,
            text: "xs.any?".into(),
        }];
        let fixed = apply(b"a = !xs.empty?\n", &good);
        assert_eq!(fixed, "a = xs.any?\n");
        assert!(verify_template(&fixed, &matched, &[], &good, "$X.any?", &[]).is_ok());
    }

    /// The half shape-checking cannot see: the right shape around the wrong
    /// bytes. A splice that swaps two captures produces something that matches
    /// its own template perfectly, so only the captures themselves say so.
    #[test]
    fn a_capture_holding_different_code_is_caught() {
        let source = b"foo(a, b)\n";
        // `a` and `b` exchanged -- same shape, same length, different program.
        let swapped = [
            Edit {
                start: 4,
                end: 5,
                text: "b".into(),
            },
            Edit {
                start: 7,
                end: 8,
                text: "a".into(),
            },
        ];
        let rewritten = apply(source, &swapped);
        assert_eq!(rewritten, "foo(b, a)\n");
        // Parses, and matches its own template: both earlier checks pass.
        assert!(verify(&rewritten).is_ok());

        let matched = [(0usize, 9usize)];
        let cap = |name: &str, text: &str, start, end| Capture {
            name: name.into(),
            text: text.into(),
            start,
            end,
        };
        // Spans of `a` and `b` in the original, which is how a nested rewrite is
        // told apart from a corrupted one.
        let before = vec![vec![cap("A", "a", 4, 5), cap("B", "b", 7, 8)]];
        let out = verify_template(&rewritten, &matched, &before, &swapped, "foo($A, $B)", &[]);
        match out {
            Err(Refusal::CaptureMoved {
                ref capture,
                ref was,
                ref now,
            }) => {
                assert_eq!(
                    (capture.as_str(), was.as_str(), now.as_str()),
                    ("A", "a", "b")
                );
            }
            other => panic!("expected CaptureMoved, got {other:?}"),
        }

        // The same captures left where they were pass, so this is not simply
        // refusing anything that moved bytes.
        let renamed = [Edit {
            start: 0,
            end: 3,
            text: "bar".into(),
        }];
        let ok = apply(source, &renamed);
        assert_eq!(ok, "bar(a, b)\n");
        assert!(verify_template(&ok, &matched, &before, &renamed, "bar($A, $B)", &[]).is_ok());
    }

    /// Skipping is never failing. A template it cannot reason about must let the
    /// rewrite through: refusing a correct rewrite breaks a working run, where
    /// missing an incorrect one only leaves things as they were.
    #[test]
    fn an_uncheckable_template_is_skipped_not_refused() {
        let edits = [Edit {
            start: 0,
            end: 1,
            text: "x".into(),
        }];
        let text = "x = [1]\n";
        // A deletion has no shape to check.
        assert!(verify_template(text, &[(0, 7)], &[], &edits, "", &[]).is_ok());
        // A sequence transform is an instruction, not output.
        assert!(verify_template(text, &[(0, 7)], &[], &edits, "$C = [*$I.sort]", &[]).is_ok());
        // A span that no longer names a node is not evidence of anything.
        assert!(verify_template(text, &[(3, 4)], &[], &edits, "$X.any?", &[]).is_ok());
    }

    #[test]
    fn a_prefix_operator_is_not_a_rename_of_a_method_name() {
        let out = rewrite("!$X.empty?", "$X.any?", "a = !xs.empty?\n").unwrap();
        assert_eq!(out, "a = xs.any?\n");
    }

    /// `not` and `!` are the same node, so the same rule reaches both.
    #[test]
    fn the_word_not_rewrites_like_the_bang() {
        let out = rewrite("!$X.empty?", "$X.any?", "a = not xs.empty?\n").unwrap();
        assert_eq!(out, "a = xs.any?\n");
    }

    /// The same slot mismatch the other way round: a receiver becoming an
    /// argument. This one failed silently -- the name matched, the alignment
    /// paired the receiver against the argument list, and the file came back
    /// unchanged while the run reported a rewritten site.
    #[test]
    fn a_receiver_moving_into_an_argument_is_re_rendered() {
        let out = rewrite("$X.foo", "foo($X)", "d = xs.foo\n").unwrap();
        assert_eq!(out, "d = foo(xs)\n");
    }

    /// Prefix on both sides still corresponds, and still edits only the name.
    #[test]
    fn a_prefix_operator_kept_on_both_sides_stays_minimal() {
        let out = rewrite("!$X.empty?", "!$X.any?", "a = !xs.empty?\n").unwrap();
        assert_eq!(out, "a = !xs.any?\n");
    }

    /// A literal receiver that the target declares as a local: the two node
    /// kinds correspond, so the rename reaches the site and edits only the
    /// method name -- the receiver's own bytes are carried across untouched.
    #[test]
    fn a_local_variable_receiver_is_renamed_minimally() {
        let src = "def check(widget:)\n  widget.status\nend\n";
        let out = rewrite("widget.status", "widget.state", src).unwrap();
        assert_eq!(out, "def check(widget:)\n  widget.state\nend\n");
    }

    /// The receiver itself renamed, where the target spells it as a local.
    /// There is no name slot to edit in a local read, so the identifier is
    /// re-rendered whole -- which for a leaf is still the minimal edit.
    #[test]
    fn a_local_variable_receiver_can_itself_be_renamed() {
        let src = "[1].each { |widget| widget.status }\n";
        let out = rewrite("widget.status", "gadget.state", src).unwrap();
        assert_eq!(out, "[1].each { |widget| gadget.state }\n");
    }

    #[test]
    fn replaces_only_the_matched_span() {
        let out = rewrite("return nil", "return", "def a\n  return nil if x\nend\n").unwrap();
        assert_eq!(out, "def a\n  return if x\nend\n");
    }

    /// Comments, strings and heredoc bodies are not code, so they are not
    /// rewritten -- the failure that makes comby produce different working
    /// programs.
    #[test]
    fn prose_is_never_rewritten() {
        let src = "def a\n  # return nil\n  s = \"return nil\"\n  return nil\nend\n";
        let out = rewrite("return nil", "return", src).unwrap();
        assert!(out.contains("# return nil"), "comment was rewritten");
        assert!(out.contains("\"return nil\""), "string was rewritten");
        assert!(out.contains("  return\n"), "code was not rewritten");
    }

    /// Captured subtrees keep their own formatting; the template governs only
    /// what surrounds them.
    #[test]
    fn captures_preserve_their_source() {
        // Structural diffing edits only the method name, so every byte of the
        // argument -- including the padding inside the parens -- is left alone.
        let out = rewrite("foo($A)", "bar($A)", "foo(  x  +  1  )\n").unwrap();
        assert_eq!(out, "bar(  x  +  1  )\n");
    }

    /// A heredoc's content is discontiguous -- the `<<~SQL` token sits inline
    /// and the body follows the enclosing line -- so splicing a capture holding
    /// one would drag along text belonging to the enclosing call.
    ///
    /// Structural diffing removes the hazard rather than guarding it: the
    /// capture does not move, so it is never spliced, and only the method name
    /// is edited. The refusal this test once asserted no longer fires.
    #[test]
    fn heredoc_captures_survive_a_rename() {
        let src = "foo(<<~SQL)\n  SELECT 1\nSQL\n";
        let out = rewrite("foo($A)", "bar($A)", src).unwrap();
        assert_eq!(out, "bar(<<~SQL)\n  SELECT 1\nSQL\n");
        verify(&out).expect("rewritten source still parses");
    }

    /// A heredoc that is not captured is untouched, so rewriting around one
    /// still works.
    #[test]
    fn heredocs_outside_a_capture_are_unaffected() {
        let src = "def a\n  x = <<~SQL\n    SELECT 1\n  SQL\n  return nil\nend\n";
        let out = rewrite("return nil", "return", src).unwrap();
        assert!(out.contains("SELECT 1"), "{out}");
        assert!(out.contains("  return\n"), "{out}");
        verify(&out).expect("still parses");
    }

    #[test]
    fn sequence_captures_span_their_run() {
        let out = rewrite("foo(*$R)", "bar(*$R)", "foo(1, 2, 3)\n").unwrap();
        assert_eq!(out, "bar(1, 2, 3)\n");
    }

    /// An empty sequence must not leave a dangling separator.
    #[test]
    fn empty_sequences_drop_their_separator() {
        let out = rewrite("foo($A, *$R)", "bar($A, *$R)", "foo(1)\n").unwrap();
        assert_eq!(out, "bar(1)\n");
    }

    /// An empty sequence must not leave a dangling separator on *either* side.
    /// `{**$B, $K: $V}` with nothing before the pair renders `{a: 1}`, not
    /// `{, a: 1}` -- which reparse-verify would refuse, correctly but late.
    #[test]
    fn an_empty_leading_sequence_drops_its_separator() {
        let out = rewrite("{**$B, $K: $V}", "{**$B, $K: $V}", "x = {a: 1}\n").unwrap();
        assert_eq!(out, "x = {a: 1}\n");
    }

    /// D15's conflict unit is the *edit* range, not the match range. Minimal
    /// edits over nested matches are genuinely disjoint -- two method names in
    /// different places -- so both apply in one pass rather than the inner one
    /// needing a rerun.
    #[test]
    fn nested_matches_both_apply_when_their_edits_are_disjoint() {
        let out = rewrite("foo($A)", "bar($A)", "foo(foo(1))\n").unwrap();
        assert_eq!(out, "bar(bar(1))\n");
        verify(&out).expect("still parses");
    }

    /// The same rule one axis over: several bindings on *one* node. Each pair
    /// of a hash is a separate match of `{**$B, $K: $V, **$A}`, and their
    /// minimal edits touch disjoint bytes of the shared parent -- so D15 lets
    /// all of them through and the hash converts in a single pass.
    #[test]
    fn several_bindings_on_one_node_all_apply() {
        let src = "h = {name: name, value: value, verified_at: verified_at}\n";
        let out = rewrite("{**$B, $K: $V, **$A}", "{**$B, $K:, **$A}", src).unwrap();
        assert_eq!(out, "h = {name:, value:, verified_at:}\n");
    }

    /// A `Site` is a suggestion a reviewer clicks, and GitHub substitutes the
    /// commented lines entire -- so one line must yield one suggestion carrying
    /// what that line actually becomes. Per-match sites on a shared line each
    /// rendered their own pair converted and the others left alone, so applying
    /// one reverted the rest.
    #[test]
    fn sites_sharing_a_line_are_one_suggestion() {
        let planned = planned(
            "{**$B, $K: $V, **$A}",
            "{**$B, $K:, **$A}",
            "h = {a: a, b: b}\n",
        );
        assert_eq!(planned.sites, 2, "both pairs converted");
        let texts: Vec<&str> = planned.at.iter().map(|s| s.replacement.as_str()).collect();
        assert_eq!(texts, ["h = {a:, b:}"], "one line, one suggestion");
    }

    /// And the merge is by shared lines, not by "same rule": two hashes on
    /// different lines stay two suggestions, each showing only its own line.
    #[test]
    fn sites_on_separate_lines_stay_separate() {
        let src = "h = {a: a}\nk = {b: b}\n";
        let planned = planned("{**$B, $K: $V, **$A}", "{**$B, $K:, **$A}", src);
        let texts: Vec<&str> = planned.at.iter().map(|s| s.replacement.as_str()).collect();
        assert_eq!(texts, ["h = {a:}", "k = {b:}"]);
    }

    /// A rewrite that *unwraps* -- the template corresponds to a subtree of the
    /// pattern -- still edits minimally. `.first` is deleted and `select`
    /// renamed, so the chain's layout and the block's spelling survive.
    #[test]
    fn a_shape_changing_rewrite_keeps_its_layout() {
        let src = "x = accounts\n  .select { |a| a.b }\n  .first\n";
        let out = rewrite("$R.select { |$P| $B }.first", "$R.detect { |$P| $B }", src).unwrap();
        assert_eq!(out, "x = accounts\n  .detect { |a| a.b }\n");
    }

    /// `children()` drops absent optional slots, so two calls can carry the
    /// same number of children and mean different things: `.first($A)` holds an
    /// argument list where `.detect { |$P| $B }` holds a block. Paired by index,
    /// the block's text was spliced into the argument's span, and the only
    /// complaint came from `verify` three steps later -- a parse error about a
    /// hash literal, on source with no hash in it.
    #[test]
    fn a_trailing_argument_does_not_pair_with_a_block() {
        let src = "a = xs.select { |x| x.ok? }.first(2)\n";
        let out = rewrite(
            "$R.select { |$P| $B }.first($A)",
            "$R.detect { |$P| $B }",
            src,
        )
        .unwrap();
        assert_eq!(out, "a = xs.detect { |x| x.ok? }\n");
    }

    /// The same mispairing the other way round, and there it is *silent*: a
    /// template's argument list localized onto the target's block wrote
    /// `xs.pluck name` -- valid Ruby at exit 0, and not the parenthesized call
    /// the template describes. `verify` only catches the direction that happens
    /// not to parse, which is why the guard belongs in the alignment.
    #[test]
    fn a_block_does_not_pair_with_an_argument_list() {
        let src = "a = xs.map { |x| x.name }\n";
        let out = rewrite("$R.map { |$P| $P.$M }", "$R.pluck($M)", src).unwrap();
        assert_eq!(out, "a = xs.pluck(name)\n");
    }

    /// The control the defect was found against: the same rewrite without the
    /// trailing argument, which always worked.
    #[test]
    fn the_same_unwrap_without_an_argument_still_works() {
        let src = "a = xs.select { |x| x.ok? }.first\n";
        let out = rewrite("$R.select { |$P| $B }.first", "$R.detect { |$P| $B }", src).unwrap();
        assert_eq!(out, "a = xs.detect { |x| x.ok? }\n");
    }

    /// A `do ... end` block survives a rewrite whose template is written with
    /// braces, because an unchanged subtree is never re-rendered.
    #[test]
    fn block_spelling_survives_a_rewrite() {
        let src = "accounts.select do |a|\n  a.b\nend.first\n";
        let out = rewrite("$R.select { |$P| $B }.first", "$R.detect { |$P| $B }", src).unwrap();
        assert!(
            out.contains("do |a|"),
            "block was re-rendered as braces: {out}"
        );
        assert!(
            !out.contains(".first"),
            "the outer call was not dropped: {out}"
        );
    }

    /// The whole point of structural diffing: layout the rule does not mention
    /// is never re-rendered, so a multiline call keeps its shape.
    #[test]
    fn layout_outside_the_change_is_untouched() {
        let src = "foo(\n  a,\n  b,\n)\n";
        let out = rewrite("foo($A, $B)", "bar($A, $B)", src).unwrap();
        assert_eq!(out, "bar(\n  a,\n  b,\n)\n");
    }

    /// D127. An out-of-order match is rewritten by editing each entry where it
    /// stands and deleting the ones the template drops, so the source's order
    /// and layout survive.
    /// D129. A bare sigil in a template forwards what the pattern's same
    /// sigil matched, edited in place: entries and parameters the template
    /// drops are deleted, and everything else keeps its bytes and order.
    #[test]
    fn a_bare_sigil_forwards_what_it_matched() {
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "$R.to_return(status: 200, **)",
                "$R.to_return(**)",
                "s.to_return(body: 'x', status: 200, headers: h)\n",
                "s.to_return(body: 'x', headers: h)\n",
            ),
            (
                "$R.to_return(status: 200, **)",
                "$R.to_return(**)",
                "s.to_return(\n  status: 200,\n  body: 'x'\n)\n",
                "s.to_return(\n  body: 'x'\n)\n",
            ),
            ("foo(1, *)", "bar(1, *)", "foo(1, 2, 3)\n", "bar(1, 2, 3)\n"),
            ("foo(*)", "bar(0, *)", "foo(1, 2)\n", "bar(0, 1, 2)\n"),
            ("foo(*, &)", "bar(*, &)", "foo(1, &blk)\n", "bar(1, &blk)\n"),
            ("foo(&)", "bar(1, &)", "foo(&:x)\n", "bar(1, &:x)\n"),
            (
                "def fetch(*, legacy:, **) = _",
                "def fetch(*, **) = _",
                "def fetch(a, legacy:, b: 1)\n  a + b\nend\n",
                "def fetch(a, b: 1)\n  a + b\nend\n",
            ),
            (
                "def fetch(*, legacy:, **) = _",
                "def fetch(*, **) = _",
                "def fetch(b: 1, legacy:) = b\n",
                "def fetch(b: 1) = b\n",
            ),
            (
                "def fetch(*, legacy:, **, &) = _",
                "def fetch(*, **, &) = _",
                "def fetch(legacy:, &blk)\n  blk.call\nend\n",
                "def fetch(&blk)\n  blk.call\nend\n",
            ),
            (
                "def fetch(*, legacy: _, **) = _",
                "def fetch(*, **) = _",
                "def fetch(x,\n          legacy: false,\n          y: 2)\n  x\nend\n",
                "def fetch(x,\n          y: 2)\n  x\nend\n",
            ),
            (
                "def fetch(*, legacy:, **) = _",
                "def fetch(*, **) = _",
                "def fetch(legacy:)\n  1\nend\n",
                "def fetch\n  1\nend\n",
            ),
            (
                "def fetch($A, $B = _, *, **) = _",
                "def fetch($A, *, **) = _",
                "def fetch(a, b = 1, c: 2)\n  a + c\nend\n",
                "def fetch(a, c: 2)\n  a + c\nend\n",
            ),
            (
                "def fetch($A, $B = _, *) = _",
                "def fetch($A, *) = _",
                "def fetch(a,\n          b = nil,\n          *rest)\n  a\nend\n",
                "def fetch(a,\n          *rest)\n  a\nend\n",
            ),
            (
                "def fetch($A, $B = _, *) = _",
                "def fetch($A, *) = _",
                "def fetch(a, b = 1) = a\n",
                "def fetch(a) = a\n",
            ),
        ];
        for (pattern, template, source, want) in cases {
            assert_eq!(
                rewrite(pattern, template, source).as_deref(),
                Ok(*want),
                "{pattern} -> {template} on {source:?}"
            );
        }
    }

    #[test]
    fn an_out_of_order_match_is_edited_in_place() {
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "$S.to_return(status: _, body: $B.to_json, headers: _)",
                "$S.to_return_json(body: $B)",
                "s.to_return(headers: h, body: b.to_json, status: 200)\n",
                "s.to_return_json(body: b)\n",
            ),
            (
                "$S.to_return(body: $B.to_json, **$R)",
                "$S.to_return_json(body: $B, **$R)",
                "s.to_return(status: 200, body: b.to_json, headers: h)\n",
                "s.to_return_json(status: 200, body: b, headers: h)\n",
            ),
            (
                "foo(status: 200, **$R)",
                "foo(**$R)",
                "foo(body: 'x', status: 200)\n",
                "foo(body: 'x')\n",
            ),
            (
                "foo(status: 200, **$R)",
                "foo(**$R)",
                "foo(\n  body: 'x',\n  status: 200,\n  headers: h\n)\n",
                "foo(\n  body: 'x',\n  headers: h\n)\n",
            ),
            (
                "foo(headers: { 'Content-Type' => 'application/json', **$H }, **$R)",
                "foo(headers: { **$H }, **$R)",
                "foo(status: 201, headers: { 'X-Req' => '1', 'Content-Type' => 'application/json' }, body: 'x')\n",
                "foo(status: 201, headers: { 'X-Req' => '1' }, body: 'x')\n",
            ),
            // Carried across unchanged, an out-of-order match is byte-identical.
            (
                "foo(a: $A, **$R)",
                "foo(a: $A, **$R)",
                "foo(b: 1, a: 2)\n",
                "foo(b: 1, a: 2)\n",
            ),
        ];
        for (pattern, template, source, want) in cases {
            let got = rewrite(pattern, template, source);
            assert_eq!(got.as_deref(), Ok(*want), "{pattern} -> {template}");
        }
    }

    /// D127. A template that cannot be applied to an out-of-order match without
    /// moving entries is refused: a moved entry would reorder evaluation and the
    /// hash's iteration order.
    #[test]
    fn an_out_of_order_match_keeps_the_source_order() {
        let cases: &[(&str, &str, &str, Option<&str>)] = &[
            // The template reorders, adds an entry, or reshapes the call: there
            // is no place to edit through, and either order would be a guess.
            (
                "foo(a: $A, b: $B)",
                "foo(b: $B, a: $A)",
                "foo(b: 1, a: 2)\n",
                None,
            ),
            (
                "foo(a: $A, **$R)",
                "foo(a: $A, c: 3, **$R)",
                "foo(b: 1, a: 2)\n",
                None,
            ),
            (
                "foo(status: 200, **$R)",
                "bar.baz(**$R)",
                "foo(body: 1, status: 200)\n",
                None,
            ),
        ];
        for (pattern, template, source, want) in cases {
            let got = rewrite(pattern, template, source);
            match want {
                Some(out) => assert_eq!(got.as_deref(), Ok(*out), "{pattern} -> {template}"),
                None => assert!(
                    matches!(got, Err(Refusal::Reordered { .. })),
                    "{pattern} -> {template} should refuse, got {got:?}"
                ),
            }
        }
    }

    /// Dropping an entry deletes it with its separator whatever order the match
    /// was in, so a multi-line call keeps one entry per line.
    #[test]
    fn dropping_an_entry_keeps_the_lines_around_it() {
        let src = "foo(\n  body: 'x',\n  status: 200,\n  headers: h\n)\n";
        let out = rewrite("foo(**$A, status: 200, **$B)", "foo(**$A, **$B)", src);
        assert_eq!(out.as_deref(), Ok("foo(\n  body: 'x',\n  headers: h\n)\n"));
    }

    /// A template that drops the parameters deletes them and keeps the rest of
    /// the definition's bytes -- its body, its form, its comments -- and `_` in
    /// the body on both sides keeps what it matched (D129).
    #[test]
    fn dropping_every_parameter_keeps_the_definition() {
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "def fetch($A) = _",
                "def fetch = _",
                "def fetch(a)\n  1\nend\n",
                "def fetch\n  1\nend\n",
            ),
            (
                "def fetch(legacy: _) = _",
                "def fetch = _",
                "def fetch(legacy: nil)\n  1\nend\n",
                "def fetch\n  1\nend\n",
            ),
            (
                "def fetch(*) = _",
                "def fetch = _",
                "def fetch(a, b) = a\n",
                "def fetch = a\n",
            ),
            (
                "def fetch(*) = _",
                "def fetch = _",
                "def fetch\n  1\nend\n",
                "def fetch\n  1\nend\n",
            ),
            (
                "def fetch($A) = _",
                "def fetch() = _",
                "def fetch(a)\n  1\nend\n",
                "def fetch()\n  1\nend\n",
            ),
            (
                "def fetch($A) = _",
                "def load = _",
                "def fetch a\n  1\nend\n",
                "def load\n  1\nend\n",
            ),
            (
                "def fetch($A) = $B",
                "def fetch = $B",
                "def fetch(a)\n  1 # x\nend\n",
                "def fetch\n  1 # x\nend\n",
            ),
        ];
        for (pattern, template, source, want) in cases {
            assert_eq!(
                rewrite(pattern, template, source).as_deref(),
                Ok(*want),
                "{pattern} -> {template} on {source:?}"
            );
        }
        let got = rewrite(
            "def fetch($A) = _",
            "def fetch = _",
            "def fetch(a # why\n)\n  1\nend\n",
        );
        assert!(matches!(got, Err(Refusal::Commented { .. })), "{got:?}");
    }

    /// A template `_` rwr would have to write out names nothing to write, so it
    /// is refused rather than rendered as nothing.
    #[test]
    fn a_template_underscore_is_never_rendered_as_nothing() {
        let got = rewrite("foo($A)", "bar(_)", "foo(1)\n");
        assert!(matches!(got, Err(Refusal::AnonymousRendered)), "{got:?}");
    }

    /// A refusal names what it refused and where, as a reader would look it up.
    #[test]
    fn a_reorder_refusal_names_the_parameter_list_and_its_line() {
        let reason = |src: &str, r: Refusal| r.locate(|o| Position::of(src.as_bytes(), o)).reason;
        let src = "x = 1\ndef fetch(b:, a:)\nend\n";
        let got = rewrite("def fetch(a:, b:) = _", "def fetch(b:, a:) = _", src)
            .map_err(|r| reason(src, r));
        let message = got.expect_err("refuses");
        assert!(
            message.starts_with("the parameter list at line 2:1 lists its entries"),
            "{message}"
        );
        let src = "x.to_return(\n  body: 1, # why\n  status: 200\n)\n";
        let got = rewrite("$S.to_return(status: 200, **)", "$S.to_return(**)", src)
            .map_err(|r| reason(src, r));
        assert!(
            got.as_ref()
                .is_err_and(|m| m.starts_with("a comment at line 2:12 ")),
            "{got:?}"
        );
    }

    /// A dropped entry that opens its line and shares it with the next entry
    /// takes the separator after it, so the next entry keeps its line.
    #[test]
    fn a_dropped_entry_leaves_its_neighbour_on_its_line() {
        let out = rewrite(
            "$S.foo(status: 200, **)",
            "$S.foo(**)",
            "x.foo(a: 1,\n  status: 200, b: 2)\n",
        );
        assert_eq!(out.as_deref(), Ok("x.foo(a: 1,\n  b: 2)\n"));
    }

    /// Deleting the last entry takes the space after it when that space sits on
    /// the deleted entry's own line; on a shared line it is the author's padding.
    #[test]
    fn deleting_the_last_entry_takes_its_lines_padding() {
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "foo(status: 200, **$R)",
                "foo(**$R)",
                "foo(body: 'abc',\n    status: 200 )\n",
                "foo(body: 'abc')\n",
            ),
            (
                "foo(status: 200, **$R)",
                "foo(**$R)",
                "foo(body: 'abc',\n    status: 200, )\n",
                "foo(body: 'abc')\n",
            ),
            (
                "foo(status: 200, **$R)",
                "foo(**$R)",
                "foo(body: 'abc', status: 200 )\n",
                "foo(body: 'abc' )\n",
            ),
            (
                "foo(status: 200, **$R)",
                "foo(**$R)",
                "foo(\n  body: 'abc',\n  status: 200\n)\n",
                "foo(\n  body: 'abc'\n)\n",
            ),
            (
                "foo(status: 200, **$R)",
                "foo(**$R)",
                "foo(\n  body: 'abc',\n  status: 200,\n)\n",
                "foo(\n  body: 'abc',\n)\n",
            ),
            (
                "{a: $A, **$R}",
                "{a: $A}",
                "x = {a: 1,\n     b: 2 }\n",
                "x = {a: 1}\n",
            ),
            (
                "foo(status: 200, **$R)",
                "foo(**$R)",
                "foo(body: 'abc', status: 200) # note\n",
                "foo(body: 'abc') # note\n",
            ),
        ];
        for (pattern, template, source, want) in cases {
            assert_eq!(
                rewrite(pattern, template, source).as_deref(),
                Ok(*want),
                "{source:?}"
            );
        }
    }

    /// Emptying an explicit receiver's argument list drops the parentheses,
    /// unless what follows would then read as an argument. A receiverless call
    /// keeps them: `foo` alone may be a local variable.
    #[test]
    fn emptied_parentheses_go_only_where_nothing_can_change_meaning() {
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "$S.foo(status: 200, **$R)",
                "$S.foo(**$R)",
                "x.foo(status: 200)\n",
                "x.foo\n",
            ),
            (
                "$S.foo(status: 200, **$R)",
                "$S.foo(**$R)",
                "x.foo(\n  status: 200\n)\n",
                "x.foo\n",
            ),
            (
                "$S.foo(status: 200, **$R)",
                "$S.foo(**$R)",
                "x.foo(status: 200).bar\n",
                "x.foo.bar\n",
            ),
            (
                "$S.foo(status: 200, **$R) do $B end",
                "$S.foo(**$R) do $B end",
                "x.foo(status: 200) do\nend\n",
                "x.foo do\nend\n",
            ),
            (
                "$S.foo(status: 200, **$R)",
                "$S.foo(**$R)",
                "x.foo(status: 200) -1\n",
                "x.foo() -1\n",
            ),
            (
                "$S.foo(status: 200, **$R)",
                "$S.foo(**$R)",
                "x.foo(status: 200) [1]\n",
                "x.foo() [1]\n",
            ),
            (
                "foo(status: 200, **$R)",
                "foo(**$R)",
                "foo(status: 200)\n",
                "foo()\n",
            ),
            // Only after `.` or `&.` is a bare name still a call: `X::Foo` is a
            // constant lookup, and `x.()` has no name to stand alone.
            (
                "$S.$M(status: 200, **)",
                "$S.$M(**)",
                "X::Foo(status: 200)\n",
                "X::Foo()\n",
            ),
            (
                "$S&.$M(status: 200, **)",
                "$S&.$M(**)",
                "x&.foo(status: 200)\n",
                "x&.foo\n",
            ),
            (
                "$S.call(status: 200, **)",
                "$S.call(**)",
                "x.(status: 200)\n",
                "x.()\n",
            ),
            (
                "foo(status: 200, **$R)",
                "foo(**$R)",
                "foo(\n  status: 200\n)\n",
                "foo()\n",
            ),
        ];
        for (pattern, template, source, want) in cases {
            assert_eq!(
                rewrite(pattern, template, source).as_deref(),
                Ok(*want),
                "{source:?}"
            );
        }
    }

    /// The same templates against sources already in the pattern's order behave
    /// as they always have, explicit reordering included.
    #[test]
    fn an_in_order_match_follows_the_template() {
        let out = rewrite(
            "foo(a: $A, b: $B)",
            "foo(b: $B, a: $A)",
            "foo(a: 1, b: 2)\n",
        );
        assert_eq!(out.as_deref(), Ok("foo(b: 2, a: 1)\n"));
        let out = rewrite(
            "foo(a: $A, **$R)",
            "foo(a: $A, c: 3, **$R)",
            "foo(a: 1, b: 2)\n",
        );
        assert_eq!(out.as_deref(), Ok("foo(a: 1, c: 3, b: 2)\n"));
    }

    /// A source `**splat` hides keys a later entry overrides, so a single-rest
    /// pattern does not reach into the hash holding it.
    #[test]
    fn a_source_double_splat_is_not_matched_out_of_order() {
        for source in ["foo(**opts, status: 200)\n", "foo(status: 200, **opts)\n"] {
            let out = rewrite("foo(**$R, status: 200)", "foo(**$R)", source);
            assert_eq!(out.as_deref(), Ok(source), "{source}");
        }
        let out = rewrite("foo(**$R)", "bar(**$R)", "foo(**opts)\n");
        assert_eq!(out.as_deref(), Ok("bar(**opts)\n"));
    }

    /// An entry dropped from the line a heredoc opens on sits before the
    /// heredoc's body, so its separator is measured from the kept entry's own
    /// end, not from past the body.
    #[test]
    fn an_entry_beside_a_heredoc_is_dropped_on_its_own_line() {
        let cases: &[(&str, &str, &str, Option<&str>)] = &[
            (
                "$S.to_return(status: 200, **)",
                "$S.to_return(**)",
                "x.to_return(body: <<~B, status: 200)\n  hi\nB\n",
                Some("x.to_return(body: <<~B)\n  hi\nB\n"),
            ),
            (
                "$S.to_return(status: 200, **)",
                "$S.to_return(**)",
                "x.to_return(body: f(<<~B), status: 200)\n  hi\nB\n",
                Some("x.to_return(body: f(<<~B))\n  hi\nB\n"),
            ),
            (
                "$S.to_return(**, status: 200)",
                "$S.to_return(**)",
                "x.to_return(body: <<~B, status: 200, headers: <<~C)\n  hi\nB\n  c\nC\n",
                Some("x.to_return(body: <<~B, headers: <<~C)\n  hi\nB\n  c\nC\n"),
            ),
            (
                "$S.to_return(headers: {}, **)",
                "$S.to_return(**)",
                "x.to_return(status: 200, body: <<~HTML, headers: {})\n  hi\nHTML\n",
                Some("x.to_return(status: 200, body: <<~HTML)\n  hi\nHTML\n"),
            ),
            // An entry after the body: deleting from the kept entry's own end
            // would take the body with it.
            (
                "$S.to_return(status: 200, **)",
                "$S.to_return(**)",
                "x.to_return(body: <<~B,\n  hi\nB\n  status: 200)\n",
                None,
            ),
            (
                "$S.to_return(body: $B, **)",
                "$S.to_return(**)",
                "x.to_return(status: 200, body: <<~B)\n  hi\nB\n",
                None,
            ),
        ];
        for (pattern, template, source, want) in cases {
            let got = rewrite(pattern, template, source);
            match want {
                Some(out) => assert_eq!(got.as_deref(), Ok(*out), "{source:?}"),
                None => assert!(
                    matches!(got, Err(Refusal::HeredocBeside { .. })),
                    "{source:?} should refuse for its heredoc, got {got:?}"
                ),
            }
        }
    }

    /// A comment beside a dropped entry may describe it or its neighbour, so
    /// the site is refused -- in either order, on every path, parameters too.
    #[test]
    fn a_comment_beside_a_deletion_refuses_the_site() {
        let to_return = ("$S.to_return(status: 200, **)", "$S.to_return(**)");
        let cases: &[((&str, &str), &str)] = &[
            (
                to_return,
                "x.to_return(\n  status: 200,\n  # the body\n  body: \"a\"\n)\n",
            ),
            (to_return, "x.to_return(status: 200, # ok\n  body: \"a\")\n"),
            (
                to_return,
                "x.to_return(\n  # default status\n  status: 200,\n  body: \"a\"\n)\n",
            ),
            (to_return, "x.to_return(\n  status: 200 # ok\n)\n"),
            (
                to_return,
                "x.to_return(\n  body: \"a\",\n  # default\n  status: 200\n)\n",
            ),
            (
                to_return,
                "x.to_return(\n  body: 'x', # why\n  status: 200\n)\n",
            ),
            (
                to_return,
                "x.to_return(body: 'x',\n    status: 200 # why\n)\n",
            ),
            (
                ("def fetch(*, legacy: _, **) = _", "def fetch(*, **) = _"),
                "def fetch(\n  a,\n  legacy: nil, # old\n  mode: 1\n)\nend\n",
            ),
            (
                ("foo($A, status: 200, **)", "foo($A, **)"),
                "foo(1, # why\n    status: 200)\n",
            ),
        ];
        for ((pattern, template), source) in cases {
            let got = rewrite(pattern, template, source);
            assert!(
                matches!(got, Err(Refusal::Commented { .. })),
                "{source:?} should refuse for its comment, got {got:?}"
            );
        }
        // A comment past the closer describes the whole call, and stays.
        assert_eq!(
            rewrite(
                to_return.0,
                to_return.1,
                "x.to_return(body: 1, status: 200) # stub\n"
            )
            .as_deref(),
            Ok("x.to_return(body: 1) # stub\n")
        );
    }

    /// Deleting whole arguments takes their separator: a stranded comma on a
    /// call without parentheses makes the next line an argument, and one
    /// before `)` or `&blk` does not parse.
    #[test]
    fn dropped_arguments_take_their_separator() {
        let to_return = ("$S.to_return(status: 200, **)", "$S.to_return(**)");
        let cases: &[((&str, &str), &str, &str)] = &[
            (
                ("foo($A, status: 200, **)", "foo($A, **)"),
                "foo 1, status: 200\nbar\n",
                "foo 1\nbar\n",
            ),
            (
                ("link_to(*, method: :post, **)", "link_to(*, **)"),
                "link_to \"y\", u, method: :post\nbar\n",
                "link_to \"y\", u\nbar\n",
            ),
            (
                ("foo($A, status: 200, **)", "foo($A, **)"),
                "foo(1, status: 200)\n",
                "foo(1)\n",
            ),
            (
                to_return,
                "x.to_return(\n  status: 200,\n)\n",
                "x.to_return\n",
            ),
            (to_return, "x.to_return(status: 200,)\n", "x.to_return\n"),
            (
                to_return,
                "x.to_return status: 200\nbar\n",
                "x.to_return\nbar\n",
            ),
            (
                ("foo(a: 1, **)", "foo(**)"),
                "foo(\n  a: 1,\n)\n",
                "foo()\n",
            ),
            (
                ("foo(a: 1, **)", "foo(**)"),
                "foo a: 1\nbar\n",
                "foo()\nbar\n",
            ),
            (("foo(1, *)", "foo(*)"), "foo(\n  1,\n)\n", "foo()\n"),
            (
                ("foo(a: 1, **, &)", "foo(**, &)"),
                "foo(a: 1, &b)\n",
                "foo(&b)\n",
            ),
            (
                ("foo($A, a: 1, **, &)", "foo($A, **, &)"),
                "foo(1, a: 1, &b)\n",
                "foo(1, &b)\n",
            ),
            (
                ("foo($A, a: 1, **)", "foo($A, **)"),
                "foo(<<~A, a: 1)\n  hi\nA\nbar\n",
                "foo(<<~A)\n  hi\nA\nbar\n",
            ),
            (
                ("super($A, a: 1, **)", "super($A, **)"),
                "super(1, a: 1)\n",
                "super(1)\n",
            ),
            (
                ("super(a: 1, **)", "super(**)"),
                "super a: 1\n",
                "super()\n",
            ),
        ];
        for ((pattern, template), source, want) in cases {
            assert_eq!(
                rewrite(pattern, template, source).as_deref(),
                Ok(*want),
                "{pattern} -> {template} on {source:?}"
            );
        }
    }
}
