//! Python: parsing, pattern preparation and structural search (D132).
//!
//! A pipeline of its own, deliberately: ruff's owned AST and Prism's borrowed
//! nodes share no useful trait, so this mirrors the Ruby paths rather than
//! abstracting over them. `find` searches; `apply` is the `check`/`rewrite`
//! evaluator, with `rewrite` doing the splicing. `directives` reads `# rwr:ignore`;
//! residue is not computed for Python yet, and the CLI says so.

mod apply;
pub(crate) mod directives;
mod matcher;
mod pattern;
mod rewrite;
mod scope;
mod semantic;

pub(crate) use apply::Engine;
pub(crate) use pattern::{Pattern, PatternError};

use std::ops::Range;

/// Why a file yielded no tree.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Unparsed;

/// Every match of `pattern` in `src`, as byte ranges, nested matches included.
///
/// A file that is not UTF-8 or has any syntax error is `Unparsed`: reported,
/// never recovered into a guessed tree.
pub(crate) fn find(pattern: &Pattern, src: &[u8]) -> Result<Vec<Range<usize>>, Unparsed> {
    let text = std::str::from_utf8(src).map_err(|_| Unparsed)?;
    let parsed = ruff_python_parser::parse_module(text).map_err(|_| Unparsed)?;
    Ok(matcher::search(pattern, &parsed)
        .into_iter()
        .map(|r| r.start().to_usize()..r.end().to_usize())
        .collect())
}

