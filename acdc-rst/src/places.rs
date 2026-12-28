//! Where each block is written, and which of those bytes are its own markup. Nothing else decides
//! where a block's markup ends and its content begins.

use std::collections::HashMap;
use std::ops::Range;

use rstx::{NodeId, NodeKind};

use crate::Reader;
use crate::blocks::variant;

#[derive(Default)]
pub(crate) struct Place {
    /// All of the block.
    pub(crate) all: Range<usize>,
    /// What of it opens it: a list marker, a directive's name, a term.
    pub(crate) head: Range<usize>,
    /// Its other markup: a directive's options, the line that says who is quoted.
    pub(crate) rest: Range<usize>,
}

/// Whether rstx may end a node of `kind` before the last block it holds.
pub(crate) fn ends_with_its_blocks(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Section
            | NodeKind::BulletList
            | NodeKind::EnumeratedList
            | NodeKind::ListItem
            | NodeKind::DefinitionList
            | NodeKind::DefinitionListItem
            | NodeKind::Definition
            | NodeKind::FieldList
            | NodeKind::Field
            | NodeKind::FieldBody
            | NodeKind::OptionList
            | NodeKind::OptionListItem
            | NodeKind::Description
            | NodeKind::LineBlock
            | NodeKind::BlockQuote
            | NodeKind::Footnote
            | NodeKind::Citation
    ) || variant(kind).is_some()
}

impl Reader<'_, '_> {
    /// The places of the nodes in `order`, which has each node after its parent.
    pub(crate) fn places(&self, order: &[NodeId]) -> HashMap<NodeId, Place> {
        let mut places = HashMap::new();
        for &id in order {
            let parent = self.tree.get(id).and_then(rstx::Node::parent).and_then(|parent| places.get(&parent));
            let head = self.head(id, parent.map_or(0, |parent: &Place| parent.head.end));
            // A message stands for the source it quotes.
            let span = self.span(Some(id).filter(|&id| self.kind(id) == NodeKind::SystemMessage).and_then(|id| self.quoted(id)).unwrap_or(id));
            places.insert(id, Place { all: head.start.min(span.start)..span.end, head, rest: span.end..span.end });
        }
        for &id in order.iter().rev() {
            let kind = self.kind(id);
            let of = |child: NodeId| places.get(&child).map_or_default(|place| place.all.clone());
            let end = if ends_with_its_blocks(kind) { self.tree.children(id).map(|child| of(child).end).max().unwrap_or_default() } else { 0 };
            let rest = if kind == NodeKind::BlockQuote {
                self.tree.children(id).find(|&child| self.kind(child) == NodeKind::Attribution).map(|by| self.line_start(of(by).start)..of(by).end)
            } else if variant(kind).is_some() {
                places.get(&id).and_then(|place| self.options(place, &self.tree.children(id).map(of).collect::<Vec<_>>()))
            } else {
                None
            };
            if let Some(place) = places.get_mut(&id) {
                place.all.end = match &rest {
                    // rstx goes on to the end of the quotes that follow.
                    Some(by) if kind == NodeKind::BlockQuote => by.end,
                    _ => place.all.end.max(end),
                };
                place.rest = rest.unwrap_or(place.all.end..place.all.end);
            }
        }
        places
    }

    /// What opens the block `id`. `inside` is where the content of the block that holds it begins.
    fn head(&self, id: NodeId, inside: usize) -> Range<usize> {
        let span = self.span(id);
        let written = self.slice(span.clone());
        let to = |len: Option<usize>| span.start..span.start + len.unwrap_or_default();
        let kind = self.kind(id);
        #[expect(clippy::wildcard_enum_match_arm, reason = "no other kind has a body whose markup matters")]
        match kind {
            NodeKind::ListItem => to(Some(written.find(char::is_whitespace).unwrap_or(written.len()))),
            NodeKind::Footnote => to(written.find(']').map(|at| at + 1)),
            NodeKind::DefinitionListItem => self.tree.children(id).find(|&child| self.kind(child) == NodeKind::Term).map_or_else(|| to(None), |term| self.span(term)),
            NodeKind::LiteralBlock => self.above(span.start, inside, |line| line == "::").unwrap_or_else(|| to(None)),
            NodeKind::BlockQuote => self.list(id, "classes").first().and_then(|class| self.directive_above(span.start, inside, class)).unwrap_or_else(|| to(None)),
            NodeKind::Table => self.directive_above(span.start, inside, "table").unwrap_or_else(|| to(None)),
            _ if variant(kind).is_some() => to(written.find("::").map(|at| at + 2)),
            _ => to(None),
        }
    }

    /// The directive `name` whose content starts at `at`, when rstx leaves it out of the block.
    fn directive_above(&self, at: usize, inside: usize, name: &str) -> Option<Range<usize>> {
        let head = self.above(at, inside, |line| {
            let rest = line.strip_prefix("..").map(str::trim_start);
            rest.and_then(|rest| rest.split_once("::")).is_some_and(|(written, _)| written.trim_end().eq_ignore_ascii_case(name))
        });
        head.filter(|head| self.column(head.start) < self.column(at))
    }

    /// From the line `opens` knows to `at`: the nearest one above `at`, with only blank lines
    /// below the lines that go with it.
    fn above(&self, at: usize, inside: usize, opens: impl Fn(&str) -> bool) -> Option<Range<usize>> {
        let mut seen = false;
        for line in self.lines.get(..self.line_of(at))?.iter().rev() {
            let end = line.start + line.len;
            if end < inside {
                return None;
            }
            // What is before `inside` opens the block around.
            let line = self.trimmed(line.start.max(inside)..end);
            if line.is_empty() {
                if seen {
                    return None;
                }
                continue;
            }
            seen = true;
            if opens(self.slice(line.clone())) {
                return Some(line.start..at);
            }
        }
        None
    }

    /// The options of a directive: the field lines before its first blank line that are no content.
    fn options(&self, place: &Place, content: &[Range<usize>]) -> Option<Range<usize>> {
        let mut start = place.head.end;
        let mut options: Option<Range<usize>> = None;
        for (index, line) in self.slice(place.head.end..place.all.end).split_inclusive('\n').enumerate() {
            let written = self.trimmed(start..start + line.len());
            start += line.len();
            if written.is_empty() {
                if index > 0 {
                    break;
                }
                continue;
            }
            if let Some(options) = &mut options {
                options.end = written.end;
            } else if self.slice(written.clone()).starts_with(':') && !content.iter().any(|block| block.contains(&written.start)) {
                options = Some(written);
            }
        }
        options
    }
}
