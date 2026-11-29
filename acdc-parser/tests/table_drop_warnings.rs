//! What acdc says about the cells of a table Asciidoctor drops, and where: Asciidoctor 2.0.26's
//! own message and line for each (`dropping cells from incomplete row detected end of table`
//! for a last row short of the columns, `dropping cell because it exceeds specified number of
//! columns` for a cell past them), and acdc's own for what Asciidoctor reads without a word but
//! the editor cannot edit (a table with no cells, DECISIONS 206).

use acdc_parser::{Options, parse};

type Error = Box<dyn std::error::Error>;

const SHORT: &str = "dropping cells from incomplete row detected end of table";
const PAST: &str = "dropping cell because it exceeds specified number of columns";
const UNTERMINATED: &str = "unterminated table block";
const NO_CELLS: &str = "table has no cells";

/// `(name, source, every table warning as (message prefix, line))`, Asciidoctor's measured.
fn cases() -> Vec<(&'static str, &'static str, Vec<(&'static str, u32)>)> {
    vec![
        ("068: a last row one cell short", "[cols=2*]\n|===\n|a |b\n|c |d\n|e\n|===\n", vec![(SHORT, 5)]),
        ("066: a last cell spanning past the columns", "|===\n|a |b\n|c 2+|d\n|===\n", vec![(PAST, 3)]),
        ("067: a first row spanning past seven columns", "[cols=7]\n|===\n2+|a 2+|b 2+|c 2+|d\n|e |f |g |h |i |j |k\n|===\n", vec![(PAST, 3)]),
        ("a rowspan covering the rows the next cells would fill", "top\n\n|===\n.3+|food\n|2\n|3\n|4\n|===\n\nafter\n", vec![(PAST, 5), (PAST, 6)]),
        ("a rowspan inside the rows", "top\n\n[cols=\"2\"]\n|===\n.2+|food |a\n|b\n|===\n\nafter\n", vec![]),
        ("a whole table", "|===\n|a |b\n\n|c |d\n|===\n", vec![]),
        ("a table opened and never closed", "top\n\n|===\n| a | b\n", vec![(UNTERMINATED, 3)]),
        ("a table with no cells", "top\n\n|===\n|===\n\nafter\n", vec![(NO_CELLS, 3)]),
    ]
}

#[test]
fn dropped_cells_are_said_as_asciidoctor_says_them() -> Result<(), Error> {
    let mut wrong = Vec::new();
    for (name, source, want) in cases() {
        let parsed = parse(source, &Options::default())?;
        let got: Vec<(String, u32)> = parsed
            .warnings()
            .iter()
            .map(|w| (w.kind.to_string(), w.location.as_ref().map_or(0, |l| l.location.start.line)))
            .collect();
        let matches = got.len() == want.len() && got.iter().zip(&want).all(|((text, line), (prefix, at))| text.starts_with(prefix) && line == at);
        if !matches {
            wrong.push(format!("{name}: {got:?}, want {want:?}"));
        }
    }
    println!("{} cases", cases().len());
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}
