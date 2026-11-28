//! Every table cell carries the source location of its trimmed content. An
//! empty cell's location is empty: it starts just past the cell's separator (the
//! field start for CSV/TSV) and ends, inclusively, on the character before.

use acdc_parser::{
    Options, SafeMode,
    ast::{BlockKind, TableCellRef},
    parse,
};
use rstest::rstest;

type Error = Box<dyn std::error::Error>;

#[derive(Debug, PartialEq)]
enum Cell {
    Text(String),
    Empty(usize),
}

fn text(s: &str) -> Cell {
    Cell::Text(s.to_string())
}

/// Byte offset of a one-based line/column (columns count Unicode scalar values), the
/// coordinates a reader of the serialized location has: absolute offsets name the
/// preprocessed buffer, whose lines lost their trailing whitespace.
fn offset(source: &str, line: u32, column: u32) -> Result<usize, Error> {
    let start: usize = source
        .split_inclusive('\n')
        .take(line as usize - 1)
        .map(str::len)
        .sum();
    let rest = source.get(start..).ok_or("line out of range")?;
    let skip: usize = rest
        .chars()
        .take(column as usize - 1)
        .map(char::len_utf8)
        .sum();
    Ok(start + skip)
}

fn cell(source: &str, cell: TableCellRef<'_>) -> Result<Cell, Error> {
    let loc = cell.location();
    let start = offset(source, loc.start().line(), loc.start().column())?;
    let end = offset(source, loc.end().line(), loc.end().column())?;
    let end_char = source
        .get(end..)
        .and_then(|s| s.chars().next())
        .ok_or("end out of range")?;
    let past_end = end + end_char.len_utf8();
    if end < start {
        assert_eq!(
            past_end, start,
            "an empty location ends on the character before its start"
        );
        return Ok(Cell::Empty(start));
    }
    Ok(Cell::Text(
        source.get(start..past_end).ok_or("bad span")?.to_string(),
    ))
}

fn cells(source: &str) -> Result<Vec<Vec<Cell>>, Error> {
    let parsed = parse(
        source,
        &Options::builder()
            .with_safe_mode(SafeMode::Unsafe)
            .build()?,
    )?;
    let table = parsed
        .document()
        .blocks()
        .find_map(|block| match block.kind() {
            BlockKind::Table(table) => Some(table),
            _ => None,
        })
        .ok_or("missing table")?;
    table
        .header()
        .into_iter()
        .chain(table.rows())
        .chain(table.footer())
        .map(|row| row.cells().map(|c| cell(source, c)).collect())
        .collect()
}

/// The offset just past the `n`-th (0-based) occurrence of `needle`.
fn past(source: &str, needle: &str, n: usize) -> usize {
    source
        .match_indices(needle)
        .nth(n)
        .map(|(at, s)| at + s.len())
        .unwrap_or(usize::MAX)
}

