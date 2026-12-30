//! The source with every file an `include` read laid out where the directive stands, so that what is
//! written in a file is read as what is written in the document itself; and the way back.

use std::borrow::Cow;
use std::cell::Cell;
use std::ops::Range;
use std::sync::Arc;

use acdc_parser::Position;
use rstx::{NodeId, NodeKind, Span};

use crate::Lines;
use crate::tabs::Tabs;

/// The document, or a file as it was included.
struct Text<'t> {
    written: &'t str,
    tabs: Tabs,
    /// What of it is laid out, in order: all but the directives whose files stand there instead.
    stretches: Vec<Stretch>,
    /// The include of the document that brought it in.
    outer: Option<usize>,
    /// The targets it was reached through, as acdc keeps them on each place of it; none for the document.
    chain: Arc<Vec<String>>,
    lines: Lines,
    /// Where in its file it begins: an include may take a part.
    begins: Position,
    /// Some node was read from it.
    read: bool,
    /// The tables in it, whose lines hold several cells: a file has no place among them.
    tables: Vec<Range<usize>>,
    /// The files it includes, by where their directives stand.
    includes: Vec<(Directive, usize)>,
}

/// Where a directive is written: in a table others' words may stand between its lines.
#[derive(Clone)]
pub(crate) struct Directive {
    /// From its first byte to its last, those words too.
    pub(crate) all: Range<usize>,
    /// What of that is its own: each line if words stand between them, otherwise all of it.
    own: Vec<Range<usize>>,
}

impl Directive {
    /// The directive rstx read at `span` of `file`, or of the document, each part of it where
    /// `place` has it in `text`.
    pub(crate) fn new(tree: &rstx::Document, file: Option<usize>, span: Span, text: &str, place: impl Fn(Range<usize>) -> Range<usize>) -> Self {
        let lines = tree.directive_lines(file, span.start);
        let lines = if lines.is_empty() { &[span][..] } else { lines };
        Self::of(lines.iter().map(|line| trimmed(text, place(line.start..line.end))).collect())
    }

    fn of(own: Vec<Range<usize>>) -> Self {
        let start = own.first().map_or(0, |line| line.start);
        Self { all: start..own.last().map_or(start, |line| line.end), own }
    }

    pub(crate) fn placed(&self, place: impl Fn(&Range<usize>) -> Range<usize>) -> Self {
        Self::of(self.own.iter().map(place).collect())
    }

    /// Whether `at` begins and ends in it.
    fn holds(&self, at: &Range<usize>) -> bool {
        self.own.iter().any(|line| line.contains(&at.start)) && self.own.iter().any(|line| line.start <= at.end && at.end <= line.end)
    }

    /// Its lines, as they are in `text`.
    pub(crate) fn lines<'l>(&'l self, text: &'l str) -> impl Iterator<Item = &'l str> {
        self.own.iter().flat_map(|line| text.get(line.clone()).unwrap_or_default().lines())
    }

    /// Where its argument stands in `text`.
    pub(crate) fn argument(&self, text: &str) -> Range<usize> {
        let mut name = self.own.first().and_then(|line| text.get(line.clone())?.find("::")).map_or(0, |name| name + 2);
        for line in &self.own {
            let from = line.start + std::mem::take(&mut name);
            let rest = trimmed(text, from..line.end);
            if !rest.is_empty() {
                let argument = text.get(rest.clone()).and_then(|rest| rest.lines().next()).map_or(0, |line| line.trim_end().len());
                return rest.start..rest.start + argument;
            }
        }
        self.all.end..self.all.end
    }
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
    directive: Directive,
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
    pub(crate) includes: Vec<Directive>,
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
    fn new(written: &'t str, tabs: Tabs) -> Self {
        let lines = Lines { all: Vec::new(), last: Cell::default() };
        Self { written, tabs, stretches: Vec::new(), outer: None, chain: Arc::default(), lines, begins: Position::from_line_col(1, 1), read: false, tables: Vec::new(), includes: Vec::new() }
    }

    /// A file rstx read as `read`, with a tab stop every `stop` characters if it is `written` so.
    fn of_file(read: &'t str, written: Option<&'t str>, stop: usize, begins: Position, outer: usize, chain: Vec<String>) -> Self {
        let written = written.map(|written| (written, Tabs::expand(written, stop)));
        // rstx counts the tab stops of a file on over a line separator: its text is taken as read then.
        let (written, tabs) = written.filter(|(_, (expanded, _))| expanded == read).map_or_else(|| (read, Tabs::default()), |(written, (_, tabs))| (written, tabs));
        Self { outer: Some(outer), chain: Arc::new(chain), lines: Lines::new(written), begins, ..Self::new(written, tabs) }
    }

