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

    /// The bytes `location` covers in the text, end exclusive; empty for a location of
    /// nothing (an empty attribute value or list, whose end is the character before its
    /// start). `None` for a location in an included file or one the text does not hold.
    #[must_use]
    pub fn range(&self, location: &Location) -> Option<std::ops::Range<usize>> {
        let start = self.byte_at(&location.start)?;
        let last = self.byte_at(&location.end)?;
        let end = last + self.text.get(last..)?.chars().next()?.len_utf8();
        (start <= end).then_some(start..end)
    }

    /// The line holding byte `at` of the text (`SourcePositions::line_around`).
    #[must_use]
    pub fn line_around(&self, at: usize) -> Option<crate::LineSpan> {
        self.positions.line_around(at)
    }

    fn byte_at(&self, position: &Position) -> Option<usize> {
        if position.file.is_some() {
            return None;
        }
        self.positions.byte(usize::try_from(position.line).ok()?, usize::try_from(position.column).ok()?)
    }
}
