//! The source with every file an `include` read laid out where the directive stands, so that what is
//! written in a file is read as what is written in the document itself; and the way back.

use std::borrow::Cow;
use std::cell::Cell;
use std::ops::Range;

use rstx::{NodeId, NodeKind};

use crate::tabs::Tabs;

/// The document, or a file as it was included.
struct Text<'t> {
    written: &'t str,
    tabs: Tabs,
    /// What of it is laid out, in order: all but the directives whose files stand there instead.
    stretches: Vec<Stretch>,
    /// The include of the document that brought it in.
    outer: Option<usize>,
    /// Some node was read from it.
    read: bool,
    /// The tables in it, whose lines hold several cells: a file has no place among them.
    tables: Vec<Range<usize>>,
    /// The files it includes, by where their directives stand.
    includes: Vec<(Range<usize>, usize)>,
}

struct Stretch {
    own: Range<usize>,
    at: usize,
}

/// A stretch, by where it is laid out.
struct Part {
    at: usize,
    text: usize,
    own: Range<usize>,
}

/// A file included in a table: laid out after the document, its directive left where it is.
struct Aside {
    directive: Range<usize>,
    file: Range<usize>,
    text: usize,
}

pub(crate) struct Laid<'t> {
    pub(crate) text: Cow<'t, str>,
    /// Where the document ends.
    pub(crate) end: usize,
    /// The first is the document's.
    texts: Vec<Text<'t>>,
    /// None when nothing was included: each byte stands where it is written then.
    parts: Vec<Part>,
    asides: Vec<Aside>,
    /// Where the document's own includes stand in it, one for each it has.
    pub(crate) includes: Vec<Range<usize>>,
    /// The part last asked for: the next one asked for is most often the same.
    last: Cell<usize>,
}

/// `at` without the blanks around it.
fn trimmed(text: &str, at: Range<usize>) -> Range<usize> {
    let written = text.get(at.clone()).unwrap_or_default();
    let start = at.start + written.len() - written.trim_start().len();
    start..start + written.trim().len()
}

impl<'t> Text<'t> {
    fn new(written: &'t str, tabs: Tabs, outer: Option<usize>) -> Self {
        Self { written, tabs, stretches: Vec::new(), outer, read: false, tables: Vec::new(), includes: Vec::new() }
    }

    /// A file rstx read as `read`, with a tab stop every `stop` characters if it is `written` so.
    fn of_file(read: &'t str, written: Option<&'t str>, stop: usize, outer: usize) -> Self {
        let written = written.map(|written| (written, Tabs::expand(written, stop)));
        // rstx counts the tab stops of a file on over a line separator: its text is taken as read then.
        let (written, tabs) = written.filter(|(_, (expanded, _))| expanded == read).map_or_else(|| (read, Tabs::default()), |(written, (_, tabs))| (written, tabs));
        Self::new(written, tabs, Some(outer))
    }

    /// Where its byte `own` is laid out; one of a directive, at the start or the `end` of its file.
    fn laid(&self, own: usize, end: bool) -> usize {
        let after = self.stretches.partition_point(|stretch| if end { stretch.own.start < own } else { stretch.own.start <= own });
        let index = after.saturating_sub(1);
        let Some(stretch) = self.stretches.get(index) else { return own };
        match self.stretches.get(index + 1) {
            Some(next) if end && own > stretch.own.end => next.at - 1,
            Some(_) if !end && own >= stretch.own.end => stretch.at + stretch.own.len() + 1,
            _ => stretch.at + own.saturating_sub(stretch.own.start).min(stretch.own.len()),
        }
    }
}

impl<'t> Laid<'t> {
    /// `tree`: of `source` with its `tabs` expanded.
    pub(crate) fn new(source: &'t str, tabs: Tabs, tree: &'t rstx::Document) -> Self {
        let mut laid = Self {
            text: Cow::Borrowed(source),
            end: source.len(),
            texts: vec![Text::new(source, tabs, None)],
            parts: Vec::new(),
            asides: Vec::new(),
            includes: Vec::new(),
            last: Cell::default(),
        };
        if tree.inserted().is_empty() {
            return laid;
        }
        for (index, file) in tree.inserted().iter().enumerate() {
            let holder = file.parent.map_or(0, |parent| parent + 1);
            let Some(text) = laid.texts.get_mut(holder) else { continue };
            let at = trimmed(text.written, text.tabs.written(file.directive.start..file.directive.end));
            text.includes.push((at.clone(), index + 1));
            let outer = text.outer.unwrap_or(laid.includes.len());
            if holder == 0 {
                laid.includes.push(at);
            }
            laid.texts.push(Text::of_file(tree.inserted_text(index), file.written.as_deref(), file.tab_width, outer));
        }
        for (id, node) in (0..).map(NodeId::from_u32).map_while(|id| Some((id, tree.get(id)?))) {
            let (mut holder, span) = tree.origin(id).map_or((None, node.span()), |(index, span)| (Some(index), span));
            if node.kind() == NodeKind::Table
                && let Some(text) = laid.texts.get_mut(holder.map_or(0, |index| index + 1))
            {
                text.tables.push(text.tabs.written(span.start..span.end));
            }
            while let Some(index) = holder
                && let Some(text) = laid.texts.get_mut(index + 1).filter(|text| !text.read)
            {
                text.read = true;
                holder = tree.inserted().get(index).and_then(|file| file.parent);
            }
        }
        let mut out = String::new();
        let mut aside = Vec::new();
        laid.lay(0, &mut out, &mut aside);
        laid.end = out.len();
        let mut next = 0;
        while let Some((holder, directive, text)) = aside.get(next).cloned() {
            next += 1;
            out.push('\n');
            let start = out.len();
            laid.lay(text, &mut out, &mut aside);
            laid.asides.push(Aside { directive: laid.in_text(holder, directive), file: start..out.len(), text });
        }
        out.push('\n');
        laid.text = Cow::Owned(out);
        laid
    }

