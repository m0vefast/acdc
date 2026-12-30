use std::sync::Arc;

use serde::{
    Serialize,
    ser::{SerializeMap, SerializeSeq, Serializer},
};

/// A range where a specific leveloffset value applies.
///
/// When include directives use `leveloffset=+N`, we track the byte ranges where
/// leveloffsets apply. The parser then queries these ranges to determine the effective
/// leveloffset at any given position.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct LeveloffsetRange {
    /// Byte offset where this leveloffset begins (inclusive).
    pub(crate) start_offset: usize,
    /// Byte offset where this leveloffset ends (exclusive).
    pub(crate) end_offset: usize,
    /// The leveloffset value to apply in this range.
    pub(crate) value: isize,
}

impl LeveloffsetRange {
    /// Create a new leveloffset range.
    #[must_use]
    pub(crate) fn new(start_offset: usize, end_offset: usize, value: isize) -> Self {
        Self {
            start_offset,
            end_offset,
            value,
        }
    }

    /// Check if a byte offset falls within this range.
    #[must_use]
    pub(crate) fn contains(&self, byte_offset: usize) -> bool {
        byte_offset >= self.start_offset && byte_offset < self.end_offset
    }
}

/// Find the effective leveloffset at a given byte offset.
///
/// Later ranges describe nested includes and take precedence over outer ranges.
#[must_use]
pub(crate) fn calculate_leveloffset_at(ranges: &[LeveloffsetRange], byte_offset: usize) -> isize {
    ranges
        .iter()
        .rev()
        .find(|range| range.contains(byte_offset))
        .map_or(0, |range| range.value)
}

/// Maps a byte range in the preprocessed output back to its source file and starting line.
///
/// When `include::` directives merge content into a single string, we track which byte
/// ranges came from which files. The parser queries these ranges to produce accurate
/// file names and line numbers in warnings and errors.
///
/// The two coordinate spaces and how a `SourceRange` bridges them:
///
/// ```text
/// PREPROCESSED BUFFER (parser coords)     ORIGIN FILE (ASG / diagnostics coords)
///   byte 7        13       19               byte 0      6
///        |        |        |                     |      |
///    ... inc 1\n  inc 2\n ...                inc 1\n inc 2\n
///        `---- this range ----'              `-l1-' `-l2-'
///        [start_offset, end_offset)          start_line = 1, source_start_offset = 0
///
/// preproc abs 13  ->  source_offset = source_start_offset + (abs - start_offset) = 6
///                     source_line   = start_line          + (preproc lines crossed) = 2
/// ```
///
/// So `start_offset`/`end_offset` locate the span in the preprocessed buffer, while
/// `start_line`/`source_start_offset` are its anchor in the origin file. The byte
/// mapping is [`source_offset`](Self::source_offset); the line mapping is
/// `LineMap::source_line` (one shared primitive for the remap and diagnostics).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SourceRange {
    /// Byte offset where this source range begins (inclusive), in the preprocessed buffer.
    pub(crate) start_offset: usize,
    /// Byte offset where this source range ends (exclusive), in the preprocessed buffer.
    pub(crate) end_offset: usize,
    /// The *resolved* path of the file this range came from, for diagnostics (so the
    /// CLI can open it to render a snippet). `None` for the primary input when it has
    /// no path (string/stdin), which still needs same-file line/offset remapping.
    pub(crate) file: Option<std::path::PathBuf>,
    /// The `include::` chain reaching this range — each element an include target *as
    /// written* in its directive, outermost first. Empty for primary-input content
    /// (the ASG omits the primary file). Feeds the per-`Position` ASG `file` array.
    pub(crate) file_chain: Vec<String>,
    /// The primary input's line of the outermost `include::` directive this range came
    /// through; `None` for primary-input content.
    pub(crate) include_line: Option<usize>,
    /// The line number (1-indexed) of the first line in this range within the source file.
    pub(crate) start_line: usize,
    /// The byte offset (in the *origin file*) of the first byte in this range. Combined
    /// with `start_offset`, this maps a preprocessed offset back to an original-file offset:
    /// `source_offset = source_start_offset + (preproc_offset - start_offset)`.
    pub(crate) source_start_offset: usize,
    /// Columns added (or removed, if negative) per line by an `include::[indent=N]`
    /// re-indent: `N − stripped_common_indent`, uniform across the block. The remap
    /// subtracts it to recover origin columns. `0` for untransformed ranges, whose
    /// preprocessed↔origin mapping is byte-for-byte (1:1); a non-zero shift marks the
    /// range as **not 1:1**, so its `source_offset` no longer recovers origin offsets.
    pub(crate) column_shift: isize,
    /// For text the preprocessor drew in place of a construct (an include not read,
    /// drawn as a link): the construct's line in the origin file and the drawn
    /// text. A drawn text that ends with the line as written (an include not read:
    /// a lead, then the directive) is at the line's bytes where it shows them and at
    /// the line's start in its lead; any other drawn text stands for the whole line.
    /// What follows the drawn text follows the line.
    pub(crate) stands_for: Option<StandsFor>,
}

