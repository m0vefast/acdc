//! Post-parse pass that rewrites every AST node's [`Location`] from
//! preprocessed-text coordinates to original-source coordinates.
//!
//! # Why this exists: two coordinate spaces
//!
//! Before parsing, the preprocessor resolves every `include::` (and strips comments,
//! evaluates `ifdef`/`ifndef`/`ifeval`, joins multi-line attribute continuations, ...)
//! into a single flat string: the *preprocessed buffer*. The grammar parses only that
//! buffer, so every node's location is a position **in the merged buffer**, which
//! exists nowhere on disk:
//!
//! ```text
//!  main.adoc           part.adoc      PREPROCESSED BUFFER (the only thing the parser sees)
//!  ─────────           ─────────      ──────────────────────────────────────────────────
//!  = My Doc            inc 1           = My Doc
//!  include::part[]     inc 2           inc 1      <- really part.adoc line 1
//!  After.                              inc 2      <- really part.adoc line 2
//!                                      After.     <- really main.adoc line 3 (directive gone)
//! ```
//!
//! A consumer (e.g: LSP "go to definition", a CLI diagnostic snippet, the ASG's per-node
//! `file`/line) needs the *real* file + line, not the buffer position (`inc 1` is
//! "line 2" of the buffer but line 1 of `part.adoc`). While merging, the preprocessor
//! leaves a receipt for each spliced chunk: a [`SourceRange`] mapping a buffer span back
//! to its origin file + line + byte offset. This pass replays those receipts to
//! translate every node's location from buffer coordinates to origin coordinates.
//!
//! # Why after parsing, not during
//!
//! The preprocessed buffer is the grammar's *only* coordinate system: PEG rules capture
//! positions in the string they scan, and the parser's own offset arithmetic indexes
//! that same string. Locations can't be made origin-relative mid-parse without breaking
//! the parser. PEG also backtracks, so many speculatively-captured locations never reach
//! the final tree. Doing one pass over the finished [`Document`] keeps the translation in
//! a single traversal ([`location_walk`](super::location_walk)) — one place to get right
//! and to test, rather than threaded through every grammar rule — and only touches nodes
//! that actually survived.
//!
//! # How
//!
//! For every node, this pass rewrites its `absolute_start`/`absolute_end` byte offsets
//! and `start`/`end` line numbers to the original source, and stamps the originating
//! file on each boundary independently (so a span crossing a file boundary reports each
//! endpoint's own file). Columns are normally left untouched — same-file line edits and
//! include splicing only add or remove whole lines, never shift within-line columns. The
//! one exception is `include::[indent=N]`, which re-indents every line by a uniform
//! [`SourceRange::column_shift`]; the remap subtracts it to recover origin columns.
//!
//! Byte offsets are origin-relative only for **1:1** ranges (`column_shift == 0`).
//! An indented include inserts/removes bytes per line, so a single linear map can't
//! recover origin offsets; for such ranges the offsets are left in preprocessed
//! coordinates (line/column are still origin-correct) rather than overrun the shorter
//! origin file. Note that `absolute_*` is not serialized to the ASG — the
//! ASG `locationBoundary` is line/column/file only.
//!
//! When the preprocessor recorded no ranges (the fast path: no includes/edits, so
//! preprocessed == source), the pass is skipped entirely and node locations — whose
//! positions carry no file, matching the primary input — are final.

use std::{cell::Cell, collections::HashMap, ops::Range, sync::Arc};

use crate::{
    grammar::{
        LineMap,
        location_walk::{walk_document_lists_and_locations_mut, walk_inline_lists_and_locations_mut},
    },
    model::{Document, DrawnLine, InlineNode, Location, Plain, RawPiece, SourceRange},
};

/// Rewrite every location in `doc` to original-source coordinates using the
/// preprocessor's `source_ranges`. No-op when there are no ranges.
pub(crate) fn remap_document_to_source(
    doc: &mut Document,
    ranges: &[SourceRange],
    input: &str,
    line_map: &LineMap,
) {
    if ranges.is_empty() {
        return;
    }
    let remapper = Remapper::new(ranges, input, line_map);
    let splits = remapper.reads_more_than_the_page();
    walk_document_lists_and_locations_mut(
        doc,
        &mut |list| {
            if splits {
                remapper.split_list(list);
            }
        },
        &mut |loc| remapper.remap_one(loc),
    );
    for location in doc.attribute_references.iter_mut().chain(&mut doc.counter_references) {
        remapper.remap_one(location);
    }
    for (_, location, value) in &mut doc.header_definitions {
        remapper.remap_one(location);
        if let Some(value) = value {
            remapper.remap_one(value);
        }
    }
}

/// Rewrite every location in a standalone inline list (the inline-only parse
/// entry point) to original-source coordinates. No-op when there are no ranges.
pub(crate) fn remap_inlines_to_source(
    inlines: &mut Vec<InlineNode<'_>>,
    ranges: &[SourceRange],
    input: &str,
    line_map: &LineMap,
) {
    if ranges.is_empty() {
        return;
    }
    let remapper = Remapper::new(ranges, input, line_map);
    let splits = remapper.reads_more_than_the_page();
    walk_inline_lists_and_locations_mut(
        inlines,
        &mut |list| {
            if splits {
                remapper.split_list(list);
            }
        },
        &mut |loc| remapper.remap_one(loc),
    );
}

