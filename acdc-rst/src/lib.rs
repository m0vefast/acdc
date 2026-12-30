//! reStructuredText read into acdc's document tree.

mod blocks;
mod includes;
mod inlines;
mod laid;
mod places;
mod reach;
mod tabs;

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::Path;

use acdc_parser::{Anchor, Location, ParseResult, Position, TreeText};
use rstx::{AttrValue, NodeId, NodeKind};

pub use crate::includes::{NotRead, ReadFile};
use crate::includes::{Files, Include, Refused};
use crate::laid::{Directive, Laid};
use crate::places::Places;
pub use crate::reach::{Mark, Reach};
use crate::tabs::{STOP, Tabs};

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
    /// It reads on once the file is read.
    #[error(transparent)]
    NotRead(#[from] NotRead),
}

/// Read reStructuredText as acdc's document, placed as the text of `file`.
///
/// Markup this crate does not draw is shown as it is written.
///
/// # Errors
///
/// Input rstx refuses.
pub fn parse(source: &str, file: Option<&Path>) -> Result<ParseResult, Error> {
    parse_with_reach(source, file, None).map(|(parsed, _)| parsed)
}

/// [`parse`] with the files `read` gives `include`, which without it shows its source; and how far
/// each place of `source` reaches.
///
/// # Errors
///
/// Those of [`parse`], and [`NotRead`] once `read` was asked for every file that could be told.
pub fn parse_with_reach(source: &str, file: Option<&Path>, read: Option<ReadFile<'_>>) -> Result<(ParseResult, Reach), Error> {
    let (expanded, tabs) = Tabs::expand(source, STOP);
    let tree = tree(&expanded, file, read)?;
    let laid = Laid::new(source, tabs, &tree);
    let (mut reach, mut includes) = (Reach::default(), Vec::new());
    let parsed = ParseResult::from_tree(source, file, |_, text| {
        let reader = Reader::new(source, text, &tree, &laid, read.is_some());
        reach = reader.reach();
        includes = reader.include_directives();
        reader.document()
    })?;
    Ok((parsed.with_include_directives(includes), reach))
}

fn tree(source: &str, file: Option<&Path>, read: Option<ReadFile<'_>>) -> Result<rstx::Document, Error> {
    let mut options = options();
    let files = read.map(|read| Files { read, waits: Cell::new(false) });
    let mut host = rstx::Host::default();
    if let Some(files) = &files {
        options.file_insertion_enabled = true;
        host.files = Some(files);
    }
    if let Some(file) = file {
        options.source_name = file.to_string_lossy().into_owned();
    }
    let tree = rstx::parse_with(source, &options, &host)?;
    if files.as_ref().is_some_and(|files| files.waits.get()) {
        return Err(NotRead.into());
    }
    Ok(tree)
}

/// How every document is read. Nothing in a file says whether it is Sphinx's, so all are read with
/// Sphinx's markup, which holds docutils' own; no `conf.py` is looked at.
fn options() -> rstx::ParseOptions {
    let mut options = rstx::ParseOptions::default();
    options.dialect = rstx::Dialect::SphinxSubset;
    // The messages tell what is not drawn.
    options.keep_warnings = true;
    options.file_insertion_enabled = false;
    options.raw_enabled = false;
    options.strip_bom = true;
    // A document with one long line is still a document.
    options.line_length_limit = usize::MAX;
    // Blocks are read recursively, on wasm's small stack; deeper ones show their source.
    options.limits.max_nesting_depth = 32;
    // A field list at the start stays where it is written.
    options.docinfo_xform = false;
    options
}

/// A line of the source, as acdc counts it.
struct Line {
    start: usize,
    /// Where the line starts in the text acdc's offsets count: each line without its trailing
    /// blanks and `\r` (`SourcePositions::input_byte`).
    read: usize,
    /// Its bytes without those.
    len: usize,
    /// Each of them is a character.
    ascii: bool,
}

