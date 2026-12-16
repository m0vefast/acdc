use std::borrow::Cow;

use crate::{
    Author, CompatibilityMode, DocumentAttributeAssignment, DocumentAttributeValue,
    DocumentAttributes, FootnoteDefinition, model::substitution::substitute_attributes,
};

use super::{
    AttributesRef, ContentRef, DocumentAttributeRef, DocumentRef, ElementIdRef, LocationRef,
    TokensRef,
};

node_ref!(HeaderRef<'doc>, crate::Header<'doc>, "A document header.");

node_ref!(
    FootnoteDefinitionRef<'doc>,
    FootnoteDefinition<'doc>,
    "A registered footnote definition from a document or cell catalog."
);

/// An author's retained name parts and optional email address.
#[derive(Clone, Copy, Debug)]
pub struct AuthorRef<'doc> {
    author: &'doc Author<'doc>,
}

/// Document attribute values and explicit assignments at one snapshot.
///
/// Effective values include referenceable defaults. Explicit assignments retain
/// unsets, even when the registry supplies a fallback value. Names use document
/// attribute policy; element aliases such as `roles` and `options` do not apply.
#[derive(Clone, Copy, Debug)]
pub struct DocumentAttributesRef<'doc> {
    pub(in crate::ast) attributes: &'doc DocumentAttributes<'doc>,
}

impl<'doc> DocumentRef<'doc> {
    /// Where each attribute or counter reference the parse substituted stands, in document
    /// order: an inline at exactly one of these is what that reference drew.
    pub fn attribute_references(self) -> impl Iterator<Item = LocationRef<'doc>> + Send + Sync + 'doc {
        self.node.attribute_references.iter().map(LocationRef::new)
    }

    /// The counter references among [`Self::attribute_references`]: each takes the counter's
    /// next value, so a reference added or removed renumbers every later one.
    pub fn counter_references(self) -> impl Iterator<Item = LocationRef<'doc>> + Send + Sync + 'doc {
        self.node.counter_references.iter().map(LocationRef::new)
    }

    /// Each attribute the header defines, with or without a title, and the line that defines it,
    /// in source order: an attribute entry (an unset too), the author line, the revision line, or
    /// for what an author line would set, the `author` / `email` entry it is derived from. A later
    /// definition of a name supersedes an earlier one.
    pub fn header_attribute_definitions(
        self,
    ) -> impl Iterator<Item = (&'doc str, LocationRef<'doc>)> + Send + Sync + 'doc {
        self.node.header_definitions.iter().map(|(name, at, _)| (*name, LocationRef::new(at)))
    }

    /// [`Self::header_attribute_definitions`], each with where its value is written: `None` for
    /// an unset, an entry with no value, a value wrapped over lines, or a definition no entry
    /// writes (the author line, the revision line).
    pub fn header_attribute_values(
        self,
    ) -> impl Iterator<Item = (&'doc str, LocationRef<'doc>, Option<LocationRef<'doc>>)> + Send + Sync + 'doc {
        self.node.header_definitions.iter().map(|(name, at, value)| (*name, LocationRef::new(at), value.as_ref().map(LocationRef::new)))
    }

    /// The header of a document with a title; `None` without one.
    ///
    /// Use [`Self::header_location`] for the header span with or without a title.
    #[must_use]
    pub fn header(self) -> Option<HeaderRef<'doc>> {
        self.node.header.as_ref().map(HeaderRef::from)
    }

    /// The source span of the document header, with or without a title.
    ///
    /// With a title, this is the header's own [`HeaderRef::location`]. Without
    /// one, it covers the attribute entries and comments that form the header.
    /// In Asciidoctor mode, those include the entries among the first block's
    /// anchors, attribute lists, and block titles, so the span can also cover
    /// that metadata, which still belongs to the first block.
    /// `None` means the document has no header. Comment lines above the header
    /// are not part of it. Like other locations, the span uses original source
    /// coordinates, so it also covers preprocessor directive lines between its
    /// first and last lines.
    ///
    /// ```
    /// use acdc_parser::{Options, parse};
    ///
    /// let parsed = parse(":toc:\n:icons: font\n\nBody text.", &Options::default())?;
    /// let document = parsed.document();
    /// assert!(document.header().is_none());
    /// let span = document.header_location().expect("untitled header");
    /// assert_eq!((span.start().line(), span.end().line()), (1, 2));
    /// # Ok::<(), acdc_parser::Error>(())
    /// ```
    #[must_use]
    pub fn header_location(self) -> Option<LocationRef<'doc>> {
        self.node
            .header
            .as_ref()
            .map(|header| &header.location)
            .or(self.node.untitled_header_location.as_ref())
            .map(LocationRef::new)
    }

    /// The end-of-header attribute snapshot. Later assignments remain in `blocks()`.
    #[must_use]
    pub fn attributes(self) -> DocumentAttributesRef<'doc> {
        DocumentAttributesRef::from(&self.node.attributes)
    }

    /// Definitions owned by the outer document, in numbering order.
    /// Cell definitions are read through [`super::super::TableCellRef::footnotes`].
    /// Reads preserve the catalog without refreshing it.
    pub fn footnotes(
        self,
    ) -> impl Iterator<Item = FootnoteDefinitionRef<'doc>> + Send + Sync + 'doc {
        self.node.footnotes.iter().map(FootnoteDefinitionRef::new)
    }
}

