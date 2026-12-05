//! A Python rule set applied to one source: the counterpart of
//! `engine::Engine` (D132).
//!
//! A deliberate copy, not a shared abstraction. It reports into the same
//! `ScanOutcome`/`Scanned` the Ruby engine fills, so every way Python work is
//! declined lands in the fields the report already prints: refusals, deferred
//! (contained) matches, rejections, the scope's widening, unparseable files.
//! `check`, `rewrite` and `rwr test` all run through `Engine::scan`, so a
//! fixture exercises the code that ships.

use super::matcher::{self, Check, Hit};
use super::pattern::{Arity, Pattern};
use super::rewrite::{self, Template};
use crate::engine::{Finding, Only, Rejection, Rewrite, ScanOutcome, Scanned, Widened};
use crate::rule;
use crate::source;
use crate::suppress;
use ruff_python_ast::Expr;
use ruff_python_ast::comparable::ComparableExpr;
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr};
use ruff_text_size::Ranged;

/// One rule, prepared.
struct Compiled {
    pattern: Pattern,
    template: Option<Template>,
    /// `where:` predicates, per binding slot.
    checks: Vec<Option<Check>>,
}

/// A prepared Python rule set. Everything checkable before a source is read
/// is checked in [`Engine::new`].
pub(crate) struct Engine {
    rules: Vec<rule::Rule>,
    compiled: Vec<Compiled>,
}

/// Whether some occurrence of `name` in the pattern stands as an expression,
/// rather than only as an attribute's name.
fn binds_a_node(pattern: &Pattern, name: &str) -> bool {
    struct Finder<'a> {
        pattern: &'a Pattern,
        name: &'a str,
        found: bool,
    }
    impl<'e> SourceOrderVisitor<'e> for Finder<'_> {
        fn visit_expr(&mut self, expr: &'e Expr) {
            if let Some(v) = self.pattern.var_at(expr)
                && v.arity == Arity::One
                && v.name.as_deref() == Some(self.name)
            {
                self.found = true;
            }
            walk_expr(self, expr);
        }
    }
    let mut f = Finder {
        pattern,
        name,
        found: false,
    };
    f.visit_expr(pattern.root());
    f.found
}

/// One Python literal, as `value:` lists them.
fn literal(text: &str) -> Option<Expr> {
    let e = *ruff_python_parser::parse_expression(text)
        .ok()?
        .into_syntax()
        .body;
    let is_literal = |e: &Expr| {
        matches!(
            e,
            Expr::StringLiteral(_)
                | Expr::BytesLiteral(_)
                | Expr::NumberLiteral(_)
                | Expr::BooleanLiteral(_)
                | Expr::NoneLiteral(_)
        )
    };
    let ok = match &e {
        Expr::UnaryOp(u) => {
            matches!(
                u.op,
                ruff_python_ast::UnaryOp::USub | ruff_python_ast::UnaryOp::UAdd
            ) && matches!(*u.operand, Expr::NumberLiteral(_))
        }
        e => is_literal(e),
    };
    ok.then_some(e)
}

/// The literals a `value:` list names, or why it cannot mean "one of these".
fn values(
    key: &str,
    c: &rule::Constraint,
    values: &[String],
    pattern: &Pattern,
) -> Result<Vec<Expr>, String> {
    if c.name.is_some() || c.name_not.is_some() {
        return Err("stands alone: the listed literals already say what this capture is".into());
    }
    if values.is_empty() {
        return Err("is empty, so the rule could never match".into());
    }
    let name = key.trim_start_matches('$');
    if pattern
        .vars()
        .iter()
        .any(|v| v.name.as_deref() == Some(name) && v.arity != Arity::One)
    {
        return Err(format!("needs one node, and {key} binds a run of them"));
    }
    if !binds_a_node(pattern, name) {
        return Err(format!(
            "needs a value position, and {key} only ever binds an attribute's name"
        ));
    }
    let mut out: Vec<Expr> = Vec::with_capacity(values.len());
    for (i, text) in values.iter().enumerate() {
        let Some(e) = literal(text) else {
            return Err(format!(
                "entry `{text}` is not one Python literal (a number, string, bytes, True, False \
                 or None)"
            ));
        };
        if let Some(j) = out
            .iter()
            .position(|o| ComparableExpr::from(o) == ComparableExpr::from(&e))
        {
            return Err(format!(
                "lists `{}` and `{text}`, which are the same Python value",
                values[j]
            ));
        }
        debug_assert_eq!(out.len(), i);
        out.push(e);
    }
    Ok(out)
}

