//! Document shells: the header around the document title, the footnotes list around its entries.
//! The title is cut from the converter's Glyph export; the footnotes list from its plain HTML, as
//! the export writes the entries' content and no list around them.

use crate::shell::{glyph_html, html, markers, strip, ShellParams};
use crate::shell_table::{only, slot, splice, swap, tree, with_tail};

/// The document template kinds.
pub const KINDS: &[&str] = &["title", "footnotes", "footnote"];

const STAND_TITLE: &str = "Shell title";
const STAND_SUB: &str = "Shell sub";
const STAND_NOTE: &str = "Shell note";

/// The bytes between `<!--{tag}…-->` and the next `<!--/{tag}-->` in `marked`.
pub(crate) fn marked_span(marked: &str, tag: &str, from: usize) -> Option<std::ops::Range<usize>> {
    let all = markers(marked);
    let open = all.iter().find(|m| m.open && m.at.start >= from && marked.get(m.at.clone()).is_some_and(|t| t.strip_prefix(&format!("<!--{tag}")).is_some_and(|rest| rest.starts_with([' ', '-']))))?;
    let close = all.iter().find(|m| !m.open && m.at.start > open.at.start && marked.get(m.at.clone()) == Some(&format!("<!--/{tag}-->")))?;
    Some(open.at.end..close.at.start)
}

fn title_template(p: &ShellParams) -> Result<String, String> {
    let title = if p.subtitle { format!("{STAND_TITLE}: {STAND_SUB}") } else { STAND_TITLE.to_string() };
    let marked = glyph_html(&format!("= {title}\n\n{STAND_NOTE}."))?;
    let header = strip(marked.get(marked_span(&marked, "H", 0).ok_or("no header drawn")?).ok_or("header")?);
    let nodes = tree(&header)?;
    let div = only(&nodes, "div")?;
    if div.attr("id") != Some("header") || div.children.len() != 1 {
        return Err("the stand-in header drawn other than one `<h1>` in `<div id=\"header\">`".into());
    }
    let h1 = only(&div.children, "h1")?;
    if header.get(h1.inner.clone()) != Some(title.as_str()) {
        return Err(format!("the stand-in title drawn as {:?}", header.get(h1.inner.clone())));
    }
    let mut cuts = vec![(h1.inner.start..h1.inner.start + STAND_TITLE.len(), slot(0))];
    if p.subtitle {
        cuts.push((h1.inner.end - STAND_SUB.len()..h1.inner.end, slot(1)));
    }
    splice(&header, 0..header.len(), &cuts)
}

/// The stand-in document's plain HTML and its footnotes list's place among the top elements.
fn footnotes_drawn() -> Result<(String, Vec<crate::shell_table::Node>, usize), String> {
    let drawn = html(&format!("{STAND_NOTE}.footnote:[{STAND_NOTE}]"), false)?;
    let nodes = tree(&drawn)?;
    let at = nodes.iter().position(|n| n.attr("id") == Some("footnotes")).ok_or("no footnotes list drawn")?;
    Ok((drawn, nodes, at))
}

fn footnotes_template() -> Result<String, String> {
    let (drawn, nodes, at) = footnotes_drawn()?;
    let section = nodes.get(at).ok_or("footnotes")?;
    let names: Vec<&str> = section.children.iter().map(|c| c.name.as_str()).collect();
    if names != ["hr", "div"] {
        return Err(format!("the stand-in footnotes list holds {names:?}"));
    }
    let entry = section.children.get(1).ok_or("entry")?;
    let end = nodes.get(at + 1).map_or(drawn.len(), |next| next.outer.start);
    splice(&drawn, section.outer.start..end, &[(entry.outer.start..section.inner.end, slot(0))])
}

fn footnote_template() -> Result<String, String> {
    let (drawn, nodes, at) = footnotes_drawn()?;
    let section = nodes.get(at).ok_or("footnotes")?;
    let entry = section.children.get(1).ok_or("no footnote drawn")?;
    if entry.attr("class") != Some("footnote") {
        return Err("the stand-in footnote drawn without `class=\"footnote\"`".into());
    }
    let a = only(&entry.children, "a")?;
    let content = a.outer.end + 2..entry.inner.end;
    if drawn.get(a.outer.end..content.start) != Some(". ") || drawn.get(content.clone()) != Some(STAND_NOTE) {
        return Err(format!("the stand-in footnote drawn as {:?}", drawn.get(entry.outer.clone())));
    }
    let shell = splice(&drawn, with_tail(section, 1)?, &[(content, slot(0))])?;
    let shell = swap(&shell, "id=\"_footnotedef_1\"", "id=\"_footnotedef_{number}\"")?;
    swap(&shell, "href=\"#_footnoteref_1\">1</a>", "href=\"#_footnoteref_{number}\">{number}</a>")
}

