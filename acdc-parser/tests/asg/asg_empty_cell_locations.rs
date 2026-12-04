//! An empty table cell covers nothing: the cell, and the empty text it holds, are a location
//! of nothing (its end before its start) right after the separator before it, the row's start
//! for the first cell. Every separator × every place in the row × an ordinary and a literal
//! column, three columns and two.
#![cfg(feature = "asg")]

use acdc_parser::{
    Options, SafeMode, SourcePositions,
    ast::{BlockKind, StructuralRef, TableRowRef},
    parse,
};
use serde_json::Value;

type Error = Box<dyn std::error::Error + Send + Sync>;

/// `(format, its fence, rows by the empty cell's place, where that cell's content starts in
/// the row)`.
const FORMATS: &[(&str, &str, &[(&str, &str, usize)])] = &[
    ("psv", "|===", &[("start", "||b|c", 1), ("middle", "|a||c", 3), ("end", "|a|b|", 5)]),
    ("csv", ",===", &[("start", ",b,c", 0), ("middle", "a,,c", 2), ("end", "a,b,", 4)]),
    ("dsv", ":===", &[("start", ":b:c", 0), ("middle", "a::c", 2), ("end", "a:b:", 4)]),
];

/// Two columns: the empty cell between two written ones, with text on both sides.
const PAIRS: &[(&str, &str, &str, usize)] = &[
    ("psv", "|===", "|ab||cd", 4),
    ("csv", ",===", "ab,,cd", 3),
    ("dsv", ":===", "ab::cd", 3),
];

/// Each empty cell's span and each empty text's span (UTF-16, end exclusive), as the editor
/// reads them: the cell's location, and the serialized document's text nodes.
fn empties(source: &str) -> Result<Vec<(&'static str, std::ops::Range<usize>)>, Error> {
    let options = Options::builder()
        .with_safe_mode(SafeMode::Unsafe)
        .build()?;
    let parsed = parse(source, &options)?;
    let positions = SourcePositions::new(source);
    let mut out = Vec::new();
    let table = parsed
        .document()
        .descendants()
        .find_map(|node| match node {
            StructuralRef::Block(block) => match block.kind() {
                BlockKind::Table(table) => Some(table),
                _ => None,
            },
            _ => None,
        })
        .ok_or("no table")?;
    for cell in table
        .header()
        .into_iter()
        .chain(table.rows())
        .chain(table.footer())
        .flat_map(TableRowRef::cells)
    {
        if cell.text().is_empty() {
            let l = cell.location();
            let span = positions
                .utf16_span(
                    (l.start().line() as usize, l.start().column() as usize),
                    (l.end().line() as usize, l.end().column() as usize),
                )
                .ok_or("cell location past the source")?;
            out.push(("cell", span));
        }
    }
    let value = serde_json::to_value(parsed.document())?;
    let mut stack = vec![&value];
    while let Some(v) = stack.pop() {
        match v {
            Value::Object(m) => {
                if m.get("name").and_then(Value::as_str) == Some("text")
                    && m.get("value").and_then(Value::as_str) == Some("")
                {
                    let at = |i: usize| -> Option<(usize, usize)> {
                        let p = m.get("location")?.get(i)?;
                        Some((
                            usize::try_from(p.get("line")?.as_u64()?).ok()?,
                            usize::try_from(p.get("col")?.as_u64()?).ok()?,
                        ))
                    };
                    if let Some(span) = at(0).zip(at(1)).and_then(|(s, e)| positions.utf16_span(s, e)) {
                        out.push(("text", span));
                    }
                }
                stack.extend(m.values());
            }
            Value::Array(a) => stack.extend(a.iter()),
            _ => {}
        }
    }
    Ok(out)
}

#[test]
fn an_empty_cell_covers_nothing_right_after_its_separator() -> Result<(), Error> {
    let mut sources = Vec::new();
    for &(format, fence, rows) in FORMATS {
        for &(place, row, at) in rows {
            for style in ["", "l"] {
                let literal = if style.is_empty() { "" } else { ", literal" };
                sources.push((
                    format!("{format}, {place}{literal}"),
                    format!("[cols=\"1{style},1{style},1{style}\"]\n{fence}\n{row}\n{fence}\n"),
                    at,
                ));
            }
        }
    }
    for &(format, fence, row, at) in PAIRS {
        for style in ["", "l"] {
            let literal = if style.is_empty() { "" } else { ", literal" };
            sources.push((
                format!("{format}, two columns{literal}"),
                format!("[cols=\"1{style},1{style}\"]\n{fence}\n{row}\n{fence}\n"),
                at,
            ));
        }
    }
    let mut wrong = Vec::new();
    for (name, source, at) in &sources {
        let fence = source.find("===").ok_or("no fence")?;
        let row = source[fence..].find('\n').ok_or("no row")? + fence + 1;
        let want = row + at;
        let found = empties(source)?;
        if !found.iter().any(|(node, _)| *node == "cell") {
            wrong.push(format!("{name}: no empty cell"));
        }
        for (node, span) in found {
            if span != (want..want) {
                wrong.push(format!(
                    "{name}: {node} at {span:?} reads {:?}, want {want}..{want}",
                    &source[span.clone()]
                ));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "{} wrong of {} sources:\n{}",
        wrong.len(),
        sources.len(),
        wrong.join("\n")
    );
    Ok(())
}
