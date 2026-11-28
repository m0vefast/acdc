//! Table readings that must match Asciidoctor 2.0.26 (L2a), one case per class the
//! table differential found (user decision 2026-11-23: the table-structure group is
//! fixed in acdc). Each expected value is Asciidoctor's own reading of the input.

use acdc_parser::{
    Options, SafeMode,
    ast::{BlockKind, TableRef},
    parse,
};

type Error = Box<dyn std::error::Error>;

fn with_table<T>(source: &str, f: impl FnOnce(TableRef<'_>) -> Result<T, Error>) -> Result<T, Error> {
    let parsed = parse(source, &Options::builder().with_safe_mode(SafeMode::Unsafe).build()?)?;
    let table = parsed
        .document()
        .blocks()
        .find_map(|block| match block.kind() {
            BlockKind::Table(table) => Some(table),
            _ => None,
        })
        .ok_or("missing table")?;
    f(table)
}

/// Rows as their cells' block counts: header first (if any), then body, then footer.
fn shape(table: TableRef<'_>) -> (bool, Vec<Vec<usize>>) {
    let rows = table
        .header()
        .into_iter()
        .chain(table.rows())
        .chain(table.footer())
        .map(|row| row.cells().map(|c| c.blocks().count()).collect())
        .collect();
    (table.header().is_some(), rows)
}

/// tables_test.rb 'should not split paragraph at line containing only {blank} that is
/// directly adjacent to non-blank lines': one cell, one paragraph.
#[test]
fn a_line_holding_only_blank_stays_inside_the_paragraph() -> Result<(), Error> {
    let source = "|===\n|paragraph\n{blank}\nstill one paragraph\n{blank}\nstill one paragraph\n|===\n";
    with_table(source, |t| {
        assert_eq!(shape(t), (false, vec![vec![1]]));
        Ok(())
    })
}

/// `Table::Cell#content` (table.rb:371) reads whether a cell splits on its raw text and
/// splits the substituted text: once the cell holds a real blank line, a `{blank}` line
/// splits too. Asciidoctor: 3 paragraphs (outside a table the same lines are 2); acdc
/// reads 2. Ledgered, not fixed (user decision 2026-11-23: rare, no text lost).
#[test]
#[ignore = "ledgered L2a divergence, user decision 2026-11-23"]
fn a_blank_line_holding_only_blank_splits_a_cell_that_holds_a_real_blank_line() -> Result<(), Error> {
    with_table("|===\n|a\n{blank}\nb\n\nc\n|===\n", |t| {
        assert_eq!(shape(t), (false, vec![vec![3]]));
        Ok(())
    })
}

fn first_cell_start(t: TableRef<'_>) -> Result<(u32, u32), Error> {
    let cell = t.header().into_iter().chain(t.rows()).next().ok_or("no row")?.cells().next().ok_or("no cell")?;
    let start = cell.location().start();
    Ok((start.line(), start.column()))
}

fn first_cell_kinds(t: TableRef<'_>) -> Result<Vec<&'static str>, Error> {
    let cell = t.header().into_iter().chain(t.rows()).next().ok_or("no row")?.cells().next().ok_or("no cell")?;
    Ok(cell
        .blocks()
        // acdc keeps an indented (literal) paragraph as a paragraph styled `literal`.
        .map(|b| match b.kind() {
            BlockKind::Paragraph(p) if p.style() == Some("literal") => "literal",
            BlockKind::Paragraph(_) => "paragraph",
            BlockKind::Literal(_) => "literal",
            _ => "other",
        })
        .collect())
}

/// tables_test.rb 'should preserve leading spaces but not leading newlines or trailing
/// spaces in literal table cells': the cell's text is `  one\n  two\nthree`, so it
/// starts at line 4, column 1.
#[test]
fn a_literal_cell_keeps_its_leading_spaces_in_its_location() -> Result<(), Error> {
    let source = "[cols=2*]\n|===\nl|\n  one\n  two\nthree\n\n  | normal\n|===\n";
    with_table(source, |t| {
        assert_eq!(first_cell_start(t)?, (4, 1));
        Ok(())
    })
}

/// tables_test.rb 'should preserve leading indentation in contents of AsciiDoc table
/// cell if contents starts with newline' / 'should interpret leading indent if first
/// cell is AsciiDoc and there is no implicit header': an indented first line is a
/// literal paragraph; by cell style and by column style.
#[test]
fn an_asciidoc_cell_starting_on_its_own_line_keeps_its_indent() -> Result<(), Error> {
    for (source, line) in [("|===\na|\n $ command\na| paragraph\n|===\n", 3), ("[cols=\"1a,1\"]\n|===\n|\n  literal\n| normal\n|===\n", 4)] {
        with_table(source, |t| {
            assert_eq!(first_cell_kinds(t)?, vec!["literal"], "{source:?}");
            assert_eq!(first_cell_start(t)?, (line, 1), "{source:?}");
            Ok(())
        })?;
    }
    Ok(())
}

/// An AsciiDoc cell whose text starts on the separator's line is left-stripped
/// (Asciidoctor `lstrip`): a paragraph, located at its first character.
#[test]
fn an_asciidoc_cell_starting_on_the_separator_line_is_left_stripped() -> Result<(), Error> {
    with_table("|===\na|   x\n|===\n", |t| {
        assert_eq!(first_cell_kinds(t)?, vec!["paragraph"]);
        assert_eq!(first_cell_start(t)?, (2, 6));
        Ok(())
    })
}

/// An indented first line of a document is a literal paragraph (Asciidoctor).
#[test]
fn an_indented_first_line_is_a_literal_paragraph() -> Result<(), Error> {
    for (source, want) in [("para\n\n $ command\n", vec![false, true]), (" $ command\n", vec![true])] {
        let parsed = parse(source, &Options::default())?;
        let kinds: Vec<bool> = parsed.document().blocks().map(|b| matches!(b.kind(), BlockKind::Paragraph(p) if p.style() == Some("literal"))).collect();
        assert_eq!(kinds, want, "{source:?}");
    }
    Ok(())
}

/// tables_test.rb 'blank cols attribute should be ignored' / 'empty cols attribute should
/// be ignored': the first line counts two columns, so three rows of two.
#[test]
fn a_blank_cols_attribute_is_ignored() -> Result<(), Error> {
    for cols in ["\" \"", "\"\""] {
        let source = format!("[cols={cols}]\n|===\n|one |two\n|1 |2 |a |b\n|===\n");
        with_table(&source, |t| {
            assert_eq!(shape(t), (false, vec![vec![1, 1], vec![1, 1], vec![1, 1]]), "{cols}");
            Ok(())
        })?;
    }
    Ok(())
}

/// Rows of a CSV / DSV table close when the column count is reached, not at a line end:
/// short records flow on, long ones wrap (Asciidoctor `ParserContext#close_cell`).
#[test]
fn line_format_rows_close_by_column_count() -> Result<(), Error> {
    for (source, want) in [
        ("[cols=\"2\",options=\"header\"]\n:===\nA\na\nb\nc\n:===\n", (true, vec![vec![1, 1], vec![1, 1]])),
        (",===\na,b\nc\nd\n,===\n", (false, vec![vec![1, 1], vec![1, 1]])),
        ("[cols=2]\n,===\na,b,c,d\n,===\n", (false, vec![vec![1, 1], vec![1, 1]])),
        ("[cols=\"2\",options=\"header,footer\"]\n:===\nA\na\n:===\n", (true, vec![vec![1, 1]])),
    ] {
        with_table(source, |t| {
            assert_eq!(shape(t), want, "{source:?}");
            Ok(())
        })?;
    }
    Ok(())
}

/// A line format's implicit header needs only the blank line after the first line: a
/// one-column DSV table has one (Asciidoctor `parse_table`).
#[test]
fn a_one_column_dsv_table_has_an_implicit_header() -> Result<(), Error> {
    with_table("[options=\"footer\"]\n:===\na\n\na\n:===\n", |t| {
        assert_eq!(shape(t), (true, vec![vec![1], vec![1]]));
        assert!(t.footer().is_some(), "the second row is the footer");
        Ok(())
    })
}

/// tables_test.rb 'no implicit header row if cell in first line is quoted and spans
/// multiple lines': the blank line is inside the quoted field.
#[test]
fn a_quoted_first_field_spanning_lines_makes_no_implicit_header() -> Result<(), Error> {
    with_table("[cols=2*l]\n,===\n\"A1\n\nA1 continued\",B1\nA2,B2\n,===\n", |t| {
        assert_eq!(shape(t), (false, vec![vec![1, 1], vec![1, 1]]));
        Ok(())
    })
}

/// The same lines outside a table: one paragraph (Asciidoctor).
#[test]
fn a_line_holding_only_blank_stays_inside_a_plain_paragraph() -> Result<(), Error> {
    let parsed = parse("paragraph\n{blank}\nstill one paragraph\n", &Options::default())?;
    assert_eq!(parsed.document().blocks().count(), 1);
    Ok(())
}

/// `Table::ParserContext#close_cell` / `Table::Cell` strip a cell's text with Ruby's
/// `String#strip`: NUL, `\t`, `\n`, `\v`, `\f`, `\r` and space. A no-break space or another
/// Unicode space is text. Each row: a cell's separator line, the column the text starts at, its
/// length in characters.
#[test]
fn a_cell_is_stripped_of_ascii_whitespace_only() -> Result<(), Error> {
    for (row, column, chars) in [
        ("| zq |B", 3, 2),
        ("|\tzq |B", 3, 2),
        ("|\u{a0}zq |B", 2, 3),
        ("| \u{a0} |B", 3, 1),
        ("|\u{2003}zq\u{2003} |B", 2, 4),
        ("|zq\u{a0} |B", 2, 3),
    ] {
        with_table(&format!("|===\n{row}\n|===\n"), |t| {
            let cell = t.rows().next().ok_or("no row")?.cells().next().ok_or("no cell")?;
            let (start, end) = (cell.location().start(), cell.location().end());
            assert_eq!((start.line(), start.column(), end.column() + 1 - start.column()), (2, column, chars), "{row:?}");
            Ok(())
        })?;
    }
    Ok(())
}

/// Asciidoctor strips text with Ruby's `strip` / `rstrip` (ASCII whitespace): a cell or a
/// paragraph holding only a no-break space is text; one holding only spaces is empty. Each row:
/// the source, then the first cell's blocks and the inline nodes of its first paragraph.
#[test]
fn a_cell_holding_only_a_no_break_space_is_a_paragraph_with_text() -> Result<(), Error> {
    for (source, blocks, inlines) in [
        ("|===\n|\u{a0} |B\n|===\n", 1, 1),
        ("|===\n| \u{a0} |B\n|===\n", 1, 1),
        ("|===\n|\u{2003} |B\n|===\n", 1, 1),
        ("|===\n|   |B\n|===\n", 0, 0),
        ("|===\n|x |B\n|===\n", 1, 1),
    ] {
        with_table(source, |t| {
            let cell = t.rows().next().ok_or("no row")?.cells().next().ok_or("no cell")?;
            let first = cell.blocks().next();
            let n = match first.map(|b| b.kind()) {
                Some(BlockKind::Paragraph(p)) => p.content().inlines().count(),
                _ => 0,
            };
            assert_eq!((cell.blocks().count(), n), (blocks, inlines), "{source:?}");
            Ok(())
        })?;
    }
    Ok(())
}

/// The same outside a table: a paragraph holding only a no-break space draws it.
#[test]
fn a_paragraph_holding_only_a_no_break_space_keeps_it() -> Result<(), Error> {
    let parsed = parse("\u{a0}\n", &Options::default())?;
    let block = parsed.document().blocks().next().ok_or("no block")?;
    let BlockKind::Paragraph(p) = block.kind() else { return Err("not a paragraph".into()) };
    assert_eq!(p.content().inlines().count(), 1);
    Ok(())
}

/// A cell's text as read: trimmed with Ruby's `strip`, an escaped separator unescaped (the
/// separator `\|`, or `\!` in a `!` table), every other backslash kept.
#[test]
fn a_cell_text_is_trimmed_and_unescaped() -> Result<(), Error> {
    for (source, texts) in [
        ("|===\n| a\\|b |c\n|===\n", vec!["a|b", "c"]),
        ("|===\n|\u{a0}x\u{a0} | \\*y\n|===\n", vec!["\u{a0}x\u{a0}", "\\*y"]),
        // A no-break space ending the line is text too (Asciidoctor reads a line by `rstrip`).
        ("|===\n| a |  \u{a0} \n|===\n", vec!["a", "\u{a0}"]),
        ("|===\n| a | \u{3000}\n|===\n", vec!["a", "\u{3000}"]),
        // A specifier stands after whitespace or at a line's start (Asciidoctor `CellSpecEndRx`):
        // `|2+|z` is a cell `2+`, `| 2+|z` an empty cell before a `2+` one.
        ("|===\n|   |2+|z\n|===\n", vec!["", "2+", "z"]),
        ("|===\n|   | 2+|z\n|===\n", vec!["", "", "z"]),
        ("[cols=2*]\n!===\n! p\\!q ! r\n!===\n", vec!["p!q", "r"]),
    ] {
        with_table(source, |t| {
            let got: Vec<&str> = t.rows().flat_map(|r| r.cells().map(|c| c.text())).collect();
            assert_eq!(got, texts, "{source:?}");
            Ok(())
        })?;
    }
    Ok(())
}