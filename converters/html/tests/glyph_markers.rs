//! Glyph export: every block, table cell, text run and inline node of the tree
//! has exactly one marker pair in the HTML, in tree order; the chain of include
//! targets is written on content that came from another file.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error as StdError,
    fs,
    path::{Path, PathBuf},
};

use acdc_converters_core::Options;
use acdc_converters_dev::fixtures::parse_fixture;
use acdc_converters_html::{
    Converter, HtmlVariant, RenderOptions, RunField, glyph_block_kind, glyph_inline_kind,
};
use acdc_parser::{
    Options as ParserOptions, ParseResult, SafeMode,
    ast::{BlockKind, ContentOwnerRef, ContentRef, ContentRole, DocumentRef, LocationRef, StructuralRef},
    parse, parse_file,
};

type Error = Box<dyn StdError>;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Mark {
    kind: String,
    start: usize,
    end: usize,
    chain: String,
    depth: usize,
}

#[derive(Debug, Default)]
struct Scan {
    blocks: Vec<Mark>,
    /// Per block marker, the block table's kind it carries (`Kind/page`).
    pages: Vec<Option<String>>,
    runs: Vec<Mark>,
    inlines: Vec<Mark>,
    headers: usize,
    nesting_errors: usize,
    inside_tag: usize,
    escaped: usize,
}

fn chain_of(location: LocationRef<'_>) -> String {
    location
        .start()
        .include_chain()
        .map(|targets| targets.map(encode_target).collect::<Vec<_>>().join(">"))
        .unwrap_or_default()
}

fn encode_target(target: &str) -> String {
    let mut out = String::new();
    for c in target.chars() {
        match c {
            '%' => out.push_str("%25"),
            ' ' => out.push_str("%20"),
            '-' => out.push_str("%2D"),
            '>' => out.push_str("%3E"),
            _ => out.push(c),
        }
    }
    out
}

fn decode_target(target: &str) -> String {
    target
        .replace("%20", " ")
        .replace("%2D", "-")
        .replace("%3E", ">")
        .replace("%25", "%")
}

/// Where what runs from `first` to `last` ends in the file it starts in: one that ends in another
/// file is marked by its start alone.
fn end_of(first: LocationRef<'_>, last: LocationRef<'_>) -> usize {
    let chain = |at: acdc_parser::ast::PositionRef<'_>| at.include_chain().map(|chain| chain.map(str::to_string).collect::<Vec<_>>());
    if chain(first.start()) == chain(last.end()) { last.absolute_end() } else { first.absolute_start() }
}

/// The line of this file a place stands on: for what an include brought in, its directive's.
fn line_here(at: acdc_parser::ast::PositionRef<'_>) -> u32 {
    at.include_line().unwrap_or_else(|| at.line())
}

fn mark(location: LocationRef<'_>, kind: &str, depth: usize) -> Mark {
    Mark {
        kind: kind.to_string(),
        start: location.absolute_start(),
        end: end_of(location, location),
        chain: chain_of(location),
        depth,
    }
}

/// Blocks and table cells in tree order, each with its depth among them.
fn tree_blocks(document: DocumentRef<'_>) -> Vec<Mark> {
    fn walk(node: StructuralRef<'_>, depth: usize, out: &mut Vec<Mark>) {
        for child in node.children() {
            match child {
                StructuralRef::Block(block) => {
                    out.push(mark(block.location(), glyph_block_kind(&block.kind()), depth));
                    walk(child, depth + 1, out);
                }
                StructuralRef::TableCell(cell) => {
                    out.push(mark(cell.location(), "TableCell", depth));
                    walk(child, depth + 1, out);
                }
                StructuralRef::ListItem(item) => {
                    out.push(mark(item.location(), "Item", depth));
                    walk(child, depth + 1, out);
                }
                StructuralRef::DescriptionListItem(item) => {
                    out.push(mark(item.location(), "Item", depth));
                    walk(child, depth + 1, out);
                }
                StructuralRef::CalloutListItem(item) => {
                    out.push(mark(item.location(), "Item", depth));
                    walk(child, depth + 1, out);
                }
                _ => walk(child, depth, out),
            }
        }
    }
    let mut out = Vec::new();
    walk(StructuralRef::from(document), 0, &mut out);
    out
}

/// Fields that are not a run of their own on the page: content nested in an
/// inline node or an anchor (drawn inside the enclosing run), comments, text
/// acdc writes into an attribute or as attribute text (alt, reference label,
/// an admonition's or quote's caption), and break titles, which are not shown.
fn not_a_run(owner: ContentOwnerRef<'_>, role: ContentRole) -> bool {
    match owner {
        ContentOwnerRef::Structural(StructuralRef::Block(block)) => match block.kind() {
            BlockKind::Comment(_) | BlockKind::DelimitedComment(_) => true,
            BlockKind::Admonition(_) | BlockKind::Quote(_) => {
                matches!(role, ContentRole::Caption | ContentRole::ReferenceText)
            }
            BlockKind::PageBreak(_) | BlockKind::ThematicBreak(_) => matches!(role, ContentRole::Title),
            _ => matches!(role, ContentRole::Alt | ContentRole::ReferenceText),
        },
        ContentOwnerRef::Structural(_) => matches!(role, ContentRole::ReferenceText),
        _ => true,
    }
}

