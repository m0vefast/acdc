//! What stands in a table's cell stands where it is written there, and so does what is beside it: each
//! construct is drawn alone, then in a cell, and every place of the two is compared.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const A: &str = "hello *w* there\nand on\n\nlast words\n";

/// Each construct, and what is in it.
const CONSTRUCTS: &[(&str, &str)] = &[
    ("include", ".. include:: a.rst"),
    ("include with an option", ".. include:: a.rst\n   :start-line: 1"),
    ("include, its path on the next line", ".. include::\n   a.rst"),
    ("include, literal", ".. include:: a.rst\n   :literal:"),
    ("include that cannot be read", ".. include:: gone.rst"),
    ("include that cannot be read, with an option", ".. include:: gone.rst\n   :start-line: 1"),
    ("include that cannot be read, its path on the next line", ".. include::\n   gone.rst"),
    ("words around an include", "above\n\n.. include:: a.rst\n\nbelow"),
    ("two includes", ".. include:: a.rst\n\n.. include:: a.rst\n   :end-before: last"),
    ("literal block", "Say::\n\n  x = 1\n\n    y"),
    ("code", ".. code:: python\n\n   x = 1\n   y"),
    ("image", ".. image:: p.png"),
    ("image with options", ".. image:: p.png\n   :alt: pic\n   :width: 10"),
    ("figure", ".. figure:: p.png\n   :alt: pic\n\n   Its *caption*\n   goes on"),
    ("note", ".. note:: Mind *this*\n   and that\n\n   so"),
    ("footnote", "said [1]_\n\n.. [1] One *note*\n   on two lines"),
    ("footnote of two paragraphs", "said [1]_\n\n.. [1] One\n\n   *two* here"),
    ("one paragraph", "one *two*\nthree **four**\nfive"),
    ("two paragraphs", "one *two*\n\nthree ``four``"),
    ("list", "* one\n  *two*\n* three\n\n  four"),
    ("definition", "term\n  what *it* is\n  and more"),
    ("quote", "so\n\n  quoted *words*\n  go on\n\n  -- Me"),
    ("unknown directive", ".. nosuch:: thing\n   :opt: on\n\n   its body"),
    ("raw", ".. raw:: html\n\n   <b>x</b>\n   <i>y</i>"),
    ("link over two lines", "a `long\nname <http://b.c>`_ end"),
];

/// What is written beside it, one to three lines.
const BESIDE: &[(&str, &str)] = &[
    ("one line", "other"),
    ("two lines", "other\n*words*"),
    ("three lines", "other\n*words*\nbeside"),
    ("two paragraphs", "other\n\n*words* beside"),
];

/// A file, by the includes that lead to it; the document itself has none.
type File = Vec<String>;
type Place = (File, u64, u64);
/// What a node is, where it starts and where its last character is.
type Drawn = (String, Place, Place);

fn place(node: &Value, end: usize) -> Option<Place> {
    let at = node.get("location")?.get(end)?;
    let file = at.get("file").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect();
    Some((file, at.get("line")?.as_u64()?, at.get("col")?.as_u64()?))
}

