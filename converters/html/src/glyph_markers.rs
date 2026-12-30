//! Markers of Glyph's export (`RenderOptions::glyph_export`).

use std::io::Write;

use acdc_parser::ast::{BlockKind, InlineKind, LocationRef};

/// A stable name per block kind, written in block markers.
#[must_use]
pub fn glyph_block_kind(kind: &BlockKind<'_>) -> &'static str {
    match kind {
        BlockKind::TableOfContents(_) => "TableOfContents",
        BlockKind::Admonition(_) => "Admonition",
        BlockKind::DiscreteHeading(_) => "DiscreteHeading",
        BlockKind::DocumentAttribute(_) => "DocumentAttribute",
        BlockKind::ThematicBreak(_) => "ThematicBreak",
        BlockKind::PageBreak(_) => "PageBreak",
        BlockKind::UnorderedList(_) => "UnorderedList",
        BlockKind::OrderedList(_) => "OrderedList",
        BlockKind::CalloutList(_) => "CalloutList",
        BlockKind::DescriptionList(_) => "DescriptionList",
        BlockKind::Section(_) => "Section",
        BlockKind::Paragraph(_) => "Paragraph",
        BlockKind::Image(_) => "Image",
        BlockKind::Audio(_) => "Audio",
        BlockKind::Video(_) => "Video",
        BlockKind::Comment(_) => "Comment",
        BlockKind::DelimitedComment(_) => "DelimitedComment",
        BlockKind::Example(_) => "Example",
        BlockKind::Listing(_) => "Listing",
        BlockKind::Literal(_) => "Literal",
        BlockKind::Open(_) => "Open",
        BlockKind::Sidebar(_) => "Sidebar",
        BlockKind::Table(_) => "Table",
        BlockKind::Passthrough(_) => "Passthrough",
        BlockKind::Quote(_) => "Quote",
        BlockKind::Verse(_) => "Verse",
        BlockKind::Stem(_) => "Stem",
        _ => "Other",
    }
}

/// A stable name per inline kind, written in inline markers.
#[must_use]
pub fn glyph_inline_kind(kind: &InlineKind<'_>) -> &'static str {
    match kind {
        InlineKind::Plain(_) => "Plain",
        InlineKind::Symbol(_) => "Symbol",
        InlineKind::CharacterReference(_) => "CharacterReference",
        InlineKind::Raw(_) => "Raw",
        InlineKind::Verbatim(_) => "Verbatim",
        InlineKind::Bold(_) => "Bold",
        InlineKind::Italic(_) => "Italic",
        InlineKind::Monospace(_) => "Monospace",
        InlineKind::Highlight(_) => "Highlight",
        InlineKind::Subscript(_) => "Subscript",
        InlineKind::Superscript(_) => "Superscript",
        InlineKind::DoubleQuotedSpan(_) => "DoubleQuotedSpan",
        InlineKind::SingleQuotedSpan(_) => "SingleQuotedSpan",
        InlineKind::StandaloneCurvedApostrophe(_) => "StandaloneCurvedApostrophe",
        InlineKind::LineBreak(_) => "LineBreak",
        InlineKind::Anchor(_) => "Anchor",
        InlineKind::Callout(_) => "Callout",
        InlineKind::Footnote(_) => "Footnote",
        InlineKind::Icon(_) => "Icon",
        InlineKind::Image(_) => "Image",
        InlineKind::KeyboardShortcut(_) => "KeyboardShortcut",
        InlineKind::Button(_) => "Button",
        InlineKind::MenuPath(_) => "MenuPath",
        InlineKind::UrlMacro(_) => "UrlMacro",
        InlineKind::Link(_) => "Link",
        InlineKind::Mailto(_) => "Mailto",
        InlineKind::Autolink(_) => "Autolink",
        InlineKind::CrossReference(_) => "CrossReference",
        InlineKind::Passthrough(_) => "Passthrough",
        InlineKind::Stem(_) => "Stem",
        InlineKind::IndexTerm(_) => "IndexTerm",
        _ => "Other",
    }
}

/// ` @a>b` for content that came through includes: each target as written,
/// outermost first, with `%`, space, `-` and `>` percent-encoded so no target
/// can end the comment or split the chain.
fn write_chain(writer: &mut (impl Write + ?Sized), location: LocationRef<'_>) -> std::io::Result<()> {
    let Some(targets) = location.start().include_chain() else {
        return Ok(());
    };
    write!(writer, " @")?;
    for (index, target) in targets.enumerate() {
        if index > 0 {
            write!(writer, ">")?;
        }
        for c in target.chars() {
            match c {
                '%' => write!(writer, "%25")?,
                ' ' => write!(writer, "%20")?,
                '-' => write!(writer, "%2D")?,
                '>' => write!(writer, "%3E")?,
                _ => write!(writer, "{c}")?,
            }
        }
    }
    Ok(())
}

/// `s e @chain`: from the start of `first` to the end of `last`, each counted in the file its
/// `chain` names. An end in another file than the start, as of a paragraph whose last line an
/// include brought in, is no place there: the start stands for it. So it does for an end written
/// in no file.
fn write_place(writer: &mut (impl Write + ?Sized), first: LocationRef<'_>, last: LocationRef<'_>) -> std::io::Result<()> {
    let (start, end) = (first.start().include_chain(), last.end().include_chain());
    let one_file = match (start, end) {
        (None, None) => last.end().line() > 0,
        (Some(start), Some(end)) => start.eq(end),
        _ => false,
    };
    let end = if one_file { last.absolute_end() } else { first.absolute_start() };
    write!(writer, "{} {end}", first.absolute_start())?;
    write_chain(writer, first)
}

/// `<!--B Kind/page s e @chain-->`: `page`, the block table's kind of the block (`page_rows`
/// `kind_of`), for a block; none for a table cell, which has no row of its own.
pub(crate) fn open_block(writer: &mut (impl Write + ?Sized), kind: &str, page: Option<&BlockKind<'_>>, location: LocationRef<'_>) -> std::io::Result<()> {
    let page = page.map(|block| format!("/{}", acdc_converters_core::page_rows::kind_of(block))).unwrap_or_default();
    write!(writer, "<!--B {kind}{page} ")?;
    write_place(writer, location, location)?;
    write!(writer, "-->")
}

pub(crate) fn close_block(writer: &mut (impl Write + ?Sized)) -> std::io::Result<()> {
    write!(writer, "<!--/B-->")
}

pub(crate) fn open_item(writer: &mut (impl Write + ?Sized), location: LocationRef<'_>) -> std::io::Result<()> {
    write!(writer, "<!--L ")?;
    write_place(writer, location, location)?;
    write!(writer, "-->")
}

pub(crate) fn close_item(writer: &mut (impl Write + ?Sized)) -> std::io::Result<()> {
    write!(writer, "<!--/L-->")
}

/// Which of a node's texts a run draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunField {
    /// A paragraph's, a verbatim block's or a footnote's text.
    Inlines,
    /// A list item's text.
    Principal,
    /// The text of a description list item's definition.
    Definition,
    Title,
    Subtitle,
    Caption,
    Attribution,
    CiteTitle,
    /// A description list item's term, counted from 0.
    Term(usize),
}

impl RunField {
    /// One of each.
    pub const ALL: [Self; 9] =
        [Self::Inlines, Self::Principal, Self::Definition, Self::Title, Self::Subtitle, Self::Caption, Self::Attribution, Self::CiteTitle, Self::Term(0)];

    /// Its name in a marker.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Inlines => "inlines",
            Self::Principal => "principal",
            Self::Definition => "definition",
            Self::Title => "title",
            Self::Subtitle => "subtitle",
            Self::Caption => "caption",
            Self::Attribution => "attribution",
            Self::CiteTitle => "citetitle",
            Self::Term(_) => "term",
        }
    }
}

