//! Parse WASM bindings for `acdc`, designed for the Glyph editor.
//!
//! Parse entry points (return serde-serialized AST graphs):
//! - `parse_block(source)` — full document parse, returns the `Document` ASG
//! - `parse_inline(source)` — inline-only parse, returns `InlineNode[]`
//! - `parse_block_with_resolver(source, …, resolver)` — full parse with
//!   include directive resolution via a JS callback
//!
//! `render_html(source)` renders embedded HTML; Glyph uses it only to compare
//! acdc's output with asciidoctor's.
//!
//! Every node carries `location: { line, col }` ranges, inline elements
//! included. `Location::absolute_start/end` are UTF-8 byte indices into the
//! source with an inclusive end: the end is the first byte of the last
//! codepoint, so JS consumers translate bytes to UTF-16 code units before
//! slicing (`byteEndInclusiveToCharExclusiveEnd` in `web/src/renderer/asciidoc.ts`).

use std::collections::{HashMap, HashSet};
use std::path::Path;

use acdc_converters_core::Converter as _;
use acdc_converters_core::xref::{XrefDisplay, XrefGuard, resolve_reference, with_caption_prefix};
use acdc_parser::ast::{
    BlockKind, CaptionRef, ContentFieldRef, ContentOwnerRef, ContentRef, DocumentRef, InlineKind, LocationRef, ReferencesRef, StructuralRef,
};
use acdc_parser::{
    IncludeLoader, IncludeSource, IncludeSourceError, IncludeSourceErrorKind,
    IncludeSourceProvider, IncludeSourceTarget, NORMAL, Options, OptionsBuilder, SafeMode,
    Substitution, SubstitutionSpec, VERBATIM, XrefForm,
};
use serde::Serialize;
use wasm_bindgen::prelude::*;

mod compose;
#[cfg(test)]
mod include_letters;
mod shell;
mod shell_doc;
mod shell_table;

/// Where a node stands: start and end line and column, the include chain, and the line of this
/// file that includes it, which tells one file included twice apart.
type SpanKey = (u32, u32, u32, u32, Vec<String>, Option<u32>);

fn span_key(location: LocationRef<'_>) -> SpanKey {
    let (start, end) = (location.start(), location.end());
    let chain = start
        .include_chain()
        .map(|chain| chain.map(str::to_string).collect())
        .unwrap_or_default();
    (start.line(), start.column(), end.line(), end.column(), chain, start.include_line())
}

/// The same key read from a serialized `location` (`[{line, col, file?, includeLine?}, {line, col}]`).
fn json_span_key(location: Option<&serde_json::Value>) -> Option<SpanKey> {
    let bounds = location?.as_array()?;
    let (start, end) = (bounds.first()?, bounds.get(1)?);
    let number = |b: &serde_json::Value, k: &str| b.get(k)?.as_u64().and_then(|n| u32::try_from(n).ok());
    let chain = start
        .get("file")
        .and_then(serde_json::Value::as_array)
        .map(|files| files.iter().filter_map(|f| f.as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    Some((number(start, "line")?, number(start, "col")?, number(end, "line")?, number(end, "col")?, chain, number(start, "includeLine")))
}

/// A location written by the serializer the tree is written with, include lines and all.
fn json_location(location: LocationRef<'_>) -> serde_json::Value {
    acdc_parser::with_include_lines(|| serde_json::to_value(location)).unwrap_or(serde_json::Value::Null)
}

/// Source provenance the parser keeps and its serialized tree leaves out, by
/// where each node stands: how a cross reference was written, and where a
/// formatted span's attribute list (`[.role]`) is written.
#[derive(Default)]
struct Provenance {
    xrefs: HashMap<SpanKey, (XrefForm, String, serde_json::Value)>,
    link_targets: HashMap<SpanKey, serde_json::Value>,
    /// Links whose automatic text omits the scheme: `hide-uri-scheme` was set where they stand.
    hidden_schemes: HashSet<SpanKey>,
    /// What a cross reference with no text of its own draws, as acdc resolves it.
    auto_texts: HashMap<SpanKey, serde_json::Value>,
    attribute_lists: HashMap<SpanKey, serde_json::Value>,
}

fn text_json(value: &str) -> serde_json::Value {
    serde_json::json!({ "name": "text", "type": "string", "value": value })
}

fn content_json(content: ContentRef<'_>) -> Vec<serde_json::Value> {
    let mut items = match acdc_parser::with_include_lines(|| serde_json::to_value(content)) {
        Ok(serde_json::Value::Array(items)) => items,
        Ok(item) => vec![item],
        Err(_) => Vec::new(),
    };
    items.iter_mut().for_each(mark_nested_references);
    items
}

/// A reference inside another reference's text reads as `[id]` (`XrefDisplay::Nested`).
fn mark_nested_references(value: &mut serde_json::Value) {
    match value {
        serde_json::Value::Array(items) => items.iter_mut().for_each(mark_nested_references),
        serde_json::Value::Object(map) => {
            let automatic = map.get("name").and_then(serde_json::Value::as_str) == Some("xref")
                && map.get("inlines").and_then(serde_json::Value::as_array).is_none_or(Vec::is_empty);
            if automatic && let Some(target) = map.get("target").and_then(serde_json::Value::as_str) {
                let text = serde_json::Value::Array(vec![text_json(&format!("[{target}]"))]);
                map.insert("autoText".to_string(), text);
            }
            map.values_mut().for_each(mark_nested_references);
        }
        _ => {}
    }
}

/// An automatic reference's text as inline nodes, composed as acdc's html converter draws
/// it (`render_xref_display`). None for a reference to another document.
fn auto_text_json(display: XrefDisplay<'_, ContentRef<'_>>) -> Option<serde_json::Value> {
    let nodes = match display {
        XrefDisplay::Title(content, _) | XrefDisplay::Label(content, _) => content_json(content),
        XrefDisplay::ShortCaption(prefix) => vec![text_json(&prefix)],
        XrefDisplay::FullCaption(prefix, content, _) => {
            [vec![text_json(&format!("{prefix}, \u{201c}"))], content_json(content), vec![text_json("\u{201d}")]].concat()
        }
        XrefDisplay::ShortCustomCaption(prefix, _) => with_caption_prefix(prefix, content_json),
        XrefDisplay::FullCustomCaption(prefix, content, _) => [
            with_caption_prefix(prefix, content_json),
            vec![text_json(", \u{201c}")],
            content_json(content),
            vec![text_json("\u{201d}")],
        ]
        .concat(),
        XrefDisplay::Emphasized(prefix, content, _) => {
            let emphasis = serde_json::json!({
                "name": "span", "type": "inline", "variant": "emphasis", "form": "constrained",
                "inlines": content_json(content),
            });
            prefix.map(|p| text_json(&format!("{p}, "))).into_iter().chain(std::iter::once(emphasis)).collect()
        }
        XrefDisplay::Fallback(text) | XrefDisplay::Unresolved(text) | XrefDisplay::Nested(text) => vec![text_json(&text)],
        XrefDisplay::External(_) => return None,
    };
    Some(serde_json::Value::Array(nodes))
}

fn provenance<'d>(fields: impl Iterator<Item = ContentRef<'d>>, references: Option<ReferencesRef<'d>>) -> Provenance {
    let mut found = Provenance::default();
    let guard = XrefGuard::default();
    for content in fields {
        for inline in content.inlines() {
            let attribute_list = match inline.kind() {
                InlineKind::CrossReference(xref) => {
                    found.xrefs.insert(
                        span_key(inline.location()),
                        (xref.form(), xref.written_target().to_string(), json_location(xref.target_location())),
                    );
                    if let Some(references) = references
                        && xref.text().is_empty()
                        && let Some(text) = auto_text_json(resolve_reference(references.get(xref.target()), xref, &guard))
                    {
                        found.auto_texts.insert(span_key(inline.location()), text);
                    }
                    None
                }
                InlineKind::Link(link) => {
                    found.link_targets.insert(span_key(inline.location()), json_location(link.target_location()));
                    if link.hides_uri_scheme() {
                        found.hidden_schemes.insert(span_key(inline.location()));
                    }
                    None
                }
                InlineKind::UrlMacro(link) => {
                    found.link_targets.insert(span_key(inline.location()), json_location(link.target_location()));
                    if link.hides_uri_scheme() {
                        found.hidden_schemes.insert(span_key(inline.location()));
                    }
                    None
                }
                InlineKind::Autolink(link) => {
                    if link.hides_uri_scheme() {
                        found.hidden_schemes.insert(span_key(inline.location()));
                    }
                    None
                }
                InlineKind::Mailto(link) => {
                    found.link_targets.insert(span_key(inline.location()), json_location(link.target_location()));
                    None
                }
                InlineKind::Bold(span) => span.attribute_location(),
                InlineKind::Italic(span) => span.attribute_location(),
                InlineKind::Monospace(span) => span.attribute_location(),
                InlineKind::Highlight(span) => span.attribute_location(),
                InlineKind::Subscript(span) => span.attribute_location(),
                InlineKind::Superscript(span) => span.attribute_location(),
                InlineKind::DoubleQuotedSpan(span) => span.attribute_location(),
                InlineKind::SingleQuotedSpan(span) => span.attribute_location(),
                _ => None,
            };
            if let Some(location) = attribute_list {
                found.attribute_lists.insert(span_key(inline.location()), json_location(location));
            }
        }
    }
    found
}

/// Each titled block's caption prefix as acdc resolves it (asciidoctor `assign_caption`:
/// the block's `caption`, the document's, or `<label> <N>. ` from `<context>-caption`,
/// an unset attribute included). An authored caption with inline content is already in
/// the tree as `metadata.caption`.
fn caption_prefixes(scope: &Scope<'_>) -> HashMap<SpanKey, String> {
    let attributes = scope.document().attributes();
    scope
        .nodes()
        .filter_map(|node| match node {
            StructuralRef::Block(block) => Some(block),
            _ => None,
        })
        .filter_map(|block| {
            let caption = CaptionRef::resolve(block.attributes()?, attributes, acdc_parser::CaptionKind::for_block(block))?;
            let prefix = match caption {
                CaptionRef::Numbered { label, number: Some(number), .. } => format!("{label} {number}. "),
                CaptionRef::Custom(prefix) => prefix.to_string(),
                _ => return None,
            };
            Some((span_key(block.location()), prefix))
        })
        .collect()
}

/// The comment guard acdc's converter drops from each text beside a callout
/// (`acdc_converters_html::guard_cuts`), by where the text stands: bytes cut from its start and
/// from its end. Icons are read where each block stands, as the converter reads them.
fn callout_guards(scope: &Scope<'_>) -> HashMap<SpanKey, (usize, usize)> {
    let mut out = HashMap::new();
    let mut icons_on = HashSet::new();
    let _: Result<(), std::convert::Infallible> = scope.walk(|attributes, node| {
        if let acdc_converters_core::walk::Visit::Block(block) = node
            && !matches!(block.kind(), BlockKind::DocumentAttribute(_))
            && attributes.get("icons").is_some()
        {
            icons_on.insert(span_key(block.location()));
        }
        Ok(())
    });
    if icons_on.is_empty() {
        return out;
    }
    for field in scope.contents() {
        let ContentOwnerRef::Structural(StructuralRef::Block(block)) = field.owner() else {
            continue;
        };
        if !icons_on.contains(&span_key(block.location())) {
            continue;
        }
        let inlines = field.content().inlines().collect::<Vec<_>>();
        let Some(cuts) = acdc_converters_html::guard_cuts(&inlines, block.attributes(), true) else {
            continue;
        };
        for (inline, cut) in inlines.iter().zip(cuts) {
            if cut != (0, 0) {
                out.insert(span_key(inline.location()), cut);
            }
        }
    }
    out
}

/// Where each attribute or counter reference acdc substituted stands
/// (`DocumentRef::attribute_references`): acdc cuts drawn text at every reference it
/// substitutes, so an inline standing exactly there is what that reference drew.
fn attribute_reference_nodes(scope: &Scope<'_>, provenance: &Provenance) -> HashSet<SpanKey> {
    let references = scope.document().attribute_references();
    let Scope::Blocks { roots, .. } = scope else { return references.map(span_key).collect() };
    let (Some(first), Some(last)) = (roots.first(), roots.last()) else { return HashSet::new() };
    let lines = first.0.location().start().line()..=last.0.location().end().line();
    // An automatic text copies its target's nodes, places and all.
    let mut copied = HashSet::new();
    let mut stack: Vec<&serde_json::Value> = provenance.auto_texts.values().collect();
    while let Some(value) = stack.pop() {
        match value {
            serde_json::Value::Array(items) => stack.extend(items),
            serde_json::Value::Object(map) => {
                copied.extend(json_span_key(map.get("location")));
                stack.extend(map.values());
            }
            _ => {}
        }
    }
    references
        .filter(|at| at.start().include_chain().is_some() || lines.contains(&at.start().line()) || copied.contains(&span_key(*at)))
        .map(span_key)
        .collect()
}

/// The class and `<ol type>` acdc's converter writes for each ordered list
/// (`acdc_converters_html::ordered_list_class_and_type`), by where the list stands.
fn ordered_list_numbering(scope: &Scope<'_>) -> (HashMap<SpanKey, String>, HashMap<SpanKey, String>) {
    let mut classes = HashMap::new();
    let mut types = HashMap::new();
    for node in scope.nodes() {
        let StructuralRef::Block(block) = node else { continue };
        let BlockKind::OrderedList(list) = block.kind() else { continue };
        let (class, type_attr) = acdc_converters_html::ordered_list_class_and_type(list.style(), list.marker());
        classes.insert(span_key(block.location()), class.to_string());
        if let Some(type_attr) = type_attr {
            types.insert(span_key(block.location()), type_attr.to_string());
        }
    }
    (classes, types)
}

/// Where each image, audio and video points and each image's alt, as acdc's HTML converter writes
/// them (`media::resolve_target`, `ImageAlts::alt`: the alt attribute's text before its quotes
/// are encoded), by where the node stands: the attributes are read where it stands, an
/// `AsciiDoc` cell in its own scope.
fn media_targets(scope: &Scope<'_>) -> Result<HashMap<SpanKey, serde_json::Value>, String> {
    use acdc_converters_core::media::MediaKind;

    let document = scope.document();
    let mut out = HashMap::new();
    let mut alts = None;
    scope.walk(|attributes, node| {
        let Some(media) = acdc_converters_core::media::media_target(attributes, node) else { return Ok(()) };
        let mut alt = |source, alt, block| -> Result<String, String> {
            let alts = match &mut alts {
                Some(alts) => alts,
                slot @ None => {
                    let converter = acdc_converters_html::Converter::new(
                        acdc_converters_core::Options::builder().build(),
                        options_builder(None),
                    )
                    .map_err(|e| e.to_string())?;
                    slot.insert(converter.image_alts(document))
                }
            };
            alts.alt(attributes, source, alt, block).map_err(|e| e.to_string())
        };
        let value = match media.kind {
            MediaKind::BlockImage(image) => serde_json::json!({ "uri": media.uri, "alt": alt(image.source(), image.alt(), true)? }),
            MediaKind::InlineImage(image) => serde_json::json!({ "uri": media.uri, "alt": alt(image.source(), image.alt(), false)? }),
            MediaKind::Audio(_) => serde_json::json!({ "uri": media.uri }),
            MediaKind::Video(_) => serde_json::json!({ "uri": media.uri, "posterUri": media.poster_uri }),
        };
        out.insert(span_key(media.location), value);
        Ok::<(), String>(())
    })?;
    Ok(out)
}

/// Where the marker a block's drawn label stands for is written, by where the block stands:
/// an admonition's `NOTE:` or the list that wrote its style, a collapsible block's list.
fn block_markers(scope: &Scope<'_>) -> HashMap<SpanKey, serde_json::Value> {
    scope
        .nodes()
        .filter_map(|node| {
            let StructuralRef::Block(block) = node else { return None };
            let marker = match block.kind() {
                BlockKind::Admonition(admonition) => admonition.marker(),
                _ => block.attributes()?.option_location("collapsible"),
            }?;
            Some((span_key(block.location()), json_location(marker)))
        })
        .collect()
}

/// What the first pass over the serialized tree writes, by where a node stands, in this order
/// at each node: the provenance (`provenance_at`; not inside an automatic text), each block's
/// resolved values (`blocks`), a callout text's `calloutGuard` (`[bytes cut from its start,
/// bytes cut from its end]`), an image, audio or video's `media`, a block's drawn label
/// `marker`, and `attributeReference: true` on each inline standing for an attribute reference.
struct Early<'a> {
    provenance: &'a Provenance,
    blocks: &'a [(&'static str, HashMap<SpanKey, String>)],
    guards: &'a HashMap<SpanKey, (usize, usize)>,
    media: &'a HashMap<SpanKey, serde_json::Value>,
    markers: &'a HashMap<SpanKey, serde_json::Value>,
    attribute_references: &'a HashSet<SpanKey>,
}