fn owner_name(owner: ContentOwnerRef<'_>) -> String {
    match owner {
        ContentOwnerRef::Structural(StructuralRef::Block(b)) => glyph_block_kind(&b.kind()).to_string(),
        ContentOwnerRef::Structural(StructuralRef::Header(_)) => "Header".to_string(),
        ContentOwnerRef::Structural(StructuralRef::ListItem(_)) => "ListItem".to_string(),
        ContentOwnerRef::Structural(StructuralRef::DescriptionListTerm(_)) => "DescriptionTerm".to_string(),
        ContentOwnerRef::Structural(StructuralRef::CalloutListItem(_)) => "CalloutItem".to_string(),
        ContentOwnerRef::Structural(StructuralRef::TableCell(_)) => "TableCell".to_string(),
        ContentOwnerRef::Structural(_) => "structural".to_string(),
        ContentOwnerRef::Inline(i) => format!("inline {}", glyph_inline_kind(&i.kind())),
        ContentOwnerRef::Anchor(_) => "anchor".to_string(),
        _ => "other".to_string(),
    }
}

/// Text runs and inline nodes of every content field the HTML draws, each
/// with the role and owner of its field.
fn tree_text(document: DocumentRef<'_>) -> (Vec<(Mark, String)>, Vec<(Mark, String)>) {
    let mut runs = Vec::new();
    let mut inlines = Vec::new();
    let no_header = document.attributes().get("noheader").is_some();
    for field in document.content_occurrences() {
        if not_a_run(field.owner(), field.role()) {
            continue;
        }
        if no_header && matches!(field.owner(), ContentOwnerRef::Structural(StructuralRef::Header(_))) {
            continue;
        }
        let role = format!("{:?}/{}", field.role(), owner_name(field.owner()));
        let nodes: Vec<_> = field.content().inlines().collect();
        if let (Some(first), Some(last)) = (nodes.first(), nodes.last()) {
            let run = Mark {
                kind: String::new(),
                start: first.location().absolute_start(),
                end: end_of(first.location(), last.location()),
                chain: chain_of(first.location()),
                depth: 0,
            };
            runs.push((run, role.clone()));
        }
        for node in nodes {
            inlines.push((mark(node.location(), glyph_inline_kind(&node.kind()), 0), role.clone()));
        }
    }
    // The footnotes list draws each registered note's body as a run of its own, `nofootnotes` or not.
    {
        for note in document.footnotes() {
            let nodes: Vec<_> = note.content().inlines().collect();
            if let (Some(first), Some(last)) = (nodes.first(), nodes.last()) {
                runs.push((
                    Mark { kind: String::new(), start: first.location().absolute_start(), end: end_of(first.location(), last.location()), chain: chain_of(first.location()), depth: 0 },
                    "Body/FootnoteDefinition".to_string(),
                ));
            }
            for node in nodes {
                inlines.push((mark(node.location(), glyph_inline_kind(&node.kind()), 0), "Body/FootnoteDefinition".to_string()));
            }
        }
    }
    (runs, inlines)
}

/// Per role, how many tree marks the HTML drew a different number of times,
/// and per kind, how many HTML marks the tree does not have.
fn tally(tree: &[(Mark, String)], html: &[Mark], into: &mut BTreeMap<String, usize>) {
    let marks: Vec<Mark> = tree.iter().map(|(m, _)| m.clone()).collect();
    let (a, b) = (multiset(&marks), multiset(html));
    for (m, role) in tree {
        let drawn = b.get(m).copied().unwrap_or(0);
        if drawn != a[m] {
            *into.entry(format!("{role} {} drawn {}", m.kind, drawn.min(2))).or_insert(0) += 1;
        }
    }
    for (m, n) in &b {
        if !a.contains_key(*m) {
            *into.entry(format!("not in tree: {}", m.kind)).or_insert(0) += *n as usize;
        }
    }
}

