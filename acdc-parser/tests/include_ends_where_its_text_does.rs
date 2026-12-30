//! What an include brings in ends where its text does: however many blank lines its file ends with,
//! the document is read, what stands after the directive is the document's own, and a key typed
//! there is no change of what was included.

use std::collections::HashMap;

use acdc_parser::{IncludeLoader, IncludeSource, IncludeSourceError, IncludeSourceErrorKind, IncludeSourceTarget, Options, SafeMode, ast::{InlineKind, LocationRef, StructuralRef}, parse};

type Error = Box<dyn std::error::Error>;

/// How a file may end.
const ENDS: &[&str] = &["", "\n", "\n\n", "\n\n\n", "\n\n\n\n", " \n \n", "\r\n\r\n\r\n"];

/// What the included file holds, `$` where its end goes.
const FILES: &[&str] = &["$", "held words$", "== Held\n\nheld words$", "held words\n\ninclude::inner.adoc[]$", "held words\n\ninclude::inner.adoc[]\n\ninclude::inner.adoc[]$"];

const INNER: &[&str] = &["", "\n", "\n\n\n", "inner words\n\n\n"];

/// The document around the directive.
const AROUND: &[(&str, &str)] = &[("", ""), ("= Book\n\n", "\n"), ("before\n\n", "\nafter it\n"), ("before\n\n", "\n第二 words\n"), ("before\n\n", "\n\n第二 words\n"), ("= Book\n\ninclude::first.adoc[]\n", "\n"), ("= Book\n\ninclude::first.adoc[leveloffset=+1]\n", "\ninclude::first.adoc[]\n"), ("----\n", "\n----\n"),("----\n", "\n第二 words\n----\n"), ("* item\n+\n", "\n* 第二\n")];

const DIRECTIVES: &[&str] = &["held.adoc[]", "held.py[]", "held.adoc[lines=1..9]", "held.py[lines=1..9]", "held.adoc[leveloffset=+1]", "held.py[indent=0]"];

