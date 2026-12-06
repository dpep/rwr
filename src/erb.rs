//! ERB templates, translated to Ruby with a map back.
//!
//! rwr could count templates and search them for text, and that was all. This
//! reads them: the tag bodies are stitched into one Ruby program, matched
//! structurally like any other source, and each edit is mapped back to the
//! template it came from.
//!
//! **Stitching is what makes it work.** A tag on its own often does not parse --
//! `<% @posts.each do |p| %>` opens a block that `<% end %>` closes three tags
//! later, and 40% of tags in a real corpus fail alone. Joined in document order
//! they are one program, and 95% of templates parse that way (159 of 168 across
//! discourse and mastodon).
//!
//! **The program is a method body**, as ActionView compiles it: wrapped in a
//! `def` and an `end`, so a layout's top-level `yield` parses. The wrapper sits
//! outside every fragment, so nothing in it maps back to the template -- a
//! match, finding or edit that reaches it is refused rather than placed. The
//! wrapper itself is never a match ([`is_wrapper`]).
//!
//! A template that does not parse is reported and left alone, exactly as an
//! unparseable `.rb` file is. So is one with a tag left open, whose Ruby would
//! otherwise be read only up to the tag.

/// One tag body, and where it came from.
#[derive(Debug, Clone, Copy)]
struct Fragment {
    /// Byte offset of the body within the generated Ruby.
    ruby: usize,
    /// Byte offset of the body within the template.
    template: usize,
    len: usize,
}

/// A template as Ruby, with the map needed to write back to it.
#[derive(Debug)]
pub(crate) struct Translated {
    pub ruby: Vec<u8>,
    fragments: Vec<Fragment>,
}

impl Translated {
    /// Where a Ruby byte range sits in the template.
    ///
    /// `None` when the range crosses a fragment boundary: those bytes include
    /// template text that is not Ruby at all, and rewriting through them would
    /// splice HTML into a Ruby expression. Refusing is the only safe answer,
    /// and it is rare -- an expression rarely spans two tags.
    pub(crate) fn to_template(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        let holding = |at: usize| {
            self.fragments
                .iter()
                .find(|f| at >= f.ruby && at <= f.ruby + f.len)
        };
        let first = holding(start)?;
        let last = holding(end.max(start))?;
        if first.ruby != last.ruby {
            return None;
        }
        Some((
            first.template + (start - first.ruby),
            first.template + (end - first.ruby),
        ))
    }

    /// Where a Ruby byte range is reported in the template: each end mapped on
    /// its own, so a span crossing tags covers the text between them. For
    /// reporting and scoping only; a splice goes through [`Self::to_template`].
    pub(crate) fn place(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        Some((template_offset(self, start)?, template_offset(self, end)?))
    }
}

/// Whether `node` is the method wrapped around the template's Ruby. It is no
/// code of the template's, so a pattern must never match it; the tag bodies
/// inside it are searched as usual.
pub(crate) fn is_wrapper(node: &ruby_prism::Node<'_>) -> bool {
    node.as_def_node().is_some() && node.location().start_offset() == 0
}

/// Whether a template is ERB, the one dialect whose Ruby rwr reads. Haml and
/// Slim are line-oriented and stay with the text search.
pub(crate) fn is_erb(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e, "erb" | "rhtml" | "erubi"))
}

/// What ActionView puts around a template's Ruby (`Template#compile`), minus
/// the parameters: they would turn `local_assigns` from a call into a local.
const PREFIX: &[u8] = b"def __rwr_template\n";
const SUFFIX: &[u8] = b"end\n";

/// Pull the Ruby out of an ERB template, as the body of a method.
///
/// A page of static HTML is an empty method, read whole. `None` when a tag is
/// left open: the Ruby after it cannot be read, so the template is not read at
/// all.
pub(crate) fn translate(template: &[u8]) -> Option<Translated> {
    let mut ruby: Vec<u8> = PREFIX.to_vec();
    let mut fragments = Vec::new();
    let mut at = 0;

    while let Some(open) = find(template, at, b"<%") {
        let after = open + 2;
        // `<%%` is an escaped literal `<%`, not a tag.
        if template.get(after) == Some(&b'%') {
            at = after + 1;
            continue;
        }
        let close = find(template, after, b"%>")?;
        let comment = comment_hash(template, after).is_some();
        // `<%=`, `<%==` and `<%-` all introduce Ruby; the sigil is not part of it.
        let mut body = after;
        while matches!(template.get(body), Some(b'=' | b'-' | b'#')) {
            body += 1;
        }
        // `-%>` trims trailing whitespace; the dash is not Ruby either.
        let mut end = close;
        if end > body && template[end - 1] == b'-' {
            end -= 1;
        }

        if !comment && end > body {
            let text = &template[body..end];
            let trimmed_start = text.len() - text.trim_ascii_start().len();
            let trimmed = text.trim_ascii();
            if !trimmed.is_empty() {
                fragments.push(Fragment {
                    ruby: ruby.len(),
                    template: body + trimmed_start,
                    len: trimmed.len(),
                });
                ruby.extend_from_slice(trimmed);
                ruby.push(b'\n');
            }
        }
        at = close + 2;
    }
    ruby.extend_from_slice(SUFFIX);

    Some(Translated { ruby, fragments })
}

