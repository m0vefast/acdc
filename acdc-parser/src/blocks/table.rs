use crate::{ColumnStyle, HorizontalAlignment, Table, VerticalAlignment};

/// The most cells a table may hold: the cells written and the ones its numbers (`cols`, `k*`,
/// a span, a copy count) ask for, together. Rows and columns have no bound of their own.
pub(crate) const MAX_TABLE_CELLS: usize = 100_000;

/// A CSV, TSV or DSV field: `[from, to)` the field whole, from the separator (or line start)
/// before it to the separator (or line end) after it; `[text_from, text_to)` the field stripped
/// as asciidoctor strips it, its quotes included; `quoted` when a quote opens and closes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LineField {
    pub(crate) from: usize,
    pub(crate) to: usize,
    pub(crate) text_from: usize,
    pub(crate) text_to: usize,
    pub(crate) quoted: bool,
}

/// A cell part with its unescaped content and original start position.
struct CellPart {
    /// Unescaped content (e.g., `\|` becomes `|`)
    content: String,
    /// Start position in the original line
    start: usize,
    /// Content offsets each preceded by one source byte the splitter removed.
    removed: Vec<usize>,
    /// The CSV field the part was read from.
    field: Option<LineField>,
}

impl CellPart {
    fn plain(content: String, start: usize) -> Self {
        Self {
            content,
            start,
            removed: Vec::new(),
            field: None,
        }
    }
}

/// Trim `kept`, a prefix of a part's content whose first byte stands at
/// `part_source`, into a cell; its removals move with the trimmed content.
fn trimmed_cell(
    kept: &str,
    removed: &[usize],
    part_source: usize,
    start: Option<usize>,
    spec: CellSpecifier,
    spec_start: Option<usize>,
) -> ParsedCell {
    let leading = kept.len() - kept.trim_start_matches(crate::is_ruby_space).len();
    let content = kept.trim_matches(crate::is_ruby_space);
    // asciidoctor `Table::Cell` literal: `rstrip`, then drop leading line feeds only.
    let lead = if content.is_empty() {
        0
    } else {
        kept[..leading].trim_start_matches('\n').len()
    };
    // An empty cell stands right after the byte that opens it, never past the blanks it holds.
    let content_start = if content.is_empty() {
        part_source
    } else {
        part_source + leading + removed.iter().take_while(|&&at| at < leading).count()
    };
    let removed: Vec<usize> = removed
        .iter()
        .filter(|&&at| at >= leading && at < leading + content.len())
        .map(|at| at - leading)
        .collect();
    let end = match content.len().checked_sub(1) {
        Some(last) => content_start + last + removed.iter().take_while(|&&at| at <= last).count(),
        None => content_start,
    };
    let start = start.unwrap_or(content_start);
    ParsedCell {
        content: content.to_string(),
        start,
        spec_start: spec_start.unwrap_or(start),
        content_start,
        end,
        escaped: removed.clone(),
        removed,
        spec,
        lead,
        taken_spec: None,
        field: None,
    }
}

/// Split `text` at each separator a backslash does not escape (asciidoctor `match_delimiter`,
/// `skip_past_escaped_delimiter`), with each part's byte positions.
///
/// With `line_start` (PSV), a line opening with the separator is split after its first
/// character only, the rest of the separator is text (`parse_table`: `line.slice 1, line.length`).
fn split_escaped(text: &str, separator: &str, line_start: bool) -> Vec<CellPart> {
    let mut parts = Vec::new();
    let mut current = CellPart::plain(String::new(), 0);
    if separator.is_empty() {
        current.content.push_str(text);
        return vec![current];
    }
    let mut line_from = 0;
    while line_from < text.len() {
        let line_end = text[line_from..].find('\n').map_or(text.len(), |n| line_from + n);
        let mut at = line_from;
        if line_start && text[line_from..line_end].starts_with(separator) {
            at += separator.chars().next().map_or(1, char::len_utf8);
            parts.push(std::mem::replace(&mut current, CellPart::plain(String::new(), at)));
        }
        while let Some(found) = text[at..line_end].find(separator).map(|n| at + n) {
            let before = &text[at..found];
            if let Some(kept) = before.strip_suffix('\\') {
                current.content.push_str(kept);
                current.removed.push(current.content.len());
                current.content.push_str(separator);
            } else {
                current.content.push_str(before);
                let next = CellPart::plain(String::new(), found + separator.len());
                parts.push(std::mem::replace(&mut current, next));
            }
            at = found + separator.len();
        }
        let next_line = (line_end + 1).min(text.len());
        current.content.push_str(&text[at..next_line]);
        line_from = next_line;
    }
    parts.push(current);
    parts
}

/// The bytes of the separator that ends at `end`: all of it, or its first character where it
/// opened a line (`split_escaped`'s `line_start`).
fn separator_width(text: &str, end: usize, separator: &str) -> usize {
    if text[..end].ends_with(separator) {
        separator.len()
    } else {
        separator.chars().next().map_or(1, char::len_utf8)
    }
}

/// Split a single line into cell parts for line-per-row formats (DSV, TSV, or a
/// custom multi-character separator). Single-character separators honor `\`
/// escapes; multi-character separators are matched literally.
fn split_row_line(line: &str, separator: &str) -> Vec<CellPart> {
    match separator.chars().next() {
        Some(_) if separator.len() == 1 => split_escaped(line, separator, false),
        Some(_) => split_multi_char(line, separator),
        None => vec![CellPart::plain(line.to_string(), 0)],
    }
}

/// Split by a multi-character separator (no escape handling).
fn split_multi_char(line: &str, separator: &str) -> Vec<CellPart> {
    let mut parts = Vec::new();
    let mut last_end = 0;
    for (idx, _) in line.match_indices(separator) {
        parts.push(CellPart::plain(
            line.get(last_end..idx).unwrap_or("").to_string(),
            last_end,
        ));
        last_end = idx + separator.len();
    }
    parts.push(CellPart::plain(
        line.get(last_end..).unwrap_or("").to_string(),
        last_end,
    ));
    parts
}

