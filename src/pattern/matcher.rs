//! Matching a prepared pattern against a target tree.
//!
//! Built on [`compare::node_eq`] so that matching, D16's repeated-metavariable
//! equality, and §7's reparse-verify all share one notion of equality rather
//! than drifting apart.
//!
//! Metavariables reach the pattern tree as placeholder identifiers (D18), so
//! they are recognised **by name** rather than by the node type they happened
//! to parse into — `Foo::$C` parses as a constant or a method call depending on
//! the placeholder's case, and neither reading should change what it matches.

use super::compare::{self, Atom};
use super::generated;
use super::prepare::{Binding, Prepared};
use crate::hierarchy::Hierarchy;
use crate::rule::{Constraint, NodeKind, Scope};
use ruby_prism::Node;
use std::collections::{HashMap, HashSet};

/// What a metavariable captured.
#[derive(Debug)]
pub(crate) enum Bound<'pr> {
    /// A single node, from `$NAME`.
    One(Node<'pr>),
    /// Zero or more consecutive siblings, from `*$NAME`.
    Many(Vec<Node<'pr>>),
    /// An identifier, when the metavariable stood in a name position.
    Name(Vec<u8>),
}

// `Node` derives neither `Clone` nor `Copy`, so backtracking -- which snapshots
// the environment before each trial -- needs an explicit handle copy.
impl<'pr> Clone for Bound<'pr> {
    fn clone(&self) -> Self {
        match self {
            Bound::One(n) => Bound::One(generated::dup(n)),
            Bound::Many(v) => Bound::Many(v.iter().map(generated::dup).collect()),
            Bound::Name(b) => Bound::Name(b.clone()),
        }
    }
}

/// Captures accumulated during a match.
pub(crate) type Env<'pr> = HashMap<String, Bound<'pr>>;

/// One match: the node that matched, what it captured, and where it sits.
#[derive(Debug)]
pub(crate) struct Match<'pr> {
    pub node: Node<'pr>,
    pub env: Env<'pr>,
    /// Enclosing class and module names, outermost first.
    ///
    /// Lexical scope is what resolves the largest receiver bucket: measurement
    /// (b) found 43.5% of rails call sites are implicit self, and knowing which
    /// class you are inside needs no type inference at all.
    pub scope: Vec<String>,
    /// Whether the match sits in a singleton context -- inside `def self.x` or
    /// `class << self` -- which decides what `self` denotes.
    pub singleton: bool,
    /// What `self` is where the match sits, which decides whose instance
    /// variable an `@name` is.
    pub self_is: SelfIs,
    /// Local variables whose class is known from an assignment in scope.
    ///
    /// Locals are 17.9% of rails call receivers -- the second-largest bucket --
    /// and `x = Foo.new` pins most of them without any type inference.
    pub locals: HashMap<String, String>,
    /// Which of those locals a Sorbet signature's `params` typed, rather than a
    /// visible assignment. Provenance, not resolution: it is what lets a report
    /// say the match rested on a declared contract rwr cannot check.
    pub sig_locals: HashSet<String>,
    /// Something is called on the match: a `.`, `&.` or `[` follows it.
    pub chained: bool,
}

/// The identifier a node reads, when it is a bare name reference.
///
/// Prism parses an unassigned lowercase identifier as a `CallNode` with no
/// receiver and no arguments rather than a local-variable read, so all three
/// shapes have to be recognised.
///
/// "Bare" is Prism's `VARIABLE_CALL` flag rather than this module's own reading
/// of the call, because the two disagreed on `a()` and the flag is the one that
/// answers the question actually being asked (D116).
fn bare_name<'a>(node: &Node<'a>) -> Option<Vec<u8>> {
    match node {
        Node::CallNode { .. } => {
            let call = node.as_call_node()?;
            // Asking Prism rather than re-deriving: the hand-rolled test wanted
            // no receiver, no arguments and no block, all three of which `a()`
            // satisfies -- its parens live in `opening_loc`, which the test
            // never read. So `a()` passed as a *read* of `a` while meaning the
            // opposite, since explicit parens are precisely how Ruby says "the
            // method, not the local".
            call.is_variable_call()
                .then(|| call.name().as_slice().to_vec())
        }
        Node::ConstantReadNode { .. } => {
            Some(node.as_constant_read_node()?.name().as_slice().to_vec())
        }
        Node::LocalVariableReadNode { .. } => Some(
            node.as_local_variable_read_node()?
                .name()
                .as_slice()
                .to_vec(),
        ),
        _ => None,
    }
}

/// Whether two nodes are the same bare identifier spelled two different ways.
///
/// Prism parses an undeclared lowercase name as a receiverless `CallNode` and a
/// declared one as a `LocalVariableReadNode`, so the receiver of `widget.status`
/// has a different node kind depending on whether `widget` is a parameter, a
/// block variable, or an inherited reader. A pattern is parsed with no
/// surrounding scope and so always gets the call spelling -- which made
/// byte-identical source match or miss on the *caller's* declarations, silently
/// and with a zero-result exit (D93).
///
/// **Below the pattern root only**, which is why the sole caller is
/// [`match_children`]. Below the root a bare identifier names an object, and
/// both spellings name the same object. At the root it *is* the call, and there
/// the two spellings are different programs: applied at the root, the testbed's
/// `Account#display_name` rename reached the local that shadows the method in
/// `ArchivedAccount#to_s` -- a ground-truth `GT:ignore` site, and a wrong
/// rewrite of exactly the kind principle 1 exists to prevent.
///
/// Only the cross-kind pair; a same-kind pair goes through the ordinary path,
/// which also compares the atoms this shortcut skips.
pub(crate) fn same_identifier(a: &Node<'_>, b: &Node<'_>) -> bool {
    fn identifier(node: &Node<'_>) -> Option<Vec<u8>> {
        match node {
            Node::CallNode { .. } | Node::LocalVariableReadNode { .. } => bare_name(node),
            // Always spelled `it`, and carries no name atom to read it from.
            Node::ItLocalVariableReadNode { .. } => Some(b"it".to_vec()),
            _ => None,
        }
    }
    std::mem::discriminant(a) != std::mem::discriminant(b)
        && identifier(a).is_some_and(|n| identifier(b) == Some(n))
}

/// The *metavariable* a node stands for, if it is a placeholder reference.
///
/// Keyed on the metavariable rather than the placeholder, since one
/// metavariable used twice substitutes to two distinct placeholders.
pub(crate) fn placeholder_name(node: &Node<'_>, prepared: &Prepared) -> Option<String> {
    let key = placeholder(node, &prepared.bindings)?;
    prepared.bindings.get(key).and_then(|b| b.name.clone())
}

/// Whether a node is an anonymous `_` placeholder.
pub(crate) fn is_anonymous(node: &Node<'_>, prepared: &Prepared) -> bool {
    placeholder(node, &prepared.bindings)
        .and_then(|key| prepared.bindings.get(key))
        .is_some_and(|b| b.name.is_none())
}

/// Whether a body is a lone anonymous `_`, the nameless twin of
/// [`lone_body_placeholder`].
pub(crate) fn is_anonymous_body(node: &Node<'_>, prepared: &Prepared) -> bool {
    matches!(node, Node::StatementsNode { .. })
        && matches!(generated::children(node).as_slice(), [only] if is_anonymous(only, prepared))
}

/// The metavariable a call's *method name* stands for -- the `$MACRO` in
/// `$MACRO(:foo)`.
///
/// Distinct from [`placeholder_name`], which asks whether the node *is* a
/// placeholder reference. A call carrying arguments is not one, so that answers
/// `None` for exactly the shape a macro rule takes.
pub(crate) fn call_name_placeholder(node: &Node<'_>, prepared: &Prepared) -> Option<String> {
    let call = node.as_call_node()?;
    let name = std::str::from_utf8(call.name().as_slice()).ok()?;
    prepared.bindings.get(name).and_then(|b| b.name.clone())
}

/// If `node` is a placeholder reference, the metavariable it stands for.
fn placeholder<'a>(node: &Node<'_>, bindings: &'a HashMap<String, Binding>) -> Option<&'a str> {
    let name = bare_name(node)?;
    let name = std::str::from_utf8(&name).ok()?;
    bindings.get_key_value(name).map(|(k, _)| k.as_str())
}

/// The metavariable a sequence placeholder stands for, i.e. `*$NAME` -> `$NAME`.
pub(crate) fn splat_placeholder_name(node: &Node<'_>, prepared: &Prepared) -> Option<String> {
    let key = splat_placeholder(node, &prepared.bindings)?;
    prepared.bindings.get(key).and_then(|b| b.name.clone())
}

/// A sequence placeholder, i.e. `*$NAME` — a splat wrapping a placeholder.
fn splat_placeholder<'a>(
    node: &Node<'_>,
    bindings: &'a HashMap<String, Binding>,
) -> Option<&'a str> {
    let inner = match node {
        Node::SplatNode { .. } => node.as_splat_node()?.expression()?,
        // Ruby spells "the remaining entries" with a double splat inside a
        // hash, which is a different node. Without this a pattern cannot reach
        // one pair among several.
        Node::AssocSplatNode { .. } => node.as_assoc_splat_node()?.value()?,
        // In a parameter list a rest is a parameter named by the placeholder,
        // and a bare `&` is a run of the zero or one block parameter.
        Node::RestParameterNode { .. } => {
            return named(node.as_rest_parameter_node()?.name()?.as_slice(), bindings);
        }
        Node::KeywordRestParameterNode { .. } => {
            return named(
                node.as_keyword_rest_parameter_node()?.name()?.as_slice(),
                bindings,
            );
        }
        Node::BlockParameterNode { .. } => {
            let key = named(node.as_block_parameter_node()?.name()?.as_slice(), bindings)?;
            return (bindings.get(key)?.name.as_deref() == Some("&")).then_some(key);
        }
        _ => return None,
    };
    placeholder(&inner, bindings)
}

/// The placeholder a parameter's name is, if it is one.
fn named<'a>(name: &[u8], bindings: &'a HashMap<String, Binding>) -> Option<&'a str> {
    let name = std::str::from_utf8(name).ok()?;
    bindings.get_key_value(name).map(|(k, _)| k.as_str())
}

/// How many times one node may be re-matched after a constraint rejection.
///
/// A backstop, not a budget: each retry forbids one more finite binding, so the
/// loop terminates on its own. Real patterns rebind once or twice.
const MAX_REBINDS: usize = 32;

/// Bindings already rejected by a constraint, keyed by metavariable.
///
/// Constraints are checked after a structural match, deliberately: a constraint
/// may not change *what* matched, only whether it counts. The cost is that a
/// node admitting several bindings, where only a later one satisfies the
/// constraint, was under-matched -- `{name: name, size: size}` bound `$K` to
/// `name`, was rejected, and the `size` binding was never tried (Q13).
///
/// Rather than thread constraints through matching, a rejected binding is
/// *forbidden* and the match retried, which forces backtracking to a different
/// one. Terminating, because each retry forbids one more finite binding.
pub(crate) type Forbidden = HashMap<String, Vec<String>>;

/// A stable identity for a binding, so it can be excluded on retry.
fn fingerprint(bound: &Bound<'_>) -> String {
    match bound {
        Bound::Name(bytes) => format!("n:{}", String::from_utf8_lossy(bytes)),
        Bound::One(node) => {
            let l = node.location();
            format!("o:{}..{}", l.start_offset(), l.end_offset())
        }
        Bound::Many(nodes) => {
            let spans: Vec<String> = nodes
                .iter()
                .map(|n| {
                    let l = n.location();
                    format!("{}..{}", l.start_offset(), l.end_offset())
                })
                .collect();
            format!("m:{}", spans.join(","))
        }
    }
}

/// Bind `key`, enforcing D16: a repeated metavariable must match AST-equal
/// nodes, never merely equal source text.
fn bind<'pr>(env: &mut Env<'pr>, key: &str, value: Bound<'pr>, forbidden: &Forbidden) -> bool {
    if let Some(rejected) = forbidden.get(key)
        && rejected.contains(&fingerprint(&value))
    {
        return false;
    }
    match (env.get(key), &value) {
        (None, _) => {
            env.insert(key.to_string(), value);
            true
        }
        (Some(Bound::One(a)), Bound::One(b)) => compare::node_eq(a, b),
        (Some(Bound::Name(a)), Bound::Name(b)) => a == b,
        (Some(Bound::Many(a)), Bound::Many(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| compare::node_eq(x, y))
        }
        // A metavariable can land in a name position and a node position in
        // one pattern -- `{ |$P| $P.active? }` binds `$P` as a parameter name,
        // then meets it again as an expression. Equate the two by identifier,
        // which is what rename rules want.
        (Some(Bound::Name(a)), Bound::One(n)) => bare_name(n).as_deref() == Some(a.as_slice()),
        (Some(Bound::One(n)), Bound::Name(b)) => bare_name(n).as_deref() == Some(b.as_slice()),
        _ => false,
    }
}

/// Match one pattern node against one target node.
pub(crate) fn match_node<'pr>(
    pattern: &Node<'_>,
    target: &Node<'pr>,
    prepared: &Prepared,
    env: &mut Env<'pr>,
    forbidden: &Forbidden,
) -> bool {
    // A bare placeholder is a wildcard: it matches any node, and binds unless
    // it is anonymous.
    if let Some(key) = placeholder(pattern, &prepared.bindings) {
        // Key on the *metavariable* name: `foo($A, $A)` substitutes to two
        // distinct placeholders, so keying on those would never share a
        // binding and D16's equality check would never fire.
        return match prepared.bindings.get(key).and_then(|b| b.name.clone()) {
            None => true,
            Some(name) => bind(env, &name, Bound::One(generated::dup(target)), forbidden),
        };
    }

    // `def foo(*$P)` means "with any parameters". In a parameter position `*$P`
    // is real Ruby -- a rest parameter -- so the splat machinery that handles
    // argument runs does not apply, and the pattern only matched a target whose
    // parameter list was itself a lone rest. An override whose arity had drifted
    // from its parent's, which is the ordinary shape of legacy inheritance, was
    // therefore unmatchable by any spelling.
    if matches!(pattern, Node::ParametersNode { .. })
        // Only against another parameter list. Binding it to whatever sat in
        // that position let `def foo(*$P)` swallow the `self` receiver of
        // `def self.foo` and match it -- an instance rename renaming a class
        // method, which is the one thing receiver narrowing exists to prevent.
        && matches!(target, Node::ParametersNode { .. })
        && let Some(name) = lone_rest_placeholder(pattern, prepared)
    {
        return bind(env, &name, Bound::One(generated::dup(target)), forbidden);
    }

    if let (Some(p), Some(t)) = (pattern.as_parameters_node(), target.as_parameters_node()) {
        return match_parameters(&p, &t, prepared, env, forbidden);
    }

    // A bare `&` forwards the block argument whole, sigil and all, so it binds
    // the argument rather than the expression inside it.
    if let (Some(p), Node::BlockArgumentNode { .. }) = (pattern.as_block_argument_node(), target)
        && let Some(expression) = p.expression()
        && placeholder_name(&expression, prepared).as_deref() == Some("&")
    {
        return bind(env, "&", Bound::One(generated::dup(target)), forbidden);
    }

    // A lone metavariable standing for a body binds the *whole* body, whatever
    // shape that body has.
    //
    // Not an exception to D32's "one node" -- a Ruby body position holds a
    // statements sequence, and that sequence is one node. Comparing the two
    // sequences child by child instead made `def foo; $B; end` match only
    // single-statement methods, so the flagship rename declined every real
    // method (D73).
    //
    // Checked *before* the discriminant, because a `def` carrying `rescue` or
    // `ensure` has a `BeginNode` body rather than a `StatementsNode` -- so a
    // version of this that ran after the discriminant fixed the plain case and
    // left its twin broken.
    //
    // `rewrite::structural_diff` carries the matching half of this rule. Without
    // it the diff calls such a body diverged, re-renders the whole `def`, and
    // that wider edit swallows the correct one.
    if matches!(pattern, Node::StatementsNode { .. }) {
        let statements = generated::children(pattern);
        if let [only] = statements.as_slice()
            && let Some(key) = placeholder(only, &prepared.bindings)
        {
            return match prepared.bindings.get(key).and_then(|b| b.name.clone()) {
                None => true,
                Some(name) => bind(env, &name, Bound::One(generated::dup(target)), forbidden),
            };
        }
    }

    if std::mem::discriminant(pattern) != std::mem::discriminant(target) {
        return false;
    }

    // `.` and `&.` are two operators, at every depth. `&.` decides whether the
    // rest of the expression runs at all, so a match across the difference lets
    // a rewrite or a review reason speak about a call that never happens on nil
    // (D143). A rule that wants both spellings writes both.
    if safe_navigation(pattern) != safe_navigation(target) {
        return false;
    }

    if !match_atoms(pattern, target, prepared, env, forbidden) {
        return false;
    }

    // A call's optional fields are dropped from `children` when absent, so
    // `receiver` and `arguments` both arrive as "the first child" when the other
    // is missing -- and the positional comparison below then lined them up.
    // `$X.foo` matched `foo(bar)`, a receiverless call, binding `$X` to the
    // argument list: two different programs, same child count. `find` is
    // observation, and over-reporting is as much a lie as missing one.
    if has_receiver(pattern) != has_receiver(target) {
        return false;
    }

    let (p_kids, t_kids) = (generated::children(pattern), generated::children(target));
    if is_hash(pattern) && !prepared.in_order {
        match entry_order(&p_kids, &t_kids, prepared) {
            EntryOrder::Any => return match_entries(&p_kids, &t_kids, prepared, env, forbidden),
            EntryOrder::Refused => return false,
            EntryOrder::Source => {}
        }
    }
    match_children(&p_kids, &t_kids, prepared, env, forbidden)
}

/// Match two parameter lists section by section, as Ruby binds them (D129):
/// positional parameters in order, where a `*` rest placeholder is a run;
/// keywords by name in any order, where a `**` rest placeholder takes the
/// others; and the block parameter, which a bare `&` matches present or absent.
fn match_parameters<'pr>(
    pattern: &ruby_prism::ParametersNode<'_>,
    target: &ruby_prism::ParametersNode<'pr>,
    prepared: &Prepared,
    env: &mut Env<'pr>,
    forbidden: &Forbidden,
) -> bool {
    fn positional<'a>(p: &ruby_prism::ParametersNode<'a>) -> Vec<Node<'a>> {
        p.requireds()
            .iter()
            .chain(p.optionals().iter())
            .chain(p.rest())
            .chain(p.posts().iter())
            .collect()
    }
    fn keywords<'a>(p: &ruby_prism::ParametersNode<'a>) -> Vec<Node<'a>> {
        p.keywords().iter().chain(p.keyword_rest()).collect()
    }
    let mut trial = env.clone();
    let (p_kw, t_kw) = (keywords(pattern), keywords(target));
    let keywords_match = if prepared.in_order {
        match_children(&p_kw, &t_kw, prepared, &mut trial, forbidden)
    } else {
        match_entries(&p_kw, &t_kw, prepared, &mut trial, forbidden)
    };
    let block_matches = match (pattern.block(), target.block()) {
        (None, None) => true,
        (Some(p), t) if is_rest(&p.as_node(), prepared) => {
            let taken = t.iter().map(|b| b.as_node()).collect();
            bind(&mut trial, "&", Bound::Many(taken), forbidden)
        }
        (Some(p), Some(t)) => {
            match_node(&p.as_node(), &t.as_node(), prepared, &mut trial, forbidden)
        }
        _ => false,
    };
    if keywords_match
        && block_matches
        && match_children(
            &positional(pattern),
            &positional(target),
            prepared,
            &mut trial,
            forbidden,
        )
    {
        *env = trial;
        return true;
    }
    false
}

/// A braced hash literal or a braceless one -- keyword arguments.
pub(crate) fn is_hash(node: &Node<'_>) -> bool {
    matches!(node, Node::HashNode { .. } | Node::KeywordHashNode { .. })
}

/// How a hash pattern's entries line up with a target's (D127).
enum EntryOrder {
    /// By key, in any order: Ruby's own hash semantics.
    Any,
    /// Position by position, as written.
    Source,
    /// Not at all.
    Refused,
}

