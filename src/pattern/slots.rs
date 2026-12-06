//! Ruby's half of [`crate::splat`]: which splat a capture holds, and the slot
//! each capture in a template lands in.

use super::generated;
use super::matcher::{self, Bound, Env};
use super::metavar::Arity;
use super::prepare::Prepared;
use crate::splat::{Slot, Splat};
use ruby_prism::Node;
use std::collections::HashMap;

/// The splat a node is, if it is one. A keyword hash is braceless `k: 1` or
/// `**h`; an `**h` alone is what a bare `$X` finds inside a hash.
fn splat(node: &Node<'_>) -> Option<Splat> {
    match node {
        Node::SplatNode { .. } => Some(Splat::Positional),
        Node::KeywordHashNode { .. } | Node::AssocSplatNode { .. } => Some(Splat::Keyword),
        _ => None,
    }
}

/// Each named plain capture in a prepared template, once per occurrence, and
/// the slot it lands in. An occurrence the walk does not meet as a node -- a
/// name position -- lands in [`Slot::Other`].
pub(crate) fn slots(program: &Node<'_>, prepared: &Prepared) -> Vec<(String, Slot)> {
    let mut found = Vec::new();
    walk(program, Slot::Other, prepared, &mut found);
    let mut expected: HashMap<&str, usize> = HashMap::new();
    for b in prepared.bindings.values().filter(|b| b.arity == Arity::One) {
        if let Some(name) = &b.name {
            *expected.entry(name).or_default() += 1;
        }
    }
    for (name, count) in expected {
        let met = found.iter().filter(|(n, _)| n == name).count();
        found.extend((met..count).map(|_| (name.to_string(), Slot::Other)));
    }
    found
}

fn walk(node: &Node<'_>, slot: Slot, prepared: &Prepared, found: &mut Vec<(String, Slot)>) {
    if let Some(name) = matcher::placeholder_name(node, prepared) {
        found.push((name, slot));
        return;
    }
    // A run (`*$A`, `**$A`) is not a plain capture.
    if matcher::splat_placeholder_name(node, prepared).is_some() {
        return;
    }
    let arguments = argument_list(node);
    let array = matches!(node, Node::ArrayNode { .. });
    for child in generated::children(node) {
        match child.as_arguments_node() {
            Some(args) if arguments != Arguments::None => {
                let n = args.arguments().iter().count();
                for (i, arg) in args.arguments().iter().enumerate() {
                    let slot = match arguments {
                        // `x[k] = v`: the last argument is the value assigned.
                        Arguments::IndexWrite if i + 1 == n => Slot::Other,
                        _ => Slot::Argument { last: i + 1 == n },
                    };
                    walk(&arg, slot, prepared, found);
                }
            }
            _ if array => walk(&child, Slot::Element, prepared, found),
            _ => walk(&child, Slot::Other, prepared, found),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Arguments {
    /// Not an argument list a splat spreads into.
    None,
    Call,
    IndexWrite,
}

/// Whether `node`'s arguments are a call's argument list. Prism spells an
/// operator (`a + b`) and an attribute write (`a.b = v`) as calls too, but
/// neither takes a splat there.
fn argument_list(node: &Node<'_>) -> Arguments {
    match node {
        Node::SuperNode { .. } | Node::YieldNode { .. } => Arguments::Call,
        Node::CallNode { .. } => {
            let Some(call) = node.as_call_node() else {
                return Arguments::None;
            };
            let name = call.name().as_slice();
            if name == b"[]=" {
                Arguments::IndexWrite
            } else if call.is_attribute_write() {
                Arguments::None
            } else if name == b"[]"
                || call.opening_loc().is_some()
                || name
                    .first()
                    .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_' || *b >= 0x80)
            {
                Arguments::Call
            } else {
                Arguments::None
            }
        }
        _ => Arguments::None,
    }
}

/// The first capture holding a splat that the template writes where it does
/// not spread: its name, its kind, and the node it bound.
pub(crate) fn misplaced<'e, 'pr>(
    slots: &[(String, Slot)],
    env: &'e Env<'pr>,
) -> Option<(&'e str, Splat, &'e Node<'pr>)> {
    slots.iter().find_map(|(name, slot)| {
        let (key, Bound::One(node)) = env.get_key_value(name)? else {
            return None;
        };
        let kind = splat(node)?;
        (!slot.admits(kind)).then_some((key.as_str(), kind, node))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pattern::prepare;

    fn slots_of(template: &str) -> Vec<Slot> {
        let prepared = prepare::prepare(template).expect("template");
        let parsed = ruby_prism::parse(prepared.source.as_bytes());
        slots(&parsed.node(), &prepared)
            .into_iter()
            .filter(|(n, _)| n == "A")
            .map(|(_, s)| s)
            .collect()
    }

    /// Only an argument of a call (`super`, `yield` and `[]` included) or an
    /// array element is a slot a splat spreads into.
    #[test]
    fn each_occurrence_lands_in_its_slot() {
        let (arg, last, el, other) = (
            Slot::Argument { last: false },
            Slot::Argument { last: true },
            Slot::Element,
            Slot::Other,
        );
        let cases: &[(&str, &[Slot])] = &[
            ("g($A)", &[last]),
            ("g($A, 1)", &[arg]),
            ("g(h($A))", &[last]),
            ("super($A)", &[last]),
            ("def m = yield($A)", &[last]),
            ("x[$A]", &[last]),
            ("[$A, 1]", &[el]),
            ("$A", &[other]),
            ("$A + 1", &[other]),
            ("$A.foo", &[other]),
            ("x = $A", &[other]),
            ("{k: $A}", &[other]),
            ("g(k: $A)", &[other]),
            ("c ? $A : nil", &[other]),
            ("\"#{$A}\"", &[other]),
            ("return $A", &[other]),
            ("g $A", &[last]),
            ("x == $A", &[other]),
            ("x.b = $A", &[other]),
            ("x[$A] = 1", &[arg]),
            ("x[1] = $A", &[other]),
            ("g($A) + $A", &[last, other]),
            ("g(*$A)", &[]),
        ];
        for (template, want) in cases {
            assert_eq!(slots_of(template), *want, "{template}");
        }
    }
}