/// Read a CSV-style table body (CSV `,`, TSV `\t`) as asciidoctor does (`Parser.parse_table`,
/// its `csv` branch): a line is cut at each delimiter unless the cell so far holds an unclosed
/// quote (`has_unclosed_quote`); a line with no delimiter left closes its cell unless a quote is
/// still open; blank lines between closed cells are skipped. Lines are read right-stripped, as
/// asciidoctor's reader prepares them. One record per line its last cell closes on.
fn parse_csv_table(text: &str, base_offset: usize, delimiter: u8, unclosed_quotes: &mut Vec<usize>) -> Vec<Vec<CellPart>> {
    let bytes = text.as_bytes();
    let blank = |i: usize| bytes.get(i).is_some_and(|&b| crate::is_ruby_space(char::from(b)));
    let mut rows = Vec::new();
    let mut record = Vec::new();
    // The cell being read: its bytes, each byte's offset in `text`, and where it starts.
    let mut buf: Vec<u8> = Vec::new();
    let mut at: Vec<usize> = Vec::new();
    let mut from = 0;
    // asciidoctor `cell_open?`: set only by an unclosed quote at a line's end.
    let mut cell_open = false;
    let mut line_from = 0;
    while line_from < bytes.len() {
        let line_end = bytes.iter().skip(line_from).position(|&b| b == b'\n').map_or(bytes.len(), |n| line_from + n);
        let mut end = line_end;
        while end > line_from && blank(end - 1) {
            end -= 1;
        }
        if end == line_from && !cell_open {
            line_from = line_end + 1;
            continue;
        }
        if buf.is_empty() {
            from = line_from;
        }
        let mut pos = line_from;
        loop {
            let found = bytes.iter().take(end).skip(pos).position(|&b| b == delimiter).map(|n| pos + n);
            for (i, &b) in bytes.iter().enumerate().take(found.unwrap_or(end)).skip(pos) {
                buf.push(b);
                at.push(i);
            }
            let Some(found) = found else {
                // A line ending in a delimiter reaches here with nothing left: its last cell is
                // empty (asciidoctor issue #1106).
                buf.push(b'\n');
                at.push(line_end);
                cell_open = has_unclosed_quote(&buf);
                if !cell_open {
                    let to = if bytes.get(line_end.wrapping_sub(1)) == Some(&b'\r') && line_end > line_from { line_end - 1 } else { line_end };
                    record.push(csv_cell(&buf, &at, from, to, base_offset, unclosed_quotes));
                    buf.clear();
                    at.clear();
                    rows.push(std::mem::take(&mut record));
                }
                break;
            };
            pos = found + 1;
            if has_unclosed_quote(&buf) {
                buf.push(delimiter);
                at.push(found);
                if pos == end {
                    break;
                }
                continue;
            }
            record.push(csv_cell(&buf, &at, from, found, base_offset, unclosed_quotes));
            buf.clear();
            at.clear();
            cell_open = false;
            from = pos;
        }
        line_from = line_end + 1;
    }
    if !buf.is_empty() {
        let to = at.last().copied().unwrap_or(from);
        record.push(csv_cell(&buf, &at, from, to, base_offset, unclosed_quotes));
    }
    if !record.is_empty() {
        rows.push(record);
    }
    rows
}

/// Ruby `strip` over `buf[lo..hi]`: the bounds with the blanks at both ends left out.
fn ruby_strip(buf: &[u8], mut lo: usize, mut hi: usize) -> (usize, usize) {
    let blank = |i: usize| buf.get(i).is_some_and(|&b| crate::is_ruby_space(char::from(b)));
    while lo < hi && blank(lo) {
        lo += 1;
    }
    while hi > lo && blank(hi - 1) {
        hi -= 1;
    }
    (lo, hi)
}

/// asciidoctor `buffer_has_unclosed_quotes?`, judged on the stripped text of the cell so far.
fn has_unclosed_quote(buf: &[u8]) -> bool {
    let (lo, hi) = ruby_strip(buf, 0, buf.len());
    let record = buf.get(lo..hi).unwrap_or_default();
    if record == b"\"" {
        return true;
    }
    if !record.starts_with(b"\"") {
        return false;
    }
    let trailing = record.ends_with(b"\"");
    if (trailing && record.ends_with(b"\"\"")) || record.starts_with(b"\"\"") {
        let mut rest = Vec::with_capacity(record.len());
        let mut i = 0;
        while let Some(&b) = record.get(i) {
            if b == b'"' && record.get(i + 1) == Some(&b'"') {
                i += 2;
            } else {
                rest.push(b);
                i += 1;
            }
        }
        rest.starts_with(b"\"") && !rest.ends_with(b"\"")
    } else {
        !trailing
    }
}

/// One CSV cell as asciidoctor closes it (`Table::ParserContext#close_cell`): stripped; a text
/// opening and closing with a quote unquoted and stripped again, a lone quote read as an empty
/// cell; runs of quotes squeezed to one. `at` holds each byte's offset in the body, `from` where
/// the cell's text starts: an empty cell stands there, or right after its opening quote. A lone
/// quote's place goes to `unclosed_quotes`. The field runs `[from, to)`.
fn csv_cell(buf: &[u8], at: &[usize], from: usize, to: usize, base_offset: usize, unclosed_quotes: &mut Vec<usize>) -> CellPart {
    let (mut lo, mut hi) = ruby_strip(buf, 0, buf.len());
    let mut empty_at = from;
    let text = buf.get(lo..hi).unwrap_or_default();
    let (text_from, text_to) = match (at.get(lo), hi.checked_sub(1).and_then(|h| at.get(h))) {
        (Some(&a), Some(&b)) if lo < hi => (a, b + 1),
        _ => (from, from),
    };
    let field = Some(LineField {
        from: base_offset + from,
        to: base_offset + to,
        text_from: base_offset + text_from,
        text_to: base_offset + text_to,
        quoted: text.len() >= 2 && text.starts_with(b"\"") && text.ends_with(b"\""),
    });
    if text == b"\"" {
        unclosed_quotes.push(base_offset + at.get(lo).copied().unwrap_or(from));
        hi = lo;
    } else if text.starts_with(b"\"") && text.ends_with(b"\"") {
        empty_at = at.get(lo).map_or(from, |&p| p + 1);
        (lo, hi) = ruby_strip(buf, lo + 1, hi - 1);
    }
    let mut content = Vec::new();
    // Each content byte's source bytes, first to last: a run of quotes squeezed to one is the
    // whole run, the bytes before its last removed (`CellPart::removed`).
    let mut kept: Vec<(usize, usize)> = Vec::new();
    for (&b, &p) in buf.iter().zip(at).take(hi).skip(lo) {
        if b == b'"' && content.last() == Some(&b'"') {
            if let Some(last) = kept.last_mut() {
                last.1 = p;
            }
            continue;
        }
        content.push(b);
        kept.push((p, p));
    }
    let Some(&(first, first_end)) = kept.first() else {
        return CellPart { field, ..CellPart::plain(String::new(), base_offset + empty_at) };
    };
    let mut removed = vec![0; first_end - first];
    for (j, pair) in kept.windows(2).enumerate() {
        if let [(_, a), (_, b)] = *pair {
            removed.extend(std::iter::repeat_n(j + 1, b.saturating_sub(a + 1)));
        }
    }
    CellPart { content: String::from_utf8_lossy(&content).into_owned(), start: base_offset + first, removed, field }
}

/// How a table body is read (asciidoctor `Table::ParserContext`). The separator
/// only names the delimiter; it never changes the format.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TableFormat {
    /// A stream of cells with specifiers, filled into rows by column count.
    Psv,
    /// asciidoctor's CSV quoting (`parse_csv_table`), cells filled into rows by column count
    /// (also TSV).
    Csv,
    /// One row per line, no quoting, no specifiers.
    Dsv,
}