fn options(files: HashMap<&'static str, String>) -> Result<Options<'static>, Error> {
    let load = move |target: &IncludeSourceTarget| {
        let name = match target {
            IncludeSourceTarget::File(path) => path.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
            _ => "",
        };
        files.get(name).map(|text| IncludeSource::from_string(text.clone())).ok_or_else(|| IncludeSourceError::new(IncludeSourceErrorKind::NotFound, name.to_owned()))
    };
    Ok(Options::builder().with_safe_mode(SafeMode::Unsafe).with_base_dir(std::env::temp_dir()).with_include_loader(IncludeLoader::custom(load)).build()?)
}

/// Each text drawn that does not begin with what is written at its place, in the file it names. The
/// lines a `leveloffset` puts around a file, as Asciidoctor does, are written in none.
fn misplaced(parsed: &acdc_parser::ParseResult, main: &str, files: &HashMap<&'static str, String>) -> Vec<String> {
    let mut wrong = Vec::new();
    for field in parsed.document().content_occurrences() {
        for node in field.content().inlines() {
            let text = match node.kind() {
                InlineKind::Plain(text) => text.text(),
                InlineKind::Raw(raw) => raw.text(),
                InlineKind::Verbatim(verbatim) => verbatim.text(),
                _ => continue,
            };
            let Some(first) = text.split_whitespace().next() else { continue };
            let start = node.location().start();
            if first.starts_with(":leveloffset") || start.line() == 0 {
                if !first.starts_with(":leveloffset") || start.line() != 0 {
                    wrong.push(format!("{text:?} at {}:{}", start.line(), start.column()));
                }
                continue;
            }
            let file = start.include_chain().and_then(Iterator::last).map_or("the document", |target| target);
            let written = files.get(file).map_or(main, String::as_str);
            let line = written.lines().nth(start.line() as usize - 1).unwrap_or_default();
            let there: String = line.chars().skip(start.column() as usize - 1).collect();
            if !(there.starts_with(first) || text.starts_with(char::is_whitespace)) {
                wrong.push(format!("{text:?} at {}:{} of {file}, where {there:?} is written", start.line(), start.column()));
            }
        }
    }
    wrong
}

/// Each block, part of one and piece of text that starts or ends on a line its file has not. A
/// `leveloffset` line drawn as text is on none.
fn off_the_page(parsed: &acdc_parser::ParseResult, main: &str, files: &HashMap<&'static str, String>) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut check = |what: &str, location: LocationRef<'_>| {
        for (edge, at) in [("starts", location.start()), ("ends", location.end())] {
            let file = at.include_chain().and_then(Iterator::last);
            let lines = file.map_or(Some(main), |file| files.get(file).map(String::as_str)).map_or(0, |text| text.split('\n').count());
            if at.line() == 0 || at.line() as usize > lines {
                wrong.push(format!("{what} {edge} on line {} of {}, which has {lines}", at.line(), file.unwrap_or("the document")));
            }
        }
    };
    for node in parsed.document().descendants() {
        match node {
            StructuralRef::Block(block) => check("a block", block.location()),
            StructuralRef::ListItem(item) => check("a list item", item.location()),
            StructuralRef::TableCell(cell) => check("a cell", cell.location()),
            _ => {}
        }
    }
    let mut control = Vec::new();
    for field in parsed.document().content_occurrences() {
        for node in field.content().inlines() {
            let text = match node.kind() {
                InlineKind::Plain(text) => text.text(),
                InlineKind::Raw(raw) => raw.text(),
                InlineKind::Verbatim(verbatim) => verbatim.text(),
                _ => "",
            };
            let mut lines = text.lines().filter(|line| !line.trim().is_empty()).peekable();
            if lines.peek().is_some() && lines.all(|line| line.starts_with(":leveloffset")) {
                let at = [node.location().start(), node.location().end()].map(|at| (at.line(), at.column()));
                // Blank lines between two of them are the file's.
                if at != [(0, 0); 2] && text.lines().nth(1).is_some() {
                    check("a text", node.location());
                } else if at != [(0, 0); 2] {
                    control.push(format!("{text:?} at {at:?}, written nowhere"));
                }
            } else {
                check("a text", node.location());
            }
        }
    }
    wrong.extend(control);
    wrong
}

#[test]
fn what_is_included_ends_where_its_text_does() -> Result<(), Error> {
    let mut wrong: HashMap<String, (usize, String)> = HashMap::new();
    let mut rows = 0;
    for directive in DIRECTIVES {
        for (before, after) in AROUND {
            for file in FILES {
                let inners = if file.contains("inner") { INNER } else { &INNER[..1] };
                for (inner, end) in inners.iter().flat_map(|inner| ENDS.iter().map(move |end| (inner, end))) {
                    rows += 1;
                    let held = file.replace('$', end);
                    let main = format!("{before}include::{directive}{after}");
                    let files = HashMap::from([("first.adoc", "== One\n\ntext\n".to_owned()), ("held.adoc", held.clone()),("held.py", held.clone()), ("inner.adoc", (*inner).to_owned())]);
                    let read = |main: &str| options(files.clone()).and_then(|options| Ok(parse(main, &options)?));
                    let mut fails = |what: &str, said: String| {
                        let (count, _) = wrong.entry(what.to_owned()).or_insert_with(|| (0, format!("{main:?}\n    held {held:?}, inner {inner:?}\n    {said}")));
                        *count += 1;
                    };
                    let parsed = match read(&main) {
                        Ok(parsed) => parsed,
                        Err(error) => {
                            fails("the document is refused", error.to_string());
                            continue;
                        }
                    };
                    for said in misplaced(&parsed, &main, &files) {
                        fails("a text is not where it is written", said);
                    }
                    for said in off_the_page(&parsed, &main, &files) {
                        fails("a block stands on no line", said);
                    }
                    for (own, typed) in [("第二", "x第二"), ("after", "xafter"), ("before", "xbefore")] {
                        if main.contains(own) && read(&main.replace(own, typed))?.included_content() != parsed.included_content() {
                            fails("a key in the document changes what was included", format!("{own:?} to {typed:?}"));
                        }
                    }
                }
            }
        }
    }
    println!("{rows} rows");
    let mut wrong: Vec<String> = wrong.into_iter().map(|(what, (count, first))| format!("{count} of {rows}: {what}, first\n    {first}")).collect();
    wrong.sort();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    Ok(())
}
