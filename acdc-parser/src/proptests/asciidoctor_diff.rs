//! The acdc/asciidoctor AST differential.
//!
//! Each seed draws one document, both processors read it, and the two semantic
//! trees are compared: acdc's through its ASG export, Asciidoctor's through
//! `tests/asciidoctor_asg_adapter.rb`. A difference is shrunk to the smallest
//! document that still shows it and grouped by where it appears. A difference
//! named in `tests/asciidoctor_diff_divergences.json` is reported, not failed.
//!
//! ```text
//! ADOC_DIFF_SEED_FROM=1 ADOC_DIFF_SEEDS=500 ADOC_DIFF_REPORT=/tmp/adoc-diff.md \
//!   cargo test -p acdc-parser --features asg asciidoctor_diff -- --ignored --nocapture
//! ```
//!
//! Needs `asciidoctor` on PATH (`brew install asciidoctor`); without it the test fails.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use proptest::strategy::{Strategy, ValueTree};
use serde_json::{Map, Value};

use super::documents::{diff_document, env_u64, fixture_sources, seeded_tree};
use super::generators::{macro_bracket_document, table_diff_document};
use crate::{
    Options, SafeMode,
    asg::{Profile, export_document_with_profile},
    grammar::brackets::{macro_rank, outer_rank},
    parse,
};

// ── The two readers ──────────────────────────────────────────────────────────

struct Asciidoctor {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

enum Oracle {
    Read(Value),
    /// Asciidoctor warned about the document or failed on it.
    NoReading,
}

impl Asciidoctor {
    fn spawn() -> Self {
        let adapter = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/asciidoctor_asg_adapter.rb");
        let mut child = adapter_command(&adapter)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("could not start the `asciidoctor` executable on PATH (asciidoctor 2.0.26 on Ruby 4.0 with rouge): {e}"));
        let stdin = child.stdin.take().expect("adapter stdin");
        let stdout = BufReader::new(child.stdout.take().expect("adapter stdout"));
        Self { child, stdin, stdout }
    }

    fn read(&mut self, src: &str) -> Oracle {
        let request = serde_json::json!({ "src": src }).to_string();
        writeln!(self.stdin, "{request}").expect("write to the asciidoctor adapter");
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read from the asciidoctor adapter");
        assert!(!line.is_empty(), "the asciidoctor adapter stopped: its stderr above says why");
        let reply: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("adapter reply {line:?}: {e}"));
        let warned = reply["warnings"].as_array().is_some_and(|w| !w.is_empty());
        if reply.get("error").is_some() || warned {
            return Oracle::NoReading;
        }
        Oracle::Read(reply["asg"].clone())
    }

    /// The value each of `names` holds once Asciidoctor has read `src`; `None` when unset.
    fn attribute_values(&mut self, src: &str, names: &[&str]) -> Result<Vec<Option<String>>, String> {
        let request = serde_json::json!({ "src": src, "attributes": names }).to_string();
        writeln!(self.stdin, "{request}").expect("write to the asciidoctor adapter");
        let mut line = String::new();
        self.stdout.read_line(&mut line).expect("read from the asciidoctor adapter");
        assert!(!line.is_empty(), "the asciidoctor adapter stopped: its stderr above says why");
        let reply: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("adapter reply {line:?}: {e}"));
        if let Some(error) = reply.get("error") {
            return Err(error.to_string());
        }
        Ok(names.iter().map(|name| reply["attributes"][*name].as_str().map(str::to_string)).collect())
    }
}

impl Drop for Asciidoctor {
    fn drop(&mut self) {
        let _ = self.child.kill();
    }
}

/// The adapter loaded into the `asciidoctor` executable on PATH, after the runtime pin
/// `tests/asciidoctor_runtime.rb` (Glyph DECISIONS 442): it reads with that executable's Ruby
/// and gems, or stops and says what it found.
fn adapter_command(adapter: &Path) -> Command {
    let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/asciidoctor_runtime.rb");
    let mut command = Command::new("asciidoctor");
    command.arg("-r").arg(runtime).arg("-r").arg(adapter).arg("-");
    command
}

enum AcdcRead {
    Read(Value),
    ParseError(String),
    Unexported(String),
}

fn acdc(src: &str) -> AcdcRead {
    let options = Options::builder()
        .with_safe_mode(SafeMode::Unsafe)
        .build()
        .expect("options without caller attributes have nothing to reject");
    let parsed = match parse(src, &options) {
        Ok(parsed) => parsed,
        Err(e) => return AcdcRead::ParseError(e.to_string()),
    };
    match export_document_with_profile(parsed.document(), Profile::Acdc) {
        Ok(asg) => AcdcRead::Read(asg),
        Err(e) => AcdcRead::Unexported(e.to_string()),
    }
}

// ── Canonical form ───────────────────────────────────────────────────────────

const CHILD_LISTS: [&str; 5] = ["blocks", "items", "inlines", "principal", "title"];

/// The fields both trees are compared on: what a node is and what it holds.
/// Locations, metadata and presentation are left out.
fn canonical(node: &Value) -> Value {
    match node {
        Value::Array(items) => Value::Array(canonical_inlines_or_blocks(items)),
        Value::Object(map) => {
            let name = map.get("name").and_then(Value::as_str).unwrap_or_default();
            let mut out = Map::new();
            out.insert("name".into(), name.into());
            let keep: &[&str] = match name {
                "list" | "break" | "admonition" => &["variant"],
                "span" => &["variant"],
                "ref" => &["variant", "target"],
                "section" => &["level", "id", "kind", "number"],
                "heading" => &["level", "id"],
                "image" | "audio" | "video" | "icon" => &["target"],
                "anchor" => &["id"],
                "text" | "charref" | "raw" => &["value"],
                _ => &[],
            };
            // Asciidoctor draws these as markup that carries only what they are.
            let leaf = matches!(name, "footnote" | "keyboard" | "button" | "menu" | "stem" | "icon" | "image" | "callout");
            // Asciidoctor's `doctitle` is the whole line, subtitle included.
            if name == "document"
                && let Some(header) = map.get("header")
                && let Some(Value::Array(title)) = header.get("title")
            {
                let mut whole = title.clone();
                if let Some(Value::Array(subtitle)) = header.get("subtitle") {
                    whole.push(serde_json::json!({ "name": "text", "value": ": " }));
                    whole.extend(subtitle.iter().cloned());
                }
                out.insert("title".into(), canonical(&Value::Array(whole)));
            }
            for key in keep {
                if let Some(v) = map.get(*key) {
                    out.insert((*key).into(), v.clone());
                }
            }
            // Asciidoctor's HTML draws an interdocument xref as a plain link to
            // the path with its output suffix (`outfilesuffix`).
            if name == "ref"
                && map.get("variant").and_then(Value::as_str) == Some("xref")
                && let Some(target) = map.get("target").and_then(Value::as_str)
            {
                let (path, fragment) = target.split_once('#').map_or((target, None), |(p, f)| (p, Some(f)));
                if path.ends_with(".adoc") || (fragment.is_some() && !path.is_empty()) {
                    let stem = path.strip_suffix(".adoc").unwrap_or(path);
                    let file = if Path::new(stem).extension().is_some() { stem.to_string() } else { format!("{stem}.html") };
                    let href = fragment.map_or_else(|| file.clone(), |f| format!("{file}#{f}"));
                    out.insert("target".into(), href.into());
                    out.insert("variant".into(), "link".into());
                }
            }
            if let Some(id) = map.get("id").filter(|_| !leaf && name != "section" && name != "anchor") {
                out.insert("id".into(), id.clone());
            }
            for key in CHILD_LISTS {
                if leaf && key != "title" {
                    continue;
                }
                if let Some(v) = map.get(key) {
                    out.insert(key.into(), canonical(v));
                }
            }
            if let Some(Value::Array(terms)) = map.get("terms") {
                out.insert("terms".into(), Value::Array(terms.iter().map(canonical).collect()));
            }
            if name == "table" {
                let columns = map.get("columns").and_then(Value::as_array).cloned().unwrap_or_default();
                let mut grid = Grid::default();
                for key in ["header", "rows", "footer"] {
                    let rows = map.get(key).map(|v| table_rows(v, &columns, key == "header", &mut grid)).unwrap_or_default();
                    if !rows.is_empty() {
                        out.insert(key.into(), Value::Array(rows));
                    }
                }
                out.insert("widths".into(), column_widths(map.get("widths"), &columns, &grid));
            }
            Value::Object(out)
        }
        other => other.clone(),
    }
}

/// Each column's width as asciidoctor keeps it (`parse_colspecs`: the number written, -1 for
/// `~`, 1 for none): the adapter writes them (`widths`); acdc's `columns` hold its own, a width
/// of 1 left out, and none at all when `cols` sets no column (one per column the rows fill).
fn column_widths(adapter: Option<&Value>, columns: &[Value], grid: &Grid) -> Value {
    if let Some(widths) = adapter {
        return widths.clone();
    }
    let width = |c: &Value| -> Value {
        match c.get("width") {
            None | Some(Value::Null) => 1.into(),
            Some(Value::String(s)) if s == "auto" => (-1).into(),
            Some(Value::Object(w)) if w.get("kind").and_then(Value::as_str) == Some("auto") => (-1).into(),
            Some(Value::Object(w)) => w.get("proportional").or_else(|| w.get("percentage")).or_else(|| w.get("value")).cloned().unwrap_or(Value::Null),
            Some(other) => other.clone(),
        }
    };
    if columns.is_empty() {
        let n = grid.taken.iter().map(Vec::len).max().unwrap_or(0);
        return Value::Array(vec![1.into(); n]);
    }
    Value::Array(columns.iter().map(width).collect())
}

/// The grid positions spans have taken, across header, body and footer.
#[derive(Default)]
struct Grid {
    taken: Vec<Vec<bool>>,
    row: usize,
}

impl Grid {
    /// The first free column of the current row, taken for `rowspan` × `colspan`.
    fn place(&mut self, rowspan: usize, colspan: usize) -> usize {
        let free = |taken: &Vec<Vec<bool>>, r: usize, c: usize| !taken.get(r).and_then(|l| l.get(c)).copied().unwrap_or(false);
        let mut col = 0;
        while !free(&self.taken, self.row, col) {
            col += 1;
        }
        for r in self.row..self.row + rowspan {
            if self.taken.len() <= r {
                self.taken.resize(r + 1, Vec::new());
            }
            let line = &mut self.taken[r];
            if line.len() < col + colspan {
                line.resize(col + colspan, false);
            }
            for slot in &mut line[col..col + colspan] {
                *slot = true;
            }
        }
        col
    }
}

/// Table rows as lists of cells: spans, blocks, and the effective style and
/// alignments. acdc writes a header or footer as one `{"cells": …}` row, omits a
/// span of 1, and writes a cell's own style / alignment only when it has one (the
/// column's otherwise, placed on the grid); the adapter writes rows of cells with
/// every span and the effective values (`Table::Cell` holds them). A header cell
/// takes no column style (asciidoctor; Glyph's `asg-to-mdast` reads acdc so).
fn table_rows(value: &Value, columns: &[Value], header: bool, grid: &mut Grid) -> Vec<Value> {
    let mut row = |row: &Value| -> Value {
        let cells = row.get("cells").unwrap_or(row);
        let out = Value::Array(
            cells
                .as_array()
                .into_iter()
                .flatten()
                .map(|cell| {
                    let span = |key: &str| cell.get(key).and_then(Value::as_u64).unwrap_or(1);
                    let col = grid.place(usize::try_from(span("rowspan")).unwrap_or(1), usize::try_from(span("colspan")).unwrap_or(1));
                    let effective = |key: &str, default: &str| -> Value {
                        cell.get(key)
                            .filter(|v| !v.is_null())
                            .or_else(|| if cell.get("source").is_some() || (header && key == "style") { None } else { columns.get(col).and_then(|c| c.get(key)) })
                            .cloned()
                            .unwrap_or_else(|| default.into())
                    };
                    serde_json::json!({
                        "colspan": span("colspan"),
                        "rowspan": span("rowspan"),
                        "style": effective("style", "default"),
                        "halign": effective("halign", "left"),
                        "valign": effective("valign", "top"),
                        "blocks": canonical(cell.get("blocks").unwrap_or(&Value::Array(Vec::new()))),
                    })
                })
                .collect(),
        );
        grid.row += 1;
        out
    };
    match value {
        Value::Object(_) => vec![row(value)],
        Value::Array(rows) => rows.iter().map(&mut row).collect(),
        _ => Vec::new(),
    }
}

/// Character references decoded and adjacent text joined, so `a&#8212;b` and
/// `a—b` read the same.
fn canonical_inlines_or_blocks(items: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for item in items {
        push_canonical(item, &mut out);
    }
    out
}

