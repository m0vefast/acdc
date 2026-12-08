//! A table holds at most 100,000 cells: the cells written and the ones its numbers (`cols`,
//! `k*`, a span, a copy count) ask for, together. Rows and columns have no bound of their own
//! (Glyph DECISIONS D688). Past it the document is refused with a located error.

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
fn column_multiplier_reads_past_one_hundred_and_refuses_past_the_cell_bound() -> TestResult {
    assert_eq!(table_shape("[cols=\"101*\"]\n|===\n101*| A\n|===\n")?, (101, vec![101]));
    assert_table_limit(
        "[cols=\"100001*\"]\n|===\n| A\n|===\n",
        "table column count request of 100001 exceeds the maximum of 100000",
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
fn cell_duplication_reads_past_one_hundred_and_refuses_past_the_cell_bound() -> TestResult {
    assert_eq!(table_shape("|===\n101*| Same\n|===\n")?, (0, vec![101]));
    assert_table_limit(
        "|===\n100001*| Same\n|===\n",
        "table cell duplication request of 100001 exceeds the maximum of 100000",
        2,
    )
}

#[test]
fn column_span_reads_past_one_hundred_and_refuses_past_the_cell_bound() -> TestResult {
    assert_eq!(table_shape("|===\n101+| Spans\n|===\n")?, (0, vec![1]));
    assert_table_limit(
        "|===\n100001+| Too wide\n|===\n",
        "table column span request of 100001 exceeds the maximum of 100000",
        2,
    )
}

#[test]
fn row_span_reads_past_one_thousand_and_refuses_past_the_cell_bound() -> TestResult {
    let mut tall = String::from("[cols=\"2*\"]\n|===\n.1001+| Spans | b0\n");
    for r in 1..1001 {
        tall.push_str(&format!("| b{r}\n"));
    }
    tall.push_str("|===\n");
    assert_eq!(table_shape(&tall)?, (2, [vec![2], vec![1; 1000]].concat()));
    assert_table_limit(
        "|===\n.100001+| Too tall\n|===\n",
        "table row span request of 100001 exceeds the maximum of 100000",
        2,
    )
}

#[test]
fn spans_and_copies_together_refused_past_the_cell_bound() -> TestResult {
    assert_table_limit(
        "|===\n317.317+| Too big\n|===\n",
        "table cell count request of 100489 exceeds the maximum of 100000",
        2,
    )?;
    assert_table_limit(
        "|===\n60000*| a\n40001*| b\n|===\n",
        "table cell count request of 100001 exceeds the maximum of 100000",
        3,
    )
}

#[test]
fn written_cells_count_toward_the_cell_bound() -> TestResult {
    assert_table_limit(
        &psv_table_with_rows(1_001, 100, "100*| Same"),
        "table cell count request of 100100 exceeds the maximum of 100000",
        1003,
    )?;
    let mut csv = String::from(",===\n");
    for _ in 0..1_001 {
        csv.push_str(&["cell"; 100].join(","));
        csv.push('\n');
    }
    csv.push_str(",===\n");
    assert_table_limit(&csv, "table cell count request of 100001 exceeds the maximum of 100000", 1002)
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
fn table_accepts_the_full_one_hundred_thousand_cell_boundary() -> TestResult {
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
