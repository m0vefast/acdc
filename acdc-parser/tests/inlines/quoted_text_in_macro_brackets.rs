//! A `]` inside complete quoted text, or in its attribute list, does not close the macro whose
//! brackets hold it: Asciidoctor substitutes quotes before every macro, so the quoted text keeps
//! its brackets as an earlier-substituted macro does (DECISIONS 211). Asciidoctor itself closes
//! the macro there and leaves crossed tags; Glyph keeps what the user wrote.

use acdc_parser::{CompatibilityMode, Options, parse};
use serde_json::Value;

type Error = Box<dyn std::error::Error>;

const MACROS: [(&str, &str); 6] = [
    ("link:https://a.b/x[", "ref"),
    ("https://a.b/x[", "ref"),
    ("mailto:m@a.b[", "ref"),
    ("xref:t[", "xref"),
    ("indexterm2:[", "indexterm"),
    ("footnote:[", "footnote"),
];

/// Written quoted text, and how it reads: `<variant#id>text</>`.
const QUOTES: [(&str, &str); 14] = [
    ("*c]d*", "<strong>c]d</>"),
    ("**c]d**", "<strong>c]d</>"),
    ("_c]d_", "<emphasis>c]d</>"),
    ("__c]d__", "<emphasis>c]d</>"),
    ("`c]d`", "<code>c]d</>"),
    ("``c]d``", "<code>c]d</>"),
    ("#c]d#", "<mark>c]d</>"),
    ("##c]d##", "<mark>c]d</>"),
    ("[#q]#cd#", "<mark#q>cd</>"),
    ("[#q]##cd##", "<mark#q>cd</>"),
    ("[#q]##c]d##", "<mark#q>c]d</>"),
    ("[#q]*cd*", "<strong#q>cd</>"),
    ("[#q]^cd^", "<superscript#q>cd</>"),
    ("[#q]~cd~", "<subscript#q>cd</>"),
];

fn read(value: &Value) -> String {
    match value {
        Value::Array(items) => items.iter().map(read).collect(),
        Value::Object(node) => {
            let inner = |key: &str| node.get(key).map(read).unwrap_or_default();
            match node.get("name").and_then(Value::as_str) {
                Some("text") => node.get("value").and_then(Value::as_str).unwrap_or_default().to_owned(),
                Some("span") => {
                    let variant = node.get("variant").and_then(Value::as_str).unwrap_or("?");
                    let id = node.get("id").and_then(Value::as_str).map(|id| format!("#{id}")).unwrap_or_default();
                    format!("<{variant}{id}>{}</>", inner("inlines"))
                }
                Some("indexterm") => format!("<indexterm>{}</>", inner("term")),
                Some(name @ ("ref" | "xref" | "footnote")) => format!("<{name}>{}</>", inner("inlines")),
                Some(other) => format!("<?{other}>"),
                None => String::new(),
            }
        }
        _ => String::new(),
    }
}

fn paragraph(source: &str, mode: CompatibilityMode) -> Result<String, Error> {
    let parsed = parse(source, &Options::builder().with_compatibility_mode(mode).build()?)?;
    let document = serde_json::to_value(parsed.document())?;
    let inlines = document
        .pointer("/blocks/0/inlines")
        .ok_or_else(|| format!("{source:?}: no paragraph"))?;
    Ok(read(inlines))
}

#[test]
fn quoted_text_inside_macro_brackets_keeps_its_brackets() -> Result<(), Error> {
    let mut wrong = Vec::new();
    let mut cases = 0;
    for (open, tag) in MACROS {
        for (quoted, reads) in QUOTES {
            cases += 1;
            let source = format!("α {open}Before {quoted} after] tail.\n");
            let want = format!("α <{tag}>Before {reads} after</> tail.");
            let got = paragraph(&source, CompatibilityMode::Asciidoctor)?;
            if got != want {
                wrong.push(format!("{source:?}\n  want {want}\n  got  {got}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {cases}:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}

/// Quoted text that never closes is not quoted text, and quoted text that would leave the
/// macro unclosed does not hold the bracket: the first `]` closes the macro, as in Asciidoctor.
#[test]
fn quoted_text_that_cannot_hold_the_bracket_leaves_it_to_the_macro() -> Result<(), Error> {
    let mut wrong = Vec::new();
    for (open, tag) in MACROS {
        for (body, reads) in [("Before `c] after tail.", "Before `c</> after tail."), ("Before *c] d* tail.", "Before *c</> d* tail.")] {
            let source = format!("α {open}{body}\n");
            let want = format!("α <{tag}>{reads}");
            let got = paragraph(&source, CompatibilityMode::Asciidoctor)?;
            if got != want {
                wrong.push(format!("{source:?}\n  want {want}\n  got  {got}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}