/// The source line a drawn text stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StandsFor {
    bytes: usize,
    last_column: u32,
    drawn_bytes: usize,
    drawn_last_column: u32,
    /// The drawn text ends with the line as written.
    shows_line: bool,
    /// The line is an include directive, not an escaped one drawn without its backslash.
    directive: bool,
}

impl StandsFor {
    pub(crate) fn new(line: &str, drawn: &str) -> Self {
        let columns = |text: &str| u32::try_from(text.chars().count()).unwrap_or(u32::MAX);
        Self {
            bytes: line.len(),
            last_column: columns(line),
            drawn_bytes: drawn.len(),
            drawn_last_column: columns(drawn),
            shows_line: !line.is_empty() && drawn.ends_with(line),
            directive: true,
        }
    }

    /// An escaped directive's line, drawn without its backslash.
    pub(crate) fn escaped(line: &str) -> Self {
        Self { directive: false, ..Self::new(line, &line[1..]) }
    }

    /// The drawn bytes before the line shows, when it does.
    fn lead_bytes(&self) -> Option<usize> {
        self.shows_line.then(|| self.drawn_bytes - self.bytes)
    }

    /// The drawn columns before the line shows, when it does.
    fn lead_columns(&self) -> Option<u32> {
        self.shows_line
            .then(|| self.drawn_last_column - self.last_column)
    }
}

impl SourceRange {
    /// Check if a byte offset falls within this range.
    #[must_use]
    pub(crate) fn contains(&self, byte_offset: usize) -> bool {
        byte_offset >= self.start_offset && byte_offset < self.end_offset
    }

    /// Find the innermost range containing `offset`. Ranges are searched in
    /// reverse so a nested include (recorded after its parent) wins over the
    /// enclosing range.
    #[must_use]
    pub(crate) fn find_containing(ranges: &[SourceRange], offset: usize) -> Option<&SourceRange> {
        ranges.iter().rev().find(|r| r.contains(offset))
    }

    /// Preprocessed offsets where the byte before and the byte at the offset do
    /// not follow each other in the origin: a line the preprocessor dropped, an
    /// include's edge, text drawn in place of a construct. Sorted.
    #[must_use]
    pub(crate) fn gaps(ranges: &[SourceRange], len: usize) -> Vec<usize> {
        let origin = |offset: usize| {
            let range = Self::find_containing(ranges, offset);
            let drawn = range
                .filter(|range| range.stands_for.is_some())
                .map(std::ptr::from_ref);
            range.map_or((&[][..], offset, drawn), |range| {
                (
                    range.file_chain.as_slice(),
                    range.source_offset(offset),
                    drawn,
                )
            })
        };
        let mut gaps: Vec<usize> = ranges
            .iter()
            .flat_map(|range| [range.start_offset, range.end_offset])
            .filter(|&at| at > 0 && at < len)
            .filter(|&at| {
                let (before_file, before, before_drawn) = origin(at - 1);
                let (file, at, drawn) = origin(at);
                before_file != file || at != before + 1 || before_drawn != drawn
            })
            .chain(ranges.iter().filter_map(|range| {
                range
                    .stands_for
                    .map(|line| range.start_offset + line.drawn_bytes)
                    .filter(|&at| at < len)
            }))
            .collect();
        gaps.sort_unstable();
        gaps.dedup();
        gaps
    }

