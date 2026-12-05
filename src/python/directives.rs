//! `# rwr:ignore` directives in Python, with Ruby's meaning (D72).
//!
//! Only the two language-specific inputs live here: which comments a file has,
//! read from ruff's tokens, and which spans are statements. Attachment, the
//! widest-statement rule and rule-name parsing are `suppress`'s, shared with
//! Ruby, so a directive cannot mean one thing in one language and another in
//! the other.

use ruff_python_ast::statement_visitor::{StatementVisitor, walk_stmt};
use ruff_python_ast::token::TokenKind;
use ruff_python_ast::{ModModule, Stmt};
use ruff_python_parser::Parsed;
use ruff_text_size::Ranged;

use crate::suppress::{Directive, Units};

/// Every directive in a parsed Python file, and the malformed ones by line --
/// the same pair `suppress::directives` returns for Ruby.
///
/// Recurses with the statement nesting, so call it on a thread with
/// `python::STACK`, as the parse itself is.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "the Python check/rewrite path is its caller")
)]
pub(crate) fn directives(
    parsed: &Parsed<ModModule>,
    source: &[u8],
) -> (Vec<Directive>, Vec<(usize, &'static str)>) {
    let comments = parsed
        .tokens()
        .iter()
        .filter(|t| t.kind() == TokenKind::Comment)
        .map(|t| (t.start().to_usize(), t.end().to_usize()));
    let mut collect = Statements {
        source,
        units: Units::default(),
    };
    collect.visit_body(&parsed.syntax().body);
    crate::suppress::attach(source, comments, &collect.units)
}

/// Every statement at every depth, offered as a unit on the line it starts.
struct Statements<'s> {
    source: &'s [u8],
    units: Units,
}

