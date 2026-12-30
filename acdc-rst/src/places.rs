//! Where each block is written, and which of those bytes are its own markup. Nothing else decides
//! where a block's markup ends and its content begins.

use std::collections::{BTreeSet, HashMap};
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

/// The place of each node, by its number in the tree.
#[derive(Default)]
pub(crate) struct Places(Vec<Option<Place>>);

impl Places {
    fn index(id: NodeId) -> usize {
        usize::try_from(id.as_u32()).unwrap_or(usize::MAX)
    }

    pub(crate) fn get(&self, id: NodeId) -> Option<&Place> {
        self.0.get(Self::index(id))?.as_ref()
    }

    fn get_mut(&mut self, id: NodeId) -> Option<&mut Place> {
        self.0.get_mut(Self::index(id))?.as_mut()
    }

    fn insert(&mut self, id: NodeId, place: Place) {
        if let Some(slot) = self.0.get_mut(Self::index(id)) {
            *slot = Some(place);
        }
    }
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

/// A cell, and where what it holds is written.
type Written = (NodeId, Option<Range<usize>>);

/// The name of the directive `line` opens.
pub(crate) fn directive_name(line: &str) -> Option<&str> {
    let (name, _) = line.strip_prefix("..")?.split_once("::")?;
    Some(name.trim())
}

impl Reader<'_, '_> {
    /// The places of the nodes in `order`, which has each node after its parent.
    pub(crate) fn places(&self, order: &[NodeId]) -> Places {
        let mut places = Places(Vec::new());
        places.0.resize_with(self.tree.len(), || None);
        for &id in order {
            let Some(at) = self.span(id) else { continue };
            if self.included(&at).is_some() {
                places.insert(id, Place { head: at.start..at.start, rest: at.end..at.end, all: at });
                continue;
            }
            let parent = self.tree.get(id).and_then(rstx::Node::parent).and_then(|parent| places.get(parent));
            let head = self.head(id, &at, parent.map_or(0, |parent: &Place| parent.head.end));
            // A message stands for the source it quotes.
            let span = Some(id).filter(|&id| self.kind(id) == NodeKind::SystemMessage).and_then(|id| self.span(self.quoted(id)?)).unwrap_or(at);
            let mut all = head.start.min(span.start)..span.end;
            if let Some(note) = parent.filter(|_| self.tree.children(id).next().is_some_and(|first| self.is_label(first))) {
                // rstx gives it the place of all of the note.
                all = note.head.start..self.tree.children(id).skip(1).filter_map(|child| Some(self.span(child)?.end)).max().unwrap_or(note.head.end);
            }
            places.insert(id, Place { all, head, rest: span.end..span.end });
        }
        for &id in order.iter().rev() {
            let kind = self.kind(id);
            let of = |child: NodeId| places.get(child).map_or_default(|place| place.all.clone());
            // A message that quotes nothing stands for no text of the block.
            let written = |&child: &NodeId| self.kind(child) != NodeKind::SystemMessage || self.quoted(child).is_some();
            let end = if ends_with_its_blocks(kind) { self.tree.children(id).filter(written).map(|child| of(child).end).max().unwrap_or_default() } else { 0 };
            let rest = if kind == NodeKind::BlockQuote {
                self.tree.children(id).find(|&child| self.kind(child) == NodeKind::Attribution).map(|by| self.line_start(of(by).start)..of(by).end)
            } else if variant(kind).is_some() {
                places.get(id).and_then(|place| self.options(place, &self.tree.children(id).map(of).collect::<Vec<_>>()))
            } else {
                None
            };
            if let Some(place) = places.get_mut(id) {
                place.all.end = match &rest {
                    // rstx goes on to the end of the quotes that follow.
                    Some(by) if kind == NodeKind::BlockQuote => by.end,
                    _ => place.all.end.max(end),
                };
                place.rest = rest.unwrap_or(place.all.end..place.all.end);
            }
        }
        for &table in order.iter().filter(|&&id| self.kind(id) == NodeKind::Table) {
            self.place_cells(table, &mut places);
        }
        places
    }