    /// Add `text` to `out` with the files it includes; those in its tables go to `aside`.
    fn lay(&mut self, text: usize, out: &mut String, aside: &mut Vec<(usize, Range<usize>, usize)>) {
        let Some((written, mut includes)) = self.texts.get_mut(text).map(|text| (text.written, std::mem::take(&mut text.includes))) else { return };
        includes.sort_by_key(|(at, _)| at.start);
        let mut from = 0;
        for (at, file) in includes {
            let in_a_table = self.texts.get(text).is_some_and(|text| text.tables.iter().any(|table| table.contains(&at.start)));
            if at.start < from || in_a_table {
                aside.push((text, at, file));
                continue;
            }
            self.stretch(text, from..at.start, written, out);
            out.push('\n');
            self.lay(file, out, aside);
            out.push('\n');
            from = at.end;
        }
        self.stretch(text, from..written.len(), written, out);
    }

    fn stretch(&mut self, text: usize, own: Range<usize>, written: &str, out: &mut String) {
        let at = out.len();
        out.push_str(written.get(own.clone()).unwrap_or_default());
        self.parts.push(Part { at, text, own: own.clone() });
        if let Some(text) = self.texts.get_mut(text) {
            text.stretches.push(Stretch { own, at });
        }
    }

    /// Where the bytes `written` of a text are laid out.
    fn in_text(&self, text: usize, written: Range<usize>) -> Range<usize> {
        let Some(text) = self.texts.get(text).filter(|_| !self.parts.is_empty()) else { return written };
        let start = text.laid(written.start, false);
        start..if written.is_empty() { start } else { text.laid(written.end, true).max(start) }
    }

    /// Where what rstx read at `read` of the file `file`, or of the document, is laid out.
    pub(crate) fn place(&self, file: Option<usize>, read: Range<usize>) -> Range<usize> {
        let index = file.map_or(0, |file| file + 1);
        self.texts.get(index).map_or_default(|text| self.in_text(index, text.tabs.written(read)))
    }

    /// Which part `at` is in: they differ on the two sides of a file's edge.
    pub(crate) fn part(&self, at: usize) -> usize {
        let last = self.last.get();
        let holds = |&index: &usize| self.parts.get(index).is_some_and(|part| part.at <= at) && self.parts.get(index + 1).is_none_or(|next| at < next.at);
        let index = [last, last + 1].into_iter().find(holds).unwrap_or_else(|| self.parts.partition_point(|part| part.at <= at).saturating_sub(1));
        self.last.set(index);
        index
    }

    fn text_at(&self, at: usize) -> Option<(&Part, &Text<'t>)> {
        let part = self.parts.get(self.part(at))?;
        Some((part, self.texts.get(part.text)?))
    }

    /// The include of the document that brought in what stands at `at`, all of it.
    pub(crate) fn include(&self, at: &Range<usize>) -> Option<usize> {
        let of = |at| self.text_at(at).and_then(|(_, text)| text.outer);
        of(at.start).filter(|&start| of(at.end) == Some(start)).or_else(|| {
            let aside = self.asides.iter().find(|aside| aside.directive.start <= at.start && at.end <= aside.directive.end)?;
            self.texts.get(aside.text)?.outer
        })
    }

    /// `at` in the document's own text, where what a file holds stands on the directive.
    pub(crate) fn own(&self, at: &Range<usize>) -> Range<usize> {
        let of = |at: usize, end: bool| {
            let Some((part, text)) = self.text_at(at) else { return at };
            match text.outer.and_then(|outer| self.includes.get(outer)) {
                Some(directive) if end => directive.end,
                Some(directive) => directive.start,
                None => (part.own.start + at - part.at).min(part.own.end),
            }
        };
        let start = of(at.start, false);
        start..if at.is_empty() { start } else { of(at.end, true).max(start) }
    }

    /// The blanks the tab at `at` was read as.
    pub(crate) fn blanks(&self, at: usize) -> usize {
        match self.text_at(at) {
            Some((part, text)) => text.tabs.blanks(part.own.start + at - part.at),
            None => self.texts.first().map_or(1, |text| text.tabs.blanks(at)),
        }
    }

    /// The file included in a table that `at` is in.
    fn aside(&self, at: usize) -> Option<&Aside> {
        self.asides.iter().find(|_| at >= self.end).and_then(|_| self.asides.get(self.asides.partition_point(|aside| aside.file.start <= at).checked_sub(1)?))
    }

    /// All of that file.
    pub(crate) fn file_in_table(&self, at: usize) -> Option<Range<usize>> {
        self.aside(at).map(|aside| aside.file.clone())
    }

    /// `at` as what is written around `beside` has it: on the directive of the file that holds it.
    pub(crate) fn seen_from(&self, beside: usize, mut at: Range<usize>) -> Range<usize> {
        let around = self.aside(beside).map(|aside| aside.text);
        while let Some(aside) = self.aside(at.start).filter(|aside| Some(aside.text) != around) {
            at = aside.directive.clone();
        }
        at
    }

    /// Whether `at` is in the directive of a file in a table, some of which was read.
    pub(crate) fn is_read_aside(&self, at: usize) -> bool {
        self.asides.iter().any(|aside| aside.directive.contains(&at) && self.texts.get(aside.text).is_some_and(|text| text.read))
    }

    /// The text of each file, with the include of the document that brought it in.
    pub(crate) fn files(&self) -> impl Iterator<Item = (&Range<usize>, &'t str)> {
        self.texts.iter().filter_map(|text| Some((self.includes.get(text.outer?)?, text.written)))
    }
}