fn entry_order(p_kids: &[Node<'_>], t_kids: &[Node<'_>], prepared: &Prepared) -> EntryOrder {
    let rests = p_kids
        .iter()
        .filter(|p| splat_placeholder(p, &prepared.bindings).is_some())
        .count();
    let places_itself = p_kids.iter().any(|p| match p.as_assoc_node() {
        Some(assoc) => {
            let key = assoc.key();
            !is_static_key(&key) && !is_metavariable_key(&key, prepared)
        }
        None => {
            matches!(p, Node::AssocSplatNode { .. })
                && splat_placeholder(p, &prepared.bindings).is_none()
        }
    });
    // Two rests say what sits before and after a key, which is a statement about
    // order; a splat or runtime key written into the pattern places itself.
    // Neither has a keyed entry left to reorder.
    if rests >= 2 || places_itself || rests == p_kids.len() || repeats_a_key(p_kids, prepared) {
        return EntryOrder::Source;
    }
    // A later entry overrides an earlier one -- a repeated key, or any key a
    // `**opts` or a runtime key (`k =>`) might be -- so in such a hash order is
    // meaning, and a pattern that does not position its entries cannot say
    // which one it means.
    let unknowable = t_kids.iter().any(|t| match t.as_assoc_node() {
        Some(assoc) => !is_static_key(&assoc.key()),
        None => matches!(t, Node::AssocSplatNode { .. }),
    });
    if unknowable || repeats_a_key(t_kids, prepared) {
        return EntryOrder::Refused;
    }
    EntryOrder::Any
}

/// Whether a source key's value is known without running the program.
fn is_static_key(key: &Node<'_>) -> bool {
    matches!(
        key,
        Node::SymbolNode { .. }
            | Node::StringNode { .. }
            | Node::IntegerNode { .. }
            | Node::FloatNode { .. }
            | Node::RationalNode { .. }
            | Node::ImaginaryNode { .. }
            | Node::NilNode { .. }
            | Node::TrueNode { .. }
            | Node::FalseNode { .. }
    )
}

/// Whether two entries share a literal key. A metavariable key is no key yet.
fn repeats_a_key(entries: &[Node<'_>], prepared: &Prepared) -> bool {
    let keys: Vec<Node<'_>> = entries
        .iter()
        .filter_map(|e| e.as_assoc_node())
        .map(|a| a.key())
        .filter(|k| !is_metavariable_key(k, prepared))
        .collect();
    keys.iter()
        .enumerate()
        .any(|(i, a)| keys[i + 1..].iter().any(|b| compare::node_eq(a, b)))
}

/// `$K:` (a label whose name is a placeholder) or `$K =>`.
fn is_metavariable_key(key: &Node<'_>, prepared: &Prepared) -> bool {
    metavariable_key(key, prepared).is_some() || placeholder(key, &prepared.bindings).is_some()
}

/// The metavariable a key stands for -- `$K:` or `$K =>` -- for pairing a
/// pattern's entry with a template's. `None` for a literal or anonymous key.
pub(crate) fn key_metavariable(key: &Node<'_>, prepared: &Prepared) -> Option<String> {
    let placeholder =
        metavariable_key(key, prepared).or_else(|| placeholder(key, &prepared.bindings))?;
    prepared
        .bindings
        .get(placeholder)
        .and_then(|b| b.name.clone())
}

/// Whether a node is a rest, `**$NAME` or `**_`.
pub(crate) fn is_rest(node: &Node<'_>, prepared: &Prepared) -> bool {
    splat_placeholder(node, &prepared.bindings).is_some()
}

/// The placeholder a label key stands for, e.g. `$K:` -> its placeholder.
fn metavariable_key<'a>(key: &Node<'_>, prepared: &'a Prepared) -> Option<&'a str> {
    let symbol = key.as_symbol_node()?;
    let name = std::str::from_utf8(symbol.unescaped()).ok()?;
    prepared
        .bindings
        .get_key_value(name)
        .map(|(k, _)| k.as_str())
}

/// Match hash entries by key in any order; the one rest, if any, takes what is
/// left in source order. Backtracks over which target entry each pattern entry
/// takes, which is a single candidate per literal key -- only metavariable keys
/// branch, and each branch is a distinct D118 binding.
fn match_entries<'pr>(
    pattern: &[Node<'_>],
    target: &[Node<'pr>],
    prepared: &Prepared,
    env: &mut Env<'pr>,
    forbidden: &Forbidden,
) -> bool {
    let (rest, keyed): (Vec<&Node<'_>>, Vec<&Node<'_>>) = pattern
        .iter()
        .partition(|p| splat_placeholder(p, &prepared.bindings).is_some());
    let rest = rest.first().copied();
    if keyed.len() > target.len() || (rest.is_none() && keyed.len() != target.len()) {
        return false;
    }
    let mut taken = vec![false; target.len()];
    assign_entries(&keyed, rest, target, &mut taken, prepared, env, forbidden)
}

fn assign_entries<'pr>(
    keyed: &[&Node<'_>],
    rest: Option<&Node<'_>>,
    target: &[Node<'pr>],
    taken: &mut [bool],
    prepared: &Prepared,
    env: &mut Env<'pr>,
    forbidden: &Forbidden,
) -> bool {
    let Some((head, tail)) = keyed.split_first() else {
        let left: Vec<Node<'pr>> = target
            .iter()
            .zip(taken.iter())
            .filter(|(_, t)| !**t)
            .map(|(n, _)| generated::dup(n))
            .collect();
        let Some(rest) = rest else {
            return left.is_empty();
        };
        let key = splat_placeholder(rest, &prepared.bindings).expect("a rest placeholder");
        return match prepared.bindings.get(key).and_then(|b| b.name.clone()) {
            None => true,
            Some(name) => bind(env, &name, Bound::Many(left), forbidden),
        };
    };
    for (i, entry) in target.iter().enumerate() {
        if taken[i] {
            continue;
        }
        let mut trial = env.clone();
        if !match_node(head, entry, prepared, &mut trial, forbidden) {
            continue;
        }
        taken[i] = true;
        if assign_entries(tail, rest, target, taken, prepared, &mut trial, forbidden) {
            *env = trial;
            return true;
        }
        taken[i] = false;
    }
    false
}

/// Whether `pattern` matches `target` with every hash's entries in source order,
/// under bindings already made. A rewrite that re-renders a node from its
/// template may only do so where this holds: otherwise the template's order
/// would silently replace the source's, and a scattered rest would be spliced
/// as one span with the entries between its members inside it (D127).
pub(crate) fn matches_in_order(
    pattern: &Node<'_>,
    target: &Node<'_>,
    prepared: &Prepared,
    env: &Env<'_>,
) -> bool {
    let ordered = Prepared {
        in_order: true,
        ..prepared.clone()
    };
    matches_under(pattern, target, &ordered, env)
}

/// Whether `pattern` matches `target` consistently with bindings already made.
pub(crate) fn matches_under(
    pattern: &Node<'_>,
    target: &Node<'_>,
    prepared: &Prepared,
    env: &Env<'_>,
) -> bool {
    let mut env = env.clone();
    match_node(pattern, target, prepared, &mut env, &Forbidden::new())
}

/// Whether a call has a receiver at all.
///
/// `None` for anything that is not a call, so non-calls compare equal here and
/// fall through to the positional check unchanged.
///
/// Receiver only, not the other optional fields. A sequence metavariable is
/// allowed to absorb *nothing* -- `foo(*$REST)` must match `foo()`, where the
/// pattern has an arguments node and the target has none -- so comparing
/// argument presence would break the thing splats exist for. A block cannot
/// line up wrongly once the receiver is pinned, because that was the only pair
/// that could both be the lone child.
fn has_receiver(node: &Node<'_>) -> Option<bool> {
    Some(node.as_call_node()?.receiver().is_some())
}

/// Whether a call, plain or operator-assigned, is safe-navigated (`&.`).
///
/// False for anything that is not a call, so non-calls compare equal here and
/// the distinction costs nothing everywhere it does not apply.
fn safe_navigation(node: &Node<'_>) -> bool {
    call_operator(node).is_some_and(|l| l.as_slice() == b"&.")
}

/// The `.`, `&.` or `::` of a call, plain or operator-assigned. The one reader
/// of it, so what matching tells apart and what a rewrite writes stay the same.
pub(crate) fn call_operator<'pr>(node: &Node<'pr>) -> Option<ruby_prism::Location<'pr>> {
    match node {
        Node::CallNode { .. } => node.as_call_node()?.call_operator_loc(),
        Node::CallOperatorWriteNode { .. } => {
            node.as_call_operator_write_node()?.call_operator_loc()
        }
        Node::CallOrWriteNode { .. } => node.as_call_or_write_node()?.call_operator_loc(),
        Node::CallAndWriteNode { .. } => node.as_call_and_write_node()?.call_operator_loc(),
        _ => None,
    }
}

/// The receiver of a call, plain or operator-assigned.
pub(crate) fn call_receiver<'pr>(node: &Node<'pr>) -> Option<Node<'pr>> {
    match node {
        Node::CallNode { .. } => node.as_call_node()?.receiver(),
        Node::CallOperatorWriteNode { .. } => node.as_call_operator_write_node()?.receiver(),
        Node::CallOrWriteNode { .. } => node.as_call_or_write_node()?.receiver(),
        Node::CallAndWriteNode { .. } => node.as_call_and_write_node()?.receiver(),
        _ => None,
    }
}

/// Whether a node is a call's operator assignment (`x.a += 1`, `||=`, `&&=`),
/// which calls the reader and the writer through one message.
pub(crate) fn is_operator_assignment(node: &Node<'_>) -> bool {
    matches!(
        node,
        Node::CallOperatorWriteNode { .. }
            | Node::CallOrWriteNode { .. }
            | Node::CallAndWriteNode { .. }
    )
}

/// Atoms match pairwise, except that a name atom which *is* a placeholder acts
/// as a wildcard over the corresponding target name (`x.$M`, `def $M`).
fn match_atoms<'pr>(
    pattern: &Node<'_>,
    target: &Node<'pr>,
    prepared: &Prepared,
    env: &mut Env<'pr>,
    forbidden: &Forbidden,
) -> bool {
    let (pa, ta) = (generated::atoms(pattern), generated::atoms(target));
    if pa.len() != ta.len() {
        return false;
    }
    pa.iter().zip(&ta).all(|(p, t)| match (p, t) {
        // A symbol's name is a *value* atom, not a constant one, so `:$M` and a
        // label key `$K:` reach here rather than the Name arm below. Without
        // this a metavariable in label position silently matched nothing.
        (Atom::Value(pn), Atom::Value(tn)) => match std::str::from_utf8(pn)
            .ok()
            .and_then(|s| prepared.bindings.get_key_value(s))
        {
            Some((_, binding)) => match &binding.name {
                None => true,
                Some(name) => bind(env, name, Bound::Name(tn.clone()), forbidden),
            },
            None => pn == tn,
        },
        (Atom::Name(pn), Atom::Name(tn)) => match std::str::from_utf8(pn)
            .ok()
            .and_then(|s| prepared.bindings.get_key_value(s))
        {
            Some((_, binding)) => match &binding.name {
                None => true,
                Some(name) => bind(env, name, Bound::Name(tn.clone()), forbidden),
            },
            None => pn == tn,
        },
        _ => p == t,
    })
}

/// Match child sequences, with `*$NAME` absorbing zero or more siblings.
///
/// Naive leftmost backtracking, shortest-first: deterministic, and adequate
/// because real patterns carry at most one or two sequence metavariables per
/// list while argument lists run to tens of elements.
fn match_children<'pr>(
    pattern: &[Node<'_>],
    target: &[Node<'pr>],
    prepared: &Prepared,
    env: &mut Env<'pr>,
    forbidden: &Forbidden,
) -> bool {
    let Some((head, rest)) = pattern.split_first() else {
        return target.is_empty();
    };

    if let Some(key) = splat_placeholder(head, &prepared.bindings) {
        let name = prepared.bindings.get(key).and_then(|b| b.name.clone());
        // Keyword arguments go to a later keyword slot when there is one, as in
        // Ruby; letting the run take them too is a second binding of one call.
        let keywords_later = rest
            .iter()
            .any(|p| matches!(p, Node::KeywordHashNode { .. }));
        for take in 0..=target.len() {
            if keywords_later
                && target[..take]
                    .iter()
                    .any(|t| matches!(t, Node::KeywordHashNode { .. }))
            {
                break;
            }
            let mut trial = env.clone();
            let absorbed: Vec<Node> = target[..take].iter().map(generated::dup).collect();
            if let Some(name) = &name
                && !bind(&mut trial, name, Bound::Many(absorbed), forbidden)
            {
                continue;
            }
            if match_children(rest, &target[take..], prepared, &mut trial, forbidden) {
                *env = trial;
                return true;
            }
        }
        return false;
    }

    // `def foo(*$P)` against a `def` that has no parameter list: Prism gives a
    // zero-arity definition no `ParametersNode` at all, so the pattern carries a
    // child the target lacks and positional alignment pairs the parameters
    // against the body. "Any parameters" has to include none, so let it absorb
    // nothing and carry on.
    if let Some(name) = lone_rest_placeholder(head, prepared)
        && !target
            .first()
            .is_some_and(|t| matches!(t, Node::ParametersNode { .. }))
    {
        let mut trial = env.clone();
        if bind(&mut trial, &name, Bound::Many(Vec::new()), forbidden)
            && match_children(rest, target, prepared, &mut trial, forbidden)
        {
            *env = trial;
            return true;
        }
    }

    let Some((t_head, t_rest)) = target.split_first() else {
        // Target exhausted, pattern not. Prism gives `foo()` no arguments node
        // at all, so `foo(*$REST)` -- whose argument list can absorb nothing --
        // has one child the target lacks. Let such a subtree vanish.
        return pattern
            .iter()
            .all(|p| vanishes(p, prepared, env, forbidden));
    };
    // Placeholders are wildcards and must stay ones: `$X` is spelled as a bare
    // call, so every check below that reads a call has to let it past first.
    let head_is_placeholder = placeholder(head, &prepared.bindings).is_some();

    let mut trial = env.clone();
    // Child position is what restricts `same_identifier` to below the pattern
    // root; see its doc for why the root must not get it. Tried first because
    // `match_node` binds into `trial` as it goes, so it cannot be fallen back
    // from -- and placeholders are excluded, being bare names themselves.
    let head_corresponds = !head_is_placeholder && same_identifier(head, t_head);
    if (head_corresponds || match_node(head, t_head, prepared, &mut trial, forbidden))
        && match_children(rest, t_rest, prepared, &mut trial, forbidden)
    {
        *env = trial;
        return true;
    }
    false
}

/// Whether a pattern subtree can match *nothing at all*, binding any sequence
/// metavariables inside it to the empty sequence.
///
/// This exists because absence and emptiness are different in Prism: a call
/// with no arguments has no arguments node, not an empty one.
fn vanishes<'pr>(
    pattern: &Node<'_>,
    prepared: &Prepared,
    env: &mut Env<'pr>,
    forbidden: &Forbidden,
) -> bool {
    if let Some(key) = splat_placeholder(pattern, &prepared.bindings) {
        return match prepared.bindings.get(key).and_then(|b| b.name.clone()) {
            None => true,
            Some(name) => bind(env, &name, Bound::Many(Vec::new()), forbidden),
        };
    }
    // `def foo(*$P)` against a target with no parameter list at all: Prism gives
    // a zero-arity `def` no `ParametersNode`, so the pattern has one child the
    // target lacks. "Any parameters" has to include none.
    if let Some(name) = lone_rest_placeholder(pattern, prepared) {
        return bind(env, &name, Bound::Many(Vec::new()), forbidden);
    }
    // `def foo; $B; end` against a method with an empty body, for the same
    // reason: Prism gives `def label; end` no body node, so the pattern carries
    // a child the target lacks and "any body" has to include none. Without it
    // the flagship rename matched every call site and not the definition, and
    // exited 0 on a tree that raises `NoMethodError` (D121).
    if let Some(name) = lone_body_placeholder(pattern, prepared) {
        return bind(env, &name, Bound::Many(Vec::new()), forbidden);
    }
    if is_anonymous_body(pattern, prepared) {
        return true;
    }
    // A container with no atoms of its own vanishes if everything inside it does.
    generated::atoms(pattern).is_empty()
        && !generated::children(pattern).is_empty()
        && generated::children(pattern)
            .iter()
            .all(|c| vanishes(c, prepared, env, forbidden))
}

/// The pattern's meaningful root, with Prism's `ProgramNode`/`StatementsNode`
/// wrapper stripped. A single-statement pattern matches a node; the wrapper is
/// an artefact of parsing a fragment as a program.
pub(crate) fn pattern_root<'pr>(root: &Node<'pr>) -> Option<Node<'pr>> {
    let program = root.as_program_node()?;
    let body = program.statements().body();
    let first = body.iter().next()?;
    (body.iter().count() == 1).then_some(first)
}

/// Whether an environment satisfies a rule's `where:` constraints.
///
/// Checked after a structural match rather than threaded through it: the
/// bindings are already known by then, and keeping the two separate means a
/// constraint can never change *what* matched, only whether it counts.
/// Why a match was rejected, and whether a different binding could help.
///
/// The detail exists to be *reported*: a rule author iterating on a `where:`
/// clause needs to know which constraint declined a site and what the binding
/// actually was. It was computed and discarded until `-e` learned to print it.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    Ok,
    /// The match is in the wrong place; no rebinding can fix that.
    WrongScope(ScopeMiss),
    /// This capture's binding failed a constraint. A different binding of the
    /// same metavariable might satisfy it, so the match is worth retrying.
    BadBinding {
        capture: String,
        miss: ConstraintMiss,
    },
    /// A rule that `Rule::validate` should have refused before any file was
    /// read. Reaching here means the pre-validation has a hole -- distinct from
    /// a scope miss, which it used to be reported as.
    Bug(&'static str),
}

/// Why the match was in the wrong place.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ScopeMiss {
    Inside {
        wanted: String,
        found: Vec<String>,
    },
    Singleton {
        wanted: bool,
    },
    /// An `@name` where `self` is not provably an instance of the class.
    NotInstance {
        found: SelfIs,
    },
    /// No `attr_*` the rename moves declares `name`, so `@name` is not its
    /// variable.
    NotBacked {
        name: String,
    },
    /// `last_link:` wanted, and the match was (`true`) or was not chained.
    LastLink {
        wanted: bool,
    },
}

