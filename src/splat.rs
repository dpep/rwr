//! Where a capture bound to a splat may be written, in both languages (DNEXT).
//!
//! A plain `$A` binds a splat (`*xs`, and in Ruby `**h` or a bare `k: 1`) as
//! one node, so a rename keeps its recall. A splat is not a value: written
//! anywhere it does not spread, it reads with another meaning or not at all.
//! Each engine says which slot every template occurrence lands in; this decides.

/// What kind of splat a capture holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Splat {
    /// `*xs`: spreads into an argument list or a list's elements.
    Positional,
    /// Ruby's `**h` or bare `k: 1`: keyword arguments, which only a call's
    /// last argument can be. As a list element it would be a hash.
    Keyword,
}

/// Where a template writes one occurrence of a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Slot {
    /// An argument of a call, as written; `last` when nothing follows it.
    Argument { last: bool },
    /// An element of a list, tuple or set literal (Ruby: an array).
    Element,
    /// Anywhere else: an operand, a receiver, a value, the template's root.
    Other,
}

impl Slot {
    pub(crate) fn admits(self, splat: Splat) -> bool {
        match (self, splat) {
            (Slot::Argument { .. } | Slot::Element, Splat::Positional) => true,
            (Slot::Argument { last }, Splat::Keyword) => last,
            (Slot::Element | Slot::Other, Splat::Keyword) | (Slot::Other, Splat::Positional) => {
                false
            }
        }
    }
}

/// Why a capture holding `text` cannot be written where the template puts it.
pub(crate) fn refusal(capture: &str, text: &str, splat: Splat) -> String {
    match splat {
        Splat::Positional => format!(
            "${capture} captured the splat `{text}`, and the template writes ${capture} where a \
             splat would mean something else -- a splat may be written only as a call argument \
             or a list element; write ${capture} only there, or rewrite this site by hand"
        ),
        Splat::Keyword => format!(
            "${capture} captured the keyword arguments `{text}`, and the template writes \
             ${capture} where they would mean something else -- keyword arguments may be \
             written only as a call's last argument; write ${capture} only there, or rewrite \
             this site by hand"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyword_splats_land_only_last_in_a_call() {
        let cases = [
            (Slot::Argument { last: false }, Splat::Positional, true),
            (Slot::Argument { last: true }, Splat::Positional, true),
            (Slot::Element, Splat::Positional, true),
            (Slot::Other, Splat::Positional, false),
            (Slot::Argument { last: true }, Splat::Keyword, true),
            (Slot::Argument { last: false }, Splat::Keyword, false),
            (Slot::Element, Splat::Keyword, false),
            (Slot::Other, Splat::Keyword, false),
        ];
        for (slot, splat, want) in cases {
            assert_eq!(slot.admits(splat), want, "{slot:?} {splat:?}");
        }
    }
}