fn scan(html: &str) -> Scan {
    let mut out = Scan {
        escaped: ["&lt;!--B ", "&lt;!--L ", "&lt;!--T ", "&lt;!--I ", "&lt;!--H"]
            .iter()
            .map(|m| html.matches(m).count())
            .sum(),
        ..Scan::default()
    };
    let bytes = html.as_bytes();
    let mut stack: Vec<char> = Vec::new();
    let mut in_tag = false;
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i..].starts_with(b"<!--") {
            let Some(end) = html[i..].find("-->") else {
                out.nesting_errors += 1;
                break;
            };
            let body = &html[i + 4..i + end];
            let mut parts = body.split(' ');
            let tag = parts.next().unwrap_or("");
            let depth = stack.iter().filter(|&&c| c == 'B' || c == 'L').count();
            let number = |v: Option<&str>| v.and_then(|v| v.parse().ok()).unwrap_or(usize::MAX);
            match tag {
                "B" | "L" | "I" | "T" | "H" => {
                    if in_tag {
                        out.inside_tag += 1;
                    }
                    let token = match tag {
                        "T" | "H" => "",
                        "L" => "Item",
                        _ => parts.next().unwrap_or(""),
                    };
                    let (kind, page) = token.split_once('/').map_or((token.to_string(), None), |(k, p)| (k.to_string(), Some(p.to_string())));
                    let start = number(parts.next());
                    let end = number(parts.next());
                    let chain = parts.next().and_then(|c| c.strip_prefix('@')).unwrap_or("").to_string();
                    let found = Mark { kind, start, end, chain, depth };
                    match tag {
                        "B" | "L" => {
                            out.blocks.push(found);
                            out.pages.push(page);
                        }
                        "T" => out.runs.push(Mark { depth: 0, ..found }),
                        "I" => out.inlines.push(Mark { depth: 0, ..found }),
                        _ => out.headers += 1,
                    }
                    stack.push(tag.chars().next().unwrap_or('?'));
                }
                "/B" | "/L" | "/I" | "/T" | "/H" | "/F" => {
                    if stack.pop() != tag.chars().nth(1) {
                        out.nesting_errors += 1;
                    }
                }
                // A footnotes-list entry is cut out on its own (compose `footnote_entries`): it
                // starts outside any tag a unit before it left open.
                "F" => {
                    if depth > 0 || stack.iter().any(|&c| c == 'T' || c == 'I' || c == 'F') {
                        out.nesting_errors += 1;
                    }
                    in_tag = false;
                    stack.push('F');
                }
                _ => {}
            }
            i += end + 3;
            continue;
        }
        if bytes[i] == b'<' && bytes.get(i + 1).is_some_and(|b| b.is_ascii_alphabetic() || *b == b'/') {
            in_tag = true;
        } else if bytes[i] == b'>' {
            in_tag = false;
        }
        i += 1;
    }
    out.nesting_errors += stack.len();
    out
}

fn render(document: DocumentRef<'_>, glyph_export: bool) -> Result<String, Error> {
    let converter = Converter::new_with_variant(
        Options::builder().safe_mode(SafeMode::Unsafe).build(),
        ParserOptions::builder().with_safe_mode(SafeMode::Unsafe),
        HtmlVariant::Standard,
    )?;
    Ok(converter.convert_to_string(
        document,
        &RenderOptions {
            embedded: true,
            glyph_export,
            source_dir: document
                .attributes()
                .get("docdir")
                .and_then(|value| value.text())
                .map(PathBuf::from),
            ..RenderOptions::default()
        },
    )?)
}

fn adoc_files(directory: &Path, out: &mut Vec<PathBuf>) -> Result<(), Error> {
    for entry in fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            adoc_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "adoc") {
            out.push(path);
        }
    }
    Ok(())
}

/// Every fixture document of the HTML converter and of the parser.
fn corpus() -> Result<Vec<(PathBuf, ParseResult)>, Error> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut paths = Vec::new();
    adoc_files(&root.join("tests/fixtures/source"), &mut paths)?;
    adoc_files(&root.join("../../acdc-parser/tests/fixtures"), &mut paths)?;
    paths.sort();
    let mut parsed = Vec::new();
    for path in paths {
        if path.components().any(|c| c.as_os_str() == "includes") {
            continue;
        }
        if let Ok(result) = parse_fixture(&path) {
            parsed.push((path, result));
        }
    }
    assert!(parsed.len() > 900, "corpus too small: {}", parsed.len());
    Ok(parsed)
}

fn multiset(marks: &[Mark]) -> BTreeMap<&Mark, i64> {
    let mut map = BTreeMap::new();
    for m in marks {
        *map.entry(m).or_insert(0) += 1;
    }
    map
}

