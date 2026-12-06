//! A table's `frame`, `grid` and `stripes` classes are written as asciidoctor 2.0.26 writes
//! them (`convert_table`, html5.rb:864): `topbot` is the old name of `ends`, every other value
//! goes into the class as written, a document's `table-*` attribute stands in for an unwritten one.
use acdc_converters_core::Options;
use acdc_converters_html::{Converter, HtmlVariant, RenderOptions};
use acdc_parser::{Options as ParserOptions, parse};

type Error = Box<dyn std::error::Error>;

/// The values asciidoctor reads, each written for `frame`, `grid` and `stripes`.
const VALUES: [&str; 15] = [
    "all", "ends", "topbot", "sides", "none", "Topbot", "ALL", "Ends", "typo", "", "rows", "cols",
    "odd", "even", "hover",
];

/// asciidoctor 2.0.26's classes for `[name="value"]` on a table, measured.
fn asciidoctor_classes(name: &str, value: &str) -> String {
    let (frame, grid, stripes) = match name {
        "frame" => (if value == "topbot" { "ends" } else { value }, "all", None),
        "grid" => ("all", value, None),
        _ => ("all", "all", Some(value)),
    };
    let stripes = stripes.map(|s| format!(" stripes-{s}")).unwrap_or_default();
    format!("tableblock frame-{frame} grid-{grid}{stripes} stretch")
}

fn table_classes(source: &str) -> Result<String, Error> {
    let parsed = parse(source, &ParserOptions::builder().build()?)?;
    let converter =
        Converter::new_with_variant(Options::default(), ParserOptions::builder(), HtmlVariant::Standard)?;
    let output = converter.convert_to_string(
        parsed.document(),
        &RenderOptions {
            embedded: true,
            ..RenderOptions::default()
        },
    )?;
    let start = output.find("<table class=\"").ok_or("no table")? + "<table class=\"".len();
    let end = start + output[start..].find('"').ok_or("no class end")?;
    Ok(output[start..end].to_owned())
}

#[test]
fn a_written_value_is_the_class_asciidoctor_writes() -> Result<(), Error> {
    let mut wrong = Vec::new();
    for name in ["frame", "grid", "stripes"] {
        for value in VALUES {
            let source = format!("[{name}=\"{value}\"]\n|===\n|A\n|===\n");
            let got = table_classes(&source)?;
            let want = asciidoctor_classes(name, value);
            if got != want {
                wrong.push(format!("{name}={value:?}: {got} (asciidoctor: {want})"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of 45 differ:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}

#[test]
fn a_document_value_stands_in_for_an_unwritten_one() -> Result<(), Error> {
    let cases = [
        (":table-frame: Topbot\n", "", "tableblock frame-Topbot grid-all stretch"),
        (":table-frame: topbot\n", "", "tableblock frame-ends grid-all stretch"),
        (":table-grid: Rows\n", "", "tableblock frame-all grid-Rows stretch"),
        (":table-stripes: none\n", "", "tableblock frame-all grid-all stripes-none stretch"),
        (":table-frame: sides\n", "[frame=Ends]\n", "tableblock frame-Ends grid-all stretch"),
    ];
    let mut wrong = Vec::new();
    for (document, local, want) in cases {
        let got = table_classes(&format!("= T\n{document}\n{local}|===\n|A\n|===\n"))?;
        if got != want {
            wrong.push(format!("{document:?}{local:?}: {got} (asciidoctor: {want})"));
        }
    }
    assert!(wrong.is_empty(), "{} of 5 differ:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}