fn annotate_early(value: &mut serde_json::Value, early: &Early<'_>, with_provenance: bool) {
    match value {
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| annotate_early(v, early, with_provenance)),
        serde_json::Value::Object(map) => {
            if let Some(key) = json_span_key(map.get("location")) {
                if with_provenance {
                    provenance_at(map, &key, early.provenance);
                }
                let block = map.get("type").and_then(serde_json::Value::as_str) == Some("block");
                let name = map.get("name").and_then(serde_json::Value::as_str).map(str::to_string);
                if block {
                    for (field, values) in early.blocks {
                        // An rST file of a heading alone, included again as a listing, stands where its section does.
                        if field.starts_with("section") && name.as_deref() != Some("section") {
                            continue;
                        }
                        if let Some(found) = values.get(&key) {
                            map.insert((*field).to_string(), serde_json::Value::String(found.clone()));
                        }
                    }
                }
                if let Some(&(start, end)) = early.guards.get(&key) {
                    map.insert("calloutGuard".to_string(), serde_json::json!([start, end]));
                }
                if let Some(found) = early.media.get(&key)
                    && matches!(name.as_deref(), Some("image" | "audio" | "video"))
                {
                    map.insert("media".to_string(), found.clone());
                }
                if block
                    && name.as_deref() != Some("document")
                    && let Some(found) = early.markers.get(&key)
                {
                    map.insert("marker".to_string(), found.clone());
                }
                if !block && early.attribute_references.contains(&key) {
                    map.insert("attributeReference".to_string(), serde_json::Value::Bool(true));
                }
            }
            // An automatic text is a copy of its target's title: it holds the title's own
            // nodes, locations and all, so its provenance would expand a title that
            // references itself without end.
            for (field, v) in map.iter_mut() {
                annotate_early(v, early, with_provenance && field != "autoText");
            }
        }
        _ => {}
    }
}

/// The `[words, own]` the parser gives a text it drew for an include line (`acdc_parser::DrawnLine`).
fn drawn_line(text: &serde_json::Map<String, serde_json::Value>) -> Option<(usize, usize)> {
    let drawn = text.get("drawn")?.as_array()?;
    let count = |n: usize| usize::try_from(drawn.get(n)?.as_u64()?).ok();
    Some((count(0)?, count(1)?))
}

fn is_drawn_on_the_page(text: &serde_json::Map<String, serde_json::Value>) -> bool {
    drawn_line(text).is_some() && text.get("location").and_then(|at| at.get(0)).is_some_and(|start| start.get("file").is_none())
}

/// `items` with each text the parser cut (`acdc_parser::with_include_lines`) as the page reads it.
fn put_cut_texts(items: &mut Vec<serde_json::Value>) {
    let has = |item: &serde_json::Value, field: &str| item.get(field).is_some_and(serde_json::Value::is_array);
    if !items.iter().any(|item| has(item, "drawn") || has(item, "pieces")) {
        return;
    }
    let cut = |item: serde_json::Value| if has(&item, "pieces") { html_texts(item) } else { drawn_texts(item) };
    *items = std::mem::take(items).into_iter().flat_map(cut).collect();
}

/// A text of a line drawn in an included file is no include of the page's: the parser's words,
/// written in no file, and the directive where it stands. Any other text as it is.
fn drawn_texts(mut text: serde_json::Value) -> Vec<serde_json::Value> {
    let Some(map) = text.as_object_mut().filter(|map| !is_drawn_on_the_page(map)) else { return vec![text] };
    let Some((words, _)) = drawn_line(map) else { return vec![text] };
    map.remove("drawn");
    let value = map.remove("value");
    let value = value.as_ref().and_then(serde_json::Value::as_str).unwrap_or_default();
    let (made, own) = value.split_at(value.char_indices().nth(words).map_or(value.len(), |(at, _)| at));
    [(made, false), (own, true)]
        .into_iter()
        .filter(|(value, _)| !value.is_empty())
        .map(|(value, placed)| {
            let mut part = map.clone();
            part.insert("value".into(), value.into());
            if !placed {
                part.remove("location");
            }
            part.into()
        })
        .collect()
}

/// A raw text of several stretches: one text, as a tag may open in one and close in another, but
/// for each line drawn for an include of the page's, drawn as an element of its own.
fn html_texts(mut text: serde_json::Value) -> Vec<serde_json::Value> {
    let Some(map) = text.as_object_mut() else { return vec![text] };
    let Some(serde_json::Value::Array(pieces)) = map.remove("pieces") else { return vec![text] };
    let mut metadata = map.remove("metadata");
    let on_the_page = |piece: &serde_json::Value| piece.as_object().is_some_and(is_drawn_on_the_page);
    if pieces.iter().any(on_the_page) {
        // As the page has drawn it: HTML around such a line is unescaped, whatever its substitutions.
        map.remove("substitutions");
    }
    let mut runs: Vec<Vec<serde_json::Value>> = vec![Vec::new()];
    for piece in pieces {
        if on_the_page(&piece) {
            runs.extend([vec![piece], Vec::new()]);
        } else if let Some(run) = runs.last_mut() {
            run.extend(drawn_texts(piece));
        }
    }
    runs.into_iter()
        .filter(|run| !run.is_empty())
        .map(|mut run| {
            let mut one = map.clone();
            let mut placed = run.iter().filter_map(|piece| piece.get("location"));
            let location = placed.next().map(|first| serde_json::json!([first[0], placed.next_back().unwrap_or(first)[1]]));
            one.insert("value".into(), run.iter().filter_map(|piece| piece["value"].as_str()).collect::<String>().into());
            one.remove("location");
            one.extend(location.map(|location| ("location".into(), location)));
            if let [piece] = run.as_mut_slice() {
                one.extend(piece.get_mut("drawn").map(|drawn| ("drawn".into(), drawn.take())));
            } else {
                one.insert("pieces".into(), run.into());
            }
            if !one.contains_key("drawn") {
                one.extend(metadata.take().map(|metadata| ("metadata".into(), metadata)));
            }
            one.into()
        })
        .collect()
}

/// A text the parser drew for an include of the page's it could not read says so in
/// `unreadInclude`: the include's target; `at`, 0; `words`, the parser's own characters
/// (Asciidoctor's `Unresolved directive in … - `, the whole line where the target was
/// substituted); `own`, the directive's characters as written that follow; `stands`, the source
/// characters the text stands for.
fn unread_include_at(
    map: &mut serde_json::Map<String, serde_json::Value>,
    source: &str,
    directives: &[acdc_parser::IncludeDirective],
    positions: &acdc_parser::SourcePositions<'_>,
) {
    let Some((words, own)) = drawn_line(map) else { return };
    let entry = map.get("location").filter(|_| is_drawn_on_the_page(map)).and_then(|location| {
        let at = |p: &serde_json::Value| Some((usize::try_from(p.get("line")?.as_u64()?).ok()?, usize::try_from(p.get("col")?.as_u64()?).ok()?));
        let (start, end) = (at(location.get(0)?)?, at(location.get(1)?)?);
        let directive = directives.iter().find(|d| d.line == start.0 && d.unread.is_some())?;
        let stands = source.get(positions.span(start, end)?)?.chars().count();
        Some(serde_json::json!([{ "target": directive.resolved_target, "at": 0, "words": words, "own": own, "stands": stands }]))
    });
    map.remove("drawn");
    map.extend(entry.map(|entry| ("unreadInclude".into(), entry)));
}