fn compile(rule: &rule::Rule) -> Result<Compiled, String> {
    let label = rule.id.as_deref().unwrap_or("rule");
    let complain = |what: String| format!("{label} is not a rule: {what}");
    if let Some(key) = rule.ruby_only_key() {
        return Err(complain(format!(
            "`{key}` is not available for a `lang: python` rule"
        )));
    }
    let pattern = Pattern::prepare(&rule.pattern).map_err(|e| complain(e.to_string()))?;
    let mut checks: Vec<Option<Check>> = (0..pattern.slots()).map(|_| None).collect();
    for (key, c) in &rule.constraints {
        let Some(slot) = pattern.slot(key.trim_start_matches('$')) else {
            return Err(complain(format!(
                "`where:` constrains {key}, which `match:` never captures"
            )));
        };
        if c.name.is_some() && c.name_not.is_some() {
            return Err(complain(format!(
                "{key} has both `name:` and `name_not:` -- an allowlist already says which"
            )));
        }
        let value = c
            .value
            .as_deref()
            .map(|v| values(key, c, v, &pattern))
            .transpose()
            .map_err(|why| complain(format!("{key} `value:` {why}")))?;
        checks[slot] = Some(Check {
            name: c.name.clone(),
            name_not: c.name_not.clone(),
            value,
        });
    }
    let template = rule
        .rewrite
        .as_deref()
        .map(|t| Template::prepare(t, &pattern))
        .transpose()
        .map_err(complain)?;
    Ok(Compiled {
        pattern,
        template,
        checks,
    })
}

/// Each run of whole lines the edits touch, and what those lines become --
/// the same shape the Ruby planner reports, one entry per suggestion.
fn line_sites(src: &str, edits: &[rewrite::Edit]) -> Vec<(usize, usize, String)> {
    let mut spans: Vec<(usize, usize, Vec<&rewrite::Edit>)> = Vec::new();
    for edit in edits {
        let from = src[..edit.start].rfind('\n').map_or(0, |n| n + 1);
        let to = src[edit.end..]
            .find('\n')
            .map_or(src.len(), |n| edit.end + n);
        match spans.last_mut() {
            Some(last) if from <= last.1 => {
                last.1 = last.1.max(to);
                last.2.push(edit);
            }
            _ => spans.push((from, to, vec![edit])),
        }
    }
    spans
        .into_iter()
        .map(|(from, to, mine)| {
            let mut text = src[from..to].to_string();
            for edit in mine.iter().rev() {
                text.replace_range(edit.start - from..edit.end - from, &edit.text);
            }
            (from, to, text)
        })
        .collect()
}

impl Engine {
    pub(crate) fn new(rules: Vec<rule::Rule>) -> Result<Engine, String> {
        let compiled = rules.iter().map(compile).collect::<Result<_, _>>()?;
        Ok(Engine { rules, compiled })
    }

    pub(crate) fn rules(&self) -> &[rule::Rule] {
        &self.rules
    }

