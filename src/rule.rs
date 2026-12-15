//! Loading a rule: either a YAML file or a bare pattern plus `-r`.
//!
//! The one-liner form reaches sequences but not `where:` constraints, which is
//! the intended progressive disclosure (D30): simple cases stay terse, and a
//! rule file arrives exactly when precision is needed.

use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

/// The language a rule is written in, and so the files it runs on (D132).
///
/// Many Ruby patterns also parse as Python with another meaning, so a rule
/// never crosses: a Ruby rule never touches a `.py` file, nor a Python rule an
/// `.rb` one.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Lang {
    #[default]
    Ruby,
    Python,
}

impl Lang {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Lang::Ruby => "ruby",
            Lang::Python => "python",
        }
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Rule {
    /// What to call this rule when reporting which one fired.
    ///
    /// Absent for the inline `-r` form, which has no name to report. A rule
    /// loaded from a pack takes its path within the pack when it declares
    /// nothing, so `rules/performance/detect.yml` reports as
    /// `performance/detect`.
    #[serde(default)]
    pub id: Option<String>,
    /// One line on what the rule does, for humans reading the pack.
    #[serde(default)]
    #[allow(dead_code)]
    pub description: Option<String>,
    /// The structural pattern, in Ruby with `$METAVAR` placeholders.
    #[serde(rename = "match")]
    pub pattern: String,
    /// The replacement template. Absent for a find-only rule.
    #[serde(default)]
    pub rewrite: Option<String>,
    /// Which language `match:` and `rewrite:` are written in. Ruby when absent,
    /// so every rule written before Python existed keeps its meaning.
    #[serde(default)]
    pub lang: Lang,
    /// Constraints source syntax cannot express, keyed by metavariable.
    #[serde(default, rename = "where")]
    pub constraints: HashMap<String, Constraint>,
    /// Constraints on the match as a whole.
    #[serde(default)]
    pub scope: Scope,

    /// The lowest Ruby version this rule's *output* parses on.
    ///
    /// `{foo:}` is a syntax error before 3.1 and `filter_map` does not exist
    /// before 2.7, and rwr's own `verify` cannot catch either -- Prism parses
    /// modern Ruby, so the output is valid there. The check has to come from the
    /// codebase's declared version instead (Q6).
    #[serde(default)]
    pub ruby: Option<String>,

    /// Why this rule can change behaviour, when it can.
    ///
    /// Present means unsafe, and the value is the reason -- there is no boolean
    /// to set without saying what for. Ruby is dynamically typed, so most
    /// interesting rewrites have an input that breaks them: `inject(:+)` returns
    /// nil on an empty collection where `sum` returns 0, and `select` on an
    /// ActiveRecord relation names columns rather than filtering rows.
    ///
    /// RuboCop carries the same information as `SafeAutoCorrect: false`, in a
    /// config file nobody reads at the moment of the edit. Here it is a
    /// sentence, printed when the rule fires.
    #[serde(default, rename = "unsafe")]
    pub unsafe_because: Option<String>,

    /// What makes a finding of this rule real, when a match is worth a look
    /// rather than wrong on sight.
    ///
    /// Present means review, and the value is the reason, as with `unsafe:`. A
    /// review finding is reported with its reason and does not fail `check`: a
    /// lint that admits what it cannot know gets read, and one that gates on a
    /// guess gets turned off. Only on a rule that proposes no edit -- a review
    /// is a question, and a rewrite would be its answer.
    #[serde(default)]
    pub review: Option<String>,

    /// Fixtures pinning what this rule does, run by `rwr test`.
    ///
    /// Not an option (D57): a fixture parameterizes nothing and cannot change
    /// what the rule does to any file. It is a falsifiable claim *about* the
    /// declared behaviour, living beside the declaration for the same reason
    /// `unsafe:`'s reason does -- the information is worthless anywhere else.
    #[serde(default)]
    pub tests: Vec<Case>,

    /// The opt-in family this rule came from, when it was reached through
    /// `all`, which names such a family rather than running it. Set by
    /// resolution, never by a rule file.
    #[serde(skip)]
    pub opt_in: Option<String>,
}

/// One fixture: a snippet, and what the rule set should do to it.
///
/// A case that asserts nothing is refused at load rather than passing vacuously,
/// which is the failure a fixture suite exists to prevent.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Case {
    /// The snippet, evaluated as a whole Ruby file.
    ///
    /// A snippet *is* a file: a rule constrained by `scope: inside:` or a
    /// `type:` receiver writes the class or the assignment it needs into its own
    /// input, rather than being handed a synthetic wrapper nobody asked for.
    pub input: String,
    /// The expected source afterwards, compared byte for byte.
    ///
    /// No normalization, the trailing newline included: this is the
    /// identity-rewrite philosophy applied to fixtures, and a forgiving
    /// comparison would hide what the tool actually writes.
    #[serde(default)]
    pub output: Option<String>,
    /// The snippet must come back byte-identical.
    #[serde(default)]
    pub unchanged: Option<bool>,
    /// How many findings a rule proposing no edit should report.
    #[serde(default)]
    pub finds: Option<usize>,
    /// How many occurrences the rule should be unable to account for.
    ///
    /// A rename's report is the product, not a diagnostic -- and a fixture could
    /// pin what the rule *rewrote* while saying nothing about what it *reported*,
    /// which is the half that decides whether the change is safe to ship. Only
    /// meaningful for a rule set that moves a name; asserting it on one that
    /// does not is refused, the same way `finds:` is on a rewriting set.
    #[serde(default)]
    pub residue: Option<usize>,
}

impl Case {
    /// What this case claims, or why it claims nothing.
    ///
    /// `rewrites` and `reports` describe the rule *set*, since a case runs the
    /// whole document (D54 makes the file the unit of identity, and a
    /// `method:`/`rename:` pair expands to several rules that only mean
    /// anything together).
    fn check(&self, rewrites: bool, reports: bool) -> Result<(), String> {
        if self.output.is_some() && self.unchanged.is_some() {
            return Err("a case cannot claim both `output:` and `unchanged:`".into());
        }
        if self.unchanged == Some(false) {
            return Err("`unchanged: false` asserts nothing -- say what the output is".into());
        }
        if self.output.is_none()
            && self.unchanged.is_none()
            && self.finds.is_none()
            && self.residue.is_none()
        {
            return Err(
                "this case asserts nothing -- add `output:`, `unchanged: true`, `finds:` or \
                 `residue:`"
                    .into(),
            );
        }
        if self.finds.is_some() && !reports {
            return Err("`finds:` needs a rule that proposes no edit; this set rewrites".into());
        }
        if (self.output.is_some() || self.unchanged.is_some()) && !rewrites {
            return Err(
                "`output:`/`unchanged:` need a rule with `rewrite:`; this set only reports".into(),
            );
        }
        Ok(())
    }
}

/// Every fixture in a rule set, checked against what the set can actually do.
///
/// Returns the cases in document order. An empty result means the set declares
/// no fixtures at all, which `rwr test` reports rather than calling a green
/// nothing.
pub(crate) fn cases(rules: &[Rule]) -> Result<Vec<Case>, String> {
    let rewrites = rules.iter().any(|r| r.rewrite.is_some());
    let reports = rules.iter().any(|r| r.rewrite.is_none());
    let mut found = Vec::new();
    for case in rules.iter().flat_map(|r| &r.tests) {
        case.check(rewrites, reports)?;
        found.push(case.clone());
    }
    Ok(found)
}

/// What a capture must satisfy beyond matching structurally.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Constraint {
    /// The capture must be one of these identifiers.
    ///
    /// Ranked first in the backlog because it unblocks `Performance/Detect` and
    /// `Performance/Count` at once: `select` and `find_all` are synonyms and a
    /// rule has to match both. ast-grep needs a separate pass per name.
    #[serde(default)]
    pub name: Option<Vec<String>>,

    /// The capture must be none of these identifiers.
    ///
    /// A predicate, not an option (D57): it narrows what the pattern *means*,
    /// in the rule file, indistinguishable in kind from `name:`. The ignore-list
    /// alternative -- a flag or a sidecar naming exceptions -- would configure a
    /// rule from outside it, which is the thing D57 refuses.
    ///
    /// Asymmetric with `name:` on purpose: `name:` needs an identifier and fails
    /// without one, while this *passes* when the capture has none. Nothing that
    /// is not an identifier can be one of the excluded ones, and a constraint
    /// that widened on missing data would be a guess.
    #[serde(default)]
    pub name_not: Option<Vec<String>>,

    /// The capture's receiver must resolve to this class.
    ///
    /// The narrowing no other Ruby structural tool offers: `node_pattern` has
    /// no notion of a receiver, ast-grep's FAQ disclaims type analysis, and Ruby
    /// LSP matches methods by bare name. Resolution is conservative -- a
    /// receiver rwr cannot resolve does **not** match, so a `type:` constraint
    /// can only ever narrow. Missed sites surface as residue rather than being
    /// silently rewritten.
    #[serde(default, rename = "type")]
    pub receiver_type: Option<String>,

    /// The capture's receiver must resolve, and to none of these classes.
    ///
    /// **Not the mirror of `name_not:`, on purpose.** `name_not:` passes when
    /// the capture has no identifier, because nothing that is not an identifier
    /// can be one of the excluded ones. A type exclusion cannot pass on missing
    /// data the same way: `type:` under-matches when it cannot resolve, which is
    /// the safe direction, and a negation that inherited that would *widen* --
    /// every unresolved receiver would sail through an exclusion meant to hold
    /// it back. So this requires resolution and then excludes, and narrowing
    /// still only ever narrows.
    ///
    /// Descent is always honoured, with no flag to set: "not an
    /// `ActiveRecord::Base`" plainly means not an `Account` either, and there is
    /// no reading of an exclusion where admitting the subclass is what the
    /// author wanted.
    ///
    /// The case that motivated it is a nilable boolean, where a rewrite has to
    /// know what it is *not* looking at:
    ///
    /// ```yaml
    /// where:
    ///   $X: { type_not: [TrueClass, FalseClass, Boolean] }
    /// ```
    ///
    /// `Boolean` is in that list because `T::Boolean` is a constant path and
    /// resolves by its last segment, so a Sorbet signature returning one arrives
    /// under that name rather than as the two classes it aliases.
    #[serde(default)]
    pub type_not: Option<Vec<String>>,

    /// Whether `type:` means an instance or the class object.
    ///
    /// `Account.display_name` and `account.display_name` are different methods,
    /// so a rule has to say which. Defaults to `instance`, matching Ruby's own
    /// `Account#display_name` notation and the commoner case.
    #[serde(default)]
    pub kind: Option<Kind>,

    /// Admit receivers whose class descends from `type:` (D51).
    ///
    /// Off by default, because narrowing must only ever narrow. On for a
    /// rename, where a subclass call site left behind is a `NoMethodError`.
    #[serde(default)]
    pub subclasses: Option<bool>,

    /// The receiver's class must get a writer for this name from an
    /// `attr_accessor` / `attr_writer`.
    ///
    /// Set only by the designator expansion, and only on the `$R.name = $V`
    /// rule, which is why it is not readable from YAML. It answers the one
    /// question `expand()` cannot: that runs before a single source is parsed,
    /// and whether `name=` comes from a macro or from a hand-written `def` is the
    /// whole of the difference between a writer call site a rename must carry and
    /// one it must leave alone.
    #[serde(skip)]
    pub macro_writer: Option<String>,

    /// The capture is an `attr_*` macro this rename moves from `name` to `new`.
    /// Set only by the designator expansion, on the macro rules.
    #[serde(skip)]
    pub renames_attr: Option<Backing>,

    /// The capture must be this kind of node.
    ///
    /// The predicate a *literal* rule needs. Sorting array elements is only
    /// wanted where order is presentation rather than meaning, which in practice
    /// means a constant; `gsub` -> `tr` is only valid for string literals. Both
    /// are shape questions the pattern language cannot ask, because the same
    /// syntax position accepts several node kinds.
    #[serde(default)]
    pub is: Option<NodeKind>,

    /// The capture's literal content must be exactly this many characters.
    ///
    /// `tr` maps character by character, so `gsub("ab", "cd")` is not `tr` -- the
    /// rewrite is valid only when both arguments are one character long.
    #[serde(default)]
    pub length: Option<usize>,

    /// The capture must be one of these literals, each written as Ruby (D131).
    ///
    /// Compared the way `match:` compares a literal written in the capture's
    /// place, so `value: [A, B]` means exactly the two rules with `A` and `B`
    /// spelled out. YAML removes its own quotes first: the Ruby string `"200"`
    /// is `'"200"'`, and a bare `"200"` is the integer.
    #[serde(default)]
    pub value: Option<Vec<String>>,

    /// The capture must be a string literal without interpolation whose value
    /// starts with one of these.
    ///
    /// The value is what the program sees: escapes decoded, `"a" "b"` joined.
    /// A string that needs evaluating -- interpolation, an f-string -- does not
    /// match: a narrowing predicate that cannot tell narrows.
    #[serde(default)]
    pub prefix: Option<Vec<String>>,

    /// The capture's subtree must contain a match of this pattern.
    ///
    /// A pattern matches a *shape*, and until now there was no way to say "and
    /// somewhere inside it, this". Metavariables shared with the outer pattern
    /// must bind to the same thing, which is what lets a block's body be tied
    /// to the block's own parameter:
    ///
    /// ```yaml
    /// match: $R.each { |$X| $B }
    /// where:
    ///   $B: { contains: $X.$INNER }
    /// ```
    ///
    /// The inline `{ ... }` is YAML's *flow mapping*, and it reads better than
    /// three indented lines. It has one trap: inside it, `,` `{` `}` `[` and
    /// `]` are structural, so a pattern containing any of them is silently
    /// truncated. Quote such a pattern, or write the constraint in block
    /// style. rwr refuses loudly when this happens rather than running a rule
    /// that quietly matches nothing.
    #[serde(default)]
    pub contains: Option<String>,

    /// This capture must name the same identifier as another.
    ///
    /// `{foo: foo}` -> `{foo:}` needs a symbol key compared against a
    /// local-variable or method-call value: the same *name*, but different node
    /// kinds, so D16's AST equality does not apply.
    #[serde(default)]
    pub same_name_as: Option<String>,
}

