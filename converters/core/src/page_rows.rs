//! The page's block table of an AsciiDoc document (Glyph DECISIONS 445): one row per block of
//! the parse the page draws, lines of the file itself, 1-based and inclusive. Kinds are Glyph's
//! `source_blocks::BlockKind`, as serialized.

use crate::InlineTextTransform;
use acdc_parser::ast::{BlockKind, BlockRef, ContentRef, ElementIdRef, IdOrigin, InlineKind, ListItemRef, LocationRef, ReferencesRef, TableRowRef};
use acdc_parser::{ColumnStyle, WarningKind};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PageRow {
    pub start: u32,
    pub end: u32,
    pub kind: &'static str,
    /// A delimited block never closed: it runs to the end of the file, or of the block holding it.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub heading: Option<PageHeading>,
    /// The ids asciidoctor catalogs on the row's lines (`catalog[:refs]`): the one its attribute
    /// lines give the element (a section's and the document title's on their heading row),
    /// then the inline anchors of a paragraph's text in document order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub block_ids: Vec<String>,
    /// A table row's place, to the character: the page draws the row there.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place: Option<PagePlace>,
    /// A table row's table: the line its table starts on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub table: Option<u32>,
    #[serde(skip)]
    span: Option<RowSpan>,
}

/// A table row's bytes while the rows are collected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RowSpan {
    /// Its first cell's opener.
    start: usize,
    /// Its cells' content ends here: past the byte at `end` when `inclusive`, else at `end`
    /// (an empty cell's content stands just past its separator).
    end: usize,
    inclusive: bool,
    /// Where the next row of its table starts.
    next: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PageHeading {
    pub level: u8,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

/// From `start` to `end` (exclusive), as the page counts them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PagePlace {
    pub start: PagePoint,
    pub end: PagePoint,
}

/// A point of the file: its line (1-based), its column in characters (1-based) and its offset
/// in UTF-16 code units, the units of a JavaScript string.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PagePoint {
    pub line: u32,
    pub column: u32,
    pub offset: u32,
}

impl PageRow {
    fn new(start: u32, end: u32, kind: &'static str) -> Self {
        Self { start, end, kind, open: false, heading: None, block_ids: Vec::new(), place: None, table: None, span: None }
    }

    /// The row as it stands `lines` lines and `offset` UTF-16 units later, its columns unchanged;
    /// `None` when it would stand before the file.
    #[must_use]
    pub fn shifted(&self, lines: i64, offset: i64) -> Option<Self> {
        let by = |n: u32, d: i64| u32::try_from(i64::from(n) + d).ok();
        let point = |p: PagePoint| Some(PagePoint { line: by(p.line, lines)?, column: p.column, offset: by(p.offset, offset)? });
        let place = match &self.place {
            Some(place) => Some(PagePlace { start: point(place.start)?, end: point(place.end)? }),
            None => None,
        };
        let table = match self.table {
            Some(line) => Some(by(line, lines)?),
            None => None,
        };
        Some(Self { start: by(self.start, lines)?, end: by(self.end, lines)?, place, table, ..self.clone() })
    }
}

/// Every kind a row carries.
pub const KINDS: &[&str] = &["code", "comment", "container", "frontMatter", "heading", "html", "inactive", "line", "list", "listItem", "math", "other", "paragraph", "quote", "section", "table", "tableRow"];

/// The kinds a delimited block's row carries.
const DELIMITED: &[&str] = &["code", "comment", "container", "html", "math", "quote", "table"];

/// Deep enough for any authored nesting; a pathological document stops here.
const MAX_DEPTH: usize = 32;

/// The last line of the front matter block the parse skipped (`skip-front-matter`): its `---`
/// fences on line 1 and on the line after the YAML acdc kept as `front-matter`.
fn front_matter_end(doc: acdc_parser::ast::DocumentRef<'_>, source: &str) -> Option<u32> {
    let mut yaml = String::new();
    let _ = doc.attributes().get("front-matter")?.write_text(&mut yaml);
    let end = if yaml.is_empty() { 2 } else { yaml.split('\n').count() + 2 };
    let mut lines = source.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
    let fence = |l: Option<&str>| l == Some("---");
    (fence(lines.next()) && fence(lines.nth(end - 2))).then(|| u32::try_from(end).ok()).flatten()
}

/// The rows of `parsed`, a parse of the file whose text is `source`: its blocks, each
/// conditional's directive lines, every line of a conditional that does not hold (each a
/// block of its own, DECISIONS 493) and each include's directive line. Blocks an include
/// brought in stand on no line of this file.
pub fn page_rows(parsed: &acdc_parser::ParseResult, source: &str, file: Option<&str>) -> Vec<PageRow> {
    let mut out = Vec::new();
    let doc = parsed.document();
    if let Some(end) = front_matter_end(doc, source) {
        out.push(PageRow::new(1, end, "frontMatter"));
    }
    let refs = doc.references();
    if let Some(header) = doc.header() {
        push(&mut out, header.location(), "line");
        if let Some(title) = doc.title().filter(|t| !t.is_empty()) {
            let line = title_line(line_here(header.location().start()), Some(title));
            // asciidoctor gives the document title no id; only one written on the header.
            let id = header.id().filter(|id| id.origin() == IdOrigin::Explicit).map(|id| id.as_str().to_owned());
            let block_ids = written_id(header.id()).into_iter().collect();
            let end = header.heading_location().map_or(line, |at| line_here(at.end()).max(line));
            out.push(PageRow { heading: Some(PageHeading { level: 0, text: text_of(title, refs), id }), block_ids, ..PageRow::new(line, end, "heading") });
        }
    } else if let Some(at) = doc.header_location() {
        // A header with no title: its entries are one line row, as a titled header's are.
        push(&mut out, at, "line");
    }
    let positions = acdc_parser::SourcePositions::new(source);
    let includes = Includes { source, positions: &positions };
    collect(doc.blocks(), &mut out, 0, refs, &includes, true);
    place_rows(&mut out, &includes);
    // acdc warns at the opening delimiter of each block left unclosed; that block is the
    // innermost delimited row holding the delimiter's line (its ancestors start before it).
    for warning in parsed.warnings() {
        let (WarningKind::UnterminatedTable { .. } | WarningKind::UnterminatedDelimitedBlock { .. }) = warning.kind else { continue };
        let Some(at) = warning.location.as_ref().filter(|l| l.location.start.include_line.is_none()) else { continue };
        let line = at.location.start.line;
        let delimited = |r: &&mut PageRow| DELIMITED.contains(&r.kind) && r.start <= line && line <= r.end;
        if let Some(row) = out.iter_mut().filter(delimited).max_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end))) {
            row.open = true;
        }
    }
    for directive in parsed.include_directives() {
        let line = u32::try_from(directive.line).unwrap_or(u32::MAX);
        out.push(PageRow::new(line, line, "other"));
    }
    let last = u32::try_from(source.lines().count()).unwrap_or(u32::MAX);
    let mut inactive: Vec<(u32, u32)> = Vec::new();
    let own = |at: Option<&std::path::Path>| at.is_none() || at == file.map(std::path::Path::new);
    for c in parsed.conditionals().filter(|c| own(c.source_file())) {
        let start = u32::try_from(c.start_line()).unwrap_or(u32::MAX);
        if c.is_inline() {
            if !c.is_active() {
                inactive.push((start, start));
            }
            continue;
        }
        out.push(PageRow::new(start, start, "line"));
        let end = c.end_line().map(|e| u32::try_from(e).unwrap_or(u32::MAX));
        if let Some(end) = end {
            out.push(PageRow::new(end, end, "line"));
        }
        if !c.is_active() {
            inactive.push((start + 1, end.map_or(last, |e| e - 1)));
        }
    }
    let within = |line: u32| inactive.iter().any(|&(from, to)| from <= line && line <= to);
    out.retain(|r| !within(r.start));
    for line in (1..=last).filter(|&line| within(line)) {
        out.push(PageRow::new(line, line, "inactive"));
    }
    order(&mut out);
    out
}

