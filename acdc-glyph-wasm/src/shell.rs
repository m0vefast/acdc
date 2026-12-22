//! Shell templates: the HTML the converter writes around a block's content, by block kind.
//!
//! A template is the converter's own Glyph export of a block of that kind, its content cut out
//! where the converter's markers bound it (a text run, a list item, a child block) or where a
//! stand-in value stands (a formula's TeX, an image's target): `<template data-k="k">` for the
//! `k`-th piece of content (a `template` stands wherever HTML puts it, a table row's place
//! included), `{name}` for a value written into the shell itself (an id, a role,
//! a code language). The page fills it; the converter stays the one source of every shell.

use acdc_converters_core::Converter as _;
use serde::Deserialize;

/// The values a template varies by. A flag says the block carries the value; the value itself
/// is a `{name}` place in the template.
#[derive(Debug, Default, Deserialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct ShellParams {
    /// `{id}` on the block's element.
    pub id: bool,
    /// `{role}` among the block's classes.
    pub role: bool,
    /// A block title, its text a slot.
    pub title: bool,
    /// A listing's `{lang}`.
    pub lang: bool,
    /// An ordered list's `{start}`.
    pub start: bool,
    /// A heading's level, 2 to 6 (`==` .. `======`); an ordered list's, 1 to 5 (`.` .. `.....`).
    pub level: Option<u8>,
    /// An admonition's type: `note`, `tip`, `important`, `warning`, `caution`.
    #[serde(rename = "type")]
    pub admonition: Option<String>,
    /// A table's header row.
    pub header: bool,
    /// A table's footer row.
    pub footer: bool,
    /// A table's `{stripes}` class.
    pub stripes: bool,
    /// A table sized to its content (`fit-content`), not stretched.
    pub autowidth: bool,
    /// A table cell drawn as `th` (in the header row, or a header-styled cell in the body).
    pub th: bool,
    /// A table cell's `{colspan}`.
    pub colspan: bool,
    /// A table cell's `{rowspan}`.
    pub rowspan: bool,
    /// A table cell holding AsciiDoc blocks (`a|`).
    pub asciidoc: bool,
    /// A document title's subtitle.
    pub subtitle: bool,
}

/// The block kinds a template is drawn for.
pub const KINDS: &[&str] = &["paragraph", "heading", "ulist", "olist", "checklist", "quote", "admonition", "listing", "literal", "stem", "image", "break", "pass"];

/// The values a block is written with: stand-ins for a template, real ones for its check.
struct Values {
    id: &'static str,
    role: &'static str,
    lang: &'static str,
    start: &'static str,
    tex: &'static str,
    target: &'static str,
    alt: &'static str,
    text: &'static str,
    title: &'static str,
    /// The id the converter gives a heading of `text` with none written.
    auto_id: &'static str,
    /// The caption the converter puts before the one image's title.
    caption: &'static str,
}

const STAND_IN: Values = Values {
    id: "glyphshellid",
    role: "glyphshellrole",
    lang: "glyphshelllang",
    start: "987654321",
    tex: "glyphshelltex",
    target: "glyphshelltarget.png",
    alt: "glyphshellalt",
    text: "Shell text",
    title: "Shell title",
    auto_id: "_shell_text",
    caption: "Figure 1. ",
};

