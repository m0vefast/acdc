//! One parse per keystroke for Glyph: the tree, acdc's marked HTML and lint,
//! cut into units (top-level blocks, sections flattened to their heading,
//! top-level lists split into items); only units whose HTML changed since the
//! frame the page shows are handed back.

use std::cell::RefCell;
use std::hash::{Hash as _, Hasher as _};

use acdc_parser::OptionsBuilder;
use serde_json::Value;

use crate::{LintJson, WarningJson};

/// The language a document is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Syntax {
    AsciiDoc,
    /// reStructuredText.
    Rst,
}

pub struct ComposeInput<'a> {
    pub syntax: Syntax,
    pub source: &'a str,
    /// The vault path of the document, for includes; `None` parses without one.
    pub file: Option<&'a str>,
    /// The files an rST `include` reads; `AsciiDoc`'s come through the options.
    pub files: Option<acdc_rst::ReadFile<'a>>,
    /// The document a page compares frames of; empty for a composition no page compares
    /// against, which keeps no frame.
    pub doc_key: &'a str,
    /// The tick of the frame the page shows; `None` asks for every unit.
    pub base_tick: Option<u32>,
    pub tick: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Unit {
    /// Unchanged since the base frame: the page reuses that frame's unit `from`,
    /// which now starts at UTF-16 offset `start` (`None` for included content).
    Kept { index: usize, from: usize, start: Option<usize> },
    /// `start`: where the unit starts (UTF-16), `None` for included content.
    Changed { index: usize, tree: Value, html: String, start: Option<usize> },
}

/// A composition of only the units an edit touched: the base frame's units `at..at + gone`
/// replaced by `units[at..at + made]`, every one before them kept where it stood and every one
/// after kept, moved `shift` UTF-16 units when it has a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NearSpan {
    pub at: usize,
    pub gone: usize,
    pub made: usize,
    pub shift: isize,
}

/// One entry of the footnotes list, in number order.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    /// Unchanged since the base frame: the page reuses that frame's entry `from`, called now at
    /// UTF-16 offset `start`. Its text moves with the call; an rST one, by the edit.
    Kept { from: usize, start: usize },
    /// `html` is the body's marked HTML; `start..end`, where the note stands (UTF-16).
    Changed { number: u32, id: Option<String>, html: String, start: usize, end: usize },
}

#[derive(Debug, Clone, PartialEq)]
pub struct Composed {
    /// No base frame to compare with: every unit is `Changed`.
    pub full: bool,
    pub units: Vec<Unit>,
    /// The document tree without its blocks: header, attributes, anchors, footnotes.
    pub document: Value,
    /// The header's marked HTML, absent without a header.
    pub header: Option<String>,
    /// The units that are items of one list, which the page draws as one list.
    pub lists: Vec<std::ops::Range<usize>>,
    /// The units asciidoctor wraps in `#preamble`, from the first it draws; `None` when it draws none.
    pub preamble: Option<std::ops::Range<usize>>,
    pub warnings: Vec<WarningJson>,
    /// What a whole parse answers beside its tree (`document_fields`).
    pub fields: serde_json::Map<String, Value>,
    /// The page's block table of this parse (`page_rows`), as a change of the base frame's.
    pub rows: RowsDelta,
    /// The footnotes list, `nofootnotes` or not: the page decides whether to draw it.
    pub footnotes: Vec<Note>,
    /// Milliseconds each step of this compose took, in order.
    pub ms: Vec<(&'static str, f64)>,
    /// How many units (or rows, notes) each step past the parse worked over, in order.
    pub work: Vec<(&'static str, usize)>,
    /// Why this compose made every unit again rather than only those its edit touched.
    pub whole_because: Option<&'static str>,
    /// Set when only the units an edit touched were composed.
    pub near: Option<NearSpan>,
    /// The bytes the edit replaced against the base frame (UTF-16): every place a kept unit holds
    /// moves by where it stands against them (D725). Absent without a base frame.
    pub edit: Option<EditSpan>,
    /// The kept units before the edit holding a place past it (a reference to a heading further
    /// on, a second include's line): their places move with the edit though they stand where they
    /// stood.
    pub reaching: Vec<usize>,
    /// Where each unit stands.
    pub places: Vec<Stand>,
    /// Where each entry of `footnotes` stands, and which unit writes its text.
    pub note_places: Vec<NoteStand>,
    /// The header is the base frame's, to every place in it.
    pub header_kept: bool,
}

/// A place in this file: the offset in UTF-16, line and column (in characters) from 1. What an
/// include began stands where its directive's line starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Place {
    pub offset: usize,
    pub line: usize,
    pub column: usize,
}

/// Where a unit or note stands, and for a kept one where it stood in the base frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Stand {
    pub was: Option<Place>,
    pub at: Place,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoteStand {
    pub stand: Stand,
    pub writer: Option<Writer>,
}

/// Who writes the text of a note; none for one only an attribute's value calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Writer {
    Header,
    Unit(usize),
}

/// `text[at..old_end]` of the base frame became `text[at..new_end]` (UTF-16).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditSpan {
    pub at: usize,
    pub old_end: usize,
    pub new_end: usize,
    /// Lines the edit added (negative: removed); a place at or past `old_end` moves by it.
    pub lines: isize,
    /// The first line of the base frame that starts at `old_end` or past it.
    pub first_line: usize,
    /// The base frame's line holding `old_end`, and how many columns what follows on it moved.
    pub last_line: usize,
    pub columns: isize,
}

impl EditSpan {
    fn place(self, at: Place) -> Place {
        if at.offset < self.old_end {
            return at;
        }
        Place {
            offset: at.offset + self.new_end - self.old_end,
            line: at.line.saturating_add_signed(self.lines),
            column: if at.line == self.last_line { at.column.saturating_add_signed(self.columns) } else { at.column },
        }
    }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn now_ms() -> f64 {
    js_sys::Date::now()
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn now_ms() -> f64 {
    use std::sync::OnceLock;
    static ORIGIN: OnceLock<std::time::Instant> = OnceLock::new();
    ORIGIN.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() * 1000.0
}

pub(crate) struct Clock {
    last: f64,
    pub(crate) ms: Vec<(&'static str, f64)>,
}

impl Clock {
    pub(crate) fn new() -> Self {
        Self { last: now_ms(), ms: Vec::new() }
    }

    pub(crate) fn lap(&mut self, step: &'static str) {
        let now = now_ms();
        self.ms.push((step, now - self.last));
        self.last = now;
    }
}

/// A block table as the change of the base frame's: rows `[from, to)` of that table replaced by
/// `rows`, every row after them that row moved `shift` lines and `shift_offset` UTF-16 units,
/// exactly. No `base`: `rows` is the whole table.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RowsDelta {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<u32>,
    pub from: usize,
    pub to: usize,
    pub shift: i64,
    pub shift_offset: i64,
    pub rows: Vec<PageRow>,
}

use acdc_converters_core::page_rows::PageRow;

/// The frames the page may name as its base: the last few composed, per document.
const KEPT_FRAMES: usize = 4;

#[derive(Clone)]
struct Frame {
    syntax: Syntax,
    doc_key: String,
    tick: u32,
    text: std::rc::Rc<str>,
    units: std::rc::Rc<Vec<Seen>>,
    notes: Vec<String>,
    /// Where each note stands, and the first and last place of it (`RawNote::span`).
    note_spans: Vec<(Place, (usize, usize))>,
    header: Option<HeaderSeen>,
    rows: std::rc::Rc<Vec<PageRow>>,
    /// The text's lines and UTF-16 length.
    lines: usize,
    length: usize,
    /// The key of the document without its blocks (`Context::document`).
    document: (u64, u64),
    /// The attribute entries in force after the last unit.
    after: (u64, u64),
    /// Every unit has a seat: the next keystroke may compose only what it changed.
    placed: bool,
    reach: Reach,
    /// The attributes the body ends on (`body_end_attributes`).
    body_end: Value,
}

/// What a header is: its HTML, its tree and the bytes it took in, attribute entries that draw
/// nothing among them.
#[derive(Clone, PartialEq)]
struct HeaderSeen {
    html: String,
    tree: Value,
    text: String,
}

/// A footnote's call in a unit.
#[derive(Debug, Clone, Copy)]
struct NoteCall {
    number: u32,
    /// Where it stands (UTF-16); `None` for an included one.
    at: Option<usize>,
    /// It holds the note's text.
    defines: bool,
}

/// How an edit moves the lines of the frame's text: one ending before it stays, one starting at
/// its end or past it moves, one it wrote into is gone.
#[derive(Debug, Clone, Copy)]
struct LinesMoved {
    first: usize,
    gone: usize,
    by: isize,
}

impl LinesMoved {
    fn of(edit: Edit, was: &str, now: &str) -> Self {
        let (was, now) = (was.as_bytes(), now.as_bytes());
        let breaks = |text: &[u8]| text.iter().filter(|&&b| b == b'\n').count();
        let replaced = &was[edit.at..edit.old_end];
        let line_start = edit.at == 0 || was[edit.at - 1] == b'\n';
        let ends = |text: &[u8]| text.get(edit.at).is_none_or(|&b| b == b'\n');
        let line_end = ends(was) && ends(now);
        let inside = line_start || !line_end;
        Self {
            first: breaks(&was[..edit.at]) + if inside { 1 } else { 2 },
            gone: usize::from(if line_start { !replaced.is_empty() } else { !line_end }) + breaks(&replaced[..replaced.len().saturating_sub(1)]),
            by: breaks(&now[edit.at..edit.new_end]).cast_signed() - breaks(replaced).cast_signed(),
        }
    }

    fn at(self, line: usize) -> Option<usize> {
        if line < self.first {
            Some(line)
        } else {
            (line >= self.first + self.gone).then(|| line.saturating_add_signed(self.by))
        }
    }

    fn all(self, lines: &[usize]) -> Option<Vec<usize>> {
        lines.iter().map(|&line| self.at(line)).collect()
    }
}

/// Where a unit stands in its frame's text, as the next frame finds it again: the bytes of this
/// file it took in, end exclusive (`Walk::span`), and for a list item, where its list starts and
/// its place in the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seat {
    range: (usize, usize),
    item: Option<(usize, usize)>,
}

impl Seat {
    /// Where a seat of the frame stands after `edit`: a place before it stays (the list an item
    /// after the edit is in may start before it).
    fn moved(self, edit: Edit) -> Self {
        let by = edit.new_end.cast_signed() - edit.old_end.cast_signed();
        let at = |n: usize| if n < edit.at { n } else { n.saturating_add_signed(by) };
        Self { range: (at(self.range.0), at(self.range.1)), item: self.item.map(|(list, k)| (at(list), k)) }
    }

    /// Whether it is an item of the list that the item right `above` it is in: the lists one include
    /// brought in all start at the same place, each at its item 0.
    fn continues(self, above: Self) -> bool {
        matches!((self.item, above.item), (Some((list, k)), Some((other, _))) if k > 0 && list == other)
    }
}

/// What a frame keeps of each unit for the next keystroke.
#[derive(Debug, Clone)]
struct Seen {
    key: (u64, u64),
    seat: Seat,
    /// The attribute entries in force before it (`Context::attributes`).
    before: (u64, u64),
    /// The key of what a unit elsewhere reads of it (`Digest::facts`).
    facts: Option<(u64, u64)>,
    /// It holds an attribute entry.
    sets: bool,
    /// A section's heading, which reads its first block (`firstTitle`) and whether it has one.
    heading: bool,
    /// For a list item, the key of its list's own fields, which every item of the list reads.
    list: Option<(u64, u64)>,
    start: Option<usize>,
    place: Place,
    notes: Vec<NoteCall>,
    /// Where the next unit starts, the text's end after the last (D724): the bytes from its seat's
    /// start to here are its own, the blanks after it among them, which acdc may count in its end.
    reach: usize,
    /// Each place it draws outside its own bytes (UTF-16), as a title written above a heading or
    /// a reference's target: kept only where the edit moves them (D725). All of them for a unit
    /// without a `start`, which the page moves by none.
    foreign: Vec<usize>,
    /// The line of the directive behind each included place in it, which the key does not know.
    directives: Vec<usize>,
    /// The first and last place its HTML marks counted from its start (`write_relative`), or all
    /// it marks when it has none: a unit kept beside the window has them all on its own side of the
    /// edit.
    marks: Option<(usize, usize)>,
}

impl Seen {
    fn moved(self, edit: Edit) -> Self {
        let by = edit.new_end.cast_signed() - edit.old_end.cast_signed();
        let reach = if self.reach < edit.at { self.reach } else { self.reach.saturating_add_signed(by) };
        Self { seat: self.seat.moved(edit), reach, ..self }
    }
}

/// What an edit changed, in bytes: from `at` to `old_end` of the frame's text became `at` to
/// `new_end` of this one, every byte outside the same.
#[derive(Debug, Clone, Copy)]
struct Edit {
    at: usize,
    old_end: usize,
    new_end: usize,
}

/// How far into the frame's text `edit` moves what starts there to another column: its line's end
/// when it moved the line's rest sideways, else its own.
fn columns_moved(old: &str, new: &str, edit: Edit) -> usize {
    let column = |text: &str, at: usize| text[text[..at].rfind('\n').map_or(0, |n| n + 1)..at].chars().count();
    if column(old, edit.old_end) == column(new, edit.new_end) {
        return edit.old_end;
    }
    old[edit.old_end..].find('\n').map_or(old.len(), |n| edit.old_end + n)
}

/// The bytes two texts do not share at either end.
fn edit_between(old: &str, new: &str) -> Edit {
    let shared = old.len().min(new.len());
    let mut at = old.as_bytes().iter().zip(new.as_bytes()).take_while(|(a, b)| a == b).count();
    while !new.is_char_boundary(at) {
        at -= 1;
    }
    let mut tail = old.as_bytes()[at..].iter().rev().zip(new.as_bytes()[at..].iter().rev()).take(shared - at).take_while(|(a, b)| a == b).count();
    while !new.is_char_boundary(new.len() - tail) {
        tail -= 1;
    }
    Edit { at, old_end: old.len() - tail, new_end: new.len() - tail }
}

/// Each seat starts where the one before it ended or later (units of one include line share its
/// start): what finding units by place needs.
fn ordered<'s>(seen: impl IntoIterator<Item = &'s Seen>) -> bool {
    let mut last: Option<Seat> = None;
    seen.into_iter().all(|unit| {
        let fine = last.is_none_or(|last| unit.seat.range.0 >= last.range.1 || unit.seat.range.0 == last.range.0);
        last = Some(unit.seat);
        fine
    })
}

/// The bytes of something read, and what it was read as: for `AsciiDoc` a line or reference the
/// preprocessor acted on (a conditional's start taken or not, its end, an include, a counter),
/// for rST a node (`acdc_rst::Reach::nodes`).
type Mark = acdc_rst::Mark;

/// Every mark that does not meet the edit, `old` (the frame's) and `new` (this parse's), is the
/// same one, where the edit moved it: the text outside the edit was read as before.
fn same_beside(old: &[Mark], new: &[Mark], edit: Edit) -> bool {
    let shift = edit.new_end.cast_signed() - edit.old_end.cast_signed();
    let moved = |&(s, e, what): &Mark| if s > edit.old_end { (s.saturating_add_signed(shift), e.saturating_add_signed(shift), what) } else { (s, e, what) };
    let apart = |end: usize| move |&&(s, e, _): &&Mark| s > end || e < edit.at;
    old.iter().filter(apart(edit.old_end)).map(moved).eq(new.iter().filter(apart(edit.new_end)).copied())
}

/// `same_beside`, and none of the marks meets the edit.
fn same_outside(old: &[Mark], new: &[Mark], edit: Edit) -> bool {
    !old.iter().any(|&(s, e, _)| s <= edit.old_end && e >= edit.at) && !new.iter().any(|&(s, e, _)| s <= edit.new_end && e >= edit.at) && same_beside(old, new, edit)
}

/// What of a text another place of it may read, in the terms of its language.
#[derive(Clone)]
enum Reach {
    /// What the preprocessor read: each include and conditional directive line, what the includes
    /// brought in, and each counter reference.
    AsciiDoc { directives: Vec<Mark>, included: u64, counters: Vec<Mark> },
    Rst(acdc_rst::Reach),
}

impl Reach {
    /// Why `edit`, which made `text` of `was`, may have changed how a block beside it reads:
    /// `self` is what `was` held, `now` what `text` does.
    fn past(&self, now: &Self, edit: Edit, was: &str, text: &str) -> Option<&'static str> {
        match (self, now) {
            (Self::AsciiDoc { directives, included, counters }, Self::AsciiDoc { directives: directives_now, included: included_now, counters: counters_now }) => {
                let breaks = was[edit.at..edit.old_end].contains('\n') || text[edit.at..edit.new_end].contains('\n');
                if !same_outside(directives, directives_now, edit) {
                    Some("directives")
                } else if included != included_now {
                    Some("included content")
                } else if !same_outside(counters, counters_now, edit) {
                    Some("counters")
                } else if fence_near(was, edit.at, edit.old_end, breaks) || fence_near(text, edit.at, edit.new_end, breaks) {
                    Some("fence")
                } else {
                    None
                }
            }
            (Self::Rst(before), Self::Rst(now)) => {
                let meets = |carried: &[std::ops::Range<usize>], end: usize| carried.iter().any(|at| at.start <= end && at.end >= edit.at);
                if meets(&before.carried, edit.old_end) || meets(&now.carried, edit.new_end) {
                    Some("definition drawn elsewhere")
                } else if !same_beside(&before.nodes, &now.nodes, edit) {
                    Some("nodes elsewhere")
                } else {
                    None
                }
            }
            _ => Some("no frame"),
        }
    }
}

/// Whether a line of `text` from the one holding `at` through the one holding `end` could open
/// or close a block for acdc's preprocessor, whose fence state reaches every line after it
/// (`CommentScanner::at_verbatim_delimiter`, `at_table_delimiter`); with `following`, the line
/// after them too, which a line break written or taken away above it can make a fence or not.
fn fence_near(text: &str, at: usize, end: usize, following: bool) -> bool {
    let fence = |line: &str| {
        let t = line.trim().as_bytes();
        let same = |from: usize| t[from..].iter().all(|&b| b == t[from]);
        t.starts_with(b"```")
            || t == b"--"
            || (t.len() >= 4 && b"-.+_=*/".contains(&t[0]) && same(0))
            || (t.len() >= 4 && b"|,:!".contains(&t[0]) && t[1] == b'=' && same(1))
    };
    let mut pos = text[..at].rfind('\n').map_or(0, |i| i + 1);
    for line in text[pos..].split('\n') {
        if pos > end && !following {
            break;
        }
        if fence(line) {
            return true;
        }
        if pos > end {
            break;
        }
        pos += line.len() + 1;
    }
    false
}

/// `rows` as the change of `base`'s table: the rows equal before, the rows equal once moved after.
/// Only rows starting past `edit_line` count as moved: one-line rows alike (list items) would
/// otherwise match their neighbours across the edit.
fn rows_delta(base: Option<&Frame>, rows: &[PageRow], lines: usize, length: usize, edit_line: u32) -> RowsDelta {
    let Some(base) = base else {
        return RowsDelta { base: None, from: 0, to: 0, shift: 0, shift_offset: 0, rows: rows.to_vec() };
    };
    let signed = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
    let (shift, shift_offset) = (signed(lines) - signed(base.lines), signed(length) - signed(base.length));
    let old = &base.rows;
    let head = old.iter().zip(rows).take_while(|(a, b)| a == b).count();
    let tail = (0..old.len().min(rows.len()) - head)
        .take_while(|&k| old[old.len() - 1 - k].start > edit_line && old[old.len() - 1 - k].shifted(shift, shift_offset).as_ref() == Some(&rows[rows.len() - 1 - k]))
        .count();
    RowsDelta { base: Some(base.tick), from: head, to: old.len() - tail, shift, shift_offset, rows: rows[head..rows.len() - tail].to_vec() }
}

thread_local! {
    static FRAMES: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
}

/// Parse once, render once, lint the same parse, and compare with the base frame.
///
/// # Errors
///
/// A parse or render failure, or HTML markers that do not pair with the tree.
pub fn compose(input: &ComposeInput<'_>, parser: OptionsBuilder<'static>) -> Result<Composed, String> {
    let mut clock = Clock::new();
    let (parsed, reach) = match input.syntax {
        Syntax::AsciiDoc => {
            let options = parser.clone().build().map_err(|e| e.to_string())?;
            (crate::parse_text(input.source, input.file, &options).map_err(|e| e.to_string())?, None)
        }
        Syntax::Rst => crate::parse_rst(input.source, input.file, input.files).map(|(parsed, reach)| (parsed, Some(Reach::Rst(reach)))).map_err(|e| e.to_string())?,
    };
    clock.lap("parse");
    let positions = acdc_parser::SourcePositions::new(input.source);
    clock.lap("positions");
    let html = glyph_html(&parsed, parser)?;
    clock.lap("html");
    let mut document = acdc_parser::with_include_lines(|| serde_json::to_value(parsed.document().without_blocks())).map_err(|e| format!("serialize document: {e}"))?;
    let mut blocks = Tree::new(parsed.document());
    clock.lap("tree");
    let places = Places { source: input.source, positions: &positions };
    let (header, marked) = marked_tree(&html)?;
    // A header that draws nothing (no title, no contents) is none.
    let header = header.map(|range| utf16_markers(&html[range], &positions)).transpose()?.filter(|h| h.trim() != "<!--H--><!--/H-->");
    let length = input.source.encode_utf16().count();
    let reach = reach.unwrap_or_else(|| Reach::AsciiDoc { directives: directive_spans(&parsed, &positions, input.source.len()), included: parsed.included_content(), counters: counter_spans(&parsed, &positions) });
    clock.lap("marks");
    let keyed = !input.doc_key.is_empty();
    let base = input.base_tick.filter(|_| keyed).and_then(|tick| base_frame(input.syntax, input.doc_key, tick));
    let lines = input.source.split('\n').count();
    let edit = base.as_ref().map(|base| edit_between(&base.text, input.source));
    let edit_line = edit.map_or(0, |edit| u32::try_from(positions.line_of(edit.at)).unwrap_or(u32::MAX));
    let near_base = base.as_ref().ok_or("no frame");
    let near_rows = match (near_base, edit) {
        (Ok(base), Some(edit)) if input.file.is_none() => {
            let breaks = |text: &str| u32::try_from(text.bytes().filter(|&b| b == b'\n').count()).unwrap_or(u32::MAX);
            let lines_edited = acdc_converters_core::page_rows::LinesEdited {
                first: edit_line,
                old_last: edit_line.saturating_add(breaks(&base.text[edit.at..edit.old_end])),
                new_last: edit_line.saturating_add(breaks(&input.source[edit.at..edit.new_end])),
            };
            let shift_offset = i64::try_from(length).unwrap_or(i64::MAX) - i64::try_from(base.length).unwrap_or(i64::MAX);
            acdc_converters_core::page_rows::page_rows_near(&parsed, input.source, &positions, &base.rows, lines_edited, shift_offset)
        }
        _ => None,
    };
    let rows_near = near_rows.is_some();
    let whole_rows = || {
        let rows = acdc_converters_core::page_rows::page_rows(&parsed, input.source, input.file);
        let made = rows.len();
        (std::rc::Rc::new(rows), made)
    };
    let (mut rows, mut rows_made) = match near_rows {
        Some((rows, made)) => (std::rc::Rc::new(rows), made),
        None => whole_rows(),
    };
    let mut delta = rows_delta(base.as_ref(), &rows, lines, length, edit_line);
    clock.lap("page rows");
    let parse = Read { reach: &reach, rows: &delta, lines };
    let window = match (near_base, edit) {
        (Ok(base), Some(edit)) => near_window(base, edit, &marked, &html, &mut blocks, &places, &parse)?,
        (Err(why), _) => Err(why),
        (Ok(_), None) => Err("no frame"),
    };
    let scope = match (&window, &base) {
        (Ok(window), Some(base)) => scope_of(parsed.document(), base, window, &marked, &mut blocks, &places)?,
        (Err(why), _) => Err(*why),
        (Ok(_), None) => Err("no frame"),
    };
    clock.lap("window");
    let document_key = |annotations: &crate::Annotations<'_>| {
        let mut whole = Digest::new(annotations);
        whole.value(&document, true);
        whole.finish()
    };
    let mut keys_made = 0;
    let mut near = Err("no frame");
    let mut annotations = None;
    match (scope, window, &base) {
        (Ok(scope), Ok(window), Some(base)) => {
            let local = crate::Annotations::within(&parsed, input.source, &positions, &scope)?;
            clock.lap("annotations");
            let mut context = Context { syntax: input.syntax, annotations: &local, places: Places { source: input.source, positions: &positions }, document: document_key(&local), attributes: (0, 0), keyed: 0 };
            near = near_build(base, window, &marked, &mut blocks, &html, &mut context)?;
            keys_made = context.keyed;
            clock.lap("build");
            if near.is_ok() {
                annotations = Some(local);
            }
        }
        (Err(why), _, _) => near = Err(why),
        _ => {}
    }
    let whole_because = near.as_ref().err().copied();
    let near = near.ok();
    // The rows made near the edit stand only where the units did: what reaches past the edit
    // (a counter, a note's number, an id's suffix) is the guards' to see, and they saw it.
    if rows_near && near.is_none() {
        (rows, rows_made) = whole_rows();
        delta = rows_delta(base.as_ref(), &rows, lines, length, edit_line);
        clock.lap("page rows");
    }
    let annotations = match annotations {
        Some(local) => local,
        None => {
            let whole = crate::Annotations::of(&parsed, input.source, &positions)?;
            clock.lap("annotations");
            whole
        }
    };
    let mut context = Context { syntax: input.syntax, annotations: &annotations, places, document: document_key(&annotations), attributes: (0, 0), keyed: 0 };
    let mut drawn = 0;
    let mut draw = |unit: RawUnit, index: usize| -> Result<Unit, String> {
        drawn += 1;
        let start = unit.seen.start;
        let (html, tree) = unit.drawn(&annotations, &positions)?;
        Ok(Unit::Changed { index, tree, html, start })
    };
    let edit16 = edit.zip(base.as_ref()).map(|(edit, base)| -> Result<EditSpan, String> {
        let at = utf16_here(edit.at, &positions)?;
        let moved = LinesMoved::of(edit, &base.text, input.source);
        let column = |text: &str, at: usize| text[text[..at].rfind('\n').map_or(0, |n| n + 1)..at].chars().count().cast_signed();
        Ok(EditSpan {
            at,
            old_end: at + base.text[edit.at..edit.old_end].encode_utf16().count(),
            new_end: utf16_here(edit.new_end, &positions)?,
            lines: moved.by,
            first_line: moved.first + moved.gone,
            last_line: base.text[..edit.old_end].matches('\n').count() + 1,
            columns: column(input.source, edit.new_end) - column(&base.text, edit.old_end),
        })
    }).transpose()?;
    let move16 = |at: usize| edit16.map_or(at, |e| if at >= e.old_end { at + e.new_end - e.old_end } else { at });
    let sideways16 = edit.zip(base.as_ref()).zip(edit16).map_or(0, |((edit, base), e)| e.at + base.text[edit.at..columns_moved(&base.text, input.source, edit)].encode_utf16().count());
    let lines_moved = edit.zip(base.as_ref()).map(|(edit, base)| LinesMoved::of(edit, &base.text, input.source));
    let line_moved = |lines: &[usize]| lines_moved.map_or_else(|| Some(lines.to_vec()), |moved| moved.all(lines));
    let calls_moved = |calls: &[NoteCall]| calls.iter().map(|call| NoteCall { at: call.at.map(move16), ..*call }).collect::<Vec<_>>();
    // A unit is kept only where the edit moves it: its places, its own and those it draws from
    // elsewhere, are moved by the edit (D725), and it keeps its column.
    let moved_alike = |was: &Seen, now: &Seen| {
        edit16.is_some_and(|e| {
            let untouched = |at: usize| at <= e.at || at >= e.old_end;
            // The marks of a unit an include began move as its directive's line does: all are on
            // that line's side of the edit.
            let one_side = || was.marks.is_none_or(|(first, last)| if was.place.offset >= e.old_end { first >= e.old_end } else { last <= e.at });
            now.start == was.start.map(move16)
                && now.place == e.place(was.place)
                && line_moved(&was.directives).as_ref() == Some(&now.directives)
                && (now.start.is_some() || now.marks == was.marks.map(|(a, b)| (move16(a), move16(b))) && one_side())
                && was.start.is_none_or(|at| at <= e.at || at >= e.old_end && (at > sideways16 || sideways16 == e.old_end))
                && was.foreign.iter().all(|&at| untouched(at))
                && now.foreign.iter().copied().eq(was.foreign.iter().map(|&at| move16(at)))
        })
    };
    let (units, seen, after, placed, near_span) = match (near, &base) {
        (Some(near), Some(base)) => {
            let old = &base.units;
            let shift16 = length.cast_signed() - base.length.cast_signed();
            let old_keys: Vec<(u64, u64)> = old[near.at..near.at + near.gone].iter().map(|u| u.key).collect();
            let new_keys: Vec<(u64, u64)> = near.units.iter().map(|u| u.seen.key).collect();
            let from = align(&old_keys, &new_keys);
            let made = near.units.len();
            let mut units = Vec::with_capacity(old.len() + made - near.gone);
            let mut seen = Vec::with_capacity(units.capacity());
            // `near_build` refused a window beside a unit whose directive's line the edit replaced.
            let beside = |unit: &Seen| line_moved(&unit.directives).ok_or("a unit beside the edit stands on a line it replaced");
            for (index, unit) in old[..near.at].iter().enumerate() {
                units.push(Unit::Kept { index, from: index, start: unit.start });
                seen.push(Seen { directives: beside(unit)?, notes: calls_moved(&unit.notes), foreign: unit.foreign.iter().map(|&at| move16(at)).collect(), ..unit.clone() });
            }
            for (k, unit) in near.units.into_iter().enumerate() {
                let index = near.at + k;
                seen.push(unit.seen.clone());
                units.push(match from[k] {
                    Some(o) if moved_alike(&old[near.at + o], &unit.seen) => Unit::Kept { index, from: near.at + o, start: unit.seen.start },
                    _ => draw(unit, index)?,
                });
            }
            for (k, unit) in old[near.at + near.gone..].iter().enumerate() {
                let place = edit16.map_or(unit.place, |e| e.place(unit.place));
                let moved = Seen { directives: beside(unit)?, place, notes: calls_moved(&unit.notes), start: unit.start.map(|s| s.saturating_add_signed(shift16)), foreign: unit.foreign.iter().map(|&at| move16(at)).collect(), marks: unit.marks.map(|(a, b)| (move16(a), move16(b))), ..unit.clone().moved(near.edit) };
                units.push(Unit::Kept { index: near.at + made + k, from: near.at + near.gone + k, start: moved.start });
                seen.push(moved);
            }
            let span = NearSpan { at: near.at, gone: near.gone, made, shift: shift16 };
            (units, seen, base.after, true, Some(span))
        }
        _ => {
            context.attributes = (0, 0);
            let mut walk = Walk { places: &context.places, from: 0, to: usize::MAX, path: Vec::new(), out: Vec::new(), unplaced: false };
            walk.window(&marked, &mut blocks)?;
            let (mut found, placed) = (walk.out, !walk.unplaced);
            reach_to(&mut found, context.places.source.len());
            let raw = found.iter().map(|found| build(found, &marked, &mut blocks, &html, &mut context, true)).collect::<Result<Vec<_>, _>>()?;
            let seen: Vec<Seen> = raw.iter().map(|unit| unit.seen.clone()).collect();
            let placed = placed && ordered(&seen);
            let from = base.as_ref().map(|base| align(&base.units.iter().map(|u| u.key).collect::<Vec<_>>(), &seen.iter().map(|u| u.key).collect::<Vec<_>>()));
            let units = raw
                .into_iter()
                .enumerate()
                .map(|(index, unit)| match (from.as_ref().and_then(|from| from[index]), &base) {
                    (Some(from), Some(base)) if moved_alike(&base.units[from], &unit.seen) => Ok(Unit::Kept { index, from, start: unit.seen.start }),
                    _ => draw(unit, index),
                })
                .collect::<Result<Vec<_>, String>>()?;
            (units, seen, context.attributes, placed, None)
        }
    };
    let full = base.is_none();
    let places: Vec<Stand> = units
        .iter()
        .zip(&seen)
        .map(|(unit, seen)| {
            let was = match (unit, &base) {
                (Unit::Kept { from, .. }, Some(base)) => Some(base.units[*from].place),
                _ => None,
            };
            Stand { was, at: seen.place }
        })
        .collect();
    let reaching: Vec<usize> = edit16.map_or_else(Vec::new, |e| {
        let past = |seen: &Seen| seen.foreign.iter().any(|&at| at >= e.new_end) || e.lines != 0 && seen.directives.iter().any(|&line| line >= e.first_line.saturating_add_signed(e.lines));
        units
            .iter()
            .zip(&seen)
            .enumerate()
            .filter(|(_, (unit, seen))| matches!(unit, Unit::Kept { .. }) && seen.start.is_none_or(|s| s < e.at) && past(seen))
            .map(|(index, _)| index)
            .collect()
    });
    let mut lists: Vec<std::ops::Range<usize>> = Vec::new();
    for (index, unit) in seen.iter().enumerate() {
        if unit.seat.item.is_none() {
            continue;
        }
        match lists.last_mut() {
            Some(range) if range.end == index && unit.seat.continues(seen[index - 1].seat) => range.end = index + 1,
            _ => lists.push(index..index + 1),
        }
    }
    // As `DocumentVisitor::visit_document` wraps it.
    let preamble = {
        let blocks: Vec<_> = parsed.document().blocks().collect();
        let first_section = blocks.iter().position(|block| matches!(block.kind(), acdc_parser::ast::BlockKind::Section(_)));
        match first_section {
            // Each block before the first drawn one is a unit of its own: lists alone make more.
            Some(index) if parsed.document().header().is_some() && let Some(first) = blocks[..index].iter().position(|block| block.is_drawn()) => {
                Some(first..seen.iter().position(|unit| unit.heading).ok_or("a section the units hold no heading of")?)
            }
            _ => None,
        }
    };
    clock.lap("keys");
    // A local composition changed no attribute entry's effect past it: the body ends on the frame's.
    let body_end = match (&base, whole_because) {
        (Some(base), None) => base.body_end.clone(),
        _ => crate::body_end_attributes(parsed.document()),
    };
    annotations.annotate_document_ending(&mut document, parsed.document(), body_end.clone());
    clock.lap("drawn");
    let notes = footnote_entries(&html, input.syntax, &parsed, &context.places)?;
    let note_keys: Vec<String> = notes.iter().map(|note| format!("{}\0{}\0{}", note.key, note.number, note.id.as_deref().unwrap_or(""))).collect();
    // As a unit is (`moved_alike`): the whole text on one side of the edit.
    let note_moved = |(first, last): (usize, usize), now: (usize, usize)| (move16(first), move16(last)) == now && edit16.is_none_or(|e| last <= e.at || first >= e.old_end);
    let mut header_calls = Vec::new();
    if let Some(header) = document.get("header") {
        note_calls(header, &positions, &mut header_calls);
    }
    let writers = note_writers(&header_calls, &seen, &notes);
    // An included note's places in its file stand only as its unit's do.
    let with_unit = |note: &RawNote, writer: &Option<Writer>| !note.included || matches!(writer, Some(Writer::Unit(k)) if matches!(units[*k], Unit::Kept { .. }));
    let notes_from = base.as_ref().map(|base| {
        let from = align(&base.notes, &note_keys).into_iter().zip(&notes).zip(&writers);
        from.map(|((from, note), writer)| from.filter(|&k| note_moved(base.note_spans[k].1, note.span) && with_unit(note, writer))).collect::<Vec<_>>()
    });
    let note_places: Vec<NoteStand> = notes
        .iter()
        .zip(writers)
        .enumerate()
        .map(|(index, (note, writer))| {
            let was = notes_from.as_ref().and_then(|from| from[index]).zip(base.as_ref()).map(|(from, base)| base.note_spans[from].0);
            NoteStand { stand: Stand { was, at: note.place }, writer }
        })
        .collect();
    let note_spans = notes.iter().map(|note| (note.place, note.span)).collect();
    let header_seen = match (&header, document.get("header")) {
        (Some(html), tree) => Some(HeaderSeen { html: html.clone(), tree: tree.cloned().unwrap_or(Value::Null), text: header_text(tree, &context.places)? }),
        (None, _) => None,
    };
    let header_kept = header_seen.is_some() && base.as_ref().is_some_and(|base| base.header == header_seen);
    let footnotes: Vec<Note> = notes
        .into_iter()
        .enumerate()
        .map(|(index, note)| match notes_from.as_ref().and_then(|from| from[index]) {
            Some(from) => Note::Kept { from, start: note.start },
            None => Note::Changed { number: note.number, id: note.id, html: note.html, start: note.start, end: note.end },
        })
        .collect();
    clock.lap("footnotes");
    let text: std::rc::Rc<str> = std::rc::Rc::from(input.source);
    let (all_units, keys_made, annotated, serialized) = (units.len(), keys_made + context.keyed, annotations.nodes, blocks.made);
    if keyed {
        remember(Frame {
            syntax: input.syntax,
            doc_key: input.doc_key.to_string(),
            tick: input.tick,
            text: text.clone(),
            units: std::rc::Rc::new(seen),
            notes: note_keys,
            note_spans,
            header: header_seen,
            rows,
            lines,
            length,
            document: context.document,
            after,
            placed,
            reach,
            body_end,
        });
    }
    clock.lap("rows");
    let warnings = parsed.warnings().iter().map(crate::warning_to_json).collect();
    let fields = crate::document_fields(&parsed);
    if keyed {
        let linted = input.syntax == Syntax::AsciiDoc;
        LAST_PARSE.with(|last| *last.borrow_mut() = linted.then(|| LastParse { doc_key: input.doc_key.to_string(), tick: input.tick, source: text, parsed }));
    }
    clock.lap("rest");
    let work = vec![
        ("positions", input.source.len()),
        ("html", all_units),
        ("marks", all_units),
        ("annotations", annotated),
        ("tree", serialized),
        ("keys", keys_made),
        ("drawn", drawn),
        ("footnotes", footnotes.len()),
        ("rows", rows_made),
        ("lines", input.source.len()),
    ];
    Ok(Composed { full, units, document, header, lists, preamble, warnings, fields, rows: delta, footnotes, ms: clock.ms, work, whole_because, near: near_span, edit: edit16, reaching, places, note_places, header_kept })
}

