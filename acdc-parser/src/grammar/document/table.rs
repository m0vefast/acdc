//! Table blocks and cell content.

#[cfg(test)]
mod tests;

use crate::{
    AttributeName, AttributeValue, Block, ColumnFormat, ColumnStyle, ColumnWidth, DelimitedBlock,
    DelimitedBlockType, DocumentAttribute, DocumentAttributeAssignment, Error, HorizontalAlignment,
    InlineNode, Location, Paragraph, Table, TableCell, TablePresentation, TableRow, Verbatim,
    VerticalAlignment, Warning, WarningKind,
    blocks::table::{CellSpecifier, MAX_TABLE_CELLS, TableFormat},
    grammar::{
        ParserState,
        document::{content_origin::ContentOrigin, delimited::check_delimiters},
        document_parser,
        helpers::BlockParsingMetadata,
        inline_processing::{PreparedInlines, adjust_and_log_parse_error},
        location_walk,
        state::BlockContext,
    },
};
use std::{borrow::Cow, cell::RefCell, rc::Rc};

/// The matched closing delimiter, or an unterminated table.
/// An unterminated table ends at end of input and produces a warning.
#[derive(Clone, Copy)]
pub(super) enum TableClosing<'a> {
    Terminated {
        close_delim: &'a str,
        close_start: usize,
    },
    Unterminated,
}

/// Source ranges and delimiters for a table block.
pub(super) struct TableParseParams<'a> {
    pub(super) start: usize,
    pub(super) offset: usize,
    pub(super) table_start: usize,
    pub(super) content_start: usize,
    pub(super) content_end: usize,
    pub(super) end: usize,
    pub(super) open_delim: &'a str,
    pub(super) content: &'a str,
    pub(super) default_separator: &'a str,
    pub(super) closing: TableClosing<'a>,
}

fn table_limit_error(
    state: &ParserState<'_>,
    location: Location,
    resource: &str,
    requested: impl std::fmt::Display,
    limit: impl std::fmt::Display,
) -> Error {
    Error::Parse(
        Box::new(state.create_error_source_location(location)),
        format!("table {resource} request of {requested} exceeds the maximum of {limit}"),
    )
}

/// Read a complete `[multiplier*][halign][.valign][width][style]` record.
/// Invalid records contribute no columns, matching Asciidoctor.
/// Oversized widths retain the default width and return the authored value for a warning.
/// With them, where the record's specifier starts after any `k*`, and its width's byte range
/// (empty where a width would go).
fn parse_column_spec(input: &str) -> Option<(usize, ColumnFormat, Option<&str>, usize, std::ops::Range<usize>)> {
    let record_len = input.len();
    let (multiplier, input) = if let Some((count, rest)) = input.split_once('*') {
        if count.is_empty() || !count.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        (count.parse().ok()?, rest)
    } else {
        (1, input)
    };
    let spec_start = record_len - input.len();
    let alignment_end = input.len() - input.trim_start_matches(['<', '^', '>', '.']).len();
    let (alignment, mut rest) = input.split_at(alignment_end);
    let (horizontal, vertical) = match alignment.as_bytes() {
        [] => (None, None),
        [h @ (b'<' | b'^' | b'>')] | [h @ (b'<' | b'^' | b'>'), b'.'] => (Some(*h), None),
        [b'.', v @ (b'<' | b'^' | b'>')] => (None, Some(*v)),
        [h @ (b'<' | b'^' | b'>'), b'.', v @ (b'<' | b'^' | b'>')] => (Some(*h), Some(*v)),
        _ => return None,
    };
    let mut format = ColumnFormat {
        halign: match horizontal {
            Some(b'^') => HorizontalAlignment::Center,
            Some(b'>') => HorizontalAlignment::Right,
            _ => HorizontalAlignment::Left,
        },
        valign: match vertical {
            Some(b'^') => VerticalAlignment::Middle,
            Some(b'>') => VerticalAlignment::Bottom,
            _ => VerticalAlignment::Top,
        },
        ..ColumnFormat::default()
    };
    let mut width_error = None;
    let width_start = record_len - rest.len();
    let width_range;
    if let Some(tail) = rest.strip_prefix('~') {
        format.width = ColumnWidth::Auto;
        rest = tail;
        width_range = width_start..width_start + 1;
    } else {
        let width_end = rest.bytes().take_while(u8::is_ascii_digit).count();
        let (width, tail) = rest.split_at(width_end);
        let percentage = tail.starts_with('%') && !width.is_empty();
        width_range = width_start..width_start + width_end + usize::from(percentage);
        rest = if percentage {
            tail.strip_prefix('%').unwrap_or(tail)
        } else {
            tail
        };
        if !width.is_empty() {
            match width.parse() {
                Ok(width) => {
                    format.width = if percentage {
                        ColumnWidth::Percentage(width)
                    } else {
                        ColumnWidth::Proportional(width)
                    };
                }
                Err(_) => width_error = Some(width),
            }
        }
    }
    format.style = match rest.as_bytes() {
        [] => ColumnStyle::Default,
        [style] if style.is_ascii_lowercase() => match style {
            b'a' => ColumnStyle::AsciiDoc,
            b'e' => ColumnStyle::Emphasis,
            b'h' => ColumnStyle::Header,
            b'l' => ColumnStyle::Literal,
            b'm' => ColumnStyle::Monospace,
            b's' => ColumnStyle::Strong,
            _ => ColumnStyle::Default,
        },
        _ => return None,
    };
    Some((multiplier, format, width_error, spec_start, width_range))
}

