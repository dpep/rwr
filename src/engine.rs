//! The evaluator: a rule set applied to one source.
//!
//! Split out of `cli::cmd_apply` so that `check`, `rewrite` and `test` share
//! one code path rather than growing parallel ones. A fixture that ran through
//! a second, simpler evaluator would test something other than what ships --
//! which is the drift the fixtures exist to catch, arriving through the back
//! door.
//!
//! What stays in `cli`: walking, reading, `--diff` resolution, templates,
//! unsafe/ruby gating, writing, reporting, exit codes. What lives here is the
//! part that would be identical if the source came from a file, a fixture, or
//! a pipe.

use crate::pattern::{matcher, prefilter, prepare};
use crate::profile;
use crate::residue;
use crate::rewrite;
use crate::rule;
use crate::rule::Constraint;
use crate::source;
use serde::Serialize;
use std::collections::HashMap;

/// An occurrence a rule could not account for.
#[derive(Debug, Serialize, Clone)]
pub(crate) struct Residue {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) col: usize,
    pub(crate) context: residue::Context,
    /// The rule whose name this occurrence is, when the run has named rules.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rule: Option<String>,
    pub(crate) text: String,
}

/// A match of a rule that proposes no edit.
#[derive(Debug, Serialize, Clone)]
pub(crate) struct Finding {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) col: usize,
    /// The site's own bytes. `find` reports a finding the same way it reports a
    /// pattern match, and a row that sometimes carries offsets and sometimes
    /// does not is a row a consumer cannot rely on.
    pub(crate) byte_start: usize,
    pub(crate) byte_end: usize,
    pub(crate) rule: String,
    pub(crate) note: String,
    pub(crate) text: String,
    /// What resolved the receiver, when it was not the visible code. Present
    /// only as `"signature"`, because a signature is the one source rwr trusts
    /// over what the body plainly does and cannot itself check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) via: Option<&'static str>,
    /// `ruby` or `python`, as on a `find` row.
    pub(crate) lang: &'static str,
}

/// Record a finding once per rule and site: rules sharing an id are one rule in
/// several spellings, and two of them can match the same site.
pub(crate) fn record(flagged: &mut Vec<Finding>, finding: Finding) {
    let site = |f: &Finding| (f.byte_start, f.byte_end);
    if !flagged
        .iter()
        .any(|f| f.rule == finding.rule && site(f) == site(&finding))
    {
        flagged.push(finding);
    }
}

/// A site a rule would rewrite, with somewhere to point.
///
/// The per-file count answers "how much"; a CI annotation needs "where", and
/// `changed` carried only the first.
#[derive(Debug, Serialize, Clone)]
pub(crate) struct Rewrite {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) col: usize,
    /// The last line the site occupies. A suggestion replaces whole lines, and a
    /// multi-line rewrite needs both ends.
    pub(crate) end_line: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rule: Option<String>,
    /// The rule's own one-liner. A reviewer reading an annotation wants to know
    /// what the rule is *for*, which the rule already says and the report was
    /// throwing away.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) note: Option<String>,
    /// What lines `line..=end_line` become -- the body of a `suggestion` block.
    pub(crate) replacement: String,
}

/// A site the pattern matched, then a constraint declined -- as reported.
///
/// Field names follow the standing contract: `file`, `line`, `rule` mean what
/// they mean everywhere else.
#[derive(Debug, Serialize, Clone)]
pub(crate) struct Rejection {
    pub(crate) file: String,
    pub(crate) line: usize,
    pub(crate) col: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rule: Option<String>,
    /// Which capture was refused. Absent for a scope miss, which is about the
    /// match as a whole.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) capture: Option<String>,
    /// Which predicate declined it: `name`, `type`, `is`, `contains`, `length`,
    /// `same_name_as`, `inside`, `singleton`, or `rule-bug`.
    pub(crate) constraint: &'static str,
    /// What it wanted, and what it saw.
    pub(crate) detail: String,
    /// The source text of the refused binding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bound: Option<String>,
}

/// A prepared rule set, ready to apply to any number of sources.
///
/// Everything checkable before a source is read is checked in [`Engine::new`]:
/// a rule that is wrong should say so once, not run clean and do the wrong
/// amount of work on every file.
pub(crate) struct Engine {
    rules: Vec<rule::Rule>,
    prepareds: Vec<prepare::Prepared>,
    /// Sub-patterns for `contains:`, prepared once per rule rather than per
    /// candidate match -- preparing is a parse-and-retry loop.
    contained: Vec<HashMap<String, prepare::Prepared>>,
    /// One filter per rule. Checked disjunctively to decide whether to read a
    /// file at all, and individually inside the scan so a ten-rule pack does
    /// not walk every file's tree ten times.
    filters: Vec<prefilter::Filter>,
    /// Whether this run claims completeness at all. Residue applies only where
    /// the rule set moves a *definition* (D7 as amended twice): a set that only
    /// rewrites call sites leaves every name it did not touch working, so it
    /// has nothing to be incomplete about.
    claims_completeness: bool,
    /// Whether this run *moves* a definition rather than only reporting one.
    ///
    /// The discriminator for an atomic edit: a renamed definition and its call
    /// sites are one edit, so accepting part of it produces code that does not
    /// run. A rule that rewrites without moving a definition -- `return nil` ->
    /// `return` -- has independent sites, which is exactly what a directive is
    /// for. Same per-rule answer as `claims_completeness`, narrowed to the rules
    /// that write, because residue exists for precisely the reason this does.
    renames_a_definition: bool,
    /// Per rule, whether *that* rule moves a definition.
    ///
    /// `renames_a_definition` is this vector's disjunction, which is the right
    /// question for "may this run be split at all". It is the wrong one for
    /// "did this run move the definition it was renaming": a rule set holding a
    /// definition rule and a call rule would answer yes on the call rule's hits
    /// alone. D122 needs the per-rule answer, so it is kept rather than folded
    /// away.
    moves_definition: Vec<bool>,
    /// A rule set that names no class cannot tell `Account#display_name` from
    /// `Company#display_name`, so its matches are tallied by resolved receiver.
    unnarrowed: bool,
    /// The class the rule set is about, when it names one.
    anchor: Option<String>,
    /// Per rule, the identifiers its template introduces.
    introduced: Vec<Vec<String>>,
    /// The instance variables the rule set renames behind an `attr_*`, with
    /// the class each rename is anchored on (D149).
    ivars: Vec<(String, rule::Backing)>,
    /// The `attr_*` names in `class << self` a class-method rename moves, whose
    /// class-level variable rwr does not carry.
    class_ivars: Vec<(String, rule::Backing)>,
}

/// The local variables a scope declares, with the byte range it covers.
///
/// Prism keeps a local table on every node that opens a scope. It is derived
/// rather than written, so it is deliberately not part of equality (D73) -- but
/// it is exactly the right answer to "is this name already taken here".
fn scopes(parsed: &ruby_prism::ParseResult<'_>) -> Vec<(usize, usize, Vec<String>)> {
    let mut out = Vec::new();
    let mut stack = vec![crate::pattern::generated::dup(&parsed.node())];
    while let Some(node) = stack.pop() {
        let locals = match &node {
            ruby_prism::Node::DefNode { .. } => node.as_def_node().map(|n| {
                n.locals()
                    .iter()
                    .map(|l| String::from_utf8_lossy(l.as_slice()).into_owned())
                    .collect::<Vec<_>>()
            }),
            ruby_prism::Node::BlockNode { .. } => node.as_block_node().map(|n| {
                n.locals()
                    .iter()
                    .map(|l| String::from_utf8_lossy(l.as_slice()).into_owned())
                    .collect::<Vec<_>>()
            }),
            ruby_prism::Node::ProgramNode { .. } => node.as_program_node().map(|n| {
                n.locals()
                    .iter()
                    .map(|l| String::from_utf8_lossy(l.as_slice()).into_owned())
                    .collect::<Vec<_>>()
            }),
            _ => None,
        };
        if let Some(locals) = locals
            && !locals.is_empty()
        {
            let at = node.location();
            out.push((at.start_offset(), at.end_offset(), locals));
        }
        stack.extend(crate::pattern::generated::children(&node));
    }
    // Innermost first, so the first range containing an offset is its scope.
    out.sort_by_key(|(start, end, _)| (end - start, *start));
    out
}

