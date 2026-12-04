//! Where the text drawn for an include not read is written (DECISIONS 436 / candidate 10).
//! The drawn line is `Unresolved directive in <stdin> - ` followed by the directive as written:
//! a piece of it that lands on its own (a DSV or CSV separator inside the directive cuts it)
//! is at the bytes it shows; the prefix is at the directive's start. Every place an include
//! line can stand × every piece it is cut into.
#![cfg(feature = "asg")]

use acdc_parser::{Options, SafeMode, SourcePositions, parse, parse_file_text};
use serde_json::Value;

type Error = Box<dyn std::error::Error + Send + Sync>;

/// Every text node of the document as the editor reads it (the serialized document, its
/// `[start, end]` location a span of the source, as acdc-glyph-wasm's `annotate_offsets`):
/// its value and the UTF-16 range it covers, end exclusive. `file`: the document's path,
/// which names it in the drawn line; `None` reads it as `<stdin>`.
fn texts(source: &str, file: Option<&str>) -> Result<Vec<(String, usize, usize)>, Error> {
    let options = Options::builder()
        .with_safe_mode(SafeMode::Unsafe)
        .build()?;
    let parsed = match file {
        Some(path) => parse_file_text(source, path, &options)?,
        None => parse(source, &options)?,
    };
    let value = serde_json::to_value(parsed.document())?;
    let positions = SourcePositions::new(source);
    let mut out = Vec::new();
    let mut walk_stack = vec![&value];
    while let Some(v) = walk_stack.pop() {
        match v {
            Value::Object(m) => {
                if m.get("name").and_then(Value::as_str) == Some("text") {
                    let at = |i: usize| {
                        let p = m.get("location")?.get(i)?;
                        Some((
                            usize::try_from(p.get("line")?.as_u64()?).ok()?,
                            usize::try_from(p.get("col")?.as_u64()?).ok()?,
                        ))
                    };
                    if let (Some(text), Some(span)) = (
                        m.get("value").and_then(Value::as_str),
                        at(0)
                            .zip(at(1))
                            .and_then(|(s, e)| positions.utf16_span(s, e)),
                    ) {
                        out.push((text.to_string(), span.start, span.end));
                    }
                }
                walk_stack.extend(m.values());
            }
            Value::Array(a) => walk_stack.extend(a.iter()),
            _ => {}
        }
    }
    Ok(out)
}

/// Whether the document says a table's cells are not each written in it (the grid refuses
/// such a table).
fn refused(source: &str, file: Option<&str>) -> Result<bool, Error> {
    let options = Options::builder()
        .with_safe_mode(SafeMode::Unsafe)
        .build()?;
    let parsed = match file {
        Some(path) => parse_file_text(source, path, &options)?,
        None => parse(source, &options)?,
    };
    Ok(parsed
        .warnings()
        .iter()
        .any(|w| format!("{:?}", w.kind).starts_with("TableCellsFromInclude")))
}

const PREFIX: &str = "Unresolved directive in <stdin> - ";

/// The UTF-16 offset of byte `at` in `source`, the unit `texts` reads positions in.
fn utf16(source: &str, at: usize) -> usize {
    source[..at].encode_utf16().count()
}

/// The span (first, last), in UTF-16 units, of `needle` in `source` at or after `from`.
fn span(source: &str, from: usize, needle: &str) -> (usize, usize) {
    let at = source[from..]
        .find(needle)
        .map(|i| i + from)
        .unwrap_or_else(|| panic!("{needle:?} not in {source:?}"));
    (utf16(source, at), utf16(source, at + needle.len()) - 1)
}

struct Case {
    name: &'static str,
    source: &'static str,
    /// Each text the include line is drawn as: its value and the source bytes it stands at
    /// (searched from the directive's start); `None`: the directive's whole line.
    pieces: &'static [(&'static str, Option<&'static str>)],
}

const CASES: &[Case] = &[
    Case {
        name: "DSV cell, cut at the directive's `::`",
        source: "[cols=\"1l\"]\n:===\ninclude::cut.inc[]\n:===\n",
        pieces: &[
            ("Unresolved directive in <stdin> - include", Some("include")),
            ("cut.inc[]", Some("cut.inc[]")),
        ],
    },
    Case {
        name: "DSV cell, cut at a colon inside the attribute list",
        source: "[cols=\"1\"]\n:===\ninclude::cut.inc[tag=a:b]\n:===\n",
        pieces: &[
            ("Unresolved directive in <stdin> - include", Some("include")),
            ("cut.inc[tag=a", Some("cut.inc[tag=a")),
            ("b]", Some("b]")),
        ],
    },
    Case {
        name: "DSV cell, non-ASCII target, cut inside the attribute list",
        source: "[cols=\"1\"]\n:===\ninclude::über.inc[tag=a:b]\n:===\n",
        pieces: &[
            ("Unresolved directive in <stdin> - include", Some("include")),
            ("über.inc[tag=a", Some("über.inc[tag=a")),
            ("b]", Some("b]")),
        ],
    },
    Case {
        name: "CSV cell, cut at a comma inside the attribute list",
        source: "[cols=\"1\"]\n,===\ninclude::cut.inc[a,b]\n,===\n",
        pieces: &[
            (
                "Unresolved directive in <stdin> - include::cut.inc[a",
                Some("include::cut.inc[a"),
            ),
            ("b]", Some("b]")),
        ],
    },
    Case {
        name: "CSV cell, whole",
        source: "[cols=\"1\"]\n,===\ninclude::whole.inc[]\n,===\n",
        pieces: &[(
            "Unresolved directive in <stdin> - include::whole.inc[]",
            None,
        )],
    },
    Case {
        name: "paragraph of its own",
        source: "include::para.inc[]\n",
        pieces: &[(
            "Unresolved directive in <stdin> - include::para.inc[]",
            None,
        )],
    },
    Case {
        name: "a paragraph's middle line",
        source: "before\ninclude::mid.inc[]\nafter\n",
        pieces: &[
            ("Unresolved directive in <stdin> - include::mid.inc[]", None),
            ("before\n", Some("before\n")),
            ("after", Some("after")),
        ],
    },
    Case {
        name: "a list item's continuation line",
        source: "* item\ninclude::li.inc[]\n",
        pieces: &[
            ("Unresolved directive in <stdin> - include::li.inc[]", None),
            ("item\n", Some("item\n")),
        ],
    },
    Case {
        name: "PSV cell, after the cell's own text",
        source: "|===\n|a\ninclude::psv.inc[]\n|===\n",
        pieces: &[
            ("Unresolved directive in <stdin> - include::psv.inc[]", None),
            ("a\n", Some("a\n")),
        ],
    },
];

