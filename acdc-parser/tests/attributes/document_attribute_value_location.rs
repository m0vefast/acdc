use acdc_parser::{
    LineIndex, Location, Options, SafeMode,
    ast::{BlockKind, LocationRef},
    parse,
};

type Error = Box<dyn std::error::Error>;

/// A loader that finds `part.adoc`, one attribute entry, and nothing else.
fn only_part(target: &acdc_parser::IncludeSourceTarget) -> Result<acdc_parser::IncludeSource, acdc_parser::IncludeSourceError> {
    match target {
        acdc_parser::IncludeSourceTarget::File(path) if path.ends_with("part.adoc") => Ok(acdc_parser::IncludeSource::from_string(":status: inc\n")),
        _ => Err(acdc_parser::IncludeSourceError::new(acdc_parser::IncludeSourceErrorKind::NotFound, format!("{target:?}"))),
    }
}

/// Each case: the source, the attribute, and the text at its value's location (the last
/// definition's), with its 1-based line; `None` where the value has no place of its own.
#[test]
fn an_attribute_value_location_holds_exactly_the_written_value() -> Result<(), Error> {
    let rows: &[(&str, &str, &str, Option<(&str, u32)>)] = &[
        ("header", "= Doc\n:status: draft\n\nBody.\n", "status", Some(("draft", 2))),
        ("header trailing spaces", "= Doc\n:status:   spaced   \n\nBody.\n", "status", Some(("spaced", 2))),
        ("header tab separator", "= Doc\n:status:\tdraft\n\nBody.\n", "status", Some(("draft", 2))),
        ("header reference kept as written", "= Doc\n:base: x\n:status: {base}-y\n\nBody.\n", "status", Some(("{base}-y", 3))),
        ("header redefined", "= Doc\n:status: one\n:status: two\n\nBody.\n", "status", Some(("two", 3))),
        ("header non-ASCII", "= Doc\n:状态: 草稿\n\nBody.\n", "状态", Some(("草稿", 2))),
        ("header after front matter", "---\nx: 1\n---\n= Doc\n:status: draft\n\nBody.\n", "status", Some(("draft", 5))),
        ("header untitled", ":status: draft\n\nBody.\n", "status", Some(("draft", 1))),
        ("header wrapped", "= Doc\n:status: one \\\ntwo\n\nBody.\n", "status", None),
        ("header hard wrapped", "= Doc\n:status: one + \\\ntwo\n\nBody.\n", "status", None),
        ("header unset", "= Doc\n:!status:\n\nBody.\n", "status", None),
        ("header unset with text", "= Doc\n:status!: ignored\n\nBody.\n", "status", None),
        ("header empty", "= Doc\n:flag:\n\nBody.\n", "flag", None),
        ("header inside an active conditional", "= Doc\nifndef::nope[]\n:status: one\nendif::[]\n\nBody.\n", "status", Some(("one", 3))),
        ("body", "= Doc\n\nBody.\n\n:status: draft\n\nMore.\n", "status", Some(("draft", 5))),
        ("body non-ASCII", "= Doc\n\nBody.\n\n:k: é и 字\n\nMore.\n", "k", Some(("é и 字", 5))),
        ("body after an inactive conditional", "= Doc\n\nifdef::nope[]\nA\nB\nendif::[]\n\n:k: v\n\nMore.\n", "k", Some(("v", 8))),
        ("body wrapped", "= Doc\n\nBody.\n\n:status: one \\\ntwo\n\nMore.\n", "status", None),
        ("body unset", "= Doc\n\nBody.\n\n:status!:\n\nMore.\n", "status", None),
        ("body empty", "= Doc\n\nBody.\n\n:flag:\n\nMore.\n", "flag", None),
        ("header CRLF", "= Doc\r\n:status: draft\r\n\r\nBody.\r\n", "status", Some(("draft", 2))),
        ("body CRLF", "= Doc\r\n\r\nBody.\r\n\r\n:status: draft\r\n\r\nMore.\r\n", "status", Some(("draft", 5))),
    ];
    let options = Options::builder().with_safe_mode(SafeMode::Unsafe).with_attribute("skip-front-matter", true).build()?;
    let mut bad = Vec::new();
    for &(name, source, attribute, want) in rows {
        let parsed = parse(source, &options)?;
        let document = parsed.document();
        let mut last: Option<Option<LocationRef<'_>>> = None;
        for (defined, _, value) in document.header_attribute_values() {
            if defined == attribute {
                last = Some(value);
            }
        }
        for block in document.blocks() {
            if let BlockKind::DocumentAttribute(entry) = block.kind()
                && entry.name() == attribute
            {
                last = Some(entry.value_location());
            }
        }
        let index = LineIndex::new(source);
        let got = last.flatten().map(|at| {
            let line = at.start().line();
            let location = Location::from(at);
            (index.range(&location).map(|r| source[r].to_owned()), line)
        });
        let want = want.map(|(text, line)| (Some(text.to_owned()), line));
        if got != want {
            bad.push(format!("{name}: want {want:?}, got {got:?}"));
        }
    }
    assert!(bad.is_empty(), "{} of {} cases:\n{}", bad.len(), rows.len(), bad.join("\n"));
    Ok(())
}

/// An entry that comes from an included file is written in that file: its value's place
/// names that file (line, column, the include chain) and the line of this source's
/// `include::` directive, never a place in this source.
#[test]
fn an_included_attribute_value_location_names_the_included_file() -> Result<(), Error> {
    let rows: &[(&str, &str, u32)] = &[
        ("header included", "= Doc\ninclude::part.adoc[]\n\nBody.\n", 2),
        ("body included", "= Doc\n\nBody.\n\ninclude::part.adoc[]\n\nMore.\n", 5),
    ];
    let options = Options::builder()
        .with_safe_mode(SafeMode::Unsafe)
        .with_base_dir(std::env::temp_dir())
        .with_include_loader(acdc_parser::IncludeLoader::custom(only_part))
        .build()?;
    let mut bad = Vec::new();
    for &(name, source, directive) in rows {
        let parsed = parse(source, &options)?;
        let document = parsed.document();
        let mut last: Option<Option<LocationRef<'_>>> = None;
        for (defined, _, value) in document.header_attribute_values() {
            if defined == "status" {
                last = Some(value);
            }
        }
        for block in document.blocks() {
            if let BlockKind::DocumentAttribute(entry) = block.kind()
                && entry.name() == "status"
            {
                last = Some(entry.value_location());
            }
        }
        let got = last.flatten().map(|at| {
            let start = at.start();
            (start.line(), start.column(), start.include_chain().map(|c| c.collect::<Vec<_>>()), start.include_line())
        });
        let want = Some((1, 10, Some(vec!["part.adoc"]), Some(directive)));
        if got != want {
            bad.push(format!("{name}: want {want:?}, got {got:?}"));
        }
    }
    assert!(bad.is_empty(), "{} of {} cases:\n{}", bad.len(), rows.len(), bad.join("\n"));
    Ok(())
}