/// `kind`'s template for `params`.
///
/// - `title` (`subtitle`): `<div id="header">` holding the `<h1>`; slots: the title's text, then
///   the subtitle's. A header that also draws authors, a revision or a table of contents is not
///   a template's.
/// - `footnotes`: the list; one slot, its entries.
/// - `footnote`: one entry; place `{number}`; one slot, the content the Glyph export marks
///   between `<!--F {number} …-->` and `<!--/F-->`.
pub fn template(kind: &str, params: &ShellParams) -> Result<String, String> {
    match kind {
        "title" => title_template(params),
        "footnotes" => footnotes_template(),
        "footnote" => footnote_template(),
        other => Err(format!("no document shell `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const VALUES: [(&str, &str, &str); 2] = [("real", "Real Title", "Real note"), ("odd", "T & <x> \"q\"", "Odd & <note> \"q\"")];

    /// The text runs the export marks in `marked[span]`, their markers off.
    fn runs(marked: &str, span: &std::ops::Range<usize>) -> Vec<String> {
        let mut out = Vec::new();
        let mut from = span.start;
        while let Some(run) = marked_span(marked, "T", from).filter(|r| r.end <= span.end) {
            out.push(strip(&marked[run.clone()]));
            from = run.end;
        }
        out
    }

    // A title with and without a subtitle, of plain and of escaped text: the template filled with
    // the export's text runs is byte for byte the header the export draws.
    #[test]
    fn the_title_template_filled_is_what_the_converter_draws() {
        let mut cases = 0;
        let mut wrong = Vec::new();
        for (values, title, _) in VALUES {
            for subtitle in [false, true] {
                let written = if subtitle { format!("{title}: Sub {title}") } else { title.to_string() };
                let marked = glyph_html(&format!("= {written}\n\nText.")).unwrap();
                let span = marked_span(&marked, "H", 0).unwrap();
                let pieces = runs(&marked, &span);
                assert_eq!(pieces.len(), 1 + usize::from(subtitle), "fixture control: {values} {subtitle}");
                let mut got = template("title", &ShellParams { subtitle, ..Default::default() }).unwrap();
                for (k, piece) in pieces.iter().enumerate() {
                    got = got.replacen(&slot(k), piece, 1);
                }
                let want = strip(&marked[span]);
                if got != want {
                    wrong.push(format!("{values} subtitle={subtitle}\n  filled: {got:?}\n  drawn:  {want:?}"));
                }
                cases += 1;
            }
        }
        assert_eq!(cases, 4);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    // One to three footnotes, one of them named and referred to twice, of plain and of escaped
    // text: the list filled with each entry's number and the content the export marks for it is
    // byte for byte the list the plain HTML draws.
    #[test]
    fn the_footnote_templates_filled_with_the_exports_content_are_what_the_converter_draws() {
        let list = template("footnotes", &ShellParams::default()).unwrap();
        let entry = template("footnote", &ShellParams::default()).unwrap();
        let mut cases = 0;
        let mut wrong = Vec::new();
        for (values, _, note) in VALUES {
            for count in 1..=3 {
                let mut source = String::from("Text.");
                for i in 1..=count {
                    if i == 2 {
                        source.push_str(&format!(" More.footnote:named[{note} {i}] again.footnote:named[]"));
                    } else {
                        source.push_str(&format!(" More.footnote:[{note} {i}]"));
                    }
                }
                let marked = glyph_html(&source).unwrap();
                let mut entries = String::new();
                let mut from = 0;
                let mut numbers = 0;
                while let Some(span) = marked_span(&marked, "F", from) {
                    numbers += 1;
                    let open = marked[..span.start].rfind("<!--F ").unwrap();
                    let number = marked[open..span.start].split(' ').nth(1).unwrap();
                    entries.push_str(&entry.replace("{number}", number).replacen(&slot(0), &strip(&marked[span.clone()]), 1));
                    from = span.end;
                }
                assert_eq!(numbers, count, "fixture control: {values} {count}");
                let got = list.replacen(&slot(0), &entries, 1);
                let drawn = html(&source, false).unwrap();
                let tops = tree(&drawn).unwrap();
                let section = tops.iter().find(|n| n.attr("id") == Some("footnotes")).unwrap();
                let want = &drawn[section.outer.start..];
                if got != want {
                    wrong.push(format!("{values} {count}\n  filled: {got:?}\n  drawn:  {want:?}"));
                }
                cases += 1;
            }
        }
        assert_eq!(cases, 6);
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn an_unknown_document_kind_is_refused() {
        assert!(template("toc", &ShellParams::default()).is_err());
    }
}