    /// The places of the notes `target-notes` makes, and of all they hold.
    pub(crate) fn made(&self, order: &[NodeId]) -> HashMap<NodeId, Range<usize>> {
        let is_made = |id: NodeId| self.kind(id) == NodeKind::Footnote && self.list(id, "names").iter().any(|name| name.starts_with("TARGET_NOTE: "));
        let mut made: HashMap<NodeId, Range<usize>> = HashMap::new();
        for &id in order {
            let Some(parent) = self.tree.get(id).and_then(rstx::Node::parent) else { continue };
            let at = if let Some(at) = made.get(&parent) {
                Some(at.clone())
            } else if is_made(id) {
                let before = self.tree.children(parent).take_while(|&child| child != id).filter(|&child| !is_made(child)).filter_map(|child| self.extent(child)).last();
                before.map(|before| before.end).or_else(|| Some(self.extent(parent)?.start)).and_then(|from| self.after_directive(from, "target-notes"))
            } else {
                None
            };
            made.extend(at.map(|at| (id, at)));
        }
        made
    }

    /// The empty place after the first directive `name` from `from` on and its options.
    fn after_directive(&self, from: usize, name: &str) -> Option<Range<usize>> {
        let mut lines = (self.line_of(from)..self.lines.len()).map(|index| self.line(index));
        let opens = |line: &Range<usize>| directive_name(self.slice(self.trimmed(line.start.max(from).min(line.end)..line.end))).is_some_and(|written| written.eq_ignore_ascii_case(name));
        let first = lines.find(opens)?;
        let end = lines.take_while(|line| !self.is_blank(line.clone())).last().map_or(first.end, |last| last.end);
        Some(end..end)
    }

    /// The places of the cells of `table`, to all of which rstx gives the table's own: what is
    /// written in one or, for an empty one, the empty range its text would start at.
    fn place_cells(&self, table: NodeId, places: &mut Places) {
        let Some(all) = self.span(table) else { return };
        let written = |entry: NodeId| {
            let blocks = self.tree.children(entry).filter_map(|child| places.get(child)).map(|place| place.all.clone());
            let inside = blocks.filter(|at| !at.is_empty() && all.start <= at.start && at.end <= all.end);
            inside.reduce(|a, b| a.start.min(b.start)..a.end.max(b.end)).map(|at| self.trimmed(at)).filter(|at| !at.is_empty())
        };
        let parts = self.tree.children(table).filter(|&child| self.kind(child) == NodeKind::Tgroup).flat_map(|group| self.tree.children(group));
        let rows = parts.filter(|&part| self.kind(part) != NodeKind::Colspec).flat_map(|part| self.tree.children(part));
        let rows: Vec<Vec<Written>> = rows.map(|row| self.tree.children(row).map(|entry| (entry, written(entry))).collect()).collect();
        let starts = if rows.iter().flatten().all(|(_, at)| at.is_some()) { Vec::new() } else { self.cell_starts(&all, &rows) };
        let mut starts = starts.into_iter();
        let mut last = all.start;
        for (entry, at) in rows.into_iter().flatten() {
            let start = starts.next().flatten().unwrap_or(last);
            let at = at.unwrap_or(start..start);
            last = at.end;
            places.insert(entry, Place { head: at.start..at.start, rest: at.end..at.end, all: at });
        }
    }

    /// Where the text of each cell of the table written in `all` would start, as far as its kind
    /// says.
    fn cell_starts(&self, all: &Range<usize>, rows: &[Vec<Written>]) -> Vec<Option<usize>> {
        let first = self.line(self.line_of(all.start));
        let starts = match self.slice(all.clone()).chars().next() {
            Some('+') => self.grid_starts(all),
            Some('=') => return self.simple_starts(all, rows),
            _ => match directive_name(self.slice(self.trimmed(all.start..first.end))) {
                Some(name) if name.eq_ignore_ascii_case("csv-table") => self.csv_starts(all, rows),
                _ => self.list_starts(all),
            },
        };
        if starts.len() == rows.iter().flatten().count() { starts.into_iter().map(Some).collect() } else { Vec::new() }
    }