/// Represents a parsed cell specifier with span, alignment, and style information.
///
/// In `AsciiDoc`, cell specifiers appear before the cell separator with format:
/// `[colspan][.rowspan][op][halign][valign][style]|`. Alignment without a span
/// can appear directly before the style and separator.
///
/// Examples:
/// - `2+|content` → colspan=2
/// - `.3+|content` → rowspan=3
/// - `2.3+|content` → colspan=2, rowspan=3
/// - `2+^.>s|content` → center, bottom, colspan=2, strong style
/// - `3*|content` → duplicate cell 3 times
#[derive(Debug, Clone, Copy)]
pub(crate) struct CellSpecifier {
    pub(crate) colspan: usize,
    pub(crate) rowspan: usize,
    pub(crate) halign: Option<HorizontalAlignment>,
    pub(crate) valign: Option<VerticalAlignment>,
    pub(crate) style: Option<ColumnStyle>,
    /// If true, this is a duplication specifier (`*`) rather than a span (`+`).
    pub(crate) is_duplication: bool,
    /// For duplication, this is the count (e.g., `3*` means 3 copies).
    pub(crate) duplication_count: usize,
}

impl Default for CellSpecifier {
    fn default() -> Self {
        Self {
            colspan: 1,
            rowspan: 1,
            halign: None,
            valign: None,
            style: None,
            is_duplication: false,
            duplication_count: 1,
        }
    }
}

/// Parse a single style letter into a `ColumnStyle`.
fn parse_style_byte(byte: u8) -> Option<ColumnStyle> {
    match byte {
        b'a' => Some(ColumnStyle::AsciiDoc),
        b'd' => Some(ColumnStyle::Default),
        b'e' => Some(ColumnStyle::Emphasis),
        b'h' => Some(ColumnStyle::Header),
        b'l' => Some(ColumnStyle::Literal),
        b'm' => Some(ColumnStyle::Monospace),
        b's' => Some(ColumnStyle::Strong),
        _ => None,
    }
}

/// The style slot takes any lowercase letter; only a known one sets a style
/// (`CellSpecEndRx` `([a-z])?$`, `Parser.parse_cellspec`).
fn style_slot(bytes: &[u8], pos: usize) -> (Option<ColumnStyle>, usize) {
    match bytes.get(pos) {
        Some(&b) if b.is_ascii_lowercase() => (parse_style_byte(b), pos + 1),
        _ => (None, pos),
    }
}

impl CellSpecifier {
    /// Parse a cell specifier from the beginning of cell content.
    ///
    /// Returns the specifier and the offset where actual content begins. A
    /// specifier is only ever recognized as the line-leading token before a
    /// cell delimiter, so style-only specifiers (e.g. `s|` for strong) are
    /// always accepted here.
    /// Full pattern: `[colspan][.rowspan][+|*][halign][valign][style]`
    ///
    /// Examples:
    /// - `"2+rest"` → colspan=2
    /// - `".3+rest"` → rowspan=3
    /// - `"2.3+rest"` → colspan=2, rowspan=3
    /// - `"2+^.>srest"` → center, bottom, colspan=2, strong style
    /// - `"3*rest"` → `duplication_count`=3
    /// - `"plain"` → defaults (no specifier found)
    #[must_use]
    fn parse(content: &str) -> (Self, usize) {
        let bytes = content.as_bytes();
        let mut pos = 0;

        // Parse optional alignment markers
        let (halign, valign, align_end) = Self::parse_alignments(bytes, pos);
        pos = align_end;

        // Parse optional `colspan` (digits)
        let (colspan, colspan_end) = Self::parse_number(content, bytes, pos);
        pos = colspan_end;

        // Parse optional `rowspan` (dot followed by digits)
        let (rowspan, rowspan_end) = Self::parse_rowspan(content, bytes, pos);
        pos = rowspan_end;

        // Check for operator and build result
        Self::build(bytes, pos, colspan, rowspan, halign, valign)
    }

    /// Parse alignment markers at the current position.
    /// Returns `(halign, valign, new_position)`.
    fn parse_alignments(
        bytes: &[u8],
        mut pos: usize,
    ) -> (
        Option<HorizontalAlignment>,
        Option<VerticalAlignment>,
        usize,
    ) {
        let mut halign: Option<HorizontalAlignment> = None;
        let mut valign: Option<VerticalAlignment> = None;

        loop {
            match bytes.get(pos) {
                Some(b'<') => {
                    halign = Some(HorizontalAlignment::Left);
                    pos += 1;
                }
                Some(b'^') => {
                    halign = Some(HorizontalAlignment::Center);
                    pos += 1;
                }
                Some(b'>') => {
                    halign = Some(HorizontalAlignment::Right);
                    pos += 1;
                }
                Some(b'.') => {
                    // Could be vertical alignment (.< .^ .>) or rowspan (.N)
                    match bytes.get(pos + 1) {
                        Some(b'<') => {
                            valign = Some(VerticalAlignment::Top);
                            pos += 2;
                        }
                        Some(b'^') => {
                            valign = Some(VerticalAlignment::Middle);
                            pos += 2;
                        }
                        Some(b'>') => {
                            valign = Some(VerticalAlignment::Bottom);
                            pos += 2;
                        }
                        _ => break, // Not vertical alignment, might be rowspan
                    }
                }
                _ => break,
            }
        }

        (halign, valign, pos)
    }

    /// Parse a number (for colspan) at the current position.
    /// Returns `(parsed_value, new_position)`.
    fn parse_number(content: &str, bytes: &[u8], mut pos: usize) -> (Option<usize>, usize) {
        let start = pos;
        while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        let value = if pos > start {
            content
                .get(start..pos)
                .and_then(|s| s.parse::<usize>().ok())
        } else {
            None
        };
        (value, pos)
    }

    /// Parse `rowspan` (dot followed by digits) at the current position.
    /// Returns `(parsed_value, new_position)`.
    fn parse_rowspan(content: &str, bytes: &[u8], mut pos: usize) -> (Option<usize>, usize) {
        if bytes.get(pos) != Some(&b'.') {
            return (None, pos);
        }

        let dot_pos = pos;
        pos += 1;
        let start = pos;
        while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }

        if pos > start {
            let value = content
                .get(start..pos)
                .and_then(|s| s.parse::<usize>().ok());
            (value, pos)
        } else {
            // Dot without following digits - not a rowspan specifier
            (None, dot_pos)
        }
    }

    /// Build the final result based on parsed components.
    fn build(
        bytes: &[u8],
        mut pos: usize,
        colspan: Option<usize>,
        rowspan: Option<usize>,
        halign: Option<HorizontalAlignment>,
        valign: Option<VerticalAlignment>,
    ) -> (Self, usize) {
        let has_span_or_dup = colspan.is_some() || rowspan.is_some();
        let is_duplication = bytes.get(pos) == Some(&b'*');
        let is_span = bytes.get(pos) == Some(&b'+');

        if (is_span || is_duplication) && has_span_or_dup {
            pos += 1;

            // Asciidoctor places alignment after the span operator. Keep
            // accepting the older acdc alignment-first order as well.
            let (after_span_horizontal, after_span_vertical, alignment_end) =
                Self::parse_alignments(bytes, pos);
            pos = alignment_end;
            let halign = after_span_horizontal.or(halign);
            let valign = after_span_vertical.or(valign);

            let (style, style_end) = style_slot(bytes, pos);
            pos = style_end;

            let spec = if is_duplication {
                Self {
                    colspan: 1,
                    rowspan: 1,
                    halign,
                    valign,
                    style,
                    is_duplication: true,
                    duplication_count: colspan.unwrap_or(1),
                }
            } else {
                Self {
                    colspan: colspan.unwrap_or(1),
                    rowspan: rowspan.unwrap_or(1),
                    halign,
                    valign,
                    style,
                    is_duplication: false,
                    duplication_count: 1,
                }
            };
            (spec, pos)
        } else if let (style, style_end) = style_slot(bytes, pos)
            && (halign.is_some() || valign.is_some() || style_end > pos)
        {
            (
                Self {
                    colspan: 1,
                    rowspan: 1,
                    halign,
                    valign,
                    style,
                    is_duplication: false,
                    duplication_count: 1,
                },
                style_end,
            )
        } else {
            // No valid specifier found
            (Self::default(), 0)
        }
    }
}

