use acdc_parser::{
    LineIndex, Options,
    ast::{BlockKind, StructuralRef},
    parse,
};

type Error = Box<dyn std::error::Error>;

/// The bytes of the table's `cols` value and attribute list in the input, through LineIndex.
fn spans(source: &str) -> Result<(Option<String>, Vec<String>), Error> {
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
    let index = LineIndex::new(source);
    let text = |l: acdc_parser::ast::LocationRef<'_>| index.range(&l.into()).map(|r| source[r].to_string());
    let cols = table.attribute_value_location("cols").and_then(text);
    let lists = table.attribute_list_locations().filter_map(text).collect();
    Ok((cols, lists))
}

#[test]
fn locations_land_on_the_input_bytes() -> Result<(), Error> {
    let body = "|===\n|a |b\n|===\n";
    let cases: &[(&str, &str, Option<&str>, &[&str])] = &[
        ("plain", "[cols=\"1,2\"]\n", Some("1,2"), &["cols=\"1,2\""]),
        // The preprocessor drops trailing whitespace and `\r`: absolute offsets fall short.
        ("trailing whitespace above", "Intro.   \n\n[cols=\"1,2\"]\n", Some("1,2"), &["cols=\"1,2\""]),
        ("CRLF above", "Intro.\r\n\r\n[cols=\"1,2\"]\n", Some("1,2"), &["cols=\"1,2\""]),
        ("a value ending in a multibyte character", "[cols=\"1,2\",title=\"é\"]\n", Some("1,2"), &["cols=\"1,2\",title=\"é\""]),
        ("an empty value", "[cols=\"\"]\n", Some(""), &["cols=\"\""]),
        ("an empty list", "[]\n", None, &[""]),
    ];
    for (name, meta, want_cols, want_lists) in cases {
        let source = format!("{meta}{body}");
        let (cols, lists) = spans(&source)?;
        assert_eq!(cols.as_deref(), *want_cols, "{name}: cols in {source:?}");
        assert_eq!(lists, want_lists.iter().map(|s| s.to_string()).collect::<Vec<_>>(), "{name}: lists in {source:?}");
    }
    Ok(())
}
