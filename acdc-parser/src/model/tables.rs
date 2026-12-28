//! Table types for `AsciiDoc` documents.

use serde::{Serialize, Serializer};

use crate::ast::AttributeValueRef;

use super::{
    AttributeName, Block, BlockMetadata, DocumentAttributeAssignment, FootnoteDefinition,
    location::Location,
};

/// The outer border applied to a table.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TableFrame {
    /// Draw all four outer edges.
    #[default]
    All,
    /// Draw only the top and bottom edges.
    Ends,
    /// Draw only the left and right edges.
    Sides,
    /// Draw no outer edge.
    None,
}

/// The rules drawn between table cells.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TableGrid {
    /// Draw rules between rows and columns.
    #[default]
    All,
    /// Draw rules only between rows.
    Rows,
    /// Draw rules only between columns.
    Columns,
    /// Draw no rules between cells.
    None,
}

/// The body rows that receive a background fill.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TableStripes {
    /// Do not fill body rows.
    #[default]
    None,
    /// Fill every body row.
    All,
    /// Fill odd body rows.
    Odd,
    /// Fill even body rows.
    Even,
    /// Fill the body row under the pointer in interactive output.
    Hover,
}

/// Table decoration resolved from the attributes at the table's source position, with each
/// value as it was written (asciidoctor writes an unknown value into the class as it stands).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct TablePresentation {
    frame: TableFrame,
    grid: TableGrid,
    stripes: TableStripes,
    written: [Option<Box<str>>; 3],
}

impl TablePresentation {
    /// Resolve local table decoration and the document defaults in effect.
    #[must_use]
    pub fn from_attributes<'value>(
        metadata: &'value BlockMetadata<'_>,
        lookup: impl FnMut(&str) -> Option<&'value crate::DocumentAttributeValue<'value>>,
    ) -> Self {
        Self::from_attribute_values(
            |name| metadata.attributes.get(name).map(AttributeValueRef::from),
            lookup,
        )
    }

    pub(crate) fn from_attribute_values<'value>(
        mut local: impl FnMut(&str) -> Option<AttributeValueRef<'value>>,
        mut lookup: impl FnMut(&str) -> Option<&'value crate::DocumentAttributeValue<'value>>,
    ) -> Self {
        let frame = resolve_table_attribute(local("frame"), &mut lookup, "table-frame");
        let grid = resolve_table_attribute(local("grid"), &mut lookup, "table-grid");
        let stripes = resolve_table_attribute(local("stripes"), &mut lookup, "table-stripes");
        Self {
            frame: frame.map_or(TableFrame::All, |value| match value {
                "all" => TableFrame::All,
                "ends" | "topbot" => TableFrame::Ends,
                "sides" => TableFrame::Sides,
                _ => TableFrame::None,
            }),
            grid: grid.map_or(TableGrid::All, |value| match value {
                "all" => TableGrid::All,
                "rows" => TableGrid::Rows,
                "cols" => TableGrid::Columns,
                _ => TableGrid::None,
            }),
            stripes: stripes.map_or(TableStripes::None, |value| match value {
                "all" => TableStripes::All,
                "odd" => TableStripes::Odd,
                "even" => TableStripes::Even,
                "hover" => TableStripes::Hover,
                _ => TableStripes::None,
            }),
            written: [frame, grid, stripes].map(|value| value.map(Box::from)),
        }
    }

    fn with_local_attributes(&self, metadata: &BlockMetadata<'_>) -> Self {
        let local = Self::from_attributes(metadata, |_| None);
        let mut written = self.written.clone();
        for (slot, name) in ["frame", "grid", "stripes"].into_iter().enumerate() {
            if metadata.attributes.contains_key(name) {
                written[slot] = local.written[slot].clone();
            }
        }
        Self {
            frame: if metadata.attributes.contains_key("frame") {
                local.frame
            } else {
                self.frame
            },
            grid: if metadata.attributes.contains_key("grid") {
                local.grid
            } else {
                self.grid
            },
            stripes: if metadata.attributes.contains_key("stripes") {
                local.stripes
            } else {
                self.stripes
            },
            written,
        }
    }

    /// The outer border applied to the table.
    #[must_use]
    pub const fn frame(&self) -> TableFrame {
        self.frame
    }

    /// The rules drawn between table cells.
    #[must_use]
    pub const fn grid(&self) -> TableGrid {
        self.grid
    }

    /// The `frame` value as written, locally or by `table-frame`; absent when neither is.
    #[must_use]
    pub fn written_frame(&self) -> Option<&str> {
        self.written[0].as_deref()
    }

    /// The `grid` value as written, locally or by `table-grid`; absent when neither is.
    #[must_use]
    pub fn written_grid(&self) -> Option<&str> {
        self.written[1].as_deref()
    }

    /// The `stripes` value as written, locally or by `table-stripes`; absent when neither is.
    #[must_use]
    pub fn written_stripes(&self) -> Option<&str> {
        self.written[2].as_deref()
    }

    /// The body rows that receive a background fill.
    #[must_use]
    pub const fn stripes(&self) -> TableStripes {
        self.stripes
    }
}

