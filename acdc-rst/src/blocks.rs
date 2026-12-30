//! Blocks, and the source shown for what is not drawn.

use std::collections::HashMap;
use std::ops::Range;

use acdc_parser::{
    Admonition, AdmonitionVariant, AttributeValue, Attribution, Block, BlockMetadata, Bold, Caption, ColumnStyle, DelimitedBlock, DelimitedBlockType, DescriptionList, DescriptionListDefinition,
    DescriptionListItem, DescriptionListTerm, Document, ElementAttributes, FootnoteDefinition, FormattingForm, Header, Image, InlineNode, ListItem, Location, Monospace, OrderedList, Paragraph, Raw, Section,
    Source, Substitution, Table, TableCell, TableRow, Title, UnorderedList,
};
use rstx::{NodeId, NodeKind};

use crate::inlines::{Inlines, Piece, Run};
use crate::{Error, Reader, places};

type Blocks<'a> = Vec<Block<'a>>;

/// Where a block stands among those that hold it.
#[derive(Clone, Copy)]
struct Frame {
    section: u8,
    list: u8,
    /// In a cell, the first byte of its table.
    table: Option<usize>,
}

/// What a node of a body gives the page.
enum Read<'a> {
    Drawn(Box<Block<'a>>),
    /// Nothing, as docutils draws nothing for it.
    Silent,
    /// The source it is written in.
    Source,
}

impl<'a> From<Block<'a>> for Read<'a> {
    fn from(block: Block<'a>) -> Self {
        Self::Drawn(Box::new(block))
    }
}

pub(crate) fn variant(kind: NodeKind) -> Option<AdmonitionVariant> {
    #[expect(clippy::wildcard_enum_match_arm, reason = "no other kind is an admonition of its own")]
    match kind {
        NodeKind::Note | NodeKind::Seealso | NodeKind::VersionModified => Some(AdmonitionVariant::Note),
        NodeKind::Tip | NodeKind::Hint => Some(AdmonitionVariant::Tip),
        NodeKind::Important | NodeKind::Attention => Some(AdmonitionVariant::Important),
        NodeKind::Caution => Some(AdmonitionVariant::Caution),
        NodeKind::Danger | NodeKind::Error | NodeKind::Warning => Some(AdmonitionVariant::Warning),
        _ => None,
    }
}

