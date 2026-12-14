//! A horizontal description list's `labelwidth` / `itemwidth` become its table's columns, as
//! asciidoctor 2.0.26 writes them (`converter/html5.rb` `convert_dlist`, horizontal branch).
//! Each expected head is asciidoctor's own output for the same source.

use acdc_converters_core::{Converter as _, Options};
use acdc_converters_html::{Converter, HtmlVariant, RenderOptions};
use acdc_parser::{Options as ParserOptions, parse};

type Error = Box<dyn std::error::Error>;

#[rstest::rstest]
#[case::both("[horizontal,labelwidth=25,itemwidth=75]", "<table>\n<colgroup>\n<col style=\"width: 25%;\">\n<col style=\"width: 75%;\">\n</colgroup>\n<tr>")]
#[case::percent_signs("[horizontal,labelwidth=25%,itemwidth=75%]", "<table>\n<colgroup>\n<col style=\"width: 25%;\">\n<col style=\"width: 75%;\">\n</colgroup>\n<tr>")]
#[case::label_only("[horizontal,labelwidth=30]", "<table>\n<colgroup>\n<col style=\"width: 30%;\">\n<col>\n</colgroup>\n<tr>")]
#[case::item_only("[horizontal,itemwidth=60]", "<table>\n<colgroup>\n<col>\n<col style=\"width: 60%;\">\n</colgroup>\n<tr>")]
#[case::neither("[horizontal]", "<table>\n<tr>")]
#[case::second_attribute_line("[horizontal]\n[labelwidth=\"25\", itemwidth=\"75\"]", "<table>\n<colgroup>\n<col style=\"width: 25%;\">\n<col style=\"width: 75%;\">\n</colgroup>\n<tr>")]
fn horizontal_list_columns_take_the_written_widths(#[case] attributes: &str, #[case] head: &str) -> Result<(), Error> {
    let source = format!("{attributes}\nterm:: def\n");
    let converter = Converter::new_with_variant(Options::default(), ParserOptions::builder(), HtmlVariant::Standard)?;
    let parsed = parse(&source, converter.parser_options())?;
    let options = RenderOptions { embedded: true, ..RenderOptions::default() };
    let html = converter.convert_to_string(parsed.document(), &options)?;
    let at = html.find("<table>").ok_or_else(|| format!("no table: {html}"))?;
    let end = html[at..].find("<tr>").ok_or_else(|| format!("no row: {html}"))? + at + "<tr>".len();
    assert_eq!(&html[at..end], head, "{source}");
    Ok(())
}