/// The nodes below `node`, but the table's own; a text line by line, since a cell's is cut there.
fn nodes(node: &Value, files: &dyn Fn(&File) -> String, out: &mut Vec<Drawn>) {
    let word = |field: &str| node.get(field).and_then(Value::as_str);
    if let (Some(start), Some(end)) = (place(node, 0), place(node, 1)) {
        if word("type") == Some("string") {
            let text = word("value").unwrap_or_default();
            let held = files(&start.0);
            for (index, line) in (0..).zip(text.split('\n')).filter(|(_, line)| !line.trim().is_empty()) {
                let number = start.1 + index;
                let column = if index == 0 {
                    start.2
                } else {
                    let whole = held.lines().nth(usize::try_from(number).unwrap_or_default() - 1).unwrap_or_default();
                    whole.find(line.trim()).map_or(0, |at| at as u64 + 1 - (line.len() - line.trim_start().len()) as u64)
                };
                let last = if index == text.matches('\n').count() as u64 { end.2 } else { column + line.chars().count() as u64 - 1 };
                out.push((format!("{line:?}"), (start.0.clone(), number, column), (end.0.clone(), number, last)));
            }
        } else if !matches!(word("name"), None | Some("table" | "document")) {
            let name = format!("{} {} {}", word("name").unwrap_or_default(), word("type").unwrap_or_default(), word("variant").unwrap_or_default());
            out.push((name, start, end));
        }
    }
    match node {
        Value::Array(nodes_) => nodes_.iter().for_each(|node| nodes(node, files, out)),
        Value::Object(fields) => fields.values().for_each(|node| nodes(node, files, out)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

/// `text` as the document, or as a file it includes: what is drawn and what it asks for.
fn read(text: &str, in_file: bool) -> Result<(Vec<Drawn>, Vec<(String, String)>), Box<dyn std::error::Error>> {
    let text = format!("{text}\n");
    let main = if in_file { ".. include:: held.rst\n" } else { text.as_str() };
    let of = |path: &str| match path {
        "doc/main.rst" => Some(main.to_owned()),
        "doc/held.rst" => Some(text.clone()),
        "doc/a.rst" => Some(A.to_owned()),
        _ => None,
    };
    let parsed = acdc_rst::parse_with_reach(main, Some(Path::new("doc/main.rst")), Some(&|path| Ok(of(path))))?.0;
    let mut out = Vec::new();
    let held = |file: &File| of(&file.last().map_or_else(|| "doc/main.rst".to_owned(), |name| format!("doc/{name}"))).unwrap_or_default();
    nodes(&serde_json::to_value(parsed.document())?, &held, &mut out);
    out.sort();
    Ok((out, parsed.include_directives().iter().map(|directive| (directive.target.clone(), directive.path.clone())).collect()))
}

/// A table with `left` beside `right`, and how far each is from the first line and column; none
/// when its kind cannot hold them.
fn table(kind: &str, left: &str, right: &str) -> Option<(String, [(u64, u64); 2])> {
    let (left, right): (Vec<&str>, Vec<&str>) = (left.lines().collect(), right.lines().collect());
    let wide = |lines: &[&str]| lines.iter().map(|line| line.len()).max().unwrap_or_default();
    let (one, two) = (wide(&left), wide(&right));
    let rows = (0..left.len().max(right.len())).map(|row| (left.get(row).copied().unwrap_or_default(), right.get(row).copied().unwrap_or_default()));
    if kind == "grid" {
        let border = format!("+{}+{}+", "-".repeat(one + 2), "-".repeat(two + 2));
        let rows: Vec<String> = rows.map(|(a, b)| format!("| {a:one$} | {b:two$} |")).collect();
        return Some((format!("{border}\n{}\n{border}", rows.join("\n")), [(1, 2), (1, one as u64 + 5)]));
    }
    // A line with words in its first column starts a row.
    if left.len() > 1 {
        return None;
    }
    let border = format!("{}  {}", "=".repeat(one), "=".repeat(two));
    let rows: Vec<String> = rows.map(|(a, b)| format!("{a:one$}  {b}").trim_end().to_owned()).collect();
    Some((format!("{border}\n{}\n{border}", rows.join("\n")), [(1, 0), (1, one as u64 + 2)]))
}

/// `drawn` alone, moved to its cell: what is written in `file`, the table's own.
fn moved(drawn: &[Drawn], file: &File, (lines, columns): (u64, u64)) -> Vec<Drawn> {
    let at = |place: &Place| if place.0 == *file { (place.0.clone(), place.1 + lines, place.2 + columns) } else { place.clone() };
    drawn.iter().map(|(what, start, end)| (what.clone(), at(start), at(end))).collect()
}

/// What shows its source alone; in a cell, all of the table does.
const SHOWN_AS_WRITTEN: &[&str] = &[
    "include that cannot be read",
    "include that cannot be read, with an option",
    "include that cannot be read, its path on the next line",
    "unknown directive",
    "raw",
    "figure",
];

/// The table `source` of `file` shown as it is written.
fn as_written(source: &str, file: &File) -> Vec<Drawn> {
    let length = |line: &str| line.chars().count() as u64;
    let lines: Vec<(u64, &str)> = (1..).zip(source.lines()).collect();
    let end = lines.last().map_or((0, 0), |&(number, line)| (number, length(line)));
    let texts = lines.into_iter().filter(|(_, line)| !line.is_empty()).map(|(number, line)| (format!("{line:?}"), (file.clone(), number, 1), (file.clone(), number, length(line))));
    texts.chain([("literal block ".to_owned(), (file.clone(), 1, 1), (file.clone(), end.0, end.1))]).collect()
}

#[test]
fn a_cell_holds_each_thing_where_it_is_written() -> TestResult {
    let mut rows = 0;
    let mut wrong: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for in_file in [false, true] {
        let file: File = if in_file { vec!["held.rst".to_owned()] } else { Vec::new() };
        for (construct, written) in CONSTRUCTS {
            let (alone, asked) = read(written, in_file)?;
            for (beside, other) in BESIDE {
                let (others, _) = read(other, in_file)?;
                for kind in ["grid", "simple"] {
                    for side in ["left", "right"] {
                        let cells = if side == "left" { table(kind, written, other) } else { table(kind, other, written) };
                        let Some((source, [left, right])) = cells else { continue };
                        rows += 1;
                        let (own, its) = if side == "left" { (left, right) } else { (right, left) };
                        let mut expected = if SHOWN_AS_WRITTEN.contains(construct) { as_written(&source, &file) } else { [moved(&alone, &file, own), moved(&others, &file, its)].concat() };
                        expected.sort();
                        let (found, told) = read(&source, in_file)?;
                        let only = |these: &[Drawn], those: &[Drawn]| these.iter().filter(|one| !those.contains(one)).map(|one| format!("{one:?}")).collect::<Vec<_>>().join("\n      ");
                        let mut said = Vec::new();
                        if found != expected {
                            said.push(format!("written\n      {}\n    drawn\n      {}", only(&expected, &found), only(&found, &expected)));
                        }
                        if told != asked {
                            said.push(format!("asks for {told:?}, not {asked:?}"));
                        }
                        if !said.is_empty() {
                            let place = if in_file { "in an included file" } else { "in the document" };
                            let kind = format!("{construct}, {side} of {kind}, {place}");
                            wrong.entry(kind).or_insert_with(|| (0, format!("beside {beside}\n{source}\n    {}", said.join("\n    ")))).0 += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(rows == 474,"fixture control: {rows} rows");
    let count: usize = wrong.values().map(|(count, _)| count).sum();
    let kinds: Vec<String> = wrong.iter().map(|(kind, (count, first))| format!("{count} x {kind}: {first}")).collect();
    assert!(count == 0, "{count} of {rows} rows, {} kinds\n{}", kinds.len(), kinds.join("\n"));
    Ok(())
}