/// The number acdc assigned each numbered section (no signifier, no punctuation; none past
/// `sectnumlevels`), by where the section stands.
fn section_numbers(scope: &Scope<'_>) -> HashMap<SpanKey, String> {
    section_facts(scope, |section| Some(section.number()?.to_string()))
}

/// A special section's name, as Asciidoctor gives its `sectname`: the kind's, or its style.
fn section_kinds(scope: &Scope<'_>) -> HashMap<SpanKey, String> {
    section_facts(scope, |section| {
        let kind = section.kind();
        kind.is_special().then(|| kind.as_style().or(section.style()).map(str::to_string)).flatten()
    })
}

/// The level each section stands at, as Asciidoctor gives it.
fn section_levels(scope: &Scope<'_>) -> HashMap<SpanKey, String> {
    section_facts(scope, |section| Some(section.effective_level().to_string()))
}

fn section_facts(
    scope: &Scope<'_>,
    fact: impl Fn(acdc_parser::ast::SectionRef<'_>) -> Option<String>,
) -> HashMap<SpanKey, String> {
    scope
        .nodes()
        .filter_map(|node| match node {
            StructuralRef::Block(block) => match block.kind() {
                BlockKind::Section(section) => Some((span_key(block.location()), fact(section)?)),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// Writes each header unset (`:name!:`) into the document's attributes as `false`, as a body
/// entry carries it: an unset attribute is not one never written (`:appendix-caption!:`
/// drops the caption asciidoctor otherwise defaults).
fn annotate_unset_attributes(value: &mut serde_json::Value, document: DocumentRef<'_>) {
    let unset: Vec<&str> = document
        .attributes()
        .assignments()
        .filter(|(_, assignment)| matches!(assignment, acdc_parser::DocumentAttributeAssignment::Unset))
        .map(|(name, _)| name)
        .collect();
    if unset.is_empty() {
        return;
    }
    let Some(map) = value.as_object_mut() else { return };
    let attributes = map.entry("attributes").or_insert_with(|| serde_json::Value::Object(serde_json::Map::new()));
    if let Some(attributes) = attributes.as_object_mut() {
        for name in unset {
            attributes.insert(name.to_string(), serde_json::Value::Bool(false));
        }
    }
}

/// What the serialized tree leaves out of one cell: its content location, its opener's, its
/// text, and the style its own specifier writes.
type CellExtra = (serde_json::Value, serde_json::Value, String, serde_json::Value, serde_json::Value, serde_json::Value);

/// A CSV, TSV or DSV cell's `lineField` (`field`, `text`, `quoted`); null in a PSV table.
fn line_field(cell: acdc_parser::ast::TableCellRef<'_>) -> serde_json::Value {
    match (cell.field_location(), cell.field_text_location()) {
        (Some(field), Some(text)) => serde_json::json!({ "field": json_location(field), "text": json_location(text), "quoted": cell.quoted() }),
        _ => serde_json::Value::Null,
    }
}

/// A field's UTF-16 `{from, to}` in the caller's text: from the separator (or line start) before
/// it to the separator after it, or to its line's content end — the blanks the reader dropped
/// at the end of the line are the last field's. None in an included file.
fn field_range(field: &serde_json::Value, positions: &acdc_parser::SourcePositions<'_>) -> Option<serde_json::Value> {
    let at = |p: &serde_json::Value| {
        if p.get("file").is_some() {
            return None;
        }
        Some((usize::try_from(p.get("line")?.as_u64()?).ok()?, usize::try_from(p.get("col")?.as_u64()?).ok()?))
    };
    let (start, end) = (at(field.get(0)?)?, at(field.get(1)?)?);
    let span = positions.span(start, end)?;
    let after = positions.byte(end.0, end.1 + 1)?;
    let line_end = positions.line_around(span.end)?.content_end.max(span.end);
    let to = after.clamp(span.end, line_end);
    Some(serde_json::json!({ "from": positions.utf16_at(span.start)?, "to": positions.utf16_at(to)? }))
}

/// What the serialized tree leaves out of one table: its cells' extras, its body format, its
/// separator and whether it recovers from a body not opening with that separator.
type TableExtra = (Vec<CellExtra>, &'static str, String, bool);

/// Each table's cells (header, body rows, footer, in order) by where the table stands.
fn table_cell_locations(scope: &Scope<'_>) -> HashMap<SpanKey, TableExtra> {
    scope
        .nodes()
        .filter_map(|node| match node {
            StructuralRef::Block(block) => match block.kind() {
                BlockKind::Table(table) => Some((
                    span_key(block.location()),
                    (table
                        .header()
                        .into_iter()
                        .chain(table.rows())
                        .chain(table.footer())
                        .flat_map(|row| row.cells())
                        .map(|cell| (
                            json_location(cell.location()),
                            json_location(cell.spec_location()),
                            cell.text().to_string(),
                            cell.own_style().map_or(serde_json::Value::Null, |s| serde_json::to_value(s).unwrap_or(serde_json::Value::Null)),
                            cell.taken_spec_location().map_or(serde_json::Value::Null, json_location),
                            line_field(cell),
                        ))
                        .collect(), table.body_format(), table.separator().to_string(), table.missing_lead()),
                )),
                _ => None,
            },
            _ => None,
        })
        .collect()
}

/// The attributes the page's translator reads where a block stands (web `asg-to-mdast`
/// `docAttrString`); every other attribute it reads is the header's (`outfilesuffix`, pinned once
/// the header is parsed: asciidoctor document.rb `@outfilesuffix = attrs['outfilesuffix']`) or the
/// body's end (`BODY_END_ATTRIBUTES`).
pub const BLOCK_ATTRIBUTES: [&str; 8] = ["icons", "iconsdir", "icontype", "relfileprefix", "relfilesuffix", "source-indent", "source-language", "table-stripes"];

/// The attributes asciidoctor reads once the body is converted (html5.rb `convert_document`
/// reads `stem`, `eqnums` and `nofootnotes` after `node.content`): an entry counts once a block
/// follows it.
pub const BODY_END_ATTRIBUTES: [&str; 3] = ["stem", "eqnums", "nofootnotes"];

fn attribute_json(value: Option<&acdc_parser::DocumentAttributeValue<'_>>) -> serde_json::Value {
    value.map_or(serde_json::Value::Bool(false), |v| serde_json::to_value(v).unwrap_or(serde_json::Value::Bool(false)))
}

/// The attributes in effect where each block stands, by where the block stands: a table's every
/// explicit assignment (its cells are parsed with them), any other block's `BLOCK_ATTRIBUTES`
/// that differ from the header's; an unset as `false`. A block that reads the header's has none.
fn block_attributes(scope: &Scope<'_>) -> HashMap<SpanKey, serde_json::Value> {
    let header = scope.document().attributes();
    let mut out = HashMap::new();
    let _: Result<(), std::convert::Infallible> = scope.walk(|attributes, node| {
        let acdc_converters_core::walk::Visit::Block(block) = node else { return Ok(()) };
        let map = match block.kind() {
            BlockKind::DocumentAttribute(_) => return Ok(()),
            BlockKind::Table(_) => attributes.assignments().map(|(name, assignment)| (name.to_string(), attribute_json(assignment.value()))).collect::<serde_json::Map<_, _>>(),
            _ => BLOCK_ATTRIBUTES
                .iter()
                .map(|name| (name.to_string(), attribute_json(attributes.get(name))))
                .filter(|(name, value)| *value != attribute_json(header.get(name)))
                .collect(),
        };
        if !map.is_empty() {
            out.insert(span_key(block.location()), serde_json::Value::Object(map));
        }
        Ok(())
    });
    out
}

/// `BODY_END_ATTRIBUTES` as the body's last block leaves them (the header's with no block).
pub(crate) fn body_end_attributes(document: DocumentRef<'_>) -> serde_json::Value {
    let header = document.attributes();
    let mut end: serde_json::Map<String, serde_json::Value> = BODY_END_ATTRIBUTES.iter().map(|name| (name.to_string(), attribute_json(header.get(name)))).collect();
    let _: Result<(), std::convert::Infallible> = acdc_converters_core::walk::walk_with_attributes(document, |attributes, node| {
        if let acdc_converters_core::walk::Visit::Block(block) = node
            && !matches!(block.kind(), BlockKind::DocumentAttribute(_))
        {
            end = BODY_END_ATTRIBUTES.iter().map(|name| (name.to_string(), attribute_json(attributes.get(name)))).collect();
        }
        Ok(())
    });
    serde_json::Value::Object(end)
}

/// What the second pass over the serialized tree writes, in this order at each node: the texts a
/// list holds (`put_cut_texts`), a table's cells (`put_table_cells`), a block's `docAttrs`, a
/// text's `unreadInclude` (`unread_include_at`) and each position's UTF-16 `offset` (`offset_at`,
/// `offset_empty_span`). It follows the first pass: a cell's location it writes is no node's place there.
struct Late<'a> {
    cells: &'a HashMap<SpanKey, TableExtra>,
    doc_attrs: &'a HashMap<SpanKey, serde_json::Value>,
    source: &'a str,
    directives: &'a [acdc_parser::IncludeDirective],
    positions: &'a acdc_parser::SourcePositions<'a>,
}

fn annotate_late(value: &mut serde_json::Value, late: &Late<'_>) {
    match value {
        serde_json::Value::Array(items) => {
            put_cut_texts(items);
            for item in items.iter_mut() {
                annotate_late(item, late);
            }
            offset_empty_span(items, late.positions);
        }
        serde_json::Value::Object(map) => {
            if map.get("type").and_then(serde_json::Value::as_str) == Some("block")
                && let Some(key) = json_span_key(map.get("location"))
            {
                if let Some(found) = late.cells.get(&key) {
                    put_table_cells(map, found, late.positions);
                }
                if let Some(found) = late.doc_attrs.get(&key) {
                    map.insert("docAttrs".to_string(), found.clone());
                }
            }
            unread_include_at(map, late.source, late.directives, late.positions);
            offset_at(map, late.positions);
            for child in map.values_mut() {
                annotate_late(child, late);
            }
        }
        _ => {}
    }
}

/// Writes each table cell's `location` (its trimmed content; an empty cell's range is empty, its
/// end the character before its start), `specLocation` (its specifier and delimiter) and `text`
/// (its content as read: trimmed, escaped separators unescaped), `takenSpec` while its table
/// recovers (the specifier it takes, before the separator that ends it), and each table's
/// `format`, `separator` (how its body was read) and `missingLead` (it recovers), which the
/// parser's serialized tree leaves out.
fn put_table_cells(map: &mut serde_json::Map<String, serde_json::Value>, (found, body_format, separator, missing_lead): &TableExtra, positions: &acdc_parser::SourcePositions<'_>) {
    let Some(content) = map.get_mut("content") else { return };
    if let Some(content) = content.as_object_mut() {
        content.insert("format".to_string(), serde_json::Value::String((*body_format).to_string()));
        content.insert("separator".to_string(), serde_json::Value::String(separator.clone()));
        if *missing_lead {
            content.insert("missingLead".to_string(), serde_json::Value::Bool(true));
        }
    }
    let mut locations = found.iter();
    let mut put = |row: &mut serde_json::Value| {
        for cell in row.get_mut("columns").and_then(serde_json::Value::as_array_mut).into_iter().flatten() {
            if let (Some(cell), Some((location, spec, text, own_style, taken, line))) = (cell.as_object_mut(), locations.next()) {
                if let Some(field) = line.get("field").and_then(|f| field_range(f, positions)) {
                    let mut line = line.clone();
                    line["field"] = field;
                    cell.insert("lineField".to_string(), line);
                }
                cell.insert("location".to_string(), location.clone());
                cell.insert("specLocation".to_string(), spec.clone());
                cell.insert("text".to_string(), serde_json::Value::String(text.clone()));
                if !own_style.is_null() {
                    cell.insert("ownStyle".to_string(), own_style.clone());
                }
                if !taken.is_null() {
                    cell.insert("takenSpec".to_string(), taken.clone());
                }
            }
        }
    };
    if let Some(header) = content.get_mut("header") {
        put(header);
    }
    for row in content.get_mut("rows").and_then(serde_json::Value::as_array_mut).into_iter().flatten() {
        put(row);
    }
    if let Some(footer) = content.get_mut("footer") {
        put(footer);
    }
}

/// Writes the provenance into a serialized tree:
/// - every cross reference gets `form`, `targetLocation` and `targetKind` (what its written target names,
///   read with acdc's own rule `xref_target_kind`), so the renderer does not re-derive
///   asciidoctor's rule in TypeScript;
/// - every formatted span with an attribute list gets `attributeLocation`;
/// - every link, URL and mailto macro gets `targetLocation`.
fn annotate_provenance(value: &mut serde_json::Value, provenance: &Provenance) {
    match value {
        serde_json::Value::Array(items) => items.iter_mut().for_each(|v| annotate_provenance(v, provenance)),
        serde_json::Value::Object(map) => {
            if let Some(key) = json_span_key(map.get("location")) {
                provenance_at(map, &key, provenance);
            }
            // An automatic text is a copy of its target's title: it holds the title's own
            // nodes, locations and all, so annotating it again would expand a title that
            // references itself without end.
            map.iter_mut()
                .filter(|(field, _)| field.as_str() != "autoText")
                .for_each(|(_, v)| annotate_provenance(v, provenance));
        }
        _ => {}
    }
}

fn provenance_at(map: &mut serde_json::Map<String, serde_json::Value>, key: &SpanKey, provenance: &Provenance) {
    let xref = (map.get("name").and_then(serde_json::Value::as_str) == Some("xref"))
        .then(|| provenance.xrefs.get(key))
        .flatten();
    if let Some((form, target, target_location)) = xref {
        if let Some(text) = provenance.auto_texts.get(key) {
            map.insert("autoText".to_string(), text.clone());
        }
        map.insert("form".to_string(), serde_json::to_value(form).unwrap_or_default());
        map.insert("targetLocation".to_string(), target_location.clone());
        if let Ok(kind) = serde_json::to_value(acdc_parser::xref_target_kind(target, *form)) {
            map.insert("targetKind".to_string(), kind);
        }
    }
    if let Some(location) = provenance.attribute_lists.get(key) {
        map.insert("attributeLocation".to_string(), location.clone());
    }
    if map.get("name").and_then(serde_json::Value::as_str) == Some("ref")
        && let Some(location) = provenance.link_targets.get(key)
    {
        map.insert("targetLocation".to_string(), location.clone());
    }
    if provenance.hidden_schemes.contains(key) {
        map.insert("hideUriScheme".to_string(), serde_json::Value::Bool(true));
    }
}

/// Wraps a JS callback `(path: string) => string | null` so acdc's include
/// preprocessor reads files from a JS-managed source (e.g. Glyph's vault
/// cache). The callback runs SYNCHRONOUSLY — embedders pre-populate their
/// cache before calling `parse_block_with_resolver`.
///
/// The callback receives the include target resolved by the parser against the
/// including file. Returning a String yields the file content; returning
/// `null`/`undefined` signals not-found. The returned string is re-encoded as
/// UTF-8, so a leading U+FEFF should be stripped by the resolver.
///
/// The JS callback MUST NOT re-enter any wasm export.
struct JsIncludeProvider {
    callback: js_sys::Function,
}

/// Format a `JsValue` thrown from a JS resolver into a useful message.
fn js_err_message(value: &JsValue) -> String {
    if let Some(err) = value.dyn_ref::<js_sys::Error>() {
        return err.message().into();
    }
    if let Some(s) = value.as_string() {
        return s;
    }
    if let Ok(msg) = js_sys::Reflect::get(value, &JsValue::from_str("message"))
        && let Some(s) = msg.as_string()
    {
        return s;
    }
    format!("{value:?}")
}

impl IncludeSourceProvider for JsIncludeProvider {
    fn open(&self, target: &IncludeSourceTarget) -> Result<IncludeSource, IncludeSourceError> {
        let path: &Path = match target {
            IncludeSourceTarget::File(path) => path,
            IncludeSourceTarget::Uri(uri) => {
                return Err(IncludeSourceError::new(
                    IncludeSourceErrorKind::Unsupported,
                    format!("uri includes are not resolved: {uri}"),
                ));
            }
            _ => {
                return Err(IncludeSourceError::new(
                    IncludeSourceErrorKind::Unsupported,
                    "unsupported include target",
                ));
            }
        };
        let arg = JsValue::from_str(&path.to_string_lossy());
        let result = self.callback.call1(&JsValue::NULL, &arg).map_err(|e| {
            IncludeSourceError::new(
                IncludeSourceErrorKind::Unavailable,
                format!("js resolver threw: {}", js_err_message(&e)),
            )
        })?;
        if result.is_null() || result.is_undefined() {
            return Err(IncludeSourceError::new(
                IncludeSourceErrorKind::NotFound,
                format!("not found: {}", path.display()),
            ));
        }
        let s = result.as_string().ok_or_else(|| {
            IncludeSourceError::new(
                IncludeSourceErrorKind::Unavailable,
                "js resolver returned non-string value",
            )
        })?;
        Ok(IncludeSource::from_string(s))
    }
}

/// JS-friendly serializer: maps as plain objects, BigInt off, JSON-compatible.
fn js_serializer() -> serde_wasm_bindgen::Serializer {
    serde_wasm_bindgen::Serializer::new()
        .serialize_maps_as_objects(true)
        .serialize_large_number_types_as_bigints(false)
}

/// Install a panic hook that surfaces Rust panics in the browser console and has the next call
/// start a fresh instance: a panic aborts, leaving its stack taken and its borrows held, and
/// after enough of them no document composes.
fn ensure_panic_hook() {
    use std::sync::Once;
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        std::panic::set_hook(Box::new(|info| {
            console_error_panic_hook::hook(info);
            wasm_bindgen::handler::schedule_reinit();
        }));
    });
}

#[derive(Serialize, Debug, Clone, PartialEq, Eq)]
pub(crate) struct WarningJson {
    kind: String,
    message: String,
    line: Option<usize>,
    column: Option<usize>,
    file: Option<String>,
}

pub(crate) fn warning_to_json(w: &acdc_parser::Warning) -> WarningJson {
    let (line, column, file) = if let Some(loc) = w.source_location() {
        let f = loc.file.as_ref().map(|p| p.to_string_lossy().to_string());
        (
            Some(loc.location.start.line as usize),
            Some(loc.location.start.column as usize),
            f,
        )
    } else {
        (None, None, None)
    };
    WarningJson {
        kind: format!("{:?}", w.kind),
        message: w.kind.to_string(),
        line,
        column,
        file,
    }
}

fn parse_safe_mode(safe_mode: Option<&str>) -> SafeMode {
    safe_mode
        .and_then(|s| s.parse::<SafeMode>().ok())
        .unwrap_or(SafeMode::Unsafe)
}

fn options_builder(safe_mode: Option<&str>) -> OptionsBuilder<'static> {
    Options::builder().with_safe_mode(parse_safe_mode(safe_mode))
}

fn to_js(value: &impl Serialize) -> Result<JsValue, JsValue> {
    value
        .serialize(&js_serializer())
        .map_err(|e| JsValue::from_str(&format!("to_value: {e}")))
}

fn err_envelope(error: impl std::fmt::Display) -> Result<JsValue, JsValue> {
    to_js(&serde_json::json!({ "ok": false, "error": error.to_string() }))
}

/// Every position `{ line, col }` in this source gets `offset`: the UTF-16 offset of
/// that character in the caller's text, from acdc's own reading of it. A position in an
/// included file (`file` set) has none.
fn offset_at(object: &mut serde_json::Map<String, serde_json::Value>, positions: &acdc_parser::SourcePositions<'_>) {
    let at = match (object.get("line"), object.get("col"), object.get("file")) {
        (Some(line), Some(col), None) => line.as_u64().zip(col.as_u64()),
        _ => None,
    };
    if let Some(offset) = at.and_then(|(line, col)| positions.utf16(usize::try_from(line).ok()?, usize::try_from(col).ok()?)) {
        object.insert("offset".into(), serde_json::json!(offset));
    }
}

/// A location of nothing (`[start, end]`, its end before its start) stands right after its
/// end's character (`SourcePositions::span`): its start's `offset` says so, written after
/// its positions' own.
fn offset_empty_span(items: &mut [serde_json::Value], positions: &acdc_parser::SourcePositions<'_>) {
    let at = |p: &serde_json::Value| {
        if p.get("file").is_some() {
            return None;
        }
        Some((usize::try_from(p.get("line")?.as_u64()?).ok()?, usize::try_from(p.get("col")?.as_u64()?).ok()?))
    };
    if let [start, end] = items
        && let (Some(s), Some(e)) = (at(start), at(end))
        && e < s
        && let (Some(span), Some(object)) = (positions.utf16_span(s, e), start.as_object_mut())
    {
        object.insert("offset".into(), serde_json::json!(span.start));
    }
}

thread_local! { static PARSES: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }

/// Every parse this crate makes, counted (`parse_count`); `file` places it as that file's text.
pub(crate) fn parse_text(source: &str, file: Option<&str>, options: &Options<'_>) -> Result<acdc_parser::ParseResult, acdc_parser::Error> {
    PARSES.with(|n| n.set(n.get().wrapping_add(1)));
    match file {
        Some(file) => acdc_parser::parse_file_text(source, file, options),
        None => acdc_parser::parse(source, options),
    }
}

/// `parse_text` of reStructuredText, and how far each place of it reaches.
pub(crate) fn parse_rst(source: &str, file: Option<&str>, files: Option<acdc_rst::ReadFile<'_>>) -> Result<(acdc_parser::ParseResult, acdc_rst::Reach), acdc_rst::Error> {
    PARSES.with(|n| n.set(n.get().wrapping_add(1)));
    acdc_rst::parse_with_reach(source, file.map(Path::new), files)
}

/// How many parses this module has made since it loaded (D337: one per keystroke, none for lint).
#[wasm_bindgen]
pub fn parse_count() -> u32 {
    PARSES.with(std::cell::Cell::get)
}

fn document_envelope(
    source: &str,
    file: Option<&str>,
    options: Result<Options<'static>, acdc_parser::Error>,
) -> Result<JsValue, JsValue> {
    let options = match options {
        Ok(options) => options,
        Err(e) => return err_envelope(e),
    };
    match parse_text(source, file, &options) {
        Ok(result) => {
            let warnings: Vec<WarningJson> =
                result.warnings().iter().map(warning_to_json).collect();
            let mut envelope = document_fields(&result);
            envelope.insert("ok".into(), serde_json::Value::Bool(true));
            envelope.insert("value".into(), document_json(&result, source).map_err(|e| JsValue::from_str(&e))?);
            envelope.insert("warnings".into(), serde_json::to_value(warnings).map_err(|e| JsValue::from_str(&e.to_string()))?);
            to_js(&envelope)
        }
        Err(e) => err_envelope(e),
    }
}

/// The parsed document as the page reads it, for a whole parse and for every
/// keystroke's composition alike: the serialized tree with what the serializer
/// leaves out (provenance, block annotations, unset attributes, callout guards,
/// media, markers, attribute references, table cell spans, unread includes) and
/// UTF-16 offsets into `source`.
pub(crate) fn document_json(result: &acdc_parser::ParseResult, source: &str) -> Result<serde_json::Value, String> {
    let mut json = serialized_document(result)?;
    let positions = acdc_parser::SourcePositions::new(source);
    let annotations = Annotations::of(result, source, &positions)?;
    annotations.annotate_document(&mut json, result.document());
    Ok(json)
}

/// The parser's serialized tree, before any annotation.
pub(crate) fn serialized_document(result: &acdc_parser::ParseResult) -> Result<serde_json::Value, String> {
    acdc_parser::with_include_lines(|| serde_json::to_value(result.document())).map_err(|e| format!("serialize document: {e}"))
}

/// What annotations are made for: the whole document, or some of its blocks (`roots`, each with
/// what it holds when `deep`, else its own content alone) and the document's header, read with the
/// attributes in effect where the first root stands (`start`).
pub(crate) enum Scope<'d> {
    Whole(DocumentRef<'d>),
    Blocks { document: DocumentRef<'d>, roots: Vec<(acdc_parser::ast::BlockRef<'d>, bool)>, start: acdc_converters_core::TraversalContext<'d> },
}

impl<'d> Scope<'d> {
    const fn document(&self) -> DocumentRef<'d> {
        match self {
            Self::Whole(document) | Self::Blocks { document, .. } => *document,
        }
    }

    /// Every structural node in scope, in reading order.
    fn nodes(&self) -> Box<dyn Iterator<Item = StructuralRef<'d>> + '_> {
        match self {
            Self::Whole(document) => Box::new(StructuralRef::Document(*document).descendants()),
            Self::Blocks { roots, .. } => Box::new(roots.iter().flat_map(|&(block, deep)| {
                let node = StructuralRef::Block(block);
                std::iter::once(node).chain(deep.then(|| node.descendants()).into_iter().flatten())
            })),
        }
    }

    /// Every content field in scope, nested ones included, in reading order.
    fn contents(&self) -> Box<dyn Iterator<Item = ContentFieldRef<'d>> + '_> {
        match self {
            Self::Whole(document) => Box::new(document.content_occurrences()),
            Self::Blocks { document, roots, .. } => {
                let header = StructuralRef::Document(*document).children().take_while(|node| matches!(node, StructuralRef::Header(_))).flat_map(StructuralRef::content_occurrences);
                Box::new(header.chain(roots.iter().flat_map(|&(block, deep)| -> Box<dyn Iterator<Item = ContentFieldRef<'d>>> {
                    if deep {
                        Box::new(block.content_occurrences())
                    } else {
                        Box::new(StructuralRef::Block(block).content_fields().flat_map(|field| {
                            std::iter::once(field).chain(field.content().inlines().flat_map(|inline| inline.content_occurrences()))
                        }))
                    }
                })))
            }
        }
    }

    /// Every block and inline in scope with the attributes in effect where it stands.
    fn walk<E>(&self, visit: impl FnMut(&mut acdc_converters_core::TraversalContext<'d>, acdc_converters_core::walk::Visit<'d>) -> Result<(), E>) -> Result<(), E> {
        match self {
            Self::Whole(document) => acdc_converters_core::walk::walk_with_attributes(*document, visit),
            Self::Blocks { roots, start, .. } => acdc_converters_core::walk::walk_blocks(&mut start.clone(), roots.iter().copied(), visit),
        }
    }
}

