use std::io::Write;

use acdc_converters_core::{TraversalContext, list::OrderedListNumbering};
use acdc_parser::{
    ListItemCheckedStatus,
    ast::{
        AttributeValueRef, BlockKind, BlockRef, CalloutListRef, DescriptionListDefinitionRef,
        DescriptionListRef, DescriptionListTermRef, ListItemRef, OrderedListRef, UnorderedListRef,
    },
};

use crate::{Error, HtmlVariant, HtmlVisitor, RunField, build_class, write_element_id};

/// Check if any list item has a checkbox
fn has_checklist_items<'doc>(mut items: impl Iterator<Item = ListItemRef<'doc>>) -> bool {
    items.any(|item| item.checked().is_some())
}

/// Map a numbering style to its CSS class and `<ol type>` value. The `(class, type)`
/// pairs match asciidoctor.
fn numbering_class_and_type(
    numbering: OrderedListNumbering,
) -> (&'static str, Option<&'static str>) {
    match numbering {
        OrderedListNumbering::Arabic => ("arabic", None),
        OrderedListNumbering::Decimal => ("decimal", None),
        OrderedListNumbering::LowerAlpha => ("loweralpha", Some("a")),
        OrderedListNumbering::UpperAlpha => ("upperalpha", Some("A")),
        OrderedListNumbering::LowerRoman => ("lowerroman", Some("i")),
        OrderedListNumbering::UpperRoman => ("upperroman", Some("I")),
        OrderedListNumbering::LowerGreek => ("lowergreek", None),
    }
}

/// An ordered list's CSS class and optional `<ol type>` value, as asciidoctor's `convert_olist`
/// writes them: an explicit style as written, else the style its `marker` names.
#[must_use]
pub fn ordered_list_class_and_type<'s>(style: Option<&'s str>, marker: &str) -> (&'s str, Option<&'static str>) {
    if let Some(style) = style {
        return match OrderedListNumbering::from_explicit_style(style) {
            Some(numbering) => numbering_class_and_type(numbering),
            None => (style, None),
        };
    }
    let (class, type_attr) = numbering_class_and_type(OrderedListNumbering::for_marker(marker));
    (class, type_attr.filter(|_| OrderedListNumbering::marker_writes_type(marker)))
}

