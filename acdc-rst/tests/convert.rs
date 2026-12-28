//! What the page draws of reStructuredText, and where each text of it is written.

use std::collections::BTreeSet;

use acdc_parser::SourcePositions;
use serde_json::Value;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// Each construct in scope: its source and the outline of what it becomes.
const KINDS: &[(&str, &str, &str)] = &[
    ("paragraph", "One\ntwo\n\nThree\n", r#"paragraph("One\ntwo") paragraph("Three")"#),
    ("wrapped paragraph in an item", "* one\n  two\n", r#"unordered(listItem("one\ntwo"))"#),
    (
        "sections",
        "a\n\nOne\n===\n\nx\n\nTwo\n---\n\ny\n\nThree\n=====\n\nz\n",
        r#"paragraph("a") section1#one("One" paragraph("x") section2#two("Two" paragraph("y"))) section1#three("Three" paragraph("z"))"#,
    ),
    ("document title", "===\nDoc\n===\n\nx\n", r#"header("Doc") paragraph("x")"#),
    ("document title and subtitle", "Doc\n===\n\nSub\n---\n\nx\n", r#"header("Doc" "Sub" anchor[sub]) paragraph("x")"#),
    ("emphasis", "a *b* c\n", r#"paragraph("a " emphasis("b") " c")"#),
    ("strong", "a **b** c\n", r#"paragraph("a " strong("b") " c")"#),
    ("literal", "a ``b *c*`` d\n", r#"paragraph("a " code("b *c*") " d")"#),
    ("standard roles", ":strong:`strong` `x`:emphasis:\n", r#"paragraph(strong("strong") " " emphasis("x"))"#),
    ("embedded link", "`a <http://b.c>`_\n", r#"paragraph(link[http://b.c]("a") anchor[a])"#),
    ("bare link", "see http://b.c now\n", r#"paragraph("see " link[http://b.c]("http://b.c") " now")"#),
    ("named link", "`a b`_ c_\n\n.. _a b: http://q.r\n.. _c: http://s.t\n", r#"paragraph(link[http://q.r]("a b") " " link[http://s.t]("c"))"#),
    (
        "link to a section",
        "Go to Two_.\n\nTwo\n===\n\nx\n",
        r#"paragraph("Go to " link[#two]("Two") ".") section1#two("Two" paragraph("x"))"#,
    ),
    (
        "link to a label",
        "here_\n\n.. _here:\n\nText\n",
        r#"paragraph(link[#here]("here")) paragraph#here("Text")"#,
    ),
    ("inline target", "a _`b c` d `b c`_\n", r#"paragraph("a " anchor[b-c] "b c d " link[#b-c]("b c"))"#),
    (
        "bullet list",
        "* a\n\n  b\n\n  - c\n* d\n",
        r#"unordered(listItem("a" paragraph("b") unordered(listItem("c"))) listItem("d"))"#,
    ),
    ("numbered list", "3. a\n4. b\n", r#"ordered[3](listItem("a") listItem("b"))"#),
    (
        "definition list",
        "term : kind\n  def\n\n  more\n*t2*\n  d2\n",
        r#"dlist(term("term : kind") def("def" paragraph("more")) term(emphasis("t2")) def("d2"))"#,
    ),
    ("literal block", "Say::\n\n  x = 1\n\n    y\n\nend\n", r#"paragraph("Say:") listing("x = 1\n\n  y") paragraph("end")"#),
    ("literal block after a bare marker", "a\n\n::\n\n  b\n", r#"paragraph("a") listing("b")"#),
    ("quoted literal block", "a::\n\n> b\n> c\n", r#"paragraph("a:") listing("> b\n> c")"#),
    ("code directive", ".. code:: python\n\n   python\n   x = 1\n", r#"listing[python]("python\nx = 1")"#),
    ("parsed literal", ".. parsed-literal::\n\n   a *b*\n   c\n", r#"listing("a " emphasis("b") "\nc")"#),
    (
        "block quote",
        "a\n\n   b *c*\n\n   -- Me\n",
        r#"paragraph("a") quote[Me](paragraph("b " emphasis("c")))"#,
    ),
    ("epigraph", ".. epigraph::\n\n   b\n", r#"quote(paragraph("b"))"#),
    ("image", ".. image:: a.png\n   :alt: An a\n", "image[a.png|An a]()"),
    ("image that links", ".. image:: a.png\n   :target: http://b.c\n", "image[a.png|>http://b.c]()"),
    ("note", ".. note:: a\n   b\n\n   * c\n", r#"note(paragraph("a\nb") unordered(listItem("c")))"#),
    ("warning", ".. warning::\n\n   a\n", r#"warning(paragraph("a"))"#),
    ("tip", ".. tip:: a\n", r#"tip(paragraph("a"))"#),
    ("important", ".. important:: a\n", r#"important(paragraph("a"))"#),
    ("caution", ".. caution:: a\n", r#"caution(paragraph("a"))"#),
    (
        "simple table",
        "=====  =====\nA      B\n=====  =====\n1      *2*\n=====  =====\n",
        r#"table(header(cell(paragraph("A")) cell(paragraph("B"))) row(cell(paragraph("1")) cell(paragraph(emphasis("2")))))"#,
    ),
    (
        "grid table",
        "+---+---------+\n| c | b c     |\n| b | c       |\n+---+---------+\n| x::         |\n|             |\n|   1         |\n|     c       |\n+---+---------+\n",
        r#"table(row(cell(paragraph("c\nb")) cell(paragraph("b c\nc"))) row(cell[2x1](paragraph("x:") listing("1\n  c"))))"#,
    ),
    (
        "footnotes",
        "a [1]_ b [#]_ c [1]_\n\n.. [1] one *x*\n.. [#] two [1]_\n",
        r#"paragraph("a " footnote1("one " emphasis("x")) " b " footnote2("two " footnote1()) " c " footnote1())"#,
    ),
    (
        "footnotes the text does not refer to",
        "a\n\n.. [1] never [2]_\n.. [2] in a note\n",
        r#"paragraph("a") dlist(term[footnote-1]("[1]") def("never " anchor[footnote-reference-1] link[#footnote-2]("[2]"))) dlist(term[footnote-2]("[2]") def("in a note"))"#,
    ),
    (
        "footnotes acdc's own model does not hold",
        "a [*]_ b [3]_\n\n.. [*] star\n.. [3] three\n\n   * l\n",
        r#"paragraph("a " anchor[footnote-reference-1] link[#footnote-1]("[*]") " b " anchor[footnote-reference-2] link[#footnote-2]("[3]")) dlist(term[footnote-1]("[*]") def("star")) dlist(term[footnote-2]("[3]") def("three" unordered(listItem("l"))))"#,
    ),
];

/// Text whose bytes in the source are not simply its own.
const WRITTEN: &[&str] = &[
    "中文 *强调* 和 ``代码`` 😀 **粗 体** 完\n",
    "* 甲\n  乙 *丙*\n  丁\n\n  戊 😀\n",
    "a\r\nb *c*\r\nd\r\n\r\n* e\r\n  f\r\n\r\n.. note:: g\r\n   h\r\n",
    "a  \nb \t\n\n中文  \n*c*  \n",
    "a \\*b\\* c\\ d \\\\ e *f*\n",
    "\\*a then **b\\*c** d\n",
    "\u{feff}a *b*\n\nc\n",
    "=====  =====\n中     文 b\n=====  =====\n1      中\n=====  =====\n",
    "+------+-----+\n| 中文 | b   |\n| b    | 中  |\n+------+-----+\n",
    "a |s| b\n\n.. |s| replace:: sub *it*\n",
    "`a <http://a>`_ ``a``a *aa*a\n",
    ".. parsed-literal::\n\n   a\n     *b*\n\n   c\n",
];

/// Markup out of scope or not understood, which shows as it is written.
const UNKNOWN: &[&str] = &[
    ".. nosuch:: x\n",
    "a\n\n.. nosuch:: x\n   :opt: 1\n\n   Body *text*.\n\nb\n",
    "* a\n\n  .. nosuch:: x\n\n     y\n\n* .. nosuch:: z\n",
    ".. nosuch:: x\n\n.. nosuch:: y\n",
    "After :nosuch:`y` end.\n",
    ":nosuch:`y`\n",
    ".. include:: a.rst\n",
    ".. raw:: html\n\n   <b>x</b>\n",
    ".. note::\n",
    ".. image::\n",
    ".. image:: a.png\n   :bad: 1\n",
    ".. topic:: T\n\n   body\n\n   more\n",
    ".. math::\n\n   a^2\n\n\\ :math:`b_1` and `cited`\n",
    ".. role:: red\n\n.. class:: big\n\n.. contents::\n",
    ":field: list\n:two: x\n\n-a  option\n\n| line\n| block\n",
    ">>> doctest\n1\n\n----\n\nend\n",
    "a [CIT]_\n\n.. [CIT] cited\n",
    ".. code::\n   :number-lines:\n\n   x\n",
    ".. header:: H\n\na\n",
    "Title\n==\n\nText `open and *half\n",
    "a\n b\n",
    "=====  ===\na      b\n=====  ==\n1      2\n=====  ===\n",
    "+---+---------------+\n| a | .. nosuch:: q |\n|   |               |\n|   | | line        |\n+---+---------------+\n",
];

fn samples() -> impl Iterator<Item = &'static str> {
    KINDS.iter().map(|&(_, source, _)| source).chain(WRITTEN.iter().copied()).chain(UNKNOWN.iter().copied())
}

fn page(source: &str) -> Result<Value, Box<dyn std::error::Error>> {
    Ok(serde_json::to_value(acdc_rst::parse(source, None)?.document())?)
}

fn is_text(node: &Value) -> Option<&str> {
    node.get("value").and_then(Value::as_str).filter(|_| node.get("type").and_then(Value::as_str) == Some("string"))
}

fn list<'v>(node: &'v Value, field: &str) -> &'v [Value] {
    node.get(field).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn word<'v>(node: &'v Value, field: &str) -> &'v str {
    node.get(field).and_then(Value::as_str).unwrap_or_default()
}

/// Neighbouring texts as one: where one is cut is `every_text_stands_where_it_is_written`'s to judge.
fn outlines<'v>(nodes: impl IntoIterator<Item = &'v Value>) -> Vec<String> {
    let mut out = Vec::new();
    let mut text = String::new();
    for node in nodes {
        if let Some(value) = is_text(node) {
            text.push_str(value);
            continue;
        }
        if !text.is_empty() {
            out.push(format!("{:?}", std::mem::take(&mut text)));
        }
        out.push(outline(node));
    }
    if !text.is_empty() {
        out.push(format!("{text:?}"));
    }
    out
}

fn outline(node: &Value) -> String {
    let name = word(node, "name");
    let metadata = node.get("metadata").unwrap_or(&Value::Null);
    let attribute = |field: &str| metadata.get("attributes").map_or_default(|all| word(all, field));
    let id = metadata.get("id").map_or_default(|id| format!("#{}", word(id, "id")));
    let written = |value: String| if value.is_empty() { value } else { format!("[{value}]") };
    let source = |field: &str| node.get(field).map_or_default(|to| word(to, "value"));
    let label = match name {
        "list" => format!("{}{}", word(node, "variant"), written(attribute("start").to_string())),
        "span" | "admonition" => word(node, "variant").to_string(),
        "section" => format!("section{}{id}", node.get("level").and_then(Value::as_u64).unwrap_or_default()),
        "ref" => format!("link[{}]", source("target")),
        "anchor" => return format!("anchor[{}]", word(node, "id")),
        "footnote" => format!("footnote{}", node.get("number").and_then(Value::as_u64).unwrap_or_default()),
        "listing" => format!("listing{}", written(attribute("language").to_string())),
        "quote" => format!("quote{}", written(outlines(list(metadata, "attribution")).concat().replace('"', ""))),
        "image" => {
            let link = attribute("link");
            let link = if link.is_empty() { String::new() } else { format!(">{link}") };
            format!("image[{}|{}{link}]", source("source"), outlines(list(node, "alt")).concat().replace('"', ""))
        }
        _ => format!("{name}{id}"),
    };
    let mut parts = Vec::new();
    for field in ["title", "principal", "inlines", "blocks"] {
        parts.extend(outlines(list(node, field)));
    }
    for item in list(node, "items") {
        if item.get("terms").is_none() {
            parts.push(outline(item));
            continue;
        }
        for term in list(item, "terms") {
            let anchors: Vec<&str> = list(term, "anchors").iter().map(|a| word(a, "id")).collect();
            parts.push(format!("term{}({})", written(anchors.join(" ")), outlines(list(term, "content")).join(" ")));
        }
        let body = item.get("definition").unwrap_or(item);
        parts.push(format!("def({})", [outlines(list(body, "principal")), outlines(list(body, "blocks"))].concat().join(" ")));
    }
    if let Some(table) = node.get("content").filter(|_| name == "table") {
        let row = |name: &str, row: &Value| {
            let cells = list(row, "columns").iter().map(|cell| {
                let span = |field| cell.get(field).and_then(Value::as_u64).unwrap_or(1);
                let spans = if (span("colspan"), span("rowspan")) == (1, 1) { String::new() } else { format!("[{}x{}]", span("colspan"), span("rowspan")) };
                format!("cell{spans}({})", outlines(list(cell, "content")).join(" "))
            });
            format!("{name}({})", cells.collect::<Vec<_>>().join(" "))
        };
        parts.extend(table.get("header").filter(|header| !header.is_null()).map(|header| row("header", header)));
        parts.extend(list(table, "rows").iter().map(|r| row("row", r)));
    }
    format!("{label}({})", parts.join(" "))
}

fn page_outline(page: &Value) -> String {
    let header = page.get("header").map(|header| {
        let titles = ["title", "subtitle"].map(|field| outlines(list(header, field)).join(" "));
        format!("header({})", titles.join(" ").trim_end())
    });
    header.into_iter().chain(outlines(list(page, "blocks"))).collect::<Vec<_>>().join(" ")
}

/// Every text of the page with where it says it stands.
fn texts<'v>(node: &'v Value, out: &mut Vec<(&'v str, [(usize, usize); 2])>) {
    if let Some(text) = is_text(node) {
        let edge = |n: usize| {
            let at = node.get("location").and_then(|at| at.get(n));
            let part = |field| at.and_then(|at| at.get(field)).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok()).unwrap_or_default();
            (part("line"), part("col"))
        };
        out.push((text, [edge(0), edge(1)]));
        return;
    }
    match node {
        Value::Array(nodes) => nodes.iter().for_each(|node| texts(node, out)),
        Value::Object(fields) => fields.values().for_each(|node| texts(node, out)),
        Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
    }
}

#[test]
fn each_kind_becomes_its_acdc_block() -> TestResult {
    let mut wrong = Vec::new();
    for (kind, source, expected) in KINDS {
        let drawn = page_outline(&page(source)?);
        if drawn != *expected {
            wrong.push(format!("{kind}\n  expected {expected}\n  drawn    {drawn}"));
        }
    }
    assert!(wrong.is_empty(), "{} of {} rows\n{}", wrong.len(), KINDS.len(), wrong.join("\n"));
    Ok(())
}

#[test]
fn every_text_stands_where_it_is_written() -> TestResult {
    let mut wrong = Vec::new();
    let mut rows = 0;
    for source in KINDS.iter().map(|&(_, source, _)| source).chain(WRITTEN.iter().copied()) {
        rows += 1;
        let parsed = acdc_rst::parse(source, None)?;
        let page = serde_json::to_value(parsed.document())?;
        let positions = SourcePositions::new(source);
        for inline in parsed.document().content_occurrences().flat_map(|field| field.content().inlines()) {
            let at = inline.location();
            for (absolute, place) in [(at.absolute_start(), at.start()), (at.absolute_end(), at.end())] {
                let byte = positions.byte(usize::try_from(place.line())?, usize::try_from(place.column())?);
                // acdc's two counts name a line break by its first blank or by its `\n`.
                let breaks = byte.and_then(|byte| source.get(byte..)).is_none_or(|rest| rest.starts_with('\n'));
                if !breaks && byte != Some(positions.input_byte(absolute)) {
                    wrong.push(format!("{source:?}: offset {absolute} is not line {} column {}", place.line(), place.column()));
                }
            }
        }
        let mut found = Vec::new();
        texts(&page, &mut found);
        if found.is_empty() && !source.contains("image::") {
            wrong.push(format!("{source:?}: no text"));
        }
        let mut seen = BTreeSet::new();
        for (text, [start, end]) in found {
            let written = positions.span(start, end).and_then(|at| source.get(at)).unwrap_or_default();
            // A substitution's text is written elsewhere: it stands at its reference.
            let expected = if source.contains("|s|") && (text.contains("sub") || text == "it") { "|s|" } else { text };
            if written != expected && !written.contains('\\') {
                wrong.push(format!("{source:?}: {text:?} stands at {written:?}"));
            }
            if written.contains('\\') && !source.contains('\\') {
                wrong.push(format!("{source:?}: {text:?} stands at an escape"));
            }
            // Two texts written at one place would send a click on one to the other. The cells of a
            // row share its line breaks, and a note's text is drawn at its reference too.
            let row_break = text == "\n" && source.contains("+--");
            if expected == text && !row_break && !source.contains(".. [") && !seen.insert((start, end)) {
                wrong.push(format!("{source:?}: {text:?} shares its place"));
            }
        }
    }
    assert!(wrong.is_empty(), "{} wrong in {rows} rows\n{}", wrong.len(), wrong.join("\n"));
    Ok(())
}

#[test]
fn unknown_markup_shows_its_source() -> TestResult {
    let mut wrong = Vec::new();
    for source in UNKNOWN {
        let page = page(source)?;
        let mut found = Vec::new();
        texts(&page, &mut found);
        found.sort_by_key(|&(_, at)| at);
        let shown: String = found.iter().flat_map(|(text, _)| text.chars()).filter(|c| !c.is_whitespace()).collect();
        // The page draws an item's bullet itself, and an escaped blank is nothing.
        let written: String = source.replace("* ", "").replace("\\ ", "").chars().filter(|c| !c.is_whitespace()).collect();
        if shown != written {
            wrong.push(format!("{source:?}\n  shown {shown:?}\n  page  {}", page_outline(&page)));
        }
    }
    assert!(wrong.is_empty(), "{} of {} rows\n{}", wrong.len(), UNKNOWN.len(), wrong.join("\n"));
    Ok(())
}

#[test]
fn half_written_text_never_fails() {
    let nested = |line: fn(usize) -> String| (0..200).map(line).collect::<String>();
    let deep = [nested(|_| "* ".to_owned()) + "x\n", nested(|n| format!("{}x\n\n", " ".repeat(n))), nested(|n| format!("{}.. note:: x\n\n", "   ".repeat(n)))];
    for source in deep {
        // A wasm module has 1 MB; the frames of an unoptimized build are about three times as large.
        let read = std::thread::Builder::new().stack_size(2 << 20).spawn(move || acdc_rst::parse(&source, None).is_ok());
        assert!(read.is_ok_and(|thread| thread.join().is_ok_and(|read| read)));
    }
    let mut cuts = 0;
    let mut wrong = Vec::new();
    for source in samples() {
        for (at, _) in source.char_indices().chain([(source.len(), ' ')]) {
            let half = source.get(..at).unwrap_or_default();
            cuts += 1;
            match std::panic::catch_unwind(|| page(half).map(|page| page_outline(&page)).map_err(|e| e.to_string())) {
                Ok(Ok(drawn)) if drawn.is_empty() && half.contains(|c: char| c.is_alphanumeric()) && !half.contains("..") => wrong.push(format!("{half:?}: an empty page")),
                Ok(Ok(_)) => {}
                Ok(Err(error)) => wrong.push(format!("{half:?}: {error}")),
                Err(_) => wrong.push(format!("{half:?}: panicked")),
            }
        }
    }
    assert!(wrong.is_empty(), "{} of {cuts} cuts\n{}", wrong.len(), wrong.join("\n"));
}