    /// The preprocessed bytes of the text drawn in place of an include directive: where it
    /// starts, where the directive as written starts in it (its end when it does not show),
    /// and where it ends.
    #[must_use]
    pub(crate) fn drawn_directive(&self) -> Option<(usize, usize, usize)> {
        let line = self.stands_for.filter(|line| line.directive)?;
        let lead = line.lead_bytes().unwrap_or(line.drawn_bytes);
        Some((self.start_offset, self.start_offset + lead, self.start_offset + line.drawn_bytes))
    }

    /// Whether `from..=to` reads part of the text drawn in place of a construct but not all
    /// of it: a piece a separator cut from it, which no edit of its own can stand for.
    #[must_use]
    pub(crate) fn cuts_drawn(&self, from: usize, to: usize) -> bool {
        self.stands_for.is_some_and(|line| {
            let drawn_end = self.start_offset + line.drawn_bytes;
            from < drawn_end && to >= self.start_offset && (from > self.start_offset || to + 1 < drawn_end)
        })
    }

    /// For a span lying wholly inside text drawn in place of a construct, the
    /// construct's line: its first and last byte offsets and columns. A span wholly
    /// inside the lead of a drawn text that shows its line holds none of the line's
    /// bytes: nothing, at the line's start (its end before it, at column 0).
    #[must_use]
    pub(crate) fn drawn_construct(
        &self,
        start: usize,
        end: usize,
    ) -> Option<((usize, u32), (usize, u32))> {
        let line = self.stands_for?;
        if let Some(lead) = line.lead_bytes() {
            return (start >= self.start_offset
                && end < self.start_offset + lead
                && self.source_start_offset > 0)
                .then(|| {
                    (
                        (self.source_start_offset, 1),
                        (self.source_start_offset - 1, 0),
                    )
                });
        }
        let drawn_end = self.start_offset + line.drawn_bytes;
        (start >= self.start_offset && end < drawn_end).then(|| {
            (
                (self.source_start_offset, 1),
                (
                    self.source_start_offset + line.bytes.saturating_sub(1),
                    line.last_column.max(1),
                ),
            )
        })
    }

    /// Original-file byte offset for a preprocessed `offset` inside this range.
    #[must_use]
    pub(crate) fn source_offset(&self, offset: usize) -> usize {
        let within = offset.saturating_sub(self.start_offset);
        let within = self.stands_for.map_or(within, |line| {
            if within >= line.drawn_bytes {
                line.bytes + (within - line.drawn_bytes)
            } else if let Some(lead) = line.lead_bytes() {
                within.saturating_sub(lead)
            } else if within + 1 == line.drawn_bytes {
                line.bytes.saturating_sub(1)
            } else {
                within.min(line.bytes.saturating_sub(1))
            }
        });
        self.source_start_offset + within
    }

    /// The origin column for a preprocessed `column` inside this range.
    #[must_use]
    pub(crate) fn source_column(&self, column: u32) -> u32 {
        self.stands_for.map_or(column, |line| {
            if column > line.drawn_last_column {
                line.last_column + (column - line.drawn_last_column)
            } else if let Some(lead) = line.lead_columns() {
                column.saturating_sub(lead).max(1)
            } else if column == line.drawn_last_column {
                line.last_column.max(1)
            } else {
                column.min(line.last_column.max(1))
            }
        })
    }
}

/// A `Location` represents a location in a document.
///
/// After parsing, line and column positions refer to the original source, including
/// content from nested and partial includes. Each [`Position`] carries its own include
/// chain in `file`; primary-input positions use `None`.
///
/// Byte offsets normally refer to each endpoint's original file. Reindented includes
/// are an exception: their byte offsets remain in preprocessed coordinates. Use the
/// line and column to locate that content in its original file.
///
/// A span can cross files. [`Self::byte_len`] returns `None` in that case because the
/// offsets use different coordinate spaces. JSON contains line, column, and include
/// chain only; it omits byte offsets.
///
/// The default value represents unavailable source coordinates. Its zeroes do not
/// identify a source line.
#[derive(Debug, Default, Clone, Hash, Eq, PartialEq)]
#[non_exhaustive]
pub struct Location {
    /// The absolute start position of the location.
    pub absolute_start: usize,
    /// The absolute end position of the location.
    pub absolute_end: usize,

