//! Where a completion stands: which construct owns the cursor and which of its parts the
//! cursor is in, as acdc's own grammar reads it.
//!
//! A line still being typed is read as if finished: the least text that completes it (a
//! stand-in where a target or a value is still empty, a closing bracket) is inserted at
//! the cursor, the result is parsed with the same options as the document, and the answer
//! is read off the tree and the preprocessor's records. The insertion never reaches the
//! answer: everything reported ends at the cursor. When neither the text as written nor the
//! completed text gives the cursor an owner, the answer is `None`.

#[cfg(test)]
#[path = "../completion_tests.rs"]
mod tests;

use std::ops::Range;

use super::attributes::{BlockAttributeMode, ScannedAttribute, scan_attribute_list, scan_block_attribute_list};
use crate::{
    AdmonitionVariant, LineIndex, Location, Options,
    ast::{BlockKind, BlockRef, ContentRef, InlineKind, InlineRef, LocationRef, StructuralRef},
};

/// The construct that owns the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompletionOwner {
    /// A block or inline macro, named as written up to its target: `image::`, `kbd:`, `https:`.
    Macro(String),
    /// `<<target,text>>`.
    XrefShorthand,
    /// `include::target[...]`, as the preprocessor read it.
    Include,
    /// `ifdef::` / `ifndef::` / `ifeval::`, as the preprocessor read it.
    Conditional,
    /// `:name: value`.
    AttributeEntry,
    /// `{name}`.
    AttributeReference,
    /// The `[...]` line above a block, with the block it belongs to (`listing`, `example`,
    /// `pass`, `table`, `ulist`, `olist`, `image`, ...).
    BlockAttributes(String),
    /// The `.Title` line above a block, with the block it belongs to.
    BlockTitle(String),
    /// `NOTE: ` and the other admonition labels opening a paragraph, still being typed.
    AdmonitionLabel,
    /// A content line of a block whose content is not read as AsciiDoc (`stem`, `pass`), with
    /// the block and its style.
    BlockContent(String),
}

/// The part of the owner the cursor is in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CompletionPart {
    Target,
    /// An entry of the attribute list, 1-based; `name` when `name=` is written before the cursor.
    Entry { index: usize, name: Option<String> },
    /// The block style (the first unnamed entry of a block attribute line, or an admonition label).
    Style,
    Title,
    AttributeName,
    AttributeValue(String),
    /// The block's content, from the start of the cursor's line.
    Content,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompletionPlace {
    pub owner: CompletionOwner,
    pub part: CompletionPart,
    /// What the part holds before the cursor; it always ends at the cursor.
    pub written: Range<usize>,
    /// Names already written in the same attribute list, the cursor's entry excluded.
    pub used: Vec<String>,
    /// The block style acdc read for a block attribute line (`source` above a listing).
    pub style: Option<String>,
    /// What the line needed after the cursor for acdc to read the owner (`]`, `>>`, `[]`);
    /// empty when the line already closes it. Stand-ins are never part of it.
    pub closer: String,
}

const STAND_IN: &str = "x";

/// The place the cursor is in. Every place this module answers leaves through here or through
/// `completion_place_as_written`, and only as one about the text before the cursor: what it
/// names as written ends at the cursor and starts at or before it. A reading that names
/// anything else is no place.
pub fn completion_place(text: &str, cursor: usize, options: &Options<'_>) -> Option<CompletionPlace> {
    place_in(text, cursor, options).filter(|p| before_cursor(p, cursor))
}

fn before_cursor(place: &CompletionPlace, cursor: usize) -> bool {
    place.written.start <= place.written.end && place.written.end == cursor
}