/// Whether `name` is already a local where `offset` sits.
fn shadowed(scopes: &[(usize, usize, Vec<String>)], offset: usize, name: &str) -> bool {
    scopes
        .iter()
        .filter(|(start, end, _)| offset >= *start && offset < *end)
        .any(|(_, _, locals)| locals.iter().any(|l| l == name))
}

/// Why this source cannot take the rename of `@name` behind an `attr_*`, if it
/// cannot (D149), as the offset to report and the reason.
///
/// Three ways, each a variable the rename could neither move nor leave: the new
/// name is already a variable of an instance the rename covers, so the two would
/// merge; the old one is an assignment target (`@a, @b =`, `rescue =>`),
/// which no template can rewrite; or it is used where the code also runs on instances outside the
/// rename -- an ancestor, or a module included beyond it.
fn ivar_conflict(
    root: &ruby_prism::Node<'_>,
    class: &str,
    backing: &rule::Backing,
    hierarchy: &crate::hierarchy::Hierarchy,
) -> Option<(usize, String)> {
    use matcher::SelfIs;
    let old = format!("@{}", backing.name);
    let new = format!("@{}", backing.new);
    let mut found: Option<(usize, String)> = None;
    // The fourth element is the superclass of the innermost `Class.new(X) do`
    // block, a subclass with no class keyword for `scope` to name.
    let mut stack = vec![(
        crate::pattern::generated::dup(root),
        Vec::<String>::new(),
        SelfIs::Body,
        None::<String>,
    )];
    while let Some((node, scope, self_is, anonymous)) = stack.pop() {
        let lexical = matcher::enclosing_class(&scope);
        // `instance_variable_set(:@dimension, ...)` names the new variable as
        // surely as `@dimension` does.
        let named = residue::instance_variable_name(&node)
            .map(<[u8]>::to_vec)
            .or_else(|| {
                let literal = match &node {
                    ruby_prism::Node::SymbolNode { .. } => {
                        node.as_symbol_node().map(|s| s.unescaped().to_vec())
                    }
                    ruby_prism::Node::StringNode { .. } => {
                        node.as_string_node().map(|s| s.unescaped().to_vec())
                    }
                    _ => None,
                };
                literal.filter(|l| l == new.as_bytes())
            });
        if let Some(name) = named.as_deref()
            // A class body's or class method's `@name` is the class object's.
            && matches!(self_is, SelfIs::Instance | SelfIs::Unknown)
            && let Some(here) = anonymous.clone().or_else(|| lexical.clone())
        {
            let covered = hierarchy.same_class(&here, class)
                || hierarchy.descends_from(&here, class)
                || hierarchy.may_rename_into(&here, class);
            let beyond = !covered && hierarchy.reaches_beyond(&here, class);
            // The anchor is a module: its `attr_*` defines the method on `here`
            // too, and the rename does not follow it there.
            let includer = !covered && !beyond && hierarchy.includes(&here, class);
            let reason = if name == new.as_bytes() && (covered || beyond || includer) {
                Some(format!(
                    "`{new}` is already an instance variable of {here}, so renaming `{old}` \
                     to it would merge the two"
                ))
            } else if name == old.as_bytes()
                && anonymous.is_some()
                && (covered || beyond || includer)
                // Inside a covered class body it is already `instance_variable`
                // residue.
                && !lexical.as_deref().is_some_and(|l| {
                    hierarchy.same_class(l, class) || hierarchy.descends_from(l, class)
                })
            {
                Some(format!(
                    "`{old}` is used in a `Class.new({here})` block, a subclass rwr cannot \
                     name, so it can neither move nor stay"
                ))
            } else if name == old.as_bytes() && includer {
                Some(format!(
                    "`{old}` is also used by {here}, which includes {class} itself or through an \
                     ancestor; rwr does not \
                     carry the rename into the classes that include a module, so it can \
                     neither move nor stay"
                ))
            } else if name == old.as_bytes() && beyond {
                Some(format!(
                    "`{old}` is also used by {here}, whose methods run on objects outside \
                     this rename, so it can neither move nor stay"
                ))
            } else if name == old.as_bytes()
                && covered
                && self_is == SelfIs::Instance
                && matches!(node, ruby_prism::Node::InstanceVariableTargetNode { .. })
            {
                Some(format!(
                    "`{old}` is an assignment target (`@a, @b =`, `rescue =>`), which rwr \
                     cannot rename; assign it on its own line and rerun"
                ))
            } else {
                None
            };
            let start = node.location().start_offset();
            if let Some(reason) = reason
                && found.as_ref().is_none_or(|(at, _)| start < *at)
            {
                found = Some((start, reason));
            }
        }
        let mut inner = scope.clone();
        if let Some(name) = matcher::scope_name_of(&node) {
            inner.push(name);
        }
        let inner_self = self_is.inside(&node);
        let inner_anonymous = match &node {
            ruby_prism::Node::ClassNode { .. } | ruby_prism::Node::ModuleNode { .. } => None,
            _ => anonymous_superclass(&node).or(anonymous),
        };
        for child in crate::pattern::generated::children(&node) {
            stack.push((child, inner.clone(), inner_self, inner_anonymous.clone()));
        }
    }
    found
}

/// Which `attr_*` the variable guard is about (D149).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Anchored {
    /// An instance-side `attr_*` in a class: only blocks on the class itself
    /// are this guard's; the rest is `ivar_conflict`'s.
    Class,
    /// An instance-side `attr_*` in a module.
    Module,
    /// An `attr_*` in a class's `class << self`.
    Singleton,
}

/// Whether the rename moves an instance method's `@name` written in `here`.
fn covers(here: &str, class: &str, hierarchy: &crate::hierarchy::Hierarchy) -> bool {
    hierarchy.same_class(here, class)
        || hierarchy.descends_from(here, class)
        || hierarchy.may_rename_into(here, class)
}