    /// The start position of the location.
    pub start: Position,
    /// The end position of the location.
    pub end: Position,
}

impl Location {
    /// Where `part`, a slice of `text`, is written, when this one-line location holds
    /// exactly the bytes of `text`; `None` otherwise (text a substitution produced).
    pub(crate) fn of_part(&self, text: &str, part: &str) -> Option<Location> {
        let from = (part.as_ptr() as usize).checked_sub(text.as_ptr() as usize)?;
        let to = from.checked_add(part.len()).filter(|&to| to <= text.len() && !part.is_empty())?;
        let last_at = self.absolute_end.checked_sub(self.absolute_start)?;
        let written = last_at + text.get(last_at..)?.chars().next()?.len_utf8();
        if written != text.len() || self.start.line != self.end.line {
            return None;
        }
        let column = |bytes: usize| self.start.column + u32::try_from(text[..bytes].chars().count()).unwrap_or(u32::MAX);
        let tail = text[from..to].chars().next_back()?.len_utf8();
        Some(Location {
            absolute_start: self.absolute_start + from,
            absolute_end: self.absolute_start + to - tail,
            start: Position { column: column(from), ..self.start.clone() },
            end: Position { column: column(to - tail), ..self.end.clone() },
        })
    }

    /// Whether this is the default value with no recorded source coordinates.
    /// Partially supplied coordinates remain visible for validation.
    #[must_use]
    pub fn is_unknown(&self) -> bool {
        self == &Self::default()
    }

    /// A zero-width location at a single `position` (`start == end`), used for
    /// point diagnostics that only know a line/column. Byte offsets are `0`.
    #[must_use]
    pub fn point(position: Position) -> Self {
        Self {
            absolute_start: 0,
            absolute_end: 0,
            start: position.clone(),
            end: position,
        }
    }

    /// Byte length of this location (`absolute_end - absolute_start + 1`, end inclusive),
    /// but **only when both boundaries are in the same file** (`start.file == end.file`).
    ///
    /// Returns `None` for a span that crosses a file boundary: its `absolute_start` and
    /// `absolute_end` live in different files' coordinate spaces, so subtracting them is
    /// meaningless. Prefer this over subtracting `absolute_*` directly — it can't silently
    /// produce a garbage length across files. For a cross-file span, locate each endpoint
    /// via its own `file`/line instead.
    #[must_use]
    pub fn byte_len(&self) -> Option<usize> {
        (self.start.file == self.end.file).then(|| {
            self.absolute_end
                .saturating_sub(self.absolute_start)
                .saturating_add(1)
        })
    }

    /// Validates that this location satisfies all invariants.
    ///
    /// Checks:
    /// - `absolute_start <= absolute_end` (valid range)
    /// - `absolute_end <= input.len()` (within bounds)
    /// - Both offsets are on UTF-8 character boundaries
    ///
    /// # Errors
    /// Returned as strings for easier debugging.
    pub fn validate(&self, input: &str) -> Result<(), String> {
        // Check range validity using the canonical byte offsets
        if self.absolute_start > self.absolute_end {
            return Err(format!(
                "Invalid range: start {} > end {}",
                self.absolute_start, self.absolute_end
            ));
        }

        // Check bounds
        if self.absolute_end > input.len() {
            return Err(format!(
                "End offset {} exceeds input length {}",
                self.absolute_end,
                input.len()
            ));
        }

        // Check UTF-8 boundaries on the canonical offsets
        if !input.is_char_boundary(self.absolute_start) {
            return Err(format!(
                "Start offset {} not on UTF-8 boundary",
                self.absolute_start
            ));
        }

        if !input.is_char_boundary(self.absolute_end) {
            return Err(format!(
                "End offset {} not on UTF-8 boundary",
                self.absolute_end
            ));
        }

        Ok(())
    }
}