impl<'doc> HeaderRef<'doc> {
    /// The written title's lines, a two-line title's underline included; none when the
    /// title came from a `doctitle` entry.
    #[must_use]
    pub fn heading_location(self) -> Option<LocationRef<'doc>> {
        self.node.heading_location.as_ref().map(LocationRef::new)
    }

    /// The title, including an explicitly empty title.
    #[must_use]
    pub fn title(self) -> Option<ContentRef<'doc>> {
        self.node.title.content()
    }

    /// The subtitle, including a present empty subtitle.
    #[must_use]
    pub fn subtitle(self) -> Option<ContentRef<'doc>> {
        self.node
            .subtitle
            .as_ref()
            .map(|title| ContentRef::new(title.as_inlines()))
    }

    /// Authors in header order, after parser normalization and overrides.
    pub fn authors(self) -> impl Iterator<Item = AuthorRef<'doc>> + Send + Sync + 'doc {
        self.node.authors.iter().map(AuthorRef::from)
    }

    /// Where the revision line writes `revnumber`, when it set it from the bytes written.
    #[must_use]
    pub fn revnumber_location(self) -> Option<LocationRef<'doc>> {
        self.node.revision.as_ref()?.number.as_ref().map(LocationRef::new)
    }

    /// Where the revision line writes `revdate`, when it set it from the bytes written.
    #[must_use]
    pub fn revdate_location(self) -> Option<LocationRef<'doc>> {
        self.node.revision.as_ref()?.date.as_ref().map(LocationRef::new)
    }

    /// Where the revision line writes `revremark`, when it set it from the bytes written.
    #[must_use]
    pub fn revremark_location(self) -> Option<LocationRef<'doc>> {
        self.node.revision.as_ref()?.remark.as_ref().map(LocationRef::new)
    }

    /// Element attributes on the document title, separate from document attributes.
    #[must_use]
    pub fn attributes(self) -> AttributesRef<'doc> {
        AttributesRef::header(self.node)
    }

    /// The primary ID, if present.
    #[must_use]
    pub fn id(self) -> Option<ElementIdRef<'doc>> {
        self.attributes().id()
    }

    /// The retained title style.
    #[must_use]
    pub fn style(self) -> Option<&'doc str> {
        self.attributes().style()
    }

    /// Role tokens in their retained order.
    #[must_use]
    pub fn roles(self) -> TokensRef<'doc> {
        self.attributes().roles()
    }

    /// Option tokens in their retained order.
    #[must_use]
    pub fn options(self) -> TokensRef<'doc> {
        self.attributes().options()
    }
}

