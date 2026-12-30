//! What text elsewhere decides of each node, so that two readings of a document tell which blocks
//! an edit of one place may have changed at another.

use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::ops::Range;

use rstx::{NodeId, NodeKind};

use crate::Reader;

/// Where a node stands, `start` to `end`, and what was made of it there.
pub type Mark = (usize, usize, u64);

/// How far what is written in one place of a document reaches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reach {
    /// The nodes in reading order, each with all that is not its own text: what it was read as, how
    /// deep it stands, its ids, where it leads, its number. One that holds blocks stands at its
    /// first byte alone. Then the text of each file an `include` reads, at the directive.
    pub nodes: Vec<Mark>,
    /// The definitions whose text is drawn at the references to them.
    pub carried: Vec<Range<usize>>,
}

/// Whether a node of `kind` is written within one block.
fn within_a_block(kind: NodeKind) -> bool {
    matches!(
        kind,
        NodeKind::Emphasis
            | NodeKind::Strong
            | NodeKind::Literal
            | NodeKind::Reference
            | NodeKind::FootnoteReference
            | NodeKind::CitationReference
            | NodeKind::SubstitutionReference
            | NodeKind::TitleReference
            | NodeKind::Abbreviation
            | NodeKind::Acronym
            | NodeKind::Superscript
            | NodeKind::Subscript
            | NodeKind::Math
            | NodeKind::Image
            | NodeKind::Inline
            | NodeKind::Problematic
            | NodeKind::Target
            | NodeKind::Comment
            | NodeKind::SystemMessage
    )
}

impl Reader<'_, '_> {
    pub(crate) fn reach(&self) -> Reach {
        let mut reach = Reach::default();
        let mut depth = 0_usize;
        let mut at = Some(self.tree.root());
        while let Some(id) = at {
            let node = self.tree.get(id);
            let inside = if self.is_messages(id) {
                None
            } else {
                self.mark(id, depth, &mut reach);
                node.and_then(rstx::Node::first_child)
            };
            at = inside;
            depth += usize::from(inside.is_some());
            let mut from = id;
            while at.is_none() {
                let Some(node) = self.tree.get(from) else { break };
                at = node.next_sibling();
                if at.is_none() {
                    let Some(parent) = node.parent() else { break };
                    from = parent;
                    depth -= 1;
                }
            }
        }
        for (at, text) in self.laid.files() {
            let mut what = DefaultHasher::new();
            text.hash(&mut what);
            reach.nodes.push((at.start, at.end, what.finish()));
        }
        reach
    }

    fn mark(&self, id: NodeId, depth: usize, reach: &mut Reach) {
        let kind = self.kind(id);
        let parent = self.tree.get(id).and_then(rstx::Node::parent).map_or(NodeKind::Generic, |parent| self.kind(parent));
        let numbered = matches!(parent, NodeKind::Label | NodeKind::FootnoteReference | NodeKind::CitationReference);
        // A table's own parts are made of nothing but its text.
        let Some(span) = self.span(id) else { return };
        if kind == NodeKind::Text && !numbered || matches!(kind, NodeKind::Document | NodeKind::Tgroup | NodeKind::Colspec | NodeKind::Thead | NodeKind::Tbody | NodeKind::Row | NodeKind::Entry) {
            return;
        }
        let mut what = DefaultHasher::new();
        kind.hash(&mut what);
        depth.hash(&mut what);
        #[expect(clippy::wildcard_enum_match_arm, reason = "every other kind is read by its ids alone")]
        match kind {
            NodeKind::Text => self.tree.get(id).and_then(rstx::Node::text).hash(&mut what),
            // Shown as they are written.
            NodeKind::Problematic | NodeKind::SystemMessage => {}
            NodeKind::Reference => {
                self.word(id, "refuri").hash(&mut what);
                self.word(id, "refid").hash(&mut what);
                // `ref` and `doc` show the title of what they name.
                if self.slice(span.clone()).starts_with(':') {
                    self.text_of(id).hash(&mut what);
                }
            }
            _ => {
                self.list(id, "ids").hash(&mut what);
                if kind == NodeKind::FootnoteReference {
                    self.word(id, "refid").hash(&mut what);
                } else if kind == NodeKind::LiteralBlock {
                    self.word(id, "language").hash(&mut what);
                }
            }
        }
        if matches!(kind, NodeKind::SubstitutionDefinition | NodeKind::Footnote) {
            reach.carried.extend(self.extent(id).map(|at| self.laid.own(&at)));
        }
        let own = self.laid.own(&span);
        reach.nodes.push((own.start, if within_a_block(kind) { own.end } else { own.start }, what.finish()));
    }
}