/// Which constraint declined the binding, and what it saw.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ConstraintMiss {
    Name {
        actual: Option<String>,
        allowed: Vec<String>,
    },
    NameNot {
        actual: String,
    },
    /// `resolved: None` is the distinction worth having: receiver narrowing is
    /// conservative, so "rwr could not resolve this receiver at all" and "it
    /// resolved to the wrong class" are different problems with different
    /// fixes, and they were indistinguishable.
    Type {
        resolved: Option<String>,
        wanted: String,
        /// Resolved to the right class, but `Account.foo` where the rule means
        /// `account.foo` or the reverse.
        wrong_kind: bool,
    },
    /// `resolved: None` means the receiver did not resolve at all, which fails
    /// an exclusion rather than passing it -- see `Constraint::type_not`.
    TypeNot {
        resolved: Option<String>,
        excluded: Vec<String>,
    },
    Is {
        wanted: NodeKind,
    },
    Value {
        allowed: Vec<String>,
    },
    /// `value: None` means the capture is not a string literal without
    /// interpolation.
    Prefix {
        value: Option<String>,
        prefixes: Vec<String>,
    },
    Contains {
        pattern: String,
    },
    Length {
        actual: Option<usize>,
        wanted: usize,
    },
    SameNameAs {
        other: String,
    },
    /// The receiver resolved, but its `name=` is hand-written rather than
    /// declared by an `attr_accessor` / `attr_writer`, so the rename that moved
    /// `name` did not move `name=` with it.
    MacroWriter {
        name: String,
        resolved: String,
        /// The site is an operator assignment, which reads `name` as well, so
        /// leaving it behind is half a rename rather than another method's call.
        op_assign: bool,
    },
    /// An `attr_*` this rename would move to a name no `attr_*` can declare.
    AttrName {
        new: String,
    },
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn verdict(
    found: &Match<'_>,
    constraints: &HashMap<String, Constraint>,
    contained: &HashMap<String, Prepared>,
    scope: &Scope,
    hierarchy: &Hierarchy,
    sigs: &crate::sigs::Signatures,
) -> Verdict {
    if let Some(backing) = &scope.backing {
        if found.self_is != SelfIs::Instance {
            return Verdict::WrongScope(ScopeMiss::NotInstance {
                found: found.self_is,
            });
        }
        if let Some(class) = &scope.inside
            && !hierarchy.backs(class, &backing.name)
        {
            return Verdict::WrongScope(ScopeMiss::NotBacked {
                name: backing.name.clone(),
            });
        }
    }
    if let Some(wanted) = &scope.inside {
        let here = enclosing_class(&found.scope);
        // `same_class` rather than `==`: both sides are names of a class, and
        // which class a name means is the hierarchy's question, not a string
        // comparison's. With no hierarchy built it *is* a string comparison, so
        // a rule that asks nothing about classes behaves exactly as before.
        let reached = here.as_deref().is_some_and(|s| {
            hierarchy.same_class(s, wanted)
                || (scope.subclasses.unwrap_or(false)
                    && (hierarchy.descends_from(s, wanted)
                        // A concern's `def` is the class's own method, written
                        // elsewhere. residue has consulted the hierarchy for
                        // this since it shipped and the matcher never did, so a
                        // rename moved every call site and declined the very
                        // definition the same run reported -- self-contradictory
                        // output, and the half-applied tree D122 flags.
                        //
                        // Instance context only: `extend M` puts the identical
                        // `def` on the singleton table, where a `#` rename must
                        // not reach it.
                        || (scope.singleton == Some(false)
                            && hierarchy.may_rename_into(s, wanted))))
        });
        if !reached {
            return Verdict::WrongScope(ScopeMiss::Inside {
                wanted: wanted.clone(),
                found: found.scope.clone(),
            });
        }
    }
    if let Some(wanted) = scope.singleton
        && found.singleton != wanted
        // `extend self` and `module_function` put one method on both tables, so
        // a `def foo` in such a module *is* the class method and the singleton
        // flag stops discriminating. Without this a rename of `Util.foo`
        // rewrote every call and filed the definition as residue.
        && !enclosing_class(&found.scope)
            .is_some_and(|class| hierarchy.extends_itself(&class))
    {
        return Verdict::WrongScope(ScopeMiss::Singleton { wanted });
    }
    if let Some(wanted) = scope.last_link
        && found.chained == wanted
    {
        return Verdict::WrongScope(ScopeMiss::LastLink { wanted });
    }

    for (key, constraint) in constraints {
        let short = key.trim_start_matches('$').to_string();
        let Some(bound) = found.env.get(&short) else {
            // A constraint naming a metavariable the pattern does not bind is a
            // rule bug. Refuse rather than silently ignoring it.
            return Verdict::Bug("a constraint names a capture the pattern never binds");
        };

        if let Some(other) = &constraint.same_name_as {
            let Some(other_bound) = found.env.get(other.trim_start_matches('$')) else {
                return Verdict::Bug("`same_name_as:` names a capture the pattern never binds");
            };
            // Across node kinds, and only across them: the correspondence this
            // constraint exists for is a name against a **read** of it, as
            // `{foo: foo}` pairs a symbol key with a variable. Where neither
            // side reads anything the two are just equal literals, and calling
            // that "the same name" made the shipped shorthand rule rewrite
            // `{a: :a}` to `{a:}` -- a different program that still parses, so
            // no `ruby -c` oracle would have caught it.
            let a_read = reads_identifier(bound) || reads_identifier(other_bound);
            match (identifier_of(bound), identifier_of(other_bound)) {
                (Some(a), Some(b)) if a == b && a_read => {}
                _ => {
                    return Verdict::BadBinding {
                        capture: short,
                        miss: ConstraintMiss::SameNameAs {
                            other: other.clone(),
                        },
                    };
                }
            }
        }

        if let Some(allowed) = &constraint.name {
            let actual = match bound {
                Bound::Name(bytes) => Some(bytes.clone()),
                Bound::One(node) => bare_name(node),
                Bound::Many(_) => None,
            };
            if !actual
                .as_ref()
                .is_some_and(|a| allowed.iter().any(|n| n.as_bytes() == a.as_slice()))
            {
                return Verdict::BadBinding {
                    capture: short,
                    miss: ConstraintMiss::Name {
                        actual: actual.map(|a| String::from_utf8_lossy(&a).into_owned()),
                        allowed: allowed.clone(),
                    },
                };
            }
        }

        // `attr_accessor :big?` raises NameError when the class loads, and
        // there is nothing to write instead.
        if let Some(attr) = &constraint.renames_attr
            && !attr
                .new
                .chars()
                .next_back()
                .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            return Verdict::BadBinding {
                capture: short,
                miss: ConstraintMiss::AttrName {
                    new: attr.new.clone(),
                },
            };
        }

        if let Some(excluded) = &constraint.name_not {
            let actual = match bound {
                Bound::Name(bytes) => Some(bytes.clone()),
                Bound::One(node) => bare_name(node),
                Bound::Many(_) => None,
            };
            // No identifier passes: nothing that is not one can be one of these.
            if let Some(actual) = actual
                && excluded.iter().any(|n| n.as_bytes() == actual.as_slice())
            {
                return Verdict::BadBinding {
                    capture: short,
                    miss: ConstraintMiss::NameNot {
                        actual: String::from_utf8_lossy(&actual).into_owned(),
                    },
                };
            }
        }

        if let Some(wanted) = constraint.is
            && !is_kind(bound, wanted)
        {
            return Verdict::BadBinding {
                capture: short,
                miss: ConstraintMiss::Is { wanted },
            };
        }

        if let Some(allowed) = &constraint.value {
            let hit = match bound {
                Bound::One(node) => allowed.iter().any(|v| literal_matches(v, node)),
                _ => false,
            };
            if !hit {
                return Verdict::BadBinding {
                    capture: short,
                    miss: ConstraintMiss::Value {
                        allowed: allowed.clone(),
                    },
                };
            }
        }

        if let Some(prefixes) = &constraint.prefix {
            let value = match bound {
                Bound::One(node) => string_value(node),
                _ => None,
            };
            let hit = value
                .as_deref()
                .is_some_and(|v| prefixes.iter().any(|p| v.starts_with(p.as_bytes())));
            if !hit {
                return Verdict::BadBinding {
                    capture: short,
                    miss: ConstraintMiss::Prefix {
                        value: value.map(|v| String::from_utf8_lossy(&v).into_owned()),
                        prefixes: prefixes.clone(),
                    },
                };
            }
        }

        if constraint.contains.is_some() {
            let Some(sub) = contained.get(&short) else {
                // A `contains:` whose pattern did not prepare is a rule bug.
                return Verdict::Bug("a `contains:` sub-pattern failed to prepare");
            };
            let miss = || ConstraintMiss::Contains {
                pattern: sub.source.clone(),
            };
            let Bound::One(node) = bound else {
                return Verdict::BadBinding {
                    capture: short,
                    miss: miss(),
                };
            };
            if !holds_within(node, sub, &found.env) {
                return Verdict::BadBinding {
                    capture: short,
                    miss: miss(),
                };
            }
        }

        if let Some(wanted) = constraint.length {
            // Counted in characters rather than bytes: `tr` maps characters, so
            // a two-byte `é` is still one of them.
            let Some(content) = literal_content(bound) else {
                return Verdict::BadBinding {
                    capture: short,
                    miss: ConstraintMiss::Length {
                        actual: None,
                        wanted,
                    },
                };
            };
            let actual = content.chars().count();
            if actual != wanted {
                return Verdict::BadBinding {
                    capture: short,
                    miss: ConstraintMiss::Length {
                        actual: Some(actual),
                        wanted,
                    },
                };
            }
        }

        if let Some(wanted) = &constraint.receiver_type {
            let unresolved = |wrong_kind: bool, resolved: Option<String>| Verdict::BadBinding {
                capture: short.clone(),
                miss: ConstraintMiss::Type {
                    resolved,
                    wanted: wanted.clone(),
                    wrong_kind,
                },
            };
            let Bound::One(node) = bound else {
                return unresolved(false, None);
            };
            // Unresolved means "not known to be this type", never "assume yes".
            let at = Where {
                scope: &found.scope,
                singleton: found.singleton,
                locals: &found.locals,
                sigs,
                hierarchy,
            };
            let Some(resolved) = resolve_type(node, &at) else {
                return unresolved(false, None);
            };
            // Through constant aliases on both sides: `Alias = Account` makes
            // the two names one class, so a rule naming either must reach code
            // written with the other.
            let got = resolved.class_name();
            let matches_class = hierarchy.same_class(got, wanted)
                || (constraint.subclasses.unwrap_or(false) && hierarchy.descends_from(got, wanted));
            if !matches_class {
                return unresolved(false, Some(resolved.class_name().to_string()));
            }
            // `Account.foo` and `account.foo` are different methods, so a
            // constraint must say which it means -- unless the receiver is a
            // module that extends itself, where they are the same method and
            // the distinction has nothing to separate.
            if resolved.is_instance() != constraint.wants_instance()
                && !hierarchy.extends_itself(resolved.class_name())
            {
                return unresolved(true, Some(resolved.class_name().to_string()));
            }
            // A writer call site moves only when the writer came from the same
            // macro as the reader, so that the edit renaming one has already
            // renamed the other. Two hand-written `def`s are two methods.
            if let Some(name) = &constraint.macro_writer
                && !(if resolved.is_instance() {
                    hierarchy.macro_writer(got, name)
                } else {
                    hierarchy.singleton_macro_writer(got, name)
                })
            {
                return Verdict::BadBinding {
                    capture: short.clone(),
                    miss: ConstraintMiss::MacroWriter {
                        name: name.clone(),
                        resolved: got.to_string(),
                        op_assign: is_operator_assignment(&found.node),
                    },
                };
            }
        }

        if let Some(excluded) = &constraint.type_not {
            let refused = |resolved: Option<String>| Verdict::BadBinding {
                capture: short.clone(),
                miss: ConstraintMiss::TypeNot {
                    resolved,
                    excluded: excluded.clone(),
                },
            };
            // An unresolved receiver fails, where `name_not:` would pass. The
            // asymmetry is the point: this must not widen on missing data.
            let Bound::One(node) = bound else {
                return refused(None);
            };
            let at = Where {
                scope: &found.scope,
                singleton: found.singleton,
                locals: &found.locals,
                sigs,
                hierarchy,
            };
            let Some(resolved) = resolve_type(node, &at) else {
                return refused(None);
            };
            // Kind is not consulted: "not a boolean" means neither a boolean nor
            // the class object for one.
            let name = resolved.class_name();
            if excluded
                .iter()
                .any(|e| name == e.as_str() || hierarchy.descends_from(name, e))
            {
                return refused(Some(name.to_string()));
            }
        }
    }
    Verdict::Ok
}

/// Whether `sub` matches somewhere inside `node`, agreeing with `outer` on
/// every metavariable the two patterns share.
///
/// The agreement is what makes containment useful rather than merely true.
/// `$R.each { |$X| $B }` with `$B` containing `$X.$INNER` has to mean *that*
/// block's parameter; without the check it would match any call on anything.
fn holds_within(node: &Node<'_>, sub: &Prepared, outer: &Env<'_>) -> bool {
    let parsed = ruby_prism::parse(sub.source.as_bytes());
    let root = parsed.node();
    let Some(root) = pattern_root(&root) else {
        return false;
    };
    // The sub-pattern carries no constraints of its own: agreement with the
    // outer bindings is the only condition, and it is checked below.
    let criteria = Criteria::none();
    search(&root, node, sub, &criteria).iter().any(|hit| {
        // A bare `*` belongs to the pattern it is written in, as `_` does.
        hit.env
            .iter()
            .filter(|(name, _)| !super::metavar::is_bare(name))
            .all(|(name, bound)| outer.get(name).is_none_or(|theirs| agree(bound, theirs)))
    })
}

/// Whether two bindings of the same metavariable refer to the same thing.
///
/// By *identifier* where both name one, and by source span otherwise. The
/// distinction matters for the case containment exists to serve: in
/// `$R.each { |$X| $B }` the outer `$X` binds the block's **parameter** while
/// the inner one binds a **read** of it. Same variable, different nodes, and
/// comparing spans would say they disagree.
fn agree(a: &Bound<'_>, b: &Bound<'_>) -> bool {
    match (identifier_of(a), identifier_of(b)) {
        (Some(x), Some(y)) => x == y,
        _ => fingerprint(a) == fingerprint(b),
    }
}

/// Whether a binding is of the kind a constraint asked for.
///
/// A capture in a *name* position -- `$C` in `$C = [...]`, `$M` in `$R.$M` --
/// binds an identifier rather than a node, because Prism carries those as atoms
/// on the parent. There is no node to classify, so the identifier's own spelling
/// answers the only question that can be asked of it: Ruby constants start with
/// an uppercase letter and nothing else does.
fn is_kind(bound: &Bound<'_>, wanted: NodeKind) -> bool {
    let node = match bound {
        Bound::One(node) => node,
        Bound::Name(bytes) => {
            return wanted == NodeKind::Constant
                && bytes.first().is_some_and(u8::is_ascii_uppercase);
        }
        Bound::Many(_) => return false,
    };
    match wanted {
        NodeKind::Constant => matches!(
            node,
            Node::ConstantReadNode { .. } | Node::ConstantPathNode { .. }
        ),
        NodeKind::Symbol => matches!(node, Node::SymbolNode { .. }),
        // An interpolated string is a different node, which is what keeps
        // `gsub("#{a}", "b")` out of a rule that assumes a literal.
        NodeKind::String => matches!(node, Node::StringNode { .. }),
        NodeKind::Integer => matches!(node, Node::IntegerNode { .. }),
        NodeKind::Array => matches!(node, Node::ArrayNode { .. }),
        NodeKind::Hash => matches!(node, Node::HashNode { .. }),
    }
}

/// Whether `source` is exactly one scalar Ruby literal, for `value:` (D131).
pub(crate) fn is_literal_source(source: &str) -> bool {
    let parsed = ruby_prism::parse(source.as_bytes());
    if parsed.errors().count() > 0 {
        return false;
    }
    pattern_root(&parsed.node()).is_some_and(|node| {
        matches!(
            node,
            Node::IntegerNode { .. }
                | Node::FloatNode { .. }
                | Node::RationalNode { .. }
                | Node::ImaginaryNode { .. }
                | Node::StringNode { .. }
                | Node::SymbolNode { .. }
                | Node::NilNode { .. }
                | Node::TrueNode { .. }
                | Node::FalseNode { .. }
        )
    })
}

/// Whether a literal written as Ruby source equals `node` by `match:`'s own
/// equality.
fn literal_matches(source: &str, node: &Node<'_>) -> bool {
    let parsed = ruby_prism::parse(source.as_bytes());
    pattern_root(&parsed.node()).is_some_and(|lit| compare::node_eq(&lit, node))
}

/// Whether two literals written as Ruby source are the same value.
pub(crate) fn same_literal(a: &str, b: &str) -> bool {
    let parsed = ruby_prism::parse(b.as_bytes());
    pattern_root(&parsed.node()).is_some_and(|node| literal_matches(a, &node))
}

/// Whether metavariable `name` appears anywhere in the pattern as a node,
/// rather than only as a name atom (`$M` in `$R.$M`), which binds no node.
pub(crate) fn binds_a_node(prepared: &Prepared, name: &str) -> bool {
    fn walk(node: &Node<'_>, prepared: &Prepared, name: &str) -> bool {
        placeholder(node, &prepared.bindings)
            .and_then(|key| prepared.bindings.get(key))
            .is_some_and(|b| b.name.as_deref() == Some(name))
            || generated::children(node)
                .iter()
                .any(|c| walk(c, prepared, name))
    }
    let parsed = ruby_prism::parse(prepared.source.as_bytes());
    walk(&parsed.node(), prepared, name)
}

/// A string literal's value, escapes decoded and `"a" "b"` joined -- `None`
/// where any part is interpolated, so the value needs evaluating.
fn string_value(node: &Node<'_>) -> Option<Vec<u8>> {
    if let Some(s) = node.as_string_node() {
        return Some(s.unescaped().to_vec());
    }
    let mut out = Vec::new();
    for part in node.as_interpolated_string_node()?.parts().iter() {
        out.extend(string_value(&part)?);
    }
    Some(out)
}

/// The text a literal carries, for the bindings where that question has an
/// answer.
fn literal_content(bound: &Bound<'_>) -> Option<String> {
    let bytes = match bound {
        Bound::Name(bytes) => bytes.clone(),
        Bound::One(node) => match node {
            Node::StringNode { .. } => node.as_string_node()?.unescaped().to_vec(),
            Node::SymbolNode { .. } => node.as_symbol_node()?.unescaped().to_vec(),
            _ => return None,
        },
        Bound::Many(_) => return None,
    };
    String::from_utf8(bytes).ok()
}

/// Whether a binding is an expression that **reads** an identifier, as opposed
/// to text that merely names one.
///
/// `foo` is a read; `:foo`, and a bare name carried as an atom on its parent,
/// are not. The difference is the whole of `{foo: foo}` against `{foo: :foo}`.
fn reads_identifier(bound: &Bound<'_>) -> bool {
    matches!(bound, Bound::One(node) if bare_name(node).is_some())
}

/// The identifier a binding names, across node kinds.
///
/// A symbol key and a variable read are different nodes carrying the same name,
/// which is exactly the correspondence `{foo: foo}` turns on.
fn identifier_of(bound: &Bound<'_>) -> Option<Vec<u8>> {
    match bound {
        Bound::Name(bytes) => Some(bytes.clone()),
        Bound::One(node) => match node {
            Node::SymbolNode { .. } => Some(node.as_symbol_node()?.unescaped().to_vec()),
            _ => bare_name(node),
        },
        Bound::Many(_) => None,
    }
}

/// The class a variable is assigned from, when the assignment says so outright.
///
/// Covers locals and instance variables alike. Instance variables are 5.7% of
/// rails call receivers and overwhelmingly assigned once in `initialize`.
fn assigned_class(
    node: &Node<'_>,
    scope: &[String],
    hierarchy: &Hierarchy,
) -> Option<(String, String)> {
    let (name, value) = match node {
        Node::LocalVariableWriteNode { .. } => {
            let write = node.as_local_variable_write_node()?;
            (write.name().as_slice().to_vec(), write.value())
        }
        Node::InstanceVariableWriteNode { .. } => {
            let write = node.as_instance_variable_write_node()?;
            (write.name().as_slice().to_vec(), write.value())
        }
        _ => return None,
    };
    let call = value.as_call_node()?;
    if call.name().as_slice() != b"new" {
        return None;
    }
    // `X.new` yields an *instance*, whatever the receiver's own kind was. The
    // receiver is a constant, so locals and signatures have nothing to say --
    // but the scope does, because which class `X` names depends on where it is
    // written (D100).
    let empty = crate::sigs::Signatures::default();
    let locals = HashMap::new();
    let class = resolve_type(
        &call.receiver()?,
        &Where {
            scope,
            singleton: false,
            locals: &locals,
            sigs: &empty,
            hierarchy,
        },
    )?;
    Some((
        String::from_utf8(name).ok()?,
        class.class_name().to_string(),
    ))
}

/// Seed every instance-variable assignment in a class body.
///
/// Ruby does not care what order methods appear in, so neither should rwr: a
/// read written above the `initialize` that assigns it must still resolve.
fn collect_ivars(
    class: &Node<'_>,
    locals: &mut HashMap<String, String>,
    scope: &[String],
    hierarchy: &Hierarchy,
) {
    let mut stack = vec![generated::dup(class)];
    while let Some(node) = stack.pop() {
        if matches!(node, Node::InstanceVariableWriteNode { .. })
            && let Some((name, class)) = assigned_class(&node, scope, hierarchy)
        {
            locals.insert(name, class);
        }
        stack.extend(generated::children(&node));
    }
}

