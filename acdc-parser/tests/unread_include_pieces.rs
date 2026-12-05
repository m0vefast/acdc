//! Where each piece of an unread include's line stands (Glyph DECISIONS 478). acdc draws
//! Asciidoctor's line, `Unresolved directive in <document> - <directive>`, in the directive's
//! place; a paragraph keeps it whole, a delimited table's separators cut it into cells. Each text
//! acdc drew there is located where its own characters are written: the directive's bytes as
//! written where they stand, the words before them as nothing at the directive's start. A line
//! that draws the directive otherwise than written (a substituted target) stands whole for it.

use acdc_parser::{
    IncludeLoader, IncludeSource, IncludeSourceError, IncludeSourceErrorKind, IncludeSourceTarget, Options, SafeMode,
    ast::{InlineKind, LocationRef},
    parse, parse_file_text,
};

type Error = Box<dyn std::error::Error>;

fn nothing(target: &IncludeSourceTarget) -> Result<IncludeSource, IncludeSourceError> {
    Err(IncludeSourceError::new(IncludeSourceErrorKind::NotFound, format!("{target:?}")))
}

const NAMES: &[Option<&str>] = &[None, Some("notes/notes, draft.adoc"), Some("notes/a:b.adoc"), Some("notes/中文笔记.adoc"), Some("notes/🚀 rocket.adoc"), Some("notes/cafe\u{301}.adoc")];

const CONTEXTS: &[&str] = &[
    "include::missing.adoc[]\n",
    "include::missing.adoc[lines=1..3]\n",
    ":dir: there\n\ninclude::{dir}/missing.adoc[]\n",
    "include::missing.adoc[]\r\n",
    "include::ünïcode.adoc[]\n",
    "before\ninclude::mid.inc[]\nafter\n",
    "* item\ninclude::li.inc[]\n",
    "|===\n|a\ninclude::psv.inc[]\n|===\n",
    "|===\na|\ninclude::adoc.inc[]\n|===\n",
    "[cols=\"1\"]\n,===\ninclude::whole.inc[]\n,===\n",
    "[cols=\"1\"]\n,===\ninclude::cut.inc[a,b]\n,===\n",
    "[cols=\"2\"]\n,===\nx\ninclude::two.inc[a,b]\n,===\n",
    "[cols=\"1\"]\n,===\ninclude::my über.inc[a,b]\n,===\n",
    "[cols=\"1l\"]\n:===\ninclude::cut.inc[]\n:===\n",
    "[cols=\"1\"]\n:===\ninclude::cut.inc[tag=a:b]\n:===\n",
    "[cols=\"1\"]\n:===\ninclude::über.inc[tag=a:b]\n:===\n",
];

/// The bytes a location covers, end exclusive; empty for a location of nothing.
fn covered(source: &str, location: LocationRef<'_>) -> Option<std::ops::Range<usize>> {
    if location.absolute_end() < location.absolute_start() || (location.end().line(), location.end().column()) < (location.start().line(), location.start().column()) {
        return Some(location.absolute_start()..location.absolute_start());
    }
    let last = source.get(location.absolute_end()..)?.chars().next()?.len_utf8();
    Some(location.absolute_start()..location.absolute_end() + last)
}

#[test]
fn each_piece_of_an_unread_include_line_stands_where_its_characters_are_written() -> Result<(), Error> {
    let options = Options::builder()
        .with_safe_mode(SafeMode::Unsafe)
        .with_base_dir(std::env::temp_dir())
        .with_include_loader(IncludeLoader::custom(nothing))
        .build()?;
    let mut wrong = Vec::new();
    let mut count = 0;
    for name in NAMES {
        for source in CONTEXTS {
            count += 1;
            let label = format!("{source:?} in {}", name.unwrap_or("<stdin>"));
            let parsed = match name {
                Some(file) => parse_file_text(source, file, &options)?,
                None => parse(source, &options)?,
            };
            let [directive] = parsed.include_directives() else {
                wrong.push(format!("{label}: not one include directive"));
                continue;
            };
            let unread = directive.unread.as_ref().ok_or("the include was read")?;
            let from = source.find("include::").ok_or("no directive")?;
            let to = from + source[from..].find(['\r', '\n']).ok_or("no line end")?;
            let written = &source[from..to];
            let words = unread.drawn.strip_suffix(written);
            let mut drawn = String::new();
            let mut reached = from;
            for field in parsed.document().content_occurrences() {
                for node in field.content().inlines() {
                    let text = match node.kind() {
                        InlineKind::Plain(text) => text.text(),
                        InlineKind::Raw(raw) => raw.text(),
                        InlineKind::Verbatim(verbatim) => verbatim.text(),
                        _ => continue,
                    };
                    let location = node.location();
                    let range = covered(source, location).ok_or("a location past the source")?;
                    if !(range.start >= from && range.start < to || range.is_empty() && range.start == from) {
                        continue;
                    }
                    drawn.push_str(text);
                    match words {
                        None if range != (from..to) => wrong.push(format!("{label}: {text:?} at {range:?}, not the whole line {from}..{to}")),
                        None => {}
                        Some(_) => {
                            let held = &source[range.clone()];
                            if !text.ends_with(held) {
                                wrong.push(format!("{label}: {text:?} at {range:?} does not end with what is written there, {held:?}"));
                            }
                            if !range.is_empty() && (range.start < reached || range.end > to) {
                                wrong.push(format!("{label}: {text:?} at {range:?}, not after {reached} within the line"));
                            }
                            if range.is_empty() && !text.is_empty() && range.start != from {
                                wrong.push(format!("{label}: {text:?}, all words, at {range:?}, not at the directive's start {from}"));
                            }
                            reached = reached.max(range.end);
                        }
                    }
                }
            }
            if drawn.is_empty() {
                wrong.push(format!("{label}: no text drawn on the directive's line"));
            }
        }
    }
    println!("{count} cases");
    assert!(wrong.is_empty(), "{} wrong:\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}