    /// The place in its file of its byte `own`.
    fn place(&self, own: usize) -> Position {
        let (_, mut place) = self.lines.place(self.written, own);
        if place.line == 1 {
            place.column += self.begins.column - 1;
        }
        place.line += self.begins.line - 1;
        place.file = Some(self.chain.clone());
        place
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
            texts: vec![Text::new(source, tabs)],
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
            let at = Directive::new(tree, file.parent, file.directive, text.written, |read| text.tabs.written(read));
            text.includes.push((at.clone(), index + 1));
            let outer = text.outer.unwrap_or(laid.includes.len());
            let target = text.written.get(at.argument(text.written)).unwrap_or_default().to_owned();
            let chain = text.chain.iter().cloned().chain([target]).collect();
            if holder == 0 {
                laid.includes.push(at);
            }
            laid.texts.push(Text::of_file(tree.inserted_text(index), file.written.as_deref(), file.tab_width, Position::from_line_col(file.line, file.column), outer, chain));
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
            laid.asides.push(Aside { directive: directive.placed(|line| laid.in_text(holder, line.clone())), file: start..out.len(), text });
        }
        out.push('\n');
        laid.text = Cow::Owned(out);
        laid
    }

    /// Add `text` to `out` with the files it includes; those in its tables go to `aside`.
    fn lay(&mut self, text: usize, out: &mut String, aside: &mut Vec<(usize, Directive, usize)>) {
        let Some((written, mut includes)) = self.texts.get_mut(text).map(|text| (text.written, std::mem::take(&mut text.includes))) else { return };
        includes.sort_by_key(|(at, _)| at.all.start);
        let mut from = 0;
        for (at, file) in includes {
            let in_a_table = self.texts.get(text).is_some_and(|text| text.tables.iter().any(|table| table.contains(&at.all.start)));
            if at.all.start < from || in_a_table {
                aside.push((text, at, file));
                continue;
            }
            self.stretch(text, from..at.all.start, written, out);
            out.push('\n');
            self.lay(file, out, aside);
            out.push('\n');
            from = at.all.end;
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
            let aside = self.asides.iter().find(|aside| aside.directive.holds(at))?;
            self.texts.get(aside.text)?.outer
        })
    }

    /// The include of the document that brought in what stands at `at`, all of it, and where that
    /// starts and its `last` character stands, each in its file; for one on the directive of a file in
    /// a table, that file's start.
    pub(crate) fn in_file(&self, at: &Range<usize>, last: usize) -> Option<(usize, Position, Position)> {
        let of = |at| self.text_at(at).filter(|(_, text)| text.outer.is_some());
        let place = |(part, text): (&Part, &Text<'t>), at: usize| text.place((part.own.start + at - part.at).min(part.own.end));
        if let (Some(start), Some(end)) = (of(at.start), of(at.end))
            && start.1.outer == end.1.outer
        {
            let end = if last >= end.0.at { end } else { of(last)? };
            return Some((start.1.outer?, place(start, at.start), place(end, last)));
        }
        let aside = self.asides.iter().find(|aside| aside.directive.holds(at))?;
        let text = self.texts.get(aside.text)?;
        Some((text.outer?, text.place(0), text.place(0)))
    }

    /// `at` in the document's own text, where what a file holds stands on the directive.
    pub(crate) fn own(&self, at: &Range<usize>) -> Range<usize> {
        let of = |at: usize, end: bool| {
            let Some((part, text)) = self.text_at(at) else { return at };
            match text.outer.and_then(|outer| self.includes.get(outer)) {
                Some(directive) if end => directive.all.end,
                Some(directive) => directive.all.start,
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
            at = aside.directive.all.clone();
        }
        at
    }

    /// Whether `at` is in the directive of a file in a table, some of which was read.
    pub(crate) fn is_read_aside(&self, at: usize) -> bool {
        self.asides.iter().any(|aside| aside.directive.own.iter().any(|line| line.contains(&at)) && self.texts.get(aside.text).is_some_and(|text| text.read))
    }

    /// The text of each file, with the include of the document that brought it in.
    pub(crate) fn files(&self) -> impl Iterator<Item = (&Range<usize>, &'t str)> {
        self.texts.iter().filter_map(|text| Some((&self.includes.get(text.outer?)?.all, text.written)))
    }
}
