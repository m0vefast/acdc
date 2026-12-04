//! A table cell's text and locations answer one question: what the user wrote. The
//! preprocessor rewrites lines before the grammar reads them (an `include::` it could not
//! resolve becomes an "Unresolved directive" line, a resolved one becomes the file's text, a
//! conditional's directive lines go); a cell's text is still the bytes written in the file its
//! location names, read as its format reads them. A table whose cells cannot each be given
//! their own written bytes (several cells drawn from one replaced line) says so with a
//! `TableCellsFromInclude` warning naming its line.

use acdc_parser::{
    Options,
    ast::{BlockKind, StructuralRef, TableCellRef, TableRowRef},
    parse,
};

type Error = Box<dyn std::error::Error>;

struct Read {
    texts: Vec<String>,
    cuts: Vec<String>,
    shared_lines: Vec<usize>,
}

/// How an include the loader cannot read is drawn: a link (secure mode), or the
/// "Unresolved directive" line (an unsafe document whose loader finds nothing, as Glyph's).
#[derive(Clone, Copy, Debug)]
enum Drawn {
    Link,
    Unresolved,
}

/// A loader that finds `part.adoc` (two lines) and nothing else.
fn only_part(target: &acdc_parser::IncludeSourceTarget) -> Result<acdc_parser::IncludeSource, acdc_parser::IncludeSourceError> {
    match target {
        acdc_parser::IncludeSourceTarget::File(path) if path.ends_with("part.adoc") => Ok(acdc_parser::IncludeSource::from_string("p1\np2\n")),
        _ => Err(acdc_parser::IncludeSourceError::new(acdc_parser::IncludeSourceErrorKind::NotFound, format!("{target:?}"))),
    }
}

fn options(drawn: Drawn) -> Result<Options<'static>, Error> {
    Ok(match drawn {
        Drawn::Link => Options::default(),
        Drawn::Unresolved => Options::builder()
            .with_safe_mode(acdc_parser::SafeMode::Unsafe)
            .with_base_dir(std::env::temp_dir())
            .with_include_loader(acdc_parser::IncludeLoader::custom(only_part))
            .build()?,
    })
}

fn read(source: &str, drawn: Drawn) -> Result<Read, Error> {
    let parsed = parse(source, &options(drawn)?)?;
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
    let cut = |l: acdc_parser::ast::LocationRef<'_>| -> Result<String, Error> {
        if l.absolute_start() > l.absolute_end() {
            return Ok(String::new());
        }
        Ok(source.get(l.absolute_start()..=l.absolute_end()).ok_or("location past the source")?.to_string())
    };
    let cells: Vec<TableCellRef<'_>> = table.header().into_iter().chain(table.rows()).chain(table.footer()).flat_map(TableRowRef::cells).collect();
    Ok(Read {
        texts: cells.iter().map(|c| c.text().to_string()).collect(),
        cuts: cells.iter().map(|c| cut(c.location())).collect::<Result<_, _>>()?,
        shared_lines: parsed
            .warnings()
            .iter()
            .filter(|w| format!("{:?}", w.kind).starts_with("TableCellsFromInclude"))
            .map(|w| w.location.as_ref().map_or(0, |l| l.location.start.line as usize))
            .collect(),
    })
}

const INC: &str = "include::missing-table-include.inc[]";

