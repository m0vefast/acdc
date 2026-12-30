//! Inline markup, and the bytes that spell each text.

use std::iter::successors;
use std::ops::Range;

use acdc_parser::{
    Bold, ContentAttribute, Footnote, FormattingForm, InlineImage, InlineMacro, InlineNode, Italic, Link, Location, Monospace, Raw, Source, SourceUrl, Substitution, Verbatim,
};
use rstx::{NodeId, NodeKind};

use crate::Reader;
use crate::tabs::is_break;

pub(crate) type Inlines<'a> = Vec<InlineNode<'a>>;

/// How a run of inline nodes is read.
#[derive(Clone, Default)]
pub(crate) struct Run {
    /// In what fills a substitution, all of which stands at the reference, `stands`.
    pub(crate) filled: bool,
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
    pub(crate) at: Range<usize>,
}

/// The line break at or after the start of `text`: its last character, and where the next line starts.
fn line_break(text: &str) -> Option<(Range<usize>, usize)> {
    let (at, c) = text.char_indices().find(|&(_, c)| is_break(c))?;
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
    if !(markup.starts_with(':') && markup.ends_with('`') || markup.starts_with('`') && markup.ends_with(':')) {
        return None;
    }
    let (first, last) = (markup.find('`')?, markup.rfind('`')?);
    let role = first > 1 || first == 0 && last + 1 < markup.len();
    (role && first < last).then_some(first + 1..last)
}

fn link<'a>(to: &'a str, text: Inlines<'a>, at: Location) -> InlineNode<'a> {
    InlineNode::Macro(InlineMacro::Link(Box::new(Link::new(Source::Url(SourceUrl::new(to)), at).with_text(text))))
}

