//! What an include brings in stands in its own file: every word the page draws is read back,
//! letter for letter, at the place the page names for it.

use acdc_parser::{IncludeLoader, IncludeSource, IncludeSourceError, IncludeSourceErrorKind, IncludeSourceProvider, IncludeSourceTarget, Options, SafeMode};
use serde_json::Value;

use crate::compose::{ComposeInput, Composed, Syntax, Unit, compose};

struct OneFile(String);

impl IncludeSourceProvider for OneFile {
    fn open(&self, target: &IncludeSourceTarget) -> Result<IncludeSource, IncludeSourceError> {
        if format!("{target:?}").contains("gone") {
            return Err(IncludeSourceError::new(IncludeSourceErrorKind::NotFound, "gone"));
        }
        Ok(IncludeSource::from_string(self.0.clone()))
    }
}

fn composed(source: &str, part: &str) -> Result<Composed, String> {
    let options = Options::builder().with_safe_mode(SafeMode::Unsafe).with_include_loader(IncludeLoader::custom(OneFile(part.to_string())));
    let input = ComposeInput { syntax: Syntax::AsciiDoc, source, file: Some("/doc/main.adoc"), files: None, doc_key: "", base_tick: None, tick: 0 };
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| compose(&input, options)))
        .unwrap_or_else(|panic| Err(format!("panicked: {}", panic.downcast_ref::<String>().map_or("", String::as_str))))
}

/// (name, the page: `@` the directive's line and `OWN` its own words)
const PLACES: [(&str, &str); 7] = [
    ("paragraph", "OWN above.\n@\n"),
    ("paragraph, words after", "OWN above.\n@\nOWN below.\n"),
    ("paragraph, a file not found before", "OWN above.\ninclude::gone.adoc[]\n@\n"),
    ("table cell", "|===\n|OWN cell\n@\n|===\n"),
    ("table cell of blocks", "[cols=\"a\"]\n|===\n|OWN cell\n@\n|===\n"),
    ("list item", "* OWN item\n@\n"),
    ("quote", "____\nOWN above.\n@\n____\n"),
];
const TEXTS: [(&str, &str); 6] = [
    ("English", "Some words of the part.\n"),
    ("Chinese", "这是引进来的一段文字。\n"),
    ("emoji", "🚀🚀 up 🚀 and on 🚀.\n"),
    ("CRLF", "这是一行。\r\n还有 one 行。\r\n"),
    ("no line feed at the end", "最后没有换行"),
    ("blanks at line ends", "行尾有空格。  \n🚀 next.\t\n"),
];
const OWN: [&str; 3] = ["Own", "自己的字", "é🚀"];

fn joined(words: &str) -> String {
    words.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The words of `html`: no tag, no marker, blanks run together.
fn words(html: &str) -> String {
    let mut out = String::new();
    let mut rest = html;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let marker = rest[open..].starts_with("<!--");
        if !marker {
            out.push(' ');
        }
        let close = if marker { "-->" } else { ">" };
        rest = rest[open..].find(close).map_or("", |at| &rest[open + at + close.len()..]);
    }
    out.push_str(rest);
    joined(&out)
}

/// The byte of a 1-based line and column, counted from the text itself.
fn byte_of(text: &str, line: u64, col: u64) -> Option<usize> {
    let (line, col) = (usize::try_from(line).ok()?.checked_sub(1)?, usize::try_from(col).ok()?.checked_sub(1)?);
    let start = if line == 0 { 0 } else { text.match_indices('\n').nth(line - 1)?.0 + 1 };
    let content = text[start..].split('\n').next()?;
    // The parser reads a line without the blanks at its end: a column past it is its break.
    let read = content.trim_end().chars().count();
    Some(start + if col >= read { content.len() } else { content.char_indices().nth(col)?.0 })
}

/// Every text node of `tree`.
fn texts<'t>(tree: &'t Value, out: &mut Vec<&'t Value>) {
    match tree {
        Value::Array(items) => items.iter().for_each(|item| texts(item, out)),
        Value::Object(map) => {
            if map.get("value").is_some_and(Value::is_string) && map.contains_key("location") {
                out.push(tree);
            }
            map.values().for_each(|value| texts(value, out));
        }
        _ => {}
    }
}

