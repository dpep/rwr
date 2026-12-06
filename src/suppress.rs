//! Accepting a finding: `# rwr:ignore <rule-id>`.
//!
//! One concept with (eventually) two authoring surfaces -- a directive at the
//! site, and a baseline file for bulk -- sharing one rule: **a suppression whose
//! finding is gone is itself a finding.** A mechanism that can silence a run
//! must never be able to silence itself, which is what turned RuboCop's todo
//! file into a permanent monument.
//!
//! Reading a directive is not matching or rewriting a comment, so D67 stands:
//! directives are a third category of comment -- instructions addressed to rwr
//! rather than prose about the code. They suppress findings and edits, never
//! residue. The account of blind spots is the product.

use ruby_prism::Node;

/// What a `# rwr:ignore` comment says.
#[derive(Debug, Clone)]
pub(crate) struct Directive {
    /// Byte range this covers: the outermost node starting on the attached
    /// line. A line-scoped directive would be the wrong unit for a structural
    /// tool -- `# rwr:ignore` above a `def` means the method, and rwr is the one
    /// tool that can say so, because it has the tree.
    pub(crate) covers: (usize, usize),
    /// Where the comment itself sits, for reporting it stale.
    pub(crate) line: usize,
    /// Rule ids named. Never empty -- a bare directive is malformed, because a
    /// blanket suppression cannot be checked for staleness and so is
    /// unaccountable.
    pub(crate) rules: Vec<String>,
    /// Document order, which is stable across the rewrites of a run where a
    /// line number is not.
    pub(crate) index: usize,
}

/// A finding a directive accepted.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Suppressed {
    pub(crate) file: String,
    pub(crate) line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rule: Option<String>,
    /// Where the acceptance was written: `directive` today, `baseline` later.
    pub(crate) source: &'static str,
}

/// A suppression that no longer suppresses anything.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Stale {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) rule: String,
    pub(crate) source: &'static str,
}

/// A directive naming no rules, which cannot be checked for staleness.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Malformed {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) why: &'static str,
}

/// A directive naming a rule this run does not have.
///
/// Its own category rather than a stale one. `Stale` is a fact rwr established:
/// it evaluated that rule over that range and the rule found nothing, so the
/// directive is dead debt to delete. This is the opposite -- rwr never
/// evaluated the rule, so it cannot say whether the finding is still live, only
/// that the directive silenced nothing. The two also want opposite actions, and
/// a gate failing on dead debt must not start failing on another pack's
/// directives.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct Unknown {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) rule: String,
    /// A rule this run *does* have whose id differs only in namespace, case or
    /// separator. Present means a typo rather than another pack's id, which is
    /// the difference between a warning worth acting on and one worth ignoring.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) did_you_mean: Option<String>,
    pub(crate) source: &'static str,
}

/// Directives naming rules this run does not have.
///
/// The one user error that fell through every net: a real id on a non-firing
/// line reports stale, a bare directive reports malformed, and a typo'd id was
/// silent -- while being the likeliest mistake of the three, because
/// `docs/suppressing.md`'s only two examples are pack-namespaced and a
/// standalone rule file's id is its bare stem.
pub(crate) fn unrecognised(directives: &[Directive], known: &[&str], file: &str) -> Vec<Unknown> {
    directives
        .iter()
        .flat_map(|d| {
            d.rules
                .iter()
                .filter(|r| !known.contains(&r.as_str()))
                .map(|r| Unknown {
                    file: file.to_string(),
                    line: d.line,
                    rule: r.clone(),
                    did_you_mean: known
                        .iter()
                        .find(|id| stem(id) == stem(r))
                        .map(|id| (*id).to_string()),
                    source: "directive",
                })
        })
        .collect()
}

/// The rule ids, among those this run evaluated (`known`), that a directive
/// names and accepted nothing for: `used` holds `(directive index, rule id)`.
///
/// A directive naming a rule from another pack is left to [`unrecognised`].
pub(crate) fn stale(
    directives: &[Directive],
    known: &[&str],
    used: &std::collections::HashSet<(usize, String)>,
    file: &str,
) -> Vec<Stale> {
    directives
        .iter()
        .flat_map(|d| {
            d.rules
                .iter()
                .filter(|r| known.contains(&r.as_str()))
                .filter(|r| !used.contains(&(d.index, (*r).clone())))
                .map(|r| Stale {
                    file: file.to_string(),
                    line: d.line,
                    rule: r.clone(),
                    source: "directive",
                })
        })
        .collect()
}