impl<'a> Reader<'a, '_> {
    pub(crate) fn inlines(&self, id: NodeId, run: &Run) -> Inlines<'a> {
        let kids = self.kids(id);
        let own = self.span(id);
        let filled = |child: NodeId| !run.filled && self.substituted(self.span(child).as_ref()) && !self.substituted(own.as_ref());
        let mut out = Vec::new();
        let mut before = own.as_ref().map(|own| own.start);
        for (index, &child) in kids.iter().enumerate() {
            if filled(child) {
                let next = kids.iter().skip(index).find(|&&next| !filled(next));
                let after = next.map_or_else(|| own.as_ref().map(|own| own.end), |&next| self.span(next).map(|next| next.start));
                let stands = before.zip(after).map(|(before, after)| self.reference_in(before..after));
                out.extend(self.inline(child, &Run { filled: true, stands, ..run.clone() }));
            } else {
                before = self.span(child).map_or(before, |at| Some(at.end));
                out.extend(self.inline(child, run));
            }
        }
        out
    }

    /// Whether `at` is written in a substitution's definition.
    fn substituted(&self, at: Option<&Range<usize>>) -> bool {
        at.is_some_and(|at| self.substitutions.iter().any(|definition| definition.start <= at.start && at.end <= definition.end))
    }

    /// Where the inline `id` stands. Of the pieces of a role, `kbd`, `samp`, `file`, to all of which
    /// rstx gives the place of the role, each stands on its own texts.
    fn stands(&self, id: NodeId, run: &Run) -> Option<Range<usize>> {
        let span = self.span(id)?;
        let Some(content) = role_content(self.slice(span.clone())) else { return Some(span) };
        let content = span.start + content.start..span.start + content.end;
        let (mut own, all) = (Vec::new(), self.role_texts(id, &span));
        self.texts(id, &mut own);
        if own.len() == all.len() {
            return Some(span);
        }
        let written = |text: NodeId| {
            let pieces = self.in_role(text, &self.text_of(text), &all, &content, run)?;
            Some(pieces.first()?.at.start..pieces.last()?.at.end)
        };
        let texts = || match own.as_slice() {
            &[only] => written(only),
            &[first, .., last] => Some(written(first)?.start..written(last)?.end),
            [] => None,
        };
        Some(texts().unwrap_or(span))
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
        if self.kind(id) == NodeKind::Text {
            return self.words(id, run);
        }
        if self.shows_nothing(id, true) {
            return Vec::new();
        }
        let place = if run.filled { run.stands.clone() } else { self.stands(id, run) };
        let at = self.at(place.clone());
        let form = FormattingForm::Unconstrained;
        #[expect(clippy::wildcard_enum_match_arm, reason = "`shows_nothing` names every kind")]
        let node = match self.kind(id) {
            NodeKind::Emphasis => InlineNode::ItalicText(Italic::new(self.inlines(id, run), form, at)),
            NodeKind::Strong => InlineNode::BoldText(Bold::new(self.inlines(id, run), form, at)),
            NodeKind::Literal => InlineNode::MonospaceText(Monospace::new(self.inlines(id, run), form, at)),
            NodeKind::LiteralStrong => InlineNode::MonospaceText(Monospace::new(vec![InlineNode::BoldText(Bold::new(self.inlines(id, run), form.clone(), at.clone()))], form, at)),
            NodeKind::LiteralEmphasis => InlineNode::MonospaceText(Monospace::new(vec![InlineNode::ItalicText(Italic::new(self.inlines(id, run), form.clone(), at.clone()))], form, at)),
            // The text of a cross-reference: `ref`, `doc`, `term`, `download`.
            NodeKind::DownloadReference => return self.inlines(id, run),
            NodeKind::Inline if self.has_class(id, |class| class == "xref" || class == "std") => return self.inlines(id, run),
            NodeKind::Inline if self.is_label(id) => return self.nodes(&self.text_of(id), None, self.note_head(id), run),
            NodeKind::Reference => match self.target(id) {
                Some(to) => link(to, self.inlines(id, run), at),
                None => return self.inlines(id, run),
            },
            NodeKind::FootnoteReference => return self.footnote_reference(id, run, place),
            NodeKind::Image => InlineNode::Macro(InlineMacro::Image(Box::new(self.inline_image(id, at, run)))),
            NodeKind::Target => {
                let mut out = self.anchors(self.list(id, "ids"), place.as_ref());
                out.extend(self.inlines(id, run));
                return out;
            }
            // No role holds blanks alone: `target-notes` made it, between a link and its note.
            NodeKind::Inline if self.text_of(id).trim().is_empty() => return self.inlines(id, run),
            _ => match self.span(id) {
                Some(at) => return self.written(at, run),
                None => return self.nodes(&self.text_of(id), None, place, run),
            },
        };
        vec![node]
    }

    pub(crate) fn anchors(&self, ids: &[String], place: Option<&Range<usize>>) -> Inlines<'a> {
        ids.iter().map(|id| InlineNode::InlineAnchor(self.anchor(id, place.cloned()))).collect()
    }

    fn inline_image(&self, id: NodeId, at: Location, run: &Run) -> InlineImage<'a> {
        let mut image = InlineImage::new(Source::Name(self.text.keep(self.word(id, "uri").unwrap_or_default())), at);
        image.set_alt(self.alt(id, run));
        image
    }

    pub(crate) fn alt(&self, id: NodeId, run: &Run) -> Option<ContentAttribute<'a>> {
        let alt = self.word(id, "alt")?;
        let span = self.span(id);
        let pieces = |span: &Range<usize>| {
            let option = self.slice(span.clone()).find(":alt:").map_or(span.start, |at| span.start + at + ":alt:".len());
            self.lines_from(alt, self.first_line(alt, &(option..span.end), true)?, None, true)
        };
        Some(ContentAttribute::new(self.nodes(alt, span.as_ref().and_then(pieces), span, run)))
    }

    fn footnote_reference(&self, id: NodeId, run: &Run, place: Option<Range<usize>>) -> Inlines<'a> {
        let at = self.at(place.clone());
        let Some(to) = self.word(id, "refid") else {
            return match place {
                Some(place) => self.written(place, run),
                None => self.nodes(&format!("[{}]_", self.text_of(id)), None, None, run),
            };
        };
        let Some(&(number, note)) = self.notes.get(to) else {
            let label = format!("[{}]", self.text_of(id));
            let mut out = self.anchors(self.list(id, "ids"), place.as_ref());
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
    pub(crate) fn label(&self, label: &str, at: Option<Range<usize>>) -> InlineNode<'a> {
        let brackets = |at: &Range<usize>| {
            let text = self.slice(at.clone());
            let open = text.find('[')?;
            Some(at.start + open..at.start + open + text.get(open..)?.find(']')? + 1)
        };
        InlineNode::RawText(Raw::new(self.text.keep(label), vec![Substitution::SpecialChars], self.at(at.as_ref().and_then(brackets).or(at))))
    }

    /// The source `at`, as text: its tabs as the blanks docutils reads.
    fn written(&self, at: Range<usize>, run: &Run) -> Inlines<'a> {
        let source = self.slice(at.clone());
        if run.column.is_some() && source.contains('\n') {
            // Its lines are its neighbours' too.
            self.lost.set(true);
        }
        let (mut text, mut pieces) = (String::new(), Vec::new());
        for part in source.split_inclusive('\t') {
            let start = at.start + (part.as_ptr() as usize - source.as_ptr() as usize);
            let words = part.trim_end_matches('\t');
            pieces.push(Piece::new(text.len()..text.len() + words.len(), start..start + words.len()));
            text.push_str(words);
            if words.len() < part.len() {
                let tab = start + words.len();
                let blanks = self.laid.blanks(tab);
                pieces.push(Piece::new(text.len()..text.len() + blanks, tab..tab + 1));
                text.extend(std::iter::repeat_n(' ', blanks));
            }
        }
        self.nodes(&text, Some(pieces), Some(at), run)
    }

    fn words(&self, id: NodeId, run: &Run) -> Inlines<'a> {
        let node = self.tree.get(id);
        let text = node.and_then(rstx::Node::text).unwrap_or_default();
        let span = match self.span(id) {
            Some(span) if !run.filled => span,
            span => return self.nodes(text, None, span, run),
        };
        let written = self.slice(span.clone());
        if text.is_empty() {
            // `|version|`, which only a `conf.py` tells.
            return if written.starts_with('|') { self.written(span, run) } else { Vec::new() };
        }
        if let Some(content) = role_content(written).filter(|_| written != text) {
            let content = span.start + content.start..span.start + content.end;
            let texts = self.role_texts(id, &span);
            return self.nodes(text, self.in_role(id, text, &texts, &content, run), Some(span), run);
        }
        let parent = node.and_then(rstx::Node::parent);
        let kind = parent.map_or(NodeKind::Generic, |parent| self.kind(parent));
        let shared = parent.and_then(|parent| self.span(parent)).is_some_and(|parent| parent == span);
        let within = match &run.within {
            Some(within) if shared => within.clone(),
            _ if shared && !matches!(kind, NodeKind::Paragraph | NodeKind::Problematic) => span.start + opening(kind, self.slice(span.clone()))..span.end,
            // rstx looks for the first text of a version note from the directive's name on.
            _ => match parent.and_then(|parent| self.tree.children(parent).next()).filter(|&first| self.is_label(first)).and_then(|label| self.note_head(label)) {
                Some(head) => span.start.max(head.end).min(span.end)..span.end,
                None => span.clone(),
            },
        };
        let escapes = !matches!(kind, NodeKind::Literal | NodeKind::Problematic);
        let pieces = |escapes| {
            let first = self.first_line(text, &within, escapes)?;
            self.lines_from(text, first, run.column, escapes)
        };
        self.nodes(text, pieces(escapes).or_else(|| pieces(false)), Some(span), run)
    }

    fn has_class(&self, id: NodeId, wanted: impl Fn(&str) -> bool) -> bool {
        self.list(id, "classes").iter().any(|class| wanted(class))
    }

    /// Whether `id` is the "Added in version …:" that rstx writes before the text of such a note.
    pub(crate) fn is_label(&self, id: NodeId) -> bool {
        self.kind(id) == NodeKind::Inline && self.has_class(id, |class| class == "versionmodified")
    }

    /// The directive and version of the note the label `id` opens.
    fn note_head(&self, id: NodeId) -> Option<Range<usize>> {
        let note = successors(Some(id), |&id| self.tree.get(id)?.parent()).find(|&id| self.kind(id) == NodeKind::VersionModified);
        note.map_or_else(|| self.span(id), |note| Some(self.places.get(note)?.head.clone()))
    }

    /// The texts of the role written at `span`, which `id` is in.
    fn role_texts(&self, id: NodeId, span: &Range<usize>) -> Vec<NodeId> {
        let same = |&id: &NodeId| self.span(id).is_some_and(|at| at == *span);
        let outer = successors(Some(id), |&id| self.tree.get(id)?.parent()).take_while(same).last();
        let first = successors(outer, |&id| self.tree.get(id)?.prev_sibling()).take_while(same).last();
        let mut texts = Vec::new();
        successors(first, |&id| self.tree.get(id)?.next_sibling()).take_while(same).for_each(|part| self.texts(part, &mut texts));
        texts
    }

    /// Where `text`, the node `id`, is written in `content`, what stands between the backticks of
    /// its role, whose texts are `texts`. rstx gives every one of them the place of all of it.
    fn in_role(&self, id: NodeId, text: &str, texts: &[NodeId], content: &Range<usize>, run: &Run) -> Option<Vec<Piece>> {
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
        for &part in texts {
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

    /// The nodes of `text`; without pieces it stands at `whole`, the markup it is drawn for, and
    /// without that at acdc's unknown place.
    pub(crate) fn nodes(&self, text: &str, pieces: Option<Vec<Piece>>, whole: Option<Range<usize>>, run: &Run) -> Inlines<'a> {
        let node = |text: &str, at: Option<Range<usize>>| {
            let (text, at) = (self.text.keep(text), self.at(at));
            if run.verbatim { InlineNode::VerbatimText(Verbatim::new(text, at)) } else { InlineNode::RawText(Raw::new(text, vec![Substitution::SpecialChars], at)) }
        };
        let whole = if run.filled { run.stands.clone() } else { whole };
        let Some(pieces) = pieces.filter(|_| !run.filled) else {
            return Some(text).filter(|text| !text.is_empty()).map(|text| node(text, whole)).into_iter().collect();
        };
        let joined = joined(pieces, |piece| text.get(piece.text.clone()) == Some(self.slice(piece.at.clone())));
        joined.into_iter().map(|piece| node(text.get(piece.text).unwrap_or_default(), Some(piece.at))).collect()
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
        // The blanks still to come of the tab read last.
        let (mut owed, mut cut) = (0, true);
        for (index, c) in line.char_indices() {
            let text = index..index + c.len_utf8();
            if c == ' ' && owed > 0 {
                pieces.last_mut()?.text.end = text.end;
                owed -= 1;
                continue;
            }
            loop {
                let mut chars = rest.chars();
                let next = chars.next()?;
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
                owed = if next == '\t' { self.laid.blanks(start).saturating_sub(1) } else { 0 };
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
            return Some(vec![Piece { text, at: self.blanks_before(at + blank, lead) }]);
        }
        let found = match column {
            Some(column) => {
                let edge = |column| self.at_column(at..end, column);
                self.spell(body, edge(column + lead), escapes).or_else(|| self.scan(body, &(edge(column)..end), escapes))
            }
            None => self.spell(body, at + blank, escapes),
        };
        let found = found.or_else(|| self.scan(body, &(at..end), escapes))?;
        Some(self.indented(lead, found).map(|piece| Piece::new(from + piece.text.start..from + piece.text.end, piece.at)).collect())
    }

    /// The pieces of a line of `lead` blanks and what `body` is.
    fn indented(&self, lead: usize, body: Vec<Piece>) -> impl Iterator<Item = Piece> {
        let at = self.blanks_before(body.first().map_or(0, |first| first.at.start), lead);
        let blanks = self.spell(&" ".repeat(lead), at.start, false).unwrap_or_else(|| vec![Piece::new(0..lead, at)]);
        blanks.into_iter().chain(body.into_iter().map(move |piece| Piece::new(lead + piece.text.start..lead + piece.text.end, piece.at)))
    }

    /// The bytes just before `at` in its line that were read as `count` blanks, or as many as there are.
    fn blanks_before(&self, at: usize, count: usize) -> Range<usize> {
        let line = self.line_start(at);
        let (mut start, mut left) = (at, count);
        for (byte, _) in self.slice(line..at).char_indices().rev().take_while(|(_, c)| c.is_whitespace()) {
            if left == 0 {
                break;
            }
            start = line + byte;
            left = left.saturating_sub(self.laid.blanks(start));
        }
        start..at
    }

    /// The pieces of the text of the literal block `id` at `at`, which begins with a directive's name
    /// if one made it: its content starts after the first blank line then.
    pub(crate) fn block_lines(&self, id: NodeId, text: &str, at: &Range<usize>, column: Option<usize>) -> Option<Vec<Piece>> {
        let first = text.split('\n').next()?;
        let body = first.trim_start_matches(' ');
        let lead = first.len() - body.len();
        // Sphinx sets it on the blocks its code directives make alone.
        let directive = self.word(id, "highlight_args").is_some();
        let opens = |index: usize| {
            let line = self.lines.get(index)?;
            let start = column.map_or(line.start, |column| self.at_column(line.start..line.start + line.len, column));
            let written = self.trimmed(start..line.start + line.len);
            (!written.is_empty()).then_some(written.start)
        };
        // Its first line is no argument or option: such a one stands no deeper than the line below it.
        // What a cell's blank line shows is its border or its neighbour, further right.
        let named = |index: usize, at: usize| directive && opens(index - 1).is_some_and(|above| self.column(above) <= self.column(at));
        let from = self.line_of(at.start) + if directive { 2 } else { 0 };
        (from..=self.line_of(at.end.saturating_sub(1))).find_map(|index| {
            let at = opens(index).filter(|&at| !named(index, at))?;
            let written = self.spell(body, at, false)?;
            let column = column.map(|_| self.column(at).saturating_sub(lead));
            self.lines_from(text, self.indented(lead, written).collect(), column, false)
        })
    }

    /// The characters of `line`, each with the display column it starts at, tabs as wide as docutils
    /// reads them.
    fn columns(&self, line: Range<usize>) -> impl Iterator<Item = (usize, usize)> {
        let start = line.start;
        let ends = self.slice(line.clone()).char_indices().scan(0, move |width, (at, c)| {
            *width += if c == '\t' { self.laid.blanks(start + at) } else { rstx::column_width(c.encode_utf8(&mut [0; 4])) };
            Some((at + c.len_utf8(), *width))
        });
        [(0, 0)].into_iter().chain(ends).map(move |(at, width)| (line.start + at, width))
    }

    /// The display column of `byte`.
    pub(crate) fn column(&self, byte: usize) -> usize {
        self.columns(self.line_start(byte)..byte).last().map_or(0, |(_, width)| width)
    }

    /// The byte of `line` at display column `column`.
    pub(crate) fn at_column(&self, line: Range<usize>, column: usize) -> usize {
        self.columns(line.clone()).find(|&(_, width)| width >= column).map_or(line.end, |(at, _)| at)
    }
}

impl Piece {
    pub(crate) fn new(text: Range<usize>, at: Range<usize>) -> Self {
        Self { text, at }
    }
}

/// `pieces` with those as one that stand next to each other and are `spelled` as the text is.
fn joined(pieces: Vec<Piece>, spelled: impl Fn(&Piece) -> bool) -> Vec<Piece> {
    let mut joined: Vec<Piece> = Vec::new();
    let mut last_is_spelled = false;
    for piece in pieces.into_iter().filter(|piece| !piece.text.is_empty()) {
        let is_spelled = spelled(&piece);
        match joined.last_mut() {
            Some(last) if last.at.end == piece.at.start && last_is_spelled && is_spelled => {
                last.text.end = piece.text.end;
                last.at.end = piece.at.end;
            }
            _ => joined.push(piece),
        }
        last_is_spelled = is_spelled;
    }
    joined
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::{Piece, joined};

    /// The pieces of `lines` lines of ten bytes, every `odd`th not spelled as it is written and
    /// every `apart`th behind a gap; what they join to, and the bytes compared for it.
    fn compared(lines: usize, odd: usize, apart: usize) -> (Vec<(usize, usize, usize, usize)>, usize) {
        let gaps = |line: usize| line / apart;
        let pieces = (0..lines).map(|line| Piece::new(line * 10..line * 10 + 10, line * 10 + gaps(line)..line * 10 + 10 + gaps(line)));
        let bytes = Cell::new(0);
        let joined = joined(pieces.collect(), |piece| {
            bytes.set(bytes.get() + piece.text.len());
            piece.text.len() > 10 || (piece.text.start / 10 + 1) % odd != 0
        });
        (joined.into_iter().map(|piece| (piece.text.start, piece.text.end, piece.at.start, piece.at.end)).collect(), bytes.get())
    }

    #[test]
    fn joining_reads_each_byte_once() {
        assert_eq!(compared(6, 99, 99).0, [(0, 60, 0, 60)]);
        assert_eq!(compared(6, 3, 99).0, [(0, 20, 0, 20), (20, 30, 20, 30), (30, 50, 30, 50), (50, 60, 50, 60)]);
        assert_eq!(compared(6, 99, 4).0, [(0, 40, 0, 40), (40, 60, 41, 61)]);
        for (odd, apart) in [(usize::MAX, usize::MAX), (3, usize::MAX), (usize::MAX, 4), (7, 5)] {
            for lines in [10, 100, 1000] {
                let (_, bytes) = compared(lines, odd, apart);
                assert!(bytes <= lines * 10, "{bytes} bytes compared of {} (odd {odd}, apart {apart})", lines * 10);
            }
        }
    }
}
