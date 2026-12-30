//! What `include` brings in. rstx gives all of it the place of the directive in the document's own
//! text and says nothing of where it stands in its file.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use acdc_parser::{Block, DelimitedBlockType, IncludeDirective, Position, Title, normalize_lexical};
use rstx::{AttrValue, FileError, FileRequest, FileResolver, NodeId, NodeKind};

use crate::inlines::Run;
use crate::places::directive_name;
use crate::{Error, Reader};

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
        text.map(String::into_bytes).ok_or_else(|| FileError::Other(format!("Cannot be read: {path}")))
    }
}

/// An `include` of the document's own text.
pub(crate) struct Include {
    pub(crate) at: Range<usize>,
    line: usize,
    pub(crate) target: Range<usize>,
    /// Its target, as acdc keeps on each place of what it brought in.
    pub(crate) chain: Arc<Vec<String>>,
    /// Why nothing was read.
    pub(crate) refused: Option<String>,
}

/// Whether `text` opens with an `include`.
fn opens(text: &str) -> bool {
    text.lines().next().and_then(directive_name).is_some_and(|name| name.eq_ignore_ascii_case("include"))
}

impl<'a> Reader<'a, '_> {
    /// The includes of the document whose nodes are `order`, by the nodes that stand on them.
    pub(crate) fn find_includes(&self, order: &[NodeId]) -> Vec<Include> {
        let mut found: BTreeMap<usize, Include> = BTreeMap::new();
        for &id in order {
            // A message stands on the source it quotes, blanks before it and all.
            let quoted = self.quoted(id).filter(|_| self.kind(id) == NodeKind::SystemMessage);
            let Some(span) = self.span(quoted.unwrap_or(id)) else { continue };
            let at = self.trimmed(span.clone()).start..span.end;
            let written = self.slice(at.clone());
            let first = written.lines().next();
            // What holds other nodes may be this document's, and begin with the directive.
            let holds = self.kind(id) != NodeKind::SystemMessage && self.tree.children(id).next().is_some();
            if holds || !opens(written) || self.above_message(id) {
                continue;
            }
            // A literal block may show a directive.
            let shows = |id: NodeId| self.text_of(id).lines().next().map(str::trim_start) == first;
            let refused = match quoted {
                Some(quoted) => shows(quoted).then(|| self.reason(id)),
                None if self.kind(id) == NodeKind::SystemMessage || shows(id) => continue,
                None => None,
            };
            let read = refused.is_none();
            let include = found.entry(at.start).or_insert_with(|| self.include(at.clone(), refused));
            include.at.end = include.at.end.max(at.end);
            // A ring ends at the directive it began with, after what that brought in.
            if read {
                include.refused = None;
            }
        }
        found.into_values().collect()
    }

    fn include(&self, at: Range<usize>, refused: Option<String>) -> Include {
        let written = self.slice(at.clone());
        let name = written.find("::").map_or(0, |name| name + 2);
        let argument = written.get(name..).unwrap_or_default();
        let start = at.start + name + argument.len() - argument.trim_start().len();
        let target = start..start + argument.trim_start().lines().next().unwrap_or_default().trim_end().len();
        let chain = Arc::new(vec![self.slice(target.clone()).to_owned()]);
        Include { line: self.line_of(at.start) + 1, at, target, chain, refused }
    }

    pub(crate) fn include_directives(&self) -> Vec<IncludeDirective> {
        let told = |include: &Include| {
            let target = self.slice(include.target.clone());
            IncludeDirective {
                line: include.line,
                target_column: include.target.start - self.line_start(include.target.start),
                target: target.to_owned(),
                resolved_target: target.to_owned(),
                path: normalize_lexical(Path::new(target)).to_string_lossy().into_owned(),
                uri: false,
                unread: None,
            }
        };
        self.includes.iter().map(told).collect()
    }

    fn above_message(&self, id: NodeId) -> bool {
        let parent = |&id: &NodeId| self.tree.get(id)?.parent();
        std::iter::successors(parent(&id), parent).any(|id| self.kind(id) == NodeKind::SystemMessage)
    }

    /// What a message says of the source it quotes.
    fn reason(&self, id: NodeId) -> String {
        self.tree.children(id).find(|&child| self.kind(child) == NodeKind::Paragraph).map_or_default(|said| self.text_of(said))
    }

    /// The include that brought in what stands at `at`.
    pub(crate) fn included(&self, at: &Range<usize>) -> Option<&Include> {
        self.includes.iter().find(|include| include.refused.is_none() && include.at.start <= at.start && at.end <= include.at.end)
    }

    pub(crate) fn is_included(&self, id: NodeId) -> bool {
        self.span(id).is_some_and(|at| self.included(&at).is_some())
    }

    /// The place in its file of what an include brought in at `at`: rstx does not say which line.
    pub(crate) fn include_place(&self, at: &Range<usize>) -> Option<Position> {
        let include = self.included(at)?;
        let mut place = Position::from_line_col(1, 1);
        (place.file, place.include_line) = (Some(include.chain.clone()), Some(u32::try_from(include.line).ok()?));
        Some(place)
    }

    /// The text of the included node `id`, which is not drawn and whose source is in another file.
    pub(crate) fn included_source(&self, id: NodeId) -> Result<Option<Block<'a>>, Error> {
        let quoted = self.quoted(id).filter(|_| self.kind(id) == NodeKind::SystemMessage);
        let text = quoted.map_or_else(|| self.lines_of(id), |quoted| self.text_of(quoted));
        let refused = quoted.is_some() && opens(&text);
        // Docutils reads on after a message below an error, and draws what it quotes.
        let read = self.kind(id) == NodeKind::SystemMessage && !refused && (quoted.is_none() || self.number(id, "level").is_some_and(|level| level < 3));
        let text = text.trim_end();
        if read || text.is_empty() {
            return Ok(None);
        }
        let at = self.span(id);
        let nodes = self.nodes(text, None, at.clone(), &Run { verbatim: true, ..Run::default() });
        let mut block = self.delimited(DelimitedBlockType::DelimitedLiteral(nodes), "....", at.clone(), self.named(self.list(id, "ids"), at.as_ref()))?;
        if let Some(at) = at.filter(|_| refused) {
            self.give_reason(&mut block, &self.reason(id), at.start);
        }
        Ok(Some(block))
    }

    /// Show above `block`, an include's source, why nothing was read. Nobody wrote it: it stands
    /// at the path, `at`, since the page tells a title from its block's text by where each starts.
    pub(crate) fn give_reason(&self, block: &mut Block<'a>, reason: &str, at: usize) {
        if let Block::DelimitedBlock(block) = block {
            block.set_title(Title::new(self.nodes(reason, None, Some(at..at), &Run::default())));
        }
    }

    /// The texts of the blocks in `id`, each on its own line; a directive rstx does not know, as it
    /// is written.
    fn lines_of(&self, id: NodeId) -> String {
        if self.tree.children(id).any(|child| self.kind(child) == NodeKind::Text) || self.tree.get(id).is_some_and(|node| node.text().is_some()) {
            return self.text_of(id);
        }
        let parts: Vec<String> = self.tree.children(id).map(|child| self.lines_of(child)).filter(|text| !text.is_empty()).collect();
        let content = parts.join("\n");
        let Some(name) = self.word(id, "directive") else { return content };
        let mut out = format!(".. {name}:: {}", self.word(id, "arguments").unwrap_or_default()).trim_end().to_owned();
        for attr in self.tree.get(id).map_or(&[][..], rstx::Node::attrs) {
            if let (Some(option), AttrValue::Str(value)) = (attr.name.strip_prefix("option-"), &attr.value) {
                out.push_str(format!("\n   :{option}: {value}").trim_end());
            }
        }
        if !content.is_empty() {
            out.push('\n');
            content.lines().for_each(|line| out.push_str(format!("\n   {line}").trim_end_matches(' ')));
        }
        out
    }

    /// The signature `id`, whose brackets rstx leaves to the page.
    pub(crate) fn signature(&self, id: NodeId) -> String {
        let parts = |between: &str| self.tree.children(id).map(|child| self.signature(child)).collect::<Vec<_>>().join(between);
        #[expect(clippy::wildcard_enum_match_arm, reason = "the others hold all of their text")]
        match self.kind(id) {
            NodeKind::DescParameterlist => format!("({})", parts(", ")),
            NodeKind::DescTypeParameterList | NodeKind::DescOptional => format!("[{}]", parts(", ")),
            NodeKind::DescReturns => format!(" -> {}", parts("")),
            _ => self.tree.get(id).and_then(rstx::Node::text).map_or_else(|| parts(""), str::to_owned),
        }
    }
}