/// Body attribute entries are not blocks in Asciidoctor, a hidden index term
/// draws nothing and a visible one draws its term.
fn push_canonical(item: &Value, out: &mut Vec<Value>) {
    match item.get("name").and_then(Value::as_str) {
        Some("attribute") => return,
        Some("indexterm") => {
            if item.get("visibility").and_then(Value::as_str) == Some("visible") {
                for term in item.get("term").and_then(Value::as_array).into_iter().flatten() {
                    push_canonical(term, out);
                }
            }
            return;
        }
        // Asciidoctor's `:double` / `:single` quoted text is drawn as the quote
        // characters around its content, in a `<span>` where it has an id or a role.
        Some("span") if item.get("variant").and_then(Value::as_str) == Some("quotation") => {
            if item.get("id").is_some() || item.get("metadata").is_some() {
                let mut bare = item.clone();
                if let Some(bare) = bare.as_object_mut() {
                    bare.remove("id");
                    bare.remove("metadata");
                }
                let mut span = item.clone();
                span["variant"] = "generic".into();
                span["inlines"] = Value::Array(vec![bare]);
                if let Some(span) = span.as_object_mut() {
                    span.remove("quotes");
                }
                out.push(canonical(&span));
                return;
            }
            let quotes = item.get("quotes").and_then(Value::as_array);
            let quote = |i: usize| quotes.and_then(|q| q.get(i)).cloned().unwrap_or_default();
            push_canonical(&serde_json::json!({ "name": "text", "value": quote(0) }), out);
            for child in item.get("inlines").and_then(Value::as_array).into_iter().flatten() {
                push_canonical(child, out);
            }
            push_canonical(&serde_json::json!({ "name": "text", "value": quote(1) }), out);
            return;
        }
        _ => {}
    }
    {
        let item = canonical(item);
        // The zero-width space after an ellipsis is the HTML replacement's, and
        // the line end after a hard break is the break's.
        let after_break = out.last().and_then(|v| v.get("name")).and_then(Value::as_str) == Some("break");
        let as_text = match item.get("name").and_then(Value::as_str) {
            Some("text" | "charref" | "raw") => item.get("value").and_then(Value::as_str).map(|v| {
                let text = decode_refs(v).replace("…\u{200b}", "…");
                if after_break { text.strip_prefix('\n').map(str::to_string).unwrap_or(text) } else { text }
            }),
            _ => None,
        };
        match (as_text, out.last_mut()) {
            (Some(t), _) if t.is_empty() => {}
            (Some(t), Some(Value::Object(last))) if last.get("name").and_then(Value::as_str) == Some("text") => {
                let joined = format!("{}{t}", last["value"].as_str().unwrap_or_default());
                last.insert("value".into(), joined.into());
            }
            (Some(t), _) => out.push(serde_json::json!({ "name": "text", "value": t })),
            (None, _) => out.push(item),
        }
    }
}