// We serialize `Location` into the ASG format: a two-element sequence of location
// boundaries, `[start, end]`. Each boundary is a [`Position`] (`{ line, col }` plus an
// optional `file`). See the official schema's `locationBoundary` definition:
// https://gitlab.eclipse.org/eclipse/asciidoc-lang/asciidoc-lang/-/blob/main/asg/schema.json
impl Serialize for Location {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let mut state = serializer.serialize_seq(Some(2))?;
        state.serialize_element(&self.start)?;
        state.serialize_element(&self.end)?;
        state.end()
    }
}

impl std::fmt::Display for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "location.start({}), location.end({})",
            self.start, self.end
        )
    }
}

/// A `Position` represents a human-readable position in a document — one ASG
/// `locationBoundary`. For byte offsets, use `Location.absolute_start` /
/// `Location.absolute_end`.
///
/// Equality and hashing cover **all three** fields, `file` included: two positions at
/// the same line/column but reached through different `include::` chains — or one from
/// the primary input (`file: None`) versus one from an included file — are *not* equal.
/// This is deliberate: a line/column is only a unique location together with its file.
#[derive(Debug, Default, Clone, Hash, Eq, PartialEq)]
#[non_exhaustive]
pub struct Position {
    /// The line number of the position (1-indexed).
    pub line: u32,
    /// The column number of the position (1-indexed, counted as Unicode scalar values).
    pub column: u32,
    /// The `include::` chain this position's content came through, outermost target
    /// first and the file directly containing the content last — each element the
    /// include target *as written* in its directive (e.g. `["a.adoc", "b.adoc"]` for
    /// content in `b.adoc` included by `a.adoc`). `None` for content from the primary
    /// input, which the ASG omits. Shared (`Arc`) across all positions reached through
    /// the same chain, so the field stays a thin 8-byte pointer.
    pub file: Option<Arc<Vec<String>>>,
    /// For content an `include::` brought in: the line of the primary input holding the
    /// outermost directive it came through, the line it stands on there. `None` for
    /// content of the primary input. Not part of the ASG ([`with_include_lines`]).
    pub include_line: Option<u32>,
}

thread_local! {
    static INCLUDE_LINES: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether what the ASG does not say of included content is serialized ([`with_include_lines`]).
pub(crate) fn tells_include_lines() -> bool {
    INCLUDE_LINES.with(std::cell::Cell::get)
}

/// Run `f` with what the ASG itself does not have serialized: each position of included
/// content's `includeLine` ([`Position::include_line`]), the `drawn` (`[words, own]`) of a
/// text drawn for an include line ([`crate::DrawnLine`]), and the `pieces` of a raw text read
/// from more than one place ([`crate::RawPiece`]).
pub fn with_include_lines<T>(f: impl FnOnce() -> T) -> T {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            INCLUDE_LINES.with(|on| on.set(self.0));
        }
    }
    let _restore = Restore(INCLUDE_LINES.with(|on| on.replace(true)));
    f()
}

impl Position {
    /// A position at `line`/`column` with no originating file (primary input).
    #[must_use]
    pub fn new(line: u32, column: u32) -> Self {
        Self {
            line,
            column,
            file: None,
            include_line: None,
        }
    }

    /// A position from `usize` `line`/`column`, saturating at `u32::MAX` (neither can
    /// realistically exceed it). For callers that already hold `u32` — the hot parse
    /// and diagnostic paths — prefer the lossless [`new`](Self::new). The named
    /// arguments here guard against accidentally transposing line and column at the
    /// many `usize`-scanning call sites (preprocessor line counters, byte indices).
    #[must_use]
    pub fn from_line_col(line: usize, column: usize) -> Self {
        Self {
            line: u32::try_from(line).unwrap_or(u32::MAX),
            column: u32::try_from(column).unwrap_or(u32::MAX),
            file: None,
            include_line: None,
        }
    }
}

impl std::fmt::Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "line: {}, column: {}", self.line, self.column)
    }
}