fn resolve_table_attribute<'value>(
    local: Option<AttributeValueRef<'value>>,
    lookup: &mut impl FnMut(&str) -> Option<&'value crate::DocumentAttributeValue<'value>>,
    document_name: &str,
) -> Option<&'value str> {
    if let Some(value) = local {
        return match value {
            AttributeValueRef::Text(value) => Some(value),
            AttributeValueRef::Bool(true) => Some(""),
            AttributeValueRef::Bool(false)
            | AttributeValueRef::None
            | AttributeValueRef::Content(_)
            | AttributeValueRef::ContentList(_)
            | AttributeValueRef::Tokens(_)
            | AttributeValueRef::Substitutions(_) => None,
        };
    }
    let value = lookup(document_name)?;
    if value.is_presence() {
        Some("")
    } else {
        value.text()
    }
}

/// Horizontal alignment for table cells
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HorizontalAlignment {
    #[default]
    Left,
    Center,
    Right,
}

/// Vertical alignment for table cells
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum VerticalAlignment {
    #[default]
    Top,
    Middle,
    Bottom,
}

/// Column width specification
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ColumnWidth {
    /// Proportional width (e.g., 1, 2, 3 - relative to other columns)
    Proportional(u32),
    /// Percentage width (e.g., 15%, 30%, 55%)
    Percentage(u32),
    /// Auto-width - content determines width (~)
    Auto,
}

impl Default for ColumnWidth {
    fn default() -> Self {
        ColumnWidth::Proportional(1)
    }
}

/// Column content style
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ColumnStyle {
    /// `AsciiDoc` block content (a) - supports lists, blocks, macros
    #[serde(rename = "asciidoc")]
    AsciiDoc,
    /// Default paragraph-level markup (d)
    #[default]
    Default,
    /// Emphasis/italic (e)
    Emphasis,
    /// Header styling (h)
    Header,
    /// Literal block text (l)
    Literal,
    /// Monospace font (m)
    Monospace,
    /// Strong/bold (s)
    Strong,
}

/// Column format specification for table formatting
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[non_exhaustive]
pub struct ColumnFormat {
    #[serde(default, skip_serializing_if = "is_default_halign")]
    pub(crate) halign: HorizontalAlignment,
    #[serde(default, skip_serializing_if = "is_default_valign")]
    pub(crate) valign: VerticalAlignment,
    #[serde(default, skip_serializing_if = "is_default_width")]
    pub(crate) width: ColumnWidth,
    #[serde(default, skip_serializing_if = "is_default_style")]
    pub(crate) style: ColumnStyle,
}

impl ColumnFormat {
    /// Create a new column format with default values.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the horizontal alignment.
    #[must_use]
    pub fn with_halign(mut self, halign: HorizontalAlignment) -> Self {
        self.halign = halign;
        self
    }

    /// Set the vertical alignment.
    #[must_use]
    pub fn with_valign(mut self, valign: VerticalAlignment) -> Self {
        self.valign = valign;
        self
    }

    /// Set the column width.
    #[must_use]
    pub fn with_width(mut self, width: ColumnWidth) -> Self {
        self.width = width;
        self
    }

