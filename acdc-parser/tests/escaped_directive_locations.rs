use acdc_parser::{Options, ast::StructuralRef, parse};

type Error = Box<dyn std::error::Error>;

/// Every block's text as written from its start, read through its location.
fn block_starts(source: &str) -> Result<Vec<String>, Error> {
    let parsed = parse(source, &Options::default())?;
    Ok(parsed
        .document()
        .descendants()
        .filter_map(|node| match node {
            StructuralRef::Block(block) => Some(source[block.location().absolute_start()..].lines().next().unwrap_or("").to_string()),
            _ => None,
        })
        .collect())
}

/// A backslash-escaped directive is text (asciidoctor `Reader#preprocess_conditional_directive`
/// / `preprocess_include_directive`: the backslash is dropped, the line kept). The preprocessor
/// reads it one byte shorter; every later block still starts where it is written.
#[test]
fn a_block_after_an_escaped_directive_starts_where_it_is_written() -> Result<(), Error> {
    let cases: &[(&str, &[&str])] = &[
        ("Intro.\n\n\\include::a.adoc[]\n\nOutro.\n", &["Intro.", "\\include::a.adoc[]", "Outro."]),
        ("Intro.\n\n\\ifdef::x[]\n\nOutro.\n", &["Intro.", "\\ifdef::x[]", "Outro."]),
        ("Intro.\n\n\\ifndef::x[]\n\nOutro.\n", &["Intro.", "\\ifndef::x[]", "Outro."]),
        ("Intro.\n\n\\ifeval::[1 == 1]\n\nOutro.\n", &["Intro.", "\\ifeval::[1 == 1]", "Outro."]),
        ("Intro.\n\n\\endif::[]\n\nOutro.\n", &["Intro.", "\\endif::[]", "Outro."]),
        ("\\endif::[]\n\\endif::[]\n\nOutro.\n", &["\\endif::[]", "Outro."]),
        ("= Main\n\nIntro line 3.\n\n\\include::escaped.adoc[]\n\nOutro line 7.\n", &["Intro line 3.", "\\include::escaped.adoc[]", "Outro line 7."]),
    ];
    let mut failed = Vec::new();
    for (source, want) in cases {
        let got = block_starts(source)?;
        if got != *want {
            failed.push(format!("{source:?}: got {got:?}, want {want:?}"));
        }
    }
    assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    Ok(())
}