/// A node kind a capture may be constrained to.
///
/// Deliberately a closed set: an unknown value is a rule bug and must be a
/// diagnostic rather than a constraint that quietly never matches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum NodeKind {
    /// `FOO`, `Foo::Bar` -- a constant read or its enclosing path.
    Constant,
    /// `:foo`
    Symbol,
    /// `"foo"`, `'foo'` -- a plain literal, not an interpolated one.
    String,
    /// `1`, `0xff`
    Integer,
    /// `[1, 2]`
    Array,
    /// `{a: 1}`
    Hash,
}

impl NodeKind {
    /// The spellings `is:` accepts, for telling a rule author that the value
    /// they gave `type:` belongs to the other predicate.
    fn names() -> [&'static str; 6] {
        ["constant", "symbol", "string", "integer", "array", "hash"]
    }
}

/// Which of a class's two method tables a constraint means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    /// `Account#display_name`
    Instance,
    /// `Account.display_name`
    Class,
}

impl Constraint {
    /// Whether this constraint wants an instance receiver.
    pub(crate) fn wants_instance(&self) -> bool {
        !matches!(self.kind, Some(Kind::Class))
    }

    /// Whether this constraint resolves a receiver, and so needs the signature
    /// index and the hierarchy to have been built.
    ///
    /// Both are built lazily, and a predicate left out of this answer does not
    /// fail loudly -- it resolves nothing, declines every candidate, and reports
    /// "receiver did not resolve" about a receiver that would have resolved
    /// perfectly well had the index been built. `type_not:` shipped that way for
    /// the length of one test run.
    pub(crate) fn narrows_by_receiver(&self) -> bool {
        self.receiver_type.is_some() || self.type_not.is_some()
    }

    /// Why a `value:` list cannot mean "one of these literals here", if it
    /// cannot.
    fn check_values(
        &self,
        key: &str,
        values: &[String],
        prepared: &crate::pattern::prepare::Prepared,
    ) -> Result<(), String> {
        use crate::pattern::matcher;
        // Every other predicate asks something a listed literal already answers.
        let others = self.name.is_some()
            || self.name_not.is_some()
            || self.receiver_type.is_some()
            || self.type_not.is_some()
            || self.kind.is_some()
            || self.subclasses.is_some()
            || self.is.is_some()
            || self.length.is_some()
            || self.contains.is_some()
            || self.same_name_as.is_some()
            || self.prefix.is_some();
        if others {
            return Err(
                "stands alone: the listed literals already say what this capture is".into(),
            );
        }
        if values.is_empty() {
            return Err("is empty, so the rule could never match".into());
        }
        binds_one_value(key, prepared)?;
        for (i, value) in values.iter().enumerate() {
            if !matcher::is_literal_source(value) {
                return Err(format!(
                    "entry `{value}` is not one Ruby literal (integer, float, string, symbol, nil, true or false)"
                ));
            }
            if let Some(earlier) = values[..i].iter().find(|e| matcher::same_literal(e, value)) {
                // The likely cause: YAML ate the quotes meant for Ruby.
                let hint = if value.starts_with(['"', '\'']) {
                    String::new()
                } else {
                    format!(
                        ". YAML removes its own quotes, so the Ruby string is written '\"{value}\"'"
                    )
                };
                return Err(format!(
                    "lists `{earlier}` and `{value}`, which are the same Ruby value{hint}"
                ));
            }
        }
        Ok(())
    }

    /// Class names whose descendants this constraint needs to know about.
    ///
    /// `type_not:` consults descent too -- "not an `ActiveRecord::Base`" has to
    /// rule out `Account` -- so its classes are hierarchy roots exactly as
    /// `type:`'s one is.
    pub(crate) fn hierarchy_roots(&self) -> Vec<String> {
        let mut out: Vec<String> = self.receiver_type.iter().cloned().collect();
        out.extend(self.type_not.iter().flatten().cloned());
        out
    }
}

/// Why a `prefix:` list cannot mean "a string starting with one of these" on
/// this capture, if it cannot.
fn check_prefixes(
    key: &str,
    constraint: &Constraint,
    prefixes: &[String],
    prepared: &crate::pattern::prepare::Prepared,
) -> Result<(), String> {
    prefix_list(constraint, prefixes)?;
    binds_one_value(key, prepared)
}

/// Why a `prefix:` list cannot narrow a capture, in either language.
pub(crate) fn prefix_list(constraint: &Constraint, prefixes: &[String]) -> Result<(), String> {
    if prefixes.is_empty() {
        return Err("is empty, so the rule could never match".into());
    }
    if constraint.name.is_some() {
        return Err("cannot stand beside `name:`: a name is never a string literal".into());
    }
    if let Some(kind) = constraint.is.filter(|k| *k != NodeKind::String) {
        let kind = format!("{kind:?}").to_lowercase();
        return Err(format!(
            "cannot stand beside `is: {kind}`: that kind is never a string literal"
        ));
    }
    for (key, set) in [
        ("type", constraint.receiver_type.is_some()),
        ("type_not", constraint.type_not.is_some()),
    ] {
        if set {
            return Err(format!(
                "cannot stand beside `{key}:`: a string literal never resolves to a type"
            ));
        }
    }
    if prefixes.iter().any(String::is_empty) {
        return Err("lists the empty string, which every string starts with".into());
    }
    if let Some((_, p)) = prefixes
        .iter()
        .enumerate()
        .find(|(i, p)| prefixes[..*i].contains(p))
    {
        return Err(format!("lists `{p}` twice"));
    }
    Ok(())
}

/// Why `key` cannot hold one value -- a literal, as `value:` and `prefix:` ask.
fn binds_one_value(key: &str, prepared: &crate::pattern::prepare::Prepared) -> Result<(), String> {
    let short = key.trim_start_matches('$');
    let many = prepared.bindings.values().any(|b| {
        b.name.as_deref() == Some(short) && b.arity == crate::pattern::metavar::Arity::Many
    });
    if many {
        return Err(format!("needs one node, and *{key} binds a run of them"));
    }
    if !crate::pattern::matcher::binds_a_node(prepared, short) {
        return Err(format!(
            "needs a value position, and {key} only ever binds a name (a method, parameter or variable)"
        ));
    }
    Ok(())
}

/// Constraints on the match as a whole rather than on one capture.
#[derive(Debug, Default, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    /// The match must sit lexically inside this class or module.
    ///
    /// Ships in v1 (D19) because the corpus demanded it at entry one: the first
    /// realistic rename needs it to reach implicit-self call sites, which are
    /// 43.5% of all calls in rails.
    #[serde(default)]
    pub inside: Option<String>,

    /// Restrict to singleton context -- inside `def self.x` or `class << self`.
    ///
    /// Without this, a bare `display_name` inside a class-method body is
    /// indistinguishable from one inside an instance method, so a class-method
    /// rename could not reach its implicit-self calls.
    #[serde(default)]
    pub singleton: Option<bool>,

    /// Admit classes descending from `inside:` (D51), so a rename reaches an
    /// override's definition as well as the original's.
    #[serde(default)]
    pub subclasses: Option<bool>,

    /// `true`: nothing is called on the match -- no `.`, `&.` or `[` follows
    /// it. `false`: something is. Operators do not count, so Ruby and Python
    /// agree; parentheses are transparent.
    #[serde(default)]
    pub last_link: Option<bool>,

    /// The match is the instance variable an `attr_*` macro reads or writes,
    /// so it moves only where the rename moves such a macro (D149). Not a key
    /// a rule file can reach: the designator is the only thing that asks it.
    #[serde(skip)]
    pub backing: Option<Backing>,
}

/// The `attr_*` name whose instance variable a rename carries, and its new name.
#[derive(Debug, Clone)]
pub(crate) struct Backing {
    pub name: String,
    pub new: String,
}

#[derive(Debug)]
pub(crate) enum RuleError {
    Unreadable {
        path: String,
        message: String,
    },
    Malformed {
        path: String,
        message: String,
    },
    /// An inline rule that cannot run. It has no id, and its argument is the
    /// whole rule, so the reason stands alone.
    Inline {
        message: String,
    },
    /// A bare pattern was given with no replacement, for a command that needs one.
    NoTemplate,
    /// A directory was given as a rule pack but holds no rule files.
    EmptyPack {
        path: String,
    },
    /// Neither a path nor anything in the built-in pack.
    NoSuchRule {
        name: String,
        known: Vec<String>,
    },
    /// Ruby's method notation, naming a method rwr has no rule set for.
    ///
    /// Distinct from `NoSuchRule`, which used to swallow it and answer with a
    /// list of built-in rule ids -- a true statement about the wrong thing.
    Unsupported {
        method: String,
        name: String,
    },
}

/// A rule message as an inline rule's author reads it: they typed a pattern and
/// `-r`, not a file with `match:` and `rewrite:` keys.
pub(crate) fn inline_wording(message: &str) -> String {
    message
        .replace("`rewrite:`", "`-r`")
        .replace("`match:`", "the pattern")
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RuleError::Unreadable { path, message } => write!(f, "cannot read {path}: {message}"),
            RuleError::Malformed { path, message } => {
                write!(f, "{path} is not a rule: {message}")?;
                // A pattern cut in half by a YAML flow mapping arrives as an
                // extra key, and serde's report of it -- "unknown field `$B)`"
                // -- describes the symptom without naming the cause.
                if message.contains("unknown field") && message.contains('$') {
                    write!(
                        f,
                        "\n  A pattern inside `{{ ... }}` cannot hold a comma, brace or \
                         bracket: YAML claims those. Quote it, or use indented keys."
                    )?;
                }
                Ok(())
            }
            RuleError::Inline { message } => f.write_str(message),
            RuleError::EmptyPack { path } => {
                write!(f, "no .yml or .yaml rule files under {path}")
            }
            RuleError::NoSuchRule { name, known } => write!(
                f,
                "no such file, directory, or built-in rule: {name}\n  try one of: {}",
                known.join(", ")
            ),
            RuleError::NoTemplate => write!(
                f,
                "a replacement is required — pass -r/--replace, or give a rule file with a `rewrite:` key"
            ),
            RuleError::Unsupported { method, name } => {
                let named = if name.is_empty() {
                    "no method".to_string()
                } else {
                    format!("`{name}`")
                };
                write!(
                    f,
                    "`{method}` names {named}, which rwr cannot build a rename for\n  \
                     operator and writer methods (`==`, `<=>`, `[]`, `name=`) are not \
                     supported yet\n  \
                     refused rather than read as a pattern, which would silently answer a \
                     different question"
                )
            }
        }
    }
}