    /// Set the column style.
    #[must_use]
    pub fn with_style(mut self, style: ColumnStyle) -> Self {
        self.style = style;
        self
    }
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_halign(h: &HorizontalAlignment) -> bool {
    *h == HorizontalAlignment::default()
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_valign(v: &VerticalAlignment) -> bool {
    *v == VerticalAlignment::default()
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_width(w: &ColumnWidth) -> bool {
    *w == ColumnWidth::default()
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_default_style(s: &ColumnStyle) -> bool {
    *s == ColumnStyle::default()
}

fn are_all_columns_default(specs: &[ColumnFormat]) -> bool {
    specs.iter().all(|s| *s == ColumnFormat::default())
}

/// A `Table` represents a table in a document.
///
/// Use [`Self::take_rows`] and [`Self::set_rows`] for owned row edits.
///
/// ```compile_fail,E0616
/// use acdc_parser::{Location, Table};
/// let mut table = Table::new(Vec::new(), Location::default());
/// table.rows.clear();
/// ```
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct Table<'a> {
    pub(crate) header: Option<TableRow<'a>>,
    pub(crate) footer: Option<TableRow<'a>>,
    pub(crate) rows: Vec<TableRow<'a>>,
    /// Column format specification for each column (alignment, width, style)
    /// Skipped if all columns have default format
    #[serde(default, skip_serializing_if = "are_all_columns_default")]
    pub(crate) columns: Vec<ColumnFormat>,
    #[serde(skip)]
    presentation: Option<ResolvedTablePresentation>,
    /// How the body was read; only PSV cells register an opening anchor.
    #[serde(skip)]
    pub(crate) format: crate::blocks::table::TableFormat,
    /// The body's format as Asciidoctor names it: `psv`, `csv`, `dsv` or `tsv`.
    #[serde(skip)]
    body_format: &'static str,
    /// What separates the body's cells, as the table was read.
    #[serde(skip)]
    separator: String,
    /// The body does not open with its separator: Asciidoctor recovers
    /// (`TableMissingLeadingSeparator`), each cell taking the specifier that follows it.
    #[serde(skip)]
    missing_lead: bool,
    #[serde(skip)]
    column_sources: ColumnSources,
    pub(crate) location: Location,
}

/// Where a column's entry is written in the `cols` value, as byte ranges of that value as
/// the attribute list holds it: the record (`3*<20`), the column's own specifier after any
/// `k*` (`<20`), and its width (`20`, `20%`, `~`; empty where a width would go). Columns a
/// `k*` record makes share its ranges.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ColumnSource {
    pub(crate) record: std::ops::Range<usize>,
    pub(crate) spec: std::ops::Range<usize>,
    pub(crate) width: std::ops::Range<usize>,
}

impl ColumnSource {
    /// The whole record, a `k*` multiplier included.
    #[must_use]
    pub fn record(&self) -> std::ops::Range<usize> {
        self.record.clone()
    }

    /// The column's specifier after any `k*`.
    #[must_use]
    pub fn spec(&self) -> std::ops::Range<usize> {
        self.spec.clone()
    }

    /// The width as written; empty at the place a width would be written.
    #[must_use]
    pub fn width(&self) -> std::ops::Range<usize> {
        self.width.clone()
    }
}

/// Source positions are not what a table means: two tables read alike compare equal.
#[derive(Clone, Debug, Default)]
pub(crate) struct ColumnSources(pub(crate) Vec<ColumnSource>);

impl PartialEq for ColumnSources {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedTablePresentation {
    defaults: TablePresentation,
    value: TablePresentation,
}

impl<'a> Table<'a> {
    /// Create a new table with the given rows and location.
    #[must_use]
    pub fn new(rows: Vec<TableRow<'a>>, location: Location) -> Self {
        Self {
            header: None,
            footer: None,
            rows,
            columns: Vec::new(),
            presentation: None,
            format: crate::blocks::table::TableFormat::Psv,
            body_format: "psv",
            separator: "|".to_string(),
            missing_lead: false,
            column_sources: ColumnSources::default(),
            location,
        }
    }

    #[must_use]
    pub(crate) fn with_column_sources(mut self, sources: Vec<ColumnSource>) -> Self {
        self.column_sources = ColumnSources(sources);
        self
    }

    /// Where each column's `cols` entry is written (empty with no `cols` or a count alone).
    #[must_use]
    pub fn column_sources(&self) -> &[ColumnSource] {
        &self.column_sources.0
    }

    #[must_use]
    pub(crate) fn with_missing_lead(mut self, missing_lead: bool) -> Self {
        self.missing_lead = missing_lead;
        self
    }

    /// The body does not open with its separator: the table recovers as Asciidoctor does,
    /// each cell taking the specifier written before the separator that ends it.
    #[must_use]
    pub fn missing_lead(&self) -> bool {
        self.missing_lead
    }

    #[must_use]
    pub(crate) fn with_format(mut self, format: crate::blocks::table::TableFormat) -> Self {
        self.format = format;
        self
    }

    #[must_use]
    pub(crate) fn with_body(mut self, body_format: &'static str, separator: &str) -> Self {
        self.body_format = body_format;
        self.separator = separator.to_string();
        self
    }

    /// The body's format (Asciidoctor `Table::ParserContext`): the `format` attribute, else
    /// the delimiter line; `psv`, `csv`, `dsv` or `tsv`.
    #[must_use]
    pub fn body_format(&self) -> &'static str {
        self.body_format
    }

    /// What separates the body's cells: the `separator` attribute (`\t` a tab), else the
    /// format's own.
    #[must_use]
    pub fn separator(&self) -> &str {
        &self.separator
    }

    /// Set the header row.
    #[must_use]
    pub fn with_header(mut self, header: Option<TableRow<'a>>) -> Self {
        self.header = header;
        self
    }

    /// Set the footer row.
    #[must_use]
    pub fn with_footer(mut self, footer: Option<TableRow<'a>>) -> Self {
        self.footer = footer;
        self
    }

    /// Set the column format specifications.
    #[must_use]
    pub fn with_columns(mut self, columns: Vec<ColumnFormat>) -> Self {
        self.columns = columns;
        self
    }

    #[must_use]
    pub(crate) fn with_presentation(
        mut self,
        metadata: &BlockMetadata<'_>,
        defaults: TablePresentation,
    ) -> Self {
        let value = defaults.with_local_attributes(metadata);
        self.presentation = Some(ResolvedTablePresentation { defaults, value });
        self
    }

    pub(super) fn refresh_presentation(&mut self, metadata: &BlockMetadata<'_>) {
        if let Some(presentation) = &mut self.presentation {
            presentation.value = presentation.defaults.with_local_attributes(metadata);
        }
    }

    /// Table decoration that overrides converter defaults, if present.
    #[must_use]
    pub fn presentation(&self) -> Option<TablePresentation> {
        self.presentation.as_ref().map(|presentation| presentation.value.clone())
    }
}

/// A row in a table, containing one or more columns (cells).
///
/// ```
/// # use acdc_parser::ast::TableRowRef;
/// fn count_cells(row: TableRowRef<'_>) -> usize {
///     row.cells().count()
/// }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct TableRow<'a> {
    /// The cells in this row (one per table column).
    pub(crate) columns: Vec<TableCell<'a>>,
}

impl<'a> TableRow<'a> {
    /// Create a new table row with the given cells.
    #[must_use]
    pub fn new(cells: Vec<TableCell<'a>>) -> Self {
        Self { columns: cells }
    }
}

/// A cell within a table row.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[non_exhaustive]
pub struct TableCell<'a> {
    // Native occurrences own bodies; this marker preserves the catalog boundary.
    #[serde(
        rename = "footnote_scope",
        skip_serializing_if = "Option::is_none",
        serialize_with = "serialize_footnote_scope"
    )]
    pub(crate) footnotes: Option<Vec<FootnoteDefinition<'a>>>,
    #[serde(skip)]
    pub(crate) initial_attributes: Vec<(AttributeName<'a>, DocumentAttributeAssignment<'a>)>,
    pub(crate) content: Vec<Block<'a>>,
    /// Number of columns this cell spans (default 1).
    /// Specified in `AsciiDoc` with `n+|` syntax (e.g., `2+|` for colspan=2).
    #[serde(skip_serializing_if = "is_default_span")]
    pub(crate) colspan: usize,
    /// Number of rows this cell spans (default 1).
    /// Specified in `AsciiDoc` with `.n+|` syntax (e.g., `.2+|` for rowspan=2).
    #[serde(skip_serializing_if = "is_default_span")]
    pub(crate) rowspan: usize,
    /// Cell-level horizontal alignment override.
    /// Specified with `<`, `^`, or `>` in cell specifier (e.g., `^|` for center).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) halign: Option<HorizontalAlignment>,
    /// Cell-level vertical alignment override.
    /// Specified with `.<`, `.^`, or `.>` in cell specifier (e.g., `.>|` for bottom).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) valign: Option<VerticalAlignment>,
    /// Cell-level style override.
    /// Specified with style letter after operator (e.g., `s|` for strong/bold).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) style: Option<ColumnStyle>,
    /// The cell's content in the source, trimmed. An empty cell has an empty
    /// location just past its separator (see `ParserState::create_empty_location`).
    #[serde(skip)]
    pub(crate) location: Location,
    /// The cell's opener in the source: its specifier and the delimiter after it
    /// (`.2+^.>s|`, `|`). The copies of a `N*` specifier share it. A format with no
    /// specifier opens no cell: an empty location at the cell's start.
    #[serde(skip)]
    pub(crate) spec_location: Location,
    /// While its table recovers (`missing_lead`): the specifier the cell takes, written before
    /// the separator that ends it, an empty location at that separator when there is none.
    /// None for the last cell, which the table's end closes, and in a table that does not
    /// recover.
    #[serde(skip)]
    pub(crate) taken_spec_location: Option<Location>,
    /// A CSV, TSV or DSV cell's field whole, from the separator (or line start) before it to
    /// the separator (or line end) after it; None in a PSV table.
    #[serde(skip)]
    pub(crate) field_location: Option<Location>,
    /// The field stripped as asciidoctor strips it, its quotes included.
    #[serde(skip)]
    pub(crate) field_text_location: Option<Location>,
    /// A quote opens and closes the field.
    #[serde(skip)]
    pub(crate) quoted: bool,
    /// The cell's text as read: its content trimmed and its escaped separators unescaped.
    #[serde(skip)]
    pub(crate) text: &'a str,
    /// The style the cell's own specifier writes; `style` also carries the column's.
    #[serde(skip)]
    pub(crate) own_style: Option<ColumnStyle>,
}