/// A text node as it is, or cut into texts of one stretch of one file each.
enum SmallCut<'a> {
    Whole(InlineNode<'a>),
    Cut(Vec<InlineNode<'a>>),
}

/// How the bytes on both sides of an offset are written.
#[derive(PartialEq)]
enum Seam {
    /// One after the other in one file.
    Joined,
    /// In the page itself, with lines the page leaves out between them.
    PageGap,
    Apart,
}

struct Remapper<'a> {
    input: &'a str,
    line_map: &'a LineMap,
    ranges: &'a [SourceRange],
    /// Preprocessed (1-indexed) start line of each range, precomputed so `map_offset`
    /// resolves a source line with a single `LineMap` lookup (for the queried offset)
    /// instead of also looking up the range start every time. Parallel to `ranges`.
    preproc_start_lines: Vec<u32>,
    /// One shared `Arc<Vec<String>>` per distinct `include::` chain, keyed by the
    /// range's `file_chain`, so stamping a node's file is a refcount bump rather than
    /// cloning the chain per node. Primary-input ranges (empty chain) are not interned
    /// — their content keeps `file: None`.
    chains: HashMap<&'a [String], Arc<Vec<String>>>,
    /// Sorted, de-duplicated range-boundary offsets, so a point's containing range is a
    /// binary search instead of an O(R) reverse scan. Segment `i` spans
    /// `[boundaries[i], boundaries[i + 1])`.
    boundaries: Vec<usize>,
    /// Innermost range covering each segment, as an index into `ranges`, or `None`
    /// where no range covers it. Length is `boundaries.len().saturating_sub(1)`.
    /// "Innermost" = last-recorded = highest index, matching the old `iter().rev()`.
    segment_cover: Vec<Option<usize>>,
    /// Nearby node endpoints usually remain within the same compressed segment.
    last_segment: Cell<usize>,
}

impl<'a> Remapper<'a> {
    fn new(ranges: &'a [SourceRange], input: &'a str, line_map: &'a LineMap) -> Self {
        let mut chains: HashMap<&'a [String], Arc<Vec<String>>> = HashMap::new();
        for range in ranges {
            if !range.file_chain.is_empty() {
                chains
                    .entry(range.file_chain.as_slice())
                    .or_insert_with(|| Arc::new(range.file_chain.clone()));
            }
        }
        // "Which range contains offset X?" is a hot per-node lookup, and ranges can
        // nest/overlap: a nested include records a sub-range inside its parent, and
        // *after* it, so by "last-recorded (highest index) wins" the inner range is the
        // answer. Precompute a coordinate-compressed segment cover so the lookup is a
        // binary search (`map_offset` -> `covering_range_index`) instead of an O(R) scan.
        //
        // ranges (recorded order; r3 is a nested include inside r1):
        //   r0 [0,7)   r1 [7,19)   r2 [19,26)   r3 [10,15)      <- r3 recorded last
        //
        // boundaries = sort+dedup of every start & end:  [0, 7, 10, 15, 19, 26]
        // segments   = consecutive boundary pairs:        [0,7) [7,10) [10,15) [15,19) [19,26)
        // segment_cover (innermost range per segment):     r0    r1     r3      r1      r2
        //
        // Lookup: binary-search the offset to its segment, read that segment's range —
        // e.g. offset 12 -> segment [10,15) -> r3 (the nested include); offset 8 -> r1.
        let mut boundaries = Vec::with_capacity(ranges.len() * 2);
        for range in ranges {
            boundaries.push(range.start_offset);
            boundaries.push(range.end_offset);
        }
        boundaries.sort_unstable();
        boundaries.dedup();
        let segment_cover = Self::build_segment_cover(ranges, &boundaries);

        let preproc_start_lines = ranges
            .iter()
            .map(|range| line_map.offset_to_line(range.start_offset))
            .collect();

        Self {
            input,
            line_map,
            ranges,
            preproc_start_lines,
            chains,
            boundaries,
            segment_cover,
            last_segment: Cell::new(0),
        }
    }

    /// For each segment `[boundaries[i], boundaries[i + 1])`, the index of the innermost
    /// range covering it, or `None` if uncovered.
    ///
    /// Each range covers a contiguous run of segments (its start and end are themselves
    /// boundaries). Stamping the ranges in recorded order lets a later (inner) range
    /// overwrite an earlier (outer) one, so "innermost = last-recorded" falls out for
    /// free — no priority tracking needed. For the example in [`Remapper::new`] the cover
    /// ends up as `[r0, r1, r3, r1, r2]`. One-time cost is the total covered length
    /// (near-linear for the shallow nesting real includes produce).
    fn build_segment_cover(ranges: &[SourceRange], boundaries: &[usize]) -> Vec<Option<usize>> {
        let mut cover = vec![None; boundaries.len().saturating_sub(1)];
        for (index, range) in ranges.iter().enumerate() {
            // The covered segments are those from the range's start boundary up to (but
            // not including) its end boundary.
            let first = boundaries.partition_point(|&b| b < range.start_offset);
            let end = boundaries.partition_point(|&b| b < range.end_offset);
            if let Some(slots) = cover.get_mut(first..end) {
                for slot in slots {
                    *slot = Some(index);
                }
            }
        }
        cover
    }

    /// Map one preprocessed byte offset to `(source_offset, source_line)` within its
    /// innermost containing range, plus that range — via a binary search over the
    /// precomputed segment cover (O(log R)). The source line goes through the shared
    /// [`LineMap::source_line`] so it can't drift from the diagnostic paths.
    fn map_offset(&self, abs: usize) -> Option<(usize, u32, &'a SourceRange)> {
        let range_index = covering_range_index(
            &self.boundaries,
            &self.segment_cover,
            abs,
            &self.last_segment,
        )?;
        let range = self.ranges.get(range_index)?;
        let preproc_start_line = *self.preproc_start_lines.get(range_index)?;
        let source_line = self.line_map.source_line_from(
            u32::try_from(range.start_line).unwrap_or(u32::MAX),
            preproc_start_line,
            abs,
        );
        Some((range.source_offset(abs), source_line, range))
    }

    /// Whether any text can be other than the page's own: an include read or drawn, or a
    /// line the preprocessor wrote.
    fn reads_more_than_the_page(&self) -> bool {
        self.ranges
            .iter()
            .any(|range| !range.file_chain.is_empty() || range.drawn_directive().is_some())
            || self.segment_cover.contains(&None)
            || self.boundaries.first().is_some_and(|&first| first > 0)
            || self.boundaries.last().is_some_and(|&last| last < self.input.len())
    }