/// Parse a table block with the selected separator and source ranges.
#[allow(clippy::too_many_lines)]
pub(super) fn parse_table_block_impl<'input>(
    params: &TableParseParams<'_>,
    state: &mut ParserState<'input>,
    block_metadata: &BlockParsingMetadata<'input>,
) -> Result<Block<'input>, Error> {
    let &TableParseParams {
        start,
        offset,
        table_start,
        content_start,
        content_end: _content_end,
        end,
        open_delim,
        content,
        default_separator,
        closing,
    } = params;

    let mut metadata = block_metadata.metadata.clone();
    metadata.move_positional_attributes_to_attributes();
    let presentation_defaults = TablePresentation::from_attribute_values(
        |_| None,
        |name| state.document_attributes.get(name),
    );
    let location = state.create_block_location(start, end, offset);
    let table_location = state.create_block_location(table_start, end, offset);
    let open_delimiter_location = state.create_location(
        table_start + offset,
        table_start + offset + open_delim.len().saturating_sub(1),
    );
    let close_delimiter_location = match closing {
        TableClosing::Terminated {
            close_delim,
            close_start,
        } => {
            check_delimiters(
                open_delim,
                close_delim,
                "table",
                state.create_error_source_location(state.create_block_location(start, end, offset)),
            )?;
            Some(state.create_block_location(close_start, end, offset))
        }
        TableClosing::Unterminated => {
            state.add_warning(Warning::new(
                WarningKind::UnterminatedTable {
                    delimiter: open_delim.to_string(),
                },
                Some(state.create_error_source_location(open_delimiter_location.clone())),
            ));
            None
        }
    };

    // asciidoctor `Table::ParserContext#initialize`: the format (from `format`, else
    // the delimiter line) decides how the body is read; `separator` only replaces
    // the format's delimiter.
    let psv_separator = if default_separator == "!" { "!" } else { "|" };
    let (format, format_name, format_separator) = match block_metadata.metadata.attributes.get("format") {
        Some(AttributeValue::String(format)) => match &**format {
            "psv" => (TableFormat::Psv, "psv", psv_separator),
            "csv" => (TableFormat::Csv, "csv", ","),
            "tsv" => (TableFormat::Csv, "tsv", "\t"),
            "dsv" => (TableFormat::Dsv, "dsv", ":"),
            unknown_format => {
                state.add_warning(Warning::new(
                    WarningKind::TableUnknownFormat {
                        format: unknown_format.to_string(),
                    },
                    Some(state.create_error_source_location(table_location.clone())),
                ));
                (TableFormat::Psv, "psv", psv_separator)
            }
        },
        _ => match default_separator {
            "," => (TableFormat::Csv, "csv", ","),
            ":" => (TableFormat::Dsv, "dsv", ":"),
            _ => (TableFormat::Psv, "psv", psv_separator),
        },
    };
    let separator = match block_metadata.metadata.attributes.get("separator") {
        Some(AttributeValue::String(sep)) if sep.as_ref() == "\\t" => "\t".to_string(),
        Some(AttributeValue::String(sep)) if !sep.is_empty() => sep.to_string(),
        _ => format_separator.to_string(),
    };

    // A blank `cols` (`cols=""`, `cols=" "`) is ignored: the first line counts the
    // columns (Asciidoctor, tables_test.rb 'blank cols attribute should be ignored').
    let (ncols, column_formats, column_sources) = if let Some(AttributeValue::String(cols)) =
        block_metadata.metadata.attributes.get("cols")
        && !cols.trim().is_empty()
    {
        // The value's byte for each byte of the value read without its spaces.
        let kept: Vec<usize> = cols.bytes().enumerate().filter(|&(_, b)| b != b' ').map(|(i, _)| i).collect();
        let written = |r: std::ops::Range<usize>| -> std::ops::Range<usize> {
            if r.start < r.end {
                kept[r.start]..kept[r.end - 1] + 1
            } else {
                let at = r.start.checked_sub(1).map_or(0, |i| kept[i] + 1);
                at..at
            }
        };
        let mut sources = Vec::new();
        let cols = if cols.contains(' ') {
            Cow::Owned(cols.replace(' ', ""))
        } else {
            Cow::Borrowed(cols.as_ref())
        };
        let mut specs = Vec::new();
        let count_only = !cols.is_empty()
            && cols.bytes().all(|byte| byte.is_ascii_digit())
            && (cols.len() == 1 || !cols.starts_with('0'));
        if count_only {
            // A count past what fits is no count: the rows give it.
            let count = cols.parse::<usize>().unwrap_or(0);
            if count > MAX_TABLE_CELLS {
                return Err(table_limit_error(
                    state,
                    table_location.clone(),
                    "column count",
                    count,
                    MAX_TABLE_CELLS,
                ));
            }
            specs.resize(count, ColumnFormat::default());
        } else if !cols.is_empty() {
            // Asciidoctor splits with -1 (empty records kept), but `"".split(';', -1)` is `[]`:
            // an empty value is no specs, and the rows give the count (parser.rb:2298, 2445).
            let mut at = 0;
            for input in cols.split(if cols.contains(',') { ',' } else { ';' }) {
                let record = at..at + input.len();
                at = record.end + 1;
                let Some((multiplier, spec, width_error, spec_start, width)) = parse_column_spec(input) else {
                    continue;
                };
                if let Some(width) = width_error {
                    state.add_warning(Warning::new(
                        WarningKind::ContentRecovery {
                            message: format!(
                                "table column width `{width}` exceeds the maximum of {}; using proportional width 1",
                                u32::MAX,
                            ).into(),
                        },
                        Some(state.create_error_source_location(table_location.clone())),
                    ));
                }
                let column_count = specs.len().saturating_add(multiplier);
                if column_count > MAX_TABLE_CELLS {
                    return Err(table_limit_error(
                        state,
                        table_location.clone(),
                        "column count",
                        column_count,
                        MAX_TABLE_CELLS,
                    ));
                }
                specs.extend(std::iter::repeat_n(spec, multiplier));
                let source = crate::ColumnSource {
                    record: written(record.clone()),
                    spec: written(record.start + spec_start..record.end),
                    width: written(record.start + width.start..record.start + width.end),
                };
                sources.extend(std::iter::repeat_n(source, multiplier));
            }
        }

        ((!specs.is_empty()).then_some(specs.len()), specs, sources)
    } else {
        (None, Vec::new(), Vec::new())
    };

    let mut has_header = block_metadata.metadata.options.contains(&"header");

    // Keep the source spans of the dropped rows for the warnings.
    let mut dropped = crate::blocks::table::Drops::default();
    let mut missing_lead = None;
    let raw_rows = Table::parse_rows_with_positions(
        content,
        format,
        &separator,
        &mut has_header,
        content_start + offset,
        ncols,
        &mut dropped,
        &mut missing_lead,
    )
    .map_err(|violation| {
        table_limit_error(
            state,
            state.create_location(violation.start, violation.end),
            violation.resource,
            violation.requested,
            violation.limit,
        )
    })?;

    if let Some(start) = missing_lead {
        state.add_warning(Warning::new(
            WarningKind::TableMissingLeadingSeparator,
            Some(state.create_error_source_location(state.create_location(start, start))),
        ));
    }
    for row in &dropped.past {
        state.add_warning(Warning::new(
            WarningKind::TableCellOverflow { actual: row.filled, expected: row.ncols },
            Some(state.create_error_source_location(state.create_location(row.start, row.end))),
        ));
    }
    if let Some((start, end)) = dropped.short {
        state.add_warning(Warning::new(
            WarningKind::TableIncompleteRow,
            Some(state.create_error_source_location(state.create_location(start, end))),
        ));
    }
    for &at in &dropped.unclosed_quotes {
        state.add_warning(Warning::new(
            WarningKind::TableUnclosedQuote,
            Some(state.create_error_source_location(state.create_location(at, at))),
        ));
    }

    // An explicit `noheader` overrides header detection.
    if block_metadata.metadata.options.contains(&"noheader") {
        has_header = false;
    }
    let has_footer = block_metadata.metadata.options.contains(&"footer");

    let mut header = None;
    let mut footer = None;

    let mut rows = Vec::with_capacity(raw_rows.len());

    // Track rowspan state: maps column positions to remaining rowspan count.
    // When a cell has rowspan > 1, we track how many more rows it occupies.
    // Each entry: (column_position, remaining_rows, colspan_width)
    let mut active_rowspans: Vec<(usize, usize, usize)> = Vec::new();

    // Whether a cell's bytes are not all in the document as written, or are a piece a
    // separator cut from a drawn line (no edit of its own can stand for it).
    let mut unwritten = false;
    let last_row = raw_rows.iter().rposition(|row| !row.is_empty());
    for (i, row) in raw_rows.iter().enumerate() {
        if row.is_empty() {
            // A row asciidoctor dropped for overrunning the columns: the
            // rowspans above still pass over it.
            active_rowspans.retain_mut(|(_pos, remaining, _width)| {
                *remaining -= 1;
                *remaining > 0
            });
            continue;
        }
        let is_header_row = has_header;
        // Each raw cell produces at least one `columns` entry; duplication
        // produces more but is bounded by the table's column limit.
        let mut columns = Vec::with_capacity(row.len());
        for cell in row {
            let cell_count = if cell.spec.is_duplication {
                cell.spec.duplication_count
            } else {
                1
            };
            if cell_count == 0 {
                continue;
            }
            let cell_content = state.intern_str(&cell.content);
            let mut prepared = None;
            // Duplicates share source text, but each parse must apply its own
            // footnote and document-attribute effects.
            for _ in 0..cell_count {
                // Column defaults follow generated cell order; spans do not
                // advance this source-row index in asciidoctor.
                let column_index = columns.len();
                let mut spec = cell.spec;
                if is_header_row {
                    // Semantic header rows always use normal substitutions.
                    spec.style = None;
                } else if spec.style.is_none()
                    && let Some(col_format) = column_formats.get(column_index)
                    && col_format.style != ColumnStyle::Default
                {
                    spec.style = Some(col_format.style);
                }
                // asciidoctor `Table::Cell#initialize` keeps a PSV cell's leading whitespace
                // for a literal cell (`| x` → ` x`), and for an AsciiDoc cell whose text
                // starts on the next line (its indent can make a literal paragraph);
                // only the line feeds before it go. The location covers what is kept.
                let lead_from = cell.content_start.saturating_sub(cell.lead);
                let starts_on_next_line = lead_from > 0 && state.input.as_bytes().get(lead_from - 1) == Some(&b'\n');
                let lead = state
                    .input
                    .get(lead_from..cell.content_start)
                    .filter(|lead| {
                        !lead.is_empty()
                            && lead.chars().all(crate::is_ruby_space)
                            && match spec.style {
                                Some(ColumnStyle::Literal) => true,
                                Some(ColumnStyle::AsciiDoc) => starts_on_next_line,
                                _ => false,
                            }
                            && format == TableFormat::Psv
                            && state.options.compatibility_mode == crate::CompatibilityMode::Asciidoctor
                    });
                let shift = lead.map_or(0, str::len);
                let removed: Vec<usize> = cell.removed.iter().map(|at| at + shift).collect();
                let escaped: Vec<usize> = cell.escaped.iter().map(|at| at + shift).collect();
                let (cell_content, content_start) = match lead {
                    Some(lead) => (state.intern_fmt(format_args!("{lead}{cell_content}")), cell.content_start - lead.len()),
                    None => (cell_content, cell.content_start),
                };
                let mut parsed = parse_table_cell(
                    cell_content,
                    state,
                    content_start,
                    &removed,
                    escaped,
                    &spec,
                    is_header_row,
                    &mut prepared,
                )?;
                parsed.text = cell_content;
                parsed.own_style = cell.spec.style;
                parsed.location = if cell.content.is_empty() {
                    state.create_empty_location(cell.start)
                } else {
                    state.create_location(content_start, cell.end)
                };
                unwritten |= [cell.start, content_start, cell.end].iter().any(|&at| {
                    crate::model::SourceRange::find_containing(&state.source_ranges, at)
                        .is_some_and(|range| range.cuts_drawn(cell.start, cell.end))
                });
                if !cell.content.is_empty() {
                    match written(state, content_start, cell.end, &removed) {
                        Written::Same => {}
                        Written::Span(span, dropped) => {
                            let at = (parsed.location.absolute_start, parsed.location.absolute_end);
                            state.written_cells.push(crate::grammar::state::WrittenCell { at, span, dropped });
                        }
                        Written::Elsewhere => unwritten = true,
                    }
                }
                parsed.spec_location = if cell.spec_start < cell.start {
                    state.create_location(
                        cell.spec_start,
                        crate::grammar::utf8_utils::safe_decrement_offset(state.input, cell.start),
                    )
                } else {
                    state.create_empty_location(cell.start)
                };
                let span = |from: usize, to: usize| {
                    if from < to {
                        state.create_location(from, crate::grammar::utf8_utils::safe_decrement_offset(state.input, to))
                    } else {
                        state.create_empty_location(to)
                    }
                };
                parsed.taken_spec_location = cell.taken_spec.map(|(from, to)| span(from, to));
                parsed.field_location = cell.field.map(|f| span(f.from, f.to));
                parsed.field_text_location = cell.field.map(|f| span(f.text_from, f.text_to));
                parsed.quoted = cell.field.is_some_and(|f| f.quoted);
                columns.push(parsed);
            }
        }

        // Row location from first cell (falls back to the table location
        // if the row is empty, which shouldn't happen in practice).
        let row_location = if let Some(first) = row.first() {
            state.create_location(first.start, first.end)
        } else {
            table_location.clone()
        };

        let occupied_from_rowspans: usize = active_rowspans
            .iter()
            .map(|(_pos, _remaining, width)| *width)
            .sum();

        // Logical column count = columns occupied by rowspans + colspans of new cells
        let logical_col_count: usize =
            occupied_from_rowspans + columns.iter().map(|c| c.colspan).sum::<usize>();

        if let Some(ncols) = ncols
            && logical_col_count != ncols
        {
            let has_overflow = columns.iter().any(|c| c.colspan > ncols);
            if has_overflow {
                state.add_warning(Warning::new(
                    WarningKind::TableCellOverflow {
                        actual: logical_col_count,
                        expected: ncols,
                    },
                    Some(state.create_error_source_location(row_location)),
                ));
            } else {
                state.add_warning(Warning::new(
                    WarningKind::TableColumnCount {
                        actual: logical_col_count,
                        expected: ncols,
                        occupied_from_rowspans,
                    },
                    Some(state.create_error_source_location(row_location)),
                ));
            }
            continue;
        }

        // Update active rowspans for this row:
        // 1. Decrement remaining count for existing rowspans
        // 2. Remove rowspans that are now exhausted
        active_rowspans.retain_mut(|(_pos, remaining, _width)| {
            *remaining -= 1;
            *remaining > 0
        });

        // 3. Add new rowspans from current row's cells
        let mut col_position = 0;
        for (_, active_pos, _, colspan) in active_rowspans.iter().map(|(p, r, c)| (*p, *p, *r, *c))
        {
            if col_position == active_pos {
                col_position += colspan;
            }
        }
        for cell in &columns {
            // Skip over positions occupied by rowspans
            while active_rowspans
                .iter()
                .any(|(pos, _, width)| col_position >= *pos && col_position < pos + width)
            {
                if let Some((_, _, width)) = active_rowspans
                    .iter()
                    .find(|(pos, _, w)| col_position >= *pos && col_position < pos + w)
                {
                    col_position += width;
                }
            }
            if cell.rowspan > 1 {
                active_rowspans.push((col_position, cell.rowspan - 1, cell.colspan));
            }
            col_position += cell.colspan;
        }

        if is_header_row {
            header = Some(TableRow { columns });
            has_header = false;
            continue;
        }

        if has_footer && Some(i) == last_row {
            footer = Some(TableRow { columns });
            continue;
        }

        rows.push(TableRow { columns });
    }

    // A table written in another file is that file's to edit, not this document's.
    let written_here = state.source_ranges.is_empty()
        || crate::model::SourceRange::find_containing(&state.source_ranges, table_location.absolute_start)
            .is_some_and(|range| range.file_chain.is_empty());
    if header.is_none() && footer.is_none() && rows.is_empty() && written_here {
        state.add_warning(Warning::new(
            WarningKind::TableNoCells,
            Some(state.create_error_source_location(table_location.clone())),
        ));
    }
    if unwritten && written_here {
        state.add_warning(Warning::new(
            WarningKind::TableCellsFromInclude,
            Some(state.create_error_source_location(table_location.clone())),
        ));
    }

    let table = Table::new(rows, table_location.clone())
        .with_header(header)
        .with_footer(footer)
        .with_columns(column_formats)
        .with_column_sources(column_sources)
        .with_format(format)
        .with_body(format_name, &separator)
        .with_missing_lead(missing_lead.is_some())
        .with_presentation(&metadata, presentation_defaults);

    Ok(Block::DelimitedBlock(DelimitedBlock {
        source_text: None,
        metadata: metadata.clone(),
        delimiter: state.intern_str(open_delim),
        inner: DelimitedBlockType::DelimitedTable(Box::new(table)),
        title: block_metadata.title.clone(),
        location,
        open_delimiter_location: Some(open_delimiter_location),
        close_delimiter_location,
    }))
}

