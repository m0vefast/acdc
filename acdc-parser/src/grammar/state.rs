use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    num::NonZeroUsize,
    ops::Range,
    path::PathBuf,
    rc::{Rc, Weak},
    sync::Arc,
};

use bitflags::bitflags;
use bumpalo::Bump;

use crate::{
    CalloutMarker, CaptionKind, DocumentAttribute, DocumentAttributeAssignment, DocumentAttributeValue,
    DocumentAttributes, Error, Footnote,
    FootnoteDefinition, Location, Options, Passthrough, SourceLocation, TocEntry, Warning,
    WarningKind, XrefCaptionLabel, XrefSignifier,
    document_attribute::{
        AttributeDeclaration, RawAttributeValue, is_header_only, normalize_toc_attributes,
        normalized_entry_name, starts_like_entry_name,
    },
    grammar::{
        LineMap,
        counters::{CounterContext, CounterScope, Reading, draw_references},
    },
    model::{
        DocumentAttributeStatus, LeveloffsetRange, REFSIG_ATTRIBUTES, SourceRange,
        substitution::SubstitutionPlan,
    },
    warning::WarningCollection,
};

fn assigned_text(assignment: &DocumentAttributeAssignment<'_>) -> Option<String> {
    match assignment {
        DocumentAttributeAssignment::Set(value) => {
            let mut text = String::new();
            let _ = value.write_text(&mut text);
            Some(text)
        }
        DocumentAttributeAssignment::Unset => None,
    }
}

#[derive(Clone, Copy, Debug)]
struct XrefCaptionLabelSnapshot<'a> {
    example: XrefCaptionLabel<'a>,
    listing: XrefCaptionLabel<'a>,
    table: XrefCaptionLabel<'a>,
    signifiers: &'a [XrefSignifier<'a>; REFSIG_ATTRIBUTES.len()],
    document_reftext: Option<usize>,
}

#[derive(Debug, Default)]
struct XrefCaptionLabelSnapshots<'a> {
    entries: Vec<XrefCaptionLabelSnapshot<'a>>,
    // Attribute writes use `Rc::make_mut`, which invalidates this weak identity
    // without forcing an attribute-map clone when there is only one owner.
    last: Option<(Weak<DocumentAttributes<'a>>, NonZeroUsize)>,
}

/// In Asciidoctor mode, a document without a title reads the attribute entries
/// among the first block's anchors, attribute lists and block titles into its
/// header. The metadata still belongs to the first block, which applies these
/// entries in source order.
#[derive(Debug)]
pub(super) struct UntitledHeaderEntries<'a> {
    /// From the first entry's start to the last entry's end.
    pub(super) range: Range<usize>,
    /// Where the last entry starts. The header ends once it is applied.
    pub(super) last_start: usize,
    /// The header attributes, saved the first time the last entry is applied.
    pub(super) attributes: Option<Rc<DocumentAttributes<'a>>>,
}

/// A `doctitle` attribute entry: where it starts, and the span of the value it set
/// (None: it unset the attribute or set it empty, or its value is not text of the input).
#[derive(Debug, Clone)]
pub(super) struct DoctitleEntry {
    pub(super) start: usize,
    pub(super) value: Option<(usize, usize)>,
}

/// A table cell the preprocessor changed: where the grammar read it, and what it is in the
/// document as written.
#[derive(Debug)]
pub(crate) struct WrittenCell {
    /// The cell's location as parsed (`absolute_start`, `absolute_end`).
    pub(crate) at: (usize, usize),
    /// Its span in the document as written, inclusive.
    pub(crate) span: (usize, usize),
    /// Offsets, from the span's start, of the escape bytes its format drops.
    pub(crate) dropped: Vec<usize>,
}