/// The parse the last keyed compose made, which lint reads (D337: lint and the page share one
/// parse); none when that was rST, which `acdc-lint` has no rules for.
struct LastParse {
    doc_key: String,
    tick: u32,
    source: std::rc::Rc<str>,
    parsed: acdc_parser::ParseResult,
}

thread_local! { static LAST_PARSE: std::cell::RefCell<Option<LastParse>> = const { std::cell::RefCell::new(None) }; }

/// `acdc-lint`'s findings for the parse the last compose made of `source` at `tick` (a problem
/// inside an included file shown on the line that includes it); `None` when the last compose
/// was of other text, another tick, another document or rST. Never parses (D680: no keystroke waits
/// for it; D337: one parse).
pub fn lint_last(doc_key: &str, tick: u32, source: &str) -> Option<Vec<LintJson>> {
    LAST_PARSE.with(|last| {
        let last = last.borrow();
        let last = last.as_ref().filter(|last| !doc_key.is_empty() && last.doc_key == doc_key && last.tick == tick && *last.source == *source)?;
        Some(lint(&last.source, &last.parsed))
    })
}

struct RawNote {
    number: u32,
    id: Option<String>,
    html: String,
    key: String,
    start: usize,
    end: usize,
    place: Place,
    /// An include brought it in: its places in that file are read with its unit.
    included: bool,
    /// The first and last place its text holds (UTF-16), its call's too where they stand
    /// together: rST writes the text apart from its call. An included one's directive line.
    span: (usize, usize),
}

/// Who writes each of `notes`: the first call holding its text, else the call standing where the
/// note does (an empty note).
fn note_writers(header: &[NoteCall], units: &[Seen], notes: &[RawNote]) -> Vec<Option<Writer>> {
    let mut calls: std::collections::HashMap<u32, Vec<(Writer, NoteCall)>> = std::collections::HashMap::new();
    let written = header.iter().map(|call| (Writer::Header, *call)).chain(units.iter().enumerate().flat_map(|(k, unit)| unit.notes.iter().map(move |call| (Writer::Unit(k), *call))));
    for (writer, call) in written {
        calls.entry(call.number).or_default().push((writer, call));
    }
    notes
        .iter()
        .map(|note| {
            let own = calls.get(&note.number)?;
            own.iter().find(|(_, call)| call.defines).or_else(|| own.iter().find(|(_, call)| call.at == Some(note.start))).map(|(writer, _)| *writer)
        })
        .collect()
}

/// The bytes of this file the header took in: its attribute entries draw nothing, and are in no
/// other part of it.
fn header_text(tree: Option<&Value>, places: &Places<'_>) -> Result<String, String> {
    let Some(location) = tree.and_then(|tree| tree.get("location")) else { return Ok(String::new()) };
    let (from, to) = places.taken(location).ok_or_else(|| format!("a header at {location} without a place"))?;
    Ok(places.source.get(from..to).ok_or_else(|| format!("a header at bytes {from}..{to} that cannot be read"))?.to_string())
}

/// The footnotes list as the export draws it (`<!--F number s e-->` … `<!--/F-->`), each entry
/// with the id the document registered for its number.
fn footnote_entries(html: &str, syntax: Syntax, parsed: &acdc_parser::ParseResult, places: &Places<'_>) -> Result<Vec<RawNote>, String> {
    let positions = places.positions;
    // An included note stands where the line that includes it starts.
    let included = |line: u32| places.line(usize::try_from(line).ok()?);
    let ids: std::collections::HashMap<u32, (Option<String>, Option<(usize, usize)>)> =
        parsed.document().footnotes().map(|note| (note.number(), (note.id().map(str::to_string), note.location().start().include_line().and_then(included)))).collect();
    // The list stands after the body: its first entry is the first `F` marker of the page.
    let html = &html[html.find("<!--F ").unwrap_or(html.len())..];
    let mut notes = Vec::new();
    let mut open: Option<Comment<'_>> = None;
    for comment in comments(html) {
        match comment.tag {
            "F" => open = Some(comment),
            "/F" => {
                let entry = open.take().ok_or("a footnote marker closes nothing")?;
                let number: u32 = entry.kind.parse().map_err(|e| format!("footnote marker number {:?}: {e}", entry.kind))?;
                let (id, line) = ids.get(&number).cloned().ok_or_else(|| format!("footnote {number} not registered"))?;
                let own = entry.numbers.map(|(start, end)| Ok::<_, String>((byte_of(start, positions)?, byte_of(end, positions)?))).transpose()?;
                let at = own.or(line).ok_or("a footnote marker without its place")?;
                let place = places.place(at.0)?;
                let whole = (place.offset, utf16_here(at.1, positions)?);
                // What an include brought in stands at its line's start.
                let (start, end) = (whole.0, if own.is_some() { whole.1 } else { whole.0 });
                let text = utf16_markers(&html[entry.at.end..comment.at.start], positions)?;
                let held = comments(&text).filter_map(|c| c.numbers).reduce(|(first, last), (s, e)| (first.min(s), last.max(e)));
                let (key, span) = match syntax {
                    Syntax::AsciiDoc => (relative_key(&html[entry.at.start..comment.at.end]), held.map_or(whole, |(first, last)| (first.min(whole.0), last.max(whole.1)))),
                    // Of the text alone: words typed between it and its call change neither.
                    Syntax::Rst => {
                        let mut key = format!("{}\0", end - start);
                        let _ = write_from(&text, held.map_or(0, |(first, _)| first), &mut key);
                        (key, held.unwrap_or(whole))
                    }
                };
                notes.push(RawNote { number, id, html: text, key, start, end, place, included: own.is_none(), span });
            }
            _ => {}
        }
    }
    if open.is_some() {
        return Err("a footnote marker left open".into());
    }
    Ok(notes)
}

/// Lint of this parse. A problem in included content is shown on each line of
/// this document that includes the file it came through, once per line
/// (user decision 2026-12-04).
fn lint(source: &str, parsed: &acdc_parser::ParseResult) -> Vec<LintJson> {
    let report = acdc_lint::lint_parsed(source, parsed, &acdc_lint::LintOptions::new(Vec::new()));
    let mut out: Vec<LintJson> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for diagnostic in report.diagnostics() {
        let json = crate::lint_diag_to_json(diagnostic);
        let at = diagnostic.location().and_then(|at| at.location.start.include_line);
        let moved = match at {
            Some(line) => LintJson { line: usize::try_from(line).ok(), column: Some(1), ..json },
            None => json,
        };
        if seen.insert(moved.clone()) {
            out.push(moved);
        }
    }
    out
}

fn glyph_html(parsed: &acdc_parser::ParseResult, parser: OptionsBuilder<'static>) -> Result<String, String> {
    use acdc_converters_core::Converter as _;
    let converter = acdc_converters_html::Converter::new(
        acdc_converters_core::Options::builder().embedded(true).build(),
        parser,
    )
    .map_err(|e| e.to_string())?;
    converter
        .convert_to_string(
            parsed.document(),
            &acdc_converters_html::RenderOptions { embedded: true, glyph_export: true, ..Default::default() },
        )
        .map_err(|e| format!("render: {e}"))
}

/// `html` with every main-file marker's span counted as the tree counts: UTF-16 offsets of
/// the caller's text (the parser's own offsets count the text as read, lines trimmed).
///
/// # Errors
///
/// A marker counting a place this text has not.
fn utf16_markers(html: &str, positions: &acdc_parser::SourcePositions<'_>) -> Result<String, String> {
    let mut out = String::with_capacity(html.len());
    let mut last = 0;
    for c in comments(html) {
        let (Some((s, e)), None) = (c.numbers, c.chain) else { continue };
        out.push_str(&html[last..c.at.start]);
        last = c.at.end;
        let (s, e) = (utf16_of(s, positions)?, utf16_of(e, positions)?);
        if c.kind.is_empty() {
            let (space, field) = c.field_parts();
            out.push_str(&format!("<!--{} {s} {e}{space}{field}-->", c.tag));
        } else {
            out.push_str(&format!("<!--{} {} {s} {e}-->", c.tag, c.kind_token()));
        }
    }
    out.push_str(&html[last..]);
    Ok(out)
}

/// The input byte of a marker number as the converter writes it.
fn byte_of(number: usize, positions: &acdc_parser::SourcePositions<'_>) -> Result<usize, String> {
    positions.input_byte(number).ok_or_else(|| format!("a marker at {number}, which this text has not"))
}

/// The UTF-16 offset of a marker number as the converter writes it.
fn utf16_of(number: usize, positions: &acdc_parser::SourcePositions<'_>) -> Result<usize, String> {
    utf16_here(byte_of(number, positions)?, positions)
}

/// The UTF-16 offset of byte `at` of this text.
fn utf16_here(at: usize, positions: &acdc_parser::SourcePositions<'_>) -> Result<usize, String> {
    positions.utf16_at(at).ok_or_else(|| format!("byte {at}, which this text has not"))
}

fn base_frame(syntax: Syntax, doc_key: &str, tick: u32) -> Option<Frame> {
    FRAMES.with(|frames| frames.borrow().iter().find(|frame| frame.syntax == syntax && frame.doc_key == doc_key && frame.tick == tick).cloned())
}

fn remember(frame: Frame) {
    FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        frames.retain(|old| !(old.doc_key == frame.doc_key && old.tick == frame.tick));
        frames.push(frame);
        let excess = frames.len().saturating_sub(KEPT_FRAMES);
        frames.drain(..excess);
    });
}

/// For each new unit, the old unit it reuses: equal leading and trailing runs
/// first (as the page's `alignByKeys`), then, between them, an old unit with the
/// same key not reused yet.
fn align<K: PartialEq>(old: &[K], new: &[K]) -> Vec<Option<usize>> {
    let max = old.len().min(new.len());
    let before = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let after = (0..max - before)
        .take_while(|&k| old[old.len() - 1 - k] == new[new.len() - 1 - k])
        .count();
    let mut unused: Vec<usize> = (before..old.len() - after).collect();
    (0..new.len())
        .map(|i| {
            if i < before {
                Some(i)
            } else if i >= new.len() - after {
                Some(old.len() - (new.len() - i))
            } else {
                let at = unused.iter().position(|&o| old[o] == new[i])?;
                Some(unused.remove(at))
            }
        })
        .collect()
}

const LIST_KINDS: [&str; 4] = ["UnorderedList", "OrderedList", "DescriptionList", "CalloutList"];

/// One marker comment of the Glyph export: `<!--B Kind/page s e @chain-->` (`page`: the block
/// table's kind, none on a table cell), `<!--L s e-->`, `<!--T s e @chain field-->`,
/// `<!--I Kind s e-->`, `<!--H-->` and their closers.
struct Comment<'h> {
    at: std::ops::Range<usize>,
    tag: &'h str,
    kind: &'h str,
    page: Option<&'h str>,
    /// Its place in this file: none for what an include brought in, whose numbers count another.
    numbers: Option<(usize, usize)>,
    chain: Option<&'h str>,
    /// The field a text run draws (`RunField`): for the page alone, handed on as written.
    field: Option<&'h str>,
}

impl Comment<'_> {
    /// The kind as the marker writes it: `Kind/page`.
    fn kind_token(&self) -> String {
        self.page.map_or_else(|| self.kind.to_string(), |page| format!("{}/{page}", self.kind))
    }
}

impl<'h> Comment<'h> {
    /// `kind_token` in its three parts, written in a row.
    fn kind_parts(&self) -> (&'h str, &'static str, &'h str) {
        self.page.map_or((self.kind, "", ""), |page| (self.kind, "/", page))
    }

    /// ` field`, or nothing, in two parts written in a row.
    fn field_parts(&self) -> (&'static str, &'h str) {
        self.field.map_or(("", ""), |field| (" ", field))
    }
}

fn comments(html: &str) -> impl Iterator<Item = Comment<'_>> + '_ {
    let mut from = 0;
    std::iter::from_fn(move || {
        loop {
            let bytes = html.as_bytes();
            let open = from + bytes.get(from..)?.windows(4).position(|w| w == b"<!--")?;
            let close = open + bytes.get(open..)?.windows(3).position(|w| w == b"-->")? + 3;
            from = close;
            let body = html.get(open + 4..close - 3)?;
            let mut parts = body.split(' ');
            let tag = parts.next()?;
            if !matches!(tag, "B" | "L" | "T" | "I" | "H" | "F" | "/B" | "/L" | "/T" | "/I" | "/H" | "/F") {
                continue;
            }
            let token = if matches!(tag, "B" | "I" | "F") { parts.next().unwrap_or("") } else { "" };
            let (kind, page) = token.split_once('/').map_or((token, None), |(kind, page)| (kind, Some(page)));
            let numbers = match (parts.next().map(str::parse), parts.next().map(str::parse)) {
                (Some(Ok(s)), Some(Ok(e))) => Some((s, e)),
                _ => None,
            };
            let next = parts.next();
            let chain = next.and_then(|c| c.strip_prefix('@'));
            let field = if chain.is_some() { parts.next() } else { next };
            return Some(Comment { at: open..close, tag, kind, page, numbers: numbers.filter(|_| chain.is_none()), chain, field });
        }
    })
}

/// A block or item marker pair and the markers nested in it.
struct Marked<'h> {
    open: Comment<'h>,
    close: std::ops::Range<usize>,
    children: Vec<Marked<'h>>,
}

/// The block and item markers as a tree, and the header's span.
fn marked_tree(html: &str) -> Result<(Option<std::ops::Range<usize>>, Vec<Marked<'_>>), String> {
    let mut stack: Vec<(Comment<'_>, Vec<Marked<'_>>)> = Vec::new();
    let mut top = Vec::new();
    let mut header_open = None;
    let mut header = None;
    let mut text_depth: Vec<&str> = Vec::new();
    for comment in comments(html) {
        match comment.tag {
            "B" | "L" => stack.push((comment, Vec::new())),
            "/B" | "/L" => {
                let (open, children) = stack.pop().ok_or("a block marker closes nothing")?;
                if open.tag != &comment.tag[1..] {
                    return Err(format!("{} closed by {}", open.tag, comment.tag));
                }
                let node = Marked { open, close: comment.at, children };
                match stack.last_mut() {
                    Some((_, siblings)) => siblings.push(node),
                    None => top.push(node),
                }
            }
            "H" => header_open = Some(comment.at.start),
            "/H" => header = header_open.take().map(|start| start..comment.at.end),
            "T" | "I" | "F" => text_depth.push(comment.tag),
            _ => {
                if text_depth.pop() != Some(&comment.tag[1..]) {
                    return Err(format!("{} closes nothing", comment.tag));
                }
            }
        }
    }
    if !stack.is_empty() || !text_depth.is_empty() || header_open.is_some() {
        return Err("markers left open".into());
    }
    Ok((header, top))
}

/// Where a serialized position stands in the caller's text.
struct Places<'a> {
    source: &'a str,
    positions: &'a acdc_parser::SourcePositions<'a>,
}

impl Places<'_> {
    /// The UTF-16 offset of a position: its own, or for included content its include
    /// line's first character (`end`: its last), where what the include brought in stands.
    fn offset(&self, position: &Value, end: bool) -> Option<u64> {
        let Some(line) = position.get("includeLine").and_then(Value::as_u64) else {
            return position_offset(position, self.positions);
        };
        let line = usize::try_from(line).ok()?;
        let column = if end { self.source.lines().nth(line.checked_sub(1)?)?.trim_end().chars().count() } else { 1 };
        self.positions.utf16(line, column).and_then(|n| u64::try_from(n).ok())
    }

    /// Where byte `at` stands.
    ///
    /// # Errors
    ///
    /// A byte that is no place of this text.
    fn place(&self, at: usize) -> Result<Place, String> {
        let offset = utf16_here(at, self.positions)?;
        let line_start = self.source[..at].rfind('\n').map_or(0, |n| n + 1);
        Ok(Place { offset, line: self.positions.line_of(at), column: self.source[line_start..at].chars().count() + 1 })
    }

    /// The bytes of line `line`, the blanks at its end left out.
    fn line(&self, line: usize) -> Option<(usize, usize)> {
        let start = self.positions.byte(line, 0)?;
        let text = self.source.get(start..self.positions.byte(line + 1, 0).unwrap_or(self.source.len()))?;
        Some((start, start + text.trim_end().len()))
    }

    /// The bytes of this file what stands at `location` took in, end exclusive: from its start,
    /// or the line of the directive that began it, to its end. One another directive ends is
    /// taken up to that directive's line, where what else it brought in stands.
    fn taken(&self, location: &Value) -> Option<(usize, usize)> {
        let directive = |position: &Value| position.get("includeLine").and_then(Value::as_u64).and_then(|line| usize::try_from(line).ok());
        let (first, last) = (location.get(0)?, location.get(1)?);
        let own = |position: &Value| line_col(position).and_then(|(line, col)| Some((self.positions.byte(line, col)?, col)));
        let (start, least) = match directive(first) {
            Some(line) => self.line(line)?,
            None => own(first).map(|(at, _)| (at, at))?,
        };
        let end = match directive(last) {
            Some(line) => self.line(line)?.0,
            None => {
                let (at, col) = own(last)?;
                at + if col == 0 { 0 } else { self.source.get(at..)?.chars().next().map_or(0, char::len_utf8) }
            }
        };
        Some((start, end.max(least)))
    }
}

/// A position's line and column in this file; `None` in an included one.
/// Every place `tree` names in this text (UTF-16), in order: a position with no `file`.
fn tree_places(tree: &Value, positions: &acdc_parser::SourcePositions<'_>) -> Vec<usize> {
    let mut out = Vec::new();
    let mut stack = vec![tree];
    while let Some(node) = stack.pop() {
        match node {
            Value::Array(items) => stack.extend(items.iter().rev()),
            Value::Object(map) if map.get("line").is_some_and(Value::is_number) && (map.contains_key("offset") || map.contains_key("col")) => {
                if !map.contains_key("file")
                    && let Some(at) = position_offset(node, positions).and_then(|at| usize::try_from(at).ok())
                {
                    out.push(at);
                }
            }
            Value::Object(map) => stack.extend(map.values().rev()),
            _ => {}
        }
    }
    out
}

/// The texts of the footnotes called in `tree`: rST writes them apart from their calls.
fn note_texts<'t>(tree: &'t Value, out: &mut Vec<&'t Value>) {
    match tree {
        Value::Array(items) => items.iter().for_each(|item| note_texts(item, out)),
        Value::Object(map) if map.get("name").and_then(Value::as_str) == Some("footnote") => out.extend(map.get("inlines")),
        Value::Object(map) => map.values().for_each(|value| note_texts(value, out)),
        _ => {}
    }
}

/// The footnote calls written in `tree`, in order. A title above a heading is its first block's
/// (`firstTitle`); an attribute drawn as a string (`alt`, `tooltip`) and a hidden
/// index term write no note.
fn note_calls(tree: &Value, positions: &acdc_parser::SourcePositions<'_>, out: &mut Vec<NoteCall>) {
    match tree {
        Value::Array(items) => items.iter().for_each(|item| note_calls(item, positions, out)),
        Value::Object(map) if map.get("name").and_then(Value::as_str) == Some("indexterm") && map.get("visible") == Some(&Value::Bool(false)) => {}
        Value::Object(map) => {
            if map.get("name").and_then(Value::as_str) == Some("footnote")
                && let Some(number) = map.get("number").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok())
            {
                let defines = map.get("inlines").and_then(Value::as_array).is_some_and(|text| !text.is_empty());
                out.push(NoteCall { number, at: map.get("location").and_then(|l| location_start(l, positions)), defines });
            }
            map.iter().filter(|(field, _)| !matches!(field.as_str(), "firstTitle" | "alt" | "tooltip")).for_each(|(_, value)| note_calls(value, positions, out));
        }
        _ => {}
    }
}

fn line_col(position: &Value) -> Option<(usize, usize)> {
    if position.get("file").is_some() {
        return None;
    }
    Some((usize::try_from(position.get("line")?.as_u64()?).ok()?, usize::try_from(position.get("col")?.as_u64()?).ok()?))
}

/// A position's UTF-16 `offset`, written or as the annotation writes it (`offset_at`).
fn position_offset(position: &Value, positions: &acdc_parser::SourcePositions<'_>) -> Option<u64> {
    if let Some(offset) = position.get("offset").and_then(Value::as_u64) {
        return Some(offset);
    }
    let (line, col) = line_col(position)?;
    positions.utf16(line, col).and_then(|n| u64::try_from(n).ok())
}

/// The UTF-16 offset a serialized location starts at, as the annotation writes it: a location of
/// nothing stands right after its end's character (`offset_empty_span`).
fn location_start(location: &Value, positions: &acdc_parser::SourcePositions<'_>) -> Option<usize> {
    let start = location.get(0)?;
    let empty = match (line_col(start), location.get(1).and_then(line_col)) {
        (Some(s), Some(e)) if e < s && start.get("offset").is_none() => positions.utf16_span(s, e).map(|span| span.start),
        _ => None,
    };
    empty.or_else(|| position_offset(start, positions).and_then(|n| usize::try_from(n).ok()))
}

/// The UTF-16 offset a serialized node starts at, and its include chain.
fn tree_start(tree: &Value, positions: &acdc_parser::SourcePositions<'_>) -> (Option<usize>, Vec<String>) {
    let location = tree.get("location");
    let chain = location
        .and_then(|l| l.get(0))
        .and_then(|s| s.get("file"))
        .and_then(Value::as_array)
        .map(|files| files.iter().filter_map(|f| f.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    (location.and_then(|l| location_start(l, positions)), chain)
}

fn decode_chain(chain: &str) -> Vec<String> {
    chain
        .split('>')
        .map(|target| target.replace("%20", " ").replace("%2D", "-").replace("%3E", ">").replace("%25", "%"))
        .collect()
}

/// The marker and the tree node it is paired with stand at the same place.
fn check_pair(marked: &Marked<'_>, tree: &Value, positions: &acdc_parser::SourcePositions<'_>) -> Result<(), String> {
    let (offset, chain) = tree_start(tree, positions);
    let marker_chain = marked.open.chain.map(decode_chain).unwrap_or_default();
    let same = if chain.is_empty() {
        marker_chain.is_empty() && offset.is_some() && offset == marked.open.numbers.map(|(s, _)| utf16_of(s, positions)).transpose()?
    } else {
        chain == marker_chain
    };
    if same {
        Ok(())
    } else {
        Err(format!(
            "marker {} {} {:?} does not pair with the tree node at {offset:?} chain {chain:?}",
            marked.open.tag, marked.open.kind, marked.open.numbers
        ))
    }
}

struct RawUnit {
    /// Its key, its seat, and the UTF-16 offset it starts at (`unit_start`).
    seen: Seen,
    /// As the converter drew it, but its first `written` bytes, written in UTF-16 offsets.
    html: String,
    written: usize,
    tree: Shape,
}

/// A unit's tree as the parser serialized it, annotated only once it is drawn.
enum Shape {
    Whole(Value),
    /// A section without its blocks, which ends at the last character of its own lines (`last`,
    /// its line and column), not where its blocks do.
    Heading { section: Value, last: Option<(usize, usize)> },
    /// A list's own fields, at the list's place, and one of its items. `located`: the unit stands
    /// at its item, the first taking the list's start.
    Item { list: Value, item: Value, first: bool, located: bool },
}

impl RawUnit {
    /// The unit's HTML and its annotated tree.
    fn drawn(self, annotations: &crate::Annotations<'_>, positions: &acdc_parser::SourcePositions<'_>) -> Result<(String, Value), String> {
        let tree = match self.tree {
            Shape::Whole(mut tree) => {
                annotations.annotate(&mut tree);
                tree
            }
            Shape::Heading { mut section, last } => {
                annotations.annotate(&mut section);
                let location = section.get_mut("location").and_then(Value::as_array_mut);
                if let Some([start, end]) = location.map(Vec::as_mut_slice)
                    && start.get("file").is_some()
                    && end.get("file").is_none()
                {
                    // Its lines are the included file's, though the page's own blocks end it.
                    end.clone_from(start);
                } else if let Some(last) = last
                    && let Some(end) = section.get_mut("location").and_then(|l| l.get_mut(1)).and_then(Value::as_object_mut)
                    && end.get("file").is_none()
                {
                    let (line, col) = last;
                    end.insert("line".into(), Value::from(line));
                    end.insert("col".into(), Value::from(col));
                    if let Some(offset) = positions.utf16(line, col).filter(|_| end.contains_key("offset")) {
                        end.insert("offset".into(), Value::from(offset));
                    }
                }
                section
            }
            Shape::Item { mut list, mut item, first, located } => {
                annotations.annotate(&mut list);
                annotations.annotate(&mut item);
                if located {
                    let from = if first { &list } else { &item };
                    let start = from.get("location").and_then(|l| l.get(0)).cloned().unwrap_or(Value::Null);
                    let end = item.get("location").and_then(|l| l.get(1)).cloned().unwrap_or(Value::Null);
                    if let Some(object) = list.as_object_mut() {
                        object.insert("location".into(), Value::Array(vec![start, end]));
                    }
                }
                if let Some(object) = list.as_object_mut() {
                    object.insert("items".into(), Value::Array(vec![item]));
                }
                list
            }
        };
        let html = format!("{}{}", &self.html[..self.written], utf16_markers(&self.html[self.written..], positions)?);
        Ok((html, tree))
    }
}

/// What every unit's key reads beside the unit itself.
struct Context<'a> {
    syntax: Syntax,
    annotations: &'a crate::Annotations<'a>,
    places: Places<'a>,
    /// The document without its blocks: its header and the attributes it sets.
    document: (u64, u64),
    /// Each attribute entry so far, in order: what a unit reads where it stands.
    attributes: (u64, u64),
    /// How many keys this composition made.
    keyed: usize,
}

impl Context<'_> {
    /// The unit `digest` read and `html` draws, keyed where it stands.
    fn unit(&mut self, digest: &Digest<'_>, html: String, written: usize, found: &Found, at: Option<usize>, tree: Shape) -> Result<RawUnit, String> {
        let before = self.attributes;
        let (seat, reach) = (found.seat, found.reach);
        let key = self.key(digest, &html, seat.range.0..reach.max(seat.range.0))?;
        let positions = self.places.positions;
        // No `start`: the unit has no mark of its own. A mark this text has not is an error.
        let start = at.map(|at| utf16_here(at, positions)).transpose()?;
        let place = self.places.place(at.unwrap_or(seat.range.0))?;
        let own = utf16_here(seat.range.0, positions)?..utf16_here(reach.max(seat.range.0), positions)?;
        let values: Vec<&Value> = match &tree {
            Shape::Whole(node) => vec![node],
            Shape::Heading { section, .. } => vec![section],
            Shape::Item { list, item, .. } => vec![list, item],
        };
        let mut drawn_from = Vec::new();
        let mut notes = Vec::new();
        for node in values {
            note_calls(node, positions, &mut notes);
            if start.is_none() {
                drawn_from.push(node);
            }
            self.annotations.provenance_places(node, &mut drawn_from);
            if self.syntax == Syntax::Rst {
                note_texts(node, &mut drawn_from);
            }
        }
        // What `written` covers is counted in UTF-16 already.
        let numbered = comments(&html)
            .filter_map(|c| c.numbers.map(|(s, e)| if c.at.start < written { Ok((c, (s, e))) } else { Ok((c, (utf16_of(s, positions)?, utf16_of(e, positions)?))) }))
            .collect::<Result<Vec<_>, String>>()?;
        let foreign = numbered
            .iter()
            .flat_map(|&(_, (s, e))| [s, e])
            .chain(drawn_from.into_iter().flat_map(|node| tree_places(node, &positions)))
            .filter(|n| start.is_none() || *n < own.start || *n > own.end)
            .collect();
        let container = |c: &Comment<'_>| c.tag == "B" && (c.kind == "Section" || LIST_KINDS.contains(&c.kind));
        let marks = numbered
            .iter()
            .filter(|(c, _)| start.is_none() || !container(c))
            .fold(None, |span: Option<(usize, usize)>, &(_, (s, e))| Some(span.map_or((s.min(e), s.max(e)), |(a, b)| (a.min(s).min(e), b.max(s).max(e)))));
        Ok(RawUnit { seen: Seen { key, seat, before, facts: digest.facts(), sets: digest.sets_attributes, heading: false, list: None, start, place, notes, reach, foreign, directives: digest.directives.clone(), marks }, html, written, tree })
    }

    /// The key of the unit `digest` read and `html` draws: what it holds, the source lines its
    /// places name and the bytes `seat` (its start to its reach: a two-line title's underline and
    /// the blanks after it are named by none),
    /// the attributes in force where it stands, the document's own, and what acdc
    /// drew for it, its places aside (what the converter counts across the document, as an
    /// index term's anchor, is in no tree).
    ///
    /// # Errors
    ///
    /// Source its places or seat name that cannot be read: whether it changed is unknown.
    fn key(&mut self, digest: &Digest<'_>, html: &str, seat: std::ops::Range<usize>) -> Result<(u64, u64), String> {
        let source = self.places.source;
        let read = |at: std::ops::Range<usize>| source.get(at.clone()).ok_or_else(|| format!("a unit at bytes {at:?} of {}, which cannot be read", source.len()));
        self.keyed += 1;
        let own = digest.finish();
        let mut key = Digest::new(self.annotations);
        key.write_u64(own.0);
        key.write_u64(own.1);
        let _ = write_relative(html, &mut Hashing(&mut key));
        if let Some((first, last)) = digest.lines {
            let positions = self.places.positions;
            let from = positions.byte(first, 1).ok_or_else(|| format!("a unit on line {first}, which the text has not"))?;
            // The text ends with its last line.
            let to = positions.byte(last + 1, 1).unwrap_or(source.len());
            read(from..to)?.hash(&mut key);
        }
        read(seat)?.hash(&mut key);
        for (a, b) in [self.attributes, self.document] {
            key.write_u64(a);
            key.write_u64(b);
        }
        if digest.sets_attributes {
            let mut next = Digest::new(self.annotations);
            for n in [self.attributes.0, self.attributes.1, own.0, own.1] {
                next.write_u64(n);
            }
            self.attributes = next.finish();
        }
        Ok(key.finish())
    }
}

/// What decides how a unit is drawn, where it stands aside: its tree with each position of this
/// file left out, what the annotations write on its nodes (a caption's or a section's number, a
/// reference's text, the attributes a block reads where it stands), and the lines of this file
/// its positions stand on.
struct Digest<'a> {
    /// What is written, hashed once at the end: many small writes cost more than one long one.
    bytes: Vec<u8>,
    annotations: &'a crate::Annotations<'a>,
    lines: Option<(usize, usize)>,
    tracking: bool,
    sets_attributes: bool,
    /// What a unit elsewhere reads of it, places aside, in order: an attribute entry, an id or
    /// anchor, a section's or an id'd block's title, that a block is titled (numbered), a
    /// footnote, an index term, included content.
    facts: Vec<u64>,
    /// `Seen::directives`.
    directives: Vec<usize>,
}

impl std::hash::Hasher for Digest<'_> {
    fn write(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn finish(&self) -> u64 {
        Digest::finish(self).0
    }
}

impl<'a> Digest<'a> {
    fn new(annotations: &'a crate::Annotations<'a>) -> Self {
        Self { bytes: Vec::new(), annotations, lines: None, tracking: true, sets_attributes: false, facts: Vec::new(), directives: Vec::new() }
    }

    /// The facts' own key; `None` when the unit holds none.
    fn facts(&self) -> Option<(u64, u64)> {
        (!self.facts.is_empty()).then(|| {
            let mut digest = Digest::new(self.annotations);
            for &fact in &self.facts {
                digest.write_u64(fact);
            }
            digest.finish()
        })
    }

    /// `values` of `map` (all but `skip` when `values` is empty) as one fact.
    fn fact(&mut self, map: &serde_json::Map<String, Value>, values: &[&str], skip: &[&str]) {
        let mut digest = Digest::new(self.annotations);
        digest.tracking = false;
        map.get("name").and_then(Value::as_str).hash(&mut digest);
        for (field, value) in map {
            if (values.is_empty() && !skip.contains(&field.as_str())) || values.contains(&field.as_str()) {
                field.hash(&mut digest);
                digest.value(value, false);
            }
        }
        let (first, second) = digest.finish();
        self.facts.extend([first, second]);
    }

    /// Two hashes of what was written, each of 64 bits.
    fn finish(&self) -> (u64, u64) {
        let mut first = std::collections::hash_map::DefaultHasher::new();
        let mut second = std::collections::hash_map::DefaultHasher::new();
        second.write_u8(0x5a);
        first.write(&self.bytes);
        second.write(&self.bytes);
        (first.finish(), second.finish())
    }

    fn line(&mut self, line: usize) {
        if self.tracking {
            self.lines = Some(self.lines.map_or((line, line), |(first, last)| (first.min(line), last.max(line))));
        }
    }

    fn value(&mut self, value: &Value, provenance: bool) {
        match value {
            Value::Null => self.write_u8(0),
            Value::Bool(b) => {
                self.write_u8(1);
                self.write_u8(u8::from(*b));
            }
            Value::Number(n) => {
                self.write_u8(2);
                match (n.as_u64(), n.as_i64()) {
                    (Some(u), _) => self.write_u64(u),
                    (None, Some(i)) => self.write_i64(i),
                    _ => self.write_u64(n.as_f64().map_or(0, f64::to_bits)),
                }
            }
            Value::String(s) => {
                self.write_u8(3);
                s.hash(self);
            }
            Value::Array(items) => {
                self.write_u8(4);
                self.write_usize(items.len());
                for item in items {
                    self.value(item, provenance);
                }
            }
            Value::Object(map) => self.object(map, provenance, true),
        }
    }