/// Every field above is spelled out and unknown ones are rejected, because the
/// alternative is silent and dangerous: `wher:` for `where:` produced a rule
/// that ran happily *without its constraint*, turning a narrowed rename into an
/// unnarrowed one. serde ignores unknown fields by default, which is the wrong
/// default for a file that decides what gets rewritten.
///
/// A rename written in Ruby's own method notation.
///
/// `Account#display_name` and `Account.display_name` are how Ruby developers
/// name methods, and they carry the instance-versus-class distinction that a
/// rename must respect. One line expands to the rule set a complete rename
/// needs -- the definition, the explicit-receiver calls, and the implicit-self
/// calls -- which is otherwise three hand-written rules.
#[derive(Debug, Deserialize)]
pub(crate) struct MethodRename {
    /// `Account#display_name`, `Account.display_name`, or a bare `display_name`.
    pub method: String,
    /// The new name, or absent to *report* the method's sites rather than
    /// change them.
    ///
    /// Absent, every rule in the expansion loses its template and becomes a
    /// finding. So "where is this method" and "rename this method" are answered
    /// from one list rather than two -- a second list would drift from this one,
    /// and a search that under-reports where the rename over-reaches is the
    /// worst version of that drift.
    #[serde(default)]
    pub rename: Option<String>,
}

/// A Ruby method name, optionally with a predicate or bang suffix.
fn is_method_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && s.trim_end_matches(['?', '!'])
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_')
        && s.matches(['?', '!']).count() <= 1
}

/// A class name as it may be written as a `def`'s singleton receiver.
///
/// Ruby's grammar takes a *variable reference* there, which a bare constant is
/// and a constant path is not: `def Foo::Bar.connection` is a syntax error and
/// `def (Foo::Bar).connection` is not.
fn singleton_receiver(class: &str) -> String {
    if class.contains("::") {
        format!("({class})")
    } else {
        class.to_string()
    }
}

