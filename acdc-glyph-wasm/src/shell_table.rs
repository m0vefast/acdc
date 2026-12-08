//! Table shell templates, in layers: the table around its rows, a row around its cells, a cell
//! around its content, a body cell's paragraph around its text, a column. Each is cut from the
//! converter's own Glyph export of a stand-in table, by the elements an HTML tree reads in it.

use std::ops::Range;

use quick_xml::events::{BytesStart, Event};

use crate::shell::{glyph_html, strip, ShellParams};

/// The table template kinds.
pub const KINDS: &[&str] = &["table", "table-col", "table-row", "table-cell", "table-cell-paragraph"];

const VOID: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"];

/// An element: its name, its bytes (`outer`), the bytes between its tags (`inner`), its
/// attributes as written.
pub(crate) struct Node {
    pub name: String,
    pub outer: Range<usize>,
    pub inner: Range<usize>,
    pub attrs: Vec<(String, String)>,
    pub children: Vec<Node>,
}

impl Node {
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }

    pub fn classes(&self) -> impl Iterator<Item = &str> {
        self.attr("class").unwrap_or("").split(' ').filter(|c| !c.is_empty())
    }
}

fn offset(reader: &quick_xml::Reader<&[u8]>) -> Result<usize, String> {
    usize::try_from(reader.buffer_position()).map_err(|e| e.to_string())
}

fn element(e: &BytesStart<'_>, outer: Range<usize>) -> Result<Node, String> {
    let name = e.name().as_ref().to_ascii_lowercase();
    let mut attrs = Vec::new();
    for a in e.html_attributes() {
        let a = a.map_err(|e| e.to_string())?;
        attrs.push((a.key.as_ref().to_ascii_lowercase(), a.value.to_string()));
    }
    Ok(Node { name, inner: outer.end..outer.end, outer, attrs, children: Vec::new() })
}

fn place(open: &mut [Node], top: &mut Vec<Node>, node: Node) {
    match open.last_mut() {
        Some(parent) => parent.children.push(node),
        None => top.push(node),
    }
}

/// The elements of `html`, a tree. An end tag that closes another element than the open one is
/// an error, as is an element left open.
pub(crate) fn tree(html: &str) -> Result<Vec<Node>, String> {
    let mut reader = quick_xml::Reader::from_str(html);
    reader.config_mut().check_end_names = false;
    let mut open: Vec<Node> = Vec::new();
    let mut top = Vec::new();
    loop {
        let from = offset(&reader)?;
        let event = reader.read_event().map_err(|e| format!("at byte {from}: {e}"))?;
        let to = offset(&reader)?;
        match event {
            Event::Start(e) => {
                let node = element(&e, from..to)?;
                if VOID.contains(&node.name.as_str()) {
                    place(&mut open, &mut top, node);
                } else {
                    open.push(node);
                }
            }
            Event::Empty(e) => place(&mut open, &mut top, element(&e, from..to)?),
            Event::End(e) => {
                let name = e.name().as_ref().to_ascii_lowercase();
                let mut node = open.pop().ok_or_else(|| format!("`</{name}>` at byte {from} closes nothing"))?;
                if node.name != name {
                    return Err(format!("`</{name}>` at byte {from} closes `<{}>`", node.name));
                }
                node.inner.end = from;
                node.outer.end = to;
                place(&mut open, &mut top, node);
            }
            Event::Eof => break,
            Event::Text(_) | Event::CData(_) | Event::Comment(_) | Event::Decl(_) | Event::PI(_) | Event::DocType(_) | Event::GeneralRef(_) => {}
        }
    }
    match open.last() {
        Some(node) => Err(format!("`<{}>` left open", node.name)),
        None => Ok(top),
    }
}

/// The one child of `parent` named `name`.
pub(crate) fn only<'a>(nodes: &'a [Node], name: &str) -> Result<&'a Node, String> {
    let mut found = nodes.iter().filter(|n| n.name == name);
    match (found.next(), found.next()) {
        (Some(node), None) => Ok(node),
        (None, _) => Err(format!("no `<{name}>`")),
        (Some(_), Some(_)) => Err(format!("more than one `<{name}>`")),
    }
}