/// The part of an id a near-match compares: the bare stem, case-folded, with
/// `-` and `_` alike.
///
/// Exactly the three ways a pack-namespaced id differs from the same rule's
/// bare stem, and nothing else -- not an edit distance, so it can name a
/// suggestion without ever guessing at one.
fn stem(id: &str) -> String {
    id.rsplit('/')
        .next()
        .unwrap_or(id)
        .to_ascii_lowercase()
        .replace('-', "_")
}

const MARKER: &str = "rwr:ignore";

/// The text after `rwr:ignore`, when a comment opens with the marker.
///
/// The marker opens the comment or it is not an instruction. Accepting it
/// anywhere meant a comment documenting the convention -- or a `# TODO: add
/// rwr:ignore style/x here` -- silenced the very site it described, and spent
/// its remaining words as rule names. RuboCop, ESLint and Semgrep all draw the
/// line here. An embdoc body starts `=begin` rather than `#`, so this excludes
/// those too.
fn body(comment: &str) -> Option<&str> {
    let rest = comment
        .strip_prefix('#')
        .map(str::trim_start)?
        .strip_prefix(MARKER)?;
    // ...and it is a whole word: `rwr:ignored` is English, and reading it as
    // the marker left `d` behind as a rule name.
    (rest.is_empty() || rest.starts_with(|c: char| c.is_whitespace() || c == ',')).then_some(rest)
}

/// The rule ids a directive body names, deduplicated, in the order written.
///
/// A reason is the natural thing to write next to a suppression, and taking it
/// as part of a rule name meant the directive silently named a rule nothing has
/// -- neither honoured nor reported stale, because an unknown id is assumed to
/// belong to another pack.
///
/// A name written twice is one name. Staleness and the unknown-id report each
/// walk the list once per entry, so a repeat printed one comment's `file:line`
/// twice and counted it twice. Deduplicated here rather than at either report,
/// so the two cannot disagree.
fn names(rest: &str) -> Vec<String> {
    let named = rest.split(" -- ").next().unwrap_or(rest);
    let mut rules: Vec<String> = named
        .split([',', ' ', '\t'])
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .map(str::to_string)
        .collect();
    // A handful of names, so order is kept by scanning rather than sorting.
    let mut seen = Vec::with_capacity(rules.len());
    rules.retain(|r| {
        let fresh = !seen.contains(r);
        if fresh {
            seen.push(r.clone());
        }
        fresh
    });
    rules
}

/// Whether a comment is an instruction addressed to rwr rather than prose.
///
/// D72's "never counted as residue" half, and the *only* reader of a directive's
/// text besides [`directives`] -- so a comment cannot be an instruction to the
/// suppression pass and prose to the residue pass. It was: a directive names the
/// id it suppresses, so `# rwr:ignore Account#display_name` was reported as a
/// blind spot, raising the headline number by one and un-drainable without
/// deleting the suppression it documents.
///
/// A malformed directive is still an instruction. It names no rule and is
/// reported as such; it is no more prose than a well-formed one.
pub(crate) fn is_directive(comment: &str) -> bool {
    body(comment).is_some()
}

/// A marker in a template that rwr does not honour.
#[derive(Debug, Clone, serde::Serialize)]
pub(crate) struct InTemplate {
    pub(crate) file: String,
    pub(crate) line: usize,
    /// The ids named, empty when the directive named none.
    pub(crate) rules: Vec<String>,
    /// The marker's byte offset, to tell it from one [`in_erb`] read.
    #[serde(skip)]
    pub(crate) at: usize,
}

/// Every marker written in a template, as text.
///
/// The ones [`in_erb`] reads as directives are dropped by the caller; the rest
/// -- Haml, Slim, an ERB template that does not stitch, an HTML comment -- are
/// **reported, never honoured**, since both halves missing is the one outcome
/// D72 forbids. Haml and Slim are never parsed, so they raise no findings and
/// there is nothing for a directive there to accept.
///
/// Read as text, because the alternative is re-deriving three template
/// languages' comment syntax -- exactly the cheap check that drifts from the
/// expensive one. So a bare mention of the marker in rendered prose is reported
/// too. That errs toward a spare line of stderr; the other direction is the
/// silence this mechanism may never produce.
pub(crate) fn in_template(source: &[u8], file: &str) -> Vec<InTemplate> {
    let is_word = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
    memchr::memmem::find_iter(source, MARKER.as_bytes())
        .filter(|at| {
            at.checked_sub(1).is_none_or(|i| !is_word(source[i]))
                && source.get(at + MARKER.len()).is_none_or(|b| !is_word(*b))
        })
        .map(|at| {
            let rest = &source[at + MARKER.len()..];
            let rest = &rest[..memchr::memchr(b'\n', rest).unwrap_or(rest.len())];
            let rest = String::from_utf8_lossy(rest).into_owned();
            // `<%# rwr:ignore a/b %>` would otherwise name `%>` as a rule.
            let rest = rest.split("%>").next().unwrap_or(&rest);
            InTemplate {
                file: file.to_string(),
                line: crate::source::line_col(source, at).0,
                rules: names(rest),
                at,
            }
        })
        .collect()
}