pub(super) fn finalize_footnotes(blocks: &mut [Block<'_>]) {
    crate::grammar::location_walk::try_walk_table_cells_mut(blocks, &mut |cell| {
        if let Some(definitions) = &mut cell.footnotes {
            for definition in definitions {
                super::references::finalize_footnote_text(
                    &mut definition.registration_substitutions,
                    &mut definition.content,
                );
            }
        }
        Ok(true)
    })
    .unwrap_or_else(|never: std::convert::Infallible| match never {});
}

/// Prepared content shared only by copies of one authored normal cell.
pub(super) struct PreparedTableCellParagraph<'a> {
    content: PreparedCellContent<'a>,
    location: Location,
}

enum PreparedCellContent<'a> {
    Inlines(PreparedInlines<'a>),
    Simple(Vec<InlineNode<'a>>),
}

impl<'a> PreparedTableCellParagraph<'a> {
    pub(super) fn new(
        state: &mut ParserState<'a>,
        start: usize,
        end: usize,
        offset: usize,
        content: &'a str,
    ) -> Result<Self, Error> {
        let metadata = BlockParsingMetadata::new(state.options.compatibility_mode);
        let inlines = PreparedInlines::new(state, &metadata, start, end, offset, content)?;
        Ok(Self {
            content: PreparedCellContent::Inlines(inlines),
            location: state.create_block_location(start, end, offset),
        })
    }

    pub(super) fn parse(&self, state: &mut ParserState<'a>) -> Result<Block<'a>, Error> {
        let metadata = BlockParsingMetadata::new(state.options.compatibility_mode);
        let content = match &self.content {
            PreparedCellContent::Inlines(inlines) => inlines.parse(state, &metadata, false)?,
            PreparedCellContent::Simple(content) => content.clone(),
        };
        Ok(Block::Paragraph(Paragraph::new(
            content,
            self.location.clone(),
        )))
    }

    pub(super) fn retain_simple_content(&mut self, block: &Block<'a>) {
        if let PreparedCellContent::Inlines(inlines) = &self.content
            && inlines.is_simple_text()
            && let Block::Paragraph(paragraph) = block
            && simple_cell_nodes(&paragraph.content)
        {
            self.content = PreparedCellContent::Simple(paragraph.content.clone());
        }
    }
}

fn simple_cell_nodes(nodes: &[InlineNode<'_>]) -> bool {
    nodes.iter().all(|node| match node {
        InlineNode::PlainText(_) => true,
        InlineNode::BoldText(text) => text.id.is_none() && simple_cell_nodes(&text.content),
        InlineNode::ItalicText(text) => text.id.is_none() && simple_cell_nodes(&text.content),
        InlineNode::MonospaceText(text) => text.id.is_none() && simple_cell_nodes(&text.content),
        InlineNode::Symbol(_)
        | InlineNode::CharacterReference(_)
        | InlineNode::RawText(_)
        | InlineNode::VerbatimText(_)
        | InlineNode::HighlightText(_)
        | InlineNode::SubscriptText(_)
        | InlineNode::SuperscriptText(_)
        | InlineNode::DoubleQuotedSpan(_)
        | InlineNode::SingleQuotedSpan(_)
        | InlineNode::StandaloneCurvedApostrophe(_)
        | InlineNode::LineBreak(_)
        | InlineNode::InlineAnchor(_)
        | InlineNode::Macro(_)
        | InlineNode::CalloutMarker(_) => false,
    })
}

/// One paragraph of a normal cell, `content[start..end]`; with `prepared`, kept for the
/// cell's duplicates.
pub(super) fn cell_paragraph<'a>(
    state: &mut ParserState<'a>,
    start: usize,
    end: usize,
    offset: usize,
    content: &'a str,
    prepared: &mut Option<Vec<PreparedTableCellParagraph<'a>>>,
) -> Result<Block<'a>, Error> {
    if let Some(prepared) = prepared.as_mut() {
        let mut paragraph = PreparedTableCellParagraph::new(state, start, end, offset, content)?;
        let parsed = paragraph.parse(state);
        if let Ok(block) = &parsed {
            paragraph.retain_simple_content(block);
        }
        prepared.push(paragraph);
        parsed
    } else {
        let (content, _) = crate::grammar::inline_processing::process_inlines(
            state,
            &BlockParsingMetadata::new(state.options.compatibility_mode),
            start,
            end,
            offset,
            content,
        )?;
        Ok(Block::Paragraph(Paragraph::new(
            content,
            state.create_block_location(start, end, offset),
        )))
    }
}

/// Where a normal cell's paragraphs lie in `content`, as Asciidoctor 2.0.26 reads them
/// (`Table::Cell#content`, table.rb:371-386): a head cell is one paragraph (table.rb:362-370,
/// html5.rb:902-903 draw its `text` whole); a body or foot cell splits only when its source
/// holds a blank line (table.rb:374), at the blank lines of its substituted text
/// (table.rb:375). `None`: the grammar's split at the source's blank lines.
fn normal_cell_paragraphs<'a>(
    content: &'a str,
    state: &mut ParserState<'a>,
    offset: usize,
    head: bool,
) -> Result<Option<Vec<std::ops::Range<usize>>>, Error> {
    let start = content.len() - content.trim_start_matches(['\n', '\r']).len();
    let end = content.trim_end_matches(['\n', '\r']).len().max(start);
    if start == end {
        return Ok(Some(Vec::new()));
    }
    let text = &content[start..end];
    let blank_line = text.contains("\n\n") || text.contains("\n\r\n");
    if head || !blank_line {
        return Ok(Some(vec![start..end]));
    }
    let metadata = BlockParsingMetadata::new(state.options.compatibility_mode);
    let ranges = crate::grammar::inline_processing::substituted_paragraph_ranges(
        state, &metadata, start, end, offset, content,
    )?;
    if ranges.is_none() {
        state.add_warning(Warning::new(
            WarningKind::TableCellBreakUnmapped,
            Some(state.create_error_source_location(state.create_location(
                start + offset,
                crate::grammar::utf8_utils::safe_decrement_offset(state.input, end + offset),
            ))),
        ));
    }
    Ok(ranges)
}