/// The local names a block's parameters bind, which shadow the outer scope.
///
/// A block parameter is a fresh binding for the length of the block, whatever
/// the name meant outside it. Carrying the outer binding in claimed
/// `[Gadget.new].each { |t| t.display_name }` for whatever `t` was before --
/// a wrong rewrite, where forgetting the name merely declines.
///
/// Deliberately over-inclusive: it walks the parameter list whole, so a
/// default value's own block contributes its parameters too. Shadowing a name
/// that was not shadowed only ever drops a binding, and a dropped binding
/// declines.
fn block_parameter_names(node: &Node<'_>) -> Vec<String> {
    let parameters = match node {
        Node::BlockNode { .. } => node.as_block_node().and_then(|b| b.parameters()),
        Node::LambdaNode { .. } => node.as_lambda_node().and_then(|l| l.parameters()),
        _ => return Vec::new(),
    };
    let Some(parameters) = parameters else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut stack = vec![parameters];
    while let Some(node) = stack.pop() {
        let name = match &node {
            Node::RequiredParameterNode { .. } => {
                node.as_required_parameter_node().map(|n| n.name())
            }
            Node::OptionalParameterNode { .. } => {
                node.as_optional_parameter_node().map(|n| n.name())
            }
            Node::RestParameterNode { .. } => node.as_rest_parameter_node().and_then(|n| n.name()),
            Node::RequiredKeywordParameterNode { .. } => {
                node.as_required_keyword_parameter_node().map(|n| n.name())
            }
            Node::OptionalKeywordParameterNode { .. } => {
                node.as_optional_keyword_parameter_node().map(|n| n.name())
            }
            Node::KeywordRestParameterNode { .. } => {
                node.as_keyword_rest_parameter_node().and_then(|n| n.name())
            }
            Node::BlockParameterNode { .. } => {
                node.as_block_parameter_node().and_then(|n| n.name())
            }
            // `|a; b|` -- declared block-local, and shadowing is its whole job.
            Node::BlockLocalVariableNode { .. } => {
                node.as_block_local_variable_node().map(|n| n.name())
            }
            _ => None,
        };
        if let Some(name) = name
            && let Ok(name) = String::from_utf8(name.as_slice().to_vec())
        {
            out.push(name);
        }
        stack.extend(generated::children(&node));
    }
    out
}

/// The variable a receiver reads, for looking up an inferred class.
///
/// An instance variable read is not a `bare_name` -- it has no method call
/// behind it -- so it needs its own accessor.
fn variable_name(node: &Node<'_>) -> Option<Vec<u8>> {
    match node {
        Node::InstanceVariableReadNode { .. } => Some(
            node.as_instance_variable_read_node()?
                .name()
                .as_slice()
                .to_vec(),
        ),
        _ => bare_name(node),
    }
}

/// Whether a receiver is the class object or an instance of it.
///
/// `Account.display_name` and `account.display_name` name **different
/// methods**. Collapsing them made a rename of one rewrite the other -- a
/// silent wrong edit, which is the failure the whole design exists to prevent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Receiver {
    /// An instance, as in `Account#display_name`.
    Instance(String),
    /// The class object itself, as in `Account.display_name`.
    Class(String),
}

impl Receiver {
    pub(crate) fn class_name(&self) -> &str {
        match self {
            Receiver::Instance(n) | Receiver::Class(n) => n,
        }
    }

    pub(crate) fn is_instance(&self) -> bool {
        matches!(self, Receiver::Instance(_))
    }
}

/// The class a receiver node denotes, where syntax alone can tell.
///
/// Covers the buckets measurement (b) found dominant -- constants (14.3%) and
/// explicit self (0.8%) -- and returns `None` for locals, ivars and chains
/// (39.4%), which need inference this does not yet do. `None` narrows the match
/// away rather than admitting it, so the constraint is always conservative.
/// What is known about the place a receiver expression sits.
///
/// Bundled because resolution recurses through chains, and threading four
/// arguments through that by hand is how one of them ends up stale.
pub(crate) struct Where<'a> {
    /// Enclosing class and module names, outermost first.
    pub scope: &'a [String],
    /// Whether the match sits in singleton context.
    pub singleton: bool,
    /// Local and instance variables assigned from a constructor.
    pub locals: &'a HashMap<String, String>,
    /// Return types stated by Sorbet signatures, when the repo has any.
    pub sigs: &'a crate::sigs::Signatures,
    /// What the run knows about classes, for reading a written constant the way
    /// Ruby reads it at this position (D100).
    pub hierarchy: &'a Hierarchy,
}

pub(crate) fn resolve_type(node: &Node<'_>, at: &Where<'_>) -> Option<Receiver> {
    let (scope, singleton) = (at.scope, at.singleton);
    match node {
        // A constant names the class *object*, so a call on it dispatches to a
        // singleton method. Spelled the way `scope_name_of` spells the
        // declaration, and read where it was written: `Account` inside `module
        // Billing` is `Billing::Account`, as it is for a superclass or a mixin.
        // Taking either spelling literally made namesakes one class on the call
        // side, and `same_class` short-circuits on string equality, so the
        // hierarchy could not separate them afterwards (D100).
        Node::ConstantReadNode { .. } | Node::ConstantPathNode { .. } => qualified(node)
            .map(|written| {
                at.hierarchy
                    .written_at(&written, enclosing_class(scope).as_deref())
            })
            .map(Receiver::Class),
        // `self` is the class inside `def self.x` or `class << self`, and an
        // instance inside an ordinary method body. Named in full, the way a
        // constant receiver is: the last segment alone is a different class
        // from the one this code sits in whenever a namesake exists, and in a
        // `class << self` body it is not a class name at all.
        Node::SelfNode { .. } => enclosing_class(scope).map(|n| {
            if singleton {
                Receiver::Class(n)
            } else {
                Receiver::Instance(n)
            }
        }),
        // A chained receiver: `Widget.new.foo`, `thing.dup.foo`.
        //
        // Measured before building: chained receivers are 15.8% of call sites
        // in rails and 27% in a Rails app, but they are not one problem.
        // Following a chain in general needs to know what a method *returns*,
        // and only 2-4% of method definitions say that syntactically -- 70% end
        // in another call, so resolution recurses into more unknowns. What is
        // free is the chain that carries its own answer, and `new` is the
        // commonest such inner call in all three corpora (docs/internal/scaling.md).
        // A local or instance variable whose assignment named a class.
        Node::LocalVariableReadNode { .. } | Node::InstanceVariableReadNode { .. } => {
            variable_name(node)
                .and_then(|n| String::from_utf8(n).ok())
                .and_then(|n| at.locals.get(&n).cloned())
                .map(Receiver::Instance)
        }
        // A chained receiver: `Widget.new.foo`, `thing.dup.foo`, and -- where a
        // signature says so -- `parser.document.foo`.
        Node::CallNode { .. } => {
            let call = node.as_call_node()?;
            let name = call.name();
            match name.as_slice() {
                // `Widget.new` is an instance of Widget, said outright.
                b"new" => match call.receiver()? {
                    receiver @ (Node::ConstantReadNode { .. } | Node::ConstantPathNode { .. }) => {
                        match resolve_type(&receiver, at)? {
                            Receiver::Class(name) => Some(Receiver::Instance(name)),
                            Receiver::Instance(_) => None,
                        }
                    }
                    _ => None,
                },
                // Methods that hand their receiver back, so the type passes
                // through. Deliberately not `then`, which returns the block's
                // value, nor `presence`, which may return nil.
                b"freeze" | b"dup" | b"clone" | b"itself" | b"tap" => {
                    resolve_type(&call.receiver()?, at)
                }
                // Anything else needs to know what the method returns, which
                // only a signature states (D61, D62). The class it is called on
                // has to resolve first -- except for implicit self, where the
                // enclosing class *is* the answer.
                _ => {
                    let method = std::str::from_utf8(name.as_slice()).ok()?;
                    let on = match call.receiver() {
                        None => {
                            let here = enclosing_class(scope)?;
                            if singleton {
                                Receiver::Class(here)
                            } else {
                                Receiver::Instance(here)
                            }
                        }
                        Some(receiver) => resolve_type(&receiver, at)?,
                    };
                    at.sigs
                        .returns(at.hierarchy, on.class_name(), method, !on.is_instance())
                }
            }
        }
        _ => None,
    }
}

/// The class a match's receiver resolves to, when the match is a call on one.
///
/// Used to warn about a rule that renames across *several* classes without
/// saying which it meant. `Account#display_name` and `Company#display_name` are
/// different methods, and a rule with no `type:` constraint renames both at
/// exit 0 -- the clean, confident, wrong rewrite that Q10 calls the real danger.
pub(crate) fn receiver_class(
    found: &Match<'_>,
    hierarchy: &Hierarchy,
    sigs: &crate::sigs::Signatures,
) -> Option<String> {
    let receiver = call_receiver(&found.node)?;
    let at = Where {
        scope: &found.scope,
        singleton: found.singleton,
        locals: &found.locals,
        sigs,
        hierarchy,
    };
    resolve_type(&receiver, &at).map(|r| r.class_name().to_string())
}

/// Whether this match's receiver needed a Sorbet signature to resolve.
///
/// rwr believes a `sig` over the return type plainly visible in the body, and
/// that is the right call -- a declared contract beats an inferred one, and
/// `srb tc` owns the disagreement. But a stale signature then produces a match
/// that looks exactly like any other, so a reviewer needs to know which sites
/// rest on one.
///
/// Asked of the resolver twice rather than restated: once as the match was
/// judged, once with the signature index emptied and every signature-derived
/// local removed. A cheap check that restates an expensive one drifts from it.
pub(crate) fn rests_on_signature(
    found: &Match<'_>,
    hierarchy: &Hierarchy,
    sigs: &crate::sigs::Signatures,
) -> bool {
    let Some(receiver) = call_receiver(&found.node) else {
        return false;
    };
    let at = |locals, sigs| Where {
        scope: &found.scope,
        singleton: found.singleton,
        locals,
        sigs,
        hierarchy,
    };
    if resolve_type(&receiver, &at(&found.locals, sigs)).is_none() {
        return false;
    }
    let visible: HashMap<String, String> = found
        .locals
        .iter()
        .filter(|(name, _)| !found.sig_locals.contains(*name))
        .map(|(name, class)| (name.clone(), class.clone()))
        .collect();
    let none = crate::sigs::Signatures::default();
    resolve_type(&receiver, &at(&visible, &none)).is_none()
}

/// The class or module a node introduces, if any.
pub(crate) fn scope_name_of(node: &Node<'_>) -> Option<String> {
    match node {
        // The *path*, not the last segment: `class Account::Exporter` names a
        // class called `Account::Exporter`, and calling it `Exporter` loses the
        // only thing distinguishing it from every other `Exporter` in the repo.
        Node::ClassNode { .. } => scope_entry(&node.as_class_node()?.constant_path()),
        Node::ModuleNode { .. } => scope_entry(&node.as_module_node()?.constant_path()),
        // `class << self` opens a context, not a class, and stays transparent.
        // `class << Foo` opens *Foo's* singleton while sitting lexically inside
        // whatever encloses it -- so the methods in it belong to Foo, and
        // reading the enclosing class off the lexical nesting attributed them to
        // the wrong class and renamed them under its name.
        Node::SingletonClassNode { .. } => {
            let expression = node.as_singleton_class_node()?.expression();
            Some(match expression {
                Node::SelfNode { .. } => SINGLETON.to_string(),
                other => owner_reset(scope_entry(&other)),
            })
        }
        // `def Foo.bar` defines on Foo, wherever it is written. Same reasoning:
        // the receiver decides the owner, the nesting does not.
        Node::DefNode { .. } => {
            let receiver = node.as_def_node()?.receiver()?;
            match receiver {
                // `def self.bar` is the enclosing class's own, which the
                // singleton flag already records.
                Node::SelfNode { .. } => None,
                other => Some(owner_reset(scope_entry(&other))),
            }
        }
        _ => None,
    }
}

/// A scope entry that *replaces* everything outer rather than nesting under it.
///
/// `None` becomes a name no Ruby constant can spell, so a rule naming a real
/// class matches nothing inside -- under-matching, which is the safe direction,
/// rather than silently borrowing the lexically enclosing class's name.
fn owner_reset(name: Option<String>) -> String {
    format!("{ROOTED}{}", name.as_deref().unwrap_or(UNKNOWN_OWNER))
}

/// A class or module name as it enters the scope stack, marked when it is
/// *rooted* -- `class ::Bar` inside `module Foo` declares `Bar`, not `Foo::Bar`,
/// because `::` resets to the top level.
fn scope_entry(node: &Node<'_>) -> Option<String> {
    let rooted = node
        .as_constant_path_node()
        .is_some_and(|path| path.parent().is_none());
    let name = qualified(node)?;
    Some(if rooted {
        format!("{ROOTED}{name}")
    } else {
        name
    })
}

/// The metavariable a parameter list's lone `*$P` stands for.
///
/// `def foo(*$P)` parses as a `ParametersNode` whose only content is a rest
/// parameter named after the placeholder -- not a splat over a run, which is
/// what `*$P` means in an argument list.
pub(crate) fn lone_rest_placeholder(node: &Node<'_>, prepared: &Prepared) -> Option<String> {
    let parameters = node.as_parameters_node()?;
    let kids = generated::children(node);
    if kids.len() != 1 {
        return None;
    }
    let rest = parameters.rest()?;
    let name = rest.as_rest_parameter_node()?.name()?;
    let key = std::str::from_utf8(name.as_slice()).ok()?;
    prepared.bindings.get(key).and_then(|b| b.name.clone())
}

/// The metavariable an argument list's lone `*$A` stands for.
///
/// The argument-list twin of [`lone_rest_placeholder`], and it exists for the
/// rewrite rather than the match: matching already lets `$R.foo(*$A)` vanish
/// against a call Prism gave no `ArgumentsNode` at all, but the diff had no
/// correspondence for it, gave up, and re-rendered the whole call from the
/// template -- so a paren-less `w.foo` came back as `w.caption()`.
pub(crate) fn lone_splat_placeholder(node: &Node<'_>, prepared: &Prepared) -> Option<String> {
    node.as_arguments_node()?;
    let kids = generated::children(node);
    let [only] = kids.as_slice() else {
        return None;
    };
    splat_placeholder_name(only, prepared)
}

/// The metavariable a body stands for, i.e. the `$B` of `def foo; $B; end`.
///
/// A body position holds a statements sequence, so the metavariable is one
/// level down from the node occupying the slot. Both the match and the diff
/// need to recognise it: matching lets it absorb a body Prism did not give the
/// target at all, and the diff needs to know that slot accounted for no target
/// child, or it overruns and re-renders the whole `def`.
pub(crate) fn lone_body_placeholder(node: &Node<'_>, prepared: &Prepared) -> Option<String> {
    if !matches!(node, Node::StatementsNode { .. }) {
        return None;
    }
    let kids = generated::children(node);
    let [only] = kids.as_slice() else {
        return None;
    };
    placeholder_name(only, prepared)
}

/// What `self` is at a point in the tree, as far as lexical structure says.
///
/// An instance variable belongs to whatever `self` is, so this decides whether
/// `@size` is the variable an instance's `attr_reader :size` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SelfIs {
    /// A class or module body, or the top level: `self` is the class object.
    Body,
    /// An instance method of the enclosing class, and the blocks inside it.
    Instance,
    /// A class method, or a `class << self` body.
    Singleton,
    /// A block some call may run with another `self`: anything in a class
    /// body (`before_save { }`, `define_method`, `scope -> { }`), and
    /// `instance_eval`, `class_eval`, `Class.new` and kin anywhere.
    Unknown,
}

impl SelfIs {
    /// What `self` is inside `node`, given what it is around it.
    ///
    /// A block in a method body is assumed to keep `self`, as Ruby blocks do;
    /// a DSL that `instance_exec`s a block it was handed is not visible here.
    pub(crate) fn inside(self, node: &Node<'_>) -> SelfIs {
        match node {
            Node::ClassNode { .. } | Node::ModuleNode { .. } => SelfIs::Body,
            Node::SingletonClassNode { .. } => SelfIs::Singleton,
            Node::DefNode { .. } => match self {
                _ if node.as_def_node().is_some_and(|d| d.receiver().is_some()) => {
                    SelfIs::Singleton
                }
                SelfIs::Body | SelfIs::Instance => SelfIs::Instance,
                other => other,
            },
            Node::CallNode { .. } if rebinds_self(node) => SelfIs::Unknown,
            Node::BlockNode { .. } | Node::LambdaNode { .. } if self == SelfIs::Body => {
                SelfIs::Unknown
            }
            _ => self,
        }
    }
}

/// Whether a call runs its block with a different `self`.
pub(crate) fn rebinds_self(node: &Node<'_>) -> bool {
    let Some(call) = node.as_call_node() else {
        return false;
    };
    if !call
        .block()
        .is_some_and(|b| matches!(b, Node::BlockNode { .. }))
    {
        return false;
    }
    let receiver = call.receiver().and_then(|r| qualified(&r));
    match call.name().as_slice() {
        b"instance_eval" | b"instance_exec" | b"class_eval" | b"class_exec" | b"module_eval"
        | b"module_exec" => true,
        b"new" => matches!(receiver.as_deref(), Some("Class" | "Module" | "Struct")),
        b"define" => receiver.as_deref() == Some("Data"),
        _ => false,
    }
}

/// The marker a singleton class body pushes onto the scope stack.
///
/// Not a class name: `class << self` opens a new *context*, not a new class, so
/// it is transparent when asking which class encloses a match.
pub(crate) const SINGLETON: &str = "<<self";

/// Marks a scope entry that resets the namespace instead of nesting under it --
/// a rooted `class ::Bar`, or a body whose owner is a receiver rather than the
/// enclosing class.
const ROOTED: &str = "::";

/// The owner of a body rwr cannot name: `class << obj`, `def obj.bar`. Not a
/// spellable constant, so no rule targets it and nothing inside is claimed for
/// the enclosing class.
const UNKNOWN_OWNER: &str = "<unknown>";

/// A constant path rendered whole -- `Billing::Account` rather than `Account`.
///
/// Shared with the hierarchy rather than reimplemented there: the two have to
/// spell a class the same way or they are talking about different classes, and
/// they did -- the hierarchy keyed on the last segment while scopes carried the
/// path, so `Account` and `Billing::Account` were one class to one half of the
/// engine and two to the other (D100).
pub(crate) fn qualified(node: &Node<'_>) -> Option<String> {
    match node {
        Node::ConstantReadNode { .. } => {
            String::from_utf8(node.as_constant_read_node()?.name().as_slice().to_vec()).ok()
        }
        Node::ConstantPathNode { .. } => {
            let path = node.as_constant_path_node()?;
            let last = String::from_utf8(path.name()?.as_slice().to_vec()).ok()?;
            match path.parent() {
                Some(parent) => Some(format!("{}::{last}", qualified(&parent)?)),
                // `::Foo` -- rooted at the top level, which is where an
                // unqualified name already lives.
                None => Some(last),
            }
        }
        _ => None,
    }
}

/// The class a match sits in, fully qualified.
///
/// Lexical nesting is *namespacing*, not membership: `class Account; class Row`
/// declares `Account::Row`, which is a different class from `Account` and does
/// not inherit from it. Treating any enclosing name as a match meant a rule
/// scoped to `Account` rewrote code inside `Account::Row` and inside
/// `Billing::Account` -- two different classes that merely share a word.
pub(crate) fn enclosing_class(scope: &[String]) -> Option<String> {
    let named: Vec<&str> = scope
        .iter()
        .map(String::as_str)
        .filter(|s| *s != SINGLETON)
        .collect();
    // A rooted entry discards everything outside it. `class ::Bar` inside
    // `module Foo` is `Bar`; `class << Foo` inside `class Bar` belongs to Foo.
    let from = named
        .iter()
        .rposition(|s| s.starts_with(ROOTED))
        .unwrap_or(0);
    let rest = &named[from..];
    (!rest.is_empty()).then(|| {
        rest.iter()
            .map(|s| s.trim_start_matches(ROOTED))
            .collect::<Vec<_>>()
            .join("::")
    })
}