#[rstest]
#[case::psv_leading("[cols=2]\n|===\n| | x\n|===\n", vec![vec![Cell::Empty(past("[cols=2]\n|===\n| | x\n|===\n", "\n|", 1)), text("x")]])]
#[case::psv_middle("[cols=3]\n|===\n|a |  |b\n|===\n", vec![vec![text("a"), Cell::Empty(past("[cols=3]\n|===\n|a |  |b\n|===\n", "a |", 0)), text("b")]])]
#[case::psv_trailing("[cols=2]\n|===\n|a |\n|===\n", vec![vec![text("a"), Cell::Empty(past("[cols=2]\n|===\n|a |\n|===\n", "a |", 0))]])]
#[case::psv_trailing_whitespace_line("[cols=2]\n|===\n|a |   \n|b |c\n|===\n", vec![
    vec![text("a"), Cell::Empty(past("[cols=2]\n|===\n|a |   \n|b |c\n|===\n", "a |", 0))],
    vec![text("b"), text("c")],
])]
#[case::psv_only("[cols=2]\n|===\n|\n|\n|===\n", vec![vec![Cell::Empty(past("[cols=2]\n|===\n|\n|\n|===\n", "\n|", 1)), Cell::Empty(past("[cols=2]\n|===\n|\n|\n|===\n", "\n|", 2))]])]
#[case::psv_escaped_neighbour("[cols=3]\n|===\n|a\\|b | |c\n|===\n", vec![vec![text("a\\|b"), Cell::Empty(past("[cols=3]\n|===\n|a\\|b | |c\n|===\n", "b |", 0)), text("c")]])]
#[case::psv_multi_line_asciidoc("[cols=2]\n|===\na|one\n\ntwo |\n|===\n", vec![vec![text("one\n\ntwo"), Cell::Empty(past("[cols=2]\n|===\na|one\n\ntwo |\n|===\n", "two |", 0))]])]
#[case::psv_duplicated_empty("[cols=4]\n|===\n3*| |d\n|===\n", vec![vec![
    Cell::Empty(past("[cols=4]\n|===\n3*| |d\n|===\n", "3*|", 0)),
    Cell::Empty(past("[cols=4]\n|===\n3*| |d\n|===\n", "3*|", 0)),
    Cell::Empty(past("[cols=4]\n|===\n3*| |d\n|===\n", "3*|", 0)),
    text("d"),
]])]
#[case::separator_bang("[separator=!,cols=3]\n|===\n!a ! !b\n|===\n", vec![vec![text("a"), Cell::Empty(past("[separator=!,cols=3]\n|===\n!a ! !b\n|===\n", "a !", 0)), text("b")]])]
#[case::separator_semicolon("[separator=;,cols=3]\n|===\n;a ; ;b\n;;c;\n|===\n", vec![
    vec![text("a"), Cell::Empty(past("[separator=;,cols=3]\n|===\n;a ; ;b\n;;c;\n|===\n", "a ;", 0)), text("b")],
    vec![Cell::Empty(past("[separator=;,cols=3]\n|===\n;a ; ;b\n;;c;\n|===\n", "\n;", 1)), text("c"), Cell::Empty(past("[separator=;,cols=3]\n|===\n;a ; ;b\n;;c;\n|===\n", "c;", 0))],
])]
#[case::csv(",===\n,a,\nb,,c\n,===\n", vec![
    vec![Cell::Empty(5), text("a"), Cell::Empty(8)],
    vec![text("b"), Cell::Empty(11), text("c")],
])]
// The blank line under a CSV header row belongs to no field (register row 5, 2026-11-22).
#[case::csv_blank_line_after_header("[format=csv]\n|===\nname,role\n\nann,dev\n|===\n", vec![
    vec![text("name"), text("role")],
    vec![text("ann"), text("dev")],
])]
#[case::dsv(":===\n:a:\nb::c\n:===\n", vec![
    vec![Cell::Empty(5), text("a"), Cell::Empty(8)],
    vec![text("b"), Cell::Empty(11), text("c")],
])]
#[case::dsv_escaped_neighbour(":===\na\\:b::c\n:===\n", vec![vec![text("a\\:b"), Cell::Empty(10), text("c")]])]
// A line's trailing tab is whitespace the reader strips (asciidoctor), so TSV has no trailing empty field.
#[case::tsv("[format=tsv]\n|===\n\ta\tb\nc\t\td\n|===\n", vec![
    vec![Cell::Empty(18), text("a"), text("b")],
    vec![text("c"), Cell::Empty(25), text("d")],
])]
fn every_cell_has_its_content_location(
    #[case] source: &str,
    #[case] want: Vec<Vec<Cell>>,
) -> Result<(), Error> {
    assert_eq!(cells(source)?, want, "source={source:?}");
    Ok(())
}

/// A cell's opener: its specifier and the delimiter it stands before (`.2+^.>s|`, `a|`, `|`).
/// The copies a `N*` specifier makes share one opener, as they share one content. Formats
/// with no specifier (CSV, TSV, DSV) open no cell: an empty location at the cell's start.
fn opener(source: &str, cell: TableCellRef<'_>) -> Result<Cell, Error> {
    let loc = cell.spec_location();
    let start = offset(source, loc.start().line(), loc.start().column())?;
    let end = offset(source, loc.end().line(), loc.end().column())?;
    let end_char = source.get(end..).and_then(|s| s.chars().next()).ok_or("end out of range")?;
    let past_end = end + end_char.len_utf8();
    if end < start {
        return Ok(Cell::Empty(start));
    }
    Ok(Cell::Text(source.get(start..past_end).ok_or("bad span")?.to_string()))
}

fn openers(source: &str) -> Result<Vec<Vec<Cell>>, Error> {
    let parsed = parse(source, &Options::builder().with_safe_mode(SafeMode::Unsafe).build()?)?;
    let table = parsed
        .document()
        .blocks()
        .find_map(|block| match block.kind() {
            BlockKind::Table(table) => Some(table),
            _ => None,
        })
        .ok_or("missing table")?;
    table
        .header()
        .into_iter()
        .chain(table.rows())
        .chain(table.footer())
        .map(|row| row.cells().map(|c| opener(source, c)).collect())
        .collect()
}