/// `Foo`, or `Foo::Bar`.
fn is_class_path(s: &str) -> bool {
    !s.is_empty()
        && s.split("::").all(|seg| {
            seg.chars().next().is_some_and(|c| c.is_ascii_uppercase())
                && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

/// Ruby's operator methods: a closed set, listed rather than inferred.
///
/// "Not an identifier" would be the shorter rule and the wrong one -- it would
/// swallow `Account.new.display_name`, which is a pattern.
const OPERATOR_METHODS: &[&str] = &[
    "[]", "[]=", "==", "===", "!=", "<=>", "=~", "!~", "<", "<=", ">", ">=", "+", "-", "*", "/",
    "%", "**", "<<", ">>", "&", "|", "^", "~", "!", "+@", "-@",
];

/// A method name Ruby allows that rwr has no rule set for: an operator, or a
/// writer like `display_name=`.
fn is_unsupported_method_name(s: &str) -> bool {
    OPERATOR_METHODS.contains(&s) || s.strip_suffix('=').is_some_and(is_method_name)
}

/// How an argument reads when held against Ruby's method notation.
#[derive(Debug)]
pub(crate) enum Designator {
    /// Not the notation: a pattern, a path, or a rule id.
    NotOne,
    /// A method rwr can build the whole rule set for.
    Method(MethodRename),
    /// The notation, naming a method rwr cannot build a rule set for.
    ///
    /// Its own answer rather than `NotOne`, because the fallback is silent and
    /// wrong: read as a *pattern*, `Account#==` is the constant `Account`
    /// followed by a comment, so `find 'Account#=='` returned byte-identical
    /// JSON to `find 'Account'` at exit 0 -- 120 lines of unrelated constant
    /// mentions on a real repo (B1). Refusing costs a round trip; that answered
    /// a different question and looked clean doing it.
    Unsupported { name: String },
}

/// A method named in Ruby's own notation, given where a rule is expected.
///
/// The notation already means something exact in a rule file's `method:` key,
/// and a name that means one thing in a file and nothing on the command line is
/// a notation with a hole in it (D94). `rwr check 'Account#display_name'` used
/// to report "no such rule".
///
/// Deliberately narrow: only a bare `Konstant#name`, `Konstant.name` or
/// `#name`. Anything richer -- arguments, a chain, a metavariable -- is a
/// pattern and stays one. That matters most for `.`, which is valid Ruby: the
/// notation claims the two-part form and nothing else.
pub(crate) fn designator(arg: &str) -> Designator {
    let arg = arg.trim();
    let Some(cut) = arg.find(['#', '.']) else {
        return Designator::NotOne;
    };
    // The delimiter that actually split it, not merely one that appears
    // somewhere: `Account.foo#bar` is a real pattern with a trailing comment.
    let by_hash = arg.as_bytes()[cut] == b'#';
    let (class, name) = (&arg[..cut], &arg[cut + 1..]);
    // An empty class means "any class", which only `#` can spell: a leading
    // `.` is not notation anyone writes.
    if !(is_class_path(class) || (class.is_empty() && by_hash)) {
        return Designator::NotOne;
    }
    if is_method_name(name) {
        return Designator::Method(MethodRename {
            method: arg.to_string(),
            rename: None,
        });
    }
    // `#` opens a comment in Ruby, so `Konstant#<anything>` can never be a
    // useful pattern -- whatever follows, the notation is what was meant. After
    // a `.`, which is ordinary Ruby, only a spelling that is unmistakably a
    // method name counts, or `Account.new.display_name` would stop being a
    // pattern.
    if by_hash || is_unsupported_method_name(name) {
        return Designator::Unsupported {
            name: name.to_string(),
        };
    }
    Designator::NotOne
}

/// The designator's rule set, when rwr has one.
pub(crate) fn method_notation(arg: &str) -> Option<MethodRename> {
    match designator(arg) {
        Designator::Method(m) => Some(m),
        Designator::NotOne | Designator::Unsupported { .. } => None,
    }
}

/// Every operator assignment Ruby has, each a call to the reader and the writer.
const OPERATOR_ASSIGNMENTS: &[&str] = &[
    "+=", "-=", "*=", "/=", "%=", "**=", "<<=", ">>=", "&=", "|=", "^=", "||=", "&&=",
];

impl MethodRename {
    /// Refuse a designator, or a new name, that is not a Ruby method name.
    ///
    /// Without this a bad `rename:` was **silent**: the templates came out as
    /// `def (*$P); $B; end`, which matches nothing, so the run reported every
    /// site as residue and exited 0. A typo in a rename read as "clean, nothing
    /// to do" -- and the residue report only means anything as the account of a
    /// run that worked.
    pub(crate) fn validate(&self) -> Result<(), String> {
        let (class, name, _) = self.parts();
        if !is_method_name(name) {
            return Err(format!(
                "`{}` does not name a Ruby method -- expected `Klass#name`, `Klass.name`, \
                 or a bare `name`",
                self.method
            ));
        }
        if let Some(class) = class
            && !is_class_path(class)
        {
            return Err(format!(
                "`{class}` is not a class name, in `{}`",
                self.method
            ));
        }
        match self.rename.as_deref() {
            Some(new) if !is_method_name(new) => Err(format!(
                "`{new}` is not a Ruby method name, so there is nothing to rename `{}` to",
                self.method
            )),
            _ => Ok(()),
        }
    }

    /// The designator's parts, for saying out loud how it was read.
    pub(crate) fn parts_for_report(&self) -> (Option<String>, String, &'static str) {
        let (class, name, kind) = self.parts();
        let kind = match (class, kind) {
            // With no class there is nothing for `kind:` to compare against, so
            // the rules reach explicit calls of either kind. Saying "instance"
            // here would announce a narrowing that did not happen.
            (None, _) => "any",
            (_, Kind::Class) => "class",
            (_, Kind::Instance) => "instance",
        };
        (class.map(str::to_string), name.to_string(), kind)
    }

    /// Split `Account#foo` / `Account.foo` into its class, name, and kind.
    fn parts(&self) -> (Option<&str>, &str, Kind) {
        let (class, name, kind) = if let Some((c, n)) = self.method.split_once('#') {
            (c, n, Kind::Instance)
        } else if let Some((c, n)) = self.method.split_once('.') {
            (c, n, Kind::Class)
        } else {
            ("", self.method.as_str(), Kind::Instance)
        };
        // `#display_name` names an instance method of no particular class,
        // which is the read-only question "where is this method at all".
        ((!class.is_empty()).then_some(class), name, kind)
    }

    /// The rules this notation stands for.
    pub(crate) fn expand(&self) -> Vec<Rule> {
        let (class, name, kind) = self.parts();
        // With no rename, the templates are built and then dropped below. Built
        // from `name` so they stay well-formed either way -- a half-built
        // template is a splice waiting to happen.
        let new = self.rename.as_deref().unwrap_or(name);
        // A rename covers the hierarchy: reaching subclass call sites without
        // renaming an override's definition would ship a NoMethodError, and
        // renaming the definition without the call sites would too.
        let scope = || Scope {
            inside: class.map(str::to_string),
            singleton: None,
            subclasses: Some(true),
            backing: None,
            last_link: None,
        };
        let receiver = || {
            let mut c = HashMap::new();
            c.insert(
                "$R".to_string(),
                Constraint {
                    receiver_type: class.map(str::to_string),
                    kind: Some(kind),
                    subclasses: Some(true),
                    ..Default::default()
                },
            );
            c
        };

        // `(*$P)` rather than a bare `def name`: an override whose parameter
        // list has drifted from its parent's is the ordinary shape of legacy
        // inheritance, and a pattern with no parameter list matches only a
        // definition that has none. Leaving those to the residue report meant a
        // rename declined the one occurrence guaranteed to break.
        //
        // `class << self` puts an ordinary-looking `def` in singleton context,
        // so the definition rules have to say which context they mean. Left
        // unconstrained, a `#` rename rewrote a class method defined that way --
        // a wrong rewrite from a node identical to the one it was looking for --
        // and a `.` rename missed the same definition entirely.
        let in_singleton = |singleton: bool| Scope {
            inside: class.map(str::to_string),
            singleton: Some(singleton),
            subclasses: Some(true),
            backing: None,
            last_link: None,
        };
        let definitions = match kind {
            Kind::Instance => vec![Rule {
                pattern: format!("def {name}(*$P); $B; end"),
                rewrite: Some(format!("def {new}(*$P); $B; end")),
                scope: in_singleton(false),
                ..Default::default()
            }],
            Kind::Class => vec![
                Rule {
                    pattern: format!("def self.{name}(*$P); $B; end"),
                    rewrite: Some(format!("def self.{new}(*$P); $B; end")),
                    scope: scope(),
                    ..Default::default()
                },
                // The same method, spelled the other way.
                Rule {
                    pattern: format!("def {name}(*$P); $B; end"),
                    rewrite: Some(format!("def {new}(*$P); $B; end")),
                    scope: in_singleton(true),
                    ..Default::default()
                },
            ]
            .into_iter()
            // And spelled a third way. `def Account.foo` defines the same method
            // from anywhere -- most often from inside a *different* class, which
            // is why it needs no scope: the receiver written in the source is
            // what pins the class, and nothing else here can.
            //
            // Reported rather than rewritten until now, so the one occurrence
            // guaranteed to break was the one left for a human.
            //
            // A namespaced receiver has to be parenthesised: Ruby's singleton
            // receiver is a variable reference, so `def Foo::Bar.connection` is
            // a *syntax error* and every verb died at exit 3 on a designator
            // nobody had mis-typed. `def (Foo::Bar).connection` is how the
            // receiver is spelled when it is a path.
            .chain(class.map(|class| {
                let receiver = singleton_receiver(class);
                Rule {
                    pattern: format!("def {receiver}.{name}(*$P); $B; end"),
                    rewrite: Some(format!("def {receiver}.{new}(*$P); $B; end")),
                    ..Default::default()
                }
            }))
            .collect(),
        };

        // Explicit receivers, narrowed by class *and* kind. `self.foo` inside an
        // ordinary method body resolves as an instance receiver, so this covers
        // it too.
        //
        // `(*$A)` for the same reason the definition rules take `(*$P)`: a bare
        // `$R.{name}` is the *no-argument* shape, so every call that passed one
        // was reported as residue rather than renamed. Loud, but for a method
        // with a required argument that is every call site there is -- the
        // definition moves and the file stops running. Roughly a quarter of
        // explicit-receiver calls in rails, discourse and mastodon carry a
        // parenthesised argument list.
        let calls = Rule {
            pattern: format!("$R.{name}(*$A)"),
            rewrite: Some(format!("$R.{new}(*$A)")),
            constraints: receiver(),
            ..Default::default()
        };

        // A literal name handed to a dispatcher, on a receiver that resolves.
        //
        // `account.send(:display_name)` is as unambiguous as `account.display_name`
        // once the receiver is known -- the same narrowing decides both -- so
        // reporting it and leaving the user to edit it by hand was declining work
        // rwr had already proved it could do safely. The receiver constraint is
        // what makes it safe: `unknown.send(:display_name)` does not resolve and
        // is reported, exactly as the plain call would be.
        let dispatchers = || {
            let mut c = receiver();
            c.insert(
                "$SEND".to_string(),
                Constraint {
                    name: Some(
                        ["send", "public_send", "__send__", "try", "try!"]
                            .iter()
                            .map(|s| (*s).to_string())
                            .collect(),
                    ),
                    ..Default::default()
                },
            );
            c
        };

        let mut rules = definitions;
        rules.push(calls);
        // `w.label = 1`, which `$R.label(*$A)` cannot reach: `label=` is a
        // different method name, and D99 refuses `Widget#label=` as a designator,
        // so there is no second command to send the caller to.
        //
        // Gated on the writer being macro-defined, because that is exactly when
        // the rename has already moved it. `attr_accessor :label` -> `:caption`
        // is one edit that renames `label` *and* `label=`, so leaving the writer
        // call sites behind is simply incomplete -- rwr reported "2 sites" over a
        // tree that no longer ran. A hand-written `def label=` beside `def label`
        // is a second method the caller did not ask about, and moving its call
        // sites would break the rename that works today.
        //
        // A `.` rename gates the same way on an `attr_accessor` in `class << self`.
        // `$R.suspended? = $V` is a syntax error, and a pattern that does not
        // parse fails the whole run at `Engine::new` -- so a predicate rename
        // died at exit 3 until this gate existed. Only a plain identifier can
        // carry a writer; `?`, `!` and the operator names cannot.
        let can_take_a_writer = name
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_');
        if class.is_some() && can_take_a_writer {
            let mut constraints = receiver();
            if let Some(c) = constraints.get_mut("$R") {
                c.macro_writer = Some(name.to_string());
            }
            rules.push(Rule {
                pattern: format!("$R.{name} = $V"),
                rewrite: Some(format!("$R.{new} = $V")),
                constraints: constraints.clone(),
                ..Default::default()
            });
            // `w.label += 1` reads `label` and writes `label=` through one
            // message, so it moves only when both do. Gated as the writer is,
            // but a miss here is half a rename, which the engine refuses rather
            // than leaves behind (D125). One rule per operator, because the
            // operator is part of the node and a pattern cannot leave it open.
            // Reporting keeps no gate: the site reads the method either way.
            let mut op_constraints = constraints;
            if self.rename.is_none()
                && let Some(c) = op_constraints.get_mut("$R")
            {
                c.macro_writer = None;
            }
            for op in OPERATOR_ASSIGNMENTS {
                rules.push(Rule {
                    pattern: format!("$R.{name} {op} $V"),
                    rewrite: Some(format!("$R.{new} {op} $V")),
                    constraints: op_constraints.clone(),
                    ..Default::default()
                });
            }
            // An `attr_*` macro's method and its instance variable are one
            // name, so moving the symbol without `@name` leaves the reader
            // reading a variable nothing sets (D149). Gated in the matcher on
            // the hierarchy holding such a macro, because a hand-written `def`
            // names its variable by convention only.
            let new_is_a_variable = new
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_');
            // A class's own variable is not carried (`engine::class_ivar_conflict`).
            if new_is_a_variable && kind == Kind::Instance {
                let scope = Scope {
                    backing: Some(Backing {
                        name: name.to_string(),
                        new: new.to_string(),
                    }),
                    ..in_singleton(false)
                };
                let shapes = std::iter::once(String::new())
                    .chain(std::iter::once(" = $V".to_string()))
                    .chain(OPERATOR_ASSIGNMENTS.iter().map(|op| format!(" {op} $V")));
                for rest in shapes {
                    rules.push(Rule {
                        pattern: format!("@{name}{rest}"),
                        rewrite: Some(format!("@{new}{rest}")),
                        scope: scope.clone(),
                        ..Default::default()
                    });
                }
            }
        }
        // `*$A` for the same reason the call rule takes it: `send` forwards the
        // method's arguments, so `account.send(:display_name, 1)` is the
        // ordinary spelling and the no-argument shape alone missed it.
        rules.push(Rule {
            pattern: format!("$R.$SEND(:{name}, *$A)"),
            rewrite: Some(format!("$R.$SEND(:{new}, *$A)")),
            constraints: dispatchers(),
            ..Default::default()
        });
        rules.push(Rule {
            pattern: format!("$R.$SEND(\"{name}\", *$A)"),
            rewrite: Some(format!("$R.$SEND(\"{new}\", *$A)")),
            constraints: dispatchers(),
            ..Default::default()
        });

        // A pattern's `.` matches only `.` (D143), so every explicit-receiver
        // rule gets a `&.` twin that writes `&.` back.
        let safe_navigated = |text: &str| text.replacen("$R.", "$R&.", 1);
        let twins: Vec<Rule> = rules
            .iter()
            .filter(|r| r.pattern.starts_with("$R."))
            .map(|r| Rule {
                pattern: safe_navigated(&r.pattern),
                rewrite: r.rewrite.as_deref().map(safe_navigated),
                constraints: r.constraints.clone(),
                scope: r.scope.clone(),
                ..Default::default()
            })
            .collect();
        rules.extend(twins);

        // Macros that hand a *symbol* to the enclosing class, which is the
        // largest family of sites a rename used to leave behind.
        //
        // The argument for rewriting these is D85's argument for `send`, and it
        // was already accepted there: the name is a literal sitting in the
        // source, and the only open question is which class receives it --
        // answered here by lexical scope rather than by receiver narrowing.
        // Declining them was a limitation wearing the clothes of a judgement.
        //
        // The allowlist is what makes it safe, and the bar is the one `DEFINERS`
        // already sets: every symbol the macro takes must land on the enclosing
        // class. `delegate :display_name, to: :account` forwards to *another*
        // class and stays residue; so do `validates` and the callbacks, which
        // reach the enclosing class by a mechanism a serializer's two-hop
        // spelling does not share. Those are judgements a symbol cannot settle,
        // which is exactly when reporting is the right answer.
        //
        // `*$BEFORE` and `*$AFTER` are why a multi-symbol macro survives:
        // `attr_accessor :a, :display_name, :b` keeps its siblings and its
        // layout, because only the one symbol is spliced.
        if class.is_some() {
            // Which body a macro has to sit in is part of *which method* it
            // configures, so it belongs here with the allowlist. `attr_accessor
            // :display_name` in the class body defines `Account#display_name`;
            // the same line inside `class << self` defines `Account.display_name`,
            // a different method with different callers. The macro rules shipped
            // without the guard the definition rules got, so an instance rename
            // rewrote both (D98).
            //
            // Split by whether the macro *defines* the method or merely refers
            // to it, because D122 asks per rule whether a definition moved and
            // one allowlist spanning both could only answer "sometimes". With
            // `attr_accessor` in the same rule as `private`, an `attr_accessor`
            // rename was filed as having moved no definition and drew a
            // "half applied" warning over a rename that was complete.
            const DEFINES_ON_THE_ENCLOSING_TABLE: &[&str] =
                &["attr", "attr_reader", "attr_accessor", "attr_writer"];
            const REFERS_ON_THE_ENCLOSING_TABLE: &[&str] =
                &["private", "public", "protected", "module_function"];
            // The one pair that names a *class* method from the *instance*
            // body, which is why it cannot share a singleton flag with the rest.
            const FROM_THE_CLASS_BODY: &[&str] = &["private_class_method", "public_class_method"];
            let groups: &[(&[&str], bool)] = match kind {
                Kind::Instance => &[
                    (DEFINES_ON_THE_ENCLOSING_TABLE, false),
                    (REFERS_ON_THE_ENCLOSING_TABLE, false),
                ],
                Kind::Class => &[
                    (DEFINES_ON_THE_ENCLOSING_TABLE, true),
                    (REFERS_ON_THE_ENCLOSING_TABLE, true),
                    (FROM_THE_CLASS_BODY, false),
                ],
            };
            for (spellings, singleton) in groups {
                let mut macro_names = HashMap::new();
                macro_names.insert(
                    "$MACRO".to_string(),
                    Constraint {
                        name: Some(spellings.iter().map(|m| (*m).to_string()).collect()),
                        renames_attr: (*spellings == DEFINES_ON_THE_ENCLOSING_TABLE
                            && self.rename.is_some())
                        .then(|| Backing {
                            name: name.to_string(),
                            new: new.to_string(),
                        }),
                        ..Default::default()
                    },
                );
                rules.push(Rule {
                    pattern: format!("$MACRO(*$BEFORE, :{name}, *$AFTER)"),
                    rewrite: Some(format!("$MACRO(*$BEFORE, :{new}, *$AFTER)")),
                    constraints: macro_names,
                    scope: in_singleton(*singleton),
                    ..Default::default()
                });
            }

            // `define_method` and `alias_method` name one method in a fixed
            // position rather than a list, so the list form cannot reach them.
            // `alias_method` names two, and both are the enclosing class's: the
            // alias being created and the method it points at.
            for (pattern, rewrite) in [
                // Two shapes, because a block with no parameters is a
                // different node from one with them -- `*$P` absorbs a missing
                // *argument* list, not a missing parameter list.
                (
                    format!("define_method(:{name}) {{ $B }}"),
                    format!("define_method(:{new}) {{ $B }}"),
                ),
                (
                    format!("define_method(:{name}) {{ |*$P| $B }}"),
                    format!("define_method(:{new}) {{ |*$P| $B }}"),
                ),
                (
                    format!("alias_method :$ALIAS, :{name}"),
                    format!("alias_method :$ALIAS, :{new}"),
                ),
                (
                    format!("alias_method :{name}, :$TARGET"),
                    format!("alias_method :{new}, :$TARGET"),
                ),
            ] {
                rules.push(Rule {
                    pattern,
                    rewrite: Some(rewrite),
                    // Same singleton reasoning as the macros above: a
                    // `define_method` in a singleton body defines the class
                    // method, and either rename used to claim it.
                    scope: in_singleton(kind == Kind::Class),
                    ..Default::default()
                });
            }
        }

        // Implicit self, the largest receiver bucket -- reachable only through
        // lexical scope, so it needs a class to be anchored to. The singleton
        // flag is what keeps a class-method rename from touching an instance
        // method's body, and vice versa.
        if class.is_some() {
            rules.push(Rule {
                pattern: format!("{name}(*$A)"),
                rewrite: Some(format!("{new}(*$A)")),
                scope: Scope {
                    inside: class.map(str::to_string),
                    singleton: Some(kind == Kind::Class),
                    subclasses: Some(true),
                    backing: None,
                    last_link: None,
                },
                ..Default::default()
            });
        }

        // Reporting, not renaming: the templates go and everything that decides
        // *which sites* -- patterns, constraints, scopes -- stays.
        if self.rename.is_none() {
            for rule in &mut rules {
                rule.rewrite = None;
                rule.description
                    .get_or_insert_with(|| format!("Sites of {}", self.method));
            }
        }
        rules
    }
}

impl Rule {
    /// The first key a `lang: python` rule sets that only Ruby can honour.
    ///
    /// Refused at load: a key that loads and silently does nothing turns a
    /// narrowed rule into an unnarrowed one. `contains:` and `same_name_as:`
    /// are syntactic and could be supported; they are refused until they are.
    pub(crate) fn ruby_only_key(&self) -> Option<&'static str> {
        if self.lang != Lang::Python {
            return None;
        }
        let rule_level = [
            (self.ruby.is_some(), "ruby:"),
            (self.scope.inside.is_some(), "scope: inside:"),
            (self.scope.singleton.is_some(), "scope: singleton:"),
            (self.scope.subclasses.is_some(), "scope: subclasses:"),
        ];
        let per_capture = self.constraints.values().flat_map(|c| {
            [
                (c.receiver_type.is_some(), "type:"),
                (c.type_not.is_some(), "type_not:"),
                (c.kind.is_some(), "kind:"),
                (c.subclasses.is_some(), "subclasses:"),
                (c.is.is_some(), "is:"),
                (c.length.is_some(), "length:"),
                (c.contains.is_some(), "contains:"),
                (c.same_name_as.is_some(), "same_name_as:"),
            ]
        });
        rule_level
            .into_iter()
            .chain(per_capture)
            .find(|(set, _)| *set)
            .map(|(_, key)| key)
    }

    /// The class this rule is about, if it names one.
    ///
    /// Used to scope the rule's own residue report. Per rule rather than per
    /// set: a pack containing two renames has two classes, and scoping both by
    /// the first drops the second's account entirely.
    pub(crate) fn class_anchor(&self) -> Option<String> {
        self.scope.inside.clone().or_else(|| {
            self.constraints
                .values()
                .find_map(|c| c.receiver_type.clone())
        })
    }

    /// Everything about a rule that can only be checked once its pattern is
    /// prepared, checked before a single file is read.
    ///
    /// Each of these used to degrade silently, and silently in the same
    /// direction: a rule that ran clean and did the wrong amount of work. A
    /// constraint on a capture the pattern never binds matched *nothing*; a
    /// metavariable in the template that the pattern never binds rendered as
    /// *empty*, turning `log($A, $B)` into `log(a, )`. Neither said a word.
    pub(crate) fn validate(
        &self,
        prepared: &crate::pattern::prepare::Prepared,
    ) -> Result<(), RuleError> {
        let bound: Vec<&str> = prepared
            .bindings
            .values()
            .filter_map(|b| b.name.as_deref())
            .collect();
        let complain = |what: String| match &self.id {
            Some(id) => RuleError::Malformed {
                path: id.clone(),
                message: what,
            },
            None => RuleError::Inline {
                message: inline_wording(&what),
            },
        };
        let known = |name: &str| bound.iter().any(|b| *b == name.trim_start_matches('$'));

        for (key, constraint) in &self.constraints {
            if !known(key) {
                return Err(complain(format!(
                    "`where:` constrains {key}, which `match:` never captures"
                )));
            }
            if let Some(other) = &constraint.same_name_as
                && !known(other)
            {
                return Err(complain(format!(
                    "`same_name_as: {other}` names something `match:` never captures"
                )));
            }
            // With an allowlist in hand the exclusion is either redundant or
            // contradictory. Refuse rather than define an intersection nobody
            // will remember reading.
            if constraint.name.is_some() && constraint.name_not.is_some() {
                return Err(complain(format!(
                    "{key} has both `name:` and `name_not:` -- an allowlist already says which"
                )));
            }
            if let Some(values) = &constraint.value {
                constraint
                    .check_values(key, values, prepared)
                    .map_err(|why| complain(format!("{key} `value:` {why}")))?;
            }
            if let Some(prefixes) = &constraint.prefix {
                check_prefixes(key, constraint, prefixes, prepared)
                    .map_err(|why| complain(format!("{key} `prefix:` {why}")))?;
            }
            // `type:` takes a class name and will accept any string, so a value
            // that cannot be a Ruby constant resolves to nothing and the rule
            // matches nothing, silently. `is:` has a closed set and says so
            // outright; this is the same courtesy for the open one. The likely
            // mistake is reaching for the wrong predicate -- `type: constant`
            // when `is: constant` was meant, since one asks what a receiver
            // resolves to and the other what kind of node it is.
            for class in constraint.hierarchy_roots() {
                if class.starts_with(|c: char| c.is_ascii_uppercase()) {
                    continue;
                }
                let hint = if NodeKind::names().contains(&class.as_str()) {
                    format!(" -- did you mean `is: {class}`?")
                } else {
                    String::new()
                };
                return Err(complain(format!(
                    "{key} names the class `{class}`, which cannot be one: a Ruby constant \
                     starts with a capital{hint}"
                )));
            }
        }

        // A metavariable the template introduces has nothing to be replaced
        // with, and renders as empty rather than announcing itself.
        if let Some(template) = &self.rewrite {
            let vars = crate::pattern::metavar::scan(template);
            for var in &vars {
                let Some(name) = &var.name else { continue };
                if known(name) {
                    continue;
                }
                return Err(complain(if crate::pattern::metavar::is_bare(name) {
                    format!("`rewrite:` forwards a bare `{name}`, but `match:` has none to forward")
                } else {
                    format!("`rewrite:` uses ${name}, which `match:` never captures")
                }));
            }
            // What a bare sigil forwards is only certain once Prism agrees it is
            // one; `prepare` is what asks.
            if vars.iter().any(|v| {
                v.name
                    .as_deref()
                    .is_some_and(crate::pattern::metavar::is_bare)
            }) && let Err(e) =
                crate::pattern::prepare::prepare_with(template, &self.constant_captures())
            {
                return Err(complain(format!("`rewrite:` {e}")));
            }
            if crate::rewrite::ends_in_comment(template, &self.constant_captures()) {
                return Err(complain(
                    "`rewrite:` ends in a comment, which would comment out the code after each \
                     site on its line -- drop the comment, or put it inside the template, where \
                     more of the template follows it"
                        .to_string(),
                ));
            }
        }

        if let Some(text) = &self.ruby
            && crate::ruby::Version::parse(text).is_none()
        {
            return Err(complain(format!(
                "`ruby: {text}` is not a version like 3.1"
            )));
        }
        Ok(())
    }

    /// Sub-patterns this rule's `contains:` constraints need, prepared once.
    ///
    /// Preparing is a parse-and-retry loop, so doing it per candidate match
    /// would put it in the hot path for the sake of a pattern that never
    /// changes.
    pub(crate) fn contained(
        &self,
    ) -> Result<HashMap<String, crate::pattern::prepare::Prepared>, RuleError> {
        self.constraints
            .iter()
            .filter(|(_, c)| c.contains.is_some())
            .map(|(key, c)| {
                let text = c.contains.as_deref().unwrap_or_default();
                // Loudly. Swallowing this left a rule that silently matched
                // nothing, which is how an unquoted comma inside a YAML flow
                // mapping -- `{ contains: log($A, $B) }`, truncated by YAML to
                // `log($A` -- turned into a rule that ran clean and found zero.
                let prepared =
                    crate::pattern::prepare::prepare(text).map_err(|e| RuleError::Malformed {
                        path: format!("{key} contains:"),
                        message: format!(
                            "{e}. If this pattern holds a comma, a brace or a \
                                          bracket inside a `{{ ... }}` mapping, YAML has \
                                          eaten part of it -- quote it."
                        ),
                    })?;
                Ok((key.trim_start_matches('$').to_string(), prepared))
            })
            .collect()
    }

    /// Captures the rule declares to be constants.
    ///
    /// Fed to the substitution, which cannot otherwise tell `FOO = 1` from
    /// `foo = 1`: both casings parse, so the case-repair loop never fires.
    pub(crate) fn constant_captures(&self) -> Vec<String> {
        self.constraints
            .iter()
            .filter(|(_, c)| c.is == Some(NodeKind::Constant))
            .map(|(k, _)| k.clone())
            .collect()
    }
}

/// Resolve the `RULE` argument into one or more rules.
///
/// A rule file may hold a single rule or a list of them. A complete rename
/// genuinely needs several -- the definition and the call sites are different
/// shapes -- so a rule set is the unit of work, not a single pattern.
/// Name every rule in an expansion after the notation that produced it, so a
/// report attributes them to what the caller actually typed.
fn identified(mut rules: Vec<Rule>, id: &str) -> Vec<Rule> {
    for r in &mut rules {
        r.id.get_or_insert_with(|| id.to_string());
    }
    rules
}

pub(crate) fn load_all(rule: &str, replace: Option<&str>) -> Result<Vec<Rule>, RuleError> {
    if let Some(template) = replace {
        // `Account#display_name -r full_name` is a rename in Ruby's notation,
        // not a pattern and a template: a method is renamed by the whole rule
        // set -- definition, dispatchers, macros, implicit self -- and
        // rewriting the one call shape would leave every other spelling behind.
        match designator(rule) {
            Designator::Method(mut method) => {
                method.rename = Some(template.to_string());
                method.validate().map_err(|message| RuleError::Malformed {
                    path: rule.to_string(),
                    message,
                })?;
                return Ok(identified(method.expand(), rule));
            }
            // Falling through to the pattern path is how `rewrite 'User#name='
            // -r full_name=' got as far as splicing and then failed `verify`
            // with "unexpected constant path after `class`" -- a true report of
            // a symptom three steps downstream of the cause.
            Designator::Unsupported { name } => {
                return Err(RuleError::Unsupported {
                    method: rule.to_string(),
                    name,
                });
            }
            Designator::NotOne => {}
        }
        return Ok(vec![Rule {
            pattern: rule.to_string(),
            rewrite: Some(template.to_string()),
            ..Default::default()
        }]);
    }

    let path = Path::new(rule);
    if path.is_dir() {
        return load_pack(path);
    }
    if !path.is_file() {
        // Ruby's own notation, as an argument rather than a file. Checked after
        // the path so a file always wins, and before the pack because no
        // built-in id can hold a `#` or a capitalised `.`.
        match designator(rule) {
            Designator::Method(method) => return Ok(identified(method.expand(), rule)),
            Designator::Unsupported { name } => {
                return Err(RuleError::Unsupported {
                    method: rule.to_string(),
                    name,
                });
            }
            Designator::NotOne => {}
        }
        // Not a path, so it may name part of the built-in pack. A real path
        // always wins: resolving the other way round would mean a rule shipped
        // in a later version could quietly shadow the caller's own directory.
        return builtin(rule);
    }
    let id = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| rule.to_string());
    load_file(path, &id)
}

/// The rule pack compiled into the binary, as `(id, yaml)` in path order.
mod embedded {
    include!(concat!(env!("OUT_DIR"), "/builtin_rules.rs"));
}

/// Rules from the built-in pack selected by `name`.
///
/// `all` is everything; a family name is every rule under it (`performance`);
/// a full id is one rule (`performance/detect`). Rules of an opt-in family
/// come back from `all` marked, for the caller to report rather than run, so
/// `all` leaving a family out never reads as that family finding nothing.
///
/// The pack has to be compiled in rather than read from disk: `cargo install`
/// copies the binary alone, so a pack that lives only in the repo is not
/// shipped.
fn builtin(name: &str) -> Result<Vec<Rule>, RuleError> {
    let selected: Vec<&(&str, &str)> = embedded::BUILTIN
        .iter()
        .filter(|(id, _)| {
            name == "all"
                || *id == name
                || id.strip_prefix(name).is_some_and(|r| r.starts_with('/'))
        })
        .collect();

    if selected.is_empty() {
        return Err(RuleError::NoSuchRule {
            name: name.to_string(),
            known: families(),
        });
    }

    let mut rules = Vec::new();
    for (id, yaml) in selected {
        let mut parsed = parse(yaml, id, id)?;
        let family = id.split_once('/').map(|(family, _)| family);
        if let Some(family) = family.filter(|f| name == "all" && embedded::OPT_IN.contains(f)) {
            for rule in &mut parsed {
                rule.opt_in = Some(family.to_string());
            }
        }
        rules.extend(parsed);
    }
    Ok(rules)
}

/// What a caller may ask for: `all`, each family, and each full id.
fn families() -> Vec<String> {
    let mut out = vec!["all".to_string()];
    for (id, _) in embedded::BUILTIN {
        if let Some((family, _)) = id.split_once('/')
            && !out.iter().any(|k| k == family)
        {
            out.push(family.to_string());
        }
    }
    out.extend(embedded::BUILTIN.iter().map(|(id, _)| (*id).to_string()));
    out
}

/// Every rule in one file, each stamped with `id` unless it named itself.
fn load_file(path: &Path, id: &str) -> Result<Vec<Rule>, RuleError> {
    let name = path.display().to_string();
    let raw = std::fs::read_to_string(path).map_err(|e| RuleError::Unreadable {
        path: name.clone(),
        message: e.to_string(),
    })?;
    parse(&raw, id, &name)
}

/// The keys a `lang: python` rule takes; the rest of `Rule`'s are refused for it.
const PYTHON_KEYS: &str = "`id`, `description`, `match`, `rewrite`, `lang`, `where`, `scope`, `unsafe`, `review`, `tests`";

/// serde's unknown-field message for a Python rule, listing Python's keys in
/// place of every key `Rule` has -- `ruby` would only be refused. Keeps a rule
/// set's `.[1]: ` path.
fn python_unknown_field(message: &str) -> Option<String> {
    let start = message.find("unknown field `")?;
    let rest = &message[start + "unknown field `".len()..];
    let field = &rest[..rest.find('`')?];
    let at = message.find(" at line").map_or("", |i| &message[i..]);
    Some(format!(
        "{}unknown field `{field}`, expected one of {PYTHON_KEYS}{at}",
        &message[..start]
    ))
}

/// Rules from one YAML document, each stamped with `id` unless it named itself.
///
/// `origin` names the source in an error, which is a path for a file on disk and
/// a rule id for the built-in pack.
fn parse(raw: &str, id: &str, origin: &str) -> Result<Vec<Rule>, RuleError> {
    // The method-notation shorthand expands to a rule set.
    // `MethodRename` ignores keys it does not know, `lang:` among them, so the
    // shorthand would read a Python rename as a Ruby one.
    #[derive(Deserialize)]
    struct Probe {
        #[serde(default)]
        lang: Lang,
    }
    let mut rules = if let Ok(rename) = serde_yaml::from_str::<MethodRename>(raw) {
        if serde_yaml::from_str::<Probe>(raw).is_ok_and(|p| p.lang == Lang::Python) {
            return Err(RuleError::Malformed {
                path: origin.to_string(),
                message: "`method:` is not available for a `lang: python` rule -- a Python \
                          rename needs the scope resolver, which does not exist yet"
                    .to_string(),
            });
        }
        rename.validate().map_err(|message| RuleError::Malformed {
            path: origin.to_string(),
            message,
        })?;
        rename.expand()
    } else if let Ok(rules) = serde_yaml::from_str::<Vec<Rule>>(raw) {
        // A sequence is a rule set; a mapping is one rule. Trying the sequence
        // first keeps the single-rule spelling unchanged.
        rules
    } else if serde_yaml::from_str::<Vec<serde_yaml::Value>>(raw).is_ok() {
        // A sequence that is not a rule set: its own error names the field and
        // line, where reading it as one rule says only "sequence".
        serde_yaml::from_str::<Vec<Rule>>(raw).map_err(|e| {
            let message = e.to_string();
            let python = serde_yaml::from_str::<Vec<serde_yaml::Value>>(raw).is_ok_and(|items| {
                items.iter().any(|i| {
                    serde_yaml::from_value::<Probe>(i.clone()).is_ok_and(|p| p.lang == Lang::Python)
                })
            });
            RuleError::Malformed {
                path: origin.to_string(),
                message: match python.then(|| python_unknown_field(&message)).flatten() {
                    Some(said) => said,
                    None => message,
                },
            }
        })?
    } else {
        vec![serde_yaml::from_str::<Rule>(raw).map_err(|e| {
            let message = e.to_string();
            let python = serde_yaml::from_str::<Probe>(raw).is_ok_and(|p| p.lang == Lang::Python);
            RuleError::Malformed {
                path: origin.to_string(),
                message: match python.then(|| python_unknown_field(&message)).flatten() {
                    Some(said) => said,
                    None => message,
                },
            }
        })?]
    };

    let malformed = |message: String| RuleError::Malformed {
        path: origin.to_string(),
        message,
    };
    // A file is one unit (D54) and its fixtures run the whole set (D69), so a
    // set holding both languages has no one language to read a snippet in.
    if rules.iter().any(|r| r.lang != rules[0].lang) {
        return Err(malformed(
            "mixes `lang: ruby` and `lang: python` rules -- put each language in its own file"
                .to_string(),
        ));
    }
    if let Some(key) = rules.iter().find_map(Rule::ruby_only_key) {
        return Err(malformed(format!(
            "`{key}` is not available for a `lang: python` rule -- it reads Ruby semantics, \
             or its Python support does not exist yet"
        )));
    }

    // The file is the unit of identity: a rename expands to several rules but
    // is one thing a user turned on, and reports as one.
    for rule in &mut rules {
        if rule.id.is_none() {
            rule.id = Some(id.to_string());
        }
    }
    if rules
        .iter()
        .any(|r| r.review.is_some() && r.rewrite.is_some())
    {
        return Err(malformed(
            "`review:` marks a finding to look into and `rewrite:` makes an edit -- a rule \
             cannot ask the question and answer it; drop one"
                .to_string(),
        ));
    }
    // A finding reports under its rule's id, so the rules sharing one must
    // agree on whether its findings are a review.
    if rules
        .iter()
        .any(|a| rules.iter().any(|b| a.id == b.id && a.review != b.review))
    {
        return Err(malformed(
            "rules sharing an id disagree on `review:` -- they report as one rule, so mark \
             each the same way (a YAML anchor keeps them in step)"
                .to_string(),
        ));
    }
    Ok(rules)
}

/// Every rule under a directory, in path order.
///
/// A pack is a directory because that is how a user turns a subset on: point at
/// `rules/performance` and get those rules, point at `rules` and get all of
/// them. A file that fails to parse is an error rather than a skip -- silently
/// dropping a rule is the same failure as silently dropping an edit.
fn load_pack(dir: &Path) -> Result<Vec<Rule>, RuleError> {
    let mut files = Vec::new();
    collect(dir, &mut files)?;
    // Sorted so a pack applies in the same order everywhere. Rules run in
    // sequence, each seeing the last one's output, so the order is observable.
    files.sort();
    if files.is_empty() {
        return Err(RuleError::EmptyPack {
            path: dir.display().to_string(),
        });
    }

    let mut rules = Vec::new();
    for file in &files {
        // The path within the pack, so `performance/detect.yml` reports as
        // `performance/detect` and stays unambiguous across subdirectories.
        let id = file
            .strip_prefix(dir)
            .unwrap_or(file)
            .with_extension("")
            .to_string_lossy()
            .replace('\\', "/");
        rules.extend(load_file(file, &id)?);
    }
    Ok(rules)
}

/// Every `.yml`/`.yaml` file under `dir`, recursively.
fn collect(dir: &Path, out: &mut Vec<std::path::PathBuf>) -> Result<(), RuleError> {
    let entries = std::fs::read_dir(dir).map_err(|e| RuleError::Unreadable {
        path: dir.display().to_string(),
        message: e.to_string(),
    })?;
    for entry in entries {
        let entry = entry.map_err(|e| RuleError::Unreadable {
            path: dir.display().to_string(),
            message: e.to_string(),
        })?;
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out)?;
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("yml" | "yaml")
        ) {
            out.push(path);
        }
    }
    Ok(())
}