/// What the page's annotations write, by where each node stands, for the nodes in scope: any
/// subtree of the serialized tree is annotated as it is in the whole.
pub(crate) struct Annotations<'a> {
    provenance: Provenance,
    blocks: [(&'static str, HashMap<SpanKey, String>); 6],
    guards: HashMap<SpanKey, (usize, usize)>,
    media: HashMap<SpanKey, serde_json::Value>,
    markers: HashMap<SpanKey, serde_json::Value>,
    attribute_references: HashSet<SpanKey>,
    cells: HashMap<SpanKey, TableExtra>,
    doc_attrs: HashMap<SpanKey, serde_json::Value>,
    /// Every place any of the above names.
    pub(crate) noted: HashSet<SpanKey>,
    /// How many structural nodes were in scope.
    pub(crate) nodes: usize,
    source: &'a str,
    directives: &'a [acdc_parser::IncludeDirective],
    positions: &'a acdc_parser::SourcePositions<'a>,
}

impl<'a> Annotations<'a> {
    pub(crate) fn of(result: &'a acdc_parser::ParseResult, source: &'a str, positions: &'a acdc_parser::SourcePositions<'a>) -> Result<Self, String> {
        Self::within(result, source, positions, &Scope::Whole(result.document()))
    }

    pub(crate) fn within<'d>(result: &'a acdc_parser::ParseResult, source: &'a str, positions: &'a acdc_parser::SourcePositions<'a>, scope: &Scope<'d>) -> Result<Self, String> {
        let (numbering_classes, numbering_types) = ordered_list_numbering(scope);
        let found = provenance(scope.contents().map(ContentFieldRef::content), Some(scope.document().references()));
        let attribute_references = attribute_reference_nodes(scope, &found);
        let mut annotations = Self {
            provenance: found,
            blocks: [
                ("captionPrefix", caption_prefixes(scope)),
                ("sectionNumber", section_numbers(scope)),
                ("numberingClass", numbering_classes),
                ("numberingType", numbering_types),
                ("sectionKind", section_kinds(scope)),
                ("sectionLevel", section_levels(scope)),
            ],
            guards: callout_guards(scope),
            media: media_targets(scope).map_err(|e| format!("media: {e}"))?,
            markers: block_markers(scope),
            attribute_references,
            cells: table_cell_locations(scope),
            doc_attrs: block_attributes(scope),
            noted: HashSet::new(),
            nodes: scope.nodes().count(),
            source,
            directives: result.include_directives(),
            positions,
        };
        let found = &annotations.provenance;
        let noted: HashSet<SpanKey> = found
            .xrefs
            .keys()
            .chain(found.link_targets.keys())
            .chain(&found.hidden_schemes)
            .chain(found.auto_texts.keys())
            .chain(found.attribute_lists.keys())
            .chain(annotations.blocks.iter().flat_map(|(_, values)| values.keys()))
            .chain(annotations.guards.keys())
            .chain(annotations.media.keys())
            .chain(annotations.markers.keys())
            .chain(&annotations.attribute_references)
            .chain(annotations.cells.keys())
            .chain(annotations.doc_attrs.keys())
            .cloned()
            .collect();
        annotations.noted = noted;
        Ok(annotations)
    }

    /// Both passes over `value`, a node of the serialized tree or a list of nodes.
    /// What `annotate_provenance` adds to `value` that names places elsewhere: a cross reference's
    /// target and automatic text, a link's target, an inline's attribute list (`provenance_at`).
    pub(crate) fn provenance_places<'s>(&'s self, value: &serde_json::Value, out: &mut Vec<&'s serde_json::Value>) {
        match value {
            serde_json::Value::Array(items) => items.iter().for_each(|v| self.provenance_places(v, out)),
            serde_json::Value::Object(map) => {
                if let Some(key) = json_span_key(map.get("location")) {
                    let name = map.get("name").and_then(serde_json::Value::as_str);
                    let found = &self.provenance;
                    if name == Some("xref")
                        && let Some((_, _, target)) = found.xrefs.get(&key)
                    {
                        out.push(target);
                        out.extend(found.auto_texts.get(&key));
                    }
                    if name == Some("ref") {
                        out.extend(found.link_targets.get(&key));
                    }
                    out.extend(found.attribute_lists.get(&key));
                }
                map.iter()
                    .filter(|(field, _)| field.as_str() != "autoText")
                    .for_each(|(_, v)| self.provenance_places(v, out));
            }
            _ => {}
        }
    }

    pub(crate) fn annotate(&self, value: &mut serde_json::Value) {
        annotate_early(value, &self.early(), true);
        annotate_late(value, &self.late());
    }

    /// The document node, its blocks taken out or not.
    pub(crate) fn annotate_document(&self, json: &mut serde_json::Value, document: DocumentRef<'_>) {
        self.annotate_document_ending(json, document, body_end_attributes(document));
    }

    /// `annotate_document` with the attributes the body ends on (`body_end_attributes`) known.
    pub(crate) fn annotate_document_ending(&self, json: &mut serde_json::Value, document: DocumentRef<'_>, body_end: serde_json::Value) {
        annotate_unset_attributes(json, document);
        annotate_early(json, &self.early(), true);
        // Where a manual page's name came from: `manname-id` says it only when the Name
        // section has an id.
        if document.manname_from_section()
            && let Some(object) = json.as_object_mut()
        {
            object.insert("mannameFromSection".into(), serde_json::Value::Bool(true));
        }
        if let Some(object) = json.as_object_mut() {
            object.insert("bodyEnd".into(), body_end);
        }
        annotate_late(json, &self.late());
    }

    fn early(&self) -> Early<'_> {
        Early {
            provenance: &self.provenance,
            blocks: &self.blocks,
            guards: &self.guards,
            media: &self.media,
            markers: &self.markers,
            attribute_references: &self.attribute_references,
        }
    }

    fn late(&self) -> Late<'_> {
        Late { cells: &self.cells, doc_attrs: &self.doc_attrs, source: self.source, directives: self.directives, positions: self.positions }
    }
}