// Serialize a `Position` as an ASG `locationBoundary`: `{ line, col }` plus an
// optional `file` — the `include::` chain (array of targets as written) — present
// only for `include::`d content (the primary input has no `file`).
impl Serialize for Position {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        let chain = self.file.as_deref().filter(|c| !c.is_empty());
        let include_line = self.include_line.filter(|_| chain.is_some() && tells_include_lines());
        let len = 2 + usize::from(chain.is_some()) + usize::from(include_line.is_some());
        let mut map = serializer.serialize_map(Some(len))?;
        map.serialize_entry("line", &self.line)?;
        map.serialize_entry("col", &self.column)?;
        if let Some(chain) = chain {
            map.serialize_entry("file", chain)?;
        }
        if let Some(line) = include_line {
            map.serialize_entry("includeLine", &line)?;
        }
        map.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loc(chain: &[&str]) -> Location {
        let file = (!chain.is_empty())
            .then(|| Arc::new(chain.iter().map(|s| (*s).to_string()).collect::<Vec<_>>()));
        Location {
            absolute_start: 0,
            absolute_end: 1,
            start: Position {
                line: 1,
                column: 2,
                file: file.clone(),
                include_line: None,
            },
            end: Position {
                line: 3,
                column: 4,
                file,
                include_line: None,
            },
        }
    }

    #[test]
    fn serializes_two_boundaries_without_file_when_primary() -> Result<(), serde_json::Error> {
        let json = serde_json::to_value(loc(&[]))?;
        assert_eq!(
            json,
            serde_json::json!([{ "line": 1, "col": 2 }, { "line": 3, "col": 4 }])
        );
        Ok(())
    }

    #[test]
    fn serializes_file_as_include_chain_on_each_boundary() -> Result<(), serde_json::Error> {
        let json = serde_json::to_value(loc(&["a.adoc", "chapters/b.adoc"]))?;
        assert_eq!(
            json,
            serde_json::json!([
                { "line": 1, "col": 2, "file": ["a.adoc", "chapters/b.adoc"] },
                { "line": 3, "col": 4, "file": ["a.adoc", "chapters/b.adoc"] }
            ])
        );
        Ok(())
    }

    #[test]
    fn position_equality_is_provenance_aware() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        fn hash(p: &Position) -> u64 {
            let mut h = DefaultHasher::new();
            p.hash(&mut h);
            h.finish()
        }
        // A position at line 1, col 1 reached via `chain` (empty == primary input).
        let pos = |chain: &[&str]| {
            let mut p = Position::new(1, 1);
            if !chain.is_empty() {
                p.file = Some(Arc::new(
                    chain.iter().map(|s| (*s).to_string()).collect::<Vec<_>>(),
                ));
            }
            p
        };

        let primary = pos(&[]);
        let included = pos(&["inc.adoc"]);

        // Same line/col, different (or absent) chain => not equal, and hash differs.
        assert_ne!(primary, included, "primary input vs included differ");
        assert_ne!(
            included,
            pos(&["other.adoc"]),
            "different include chains differ"
        );
        assert_ne!(hash(&primary), hash(&included));

        // Same line/col and same chain => equal (and equal hash, required by Eq + Hash).
        assert_eq!(included, pos(&["inc.adoc"]));
        assert_eq!(hash(&included), hash(&pos(&["inc.adoc"])));
    }

    #[test]
    fn byte_len_only_within_a_single_file() {
        let chain = |c: &[&str]| Arc::new(c.iter().map(|s| (*s).to_string()).collect::<Vec<_>>());

        // Same file (both primary): inclusive length is end - start + 1.
        let same = Location {
            absolute_start: 10,
            absolute_end: 19,
            start: Position::new(1, 1),
            end: Position::new(1, 10),
        };
        assert_eq!(same.byte_len(), Some(10));

        // Cross-file: the offsets are in different files' spaces, so there is no span.
        let mut start = Position::new(1, 1);
        start.file = Some(chain(&["a.adoc"]));
        let mut end = Position::new(5, 1);
        end.file = Some(chain(&["b.adoc"]));
        let cross = Location {
            absolute_start: 10,
            absolute_end: 400,
            start,
            end,
        };
        assert_eq!(cross.byte_len(), None);
    }
}