/// Resolve the `RULE` argument, which is a file path when one exists and a bare
/// pattern otherwise.
#[allow(dead_code)]
pub(crate) fn load(rule: &str, replace: Option<&str>) -> Result<Rule, RuleError> {
    if let Some(template) = replace {
        return Ok(Rule {
            pattern: rule.to_string(),
            rewrite: Some(template.to_string()),
            ..Default::default()
        });
    }

    if !Path::new(rule).is_file() {
        return Err(RuleError::NoTemplate);
    }

    let raw = std::fs::read_to_string(rule).map_err(|e| RuleError::Unreadable {
        path: rule.to_string(),
        message: e.to_string(),
    })?;
    serde_yaml::from_str(&raw).map_err(|e| RuleError::Malformed {
        path: rule.to_string(),
        message: e.to_string(),
    })
}

#[cfg(test)]
mod tests {

    /// A typo in a rule set names its field and line, as in a single rule.
    #[test]
    fn a_typo_in_a_rule_set_names_the_field_and_line() {
        let set =
            "- id: a\n  match: foo($X)\n  scope: { lastlink: true }\n- id: b\n  match: bar($X)\n";
        let Err(e) = super::parse(set, "r", "r.yml") else {
            panic!("an unknown key is refused");
        };
        let message = e.to_string();
        assert!(message.contains("unknown field `lastlink`"), "{message}");
        assert!(message.contains("line 3"), "{message}");
    }