    /// The cells of a grid table as docutils' `GridTableParser` finds them (`parse_table`,
    /// `scan_cell`): from the corner of one to those beside and below it.
    fn grid_starts(&self, all: &Range<usize>) -> Vec<usize> {
        let (first, edge) = (self.line_of(all.start), self.column(all.start));
        let wide = |c: char| std::iter::repeat_n(c, rstx::column_width(c.encode_utf8(&mut [0; 4])));
        let drawn = |line: usize| {
            let line: Vec<char> = self.slice(self.line(line)).chars().flat_map(wide).skip(edge).collect();
            let head = line.iter().all(|c| matches!(c, '+' | '='));
            if head { line.into_iter().map(|c| if c == '=' { '-' } else { c }).collect() } else { line }
        };
        let grid: Vec<Vec<char>> = (first..=self.line_of(all.end.saturating_sub(1))).map(drawn).collect();
        let at = |row: usize, column: usize| grid.get(row).and_then(|line| line.get(column)).copied().unwrap_or(' ');
        let across = |row, column| matches!(at(row, column), '+' | '-');
        let down = |row, column| matches!(at(row, column), '+' | '|');
        let (bottom, right) = (grid.len().saturating_sub(1), grid.first().map_or(0, Vec::len).saturating_sub(1));
        let cell = |top: usize, left: usize| {
            let closed = |bottom: usize, right: usize| at(bottom, left) == '+' && (left + 1..right).all(|column| across(bottom, column)) && (top + 1..bottom).all(|row| down(row, left));
            let mut ends = (left + 1..=right).take_while(|&column| across(top, column)).filter(|&column| at(top, column) == '+');
            ends.find_map(|end| (top + 1..=bottom).take_while(|&row| down(row, end)).find(|&row| at(row, end) == '+' && closed(row, end)).map(|row| (row, end)))
        };
        // Down to where each column is read.
        let mut read = vec![0; right];
        let mut corners = BTreeSet::from([(0, 0)]);
        let mut starts = Vec::new();
        while let Some((top, left)) = corners.pop_first() {
            if top == bottom || read.get(left).is_none_or(|&read| top < read) {
                continue;
            }
            let Some((below, beside)) = cell(top, left) else { continue };
            read.iter_mut().take(beside).skip(left).for_each(|read| *read = below);
            starts.push(self.at_column(self.line(first + top + 1), edge + left + 1));
            corners.extend([(top, beside), (below, left)]);
        }
        starts
    }

    /// A row of a simple table starts on the line of its first text, its columns under the border's.
    fn simple_starts(&self, all: &Range<usize>, rows: &[Vec<Written>]) -> Vec<Option<usize>> {
        let border = self.slice(all.start..self.line(self.line_of(all.start)).end);
        let columns: Vec<usize> = border.match_indices('=').map(|(at, _)| at).filter(|&at| !border[..at].ends_with('=')).collect();
        let left = self.column(all.start);
        let mut starts = Vec::new();
        for row in rows {
            let line = row.iter().filter_map(|(_, at)| at.as_ref()).map(|at| at.start).min().map(|at| self.line(self.line_of(at)));
            let mut index = 0;
            for &(entry, _) in row {
                starts.push(line.clone().zip(columns.get(index)).map(|(line, column)| self.at_column(line, left + column)));
                index += self.number(entry, "morecols").and_then(|more| usize::try_from(more).ok()).unwrap_or_default() + 1;
            }
        }
        starts
    }

    /// The ends of the inner markers of a list table: rows are marked in one column, their cells
    /// in the next, and all that a cell holds is indented further.
    fn list_starts(&self, all: &Range<usize>) -> Vec<usize> {
        let (mut outer, mut inner) = (None, None);
        let mut starts = Vec::new();
        for line in self.line_of(all.start) + 1..=self.line_of(all.end.saturating_sub(1)) {
            let mut at = self.trimmed(self.line(line));
            let marker = |at: &Range<usize>| self.slice(at.clone()).split(' ').next().filter(|word| matches!(*word, "*" | "+" | "-" | "•" | "‣" | "⁃")).map(str::len);
            let Some(len) = marker(&at) else { continue };
            if *outer.get_or_insert(self.column(at.start)) == self.column(at.start) {
                at = self.trimmed(at.start + len..at.end);
            }
            if let Some(len) = marker(&at)
                && *inner.get_or_insert(self.column(at.start)) == self.column(at.start)
            {
                starts.push(at.start + len);
            }
        }
        starts
    }