/// Differences of the blocks (exact sequence) and of runs and inline nodes (exact multisets).
fn pairing_failures(document: DocumentRef<'_>, html: &str) -> Vec<String> {
    let found = scan(html);
    let mut failures = Vec::new();
    if found.nesting_errors + found.inside_tag + found.escaped > 0 {
        failures.push(format!(
            "nesting {} inside a tag {} escaped {}",
            found.nesting_errors, found.inside_tag, found.escaped
        ));
    }
    let blocks = tree_blocks(document);
    if blocks != found.blocks {
        let at = blocks.iter().zip(&found.blocks).position(|(a, b)| a != b);
        failures.push(format!(
            "blocks: tree {} vs html {}, first difference {:?}: {:?} vs {:?}",
            blocks.len(),
            found.blocks.len(),
            at,
            at.and_then(|i| blocks.get(i)),
            at.and_then(|i| found.blocks.get(i))
        ));
    }
    let (runs, inlines) = tree_text(document);
    let runs: Vec<Mark> = runs.into_iter().map(|(m, _)| m).collect();
    let inlines: Vec<Mark> = inlines.into_iter().map(|(m, _)| m).collect();
    for (what, tree, html) in [("runs", &runs, &found.runs), ("inlines", &inlines, &found.inlines)] {
        let (a, b) = (multiset(tree), multiset(html));
        let missing: Vec<_> = a
            .iter()
            .filter(|(k, n)| b.get(*k).copied().unwrap_or(0) != **n)
            .map(|(k, n)| (k, n, b.get(*k).copied().unwrap_or(0)))
            .take(3)
            .collect();
        let extra: Vec<_> = b.iter().filter(|(k, _)| !a.contains_key(*k)).take(3).collect();
        if !missing.is_empty() || !extra.is_empty() {
            failures.push(format!("{what}: tree {} html {}; differing {missing:?}; not in tree {extra:?}", tree.len(), html.len()));
        }
    }
    failures
}

#[test]
fn blocks_pair_one_to_one_in_order() -> Result<(), Error> {
    let mut bad = Vec::new();
    let mut total = 0;
    for (path, parsed) in corpus()? {
        let html = render(parsed.document(), true)?;
        let found = scan(&html);
        let blocks = tree_blocks(parsed.document());
        total += blocks.len();
        if blocks != found.blocks || found.nesting_errors > 0 {
            bad.push(format!("{}: tree {} html {}", path.display(), blocks.len(), found.blocks.len()));
        }
    }
    assert!(total > 13_000, "blocks walked: {total}");
    assert!(bad.is_empty(), "{} files: {:#?}", bad.len(), &bad[..bad.len().min(20)]);
    Ok(())
}

/// In `tree_blocks` order, the lines of this file a block stands on (a discrete heading on its
/// title's line, as the block table puts it); None for a table cell, a list item and a block an
/// include brought in.
fn tree_block_lines(document: DocumentRef<'_>) -> Vec<Option<(u32, u32)>> {
    fn walk(node: StructuralRef<'_>, out: &mut Vec<Option<(u32, u32)>>) {
        for child in node.children() {
            match child {
                StructuralRef::Block(block) => {
                    let at = block.location();
                    let start = match block.kind() {
                        BlockKind::DiscreteHeading(_) => block
                            .title()
                            .and_then(|t| t.inlines().next())
                            .map_or(at.start().line(), |first| line_here(first.location().start()).max(at.start().line())),
                        _ => at.start().line(),
                    };
                    let own = at.start().include_chain().is_none();
                    out.push(own.then(|| (start, line_here(at.end()).max(start))));
                    walk(child, out);
                }
                StructuralRef::TableCell(_)
                | StructuralRef::ListItem(_)
                | StructuralRef::DescriptionListItem(_)
                | StructuralRef::CalloutListItem(_) => {
                    out.push(None);
                    walk(child, out);
                }
                _ => walk(child, out),
            }
        }
    }
    let mut out = Vec::new();
    walk(StructuralRef::from(document), &mut out);
    out
}

/// Every block marker carries the kind the block table gives its block (`page_rows`, DECISIONS
/// 597): the reader of a marker and the block table never answer "what block is this" apart.
#[test]
fn block_markers_carry_the_block_tables_kind() -> Result<(), Error> {
    let mut bad = Vec::new();
    let mut checked = 0;
    let mut kinds = BTreeSet::new();
    for (path, parsed) in corpus()? {
        let html = render(parsed.document(), true)?;
        let found = scan(&html);
        let lines = tree_block_lines(parsed.document());
        // Pairing is `blocks_pair_one_to_one_in_order`'s.
        if lines.len() != found.blocks.len() {
            continue;
        }
        let source = fs::read_to_string(&path)?;
        let rows = acdc_converters_core::page_rows::page_rows(&parsed, &source, None);
        for (at, (mark, page)) in lines.iter().zip(found.blocks.iter().zip(&found.pages)) {
            let Some((start, end)) = at else { continue };
            let table: Vec<&str> = rows.iter().filter(|r| r.start == *start && r.end == *end).map(|r| r.kind).collect();
            if table.is_empty() {
                continue;
            }
            checked += 1;
            match page {
                Some(p) if table.contains(&p.as_str()) => {
                    kinds.insert(p.clone());
                }
                _ => bad.push(format!("{}: {} at {start}-{end}: marker {page:?}, block table {table:?}", path.display(), mark.kind)),
            }
        }
    }
    assert!(checked > 10_000, "blocks checked: {checked}");
    assert!(bad.is_empty(), "{} blocks of {checked}: {:#?}", bad.len(), &bad[..bad.len().min(20)]);
    for kind in ["code", "comment", "container", "heading", "html", "line", "list", "math", "paragraph", "quote", "section", "table"] {
        assert!(kinds.contains(kind), "no block of kind {kind} in the corpus");
    }
    Ok(())
}