/// A parsed table cell with position, span, alignment, and style information.
///
/// `start` marks the document offset of the cell as a whole (the byte just
/// past the cell specifier and separator). `content_start` marks the offset
/// of the first byte of `content` in the document — they diverge when the
/// cell's content begins on a continuation line, e.g.:
///
/// ```text
/// a|              <- start points here (end of `a|`)
/// !===            <- content_start points here
/// ```
///
/// Recursive parsers consuming the cell content (in particular the
/// `AsciiDoc`-style `a|` cell) must use `content_start` so that diagnostics
/// resolve to the line of the offending token, not the cell's style prefix.
#[derive(Clone, Debug)]
pub(crate) struct ParsedCell {
    pub(crate) content: String,
    pub(crate) start: usize,
    /// Where the cell's opener starts: its specifier, else the delimiter before
    /// `start`. Equal to `start` in a format with no specifier.
    pub(crate) spec_start: usize,
    pub(crate) content_start: usize,
    pub(crate) end: usize,
    /// Content offsets each preceded by one removed source byte (an escape, or a byte of a
    /// line comment the cell's text runs over).
    pub(crate) removed: Vec<usize>,
    /// The content offsets in `removed` whose byte is an escape of the character there
    /// (`\|`, a CSV `""`), not a line comment's.
    pub(crate) escaped: Vec<usize>,
    pub(crate) spec: CellSpecifier,
    /// Bytes of whitespace just before `content_start` that a literal PSV cell keeps.
    pub(crate) lead: usize,
    /// While the table recovers: the specifier the cell takes, `[start, end)` before the
    /// separator that ends it (empty at that separator when none); None for the last cell.
    pub(crate) taken_spec: Option<(usize, usize)>,
    /// A CSV, TSV or DSV cell's field; None in a PSV table.
    pub(crate) field: Option<LineField>,
}

impl ParsedCell {
    /// The cell read from a body without its line comments (`without_line_comments`), placed
    /// in the body as written: each position through `at`, past `base`; a line comment its
    /// text runs over is a run of removed bytes before the content byte after it.
    fn placed(self, at: &[usize], base: usize) -> Self {
        let mut removed = Vec::with_capacity(self.removed.len());
        let mut escapes = self.removed.iter().copied().peekable();
        let mut escaped = 0;
        for k in 0..self.content.len() {
            while let Some(r) = escapes.next_if(|&r| r <= k) {
                removed.push(r);
                escaped += 1;
            }
            let m = self.content_start + k + escaped;
            if k > 0 {
                removed.extend(std::iter::repeat_n(k, at[m] - at[m - 1] - 1));
            }
        }
        removed.extend(escapes);
        let place = |i: usize| base + at[i];
        Self {
            start: place(self.start),
            spec_start: place(self.spec_start),
            content_start: place(self.content_start),
            end: place(self.end),
            removed,
            taken_spec: self.taken_spec.map(|(s, e)| (place(s), place(e))),
            field: self.field.map(|f| {
                let end = |e: usize, s: usize| if e > s { place(e - 1) + 1 } else { place(s) };
                LineField { from: place(f.from), to: end(f.to, f.from), text_from: place(f.text_from), text_to: end(f.text_to, f.text_from), quoted: f.quoted }
            }),
            ..self
        }
    }
}

/// `text` without its line comments, and where each byte kept stands in `text` (one entry
/// more: `text.len()`). asciidoctor reads a table's lines with `skip_line_comments`
/// (`parser.rb` `read_lines_until`, `reader.rb`): a line opening `//` but not `///` is dropped
/// with its line break, wherever it stands in the table.
fn without_line_comments(text: &str) -> (String, Vec<usize>) {
    let mut kept = String::with_capacity(text.len());
    let mut at = Vec::with_capacity(text.len() + 1);
    let mut pos = 0;
    for line in text.split_inclusive('\n') {
        if !(line.starts_with("//") && !line.starts_with("///")) {
            kept.push_str(line);
            at.extend(pos..pos + line.len());
        }
        pos += line.len();
    }
    at.push(pos);
    (kept, at)
}

