//! Inline markup, and the bytes that spell each text.

use std::iter::successors;
use std::ops::Range;

use acdc_parser::{
    Bold, ContentAttribute, Footnote, FormattingForm, InlineImage, InlineMacro, InlineNode, Italic, Link, Location, Monospace, Raw, Source, SourceUrl, Substitution, Verbatim,
};
use rstx::{NodeId, NodeKind};

use crate::Reader;

pub(crate) type Inlines<'a> = Vec<InlineNode<'a>>;

/// How a run of inline nodes is read.
#[derive(Clone, Default)]
pub(crate) struct Run {
    /// Where all of it stands: at the reference a substitution fills.
    pub(crate) stands: Option<Range<usize>>,
    /// Where a text that only knows its parent's place is looked for.
    pub(crate) within: Option<Range<usize>>,
    /// In a table cell, the display column its lines start at.
    pub(crate) column: Option<usize>,
    pub(crate) verbatim: bool,
    /// In a footnote's text, whose references carry no text of their own.
    pub(crate) note: bool,
}

/// Part of a text beside the bytes that spell it.
pub(crate) struct Piece {
    text: Range<usize>,
    at: Range<usize>,
}

/// The line break at or after the start of `text`: its last character, and where the next line starts.
fn line_break(text: &str) -> Option<(Range<usize>, usize)> {
    let (at, c) = text.char_indices().find(|(_, c)| matches!(c, '\n' | '\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'))?;
    let at = at + usize::from(c == '\r' && text.get(at + 1..).is_some_and(|rest| rest.starts_with('\n')));
    Some((at..at + c.len_utf8(), at + c.len_utf8()))
}

/// The bytes of the markup before the text of an inline of `kind` written as `markup`.
fn opening(kind: NodeKind, markup: &str) -> usize {
    if markup.starts_with(':') {
        return markup.find('`').map_or(0, |at| at + 1);
    }
    #[expect(clippy::wildcard_enum_match_arm, reason = "the others share the marks below")]
    let mark = match kind {
        NodeKind::Strong => "**",
        NodeKind::Emphasis => "*",
        NodeKind::Literal => "``",
        _ => "_`",
    };
    [mark, "`", "|"].iter().find(|mark| markup.starts_with(**mark)).map_or(0, |mark| mark.len())
}

/// What stands between the backticks of the role written as `markup`, before or after its name.
fn role_content(markup: &str) -> Option<Range<usize>> {
    let (first, last) = (markup.find('`')?, markup.rfind('`')?);
    let role = first > 1 && markup.starts_with(':') && markup.ends_with('`') || first == 0 && markup.ends_with(':') && last + 1 < markup.len();
    (role && first < last).then_some(first + 1..last)
}

fn link<'a>(to: &'a str, text: Inlines<'a>, at: Location) -> InlineNode<'a> {
    InlineNode::Macro(InlineMacro::Link(Box::new(Link::new(Source::Url(SourceUrl::new(to)), at).with_text(text))))
}

