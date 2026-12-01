//! Where each column's `cols` entry is written: the record, the specifier after any `k*`,
//! and the width (empty where a width would go), as byte ranges of the value.

use acdc_parser::{
    Options,
    ast::{BlockKind, StructuralRef},
    parse,
};

type Error = Box<dyn std::error::Error>;

/// Per column: record text, specifier text, width text, width start in the value.
type Written = Vec<(String, String, String, usize)>;

fn sources(value: &str) -> Result<Written, Error> {
    let source = format!("[cols=\"{value}\"]\n|===\n|a |b |c |d\n|===\n");
    let parsed = parse(&source, &Options::default())?;
    let table = parsed
        .document()
        .descendants()
        .find_map(|node| match node {
            StructuralRef::Block(block) => match block.kind() {
                BlockKind::Table(table) => Some(table),
                _ => None,
            },
            _ => None,
        })
        .ok_or("no table")?;
    Ok(table
        .column_sources()
        .iter()
        .map(|s| (value[s.record()].to_string(), value[s.spec()].to_string(), value[s.width()].to_string(), s.width().start))
        .collect())
}

fn col(record: &str, spec: &str, width: &str, at: usize) -> (String, String, String, usize) {
    (record.to_string(), spec.to_string(), width.to_string(), at)
}

#[test]
fn every_column_names_where_its_entry_and_width_are_written() -> Result<(), Error> {
    let cases: Vec<(&str, Written)> = vec![
        ("<20,80", vec![col("<20", "<20", "20", 1), col("80", "80", "80", 4)]),
        (".<20,80", vec![col(".<20", ".<20", "20", 2), col("80", "80", "80", 5)]),
        ("20d,80", vec![col("20d", "20d", "20", 0), col("80", "80", "80", 4)]),
        ("<20;80", vec![col("<20", "<20", "20", 1), col("80", "80", "80", 4)]),
        ("^a,~", vec![col("^a", "^a", "", 1), col("~", "~", "~", 3)]),
        ("20 ,80", vec![col("20", "20", "20", 0), col("80", "80", "80", 4)]),
        ("20 d , 1", vec![col("20 d", "20 d", "20", 0), col("1", "1", "1", 7)]),
        (
            "3*<20, 40%",
            vec![col("3*<20", "<20", "20", 3), col("3*<20", "<20", "20", 3), col("3*<20", "<20", "20", 3), col("40%", "40%", "40%", 7)],
        ),
        ("4", vec![]),
        ("<>,1", vec![col("1", "1", "1", 3)]),
    ];
    let mut failed = Vec::new();
    for (value, want) in cases {
        let got = sources(value)?;
        if got != want {
            failed.push(format!("cols=\"{value}\":\n  got  {got:?}\n  want {want:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    Ok(())
}