#[derive(Debug)]
pub(crate) struct TableLimitViolation {
    pub(crate) resource: &'static str,
    pub(crate) requested: usize,
    pub(crate) limit: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

impl TableLimitViolation {
    const fn new(
        resource: &'static str,
        requested: usize,
        limit: usize,
        start: usize,
        end: usize,
    ) -> Self {
        Self {
            resource,
            requested,
            limit,
            start,
            end,
        }
    }
}

/// Check if a blank line after the first row indicates a header.
/// A header is indicated only if the first non-empty line after the blank
/// contains a separator. If it's a continuation line (no separator), it's content
/// that attaches to the previous cell, not a header indicator.
/// Only a PSV line that continues the last cell cancels the implicit header; a line
/// format keeps it whatever follows the blank line (asciidoctor `parse_table`).
fn detect_header_after_first_row(lines: &[&str], start_idx: usize, format: TableFormat, separator: &str) -> bool {
    for &line in lines.iter().skip(start_idx) {
        let trimmed = line.trim_end_matches(crate::is_ruby_space);
        if !trimmed.is_empty() {
            return format != TableFormat::Psv || opens_cell(trimmed, separator);
        }
    }
    // Only blank lines to the table's end: nothing cancels the implicit header
    // (asciidoctor `parse_table`: `has_header_option = true if implicit_header`).
    true
}

/// `Parser.parse_cellspec line, :start`: the line opens a cell when the text
/// before its first separator is a cell specifier (or blank). Otherwise it
/// continues the last cell, which cancels the implicit header (`parse_table`).
fn opens_cell(line: &str, separator: &str) -> bool {
    line.split_once(separator).is_some_and(|(before, _)| {
        let spec = before.trim_start_matches([' ', '\t']);
        spec.is_empty() || CellSpecifier::parse(spec).1 == spec.len()
    })
}

/// Split a part's content into `(content_before_spec, trailing_specifier)`.
///
/// A cell specifier (`2+`, `.3+`, `^`, `a`, ...) is recognized as the trailing token
/// immediately before the delimiter that ends the part, provided it is separated from the
/// cell content by whitespace (or a newline, or the start of the table body). This
/// matches asciidoctor: `cell 2+|next` makes `next` span two columns, while `|2+|`, where
/// `2+` sits flush against the opening delimiter, keeps `2+` as literal cell content. A
/// space *between* the specifier and the delimiter (`2+ |`) likewise makes it literal.
///
/// `allow_at_start` lets a specifier flush against the very start of the table
/// body (the leading part, before the first delimiter) be recognized, so
/// `2+|cell` and `a|cell` at the start of the body work.
fn extract_trailing_spec(content: &str, allow_at_start: bool) -> (&str, Option<(CellSpecifier, usize)>) {
    // The specifier sits immediately before the delimiter: trailing whitespace
    // means the `|` is a plain cell break, not a spec terminator.
    if content.is_empty() || content.ends_with([' ', '\t']) {
        return (content, None);
    }
    // The candidate is the trailing run of non-whitespace characters.
    let token_start = content.rfind([' ', '\t', '\n']).map_or(0, |i| i + 1);
    let candidate = &content[token_start..];
    let (spec, spec_len) = CellSpecifier::parse(candidate);
    if spec_len == 0 || spec_len != candidate.len() {
        return (content, None);
    }
    // Only recognized when separated from the cell content: preceded by
    // whitespace/newline (`token_start > 0`) or sitting at the very start of the
    // table body (`allow_at_start`). A spec flush against the opening delimiter
    // (`|2+|`) is literal content.
    if token_start > 0 || allow_at_start {
        (&content[..token_start], Some((spec, token_start)))
    } else {
        (content, None)
    }
}

/// Scan a PSV table body into a flat stream of cells.
///
/// The whole body is split on the separator (respecting escapes), so
/// newlines and blank lines are insignificant for cell boundaries — a cell's
/// content runs until the next unescaped delimiter, spanning as many physical
/// lines as needed. This mirrors asciidoctor's PSV model and is what makes
/// multi-line cells and rows split across lines parse correctly.
///
/// A cell takes the oldest specifier read (`close_cell`'s `take_cellspec`). Text before the
/// first separator that is no specifier is a cell none was read for: from it on, each cell
/// takes the specifier before the separator that ends it, the last none, and `missing_lead`
/// names where the body starts ("table missing leading separator; recovering automatically").
fn scan_cells(text: &str, separator: &str, base_offset: usize, missing_lead: &mut Option<usize>) -> Vec<ParsedCell> {
    if separator.is_empty() {
        return Vec::new();
    }
    let parts = split_escaped(text, separator, true);
    let last_idx = parts.len().saturating_sub(1);
    let mut recovering = false;

    let mut cells = Vec::new();
    // The specifier the next cell opens with, and where it starts in the document.
    let mut carried_spec: Option<(CellSpecifier, usize)> = None;
    // A specifier's start in the document: its offset in `part`'s content, moved past
    // each escape byte the splitter removed before it.
    let source_of = |part: &CellPart, at: usize| {
        base_offset + part.start + at + part.removed.iter().filter(|&&r| r <= at).count()
    };

    for (i, part) in parts.iter().enumerate() {
        // A trailing specifier only exists if another delimiter follows this part.
        let (kept, trailing_spec) = if i < last_idx {
            extract_trailing_spec(&part.content, i == 0)
        } else {
            (part.content.as_str(), None)
        };
        let trailing_spec = trailing_spec.map(|(spec, at)| (spec, source_of(part, at)));

        // The leading part (before the first delimiter) is not a cell — only
        // its trailing line-leading specifier matters.
        if i == 0 {
            if kept.trim_matches(crate::is_ruby_space).is_empty() {
                carried_spec = trailing_spec;
                continue;
            }
            recovering = true;
            *missing_lead = Some(base_offset);
        }

        let cell_start = base_offset + part.start;
        // Where the separator that ends this cell starts; the last part has none.
        let closing = parts
            .get(i + 1)
            .map(|next| base_offset + next.start - separator_width(text, next.start, separator));
        let mut taken_spec = None;
        let (spec, spec_start) = if recovering {
            taken_spec = closing.map(|end| (trailing_spec.as_ref().map_or(end, |(_, at)| *at), end));
            (trailing_spec.map_or_else(CellSpecifier::default, |(spec, _)| spec), cell_start)
        } else {
            let taken = match carried_spec.take() {
                Some((spec, at)) => (spec, at),
                None => (CellSpecifier::default(), cell_start - separator_width(text, part.start, separator)),
            };
            carried_spec = trailing_spec;
            taken
        };
        let mut cell = trimmed_cell(kept, &part.removed, cell_start, Some(cell_start), spec, Some(spec_start));
        cell.taken_spec = taken_spec;
        cells.push(cell);
    }

    cells
}

/// Without `cols`, the columns are the first row's column visits: one per
/// cell, a colspan's extra columns, one per repeat
/// (`Table::ParserContext#close_cell` while `@colcount == -1`). The first row
/// closes when a later line opens a cell, which closes the open cell at its end
/// of line (`close_open_cell`), or at the end of the table.
fn first_row_column_count(cells: &[ParsedCell], text: &str, base_offset: usize, separator: &str) -> usize {
    // `parse_cellspec line, :start` reads the text before a line's first separator only: a cell
    // whose separator follows another on its line does not open the line (`separator=" "`).
    let opens_line = |cell: &ParsedCell| {
        let end = cell.start - base_offset;
        let delimiter = end - separator_width(text, end, separator);
        let line_start = text[..delimiter].rfind('\n').map_or(0, |n| n + 1);
        let before = &text[line_start..delimiter];
        if before.contains(separator) {
            return false;
        }
        let spec = before.trim_start_matches([' ', '\t']);
        spec.is_empty() || CellSpecifier::parse(spec).1 == spec.len()
    };
    let row_end = cells.iter().skip(1).position(opens_line).map_or(cells.len(), |n| n + 1);
    cells[..row_end]
        .iter()
        .map(|cell| if cell.spec.is_duplication { cell.spec.duplication_count } else { cell.spec.colspan })
        .sum()
}

fn validate_cell_specifiers(cells: &[ParsedCell]) -> Result<(), TableLimitViolation> {
    let mut table_cells: usize = 0;
    for cell in cells {
        for (resource, requested) in [
            ("column span", cell.spec.colspan),
            ("row span", cell.spec.rowspan),
            ("cell duplication", cell.spec.duplication_count),
        ] {
            if requested > MAX_TABLE_CELLS {
                return Err(TableLimitViolation::new(resource, requested, MAX_TABLE_CELLS, cell.start, cell.end));
            }
        }
        let copies = if cell.spec.is_duplication { cell.spec.duplication_count } else { 1 };
        let area = copies.saturating_mul(cell.spec.colspan.max(1)).saturating_mul(cell.spec.rowspan.max(1));
        table_cells = table_cells.saturating_add(area);
        if table_cells > MAX_TABLE_CELLS {
            return Err(TableLimitViolation::new("cell count", table_cells, MAX_TABLE_CELLS, cell.start, cell.end));
        }
    }
    Ok(())
}

/// Group a flat cell stream into rows of `ncols` columns, as asciidoctor's
/// `Table::ParserContext#close_cell` does (`table.rb:617-728`).
///
/// Rows are counted, not laid out: each cell adds its colspan to the row's
/// visits, and a `.n+` rowspan adds its colspan to each of the next `n - 1`
/// rows (`@active_rowspans`). A row closes once visits plus the rowspans
/// reaching it equal `ncols`; one that overruns it is dropped whole. A `k*`
/// cell is placed copy by copy (`repeatcol`), so its copies may wrap onto the
/// next row. A trailing row left incomplete is dropped too. A row dropped for
/// overrunning `ncols` stays as an empty row, since the rowspans still pass
/// over it. The dropped rows are written to `dropped` so the caller can warn about them.
fn group_cells_into_rows(
    cells: Vec<ParsedCell>,
    ncols: usize,
    dropped: &mut Drops,
) -> Vec<Vec<ParsedCell>> {
    let ncols = ncols.max(1);
    let mut rows = Vec::new();
    let mut active: std::collections::VecDeque<usize> = std::collections::VecDeque::from([0]);
    let mut visits = 0;
    let mut row: Vec<ParsedCell> = Vec::new();

    for cell in cells {
        // `0*` places no copy: asciidoctor's `1.upto(repeat)` with `repeat` 0 (`table.rb` `close_cell`).
        let copies = if cell.spec.is_duplication {
            cell.spec.duplication_count
        } else {
            1
        };
        let colspan = cell.spec.colspan.max(1);
        for _ in 0..copies {
            if cell.spec.rowspan > 1 {
                if active.len() < cell.spec.rowspan {
                    active.resize(cell.spec.rowspan, 0);
                }
                for taken in active.iter_mut().skip(1).take(cell.spec.rowspan - 1) {
                    *taken += colspan;
                }
            }
            visits += colspan;
            push_cell_copy(&mut row, &cell);
            let filled = visits + active.front().copied().unwrap_or(0);
            if filled < ncols {
                continue;
            }
            let row_cells = std::mem::take(&mut row);
            if filled == ncols {
                rows.push(row_cells);
            } else {
                if let (Some(first), Some(last)) = (row_cells.first(), row_cells.last()) {
                    dropped.past.push(PastRow { start: first.start, end: last.end, filled, ncols });
                }
                // The dropped row still ages the rowspans; an empty row marks it.
                rows.push(Vec::new());
            }
            visits = 0;
            active.pop_front();
            if active.is_empty() {
                active.push_back(0);
            }
        }
    }

    if let (Some(first), Some(last)) = (row.first(), row.last()) {
        dropped.short = Some((first.start, last.end));
    }
    rows
}

/// A row dropped for overrunning the columns (asciidoctor `close_cell`: "dropping cell because
/// it exceeds specified number of columns"): its inclusive document offsets, the columns it
/// fills and the table's.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PastRow {
    pub(crate) start: usize,
    pub(crate) end: usize,
    pub(crate) filled: usize,
    pub(crate) ncols: usize,
}

