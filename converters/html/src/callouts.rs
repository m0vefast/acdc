use acdc_converters_core::TraversalContext;
use acdc_parser::{
    InlineNode,
    ast::{AttributeValueRef, AttributesRef, InlineKind, InlineRef},
};

pub(crate) fn font_icons(attributes: &TraversalContext<'_>) -> bool {
    attributes.get("icons").and_then(|value| value.text()) == Some("font")
}

/// Icons of any kind are on: a callout's comment guard is dropped (Asciidoctor
/// `convert_inline_callout` draws the guard back only when `icons` is unset).
pub(crate) fn icons(attributes: &TraversalContext<'_>) -> bool {
    attributes.get("icons").is_some()
}

pub(crate) fn marker_html(number: usize, font_icons: bool) -> String {
    if font_icons {
        format!("<i class=\"conum\" data-value=\"{number}\"></i><b>({number})</b>")
    } else {
        format!("<b class=\"conum\">({number})</b>")
    }
}

/// The comment guard each text beside a callout loses: bytes cut from its start and from its end,
/// `(0, 0)` for one that keeps all; `None` when no guard is dropped (icons off). Only parsed
/// callouts permit removal of a neighboring guard.
#[must_use]
pub fn guard_cuts(
    inlines: &[InlineRef<'_>],
    attributes: Option<AttributesRef<'_>>,
    icons: bool,
) -> Option<Vec<(usize, usize)>> {
    if !icons {
        return None;
    }
    let prefix = match attributes.and_then(|attributes| attributes.get("line-comment")) {
        Some(AttributeValueRef::Text(value)) => Some(value),
        _ => None,
    };
    let cuts = inlines
        .iter()
        .enumerate()
        .map(|(index, &node)| {
            let Some(original) = text(Some(node)) else {
                return (0, 0);
            };
            let mut content = original;
            if index
                .checked_sub(1)
                .is_some_and(|previous| is_xml_callout(inlines, previous))
            {
                content = content.strip_prefix("-->").unwrap_or(content);
            }
            let start = original.len() - content.len();
            if inlines
                .get(index + 1)
                .is_some_and(|node| matches!(node.kind(), InlineKind::Callout(_)))
            {
                if is_xml_callout(inlines, index + 1) {
                    content = content.strip_suffix("<!--").unwrap_or(content);
                }
                content = strip_line_guard(content, prefix);
            }
            (start, original.len() - start - content.len())
        })
        .collect::<Vec<_>>();
    cuts.iter().any(|&cut| cut != (0, 0)).then_some(cuts)
}

/// The inlines with their comment guards cut (`guard_cuts`): a replacement per text that loses one.
pub(crate) fn strip_guards<'input>(
    inlines: &[InlineRef<'input>],
    attributes: Option<AttributesRef<'_>>,
    icons: bool,
) -> Option<Vec<Option<InlineNode<'input>>>> {
    let cuts = guard_cuts(inlines, attributes, icons)?;
    Some(
        inlines
            .iter()
            .zip(cuts)
            .map(|(&node, (start, end))| {
                let original = text(Some(node))?;
                ((start, end) != (0, 0))
                    .then(|| crate::source::replace_text(node, &original[start..original.len() - end]))
                    .flatten()
            })
            .collect(),
    )
}

fn text(node: Option<InlineRef<'_>>) -> Option<&str> {
    if let InlineKind::Verbatim(node) = node?.kind() {
        Some(node.text())
    } else if let InlineKind::Plain(node) = node?.kind() {
        Some(node.text())
    } else {
        None
    }
}

fn is_xml_callout(inlines: &[InlineRef<'_>], index: usize) -> bool {
    matches!(
        inlines.get(index).map(|node| node.kind()),
        Some(InlineKind::Callout(_))
    ) && index
        .checked_sub(1)
        .and_then(|previous| text(inlines.get(previous).copied()))
        .is_some_and(|text| text.ends_with("<!--"))
        && text(inlines.get(index + 1).copied()).is_some_and(|text| text.starts_with("-->"))
}

fn strip_line_guard<'text>(text: &'text str, prefix: Option<&str>) -> &'text str {
    // Try one optional ASCII space; the prefix itself may also end in spaces.
    let candidate = text.strip_suffix(' ').unwrap_or(text);
    if let Some(prefix) = prefix {
        if prefix.is_empty() {
            text
        } else {
            candidate
                .strip_suffix(prefix)
                .or_else(|| text.strip_suffix(prefix))
                .unwrap_or(text)
        }
    } else {
        ["//", "#", "--", ";;"]
            .into_iter()
            .find_map(|prefix| candidate.strip_suffix(prefix))
            .unwrap_or(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use acdc_parser::{
        AttributeValue, CalloutMarker, Location, Paragraph, Verbatim, ast::ParagraphRef,
    };

    #[test]
    fn callout_guards_preserve_nontext_empty_quoted_and_disabled_controls()
    -> Result<(), Box<dyn std::error::Error>> {
        let inlines = [
            InlineNode::VerbatimText(Verbatim::new("value # ", Location::default())),
            InlineNode::CalloutMarker(CalloutMarker::explicit(1, Location::default())),
        ];
        for (prefix, expected) in [
            (None, "value "),
            (Some(AttributeValue::None), "value "),
            (Some(AttributeValue::Bool(false)), "value "),
            (Some(AttributeValue::from("#")), "value "),
            (Some(AttributeValue::from("'#'")), "value # "),
            (
                Some(AttributeValue::from(String::from("\"#\""))),
                "value # ",
            ),
            (Some(AttributeValue::from("")), "value # "),
            (Some(AttributeValue::from("?")), "value # "),
        ] {
            let mut paragraph = Paragraph::new(Vec::new(), Location::default());
            let mut metadata = paragraph.take_metadata();
            if let Some(prefix) = prefix {
                metadata.attributes.set("line-comment".into(), prefix);
            }
            paragraph.set_metadata(metadata)?;
            let attributes = Some(ParagraphRef::from(&paragraph).attributes());
            let refs = inlines.iter().map(InlineRef::from).collect::<Vec<_>>();
            let edits = strip_guards(&refs, attributes, true);
            let output = edits
                .as_ref()
                .map(|nodes| crate::source::replaced_inlines(&refs, nodes).collect::<Vec<_>>());
            let output = output.as_deref().unwrap_or(&refs);
            assert_eq!(text(output.first().copied()), Some(expected));
            assert_eq!(edits.is_none(), expected == "value # ");
            assert!(strip_guards(&refs, attributes, false).is_none());
            for (original, rendered) in inlines.iter().zip(output.iter()) {
                assert_eq!(original.location(), &Location::from(rendered.location()));
            }
        }
        Ok(())
    }
}