#[derive(Debug)]
pub(crate) struct ParserState<'a> {
    pub(super) attribute_sources: Rc<RefCell<Vec<super::attributes::ResolvedContentAttribute<'a>>>>,
    // Natural lookup matches expanded markup, which cannot be recovered from display nodes.
    // These inputs stay in parser state until the reference catalog is complete.
    pub(super) reference_text_sources:
        Rc<RefCell<Vec<super::reference_text::ReferenceTextSource<'a>>>>,
    // Nested inline labels must retain the authored passthrough syntax.
    pub(super) reference_text_context: Option<Rc<super::reference_text::ReferenceTextContext<'a>>>,
    pub(crate) document_attributes: Rc<DocumentAttributes<'a>>,
    pub(super) header_reftext_source: Option<usize>,
    pub(super) body_reftext_source: Option<usize>,
    pub(super) untitled_header_entries: Option<UntitledHeaderEntries<'a>>,
    /// A titled document's header attributes, as the header left them.
    pub(super) header_attributes: Option<Rc<DocumentAttributes<'a>>>,
    /// Each attribute the header defined, the line that defined it and where its one-line
    /// value is written, in source order.
    pub(super) header_definitions: Vec<(&'a str, Location, Option<Location>)>,
    /// Every `doctitle` entry applied, in source order (DECISIONS 368).
    pub(super) doctitle_entries: Vec<DoctitleEntry>,
    /// The `doctitle` the title line set (parser.rb:157-160).
    pub(super) derived_doctitle: Option<String>,
    /// Attributes inherited by the current nested document. Asciidoctor-style
    /// table cells may read these values, but attribute entries in the cell
    /// cannot replace or unset them.
    pub(super) nested_parent_attributes: Option<Rc<DocumentAttributes<'a>>>,
    /// Tracks document hard-break changes that apply only to following blocks.
    pub(crate) hardbreaks: bool,
    /// Processed-text offsets where an empty attribute reference was removed.
    pub(super) empty_attribute_offsets: Vec<usize>,
    /// Attribute-produced spans used to preserve substitution order in nested parsing.
    pub(super) attribute_value_ranges: Vec<Range<usize>>,
    /// Original references for index labels and code boundaries checked before attributes.
    pub(super) late_attribute_sources: Vec<(Range<usize>, &'a str)>,
    /// Boundary left by the last completed inline node in this parse.
    pub(super) last_url_boundary: Option<InlineUrlBoundary>,
    pub(crate) line_map: Rc<LineMap>,
    /// Parse options, shared via `Rc` so the per-inline-parse
    /// `for_inline_parsing` sub-state is cheap to construct — the old
    /// `Options` deep-clone (including its ~80-entry `DocumentAttributes`
    /// default map) was a meaningful hot spot.
    pub(crate) options: Rc<Options<'a>>,
    /// The input being parsed. Borrowed from the caller's buffer so that
    /// model nodes can hold `Cow::Borrowed` references into it without
    /// allocating per-token strings.
    pub(crate) input: &'a str,
    /// Bump arena for transient strings that downstream inline parsing must
    /// borrow from with lifetime `'a`. Used for substitution buffers, escape
    /// unwrapping, and other grammar sites that historically built local
    /// `String`s and then tried to hand them to the inline parser. Strings
    /// are pushed via `arena.alloc_str(...)`, yielding `&'a str`.
    pub(crate) arena: &'a Bump,
    /// Shared via `Rc<RefCell>` so the sub-state built by `for_inline_parsing`
    /// doesn't have to deep-clone the tracker on entry and on writeback. The
    /// tracker is push-only and participates in no rollback semantics, so
    /// sharing a single cell across the top-level state and every nested
    /// inline sub-parse is equivalent to the old clone/writeback pattern for
    /// all success paths and for every failure path the caller already fails
    /// through. This matters because macro-heavy fixtures (footnotes +
    /// bold/italic/mono/xref content) trigger hundreds of recursive
    /// `process_inlines` calls, and the prior pattern produced O(N×M) work
    /// where N is footnote count and M is the number of nested parses.
    pub(super) footnote_tracker: Rc<RefCell<FootnoteTracker<'a>>>,
    /// The document's counters, shared by every nested document and inline sub-parse.
    pub(super) counters: Rc<RefCell<super::counters::Counters>>,
    /// Where this state's input sits in the preprocessed buffer.
    pub(super) origin: InputOrigin,
    xref_caption_label_snapshots: Rc<RefCell<XrefCaptionLabelSnapshots<'a>>>,
    /// TOC entries collected during parsing, in document order. A section pushes its
    /// [`TocEntry`] here as soon as its title is parsed; `numbered` is `false` for
    /// special styles (`[bibliography]`, `[glossary]`, ...) that are not auto-numbered
    /// under `sectnums`.
    pub(crate) toc_entries: Vec<TocEntry<'a>>,
    /// The manual page's name and purpose came from its first section (asciidoctor
    /// `parse_manpage_header`), whose id becomes `manname-id` once the section is parsed.
    pub(super) manname_from_section: bool,
    pub(crate) block_context: BlockContext,
    /// Base offset of the input containing the active callout list.
    /// Reparsed delimited-block content must not terminate that list.
    pub(super) callout_list_offset: Option<usize>,
    /// Offset of the input holding a list item's own lines, where a paragraph
    /// no blank line precedes ends at any list item line.
    pub(super) list_item_offset: Option<usize>,
    /// Starts of the empty lines in this input that stand for a `+`
    /// (`ListContinuationPlaceholder`), which nested list readers keep reading
    /// as continuations.
    pub(super) placeholder_lines: Rc<[usize]>,
    /// Verbatim callout references collected since the previous callout list.
    pub(super) pending_callouts: Vec<CalloutMarker>,
    /// The current file being parsed (`None` for inline/string parsing). Used as the
    /// fallback file for diagnostics (`create_error_source_location`) when an offset
    /// isn't covered by a recorded source range.
    ///
    /// Held as `Arc` for the **hot** clone: `for_inline_parsing` inherits it once per
    /// inline sub-parse (and macro-heavy docs spawn hundreds), where the refcount bump
    /// beats a `PathBuf` copy. The diagnostic sites instead deep-copy it into the public
    /// [`SourceLocation::file`](crate::SourceLocation) (`Option<PathBuf>`) API so it's
    /// left as a copy rather than widening the published API to `Option<Arc<PathBuf>>`.
    pub(crate) current_file: Option<Arc<PathBuf>>,
    /// Byte ranges where specific leveloffset values apply. Set by the preprocessor when
    /// processing includes with `leveloffset=` attributes. Used by the parser to adjust
    /// section levels.
    pub(crate) leveloffset_ranges: Vec<LeveloffsetRange>,
    /// Accepted generated scope entries, sorted by their nonoverlapping ranges.
    pub(crate) leveloffset_scopes: Vec<crate::preprocessor::LeveloffsetScope>,
    /// Byte ranges mapping preprocessed output back to source files. Set by the
    /// preprocessor when processing `include::` directives. Used to produce accurate
    /// file/line info in warnings.
    pub(crate) source_ranges: Vec<SourceRange>,
    /// Input offsets where the byte before and the byte at the offset do not
    /// follow each other in the source; no text node spans one. Sorted; read
    /// through [`Self::text_gaps`].
    pub(crate) text_gaps: Option<Rc<[usize]>>,
    /// Table cells whose text is the document's written bytes rather than what the grammar
    /// read: each cell's location, the written span and the escape bytes dropped from it.
    pub(crate) written_cells: Vec<WrittenCell>,
    /// Full include names used by document-level cross-reference resolution.
    pub(crate) included_files: HashSet<String>,
    /// Inline owners share this buffer, map their newly collected diagnostics,
    /// then reinsert them in their parent's coordinates.
    pub(crate) warnings: Rc<RefCell<WarningCollection>>,
    // Earlier warnings may use a different substring's coordinates.
    pub(super) warnings_start: usize,
    /// When true, inline parsing uses a reduced rule set that only matches formatting
    /// markup (bold, italic, monospace, highlight, superscript, subscript, curved quotes)
    /// and plain text. Used by `parse_inline_formatting` to apply "quotes" substitution
    /// without matching macros, xrefs, etc.
    pub(super) quotes_only: bool,
    /// Profiled attribute placeholders available to this inline grammar. Consume
    /// them in source order so their notes precede later literal references.
    pub(super) attribute_passthroughs: Rc<[Passthrough<'a>]>,
    /// The placeholder number of the first of `attribute_passthroughs`.
    pub(super) first_attribute_passthrough: usize,
    /// Set once the passthroughs of this text were taken out: Asciidoctor takes them once, from
    /// the whole text, before any substitution (substitutors.rb `extract_passthroughs`). Holds
    /// the number the next placeholder takes, so one text holds no number twice.
    pub(super) next_passthrough: Option<usize>,
    // Resolved references cannot contribute syntax to a later stage.
    pub(super) resolved_reference_ranges: Vec<Range<usize>>,
    /// Source spans of the inline passthroughs extracted before substitution.
    pub(super) passthrough_spans: Option<Rc<[Range<usize>]>>,
    /// When parsing content extracted from a constrained formatting rule, holds
    /// the delimiter byte of the outer formatting (e.g., `b'_'` for italic).
    /// Used to correctly fail boundary checks when the outer delimiter is a
    /// word character (only `_` among the formatting delimiters).
    pub(super) outer_constrained_delimiter: Option<u8>,
    /// Whether this state parses document content or a nested inline segment.
    pub(crate) scope: ParserScope,
    /// Context set before entering the PEG inline parser. These fields are
    /// constant within a single `inlines()` call, allowing rules to be
    /// argument-free and thus cacheable by the PEG packrat memoizer.
    pub(crate) inline_ctx: InlineContext,
    /// Memoized `@`-lookahead covering `[.., scanned_up_to)` with the first
    /// `@` in that range, if any. Without the `scanned_up_to` field, a cached
    /// "no `@`" result at offset X is indistinguishable from "`@` is at X"
    /// and can trigger the expensive email rule the cache was meant to avoid.
    pub(super) next_at_sign_cache: Cell<Option<AtLookahead>>,
    /// Target positions that share an absent or incomplete link label.
    pub(super) failed_link_target_range: Cell<Option<(usize, usize)>>,
}

/// Where a byte of a state's input sits in the preprocessed buffer, through the same
/// mappings that move a nested parse's locations back once it returns.
#[derive(Debug, Default, Clone)]
pub(super) enum InputOrigin {
    /// The preprocessed buffer itself.
    #[default]
    Buffer,
    /// A block body parsed as its own input (`ContentOrigin::parse`).
    Content(Rc<super::document::content_origin::ContentOrigin>, Rc<InputOrigin>),
    /// Text a source map moves to the enclosing input (`process_mapped_inlines`).
    Mapped(Rc<super::inline_preprocessor::SourceMap>, Rc<InputOrigin>),
    /// Text already substituted: its references were drawn where they first stood.
    Derived,
}

/// The references a parse substituted: each one's buffer range, and the first that could not
/// be read, with why.
#[derive(Debug, Default)]
pub(crate) struct ReferenceSpans {
    placed: Vec<Range<usize>>,
    lost: Option<(Box<SourceLocation>, &'static str)>,
}

/// Why a counter reference has no place in the preprocessed buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unplaced {
    /// Text already substituted: the reference stays as written (Asciidoctor substitutes once).
    Substituted,
    /// Source whose place the parser lost: a fault, reported.
    Lost,
}

impl InputOrigin {
    pub(super) fn to_buffer(&self, local: usize) -> Result<usize, Unplaced> {
        match self {
            Self::Buffer => Ok(local),
            Self::Content(origin, outer) => outer.to_buffer(origin.to_source(local)),
            Self::Mapped(map, outer) => {
                outer.to_buffer(map.place(local).map_err(|_| Unplaced::Lost)?.ok_or(Unplaced::Substituted)?)
            }
            Self::Derived => Err(Unplaced::Substituted),
        }
    }
}

/// What the inline preprocessor needs to take a counter's value: the registry, and where
/// the input it reads sits in the preprocessed buffer.
#[derive(Debug, Clone, Default)]
pub(super) struct CounterSource {
    pub(super) counters: Rc<RefCell<super::counters::Counters>>,
    pub(super) origin: InputOrigin,
}

#[derive(Debug, Clone, Copy)]
pub(super) enum InlineUrlBoundary {
    Formatted(usize),
    Protected(usize),
    Text(usize, Option<char>),
}

#[derive(Debug, Clone, Copy)]
pub(super) struct AtLookahead {
    pub(super) scanned_up_to: usize,
    pub(super) first_at: Option<usize>,
}

/// Inline parsing context — constant within a single `inlines()` call.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct InlineContext {
    /// Byte offset for location calculation in inline rules.
    pub(crate) offset: usize,
    /// Enabled substitutions and their source order.
    pub(crate) substitutions: SubstitutionPlan,
    /// Independent grammar capabilities for this parse.
    pub(crate) rules: InlineRules,
}

bitflags! {
    /// Independent grammar capabilities for one inline parse.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(crate) struct InlineRules: u16 {
        /// Match bare URLs and email addresses.
        const AUTOLINKS = 1 << 0;
        /// Match index-term macros.
        const INDEX_TERMS = 1 << 1;
        /// Apply the document or block hard-break option.
        const HARD_BREAKS = 1 << 2;
        /// Permit a trailing ` +` to end at end of input.
        const EOI_HARD_BREAK = 1 << 3;
        /// Restrict label parsing to substitutions that precede index registration.
        const INDEX_CATALOG = 1 << 4;
        /// Remove one closing-bracket escape inside a link, xref, or footnote label.
        const BRACKET_LABEL = 1 << 5;
        /// Remove escaped double quotes from a double-quoted link label.
        const DOUBLE_QUOTED_LINK = 1 << 6;
        /// Remove escaped single quotes from a single-quoted link label.
        const SINGLE_QUOTED_LINK = 1 << 7;
        /// Quote unescaping that applies to display text after macro registration.
        const QUOTED_LINK = Self::DOUBLE_QUOTED_LINK.bits() | Self::SINGLE_QUOTED_LINK.bits();
        /// Preserve square-bracket escapes that do not delimit this index label.
        const INDEX_LABEL = 1 << 8;
        /// Consume one closing-bracket escape for a named index macro's delimiter.
        const NAMED_INDEX_LABEL = 1 << 9;
        /// Keep empty verse lines inside the same inline content.
        const PRESERVE_BLANK_LINES = 1 << 10;
        /// Treat the outer text edges as boundaries for replacement characters.
        const ISOLATED_TEXT = 1 << 11;
    }
}

impl Default for InlineRules {
    fn default() -> Self {
        Self::AUTOLINKS | Self::INDEX_TERMS
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParserScope {
    Document,
    Inline,
}

/// Compound bodies admit discrete headings, while documents also admit sections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BlockContext {
    Document,
    Compound,
}

#[derive(Debug, Clone)]
struct NamedFootnote<'a> {
    number: u32,
    definition: Option<(&'a str, Location)>,
}

#[derive(Debug, Clone)]
pub(super) struct FootnoteTracker<'a> {
    /// All registered footnotes in the order they were encountered.
    pub(crate) footnotes: Vec<FootnoteDefinition<'a>>,
    next_number: u32,
    // Ordinary documents need no shared counter allocation.
    shared_next_number: Option<Rc<Cell<u32>>>,
    named_footnotes: HashMap<&'a str, NamedFootnote<'a>>,
    /// Footnote numbers whose stored entry has already had its location/content
    /// finalized to document-absolute coordinates (see [`Self::finalize`]). The first
    /// occurrence of a number wins, so a later bare reference of a named footnote does
    /// not overwrite the defining occurrence.
    location_finalized: HashSet<u32>,
}