    /// The fields of a `csv-table`, one row a line: those of its `:header:` first, then its content.
    fn csv_starts(&self, all: &Range<usize>, rows: &[Vec<Written>]) -> Vec<usize> {
        let (first, last) = (self.line_of(all.start), self.line_of(all.end.saturating_sub(1)));
        let blank = |&line: &usize| self.is_blank(self.line(line));
        let Some(content) = (first..=last).find(blank).and_then(|gap| (gap..=last).find(|line| !blank(line))) else { return Vec::new() };
        let option = |name: &str| {
            let written = |line: usize| Some(self.trimmed(self.line(line))).filter(|at| self.slice(at.clone()).starts_with(name));
            (first..content).find_map(written).map(|at| self.trimmed(at.start + name.len()..at.end))
        };
        let delimiter = match option(":delim:").map_or(",", |at| self.slice(at)) {
            "tab" => "\t",
            "space" => " ",
            one if one.chars().count() == 1 => one,
            _ => return Vec::new(),
        };
        let indent = self.column(self.trimmed(self.line(content)).start);
        let row_at = |line: usize| {
            let written = self.trimmed(self.line(line));
            if line < content && !written.is_empty() && !self.slice(written.clone()).starts_with(':') {
                written.start
            } else {
                self.at_column(self.line(line.clamp(content, last)), indent)
            }
        };
        let mut starts = Vec::new();
        let mut at = option(":header:").map_or_else(|| row_at(content), |header| header.start);
        for row in rows {
            for (index, (_, written)) in row.iter().enumerate() {
                if index > 0 {
                    let rest = at..self.line(self.line_of(at)).end.max(at);
                    at = self.slice(rest.clone()).find(delimiter).map_or(rest.end, |found| at + found + delimiter.len());
                }
                starts.push(at);
                at = written.as_ref().map_or(at, |written| written.end.max(at));
            }
            at = row_at(self.line_of(at) + 1);
        }
        starts
    }

    /// The bytes of a line without its trailing blanks.
    fn line(&self, index: usize) -> Range<usize> {
        self.lines.get(index).map_or_default(|line| line.start..line.start + line.len)
    }

    /// What opens the block `id` at `span`. `inside` is where the content of the block that holds it
    /// begins.
    fn head(&self, id: NodeId, span: &Range<usize>, inside: usize) -> Range<usize> {
        let written = self.slice(span.clone());
        let to = |len: Option<usize>| span.start..span.start + len.unwrap_or_default();
        let kind = self.kind(id);
        #[expect(clippy::wildcard_enum_match_arm, reason = "no other kind has a body whose markup matters")]
        match kind {
            NodeKind::ListItem => to(Some(written.find(char::is_whitespace).unwrap_or(written.len()))),
            NodeKind::Footnote => to(written.find(']').map(|at| at + 1)),
            NodeKind::DefinitionListItem => self.tree.children(id).find(|&child| self.kind(child) == NodeKind::Term).and_then(|term| self.span(term)).unwrap_or_else(|| to(None)),
            // A `::` right under a paragraph is the paragraph's last line.
            NodeKind::LiteralBlock => self.above(span.start, inside, |line| line == "::").filter(|head| self.opens_a_block(head.start, inside)).unwrap_or_else(|| to(None)),
            NodeKind::BlockQuote => self.list(id, "classes").first().and_then(|class| self.directive_above(span.start, inside, class)).unwrap_or_else(|| to(None)),
            NodeKind::Table => self.directive_above(span.start, inside, "table").unwrap_or_else(|| to(None)),
            // Its name and the version, on which the label stands that nobody wrote.
            NodeKind::VersionModified => {
                let name = written.find("::").map_or(0, |at| at + 2);
                let version = written.get(name..).unwrap_or_default();
                let version = version.trim_start().split(char::is_whitespace).next().map(|word| name + version.len() - version.trim_start().len() + word.len());
                to(version)
            }
            // Its signatures and options.
            NodeKind::Desc => {
                let lines = written.split_inclusive('\n').take_while(|line| !line.trim().is_empty());
                self.trimmed(to(Some(lines.map(str::len).sum())))
            }
            _ if variant(kind).is_some() => to(written.find("::").map(|at| at + 2)),
            _ => to(None),
        }
    }

    /// Whether the line of `at` has a blank one above it, or is the first from `inside`.
    fn opens_a_block(&self, at: usize, inside: usize) -> bool {
        let above = self.line_of(at).checked_sub(1).map(|index| self.line(index));
        above.is_none_or(|line| self.is_blank(line.start.max(inside).min(line.end)..line.end))
    }

    /// The directive `name` whose content starts at `at`, when rstx leaves it out of the block.
    fn directive_above(&self, at: usize, inside: usize, name: &str) -> Option<Range<usize>> {
        let head = self.above(at, inside, |line| directive_name(line).is_some_and(|written| written.eq_ignore_ascii_case(name)));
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
