//! The page's block table of an AsciiDoc document (Glyph DECISIONS 445): one row per block of
//! the parse the page draws, lines of the file itself, 1-based and inclusive. Kinds are Glyph's
//! `source_blocks::BlockKind`, as serialized.

use acdc_parser::ast::{BlockKind, BlockRef, ListItemRef, LocationRef};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PageRow {
    pub start: u32,
    pub end: u32,
    pub kind: &'static str,
}

/// Deep enough for any authored nesting; a pathological document stops here.
const MAX_DEPTH: usize = 32;

/// The rows of `parsed`, a parse of the file whose text is `source`: its blocks, each
/// conditional's directive lines, every line of a conditional that does not hold (each a
/// block of its own, DECISIONS 493) and each include's directive line. Blocks an include
/// brought in stand on no line of this file.
pub fn page_rows(parsed: &acdc_parser::ParseResult, source: &str, file: Option<&str>) -> Vec<PageRow> {
    let mut out = Vec::new();
    let doc = parsed.document();
    if let Some(header) = doc.header() {
        push(&mut out, header.location(), "line");
        if doc.title().is_some_and(|t| !t.is_empty()) {
            let line = header.location().start().line();
            out.push(PageRow { start: line, end: line, kind: "heading" });
        }
    }
    collect(doc.blocks(), &mut out, 0);
    for directive in parsed.include_directives() {
        let line = u32::try_from(directive.line).unwrap_or(u32::MAX);
        out.push(PageRow { start: line, end: line, kind: "other" });
    }
    let last = u32::try_from(source.lines().count()).unwrap_or(u32::MAX);
    let mut inactive: Vec<(u32, u32)> = Vec::new();
    let own = |at: Option<&std::path::Path>| at.is_none() || at == file.map(std::path::Path::new);
    for c in parsed.conditionals().filter(|c| own(c.source_file())) {
        let start = u32::try_from(c.start_line()).unwrap_or(u32::MAX);
        if c.is_inline() {
            if !c.is_active() {
                inactive.push((start, start));
            }
            continue;
        }
        out.push(PageRow { start, end: start, kind: "line" });
        let end = c.end_line().map(|e| u32::try_from(e).unwrap_or(u32::MAX));
        if let Some(end) = end {
            out.push(PageRow { start: end, end, kind: "line" });
        }
        if !c.is_active() {
            inactive.push((start + 1, end.map_or(last, |e| e - 1)));
        }
    }
    let within = |line: u32| inactive.iter().any(|&(from, to)| from <= line && line <= to);
    out.retain(|r| !within(r.start));
    for line in (1..=last).filter(|&line| within(line)) {
        out.push(PageRow { start: line, end: line, kind: "inactive" });
    }
    out.sort_by(|a, b| a.start.cmp(&b.start).then(b.end.cmp(&a.end)).then(a.kind.cmp(b.kind)));
    out.dedup();
    out
}

fn push(out: &mut Vec<PageRow>, loc: LocationRef<'_>, kind: &'static str) {
    let start = loc.start().line();
    out.push(PageRow { start, end: loc.end().line().max(start), kind });
}