/// The directives in an ERB template, scoped to its lines.
#[derive(Debug, Default)]
pub(crate) struct ErbDirectives {
    pub(crate) directives: Vec<Directive>,
    pub(crate) malformed: Vec<(usize, &'static str)>,
    /// Each directive's marker offset, good or malformed, so the caller does
    /// not also report it as unhonoured.
    pub(crate) markers: Vec<usize>,
}

/// Read the directives in an ERB template: in a `<%#` comment tag, or a Ruby comment inside a
/// tag (`<%-# ... %>` is one: a trim tag whose code is a comment). `None` when the template does
/// not stitch, so rwr raises no findings in it and every marker there stays unhonoured.
pub(crate) fn in_erb(template: &[u8]) -> Option<ErbDirectives> {
    let translated = crate::erb::translate(template)?;
    let parsed = ruby_prism::parse(&translated.ruby);
    if parsed.errors().count() > 0 {
        return None;
    }
    let ruby: Vec<(usize, usize)> = crate::source::comment_ranges(&parsed)
        .into_iter()
        .filter_map(|r| translated.to_template(r.start, r.end))
        .collect();
    let mut comments = ruby.clone();
    let mut quiet = ruby;
    for tag in crate::erb::tags(template) {
        if let Some(hash) = tag.comment {
            // From the `#`, so the body reads as a Ruby comment does.
            comments.push((hash, tag.end));
            quiet.push((tag.open, tag.close));
        } else {
            quiet.push((tag.open, tag.body));
            quiet.push((tag.end, tag.close));
        }
    }
    comments.sort_unstable();
    Some(by_line(template, &comments, &quiet))
}

/// Read the directives among an ERB template's `comments` -- byte ranges, each
/// starting at its `#` -- each scoped to one template line.
///
/// Template lines, never the stitched program's statements, which put tags far
/// apart in the template on adjacent lines. A directive covers findings that
/// start on its own line when the line holds anything else, and otherwise on
/// the next line that does: lines holding only comments are skipped and a blank
/// line ends the search, as D72 attaches in Ruby. `quiet` is what a line can
/// hold and still hold nothing: comments and tag delimiters.
fn by_line(
    template: &[u8],
    comments: &[(usize, usize)],
    quiet: &[(usize, usize)],
) -> ErbDirectives {
    let mut starts = vec![0];
    starts.extend(memchr::memchr_iter(b'\n', template).map(|i| i + 1));
    // Line `n` (1-based) as a byte range, its newline included.
    let span = |n: usize| -> Option<(usize, usize)> {
        let start = *starts.get(n - 1)?;
        (start < template.len() || n == 1)
            .then(|| (start, starts.get(n).copied().unwrap_or(template.len())))
    };
    let holds = |(start, end): (usize, usize), quiet_too: bool| {
        (start..end).any(|i| {
            !template[i].is_ascii_whitespace()
                && (quiet_too || !quiet.iter().any(|(s, e)| (*s..*e).contains(&i)))
        })
    };

    let mut out = ErbDirectives::default();
    for &(start, end) in comments {
        let text = String::from_utf8_lossy(&template[start..end]).into_owned();
        let Some(rest) = body(&text) else { continue };
        // The marker opens the comment, so its first occurrence is the one.
        let Some(marker) =
            memchr::memmem::find(&template[start..end], MARKER.as_bytes()).map(|i| start + i)
        else {
            continue;
        };
        // A comment tag can run on; the directive is its marker's line.
        let rest = rest.split('\n').next().unwrap_or(rest);
        let line = crate::source::line_col(template, marker).0;
        out.markers.push(marker);
        let rules = names(rest);
        if rules.is_empty() {
            out.malformed
                .push((line, "names no rule; `<%# rwr:ignore <rule-id> %>`"));
            continue;
        }
        let mut covered = line;
        if !span(line).is_some_and(|s| holds(s, false)) {
            covered = (line + 1..)
                .map_while(|n| span(n).map(|s| (n, s)))
                .take_while(|(_, s)| holds(*s, true))
                .find(|(_, s)| holds(*s, false))
                .map_or(0, |(n, _)| n);
        }
        out.directives.push(Directive {
            // Nothing to cover leaves the directive to be reported stale.
            covers: (covered > 0)
                .then(|| span(covered))
                .flatten()
                .unwrap_or((0, 0)),
            line,
            rules,
            index: out.directives.len(),
        });
    }
    out
}

/// Read every directive in a source.
///
/// A directive attaches to the line it sits on when there is code before it, and
/// otherwise to the next line carrying code -- comment lines in between are
/// skipped so a directive stacked above a doc block still reaches its subject,
/// but a blank line ends the search, since attachment does not cross one (D35).
///
/// It then covers the **outermost node starting on that line**, so a directive
/// above a `def` covers the method rather than only its first line. Bounded by
/// the syntax, which is why this carries none of the hazard of a `disable`/
/// `enable` block: there is nothing to forget to terminate.
pub(crate) fn directives(
    parsed: &ruby_prism::ParseResult<'_>,
    source: &[u8],
) -> (Vec<Directive>, Vec<(usize, &'static str)>) {
    let comments = parsed.comments().map(|comment| {
        let location = comment.location();
        (
            location.start_offset(),
            location.end_offset().min(source.len()),
        )
    });
    attach(source, comments, &widest_by_line(parsed, source))
}

/// The statement each line starts, for a directive to cover: the widest when
/// several start on one line.
///
/// The language-neutral half of scoping. Each language says which spans are
/// statements; the rule that a directive takes the widest one starting on its
/// line lives here once, so Ruby and Python cannot drift apart on it.
#[derive(Debug, Default)]
pub(crate) struct Units(std::collections::HashMap<usize, (usize, usize)>);

impl Units {
    /// Offer a statement spanning `start..end` as the unit for `line`. A
    /// strictly wider one replaces it, so a tie keeps the first offered.
    pub(crate) fn offer(&mut self, line: usize, start: usize, end: usize) {
        self.0
            .entry(line)
            .and_modify(|span| {
                if end - start > span.1 - span.0 {
                    *span = (start, end);
                }
            })
            .or_insert((start, end));
    }
}

/// Read the directives among `comments`, given as byte ranges of whole
/// comments in `source`, each scoped to a unit of `units`.
///
/// Comments come from the language's own parser or lexer, never from text
/// search, so a marker inside a string is never a directive.
pub(crate) fn attach(
    source: &[u8],
    comments: impl IntoIterator<Item = (usize, usize)>,
    units: &Units,
) -> (Vec<Directive>, Vec<(usize, &'static str)>) {
    let mut found = Vec::new();
    let mut malformed = Vec::new();
    let lines: Vec<&[u8]> = source.split(|b| *b == b'\n').collect();

    for (start, end) in comments {
        let text = String::from_utf8_lossy(&source[start..end]).into_owned();
        let Some(rest) = body(&text) else { continue };
        let line = crate::source::line_col(source, start).0;

        let rules = names(rest);
        if rules.is_empty() {
            // A blanket ignore is a blind spot nothing can audit, so it is an
            // error rather than a very effective directive.
            malformed.push((line, "names no rule; `# rwr:ignore <rule-id>`"));
            continue;
        }

        // Trailing when code precedes it on the line, leading otherwise.
        let before = lines
            .get(line - 1)
            .map(|l| &l[..(start - line_start(source, start))])
            .unwrap_or(&[]);
        let covers = if before.iter().any(|b| !b.is_ascii_whitespace()) {
            line
        } else {
            let mut probe = line;
            loop {
                probe += 1;
                match lines.get(probe - 1) {
                    None => break line,
                    Some(text) => {
                        let trimmed: Vec<u8> = text
                            .iter()
                            .copied()
                            .skip_while(u8::is_ascii_whitespace)
                            .collect();
                        // Blank ends the search: attachment does not cross one.
                        if trimmed.is_empty() {
                            break line;
                        }
                        if !trimmed.starts_with(b"#") {
                            break probe;
                        }
                    }
                }
            }
        };

        found.push(Directive {
            // No node starting there means the directive covers nothing, which
            // is exactly what a stale report should say.
            covers: units.0.get(&covers).copied().unwrap_or((0, 0)),
            line,
            rules,
            index: found.len(),
        });
    }
    (found, malformed)
}

/// The widest *statement* starting on each line.
///
/// Statements, not nodes: the widest node starting on a line is the program
/// itself whenever a directive sits above the first statement in a file, since
/// a comment is not in the tree and the root therefore begins at the same line.
/// That made one directive cover the whole file. A unit is a child of a
/// `StatementsNode` -- which is exactly "a thing you could put a comment above".
fn widest_by_line(parsed: &ruby_prism::ParseResult<'_>, source: &[u8]) -> Units {
    let mut out = Units::default();
    let mut stack = vec![crate::pattern::generated::dup(&parsed.node())];
    while let Some(node) = stack.pop() {
        if matches!(node, Node::StatementsNode { .. }) {
            for statement in crate::pattern::generated::children(&node) {
                let location = statement.location();
                let (start, end) = (location.start_offset(), location.end_offset());
                out.offer(crate::source::line_col(source, start).0, start, end);
            }
        }
        stack.extend(crate::pattern::generated::children(&node));
    }
    out
}

fn line_start(source: &[u8], offset: usize) -> usize {
    source[..offset]
        .iter()
        .rposition(|b| *b == b'\n')
        .map_or(0, |n| n + 1)
}

/// The directive that accepts a finding of `rule` at `offset`: the **narrowest**
/// one covering it.
///
/// This was `.find(...)`, so document order decided -- and a directive above a
/// `class` always precedes the one at the site inside it. The broad one absorbed
/// the finding and the specific one was reported stale, "delete the comment",
/// which is exactly the comment documenting the real exception. Deleting the
/// broad one later would then have silently *widened* the blind spot: the site
/// it had been covering by accident is not the site anyone wrote it for.
///
/// Ties fall to document order, which `min_by_key` keeps -- widths tie only for
/// directives on the same statement, where either answer is the same answer.
pub(crate) fn covering<'a>(
    directives: &'a [Directive],
    rule: Option<&str>,
    offset: usize,
) -> Option<&'a Directive> {
    directives
        .iter()
        .filter(|d| d.covers(rule, offset))
        .min_by_key(|d| d.covers.1 - d.covers.0)
}

impl Directive {
    /// Whether this directive accepts findings of `rule` at `offset`.
    pub(crate) fn covers(&self, rule: Option<&str>, offset: usize) -> bool {
        if offset < self.covers.0 || offset >= self.covers.1 {
            return false;
        }
        // A bare-pattern run has no id, and suppression is for standing
        // enforcement -- an ad-hoc query is exploration by someone who typed the
        // pattern seconds ago.
        rule.is_some_and(|id| self.rules.iter().any(|r| r == id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(src: &str) -> (Vec<Directive>, Vec<(usize, &'static str)>) {
        let parsed = ruby_prism::parse(src.as_bytes());
        directives(&parsed, src.as_bytes())
    }

    /// Offset of `needle` in `src`, for asserting what a directive reaches.
    fn at(src: &str, needle: &str) -> usize {
        src.find(needle).expect("needle")
    }

    #[test]
    fn a_trailing_directive_covers_its_own_line() {
        let src = "sleep 1  # rwr:ignore style/no-sleep\n";
        let (found, _) = read(src);
        assert!(found[0].covers(Some("style/no-sleep"), at(src, "sleep 1")));
        assert_eq!(found[0].rules, vec!["style/no-sleep"]);
    }

    #[test]
    fn a_leading_directive_covers_the_next_code_line() {
        let src = "# rwr:ignore style/no-sleep\nsleep 1\n";
        let (found, _) = read(src);
        assert!(found[0].covers(Some("style/no-sleep"), at(src, "sleep 1")));
    }

    /// The unit is the node, not the line: above a `def`, it covers the method.
    /// A line-scoped directive would sit above the definition and cover nothing
    /// but its signature, which is never what anyone means.
    #[test]
    fn a_leading_directive_covers_the_whole_definition() {
        let src = "# rwr:ignore a/b\ndef three\n  return nil\nend\n";
        let (found, _) = read(src);
        assert!(found[0].covers(Some("a/b"), at(src, "return nil")));
        // And stops at its end.
        assert!(!found[0].covers(Some("a/b"), src.len()));
    }

    /// A directive above the *first* statement in a file must not take the
    /// file. The widest node starting on that line is the program itself --
    /// a comment is not in the tree, so the root begins on the same line -- and
    /// scoping by node rather than by statement silently swallowed everything
    /// below.
    #[test]
    fn a_directive_stops_at_the_end_of_its_statement() {
        let src =
            "# rwr:ignore a/b\ndef covered\n  return nil\nend\n\ndef after\n  return nil\nend\n";
        let (found, _) = read(src);
        let inside = at(src, "return nil");
        let outside = src.rfind("return nil").expect("second");
        assert!(found[0].covers(Some("a/b"), inside));
        assert!(
            !found[0].covers(Some("a/b"), outside),
            "must not reach the next method"
        );
    }

    /// Everything nested inside the covered statement is covered, including a
    /// block several levels down -- that is what "the whole method" means.
    #[test]
    fn a_directive_reaches_nested_statements() {
        let src = "# rwr:ignore a/b\ndef covered\n  [1].each do\n    return nil\n  end\nend\n";
        let (found, _) = read(src);
        assert!(found[0].covers(Some("a/b"), at(src, "return nil")));
    }

    /// Stacked above a doc comment, it still reaches the code.
    #[test]
    fn a_leading_directive_skips_intervening_comments() {
        let src = "# rwr:ignore a/b\n# Why this waits.\nsleep 1\n";
        let (found, _) = read(src);
        assert!(found[0].covers(Some("a/b"), at(src, "sleep 1")));
    }

    /// Attachment does not cross a blank line, so a stray directive does not
    /// silently reach whatever happens to follow it.
    #[test]
    fn a_blank_line_ends_the_search() {
        let src = "# rwr:ignore a/b\n\nsleep 1\n";
        let (found, _) = read(src);
        assert!(!found[0].covers(Some("a/b"), at(src, "sleep 1")));
    }

    #[test]
    fn several_rules_on_one_directive() {
        let (found, _) = read("sleep 1 # rwr:ignore a/b, c/d\n");
        assert_eq!(found[0].rules, vec!["a/b", "c/d"]);
    }

    /// A reason after `--` is prose, not a rule name. Writing one is the
    /// natural thing to do, and swallowing it made the directive name a rule
    /// nothing has -- which is neither honoured nor reported, since an unknown
    /// id is assumed to belong to another pack.
    #[test]
    fn a_reason_after_a_dash_is_not_a_rule_name() {
        let src = "sleep 1 # rwr:ignore a/b -- flaky in CI, see PIE-4\n";
        let (found, _) = read(src);
        assert_eq!(found[0].rules, vec!["a/b"]);
    }

    /// Space-separated names work too, since that is how people write lists.
    #[test]
    fn names_may_be_separated_by_spaces_or_commas() {
        let src = "sleep 1 # rwr:ignore a/b c/d, e/f\n";
        let (found, _) = read(src);
        assert_eq!(found[0].rules, vec!["a/b", "c/d", "e/f"]);
    }

    /// A blanket ignore cannot be checked for staleness, so it is an error
    /// rather than a very effective directive.
    #[test]
    fn a_bare_directive_is_malformed() {
        let (found, bad) = read("sleep 1 # rwr:ignore\n");
        assert!(found.is_empty());
        assert_eq!(bad.len(), 1);
    }

    /// The typo that was silent: neither honoured, nor stale, nor malformed.
    #[test]
    fn a_directive_naming_a_rule_this_run_lacks_is_reported() {
        let (found, _) = read("puts 1 # rwr:ignore style/no-puts\n");
        let unknown = unrecognised(&found, &["no_puts"], "a.rb");
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[0].rule, "style/no-puts");
        // Namespace, case and separator are the three ways the docs' examples
        // differ from a standalone rule file's id, so this one is a typo and
        // the report can say which rule was meant.
        assert_eq!(unknown[0].did_you_mean.as_deref(), Some("no_puts"));
    }

    /// A rule from a pack this run did not load is still reported -- the
    /// directive silenced nothing either way -- but with no suggestion, since
    /// there is nothing it resembles.
    #[test]
    fn an_unrelated_id_is_reported_without_a_guess() {
        let (found, _) = read("sleep 1 # rwr:ignore other/no-sleep\n");
        let unknown = unrecognised(&found, &["no_puts"], "a.rb");
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[0].did_you_mean, None);
    }

    /// A directive naming one good id and one typo reports only the typo.
    #[test]
    fn a_recognised_id_beside_a_typo_is_left_alone() {
        let (found, _) = read("puts 1 # rwr:ignore no_puts, no-sleep\n");
        let unknown = unrecognised(&found, &["no_puts", "no_sleep"], "a.rb");
        assert_eq!(unknown.len(), 1);
        assert_eq!(unknown[0].rule, "no-sleep");
        assert_eq!(unknown[0].did_you_mean.as_deref(), Some("no_sleep"));
    }

    /// Prose *about* the convention is not an instruction. A comment saying
    /// the team does not use directives, or a `# TODO: add rwr:ignore ...`,
    /// silenced the very site it was describing -- and spent the rest of its
    /// words as rule names, so the run also reported three rules nothing has.
    /// RuboCop, ESLint and Semgrep all require the marker to open the comment.
    #[test]
    fn prose_mentioning_the_marker_is_not_a_directive() {
        for text in [
            "return nil  # We do not use rwr:ignore style/return-nil in this repo\n",
            "return nil  # TODO: add rwr:ignore style/return-nil here\n",
            "return nil  # see rwr:ignore\n",
        ] {
            let (found, bad) = read(text);
            assert!(found.is_empty(), "read a directive out of prose: {text}");
            assert!(
                bad.is_empty(),
                "and did not report it malformed either: {text}"
            );
        }
    }

    /// The marker has to be the whole word. `rwr:ignored` is English, and
    /// taking it as the marker left `d` behind as a rule name.
    #[test]
    fn a_longer_word_starting_with_the_marker_is_not_a_directive() {
        let (found, bad) = read("return nil # rwr:ignored by policy\n");
        assert!(found.is_empty());
        assert!(bad.is_empty());
    }

    /// Written without a space, which is how a fair number of people write
    /// them, and how they worked before the marker had to open the comment.
    #[test]
    fn the_marker_needs_no_space_after_the_hash() {
        let src = "sleep 1 #rwr:ignore a/b\n";
        let (found, _) = read(src);
        assert_eq!(found[0].rules, vec!["a/b"]);
        assert!(found[0].covers(Some("a/b"), at(src, "sleep 1")));
    }

    /// Names split on `,`, space and tab only; what keeps that narrow list
    /// safe is the `trim` after it. Pinned because the list reads like the
    /// whole rule and is not -- a CRLF file would otherwise name `a/b\r`,
    /// a rule nothing has.
    #[test]
    fn a_carriage_return_is_not_part_of_a_rule_name() {
        let (found, _) = read("sleep 1 # rwr:ignore a/b\r\n");
        assert_eq!(found[0].rules, vec!["a/b"]);
    }

    /// An `=begin`/`=end` block is prose, not an instruction. It used to be
    /// read as one, and since names did not split on newline the id became
    /// `"style/return-nil\n=end"` -- printed with a line break through the
    /// middle of the stale report.
    #[test]
    fn a_directive_inside_an_embdoc_is_not_read() {
        let (found, bad) = read("=begin\nrwr:ignore a/b\n=end\nsleep 1\n");
        assert!(found.is_empty(), "{found:?}");
        assert!(bad.is_empty());
    }

    /// A name written twice is one name. Staleness and the unknown-id report
    /// both walk `rules` once per entry, so a repeat printed the same
    /// `file:line` twice and counted it twice -- "2 stale directives" for one
    /// comment, which reads as two places to go and fix.
    #[test]
    fn a_name_repeated_on_one_directive_is_one_name() {
        let (found, _) = read("sleep 1 # rwr:ignore a/b, a/b\n");
        assert_eq!(found[0].rules, vec!["a/b"]);
        assert_eq!(unrecognised(&found, &[], "a.rb").len(), 1);
    }

    /// Deduplicating keeps the order they were written in, so a report reads
    /// back the way the comment does.
    #[test]
    fn deduplicating_names_keeps_the_written_order() {
        let (found, _) = read("sleep 1 # rwr:ignore c/d a/b c/d\n");
        assert_eq!(found[0].rules, vec!["c/d", "a/b"]);
    }

    /// Nested directives: the narrowest one takes the finding.
    ///
    /// Resolution was `.find(...)`, so document order won and a directive above
    /// a `class` always precedes the one at the site. The broad one absorbed the
    /// finding and the specific one -- the one documenting the actual exception
    /// -- was reported stale, "delete the comment". Removing the broad one later
    /// would then have silently widened the blind spot rather than narrowed it.
    #[test]
    fn the_narrowest_covering_directive_takes_the_finding() {
        let src = "# rwr:ignore a/b\nclass K\n  def m\n    # rwr:ignore a/b\n    return nil\n  end\nend\n";
        let (found, _) = read(src);
        let here = at(src, "return nil");
        assert_eq!(found.len(), 2);
        // Both cover it; the inner one is the one that answers.
        assert!(found[0].covers(Some("a/b"), here));
        assert!(found[1].covers(Some("a/b"), here));
        let taken = covering(&found, Some("a/b"), here).expect("covered");
        assert_eq!(taken.line, 4, "the class-level directive took it");
    }

    /// Equal width is impossible for real nesting, but a tie must still be
    /// decided the same way twice -- so it falls to document order.
    #[test]
    fn a_tie_is_broken_by_document_order() {
        let src = "# rwr:ignore a/b\n# rwr:ignore a/b\nreturn nil\n";
        let (found, _) = read(src);
        let taken = covering(&found, Some("a/b"), at(src, "return nil")).expect("covered");
        assert_eq!(taken.line, 1);
    }

    /// A template directive is read out of the raw text, in every dialect --
    /// the template pass never looked for one at all, so an ERB or Haml
    /// directive neither suppressed nor was reported.
    #[test]
    fn a_template_directive_is_read_in_every_dialect() {
        for (dialect, text) in [
            ("erb", "<div>\n  <%# rwr:ignore a/b %>\n</div>\n"),
            ("haml", "%div\n  -# rwr:ignore a/b\n"),
            ("slim", "div\n  / rwr:ignore a/b\n"),
        ] {
            let found = in_template(text.as_bytes(), "v");
            assert_eq!(found.len(), 1, "{dialect}");
            assert_eq!(found[0].rules, vec!["a/b"], "{dialect}");
            assert_eq!(found[0].line, 2, "{dialect}");
        }
    }

    /// The ERB tag close is not a rule name. Splitting the rest of the line on
    /// whitespace alone would report `%>` as a rule this run does not have.
    #[test]
    fn a_tag_close_is_not_a_rule_name() {
        let found = in_template(b"<%# rwr:ignore a/b, c/d %>\n", "v");
        assert_eq!(found[0].rules, vec!["a/b", "c/d"]);
    }

    /// A bare one names no rule. Reported all the same -- in a template the
    /// whole category is "this did nothing", so there is nothing to tell apart.
    #[test]
    fn a_bare_template_directive_is_still_reported() {
        let found = in_template(b"%div\n  -# rwr:ignore\n", "v");
        assert_eq!(found.len(), 1);
        assert!(found[0].rules.is_empty());
    }

    /// Whole word, as in Ruby: `rwr:ignored` is English.
    #[test]
    fn a_longer_word_is_not_the_marker_in_a_template_either() {
        assert!(in_template(b"<%# rwr:ignored by policy %>\n", "v").is_empty());
    }

    /// The template line an ERB directive covers, 0 for none.
    fn erb_covers(src: &str) -> usize {
        let read = in_erb(src.as_bytes()).expect("stitches");
        assert_eq!(read.directives.len(), 1, "{src}");
        let (start, end) = read.directives[0].covers;
        if end == 0 {
            return 0;
        }
        assert!(end > start);
        crate::source::line_col(src.as_bytes(), start).0
    }

    /// Anything else on the line keeps a directive to it -- HTML, Ruby, or a
    /// tag after it -- and tag delimiters and comments are not anything.
    #[test]
    fn an_erb_directive_covers_its_line_or_the_next() {
        for (src, line) in [
            ("<%# rwr:ignore a/b %><%= foo %>\n<%= foo %>\n", 1),
            ("<div><%# rwr:ignore a/b %>\n<%= foo %>\n", 1),
            ("<% foo # rwr:ignore a/b %>\n<%= foo %>\n", 1),
            ("<% # rwr:ignore a/b\n  foo %>\n", 2),
            ("<%#\n  rwr:ignore a/b\n%>\n<%# why %>\n<%= foo %>\n", 5),
            ("<%# rwr:ignore a/b -%>\n\n<%= foo %>\n", 0),
            ("<%= foo %>\n<%# rwr:ignore a/b %>\n", 0),
        ] {
            assert_eq!(erb_covers(src), line, "{src:?}");
        }
    }

    /// A comment tag running on is read on its marker's line only, so prose on
    /// the lines after it is not a list of rule names.
    #[test]
    fn an_erb_comment_tag_names_rules_on_its_marker_line_only() {
        let read = in_erb(b"<%#\n  rwr:ignore a/b\n  because widgets are trusted\n%>\n").unwrap();
        assert_eq!(read.directives[0].rules, vec!["a/b"]);
        assert_eq!(read.directives[0].line, 2);
    }

    /// A marker that does not open an ERB comment is not read, and a template
    /// that does not stitch is not read at all.
    #[test]
    fn only_an_erb_comment_carries_a_directive() {
        let read = in_erb(b"<!-- rwr:ignore a/b -->\n<%= \"rwr:ignore a/b\" %>\n").unwrap();
        assert!(read.directives.is_empty() && read.markers.is_empty());
        assert!(in_erb(b"<% if x %>\n<%# rwr:ignore a/b %>\n").is_none());
    }

    #[test]
    fn a_directive_only_covers_the_rules_it_names() {
        let src = "sleep 1 # rwr:ignore a/b\n";
        let (found, _) = read(src);
        let here = at(src, "sleep 1");
        assert!(found[0].covers(Some("a/b"), here));
        assert!(!found[0].covers(Some("c/d"), here));
        // A bare pattern has no id to name, and suppression is for standing
        // enforcement rather than an ad-hoc query.
        assert!(!found[0].covers(None, here));
    }
}