impl<'a> Reader<'a, '_> {
    pub(crate) fn document(mut self) -> Result<Document<'a>, Error> {
        loop {
            let document = self.page()?;
            // The page knows a note by the reference that carries its text.
            let referred = self.referred.take();
            if !self.keep_notes_in_turn(referred.into_iter().map(|(number, _)| number)) {
                return Ok(document);
            }
        }
    }

    fn page(&self) -> Result<Document<'a>, Error> {
        let root = self.tree.root();
        let kids = self.kids(root);
        let run = Run::default();
        let mut document = Document::default();
        let title = |kind| kids.iter().copied().find(|&child| self.kind(child) == kind);
        if let Some(id) = title(NodeKind::Title) {
            let subtitle = title(NodeKind::Subtitle);
            let below = subtitle.and_then(|id| self.span(id));
            let at = self.span(id).map(|at| at.start..below.as_ref().map_or(at.end, |below| below.end));
            let header = Header::new(Title::new(self.inlines(id, &run)), self.at(at)).with_metadata(self.metadata(root))?;
            document.set_header(Some(match subtitle {
                Some(id) => header.with_subtitle(Title::new([self.inlines(id, &run), self.anchors(self.list(id, "ids"), below.as_ref())].concat())),
                None => header,
            }));
        }
        let start = if self.source.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
        document.set_blocks(self.body(&kids, start..self.laid.end, &[], Frame { section: 1, list: 1, table: None })?);
        let mut notes: Vec<(u32, NodeId)> = self.notes.values().copied().collect();
        notes.sort_unstable();
        notes.dedup();
        // A note is registered where the reference that carries its text stands, as AsciiDoc's are.
        let referred: HashMap<u32, Option<Range<usize>>> = self.referred.borrow().iter().cloned().collect();
        document.set_footnotes(notes.into_iter().filter_map(|(number, id)| Some(FootnoteDefinition::new(self.note_text(id), number, self.at(referred.get(&number)?.clone())))));
        document.set_location(self.at(self.trimmed(start..self.laid.end)));
        Ok(document)
    }

    /// The blocks written in `region`, all of the block that holds them. What is written there, no
    /// block covers and is not `apart`, that block's own markup, is shown as it is: so is what a block
    /// without a place was read from.
    fn body(&self, kids: &[NodeId], region: Range<usize>, apart: &[Range<usize>], frame: Frame) -> Result<Blocks<'a>, Error> {
        if let Some(table) = frame.table {
            return self.cell_body(kids, table, frame);
        }
        let mut order: Vec<_> = apart.iter().filter(|at| !at.is_empty()).map(|at| (at.clone(), None)).collect();
        order.extend(kids.iter().filter(|&&child| !self.is_messages(child)).filter_map(|&child| Some((self.extent(child)?, Some(child)))));
        order.sort_by_key(|(at, _)| at.start);
        let mut out = Vec::new();
        let mut unread = Vec::new();
        let mut covered = region.start;
        for (index, (at, child)) in order.iter().enumerate() {
            let mut at = at.clone();
            let mut drawn = None;
            if let &Some(child) = child {
                if self.kind(child) == NodeKind::Section {
                    // A section goes on to the next block beside it: another section, or what stands
                    // after an `only` that holds this one.
                    let next = order.iter().skip(index + 1).find(|(at, next)| next.is_some_and(|next| self.kind(next) == NodeKind::Section || at.start >= self.last_end(child)));
                    at.end = next.map_or(region.end, |(next, _)| next.start);
                }
                match self.read(child, Some(at.clone()), frame)? {
                    Read::Drawn(block) => drawn = Some(block),
                    Read::Silent => {}
                    Read::Source => {
                        unread.push(child);
                        continue;
                    }
                }
            }
            // A block rstx makes for markup elsewhere has its place there, out of the region.
            out.extend(self.unread(covered..at.start.min(region.end), &unread)?);
            unread.clear();
            covered = covered.max(at.end.min(region.end));
            out.extend(drawn.map(|block| *block));
        }
        out.extend(self.unread(covered..region.end, &unread)?);
        Ok(out)
    }

    /// Where the last block of section `id` ends.
    fn last_end(&self, id: NodeId) -> usize {
        let end = |id| self.extent(id).map(|at| at.end);
        let kids = self.tree.children(id).filter_map(|child| if self.kind(child) == NodeKind::Section { Some(self.last_end(child)) } else { end(child) });
        kids.max().or_else(|| end(id)).unwrap_or_default()
    }

    /// The blocks of a table cell. Its lines share the source with other cells, so what it does not
    /// draw cannot be shown alone: the whole table is shown as it is written. A file it includes has
    /// lines of its own.
    fn cell_body(&self, kids: &[NodeId], table: usize, frame: Frame) -> Result<Blocks<'a>, Error> {
        let mut out = Vec::new();
        let (mut drawn, mut unread) = (Vec::new(), Vec::new());
        let around = self.laid.file_in_table(table);
        let file = |child: NodeId| self.extent(child).and_then(|at| self.laid.file_in_table(at.start)).filter(|file| Some(file) != around.as_ref());
        for together in kids.chunk_by(|&a, &b| file(a).is_some_and(|at| file(b) == Some(at))) {
            let Some(&child) = together.first() else { continue };
            if let Some(region) = file(child) {
                out.extend(self.body(together, region, &[], Frame { table: None, ..frame })?);
                continue;
            }
            match self.read(child, self.extent(child), frame)? {
                Read::Drawn(block) => {
                    drawn.extend(self.extent(child));
                    out.push(*block);
                }
                Read::Silent => {}
                Read::Source => unread.push(child),
            }
        }
        let shown = |at: &Range<usize>| drawn.iter().any(|block| block.start < at.end && at.start < block.end);
        if unread.iter().any(|&child| self.kind(child) != NodeKind::SystemMessage || self.quoted(child).is_some() && !self.extent(child).is_some_and(|at| shown(&at))) {
            self.lost.set(true);
        }
        Ok(out)
    }

    /// The source of `gap` that no block covers, one literal block for each of `unread` in it.
    fn unread(&self, gap: Range<usize>, unread: &[NodeId]) -> Result<Blocks<'a>, Error> {
        let mut chunks: Vec<Range<usize>> = Vec::new();
        let starts_in = |child, at: &Range<usize>| self.extent(child).is_some_and(|own| at.contains(&own.start));
        let (mut at, mut after_blank) = (gap.start, true);
        // What two files hold is not one text.
        let mut part = self.laid.part(gap.start);
        for line in self.slice(gap).split_inclusive('\n') {
            let here = at..at + line.trim_end().len();
            at += line.len();
            if line.trim().is_empty() {
                after_blank = true;
                continue;
            }
            let before = std::mem::replace(&mut part, self.laid.part(here.start));
            let starts = part != before || after_blank && unread.iter().any(|&child| starts_in(child, &here));
            match chunks.last_mut() {
                Some(chunk) if !starts => chunk.end = here.end,
                _ => chunks.push(here),
            }
            after_blank = false;
        }
        let ids = |chunk: &Range<usize>| unread.iter().copied().filter(|&child| self.kind(child) != NodeKind::SystemMessage && starts_in(child, chunk)).flat_map(|child| self.list(child, "ids")).cloned().collect::<Vec<_>>();
        chunks.into_iter().map(|chunk| self.shown_source(chunk.clone(), &ids(&chunk))).collect()
    }

    /// `at` as a literal block, without the indentation its lines share.
    fn shown_source(&self, at: Range<usize>, ids: &[String]) -> Result<Block<'a>, Error> {
        let source = self.slice(at.clone());
        let blanks = |line: &str| line.chars().take_while(|&c| c == ' ' || c == '\t').count();
        let first = self.slice(self.line_start(at.start)..at.start).chars().count();
        let indents = source.split('\n').enumerate().filter(|(_, line)| !line.trim().is_empty()).map(|(index, line)| blanks(line) + if index == 0 { first } else { 0 });
        let shared = indents.min().unwrap_or_default();
        let (mut text, mut pieces) = (String::new(), Vec::new());
        let mut start = at.start;
        for (index, line) in source.split('\n').enumerate() {
            if index > 0 {
                pieces.push(Piece::new(text.len()..text.len() + 1, start - 1..start));
                text.push('\n');
            }
            let cut = blanks(line).min(shared.saturating_sub(if index == 0 { first } else { 0 }));
            let kept = line.get(cut..).unwrap_or_default().trim_end();
            pieces.push(Piece::new(text.len()..text.len() + kept.len(), start + cut..start + cut + kept.len()));
            text.push_str(kept);
            start += line.len() + 1;
        }
        let run = Run { verbatim: true, ..Run::default() };
        let nodes = self.nodes(&text, Some(pieces), Some(at.clone()), &run);
        let mut block = self.delimited(DelimitedBlockType::DelimitedLiteral(nodes), "....", Some(at.clone()), self.named(ids, Some(&at)))?;
        let opening = self.trimmed(at.clone()).start;
        if let Some(refused) = self.refused.iter().find(|refused| refused.at == opening) {
            self.give_reason(&mut block, refused);
        }
        Ok(block)
    }

    /// Whether `id` is the section docutils itself adds for messages about references.
    pub(crate) fn is_messages(&self, id: NodeId) -> bool {
        self.kind(id) == NodeKind::Section
            && self.list(id, "classes").iter().any(|class| class == "system-messages")
            && self.tree.children(id).any(|title| self.kind(title) == NodeKind::Title && self.span(title) == self.span(self.tree.root()))
    }

    /// What the page shows for the block `id`, written in `extent`.
    fn read(&self, id: NodeId, extent: Option<Range<usize>>, frame: Frame) -> Result<Read<'a>, Error> {
        let Some(extent) = extent else { return Ok(Read::Source) };
        let kind = self.kind(id);
        // Nested blocks go through here: what is built is built in the functions it calls, so that
        // its frame stays small.
        #[expect(clippy::wildcard_enum_match_arm, reason = "`shows_nothing` names every kind")]
        match kind {
            _ if self.shows_nothing(id, false) => Ok(Read::Silent),
            NodeKind::Section => self.section(id, extent, frame),
            NodeKind::Paragraph => self.paragraph(id, frame),
            NodeKind::Rubric => self.rubric(id, frame),
            NodeKind::Desc if frame.table.is_none() => self.described_object(id, frame),
            NodeKind::Container => self.captioned(id, frame),
            NodeKind::BulletList => self.bullets(id, frame),
            NodeKind::EnumeratedList => self.numbered(id, frame),
            NodeKind::DefinitionList => self.definitions(id, frame),
            NodeKind::LiteralBlock => self.literal(id, frame),
            NodeKind::BlockQuote => self.quote(id, frame),
            NodeKind::Image => self.image(id, None),
            NodeKind::Reference => match self.kids(id).as_slice() {
                &[image] if self.kind(image) == NodeKind::Image => self.image(image, self.target(id)),
                _ => Ok(Read::Source),
            },
            NodeKind::Table => self.table(id, frame),
            NodeKind::Footnote => self.footnote(id, frame),
            NodeKind::Note
            | NodeKind::Seealso
            | NodeKind::VersionModified
            | NodeKind::Tip
            | NodeKind::Hint
            | NodeKind::Important
            | NodeKind::Attention
            | NodeKind::Caution
            | NodeKind::Danger
            | NodeKind::Error
            | NodeKind::Warning => variant(kind).map_or(Ok(Read::Source), |variant| self.admonition(id, variant, frame)),
            _ => Ok(Read::Source),
        }
    }

    /// Whether the page shows nothing for `id`, a block or, `in_line`, a piece of a text. What it
    /// neither draws nor leaves out so shows its source. A kind not named here is one nobody decided
    /// on: clippy refuses the `_` then.
    #[expect(clippy::too_many_lines, reason = "one line for each kind there is")]
    pub(crate) fn shows_nothing(&self, id: NodeId, in_line: bool) -> bool {
        match self.kind(id) {
            // The messages about references, which docutils adds.
            NodeKind::Section => self.is_messages(id),
            // The page lists it at its end.
            NodeKind::Footnote => self.list(id, "ids").iter().any(|name| self.notes.contains_key(name.as_str())),
            // A name or an address for the references to it. One a directive makes (`index`, `module`)
            // stands on that directive, which is shown; one in a text shows the text it holds.
            NodeKind::Target if in_line => self.span(id).is_some_and(|at| self.slice(at).starts_with(':')),
            NodeKind::Target => !self.is_directive(id),
            // In a text a message stands beside the markup it is about, and an index entry beside its words.
            NodeKind::Index | NodeKind::SystemMessage => in_line,
            // The section or document it names draws it.
            NodeKind::Title | NodeKind::Subtitle
            // Nobody reads it on the page.
            | NodeKind::Comment
            // Drawn where it is referred to.
            | NodeKind::SubstitutionDefinition
            // A number nobody wrote.
            | NodeKind::Generated => true,
            // Blocks `read` draws.
            NodeKind::Paragraph
            | NodeKind::Rubric
            | NodeKind::Container
            | NodeKind::BulletList
            | NodeKind::EnumeratedList
            | NodeKind::DefinitionList
            | NodeKind::LiteralBlock
            | NodeKind::BlockQuote
            | NodeKind::Image
            | NodeKind::Reference
            | NodeKind::Table
            | NodeKind::Note
            | NodeKind::Seealso
            | NodeKind::VersionModified
            | NodeKind::Tip
            | NodeKind::Hint
            | NodeKind::Important
            | NodeKind::Attention
            | NodeKind::Caution
            | NodeKind::Danger
            | NodeKind::Error
            | NodeKind::Warning
            // Blocks this crate does not draw.
            | NodeKind::Document
            | NodeKind::Topic
            | NodeKind::Sidebar
            | NodeKind::Transition
            | NodeKind::Docinfo
            | NodeKind::Author
            | NodeKind::Authors
            | NodeKind::Organization
            | NodeKind::Address
            | NodeKind::Contact
            | NodeKind::Version
            | NodeKind::Revision
            | NodeKind::Status
            | NodeKind::Date
            | NodeKind::Copyright
            | NodeKind::Decoration
            | NodeKind::Header
            | NodeKind::Footer
            | NodeKind::Compound
            | NodeKind::FieldList
            | NodeKind::OptionList
            | NodeKind::DoctestBlock
            | NodeKind::MathBlock
            | NodeKind::LineBlock
            | NodeKind::Admonition
            | NodeKind::Citation
            | NodeKind::Figure
            | NodeKind::Pending
            | NodeKind::Raw
            | NodeKind::Meta
            | NodeKind::Generic
            | NodeKind::Centered
            | NodeKind::Highlightlang
            | NodeKind::Glossary
            | NodeKind::Hlist
            | NodeKind::Acks
            | NodeKind::TabularColSpec
            | NodeKind::Only
            | NodeKind::Desc
            | NodeKind::Toctree
            | NodeKind::CompactParagraph
            | NodeKind::Productionlist
            // Parts of blocks, which those that hold them read.
            | NodeKind::ListItem
            | NodeKind::DefinitionListItem
            | NodeKind::Term
            | NodeKind::Classifier
            | NodeKind::Definition
            | NodeKind::Field
            | NodeKind::FieldName
            | NodeKind::FieldBody
            | NodeKind::OptionListItem
            | NodeKind::OptionGroup
            | NodeKind::Option
            | NodeKind::OptionString
            | NodeKind::OptionArgument
            | NodeKind::Description
            | NodeKind::Line
            | NodeKind::Attribution
            | NodeKind::Label
            | NodeKind::Caption
            | NodeKind::Legend
            | NodeKind::Tgroup
            | NodeKind::Colspec
            | NodeKind::Thead
            | NodeKind::Tbody
            | NodeKind::Row
            | NodeKind::Entry
            | NodeKind::Hlistcol
            | NodeKind::Production
            | NodeKind::DescSignature
            | NodeKind::DescContent
            | NodeKind::DescName
            | NodeKind::DescAddname
            | NodeKind::DescAnnotation
            | NodeKind::DescInline
            | NodeKind::DescParameterlist
            | NodeKind::DescParameter
            | NodeKind::DescOptional
            | NodeKind::DescReturns
            | NodeKind::DescTypeParameterList
            | NodeKind::DescTypeParameter
            | NodeKind::DescSigSpace
            | NodeKind::DescSigName
            | NodeKind::DescSigOperator
            | NodeKind::DescSigPunctuation
            | NodeKind::DescSigKeyword
            | NodeKind::DescSigKeywordType
            | NodeKind::DescSigLiteralNumber
            | NodeKind::DescSigLiteralString
            | NodeKind::DescSigLiteralChar
            // Inline markup, which `inline` reads.
            | NodeKind::Text
            | NodeKind::Emphasis
            | NodeKind::Strong
            | NodeKind::Literal
            | NodeKind::FootnoteReference
            | NodeKind::CitationReference
            | NodeKind::SubstitutionReference
            | NodeKind::TitleReference
            | NodeKind::Abbreviation
            | NodeKind::Acronym
            | NodeKind::Superscript
            | NodeKind::Subscript
            | NodeKind::Math
            | NodeKind::Inline
            | NodeKind::Problematic
            | NodeKind::LiteralEmphasis
            | NodeKind::LiteralStrong
            | NodeKind::Manpage
            | NodeKind::PendingXref
            | NodeKind::DownloadReference
            | _ => false,
        }
    }

    fn paragraph(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let at = self.place_of(id);
        let (own, more) = split_ids(self.list(id, "ids"));
        let content = [self.anchors(more, at.as_ref()), self.inlines(id, &self.run(id, frame))].concat();
        Ok(Block::Paragraph(Paragraph::new(content, self.at(at.clone())).with_metadata(self.named(own, at.as_ref()))?).into())
    }

    /// A heading of no section: a paragraph in bold.
    fn rubric(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let at = self.place_of(id);
        let words = Bold::new(self.inlines(id, &self.run(id, frame)), FormattingForm::Unconstrained, self.at(at.clone()));
        let metadata = self.metadata(id).with_roles(vec!["rubric"]);
        Ok(Block::Paragraph(Paragraph::new(vec![InlineNode::BoldText(words)], self.at(at)).with_metadata(metadata)?).into())
    }

    /// What a domain's directive describes: its signatures as they are written, over its body.
    fn described_object(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let kids = self.kids(id);
        let of = |kind| kids.iter().copied().filter(move |&child| self.kind(child) == kind);
        let [head, _] = self.markup(id);
        let written = self.nodes(self.slice(head.clone()), Some(vec![Piece::new(0..head.len(), head.clone())]), Some(head.clone()), &Run::default());
        let words = Monospace::new(written, FormattingForm::Unconstrained, self.at(head.clone()));
        let mut term = DescriptionListTerm::new(vec![InlineNode::MonospaceText(words)], "::", self.at(head.clone()));
        term.set_anchors(of(NodeKind::DescSignature).flat_map(|named| self.list(named, "ids")).map(|name| self.anchor(name, Some(head.clone()))));
        let body: Vec<NodeId> = of(NodeKind::DescContent).flat_map(|content| self.kids(content)).collect();
        let item = self.described(id, term, &body, frame)?;
        Ok(Block::DescriptionList(DescriptionList::new(vec![item], self.whole(id))).into())
    }

    /// A code block with a caption, its title.
    fn captioned(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let &[caption, code] = self.kids(id).as_slice() else { return Ok(Read::Source) };
        if self.kind(caption) != NodeKind::Caption || self.kind(code) != NodeKind::LiteralBlock {
            return Ok(Read::Source);
        }
        let mut read = self.literal(code, frame)?;
        if let Read::Drawn(block) = &mut read
            && let Block::DelimitedBlock(block) = &mut **block
        {
            block.set_title(Title::new(self.inlines(caption, &Run::default())));
        }
        Ok(read)
    }

    /// Whether what `id` stands on is a directive.
    fn is_directive(&self, id: NodeId) -> bool {
        self.directive(id).is_some_and(|at| at.lines(self.source).next().and_then(places::directive_name).is_some_and(|name| !name.starts_with('_')))
    }

    fn bullets(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let list = UnorderedList::new(self.items(id, "*", frame)?, "*", self.whole(id));
        Ok(Block::UnorderedList(list.with_metadata(self.list_metadata(id))?).into())
    }

    fn numbered(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let mut attributes = ElementAttributes::default();
        if let Some(start) = self.number(id, "start") {
            attributes.set("start".into(), AttributeValue::String(start.to_string().into()));
        }
        let style = self.word(id, "enumtype").map(|style| self.text.keep(style));
        let metadata = self.list_metadata(id).with_style(style).with_attributes(attributes)?;
        let list = OrderedList::new(self.items(id, ".", frame)?, ".", self.whole(id));
        Ok(Block::OrderedList(list.with_metadata(metadata)?).into())
    }

    fn definitions(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let items = self.kids(id).into_iter().map(|item| self.definition(item, frame)).collect::<Result<_, _>>()?;
        Ok(Block::DescriptionList(DescriptionList::new(items, self.whole(id)).with_metadata(self.list_metadata(id))?).into())
    }

    fn literal(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let Some((content, at, metadata)) = self.listing(id, frame) else { return Ok(Read::Source) };
        Ok(self.delimited(DelimitedBlockType::DelimitedListing(content), "----", Some(at), metadata)?.into())
    }

    fn admonition(&self, id: NodeId, variant: AdmonitionVariant, frame: Frame) -> Result<Read<'a>, Error> {
        let Some(all) = self.extent(id) else { return Ok(Read::Source) };
        let blocks = self.body(&self.kids(id), all, &self.markup(id), frame)?;
        // Several of rST's names are one variant; the variant's own is its class already.
        let name = if self.kind(id) == NodeKind::VersionModified { self.text.keep(self.word(id, "type").unwrap_or_default()) } else { self.kind(id).name() };
        let mut metadata = self.metadata(id);
        if name != variant.to_string() {
            metadata = metadata.with_roles(vec![name]);
        }
        Ok(Block::Admonition(Admonition::new(variant, blocks, self.whole(id)).with_metadata(metadata)?).into())
    }

    /// Where all of the block `id` is, for acdc.
    fn whole(&self, id: NodeId) -> Location {
        self.at(self.place_of(id))
    }

    fn run(&self, id: NodeId, frame: Frame) -> Run {
        Run { column: self.span(id).filter(|_| frame.table.is_some()).map(|at| self.column(at.start)), ..Run::default() }
    }

    fn metadata(&self, id: NodeId) -> BlockMetadata<'a> {
        self.named(self.list(id, "ids"), self.span(id).as_ref())
    }

    /// A list's, which every item of it carries: placed at its first marker, where no text of an
    /// item moves it.
    fn list_metadata(&self, id: NodeId) -> BlockMetadata<'a> {
        let marker = self.span(id).map(|at| at.start..at.start + self.slice(at.start..self.source.len()).chars().next().map_or(0, char::len_utf8));
        self.named(self.list(id, "ids"), marker.as_ref())
    }

    pub(crate) fn named(&self, ids: &[String], at: Option<&Range<usize>>) -> BlockMetadata<'a> {
        let mut anchors = ids.iter().map(|id| self.anchor(id, at.cloned()));
        let mut metadata = BlockMetadata::new().with_id(anchors.next());
        metadata.anchors = anchors.collect();
        metadata
    }

    pub(crate) fn delimited(&self, inner: DelimitedBlockType<'a>, delimiter: &'a str, at: Option<Range<usize>>, metadata: BlockMetadata<'a>) -> Result<Block<'a>, Error> {
        Ok(Block::DelimitedBlock(DelimitedBlock::new(inner, delimiter, self.at(at)).with_metadata(metadata)?))
    }

    fn section(&self, id: NodeId, extent: Range<usize>, frame: Frame) -> Result<Read<'a>, Error> {
        let kids = self.kids(id);
        let title = kids.iter().copied().find(|&child| self.kind(child) == NodeKind::Title);
        let (own, more) = split_ids(self.list(id, "ids"));
        let place = title.map_or_else(|| self.span(id), |title| self.span(title));
        let mut heading = title.map_or_else(Vec::new, |title| self.inlines(title, &Run::default()));
        heading.extend(self.anchors(more, place.as_ref()));
        let deeper = Frame { section: (frame.section + 1).min(5), ..frame };
        let blocks = self.body(&kids, extent.clone(), &[], deeper)?;
        // An included heading's section may go on in this document: it stands on the directive.
        let all = place.clone().filter(|at| self.is_included(at)).unwrap_or_else(|| self.trimmed(extent));
        let mut section = Section::new(Title::new(heading), frame.section, blocks, self.at(all));
        section.set_heading_location(self.at(place.clone()));
        Ok(Block::Section(section.with_metadata(self.named(own, place.as_ref()))?).into())
    }

    fn items(&self, list: NodeId, marker: &'a str, frame: Frame) -> Result<Vec<ListItem<'a>>, Error> {
        let read = |id: NodeId| {
            let (principal, blocks) = self.item(id, &self.kids(id), Frame { list: frame.list.saturating_add(1), ..frame })?;
            let mut item = ListItem::new(principal, frame.list, marker, self.whole(id));
            item.set_blocks(blocks);
            Ok(item)
        };
        self.kids(list).into_iter().map(read).collect()
    }

    /// The body `kids` of the item `id`: a paragraph written first as its own text, the other
    /// blocks after it, as acdc has them.
    fn item(&self, id: NodeId, kids: &[NodeId], frame: Frame) -> Result<(Inlines<'a>, Blocks<'a>), Error> {
        // Without a place it has no source of its own to look for things left out in.
        let (all, [head, rest]) = (self.extent(id).unwrap_or_default(), self.markup(id));
        // In a table the other cells stand between; what is left out there shows the whole table.
        let follows = |at: &Range<usize>| frame.table.is_some() || self.is_blank(head.end..at.start);
        let own = |id: NodeId| self.extent(id).filter(|at| self.kind(id) == NodeKind::Paragraph && self.list(id, "ids").is_empty() && follows(at));
        if let Some((&first, others)) = kids.split_first()
            && let Some(at) = own(first)
        {
            let principal = self.inlines(first, &self.run(first, frame));
            return Ok((principal, self.body(others, all, &[head, rest, at], frame)?));
        }
        Ok((Vec::new(), self.body(kids, all, &[head, rest], frame)?))
    }

    fn definition(&self, id: NodeId, frame: Frame) -> Result<DescriptionListItem<'a>, Error> {
        let kids = self.kids(id);
        let of = |kind| kids.iter().copied().filter(move |&child| self.kind(child) == kind);
        let [line, _] = self.markup(id);
        let mut content: Inlines<'a> = of(NodeKind::Term).flat_map(|term| self.inlines(term, &self.run(term, frame))).collect();
        let classifiers: Vec<NodeId> = of(NodeKind::Classifier).collect();
        let written = self.slice(line.clone());
        let mut marks: Vec<usize> = written.rmatch_indices(" : ").take(classifiers.len()).map(|(at, _)| line.start + at).collect();
        marks.reverse();
        for (index, &classifier) in classifiers.iter().enumerate() {
            let mark = marks.get(index).map_or_else(|| line.clone(), |&at| at..at + 3);
            let run = Run { within: Some(mark.end.min(line.end)..line.end), ..self.run(classifier, frame) };
            content.push(InlineNode::RawText(Raw::new(" : ", vec![Substitution::SpecialChars], self.at(mark))));
            content.extend(self.inlines(classifier, &run));
        }
        let mut term = DescriptionListTerm::new(content, "::", self.at(line.clone()));
        let ids = [id].into_iter().chain(of(NodeKind::Term)).flat_map(|named| self.list(named, "ids"));
        term.set_anchors(ids.map(|name| self.anchor(name, Some(line.clone()))));
        let body: Vec<NodeId> = of(NodeKind::Definition).flat_map(|definition| self.kids(definition)).collect();
        self.described(id, term, &body, frame)
    }

    fn described(&self, id: NodeId, term: DescriptionListTerm<'a>, body: &[NodeId], frame: Frame) -> Result<DescriptionListItem<'a>, Error> {
        let at = self.whole(id);
        let (principal, blocks) = self.item(id, body, frame)?;
        let definition = DescriptionListDefinition::new((!principal.is_empty()).then_some(principal), blocks, at.clone());
        Ok(DescriptionListItem::new(vec![term], Some(definition), at))
    }

    /// A footnote acdc's model does not hold: its label as a term, where it is written.
    fn footnote(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let (labels, body): (Vec<_>, Vec<_>) = self.kids(id).into_iter().partition(|&child| self.kind(child) == NodeKind::Label);
        let label: String = labels.iter().map(|&label| self.text_of(label)).collect();
        let place = self.place_of(id);
        let mut term = DescriptionListTerm::new(vec![self.label(&format!("[{label}]"), place.clone())], "::", self.at(place.clone()));
        term.set_anchors(self.list(id, "ids").iter().map(|name| self.anchor(name, place.clone())));
        let item = self.described(id, term, &body, frame)?;
        Ok(Block::DescriptionList(DescriptionList::new(vec![item], self.at(place))).into())
    }

    /// A literal block's text, and where the block stands; none with line numbers, which are not
    /// written.
    fn listing(&self, id: NodeId, frame: Frame) -> Option<(Inlines<'a>, Range<usize>, BlockMetadata<'a>)> {
        let kids = self.kids(id);
        let span = self.span(id)?;
        let mut at = self.place_of(id)?;
        if kids.iter().any(|&child| self.kind(child) == NodeKind::Inline && self.span(child).is_some_and(|at| at == span)) {
            return None;
        }
        let run = Run { verbatim: true, ..self.run(id, frame) };
        let content = match kids.as_slice() {
            // The place of a `parsed-literal`'s text is its own.
            &[only] if self.kind(only) == NodeKind::Text && self.span(only).is_some_and(|at| at == span) => {
                let text = self.text_of(only);
                let pieces = self.block_lines(id, &text, &span, run.column);
                // A first line deeper than the next one shows blanks, which are its own.
                if let Some(first) = pieces.as_ref().and_then(|pieces| pieces.first()) {
                    at.start = at.start.min(first.at.start);
                }
                self.nodes(&text, pieces, Some(span), &run)
            }
            _ => self.inlines(id, &run),
        };
        let mut metadata = self.metadata(id);
        // Sphinx names one for every block: `default` where the document names none.
        let named = self.word(id, "language").filter(|&language| !matches!(language, "default" | "none"));
        // The one an `include` reads its file as.
        let read_as = || match self.list(id, "classes") {
            [code, language, ..] if code == "code" => Some(language.as_str()),
            _ => None,
        };
        if let Some(language) = named.or_else(read_as) {
            metadata = metadata.with_style(Some("source"));
            metadata.attributes.set("language".into(), AttributeValue::String(language.to_owned().into()));
        }
        Some((content, at, metadata))
    }

    fn quote(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let (by, kids): (Vec<_>, Vec<_>) = self.kids(id).into_iter().partition(|&child| self.kind(child) == NodeKind::Attribution);
        let mut metadata = self.metadata(id);
        metadata.attribution = by.first().map(|&by| Attribution::new(self.inlines(by, &self.run(by, frame))));
        let Some(all) = self.extent(id) else { return Ok(Read::Source) };
        let blocks = self.body(&kids, all, &self.markup(id), frame)?;
        Ok(self.delimited(DelimitedBlockType::DelimitedQuote(blocks), "____", self.place_of(id), metadata)?.into())
    }

    fn image(&self, id: NodeId, to: Option<&'a str>) -> Result<Read<'a>, Error> {
        let source = Source::Name(self.text.keep(self.word(id, "uri").unwrap_or_default()));
        let mut image = Image::new(source, self.at(self.span(id).map(|at| self.trimmed(at))));
        image.set_alt(self.alt(id, &Run::default()));
        let mut attributes = ElementAttributes::default();
        if let Some(to) = to {
            attributes.set("link".into(), AttributeValue::String(to.into()));
        }
        let mut metadata = self.metadata(id).with_attributes(attributes)?;
        metadata.caption = Some(Caption::Unnumbered);
        Ok(Block::Image(image.with_metadata(metadata)?).into())
    }

    fn table(&self, id: NodeId, frame: Frame) -> Result<Read<'a>, Error> {
        let Some(start) = self.span(id).map(|at| at.start) else { return Ok(Read::Source) };
        let kids = self.kids(id);
        let outer = self.lost.replace(false);
        let referred = self.referred.borrow().clone();
        let (mut header, mut rows, mut stubs) = (None, Vec::new(), Vec::new());
        for part in kids.iter().filter(|&&child| self.kind(child) == NodeKind::Tgroup).flat_map(|&group| self.kids(group)) {
            let kind = self.kind(part);
            if kind == NodeKind::Colspec {
                stubs.push(self.number(part, "stub").is_some_and(|stub| stub > 0));
                continue;
            }
            let of_head = kind == NodeKind::Thead;
            let mut read = self.kids(part).into_iter().map(|row| self.row(row, start, if of_head { &[] } else { &stubs }, frame)).collect::<Result<Vec<_>, _>>()?.into_iter();
            if of_head {
                header = read.next();
            }
            rows.extend(read);
        }
        if self.lost.replace(outer) || self.hides_directive(id) {
            *self.referred.borrow_mut() = referred;
            return Ok(Read::Source);
        }
        let mut metadata = self.metadata(id);
        metadata.caption = Some(Caption::Unnumbered);
        let table = Table::new(rows, self.whole(id)).with_header(header);
        let mut block = DelimitedBlock::new(DelimitedBlockType::DelimitedTable(Box::new(table)), "|===", self.whole(id)).with_metadata(metadata)?;
        if let Some(&title) = kids.iter().find(|&&child| self.kind(child) == NodeKind::Title) {
            block.set_title(Title::new(self.inlines(title, &Run::default())));
        }
        Ok(Block::DelimitedBlock(block).into())
    }

    /// Whether a cell of the table `id` holds explicit markup that no block of it accounts for.
    fn hides_directive(&self, id: NodeId) -> bool {
        let (Some(all), [head, _]) = (self.extent(id), self.markup(id)) else { return true };
        let body = head.end.max(all.start)..all.end;
        self.slice(body.clone()).match_indices(".. ").map(|(at, _)| body.start + at).any(|at| {
            let opens = self.slice(body.start..at).ends_with([' ', '|', '\n']);
            opens && !self.laid.is_read_aside(at) && !self.accounts_for(id, at)
        })
    }

    /// Whether `byte` is own markup of a block inside `id`, or in one that holds no blocks.
    fn accounts_for(&self, id: NodeId, byte: usize) -> bool {
        self.tree.children(id).any(|child| {
            let kind = self.kind(child);
            if matches!(kind, NodeKind::Tgroup | NodeKind::Thead | NodeKind::Tbody | NodeKind::Row | NodeKind::Entry) {
                return self.accounts_for(child, byte);
            }
            // A column's place is all of the table.
            let within = kind != NodeKind::Colspec && self.extent(child).is_some_and(|at| at.contains(&byte));
            within && (!places::ends_with_its_blocks(kind) || self.markup(child).iter().any(|own| own.contains(&byte)) || self.accounts_for(child, byte))
        })
    }

    /// The row `id` of the table that starts at `table`.
    fn row(&self, id: NodeId, table: usize, stubs: &[bool], frame: Frame) -> Result<TableRow<'a>, Error> {
        let span = |entry, name| self.number(entry, name).and_then(|more| usize::try_from(more).ok()).unwrap_or_default() + 1;
        let read = |(column, entry): (usize, NodeId)| {
            let kids = self.kids(entry);
            let mut cell = TableCell::new(self.body(&kids, 0..0, &[], Frame { table: Some(table), ..frame })?);
            let at = self.extent(entry);
            let start = at.as_ref().map_or_default(|at| self.empty_at(at.start));
            cell.set_location(at.filter(|at| !at.is_empty()).map_or_else(|| start.clone(), |at| self.at(at)), start);
            cell.set_colspan(span(entry, "morecols"));
            cell.set_rowspan(span(entry, "morerows"));
            if stubs.get(column) == Some(&true) {
                cell.set_style(Some(ColumnStyle::Header));
            } else if kids.iter().any(|&child| self.kind(child) != NodeKind::Paragraph) {
                cell.set_style(Some(ColumnStyle::AsciiDoc));
            }
            Ok(cell)
        };
        Ok(TableRow::new(self.kids(id).into_iter().enumerate().map(read).collect::<Result<_, Error>>()?))
    }
}

/// A block's own id, and the others its text carries.
fn split_ids(ids: &[String]) -> (&[String], &[String]) {
    ids.split_at(ids.len().min(1))
}