impl<'a, W: Write> HtmlVisitor<'a, '_, W> {
    pub(crate) fn render_unordered_list(
        &mut self,
        traversal: &mut TraversalContext<'a>,
        list: UnorderedListRef<'a>,
        section_style: Option<&str>,
    ) -> Result<(), Error> {
        let data = list;
        let is_checklist = has_checklist_items(data.items());
        let is_bibliography = section_style == Some("bibliography");

        let semantic = self.converter.variant() == HtmlVariant::Semantic;
        let has_title = data.title().is_some();

        // Semantic mode: use <section> for titled, <div> otherwise
        let wrapper_tag = if semantic && has_title {
            "section"
        } else {
            "div"
        };
        write!(self.writer, "<{wrapper_tag}")?;
        if let Some(id) = data.id() {
            crate::write_element_id(&mut self.writer, Some(id))?;
        }
        let mut wrapper_class = String::from("ulist");
        if is_checklist && !semantic {
            wrapper_class.push_str(" checklist");
        }
        if is_bibliography {
            wrapper_class.push_str(" bibliography");
        }
        if let Some(style) = data.style()
            && !wrapper_class.split_whitespace().any(|class| class == style)
        {
            wrapper_class.push(' ');
            wrapper_class.push_str(style);
        }
        wrapper_class = build_class(&wrapper_class, data.roles().iter());
        writeln!(self.writer, " class=\"{wrapper_class}\">")?;
        if semantic && has_title {
            self.render_title_content(
                traversal,
                data.title(),
                "<h6 class=\"block-title\">",
                "</h6>\n",
            )?;
        } else {
            self.render_title_content(
                traversal,
                data.title(),
                "<div class=\"title\">",
                "</div>\n",
            )?;
        }

        if is_checklist && semantic {
            writeln!(self.writer, "<ul class=\"task-list\">")?;
        } else if is_checklist {
            writeln!(self.writer, "<ul class=\"checklist\">")?;
        } else if is_bibliography {
            writeln!(self.writer, "<ul class=\"bibliography\">")?;
        } else if let Some(style) = data.style() {
            writeln!(self.writer, "<ul class=\"{style}\">")?;
        } else {
            writeln!(self.writer, "<ul>")?;
        }
        render_list_items(
            traversal,
            data.items(),
            self,
            self.render_options.glyph_export || data.options().contains("interactive"),
        )?;
        writeln!(self.writer, "</ul>")?;
        writeln!(self.writer, "</{wrapper_tag}>")?;
        Ok(())
    }

    pub(crate) fn render_ordered_list(
        &mut self,
        traversal: &mut TraversalContext<'a>,
        list: OrderedListRef<'a>,
    ) -> Result<(), Error> {
        let data = list;
        let (style, type_attr) = ordered_list_class_and_type(data.style(), data.marker());

        let semantic = self.converter.variant() == HtmlVariant::Semantic;
        let has_title = data.title().is_some();

        // Semantic mode: use <section> for titled, <div> otherwise
        let wrapper_tag = if semantic && has_title {
            "section"
        } else {
            "div"
        };
        write!(self.writer, "<{wrapper_tag}")?;
        if let Some(id) = data.id() {
            crate::write_element_id(&mut self.writer, Some(id))?;
        }
        let class = build_class(&format!("olist {style}"), data.roles().iter());
        writeln!(self.writer, " class=\"{class}\">")?;
        if semantic && has_title {
            self.render_title_content(
                traversal,
                data.title(),
                "<h6 class=\"block-title\">",
                "</h6>\n",
            )?;
        } else {
            self.render_title_content(
                traversal,
                data.title(),
                "<div class=\"title\">",
                "</div>\n",
            )?;
        }

        write!(self.writer, "<ol class=\"{style}\"")?;
        if let Some(value) = type_attr {
            write!(self.writer, " type=\"{value}\"")?;
        }
        if let Some(start) = data
            .attributes()
            .get("start")
            .and_then(AttributeValueRef::as_str)
            .and_then(|start| start.parse::<usize>().ok())
            .filter(|start| *start > 0)
        {
            write!(self.writer, " start=\"{start}\"")?;
        }
        if data.options().contains("reversed") {
            write!(self.writer, " reversed")?;
        }
        writeln!(self.writer, ">")?;
        render_list_items(
            traversal,
            data.items(),
            self,
            self.render_options.glyph_export || data.options().contains("interactive"),
        )?;
        writeln!(self.writer, "</ol>")?;
        writeln!(self.writer, "</{wrapper_tag}>")?;
        Ok(())
    }

    pub(crate) fn render_callout_list(
        &mut self,
        traversal: &mut TraversalContext<'a>,
        list: CalloutListRef<'a>,
    ) -> Result<(), Error> {
        let data = list;
        if self.converter.variant() == HtmlVariant::Semantic {
            return visit_callout_list_semantic(traversal, list, self);
        }

        let class = build_class("colist arabic", data.roles().iter());
        write!(self.writer, "<div")?;
        write_element_id(&mut self.writer, data.id())?;
        writeln!(self.writer, " class=\"{class}\">")?;
        self.render_title_content(traversal, data.title(), "<div class=\"title\">", "</div>\n")?;

        if crate::callouts::font_icons(traversal) {
            writeln!(self.writer, "<table>")?;

            for item_data in data.items() {
                let num = item_data.callout().number();
                if self.glyph_markers {
                    crate::glyph_markers::open_item(&mut self.writer, item_data.location())?;
                }
                writeln!(self.writer, "<tr>")?;
                writeln!(
                    self.writer,
                    "<td><i class=\"conum\" data-value=\"{num}\"></i><b>{num}</b></td>"
                )?;
                write!(self.writer, "<td>")?;
                self.visit_field(traversal, item_data.principal(), RunField::Principal)?;
                for block in item_data.blocks() {
                    traversal.visit_block(self, block)?;
                }
                writeln!(self.writer, "</td>")?;
                writeln!(self.writer, "</tr>")?;
                if self.glyph_markers {
                    crate::glyph_markers::close_item(&mut self.writer)?;
                }
            }

            writeln!(self.writer, "</table>")?;
        } else {
            writeln!(self.writer, "<ol>")?;

            for item_data in data.items() {
                if self.glyph_markers {
                    crate::glyph_markers::open_item(&mut self.writer, item_data.location())?;
                }
                write!(self.writer, "<li>")?;
                write!(self.writer, "<p>")?;
                self.visit_field(traversal, item_data.principal(), RunField::Principal)?;
                write!(self.writer, "</p>")?;
                for block in item_data.blocks() {
                    traversal.visit_block(self, block)?;
                }
                writeln!(self.writer, "</li>")?;
                if self.glyph_markers {
                    crate::glyph_markers::close_item(&mut self.writer)?;
                }
            }

            writeln!(self.writer, "</ol>")?;
        }

        writeln!(self.writer, "</div>")?;
        Ok(())
    }
}