fn decode_refs(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let decoded = tail.find(';').and_then(|end| {
            let body = &tail[1..end];
            let ch = if let Some(num) = body.strip_prefix("#x") {
                u32::from_str_radix(num, 16).ok().and_then(char::from_u32)
            } else if let Some(num) = body.strip_prefix('#') {
                num.parse().ok().and_then(char::from_u32)
            } else {
                match body {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    _ => None,
                }
            };
            ch.map(|c| (c, end + 1))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &tail[len..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// ── Comparison ───────────────────────────────────────────────────────────────

#[derive(Clone, Debug)]
struct Difference {
    path: String,
    acdc: Value,
    asciidoctor: Value,
}

impl Difference {
    /// Where the difference is, with indices dropped, and which field differs.
    fn signature(&self) -> String {
        let shape: Vec<&str> = self.path.split('/').filter(|s| s.parse::<usize>().is_err()).collect();
        let kind = |v: &Value| match v {
            Value::Object(m) => m.get("name").and_then(Value::as_str).unwrap_or("object").to_string(),
            Value::Null => "missing".into(),
            Value::Array(a) => format!("{} items", a.len().min(2)),
            other => other.to_string().chars().take(24).collect(),
        };
        format!("{} : acdc {} / asciidoctor {}", shape.join("/"), kind(&self.acdc), kind(&self.asciidoctor))
    }
}

fn first_difference(path: &str, a: &Value, b: &Value) -> Option<Difference> {
    let differ = || Some(Difference { path: path.to_string(), acdc: a.clone(), asciidoctor: b.clone() });
    match (a, b) {
        (Value::Object(am), Value::Object(bm)) => {
            if am.get("name") != bm.get("name") {
                return differ();
            }
            // A reference with no text of its own takes it at render time from its
            // target; Asciidoctor has already drawn it.
            let auto_text = am.get("name").and_then(Value::as_str) == Some("ref")
                && am.get("inlines").is_none_or(|v| v.as_array().is_some_and(Vec::is_empty));
            let mut keys: Vec<&String> = am.keys().chain(bm.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                if auto_text && key == "inlines" {
                    continue;
                }
                let (av, bv) = (am.get(key).unwrap_or(&Value::Null), bm.get(key).unwrap_or(&Value::Null));
                if let Some(d) = first_difference(&format!("{path}/{key}"), av, bv) {
                    return Some(d);
                }
            }
            None
        }
        (Value::Array(aa), Value::Array(ba)) => {
            for (i, (av, bv)) in aa.iter().zip(ba).enumerate() {
                if let Some(d) = first_difference(&format!("{path}/{i}"), av, bv) {
                    return Some(d);
                }
            }
            if aa.len() == ba.len() {
                return None;
            }
            let i = aa.len().min(ba.len());
            Some(Difference {
                path: format!("{path}/{i}"),
                acdc: aa.get(i).cloned().unwrap_or(Value::Null),
                asciidoctor: ba.get(i).cloned().unwrap_or(Value::Null),
            })
        }
        _ if a == b => None,
        _ => differ(),
    }
}

// ── One document ─────────────────────────────────────────────────────────────

enum Verdict {
    Agree,
    /// Asciidoctor warned or failed: it gives no reading to compare with.
    NoOracle,
    Differ(Difference),
    AcdcFailed(String),
    AcdcUnexported(String),
}

fn judge(asciidoctor: &mut Asciidoctor, src: &str) -> Verdict {
    let oracle = match asciidoctor.read(src) {
        Oracle::Read(asg) => asg,
        Oracle::NoReading => return Verdict::NoOracle,
    };
    let ours = match acdc(src) {
        AcdcRead::Read(asg) => asg,
        AcdcRead::ParseError(e) => return Verdict::AcdcFailed(e),
        AcdcRead::Unexported(e) => return Verdict::AcdcUnexported(e),
    };
    match first_difference("", &canonical(&ours), &canonical(&oracle)) {
        None => Verdict::Agree,
        Some(d) => Verdict::Differ(d),
    }
}

/// Each top-level table's cells (header, body, footer), as the source text acdc
/// locates, read the way asciidoctor keeps a cell's text: an escaped separator is
/// the separator, a quoted CSV field is its content.
fn acdc_cell_sources(src: &str) -> Result<Vec<Vec<String>>, String> {
    let options = Options::builder().with_safe_mode(SafeMode::Unsafe).build().map_err(|e| e.to_string())?;
    let parsed = parse(src, &options).map_err(|e| e.to_string())?;
    let positions = crate::SourcePositions::new(src);
    let mut tables = Vec::new();
    for block in parsed.document().blocks() {
        let crate::ast::BlockKind::Table(table) = block.kind() else { continue };
        let attr = |name: &str| table.attributes().get(name).and_then(|v| v.as_str());
        let sep = match (attr("format"), attr("separator").and_then(|s| s.chars().next())) {
            (Some("csv"), _) => ',',
            (Some("dsv"), _) => ':',
            (Some("tsv"), _) => '\t',
            (_, Some(s)) => s,
            _ => table.delimiter().chars().next().unwrap_or('|'),
        };
        let mut cells = Vec::new();
        for row in table.header().into_iter().chain(table.rows()).chain(table.footer()) {
            for cell in row.cells() {
                let loc = cell.location();
                // The input bytes the location covers, as every reader of a location reads them.
                let at = |p: crate::ast::PositionRef<'_>| Some((usize::try_from(p.line()).ok()?, usize::try_from(p.column()).ok()?));
                let span = at(loc.start()).zip(at(loc.end())).and_then(|(s, e)| positions.span(s, e)).ok_or("cell span out of range")?;
                let start = span.start;
                let text = if span.is_empty() {
                    // An empty cell is located right after the byte that opens it: its
                    // separator, a CSV field's opening quote, or the line break before a field.
                    let opener = src.get(..start).and_then(|s| s.chars().next_back()).ok_or("cell span out of range")?;
                    if !(opener == sep || opener == '\n' || (sep == ',' && opener == '"')) {
                        return Err("an empty cell not located right after its separator".to_string());
                    }
                    String::new()
                } else {
                    src.get(span).ok_or("cell span out of range")?.to_string()
                };
                // A line comment the text runs over is not read (asciidoctor reads a table's
                // lines with `skip_line_comments`); the location covers the bytes written.
                let text = text
                    .split_inclusive('\n')
                    .enumerate()
                    .filter(|(i, l)| *i == 0 || !(l.starts_with("//") && !l.starts_with("///")))
                    .map(|(_, l)| l)
                    .collect::<String>();
                let quoted = start > 0 && src.as_bytes().get(start - 1) == Some(&b'"');
                let text = if sep == ',' && text.len() >= 2 && text.starts_with('"') && text.ends_with('"') {
                    text[1..text.len() - 1].replace("\"\"", "\"")
                } else if sep == ',' && quoted {
                    text.replace("\"\"", "\"")
                } else if sep == ',' {
                    text
                } else {
                    text.replace(&format!("\\{sep}"), &sep.to_string())
                };
                cells.push(text);
            }
        }
        tables.push(cells);
    }
    Ok(tables)
}

/// Each top-level table's cells as asciidoctor keeps their text (`Table::Cell#source`).
fn oracle_cell_sources(asg: &Value) -> Vec<Vec<String>> {
    let blocks = asg.get("blocks").and_then(Value::as_array).cloned().unwrap_or_default();
    blocks
        .iter()
        .filter(|b| b.get("name").and_then(Value::as_str) == Some("table"))
        .map(|t| {
            ["header", "rows", "footer"]
                .iter()
                .flat_map(|k| t.get(*k).and_then(Value::as_array).cloned().unwrap_or_default())
                .flat_map(|row| row.as_array().cloned().unwrap_or_default())
                .map(|cell| cell.get("source").and_then(Value::as_str).unwrap_or_default().to_string())
                .collect()
        })
        .collect()
}

/// How two readings of one cell's text differ, for a signature that groups seeds.
fn source_difference(acdc: &str, asciidoctor: &str) -> &'static str {
    if acdc.trim() == asciidoctor.trim() {
        "surrounding whitespace"
    } else if acdc.replace('\\', "") == asciidoctor.replace('\\', "") {
        "backslash"
    } else if acdc.contains('"') || asciidoctor.contains('"') {
        "quote"
    } else if acdc.contains('\n') || asciidoctor.contains('\n') {
        "line break"
    } else {
        "text"
    }
}

/// A table's reading — structure, spans, effective styles and alignments — and
/// then every cell's source text, against asciidoctor's.
fn judge_table(asciidoctor: &mut Asciidoctor, src: &str) -> Verdict {
    let oracle = match asciidoctor.read(src) {
        Oracle::Read(asg) => asg,
        Oracle::NoReading => return Verdict::NoOracle,
    };
    let ours = match acdc(src) {
        AcdcRead::Read(asg) => asg,
        AcdcRead::ParseError(e) => return Verdict::AcdcFailed(e),
        AcdcRead::Unexported(e) => return Verdict::AcdcUnexported(e),
    };
    if let Some(d) = first_difference("", &canonical(&ours), &canonical(&oracle)) {
        return Verdict::Differ(d);
    }
    let mine = match acdc_cell_sources(src) {
        Ok(t) => t,
        Err(e) => return Verdict::AcdcFailed(e),
    };
    for (t, (a, b)) in mine.iter().zip(oracle_cell_sources(&oracle).iter()).enumerate() {
        for (k, (x, y)) in a.iter().zip(b).enumerate() {
            if x != y {
                return Verdict::Differ(Difference {
                    path: format!("/tables/{t}/cells/{k}/source"),
                    acdc: serde_json::json!({ "name": source_difference(x, y), "text": x }),
                    asciidoctor: serde_json::json!({ "name": "source", "text": y }),
                });
            }
        }
    }
    Verdict::Agree
}

fn verdict_signature(v: &Verdict) -> Option<String> {
    match v {
        Verdict::Agree | Verdict::NoOracle => None,
        Verdict::Differ(d) => Some(d.signature()),
        Verdict::AcdcFailed(e) => Some(format!("acdc failed: {}", e.chars().take(60).collect::<String>())),
        Verdict::AcdcUnexported(e) => {
            // One refusal is one signature wherever it lands: indices dropped.
            let shape: String = e.split('/').map(|s| if s.parse::<usize>().is_ok() { "#" } else { s }).collect::<Vec<_>>().join("/");
            Some(format!("acdc ASG export refused: {}", shape.chars().take(90).collect::<String>()))
        }
    }
}

// ── The survey ───────────────────────────────────────────────────────────────

struct Finding {
    seed: u64,
    count: usize,
    minimal: String,
    verdict_text: String,
}

fn ledger() -> BTreeMap<String, String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/asciidoctor_diff_divergences.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn describe(v: &Verdict) -> String {
    match v {
        Verdict::Differ(d) => format!(
            "at `{}`\n\nacdc:\n```json\n{}\n```\nasciidoctor:\n```json\n{}\n```",
            d.path,
            serde_json::to_string_pretty(&d.acdc).unwrap_or_default(),
            serde_json::to_string_pretty(&d.asciidoctor).unwrap_or_default()
        ),
        Verdict::AcdcFailed(e) | Verdict::AcdcUnexported(e) => e.clone(),
        Verdict::Agree | Verdict::NoOracle => String::new(),
    }
}

/// Shrink the seed's document while it keeps the same signature.
fn shrink(asciidoctor: &mut Asciidoctor, judge: Judge, tree: &mut impl ValueTree<Value = String>, signature: &str) -> (String, String) {
    let mut best = (tree.current(), String::new());
    let mut steps = 0;
    let accept = |doc: &str, asciidoctor: &mut Asciidoctor| {
        let v = judge(asciidoctor, doc);
        (verdict_signature(&v).as_deref() == Some(signature)).then(|| describe(&v))
    };
    if let Some(text) = accept(&best.0, asciidoctor) {
        best.1 = text;
    }
    while steps < 2000 && tree.simplify() {
        steps += 1;
        loop {
            let doc = tree.current();
            if let Some(text) = accept(&doc, asciidoctor) {
                best = (doc, text);
                break;
            }
            steps += 1;
            if steps >= 2000 || !tree.complicate() {
                return best;
            }
        }
    }
    best
}

/// Write the seeded documents as `[{"seed": n, "src": "..."}]` for checks
/// outside this crate (Glyph's ASG → mdast preservation test).
#[test]
#[ignore = "writes a corpus file; run with --ignored"]
fn asciidoctor_diff_corpus() {
    let path = std::env::var("ADOC_DIFF_CORPUS").expect("ADOC_DIFF_CORPUS names the output file");
    let seed_from = env_u64("ADOC_DIFF_SEED_FROM", 1);
    let seeds = env_u64("ADOC_DIFF_SEEDS", 200);
    let strategy = diff_document();
    let corpus: Vec<Value> = (seed_from..seed_from + seeds)
        .map(|seed| serde_json::json!({ "seed": seed, "src": seeded_tree(&strategy, seed).current() }))
        .collect();
    let text = serde_json::to_string_pretty(&corpus).expect("serialize corpus");
    std::fs::write(&path, text + "\n").unwrap_or_else(|e| panic!("{path}: {e}"));
}

type Judge = fn(&mut Asciidoctor, &str) -> Verdict;

fn survey<S: Strategy<Value = String>>(strategy: &S, judge: Judge, seed_from: u64, seeds: u64) -> (BTreeMap<String, Finding>, usize, usize, usize) {
    let mut asciidoctor = Asciidoctor::spawn();
    let mut findings: BTreeMap<String, Finding> = BTreeMap::new();
    let (mut agreed, mut no_oracle, mut unexported) = (0, 0, 0);
    for seed in seed_from..seed_from + seeds {
        let mut tree = seeded_tree(strategy, seed);
        let verdict = judge(&mut asciidoctor, &tree.current());
        unexported += usize::from(matches!(verdict, Verdict::AcdcUnexported(_)));
        let Some(signature) = verdict_signature(&verdict) else {
            if matches!(verdict, Verdict::NoOracle) { no_oracle += 1 } else { agreed += 1 }
            continue;
        };
        if let Some(f) = findings.get_mut(&signature) {
            f.count += 1;
            continue;
        }
        let (minimal, verdict_text) = shrink(&mut asciidoctor, judge, &mut tree, &signature);
        findings.insert(signature, Finding { seed, count: 1, minimal, verdict_text });
    }
    (findings, agreed, no_oracle, unexported)
}

fn report(seed_from: u64, seeds: u64, findings: &BTreeMap<String, Finding>, counts: (usize, usize, usize), ledger: &BTreeMap<String, String>) -> String {
    let (agreed, no_oracle, unexported) = counts;
    let differ = usize::try_from(seeds).unwrap_or(usize::MAX) - agreed - no_oracle - unexported;
    let mut md = format!(
        "# acdc / asciidoctor AST differential\n\nseeds {seed_from}..{} · agree {agreed} · asciidoctor warned {no_oracle} · acdc export refused {unexported} · differ {differ} · differing signatures {}\n\n",
        seed_from + seeds,
        findings.len()
    );
    for (signature, f) in findings {
        let status = ledger.get(signature).map_or("**NEW**".to_string(), |why| format!("ledgered: {why}"));
        let _ = write!(
            md,
            "## {signature}\n\n{status} · {} seeds · first seed {}\n\n```adoc\n{}```\n\n{}\n\n",
            f.count, f.seed, f.minimal, f.verdict_text
        );
    }
    md
}

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_generated() {
    let seed_from = env_u64("ADOC_DIFF_SEED_FROM", 1);
    let seeds = env_u64("ADOC_DIFF_SEEDS", 200);
    let ledger = ledger();
    let (findings, agreed, no_oracle, unexported) = survey(&diff_document(), judge, seed_from, seeds);
    let md = report(seed_from, seeds, &findings, (agreed, no_oracle, unexported), &ledger);
    if let Ok(path) = std::env::var("ADOC_DIFF_REPORT") {
        std::fs::write(&path, &md).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
    println!("{md}");
    let new: Vec<&String> = findings.keys().filter(|s| !ledger.contains_key(*s)).collect();
    assert!(new.is_empty(), "{} differences no ledger entry names:\n{}", new.len(), new.iter().map(|s| format!("  {s}")).collect::<Vec<_>>().join("\n"));
}

/// Asciidoctor's own table inputs (`tests/fixtures/asciidoctor-tables`, from its
/// `tables_test.rb`), judged as the generated tables are.
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_table_corpus() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/asciidoctor-tables");
    let mut files: Vec<_> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("{}: {e}", dir.display()))
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "adoc"))
        .collect();
    files.sort();
    assert!(files.len() >= 100, "{}: {} inputs, the corpus is incomplete", dir.display(), files.len());
    let mut asciidoctor = Asciidoctor::spawn();
    let ledger = ledger();
    let mut md = String::from("# acdc / asciidoctor table differential — asciidoctor's table inputs\n\n");
    let (mut agreed, mut no_oracle, mut new) = (0, 0, Vec::new());
    for path in &files {
        let src = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let verdict = judge_table(&mut asciidoctor, &src);
        match verdict_signature(&verdict) {
            None if matches!(verdict, Verdict::NoOracle) => no_oracle += 1,
            None => agreed += 1,
            Some(signature) => {
                let known = ledger.contains_key(&signature);
                let _ = write!(md, "## {name}\n\n{} · {signature}\n\n```adoc\n{src}```\n\n{}\n\n", if known { "ledgered" } else { "**NEW**" }, describe(&verdict));
                if !known {
                    new.push(format!("{name}: {signature}"));
                }
            }
        }
    }
    let _ = write!(md, "\ninputs {} · agree {agreed} · asciidoctor warned {no_oracle} · differ {}\n", files.len(), files.len() - agreed - no_oracle);
    if let Ok(path) = std::env::var("ADOC_DIFF_REPORT") {
        std::fs::write(&path, &md).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
    println!("{md}");
    assert!(new.is_empty(), "{} inputs differ with no ledger entry:\n{}", new.len(), new.join("\n"));
}

/// Tables over the whole cell grammar: structure, spans, effective styles and
/// alignments, and every cell's located source text, against asciidoctor.
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_tables() {
    let seed_from = env_u64("ADOC_DIFF_SEED_FROM", 1);
    let seeds = env_u64("ADOC_DIFF_SEEDS", 500);
    let ledger = ledger();
    let (findings, agreed, no_oracle, unexported) = survey(&table_diff_document(), judge_table, seed_from, seeds);
    let md = report(seed_from, seeds, &findings, (agreed, no_oracle, unexported), &ledger);
    if let Ok(path) = std::env::var("ADOC_DIFF_REPORT") {
        std::fs::write(&path, &md).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
    println!("{md}");
    let new: Vec<&String> = findings.keys().filter(|s| !ledger.contains_key(*s)).collect();
    assert!(new.is_empty(), "{} differences no ledger entry names:\n{}", new.len(), new.iter().map(|s| format!("  {s}")).collect::<Vec<_>>().join("\n"));
}

/// A blank cell wherever a row can hold one — between cells, last on a line with and without
/// blanks after its separator, first on a line, after a specifier, in CSV / TSV / DSV and under a
/// custom separator — located right after the byte that opens it and read as asciidoctor reads it.
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_blank_cells() {
    let cases = [
        "|===\n|a |  |b\n|===\n",
        "|===\n|a |b |   \n|===\n",
        "|===\n|a |b |\n|===\n",
        "|===\n|a |b |\t\n|===\n",
        "|===\r\n|a |b |\r\n|c ||d\r\n|===\r\n",
        "|===\r\n|a |b |  \r\n|c |d |e\r\n|===\r\n",
        "[cols=\"3*\"]\n|===\n|  |a |b\n|===\n",
        "[cols=\"3*\"]\n|===\n|a 2+|   \n|===\n",
        "[cols=\"3*\"]\n|===\n|a 2+|\n|===\n",
        "[cols=\"2*\"]\n|===\n| \n| x\n|===\n",
        "[cols=\"2*\"]\n|===\n|x\n|   \n|===\n",
        "[cols=\"2*\"]\n|===\n|a |   \n|b |c\n|===\n",
        "[cols=\"2*\"]\n|===\n|a |\n|b |c\n|===\n",
        "[cols=\"2*\"]\n|===\n|a |  \n\n|b |c\n|===\n",
        "[cols=\"2*\"]\n|===\n|a\n|   \n|b\n|c\n|===\n",
        "[cols=\"3*\"]\n|===\n|a 2+|  \n|b |c |d\n|===\n",
        "[format=csv]\n|===\na,,b\n,c,\n|===\n",
        "[format=csv]\n|===\na,\"\",b\n|===\n",
        "[format=csv]\n|===\na,  ,b\nc,d,  \n|===\n",
        "[format=tsv]\n|===\na\t\tb\nc\t\td\n|===\n",
        "[format=dsv]\n|===\na::b\n:c:\n|===\n",
        "[separator=!]\n|===\n!a !  !b\n!c !d !   \n|===\n",
    ];
    let mut asciidoctor = Asciidoctor::spawn();
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|src| {
            let verdict = judge_table(&mut asciidoctor, src);
            match verdict {
                Verdict::NoOracle => Some(format!("{src:?}: asciidoctor warned — not a case")),
                _ => verdict_signature(&verdict).map(|s| format!("{src:?}: {s}")),
            }
        })
        .collect();
    assert!(wrong.is_empty(), "{} of {} blank-cell tables differ:\n{}", wrong.len(), cases.len(), wrong.join("\n"));
}

/// The tables of `tests/fixtures/csv-quoted-blanks.json`, which the page's table writer also
/// writes over: CSV and TSV quoted fields with blanks before, after or around them.
pub(super) fn csv_quoted_blank_tables() -> Vec<String> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/csv-quoted-blanks.json");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let spec: serde_json::Value = serde_json::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let strings = |v: &serde_json::Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect() };
    let rows: Vec<Vec<String>> = spec["rows"].as_array().into_iter().flatten().map(strings).collect();
    let (head, foot) = (spec["head"].as_str().unwrap_or_default(), spec["foot"].as_str().unwrap_or_default());
    let mut tables = Vec::new();
    for (format, sep) in spec["formats"].as_object().into_iter().flatten() {
        let sep = sep.as_str().unwrap_or_default();
        for blank in strings(&spec["blanks"]) {
            if blank.contains(sep) {
                continue;
            }
            for place in spec["places"].as_array().into_iter().flatten() {
                let [l, r] = [0, 1].map(|i| place[i].as_str().unwrap_or_default().replace("{B}", &blank));
                let fill = |s: &str| s.replace("{F}", format).replace("{S}", sep).replace("{L}", &l).replace("{R}", &r);
                let body: String = rows.iter().map(|row| format!("{}\n", row.iter().map(|f| fill(f)).collect::<Vec<_>>().join(sep))).collect();
                tables.push(format!("{}{body}{}", fill(head), fill(foot)));
            }
        }
    }
    tables
}

