//! Blocks, and the source shown for what is not drawn.

use std::ops::Range;

use acdc_parser::{
    Admonition, AdmonitionVariant, AttributeValue, Attribution, Block, BlockMetadata, Caption, ColumnStyle, DelimitedBlock, DelimitedBlockType, DescriptionList, DescriptionListDefinition,
    DescriptionListItem, DescriptionListTerm, Document, ElementAttributes, FootnoteDefinition, Header, Image, InlineNode, ListItem, OrderedList, Paragraph, Raw, Section, Source, Substitution,
    Table, TableCell, TableRow, Title, UnorderedList,
};
use rstx::{NodeId, NodeKind};

use crate::inlines::{Inlines, Piece, Run};
use crate::{Error, Reader};

type Blocks<'a> = Vec<Block<'a>>;

/// Where a block stands among those that hold it.
#[derive(Clone, Copy)]
struct Frame {
    section: u8,
    list: u8,
    cell: bool,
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

/// Whether the blocks a node of `kind` holds are written inside it.
pub(crate) fn holds_blocks(kind: NodeKind) -> bool {
    variant(kind).is_some()
        || matches!(
            kind,
            NodeKind::Section
                | NodeKind::BulletList
                | NodeKind::EnumeratedList
                | NodeKind::ListItem
                | NodeKind::DefinitionList
                | NodeKind::DefinitionListItem
                | NodeKind::Definition
                | NodeKind::FieldList
                | NodeKind::Field
                | NodeKind::FieldBody
                | NodeKind::OptionList
                | NodeKind::OptionListItem
                | NodeKind::Description
                | NodeKind::LineBlock
                | NodeKind::BlockQuote
                | NodeKind::Admonition
                | NodeKind::Topic
                | NodeKind::Sidebar
                | NodeKind::Compound
                | NodeKind::Container
                | NodeKind::Figure
                | NodeKind::Legend
                | NodeKind::Footnote
                | NodeKind::Citation
        )
}

fn variant(kind: NodeKind) -> Option<AdmonitionVariant> {
    #[expect(clippy::wildcard_enum_match_arm, reason = "no other kind is an admonition of its own")]
    match kind {
        NodeKind::Note => Some(AdmonitionVariant::Note),
        NodeKind::Tip | NodeKind::Hint => Some(AdmonitionVariant::Tip),
        NodeKind::Important | NodeKind::Attention => Some(AdmonitionVariant::Important),
        NodeKind::Caution => Some(AdmonitionVariant::Caution),
        NodeKind::Danger | NodeKind::Error | NodeKind::Warning => Some(AdmonitionVariant::Warning),
        _ => None,
    }
}

impl<'a> Reader<'a, '_> {
    pub(crate) fn document(mut self) -> Result<Document<'a>, Error> {
        let document = self.page()?;
        let referred = self.referred.take();
        let held = self.notes.len();
        self.notes.retain(|_, (number, _)| referred.contains(number));
        // The page knows a note by the reference that carries its text: one without is drawn where
        // it is written.
        if self.notes.len() < held { self.page() } else { Ok(document) }
    }

    fn page(&self) -> Result<Document<'a>, Error> {
        let root = self.tree.root();
        let kids = self.kids(root);
        let run = Run::default();
        let mut document = Document::default();
        let title = |kind| kids.iter().copied().find(|&child| self.kind(child) == kind);
        if let Some(id) = title(NodeKind::Title) {
            let header = Header::new(Title::new(self.inlines(id, &run)), self.at(self.span(id))).with_metadata(self.metadata(root))?;
            document.set_header(Some(match title(NodeKind::Subtitle) {
                Some(id) => header.with_subtitle(Title::new([self.inlines(id, &run), self.anchors(self.list(id, "ids"), &self.span(id))].concat())),
                None => header,
            }));
        }
        let start = if self.source.starts_with('\u{feff}') { '\u{feff}'.len_utf8() } else { 0 };
        document.set_blocks(self.body(&kids, start..self.source.len(), Frame { section: 1, list: 1, cell: false })?);
        let mut notes: Vec<(u32, NodeId)> = self.notes.values().copied().collect();
        notes.sort_unstable();
        notes.dedup();
        document.set_footnotes(notes.into_iter().map(|(number, id)| FootnoteDefinition::new(self.note_text(id), number, self.at(self.trimmed(self.extent(id))))));
        document.set_location(self.at(self.trimmed(start..self.source.len())));
        Ok(document)
    }

    /// The blocks written in `region`. What is written there and no block covers is shown as it is.
    fn body(&self, kids: &[NodeId], region: Range<usize>, frame: Frame) -> Result<Blocks<'a>, Error> {
        if frame.cell {
            return self.cell_body(kids, frame);
        }
        let mut order = kids.to_vec();
        order.sort_by_key(|&child| self.extent(child).start);
        let mut out = Vec::new();
        let mut unread = Vec::new();
        let mut covered = region.start;
        for (index, &child) in order.iter().enumerate() {
            let mut extent = self.extent(child);
            if self.kind(child) == NodeKind::Section {
                // A section goes on to the next one.
                let next = order.iter().skip(index + 1).find(|&&next| self.kind(next) == NodeKind::Section && !self.is_messages(next));
                extent.end = next.map_or(region.end, |&next| self.extent(next).start);
            }
            let read = self.block(child, extent.clone(), frame)?;
            if matches!(read, Read::Source) {
                unread.push(child);
                continue;
            }
            if self.is_messages(child) {
                continue;
            }
            out.extend(self.unread(covered..extent.start, &unread, Some(child))?);
            unread.clear();
            covered = covered.max(extent.end);
            if let Read::Drawn(block) = read {
                out.push(*block);
            }
        }
        out.extend(self.unread(covered..region.end, &unread, None)?);
        Ok(out)
    }

    /// The blocks of a table cell. Its lines share the source with other cells, so what it does not
    /// draw cannot be shown alone: the whole table is shown as it is written.
    fn cell_body(&self, kids: &[NodeId], frame: Frame) -> Result<Blocks<'a>, Error> {
        let mut out = Vec::new();
        let (mut drawn, mut unread) = (Vec::new(), Vec::new());
        for &child in kids {
            match self.block(child, self.extent(child), frame)? {
                Read::Drawn(block) => {
                    drawn.push(self.extent(child));
                    out.push(*block);
                }
                Read::Silent => {}
                Read::Source => unread.push(child),
            }
        }
        let shown = |at: &Range<usize>| drawn.iter().any(|block| block.start < at.end && at.start < block.end);
        if unread.iter().any(|&child| self.kind(child) != NodeKind::SystemMessage || self.quoted(child).is_some_and(|quoted| !shown(&self.extent(quoted)))) {
            self.lost.set(true);
        }
        Ok(out)
    }

    /// The source of `gap` that no block covers, one literal block for each of `unread` in it.
    fn unread(&self, gap: Range<usize>, unread: &[NodeId], next: Option<NodeId>) -> Result<Blocks<'a>, Error> {
        let mut chunks: Vec<Range<usize>> = Vec::new();
        let (mut at, mut after_blank) = (gap.start, true);
        for line in self.slice(gap).split_inclusive('\n') {
            let here = at..at + line.trim_end().len();
            at += line.len();
            if line.trim().is_empty() {
                after_blank = true;
                continue;
            }
            let starts = after_blank && unread.iter().any(|&child| (here.start..here.end).contains(&self.extent(child).start));
            match chunks.last_mut() {
                Some(chunk) if !starts => chunk.end = here.end,
                _ => chunks.push(here),
            }
            after_blank = false;
        }
        if let Some(opener) = next.and_then(|next| self.opener(next))
            && let Some(chunk) = chunks.last_mut()
        {
            let line = self.line_start(chunk.end).max(chunk.start);
            if self.slice(line..chunk.end).trim() == opener {
                chunk.end = line;
            }
        }
        let ids = |chunk: &Range<usize>| unread.iter().copied().filter(|&child| self.kind(child) != NodeKind::SystemMessage && chunk.contains(&self.extent(child).start)).flat_map(|child| self.list(child, "ids")).cloned().collect::<Vec<_>>();
        chunks.into_iter().map(|chunk| self.trimmed_lines(chunk)).filter(|chunk| !chunk.is_empty()).map(|chunk| self.shown_source(chunk.clone(), &ids(&chunk))).collect()
    }

    fn trimmed_lines(&self, at: Range<usize>) -> Range<usize> {
        at.start..at.start + self.slice(at).trim_end().len()
    }

    /// The markup on the line before a block that is no part of the block's own place.
    fn opener(&self, id: NodeId) -> Option<String> {
        #[expect(clippy::wildcard_enum_match_arm, reason = "the others hold their whole markup")]
        match self.kind(id) {
            NodeKind::LiteralBlock => Some("::".to_owned()),
            NodeKind::BlockQuote => self.list(id, "classes").first().map(|class| format!(".. {class}::")),
            _ => None,
        }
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
        let nodes = self.nodes(&text, Some(pieces), at.clone(), &run);
        self.delimited(DelimitedBlockType::DelimitedLiteral(nodes), "....", at.clone(), self.named(ids, at))
    }

    /// Whether `id` is the section docutils itself adds for messages about references.
    fn is_messages(&self, id: NodeId) -> bool {
        self.kind(id) == NodeKind::Section
            && self.list(id, "classes").iter().any(|class| class == "system-messages")
            && self.tree.children(id).any(|title| self.kind(title) == NodeKind::Title && self.span(title) == self.span(self.tree.root()))
    }

    fn block(&self, id: NodeId, extent: Range<usize>, frame: Frame) -> Result<Read<'a>, Error> {
        let at = self.trimmed(extent.clone());
        let kids = self.kids(id);
        let kind = self.kind(id);
        #[expect(clippy::wildcard_enum_match_arm, reason = "every other kind shows its source")]
        Ok(match kind {
            NodeKind::Section if self.is_messages(id) => Read::Silent,
            NodeKind::Section => self.section(id, extent, frame)?.into(),
            // Titles are drawn by the section or document they name; docutils draws none of the others.
            NodeKind::Title | NodeKind::Subtitle | NodeKind::Comment | NodeKind::SubstitutionDefinition | NodeKind::Target => Read::Silent,
            NodeKind::Paragraph => {
                let (own, more) = split_ids(self.list(id, "ids"));
                let content = [self.anchors(more, &at), self.inlines(id, &self.run(id, frame))].concat();
                Block::Paragraph(Paragraph::new(content, self.at(at.clone())).with_metadata(self.named(own, at))?).into()
            }
            NodeKind::BulletList => {
                let items = self.items(&kids, "*", frame)?;
                Block::UnorderedList(UnorderedList::new(items, "*", self.at(at)).with_metadata(self.metadata(id))?).into()
            }
            NodeKind::EnumeratedList => {
                let mut attributes = ElementAttributes::default();
                if let Some(start) = self.number(id, "start") {
                    attributes.set("start".into(), AttributeValue::String(start.to_string().into()));
                }
                let style = self.word(id, "enumtype").map(|style| self.text.keep(style));
                let metadata = self.metadata(id).with_style(style).with_attributes(attributes)?;
                Block::OrderedList(OrderedList::new(self.items(&kids, ".", frame)?, ".", self.at(at)).with_metadata(metadata)?).into()
            }
            NodeKind::DefinitionList => {
                let items = kids.iter().map(|&item| self.definition(item, frame)).collect::<Result<_, _>>()?;
                Block::DescriptionList(DescriptionList::new(items, self.at(at)).with_metadata(self.metadata(id))?).into()
            }
            NodeKind::LiteralBlock => match self.listing(id, frame) {
                Some((content, metadata)) => self.delimited(DelimitedBlockType::DelimitedListing(content), "----", at, metadata)?.into(),
                None => Read::Source,
            },
            NodeKind::BlockQuote => self.quote(id, extent, frame)?.into(),
            NodeKind::Image => self.image(id, None)?.into(),
            NodeKind::Reference => match kids.as_slice() {
                &[image] if self.kind(image) == NodeKind::Image => self.image(image, self.target(id))?.into(),
                _ => Read::Source,
            },
            NodeKind::Table => self.table(id, at, frame)?,
            // The page lists it at its end.
            NodeKind::Footnote if self.list(id, "ids").iter().any(|name| self.notes.contains_key(name.as_str())) => Read::Silent,
            NodeKind::Footnote => self.footnote(id, extent, frame)?.into(),
            _ => match variant(kind) {
                Some(variant) => {
                    let blocks = self.body(&kids, self.inside(&kids, extent.end), frame)?;
                    let metadata = self.metadata(id).with_roles(vec![kind.name()]);
                    Block::Admonition(Admonition::new(variant, blocks, self.at(at)).with_metadata(metadata)?).into()
                }
                None => Read::Source,
            },
        })
    }

    /// From the first of `kids` to `end`: what comes before is the markup of the block they are in.
    fn inside(&self, kids: &[NodeId], end: usize) -> Range<usize> {
        kids.iter().map(|&child| self.extent(child).start).min().unwrap_or(end)..end
    }

    fn run(&self, id: NodeId, frame: Frame) -> Run {
        Run { column: frame.cell.then(|| self.column(self.span(id).start)), ..Run::default() }
    }

    fn metadata(&self, id: NodeId) -> BlockMetadata<'a> {
        self.named(self.list(id, "ids"), self.span(id))
    }

    fn named(&self, ids: &[String], at: Range<usize>) -> BlockMetadata<'a> {
        let mut anchors = ids.iter().map(|id| self.anchor(id, at.clone()));
        let mut metadata = BlockMetadata::new().with_id(anchors.next());
        metadata.anchors = anchors.collect();
        metadata
    }

    fn delimited(&self, inner: DelimitedBlockType<'a>, delimiter: &'a str, at: Range<usize>, metadata: BlockMetadata<'a>) -> Result<Block<'a>, Error> {
        Ok(Block::DelimitedBlock(DelimitedBlock::new(inner, delimiter, self.at(at)).with_metadata(metadata)?))
    }

    fn section(&self, id: NodeId, extent: Range<usize>, frame: Frame) -> Result<Block<'a>, Error> {
        let kids = self.kids(id);
        let title = kids.iter().copied().find(|&child| self.kind(child) == NodeKind::Title);
        let (own, more) = split_ids(self.list(id, "ids"));
        let place = title.map_or_else(|| self.span(id), |title| self.span(title));
        let mut heading = title.map_or_else(Vec::new, |title| self.inlines(title, &Run::default()));
        heading.extend(self.anchors(more, &place));
        let deeper = Frame { section: (frame.section + 1).min(5), ..frame };
        let blocks = self.body(&kids, extent, deeper)?;
        Ok(Block::Section(Section::new(Title::new(heading), frame.section, blocks, self.at(place.clone())).with_metadata(self.named(own, place))?))
    }

    fn items(&self, kids: &[NodeId], marker: &'a str, frame: Frame) -> Result<Vec<ListItem<'a>>, Error> {
        let read = |&id: &NodeId| {
            let extent = self.extent(id);
            let (principal, blocks) = self.item(&self.kids(id), extent.end, Frame { list: frame.list.saturating_add(1), ..frame })?;
            let mut item = ListItem::new(principal, frame.list, marker, self.at(self.trimmed(extent)));
            item.set_blocks(blocks);
            Ok(item)
        };
        kids.iter().map(read).collect()
    }

    /// An item's first paragraph as its own text, its other blocks after it, as acdc has them.
    fn item(&self, kids: &[NodeId], end: usize, frame: Frame) -> Result<(Inlines<'a>, Blocks<'a>), Error> {
        match kids.split_first() {
            Some((&first, rest)) if self.kind(first) == NodeKind::Paragraph && self.list(first, "ids").is_empty() => {
                let principal = self.inlines(first, &self.run(first, frame));
                Ok((principal, self.body(rest, self.extent(first).end..end, frame)?))
            }
            _ => Ok((Vec::new(), self.body(kids, self.inside(kids, end), frame)?)),
        }
    }

    fn definition(&self, id: NodeId, frame: Frame) -> Result<DescriptionListItem<'a>, Error> {
        let extent = self.extent(id);
        let kids = self.kids(id);
        let of = |kind| kids.iter().copied().filter(move |&child| self.kind(child) == kind);
        let line = of(NodeKind::Term).next().map_or_else(|| self.span(id), |term| self.span(term));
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
        term.set_anchors(ids.map(|name| self.anchor(name, line.clone())));
        let body: Vec<NodeId> = of(NodeKind::Definition).flat_map(|definition| self.kids(definition)).collect();
        self.described(term, &body, extent, frame)
    }

    fn described(&self, term: DescriptionListTerm<'a>, body: &[NodeId], extent: Range<usize>, frame: Frame) -> Result<DescriptionListItem<'a>, Error> {
        let at = self.at(self.trimmed(extent.clone()));
        let (principal, blocks) = self.item(body, extent.end, frame)?;
        let definition = DescriptionListDefinition::new((!principal.is_empty()).then_some(principal), blocks, at.clone());
        Ok(DescriptionListItem::new(vec![term], Some(definition), at))
    }

    /// A footnote acdc's model does not hold: its label as a term, where it is written.
    fn footnote(&self, id: NodeId, extent: Range<usize>, frame: Frame) -> Result<Block<'a>, Error> {
        let (labels, body): (Vec<_>, Vec<_>) = self.kids(id).into_iter().partition(|&child| self.kind(child) == NodeKind::Label);
        let label: String = labels.iter().map(|&label| self.text_of(label)).collect();
        let place = self.trimmed(extent.clone());
        let mut term = DescriptionListTerm::new(vec![self.label(&format!("[{label}]"), place.clone())], "::", self.at(place.clone()));
        term.set_anchors(self.list(id, "ids").iter().map(|name| self.anchor(name, place.clone())));
        let item = self.described(term, &body, extent, frame)?;
        Ok(Block::DescriptionList(DescriptionList::new(vec![item], self.at(place))))
    }

    /// A literal block's text; none with line numbers, which are not written.
    fn listing(&self, id: NodeId, frame: Frame) -> Option<(Inlines<'a>, BlockMetadata<'a>)> {
        let kids = self.kids(id);
        let span = self.span(id);
        if kids.iter().any(|&child| self.kind(child) == NodeKind::Inline && self.span(child) == span) {
            return None;
        }
        let run = Run { verbatim: true, ..self.run(id, frame) };
        let content = match kids.as_slice() {
            &[only] if self.kind(only) == NodeKind::Text => {
                let text = self.text_of(only);
                self.nodes(&text, self.block_lines(&text, &span, run.column), span, &run)
            }
            _ => self.inlines(id, &run),
        };
        let mut metadata = self.metadata(id);
        if let [code, language, ..] = self.list(id, "classes")
            && code == "code"
        {
            metadata = metadata.with_style(Some("source"));
            metadata.attributes.set("language".into(), AttributeValue::String(language.clone().into()));
        }
        Some((content, metadata))
    }

    fn quote(&self, id: NodeId, extent: Range<usize>, frame: Frame) -> Result<Block<'a>, Error> {
        let (by, kids): (Vec<_>, Vec<_>) = self.kids(id).into_iter().partition(|&child| self.kind(child) == NodeKind::Attribution);
        let end = by.first().map_or(extent.end, |&by| self.line_start(self.span(by).start));
        let mut metadata = self.metadata(id);
        metadata.attribution = by.first().map(|&by| Attribution::new(self.inlines(by, &self.run(by, frame))));
        let blocks = self.body(&kids, self.inside(&kids, end), frame)?;
        self.delimited(DelimitedBlockType::DelimitedQuote(blocks), "____", self.trimmed(extent), metadata)
    }

    fn image(&self, id: NodeId, to: Option<&'a str>) -> Result<Block<'a>, Error> {
        let source = Source::Name(self.text.keep(self.word(id, "uri").unwrap_or_default()));
        let mut image = Image::new(source, self.at(self.trimmed(self.span(id))));
        image.set_alt(self.alt(id));
        let mut attributes = ElementAttributes::default();
        if let Some(to) = to {
            attributes.set("link".into(), AttributeValue::String(to.into()));
        }
        let mut metadata = self.metadata(id).with_attributes(attributes)?;
        metadata.caption = Some(Caption::Unnumbered);
        Ok(Block::Image(image.with_metadata(metadata)?))
    }

    fn table(&self, id: NodeId, at: Range<usize>, frame: Frame) -> Result<Read<'a>, Error> {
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
            let mut read = self.kids(part).into_iter().map(|row| self.row(row, if of_head { &[] } else { &stubs }, frame)).collect::<Result<Vec<_>, _>>()?.into_iter();
            if of_head {
                header = read.next();
            }
            rows.extend(read);
        }
        if self.lost.replace(outer) {
            *self.referred.borrow_mut() = referred;
            return Ok(Read::Source);
        }
        let mut metadata = self.metadata(id);
        metadata.caption = Some(Caption::Unnumbered);
        let table = Table::new(rows, self.at(at.clone())).with_header(header);
        let mut block = DelimitedBlock::new(DelimitedBlockType::DelimitedTable(Box::new(table)), "|===", self.at(at)).with_metadata(metadata)?;
        if let Some(&title) = kids.iter().find(|&&child| self.kind(child) == NodeKind::Title) {
            block.set_title(Title::new(self.inlines(title, &Run::default())));
        }
        Ok(Block::DelimitedBlock(block).into())
    }

    fn row(&self, id: NodeId, stubs: &[bool], frame: Frame) -> Result<TableRow<'a>, Error> {
        let span = |entry, name| self.number(entry, name).and_then(|more| usize::try_from(more).ok()).unwrap_or_default() + 1;
        let read = |(column, entry): (usize, NodeId)| {
            let kids = self.kids(entry);
            let mut cell = TableCell::new(self.body(&kids, 0..0, Frame { cell: true, ..frame })?);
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
