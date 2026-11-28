use acdc_parser::{
    Options,
    ast::{BlockKind, StructuralRef},
    parse,
};

type Error = Box<dyn std::error::Error>;

fn table_spans(source: &str) -> Result<(Option<String>, Vec<String>), Error> {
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
    let cols = table
        .attribute_value_location("cols")
        .map(|l| source[l.absolute_start()..=l.absolute_end()].to_string());
    let lists = table
        .attribute_list_locations()
        .map(|l| source[l.absolute_start()..=l.absolute_end()].to_string())
        .collect();
    Ok((cols, lists))
}

/// How many columns a `cols` value declares, as Asciidoctor 2.0.26 reads it (`Asciidoctor.load`,
/// `table.columns.size`, over `|a |b`): an empty value is no specs, so the rows give the count
/// (parser.rb:2298, 2445: `"".split(';', -1)` is `[]`).
#[test]
fn cols_value_column_count_matches_asciidoctor() -> Result<(), Error> {
    let cases: &[(&str, usize)] = &[("\"\"", 2), ("\" \"", 2), ("\",\"", 2), ("\";\"", 2), ("\"1\"", 1)];
    let mut failed = Vec::new();
    for (cols, want) in cases {
        let source = format!("[cols={cols}]\n|===\n|a |b\n|===\n");
        let parsed = parse(&source, &Options::default())?;
        let got = parsed
            .document()
            .descendants()
            .find_map(|node| match node {
                StructuralRef::Block(block) => match block.kind() {
                    BlockKind::Table(table) => Some(table.columns().count().max(table.rows().next().map_or(0, |r| r.cells().count()))),
                    _ => None,
                },
                _ => None,
            })
            .ok_or("no table")?;
        if got != *want { failed.push(format!("cols={cols}: {got} columns, Asciidoctor {want}")); }
    }
    assert!(failed.is_empty(), "{failed:#?}");
    Ok(())
}

#[test]
fn table_attribute_spans() -> Result<(), Error> {
    let body = "|===\n|a |b\n|===\n";
    let cases: &[(&str, &str, Option<&str>, &[&str])] = &[
        ("cols with other attrs", "[cols=\"2,3\",options=\"header\"]\n", Some("2,3"), &["cols=\"2,3\",options=\"header\""]),
        ("single quotes", "[%autowidth,cols='1,~']\n", Some("1,~"), &["%autowidth,cols='1,~'"]),
        ("cols with specifiers", "[cols=\"<1,^2a\"]\n", Some("<1,^2a"), &["cols=\"<1,^2a\""]),
        ("no cols", "[options=\"header\"]\n", None, &["options=\"header\""]),
        ("two lists", "[[tid]]\n[cols=\"1,1\"]\n.Title\n[options=\"header\"]\n", Some("1,1"), &["cols=\"1,1\"", "options=\"header\""]),
        ("no attribute list", "", None, &[]),
        ("empty cols value", "[cols=\"\"]\n", Some(""), &["cols=\"\""]),
        ("empty attribute list", "[]\n", None, &[""]),
    ];
    // The first positional attribute, where `%option` / `#id` / `.role` shorthand is written.
    let first_cases: &[(&str, &str, Option<&str>)] = &[
        ("options shorthand", "[%header]\n", Some("%header")),
        ("two options", "[%header%footer]\n", Some("%header%footer")),
        ("shorthand before named", "[%autowidth,cols='1,~']\n", Some("%autowidth")),
        ("style with options", "[horizontal%header]\n", Some("horizontal%header")),
        ("named only", "[options=\"header\"]\n", None),
        ("no attribute list", "", None),
    ];
    // Every container a table may sit in: the spans must land on the same bytes.
    let containers: &[(&str, &str, &str)] = &[
        ("top level", "", ""),
        ("example", "====\n", "====\n"),
        ("sidebar", "****\n", "****\n"),
        ("open block", "--\n", "--\n"),
        ("list item", "* step\n+\n", ""),
        ("ordered list item", ". step\n+\n", ""),
        ("description list", "term:: def\n+\n", ""),
        ("list item in an example", "====\n* step\n+\n", "====\n"),
        ("list item in a sidebar", "****\n* step\n+\n", "****\n"),
        ("nested list item", "* a\n** b\n+\n", ""),
        ("list item after a paragraph", "Intro.\n\n* step\n+\n", ""),
    ];
    for (container, open, close) in containers {
        for (name, meta, want_first) in first_cases {
            let source = format!("{open}{meta}{body}{close}");
            let parsed = parse(&source, &Options::default())?;
            let table = parsed.document().descendants().find_map(|node| match node {
                StructuralRef::Block(block) => match block.kind() {
                    BlockKind::Table(table) => Some(table),
                    _ => None,
                },
                _ => None,
            }).ok_or("no table")?;
            let first = table.first_positional_location().map(|l| source[l.absolute_start()..=l.absolute_end()].to_string());
            assert_eq!(first.as_deref(), *want_first, "{container} / {name}: first positional in {source:?}");
        }
        for (name, meta, want_cols, want_lists) in cases {
            let source = format!("{open}{meta}{body}{close}");
            let (cols, lists) = table_spans(&source)?;
            assert_eq!(cols.as_deref(), *want_cols, "{container} / {name}: cols in {source:?}");
            assert_eq!(lists, want_lists.iter().map(|s| s.to_string()).collect::<Vec<_>>(), "{container} / {name}: lists in {source:?}");
        }
    }
    Ok(())
}
