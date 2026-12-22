//! The `indent` attribute of a verbatim block.

use acdc_parser::ast::{AttributeValueRef, AttributesRef};

use crate::{Diagnostics, TraversalContext};

const MAX_INDENT: u16 = 1024;

/// The column a verbatim block's text starts at, or `None` to keep the text as it is.
#[must_use]
pub fn resolve(
    element_attributes: Option<AttributesRef<'_>>,
    attributes: &TraversalContext<'_>,
    diagnostics: &mut Diagnostics<'_>,
) -> Option<u16> {
    let local = match element_attributes.and_then(|attributes| attributes.get("indent")) {
        Some(AttributeValueRef::Text(value)) => Some(value),
        _ => None,
    };
    let value = local.or_else(|| {
        matches!(
            element_attributes.and_then(|attributes| attributes.get("style")),
            Some(AttributeValueRef::Text("source"))
        )
        .then(|| {
            attributes
                .get("source-indent")
                .and_then(|value| value.text())
        })
        .flatten()
    })?;
    match value.trim().parse::<i128>() {
        Ok(value) if value < 0 => None,
        Ok(value) if value <= i128::from(MAX_INDENT) => u16::try_from(value).ok(),
        _ => {
            diagnostics.warn_with_advice(
                format!("unsupported source indentation {value:?}; keeping the original indentation"),
                "Use an integer from 0 to 1024, or a negative value to keep the original indentation.",
            );
            None
        }
    }
}