/// What a parse answers beside its tree, for a whole parse and a composition alike.
pub(crate) fn document_fields(result: &acdc_parser::ParseResult) -> serde_json::Map<String, serde_json::Value> {
    let mut fields = serde_json::Map::new();
    fields.insert("includeDirectives".into(), serde_json::json!(result.include_directives()));
    fields.insert("doctitle".into(), serde_json::json!(acdc_converters_html::doctitle(result.document())));
    fields.insert(
        "description".into(),
        serde_json::json!(acdc_converters_html::head_meta(result.document().attributes(), "description")),
    );
    fields
}

/// Parse a full AsciiDoc document.
///
/// Returns `{ ok: true, value: <Document ASG>, warnings: [...] }` on success,
/// `{ ok: false, error }` on failure. `safe_mode` accepts `"unsafe"` (default),
/// `"safe"`, `"server"`, `"secure"`.
///
/// `attributes`: the application's attributes (`Options::with_attributes`), a JS object of
/// name → value, `false` for an attribute unset; absent for none.
#[wasm_bindgen]
pub fn parse_block(source: &str, safe_mode: Option<String>, attributes: Option<js_sys::Object>) -> Result<JsValue, JsValue> {
    ensure_panic_hook();
    let builder = match with_js_attributes(options_builder(safe_mode.as_deref()), attributes) {
        Ok(builder) => builder,
        Err(e) => return err_envelope(e),
    };
    document_envelope(source, None, builder.build())
}