#[test]
fn every_piece_of_an_unread_include_line_stands_at_the_bytes_it_shows() -> Result<(), Error> {
    let mut wrong = Vec::new();
    for case in CASES {
        let at = case.source.find("include::").ok_or("no directive")?;
        let directive = utf16(case.source, at);
        let line_end = utf16(
            case.source,
            case.source[at..]
                .find('\n')
                .map_or(case.source.len(), |i| i + at),
        ) - 1;
        let got: Vec<_> = texts(case.source, None)?
            .into_iter()
            .map(|(t, s, e)| (t, s, e.saturating_sub(1)))
            .collect();
        for &(value, at) in case.pieces {
            let want = at.map_or((directive, line_end), |a| span(case.source, 0, a));
            let want = if value.starts_with(PREFIX) {
                (directive, want.1)
            } else {
                want
            };
            match got.iter().find(|(t, _, _)| t == value) {
                Some(&(_, s, e)) if (s, e) == want => {}
                Some(&(_, s, e)) => wrong.push(format!(
                    "{}: {value:?} at {s}..{e}, want {}..{}",
                    case.name, want.0, want.1
                )),
                None => wrong.push(format!("{}: no text {value:?} among {got:?}", case.name)),
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    Ok(())
}

/// The drawn line's lead names the document: a name holding a CSV or DSV separator is cut
/// inside the lead, a name in another script makes the lead's columns differ from its bytes.
const FILES: &[Option<&str>] = &[
    None,
    Some("notes, draft.adoc"),
    Some("a:b.adoc"),
    Some("中文笔记.adoc"),
];

/// Every document name × every place: each text inside the directive line is a piece of the
/// lead, then the directive's own characters it shows. The lead pieces, in order, are the
/// lead's text from its start to its end (a separator drops itself and the blanks around
/// it); a piece holding lead stands at the directive's start, one wholly in the lead covers
/// nothing there.
#[test]
fn every_document_name_leaves_the_lead_at_the_directive_start() -> Result<(), Error> {
    let mut wrong = Vec::new();
    for file in FILES {
        let lead = format!("Unresolved directive in {} - ", file.unwrap_or("<stdin>"));
        for case in CASES {
            let name = format!("{} in {}", case.name, file.unwrap_or("<stdin>"));
            let at = case.source.find("include::").ok_or("no directive")?;
            let directive = utf16(case.source, at);
            let line_end = utf16(
                case.source,
                case.source[at..]
                    .find('\n')
                    .map_or(case.source.len(), |i| i + at),
            );
            let units: Vec<u16> = case.source.encode_utf16().collect();
            let mut inside: Vec<_> = texts(case.source, *file)?
                .into_iter()
                .filter(|(value, s, e)| !value.is_empty() && *s >= directive && *e <= line_end)
                .collect();
            inside.sort_by_key(|&(_, s, e)| (s, e));
            let mut leads = Vec::new();
            for (value, s, e) in &inside {
                let own = String::from_utf16_lossy(&units[*s..*e]);
                let Some(piece) = value.strip_suffix(own.as_str()) else {
                    wrong.push(format!("{name}: {value:?} at {s}..{e} reads {own:?}"));
                    continue;
                };
                if !piece.is_empty() {
                    if *s != directive {
                        wrong.push(format!(
                            "{name}: lead {piece:?} at {s}, not the directive's start {directive}"
                        ));
                    }
                    leads.push(piece.to_string());
                }
            }
            let mut from = 0;
            for (i, piece) in leads.iter().enumerate() {
                match lead[from..].find(piece.as_str()) {
                    Some(found) if i > 0 || found == 0 => from += found + piece.len(),
                    _ => wrong.push(format!(
                        "{name}: lead piece {piece:?} is not the lead's text after {from}"
                    )),
                }
            }
            // A table row cut from the drawn line has no edit of its own: the table says so.
            let cut = case.source.contains("===\n") && inside.len() > 1;
            if refused(case.source, *file)? != cut {
                wrong.push(format!(
                    "{name}: the table refused = {}, its line cut into {} pieces",
                    !cut,
                    inside.len()
                ));
            }
            if from != lead.len() {
                wrong.push(format!(
                    "{name}: lead pieces {leads:?} do not end the lead {lead:?}"
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong:\n{}",
        wrong.len(),
        wrong.join("\n")
    );
    Ok(())
}