fn place_rows(rows: &mut [PageRow], includes: &Includes<'_>) {
    for row in rows {
        if let Some(span) = row.span.take() {
            row.place = Some(place_of(span, includes));
        }
    }
}

fn order(out: &mut Vec<PageRow>) {
    out.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)).then(a.kind.cmp(b.kind)));
    // Two rows of one table on one line are not nested: they stand in the order they are written,
    // in the slots the rows of that table took.
    for line in out.chunk_by_mut(|a, b| a.start == b.start) {
        let mut tables: Vec<u32> = line.iter().filter(|r| r.place.is_some()).filter_map(|r| r.table).collect();
        tables.sort_unstable();
        tables.dedup();
        for table in tables {
            let ours = |r: &PageRow| r.table == Some(table) && r.place.is_some();
            let mut rows: Vec<PageRow> = line.iter().filter(|r| ours(r)).cloned().collect();
            rows.sort_by_key(|r| r.place.as_ref().map(|p| p.start.offset));
            for (slot, row) in line.iter_mut().filter(|r| ours(r)).zip(rows) {
                *slot = row;
            }
        }
    }
    // Table rows one include brought in stand on one line and are still one each.
    out.dedup_by(|a, b| a.place.is_none() && a == b);
}

/// The lines an edit touched: the first, and the last in the text before it and after it.
#[derive(Debug, Clone, Copy)]
pub struct LinesEdited {
    pub first: u32,
    pub old_last: u32,
    pub new_last: u32,
}

/// The table `page_rows` gives for `parsed`, made from `base`, the table of the text before the
/// edit: its rows above the blocks the edit touches kept, its rows below them moved, those blocks'
/// rows and the rows of the sections holding them made again, and how many rows were made.
/// `None` when the edit reaches what rows outside those blocks read: the header, a directive, an
/// include, a delimited block left open, or a block that ran past them before the edit.
#[must_use]
pub fn page_rows_near(parsed: &acdc_parser::ParseResult, source: &str, positions: &acdc_parser::SourcePositions<'_>, base: &[PageRow], edit: LinesEdited, shift_offset: i64) -> Option<(Vec<PageRow>, usize)> {
    let doc = parsed.document();
    let open = parsed.warnings().iter().any(|w| matches!(w.kind, WarningKind::UnterminatedTable { .. } | WarningKind::UnterminatedDelimitedBlock { .. }));
    if open || !parsed.include_directives().is_empty() || parsed.conditionals().next().is_some() {
        return None;
    }
    let header_end = doc.header().map_or(0, |header| header.location().end().line().max(header.heading_location().map_or(0, |at| at.end().line())));
    let span = |b: &BlockRef<'_>| (b.location().start().line(), b.location().end().line());
    let (mut from, mut to) = (edit.first, edit.new_last);
    let mut sections = Vec::new();
    let mut level: Vec<BlockRef<'_>> = doc.blocks().collect();
    let touched = loop {
        let touched: Vec<BlockRef<'_>> = level.iter().filter(|b| b.location().start().include_chain().is_none() && span(b).0 <= to && span(b).1 >= from).cloned().collect();
        let [only] = touched.as_slice() else { break touched };
        let BlockKind::Section(section) = only.kind() else { break touched };
        if from <= section.heading_location().end().line() {
            break touched;
        }
        sections.push(only.clone());
        level = section.blocks().collect();
    };
    // A touched block's lines may hold a sibling's (an attribute entry inside a block's leading
    // lines): every block of the level the widened lines meet is made again.
    let mut touched = touched;
    loop {
        for b in &touched {
            (from, to) = (from.min(span(b).0), to.max(span(b).1));
        }
        let met: Vec<BlockRef<'_>> = level.iter().filter(|b| b.location().start().include_chain().is_none() && span(b).0 <= to && span(b).1 >= from).cloned().collect();
        if met.len() == touched.len() {
            break;
        }
        touched = met;
    }
    if from <= header_end {
        return None;
    }
    let shift = i64::from(edit.new_last) - i64::from(edit.old_last);
    let old_to = u32::try_from(i64::from(to) - shift).ok()?;
    let held_starts: Vec<u32> = sections.iter().map(|s| s.location().start().line()).collect();
    let holding = |r: &PageRow| r.kind == "section" && held_starts.contains(&r.start);
    let mut made = Vec::new();
    for section in &sections {
        push(&mut made, section.location(), "section");
    }
    let includes = Includes { source, positions };
    collect(touched.into_iter(), &mut made, sections.len(), doc.references(), &includes, true);
    place_rows(&mut made, &includes);
    let (mut out, mut after) = (Vec::with_capacity(base.len() + made.len()), Vec::new());
    for row in base {
        if row.end < from || holding(row) {
            if !holding(row) {
                out.push(row.clone());
            }
        } else if row.start > old_to {
            after.push(row.shifted(shift, shift_offset)?);
        } else if row.start < from || row.end > old_to {
            return None;
        }
    }
    let count = made.len();
    let held = made.drain(..sections.len()).collect::<Vec<_>>();
    order(&mut made);
    for row in held {
        let at = out.partition_point(|r| (r.start, std::cmp::Reverse(r.end), r.kind) < (row.start, std::cmp::Reverse(row.end), row.kind));
        out.insert(at, row);
    }
    out.extend(made);
    out.extend(after);
    Some((out, count))
}

/// A heading's row: the line its title is written on, after any attribute lines above it.
fn title_line(start: u32, title: Option<ContentRef<'_>>) -> u32 {
    title.and_then(|t| t.inlines().next()).map_or(start, |first| line_here(first.location().start()).max(start))
}

/// The line of this file a place stands on: for what an include brought in, its directive's.
fn line_here(at: acdc_parser::ast::PositionRef<'_>) -> u32 {
    at.include_line().unwrap_or_else(|| at.line())
}

fn push<'o>(out: &'o mut Vec<PageRow>, loc: LocationRef<'_>, kind: &'static str) -> &'o mut PageRow {
    let start = line_here(loc.start());
    out.push(PageRow::new(start, line_here(loc.end()).max(start), kind));
    let at = out.len() - 1;
    &mut out[at]
}

/// A list item's row; none for one an include brought in, as for a block.
fn push_item(out: &mut Vec<PageRow>, loc: LocationRef<'_>) {
    if loc.start().include_chain().is_none() {
        push(out, loc, "listItem");
    }
}

/// A title's text as the converter draws it where no markup can stand (a table of contents).
fn text_of(title: ContentRef<'_>, refs: ReferencesRef<'_>) -> String {
    InlineTextTransform::default().references(refs).content_to_string(title)
}

