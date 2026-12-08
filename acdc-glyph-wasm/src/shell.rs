//! Shell templates: the HTML the converter writes around a block's content, by block kind.

use acdc_converters_core::Converter as _;

/// The converter's Glyph export of `source`, markers in.
fn glyph_html(source: &str) -> Result<String, String> {
    let converter = acdc_converters_html::Converter::new(
        acdc_converters_core::Options::builder().embedded(true).build(),
        crate::options_builder(None),
    )
    .map_err(|e| e.to_string())?;
    let parsed = acdc_parser::parse(source, converter.parser_options()).map_err(|e| e.to_string())?;
    converter
        .convert_to_string(
            parsed.document(),
            &acdc_converters_html::RenderOptions { embedded: true, glyph_export: true, ..Default::default() },
        )
        .map_err(|e| format!("render: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explore() {
        let samples = [
            "Some text here.",
            "[#glyphid.glyphrole]\n.A title\nSome text here.",
            "== Head text",
            "[#glyphid.glyphrole]\n== Head text",
            "* One",
            ". One",
            "[start=3]\n. One",
            "* [ ] Open",
            "____\nQuoted text.\n____",
            "NOTE: Body text.",
            "[NOTE]\n====\nOne.\n\nTwo.\n====",
            "[source,glyphlang]\n----\nlet x = 1\n----",
            "[source]\n----\nplain code\n----",
            " plain code",
            "|===\n| A | B\n\n| 1 | 2\n|===",
            "[cols=\"<,>\",frame=ends,grid=rows]\n|===\n| A | B\n\n| 1 | 2\n|===",
            ":stem: latexmath\n\n[stem]\n++++\na^2\n++++",
            "image::x.png[alt]",
            "'''",
            "++++\n<div>Raw text</div>\n++++",
        ];
        let mut out = String::new();
        for s in samples {
            out.push_str(&format!("=== {s:?}\n{}\n", glyph_html(s).unwrap()));
        }
        std::fs::write("/Volumes/mySSD-512-1/claude-tmp/claude-501/s/007566725779/scratchpad/glyph-export.txt", out).unwrap();
    }
}