/// The first `@name` or `@new`, or literal `:@name` / `"@new"`, that the rename
/// of an `attr_*` neither moves, nor reports, nor can prove is another object's
/// variable (D149) -- as the offset to report and the reason.
///
/// Fail closed: a site is left alone only where the hierarchy shows that no
/// object running its code carries the anchor's variable.
fn unplaced_ivar(
    root: &ruby_prism::Node<'_>,
    class: &str,
    backing: &rule::Backing,
    anchored: Anchored,
    hierarchy: &crate::hierarchy::Hierarchy,
) -> Option<(usize, String)> {
    use crate::hierarchy::Owner;
    use matcher::SelfIs;
    let old = format!("@{}", backing.name);
    let new = format!("@{}", backing.new);
    let attr = match anchored {
        Anchored::Singleton => format!("{class}'s `class << self` `attr_*`"),
        _ => format!("{class}'s `attr_*`"),
    };
    let singleton = anchored == Anchored::Singleton;
    // Whose `self` code at this point runs with: a block's is the class it is
    // sent to, or else the code around it, unless the call rebinds it.
    let owner_of =
        |self_is: SelfIs, lexical: &Option<String>, block: &Option<Owner>| match (self_is, lexical)
        {
            (SelfIs::Instance, Some(c)) => Owner::Instance(c.clone()),
            // A top-level `def` is a private method of Object.
            (SelfIs::Instance, None) => Owner::Instance("Object".to_string()),
            (SelfIs::Body | SelfIs::Singleton, Some(c)) => Owner::Class(c.clone()),
            (SelfIs::Body | SelfIs::Singleton, None) => Owner::Main,
            (SelfIs::Unknown, _) => block.clone().unwrap_or(Owner::Unknown),
        };
    let mut found: Option<(usize, String)> = None;
    let mut keep = |start: usize, reason: String| {
        if found.as_ref().is_none_or(|(at, _)| start < *at) {
            found = Some((start, reason));
        }
    };
    // Per node: its lexical scope, `self`, whose `self` a block runs with, and
    // the owner a literal argument takes from its call.
    let mut stack = vec![(
        crate::pattern::generated::dup(root),
        Vec::<String>::new(),
        SelfIs::Body,
        None::<Owner>,
        None::<Owner>,
    )];
    while let Some((node, scope, self_is, block, argument_of)) = stack.pop() {
        let lexical = matcher::enclosing_class(&scope);
        let literal = match &node {
            ruby_prism::Node::SymbolNode { .. } => {
                node.as_symbol_node().map(|s| s.unescaped().to_vec())
            }
            ruby_prism::Node::StringNode { .. } => {
                node.as_string_node().map(|s| s.unescaped().to_vec())
            }
            _ => None,
        };
        let variable = residue::instance_variable_name(&node).map(<[u8]>::to_vec);
        let name = variable.clone().or(literal.clone());
        if let Some(name) = name
            && (name == old.as_bytes() || name == new.as_bytes())
        {
            let is_old = name == old.as_bytes();
            let in_covered = lexical
                .as_deref()
                .is_some_and(|l| covers(l, class, hierarchy));
            let owner = match (&variable, &argument_of) {
                (Some(_), _) => owner_of(self_is, &lexical, &block),
                (None, Some(owner)) => owner.clone(),
                (None, None) => Owner::Unknown,
            };
            let shown = String::from_utf8_lossy(&name).into_owned();
            let reason = match anchored {
                // Only a block that may run as the anchor's line; one in a
                // covered class body is `instance_variable` residue, and the
                // rest is `ivar_conflict`'s.
                Anchored::Class => match &owner {
                    Owner::Either(t)
                        if variable.is_some()
                            && self_is == SelfIs::Unknown
                            && !in_covered
                            && (hierarchy.descends_from(t, class)
                                || hierarchy.descends_from(class, t)) =>
                    {
                        Some(format!(
                            "`{shown}` is in a block that runs as {t} or one of its \
                             instances; rwr cannot carry the rename there, so it can neither \
                             move nor stay"
                        ))
                    }
                    _ => None,
                },
                Anchored::Module | Anchored::Singleton => {
                    // Moved, as an instance method's variable in a covered
                    // class; or reported, as a literal or a block's variable
                    // there.
                    let placed = !singleton
                        && is_old
                        && in_covered
                        && (variable.is_none()
                            || matches!(self_is, SelfIs::Instance | SelfIs::Unknown));
                    (!placed && hierarchy.shares_attr_variable(&owner, class, singleton)).then(
                        || match (&owner, is_old) {
                            (Owner::Unknown | Owner::Main, _) => format!(
                                "`{shown}` sits where rwr cannot tell whose `self` it is (a \
                                 call that rebinds it, or a literal handed to an object it \
                                 cannot name), so it may be the variable {attr} reads; the \
                                 rename can neither move it nor leave it"
                            ),
                            (Owner::Instance(c) | Owner::Class(c) | Owner::Either(c), true) => {
                                format!(
                                    "`{shown}` is used by {c}, whose objects share the variable \
                                     {attr} reads, and rwr does not carry the rename there; it \
                                     can neither move nor stay"
                                )
                            }
                            (Owner::Instance(c) | Owner::Class(c) | Owner::Either(c), false) => {
                                format!(
                                    "`{shown}` is already used by {c}, whose objects share the \
                                     variable {attr} reads, so renaming to it would merge the two"
                                )
                            }
                        },
                    )
                }
            };
            if let Some(reason) = reason {
                keep(node.location().start_offset(), reason);
            }
        }
        let mut inner = scope.clone();
        if let Some(name) = matcher::scope_name_of(&node) {
            inner.push(name);
        }
        let inner_self = self_is.inside(&node);
        let call = node.as_call_node();
        let receiver = call.as_ref().and_then(|c| c.receiver());
        let around = || match self_is {
            SelfIs::Unknown | SelfIs::Instance => block.clone(),
            SelfIs::Body | SelfIs::Singleton => {
                Some(lexical.clone().map_or(Owner::Main, Owner::Either))
            }
        };
        let inner_block = match &node {
            ruby_prism::Node::ClassNode { .. } | ruby_prism::Node::ModuleNode { .. } => None,
            ruby_prism::Node::LambdaNode { .. } => around(),
            _ => match &call {
                Some(c) if c.block().is_some() => {
                    let sent_to = receiver
                        .as_ref()
                        .and_then(matcher::qualified)
                        .filter(|n| !matches!(n.as_str(), "Class" | "Module" | "Struct" | "Data"));
                    match sent_to {
                        Some(n) => {
                            Some(Owner::Either(hierarchy.written_at(&n, lexical.as_deref())))
                        }
                        None if matcher::rebinds_self(&node) => None,
                        None => around(),
                    }
                }
                _ => block.clone(),
            },
        };
        // A literal handed to a call names a variable of the call's receiver.
        let arguments_owner = call.as_ref().map(|_| match &receiver {
            None | Some(ruby_prism::Node::SelfNode { .. }) => owner_of(self_is, &lexical, &block),
            Some(r) => matcher::qualified(r)
                .map(|n| Owner::Class(hierarchy.written_at(&n, lexical.as_deref())))
                .unwrap_or(Owner::Unknown),
        });
        let is_arguments = matches!(node, ruby_prism::Node::ArgumentsNode { .. });
        for child in crate::pattern::generated::children(&node) {
            let argument = if is_arguments {
                argument_of.clone()
            } else if matches!(child, ruby_prism::Node::ArgumentsNode { .. }) {
                arguments_owner.clone()
            } else {
                None
            };
            stack.push((
                child,
                inner.clone(),
                inner_self,
                inner_block.clone(),
                argument,
            ));
        }
    }
    found
}

/// `X` in `Class.new(X) do ... end`.
fn anonymous_superclass(node: &ruby_prism::Node<'_>) -> Option<String> {
    let call = node.as_call_node()?;
    if call.name().as_slice() != b"new" || call.block().is_none() {
        return None;
    }
    if matcher::qualified(&call.receiver()?).as_deref() != Some("Class") {
        return None;
    }
    let first = call.arguments()?.arguments().iter().next()?;
    matcher::qualified(&first)
}

/// Why this source cannot take the rename of an `attr_*` in `class << self`,
/// if it cannot, as the offset to report and the reason.
///
/// That macro reads the class object's `@name`, which rwr does not carry: where
/// the class or a subclass uses it, or the new name, outside an instance method,
/// the rename can neither move it nor leave it.
fn class_ivar_conflict(
    root: &ruby_prism::Node<'_>,
    class: &str,
    backing: &rule::Backing,
    hierarchy: &crate::hierarchy::Hierarchy,
) -> Option<(usize, String)> {
    use matcher::SelfIs;
    let old = format!("@{}", backing.name);
    let new = format!("@{}", backing.new);
    let mut found: Option<(usize, String)> = None;
    let mut stack = vec![(
        crate::pattern::generated::dup(root),
        Vec::<String>::new(),
        SelfIs::Body,
    )];
    while let Some((node, scope, self_is)) = stack.pop() {
        if let Some(name) = residue::instance_variable_name(&node)
            // An instance method's `@name` is another object's variable.
            && self_is != SelfIs::Instance
            && let Some(here) = matcher::enclosing_class(&scope)
            && (hierarchy.same_class(&here, class) || hierarchy.descends_from(&here, class))
        {
            let reason = if name == old.as_bytes() {
                Some(format!(
                    "`{old}` is {here}'s class-level variable, which the `attr_*` in \
                     `class << self` reads; rwr does not carry a class's own variable, so \
                     rename it by hand"
                ))
            } else if name == new.as_bytes() {
                Some(format!(
                    "`{new}` is already a class-level variable of {here}, so renaming the \
                     `attr_*` to it would merge the two"
                ))
            } else {
                None
            };
            let start = node.location().start_offset();
            if let Some(reason) = reason
                && found.as_ref().is_none_or(|(at, _)| start < *at)
            {
                found = Some((start, reason));
            }
        }
        let mut inner = scope.clone();
        if let Some(name) = matcher::scope_name_of(&node) {
            inner.push(name);
        }
        let inner_self = self_is.inside(&node);
        for child in crate::pattern::generated::children(&node) {
            stack.push((child, inner.clone(), inner_self));
        }
    }
    found
}

