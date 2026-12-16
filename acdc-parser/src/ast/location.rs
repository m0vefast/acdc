use crate::{Location, Position};

/// A source span with inclusive endpoints.
///
/// Equality compares byte offsets, endpoint positions, include chains, and include lines.
///
/// Positions use the original source coordinates. Resolve the original
/// file through [`crate::ParseResult::resolve_location`] for a parsed node.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocationRef<'doc> {
    location: &'doc Location,
}

/// Serialized as the location it views, the one form the tree writes.
impl serde::Serialize for LocationRef<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serde::Serialize::serialize(self.location, serializer)
    }
}

impl<'doc> LocationRef<'doc> {
    pub(super) fn new(location: &'doc Location) -> Self {
        Self { location }
    }

    pub(crate) fn as_location(self) -> &'doc Location {
        self.location
    }

    /// The start position, including its include chain.
    #[must_use]
    pub fn start(self) -> PositionRef<'doc> {
        PositionRef::new(&self.location.start)
    }

    /// The inclusive end position, including its include chain.
    #[must_use]
    pub fn end(self) -> PositionRef<'doc> {
        PositionRef::new(&self.location.end)
    }

    /// The start byte offset in the text as the parser read it: each line's `\r` and
    /// trailing blanks dropped. It is no source byte past such a line; read it back with
    /// [`crate::SourcePositions::input_byte`].
    ///
    /// Reindented includes can retain offsets in transformed text. Do not treat
    /// these offsets as indices into [`crate::ParseResult::preprocessed_source`].
    #[must_use]
    pub fn absolute_start(self) -> usize {
        self.location.absolute_start
    }

    /// The inclusive end byte offset, with the same rules as the start.
    #[must_use]
    pub fn absolute_end(self) -> usize {
        self.location.absolute_end
    }
}

/// A position in its original source context.
///
/// Equality compares line, column, the complete include chain by value, and the include line.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PositionRef<'doc> {
    position: &'doc Position,
}

impl<'doc> PositionRef<'doc> {
    pub(super) fn new(position: &'doc Position) -> Self {
        Self { position }
    }

    /// The one-based line number.
    #[must_use]
    pub fn line(self) -> u32 {
        self.position.line
    }

    /// The one-based column, counted in Unicode scalar values.
    #[must_use]
    pub fn column(self) -> u32 {
        self.position.column
    }

    /// For included content, the primary input's line of the outermost `include::` directive
    /// it came through, the line it stands on there; absent for the primary input.
    #[must_use]
    pub fn include_line(self) -> Option<u32> {
        self.position.include_line
    }

    /// Include targets as written, outermost first; absent for the primary input.
    #[must_use]
    pub fn include_chain(self) -> Option<impl Iterator<Item = &'doc str> + Send + Sync + 'doc> {
        self.position
            .file
            .as_ref()
            .map(|chain| chain.iter().map(String::as_str))
    }
}

impl<'doc> From<&'doc Location> for LocationRef<'doc> {
    fn from(location: &'doc Location) -> Self {
        Self::new(location)
    }
}

impl<'doc> From<&'doc Position> for PositionRef<'doc> {
    fn from(position: &'doc Position) -> Self {
        Self::new(position)
    }
}

impl From<LocationRef<'_>> for Location {
    /// Copy the source span, including both endpoints' include chains.
    fn from(location: LocationRef<'_>) -> Self {
        location.location.clone()
    }
}