fn place_in(text: &str, cursor: usize, options: &Options<'_>) -> Option<CompletionPlace> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    let line = Line::at(text, cursor);
    if let Some(place) = attribute_reference(text, &line, cursor) {
        return Some(place);
    }
    if let Some(place) = admonition_label(text, &line, cursor) {
        return Some(place);
    }
    let (stand_in, closer) = completing_insertion(text, &line, cursor);
    let insertion = format!("{stand_in}{closer}");
    let completed_line = format!("{}{insertion}{}", &text[line.start..cursor], &text[cursor..line.end]);
    let below = completing_line_below(text, &line, &completed_line);
    let mut tries = Vec::new();
    if !insertion.is_empty() || !below.is_empty() {
        tries.push((insertion, closer, below));
    }
    tries.push((String::new(), String::new(), ""));
    for (added, closer, below) in tries {
        let completed = format!("{}{added}{}{below}{}", &text[..cursor], &text[cursor..line.end], &text[line.end..]);
        let line = Line::at(&completed, cursor);
        if let Some(mut place) = read(&completed, &line, cursor, options) {
            place.closer = closer;
            return Some(place);
        }
    }
    None
}

/// The construct the cursor is in as the text reads exactly as written: nothing is inserted.
/// For a caller that tries its own completion of the line (closing a picked reference).
pub fn completion_place_as_written(text: &str, cursor: usize, options: &Options<'_>) -> Option<CompletionPlace> {
    if cursor > text.len() || !text.is_char_boundary(cursor) {
        return None;
    }
    read(text, &Line::at(text, cursor), cursor, options).filter(|p| before_cursor(p, cursor))
}

/// The cursor's line, `start..end` in the text, the newline excluded.
struct Line {
    start: usize,
    end: usize,
}

impl Line {
    fn at(text: &str, cursor: usize) -> Self {
        let start = text[..cursor].rfind('\n').map_or(0, |i| i + 1);
        let end = text[cursor..].find('\n').map_or(text.len(), |i| cursor + i);
        let end = if end > cursor && text[..end].ends_with('\r') { end - 1 } else { end };
        Self { start, end }
    }

    fn text<'t>(&self, text: &'t str) -> &'t str {
        &text[self.start..self.end]
    }
}

/// The least text that lets acdc read the construct the cursor is typing: a stand-in for an
/// empty target or value, and the closers the line still lacks.
fn completing_insertion(text: &str, line: &Line, cursor: usize) -> (&'static str, String) {
    let before = &text[line.start..cursor];
    let after = &text[cursor..line.end];
    let next = after.chars().next();
    let empty_slot = before.ends_with(':') || before.ends_with("<<") || before.ends_with('[') || before.ends_with(',')
        || before.ends_with('=') || before == ".";
    let stand_in = if empty_slot && matches!(next, None | Some(']' | '[' | '>' | ',')) { STAND_IN } else { "" };
    let mut closer = String::new();
    let open_bracket = before.rfind('[').is_some_and(|open| !before[open..].contains(']'));
    if open_bracket && !after.contains(']') {
        closer.push(']');
    }
    // `<<` opens a reference where a word starts, not inside a name (`xref:a<<b.adoc`); a
    // macro whose word starts after it is the nearer opener and is the one being typed.
    let word_start = before.rfind([' ', '\t']).map_or(0, |i| i + 1);
    let macro_word = before[word_start..].contains(':') && !before[word_start..].starts_with(':');
    let open_shorthand = before.rfind("<<").is_some_and(|open| {
        !before[open..].contains(">>")
            && before[..open].chars().next_back().is_none_or(|c| !c.is_alphanumeric())
            && !(macro_word && word_start > open)
    });
    if open_shorthand && !after.contains(">>") {
        closer.push_str(">>");
    }
    // A macro's list follows its target directly: the target's word, from the cursor to the
    // next blank, holds its `[` or the macro has none yet.
    let after_word = after.split([' ', '\t']).next().unwrap_or("");
    let unlisted = closer.is_empty() && !after_word.contains('[');
    let block_macro = before.split_once("::").is_some_and(|(name, target)| {
        !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric()) && !target.contains('[')
    });
    let word = &before[before.rfind([' ', '\t']).map_or(0, |i| i + 1)..];
    let inline_macro = word.contains(':') && !word.starts_with(':') && !word.contains('[');
    if unlisted && (block_macro || inline_macro) {
        closer.push_str("[]");
    }
    (stand_in, closer)
}