    fn split_list(&self, list: &mut Vec<InlineNode<'_>>) {
        let mut at = 0;
        while let Some(slot) = list.get_mut(at) {
            let Some((content, span)) = self.text_span(slot).filter(|(_, span)| !self.is_one_page_stretch(span)) else {
                at += 1;
                continue;
            };
            let placeholder = InlineNode::PlainText(Plain::new("", Location::default()));
            match self.split(std::mem::replace(slot, placeholder), content, span) {
                SmallCut::Whole(node) => {
                    *slot = node;
                    at += 1;
                }
                SmallCut::Cut(nodes) => {
                    let count = nodes.len();
                    list.splice(at..=at, nodes);
                    at += count;
                }
            }
        }
    }

    /// What a text node with a location says, and the preprocessed bytes that location spans.
    fn text_span<'n>(&self, node: &InlineNode<'n>) -> Option<(&'n str, Range<usize>)> {
        let (content, location) = if let InlineNode::PlainText(text) = node {
            (text.content, &text.location)
        } else if let InlineNode::VerbatimText(text) = node {
            (text.content, &text.location)
        } else if let InlineNode::RawText(text) = node {
            (text.content, &text.location)
        } else {
            return None;
        };
        if content.is_empty() || location.is_unknown() || location.absolute_end < location.absolute_start {
            return None;
        }
        let last = self.input.get(location.absolute_end..)?.chars().next()?;
        Some((content, location.absolute_start..location.absolute_end + last.len_utf8()))
    }

    /// Whether `span` lies in one stretch the page itself wrote, unmoved.
    fn is_one_page_stretch(&self, span: &Range<usize>) -> bool {
        covering_range_index(&self.boundaries, &self.segment_cover, span.start, &self.last_segment)
            .and_then(|index| self.ranges.get(index))
            .is_some_and(|range| {
                range.file_chain.is_empty() && range.column_shift == 0 && range.drawn_directive().is_none()
            })
            && self.boundaries.get(self.last_segment.get() + 1).is_some_and(|&end| span.end <= end)
    }

    /// Cut a text node where its words stop following each other in one file. Its location,
    /// and each piece's, is still in the preprocessed text. A text that is not what is read
    /// at its location, once and only once, is not cut and loses its place.
    fn split<'n>(&self, mut node: InlineNode<'n>, content: &'n str, span: Range<usize>) -> SmallCut<'n> {
        let (from, to) = (span.start, span.end);
        let cuts = self.cuts(from, to);
        if cuts.is_empty() && self.drawn(from, to).is_none() {
            return SmallCut::Whole(node);
        }
        let Some(start) = self.read_at(from..to, content) else {
            return SmallCut::Whole(piece_of(node, content, Location::default(), None));
        };
        let end = start + content.len();
        let edges = || {
            std::iter::once(start)
                .chain(cuts.iter().copied().filter(|&cut| cut > start && cut < end))
                .chain([end])
        };
        let pieces = edges().zip(edges().skip(1)).filter_map(|(a, b)| {
            let text = content.get(a - start..b - start)?;
            Some((text, self.piece_location(a, b), self.drawn(a, b)))
        });
        if let InlineNode::RawText(raw) = &mut node {
            raw.pieces = pieces
                .map(|(content, location, drawn)| RawPiece { content, location, drawn })
                .collect();
            return SmallCut::Whole(node);
        }
        SmallCut::Cut(
            pieces
                .map(|(content, location, drawn)| piece_of(node.clone(), content, location, drawn))
                .collect(),
        )
    }

    /// Where `content` is read in `within`, a line break drawn as a space at the same byte;
    /// `None` when it is read there nowhere, or in more than one place.
    fn read_at(&self, within: Range<usize>, content: &str) -> Option<usize> {
        let read = self.input.get(within.clone())?.as_bytes();
        let mut found = read
            .windows(content.len())
            .enumerate()
            .filter(|(_, read)| {
                read.iter()
                    .zip(content.as_bytes())
                    .all(|(read, drawn)| read == drawn || (*read == b'\n' && *drawn == b' '))
            })
            .map(|(at, _)| within.start + at);
        let at = found.next()?;
        found.next().is_none().then_some(at)
    }

    /// The offsets inside `from..to` where a text of it has to be cut, sorted.
    fn cuts(&self, from: usize, to: usize) -> Vec<usize> {
        let first = self.boundaries.partition_point(|&at| at <= from);
        let inner = self
            .boundaries
            .get(first..)
            .unwrap_or_default()
            .iter()
            .copied()
            .take_while(|&at| at < to);
        let mut cuts = Vec::new();
        let mut page_gaps = Vec::new();
        for at in inner.clone() {
            match self.seam(at) {
                Seam::Joined => {}
                Seam::PageGap => page_gaps.push(at),
                Seam::Apart => cuts.push(at),
            }
        }
        let mut stretch_start = from;
        for stretch_end in inner.chain([to]) {
            if let Some((_, _, range)) = self.map_offset(stretch_start) {
                cuts.extend(range.drawn_directive().map(|(_, _, end)| end));
                if range.column_shift != 0 {
                    self.shifted_lines(stretch_start..stretch_end, range.column_shift, &mut cuts);
                }
            }
            stretch_start = stretch_end;
        }
        cuts.retain(|&at| at > from && at < to);
        if !cuts.is_empty() {
            cuts.append(&mut page_gaps);
            cuts.sort_unstable();
            cuts.dedup();
        }
        cuts
    }

    fn seam(&self, at: usize) -> Seam {
        let (before, here) = match (self.map_offset(at - 1), self.map_offset(at)) {
            (Some(before), Some(here)) => (before, here),
            (None, None) => return Seam::Joined,
            _ => return Seam::Apart,
        };
        let ((before, _, a), (here, _, b)) = (before, here);
        if a.file_chain != b.file_chain
            || a.include_line != b.include_line
            || b.drawn_directive().is_some_and(|(start, ..)| start == at)
        {
            Seam::Apart
        } else if here == before + 1 {
            Seam::Joined
        } else if b.file_chain.is_empty() {
            Seam::PageGap
        } else {
            Seam::Apart
        }
    }

    /// The cuts of a stretch `indent=` moved: each line is at its own column, after the
    /// blanks added before it.
    fn shifted_lines(&self, stretch: Range<usize>, shift: isize, cuts: &mut Vec<usize>) {
        let mut line = self.line_start(stretch.start);
        while line < stretch.end {
            cuts.extend([line, self.placed_from(line, shift)]);
            match self.input.get(line..stretch.end).and_then(|rest| rest.find('\n')) {
                Some(end) => line += end + 1,
                None => break,
            }
        }
    }

    fn line_start(&self, at: usize) -> usize {
        self.input.get(..at).and_then(|before| before.rfind('\n')).map_or(0, |end| end + 1)
    }

    /// The first byte with a place of the moved line starting at `line`.
    fn placed_from(&self, line: usize, shift: isize) -> usize {
        if self.is_blank_line(line) {
            return line;
        }
        line + usize::try_from(shift).unwrap_or(0)
    }

    /// Whether `at` is the break of an empty line, which `indent=` does not move.
    fn is_blank_line(&self, at: usize) -> bool {
        self.input.as_bytes().get(at) == Some(&b'\n') && self.line_start(at) == at
    }

    /// The location of the piece `from..to` in the preprocessed text, unknown for one that is
    /// written in no file.
    fn piece_location(&self, from: usize, to: usize) -> Location {
        let written = self.map_offset(from).is_some_and(|(_, _, range)| {
            range.column_shift == 0
                || from >= self.placed_from(self.line_start(from), range.column_shift)
        });
        let last = self.input.get(from..to).and_then(|text| text.char_indices().next_back());
        let Some((last, _)) = last.filter(|_| written) else {
            return Location::default();
        };
        Location {
            absolute_start: from,
            absolute_end: from + last,
            start: self.line_map.offset_to_position(from, self.input),
            end: self.line_map.offset_to_position(from + last, self.input),
        }
    }

    /// How much of `from..to` the preprocessor wrote and how much is the directive as written,
    /// for text drawn in place of an include directive.
    fn drawn(&self, from: usize, to: usize) -> Option<DrawnLine> {
        let (_, _, range) = self.map_offset(from)?;
        let (_, lead, _) = range.drawn_directive().filter(|&(_, _, end)| from < end)?;
        let lead = lead.clamp(from, to);
        let count = |range| {
            let chars = self.input.get(range).map_or(0, |text: &str| text.chars().count());
            u32::try_from(chars).unwrap_or(u32::MAX)
        };
        Some(DrawnLine { words: count(from..lead), own: count(lead..to) })
    }

    /// The interned `include::` chain for a range, or `None` for primary-input ranges
    /// (empty chain) so their content keeps `file: None`.
    fn range_file(&self, range: &SourceRange) -> Option<Arc<Vec<String>>> {
        self.chains.get(range.file_chain.as_slice()).cloned()
    }

    fn source_start(&self, loc: &mut Location) -> Option<usize> {
        // A document can begin with generated include scope controls. Anchor
        // its start to the first authored range within the enclosing span.
        let first = self
            .boundaries
            .partition_point(|&offset| offset < loc.absolute_start);
        let next = self
            .segment_cover
            .get(first..)?
            .iter()
            .position(Option::is_some)?;
        let start = *self
            .boundaries
            .get(first + next)
            .filter(|&&start| start <= loc.absolute_end)?;
        loc.absolute_start = start;
        loc.start = self.line_map.offset_to_position(start, self.input);
        Some(start)
    }

    fn source_end(&self, loc: &mut Location, probe: usize) -> usize {
        // Generated scope controls have no source. Keep enclosing spans anchored
        // to the last authored character before those controls.
        let before = self
            .boundaries
            .partition_point(|&offset| offset <= probe)
            .saturating_sub(1);
        let end = self
            .segment_cover
            .get(..before)
            .and_then(|cover| cover.iter().rposition(Option::is_some))
            .and_then(|index| self.boundaries.get(index + 1))
            .and_then(|&end| self.input.get(..end))
            .map(str::trim_end)
            .and_then(|prefix| prefix.char_indices().next_back())
            .map_or(probe, |(offset, _)| offset.max(loc.absolute_start));
        loc.absolute_end = end;
        loc.end = self.line_map.offset_to_position(end, self.input);
        end
    }

    /// Rewrite a single location in place. Start and end are each mapped through
    /// their own containing range — including the `file` — so a node that spans a
    /// file boundary (e.g. the document, or a section containing an `include::`)
    /// reports each endpoint's true file and line.
    fn remap_one(&self, loc: &mut Location) {
        if loc.is_unknown() {
            return;
        }
        let Some((src_start, start_line, start_range)) =
            self.map_offset(loc.absolute_start).or_else(|| {
                self.source_start(loc)
                    .and_then(|start| self.map_offset(start))
            })
        else {
            // Text of a generated scope control alone is written in no file.
            if loc.absolute_start < self.input.len() {
                *loc = Location::default();
            }
            return;
        };
        let end_probe = end_probe(loc, self.input.len());
        let (src_end, end_line, end_range) = self
            .map_offset(end_probe)
            .or_else(|| self.map_offset(self.source_end(loc, end_probe)))
            .unwrap_or((src_start, start_line, start_range));

        let empty = loc.absolute_end < loc.absolute_start;
        let starts_blank = start_range.column_shift != 0 && self.is_blank_line(loc.absolute_start);
        let ends_blank = end_range.column_shift != 0 && !empty && self.is_blank_line(end_probe);
        remap_endpoints(
            loc,
            (src_start, start_line, start_range),
            (src_end, end_line, end_range),
        );
        if starts_blank {
            loc.start.column = 1;
        }
        if ends_blank {
            loc.end.column = 1;
        }
        // `range_file` hashes the include chain, so resolve once and reuse when start and
        // end fall in the same range — the case for nearly every node (single-file spans),
        // including the end-probe fallback, which reuses `start_range`.
        let start_file = self.range_file(start_range);
        let end_file = if std::ptr::eq(start_range, end_range) {
            start_file.clone()
        } else {
            self.range_file(end_range)
        };
        loc.start.file = start_file;
        loc.end.file = end_file;
        loc.start.include_line = start_range.include_line.and_then(|line| u32::try_from(line).ok());
        loc.end.include_line = end_range.include_line.and_then(|line| u32::try_from(line).ok());
    }
}

