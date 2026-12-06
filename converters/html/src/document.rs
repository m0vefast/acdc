use std::io::Write;

use acdc_converters_core::InlineTextTransform;
use acdc_parser::ast::{AuthorRef, BlockKind, DocumentAttributesRef, DocumentRef};

use crate::{
    Error, HtmlVisitor,
    inlines::{escape_attribute, escape_pcdata, escape_role},
};

impl<W: Write> HtmlVisitor<'_, '_, W> {
    pub(crate) fn render_document_metadata(&mut self) -> Result<(), Error> {
        let attributes = DocumentAttributesRef::from(self.converter.document_attributes());
        for name in ["description", "keywords"] {
            if let Some(value) = head_meta(attributes, name) {
                writeln!(self.writer, "<meta name=\"{name}\" content=\"{}\">", escape_attribute(&value))?;
            }
        }
        Ok(())
    }

    /// Render the author and title metadata in the HTML head; the title is `doctitle`, else
    /// `untitled-label` (Asciidoctor html5 `<title>`: `doctitle sanitize: true, use_fallback: true`).
    pub(crate) fn render_header_metadata(&mut self, document: DocumentRef<'_>) -> Result<(), Error> {
        let w = &mut self.writer;
        if let Some(header) = document.header() {
            for author in header.authors() {
                render_author(author, w)?;
            }
        }
        let title = doctitle(document).unwrap_or_else(|| {
            let mut label = String::new();
            if document.attributes().get("untitled-label").is_some_and(|attribute| attribute.write_text(&mut label).is_ok()) {
                label
            } else {
                "Untitled".to_string()
            }
        });
        writeln!(w, "<title>{}</title>", escape_pcdata(&title))?;
        Ok(())
    }
}

/// A head metadata attribute's value (`description`, `keywords`) as the page head writes it: the
/// header's value, an empty one included; `None` when it is not set.
#[must_use]
pub fn head_meta(attributes: DocumentAttributesRef<'_>, name: &str) -> Option<String> {
    let mut value = String::new();
    attributes
        .get(name)
        .is_some_and(|attribute| attribute.write_text(&mut value).is_ok())
        .then_some(value)
}

/// Asciidoctor's `doctitle` (document.rb `doctitle`, `first_section`): the `title` attribute,
/// else the header's title, else the first top-level section's title; `None` for none.
#[must_use]
pub fn doctitle(document: DocumentRef<'_>) -> Option<String> {
    let mut value = String::new();
    if document.attributes().get("title").is_some_and(|attribute| attribute.write_text(&mut value).is_ok()) {
        return Some(value);
    }
    let text = InlineTextTransform::default().rendered().decode_char_refs(true);
    if let Some(header) = document.header() {
        let title = header.title().map_or_else(String::new, |title| text.content_to_string(title));
        return Some(match header.subtitle() {
            Some(subtitle) => format!("{title}: {}", text.content_to_string(subtitle)),
            None => title,
        });
    }
    document.blocks().find_map(|block| match block.kind() {
        BlockKind::Section(section) => Some(section.title().map_or_else(String::new, |title| text.content_to_string(title))),
        _ => None,
    })
}

fn render_author<W: Write + ?Sized>(author: AuthorRef<'_>, w: &mut W) -> Result<(), Error> {
    writeln!(
        w,
        "<meta name=\"author\" content=\"{}\">",
        escape_role(&acdc_converters_core::author_name(author))
    )?;
    Ok(())
}
