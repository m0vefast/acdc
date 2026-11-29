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
    let mut cases: Vec<(&str, String, Vec<Vec<(String, usize)>>)> = vec![
        // A byte-order mark opens the file (a Windows save): one row, `A`, `B`.
        ("4 BOM", "\u{feff}|===\n| A | B\n|===".to_string(), vec![vec![cell("A"), cell("B")]]),
        // `0*` repeats a cell no times: it is dropped, `other` stays.
        ("5 0*!cell", "[separator=!]\n|===\n! 0*!cell ! other\n|===".to_string(), vec![vec![cell(""), cell("other")]]),
        // A backslash is a separator like any other: `\a \b` holds none, one column.
        ("8a sep backslash", "[separator=\"\\\\\"]\n|===\n\\a \\b\n|===".to_string(), vec![vec![cell("\\a \\b")]]),
        // A space is a separator: ` a b` is two cells.
        ("8b sep space", "[separator=\" \"]\n|===\n a b\n|===".to_string(), vec![vec![cell("a"), cell("b")]]),
        // `| A | B` under a space: the `|` is text of its own cell, four of them.
        (
            "8c sep space no-lead",
            "[separator=\" \"]\n|===\n| A | B\n|===".to_string(),
            vec![vec![cell("|"), cell("A"), cell("|"), cell("B")]],
        ),
        // A separator opening a line takes one character off it (`parse_table`'s `line.slice 1`),
        // the rest is the cell's (`doc/mole-check/2026-11-29-asciidoctor-truth-multichar-sep.txt`).
        (
            "m1 || at line start",
            "[separator=||]\n|===\n|| A || B\n|| 1 || 2\n|===".to_string(),
            vec![vec![cell("| A"), cell("B")], vec![cell("| 1"), cell("2")]],
        ),
        ("m2 !! at line start", "[separator=!!]\n|===\n!! A !! B\n|===".to_string(), vec![vec![cell("! A"), cell("B")]]),
        // Text before the first separator that is no specifier is a cell of its own.
        ("m3 x before ||", "[separator=||]\n|===\nx || A || B\n|===".to_string(), vec![vec![cell("x"), cell("A"), cell("B")]]),
        // `CellSpecStartRx` takes any letter as a style: `x` is a specifier, no text.
        ("m4 x!", "[separator=!]\n|===\nx! A ! B\n|===".to_string(), vec![vec![cell("A"), cell("B")]]),
    ];
    // Any separator is taken (`doc/mole-check/2026-11-29-asciidoctor-truth-separators.txt`): a
    // body opening with it reads two columns; one written with `|` holds none of it and is one cell.
    for (attr, sep) in SEPARATORS {
        let with_lead = format!("{attr}\n|===\n{sep} A {sep} B\n{sep} 1 {sep} 2\n|===");
        cases.push((sep, with_lead, vec![vec![cell("A"), cell("B")], vec![cell("1"), cell("2")]]));
        cases.push((sep, no_lead(attr), vec![vec![cell("| A | B\n| 1 | 2")]]));
    }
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

/// While a table recovers, a cell takes the specifier before the separator that ends it
/// (`close_cell`'s `take_cellspec`): the table says it recovers, each cell where that specifier
/// is and where its closing separator starts; the last cell, closed by the table's end, takes
/// none. A table opening with its separator says neither.
#[test]
fn a_recovering_table_names_the_specifier_each_cell_takes() -> Result<(), Error> {
    type Taken = Option<(String, usize)>;
    let read = |source: &str| -> Result<(bool, Vec<Taken>), Error> {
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
        let taken = table
            .header()
            .into_iter()
            .chain(table.rows())
            .chain(table.footer())
            .flat_map(|row| row.cells())
            .map(|cell| {
                cell.taken_spec_location().map(|loc| {
                    let (start, end) = (loc.absolute_start(), loc.absolute_end());
                    let text = if end < start { String::new() } else { source.get(start..=end).unwrap_or_default().to_string() };
                    (text, end + 1)
                })
            })
            .collect();
        Ok((table.missing_lead(), taken))
    };
    let t = |s: &str, at: usize| Some((s.to_string(), at));
    let recovering = "|===\nA ^| here 2+| a | b\n| x | y | z | w | v\n|===";
    let want = vec![t("^", 8), t("2+", 17), t("", 21), t("", 25), t("", 29), t("", 33), t("", 37), t("", 41), None];
    assert_eq!(read(recovering)?, (true, want));
    assert_eq!(read("|===\n| A ^| B\n|===")?, (false, vec![None, None]));
    Ok(())
}

const SEPARATORS: [(&str, &str); 13] = [
    ("[separator=`]", "`"),
    ("[separator=<]", "<"),
    ("[separator=>]", ">"),
    ("[separator=^]", "^"),
    ("[separator=+]", "+"),
    ("[separator=*]", "*"),
    ("[separator=_]", "_"),
    ("[separator=~]", "~"),
    ("[separator=[]", "["),
    ("[separator=]]", "]"),
    ("[separator=(]", "("),
    ("[separator=)]", ")"),
    ("[separator=\",\"]", ","),
];

fn no_lead(attr: &str) -> String {
    format!("{attr}\n|===\n| A | B\n| 1 | 2\n|===")
}

/// Asciidoctor logs `table missing leading separator; recovering automatically` for a body that
/// does not open with its separator (`close_cell` with no specifier taken).
#[test]
fn a_body_not_opening_with_its_separator_is_reported() -> Result<(), Error> {
    const MESSAGE: &str = "table missing leading separator; recovering automatically";
    let mut failed = Vec::new();
    for (attr, sep) in SEPARATORS {
        let reported = |source: &str| -> Result<bool, Error> {
            Ok(parse(source, &Options::default())?.warnings().iter().any(|w| w.kind.to_string() == MESSAGE))
        };
        if !reported(&no_lead(attr))? {
            failed.push(format!("{sep} no-lead: not reported"));
        }
        if reported(&format!("{attr}\n|===\n{sep} A {sep} B\n|==="))? {
            failed.push(format!("{sep} with-lead: reported"));
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
    Ok(())
}
