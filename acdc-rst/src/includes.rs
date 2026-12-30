//! The files `include` reads, and the directives that read none.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use acdc_parser::{Block, IncludeDirective, Position, Title, normalize_lexical};
use rstx::{FileError, FileRequest, FileResolver, NodeId, NodeKind};

use crate::Reader;
use crate::inlines::Run;
use crate::places::directive_name;

/// The text of the file at a path; none when it cannot be read.
pub type ReadFile<'f> = &'f dyn Fn(&str) -> Result<Option<String>, NotRead>;

/// Nobody has looked for the file yet.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("a file it includes is not read yet")]
pub struct NotRead;

pub(crate) struct Files<'f> {
    pub(crate) read: ReadFile<'f>,
    pub(crate) waits: Cell<bool>,
}

impl FileResolver for Files<'_> {
    fn read(&self, request: &FileRequest<'_>) -> Result<Vec<u8>, FileError> {
        if !request.directive.eq_ignore_ascii_case("include") {
            return Err(FileError::NotAllowed);
        }
        let path = normalize_lexical(Path::new(request.path));
        let path = path.to_string_lossy();
        let text = (self.read)(&path).unwrap_or_else(|NotRead| {
            self.waits.set(true);
            None
        });
        // Its byte order mark is no text, as the document's own is none.
        let bytes = |text: String| text.strip_prefix('\u{feff}').map(str::to_owned).unwrap_or(text).into_bytes();
        text.map(bytes).ok_or_else(|| FileError::Other(format!("Cannot be read: {path}")))
    }
}

/// An `include` of the document's own text.
pub(crate) struct Include {
    line: usize,
    target: Range<usize>,
    /// Its target, as acdc keeps on each place of what it brought in.
    chain: Arc<Vec<String>>,
}

/// An `include` that read nothing.
pub(crate) struct Refused {
    /// Its first byte and that of its target, in the text laid out.
    pub(crate) at: usize,
    pub(crate) target: usize,
    pub(crate) reason: String,
    /// It, unless it is written in a file.
    include: Option<Include>,
}

/// Where the argument of the directive `written` is in it.
fn argument(written: &str) -> Range<usize> {
    let name = written.find("::").map_or(0, |name| name + 2);
    let argument = written.get(name..).unwrap_or_default();
    let start = name + argument.len() - argument.trim_start().len();
    start..start + argument.trim_start().lines().next().unwrap_or_default().trim_end().len()
}

impl<'a> Reader<'a, '_> {
    /// The include of the document written at `at` of its own text.
    pub(crate) fn include_at(&self, at: &Range<usize>) -> Include {
        let target = argument(self.own.get(at.clone()).unwrap_or_default());
        let target = at.start + target.start..at.start + target.end;
        let chain = Arc::new(vec![self.own.get(target.clone()).unwrap_or_default().to_owned()]);
        Include { line: self.own_lines().of(at.start) + 1, target, chain }
    }

    /// The includes a message says why nothing was read of, among the nodes `order`.
    pub(crate) fn find_refused(&self, order: &[NodeId]) -> Vec<Refused> {
        let mut found = BTreeMap::new();
        for &id in order.iter().filter(|&&id| self.kind(id) == NodeKind::SystemMessage) {
            let Some(quoted) = self.quoted(id) else { continue };
            let Some(at) = self.span(quoted).map(|at| self.trimmed(at)) else { continue };
            let written = self.slice(at.clone());
            let first = written.lines().next();
            let opens = first.and_then(directive_name).is_some_and(|name| name.eq_ignore_ascii_case("include"));
            // A literal block may show a directive.
            let shown = self.text_of(quoted).lines().next().map(str::trim_start) == first;
            if opens && shown && !self.above_message(id) {
                let include = self.laid.include(&at).is_none().then(|| self.include_at(&self.laid.own(&at)));
                found.entry(at.start).or_insert_with(|| Refused { at: at.start, target: at.start + argument(written).start, reason: self.reason(id), include });
            }
        }
        found.into_values().collect()
    }

    pub(crate) fn include_directives(&self) -> Vec<IncludeDirective> {
        let all = self.includes.iter().chain(self.refused.iter().filter_map(|refused| refused.include.as_ref()));
        let all: BTreeMap<usize, &Include> = all.map(|include| (include.target.start, include)).collect();
        let told = |include: &Include| {
            let target = self.own.get(include.target.clone()).unwrap_or_default();
            IncludeDirective {
                line: include.line,
                target_column: include.target.start - self.own_lines().start(include.target.start),
                target: target.to_owned(),
                resolved_target: target.to_owned(),
                path: normalize_lexical(Path::new(target)).to_string_lossy().into_owned(),
                uri: false,
                unread: None,
            }
        };
        all.into_values().map(told).collect()
    }

    fn above_message(&self, id: NodeId) -> bool {
        let parent = |&id: &NodeId| self.tree.get(id)?.parent();
        std::iter::successors(parent(&id), parent).any(|id| self.kind(id) == NodeKind::SystemMessage)
    }

    /// What a message says of the source it quotes.
    fn reason(&self, id: NodeId) -> String {
        self.tree.children(id).find(|&child| self.kind(child) == NodeKind::Paragraph).map_or_default(|said| self.text_of(said))
    }

    pub(crate) fn is_included(&self, at: &Range<usize>) -> bool {
        self.laid.include(at).is_some()
    }

    /// The place of what an include brought in at `at`: its directive's line.
    pub(crate) fn include_place(&self, at: &Range<usize>) -> Option<Position> {
        let include = self.includes.get(self.laid.include(at)?)?;
        let mut place = Position::from_line_col(1, 1);
        (place.file, place.include_line) = (Some(include.chain.clone()), Some(u32::try_from(include.line).ok()?));
        Some(place)
    }

    /// Show above `block`, an include's source, why nothing was read. Nobody wrote it: it stands
    /// at the path, `at`, since the page tells a title from its block's text by where each starts.
    pub(crate) fn give_reason(&self, block: &mut Block<'a>, refused: &Refused) {
        if let Block::DelimitedBlock(block) = block {
            block.set_title(Title::new(self.nodes(&refused.reason, None, Some(refused.target..refused.target), &Run::default())));
        }
    }
}