impl<'a> Reader<'a, '_> {
    pub(crate) fn inlines(&self, id: NodeId, run: &Run) -> Inlines<'a> {
        let kids = self.kids(id);
        let own = self.span(id);
        let filled = |child: NodeId| run.stands.is_none() && self.substituted(&self.span(child)) && !self.substituted(&own);
        let mut out = Vec::new();
        let mut before = own.start;
        for (index, &child) in kids.iter().enumerate() {
            if filled(child) {
                let after = kids.iter().skip(index).find(|&&next| !filled(next)).map_or(own.end, |&next| self.span(next).start);
                let run = Run { stands: Some(self.reference_in(before..after)), ..run.clone() };
                out.extend(self.inline(child, &run));
            } else {
                before = self.span(child).end;
                out.extend(self.inline(child, run));
            }
        }
        out
    }

    /// Whether `at` is written in a substitution's definition.
    fn substituted(&self, at: &Range<usize>) -> bool {
        self.substitutions.iter().any(|definition| definition.start <= at.start && at.end <= definition.end)
    }

    /// The `|name|` in `at`.
    fn reference_in(&self, at: Range<usize>) -> Range<usize> {
        let text = self.slice(at.clone());
        match (text.find('|'), text.rfind('|')) {
            (Some(first), Some(last)) if first < last => at.start + first..at.start + last + 1,
            _ => self.trimmed(at),
        }
    }

    fn inline(&self, id: NodeId, run: &Run) -> Inlines<'a> {
        let place = run.stands.clone().unwrap_or_else(|| self.span(id));
        let at = self.at(place.clone());
        let form = FormattingForm::Unconstrained;
        #[expect(clippy::wildcard_enum_match_arm, reason = "every other kind shows its source")]
        let node = match self.kind(id) {
            NodeKind::Text => return self.words(id, run),
            NodeKind::Emphasis => InlineNode::ItalicText(Italic::new(self.inlines(id, run), form, at)),
            NodeKind::Strong => InlineNode::BoldText(Bold::new(self.inlines(id, run), form, at)),
            NodeKind::Literal => InlineNode::MonospaceText(Monospace::new(self.inlines(id, run), form, at)),
            NodeKind::LiteralStrong => InlineNode::MonospaceText(Monospace::new(vec![InlineNode::BoldText(Bold::new(self.inlines(id, run), form.clone(), at.clone()))], form, at)),
            NodeKind::LiteralEmphasis => InlineNode::MonospaceText(Monospace::new(vec![InlineNode::ItalicText(Italic::new(self.inlines(id, run), form.clone(), at.clone()))], form, at)),
            // The text of a cross-reference: `ref`, `doc`, `term`, `download`.
            NodeKind::DownloadReference => return self.inlines(id, run),
            NodeKind::Inline if self.has_class(id, |class| class == "xref" || class == "std") => return self.inlines(id, run),
            NodeKind::Inline if self.is_label(id) => return self.nodes(&self.text_of(id), None, self.note_head(id), run),
            // What a role enters in the index: its text stands beside it.
            NodeKind::Index => return Vec::new(),
            NodeKind::Reference => match self.target(id) {
                Some(to) => link(to, self.inlines(id, run), at),
                None => return self.inlines(id, run),
            },
            NodeKind::FootnoteReference => return self.footnote_reference(id, run, place),
            NodeKind::Image => InlineNode::Macro(InlineMacro::Image(Box::new(self.inline_image(id, at, run)))),
            NodeKind::Target if self.slice(self.span(id)).starts_with(':') => return Vec::new(),
            NodeKind::Target => {
                let mut out = self.anchors(self.list(id, "ids"), &place);
                out.extend(self.inlines(id, run));
                return out;
            }
            // No role holds blanks alone: `target-notes` made it, between a link and its note.
            NodeKind::Inline if self.text_of(id).trim().is_empty() => return self.inlines(id, run),
            // Messages stand beside the markup they are about; a generated number is not written.
            NodeKind::SystemMessage | NodeKind::Comment | NodeKind::SubstitutionDefinition | NodeKind::Generated => return Vec::new(),
            _ if self.included(&self.span(id)).is_some() => return self.nodes(&self.text_of(id), None, place, run),
            _ => return self.written(self.span(id), run),
        };
        vec![node]
    }

    pub(crate) fn anchors(&self, ids: &[String], place: &Range<usize>) -> Inlines<'a> {
        ids.iter().map(|id| InlineNode::InlineAnchor(self.anchor(id, place.clone()))).collect()
    }

    fn inline_image(&self, id: NodeId, at: Location, run: &Run) -> InlineImage<'a> {
        let mut image = InlineImage::new(Source::Name(self.text.keep(self.word(id, "uri").unwrap_or_default())), at);
        image.set_alt(self.alt(id, run));
        image
    }

    pub(crate) fn alt(&self, id: NodeId, run: &Run) -> Option<ContentAttribute<'a>> {
        let alt = self.word(id, "alt")?;
        let span = self.span(id);
        let option = self.slice(span.clone()).find(":alt:").map_or(span.start, |at| span.start + at + ":alt:".len());
        let first = self.first_line(alt, &(option..span.end), true);
        Some(ContentAttribute::new(self.nodes(alt, first.and_then(|first| self.lines_from(alt, first, None, true)), span, run)))
    }

    fn footnote_reference(&self, id: NodeId, run: &Run, place: Range<usize>) -> Inlines<'a> {
        let at = self.at(place.clone());
        let Some(to) = self.word(id, "refid") else { return self.written(place, run) };
        let Some(&(number, note)) = self.notes.get(to) else {
            let label = format!("[{}]", self.text_of(id));
            let mut out = self.anchors(self.list(id, "ids"), &place);
            out.push(link(self.text.keep(&format!("#{to}")), vec![self.label(&label, place)], at));
            return out;
        };
        let first = !run.note && !self.referred.borrow().iter().any(|&(met, _)| met == number);
        if first {
            self.referred.borrow_mut().push((number, place));
        }
        let footnote = if first { Footnote::new(self.note_text(note), number, at) } else { Footnote::reference(None, number, at) };
        vec![InlineNode::Macro(InlineMacro::Footnote(footnote))]
    }

    /// The text of a footnote acdc's model holds.
    pub(crate) fn note_text(&self, id: NodeId) -> Inlines<'a> {
        let run = Run { note: true, ..Run::default() };
        self.kids(id).into_iter().filter(|&child| self.kind(child) == NodeKind::Paragraph).flat_map(|body| self.inlines(body, &run)).collect()
    }

    /// A footnote's `[label]`, at the brackets first written in `at`.
    pub(crate) fn label(&self, label: &str, at: Range<usize>) -> InlineNode<'a> {
        let text = self.slice(at.clone());
        let brackets = text.find('[').and_then(|open| Some(at.start + open..at.start + open + text.get(open..)?.find(']')? + 1));
        InlineNode::RawText(Raw::new(self.text.keep(label), vec![Substitution::SpecialChars], self.at(brackets.unwrap_or(at))))
    }

    /// The source `at`, as text.
    fn written(&self, at: Range<usize>, run: &Run) -> Inlines<'a> {
        let text = self.slice(at.clone());
        if run.column.is_some() && text.contains('\n') {
            // Its lines are its neighbours' too.
            self.lost.set(true);
        }
        let whole = Piece { text: 0..text.len(), at: at.clone() };
        self.nodes(text, Some(vec![whole]), at, run)
    }

    fn words(&self, id: NodeId, run: &Run) -> Inlines<'a> {
        let node = self.tree.get(id);
        let text = node.and_then(rstx::Node::text).unwrap_or_default();
        let span = self.span(id);
        if run.stands.is_some() {
            return self.nodes(text, None, span, run);
        }
        let written = self.slice(span.clone());
        if text.is_empty() {
            // `|version|`, which only a `conf.py` tells.
            return if written.starts_with('|') { self.written(span, run) } else { Vec::new() };
        }
        if let Some(content) = role_content(written).filter(|_| written != text) {
            let content = span.start + content.start..span.start + content.end;
            return self.nodes(text, self.in_role(id, text, &content, run), span, run);
        }
        let parent = node.and_then(rstx::Node::parent);
        let kind = parent.map_or(NodeKind::Generic, |parent| self.kind(parent));
        let shared = parent.is_some_and(|parent| self.span(parent) == span);
        let within = match &run.within {
            Some(within) if shared => within.clone(),
            _ if shared && !matches!(kind, NodeKind::Paragraph | NodeKind::Problematic) => span.start + opening(kind, self.slice(span.clone()))..span.end,
            // rstx looks for the first text of a version note from the directive's name on.
            _ => match parent.and_then(|parent| self.tree.children(parent).next()).filter(|&first| self.is_label(first)) {
                Some(label) => span.start.max(self.note_head(label).end).min(span.end)..span.end,
                None => span.clone(),
            },
        };
        let escapes = !matches!(kind, NodeKind::Literal | NodeKind::Problematic);
        let pieces = |escapes| {
            let first = self.first_line(text, &within, escapes)?;
            self.lines_from(text, first, run.column, escapes)
        };
        self.nodes(text, pieces(escapes).or_else(|| pieces(false)), span, run)
    }

    fn has_class(&self, id: NodeId, wanted: impl Fn(&str) -> bool) -> bool {
        self.list(id, "classes").iter().any(|class| wanted(class))
    }

    /// Whether `id` is the "Added in version …:" that rstx writes before the text of such a note.
    pub(crate) fn is_label(&self, id: NodeId) -> bool {
        self.kind(id) == NodeKind::Inline && self.has_class(id, |class| class == "versionmodified")
    }

    /// The directive and version of the note the label `id` opens.
    fn note_head(&self, id: NodeId) -> Range<usize> {
        let note = successors(Some(id), |&id| self.tree.get(id)?.parent()).find(|&id| self.kind(id) == NodeKind::VersionModified);
        note.map_or_else(|| self.span(id), |note| self.markup(note)[0].clone())
    }

    /// Where `text`, the node `id`, is written in `content`, what stands between its role's
    /// backticks. rstx gives every text of a role the place of all of it.
    fn in_role(&self, id: NodeId, text: &str, content: &Range<usize>, run: &Run) -> Option<Vec<Piece>> {
        let span = self.span(id);
        let same = |&id: &NodeId| self.span(id) == span;
        let outer = successors(Some(id), |&id| self.tree.get(id)?.parent()).take_while(same).last()?;
        let first = successors(Some(outer), |&id| self.tree.get(id)?.prev_sibling()).take_while(same).last()?;
        let mut texts = Vec::new();
        successors(Some(first), |&id| self.tree.get(id)?.next_sibling()).take_while(same).for_each(|part| self.texts(part, &mut texts));
        if texts.len() == 1 {
            // Its title, or the end of its target, to which a function's role adds `()`.
            let written = self.slice(content.clone());
            let own = text.strip_suffix("()").filter(|_| !written.ends_with("()")).unwrap_or(text);
            let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
            let title = |at: &Range<usize>| !word(self.slice(at.end..content.end).chars().next());
            let target = |at: &Range<usize>| at.end == content.end && !word(self.slice(content.start..at.start).chars().next_back());
            let read = |at: usize, whole: &dyn Fn(&Range<usize>) -> bool| {
                let pieces = self.lines_from(own, self.spell(own.split('\n').next()?, at, true)?, run.column, true)?;
                Some(pieces).filter(|pieces| pieces.last().is_some_and(|last| last.at.end <= content.end && whole(&(at..last.at.end))))
            };
            let mut pieces = read(content.start, &title).or_else(|| read(content.end.checked_sub(own.len())?, &target))?;
            if own.len() < text.len() {
                pieces.push(Piece::new(own.len()..text.len(), content.end..content.end + 1));
            }
            return Some(pieces);
        }
        // `kbd`, `samp`, `file`: each after the one before it.
        let mut at = content.start;
        for part in texts {
            let text = self.text_of(part);
            let pieces = self.lines_from(&text, self.first_line(&text, &(at..content.end), true)?, run.column, true)?;
            at = pieces.last()?.at.end;
            if part == id {
                return Some(pieces);
            }
        }
        None
    }

    fn texts(&self, id: NodeId, out: &mut Vec<NodeId>) {
        if self.kind(id) == NodeKind::Text && !self.text_of(id).is_empty() {
            out.push(id);
        }
        self.tree.children(id).for_each(|child| self.texts(child, out));
    }

    /// The nodes of `text`; without pieces it stands at `whole`.
    pub(crate) fn nodes(&self, text: &str, pieces: Option<Vec<Piece>>, whole: Range<usize>, run: &Run) -> Inlines<'a> {
        let pieces = match (&run.stands, pieces) {
            (Some(stands), _) => vec![Piece { text: 0..text.len(), at: stands.clone() }],
            (None, Some(pieces)) if self.included(&whole).is_none() => pieces,
            (None, _) => vec![Piece { text: 0..text.len(), at: whole }],
        };
        let mut joined: Vec<Piece> = Vec::new();
        let spelled = |piece: &Piece| text.get(piece.text.clone()) == Some(self.slice(piece.at.clone()));
        for piece in pieces.into_iter().filter(|piece| !piece.text.is_empty()) {
            match joined.last_mut() {
                Some(last) if last.at.end == piece.at.start && spelled(last) && spelled(&piece) => {
                    last.text.end = piece.text.end;
                    last.at.end = piece.at.end;
                }
                _ => joined.push(piece),
            }
        }
        joined
            .into_iter()
            .map(|piece| {
                let (text, at) = (self.text.keep(text.get(piece.text).unwrap_or_default()), self.at(piece.at));
                if run.verbatim { InlineNode::VerbatimText(Verbatim::new(text, at)) } else { InlineNode::RawText(Raw::new(text, vec![Substitution::SpecialChars], at)) }
            })
            .collect()
    }

    /// Where the first line of `text` is written in `within`.
    fn first_line(&self, text: &str, within: &Range<usize>, escapes: bool) -> Option<Vec<Piece>> {
        let line = text.split('\n').next().filter(|line| !line.is_empty());
        let Some(line) = line else { return Some(vec![Piece::new(0..0, within.start..within.start)]) };
        self.scan(line, within, escapes)
    }

    /// The first bytes in `within` that spell `line`.
    fn scan(&self, line: &str, within: &Range<usize>, escapes: bool) -> Option<Vec<Piece>> {
        self.slice(within.clone()).char_indices().find_map(|(at, _)| self.spell(line, within.start + at, escapes))
    }

    /// The bytes from `at` on that spell `line`, cut where they do not: a tab is a piece beside the
    /// blanks it was read as, an escape its character, an escaped blank in no piece.
    fn spell(&self, line: &str, at: usize, escapes: bool) -> Option<Vec<Piece>> {
        let mut rest = self.source.get(at..)?;
        let here = |rest: &str| self.source.len() - rest.len();
        let mut pieces: Vec<Piece> = Vec::new();
        let (mut tab, mut cut) = (false, true);
        for (index, c) in line.char_indices() {
            let text = index..index + c.len_utf8();
            loop {
                let mut chars = rest.chars();
                let Some(next) = chars.next() else {
                    if tab && c == ' ' {
                        pieces.last_mut()?.text.end = text.end;
                        break;
                    }
                    return None;
                };
                let mut start = here(rest);
                if escapes && next == '\\' {
                    let after = chars.as_str();
                    let character = chars.next()?;
                    if character.is_whitespace() {
                        rest = line_break(after).filter(|(end, _)| end.start <= 1).map_or(chars.as_str(), |(_, next)| after.get(next..).unwrap_or_default().trim_start_matches([' ', '\t']));
                        cut = true;
                        continue;
                    }
                    if character != c {
                        return None;
                    }
                    start = here(after);
                } else if c == ' ' && matches!(next, '\t' | '\x0b' | '\x0c') {
                    cut = true;
                } else if next != c {
                    if c == ' ' && tab {
                        pieces.last_mut()?.text.end = text.end;
                        break;
                    }
                    return None;
                }
                rest = chars.as_str();
                match pieces.last_mut() {
                    Some(last) if !cut => {
                        last.text.end = text.end;
                        last.at.end = here(rest);
                    }
                    _ => pieces.push(Piece::new(text, start..here(rest))),
                }
                tab = next == '\t';
                cut = c == ' ' && next != ' ';
                break;
            }
        }
        Some(pieces).filter(|pieces| !pieces.is_empty())
    }

    /// The pieces of `text`, whose first line is written as `first` and each other line on the next
    /// one of the source.
    pub(crate) fn lines_from(&self, text: &str, first: Vec<Piece>, column: Option<usize>, escapes: bool) -> Option<Vec<Piece>> {
        let mut pieces = Vec::new();
        let (mut from, mut at) = (0, first.last()?.at.end);
        let mut first = Some(first);
        for (index, line) in text.split('\n').enumerate() {
            if index == 0 {
                pieces.extend(first.take()?);
            } else {
                let (end, next) = line_break(self.source.get(at..)?)?;
                pieces.push(Piece { text: from - 1..from, at: at + end.start..at + end.end });
                at += next;
                if !line.is_empty() {
                    let found = self.next_line(line, from, at, column, escapes)?;
                    at = found.last()?.at.end;
                    pieces.extend(found);
                }
            }
            from += line.len() + 1;
        }
        Some(pieces)
    }

    /// Where `line`, the text from `from` on, is written on the source line that starts at `at`.
    fn next_line(&self, line: &str, from: usize, at: usize, column: Option<usize>, escapes: bool) -> Option<Vec<Piece>> {
        let source = self.source.get(at..)?;
        let end = at + line_break(source).map_or(source.len(), |(end, _)| end.start);
        let blank = self.slice(at..end).len() - self.slice(at..end).trim_start().len();
        let body = line.trim_start_matches(' ');
        let lead = line.len() - body.len();
        let text = from..from + line.len();
        if body.is_empty() {
            return Some(vec![Piece { text, at: at + blank.saturating_sub(lead)..at + blank }]);
        }
        let found = match column {
            Some(column) => {
                let edge = |column| self.at_column(at..end, column);
                self.spell(body, edge(column + lead), escapes).or_else(|| self.scan(body, &(edge(column)..end), escapes))
            }
            None => self.spell(body, at + blank, escapes),
        };
        let found = found.or_else(|| self.scan(body, &(at..end), escapes))?;
        let opens = found.first()?.at.start;
        let start = opens.saturating_sub(lead).max(at);
        let blanks = self.slice(at..opens);
        let blanks = if self.slice(start..opens) == line.get(..lead)? { start } else { opens - (blanks.len() - blanks.trim_end().len()) };
        let body = found.into_iter().map(|piece| Piece::new(from + lead + piece.text.start..from + lead + piece.text.end, piece.at));
        Some([Piece::new(from..from + lead, blanks..opens)].into_iter().chain(body).collect())
    }

    /// The pieces of a literal block's text, the last lines of `at`.
    pub(crate) fn block_lines(&self, text: &str, at: &Range<usize>, column: Option<usize>) -> Option<Vec<Piece>> {
        let written = self.trimmed(at.clone());
        let last = self.line_of(written.end.saturating_sub(1));
        let line = self.lines.get((last + 1).checked_sub(text.split('\n').count())?)?;
        let first = text.split('\n').next()?;
        let mut pieces = self.next_line(first, 0, line.start, column, false)?;
        let mut rest = self.lines_from(text, vec![Piece::new(0..0, 0..pieces.last()?.at.end)], column, false)?;
        rest.remove(0);
        pieces.append(&mut rest);
        Some(pieces)
    }

    /// The display column of `byte`.
    pub(crate) fn column(&self, byte: usize) -> usize {
        rstx::column_width(self.slice(self.line_start(byte)..byte))
    }

    /// The byte of `line` at display column `column`.
    pub(crate) fn at_column(&self, line: Range<usize>, column: usize) -> usize {
        let mut width = 0;
        let passed = self.slice(line.clone()).char_indices().find(|&(_, c)| {
            let here = width;
            width += rstx::column_width(c.encode_utf8(&mut [0; 4]));
            here >= column
        });
        passed.map_or(line.end, |(at, _)| line.start + at)
    }
}

impl Piece {
    pub(crate) fn new(text: Range<usize>, at: Range<usize>) -> Self {
        Self { text, at }
    }
}