/// Whether a source activates any of `modules` with `using`.
///
/// A refinement is inert until a file says so, which is exactly what makes it
/// different from an `include`: the same call means different things in two
/// files, and only this call tells them apart.
fn activates(parsed: &ruby_prism::ParseResult<'_>, modules: &[String]) -> Option<String> {
    let mut stack = vec![crate::pattern::generated::dup(&parsed.node())];
    while let Some(node) = stack.pop() {
        if let Some(call) = node.as_call_node()
            && call.name().as_slice() == b"using"
            && let Some(arguments) = call.arguments()
            && let Some(named) = arguments.arguments().iter().next()
            && let Some(name) = crate::hierarchy::constant_name(&named)
            && modules.contains(&name)
        {
            return Some(name);
        }
        stack.extend(crate::pattern::generated::children(&node));
    }
    None
}

/// What the rules need to know about the wider program.
///
/// Built from whatever sources it is handed: for `check` that is the walked
/// repository, for a fixture it is the snippet itself. A snippet is a file, so
/// a rule needing a class or a signature says so in its own source rather than
/// being handed a synthetic one.
#[derive(Default)]
pub(crate) struct Context {
    hierarchy: crate::hierarchy::Hierarchy,
    sigs: crate::sigs::Signatures,
}

impl Context {
    /// A finding's `via`: `"signature"` when a signature resolved its receiver.
    pub(crate) fn via(&self, hit: &matcher::Match<'_>) -> Option<&'static str> {
        matcher::rests_on_signature(hit, &self.hierarchy, &self.sigs).then_some("signature")
    }
    /// Whether any signature was read, which a rejection's detail mentions.
    pub(crate) fn has_signatures(&self) -> bool {
        !self.sigs.is_empty()
    }
}

/// Restricting a scan to the lines a change touched.
#[derive(Clone, Copy)]
pub(crate) struct Only<'a> {
    pub(crate) changed: &'a crate::diff::Changed,
    pub(crate) absolute: &'a std::path::Path,
}

/// A site whose write reached past the lines the scope named.
///
/// Not a mistake -- you cannot rewrite half an expression, so an atomic site
/// named on one of its lines is written on all of them. Not silent either: a
/// run told to stay inside a diff, that then edits a line the diff never
/// carried, has to say so, or "restricted to the lines this change touched" is
/// not literally true. Principle 3 -- the account of what rwr did beyond what
/// was asked is the product, not a diagnostic -- so it is never behind a flag.
#[derive(Debug, Serialize, Clone)]
pub(crate) struct Widened {
    pub(crate) file: String,
    pub(crate) line: usize,
    /// The last line the write reaches.
    pub(crate) last: usize,
}

/// The bytes rwr is accountable for at one site -- the unit a scope decides on.
///
/// D15 settled that the *conflict* unit is the edit range rather than the match
/// range; scoping asks the same question and gets the same answer (D105). A
/// rename's match is the whole `def ... end`, so scoping on the match span let
/// an edit ten lines into a body pull the signature into scope and rewrite it.
///
/// A rule that proposes no rewrite writes nothing, and what it is accountable
/// for is what it *reports*: the whole matched span, which is what its finding
/// carries as `byte_start`/`byte_end`.
///
/// `None` is a site the rule leaves untouched -- no bytes, so no scope holds it.
pub(crate) fn accountable_span(
    hit: &matcher::Match<'_>,
    pattern_root: &ruby_prism::Node<'_>,
    prepared: &prepare::Prepared,
    template: Option<&str>,
    source: &[u8],
    constants: &[String],
) -> Option<(usize, usize)> {
    let Some(template) = template else {
        return Some(rewrite::effective_range(&hit.node));
    };
    match rewrite::plan(
        std::slice::from_ref(hit),
        pattern_root,
        prepared,
        template,
        source,
        constants,
    ) {
        Ok(planned) => planned
            .edits
            .iter()
            .map(|e| (e.start, e.end))
            .reduce(|(a, b), (c, d)| (a.min(c), b.max(d))),
        // No edit range to scope by. The matched span is the superset the old
        // behaviour used, so the site survives and the run's own plan reports
        // the refusal -- dropping it here would turn one into silence.
        Err(_) => Some(rewrite::effective_range(&hit.node)),
    }
}

/// What one source had to say.
pub(crate) enum ScanOutcome {
    /// The source did not parse. `check` skips it; a fixture must fail rather
    /// than pass every negative assertion vacuously.
    Unparseable,
    /// Nothing matched and nothing was left unaccounted for.
    Quiet,
    /// An edit could not be made safely. One refusal declines this source and
    /// is reported, rather than aborting work already proven safe elsewhere
    /// (DESIGN.md section 4).
    Refused(Refusal),
    Scanned(Box<Scanned>),
}

/// Why a source was declined, and the line it names when it names one.
#[derive(Debug, Clone)]
pub(crate) struct Refusal {
    pub line: Option<usize>,
    pub reason: String,
}