fn visit_callout_list_semantic<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    list: CalloutListRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    let data = list;
    let has_title = data.title().is_some();
    if has_title {
        let writer = visitor.writer_mut();
        let class = build_class("colist arabic", data.roles().iter());
        write!(writer, "<section")?;
        write_element_id(writer, data.id())?;
        writeln!(writer, " class=\"{class}\">")?;
        let _ = writer;
        visitor.render_title_content(
            traversal,
            data.title(),
            "<h6 class=\"block-title\">",
            "</h6>\n",
        )?;
        writeln!(visitor.writer_mut(), "<ol class=\"callout-list arabic\">")?;
    } else {
        let writer = visitor.writer_mut();
        let class = build_class("callout-list arabic", data.roles().iter());
        write!(writer, "<ol")?;
        write_element_id(writer, data.id())?;
        writeln!(writer, " class=\"{class}\">")?;
    }

    for item_data in data.items() {
        let writer = visitor.writer_mut();
        write!(writer, "<li>")?;
        let _ = writer;
        visitor.visit_field(traversal, item_data.principal(), RunField::Principal)?;
        for block in item_data.blocks() {
            traversal.visit_block(visitor, block)?;
        }
        let writer = visitor.writer_mut();
        writeln!(writer, "</li>")?;
    }

    let writer = visitor.writer_mut();
    writeln!(writer, "</ol>")?;
    if has_title {
        writeln!(writer, "</section>")?;
    }
    Ok(())
}

/// Render a list's items in order. The parser nests lists, so an item's level
/// doesn't affect its placement. `interactive` applies only to this list.
#[tracing::instrument(skip(visitor, traversal, items))]
fn render_list_items<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    items: impl Iterator<Item = ListItemRef<'a>>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
    interactive: bool,
) -> Result<(), Error> {
    let semantic = visitor.converter.variant() == HtmlVariant::Semantic;
    for item in items {
        let markers = visitor.glyph_markers;
        if markers {
            crate::glyph_markers::open_item(visitor.writer_mut(), item.location())?;
        }
        render_list_item_content(traversal, item, visitor, interactive, semantic)?;
        writeln!(visitor.writer_mut(), "</li>")?;
        if markers {
            crate::glyph_markers::close_item(visitor.writer_mut())?;
        }
    }
    Ok(())
}

/// Render the opening `<li>` tag, principal text, and attached blocks of a list item.
fn render_list_item_content<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    item: ListItemRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
    interactive: bool,
    semantic: bool,
) -> Result<(), Error> {
    let wrap_li_in_p = !semantic;
    let data = item;
    let writer = visitor.writer_mut();
    if semantic && data.checked().is_some() {
        writeln!(writer, "<li class=\"task-list-item\">")?;
    } else {
        writeln!(writer, "<li>")?;
    }
    // asciidoctor draws an item's text in its `p` even when the text is empty (html5.rb
    // `convert_ulist` / `convert_olist`).
    if wrap_li_in_p || !data.principal().is_empty() || data.checked().is_some() {
        if wrap_li_in_p {
            write!(writer, "<p>")?;
        }
        render_checked_status(data.checked().as_ref(), writer, semantic, interactive)?;
        let _ = writer;
        visitor.visit_field(traversal, data.principal(), RunField::Principal)?;
        let writer = visitor.writer_mut();
        if wrap_li_in_p {
            writeln!(writer, "</p>")?;
        }
        let _ = writer;
    } else {
        let _ = writer;
    }
    for block in data.blocks() {
        traversal.visit_block(visitor, block)?;
    }
    Ok(())
}

impl<'a, W: Write> HtmlVisitor<'a, '_, W> {
    pub(crate) fn render_description_list(
        &mut self,
        traversal: &mut TraversalContext<'a>,
        list: DescriptionListRef<'a>,
    ) -> Result<(), Error> {
        let data = list;
        let semantic = self.converter.variant() == HtmlVariant::Semantic;

        if semantic {
            return visit_description_list_semantic(traversal, list, self);
        }

        // Start the description list outer div
        write!(self.writer, "<div")?;
        if let Some(id) = data.id() {
            crate::write_element_id(&mut self.writer, Some(id))?;
        }

        match data.style() {
            Some("horizontal") => visit_horizontal_description_list(traversal, list, self)?,
            Some("qanda") => visit_qanda_list(traversal, list, self)?,
            Some(_) | None => visit_standard_description_list(traversal, list, self)?,
        }

        // Close the description list
        writeln!(self.writer, "</div>")?;
        Ok(())
    }
}