/// The bytes from `parent`'s first child to its end tag: where its children stand. Its children
/// are all named one of `names`, `count` of them, or it is an error.
fn run(parent: &Node, names: &[&str], count: usize) -> Result<Range<usize>, String> {
    if let Some(odd) = parent.children.iter().find(|c| !names.contains(&c.name.as_str())) {
        return Err(format!("a `<{}>` holds a `<{}>`", parent.name, odd.name));
    }
    if parent.children.len() != count {
        return Err(format!("a `<{}>` holds {} of {names:?}, the stand-in table {count}", parent.name, parent.children.len()));
    }
    let first = parent.children.first().ok_or_else(|| format!("an empty `<{}>`", parent.name))?;
    Ok(first.outer.start..parent.inner.end)
}

/// The end of `parent`'s `i`-th child with the text after it, up to the next child or the end tag.
pub(crate) fn with_tail(parent: &Node, i: usize) -> Result<Range<usize>, String> {
    let node = parent.children.get(i).ok_or("no such child")?;
    let end = parent.children.get(i + 1).map_or(parent.inner.end, |next| next.outer.start);
    Ok(node.outer.start..end)
}

/// Where the `k`-th piece of content goes in a template.
pub(crate) fn slot(k: usize) -> String {
    format!("<template data-k=\"{k}\"></template>")
}

/// `html[within]` with each cut's bytes replaced; cuts lie in `within`, apart, in order.
pub(crate) fn splice(html: &str, within: Range<usize>, cuts: &[(Range<usize>, String)]) -> Result<String, String> {
    let mut out = String::new();
    let mut last = within.start;
    for (at, with) in cuts {
        out.push_str(html.get(last..at.start).ok_or("cuts out of order")?);
        out.push_str(with);
        last = at.end;
    }
    out.push_str(html.get(last..within.end).ok_or("a cut past its element")?);
    Ok(out)
}

/// `text` with `from` replaced by `to` exactly once, or an error naming what was not drawn.
pub(crate) fn swap(text: &str, from: &str, to: &str) -> Result<String, String> {
    match text.matches(from).count() {
        1 => Ok(text.replacen(from, to, 1)),
        n => Err(format!("`{from}` drawn {n} times in `{text}`")),
    }
}

const STAND_ID: &str = "glyphshellid";
const STAND_ROLE: &str = "glyphshellrole";
const STAND_FRAME: &str = "glyphshellframe";
const STAND_GRID: &str = "glyphshellgrid";
const STAND_STRIPES: &str = "glyphshellstripes";
const STAND_TITLE: &str = "Shell title";
const STAND_TEXT: &str = "Shell text";

/// The stand-in table drawn, its markers off, and its one `<table>` read.
fn drawn(source: &str) -> Result<(String, Vec<Node>), String> {
    let html = strip(&glyph_html(source)?);
    let nodes = tree(&html)?;
    Ok((html, nodes))
}

fn table_template(p: &ShellParams) -> Result<String, String> {
    let mut attrs = vec![format!(".{STAND_ROLE}"), format!("id=\"{STAND_ID}\""), format!("frame=\"{STAND_FRAME}\""), format!("grid=\"{STAND_GRID}\"")];
    if !p.role {
        attrs.remove(0);
    }
    if !p.id {
        attrs.retain(|a| !a.starts_with("id="));
    }
    if p.stripes {
        attrs.push(format!("stripes=\"{STAND_STRIPES}\""));
    }
    let options: Vec<&str> = [("header", p.header), ("footer", p.footer), ("autowidth", p.autowidth)].iter().filter(|(_, on)| *on).map(|(o, _)| *o).collect();
    if !options.is_empty() {
        attrs.push(format!("options=\"{}\"", options.join(",")));
    }
    let title = if p.title { format!(".{STAND_TITLE}\n") } else { String::new() };
    let row = format!("|{STAND_TEXT}|{STAND_TEXT}\n");
    let rows = 1 + usize::from(p.header) + usize::from(p.footer);
    let source = format!("{title}[{}]\n|===\n{}|===", attrs.join(","), row.repeat(rows));
    let (html, nodes) = drawn(&source)?;
    let table = only(&nodes, "table")?;
    let mut cuts = Vec::new();
    if p.title {
        let caption = only(&table.children, "caption")?;
        let text = html.get(caption.inner.clone()).ok_or("caption")?;
        if text != format!("Table 1. {STAND_TITLE}") {
            return Err(format!("the stand-in caption drawn as `{text}`"));
        }
        cuts.push((caption.inner.clone(), format!("{{caption}}{}", slot(cuts.len()))));
    }
    cuts.push((run(only(&table.children, "colgroup")?, &["col"], 2)?, slot(cuts.len())));
    for (section, on) in [("thead", p.header), ("tbody", true), ("tfoot", p.footer)] {
        match (on, only(&table.children, section)) {
            (true, Ok(node)) => cuts.push((run(node, &["tr"], 1)?, slot(cuts.len()))),
            (false, Err(_)) => {}
            (true, Err(e)) => return Err(e),
            (false, Ok(_)) => return Err(format!("a `<{section}>` the stand-in table has none of")),
        }
    }
    let mut shell = splice(&html, table.outer.start..html.len(), &cuts)?;
    for (stand_in, name) in [(STAND_ID, "{id}"), (STAND_ROLE, "{role}"), (STAND_FRAME, "{frame}"), (STAND_GRID, "{grid}"), (STAND_STRIPES, "{stripes}")] {
        shell = shell.replace(stand_in, name);
    }
    Ok(shell)
}