    /// Apply the rule set to one source, rule by rule, each seeing the last
    /// one's output. `label` is what the report calls the source.
    pub(crate) fn scan(
        &self,
        label: &str,
        bytes: &[u8],
        only: Option<Only<'_>>,
        explain: bool,
    ) -> ScanOutcome {
        let Ok(text) = std::str::from_utf8(bytes) else {
            return ScanOutcome::Unparseable;
        };
        let mut current = text.to_string();
        let Ok(mut parsed) = ruff_python_parser::parse_module(&current) else {
            return ScanOutcome::Unparseable;
        };
        let mut total = 0usize;
        let mut deferred = 0usize;
        let mut by_rule = vec![0usize; self.rules.len()];
        let mut flagged: Vec<Finding> = Vec::new();
        let mut rewrites: Vec<Rewrite> = Vec::new();
        let mut rejections: Vec<Rejection> = Vec::new();
        let mut widened: Vec<Widened> = Vec::new();
        let mut suppressed: Vec<suppress::Suppressed> = Vec::new();
        // Keyed by document order, which survives the rewrites of a run where
        // a line number does not.
        let mut used: std::collections::HashSet<(usize, String)> = std::collections::HashSet::new();
        let read_directives = |parsed: &ruff_python_parser::Parsed<_>, text: &str| {
            let (here, bad) = super::directives::directives(parsed, text.as_bytes());
            let malformed: Vec<suppress::Malformed> = bad
                .into_iter()
                .map(|(line, why)| suppress::Malformed {
                    file: label.to_string(),
                    line,
                    why,
                })
                .collect();
            (here, malformed)
        };
        let (mut directives, mut malformed) = read_directives(&parsed, &current);

        for (index, (rule, c)) in self.rules.iter().zip(&self.compiled).enumerate() {
            let step: Result<Option<rewrite::Planned>, rewrite::Refusal> = {
                let src = current.as_str();
                let (hits, declined) =
                    matcher::hits(&c.pattern, parsed.syntax(), &c.checks, explain);
                for r in declined {
                    let (line, col) = source::line_col(src.as_bytes(), r.range.start().to_usize());
                    rejections.push(Rejection {
                        file: label.to_string(),
                        line,
                        col,
                        rule: rule.id.clone(),
                        capture: c
                            .pattern
                            .vars()
                            .iter()
                            .find(|v| v.slot == Some(r.slot))
                            .and_then(|v| v.name.as_ref())
                            .map(|n| format!("${n}")),
                        constraint: r.why.constraint,
                        detail: r.why.detail,
                        bound: r.bound.map(|b| src[b].to_string()),
                    });
                }

                // The scope, then the directives, in `Engine::scan`'s order: a
                // site the run was never going to report cannot be accepted,
                // yet its directive is not stale either.
                let id = rule.id.as_deref();
                let mut kept: Vec<Hit<'_>> = Vec::with_capacity(hits.len());
                for hit in hits {
                    let range = hit.node.range();
                    let start = range.start().to_usize();
                    let covering = suppress::covering(&directives, id, start);
                    if let Some(d) = covering {
                        used.insert((d.index, id.unwrap_or_default().to_string()));
                    }
                    if let Some(o) = only {
                        let (first, _) = source::line_col(src.as_bytes(), start);
                        let (last, _) = source::line_col(src.as_bytes(), range.end().to_usize());
                        if !o.changed.touches(o.absolute, first, last) {
                            continue;
                        }
                    }
                    if covering.is_some() {
                        let (line, _) = source::line_col(src.as_bytes(), start);
                        suppressed.push(suppress::Suppressed {
                            file: label.to_string(),
                            line,
                            rule: rule.id.clone(),
                            source: "directive",
                        });
                        continue;
                    }
                    if let Some(o) = only {
                        let (first, _) = source::line_col(src.as_bytes(), start);
                        let (last, _) = source::line_col(src.as_bytes(), range.end().to_usize());
                        // Every site re-renders whole, so its write reaches
                        // every line it spans.
                        if c.template.is_some() && !o.changed.holds(o.absolute, first, last) {
                            widened.push(Widened {
                                file: label.to_string(),
                                line: first,
                                last,
                            });
                        }
                    }
                    kept.push(hit);
                }

                match &c.template {
                    None => {
                        for hit in &kept {
                            let (start, end) =
                                (hit.node.start().to_usize(), hit.node.end().to_usize());
                            let (line, col) = source::line_col(src.as_bytes(), start);
                            flagged.push(Finding {
                                file: label.to_string(),
                                line,
                                col,
                                byte_start: start,
                                byte_end: end,
                                rule: rule.id.clone().unwrap_or_default(),
                                note: rule.description.clone().unwrap_or_default(),
                                text: source::span_text(src.as_bytes(), start, end),
                                via: None,
                                lang: "python",
                            });
                        }
                        Ok(None)
                    }
                    Some(template) => rewrite::plan(src, &parsed, &kept, &c.pattern, template),
                }
            };

            let planned = match step {
                Err(refusal) => return ScanOutcome::Refused(refusal.to_string()),
                Ok(None) => continue,
                Ok(Some(planned)) => planned,
            };
            deferred += planned.dropped;
            if planned.edits.is_empty() {
                continue;
            }
            for (start, end, replacement) in line_sites(&current, &planned.edits) {
                let (line, col) = source::line_col(current.as_bytes(), start);
                let (end_line, _) = source::line_col(current.as_bytes(), end);
                rewrites.push(Rewrite {
                    file: label.to_string(),
                    line,
                    col,
                    end_line,
                    rule: rule.id.clone(),
                    note: rule.description.clone(),
                    replacement,
                });
            }
            total += planned.edits.len();
            by_rule[index] += planned.edits.len();
            current = planned.text;
            parsed = match ruff_python_parser::parse_module(&current) {
                Ok(p) => p,
                // `plan` verified this exact text; failing here is a bug.
                Err(e) => {
                    return ScanOutcome::Refused(format!(
                        "the rewritten source did not reparse: {}",
                        e.error
                    ));
                }
            };
            (directives, malformed) = read_directives(&parsed, &current);
        }

        // A directive that accepted nothing is stale -- only for rules this
        // run evaluated; an id this run does not know is reported apart.
        let mine: Vec<&str> = self.rules.iter().filter_map(|r| r.id.as_deref()).collect();
        let stale: Vec<suppress::Stale> = directives
            .iter()
            .flat_map(|d| {
                d.rules
                    .iter()
                    .filter(|r| mine.contains(&r.as_str()))
                    .filter(|r| !used.contains(&(d.index, (*r).clone())))
                    .map(|r| suppress::Stale {
                        file: label.to_string(),
                        line: d.line,
                        rule: r.clone(),
                        source: "directive",
                    })
            })
            .collect();
        let unknown = suppress::unrecognised(&directives, &mine, label);

        if total == 0
            && flagged.is_empty()
            && rejections.is_empty()
            && deferred == 0
            && suppressed.is_empty()
            && stale.is_empty()
            && unknown.is_empty()
            && malformed.is_empty()
        {
            return ScanOutcome::Quiet;
        }
        ScanOutcome::Scanned(Box::new(Scanned {
            sites: total,
            rewrites,
            rejections,
            suppressed,
            stale,
            unknown,
            malformed,
            flagged,
            by_rule,
            rewritten: (total > 0).then_some(current),
            deferred,
            widened,
            ..Scanned::default()
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine(yaml: &str) -> Result<Engine, String> {
        let rule: rule::Rule = serde_yaml::from_str(yaml).expect("yaml");
        Engine::new(vec![rule])
    }

    fn rewritten(e: &Engine, src: &str) -> Option<String> {
        match e.scan("t.py", src.as_bytes(), None, false) {
            ScanOutcome::Scanned(s) => s.rewritten,
            _ => None,
        }
    }

    #[test]
    fn where_predicates_narrow() {
        let e = engine(
            "lang: python\nmatch: $X.$M()\nrewrite: $X.$M(True)\nwhere:\n  $M: { name: [save, delete] }\n",
        )
        .expect("compiles");
        assert_eq!(
            rewritten(&e, "a.save()\na.load()\n").as_deref(),
            Some("a.save(True)\na.load()\n")
        );
        let e = engine(
            "lang: python\nmatch: f($X)\nrewrite: g($X)\nwhere:\n  $X: { value: ['\"a\"', '-1', None] }\n",
        )
        .expect("compiles");
        assert_eq!(
            rewritten(&e, "f('a')\nf(-1)\nf(None)\nf(1)\n").as_deref(),
            Some("g('a')\ng(-1)\ng(None)\nf(1)\n")
        );
    }

    #[test]
    fn rules_that_cannot_mean_what_they_say_are_refused() {
        let cases = [
            (
                "match: f($X)\nwhere:\n  $Y: { name: [a] }\n",
                "never captures",
            ),
            (
                "match: f($X)\nwhere:\n  $X: { name: [a], name_not: [b] }\n",
                "both",
            ),
            ("match: f($X)\nwhere:\n  $X: { value: [] }\n", "empty"),
            (
                "match: f($X)\nwhere:\n  $X: { value: [a] }\n",
                "not one Python literal",
            ),
            (
                "match: f($X)\nwhere:\n  $X: { value: ['1', '0x1'] }\n",
                "same Python value",
            ),
            ("match: f(*$X)\nwhere:\n  $X: { value: ['1'] }\n", "run"),
            (
                "match: $O.$M\nwhere:\n  $M: { value: ['1'] }\n",
                "attribute's name",
            ),
            ("match: f($X)\nrewrite: g(_)\n", "`_`"),
        ];
        for (yaml, needle) in cases {
            let e = engine(&format!("lang: python\n{yaml}"))
                .err()
                .unwrap_or_else(|| panic!("{yaml} should be refused"));
            assert!(e.contains(needle), "{yaml}: {e}");
        }
    }

    /// A rule whose template is its pattern changes no byte of any file.
    #[test]
    fn identity_rule_is_quiet() {
        let e =
            engine("lang: python\nmatch: f(a=$A, *$R)\nrewrite: f(a=$A, *$R)\n").expect("compiles");
        for src in ["f(b=2, a=1)\n", "f( a = 1 )\n", "f(x, a=1)\n"] {
            assert!(matches!(
                e.scan("t.py", src.as_bytes(), None, false),
                ScanOutcome::Quiet
            ));
        }
    }

    #[test]
    fn deep_nesting_does_not_abort() {
        let e = engine("lang: python\nmatch: '[$X]'\nrewrite: '($X,)'\n").expect("compiles");
        let depth = 10_000;
        let src = format!("{}1{}\n", "[".repeat(depth), "]".repeat(depth));
        let done = std::thread::Builder::new()
            .stack_size(crate::python::STACK)
            .spawn(move || drop(e.scan("t.py", src.as_bytes(), None, false)))
            .expect("spawns")
            .join();
        assert!(done.is_ok());
    }
}