#[test]
fn runs_and_inlines_pair() -> Result<(), Error> {
    let mut bad = Vec::new();
    let mut by_role = BTreeMap::new();
    for (path, parsed) in corpus()? {
        let html = render(parsed.document(), true)?;
        let failures = pairing_failures(parsed.document(), &html);
        if !failures.is_empty() {
            let found = scan(&html);
            let (runs, inlines) = tree_text(parsed.document());
            tally(&runs, &found.runs, &mut by_role);
            tally(&inlines, &found.inlines, &mut by_role);
        }
        for failure in failures {
            bad.push(format!("{}: {failure}", path.display()));
        }
    }
    assert!(bad.is_empty(), "{} failures by role: {by_role:#?}\nfirst: {:#?}", bad.len(), &bad[..bad.len().min(10)]);
    Ok(())
}

/// The name a run of `owner`'s `role` carries; a term's without its number.
fn field_name(owner: ContentOwnerRef<'_>, role: ContentRole) -> &'static str {
    match role {
        ContentRole::Body => "inlines",
        ContentRole::ListPrincipal if matches!(owner, ContentOwnerRef::Structural(StructuralRef::DescriptionListDefinition(_))) => "definition",
        ContentRole::ListPrincipal => "principal",
        ContentRole::Title => "title",
        ContentRole::Subtitle => "subtitle",
        ContentRole::Caption => "caption",
        ContentRole::Attribution => "attribution",
        ContentRole::CiteTitle => "citetitle",
        ContentRole::DescriptionTerm => "term",
        _ => "",
    }
}

/// Every text run in `html`: its span, whether an include brought it in, and the field its marker
/// names, nothing when it names none.
fn run_fields(html: &str) -> Vec<(usize, usize, bool, &str)> {
    html.split("<!--T ")
        .skip(1)
        .filter_map(|rest| {
            let mut parts = rest.split("-->").next()?.split(' ');
            let (start, end) = (parts.next()?.parse().ok()?, parts.next()?.parse().ok()?);
            let mut next = parts.next();
            let included = next.is_some_and(|chain| chain.starts_with('@'));
            if included {
                next = parts.next();
            }
            Some((start, end, included, next.unwrap_or("")))
        })
        .collect()
}

/// The runs `document` draws, a term's without its number, and the fields of its tree, both sorted.
type Named = Vec<(usize, usize, bool, String)>;
fn drawn_and_written(document: DocumentRef<'_>) -> Result<(Named, Named), Error> {
    let html = render(document, true)?;
    let mut drawn: Named = run_fields(&html).into_iter().map(|(start, end, included, field)| (start, end, included, field.split('/').next().unwrap_or("").to_string())).collect();
    let no_header = document.attributes().get("noheader").is_some();
    let named = |content: ContentRef<'_>, name: &str| {
        let mut inlines = content.inlines();
        let first = inlines.next()?;
        let last = inlines.last().unwrap_or(first);
        Some((first.location().absolute_start(), end_of(first.location(), last.location()), !chain_of(first.location()).is_empty(), name.to_string()))
    };
    let mut written: Named = document
        .content_occurrences()
        .filter(|field| !not_a_run(field.owner(), field.role()))
        .filter(|field| !(no_header && matches!(field.owner(), ContentOwnerRef::Structural(StructuralRef::Header(_)))))
        .filter_map(|field| named(field.content(), field_name(field.owner(), field.role())))
        .chain(document.footnotes().filter_map(|note| named(note.content(), "inlines")))
        .collect();
    drawn.sort();
    written.sort();
    Ok((drawn, written))
}

// Each file of the corpus, read as the page's own and through an include.
#[test]
fn every_run_says_which_field_it_draws() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let main = dir.path().join("main.adoc");
    let options = ParserOptions::builder().with_safe_mode(SafeMode::Unsafe).build()?;
    let (mut bad, mut seen) = (Vec::new(), BTreeMap::<(bool, String), usize>::new());
    let mut check = |how: &str, path: &Path, document: DocumentRef<'_>| -> Result<(), Error> {
        let (drawn, written) = drawn_and_written(document)?;
        for (_, _, included, field) in &drawn {
            *seen.entry((*included, field.clone())).or_default() += 1;
        }
        if drawn != written {
            let first = drawn.iter().zip(&written).find(|(a, b)| a != b);
            bad.push(format!("{} {how}: {} runs for {} fields, first {first:?}", path.display(), drawn.len(), written.len()));
        }
        Ok(())
    };
    for (path, own) in corpus()? {
        check("itself", &path, own.document())?;
        for (how, before) in [("included", ""), ("included below a paragraph", "Before.\n\n")] {
            fs::write(&main, format!("{before}include::{}[]\n", path.display()))?;
            let Ok(parsed) = parse_file(&main, &options) else { continue };
            check(how, &path, parsed.document())?;
        }
    }
    assert!(bad.is_empty(), "{} wrong of {seen:?}, first: {:#?}", bad.len(), &bad[..bad.len().min(10)]);
    let names: BTreeSet<(bool, String)> = [false, true].into_iter().flat_map(|included| RunField::ALL.into_iter().map(move |field| (included, field.name().to_string()))).collect();
    assert_eq!(seen.into_keys().collect::<BTreeSet<_>>(), names, "the corpus draws one of each, its own and included");
    Ok(())
}