/// A stand-in table whose first body cell is the cell `p` names, and that cell.
fn cell_table(p: &ShellParams) -> Result<String, String> {
    let style = match (p.th, p.asciidoc) {
        (true, true) => return Err("a cell is a header cell or an AsciiDoc cell, not both".into()),
        (true, false) => "h",
        (false, true) => "a",
        (false, false) => "1",
    };
    let span = match (p.colspan, p.rowspan) {
        (true, true) => "2.2+",
        (true, false) => "2+",
        (false, true) => ".2+",
        (false, false) => "",
    };
    let t = STAND_TEXT;
    let first = if p.colspan { format!("{span}|{t}|{t}") } else { format!("{span}|{t}|{t}|{t}") };
    let second = if p.rowspan { format!("|{t}|{t}") } else { format!("|{t}|{t}|{t}") };
    Ok(format!("[cols=\"{style},1,1\"]\n|===\n{first}\n{second}\n|==="))
}

fn first_body_cell(nodes: &[Node]) -> Result<(&Node, &Node), String> {
    let tbody = only(&only(nodes, "table")?.children, "tbody")?;
    let tr = tbody.children.first().ok_or("an empty `<tbody>`")?;
    if tr.name != "tr" {
        return Err(format!("a `<tbody>` holds a `<{}>`", tr.name));
    }
    let cell = tr.children.first().ok_or("an empty `<tr>`")?;
    Ok((tr, cell))
}

fn cell_template(p: &ShellParams) -> Result<String, String> {
    let (html, nodes) = drawn(&cell_table(p)?)?;
    let (tr, cell) = first_body_cell(&nodes)?;
    let want = if p.th { "th" } else { "td" };
    if cell.name != want {
        return Err(format!("the stand-in cell drawn as `<{}>`", cell.name));
    }
    let content = if p.asciidoc {
        let div = only(&cell.children, "div")?;
        if div.attr("class") != Some("content") {
            return Err("an AsciiDoc cell's content drawn without `<div class=\"content\">`".into());
        }
        let first = div.children.first().ok_or("an AsciiDoc cell drawn empty")?;
        first.outer.start..div.inner.end
    } else {
        cell.inner.clone()
    };
    let start_tag = html.get(cell.outer.start..cell.inner.start).ok_or("cell")?;
    let mut tag = swap(start_tag, " halign-left ", " halign-{halign} ")?;
    tag = swap(&tag, " valign-top\"", " valign-{valign}\"")?;
    if p.colspan {
        tag = swap(&tag, " colspan=\"2\"", " colspan=\"{colspan}\"")?;
    }
    if p.rowspan {
        tag = swap(&tag, " rowspan=\"2\"", " rowspan=\"{rowspan}\"")?;
    }
    let whole = with_tail(tr, 0)?;
    let mut shell = tag;
    shell.push_str(&splice(&html, cell.inner.start..whole.end, &[(content, slot(0))])?);
    Ok(shell)
}