/// Every node in `target` matching `pattern`, with its lexical scope.
///
/// `find` is reentrant (D15): nested matches are reported, because find is
/// observation and suppressing one would be a lie.
/// What a rule requires of a match, beyond matching structurally.
pub(crate) struct Criteria<'a> {
    pub constraints: &'a HashMap<String, Constraint>,
    /// Sub-patterns for `contains:` constraints, keyed by capture name.
    pub contained: &'a HashMap<String, Prepared>,
    pub scope: &'a Scope,
    pub hierarchy: &'a Hierarchy,
    pub sigs: &'a crate::sigs::Signatures,
    /// Whether to record why candidates were declined. Off, nothing is built.
    pub explain: bool,
}

/// The unconstrained defaults, held once so `Criteria::none()` can borrow them.
type Empty = (
    HashMap<String, Constraint>,
    HashMap<String, Prepared>,
    Scope,
    Hierarchy,
    crate::sigs::Signatures,
);

impl Criteria<'_> {
    /// Criteria that accept any structural match.
    pub(crate) fn none() -> Criteria<'static> {
        static EMPTY: std::sync::OnceLock<Empty> = std::sync::OnceLock::new();
        let (constraints, contained, scope, hierarchy, sigs) = EMPTY.get_or_init(|| {
            (
                HashMap::new(),
                HashMap::new(),
                Scope::default(),
                Hierarchy::default(),
                crate::sigs::Signatures::default(),
            )
        });
        Criteria {
            explain: false,
            constraints,
            contained,
            scope,
            hierarchy,
            sigs,
        }
    }
}

pub(crate) fn search<'pr>(
    pattern: &Node<'_>,
    target: &Node<'pr>,
    prepared: &Prepared,
    criteria: &Criteria<'_>,
) -> Vec<Match<'pr>> {
    search_explaining(pattern, target, prepared, criteria).0
}

/// As [`search`], also returning why candidates were declined.
///
/// Empty unless `criteria.explain` is set.
pub(crate) fn search_explaining<'pr>(
    pattern: &Node<'_>,
    target: &Node<'pr>,
    prepared: &Prepared,
    criteria: &Criteria<'_>,
) -> (Vec<Match<'pr>>, Vec<Rejection>) {
    let mut state = WalkState {
        scope: Vec::new(),
        locals: HashMap::new(),
        sig_locals: HashSet::new(),
        singleton: false,
        self_is: SelfIs::Body,
        chained: false,
        out: Vec::new(),
        rejections: Vec::new(),
    };
    walk(pattern, target, prepared, criteria, &mut state);
    (state.out, state.rejections)
}

impl Verdict {
    /// Whether this site can neither stay behind a rename nor move with it: an
    /// operator assignment whose reader moves and whose writer does not.
    pub(crate) fn splits_a_rename(&self) -> bool {
        matches!(
            self,
            Verdict::BadBinding {
                miss: ConstraintMiss::MacroWriter {
                    op_assign: true,
                    ..
                } | ConstraintMiss::AttrName { .. },
                ..
            }
        )
    }

    /// The capture this verdict is about, if it is about one.
    pub(crate) fn capture(&self) -> Option<String> {
        match self {
            Verdict::BadBinding { capture, .. } => Some(format!("${capture}")),
            _ => None,
        }
    }

    /// Which predicate declined the match, as a stable field value.
    pub(crate) fn constraint(&self) -> &'static str {
        match self {
            Verdict::Ok => "none",
            Verdict::Bug(_) => "rule-bug",
            Verdict::WrongScope(ScopeMiss::Inside { .. }) => "inside",
            Verdict::WrongScope(ScopeMiss::Singleton { .. }) => "singleton",
            Verdict::WrongScope(ScopeMiss::NotInstance { .. }) => "instance",
            Verdict::WrongScope(ScopeMiss::NotBacked { .. }) => "backing",
            Verdict::WrongScope(ScopeMiss::LastLink { .. }) => "last_link",
            Verdict::BadBinding { miss, .. } => match miss {
                ConstraintMiss::Name { .. } => "name",
                ConstraintMiss::NameNot { .. } => "name_not",
                ConstraintMiss::Type { .. } => "type",
                ConstraintMiss::TypeNot { .. } => "type_not",
                ConstraintMiss::Is { .. } => "is",
                ConstraintMiss::Value { .. } => "value",
                ConstraintMiss::Prefix { .. } => "prefix",
                ConstraintMiss::Contains { .. } => "contains",
                ConstraintMiss::Length { .. } => "length",
                ConstraintMiss::SameNameAs { .. } => "same_name_as",
                ConstraintMiss::MacroWriter { .. } => "macro_writer",
                ConstraintMiss::AttrName { .. } => "attr_name",
            },
        }
    }

    /// What the constraint wanted and what it saw, in one line.
    ///
    /// `any_signatures` says whether the files in scope yielded any types at
    /// all. False changes what "did not resolve" means: not "this receiver is
    /// hard" but "there was nothing to resolve it against", and the fix is the
    /// repository rather than the rule. The two read identically without it,
    /// and telling them apart is worth a clause.
    pub(crate) fn detail(&self, any_signatures: bool) -> String {
        let no_index = |what: &str| match any_signatures {
            true => what.to_string(),
            false => format!("{what}; and no Sorbet signatures were found in scope at all"),
        };
        match self {
            Verdict::Ok => String::new(),
            Verdict::Bug(why) => (*why).to_string(),
            Verdict::WrongScope(ScopeMiss::Inside { wanted, found }) => {
                let found = if found.is_empty() {
                    "the top level".to_string()
                } else {
                    found.join("::")
                };
                format!("needs `inside: {wanted}`, found {found}")
            }
            Verdict::WrongScope(ScopeMiss::Singleton { wanted }) => {
                format!(
                    "needs `singleton: {wanted}`, found {}",
                    if *wanted {
                        "an instance method"
                    } else {
                        "a singleton method"
                    }
                )
            }
            Verdict::WrongScope(ScopeMiss::NotInstance { found }) => format!(
                "an instance variable in {}, so rwr cannot say whose it is",
                match found {
                    SelfIs::Body => "a class body",
                    SelfIs::Singleton => "a class method",
                    SelfIs::Unknown => "a block that may run with another `self`",
                    SelfIs::Instance => "an instance method",
                }
            ),
            Verdict::WrongScope(ScopeMiss::NotBacked { name }) => {
                format!("no `attr_*` this rename moves declares `{name}`")
            }
            Verdict::WrongScope(ScopeMiss::LastLink { wanted }) => format!(
                "needs `last_link: {wanted}`, found {}",
                if *wanted {
                    "a call on the match after it"
                } else {
                    "nothing called on the match"
                }
            ),
            Verdict::BadBinding { miss, .. } => match miss {
                ConstraintMiss::Name { actual, allowed } => match actual {
                    Some(a) => format!("`{a}` is not one of {}", allowed.join(", ")),
                    None => format!(
                        "no identifier here; `name:` wants one of {}",
                        allowed.join(", ")
                    ),
                },
                // The distinction that matters most in this whole report:
                // receiver narrowing is conservative, so an unresolved receiver
                // is a different problem from a wrongly-resolved one, and they
                // read identically until you say which happened.
                ConstraintMiss::Type {
                    resolved: None,
                    wanted,
                    ..
                } => no_index(&format!(
                    "receiver did not resolve; `type: {wanted}` only matches receivers rwr can resolve"
                )),
                ConstraintMiss::Type {
                    resolved: Some(got),
                    wanted,
                    wrong_kind,
                } => {
                    if *wrong_kind {
                        format!(
                            "resolved to {got}, but as the other of instance/class than `type: {wanted}` means"
                        )
                    } else {
                        format!("resolved to {got}, not {wanted}")
                    }
                }
                ConstraintMiss::NameNot { actual } => {
                    format!("`{actual}` is excluded by `name_not:`")
                }
                // Says which of the two happened, for the same reason `type:`
                // does. "Did not resolve" is a gap in what rwr can see and is
                // fixed with a signature; "resolved to a class you excluded" is
                // the constraint working.
                ConstraintMiss::TypeNot {
                    resolved: None,
                    excluded,
                } => no_index(&format!(
                    "receiver did not resolve; `type_not: [{}]` needs a receiver rwr can resolve, \
                     so that an unknown type is never mistaken for an allowed one",
                    excluded.join(", ")
                )),
                ConstraintMiss::TypeNot {
                    resolved: Some(got),
                    excluded,
                } => format!(
                    "resolved to {got}, excluded by `type_not: [{}]`",
                    excluded.join(", ")
                ),
                ConstraintMiss::Is { wanted } => format!("not {wanted:?}"),
                ConstraintMiss::Value { allowed } => {
                    format!("not one of `value: [{}]`", allowed.join(", "))
                }
                ConstraintMiss::Prefix {
                    value: Some(v),
                    prefixes,
                } => format!(
                    "`{v}` starts with none of `prefix: [{}]`",
                    prefixes.join(", ")
                ),
                ConstraintMiss::Prefix { value: None, .. } => {
                    "not a string literal without interpolation, so `prefix:` cannot apply"
                        .to_string()
                }
                ConstraintMiss::Contains { pattern } => {
                    format!("does not contain `{pattern}`")
                }
                ConstraintMiss::Length { actual, wanted } => match actual {
                    Some(a) => format!("{a} character(s), not {wanted}"),
                    None => format!("not a literal, so `length: {wanted}` cannot apply"),
                },
                ConstraintMiss::MacroWriter {
                    name,
                    resolved,
                    op_assign: false,
                } => format!(
                    "`{resolved}#{name}=` is not declared by an attr_accessor/attr_writer, \
                     so renaming `{name}` did not rename it"
                ),
                ConstraintMiss::MacroWriter {
                    name,
                    resolved,
                    op_assign: true,
                } => format!(
                    "this operator assignment calls `{name}` and `{name}=`, and \
                     `{resolved}#{name}=` is not declared by an attr_accessor/attr_writer rwr \
                     could see, so renaming `{name}` would move its read and not its write"
                ),
                ConstraintMiss::SameNameAs { other } => {
                    format!("does not name the same identifier as {other}")
                }
                ConstraintMiss::AttrName { new } => format!(
                    "an attr_* cannot declare `{new}` (Ruby raises NameError when the class \
                     loads), so this macro can neither move nor stay; write a `def` and rerun"
                ),
            },
        }
    }
}

/// Where a binding sits in the source, for a report to quote it.
fn bound_range(bound: &Bound<'_>) -> Option<(usize, usize)> {
    match bound {
        Bound::One(node) => {
            let loc = node.location();
            Some((loc.start_offset(), loc.end_offset()))
        }
        // A name capture has no node, and a run of them has no single range.
        Bound::Name(_) | Bound::Many(_) => None,
    }
}

/// A site the pattern matched structurally, then a constraint declined.
///
/// Only recorded when `-e` asked for it: rejections are debugging detail about
/// sites a rule correctly refused, not a blind spot -- the account of what rwr
/// could not see stays unconditional.
#[derive(Debug)]
pub(crate) struct Rejection {
    /// Byte offset of the candidate, for the caller to turn into a line.
    pub start: usize,
    pub verdict: Verdict,
    /// Byte range of the binding that was refused, for the caller to slice.
    pub bound: Option<(usize, usize)>,
}

/// The child something is called on: a receiver followed by `.`, `&.` or `::`,
/// or one indexed with `[`. An operator (`a + b`, `!a`) is a call in Ruby but
/// not a link, which is what keeps `last_link:` the same in Python.
fn called_on<'pr>(node: &Node<'pr>) -> Option<Node<'pr>> {
    if let Some(call) = node.as_call_node() {
        let name = call.name();
        let index = matches!(name.as_slice(), b"[]" | b"[]=");
        return call
            .receiver()
            .filter(|_| index || call.call_operator_loc().is_some());
    }
    match node {
        Node::CallOperatorWriteNode { .. } => node.as_call_operator_write_node()?.receiver(),
        Node::CallAndWriteNode { .. } => node.as_call_and_write_node()?.receiver(),
        Node::CallOrWriteNode { .. } => node.as_call_or_write_node()?.receiver(),
        Node::IndexOperatorWriteNode { .. } => node.as_index_operator_write_node()?.receiver(),
        Node::IndexAndWriteNode { .. } => node.as_index_and_write_node()?.receiver(),
        Node::IndexOrWriteNode { .. } => node.as_index_or_write_node()?.receiver(),
        Node::CallTargetNode { .. } => Some(node.as_call_target_node()?.receiver()),
        Node::IndexTargetNode { .. } => Some(node.as_index_target_node()?.receiver()),
        Node::ConstantPathNode { .. } => node.as_constant_path_node()?.parent(),
        Node::ConstantPathTargetNode { .. } => node.as_constant_path_target_node()?.parent(),
        _ => None,
    }
}

fn span(node: &Node<'_>) -> (usize, usize) {
    let at = node.location();
    (at.start_offset(), at.end_offset())
}

/// Everything the walk carries down the tree and mutates as it goes.
struct WalkState<'pr> {
    /// Enclosing class and module names, outermost first.
    scope: Vec<String>,
    /// Variables whose class is known from an assignment.
    locals: HashMap<String, String>,
    /// Which of those came from a signature rather than from visible code.
    sig_locals: HashSet<String>,
    /// Inside `def self.x` or `class << self`, which decides what `self` means.
    singleton: bool,
    self_is: SelfIs,
    /// Something is called on the node being walked (`Match::chained`).
    chained: bool,
    out: Vec<Match<'pr>>,
    rejections: Vec<Rejection>,
}

