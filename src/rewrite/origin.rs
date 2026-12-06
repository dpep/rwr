//! Offsets in the text a run has rewritten, mapped back to the file it read.

use super::Edit;

/// Maps offsets in the text a run has rewritten back to the file it read, so
/// every rule scopes, accepts and reports in the file's own coordinates.
#[derive(Debug, Default)]
pub(crate) struct Origin {
    /// Each rewriting rule's edits, in the coordinates of the text it saw.
    layers: Vec<Vec<Edit>>,
}

impl Origin {
    /// Record one rule's edits (disjoint, sorted), applied to the text the
    /// previous layers produced.
    pub(crate) fn push(&mut self, edits: Vec<Edit>) {
        self.layers.push(edits);
    }

    /// Where `offset` was in the file. Text an earlier rule wrote has no
    /// position of its own, so it maps to the span it replaced: its start, or
    /// for an exclusive `end`, its end.
    pub(crate) fn map(&self, offset: usize, end: bool) -> usize {
        self.layers
            .iter()
            .rev()
            .fold(offset, |offset, edits| unshift(edits, offset, end))
    }
}

/// [`Origin::map`] through one rule's edits.
fn unshift(edits: &[Edit], offset: usize, end: bool) -> usize {
    let mut delta: isize = 0;
    for e in edits {
        let start = e.start.saturating_add_signed(delta);
        let stop = start + e.text.len();
        if offset < start || (end && offset == start) {
            break;
        }
        if offset < stop || (end && offset == stop) {
            return if end { e.end } else { e.start };
        }
        delta += e.text.len() as isize - (e.end - e.start) as isize;
    }
    offset.saturating_add_signed(-delta)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Offsets map back through every rule's edits; text a rule wrote maps to
    /// the span it replaced, and a deletion's place to where it was.
    #[test]
    fn maps_through_each_rules_edits() {
        let edit = |start, end, text: &str| Edit {
            start,
            end,
            text: text.to_string(),
        };
        // "f(\n 1\n)\nx" -> "g(1)\nx" -> "g(1)\nyy"
        let mut origin = Origin::default();
        origin.push(vec![edit(0, 7, "g(1)")]);
        origin.push(vec![edit(5, 6, "yy")]);
        assert_eq!(origin.map(5, false), 8, "after the first edit");
        assert_eq!(origin.map(7, true), 9, "the end of the second");
        assert_eq!(origin.map(2, false), 0, "inside written text: its start");
        assert_eq!(origin.map(2, true), 7, "inside written text: its end");
        assert_eq!(origin.map(0, true), 0);

        // "a\nb\nc\n" with "b\n" deleted -> "a\nc\n"
        let mut origin = Origin::default();
        origin.push(vec![edit(2, 4, "")]);
        assert_eq!(origin.map(2, false), 4, "the line after the deletion");
        assert_eq!(origin.map(1, false), 1, "before it");
    }
}