impl<'a> FootnoteTracker<'a> {
    pub(crate) fn new() -> Self {
        Self {
            footnotes: Vec::new(),
            next_number: 1,
            shared_next_number: None,
            named_footnotes: HashMap::new(),
            location_finalized: HashSet::new(),
        }
    }

    /// A tracker whose numbers no document reaches, for content the document numbers
    /// later (`Document::rebuild_footnotes`).
    pub(super) fn provisional() -> Self {
        Self {
            next_number: u32::MAX / 2,
            ..Self::new()
        }
    }

    pub(super) fn next_number(&self) -> u32 {
        self.shared_next_number
            .as_ref()
            .map_or(self.next_number, |counter| counter.get())
    }

    pub(super) fn set_next_number(&mut self, number: u32) {
        if let Some(counter) = &self.shared_next_number {
            counter.set(number);
        } else {
            self.next_number = number;
        }
    }

    pub(super) fn nested(&mut self) -> Self {
        let counter = self
            .shared_next_number
            .get_or_insert_with(|| Rc::new(Cell::new(self.next_number)));
        Self {
            shared_next_number: Some(Rc::clone(counter)),
            ..Self::new()
        }
    }

    pub(super) fn discard_definitions(&mut self) {
        self.footnotes.clear();
        self.named_footnotes.clear();
        self.location_finalized.clear();
    }

    /// Update the first definition after its locations become document-absolute.
    /// Later occurrences keep that body and location. Return the first location
    /// when a repeated definition has different captured text.
    fn finalize(&mut self, footnote: &mut Footnote<'a>) -> Option<Location> {
        let conflict = footnote.definition_source.take().and_then(|body| {
            let entry = self.named_footnotes.get_mut(footnote.id?)?;
            if let Some((original, location)) = &entry.definition {
                (body != *original).then(|| location.clone())
            } else {
                entry.definition = Some((body, footnote.location.clone()));
                None
            }
        });
        if self.location_finalized.insert(footnote.number)
            && let Ok(index) = self
                .footnotes
                .binary_search_by_key(&footnote.number, |entry| entry.number)
            && let Some(entry) = self.footnotes.get_mut(index)
        {
            entry.location = footnote.location.clone();
            if let Some(content) = &footnote.content {
                entry.content.clone_from(content);
            }
        }
        conflict
    }

    pub(crate) fn contains(&self, id: &str) -> bool {
        self.named_footnotes.contains_key(id)
    }

    /// Assign a number, reusing named definitions. Return false for an undefined reference.
    #[tracing::instrument(skip_all, fields(node_count = footnote.content.as_ref().map_or(0, Vec::len), named = footnote.id.is_some()))]
    pub(crate) fn push(&mut self, footnote: &mut Footnote<'a>) -> bool {
        if let Some(id) = footnote.id
            && let Some(existing) = self.named_footnotes.get(id)
        {
            footnote.number = existing.number;
            footnote.content = None;
            return true;
        }
        let Some(content) = &footnote.content else {
            return false;
        };
        if content.is_empty() {
            return false;
        }
        footnote.number = self.next_number();
        if let Some(id) = footnote.id {
            self.named_footnotes.insert(
                id,
                NamedFootnote {
                    number: footnote.number,
                    definition: None,
                },
            );
        }
        self.footnotes.push(FootnoteDefinition {
            registration_substitutions: footnote.registration_substitutions,
            id: footnote.id,
            content: content.clone(),
            number: footnote.number,
            location: footnote.location.clone(),
        });
        self.set_next_number(footnote.number + 1);
        true
    }
}

impl<'a> ParserState<'a> {
    /// Finalize a footnote only after its locations are document-absolute.
    pub(crate) fn finalize_footnote(&self, footnote: &mut Footnote<'a>) {
        if self.scope == ParserScope::Document
            && let Some(first) = self.footnote_tracker.borrow_mut().finalize(footnote)
            && let Some(id) = footnote.id
        {
            self.add_warning(Warning::new(
                WarningKind::ConflictingFootnote {
                    id: id.to_owned(),
                    first: Box::new(self.create_error_source_location(first)),
                },
                Some(self.create_error_source_location(footnote.location.clone())),
            ));
        }
    }