    /// `place_lines`: the node's own location counts toward its lines (a list's or a section's
    /// spans its items or blocks, which are units of their own).
    fn object(&mut self, map: &serde_json::Map<String, Value>, provenance: bool, place_lines: bool) {
        if map.get("file").is_none()
            && let (Some(line), Some(_)) = (map.get("line").and_then(Value::as_u64), map.get("col").and_then(Value::as_u64))
        {
            self.line(usize::try_from(line).unwrap_or(usize::MAX));
            self.write_u8(5);
            return;
        }
        self.write_u8(6);
        self.write_usize(map.len());
        let entry = map.get("type").and_then(Value::as_str) == Some("attribute");
        if entry {
            self.sets_attributes = true;
        }
        let filled_in = |map: &serde_json::Map<String, Value>, field: &str| match map.get(field) {
            None | Some(Value::Null) => false,
            Some(Value::Array(items)) => !items.is_empty(),
            Some(Value::String(s)) => !s.is_empty(),
            Some(Value::Object(fields)) => !fields.is_empty(),
            Some(_) => true,
        };
        let filled = |field: &str| filled_in(map, field);
        let identified = |map: &serde_json::Map<String, Value>| filled_in(map, "id") || filled_in(map, "anchors");
        match map.get("name").and_then(Value::as_str) {
            _ if entry => self.fact(map, &[], &[]),
            Some("anchor" | "indexterm" | "section") => self.fact(map, &[], &[]),
            Some("footnote") => self.fact(map, &[], &["inlines"]),
            _ if identified(map) || map.get("metadata").and_then(Value::as_object).is_some_and(identified) => self.fact(map, &["id", "anchors", "title", "metadata"], &[]),
            _ if filled("title") => self.fact(map, &["name", "metadata"], &[]),
            _ => {}
        }
        if filled("file") || filled("includeLine") {
            self.fact(map, &["file"], &[]);
            self.directives.extend(map.get("includeLine").and_then(Value::as_u64).and_then(|line| usize::try_from(line).ok()));
        }
        // A directive's line is compared apart (`Seen::directives`): what is read after this node, or
        // of the whole document, does not depend on it.
        for (field, value) in map.iter().filter(|(field, _)| *field != "includeLine") {
            field.hash(self);
            if field == "location" && !place_lines {
                let tracking = std::mem::replace(&mut self.tracking, false);
                self.value(value, provenance);
                self.tracking = tracking;
            } else {
                self.value(value, provenance && field != "autoText");
            }
        }
        if let Some(key) = crate::json_span_key(map.get("location")) {
            self.annotated(&key, map, provenance);
        }
    }

    /// What `annotate_early` and `annotate_late` write on this node, places aside.
    fn annotated(&mut self, key: &crate::SpanKey, map: &serde_json::Map<String, Value>, provenance: bool) {
        if !self.annotations.noted.contains(key) {
            return;
        }
        let tracking = std::mem::replace(&mut self.tracking, false);
        let annotations = self.annotations;
        let found = &annotations.provenance;
        let name = map.get("name").and_then(Value::as_str);
        let block = map.get("type").and_then(Value::as_str) == Some("block");
        if provenance {
            if name == Some("xref")
                && let Some((form, target, location)) = found.xrefs.get(key)
            {
                self.write_u8(10);
                self.value(&serde_json::to_value(form).unwrap_or_default(), false);
                target.hash(self);
                self.value(location, false);
                if let Some(text) = found.auto_texts.get(key) {
                    self.write_u8(11);
                    self.value(text, false);
                }
            }
            if let Some(location) = found.attribute_lists.get(key) {
                self.write_u8(12);
                self.value(location, false);
            }
            if name == Some("ref")
                && let Some(location) = found.link_targets.get(key)
            {
                self.write_u8(13);
                self.value(location, false);
            }
            if found.hidden_schemes.contains(key) {
                self.write_u8(14);
            }
        }
        if block {
            for (k, (_, values)) in annotations.blocks.iter().enumerate() {
                if let Some(value) = values.get(key) {
                    self.write_usize(20 + k);
                    value.hash(self);
                }
            }
        }
        if let Some(cut) = annotations.guards.get(key) {
            self.write_u8(30);
            cut.hash(self);
        }
        if matches!(name, Some("image" | "audio" | "video"))
            && let Some(media) = annotations.media.get(key)
        {
            self.write_u8(31);
            self.value(media, false);
        }
        if block
            && name != Some("document")
            && let Some(marker) = annotations.markers.get(key)
        {
            self.write_u8(32);
            self.value(marker, false);
        }
        if !block && annotations.attribute_references.contains(key) {
            self.write_u8(33);
        }
        if block {
            if let Some((cells, format, separator, missing_lead)) = annotations.cells.get(key) {
                self.write_u8(40);
                for (location, spec, text, style, taken, line_field) in cells {
                    for value in [location, spec, style, taken, line_field] {
                        self.value(value, false);
                    }
                    text.hash(self);
                }
                format.hash(self);
                separator.hash(self);
                missing_lead.hash(self);
            }
            if let Some(attributes) = annotations.doc_attrs.get(key) {
                self.write_u8(41);
                self.value(attributes, false);
            }
        }
        self.tracking = tracking;
    }
}

/// `value[key]` taken out as an array, an empty one left in its place.
#[cfg(test)]
fn taken_array(value: &mut Value, key: &str) -> Vec<Value> {
    match value.get_mut(key).map(Value::take) {
        Some(Value::Array(items)) => {
            value[key] = Value::Array(Vec::new());
            items
        }
        _ => Vec::new(),
    }
}

/// Which part of its node a unit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Part {
    /// A section's heading, its blocks units of their own.
    Heading,
    /// An item of a list, each item a unit.
    Item(usize),
    Whole,
}

/// The parse's blocks as trees, each serialized the first time a step reads it: a section holds a
/// null for each of its blocks until that block is read.
struct Tree<'d> {
    document: acdc_parser::ast::DocumentRef<'d>,
    blocks: Vec<Value>,
    made: usize,
}

/// A node serialized, and how many nodes that took: a list counts each of its items.
fn tree_of(node: Option<impl serde::Serialize>) -> Result<(Value, usize), String> {
    let node = node.ok_or("a path past the parse's blocks")?;
    let value = acdc_parser::with_include_lines(|| serde_json::to_value(node)).map_err(|e| format!("serialize block: {e}"))?;
    let items = value.get("items").and_then(Value::as_array).map_or(0, Vec::len);
    Ok((value, 1 + items))
}

impl<'d> Tree<'d> {
    fn new(document: acdc_parser::ast::DocumentRef<'d>) -> Self {
        Self { document, blocks: vec![Value::Null; document.block_count()], made: 0 }
    }

    fn section(&self, path: &[usize]) -> Result<Option<acdc_parser::ast::SectionRef<'d>>, String> {
        let Some((&first, rest)) = path.split_first() else { return Ok(None) };
        let mut block = self.document.block(first).ok_or("a path past the parse's blocks")?;
        for &i in rest {
            let acdc_parser::ast::BlockKind::Section(section) = block.kind() else { return Err("a path through a block that is no section".into()) };
            block = section.block(i).ok_or("a path past a section's blocks")?;
        }
        Ok(match block.kind() {
            acdc_parser::ast::BlockKind::Section(section) => Some(section),
            _ => None,
        })
    }

    /// The `location` of the tree at `path`; a failure to read it kept in `failed`.
    fn location(&mut self, path: &[usize], failed: &mut Option<String>) -> Option<Value> {
        match self.at(path) {
            Ok(node) => node.get("location").cloned(),
            Err(error) => {
                *failed = Some(error);
                None
            }
        }
    }

    /// How many blocks the node at `path` holds: the document's at the root.
    fn count(&self, path: &[usize]) -> Result<usize, String> {
        Ok(if path.is_empty() { self.blocks.len() } else { self.section(path)?.map_or(0, acdc_parser::ast::SectionRef::block_count) })
    }

    /// The tree at `path`, each node on the way read.
    fn at(&mut self, path: &[usize]) -> Result<&mut Value, String> {
        let (&first, rest) = path.split_first().ok_or("a unit with no path")?;
        let document = self.document;
        let mut node = self.blocks.get_mut(first).ok_or("a path past the tree")?;
        if node.is_null() {
            let (value, made) = tree_of(document.block_shallow(first))?;
            *node = value;
            self.made += made;
        }
        let mut block = document.block(first).ok_or("a path past the parse's blocks")?;
        for &i in rest {
            let acdc_parser::ast::BlockKind::Section(section) = block.kind() else { return Err("a path through a block that is no section".into()) };
            node = node.get_mut("blocks").and_then(|b| b.get_mut(i)).ok_or("a path past a section's tree")?;
            if node.is_null() {
                let (value, made) = tree_of(section.block_shallow(i))?;
                *node = value;
                self.made += made;
            }
            block = section.block(i).ok_or("a path past a section's blocks")?;
        }
        Ok(node)
    }
}

/// A unit of the parse, found by where it stands: the blocks leading to its node (`blocks`, then
/// a section's `blocks`), and which part of that node it is.
#[derive(Debug)]
struct Found {
    path: Vec<usize>,
    part: Part,
    seat: Seat,
    /// `Seen::reach`, once every unit after it is found (`reach_to`).
    reach: usize,
}

/// Each unit's reach: the start of the next unit that starts after it (units of one include line
/// share theirs), `end` after the last.
fn reach_to(found: &mut [Found], end: usize) {
    let (mut next, mut group, mut group_next) = (end, usize::MAX, end);
    for unit in found.iter_mut().rev() {
        if unit.seat.range.0 != group {
            group = unit.seat.range.0;
            group_next = next;
        }
        unit.reach = group_next.max(unit.seat.range.1);
        next = unit.seat.range.0;
    }
}

/// The units that start within `from..=to`, in order.
struct Walk<'p> {
    places: &'p Places<'p>,
    from: usize,
    to: usize,
    path: Vec<usize>,
    out: Vec<Found>,
    /// A unit with no place in this file nor an include line: no seat, so no next keystroke
    /// composes only its edit.
    unplaced: bool,
}