struct Lines {
    all: Vec<Line>,
    /// The line last asked for: the next one asked for is most often the same or the one after.
    last: Cell<usize>,
}

impl Lines {
    fn new(text: &str) -> Self {
        let mut all = Vec::new();
        let (mut start, mut read) = (0, 0);
        for line in text.split_inclusive('\n') {
            let kept = line.trim_end_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r', '\0']);
            let len = kept.len();
            all.push(Line { start, read, len, ascii: kept.is_ascii() });
            start += line.len();
            read += len + 1;
        }
        if text.is_empty() || text.ends_with('\n') {
            all.push(Line { start, read, len: 0, ascii: true });
        }
        Self { all, last: Cell::default() }
    }

    fn get(&self, index: usize) -> Option<&Line> {
        self.all.get(index)
    }

    /// The line `byte` is on.
    fn of(&self, byte: usize) -> usize {
        let last = self.last.get();
        let holds = |&index: &usize| self.get(index).is_some_and(|line| line.start <= byte) && self.get(index + 1).is_none_or(|next| byte < next.start);
        let index = [last, last + 1].into_iter().find(holds).unwrap_or_else(|| self.all.partition_point(|line| line.start <= byte).saturating_sub(1));
        self.last.set(index);
        index
    }

    /// Where that line starts.
    fn start(&self, byte: usize) -> usize {
        self.get(self.of(byte)).map_or(0, |line| line.start)
    }

    /// `byte` of `text`, whose lines these are, as acdc counts it: a byte of the text it reads, its
    /// line and its column.
    fn place(&self, text: &str, byte: usize) -> (usize, Position) {
        let index = self.of(byte);
        let Some(line) = self.get(index) else { return (0, Position::from_line_col(1, 1)) };
        let within = byte.saturating_sub(line.start).min(line.len);
        if line.ascii {
            return (line.read + within, Position::from_line_col(index + 1, within + 1));
        }
        let before = text.get(line.start..line.start + within).unwrap_or_default();
        // The first line starts after a byte order mark.
        let before = if index == 0 { before.trim_start_matches('\u{feff}') } else { before };
        (line.read + within, Position::from_line_col(index + 1, before.chars().count() + 1))
    }
}

/// Where the last character of `at` starts; `at`'s own start when it holds none.
fn last_character(text: &str, at: &Range<usize>) -> usize {
    text.get(at.clone()).unwrap_or_default().char_indices().next_back().map_or(at.start, |(i, _)| at.start + i)
}

/// Every place it works with is one of `source`; [`Reader::at`] tells acdc's, of `own`.
struct Reader<'a, 'd> {
    /// The text with the files it includes laid out in it.
    source: &'d str,
    laid: &'d Laid<'d>,
    lines: Lines,
    /// The document's own text, and its lines where it is not all of `source`.
    own: &'d str,
    own_lines: Option<Lines>,
    text: TreeText<'a>,
    tree: &'d rstx::Document,
    /// By [`Laid::include`].
    includes: Vec<Include>,
    refused: Vec<Refused>,
    places: Places,
    /// Where the notes `target-notes` makes stand, and all they hold: after the directive. rstx
    /// gives them the place of the link each is about.
    made: HashMap<NodeId, Range<usize>>,
    substitutions: Vec<Range<usize>>,
    /// The footnotes acdc's own model holds, by id.
    notes: HashMap<&'d str, (u32, NodeId)>,
    /// Those a reference drawn so far carries the text of, with where that reference stands, in
    /// the order drawn.
    referred: RefCell<Vec<(u32, Option<Range<usize>>)>>,
    /// A table cell holds something the page would not show.
    lost: Cell<bool>,
}