/// `builder` with the application's attributes from a JS object of name → string, `true` for
/// a bare one, `false` for one unset; unchanged with none.
fn with_js_attributes(builder: OptionsBuilder<'static>, attributes: Option<js_sys::Object>) -> Result<OptionsBuilder<'static>, String> {
    let Some(attributes) = attributes else { return Ok(builder) };
    let map: serde_json::Map<String, serde_json::Value> = serde_wasm_bindgen::from_value(attributes.into()).map_err(|e| format!("attributes: {e}"))?;
    let mut pairs = Vec::with_capacity(map.len());
    for (name, value) in map {
        let value = match value {
            serde_json::Value::String(s) => acdc_parser::AttributeValue::String(s.into()),
            serde_json::Value::Bool(b) => acdc_parser::AttributeValue::Bool(b),
            other => return Err(format!("attribute {name}: not a string or a boolean: {other}")),
        };
        pairs.push((name, value));
    }
    Ok(builder.with_attributes(pairs))
}

/// Parse a fragment of inline AsciiDoc and return the inline nodes, in the
/// same envelope as `parse_block`.
#[wasm_bindgen]
pub fn parse_inline(source: &str, safe_mode: Option<String>) -> Result<JsValue, JsValue> {
    ensure_panic_hook();
    let options = match options_builder(safe_mode.as_deref()).build() {
        Ok(options) => options,
        Err(e) => return err_envelope(e),
    };
    match acdc_parser::parse_inline(source, &options) {
        Ok(result) => {
            let warnings: Vec<WarningJson> =
                result.warnings().iter().map(warning_to_json).collect();
            let content = result.content();
            let mut json = serde_json::to_value(content)
                .map_err(|e| JsValue::from_str(&format!("serialize inlines: {e}")))?;
            let nested = content
                .inlines()
                .flat_map(|inline| inline.content_occurrences().map(ContentFieldRef::content));
            let provenance = provenance(std::iter::once(content).chain(nested), None);
            annotate_provenance(&mut json, &provenance);
            to_js(&serde_json::json!({ "ok": true, "value": json, "warnings": warnings }))
        }
        Err(e) => err_envelope(e),
    }
}

/// Parse a full AsciiDoc document with `include::` directives resolved via
/// a JS callback.
///
/// - `virtual_current_file`: the document's path, whose parent anchors relative
///   include targets and is its `docdir`.
/// - `js_resolver`: `(path: string) => string | null`, called synchronously
///   for each include target.
#[wasm_bindgen]
pub fn parse_block_with_resolver(
    source: &str,
    safe_mode: Option<String>,
    virtual_current_file: String,
    js_resolver: js_sys::Function,
    attributes: Option<js_sys::Object>,
) -> Result<JsValue, JsValue> {
    ensure_panic_hook();
    let builder = match with_js_attributes(options_builder(safe_mode.as_deref()), attributes) {
        Ok(builder) => builder,
        Err(e) => return err_envelope(e),
    };
    // The page is the file the vault holds (asciidoctor `load_file`): it sets `docfile`,
    // `docdir`, `docname`, anchors relative includes and names itself in an unresolved
    // include's line.
    let options = builder
        .with_include_loader(IncludeLoader::custom(JsIncludeProvider {
            callback: js_resolver,
        }))
        .build();
    document_envelope(source, Some(&virtual_current_file), options)
}

/// The include directives a parse of `source` acts on, without parsing it: the preprocessor
/// alone runs, calling `js_resolver` for each file it reads as `parse_block_with_resolver`
/// does, so the paths it asks for are every file that parse reads.
///
/// Returns `{ ok: true, value: [{ line, target_column, target, resolved_target, path, uri }] }`
/// or `{ ok: false, error }`.
#[wasm_bindgen]
pub fn include_directives(
    source: &str,
    safe_mode: Option<String>,
    virtual_current_file: String,
    js_resolver: js_sys::Function,
    attributes: Option<js_sys::Object>,
) -> Result<JsValue, JsValue> {
    ensure_panic_hook();
    let builder = match with_js_attributes(options_builder(safe_mode.as_deref()), attributes) {
        Ok(builder) => builder,
        Err(e) => return err_envelope(e),
    };
    let options = match builder
        .with_include_loader(IncludeLoader::custom(JsIncludeProvider { callback: js_resolver }))
        .build()
    {
        Ok(options) => options,
        Err(e) => return err_envelope(e),
    };
    match acdc_parser::include_directives_of_file_text(source, &virtual_current_file, &options) {
        Ok(directives) => to_js(&serde_json::json!({ "ok": true, "value": directives })),
        Err(e) => err_envelope(e),
    }
}

/// `acdc-lint`'s findings for the parse the last `compose_document` of `doc_key` made of `source`
/// at `tick` (`compose::lint_last`): `{ ok: true, diagnostics }`, or `{ ok: true, stale: true }`
/// when that compose was of other text. Never parses.
#[wasm_bindgen]
pub fn lint_document(doc_key: &str, tick: u32, source: &str) -> Result<JsValue, JsValue> {
    ensure_panic_hook();
    match compose::lint_last(doc_key, tick, source) {
        Some(diagnostics) => to_js(&serde_json::json!({ "ok": true, "diagnostics": diagnostics })),
        None => to_js(&serde_json::json!({ "ok": true, "stale": true })),
    }
}

/// One parse per keystroke for the page: the tree and acdc's marked HTML, cut into units,
/// handing back only the units whose HTML changed since the frame the page shows (`base_tick`,
/// from the page's `renderedTick`). Lint reads this parse later (`lint_document`).
///
/// - `file` / `resolver`: as `parse_block_with_resolver`; both absent parses without includes.
/// - `doc_key`: names the document, so a frame of another document is never a base.
/// - `remember_only`: the parse is kept as frame `tick` and nothing of it is handed back:
///   `{ ok: true }`, or the error as below.
///
/// Returns `{ ok: true, full, units, near, document, header, lists, preamble, warnings, ms }` and the
/// fields a whole parse answers beside its tree (`document_fields`), each unit
/// `{ index, kept: true, from, start }` or `{ index, kept: false, tree, html, start }`, each list
/// `[first, end)` unit indices; or `{ ok: false, error }`. With `near` (`{ at, gone, shift }`)
/// `units` are only those standing in place of the base frame's `at..at + gone`: every unit
/// before them is the frame's, every one after the frame's moved `shift` when it has a start.
#[wasm_bindgen]
#[allow(clippy::too_many_arguments)]
pub fn compose_document(
    source: &str,
    safe_mode: Option<String>,
    attributes: Option<js_sys::Object>,
    file: Option<String>,
    resolver: Option<js_sys::Function>,
    doc_key: &str,
    base_tick: Option<u32>,
    tick: u32,
    remember_only: Option<bool>,
) -> Result<JsValue, JsValue> {
    ensure_panic_hook();
    let mut builder = match with_js_attributes(options_builder(safe_mode.as_deref()), attributes) {
        Ok(builder) => builder,
        Err(e) => return err_envelope(e),
    };
    if let Some(callback) = resolver {
        builder = builder.with_include_loader(IncludeLoader::custom(JsIncludeProvider { callback }));
    }
    compose_envelope(&compose::ComposeInput { syntax: compose::Syntax::AsciiDoc, source, file: file.as_deref(), files: None, doc_key, base_tick, tick }, builder, remember_only)
}

/// `compose_document` of reStructuredText: the same answer. Nothing of it is read as `AsciiDoc`,
/// and `lint_document` has no findings for it. Without `resolver` an `include` shows its source.
#[wasm_bindgen]
pub fn compose_rst_document(source: &str, file: Option<String>, resolver: Option<js_sys::Function>, doc_key: &str, base_tick: Option<u32>, tick: u32, remember_only: Option<bool>) -> Result<JsValue, JsValue> {
    ensure_panic_hook();
    let read = resolver.map(js_file);
    let files = read.as_ref().map(|read| read as acdc_rst::ReadFile<'_>);
    compose_envelope(&compose::ComposeInput { syntax: compose::Syntax::Rst, source, file: file.as_deref(), files, doc_key, base_tick, tick }, options_builder(None), remember_only)
}

/// What `resolver` gives for a path: a file's text, null when there is none, or undefined when it
/// is not read yet, which ends the parse with an error once every such file was asked for.
fn js_file(resolver: js_sys::Function) -> impl Fn(&str) -> Result<Option<String>, acdc_rst::NotRead> {
    move |path| match resolver.call1(&JsValue::NULL, &JsValue::from_str(path)) {
        Ok(text) if text.is_undefined() => Err(acdc_rst::NotRead),
        Ok(text) => Ok(text.as_string()),
        Err(_) => Ok(None),
    }
}

/// What `compose_document` answers for `input`.
fn compose_envelope(input: &compose::ComposeInput<'_>, builder: OptionsBuilder<'static>, remember_only: Option<bool>) -> Result<JsValue, JsValue> {
    match compose::compose(input, builder) {
        Ok(_) if remember_only == Some(true) => to_js(&serde_json::json!({ "ok": true })),
        Ok(composed) => {
            let sent = composed.near.map_or(0..composed.units.len(), |near| near.at..near.at + near.made);
            let units: Vec<serde_json::Value> = composed
                .units
                .into_iter()
                .zip(&composed.places)
                .skip(sent.start)
                .take(sent.len())
                .map(|(unit, stand)| match unit {
                    compose::Unit::Kept { index, from, .. } => {
                        serde_json::json!({ "index": index, "kept": true, "from": from, "was": stand.was, "at": stand.at })
                    }
                    compose::Unit::Changed { index, tree, html, .. } => {
                        serde_json::json!({ "index": index, "kept": false, "tree": tree, "html": html, "at": stand.at })
                    }
                })
                .collect();
            let near = composed.near.map(|near| serde_json::json!({ "at": near.at, "gone": near.gone, "shift": near.shift }));
            let edit = composed.edit.map(|edit| serde_json::json!({ "at": edit.at, "oldEnd": edit.old_end, "newEnd": edit.new_end, "lines": edit.lines, "firstLine": edit.first_line, "lastLine": edit.last_line, "columns": edit.columns, "reaching": composed.reaching }));
            let lists: Vec<[usize; 2]> = composed.lists.iter().map(|range| [range.start, range.end]).collect();
            let preamble = composed.preamble.as_ref().map(|range| [range.start, range.end]);
            let footnotes: Vec<serde_json::Value> = composed
                .footnotes
                .into_iter()
                .zip(&composed.note_places)
                .map(|(note, compose::NoteStand { stand, writer })| {
                    let writer = match writer {
                        None => serde_json::Value::Null,
                        Some(compose::Writer::Header) => serde_json::json!("header"),
                        Some(compose::Writer::Unit(index)) => serde_json::json!(index),
                    };
                    match note {
                        compose::Note::Kept { from, .. } => serde_json::json!({ "kept": true, "from": from, "was": stand.was, "at": stand.at, "writer": writer }),
                        compose::Note::Changed { number, id, .. } => serde_json::json!({ "kept": false, "number": number, "id": id, "at": stand.at, "writer": writer }),
                    }
                })
                .collect();
            let mut envelope = composed.fields;
            for (key, value) in [
                ("ok", serde_json::Value::Bool(true)),
                ("full", serde_json::Value::Bool(composed.full)),
                ("units", serde_json::Value::Array(units)),
                ("near", near.unwrap_or(serde_json::Value::Null)),
                ("edit", edit.unwrap_or(serde_json::Value::Null)),
                ("document", composed.document),
                ("header", serde_json::json!(composed.header)),
                ("headerKept", serde_json::Value::Bool(composed.header_kept)),
                ("lists", serde_json::json!(lists)),
                ("preamble", serde_json::json!(preamble)),
                ("warnings", serde_json::json!(composed.warnings)),
                ("rows", serde_json::json!(composed.rows)),
                ("ms", serde_json::json!(composed.ms)),
                ("work", serde_json::json!(composed.work)),
                ("wholeBecause", serde_json::json!(composed.whole_because)),
            ] {
                envelope.insert(key.into(), value);
            }
            let envelope = to_js(&envelope)?;
            // Every note of the document, on every key: crossed as one string, not value by value.
            let footnotes = js_sys::JSON::parse(&serde_json::Value::Array(footnotes).to_string())?;
            js_sys::Reflect::set(&envelope, &JsValue::from_str("footnotes"), &footnotes)?;
            Ok(envelope)
        }
        Err(e) => err_envelope(e),
    }
}

/// The shell the converter draws around a block of `kind` (`shell::KINDS`) varying by `params`
/// (`shell::ShellParams`): its slots and places as `shell::template` says.
///
/// Returns `{ ok: true, html }` or `{ ok: false, error }`.
#[wasm_bindgen]
pub fn shell_template(kind: &str, params: JsValue) -> Result<JsValue, JsValue> {
    ensure_panic_hook();
    let params: shell::ShellParams = if params.is_undefined() || params.is_null() {
        shell::ShellParams::default()
    } else {
        match serde_wasm_bindgen::from_value(params) {
            Ok(params) => params,
            Err(e) => return err_envelope(e),
        }
    };
    match shell::template(kind, &params) {
        Ok(html) => to_js(&serde_json::json!({ "ok": true, "html": html })),
        Err(e) => err_envelope(e),
    }
}

/// The block kinds `shell_template` draws.
#[wasm_bindgen]
pub fn shell_kinds() -> Result<JsValue, JsValue> {
    to_js(&shell::KINDS.iter().chain(shell_table::KINDS).chain(shell_doc::KINDS).collect::<Vec<_>>())
}

/// Parse a full AsciiDoc document and render it to HTML: embedded unless `embedded` is
/// `false`, which renders the standalone page with its header.
///
/// Returns `{ ok: true, html, warnings }` or `{ ok: false, error }`.
#[wasm_bindgen]
pub fn render_html(
    source: &str,
    safe_mode: Option<String>,
    embedded: Option<bool>,
) -> Result<JsValue, JsValue> {
    ensure_panic_hook();
    let embedded = embedded.unwrap_or(true);
    let converter = match acdc_converters_html::Converter::new(
        acdc_converters_core::Options::builder().embedded(embedded).build(),
        options_builder(safe_mode.as_deref()),
    ) {
        Ok(converter) => converter,
        Err(e) => return err_envelope(e),
    };
    let result = match parse_text(source, None, converter.parser_options()) {
        Ok(result) => result,
        Err(e) => return err_envelope(e),
    };
    let warnings: Vec<WarningJson> = result.warnings().iter().map(warning_to_json).collect();
    let render_opts = acdc_converters_html::RenderOptions {
        embedded,
        ..acdc_converters_html::RenderOptions::default()
    };
    let html = converter
        .convert_to_string(result.document(), &render_opts)
        .map_err(|e| JsValue::from_str(&format!("render: {e}")))?;
    to_js(&serde_json::json!({ "ok": true, "html": html, "warnings": warnings }))
}

/// A block's authored `subs` entries (as `metadata.substitutions` carries them)
/// resolved against `baseline` — `normal`, `verbatim` or `none` — the way the parser
/// resolves them: the substitutions to apply, in order.
/// An inter-document cross-reference's destination and fallback text under the document's
/// file controls (`relfilesuffix`, `outfilesuffix`, `relfileprefix`; `None` = unset), as
/// acdc's HTML converter draws it. `None` when `target` does not name another document.
#[wasm_bindgen]
pub fn interdocument_link(
    target: &str,
    relfilesuffix: Option<String>,
    outfilesuffix: Option<String>,
    relfileprefix: Option<String>,
) -> Option<Vec<String>> {
    acdc_converters_core::xref::interdocument_link(
        target,
        relfilesuffix.as_deref(),
        outfilesuffix.as_deref(),
        relfileprefix.as_deref(),
    )
    .map(|(destination, text)| vec![destination, text])
}

/// A `mailto:` link's destination from its written target and positional subject and body,
/// as acdc's converters build it.
#[wasm_bindgen]
pub fn mailto_href(target: &str, subject: Option<String>, body: Option<String>) -> String {
    acdc_converters_core::link::mailto_href(target, subject.as_deref(), body.as_deref())
}

#[wasm_bindgen]
pub fn resolve_substitutions(entries: Vec<String>, baseline: &str) -> Result<Vec<String>, JsError> {
    let defaults: &[Substitution] = match baseline {
        "normal" => NORMAL,
        "verbatim" => VERBATIM,
        "none" => &[],
        other => return Err(JsError::new(&format!("unknown substitution baseline `{other}`"))),
    };
    Ok(SubstitutionSpec::Source(entries)
        .resolve(defaults)
        .iter()
        .map(ToString::to_string)
        .collect())
}

/// The names a text run's marker can give its field (`acdc_converters_html::RunField`).
#[wasm_bindgen]
pub fn run_field_names() -> Vec<String> {
    acdc_converters_html::RunField::ALL.iter().map(|field| field.name().to_owned()).collect()
}

/// An include path as the parser reads it (`acdc_parser::normalize_lexical`): `.` and `..`
/// collapsed on the text, a leading `/` kept, a leading `..` of a relative path kept.
#[wasm_bindgen]
pub fn normalize_include_path(path: &str) -> String {
    acdc_parser::normalize_lexical(Path::new(path)).to_string_lossy().into_owned()
}

/// `text` as a footnote's brackets hold it (`acdc_parser::write_footnote_text`); `None` when no
/// bytes hold it.
#[wasm_bindgen]
pub fn write_footnote_text(text: &str) -> Result<Option<String>, JsError> {
    let options = options_builder(None).build().map_err(|e| JsError::new(&e.to_string()))?;
    acdc_parser::write_footnote_text(text, &options).map_err(|e| JsError::new(&e.to_string()))
}

/// The text a footnote's `written` bytes stand for (`acdc_parser::read_macro_text`).
#[wasm_bindgen]
pub fn read_footnote_text(written: &str) -> String {
    acdc_parser::read_macro_text("footnote:", written)
}

/// Return the underlying `acdc-parser` version.
/// Where each line of `source` ends, in UTF-16 code units: its content's end, then the next
/// line's start, two values per line (`SourcePositions::utf16_line_ends`).
#[wasm_bindgen]
pub fn line_ends(source: &str) -> Vec<u32> {
    acdc_parser::SourcePositions::new(source).utf16_line_ends()
}

#[wasm_bindgen]
pub fn version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// One `acdc-lint` diagnostic, flattened for the JS envelope. `lint` is the
/// stable rule id (kebab-case, e.g. `one-sentence-per-line`).
#[derive(serde::Serialize, Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LintJson {
    lint: String,
    level: String,
    message: String,
    help: Option<String>,
    line: Option<usize>,
    column: Option<usize>,
}

pub(crate) fn lint_diag_to_json(d: &acdc_lint::LintDiagnostic) -> LintJson {
    let (line, column) = d.location().map_or((None, None), |loc| {
        (
            Some(loc.location.start.line as usize),
            Some(loc.location.start.column as usize),
        )
    });
    LintJson {
        lint: d.lint().name().to_string(),
        level: d.level().to_string(),
        message: d.message().to_string(),
        help: d.help().map(str::to_string),
        line,
        column,
    }
}

/// Lint an AsciiDoc document with `acdc-lint`'s full default rule set.
///
/// Returns `{ ok: true, diagnostics: [{ lint, level, message, help, line,
/// column }, …] }` or `{ ok: false, error }`.
#[wasm_bindgen]
pub fn lint_block(source: &str) -> Result<JsValue, JsValue> {
    ensure_panic_hook();
    let options = acdc_lint::LintOptions::new(Vec::new());
    let parser = Options::builder()
        .with_safe_mode(acdc_parser::SafeMode::default())
        .with_compatibility_mode(acdc_parser::CompatibilityMode::default())
        .build();
    match parser.and_then(|parser| parse_text(source, None, &parser)) {
        Ok(parsed) => {
            let report = acdc_lint::lint_parsed(source, &parsed, &options);
            let diagnostics: Vec<LintJson> =
                report.diagnostics().iter().map(lint_diag_to_json).collect();
            to_js(&serde_json::json!({ "ok": true, "diagnostics": diagnostics }))
        }
        Err(e) => err_envelope(e),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use acdc_parser::{IncludeLoader, IncludeSource, IncludeSourceError, IncludeSourceErrorKind, IncludeSourceTarget};
    use serde_json::Value;

    /// What holds the words, `$` where the lines go.
    const STRUCTURES: [(&str, &str); 13] = [
        ("paragraph", "$"),
        ("listing", "----\n$\n----"),
        ("literal", "....\n$\n...."),
        ("bold", "say **go\n$\nend** now"),
        ("list item", "* item\n$"),
        ("footnote", "say footnote:[go\n$\nend] now"),
        ("cell", "|===\n|go\n$\n|==="),
        ("AsciiDoc cell", "|===\na|go\n$\n|==="),
        ("button", "say btn:[go\n$\nend] now"),
        ("html", "++++\n<b>\n$\n</b>\n++++"),
        ("inline html", "say +++<b>go\n$\nend</b>+++ now"),
        ("escaped html", "say ++<b>go\n$\nend</b>++ now"),
        // Its separator cuts a drawn line into cells.
        ("cells of a line", "[cols=1]\n:===\ngo\n$\n:==="),
    ];

    const AROUND: [&str; 6] = ["$", "$\nbelow 下", "above 😀 上\n$", "above 上\n$\nbelow 下", "$\n$", "above 上\n$\n$\nbelow 下"];

    const FILES: [(&str, &str); 5] = [
        ("held.adoc", "\u{feff}alpha 😀 one\r\n// left out\r\nbeta 二\r\ngamma\r\n"),
        ("tags.adoc", "<i>\nalpha 😀 one</i>\n"),
        ("outer.adoc", "outer 😀 one\ninclude::held.adoc[lines=1;4]\nouter two"),
        ("unread.adoc", "outer 😀 one\ninclude::gone.adoc[]\nouter two"),
        ("away.adoc", "outer 😀 one\ninclude::{away}.adoc[]"),
    ];

    fn file(name: &str) -> Option<&'static str> {
        FILES.iter().find(|(held, _)| *held == name).map(|(_, text)| *text)
    }

    fn parsed(page: &str) -> Result<(acdc_parser::ParseResult, Value), String> {
        let load = |target: &IncludeSourceTarget| {
            let name = match target {
                IncludeSourceTarget::File(path) => path.file_name().and_then(|name| name.to_str()).unwrap_or_default(),
                _ => "",
            };
            file(name).map(IncludeSource::from_string).ok_or_else(|| IncludeSourceError::new(IncludeSourceErrorKind::NotFound, name.to_owned()))
        };
        let options = crate::options_builder(None).with_include_loader(IncludeLoader::custom(load)).build().map_err(|e| e.to_string())?;
        let result = crate::parse_text(page, Some("/doc/main.adoc"), &options).map_err(|e| e.to_string())?;
        let json = crate::document_json(&result, page).map_err(|e| format!("{page:?}: {e}"))?;
        Ok((result, json))
    }

    /// Every text of `tree`, in order.
    fn texts<'t>(tree: &'t Value, out: &mut Vec<&'t Value>) {
        match tree {
            Value::Array(items) => items.iter().for_each(|item| texts(item, out)),
            Value::Object(map) if matches!(map.get("name").and_then(Value::as_str), Some("text" | "raw")) => out.push(tree),
            Value::Object(map) => map.values().for_each(|value| texts(value, out)),
            _ => {}
        }
    }

    fn value(node: &Value) -> &str {
        node["value"].as_str().unwrap_or_default()
    }

    /// The words of `tree`, each run of neighbouring texts of one kind as one.
    fn words(tree: &Value) -> Vec<(String, String)> {
        let mut held = Vec::new();
        texts(tree, &mut held);
        let mut out: Vec<(String, String)> = Vec::new();
        for node in held {
            let name = node["name"].to_string();
            match out.last_mut() {
                Some((last, said)) if *last == name => said.push_str(value(node)),
                _ => out.push((name, value(node).to_owned())),
            }
        }
        out
    }

    /// The characters from a line and column on, of a text as the parser reads it: blanks at a
    /// line's end are not read, and the last line ends as the others do.
    fn written(text: &str, at: &Value) -> Option<String> {
        let number = |field: &str| usize::try_from(at[field].as_u64()?).ok()?.checked_sub(1);
        let rest: String = text.trim_start_matches('\u{feff}').lines().skip(number("line")?).flat_map(|line| [line.trim_end(), "\n"]).collect();
        Some(rest.chars().skip(number("col")?).collect())
    }

    /// What is wrong with where a stretch says it is written, if anything is.
    fn misplaced(stretch: &Value, page: &str, preprocessed: &str) -> Option<String> {
        let content = value(stretch);
        let Some(location) = stretch.get("location") else {
            let made = |words: &str| preprocessed.lines().any(|line| (line.starts_with(":leveloffset") || line.starts_with("Unresolved directive in ")) && line.contains(words));
            let made = content.split('\n').all(|line| line.trim().is_empty() || made(line));
            return (!made).then(|| "words written somewhere have no place".to_owned());
        };
        let (start, end) = (&location[0], &location[1]);
        if start.get("file") != end.get("file") || start.get("includeLine") != end.get("includeLine") {
            return Some("it is of two files".to_owned());
        }
        let source = match start["file"].as_array().and_then(|chain| chain.last()).and_then(Value::as_str) {
            Some(name) => {
                let directive = usize::try_from(start["includeLine"].as_u64()?).ok()?;
                if !page.lines().nth(directive.checked_sub(1)?).is_some_and(|line| line.starts_with("include::")) {
                    return Some(format!("line {directive} includes nothing"));
                }
                if start.get("offset").is_some() || end.get("offset").is_some() {
                    return Some("a place in another file has an offset".to_owned());
                }
                file(name)?
            }
            None => page,
        };
        let mut there = written(source, start)?;
        let same = |(a, b): (char, char)| a == b || a == ' ' && b == '\n';
        if there.chars().count() < content.chars().count() || !content.chars().zip(there.chars()).all(same) {
            return Some(format!("{:?} is written there", there.chars().take(30).collect::<String>()));
        }
        there = written(source, end)?;
        let last = content.chars().next_back()?;
        (!there.chars().next().is_some_and(|letter| same((last, letter)))).then(|| format!("it ends at {end}"))
    }

    fn holds(tree: &Value, field: &str) -> bool {
        match tree {
            Value::Array(items) => items.iter().any(|item| holds(item, field)),
            Value::Object(map) => map.contains_key(field) || map.values().any(|value| holds(value, field)),
            _ => false,
        }
    }

    fn page(holds: &str, around: &str, directive: &str) -> String {
        format!(":away: gone\n:experimental:\n\n{}\n", holds.replace('$', &around.replace('$', directive)))
    }

    fn report(rows: usize, wrong: &BTreeMap<String, (usize, String)>) -> Result<(), String> {
        if wrong.is_empty() {
            return Ok(());
        }
        let said: Vec<String> = wrong.iter().map(|(kind, (count, first))| format!("{count} x {kind}, first\n    {first}")).collect();
        Err(format!("of {rows} pages\n{}", said.join("\n")))
    }

    #[test]
    fn an_unread_include_says_its_own_words() -> Result<(), String> {
        let (mut rows, mut wrong) = (0, BTreeMap::new());
        for (structure, holder) in STRUCTURES {
            for around in AROUND {
                for (directive, target) in [("include::gone.adoc[]", "gone.adoc"), ("include::gone-中文 b.adoc[lines=1]", "gone-中文 b.adoc"), ("include::{away}.adoc[]", "gone.adoc")] {
                    for crlf in [false, true] {
                        // A bracket closes a macro's text early.
                        if ["footnote", "button"].contains(&structure) && directive != "include::gone.adoc[]" {
                            continue;
                        }
                        rows += 1;
                        let page = page(holder, around, directive);
                        let page = if crlf { page.replace('\n', "\r\n") } else { page };
                        let mut say = |what: &str, said: String| wrong.entry(format!("{structure}, {directive}: {what}")).or_insert_with(|| (0, format!("{page:?}\n    {said}"))).0 += 1;
                        let (result, tree) = match parsed(&page) {
                            Ok(read) => read,
                            Err(why) => {
                                say("not drawn", why);
                                continue;
                            }
                        };
                        let flat = parsed(result.preprocessed_source())?.1;
                        if words(&tree) != words(&flat) {
                            say("other words", format!("{:?}, not {:?}", words(&tree), words(&flat)));
                        }
                        let mut held = Vec::new();
                        texts(&tree, &mut held);
                        let units: Vec<u16> = page.encode_utf16().collect();
                        let mut marked = 0;
                        for node in held {
                            let count = value(node).chars().count();
                            let Some(entries) = node.get("unreadInclude") else {
                                if value(node).contains("Unresolved directive") {
                                    say("a drawn line does not say so", node.to_string());
                                }
                                let stretches = node.get("pieces").and_then(Value::as_array).map_or_else(|| vec![node], |pieces| pieces.iter().collect());
                                if let Some(why) = stretches.iter().find_map(|stretch| misplaced(stretch, &page, result.preprocessed_source())) {
                                    say("a place beside it", format!("{node}: {why}"));
                                }
                                continue;
                            };
                            marked += 1;
                            let offset = |end: usize| node["location"][end]["offset"].as_u64().and_then(|at| usize::try_from(at).ok());
                            let covered = offset(0).zip(offset(1)).and_then(|(from, to)| String::from_utf16(units.get(from..=to)?).ok()).unwrap_or_default();
                            let whole = !["footnote", "button", "cells of a line"].contains(&structure);
                            let own = if directive.contains('{') { 0 } else { covered.chars().count() };
                            let expected = serde_json::json!([{ "target": target, "at": 0, "words": count - own.min(count), "own": own, "stands": covered.chars().count() }]);
                            let tail: String = value(node).chars().skip(count - own.min(count)).collect();
                            if *entries != expected || own > 0 && tail != covered || whole && covered != directive || !(if structure == "cells of a line" { directive.contains(&covered) } else { directive.starts_with(&covered) }) || node.get("pieces").is_some() {
                                say("its entry", format!("{node}, not {expected}"));
                            }
                        }
                        let lines = around.matches('$').count();
                        if marked < lines || marked > lines && structure != "cells of a line" {
                            say("how many lines are marked", format!("{marked}: {tree}"));
                        }
                        if holds(&tree, "drawn") {
                            say("the parser's own field is left", tree.to_string());
                        }
                    }
                }
            }
        }
        report(rows, &wrong)
    }

    #[test]
    fn an_included_place_is_its_files_line_and_column() -> Result<(), String> {
        let (mut rows, mut included, mut cut, mut wrong) = (0, 0, 0, BTreeMap::new());
        for (structure, holder) in STRUCTURES {
            for around in AROUND {
                for directive in ["held.adoc[]", "held.adoc[lines=1;4]", "held.adoc[leveloffset=+1]", "held.adoc[indent=2]", "tags.adoc[]", "outer.adoc[]", "unread.adoc[]", "away.adoc[]"] {
                    // A bracket closes a macro's text early.
                    if ["footnote", "button"].contains(&structure) && ["unread.adoc[]", "away.adoc[]"].contains(&directive) {
                        continue;
                    }
                    rows += 1;
                    let page = page(holder, around, &format!("include::{directive}"));
                    let mut say = |what: &str, said: String| wrong.entry(format!("{structure}, {directive}: {what}")).or_insert_with(|| (0, format!("{page:?}\n    {said}"))).0 += 1;
                    let (result, tree) = match parsed(&page) {
                        Ok(read) => read,
                        Err(why) => {
                            say("not drawn", why);
                            continue;
                        }
                    };
                    let flat = parsed(result.preprocessed_source())?.1;
                    if words(&tree) != words(&flat) {
                        say("other words", format!("{:?}, not {:?}", words(&tree), words(&flat)));
                    }
                    let mut held = Vec::new();
                    texts(&tree, &mut held);
                    for node in held {
                        let stretches = node.get("pieces").and_then(Value::as_array);
                        if let Some(pieces) = stretches {
                            cut += 1;
                            let placed: Vec<&Value> = pieces.iter().filter_map(|piece| piece.get("location")).collect();
                            let span = placed.first().zip(placed.last()).map(|(first, last)| serde_json::json!([first[0], last[1]]));
                            if node["name"] != "raw" || pieces.len() < 2 || pieces.iter().map(value).collect::<String>() != value(node) || node.get("location") != span.as_ref() {
                                say("the pieces are not the text", node.to_string());
                            }
                        }
                        for stretch in stretches.map_or_else(|| vec![node], |pieces| pieces.iter().collect()) {
                            included += usize::from(stretch["location"][0].get("file").is_some());
                            if let Some(why) = misplaced(stretch, &page, result.preprocessed_source()) {
                                say("a place", format!("{stretch}: {why}"));
                            }
                        }
                    }
                    if holds(&tree, "drawn") || holds(&tree, "unreadInclude") {
                        say("a line drawn in another file is marked as the page's", tree.to_string());
                    }
                    let plain = serde_json::to_value(result.document()).map_err(|e| e.to_string())?;
                    if holds(&plain, "drawn") || holds(&plain, "pieces") {
                        say("the plain ASG has the page's fields", plain.to_string());
                    }
                }
            }
        }
        assert!(included > rows && cut > 50, "fixture control: {included} included places, {cut} cut texts in {rows} pages");
        report(rows, &wrong)
    }
}