fn walk<'pr>(
    pattern: &Node<'_>,
    target: &Node<'pr>,
    prepared: &Prepared,
    criteria: &Criteria<'_>,
    state: &mut WalkState<'pr>,
) {
    // Recorded before matching so an assignment is visible to uses that follow
    // it in the same body, which is the order source is written in.
    if let Some((name, class)) = assigned_class(target, &state.scope, criteria.hierarchy) {
        state.locals.insert(name, class);
    }

    // Retry on a constraint failure rather than discarding the match: a node
    // may admit several bindings, and only a later one may satisfy the rule
    // (Q13). Forbidding the rejected binding forces backtracking to a different
    // one, and terminates because bindings are finite.
    let mut forbidden = Forbidden::new();
    // Buffered rather than pushed directly: a later binding may satisfy the
    // rule, and a site that ultimately matched has nothing to explain.
    let mut attempts: Vec<Rejection> = Vec::new();
    for _ in 0..MAX_REBINDS {
        let mut env = Env::new();
        if !match_node(pattern, target, prepared, &mut env, &forbidden) {
            break;
        }
        let candidate = Match {
            node: generated::dup(target),
            env,
            scope: state.scope.clone(),
            singleton: state.singleton,
            self_is: state.self_is,
            locals: state.locals.clone(),
            sig_locals: state.sig_locals.clone(),
            chained: state.chained,
        };
        match verdict(
            &candidate,
            criteria.constraints,
            criteria.contained,
            criteria.scope,
            criteria.hierarchy,
            criteria.sigs,
        ) {
            Verdict::Ok => {
                attempts.clear();
                // A flanking sequence metavariable makes the split point a real
                // choice, and each choice is a distinct match on the same node:
                // every pair of `{name: name, value: value}` matches
                // `{**$B, $K: $V, **$A}`. Forbidding the split just taken makes
                // the next iteration pick another, and terminates because a list
                // has finitely many splits. Nothing to re-choose without one, so
                // a pattern carrying no sequence stops here and pays nothing.
                let splits: Vec<(String, String)> = candidate
                    .env
                    .iter()
                    .filter(|(_, bound)| matches!(bound, Bound::Many(_)))
                    .map(|(key, bound)| (key.clone(), fingerprint(bound)))
                    .collect();
                state.out.push(candidate);
                if splits.is_empty() {
                    break;
                }
                for (key, taken) in splits {
                    forbidden.entry(key).or_default().push(taken);
                }
            }
            // Wrong place, not wrong binding -- no rebinding can fix it.
            verdict @ (Verdict::WrongScope(_) | Verdict::Bug(_)) => {
                if criteria.explain {
                    attempts.push(Rejection {
                        start: target.location().start_offset(),
                        verdict,
                        bound: None,
                    });
                }
                break;
            }
            Verdict::BadBinding { capture, miss } => {
                let Some(bound) = candidate.env.get(&capture) else {
                    break;
                };
                let verdict = Verdict::BadBinding {
                    capture: capture.clone(),
                    miss,
                };
                // A split rename is a refusal rather than debugging detail, so
                // it is recorded whether or not `-e` asked.
                if criteria.explain || verdict.splits_a_rename() {
                    attempts.push(Rejection {
                        start: target.location().start_offset(),
                        bound: bound_range(bound),
                        verdict,
                    });
                }
                forbidden
                    .entry(capture)
                    .or_default()
                    .push(fingerprint(bound));
            }
        }
    }
    state.rejections.append(&mut attempts);

    let entered = scope_name_of(target);
    if let Some(name) = &entered {
        state.scope.push(name.clone());
        // Ruby does not care what order methods appear in, so neither should
        // rwr: a class's instance-variable assignments are collected up front
        // rather than discovered in source order, or `@account.foo` in a method
        // written above `initialize` would not resolve.
        collect_ivars(target, &mut state.locals, &state.scope, criteria.hierarchy);
    }
    // A method body is a fresh *local* scope, so locals must not leak across it
    // -- but an instance variable belongs to the class and is typically
    // assigned in `initialize` and read from every other method, so those are
    // carried through.
    let shadowed = matches!(target, Node::DefNode { .. }).then(|| {
        let carried: HashMap<String, String> = state
            .locals
            .iter()
            .filter(|(k, _)| k.starts_with('@'))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        let outer = std::mem::replace(&mut state.locals, carried);
        let outer_sig = std::mem::take(&mut state.sig_locals);
        // A signature's parameter types, entering the body they describe. This
        // is the only thing that makes a bare *parameter* resolve: an assignment
        // can name a class and a chain can be followed, but `def m(x)` says
        // nothing about `x` on its own, and a parameter is what a guard usually
        // guards.
        if let Some(def) = target.as_def_node()
            && let Some(class) = enclosing_class(&state.scope)
        {
            let singleton = def.receiver().is_some() || state.singleton;
            let method = String::from_utf8_lossy(def.name().as_slice()).into_owned();
            if let Some(params) =
                criteria
                    .sigs
                    .params(criteria.hierarchy, &class, &method, singleton)
            {
                for (name, receiver) in params {
                    // Only instances. `locals` is read back as an instance
                    // receiver, so recording `T.class_of(X)` here would claim an
                    // instance of X for the class object -- a guess, where
                    // leaving it out merely declines.
                    if receiver.is_instance() {
                        state
                            .locals
                            .insert(name.clone(), receiver.class_name().to_string());
                        state.sig_locals.insert(name.clone());
                    }
                }
            }
        }
        (outer, outer_sig)
    });

    // A block parameter is a fresh binding for the length of the block, so the
    // outer meaning of that name must not reach inside it.
    let shadowed_by_block = block_parameter_names(target);
    let displaced: Vec<(String, String)> = shadowed_by_block
        .iter()
        .filter_map(|name| state.locals.remove_entry(name))
        .collect();

    // `def self.x` and `class << self` both put their bodies in singleton
    // context, which is what makes `self` mean the class rather than an
    // instance.
    let inner_singleton = match target {
        // `|| state.singleton` because a plain `def` *inside* `class << self` is
        // a singleton method too. Overwriting instead of inheriting cleared the
        // flag on entry to every such method, so an instance rename rewrote the
        // call sites inside a class method -- introducing a NoMethodError into
        // code it was never about, which is the worst pairing available: a wrong
        // rewrite, in a method the rule had correctly declined to rename.
        Node::DefNode { .. } => {
            target.as_def_node().is_some_and(|d| d.receiver().is_some()) || state.singleton
        }
        Node::SingletonClassNode { .. } => true,
        // A class or module body starts a fresh instance context, however it was
        // reached -- otherwise `class << self; class Inner` would carry the flag
        // into an ordinary class.
        Node::ClassNode { .. } | Node::ModuleNode { .. } => false,
        _ => state.singleton,
    };

    let outer_singleton = std::mem::replace(&mut state.singleton, inner_singleton);
    let inner_self = state.self_is.inside(target);
    let outer_self = std::mem::replace(&mut state.self_is, inner_self);
    let called_on = called_on(target).map(|n| span(&n));
    let see_through = state.chained && target.as_parentheses_node().is_some()
        || state.chained && target.as_statements_node().is_some();
    // A `begin` block's value is any branch's that can supply it: the body, or
    // the `else` in its place, and every `rescue`. Not `ensure`.
    let mut branches = Vec::new();
    if state.chained {
        if let Some(b) = target.as_begin_node() {
            match b.else_clause() {
                Some(e) => branches.push(span(&e.as_node())),
                None => branches.extend(b.statements().map(|s| span(&s.as_node()))),
            }
            branches.extend(b.rescue_clause().map(|r| span(&r.as_node())));
        } else if let Some(r) = target.as_rescue_node() {
            branches.extend(r.statements().map(|s| span(&s.as_node())));
            branches.extend(r.subsequent().map(|s| span(&s.as_node())));
        } else if let Some(e) = target.as_else_node() {
            // Reached chained only from a `begin`; an `if`'s `else` never is.
            branches.extend(e.statements().map(|s| span(&s.as_node())));
        }
    }
    let outer_chained = state.chained;
    let children = generated::children(target);
    let last = children.last().map(span);
    for child in &children {
        state.chained = called_on == Some(span(child))
            || (see_through && last == Some(span(child)))
            || branches.contains(&span(child));
        walk(pattern, child, prepared, criteria, state);
    }
    state.chained = outer_chained;
    state.self_is = outer_self;
    state.singleton = outer_singleton;

    // A block's own bindings die with it, including any the body assigned to a
    // shadowing name, and the outer meanings come back.
    for name in &shadowed_by_block {
        state.locals.remove(name);
    }
    state.locals.extend(displaced);

    if let Some((saved, saved_sig)) = shadowed {
        state.sig_locals = saved_sig;
        // Locals are discarded with the method that declared them, but an
        // instance variable belongs to the class -- typically assigned in
        // `initialize` and read from every other method -- so bindings learned
        // inside a `def` propagate back out.
        let learned: Vec<(String, String)> = state
            .locals
            .iter()
            .filter(|(k, _)| k.starts_with('@'))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        state.locals = saved;
        state.locals.extend(learned);
    }
    if entered.is_some() {
        state.scope.pop();
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    /// Verdict as a yes/no, for the cases that assert only acceptance.
    ///
    /// Test-only, and deliberately so: it passes no sub-patterns, so a
    /// `contains:` constraint would read as satisfied. Production assembles
    /// criteria through `Engine::criteria`, which cannot omit one.
    fn satisfies(
        found: &Match<'_>,
        constraints: &HashMap<String, Constraint>,
        scope: &Scope,
        hierarchy: &Hierarchy,
        sigs: &crate::sigs::Signatures,
    ) -> bool {
        verdict(found, constraints, &HashMap::new(), scope, hierarchy, sigs) == Verdict::Ok
    }
    use crate::pattern::prepare::prepare;
    use crate::rule::Kind;

    /// How many sites a whole rule -- pattern plus `where:` -- matches.
    fn applied(rule_yaml: &str, source: &str) -> usize {
        let rule: crate::rule::Rule = serde_yaml::from_str(rule_yaml).expect("rule parses");
        let prepared =
            crate::pattern::prepare::prepare_with(&rule.pattern, &rule.constant_captures())
                .expect("pattern prepares");
        let p_result = ruby_prism::parse(prepared.source.as_bytes());
        let p_root = pattern_root(&p_result.node()).expect("single-statement pattern");
        let t_result = ruby_prism::parse(source.as_bytes());
        assert_eq!(t_result.errors().count(), 0, "target does not parse");
        // Both built from the same source, so a test exercises class resolution
        // and signature-driven resolution through the path a real run takes.
        // The hierarchy used to be empty here, which made every question routed
        // through it -- descent, aliases, and reading a constant where it was
        // written -- a string comparison no unit test could tell apart.
        let hierarchy = Hierarchy::from_source(source);
        let sigs = crate::sigs::Signatures::from_sources(&[crate::source::Source::Owned(
            source.as_bytes().to_vec(),
        )])
        .0;
        let contained = rule.contained().expect("sub-pattern prepares");
        let criteria = Criteria {
            explain: false,
            constraints: &rule.constraints,
            contained: &contained,
            scope: &rule.scope,
            hierarchy: &hierarchy,
            sigs: &sigs,
        };
        search(&p_root, &t_result.node(), &prepared, &criteria).len()
    }

    /// `last_link: true` admits a match nothing is called on; `false` the rest.
    #[test]
    fn last_link_tells_a_chain_end_from_a_receiver() {
        let last = "match: $S.to_return\nscope: { last_link: true }\n";
        let inner = "match: $S.to_return\nscope: { last_link: false }\n";
        let cases = [
            // (source, is a last link)
            ("s.to_return\n", true),
            ("x = s.to_return\n", true),
            ("f(s.to_return)\n", true),
            ("s.to_return.then\n", false),
            ("s.to_return&.then\n", false),
            ("s.to_return[0]\n", false),
            ("s.to_return.times(2)\n", false),
            ("s\n  .to_return\n  .then\n", false),
            ("s.to_return.x = 1\n", false),
            ("s.to_return.x ||= 1\n", false),
            ("s.to_return[0] += 1\n", false),
            ("(s.to_return).then\n", false),
            ("begin; s.to_return; end.then\n", false),
            ("begin; s.to_return; rescue; end.then\n", false),
            // With `else`, the block's value is the `else` branch's.
            ("begin; s.to_return; rescue; else; 1; end.then\n", true),
            // Every branch that can supply the value is called on.
            ("begin; 1; rescue; else; s.to_return; end.then\n", false),
            ("begin; 1; rescue; s.to_return; end.then\n", false),
            (
                "begin; 1; rescue A; 2; rescue; s.to_return; end.then\n",
                false,
            ),
            ("begin; 1; ensure; s.to_return; end.then\n", true),
            ("(c ? 1 : s.to_return).then\n", true),
            ("(if c then 1 else s.to_return end).then\n", true),
            ("s.to_return::Then\n", false),
            ("s.to_return::then\n", false),
            // An operator is a call in Ruby, not a link: Python agrees.
            ("s.to_return + 1\n", true),
            ("!s.to_return\n", true),
            // `do ... end` binds to the outermost call, `f`, and `s.to_return`
            // is its argument, not its receiver.
            ("f s.to_return do\nend\n", true),
        ];
        for (src, is_last) in cases {
            assert_eq!(
                applied(last, src),
                usize::from(is_last),
                "last_link: true on {src:?}"
            );
            assert_eq!(
                applied(inner, src),
                usize::from(!is_last),
                "last_link: false on {src:?}"
            );
        }
    }

    /// The inner link of a chain is a receiver; the outer one is not.
    #[test]
    fn last_link_picks_the_outer_of_two_matches_in_one_chain() {
        let last = "match: $S.then\nscope: { last_link: true }\n";
        assert_eq!(applied(last, "s.then.then\n"), 1);
    }

    fn matches(pattern: &str, source: &str) -> usize {
        let prepared = prepare(pattern).expect("pattern prepares");
        let p_result = ruby_prism::parse(prepared.source.as_bytes());
        let p_root = pattern_root(&p_result.node()).expect("single-statement pattern");
        let t_result = ruby_prism::parse(source.as_bytes());
        assert_eq!(t_result.errors().count(), 0, "target does not parse");
        search(&p_root, &t_result.node(), &prepared, &Criteria::none()).len()
    }

    /// D131. `value:` lists what may stand in the capture's place, compared the
    /// way `match:` compares a literal written there: by value, not spelling.
    #[test]
    fn a_value_constraint_matches_listed_literals() {
        let rule = "match: '$S.$M(status: $V, **)'\nwhere:\n  $V: { value: [200, '\"200\"'] }\n";
        for (source, want) in [
            ("stub.to_return(status: 200)", 1),
            ("stub.to_return(status: \"200\", body: '')", 1),
            ("stub.to_return(status: '200')", 1),
            // Same integer, as `match: foo(200)` would also say.
            ("stub.to_return(status: 0xC8)", 1),
            ("stub.to_return(status: 200.0)", 0),
            ("stub.to_return(status: :\"200\")", 0),
            ("stub.to_return(status: 201)", 0),
            ("stub.to_return(status: \"#{code}\")", 0),
            ("stub.to_return(status: code)", 0),
        ] {
            assert_eq!(applied(rule, source), want, "{source}");
        }
    }

    /// `prefix:` reads a string literal's value: escapes decoded, adjacent
    /// literals joined. Interpolation, or anything not a string, is a
    /// non-match.
    #[test]
    fn a_prefix_constraint_reads_one_string_literal() {
        let rule = "match: require $P\nwhere:\n  $P: { prefix: [our_pkg/, 'our_pkg:'] }\n";
        for (source, want) in [
            ("require \"our_pkg/x\"", 1),
            ("require 'our_pkg:x'", 1),
            ("require %q(our_pkg/x)", 1),
            ("require <<~S\n  our_pkg/x\nS\n", 1),
            // The value, not the spelling: `\x5F` is `_` in double quotes only.
            ("require \"our\\x5Fpkg/x\"", 1),
            ("require 'our\\x5Fpkg/x'", 0),
            ("require \"our_pkg/#{x}\"", 0),
            ("require \"our_\" 'pkg/x'", 1),
            ("require \"our_\" \"pkg/#{x}\"", 0),
            ("require <<~S\n  our_pkg/#{x}\nS\n", 0),
            ("require :\"our_pkg/x\"", 0),
            ("require \"vendor/our_pkg/x\"", 0),
            ("require path", 0),
        ] {
            assert_eq!(applied(rule, source), want, "{source}");
        }
    }

    /// D127. Hash entries and keyword arguments match by key, in any order;
    /// one `**$REST` takes whatever no other entry matched. Positional arguments,
    /// arrays and a pattern with two rests keep their order. A source `**splat`
    /// or repeated key makes order meaning, so a pattern that does not position
    /// its entries does not match there at all.
    #[test]
    fn hash_entries_match_by_key_in_any_order() {
        let cases: &[(&str, &str, usize)] = &[
            ("foo(a: _, b: _)", "foo(b: 1, a: 2)", 1),
            ("{a: 1, b: 2}", "x = {b: 2, a: 1}", 1),
            ("foo(a: _)", "foo(a: 1, b: 2)", 0),
            ("foo(b: _, **$R)", "foo(a: 1, b: 2, c: 3)", 1),
            ("foo(b: _, **_)", "foo(a: 1, b: 2, c: 3)", 1),
            ("foo(a: _, b: _, **$R)", "foo(b: 1, a: 2)", 1),
            // A label and a symbol rocket are one key; a string is another.
            ("foo(:status => _)", "foo(status: 1)", 1),
            ("foo(status: _)", "foo('status' => 1)", 0),
            ("foo('status' => _)", "foo(status: 1)", 0),
            // Nested hashes are hashes too.
            (
                "foo(headers: { 'Content-Type' => 'application/json', **$H }, **$R)",
                "foo(status: 1, headers: { 'X' => '1', 'Content-Type' => 'application/json' })",
                1,
            ),
            // A source splat: a later key overrides it, so order is meaning.
            ("foo(a: 1, **$R)", "foo(**o, a: 1)", 0),
            ("foo(a: 1, **$R)", "foo(a: 1, **o)", 0),
            ("foo(**$R)", "foo(a: 1, **o)", 1),
            ("foo(a: 1, b: 2)", "foo(b: 2, **o, a: 1)", 0),
            // A repeated source key: the last one wins, so order is meaning.
            ("x = {a: 2, **$R}", "x = {a: 1, a: 2}", 0),
            // A key known only at runtime may be any other key: as a splat.
            ("foo(status: 200, **)", "foo(k => 404, status: 200)", 0),
            ("foo(status: 200, **)", "foo(K => 404, status: 200)", 0),
            ("foo(status: 200, **)", "foo(k() => 404, status: 200)", 0),
            (
                "foo(status: 200, **)",
                "foo(\"#{k}\" => 404, status: 200)",
                0,
            ),
            (
                "foo(status: 200, **)",
                "foo(:\"#{k}\" => 404, status: 200)",
                0,
            ),
            ("foo(**)", "foo(k => 404, status: 200)", 1),
            (
                "foo(status: 200, **)",
                "foo(1 => 404, nil => 1, 'a' => 2, status: 200)",
                1,
            ),
            // A pattern spelling such a key positions itself, as a spelled splat does.
            ("foo(K => 1, a: 2)", "foo(K => 1, a: 2)", 1),
            ("foo(K => 1, a: 2)", "foo(a: 2, K => 1)", 0),
            // Two rests describe positions, so that pattern matches in order.
            ("foo(**$A, b: _, **$Z, a: _, **$Y)", "foo(a: 1, b: 2)", 0),
            ("foo(**$A, a: _, **$Z, b: _, **$Y)", "foo(a: 1, b: 2)", 1),
            // Positional arguments and arrays keep their order.
            ("foo(1, $X)", "foo(x, 1)", 0),
            ("[1, 2]", "x = [2, 1]", 0),
        ];
        for (pattern, source, want) in cases {
            assert_eq!(
                matches(pattern, source),
                *want,
                "{pattern} against {source}"
            );
        }
    }

    /// D129. A bare `*`, `**` and `&` are wildcards: a run of arguments, the
    /// remaining hash entries, and a block-pass argument.
    #[test]
    fn bare_sigils_match_as_wildcards() {
        let cases: &[(&str, &str, usize)] = &[
            ("foo(1, *)", "foo(1, 2, 3)", 1),
            ("foo(1, *)", "foo(1)", 1),
            ("foo(1, *)", "foo(2)", 0),
            (
                "$S.to_return(status: 200, **)",
                "s.to_return(body: b, status: 200)",
                1,
            ),
            (
                "$S.to_return(status: 200, **)",
                "s.to_return(status: 200)",
                1,
            ),
            (
                "$S.to_return(status: 200, **)",
                "s.to_return(**o, status: 200)",
                0,
            ),
            ("foo(&)", "foo(&blk)", 1),
            ("foo(&)", "foo(&:sym)", 1),
            ("foo(&)", "foo { 1 }", 0),
            ("foo(&)", "foo", 0),
            ("foo(*, &)", "foo(1, 2, &blk)", 1),
        ];
        for (pattern, source, want) in cases {
            assert_eq!(
                matches(pattern, source),
                *want,
                "{pattern} against {source}"
            );
        }
    }

    /// A bare sigil in a `contains:` sub-pattern is that sub-pattern's own
    /// wildcard, not a promise to agree with the outer pattern's.
    #[test]
    fn a_bare_sigil_in_a_subpattern_is_its_own() {
        let rule = "match: '$S.foo(1, *)'\n\
                    where:\n  $S: { contains: \"stub_request(*)\" }\n";
        assert_eq!(applied(rule, "stub_request(:get, u).foo(1, 2, 3)\n"), 1);
        assert_eq!(applied(rule, "other(:get).foo(1, 2)\n"), 0);
    }

    /// D129. In a parameter list `*` is a run of positional parameters and `**`
    /// of keyword ones; keywords match by name in any order, a required keyword
    /// only a required one and `legacy: _` only an optional one. A block
    /// parameter is matched by `&`, which also admits none.
    #[test]
    fn bare_sigils_in_parameters_are_runs() {
        let pattern = "def fetch(*, legacy:, **) = _";
        let cases: &[(&str, &str, usize)] = &[
            (pattern, "def fetch(legacy:) = 1", 1),
            (
                pattern,
                "def fetch(a, b = 1, *r, legacy:, c: 2, **o) = 1",
                1,
            ),
            (pattern, "def fetch(c: 2, legacy:)\n  1\nend", 1),
            (pattern, "def fetch(a, legacy: 1) = a", 0),
            (pattern, "def fetch(a, c:) = a", 0),
            (pattern, "def fetch(legacy:, &blk) = 1", 0),
            (
                "def fetch(*, legacy:, **, &) = _",
                "def fetch(legacy:, &blk) = 1",
                1,
            ),
            (
                "def fetch(*, legacy:, **, &) = _",
                "def fetch(legacy:) = 1",
                1,
            ),
            (
                "def fetch(*, legacy: _, **) = _",
                "def fetch(legacy: 1) = 1",
                1,
            ),
            (
                "def fetch(*, legacy: _, **) = _",
                "def fetch(legacy:) = 1",
                0,
            ),
            // Without `**` the keywords are exactly these.
            ("def fetch(*, legacy:) = _", "def fetch(a, legacy:) = 1", 1),
            ("def fetch(*, legacy:) = _", "def fetch(legacy:, b:) = 1", 0),
            // `*` is positional only.
            (
                "def fetch(*, legacy:) = _",
                "def fetch(legacy:, **o) = 1",
                0,
            ),
            // Alone, `*` is any parameter list, as `*$P` is.
            ("def fetch(*) = _", "def fetch(a, k: 1, &b) = 1", 1),
            ("def fetch(*) = _", "def fetch = 1", 1),
            // A block-bodied definition matches an endless pattern, and `_`
            // takes an empty body as `$B` does.
            (pattern, "def fetch(legacy:)\n  x\n  y\nend", 1),
            (pattern, "def fetch(legacy:)\nend", 1),
        ];
        for (pattern, source, want) in cases {
            assert_eq!(
                matches(pattern, source),
                *want,
                "{pattern} against {source}"
            );
        }
    }

    /// Positional parameters are exact, as keywords are: `$A` takes only a
    /// required parameter, `$A = _` only an optional one, `$A = 1` only that
    /// default.
    #[test]
    fn positional_parameters_match_exactly() {
        let cases: &[(&str, &str, usize)] = &[
            ("def fetch($A) = _", "def fetch(a) = 1", 1),
            ("def fetch($A) = _", "def fetch(a = 1) = 1", 0),
            ("def fetch($A = _) = _", "def fetch(a = 1) = 1", 1),
            ("def fetch($A = _) = _", "def fetch(a) = 1", 0),
            ("def fetch($A = 1) = _", "def fetch(a = 1) = 1", 1),
            ("def fetch($A = 1) = _", "def fetch(a = 2) = 1", 0),
            ("def fetch($A = $D) = _", "def fetch(a = b) = 1", 1),
            ("def fetch($A = $D) = _", "def fetch(a) = 1", 0),
            ("foo { |$A| _ }", "foo { |a = 1| a }", 0),
            ("foo { |$A = _| _ }", "foo { |a = 1| a }", 1),
            ("def fetch($A, *) = _", "def fetch(a = 1, b = 2) = 1", 0),
            ("def fetch($A, $B = _, *) = _", "def fetch(a, b = 1) = 1", 1),
            ("def fetch($A, $B = _, *) = _", "def fetch(a, b) = 1", 0),
            (
                "def fetch($A, $B = _, *) = _",
                "def fetch(a, b = 1, *r) = 1",
                1,
            ),
            (
                "def fetch($A, $B = _) = _",
                "def fetch(a, b = 1, c = 2) = 1",
                0,
            ),
            ("def fetch(*, $A) = _", "def fetch(a = 1, b) = 1", 1),
            ("def fetch(*, $A) = _", "def fetch(a, b = 1) = 1", 0),
        ];
        for (pattern, source, want) in cases {
            assert_eq!(
                matches(pattern, source),
                *want,
                "{pattern} against {source}"
            );
        }
    }

    /// Keyword arguments belong to a `**` slot when the pattern has one, so a
    /// `*` run beside it cannot take them as a second, spurious binding.
    #[test]
    fn a_splat_run_leaves_keywords_to_the_hash_rest() {
        for pattern in ["foo(*, **)", "foo(*$A, **$B)", "foo(*, a: _)"] {
            assert_eq!(matches(pattern, "foo(1, a: 2)"), 1, "{pattern}");
            assert_eq!(matches(pattern, "foo(a: 2)"), 1, "{pattern}");
        }
        assert_eq!(matches("foo(*, **)", "foo(1)"), 1);
        assert_eq!(matches("foo(*$A)", "foo(1, a: 2)"), 1);
    }

    /// D118 still holds for one rest: each pair a key metavariable can take is
    /// its own match.
    #[test]
    fn a_key_metavariable_with_one_rest_is_a_match_per_pair() {
        assert_eq!(matches("{$K: $V, **$R}", "x = {a: 1, b: 2, c: 3}"), 3);
    }

    /// `.` and `&.` are two operators at every depth, the root included: a
    /// rule that wants both writes both (D143).
    #[test]
    fn safe_navigation_and_a_plain_dot_do_not_match_at_the_pattern_root() {
        assert_eq!(matches("$R.foo(*$A)", "a&.foo"), 0);
        assert_eq!(matches("$R.foo(*$A)", "a.foo"), 1);
        assert_eq!(matches("$R&.foo(*$A)", "a.foo"), 0);
        assert_eq!(matches("$R&.foo(*$A)", "a&.foo"), 1);
    }

    /// Below the root the pattern has matched an expression that *consumes* the
    /// short-circuited value, and the matcher cannot see what the template does
    /// with it. `!xs&.any?` and `xs&.none?` disagree on nil.
    #[test]
    fn safe_navigation_does_not_match_a_plain_dot_below_the_root() {
        assert_eq!(matches("!$X.any?", "!xs&.any?"), 0);
        assert_eq!(matches("!$X.any?", "!xs.any?"), 1);
    }

    /// Writing `&.` in the pattern is how a rule asks for it, at any depth.
    #[test]
    fn a_pattern_may_ask_for_safe_navigation_outright() {
        assert_eq!(matches("!$X&.any?", "!xs&.any?"), 1);
        assert_eq!(matches("!$X&.any?", "!xs.any?"), 0);
    }

    /// The narrowing must not reach a metavariable: `$X` is spelled as a bare
    /// call, and reading that spelling as "an ordinary dot" would stop every
    /// wildcard from binding a safe-navigated receiver.
    #[test]
    fn a_metavariable_still_binds_a_safe_navigated_call() {
        assert_eq!(matches("foo($X)", "foo(a&.b)"), 1);
    }

    /// D115's premise about Prism: explicit parens are what tell `a()` apart
    /// from `a`, and they live in `opening_loc` rather than in `arguments`.
    #[test]
    fn an_empty_argument_list_is_not_a_variable_call() {
        let result = ruby_prism::parse(b"a()");
        let node = result.node();
        let program = node.as_program_node().expect("program");
        let stmt = program.statements().body().iter().next().expect("one");
        let call = stmt.as_call_node().expect("call");
        assert!(call.arguments().is_none(), "no arguments node");
        assert!(call.opening_loc().is_some(), "parens are the opening loc");
        assert!(!call.is_variable_call(), "so it is not a bare name");
    }

    #[test]
    fn literal_pattern_matches_itself() {
        assert_eq!(matches("return nil", "def a; return nil; end"), 1);
        assert_eq!(matches("return nil", "def a; return 1; end"), 0);
    }

    /// The corpus 001 fixture in miniature: a text search finds four, a
    /// structural one finds one.
    #[test]
    fn strings_comments_and_heredocs_are_not_code() {
        let src = r#"
def a
  return nil if x
  # return nil
  s = "return nil"
  t = <<~T
    return nil
  T
end
"#;
        assert_eq!(matches("return nil", src), 1);
    }

    /// Prism spells a bare name as a `CallNode` or a `LocalVariableReadNode`
    /// depending on whether anything in scope declares it, and a pattern is
    /// parsed with no scope at all. So `widget.status` used to match only the
    /// undeclared spelling -- a parameter or block variable of the same name
    /// made byte-identical source a silent zero-result miss.
    #[test]
    fn a_declared_receiver_matches_the_same_as_an_undeclared_one() {
        let p = "widget.status";
        assert_eq!(matches(p, "def check; widget.status; end"), 1);
        assert_eq!(matches(p, "def check(widget:); widget.status; end"), 1);
        assert_eq!(matches(p, "def check(widget); widget.status; end"), 1);
        assert_eq!(matches(p, "[1].each { |widget| widget.status }"), 1);
        assert_eq!(matches(p, "widget = Widget.new; widget.status"), 1);
        // The identifier still has to be the right one.
        assert_eq!(matches(p, "def check(gadget:); gadget.status; end"), 0);
    }

    /// A local that shadows a method is not that method. The equivalence stops
    /// at the pattern root for this: a bare pattern is a call, and `to_s`'s
    /// local `display_name` is a `GT:ignore` site in the testbed that the
    /// unrestricted version rewrote.
    #[test]
    fn a_bare_pattern_does_not_match_a_local_that_shadows_the_method() {
        let src = "def to_s\n  display_name = short_code if short_code\n  display_name\nend\n";
        assert_eq!(matches("display_name", src), 0);
        // The method call it *is* meant to reach still matches.
        assert_eq!(matches("display_name", "def to_s; display_name; end"), 1);
    }

    /// The equivalence is between two spellings of one identifier, not a
    /// licence to conflate a name with anything else that reads like one.
    #[test]
    fn the_identifier_equivalence_does_not_reach_past_bare_names() {
        // A constant is not a local, whatever the case of the letters.
        assert_eq!(matches("Widget.status", "widget = 1; widget.status"), 0);
        // Nor is an instance variable.
        assert_eq!(matches("widget.status", "def a; @widget.status; end"), 0);
        // A call with arguments is a call, not a bare name.
        assert_eq!(
            matches("widget.status", "def a(widget); widget(1).status; end"),
            0
        );
    }

    /// `return nil_value` must not match `return nil` -- the prefix bug that
    /// makes comby produce a different working program.
    #[test]
    fn identifier_prefixes_do_not_match() {
        assert_eq!(matches("return nil", "def a; return nil_value; end"), 0);
    }

    #[test]
    fn metavariables_bind_any_node() {
        assert_eq!(matches("foo($A)", "foo(1); foo(bar); foo(x.y)"), 3);
        assert_eq!(matches("foo($A)", "foo(); foo(1, 2)"), 0);
    }

    /// D16: a repeated metavariable requires AST equality, not equal text.
    #[test]
    fn repeated_metavariable_requires_equality() {
        assert_eq!(matches("foo($A, $A)", "foo(x, x)"), 1);
        assert_eq!(matches("foo($A, $A)", "foo(x, y)"), 0);
        // Layout differs, structure does not.
        assert_eq!(matches("foo($A, $A)", "foo( x , x )"), 1);
    }

    /// A pattern with a receiver must not match a call that has none.
    ///
    /// `children` drops absent optional fields, so a call's `receiver` and its
    /// `arguments` both arrive as the lone child when the other is missing, and
    /// the positional comparison lined them up: `$X.foo` matched `foo(bar)`,
    /// binding `$X` to the argument list. Two different programs -- `CALL` with
    /// a receiver versus `FCALL` with an argument -- reported as the same site.
    /// `find` is observation, and over-reporting is as much a lie as a miss.
    #[test]
    fn a_receiver_in_the_pattern_requires_one_in_the_target() {
        assert_eq!(matches("$X.foo", "bar.foo"), 1);
        assert_eq!(matches("$X.foo", "foo(bar)"), 0);
        assert_eq!(matches("foo($X)", "foo(bar)"), 1);
        assert_eq!(matches("foo($X)", "bar.foo"), 0);
        // A block is the other thing that can be the lone child.
        assert_eq!(matches("$X.foo { $B }", "bar.foo { 1 }"), 1);
        assert_eq!(matches("$X.foo { $B }", "foo { 1 }"), 0);
        assert_eq!(matches("foo { $B }", "foo { 1 }"), 1);

        // Presence is compared for the receiver only. A splat must still be
        // able to absorb nothing, where the pattern carries an arguments node
        // and the target does not.
        assert_eq!(matches("foo(*$REST)", "foo()"), 1);
        // And `foo` still equals `foo()`, which is a parse artifact (D36).
        assert_eq!(matches("foo", "foo()"), 1);
        assert_eq!(matches("foo", "x.foo"), 0);
    }

    #[test]
    fn sequence_metavariables_absorb_siblings() {
        assert_eq!(matches("foo(*$REST)", "foo(); foo(1); foo(1, 2, 3)"), 3);
        assert_eq!(matches("foo($A, *$REST)", "foo(1); foo(1, 2)"), 2);
        assert_eq!(matches("foo($A, *$REST)", "foo()"), 0);
    }

    #[test]
    fn anonymous_wildcards_do_not_bind() {
        assert_eq!(matches("foo(_)", "foo(1); foo(x)"), 2);
        assert_eq!(matches("foo(_, _)", "foo(1, 2)"), 1);
    }

    /// Metavariables in method-name position, which only lex because of D18.
    #[test]
    fn metavariables_match_method_names() {
        assert_eq!(matches("x.$M", "x.foo; x.bar; y.foo"), 2);
    }

    /// A metavariable may bind in a name position and be met again as an
    /// expression. `{ |$P| $P.active? }` is the natural way to write this and
    /// would otherwise silently match nothing.
    #[test]
    fn a_metavariable_spans_name_and_node_positions() {
        assert_eq!(matches("x.each { |$P| $P.go }", "x.each { |a| a.go }"), 1);
        assert_eq!(matches("x.each { |$P| $P.go }", "x.each { |a| b.go }"), 0);
    }

    /// Brace and do/end blocks are the same structure, so one pattern matches
    /// both -- something a text or template tool has to special-case.
    #[test]
    fn brace_and_do_end_blocks_are_one_structure() {
        assert_eq!(
            matches("x.each { |$P| $B }", "x.each do |a|\n  go(a)\nend"),
            1
        );
    }

    fn hits_for<'a>(
        pattern: &str,
        src: &'a str,
        parsed: &'a ruby_prism::ParseResult<'a>,
        prepared: &'a Prepared,
        p_node: &'a Node<'a>,
    ) -> Vec<Match<'a>> {
        let _ = (pattern, src);
        let p_root = pattern_root(p_node).expect("single expression");
        search(&p_root, &parsed.node(), prepared, &Criteria::none())
    }

    /// Method-name alternation, the predicate ranked first in the backlog:
    /// `select` and `find_all` are synonyms and one rule must match both.
    #[test]
    fn name_constraints_narrow_a_match() {
        let prepared = prepare("$R.$SEL { |$P| $B }.first").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "a.select { |x| x.b }.first\nc.find_all { |y| y.d }.first\ne.reject { |z| z.f }.first\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        assert_eq!(hits.len(), 3, "structural match should find all three");

        let mut constraints = HashMap::new();
        constraints.insert(
            "$SEL".to_string(),
            Constraint {
                name: Some(vec!["select".into(), "find_all".into()]),
                ..Default::default()
            },
        );
        let scope = Scope::default();
        let narrowed = hits
            .iter()
            .filter(|m| {
                satisfies(
                    m,
                    &constraints,
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default(),
                )
            })
            .count();
        assert_eq!(narrowed, 2, "reject is not a synonym for select");
    }

    /// Receiver narrowing: the capability no other Ruby structural tool
    /// offers. `node_pattern` has no notion of a receiver and Ruby LSP matches
    /// by bare name, so both would rewrite all three of these.
    #[test]
    fn type_constraints_narrow_by_receiver() {
        let prepared = prepare("$R.display_name").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "Account.display_name\nWidget.display_name\nthing.display_name\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        assert_eq!(hits.len(), 3, "all three match structurally");

        // These are constant receivers, so they are *class* calls. Asking for
        // Account's instance method correctly matches none of them -- the
        // distinction this test used to be blind to.
        let mut instances = HashMap::new();
        instances.insert(
            "$R".to_string(),
            Constraint {
                receiver_type: Some("Account".into()),
                kind: Some(Kind::Instance),
                ..Default::default()
            },
        );
        let scope = Scope::default();
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &instances,
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            0
        );

        let mut classes = HashMap::new();
        classes.insert(
            "$R".to_string(),
            Constraint {
                receiver_type: Some("Account".into()),
                kind: Some(Kind::Class),
                ..Default::default()
            },
        );
        let narrowed = hits
            .iter()
            .filter(|m| {
                satisfies(
                    m,
                    &classes,
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default(),
                )
            })
            .count();
        assert_eq!(narrowed, 1, "only Account's class call, not Widget's");
    }

    /// Q13: a constraint rejection must drive backtracking, not discard the
    /// match. Binding `$K` to an already-shortened `name:` fails
    /// `same_name_as` -- an implicit value has no identifier -- and the `size`
    /// pair, which would satisfy it, must still be found.
    /// The owner of a definition is decided by the receiver, not by lexical
    /// nesting. Three spellings put a body somewhere other than the class it is
    /// written inside, and reading the owner off the nesting is silently wrong
    /// for each -- catalogued in Shopify rubydex's `docs/ruby-behaviors.md`.
    #[test]
    fn a_definitions_owner_is_its_receiver_not_its_nesting() {
        // `::` resets the namespace: `class ::Bar` in `module Foo` is `Bar`.
        assert_eq!(
            enclosing_class(&["Foo".into(), "::Bar".into()]),
            Some("Bar".to_string())
        );
        // Without the reset it nests, which is what an ordinary class does.
        assert_eq!(
            enclosing_class(&["Foo".into(), "Bar".into()]),
            Some("Foo::Bar".to_string())
        );
        // And a reset discards *everything* outside it, not one level.
        assert_eq!(
            enclosing_class(&["A".into(), "B".into(), "::C".into(), "D".into()]),
            Some("C::D".to_string())
        );

        // `class << self` opens a context, not a class, and stays transparent.
        assert_eq!(
            enclosing_class(&["Foo".into(), SINGLETON.into()]),
            Some("Foo".to_string())
        );
        // `class << Foo` inside `class Bar` belongs to Foo. Attributing it to
        // Bar renamed methods under a class that does not own them.
        assert_eq!(
            enclosing_class(&["Bar".into(), "::Foo".into()]),
            Some("Foo".to_string())
        );

        // An owner rwr cannot name -- `class << obj` -- must not borrow the
        // enclosing class's name. It gets one no constant can spell, so a rule
        // naming a real class matches nothing inside: under-matching, which is
        // the safe direction.
        let unknown = enclosing_class(&["Bar".into(), format!("{ROOTED}{UNKNOWN_OWNER}")]);
        assert_eq!(unknown.as_deref(), Some(UNKNOWN_OWNER));
        assert_ne!(unknown.as_deref(), Some("Bar"));
    }

    /// The asymmetry that makes `type_not:` safe. `name_not:` passes when the
    /// capture has no identifier, because nothing that is not an identifier can
    /// be one of the excluded ones. A type exclusion must do the opposite: an
    /// unresolved receiver is "unknown", and letting unknown through an
    /// exclusion turns a narrowing predicate into a widening one -- every
    /// receiver rwr cannot see would sail past a guard written to stop it.
    #[test]
    fn an_unresolved_receiver_fails_a_type_exclusion() {
        let refused = Verdict::BadBinding {
            capture: "X".to_string(),
            miss: ConstraintMiss::TypeNot {
                resolved: None,
                excluded: vec!["TrueClass".to_string()],
            },
        };
        assert_ne!(refused, Verdict::Ok);
        assert_eq!(refused.constraint(), "type_not");
        // The report must say *which* happened, as `type:` does: "did not
        // resolve" is fixed by writing a signature, "resolved to an excluded
        // class" is the constraint doing its job.
        assert!(
            refused.detail(true).contains("did not resolve"),
            "{}",
            refused.detail(true)
        );

        let excluded = Verdict::BadBinding {
            capture: "X".to_string(),
            miss: ConstraintMiss::TypeNot {
                resolved: Some("Boolean".to_string()),
                excluded: vec!["Boolean".to_string()],
            },
        };
        assert!(
            excluded.detail(true).contains("resolved to Boolean"),
            "{}",
            excluded.detail(true)
        );
    }

    /// An unresolved receiver and a wrongly-resolved one are different problems
    /// with different fixes, and they read identically until the report says
    /// which happened. Receiver narrowing is conservative, so this is the most
    /// common surprise the design produces.
    #[test]
    fn an_unresolved_receiver_reads_differently_from_a_wrong_one() {
        let unresolved = Verdict::BadBinding {
            capture: "R".to_string(),
            miss: ConstraintMiss::Type {
                resolved: None,
                wanted: "Widget".to_string(),
                wrong_kind: false,
            },
        };
        let wrong = Verdict::BadBinding {
            capture: "R".to_string(),
            miss: ConstraintMiss::Type {
                resolved: Some("Gadget".to_string()),
                wanted: "Widget".to_string(),
                wrong_kind: false,
            },
        };
        assert!(unresolved.detail(true).contains("did not resolve"));
        assert!(wrong.detail(true).contains("Gadget"));
        assert_ne!(unresolved.detail(true), wrong.detail(true));
        // Both name the same predicate, so a machine consumer groups them.
        assert_eq!(unresolved.constraint(), "type");
        assert_eq!(wrong.constraint(), "type");
    }

    /// A rule bug is not a scope miss. Both used to report as `WrongScope`,
    /// which sent an author looking at their `scope:` for a typo'd `where:` key.
    #[test]
    fn a_rule_bug_is_distinct_from_a_scope_miss() {
        assert_eq!(Verdict::Bug("x").constraint(), "rule-bug");
        assert_eq!(
            Verdict::WrongScope(ScopeMiss::Singleton { wanted: true }).constraint(),
            "singleton"
        );
    }

    #[test]
    fn a_rejected_binding_is_retried_not_abandoned() {
        let prepared = prepare("{**$B, $K: $V, **$A}").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let p_root = pattern_root(&p_node).expect("single expression");

        let mut constraints = HashMap::new();
        constraints.insert(
            "$K".to_string(),
            Constraint {
                same_name_as: Some("$V".into()),
                ..Default::default()
            },
        );
        let scope = Scope::default();
        let hierarchy = Hierarchy::default();
        let sigs = crate::sigs::Signatures::default();
        let contained = std::collections::HashMap::new();
        let criteria = Criteria {
            explain: false,
            constraints: &constraints,
            contained: &contained,
            scope: &scope,
            hierarchy: &hierarchy,
            sigs: &sigs,
        };

        // `name:` is already shorthand and cannot satisfy the constraint, so the
        // search must move on to `size: size` rather than reporting nothing.
        let src = "x = {name:, size: size}\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        assert_eq!(
            search(&p_root, &parsed.node(), &prepared, &criteria).len(),
            1
        );
    }

    /// Q13 settled that a *rejected* binding is retried. It also asserted that
    /// several *valid* bindings on one node are reported once and need a second
    /// pass -- which made a hash of same-name pairs convert one pair per run
    /// while the run reported success. The split point of a flanking sequence
    /// metavariable is a real choice, and each choice is a distinct match.
    #[test]
    fn every_valid_binding_on_one_node_is_a_match() {
        let prepared = prepare("{**$B, $K: $V, **$A}").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let p_root = pattern_root(&p_node).expect("single expression");

        let mut constraints = HashMap::new();
        constraints.insert(
            "$K".to_string(),
            Constraint {
                same_name_as: Some("$V".into()),
                ..Default::default()
            },
        );
        let scope = Scope::default();
        let hierarchy = Hierarchy::default();
        let sigs = crate::sigs::Signatures::default();
        let contained = std::collections::HashMap::new();
        let criteria = Criteria {
            explain: false,
            constraints: &constraints,
            contained: &contained,
            scope: &scope,
            hierarchy: &hierarchy,
            sigs: &sigs,
        };

        let src = "x = {name: name, value: value, verified_at: verified_at}\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = search(&p_root, &parsed.node(), &prepared, &criteria);
        assert_eq!(hits.len(), 3, "one match per convertible pair");

        // Distinct pairs, not the same one reported three times.
        let mut keys: Vec<String> = hits
            .iter()
            .map(|m| match m.env.get("K") {
                Some(Bound::Name(n)) => String::from_utf8_lossy(n).into_owned(),
                other => panic!("$K should bind an identifier, got {other:?}"),
            })
            .collect();
        keys.sort();
        assert_eq!(keys, ["name", "value", "verified_at"]);

        // A pair the constraint declines is still declined, so enumeration has
        // not turned into "report every split".
        let mixed = "x = {name: name, value: other}\n";
        let parsed = ruby_prism::parse(mixed.as_bytes());
        assert_eq!(
            search(&p_root, &parsed.node(), &prepared, &criteria).len(),
            1
        );
    }

    /// `{foo: foo}` -> `{foo:}` turns on a symbol key and a variable read
    /// naming the same identifier -- the same name across different node kinds,
    /// which D16's AST equality cannot express.
    #[test]
    fn same_name_relates_two_captures() {
        let prepared = prepare("{$K => $V}").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "a = {:foo => foo}\nb = {:foo => bar}\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        assert_eq!(hits.len(), 2, "both match structurally");

        let mut constraints = HashMap::new();
        constraints.insert(
            "$K".to_string(),
            Constraint {
                same_name_as: Some("$V".into()),
                ..Default::default()
            },
        );
        let scope = Scope::default();
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &constraints,
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            1,
            "only the pair naming the same identifier"
        );
    }

    /// And a symbol *value* is not a read of the key.
    ///
    /// `same_name_as` matched `{a: :a}`, so the shipped `style/hash-shorthand`
    /// rule -- part of `rwr rewrite all`, the set the docs call safe for
    /// unattended use -- rewrote it to `{a:}`, which calls a method `a` instead
    /// of holding the symbol. The output still parses, so a `ruby -c` oracle
    /// could not see it. Measured: 113 such pairs in discourse, 16 in rails,
    /// 2 in mastodon.
    #[test]
    fn a_symbol_value_is_not_a_read_of_the_key() {
        let rule = "match: '{**$BEFORE, $K: $V, **$AFTER}'\nwhere:\n  $K:\n    \
                    same_name_as: $V\nrewrite: '{**$BEFORE, $K:, **$AFTER}'\n";
        assert_eq!(
            applied(rule, "h = { name: name }\n"),
            1,
            "the real shorthand"
        );
        assert_eq!(applied(rule, "h = { name: :name }\n"), 0);
        assert_eq!(applied(rule, "h = { :name => :name }\n"), 0);
        assert_eq!(applied(rule, "h = { name: \"name\" }\n"), 0);
    }

    /// D51: a rename must reach subclass call sites, or it ships a
    /// NoMethodError. Off by default -- narrowing may only ever narrow -- and
    /// on for a rename, where leaving one behind breaks the code.
    #[test]
    fn subclasses_are_admitted_only_when_asked_for() {
        let prepared = prepare("$R.display_name").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "premium = Premium.new\npremium.display_name\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        assert_eq!(hits.len(), 1);

        let hierarchy = Hierarchy::from_source("class Premium < Account; end");
        let scope = Scope::default();
        let constrain = |subclasses| {
            let mut c = HashMap::new();
            c.insert(
                "$R".to_string(),
                Constraint {
                    name: None,
                    receiver_type: Some("Account".into()),
                    kind: Some(Kind::Instance),
                    subclasses,
                    ..Default::default()
                },
            );
            c
        };

        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &constrain(Some(true)),
                    &scope,
                    &hierarchy,
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            1,
            "a Premium receiver should match Account once subclasses are admitted"
        );
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &constrain(None),
                    &scope,
                    &hierarchy,
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            0,
            "and must not, by default"
        );
    }

    /// An unresolvable receiver must *not* match. Narrowing may only ever
    /// narrow -- a site rwr cannot resolve is missed and surfaces as residue,
    /// never silently rewritten.
    #[test]
    fn an_unresolvable_receiver_does_not_match() {
        let prepared = prepare("$R.display_name").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "thing.display_name\n@memo.display_name\na.b.display_name\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);

        let mut constraints = HashMap::new();
        constraints.insert(
            "$R".to_string(),
            Constraint {
                receiver_type: Some("Account".into()),
                ..Default::default()
            },
        );
        let scope = Scope::default();
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &constraints,
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            0
        );
    }

    /// Ruby does not care what order methods appear in. A read written above
    /// the `initialize` that assigns the ivar must still resolve.
    #[test]
    fn instance_variables_resolve_regardless_of_method_order() {
        let prepared = prepare("$R.display_name").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "class Widget\n  def go\n    @account.display_name\n  end\n\n  def initialize\n    @account = Account.new\n  end\nend\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);

        let mut constraints = HashMap::new();
        constraints.insert(
            "$R".to_string(),
            Constraint {
                receiver_type: Some("Account".into()),
                kind: Some(Kind::Instance),
                ..Default::default()
            },
        );
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &constraints,
                    &Scope::default(),
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            1
        );
    }

    /// Instance variables are 5.7% of rails call receivers and are
    /// overwhelmingly assigned once in `initialize` and read from every other
    /// method -- so unlike a local, an ivar's binding must survive a `def`.
    #[test]
    fn instance_variables_resolve_across_methods() {
        let prepared = prepare("$R.display_name").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "class Widget\n  def initialize\n    @account = Account.new\n    @other = Company.new\n  end\n\n  def go\n    @account.display_name\n  end\n\n  def stop\n    @other.display_name\n  end\nend\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        assert_eq!(hits.len(), 2, "both match structurally");

        let mut constraints = HashMap::new();
        constraints.insert(
            "$R".to_string(),
            Constraint {
                receiver_type: Some("Account".into()),
                kind: Some(Kind::Instance),
                ..Default::default()
            },
        );
        let scope = Scope::default();
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &constraints,
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            1,
            "only the ivar assigned from Account.new"
        );
    }

    /// Locals assigned from a constructor resolve, which reaches the
    /// second-largest receiver bucket (17.9% of rails calls) with no inference
    /// beyond reading the assignment.
    #[test]
    fn locals_assigned_from_a_constructor_resolve() {
        let prepared = prepare("$R.display_name").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "def a\n  account = Account.new\n  account.display_name\nend\ndef b\n  widget = Widget.new\n  widget.display_name\nend\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        assert_eq!(hits.len(), 2, "both match structurally");

        let mut constraints = HashMap::new();
        constraints.insert(
            "$R".to_string(),
            Constraint {
                receiver_type: Some("Account".into()),
                ..Default::default()
            },
        );
        let scope = Scope::default();
        let narrowed = hits
            .iter()
            .filter(|m| {
                satisfies(
                    m,
                    &constraints,
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default(),
                )
            })
            .count();
        assert_eq!(narrowed, 1, "only the local assigned from Account.new");
    }

    /// `Account.display_name` and `account.display_name` name different
    /// methods. Conflating them made a rename of one silently rewrite the
    /// other, which is the exact failure the design exists to prevent.
    #[test]
    fn class_and_instance_receivers_are_different_methods() {
        let prepared = prepare("$R.display_name").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "Account.display_name\naccount = Account.new\naccount.display_name\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        assert_eq!(hits.len(), 2, "both match structurally");

        let scope = Scope::default();
        let constrain = |kind| {
            let mut c = HashMap::new();
            c.insert(
                "$R".to_string(),
                Constraint {
                    name: None,
                    receiver_type: Some("Account".into()),
                    kind,
                    subclasses: None,
                    ..Default::default()
                },
            );
            c
        };

        let instances = constrain(Some(Kind::Instance));
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &instances,
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            1,
            "only account.display_name is an instance call"
        );

        let classes = constrain(Some(Kind::Class));
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &classes,
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            1,
            "only Account.display_name is a class call"
        );

        // Default is instance, matching Ruby's `Account#display_name`.
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &constrain(None),
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            1
        );
    }

    /// `self` means the class inside `def self.x` and an instance inside an
    /// ordinary method, so the same expression resolves differently.
    #[test]
    fn self_resolves_by_singleton_context() {
        let prepared = prepare("self.display_name").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "class Account\n  def self.a; self.display_name; end\n  def b; self.display_name; end\nend\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        assert_eq!(hits.len(), 2);
        assert_eq!(hits.iter().filter(|m| m.singleton).count(), 1);
    }

    /// Implicit-self calls split by singleton context, so a class-method
    /// rename cannot reach into an instance method's body or the reverse.
    #[test]
    fn inside_can_require_singleton_context() {
        let prepared = prepare("display_name").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src =
            "class Account\n  def self.a; display_name; end\n  def b; display_name; end\nend\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        assert_eq!(hits.len(), 2);

        let singleton = Scope {
            inside: Some("Account".into()),
            singleton: Some(true),
            ..Default::default()
        };
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &HashMap::new(),
                    &singleton,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            1
        );

        let instance = Scope {
            inside: Some("Account".into()),
            singleton: Some(false),
            ..Default::default()
        };
        assert_eq!(
            hits.iter()
                .filter(|m| satisfies(
                    m,
                    &HashMap::new(),
                    &instance,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default()
                ))
                .count(),
            1
        );
    }

    /// `inside:` reaches implicit-self call sites, which measurement (b) found
    /// are 43.5% of all calls -- the largest bucket, and free from lexical
    /// scope alone.
    #[test]
    fn inside_narrows_to_a_lexical_scope() {
        let prepared = prepare("display_name").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "class Account\n  def a; display_name; end\nend\nclass Widget\n  def b; display_name; end\nend\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        assert_eq!(hits.len(), 2, "both implicit-self calls match structurally");

        let scope = Scope {
            inside: Some("Account".into()),
            ..Default::default()
        };
        let narrowed = hits
            .iter()
            .filter(|m| {
                satisfies(
                    m,
                    &HashMap::new(),
                    &scope,
                    &Hierarchy::default(),
                    &crate::sigs::Signatures::default(),
                )
            })
            .count();
        assert_eq!(narrowed, 1, "only the call inside Account");
    }

    /// A constraint naming a metavariable the pattern never binds is a rule
    /// bug, and refusing surfaces it rather than silently passing.
    #[test]
    fn a_constraint_on_an_unbound_metavariable_refuses() {
        let prepared = prepare("foo($A)").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "foo(1)\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);

        let mut constraints = HashMap::new();
        constraints.insert(
            "$NOPE".to_string(),
            Constraint {
                name: Some(vec!["x".into()]),
                ..Default::default()
            },
        );
        let scope = Scope::default();
        assert!(hits.iter().all(|m| !satisfies(
            m,
            &constraints,
            &scope,
            &Hierarchy::default(),
            &crate::sigs::Signatures::default()
        )));
    }

    /// A metavariable in *label* position binds as a name, not a node -- the
    /// key's source is `foo:` including the colon, which a node capture would
    /// splice back in and produce `foo::`.
    #[test]
    fn a_label_key_binds_as_a_name() {
        let prepared = prepare("{$K: $V}").expect("prepares");
        let p_parsed = ruby_prism::parse(prepared.source.as_bytes());
        let p_node = p_parsed.node();
        let src = "a = {foo: foo}\nb = {:bar => bar}\n";
        let parsed = ruby_prism::parse(src.as_bytes());
        let hits = hits_for("", src, &parsed, &prepared, &p_node);
        // One pattern covers both spellings: the rocket and the label parse to
        // the same node, and spelling is opt-in rather than baked into equality.
        assert_eq!(hits.len(), 2);
        assert!(matches!(hits[0].env.get("K"), Some(Bound::Name(_))));
    }

    /// Nested matches are reported: find is observation (D15).
    #[test]
    fn search_is_reentrant() {
        assert_eq!(matches("foo($A)", "foo(foo(1))"), 2);
    }

    /// A pattern matches a shape; `contains:` says "and somewhere inside it,
    /// this". Metavariables shared with the outer pattern must agree, which is
    /// the whole difference between a useful containment and a vacuous one.
    #[test]
    fn contains_ties_a_subpattern_to_the_outer_bindings() {
        let rule = "match: $R.each { |$X| $B }\nwhere:\n  $B:\n    contains: $X.$ASSOC.$FIELD\n";

        assert_eq!(applied(rule, "xs.each { |o| puts o.customer.name }\n"), 1);
        // Nothing of that shape inside.
        assert_eq!(applied(rule, "xs.each { |o| puts \"plain\" }\n"), 0);
        // The right shape on the *wrong* receiver: `other` is not the block's
        // parameter, and without the agreement check this would match.
        assert_eq!(
            applied(rule, "xs.each { |o| puts other.customer.name }\n"),
            0
        );
    }

    /// The outer binding is the block's *parameter* and the inner one a *read*
    /// of it -- same variable, different nodes, different spans. Comparing
    /// spans would call them different.
    #[test]
    fn a_parameter_and_a_read_of_it_agree() {
        let rule = "match: $R.each { |$X| $B }\nwhere:\n  $B:\n    contains: $X.$M\n";
        assert_eq!(applied(rule, "xs.each { |thing| thing.save }\n"), 1);
    }

    /// The part of the chained-receiver bucket that carries its own answer.
    ///
    /// Following a chain in general needs a method's return type, which only
    /// 2-4% of definitions state syntactically. `Widget.new` states it.
    #[test]
    fn a_constructor_chain_resolves_its_receiver() {
        let rule =
            "match: $R.display_name\nwhere:\n  $R:\n    type: Widget\nrewrite: $R.full_name\n";
        assert_eq!(applied(rule, "Widget.new.display_name\n"), 1);
        assert_eq!(applied(rule, "Widget.new(1, 2).display_name\n"), 1);
        assert_eq!(applied(rule, "Other.new.display_name\n"), 0);
        // Unresolved is not a match: narrowing may only ever narrow.
        assert_eq!(applied(rule, "something.display_name\n"), 0);
    }

    /// Methods that hand their receiver back pass the type through, and compose.
    #[test]
    fn identity_methods_pass_the_type_along() {
        let rule =
            "match: $R.display_name\nwhere:\n  $R:\n    type: Widget\nrewrite: $R.full_name\n";
        assert_eq!(applied(rule, "Widget.new.freeze.display_name\n"), 1);
        assert_eq!(applied(rule, "Widget.new.dup.itself.display_name\n"), 1);
        // `then` returns the *block's* value, so it is not one of them.
        assert_eq!(applied(rule, "Widget.new.then { |w| w }.display_name\n"), 0);
    }

    /// A namespaced receiver is spelled whole, so two classes sharing a last
    /// segment stay two classes on the call side as well as the definition side.
    ///
    /// `resolve_type` used to return the bare last segment for a constant path,
    /// so `type: Account` matched `Billing::Account.foo` and `Sales::Account.foo`
    /// alike -- and `same_class` short-circuits on string equality, so the
    /// hierarchy never got the chance to separate them.
    #[test]
    fn a_namespaced_receiver_is_not_its_short_namesake() {
        let on = |class: &str| {
            format!(
                "match: $R.display_name\nwhere:\n  $R:\n    type: {class}\n    kind: class\n\
                 rewrite: $R.full_name\n"
            )
        };
        let account = on("Account");
        assert_eq!(applied(&account, "Account.display_name\n"), 1);
        assert_eq!(applied(&account, "Billing::Account.display_name\n"), 0);

        let qualified = on("Billing::Account");
        assert_eq!(applied(&qualified, "Billing::Account.display_name\n"), 1);
        assert_eq!(applied(&qualified, "Sales::Account.display_name\n"), 0);
        assert_eq!(applied(&qualified, "Account.display_name\n"), 0);
    }

    /// A receiver written without its namespace means what Ruby means by it.
    ///
    /// D100's lexical rule reached superclasses and mixins; the bare-constant
    /// receiver stayed literal, so `Account.new` inside `module Billing` was the
    /// top-level namesake -- matched by a rule about the wrong class, and missed
    /// by the rule about the right one. Both directions, because one name meant
    /// two things in the same run.
    #[test]
    fn a_bare_receiver_is_read_where_it_is_written() {
        let on = |class: &str| {
            format!(
                "match: $R.display_name\nwhere:\n  $R:\n    type: {class}\nrewrite: $R.full_name\n"
            )
        };
        let source = "class Account\n  def display_name; end\nend\n\
                      module Billing\n  class Account\n    def display_name; end\n  end\n  \
                      class Invoice\n    def who\n      Account.new.display_name\n    end\n  \
                      end\nend\n";
        assert_eq!(applied(&on("Account"), source), 0, "not the top-level one");
        assert_eq!(applied(&on("Billing::Account"), source), 1, "the sibling");
    }

    /// `Widget.new` is an instance; `Widget` is the class object. A constructor
    /// chain must not satisfy a class-method constraint.
    #[test]
    fn a_constructor_chain_is_an_instance_not_the_class() {
        let rule = "match: $R.display_name\nwhere:\n  $R:\n    type: Widget\n    kind: class\nrewrite: $R.full_name\n";
        assert_eq!(applied(rule, "Widget.new.display_name\n"), 0);
        assert_eq!(applied(rule, "Widget.display_name\n"), 1);
    }

    /// A signature is what makes the rest of the chained-receiver bucket
    /// reachable: `parser.document.foo` needs to know what `document` returns,
    /// and only a `sig` says so (D62).
    #[test]
    fn a_signature_resolves_a_chained_receiver() {
        let rule =
            "match: $R.display_name\nwhere:\n  $R:\n    type: Widget\nrewrite: $R.full_name\n";

        // Implicit self: the enclosing class is the receiver, so the signature
        // is looked up without needing to resolve anything first. This is the
        // largest slice of the chained bucket.
        let implicit = "class P\n  sig { returns(Widget) }\n  def widget; @w; end\n                          def go; widget.display_name; end\nend\n";
        assert_eq!(applied(rule, implicit), 1);

        // A type rwr cannot use yields nothing rather than a guess.
        let untyped = "class P\n  sig { returns(T.untyped) }\n  def widget; @w; end\n                         def go; widget.display_name; end\nend\n";
        assert_eq!(applied(rule, untyped), 0);

        // Resolution composes: a local from a constructor, then the signature.
        let chained = "class P\n  sig { returns(Widget) }\n  def widget; @w; end\nend\n\n                       p = P.new\np.widget.display_name\n";
        assert_eq!(applied(rule, chained), 1);

        // An unresolvable receiver stays unresolvable, signature or not.
        let unknown = "class P\n  sig { returns(Widget) }\n  def widget; @w; end\nend\n\n                       whatever.widget.display_name\n";
        assert_eq!(applied(rule, unknown), 0);
    }

    /// `gsub` -> `tr` is only valid character-for-character, so the predicate
    /// that makes it safe is the length -- not the shape, which is identical.
    #[test]
    fn length_separates_tr_from_gsub() {
        let rule = "match: $R.gsub($FROM, $TO)\nwhere:\n  $FROM:\n    is: string\n    length: 1\n  $TO:\n    is: string\n    length: 1\nrewrite: $R.tr($FROM, $TO)\n";
        assert_eq!(applied(rule, "a.gsub(\"-\", \"_\")\n"), 1);
        assert_eq!(applied(rule, "a.gsub(\"ab\", \"cd\")\n"), 0);
        assert_eq!(applied(rule, "a.gsub(/x/, \"y\")\n"), 0);
        // An interpolated string is a different node, so `is: string` excludes
        // it even though its content might be one character at runtime.
        assert_eq!(applied(rule, "a.gsub(\"#{v}\", \"y\")\n"), 0);
    }

    /// `is: constant` also picks the placeholder casing, because `FOO = 1` and
    /// `foo = 1` both parse and the case-repair loop only fires on a failure.
    #[test]
    fn is_constant_reaches_a_constant_assignment() {
        let rule = "match: $C = [*$ITEMS]\nwhere:\n  $C:\n    is: constant\nrewrite: $C = [*$ITEMS.sort]\n";
        assert_eq!(applied(rule, "FOO = [:b, :a]\n"), 1);
        assert_eq!(applied(rule, "foo = [:b, :a]\n"), 0);
    }
}