impl<'a> StatementVisitor<'a> for Statements<'_> {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        let (start, end) = (stmt.start().to_usize(), stmt.end().to_usize());
        let line = |at: usize| crate::source::line_col(self.source, at).0;
        self.units.offer(line(start), start, end);
        // A decorated definition starts at its first decorator, so its
        // `def`/`class` line starts no statement. Ruby's `memoize def m` puts
        // both on one line and a directive there covers the whole call; the
        // header line here means the same definition, decorators included.
        let header = match stmt {
            Stmt::FunctionDef(def) if !def.decorator_list.is_empty() => Some(def.name.start()),
            Stmt::ClassDef(class) if !class.decorator_list.is_empty() => Some(class.name.start()),
            _ => None,
        };
        if let Some(name) = header {
            self.units.offer(line(name.to_usize()), start, end);
        }
        walk_stmt(self, stmt);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(src: &str) -> (Vec<Directive>, Vec<(usize, &'static str)>) {
        let parsed = ruff_python_parser::parse_module(src).expect("parses");
        directives(&parsed, src.as_bytes())
    }

    fn ruby(src: &str) -> (Vec<Directive>, Vec<(usize, &'static str)>) {
        let parsed = ruby_prism::parse(src.as_bytes());
        crate::suppress::directives(&parsed, src.as_bytes())
    }

    fn at(src: &str, needle: &str) -> usize {
        src.find(needle).expect("needle")
    }

    /// Premise: ruff starts a decorated definition at its first decorator, so
    /// the `def` line on its own starts no statement.
    #[test]
    fn a_decorated_definition_starts_at_its_decorator() {
        let parsed = ruff_python_parser::parse_module("@d\ndef f():\n    pass\n").expect("parses");
        assert_eq!(parsed.syntax().body[0].start().to_usize(), 0);
    }

    /// One table, both languages: each case is the same shape written in Ruby
    /// and in Python, and the directive must cover the same thing in each.
    /// `$` marks the site whose coverage is asserted.
    #[test]
    fn scope_units_match_ruby() {
        let cases: &[(&str, &str, &str, bool)] = &[
            (
                "trailing covers its own line",
                "sleep 1  # rwr:ignore a/b\n",
                "sleep(1)  # rwr:ignore a/b\n",
                true,
            ),
            (
                "leading covers the next line",
                "# rwr:ignore a/b\nsleep 1\n",
                "# rwr:ignore a/b\nsleep(1)\n",
                true,
            ),
            (
                "leading above a def covers its body",
                "# rwr:ignore a/b\ndef m\n  sleep 1\nend\n",
                "# rwr:ignore a/b\ndef m():\n    sleep(1)\n",
                true,
            ),
            (
                "a def does not reach the next one",
                "# rwr:ignore a/b\ndef m\n  nil\nend\n\ndef n\n  sleep 1\nend\n",
                "# rwr:ignore a/b\ndef m():\n    pass\n\ndef n():\n    sleep(1)\n",
                false,
            ),
            (
                "trailing a def header covers the body",
                "def m # rwr:ignore a/b\n  sleep 1\nend\n",
                "def m():  # rwr:ignore a/b\n    sleep(1)\n",
                true,
            ),
            (
                "trailing a block header covers the block",
                "if x # rwr:ignore a/b\n  sleep 1\nend\n",
                "if x:  # rwr:ignore a/b\n    sleep(1)\n",
                true,
            ),
            (
                "trailing a loop header covers the loop",
                "while x # rwr:ignore a/b\n  sleep 1\nend\n",
                "while x:  # rwr:ignore a/b\n    sleep(1)\n",
                true,
            ),
            (
                "an else header starts no statement",
                "if x\n  nil\nelse # rwr:ignore a/b\n  sleep 1\nend\n",
                "if x:\n    pass\nelse:  # rwr:ignore a/b\n    sleep(1)\n",
                false,
            ),
            (
                "an elsif/elif header starts no statement",
                "if x\n  nil\nelsif y # rwr:ignore a/b\n  sleep 1\nend\n",
                "if x:\n    pass\nelif y:  # rwr:ignore a/b\n    sleep(1)\n",
                false,
            ),
            (
                "intervening comments are skipped",
                "# rwr:ignore a/b\n# why\nsleep 1\n",
                "# rwr:ignore a/b\n# why\nsleep(1)\n",
                true,
            ),
            (
                "a blank line ends the search",
                "# rwr:ignore a/b\n\nsleep 1\n",
                "# rwr:ignore a/b\n\nsleep(1)\n",
                false,
            ),
            (
                "nested statements are reached",
                "# rwr:ignore a/b\ndef m\n  [1].each do\n    sleep 1\n  end\nend\n",
                "# rwr:ignore a/b\ndef m():\n    for _ in [1]:\n        sleep(1)\n",
                true,
            ),
            (
                "the last line of a multi-line call starts nothing",
                "foo(\n  1,\n) # rwr:ignore a/b\nsleep 1\n",
                "foo(\n    1,\n)  # rwr:ignore a/b\nsleep(1)\n",
                false,
            ),
        ];
        for (name, rb, py, covered) in cases {
            for (lang, src, (found, _)) in [("ruby", rb, ruby(rb)), ("python", py, read(py))] {
                assert_eq!(found.len(), 1, "{name} ({lang})");
                let site = at(src, "sleep");
                assert_eq!(
                    found[0].covers(Some("a/b"), site),
                    *covered,
                    "{name} ({lang})"
                );
            }
        }
    }

    /// Above the decorators, a directive covers the decorated definition --
    /// decorators and body alike -- as Ruby's above `memoize def m` does.
    #[test]
    fn above_the_decorators_covers_the_definition() {
        let src = "# rwr:ignore a/b\n@cache(f(1))\ndef m():\n    sleep(1)\n\nsleep(2)\n";
        let (found, _) = read(src);
        assert!(found[0].covers(Some("a/b"), at(src, "f(1)")));
        assert!(found[0].covers(Some("a/b"), at(src, "sleep(1)")));
        assert!(!found[0].covers(Some("a/b"), at(src, "sleep(2)")));
    }

    /// On or just above the `def` line of a decorated function, it covers the
    /// same definition: Ruby's `memoize def m # rwr:ignore` takes the whole call.
    #[test]
    fn the_header_of_a_decorated_definition_covers_it() {
        for src in [
            "@cache(f(1))\ndef m():  # rwr:ignore a/b\n    sleep(1)\n",
            "@cache(f(1))\n# rwr:ignore a/b\ndef m():\n    sleep(1)\n",
            "@dataclass\nclass K:  # rwr:ignore a/b\n    x = sleep(1)\n",
        ] {
            let (found, _) = read(src);
            assert!(found[0].covers(Some("a/b"), at(src, "sleep(1)")), "{src}");
            assert!(found[0].covers(Some("a/b"), at(src, "@")), "{src}");
        }
        let ruby_src = "memoize def m # rwr:ignore a/b\n  sleep 1\nend\n";
        let (found, _) = ruby(ruby_src);
        assert!(found[0].covers(Some("a/b"), at(ruby_src, "memoize")));
        assert!(found[0].covers(Some("a/b"), at(ruby_src, "sleep")));
    }

    /// Between two decorators names no statement start, so it covers nothing
    /// and is reported stale rather than guessed at.
    #[test]
    fn between_decorators_covers_nothing() {
        let src = "@a\n# rwr:ignore a/b\n@b\ndef m():\n    sleep(1)\n";
        let (found, _) = read(src);
        assert!(!found[0].covers(Some("a/b"), at(src, "sleep(1)")));
    }

    /// Above the first statement it covers that statement, not the module --
    /// the trap Ruby's scoping fell into once (architecture §5).
    #[test]
    fn a_directive_above_the_first_statement_does_not_take_the_file() {
        let src = "# rwr:ignore a/b\nimport os\nsleep(1)\n";
        let (found, _) = read(src);
        assert!(found[0].covers(Some("a/b"), at(src, "import")));
        assert!(!found[0].covers(Some("a/b"), at(src, "sleep(1)")));
    }

    /// A module docstring is a statement like any other, so a directive above
    /// it covers the docstring alone.
    #[test]
    fn a_directive_above_a_docstring_covers_only_the_docstring() {
        let src = "# rwr:ignore a/b\n\"\"\"Doc.\"\"\"\nsleep(1)\n";
        let (found, _) = read(src);
        assert!(!found[0].covers(Some("a/b"), at(src, "sleep(1)")));
    }

    /// The marker in a string is text, not a comment, and the lexer is what
    /// says so -- a text search would read both of these as directives.
    #[test]
    fn a_marker_inside_a_string_is_not_a_directive() {
        let (found, bad) = read(
            "x = \"# rwr:ignore a/b\"\ny = \"\"\"\n# rwr:ignore a/b\n\"\"\"\nf\"{z} # rwr:ignore a/b\"\n",
        );
        assert!(found.is_empty(), "{found:?}");
        assert!(bad.is_empty());
    }

    /// The text rules are Ruby's: a bare directive is malformed, prose naming
    /// the marker is not a directive, `--` starts a reason.
    #[test]
    fn directive_text_reads_as_in_ruby() {
        let (found, bad) = read("sleep(1)  # rwr:ignore\n");
        assert!(found.is_empty());
        assert_eq!(bad, [(1, "names no rule; `# rwr:ignore <rule-id>`")]);

        let (found, bad) = read("sleep(1)  # TODO: add rwr:ignore a/b here\n");
        assert!(found.is_empty() && bad.is_empty());

        let (found, _) = read("sleep(1)  #rwr:ignore a/b, c/d c/d -- flaky\n");
        assert_eq!(found[0].rules, ["a/b", "c/d"]);
    }

    /// Nested directives resolve as in Ruby: the narrowest takes the finding.
    #[test]
    fn the_narrowest_covering_directive_takes_the_finding() {
        let src = "# rwr:ignore a/b\nclass K:\n    def m(self):\n        # rwr:ignore a/b\n        sleep(1)\n";
        let (found, _) = read(src);
        let taken =
            crate::suppress::covering(&found, Some("a/b"), at(src, "sleep")).expect("covered");
        assert_eq!(taken.line, 4);
    }

    /// Unknown ids are reported with Ruby's suggestion rule.
    #[test]
    fn an_unknown_id_gets_the_same_suggestion() {
        let (found, _) = read("print(1)  # rwr:ignore style/no-print\n");
        let unknown = crate::suppress::unrecognised(&found, &["no_print"], "a.py");
        assert_eq!(unknown[0].did_you_mean.as_deref(), Some("no_print"));
    }

    /// Deep statement nesting must not abort the run. Each level costs a line
    /// of indentation, so the source grows with the square of the depth.
    #[test]
    fn deep_nesting_does_not_abort() {
        let depth = 2_000;
        let src: String = (0..depth)
            .map(|i| format!("{}if x:\n", " ".repeat(i)))
            .collect::<String>()
            + &" ".repeat(depth)
            + "pass  # rwr:ignore a/b\n";
        let result = std::thread::Builder::new()
            .stack_size(crate::python::STACK)
            .spawn(move || {
                ruff_python_parser::parse_module(&src)
                    .ok()
                    .map(|p| directives(&p, src.as_bytes()).0.len())
            })
            .expect("spawns")
            .join()
            .expect("does not panic");
        assert_eq!(result, Some(1));
    }
}