impl<'doc> From<&'doc crate::Header<'doc>> for HeaderRef<'doc> {
    fn from(header: &'doc crate::Header<'doc>) -> Self {
        Self::new(header)
    }
}

/// Copy one header without copying the rest of its document or reparsing content.
/// Source text can still borrow from the original owner.
impl<'doc> From<HeaderRef<'doc>> for crate::Header<'doc> {
    fn from(header: HeaderRef<'doc>) -> Self {
        header.node.clone()
    }
}

impl<'doc> AuthorRef<'doc> {
    /// The first name.
    #[must_use]
    pub fn first_name(self) -> &'doc str {
        self.author.first_name
    }

    /// The middle name, when present.
    #[must_use]
    pub fn middle_name(self) -> Option<&'doc str> {
        self.author.middle_name
    }

    /// The last name; empty for a single-name author.
    #[must_use]
    pub fn last_name(self) -> &'doc str {
        self.author.last_name
    }

    /// The stored initials, without recomputing them from the names.
    #[must_use]
    pub fn initials(self) -> &'doc str {
        self.author.initials
    }

    /// The email address, when present.
    #[must_use]
    pub fn email(self) -> Option<&'doc str> {
        self.author.email
    }
}

impl<'doc> From<&'doc Author<'doc>> for AuthorRef<'doc> {
    fn from(author: &'doc Author<'doc>) -> Self {
        Self { author }
    }
}

/// Copy prepared author values without normalization or allocation.
impl<'doc> From<AuthorRef<'doc>> for Author<'doc> {
    fn from(author: AuthorRef<'doc>) -> Self {
        author.author.clone()
    }
}

impl<'doc> DocumentAttributesRef<'doc> {
    /// The compatibility mode that parsed the document, which decides how
    /// attribute names are read. Attributes built outside a parse report the
    /// default mode.
    #[must_use]
    pub fn compatibility_mode(self) -> CompatibilityMode {
        self.attributes.reference_mode()
    }