/// Apply Ruby-coordinate edits to the template they came from.
///
/// Every edit must sit inside one fragment; one that spans two covers template
/// text that is not Ruby, and splicing through it would put HTML inside an
/// expression. Refusing is the only safe answer.
pub(crate) fn splice(
    translated: &Translated,
    template: &[u8],
    edits: &[crate::rewrite::Edit],
) -> Option<Vec<u8>> {
    let mut mapped: Vec<(usize, usize, &str)> = Vec::with_capacity(edits.len());
    for edit in edits {
        let (start, end) = translated.to_template(edit.start, edit.end)?;
        mapped.push((start, end, &edit.text));
    }
    mapped.sort_by_key(|(start, _, _)| *start);

    let mut out = Vec::with_capacity(template.len());
    let mut cursor = 0;
    for (start, end, text) in mapped {
        if start < cursor {
            return None;
        }
        out.extend_from_slice(template.get(cursor..start)?);
        out.extend_from_slice(text.as_bytes());
        cursor = end;
    }
    out.extend_from_slice(template.get(cursor..)?);
    Some(out)
}

/// Whether `template` reads back as `ruby`, the stitched program a rewrite
/// verified. An edit's text can hold tag syntax: `%>` in a string ends its tag
/// early, and a leading sigil or trailing `-` changes what the tag is. Each
/// drops delimiter text from the Ruby, so the two differ. Compared line by line
/// with blank lines and edge whitespace ignored, as `translate` trims a
/// fragment and drops one an edit emptied.
pub(crate) fn reads_back(template: &[u8], ruby: &[u8]) -> bool {
    let Some(translated) = translate(template) else {
        return false;
    };
    let lines = |s: &[u8]| -> Vec<Vec<u8>> {
        s.split(|&b| b == b'\n')
            .map(<[u8]>::trim_ascii)
            .filter(|l| !l.is_empty())
            .map(<[u8]>::to_vec)
            .collect()
    };
    lines(&translated.ruby) == lines(ruby)
}

/// Where a Ruby offset sits in the template, for reporting a line number.
pub(crate) fn template_offset(translated: &Translated, ruby: usize) -> Option<usize> {
    translated.to_template(ruby, ruby).map(|(start, _)| start)
}

/// A refusal planned against the stitched Ruby, placed in the template.
///
/// Every place it names is moved from the stitched program, which the user
/// never sees, to the template's own line and column or byte: through the
/// fragment map to the text the rule read, then through `origin` to the
/// template as written.
pub(crate) fn refusal(
    translated: &Translated,
    template: &[u8],
    origin: &crate::rewrite::Origin,
    r: crate::rewrite::Refusal,
) -> crate::engine::Refusal {
    use crate::rewrite::{Edit, Position, Refusal};
    let mapped =
        |at: usize, end: bool| template_offset(translated, at).map(|at| origin.map(at, end));
    let byte = |at: usize| mapped(at, false);
    let edit = |e: Edit| {
        Some(Edit {
            start: byte(e.start)?,
            end: mapped(e.end, true)?,
            text: e.text,
        })
    };
    let placed = match r.clone() {
        Refusal::Reordered { what, at } => byte(at).map(|at| Refusal::Reordered { what, at }),
        Refusal::Commented { at } => byte(at).map(|at| Refusal::Commented { at }),
        Refusal::HeredocBeside { at } => byte(at).map(|at| Refusal::HeredocBeside { at }),
        Refusal::Disturbed { at } => byte(at).map(|at| Refusal::Disturbed { at }),
        Refusal::Splat {
            capture,
            text,
            splat,
            at,
        } => byte(at).map(|at| Refusal::Splat {
            capture,
            text,
            splat,
            at,
        }),
        Refusal::DiscontiguousCapture { at } => {
            byte(at).map(|at| Refusal::DiscontiguousCapture { at })
        }
        Refusal::Overlap { first, second } => edit(first)
            .zip(edit(second))
            .map(|(first, second)| Refusal::Overlap { first, second }),
        Refusal::Malformed { edit: e } => edit(e).map(|edit| Refusal::Malformed { edit }),
        placeless @ (Refusal::PartialDeletion { .. }
        | Refusal::VerifyFailed { .. }
        | Refusal::UnknownTransform { .. }
        | Refusal::AmbiguousComment
        | Refusal::TemplateMismatch { .. }
        | Refusal::CaptureMoved { .. }
        | Refusal::AnonymousRendered) => Some(placeless),
    };
    match placed {
        Some(r) => r.locate(|at| Position::of(template, at)),
        // Only an offset in the method wrapper fails to map; its place is not
        // the template's, so the reason says whose it is.
        None => {
            let reason = r.locate(|at| Position::of(&translated.ruby, at)).reason;
            crate::engine::Refusal::whole(format!("{reason} (in the template's stitched Ruby)"))
        }
    }
}