/// A Python parse's comments, as byte ranges in source order: ruff's own
/// tokens, so a `#` inside a string is never one.
pub(crate) fn comment_ranges(
    parsed: &ruff_python_parser::Parsed<ruff_python_ast::ModModule>,
) -> Vec<Range<usize>> {
    use ruff_text_size::Ranged;
    parsed
        .tokens()
        .iter()
        .filter(|t| t.kind() == ruff_python_ast::token::TokenKind::Comment)
        .map(|t| t.start().to_usize()..t.end().to_usize())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruff_python_ast::{Expr, Stmt};
    use ruff_text_size::Ranged;

    fn texts(pattern: &str, src: &str) -> Vec<String> {
        let p = Pattern::prepare(pattern).unwrap_or_else(|e| panic!("{pattern}: {e}"));
        find(&p, src.as_bytes())
            .expect("parses")
            .into_iter()
            .map(|r| src[r].to_string())
            .collect()
    }

    /// Premise: an expression's range excludes its enclosing parentheses, so a
    /// match reports `a + b`, not `(a + b)`.
    #[test]
    fn expression_range_excludes_enclosing_parens() {
        let parsed = ruff_python_parser::parse_module("x = (a + b)\n").expect("parses");
        let Stmt::Assign(assign) = &parsed.syntax().body[0] else {
            panic!("an assignment")
        };
        assert!(matches!(*assign.value, Expr::BinOp(_)));
        assert_eq!(assign.value.range().start().to_usize(), 5);
        assert_eq!(assign.value.range().end().to_usize(), 10);
        assert_eq!(texts("$A + $B", "x = (a + b)\n"), ["a + b"]);
    }

    /// Premise: a syntax error is an error, not a recovered tree.
    #[test]
    fn a_syntax_error_is_unparsed_not_recovered() {
        let p = Pattern::prepare("f($X)").expect("valid");
        assert_eq!(find(&p, b"f(1)\ndef broken(:\n"), Err(Unparsed));
        assert_eq!(find(&p, b"f(\xff)\n"), Err(Unparsed));
    }

    #[test]
    fn statement_matching_cases() {
        let src = "def f(xs):\n    if xs:\n        return None\n    for x in xs:\n        y = None; z = 1  # note\n    return\n";
        let cases: &[(&str, &str, &[&str])] = &[
            // Any depth, and only the statement: a `;` sibling and a trailing
            // comment are not part of it.
            ("$V = None", src, &["y = None"]),
            // `return` and `return None` are different statements.
            ("return None", src, &["return None"]),
            ("return", src, &["return"]),
            ("return $X", src, &["return None"]),
            // Fields match exactly: one target is not two.
            ("$V = 1", "a = b = 1\na = 1\n", &["a = 1"]),
            ("$A = $B = 1", "a = b = 1\na = 1\n", &["a = b = 1"]),
            ("$X += 1", "a += 1\na -= 1\na = a + 1\n", &["a += 1"]),
            // A repeat binds across a target and a value: `a` stored is `a` read.
            ("$V = $V + 1", "a = a + 1\na = b + 1\n", &["a = a + 1"]),
            (
                "assert $X == $Y",
                "assert a == b\nassert a == b, 'm'\n",
                &["assert a == b"],
            ),
            (
                "raise $E from None",
                "raise A from None\nraise A\n",
                &["raise A from None"],
            ),
            ("del $D[$K]", "del d[k]\ndel d\n", &["del d[k]"]),
            ("$A, *$R = $X", "a, b, c = t\na = t\n", &["a, b, c = t"]),
            // A literal statement compares whole.
            (
                "from a.b import X",
                "from a.b import X\nfrom a.b import X, Y\nfrom a.c import X\n",
                &["from a.b import X"],
            ),
            ("pass", "if x:\n    pass\n", &["pass"]),
            // A statement pattern matches statements, never an expression.
            ("$V = None", "f(v := None)\n", &[]),
        ];
        for (pattern, src, want) in cases {
            assert_eq!(texts(pattern, src), *want, "{pattern} in {src:?}");
        }
    }

    #[test]
    fn matching_cases() {
        let cases: &[(&str, &str, &[&str])] = &[
            // Runs take any number of positional elements.
            ("f(*$A)", "f()\nf(1, 2)\ng(1)\n", &["f()", "f(1, 2)"]),
            ("f($X, *_)", "f()\nf(1)\nf(1, 2)\n", &["f(1)", "f(1, 2)"]),
            ("[*_, $L]", "[1, 2, 3]\n[]\n", &["[1, 2, 3]"]),
            // A run binds a sequence, and a repeat must be equal to it.
            (
                "f(*$A) + g(*$A)",
                "f(1, 2) + g(1, 2)\nf(1) + g(2)\n",
                &["f(1, 2) + g(1, 2)"],
            ),
            // Repeated $X: AST equality, not text -- spacing and parens differ.
            (
                "$X == $X",
                "a.b == a . b\na == b\n(c) == c\n",
                &["a.b == a . b", "(c) == c"],
            ),
            // Nested matches are all reported (D15).
            ("f($X)", "f(f(1))\n", &["f(f(1))", "f(1)"]),
            // Keywords match by name in any order, and extra ones fail
            // unless `**` takes them.
            (
                "f(a=$A, b=$B)",
                "f(b=2, a=1)\nf(a=1)\nf(a=1, b=2, c=3)\n",
                &["f(b=2, a=1)"],
            ),
            ("f(a=$A, **_)", "f(a=1, c=3)\nf(c=3)\n", &["f(a=1, c=3)"]),
            // A trailing run in a pattern naming no keyword takes them too,
            // as in Ruby; and a repeat compares the keywords it took.
            (
                "f(*_)",
                "f(1)\nf(1, k=2)\nf(k=2)\n",
                &["f(1)", "f(1, k=2)", "f(k=2)"],
            ),
            ("f($X, *_)", "f(k=2)\nf(1, k=2)\n", &["f(1, k=2)"]),
            (
                "f(*$A) + g(*$A)",
                "f(k=1) + g(k=1)\nf(k=1) + g(k=2)\n",
                &["f(k=1) + g(k=1)"],
            ),
            // Not trailing, or keywords named: `*` is positional only.
            ("f(*_, $X)", "f(1, 2)\nf(1, k=2)\n", &["f(1, 2)"]),
            ("f(*_, a=$A)", "f(1, a=1)\nf(1, a=1, c=3)\n", &["f(1, a=1)"]),
            ("f(*_, **_)", "f(1)\nf(1, k=2)\n", &["f(1)", "f(1, k=2)"]),
            // Attribute names bind as identifiers.
            ("$O.$M()", "a.b()\nc()\n", &["a.b()"]),
            ("$O.$M.$M", "a.x.x\na.x.y\n", &["a.x.x"]),
            // Literal subtrees compare structurally.
            (
                "$X.filter(*$A).first()",
                "q.filter(a, b).first()\nq.filter().first(1)\n",
                &["q.filter(a, b).first()"],
            ),
            ("not $X", "not a\n-a\n", &["not a"]),
            (
                "$A if $B else $C",
                "x = 1 if c else 2\n",
                &["1 if c else 2"],
            ),
            (
                "await $X",
                "async def f():\n    await g()\n",
                &["await g()"],
            ),
            ("lambda: $B", "lambda: 1\nlambda x: 1\n", &["lambda: 1"]),
            ("$D[$K]", "d['k']\n", &["d['k']"]),
            ("$S[$A:$B]", "s[1:2]\ns[1:]\n", &["s[1:2]"]),
            ("{$K: $V}", "{1: 2}\n{1: 2, 3: 4}\n", &["{1: 2}"]),
            ("$A < $B < $C", "a < b < c\na < b\n", &["a < b < c"]),
            (
                r#""_".join($X)"#,
                "'_'.join(xs)\n'-'.join(xs)\n",
                &["'_'.join(xs)"],
            ),
            // The gettext collision D32's `_` trade accepts: `_` is a wildcard.
            (
                "_(\"hi\")",
                "_(\"hi\")\ngettext(\"hi\")\n",
                &["_(\"hi\")", "gettext(\"hi\")"],
            ),
            // Matches inside decorators, defaults and annotations too.
            (
                "f($X)",
                "@f(1)\ndef g(a=f(2)) -> f(3): pass\n",
                &["f(1)", "f(2)", "f(3)"],
            ),
        ];
        for (pattern, src, want) in cases {
            assert_eq!(texts(pattern, src), *want, "{pattern} over {src:?}");
        }
    }

    /// Identity: a pattern that is the source itself matches the source, at its
    /// own range -- the range arithmetic round-trips.
    #[test]
    fn a_pattern_matches_its_own_source() {
        for src in [
            "a.b(c, *d, e=f, **g)",
            "[x for x in y if x]",
            "f\"{a!r:>{w}}\"",
            "lambda a, *b, c=1, **d: (a, b)",
            "x[1:2, ::3]",
            "{**a, 'b': c}",
        ] {
            assert_eq!(texts(src, src), [src], "{src}");
        }
    }

    /// Deeply nested input must not abort the run. ruff's parser and the
    /// search both recurse, so this runs on a thread with rwr's worker stack.
    #[test]
    fn deep_nesting_does_not_abort() {
        let depth = 10_000;
        let src = format!("{}x{}\n", "(".repeat(depth), ")".repeat(depth))
            + &format!("{}1{}\n", "[".repeat(depth), "]".repeat(depth));
        let p = Pattern::prepare("[$X]").expect("valid");
        let result = std::thread::Builder::new()
            .stack_size(crate::STACK)
            .spawn(move || find(&p, src.as_bytes()).map(|v| v.len()))
            .expect("spawns")
            .join()
            .expect("does not panic");
        assert!(matches!(result, Ok(_) | Err(Unparsed)));
    }
}