fn parse_normal_cell<'a>(
    content: &'a str,
    state: &mut ParserState<'a>,
    offset: usize,
    reuse: bool,
    head: bool,
    prepared: &mut Option<Vec<PreparedTableCellParagraph<'a>>>,
) -> Result<Vec<Block<'a>>, Error> {
    if let Some(paragraphs) = prepared {
        // Run every paragraph action before collecting errors, as the grammar does.
        return paragraphs
            .iter()
            .map(|paragraph| paragraph.parse(state))
            .collect::<Vec<_>>()
            .into_iter()
            .collect();
    }
    let mut capture = reuse.then(Vec::new);
    let result = match normal_cell_paragraphs(content, state, offset, head)? {
        Some(ranges) => Ok(ranges
            .into_iter()
            .map(|range| cell_paragraph(state, range.start, range.end, offset, &content[range], &mut capture))
            .collect::<Vec<_>>()
            .into_iter()
            .collect()),
        None => document_parser::blocks_for_table_cell(content, state, offset, &mut capture),
    };
    if result.as_ref().is_ok_and(Result::is_ok) {
        *prepared = capture;
    }
    result.unwrap_or_else(|error| {
        adjust_and_log_parse_error(
            &error,
            content,
            offset,
            state,
            "Failed parsing table cell content as blocks",
        );
        Ok(Vec::new())
    })
}