/// The block table's kind of a block: the one table, which Glyph's block markers carry too
/// (DECISIONS 597).
#[must_use]
pub fn kind_of(kind: &BlockKind<'_>) -> &'static str {
    match kind {
        BlockKind::Paragraph(p) => match p.style() {
            Some("literal" | "listing" | "source") => "code",
            Some("pass") => "html",
            Some("stem" | "latexmath" | "asciimath") => "math",
            Some("comment") => "comment",
            _ => "paragraph",
        },
        BlockKind::Comment(_) | BlockKind::DelimitedComment(_) => "comment",
        BlockKind::Section(_) => "section",
        BlockKind::Example(_) | BlockKind::Open(_) | BlockKind::Sidebar(_) | BlockKind::Admonition(_) => "container",
        BlockKind::DiscreteHeading(_) => "heading",
        BlockKind::Table(_) => "table",
        BlockKind::Listing(_) | BlockKind::Literal(_) => "code",
        BlockKind::Stem(_) => "math",
        BlockKind::Quote(_) | BlockKind::Verse(_) => "quote",
        BlockKind::Passthrough(_) => "html",
        BlockKind::UnorderedList(_) | BlockKind::OrderedList(_) | BlockKind::CalloutList(_) | BlockKind::DescriptionList(_) => "list",
        BlockKind::ThematicBreak(_) | BlockKind::PageBreak(_) | BlockKind::DocumentAttribute(_) => "line",
        _ => "other",
    }
}

/// The id an element's attribute lines give it (`BlockMetadata::id_anchor`, the one written
/// last); none for an id the parser generated.
fn written_id(id: Option<ElementIdRef<'_>>) -> Option<String> {
    id.filter(|id| id.location().is_some()).map(|id| id.as_str().to_owned())
}

/// The inline anchors of `content` in document order, inside formatting too.
fn inline_anchors(content: ContentRef<'_>, out: &mut Vec<String>) {
    for n in content.inlines() {
        let inner = match n.kind() {
            InlineKind::Anchor(a) => {
                out.push(a.id().to_owned());
                continue;
            }
            InlineKind::Bold(x) => x.content(),
            InlineKind::Italic(x) => x.content(),
            InlineKind::Monospace(x) => x.content(),
            InlineKind::Highlight(x) => x.content(),
            InlineKind::Subscript(x) => x.content(),
            InlineKind::Superscript(x) => x.content(),
            InlineKind::DoubleQuotedSpan(x) => x.content(),
            InlineKind::SingleQuotedSpan(x) => x.content(),
            _ => continue,
        };
        inline_anchors(inner, out);
    }
}

/// `inline`: whether a paragraph here catalogs its inline anchors, as asciidoctor's does when
/// it parses a block as a paragraph (`parser.rb:812`); a plain table cell's text is no such
/// block, an AsciiDoc cell's is a document of its own.
fn collect<'d>(blocks: impl Iterator<Item = BlockRef<'d>>, out: &mut Vec<PageRow>, depth: usize, refs: ReferencesRef<'d>, includes: &Includes<'_>, inline: bool) {
    for b in blocks {
        // A block an include brought in stands on no line of this file; a section it opens
        // still holds the file's own blocks after the include.
        let own = b.location().start().include_chain().is_none();
        let kind = b.kind();
        if own {
            let row = push(out, b.location(), kind_of(&kind));
            match kind {
                BlockKind::Section(_) => {}
                BlockKind::DiscreteHeading(d) => {
                    row.heading = Some(PageHeading {
                        level: d.level(),
                        text: b.title().map(|t| text_of(t, refs)).unwrap_or_default(),
                        id: d.resolve_id().map(|id| id.into_owned()),
                    });
                    row.block_ids = written_id(b.id()).into_iter().collect();
                    let line = title_line(row.start, b.title());
                    (row.start, row.end) = (line, row.end.max(line));
                }
                _ => {
                    row.block_ids = written_id(b.id()).into_iter().collect();
                    // Only a paragraph with no style line catalogs its inline anchors (a styled one,
                    // `[verse]` or `[NOTE]`, is built by another branch of asciidoctor's parser).
                    if let BlockKind::Paragraph(p) = kind
                        && inline
                        && p.style().is_none()
                    {
                        inline_anchors(p.content(), &mut row.block_ids);
                    }
                }
            }
        }
        if depth >= MAX_DEPTH {
            continue;
        }
        let depth = depth + 1;
        match kind {
            BlockKind::Section(s) => {
                if own {
                    let line = title_line(s.location().start().line(), s.title());
                    let heading = PageHeading {
                        level: s.level(),
                        text: s.title().map(|t| text_of(t, refs)).unwrap_or_default(),
                        id: s.id().map(|id| id.as_str().to_owned()),
                    };
                    let block_ids = written_id(b.id()).into_iter().collect();
                    let end = line_here(s.heading_location().end()).max(line);
                    out.push(PageRow { heading: Some(heading), block_ids, ..PageRow::new(line, end, "heading") });
                }
                collect(s.blocks(), out, depth, refs, includes, inline);
            }
            // `[NOTE]` over a paragraph is a styled paragraph; `NOTE: text` is a paragraph.
            BlockKind::Admonition(d) => {
                let styled = d.simple_paragraph().is_some() && d.style().is_some();
                collect(d.blocks(), out, depth, refs, includes, inline && !styled);
            }
            BlockKind::Example(d) => collect(d.blocks(), out, depth, refs, includes, inline),
            BlockKind::Open(d) => collect(d.blocks(), out, depth, refs, includes, inline),
            BlockKind::Sidebar(d) => collect(d.blocks(), out, depth, refs, includes, inline),
            BlockKind::Quote(d) => collect(d.blocks(), out, depth, refs, includes, inline),
            BlockKind::Table(t) => {
                let mut previous: Option<usize> = None;
                for row in t.header().into_iter().chain(t.rows()).chain(t.footer()) {
                    if let Some((start, end, span)) = row_span(row, includes).filter(|_| own) {
                        // A row stops where the next row of its table starts (`|a |b` in a
                        // one-column table writes two rows on one line).
                        if let Some(before) = previous.and_then(|at| out[at].span.as_mut()) {
                            before.next = Some(span.start);
                        }
                        previous = Some(out.len());
                        out.push(PageRow { span: Some(span), table: Some(b.location().start().line()), ..PageRow::new(start, end, "tableRow") });
                    }
                    for cell in row.cells() {
                        collect(cell.blocks(), out, depth, refs, includes, cell.style() == Some(ColumnStyle::AsciiDoc));
                    }
                }
            }
            BlockKind::UnorderedList(l) => items(l.items(), out, depth, refs, includes, inline),
            BlockKind::OrderedList(l) => items(l.items(), out, depth, refs, includes, inline),
            BlockKind::CalloutList(l) => {
                for item in l.items() {
                    push_item(out, item.location());
                    collect(item.blocks(), out, depth, refs, includes, inline);
                }
            }
            BlockKind::DescriptionList(l) => {
                for item in l.items() {
                    push_item(out, item.location());
                    if let Some(definition) = item.definition() {
                        collect(definition.blocks(), out, depth, refs, includes, inline);
                    }
                }
            }
            _ => {}
        }
    }
}

/// A table row's lines and bytes: from its first cell's opener to the end of the last cell
/// content written (an empty cell's content stands just past its separator). None for a row
/// with no cell, which the table does not draw.
fn row_span(row: TableRowRef<'_>, includes: &Includes<'_>) -> Option<(u32, u32, RowSpan)> {
    let mut found: Option<(u32, u32, RowSpan)> = None;
    for cell in row.cells() {
        let (content, spec) = (cell.location(), cell.spec_location());
        // Content an include brought in stands on its `include::` line, the whole line.
        let start_of = |p: acdc_parser::ast::PositionRef<'_>| match p.include_line() {
            Some(line) => (line, includes.line_span(line as usize).0),
            None => (p.line(), includes.byte_at(p.line(), p.column())),
        };
        let opener = start_of(spec.start());
        let first = start_of(content.start());
        let (last_line, end, inclusive) = match content.end().include_line() {
            line if line == content.start().include_line() && content.absolute_end() < content.absolute_start() => (first.0, first.1, false),
            Some(line) => (line, includes.line_span(line as usize).1, false),
            None => (content.end().line(), includes.byte_at(content.end().line(), content.end().column()), true),
        };
        let (first_line, start) = if opener.1 <= first.1 { opener } else { first };
        found = Some(match found {
            None => (first_line, last_line, RowSpan { start, end, inclusive, next: None }),
            Some((s, e, span)) => {
                let later = (end, inclusive) > (span.end, span.inclusive);
                let span = RowSpan { start: span.start.min(start), end: if later { end } else { span.end }, inclusive: if later { inclusive } else { span.inclusive }, next: None };
                (s.min(first_line), e.max(last_line), span)
            }
        });
    }
    found
}

/// The file's lines, for the places of what is written in it and what its includes brought in.
struct Includes<'a> {
    source: &'a str,
    positions: &'a acdc_parser::SourcePositions<'a>,
}

impl Includes<'_> {
    fn line_start(&self, line: usize) -> usize {
        self.positions.line_start(line).unwrap_or(self.source.len())
    }

    /// The byte of a line and column (characters, 1-based). A place's line and column are where
    /// it is written; its absolute offset counts the text as the parser read it
    /// (`SourcePositions::input_byte`).
    fn byte_at(&self, line: u32, column: u32) -> usize {
        let from = self.line_start(line as usize);
        from + self.source[from..].chars().take(column as usize - 1).map(char::len_utf8).sum::<usize>()
    }

    /// A line's bytes, its end before its line feed.
    fn line_span(&self, line: usize) -> (usize, usize) {
        let from = self.line_start(line);
        (from, self.source[from..].find('\n').map_or(self.source.len(), |at| from + at))
    }
}