    /// Allocate `s` into the arena, returning a `&'a str` that lives for the
    /// parse. Used by grammar rules that build a transient owned `String`
    /// (attribute substitution, escape unwrapping, …) and need to hand the
    /// result to the inline parser with the outer `'a` lifetime so that the
    /// resulting `InlineNode`s can be returned.
    pub(super) fn intern_str(&self, s: &str) -> &'a str {
        self.arena.alloc_str(s)
    }

    /// Promote a `Cow<'b, str>` to `&'a str`. `Owned` variants are interned
    /// into the arena; `Borrowed` values pass through unchanged (no copy)
    /// when their lifetime already outlives `'a`, which is the common case
    /// for substitution results that borrowed from the grammar input.
    pub(super) fn intern_cow<'b>(&self, cow: Cow<'b, str>) -> &'a str
    where
        'b: 'a,
    {
        match cow {
            Cow::Borrowed(s) => s,
            Cow::Owned(s) => self.arena.alloc_str(&s),
        }
    }

    /// Format `args` directly into the arena, returning `&'a str`. Avoids the
    /// heap-`String` + `alloc_str`-copy pair that `intern_str(&format!(...))`
    /// forces: a single write into `bumpalo::collections::String`.
    pub(super) fn intern_fmt(&self, args: std::fmt::Arguments<'_>) -> &'a str {
        use std::fmt::Write as _;
        let mut s = bumpalo::collections::String::new_in(self.arena);
        // `BumpString::write_fmt` is infallible; the `Err` arm is unreachable.
        let _ = s.write_fmt(args);
        s.into_bump_str()
    }

    /// Concatenate `parts` into the arena separated by `sep`, returning
    /// `&'a str`. Avoids the heap-`String` `.join(...)` followed by an
    /// `alloc_str` copy.
    pub(super) fn intern_join<I, S>(&self, parts: I, sep: &str) -> &'a str
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut s = bumpalo::collections::String::new_in(self.arena);
        let mut first = true;
        for p in parts {
            if !first {
                s.push_str(sep);
            }
            first = false;
            s.push_str(p.as_ref());
        }
        s.into_bump_str()
    }

    pub(super) fn capture_xref_caption_labels(&self) -> NonZeroUsize {
        let mut snapshots = self.xref_caption_label_snapshots.borrow_mut();
        if let Some((attributes, snapshot)) = &snapshots.last
            && attributes.ptr_eq(&Rc::downgrade(&self.document_attributes))
        {
            return *snapshot;
        }
        let label = |name| match self.document_attributes.get(name) {
            Some(resolved) => match resolved.as_str() {
                Some(value) => {
                    let value = self.intern_str(value);
                    if value.is_empty() {
                        XrefCaptionLabel::NumberOnly
                    } else {
                        XrefCaptionLabel::AtReference(value)
                    }
                }
                None if resolved.is_presence() => XrefCaptionLabel::NumberOnly,
                None => {
                    let mut value = String::new();
                    let _ = resolved.write_text(&mut value);
                    if value.is_empty() {
                        XrefCaptionLabel::NumberOnly
                    } else {
                        XrefCaptionLabel::AtReference(self.intern_str(&value))
                    }
                }
            },
            None => XrefCaptionLabel::AtTarget,
        };
        // `status` rather than `get`: an explicitly unset refsig drops the word
        // entirely, whereas `get` would hand back the attribute's default.
        let signifier = |(_, key)| match self.document_attributes.status(key) {
            DocumentAttributeStatus::Set(value) => {
                let mut word = String::new();
                let _ = value.write_text(&mut word);
                XrefSignifier::AtReference(self.intern_str(&word))
            }
            DocumentAttributeStatus::Unset => XrefSignifier::Omitted,
            DocumentAttributeStatus::Absent => XrefSignifier::Standard,
        };
        let signifiers = self.arena.alloc(REFSIG_ATTRIBUTES.map(signifier));
        let snapshot = NonZeroUsize::MIN.saturating_add(snapshots.entries.len());
        snapshots.entries.push(XrefCaptionLabelSnapshot {
            example: label("example-caption"),
            listing: label("listing-caption"),
            table: label("table-caption"),
            signifiers,
            document_reftext: self.body_reftext_source,
        });
        snapshots.last = Some((Rc::downgrade(&self.document_attributes), snapshot));
        snapshot
    }

    pub(super) fn xref_document_reftext(&self, snapshot: NonZeroUsize) -> Option<usize> {
        self.xref_caption_label_snapshots
            .borrow()
            .entries
            .get(snapshot.get() - 1)
            .and_then(|labels| labels.document_reftext)
    }

    pub(super) fn xref_signifiers(
        &self,
        snapshot: NonZeroUsize,
    ) -> Option<&'a [XrefSignifier<'a>; REFSIG_ATTRIBUTES.len()]> {
        self.xref_caption_label_snapshots
            .borrow()
            .entries
            .get(snapshot.get() - 1)
            .map(|labels| labels.signifiers)
    }

    pub(super) fn xref_caption_label(
        &self,
        snapshot: NonZeroUsize,
        kind: CaptionKind,
    ) -> XrefCaptionLabel<'a> {
        let labels = self
            .xref_caption_label_snapshots
            .borrow()
            .entries
            .get(snapshot.get() - 1)
            .copied();
        labels.map_or(XrefCaptionLabel::AtTarget, |labels| match kind {
            CaptionKind::Example => labels.example,
            CaptionKind::Listing => labels.listing,
            CaptionKind::Table => labels.table,
            CaptionKind::Figure => XrefCaptionLabel::AtTarget,
        })
    }

    /// Warn about the text after an unset entry's separator, which it ignores.
    fn warn_ignored_unset_value(
        &self,
        declaration: &AttributeDeclaration<'a>,
        location: &Location,
    ) {
        if let Some(ignored) = &declaration.ignored_value {
            self.add_warning(Warning::new(
                WarningKind::UnsetAttributeValue {
                    name: declaration.name.to_owned(),
                    value: ignored.to_string(),
                },
                Some(self.create_error_source_location(location.clone())),
            ));
        }
    }

    /// Warn, in either mode, when Asciidoctor would read an entry's name
    /// differently: it normalizes the name, or doesn't read the entry at all.
    fn warn_unnormalized_name(&self, declaration: &AttributeDeclaration<'a>, location: &Location) {
        let normalized = normalized_entry_name(declaration.name);
        let starts = starts_like_entry_name(declaration.name);
        if starts && matches!(normalized, Cow::Borrowed(_)) {
            return;
        }
        let applied = self.options.compatibility_mode == crate::CompatibilityMode::Asciidoctor;
        self.add_warning(Warning::new(
            WarningKind::AttributeNameNotNormalized {
                name: declaration.name.to_owned(),
                normalized: starts.then(|| normalized.into_owned()),
                applied,
            },
            Some(self.create_error_source_location(location.clone())),
        ));
    }

    /// Warn when an accepted body entry sets an attribute that only takes
    /// effect in the document header.
    fn warn_header_only_in_body(&self, name: &str, location: &Location) {
        if is_header_only(name) {
            self.add_warning(Warning::new(
                WarningKind::HeaderOnlyAttribute {
                    name: name.to_owned(),
                },
                Some(self.create_error_source_location(location.clone())),
            ));
        }
    }

    /// Whether the attribute entry starting at `offset` belongs to the header
    /// of a document without a title. See [`UntitledHeaderEntries`].
    pub(super) fn is_untitled_header_entry(&self, offset: usize) -> bool {
        self.untitled_header_entries
            .as_ref()
            .is_some_and(|entries| entries.range.contains(&offset))
    }

    /// Apply an entry among the first block's metadata as a header attribute,
    /// and save the header attributes after the last one.
    pub(super) fn apply_untitled_header_entry(
        &mut self,
        declaration: &AttributeDeclaration<'a>,
        location: Location,
    ) {
        let start = location.absolute_start;
        self.apply_document_attribute(declaration, true, location);
        if let Some(entries) = self.untitled_header_entries.as_mut()
            && entries.last_start == start
            && entries.attributes.is_none()
        {
            normalize_toc_attributes(Rc::make_mut(&mut self.document_attributes));
            entries.attributes = Some(Rc::clone(&self.document_attributes));
        }
    }

    /// The document's type as its header sets it: an entry in the body sets the attribute
    /// but not the type (Asciidoctor caches `Document#doctype` from the header).
    pub(super) fn header_doctype(&self) -> Option<&str> {
        self.header_attributes
            .as_ref()
            .or_else(|| self.untitled_header_entries.as_ref().and_then(|entries| entries.attributes.as_ref()))
            .unwrap_or(&self.document_attributes)
            .get("doctype")
            .and_then(|value| value.as_str())
    }

    /// The header attributes of a document whose header reads entries among
    /// the first block's metadata. If the body never applied the last entry,
    /// this falls back to the current attributes.
    pub(super) fn take_untitled_header_attributes(&mut self) -> DocumentAttributes<'a> {
        if let Some(attributes) = self
            .untitled_header_entries
            .as_mut()
            .and_then(|entries| entries.attributes.take())
        {
            return Rc::unwrap_or_clone(attributes);
        }
        normalize_toc_attributes(Rc::make_mut(&mut self.document_attributes));
        DocumentAttributes::clone(&self.document_attributes)
    }

    /// Asciidoctor's `doctitle` from the title line at `start` (parser.rb:141-160): unless an
    /// entry above the line set it, the line with its references substituted, which takes the
    /// title's counters once before the title itself is converted.
    pub(super) fn derive_doctitle_attribute(&mut self, start: usize, text: &'a str) {
        if self.doctitle_entries.iter().rev().find(|entry| entry.start < start).is_some_and(|entry| entry.value.is_some()) {
            return;
        }
        let drawn = {
            let _scope = CounterScope::enter(&self.counters, CounterContext::HeaderEntry);
            draw_references(&self.counters, &self.origin, text, start, &self.document_attributes, Reading::DoctitleAttribute)
        };
        let value = drawn.unwrap_or_else(|| text.to_string());
        self.assign_doctitle(value.clone(), false);
        self.derived_doctitle = Some(value);
    }

    /// The span of the `doctitle` entry that is the document title, if one is (parser.rb:141-187).
    /// With a title line starting at `title`: an entry above the line, else the last entry in
    /// the header (before `end`) whose value differs from the line's; an entry that unsets it
    /// puts the line's value back. Without a title line: the last entry before `end`.
    pub(super) fn doctitle_source(&mut self, title: Option<usize>, end: usize) -> Option<(usize, usize)> {
        let last_before = |limit: usize| self.doctitle_entries.iter().rev().find(|entry| entry.start < limit).cloned();
        let Some(title) = title else { return last_before(end)?.value };
        if let Some(span) = last_before(title).and_then(|entry| entry.value) {
            return Some(span);
        }
        let in_header = self.doctitle_entries.iter().rev().find(|entry| entry.start > title && entry.start < end).cloned()?;
        let derived = self.derived_doctitle.clone()?;
        let current = self.document_attributes.get("doctitle").map(|value| {
            let mut text = String::new();
            let _ = value.write_text(&mut text);
            text
        });
        match in_header.value {
            Some(span) if current.as_deref() != Some(derived.as_str()) => Some(span),
            _ => {
                self.assign_doctitle(derived, true);
                None
            }
        }
    }

    /// `doctitle` set by the header itself, not by an entry of the document; `restore`: over
    /// an entry that unset it (parser.rb:179-181).
    fn assign_doctitle(&mut self, value: String, restore: bool) {
        let attributes = Rc::make_mut(&mut self.document_attributes);
        if restore {
            attributes.remove_explicit("doctitle");
        }
        attributes.set_computed(Cow::Borrowed("doctitle"), DocumentAttributeValue::from(Cow::<'static, str>::Owned(value)));
    }

    /// Where `text` lies in the input, its end inclusive; None when it is not a slice of it.
    fn input_span(&self, text: &str) -> Option<(usize, usize)> {
        let text = text.trim();
        let start = self.input_offset(text)?;
        (!text.is_empty()).then(|| (start, start + text.len() - 1))
    }

    /// Where `text` starts in the input; None when it is not a slice of it.
    pub(super) fn input_offset(&self, text: &str) -> Option<usize> {
        let start = (text.as_ptr() as usize).checked_sub(self.input.as_ptr() as usize)?;
        (start + text.len() <= self.input.len()).then_some(start)
    }

    /// Apply an attribute entry declared by document content: expand `{attr}`
    /// references at definition time (matching `asciidoctor`), retain the result
    /// for the parse, and store it unless the built-in policy, parser options, or
    /// a nested parent lock the name against document changes.
    ///
    /// Returns an AST event when the assignment was accepted.
    pub(super) fn apply_document_attribute(
        &mut self,
        declaration: &AttributeDeclaration<'a>,
        in_header: bool,
        location: Location,
    ) -> Option<DocumentAttribute<'a>> {
        let AttributeDeclaration { value, .. } = declaration;
        // The text is ignored whether or not policy accepts the unset.
        self.warn_ignored_unset_value(declaration, &location);
        self.warn_unnormalized_name(declaration, &location);
        let key = declaration.attribute_name(self.options.compatibility_mode);
        if key == "leveloffset"
            && let Some(scope) = self
                .leveloffset_scopes
                .partition_point(|scope| scope.range.start <= location.absolute_start)
                .checked_sub(1)
                .and_then(|index| self.leveloffset_scopes.get(index))
            && scope.range.contains(&location.absolute_start)
        {
            Rc::make_mut(&mut self.document_attributes)
                .normalize_assignment("leveloffset".into(), scope.assignment.clone());
            return None;
        }
        let set = !matches!(value, RawAttributeValue::Unset);
        if key == "doctitle" {
            let value = match value {
                RawAttributeValue::Text(text) if !text.trim().is_empty() => self.input_span(text),
                _ => None,
            };
            self.doctitle_entries.push(DoctitleEntry { start: location.absolute_start, value });
        }
        let previous_attributes = (key == "reftext").then(|| Rc::clone(&self.document_attributes));
        // An entry's value takes its substitutions, counters included, as it is set
        // (document.rb:1102-1107): in the header pass or the parse pass.
        let counted = match value {
            RawAttributeValue::Text(text) => {
                let context = if in_header { CounterContext::HeaderEntry } else { CounterContext::BodyEntry };
                let _scope = CounterScope::enter(&self.counters, context);
                let at = self.input_offset(text).unwrap_or(location.absolute_start);
                draw_references(&self.counters, &self.origin, text, at, &self.document_attributes, Reading::Text)
            }
            _ => None,
        };
        let counted = counted.map(|text| AttributeDeclaration {
            name: declaration.name,
            value: RawAttributeValue::Text(Cow::Owned(text)),
            ignored_value: None,
        });
        let (value, profile_warning) = counted
            .as_ref()
            .unwrap_or(declaration)
            .resolve_value(&self.document_attributes, self.options.compatibility_mode);
        let force_locked = self
            .nested_parent_attributes
            .as_ref()
            .is_some_and(|attributes| attributes.locks_nested_attribute(key.as_ref()));
        let updates_hardbreaks = matches!(key.as_ref(), "hardbreaks" | "hardbreaks-option");
        let result = Rc::make_mut(&mut self.document_attributes).assign_document_value(
            key.clone(),
            value,
            in_header,
            force_locked,
            None,
        );
        let applied = match result {
            Ok(Some(applied)) => applied,
            Ok(None) => return None,
            Err(Error::InvalidDocumentAttribute {
                name,
                value: invalid_value,
                expected,
                location: _,
            }) => {
                let source_location = self.create_error_source_location(location.clone());
                self.add_warning(Warning::new(
                    WarningKind::InvalidDocumentAttribute {
                        name,
                        value: invalid_value,
                        expected,
                    },
                    Some(source_location),
                ));
                return None;
            }
            Err(error) => {
                self.add_generic_warning(error.to_string());
                return None;
            }
        };
        // Only an accepted body entry warns: a rejected one wouldn't work in
        // the header either.
        if !in_header {
            self.warn_header_only_in_body(&key, &location);
        }
        if let Some(attributes) = previous_attributes {
            let source =
                super::reference_text::capture_document_attribute(self, &location, attributes);
            if in_header {
                self.header_reftext_source = Some(source);
            } else {
                self.body_reftext_source = Some(source);
            }
        }
        if key == "toc2" && set {
            self.add_warning(Warning::new(
                WarningKind::DeprecatedToc2Attribute,
                Some(self.create_error_source_location(location.clone())),
            ));
        }
        // A locked or invalid assignment must not warn about a value that was ignored.
        if let Some(message) = profile_warning {
            self.add_warning(Warning::new(
                WarningKind::ContentRecovery {
                    message: message.into(),
                },
                Some(self.create_error_source_location(location.clone())),
            ));
        }
        if key == "compat-mode" && set {
            self.warn_unsupported_compat_mode(Some(location.clone()));
        }
        if updates_hardbreaks {
            self.hardbreaks = set;
        }
        // A counter goes on from its attribute's value (document.rb:569); a nested document's
        // entries are its own, while its counters are the parent's (document.rb:568).
        if self.nested_parent_attributes.is_none() {
            let value = self.document_attributes.get(key.as_ref()).map(|resolved| {
                let mut text = String::new();
                let _ = resolved.write_text(&mut text);
                text
            });
            self.counters.borrow_mut().assigned(key.as_ref(), value.as_deref(), in_header);
        }
        let value_location = self.value_location(declaration);
        if in_header {
            self.define_value_in_header(key.as_ref(), &location, value_location.clone());
        }
        Some(DocumentAttribute::accepted(key, applied, location).with_value_location(value_location))
    }

    /// Where `declaration`'s value is written, trailing spaces left out: only a value that is a
    /// slice of one line of the input has a place.
    fn value_location(&self, declaration: &AttributeDeclaration<'a>) -> Option<Location> {
        let RawAttributeValue::Text(Cow::Borrowed(text)) = &declaration.value else { return None };
        let text = text.trim_end_matches(crate::is_ruby_space);
        let start = self.input_offset(text)?;
        if text.is_empty() || text.contains('\n') {
            return None;
        }
        Some(self.create_block_location(start, start + text.len(), 0))
    }

    /// Record that the header line at `location` defines `name`.
    pub(super) fn define_in_header(&mut self, name: &str, location: &Location) {
        self.define_value_in_header(name, location, None);
    }

    fn define_value_in_header(&mut self, name: &str, location: &Location, value_location: Option<Location>) {
        let name = self.intern_str(name);
        let seen = self.header_definitions.iter().any(|(defined, at, _)| {
            *defined == name && at.absolute_start == location.absolute_start
        });
        if !seen {
            self.header_definitions.push((name, location.clone(), value_location));
        }
    }

    /// The explicit assignments now (the value's text; `None` for an unset), for
    /// [`Self::define_changed_in_header`].
    pub(super) fn header_assignments(&self) -> Vec<(String, Option<String>)> {
        self.document_attributes.assignments().map(|(name, assignment)| (name.to_string(), assigned_text(assignment))).collect()
    }

    /// Record every attribute whose assignment differs from `before` as defined at `location`.
    pub(super) fn define_changed_in_header(&mut self, before: &[(String, Option<String>)], location: &Location) {
        let now = self.header_assignments();
        for (name, value) in now {
            if !before.iter().any(|(was, prior)| *was == name && *prior == value) {
                self.define_in_header(&name, location);
            }
        }
    }

    pub(crate) fn warn_unsupported_compat_mode(&self, location: Option<Location>) {
        if self.options.compatibility_mode == crate::CompatibilityMode::Draft
            && self.document_attributes.contains_key("compat-mode")
        {
            self.add_warning(Warning::new(
                WarningKind::UnsupportedCompatMode,
                location.map(|location| self.create_error_source_location(location)),
            ));
        }
    }

    /// Initialize hard-break state from attributes supplied by the parser API.
    fn initialize_hardbreaks(&mut self) {
        let hardbreaks = match self.document_attributes.status("hardbreaks-option") {
            DocumentAttributeStatus::Absent => self.document_attributes.status("hardbreaks"),
            status @ (DocumentAttributeStatus::Set(_) | DocumentAttributeStatus::Unset) => status,
        };
        self.hardbreaks = matches!(hardbreaks, DocumentAttributeStatus::Set(_));
    }

    /// Testing helper: constructs a `ParserState` backed by a leaked `Bump`.
    /// One leak per call, bounded by the number of test cases executed —
    /// acceptable because `cargo test` tears down the process afterwards.
    /// Do **not** use from production code paths (use `new` with an explicit
    /// arena owned by the caller instead).
    #[cfg(test)]
    pub(crate) fn new_for_test(input: &'a str) -> Self {
        let arena: &'a Bump = Box::leak(Box::new(Bump::new()));
        Self::new(input, arena, Rc::new(Options::default()))
    }

    pub(crate) fn new(input: &'a str, arena: &'a Bump, options: Rc<Options<'a>>) -> Self {
        Self::with_counters(input, arena, options, Rc::default())
    }

    /// A state for a document whose preprocessor already counted in `counters`.
    pub(crate) fn with_counters(
        input: &'a str,
        arena: &'a Bump,
        options: Rc<Options<'a>>,
        counters: Rc<RefCell<super::counters::Counters>>,
    ) -> Self {
        let substitutions = SubstitutionPlan::for_mode(options.compatibility_mode);
        let mut state = Self {
            attribute_sources: Rc::default(),
            reference_text_sources: Rc::default(),
            reference_text_context: None,
            header_reftext_source: None,
            body_reftext_source: None,
            untitled_header_entries: None,
            header_attributes: None,
            header_definitions: Vec::new(),
            doctitle_entries: Vec::new(),
            derived_doctitle: None,
            document_attributes: Rc::new(options.document_attributes.clone()),
            options,
            nested_parent_attributes: None,
            hardbreaks: false,
            empty_attribute_offsets: Vec::new(),
            attribute_value_ranges: Vec::new(),
            late_attribute_sources: Vec::new(),
            last_url_boundary: None,
            line_map: Rc::new(LineMap::new(input)),
            input,
            arena,
            footnote_tracker: Rc::new(RefCell::new(FootnoteTracker::new())),
            counters,
            origin: InputOrigin::Buffer,
            xref_caption_label_snapshots: Rc::default(),
            toc_entries: Vec::new(),
            manname_from_section: false,
            block_context: BlockContext::Document,
            callout_list_offset: None,
            list_item_offset: None,
            placeholder_lines: Rc::from([]),
            pending_callouts: Vec::new(),
            current_file: None,
            leveloffset_ranges: Vec::new(),
            leveloffset_scopes: Vec::new(),
            source_ranges: Vec::new(),
            text_gaps: None,
            written_cells: Vec::new(),
            included_files: HashSet::new(),
            warnings: Rc::default(),
            warnings_start: 0,
            quotes_only: false,
            attribute_passthroughs: Rc::default(),
            first_attribute_passthrough: 0,
            next_passthrough: None,
            resolved_reference_ranges: Vec::new(),
            passthrough_spans: None,
            outer_constrained_delimiter: None,
            scope: ParserScope::Document,
            inline_ctx: InlineContext {
                substitutions,
                ..InlineContext::default()
            },
            next_at_sign_cache: Cell::new(None),
            failed_link_target_range: Cell::new(None),
        };
        state.initialize_hardbreaks();
        state
    }

    /// Minimal constructor for quotes-only parsing where document attributes aren't needed.
    pub(super) fn new_quotes_only(input: &'a str, arena: &'a Bump) -> Self {
        use std::sync::LazyLock;
        // Cache empty options to avoid creating default DocumentAttributes (~80 HashMap
        // entries) on every call. Quotes-only parsing doesn't use document attributes.
        static EMPTY_OPTIONS: LazyLock<Options<'static>> = LazyLock::new(|| Options {
            document_attributes: DocumentAttributes::empty(),
            ..Options::default()
        });
        Self {
            options: Rc::new(EMPTY_OPTIONS.clone()),
            attribute_sources: Rc::default(),
            reference_text_sources: Rc::default(),
            reference_text_context: None,
            header_reftext_source: None,
            body_reftext_source: None,
            untitled_header_entries: None,
            header_attributes: None,
            header_definitions: Vec::new(),
            doctitle_entries: Vec::new(),
            derived_doctitle: None,
            document_attributes: Rc::new(DocumentAttributes::empty()),
            nested_parent_attributes: None,
            hardbreaks: false,
            empty_attribute_offsets: Vec::new(),
            attribute_value_ranges: Vec::new(),
            late_attribute_sources: Vec::new(),
            last_url_boundary: None,
            line_map: Rc::new(LineMap::new(input)),
            input,
            arena,
            footnote_tracker: Rc::new(RefCell::new(FootnoteTracker::new())),
            counters: Rc::default(),
            origin: InputOrigin::Buffer,
            xref_caption_label_snapshots: Rc::default(),
            toc_entries: Vec::new(),
            manname_from_section: false,
            block_context: BlockContext::Document,
            callout_list_offset: None,
            list_item_offset: None,
            placeholder_lines: Rc::from([]),
            pending_callouts: Vec::new(),
            current_file: None,
            leveloffset_ranges: Vec::new(),
            leveloffset_scopes: Vec::new(),
            source_ranges: Vec::new(),
            text_gaps: None,
            written_cells: Vec::new(),
            included_files: HashSet::new(),
            warnings: Rc::default(),
            warnings_start: 0,
            quotes_only: true,
            attribute_passthroughs: Rc::default(),
            first_attribute_passthrough: 0,
            next_passthrough: None,
            resolved_reference_ranges: Vec::new(),
            passthrough_spans: None,
            outer_constrained_delimiter: None,
            scope: ParserScope::Document,
            inline_ctx: InlineContext {
                substitutions: SubstitutionPlan::only(&crate::Substitution::Quotes),
                ..InlineContext::default()
            },
            next_at_sign_cache: Cell::new(None),
            failed_link_target_range: Cell::new(None),
        }
    }

    /// Lightweight constructor for inline parsing that reuses parent state fields
    /// instead of creating expensive defaults that get immediately overwritten.
    pub(super) fn for_inline_parsing(
        input: &'a str,
        parent: &ParserState<'a>,
        inline_ctx: InlineContext,
    ) -> Self {
        Self {
            options: parent.options.clone(),
            attribute_sources: Rc::clone(&parent.attribute_sources),
            reference_text_sources: Rc::clone(&parent.reference_text_sources),
            reference_text_context: parent.reference_text_context.clone(),
            header_reftext_source: parent.header_reftext_source,
            body_reftext_source: parent.body_reftext_source,
            untitled_header_entries: None,
            header_attributes: None,
            header_definitions: Vec::new(),
            doctitle_entries: Vec::new(),
            derived_doctitle: None,
            document_attributes: Rc::clone(&parent.document_attributes),
            nested_parent_attributes: parent.nested_parent_attributes.clone(),
            hardbreaks: parent.hardbreaks,
            empty_attribute_offsets: Vec::new(),
            attribute_value_ranges: Vec::new(),
            late_attribute_sources: Vec::new(),
            last_url_boundary: None,
            line_map: if std::ptr::eq(input, parent.input) {
                Rc::clone(&parent.line_map)
            } else {
                Rc::new(LineMap::new(input))
            },
            input,
            arena: parent.arena,
            footnote_tracker: Rc::clone(&parent.footnote_tracker),
            counters: Rc::clone(&parent.counters),
            // A child reads text the parent already substituted, unless its caller says
            // where the text stands (`process_mapped_inlines`).
            origin: InputOrigin::Derived,
            xref_caption_label_snapshots: Rc::clone(&parent.xref_caption_label_snapshots),
            toc_entries: Vec::new(),
            manname_from_section: false,
            block_context: BlockContext::Document,
            callout_list_offset: None,
            list_item_offset: None,
            placeholder_lines: Rc::from([]),
            pending_callouts: Vec::new(),
            // Inherit the file so inline sub-parse nodes are stamped with the correct
            // origin file by `create_location` (cheap `Arc` clone).
            current_file: parent.current_file.clone(),
            leveloffset_ranges: Vec::new(),
            leveloffset_scopes: Vec::new(),
            source_ranges: Vec::new(),
            text_gaps: None,
            written_cells: Vec::new(),
            included_files: HashSet::new(),
            // Each inline owner maps only the diagnostics appended in its scope.
            warnings: Rc::clone(&parent.warnings),
            warnings_start: parent.warnings.borrow().len(),
            quotes_only: parent.quotes_only,
            attribute_passthroughs: Rc::clone(&parent.attribute_passthroughs),
            first_attribute_passthrough: parent.first_attribute_passthrough,
            next_passthrough: parent.next_passthrough,
            resolved_reference_ranges: (input.as_ptr() as usize)
                .checked_sub(parent.input.as_ptr() as usize)
                .filter(|start| {
                    *start <= parent.input.len() && input.len() <= parent.input.len() - *start
                })
                .map_or_else(Vec::new, |start| {
                    parent
                        .resolved_reference_ranges
                        .iter()
                        .filter_map(|range| {
                            let left = range.start.max(start);
                            let right = range.end.min(start + input.len());
                            (left < right)
                                .then_some(left.saturating_sub(start)..right.saturating_sub(start))
                        })
                        .collect()
                }),
            passthrough_spans: parent.passthrough_spans.clone(),
            outer_constrained_delimiter: parent.outer_constrained_delimiter,
            scope: ParserScope::Inline,
            inline_ctx,
            next_at_sign_cache: Cell::new(None),
            failed_link_target_range: Cell::new(None),
        }
    }

    /// Collect an ad-hoc string warning with no source location. Prefer
    /// [`Self::add_generic_warning_at`] whenever the call site has a
    /// `Location`; untethered warnings are still useful (e.g. document-
    /// wide conditions) but callers that can place the warning should.
    fn add_generic_warning(&self, message: String) {
        self.add_warning(Warning::new(WarningKind::Other(Cow::Owned(message)), None));
    }

    /// Collect an ad-hoc string warning anchored to a grammar `Location`.
    /// Converts through `create_error_source_location` so the resulting
    /// `SourceLocation` carries the correct file, including the mapping
    /// through `source_ranges` for included content.
    pub(super) fn add_generic_warning_at(&self, message: String, location: Location) {
        let source_location = self.create_error_source_location(location);
        self.add_warning(Warning::new(
            WarningKind::Other(Cow::Owned(message)),
            Some(source_location),
        ));
    }

    /// Collect a typed warning. Identical warnings are deduplicated because PEG
    /// backtracking can repeat them. Report deprecated `toc2` once per parse.
    pub(crate) fn add_warning(&self, warning: Warning) {
        let mut warnings = self.warnings.borrow_mut();
        if matches!(warning.kind, WarningKind::DeprecatedToc2Attribute)
            && warnings.contains_deprecated_toc2()
        {
            return;
        }
        warnings.push_unique_from(warning, self.warnings_start);
    }

    /// Remove this inline parse's diagnostics before mapping them into its parent.
    pub(super) fn take_inline_warnings(&self) -> Vec<Warning> {
        self.warnings.borrow_mut().split_off(self.warnings_start)
    }

    /// Collect a warning raised by the inline preprocessor, first resolving its
    /// preprocessed location to the originating file + source line (the same
    /// mapping the error path uses). The inline preprocessor builds locations with
    /// `file: None` and post-splice line numbers; this brings warnings from
    /// `include::`d content and after preprocessor edits in line with the resolved
    /// AST node locations and the PEG-error path.
    pub(super) fn add_inline_preprocessor_warning(&self, mut warning: Warning) {
        if let Some(source_location) = warning.location.take() {
            warning.location = Some(self.create_error_source_location(source_location.location));
        }
        self.add_warning(warning);
    }

    /// Trace warning categories and positions after parsing.
    /// Full diagnostics remain in `ParseResult::warnings()`.
    pub(crate) fn emit_warnings(&self) {
        for warning in self.warnings.borrow().iter() {
            warning.emit_trace();
        }
    }

    /// Input offsets where the source does not continue. Sorted.
    pub(crate) fn text_gaps(&self) -> &[usize] {
        self.text_gaps.as_deref().unwrap_or_default()
    }

    /// Forget lookups memoized by offset; they describe the input being replaced.
    pub(super) fn reset_offset_caches(&self) {
        self.next_at_sign_cache.set(None);
        self.failed_link_target_range.set(None);
    }

    /// Map a diagnostic's endpoints to their original source coordinates.
    pub(crate) fn create_error_source_location(&self, mut location: Location) -> SourceLocation {
        let Some(start_range) =
            SourceRange::find_containing(&self.source_ranges, location.absolute_start)
        else {
            return SourceLocation {
                file: self.current_file.as_deref().cloned(),
                location,
            };
        };
        let end_probe = super::source_remap::end_probe(&location, self.input.len());
        let end_range =
            SourceRange::find_containing(&self.source_ranges, end_probe).unwrap_or(start_range);
        let start = (
            start_range.source_offset(location.absolute_start),
            self.line_map
                .source_line(start_range, location.absolute_start),
            start_range,
        );
        let end = (
            end_range.source_offset(location.absolute_end),
            self.line_map
                .source_line(end_range, location.absolute_end.min(self.input.len())),
            end_range,
        );
        super::source_remap::remap_endpoints(&mut location, start, end);
        if start_range.file_chain != end_range.file_chain {
            location.start.file = (!start_range.file_chain.is_empty())
                .then(|| Arc::new(start_range.file_chain.clone()));
            location.end.file =
                (!end_range.file_chain.is_empty()).then(|| Arc::new(end_range.file_chain.clone()));
        }
        location.start.include_line = start_range.include_line.and_then(|line| u32::try_from(line).ok());
        location.end.include_line = end_range.include_line.and_then(|line| u32::try_from(line).ok());
        SourceLocation {
            file: start_range.file.clone(),
            location,
        }
    }

    /// Create a Location from raw byte offsets.
    ///
    /// This method enforces UTF-8 character boundaries:
    /// - Clamps offsets to input bounds
    /// - Rounds both start and end backward to nearest char boundary
    /// - Ensures start <= end
    ///
    /// We round end backward (not forward) because `absolute_end` has inclusive
    /// semantics - it represents the last byte of the range, not one past it.
    /// When a byte lands mid-character, rounding backward includes that character.
    /// Whether `at` lies in the metadata lines Asciidoctor reads before the first block of
    /// the document, while it reads the header (parser.rb:128): only blank lines, comments,
    /// attribute entries, block attribute lines and block titles precede it.
    pub(super) fn before_first_block(&self, at: usize) -> bool {
        matches!(self.origin, InputOrigin::Buffer)
            && self.nested_parent_attributes.is_none()
            && self.input.get(..at).is_some_and(|before| {
                before.lines().all(|line| {
                    let line = line.trim();
                    line.is_empty()
                        || line.starts_with("//")
                        || line.starts_with(':')
                        || (line.starts_with('[') && line.ends_with(']'))
                        || (line.starts_with('.') && !line.starts_with(".."))
                        || !before.ends_with('\n') && before.lines().last() == Some(line)
                })
            })
    }

    /// The context a block attribute list or anchor at `at` reads its counters in.
    pub(super) fn metadata_context(&self, at: usize, context: CounterContext) -> CounterContext {
        if self.before_first_block(at) { CounterContext::HeaderEntry } else { context }
    }

    /// The value of a counter reference in text that starts at `base` of this state's input,
    /// by its offset in that text.
    pub(super) fn count_at(&self, base: usize) -> impl FnMut(&super::counters::CounterBody<'_>, usize) -> Option<String> + '_ {
        move |body, at| match self.origin.to_buffer(base + at) {
            Ok(key) => Some(super::counters::take_reference(&self.counters, key, Reading::Text, body, &self.document_attributes)),
            Err(why) => {
                super::counters::untaken(why);
                None
            }
        }
    }

    /// Record where each reference `map` substituted stands in the preprocessed buffer. Text
    /// already substituted has no place there: its references were recorded where they stood.
    pub(super) fn record_references(&self, map: &super::inline_preprocessor::SourceMap) -> Result<(), Error> {
        map.for_each_reference(&mut |start, end| self.record_reference(start..end))
    }

    /// Record a reference substituted at `span` of this state's input; one that lost its place
    /// is kept to fail the parse (`reference_locations`).
    pub(super) fn record_reference(&self, span: Range<usize>) {
        let last = span.end.saturating_sub(1).max(span.start);
        let placed = self.origin.to_buffer(span.start).and_then(|start| Ok(start..self.origin.to_buffer(last)? + 1));
        let mut counters = self.counters.borrow_mut();
        let recorded = &mut counters.references;
        match placed {
            Ok(buffer) => recorded.placed.push(buffer),
            Err(Unplaced::Substituted) => {}
            Err(Unplaced::Lost) => {
                if recorded.lost.is_none() {
                    recorded.lost = Some((
                        Box::new(self.create_error_source_location(self.create_location(span.start, last))),
                        "attribute reference lost its place in the source",
                    ));
                }
            }
        }
    }

    /// Fail the parse (`reference_locations`) for references at `location` that could not be read.
    pub(super) fn fail_references(&self, location: &Location, why: &'static str) {
        let mut counters = self.counters.borrow_mut();
        if counters.references.lost.is_none() {
            counters.references.lost = Some((Box::new(self.create_error_source_location(location.clone())), why));
        }
    }

    /// The references this parse substituted as locations in the preprocessed buffer, in
    /// order, each once. Asked of the document's own state once its parse returned. A
    /// reference that lost its place fails the parse: its text cannot be told from the
    /// author's. Beside them, the counter references among them.
    pub(crate) fn reference_locations(&self) -> Result<(Vec<Location>, Vec<Location>), Error> {
        let mut counters = self.counters.borrow_mut();
        let taken = counters.taken_at();
        let recorded = &mut counters.references;
        if let Some((lost, why)) = recorded.lost.take() {
            return Err(Error::Parse(lost, why.to_string()));
        }
        let mut spans = std::mem::take(&mut recorded.placed);
        spans.sort_unstable_by_key(|span| (span.start, span.end));
        spans.dedup();
        spans.retain(|span| span.start < span.end);
        let location = |span: &Range<usize>| self.create_location(span.start, crate::grammar::utf8_utils::safe_decrement_offset(self.input, span.end));
        let counted = spans.iter().filter(|span| taken.contains(&span.start)).map(location).collect();
        Ok((spans.iter().map(location).collect(), counted))
    }

    /// The attribute passthrough whose placeholder carries `number`.
    pub(super) fn attribute_passthrough(&self, number: usize) -> Option<&Passthrough<'a>> {
        self.attribute_passthroughs
            .get(number.checked_sub(self.first_attribute_passthrough)?)
    }

    pub(super) fn counter_source(&self) -> CounterSource {
        CounterSource {
            counters: Rc::clone(&self.counters),
            origin: self.origin.clone(),
        }
    }

    pub(crate) fn create_location(&self, start: usize, end: usize) -> Location {
        use crate::grammar::utf8_utils::ensure_char_boundary;

        // Clamp to input bounds first
        let clamped_start = start.min(self.input.len());
        let clamped_end = end.min(self.input.len());

        // Ensure UTF-8 boundaries (both round backward for inclusive semantics)
        let safe_start = ensure_char_boundary(self.input, clamped_start);
        let safe_end = ensure_char_boundary(self.input, clamped_end);

        // Ensure start <= end
        let safe_end = safe_end.max(safe_start);

        let start_pos = self.line_map.offset_to_position(safe_start, self.input);
        let end_pos = self.line_map.offset_to_position(safe_end, self.input);

        // Positions carry no `file` at construction (the ASG omits the primary file).
        // The post-parse remap pass stamps the originating file on `include::`d nodes;
        // it only runs when the preprocessor recorded source ranges, which never happens
        // without an include/edit, so leaving `file` `None` is correct for the common
        // single-file document.
        Location {
            absolute_start: safe_start,
            absolute_end: safe_end,
            start: start_pos,
            end: end_pos,
        }
    }

    /// An empty location at `at`. Ends are inclusive, so `end` (and `absolute_end`)
    /// is the character before `at`: a reader that steps one character past `end`
    /// lands on `start`.
    pub(crate) fn create_empty_location(&self, at: usize) -> Location {
        use crate::grammar::utf8_utils::{ensure_char_boundary, safe_decrement_offset};

        let at = ensure_char_boundary(self.input, at.min(self.input.len()));
        let before = if at == 0 {
            0
        } else {
            safe_decrement_offset(self.input, at)
        };
        Location {
            absolute_start: at,
            absolute_end: before,
            start: self.line_map.offset_to_position(at, self.input),
            end: self.line_map.offset_to_position(before, self.input),
        }
    }

    /// Helper to create block location with standard offset calculation.
    ///
    /// Adds `offset` to both start and end, then decrements end by one character
    /// (to exclude trailing delimiter/newline). UTF-8 safety is handled by `create_location`.
    /// `end` (exclusive, relative to `offset`) less the line breaks before it: a
    /// block that consumed them still ends on its last character.
    pub(super) fn end_before_line_breaks(&self, start: usize, end: usize, offset: usize) -> usize {
        let mut end = end;
        while end > start + 1 && self.input.as_bytes().get(end + offset - 1) == Some(&b'\n') {
            end -= 1;
        }
        end
    }

    pub(super) fn create_block_location(
        &self,
        start: usize,
        end: usize,
        offset: usize,
    ) -> Location {
        use crate::grammar::utf8_utils::safe_decrement_offset;

        let adjusted_start = start + offset;
        let adjusted_end = end + offset;

        // Decrement end by one character (safely handling UTF-8)
        let final_end = if adjusted_end == 0 {
            0
        } else {
            safe_decrement_offset(self.input, adjusted_end)
        };

        // create_location handles all UTF-8 boundary enforcement
        self.create_location(adjusted_start, final_end)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
#[allow(clippy::indexing_slicing)]
#[allow(clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn nested_inline_states_share_options_and_isolate_attribute_changes() -> Result<(), crate::Error>
    {
        let arena = Bump::new();
        for mode in [
            crate::CompatibilityMode::Draft,
            crate::CompatibilityMode::Asciidoctor,
        ] {
            let options = Rc::new(
                Options::builder()
                    .with_compatibility_mode(mode)
                    .with_attribute("hardbreaks", true)
                    .build()?,
            );
            let parent = ParserState::new("", &arena, Rc::clone(&options));
            let mut child = ParserState::for_inline_parsing("", &parent, parent.inline_ctx);
            assert!(Rc::ptr_eq(&parent.options, &options));
            assert!(Rc::ptr_eq(&child.options, &parent.options));
            assert!(Rc::ptr_eq(
                &child.document_attributes,
                &parent.document_attributes
            ));
            assert_eq!(child.options.compatibility_mode, mode);
            assert!(child.hardbreaks);
            assert!(
                child
                    .apply_document_attribute(
                        &AttributeDeclaration {
                            name: "local",
                            value: RawAttributeValue::Text(Cow::Borrowed("child")),
                            ignored_value: None,
                        },
                        false,
                        child.create_location(0, 0),
                    )
                    .is_some()
            );
            assert_eq!(child.document_attributes.text("local"), Some("child"));
            assert!(!parent.document_attributes.contains_key("local"));
            assert!(!options.document_attributes.contains_key("local"));
            let grandchild = ParserState::for_inline_parsing("", &child, child.inline_ctx);
            assert!(Rc::ptr_eq(&grandchild.options, &options));
            assert_eq!(grandchild.document_attributes.text("local"), Some("child"));
        }
        Ok(())
    }

    #[test]
    fn xref_snapshots_share_unchanged_attributes() {
        let arena = Bump::new();
        let parent = ParserState::new("", &arena, Rc::new(Options::default()));
        let snapshot = parent.capture_xref_caption_labels();
        let child = ParserState::for_inline_parsing("", &parent, parent.inline_ctx);

        assert_eq!(child.capture_xref_caption_labels(), snapshot);
        assert_eq!(parent.capture_xref_caption_labels(), snapshot);
        assert!(std::ptr::eq(
            parent.xref_signifiers(snapshot).unwrap(),
            child.xref_signifiers(snapshot).unwrap(),
        ));
        assert_eq!(
            parent.xref_caption_label_snapshots.borrow().entries.len(),
            1
        );
        assert_eq!(Rc::strong_count(&parent.document_attributes), 2);
    }

    #[test]
    fn xref_snapshots_survive_attribute_mutations_and_scope_restoration() {
        let arena = Bump::new();
        let mut state = ParserState::new("", &arena, Rc::new(Options::default()));
        let initial = state.capture_xref_caption_labels();
        assert_eq!(Rc::strong_count(&state.document_attributes), 1);

        let set_caption = |state: &mut ParserState<'_>, value| {
            state
                .apply_document_attribute(
                    &AttributeDeclaration {
                        name: "example-caption",
                        value: RawAttributeValue::Text(Cow::Borrowed(value)),
                        ignored_value: None,
                    },
                    false,
                    state.create_location(0, 0),
                )
                .unwrap();
        };

        // Exercise both mutation paths: one owner, then a saved outer scope.
        set_caption(&mut state, "Outer");
        let outer = state.capture_xref_caption_labels();
        assert_ne!(initial, outer);
        assert_eq!(state.capture_xref_caption_labels(), outer);
        let outer_attributes = Rc::clone(&state.document_attributes);
        set_caption(&mut state, "Inner");
        let inner = state.capture_xref_caption_labels();
        assert_ne!(outer, inner);

        state.document_attributes = outer_attributes;
        let restored = state.capture_xref_caption_labels();
        assert_eq!(state.capture_xref_caption_labels(), restored);
        for (snapshot, word) in [
            (initial, "Example"),
            (outer, "Outer"),
            (inner, "Inner"),
            (restored, "Outer"),
        ] {
            assert_eq!(
                state.xref_caption_label(snapshot, CaptionKind::Example),
                XrefCaptionLabel::AtReference(word),
            );
        }
    }

    fn warning_kinds(state: &ParserState<'_>) -> Vec<WarningKind> {
        state
            .warnings
            .borrow()
            .iter()
            .map(|w| w.kind.clone())
            .collect()
    }

    fn other_kind(msg: &'static str) -> WarningKind {
        WarningKind::Other(Cow::Borrowed(msg))
    }

    #[test]
    fn add_warning_deduplicates_identical_messages() {
        let state = ParserState::new_for_test("test");
        state.add_generic_warning("duplicate warning".to_string());
        state.add_generic_warning("duplicate warning".to_string());
        state.add_generic_warning("duplicate warning".to_string());
        let warnings = state.warnings.borrow();
        assert_eq!(warnings.len(), 1);
        assert_eq!(warnings[0].kind, other_kind("duplicate warning"));
    }

    #[test]
    fn add_warning_preserves_distinct_messages() {
        let state = ParserState::new_for_test("test");
        state.add_generic_warning("first".to_string());
        state.add_generic_warning("second".to_string());
        state.add_generic_warning("third".to_string());
        assert_eq!(state.warnings.borrow().len(), 3);
    }

    #[test]
    fn add_warning_preserves_insertion_order() {
        let state = ParserState::new_for_test("test");
        state.add_generic_warning("beta".to_string());
        state.add_generic_warning("alpha".to_string());
        state.add_generic_warning("beta".to_string());
        state.add_generic_warning("gamma".to_string());
        assert_eq!(
            warning_kinds(&state),
            vec![other_kind("beta"), other_kind("alpha"), other_kind("gamma"),],
        );
    }

    #[test]
    fn add_warning_is_shared_across_inline_subparses() {
        // `for_inline_parsing` must share the parent's warnings store so
        // a warning raised inside a substituted author/revision/inline
        // sub-parse reaches the outer `ParseResult`.
        let parent = ParserState::new_for_test("parent input");
        parent.add_generic_warning("from parent".to_string());
        {
            let child = ParserState::for_inline_parsing("child input", &parent, parent.inline_ctx);
            child.add_generic_warning("from child".to_string());
        }
        let kinds = warning_kinds(&parent);
        assert_eq!(kinds.len(), 2);
        assert!(kinds.contains(&other_kind("from parent")));
        assert!(kinds.contains(&other_kind("from child")));
    }

    #[test]
    #[tracing_test::traced_test]
    fn emit_warnings_outputs_via_tracing() {
        let state = ParserState::new_for_test("test");
        state.add_generic_warning("warning one".to_string());
        state.add_generic_warning("warning two".to_string());
        state.emit_warnings();
        assert!(logs_contain("parser warning; see returned diagnostics"));
        assert!(!logs_contain("warning one"));
        assert!(!logs_contain("warning two"));
        assert_eq!(state.warnings.borrow().len(), 2);
    }

    #[test]
    fn create_error_source_location_resolves_included_file() {
        use crate::model::SourceRange;

        // Simulate: main file "line1\n", included file "inc_line1\ninc_line2\n"
        let input = "line1\ninc_line1\ninc_line2\n";
        let mut state = ParserState::new_for_test(input);
        state.current_file = Some(PathBuf::from("main.adoc").into());
        state.source_ranges.push(SourceRange {
            start_offset: 6, // "inc_line1\n..." starts at byte 6
            end_offset: 25,
            file: Some(PathBuf::from("/tmp/included.adoc")),
            file_chain: vec!["included.adoc".to_string()],
            include_line: None,
            start_line: 1,
            source_start_offset: 0,
            column_shift: 0,
            stands_for: None,
        });

        // Location inside the included range (second line of include: "inc_line2")
        let loc = state.create_location(16, 24); // "inc_line2"
        let src_loc = state.create_error_source_location(loc);

        assert_eq!(src_loc.file, Some(PathBuf::from("/tmp/included.adoc")));
        // From start_offset=6 to absolute_start=16, there's 1 newline ("inc_line1\n")
        // So start_line = 1 + 1 = 2
        assert_eq!(src_loc.location.start.line, 2);
    }

    #[test]
    fn create_error_source_location_falls_back_to_current_file() {
        let input = "main content\n";
        let mut state = ParserState::new_for_test(input);
        state.current_file = Some(PathBuf::from("main.adoc").into());
        // No source ranges

        let loc = state.create_location(0, 11);
        let src_loc = state.create_error_source_location(loc.clone());

        assert_eq!(src_loc.file, Some(PathBuf::from("main.adoc")));
        assert_eq!(src_loc.location.start.line, loc.start.line);
        assert_eq!(src_loc.location.end.line, loc.end.line);
    }

    #[test]
    fn diagnostic_columns_undo_include_indentation() -> Result<(), Box<dyn std::error::Error>> {
        for (input, shift, expected) in [
            ("π 😀 <<missing>>\n", -4, 9),
            ("  π 😀 <<missing>>\n", 2, 5),
        ] {
            let mut state = ParserState::new_for_test(input);
            state.source_ranges.push(SourceRange {
                start_offset: 0,
                end_offset: input.len(),
                file: Some(PathBuf::from("inner.adoc")),
                file_chain: vec!["outer.adoc".to_string(), "inner.adoc".to_string()],
                include_line: None,
                start_line: 4,
                source_start_offset: 0,
                column_shift: shift,
                stands_for: None,
            });
            let start = input.find("<<").ok_or("missing reference")?;
            let location = state.create_location(start, input.len() - 2);
            let warning = state.create_error_source_location(location);
            assert_eq!(warning.file, Some(PathBuf::from("inner.adoc")));
            assert_eq!(warning.location.start.line, 4);
            assert_eq!(warning.location.start.column, expected);
        }
        Ok(())
    }
    #[rstest::rstest]
    #[case(Some("a.adoc"), vec!["a.adoc".to_owned()])]
    #[case(None, Vec::new())]
    #[case(Some("main.adoc"), Vec::new())]
    fn diagnostic_endpoints_keep_distinct_source_contexts(
        #[case] file: Option<&str>,
        #[case] chain: Vec<String>,
    ) {
        let input = "one\ntwo\n";
        let mut state = ParserState::new_for_test(input);
        state.source_ranges = vec![
            SourceRange {
                start_offset: 0,
                end_offset: 4,
                file: file.map(PathBuf::from),
                file_chain: chain,
                include_line: None,
                start_line: 4,
                source_start_offset: 100,
                column_shift: 0,
                stands_for: None,
            },
            SourceRange {
                start_offset: 4,
                end_offset: 8,
                file: Some(PathBuf::from("b.adoc")),
                file_chain: vec!["b.adoc".to_owned()],
                include_line: None,
                start_line: 2,
                source_start_offset: 0,
                column_shift: 0,
                stands_for: None,
            },
        ];
        let source = state.create_error_source_location(state.create_location(0, 6));
        assert_eq!(source.file, file.map(PathBuf::from));
        assert_eq!(
            (source.location.start.line, source.location.start.column),
            (4, 1)
        );
        assert_eq!(
            (source.location.end.line, source.location.end.column),
            (2, 3)
        );
        assert_eq!(source.location.absolute_start, 100);
        assert_eq!(source.location.absolute_end, 100);
        assert_eq!(source.location.byte_len(), None);
        assert_eq!(
            source.location.end.file.as_deref().map(Vec::as_slice),
            Some(["b.adoc".to_owned()].as_slice())
        );
    }
}
