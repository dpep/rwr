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
        // The newline after a fragment is the stitch's, not the template's: a
        // range ending just past it, as a deleted statement takes its line's
        // newline, ends with the fragment.
        let end = if end == first.ruby + first.len + 1 {
            end - 1
        } else {
            end
        };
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
/// all. `None` too when a tag's Ruby ends in a comment and Erubi compiles the
/// rest of the line after it: that comments out whatever follows, which rwr
/// would otherwise read as live code.
pub(crate) fn translate(template: &[u8]) -> Option<Translated> {
    let mut ruby: Vec<u8> = PREFIX.to_vec();
    let mut fragments = Vec::new();
    let mut at = 0;

    while let Some(open) = find(template, at, b"<%") {
        let Some(tag) = read_tag(template, open) else {
            // An unclosed `<%%` is text, and no tag after it can close.
            if template.get(open + 2) == Some(&b'%') {
                break;
            }
            return None;
        };
        at = tag.close;
        if tag.literal || tag.comment.is_some() {
            continue;
        }
        let text = &template[tag.body..tag.end];
        if ends_in_comment(text) && !(tag.is_code(template) && tag.alone(template)) {
            return None;
        }
        let trimmed_start = text.len() - text.trim_ascii_start().len();
        let trimmed = text.trim_ascii();
        if !trimmed.is_empty() {
            fragments.push(Fragment {
                ruby: ruby.len(),
                template: tag.body + trimmed_start,
                len: trimmed.len(),
            });
            ruby.extend_from_slice(trimmed);
            ruby.push(b'\n');
        }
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
///
/// `Err` holds where in `template` the two first differ, when that is a place
/// in a tag.
pub(crate) fn reads_back(template: &[u8], ruby: &[u8]) -> Result<(), Option<usize>> {
    let translated = translate(template).ok_or(None)?;
    // Each non-blank line, trimmed, with where it starts.
    let lines = |s: &[u8]| -> Vec<(usize, Vec<u8>)> {
        let mut at = 0;
        let mut out = Vec::new();
        for line in s.split(|&b| b == b'\n') {
            let trimmed = line.trim_ascii();
            if !trimmed.is_empty() {
                let lead = line.len() - line.trim_ascii_start().len();
                out.push((at + lead, trimmed.to_vec()));
            }
            at += line.len() + 1;
        }
        out
    };
    let read = lines(&translated.ruby);
    let verified = lines(ruby);
    let differs = read
        .iter()
        .zip(&verified)
        .position(|((_, a), (_, b))| a != b)
        .or((read.len() != verified.len()).then(|| read.len().min(verified.len())));
    match differs {
        None => Ok(()),
        Some(i) => Err(read
            .get(i)
            .and_then(|&(at, _)| template_offset(&translated, at))),
    }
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
/// `end` (the indicator and a trailing `-` or `=` outside it), and `close` just
/// past `%>`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tag {
    pub open: usize,
    pub body: usize,
    pub end: usize,
    pub close: usize,
    /// Where the `#` of a comment tag (`<%#`) sits: it holds prose rather than
    /// Ruby. `<%-# ...` is a code tag whose body is a Ruby comment.
    pub comment: Option<usize>,
    /// `<%%`: Erubi outputs it as text, through its `%>`.
    literal: bool,
}

/// Every tag in a template, read by the rules [`translate`] reads them by.
/// Stops at a tag left open, where `translate` reads nothing at all.
pub(crate) fn tags(template: &[u8]) -> Vec<Tag> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(open) = find(template, at, b"<%") {
        let Some(tag) = read_tag(template, open) else {
            break;
        };
        at = tag.close;
        if !tag.literal {
            out.push(tag);
        }
    }
    out
}

impl Tag {
    /// `<%` or `<%-`, a statement rather than an expression whose value is
    /// output.
    fn is_code(&self, template: &[u8]) -> bool {
        !matches!(template.get(self.open + 2), Some(b'=' | b'#' | b'%'))
    }

    /// Whether the tag stands alone on its line, which is when Erubi's trim
    /// compiles a code tag with its own newline (`lspace` and `rspace`). At the
    /// end of the template nothing follows it to comment out.
    fn alone(&self, template: &[u8]) -> bool {
        let line = template[..self.open]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |i| i + 1);
        let before = template[line..self.open]
            .iter()
            .all(|&b| matches!(b, b' ' | b'\t'));
        let rest = &template[self.close..];
        let spaces = rest
            .iter()
            .take_while(|&&b| matches!(b, b' ' | b'\t'))
            .count();
        let after = matches!(&rest[spaces..], [] | [b'\n', ..] | [b'\r', b'\n', ..]);
        before && after
    }
}