#[test]
fn a_term_says_its_number() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    let list = "Alpha::\nBravo::\n  Charlie\nDelta:: Echo\n";
    for style in ["", "[horizontal]\n", "[qanda]\n"] {
        fs::write(dir.path().join("part.adoc"), format!("{style}{list}"))?;
        for (included, page) in [(false, format!("Before.\n\n{style}{list}")), (true, format!("Before.\n\ninclude::part.adoc[]\n\n// {}\n", "x".repeat(300)))] {
            fs::write(dir.path().join("main.adoc"), page)?;
            let parsed = parse_file(dir.path().join("main.adoc"), &ParserOptions::builder().with_safe_mode(SafeMode::Unsafe).build()?)?;
            let html = render(parsed.document(), true)?;
            let fields: Vec<_> = run_fields(&html).into_iter().map(|run| (run.2, run.3)).collect();
            assert_eq!(fields, [(false, "inlines"), (included, "term/0"), (included, "term/1"), (included, "definition"), (included, "term/0"), (included, "definition")], "{style} included {included}");
        }
    }
    Ok(())
}

/// Decoded text between a marker's open and close comments, tags removed.
fn drawn_text(html: &str) -> Vec<(String, usize, usize, String)> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(open) = rest.find("<!--I Plain ") {
        let tail = &rest[open + 12..];
        let Some(head_end) = tail.find("-->") else { break };
        let mut parts = tail[..head_end].split(' ');
        let start = parts.next().and_then(|v| v.parse().ok()).unwrap_or(usize::MAX);
        let end = parts.next().and_then(|v| v.parse().ok()).unwrap_or(usize::MAX);
        let chain = parts.next().and_then(|c| c.strip_prefix('@')).unwrap_or("").to_string();
        let body = &tail[head_end + 3..];
        let close = body.find("<!--/I-->").unwrap_or(body.len());
        let mut text = String::new();
        let mut in_tag = false;
        for c in body[..close].chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => text.push(c),
                _ => {}
            }
        }
        let text = text.replace("&lt;", "<").replace("&gt;", ">").replace("&amp;", "&");
        out.push((chain, start, end, text));
        rest = &body[close..];
    }
    out
}

#[test]
fn include_chain_marks_only_included_content() -> Result<(), Error> {
    let dir = tempfile::tempdir()?;
    fs::write(
        dir.path().join("main.adoc"),
        "Alpha bravo.\n\ninclude::part one.adoc[]\n\nCharlie delta.\n\ninclude::part one.adoc[]\n\nEcho line\ninclude::tail.adoc[]\nFoxtrot line.\n",
    )?;
    fs::write(dir.path().join("part one.adoc"), "Golf hotel.\n\ninclude::sub-part.adoc[]\n")?;
    fs::write(dir.path().join("sub-part.adoc"), "India juliett.\n")?;
    fs::write(dir.path().join("tail.adoc"), "Kilo lima\n")?;
    let parsed = parse_file(
        dir.path().join("main.adoc"),
        &ParserOptions::builder().with_safe_mode(SafeMode::Unsafe).build()?,
    )?;
    let html = render(parsed.document(), true)?;
    assert!(pairing_failures(parsed.document(), &html).is_empty(), "{:?}", pairing_failures(parsed.document(), &html));
    let mut seen = Vec::new();
    for (chain, start, end, text) in drawn_text(&html) {
        let file = if chain.is_empty() {
            "main.adoc".to_string()
        } else {
            chain.split('>').map(decode_target).last().unwrap_or_default()
        };
        let source = fs::read_to_string(dir.path().join(&file))?;
        let at = source.get(start..=end).unwrap_or("<out of range>");
        assert_eq!(at, text, "{file} {start}..={end} chain {chain:?}");
        seen.push((chain, text));
    }
    let chains: Vec<&str> = seen.iter().map(|(c, _)| c.as_str()).collect();
    assert_eq!(
        chains[..6],
        ["", "part%20one.adoc", "part%20one.adoc>sub%2Dpart.adoc", "", "part%20one.adoc", "part%20one.adoc>sub%2Dpart.adoc"],
        "{seen:#?}"
    );
    assert!(chains[6..].contains(&"tail.adoc"), "{seen:#?}");
    Ok(())
}

