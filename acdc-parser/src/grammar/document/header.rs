//! Document header boundary and source span.

use crate::{BlockMetadata, Error, Header, Location, grammar::ParserState};

use super::metadata::{AttributeOrAnchorLine, push_metadata_anchor};

/// The result of parsing the lines at the start of a document.
///
/// `header` is present only when the document has a title. A document
/// without a title can still start with attribute entries and comments;
/// `untitled_location` records their span.
#[derive(Debug)]
pub(in crate::grammar::document) struct ParsedHeader<'input> {
    pub(in crate::grammar::document) header: Option<Header<'input>>,
    pub(in crate::grammar::document) untitled_location: Option<Location>,
}

/// The inclusive span of the header lines from `start` up to the exclusive
/// `end` offset, which ends the last header line.
pub(super) fn header_span(state: &ParserState<'_>, start: usize, end: usize) -> Location {
    let mut location = state.create_location(start, end);
    location.absolute_end =
        crate::grammar::utf8_utils::safe_decrement_offset(state.input, location.absolute_end);
    location.end.column = location.end.column.saturating_sub(1);
    location
}

/// Merge the anchors and attribute lists above the document title.
/// The last ID and style win; roles, options and named attributes accumulate.
pub(super) fn merge_header_metadata<'input>(
    state: &ParserState<'input>,
    lines: impl IntoIterator<Item = AttributeOrAnchorLine<'input>>,
) -> Result<BlockMetadata<'input>, Error> {
    let mut metadata = BlockMetadata::default();
    for line in lines {
        match line {
            AttributeOrAnchorLine::Anchor(anchor) => {
                push_metadata_anchor(state, &mut metadata, anchor)?;
            }
            AttributeOrAnchorLine::Attributes(attributes) => {
                let attr_metadata = attributes.metadata;
                if attr_metadata.id.is_some() {
                    metadata.id = attr_metadata.id;
                }
                if attr_metadata.style.is_some() {
                    metadata.style = attr_metadata.style;
                }
                metadata.roles.append(attr_metadata.roles);
                metadata.options.append(attr_metadata.options);
                for (name, value) in attr_metadata.attributes.iter() {
                    metadata.attributes.set(name.clone(), value.clone());
                }
                metadata.positional_attributes = attr_metadata.positional_attributes;
                if attr_metadata.reftext_source.is_some() {
                    metadata.reftext_source = attr_metadata.reftext_source;
                }
            }
        }
    }
    Ok(metadata)
}

/// The revision line's fields as asciidoctor reads any line under the author line:
/// `RevisionInfoLineRx` (`^(?:[^\d{]*(.*?),)? *(?!:)(.*?)(?: *(?!^),?: *(.*))?$`, rx.rb:42) and
/// parser.rb:1840-1849 — the number before the first comma, else a leading `v` on the date;
/// the date; the remark after a colon. `None` where the line starts with a colon (thrown back).
pub(super) fn revision_line_fields(line: &str) -> Option<(Option<&str>, Option<&str>, Option<&str>)> {
    let lead = line.find(|c: char| c.is_ascii_digit() || c == '{').unwrap_or(line.len());
    for k in (0..=lead).rev().filter(|k| line.is_char_boundary(*k)) {
        for (c, _) in line[k..].match_indices(',') {
            if let Some((date, remark)) = rest_fields(&line[k + c + 1..], k + c + 1) {
                return Some((Some(line[k..k + c].trim_end()), non_empty(date.trim()), remark.map(str::trim_end)));
            }
        }
    }
    let (date, remark) = rest_fields(line, 0)?;
    let date = date.trim();
    let (number, date) = match date.strip_prefix('v') {
        Some(number) => (Some(number), None),
        None => (None, non_empty(date)),
    };
    Some((number, date, remark.map(str::trim_end)))
}

/// ` *(?!:)(.*?)(?: *(?!^),?: *(.*))?$` on `rest`, which starts at `at` in the line.
fn rest_fields(rest: &str, at: usize) -> Option<(&str, Option<&str>)> {
    let body = rest.trim_start_matches(' ');
    if body.starts_with(':') {
        return None;
    }
    let body_at = at + rest.len() - body.len();
    for (i, _) in body.char_indices().chain(std::iter::once((body.len(), ' '))) {
        let tail = &body[i..];
        if body_at + i > 0 {
            let t = tail.trim_start_matches(' ');
            let t = t.strip_prefix(',').unwrap_or(t);
            if let Some(remark) = t.strip_prefix(':') {
                return Some((&body[..i], Some(remark.trim_start_matches(' '))));
            }
        }
        if tail.is_empty() {
            return Some((body, None));
        }
    }
    None
}

fn non_empty(s: &str) -> Option<&str> {
    (!s.is_empty()).then_some(s)
}