impl Walk<'_> {
    fn every(&self) -> bool {
        self.from == 0 && self.to == usize::MAX
    }

    /// The bytes of the caller's text a node took in, end exclusive (`Places::taken`).
    /// `location` reads the node's tree `location`, needed only where an include may have brought in
    /// one of its ends (`glyph_markers` `write_place`).
    /// A marker counting a place this text has not has no span; `utf16_markers` refuses it.
    fn span(&mut self, node: &Marked<'_>, location: &mut dyn FnMut() -> Option<Value>) -> Option<(usize, usize)> {
        let places = self.places;
        let mut include_line = |end: usize| places.line(usize::try_from(location()?.get(end)?.get("includeLine")?.as_u64()?).ok()?);
        let own = match node.open.numbers {
            Some((s, e)) => places.positions.input_byte(s).zip(places.positions.input_byte(e)).map(|(start, last)| {
                let end = if e < s { start } else { last + places.source.get(last..).and_then(|rest| rest.chars().next()).map_or(0, char::len_utf8) };
                let included = (e == s).then(|| include_line(1)).flatten().map_or(0, |(_, end)| end);
                (start, end.max(start).max(included))
            }),
            None => location().and_then(|location| places.taken(&location)),
        };
        if own.is_none() && self.every() {
            self.unplaced = true;
            return Some((0, 0));
        }
        own
    }

    /// The nodes of `0..n` that may hold a unit starting within the window; `None` when a span
    /// is unknown.
    fn between(&mut self, n: usize, mut span: impl FnMut(&mut Self, usize) -> Option<(usize, usize)>) -> Option<(usize, usize)> {
        if self.every() {
            return Some((0, n));
        }
        let (from, to) = (self.from, self.to);
        let mut first = |walk: &mut Self, before: &dyn Fn((usize, usize)) -> bool| -> Option<usize> {
            let (mut lo, mut hi) = (0, n);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if before(span(walk, mid)?) {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            Some(lo)
        };
        let lo = first(self, &|(s, e)| e <= from && s < from)?;
        let hi = first(self, &|(s, _)| s <= to)?;
        Some((lo, hi.max(lo)))
    }

    /// `seat` taken when it starts within the window; `false` when it stands across the
    /// window's start, which no unit of the frame it is compared with does.
    fn take(&mut self, seat: Seat, part: Part) -> bool {
        if (self.from..=self.to).contains(&seat.range.0) {
            self.out.push(Found { path: self.path.clone(), part, seat, reach: seat.range.1 });
            true
        } else {
            !(seat.range.0 < self.from && seat.range.1 > self.from)
        }
    }

    /// Every unit of `marked`, paired with `tree`, that starts within the window; `Ok(false)`
    /// when one cannot be placed or stands across its start.
    fn window(&mut self, marked: &[Marked<'_>], tree: &mut Tree<'_>) -> Result<bool, String> {
        let count = tree.count(&self.path)?;
        if marked.len() != count {
            return Err(format!("{} block markers for {} tree blocks", marked.len(), count));
        }
        let mut failed = None;
        let base = self.path.clone();
        let range = self.between(marked.len(), |walk, i| walk.span(&marked[i], &mut || tree.location(&[base.as_slice(), &[i]].concat(), &mut failed)));
        if let Some(error) = failed {
            return Err(error);
        }
        let Some((lo, hi)) = range else { return Ok(false) };
        for i in lo..hi {
            let node = &marked[i];
            let path = [base.as_slice(), &[i]].concat();
            let mut failed = None;
            let whole = self.span(node, &mut || tree.location(&path, &mut failed));
            if let Some(error) = failed {
                return Err(error);
            }
            let Some(whole) = whole else { return Ok(false) };
            self.path.push(i);
            let fine = if node.open.kind == "Section" {
                let end = match (node.children.first(), tree.count(&path)? > 0) {
                    (Some(child), true) => {
                        let mut failed = None;
                        let first = [path.as_slice(), &[0]].concat();
                        let span = self.span(child, &mut || tree.location(&first, &mut failed));
                        if let Some(error) = failed {
                            return Err(error);
                        }
                        span.map(|(start, _)| self.places.source.get(..start).map_or(start, |s| s.trim_end().len()))
                    }
                    _ => Some(whole.1),
                };
                match end {
                    Some(end) => self.take(Seat { range: (whole.0, end.max(whole.0)), item: None }, Part::Heading) && self.window(&node.children, tree)?,
                    None => false,
                }
            } else if LIST_KINDS.contains(&node.open.kind) && !node.children.is_empty() {
                let block = tree.at(&path)?;
                let items = block.get("items").and_then(Value::as_array).map_or(&[][..], Vec::as_slice);
                if node.children.len() != items.len() || node.children.iter().any(|item| item.open.tag != "L") {
                    return Err(format!("{} item markers for {} tree items", node.children.len(), items.len()));
                }
                let item_span = |walk: &mut Self, k: usize| walk.span(&node.children[k], &mut || items[k].get("location").cloned()).map(|(s, e)| (if k == 0 { whole.0 } else { s }, e));
                match self.between(items.len(), item_span) {
                    Some((lo, hi)) => (lo..hi).all(|k| item_span(self, k).is_some_and(|range| self.take(Seat { range, item: Some((whole.0, k)) }, Part::Item(k)))),
                    None => false,
                }
            } else {
                self.take(Seat { range: whole, item: None }, Part::Whole)
            };
            self.path.pop();
            if !fine {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// The marker and tree node at `path`.
fn located<'m, 'h, 'b>(marked: &'m [Marked<'h>], tree: &'b mut Tree<'_>, path: &[usize]) -> Result<(&'m Marked<'h>, &'b mut Value), String> {
    Ok((located_marker(marked, path)?, tree.at(path)?))
}

/// The marker at `path`.
fn located_marker<'m, 'h>(marked: &'m [Marked<'h>], path: &[usize]) -> Result<&'m Marked<'h>, String> {
    let (&first, rest) = path.split_first().ok_or("a unit with no path")?;
    let mut node = marked.get(first).ok_or("a path past the blocks")?;
    for &i in rest {
        node = node.children.get(i).ok_or("a path past a section's blocks")?;
    }
    Ok(node)
}

/// `value` without `field`'s contents (an empty array in their place).
fn emptied(value: &Value, field: &str) -> Value {
    match value {
        Value::Object(map) => Value::Object(map.iter().map(|(k, v)| (k.clone(), if k == field { Value::Array(Vec::new()) } else { v.clone() })).collect()),
        other => other.clone(),
    }
}

/// The unit `found` names, keyed where it stands. Each unit takes its own tree node (`own`; else
/// a copy): a section's heading unit its section without its blocks, a list item's unit its list
/// holding that item alone.
fn build(found: &Found, marked: &[Marked<'_>], tree: &mut Tree<'_>, html: &str, context: &mut Context<'_>, own: bool) -> Result<RawUnit, String> {
    let positions = context.places.positions;
    if matches!(found.part, Part::Heading) && tree.count(&found.path)? > 0 {
        tree.at(&[found.path.as_slice(), &[0]].concat())?;
    }
    let (node, block) = located(marked, tree, &found.path)?;
    check_pair(node, block, positions)?;
    match found.part {
        Part::Heading => {
            let heading_end = node.children.first().map_or(node.close.start, |child| child.open.at.start);
            let mut heading = emptied(block, "blocks");
            // A title written above the heading is its first block's (asciidoctor `next_section`):
            // the heading's unit keeps where it is written.
            if let (Some(title), Some(object)) = (block.get("blocks").and_then(|b| b.get(0)).and_then(|child| child.get("title")).cloned(), heading.as_object_mut()) {
                object.insert("firstTitle".to_string(), title);
            }
            let mut digest = Digest::new(context.annotations);
            if let Some(map) = heading.as_object() {
                digest.object(map, true, false);
            }
            if let Some((line, _)) = heading.get("location").and_then(|l| l.get(0)).and_then(line_col) {
                digest.line(line);
            }
            let drawn = format!("{}<!--/B-->", &html[node.open.at.start..heading_end]);
            let start = unit_byte(&heading, positions);
            let (from, to) = found.seat.range;
            let source = context.places.source;
            let last = source.get(from..to).and_then(|seat| seat.char_indices().next_back()).map(|(at, _)| from + at).map(|last| {
                let line = positions.line_of(last);
                let start = positions.byte(line, 1).unwrap_or(last).min(last);
                (line, source[start..last].chars().count() + 1)
            });
            let mut unit = context.unit(&digest, drawn, 0, found, start, Shape::Heading { section: heading, last })?;
            unit.seen.heading = true;
            Ok(unit)
        }
        Part::Item(k) => {
            let item = node.children.get(k).ok_or("an item past the list's markers")?;
            let slot = block.get_mut("items").and_then(|items| items.get_mut(k)).ok_or("an item past the list's tree")?;
            let item_tree = if own { slot.take() } else { slot.clone() };
            check_pair(item, &item_tree, positions)?;
            let list = emptied(block, "items");
            let head = &html[node.open.at.end..node.children[0].open.at.start];
            let tail = &html[node.children[node.children.len() - 1].close.end..node.close.end];
            let list_start = list.get("location").and_then(|l| l.get(0)).cloned();
            let mut open = html[node.open.at.clone()].to_string();
            let mut written = 0;
            // A unit stands at its item; the first takes the list's title and attribute lines.
            let item_place = item_tree.get("location").and_then(Value::as_array).filter(|_| node.open.chain.is_none());
            let located = item_place.is_some() && list_start.is_some();
            if let (Some(place), Some(list_start)) = (item_place, &list_start) {
                let start = if k == 0 { list_start } else { place.first().unwrap_or(&Value::Null) };
                let end = place.get(1).unwrap_or(&Value::Null);
                let (Some(s), Some(e)) = (context.places.offset(start, false), context.places.offset(end, true)) else {
                    return Err(format!("list item at {:?} without a place", item.open.numbers));
                };
                open = match html[item.open.at.clone()].strip_prefix("<!--L").filter(|_| k > 0 && item.open.chain.is_some()) {
                    // An item an include brought in: the place its own marker writes (`write_place`).
                    Some(written) => format!("<!--B {}{written}", node.open.kind_token()),
                    None => format!("<!--B {} {s} {e}-->", node.open.kind_token()),
                };
                written = open.len();
            }
            let mut digest = Digest::new(context.annotations);
            if let Some(map) = list.as_object() {
                digest.object(map, true, false);
            }
            // What the list draws around its items reads every item (a checklist's class).
            let _ = write_relative(head, &mut Hashing(&mut digest));
            let _ = write_relative(tail, &mut Hashing(&mut digest));
            let fields = digest.finish();
            if k == 0
                && let Some((line, _)) = list_start.as_ref().and_then(line_col)
            {
                digest.line(line);
            }
            digest.write_u8(u8::from(k == 0));
            digest.value(&item_tree, true);
            let drawn = format!("{open}{head}{}{tail}", &html[item.open.at.start..item.close.end]);
            let start = unit_byte(&item_tree, positions);
            let mut unit = context.unit(&digest, drawn, written, found, start, Shape::Item { list, item: item_tree, first: k == 0, located })?;
            unit.seen.list = Some(fields);
            Ok(unit)
        }
        Part::Whole => {
            let block = if own { block.take() } else { block.clone() };
            let mut digest = Digest::new(context.annotations);
            digest.value(&block, true);
            let drawn = html[node.open.at.start..node.close.end].to_string();
            let start = unit_byte(&block, positions);
            context.unit(&digest, drawn, 0, found, start, Shape::Whole(block))
        }
    }
}

/// What this parse read beside its tree, against which the frame's is compared.
struct Read<'r> {
    reach: &'r Reach,
    /// The block table as the change of the frame's.
    rows: &'r RowsDelta,
    lines: usize,
}

/// The rows the edit changed stand between line `first` and `last` (the frame's, this parse's);
/// every other row of the changed range stands as it was, in order, or holds the edit and only
/// its end moved with it (a section, a list).
fn rows_within(old: &[PageRow], new: &[PageRow], first: u32, last: (u32, u32), line_shift: isize) -> bool {
    let shift = i32::try_from(line_shift).unwrap_or(i32::MAX);
    let same = |o: &PageRow, n: &PageRow| {
        let mut moved = o.clone();
        moved.end = moved.end.saturating_add_signed(shift);
        o == n || moved == *n
    };
    let mut old = old.iter().filter(|o| !(o.start >= first && o.end <= last.0));
    let mut new = new.iter().filter(|n| !(n.start >= first && n.end <= last.1));
    loop {
        match (old.next(), new.next()) {
            (None, None) => return true,
            (Some(o), Some(n)) if same(o, n) => {}
            _ => return false,
        }
    }
}

/// The units of this parse that stand in place of the base frame's `at..at + gone`, every other
/// unit of the frame standing as it did, moved by the edit.
struct Near {
    edit: Edit,
    at: usize,
    gone: usize,
    units: Vec<RawUnit>,
}

/// Where this parse's units stand in place of the base frame's `a..b` (with the heading before
/// them when `heading`): `found`, between the units on either side, which stand where the frame
/// had them.
struct Window {
    edit: Edit,
    a: usize,
    b: usize,
    heading: bool,
    found: Vec<Found>,
}

/// The units the edit made are composed alone when no unit past them can read what it changed:
/// it touched no include or conditional directive nor counter reference nor the header, the block
/// table outside it is the frame's moved, and the units on either side of it stand where the frame
/// had them (here); the document's own key is the frame's, and what the units it touched hold that
/// another unit reads (`Digest::facts`) and the attribute entries in force past them are as they
/// were (`near_build`). `Err` names why the keystroke goes to the whole composition.
fn near_window(base: &Frame, edit: Edit, marked: &[Marked<'_>], html: &str, blocks: &mut Tree<'_>, places: &Places<'_>, parse: &Read<'_>) -> Result<Result<Window, &'static str>, String> {
    let old = &base.units;
    // A unit whose reach the edit meets, its own blanks after it included (D724).
    let mut a = old.partition_point(|u| u.reach < edit.at);
    let sideways = columns_moved(&base.text, places.source, edit);
    let b = old.partition_point(|u| u.seat.range.0 <= sideways);
    // The heading right before the edit reads the block after it: made again with it. An edit in
    // the reach of a heading past its own lines is right after it the same way.
    let past_own = old.get(a).is_some_and(|u| u.heading && u.seat.range.1 < edit.at);
    let heading = past_own || (a > 0 && old[a - 1].heading);
    // A line written right under a unit, no blank line between, may be one more line of it.
    let joins = |u: &Seen| {
        let gap: Vec<&str> = base.text[u.seat.range.1..edit.at].split('\n').collect();
        gap.len() < 3 || !gap[1..gap.len() - 1].iter().any(|line| line.trim().is_empty())
    };
    if !past_own && (heading || (a > 0 && a <= b && joins(&old[a - 1]))) {
        a -= 1;
        // What one include brought in starts on its line.
        while a > 0 && old[a - 1].seat.range.0 == old[a].seat.range.0 {
            a -= 1;
        }
    }
    // A title written above a heading goes down to the block after it (`near_build`): an edit at
    // the heading or under it moves that title's place in the block, made again with it.
    let b = if a < b && old[b - 1].heading { (b + 1).min(old.len()) } else { b };
    let refused = if !base.placed {
        Some("frame not placed")
    } else if old.first().is_none_or(|first| edit.at < first.seat.range.0) {
        // The document's attributes are the last value of each; the header's own lines are read
        // by every unit after them.
        Some("document header")
    } else if a > b {
        Some("between units")
    } else {
        base.reach.past(parse.reach, edit, &base.text, places.source)
    };
    if let Some(why) = refused {
        return Ok(Err(why));
    }
    // The units on either side, all that share the line of an include.
    let beside = |unit: Option<&Seen>, units: &mut dyn Iterator<Item = &Seen>| units.take_while(|u| unit.is_some_and(|unit| u.seat.range.0 == unit.seat.range.0)).map(|u| u.seat).collect::<Vec<_>>();
    let mut before_all = beside(a.checked_sub(1).map(|i| &old[i]), &mut old[..a].iter().rev());
    before_all.reverse();
    let after_all: Vec<Seat> = beside(old.get(b), &mut old[b..].iter()).into_iter().map(|seat| seat.moved(edit)).collect();
    let (before, after) = (before_all.first().copied(), after_all.first().copied());
    let from = before.map_or(0, |seat| seat.range.0);
    let mut walk = Walk { places, from, to: after.map_or(usize::MAX - 1, |seat| seat.range.0), path: Vec::new(), out: Vec::new(), unplaced: false };
    if !walk.window(marked, blocks)? {
        return Ok(Err("window"));
    }
    let mut found = walk.out;
    reach_to(&mut found, places.source.len());
    let seats = |found: &[Found]| found.iter().map(|f| f.seat).collect::<Vec<_>>();
    if found.get(..before_all.len()).map(seats).as_ref() != Some(&before_all) {
        return Ok(Err("unit before moved"));
    }
    found.drain(..before_all.len());
    let positions = places.positions;
    let line = |byte: usize| u32::try_from(positions.line_of(byte)).unwrap_or(u32::MAX);
    let line_shift = parse.lines.cast_signed() - base.lines.cast_signed();
    let last_new = after.map_or(u32::MAX, |seat| line(seat.range.0));
    let last_old = after.map_or(u32::MAX, |_| last_new.saturating_add_signed(i32::try_from(-line_shift).unwrap_or(i32::MIN)));
    let first_line = before.map_or(0, |seat| line(seat.range.0));
    if !rows_within(&base.rows[parse.rows.from..parse.rows.to], &parse.rows.rows, first_line, (last_old, last_new), line_shift) {
        return Ok(Err("rows outside"));
    }
    if let Some(after) = after {
        let Some(from) = found.len().checked_sub(after_all.len()).filter(|&from| seats(&found[from..]) == after_all) else { return Ok(Err("unit after moved")) };
        let last = found.swap_remove(from);
        found.truncate(from);
        // An item past the first draws its list's head where it stands from its item: an edit
        // between them moves a head with a place in it.
        if let (Part::Item(k), Some((list, _))) = (last.part, after.item)
            && k > 0
            && list < edit.at
        {
            let node = located_marker(marked, &last.path)?;
            let head = node.children.first().map_or(node.open.at.end..node.open.at.end, |item| node.open.at.end..item.open.at.start);
            if comments(&html[head]).any(|c| c.numbers.is_some() || c.chain.is_some()) {
                return Ok(Err("list head"));
            }
        }
    }
    Ok(Ok(Window { edit, a, b, heading, found }))
}

/// The units of `window`, keyed: `Err` names why the keystroke goes to the whole composition.
fn near_build(base: &Frame, window: Window, marked: &[Marked<'_>], blocks: &mut Tree<'_>, html: &str, context: &mut Context<'_>) -> Result<Result<Near, &'static str>, String> {
    let Window { edit, a, b, heading, found } = window;
    let old = &base.units;
    if base.document != context.document {
        return Ok(Err("document header"));
    }
    context.attributes = old.get(a).map_or(base.after, |u| u.before);
    let mut units = Vec::with_capacity(found.len());
    for found in &found {
        units.push(build(found, marked, blocks, html, context, false)?);
    }
    // A title written above a heading goes down to the first block of the section's tree, however
    // far: an edit at a heading is the whole's, but the heading only made again beside it.
    let widened = usize::from(heading);
    let at_heading = old[a + widened..b].iter().any(|u| u.heading) || units.iter().skip(widened).any(|u| u.seen.heading);
    let facts = |seen: &mut dyn Iterator<Item = &Seen>| seen.filter_map(|u| u.facts).collect::<Vec<_>>();
    if at_heading || facts(&mut old[a..b].iter()) != facts(&mut units.iter().map(|u| &u.seen)) || context.attributes != old.get(b).map_or(base.after, |u| u.before) {
        return Ok(Err("global facts"));
    }
    if heading && units.first().is_none_or(|u| !u.seen.heading) {
        return Ok(Err("heading gone"));
    }
    // A unit kept beside the window keeps its HTML, marked from its start: none of its marks may
    // stand across the edit from it, as a title written above a heading the edit moved (D725).
    let at16 = utf16_here(edit.at, context.places.positions)?;
    let old_end16 = at16 + base.text[edit.at..edit.old_end].encode_utf16().count();
    let across = old[..a].iter().any(|u| u.marks.is_some_and(|(_, last)| last >= at16)) || old[b..].iter().any(|u| u.marks.is_some_and(|(first, _)| first < old_end16));
    if across {
        return Ok(Err("marks across the edit"));
    }
    let lines = LinesMoved::of(edit, &base.text, context.places.source);
    if old[..a].iter().chain(&old[b..]).any(|u| lines.all(&u.directives).is_none()) {
        return Ok(Err("a directive beside replaced"));
    }
    // An item made again reads its list's own fields, as every item of that list beside it does.
    let beside = [a.checked_sub(1).map(|i| old[i].clone()), old.get(b).map(|u| u.clone().moved(edit))];
    let list_changed = |above: Option<&Seen>, below: Option<&Seen>| above.zip(below).is_some_and(|(above, below)| below.seat.continues(above.seat) && below.list != above.list);
    if list_changed(beside[0].as_ref(), units.first().map(|u| &u.seen)) || list_changed(units.last().map(|u| &u.seen), beside[1].as_ref()) {
        return Ok(Err("list fields"));
    }
    if !ordered(beside[..1].iter().flatten().chain(units.iter().map(|u| &u.seen)).chain(beside[1..].iter().flatten())) {
        return Ok(Err("seats unordered"));
    }
    Ok(Ok(Near { edit, at: a, gone: b - a, units }))
}

/// What the annotations of `window` are made for: its units' blocks (a heading's own, an item's
/// whole list), with the attributes in effect where the first stands, the header's and each entry
/// of a unit before it replayed. `Err` names why the keystroke goes to the whole composition.
fn scope_of<'d>(document: acdc_parser::ast::DocumentRef<'d>, base: &Frame, window: &Window, marked: &[Marked<'_>], blocks: &mut Tree<'_>, places: &Places<'_>) -> Result<Result<crate::Scope<'d>, &'static str>, String> {
    let block_at = |path: &[usize]| -> Result<acdc_parser::ast::BlockRef<'d>, String> {
        let (&first, rest) = path.split_first().ok_or("a unit with no path")?;
        let mut block = document.block(first).ok_or("a unit past the parse's blocks")?;
        for &i in rest {
            let acdc_parser::ast::BlockKind::Section(section) = block.kind() else { return Err("a unit's path through a block that is no section".into()) };
            block = section.block(i).ok_or("a unit past a section's blocks")?;
        }
        Ok(block)
    };
    let mut start = acdc_converters_core::TraversalContext::new(document.attributes());
    for setter in base.units[..window.a].iter().filter(|u| u.sets) {
        let at = setter.seat.range.0;
        let mut walk = Walk { places, from: at, to: at, path: Vec::new(), out: Vec::new(), unplaced: false };
        if !walk.window(marked, blocks)? {
            return Ok(Err("attributes before"));
        }
        let [Found { path, part: Part::Whole, seat, .. }] = walk.out.as_slice() else { return Ok(Err("attributes before")) };
        if *seat != setter.seat {
            return Ok(Err("attributes before"));
        }
        let _: Result<(), std::convert::Infallible> = acdc_converters_core::walk::walk_blocks(&mut start, [(block_at(path)?, true)], |_, _| Ok(()));
    }
    let mut roots = Vec::with_capacity(window.found.len());
    let mut list: Option<&[usize]> = None;
    for found in &window.found {
        let block = block_at(&found.path)?;
        match found.part {
            Part::Heading => roots.push((block, false)),
            Part::Whole => roots.push((block, true)),
            Part::Item(_) if list == Some(found.path.as_slice()) => {}
            Part::Item(_) => roots.push((block, true)),
        }
        list = matches!(found.part, Part::Item(_)).then_some(found.path.as_slice());
    }
    Ok(Ok(crate::Scope::Blocks { document, roots, start }))
}

/// Each include and conditional directive line of this file the preprocessor read.
fn directive_spans(parsed: &acdc_parser::ParseResult, positions: &acdc_parser::SourcePositions<'_>, length: usize) -> Vec<Mark> {
    let line = |(n, what): (usize, u64)| positions.byte(n, 1).map(|start| (start, positions.byte(n + 1, 1).unwrap_or(length), what));
    let includes = parsed.include_directives().iter().map(|d| (d.line, 0));
    let conditionals = parsed
        .conditionals()
        .filter(|c| c.source_file().is_none())
        .flat_map(|c| std::iter::once((c.start_line(), 1 + u64::from(c.is_active()))).chain(c.end_line().map(|n| (n, 3))));
    includes.chain(conditionals).filter_map(line).collect()
}

/// Each counter reference of this file.
fn counter_spans(parsed: &acdc_parser::ParseResult, positions: &acdc_parser::SourcePositions<'_>) -> Vec<Mark> {
    parsed
        .document()
        .counter_references()
        .filter(|at| at.start().include_chain().is_none())
        .filter_map(|at| {
            let point = |p: acdc_parser::ast::PositionRef<'_>| Some((usize::try_from(p.line()).ok()?, usize::try_from(p.column()).ok()?));
            positions.span(point(at.start())?, point(at.end())?)
        })
        .map(|span| (span.start, span.end, 0))
        .collect()
}

/// A unit's HTML with main-file marker positions relative to the unit's start, so text typed
/// before it leaves it equal. A section's or list's own marker carries no numbers: its end
/// moves with any change inside.
fn relative_key(html: &str) -> String {
    let mut key = String::with_capacity(html.len());
    let _ = write_relative(html, &mut key);
    key
}

/// `relative_key` written into `out`.
fn write_relative(html: &str, out: &mut impl std::fmt::Write) -> std::fmt::Result {
    let container = |c: &Comment<'_>| c.tag == "B" && (c.kind == "Section" || LIST_KINDS.contains(&c.kind));
    let first = |inside: bool| {
        let mut own = comments(html).filter(|c| inside || matches!(c.tag, "B" | "L" | "F") && (!container(c) || c.kind == "Section"));
        own.find_map(|c| c.numbers).map(|(s, _)| s)
    };
    // A unit an include began may hold only text of this file.
    let base = first(false).or_else(|| first(true)).unwrap_or(0);
    write_from(html, base, out)
}

/// `html` with its main-file marker positions counted from `base`.
fn write_from(html: &str, base: usize, out: &mut impl std::fmt::Write) -> std::fmt::Result {
    let container = |c: &Comment<'_>| c.tag == "B" && (c.kind == "Section" || LIST_KINDS.contains(&c.kind));
    let mut last = 0;
    for c in comments(html) {
        out.write_str(&html[last..c.at.start])?;
        last = c.at.end;
        match (c.numbers, c.chain, container(&c)) {
            (Some(_), None, true) => {
                let (k, slash, page) = c.kind_parts();
                write!(out, "<!--{} {k}{slash}{page}-->", c.tag)?;
            }
            (Some((s, e)), None, false) => {
                let ((k, slash, page), (space, field)) = (c.kind_parts(), c.field_parts());
                write!(out, "<!--{} {k}{slash}{page} {} {}{space}{field}-->", c.tag, s.wrapping_sub(base), e.wrapping_sub(base))?;
            }
            _ => out.write_str(&html[c.at.clone()])?,
        }
    }
    out.write_str(&html[last..])
}

/// A `fmt::Write` that hashes what is written.
struct Hashing<'h, H: std::hash::Hasher>(&'h mut H);

impl<H: std::hash::Hasher> std::fmt::Write for Hashing<'_, H> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.write(s.as_bytes());
        Ok(())
    }
}

/// The byte a unit starts at: its first item for a list, else its node; `None` for included
/// content. A node of nothing starts right after its end's character (`location_start`).
fn unit_byte(tree: &Value, positions: &acdc_parser::SourcePositions<'_>) -> Option<usize> {
    let location = tree.get("items").and_then(|items| items.get(0)).unwrap_or(tree).get("location")?;
    let start = line_col(location.get(0)?)?;
    match location.get(1).and_then(line_col) {
        Some(end) if end < start => positions.span(start, end).map(|span| span.start),
        _ => positions.byte(start.0, start.1),
    }
}

/// `unit_byte` in UTF-16.
#[cfg(test)]
fn unit_start(tree: &Value, positions: &acdc_parser::SourcePositions<'_>) -> Option<usize> {
    let node = tree.get("items").and_then(|items| items.get(0)).unwrap_or(tree);
    location_start(node.get("location")?, positions)
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use acdc_parser::Options;

    use super::*;

    type TestResult = Result<(), String>;

    /// A tree written with its places as `null`: an object with a numeric `offset` and `line` and
    /// no `file`, which moves with the unit (Glyph `movePlaces`).
    struct Placeless<'a>(&'a Value);

    impl serde::Serialize for Placeless<'_> {
        fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            use serde::ser::{SerializeMap as _, SerializeSeq as _};
            match self.0 {
                Value::Array(items) => {
                    let mut seq = serializer.serialize_seq(Some(items.len()))?;
                    for item in items {
                        seq.serialize_element(&Placeless(item))?;
                    }
                    seq.end()
                }
                Value::Object(map) if map.get("offset").is_some_and(Value::is_number) && map.get("line").is_some_and(Value::is_number) && !map.contains_key("file") => serializer.serialize_unit(),
                Value::Object(map) => {
                    let mut out = serializer.serialize_map(Some(map.len()))?;
                    for (field, value) in map {
                        out.serialize_entry(field, &Placeless(value))?;
                    }
                    out.end()
                }
                other => other.serialize(serializer),
            }
        }
    }

    /// A tree with its places left out, whole.
    /// Every place `tree` holds in the text, in order, as a UTF-16 offset.
    fn places(tree: &Value, positions: &acdc_parser::SourcePositions<'_>) -> Vec<Option<u64>> {
        let mut out = Vec::new();
        let mut stack = vec![tree];
        while let Some(node) = stack.pop() {
            match node {
                Value::Array(items) => stack.extend(items.iter().rev()),
                Value::Object(map) if map.get("line").is_some_and(Value::is_number) && (map.contains_key("offset") || map.contains_key("col")) => {
                    if !map.contains_key("file") {
                        out.push(position_offset(node, positions));
                    }
                }
                Value::Object(map) => stack.extend(map.values().rev()),
                _ => {}
            }
        }
        out
    }

    fn placeless(tree: &Value) -> Result<String, String> {
        serde_json::to_string(&Placeless(tree)).map_err(|e| e.to_string())
    }

    fn builder() -> OptionsBuilder<'static> {
        Options::builder().with_safe_mode(acdc_parser::SafeMode::Unsafe)
    }

    fn run(source: &str, key: &str, base: Option<u32>, tick: u32) -> Result<Composed, String> {
        compose(&ComposeInput { syntax: Syntax::AsciiDoc, source, file: None, files: None, doc_key: key, base_tick: base, tick }, builder())
    }

    /// A keystroke in a unit that holds what other units read composes only that unit while what
    /// they read (ids, anchors, an id'd block's or a section's title, footnotes in number and
    /// order, index terms, attribute entries) is as it was; when it changed, the whole.
    #[test]
    fn only_a_changed_global_fact_composes_the_whole() -> TestResult {
        let base = "= T\n\nIntro para.\n\nA para with a note.footnote:[The note.] More words.\n\n[[pid,Para ref]]Anchored para here.\n\n.Table title\n[#tid]\n|===\n| a\n|===\n\n.Plain title\n----\ncode\n----\n\n:shade: blue\n\nTerm ((alpha)) here.\n\n== Heading one\n\nBody text.\n\nSee <<tid>> and <<pid>> and <<_heading_one>>, {shade}.\n\n== Heading two\n\nLone body.\n\n== Heading three\n\nEnd.\n";
        let cases: [(&str, &str, Option<&str>); 17] = [
            ("More words", "More wordz", None),
            ("Lone body", "Lone bodx", None),
            ("The note.", "The notx.", None),
            ("Anchored", "Anchorex", None),
            ("| a", "| b", None),
            ("Plain title", "Plain titlx", None),
            ("code", "codx", None),
            ("Term", "Terx", None),
            ("Body text", "Body texx", None),
            ("More words.", "More footnote:[x] words.", Some("global facts")),
            ("Table title", "Table titlx", Some("global facts")),
            ("pid,Para ref", "pid,Para rex", Some("global facts")),
            ("[#tid]", "[#tix]", Some("global facts")),
            ("Heading one", "Heading onx", Some("global facts")),
            (":shade: blue", ":shade: bluf", Some("global facts")),
            ("((alpha))", "((alphb))", Some("global facts")),
            ("Intro para.", "Intro ((beta)) para.", Some("global facts")),
        ];
        let mut wrong = Vec::new();
        for (n, (from, to, expected)) in cases.into_iter().enumerate() {
            assert_eq!(base.matches(from).count(), 1, "fixture control: {from:?} once");
            let key = format!("facts-{n}");
            run(base, &key, None, 0)?;
            let after = base.replacen(from, to, 1);
            let composed = run(&after, &key, Some(0), 1)?;
            if composed.whole_because != expected {
                wrong.push(format!("{from:?} -> {to:?}: {:?}, expected {expected:?}", composed.whole_because));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        Ok(())
    }

    /// The focus driver's `bigAdocDoc(kb:)`.
    fn big_adoc_doc(kb: usize) -> String {
        let mut out = String::from("= zqadoc Large Note\n:product: Glyph\n:stem: latexmath\n\nThe note opens with {product}.\n");
        let mut i = 0usize;
        while out.len() < kb * 1000 {
            let back = if i == 0 { String::new() } else { format!(" See <<sec-{}>>.", i - 1) };
            let mark: String = i.to_string().chars().map(|d| char::from(b'a' + d.to_digit(10).unwrap_or(0) as u8)).collect();
            out += &format!(
                "\n[[sec-{i}]]\n== zqsec{i} Section {i}\n\nParagraph {i} with *bold*, _italic_, `code` and {{product}}.{back} Inline stem:[x^{{{}}} + y_{i}] here. Mark zqmark{mark}.\n\n* item {i} one\n* item {i} two\n\n[source,js]\n----\nconst value{i} = {i} * 2\n----\n\n[cols=\"1,1\"]\n|===\n| name {i} | value\n| row {i} | {}\n|===\n",
                i % 9 + 1,
                i * 3
            );
            i += 1;
        }
        out
    }

    /// What one ordinary keystroke costs past the parse does not grow with the document: every
    /// step's work on a document ten times as long is the same (plan doc
    /// 2026-12-08-adoc-keystroke-local-compose-zh.md).
    #[test]
    fn a_keystroke_works_the_same_on_a_document_ten_times_as_long() -> TestResult {
        // A list as long as the document is: ten times the items at ten times the size.
        let doc_of = |kb: usize| {
            let mut doc = big_adoc_doc(kb);
            doc += "\n== zqlist Long List\n\n";
            for k in 0..kb * 5 {
                doc += &format!("* entry {k} text\n");
            }
            doc
        };
        let in_paragraph = |doc: &str| -> Option<usize> { doc[doc.len() / 4..].find("Paragraph").map(|i| doc.len() / 4 + i) };
        let in_item = |doc: &str| -> Option<usize> {
            let items = doc.matches("* entry ").count();
            doc.find(&format!("* entry {} text", items / 2)).map(|i| i + 2)
        };
        let item_start = |doc: &str| in_item(doc).map(|at| at - 2);
        let item_end = |doc: &str| in_item(doc).and_then(|at| doc[at..].find('\n').map(|i| at + i));
        let paragraph_end = |doc: &str| in_paragraph(doc).and_then(|at| doc[at..].find('\n').map(|i| at + i));
        let cases: [(&str, &dyn Fn(&str) -> Option<usize>, &str); 7] = [
            ("paragraph", &in_paragraph, "x"),
            ("list item", &in_item, "x"),
            ("Return splitting a paragraph", &in_paragraph, "\n"),
            ("Return after a paragraph", &paragraph_end, "\n"),
            ("Return before a list item", &item_start, "\n"),
            ("Return continuing a list, a letter typed", &item_end, "\n* z"),
            ("Return ending a list item", &item_end, "\n"),
        ];
        let mut wrong = Vec::new();
        for (name, place, typed) in cases {
            let work_of = |kb: usize| -> Result<(Option<&'static str>, Vec<(&'static str, usize)>), String> {
                let doc = doc_of(kb);
                let key = format!("work-{name}-{kb}");
                run(&doc, &key, None, 1)?;
                let at = place(&doc).ok_or("no place for the edit")?;
                let edited = format!("{}{typed}{}", &doc[..at], &doc[at..]);
                let composed = run(&edited, &key, Some(1), 2)?;
                Ok((composed.whole_because, composed.work))
            };
            let ((whole_small, small), (whole_large, large)) = (work_of(20)?, work_of(200)?);
            assert!(!small.is_empty(), "fixture control: compose counts its work");
            if whole_small.is_some() || whole_large.is_some() {
                wrong.push(format!("{name}: composed whole: 20 kb {whole_small:?}, 200 kb {whole_large:?}"));
            } else if small != large {
                wrong.push(format!("{name}: 20 kb {small:?}\n{name}: 200 kb {large:?}"));
            }
        }
        assert!(wrong.is_empty(), "work per step differs:\n{}", wrong.join("\n"));
        Ok(())
    }

    #[test]
    #[ignore = "timing:cargo test --release -p acdc-glyph-wasm --lib compose_steps_of_one_keystroke -- --ignored --nocapture"]
    fn compose_steps_of_one_keystroke() -> TestResult {
        let doc = big_adoc_doc(1000);
        let first = run(&doc, "timing", None, 1)?;
        println!("open bytes:{} {:?}", doc.len(), first.ms);
        let at = doc.len() / 2;
        let at = doc[at..].find("Paragraph").map(|i| at + i).ok_or("no paragraph")?;
        let ticks: u32 = std::env::var("COMPOSE_TICKS").ok().and_then(|n| n.parse().ok()).unwrap_or(3);
        for tick in 2..2 + ticks {
            let edited = format!("{}{}{}", &doc[..at], "x".repeat(tick as usize - 1), &doc[at..]);
            let t0 = now_ms();
            let composed = run(&edited, "timing", Some(tick - 1), tick)?;
            let total = now_ms() - t0;
            let changed = composed.units.iter().filter(|u| matches!(u, Unit::Changed { .. })).count();
            println!("key tick:{tick} total:{total:.1} changed:{changed}/{} {:?}", composed.units.len(), composed.ms);
        }
        Ok(())
    }

    /// Each unit of a full frame: (key, html, tree).
    #[derive(Debug, Clone, PartialEq)]
    struct FullUnit {
        html: String,
        tree: Value,
    }

    fn full_units(composed: &Composed) -> Result<Vec<FullUnit>, String> {
        composed
            .units
            .iter()
            .map(|unit| match unit {
                Unit::Changed { tree, html, .. } => Ok(FullUnit { html: html.clone(), tree: tree.clone() }),
                Unit::Kept { .. } => Err("a full frame has a kept unit".to_string()),
            })
            .collect()
    }

    fn corpus() -> Vec<String> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../converters/html/tests/fixtures/source/html/embedded");
        let mut paths: Vec<_> = fs::read_dir(&dir)
            .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect())
            .unwrap_or_default();
        paths.retain(|p| p.extension().is_some_and(|e| e == "adoc"));
        paths.sort();
        let docs: Vec<String> = paths.iter().filter_map(|p| fs::read_to_string(p).ok()).collect();
        assert!(docs.len() > 400, "corpus: {}", docs.len());
        docs
    }

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self, below: usize) -> usize {
            self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
            usize::try_from(self.0 >> 33).unwrap_or(0) % below.max(1)
        }
    }

    fn line_starts(text: &str) -> Vec<usize> {
        std::iter::once(0).chain(text.match_indices('\n').map(|(i, _)| i + 1)).filter(|&i| i <= text.len()).collect()
    }

    /// How a piece of state acdc carries from one block to the next stays out of a local compose.
    enum Crosses {
        /// A local compose refuses with this reason when an edit could change it; each edit kind
        /// named here hits that refusal in `kept_plus_changed_equals_full`.
        Guard { refusal: &'static str, edits: &'static [&'static str] },
        /// It does not carry a value from one block into another block's drawing; why.
        Within(&'static str),
    }

    const HEADER: Crosses = Crosses::Guard { refusal: "document header", edits: &["replace char", "insert char"] };
    const ENTRIES: Crosses = Crosses::Guard { refusal: "global facts", edits: &["attribute entry"] };
    const SECTIONS: Crosses = Crosses::Guard { refusal: "global facts", edits: &["section"] };
    const TITLES: Crosses = Crosses::Guard { refusal: "global facts", edits: &["title"] };
    const FOOTNOTES: Crosses = Crosses::Guard { refusal: "global facts", edits: &["footnote"] };
    const INDEX: Crosses = Crosses::Guard { refusal: "global facts", edits: &["index term"] };
    const COUNTERS: Crosses = Crosses::Guard { refusal: "counters", edits: &["counter"] };
    const DIRECTIVES: Crosses = Crosses::Guard { refusal: "directives", edits: &["directive"] };
    const FENCES: Crosses = Crosses::Guard { refusal: "fence", edits: &["delimiter"] };
    const PLUMBING: Crosses = Crosses::Within("how the input, its options and its output are held");
    const INLINE: Crosses = Crosses::Within("one inline parse's own bookkeeping");
    const PLACES: Crosses = Crosses::Within("maps a block's own text back to the source");
    const NOT_DRAWN: Crosses = Crosses::Within("diagnostics, never drawn");

    /// Every field of acdc's parser, preprocessor and converter state, and every mutable local of
    /// the preprocessor's line loop.
    const CROSS_BLOCK_STATE: &[(&str, &str, Crosses)] = &[
        ("ParserState", "attribute_sources", PLACES),
        ("ParserState", "reference_text_sources", TITLES),
        ("ParserState", "reference_text_context", INLINE),
        ("ParserState", "document_attributes", ENTRIES),
        ("ParserState", "header_reftext_source", HEADER),
        ("ParserState", "body_reftext_source", ENTRIES),
        ("ParserState", "untitled_header_entries", HEADER),
        ("ParserState", "header_attributes", HEADER),
        ("ParserState", "header_definitions", HEADER),
        ("ParserState", "doctitle_entries", HEADER),
        ("ParserState", "derived_doctitle", HEADER),
        ("ParserState", "nested_parent_attributes", Crosses::Within("a table cell's document reads the block holding it")),
        ("ParserState", "hardbreaks", ENTRIES),
        ("ParserState", "empty_attribute_offsets", INLINE),
        ("ParserState", "attribute_value_ranges", INLINE),
        ("ParserState", "late_attribute_sources", INLINE),
        ("ParserState", "last_url_boundary", INLINE),
        ("ParserState", "line_map", PLACES),
        ("ParserState", "options", PLUMBING),
        ("ParserState", "input", PLUMBING),
        ("ParserState", "arena", PLUMBING),
        ("ParserState", "footnote_tracker", FOOTNOTES),
        ("ParserState", "counters", COUNTERS),
        ("ParserState", "origin", PLACES),
        ("ParserState", "xref_caption_label_snapshots", ENTRIES),
        ("ParserState", "toc_entries", SECTIONS),
        ("ParserState", "manname_from_section", SECTIONS),
        ("ParserState", "block_context", Crosses::Within("the block being read")),
        ("ParserState", "callout_list_offset", Crosses::Within("the callout list being read")),
        ("ParserState", "list_item_offset", Crosses::Within("the list item being read")),
        ("ParserState", "placeholder_lines", Crosses::Within("the list item being read")),
        ("ParserState", "pending_callouts", Crosses::Within("a callout list's warnings about the listing before it: diagnostics, never drawn")),
        ("ParserState", "current_file", PLACES),
        ("ParserState", "leveloffset_ranges", ENTRIES),
        ("ParserState", "leveloffset_scopes", ENTRIES),
        ("ParserState", "source_ranges", DIRECTIVES),
        ("ParserState", "text_gaps", PLACES),
        ("ParserState", "written_cells", PLACES),
        ("ParserState", "included_files", DIRECTIVES),
        ("ParserState", "warnings", NOT_DRAWN),
        ("ParserState", "warnings_start", NOT_DRAWN),
        ("ParserState", "quotes_only", INLINE),
        ("ParserState", "attribute_passthroughs", INLINE),
        ("ParserState", "resolved_reference_ranges", INLINE),
        ("ParserState", "passthrough_spans", INLINE),
        ("ParserState", "outer_constrained_delimiter", INLINE),
        ("ParserState", "scope", INLINE),
        ("ParserState", "inline_ctx", INLINE),
        ("ParserState", "next_at_sign_cache", INLINE),
        ("ParserState", "failed_link_target_range", INLINE),
        ("Counters", "taken", COUNTERS),
        ("Counters", "header", HEADER),
        ("Counters", "parse", COUNTERS),
        ("Counters", "convert", COUNTERS),
        ("Counters", "counters", COUNTERS),
        ("Counters", "context", Crosses::Within("whether a reference stands in the header, the body or a directive")),
        ("Counters", "references", COUNTERS),
        ("CommentScanner", "blocks", FENCES),
        ("CommentScanner", "prev_attaches", Crosses::Within("the line above, which a line written under it joins in the window")),
        ("CommentScanner", "setext", HEADER),
        ("CommentScanner", "compatibility_mode", HEADER),
        ("PreprocessorState", "input", PLUMBING),
        ("PreprocessorState", "output", PLUMBING),
        ("PreprocessorState", "borrowed_run", PLUMBING),
        ("PreprocessorState", "byte_offset", PLACES),
        ("PreprocessorState", "leveloffset_ranges", ENTRIES),
        ("PreprocessorState", "leveloffset_scopes", ENTRIES),
        ("PreprocessorState", "current_leveloffset", ENTRIES),
        ("PreprocessorState", "leveloffset_index", ENTRIES),
        ("PreprocessorState", "source_ranges", DIRECTIVES),
        ("PreprocessorState", "included_files", DIRECTIVES),
        ("PreprocessorState", "conditionals", DIRECTIVES),
        ("PreprocessorState", "include_directives", DIRECTIVES),
        ("PreprocessorState", "source_file", PLUMBING),
        ("PreprocessorState", "src_line_starts", PLACES),
        ("PreprocessorState", "line_origins", PLACES),
        ("PreprocessorState", "run", PLACES),
        ("PreprocessorState", "run_expected_src_line", PLACES),
        ("process_mapped", "input", PLUMBING),
        ("process_mapped", "options", PLUMBING),
        ("process_mapped", "state", PLACES),
        ("process_slow_path", "lines", PLUMBING),
        ("process_slow_path", "line_number", PLACES),
        ("process_slow_path", "out", PLUMBING),
        ("process_slow_path", "scanner", FENCES),
        ("process_slow_path", "conditional_stack", DIRECTIVES),
        ("Converter", "options", PLUMBING),
        ("Converter", "parser_options", PLUMBING),
        ("Converter", "toc_entries", SECTIONS),
        ("Converter", "references", TITLES),
        ("Converter", "xref_guard", Crosses::Within("one cross-reference's own text")),
        // A block is numbered when it is titled (`visit_caption`): that it is titled, its name and
        // caption are a unit's fact (`Digest::fact`).
        ("Converter", "example_counter", TITLES),
        ("Converter", "table_counter", TITLES),
        ("Converter", "figure_counter", TITLES),
        ("Converter", "listing_counter", TITLES),
        ("Converter", "index_term_counter", INDEX),
        ("Converter", "index_catalog_counter", INDEX),
        ("Converter", "index_entries", INDEX),
        ("Converter", "generate_index", HEADER),
        ("Converter", "variant", PLUMBING),
        ("HtmlVisitor", "writer", PLUMBING),
        ("HtmlVisitor", "converter", PLUMBING),
        ("HtmlVisitor", "render_options", PLUMBING),
        ("HtmlVisitor", "diagnostics", NOT_DRAWN),
        ("HtmlVisitor", "current_subs", Crosses::Within("the block being drawn")),
        ("HtmlVisitor", "section_style", SECTIONS),
        ("HtmlVisitor", "current_section_title", SECTIONS),
        ("HtmlVisitor", "inline_link", INLINE),
        ("HtmlVisitor", "captured_raw_fragments", INLINE),
        ("HtmlVisitor", "glyph_markers", PLUMBING),
        ("HtmlVisitor", "glyph_text_depth", INLINE),
        ("HtmlVisitor", "glyph_field", INLINE),
        ("HtmlVisitor", "docinfo", HEADER),
        ("HtmlVisitor", "manname_section", SECTIONS),
        ("HtmlVisitor", "text_boundaries", INLINE),
        ("TraversalContext", "header", HEADER),
        ("TraversalContext", "doctype", HEADER),
        ("TraversalContext", "overlay", ENTRIES),
        ("TraversalContext", "scopes", ENTRIES),
        ("TraversalContext", "footnotes", FOOTNOTES),
    ];

    /// Where acdc keeps state while it reads and draws a document: (file, struct) for fields,
    /// (file, fn) for the line loop's mutable locals.
    const STATE_SITES: &[(&str, &str)] = &[
        ("acdc-parser/src/grammar/state.rs", "ParserState"),
        ("acdc-parser/src/grammar/counters.rs", "Counters"),
        ("acdc-parser/src/preprocessor/comment.rs", "CommentScanner"),
        ("acdc-parser/src/preprocessor/mod.rs", "PreprocessorState"),
        ("acdc-parser/src/preprocessor/mod.rs", "process_mapped"),
        ("acdc-parser/src/preprocessor/mod.rs", "process_slow_path"),
        ("converters/html/src/lib.rs", "Converter"),
        ("converters/html/src/html_visitor.rs", "HtmlVisitor"),
        ("converters/core/src/document_attributes.rs", "TraversalContext"),
    ];

    /// The names at one site, read from its syntax tree.
    fn state_names(file: &str, site: &str) -> Result<Vec<String>, String> {
        struct Names<'s> {
            site: &'s str,
            inside: bool,
            found: bool,
            names: Vec<String>,
        }
        impl<'ast> syn::visit::Visit<'ast> for Names<'_> {
            fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
                if item.ident == self.site {
                    self.found = true;
                    self.names.extend(item.fields.iter().filter_map(|f| f.ident.as_ref().map(ToString::to_string)));
                }
            }
            fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
                let inside = std::mem::replace(&mut self.inside, item.sig.ident == self.site);
                self.found |= self.inside;
                syn::visit::visit_item_fn(self, item);
                self.inside = inside;
            }
            fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
                let inside = std::mem::replace(&mut self.inside, item.sig.ident == self.site);
                self.found |= self.inside;
                syn::visit::visit_impl_item_fn(self, item);
                self.inside = inside;
            }
            fn visit_pat_ident(&mut self, pat: &'ast syn::PatIdent) {
                if self.inside && pat.mutability.is_some() {
                    self.names.push(pat.ident.to_string());
                }
                syn::visit::visit_pat_ident(self, pat);
            }
        }
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(file);
        let text = fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let tree = syn::parse_file(&text).map_err(|e| format!("{file}: {e}"))?;
        let mut names = Names { site, inside: false, found: false, names: Vec::new() };
        syn::visit::Visit::visit_file(&mut names, &tree);
        if !names.found {
            return Err(format!("{file}: no {site}"));
        }
        Ok(names.names)
    }

    /// Every piece of state acdc keeps while it reads and draws has a row saying whether a local
    /// compose guards it, and every row names state that still exists.
    #[test]
    fn every_cross_block_state_has_a_row() -> TestResult {
        let mut missing = Vec::new();
        let mut live = std::collections::BTreeSet::new();
        for &(file, site) in STATE_SITES {
            for name in state_names(file, site)? {
                if !CROSS_BLOCK_STATE.iter().any(|&(s, n, _)| s == site && n == name) {
                    missing.push(format!("{site}.{name}"));
                }
                live.insert((site, name));
            }
        }
        let stale: Vec<String> = CROSS_BLOCK_STATE
            .iter()
            .filter(|&&(s, n, _)| !live.contains(&(s, n.to_string())))
            .map(|&(s, n, _)| format!("{s}.{n}"))
            .collect();
        let unknown_edits: Vec<String> = CROSS_BLOCK_STATE
            .iter()
            .filter_map(|(s, n, c)| match c {
                Crosses::Guard { edits, .. } => edits.iter().find(|e| !EDIT_KINDS.contains(e)).map(|e| format!("{s}.{n}: {e}")),
                Crosses::Within(_) => None,
            })
            .collect();
        assert!(
            missing.is_empty() && stale.is_empty() && unknown_edits.is_empty(),
            "{} without a row: {missing:?}\nrows for state gone: {stale:?}\nedit kinds the generator lacks: {unknown_edits:?}",
            missing.len()
        );
        Ok(())
    }

    const EDIT_KINDS: [&str; 14] = [
        "replace char",
        "blank lines",
        "attribute entry",
        "title",
        "delimiter",
        "delete line",
        "Return",
        "list continued",
        "section",
        "footnote",
        "index term",
        "counter",
        "directive",
        "insert char",
    ];

    /// One random edit of the kinds a person makes while typing, and its kind.
    fn edit(text: &str, rng: &mut Lcg) -> (String, usize) {
        let starts = line_starts(text);
        let line = starts[rng.next(starts.len())];
        let mut out = text.to_string();
        let kind = rng.next(EDIT_KINDS.len());
        match kind {
            0 => {
                let chars: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
                if let Some(&at) = chars.get(rng.next(chars.len())) {
                    let len = text[at..].chars().next().map_or(0, char::len_utf8);
                    out.replace_range(at..at + len, "x");
                }
            }
            1 => out.insert_str(line, "\n\n"),
            2 => out.insert_str(line, ":glyph-edit: value\n"),
            3 => out.insert_str(line, ".A title\n"),
            4 => out.insert_str(line, "----\n"),
            5 => {
                let end = text[line..].find('\n').map_or(text.len(), |n| line + n + 1);
                out.replace_range(line..end, "");
            }
            6 => {
                let chars: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
                if let Some(&at) = chars.get(rng.next(chars.len())) {
                    out.insert(at, '\n');
                }
            }
            7 => {
                let end = text[line..].find('\n').map_or(text.len(), |n| line + n);
                out.insert_str(end, "\n* ");
            }
            8 => out.insert_str(line, "\n== A section\n\n"),
            9..=11 => {
                let end = text[line..].find('\n').map_or(text.len(), |n| line + n);
                out.insert_str(end, [" footnote:[A note.]", " ((glyph term))", " {counter:glyph-n}"][kind - 9]);
            }
            12 => out.insert_str(line, "ifdef::glyph-edit[]\n"),
            _ => {
                let chars: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
                if let Some(&at) = chars.get(rng.next(chars.len())) {
                    out.insert(at, 'y');
                }
            }
        }
        (out, kind)
    }

    /// The previous frame's units plus this result give exactly the full result.
    fn reconstruct(previous: &[FullUnit], composed: &Composed) -> Result<Vec<FullUnit>, String> {
        composed
            .units
            .iter()
            .enumerate()
            .map(|(at, unit)| match unit {
                Unit::Changed { index, tree, html, .. } if *index == at => Ok(FullUnit { html: html.clone(), tree: tree.clone() }),
                Unit::Kept { index, from, .. } if *index == at => {
                    previous.get(*from).cloned().ok_or_else(|| format!("kept unit {at} from {from} past {}", previous.len()))
                }
                _ => Err(format!("unit {at} out of order")),
            })
            .collect()
    }

    /// A counter reference takes the counter's next value, so every later one reads where it
    /// stands; an attribute reference only reads.
    #[test]
    fn counter_spans_are_the_counter_references_only() -> TestResult {
        let source = ":x: one\n\nA {counter:n} b {x} c {counter2:n} d.\n\nE {counter:n:7} and {x}.\n";
        let options = builder().build().map_err(|e| e.to_string())?;
        let parsed = crate::parse_text(source, None, &options).map_err(|e| e.to_string())?;
        let positions = acdc_parser::SourcePositions::new(source);
        let spans: Vec<&str> = counter_spans(&parsed, &positions).iter().map(|&(s, e, _)| &source[s..e]).collect();
        assert_eq!(spans, ["{counter:n}", "{counter2:n}", "{counter:n:7}"]);
        assert_eq!(parsed.document().attribute_references().count(), 5, "fixture control: every reference is an attribute reference");
        Ok(())
    }

    #[test]
    fn kept_plus_changed_equals_full() -> TestResult {
        let (mut checked, mut near, mut preamble_moved) = (0, 0, 0);
        let mut whole: std::collections::BTreeMap<(usize, &'static str), usize> = std::collections::BTreeMap::new();
        for (n, original) in corpus().iter().enumerate() {
            let key = format!("kept-{n}");
            let mut rng = Lcg(n as u64 + 1);
            let mut text = original.clone();
            let Ok(first) = run(&text, &key, None, 0) else { continue };
            let mut shown = full_units(&first)?;
            let mut shown_rows = applied_rows(&[], &first.rows, None)?;
            let mut shown_preamble = first.preamble.clone();
            for tick in 1..=30u32 {
                let was = text.clone();
                let kind;
                (text, kind) = edit(&text, &mut rng);
                let changed = edit_between(&was, &text);
                let edit_note = format!(
                    "-- edit at {}: {:?} -> {:?} after {:?}",
                    changed.at,
                    &was[changed.at..changed.old_end],
                    &text[changed.at..changed.new_end],
                    &was[was.floor_char_boundary(changed.at.saturating_sub(40))..changed.at]
                );
                let Ok(fresh) = run(&text, &format!("fresh-{n}-{tick}"), None, 0) else { continue };
                let incremental = run(&text, &key, Some(tick - 1), tick)?;
                let full = full_units(&fresh)?;
                let rebuilt = reconstruct(&shown, &incremental)?;
                let keys = |units: &[FullUnit]| units.iter().map(|u| relative_key(&u.html)).collect::<Vec<_>>();
                if keys(&rebuilt) != keys(&full) {
                    let at = keys(&rebuilt).iter().zip(keys(&full)).position(|(a, b)| *a != b);
                    let drawn = |units: &[FullUnit]| at.and_then(|at| units.get(at)).map(|u| relative_key(&u.html));
                    return Err(format!("doc {n} tick {tick} ({:?}, {:?}): rebuilt units differ from the full frame at unit {at:?}\n  rebuilt {:?}\n  full    {:?}\n{edit_note}\n{text}", incremental.whole_because, incremental.units.get(at.unwrap_or(0)), drawn(&rebuilt), drawn(&full)));
                }
                let held = |units: &[FullUnit]| units.iter().map(|u| placeless(&u.tree)).collect::<Result<Vec<_>, _>>();
                let (rebuilt_held, full_held) = (held(&rebuilt)?, held(&full)?);
                if rebuilt_held != full_held {
                    let at = rebuilt_held.iter().zip(&full_held).position(|(a, b)| a != b);
                    let tree = |held: &[String]| at.and_then(|at| held.get(at).cloned());
                    return Err(format!("doc {n} tick {tick} ({:?}): a kept unit's tree holds what the full frame's does not, at unit {at:?}\n  rebuilt {:?}\n  full    {:?}\n{edit_note}\n{text}", incremental.whole_because, tree(&rebuilt_held), tree(&full_held)));
                }
                let positions = acdc_parser::SourcePositions::new(&text);
                // Every place a kept unit holds, its own or another unit's, moves by where it stands
                // against the edit (D725): before it it stays, after it it moves by the edit's shift.
                let was_places = acdc_parser::SourcePositions::new(&was);
                for unit in &incremental.units {
                    let Unit::Kept { index, from, .. } = unit else { continue };
                    let edit = incremental.edit.ok_or_else(|| format!("doc {n} tick {tick}: unit {index} kept by a composition without its edit"))?;
                    let (Some(old), Some(new)) = (shown.get(*from), full.get(*index)) else { continue };
                    let moved: Vec<Option<u64>> = places(&old.tree, &was_places)
                        .into_iter()
                        .map(|place| place.map(|at| if at >= edit.old_end as u64 { at + edit.new_end as u64 - edit.old_end as u64 } else { at }))
                        .collect();
                    let inside = places(&old.tree, &was_places).into_iter().flatten().find(|&at| at > edit.at as u64 && at < edit.old_end as u64);
                    let full_places = places(&new.tree, &positions);
                    if inside.is_some() || moved != full_places {
                        let at = moved.iter().zip(&full_places).position(|(a, b)| a != b);
                        return Err(format!("doc {n} tick {tick} ({:?}, near {:?}): kept unit {index} (from {from}) holds places", incremental.whole_because, incremental.near) + &format!(" the edit did not move as the full frame has them: first at {at:?} ({:?} vs {:?}), inside the edit {inside:?}, edit {edit:?}\n{edit_note}\n{text}", at.and_then(|k| moved.get(k)), at.and_then(|k| full_places.get(k))));
                    }
                }
                for unit in &incremental.units {
                    if let Unit::Kept { index, start, .. } = unit
                        && *start != unit_start(&full[*index].tree, &positions)
                    {
                        return Err(format!("doc {n} tick {tick}: kept unit {index} starts at {start:?}, full says {:?}", unit_start(&full[*index].tree, &positions)));
                    }
                }
                // The page holds only the units of the near window (`compose_document` `near`):
                // every other is the frame's, after the window moved by `shift` when it has a start.
                if let Some(span) = incremental.near {
                    let was_positions = acdc_parser::SourcePositions::new(&was);
                    let was_start = |k: usize| shown.get(k).and_then(|u| unit_start(&u.tree, &was_positions));
                    for (index, unit) in incremental.units.iter().enumerate() {
                        let expected = if index < span.at {
                            Some((index, was_start(index)))
                        } else if index >= span.at + span.made {
                            let from = index - span.made + span.gone;
                            Some((from, was_start(from).map(|s| s.saturating_add_signed(span.shift))))
                        } else {
                            None
                        };
                        if let Some((from, start)) = expected
                            && !matches!(unit, Unit::Kept { from: f, start: s, .. } if *f == from && *s == start)
                        {
                            return Err(format!("doc {n} tick {tick}: unit {index} outside the near window {span:?} is {unit:?}, the page takes the frame's {from} at {start:?}\n{edit_note}\n{text}"));
                        }
                    }
                }
                assert_eq!(incremental.document, fresh.document);
                if incremental.preamble != fresh.preamble {
                    return Err(format!("doc {n} tick {tick}: preamble {:?}, full says {:?}\n{edit_note}\n{text}", incremental.preamble, fresh.preamble));
                }
                preamble_moved += usize::from(fresh.preamble != shown_preamble);
                shown_preamble = fresh.preamble.clone();
                let rows = applied_rows(&shown_rows, &incremental.rows, Some(tick - 1))?;
                let fresh_rows = applied_rows(&[], &fresh.rows, None)?;
                if rows != fresh_rows {
                    let at = rows.iter().zip(&fresh_rows).position(|(a, b)| a != b);
                    return Err(format!("doc {n} tick {tick}: the block table from the delta (from {} to {}) differs from the full one at row {at:?}: {:?} vs {:?}\n{text}", incremental.rows.from, incremental.rows.to, at.and_then(|at| rows.get(at)), at.and_then(|at| fresh_rows.get(at))));
                }
                let keyed = incremental.work.iter().find(|(step, _)| *step == "keys").map_or(0, |&(_, n)| n);
                near += usize::from(keyed < incremental.units.len());
                *whole.entry((kind, incremental.whole_because.unwrap_or("local"))).or_default() += 1;
                shown = full;
                shown_rows = fresh_rows;
                checked += 1;
            }
        }
        for ((kind, why), count) in &whole {
            eprintln!("{:>16} {why:>18} {count}", EDIT_KINDS[*kind]);
        }
        let unhit: Vec<String> = CROSS_BLOCK_STATE
            .iter()
            .filter_map(|(site, name, crosses)| match crosses {
                Crosses::Guard { refusal, edits } => (!whole.iter().any(|(&(kind, why), _)| why == *refusal && edits.contains(&EDIT_KINDS[kind])))
                    .then(|| format!("{site}.{name}: {refusal} by {edits:?}")),
                Crosses::Within(_) => None,
            })
            .collect();
        assert!(unhit.is_empty(), "guards no edit of theirs hit: {unhit:?}");
        assert!(checked > 10_000, "steps checked: {checked}");
        assert!(near > 2_000, "fixture control: steps that composed only what their edit changed: {near} of {checked}");
        assert!(preamble_moved > 50, "fixture control: steps that moved the preamble: {preamble_moved} of {checked}");
        Ok(())
    }

    /// The same document and keystrokes as the wasm timing (`wasm-timing.mjs`), timed natively:
    /// each step's milliseconds, to set the wasm build against.
    #[test]
    #[ignore = "timing: GLYPH_TIMING_KB=1000 cargo test --release --lib native_compose_timing -- --ignored --nocapture"]
    fn native_compose_timing() -> TestResult {
        let kb: usize = std::env::var("GLYPH_TIMING_KB").ok().and_then(|v| v.parse().ok()).unwrap_or(1000);
        let mut doc = String::from("= zqadoc Large Note\n:product: Glyph\n:stem: latexmath\n\nThe note opens with {product}.\n");
        let mut i = 0usize;
        while doc.len() < kb * 1000 {
            let back = if i == 0 { String::new() } else { format!(" See <<sec-{}>>.", i - 1) };
            let mark: String = i.to_string().bytes().map(|d| char::from(b'a' + (d - b'0'))).collect();
            doc.push_str(&format!(
                "\n[[sec-{i}]]\n== zqsec{i} Section {i}\n\nParagraph {i} with *bold*, _italic_, `code` and {{product}}.{back} Inline stem:[x^{{{}}} + y_{i}] here. Mark zqmark{mark}.\n\n* item {i} one\n* item {i} two\n\n[source,js]\n----\nconst value{i} = {i} * 2\n----\n\n[cols=\"1,1\"]\n|===\n| name {i} | value\n| row {i} | {}\n|===\n",
                i % 9 + 1,
                i * 3
            ));
            i += 1;
        }
        let show = |ms: &[(&str, f64)]| ms.iter().map(|(k, v)| format!("{k}:{v:.0}")).collect::<Vec<_>>().join(" ");
        let opened = run(&doc, "timing", None, 1)?;
        eprintln!("open {} {}", doc.len(), show(&opened.ms));
        let half = doc.len() / 2;
        let at = doc[half..].find("Paragraph").map_or(half, |n| half + n);
        for tick in 2..6u32 {
            let edited = format!("{}{}{}", &doc[..at], "x".repeat(tick as usize - 1), &doc[at..]);
            let started = std::time::Instant::now();
            let composed = run(&edited, "timing", Some(tick - 1), tick)?;
            eprintln!("key {tick} total {:.0} {}", started.elapsed().as_secs_f64() * 1000.0, show(&composed.ms));
        }
        Ok(())
    }

    /// A space written at a line's end is read as no byte (the preprocessor trims it): every unit
    /// not holding that line parses to what it did, and every one after it stands one further on.
    #[test]
    fn a_trailing_space_changes_no_unit_but_its_own() -> TestResult {
        let mut wrong: Vec<String> = Vec::new();
        let mut checked = 0;
        for (n, source) in corpus().iter().enumerate() {
            let Ok(plain) = run(source, "", None, 0) else { continue };
            let ends: Vec<usize> = source.match_indices('\n').map(|(at, _)| at).collect();
            for (k, &end) in ends.iter().enumerate().step_by(ends.len().div_ceil(12).max(1)) {
                let spaced = format!("{} {}", &source[..end], &source[end..]);
                let Ok(moved) = run(&spaced, "", None, 0) else { continue };
                let at = source[..end].encode_utf16().count();
                let facts = |composed: &Composed| -> Result<Vec<(Option<usize>, String, String)>, String> {
                    composed.units.iter().map(|u| match u {
                        Unit::Changed { start, html, tree, .. } => Ok((*start, relative_key(html), placeless(tree)?)),
                        Unit::Kept { .. } => Err("a full frame has a kept unit".to_string()),
                    }).collect()
                };
                let (was, now) = (facts(&plain)?, facts(&moved)?);
                if was.len() != now.len() {
                    wrong.push(format!("doc {n} line {}: {} units, then {}", k + 1, was.len(), now.len()));
                    continue;
                }
                // A unit holds the line when its places reach it: a titled list's every item draws
                // the title above the item.
                let reach: Vec<Option<(usize, usize)>> = plain.units.iter().map(|u| match u {
                    Unit::Changed { html, .. } => comments(html).filter(|c| c.chain.is_none()).filter_map(|c| c.numbers).fold(None, |r, (s, e)| Some(r.map_or((s, e), |(a, b): (usize, usize)| (a.min(s), b.max(e))))),
                    Unit::Kept { .. } => None,
                }).collect();
                let holds = |i: usize| {
                    reach[i].is_some_and(|(s, e)| s <= at && at <= e)
                        || was[i].0.is_some_and(|s| s <= at) && was.get(i + 1).and_then(|u| u.0).is_none_or(|next| at < next)
                };
                for i in (0..was.len()).filter(|&i| !holds(i)) {
                    let after = was[i].0.is_some_and(|s| s > at);
                    let start = was[i].0.map(|s| if after { s + 1 } else { s });
                    if (start, &was[i].1, &was[i].2) != (now[i].0, &now[i].1, &now[i].2) {
                        let (field, a, b) = if start != now[i].0 {
                            ("start", format!("{start:?}"), format!("{:?}", now[i].0))
                        } else if was[i].1 != now[i].1 {
                            ("html", was[i].1.clone(), now[i].1.clone())
                        } else {
                            ("tree", was[i].2.clone(), now[i].2.clone())
                        };
                        let from = a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count().saturating_sub(40);
                        let cut = |s: &str| s.get(from.min(s.len())..).unwrap_or("").chars().take(120).collect::<String>().replace('\n', "⏎");
                        wrong.push(format!("doc {n} line {} {:?} unit {i}: its {field} differs\n    was {}\n    now {}", k + 1, source[..end].rsplit('\n').next().unwrap_or(""), cut(&a), cut(&b)));
                    }
                    checked += 1;
                }
            }
        }
        assert!(wrong.is_empty(), "{} of {checked} units changed by a space at another unit's line end:\n{}", wrong.len(), wrong.iter().take(15).cloned().collect::<Vec<_>>().join("\n"));
        assert!(checked > 10_000, "fixture control: units checked {checked}");
        Ok(())
    }

    /// The block table a delta gives over `base`, the frame `tick` (`None`: a whole table): its
    /// head kept, `[from, to)` replaced, its tail moved by the shifts.
    fn applied_rows(base: &[PageRow], delta: &RowsDelta, tick: Option<u32>) -> Result<Vec<PageRow>, String> {
        let Some(base_tick) = delta.base else {
            return if delta.from == 0 && delta.to == 0 { Ok(delta.rows.clone()) } else { Err(format!("a whole table replaces [{}, {})", delta.from, delta.to)) };
        };
        if Some(base_tick) != tick {
            return Err(format!("a delta over frame {base_tick}, asked over {tick:?}"));
        }
        let mut out = base.get(..delta.from).ok_or("from past the base table")?.to_vec();
        out.extend(delta.rows.iter().cloned());
        for row in base.get(delta.to..).ok_or("to past the base table")? {
            out.push(row.shifted(delta.shift, delta.shift_offset).ok_or("a tail row moves before the file")?);
        }
        Ok(out)
    }

    fn footnote_numbers(tree: &Value, out: &mut Vec<Option<u64>>) {
        match tree {
            Value::Array(items) => items.iter().for_each(|item| footnote_numbers(item, out)),
            Value::Object(map) => {
                if map.get("name").and_then(Value::as_str) == Some("footnote") {
                    out.push(map.get("number").and_then(Value::as_u64));
                }
                map.values().for_each(|value| footnote_numbers(value, out));
            }
            _ => {}
        }
    }

    /// Every footnote of a unit's tree carries its number in the whole document, as asciidoctor
    /// numbers them: in order, a named note's later reference taking the first one's number.
    #[test]
    fn every_footnote_in_a_unit_tree_carries_its_document_number() -> TestResult {
        let cases: &[(&str, &str, &[u64])] = &[
            ("one paragraph", "a footnote:[one] b footnote:[two]\n", &[1, 2]),
            ("across units", "a footnote:[one]\n\nb footnote:[two]\n\nc footnote:[three]\n", &[1, 2, 3]),
            ("a named note referenced again", "a footnote:n[one] b footnote:[two] c footnote:n[]\n", &[1, 2, 1]),
            ("in a section title", "== T footnote:[one]\n\nb footnote:[two]\n", &[1, 2]),
            ("in a list item", "* a footnote:[one]\n* b footnote:[two]\n\nc footnote:[three]\n", &[1, 2, 3]),
            ("in a table cell", "|===\n|a footnote:[one] |b\n|===\n\nc footnote:[two]\n", &[1, 2]),
            ("in a delimited block", "====\na footnote:[one]\n====\n\nb footnote:[two]\n", &[1, 2]),
        ];
        let mut failed = Vec::new();
        for (k, (name, source, want)) in cases.iter().enumerate() {
            let mut got = Vec::new();
            for unit in full_units(&run(source, &format!("fn-number-{k}"), None, 0)?)? {
                footnote_numbers(&unit.tree, &mut got);
            }
            let want: Vec<Option<u64>> = want.iter().copied().map(Some).collect();
            if got != want {
                failed.push(format!("{name}: {got:?}, want {want:?}"));
            }
        }
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
        Ok(())
    }

    /// The footnotes list of a frame, every entry whole: (number, id, html, start, end).
    fn full_notes(previous: &[(u32, Option<String>, String, usize, usize)], composed: &Composed) -> Result<Vec<(u32, Option<String>, String, usize, usize)>, String> {
        composed
            .footnotes
            .iter()
            .map(|note| match note {
                Note::Changed { number, id, html, start, end } => Ok((*number, id.clone(), html.clone(), *start, *end)),
                Note::Kept { from, start } => {
                    let (number, id, html, old_start, old_end) = previous.get(*from).cloned().ok_or_else(|| format!("kept note from {from} past {}", previous.len()))?;
                    Ok((number, id, html, *start, *start + (old_end - old_start)))
                }
            })
            .collect()
    }

    /// The footnotes list comes as its own field, in number order, each entry the body's marked
    /// HTML, its number, its id and where it stands; an entry unchanged since the base frame
    /// comes back kept, at its new place, and kept plus changed equals the whole list.
    #[test]
    fn the_footnotes_list_comes_entry_by_entry_and_unchanged_entries_are_kept() -> TestResult {
        type Want = &'static [(u32, Option<&'static str>, &'static str, bool)];
        let cases: &[(&str, &str, &str, Want)] = &[
            ("an edit after every note", "a footnote:[one *b*]\n\nc footnote:n[two] d footnote:n[]\n\ne\n", "a footnote:[one *b*]\n\nc footnote:n[two] d footnote:n[]\n\ne, longer\n", &[(1, None, "one", true), (2, Some("n"), "two", true)]),
            ("text typed before the notes", "a footnote:[one]\n\nb footnote:[two]\n", "a, longer footnote:[one]\n\nb footnote:[two]\n", &[(1, None, "one", true), (2, None, "two", true)]),
            ("a note's text changes", "a footnote:[one]\n\nb footnote:[two]\n", "a footnote:[ONE]\n\nb footnote:[two]\n", &[(1, None, "ONE", false), (2, None, "two", true)]),
            ("a note added before the others", "a\n\nb footnote:[one]\n\nc footnote:[two]\n", "a footnote:[new]\n\nb footnote:[one]\n\nc footnote:[two]\n", &[(1, None, "new", false), (2, None, "one", false), (3, None, "two", false)]),
            ("a pass block typed half way after the notes", "a footnote:[one]\n\n++++\n<d", "a footnote:[one]\n\n++++\n<di", &[(1, None, "one", true)]),
            ("no notes", "a\n\nb\n", "a\n\nb, longer\n", &[]),
            // `nofootnotes` hides the list only; the calls keep their numbers (html5.rb), so the entries come all the same.
            ("nofootnotes", ":nofootnotes:\n\na footnote:[one]\n", ":nofootnotes:\n\na footnote:[one], longer\n", &[(1, None, "one", true)]),
        ];
        let mut failed = Vec::new();
        for (k, (name, before, after, want)) in cases.iter().enumerate() {
            let key = format!("notes-{k}");
            let first = run(before, &key, None, 0)?;
            if first.footnotes.iter().any(|n| matches!(n, Note::Kept { .. })) {
                failed.push(format!("{name}: a frame with no base keeps a note"));
                continue;
            }
            let shown = full_notes(&[], &first)?;
            let second = run(after, &key, Some(0), 1)?;
            if full_units(&run(after, &format!("notes-units-{k}"), None, 0)?)?.iter().any(|unit| unit.html.contains("<!--F ") || unit.html.contains("<!--/F-->")) {
                failed.push(format!("{name}: a unit's html holds a footnotes-list entry"));
            }
            let rebuilt = full_notes(&shown, &second)?;
            let whole = full_notes(&[], &run(after, &format!("notes-full-{k}"), None, 0)?)?;
            // A kept entry is the base frame's html: the page moves its places by its new start.
            let placeless = |notes: &[(u32, Option<String>, String, usize, usize)], starts: &[usize]| -> Vec<(u32, Option<String>, String, usize)> {
                notes.iter().zip(starts).map(|((n, id, html, s, e), was)| (*n, id.clone(), relative_key(&format!("<!--F {n} {was} {}-->{html}<!--/F-->", was + (e - s))), e - s)).collect()
            };
            let drawn_at: Vec<usize> = second
                .footnotes
                .iter()
                .zip(&whole)
                .map(|(note, (_, _, _, start, _))| match note {
                    Note::Kept { from, .. } => shown.get(*from).map_or(*start, |old| old.3),
                    Note::Changed { .. } => *start,
                })
                .collect();
            let whole_at: Vec<usize> = whole.iter().map(|note| note.3).collect();
            if second.footnotes.len() != whole.len() || placeless(&rebuilt, &drawn_at) != placeless(&whole, &whole_at) {
                failed.push(format!("{name}: kept plus changed is not the whole list\n  {rebuilt:?}\n  {whole:?}"));
            }
            let got: Vec<(u32, Option<String>, bool, bool, bool)> = second
                .footnotes
                .iter()
                .zip(&whole)
                .map(|(note, (number, id, html, start, end))| (*number, id.clone(), matches!(note, Note::Kept { .. }), html.contains("<!--T "), after.get(*start..*end).is_some()))
                .collect();
            let expected: Vec<(u32, Option<String>, bool, bool, bool)> = want.iter().map(|(n, id, _, kept)| (*n, id.map(str::to_string), *kept, true, true)).collect();
            if got != expected {
                failed.push(format!("{name}: (number, id, kept, marked, placed) {got:?}, want {expected:?}"));
            }
            for ((_, _, html, start, end), (_, _, text, _)) in whole.iter().zip(want.iter()) {
                if !html.contains(text) || !after[*start..*end].contains(text) {
                    failed.push(format!("{name}: entry {text:?}: html {html:?}, source {:?}", &after[*start..*end]));
                }
            }
        }
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
        Ok(())
    }

    /// A unit is kept only when what it holds is unchanged, its places aside: what its html
    /// does not draw (a note's text, drawn in the footnotes section; a value an attribute gives
    /// it) counts as much as what it draws.
    #[test]
    fn a_unit_is_kept_only_when_its_tree_is_unchanged() -> TestResult {
        let cases: &[(&str, &str, &str)] = &[
            ("two notes trade places", "a footnote:[one] b footnote:[two]\n", "a footnote:[two] b footnote:[one]\n"),
            ("a note's text, its length unmoved", "see footnote:[aaa]\n", "see footnote:[bbb]\n"),
            ("an attribute a note reads", ":v: one\n\nfiller\n\nsee footnote:[value {v}]\n", ":v: two\n\nfiller\n\nsee footnote:[value {v}]\n"),
            ("a named note's text", "a footnote:n[one] b footnote:n[]\n", "a footnote:n[two] b footnote:n[]\n"),
            ("a concealed index term", "see (((alpha))) here\n", "see (((gamma))) here\n"),
            ("an attribute a paragraph reads, drawn the same", ":v: x\n\nfiller\n\nsee {v}\n", ":v: y\n\nfiller\n\nsee {v}\n"),
            ("an unmoved unit above an edit", "first footnote:[one]\n\nsecond\n", "first footnote:[one]\n\nsecond, longer\n"),
        ];
        let mut failed = Vec::new();
        for (k, (name, before, after)) in cases.iter().enumerate() {
            let key = format!("tree-kept-{k}");
            let shown = full_units(&run(before, &key, None, 0)?)?;
            let rebuilt = reconstruct(&shown, &run(after, &key, Some(0), 1)?)?;
            let full = full_units(&run(after, &format!("tree-full-{k}"), None, 0)?)?;
            if rebuilt.iter().map(|u| placeless(&u.tree)).collect::<Result<Vec<_>, _>>()? != full.iter().map(|u| placeless(&u.tree)).collect::<Result<Vec<_>, _>>()? {
                failed.push(format!("{name}: a kept unit holds the old tree"));
            }
        }
        let shown = full_units(&run("first footnote:[one]\n\nsecond\n", "tree-kept-control", None, 0)?)?;
        let again = run("first footnote:[one]\n\nsecond, longer\n", "tree-kept-control", Some(0), 1)?;
        assert!(matches!(again.units.first(), Some(Unit::Kept { .. })), "fixture control: an unchanged unit is kept ({} shown)", shown.len());
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
        Ok(())
    }

    /// A unit whose own source is unchanged but whose drawing changes is never kept: what decides
    /// its drawing outside its own text (a number counted across the document, a value set
    /// elsewhere, an included file) counts as much as its text. The unit is the document's last.
    #[test]
    fn a_unit_drawn_anew_with_its_source_unchanged_is_not_kept() -> TestResult {
        let dir = std::env::temp_dir().join(format!("compose-drawn-{}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let file = dir.join("main.adoc");
        let at = |source: &str, key: &str, base: Option<u32>, tick: u32| {
            compose(&ComposeInput { syntax: Syntax::AsciiDoc, source, file: file.to_str(), files: None, doc_key: key, base_tick: base, tick }, builder())
        };
        // (name, before, after, the included part before and after)
        let cases: &[(&str, &str, &str, (&str, &str))] = &[
            ("footnote number", "Alpha footnote:[one]\n\nBravo footnote:[two]\n", "Zulu footnote:[new]\n\nAlpha footnote:[one]\n\nBravo footnote:[two]\n", ("", "")),
            ("attribute", ":v: one\n\nAlpha\n\nBravo {v}\n", ":v: two\n\nAlpha\n\nBravo {v}\n", ("", "")),
            ("conditional", ":flag:\n\nAlpha\n\nBravo\nifdef::flag[]\nmore\nendif::[]\n", "Alpha\n\nBravo\nifdef::flag[]\nmore\nendif::[]\n", ("", "")),
            ("counter", "Alpha {counter:n}\n\nBravo {counter:n}\n", "Zulu {counter:n}\n\nAlpha {counter:n}\n\nBravo {counter:n}\n", ("", "")),
            ("section number", "= T\n:sectnums:\n\n== Alpha\n\n== Bravo\n", "= T\n:sectnums:\n\n== Zulu\n\n== Alpha\n\n== Bravo\n", ("", "")),
            ("caption number", ".Alpha\n====\na\n====\n\n.Bravo\n====\nb\n====\n", ".Zulu\n====\nz\n====\n\n.Alpha\n====\na\n====\n\n.Bravo\n====\nb\n====\n", ("", "")),
            ("xref text", "[[target]]\n== Old\n\nSee <<target>>.\n", "[[target]]\n== New\n\nSee <<target>>.\n", ("", "")),
            ("auto id", "== Bravo\n\n== Bravo\n", "== Bravo\n\n== Bravo\n\n== Bravo\n", ("", "")),
            ("include", "Alpha\n\ninclude::part.adoc[]\n", "Alpha\n\ninclude::part.adoc[]\n", ("Bravo one\n", "Bravo two\n")),
            ("header attribute", "= T\n\nAlpha\n\nSee https://example.org[]\n", "= T\n:hide-uri-scheme:\n\nAlpha\n\nSee https://example.org[]\n", ("", "")),
            ("block attribute", ":source-language: ruby\n\nAlpha\n\n[source]\n----\nputs 1\n----\n", ":source-language: python\n\nAlpha\n\n[source]\n----\nputs 1\n----\n", ("", "")),
            ("body attribute the converter reads", "Alpha\n\nSee https://example.org[]\n", ":hide-uri-scheme:\n\nAlpha\n\nSee https://example.org[]\n", ("", "")),
            ("table of contents", "= T\n:toc: macro\n\n== Alpha\n\ntoc::[]\n", "= T\n:toc: macro\n\n== Alpha, longer\n\ntoc::[]\n", ("", "")),
            ("xref to a numbered section", "= T\n:sectnums:\n:xrefstyle: full\n\n== Alpha\n\n[[b]]\n== Bravo\n\nSee <<b>>.\n", "= T\n:sectnums:\n:xrefstyle: full\n\n== Zulu\n\n== Alpha\n\n[[b]]\n== Bravo\n\nSee <<b>>.\n", ("", "")),
        ];
        let mut failed = Vec::new();
        for (k, (name, before, after, (part_before, part_after))) in cases.iter().enumerate() {
            let key = format!("drawn-{k}");
            fs::write(dir.join("part.adoc"), part_before).map_err(|e| e.to_string())?;
            let shown = full_units(&at(before, &key, None, 0)?)?;
            fs::write(dir.join("part.adoc"), part_after).map_err(|e| e.to_string())?;
            let incremental = at(after, &key, Some(0), 1)?;
            let full = full_units(&at(after, &format!("drawn-full-{k}"), None, 0)?)?;
            let last = |units: &[FullUnit]| units.last().map(|u| relative_key(&u.html));
            if last(&shown).is_none() || last(&shown) == last(&full) {
                failed.push(format!("{name}: fixture: the last unit is drawn the same\n  {:?}", last(&full)));
                continue;
            }
            let rebuilt = reconstruct(&shown, &incremental)?;
            let drawn = |units: &[FullUnit]| units.iter().map(|u| relative_key(&u.html)).collect::<Vec<_>>();
            let held = |units: &[FullUnit]| units.iter().map(|u| placeless(&u.tree)).collect::<Result<Vec<_>, _>>();
            if drawn(&rebuilt) != drawn(&full) || held(&rebuilt)? != held(&full)? {
                failed.push(format!("{name}: a kept unit is drawn as before\n  kept {:?}\n  full {:?}", last(&rebuilt), last(&full)));
            }
        }
        let _ = fs::remove_dir_all(&dir);
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
        Ok(())
    }

    #[test]
    fn unchanged_text_returns_no_changed_unit() -> TestResult {
        let mut checked = 0;
        for (n, text) in corpus().iter().enumerate().take(100) {
            let key = format!("same-{n}");
            if run(text, &key, None, 1).is_err() {
                continue;
            }
            let again = run(text, &key, Some(1), 2)?;
            assert!(!again.full);
            assert!(again.units.iter().all(|u| matches!(u, Unit::Kept { .. })), "doc {n}");
            checked += 1;
        }
        assert!(checked >= 95, "checked {checked}");
        Ok(())
    }

    #[test]
    fn unknown_base_returns_full() -> TestResult {
        let text = "= T\n\nOne.\n\nTwo.\n";
        assert!(run(text, "unknown-empty", Some(7), 8)?.full, "no frame for this document yet");
        run(text, "unknown-a", None, 1)?;
        assert!(run(text, "unknown-a", Some(5), 6)?.full, "base tick not kept");
        assert!(run(text, "unknown-b", Some(1), 2)?.full, "frame of another document");
        for tick in 2..=6 {
            run(text, "unknown-a", Some(tick - 1), tick)?;
        }
        assert!(run(text, "unknown-a", Some(1), 7)?.full, "base older than the four kept frames");
        assert!(!run(text, "unknown-a", Some(6), 8)?.full);
        Ok(())
    }

    /// A composition no page compares against (an empty document key: a whole parse, the
    /// write check's reading) keeps no frame, so it never pushes out the frames a page does.
    #[test]
    fn an_unkeyed_composition_keeps_no_frame() -> TestResult {
        let text = "= T\n\nOne.\n\nTwo.\n";
        run(text, "keyed-page", None, 1)?;
        for tick in 0..=(KEPT_FRAMES as u32) {
            assert!(run(text, "", None, tick)?.full);
            assert!(run(text, "", Some(tick), tick + 1)?.full, "an unkeyed frame is no base");
        }
        assert!(!run(text, "keyed-page", Some(1), 2)?.full, "the page's frame is still kept");
        Ok(())
    }

    /// The units asciidoctor wraps in `#preamble` (`visit_document`): those before the first
    /// section, when the document has a header and one of them is neither a comment nor an
    /// attribute entry.
    #[test]
    fn the_preamble_is_the_units_before_the_first_section() -> TestResult {
        let cases: [(&str, Option<std::ops::Range<usize>>); 11] = [
            ("= T\n\nIntro.\n\n== S\n\nBody.\n", Some(0..1)),
            ("= T\n\nOne.\n\n* a\n* b\n\n== S\n\nBody.\n", Some(0..3)),
            // It starts at what is drawn first: a comment or an attribute entry above draws nothing.
            ("= T\n\n// c\n\nIntro.\n\n== S\n", Some(1..2)),
            ("= T\n\n////\nc\n////\n\nIntro.\n\n== S\n", Some(1..2)),
            ("= T\n\n:a: b\n\nIntro.\n\n== S\n", Some(1..2)),
            ("= T\n\n// c\n\n:a: b\n\n////\nd\n////\n\nIntro.\n\n// e\n\nMore.\n\n== S\n", Some(3..6)),
            ("= T\n:toc: macro\n\n// c\n\ntoc::[]\n\nIntro.\n\n== S\n", Some(1..3)),
            ("Intro.\n\n== S\n\nBody.\n", None),
            ("= T\n\nIntro.\n\nMore.\n", None),
            ("= T\n\n// only a comment\n\n== S\n\nBody.\n", None),
            ("= T\n:shade: blue\n\n== S\n\nBody.\n", None),
        ];
        for (text, expected) in cases {
            assert_eq!(run(text, "", None, 0)?.preamble, expected, "{text:?}");
        }
        let before = "= T\n\nA.\n\nB.\n";
        run(before, "preamble", None, 1)?;
        let with_section = run("= T\n\nA.\n\n== S\n\nB.\n", "preamble", Some(1), 2)?;
        assert_eq!(with_section.preamble, Some(0..1));
        assert_eq!(run(before, "preamble", Some(2), 3)?.preamble, None);
        Ok(())
    }

    #[test]
    fn list_items_are_units() -> TestResult {
        let before = "Intro.\n\n. one\n. two\n. three\n\nOutro.\n";
        let full = run(before, "items", None, 1)?;
        assert_eq!(full.units.len(), 5, "{:#?}", full.units);
        assert_eq!(full.lists, [1..4]);
        let two = run("* a\n* b\n\n//-\n\n* c\n", "two-lists", None, 1)?;
        assert_eq!(two.lists, [0..2, 3..4], "{:#?}", two.units);
        let after = "Intro.\n\n. one\n. twoo\n. three\n\nOutro.\n";
        let changed: Vec<usize> = run(after, "items", Some(1), 2)?
            .units
            .iter()
            .filter_map(|u| match u { Unit::Changed { index, .. } => Some(*index), Unit::Kept { .. } => None })
            .collect();
        assert_eq!(changed, [2]);
        let restarted = "Intro.\n\n[start=3]\n. one\n. twoo\n. three\n\nOutro.\n";
        let changed: Vec<usize> = run(restarted, "items", Some(2), 3)?
            .units
            .iter()
            .filter_map(|u| match u { Unit::Changed { index, .. } => Some(*index), Unit::Kept { .. } => None })
            .collect();
        assert_eq!(changed, [1, 2, 3]);
        Ok(())
    }

    /// A list's units stand at their own items: the first from the list's start (its title
    /// and attribute lines), each to its item's end; its marker says the same place.
    #[test]
    fn list_units_stand_at_their_items() -> TestResult {
        let offset = |v: &Value, k: usize| v.get("location").and_then(|l| l.get(k)).and_then(|p| p.get("offset")).and_then(Value::as_u64);
        let mut checked = 0;
        let mut docs = corpus();
        docs.push(".Terms\n[horizontal]\nCPU:: The brain\nRAM:: Memory\n\n.Steps\n* one\n* two\n".to_string());
        for (n, text) in docs.iter().enumerate() {
            let Ok(composed) = run(text, &format!("place-{n}"), None, 1) else { continue };
            let units = full_units(&composed)?;
            for list in &composed.lists {
                let mut previous_end = None;
                for (k, unit) in units[list.clone()].iter().enumerate() {
                    let item = unit.tree.get("items").and_then(|i| i.get(0)).ok_or("a list unit without its item")?;
                    if item.get("location").and_then(|l| l.get(0)).and_then(|p| p.get("file")).is_some() {
                        continue;
                    }
                    let (start, end) = (offset(&unit.tree, 0), offset(&unit.tree, 1));
                    if k > 0 && start != offset(item, 0) || end != offset(item, 1) {
                        return Err(format!("doc {n} unit {k}: place {start:?}..{end:?}, item {:?}..{:?}\n{text}", offset(item, 0), offset(item, 1)));
                    }
                    let marker = comments(&unit.html).find(|c| c.tag == "B").and_then(|c| c.numbers);
                    let place = start.zip(end).and_then(|(s, e)| usize::try_from(s).ok().zip(usize::try_from(e).ok()));
                    if marker != place {
                        return Err(format!("doc {n} unit {k}: marker {marker:?}, place {place:?}"));
                    }
                    if previous_end.is_some_and(|p| start.is_none_or(|s| s < p)) {
                        return Err(format!("doc {n} unit {k}: overlaps the unit before"));
                    }
                    previous_end = end;
                    checked += 1;
                }
            }
        }
        assert!(checked > 400, "{checked} list units checked");
        Ok(())
    }

    #[test]
    fn sections_are_flat_units() -> TestResult {
        let text = "== One\n\nBody one.\n\n=== Deep\n\nBody deep.\n\n== Two\n\nBody two.\n";
        let units = full_units(&run(text, "sections", None, 1)?)?;
        assert_eq!(units.len(), 6);
        assert!(units[0].html.contains("<h2") && !units[0].html.contains("Body one"), "{}", units[0].html);
        assert!(units[2].html.contains("<h3"), "{}", units[2].html);
        Ok(())
    }

    /// Marker numbers are UTF-16 offsets of the caller's text, as the tree's: a line's `\r`,
    /// its trailing blanks, a byte order mark and characters outside the BMP move nothing.
    #[test]
    fn markers_count_the_callers_text_in_utf16() -> TestResult {
        let source = "\u{feff}中文 😀 one.  \r\n\r\n* item 😀 \r\n* two\t\r\n\r\nLast line\u{2028}same.";
        let composed = run(source, "utf16", None, 1)?;
        let positions = acdc_parser::SourcePositions::new(source);
        let mut checked = 0;
        for unit in &composed.units {
            let Unit::Changed { tree, html, .. } = unit else { return Err("full frame".into()) };
            let first = comments(html).find(|c| c.tag == "L" || (c.tag == "B" && !LIST_KINDS.contains(&c.kind)));
            let at = first.and_then(|c| c.numbers).map(|(s, _)| s);
            assert_eq!(at, unit_start(tree, &positions), "{html}");
            for c in comments(html).filter(|c| c.tag == "T") {
                let (s, e) = c.numbers.ok_or("run without numbers")?;
                let text: String = source.encode_utf16().skip(s).take(e + 1 - s).map(|u| char::from_u32(u32::from(u)).unwrap_or('?')).collect();
                assert!(!text.starts_with(char::is_whitespace) && !text.ends_with('\r'), "{text:?} in {html}");
            }
            checked += 1;
        }
        assert_eq!(checked, 4, "two paragraphs, two list items");
        Ok(())
    }

    #[test]
    fn markers_that_do_not_pair_are_an_error() -> TestResult {
        let positions = acdc_parser::SourcePositions::new("x");
        let options = builder().build().map_err(|e| e.to_string())?;
        let parsed = acdc_parser::parse("x", &options).map_err(|e| e.to_string())?;
        let annotations = crate::Annotations::of(&parsed, "x", &positions)?;
        let context = Context { syntax: Syntax::AsciiDoc, annotations: &annotations, places: Places { source: "x", positions: &positions }, document: (0, 0), attributes: (0, 0), keyed: 0 };
        let mut walk = Walk { places: &context.places, from: 0, to: usize::MAX, path: Vec::new(), out: Vec::new(), unplaced: false };
        let empty = acdc_parser::parse("", &options).map_err(|e| e.to_string())?;
        let mut none = Tree::new(empty.document());
        assert_eq!(none.count(&[])?, 0);
        assert!(marked_tree("<!--B Paragraph 0 3--><p>x</p>").and_then(|(_, marked)| walk.window(&marked, &mut none)).is_err());
        assert!(marked_tree("<!--B Paragraph 0 3--><p>x</p><!--/B-->").and_then(|(_, marked)| walk.window(&marked, &mut none)).is_err());
        Ok(())
    }

    /// Every node with a place, as a whole parse annotates it (`document_json`), without the
    /// child arrays composition cuts into units; a list's place is not compared, as each of its
    /// units stands at its own item.
    fn annotated_nodes(value: &Value, list_shell: bool, out: &mut Vec<String>, keys: &mut std::collections::BTreeSet<String>) {
        match value {
            Value::Array(items) => items.iter().for_each(|v| annotated_nodes(v, false, out, keys)),
            Value::Object(map) => {
                keys.extend(map.keys().cloned());
                if map.contains_key("location") && !list_shell {
                    let mut own = map.clone();
                    // A section's unit ends where its heading does (`build`), not where its blocks do.
                    if own.remove("blocks").is_some() && own.get("name").and_then(Value::as_str) == Some("section")
                        && let Some(location) = own.get_mut("location").and_then(Value::as_array_mut)
                    {
                        location.truncate(1);
                    }
                    if own.remove("items").is_some() {
                        own.remove("location");
                    }
                    out.push(Value::Object(own).to_string());
                }
                for (key, v) in map {
                    if !(list_shell && key != "items") {
                        annotated_nodes(v, false, out, keys);
                    }
                }
            }
            _ => {}
        }
    }

    const ANNOTATED: &str = "= Doc\n:icons: font\n:unused!:\n:attr: v\n:description: About it\n\n\
        == Section\n\n.Caption\n====\nExample {attr}.\n====\n\n\
        [source,ruby]\n----\nputs 1 # <1>\n----\n<1> One\n\n\
        NOTE: A note.\n\n[TIP%collapsible]\n====\nHidden.\n====\n\n\
        image::pic.png[Alt,300]\n\nimage:icon.png[I,20] and https://example.org[link].\n\n\
        [loweralpha]\n. a\n. b\n\n\
        [format=csv]\n|===\na,b\n|===\n\n\
        include::missing.adoc[]\n";

    /// What a keystroke composes is the whole parse, annotation by annotation: every node of
    /// every unit, the document beside the blocks and the fields beside the tree.
    #[test]
    fn composed_trees_carry_the_whole_parse_annotations() -> TestResult {
        let dir = std::env::temp_dir().join(format!("compose-annotations-{}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        fs::write(dir.join("part.adoc"), "of the file\n").map_err(|e| e.to_string())?;
        let file = dir.join("main.adoc").to_str().ok_or("temp path")?.to_string();
        let mut docs = corpus();
        docs.push(ANNOTATED.to_string());
        docs.push("++++\n<b>\ninclude::part.adoc[]\ninclude::missing.adoc[]\n</b>\n++++\n".to_string());
        let mut seen = std::collections::BTreeSet::new();
        let mut checked = 0;
        for (n, text) in docs.iter().enumerate() {
            let input = ComposeInput { syntax: Syntax::AsciiDoc, source: text, file: Some(&file), files: None, doc_key: &format!("annotations-{n}"), base_tick: None, tick: 1 };
            let Ok(composed) = compose(&input, builder()) else { continue };
            let options = builder().build().map_err(|e| e.to_string())?;
            let parsed = acdc_parser::parse_file_text(text, &file, &options).map_err(|e| e.to_string())?;
            let mut whole = crate::document_json(&parsed, text)?;
            let blocks = taken_array(&mut whole, "blocks");
            if let Some(object) = whole.as_object_mut() {
                object.remove("blocks");
                seen.extend(object.keys().cloned());
            }
            assert_eq!(composed.document, whole, "doc {n}: the document beside the blocks");
            let fields = crate::document_fields(&parsed);
            seen.extend(fields.iter().filter(|(_, v)| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty())).map(|(k, _)| k.clone()));
            assert_eq!(composed.fields, fields, "doc {n}: the fields beside the tree");
            let mut expected = Vec::new();
            annotated_nodes(&Value::Array(blocks), false, &mut expected, &mut seen);
            let mut actual = Vec::new();
            let mut ignored = std::collections::BTreeSet::new();
            for (index, unit) in composed.units.iter().enumerate() {
                let Unit::Changed { tree, .. } = unit else { return Err(format!("doc {n}: a full frame has a kept unit")) };
                let later_item = composed.lists.iter().any(|range| range.contains(&index) && range.start != index);
                // A section's unit copies its first block's title (`firstTitle`); the title stays
                // in that block, the next unit.
                let mut tree = tree.clone();
                if let Some(copy) = tree.as_object_mut().and_then(|object| object.remove("firstTitle")) {
                    let next = composed.units.get(index + 1).and_then(|u| match u { Unit::Changed { tree, .. } => tree.get("title"), Unit::Kept { .. } => None });
                    if next != Some(&copy) {
                        return Err(format!("doc {n}: unit {index}'s firstTitle is not the next unit's title"));
                    }
                }
                annotated_nodes(&tree, later_item, &mut actual, &mut ignored);
            }
            expected.sort();
            actual.sort();
            if expected != actual {
                let only_whole = expected.iter().find(|e| !actual.contains(e));
                let only_composed = actual.iter().find(|a| !expected.contains(a));
                return Err(format!("doc {n}: nodes differ\nwhole only: {only_whole:?}\ncomposed only: {only_composed:?}\n{text}"));
            }
            checked += 1;
        }
        assert!(checked > 400, "documents checked: {checked}");
        let annotations = [
            "captionPrefix", "sectionNumber", "numberingClass", "numberingType", "sectionKind", "sectionLevel",
            "calloutGuard", "media", "marker", "attributeReference", "unreadInclude", "pieces", "autoText", "targetLocation",
            "offset", "attributes", "includeDirectives", "doctitle", "description",
        ];
        let missing: Vec<_> = annotations.iter().filter(|k| !seen.contains(**k)).collect();
        assert!(missing.is_empty(), "fixture control: no document carries {missing:?}");
        Ok(())
    }

    #[test]
    fn the_written_document_is_read_once_as_the_parser_read_it() -> TestResult {
        // The preprocessor's `origin` is the input as written; the parser's places count the text
        // as read (trailing blanks dropped). One reader slices it, through `normalize`.
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../acdc-parser/src");
        let mut stack = vec![root];
        let mut readers = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
                let path = entry.map_err(|e| e.to_string())?.path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().and_then(|e| e.to_str()) != Some("rs") || path.file_name().is_some_and(|n| n.to_string_lossy().contains("test")) {
                    continue;
                }
                let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
                let code = text.split("#[cfg(test)]").next().unwrap_or("");
                for (n, line) in code.lines().enumerate() {
                    let trimmed = line.trim_start();
                    if !trimmed.starts_with("//") && (line.contains("result.origin") || line.contains("apply_written_texts(&")) {
                        readers.push(format!("{}:{}: {trimmed}", path.file_name().map(|n| n.to_string_lossy()).unwrap_or_default(), n + 1));
                    }
                }
            }
        }
        let through = readers.iter().filter(|r| r.contains("apply_written_texts(") && r.contains("Preprocessor::normalize(origin)")).count();
        let taken = readers.iter().filter(|r| r.contains("let origin = result.origin")).count();
        assert!(through == 1 && taken == 1 && readers.len() == 2, "the written document's readers: {readers:#?}");
        Ok(())
    }

    /// D337: every parse this crate makes goes through `parse_text`, or `parse_rst` for rST, which
    /// count them (`parse_count`), and the page's compose calls each once. A scan of every source file.
    #[test]
    fn every_parse_goes_through_parse_text() -> TestResult {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut outside = Vec::new();
        let (mut compose_calls, mut rst_calls) = (0, 0);
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let path = entry.map_err(|e| e.to_string())?.path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let text = fs::read_to_string(&path).map_err(|e| e.to_string())?;
            let code = text.split("#[cfg(test)]\nmod tests").next().unwrap_or("");
            let mut in_parse_text = false;
            for (n, line) in code.lines().enumerate() {
                if line.starts_with("pub(crate) fn parse_text(") || line.starts_with("pub(crate) fn parse_rst(") {
                    in_parse_text = true;
                } else if line.starts_with('}') {
                    in_parse_text = false;
                }
                let trimmed = line.trim_start();
                if trimmed.starts_with("//") {
                    continue;
                }
                for call in ["acdc_parser::parse(", "acdc_parser::parse_file_text(", "Lintable::lint(", "parse_file_text(source", "acdc_rst::parse"] {
                    if line.contains(call) && !in_parse_text {
                        outside.push(format!("{}:{}: {}", path.display(), n + 1, trimmed));
                    }
                }
                if path.ends_with("compose.rs") && line.contains("parse_text(") && !line.contains("fn parse_text") {
                    compose_calls += 1;
                }
                rst_calls += usize::from(path.ends_with("compose.rs") && line.contains("parse_rst("));
            }
        }
        outside.dedup();
        assert!(outside.is_empty(), "parses outside parse_text:\n{}", outside.join("\n"));
        assert_eq!(rst_calls, 1, "compose.rs calls parse_rst once");
        assert_eq!(compose_calls, 1, "compose.rs calls parse_text once (compose's own parse)");
        Ok(())
    }

    /// D337 / D680: lint reads the parse the last compose made, and only for the text, tick and
    /// document it was made of; anything else is no answer, never a parse of its own.
    #[test]
    fn lint_reads_only_the_last_compose() -> TestResult {
        let one = "= Doc\n\npara one   \n\n# A Markdown heading\n";
        let two = "= Doc\n\npara two\n";
        run(one, "last-a", None, 1)?;
        let linted = lint_last("last-a", 1, one).ok_or("no lint for the text just composed")?;
        assert!(!linted.is_empty(), "fixture control: the text has lint findings");
        let cases: [(&str, u32, &str); 4] = [("last-a", 1, two), ("last-a", 2, one), ("last-b", 1, one), ("", 1, one)];
        for (key, tick, text) in cases {
            assert_eq!(lint_last(key, tick, text), None, "{key} {tick} {text:?}");
        }
        run(two, "last-a", Some(1), 2)?;
        assert_eq!(lint_last("last-a", 1, one), None, "a later compose replaces the kept parse");
        assert!(lint_last("last-a", 2, two).is_some());
        run(two, "", None, 3)?;
        assert!(lint_last("last-a", 2, two).is_some(), "an unkeyed compose keeps nothing");
        Ok(())
    }

    #[test]
    fn lint_equals_separate_lint() -> TestResult {
        let mut differences = Vec::new();
        let mut checked = 0;
        for (n, text) in corpus().iter().enumerate() {
            if run(text, &format!("lint-{n}"), None, 1).is_err() {
                continue;
            }
            let linted = lint_last(&format!("lint-{n}"), 1, text).ok_or("the parse just composed is not kept")?;
            let options = acdc_lint::LintOptions::new(Vec::new());
            let Ok(report) = acdc_lint::Lintable::lint(text.as_str(), &options) else { continue };
            checked += 1;
            let separate: Vec<LintJson> = report.diagnostics().iter().map(crate::lint_diag_to_json).collect();
            if separate.len() != linted.len() {
                differences.push(format!("doc {n}: {} separate, {} composed", separate.len(), linted.len()));
            }
            for d in separate.iter().filter(|d| !linted.contains(d)) {
                differences.push(format!("doc {n}: only separate: {} {}", d.lint, d.message));
            }
            for d in linted.iter().filter(|d| !separate.contains(d)) {
                differences.push(format!("doc {n}: only composed: {} {}", d.lint, d.message));
            }
        }
        assert!(checked > 400, "checked {checked}");
        assert!(differences.is_empty(), "{} differences: {:#?}", differences.len(), &differences[..differences.len().min(40)]);
        Ok(())
    }

    /// A problem inside an included file is shown on each line of this document
    /// that includes it, once per line (user decision 2026-12-04); everything
    /// else equals linting this document alone.
    #[test]
    fn lint_of_included_content_moves_to_the_include_line() -> TestResult {
        let dir = std::env::temp_dir().join(format!("compose-lint-{}", std::process::id()));
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let main = "= Doc\n\nFirst sentence. Second sentence.\n\ninclude::part.adoc[]\n\nimage::own.png[]\n\ninclude::part.adoc[]\n\ninclude::outer.adoc[]\n";
        fs::write(dir.join("part.adoc"), "Included one.\n\nimage::pic.png[]\n").map_err(|e| e.to_string())?;
        fs::write(dir.join("outer.adoc"), "Outer.\n\ninclude::inner.adoc[]\n").map_err(|e| e.to_string())?;
        fs::write(dir.join("inner.adoc"), "image::deep.png[]\n").map_err(|e| e.to_string())?;
        let file = dir.join("main.adoc");
        compose(&ComposeInput { syntax: Syntax::AsciiDoc, source: main, file: file.to_str(), files: None, doc_key: "lint-include", base_tick: None, tick: 1 }, builder())?;
        let linted = lint_last("lint-include", 1, main).ok_or("the parse just composed is not kept")?;
        let report = acdc_lint::Lintable::lint(main, &acdc_lint::LintOptions::new(Vec::new())).map_err(|e| e.to_string())?;
        let mut expected: Vec<LintJson> = report.diagnostics().iter().map(crate::lint_diag_to_json).collect();
        let alt = |line| LintJson {
            lint: "image-alt-text".into(),
            level: "warn".into(),
            message: "image is missing alt text".into(),
            help: Some("add positional alt text or an `alt=` attribute".into()),
            line: Some(line),
            column: Some(1),
        };
        expected.extend([alt(5), alt(9), alt(11)]);
        let _ = fs::remove_dir_all(&dir);
        let mut got = linted;
        let order = |d: &LintJson| (d.line, d.column, d.lint.clone(), d.message.clone());
        got.sort_by_key(order);
        expected.sort_by_key(order);
        assert_eq!(got, expected);
        Ok(())
    }

    fn rst(source: &str, key: &str, base: Option<u32>, tick: u32) -> Result<Composed, String> {
        compose(&ComposeInput { syntax: Syntax::Rst, source, file: None, files: None, doc_key: key, base_tick: base, tick }, builder())
    }

    /// `rst` of the file at `main`: beside the files on disk when it is absolute, else beside those
    /// `acdc-rst`'s own tests include.
    fn rst_including(main: &str, source: &str, key: &str, base: Option<u32>, tick: u32) -> Result<Composed, String> {
        let on_disk = Path::new(main).is_absolute();
        let files = if on_disk { Vec::new() } else { rst_table(&["FILES"])? };
        let read = |path: &str| {
            Ok(if on_disk { fs::read(path).ok().map(|bytes| String::from_utf8_lossy(&bytes).into_owned()) } else { files.iter().find(|row| row[0] == path).map(|row| row[1].clone()) })
        };
        compose(&ComposeInput { syntax: Syntax::Rst, source, file: Some(main), files: Some(&read), doc_key: key, base_tick: base, tick }, builder())
    }

    /// The sources `acdc-rst`'s own tests read.
    fn rst_samples() -> Result<Vec<String>, String> {
        // `KINDS` names its rows first.
        let out: Vec<String> = rst_table(&["KINDS", "WRITTEN", "UNKNOWN", "EDGES"])?.into_iter().map(|row| row[usize::from(row.len() == 3)].clone()).collect();
        assert!(out.len() > 90, "fixture control: {} samples", out.len());
        Ok(out)
    }

    /// The texts in each row of the tables `names` of `acdc-rst`'s own tests.
    fn rst_table(names: &[&str]) -> Result<Vec<Vec<String>>, String> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../acdc-rst/tests/convert.rs");
        let tree = syn::parse_file(&fs::read_to_string(path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let mut out = Vec::new();
        for item in &tree.items {
            let syn::Item::Const(table) = item else { continue };
            if !names.iter().any(|name| table.ident == name) {
                continue;
            }
            let syn::Expr::Reference(rows) = &*table.expr else { return Err(format!("{} is no table", table.ident)) };
            let syn::Expr::Array(rows) = &*rows.expr else { return Err(format!("{} is no table", table.ident)) };
            for row in &rows.elems {
                let cells: Vec<&syn::Expr> = match row {
                    syn::Expr::Tuple(row) => row.elems.iter().collect(),
                    row => vec![row],
                };
                let texts = cells.into_iter().filter_map(|cell| match cell {
                    syn::Expr::Lit(syn::ExprLit { lit: syn::Lit::Str(text), .. }) => Some(text.value()),
                    _ => None,
                });
                out.push(texts.collect());
            }
        }
        Ok(out)
    }

    /// `text` with what the characters `&`, `<`, `>` and the quotes are written as read back.
    fn unescaped(text: &str) -> String {
        text.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&#8203;", "\u{200b}").replace("&#160;", "\u{a0}").replace("&amp;", "&")
    }

    /// The text of `html`, its tags and comments left out.
    fn shown_text(html: &str) -> String {
        let mut out = String::new();
        let mut rest = html;
        while let Some(at) = rest.find('<') {
            out.push_str(&rest[..at]);
            let close = if rest[at..].starts_with("<!--") { "-->" } else { ">" };
            rest = rest[at..].find(close).map_or("", |end| &rest[at + end + close.len()..]);
        }
        out.push_str(rest);
        unescaped(&out)
    }

    fn rst_html(composed: &Composed) -> String {
        let units = composed.units.iter().map(|unit| match unit {
            Unit::Changed { html, .. } => html.as_str(),
            Unit::Kept { .. } => "",
        });
        let notes = composed.footnotes.iter().map(|note| match note {
            Note::Changed { html, .. } => html.as_str(),
            Note::Kept { .. } => "",
        });
        composed.header.as_deref().into_iter().chain(units).chain(notes).collect()
    }

    /// What the page holds of a unit: its HTML and tree, each place in them moved by an edit as
    /// the page moves a kept unit's (D725).
    #[derive(Debug, Clone, PartialEq)]
    struct PageUnit {
        html: String,
        tree: Value,
        start: Option<usize>,
    }

    impl PageUnit {
        /// The end a heading's marker gives, its section's, moves with any change inside the
        /// section and is no part of the heading (`write_relative`): written as its start.
        fn leave_section_end(&mut self) {
            let Some(open) = comments(&self.html).next().filter(|open| open.tag == "B" && open.kind == "Section") else { return };
            if let Some((start, _)) = open.numbers {
                let (at, kind) = (open.at.clone(), open.kind_token());
                let chain = open.chain.map_or_default(|chain| format!(" @{chain}"));
                self.html.replace_range(at, &format!("<!--B {kind} {start} {start}{chain}-->"));
            }
        }
    }

    /// ` @chain field` as `c` says it, or nothing.
    fn after_numbers<'h>(html: &'h str, c: &Comment<'_>) -> &'h str {
        let body = &html[c.at.start..c.at.end - 3];
        body.find(" @").or_else(|| c.field.map(|field| body.len() - field.len() - 1)).map_or("", |at| &body[at..])
    }

    /// `html` without the numbers of what an include brought in: the page places it by the tree's
    /// `includeLine`, never by them (adoc-compose.ts reads a marker's `chain` first).
    fn without_included_numbers(html: &str) -> String {
        let (mut out, mut last) = (String::new(), 0);
        for c in comments(html).filter(|c| c.chain.is_some()) {
            out.push_str(&html[last..c.at.start]);
            last = c.at.end;
            out.push_str(&format!("<!--{} {}{}-->", c.tag, c.kind_token(), after_numbers(html, &c)));
        }
        out + &html[last..]
    }

    fn after_edit(at: usize, edit: EditSpan) -> usize {
        if at >= edit.old_end { at + edit.new_end - edit.old_end } else { at }
    }

    fn html_moved(html: &str, moved: impl Fn(usize) -> usize) -> String {
        let (mut out, mut last) = (String::new(), 0);
        for c in comments(html) {
            let Some((s, e)) = c.numbers else { continue };
            out.push_str(&html[last..c.at.start]);
            last = c.at.end;
            let kind = if c.kind.is_empty() { String::new() } else { format!(" {}", c.kind_token()) };
            out.push_str(&format!("<!--{}{kind} {} {}{}-->", c.tag, moved(s), moved(e), after_numbers(html, &c)));
        }
        out + &html[last..]
    }

    fn tree_after_edit(tree: &mut Value, edit: EditSpan) {
        match tree {
            Value::Array(items) => items.iter_mut().for_each(|item| tree_after_edit(item, edit)),
            Value::Object(map) => {
                let offset = map.get("offset").and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
                if let (Some(offset), Some(line)) = (offset, map.get("line").and_then(Value::as_i64)) {
                    map.insert("offset".into(), Value::from(after_edit(offset, edit)));
                    let by = if offset >= edit.old_end { i64::try_from(edit.lines).unwrap_or(0) } else { 0 };
                    map.insert("line".into(), Value::from(line + by));
                }
                map.values_mut().for_each(|value| tree_after_edit(value, edit));
            }
            _ => {}
        }
    }

    /// `includeLine` in `tree`, from line `from` on, moved by `lines`.
    fn move_directives(tree: &mut Value, from: usize, lines: isize) {
        match tree {
            Value::Array(items) => items.iter_mut().for_each(|item| move_directives(item, from, lines)),
            Value::Object(map) => {
                let line = map.get("includeLine").and_then(Value::as_u64).and_then(|line| usize::try_from(line).ok());
                if let Some(line) = line.filter(|&line| line >= from) {
                    map.insert("includeLine".into(), Value::from(line.saturating_add_signed(lines)));
                }
                map.values_mut().for_each(|value| move_directives(value, from, lines));
            }
            _ => {}
        }
    }

    /// The page after `composed`, from what it showed before.
    fn page_units(shown: &[PageUnit], composed: &Composed) -> Result<Vec<PageUnit>, String> {
        let taken = |unit: &Unit| match unit {
            Unit::Changed { tree, html, start, .. } => Ok(PageUnit { html: html.clone(), tree: tree.clone(), start: *start }),
            Unit::Kept { index, from, start } => {
                let edit = composed.edit.ok_or("a unit kept without an edit")?;
                let mut unit = shown.get(*from).cloned().ok_or_else(|| format!("unit {index} kept from {from} past {}", shown.len()))?;
                // The page moves a unit that stands elsewhere now, and one it is told reaches past the edit.
                if start.is_some_and(|at| unit.start != Some(at) || at >= edit.new_end) || composed.reaching.contains(index) {
                    // Its marks by as much as its start moves (asciidoc.ts `unitHtml`), its places by the edit.
                    // Those of one without a start are all on one side of the edit.
                    let by = start.zip(unit.start).map(|(now, was)| now.cast_signed() - was.cast_signed());
                    unit.html = html_moved(&unit.html, |at| by.map_or_else(|| after_edit(at, edit), |by| at.saturating_add_signed(by)));
                    tree_after_edit(&mut unit.tree, edit);
                }
                unit.start = *start;
                Ok(unit)
            }
        };
        composed.units.iter().map(taken).collect()
    }

    /// `compose` of rST, a panic told as a refusal.
    fn rst_caught(source: &str, key: &str, base: Option<u32>, tick: u32) -> Result<Composed, String> {
        caught(rst, source, key, base, tick)
    }

    fn caught(compose: impl Fn(&str, &str, Option<u32>, u32) -> Result<Composed, String>, source: &str, key: &str, base: Option<u32>, tick: u32) -> Result<Composed, String> {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compose(source, key, base, tick))).unwrap_or_else(|panic| {
            let said = panic.downcast_ref::<String>().cloned().or_else(|| panic.downcast_ref::<&str>().map(|s| (*s).to_string()));
            Err(format!("panicked: {}", said.unwrap_or_default()))
        })
    }

    /// A letter typed in a paragraph composes that paragraph alone, whatever stands beside it.
    #[test]
    fn a_letter_composes_its_paragraph_alone_beside_anything() -> TestResult {
        let mut whole = Vec::new();
        let mut typed = |syntax: Syntax, before: &str, after: &str| -> TestResult {
            for (n, word) in ["Plain words here.", "Plain wordés here."].into_iter().enumerate() {
                let compose_at = |word: &str, base: Option<u32>, tick: u32| {
                    let source = format!("{before}{word}\n\n{after}");
                    compose(&ComposeInput { syntax, source: &source, file: None, files: None, doc_key: &format!("beside-{n}"), base_tick: base, tick }, builder())
                };
                compose_at("Plain words here.", None, 1)?;
                if let Some(why) = compose_at(word.replace("here", "herex").as_str(), Some(1), 2)?.whole_because {
                    whole.push(format!("{syntax:?} {why}: {before:?} {after:?}"));
                }
            }
            Ok(())
        };
        for syntax in [Syntax::AsciiDoc, Syntax::Rst] {
            for far in ["Naïve “words”.\n\n", "中文的一段话，很长很长。\n\n", "Smile 😀 and 😀.\n\n", "ü\n\n* é one\n* é two\n\n"] {
                typed(syntax, far, "")?;
                typed(syntax, far, far)?;
                typed(syntax, "", far)?;
                typed(syntax, &far.repeat(20), "Last.\n")?;
            }
        }
        for sample in rst_samples()? {
            typed(Syntax::Rst, "First words.\n\n", &sample)?;
        }
        typed(Syntax::Rst, "First words.\n\nCode\nfollows\n::\n\n  code\n\n", "Last ::\n\n  code\n\nWords\n::\n\n  code\n")?;
        // A `::` with nothing indented below it yet.
        typed(Syntax::Rst, "First words.\n\n* one::\n* two\n\n", "1. one::\n2. two::\n\nLast::\n\nWords.\n")?;
        assert!(whole.is_empty(), "{} composed whole:\n{}", whole.len(), whole.join("\n"));
        Ok(())
    }

    /// A letter typed at each of `at` in `text`, of `AsciiDoc`, and taken out again: where the page
    /// is then not what a compose from nothing gives, and how many letters composed only the edit.
    fn asciidoc_typed(text: &str, at: &[usize], key: &str) -> Result<(Vec<(usize, String)>, usize), String> {
        let new_page = || RstPage { asciidoc: true, ..RstPage::default() };
        let (mut wrong, mut local) = (Vec::new(), 0);
        let mut page = new_page();
        page.step(text, key)?;
        for &at in at {
            let mut typed = text.to_string();
            typed.insert(at, 'x');
            let done = page.step(&typed, key).and_then(|typed| {
                local += usize::from(typed.whole_because.is_none());
                page.step(text, key)
            });
            if let Err(why) = done {
                wrong.push((at, why));
                page = new_page();
                page.step(text, key)?;
            }
        }
        Ok((wrong, local))
    }

    /// `text` and the same text in letters of more than one byte, places and structure alike:
    /// typing is wrong nowhere it is not wrong in the plain text too, and composes only the edit
    /// as often. How many letters were typed, and how many composed only the edit.
    fn other_scripts_type_as_plain(name: &str, text: &str, every: usize) -> Result<(usize, usize), String> {
        // Lines of words alone: names, macros and attributes stay as they are.
        let words = |line: &str| line.len() > 20 && line.chars().all(|c| c.is_ascii_alphabetic() || " ,.".contains(c));
        let other: String = text.split_inclusive('\n').map(|line| if words(line.trim_end()) { line.replace('e', "é").replace('o', "中") } else { line.to_string() }).collect();
        let places = |text: &str| text.char_indices().step_by(every).map(|(at, _)| at).collect::<Vec<_>>();
        let (at_plain, at_other) = (places(text), places(&other));
        let (plain_wrong, plain_local) = asciidoc_typed(text, &at_plain, &format!("plain-{name}"))?;
        let (wrong, local) = asciidoc_typed(&other, &at_other, &format!("other-{name}"))?;
        let nth = |places: &[usize], at: usize| places.iter().position(|&place| place == at);
        let known: Vec<_> = plain_wrong.iter().map(|(at, _)| nth(&at_plain, *at)).collect();
        let new: Vec<String> = wrong.iter().filter(|(at, _)| !known.contains(&nth(&at_other, *at))).map(|(at, why)| format!("at {at}: {}", why.chars().take(900).collect::<String>())).collect();
        if new.is_empty() && local == plain_local {
            return Ok((at_other.len(), local));
        }
        Err(format!("{name}: of {} letters {local} composed only the edit, {plain_local} in the plain text; wrong here alone: {}", at_other.len(), new.join("\n")))
    }

    #[test]
    fn asciidoc_in_other_scripts_is_typed_in_as_in_plain_letters() -> TestResult {
        let doc = "= The document title here\n:name: value\n\nOpening words of some length here.\n\n.A title\nA titled paragraph with *bold* text.\n\n== One\n\nMore words of the first section, no more.\n\n* first item of the list\n* second item\n** below the second one\n\nterm:: what it means in other words\n\n[[here]]\n.Table\n|===\n|one |two words\n\n|three |four\n|===\n\n=== Below\n\nSee <<here>> and http://a.b/c[the pages].footnote:[A note.]\n\n----\ncode here\n----\n\n== Two\n\nThe last words of the document, over and out.\n";
        let (typed, local) = other_scripts_type_as_plain("one of each", doc, 1)?;
        assert!(local * 2 > typed, "fixture control: {local} of {typed} composed only the edit");
        Ok(())
    }

    /// PROBE: what of `text` leaves its frame without places.
    fn probe_unplaced(syntax: Syntax, text: &str) -> Result<Vec<(String, String)>, String> {
        probe_opened(syntax, text, |source, key, base, tick| compose(&ComposeInput { syntax, source, file: None, files: None, doc_key: key, base_tick: base, tick }, builder()))
    }

    fn probe_opened(syntax: Syntax, text: &str, how: impl Fn(&str, &str, Option<u32>, u32) -> Result<Composed, String>) -> Result<Vec<(String, String)>, String> {
        let opened = caught(how, text, "probe", None, 0)?;
        let frame = base_frame(syntax, "probe", 0).ok_or("no frame")?;
        let tree = |at: usize| match &opened.units[at] {
            Unit::Changed { tree, .. } => tree.clone(),
            Unit::Kept { .. } => Value::Null,
        };
        let name = |at: usize| {
            let tree = tree(at);
            let name = tree.get("name").or_else(|| tree.pointer("/items/0/name")).and_then(Value::as_str).unwrap_or("?").to_string();
            format!("{name}{}", if frame.units[at].seat.item.is_some() { " item" } else { "" })
        };
        let mut out = Vec::new();
        for (at, pair) in frame.units.windows(2).enumerate() {
            let (above, unit) = (pair[0].seat, pair[1].seat);
            if unit.range.0 >= above.range.1 || unit.range.0 == above.range.0 {
                continue;
            }
            let from = above.range.0.min(unit.range.0);
            let slice: String = text[from..above.range.1.max(unit.range.1).min(text.len())].chars().take(400).collect();
            let kind = if unit.range == (0, 0) { "no place" } else { "inside the one above" };
            out.push((format!("{kind}: {} after {}", name(at + 1), name(at)), format!("{:?} {:?} {}\n{slice}", above.range, unit.range, tree(at + 1).get("location").unwrap_or(&Value::Null))));
        }
        if out.is_empty() && !frame.placed {
            out.push(("not placed, nothing overlaps".into(), format!("{:?}", frame.units.iter().map(|u| u.seat.range).take(6).collect::<Vec<_>>())));
        }
        if !out.is_empty() && frame.placed {
            out.push(("PLACED THOUGH".into(), String::new()));
        }
        Ok(out)
    }

    #[test]
    #[ignore = "PROBE"]
    fn probe_typed_into_meeting() -> TestResult {
        let above = ["", "Words.\n\n", "..... five\n\n", "== Head\n\n", "== Head\n\nWords.\n\n", "|===\n|a\n|===\n\n"];
        let below = ["Last words.\n", "== Next\n\nLast.\n", "* item\n* other\n", "----\ncode\n----\n", "|===\n|a\n|===\n", "image::b.png[]\n"];
        // (`@` is where it is typed, what is typed)
        let typed = [
            ("[#an-id]\n@\n", "// c\n"), ("[#an-id]\n\n@\n", "// c"), ("[#an-id]\n@", ":name: value\n"), (".Title\n\n@\n", "// c"), ("[#an-id]\n\n@c\n\n", "// "),
            ("@\n// c\n\n", "[#an-id]"), ("@\n\n// c\n\n", "[#an-id]"), ("@\n// c\n\n// d\n\n", "[#an-id]"), ("@\n\n// c\n\n// d\n\n// e\n\n", ".Title"), ("@\n:name: value\n\n// d\n\n", "[#an-id]"),
            ("@\n// c\n\n:name: value\n\n////\nd\n////\n\n", "[.role]"), ("@\n\n:name: value\n\n:other: value\n\n", "[[an-id]]"),
        ];
        let (mut steps, mut wrong) = (0, std::collections::BTreeMap::<String, (usize, String)>::new());
        let mut told: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
        for a in above {
            for (around, what) in typed {
                for b in below {
                    for far in ["After.\n", "[#far]\n\n// far\n\nAfter.\n"] {
                        let text = format!("Opening.\n\n{a}{around}{b}\n{far}");
                        let at = text.find('@').ok_or("no place")?;
                        let of = |n: usize| text.replacen('@', &what[..n], 1);
                        let mut page = RstPage { asciidoc: true, ..RstPage::default() };
                        let sizes = (0..=what.len()).chain((0..what.len()).rev());
                        for (n, size) in sizes.enumerate() {
                            steps += 1;
                            match page.step(&of(size), "typed-into") {
                                Ok(done) if n > 0 => *told.entry(format!("{:?}", done.whole_because)).or_default() += 1,
                                Ok(_) => {}
                                Err(why) => {
                                    let kind = why.chars().take(90).filter(|c| !c.is_ascii_digit()).collect::<String>();
                                    wrong.entry(kind).or_insert_with(|| (0, format!("at {at} step {n} typed {:?} of {what:?} in {text:?}: {}", &what[..size], why.chars().take(900).collect::<String>()))).0 += 1;
                                    break;
                                }
                            }
                        }
                    }
                }
            }
        }
        println!("TYPED {steps} steps, told {told:?}");
        wrong.iter().for_each(|(kind, (n, first))| println!("WRONG {n} x {kind}\n   {first}"));
        Ok(())
    }

    #[test]
    #[ignore = "PROBE"]
    fn probe_smallest() -> TestResult {
        let text = fs::read_to_string(std::env::var("PROBE_FILE").map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let mut lines: Vec<&str> = text.lines().collect();
        let hit = |lines: &[&str]| probe_unplaced(Syntax::AsciiDoc, &(lines.join("\n") + "\n")).is_ok_and(|list| !list.is_empty());
        let mut size = lines.len() / 2;
        while size > 0 {
            let (mut at, mut cut) = (0, false);
            while at < lines.len() {
                let mut fewer = lines.clone();
                fewer.drain(at..(at + size).min(lines.len()));
                if hit(&fewer) {
                    (lines, cut) = (fewer, true);
                } else {
                    at += size;
                }
            }
            if !cut {
                size /= 2;
            }
        }
        println!("SMALLEST\n{}\nEND {:?}", lines.join("\n"), probe_unplaced(Syntax::AsciiDoc, &(lines.join("\n") + "\n"))?);
        Ok(())
    }

    #[test]
    #[ignore = "PROBE"]
    fn probe_unplaced_everywhere() -> TestResult {
        let mut found: std::collections::BTreeMap<String, (std::collections::BTreeSet<String>, usize, String)> = std::collections::BTreeMap::new();
        let mut read: std::collections::BTreeMap<String, (usize, usize, usize)> = std::collections::BTreeMap::new();
        let mut look = |corpus: &str, syntax: Syntax, name: &str, text: &str, part: Option<&str>| {
            let count = read.entry(corpus.to_string()).or_default();
            let seen = match (part, syntax) {
                (None, _) => probe_unplaced(syntax, text),
                (Some("DISK"), Syntax::Rst) => probe_opened(syntax, text, |source, key, base, tick| rst_including(name, source, key, base, tick)),
                (Some("DISK"), Syntax::AsciiDoc) => probe_opened(syntax, text, |source, key, base, tick| compose(&ComposeInput { syntax, source, file: Some(name), files: None, doc_key: key, base_tick: base, tick }, builder())),
                (Some(part), _) => probe_opened(syntax, text, |source, key, base, tick| including(syntax == Syntax::AsciiDoc, source, part.to_string(), key, base, tick)),
            };
            match seen {
                Ok(list) => {
                    count.0 += 1;
                    count.1 += usize::from(!list.is_empty());
                    for (kind, what) in list {
                        let entry = found.entry(format!("{corpus} | {kind}")).or_insert_with(|| (Default::default(), 0, format!("{name}: {what}")));
                        entry.0.insert(name.to_string());
                        entry.1 += 1;
                    }
                }
                Err(why) => {
                    count.2 += 1;
                    println!("REFUSED {corpus} {name}: {}", why.chars().take(200).collect::<String>());
                }
            }
        };
        let mut folders: Vec<(String, std::path::PathBuf)> = std::env::var("PROBE_DIRS").unwrap_or_default().split(':').filter(|d| !d.is_empty()).map(|d| (Path::new(d).file_name().map_or_default(|n| n.to_string_lossy().into_owned()), d.into())).collect();
        while let Some((corpus, folder)) = folders.pop() {
            for entry in fs::read_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))? {
                let path = entry.map_err(|e| e.to_string())?.path();
                if path.is_dir() {
                    folders.push((corpus.clone(), path));
                    continue;
                }
                let syntax = match path.extension().and_then(|e| e.to_str()) {
                    Some("adoc") => Syntax::AsciiDoc,
                    Some("rst") => Syntax::Rst,
                    _ => continue,
                };
                if let Ok(text) = fs::read_to_string(&path) {
                    look(&format!("{corpus} {syntax:?}"), syntax, &path.display().to_string(), &text, None);
                    look(&format!("{corpus} {syntax:?} with its includes"), syntax, &path.display().to_string(), &text, Some("DISK"));
                }
            }
        }
        let samples = rst_samples()?;
        for (n, sample) in samples.iter().enumerate() {
            look("rst samples", Syntax::Rst, &format!("sample {n}"), sample, None);
            for (m, other) in samples.iter().enumerate() {
                look("rst sample pairs", Syntax::Rst, &format!("samples {n} {m}"), &format!("{sample}\n\n{other}\n\nLast.\n"), None);
            }
        }
        for (syntax, kinds, places, directive) in [(Syntax::AsciiDoc, &INCLUDED_ADOC[..], &AT_ADOC[..], "include::part.adoc[]"), (Syntax::Rst, &INCLUDED_RST[..], &AT_RST[..], ".. include:: part.rst")] {
            for kind in kinds {
                for place in places {
                    let page = format!("First.\n\n{}\n\nLast.\n", place.replace('@', directive));
                    look(&format!("generated-include {syntax:?}"), syntax, &format!("{place:?} {kind:?}"), &page, Some(&format!("{kind}\n")));
                }
                if syntax == Syntax::AsciiDoc {
                    for mark in ["[#an-id]\n", ".Title\n"] {
                        for gap in ["\n", "\n// c\n\n", ":name: value\n"] {
                            look("generated-include after marks", syntax, &format!("{mark:?} {gap:?} {kind:?}"), &format!("First.\n\n{mark}{gap}{directive}\n\nLast.\n"), Some(&format!("{kind}\n")));
                            look("generated-include of marks", syntax, &format!("{mark:?} {gap:?} {kind:?}"), &format!("First.\n\n{directive}\n{kind}\n\nLast.\n"), Some(&format!("{mark}{gap}")));
                        }
                    }
                }
            }
        }
        let above = ["", "Words.\n\n", "* one\n* two\n\n", "* one\n** two\n\n", ". one\n\n", "term:: text\n\n", "----\ncode\n----\n\n", "====\nInside.\n====\n\n", "|===\n|a\n|===\n\n", "== Head\n\n", "== Head\n\nWords.\n\n", "* one\n+\nmore\n\n", "----\ncode <1>\n----\n<1> what\n\n", "image::a.png[]\n\n", "'''\n\n", "NOTE: Words.\n\n"];
        let marks = ["", "[#an-id]\n", "[[an-id]]\n", ".Title\n", "[.role]\n", "[quote]\n", "[NOTE]\n", ".Title\n[#an-id]\n", "[#an-id]\n[.role]\n"];
        let gaps = ["", "\n", "// c\n", "\n// c\n", "// c\n\n", "\n// c\n\n", "////\nc\n////\n", "////\nc\n////\n\n", ":name: value\n", ":name: value\n\n", "ifdef::x[]\nendif::[]\n\n", "// c\n[.two]\n", "\n\n\n"];
        let below = ["Last words.\n", "== Next\n\nLast.\n", "=== Under\n\nLast.\n", "* item\n* other\n", ". item\n", "term:: text\n", "----\ncode\n----\n", "====\nIn.\n====\n", "|===\n|a\n|===\n", "image::b.png[]\n", "'''\n", "NOTE: Words.\n", "toc::[]\n", " literal\n", "<<<\n", ""];
        for a in above {
            for m in marks {
                for g in gaps {
                    for b in below {
                        for tail in ["", "\nAfter.\n"] {
                            look("generated", Syntax::AsciiDoc, &format!("{a:?} {m:?} {g:?} {b:?} {tail:?}"), &format!("{a}{m}{g}{b}{tail}"), None);
                        }
                    }
                }
            }
        }
        for (corpus, (documents, wrong, refused)) in &read {
            println!("READ {corpus}: {documents} documents, {wrong} not placed, {refused} refused");
        }
        for part in 0..4 {
            let mut tally: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
            for name in found.iter().filter(|(kind, _)| kind.starts_with("generated")).flat_map(|(_, (names, ..))| names).collect::<std::collections::BTreeSet<_>>() {
                *tally.entry(name.trim_matches('"').split("\" \"").nth(part).unwrap_or_default().to_string()).or_default() += 1;
            }
            tally.iter().for_each(|(value, n)| println!("PART {part} {n:>6} {value}"));
        }
        for (kind, (names, times, first)) in &found {
            if !kind.starts_with("generated") {
                names.iter().take(60).for_each(|name| println!("NAME {name}"));
            }
            println!("KIND {kind}: {} documents, {times} times\n--- {first}\n---", names.len());
        }
        Ok(())
    }

    /// Real files, a letter at forty places of each.
    #[test]
    #[ignore = "real files: GLYPH_ADOC_CORPUS=<dir> cargo test --release -p acdc-glyph-wasm --lib asciidoc_real_files -- --ignored --nocapture"]
    fn asciidoc_real_files_in_other_scripts_are_typed_in_as_in_plain_letters() -> TestResult {
        let dir = std::env::var("GLYPH_ADOC_CORPUS").map_err(|_| "GLYPH_ADOC_CORPUS is not set: a folder of AsciiDoc files")?;
        let (mut folders, mut files) = (vec![std::path::PathBuf::from(dir)], Vec::new());
        while let Some(folder) = folders.pop() {
            for entry in fs::read_dir(&folder).map_err(|e| format!("{}: {e}", folder.display()))? {
                let path = entry.map_err(|e| e.to_string())?.path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.extension().is_some_and(|e| e == "adoc") {
                    files.push(path);
                }
            }
        }
        files.sort();
        let (mut wrong, mut read, mut typed, mut local) = (Vec::new(), 0, 0, 0);
        for path in &files {
            let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
            if !(200..20_000).contains(&text.len()) || !text.is_ascii() || caught(run, &text, "", None, 0).is_err() {
                continue;
            }
            read += 1;
            match other_scripts_type_as_plain(&path.display().to_string(), &text, text.len() / 40 + 1) {
                Ok((letters, alone)) => (typed, local) = (typed + letters, local + alone),
                Err(why) => wrong.push(why),
            }
        }
        println!("{} files, {read} read, {typed} letters, {local} composed only the edit, {} files wrong", files.len(), wrong.len());
        assert!(wrong.is_empty(), "{}", wrong.iter().take(12).cloned().collect::<Vec<_>>().join("\n"));
        assert!(read > 100, "fixture control: {read} files");
        Ok(())
    }

    #[test]
    fn rst_compose_keeps_unchanged_units() -> TestResult {
        rst("One *a*.\n\nTwo.\n\nThree ``c``.\n", "rst-kept", None, 1)?;
        let composed = rst("One *a*.\n\nTwo, longer.\n\nThree ``c``.\n", "rst-kept", Some(1), 2)?;
        assert_eq!(composed.whole_because, None);
        assert_eq!(composed.near, Some(NearSpan { at: 1, gone: 1, made: 1, shift: 8 }));
        assert_eq!(composed.units[0], Unit::Kept { index: 0, from: 0, start: Some(0) });
        assert!(matches!(&composed.units[1], Unit::Changed { index: 1, html, start: Some(10), .. } if shown_text(html).trim() == "Two, longer."), "{:?}", composed.units[1]);
        assert_eq!(composed.units[2], Unit::Kept { index: 2, from: 2, start: Some(24) });
        assert_eq!(composed.units.len(), 3);
        Ok(())
    }

    /// Typed character by character, the page made of what is kept and what is sent is, to every
    /// place in it, the page composed from nothing.
    #[test]
    fn rst_frame_equals_a_fresh_compose() -> TestResult {
        let (mut wrong, mut steps, mut kept) = (Vec::new(), 0, 0);
        for (n, sample) in rst_samples()?.iter().enumerate() {
            let key = format!("rst-typed-{n}");
            let mut page = RstPage::default();
            for (end, c) in sample.char_indices() {
                let text = &sample[..end + c.len_utf8()];
                steps += 1;
                match page.step(text, &key) {
                    Ok(typed) => kept += typed.units.iter().filter(|unit| matches!(unit, Unit::Kept { .. })).count(),
                    Err(why) => {
                        wrong.push(format!("{text:?}: {why}"));
                        break;
                    }
                }
            }
        }
        assert!(wrong.is_empty(), "{} samples:\n{}", wrong.len(), wrong.join("\n"));
        assert!(steps > 3000 && kept > 1000, "fixture control: {steps} steps, {kept} units kept");
        Ok(())
    }

    /// What the page holds of an rST document, or of an `AsciiDoc` one, made of what each compose
    /// kept and sent.
    #[derive(Default)]
    struct RstPage {
        asciidoc: bool,
        /// Its path, when the files it includes are read.
        main: Option<String>,
        /// The text of the one file it includes (`including`).
        part: Option<String>,
        units: Vec<PageUnit>,
        rows: Vec<PageRow>,
        notes: Vec<(u32, Option<String>, String, usize, usize)>,
        base: Option<u32>,
    }

    impl RstPage {
        /// Compose `text` over the page; `Err` when what the page then holds is not, to every
        /// place in it, what a compose from nothing gives.
        fn step(&mut self, text: &str, key: &str) -> Result<Composed, String> {
            let tick = self.base.map_or(0, |base| base + 1);
            let (asciidoc, main, part) = (self.asciidoc, self.main.clone(), self.part.clone());
            let compose = |source: &str, key: &str, base: Option<u32>, tick: u32| match &main {
                _ if part.is_some() => including(asciidoc, source, part.clone().unwrap_or_default(), key, base, tick),
                _ if asciidoc => run(source, key, base, tick),
                Some(main) => rst_including(main, source, key, base, tick),
                None => rst(source, key, base, tick),
            };
            let fresh = caught(compose, text, "", None, 0).map_err(|why| format!("refused: {why}"))?;
            let typed = caught(compose, text, key, self.base, tick).map_err(|why| format!("typed, refused: {why}"))?;
            // The page is told of the near units alone: every other is the frame's, moved by `shift`.
            if let Some(span) = typed.near {
                for (index, unit) in typed.units.iter().enumerate().filter(|(index, _)| !(span.at..span.at + span.made).contains(index)) {
                    let (from, by) = if index < span.at { (index, 0) } else { (index - span.made + span.gone, span.shift) };
                    let start = self.units.get(from).and_then(|unit| unit.start).map(|start| start.saturating_add_signed(by));
                    if *unit != (Unit::Kept { index, from, start }) {
                        return Err(format!("unit {index} outside {span:?} is {unit:?}, the page takes the frame's {from} at {start:?}"));
                    }
                }
            }
            self.units = page_units(&self.units, &typed)?;
            if let Some(edit) = typed.edit {
                // The page moves the directives of what it kept by their lines (`movePlacesBy`).
                let before = String::from_utf16_lossy(&text.encode_utf16().take(edit.at).collect::<Vec<_>>());
                let line = before.matches('\n').count() + if before.is_empty() || before.ends_with('\n') { 1 } else { 2 };
                let kept = self.units.iter_mut().zip(&typed.units).filter(|(_, unit)| matches!(unit, Unit::Kept { .. }));
                kept.for_each(|(unit, _)| move_directives(&mut unit.tree, line, edit.lines));
            }
            self.units.iter_mut().for_each(PageUnit::leave_section_end);
            self.rows = applied_rows(&self.rows, &typed.rows, self.base)?;
            self.notes = self.notes_after(&typed)?;
            self.base = Some(tick);
            let mut fresh_units = page_units(&[], &fresh)?;
            fresh_units.iter_mut().for_each(PageUnit::leave_section_end);
            if self.main.is_some() || self.part.is_some() {
                // The page draws nothing where the two name different files (adoc-compose.ts).
                for unit in &fresh_units {
                    if let Some(mark) = comments(&unit.html).next().filter(|mark| mark.tag == "B" && LIST_KINDS.contains(&mark.kind)) {
                        let files = |tree: &Value| tree.pointer("/location/0/file").and_then(Value::as_array).map(|files| files.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>());
                        if mark.chain.map(decode_chain) != files(&unit.tree) {
                            return Err(format!("the marker and the tree name different files: {:?}, {:?}", &unit.html[mark.at], unit.tree.get("location")));
                        }
                    }
                }
                for unit in self.units.iter_mut().chain(&mut fresh_units) {
                    unit.html = without_included_numbers(&unit.html);
                }
            }
            let parts = [
                ("units", self.units == fresh_units),
                ("rows", self.rows == fresh.rows.rows),
                ("notes", self.notes == Self { asciidoc: self.asciidoc, ..Self::default() }.notes_after(&fresh)?),
                ("document", typed.document == fresh.document),
                ("header", typed.header == fresh.header),
                ("lists", typed.lists == fresh.lists),
                ("preamble", typed.preamble == fresh.preamble),
                ("fields", typed.fields == fresh.fields),
                ("warnings", typed.warnings == fresh.warnings),
            ];
            let differ: Vec<&str> = parts.iter().filter(|(_, same)| !same).map(|(part, _)| *part).collect();
            if differ.is_empty() {
                return Ok(typed);
            }
            let unit = self.units.iter().zip(&fresh_units).enumerate().find(|(_, (a, b))| a != b);
            let row = self.rows.iter().zip(&fresh.rows.rows).find(|(a, b)| a != b);
            let apart = unit.map(|(at, (typed, fresh))| (at, Self::apart(&format!("{typed:?}"), &format!("{fresh:?}"))));
            Err(format!("{differ:?} {:?} {:?} {:?}, {} units for {}\n  unit {apart:?}\n  rows {row:?}", typed.whole_because, typed.near, typed.edit, self.units.len(), fresh_units.len()))
        }

        /// The notes after `composed`, as the page moves them (asciidoc.ts `notesOf`): an rST
        /// note's text stands apart from its call, and each place in it moves by the edit.
        fn notes_after(&self, composed: &Composed) -> Result<Vec<(u32, Option<String>, String, usize, usize)>, String> {
            if self.asciidoc {
                return full_notes(&self.notes, &Self::notes_from_their_start(composed));
            }
            let mut shown = self.notes.clone();
            if let Some(edit) = composed.edit {
                shown.iter_mut().for_each(|(_, _, html, _, _)| *html = html_moved(html, |at| after_edit(at, edit)));
            }
            full_notes(&shown, composed)
        }

        /// `composed`, the places in each note counted from the note's start, with which the page
        /// moves all of an `AsciiDoc` one.
        fn notes_from_their_start(composed: &Composed) -> Composed {
            let mut composed = composed.clone();
            for note in &mut composed.footnotes {
                if let Note::Changed { html, start, end, .. } = note {
                    *html = relative_key(&format!("<!--F 1 {start} {end}-->{html}"));
                }
            }
            composed
        }

        /// Both texts from a little before they part.
        fn apart(typed: &str, fresh: &str) -> [String; 2] {
            let at = typed.chars().zip(fresh.chars()).take_while(|(a, b)| a == b).count().saturating_sub(150);
            [typed, fresh].map(|text| text.chars().skip(at).take(400).collect())
        }
    }

    #[derive(Debug)]
    struct OneFile(String);

    impl acdc_parser::IncludeSourceProvider for OneFile {
        fn open(&self, target: &acdc_parser::IncludeSourceTarget) -> Result<acdc_parser::IncludeSource, acdc_parser::IncludeSourceError> {
            if format!("{target:?}").contains("gone") {
                return Err(acdc_parser::IncludeSourceError::new(acdc_parser::IncludeSourceErrorKind::NotFound, "gone"));
            }
            Ok(acdc_parser::IncludeSource::from_string(self.0.clone()))
        }
    }

    /// A compose of `source`, which reads `part` for every file it includes.
    fn including(asciidoc: bool, source: &str, part: String, key: &str, base: Option<u32>, tick: u32) -> Result<Composed, String> {
        if asciidoc {
            let options = builder().with_include_loader(acdc_parser::IncludeLoader::custom(OneFile(part)));
            return compose(&ComposeInput { syntax: Syntax::AsciiDoc, source, file: Some("/doc/main.adoc"), files: None, doc_key: key, base_tick: base, tick }, options);
        }
        let read = |_: &str| Ok(Some(part.clone()));
        compose(&ComposeInput { syntax: Syntax::Rst, source, file: Some("/doc/main.rst"), files: Some(&read), doc_key: key, base_tick: base, tick }, builder())
    }

    /// Each kind of block as an included file holds it. `The ` stands for words of a script.
    const INCLUDED_ADOC: [&str; 50] = [
        "The *bold* words.",
        "The words {who} and {counter:n}.",
        ".The title\nThe body.",
        ".The title\n====\nThe body.\n====",
        ".The title\n****\nThe body.\n****",
        ".The title\n----\nThe body.\n----",
        ".The title\n[NOTE]\nThe body.",
        ".The title\n* The body\n* The next",
        ".The title\n|===\n|The body |The next\n|===",
        ".The title\nimage::a.png[The body]",
        "The term:: The body\nThe next:: The last",
        "The term::\nThe next::\n  The body",
        "[quote,The author,The work]\nThe body.",
        ".The title\n[quote,The author,The work]\n____\nThe body.\n____",
        ".The title\n[verse,The author,The work]\n____\nThe body.\n____",
        "[quote,,The work]\nThe body.",
        ":who: The value\n\n[quote,The {who},The work]\nThe body.",
        ".The title\n....\nThe body.\n....",
        ".The title\n--\nThe body.\n\nThe next.\n--",
        ".The title\n[%collapsible]\n====\nThe body.\n====",
        ".The title\n[TIP]\n====\nThe body.\n\nThe next.\n====",
        ".The title\n[literal]\nThe body.",
        ".The title\nvideo::a.mp4[]",
        ".The title\n[stem]\n++++\nx + y\n++++",
        ".The title\n. The body\n. The next",
        "[horizontal]\nThe term:: The body\nThe next:: The last",
        "[qanda]\nThe term:: The body\nThe next:: The last",
        "The term:: The body\nThe inner::: The deep\nThe next:: The last",
        "The term:: The body\n+\n.The title\n----\nThe code\n----\n\nThe next:: The last",
        "----\nThe code <1>\nThe more <2>\n----\n<1> The body\n<2> The next",
        "* The item\n+\n.The title\n----\nThe body.\n----\n* The next",
        ".The title\n* [x] The body\n* [ ] The next",
        ".The title\n[cols=\"1,1\"]\n|===\n|The one |The two\n\n|The three |The four\n|===",
        "[%header%footer,cols=\"1,1\"]\n|===\n|The one |The two\n|The three |The four\n|The five |The six\n|===",
        "[cols=\"1,a\"]\n|===\n|The one\n|The term:: The body\n|===",
        "[format=csv]\n|===\nThe one,The two\n\"The, three\",The four\n|===",
        "== The title\n\nThe body.\n\n=== The next\n\nThe last.",
        "[discrete]\n== The title\n\nThe body.",
        "The body.footnote:[The note]\n\nThe next.",
        "The words of the page's own note.footnote:own[]",
        "The page's <<there>>, <<_the_far_section>> and [[inside]]the place.",
        ".The title\n[caption=\"The *cap* \"]\nimage::a.png[The alt]",
        "[[here,The *reference*]]\n.The title\nThe body.",
        ".The title\nimage::a.png[The alt,title=\"The hint\"]",
        "= The title: The next\nThe Author <a@example.org>\n:toc:\n\nThe body.",
        "====\nThe block that is not closed.",
        "http://a.b/c[The link], ((The term)) and `The code`.\n\nThe next +\nline.",
        "// The comment\n\n'''\n\n<<<\n\nThe last.",
        "|The one\n|The two\n|The two\n|The two",
        "* The one\n* The two\n* The two",
    ];

    const INCLUDED_RST: [&str; 25] = [
        "The **bold** words.",
        "The title\n==============================\n\nThe body.",
        ".. note:: The body.\n\n   The next.",
        "The term\n   The body\n\nThe next\n   The last",
        ".. table:: The title\n\n   ===== =====\n   One   Two\n   Three Four\n   ===== =====",
        ".. code-block:: c\n   :caption: The title\n\n   int body;",
        ".. seealso:: The body.",
        ".. deprecated:: 1.2 The body.\n\n   The next.",
        "Lead.\n\n   The body.\n\n   -- The author",
        "The term\n   The body\n\n   ::\n\n      The code\n\nThe next\n   The last",
        "The term\n   The body\n\n   The inner\n      The deep\n\nThe next\n   The last",
        "* The item\n\n  The term\n     The body\n\n* The next",
        ".. function:: the_name(arg)\n\n   The body.\n\n   The next.",
        ".. glossary::\n\n   The term\n      The body\n\n   The next\n      The last",
        ".. rubric:: The title\n\nThe body.",
        "1. The body\n\n   The next\n\n2. The last",
        "+-------+------+\n| One   | Two  |\n+=======+======+\n| Three | Four |\n+-------+------+",
        "The body [5]_ here.\n\n.. [5] The note",
        "The words with a number of their own [#]_.\n\n.. [#] The note",
        "The words of the page's own note [#own]_.",
        "The page's there_, `The far section`_ and _`the place`.",
        "| The line\n| The next",
        ".. image:: a.png\n   :alt: The alt",
        "::\n\n   The code",
        ".. The comment\n\n----\n\nThe last.",
    ];

    /// Where a page includes the file (`@`): beside its own words, or inside a block of its own.
    const AT_ADOC: [&str; 17] = [
        "@",
        "The words above.\n@",
        "The words above.\ninclude::gone.adoc[]\n@",
        "@\nThe words below.",
        "@\n\nThe middle.\n\n@",
        "* The item\n+\n@\n* The other",
        "The term::\n@\nThe other:: The last",
        "====\n@\n====",
        "----\n@\n----",
        "[cols=\"a,1\"]\n|===\n|\n@\n|The cell\n|===",
        "|===\n|The cell\n@\n|===",
        "[quote,The author,The work]\n@",
        ".The heading\n@",
        "[cols=1]\n|===\n|The cell\n@\n|The other\n@\n|===",
        "* The item\n@\n* The other\n@",
        "++++\n<b>The words\n@\n</b>\n++++",
        "The words +++<b>\ninclude::gone.adoc[]\n@\nThe rest</b>+++ below.",
    ];
    const AT_RST: [&str; 6] = ["@", "@\n\nThe middle.\n\n@", "* The item\n\n  @\n\n* The other", "The term\n   @\n\nThe other\n   The last", ".. note:: The words.\n\n   @", "The words above.\n\n  @"];

    /// `tree` with only the chain of each place an include brought in.
    fn without_included_places(tree: &mut Value) {
        match tree {
            Value::Array(items) => items.iter_mut().for_each(without_included_places),
            Value::Object(map) if map.contains_key("file") && map.contains_key("line") => {
                assert!(map.contains_key("includeLine"), "no line of this file for {map:?}");
                map.retain(|key, _| key == "file" || key == "includeLine");
            }
            Value::Object(map) => map.values_mut().for_each(without_included_places),
            _ => {}
        }
    }

    /// The same text read from further down the included file: the page says the same of its own
    /// lines and places (rows, starts, marks, notes, trees).
    #[test]
    fn what_a_page_says_of_its_own_places_is_read_from_no_other_file() -> TestResult {
        let said = |page: &str, part: String| -> Result<(Vec<PageRow>, Vec<String>), String> {
            let mut composed = including(true, page, part, "", None, 0)?;
            composed.near = None;
            let rows = std::mem::take(&mut composed.rows.rows);
            let mut parts = Vec::new();
            for mut unit in page_units(&[], &composed)? {
                without_included_places(&mut unit.tree);
                parts.push(format!("unit {:?} {} {}", unit.start, without_included_numbers(&unit.html), unit.tree));
            }
            for note in &composed.footnotes {
                let Note::Changed { number, html, start, end, .. } = note else { return Err("a note kept of nothing".into()) };
                parts.push(format!("note {number} {start} {end} {}", without_included_numbers(html)));
            }
            without_included_places(&mut composed.document);
            parts.push(composed.document.to_string());
            parts.push(format!("header {:?} lists {:?} preamble {:?}", composed.header.as_deref().map(without_included_numbers), composed.lists, composed.preamble));
            Ok((rows, parts))
        };
        let (mut wrong, mut pages) = (std::collections::BTreeMap::<String, (usize, String)>::new(), 0);
        for kind in INCLUDED_ADOC {
            for place in AT_ADOC {
                pages += 1;
                let [near, far] = [9, 39].map(|lines| {
                    let part = format!("{}{}\n", "// 注\n".repeat(lines), kind.replace("The ", "这 "));
                    let block = place.replace('@', &format!("include::part.adoc[lines={:02}..99]", lines + 1));
                    let first = if place == "@" { "" } else { "Words.\n\n" };
                    let page = format!("{first}{block}\n\nThe after.footnote:own[The note]\n\n[[there]]\n.The place\nThe last <<here>>.\n");
                    said(&page.replace("The ", "这 "), part).map_err(|why| format!("{place:?} {kind:?}: {why}"))
                });
                let ((near_rows, near), (far_rows, mut far)) = (near?, far?);
                // The directive names the lines it takes.
                far.iter_mut().for_each(|part| *part = part.replace("lines=40..99", "lines=10..99"));
                let row = near_rows.iter().zip(&far_rows).find(|(a, b)| a != b).map(|(a, b)| ("rows", format!("{a:?}"), format!("{b:?}")));
                let row = row.or((near_rows.len() != far_rows.len()).then(|| ("row count", format!("{near_rows:?}"), format!("{far_rows:?}"))));
                let part = near.iter().zip(&far).find(|(a, b)| a != b).map(|(a, b)| ("places", a.clone(), b.clone()));
                for (what, near, far) in row.into_iter().chain(part).chain((near.len() != far.len()).then(|| ("part count", String::new(), String::new()))) {
                    wrong.entry(format!("{what} at {place:?}")).or_insert_with(|| (0, format!("{kind:?}: {:?}", RstPage::apart(&near, &far)))).0 += 1;
                }
            }
        }
        assert!(wrong.is_empty(), "of {pages} pages:\n{}", wrong.iter().map(|(what, (n, first))| format!("{n} x {what}\n  {first}")).collect::<Vec<_>>().join("\n"));
        Ok(())
    }

    /// A page that includes a file, in any two scripts: it is composed, and after each key typed
    /// before the include, beside it, on it and after it the page is a fresh one.
    #[test]
    fn a_page_that_includes_a_file_is_a_fresh_one_in_any_script() -> TestResult {
        const SCRIPTS: [&str; 4] = ["The ", "这份说明文档里的 ", "Thé é ", "🚀 a🚀 "];
        let (mut wrong, mut steps, mut kept, mut local) = (std::collections::BTreeMap::<String, (usize, String)>::new(), 0, 0, 0);
        for asciidoc in [true, false] {
            let (kinds, places): (&[&str], &[&str]) = if asciidoc { (&INCLUDED_ADOC, &AT_ADOC) } else { (&INCLUDED_RST, &AT_RST) };
            let directive = if asciidoc { "include::part.adoc[]" } else { ".. include:: part.rst" };
            for (k, kind) in kinds.iter().enumerate() {
                for (p, place) in places.iter().enumerate() {
                    for (n, (own, others)) in SCRIPTS.iter().flat_map(|own| SCRIPTS.iter().map(move |others| (own, others))).enumerate() {
                        // Every two scripts where the include stands alone, one of four such pairs elsewhere.
                        if p > 0 && n != [5, 4, 3, 14][(k + p) % 4] {
                            continue;
                        }
                        for long in [false, true] {
                            if p == 0 && long == ((k + n) % 2 == 0) {
                                continue;
                            }
                            let part = format!("{}\n", kind.replace("The ", others));
                            let words = format!("{}{}", "a".repeat(k % 3), own.repeat(if long { 30 } else { 1 }));
                            let block = place.replace('@', directive);
                            let page = if asciidoc {
                                format!("{block}\n\n{words}one.footnote:own[The note]\n\n[[there]]\n.The place\nThe near.\n\n{block}\n\nThe after.\n\n== The far section\n\nSee <<inside>>, <<here>>.footnote:[The other] {words}\n")
                            } else {
                                format!("{words}one [#own]_.\n\n.. [#own] The note\n.. [#] The other\n\n.. _there:\n\nThe near.\n\n{block}\n\nThe after.\n\nThe far section\n==============================\n\nSee `the place`_. {words}\n")
                            };
                            let page = page.replace("The ", own);
                            // AsciiDoc's header comes from the file, or the page starts with its own words.
                            let page = if asciidoc && (!long || p > 0) { format!("{words}zero.\n\n{page}") } else { page };
                            let at = |what: &str| page.rfind(what).ok_or_else(|| format!("fixture control: no {what:?} in {page:?}"));
                            let near = at("near.")?;
                            let include = near + page[near..].find("include").ok_or("fixture control: no include")?;
                            let edits = [(at("one")?, "x"), (at("one")?, "\n\n"), (near + 5, "x"), (near + 5, "\n\nx"), (include, "x"), (at("after.")?, "x"), (at("after.")?, "\n"), (page.len() - 1, "中")];
                            let mut shown = RstPage { asciidoc, part: Some(part.clone()), ..RstPage::default() };
                            let key = format!("including-{asciidoc}-{k}-{p}-{n}-{long}");
                            let typed = edits.iter().map(|&(at, text)| format!("{}{text}{}", &page[..at], &page[at..]));
                            for text in std::iter::once(page.clone()).chain(typed.flat_map(|typed| [typed, page.clone()])) {
                                steps += 1;
                                match shown.step(&text, &key) {
                                    Ok(composed) => {
                                        kept += composed.units.iter().filter(|unit| matches!(unit, Unit::Kept { .. })).count();
                                        local += usize::from(composed.whole_because.is_none());
                                    }
                                    Err(why) => {
                                        let what = why.lines().next().unwrap_or_default().chars().take(60).collect::<String>().replace(|c: char| c.is_ascii_digit(), "");
                                        let first = wrong.entry(format!("{} {what}", if asciidoc { "adoc" } else { "rst" })).or_insert_with(|| (0, format!("at {place:?} the file {part:?}, page {} bytes:\n  {}\n  page {page:?}\n  typed {text:?}", page.len(), why.chars().take(1500).collect::<String>())));
                                        first.0 += 1;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        println!("{steps} steps, {kept} units kept, {local} composed only the edit");
        assert!(wrong.is_empty(), "{} pages:\n{}", wrong.values().map(|(n, _)| n).sum::<usize>(), wrong.iter().map(|(what, (n, first))| format!("{n} x {what}\n {first}")).collect::<Vec<_>>().join("\n"));
        assert!(steps > 20_000 && kept > steps && local > 1000, "fixture control: {steps} steps, {kept} units kept, {local} composed only the edit");
        Ok(())
    }

    /// A book: a page that is mostly includes. A letter and a new paragraph typed right above an
    /// include, right below one and away from them, and taken out again, change only what was typed.
    #[test]
    fn a_key_in_a_book_of_includes_changes_only_what_was_typed() -> TestResult {
        let (mut wrong, mut steps) = (Vec::new(), 0);
        for asciidoc in [true, false] {
            let (kinds, directive): (&[&str], &str) = if asciidoc { (&INCLUDED_ADOC, "include::part.adoc[]") } else { (&INCLUDED_RST, ".. include:: part.rst") };
            for (k, kind) in kinds.iter().enumerate() {
                for (s, script) in ["The ", "这份说明文档里的 "].iter().enumerate() {
                    // What an open block takes in is the rest of the page.
                    if kind.contains("not closed") {
                        continue;
                    }
                    let chapters: String = (0..6).map(|c| format!("{script}{c} says this.\n\n{directive}\n\n{}", if c % 2 == 0 { "" } else { directive }).trim_end().to_owned() + "\n\n").collect();
                    let page = format!("{script}first.\n\n{chapters}{script}last.\n");
                    let mut shown = RstPage { asciidoc, part: Some(format!("{}\n\nAnd more.\n", kind.replace("The ", script))), ..RstPage::default() };
                    let key = format!("book-{asciidoc}-{k}-{s}");
                    if shown.step(&page, &key).is_err() {
                        continue;
                    }
                    for (at, typed) in ["first.", "0 says this.", "3 says this.", "4 says this.", "last."].iter().flat_map(|at| ["x", ".\n\nNew"].map(|typed| (at, typed))) {
                        let end = page.find(at).ok_or("fixture control: no such words")? + at.len() - 1;
                        for text in [format!("{}{typed}{}", &page[..end], &page[end..]), page.clone()] {
                            steps += 1;
                            let what = format!("{kind:?} {typed:?} in {at:?} ({})", if text == page { "taken out" } else { "typed" });
                            match shown.step(&text, &key) {
                                Ok(composed) => {
                                    let changed = composed.units.iter().filter(|unit| matches!(unit, Unit::Changed { .. })).count();
                                    // The paragraph, the new one, and the headings of the sections that end there.
                                    if changed > if kind.contains("= The title") { 4 } else { 2 } {
                                        wrong.push(format!("{changed} of {} units: {what}, whole: {:?}", composed.units.len(), composed.whole_because));
                                    }
                                }
                                Err(why) => wrong.push(format!("{what}: {}", why.chars().take(400).collect::<String>())),
                            }
                        }
                    }
                }
            }
        }
        assert!(steps > 2000, "fixture control: {steps} steps");
        assert!(wrong.is_empty(), "{} of {steps} steps:\n{}", wrong.len(), wrong.iter().take(20).cloned().collect::<Vec<_>>().join("\n"));
        Ok(())
    }

    const RST_EDITS: [&str; 25] = [
        "include",
        "sphinx directive",
        "sphinx role",
        "label",
        "letter",
        "letter anywhere",
        "replaced character",
        "title underline",
        "link target",
        "address in a link",
        "substitution",
        "footnote",
        "auto-numbered footnote",
        "anonymous link",
        "role",
        "default role",
        "indentation",
        "double colon",
        "table border",
        "directive",
        "comment",
        "deleted line",
        "blank line",
        "Return",
        "section",
    ];

    /// A random edit of an rST text of the kind asked for, and the kind made: a letter goes anywhere
    /// in a text with no plain paragraph.
    fn rst_edit(text: &str, kind: &'static str, rng: &mut Lcg) -> (String, &'static str) {
        let lines: Vec<std::ops::Range<usize>> = line_starts(text).into_iter().map(|start| start..text[start..].find('\n').map_or(text.len(), |n| start + n)).collect();
        let choice = rng.next(4);
        let mut out = text.to_string();
        let same = |line: &str| line.len() >= 3 && line.bytes().all(|b| b == line.as_bytes()[0]) && line.as_bytes()[0].is_ascii_punctuation();
        // Words alone, in a paragraph at the margin.
        let plain = |k: usize| {
            let line = &text[lines[k].clone()];
            let beside = |k: Option<usize>| k.and_then(|k| lines.get(k)).is_none_or(|at| !same(text[at.clone()].trim_end()) && !text[at.clone()].starts_with([' ', '\t']));
            line.len() > 20 && line.starts_with(|c: char| c.is_ascii_alphabetic()) && line.bytes().all(|b| b.is_ascii_alphanumeric() || b" ,.'".contains(&b)) && beside(k.checked_sub(1)) && beside(Some(k + 1))
        };
        let pick = |rng: &mut Lcg, wanted: &dyn Fn(usize) -> bool| {
            let found: Vec<usize> = (0..lines.len()).filter(|&k| wanted(k)).collect();
            found.get(rng.next(found.len())).map(|&k| lines[k].clone())
        };
        let any = pick(rng, &|_| true).unwrap_or(0..0);
        let written = pick(rng, &|k| !text[lines[k].clone()].trim().is_empty()).unwrap_or(any.clone());
        let words = pick(rng, &plain);
        let kind = if kind == "letter" && words.is_none() { "letter anywhere" } else { kind };
        // A definition of the document's own is edited, or taken out, or one is written, or a use of it.
        let define = |rng: &mut Lcg, out: &mut String, starts: &str, definition: &str, using: &str| {
            let own = pick(rng, &|k| text[lines[k].clone()].trim_start().starts_with(starts));
            match (choice, own) {
                (0, Some(own)) => out.insert(own.end, 'y'),
                (1, Some(own)) => out.replace_range(own, ""),
                (2, _) => out.insert_str(any.start, &format!("\n{definition}\n\n")),
                _ => out.insert_str(words.clone().unwrap_or(written.clone()).end, using),
            }
        };
        match kind {
            "letter" => {
                let at = words.clone().map_or(written.end, |words| words.start + 1 + rng.next(words.len()));
                out.insert(at, 'y');
            }
            "letter anywhere" => out.insert(text.floor_char_boundary(rng.next(text.len() + 1)), 'y'),
            "replaced character" => {
                let at = text.floor_char_boundary(rng.next(text.len()));
                out.replace_range(at..at + text[at..].chars().next().map_or(0, char::len_utf8), "x");
            }
            "title underline" => match pick(rng, &|k| same(text[lines[k].clone()].trim_end())) {
                Some(line) if choice == 0 => out.replace_range(line.clone(), &["=", "-", "~", "^"][rng.next(4)].repeat(line.len())),
                Some(line) if choice == 1 => out.replace_range(line.start..=line.start, ""),
                Some(line) if choice == 2 => out.replace_range(line, ""),
                Some(line) => out.insert_str(line.start, &text[line.start..=line.start]),
                None => out.insert_str(written.end, "\n====="),
            },
            "link target" => define(rng, &mut out, ".. _", ".. _glyph: http://glyph.app/a", " glyph_ and `glyph`_"),
            "address in a link" => match text.match_indices("<http").map(|(at, _)| at).nth(rng.next(text.matches("<http").count())) {
                Some(at) => out.insert(at + 5, 'y'),
                None => out.insert_str(written.end, " `here <http://glyph.app>`_"),
            },
            "substitution" => define(rng, &mut out, ".. |", ".. |glyph| replace:: some *words*", " |glyph| end"),
            "footnote" => define(rng, &mut out, ".. [", ".. [1] A note.", " [1]_"),
            "auto-numbered footnote" => define(rng, &mut out, ".. [#", ".. [#] An automatic note.", " [#]_"),
            "anonymous link" => define(rng, &mut out, "__ ", "__ http://glyph.app/b", " word__"),
            "role" => define(rng, &mut out, ".. role::", ".. role:: glyph", " :glyph:`r`"),
            "default role" => define(rng, &mut out, ".. default-role::", ".. default-role:: strong", " `d`"),
            "indentation" => {
                let blanks = text[written.clone()].len() - text[written.clone()].trim_start_matches(' ').len();
                let by = 1 + rng.next(4);
                if choice < 2 {
                    out.insert_str(written.start, &" ".repeat(by));
                } else {
                    out.replace_range(written.start..written.start + blanks.min(by), "");
                }
            }
            "double colon" => match pick(rng, &|k| text[lines[k].clone()].ends_with("::")) {
                Some(line) if choice < 2 => out.replace_range(line.end - 1 - choice..line.end, ""),
                _ => out.insert_str(written.end, "::"),
            },
            "table border" => match pick(rng, &|k| ["+-", "+=", "== ", "=== "].iter().any(|border| text[lines[k].clone()].trim_start().starts_with(border))) {
                Some(line) if choice < 2 => out.replace_range(line.start..=line.start, ""),
                Some(line) if choice == 2 => out.insert(line.end, '-'),
                Some(line) => out.replace_range(line, ""),
                None => out.insert_str(any.start, "\n=====  =====\na      b\n=====  =====\n\n"),
            },
            "directive" => out.insert_str(written.start, [".. note::\n", ".. class:: glyph\n\n", ".. sectnum::\n\n", ".. contents::\n\n", ".. code:: python\n\n", ".. image:: a.png\n", ".. note:: "][rng.next(7)]),
            "sphinx directive" => out.insert_str(
                written.start,
                [".. function:: glyph\n\n", ".. versionadded:: 1 ", ".. highlight:: c\n\n", ".. currentmodule:: glyph\n\n", ".. code-block:: c\n\n", ".. only:: html\n\n", ".. default-domain:: c\n\n", ".. seealso:: "][rng.next(8)],
            ),
            "sphinx role" => out.insert_str(words.clone().unwrap_or(written.clone()).end, [" :func:`glyph`", " :ref:`glyph`", " :kbd:`C+x`", " :doc:`a`"][rng.next(4)]),
            "include" => match pick(rng, &|k| text[lines[k].clone()].contains("include::")) {
                Some(line) if choice == 0 => out.insert_str(line.end, "\n   :start-line: 1"),
                Some(line) if choice == 1 => out.insert(line.end, 'y'),
                Some(line) if choice == 2 => out.replace_range(line, ""),
                _ => out.insert_str(any.start, "\n.. include:: part.rst\n\n"),
            },
            "label" => define(rng, &mut out, ".. _", "\n.. _glyph:\n\nA title\n=======\n", " :ref:`glyph`"),
            "comment" => match pick(rng, &|k| text[lines[k].clone()].starts_with(".. ")) {
                Some(line) if choice < 2 => out.replace_range(line.start..line.start + 3, ""),
                _ => out.insert_str(written.start, ["..\n", ".. "][rng.next(2)]),
            },
            "deleted line" => out.replace_range(any.start..(any.end + 1).min(text.len()), ""),
            "blank line" => out.insert(any.start, '\n'),
            "Return" => out.insert(text.floor_char_boundary(rng.next(text.len() + 1)), '\n'),
            _ => out.insert_str(any.start, &format!("\nGlyph\n{}\n\n", ["=", "-", "~"][rng.next(3)].repeat(5))),
        }
        (out, kind)
    }

    /// `steps` random edits of each of `docs`, the page equal to a fresh one after each. Told by
    /// kind: how many composed only what they changed, and why the others did not.
    fn rst_edited(docs: &[(String, String)], seed: u64, steps: usize, including: bool) -> TestResult {
        let mut wrong = Vec::new();
        let mut told: std::collections::BTreeMap<(&str, &str), usize> = std::collections::BTreeMap::new();
        for (n, (name, original)) in docs.iter().enumerate() {
            let key = format!("rst-edited-{including}-{seed}-{n}");
            let mut rng = Lcg(seed.wrapping_mul(1_000_003).wrapping_add(n as u64 + 1));
            let main = including.then(|| if Path::new(name).is_absolute() { name.clone() } else { "doc/main.rst".to_string() });
            let (mut page, mut text) = (RstPage { main, ..RstPage::default() }, original.clone());
            page.step(&text, &key).map_err(|why| format!("{name}: {why}"))?;
            for step in 0..steps {
                let was = std::mem::take(&mut text);
                let kind;
                // The first is a letter typed in the file as it is.
                let asked = if step == 0 { "letter" } else { RST_EDITS[rng.next(RST_EDITS.len())] };
                (text, kind) = rst_edit(&was, asked, &mut rng);
                match page.step(&text, &key) {
                    Ok(typed) => {
                        if let ("letter", Some(why)) = (kind, typed.whole_because) {
                            let edit = edit_between(&was, &text);
                            let around = &text[text.floor_char_boundary(edit.at.saturating_sub(60))..text.ceil_char_boundary((edit.new_end + 60).min(text.len()))];
                            println!("a letter, whole for {why}: {name} step {step} at {}: {around:?}", edit.at);
                        }
                        *told.entry((kind, typed.whole_because.unwrap_or("local"))).or_default() += 1;
                    }
                    Err(why) => {
                        let edit = edit_between(&was, &text);
                        let around = &was[was.floor_char_boundary(edit.at.saturating_sub(200))..was.ceil_char_boundary((edit.old_end + 200).min(was.len()))];
                        wrong.push(format!("seed {seed} {name} step {step} {kind} at {}: {:?} -> {:?}: {}\n  in {around:?}", edit.at, &was[edit.at..edit.old_end], &text[edit.at..edit.new_end], why.chars().take(3000).collect::<String>()));
                        break;
                    }
                }
                // Back to the document it was, once it has little left in common with it.
                if step % 10 == 9 {
                    text.clone_from(original);
                    if let Err(why) = page.step(&text, &key) {
                        wrong.push(format!("seed {seed} {name} step {step} put back: {}", why.chars().take(3000).collect::<String>()));
                        break;
                    }
                }
            }
        }
        for ((kind, why), count) in &told {
            println!("{kind:>24} {why:>24} {count}");
        }
        let count = |kind: &str, local: bool| told.iter().filter(|((k, why), _)| *k == kind && (!local || *why == "local")).map(|(_, n)| n).sum::<usize>();
        println!("seed {seed}: {} documents, {} steps", docs.len(), told.values().sum::<usize>());
        assert!(wrong.is_empty(), "{} documents:\n{}", wrong.len(), wrong.iter().take(8).cloned().collect::<Vec<_>>().join("\n"));
        let unmade: Vec<&str> = RST_EDITS.into_iter().filter(|kind| count(kind, false) == 0).collect();
        assert!(unmade.is_empty(), "fixture control: no edit of {unmade:?}");
        let (letters, local) = (count("letter", false), count("letter", true));
        // All an include brings in stands on one directive: beside several blocks of it, and under a
        // heading of it, the whole is composed. Half of these paragraphs stand there.
        let least = if including { 50 } else { 97 };
        assert!(local * 100 >= letters * least, "a letter typed in a paragraph composed only its edit {local} times of {letters}");
        Ok(())
    }

    /// The samples, several a document, edited at random.
    #[test]
    fn rst_random_edits_equal_a_fresh_compose() -> TestResult {
        let filler = "A paragraph of plain words, typed into.\n\nSecond paragraph of plain words here.\n";
        let docs: Vec<(String, String)> = rst_samples()?.chunks(6).enumerate().map(|(n, some)| (format!("samples {n}"), format!("{filler}\n{}\n\n{filler}", some.join(&format!("\n\n{filler}\n"))))).collect();
        rst_edited(&docs, 1, 60, false)
    }

    /// Documents that include files, edited at random: before, after and in each directive.
    #[test]
    fn rst_random_edits_beside_an_include_equal_a_fresh_compose() -> TestResult {
        let filler = "A paragraph of plain words, typed into.\n\nSecond paragraph of plain words here.\n";
        let docs: Vec<(String, String)> = rst_table(&["INCLUDES"])?.iter().map(|row| (row[0].clone(), format!("{filler}\n{}\n\n{filler}", row[1]))).collect();
        assert!(docs.len() > 15, "fixture control: {} documents", docs.len());
        (1..=4).try_for_each(|seed| rst_edited(&docs, seed, 60, true))
    }

    /// Typed character by character beside the files they include.
    #[test]
    fn rst_frame_with_an_include_equals_a_fresh_compose() -> TestResult {
        let mut wrong = Vec::new();
        for row in rst_table(&["INCLUDES"])? {
            let text = format!("Before.\n\n{}\nAfter.\n", row[1]);
            let mut page = RstPage { main: Some("doc/main.rst".to_string()), ..RstPage::default() };
            for (end, c) in text.char_indices() {
                if let Err(why) = page.step(&text[..end + c.len_utf8()], &format!("rst-including-{}", row[0])) {
                    wrong.push(format!("{}: {:?}: {}", row[0], &text[..=end], why.chars().take(1500).collect::<String>()));
                    break;
                }
            }
        }
        assert!(wrong.is_empty(), "{} documents:\n{}", wrong.len(), wrong.join("\n"));
        Ok(())
    }

    /// Real files edited at random; each seed takes another tenth of them.
    #[test]
    #[ignore = "real files: GLYPH_RST_CORPUS=<dir with files.txt> GLYPH_RST_SEED=<n> cargo test --release -p acdc-glyph-wasm --lib rst_random_edits_of_real_files -- --ignored --nocapture"]
    fn rst_random_edits_of_real_files() -> TestResult {
        let dir = std::env::var("GLYPH_RST_CORPUS").map_err(|_| "GLYPH_RST_CORPUS is not set: the folder of the rST files and their list, files.txt")?;
        let seed: u64 = std::env::var("GLYPH_RST_SEED").ok().and_then(|seed| seed.parse().ok()).unwrap_or(1);
        let list = fs::read_to_string(Path::new(&dir).join("files.txt")).map_err(|e| format!("GLYPH_RST_CORPUS {dir}/files.txt: {e}"))?;
        let mut docs = Vec::new();
        for (_, name) in list.lines().enumerate().filter(|(n, _)| *n as u64 % 10 == seed % 10) {
            let bytes = fs::read(Path::new(&dir).join(name)).map_err(|e| format!("{name}: {e}"))?;
            let text = String::from_utf8_lossy(&bytes).into_owned();
            if (200..20_000).contains(&text.len()) {
                docs.push((name.to_string(), text));
            }
        }
        rst_edited(&docs, seed, 40, false)
    }

    /// Every real file that includes another, edited at random beside the files it includes.
    #[test]
    #[ignore = "real files: GLYPH_RST_CORPUS=<absolute dir with files.txt> GLYPH_RST_SEED=<n> cargo test --release -p acdc-glyph-wasm --lib rst_random_edits_of_real_includes -- --ignored --nocapture"]
    fn rst_random_edits_of_real_includes() -> TestResult {
        let dir = std::env::var("GLYPH_RST_CORPUS").map_err(|_| "GLYPH_RST_CORPUS is not set: the folder of the rST files and their list, files.txt")?;
        let seed: u64 = std::env::var("GLYPH_RST_SEED").ok().and_then(|seed| seed.parse().ok()).unwrap_or(1);
        let list = fs::read_to_string(Path::new(&dir).join("files.txt")).map_err(|e| format!("GLYPH_RST_CORPUS {dir}/files.txt: {e}"))?;
        let mut docs = Vec::new();
        for name in list.lines().filter(|name| !name.is_empty()) {
            let path = Path::new(&dir).join(name);
            let text = String::from_utf8_lossy(&fs::read(&path).map_err(|e| format!("{name}: {e}"))?).into_owned();
            if text.contains(".. include::") && text.len() < 100_000 {
                docs.push((path.to_string_lossy().into_owned(), text));
            }
        }
        rst_edited(&docs, seed, 40, true)
    }

    /// Which edits compose only the units they touch, and which reach another block and make every
    /// unit again.
    #[test]
    fn rst_an_edit_composes_the_whole_only_when_it_reaches_another_block() -> TestResult {
        let base = "Opening words.\n\nOne\n===\n\nA para with bold **words** here.\n\nSee far_ and |sub| and note [#]_ and anon__ and `role`.\n\nAlso `inline <http://a.b/c>`_ and `apart <http://a.b/d>`__ there.\n\n* first item\n* second item\n\nCode follows::\n\n  code line\n\n+----+----+\n| c1 | c2 |\n+----+----+\n\nTwo\n===\n\n.. _far: http://a.b/far\n\n.. |sub| replace:: filled\n\n.. [#] The note.\n\n__ http://a.b/anon\n\n.. function:: zap(a)\n\n   Zaps.\n\n.. versionadded:: 1.5 New words.\n\n.. _lab:\n\nTitled\n======\n\nBy :ref:`lab` and :func:`zap` and :kbd:`Q+W`.\n\n.. highlight:: c\n\n.. code-block::\n\n   int i;\n\nLast words.\n";
        // (text, what is typed in its place, composed whole)
        let cases = [
            ("A para with", "A parax with", false),
            ("**words**", "**wordsx**", false),
            ("See far_", "Seex far_", false),
            ("http://a.b/c", "http://a.b/cx", false),
            ("http://a.b/d", "http://a.b/dx", false),
            ("second item", "second itemx", false),
            ("* first item\n", "* first item\n* x\n", false),
            ("code line", "code linex", false),
            ("c1 ", "c1x", false),
            ("Last words.", "Last wordsx.", false),
            ("Last words.", "Last words.\n\nMore.", false),
            // The words of a named link are its name, which `inline`_ elsewhere would follow.
            ("`inline ", "`inlinex ", true),
            ("http://a.b/far", "http://a.b/farx", true),
            ("filled", "filledx", true),
            ("The note.", "The notex.", true),
            ("http://a.b/anon", "http://a.b/anonx", true),
            ("A para with", "A para__ with", true),
            ("A para with", "A para [#]_ with", true),
            ("A para with", ".. default-role:: strong\n\nA para with", true),
            ("Two\n===", "Two\n---", true),
            ("One\n===", "Onex\n====", true),
            ("Zaps.", "Zapsx.", false),
            ("New words.", "New wordsx.", false),
            ("Q+W", "Q+Wx", false),
            ("int i;", "int ix;", false),
            ("zap(a)", "zapx(a)", true),
            ("Titled\n======", "Titledx\n=======", true),
            ("highlight:: c", "highlight:: cpp", true),
        ];
        let mut wrong = Vec::new();
        for (n, (from, to, whole)) in cases.into_iter().enumerate() {
            assert_eq!(base.matches(from).count(), 1, "fixture control: {from:?} once");
            let (key, mut page) = (format!("rst-reach-{n}"), RstPage::default());
            page.step(base, &key)?;
            match page.step(&base.replacen(from, to, 1), &key) {
                Ok(typed) if typed.whole_because.is_some() == whole => {}
                Ok(typed) => wrong.push(format!("{from:?} -> {to:?}: {:?}", typed.whole_because)),
                Err(why) => wrong.push(format!("{from:?} -> {to:?}: {why}")),
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
        Ok(())
    }

    #[test]
    fn rst_is_parsed_once_per_compose() -> TestResult {
        let samples = rst_samples()?;
        for (n, sample) in samples.iter().enumerate() {
            let key = format!("rst-once-{n}");
            for (text, base, tick) in [(sample.clone(), None, 1), (format!("{sample}\n\nx"), Some(1), 2)] {
                let before = crate::parse_count();
                rst(&text, &key, base, tick)?;
                assert_eq!(crate::parse_count(), before + 1, "{text:?}");
            }
        }
        Ok(())
    }

    /// Lines that are AsciiDoc syntax are text in rST: each is drawn as written, and nothing the
    /// page is told beside the units comes of them.
    #[test]
    fn rst_text_is_never_read_as_asciidoc() -> TestResult {
        // (source, a text the page shows)
        let cases: &[(&str, &str)] = &[
            ("---\nDoc\n---\n\nx\n", "Doc"),
            ("---\nstatus: draft\n---\n\nx\n", "status: draft"),
            (":skip-front-matter:\n\n---\na: b\n---\n", ":skip-front-matter:"),
            ("include::a.adoc[]\n", "include::a.adoc[]"),
            ("ifdef::x[]\nhidden\nendif::[]\n", "hidden"),
            ("ifndef::x[]\nshown\nendif::[]\n", "ifndef::x[]"),
            ("ifeval::[1 == 2]\nhidden\nendif::[]\n", "ifeval::[1 == 2]"),
            (":name: value\n\nsee {name}\n", "see {name}"),
            (":toc:\n:stem:\n:icons: font\n:sectnums:\n\nOne\n===\n\nx\n", ":icons: font"),
            ("a {counter:n} {counter2:n} {set:x:y} b\n", "a {counter:n} {counter2:n} {set:x:y} b"),
            ("a <<b,c>> xref:d[e] f\n", "a <<b,c>> xref:d[e] f"),
            ("[[id]] a ((term)) (((x, y))) b\n", "[[id]] a ((term)) (((x, y))) b"),
            ("a footnote:[b] kbd:[c] stem:[d] pass:[<u>e</u>] f\n", "a footnote:[b] kbd:[c] stem:[d] pass:[<u>e</u>] f"),
            ("a (C) (R) (TM) -- b... c' -> => <- 'd' &copy; &#167; f +\ng\n", "a (C) (R) (TM) -- b... c' -> => <- 'd' &copy; &#167; f +\ng"),
            ("#a# ^b^ ~c~ _d_ +e+ \"`f`\"\n", "#a# ^b^ ~c~ _d_ +e+"),
            ("== A\n\n.T\n----\nx\n----\n", "== A"),
            ("// a\n\nx\n", "// a"),
            ("NOTE: a\n", "NOTE: a"),
            ("[source,ruby]\n----\nx <1>\n----\n<1> y\n", "[source,ruby]"),
            ("::\n\n  include::a[] {b} <1>\n", "include::a[] {b} <1>"),
            ("=====  =====\n{a}    <<b>>\n=====  =====\n", "{a}"),
            ("One {a} <<b>>\n=============\n\nx\n\nTwo (C)\n=======\n\ny\n", "One {a} <<b>>"),
            (".. image:: a.png\n   :alt: {b} (C)\n", ""),
        ];
        let bare = rst("x\n", "", None, 1)?;
        let mut wrong = Vec::new();
        for (source, shows) in cases {
            for source in [(*source).to_string(), format!("\u{feff}{source}"), source.replace('\n', "\r\n")] {
                let composed = match rst_caught(&source, "", None, 1) {
                    Ok(composed) => composed,
                    Err(why) => {
                        wrong.push(format!("{source:?}: {why}"));
                        continue;
                    }
                };
                let text = shown_text(&rst_html(&composed));
                if !text.replace("\r\n", "\n").contains(shows) {
                    wrong.push(format!("{source:?}: shows {text:?}"));
                }
                if let Some(row) = composed.rows.rows.iter().find(|row| ["frontMatter", "inactive"].contains(&row.kind)) {
                    wrong.push(format!("{source:?}: row {row:?}"));
                }
                let read = [
                    ("includes", composed.fields.get("includeDirectives") == bare.fields.get("includeDirectives")),
                    ("attributes", composed.document.get("attributes").and_then(Value::as_object).is_none_or(serde_json::Map::is_empty)),
                    ("body end", composed.document.get("bodyEnd") == bare.document.get("bodyEnd")),
                    ("warnings", composed.warnings.is_empty()),
                ];
                wrong.extend(read.iter().filter(|(_, same)| !same).map(|(what, _)| format!("{source:?}: {what} read of it")));
            }
        }
        assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
        Ok(())
    }

    /// A frame of one language is never the base of the other's, and rST has no lint, not even
    /// what AsciiDoc of the same text, tick and name had.
    #[test]
    fn rst_and_asciidoc_share_no_frame() -> TestResult {
        let text = "One.\n\nimage::a.png[]\n";
        for (n, first_rst) in [true, false].into_iter().enumerate() {
            let key = format!("rst-mixed-{n}");
            let (first, second): (fn(&str, &str, Option<u32>, u32) -> _, fn(&str, &str, Option<u32>, u32) -> _) = if first_rst { (rst, run) } else { (run, rst) };
            first(text, &key, None, 1)?;
            for composed in [second(text, &key, Some(1), 1)?, first(text, &key, Some(1), 2)?] {
                assert!(composed.full && composed.edit.is_none() && composed.rows.base.is_none(), "a frame of the other language");
                assert!(composed.units.iter().all(|unit| matches!(unit, Unit::Changed { .. })));
            }
        }
        run(text, "rst-lint", None, 1)?;
        assert!(lint_last("rst-lint", 1, text).is_some_and(|found| !found.is_empty()), "fixture control");
        rst(text, "rst-lint", None, 1)?;
        assert_eq!(lint_last("rst-lint", 1, text), None);
        Ok(())
    }

    /// Each step's milliseconds for about 1 MB of real rST and for an AsciiDoc text as long: opened,
    /// then a letter typed in the middle, three times.
    #[test]
    #[ignore = "timing: GLYPH_RST_CORPUS=<dir with files.txt> cargo test --release -p acdc-glyph-wasm --lib rst_compose_timing -- --ignored --nocapture"]
    fn rst_compose_timing() -> TestResult {
        let dir = std::env::var("GLYPH_RST_CORPUS").map_err(|_| "GLYPH_RST_CORPUS is not set: the folder of the rST files and their list, files.txt")?;
        let list = fs::read_to_string(Path::new(&dir).join("files.txt")).map_err(|e| e.to_string())?;
        let mut real = String::new();
        for name in list.lines() {
            if real.len() >= 1_000_000 {
                break;
            }
            real += &fs::read_to_string(Path::new(&dir).join(name)).map_err(|e| format!("{name}: {e}"))?;
            real += "\n\n";
        }
        let compose_of: [(&str, String, fn(&str, &str, Option<u32>, u32) -> Result<Composed, String>); 2] = [("rst", real, rst), ("asciidoc", big_adoc_doc(1000), run)];
        for (name, doc, compose) in compose_of {
            let at = doc[doc.floor_char_boundary(doc.len() / 2)..].find(". ").map_or(doc.len() / 2, |i| doc.floor_char_boundary(doc.len() / 2) + i);
            for tick in 1..=4 {
                let text = format!("{}{}{}", &doc[..at], "x".repeat(tick as usize - 1), &doc[at..]);
                let started = now_ms();
                let composed = compose(&text, name, (tick > 1).then(|| tick - 1), tick)?;
                let total = now_ms() - started;
                let changed = composed.units.iter().filter(|u| matches!(u, Unit::Changed { .. })).count();
                let steps: Vec<String> = composed.ms.iter().map(|(step, ms)| format!("{step} {ms:.1}")).collect();
                println!("{name} bytes:{} tick:{tick} total:{total:.1} changed:{changed}/{} {:?} | {}", text.len(), composed.units.len(), composed.whole_because, steps.join(" | "));
            }
        }
        Ok(())
    }

    /// Each text of `tree` with the UTF-16 offsets of its first and last character.
    fn tree_texts(tree: &Value, out: &mut Vec<(usize, usize, String)>) {
        match tree {
            Value::Array(items) => items.iter().for_each(|item| tree_texts(item, out)),
            Value::Object(map) => {
                let edge = |n: usize| map.get("location").and_then(|at| at.get(n)?.get("offset")?.as_u64()).and_then(|n| usize::try_from(n).ok());
                if let (Some("string"), Some(text), Some(s), Some(e)) = (map.get("type").and_then(Value::as_str), map.get("value").and_then(Value::as_str), edge(0), edge(1)) {
                    out.push((s, e, text.to_string()));
                }
                map.values().for_each(|value| tree_texts(value, out));
            }
            _ => {}
        }
    }

    /// The numbers of a text's marker, where a click on it lands, cut that text out of the source:
    /// CJK, characters of two UTF-16 units, CRLF, a byte order mark.
    #[test]
    fn rst_marker_numbers_cut_the_text_out_of_the_source() -> TestResult {
        // (source, each text below the header, as the source has it and in its order)
        let cases: &[(&str, &[&str])] = &[
            ("中文 *强调* 😀 **粗 体** ``c😀`` 完\n", &["中文 ", "强调", " 😀 ", "粗 体", " ", "c😀", " 完"]),
            ("a & <b>\n中 *c*\n", &["a & <b>\n中 ", "c"]),
            ("😀 Doc\n======\n\n中 One\n------\n\nx\n\n😀 Two\n------\n\ny\n", &["中 One", "x", "😀 Two", "y"]),
            ("😀 a [1]_ b [*]_\n\n.. [1] 注 *中*\n.. [*] 星 😀\n\n   更多\n", &["😀 a ", " b ", "[*]", "注 ", "中", "[*]", "星 😀", "更多"]),
            ("😀\n\n.. nosuch:: 中\n   :o: 1\n\n   正 *文* 😀\n", &["😀", ".. nosuch:: 中\n   :o: 1\n\n   正 *文* 😀"]),
            ("中 |s| 完\n\n.. |s| replace:: 换 *b*\n", &["中 ", "|s|", "|s|", " 完"]),
            ("* 😀 甲\n  乙\n\n  丙\n* 丁\n", &["😀 甲", "\n", "乙", "丙", "丁"]),
            ("😀::\n\n  x < 1\n\n    中\n", &["😀:", "x < 1", "\n\n", "  中"]),
            (".. note:: 😀 a\n\n.. code:: python\n\n   中 = 1\n", &["😀 a", "中 = 1"]),
            ("`中 <http://a.b>`_ `😀 b`_\n\n.. _😀 b: http://c.d\n", &["中", " ", "😀 b"]),
        ];
        let mut wrong = Vec::new();
        for (source, texts) in cases {
            for source in [(*source).to_string(), format!("\u{feff}{source}"), source.replace('\n', "\r\n")] {
                let composed = rst(&source, "", None, 1)?;
                let units: Vec<u16> = source.encode_utf16().collect();
                // `e` is where the last character starts; a line's break stands at its `\r`.
                let cut = |s: usize, e: usize| {
                    let end = e + if units.get(e).is_some_and(|u| (0xd800..0xdc00).contains(u)) { 2 } else { 1 };
                    String::from_utf16_lossy(units.get(s..end).unwrap_or_default()).replace("\r\n", "\n").replace('\r', "\n")
                };
                let html = rst_html(&composed);
                let mut marked = Vec::new();
                let mut open: Option<Comment<'_>> = None;
                for c in comments(&html) {
                    if c.tag == "I" && matches!(c.kind, "Raw" | "Verbatim") {
                        open = Some(c);
                    } else if let Some((leaf, (s, e))) = open.take().and_then(|leaf| leaf.numbers.map(|n| (leaf, n))) {
                        marked.push((s, e, unescaped(&html[leaf.at.end..c.at.start])));
                    }
                }
                // The text inside a span or a link carries its place in the tree alone.
                let mut held = Vec::new();
                for unit in &composed.units {
                    let Unit::Changed { tree, .. } = unit else { return Err("full frame".into()) };
                    tree_texts(tree, &mut held);
                }
                held.sort_by_key(|(s, ..)| *s);
                for (s, e, text) in marked.iter().chain(&held) {
                    if cut(*s, *e) != *text && cut(*s, *e) != "|s|" {
                        wrong.push(format!("{source:?}: {text:?} at {s} {e}, which is {:?}", cut(*s, *e)));
                    }
                }
                let found: String = held.iter().map(|(s, e, _)| cut(*s, *e)).collect();
                if found != texts.concat() || marked.is_empty() {
                    wrong.push(format!("{source:?}\n  found    {found:?}\n  expected {:?}", texts.concat()));
                }
            }
        }
        assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
        Ok(())
    }

    /// The block table of rST is that of the same page in AsciiDoc: a section's row goes on to its
    /// last block, a table's rows stand where they are written.
    #[test]
    fn rst_blocks_have_the_rows_asciidoc_gives_them() -> TestResult {
        let cases: &[(&str, &str, &[(u32, u32, &str)])] = &[
            ("an overlined title is no front matter", "---\nDoc\n---\n\nx\n", &[(1, 3, "line"), (2, 2, "heading"), (5, 5, "paragraph")]),
            ("a list and its items", "* a\n\n  b\n* c\n", &[(1, 4, "list"), (1, 3, "listItem"), (3, 3, "paragraph"), (4, 4, "listItem")]),
            ("a note", ".. note:: a\n\n   b\n", &[(1, 3, "container"), (1, 1, "paragraph"), (3, 3, "paragraph")]),
            ("an unknown directive", "a\n\n.. nosuch:: b\n\n   c\n", &[(1, 1, "paragraph"), (3, 5, "code")]),
            ("a quote", "a\n\n   b\n\n   -- c\n", &[(1, 1, "paragraph"), (3, 5, "quote"), (3, 3, "paragraph")]),
            ("a footnote drawn in place", "a [*]_\n\n.. [*] b\n", &[(1, 1, "paragraph"), (3, 3, "list"), (3, 3, "listItem")]),
            (
                "sections",
                "a\n\nOne\n===\n\nx\n\nTwo\n---\n\ny\n\nThree\n=====\n\nz\n",
                &[
                    (1, 1, "paragraph"),
                    (3, 11, "section"),
                    (3, 4, "heading"),
                    (6, 6, "paragraph"),
                    (8, 11, "section"),
                    (8, 9, "heading"),
                    (11, 11, "paragraph"),
                    (13, 16, "section"),
                    (13, 14, "heading"),
                    (16, 16, "paragraph"),
                ],
            ),
            (
                "a table",
                "===  ===\nA    B\n===  ===\n1    2\n===  ===\n",
                &[(1, 5, "table"), (2, 2, "paragraph"), (2, 2, "tableRow"), (4, 4, "paragraph"), (4, 4, "tableRow")],
            ),
            (
                "empty cells, simple table",
                "===  ===\n中\n===  ===\n1    2\n===  ===\n",
                &[(1, 5, "table"), (2, 2, "paragraph"), (2, 2, "tableRow"), (4, 4, "paragraph"), (4, 4, "tableRow")],
            ),
            (
                "empty cells, grid table",
                "+----+---+\n| 中 |   |\n+----+---+\n|    | b |\n+----+---+\n|    |   |\n+----+---+\n",
                &[(1, 7, "table"), (2, 2, "paragraph"), (2, 2, "tableRow"), (4, 4, "paragraph"), (4, 4, "tableRow"), (6, 6, "tableRow")],
            ),
            (
                "empty cells, list-table",
                ".. list-table::\n\n   * - 中\n     -\n   * -\n     - b\n",
                &[(1, 6, "table"), (3, 4, "tableRow"), (3, 3, "paragraph"), (5, 6, "tableRow"), (6, 6, "paragraph")],
            ),
            (
                "empty cells, csv-table",
                ".. csv-table::\n\n   中,\n   ,b\n",
                &[(1, 4, "table"), (3, 3, "paragraph"), (3, 3, "tableRow"), (4, 4, "paragraph"), (4, 4, "tableRow")],
            ),
            (
                "a cell of two lines",
                "+---+---+\n| a | b |\n| c |   |\n+---+---+\n",
                &[(1, 4, "table"), (2, 3, "paragraph"), (2, 3, "tableRow"), (2, 2, "paragraph")],
            ),
            (
                "a cell of two rows",
                "+---+---+\n| a | b |\n|   +---+\n|   | c |\n+---+---+\n",
                &[(1, 5, "table"), (2, 2, "paragraph"), (2, 2, "tableRow"), (4, 4, "paragraph"), (4, 4, "tableRow")],
            ),
            (
                "a table in a list item",
                "* a\n\n  +---+---+\n  | b |   |\n  +---+---+\n",
                &[(1, 5, "list"), (1, 5, "listItem"), (3, 5, "table"), (4, 4, "paragraph"), (4, 4, "tableRow")],
            ),
            (
                "overlined sections, one ending in a list",
                "===\nOne\n===\n\nx\n\nTwo\n---\n\n* a\n* 中\n\n===\nSix\n===\n",
                &[
                    // A heading's row starts at the line of its text (`title_line`).
                    (1, 11, "section"),
                    (2, 3, "heading"),
                    (5, 5, "paragraph"),
                    (7, 11, "section"),
                    (7, 8, "heading"),
                    (10, 11, "list"),
                    (10, 10, "listItem"),
                    (11, 11, "listItem"),
                    (13, 15, "section"),
                    (14, 15, "heading"),
                ],
            ),
        ];
        let mut wrong = Vec::new();
        for (name, source, expected) in cases {
            for source in [(*source).to_string(), source.replace('\n', "\r\n")] {
                let got = rst_caught(&source, "", None, 1).map(|composed| composed.rows.rows.iter().map(|row| (row.start, row.end, row.kind)).collect::<Vec<_>>());
                if got.as_deref() != Ok(*expected) {
                    wrong.push(format!("{name}: {source:?}\n  expected {expected:?}\n  got      {got:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{} of {} cases:\n{}", wrong.len(), 2 * cases.len(), wrong.join("\n"));
        Ok(())
    }

    /// Every real rST file composes, without a panic, and no block of it stands outside it.
    #[test]
    #[ignore = "real files: GLYPH_RST_CORPUS=<dir with files.txt> cargo test -p acdc-glyph-wasm --lib every_corpus_file_composes -- --ignored --nocapture"]
    fn every_corpus_file_composes() -> TestResult {
        let dir = std::env::var("GLYPH_RST_CORPUS").map_err(|_| "GLYPH_RST_CORPUS is not set: the folder of the rST files and their list, files.txt")?;
        let list = fs::read_to_string(Path::new(&dir).join("files.txt")).map_err(|e| format!("GLYPH_RST_CORPUS {dir}/files.txt: {e}"))?;
        thread_local! { static PANICKED_AT: RefCell<String> = const { RefCell::new(String::new()) }; }
        std::panic::set_hook(Box::new(|info| PANICKED_AT.with(|at| *at.borrow_mut() = info.location().map(ToString::to_string).unwrap_or_default())));
        let (mut files, mut panicked) = (0, 0);
        let mut refused: std::collections::BTreeMap<String, Vec<String>> = std::collections::BTreeMap::new();
        for name in list.lines().filter(|name| !name.is_empty()) {
            files += 1;
            let bytes = fs::read(Path::new(&dir).join(name)).map_err(|e| format!("{name}: {e}"))?;
            let text = String::from_utf8_lossy(&bytes);
            let path = Path::new(&dir).join(name).to_string_lossy().into_owned();
            let including = |source: &str, key: &str, base: Option<u32>, tick: u32| rst_including(&path, source, key, base, tick);
            let why = match rst_caught(&text, "", None, 1).and_then(|_| caught(including, &text, "", None, 1)) {
                Ok(composed) => {
                    let last = u32::try_from(text.split('\n').count()).unwrap_or(u32::MAX);
                    let Some(row) = composed.rows.rows.iter().find(|row| row.start == 0 || row.end > last) else { continue };
                    format!("a {} row at line {}", row.kind, row.start)
                }
                Err(why) => why,
            };
            let at = PANICKED_AT.with(RefCell::take);
            panicked += usize::from(why.starts_with("panicked"));
            let group: String = format!("{why} {at}").split_inclusive(|c: char| !c.is_ascii_digit()).map(|part| if part.starts_with(|c: char| c.is_ascii_digit()) { format!("0{}", part.trim_start_matches(|c: char| c.is_ascii_digit())) } else { part.to_string() }).collect();
            refused.entry(group).or_default().push(format!("{name}: {why} {at}"));
        }
        let _ = std::panic::take_hook();
        let count: usize = refused.values().map(Vec::len).sum();
        println!("files:{files} composed:{} refused:{} panicked:{panicked}", files - count, count - panicked);
        let groups: Vec<String> = refused.iter().map(|(group, files)| format!("{} files: {group}\n  {}", files.len(), files.join("\n  "))).collect();
        assert!(files > 0, "GLYPH_RST_CORPUS {dir}: no file listed");
        assert!(refused.is_empty(), "{count} of {files} files refused\n{}", groups.join("\n"));
        Ok(())
    }
}
