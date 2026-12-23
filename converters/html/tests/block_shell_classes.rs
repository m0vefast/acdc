//! A block whose style names nothing asciidoctor knows (no extension registered: `wavedrom`,
//! `tikz`, `mermaid`, `plantuml`) keeps its own shell, as asciidoctor 2.0.26 writes it: the
//! style never becomes the shell's class (`convert_literal`, html5.rb:692; `convert_listing`,
//! `convert_example`, `convert_sidebar`, `convert_quote`, `convert_paragraph`), save an open
//! block's, which carries it after `openblock` (`convert_open`).
use acdc_converters_core::Options;
use acdc_converters_html::{Converter, HtmlVariant, RenderOptions};
use acdc_parser::{Options as ParserOptions, parse};

type Error = Box<dyn std::error::Error>;

const STYLES: [&str; 4] = ["wavedrom", "tikz", "mermaid", "plantuml"];

/// Each block's delimiter (none: a paragraph) and asciidoctor 2.0.26's first line for
/// `[<style>,role=r]` on it, measured; `{s}` is the style.
const BLOCKS: [(&str, &str); 7] = [
    ("....", r#"<div class="literalblock r">"#),
    ("----", r#"<div class="listingblock r">"#),
    ("====", r#"<div class="exampleblock r">"#),
    ("****", r#"<div class="sidebarblock r">"#),
    ("____", r#"<div class="quoteblock r">"#),
    ("--", r#"<div class="openblock {s} r">"#),
    ("", r#"<div class="paragraph r">"#),
];

fn first_line(source: &str) -> Result<String, Error> {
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
    Ok(output.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim().to_owned())
}

#[test]
fn an_unknown_style_keeps_the_blocks_own_shell() -> Result<(), Error> {
    let mut wrong = Vec::new();
    for (delimiter, want) in BLOCKS {
        for style in STYLES {
            let source = if delimiter.is_empty() {
                format!("[{style},role=r]\nx\n")
            } else {
                format!("[{style},role=r]\n{delimiter}\nx\n{delimiter}\n")
            };
            let want = want.replace("{s}", style);
            let got = first_line(&source)?;
            if got != want {
                wrong.push(format!("{delimiter:?} [{style}]: {got} (asciidoctor: {want})"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} of 28 differ:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}
