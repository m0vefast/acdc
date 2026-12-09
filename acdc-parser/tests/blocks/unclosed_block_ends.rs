use acdc_parser::{Options, parse};
use serde_json::Value;

type Error = Box<dyn std::error::Error>;

/// The text of the last delimited block, its inline strings in document order.
fn last_delimited_text(value: &Value) -> Option<String> {
    fn blocks<'v>(value: &'v Value, out: &mut Vec<&'v Value>) {
        match value {
            Value::Object(map) => {
                if map.get("form") == Some(&Value::String("delimited".into())) {
                    out.push(value);
                }
                map.values().for_each(|v| blocks(v, out));
            }
            Value::Array(items) => items.iter().for_each(|v| blocks(v, out)),
            _ => {}
        }
    }
    fn text(value: &Value, out: &mut String) {
        match value {
            Value::Object(map) => {
                if let (Some(Value::String(kind)), Some(Value::String(v))) = (map.get("type"), map.get("value")) {
                    if kind == "string" {
                        out.push_str(v);
                    }
                }
                for (key, v) in map {
                    if key != "location" {
                        text(v, out);
                    }
                }
            }
            Value::Array(items) => items.iter().for_each(|v| text(v, out)),
            _ => {}
        }
    }
    let mut found = Vec::new();
    blocks(value, &mut found);
    let mut out = String::new();
    text(found.last()?, &mut out);
    Some(out)
}

/// A delimited block left open at the end of the document reads to the end and keeps no
/// trailing line break, whatever the text after its last line and however the preprocessor
/// built the text. The values are asciidoctor 2.0.26's `Block#source` for every row of this
/// table (`Asciidoctor.load(src).find_by(context:).last.source`): `"abc\n" + the unmatched
/// closing line`. A comment block is not in asciidoctor's tree: it reads the same on every path.
#[test]
fn an_unclosed_block_reads_to_the_end_without_a_trailing_break() -> Result<(), Error> {
    let kinds = [
        ("++++", true),
        ("....", true),
        ("----", true),
        ("////", false),
        ("--", false),
        ("====", false),
        ("****", false),
        ("____", false),
    ];
    let tails = ["", "\n", "\n\n", "\n\n\n", "\n \n"];
    let paths = ["plain", "attribute and comment above", "crlf", "a line with a trailing space"];
    let mut differ = Vec::new();
    let mut rows = 0;
    for (open, oracle) in kinds {
        let close = format!("{open}{}", &open[..1]);
        for tail in tails {
            let mut read = Vec::new();
            for path in paths {
                rows += 1;
                let source = match path {
                    "plain" => format!("== S\n\n{open}\nabc\n{close}{tail}"),
                    "attribute and comment above" => format!("== S\n\n:a: v\n//-\n\n{open}\nabc\n{close}{tail}"),
                    "crlf" => format!("== S\n\n{open}\nabc\n{close}{tail}").replace('\n', "\r\n"),
                    _ => format!("== S\n\nx \n\n{open}\nabc\n{close}{tail}"),
                };
                let parsed = parse(&source, &Options::default())?;
                let text = last_delimited_text(&serde_json::to_value(parsed.document())?);
                if oracle && text.as_deref() != Some(&format!("abc\n{close}")) {
                    differ.push(format!("{open} tail {tail:?} {path}: {text:?}, asciidoctor \"abc\\n{close}\""));
                }
                read.push((path, text));
            }
            if read.iter().any(|(_, t)| *t != read[0].1) {
                differ.push(format!("{open} tail {tail:?}: the paths read {read:?}"));
            }
        }
    }
    assert_eq!(rows, 160);
    assert!(differ.is_empty(), "{} rows differ of {rows}:\n{}", differ.len(), differ.join("\n"));
    Ok(())
}