/// `kind`'s block written with `v`.
fn source_of(kind: &str, p: &ShellParams, v: &Values) -> Result<String, String> {
    // An id is written as a named attribute: in the shorthand a `.` in it would start a role.
    let shorthand = if p.role { format!(".{}", v.role) } else { String::new() };
    let attrs = |first: &str, rest: &[String]| -> String {
        let mut list = vec![format!("{first}{shorthand}")];
        list.extend(rest.iter().cloned());
        if p.id {
            list.push(format!("id=\"{}\"", v.id));
        }
        let list: Vec<String> = list.into_iter().filter(|a| !a.is_empty()).collect();
        if list.is_empty() { String::new() } else { format!("[{}]\n", list.join(",")) }
    };
    let title = if p.title { format!(".{}\n", v.title) } else { String::new() };
    let header = |first: &str, rest: &[String]| format!("{title}{}", attrs(first, rest));
    let text = v.text;
    let body = match kind {
        "paragraph" => format!("{}{text}.", header("", &[])),
        "heading" => {
            let level = p.level.unwrap_or(2);
            if !(2..=6).contains(&level) {
                return Err(format!("a heading's level is 2 to 6, not {level}"));
            }
            format!("{}{} {text}", attrs("", &[]), "=".repeat(usize::from(level)))
        }
        "ulist" => format!("{}* {text}", header("", &[])),
        "olist" => {
            let level = p.level.unwrap_or(1);
            if !(1..=5).contains(&level) {
                return Err(format!("an ordered list's level is 1 to 5, not {level}"));
            }
            format!("{}{} {text}", header("", &if p.start { vec![format!("start={}", v.start)] } else { vec![] }), ".".repeat(usize::from(level)))
        }
        "checklist" => format!("{}* [ ] {text}", header("", &[])),
        "quote" => format!("{}____\n{text}.\n____", header("", &[])),
        "admonition" => {
            let t = p.admonition.as_deref().ok_or("an admonition needs its type")?;
            let t = match t {
                "note" | "tip" | "important" | "warning" | "caution" => t.to_ascii_uppercase(),
                other => return Err(format!("no admonition type `{other}`")),
            };
            format!("{}{t}: {text}.", header("", &[]))
        }
        "listing" => format!("{}----\n{text}\n----", header("source", &if p.lang { vec![v.lang.to_string()] } else { vec![] })),
        "literal" => format!("{}....\n{text}\n....", header("", &[])),
        "stem" => format!(":stem: latexmath\n\n{}++++\n{}\n++++", header("stem", &[]), v.tex),
        "image" => format!("{}image::{}[{}]", header("", &[]), v.target, v.alt),
        "break" => format!("{}'''", attrs("", &[])),
        "pass" => format!("{}++++\n{text}\n++++", header("", &[])),
        other => return Err(format!("no shell for the block kind `{other}`")),
    };
    Ok(body)
}

/// The converter's Glyph export of `source`, markers in.
pub(crate) fn glyph_html(source: &str) -> Result<String, String> {
    html(source, true)
}

/// The converter's embedded HTML of `source`, its Glyph export or not.
pub(crate) fn html(source: &str, glyph_export: bool) -> Result<String, String> {
    let converter = acdc_converters_html::Converter::new(
        acdc_converters_core::Options::builder().embedded(true).build(),
        crate::options_builder(None),
    )
    .map_err(|e| e.to_string())?;
    let parsed = crate::parse_text(source, None, converter.parser_options()).map_err(|e| e.to_string())?;
    converter
        .convert_to_string(
            parsed.document(),
            &acdc_converters_html::RenderOptions { embedded: true, glyph_export, ..Default::default() },
        )
        .map_err(|e| format!("render: {e}"))
}

/// A marker the converter writes: `<!--X …-->` opens, `<!--/X-->` closes.
pub(crate) struct Marker {
    pub at: std::ops::Range<usize>,
    pub open: bool,
}

pub(crate) fn markers(html: &str) -> Vec<Marker> {
    let mut out = Vec::new();
    let mut from = 0;
    while let Some(i) = html[from..].find("<!--") {
        let start = from + i;
        let Some(len) = html[start..].find("-->") else { break };
        let end = start + len + 3;
        let inner = &html[start + 4..end - 3];
        let tag = inner.trim_start_matches('/').split(' ').next().unwrap_or("");
        if matches!(tag, "B" | "L" | "T" | "F" | "I" | "H") {
            out.push(Marker { at: start..end, open: !inner.starts_with('/') });
        }
        from = end;
    }
    out
}