/// A table row's place: from its first cell's opener to the end of its last line, or to where
/// the next row of its table starts when that is sooner. Rows one include brought in start at
/// one place, and each takes the whole directive line.
fn place_of(span: RowSpan, includes: &Includes<'_>) -> PagePlace {
    let source = includes.source;
    let content_end = if span.inclusive { source[span.end..].chars().next().map_or(span.end, |c| span.end + c.len_utf8()) } else { span.end };
    let line_end = source[content_end..].find('\n').map_or(source.len(), |at| content_end + at);
    let end = span.next.filter(|next| *next > span.start).map_or(line_end,|next| line_end.min(next));
    PagePlace { start: point_at(span.start, includes), end: point_at(end, includes) }
}

fn point_at(byte: usize, includes: &Includes<'_>) -> PagePoint {
    let (source, positions) = (includes.source, includes.positions);
    let line = positions.line_of(byte);
    let from = includes.line_start(line);
    PagePoint {
        line: u32::try_from(line).unwrap_or(u32::MAX),
        column: u32::try_from(source[from..byte].chars().count() + 1).unwrap_or(u32::MAX),
        offset: u32::try_from(positions.utf16_at(byte)).unwrap_or(u32::MAX),
    }
}

fn items<'d>(items: impl Iterator<Item = ListItemRef<'d>>, out: &mut Vec<PageRow>, depth: usize, refs: ReferencesRef<'d>, includes: &Includes<'_>, inline: bool) {
    for item in items {
        push_item(out, item.location());
        collect(item.blocks(), out, depth, refs, includes, inline);
    }
}

#[cfg(test)]
mod tests {
    use acdc_parser::{IncludeLoader, Options, SafeMode};

    use super::*;

    fn rows_of(source: &str, file: Option<&str>) -> Vec<(u32, u32, &'static str)> {
        let options = Options::builder().with_safe_mode(SafeMode::Unsafe).with_include_loader(IncludeLoader::System).build();
        let options = options.unwrap_or_else(|e| panic!("options: {e}"));
        let parsed = match file {
            Some(file) => acdc_parser::parse_file_text(source, file, &options),
            None => acdc_parser::parse(source, &options),
        };
        let parsed = parsed.unwrap_or_else(|e| panic!("parse {source:?}: {e}"));
        page_rows(&parsed, source, file).into_iter().map(|r| (r.start, r.end, r.kind)).collect()
    }

    #[test]
    fn every_line_of_the_file_is_named_by_the_block_the_page_draws_it_in() {
        let cases: &[(&str, &str, &[(u32, u32, &str)])] = &[
            ("a line comment", "a\n\n// note\n\nb\n", &[(1, 1, "paragraph"), (3, 3, "comment"), (5, 5, "paragraph")]),
            // A header with no title (B116) is one line row, as a titled header is. Asciidoctor
            // reads comments after its blank lines as the header's (acdc fixture
            // header_boundary_untitled_comment), so they are inside that row.
            ("a header of one entry, no title", ":attr: v\n\nomega\n", &[(1, 1, "line"), (3, 3, "paragraph")]),
            ("a comment after a header with no title is the header's", ":attr: v\n\n// x\n\nomega\n", &[(1, 3, "line"), (5, 5, "paragraph")]),
            ("a comment block after a header with no title is the header's", ":attr: v\n\n////\nx\n////\n\nomega\n", &[(1, 5, "line"), (7, 7, "paragraph")]),
            ("a comment after two entries, no title, at the end", ":a: 1\n:b: 2\n\n// x\n", &[(1, 4, "line")]),
            ("a comment between two entries of a header with no title is the header's", ":a: 1\n// x\n:b: 2\n\nomega\n", &[(1, 3, "line"), (5, 5, "paragraph")]),            ("a comment block", "a\n\n////\nx\n\ny\n////\n\nb\n", &[(1, 1, "paragraph"), (3, 7, "comment"), (9, 9, "paragraph")]),
            (
                "a conditional that does not hold: its lines, blank ones too, each a block",
                "a\n\nifdef::nope[]\nhidden\n\nmore\nendif::[]\n\nb\n",
                &[(1, 1, "paragraph"), (3, 3, "line"), (4, 4, "inactive"), (5, 5, "inactive"), (6, 6, "inactive"), (7, 7, "line"), (9, 9, "paragraph")],
            ),
            (
                "a conditional that holds: its text on its own lines",
                "a\n\nifndef::nope[]\nshown\nendif::[]\n\nb\n",
                &[(1, 1, "paragraph"), (3, 3, "line"), (4, 4, "paragraph"), (5, 5, "line"), (7, 7, "paragraph")],
            ),
            ("a one-line conditional that does not hold", "a\n\nifdef::nope[hidden text]\n\nb\n", &[(1, 1, "paragraph"), (3, 3, "inactive"), (5, 5, "paragraph")]),
            (
                "a conditional inside one that does not hold",
                "ifdef::nope[]\nifdef::other[]\nx\nendif::[]\nendif::[]\n\n----\ncode\n----\n",
                &[(1, 1, "line"), (2, 2, "inactive"), (3, 3, "inactive"), (4, 4, "inactive"), (5, 5, "line"), (7, 9, "code")],
            ),
            ("a listing", "----\nx\n\ny\n----\n", &[(1, 5, "code")]),
            ("a source block with its title", ".T\n[source,ruby]\n----\nx\n----\n", &[(1, 5, "code")]),
            ("a literal", "....\nx\n....\n", &[(1, 3, "code")]),
            ("a literal paragraph", " x\n\n y\n", &[(1, 1, "code"), (3, 3, "code")]),
            ("a passthrough", "++++\n<b>x</b>\n++++\n", &[(1, 3, "html")]),
            ("a stem block", "[stem]\n++++\nx^2\n++++\n", &[(1, 4, "math")]),
            ("a quote", "____\nq\n____\n", &[(1, 3, "quote"), (2, 2, "paragraph")]),
            ("a verse", "[verse]\n____\nv\n\nw\n____\n", &[(1, 6, "quote")]),
            ("a sidebar", "****\ns\n****\n", &[(1, 3, "container"), (2, 2, "paragraph")]),
            ("an example", "====\ne\n====\n", &[(1, 3, "container"), (2, 2, "paragraph")]),
            ("an open block", "--\no\n--\n", &[(1, 3, "container"), (2, 2, "paragraph")]),
            ("an admonition", "[NOTE]\n====\nn\n====\n", &[(1, 4, "container"), (3, 3, "paragraph")]),
            ("a heading row is its title's line: document", "[[h1]]\n[[h2]]\n= Title\n\ntext\n", &[(1, 3, "line"), (3, 3, "heading"), (5, 5, "paragraph")]),
            ("a heading row is its title's line: section", "[[s1]]\n[[s2]]\n== S\n\npara\n", &[(1, 5, "section"), (3, 3, "heading"), (5, 5, "paragraph")]),
            ("a heading row is its title's line: discrete", "[[d1]]\n[discrete]\n== D\n\npara\n", &[(3, 3, "heading"), (5, 5, "paragraph")]),
            // asciidoctor reads a two-line title as one title: its underline is the heading's.
            ("a two-line heading row holds its underline: document", "Title\n=====\n\ntext\n", &[(1, 2, "heading"), (1, 2, "line"), (4, 4, "paragraph")]),
            ("a two-line heading row holds its underline: document after an attribute entry", ":a: b\nTitle\n=====\nAuthor Name\n\nbody\n", &[(1, 4, "line"), (2, 3, "heading"), (6, 6, "paragraph")]),
            ("a two-line heading row holds its underline: section", "= Doc\n\n[#sec]\nSection\n-------\nBody\n", &[(1, 1, "heading"), (1, 1, "line"), (3, 6, "section"), (4, 5, "heading"), (6, 6, "paragraph")]),
            ("a two-line heading row holds its underline: section opening with markup", "= Doc\n\n*Bold* title\n------------\nBody\n", &[(1, 1, "heading"), (1, 1, "line"), (3, 5, "section"), (3, 4, "heading"), (5, 5, "paragraph")]),
            ("a two-line heading row holds its underline: discrete", "= Doc\n\n[discrete]\nFloat\n-----\n\nbody\n", &[(1, 1, "heading"), (1, 1, "line"), (4, 5, "heading"), (7, 7, "paragraph")]),
            // DECISIONS 581: a section is not a container; each item of a list is a row of its own,
            // over its item's lines and the blocks a continuation attaches; each table row is a row.
            ("a section", "== S\n\npara\n", &[(1, 3, "section"), (1, 1, "heading"), (3, 3, "paragraph")]),
            ("a section's container blocks stay containers", "== S\n\n====\nx\n====\n", &[(1, 5, "section"), (1, 1, "heading"), (3, 5, "container"), (4, 4, "paragraph")]),
            ("list items", "* a\n* b\n", &[(1, 2, "list"), (1, 1, "listItem"), (2, 2, "listItem")]),
            ("a loose list: the blank line between items is the list's", "* a\n\n* b\n", &[(1, 3, "list"), (1, 1, "listItem"), (3, 3, "listItem")]),
            ("a nested list of another kind", ". a\n** b\n", &[(1, 2, "list"), (1, 2, "listItem"), (2, 2, "list"), (2, 2, "listItem")]),
            ("an item's continuation is the item's", "* a\n+\n----\ncode\n----\n* b\n", &[(1, 6, "list"), (1, 5, "listItem"), (3, 5, "code"), (6, 6, "listItem")]),
            ("description list items", "t:: d\nu:: e\n", &[(1, 2, "list"), (1, 1, "listItem"), (2, 2, "listItem")]),
            ("callout list items", "----\na <1>\nb <2>\n----\n<1> x\n<2> y\n", &[(1, 4, "code"), (5, 6, "list"), (5, 5, "listItem"), (6, 6, "listItem")]),
            ("table rows", "|===\n|a |b\n\n|c |d\n|===\n", &[(1, 5, "table"), (2, 2, "paragraph"), (2, 2, "tableRow"), (4, 4, "paragraph"), (4, 4, "tableRow")]),
            ("table rows: header, body and footer", "[%header%footer]\n|===\n|h\n\n|b\n\n|f\n|===\n", &[(1, 8, "table"), (3, 3, "paragraph"), (3, 3, "tableRow"), (5, 5, "paragraph"), (5, 5, "tableRow"), (7, 7, "paragraph"), (7, 7, "tableRow")]),
            ("table rows: a cell over two lines", "|===\n|a\nmore |b\n|===\n", &[(1, 4, "table"), (2, 3, "paragraph"), (2, 3, "tableRow"), (3, 3, "paragraph")]),
            ("table rows: a row of empty cells", "|===\n|a |b\n\n| |\n|===\n", &[(1, 5, "table"), (2, 2, "paragraph"), (2, 2, "tableRow"), (4, 4, "tableRow")]),
            ("table rows: a first row of empty cells", "|===\n| |\n\n|a |b\n|===\n", &[(1, 5, "table"), (2, 2, "tableRow"), (4, 4, "paragraph"), (4, 4, "tableRow")]),
            // asciidoctor takes an underline one character shorter or longer than the title.
            ("a two-line heading row holds its underline: underline one shorter", "= Doc\n\nAbcd\n---\n\nx\n", &[(1, 1, "heading"), (1, 1, "line"), (3, 6, "section"), (3, 4, "heading"), (6, 6, "paragraph")]),
            ("a two-line heading row holds its underline: underline one longer", "= Doc\n\nAbcd\n-----\n\nx\n", &[(1, 1, "heading"), (1, 1, "line"), (3, 6, "section"), (3, 4, "heading"), (6, 6, "paragraph")]),
            ("a two-line heading row holds its underline: document, underline one longer", "Abcd\n=====\n\nx\n", &[(1, 2, "heading"), (1, 2, "line"), (4, 4, "paragraph")]),
            ("a two-line heading row holds its underline: no newline at the end", "= Doc\n\nAbcd\n----", &[(1, 1, "heading"), (1, 1, "line"), (3, 4, "heading"), (3, 4, "section")]),
            ("a two-line heading row holds its underline: discrete, no newline at the end", "= Doc\n\n[discrete]\nAbcd\n----", &[(1, 1, "heading"), (1, 1, "line"), (4, 5, "heading")]),
            ("a thematic break", "a\n\n'''\n\nb\n", &[(1, 1, "paragraph"), (3, 3, "line"), (5, 5, "paragraph")]),
            ("an attribute entry in the body", "a\n\n:pic: a.png\n\nb\n", &[(1, 1, "paragraph"), (3, 3, "line"), (5, 5, "paragraph")]),
        ];
        let mut failed = Vec::new();
        for (name, source, want) in cases {
            let got = rows_of(source, None);
            if got != *want {
                failed.push(format!("{name}: {source:?}\n  want {want:?}\n  got  {got:?}"));
            }
        }
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    }

