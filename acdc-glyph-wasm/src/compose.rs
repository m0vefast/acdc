//! One parse per keystroke for Glyph: the tree, acdc's marked HTML and lint,
//! cut into units (top-level blocks, sections flattened to their heading,
//! top-level lists split into items); only units whose HTML changed since the
//! frame the page shows are handed back.

use std::cell::RefCell;

use acdc_parser::OptionsBuilder;
use serde_json::Value;

use crate::{LintJson, WarningJson};

pub struct ComposeInput<'a> {
    pub source: &'a str,
    /// The vault path of the document, for includes; `None` parses without one.
    pub file: Option<&'a str>,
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
    Changed { index: usize, tree: Value, html: String },
}

/// One entry of the footnotes list, in number order.
#[derive(Debug, Clone, PartialEq)]
pub enum Note {
    /// Unchanged since the base frame: the page reuses that frame's entry `from`, whose
    /// body now starts at UTF-16 offset `start`.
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
    pub warnings: Vec<WarningJson>,
    pub lint: Vec<LintJson>,
    /// What a whole parse answers beside its tree (`document_fields`).
    pub fields: serde_json::Map<String, Value>,
    /// The page's block table of this parse (`page_rows`).
    pub rows: Vec<acdc_converters_core::page_rows::PageRow>,
    /// The footnotes list, `nofootnotes` or not: the page decides whether to draw it.
    pub footnotes: Vec<Note>,
}

/// The frames the page may name as its base: the last few composed, per document.
const KEPT_FRAMES: usize = 4;

struct Frame {
    doc_key: String,
    tick: u32,
    keys: Vec<String>,
    notes: Vec<String>,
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
    let options = parser.clone().build().map_err(|e| e.to_string())?;
    let parsed = match input.file {
        Some(file) => acdc_parser::parse_file_text(input.source, file, &options),
        None => acdc_parser::parse(input.source, &options),
    }
    .map_err(|e| e.to_string())?;
    let positions = acdc_parser::SourcePositions::new(input.source);
    let html = utf16_markers(&glyph_html(&parsed, parser)?, &positions);
    let mut document = crate::document_json(&parsed, input.source)?;
    let (header, raw) = split_units(&html, &mut document, &Places { source: input.source, positions: &positions })?;
    if let Some(object) = document.as_object_mut() {
        object.remove("blocks");
    }
    let keys: Vec<String> = raw.iter().map(|unit| unit_key(&unit.html, &unit.tree)).collect::<Result<_, _>>()?;
    let mut lists: Vec<std::ops::Range<usize>> = Vec::new();
    for (index, unit) in raw.iter().enumerate() {
        let Some(list) = unit.list else { continue };
        match lists.last_mut() {
            Some(range) if range.end == index && raw[range.start].list == Some(list) => range.end = index + 1,
            _ => lists.push(index..index + 1),
        }
    }
    let keyed = !input.doc_key.is_empty();
    let base = input.base_tick.filter(|_| keyed).and_then(|tick| base_keys(input.doc_key, tick));
    let from = base.as_ref().map(|(old, _)| align(old, &keys));
    let units = raw
        .into_iter()
        .enumerate()
        .map(|(index, unit)| match from.as_ref().and_then(|from| from[index]) {
            Some(from) => Unit::Kept { index, from, start: unit_start(&unit.tree) },
            None => Unit::Changed { index, tree: unit.tree, html: unit.html },
        })
        .collect();
    let notes = footnote_entries(&html, &parsed)?;
    let note_keys: Vec<String> = notes.iter().map(|note| format!("{}\0{}\0{}", note.key, note.number, note.id.as_deref().unwrap_or(""))).collect();
    let notes_from = base.as_ref().map(|(_, old)| align(old, &note_keys));
    let footnotes = notes
        .into_iter()
        .enumerate()
        .map(|(index, note)| match notes_from.as_ref().and_then(|from| from[index]) {
            Some(from) => Note::Kept { from, start: note.start },
            None => Note::Changed { number: note.number, id: note.id, html: note.html, start: note.start, end: note.end },
        })
        .collect();
    if keyed {
        remember(input.doc_key, input.tick, keys, note_keys);
    }
    Ok(Composed {
        full: from.is_none(),
        units,
        document,
        header,
        lists,
        warnings: parsed.warnings().iter().map(crate::warning_to_json).collect(),
        lint: lint(input.source, &parsed),
        fields: crate::document_fields(&parsed),
        rows: acdc_converters_core::page_rows::page_rows(&parsed, input.source, input.file),
        footnotes,
    })
}

