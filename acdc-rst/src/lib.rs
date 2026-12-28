//! reStructuredText read into acdc's document tree.

mod blocks;
mod inlines;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use acdc_parser::{Anchor, Location, ParseResult, Position, TreeText};
use rstx::{AttrValue, NodeId, NodeKind};

/// Text this crate does not read.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The input itself is refused.
    #[error(transparent)]
    Input(#[from] rstx::InputError),
    /// acdc's tree refuses an attribute.
    #[error(transparent)]
    Attribute(#[from] acdc_parser::ReservedAttribute),
}

/// Read reStructuredText as acdc's document, placed as the text of `file`.
///
/// Markup this crate does not draw is shown as it is written.
///
/// # Errors
///
/// Input rstx refuses.
pub fn parse(source: &str, file: Option<&Path>) -> Result<ParseResult, Error> {
    let mut options = rstx::ParseOptions::default();
    options.dialect = rstx::Dialect::Docutils;
    options.file_insertion_enabled = false;
    options.raw_enabled = false;
    options.strip_bom = true;
    // A document with one long line is still a document.
    options.line_length_limit = usize::MAX;
    // Blocks are read recursively, on wasm's small stack; deeper ones show their source.
    options.limits.max_nesting_depth = 32;
    // A field list at the start stays where it is written.
    options.docinfo_xform = false;
    let tree = rstx::parse(source, &options)?;
    ParseResult::from_tree(source, file, |source, text| Reader::new(source, text, &tree).document())
}

/// A line of the source, as acdc counts it.
struct Line {
    start: usize,
    /// Where the line starts in the text acdc's offsets count: each line without its trailing
    /// blanks and `\r` (`SourcePositions::input_byte`).
    read: usize,
    /// Its bytes without those.
    len: usize,
}

struct Reader<'a, 'd> {
    source: &'a str,
    text: TreeText<'a>,
    tree: &'d rstx::Document,
    lines: Vec<Line>,
    /// The bytes each block and all it holds are written in.
    extents: HashMap<NodeId, Range<usize>>,
    substitutions: Vec<Range<usize>>,
    /// The footnotes acdc's own model holds, by id.
    notes: HashMap<&'d str, (u32, NodeId)>,
    /// Those a reference drawn so far carries the text of.
    referred: RefCell<HashSet<u32>>,
    /// A table cell holds something the page would not show.
    lost: Cell<bool>,
}

impl<'a, 'd> Reader<'a, 'd> {
    fn new(source: &'a str, text: TreeText<'a>, tree: &'d rstx::Document) -> Self {
        let mut lines = Vec::new();
        let (mut start, mut read) = (0, 0);
        for line in source.split_inclusive('\n') {
            let len = line.trim_end_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r', '\0']).len();
            lines.push(Line { start, read, len });
            start += line.len();
            read += len + 1;
        }
        lines.push(Line { start, read, len: 0 });
        let mut reader = Self {
            source,
            text,
            tree,
            lines,
            extents: HashMap::new(),
            substitutions: Vec::new(),
            notes: HashMap::new(),
            referred: RefCell::default(),
            lost: Cell::default(),
        };
        reader.survey();
        reader
    }

    /// Read what is asked of the whole tree: extents, substitutions, footnotes.
    fn survey(&mut self) {
        let mut order = vec![self.tree.root()];
        let mut next = 0;
        while let Some(&id) = order.get(next) {
            order.extend(self.tree.children(id));
            next += 1;
        }
        let mut numbers = HashSet::new();
        for &id in &order {
            let kind = self.kind(id);
            if kind == NodeKind::SubstitutionDefinition {
                self.substitutions.push(self.span(id));
            } else if kind == NodeKind::Footnote
                && let Some(number) = self.model_number(id).filter(|&number| numbers.insert(number))
            {
                self.notes.extend(self.list(id, "ids").iter().map(|name| (name.as_str(), (number, id))));
            }
        }
        for &id in order.iter().rev() {
            let own = self.span(id);
            let kind = self.kind(id);
            let extent = if kind == NodeKind::SystemMessage {
                // The place of the source it quotes: its own starts at the line's edge.
                self.quoted(id).map_or(own, |quoted| self.span(quoted))
            } else if blocks::holds_blocks(kind) {
                let held = self.tree.children(id).filter(|&child| self.kind(child) != NodeKind::SystemMessage || self.quoted(child).is_some());
                held.fold(own, |all, child| {
                    let one = self.extent(child);
                    all.start.min(one.start)..all.end.max(one.end)
                })
            } else {
                own
            };
            self.extents.insert(id, extent);
        }
    }

    /// The number of a footnote acdc's model holds: a numbered one whose body is one paragraph.
    fn model_number(&self, id: NodeId) -> Option<u32> {
        match self.kids(id).as_slice() {
            &[label, body] if self.kind(label) == NodeKind::Label && self.kind(body) == NodeKind::Paragraph => self.text_of(label).parse().ok().filter(|&number| number > 0),
            _ => None,
        }
    }

    /// The source a system message quotes.
    fn quoted(&self, id: NodeId) -> Option<NodeId> {
        self.tree.children(id).find(|&child| self.kind(child) == NodeKind::LiteralBlock)
    }

    fn kids(&self, id: NodeId) -> Vec<NodeId> {
        self.tree.children(id).collect()
    }

    fn kind(&self, id: NodeId) -> NodeKind {
        self.tree.get(id).map_or(NodeKind::Generic, rstx::Node::kind)
    }

    fn span(&self, id: NodeId) -> Range<usize> {
        let span = self.tree.get(id).map_or_default(rstx::Node::span);
        if self.source.get(span.start..span.end).is_some() { span.start..span.end } else { 0..0 }
    }

    fn extent(&self, id: NodeId) -> Range<usize> {
        self.extents.get(&id).cloned().unwrap_or_else(|| self.span(id))
    }

    fn slice(&self, at: Range<usize>) -> &'a str {
        self.source.get(at).unwrap_or_default()
    }

    /// `at` without the blanks around it.
    fn trimmed(&self, at: Range<usize>) -> Range<usize> {
        let text = self.slice(at.clone());
        let start = at.start + text.len() - text.trim_start().len();
        start..start + text.trim().len()
    }

    fn list(&self, id: NodeId, name: &str) -> &'d [String] {
        match self.tree.get(id).and_then(|node| node.attr(name)) {
            Some(AttrValue::List(all)) => all,
            _ => &[],
        }
    }

    fn word(&self, id: NodeId, name: &str) -> Option<&'d str> {
        match self.tree.get(id).and_then(|node| node.attr(name)) {
            Some(AttrValue::Str(word)) => Some(word),
            _ => None,
        }
    }

    fn number(&self, id: NodeId, name: &str) -> Option<i64> {
        match self.tree.get(id).and_then(|node| node.attr(name)) {
            Some(AttrValue::Int(number)) => Some(*number),
            _ => None,
        }
    }

    fn text_of(&self, id: NodeId) -> String {
        let own = self.tree.get(id).and_then(rstx::Node::text);
        own.map_or_else(|| self.tree.children(id).map(|child| self.text_of(child)).collect(), str::to_owned)
    }

    /// Where a reference leads: an address, or `#` and an id of this document.
    fn target(&self, id: NodeId) -> Option<&'a str> {
        let id_here = || self.word(id, "refid").map(|to| format!("#{to}"));
        let to = self.word(id, "refuri").map(str::to_owned).or_else(id_here)?;
        Some(self.text.keep(&to))
    }

    fn anchor(&self, name: &str, at: Range<usize>) -> Anchor<'a> {
        Anchor::new(self.text.keep(name), self.at(at))
    }

    fn line_of(&self, byte: usize) -> usize {
        self.lines.partition_point(|line| line.start <= byte).saturating_sub(1)
    }

    fn line_start(&self, byte: usize) -> usize {
        self.lines.get(self.line_of(byte)).map_or(0, |line| line.start)
    }

    /// `byte` as acdc counts it: a byte of the text it reads, its line and its column.
    fn place(&self, byte: usize) -> (usize, Position) {
        let index = self.line_of(byte);
        let Some(line) = self.lines.get(index) else { return (0, Position::from_line_col(1, 1)) };
        let within = byte.saturating_sub(line.start).min(line.len);
        let before = self.slice(line.start..line.start + within);
        // The first line starts after a byte order mark.
        let before = if index == 0 { before.trim_start_matches('\u{feff}') } else { before };
        (line.read + within, Position::from_line_col(index + 1, before.chars().count() + 1))
    }

    /// The bytes `at` as acdc's location, whose end is the start of the last character.
    fn at(&self, at: Range<usize>) -> Location {
        let last = self.slice(at.clone()).char_indices().next_back().map_or(at.start, |(i, _)| at.start + i);
        let mut location = Location::default();
        (location.absolute_start, location.start) = self.place(at.start);
        (location.absolute_end, location.end) = self.place(last);
        location
    }
}