/// The rows a table drops: those overrunning the columns, and a trailing row short of them
/// (inclusive document offsets; asciidoctor "dropping cells from incomplete row detected end
/// of table").
#[derive(Debug, Default)]
pub(crate) struct Drops {
    pub(crate) past: Vec<PastRow>,
    pub(crate) short: Option<(usize, usize)>,
    /// Where a CSV field opens a quote it never closes: asciidoctor reads it as no text
    /// ("unclosed quote in CSV data; setting cell to empty").
    pub(crate) unclosed_quotes: Vec<usize>,
}

/// Adds one copy of `cell` to `row`: a further copy of a `k*` cell already
/// ending the row widens that entry, so each row holds one entry per source
/// cell and its copies are expanded downstream.
fn push_cell_copy(row: &mut Vec<ParsedCell>, cell: &ParsedCell) {
    if cell.spec.is_duplication
        && let Some(last) = row.last_mut()
        && last.start == cell.start
    {
        last.spec.duplication_count += 1;
        return;
    }
    let mut copy = cell.clone();
    copy.spec.duplication_count = 1;
    row.push(copy);
}

impl Table<'_> {
    /// The rows of the table body `text`, which starts at `base_offset`. Its line comments are
    /// not read (`without_line_comments`); every position stands in `text` as written.
    pub(crate) fn parse_rows_with_positions(
        text: &str,
        format: TableFormat,
        separator: &str,
        has_header: &mut bool,
        base_offset: usize,
        ncols: Option<usize>,
        dropped: &mut Drops,
        missing_lead: &mut Option<usize>,
    ) -> Result<Vec<Vec<ParsedCell>>, TableLimitViolation> {
        let (kept, at) = without_line_comments(text);
        if kept.len() == text.len() {
            return Self::parse_kept_rows(text, format, separator, has_header, base_offset, ncols, dropped, missing_lead);
        }
        let place = |i: usize| base_offset + at[i];
        let mut kept_dropped = Drops::default();
        let mut kept_lead = None;
        let rows = Self::parse_kept_rows(&kept, format, separator, has_header, 0, ncols, &mut kept_dropped, &mut kept_lead)
            .map_err(|v| TableLimitViolation { start: place(v.start), end: place(v.end), ..v })?;
        *missing_lead = kept_lead.map(place);
        dropped.past.extend(kept_dropped.past.into_iter().map(|r| PastRow { start: place(r.start), end: place(r.end), ..r }));
        dropped.short = kept_dropped.short.map(|(s, e)| (place(s), place(e)));
        Ok(rows.into_iter().map(|row| row.into_iter().map(|c| c.placed(&at, base_offset)).collect()).collect())
    }

    fn parse_kept_rows(
        text: &str,
        format: TableFormat,
        separator: &str,
        has_header: &mut bool,
        base_offset: usize,
        ncols: Option<usize>,
        dropped: &mut Drops,
        missing_lead: &mut Option<usize>,
    ) -> Result<Vec<Vec<ParsedCell>>, TableLimitViolation> {
        // CSV (and TSV) quoted values may span lines. The CSV reader takes a
        // one-byte delimiter; a longer separator is read line-per-row.
        // A line format's rows close when the column count (`cols`, else the first
        // record) is reached, not at a line end: short records flow on, long ones wrap
        // (asciidoctor `ParserContext#close_cell`), as PSV cells do.
        let by_column_count = |records: Vec<Vec<ParsedCell>>, dropped: &mut Drops| {
            let ncols = ncols.filter(|&n| n > 0).unwrap_or_else(|| records.first().map_or(1, Vec::len));
            let cells: Vec<ParsedCell> = records.into_iter().flatten().collect();
            validate_cell_specifiers(&cells)?;
            Ok(group_cells_into_rows(cells, ncols, dropped))
        };
        if let (TableFormat::Csv, &[delimiter]) = (format, separator.as_bytes()) {
            let records = Self::parse_csv_rows_with_positions(
                text,
                has_header,
                base_offset,
                delimiter,
                &mut dropped.unclosed_quotes,
            );
            return by_column_count(records, dropped);
        }

        let lines: Vec<&str> = text.lines().collect();

        // Implicit header: the first physical line is immediately followed by a
        // blank line (with a real row after it). A leading blank line means
        // there is no header. We only ever *set* the header here — an explicit
        // `options="header"` from the caller is left untouched.
        // A blank line holds nothing Ruby's `strip` keeps.
        let blank = |l: &str| l.trim_matches(crate::is_ruby_space).is_empty();
        if lines.first().is_some_and(|l| blank(l)) {
            *has_header = false;
        } else if lines.get(1).is_some_and(|l| blank(l))
            && detect_header_after_first_row(&lines, 1, format, separator)
        {
            tracing::debug!("Detected table header via blank line after first row");
            *has_header = true;
        } else if lines.len() == 1 && text.ends_with('\n') {
            // The body ends at the line break before the closing delimiter: a one-row body
            // ending in another line break had a blank line after its row (asciidoctor: the
            // implicit header stands).
            *has_header = true;
        }

        // PSV, whatever its separator, is a flat cell stream: newlines are
        // insignificant and cells flow into rows by column count. DSV is
        // line-per-row.
        if format != TableFormat::Psv {
            return by_column_count(Self::parse_delimited_rows(&lines, separator, base_offset), dropped);
        }

        let cells = scan_cells(text, separator, base_offset, missing_lead);
        validate_cell_specifiers(&cells)?;
        let ncols = ncols
            .filter(|&n| n > 0)
            .unwrap_or_else(|| first_row_column_count(&cells, text, base_offset, separator));
        if ncols > MAX_TABLE_CELLS {
            return Err(TableLimitViolation::new(
                "column count",
                ncols,
                MAX_TABLE_CELLS,
                base_offset,
                base_offset,
            ));
        }

        tracing::debug!(?has_header, ncols, "Starting table parsing");

        Ok(group_cells_into_rows(cells, ncols, dropped))
    }

    /// Parse a line-per-row table body (DSV, TSV, or a custom separator).
    ///
    /// Each non-empty line is one row; the separator splits cells within the
    /// line. These formats do not use cell specifiers.
    fn parse_delimited_rows(
        lines: &[&str],
        separator: &str,
        base_offset: usize,
    ) -> Vec<Vec<ParsedCell>> {
        let mut rows = Vec::new();
        let mut offset = base_offset;
        for line in lines {
            if !line.trim_matches(crate::is_ruby_space).is_empty() {
                let parts = split_row_line(line, separator);
                let cells: Vec<ParsedCell> = parts
                    .iter()
                    .enumerate()
                    .map(|(j, part)| {
                        let mut cell = trimmed_cell(
                            &part.content,
                            &part.removed,
                            offset + part.start,
                            None,
                            CellSpecifier::default(),
                            None,
                        );
                        let to = parts.get(j + 1).map_or(line.len(), |next| next.start - separator_width(line, next.start, separator));
                        let text_to = if cell.content.is_empty() { cell.content_start } else { cell.end + 1 };
                        cell.field = Some(LineField { from: offset + part.start, to: offset + to, text_from: cell.content_start, text_to, quoted: false });
                        cell
                    })
                    .collect();
                if !cells.is_empty() {
                    rows.push(cells);
                }
            }
            offset += line.len() + 1; // +1 for newline
        }
        rows
    }

    /// CSV-style (CSV/TSV) table rows as asciidoctor reads them (`parse_csv_table`).
    /// `delimiter` is the field separator byte.
    fn parse_csv_rows_with_positions(
        text: &str,
        has_header: &mut bool,
        base_offset: usize,
        delimiter: u8,
        unclosed_quotes: &mut Vec<usize>,
    ) -> Vec<Vec<ParsedCell>> {
        let csv_rows = parse_csv_table(text, base_offset, delimiter, unclosed_quotes);
        let mut rows = Vec::new();

        for csv_row in csv_rows {
            let mut cells = Vec::new();
            for part in csv_row {
                let mut cell = trimmed_cell(
                    &part.content,
                    &part.removed,
                    part.start,
                    None,
                    CellSpecifier::default(),
                    None,
                );
                cell.field = part.field;
                cells.push(cell);
            }
            if !cells.is_empty() {
                rows.push(cells);
            }
        }

        // Implicit header: the first record ends on the first line and a blank line
        // follows it. A quoted first field running past the line makes none, even when
        // its own text holds the blank line (tables_test.rb 'no implicit header row if
        // cell in first line is quoted and spans multiple lines').
        let first_line_end = base_offset + text.find('\n').unwrap_or(text.len());
        let first_record_on_first_line = rows
            .first()
            .and_then(|row| row.last())
            .is_some_and(|cell| cell.end < first_line_end || (cell.content.is_empty() && cell.start <= first_line_end));
        // A one-line body that ends in another line break had a blank line after its row,
        // before the closing delimiter: the implicit header stands, as in the line formats.
        let blank_after_only_line = text.lines().count() == 1 && text.ends_with('\n');
        if first_record_on_first_line
            && (blank_after_only_line || text.lines().nth(1).is_some_and(|line| line.trim_matches(crate::is_ruby_space).is_empty()))
        {
            *has_header = true;
        }

        rows
    }
}

