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

/// A style asciidoctor knows on an open block, written delimited and as a paragraph, and
/// asciidoctor 2.0.26's shell for it, measured. `partintro` stands in a book part (outside one
/// asciidoctor drops the block with an error). A part's intro gathered from other blocks
/// (parser.rb 405-436: a `[partintro]` paragraph, or any first block) is Glyph's `sections.ts`
/// mark on each block, not a shell this converter adds.
const KNOWN: [(&str, &str); 5] = [
    ("= B\n:doctype: book\n\n= Part\n\n[partintro,role=r]\n--\nx\n--\n\n== Ch\n\ny\n", r#"<div class="openblock partintro r">"#),
    ("[abstract,role=r]\n--\nx\n--\n", r#"<div class="quoteblock abstract r">"#),
    ("[abstract,role=r]\nx\n", r#"<div class="quoteblock abstract r">"#),
    ("[open,role=r]\n--\nx\n--\n", r#"<div class="openblock r">"#),
    ("[open,role=r]\nx\n", r#"<div class="openblock r">"#),
];

#[test]
fn a_known_style_on_an_open_block_is_the_shell_asciidoctor_writes() -> Result<(), Error> {
    let mut wrong = Vec::new();
    for (source, want) in KNOWN {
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
        let got = output
            .lines()
            .map(str::trim)
            .find(|l| l.contains("class=\"openblock") || l.contains("class=\"quoteblock"))
            .unwrap_or("(no open or quote shell)");
        if got != want {
            wrong.push(format!("{source:?}: {got} (asciidoctor: {want})"));
        }
    }
    assert!(wrong.is_empty(), "{} of 5 differ:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}