/// A quoted CSV / TSV field with blanks around it reads as asciidoctor reads it: one field,
/// unquoted (`csv_quoted_blank_tables`).
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_csv_quoted_blanks() {
    let cases = csv_quoted_blank_tables();
    assert!(cases.len() >= 30, "fixture control: {} tables", cases.len());
    let mut asciidoctor = Asciidoctor::spawn();
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|src| {
            let verdict = judge_table(&mut asciidoctor, src);
            match verdict {
                Verdict::NoOracle => Some(format!("{src:?}: asciidoctor warned — not a case")),
                _ => verdict_signature(&verdict).map(|s| format!("{src:?}: {s}")),
            }
        })
        .collect();
    assert!(wrong.is_empty(), "{} of {} tables differ:\n{}", wrong.len(), cases.len(), wrong.join("\n"));
}

/// A line comment wherever a table body can hold one — after a blank line or directly after a
/// cell, commenting out whole cells (`//|x`), inside a cell's text, several in a row, first and
/// last in the body, in an `a` cell, in CSV / TSV / DSV and under a custom separator — and `///`,
/// which is no comment: asciidoctor drops every comment line before it reads the table
/// (`read_lines_until` `skip_line_comments`).
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_line_comments() {
    let cases = [
        "|===\n|a |b\n\n|x\n|y\n\n//|p\n//|q\n\n|c\n|d\n|===\n",
        "|===\n|a |b\n\n|x\n|y\n//|p\n//|q\n|c\n|d\n|===\n",
        "|===\n|a\n|b\n// note\n|c\n|d\n|===\n",
        "|===\n|a\n|b\n//\n\n|c\n|d\n|===\n",
        "|===\n|one\ntwo\n// gone\nthree |b\n|===\n",
        "|===\n|one\n\n// gone\n\nthree |b\n|===\n",
        "|===\n// first\n|a |b\n|c |d\n// last\n|===\n",
        "|===\n|a |b\n\n//|x |y\n\n|c |d\n|===\n",
        "|===\n|a |b\n/// kept\n|c |d\n|===\n",
        "[cols=\"5*\"]\n|===\n|h1 |h2 |h3 |h4 |h5\n\n|a\n|b\n|c\n|d\n|e +\nmore\n\n//|f\n//|g\n//|h\n//|i\n//|j\n\n|k\n|l\n|m\n|n\n|o\n|===\n",
        "|===\na|first\n\n// gone\n\nsecond |b\n|===\n",
        "[cols=\"a\"]\n|===\n|* Cell item\n+\n// Cell comment.\nCell paragraph.\n|===\n",
        "[cols=\"a\"]\n|===\n|* one\n* two\n\n//-\n\n. three\n|===\n",
        "[format=csv]\n|===\na,b\n// gone\nc,d\n|===\n",
        "[format=csv]\n|===\na,\"x\n// gone\ny\"\nc,d\n|===\n",
        "[format=tsv]\n|===\na\tb\n// gone\nc\td\n|===\n",
        "[format=dsv]\n|===\na:b\n// gone\nc:d\n|===\n",
        "[separator=!]\n|===\n!a !b\n\n//!x !y\n\n!c !d\n|===\n",
    ];
    let mut asciidoctor = Asciidoctor::spawn();
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|src| {
            let verdict = judge_table(&mut asciidoctor, src);
            match verdict {
                Verdict::NoOracle => Some(format!("{src:?}: asciidoctor warned — not a case")),
                _ => verdict_signature(&verdict).map(|s| format!("{src:?}: {s}")),
            }
        })
        .collect();
    assert!(wrong.is_empty(), "{} of {} comment-line tables differ:\n{}", wrong.len(), cases.len(), wrong.join("\n"));
}

/// Every way a `cols` value is written — a count, a count with a leading zero (a width), a
/// repeat, alignments, `~`, percentages, a style asciidoctor does not know, blanks, `;` —
/// read to the widths asciidoctor gives the columns.
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_cols_values() {
    let body3 = "|===\n|A |B |C\n\n|1 |2 |3\n|===\n";
    let body2 = "|===\n|a |b\n|===\n";
    let cases = [
        format!("[cols=0]\n{body3}"),
        format!("[cols=3]\n{body3}"),
        format!("[cols=03]\n{body3}"),
        format!("[cols=\"1z,2\"]\n{body2}"),
        format!("[cols=\"1,2\"]\n{body2}"),
        format!("[cols=\"3*\"]\n{body3}"),
        format!("[cols=\"2*>,1\"]\n{body3}"),
        format!("[cols=\"~,2\"]\n{body2}"),
        format!("[cols=\"25%,75%\"]\n{body2}"),
        format!("[cols=\"1, 2\"]\n{body2}"),
        format!("[cols=\"1;2\"]\n{body2}"),
        format!("[cols=\"^.>3e,1\"]\n{body2}"),
        format!("[cols=\"2*1\"]\n{body2}"),
        format!("[cols=\"\"]\n{body2}"),
        format!("[cols=\"010,1\"]\n{body2}"),
    ];
    let mut asciidoctor = Asciidoctor::spawn();
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|src| {
            let verdict = judge_table(&mut asciidoctor, src);
            match verdict {
                Verdict::NoOracle => Some(format!("{src:?}: asciidoctor warned — not a case")),
                _ => verdict_signature(&verdict).map(|s| format!("{src:?}: {s}")),
            }
        })
        .collect();
    assert!(wrong.is_empty(), "{} of {} cols values differ:\n{}", wrong.len(), cases.len(), wrong.join("\n"));
}

/// Every string in a tree but node names, depth first: text, keys, menu items, labels.
fn texts(node: &Value, out: &mut String) {
    match node {
        Value::Object(m) => {
            for (key, value) in m {
                match value {
                    Value::String(s) if key != "name" && key != "type" => {
                        out.push_str(s);
                        out.push(' ');
                    }
                    other => texts(other, out),
                }
            }
        }
        Value::String(s) => {
            out.push_str(s);
            out.push(' ');
        }
        Value::Array(items) => items.iter().for_each(|item| texts(item, out)),
        _ => {}
    }
}

fn keeps(asg: &Value, words: &[&str]) -> bool {
    let mut all = String::new();
    texts(asg, &mut all);
    words.iter().all(|word| all.contains(word))
}

