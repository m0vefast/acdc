//! One walk over a document with the attributes in effect where each node stands: a body
//! assignment reaches what follows it, an `AsciiDoc` table cell's stays in the cell, as the
//! HTML converter reads them.

use std::cell::Cell;
use std::convert::Infallible;

use acdc_parser::DocumentAttributeValue;
use acdc_parser::ast::{BlockKind, BlockRef, ContentRef, DocumentRef, InlineRef, StructuralRef, TableCellRef};

use crate::TraversalContext;

/// A node the walk reaches, after any assignment it makes is applied.
#[derive(Clone, Copy)]
pub enum Visit<'doc> {
    /// A block, inside its parent's scope.
    Block(BlockRef<'doc>),
    /// An inline of a block's content.
    Inline(InlineRef<'doc>),
}

type VisitFn<'a, 'doc, E> = dyn FnMut(&mut TraversalContext<'doc>, Visit<'doc>) -> Result<(), E> + 'a;
type LeftFn<'a, 'doc> = dyn FnMut(&TraversalContext<'doc>, TableCellRef<'doc>) + 'a;

/// Every block and inline of `document` in reading order, each with the attributes in effect
/// where it stands.
///
/// # Errors
///
/// Returns the first error `visit` returns.
pub fn walk_with_attributes<'doc, E>(
    document: DocumentRef<'doc>,
    mut visit: impl FnMut(&mut TraversalContext<'doc>, Visit<'doc>) -> Result<(), E>,
) -> Result<(), E> {
    let mut context = TraversalContext::new(document.attributes());
    walk(&mut context, StructuralRef::Document(document), &mut visit, &mut |_, _| {})
}

/// Each block of `roots` in reading order, and with `deep` what it holds (else its own content
/// alone), with the attributes in effect from `context` on, as `walk_with_attributes` reaches
/// them: the roots stand one after another in a body, outside any table cell.
///
/// # Errors
///
/// Returns the first error `visit` returns.
pub fn walk_blocks<'doc, E>(
    context: &mut TraversalContext<'doc>,
    roots: impl IntoIterator<Item = (BlockRef<'doc>, bool)>,
    mut visit: impl FnMut(&mut TraversalContext<'doc>, Visit<'doc>) -> Result<(), E>,
) -> Result<(), E> {
    for (block, deep) in roots {
        if let BlockKind::DocumentAttribute(entry) = block.kind() {
            context.apply(entry);
        }
        visit(context, Visit::Block(block))?;
        let node = StructuralRef::Block(block);
        if deep {
            walk(context, node, &mut visit, &mut |_, _| {})?;
        } else {
            for field in node.content_fields() {
                inlines(context, field.content(), &mut visit)?;
            }
        }
    }
    Ok(())
}

/// The value of `name` in effect for a block written after line `line` (1-based) of
/// `document`; `None` when it is not set there.
#[must_use]
pub fn attribute_at<'doc>(document: DocumentRef<'doc>, name: &str, line: u32) -> Option<&'doc DocumentAttributeValue<'doc>> {
    let mut context = TraversalContext::new(document.attributes());
    let found = Cell::new(context.get(name));
    let _: Result<(), Infallible> = walk(
        &mut context,
        StructuralRef::Document(document),
        &mut |context, node| {
            if let Visit::Block(block) = node
                && block.location().start().line() <= line
            {
                found.set(context.get(name));
            }
            Ok(())
        },
        &mut |context, cell| {
            if cell.location().end().line() < line {
                found.set(context.get(name));
            }
        },
    );
    found.get()
}

fn walk<'doc, E>(
    context: &mut TraversalContext<'doc>,
    node: StructuralRef<'doc>,
    visit: &mut VisitFn<'_, 'doc, E>,
    left: &mut LeftFn<'_, 'doc>,
) -> Result<(), E> {
    for field in node.content_fields() {
        inlines(context, field.content(), visit)?;
    }
    for child in node.children() {
        match child {
            StructuralRef::Block(block) => {
                if let BlockKind::DocumentAttribute(entry) = block.kind() {
                    context.apply(entry);
                }
                visit(context, Visit::Block(block))?;
                walk(context, child, visit, left)?;
            }
            StructuralRef::TableCell(cell) => {
                context.with_table_cell(cell, |context| walk(context, child, visit, left))?;
                left(context, cell);
            }
            _ => walk(context, child, visit, left)?,
        }
    }
    Ok(())
}

fn inlines<'doc, E>(context: &mut TraversalContext<'doc>, content: ContentRef<'doc>, visit: &mut VisitFn<'_, 'doc, E>) -> Result<(), E> {
    for inline in content.inlines() {
        visit(context, Visit::Inline(inline))?;
        for field in inline.content_fields() {
            inlines(context, field.content(), visit)?;
        }
    }
    Ok(())
}