struct RawNote {
    number: u32,
    id: Option<String>,
    html: String,
    key: String,
    start: usize,
    end: usize,
}

/// The footnotes list as the export draws it (`<!--F number s e-->` … `<!--/F-->`), each entry
/// with the id the document registered for its number.
fn footnote_entries(html: &str, parsed: &acdc_parser::ParseResult) -> Result<Vec<RawNote>, String> {
    let ids: std::collections::HashMap<u32, Option<String>> = parsed.document().footnotes().map(|note| (note.number(), note.id().map(str::to_string))).collect();
    let mut notes = Vec::new();
    let mut open: Option<Comment<'_>> = None;
    for comment in comments(html) {
        match comment.tag {
            "F" => open = Some(comment),
            "/F" => {
                let entry = open.take().ok_or("a footnote marker closes nothing")?;
                let number: u32 = entry.kind.parse().map_err(|e| format!("footnote marker number {:?}: {e}", entry.kind))?;
                let (start, end) = entry.numbers.ok_or("a footnote marker without its place")?;
                notes.push(RawNote {
                    number,
                    id: ids.get(&number).cloned().ok_or_else(|| format!("footnote {number} not registered"))?,
                    html: html[entry.at.end..comment.at.start].to_string(),
                    key: relative_key(&html[entry.at.start..comment.at.end]),
                    start,
                    end,
                });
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
    for diagnostic in report.diagnostics() {
        let json = crate::lint_diag_to_json(diagnostic);
        let at = diagnostic.location().and_then(|at| at.location.start.include_line);
        let moved = match at {
            Some(line) => LintJson { line: usize::try_from(line).ok(), column: Some(1), ..json },
            None => json,
        };
        if !out.contains(&moved) {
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
fn utf16_markers(html: &str, positions: &acdc_parser::SourcePositions<'_>) -> String {
    let at = |byte: usize| positions.utf16_at(positions.input_byte(byte));
    let mut out = String::with_capacity(html.len());
    let mut last = 0;
    for c in comments(html) {
        let (Some((s, e)), None) = (c.numbers, c.chain) else { continue };
        out.push_str(&html[last..c.at.start]);
        last = c.at.end;
        if c.kind.is_empty() {
            out.push_str(&format!("<!--{} {} {}-->", c.tag, at(s), at(e)));
        } else {
            out.push_str(&format!("<!--{} {} {} {}-->", c.tag, c.kind_token(), at(s), at(e)));
        }
    }
    out.push_str(&html[last..]);
    out
}

fn base_keys(doc_key: &str, tick: u32) -> Option<(Vec<String>, Vec<String>)> {
    FRAMES.with(|frames| {
        frames
            .borrow()
            .iter()
            .find(|frame| frame.doc_key == doc_key && frame.tick == tick)
            .map(|frame| (frame.keys.clone(), frame.notes.clone()))
    })
}

fn remember(doc_key: &str, tick: u32, keys: Vec<String>, notes: Vec<String>) {
    FRAMES.with(|frames| {
        let mut frames = frames.borrow_mut();
        frames.retain(|frame| !(frame.doc_key == doc_key && frame.tick == tick));
        frames.push(Frame { doc_key: doc_key.to_string(), tick, keys, notes });
        let excess = frames.len().saturating_sub(KEPT_FRAMES);
        frames.drain(..excess);
    });
}

/// For each new unit, the old unit it reuses: equal leading and trailing runs
/// first (as the page's `alignByKeys`), then, between them, an old unit with the
/// same key not reused yet.
fn align(old: &[String], new: &[String]) -> Vec<Option<usize>> {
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
/// table's kind, none on a table cell), `<!--L s e-->`, `<!--T s e-->`, `<!--I Kind s e-->`,
/// `<!--H-->` and their closers.
struct Comment<'h> {
    at: std::ops::Range<usize>,
    tag: &'h str,
    kind: &'h str,
    page: Option<&'h str>,
    numbers: Option<(usize, usize)>,
    chain: Option<&'h str>,
}

impl Comment<'_> {
    /// The kind as the marker writes it: `Kind/page`.
    fn kind_token(&self) -> String {
        self.page.map_or_else(|| self.kind.to_string(), |page| format!("{}/{page}", self.kind))
    }
}

fn comments(html: &str) -> impl Iterator<Item = Comment<'_>> + '_ {
    let mut from = 0;
    std::iter::from_fn(move || {
        loop {
            let open = from + html.get(from..)?.find("<!--")?;
            let close = open + html.get(open..)?.find("-->")? + 3;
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
            let chain = parts.next().and_then(|c| c.strip_prefix('@'));
            return Some(Comment { at: open..close, tag, kind, page, numbers, chain });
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
            return position.get("offset").and_then(Value::as_u64);
        };
        let line = usize::try_from(line).ok()?;
        let column = if end { self.source.lines().nth(line.checked_sub(1)?)?.trim_end().chars().count() } else { 1 };
        self.positions.utf16(line, column).and_then(|n| u64::try_from(n).ok())
    }
}

/// The UTF-16 offset a serialized location starts at, and its include chain.
fn tree_start(tree: &Value) -> (Option<usize>, Vec<String>) {
    let start = tree.get("location").and_then(|l| l.get(0));
    let chain = start
        .and_then(|s| s.get("file"))
        .and_then(Value::as_array)
        .map(|files| files.iter().filter_map(|f| f.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    let offset = start.and_then(|s| s.get("offset")).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
    (offset, chain)
}

fn decode_chain(chain: &str) -> Vec<String> {
    chain
        .split('>')
        .map(|target| target.replace("%20", " ").replace("%2D", "-").replace("%3E", ">").replace("%25", "%"))
        .collect()
}

/// The marker and the tree node it is paired with stand at the same place.
fn check_pair(marked: &Marked<'_>, tree: &Value) -> Result<(), String> {
    let (offset, chain) = tree_start(tree);
    let marker_chain = marked.open.chain.map(decode_chain).unwrap_or_default();
    let same = if chain.is_empty() {
        marker_chain.is_empty() && offset.is_some() && offset == marked.open.numbers.map(|(s, _)| s)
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
    html: String,
    tree: Value,
    /// For a list item, which list of this frame it belongs to.
    list: Option<usize>,
}

/// `value[key]` taken out as an array, an empty one left in its place.
fn taken_array(value: &mut Value, key: &str) -> Vec<Value> {
    match value.get_mut(key).map(Value::take) {
        Some(Value::Array(items)) => {
            value[key] = Value::Array(Vec::new());
            items
        }
        _ => Vec::new(),
    }
}

/// Each unit takes its own tree node: a section's heading unit its section without its
/// blocks, a list item's unit its list holding that item alone. Nothing is copied but a
/// list's own fields, once per item.
fn units_of(
    marked: &[Marked<'_>],
    tree: Vec<Value>,
    html: &str,
    out: &mut Vec<RawUnit>,
    lists: &mut usize,
    places: &Places<'_>,
) -> Result<(), String> {
    if marked.len() != tree.len() {
        return Err(format!("{} block markers for {} tree blocks", marked.len(), tree.len()));
    }
    for (node, mut block) in marked.iter().zip(tree) {
        check_pair(node, &block)?;
        let whole = node.open.at.start..node.close.end;
        if node.open.kind == "Section" {
            let heading_end = node.children.first().map_or(node.close.start, |child| child.open.at.start);
            let children = taken_array(&mut block, "blocks");
            // A title written above the heading is its first block's (asciidoctor `next_section`):
            // the heading's unit keeps where it is written.
            if let (Some(title), Some(object)) = (children.first().and_then(|child| child.get("title")).cloned(), block.as_object_mut()) {
                object.insert("firstTitle".to_string(), title);
            }
            out.push(RawUnit { html: format!("{}<!--/B-->", &html[node.open.at.start..heading_end]), tree: block, list: None });
            units_of(&node.children, children, html, out, lists, places)?;
        } else if LIST_KINDS.contains(&node.open.kind) && !node.children.is_empty() {
            let items = taken_array(&mut block, "items");
            if node.children.len() != items.len() || node.children.iter().any(|item| item.open.tag != "L") {
                return Err(format!("{} item markers for {} tree items", node.children.len(), items.len()));
            }
            let head = &html[node.open.at.end..node.children[0].open.at.start];
            let tail = &html[node.children[node.children.len() - 1].close.end..node.close.end];
            let list_start = block.get("location").and_then(|l| l.get(0)).cloned();
            for (k, (item, item_tree)) in node.children.iter().zip(items).enumerate() {
                check_pair(item, &item_tree)?;
                let mut list = block.clone();
                let mut open = html[node.open.at.clone()].to_string();
                // A unit stands at its item; the first takes the list's title and attribute lines.
                let item_place = item_tree.get("location").and_then(Value::as_array).filter(|_| node.open.chain.is_none());
                if let (Some(place), Some(list_start)) = (item_place, &list_start) {
                    let start = if k == 0 { list_start.clone() } else { place.first().cloned().unwrap_or(Value::Null) };
                    let end = place.get(1).cloned().unwrap_or(Value::Null);
                    let (Some(s), Some(e)) = (places.offset(&start, false), places.offset(&end, true)) else {
                        return Err(format!("list item at {:?} without a place", item.open.numbers));
                    };
                    open = format!("<!--B {} {s} {e}-->", node.open.kind_token());
                    if let Some(object) = list.as_object_mut() {
                        object.insert("location".into(), Value::Array(vec![start, end]));
                    }
                }
                if let Some(object) = list.as_object_mut() {
                    object.insert("items".into(), Value::Array(vec![item_tree]));
                }
                out.push(RawUnit {
                    html: format!("{open}{head}{}{tail}", &html[item.open.at.start..item.close.end]),
                    tree: list,
                    list: Some(*lists),
                });
            }
            *lists += 1;
        } else {
            out.push(RawUnit { html: html[whole].to_string(), tree: block, list: None });
        }
    }
    Ok(())
}

/// The header's marked HTML and the units, each paired with its tree node.
/// The document's blocks are handed to the units: the document is left without them.
fn split_units(html: &str, document: &mut Value, places: &Places<'_>) -> Result<(Option<String>, Vec<RawUnit>), String> {
    let (header, marked) = marked_tree(html)?;
    let blocks = taken_array(document, "blocks");
    let mut units = Vec::new();
    units_of(&marked, blocks, html, &mut units, &mut 0, places)?;
    // A header that draws nothing (no title, no contents) is none.
    let header = header.map(|range| html[range].to_string()).filter(|h| h.trim() != "<!--H--><!--/H-->");
    Ok((header, units))
}

/// A unit's comparison key: `relative_key` of its HTML, then its tree as `serde_json` writes it
/// with its places written `null` (`Placeless`), straight from the tree.
fn unit_key(html: &str, tree: &Value) -> Result<String, String> {
    let mut key = relative_key(html);
    key.push('\0');
    key.push_str(&serde_json::to_string(&Placeless(tree)).map_err(|e| format!("unit key: {e}"))?);
    Ok(key)
}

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

/// A unit's HTML with main-file marker positions relative to the unit's start, so text typed
/// before it leaves it equal. A section's or list's own marker carries no numbers: its end
/// moves with any change inside.
fn relative_key(html: &str) -> String {
    let all: Vec<Comment<'_>> = comments(html).collect();
    let container = |c: &Comment<'_>| c.tag == "B" && (c.kind == "Section" || LIST_KINDS.contains(&c.kind));
    let base = all
        .iter()
        .find(|c| matches!(c.tag, "B" | "L" | "F") && (!container(c) || c.kind == "Section"))
        .and_then(|c| c.numbers)
        .map_or(0, |(s, _)| s);
    let mut key = String::with_capacity(html.len());
    let mut last = 0;
    for c in &all {
        key.push_str(&html[last..c.at.start]);
        last = c.at.end;
        match (c.numbers, c.chain, container(c)) {
            (Some(_), None, true) => key.push_str(&format!("<!--{} {}-->", c.tag, c.kind_token())),
            (Some((s, e)), None, false) => {
                key.push_str(&format!("<!--{} {} {} {}-->", c.tag, c.kind_token(), s.wrapping_sub(base), e.wrapping_sub(base)));
            }
            _ => key.push_str(&html[c.at.clone()]),
        }
    }
    key.push_str(&html[last..]);
    key
}

/// UTF-16 offset a unit starts at: its first item for a list, else its node;
/// `None` for included content.
fn unit_start(tree: &Value) -> Option<usize> {
    let node = tree.get("items").and_then(|items| items.get(0)).unwrap_or(tree);
    node.get("location")?.get(0)?.get("offset")?.as_u64().and_then(|n| usize::try_from(n).ok())
}

#[cfg(test)]
mod tests {
    use std::{fs, path::Path};

    use acdc_parser::Options;

    use super::*;

    type TestResult = Result<(), String>;

    /// A tree as the unit key writes it, whole.
    fn placeless(tree: &Value) -> Result<String, String> {
        serde_json::to_string(&Placeless(tree)).map_err(|e| e.to_string())
    }

    fn builder() -> OptionsBuilder<'static> {
        Options::builder().with_safe_mode(acdc_parser::SafeMode::Unsafe)
    }

    fn run(source: &str, key: &str, base: Option<u32>, tick: u32) -> Result<Composed, String> {
        compose(&ComposeInput { source, file: None, doc_key: key, base_tick: base, tick }, builder())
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

    /// One random edit of the kinds a person makes while typing.
    fn edit(text: &str, rng: &mut Lcg) -> String {
        let starts = line_starts(text);
        let line = starts[rng.next(starts.len())];
        let mut out = text.to_string();
        match rng.next(7) {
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
            _ => {
                let chars: Vec<usize> = text.char_indices().map(|(i, _)| i).collect();
                if let Some(&at) = chars.get(rng.next(chars.len())) {
                    out.insert(at, 'y');
                }
            }
        }
        out
    }

    /// The previous frame's units plus this result give exactly the full result.
    fn reconstruct(previous: &[FullUnit], composed: &Composed) -> Result<Vec<FullUnit>, String> {
        composed
            .units
            .iter()
            .enumerate()
            .map(|(at, unit)| match unit {
                Unit::Changed { index, tree, html } if *index == at => Ok(FullUnit { html: html.clone(), tree: tree.clone() }),
                Unit::Kept { index, from, .. } if *index == at => {
                    previous.get(*from).cloned().ok_or_else(|| format!("kept unit {at} from {from} past {}", previous.len()))
                }
                _ => Err(format!("unit {at} out of order")),
            })
            .collect()
    }

    #[test]
    fn kept_plus_changed_equals_full() -> TestResult {
        let mut checked = 0;
        for (n, original) in corpus().iter().enumerate() {
            let key = format!("kept-{n}");
            let mut rng = Lcg(n as u64 + 1);
            let mut text = original.clone();
            let Ok(first) = run(&text, &key, None, 0) else { continue };
            let mut shown = full_units(&first)?;
            for tick in 1..=30u32 {
                text = edit(&text, &mut rng);
                let Ok(fresh) = run(&text, &format!("fresh-{n}-{tick}"), None, 0) else { continue };
                let incremental = run(&text, &key, Some(tick - 1), tick)?;
                let full = full_units(&fresh)?;
                let rebuilt = reconstruct(&shown, &incremental)?;
                let keys = |units: &[FullUnit]| units.iter().map(|u| relative_key(&u.html)).collect::<Vec<_>>();
                if keys(&rebuilt) != keys(&full) {
                    return Err(format!("doc {n} tick {tick}: rebuilt units differ from the full frame\n{text}"));
                }
                let held = |units: &[FullUnit]| units.iter().map(|u| placeless(&u.tree)).collect::<Result<Vec<_>, _>>();
                if held(&rebuilt)? != held(&full)? {
                    return Err(format!("doc {n} tick {tick}: a kept unit's tree holds what the full frame's does not\n{text}"));
                }
                for unit in &incremental.units {
                    if let Unit::Kept { index, start, .. } = unit
                        && *start != unit_start(&full[*index].tree)
                    {
                        return Err(format!("doc {n} tick {tick}: kept unit {index} starts at {start:?}, full says {:?}", unit_start(&full[*index].tree)));
                    }
                }
                assert_eq!(incremental.document, fresh.document);
                shown = full;
                checked += 1;
            }
        }
        assert!(checked > 10_000, "steps checked: {checked}");
        Ok(())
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
        let mut checked = 0;
        for unit in &composed.units {
            let Unit::Changed { tree, html, .. } = unit else { return Err("full frame".into()) };
            let first = comments(html).find(|c| c.tag == "L" || (c.tag == "B" && !LIST_KINDS.contains(&c.kind)));
            let at = first.and_then(|c| c.numbers).map(|(s, _)| s);
            assert_eq!(at, unit_start(tree), "{html}");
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
    fn markers_that_do_not_pair_are_an_error() {
        let positions = acdc_parser::SourcePositions::new("x");
        let places = Places { source: "x", positions: &positions };
        assert!(split_units("<!--B Paragraph 0 3--><p>x</p>", &mut serde_json::json!({ "blocks": [] }), &places).is_err());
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
                    own.remove("blocks");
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
        let file = std::env::temp_dir().join(format!("compose-annotations-{}", std::process::id())).join("main.adoc");
        let file = file.to_str().ok_or("temp path")?.to_string();
        let mut docs = corpus();
        docs.push(ANNOTATED.to_string());
        let mut seen = std::collections::BTreeSet::new();
        let mut checked = 0;
        for (n, text) in docs.iter().enumerate() {
            let input = ComposeInput { source: text, file: Some(&file), doc_key: &format!("annotations-{n}"), base_tick: None, tick: 1 };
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
            "calloutGuard", "media", "marker", "attributeReference", "unreadInclude", "autoText", "targetLocation",
            "offset", "attributes", "includeDirectives", "doctitle", "description",
        ];
        let missing: Vec<_> = annotations.iter().filter(|k| !seen.contains(**k)).collect();
        assert!(missing.is_empty(), "fixture control: no document carries {missing:?}");
        Ok(())
    }

    #[test]
    fn lint_equals_separate_lint() -> TestResult {
        let mut differences = Vec::new();
        let mut checked = 0;
        for (n, text) in corpus().iter().enumerate() {
            let Ok(composed) = run(text, &format!("lint-{n}"), None, 1) else { continue };
            let options = acdc_lint::LintOptions::new(Vec::new());
            let Ok(report) = acdc_lint::Lintable::lint(text.as_str(), &options) else { continue };
            checked += 1;
            let separate: Vec<LintJson> = report.diagnostics().iter().map(crate::lint_diag_to_json).collect();
            if separate.len() != composed.lint.len() {
                differences.push(format!("doc {n}: {} separate, {} composed", separate.len(), composed.lint.len()));
            }
            for d in separate.iter().filter(|d| !composed.lint.contains(d)) {
                differences.push(format!("doc {n}: only separate: {} {}", d.lint, d.message));
            }
            for d in composed.lint.iter().filter(|d| !separate.contains(d)) {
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
        let composed = compose(
            &ComposeInput { source: main, file: file.to_str(), doc_key: "lint-include", base_tick: None, tick: 1 },
            builder(),
        )?;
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
        let mut got = composed.lint.clone();
        let order = |d: &LintJson| (d.line, d.column, d.lint.clone(), d.message.clone());
        got.sort_by_key(order);
        expected.sort_by_key(order);
        assert_eq!(got, expected);
        Ok(())
    }
}