fn kind_of(kind: &BlockKind<'_>) -> &'static str {
    match kind {
        BlockKind::Paragraph(p) => match p.style() {
            Some("literal" | "listing" | "source") => "code",
            Some("pass") => "html",
            Some("stem" | "latexmath" | "asciimath") => "math",
            Some("comment") => "comment",
            _ => "paragraph",
        },
        BlockKind::Comment(_) | BlockKind::DelimitedComment(_) => "comment",
        BlockKind::Section(_) | BlockKind::Example(_) | BlockKind::Open(_) | BlockKind::Sidebar(_) | BlockKind::Admonition(_) => "container",
        BlockKind::DiscreteHeading(_) => "heading",
        BlockKind::Table(_) => "table",
        BlockKind::Listing(_) | BlockKind::Literal(_) => "code",
        BlockKind::Stem(_) => "math",
        BlockKind::Quote(_) | BlockKind::Verse(_) => "quote",
        BlockKind::Passthrough(_) => "html",
        BlockKind::UnorderedList(_) | BlockKind::OrderedList(_) | BlockKind::CalloutList(_) | BlockKind::DescriptionList(_) => "list",
        BlockKind::ThematicBreak(_) | BlockKind::PageBreak(_) => "line",
        _ => "other",
    }
}

fn collect<'d>(blocks: impl Iterator<Item = BlockRef<'d>>, out: &mut Vec<PageRow>, depth: usize) {
    for b in blocks {
        // A block an include brought in stands on no line of this file; a section it opens
        // still holds the file's own blocks after the include.
        let own = b.location().start().include_chain().is_none();
        let kind = b.kind();
        if own {
            push(out, b.location(), kind_of(&kind));
        }
        if depth >= MAX_DEPTH {
            continue;
        }
        let depth = depth + 1;
        match kind {
            BlockKind::Section(s) => {
                if own {
                    let line = s.location().start().line();
                    let line = s.title().and_then(|t| t.inlines().next()).map_or(line, |first| first.location().start().line().max(line));
                    out.push(PageRow { start: line, end: line, kind: "heading" });
                }
                collect(s.blocks(), out, depth);
            }
            BlockKind::Admonition(d) => collect(d.blocks(), out, depth),
            BlockKind::Example(d) => collect(d.blocks(), out, depth),
            BlockKind::Open(d) => collect(d.blocks(), out, depth),
            BlockKind::Sidebar(d) => collect(d.blocks(), out, depth),
            BlockKind::Quote(d) => collect(d.blocks(), out, depth),
            BlockKind::Table(t) => {
                for cell in t.header().into_iter().chain(t.rows()).chain(t.footer()).flat_map(|r| r.cells()) {
                    collect(cell.blocks(), out, depth);
                }
            }
            BlockKind::UnorderedList(l) => items(l.items(), out, depth),
            BlockKind::OrderedList(l) => items(l.items(), out, depth),
            BlockKind::CalloutList(l) => {
                for item in l.items() {
                    push(out, item.location(), "list");
                    collect(item.blocks(), out, depth);
                }
            }
            BlockKind::DescriptionList(l) => {
                for item in l.items() {
                    push(out, item.location(), "list");
                    if let Some(definition) = item.definition() {
                        collect(definition.blocks(), out, depth);
                    }
                }
            }
            _ => {}
        }
    }
}

fn items<'d>(items: impl Iterator<Item = ListItemRef<'d>>, out: &mut Vec<PageRow>, depth: usize) {
    for item in items {
        push(out, item.location(), "list");
        collect(item.blocks(), out, depth);
    }
}

#[cfg(test)]
mod tests {
    use acdc_parser::{IncludeLoader, Options, SafeMode};

    use super::*;

    fn rows_of(source: &str, file: Option<&str>) -> Vec<(u32, u32, &'static str)> {
        let options = Options::builder().with_safe_mode(SafeMode::Unsafe).with_include_loader(IncludeLoader::System).build();
        let options = options.unwrap_or_else(|e| panic!("options: {e}"));
        let parsed = match file {
            Some(file) => acdc_parser::parse_file_text(source, file, &options),
            None => acdc_parser::parse(source, &options),
        };
        let parsed = parsed.unwrap_or_else(|e| panic!("parse {source:?}: {e}"));
        page_rows(&parsed, source, file).into_iter().map(|r| (r.start, r.end, r.kind)).collect()
    }