/// Inline macros holding a plain `[..]` or another macro in their brackets, read as
/// Asciidoctor reads them, except a macro inside that Asciidoctor substitutes after the
/// outer one (`macro_rank`): there its `]` closes the outer macro and the words after it
/// are lost or move, where acdc keeps every word and the outer macro does not end at the
/// inner `]` (user decision 2026-11-29, DECISIONS 211).
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_macro_brackets() {
    let seed_from = env_u64("ADOC_DIFF_SEED_FROM", 1);
    let seeds = env_u64("ADOC_DIFF_SEEDS", 500);
    let ledger = ledger();
    let strategy = macro_bracket_document();
    let mut asciidoctor = Asciidoctor::spawn();
    let mut red: BTreeMap<String, String> = BTreeMap::new();
    let (mut agreed, mut no_oracle, mut unexported, mut nested_kept) = (0, 0, 0, 0);
    for seed in seed_from..seed_from + seeds {
        let (src, inner, words) = seeded_tree(&strategy, seed).current();
        let ours = match acdc(&src) {
            AcdcRead::Read(asg) => asg,
            AcdcRead::ParseError(e) => {
                red.entry(format!("acdc failed: {e}")).or_insert(src);
                continue;
            }
            AcdcRead::Unexported(_) => {
                unexported += 1;
                continue;
            }
        };
        let outer = src.split("\nx ").nth(1).and_then(|line| line.split('[').next()).unwrap_or("").to_string();
        let shape = inner.map_or_else(|| format!("plain brackets inside {outer}["), |opener| format!("{opener} inside {outer}["));
        if inner.is_some() && !keeps(&ours, &words) {
            red.entry(format!("{shape}: a word around it is lost")).or_insert(src);
            continue;
        }
        // Substituted after the outer macro, an inner one's `]` closes it in Asciidoctor.
        // `[[id]]` keeps Asciidoctor's reading on both sides of the outer macro.
        let later = inner
            .and_then(|opener| macro_rank(opener.trim_end_matches('[')))
            .zip(outer_rank(&outer))
            .is_some_and(|(inner, outer)| inner > outer);
        if later {
            let mut text = String::new();
            texts(&ours, &mut text);
            if text.contains(&format!("{}]", words[1])) {
                // The outer close shows as text: the outer macro ended at an inner one's `]`.
                red.entry(format!("{shape}: an inner `]` closed the outer macro")).or_insert(src);
            } else {
                nested_kept += 1;
            }
            continue;
        }
        let oracle = match asciidoctor.read(&src) {
            Oracle::Read(asg) => asg,
            Oracle::NoReading => {
                no_oracle += 1;
                continue;
            }
        };
        match first_difference("", &canonical(&ours), &canonical(&oracle)) {
            None => agreed += 1,
            Some(d) if ledger.contains_key(&d.signature()) => agreed += 1,
            Some(d) => {
                red.entry(format!("{shape}: {}", d.signature())).or_insert(src);
            }
        }
    }
    let mut md = format!(
        "# acdc / asciidoctor macro bracket differential\n\nseeds {seed_from}..{} · agree {agreed} · asciidoctor warned {no_oracle} · acdc export refused {unexported} · a later macro inside kept its brackets and every word {nested_kept} · red {}\n\n",
        seed_from + seeds,
        red.len()
    );
    for (signature, src) in &red {
        let _ = write!(md, "## {signature}\n\n```adoc\n{src}```\n\n");
    }
    if let Ok(path) = std::env::var("ADOC_DIFF_REPORT") {
        std::fs::write(&path, &md).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
    println!("{md}");
    assert!(red.is_empty(), "{} macro bracket readings differ:\n{}", red.len(), red.keys().map(|s| format!("  {s}")).collect::<Vec<_>>().join("\n"));
}

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_fixtures() {
    let mut asciidoctor = Asciidoctor::spawn();
    let ledger = ledger();
    let files = fixture_sources();
    let mut new = Vec::new();
    let mut md = String::from("# acdc / asciidoctor AST differential — fixtures\n\n");
    let (mut agreed, mut no_oracle, mut unexported) = (0, 0, 0);
    for (name, src) in &files {
        let verdict = judge(&mut asciidoctor, src);
        unexported += usize::from(matches!(verdict, Verdict::AcdcUnexported(_)));
        match verdict_signature(&verdict) {
            None if matches!(verdict, Verdict::NoOracle) => no_oracle += 1,
            None => agreed += 1,
            Some(signature) => {
                // An entry may name the fixture (`<file>: <signature>`) so it excuses that file only.
                let scoped = format!("{name}: {signature}");
                let known = ledger.contains_key(&signature) || ledger.contains_key(&scoped);
                let status = if known { "ledgered" } else { "**NEW**" };
                let _ = write!(md, "## {name}\n\n{status} · {signature}\n\n{}\n\n", describe(&verdict));
                if !known {
                    new.push(scoped);
                }
            }
        }
    }
    let _ = write!(
        md,
        "\nagree {agreed} · asciidoctor warned {no_oracle} · acdc export refused {unexported} · differ {}\n",
        files.len() - agreed - no_oracle - unexported
    );
    if let Ok(path) = std::env::var("ADOC_DIFF_REPORT") {
        std::fs::write(&path, &md).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
    println!("{md}");
    assert!(new.is_empty(), "{} fixtures differ with no ledger entry:\n{}", new.len(), new.join("\n"));
}

/// Where Asciidoctor 2.0.26 takes a counter's value: while parsing (the sites below, each
/// condition on both sides), or while converting, in the html5 converter's order (each block
/// kind with a counter in its title and in its content). A row with a reason is a known
/// difference the user accepted; every other row must read as Asciidoctor reads it.
/// DECISIONS 402: Asciidoctor's lazy reader takes a directive's counters in whichever pass
/// reaches its line (the header pass peeks past the header); acdc's preprocessor takes them
/// once, in the parse pass, before the parse.
const DIRECTIVE_PASS: Option<&str> = Some("DECISIONS 402: an ifeval's counters count once, in the parse pass");

const COUNTER_CASES: &[(&str, &str, Option<&str>)] = &[
    ("header entry", "= T\n:x: {counter:n}\n\n{x} {counter:n}\n", None),
    ("body entry", "p\n\n:x: {counter:n}\n\n{x} {counter:n}\n", None),
    ("document title", "= T {counter:n}\n\np {counter:n}\n", None),
    ("doctitle entry", ":doctitle: D {counter:n}\n\np {counter:n}\n", None),
    ("block attribute list", "[title=\"T {counter:n}\"]\np {counter:n}\n", None),
    ("block macro target", "image::i{counter:n}.png[]\n\np {counter:n}\n", None),
    ("section title, generated id", "== S {counter:n}\n\np {counter:n}\n", None),
    ("section title, own id", "[[s]]\n== S {counter:n}\n\np {counter:n}\n", None),
    ("section title, no sectids, own id", ":sectids!:\n\n[[s]]\n== S {counter:n}\n\np {counter:n}\n", None),
    ("section title, no sectids, no id", ":sectids!:\n\n== S {counter:n}\n\np {counter:n}\n", None),
    ("discrete title, generated id", "[discrete]\n== D {counter:n}\n\np {counter:n}\n", None),
    ("discrete title, own id", "[discrete#d]\n== D {counter:n}\n\np {counter:n}\n", None),
    ("discrete title, no sectids, no id", ":sectids!:\n\n[discrete]\n== D {counter:n}\n\np {counter:n}\n", None),
    ("block title, own id", "[#b]\n.T {counter:n}\np {counter:n}\n", None),
    ("block title, no id", ".T {counter:n}\np {counter:n}\n", None),
    ("block anchor reftext", "[[a,R {counter:n}]]\np {counter:n}\n\n<<a>>\n", None),
    ("inline anchor reftext", "p [[a,R {counter:n}]] x {counter:n}\n\n<<a>>\n", None),
    ("ifeval expression", "ifeval::[{counter:n} == 1]\nyes\nendif::[]\n\np {counter:n}\n", DIRECTIVE_PASS),
    ("ifeval after a paragraph", "p {counter:n}\n\nifeval::[{counter:n} == 1]\nyes\nendif::[]\n\nq {counter:n}\n", None),
    ("ifeval after a body entry", ":x: {counter:n}\n\nifeval::[{counter:n} == 2]\nyes\nendif::[]\n\np {counter:n} {x}\n", DIRECTIVE_PASS),
    ("ifeval after a header entry", "= T\n:x: {counter:n}\n\nifeval::[{counter:n} == 2]\nyes\nendif::[]\n\np {counter:n}\n", DIRECTIVE_PASS),
    ("ifeval before a body entry", "ifeval::[{counter:n} == 1]\nyes\nendif::[]\n\n:x: {counter:n}\n\np {x}\n", None),
    ("ifeval in the header", "= T\nifeval::[{counter:n} == 1]\n:y: yes\nendif::[]\n\np {y} {counter:n}\n", DIRECTIVE_PASS),
    ("ifeval false", "ifeval::[{counter:n} == 5]\nno\nendif::[]\n\np {counter:n}\n", DIRECTIVE_PASS),
    ("two ifevals", "ifeval::[{counter:n} == 1]\na\nendif::[]\n\nifeval::[{counter:n} == 2]\nb\nendif::[]\n\np {counter:n}\n", DIRECTIVE_PASS),
    ("ifeval with a block attribute list after", "ifeval::[{counter:n} == 1]\nyes\nendif::[]\n\n[title=\"T {counter:n}\"]\np {counter:n}\n", DIRECTIVE_PASS),
    ("title, one counter, then a section id", "= T {counter:n}\n\n== S {counter:n}\n\np\n", None),
    ("title, two counters, then a section id", "= {counter:n} {counter:n}\n\n== {counter:n} {n} ~site~\n\np\n", None),
    ("title, one counter, then a section with its own id", "= T {counter:n}\n\n[[s]]\n== S {counter:n}\n\np {counter:n}\n", None),
    ("title, two counters, then a section with its own id", "= {counter:n} {counter:n}\n\n[[s]]\n== S {counter:n}\n\np {counter:n}\n", None),
    ("title, one counter, then a block title", "= T {counter:n}\n\n.B {counter:n}\np {counter:n}\n", None),
    ("title, two counters, then a block title", "= {counter:n} {counter:n}\n\n.B {counter:n}\np {counter:n}\n", None),
    ("title, two counters, then a paragraph", "= {counter:n} {counter:n}\n\np {counter:n}\n", None),
    ("title, one counter, then a reference", "= T {counter:n}\n\n== S {n}\n\np {n}\n", None),
    ("title, two counters, then a reference", "= {counter:n} {counter:n}\n\n== S {n}\n\np {n} {counter:n}\n", None),
    ("id shorthand with a counter", "[#b{counter:n}]\np {counter:n}\n", None),
    ("id shorthand with an attribute reference", ":x: q\n\n[#b{x}]\np {counter:n}\n", None),
    ("id shorthand with a counter after a paragraph", "p\n\n[#b{counter:n}]\nq {counter:n}\n", None),
    ("block anchor with a counter", "[[b{counter:n}]]\np {counter:n}\n", None),
    ("anchor macro with a counter", "p anchor:a{counter:n}[]x {counter:n}\n", None),
    ("inline anchor with a counter", "p [[a{counter:n}]]x {counter:n}\n", None),
    ("inline anchor with a counter, the counter first", "p {counter:n} [[a{counter:n}]]x\n", None),
    ("cross reference to a later title", "<<s>> {counter:n}\n\n[[s]]\n== S {counter:n}\n\np {counter:n}\n", None),
    ("asciidoc cell", "|===\na|\n[#i]\n.T {counter:n}\n----\nx\n----\n\np {counter:n}\n| b {counter:n}\n|===\n\np {counter:n}\n", None),
    ("nested block, same offset as the title", "== {counter:n}\n\n====\n.. {counter:c:a} x\n====\n", None),
    ("nested blocks", "== {counter:n}\n\n****\n____\n{counter:n} x\n{counter:n} b\n____\n****\n", None),
    ("admonition", "[NOTE]\n.T {counter:n}\n====\nc {counter:n}\n====\n\np {counter:n}\n", None),
    ("sidebar", ".T {counter:n}\n****\nc {counter:n}\n****\n\np {counter:n}\n", None),
    ("example", ".T {counter:n}\n====\nc {counter:n}\n====\n\np {counter:n}\n", None),
    ("collapsible example", "[%collapsible]\n.T {counter:n}\n====\nc {counter:n}\n====\n\np {counter:n}\n", None),
    ("quote", "[quote]\n.T {counter:n}\n____\nc {counter:n}\n____\n\np {counter:n}\n", None),
    ("verse", "[verse]\n.T {counter:n}\n____\nc {counter:n}\n____\n\np {counter:n}\n", None),
    ("listing", "[subs=attributes+]\n.T {counter:n}\n----\nc {counter:n}\n----\n\np {counter:n}\n", None),
    ("listing, quoted subs", "[subs=\"attributes+\"]\n.T {counter:n}\n----\nc {counter:n}\n----\n\np {counter:n}\n", None),
    ("literal", "[subs=attributes+]\n.T {counter:n}\n....\nc {counter:n}\n....\n\np {counter:n}\n", None),
    ("open", ".T {counter:n}\n--\nc {counter:n}\n--\n\np {counter:n}\n", None),
    ("ordered list", ".T {counter:n}\n. a {counter:n}\n+\nb {counter:n}\n. c {counter:n}\n\np {counter:n}\n", None),
    ("unordered list", ".T {counter:n}\n* a {counter:n}\n+\nb {counter:n}\n* c {counter:n}\n\np {counter:n}\n", None),
    ("description list", ".T {counter:n}\nt {counter:n}:: d {counter:n}\n+\ne {counter:n}\n\np {counter:n}\n", None),
    ("table", ".T {counter:n}\n[%header%footer]\n|===\n|h {counter:n}\n|b {counter:n}\n|f {counter:n}\n|===\n\np {counter:n}\n", None),
    ("image title", ".T {counter:n}\nimage::x.png[]\n\np {counter:n}\n", None),
    ("footnote", "a footnote:[F {counter:n}] b {counter:n}\n\nc {counter:n}\n", None),
    (
        "table of contents",
        ":toc:\n:sectids!:\n\np {counter:n}\n\n== S {counter:n}\n\nq {counter:n}\n",
        Some("DECISIONS 364: the outline converts section titles before the body; acdc takes them in document order"),
    ),
];

/// Where the document title comes from (DECISIONS 368): with and without a `= Title`
/// line, a `:doctitle:` entry above it, in the header, in the body or nowhere, with
/// attribute references and markup (asciidoctor parser.rb:126-187).
const DOCTITLE_CASES: &[&str] = &[
    "= T\n\np\n",
    ":doctitle: D\n\np\n",
    ":doctitle: D\n\n== S\n\np\n",
    "= T\n:doctitle: D\n\np\n",
    "= T\n:doctitle: T\n\np\n",
    ":doctitle: D\n= T\n\np\n",
    "= T\n\n:doctitle: D\n\np\n",
    "p\n\n:doctitle: D\n\nq\n",
    "== S\n\np\n",
    ":product: Glyph\n:doctitle: {product} Guide\n\np\n",
    "= {product}\n:product: Glyph\n\np\n",
    "= T\n:product: Glyph\n:doctitle: {product} Guide\n\np\n",
    ":doctitle: *Bold* D\n\np\n",
    ":doctitle!:\n\np\n",
    "= T\n:doctitle!:\n\np\n",
    "= T\nA Author\n:doctitle: D\n\np\n",
    "= T\n\np {doctitle}\n",
    "= T *B*\n\np {doctitle}\n",
    ":doctitle: D\n\np {doctitle}\n",
    "= T\n:doctitle!:\n\np {doctitle}\n",
    "= T\n:doctitle: D\n\np {doctitle}\n",
];

/// Which ids an anchor takes, block `[[id]]`, inline `[[id]]` and `anchor:id[]`
/// (Asciidoctor `[\p{Alpha}_:][\p{Word}\-:.]*`, rx.rb:164 and :443).
const ANCHOR_ID_CASES: &[&str] = &[
    "[[a]]\np\n",
    "[[1a]]\np\n",
    "[[-a]]\np\n",
    "[[_a]]\np\n",
    "[[:a]]\np\n",
    "[[a.b-c:d]]\np\n",
    "[[a/b]]\np\n",
    "[[a$b]]\np\n",
    "[[é]]\np\n",
    "[[a\u{301}]]\np\n",
    "[[a\u{200d}b]]\np\n",
    ":x: y\n\n[[a{x}]]\np\n",
    "[[a,Ref]]\np\n",
    "[[1a,Ref]]\np\n",
    "p [[a]]x\n",
    "p [[1a]]x\n",
    "p [[a/b]]x\n",
    "p [[é]]x\n",
    "p [[a,Ref]]x\n",
    "p anchor:a[]x\n",
    "p anchor:1a[]x\n",
    "p anchor:a/b[]x\n",
    "p anchor:é[Ref]x\n",
    "p anchor:a\u{200d}b[]x\n",
    "p anchor:topic🚀[]x\n",
    "[[topic🚀]]\np\n",
    "p [[topic🚀]]x\n",
];

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_anchor_ids() {
    differ_table("anchor id", ANCHOR_ID_CASES);
}

/// The text an xref to an anchor shows, and an anchor id spelled with a no-break space.
const ANCHOR_XREF_TEXT_CASES: &[&str] = &[
    ":p: doc\n:s: Introduction\n\n[[{p}-intro,{s} Section]]\n== Introduction\n\nSee <<doc-intro>>.\n",
    "anchor::colon[Colon]anchor:_under[Underscore]Targets.\n\n<<_under>>\n",
    "anchor:under[Underscore]Targets.\n\n<<under>>\n",
    "anchor:quoted[\"Quoted\"]x\n\n<<quoted>>\n",
    "anchor:open[Open [ bracket]x\n\n<<open>>\n",
    "anchor:bad\u{a0}id[Nonbreaking space]Remain literal.\n",
];

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_anchor_xref_text() {
    differ_table("anchor xref text", ANCHOR_XREF_TEXT_CASES);
}

const BLANK_PARAGRAPH: Option<&str> = Some(
    "acdc keeps no content for a paragraph that is only spaces once expanded (f25af970); Asciidoctor keeps the spaces, which draw nothing",
);

/// A paragraph that is only a space, a no-break space or nothing once expanded.
const BLANK_EXPANSION_CASES: &[(&str, &str, Option<&str>)] = &[
    ("one space", ":empty:\n\n{sp}\n\nAfter.\n", BLANK_PARAGRAPH),
    ("two spaces", ":empty:\n\n{sp}{sp}\n\nAfter.\n", BLANK_PARAGRAPH),
    ("no-break space", ":empty:\n\n{nbsp}\n\nAfter.\n", None),
    ("empty", ":empty:\n\n{empty}\n\nAfter.\n", None),
    ("no-break space between words", "a {nbsp} b\n", None),
];

const QUOTE_HOLDS_BRACKET: Option<&str> = Some(
    "DECISIONS 211: Asciidoctor substitutes quotes before macros, then closes the macro at a `]` inside the quoted text or its attribute list and leaves crossed tags; acdc keeps what the user wrote",
);

/// Quoted text inside a macro's brackets, holding a `]` in its text or its attribute list.
const QUOTE_IN_MACRO_CASES: &[(&str, &str, Option<&str>)] = &[
    ("footnote, unconstrained with an id", "p footnote:[[#outer]##é [#target]~text~##] tail.\n", QUOTE_HOLDS_BRACKET),
    ("link, code holding a link", "p https://a.b/x[Before `https://a.b/y[Code]` after] tail.\n", QUOTE_HOLDS_BRACKET),
    ("link, strong holding a bracket", "p link:https://a.b/x[Before *c]d* after] tail.\n", QUOTE_HOLDS_BRACKET),
    ("xref, mark with an id", "p xref:t[Before [#q]##cd## after] tail.\n", QUOTE_HOLDS_BRACKET),
    ("link, quote without a bracket", "p link:https://a.b/x[Before *cd* after] tail.\n", None),
];

/// Section kinds and the numbers drawn before titles (Glyph DECISIONS 446): every section style
/// × numbering off / on / `all`, in an article and in a book, then parts, appendix letters,
/// number levels and a special section nested in a numbered one.
fn section_numbering_cases() -> Vec<String> {
    let styles = [
        None,
        Some("preface"),
        Some("abstract"),
        Some("dedication"),
        Some("colophon"),
        Some("appendix"),
        Some("glossary"),
        Some("bibliography"),
        Some("index"),
        Some("notes"),
    ];
    let mut cases = Vec::new();
    for doctype in ["article", "book"] {
        for numbering in ["", ":sectnums:\n", ":sectnums: all\n"] {
            for style in styles {
                let head = style.map(|s| format!("[{s}]\n")).unwrap_or_default();
                // Asciidoctor lets only an appendix, a preface or an abstract hold sections
                // (parser.rb:355-357, :386).
                let inner = if matches!(style, None | Some("preface" | "abstract" | "appendix")) {
                    "=== Styled inner\n\n"
                } else {
                    ""
                };
                cases.push(format!(
                    "= Doc\n:doctype: {doctype}\n{numbering}\n== Before\n\n=== Before inner\n\n{head}== Styled\n\n{inner}== After\n"
                ));
            }
        }
    }
    cases.extend(SECTION_NUMBERING_SHAPES.iter().map(|src| (*src).to_owned()));
    cases
}

const SECTION_NUMBERING_SHAPES: &[&str] = &[
    "= Doc\n:doctype: book\n:sectnums:\n:partnums:\n\n= Part one\n\n== Chapter\n\n=== Inner\n\n= Part two\n\n== Chapter two\n",
    "= Doc\n:doctype: book\n:sectnums:\n\n= Part one\n\n== Chapter\n\n= Part two\n\n== Chapter two\n",
    "= Doc\n:doctype: book\n:partnums:\n\n= Part one\n\n== Chapter\n",
    "= Doc\n:sectnums:\n:sectnumlevels: 1\n\n== One\n\n=== Inner\n",
    "= Doc\n:sectnums:\n:sectnumlevels: 4\n\n== One\n\n=== Two\n\n==== Three\n\n===== Four\n",
    "= Doc\n:sectnums:\n\n== Body\n\n[appendix]\n== First\n\n=== First inner\n\n[appendix]\n== Second\n\n=== Second inner\n",
    "= Doc\n:appendix-caption: Annex\n\n[appendix]\n== First\n\n[appendix]\n== Second\n",
    "= Doc\n:appendix-caption!:\n\n[appendix]\n== First\n",
    "= Doc\n:sectnums:\n\n== Body\n\n[glossary]\n=== Terms\n\n=== After terms\n",
    "= Doc\n:sectnums: all\n\n== Body\n\n[glossary]\n=== Terms\n",
    "= Doc\n:sectnums:\n\n== One\n\n:sectnums!:\n\n== Two\n\n:sectnums:\n\n== Three\n",
    "= Doc\n:doctype: book\n:sectnums:\n\n[appendix]\n== Lettered\n\n=== Inner\n",
    "= Doc\n:doctype: book\n:sectnums:\n\n[abstract]\n= Abstract at part level\n\n== Chapter\n",
    "= Doc\n:doctype: book\n:sectnums:\n\n== Chapter\n\n[abstract]\n=== Nested abstract\n",
    "= Doc\n:doctype: book\n:sectnums:\n\n[[sum]]\n[abstract]\n== Summary\n\n== Chapter\n\nSee <<sum>>.\n",
    // A special section written at part level is a level 1 section (parser.rb:1618).
    "= Doc\n:doctype: book\n:sectnums:\n\n[preface]\n= Preface\n\n= Part\n\n== Chapter\n",
    "= Doc\n:doctype: book\n:sectnums:\n\n= Part\n\n== Chapter\n\n[appendix]\n= Extra\n\n=== Inner\n",
    // A chapter or appendix takes its document-wide number when it closes (parser.rb:389).
    "= Doc\n:doctype: book\n:sectnums:\n\n== One\n\n=== Before\n\n[abstract]\n=== Nested\n\n== Two\n\n=== Inside two\n",
    "= Doc\n:sectnums:\n\n== Body\n\n[appendix]\n== Outer\n\n=== Plain\n\n[appendix]\n=== Inner\n\n=== Later\n\n[appendix]\n== Last\n",
    // A doctype set after the header is no doctype (Asciidoctor reads it from the header).
    "= Doc\n:description: d\n\n:doctype: book\n:sectnums:\n\n== Install\n\nSee <<_install>>.\n",
    "= Doc\n:description: d\n\n:doctype: book\n\n[abstract]\n== Summary\n\n== Body\n",
    // A manual page's Synopsis section is special, whatever its case (parser.rb:1623-1624).
    "= cmd(1)\n:doctype: manpage\n\n== NAME\n\ncmd - does things\n\n== SYNOPSIS\n\n*cmd* [_OPTION_]\n\n== DESCRIPTION\n\nText.\n",
    "= cmd(1)\n:doctype: manpage\n:sectnums:\n\n== NAME\n\ncmd - does things\n\n== Synopsis\n\n*cmd* [_OPTION_]\n\n== Description\n\nText.\n",
    "= cmd(1)\n:doctype: manpage\n:sectnums: all\n\n== NAME\n\ncmd - does things\n\n== synopsis\n\n*cmd*\n\n== Options\n\nText.\n",
];

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_section_numbering() {
    let cases = section_numbering_cases();
    let cases: Vec<&str> = cases.iter().map(String::as_str).collect();
    differ_table("section kind and number", &cases);
}

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_quote_in_macro() {
    differ_named_table("quoted text in macro brackets", QUOTE_IN_MACRO_CASES);
}

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_blank_expansions() {
    differ_named_table("blank expansion", BLANK_EXPANSION_CASES);
}

/// The sources Glyph's AsciiDoc extensions read (AsciiDoc extensions plan, D891): acdc reads each
/// as Asciidoctor does, so none is a known difference here. What Glyph does above the tree is its
/// renderer's, each a registered L2a difference:
/// - `task::<id>[]` / `task:<id>[]` drawn as a global task from paragraph text (D905, D938, D1167;
///   web `syntax/glyph/task-macro.ts`, glyph-core `parser/asciidoc.rs` `task_macros`);
/// - an unpaired `#tag` in text drawn as a tag, a paired `#…#` left a highlight (D905; web
///   `syntax/glyph/tag.ts` `tagsIn`);
/// - `[source,dataview]` / `[source,dataviewjs]` / `[source,query]` drawn as the query's result
///   (D907; web `renderer/adoc-compose.ts` `drawCode`);
/// - the opening `---` block read as front matter: Glyph passes `skip-front-matter`, which
///   Asciidoctor takes from its API only (D937; web `renderer/asciidoc.ts`), so the case below
///   reads the document without it, as both do by default.
const GLYPH_EXTENSION_CASES: &[(&str, &str, Option<&str>)] = &[
    ("a task macro alone", "task::abc12[]\n", None),
    ("a task macro in a sentence", "See task:abc12[] today.\n", None),
    ("a task macro in a checklist item", "* [ ] task::abc12[]\n* [x] task:xy-9[]\n", None),
    ("a task macro in a heading", "== Plan task:abc12[]\n\np\n", None),
    ("tags and a highlight", "#a# #b and #c #d#\n", None),
    ("a tag in a list and a quote", "* #todo item\n\n____\nquoted #tag\n____\n", None),
    ("a dataview listing", "[source,dataview]\n----\nLIST FROM #x\n----\n", None),
    ("a dataviewjs listing", "[source,dataviewjs]\n----\ndv.list([1])\n----\n", None),
    ("a query listing", "[source,query]\n----\ntag:#x\n----\n", None),
    ("a mermaid literal", "[mermaid]\n....\ngraph TD\nA-->B\n....\n", None),
    ("a mermaid listing", "[mermaid]\n----\ngraph TD\nA-->B\n----\n", None),
    ("a vega-lite listing", "[vegalite]\n----\n{\"mark\": \"point\"}\n----\n", None),
    ("a graphviz literal", "[graphviz]\n....\ndigraph { a -> b }\n....\n", None),
    ("a d2 listing", "[d2]\n----\na -> b\n----\n", None),
    ("a style drawn as its source", "[plantuml]\n----\nA -> B\n----\n", None),
    ("document attributes as fields", "= Doc\n:status: draft\n:tags: a, b\n\n:owner: Ana\n\nBody.\n", None),
    ("an opening --- block without skip-front-matter", "---\nstatus: draft\n---\n= Doc\n\nBody.\n", None),
];

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_glyph_extensions() {
    differ_named_table("Glyph extension source", GLYPH_EXTENSION_CASES);
}

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_doctitle() {
    differ_table("document title", DOCTITLE_CASES);
}

/// Whether a heading has an id (DECISIONS 365): section and discrete headings, with
/// `sectids` on, off and switched midway, with and without an id of their own.
const SECTIDS_CASES: &[&str] = &[
    "== S\n\np\n",
    "[[s]]\n== S\n\np\n",
    "== S [[s]]\n\np\n",
    ":sectids!:\n\n== S\n\np\n",
    ":sectids!:\n\n[[s]]\n== S\n\np\n",
    ":sectids!:\n\n[#s]\n== S\n\np\n",
    "== A\n\n:sectids!:\n\n== B\n\n:sectids:\n\n== C\n",
    "[discrete]\n== D\n\np\n",
    ":sectids!:\n\n[discrete]\n== D\n\np\n",
    ":sectids!:\n\n[discrete#d]\n== D\n\np\n",
    "= T\n:sectids!:\n\n== S\n\n=== U\n",
    "== A\n\n:sectids!:\n\n[discrete]\n== D\n\n:sectids:\n\n[discrete]\n== E\n",
];

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_sectids() {
    differ_table("heading id", SECTIDS_CASES);
}

/// Each case judged against Asciidoctor; the table is written to `ADOC_DIFF_REPORT`.
fn differ_table(what: &str, cases: &[&str]) {
    let mut asciidoctor = Asciidoctor::spawn();
    let mut red = Vec::new();
    let mut md = format!("# acdc / asciidoctor {what} differential\n\n");
    for src in cases {
        let verdict = judge(&mut asciidoctor, src);
        if !matches!(verdict, Verdict::Agree) {
            red.push(*src);
        }
        let status = if matches!(verdict, Verdict::Agree) { "agree" } else { "**RED**" };
        let _ = write!(md, "## {status}\n\n```adoc\n{src}```\n\n{}\n\n", describe(&verdict));
    }
    let _ = write!(md, "cases {} · red {}\n", cases.len(), red.len());
    if let Ok(path) = std::env::var("ADOC_DIFF_REPORT") {
        std::fs::write(&path, &md).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
    println!("{md}");
    assert!(red.is_empty(), "{} of {} {what} cases differ from Asciidoctor", red.len(), cases.len());
}

/// Header attribute entries, each under `= T` and before a body paragraph: the value each of
/// `a`, `b`, `c` holds once the document is read (Glyph DECISIONS 76, class 10).
const HEADER_VALUE_CASES: &[(&str, &str)] = &[
    ("set", ":a: one\n"),
    ("empty value", ":a:\n"),
    ("empty value, trailing space", ":a: \n"),
    ("trailing whitespace", ":a: one   \n"),
    ("trailing tab", ":a: one\t\n"),
    ("soft wrap", ":a: line one \\\n  line two\n"),
    ("soft wrap, three lines", ":a: one \\\ntwo \\\nthree\n"),
    ("soft wrap, trailing spaces after the marker line", ":a: one \\\n  two   \n"),
    ("hard wrap", ":a: one + \\\ntwo\n"),
    ("hard wrap, three lines", ":a: one + \\\ntwo + \\\nthree\n"),
    ("hard then soft wrap", ":a: one + \\\ntwo \\\nthree\n"),
    ("soft then hard wrap", ":a: one \\\ntwo + \\\nthree\n"),
    ("hard wrap, extra spaces before the plus", ":a: one   + \\\ntwo\n"),
    ("legacy wrap", ":a: one +\ntwo\n"),
    ("legacy wrap, three lines", ":a: one +\ntwo +\nthree\n"),
    ("legacy wrap, then a backslash line", ":a: one +\ntwo \\\nthree\n"),
    ("a plus without a space is text", ":a: one+\n:b: two\n"),
    ("a legacy marker with nothing after it", ":a: one +\n"),
    ("a backslash marker with nothing after it", ":a: one \\\n"),
    ("a wrapped line opening with a no-break space", ":a: one \\\n\u{a0}two\n"),
    ("a wrapped line ending in a no-break space", ":a: one \\\ntwo\u{a0} \\\nthree\n"),
    ("a backslash without a space is text", ":a: one\\\n:b: two\n"),
    ("a wrap ended by the next entry", ":a: one \\\n:b: two\n"),
    ("unset, trailing bang", ":a: x\n:a!:\n"),
    ("unset, leading bang", ":a: x\n:!a:\n"),
    ("unset then set", ":a!:\n:a: y\n"),
    ("redefined", ":a: x\n:a: y\n"),
    ("a reference", ":a: one\n:b: {a} two\n"),
    ("a reference to an unset attribute", ":b: {a} two\n"),
    ("a reference in a wrapped value", ":a: one\n:b: {a} \\\n{a}\n"),
    ("a reference to a wrapped value", ":a: one + \\\ntwo\n:b: <{a}>\n"),
    ("special characters", ":a: x < y & z\n"),
    ("a written entity", ":a: &amp; &#169;\n"),
    ("a comment between", ":a: one\n// note\n:b: two\n"),
    ("three entries", ":a: 1\n:b: 2\n:c: 3\n"),
];

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_header_attribute_values() {
    const NAMES: [&str; 3] = ["a", "b", "c"];
    let mut asciidoctor = Asciidoctor::spawn();
    let options = Options::builder()
        .with_safe_mode(SafeMode::Unsafe)
        .build()
        .expect("options without caller attributes have nothing to reject");
    let mut red = Vec::new();
    let mut ran = 0;
    for (name, header) in HEADER_VALUE_CASES {
        let lf = format!("= T\n{header}\np\n");
        for (ending, src) in [("LF", lf.clone()), ("CRLF", lf.replace('\n', "\r\n"))] {
            ran += 1;
            // Asciidoctor keeps a header value with its special characters escaped (the header
            // substitutions); acdc keeps the text and escapes it where it draws it.
            let oracle = match asciidoctor.attribute_values(&src, &NAMES) {
                Ok(values) => values.into_iter().map(|v| v.map(|v| decode_refs(&v))).collect::<Vec<_>>(),
                Err(error) => {
                    red.push(format!("{name} ({ending}): asciidoctor failed: {error}"));
                    continue;
                }
            };
            let ours: Vec<Option<String>> = match parse(&src, &options) {
                Ok(parsed) => NAMES
                    .iter()
                    .map(|n| {
                        parsed.document().attributes().get(n).map(|value| {
                            let mut text = String::new();
                            let _ = value.write_text(&mut text);
                            text
                        })
                    })
                    .collect(),
                Err(error) => {
                    red.push(format!("{name} ({ending}): acdc failed: {error}"));
                    continue;
                }
            };
            if ours != oracle {
                red.push(format!("{name} ({ending}): acdc {ours:?}, asciidoctor {oracle:?}"));
            }
            // The values as a paragraph draws them.
            let drawn = format!("= T\n{header}\n[{{a}}] [{{b}}] [{{c}}]\n");
            let drawn = if ending == "LF" { drawn } else { drawn.replace('\n', "\r\n") };
            match judge(&mut asciidoctor, &drawn) {
                Verdict::Agree => {}
                verdict => red.push(format!("{name} ({ending}) drawn: {}", describe(&verdict))),
            }
        }
    }
    assert!(red.is_empty(), "{} of {ran} header attribute value cases differ from Asciidoctor:\n{}", red.len(), red.join("\n"));
}

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_counters() {
    differ_named_table("counter", COUNTER_CASES);
}

/// Each inline construct holding a counter (`@`), with plain counters before and after it:
/// the values follow the order Asciidoctor substitutes the paragraph in.
const INLINE_COUNTER_WRAPPERS: &[(&str, &str)] = &[
    ("constrained monospace", "`@`"),
    ("unconstrained monospace", "a``@``b"),
    ("monospace holding a passthrough", "`+{counter:n}+ @`"),
    ("two monospace spans", "`@` and `@`"),
    ("constrained bold", "*@*"),
    ("unconstrained bold", "a**@**b"),
    ("italic", "_@_"),
    ("highlight", "#@#"),
    ("role", "[.r]#@#"),
    ("superscript", "^@^"),
    ("subscript", "~@~"),
    ("curved quotes", "\"`@`\""),
    ("bold in monospace", "`*@*`"),
    ("monospace in bold", "*`@`*"),
    ("monospace in italic in bold", "*_`@`_*"),
    ("passthrough with attributes", "pass:a[@]"),
    ("passthrough with quotes and attributes", "pass:q,a[`@`]"),
    ("footnote", "footnote:[@]"),
    ("footnote holding monospace", "footnote:[`@`]"),
    ("link text", "https://example.com[@]"),
    ("link text holding monospace", "https://example.com[`@`]"),
    ("link target", "https://example.com/@[t]"),
    ("cross reference text", "<<s,@>>"),
    ("cross reference text holding monospace", "<<s,`@`>>"),
    ("keyboard", "kbd:[Ctrl+@]"),
    ("button", "btn:[@]"),
    ("menu", "menu:A[@]"),
    ("inline image alt", "image:i.png[@]"),
    ("index term", "((@))"),
    ("inline anchor text", "[[a]]@"),
];

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_inline_counters() {
    let cases: Vec<(String, String)> = INLINE_COUNTER_WRAPPERS
        .iter()
        .flat_map(|(name, wrapper)| {
            let inner = wrapper.replace('@', "{counter:n}");
            [
                (format!("{name}, alone"), format!("p {inner} x\n")),
                (format!("{name}, a counter before"), format!("p {{counter:n}} {inner} x\n")),
                (format!("{name}, a counter after"), format!("p {inner} x {{counter:n}}\n")),
                (format!("{name}, counters around"), format!("p {{counter:n}} {inner} x {{counter:n}}\n")),
                (format!("{name}, a counter on the line before"), format!("p {{counter:n}}\n{inner} x {{counter:n}}\n")),
            ]
        })
        .map(|(name, body)| (name, format!("[[s]]\n== S\n\n{body}")))
        .collect();
    let table: Vec<(&str, &str, Option<&str>)> = cases.iter().map(|(n, s)| (n.as_str(), s.as_str(), None)).collect();
    let (references, broken) = references_drawn_whole(&table);
    println!("whole-reference check: {references} references in {} cases, {} broken", table.len(), broken.len());
    assert!(references > 0, "no reference was checked");
    assert!(broken.is_empty(), "a reference's drawing is not its own whole span:\n{}", broken.join("\n"));
    differ_named_table("inline counter", &table);
}

/// The preprocessor's own gaps, in paragraph text as in a passthrough (Glyph DECISIONS 488,
/// the user: "先记成已知问题").
const MISSING_DROP: Option<&str> = Some("DECISIONS 488: attribute-missing drop / drop-line is not implemented");
const SET_REFERENCE: Option<&str> = Some("DECISIONS 488: {set:…} is not implemented");

/// Each way to write a reference (header, body), in paragraph text and in a passthrough
/// that substitutes attributes (`@` is where the body goes).
const PASSTHROUGH_REFERENCES: &[(&str, &str, &str, Option<&str>)] = &[
    ("a defined attribute", ":p: v\n", "{p}", None),
    ("a defined attribute holding markup", ":p: *b* & c\n", "{p}", None),
    ("a missing attribute, skipped", "", "{m}", None),
    ("a missing attribute, dropped", ":attribute-missing: drop\n", "a{m}b", MISSING_DROP),
    ("a missing attribute, its line dropped", ":attribute-missing: drop-line\n", "a{m}b", MISSING_DROP),
    ("an escaped reference", ":p: v\n", "\\{p}", None),
    ("an escaped closing brace", ":p: v\n", "{p\\}", None),
    ("a set", "", "{set:s:v}{s}", SET_REFERENCE),
    ("an unset", ":s: v\n", "{set:s!}{s}", SET_REFERENCE),
    ("a counter", "", "{counter:n}{counter:n}", None),
    ("a hidden counter", "", "{counter2:n}{n}", None),
    ("a counter with a seed", "", "{counter:n:a}{counter:n}", None),
    ("a built-in character", "", "{nbsp}{amp}{lt}{plus}", None),
    ("a built-in word", "", "{cpp}{empty}x", None),
    ("a built-in redefined", ":cpp: CPP\n", "{cpp}", None),
    ("an attribute named like a counter", ":counter: c\n", "{counter}", None),
    ("a reference name with a dash", ":a-b: v\n", "{a-b}", None),
    ("an invalid name", "", "{ a }{a b}{-a}", None),
    ("an unclosed brace", ":p: v\n", "{p {p}", None),
];

const PASSTHROUGH_WRAPPERS: &[(&str, &str)] = &[
    ("paragraph text", "@"),
    ("pass:a", "pass:a[@]"),
    ("pass:q,a", "pass:q,a[@]"),
    ("pass:a,q", "pass:a,q[@]"),
    ("pass:a in monospace", "`pass:a[@]`"),
];

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_passthrough_references() {
    let cases: Vec<(String, String, Option<&str>)> = PASSTHROUGH_REFERENCES
        .iter()
        .flat_map(|(form, header, body, known)| {
            PASSTHROUGH_WRAPPERS.iter().map(move |(wrapper, shape)| {
                (format!("{form}, {wrapper}"), format!("{header}\np {} x {{counter:z}}\n", shape.replace('@', body)), *known)
            })
        })
        .collect();
    let table: Vec<(&str, &str, Option<&str>)> = cases.iter().map(|(n, s, k)| (n.as_str(), s.as_str(), *k)).collect();
    let (references, broken) = references_drawn_whole(&table);
    println!("whole-reference check: {references} references in {} cases, {} broken", table.len(), broken.len());
    assert!(references > 0, "no reference was checked");
    assert!(broken.is_empty(), "a reference's drawing is not its own whole span:\n{}", broken.join("\n"));
    differ_named_table("passthrough reference", &table);
}

/// What a code span can hold beside a passthrough: Asciidoctor takes passthroughs out of the
/// whole text before it reads any quote (substitutors.rb `extract_passthroughs`), so one can
/// hold a backtick, or reach from one span into the next.
const CODE_CONTENTS: &[&str] = &[
    "a", "+", "++", "+++", "+a+", "++a++", "+++a+++", "a+", "+a", "<n>+", "+<n>", "+`+", "++`++", "+++`+++",
    "pass:[]", "+pass:[]+", "+pass:c[]+", "pass:[`]", "pass:[+a+]", "pass:[`+a+`]", "`",
];

/// The places a code span stands in (`@` is its content).
const CODE_PLACES: &[(&str, &str)] = &[
    ("constrained", "x `@` y"),
    ("in parentheses", "x (`@`) y"),
    ("unconstrained", "x ``@`` y"),
    ("double curved quotes", "x \"`@`\" y"),
    ("single curved quotes", "x '`@`' y"),
    ("code in double curved quotes", "x \"``@``\" y"),
    ("code in single curved quotes", "x '``@``' y"),
    ("in bold", "x *`@`* y"),
    ("bold, no code", "x *@* y"),
    ("escaped", "x `\\@` y"),
    ("escaped in bold, no code", "x *\\@* y"),
    ("beside a reference", "x `{nbsp} @ {nbsp}` y"),
    ("beside a bold", "x `*b* @` y"),
];

#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_passthrough_in_code() {
    let alone = CODE_PLACES
        .iter()
        .flat_map(|(place, shape)| CODE_CONTENTS.iter().map(move |c| (format!("{c} {place}"), format!("{}\n", shape.replace('@', c)))));
    let pairs = CODE_CONTENTS
        .iter()
        .flat_map(|a| CODE_CONTENTS.iter().map(move |b| (format!("{a} then {b}"), format!("x `{a}` or `{b}` y\n"))));
    let cases: Vec<(String, String)> = alone.chain(pairs).collect();
    let table: Vec<(&str, &str, Option<&str>)> = cases.iter().map(|(n, s)| (n.as_str(), s.as_str(), None)).collect();
    differ_named_table("passthrough in code", &table);
}

/// Why Asciidoctor's page is no answer for `src`, where it is none: its quotes are replacements
/// in a text, and these leave tags no tree can hold.
fn quote_oracle_gap(src: &str) -> Option<&'static str> {
    let strong_around = src.contains("*\"`") && src.contains("`\"*") && src.matches('*').count() > 2;
    let strong_in_emphasis = src.contains("_\"`*_");
    if strong_around {
        return Some("user 2026-12-22, recorded not fixed: a strong closes inside the curved quote it holds; the curved marks are shown as typed");
    }
    (strong_in_emphasis || src.contains("##[.r]#a###")).then_some("asciidoctor's own tags cross")
}

/// Every quote directly inside every other, alone, first and last. Asciidoctor reads the kinds in
/// one order (asciidoctor.rb `QUOTE_SUBS`), so the inner one meets either the outer one's own
/// mark, a word character when it is `_`, or the tag that replaced it.
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_quote_in_quote() {
    const QUOTES: &[(&str, &str)] = &[
        ("*", "*"), ("**", "**"), ("\"`", "`\""), ("'`", "`'"), ("`", "`"), ("``", "``"),
        ("_", "_"), ("__", "__"), ("#", "#"), ("##", "##"), ("^", "^"), ("~", "~"),
    ];
    const CONTENTS: &[(&str, &str)] = &[("alone", "@"), ("first", "@,b"), ("last", "b,@"), ("with a role", "[.r]@"), ("spaced", " @ "), ("space first", " @"), ("space last", "@ ")];
    // Strong and code are read before emphasis, whose mark is a word character.
    const IN_EMPHASIS: &[&str] = &["***", "```"];
    let mut cases = Vec::new();
    for open in ["_", "__"] {
        for mark in IN_EMPHASIS {
            for (content, inner) in CONTENTS {
                let quoted = inner.replace('@', &format!("{mark}a{mark}"));
                cases.push((format!("{mark} in {open}, {content}"), format!("x {open}{quoted}{open} y\n")));
            }
        }
    }
    for (open, close) in QUOTES {
        for (inner_open, inner_close) in QUOTES {
            for (content, inner) in CONTENTS {
                let quoted = inner.replace('@', &format!("{inner_open}a{inner_close}"));
                cases.push((format!("{inner_open} in {open}, {content}"), format!("x {open}{quoted}{close} y\n")));
            }
        }
    }
    let table: Vec<(&str, &str, Option<&str>)> = cases.iter().map(|(n, s)| (n.as_str(), s.as_str(), quote_oracle_gap(s))).collect();
    differ_named_table("quote in a quote", &table);
}

/// Every quote first and last in a curved quote. The curved quote is read before all of them but
/// strong, and leaves an entity, whose `;` no constrained quote follows.
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_quote_at_curved_edge() {
    const QUOTES: &[&str] = &["*", "`", "_", "#", "**", "``", "__", "##", "^", "~"];
    const CONTENTS: &[(&str, &str)] = &[("alone", "@"), ("first", "@ b"), ("last", "b @"), ("in strong", "*@*"), ("with a role", "[.r]@")];
    const PLACES: &[(&str, &str)] = &[
        ("double", "x \"`@`\" y"),
        ("single", "x '`@`' y"),
        ("double in strong", "x *\"`@`\"* y"),
        ("double in emphasis", "x _\"`@`\"_ y"),
    ];
    let mut cases = Vec::new();
    for quote in QUOTES {
        for (content, inner) in CONTENTS {
            for (place, outer) in PLACES {
                let quoted = inner.replace('@', &format!("{quote}a{quote}"));
                cases.push((format!("{quote} {content}, {place}"), format!("{}\n", outer.replace('@', &quoted))));
            }
        }
    }
    let table: Vec<(&str, &str, Option<&str>)> = cases.iter().map(|(n, s)| (n.as_str(), s.as_str(), quote_oracle_gap(s))).collect();
    differ_named_table("quote at a curved edge", &table);
}

/// A backslash before every quote. Asciidoctor drops it with the first quote it stands before: the
/// constrained quote of that kind still reads the double marks left, and a role left is text.
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_escaped_quote() {
    const QUOTES: &[(&str, &str)] = &[
        ("*", "*"), ("**", "**"), ("\"`", "`\""), ("'`", "`'"), ("`", "`"), ("``", "``"),
        ("_", "_"), ("__", "__"), ("#", "#"), ("##", "##"), ("^", "^"), ("~", "~"),
    ];
    const PLACES: &[(&str, &str)] = &[
        ("after a space", "x @ y"),
        ("at the start", "@ y"),
        ("after a word", "x@ y"),
        ("in parentheses", "(@)"),
        ("before the same quote", "x @ and $ y"),
        ("before a double strong", "x@ y **c** z"),
        ("before a strong", "x @ y *c* z"),
        ("in strong", "x *b @ c* y"),
        ("in emphasis", "x _b @ c_ y"),
        ("in a highlight", "x #b @ c# y"),
        ("in code", "x `b @ c` y"),
        ("in strong, after a word", "x *b@ c* y"),
        ("in a highlight, after a word", "x #b@ c# y"),
        ("in strong in emphasis", "x _d *b @ c* e_ y"),
    ];
    let mut cases = Vec::new();
    for (open, close) in QUOTES {
        for backslashes in ["\\", "\\\\"] {
            for role in ["", "[.r]"] {
                for content in ["a", "a-b", "a\\"] {
                    for (place, shape) in PLACES {
                        // Asciidoctor's emphasis closes at a `_` inside the strong: its own tags cross.
                        if *place == "in strong in emphasis" && open.starts_with('_') {
                            continue;
                        }
                        let quote = format!("{role}{open}{content}{close}");
                        let src = shape.replace('@', &format!("{backslashes}{quote}")).replace('$', &quote);
                        cases.push((format!("{backslashes}{quote} {place}"), format!("{src}\n")));
                    }
                }
            }
        }
    }
    let table: Vec<(&str, &str, Option<&str>)> = cases.iter().map(|(n, s)| (n.as_str(), s.as_str(), None)).collect();
    differ_named_table("escaped quote", &table);
}

/// A quote against the close of another: the character before it was read with that one.
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_quote_after_quote() {
    const FIRST: &[&str] = &["*", "_", "`", "#", "^", "~", "**", "__", "``", "##"];
    const SECOND: &[&str] = &["*", "_", "`", "#", "^", "~"];
    let mut cases = Vec::new();
    for first in FIRST {
        for second in SECOND {
            for between in ["", "[.r]", " ", "-"] {
                for after in [" d", "* d", "** d"] {
                    cases.push(format!("x {first}a{first}{between}{second}b{second}{after}\n"));
                }
            }
        }
    }
    let table: Vec<(&str, &str, Option<&str>)> = cases.iter().map(|s| (s.trim_end(), s.as_str(), None)).collect();
    differ_named_table("quote after quote", &table);
}

/// A line comment against the text it follows is no text of it, whatever it says: a tag
/// directive (`// tag::x[]`) left in the document's own source is a comment like any other.
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_line_comments_against_text() {
    let comments = [("plain", "// note"), ("tag", "// tag::x[]"), ("end", "// end::x[]"), ("url", "// see https://e.org"), ("bare", "//x")];
    let holders = [
        ("paragraph", "", ""),
        ("list item", "* ", ""),
        ("ordered item", ". ", ""),
        ("description", "term:: ", ""),
        ("admonition", "NOTE: ", ""),
        ("lead", "[.lead]\n", ""),
        ("in a block", "====\n", "\n===="),
        ("in a cell", "|===\n|one\n\na|", "\n|==="),
    ];
    let mut cases: Vec<(String, String)> = Vec::new();
    for (holder, open, close) in holders {
        for (kind, comment) in comments {
            for (place, body) in [("last", format!("One.\n{comment}")), ("between", format!("One.\n{comment}\ntwo.")), ("twice", format!("One.\n{comment}\n// again\ntwo.\n{comment}"))] {
                cases.push((format!("{kind} {place} in {holder}"), format!("{open}{body}{close}\n\nAfter.\n")));
            }
        }
    }
    let table: Vec<(&str, &str, Option<&str>)> = cases.iter().map(|(n, s)| (n.as_str(), s.as_str(), None)).collect();
    differ_named_table("line comment", &table);
}

/// A reference in a URL, before its text: Asciidoctor's target is any run without a blank or a
/// bracket (rx.rb `InlineLinkRx`), a reference that names nothing included.
#[test]
#[ignore = "needs asciidoctor; run with --ignored"]
fn asciidoctor_diff_reference_in_url() {
    const TARGETS: &[&str] = &["{m}", "a{m}/b.css", "v{m}.x/a", "{m}/{m}", "{p}/a", "a/{p}/{m}", "a{b", "a}b", "a|b", "a^b", "é", "中文", "中文/a", "a}", "a|"];
    const PLACES: &[(&str, &str)] = &[
        ("URL macro", "x https://a.b/@[t] y"),
        ("URL macro without text", "x https://a.b/@[] y"),
        ("link macro", "x link:https://a.b/@[t] y"),
        ("bare URL", "x https://a.b/@ y"),
        ("bare URL in parentheses", "x (https://a.b/@) y"),
        ("URL in angle brackets", "x <https://a.b/@> y"),
    ];
    let cases: Vec<(String, String)> = PLACES
        .iter()
        .flat_map(|(place, shape)| TARGETS.iter().map(move |t| (format!("{t} in {place}"), format!(":p: v\n\n{}\n", shape.replace('@', t)))))
        .collect();
    let table: Vec<(&str, &str, Option<&str>)> = cases.iter().map(|(n, s)| (n.as_str(), s.as_str(), None)).collect();
    differ_named_table("reference in a URL", &table);
}

/// Each reference acdc substituted is drawn as nodes standing on its whole span: a node meeting
/// the span holds it whole or is it exactly. Returns the references checked and the breaks found.
fn references_drawn_whole(cases: &[(&str, &str, Option<&str>)]) -> (usize, Vec<String>) {
    type Span = ((u64, u64), (u64, u64));
    fn spans(node: &serde_json::Value, out: &mut Vec<(Span, serde_json::Value)>) {
        match node {
            serde_json::Value::Array(items) => items.iter().for_each(|item| spans(item, out)),
            serde_json::Value::Object(map) => {
                let at = |i: usize, key: &str| map.get("location").and_then(|l| l.get(i)).and_then(|p| p.get(key)).and_then(serde_json::Value::as_u64);
                let inline = matches!(map.get("type").and_then(serde_json::Value::as_str), Some("string" | "inline"));
                if let (true, Some(l1), Some(c1), Some(l2), Some(c2)) = (inline, at(0, "line"), at(0, "col"), at(1, "line"), at(1, "col")) {
                    out.push((((l1, c1), (l2, c2)), node.clone()));
                }
                map.values().for_each(|value| spans(value, out));
            }
            _ => {}
        }
    }
    let options = Options::builder().with_safe_mode(SafeMode::Unsafe).build().expect("options without caller attributes have nothing to reject");
    let mut references = 0;
    let mut broken = Vec::new();
    for (name, src, _) in cases {
        let parsed = match parse(src, &options) {
            Ok(parsed) => parsed,
            Err(e) => {
                broken.push(format!("{name}: {e}"));
                continue;
            }
        };
        let asg = match export_document_with_profile(parsed.document(), Profile::Acdc) {
            Ok(asg) => asg,
            Err(e) => {
                broken.push(format!("{name}: {e}"));
                continue;
            }
        };
        let mut nodes = Vec::new();
        spans(&asg, &mut nodes);
        for reference in &parsed.document_storage().attribute_references {
            references += 1;
            let r: Span = (
                (u64::from(reference.start.line), u64::from(reference.start.column)),
                (u64::from(reference.end.line), u64::from(reference.end.column)),
            );
            for (n, node) in &nodes {
                let meets = n.0 <= r.1 && n.1 >= r.0;
                let holds = n.0 <= r.0 && n.1 >= r.1;
                if meets && !holds {
                    broken.push(format!("{name}: reference {r:?}, node {n:?} {node}"));
                }
            }
        }
    }
    (references, broken)
}

/// Each named case judged against Asciidoctor; a case that differs for a recorded reason is
/// reported as known, any other difference fails. The table is written to `ADOC_DIFF_REPORT`.
fn differ_named_table(what: &str, cases: &[(&str, &str, Option<&str>)]) {
    let mut asciidoctor = Asciidoctor::spawn();
    let mut red = Vec::new();
    let mut md = format!("# acdc / asciidoctor {what} differential\n\n");
    for (name, src, known) in cases {
        let verdict = judge(&mut asciidoctor, src);
        let status = match (&verdict, known) {
            (Verdict::Agree, _) => "agree".to_string(),
            (Verdict::Differ(_), Some(why)) => format!("known: {why}"),
            _ => {
                red.push(*name);
                "**RED**".to_string()
            }
        };
        let _ = write!(md, "## {name} · {status}\n\n```adoc\n{src}```\n\n{}\n\n", describe(&verdict));
    }
    let _ = write!(md, "cases {} · red {}\n", cases.len(), red.len());
    if let Ok(path) = std::env::var("ADOC_DIFF_REPORT") {
        std::fs::write(&path, &md).unwrap_or_else(|e| panic!("{path}: {e}"));
    }
    println!("{md}");
    assert!(red.is_empty(), "{} of {} {what} cases differ from Asciidoctor: {red:?}", red.len(), cases.len());
}