fn row_template() -> Result<String, String> {
    let (html, nodes) = drawn(&cell_table(&ShellParams::default())?)?;
    let tbody = only(&only(&nodes, "table")?.children, "tbody")?;
    let tr = tbody.children.first().ok_or("an empty `<tbody>`")?;
    splice(&html, with_tail(tbody, 0)?, &[(run(tr, &["td", "th"], 3)?, slot(0))])
}

fn col_template() -> Result<String, String> {
    let (html, nodes) = drawn(&cell_table(&ShellParams::default())?)?;
    let colgroup = only(&only(&nodes, "table")?.children, "colgroup")?;
    run(colgroup, &["col"], 3)?;
    let col = with_tail(colgroup, 0)?;
    swap(html.get(col).ok_or("col")?, "width: 33.3333%;", "width: {width};")
}

fn paragraph_template() -> Result<String, String> {
    let (html, nodes) = drawn(&cell_table(&ShellParams::default())?)?;
    let (_, cell) = first_body_cell(&nodes)?;
    let p = only(&cell.children, "p")?;
    splice(&html, p.outer.clone(), &[(p.inner.clone(), slot(0))])
}

/// `kind`'s template for `params`.
///
/// - `table` (`id`, `role`, `title`, `header`, `footer`, `stripes`, `autowidth`): places `{id}`,
///   `{role}`, `{frame}` and `{grid}` (`all` when none is written), `{stripes}`, `{caption}` (the
///   caption's "Table N. "); slots in order: the title, the columns, then the rows of each of
///   head, body, foot the table has. A body with no rows fills its slot with nothing.
/// - `table-col`: `{width}`, the column's width as the converter writes it (`33.3333%`).
/// - `table-row`: one slot, the row's cells.
/// - `table-cell` (`th`, `colspan`, `rowspan`, `asciidoc`): places `{halign}` (`left`, `center`,
///   `right`), `{valign}` (`top`, `middle`, `bottom`), `{colspan}`, `{rowspan}`; one slot, the
///   cell's content: an AsciiDoc cell's blocks, a header row cell's paragraphs as bare text (the
///   second and later each after a newline), any other cell's paragraphs each in
///   `table-cell-paragraph`. A blank paragraph is drawn as nothing.
/// - `table-cell-paragraph`: one slot, the paragraph's text.
///
/// Places fill as `shell::template` says; `{role}` the roles joined by one space.
pub fn template(kind: &str, params: &ShellParams) -> Result<String, String> {
    match kind {
        "table" => table_template(params),
        "table-col" => col_template(),
        "table-row" => row_template(),
        "table-cell" => cell_template(params),
        "table-cell-paragraph" => paragraph_template(),
        other => Err(format!("no table shell `{other}`")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    struct Values {
        id: &'static str,
        role: &'static str,
        title: &'static str,
        frame: Option<&'static str>,
        grid: Option<&'static str>,
        stripes: &'static str,
        text: &'static str,
    }

    const REAL: Values = Values { id: "real-id", role: "realrole", title: "Real title", frame: None, grid: None, stripes: "odd", text: "Real words here" };

    const ODD: Values = Values { id: "x.y-z_1", role: "r1.r2", title: "T & <x> \"q\"", frame: Some("a&b"), grid: Some("c<d"), stripes: "e>f", text: "Odd & <words>" };

    fn escape(v: &str) -> String {
        v.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
    }

    /// A table with every cell the templates cover: plain, empty, AsciiDoc, header-styled, two
    /// paragraphs, each alignment, column and row spans.
    fn source(p: &ShellParams, v: &Values) -> String {
        let mut attrs = Vec::new();
        if p.role {
            attrs.push(format!(".{}", v.role));
        }
        if p.id {
            attrs.push(format!("id=\"{}\"", v.id));
        }
        if let Some(frame) = v.frame {
            attrs.push(format!("frame=\"{frame}\""));
        }
        if let Some(grid) = v.grid {
            attrs.push(format!("grid=\"{grid}\""));
        }
        if p.stripes {
            attrs.push(format!("stripes=\"{}\"", v.stripes));
        }
        let options: Vec<&str> = [("header", p.header), ("footer", p.footer), ("autowidth", p.autowidth)].iter().filter(|(_, on)| *on).map(|(o, _)| *o).collect();
        if !options.is_empty() {
            attrs.push(format!("options=\"{}\"", options.join(",")));
        }
        attrs.push("cols=\"1,2,3\"".into());
        let t = v.text;
        let mut rows = Vec::new();
        if p.header {
            rows.push(format!("|{t} 1|{t} 2|"));
        }
        rows.extend([
            format!("|{t} a|* {t} |"),
            format!("2+h|{t} |{t}"),
            format!(".2+a|{t} ^.>|{t} |{t}"),
            format!("|{t} >.^|{t}"),
            format!("2.2+|{t} |{t}"),
            format!("|{t}"),
            format!("|{t}\n\n{t} again h|{t} .^|"),
        ]);
        if p.footer {
            rows.push(format!("|{t} F|{t} G|{t} H"));
        }
        let title = if p.title { format!(".{}\n", v.title) } else { String::new() };
        format!("{title}[{}]\n|===\n{}\n|===", attrs.join(","), rows.join("\n"))
    }

    struct Rebuild<'a> {
        html: &'a str,
        cache: HashMap<String, String>,
        seen: HashMap<&'static str, usize>,
    }

    impl Rebuild<'_> {
        fn template(&mut self, kind: &str, p: &ShellParams) -> String {
            let key = format!("{kind} {p:?}");
            self.cache.entry(key).or_insert_with(|| template(kind, p).unwrap()).clone()
        }

        fn see(&mut self, what: &'static str) {
            *self.seen.entry(what).or_default() += 1;
        }

        fn text(&self, at: &Range<usize>) -> String {
            self.html.get(at.clone()).unwrap().to_string()
        }

        fn cell(&mut self, cell: &Node, head: bool) -> String {
            let class = |prefix: &str| cell.classes().find_map(|c| c.strip_prefix(prefix)).unwrap().to_string();
            let (halign, valign) = (class("halign-"), class("valign-"));
            let div = cell.children.iter().find(|c| c.name == "div" && c.attr("class") == Some("content"));
            let p = ShellParams { th: cell.name == "th", colspan: cell.attr("colspan").is_some(), rowspan: cell.attr("rowspan").is_some(), asciidoc: div.is_some(), ..Default::default() };
            let content = if let Some(div) = div {
                self.see("asciidoc");
                self.text(&(div.children.first().unwrap().outer.start..div.inner.end))
            } else if head {
                self.text(&cell.inner)
            } else {
                let para = self.template("table-cell-paragraph", &ShellParams::default());
                let paras: Vec<String> = cell.children.iter().filter(|c| c.name == "p").map(|c| para.replacen(&slot(0), &self.text(&c.inner), 1)).collect();
                match paras.len() {
                    0 => self.see("empty"),
                    1 => {}
                    _ => self.see("two paragraphs"),
                }
                paras.concat()
            };
            for (on, what) in [(p.th && !head, "th in body"), (p.colspan, "colspan"), (p.rowspan, "rowspan"), (halign == "center", "center"), (halign == "right", "right"), (valign == "middle", "middle"), (valign == "bottom", "bottom")] {
                if on {
                    self.see(what);
                }
            }
            let mut out = self.template("table-cell", &p);
            for (name, value) in [("{halign}", halign.as_str()), ("{valign}", valign.as_str()), ("{colspan}", cell.attr("colspan").unwrap_or("")), ("{rowspan}", cell.attr("rowspan").unwrap_or(""))] {
                out = out.replace(name, &escape(value));
            }
            out.replacen(&slot(0), &content, 1)
        }

        fn rows(&mut self, section: &Node) -> String {
            let row = self.template("table-row", &ShellParams::default());
            let head = section.name == "thead";
            section.children.iter().map(|tr| row.replacen(&slot(0), &tr.children.iter().map(|c| self.cell(c, head)).collect::<String>(), 1)).collect()
        }

        fn table(&mut self, table: &Node, p: &ShellParams, v: &Values) -> String {
            let mut out = self.template("table", p);
            let roles = v.role.replace('.', " ");
            for (name, value) in [("{id}", v.id), ("{role}", roles.as_str()), ("{frame}", v.frame.unwrap_or("all")), ("{grid}", v.grid.unwrap_or("all")), ("{stripes}", v.stripes), ("{caption}", "Table 1. ")] {
                out = out.replace(name, &escape(value));
            }
            let mut pieces = Vec::new();
            if p.title {
                let caption = self.text(&only(&table.children, "caption").unwrap().inner);
                pieces.push(caption.strip_prefix("Table 1. ").unwrap().to_string());
            }
            let col = self.template("table-col", &ShellParams::default());
            let colgroup = only(&table.children, "colgroup").unwrap();
            pieces.push(colgroup.children.iter().map(|c| col.replace("{width}", &escape(c.attr("style").unwrap().strip_prefix("width: ").unwrap().strip_suffix(";").unwrap()))).collect());
            for section in ["thead", "tbody", "tfoot"] {
                if let Ok(node) = only(&table.children, section) {
                    pieces.push(self.rows(node));
                }
            }
            for (k, piece) in pieces.iter().enumerate() {
                out = out.replacen(&slot(k), piece, 1);
            }
            out
        }
    }

    // Every table template set, with every value it varies by on and off, written with values and
    // cells other than its templates': the templates filled are byte for byte what the converter
    // draws.
    #[test]
    fn every_table_template_filled_is_what_the_converter_draws() {
        let mut cases = 0;
        let mut wrong = Vec::new();
        let mut seen: HashMap<&'static str, usize> = HashMap::new();
        let mut cache = HashMap::new();
        for (values, v) in [("real", &REAL), ("odd", &ODD)] {
            for flags in 0..128u8 {
                let p = ShellParams { id: flags & 1 != 0, role: flags & 2 != 0, title: flags & 4 != 0, header: flags & 8 != 0, footer: flags & 16 != 0, stripes: flags & 32 != 0, autowidth: flags & 64 != 0, ..Default::default() };
                let (html, nodes) = drawn(&source(&p, v)).unwrap();
                let table = only(&nodes, "table").unwrap();
                let mut rebuild = Rebuild { html: &html, cache: std::mem::take(&mut cache), seen: HashMap::new() };
                let got = rebuild.table(table, &p, v);
                for (what, n) in rebuild.seen {
                    *seen.entry(what).or_default() += n;
                }
                cache = rebuild.cache;
                let want = html.get(table.outer.start..).unwrap();
                if got != want {
                    wrong.push(format!("{values} {p:?}\n  filled: {got:?}\n  drawn:  {want:?}"));
                }
                cases += 1;
            }
        }
        assert_eq!(cases, 256, "fixture control: {cases} tables");
        for what in ["asciidoc", "empty", "two paragraphs", "th in body", "colspan", "rowspan", "center", "right", "middle", "bottom"] {
            assert!(seen.get(what).copied().unwrap_or(0) >= 256, "fixture control: `{what}` cells drawn {:?} times, all: {seen:?}", seen.get(what));
        }
        assert!(wrong.is_empty(), "{} of {cases} differ:\n{}", wrong.len(), wrong.join("\n"));
    }

    #[test]
    fn a_row_count_other_than_the_stand_in_tables_is_refused() {
        let html = "<tbody>\n<tr>\n</tr>\n<tr>\n</tr>\n</tbody>";
        let nodes = tree(html).unwrap();
        assert!(run(nodes.first().unwrap(), &["tr"], 1).unwrap_err().contains("holds 2"));
        assert!(run(nodes.first().unwrap(), &["td"], 2).unwrap_err().contains("holds a `<tr>`"));
    }

    #[test]
    fn a_misnested_or_open_element_is_refused() {
        assert!(tree("<tr><td></tr></td>").is_err());
        assert!(tree("<tr><td>").is_err());
        assert_eq!(tree("<colgroup>\n<col style=\"width: 50%;\">\n</colgroup>").unwrap().first().unwrap().children.len(), 1);
    }

    #[test]
    fn an_unknown_table_kind_or_cell_is_refused() {
        assert!(template("table-caption", &ShellParams::default()).is_err());
        assert!(template("table-cell", &ShellParams { th: true, asciidoc: true, ..Default::default() }).is_err());
    }
}