#[allow(
    clippy::ref_option,
    reason = "serde passes the original field by reference"
)]
fn serialize_footnote_scope<S: Serializer>(
    scope: &Option<Vec<FootnoteDefinition<'_>>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_bool(scope.is_some())
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_default_span(span: &usize) -> bool {
    *span == 1
}

impl<'a> TableCell<'a> {
    /// Attribute assignments applied before this `AsciiDoc` cell's content.
    ///
    /// These initialize the nested scope; they do not change the parent document.
    pub fn initial_attributes(
        &self,
    ) -> impl Iterator<Item = (&str, &DocumentAttributeAssignment<'a>)> {
        self.initial_attributes
            .iter()
            .map(|(name, assignment)| (name.as_ref(), assignment))
    }

    /// Create a new table column with full cell specifier options.
    #[must_use]
    pub(crate) fn with_format(
        content: Vec<Block<'a>>,
        colspan: usize,
        rowspan: usize,
        halign: Option<HorizontalAlignment>,
        valign: Option<VerticalAlignment>,
        style: Option<ColumnStyle>,
    ) -> Self {
        Self {
            initial_attributes: Vec::new(),
            footnotes: None,
            content,
            colspan,
            rowspan,
            halign,
            valign,
            style,
            location: Location::default(),
            spec_location: Location::default(),
            taken_spec_location: None,
            field_location: None,
            field_text_location: None,
            quoted: false,
            text: "",
            own_style: None,
        }
    }
}

impl<'a> Table<'a> {
    /// Replace the header, preserving a present empty row.
    pub fn set_header(&mut self, header: Option<TableRow<'a>>) {
        self.header = header;
    }

    /// Remove the header without moving a body row into its place.
    #[must_use]
    pub fn take_header(&mut self) -> Option<TableRow<'a>> {
        self.header.take()
    }

    /// Replace the footer, preserving a present empty row.
    pub fn set_footer(&mut self, footer: Option<TableRow<'a>>) {
        self.footer = footer;
    }

    /// Remove the footer without moving a body row into its place.
    #[must_use]
    pub fn take_footer(&mut self) -> Option<TableRow<'a>> {
        self.footer.take()
    }

    /// Replace prepared body rows without changing header, footer or presentation.
    pub fn set_rows(&mut self, rows: impl IntoIterator<Item = TableRow<'a>>) {
        self.rows = rows.into_iter().collect();
    }

    /// Append a body row without recalculating cell positions or spans.
    pub fn push_row(&mut self, row: TableRow<'a>) {
        self.rows.push(row);
    }

    /// Remove body rows, retaining their content and original source lifetimes.
    pub fn take_rows(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = TableRow<'a>> + ExactSizeIterator + use<'a> {
        std::mem::take(&mut self.rows).into_iter()
    }

    /// Replace column formats without reinterpreting existing cell content.
    pub fn set_columns(&mut self, columns: impl IntoIterator<Item = ColumnFormat>) {
        self.columns = columns.into_iter().collect();
    }

    /// Remove column formats without changing cell overrides or resolved content.
    pub fn take_columns(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = ColumnFormat> + ExactSizeIterator + use<> {
        std::mem::take(&mut self.columns).into_iter()
    }

    /// Replace the table body's span without relocating its cells or enclosing block.
    pub fn set_location(&mut self, location: Location) {
        self.location = location;
    }
}

impl<'a> TableRow<'a> {
    /// Replace prepared cells in row order without filling span placeholders.
    pub fn set_cells(&mut self, cells: impl IntoIterator<Item = TableCell<'a>>) {
        self.columns = cells.into_iter().collect();
    }

    /// Append a cell without recalculating neighboring cell positions.
    pub fn push_cell(&mut self, cell: TableCell<'a>) {
        self.columns.push(cell);
    }

    /// Remove cells, retaining their original source lifetimes and scope snapshots.
    pub fn take_cells(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = TableCell<'a>> + ExactSizeIterator + use<'a> {
        std::mem::take(&mut self.columns).into_iter()
    }
}

impl<'a> TableCell<'a> {
    /// Replace this cell's prepared footnote catalog without registering occurrences.
    /// `Some`, including an empty catalog, makes the cell an independent owner.
    /// `None` uses the containing owner. Style changes do not change this boundary.
    pub fn set_footnotes(&mut self, definitions: Option<Vec<FootnoteDefinition<'a>>>) {
        self.footnotes = definitions;
    }

    /// Remove the cell's footnote ownership and return its retained definitions.
    #[must_use]
    pub fn take_footnotes(&mut self) -> Option<Vec<FootnoteDefinition<'a>>> {
        self.footnotes.take()
    }

    /// Construct an unspanned cell from prepared blocks, without a nested scope snapshot.
    #[must_use]
    pub fn new(content: Vec<Block<'a>>) -> Self {
        Self::with_format(content, 1, 1, None, None, None)
    }

    /// Replace prepared blocks without replaying the cell's initial assignments.
    pub fn set_blocks(&mut self, content: impl IntoIterator<Item = Block<'a>>) {
        self.content = content.into_iter().collect();
    }

    /// Append a prepared block without replaying assignments or registering content.
    pub fn push_block(&mut self, block: Block<'a>) {
        self.content.push(block);
    }

    /// Remove blocks, retaining their original source lifetimes and the cell's scope snapshot.
    pub fn take_blocks(
        &mut self,
    ) -> impl DoubleEndedIterator<Item = Block<'a>> + ExactSizeIterator + use<'a> {
        std::mem::take(&mut self.content).into_iter()
    }

    /// Place a cell no specifier opens: its content, and the empty place at its start. An empty
    /// place ends at the character before it.
    pub fn set_location(&mut self, content: Location, start: Location) {
        self.location = content;
        self.spec_location = start;
    }

    /// Replace the retained column span without rebuilding the table grid.
    pub fn set_colspan(&mut self, colspan: usize) {
        self.colspan = colspan;
    }

    /// Replace the retained row span without rebuilding the table grid.
    pub fn set_rowspan(&mut self, rowspan: usize) {
        self.rowspan = rowspan;
    }

    /// Replace the cell's horizontal alignment override.
    pub fn set_halign(&mut self, halign: Option<HorizontalAlignment>) {
        self.halign = halign;
    }

    /// Replace the cell's vertical alignment override.
    pub fn set_valign(&mut self, valign: Option<VerticalAlignment>) {
        self.valign = valign;
    }

    /// Replace the retained style without reinterpreting already prepared content.
    pub fn set_style(&mut self, style: Option<ColumnStyle>) {
        self.style = style;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_built_outside_is_placed() {
        let at = |start: usize, end: usize| Location {
            absolute_start: start,
            absolute_end: end,
            ..Location::default()
        };
        let mut cell = TableCell::new(Vec::new());
        cell.set_location(at(9, 12), at(9, 8));
        assert_eq!((&cell.location, &cell.spec_location), (&at(9, 12), &at(9, 8)));
        assert_eq!((cell.taken_spec_location, cell.field_location), (None, None));
    }
}