/// Renders a horizontal description list as an HTML table with `hdlist` class.
/// This matches asciidoctor's output for `[horizontal]` style description lists.
fn visit_horizontal_description_list<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    list: DescriptionListRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    let data = list;
    let writer = visitor.writer_mut();

    let class = build_class("hdlist", data.roles().iter());
    writeln!(writer, " class=\"{class}\">")?;
    let _ = writer;
    visitor.render_title_content(traversal, data.title(), "<div class=\"title\">", "</div>\n")?;
    let mut writer = visitor.writer_mut();
    writeln!(writer, "<table>")?;
    // asciidoctor's html5 converter: either width written gives both columns a `<col>`.
    let width = |name: &str| data.attributes().get(name).and_then(AttributeValueRef::as_str);
    let (label, item) = (width("labelwidth"), width("itemwidth"));
    if label.is_some() || item.is_some() {
        writeln!(writer, "<colgroup>")?;
        for w in [label, item] {
            match w {
                Some(w) => writeln!(writer, "<col style=\"width: {}%;\">", w.strip_suffix('%').unwrap_or(w))?,
                None => writeln!(writer, "<col>")?,
            }
        }
        writeln!(writer, "</colgroup>")?;
    }
    let _ = writer;

    for item in data.items() {
        if visitor.glyph_markers {
            crate::glyph_markers::open_item(&mut visitor.writer, item.location())?;
        }
        writeln!(visitor.writer, "<tr>\n<td class=\"hdlist1\">")?;
        for (index, term) in item.terms().enumerate() {
            if index > 0 {
                writeln!(visitor.writer, "<br>")?;
            }
            render_description_term(traversal, term, index, visitor)?;
        }
        writeln!(visitor.writer, "</td>\n<td class=\"hdlist2\">")?;
        if let Some(definition) = item.definition() {
            render_definition(traversal, definition, visitor)?;
        }
        writeln!(visitor.writer, "</td>\n</tr>")?;
        if visitor.glyph_markers {
            crate::glyph_markers::close_item(&mut visitor.writer)?;
        }
    }

    writer = visitor.writer_mut();
    writeln!(writer, "</table>")?;
    Ok(())
}

/// Renders a standard description list as an HTML `<dl>` with `dlist` class.
fn visit_standard_description_list<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    list: DescriptionListRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    let data = list;
    let writer = visitor.writer_mut();

    // Check for ordered/unordered style (affects dt class)
    let is_marker_style = data
        .style()
        .is_some_and(|s| s == "ordered" || s == "unordered");

    // Build class including style if present
    let base_class = if let Some(style) = data.style() {
        format!("dlist {style}")
    } else {
        "dlist".to_string()
    };
    let class = build_class(&base_class, data.roles().iter());
    writeln!(writer, " class=\"{class}\">")?;
    let _ = writer;
    visitor.render_title_content(traversal, data.title(), "<div class=\"title\">", "</div>\n")?;
    let mut writer = visitor.writer_mut();
    writeln!(writer, "<dl>")?;
    let _ = writer;

    for item in data.items() {
        if visitor.glyph_markers {
            crate::glyph_markers::open_item(&mut visitor.writer, item.location())?;
        }
        for (index, term) in item.terms().enumerate() {
            if is_marker_style {
                write!(visitor.writer, "<dt>")?;
            } else {
                write!(visitor.writer, "<dt class=\"hdlist1\">")?;
            }
            render_description_term(traversal, term, index, visitor)?;
            writeln!(visitor.writer, "</dt>")?;
        }
        if let Some(definition) = item.definition() {
            writeln!(visitor.writer, "<dd>")?;
            render_definition(traversal, definition, visitor)?;
            writeln!(visitor.writer, "</dd>")?;
        }
        if visitor.glyph_markers {
            crate::glyph_markers::close_item(&mut visitor.writer)?;
        }
    }

    writer = visitor.writer_mut();
    writeln!(writer, "</dl>")?;
    Ok(())
}