/// The text node holding `content` alone, at `location`.
fn piece_of<'a>(
    mut node: InlineNode<'a>,
    content: &'a str,
    location: Location,
    drawn: Option<DrawnLine>,
) -> InlineNode<'a> {
    if let InlineNode::PlainText(text) = &mut node {
        (text.content, text.location, text.drawn) = (content, location, drawn);
    } else if let InlineNode::VerbatimText(text) = &mut node {
        (text.content, text.location, text.drawn) = (content, location, drawn);
    } else if let InlineNode::RawText(text) = &mut node {
        (text.content, text.location) = (content, location);
    }
    node
}

/// The byte whose range maps a location's end: its last byte (`absolute_end` is inclusive),
/// clamped into the input and to its start; an empty location's end is the byte before its
/// start (`create_empty_location`) and maps as that byte.
pub(super) fn end_probe(location: &Location, input_len: usize) -> usize {
    let last = location.absolute_end.min(input_len.saturating_sub(1));
    if location.absolute_end < location.absolute_start { last } else { last.max(location.absolute_start) }
}

/// Apply each endpoint's source line, column, and byte mapping.
/// Reindented ranges retain their merged byte offsets. An empty location stays empty: its
/// end keeps its own line and byte, before its start.
pub(super) fn remap_endpoints(
    location: &mut Location,
    (start_offset, start_line, start_range): (usize, u32, &SourceRange),
    (end_offset, end_line, end_range): (usize, u32, &SourceRange),
) {
    let empty = location.absolute_end < location.absolute_start;
    location.start.line = start_line;
    location.end.line = if empty {
        end_line
    } else if start_range.file_chain == end_range.file_chain {
        end_line.max(start_line)
    } else {
        end_line
    };
    // A node drawn by the preprocessor in place of a construct stands for all of it.
    if std::ptr::eq(start_range, end_range)
        && let Some(((first, first_column), (last, last_column))) =
            start_range.drawn_construct(location.absolute_start, location.absolute_end)
    {
        location.start.column = first_column;
        location.end.column = last_column;
        location.absolute_start = first;
        location.absolute_end = last;
        return;
    }
    location.start.column = start_range.source_column(shift_column(location.start.column, start_range.column_shift));
    location.end.column = end_range.source_column(shift_column(location.end.column, end_range.column_shift));
    if start_range.column_shift == 0 {
        location.absolute_start = start_offset;
    }
    if empty {
        if end_range.column_shift == 0 {
            location.absolute_end = end_offset;
        }
    } else if end_range.column_shift == 0 {
        location.absolute_end = end_offset.max(location.absolute_start);
    } else {
        location.absolute_end = location.absolute_end.max(location.absolute_start);
    }
}