/// `(name, source, every cell's text, whether the texts are the location cuts, the line a
/// shared-source warning names)`.
fn cases() -> Vec<(&'static str, String, Vec<String>, bool, Option<usize>)> {
    let s = |v: &[&str]| v.iter().map(|t| (*t).to_string()).collect::<Vec<_>>();
    let inc_line = |before: &str| format!("{before}{INC}");
    vec![
        ("psv: a comment block around the directive", format!("[cols=\"1\"]\n|===\n|\n////\n{INC}\n////\n|===\n"), vec![format!("////\n{INC}\n////")], true, None),
        ("psv: a literal cell, comment around the directive", format!("[cols=\"1l\"]\n|===\n|\n////\n{INC}\n////\n----\n|===\n"), vec![format!("////\n{INC}\n////\n----")], true, None),
        ("psv: the directive inside a cell", format!("|===\n|a\n{INC}\n|b\n|===\n"), vec![inc_line("a\n"), "b".into()], true, None),
        ("psv: the directive inside a cell after an escaped separator", format!("|===\n|a \\| b\n{INC}\n|c\n|===\n"), vec![inc_line("a | b\n"), "c".into()], false, None),
        ("psv: a table after the directive", format!("{INC}\n\n|===\n|a |b\n|===\n"), s(&["a", "b"]), true, None),
        // The cell's content ends at `b`: the `endif` line after it is between the cells.
        ("psv: a defined conditional inside a cell", "= T\n:x: 1\n\n|===\n|a\nifdef::x[]\nb\nendif::[]\n|c\n|===\n".into(), s(&["a\nifdef::x[]\nb", "c"]), true, None),
        ("psv: an undefined conditional after a cell", "|===\n|a\nifdef::nope[]\nb\nendif::[]\n|c\n|===\n".into(), s(&["a", "c"]), true, None),
        ("csv: a quoted field over two lines", "[format=csv]\n|===\n\"a\nb\",c\n|===\n".into(), s(&["a\nb", "c"]), true, None),
        ("csv: the directive inside a quoted field", format!("[format=csv]\n|===\n\"a\n{INC}\",c\n|===\n"), vec![inc_line("a\n"), "c".into()], true, None),
        ("csv: the directive between rows of one column", format!("[format=csv]\n|===\nhead\n{INC}\nx\n|===\n"), vec!["head".into(), INC.into(), "x".into()], true, None),
        ("tsv: the directive between rows of one column", format!("[format=tsv]\n|===\nhead\n{INC}\nx\n|===\n"), vec!["head".into(), INC.into(), "x".into()], true, None),
        ("dsv: an undefined conditional between rows", "[format=dsv]\n|===\nh:h2\nifdef::nope[]\np:q\nendif::[]\nx:y\n|===\n".into(), s(&["h", "h2", "x", "y"]), true, None),
    ]
}

/// Cases whose reading depends on how the directive is drawn. Both draw several cells from
/// one written line, so no cell's location can be its own bytes (an empty one included):
/// the table says so instead, and the cuts are not asserted.
fn drawn_cases(drawn: Drawn) -> Vec<(&'static str, String, Vec<String>, bool, Option<usize>)> {
    let cells = |v: &[&str]| v.iter().map(|t| (*t).to_string()).collect::<Vec<_>>();
    match drawn {
        // "Unresolved directive in <stdin> - include::…[]" is three DSV fields, the middle one
        // empty (Asciidoctor 2.0.26: ["Unresolved directive in … - include", "", "….inc[]"]).
        // Each field is the directive's bytes it shows; a piece cut from the drawn line has no
        // edit of its own, so the table still says so.
        Drawn::Unresolved => vec![
            (
                "dsv: the directive drawn as three fields of a three-column row",
                format!("[format=dsv,cols=3]\n|===\nh:h2:h3\n{INC}\nx:y:z\n|===\n"),
                cells(&["h", "h2", "h3", "include", "", "missing-table-include.inc[]", "x", "y", "z"]),
                true,
                Some(2),
            ),
            // The cell's bytes are written in part.adoc, not in this document.
            ("psv: a cell read wholly from an included file", "[cols=\"1\"]\n|===\n|\ninclude::part.adoc[]\n|===\n".into(), cells(&["p1\np2"]), false, Some(2)),
            ("psv: a cell read partly from an included file", "[cols=\"1a\"]\n|===\n|\ninclude::part.adoc[]\n\nmore\n|===\n".into(), cells(&["p1\np2\n\nmore"]), false, Some(2)),
            ("psv: cells after an included one are their own", "|===\n|a\n|b\n|===\n\ninclude::part.adoc[]\n".into(), cells(&["a", "b"]), true, None),
        ],
        // "link:missing-table-include.inc[role=include]" is two DSV fields: a whole row.
        Drawn::Link => vec![(
            "dsv: the directive drawn as two fields of a two-column row",
            format!("[format=dsv]\n|===\nh:h2\n{INC}\nx:y\n|===\n"),
            cells(&["h", "h2", INC, INC, "x", "y"]),
            false,
            Some(2),
        )],
    }
}

#[test]
fn a_cells_text_is_the_bytes_written_where_its_location_points() -> Result<(), Error> {
    let mut wrong = Vec::new();
    let mut count = 0;
    for drawn in [Drawn::Link, Drawn::Unresolved] {
    for (name, source, texts, texts_are_cuts, shared) in cases().into_iter().chain(drawn_cases(drawn)) {
        count += 1;
        let name = format!("{drawn:?} {name}");
        let got = read(&source, drawn)?;
        if got.texts != texts {
            wrong.push(format!("{name}: texts {:?}, want {texts:?}", got.texts));
        }
        if texts_are_cuts && got.cuts != texts {
            wrong.push(format!("{name}: location cuts {:?}, want {texts:?}", got.cuts));
        }
        let want_shared: Vec<usize> = shared.into_iter().collect();
        if got.shared_lines != want_shared {
            wrong.push(format!("{name}: shared-source warnings on lines {:?}, want {want_shared:?}", got.shared_lines));
        }
    }
    }
    println!("{count} cases");
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}