    /// A Python rule set's typo lists Python's keys, as a single Python rule's does.
    #[test]
    fn a_typo_in_a_python_rule_set_lists_pythons_keys() {
        let set = "- lang: python\n  match: foo($X)\n- lang: python\n  mach: bar($X)\n";
        let Err(e) = super::parse(set, "r", "r.yml") else {
            panic!("an unknown key is refused");
        };
        let message = e.to_string();
        assert!(message.contains("unknown field `mach`"), "{message}");
        assert!(message.contains("`scope`"), "{message}");
        assert!(!message.contains("`ruby`"), "{message}");
        assert!(message.contains("line 4"), "{message}");
    }

    /// Python's key list is `Rule`'s, less the rule-level key a Python
    /// rule refuses -- derived from serde's own list, so a new key fails here.
    #[test]
    fn python_keys_are_rules_keys_less_the_ruby_ones() {
        let Err(e) = serde_yaml::from_str::<super::Rule>("mach: x\n") else {
            panic!("an unknown key is refused");
        };
        let message = e.to_string();
        let listed = |m: &str| -> Vec<String> {
            let from = m.find("expected one of ").map_or(0, |i| i + 16);
            let to = m.find(" at line").unwrap_or(m.len());
            m[from..to].split(", ").map(str::to_string).collect()
        };
        let mut every = listed(&message);
        every.retain(|k| k != "`ruby`");
        assert_eq!(every, listed(super::PYTHON_KEYS));
    }

    /// `is:` has a closed set and refuses an unknown value outright; `type:`
    /// takes a class name and will accept any string at all, so a value that
    /// cannot be a Ruby constant resolved to nothing and matched nothing without
    /// a word. The likely mistake is reaching for the wrong predicate: one asks
    /// what a receiver resolves to, the other what kind of node it is.
    #[test]
    fn a_type_that_cannot_be_a_constant_is_refused() {
        let refuse = |yaml: &str| {
            let rules = parse(yaml, "t", "t").expect("parses as YAML");
            let prepared = crate::pattern::prepare::prepare(&rules[0].pattern).expect("prepares");
            rules[0].validate(&prepared).err().map(|e| format!("{e:?}"))
        };

        let lower = refuse("match: $R.foo\nwhere:\n  $R: { type: constant }\n")
            .expect("lowercase class refuses");
        assert!(lower.contains("cannot be one"), "{lower}");
        // And points at the predicate that does take this word.
        assert!(lower.contains("is: constant"), "{lower}");

        // Not a node kind, so no hint -- but still refused.
        let odd = refuse("match: $R.foo\nwhere:\n  $R: { type: fooBar }\n").expect("refuses");
        assert!(!odd.contains("did you mean"), "{odd}");

        // Every class in an exclusion list is checked, not just the first.
        assert!(
            refuse("match: $R.foo\nwhere:\n  $R: { type_not: [TrueClass, boolean] }\n").is_some(),
            "a bad class later in the list must still refuse"
        );

        // A real class name is left alone.
        assert!(refuse("match: $R.foo\nwhere:\n  $R: { type: Account }\n").is_none());
        assert!(
            refuse("match: $R.foo\nwhere:\n  $R: { type: ActiveRecord::Base }\n").is_none(),
            "a constant path is a class name too"
        );
    }

