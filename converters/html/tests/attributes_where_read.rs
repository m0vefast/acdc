//! An attribute set in the body reaches the blocks after it and not those before, and an
//! `AsciiDoc` table cell's assignment stays in the cell: image targets, captions, admonition
//! icons and callouts each read the attributes where the block stands. The expected fragments
//! are what Asciidoctor 2.0.26 writes for each source, in order.

use acdc_converters_core::Options;
use acdc_converters_html::{Converter, HtmlVariant, RenderOptions};
use acdc_parser::{Options as ParserOptions, parse};

const MARKERS: &[&str] = &["src=\"", "class=\"title\">", "class=\"conum\"", "class=\"fa icon-"];

#[rstest::rstest]
#[case("= T\n:imagesdir: img\n\nimage::a.png[]\n", &["src=\"img/a.png\""])]
#[case("para\n\n:imagesdir: img\n\nimage::a.png[]\n", &["src=\"img/a.png\""])]
#[case("image::a.png[]\n\n:imagesdir: img\n\npara\n", &["src=\"a.png\""])]
#[case("para\n\n:imagesdir: img\n\nSee image:a.png[] here.\n", &["src=\"img/a.png\""])]
#[case("|===\na|\n:imagesdir: img\n\nimage::a.png[]\n|===\n\nimage::b.png[]\n", &["src=\"img/a.png\"", "src=\"b.png\""])]
#[case(":imagesdir: img\n\nimage::../a.png[]\n", &["src=\"a.png\""])]
#[case(".One\n====\na\n====\n\n:example-caption: Ex\n\n.Two\n====\nb\n====\n",
    &["<div class=\"title\">Example 1. One</div>", "<div class=\"title\">Ex 2. Two</div>"])]
#[case(":example-caption!:\n\n.One\n====\na\n====\n", &["<div class=\"title\">One</div>"])]
#[case(".One\n====\na\n====\n\n:example-caption!:\n\n.Two\n====\nb\n====\n",
    &["<div class=\"title\">Example 1. One</div>", "<div class=\"title\">Two</div>"])]
#[case("para\n\n:figure-caption: Fig\n\n.T\nimage::a.png[]\n", &["src=\"a.png\"", "<div class=\"title\">Fig 1. T</div>"])]
#[case("para\n\n:table-caption: Tab\n\n.T\n|===\n|a\n|===\n", &["<caption class=\"title\">Tab 1. T</caption>"])]
#[case("NOTE: one\n\n:icons: font\n\nNOTE: two\n", &["<div class=\"title\">Note</div>", "<i class=\"fa icon-note\" title=\"Note\"></i>"])]
#[case(":icons: font\n\nNOTE: one\n\n:icons!:\n\nNOTE: two\n", &["<i class=\"fa icon-note\" title=\"Note\"></i>", "<div class=\"title\">Note</div>"])]
#[case("----\nx // <1>\n----\n<1> a\n\n:icons: font\n\n----\ny // <1>\n----\n<1> b\n",
    &["<pre>x // <b class=\"conum\">(1)</b></pre>", "<ol>\n<li>", "<pre>y <i class=\"conum\" data-value=\"1\"></i><b>(1)</b></pre>",
      "<td><i class=\"conum\" data-value=\"1\"></i><b>1</b></td>"])]
fn an_attribute_is_read_where_the_block_stands(#[case] source: &str, #[case] want: &[&str]) -> Result<(), Box<dyn std::error::Error>> {
    let parsed = parse(source, &ParserOptions::default())?;
    let converter = Converter::new_with_variant(Options::default(), ParserOptions::builder(), HtmlVariant::Standard)?;
    let output = converter.convert_to_string(parsed.document(), &RenderOptions { embedded: true, ..RenderOptions::default() })?;
    let mut from = 0;
    for fragment in want {
        let Some(at) = output[from..].find(fragment) else {
            panic!("{source:?}: {fragment:?} not found after byte {from} in\n{output}");
        };
        from += at + fragment.len();
    }
    for marker in MARKERS {
        let wanted = want.iter().map(|f| f.matches(marker).count()).sum::<usize>();
        assert_eq!(output.matches(marker).count(), wanted, "{source:?}: {marker:?} count in\n{output}");
    }
    Ok(())
}
