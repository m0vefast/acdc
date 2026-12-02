//! Document grammar and its supporting modules.

mod author;
mod callouts;
mod delimited;
mod doctype;
mod header;
mod list_reader;
pub(super) mod lists;
mod manpage;
mod metadata;
mod paragraph;
pub(super) mod content_origin;
mod peg;
mod references;
mod revision;
mod sections;
mod table;
mod verbatim;

pub(crate) use peg::document_parser;
pub(crate) use table::apply_written_texts;

#[cfg(test)]
#[allow(
    clippy::indexing_slicing,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::unreachable
)]
mod tests;