#[test]
fn standard_output_has_no_markers() -> Result<(), Error> {
    for (path, parsed) in corpus()?.into_iter().take(200) {
        let html = render(parsed.document(), false)?;
        assert!(
            ["<!--B ", "<!--L ", "<!--T ", "<!--I ", "<!--H-->"].iter().all(|m| !html.contains(m)),
            "{}",
            path.display()
        );
    }
    Ok(())
}

#[test]
fn a_headerless_documents_contents_is_drawn_in_the_header_markers() -> Result<(), Error> {
    let source = ":toc:\n\n== One\n\nBody.\n";
    let parsed = parse(source, &ParserOptions::builder().with_safe_mode(SafeMode::Unsafe).build()?)?;
    let html = render(parsed.document(), true)?;
    let start = html.find("<!--H-->").ok_or_else(|| format!("no header marker: {html}"))?;
    let end = html.find("<!--/H-->").ok_or_else(|| format!("no header closer: {html}"))?;
    assert!(html[start..end].contains("<div id=\"toc\" class=\"toc\">"), "{html}");
    assert!(html[start..end].contains("<a href=\"#_one\">One</a>"), "{html}");
    Ok(())
}

/// The page places a contents list written after the preamble: Glyph's export hands it over once, in
/// the header markers; every other output keeps it where it stands.
#[test]
fn a_contents_after_the_preamble_is_handed_over_in_the_header_markers() -> Result<(), Error> {
    const TOC: &str = "<div id=\"toc\" class=\"toc\">";
    let options = ParserOptions::builder().with_safe_mode(SafeMode::Unsafe).build()?;
    let cases = [
        "= T\n:toc: preamble\n\nOpening.\n\n== One\n\nBody.\n",
        "= T\n:toc:\n:toc-placement: preamble\n\nOpening.\n\n== One\n\nBody.\n",
        "= T\n:toc:\n\nOpening.\n\n== One\n\nBody.\n",
        "= T\n:toc: preamble\n\n== One\n\nBody.\n",
    ];
    for source in cases {
        let parsed = parse(source, &options)?;
        let html = render(parsed.document(), true)?;
        assert_eq!(html.matches(TOC).count(), 1, "{source}: {html}");
        let header = html.find("<!--/H-->").ok_or_else(|| format!("no header closer: {html}"))?;
        assert!(html.find(TOC).is_some_and(|at| at < header), "{source}: {html}");
    }
    let parsed = parse(cases[0], &options)?;
    let html = render(parsed.document(), false)?;
    assert_eq!(html.matches(TOC).count(), 1, "{html}");
    assert!(html.find("Opening.") < html.find(TOC), "{html}");
    Ok(())
}

#[test]
fn checklists_interactive_and_no_footnote_list_in_glyph_export() -> Result<(), Error> {
    let source = "= Title\nAuthor Name\n\n* [x] Done\n* [ ] Open\n\nText.footnote:[A note.]\n";
    let parsed = parse(source, &ParserOptions::builder().with_safe_mode(SafeMode::Unsafe).build()?)?;
    let html = render(parsed.document(), true)?;
    assert_eq!(html.matches("<input type=\"checkbox\"").count(), 2, "{html}");
    assert_eq!(html.matches("data-item-complete=\"1\"").count(), 1, "{html}");
    assert!(!html.contains("<div id=\"footnotes\""), "{html}");
    assert_eq!(html.matches("<!--F 1 ").count(), 1, "the list's one entry, marked: {html}");
    assert_eq!(html.matches("<!--/F-->").count(), 1, "{html}");
    assert_eq!(html.matches("<!--H-->").count(), 1, "{html}");
    assert_eq!(html.matches("<!--/H-->").count(), 1, "{html}");
    let standard = render(parsed.document(), false)?;
    assert!(standard.contains("<div id=\"footnotes\""), "{standard}");
    Ok(())
}

#[test]
fn sections_and_preamble_are_flat_in_glyph_export() -> Result<(), Error> {
    let source = "= Book\n:doctype: book\n\nPreamble text.\n\n= Part One\n\n== Chapter\n\nBody.\n\n=== Nested\n\nDeep.\n\n[appendix]\n== Extra\n\nMore.\n";
    let parsed = parse(source, &ParserOptions::builder().with_safe_mode(SafeMode::Unsafe).build()?)?;
    let html = render(parsed.document(), true)?;
    for wrapper in ["class=\"sect1\"", "class=\"sect2\"", "class=\"sectionbody\"", "id=\"preamble\""] {
        assert!(!html.contains(wrapper), "{wrapper} in {html}");
    }
    for heading in ["class=\"sect0\">", "<h2 id=\"_chapter\">", "<h3 id=\"_nested\">", "<h2 id=\"_extra\">"] {
        assert_eq!(html.matches(heading).count(), 1, "{heading} in {html}");
    }
    let standard = render(parsed.document(), false)?;
    for wrapper in ["class=\"sect1\"", "class=\"sect2\"", "class=\"sectionbody\"", "id=\"preamble\""] {
        assert!(standard.contains(wrapper), "{wrapper} in {standard}");
    }
    assert!(pairing_failures(parsed.document(), &html).is_empty(), "{:?}", pairing_failures(parsed.document(), &html));
    Ok(())
}

