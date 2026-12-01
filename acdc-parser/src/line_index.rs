//! The bytes a [`Location`] covers in the text it was parsed from, through
//! [`SourcePositions`], the one answer to where a parsed position stands in the input.

use crate::{Location, Position, SourcePositions};

#[derive(Debug)]
pub struct LineIndex<'a> {
    text: &'a str,
    positions: SourcePositions<'a>,
}

impl<'a> LineIndex<'a> {
    #[must_use]
    pub fn new(text: &'a str) -> Self {
        Self { text, positions: SourcePositions::new(text) }
    }

    #[must_use]
    pub fn text(&self) -> &'a str {
        self.text
    }

    /// The bytes `location` covers in the text, end exclusive (`SourcePositions::span`); empty
    /// for a location of nothing (an empty attribute value or list, whose end is the character
    /// before its start). `None` for a location in an included file or one the text does not hold.
    #[must_use]
    pub fn range(&self, location: &Location) -> Option<std::ops::Range<usize>> {
        let at = |p: &Position| if p.file.is_some() { None } else { Some((usize::try_from(p.line).ok()?, usize::try_from(p.column).ok()?)) };
        self.positions.span(at(&location.start)?, at(&location.end)?)
    }

    /// The line holding byte `at` of the text (`SourcePositions::line_around`).
    #[must_use]
    pub fn line_around(&self, at: usize) -> Option<crate::LineSpan> {
        self.positions.line_around(at)
    }
}
