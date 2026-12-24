//! The text between a macro's brackets, as the user means it and as the source writes it.
//!
//! Asciidoctor ends a macro at the first `]` no backslash precedes and reads `\]` back as `]`
//! (`InlineFootnoteMacroRx`, `Substitutors#normalize_text`). A macro inside, substituted
//! before the outer one, takes its own brackets with it: its bytes stay as they are.

use crate::ast::InlineKind;
use crate::grammar::brackets::{Nesting, macro_rank, opened_rank, unescaped_bracket_end};
use crate::{Error, LineIndex, Location, Options};

const FOOTNOTE: &str = "footnote:";

/// `text` as written between the brackets of the macro `opener` opens (`footnote:`, `link:`).
#[must_use]
pub fn write_macro_text(opener: &str, text: &str) -> String {
    let mut out = outside_inner_macros(opener, text, |part| part.replace(']', "\\]"));
    // A closing `\` would escape the macro's own `]`; a footnote's text is stripped.
    if is_footnote(opener) && out.ends_with('\\') {
        out.push(' ');
    }
    out
}

/// The text `written` stands for between the brackets of the macro `opener` opens.
#[must_use]
pub fn read_macro_text(opener: &str, written: &str) -> String {
    let written = match written.strip_suffix(' ') {
        Some(body) if is_footnote(opener) && body.ends_with('\\') => body,
        _ => written,
    };
    outside_inner_macros(opener, written, |part| part.replace("\\]", "]"))
}

/// `text` as a footnote writes it; `None` when no bytes read back as one footnote holding it
/// (a macro inside it that is not closed, a line break).
///
/// # Errors
///
/// The parser's own failure.
pub fn write_footnote_text(text: &str, options: &Options<'_>) -> Result<Option<String>, Error> {
    let written = write_macro_text(FOOTNOTE, text);
    // Blanks at a footnote's end are not part of it (`normalize_text` strips them).
    if text.contains(['\n', '\r']) || read_macro_text(FOOTNOTE, &written).trim_end() != text.trim_end() {
        return Ok(None);
    }
    let before = "a ";
    let call = format!("{FOOTNOTE}[{written}]");
    let source = format!("{before}{call} b");
    let parsed = crate::parse_inline(&source, options)?;
    let lines = LineIndex::new(&source);
    let whole = before.len()..before.len() + call.len();
    let reads = text.is_empty()
        || parsed.content().inlines().any(|inline| {
            matches!(inline.kind(), InlineKind::Footnote(_)) && lines.range(&Location::from(inline.location())) == Some(whole.clone())
        });
    Ok(reads.then_some(written))
}

fn is_footnote(opener: &str) -> bool {
    opener.starts_with(FOOTNOTE)
}

/// `each` over the parts of `text` that stand in no macro substituted before the one `opener` opens.
fn outside_inner_macros(opener: &str, text: &str, each: impl Fn(&str) -> String) -> String {
    let outer = macro_rank(opener).unwrap_or(0);
    let mut out = String::with_capacity(text.len() + 4);
    let (mut from, mut at) = (0, 0);
    while let Some(open) = text[at..].find('[').map(|i| at + i) {
        at = open + 1;
        let Some(rank) = opened_rank(&text[from..open]).filter(|&rank| rank < outer) else { continue };
        let nesting = if rank == 0 { Nesting::Literal } else { Nesting::Except(rank) };
        let close = if text[at..].starts_with(']') { Some(at) } else { unescaped_bracket_end(text, at, nesting, |_| true) };
        let Some(close) = close else { continue };
        out.push_str(&each(&text[from..open]));
        out.push_str(&text[open..=close]);
        from = close + 1;
        at = from;
    }
    out.push_str(&each(&text[from..]));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[derive(serde::Deserialize)]
    struct Row {
        text: String,
        /// Null: no bytes hold it.
        footnote: Option<String>,
    }

    /// The table the page's panel runs too (`fixtures/macro-text.json`).
    #[test]
    fn a_footnote_text_is_written_and_read_back_as_typed() {
        let rows: Vec<Row> = serde_json::from_str(include_str!("../fixtures/macro-text.json")).expect("macro-text.json");
        assert!(rows.len() >= 15, "{} rows", rows.len());
        let mut wrong = Vec::new();
        for row in rows {
            let got = write_footnote_text(&row.text, &Options::default()).expect("parses");
            if got != row.footnote {
                wrong.push(format!("{:?}: wrote {got:?}, want {:?}", row.text, row.footnote));
            } else if let Some(written) = got {
                let back = read_macro_text(FOOTNOTE, &written);
                if back.trim_end() != row.text.trim_end() {
                    wrong.push(format!("{:?}: reads back {back:?}", row.text));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    proptest! {
        /// Whatever is typed, the bytes written stand for exactly it, in every macro.
        #[test]
        fn what_is_written_reads_back_as_the_text(
            text in prop::collection::vec(prop::sample::select(vec![
                "a", " ", "[", "]", "\\", "link:x[", "image:i.png[", "kbd:[", "stem:[", "xref:y[", "<<", ">>", "`", "*", "末",
            ]), 0..12).prop_map(|p| p.concat()),
            opener in prop::sample::select(vec![FOOTNOTE, "link:", "xref:", "kbd:", "btn:", "menu:"]),
        ) {
            let written = write_macro_text(opener, &text);
            // A footnote's text is stripped: `\ ` at its end is the `\` alone.
            let means = if opener == FOOTNOTE && text.ends_with("\\ ") { &text[..text.len() - 1] } else { &text };
            prop_assert_eq!(read_macro_text(opener, &written), means, "written {:?}", written);
        }
    }
}