/// One tag's extent in the template: `<%` at `open`, its body from `body` to
/// `end` (sigils and a trimming `-` outside it), and `close` just past `%>`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tag {
    pub open: usize,
    pub body: usize,
    pub end: usize,
    pub close: usize,
    /// Where the `#` of a comment tag (`<%#`, `<%-#`) sits: it holds prose
    /// rather than Ruby.
    pub comment: Option<usize>,
}

/// Every tag in a template, read by the rules [`translate`] reads them by.
/// Stops at a tag left open, where `translate` reads nothing at all.
pub(crate) fn tags(template: &[u8]) -> Vec<Tag> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(open) = find(template, at, b"<%") {
        let after = open + 2;
        if template.get(after) == Some(&b'%') {
            at = after + 1;
            continue;
        }
        let Some(close) = find(template, after, b"%>") else {
            break;
        };
        let mut body = after;
        while matches!(template.get(body), Some(b'=' | b'-' | b'#')) {
            body += 1;
        }
        let mut end = close;
        if end > body && template[end - 1] == b'-' {
            end -= 1;
        }
        out.push(Tag {
            open,
            body,
            end: end.max(body),
            close: close + 2,
            comment: comment_hash(template, after),
        });
        at = close + 2;
    }
    out
}

/// The `#` that makes the tag opened just before `after` a comment. Erubi
/// reads `<%-` as a trimming code tag, and its body `# ...` as a Ruby comment.
fn comment_hash(template: &[u8], after: usize) -> Option<usize> {
    let at = after + usize::from(template.get(after) == Some(&b'-'));
    (template.get(at) == Some(&b'#')).then_some(at)
}