    /// Expand known attribute references in `text` once, leaving unresolved
    /// references unchanged.
    ///
    /// Names are read as the document's compatibility mode does; see
    /// [`CompatibilityMode::is_attribute_reference_name`]. `lookup` supplies
    /// the values, such as those in effect at a position in the body. A
    /// backslash before a valid reference is removed and protects that
    /// reference from lookup. Only valid, unescaped references call `lookup`,
    /// and inserted values are not scanned again. Other text and line endings
    /// are preserved. This is one text-only pass: it applies no other
    /// substitutions and no shell quoting.
    ///
    /// The result borrows the input when no reference is replaced or escape
    /// removed.
    ///
    /// ```
    /// use acdc_parser::{Options, parse};
    ///
    /// let parsed = parse("Text.\n", &Options::with_attributes([("name", "value")])?)?;
    /// let attributes = parsed.document().attributes();
    /// let expanded =
    ///     attributes.substitute_attributes(r"{name} \{name} {missing}", |name| attributes.get(name));
    /// assert_eq!(expanded, "value {name} {missing}");
    /// # Ok::<(), Box<dyn std::error::Error>>(())
    /// ```
    #[must_use]
    pub fn substitute_attributes<'text, 'value>(
        self,
        text: &'text str,
        lookup: impl FnMut(&str) -> Option<&'value DocumentAttributeValue<'value>>,
    ) -> Cow<'text, str> {
        substitute_attributes(text, self.compatibility_mode(), lookup)
    }

    /// The effective value, including referenceable defaults.
    #[must_use]
    pub fn get(self, name: &str) -> Option<&'doc DocumentAttributeValue<'doc>> {
        self.attributes.get(name)
    }

    /// Whether an effective value exists.
    #[must_use]
    pub fn contains(self, name: &str) -> bool {
        self.attributes.contains_key(name)
    }

    /// Effective values, including defaults, in unspecified order.
    pub fn iter(
        self,
    ) -> impl Iterator<Item = (&'doc str, &'doc DocumentAttributeValue<'doc>)> + Send + Sync + 'doc
    {
        self.attributes.iter()
    }

    /// Whether there are no effective values.
    #[must_use]
    pub fn is_empty(self) -> bool {
        self.attributes.is_empty()
    }

    /// An explicit assignment, including an unset; `None` means no assignment.
    #[must_use]
    pub fn assignment(self, name: &str) -> Option<&'doc DocumentAttributeAssignment<'doc>> {
        self.attributes.assignment(name)
    }

    /// Explicit assignments, including unsets, in unspecified order.
    ///
    /// This snapshot does not retain header assignment order. Body assignments
    /// retain their order and source locations in the block tree.
    pub fn assignments(
        self,
    ) -> impl Iterator<Item = (&'doc str, &'doc DocumentAttributeAssignment<'doc>)> + Send + Sync + 'doc
    {
        self.attributes.assignments()
    }

    /// Whether an explicit assignment exists, including caller input and unsets.
    #[must_use]
    pub fn is_explicit(self, name: &str) -> bool {
        self.attributes.is_explicit(name)
    }
}

impl<'doc> From<&'doc DocumentAttributes<'doc>> for DocumentAttributesRef<'doc> {
    fn from(attributes: &'doc DocumentAttributes<'doc>) -> Self {
        Self { attributes }
    }
}

impl<'doc> DocumentAttributeRef<'doc> {
    /// The assignment's document attribute name.
    #[must_use]
    pub fn name(self) -> &'doc str {
        self.node.name.as_ref()
    }

    /// The accepted set or unset assignment at this point in the block tree.
    #[must_use]
    pub fn assignment(self) -> &'doc DocumentAttributeAssignment<'doc> {
        self.node.assignment()
    }

    /// Where the value is written; `None` for an unset, an entry with no value, or a value
    /// wrapped over lines.
    #[must_use]
    pub fn value_location(self) -> Option<LocationRef<'doc>> {
        self.node.value_location.as_ref().map(LocationRef::new)
    }
}

impl<'doc> From<&'doc crate::DocumentAttribute<'doc>> for DocumentAttributeRef<'doc> {
    fn from(attribute: &'doc crate::DocumentAttribute<'doc>) -> Self {
        Self::new(attribute)
    }
}

impl<'doc> FootnoteDefinitionRef<'doc> {
    /// The named footnote key; `None` for an anonymous note.
    #[must_use]
    pub fn id(self) -> Option<&'doc str> {
        self.node.id
    }

    /// The assigned number referenced by footnote occurrences.
    #[must_use]
    pub fn number(self) -> u32 {
        self.node.number
    }

    /// The registered body, with the defining occurrence's source locations.
    #[must_use]
    pub fn content(self) -> ContentRef<'doc> {
        ContentRef::new(&self.node.content)
    }
}

/// Copies values, defaults, unsets, and assignment provenance without revalidation.
/// Source text remains borrowed; use [`DocumentAttributes::into_static`] when needed.
impl<'doc> From<DocumentAttributesRef<'doc>> for DocumentAttributes<'doc> {
    fn from(attributes: DocumentAttributesRef<'doc>) -> Self {
        attributes.attributes.clone()
    }
}

impl<'doc> From<&'doc FootnoteDefinition<'doc>> for FootnoteDefinitionRef<'doc> {
    fn from(owner: &'doc FootnoteDefinition<'doc>) -> Self {
        Self::new(owner)
    }
}

impl<'doc> From<FootnoteDefinitionRef<'doc>> for FootnoteDefinition<'doc> {
    fn from(read: FootnoteDefinitionRef<'doc>) -> Self {
        read.node.clone()
    }
}
