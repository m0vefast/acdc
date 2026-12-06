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

/// The source each text inline's location covers, by (line, column) — what the ASG reports.
fn text_spans(source: &str) -> Result<Vec<String>, Error> {
    let parsed = parse(source, &Options::default())?;
    let lines: Vec<&str> = source.split('\n').collect();
    let json = serde_json::to_value(parsed.document())?;
    let mut out = Vec::new();
    let mut stack = vec![&json];
    while let Some(v) = stack.pop() {
        match v {
            serde_json::Value::Array(items) => stack.extend(items.iter().rev()),
            serde_json::Value::Object(map) => {
                if map.get("name").and_then(serde_json::Value::as_str) == Some("text")
                    && let Some([start, end]) = map.get("location").and_then(serde_json::Value::as_array).map(Vec::as_slice)
                {
                    let at = |p: &serde_json::Value| -> Option<(usize, usize)> { Some((usize::try_from(p.get("line")?.as_u64()?).ok()?, usize::try_from(p.get("col")?.as_u64()?).ok()?)) };
                    if let (Some((sl, sc)), Some((el, ec))) = (at(start), at(end))
                        && sl == el
                    {
                        let line: Vec<char> = lines.get(sl - 1).copied().unwrap_or("").chars().collect();
                        out.push(line.get(sc - 1..ec.min(line.len())).map(|c| c.iter().collect()).unwrap_or_default());
                    }
                }
                stack.extend(map.values());
            }
            _ => {}
        }
    }
    Ok(out)
}

/// The text an escaped directive leaves stands for its whole line, the backslash included, as an
/// inline escape's text does (`\*b*`); the escape draws nothing.
#[test]
fn an_escaped_directives_text_stands_for_its_whole_line() -> Result<(), Error> {
    let cases: &[(&str, &str)] = &[
        ("[,ruby]\n----\n\\include::app.rb[]\n----\n", "\\include::app.rb[]"),
        ("....\n\\include::a.adoc[]\n....\n", "\\include::a.adoc[]"),
        ("Intro.\n\n\\include::a.adoc[]\n", "\\include::a.adoc[]"),
        ("Intro.\n\n\\ifdef::x[]\n", "\\ifdef::x[]"),
        ("Intro.\n\n\\endif::[]\n", "\\endif::[]"),
    ];
    let mut failed = Vec::new();
    for (source, want) in cases {
        let got = text_spans(source)?;
        if !got.iter().any(|s| s == want) {
            failed.push(format!("{source:?}: text spans {got:?}, want one reading {want:?}"));
        }
    }
    assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    Ok(())
}