#[rstest]
#[case::plain("|===\n|a |b\n|===\n", vec![vec![text("|"), text("|")]])]
#[case::spans_alignment_style("[cols=2]\n|===\n.2+^.>s|tall |x\n|y\n|===\n", vec![vec![text(".2+^.>s|"), text("|")], vec![text("|")]])]
#[case::colspan_mid_line("[cols=3]\n|===\n|a 2+|b\n|===\n", vec![vec![text("|"), text("2+|")]])]
#[case::duplication("[cols=4]\n|===\n3*|dup |d\n|===\n", vec![vec![text("3*|"), text("3*|"), text("3*|"), text("|")]])]
#[case::asciidoc_style("[cols=2]\n|===\na|one\n|two\n|===\n", vec![vec![text("a|"), text("|")]])]
#[case::separator_bang("[separator=!,cols=2]\n|===\n!a h!b\n|===\n", vec![vec![text("!"), text("h!")]])]
#[case::csv(",===\na,b\n,===\n", vec![vec![Cell::Empty(5), Cell::Empty(7)]])]
fn every_cell_has_its_opener_location(#[case] source: &str, #[case] want: Vec<Vec<Cell>>) -> Result<(), Error> {
    assert_eq!(openers(source)?, want, "source={source:?}");
    Ok(())
}

/// A first row a blank line ends, with nothing after it, is the header (asciidoctor 2.0.26:
/// `<thead>`; register row 1, 2026-11-22: the rows under it were all deleted).
#[test]
fn a_first_row_with_only_a_blank_line_after_it_is_the_header() -> Result<(), Error> {
    let source = "|===\n| A | B\n\n|===\n";
    let parsed = parse(source, &Options::builder().with_safe_mode(SafeMode::Unsafe).build()?)?;
    let table = parsed
        .document()
        .blocks()
        .find_map(|block| match block.kind() {
            BlockKind::Table(table) => Some(table),
            _ => None,
        })
        .ok_or("missing table")?;
    assert!(table.header().is_some(), "the first row is the header");
    assert_eq!(table.rows().count(), 0, "no body row");
    Ok(())
}

/// A single row with no blank line after it is body (asciidoctor; register row 6).
#[test]
fn a_single_row_with_no_blank_line_is_body() -> Result<(), Error> {
    for source in ["|===\n| a | b\n|===\n", "|===\n| a | b\n|==="] {
        let parsed = parse(source, &Options::builder().with_safe_mode(SafeMode::Unsafe).build()?)?;
        let table = parsed
            .document()
            .blocks()
            .find_map(|block| match block.kind() {
                BlockKind::Table(table) => Some(table),
                _ => None,
            })
            .ok_or("missing table")?;
        assert!(table.header().is_none(), "no header: {source:?}");
        assert_eq!(table.rows().count(), 1, "one body row: {source:?}");
    }
    Ok(())
}

#[test]
fn a_table_after_an_include_keeps_cell_locations_in_the_main_source() -> Result<(), Error> {
    let source = "include::missing.adoc[]\n\n[cols=2]\n|===\n|a |\n|===\n";
    let got = cells(source)?;
    assert_eq!(
        got,
        vec![vec![text("a"), Cell::Empty(past(source, "a |", 0))]]
    );
    Ok(())
}

/// A cell's own style is what its specifier writes; the column's style reaches `style` alone.
#[test]
fn own_style_is_the_cells_specifier_alone() -> Result<(), Error> {
    use acdc_parser::ColumnStyle;
    let source = "[cols=\"1h,1m,1\"]\n|===\n| A | B | C\n\n| d\ns| e\na| f\n\nd| g\n| h\n| i\n|===\n";
    let parsed = parse(source, &Options::builder().with_safe_mode(SafeMode::Unsafe).build()?)?;
    let table = parsed
        .document()
        .blocks()
        .find_map(|block| match block.kind() {
            BlockKind::Table(table) => Some(table),
            _ => None,
        })
        .ok_or("missing table")?;
    let got: Vec<Vec<(Option<ColumnStyle>, Option<ColumnStyle>)>> = table
        .rows()
        .map(|row| row.cells().map(|c| (c.style(), c.own_style())).collect())
        .collect();
    assert_eq!(
        got,
        vec![
            vec![
                (Some(ColumnStyle::Header), None),
                (Some(ColumnStyle::Strong), Some(ColumnStyle::Strong)),
                (Some(ColumnStyle::AsciiDoc), Some(ColumnStyle::AsciiDoc)),
            ],
            vec![
                (Some(ColumnStyle::Default), Some(ColumnStyle::Default)),
                (Some(ColumnStyle::Monospace), None),
                (None, None),
            ],
        ]
    );
    let header: Vec<Option<ColumnStyle>> = table.header().ok_or("no header")?.cells().map(|c| c.own_style()).collect();
    assert_eq!(header, vec![None, None, None]);
    Ok(())
}
