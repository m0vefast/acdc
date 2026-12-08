//! Rows and cells written in the source have no bound, as in asciidoctor. A number the author
//! writes (`cols`, `k*`, a span, a copy count) asks for cells with nothing in the source behind
//! them; past a million it is refused with a located error rather than run out of memory
//! (Glyph DECISIONS D685).

use std::error::Error as StdError;

use acdc_parser::{
    CompatibilityMode, Error, Options,
    ast::{BlockKind, BlockRef},
    parse,
};

type TestResult = Result<(), Box<dyn StdError>>;

/// The table's column count, then each body row's cell count.
fn table_shape(input: &str) -> Result<(usize, Vec<usize>), Box<dyn StdError>> {
    let parsed = parse(input, &Options::default())?;
    let Some(BlockKind::Table(table)) = parsed.document().blocks().next().map(BlockRef::kind) else {
        return Err("expected a table".into());
    };
    Ok((table.columns().count(), table.rows().map(|row| row.cells().count()).collect()))
}

fn assert_table_limit(input: &str, expected_message: &str, expected_line: u32) -> TestResult {
    let Err(error) = parse(input, &Options::default()) else {
        return Err("expected table resource limit to reject the document".into());
    };
    let Error::Parse(location, message) = error else {
        return Err(format!("unexpected parse error: {error:?}").into());
    };
    assert_eq!(message, expected_message);
    assert_eq!(location.location.start.line, expected_line);
    Ok(())
}

fn psv_table_with_rows(rows: usize, columns: usize, row: &str) -> String {
    let mut input = format!("[cols=\"{columns}*\"]\n|===\n");
    for _ in 0..rows {
        input.push_str(row);
        input.push('\n');
    }
    input.push_str("|===\n");
    input
}

fn csv_table_with_columns(columns: usize) -> String {
    let row = std::iter::repeat_n("cell", columns)
        .collect::<Vec<_>>()
        .join(",");
    format!(",===\n{row}\n,===\n")
}

#[test]
fn column_multiplier_reads_past_one_hundred_and_refuses_past_a_million() -> TestResult {
    assert_eq!(table_shape("[cols=\"101*\"]\n|===\n101*| A\n|===\n")?, (101, vec![101]));
    assert_table_limit(
        "[cols=\"1000001*\"]\n|===\n| A\n|===\n",
        "table column count request of 1000001 exceeds the maximum of 1000000",
        2,
    )
}

#[test]
fn overflowing_column_multiplier_is_no_spec() -> TestResult {
    let oversized = format!("{}0", usize::MAX);
    let input = format!("[cols=\"{oversized}*\"]\n|===\n| A | B\n|===\n");
    assert_eq!(table_shape(&input)?, (0, vec![2]));
    Ok(())
}

#[test]
fn cell_duplication_reads_past_one_hundred_and_refuses_past_a_million() -> TestResult {
    assert_eq!(table_shape("|===\n101*| Same\n|===\n")?, (0, vec![101]));
    assert_table_limit(
        "|===\n1000001*| Same\n|===\n",
        "table cell duplication request of 1000001 exceeds the maximum of 1000000",
        2,
    )
}

#[test]
fn column_span_reads_past_one_hundred_and_refuses_past_a_million() -> TestResult {
    assert_eq!(table_shape("|===\n101+| Spans\n|===\n")?, (0, vec![1]));
    assert_table_limit(
        "|===\n1000001+| Too wide\n|===\n",
        "table column span request of 1000001 exceeds the maximum of 1000000",
        2,
    )
}

#[test]
fn row_span_reads_past_one_thousand_and_refuses_past_a_million() -> TestResult {
    let mut tall = String::from("[cols=\"2*\"]\n|===\n.1001+| Spans | b0\n");
    for r in 1..1001 {
        tall.push_str(&format!("| b{r}\n"));
    }
    tall.push_str("|===\n");
    assert_eq!(table_shape(&tall)?, (2, [vec![2], vec![1; 1000]].concat()));
    assert_table_limit(
        "|===\n.1000001+| Too tall\n|===\n",
        "table row span request of 1000001 exceeds the maximum of 1000000",
        2,
    )
}

#[test]
fn spans_and_copies_together_refused_past_a_million_cells() -> TestResult {
    assert_table_limit(
        "|===\n1000.1001+| Too big\n|===\n",
        "table cell count request of 1000999 exceeds the maximum of 1000000",
        2,
    )?;
    assert_table_limit(
        "|===\n600000*| a\n400003*| b\n|===\n",
        "table cell count request of 1000001 exceeds the maximum of 1000000",
        3,
    )
}

#[test]
fn table_reads_every_row_past_one_thousand() -> TestResult {
    assert_eq!(table_shape(&psv_table_with_rows(1_001, 1, "| Cell"))?, (1, vec![1; 1_001]));
    Ok(())
}

#[test]
fn csv_row_reads_every_column_past_one_hundred() -> TestResult {
    assert_eq!(table_shape(&csv_table_with_columns(101))?, (0, vec![101]));
    Ok(())
}

#[test]
fn table_reads_one_hundred_thousand_cells() -> TestResult {
    assert_eq!(table_shape(&psv_table_with_rows(1_000, 100, "100*| Same"))?, (100, vec![100; 1_000]));
    Ok(())
}

#[test]
fn column_width_limits_preserve_valid_boundaries_and_report_oversized_values() -> TestResult {
    for mode in [CompatibilityMode::Asciidoctor, CompatibilityMode::Draft] {
        let options = Options::builder().with_compatibility_mode(mode).build()?;
        for columns in ["0,0", "0,~", "4294967295,1", "2*4294967295%,~"] {
            let source = format!("[cols=\"{columns}\"]\n|===\n|A |B |C\n|===\n");
            assert!(parse(&source, &options).is_ok(), "{columns}");
        }
        for width in ["4294967296", "9999999999999999999999999999999999"] {
            for columns in [
                format!("{width},1"),
                format!("2*<.>{width}a,~"),
                format!("{width}%,~"),
            ] {
                let source = format!("[cols=\"{columns}\"]\n|===\n|A |B\n|===\n");
                let parsed = parse(&source, &options)?;
                let warning = parsed.source_recovery().ok_or("expected width recovery")?;
                assert!(warning.kind.to_string().contains(width));
                assert_eq!(
                    warning
                        .location
                        .as_ref()
                        .ok_or("expected width location")?
                        .location
                        .start
                        .line,
                    2
                );
            }
        }
    }
    Ok(())
}