/// The block's own HTML in `html` (the first block marker's span, its markers off), with each
/// marked piece of content directly in it cut out; and the pieces, their markers off.
fn cut(html: &str) -> Result<(String, Vec<String>), String> {
    let all = markers(html);
    let first = all.iter().position(|m| m.open && html[m.at.clone()].starts_with("<!--B")).ok_or("no block drawn")?;
    let mut depth = 0usize;
    let mut shell = String::new();
    let mut pieces = Vec::new();
    let mut piece_from = 0;
    let mut last = all[first].at.end;
    for m in &all[first + 1..] {
        if m.open {
            if depth == 0 {
                shell.push_str(&html[last..m.at.start]);
                shell.push_str(&crate::shell_table::slot(pieces.len()));
                piece_from = m.at.start;
            }
            depth += 1;
        } else {
            if depth == 0 {
                shell.push_str(&html[last..m.at.start]);
                return Ok((shell, pieces));
            }
            depth -= 1;
            if depth == 0 {
                pieces.push(strip(&html[piece_from..m.at.end]));
            }
        }
        last = m.at.end;
    }
    Err("a block marker left open".into())
}

/// `html` with every marker taken off.
pub(crate) fn strip(html: &str) -> String {
    let mut out = String::with_capacity(html.len());
    let mut last = 0;
    for m in markers(html) {
        out.push_str(&html[last..m.at.start]);
        last = m.at.end;
    }
    out.push_str(&html[last..]);
    out
}

