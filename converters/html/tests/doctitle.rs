//! The page title is Asciidoctor's `doctitle`, with `untitled-label` when there is none. The
//! expected titles are what Asciidoctor 2.0.26 writes in `<title>` for each source.

use acdc_converters_core::Options;
use acdc_converters_html::{Converter, HtmlVariant, RenderOptions, doctitle, head_meta};
use acdc_parser::{Options as ParserOptions, parse};

type Error = Box<dyn std::error::Error>;

#[rstest::rstest]
#[case("= Title\n:toc:\n\nBody.\n", "Title")]
#[case("= Title\nAda Lovelace <ada@example.com>\nv1.0, 2026-01-01\n\nBody.\n", "Title")]
#[case("// lead comment\n= Title\n\nBody.\n", "Title")]
#[case("Just text.\n", "Untitled")]
#[case(":untitled-label: Nameless\n\nJust text.\n", "Nameless")]
#[case("Just a paragraph.\n\n== Section One\n\nBody.\n", "Section One")]
#[case("----\n= Fake\n----\n\n= Real Doc Title\n\nBody.\n", "Real Doc Title")]
#[case("= Head\n:title: Attr Title\n\nBody.\n", "Attr Title")]
#[case(":title: Attr Title\n\nJust text.\n", "Attr Title")]
#[case("= Main: Sub\n\nBody.\n", "Main: Sub")]
#[case("= *Bold* and {author}\nAda Lovelace\n\nBody.\n", "Bold and Ada Lovelace")]
#[case("= Fish &amp; Chips\n\nBody.\n", "Fish &amp; Chips")]
#[case("= Title\r\n:toc:\r\n\r\nBody.\r\n", "Title")]
fn the_page_title_is_asciidoctors_doctitle(
    #[case] source: &str,
    #[case] title: &str,
    #[values(HtmlVariant::Standard, HtmlVariant::Semantic)] variant: HtmlVariant,
) -> Result<(), Error> {
    let parsed = parse(source, &ParserOptions::default())?;
    let converter = Converter::new_with_variant(Options::default(), ParserOptions::builder(), variant)?;
    let output = converter.convert_to_string(parsed.document(), &RenderOptions { embedded: false, ..RenderOptions::default() })?;
    assert_eq!(output.matches("<title>").count(), 1, "{output}");
    assert!(output.contains(&format!("<title>{title}</title>")), "{output}");
    let untitled = matches!(title, "Untitled" | "Nameless");
    assert_eq!(doctitle(parsed.document()).is_none(), untitled);
    Ok(())
}

/// The description the head writes is the header's `description`, as Asciidoctor 2.0.26 writes
/// `<meta name="description">`; `None` writes none.
#[rstest::rstest]
#[case("= T\n:description: About the guide.\n\nFirst para.\n", Some("About the guide."))]
#[case("= T\n\nFirst para.\n", None)]
#[case("= T\n:description:\n\nFirst para.\n", Some(""))]
#[case("= T\n:product: Glyph\n:description: About {product} & more.\n\nFirst para.\n", Some("About Glyph & more."))]
#[case("= T\n:description: Header one.\n\nFirst para.\n\n:description: Body one.\n\nSecond.\n", Some("Header one."))]
#[case("= T\n\nFirst para.\n\n:description: Body only.\n\nSecond.\n", None)]
#[case(":description: No header.\n\nFirst para.\n", Some("No header."))]
#[case("= T\n:description: Has *bold* and <tag>\n\nFirst.\n", Some("Has *bold* and <tag>"))]
#[case("= T\n:description!:\n\nFirst.\n", None)]
#[case("= T\r\n:description: About the guide.\r\n\r\nFirst para.\r\n", Some("About the guide."))]
fn the_description_is_the_headers_value(#[case] source: &str, #[case] description: Option<&str>) -> Result<(), Error> {
    let parsed = parse(source, &ParserOptions::default())?;
    assert_eq!(head_meta(parsed.document().attributes(), "description").as_deref(), description);
    let converter = Converter::new_with_variant(Options::default(), ParserOptions::builder(), HtmlVariant::Standard)?;
    let output = converter.convert_to_string(parsed.document(), &RenderOptions { embedded: false, ..RenderOptions::default() })?;
    let written = description.map(|d| format!("<meta name=\"description\" content=\"{}\">", d.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")));
    assert_eq!(output.contains("<meta name=\"description\""), written.is_some(), "{output}");
    if let Some(written) = written {
        assert!(output.contains(&written), "{output}");
    }
    Ok(())
}
