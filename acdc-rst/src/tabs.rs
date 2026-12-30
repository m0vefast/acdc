//! The source with its tabs read as blanks, as docutils reads them, and the way back.
//!
//! rstx looks for each line it read in the source, and does not find one whose tabs it expanded:
//! all that stands on such a line gets the place of the whole block. It is given the lines
//! expanded, so that it finds every one.

use std::borrow::Cow;
use std::cell::Cell;
use std::ops::Range;

/// docutils' `tab_width`.
const STOP: usize = 8;

/// Whether docutils ends a line at `c`.
pub(crate) fn is_break(c: char) -> bool {
    matches!(c, '\n' | '\r' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// The blanks a tab after `before` characters of its line is read as.
pub(crate) fn blanks(before: usize) -> usize {
    STOP - before % STOP
}

struct Tab {
    /// Where its blanks start in the expanded text, and how many they are.
    read: usize,
    blanks: usize,
    /// Its byte in the source.
    at: usize,
}

#[derive(Default)]
pub(crate) struct Tabs {
    tabs: Vec<Tab>,
    /// What [`Tabs::before`] last answered: the next one asked for is most often the same.
    last: Cell<usize>,
}

impl Tabs {
    /// `source` as rstx is to read it.
    pub(crate) fn expand(source: &str) -> (Cow<'_, str>, Self) {
        // One at a time: the search for one byte reads many at once.
        if !['\t', '\x0b', '\x0c'].iter().any(|&c| source.contains(c)) {
            return (source.into(), Self::default());
        }
        let mut tabs = Vec::new();
        let mut text = String::with_capacity(source.len() + source.len() / 8);
        // The characters of the line so far; a byte order mark is none.
        let mut before = 0;
        let mut from = 0;
        for (at, found) in source.match_indices(['\t', '\x0b', '\x0c']) {
            let run = source.get(from..at).unwrap_or_default();
            text.push_str(run);
            before = match run.rsplit_once(is_break) {
                Some((_, line)) => line.chars().count(),
                None => before + run.chars().count() - usize::from(from == 0 && run.starts_with('\u{feff}')),
            };
            // docutils reads the other two as one blank each.
            let blanks = if found == "\t" { blanks(before) } else { 1 };
            if blanks > 1 {
                tabs.push(Tab { read: text.len(), blanks, at });
            }
            text.extend(std::iter::repeat_n(' ', blanks));
            before += blanks;
            from = at + found.len();
        }
        text.push_str(source.get(from..).unwrap_or_default());
        (text.into(), Self { tabs, last: Cell::default() })
    }

    /// The bytes of the source that were read as `read`: all of a tab for any of its blanks.
    pub(crate) fn written(&self, read: Range<usize>) -> Range<usize> {
        if self.tabs.is_empty() {
            return read;
        }
        let start = self.byte(read.start, false);
        start..if read.is_empty() { start } else { self.byte(read.end, true) }
    }

    /// The blanks the tab at byte `at` of the source was read as.
    pub(crate) fn blanks(&self, at: usize) -> usize {
        self.tabs.binary_search_by_key(&at, |tab| tab.at).ok().and_then(|index| self.tabs.get(index)).map_or(1, |tab| tab.blanks)
    }

    /// How many tabs are at or before `read`.
    fn before(&self, read: usize) -> usize {
        let last = self.last.get();
        let reached = |count: usize| count == 0 || self.tabs.get(count - 1).is_some_and(|tab| tab.read <= read);
        let holds = |&count: &usize| reached(count) && self.tabs.get(count).is_none_or(|next| read < next.read);
        let count = [last, last + 1].into_iter().find(holds).unwrap_or_else(|| self.tabs.partition_point(|tab| tab.read <= read));
        self.last.set(count);
        count
    }

    fn byte(&self, read: usize, end: bool) -> usize {
        let Some(tab) = self.before(read).checked_sub(1).and_then(|index| self.tabs.get(index)) else { return read };
        match read - tab.read {
            0 => tab.at,
            into if into < tab.blanks => tab.at + usize::from(end),
            into => tab.at + 1 + into - tab.blanks,
        }
    }
}