#[cfg(test)]
#[allow(clippy::panic, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn parse_rows(
        input: &str,
        format: TableFormat,
        separator: &str,
        has_header: &mut bool,
        ncols: Option<usize>,
    ) -> Vec<Vec<ParsedCell>> {
        match Table::parse_rows_with_positions(input, format, separator, has_header, 0, ncols, &mut Drops::default(), &mut None) {
            Ok(rows) => rows,
            Err(error) => panic!("table should parse: {error:?}"),
        }
    }

    #[test]
    fn combined_span_accepts_canonical_and_legacy_alignment_order() {
        for source in ["2.2+^.^e", "^.^2.2+e"] {
            let (specifier, consumed) = CellSpecifier::parse(source);

            assert_eq!(consumed, source.len());
            assert_eq!(specifier.colspan, 2);
            assert_eq!(specifier.rowspan, 2);
            assert_eq!(specifier.halign, Some(HorizontalAlignment::Center));
            assert_eq!(specifier.valign, Some(VerticalAlignment::Middle));
            assert_eq!(specifier.style, Some(ColumnStyle::Emphasis));
            assert!(!specifier.is_duplication);
        }
    }

    #[test]
    fn split_escaped_psv_no_escapes() {
        let parts = split_escaped("| cell1 | cell2 |", "|", true);
        let [p0, p1, p2, p3] = parts.as_slice() else {
            panic!("expected 4 parts, got {}", parts.len());
        };
        assert_eq!(p0.content, "");
        assert_eq!(p1.content, " cell1 ");
        assert_eq!(p2.content, " cell2 ");
        assert_eq!(p3.content, "");
    }

    #[test]
    fn split_escaped_psv_with_escape() {
        let parts = split_escaped(r"| cell with \| pipe | normal |", "|", true);
        let [p0, p1, p2, p3] = parts.as_slice() else {
            panic!("expected 4 parts, got {}", parts.len());
        };
        assert_eq!(p0.content, "");
        assert_eq!(p1.content, " cell with | pipe ");
        assert_eq!(p2.content, " normal ");
        assert_eq!(p3.content, "");
    }

    #[test]
    fn split_escaped_dsv_no_escapes() {
        let parts = split_escaped("cell1:cell2:cell3", ":", false);
        let [p0, p1, p2] = parts.as_slice() else {
            panic!("expected 3 parts, got {}", parts.len());
        };
        assert_eq!(p0.content, "cell1");
        assert_eq!(p1.content, "cell2");
        assert_eq!(p2.content, "cell3");
    }

    #[test]
    fn split_escaped_dsv_with_escape() {
        let parts = split_escaped(r"cell with \: colon:normal", ":", false);
        let [p0, p1] = parts.as_slice() else {
            panic!("expected 2 parts, got {}", parts.len());
        };
        assert_eq!(p0.content, "cell with : colon");
        assert_eq!(p1.content, "normal");
    }

    #[test]
    fn split_escaped_backslash_not_before_separator() {
        // Backslash before non-separator should be preserved
        let parts = split_escaped(r"cell\n with backslash|next", "|", true);
        let [p0, p1] = parts.as_slice() else {
            panic!("expected 2 parts, got {}", parts.len());
        };
        assert_eq!(p0.content, r"cell\n with backslash");
        assert_eq!(p1.content, "next");
    }

    #[test]
    fn split_escaped_multiple_escapes() {
        let parts = split_escaped(r"\|start\|middle\|end", "|", true);
        let [p0] = parts.as_slice() else {
            panic!("expected 1 part, got {}", parts.len());
        };
        assert_eq!(p0.content, "|start|middle|end");
    }

    #[test]
    fn split_escaped_positions_tracked() {
        let parts = split_escaped("ab|cd|ef", "|", true);
        let [p0, p1, p2] = parts.as_slice() else {
            panic!("expected 3 parts, got {}", parts.len());
        };
        assert_eq!(p0.start, 0);
        assert_eq!(p1.start, 3); // after "ab|"
        assert_eq!(p2.start, 6); // after "ab|cd|"
    }

    /// Trailing content after a completed row — no leading separator — is
    /// attached to the last cell as a continuation paragraph. The blank
    /// line between the row and the trailing text must survive into the
    /// cell's string content so downstream rendering produces a second
    /// paragraph (matching asciidoctor's `<p class="tableblock">...</p>`
    /// pair).
    #[test]
    fn trailing_text_becomes_continuation_paragraph_of_last_cell() {
        let input = "| A | B\n\nTrailing\n";
        let mut has_header = false;
        let rows = parse_rows(input, TableFormat::Psv, "|", &mut has_header, None);
        let [row] = rows.as_slice() else {
            panic!("expected 1 row, got {}", rows.len());
        };
        let [a, b] = row.as_slice() else {
            panic!("expected 2 cells, got {}", row.len());
        };
        assert_eq!(a.content, "A");
        // The blank line boundary must be preserved so the cell content,
        // when later parsed as blocks, yields a second paragraph rather
        // than a single joined line.
        assert_eq!(b.content, "B\n\nTrailing");
    }

    /// The outer parse must not collapse a blank line that lives *inside*
    /// an `a`-cell's content. If it did, a nested table's own trailing
    /// continuation paragraph would disappear when the cell is re-parsed
    /// as `AsciiDoc` blocks.
    #[test]
    fn a_cell_preserves_blank_line_inside_nested_table_content() {
        let input = "a|\n!===\n! Inner A ! Inner B\n\nTrailing in inner cell\n!===\n";
        let mut has_header = false;
        let rows = parse_rows(input, TableFormat::Psv, "|", &mut has_header, Some(1));
        let [row] = rows.as_slice() else {
            panic!("expected 1 row, got {}", rows.len());
        };
        let [cell] = row.as_slice() else {
            panic!("expected 1 cell, got {}", row.len());
        };
        assert_eq!(
            cell.content,
            "!===\n! Inner A ! Inner B\n\nTrailing in inner cell\n!===",
        );
    }

    /// A cell whose content continues on the next line (no separator on that
    /// line) belongs to the same cell — newlines do not delimit cells.
    #[test]
    fn multiline_cell_content_stays_in_one_cell() {
        let input = "| a | b\nstill b\n| c | d\n";
        let mut has_header = false;
        let rows = parse_rows(input, TableFormat::Psv, "|", &mut has_header, Some(2));
        let contents: Vec<Vec<&str>> = rows
            .iter()
            .map(|r| r.iter().map(|c| c.content.as_str()).collect())
            .collect();
        assert_eq!(contents, vec![vec!["a", "b\nstill b"], vec!["c", "d"]]);
    }

    /// A logical row split so later cells start with a delimiter on their own
    /// line still groups into one row by column count.
    #[test]
    fn row_split_across_lines_groups_by_column_count() {
        let input = "| a\n| b\n| c\n| d\n";
        let mut has_header = false;
        let rows = parse_rows(input, TableFormat::Psv, "|", &mut has_header, Some(2));
        let contents: Vec<Vec<&str>> = rows
            .iter()
            .map(|r| r.iter().map(|c| c.content.as_str()).collect())
            .collect();
        assert_eq!(contents, vec![vec!["a", "b"], vec!["c", "d"]]);
    }

    /// Rowspans reserve their column in following rows, so those rows need
    /// fewer new cells — the flat stream must group accordingly.
    #[test]
    fn rowspan_aware_grouping() {
        let input = ".2+| spans | b | c\n| e | f\n| g | h | i\n";
        let mut has_header = false;
        let rows = parse_rows(input, TableFormat::Psv, "|", &mut has_header, Some(3));
        let contents: Vec<Vec<&str>> = rows
            .iter()
            .map(|r| r.iter().map(|c| c.content.as_str()).collect())
            .collect();
        assert_eq!(
            contents,
            vec![vec!["spans", "b", "c"], vec!["e", "f"], vec!["g", "h", "i"]]
        );
        assert_eq!(rows[0][0].spec.rowspan, 2);
    }

    /// TSV fields use the same quoting as CSV: a `"…"`-quoted value can
    /// span lines and the quotes are stripped (matching asciidoctor), rather
    /// than being split at the newline.
    #[test]
    fn tsv_quoted_field_spans_lines() {
        let input = "a\t\"line1\nline2\"\nb\tc\n";
        let mut has_header = false;
        let rows = parse_rows(input, TableFormat::Csv, "\t", &mut has_header, None);
        let contents: Vec<Vec<&str>> = rows
            .iter()
            .map(|r| r.iter().map(|c| c.content.as_str()).collect())
            .collect();
        assert_eq!(contents, vec![vec!["a", "line1\nline2"], vec!["b", "c"]]);
    }
}