/// A cell's bytes as written, against the text the grammar read.
enum Written {
    /// The preprocessor changed nothing inside the cell: its text is what is written.
    Same,
    /// Its span in the document as written, inclusive, and the escape bytes dropped from
    /// it (offsets from the span's start).
    Span((usize, usize), Vec<usize>),
    /// The cell reads bytes that are not all in the document as written (another file).
    Elsewhere,
}

/// What the preprocessed cell `from..=to` (escape bytes at content offsets `removed` dropped)
/// is in the document as written.
fn written(state: &ParserState<'_>, from: usize, to: usize, removed: &[usize]) -> Written {
    if state.source_ranges.is_empty() {
        return Written::Same;
    }
    let primary = |at: usize| {
        crate::model::SourceRange::find_containing(&state.source_ranges, at)
            .filter(|range| range.file_chain.is_empty())
    };
    let (Some(first), Some(_)) = (primary(from), primary(to)) else {
        return Written::Elsewhere;
    };
    let gaps = state.text_gaps();
    if first.stands_for.is_none() && gaps.get(gaps.partition_point(|&g| g <= from)).is_none_or(|&g| g > to) {
        return Written::Same;
    }
    let span = state.create_error_source_location(state.create_location(from, to)).location;
    let start = span.absolute_start;
    let dropped = removed
        .iter()
        .enumerate()
        .filter_map(|(k, at)| {
            let at = from + at + k;
            primary(at).and_then(|range| range.source_offset(at).checked_sub(start))
        })
        .collect();
    Written::Span((start, span.absolute_end), dropped)
}