    /// D131. Each `value:` entry is Ruby source for one literal. Anything that
    /// would leave the constraint meaning something other than "one of these
    /// literals, in this node position" is refused at load.
    #[test]
    fn a_value_constraint_refuses_what_it_cannot_mean() {
        let refuse = |yaml: &str| {
            let rules = parse(yaml, "t", "t").expect("parses as YAML");
            let prepared = crate::pattern::prepare::prepare(&rules[0].pattern).expect("prepares");
            rules[0].validate(&prepared).err().map(|e| e.to_string())
        };
        let with = |values: &str| {
            refuse(&format!(
                "match: foo($V)\nwhere:\n  $V: {{ value: {values} }}\n"
            ))
        };

        // Literals of every scalar kind, quoting style included.
        assert_eq!(
            with(r#"[200, '"200"', ":ok", "nil", "true", "1.5", "-1"]"#),
            None
        );

        // Not literals: a call, an interpolated string, a metavariable, a constant.
        for bad in [
            "['foo(1)']",
            r##"['"#{x}"']"##,
            "['$X']",
            "[Foo]",
            "['1 +']",
            "['1; 2']",
        ] {
            let err = with(bad).unwrap_or_else(|| panic!("{bad} should refuse"));
            assert!(err.contains("literal"), "{bad}: {err}");
        }

        // YAML strips its own quotes, so `"200"` is the integer again -- and the
        // duplicate is the only trace of that, so it refuses with the fix.
        let twice = with(r#"[200, "200"]"#).expect("a duplicate refuses");
        assert!(twice.contains(r#"'"200"'"#), "{twice}");

        assert!(with("[]").is_some(), "an empty list matches nothing");

        // A capture that cannot bind a literal: a method name, a run of nodes.
        assert!(refuse("match: $R.$M\nwhere:\n  $M: { value: ['1'] }\n").is_some());
        assert!(refuse("match: foo(*$A)\nwhere:\n  $A: { value: ['1'] }\n").is_some());

        // Another predicate beside `value:` can only repeat or contradict it.
        assert!(refuse("match: foo($V)\nwhere:\n  $V: { value: ['1'], is: integer }\n").is_some());
    }

    /// `prefix:` reads a string's value, so a capture that can never hold one,
    /// or a list that can never match, is a rule bug.
    #[test]
    fn a_prefix_that_cannot_apply_is_refused() {
        let refuse = |yaml: &str| {
            let rules = parse(yaml, "t", "t").expect("parses as YAML");
            let prepared = crate::pattern::prepare::prepare(&rules[0].pattern).expect("prepares");
            rules[0].validate(&prepared).err().map(|e| e.to_string())
        };
        for (yaml, needle) in [
            ("match: $R.$M\nwhere:\n  $M: { prefix: [a] }\n", "name"),
            ("match: foo(*$A)\nwhere:\n  $A: { prefix: [a] }\n", "run"),
            ("match: foo($V)\nwhere:\n  $V: { prefix: [] }\n", "empty"),
            (
                "match: foo($V)\nwhere:\n  $V: { prefix: [a], value: ['\"a\"'] }\n",
                "stands alone",
            ),
            (
                "match: foo($V)\nwhere:\n  $V: { prefix: [a], name: [x] }\n",
                "beside `name:`",
            ),
            (
                "match: foo($V)\nwhere:\n  $V: { prefix: [a], is: symbol }\n",
                "beside `is: symbol`",
            ),
            (
                "match: foo($V)\nwhere:\n  $V: { prefix: [a], type: String }\n",
                "beside `type:`",
            ),
            (
                "match: foo($V)\nwhere:\n  $V: { prefix: [a], type_not: [Integer] }\n",
                "beside `type_not:`",
            ),
            (
                "match: foo($V)\nwhere:\n  $V: { prefix: [''] }\n",
                "empty string",
            ),
            (
                "match: foo($V)\nwhere:\n  $V: { prefix: [a., b, a.] }\n",
                "`a.` twice",
            ),
        ] {
            let err = refuse(yaml).unwrap_or_else(|| panic!("{yaml} should refuse"));
            assert!(err.contains(needle), "{yaml}: {err}");
        }
        assert!(refuse("match: foo($V)\nwhere:\n  $V: { prefix: [a] }\n").is_none());
        assert!(refuse("match: foo($V)\nwhere:\n  $V: { prefix: [a], is: string }\n").is_none());
        let typo = parse(
            "match: foo($V)\nwhere:\n  $V: { prefixes: [a] }\n",
            "t",
            "t",
        );
        assert!(typo.is_err(), "an unknown key is refused");
    }

    /// A template that ends in a comment would comment out whatever follows
    /// each site on its line. A comment with more template after it is
    /// closed off by that line break, so it is written.
    #[test]
    fn a_template_ending_in_a_comment_is_refused() {
        let refuse = |template: &str| {
            let rule = Rule {
                id: Some("t".into()),
                pattern: "old($X)".into(),
                rewrite: Some(template.into()),
                ..Rule::default()
            };
            let prepared = crate::pattern::prepare::prepare(&rule.pattern).expect("prepares");
            rule.validate(&prepared).err().map(|e| e.to_string())
        };
        for template in [
            "new($X)  # TODO: check",
            "(new($X))  # note",
            "new($X) # a\n# b",
            "new($X)\n=begin\nnote\n=end",
            "new($X)  # note\n",
        ] {
            let e = refuse(template).unwrap_or_else(|| panic!("{template:?} should refuse"));
            assert!(e.contains("comment"), "{template:?}: {e}");
        }
        for template in [
            "new(\n  $X, # why\n)",
            "new($X) # why\n  .then",
            "new(\"# not a comment\", $X)",
        ] {
            assert_eq!(refuse(template), None, "{template:?}");
        }
    }

    /// D129. A bare sigil in `rewrite:` forwards the one `match:` wrote, so
    /// one with no counterpart has nothing to forward, and a second of one
    /// spelling cannot say which run it means.
    #[test]
    fn a_forwarded_bare_sigil_needs_one_counterpart() {
        let refuse = |yaml: &str| {
            let rules = parse(yaml, "t", "t").expect("parses as YAML");
            let prepared = crate::pattern::prepare::prepare(&rules[0].pattern).expect("prepares");
            rules[0].validate(&prepared).err().map(|e| e.to_string())
        };
        let missing = refuse("match: foo(1, *)\nrewrite: foo(**)\n").expect("no `**` refuses");
        assert!(missing.contains("bare `**`"), "{missing}");
        assert!(refuse("match: foo(1, *)\nrewrite: bar(*, *)\n").is_some());
        assert!(refuse("match: \"foo(1, *)\"\nrewrite: \"bar('(*)', *)\"\n").is_some());
        assert!(refuse("match: foo(1, *)\nrewrite: bar(*)\n").is_none());
        assert!(refuse("match: foo(*$A)\nrewrite: bar(*$A)\n").is_none());
    }

    /// Both the signature index and the hierarchy are built lazily, gated on
    /// whether any rule narrows by receiver. A predicate missing from that gate
    /// does not fail loudly -- it resolves nothing and then reports "receiver
    /// did not resolve" about receivers that would have resolved. `type_not:`
    /// shipped that way until a test run caught it.
    #[test]
    fn every_receiver_predicate_is_in_the_lazy_gate() {
        let by_type = Constraint {
            receiver_type: Some("Account".into()),
            ..Default::default()
        };
        let by_exclusion = Constraint {
            type_not: Some(vec!["TrueClass".into(), "FalseClass".into()]),
            ..Default::default()
        };
        assert!(by_type.narrows_by_receiver());
        assert!(by_exclusion.narrows_by_receiver());
        assert!(!Constraint::default().narrows_by_receiver());

        // Descent is consulted for every excluded class, so each is a root.
        assert_eq!(by_type.hierarchy_roots(), vec!["Account".to_string()]);
        assert_eq!(
            by_exclusion.hierarchy_roots(),
            vec!["TrueClass".to_string(), "FalseClass".to_string()]
        );
    }
    use super::*;

    #[test]
    fn inline_replacement_makes_a_rule() {
        let rule = load("foo($A)", Some("bar($A)")).expect("inline rule");
        assert_eq!(rule.pattern, "foo($A)");
        assert_eq!(rule.rewrite.as_deref(), Some("bar($A)"));
    }

    #[test]
    fn a_bare_pattern_without_a_template_is_an_error() {
        assert!(matches!(load("foo($A)", None), Err(RuleError::NoTemplate)));
    }

    /// The notation is recognised only in the shapes a person actually writes.
    /// Anything richer is a pattern, and reading it as a method would answer a
    /// different question from the one that was asked.
    #[test]
    fn method_notation_is_recognised_narrowly() {
        for good in [
            "Account#display_name",
            "Account.display_name",
            "Admin::Account#display_name",
            "#display_name",
            "Account#valid?",
            "Account#save!",
        ] {
            assert!(method_notation(good).is_some(), "{good}");
        }
        for not in [
            // Real patterns, which must keep meaning what they mean.
            "$R.display_name",
            "Account.display_name(1)",
            "Account.new.display_name",
            "display_name",
            "Account",
            "foo.bar",
            // Neither half is what it would have to be.
            ".display_name",
        ] {
            assert!(method_notation(not).is_none(), "{not}");
        }
    }

    /// A designator naming a method rwr has no rule set for is refused, not
    /// quietly demoted to a pattern.
    ///
    /// As a pattern, `Account#==` is the constant `Account` followed by a
    /// comment, so the run answered "where is the constant" at exit 0 --
    /// byte-identical to `find 'Account'`, with none of the `read ... as`
    /// announcement to give it away.
    #[test]
    fn a_designator_rwr_cannot_rename_is_refused_rather_than_read_as_a_pattern() {
        for (arg, name) in [
            ("Account#==", "=="),
            ("Account#<=>", "<=>"),
            ("Account#[]", "[]"),
            ("Account#[]=", "[]="),
            ("User#name=", "name="),
            ("#==", "=="),
            ("Billing::Account#==", "=="),
            // `#` opens a comment, so nothing after it can have been a pattern.
            ("Account#Display", "Display"),
            ("Account#", ""),
            // After a `.` only an unmistakable method spelling counts.
            ("User.name=", "name="),
        ] {
            match designator(arg) {
                Designator::Unsupported { name: got } => assert_eq!(got, name, "{arg}"),
                other => panic!("{arg} read as {other:?}"),
            }
            // The message the caller prints is written here, so `find` --
            // which refuses before any rule is loaded -- cannot word it
            // differently from `check`.
            let why = RuleError::Unsupported {
                method: arg.to_string(),
                name: name.to_string(),
            }
            .to_string();
            assert!(why.contains("cannot build a rename for"), "{why}");
        }
    }

    /// And the refusal must not swallow real patterns, which is what a plain
    /// "the name is not an identifier" rule would have done.
    #[test]
    fn a_pattern_that_merely_contains_a_dot_is_still_a_pattern() {
        for pattern in [
            "Account.new.display_name",
            "Account.display_name(1)",
            "$R.display_name",
            "foo.bar",
            // A trailing comment on a real pattern: the `.` split it, not the `#`.
            "Account.foo#bar",
            ".display_name",
        ] {
            assert!(
                matches!(designator(pattern), Designator::NotOne),
                "{pattern}"
            );
        }
    }

    /// A rename to something that is not a method name built templates like
    /// `def (*$P); $B; end`, which match nothing -- so the run reported every
    /// site as residue and exited 0. A typo read as "clean, nothing to do".
    #[test]
    fn a_rename_to_something_that_is_not_a_method_name_is_refused() {
        for bad in ["", "not a name!", "Account.other", "Klass", "a?b?"] {
            let r = MethodRename {
                method: "Account#display_name".into(),
                rename: Some(bad.into()),
            };
            assert!(r.validate().is_err(), "{bad:?}");
        }
        for good in ["full_name", "valid?", "save!", "_private"] {
            let r = MethodRename {
                method: "Account#display_name".into(),
                rename: Some(good.into()),
            };
            assert!(r.validate().is_ok(), "{good:?}");
        }
    }

    /// The designator itself gets the same treatment: a rule file is not held
    /// to the CLI's parser, so `method:` can hold anything at all.
    #[test]
    fn a_designator_that_names_no_method_is_refused() {
        for bad in ["Account#not a name", "account#foo", "Account#Foo"] {
            let r = MethodRename {
                method: bad.into(),
                rename: Some("full_name".into()),
            };
            assert!(r.validate().is_err(), "{bad:?}");
        }
    }

    /// The reporting form is the renaming form with the templates dropped, so
    /// the two cover the same sites by construction. A second list would drift,
    /// and a search that under-reports where the rename over-reaches is the
    /// worst way for it to do that.
    #[test]
    fn the_reporting_form_covers_the_same_sites_as_the_rename() {
        let renaming = MethodRename {
            method: "Account#display_name".into(),
            rename: Some("full_name".into()),
        };
        let reporting = method_notation("Account#display_name").expect("notation");

        let (a, b) = (renaming.expand(), reporting.expand());
        assert_eq!(a.len(), b.len());
        for (r, f) in a.iter().zip(&b) {
            assert_eq!(r.pattern, f.pattern);
            assert_eq!(r.scope.inside, f.scope.inside);
            assert_eq!(r.scope.singleton, f.scope.singleton);
            assert!(r.rewrite.is_some(), "a rename proposes an edit");
            assert!(f.rewrite.is_none(), "a report proposes none");
        }
    }

    /// `#name` is the same question with no class to pin it to, so the rules
    /// that need one are exactly the ones it does not get.
    #[test]
    fn a_classless_method_notation_drops_the_scoped_rules() {
        let rules = method_notation("#display_name").expect("notation").expand();
        assert!(!rules.is_empty());
        assert!(
            rules.iter().all(|r| r.scope.inside.is_none()),
            "nothing to scope by"
        );
        assert!(
            rules.iter().any(|r| r.pattern == "$R.display_name(*$A)"),
            "explicit-receiver calls still covered"
        );
    }

    /// No call-site rule is written in the *no-argument* shape.
    ///
    /// `$R.display_name` is a call that passes nothing, so every call that
    /// passed something was reported as residue instead of renamed -- and for a
    /// method with a required argument that is every call site there is. Stated
    /// over the whole expansion rather than one index, because the previous
    /// version of this test asserted on `rules[1]` while the dispatcher and
    /// implicit-self rules had the same hole.
    #[test]
    fn every_call_rule_admits_an_argument_list() {
        for method in ["Account#display_name", "Account.display_name"] {
            let rules = MethodRename {
                method: method.into(),
                rename: Some("full_name".into()),
            }
            .expand();
            for rule in rules
                .iter()
                // The writer and operator-assignment rules take no argument
                // list: `w.label = v` carries a single assigned value, which
                // `$V` already binds whole.
                .filter(|r| r.pattern.starts_with("$R.") && !r.pattern.contains("= $V"))
            {
                assert!(
                    rule.pattern.contains("*$A"),
                    "{method}: `{}` cannot reach a call with arguments",
                    rule.pattern
                );
            }
            // And the implicit-self rule, which is the largest receiver bucket.
            let implicit = rules.last().expect("an implicit-self rule");
            assert!(implicit.pattern.contains("*$A"), "{}", implicit.pattern);
        }
    }

    /// Ruby's own notation, expanded.
    #[test]
    fn method_notation_expands_to_a_rule_set() {
        let rename = MethodRename {
            method: "Account#display_name".into(),
            rename: Some("full_name".into()),
        };
        let rules = rename.expand();
        assert_eq!(rules[0].pattern, "def display_name(*$P); $B; end");
        assert_eq!(rules[0].scope.inside.as_deref(), Some("Account"));
        assert_eq!(rules[1].pattern, "$R.display_name(*$A)");
        assert_eq!(rules[1].constraints["$R"].kind, Some(Kind::Instance));

        // A literal name handed to a dispatcher is the same call in another
        // spelling, and the same receiver constraint decides it.
        let patterns: Vec<&str> = rules.iter().map(|r| r.pattern.as_str()).collect();
        assert!(
            patterns.contains(&"$R.$SEND(:display_name, *$A)"),
            "{patterns:?}"
        );
        assert!(
            patterns.contains(&"$R.$SEND(\"display_name\", *$A)"),
            "{patterns:?}"
        );
        for rule in rules.iter().filter(|r| r.pattern.contains("$SEND")) {
            assert!(
                rule.constraints["$SEND"]
                    .name
                    .as_ref()
                    .is_some_and(|n| n.iter().any(|m| m == "public_send")),
                "a dispatcher rule must say which dispatchers it means"
            );
            assert_eq!(rule.constraints["$R"].kind, Some(Kind::Instance));
        }

        // Implicit self is last, and reaches only inside the class.
        let implicit = rules.last().expect("an implicit-self rule");
        assert_eq!(implicit.pattern, "display_name(*$A)");
        assert_eq!(implicit.scope.inside.as_deref(), Some("Account"));
    }

    /// The dot form names a class method, and its definition is on the
    /// singleton -- a different method from the `#` form entirely.
    #[test]
    fn the_dot_form_targets_class_methods() {
        let rename = MethodRename {
            method: "Account.display_name".into(),
            rename: Some("full_name".into()),
        };
        let rules = rename.expand();
        assert_eq!(rules[0].pattern, "def self.display_name(*$P); $B; end");
        // The same method spelled the other way: `class << self` puts an
        // ordinary-looking `def` in singleton context, and without this rule a
        // `.` rename missed the definition while a `#` rename rewrote it.
        assert_eq!(rules[1].pattern, "def display_name(*$P); $B; end");
        assert_eq!(rules[1].scope.singleton, Some(true));

        let calls = rules
            .iter()
            .find(|r| r.pattern.starts_with("$R."))
            .expect("a call-site rule");
        assert_eq!(calls.constraints["$R"].kind, Some(Kind::Class));

        let implicit = rules.last().expect("an implicit-self rule");
        assert_eq!(
            implicit.scope.singleton,
            Some(true),
            "a class-method rename reaches implicit self only in singleton context"
        );
    }

    /// Every pattern the notation builds has to be Ruby, whatever the class is
    /// called.
    ///
    /// `def {class}.{name}` is a syntax error for a constant path -- Ruby's
    /// singleton receiver is a variable reference -- so a namespaced `.`
    /// designator killed all three verbs at exit 3, after announcing the right
    /// reading. Asserted over every rule rather than the one that was wrong,
    /// since "the patterns parse" is the property, not "this index parses".
    #[test]
    fn every_pattern_the_notation_builds_is_ruby() {
        for method in [
            "Bar.connection",
            "Foo::Bar.connection",
            "Foo::Bar#connection",
        ] {
            let rules = MethodRename {
                method: method.into(),
                rename: Some("link".into()),
            }
            .expand();
            for rule in &rules {
                for source in [&rule.pattern].into_iter().chain(rule.rewrite.as_ref()) {
                    // Through `prepare`, which is the only form the engine ever
                    // parses: metavariables become placeholder identifiers, and
                    // anything still unparseable is unparseable Ruby.
                    let prepared =
                        crate::pattern::prepare::prepare_with(source, &rule.constant_captures())
                            .unwrap_or_else(|e| panic!("{method}: `{source}`: {e}"));
                    let parsed = ruby_prism::parse(prepared.source.as_bytes());
                    assert_eq!(parsed.errors().count(), 0, "{method}: `{source}`");
                }
            }
        }
    }

    /// The `#` form must not reach a definition inside `class << self`.
    ///
    /// Left unconstrained, the definition rule matched it -- an instance rename
    /// rewriting a class method, from a node identical to the one it wanted.
    #[test]
    fn the_hash_form_stays_out_of_the_singleton() {
        let rename = MethodRename {
            method: "Account#display_name".into(),
            rename: Some("full_name".into()),
        };
        let rules = rename.expand();
        assert_eq!(rules[0].pattern, "def display_name(*$P); $B; end");
        // Every scoped rule, not just the first. Asserting on `rules[0]` alone
        // is how the macro rules shipped unguarded for a release: they are
        // rules 5-9, and the round-trip property test passes on their wrong
        // output because the wrong rewrite is reversible.
        for rule in rules.iter().filter(|r| r.scope.inside.is_some()) {
            assert_eq!(
                rule.scope.singleton,
                Some(false),
                "an instance rename must decline `class << self`: {}",
                rule.pattern
            );
        }
    }

    /// The same `attr_accessor :display_name` defines `Account#display_name` in
    /// the class body and `Account.display_name` in `class << self`. A rule
    /// scoped to a class that leaves `singleton:` open therefore claims both,
    /// and one of the two is always the wrong method. `def self.x` is the one
    /// exemption: it names its own receiver, so the source says which table.
    #[test]
    fn every_class_scoped_rule_states_which_method_table_it_means() {
        for method in ["Account#display_name", "Account.display_name"] {
            let rules = MethodRename {
                method: method.into(),
                rename: Some("full_name".into()),
            }
            .expand();
            for rule in rules
                .iter()
                .filter(|r| r.scope.inside.is_some() && !r.pattern.contains("def self."))
            {
                assert!(
                    rule.scope.singleton.is_some(),
                    "{method} leaves the method table open: {}",
                    rule.pattern
                );
            }
        }
    }

    #[test]
    fn a_rule_file_may_hold_a_set() {
        let dir = std::env::temp_dir().join("rwr-rule-set");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("set.yml");
        std::fs::write(
            &path,
            "- match: def display_name; $B; end\n  rewrite: def full_name; $B; end\n- match: $R.display_name\n  rewrite: $R.full_name\n",
        )
        .expect("write");
        let rules = load_all(path.to_str().expect("utf8"), None).expect("rule set");
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[1].pattern, "$R.display_name");
    }

    /// Findings report under their rule's id, so rules sharing one must agree
    /// on `review:`; rules that name themselves apart need not.
    #[test]
    fn rules_sharing_an_id_agree_on_review() {
        let set = |second: &str| {
            parse(
                &format!("- review: why\n  match: a($X)\n- {second}match: b($X)\n"),
                "t",
                "t",
            )
        };
        assert!(set("review: why\n  ").is_ok());
        assert!(set("").is_err_and(|e| e.to_string().contains("review")));
        assert!(set("id: other\n  ").is_ok());
    }

    #[test]
    fn constraints_are_parsed() {
        let dir = std::env::temp_dir().join("rwr-rule-where");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("w.yml");
        std::fs::write(
            &path,
            "match: $R.$SEL { |$P| $B }.first\nwhere:\n  $SEL:\n    name: [select, find_all]\nrewrite: $R.detect { |$P| $B }\n",
        )
        .expect("write");
        let rule = load(path.to_str().expect("utf8"), None).expect("rule");
        let names = rule.constraints["$SEL"].name.as_ref().expect("names");
        assert_eq!(names, &["select", "find_all"]);
    }

    #[test]
    fn a_directory_loads_as_a_pack() {
        let dir = std::env::temp_dir().join("rwr-pack");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("style")).expect("temp dir");
        std::fs::write(
            dir.join("style/return-nil.yml"),
            "match: return nil\nrewrite: return\n",
        )
        .expect("write");
        std::fs::write(dir.join("a.yaml"), "match: foo\nrewrite: bar\n").expect("write");
        // Not a rule file, and must be ignored rather than fail the load.
        std::fs::write(dir.join("README.md"), "notes\n").expect("write");

        let rules = load_all(dir.to_str().expect("utf8"), None).expect("pack");
        let ids: Vec<&str> = rules.iter().filter_map(|r| r.id.as_deref()).collect();
        // Path order, so a pack applies the same way everywhere.
        assert_eq!(ids, ["a", "style/return-nil"]);
    }

    /// A rule that names itself keeps that name, whatever file it came from.
    #[test]
    fn a_declared_id_wins_over_the_path() {
        let dir = std::env::temp_dir().join("rwr-pack-id");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(
            dir.join("whatever.yml"),
            "id: style/return-nil\nmatch: return nil\nrewrite: return\n",
        )
        .expect("write");
        let rules = load_all(dir.to_str().expect("utf8"), None).expect("pack");
        assert_eq!(rules[0].id.as_deref(), Some("style/return-nil"));
    }

    /// Silently skipping an unparseable rule is the same failure as silently
    /// dropping an edit: the pack would look like it ran.
    #[test]
    fn a_malformed_rule_fails_the_pack() {
        let dir = std::env::temp_dir().join("rwr-pack-bad");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(dir.join("ok.yml"), "match: return nil\nrewrite: return\n").expect("write");
        std::fs::write(dir.join("bad.yml"), "nonsense: true\n").expect("write");
        assert!(load_all(dir.to_str().expect("utf8"), None).is_err());
    }

    #[test]
    fn an_empty_directory_says_so() {
        let dir = std::env::temp_dir().join("rwr-pack-empty");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let err = load_all(dir.to_str().expect("utf8"), None).expect_err("empty");
        assert!(matches!(err, RuleError::EmptyPack { .. }));
    }

    #[test]
    fn a_rule_file_is_parsed() {
        let dir = std::env::temp_dir().join("rwr-rule-test");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("r.yml");
        std::fs::write(&path, "match: return nil\nrewrite: return\n").expect("write");
        let rule = load(path.to_str().expect("utf8"), None).expect("file rule");
        assert_eq!(rule.pattern, "return nil");
        assert_eq!(rule.rewrite.as_deref(), Some("return"));
    }
}