/// `kind`'s shell template for `params`. Its slots are numbered in drawing order: the marked
/// pieces of content (a title, a text run, a list item, a child block), then a formula's TeX.
/// Its places: `{id}` (a heading always has one: the id the page gives it when none is
/// written), `{role}`, `{lang}`, `{start}`, `{target}`, `{alt}`, `{caption}` (an image title's
/// "Figure N. ").
///
/// Filling it: each place takes its value escaped as HTML attribute text (`&`, `<`, `>`, `"`),
/// `{role}` the block's roles joined by one space; the TeX slot takes the TeX escaped as HTML
/// text; every other slot takes its piece as the page draws it.
pub fn template(kind: &str, params: &ShellParams) -> Result<String, String> {
    if crate::shell_table::KINDS.contains(&kind) {
        return crate::shell_table::template(kind, params);
    }
    if crate::shell_doc::KINDS.contains(&kind) {
        return crate::shell_doc::template(kind, params);
    }
    let v = &STAND_IN;
    let (mut shell, pieces) = cut(&glyph_html(&source_of(kind, params, v)?)?)?;
    if shell.contains(v.tex) {
        shell = shell.replacen(v.tex, &crate::shell_table::slot(pieces.len()), 1);
    }
    if kind == "heading" && !params.id {
        shell = shell.replacen(&format!("id=\"{}\"", v.auto_id), "id=\"{id}\"", 1);
    }
    if kind == "image" && params.title {
        shell = shell.replacen(&format!(">{}<", v.caption), ">{caption}<", 1);
    }
    for (stand_in, name) in [(v.id, "{id}"), (v.role, "{role}"), (v.lang, "{lang}"), (v.start, "{start}"), (v.target, "{target}"), (v.alt, "{alt}")] {
        shell = shell.replace(stand_in, name);
    }
    Ok(shell)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: Values = Values {
        id: "real-id",
        role: "realrole",
        lang: "python",
        start: "4",
        tex: "x+y",
        target: "pics/real.png",
        alt: "Real alt",
        text: "Real words here",
        title: "Real title",
        auto_id: "_real_words_here",
        caption: "Figure 1. ",
    };

    /// Values holding what HTML escapes, two roles and an id of every character an id may hold.
    const ODD: Values = Values {
        id: "x.y-z_1",
        role: "r1.r2",
        lang: "c++",
        start: "12",
        tex: "a<b & c>d",
        target: "pics/a&b.png",
        alt: "a \"b\" & <c>",
        text: "Odd words",
        title: "T & <x> \"q\"",
        auto_id: "_odd_words",
        caption: "Figure 1. ",
    };

    fn escape(v: &str) -> String {
        v.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
    }

    /// The first block's own HTML in `html`, its markers off.
    fn block_of(html: &str) -> String {
        let all = markers(html);
        let first = all.iter().position(|m| m.open && html[m.at.clone()].starts_with("<!--B")).expect("a block");
        let mut depth = 0usize;
        for m in &all[first..] {
            if m.open {
                depth += 1;
            } else {
                depth -= 1;
                if depth == 0 {
                    return strip(&html[all[first].at.start..m.at.end]);
                }
            }
        }
        panic!("a block marker left open")
    }

    /// `template` filled as `template`'s rule says: each place with its value escaped, slot `k`
    /// with `pieces[k]`.
    fn fill(template: &str, pieces: &[String], kind: &str, p: &ShellParams, v: &Values) -> String {
        let id = if kind == "heading" && !p.id { v.auto_id } else { v.id };
        let roles = v.role.replace('.', " ");
        let mut out = template.to_string();
        for (name, value) in [("{id}", id), ("{role}", roles.as_str()), ("{lang}", v.lang), ("{start}", v.start), ("{target}", v.target), ("{alt}", v.alt), ("{caption}", v.caption)] {
            out = out.replace(name, &escape(value));
        }
        for (k, piece) in pieces.iter().enumerate() {
            out = out.replacen(&crate::shell_table::slot(k), piece, 1);
        }
        out
    }

    // Every kind, with every value it varies by on and off, written with values and text other
    // than its template's: the template filled is byte for byte what the converter draws.
    #[test]
    fn every_template_filled_is_what_the_converter_draws() {
        let mut cases = 0;
        let mut wrong = Vec::new();
        for kind in KINDS {
            let levels: Vec<Option<u8>> = match *kind {
                "heading" => (2..=6).map(Some).collect(),
                "olist" => std::iter::once(None).chain((1..=5).map(Some)).collect(),
                _ => vec![None],
            };
            let types: Vec<Option<String>> = if *kind == "admonition" { ["note", "tip", "important", "warning", "caution"].map(|t| Some(t.to_string())).to_vec() } else { vec![None] };
            for (values, v) in [("real", &REAL), ("odd", &ODD)] {
                for level in &levels {
                    for admonition in &types {
                        for flags in 0..32u8 {
                            let p = ShellParams { id: flags & 1 != 0, role: flags & 2 != 0, title: flags & 4 != 0, lang: flags & 8 != 0, start: flags & 16 != 0, level: *level, admonition: admonition.clone(), ..Default::default() };
                            let html = glyph_html(&source_of(kind, &p, v).unwrap()).unwrap();
                            let (_, mut pieces) = cut(&html).unwrap();
                            if *kind == "stem" {
                                pieces.push(escape(v.tex));
                            }
                            let got = fill(&template(kind, &p).unwrap(), &pieces, kind, &p, v);
                            let drawn = block_of(&html);
                            if got != drawn {
                                wrong.push(format!("{kind} {values} {p:?}\n  filled: {got:?}\n  drawn:  {drawn:?}"));
                            }
                            cases += 1;
                        }
                    }
                }
            }
        }
        assert!(cases >= 1300, "fixture control: {cases} cases");
        assert!(wrong.is_empty(), "{} of {cases} differ:\n{}", wrong.len(), wrong.join("\n"));
    }

    #[test]
    fn an_unknown_kind_or_value_is_refused() {
        assert!(template("sidebar", &ShellParams::default()).is_err());
        assert!(template("heading", &ShellParams { level: Some(1), ..Default::default() }).is_err());
        assert!(template("olist", &ShellParams { level: Some(6), ..Default::default() }).is_err());
        assert!(template("admonition", &ShellParams::default()).is_err());
        assert!(template("admonition", &ShellParams { admonition: Some("danger".into()), ..Default::default() }).is_err());
    }
}