    #[test]
    fn every_line_of_the_file_is_named_by_the_block_the_page_draws_it_in() {
        let cases: &[(&str, &str, &[(u32, u32, &str)])] = &[
            ("a line comment", "a\n\n// note\n\nb\n", &[(1, 1, "paragraph"), (3, 3, "comment"), (5, 5, "paragraph")]),
            ("a comment block", "a\n\n////\nx\n\ny\n////\n\nb\n", &[(1, 1, "paragraph"), (3, 7, "comment"), (9, 9, "paragraph")]),
            (
                "a conditional that does not hold: its lines, blank ones too, each a block",
                "a\n\nifdef::nope[]\nhidden\n\nmore\nendif::[]\n\nb\n",
                &[(1, 1, "paragraph"), (3, 3, "line"), (4, 4, "inactive"), (5, 5, "inactive"), (6, 6, "inactive"), (7, 7, "line"), (9, 9, "paragraph")],
            ),
            (
                "a conditional that holds: its text on its own lines",
                "a\n\nifndef::nope[]\nshown\nendif::[]\n\nb\n",
                &[(1, 1, "paragraph"), (3, 3, "line"), (4, 4, "paragraph"), (5, 5, "line"), (7, 7, "paragraph")],
            ),
            ("a one-line conditional that does not hold", "a\n\nifdef::nope[hidden text]\n\nb\n", &[(1, 1, "paragraph"), (3, 3, "inactive"), (5, 5, "paragraph")]),
            (
                "a conditional inside one that does not hold",
                "ifdef::nope[]\nifdef::other[]\nx\nendif::[]\nendif::[]\n\n----\ncode\n----\n",
                &[(1, 1, "line"), (2, 2, "inactive"), (3, 3, "inactive"), (4, 4, "inactive"), (5, 5, "line"), (7, 9, "code")],
            ),
            ("a listing", "----\nx\n\ny\n----\n", &[(1, 5, "code")]),
            ("a source block with its title", ".T\n[source,ruby]\n----\nx\n----\n", &[(1, 5, "code")]),
            ("a literal", "....\nx\n....\n", &[(1, 3, "code")]),
            ("a literal paragraph", " x\n\n y\n", &[(1, 1, "code"), (3, 3, "code")]),
            ("a passthrough", "++++\n<b>x</b>\n++++\n", &[(1, 3, "html")]),
            ("a stem block", "[stem]\n++++\nx^2\n++++\n", &[(1, 4, "math")]),
            ("a quote", "____\nq\n____\n", &[(1, 3, "quote"), (2, 2, "paragraph")]),
            ("a verse", "[verse]\n____\nv\n\nw\n____\n", &[(1, 6, "quote")]),
            ("a sidebar", "****\ns\n****\n", &[(1, 3, "container"), (2, 2, "paragraph")]),
            ("an example", "====\ne\n====\n", &[(1, 3, "container"), (2, 2, "paragraph")]),
            ("an open block", "--\no\n--\n", &[(1, 3, "container"), (2, 2, "paragraph")]),
            ("an admonition", "[NOTE]\n====\nn\n====\n", &[(1, 4, "container"), (3, 3, "paragraph")]),
            ("a table: its cells' blocks", "|===\n|a |b\n\n|c |d\n|===\n", &[(1, 5, "table"), (2, 2, "paragraph"), (4, 4, "paragraph")]),
            ("a list", "* a\n* b\n", &[(1, 2, "list"), (1, 1, "list"), (2, 2, "list")]),
            ("a section", "== S\n\npara\n", &[(1, 3, "container"), (1, 1, "heading"), (3, 3, "paragraph")]),
            ("a thematic break", "a\n\n'''\n\nb\n", &[(1, 1, "paragraph"), (3, 3, "line"), (5, 5, "paragraph")]),
        ];
        let mut failed = Vec::new();
        for (name, source, want) in cases {
            let got = rows_of(source, None);
            if got != *want {
                failed.push(format!("{name}: {source:?}\n  want {want:?}\n  got  {got:?}"));
            }
        }
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    }

    #[test]
    fn an_include_is_its_directive_line_and_the_lines_after_it_stay_the_files_own() {
        let dir = std::env::temp_dir().join(format!("acdc-page-rows-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join("ch.adoc"), "== C\n\ntext\n\n----\ncode\n----\n").unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(dir.join("cond.adoc"), "ifdef::nope[]\nq\nendif::[]\n").unwrap_or_else(|e| panic!("{e}"));
        let main = dir.join("main.adoc");
        let cases: &[(&str, &str, &[(u32, u32, &str)])] = &[
            ("a file that is read", "a\n\ninclude::ch.adoc[]\n\n----\nafter\n----\n", &[(1, 1, "paragraph"), (3, 3, "other"), (5, 7, "code")]),
            (
                "a file that is not there: the placeholder asciidoctor draws on its line",
                "a\n\ninclude::missing.adoc[]\n\nb\n",
                &[(1, 1, "paragraph"), (3, 3, "other"), (3, 3, "paragraph"), (5, 5, "paragraph")],
            ),
            ("a file whose conditional does not hold: no line of this file", "a\nb\n\ninclude::cond.adoc[]\n\nc\n", &[(1, 2, "paragraph"), (4, 4, "other"), (6, 6, "paragraph")]),
            (
                "a file whose section holds the file's own blocks after it",
                "a\n\ninclude::ch.adoc[]\n\n----\nafter\n----\n\nifdef::nope[]\nx\nendif::[]\n\nz\n",
                &[(1, 1, "paragraph"), (3, 3, "other"), (5, 7, "code"), (9, 9, "line"), (10, 10, "inactive"), (11, 11, "line"), (13, 13, "paragraph")],
            ),
        ];
        let mut failed = Vec::new();
        for (name, source, want) in cases {
            let got = rows_of(source, main.to_str());
            if got != *want {
                failed.push(format!("{name}: {source:?}\n  want {want:?}\n  got  {got:?}"));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    }
}