/// `<!--T s e @chain field-->`: `field` ([`RunField`], a term's as `term/0`) is the one answer to
/// which text of its node the run draws.
pub(crate) fn open_run(writer: &mut (impl Write + ?Sized), first: LocationRef<'_>, last: LocationRef<'_>, field: RunField) -> std::io::Result<()> {
    write!(writer, "<!--T ")?;
    write_place(writer, first, last)?;
    write!(writer, " {}", field.name())?;
    if let RunField::Term(number) = field {
        write!(writer, "/{number}")?;
    }
    write!(writer, "-->")
}

pub(crate) fn close_run(writer: &mut (impl Write + ?Sized)) -> std::io::Result<()> {
    write!(writer, "<!--/T-->")
}

/// `<!--F number s e @chain-->`: one entry of the footnotes list, its body's text inside.
pub(crate) fn open_footnote(writer: &mut (impl Write + ?Sized), number: u32, location: LocationRef<'_>) -> std::io::Result<()> {
    write!(writer, "<!--F {number} ")?;
    write_place(writer, location, location)?;
    write!(writer, "-->")
}

pub(crate) fn close_footnote(writer: &mut (impl Write + ?Sized)) -> std::io::Result<()> {
    write!(writer, "<!--/F-->")
}

pub(crate) fn open_inline(writer: &mut (impl Write + ?Sized), kind: &str, location: LocationRef<'_>) -> std::io::Result<()> {
    write!(writer, "<!--I {kind} ")?;
    write_place(writer, location, location)?;
    write!(writer, "-->")
}

pub(crate) fn close_inline(writer: &mut (impl Write + ?Sized)) -> std::io::Result<()> {
    write!(writer, "<!--/I-->")
}