/// Renders a Q&A list as a numbered list with each question in italics,
/// matching asciidoctor. Like asciidoctor, it ignores `start` and `%reversed`.
fn visit_qanda_list<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    list: DescriptionListRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    let class = build_class("qlist qanda", list.roles().iter());
    writeln!(visitor.writer, " class=\"{class}\">")?;
    visitor.render_title_content(traversal, list.title(), "<div class=\"title\">", "</div>\n")?;
    writeln!(visitor.writer, "<ol>")?;
    for item in list.items() {
        if visitor.glyph_markers {
            crate::glyph_markers::open_item(&mut visitor.writer, item.location())?;
        }
        writeln!(visitor.writer, "<li>")?;
        for (index, term) in item.terms().enumerate() {
            write!(visitor.writer, "<p><em>")?;
            render_description_term(traversal, term, index, visitor)?;
            writeln!(visitor.writer, "</em></p>")?;
        }
        if let Some(definition) = item.definition() {
            render_definition(traversal, definition, visitor)?;
        }
        writeln!(visitor.writer, "</li>")?;
        if visitor.glyph_markers {
            crate::glyph_markers::close_item(&mut visitor.writer)?;
        }
    }
    writeln!(visitor.writer, "</ol>")?;
    Ok(())
}

/// Renders a definition's principal text as a paragraph, followed by its
/// attached blocks.
fn render_definition<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    definition: DescriptionListDefinitionRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    if let Some(principal) = definition.principal() {
        write!(visitor.writer, "<p>")?;
        visitor.visit_field(traversal, principal, RunField::Definition)?;
        writeln!(visitor.writer, "</p>")?;
    }
    for block in definition.blocks() {
        traversal.visit_block(visitor, block)?;
    }
    Ok(())
}

fn render_description_term<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    term: DescriptionListTermRef<'a>,
    index: usize,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    for anchor in term.anchors() {
        write!(visitor.writer, "<a")?;
        write_element_id(&mut visitor.writer, Some(anchor.element_id()))?;
        write!(visitor.writer, "></a>")?;
    }
    visitor.visit_field(traversal, term.content(), RunField::Term(index))
}

fn render_description_items_semantic<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    list: DescriptionListRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    for item in list.items() {
        for (index, term) in item.terms().enumerate() {
            writeln!(visitor.writer, "<dt>")?;
            render_description_term(traversal, term, index, visitor)?;
            writeln!(visitor.writer, "</dt>")?;
        }
        if let Some(definition) = item.definition() {
            writeln!(visitor.writer, "<dd>")?;
            if let Some(principal) = definition.principal() {
                if definition.blocks().next().is_none() {
                    visitor.visit_field(traversal, principal, RunField::Definition)?;
                } else {
                    write!(visitor.writer, "<p>")?;
                    visitor.visit_field(traversal, principal, RunField::Definition)?;
                    writeln!(visitor.writer, "</p>")?;
                }
            }
            for block in definition.blocks() {
                render_block_in_semantic_list_context(traversal, block, visitor)?;
            }
            writeln!(visitor.writer, "</dd>")?;
        }
    }
    Ok(())
}

/// Render a block inside a list item in semantic mode.
/// In semantic mode, list blocks (ulist, olist, dlist) inside list items
/// should not have their outer wrapper div/section — just the bare list element.
fn render_block_in_semantic_list_context<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    block: BlockRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    if let BlockKind::UnorderedList(list) = block.kind() {
        render_bare_ulist_semantic(traversal, list, visitor)
    } else if let BlockKind::OrderedList(list) = block.kind() {
        render_bare_olist_semantic(traversal, list, visitor)
    } else if let BlockKind::DescriptionList(list) = block.kind() {
        render_bare_dlist_semantic(traversal, list, visitor)
    } else {
        traversal.visit_block(visitor, block)
    }
}

/// Render an unordered list without the wrapper div/section (bare `<ul>` only).
fn render_bare_ulist_semantic<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    list: UnorderedListRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    let data = list;
    let is_checklist = has_checklist_items(data.items());

    if is_checklist {
        writeln!(visitor.writer, "<ul class=\"task-list\">")?;
    } else if let Some(style) = data.style() {
        writeln!(visitor.writer, "<ul class=\"{style}\">")?;
    } else {
        writeln!(visitor.writer, "<ul>")?;
    }
    render_list_items(
        traversal,
        data.items(),
        visitor,
        visitor.render_options.glyph_export || data.options().contains("interactive"),
    )?;
    writeln!(visitor.writer, "</ul>")?;
    Ok(())
}