/// Whether Ruby's last line is a comment, so that whatever Erubi compiles after
/// it on the same line is commented out too. A `#` after code on that line is
/// not seen. Ruby ending in a newline ends the comment before what follows.
fn ends_in_comment(ruby: &[u8]) -> bool {
    let line = ruby
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(ruby, |i| &ruby[i + 1..]);
    line.trim_ascii_start().starts_with(b"#")
}

/// The tag opened at `open`, read as Erubi's `DEFAULT_REGEXP` does:
/// `<%(={1,2}|-|#|%)?(.*?)([-=])?%>`. One indicator and one trailing `-` or `=`
/// at most; anything past them is body. `None` when no `%>` closes it.
fn read_tag(template: &[u8], open: usize) -> Option<Tag> {
    let after = open + 2;
    // `<%%` is a literal only when a `%>` follows the second `%`; `<%%>` alone
    // is an empty tag.
    let close = match template.get(after) {
        Some(b'%') => find(template, after + 1, b"%>").or_else(|| find(template, after, b"%>")),
        _ => find(template, after, b"%>"),
    }?;
    let indicator = match &template[after..close] {
        [b'=', b'=', ..] => 2,
        [b'=' | b'-' | b'#' | b'%', ..] => 1,
        _ => 0,
    };
    let body = after + indicator;
    let end = if close > body && matches!(template[close - 1], b'-' | b'=') {
        close - 1
    } else {
        close
    };
    let only = |b: u8| indicator == 1 && template[after] == b;
    Some(Tag {
        open,
        body,
        end,
        close: close + 2,
        comment: only(b'#').then_some(after),
        literal: only(b'%'),
    })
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
            reads_back(&spliced, ruby.as_bytes()).is_ok()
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

    /// One indicator and one trailing `-` or `=`, as Erubi's regexp takes them;
    /// whatever follows is Ruby.
    #[test]
    fn a_tag_takes_one_indicator() {
        let read = |t: &[u8]| body(&translate(t).expect("ruby")).to_vec();
        assert_eq!(read(b"<%=-x%>"), b"-x\n");
        assert_eq!(read(b"<%===x%>"), b"=x\n");
        assert_eq!(read(b"<%--x%>"), b"-x\n");
        assert_eq!(read(b"<% x =%>"), b"x\n");
        assert_eq!(read(b"<%= x ==%>"), b"x =\n");
        // `<%-#` is a code tag whose body is a Ruby comment.
        assert_eq!(read(b"<%-# note %>"), b"# note\n");
        // `<%%` is text through its `%>`, tag syntax inside it included.
        assert_eq!(read(b"<%% a <%= b %><%= c %>"), b"c\n");
        assert_eq!(read(b"<%%> <%= c %>"), b"");
        assert_eq!(read(b"<%% unclosed"), b"");
    }

    /// Erubi compiles a tag's Ruby onto the line with what follows it, unless a
    /// code tag stands alone on its line; a comment ending the Ruby then hides
    /// the rest. Such a template is not read.
    #[test]
    fn a_comment_ending_a_tag_mid_line_is_not_read() {
        assert!(translate(b"<%-# c %>\n<%= a %>").is_some());
        assert!(translate(b"  <% # c %>  \r\n<%= a %>").is_some());
        assert!(translate(b"<% a\n# c\n%> <%= b %>\n").is_some());
        assert!(translate(b"<%# c %><%= a %>\n").is_some());
        assert!(translate(b"<%-# c %><%= a %>\n").is_none());
        assert!(translate(b"<p><% # c %>\n<%= a %>\n").is_none());
        assert!(translate(b"<% a\n# c %> <%= b %>\n").is_none());
        assert!(translate(b"<%= # c %>\n").is_none());
        assert!(translate(b"<%= a\n# c %>\n").is_none());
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
