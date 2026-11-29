//! Tables as Asciidoctor 2.0.26 reads them, recorded from its Ruby API (`Asciidoctor.load`,
//! each cell's `text`, `rowspan`; Glyph's run of 2026-11-29,
//! `doc/mole-check/2026-11-29-asciidoctor-truth-table-reads.rb` in the Glyph repository). The
//! differential (`src/proptests/asciidoctor_diff.rs`) needs a Ruby with the gem; these readings
//! check acdc without one.

use acdc_parser::{
    Options,
    ast::{BlockKind, StructuralRef},
    parse,
};

type Error = Box<dyn std::error::Error>;

/// Every row of the first table acdc reads (header, body, footer), each cell's text as its
/// source holds it, trimmed, and its rowspan.
fn rows(source: &str) -> Result<Vec<Vec<(String, usize)>>, Error> {
    let parsed = parse(source, &Options::default())?;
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
    let mut out = Vec::new();
    for row in table.header().into_iter().chain(table.rows()).chain(table.footer()) {
        let mut cells = Vec::new();
        for cell in row.cells() {
            let loc = cell.location();
            let (start, end) = (loc.absolute_start(), loc.absolute_end());
            let text = if end < start { String::new() } else { source.get(start..=end).unwrap_or_default().trim().to_string() };
            cells.push((text, cell.rowspan()));
        }
        out.push(cells);
    }
    Ok(out)
}

#[test]
fn tables_read_as_asciidoctor_reads_them() -> Result<(), Error> {
    let cell = |t: &str| (t.to_string(), 1);
    let cases: Vec<(&str, String, Vec<Vec<(String, usize)>>)> = vec![
        // A byte-order mark opens the file (a Windows save): one row, `A`, `B`.
        ("4 BOM", "\u{feff}|===\n| A | B\n|===".to_string(), vec![vec![cell("A"), cell("B")]]),
        // `0*` repeats a cell no times: it is dropped, `other` stays.
        ("5 0*!cell", "[separator=!]\n|===\n! 0*!cell ! other\n|===".to_string(), vec![vec![cell(""), cell("other")]]),
        // A backslash is a separator like any other: `\a \b` holds none, one column.
        ("8a sep backslash", "[separator=\"\\\\\"]\n|===\n\\a \\b\n|===".to_string(), vec![vec![cell("\\a \\b")]]),
        // A space is a separator: ` a b` is two cells.
        ("8b sep space", "[separator=\" \"]\n|===\n a b\n|===".to_string(), vec![vec![cell("a"), cell("b")]]),
    ];
    let mut failed = Vec::new();
    for (name, source, want) in &cases {
        match rows(source) {
            Ok(got) if &got == want => {}
            Ok(got) => failed.push(format!("{name}: acdc {got:?}, Asciidoctor {want:?}")),
            Err(e) => failed.push(format!("{name}: acdc {e}, Asciidoctor {want:?}")),
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
    Ok(())
}