/// What is wrong with a text's two places: each is its first and its last letter in the file it
/// names, an included one names the directive's line, and one of the page its UTF-16 offset.
fn misplaced(node: &Value, page: &str, part: &str, directive: u64) -> Option<String> {
    let value = node.get("value")?.as_str()?;
    for (which, letter) in [(0, value.chars().next()?), (1, value.chars().next_back()?)] {
        let at = &node["location"][which];
        let (line, col) = (at["line"].as_u64()?, at["col"].as_u64()?);
        let included = at.get("file").is_some();
        let text = if included { part } else { page };
        let byte = byte_of(text, line, col);
        let place = if included {
            at["includeLine"].as_u64() == Some(directive) && at.get("offset").is_none()
        } else {
            at["offset"].as_u64() == byte.and_then(|byte| u64::try_from(text[..byte].encode_utf16().count()).ok())
        };
        // acdc's own words for a file not found stand on the directive; the break of a last line
        // without a line feed is the end of its file.
        let letter = if value.starts_with("Unresolved") { if which == 0 { 'i' } else { ']' } } else { letter };
        let stands = |byte: usize| text[byte..].starts_with(letter) || letter == '\n' && byte == text.len();
        if !byte.is_some_and(stands) || !place {
            return Some(format!("{letter:?} of {value:?} at {at}, where {:?} stands", byte.map(|byte| &text[byte..])));
        }
    }
    None
}

/// What is wrong with the numbers of the page's own markers: each is a letter of the page, and a
/// run of text starts at the first word it draws.
fn astray(html: &str, page: &str) -> Option<String> {
    let units: Vec<u16> = page.encode_utf16().collect();
    let mut rest = html;
    while let Some(open) = rest.find("<!--") {
        let from = open + 4;
        let end = from + rest[from..].find("-->")?;
        let (marker, after) = (&rest[from..end], &rest[end + 3..]);
        rest = after;
        if marker.contains(" @") {
            continue;
        }
        let numbers: Vec<usize> = marker.split(' ').filter_map(|word| word.parse().ok()).collect();
        if let Some(at) = numbers.iter().find(|&&at| units.get(at).is_none_or(|unit| (0xDC00..0xE000).contains(unit))) {
            return Some(format!("marker {marker:?} names {at} of {}", units.len()));
        }
        if marker.starts_with("T ") && numbers.first().and_then(|&at| units.get(at)) != words(after).encode_utf16().next().as_ref() {
            return Some(format!("marker {marker:?} does not stand at {:?}", words(after)));
        }
    }
    None
}

#[test]
fn every_word_beside_an_include_stands_where_the_page_says() -> Result<(), String> {
    let (mut cells, mut nodes) = (0, 0);
    let mut wrong = std::collections::BTreeMap::<String, (usize, String)>::new();
    for (place, shape) in PLACES {
        for (kind, text) in TEXTS {
            for (own, end) in OWN.iter().flat_map(|own| ["", "\nLast 段落 🚀 here.\n"].map(|end| (own, end))) {
                // What stands further down the file has larger numbers: past the page's end, and
                // inside its letters.
                for down in 0..12 {
                    cells += 1;
                    let part = format!("{}{text}", "// 注\n".repeat(down));
                    let include = format!("include::part.adoc[lines={}..99]", down + 1);
                    let page = format!("{}{end}", shape.replace("OWN", own).replace('@', &include));
                    let directive = page.lines().position(|line| line == include).ok_or("no directive")? + 1;
                    let directive = u64::try_from(directive).map_err(|e| e.to_string())?;
                    let mut say = |what: &str, why: String| wrong.entry(format!("{place} / {kind}: {what}")).or_insert_with(|| (0, format!("{page:?} <- {part:?}: {why}"))).0 += 1;
                    let drawn = match composed(&page, &part) {
                        Ok(drawn) => drawn,
                        Err(why) => {
                            say("not drawn", why);
                            continue;
                        }
                    };
                    let mut html = String::new();
                    for unit in &drawn.units {
                        let Unit::Changed { tree, html: drawn, .. } = unit else { return Err("a kept unit in a first frame".into()) };
                        html.push_str(drawn);
                        let mut held = Vec::new();
                        texts(tree, &mut held);
                        nodes += held.len();
                        if let Some(why) = held.iter().find_map(|node| misplaced(node, &page, &part, directive)) {
                            say("a place", why);
                        }
                    }
                    if let Some(why) = astray(&html, &page) {
                        say("a marker", why);
                    }
                    let written = page.replace(&include, text);
                    let written: Vec<&str> = written.lines().filter(|line| !["|===", "____", "[cols=\"a\"]"].contains(line)).map(|line| line.trim_start_matches(['|', '*'])).collect();
                    // A file not found is drawn as acdc's own words.
                    if !place.contains("not found") && words(&html) != joined(&written.join(" ")) {
                        say("the words", format!("drew {:?}, wrote {written:?}", words(&html)));
                    }
                }
            }
        }
    }
    assert!(nodes >= cells, "of {cells} cells only {nodes} texts were read");
    let total: usize = wrong.values().map(|(n, _)| n).sum();
    assert!(wrong.is_empty(), "{total} faults in {cells} cells, {nodes} texts:\n{}", wrong.iter().map(|(what, (n, first))| format!("{n} x {what}\n  {first}")).collect::<Vec<_>>().join("\n"));
    Ok(())
}