/// What goes after the cursor's line: an attribute line with no block under it describes
/// nothing yet, and a stand-in line gives it the paragraph it would style.
fn completing_line_below(text: &str, line: &Line, completed_line: &str) -> &'static str {
    let below = text[line.end..].trim_start_matches('\r').strip_prefix('\n').unwrap_or("");
    let below_line = below.split('\n').next().unwrap_or("").trim_end_matches('\r');
    if completed_line.starts_with('[') && below_line.trim().is_empty() { "\nx" } else { "" }
}

fn read(text: &str, line: &Line, cursor: usize, options: &Options<'_>) -> Option<CompletionPlace> {
    let parsed = crate::parse(text, options).ok()?;
    let lines = LineIndex::new(text);
    let span = |location: LocationRef<'_>| lines.range(&Location::from(location));
    let line_no = text[..line.start].matches('\n').count() + 1;

    if let Some(directive) = parsed.include_directives().iter().find(|d| d.line == line_no) {
        return include(text, line, cursor, directive.target_column, directive.target.len());
    }
    if parsed.conditionals().any(|c| c.start_line() == line_no) {
        return conditional(text, line, cursor);
    }

    let doc = parsed.document();
    let mut candidates: Vec<(Range<usize>, Owned<'_>)> = Vec::new();
    if let Some(range) = doc.header().and_then(|header| span(header.location())) {
        let to_line_end = text[range.end.min(text.len())..].find('\n').map_or(text.len(), |i| range.end + i);
        candidates.push((range.start..to_line_end, Owned::Header));
    }
    for node in doc.descendants() {
        let StructuralRef::Block(block) = node else { continue };
        if let Some(range) = span(block.location()) {
            candidates.push((with_metadata_lines(text, range), Owned::Block(block)));
        }
    }
    walk_inlines(doc.blocks(), &mut |inline| {
        if !is_macro(inline.kind()) {
            return;
        }
        if let Some(range) = span(inline.location()) {
            candidates.push((range, Owned::Inline(inline)));
        }
    });
    let (range, what) = candidates
        .into_iter()
        .filter(|(range, _)| range.start <= cursor && cursor <= range.end)
        // The smallest span; on a tie the inline node, which the block holds.
        .min_by_key(|(range, what)| (range.len(), !matches!(what, Owned::Inline(_))))?;
    match what {
        Owned::Inline(inline) => inline_macro(text, range, cursor, inline),
        Owned::Block(block) => block_place(text, line, cursor, range, block, options),
        Owned::Header => attribute_entry(text, line, cursor),
    }
}

/// A block's span reaches back over the title and attribute lines right above it, which
/// acdc reads as its metadata rather than as blocks of their own.
fn with_metadata_lines(text: &str, range: Range<usize>) -> Range<usize> {
    let end = text[range.end.min(text.len())..].find(['\r', '\n']).map_or(text.len(), |i| range.end + i);
    let mut start = range.start;
    while start > 0 {
        let above_end = start - 1;
        let above_start = text[..above_end].rfind('\n').map_or(0, |i| i + 1);
        let above = &text[above_start..above_end];
        if !(above.starts_with('[') || (above.starts_with('.') && !above.starts_with(".."))) {
            break;
        }
        start = above_start;
    }
    start..end
}

#[derive(Clone, Copy)]
enum Owned<'d> {
    Header,
    Block(BlockRef<'d>),
    Inline(InlineRef<'d>),
}

fn walk_inlines<'d>(blocks: impl Iterator<Item = BlockRef<'d>>, on: &mut dyn FnMut(InlineRef<'d>)) {
    for block in blocks {
        if let Some(title) = block.title() {
            walk_content(title, on);
        }
        match block.kind() {
            BlockKind::Paragraph(p) => walk_content(p.content(), on),
            BlockKind::Section(s) => walk_inlines(s.blocks(), on),
            BlockKind::Example(d) => walk_inlines(d.blocks(), on),
            BlockKind::Quote(d) => walk_inlines(d.blocks(), on),
            BlockKind::Open(d) => walk_inlines(d.blocks(), on),
            BlockKind::Sidebar(d) => walk_inlines(d.blocks(), on),
            BlockKind::Admonition(a) => walk_inlines(a.blocks(), on),
            BlockKind::Verse(v) => walk_content(v.content(), on),
            BlockKind::Table(table) => {
                for row in table.header().into_iter().chain(table.rows()).chain(table.footer()) {
                    for cell in row.cells() {
                        walk_inlines(cell.blocks(), on);
                    }
                }
            }
            BlockKind::UnorderedList(list) => {
                for item in list.items() {
                    walk_content(item.principal(), on);
                    walk_inlines(item.blocks(), on);
                }
            }
            BlockKind::OrderedList(list) => {
                for item in list.items() {
                    walk_content(item.principal(), on);
                    walk_inlines(item.blocks(), on);
                }
            }
            BlockKind::DescriptionList(list) => {
                for item in list.items() {
                    for term in item.terms() {
                        walk_content(term.content(), on);
                    }
                    if let Some(definition) = item.definition() {
                        if let Some(principal) = definition.principal() {
                            walk_content(principal, on);
                        }
                        walk_inlines(definition.blocks(), on);
                    }
                }
            }
            _ => {}
        }
    }
}

fn walk_content<'d>(content: ContentRef<'d>, on: &mut dyn FnMut(InlineRef<'d>)) {
    for inline in content.inlines() {
        on(inline);
        let inner = match inline.kind() {
            InlineKind::Bold(x) => Some(x.content()),
            InlineKind::Italic(x) => Some(x.content()),
            InlineKind::Monospace(x) => Some(x.content()),
            InlineKind::Highlight(x) => Some(x.content()),
            InlineKind::Subscript(x) => Some(x.content()),
            InlineKind::Superscript(x) => Some(x.content()),
            InlineKind::Footnote(f) => f.content(),
            _ => None,
        };
        if let Some(inner) = inner {
            walk_content(inner, on);
        }
    }
}

/// The macros a completion knows; any other inline node owns no part.
fn is_macro(kind: InlineKind<'_>) -> bool {
    matches!(
        kind,
        InlineKind::Image(_)
            | InlineKind::Icon(_)
            | InlineKind::KeyboardShortcut(_)
            | InlineKind::Button(_)
            | InlineKind::MenuPath(_)
            | InlineKind::Footnote(_)
            | InlineKind::Link(_)
            | InlineKind::UrlMacro(_)
            | InlineKind::Stem(_)
            | InlineKind::CrossReference(_)
    )
}

fn inline_macro(text: &str, range: Range<usize>, cursor: usize, inline: InlineRef<'_>) -> Option<CompletionPlace> {
    if !is_macro(inline.kind()) {
        return None;
    }
    let lines = LineIndex::new(text);
    let span = |location: LocationRef<'_>| lines.range(&Location::from(location));
    // Where acdc records the target, its parts come from the tree: a reference into another
    // document is located at its target alone, and a spelled target may hold any character.
    match inline.kind() {
        InlineKind::CrossReference(x) => {
            let target = span(x.target_location())?;
            let shorthand = x.form() == crate::XrefForm::Shorthand;
            let owner = if shorthand { CompletionOwner::XrefShorthand } else { CompletionOwner::Macro("xref:".into()) };
            if cursor >= target.start && cursor <= target.end {
                return Some(place(owner, CompletionPart::Target, target.start..cursor));
            }
            if shorthand {
                let comma = text.get(target.end..cursor)?.find(',').map(|i| target.end + i)?;
                return Some(place(owner, CompletionPart::Entry { index: 1, name: None }, comma + 1..cursor));
            }
            let open = text[target.end..].find('[').map(|i| target.end + i)?;
            let close = text[open..].find(']').map_or(text.len(), |i| open + i);
            return entry_place(text, open + 1..close, cursor, owner, scan_attribute_list, false);
        }
        InlineKind::Link(l) => {
            let target = span(l.target_location())?;
            if text.get(..target.start)?.ends_with("link:") {
                let owner = CompletionOwner::Macro("link:".into());
                if cursor >= target.start && cursor <= target.end {
                    return Some(place(owner, CompletionPart::Target, target.start..cursor));
                }
                let open = text[target.end..].find('[').map(|i| target.end + i)?;
                let close = text[open..].find(']').map_or(text.len(), |i| open + i);
                return entry_place(text, open + 1..close, cursor, owner, scan_attribute_list, false);
            }
        }
        InlineKind::Image(i) => {
            if let Some(list) = i.attribute_list_location().and_then(span) {
                let open = list.start.checked_sub(1)?;
                let name_end = text.get(range.start..open)?.find(':').map(|c| range.start + c + 1)?;
                let owner = CompletionOwner::Macro("image:".into());
                if cursor >= name_end && cursor <= open {
                    return Some(place(owner, CompletionPart::Target, name_end..cursor));
                }
                return entry_place(text, list.start..list.end.max(list.start), cursor, owner, scan_attribute_list, false);
            }
        }
        _ => {}
    }
    let node = text.get(range.clone())?;
    if let Some(inner) = node.strip_prefix("<<") {
        let start = range.start + 2;
        let body_end = inner.find(">>").map_or(range.end, |i| start + i);
        let comma = text.get(start..body_end)?.find(',').map(|i| start + i);
        return Some(match comma {
            Some(comma) if cursor > comma => place(CompletionOwner::XrefShorthand, CompletionPart::Entry { index: 1, name: None }, comma + 1..cursor),
            _ => place(CompletionOwner::XrefShorthand, CompletionPart::Target, start..cursor),
        });
    }
    macro_parts(text, range, cursor)
}

/// `name:target[list]` / `name::target[list]` spanning `range`.
fn macro_parts(text: &str, range: Range<usize>, cursor: usize) -> Option<CompletionPlace> {
    let node = text.get(range.clone())?;
    let colon = node.find(':')?;
    let name_len = if node[colon..].starts_with("::") { colon + 2 } else { colon + 1 };
    let owner = CompletionOwner::Macro(node[..name_len].to_string());
    let target_start = range.start + name_len;
    let open = node.find('[').map(|i| range.start + i);
    match open {
        Some(open) if cursor > open => {
            let close = text.get(open..range.end.min(text.len()))?.rfind(']').map_or(range.end, |i| open + i);
            entry_place(text, open + 1..close.max(open + 1), cursor, owner, scan_attribute_list, false)
        }
        _ if cursor >= target_start => Some(place(owner, CompletionPart::Target, target_start..cursor)),
        _ => None,
    }
}

fn entry_place(
    text: &str,
    list: Range<usize>,
    cursor: usize,
    owner: CompletionOwner,
    scan: impl Fn(&str, &[Range<usize>]) -> Vec<ScannedAttribute>,
    style_first: bool,
) -> Option<CompletionPlace> {
    if cursor < list.start || cursor > list.end {
        return None;
    }
    let source = text.get(list.clone())?;
    let entries = scan(source, &[]);
    let at = cursor - list.start;
    let commas: Vec<usize> = entries.iter().map(|e| e.value_end).collect();
    let index = commas.iter().take_while(|&&end| end < at && source[end..at].contains(',')).count();
    let entry = entries.get(index);
    let used = entries
        .iter()
        .enumerate()
        .filter(|(i, _)| *i != index)
        .filter_map(|(_, e)| e.name.clone())
        .collect();
    let entry_start = if index == 0 { 0 } else { source[..at].rfind(',').map_or(0, |c| c + 1) };
    let entry_start = entry_start + source[entry_start..at].len() - source[entry_start..at].trim_start().len();
    let (part, written_from) = match entry {
        Some(e) if e.name.is_some() && at >= e.value_start => {
            (CompletionPart::Entry { index: index + 1, name: e.name.clone() }, e.value_start)
        }
        _ if style_first && index == 0 => (CompletionPart::Style, entry_start),
        _ => (CompletionPart::Entry { index: index + 1, name: None }, entry_start),
    };
    let mut out = place(owner, part, list.start + written_from..cursor);
    out.used = used;
    Some(out)
}

fn block_name(kind: BlockKind<'_>) -> &'static str {
    match kind {
        BlockKind::Listing(_) => "listing",
        BlockKind::Literal(_) => "literal",
        BlockKind::Example(_) => "example",
        BlockKind::Passthrough(_) => "pass",
        BlockKind::Stem(_) => "stem",
        BlockKind::Table(_) => "table",
        BlockKind::UnorderedList(_) => "ulist",
        BlockKind::OrderedList(_) => "olist",
        BlockKind::Image(_) => "image",
        BlockKind::Video(_) => "video",
        BlockKind::Audio(_) => "audio",
        BlockKind::Admonition(_) => "admonition",
        BlockKind::Paragraph(_) => "paragraph",
        BlockKind::Quote(_) => "quote",
        BlockKind::Sidebar(_) => "sidebar",
        BlockKind::Open(_) => "open",
        _ => "other",
    }
}

fn block_style(kind: BlockKind<'_>) -> Option<&str> {
    match kind {
        BlockKind::Listing(b) => b.style(),
        BlockKind::Paragraph(b) => b.style(),
        BlockKind::Example(b) => b.style(),
        BlockKind::Passthrough(b) => b.style(),
        BlockKind::Stem(b) => b.style(),
        BlockKind::Table(b) => b.style(),
        BlockKind::UnorderedList(b) => b.style(),
        BlockKind::OrderedList(b) => b.style(),
        _ => None,
    }
}

fn block_place(
    text: &str,
    line: &Line,
    cursor: usize,
    range: Range<usize>,
    block: BlockRef<'_>,
    options: &Options<'_>,
) -> Option<CompletionPlace> {
    let line_text = line.text(text);
    let name = block_name(block.kind());
    let _ = range;
    let inside_metadata = line.start >= range.start && !content_line(block, text, line);
    if matches!(block.kind(), BlockKind::DocumentAttribute(_)) {
        return attribute_entry(text, line, cursor);
    }
    if inside_metadata && line_text.starts_with('[') {
        let close = line_text.rfind(']').map_or(line.end, |i| line.start + i);
        let mode = options.compatibility_mode;
        let scan = move |source: &str, _: &[Range<usize>]| scan_block_attribute_list(source, mode, BlockAttributeMode::Block);
        let mut out = entry_place(text, line.start + 1..close.max(line.start + 1), cursor, CompletionOwner::BlockAttributes(name.into()), scan, true)?;
        out.style = block_style(block.kind()).map(str::to_string);
        return Some(out);
    }
    if inside_metadata && line_text.starts_with('.') && !line_text.starts_with("..") {
        return Some(place(CompletionOwner::BlockTitle(name.into()), CompletionPart::Title, line.start + 1..cursor));
    }
    match block.kind() {
        BlockKind::Image(_) | BlockKind::Video(_) | BlockKind::Audio(_) => macro_parts(text, line.start..line.end, cursor),
        BlockKind::Stem(_) | BlockKind::Passthrough(_) if !delimiter_line(line_text) => {
            let mut out = place(CompletionOwner::BlockContent(name.into()), CompletionPart::Content, line.start..cursor);
            out.style = block_style(block.kind()).map(str::to_string);
            Some(out)
        }
        _ => None,
    }
}

/// A block's opening or closing delimiter line (`++++`, `----`, ...): one character, four or more times.
fn delimiter_line(line: &str) -> bool {
    let mut chars = line.chars();
    chars.next().is_some_and(|first| line.len() >= 4 && chars.all(|c| c == first) && !first.is_alphanumeric())
}

/// Whether `line` holds the block's own content rather than its title or attribute lines:
/// the content starts at the first line of the block's span that is neither.
fn content_line(block: BlockRef<'_>, text: &str, line: &Line) -> bool {
    let lines = LineIndex::new(text);
    let Some(range) = lines.range(&Location::from(block.location())) else { return true };
    let mut at = range.start;
    while at < line.start {
        let end = text[at..].find('\n').map_or(text.len(), |i| at + i);
        let l = &text[at..end];
        if !(l.starts_with('[') || (l.starts_with('.') && !l.starts_with(".."))) {
            return true;
        }
        at = end + 1;
    }
    let l = line.text(text);
    !(l.starts_with('[') || (l.starts_with('.') && !l.starts_with("..")))
}

fn include(text: &str, line: &Line, cursor: usize, target_column: usize, target_len: usize) -> Option<CompletionPlace> {
    let target = line.start + target_column..line.start + target_column + target_len;
    if cursor >= target.start && cursor <= target.end {
        return Some(place(CompletionOwner::Include, CompletionPart::Target, target.start..cursor));
    }
    let open = text.get(target.end..line.end)?.find('[').map(|i| target.end + i)?;
    let close = text.get(open..line.end)?.rfind(']').map_or(line.end, |i| open + i);
    entry_place(text, open + 1..close.max(open + 1), cursor, CompletionOwner::Include, scan_attribute_list, false)
}

fn conditional(text: &str, line: &Line, cursor: usize) -> Option<CompletionPlace> {
    let line_text = line.text(text);
    let names_start = line.start + line_text.find("::")? + 2;
    let names_end = line_text.find('[').map_or(line.end, |i| line.start + i);
    if cursor < names_start || cursor > names_end {
        return None;
    }
    let from = text[names_start..cursor].rfind([',', '+']).map_or(names_start, |i| names_start + i + 1);
    Some(place(CompletionOwner::Conditional, CompletionPart::AttributeName, from..cursor))
}

/// `:name:` / `:name: value`, on a line acdc read as an attribute entry (the header's or a
/// body `DocumentAttribute` block).
fn attribute_entry(text: &str, line: &Line, cursor: usize) -> Option<CompletionPlace> {
    let line_text = line.text(text);
    let rest = line_text.strip_prefix(':')?;
    let name_end = rest.find(':').map(|i| line.start + 1 + i);
    match name_end {
        Some(end) if cursor > end => {
            let name = text[line.start + 1..end].trim_start_matches('!').trim_end_matches('!').to_string();
            let value_start = end + 1 + text[end + 1..cursor].len() - text[end + 1..cursor].trim_start().len();
            Some(place(CompletionOwner::AttributeEntry, CompletionPart::AttributeValue(name), value_start..cursor))
        }
        _ if cursor > line.start => Some(place(CompletionOwner::AttributeEntry, CompletionPart::AttributeName, line.start + 1..cursor)),
        _ => None,
    }
}

/// `{name` before the cursor, on a line where acdc reads attribute references: the reference
/// is replaced before parsing, so no node stands for it.
fn attribute_reference(text: &str, line: &Line, cursor: usize) -> Option<CompletionPlace> {
    let before = &text[line.start..cursor];
    let open = before.rfind('{')?;
    let name = &before[open + 1..];
    if before[..open].ends_with('\\') || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return None;
    }
    if name.chars().next().is_some_and(|c| !(c.is_ascii_alphanumeric() || c == '_')) {
        return None;
    }
    Some(place(CompletionOwner::AttributeReference, CompletionPart::AttributeName, line.start + open + 1..cursor))
}

/// The labels of `AdmonitionVariant`, upper case as written in a paragraph.
fn admonition_labels() -> [String; 5] {
    let label = |v: AdmonitionVariant| match v {
        AdmonitionVariant::Note | AdmonitionVariant::Tip | AdmonitionVariant::Important | AdmonitionVariant::Caution | AdmonitionVariant::Warning => {
            v.to_string().to_uppercase()
        }
    };
    [
        label(AdmonitionVariant::Note),
        label(AdmonitionVariant::Tip),
        label(AdmonitionVariant::Important),
        label(AdmonitionVariant::Caution),
        label(AdmonitionVariant::Warning),
    ]
}

/// An upper-case word opening the line and followed by `: `, the cursor in it, that is the
/// start of an admonition label.
fn admonition_label(text: &str, line: &Line, cursor: usize) -> Option<CompletionPlace> {
    let line_text = line.text(text);
    let colon = line_text.find(": ")?;
    let word = &line_text[..colon];
    if cursor > line.start + colon || word.is_empty() || !word.chars().all(|c| c.is_ascii_uppercase()) {
        return None;
    }
    let typed = &text[line.start..cursor];
    admonition_labels().iter().any(|l| l.starts_with(typed)).then(|| {
        place(CompletionOwner::AdmonitionLabel, CompletionPart::Style, line.start..cursor)
    })
}

fn place(owner: CompletionOwner, part: CompletionPart, written: Range<usize>) -> CompletionPlace {
    CompletionPlace { owner, part, written, used: Vec::new(), style: None, closer: String::new() }
}