/// Render an ordered list without the wrapper div/section (bare `<ol>` only).
fn render_bare_olist_semantic<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    list: OrderedListRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    let data = list;
    let (style, type_attr) = ordered_list_class_and_type(data.style(), data.marker());

    if let Some(t) = type_attr {
        writeln!(visitor.writer, "<ol class=\"{style}\" type=\"{t}\">")?;
    } else {
        writeln!(visitor.writer, "<ol class=\"{style}\">")?;
    }
    render_list_items(
        traversal,
        data.items(),
        visitor,
        visitor.render_options.glyph_export || data.options().contains("interactive"),
    )?;
    writeln!(visitor.writer, "</ol>")?;
    Ok(())
}

/// Render a description list without the wrapper div/section (bare `<dl>` only).
fn render_bare_dlist_semantic<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    list: DescriptionListRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    let data = list;
    writeln!(visitor.writer, "<dl>")?;

    render_description_items_semantic(traversal, data, visitor)?;

    writeln!(visitor.writer, "</dl>")?;
    Ok(())
}

/// Render a description list in semantic HTML5 mode.
/// Key differences from standard mode:
/// - No `hdlist1` class on `<dt>` elements
/// - `<section>` wrapper for titled lists, `<div>` for untitled
/// - `<h6 class="block-title">` for titles
/// - qanda style gets `role="doc-qna"` and `<dl class="qanda">`
/// - horizontal style uses `<dl class="horizontal">` instead of `<table>`
/// - Simple `<dd>` text not wrapped in `<p>` unless there are also blocks
fn visit_description_list_semantic<'a, W: Write>(
    traversal: &mut TraversalContext<'a>,
    list: DescriptionListRef<'a>,
    visitor: &mut HtmlVisitor<'a, '_, W>,
) -> Result<(), Error> {
    let data = list;
    let has_title = data.title().is_some();
    let is_qanda = data.style() == Some("qanda");
    let is_horizontal = data.style() == Some("horizontal");

    // Build wrapper class
    let base_class = if let Some(style) = data.style() {
        format!("dlist {style}")
    } else {
        "dlist".to_string()
    };
    let class = build_class(&base_class, data.roles().iter());

    let wrapper_tag = if has_title { "section" } else { "div" };
    write!(visitor.writer, "<{wrapper_tag}")?;
    if let Some(id) = data.id() {
        crate::write_element_id(&mut visitor.writer, Some(id))?;
    }
    write!(visitor.writer, " class=\"{class}\"")?;
    if is_qanda {
        write!(visitor.writer, " role=\"doc-qna\"")?;
    }
    writeln!(visitor.writer, ">")?;

    if has_title {
        visitor.render_title_content(
            traversal,
            data.title(),
            "<h6 class=\"block-title\">",
            "</h6>\n",
        )?;
    }

    // Inner <dl> with optional class
    if is_qanda {
        writeln!(visitor.writer, "<dl class=\"qanda\">")?;
    } else if is_horizontal {
        writeln!(visitor.writer, "<dl class=\"horizontal\">")?;
    } else {
        writeln!(visitor.writer, "<dl>")?;
    }

    render_description_items_semantic(traversal, data, visitor)?;

    writeln!(visitor.writer, "</dl>")?;
    writeln!(visitor.writer, "</{wrapper_tag}>")?;
    Ok(())
}

#[tracing::instrument(skip(w))]
fn render_checked_status<W: Write + ?Sized>(
    checked: Option<&ListItemCheckedStatus>,
    w: &mut W,
    semantic: bool,
    interactive: bool,
) -> Result<(), Error> {
    let (checked_attribute, completed, symbol) = match checked {
        Some(ListItemCheckedStatus::Checked) => (" checked", "1", "&#10003; "),
        Some(ListItemCheckedStatus::Unchecked) => ("", "0", "&#10063; "),
        Some(_) | None => return Ok(()),
    };
    if semantic || interactive {
        let class = if semantic {
            " class=\"task-list-item-checkbox\""
        } else {
            ""
        };
        write!(w, "<input{class} type=\"checkbox\"")?;
        if interactive {
            write!(w, " data-item-complete=\"{completed}\"")?;
        } else {
            write!(w, " disabled")?;
        }
        write!(w, "{checked_attribute}> ")?;
    } else {
        write!(w, "{symbol}")?;
    }
    Ok(())
}