/// Give each cell `written` recorded the bytes of `origin` (the document as written) its
/// span names, without the escape bytes its format drops.
pub(crate) fn apply_written_texts<'a>(blocks: &mut [Block<'a>], state: &ParserState<'a>, origin: &str) {
    if state.written_cells.is_empty() {
        return;
    }
    location_walk::try_walk_table_cells_mut(blocks, &mut |cell| {
        let at = (cell.location.absolute_start, cell.location.absolute_end);
        if let Some(written) = state.written_cells.iter().find(|written| written.at == at) {
            let (start, end) = written.span;
            let bytes = origin.get(start..).map(|rest| {
                rest.char_indices()
                    .take_while(|(at, _)| start + at <= end)
                    .filter(|(at, _)| !written.dropped.contains(at))
                    .map(|(_, c)| c)
                    .collect::<String>()
            });
            if let Some(bytes) = bytes {
                cell.text = state.intern_str(&bytes);
            }
        }
        Ok::<bool, std::convert::Infallible>(true)
    })
    .unwrap_or_else(|never| match never {});
}

/// A cell whose escapes collapsed is parsed in its content's coordinates and
/// moved to the source.
fn parse_table_cell<'a>(
    content: &'a str,
    state: &mut ParserState<'a>,
    cell_start_offset: usize,
    removed: &[usize],
    escaped: Vec<usize>,
    spec: &CellSpecifier,
    head: bool,
    prepared: &mut Option<Vec<PreparedTableCellParagraph<'a>>>,
) -> Result<TableCell<'a>, Error> {
    if removed.is_empty() {
        return parse_table_cell_at(content, state, cell_start_offset, spec, head, prepared);
    }
    let origin = ContentOrigin::with_escapes(removed.iter().map(|&at| (at, 1)), escaped, cell_start_offset);
    origin.parse(
        content,
        state,
        |state| parse_table_cell_at(content, state, 0, spec, head, prepared),
        |cell, visit| {
            location_walk::walk_block_locations_mut(&mut cell.content, visit);
            for footnote in cell.footnotes.iter_mut().flatten() {
                visit(&mut footnote.location);
                for node in &mut footnote.content {
                    location_walk::walk_inline_locations_mut(node, visit);
                }
            }
        },
    )
}

