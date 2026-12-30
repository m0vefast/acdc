//! What an include brings in ends where its text does: however many blank lines its file ends with,
//! the document is read, what stands after the directive is the document's own, and a key typed
//! there is no change of what was included.

use std::collections::HashMap;

use acdc_parser::{IncludeLoader, IncludeSource, IncludeSourceError, IncludeSourceErrorKind, IncludeSourceTarget, Options, SafeMode, ast::InlineKind, parse};

type Error = Box<dyn std::error::Error>;

/// How a file may end.
const ENDS: &[&str] = &["", "\n", "\n\n", "\n\n\n", "\n\n\n\n", " \n \n", "\r\n\r\n\r\n"];

/// What the included file holds, `$` where its end goes.
const FILES: &[&str] = &["$", "held words$", "== Held\n\nheld words$", "held words\n\ninclude::inner.adoc[]$", "held words\n\ninclude::inner.adoc[]\n\ninclude::inner.adoc[]$"];

const INNER: &[&str] = &["", "\n", "\n\n\n", "inner words\n\n\n"];

/// The document around the directive.
const AROUND: &[(&str, &str)] = &[("", ""), ("= Book\n\n", "\n"), ("before\n\n", "\nafter it\n"), ("before\n\n", "\n第二 words\n"), ("before\n\n", "\n\n第二 words\n"), ("----\n", "\n----\n"), ("----\n", "\n第二 words\n----\n"), ("* item\n+\n", "\n* 第二\n")];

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
            let Some(first) = text.split_whitespace().next().filter(|first| *first != ":leveloffset:") else { continue };
            let start = node.location().start();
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
                    let files = HashMap::from([("held.adoc", held.clone()), ("held.py", held.clone()), ("inner.adoc", (*inner).to_owned())]);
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