/// Asciidoctor's HTML converter draws an index section's own blocks and no generated
/// catalog; Glyph's export does the same.
#[test]
fn no_generated_index_catalog_in_glyph_export() -> Result<(), Error> {
    let mut with_catalog = 0;
    for (path, parsed) in corpus()? {
        let html = render(parsed.document(), true)?;
        assert!(!html.contains("class=\"indexterms\"") && !html.contains("class=\"indexletter\""), "{}: {html}", path.display());
        if render(parsed.document(), false)?.contains("class=\"indexterms\"") {
            with_catalog += 1;
        }
    }
    assert!(with_catalog >= 10, "{with_catalog} documents draw a catalog in standard output");
    Ok(())
}

/// Glyph's export draws no section wrapper: the roles asciidoctor puts on it stand on the heading.
#[test]
fn section_roles_on_the_heading_in_glyph_export() -> Result<(), Error> {
    let rows: [(&str, &str); 3] = [
        ("[.r1.r2]\n== Sec\n\nBody.\n", "<h2 id=\"_sec\" class=\"r1 r2\">Sec</h2>"),
        ("== Top\n\n[.deep]\n=== Inner\n\nBody.\n", "<h3 id=\"_inner\" class=\"deep\">Inner</h3>"),
        ("== Plain\n\nBody.\n", "<h2 id=\"_plain\">Plain</h2>"),
    ];
    let options = ParserOptions::builder().with_safe_mode(SafeMode::Unsafe).build()?;
    for (source, heading) in rows {
        let parsed = parse(source, &options)?;
        let marked = render(parsed.document(), true)?;
        let mut html = String::new();
        let mut rest = marked.as_str();
        while let Some(at) = rest.find("<!--") {
            html.push_str(&rest[..at]);
            rest = rest[at..].find("-->").map_or("", |end| &rest[at + end + 3..]);
        }
        html.push_str(rest);
        assert!(html.contains(heading), "{source}: {html}");
    }
    Ok(())
}

fn typing_document() -> String {
    let units: [&str; 22] = [
        "= Typed Document\nAuthor Name\n:toc:\n\n",
        "[[intro]]\n== Intro\n\nPlain *bold* _em_ `mono` text with footnote:[note] and <<intro>>.\n\n",
        "* item one\n* item two\n** nested\n\n",
        ". step one\n. step two\n\n",
        "term:: definition\nother term:: other def\n\n",
        "* [ ] task\n* [x] done\n\n",
        "[source,js]\n----\nlet a = 1; // <1>\n----\n<1> callout\n\n",
        "|===\n| a | b\n\n| 1 | x \\| y\n| y | z\n|===\n\n",
        "[NOTE]\n====\nadmonition body\n====\n\nTIP: a tip\n\n",
        "====\n.Title\n****\ninner\n\n* li\n****\n====\n\n",
        "[quote, Author]\n____\nquoted\n____\n\n",
        "[verse, Poet]\n____\nline one\nline two\n____\n\n",
        ":attr: value\n\nuse {attr} here.\n\n",
        "image::img.png[alt,300]\n\n",
        "let latexmath:[f(x) = x^2] hold.\n\n",
        "++++\n<div>raw</div>\n++++\n\n",
        "'''\n\n",
        "<<<\n\n",
        "....\nliteral\n....\n\n",
        "--\nopen block\n--\n\n",
        "[cols=\"1,2\"]\n|===\n2+| span\n| c | d\n|===\n\n",
        "Final paragraph\nwith two lines.\n",
    ];
    units.concat()
}

#[test]
fn markers_pair_while_typing() -> Result<(), Error> {
    let document = typing_document();
    let options = ParserOptions::builder().with_safe_mode(SafeMode::Unsafe).build()?;
    let mut bad = Vec::new();
    let mut steps = 0;
    for (k, _) in document.char_indices().skip(1) {
        let Ok(parsed) = parse(&document[..k], &options) else { continue };
        steps += 1;
        let html = render(parsed.document(), true)?;
        for failure in pairing_failures(parsed.document(), &html) {
            bad.push(format!("at {k}: {failure}"));
        }
    }
    assert_eq!(steps, document.chars().count() - 1, "every prefix parses");
    assert!(bad.is_empty(), "{} failures: {:#?}", bad.len(), &bad[..bad.len().min(20)]);
    Ok(())
}