fn parse_table_cell_at<'a>(
    content: &'a str,
    state: &mut ParserState<'a>,
    cell_start_offset: usize,
    spec: &CellSpecifier,
    head: bool,
    prepared: &mut Option<Vec<PreparedTableCellParagraph<'a>>>,
) -> Result<TableCell<'a>, Error> {
    // Literal cells keep their source text intact. Unlike listing blocks, they
    // do not run attribute, macro, quote, or callout substitutions.
    if spec.style == Some(ColumnStyle::Literal) {
        let location = if content.is_empty() {
            state.create_empty_location(cell_start_offset)
        } else {
            state.create_block_location(0, content.len(), cell_start_offset)
        };
        let blocks = vec![Block::Paragraph(Paragraph::new(
            vec![InlineNode::VerbatimText(Verbatim {
                content,
                location: location.clone(),
                drawn: None,
            })],
            location,
        ))];
        return Ok(TableCell::with_format(
            blocks,
            spec.colspan,
            spec.rowspan,
            spec.halign,
            spec.valign,
            spec.style,
        ));
    }

    // Markdown blockquotes are only parsed when cell has AsciiDoc style ('a' prefix).
    // This matches asciidoctor behavior where `> text` is only a blockquote in 'a' style cells.
    let mut initial_attributes = Vec::new();
    let mut footnotes = None;
    let blocks = if spec.style == Some(ColumnStyle::AsciiDoc) {
        // Nested documents have their own attributes and parsing context.
        *prepared = None;
        // An AsciiDoc-style cell is a nested document. It inherits the outer
        // attributes, but its local attributes, section catalog, hard-break
        // state, and pending callout references do not escape into sibling cells or the
        // outer document.
        let next_number = state.footnote_tracker.borrow().next_number();
        let nested_tracker = Rc::new(RefCell::new(state.footnote_tracker.borrow_mut().nested()));
        let outer_tracker = std::mem::replace(&mut state.footnote_tracker, nested_tracker);
        let outer_attributes = Rc::clone(&state.document_attributes);
        let outer_parent_attributes = state
            .nested_parent_attributes
            .replace(Rc::clone(&state.document_attributes));
        let outer_hardbreaks = state.hardbreaks;
        let outer_reftext = state.body_reftext_source;
        let outer_context = std::mem::replace(&mut state.block_context, BlockContext::Document);
        let outer_toc_len = state.toc_entries.len();
        let outer_pending_callouts = std::mem::take(&mut state.pending_callouts);

        initial_attributes = crate::document_attribute::initialize_nested_attributes(Rc::make_mut(
            &mut state.document_attributes,
        ));

        let result = document_parser::nested_document_blocks(
            content,
            state,
            cell_start_offset,
            &mut initial_attributes,
        );

        if result.is_err() {
            state.footnote_tracker.borrow_mut().discard_definitions();
            outer_tracker.borrow_mut().set_next_number(next_number);
        }
        footnotes = Some(std::mem::take(
            &mut state.footnote_tracker.borrow_mut().footnotes,
        ));
        state.footnote_tracker = outer_tracker;
        state.document_attributes = outer_attributes;
        state.nested_parent_attributes = outer_parent_attributes;
        state.hardbreaks = outer_hardbreaks;
        state.body_reftext_source = outer_reftext;
        state.block_context = outer_context;
        state.toc_entries.truncate(outer_toc_len);
        state.pending_callouts = outer_pending_callouts;
        result
    } else {
        Ok(parse_normal_cell(
            content,
            state,
            cell_start_offset,
            spec.is_duplication && spec.duplication_count > 1,
            head,
            prepared,
        ))
    }
    .unwrap_or_else(|error| {
        adjust_and_log_parse_error(
            &error,
            content,
            cell_start_offset,
            state,
            "Failed parsing table cell content as blocks",
        );
        Ok(Vec::new())
    })?;
    let mut column = TableCell::with_format(
        blocks,
        spec.colspan,
        spec.rowspan,
        spec.halign,
        spec.valign,
        spec.style,
    );
    column.initial_attributes = initial_attributes;
    column.footnotes = footnotes;
    Ok(column)
}

pub(super) fn normalize_nested_header<'a>(
    state: &mut ParserState<'a>,
    header: Vec<Result<Block<'a>, Error>>,
    initial_attributes: &mut Vec<(AttributeName<'a>, DocumentAttributeAssignment<'a>)>,
) -> Result<Vec<Block<'a>>, Error> {
    let mut header = header.into_iter().collect::<Result<Vec<_>, _>>()?;
    let normalized = crate::document_attribute::normalize_toc_attributes(Rc::make_mut(
        &mut state.document_attributes,
    ));
    // Header entries replay their normalized values when converters enter the cell.
    for block in &mut header {
        if let Block::DocumentAttribute(event) = block
            && event.is_accepted()
            && let Some((_, assignment)) = normalized.iter().find(|(name, _)| *name == event.name)
        {
            *event = DocumentAttribute::accepted(
                event.name.clone(),
                assignment.clone(),
                event.location.clone(),
            );
        }
    }
    initial_attributes.extend(normalized);
    Ok(header)
}