impl<'a, 'd> Reader<'a, 'd> {
    /// `laid`: of the text `own`, read as `tree`. `includes`: whether files were read.
    fn new(own: &'d str, text: TreeText<'a>, tree: &'d rstx::Document, laid: &'d Laid<'d>, includes: bool) -> Self {
        let mut reader = Self {
            source: &laid.text,
            laid,
            lines: Lines::new(&laid.text),
            own,
            own_lines: (!laid.includes.is_empty()).then(|| Lines::new(own)),
            text,
            tree,
            includes: Vec::new(),
            refused: Vec::new(),
            places: Places::default(),
            made: HashMap::new(),
            substitutions: Vec::new(),
            notes: HashMap::new(),
            referred: RefCell::default(),
            lost: Cell::default(),
        };
        reader.survey(includes);
        reader
    }

    /// Read what is asked of the whole tree: includes, places, substitutions, footnotes.
    fn survey(&mut self, includes: bool) {
        let mut order = vec![self.tree.root()];
        let mut next = 0;
        while let Some(&id) = order.get(next) {
            order.extend(self.tree.children(id));
            next += 1;
        }
        self.includes = self.laid.includes.iter().map(|at| self.include_at(at)).collect();
        if includes {
            self.refused = self.find_refused(&order);
        }
        self.places = self.places(&order);
        self.made = self.made(&order);
        if !self.made.is_empty() {
            self.places = self.places(&order);
        }
        let mut numbers = HashSet::new();
        for &id in &order {
            let kind = self.kind(id);
            if kind == NodeKind::SubstitutionDefinition {
                self.substitutions.extend(self.span(id));
            } else if kind == NodeKind::Footnote
                && let Some(number) = self.model_number(id).filter(|&number| numbers.insert(number))
            {
                self.notes.extend(self.list(id, "ids").iter().map(|name| (name.as_str(), (number, id))));
            }
        }
        // Without those nothing refers to, which `document` would draw the whole page to find.
        let mut referring: Vec<NodeId> = order.iter().copied().filter(|&id| self.kind(id) == NodeKind::FootnoteReference).collect();
        referring.sort_by_key(|&id| self.span(id).map(|at| at.start));
        loop {
            let bodies: HashSet<NodeId> = self.notes.values().map(|&(_, id)| id).collect();
            let in_a_note = |id: NodeId| std::iter::successors(Some(id), |&id| self.tree.get(id)?.parent()).any(|id| bodies.contains(&id));
            let referred: Vec<u32> = referring.iter().filter(|&&id| !in_a_note(id)).filter_map(|&id| Some(self.notes.get(self.word(id, "refid")?)?.0)).collect();
            if !self.keep_notes_in_turn(referred) {
                break;
            }
        }
    }

    /// Keep of the model's footnotes those the page numbers as their labels do: it counts them in
    /// the order they are first referred to, `referred`, from 1. Whether any went, which is drawn
    /// where it is written then, its label with it.
    fn keep_notes_in_turn(&mut self, referred: impl IntoIterator<Item = u32>) -> bool {
        let held = self.notes.len();
        let mut met = HashSet::new();
        let last = referred.into_iter().filter(|&number| met.insert(number)).fold(0, |last, number| if number == last + 1 { number } else { last });
        self.notes.retain(|_, (number, _)| *number <= last);
        self.notes.len() < held
    }