impl Refusal {
    /// A refusal about the file as a whole, which names no line.
    pub(crate) fn whole(reason: String) -> Self {
        Refusal { line: None, reason }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

/// A source the rule set had something to say about.
#[derive(Default)]
pub(crate) struct Scanned {
    pub(crate) sites: usize,
    /// Why candidates were declined. Empty unless `-e` asked.
    pub(crate) rejections: Vec<Rejection>,
    /// Findings a `# rwr:ignore` directive accepted.
    pub(crate) suppressed: Vec<crate::suppress::Suppressed>,
    /// Directives that accepted nothing -- stale debt, reported unconditionally.
    pub(crate) stale: Vec<crate::suppress::Stale>,
    /// Directives naming a rule this run does not have, so they silenced
    /// nothing and rwr cannot say whether the finding is still live.
    pub(crate) unknown: Vec<crate::suppress::Unknown>,
    /// Directives naming no rule, which cannot be audited.
    pub(crate) malformed: Vec<crate::suppress::Malformed>,
    /// Classes this source's matched receivers resolved to, for the
    /// cross-class warning. Empty unless the rule set edits and narrows by
    /// none.
    pub(crate) spread: Vec<String>,
    pub(crate) flagged: Vec<Finding>,
    /// Edits per rule, positionally. Attribution is per source because that is
    /// where the work happened; totals aggregate from it.
    pub(crate) by_rule: Vec<usize>,
    /// Where each rewritten site sits.
    pub(crate) rewrites: Vec<Rewrite>,
    pub(crate) rewritten: Option<String>,
    pub(crate) residue: Vec<Residue>,
    /// Matches a wider edit covered. Non-zero means a rerun makes further
    /// progress, which is the retryable outcome rather than a failure (D15).
    pub(crate) deferred: usize,
    /// Sites whose write reached past the lines the scope named. Empty unless
    /// the run was scoped at all.
    pub(crate) widened: Vec<Widened>,
}

impl Engine {
    pub(crate) fn new(rules: Vec<rule::Rule>) -> Result<Self, String> {
        let contained: Vec<HashMap<String, prepare::Prepared>> = rules
            .iter()
            .map(rule::Rule::contained)
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;

        let mut prepareds = Vec::with_capacity(rules.len());
        for r in &rules {
            let p = prepare::prepare_with(&r.pattern, &r.constant_captures())
                .map_err(|e| e.to_string())?;
            // Scoped so the parse's borrow of `p` ends before it moves.
            let single = {
                let parsed = ruby_prism::parse(p.source.as_bytes());
                matcher::pattern_root(&parsed.node()).is_some()
            };
            if !single {
                return Err(format!(
                    "a pattern must be a single expression: {}",
                    r.pattern
                ));
            }
            r.validate(&p).map_err(|e| e.to_string())?;
            prepareds.push(p);
        }

        let defines: Vec<bool> = rules
            .iter()
            .zip(&prepareds)
            .map(|(rule, prepared)| {
                let parsed = ruby_prism::parse(prepared.source.as_bytes());
                matcher::pattern_root(&parsed.node()).is_some_and(|root| {
                    residue::defines_a_method(&root, prepared, &rule.constraints)
                })
            })
            .collect();
        let claims_completeness = defines.iter().any(|d| *d);
        // Derived from the same per-rule answer as completeness rather than
        // asked again, because they are the same question: a set that moves a
        // definition is a set whose sites reference each other.
        // A `def` rewrite that keeps the method's name and receiver changes
        // the definition in place; nothing calls a name that went away.
        let moves_definition: Vec<bool> = rules
            .iter()
            .zip(&prepareds)
            .zip(&defines)
            .map(|((rule, prepared), defines)| {
                *defines
                    && rule.rewrite.as_deref().is_some_and(|template| {
                        let kept = def_name(prepared).is_some_and(|name| {
                            prepare::prepare_with(template, &rule.constant_captures())
                                .ok()
                                .and_then(|t| def_name(&t))
                                == Some(name)
                        });
                        !kept
                    })
            })
            .collect();
        let renames_a_definition = moves_definition.iter().any(|d| *d);
        let unnarrowed = !rules
            .iter()
            .any(|r| r.constraints.values().any(Constraint::narrows_by_receiver));
        // Identifiers a rewrite brings in that the pattern did not have. If one
        // of them is already a local where the edit lands, the rewrite produces
        // a name collision -- `full_name = full_name` -- which parses, runs, and
        // means something else entirely.
        let introduced: Vec<Vec<String>> = rules
            .iter()
            .map(|r| {
                let Some(template) = r.rewrite.as_deref() else {
                    return Vec::new();
                };
                // `@dimension` is not the local `dimension`; its collisions
                // are `ivar_conflict`'s.
                if r.scope.backing.is_some() {
                    return Vec::new();
                }
                let had = prefilter::required(&r.pattern);
                prefilter::required(template)
                    .into_iter()
                    .filter(|name| !had.contains(name))
                    .collect()
            })
            .collect();

        let filters: Vec<prefilter::Filter> = rules
            .iter()
            .zip(&prepareds)
            .map(|(rule, prepared)| {
                let parsed = ruby_prism::parse(prepared.source.as_bytes());
                match matcher::pattern_root(&parsed.node()) {
                    Some(root) => {
                        prefilter::Filter::for_pattern(&root, prepared, &rule.constraints)
                    }
                    // Unreachable: the loop above refuses a pattern that is not
                    // one expression. Filtering nothing is the safe reading.
                    None => prefilter::Filter::new(&[], &[]),
                }
            })
            .collect();

        let anchor = rules.iter().find_map(rule::Rule::class_anchor);
        let mut ivars: Vec<(String, rule::Backing)> = Vec::new();
        for r in &rules {
            // Nothing to collide with or split when nothing is renamed.
            if let (Some(backing), Some(class)) = (&r.scope.backing, &r.scope.inside)
                && r.rewrite.is_some()
                && backing.name != backing.new
                && !ivars
                    .iter()
                    .any(|(c, b)| c == class && b.name == backing.name)
            {
                ivars.push((class.clone(), backing.clone()));
            }
        }
        // The `class << self` macro rule of a class-method rename.
        let class_ivars: Vec<(String, rule::Backing)> = rules
            .iter()
            .filter(|r| r.scope.singleton == Some(true) && r.rewrite.is_some())
            .filter_map(|r| {
                let backing = r.constraints.get("$MACRO")?.renames_attr.clone()?;
                (backing.name != backing.new).then(|| (r.scope.inside.clone(), backing))
            })
            .filter_map(|(class, backing)| Some((class?, backing)))
            .collect();
        Ok(Engine {
            anchor,
            introduced,
            ivars,
            class_ivars,
            rules,
            prepareds,
            contained,
            filters,
            claims_completeness,
            renames_a_definition,
            moves_definition,
            unnarrowed,
        })
    }

    pub(crate) fn rules(&self) -> &[rule::Rule] {
        &self.rules
    }

    /// Each rule beside its prepared pattern, for a caller that drives its own
    /// scan -- the ERB pass, whose per-rule re-translation and offset mapping
    /// make it a different data flow rather than another `scan` caller.
    pub(crate) fn prepared(&self) -> impl Iterator<Item = (&rule::Rule, &prepare::Prepared)> + '_ {
        self.rules.iter().zip(&self.prepareds)
    }

    /// The match criteria for one rule, built in one place so no caller can
    /// assemble them differently -- `scan` included, which overrides only
    /// `explain` and takes the rest from here.
    pub(crate) fn criteria<'a>(&'a self, index: usize, ctx: &'a Context) -> matcher::Criteria<'a> {
        matcher::Criteria {
            explain: false,
            constraints: &self.rules[index].constraints,
            contained: &self.contained[index],
            scope: &self.rules[index].scope,
            hierarchy: &ctx.hierarchy,
            sigs: &ctx.sigs,
        }
    }

    pub(crate) fn claims_completeness(&self) -> bool {
        self.claims_completeness
    }

    /// Whether this run's sites are one atomic edit rather than independent
    /// ones -- true when it rewrites a definition, whose call sites go with it.
    pub(crate) fn renames_a_definition(&self) -> bool {
        self.renames_a_definition
    }

    /// Whether rule `index` is one of the rules that moves a definition.
    pub(crate) fn moves_definition(&self, index: usize) -> bool {
        self.moves_definition.get(index).is_some_and(|d| *d)
    }

    /// Whether any rule needs this source read at all.
    ///
    /// A rule set's literals are checked disjunctively -- any one rule matching
    /// is enough to need the file.
    pub(crate) fn may_contribute(&self, bytes: &[u8]) -> bool {
        self.filters.iter().any(|f| f.may_contribute(bytes))
            // A file holding only either variable name can still refuse the
            // rename (`ivar_conflict`, `unplaced_ivar`).
            || self.ivars.iter().chain(&self.class_ivars).any(|(_, b)| {
                [&b.name, &b.new].iter().any(|n| {
                    memchr::memmem::find(bytes, format!("@{n}").as_bytes()).is_some()
                })
            })
    }

    /// Whether a source may hold a directive naming one of these rules, so
    /// its staleness is reported where no rule could match. Both substrings
    /// are in any such directive, so this only ever keeps too many.
    pub(crate) fn may_name_a_rule(&self, bytes: &[u8]) -> bool {
        let has = |needle: &[u8]| memchr::memmem::find(bytes, needle).is_some();
        has(b"rwr:ignore")
            && self
                .rules
                .iter()
                .filter_map(|r| r.id.as_deref())
                .any(|id| has(id.as_bytes()))
    }

    /// Build the class hierarchy and signature table these rules need.
    ///
    /// Both are built per run rather than cached: a full rails parse is under
    /// 200ms (Phase 0 measurement (d)), so there is no staleness to manage.
    /// Neither is built at all unless a rule asks for it.
    pub(crate) fn context(&self, sources: &[source::Source]) -> Context {
        let hierarchy = if self.rules.iter().any(|r| {
            r.scope.subclasses.unwrap_or(false)
                || r.constraints
                    .values()
                    .any(|c| c.subclasses.unwrap_or(false))
        }) {
            let started = profile::now();
            // Only the part of the hierarchy reachable from the classes the
            // rules name is needed, which is a handful rather than all of them.
            // Every named class, not the first one found: a constraint can name
            // several (`type_not: [TrueClass, FalseClass]`), and descent is
            // consulted for each.
            let roots: Vec<String> = self
                .rules
                .iter()
                .flat_map(|r| {
                    r.scope
                        .inside
                        .clone()
                        .into_iter()
                        .chain(r.constraints.values().flat_map(Constraint::hierarchy_roots))
                })
                .collect();
            // Names whose instance variable a rename carries, whose ancestors
            // the walk must also see (D149).
            let attrs: Vec<String> = self
                .ivars
                .iter()
                .chain(&self.class_ivars)
                .map(|(_, b)| b.name.clone())
                .collect();
            let (h, parsed) = crate::hierarchy::Hierarchy::reachable_from(sources, &roots, &attrs);
            let total = sources.len();
            profile::mark("hierarchy", started, || {
                format!("{parsed} parsed, {} skipped", total.saturating_sub(parsed))
            });
            h
        } else {
            crate::hierarchy::Hierarchy::default()
        };

        // Return types stated by Sorbet signatures. Built only when a rule
        // narrows by receiver, and costing a single substring search per file
        // in a repository that has none (D62).
        let sigs = if self
            .rules
            .iter()
            .any(|r| r.constraints.values().any(Constraint::narrows_by_receiver))
        {
            let started = profile::now();
            let (found, parsed) = crate::sigs::Signatures::from_sources(sources);
            profile::mark("signatures", started, || {
                format!("{} signature(s) from {parsed} file(s)", found.len())
            });
            found
        } else {
            crate::sigs::Signatures::default()
        };

        Context { hierarchy, sigs }
    }

    /// Apply the rule set to one source.
    ///
    /// `label` is what the source is called in the report -- a path for a file,
    /// a case name for a fixture.
    pub(crate) fn scan(
        &self,
        label: &str,
        bytes: &[u8],
        ctx: &Context,
        only: Option<Only<'_>>,
        explain: bool,
    ) -> ScanOutcome {
        let mut current = bytes.to_vec();
        let mut total = 0usize;
        let mut deferred = 0usize;
        let mut by_rule = vec![0usize; self.rules.len()];
        // Each rewritten node's span in `current`, carried through later edits.
        let mut rewritten: Vec<(usize, usize)> = Vec::new();
        // Each accepted site's span in `current`, likewise: matched, so not
        // residue.
        let mut accepted: Vec<(usize, usize)> = Vec::new();
        let mut spread: Vec<String> = Vec::new();
        let mut flagged: Vec<Finding> = Vec::new();
        let mut rewrites: Vec<Rewrite> = Vec::new();
        let mut rejections: Vec<Rejection> = Vec::new();
        let mut widened: Vec<Widened> = Vec::new();
        let mut suppressed: Vec<crate::suppress::Suppressed> = Vec::new();
        // Keyed by document order, which survives the rewrites of a run where a
        // line number does not.
        let mut used: std::collections::HashSet<(usize, String)> = std::collections::HashSet::new();
        let mut directives: Vec<crate::suppress::Directive> = Vec::new();
        let mut malformed: Vec<crate::suppress::Malformed> = Vec::new();
        // Rules see each other's output; scope, directives and every reported
        // place stay in the file's own coordinates, as on disk.
        let mut origin = rewrite::Origin::default();
        let at = |origin: &rewrite::Origin, offset: usize, end: bool| {
            source::line_col(bytes, origin.map(offset, end))
        };

        // One parse serves every rule until a rule actually rewrites something.
        // It used to be one parse *per rule*, so a ten-rule pack parsed each
        // candidate file ten times whether or not any rule matched -- measured
        // at ~85 ms per additional rule on discourse, for rules that matched
        // nothing at all.
        let mut next = 0;
        'generation: while next < self.rules.len() {
            // What a rule changed, carried out of the parse's scope so
            // `current` can be replaced once the borrow ends.
            let mut applied: Option<(String, usize, usize, usize, Vec<rewrite::Edit>)> = None;
            let step: Result<(), Refusal> = {
                let parsed = ruby_prism::parse(&current);
                if parsed.errors().count() > 0 {
                    return ScanOutcome::Unparseable;
                }
                let place = |offset| rewrite::Position::of(bytes, origin.map(offset, false));
                // A refinement active in this file intercepts the very call
                // the rename would rewrite. Rewriting it routes around the
                // refinement -- the refined behaviour silently stops happening,
                // with no error and nothing that fails to parse. Refuse the
                // file: a loud refusal is recoverable, and this rewrite is not.
                if let Some(anchor) = &self.anchor {
                    let refining = ctx.hierarchy.refined_by(anchor);
                    if !refining.is_empty()
                        && let Some(module) = activates(&parsed, refining)
                    {
                        return ScanOutcome::Refused(Refusal::whole(format!(
                            "`using {module}` refines {anchor} here, so a call may be \
                             dispatching to the refinement rather than the class"
                        )));
                    }
                }

                if next == 0 {
                    for (class, backing) in &self.ivars {
                        let anchored = if ctx.hierarchy.is_module(class) {
                            Anchored::Module
                        } else {
                            Anchored::Class
                        };
                        if ctx.hierarchy.backs(class, &backing.name)
                            && let Some((start, why)) =
                                ivar_conflict(&parsed.node(), class, backing, &ctx.hierarchy)
                                    .or_else(|| {
                                        unplaced_ivar(
                                            &parsed.node(),
                                            class,
                                            backing,
                                            anchored,
                                            &ctx.hierarchy,
                                        )
                                    })
                        {
                            let (line, _) = source::line_col(bytes, start);
                            return ScanOutcome::Refused(Refusal {
                                line: Some(line),
                                reason: format!("line {line}: {why}"),
                            });
                        }
                    }
                    for (class, backing) in &self.class_ivars {
                        if ctx.hierarchy.backs_singleton(class, &backing.name)
                            && let Some((start, why)) =
                                class_ivar_conflict(&parsed.node(), class, backing, &ctx.hierarchy)
                                    .or_else(|| {
                                        unplaced_ivar(
                                            &parsed.node(),
                                            class,
                                            backing,
                                            Anchored::Singleton,
                                            &ctx.hierarchy,
                                        )
                                    })
                        {
                            let (line, _) = source::line_col(bytes, start);
                            return ScanOutcome::Refused(Refusal {
                                line: Some(line),
                                reason: format!("line {line}: {why}"),
                            });
                        }
                    }
                }

                // Read once, from the file: a rewrite can delete a directive
                // or copy its comment, and neither changes what the file says.
                if next == 0 {
                    let (here, bad) = crate::suppress::directives(&parsed, &current);
                    directives = here;
                    malformed = bad
                        .into_iter()
                        .map(|(line, why)| crate::suppress::Malformed {
                            file: label.to_string(),
                            line,
                            why,
                        })
                        .collect();
                }
                let mut outcome = Ok(());
                for (index, (rule, prepared)) in self
                    .rules
                    .iter()
                    .zip(&self.prepareds)
                    .enumerate()
                    .skip(next)
                {
                    // Each rule's own literals, not just the set's union.
                    // Without a per-rule gate every rule walked the whole tree
                    // of every file any rule wanted, which for a ten-rule pack
                    // is nine wasted walks per file.
                    if !self.filters[index].may_contribute(&current) {
                        continue;
                    }
                    let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
                    let p_node = p_parsed.node();
                    type Applied = (
                        String,
                        usize,
                        usize,
                        Vec<rewrite::Site>,
                        Vec<rewrite::Edit>,
                        Vec<(usize, usize)>,
                    );
                    let found: Result<Option<Applied>, Refusal> =
                        match matcher::pattern_root(&p_node) {
                            None => Ok(None),
                            Some(p_root) => {
                                // Criteria are applied *inside* the search, so a
                                // constraint rejection drives backtracking to a
                                // different binding rather than discarding the
                                // match (Q13).
                                // Assembled by `criteria` even here: spelling
                                // the fields out again is how `scan` and the
                                // ERB pass come to disagree about what a rule
                                // means.
                                let criteria = matcher::Criteria {
                                    explain,
                                    ..self.criteria(index, ctx)
                                };
                                let (hits, declined) = matcher::search_explaining(
                                    &p_root,
                                    &parsed.node(),
                                    prepared,
                                    &criteria,
                                );
                                // An operator assignment whose reader moves and
                                // whose writer does not can be neither renamed
                                // nor left, so the file is refused (D125) --
                                // which refuses the rename (D120).
                                if let Some(split) = declined.iter().find(|r| {
                                    r.verdict.splits_a_rename()
                                        && only.is_none_or(|o| {
                                            let line = at(&origin, r.start, false).0;
                                            o.changed.touches(o.absolute, line, line)
                                        })
                                }) {
                                    let (line, _) = at(&origin, split.start, false);
                                    return ScanOutcome::Refused(Refusal {
                                        line: Some(line),
                                        reason: format!(
                                            "line {line}: {}",
                                            split.verdict.detail(!ctx.sigs.is_empty())
                                        ),
                                    });
                                }
                                for r in declined {
                                    let (line, col) = at(&origin, r.start, false);
                                    if only
                                        .is_some_and(|o| !o.changed.touches(o.absolute, line, line))
                                    {
                                        continue;
                                    }
                                    rejections.push(Rejection {
                                        file: label.to_string(),
                                        line,
                                        col,
                                        rule: rule.id.clone(),
                                        capture: r.verdict.capture(),
                                        constraint: r.verdict.constraint(),
                                        detail: r.verdict.detail(!ctx.sigs.is_empty()),
                                        bound: r.bound.map(|(a, b)| {
                                            String::from_utf8_lossy(&current[a..b]).into_owned()
                                        }),
                                    });
                                }
                                // The scope, then the directives -- one pass,
                                // because the order is the whole point and two
                                // passes let it be reordered by accident.
                                //
                                // Accepted findings drop out before anything
                                // else looks at them, so `check` and `rewrite`
                                // cannot disagree about which sites exist. But
                                // a *scope* decides first: a site the run was
                                // never going to report cannot be "accepted" by
                                // a directive, and counting it made a `--diff`
                                // gate's acceptance number the whole file's
                                // rather than the change's -- the one number in
                                // the report a reviewer is meant to act on.
                                let id = rule.id.as_deref();
                                let constants =
                                    only.map(|_| rule.constant_captures()).unwrap_or_default();
                                let mut kept = Vec::with_capacity(hits.len());
                                for hit in hits {
                                    let (start, _) = rewrite::effective_range(&hit.node);
                                    let covering = crate::suppress::covering(
                                        &directives,
                                        id,
                                        origin.map(start, false),
                                    );
                                    // The lines this site is accountable for,
                                    // planned once: the scope decides on them
                                    // and so does the widening report below, and
                                    // a second plan for the second question
                                    // would be free to disagree (D105).
                                    let lines = only.and_then(|_| {
                                        accountable_span(
                                            &hit,
                                            &p_root,
                                            prepared,
                                            rule.rewrite.as_deref(),
                                            &current,
                                            &constants,
                                        )
                                        .map(|(s, e)| {
                                            (at(&origin, s, false).0, at(&origin, e, true).0)
                                        })
                                    });
                                    // Unscoped runs hold everything; a scoped
                                    // one holds a site whose edit it names. No
                                    // lines at all means the rule leaves this
                                    // site untouched, so no scope holds it.
                                    let in_scope = match (only, lines) {
                                        (None, _) => true,
                                        (Some(o), Some((first, last))) => {
                                            o.changed.touches(o.absolute, first, last)
                                        }
                                        (Some(_), None) => false,
                                    };
                                    if let Some(d) = covering {
                                        used.insert((d.index, id.unwrap_or_default().to_string()));
                                    }
                                    if !in_scope {
                                        // Out of scope is out of the audit in
                                        // both directions: not accepted, and
                                        // not stale either -- the finding its
                                        // directive accepts is still there, it
                                        // is simply not this run's to report.
                                        continue;
                                    }
                                    if covering.is_some() {
                                        accepted.push(rewrite::effective_range(&hit.node));
                                        let (line, _) = at(&origin, start, false);
                                        suppressed.push(crate::suppress::Suppressed {
                                            file: label.to_string(),
                                            line,
                                            rule: rule.id.clone(),
                                            source: "directive",
                                        });
                                        continue;
                                    }
                                    // A site that cannot be rewritten in half
                                    // writes lines the scope never named.
                                    // Correct, and not something to discover
                                    // afterwards from a diff. Only for a site
                                    // that survives: a suppressed one is not
                                    // written, so it widens nothing.
                                    if let (Some(o), Some((first, last))) = (only, lines)
                                        && rule.rewrite.is_some()
                                        && !o.changed.holds(o.absolute, first, last)
                                    {
                                        widened.push(Widened {
                                            file: label.to_string(),
                                            line: first,
                                            last,
                                        });
                                    }
                                    kept.push(hit);
                                }
                                let hits = kept;
                                // A rewrite that brings in a name already
                                // bound as a local here would produce
                                // `full_name = full_name`: valid Ruby, quietly
                                // meaning something else, and `verify` passes
                                // it. Refuse rather than write it.
                                if !self.introduced[index].is_empty() {
                                    let here = scopes(&parsed);
                                    for hit in &hits {
                                        let (start, _) = rewrite::effective_range(&hit.node);
                                        if let Some(name) = self.introduced[index]
                                            .iter()
                                            .find(|name| shadowed(&here, start, name))
                                        {
                                            let (line, _) = at(&origin, start, false);
                                            return ScanOutcome::Refused(Refusal {
                                                line: Some(line),
                                                reason: format!(
                                                    "line {line}: `{name}` is already a local \
                                                     variable here, so the rewrite would \
                                                     collide with it"
                                                ),
                                            });
                                        }
                                    }
                                }
                                // A rule that does not say which class it means
                                // may be renaming across several. Recorded here,
                                // warned about once at the end (Q10).
                                //
                                // Only for a rule that edits. A finding rule
                                // renames nothing, so the warning was answering
                                // a question nobody asked -- and answering it
                                // with whatever `receiver_class` made of a
                                // receiver that never needed resolving, which
                                // for `INDEXES.filter_map` is the constant's
                                // own name presented as a class.
                                if self.unnarrowed && rule.rewrite.is_some() {
                                    for hit in &hits {
                                        if let Some(class) =
                                            matcher::receiver_class(hit, &ctx.hierarchy, &ctx.sigs)
                                        {
                                            spread.push(class);
                                        }
                                    }
                                }
                                // A finding rule proposes no edit: its matches
                                // are reported and the source left alone, so the
                                // parse still describes it.
                                if rule.rewrite.is_none() {
                                    let comments = source::comment_ranges(&parsed);
                                    for hit in &hits {
                                        let (start, end) = rewrite::effective_range(&hit.node);
                                        let (line, col) = at(&origin, start, false);
                                        record(
                                            &mut flagged,
                                            Finding {
                                                file: label.to_string(),
                                                line,
                                                col,
                                                byte_start: origin.map(start, false),
                                                byte_end: origin.map(end, true),
                                                rule: rule.id.clone().unwrap_or_default(),
                                                note: rule.description.clone().unwrap_or_default(),
                                                text: source::span_text_without(
                                                    &current,
                                                    start,
                                                    end,
                                                    Some(&comments),
                                                ),
                                                via: ctx.via(hit),
                                                lang: "ruby",
                                            },
                                        );
                                    }
                                    Ok(None)
                                } else if hits.is_empty() {
                                    Ok(None)
                                } else {
                                    let template = rule.rewrite.as_deref().unwrap_or_default();
                                    match rewrite::plan(
                                        &hits,
                                        &p_root,
                                        prepared,
                                        template,
                                        &current,
                                        &rule.constant_captures(),
                                    ) {
                                        Err(r) => Err(r.locate(place)),
                                        Ok(planned) => {
                                            let text = rewrite::apply(&current, &planned.edits);
                                            match rewrite::check(
                                                &parsed.node(),
                                                &text,
                                                &planned,
                                                template,
                                                &rule.constant_captures(),
                                            ) {
                                                Err(r) => Err(r.locate(place)),
                                                Ok(()) => Ok(Some((
                                                    text,
                                                    planned.sites,
                                                    planned.dropped,
                                                    planned.at.clone(),
                                                    planned.edits,
                                                    planned.matched,
                                                ))),
                                            }
                                        }
                                    }
                                }
                            }
                        };

                    match found {
                        Err(refusal) => {
                            outcome = Err(refusal);
                            break;
                        }
                        // Nothing changed, so the parse still describes the
                        // source and the next rule can reuse it.
                        Ok(None) => {}
                        Ok(Some((text, sites, dropped, lines, edits, matched))) => {
                            for site in &lines {
                                let (line, col) = at(&origin, site.start, false);
                                let (end_line, _) = at(&origin, site.end, true);
                                rewrites.push(Rewrite {
                                    file: label.to_string(),
                                    line,
                                    col,
                                    end_line,
                                    rule: rule.id.clone(),
                                    note: rule.description.clone(),
                                    replacement: site.replacement.clone(),
                                });
                            }
                            rewritten = rewritten
                                .iter()
                                .chain(&matched)
                                .map(|&(s, e)| (shifted(&edits, s), shifted(&edits, e)))
                                .collect();
                            accepted = accepted
                                .iter()
                                .map(|&(s, e)| (shifted(&edits, s), shifted(&edits, e)))
                                .collect();
                            applied = Some((text, sites, dropped, index, edits));
                            break;
                        }
                    }
                }
                outcome
            };

            if let Err(refusal) = step {
                return ScanOutcome::Refused(refusal);
            }
            match applied {
                // Every remaining rule left the source alone.
                None => break 'generation,
                Some((text, sites, dropped, index, edits)) => {
                    origin.push(edits);
                    total += sites;
                    by_rule[index] += sites;
                    deferred += dropped;
                    current = text.into_bytes();
                    next = index + 1;
                }
            }
        }

        // A directive that accepted nothing is stale debt -- the symmetry that
        // keeps this from becoming rubocop_todo: a suppression whose finding is
        // gone is itself a finding. Only asserted for rules this run actually
        // evaluated; a directive naming a rule from another pack is left alone.
        let mine: Vec<&str> = self.rules.iter().filter_map(|r| r.id.as_deref()).collect();
        let stale = crate::suppress::stale(&directives, &mine, &used, label);
        // Left alone above because an unknown id might belong to another pack.
        // It might equally be a typo, and being unable to tell the two apart is
        // a reason to report the directive, not to say nothing about it.
        let unknown = crate::suppress::unrecognised(&directives, &mine, label);

        // Only when nothing was rewritten are the findings' spans still offsets
        // into `current`. A set that rewrote is already covered by reporting
        // against the rewritten source, where a handled site no longer carries
        // the anchor at all.
        let mut reported: Vec<(usize, usize)> = if total == 0 {
            flagged.iter().map(|f| (f.byte_start, f.byte_end)).collect()
        } else {
            Vec::new()
        };
        reported.extend(&accepted);
        let residue = self.residue(label, &current, ctx, &reported, &rewritten);
        if total == 0
            && residue.is_empty()
            && flagged.is_empty()
            && rejections.is_empty()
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
            spread,
            flagged,
            by_rule,
            // Nothing to write when nothing changed, so the write path skips a
            // source that only contributed residue.
            rewritten: (total > 0).then(|| String::from_utf8_lossy(&current).into_owned()),
            residue,
            deferred,
            widened,
        }))
    }

    /// What the rule set could not account for in this source.
    ///
    /// Computed whether or not the source changed. It used to sit behind an
    /// early return for `total == 0`, so a file containing *only* dynamic
    /// reaches -- a serializer full of `delegate` and `validates`, which is the
    /// dangerous case exactly -- was never looked at. Measured on the testbed:
    /// recall 4 of 7 to 7 of 7.
    ///
    /// Reported against the *rewritten* source, so an occurrence a rule already
    /// handled is not counted twice -- and so a subclass call site left behind
    /// by a rename is visible rather than silently broken.
    ///
    /// A finding rule rewrites nothing, so that mechanism does not cover it and
    /// every site it reported would be re-reported here as unaccounted for.
    /// `reported` is how those sites are accounted for instead: residue means
    /// "neither rewritten nor shown to you", under both readings.
    fn residue(
        &self,
        label: &str,
        current: &[u8],
        ctx: &Context,
        reported: &[(usize, usize)],
        rewritten: &[(usize, usize)],
    ) -> Vec<Residue> {
        if !self.claims_completeness {
            return Vec::new();
        }
        let parsed = ruby_prism::parse(current);
        let mut found = Vec::new();
        for (index, (rule, prepared)) in self.rules.iter().zip(&self.prepareds).enumerate() {
            // The same gate the match walk uses, for the same reason: a file
            // holding none of this rule's literals holds none of its residue
            // either, and a pack of ten rules otherwise walks every tree ten
            // times. The filter's residue side is exactly what `residue::find`
            // searches for, so this cannot reject a file that would report.
            if !self.filters[index].may_contribute(current) {
                continue;
            }
            let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
            let p_node = p_parsed.node();
            let Some(p_root) = matcher::pattern_root(&p_node) else {
                continue;
            };
            // A carried variable is accounted for by its read rule alone, and
            // only where the rename carries it: a bare `@size` pattern, or a
            // view's `@size`, is not this variable.
            let anchors = match (&rule.scope.backing, &rule.scope.inside) {
                (Some(backing), Some(class))
                    if p_root.as_instance_variable_read_node().is_some()
                        && ctx.hierarchy.backs(class, &backing.name) =>
                {
                    vec![format!("@{}", backing.name).into_bytes()]
                }
                (Some(_), _) => continue,
                _ => residue::anchors(&p_root, prepared, &rule.constraints),
            };
            if anchors.is_empty() {
                continue;
            }
            let mut occurrences = residue::find(&parsed.node(), &anchors, reported, current);
            // A node the rule rewrote is accounted for -- a `def` whose name it
            // kept still carries the anchor. Exact span only, so a recursive
            // call or comment inside it is still reported.
            occurrences.retain(|o| !rewritten.contains(&(o.byte_start, o.byte_end)));
            // Comments live beside the tree, not in it, so they need their own
            // pass -- and a rename that leaves `# returns the display_name`
            // behind has left something stale that this report should name.
            // `# sets @size` is already a comment naming `size`.
            let words: Vec<Vec<u8>> = anchors
                .iter()
                .filter(|a| !a.starts_with(b"@"))
                .cloned()
                .collect();
            occurrences.extend(residue::in_comments(&parsed, &words, current));
            // Each rule scopes by *its own* class. Taking the set's first meant
            // a pack of two renames reported everything against the first one's
            // class and dropped the second's entirely.
            if let Some(class) = rule.class_anchor() {
                occurrences = residue::scoped_to(occurrences, &class, &ctx.hierarchy);
            }
            found.extend(occurrences.into_iter().map(|o| {
                let (line, col) = source::line_col(current, o.byte_start);
                Residue {
                    file: label.to_string(),
                    line,
                    col,
                    context: o.context,
                    // Which rule's name this is. A pack can run several renames,
                    // and an unlabelled block leaves the reader guessing which
                    // one an occurrence belongs to.
                    rule: rule.id.clone(),
                    text: source::line_at(current, o.byte_start),
                }
            }));
        }
        found.sort_by_key(|r| (r.line, r.col));
        found.dedup_by_key(|r| (r.line, r.col));
        found
    }
}

/// Where an offset lands once `edits` (disjoint, sorted) are applied; mirrors
/// `rewrite::shifted`.
pub(crate) fn shifted(edits: &[rewrite::Edit], offset: usize) -> usize {
    let delta: isize = edits
        .iter()
        .filter(|e| e.end <= offset)
        .map(|e| e.text.len() as isize - (e.end - e.start) as isize)
        .sum();
    (offset as isize + delta).max(0) as usize
}

/// The name a receiverless `def` pattern defines, a metavariable as `$NAME`.
fn def_name(prepared: &prepare::Prepared) -> Option<String> {
    let parsed = ruby_prism::parse(prepared.source.as_bytes());
    let root = matcher::pattern_root(&parsed.node())?;
    let def = root.as_def_node()?;
    if def.receiver().is_some() {
        return None;
    }
    let raw = String::from_utf8_lossy(def.name().as_slice()).into_owned();
    match prepared.bindings.get(&raw) {
        Some(binding) => binding.name.as_ref().map(|n| format!("${n}")),
        None => Some(raw),
    }
}