    /// Every kind a row of the parser's fixture corpus carries is one of `KINDS`, and every one of
    /// `KINDS` is carried by some row: the list is exact.
    #[test]
    fn the_kinds_the_rows_carry_are_exactly_kinds() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../acdc-parser/fixtures/tests");
        let options = Options::builder().with_safe_mode(SafeMode::Unsafe).with_include_loader(IncludeLoader::System).build();
        let options = options.unwrap_or_else(|e| panic!("options: {e}"));
        let mut paths: Vec<_> = std::fs::read_dir(&dir)
            .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "adoc"))
            .collect();
        paths.sort();
        assert!(paths.len() > 100, "{} fixtures in {}", paths.len(), dir.display());
        let mut seen = std::collections::BTreeMap::<&str, String>::new();
        let mut parsed_files = 0;
        for path in &paths {
            let source = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let file = path.to_string_lossy().into_owned();
            let Ok(parsed) = acdc_parser::parse_file_text(&source, &file, &options) else { continue };
            parsed_files += 1;
            for row in page_rows(&parsed, &source, Some(&file)) {
                seen.entry(row.kind).or_insert_with(|| format!("{}:{}", path.display(), row.start));
            }
        }
        assert!(parsed_files > 100, "{parsed_files} of {} fixtures parsed", paths.len());
        // A front matter row stands only where the caller passes `skip-front-matter`.
        let skipping = Options::builder().with_safe_mode(SafeMode::Unsafe).with_attribute("skip-front-matter", true).build();
        let skipping = skipping.unwrap_or_else(|e| panic!("options: {e}"));
        let source = "---\nstatus: draft\n---\n= Doc\n\nBody.\n";
        let parsed = acdc_parser::parse(source, &skipping).unwrap_or_else(|e| panic!("front matter: {e}"));
        for row in page_rows(&parsed, source, None) {
            seen.entry(row.kind).or_insert_with(|| format!("front matter:{}", row.start));
        }
        let unlisted: Vec<_> = seen.iter().filter(|(k, _)| !KINDS.contains(k)).collect();
        let unseen: Vec<_> = KINDS.iter().filter(|k| !seen.contains_key(*k)).collect();
        assert!(unlisted.is_empty() && unseen.is_empty(), "not in KINDS (first row): {unlisted:?}\nin KINDS, on no row: {unseen:?}");
    }

    /// The ids the rows carry are the ids asciidoctor catalogs (`Asciidoctor.load(s).catalog[:refs]`,
    /// 2.0.26): an element's attribute lines give it the one written last, `[[x]]` or `[#x]`;
    /// an inline anchor counts in a paragraph's text only (asciidoctor `parser.rb:812`
    /// `catalog_inline_anchors`), never in a list item's text, a term, a title or a plain cell.
    #[test]
    fn the_ids_the_rows_carry_are_the_ids_asciidoctor_catalogs() {
        let cases: &[(&str, &[&str])] = &[
            ("= Doc\n\nSome [[inline]]words here.\n", &["inline"]),
            ("= Doc\n\nfirst line\nsecond [[deep]]line\n", &["deep"]),
            ("= Doc\n\n[[a1]]\n[[a2]]\ntext\n", &["a2"]),
            ("= Doc\n\n[#y1]\n[[y2]]\ntext\n", &["y2"]),
            ("= Doc\n\n[[y2]]\n[#y1]\ntext\n", &["y1"]),
            ("= Doc\n\n[#b1]\nSome [[b2]]words and [[b3]]more.\n", &["b1", "b2", "b3"]),
            ("= Doc\n\n[#sec]\n== Section\n\n[[c1]]\n[[c2]]\ntext\n", &["c2", "sec"]),
            ("= Doc\n\n[#s1]\n[[s2]]\n== Section\n\ntext\n", &["s2"]),
            ("[[h1]]\n[[h2]]\n= Title\n\ntext\n", &["h2"]),
            ("= Doc\n\n[[x1]]\n[[x2]]\n----\ncode\n----\n", &["x2"]),
            ("= Doc\n\n****\nin [[n1]]side\n****\n", &["n1"]),
            ("= Doc\n\nterm [[t1]]:: def\n", &[]),
            ("= Doc\n\nterm:: def [[dd1]]x\n", &[]),
            ("= Doc\n\n* item [[l1]]x\n", &[]),
            ("= Doc\n\n* item\n+\npara [[lp1]]x\n", &["lp1"]),
            ("= Doc\n\nNOTE: note [[ad1]]x\n", &["ad1"]),
            ("= Doc\n\n|===\n|cell [[k1]]x\n|===\n", &[]),
            ("= Doc\n\n[cols=\"1a\"]\n|===\n|cell [[k2]]x\n|===\n", &["k2"]),
            ("= Doc\n\n----\ncode [[co1]]x\n----\n", &[]),
            ("= Doc\n\n.Title [[ti1]]x\ntext\n", &[]),
            ("= Doc\n\n== Sec [[st1]]x\n\ntext\n", &["_sec_x"]),
            ("= Doc\n\n[#p1]\n[#p2]\npara\n", &["p2"]),
            ("[verse]\nv [[v1]]x\n", &[]),
            ("[quote]\nq [[q2]]x\n", &[]),
            ("[literal]\nl [[li1]]x\n", &[]),
            ("[sidebar]\nsb [[sb1]]x\n", &[]),
            ("[NOTE]\nan [[an1]]x\n", &[]),
            ("[[d1]]\n[[d2]]\n[discrete]\n== Free\n", &["d2"]),
        ];
        let options = Options::builder().with_safe_mode(SafeMode::Unsafe).build().unwrap_or_else(|e| panic!("{e}"));
        let mut failed = Vec::new();
        for (source, want) in cases {
            let parsed = acdc_parser::parse(source, &options).unwrap_or_else(|e| panic!("parse {source:?}: {e}"));
            let mut got: Vec<String> = page_rows(&parsed, source, None)
                .into_iter()
                .flat_map(|r| r.block_ids.into_iter().chain(r.heading.filter(|h| h.level > 0).and_then(|h| h.id)))
                .collect();
            got.sort();
            got.dedup();
            if got != *want {
                failed.push(format!("{source:?}\n  want {want:?}\n  got  {got:?}"));
            }
        }
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    }

    /// Each heading row's level, text and id, as asciidoctor gives them (`asciidoctor -s`
    /// 2.0.26: `_details`, `s2`, `_free`), and the id a row's attribute lines give it, the one
    /// written last (`Asciidoctor.load(s).catalog[:refs]`).
    #[test]
    fn a_heading_row_carries_its_heading_and_a_block_row_its_id() {
        let options = Options::builder().with_safe_mode(SafeMode::Unsafe).build().unwrap_or_else(|e| panic!("{e}"));
        let source = "= Doc *T*\n\n== Details\n\n[[a1]]\nPara one.\n\n[#b1]\n----\ncode\n----\n\n[#s2]\n== *Bold* and `code`\n\n[discrete]\n=== Free\n\n[[x1]]\n[[x2]]\nTwo anchors.\n\n[#y1]\n[[y2]]\nAn id and an anchor.\n";
        let parsed = acdc_parser::parse(source, &options).unwrap_or_else(|e| panic!("{e}"));
        let got: Vec<String> = page_rows(&parsed, source, None)
            .into_iter()
            .filter(|r| r.heading.is_some() || !r.block_ids.is_empty())
            .map(|r| serde_json::to_string(&r).unwrap_or_default())
            .collect();
        let want = [
            r#"{"start":1,"end":1,"kind":"heading","heading":{"level":0,"text":"Doc T"}}"#,
            r#"{"start":3,"end":3,"kind":"heading","heading":{"level":1,"text":"Details","id":"_details"}}"#,
            r#"{"start":5,"end":6,"kind":"paragraph","blockIds":["a1"]}"#,
            r#"{"start":8,"end":11,"kind":"code","blockIds":["b1"]}"#,
            r#"{"start":14,"end":14,"kind":"heading","heading":{"level":1,"text":"Bold and code","id":"s2"},"blockIds":["s2"]}"#,
            r#"{"start":17,"end":17,"kind":"heading","heading":{"level":2,"text":"Free","id":"_free"}}"#,
            r#"{"start":19,"end":21,"kind":"paragraph","blockIds":["x2"]}"#,
            r#"{"start":23,"end":25,"kind":"paragraph","blockIds":["y2"]}"#,
        ];
        assert_eq!(got, want);
    }

    /// A delimited block whose closing delimiter never comes runs to the end of the file, or of
    /// the block holding it, and is open (asciidoctor's "unterminated … block"); no other row is.
    #[test]
    fn a_block_left_unclosed_is_open() {
        let cases: &[(&str, &str, &[(u32, u32, &str)])] = &[
            ("a table whose closer carries text", "|===\n| a | b\n\n| 1 | 2\n|=== ext\n\nafter", &[(1, 7, "table")]),
            ("a closed table", "|===\n| a\n|===", &[]),
            ("a listing", "----\ncode", &[(1, 2, "code")]),
            ("a closed listing", "----\ncode\n----", &[]),
            ("a literal", "....\nx", &[(1, 2, "code")]),
            ("a passthrough", "++++\nx", &[(1, 2, "html")]),
            ("a stem block", "[stem]\n++++\nx", &[(1, 3, "math")]),
            ("an example", "====\nx", &[(1, 2, "container")]),
            ("an admonition block", "[NOTE]\n====\nx", &[(1, 3, "container")]),
            ("a sidebar", "****\nx", &[(1, 2, "container")]),
            ("a quote", "____\nx", &[(1, 2, "quote")]),
            ("an open block", "--\nx", &[(1, 2, "container")]),
            ("a comment block", "////\nx", &[(1, 2, "comment")]),
            ("a titled source block", ".T\n[source]\n----\nx", &[(1, 4, "code")]),
            // asciidoctor closes the example first; the listing runs to the example's end.
            ("a closed example holding an unclosed listing", "====\n----\nx\n====", &[(2, 3, "code")]),
            ("an unclosed listing after closed blocks", "== S\n\n----\na\n----\n\n----\nb", &[(7, 8, "code")]),
            ("paragraphs, headings, lists", "= T\n\n== S\n\npara\n\n* a\n", &[]),
        ];
        let options = Options::builder().build().unwrap_or_else(|e| panic!("options: {e}"));
        let mut failed = Vec::new();
        for (name, source, want) in cases {
            let parsed = acdc_parser::parse(source, &options).unwrap_or_else(|e| panic!("parse {source:?}: {e}"));
            let got: Vec<_> = page_rows(&parsed, source, None).into_iter().filter(|r| r.open).map(|r| (r.start, r.end, r.kind)).collect();
            if got != *want {
                failed.push(format!("{name}: {source:?}\n  want {want:?}\n  got  {got:?}"));
            }
        }
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
        // Only an open row writes the field (Glyph's `PageRow`: `open?: true`).
        let parsed = acdc_parser::parse("----\ncode", &options).unwrap_or_else(|e| panic!("parse: {e}"));
        let json: Vec<_> = page_rows(&parsed, "----\ncode", None).iter().map(|r| serde_json::to_string(r).unwrap_or_else(|e| panic!("{e}"))).collect();
        assert_eq!(json, [r#"{"start":1,"end":2,"kind":"code","open":true}"#]);
    }

    #[test]
    fn an_include_is_its_directive_line_and_the_lines_after_it_stay_the_files_own() {
        let dir = std::env::temp_dir().join(format!("acdc-page-rows-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join("ch.adoc"), "== C\n\ntext\n\n----\ncode\n----\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join("cond.adoc"), "ifdef::nope[]\nq\nendif::[]\n").unwrap_or_else(|e| panic!("{e}"));
        let main = dir.join("main.adoc");
        let cases: &[(&str, &str, &[(u32, u32, &str)])] = &[
            ("a file that is read", "a\n\ninclude::ch.adoc[]\n\n----\nafter\n----\n", &[(1, 1, "paragraph"), (3, 3, "other"), (5, 7, "code")]),
            (
                "a file that is not there: the placeholder asciidoctor draws on its line",
                "a\n\ninclude::missing.adoc[]\n\nb\n",
                &[(1, 1, "paragraph"), (3, 3, "other"), (3, 3, "paragraph"), (5, 5, "paragraph")],
            ),
            ("a file whose conditional does not hold: no line of this file", "a\nb\n\ninclude::cond.adoc[]\n\nc\n", &[(1, 2, "paragraph"), (4, 4, "other"), (6, 6, "paragraph")]),
            (
                "a file whose section holds the file's own blocks after it",
                "a\n\ninclude::ch.adoc[]\n\n----\nafter\n----\n\nifdef::nope[]\nx\nendif::[]\n\nz\n",
                &[(1, 1, "paragraph"), (3, 3, "other"), (5, 7, "code"), (9, 9, "line"), (10, 10, "inactive"), (11, 11, "line"), (13, 13, "paragraph")],
            ),
        ];
        let mut failed = Vec::new();
        for (name, source, want) in cases {
            let got = rows_of(source, main.to_str());
            if got != *want {
                failed.push(format!("{name}: {source:?}\n  want {want:?}\n  got  {got:?}"));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    }

    /// Every row the page draws has its place: one an include brought in, the whole directive line.
    #[test]
    fn each_row_an_include_brings_in_stands_on_the_whole_directive_line() {
        let dir = std::env::temp_dir().join(format!("acdc-included-rows-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        let main = dir.join("main.adoc");
        let include = "include::rows.adoc[]";
        let options = Options::builder().with_safe_mode(SafeMode::Unsafe).with_include_loader(IncludeLoader::System).build().unwrap_or_else(|e| panic!("options: {e}"));
        let mut failed = Vec::new();
        for (count, alike) in [(1, false), (2, false), (3, false), (5, false), (3, true)] {
            let rows: String = (0..count).map(|k| format!("|P{}\n", if alike { 0 } else { k })).collect();
            for page in [
                vec!["|===", include, "|==="],
                vec![".T", "[cols=1]", "|===", include, "|==="],
                vec!["[cols=1]", "|===", "|O", include, "|O", "|==="],
                vec!["[cols=1]", "|===", include, include, "|==="],
                vec!["[cols=1]", "|===", "|O", include, "|O", include, "|O", "|==="],
            ] {
                std::fs::write(dir.join("rows.adoc"), &rows).unwrap_or_else(|e| panic!("{e}"));
                let source = format!("Before.\n\n{}\n", page.join("\n"));
                let (mut want, mut from) = (Vec::new(), "Before.\n\n".len());
                for line in &page {
                    let times = if *line == include { count } else { usize::from(line.starts_with("|O")) };
                    want.extend(std::iter::repeat_n((from, from + line.len()), times));
                    from += line.len() + 1;
                }
                let parsed = acdc_parser::parse_file_text(&source, main.to_str().unwrap_or_else(|| panic!("{main:?}")), &options).unwrap_or_else(|e| panic!("parse {source:?}: {e}"));
                let got: Vec<_> = page_rows(&parsed, &source, main.to_str()).iter().filter_map(|r| r.place.as_ref()).map(|p| (p.start.offset as usize, p.end.offset as usize)).collect();
                if got != want {
                    failed.push(format!("{source:?} with {rows:?}\n  want {want:?}\n  got  {got:?}"));
                }
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(failed.is_empty(), "{} of 25 pages:\n{}", failed.len(), failed.join("\n"));
    }

    type Point = (u32, u32, u32);

    /// Each table row's place, as (line, column, UTF-16 offset) from and to (exclusive). Every
    /// number is counted by hand from the source: offsets are UTF-16 code units from the start
    /// of the file, columns are characters from the start of the line, both before the point.
    #[test]
    fn a_table_rows_place_runs_from_its_first_opener_to_the_end_of_its_last_line() {
        let cases: &[(&str, &str, &[(Point, Point)])] = &[
            // Line 2 starts at 5 ("|===\n"); its `\n` is at 10; line 4 starts at 12, its `\n` at 17.
            ("two rows", "|===\n|a |b\n\n|c |d\n|===\n", &[((2, 1, 5), (2, 6, 10)), ((4, 1, 12), (4, 6, 17))]),
            // "|中文 |😀x" is 7 characters, 8 UTF-16 units (😀 is 2): its `\n` is at 5 + 8 = 13, column 8.
            ("CJK and an emoji", "|===\n|中文 |😀x\n|===\n", &[((2, 1, 5), (2, 8, 13))]),
            // A row whose last cell ends on a CJK character: "|a |中" is 5 units, its `\n` at 10.
            ("a row ending on a CJK character", "|===\n|a |中\n|===\n", &[((2, 1, 5), (2, 6, 10))]),
            // Line 1 is 22 characters: line 3 starts at 28, "|产品 |描述 |价格" is 11 units, `\n` at
            // 39; line 5 starts at 41, "|苹果 |新鲜 |¥5" is 11 units, `\n` at 52.
            // A cell written with blanks after it: the table after stands where it is written.
            // Lines 1-3 are 0..14; line 5 starts at 15; line 6 "|中 |文" starts at 20, `\n` at 25.
            ("a table after a cell with trailing blanks", "|===\n|a \n|===\n\n|===\n|中 |文\n|===\n", &[((2, 1, 5), (2, 4, 8)), ((6, 1, 20), (6, 6, 25))]),
            ("a header row of CJK cells", "[%header,cols=\"1,2,1\"]\n|===\n|产品 |描述 |价格\n\n|苹果 |新鲜 |¥5\n|===\n", &[((3, 1, 28), (3, 12, 39)), ((5, 1, 41), (5, 12, 52))]),
            // One column: "|a |b" on line 3 (starts at 14) is two rows; the second opens at 17,
            // column 4, where the first stops; line 3's `\n` is at 19.
            ("two rows on one line", "[cols=1]\n|===\n|a |b\n|===\n", &[((3, 1, 14), (3, 4, 17)), ((3, 4, 17), (3, 6, 19))]),
            // `[cols="1,1"]` is 12 characters: line 3 starts at 18 with the `2+|` specifier, its
            // `\n` at 25; line 4 starts at 26, its `\n` at 31.
            ("a specifier opens the row", "[cols=\"1,1\"]\n|===\n2+|wide\n|a |b\n|===\n", &[((3, 1, 18), (3, 8, 25)), ((4, 1, 26), (4, 6, 31))]),
            // Rows of empty cells stand on their openers' lines: 2 (5..8), 4 (10..15), 6 (17..20).
            ("empty rows, first and in the middle", "|===\n| |\n\n|a |b\n\n| |\n|===\n", &[((2, 1, 5), (2, 4, 8)), ((4, 1, 10), (4, 6, 15)), ((6, 1, 17), (6, 4, 20))]),
            // `[%header%footer]` is 16 characters: lines 3, 5 and 7 start at 22, 26 and 30.
            ("a header and a footer", "[%header%footer]\n|===\n|h\n\n|b\n\n|f\n|===\n", &[((3, 1, 22), (3, 3, 24)), ((5, 1, 26), (5, 3, 28)), ((7, 1, 30), (7, 3, 32))]),
            // An unclosed table at the end of a file with no newline: the row runs to its end, 10.
            ("no newline at the end", "|===\n|a |b", &[((2, 1, 5), (2, 6, 10))]),
            // The outer row opens at `a|` (line 3, 17) and runs to the end of the nested table's
            // closing line 7 (its `\n` at 41); the nested row is line 6, 34..36.
            ("a nested table", "[cols=\"1a\"]\n|===\na|\n[cols=1]\n!===\n!x\n!===\n|===\n", &[((3, 1, 17), (7, 5, 41)), ((6, 1, 34), (6, 3, 36))]),
            // A cross reference to a place after the table does not reach past the row: line 2's
            // "|see <<later>> |b" is 17 characters, its `\n` at 22.
            ("a cross reference out of the table", "|===\n|see <<later>> |b\n|===\n\n[[later]]\nLater.\n", &[((2, 1, 5), (2, 18, 22))]),
        ];
        let options = Options::builder().build().unwrap_or_else(|e| panic!("options: {e}"));
        let mut failed = Vec::new();
        for (name, source, want) in cases {
            let parsed = acdc_parser::parse(source, &options).unwrap_or_else(|e| panic!("parse {source:?}: {e}"));
            let got: Vec<(Point, Point)> = page_rows(&parsed, source, None)
                .into_iter()
                .filter(|r| r.kind == "tableRow")
                .map(|r| {
                    let p = r.place.unwrap_or_else(|| panic!("{name}: a table row with no place"));
                    ((p.start.line, p.start.column, p.start.offset), (p.end.line, p.end.column, p.end.offset))
                })
                .collect();
            if got != *want {
                failed.push(format!("{name}: {source:?}\n  want {want:?}\n  got  {got:?}"));
            }
        }
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    }

    /// Each table's rows stand in the order they are written and never overlap: the page pairs
    /// them with the table's `tr`s in that order. Rows sharing a line are the case that can break it.
    #[test]
    fn a_tables_rows_stand_in_written_order_and_never_overlap() {
        let sources: &[(&str, &str)] = &[
            ("two rows", "|===\n|a |b\n\n|c |d\n|===\n"),
            ("two rows on one line", "[cols=1]\n|===\n|a |b\n|===\n"),
            ("three rows on one line", "[cols=1]\n|===\n|a |b |c\n|===\n"),
            ("a row ending on the next line after one that does not", "[cols=3]\n|===\n|x |a |b |c\n|d |e\n|===\n"),
            ("text before the first separator", "[cols=3]\n|===\nx |a |b |c\n|d |e\n|===\n"),
            ("text before the first separator, a header", "[%header,cols=3]\n|===\nx |a |b |c\n.2+|d |e\n|===\n"),
            (
                "text before the first separator, rowspans, CJK",
                "[%header,cols=\"1,>1,>\"]\n|===\nzq extra 語 |分类 |项目 |数量\n.2+|食品 |苹果 .2+|10 20\n|香蕉\n.3+|饮料   |可乐 |30\n|茶 |15\n|咖啡 |12\n|===\n",
            ),
            ("a rowspan", "[cols=2]\n|===\n.2+|a |b\n|c\n|===\n"),
            ("a colspan opening a row on a shared line", "[cols=2]\n|===\n|a |b 2+|c\n|===\n"),
            ("a nested table", "[cols=\"1a\"]\n|===\na|\n[cols=1]\n!===\n!x !y\n!===\n|===\n"),
            ("two tables", "[cols=1]\n|===\n|a |b\n|===\n\n[cols=1]\n|===\n|c |d\n|===\n"),
        ];
        let options = Options::builder().build().unwrap_or_else(|e| panic!("options: {e}"));
        let mut failed = Vec::new();
        for (name, source) in sources {
            let parsed = acdc_parser::parse(source, &options).unwrap_or_else(|e| panic!("parse {source:?}: {e}"));
            let rows = page_rows(&parsed, source, None);
            let mut tables: Vec<u32> = rows.iter().filter_map(|r| r.table).collect();
            tables.dedup();
            for table in tables {
                let places: Vec<(u32, u32)> = rows
                    .iter()
                    .filter(|r| r.kind == "tableRow" && r.table == Some(table))
                    .map(|r| r.place.as_ref().map_or((0, 0), |p| (p.start.offset, p.end.offset)))
                    .collect();
                if places.windows(2).any(|w| w[1].0 < w[0].1) {
                    failed.push(format!("{name}, table on line {table}: {places:?}"));
                }
            }
        }
        assert!(failed.is_empty(), "{} of {} sources:\n{}", failed.len(), sources.len(), failed.join("\n"));
    }

    /// Backlog: with text before a table's first separator (asciidoctor reads it as the first
    /// cell), a row opens at its first cell's content, not at that cell's `|` as everywhere else.
    #[test]
    #[ignore = "backlog: a row after text before the first separator opens past its `|`"]
    fn a_row_after_text_before_the_first_separator_opens_at_its_separator() {
        let source = "[cols=3]\n|===\nx |a |b |c\n|d |e\n|===\n";
        let options = Options::builder().build().unwrap_or_else(|e| panic!("options: {e}"));
        let parsed = acdc_parser::parse(source, &options).unwrap_or_else(|e| panic!("parse: {e}"));
        let got: Vec<(u32, u32)> = page_rows(&parsed, source, None).into_iter().filter_map(|r| r.place).map(|p| (p.start.offset, p.end.offset)).collect();
        // Line 3 "x |a |b |c" starts at 14; row 2's `|` is at 22; line 4 "|d |e" ends at 30.
        assert_eq!(got, [(14, 22), (22, 30)]);
    }

    /// A cell whose content an include brings in stands on its `include::` line, as the page
    /// collapses what an include brought in: the row runs to the end of that line.
    #[test]
    fn a_table_row_holds_the_include_line_of_its_cell() {
        let dir = std::env::temp_dir().join(format!("acdc-page-rows-cell-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join("cell.adoc"), "from the include\n").unwrap_or_else(|e| panic!("{e}"));
        let main = dir.join("main.adoc");
        type Row = (u32, u32, Point, Point);
        let cases: &[(&str, &str, &[Row])] = &[
            // "|\n" is 5..7; line 3 "include::cell.adoc[]" (20 characters) starts at 7, `\n` at 27.
            ("a cell opened on its own line", "|===\n|\ninclude::cell.adoc[]\n|===\n", &[(2, 3, (2, 1, 5), (3, 21, 27))]),
            // Line 1 is 21 characters; line 3 "a" is 27..28; line 4 starts at 29, its `\n` at 49.
            ("a DSV row read from an include", "[cols=\"1\",format=dsv]\n:===\na\ninclude::cell.adoc[]\n:===\n", &[(3, 3, (3, 1, 27), (3, 2, 28)), (4, 4, (4, 1, 29), (4, 21, 49))]),
        ];
        let options = Options::builder().with_safe_mode(SafeMode::Unsafe).with_include_loader(IncludeLoader::System).build();
        let options = options.unwrap_or_else(|e| panic!("options: {e}"));
        let mut failed = Vec::new();
        for (name, source, want) in cases {
            let parsed = acdc_parser::parse_file_text(source, &main, &options).unwrap_or_else(|e| panic!("parse {source:?}: {e}"));
            let got: Vec<Row> = page_rows(&parsed, source, main.to_str())
                .into_iter()
                .filter(|r| r.kind == "tableRow")
                .map(|r| {
                    let p = r.place.unwrap_or_else(|| panic!("{name}: a table row with no place"));
                    (r.start, r.end, (p.start.line, p.start.column, p.start.offset), (p.end.line, p.end.column, p.end.offset))
                })
                .collect();
            if got != *want {
                failed.push(format!("{name}: {source:?}\n  want {want:?}\n  got  {got:?}"));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    }
}