    /// The number of a footnote acdc's model holds: a numbered one whose body is one paragraph and
    /// nothing else written.
    fn model_number(&self, id: NodeId) -> Option<u32> {
        let &[label, body] = self.kids(id).as_slice() else { return None };
        if self.kind(label) != NodeKind::Label || self.kind(body) != NodeKind::Paragraph {
            return None;
        }
        let (all, [head, _], text) = (self.extent(id)?, self.markup(id), self.extent(body)?);
        let alone = self.is_blank(head.end..text.start) && self.is_blank(text.end..all.end);
        self.text_of(label).parse().ok().filter(|&number| number > 0 && alone)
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

    /// Where rstx read `id`, in the file it is from.
    fn read_at(&self, id: NodeId) -> Option<(Option<usize>, rstx::Span)> {
        match self.tree.origin(id) {
            Some((file, span)) => Some((Some(file), span)),
            None => Some((None, self.tree.get(id)?.span())),
        }
    }

    /// Where the directive `id` stands for is written.
    fn directive(&self, id: NodeId) -> Option<Directive> {
        self.span(id)?;
        let (file, span) = self.read_at(id)?;
        Some(Directive::new(self.tree, file, span, self.source, |read| self.laid.place(file, read)))
    }

    /// Where `id` stands, from its first byte to its last; none for what rstx made without a place,
    /// which it says as an empty one at 0. In a table a directive of several lines has others' words
    /// between them: [`Self::directive`] tells its own.
    fn span(&self, id: NodeId) -> Option<Range<usize>> {
        if let Some(at) = self.made.get(&id) {
            return Some(at.clone());
        }
        let (file, span) = self.read_at(id)?;
        let at = self.laid.place(file, span.start..span.end);
        (at != (0..0) && self.source.get(at.clone()).is_some()).then_some(at)
    }

    /// All the bytes a block is written in.
    fn extent(&self, id: NodeId) -> Option<Range<usize>> {
        self.places.get(id).map(|place| place.all.clone())
    }

    /// Those without the blanks around them.
    fn place_of(&self, id: NodeId) -> Option<Range<usize>> {
        self.extent(id).map(|at| self.trimmed(at))
    }

    /// Those of them that are its own markup.
    fn markup(&self, id: NodeId) -> [Range<usize>; 2] {
        self.places.get(id).map_or_default(|place| [place.head.clone(), place.rest.clone()])
    }

    fn is_blank(&self, at: Range<usize>) -> bool {
        self.slice(at).trim().is_empty()
    }

    fn slice(&self, at: Range<usize>) -> &'d str {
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

    fn anchor(&self, name: &str, at: Option<Range<usize>>) -> Anchor<'a> {
        Anchor::new(self.text.keep(name), self.at(at))
    }

    fn line_of(&self, byte: usize) -> usize {
        self.lines.of(byte)
    }

    fn line_start(&self, byte: usize) -> usize {
        self.lines.start(byte)
    }

    fn own_lines(&self) -> &Lines {
        self.own_lines.as_ref().unwrap_or(&self.lines)
    }

    /// `byte` of the document's own text as acdc counts it: a byte of the text it reads, its line and
    /// its column.
    fn place(&self, byte: usize) -> (usize, Position) {
        self.own_lines().place(self.own, byte)
    }

    /// The bytes `at` as acdc's location, whose end is the start of the last character; without any,
    /// acdc's unknown one.
    fn at(&self, at: impl Into<Option<Range<usize>>>) -> Location {
        let mut location = Location::default();
        let Some(at) = at.into() else { return location };
        // Without a byte: the directive's own is another file's.
        if let Some(place) = self.include_place(&at) {
            (location.start, location.end) = place;
            return location;
        }
        let at = self.laid.own(&at);
        (location.absolute_start, location.start) = self.place(at.start);
        (location.absolute_end, location.end) = self.place(last_character(self.own, &at));
        location
    }

    /// The empty place at `byte`, which acdc ends at the character before it. Its line and column
    /// stay on `byte`'s line: the one before can change while the block holding `byte` does not. An
    /// included one that starts its line ends at column 0.
    fn empty_at(&self, byte: usize) -> Location {
        if self.is_included(&(byte..byte)) {
            let mut location = self.at(byte..byte);
            location.end.column = location.start.column.saturating_sub(1);
            // None of its bytes are here: acdc asks which of the two comes first.
            (location.absolute_start, location.absolute_end) = (1, 0);
            return location;
        }
        let byte = self.laid.own(&(byte..byte)).start;
        let before = self.own.get(0..byte).unwrap_or_default().char_indices().next_back().map_or(byte, |(at, _)| at);
        let mut location = Location::default();
        (location.absolute_start, location.start) = self.place(byte);
        (location.absolute_end, location.end) = self.place(before);
        if byte == self.own_lines().start(byte) {
            location.end = location.start.clone();
        }
        location
    }
}