#[cfg(test)]
mod line_field_tests {
    /// Every field of `csv-quoted-blanks.json`, read through a whole document (each line's
    /// trailing blanks dropped by the reader), runs from the separator (or line start) before it
    /// to the separator (or line end) after it: the blanks at a line's end are its last field's.
    #[test]
    fn a_field_runs_separator_to_separator_in_the_written_text() -> Result<(), String> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../acdc-parser/tests/fixtures/csv-quoted-blanks.json");
        let spec: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
        let strings = |v: &serde_json::Value| -> Vec<String> { v.as_array().into_iter().flatten().filter_map(|s| s.as_str().map(String::from)).collect() };
        let rows: Vec<Vec<String>> = spec["rows"].as_array().into_iter().flatten().map(strings).collect();
        let (head, foot) = (spec["head"].as_str().unwrap_or_default(), spec["foot"].as_str().unwrap_or_default());
        let mut cases = 0;
        let mut wrong = Vec::new();
        for (format, sep) in spec["formats"].as_object().into_iter().flatten() {
            let sep = sep.as_str().unwrap_or_default();
            for blank in strings(&spec["blanks"]) {
                if blank.contains(sep) {
                    continue;
                }
                for place in spec["places"].as_array().into_iter().flatten() {
                    let [l, r] = [0, 1].map(|i| place[i].as_str().unwrap_or_default().replace("{B}", &blank));
                    let fill = |s: &str| s.replace("{F}", format).replace("{S}", sep).replace("{L}", &l).replace("{R}", &r);
                    let mut text = fill(head);
                    let mut want = Vec::new();
                    for row in &rows {
                        for (j, field) in row.iter().map(|f| fill(f)).enumerate() {
                            if j > 0 {
                                text.push_str(sep);
                            }
                            want.push((text.len() as u64, (text.len() + field.len()) as u64));
                            text.push_str(&field);
                        }
                        text.push('\n');
                    }
                    text.push_str(&fill(foot));
                    let options = crate::options_builder(None).build().map_err(|e| e.to_string())?;
                    let parsed = crate::parse_text(&text, None, &options).map_err(|e| e.to_string())?;
                    let json = crate::document_json(&parsed, &text)?;
                    let mut got = Vec::new();
                    collect(&json, &mut got);
                    got.sort_unstable();
                    cases += 1;
                    if got != want {
                        wrong.push(format!("{text:?}: got {got:?}, want {want:?}"));
                    }
                }
            }
        }
        if cases != 33 {
            return Err(format!("fixture control: {cases} tables"));
        }
        if wrong.is_empty() { Ok(()) } else { Err(format!("{} of {cases} tables:\n{}", wrong.len(), wrong.join("\n"))) }
    }

    fn collect(value: &serde_json::Value, out: &mut Vec<(u64, u64)>) {
        match value {
            serde_json::Value::Object(map) => {
                if let Some(field) = map.get("lineField").and_then(|l| l.get("field")) {
                    out.push((field["from"].as_u64().unwrap_or(u64::MAX), field["to"].as_u64().unwrap_or(u64::MAX)));
                }
                map.values().for_each(|v| collect(v, out));
            }
            serde_json::Value::Array(items) => items.iter().for_each(|v| collect(v, out)),
            _ => {}
        }
    }
}
