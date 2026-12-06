use acdc_converters_core::Converter as _;
use acdc_converters_html::{Converter, RenderOptions};
use acdc_parser::{Options as ParserOptions, parse};

type Error = Box<dyn std::error::Error>;

fn render(source: &str, glyph: bool) -> Result<String, Error> {
    let parsed = parse(source, &ParserOptions::default())?;
    let doc = parsed.document();
    let converter = Converter::new(
        acdc_converters_core::Options::builder().embedded(glyph).build(),
        ParserOptions::builder().with_attributes(acdc_parser::DocumentAttributes::from(doc.attributes()).into_inputs()),
    )?;
    Ok(converter.convert_to_string(doc, &RenderOptions { embedded: glyph, glyph_export: glyph, ..RenderOptions::default() })?)
}

/// The h1's text, its markup and markers dropped.
fn h1_text(html: &str) -> Option<String> {
    let start = html.find("<h1")?;
    let body = &html[start..html[start..].find("</h1>")? + start];
    let mut text = String::new();
    let mut tag = false;
    for c in body.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag => text.push(c),
            _ => {}
        }
    }
    Some(text)
}

/// asciidoctor `html5.rb` `convert_document` / `convert_embedded`: a manual page's title is
/// `#{node.doctitle} Manual Page`; any other document's is its title.
#[test]
fn a_manual_pages_title_reads_manual_page() -> Result<(), Error> {
    let manpage = "= tool(1)\n:doctype: manpage\n:manmanual: Tool Manual\n:mansource: Tool 1.0\n\n== Name\n\ntool - does things\n";
    let article = "= Field Guide\n\nBody.\n";
    let cases: &[(&str, &str, bool, &str)] = &[
        ("manpage, full", manpage, false, "tool(1) Manual Page"),
        ("manpage, glyph export", manpage, true, "tool(1) Manual Page"),
        ("article, full", article, false, "Field Guide"),
        ("article, glyph export", article, true, "Field Guide"),
    ];
    let mut failed = Vec::new();
    for (name, source, glyph, want) in cases {
        let got = h1_text(&render(source, *glyph)?);
        if got.as_deref() != Some(*want) {
            failed.push(format!("{name}: got {got:?}, want {want:?}"));
        }
    }
    assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    Ok(())
}