/// Index of the innermost range covering `abs` via the segment cover, or `None` when
/// `abs` lies outside every range. Segment `i` spans `[boundaries[i], boundaries[i+1])`.
fn covering_range_index(
    boundaries: &[usize],
    segment_cover: &[Option<usize>],
    abs: usize,
    last_segment: &Cell<usize>,
) -> Option<usize> {
    let cached = last_segment.get();
    if let Some(&start) = boundaries.get(cached)
        && let Some(&end) = boundaries.get(cached + 1)
        && abs >= start
        && abs < end
    {
        return *segment_cover.get(cached)?;
    }
    let &first = boundaries.first()?;
    let &last = boundaries.last()?;
    if abs < first || abs >= last {
        return None;
    }
    let segment = boundaries.partition_point(|&c| c <= abs).checked_sub(1)?;
    last_segment.set(segment);
    *segment_cover.get(segment)?
}

/// Subtract a re-indent's `column_shift` from a preprocessed `column` to recover the
/// origin column, clamped to a minimum of 1. A `0` shift returns `column` unchanged.
fn shift_column(column: u32, column_shift: isize) -> u32 {
    if column_shift == 0 {
        return column;
    }
    let shifted = isize::try_from(column).unwrap_or(isize::MAX) - column_shift;
    u32::try_from(shifted.max(1)).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        DrawnLine, IncludeLoader, IncludeSource, IncludeSourceError, IncludeSourceErrorKind,
        IncludeSourceTarget, Options, SafeMode, ast::InlineKind, parse,
    };

    type Error = Box<dyn std::error::Error>;

    /// What holds the words, `$` where the lines go.
    const STRUCTURES: &[(&str, &str)] = &[
        ("paragraph", "$"),
        ("listing", "----\n$\n----"),
        ("literal", "....\n$\n...."),
        ("literal paragraph", "[literal]\n$"),
        ("verse", "[verse]\n____\n$\n____"),
        ("listing with callouts", "----\ncall <1>\n$\nend <2>\n----\n<1> one"),
        ("bold", "say **go\n$\nend** now"),
        ("link", "say https://x.org[go\n$\nend] now"),
        ("list item", "* item\n$"),
        ("described item", "term:: item\n$"),
        ("footnote", "say footnote:[go\n$\nend] now"),
        ("index term", "say ((go\n$\nend)) now"),
        ("hidden index term", "say (((go\n$\nend))) now"),
        ("cell", "|===\n|go\n$\n|==="),
        ("AsciiDoc cell", "|===\na|go\n$\n|==="),
        ("literal cell", "|===\nl|go\n$\n|==="),
        ("button", "say btn:[go\n$\nend] now"),
        ("passthrough", "++++\n<b>\n$\n</b>\n++++"),
        ("inline passthrough", "say +++<b>\n$\n</b>+++ now"),
        ("passthrough with characters", "say pass:c[<b>\n$\n</b>] now"),
    ];

    /// Where the directive stands among the page's own lines.
    const AROUND: &[&str] = &["$", "$\nbelow 下", "above 上\n$", "above 上\n$\nbelow 下", "above 上\n// left out\nmore\n$\n$"];

    const DIRECTIVES: &[&str] = &[
        "held.adoc[]",
        "held.py[]",
        "held.adoc[lines=1;3;6]",
        "held.py[lines=1;3;6]",
        "held.adoc[tag=t]",
        "held.py[tag=t]",
        "held.py[indent=0]",
        "held.py[indent=3]",
        "held.adoc[indent=3,lines=1;3;6]",
        "held.adoc[leveloffset=+1]",
        "outer.adoc[]",
        "outer.adoc[leveloffset=+1]",
        "outer.py[]",
        "gone.adoc[]",
        "{away}.adoc[]",
        "unread.adoc[]",
    ];

    const HELD: &[&str] = &[
        "alpha 😀 one\n// tag::t[]\nbeta two\nbeta 二\n// end::t[]\ngamma\n// tag::t[]\ndelta\n// end::t[]\nomega",
        "  alpha 😀 one\n// tag::t[]\n    beta two\n  beta 二\n// end::t[]\n  gamma\n// tag::t[]\n   delta\n// end::t[]\n  omega\n",
        "\u{feff}alpha 😀 one\r\n// tag::t[]\r\nbeta two\r\nbeta 二\r\n// end::t[]\r\ngamma\r\n// tag::t[]\r\ndelta\r\n// end::t[]\r\nomega\r\n",
        "  alpha 😀 one\n\n    beta two\n// tag::t[]\n   \n  gamma\n\n   delta\n// end::t[]\n",
    ];

    /// The page's files; one the page reads by `outer` includes another again, `unread` one that is gone.
    fn files(held: &str) -> HashMap<&'static str, String> {
        HashMap::from([
            ("held.adoc", held.to_owned()),
            // Its tag lines are no comments of the page's.
            ("held.py", held.replace("//", "%")),
            ("outer.adoc", "outer one\ninclude::held.adoc[lines=1;3]\nouter two".to_owned()),
            ("outer.py", "outer one\nouter two".to_owned()),
            ("unread.adoc", "outer one\ninclude::gone.adoc[]\nouter two".to_owned()),
        ])
    }

    fn read(page: &str, files: &HashMap<&'static str, String>) -> Result<crate::ParseResult, Error> {
        let files = files.clone();
        let load = move |target: &IncludeSourceTarget| {
            let name = match target {
                IncludeSourceTarget::File(path) => path.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
                IncludeSourceTarget::Uri(_) => "",
            };
            files
                .get(name)
                .map(|text| IncludeSource::from_string(text.clone()))
                .ok_or_else(|| IncludeSourceError::new(IncludeSourceErrorKind::NotFound, name.to_owned()))
        };
        let options = Options::builder()
            .with_safe_mode(SafeMode::Unsafe)
            .with_base_dir(std::env::temp_dir())
            .with_include_loader(IncludeLoader::custom(load))
            .build()?;
        Ok(parse(page, &options)?)
    }

    /// A text of the tree, or a piece of one.
    struct Text {
        content: String,
        location: Location,
        drawn: Option<DrawnLine>,
    }

    /// Every text a document holds, and each list of inlines with its neighbouring texts joined.
    fn texts(parsed: &crate::ParseResult) -> (Vec<Text>, Vec<String>) {
        let (mut texts, mut lists) = (Vec::new(), Vec::new());
        for field in parsed.document().content_occurrences() {
            let mut joined = String::new();
            for node in field.content().inlines() {
                let (content, drawn) = if let InlineKind::Plain(text) = node.kind() {
                    (text.text(), text.drawn())
                } else if let InlineKind::Verbatim(text) = node.kind() {
                    (text.text(), text.drawn())
                } else if let InlineKind::Raw(raw) = node.kind() {
                    joined.push_str("<raw>");
                    joined.push_str(raw.text());
                    if raw.pieces().is_empty() {
                        texts.push(Text { content: raw.text().to_owned(), location: node.location().as_location().clone(), drawn: None });
                    } else {
                        assert_eq!(raw.pieces().iter().map(|piece| piece.content).collect::<String>(), raw.text());
                    }
                    for piece in raw.pieces() {
                        texts.push(Text { content: piece.content.to_owned(), location: piece.location.clone(), drawn: piece.drawn });
                    }
                    continue;
                } else {
                    joined.push_str("<node>");
                    continue;
                };
                joined.push_str(content);
                texts.push(Text { content: content.to_owned(), location: node.location().as_location().clone(), drawn });
            }
            lists.push(joined);
        }
        (texts, lists)
    }

    /// The characters written from a line and column on, of a file as the parser reads it:
    /// blanks at a line's end are not read, and the last line ends as the others do.
    fn written(text: &str, line: u32, column: u32) -> Option<String> {
        let skip = usize::try_from(line).ok()?.checked_sub(1)?;
        let rest: String = text
            .trim_start_matches('\u{feff}')
            .lines()
            .skip(skip)
            .flat_map(|line| [line.trim_end(), "\n"])
            .collect();
        Some(rest.chars().skip(usize::try_from(column).ok()?.checked_sub(1)?).collect())
    }

    /// What is wrong with where a text says it is written, if anything is.
    fn misplaced(text: &Text, page: &str, files: &HashMap<&'static str, String>) -> Option<String> {
        let Text { content, location, drawn } = text;
        let (start, end) = (&location.start, &location.end);
        if location.is_unknown() {
            let made = content.trim_start_matches(' ').is_empty()
                || content.contains(":leveloffset") && content.split('\n').all(|line| line.is_empty() || line.starts_with(":leveloffset"));
            return (!made).then(|| "words written somewhere have no place".to_owned());
        }
        if start.file != end.file || start.include_line != end.include_line {
            return Some("it is of two files".to_owned());
        }
        let file = start.file.as_ref().and_then(|chain| chain.last()).map(String::as_str);
        let source = file.map_or(Some(page), |file| files.get(file).map(String::as_str))?;
        if let Some(DrawnLine { words, own }) = *drawn {
            let count = content.chars().count();
            let line = written(source, start.line, 1).unwrap_or_default();
            let line = line.split('\n').next().unwrap_or_default();
            let tail: String = content.chars().skip(words as usize).collect();
            if (words + own) as usize != count || !line.starts_with("include::") || !line.contains(&tail) {
                return Some(format!("drawn {words} + {own} of {count} characters for {line:?}"));
            }
            return None;
        }
        if content.contains("Unresolved directive") {
            return Some("it does not say it is drawn".to_owned());
        }
        let there = written(source, start.line, start.column).unwrap_or_default();
        let same = |(a, b): (char, char)| a == b || (a == ' ' && b == '\n');
        if there.chars().count() < content.chars().count() || !content.chars().zip(there.chars()).all(same) {
            return Some(format!("{:?} is written there", there.chars().take(30).collect::<String>()));
        }
        let before = there.chars().take(content.chars().count().saturating_sub(1)).collect::<String>();
        let lines = before.matches('\n').count();
        let last = before.rsplit('\n').next().unwrap_or_default().chars().count() + 1;
        let last = if lines == 0 { last + start.column as usize - 1 } else { last };
        (end.line as usize != start.line as usize + lines || end.column as usize != last)
            .then(|| format!("it ends at {}:{last}, not {}:{}", start.line as usize + lines, end.line, end.column))
    }

    /// Each page of the table, with its files.
    fn pages() -> impl Iterator<Item = (&'static str, &'static str, String, HashMap<&'static str, String>)> {
        STRUCTURES.iter().flat_map(|&(structure, holds)| {
            AROUND.iter().flat_map(move |around| {
                DIRECTIVES.iter().flat_map(move |&directive| {
                    HELD.iter().map(move |held| {
                        let lines = around.replace('$', &format!("include::{directive}"));
                        (structure, directive, format!(":away: gone\n:experimental:\n\n{}\n",holds.replace('$', &lines)), files(held))
                    })
                })
            })
        })
    }

    fn report(rows: usize, wrong: Vec<(String, String)>) {
        let mut kinds: std::collections::BTreeMap<String, (usize, String)> = std::collections::BTreeMap::new();
        for (kind, said) in wrong {
            kinds.entry(kind).or_insert((0, said)).0 += 1;
        }
        let said: Vec<String> = kinds.into_iter().map(|(kind, (count, first))| format!("{kind}: {count}, first\n    {first}")).collect();
        assert!(said.is_empty(), "of {rows} pages\n{}", said.join("\n"));
    }

    #[test]
    fn a_text_node_is_of_one_file() -> Result<(), Error> {
        let (mut rows, mut wrong) = (0, Vec::new());
        for (structure, directive, page, files) in pages() {
            rows += 1;
            let parsed = read(&page, &files)?;
            let (texts, lists) = texts(&parsed);
            // The same words with no include among them, so with nothing to cut.
            let flat = parsed.preprocessed_source().to_owned();
            if lists != self::texts(&read(&flat, &files)?).1 {
                wrong.push((format!("{structure}, the words are others"), format!("{page:?}\n    {lists:?}")));
            }
            for text in &texts {
                if let Some(said) = misplaced(text, &page, &files) {
                    wrong.push((
                        format!("{structure}, {directive}"),
                        format!("{page:?}\n    held {:?}\n    {:?}: {said}", files.get("held.adoc"), text.content),
                    ));
                }
            }
            let from_file = texts.iter().any(|text| text.location.start.file.is_some() || text.drawn.is_some());
            if !from_file {
                wrong.push((format!("{structure}, {directive}, no text of the file"), format!("{page:?}")));
            }
        }
        report(rows, wrong);
        Ok(())
    }

    #[test]
    fn html_of_two_files_stays_one_text_with_its_pieces() -> Result<(), Error> {
        for page in ["++++\n<b>\n$\n</b>\n++++", "say +++<b>\n$\n</b>+++ now"] {
            for held in ["<i>held", "<i>held\n</i>"] {
                let page = page.replace('$', "include::held.adoc[]");
                let files = files(held);
                let parsed = read(&page, &files)?;
                let mut raws = Vec::new();
                for field in parsed.document().content_occurrences() {
                    for node in field.content().inlines() {
                        if let InlineKind::Raw(raw) = node.kind() {
                            raws.push((
                                raw.text().to_owned(),
                                raw.pieces()
                                    .iter()
                                    .map(|piece| (piece.content.to_owned(), piece.location.start.file.is_some(), piece.location.start.line, piece.location.start.column))
                                    .collect::<Vec<_>>(),
                            ));
                        }
                    }
                }
                let column = if page.starts_with("say") { 8 } else { 1 };
                let line = if page.starts_with("say") { 1 } else { 2 };
                assert_eq!(
                    raws,
                    [(
                        format!("<b>\n{held}\n</b>"),
                        vec![
                            ("<b>\n".to_owned(), false, line, column),
                            (format!("{held}\n"), true, 1, 1),
                            ("</b>".to_owned(), false, line + 2, 1),
                        ]
                    )],
                    "{page:?}"
                );
            }
        }
        Ok(())
    }

    #[test]
    fn a_leveloffset_line_is_a_text_of_its_own() -> Result<(), Error> {
        let files = files("held");
        let parsed = read("page words\ninclude::held.adoc[leveloffset=+1]\n", &files)?;
        let said: Vec<_> = texts(&parsed)
            .0
            .into_iter()
            .map(|text| (text.content, text.location.is_unknown(), text.location.start.line, text.location.start.column))
            .collect();
        assert_eq!(
            said.iter().map(|(content, unknown, line, column)| (content.as_str(), *unknown, *line, *column)).collect::<Vec<_>>(),
            [("page words\n", false, 1, 1), (":leveloffset: +1", true, 0, 0), ("held", false, 1, 1)]
        );
        Ok(())
    }

    #[test]
    fn a_document_with_no_include_is_cut_nowhere() -> Result<(), Error> {
        let page = "----\none\nifdef::never[]\nthree\nendif::[]\n\\include::held.adoc[]\nfour\n----\n";
        let texts = texts(&read(page, &files("held"))?).0;
        assert_eq!(texts.iter().map(|text| text.content.as_str()).collect::<Vec<_>>(), ["one\ninclude::held.adoc[]\nfour"]);
        assert!(texts.iter().all(|text| text.drawn.is_none()));
        Ok(())
    }

    fn range(start: usize, end: usize) -> SourceRange {
        SourceRange {
            start_offset: start,
            end_offset: end,
            file: None,
            file_chain: Vec::new(),
            include_line: None,
            start_line: 1,
            source_start_offset: 0,
            column_shift: 0,
            stands_for: None,
        }
    }

    #[test]
    fn cross_file_endpoints_keep_independent_source_lines() {
        let input = "one\ntwo";
        let line_map = LineMap::new(input);
        let mut parent = range(0, 4);
        parent.start_line = 20;
        let mut included = range(4, input.len());
        included.start_line = 2;
        included.file_chain.push("part.adoc".into());
        let ranges = [parent, included];
        let remapper = Remapper::new(&ranges, input, &line_map);
        let mut location = Location {
            absolute_start: 0,
            absolute_end: input.len() - 1,
            start: line_map.offset_to_position(0, input),
            end: line_map.offset_to_position(input.len() - 1, input),
        };
        remapper.remap_one(&mut location);
        assert_eq!(location.start.line, 20);
        assert_eq!(location.end.line, 2);
        assert!(location.start.file.is_none());
        assert_eq!(
            location.end.file.as_deref().map(Vec::as_slice),
            Some(["part.adoc".to_string()].as_slice())
        );
    }

    /// The segment-cover lookup must resolve the same innermost (last-recorded)
    /// containing range as the original `iter().rev().find(contains)` scan, for nested,
    /// partially overlapping, and disjoint ranges alike.
    #[test]
    fn segment_cover_matches_linear_scan() {
        let raw = [
            range(0, 100),   // 0: outer
            range(10, 30),   // 1: nested in 0
            range(20, 25),   // 2: nested in 1
            range(50, 70),   // 3: sibling
            range(60, 110),  // 4: partial overlap with 3, extends past 0
            range(200, 210), // 5: disjoint
            range(40, 40),   // 6: zero-width (never contains)
        ];
        let mut boundaries: Vec<usize> = raw
            .iter()
            .flat_map(|r| [r.start_offset, r.end_offset])
            .collect();
        boundaries.sort_unstable();
        boundaries.dedup();
        let segment_cover = Remapper::build_segment_cover(&raw, &boundaries);
        let input = "x".repeat(220);
        let line_map = LineMap::new(&input);
        let remapper = Remapper::new(&raw, &input, &line_map);

        let last_segment = Cell::new(0);
        for abs in (0..220)
            .chain((0..220).rev())
            .chain((0..220).map(|offset| offset * 73 % 220))
            .flat_map(|offset| [offset, offset])
        {
            let got = covering_range_index(&boundaries, &segment_cover, abs, &last_segment);
            let expected = raw
                .iter()
                .enumerate()
                .rev()
                .find(|(_, r)| r.contains(abs))
                .map(|(index, _)| index);
            assert_eq!(got, expected, "offset {abs}");
            if got.is_none() {
                let mut location = Location {
                    absolute_start: abs,
                    absolute_end: input.len() - 1,
                    start: line_map.offset_to_position(abs, &input),
                    end: line_map.offset_to_position(input.len() - 1, &input),
                };
                let next = raw
                    .iter()
                    .filter(|range| {
                        range.start_offset < range.end_offset && range.start_offset >= abs
                    })
                    .map(|range| range.start_offset)
                    .min();
                assert_eq!(
                    remapper.source_start(&mut location),
                    next,
                    "next source at {abs}"
                );
                location.absolute_start = 0;
                let previous = raw
                    .iter()
                    .filter(|range| range.end_offset <= abs)
                    .map(|range| range.end_offset)
                    .max()
                    .map_or(abs, |end| end - 1);
                assert_eq!(
                    remapper.source_end(&mut location, abs),
                    previous,
                    "previous source at {abs}"
                );
            }
        }
    }

    #[test]
    fn generated_edges_keep_authored_unicode_endpoints() -> Result<(), Box<dyn std::error::Error>> {
        let input = "generated\nλ one.\ncontrol\nlast.\ntrailer";
        let start = input.find("λ one.").ok_or("missing first source")?;
        let last = input.find("last.").ok_or("missing last source")?;
        let mut first = range(start, start + "λ one.".len());
        first.start_line = 30;
        first.source_start_offset = 100;
        let mut final_range = range(last, last + "last.".len());
        final_range.start_line = 50;
        final_range.source_start_offset = 200;
        let ranges = [first, final_range];
        let line_map = LineMap::new(input);
        let remapper = Remapper::new(&ranges, input, &line_map);
        let mut location = Location {
            absolute_start: 0,
            absolute_end: input.len() - 1,
            start: line_map.offset_to_position(0, input),
            end: line_map.offset_to_position(input.len() - 1, input),
        };
        remapper.remap_one(&mut location);
        assert_eq!(
            (
                location.absolute_start,
                location.start.line,
                location.start.column
            ),
            (100, 30, 1)
        );
        assert_eq!(
            (
                location.absolute_end,
                location.end.line,
                location.end.column
            ),
            (204, 50, 5)
        );
        Ok(())
    }
}