fn find(haystack: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    memchr::memmem::find(haystack.get(from..)?, needle).map(|i| i + from)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Ruby a template's tags hold, without the method around it.
    fn body(t: &Translated) -> &[u8] {
        let inner = t.ruby.strip_prefix(PREFIX).expect("wrapped");
        inner.strip_suffix(SUFFIX).expect("wrapped")
    }

    /// Where a byte of the body sits in the whole program.
    fn at(offset: usize) -> usize {
        PREFIX.len() + offset
    }

    /// Only the wrapper starts where the program does.
    #[test]
    fn only_the_wrapper_is_the_wrapper() {
        let t = translate(b"<% def m; end %>").expect("ruby");
        let parsed = ruby_prism::parse(&t.ruby);
        let program = parsed.node();
        let statements = program.as_program_node().expect("program").statements();
        let wrapper = statements.body().iter().next().expect("wrapper");
        assert!(is_wrapper(&wrapper));
        let inner = wrapper
            .as_def_node()
            .and_then(|d| d.body())
            .and_then(|b| b.as_statements_node())
            .and_then(|s| s.body().iter().next())
            .expect("inner def");
        assert!(!is_wrapper(&inner));
    }

    #[test]
    fn a_tag_body_maps_back_to_the_template() {
        let template = b"<h1><%= account.display_name %></h1>\n";
        let t = translate(template).expect("has ruby");
        assert_eq!(body(&t), b"account.display_name\n");

        // `display_name` starts at 8 in the body, and the same text in the
        // template is at 8 + the `<h1><%= ` prefix.
        let (start, end) = t.to_template(at(8), at(20)).expect("maps");
        assert_eq!(&template[start..end], b"display_name");
    }

    /// The case that makes stitching necessary: neither tag parses alone.
    #[test]
    fn control_flow_across_tags_becomes_one_program() {
        let t = translate(b"<% posts.each do |p| %>\n<%= p.title %>\n<% end %>").expect("ruby");
        assert_eq!(body(&t), b"posts.each do |p|\np.title\nend\n");
        assert_eq!(ruby_prism::parse(&t.ruby).errors().count(), 0);
    }

    /// A layout's `yield` is invalid at the top level of a script, and valid in
    /// the method body ActionView compiles the template into.
    #[test]
    fn a_top_level_yield_parses() {
        let t = translate(b"<title><%= yield :title %></title><%= yield %>").expect("ruby");
        assert_eq!(ruby_prism::parse(&t.ruby).errors().count(), 0);
        assert!(ruby_prism::parse(body(&t)).errors().count() > 0);
    }

    /// Nothing in the wrapper is the template's: no range touching it maps,
    /// so no match, finding or edit can land there.
    #[test]
    fn the_method_wrapper_maps_nowhere() {
        let t = translate(b"<%= a %>").expect("ruby");
        let whole = t.ruby.len();
        assert!(t.to_template(0, at(1)).is_none());
        assert!(t.to_template(at(0), whole).is_none());
        assert!(t.place(0, at(1)).is_none());
        assert!(t.place(at(0), whole).is_none());
        assert!(template_offset(&t, 0).is_none());
        assert!(template_offset(&t, whole - 1).is_none());
        assert_eq!(t.to_template(at(0), at(1)), Some((4, 5)));
    }

    /// A range spanning two tags covers template text that is not Ruby, so
    /// there is nothing to rewrite through.
    #[test]
    fn a_range_crossing_two_fragments_refuses() {
        let t = translate(b"<%= a %> and <%= b %>").expect("ruby");
        assert_eq!(body(&t), b"a\nb\n");
        assert!(t.to_template(at(0), at(1)).is_some());
        assert!(t.to_template(at(0), at(3)).is_none());
    }

    /// The whole point: an edit computed against the Ruby lands in the template.
    #[test]
    fn an_edit_lands_in_the_template() {
        let template = b"<h1><%= account.display_name %></h1>\n".to_vec();
        let t = translate(&template).expect("ruby");
        let edits = vec![crate::rewrite::Edit {
            start: at(8),
            end: at(20),
            text: "full_name".to_string(),
        }];
        let out = splice(&t, &template, &edits).expect("splices");
        assert_eq!(out, b"<h1><%= account.full_name %></h1>\n");
    }

    /// A splice reads back as the program it was verified as, an emptied tag
    /// included; text that writes tag syntax does not.
    #[test]
    fn a_splice_must_read_back_as_the_verified_program() {
        let edit = |template: &[u8], from: &str, to: &str| {
            let t = translate(template).expect("ruby");
            let start = memchr::memmem::find(&t.ruby, from.as_bytes()).expect("site");
            let edits = vec![crate::rewrite::Edit {
                start,
                end: start + from.len(),
                text: to.to_string(),
            }];
            let spliced = splice(&t, template, &edits).expect("splices");
            let ruby = crate::rewrite::apply(&t.ruby, &edits);
            reads_back(&spliced, ruby.as_bytes())
        };
        assert!(edit(b"<p><%= foo(1) %></p>", "foo", "bar"));
        assert!(edit(b"<% debug(1) %><%= a %>", "debug(1)", ""));
        assert!(!edit(b"<p><%= foo(1) %></p>", "1", r#"1, "%>""#));
        assert!(!edit(b"<p><%foo(1)%></p>", "foo", "=foo"));
        assert!(!edit(b"<p><%= foo%></p>", "foo", "foo-"));
    }

    #[test]
    fn sigils_and_trims_are_not_ruby() {
        assert_eq!(body(&translate(b"<%= a %>").expect("ruby")), b"a\n");
        assert_eq!(body(&translate(b"<%- a -%>").expect("ruby")), b"a\n");
        assert_eq!(body(&translate(b"<%== a %>").expect("ruby")), b"a\n");
        // A comment holds prose, and `<%%` is an escaped literal.
        assert!(body(&translate(b"<%# just a note %>").expect("read")).is_empty());
        assert!(body(&translate(b"<h1>plain <%%= x %></h1>").expect("read")).is_empty());
    }

    /// A tag left open hides the Ruby after it, so nothing is read rather
    /// than the part before it.
    #[test]
    fn an_unclosed_tag_is_not_read() {
        assert!(translate(b"<%= a %>\n<%= b\n").is_none());
    }

    /// A span crossing tags is placed over the text between them, end to end.
    #[test]
    fn a_span_across_tags_is_placed_end_to_end() {
        let template = b"<% if a %><p>x</p><% end %>";
        let t = translate(template).expect("ruby");
        let last = t.ruby.len() - SUFFIX.len() - 1;
        let (start, end) = t.place(at(0), last).expect("places");
        assert_eq!(&template[start..end], b"if a %><p>x</p><% end");
    }
}
