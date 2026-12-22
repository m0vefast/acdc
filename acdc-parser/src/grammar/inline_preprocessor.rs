//! Inline preprocessing state and source mapping.

mod peg;
mod recognition;

use recognition::{constrained_passthrough_end, constrained_passthrough_start};

pub(crate) use peg::inline_preprocessing;
pub(super) use recognition::has_stem_substitution_list;

use bumpalo::Bump;
use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    mem::take,
    ops::Range,
    rc::Rc,
};

use crate::{
    DocumentAttributes, Error, Location, Passthrough, PassthroughKind, Position, SourceLocation,
    Substitution, Warning, WarningKind,
    document_attribute::reference_name_len,
    grammar::{
        LineMap,
        utf8_utils::{RoundDirection, step_char},
    },
    model::substitution::parse_passthrough_substitutions,
    warning::WarningCollection,
};

/// Parser state for the inline preprocessor.
///
/// Uses `Cell` for simple values and `RefCell` for collections to support
/// interior mutability within PEG action blocks.
///
/// Position tracking uses `LineMap` (immutable, O(log n) lookups) instead of
/// incremental `PositionTracker` - we only maintain the byte offset and compute
/// line/column on demand.
#[derive(Debug)]
pub(crate) struct InlinePreprocessorParserState<'a> {
    pass_found_count: Cell<usize>,
    pub(super) passthroughs: RefCell<Vec<Passthrough<'a>>>,
    /// Current byte offset in the full document input.
    pub(crate) current_offset: Cell<usize>,
    /// Pre-computed line map for O(log n) offset→position lookups.
    pub(crate) line_map: Rc<LineMap>,
    /// Full document input (for `LineMap` position lookups).
    full_input: &'a str,
    /// Arena for interning synthesized passthrough strings produced during
    /// preprocessing (character-replacement expansions, escape-stripped text).
    pub(crate) arena: &'a Bump,
    pub(super) source_map: RefCell<SourceMap>,
    /// The substring currently being parsed.
    pub(crate) input: RefCell<&'a str>,
    substring_start_offset: Cell<usize>,
    /// Warnings collected during PEG parsing for post-parse emission.
    /// Uses `RefCell` for interior mutability in PEG action blocks.
    pub(crate) warnings: RefCell<WarningCollection>,
    /// Whether macro substitutions are enabled for this block.
    /// When `false`, `pass:[]` macros are not extracted by the preprocessor.
    macros_enabled: bool,
    /// Whether the text's passthroughs were already taken out (`ParserState::next_passthrough`).
    passthroughs_taken: bool,
    /// The placeholder number of the first passthrough this state takes.
    pub(super) first_passthrough: usize,
    /// Whether attribute substitutions are enabled in the current context.
    /// When `false`, `{attribute}` references are not expanded by the preprocessor.
    pub(crate) attributes_enabled: Cell<bool>,
    pub(super) defer_monospace: bool,
    pub(super) attribute_value_ranges: Vec<Range<usize>>,
    /// The document's counters, and where `full_input` sits in the preprocessed buffer.
    pub(super) counters: super::state::CounterSource,
    /// Whether `current_offset` counts in `full_input`: a counter takes no value where its
    /// place is unknown.
    positioned: Cell<bool>,
    /// A step that could not finish; `run` fails with it.
    pub(super) fault: Cell<Option<&'static str>>,
}

impl<'a> InlinePreprocessorParserState<'a> {
    /// Create a new inline preprocessor state.
    ///
    /// # Arguments
    /// * `input` - The substring to parse
    /// * `line_map` - Pre-computed line map for the full document
    /// * `full_input` - The full document input (for position lookups)
    /// * `arena` - Arena for interning synthesized strings
    /// * `macros_enabled` - Whether macro substitutions are active
    /// * `attributes_enabled` - Whether attribute substitutions are active
    pub(super) fn new(
        input: &'a str,
        line_map: Rc<LineMap>,
        full_input: &'a str,
        arena: &'a Bump,
        macros_enabled: bool,
        attributes_enabled: bool,
        counters: super::state::CounterSource,
    ) -> Self {
        // Where `input` starts in `full_input`, when it is a slice of it; otherwise the
        // caller places it (`set_initial_position`).
        let start = (input.as_ptr() as usize)
            .checked_sub(full_input.as_ptr() as usize)
            .filter(|start| start + input.len() <= full_input.len());
        Self {
            positioned: Cell::new(start.is_some()),
            pass_found_count: Cell::new(0),
            passthroughs: RefCell::new(Vec::new()),
            current_offset: Cell::new(start.unwrap_or(0)),
            line_map,
            full_input,
            arena,
            source_map: RefCell::new(SourceMap::default()),
            input: RefCell::new(input),
            substring_start_offset: Cell::new(start.unwrap_or(0)),
            warnings: RefCell::default(),
            macros_enabled,
            passthroughs_taken: false,
            first_passthrough: 0,
            attributes_enabled: Cell::new(attributes_enabled),
            defer_monospace: true,
            attribute_value_ranges: Vec::new(),
            counters,
            fault: Cell::new(None),
        }
    }

    /// Read text whose passthroughs were already taken out: `next` is the number its next
    /// placeholder takes.
    pub(super) fn after_passthroughs(&mut self, next: usize) {
        self.passthroughs_taken = true;
        self.first_passthrough = next;
        self.pass_found_count.set(next);
    }

    fn takes_passthroughs(&self) -> bool {
        self.macros_enabled && !self.passthroughs_taken
    }

    /// A code span read later, once quotes are: its passthroughs are taken out now, with those
    /// of the text around it, and its references stay as written.
    fn preprocess_deferred_code(
        &self,
        code: &'a str,
        document_attributes: &DocumentAttributes<'a>,
    ) -> Result<String, &'static str> {
        self.take_deferred_counters(code, document_attributes);
        let end = self.get_offset() + code.len();
        let saved_attributes = self.attributes_enabled.replace(false);
        let result = inline_preprocessing::deferred_code(code, document_attributes, self);
        self.attributes_enabled.set(saved_attributes);
        self.current_offset.set(end);
        result.map_err(|_| "could not take the passthroughs of a code span")
    }

    /// Create a new state with all substitutions enabled (macros + attributes).
    pub(super) fn new_all_enabled(
        input: &'a str,
        line_map: Rc<LineMap>,
        full_input: &'a str,
        arena: &'a Bump,
        counters: super::state::CounterSource,
    ) -> Self {
        Self::new(input, line_map, full_input, arena, true, true, counters)
    }

    fn recover_stem_substitutions(&self, source: &'a str, start: Position) -> String {
        let location = self.calculate_location(start, source, 0);
        self.add_warning(Warning::new(
            WarningKind::ContentRecovery {
                message: "Inline STEM substitution lists are not supported. Source is preserved."
                    .into(),
            },
            Some(self.source_location_for(location.absolute_start, location.absolute_end)),
        ));
        let placeholder = format!("���{}���", self.pass_found_count.get());
        self.source_map.borrow_mut().add_replacement(
            location.absolute_start,
            location.absolute_end,
            placeholder.len(),
            ProcessedKind::Passthrough,
        );
        self.passthroughs.borrow_mut().push(Passthrough {
            attribute_fragments: Box::default(),
            text: Some(source),
            substitutions: vec![Substitution::SpecialChars],
            location,
            kind: PassthroughKind::Triple,
        });
        self.pass_found_count.set(self.pass_found_count.get() + 1);
        placeholder
    }

    fn preprocess_keyboard(
        &self,
        source: &'a str,
        document_attributes: &DocumentAttributes<'a>,
    ) -> Result<String, &'static str> {
        let body = source
            .get(5..source.len() - 1)
            .ok_or("invalid keyboard source")?;
        let end = self.get_offset() + source.len();
        self.advance_by(5);
        // Scope extraction to this body so literal plus keys cannot open a
        // passthrough across adjacent keyboard macros. Attributes still expand.
        let saved_input = self.input.replace(body);
        let saved_start = self.substring_start_offset.replace(self.get_offset());
        let result = if body.is_empty() {
            Ok(String::new())
        } else {
            inline_preprocessing::content(body, document_attributes, self)
        };
        self.input.replace(saved_input);
        self.substring_start_offset.set(saved_start);
        self.current_offset.set(end);
        result
            .map(|body| format!("kbd:[{body}]"))
            .map_err(|_| "could not preprocess keyboard content")
    }

    /// Take the counters a code span left for the inline parse, in source order with the text
    /// around it: Asciidoctor substitutes attributes over the whole text after quotes
    /// (substitutors.rb:110-113). The span's own parse later reads them by place
    /// (`Counters::take`); everything else this pass produces is dropped.
    fn take_deferred_counters(&self, code: &'a str, document_attributes: &DocumentAttributes<'a>) {
        let width = code_delimiter_width(code);
        let inner = &code[width..code.len() - width];
        if !inner.contains('{') {
            return;
        }
        let start = self.get_offset() + width;
        let scratch = Self {
            pass_found_count: Cell::new(0),
            passthroughs: RefCell::default(),
            current_offset: Cell::new(start),
            line_map: self.line_map.clone(),
            full_input: self.full_input,
            arena: self.arena,
            source_map: RefCell::default(),
            input: RefCell::new(inner),
            substring_start_offset: Cell::new(start),
            warnings: RefCell::default(),
            macros_enabled: self.macros_enabled,
            passthroughs_taken: self.passthroughs_taken,
            first_passthrough: 0,
            attributes_enabled: Cell::new(self.attributes_enabled.get()),
            defer_monospace: false,
            attribute_value_ranges: self.attribute_value_ranges.clone(),
            counters: self.counters.clone(),
            positioned: Cell::new(self.positioned.get()),
            fault: Cell::new(None),
        };
        if inline_preprocessing::content(inner, document_attributes, &scratch).is_err() || scratch.fault.get().is_some() {
            self.fault.set(Some("could not take the counters of a code span"));
        }
    }

    fn preprocess_stem(
        &self,
        source: &'a str,
        document_attributes: &DocumentAttributes<'a>,
    ) -> Result<String, &'static str> {
        // Passthroughs run before STEM, but formula attributes stay literal.
        // Keep their replacements in the original document's source map.
        let end = self.get_offset() + source.len();
        let saved_input = self.input.replace(source);
        let saved_start = self.substring_start_offset.replace(self.get_offset());
        let saved_attributes = self.attributes_enabled.replace(false);
        let result = inline_preprocessing::stem_content(source, document_attributes, self);
        self.attributes_enabled.set(saved_attributes);
        self.input.replace(saved_input);
        self.substring_start_offset.set(saved_start);
        self.current_offset.set(end);
        result.map_err(|_| "could not preprocess STEM content")
    }

    /// Set the initial position for parsing a substring within the document.
    pub(super) fn set_initial_position(&mut self, _location: &Location, absolute_offset: usize) {
        self.positioned.set(true);
        self.substring_start_offset.set(absolute_offset);
        self.current_offset.set(absolute_offset);
    }

    /// Get current position using `LineMap` lookup.
    fn get_position(&self) -> Position {
        self.line_map
            .offset_to_position(self.current_offset.get(), self.full_input)
    }

    /// Get current byte offset.
    fn get_offset(&self) -> usize {
        self.current_offset.get()
    }

    /// Advance offset by string length (bytes).
    fn advance(&self, s: &str) {
        self.current_offset.set(self.current_offset.get() + s.len());
    }

    /// Advance offset by a fixed byte count.
    fn advance_by(&self, n: usize) {
        self.current_offset.set(self.current_offset.get() + n);
    }

    /// Collect a warning for post-parse emission. Deduplicates by value.
    pub(crate) fn add_warning(&self, warning: Warning) {
        self.warnings.borrow_mut().push_unique_from(warning, 0);
    }

    /// Build an inclusive diagnostic span from a half-open source range.
    fn source_location_for(&self, start_offset: usize, end_offset: usize) -> SourceLocation {
        let end_offset = if start_offset < end_offset {
            step_char(self.full_input, end_offset, RoundDirection::Backward)
        } else {
            start_offset
        };
        let start = self
            .line_map
            .offset_to_position(start_offset, self.full_input);
        let end = self
            .line_map
            .offset_to_position(end_offset, self.full_input);
        SourceLocation {
            file: None,
            location: Location {
                absolute_start: start_offset,
                absolute_end: end_offset,
                start,
                end,
            },
        }
    }

    /// Drain collected warnings (for transfer to main `ParserState`).
    pub(super) fn drain_warnings(&self) -> Vec<Warning> {
        take(&mut *self.warnings.borrow_mut()).into_vec()
    }

    fn extract_pass_macro(&self, full: &'a str, start: Position) -> String {
        let subs_end = full[5..].find('[').unwrap_or(0);
        let subs_str = &full[5..5 + subs_end];
        let content = &full[5 + subs_end + 1..full.len() - 1];
        let location = self.calculate_location(start, full, 0);
        let (content, substitutions, kind) =
            match parse_passthrough_substitutions(subs_str, "inline passthrough") {
                Ok(substitutions) => (content, substitutions, PassthroughKind::Macro),
                Err(message) => {
                    self.add_warning(Warning::new(
                        WarningKind::ContentRecovery {
                            message: message.into(),
                        },
                        Some(
                            self.source_location_for(
                                location.absolute_start,
                                location.absolute_end,
                            ),
                        ),
                    ));
                    // Protect the complete source, including bracket escapes and nested macros.
                    (
                        full,
                        vec![Substitution::SpecialChars],
                        PassthroughKind::Triple,
                    )
                }
            };
        let placeholder = format!("���{}���", self.pass_found_count.get());
        self.source_map.borrow_mut().add_replacement(
            location.absolute_start,
            location.absolute_end,
            placeholder.len(),
            ProcessedKind::Passthrough,
        );
        self.passthroughs.borrow_mut().push(Passthrough {
            attribute_fragments: Box::default(),
            text: Some(content),
            substitutions,
            location,
            kind,
        });
        self.pass_found_count.set(self.pass_found_count.get() + 1);
        placeholder
    }

    fn expand_escaped_passthrough(
        &self,
        source: &'a str,
        document_attributes: &DocumentAttributes<'a>,
        extract_single_passthroughs: bool,
    ) -> String {
        let escape_start = self.get_offset();
        let source_start = escape_start + 1;
        // Escaping `++` or `+++` skips that match, but the remaining pluses still
        // enter the constrained single-plus passthrough pass.
        let expanded = if extract_single_passthroughs {
            self.extract_single_passthroughs(source, source_start, document_attributes)
        } else {
            // The passthroughs a `+…+` holds were taken out before its escape is read.
            let held = constrained_passthrough_end(source, 0, true)
                .map(|(_, held)| held)
                .unwrap_or_default();
            let mut output = String::with_capacity(source.len());
            let mut part_start = 0;
            for range in held {
                self.append_unprotected_text(
                    &mut output,
                    &source[part_start..range.start],
                    source_start + part_start,
                    document_attributes,
                );
                output.push_str(&self.take_held_passthrough(
                    &source[range.clone()],
                    source_start + range.start,
                    document_attributes,
                ));
                part_start = range.end;
            }
            self.append_unprotected_text(
                &mut output,
                &source[part_start..],
                source_start + part_start,
                document_attributes,
            );
            self.current_offset.set(escape_start);
            output
        };

        self.source_map.borrow_mut().add_replacement(
            escape_start,
            source_start,
            0,
            ProcessedKind::Escape,
        );
        self.advance_by(source.len() + 1);
        expanded
    }

    /// Take out the `+…+` that is `source`, at `start`. The passthroughs it holds keep their
    /// own substitutions, so its text is taken in the parts around them.
    fn take_single_passthrough(
        &self,
        source: &'a str,
        start: usize,
        held: &[Range<usize>],
        document_attributes: &DocumentAttributes<'a>,
    ) -> String {
        let mut output = String::new();
        let mut part_start = 0;
        for range in held {
            output.push_str(&self.take_single_part(source, start, part_start..range.start));
            output.push_str(&self.take_held_passthrough(
                &source[range.clone()],
                start + range.start,
                document_attributes,
            ));
            part_start = range.end;
        }
        output.push_str(&self.take_single_part(source, start, part_start..source.len()));
        output
    }

    /// Take out the passthrough that is `source`, at `start`, held by a `+…+`.
    fn take_held_passthrough(
        &self,
        source: &'a str,
        start: usize,
        document_attributes: &DocumentAttributes<'a>,
    ) -> String {
        self.current_offset.set(start);
        inline_preprocessing::whole_passthrough(source, document_attributes, self).unwrap_or_else(
            |_| {
                self.fault
                    .set(Some("could not take a passthrough inside another"));
                String::new()
            },
        )
    }

    /// One part of a `+…+`; the first and the last hold its pluses.
    fn take_single_part(&self, source: &'a str, start: usize, part: Range<usize>) -> String {
        if part.is_empty() {
            return String::new();
        }
        let text = &source[part.start.max(1)..part.end.min(source.len() - 1)];
        let location = self.location_from_offsets(start + part.start, start + part.end);
        let number = self.pass_found_count.get();
        let placeholder = format!("���{number}���");
        self.source_map.borrow_mut().add_replacement(
            location.absolute_start,
            location.absolute_end,
            placeholder.len(),
            ProcessedKind::Passthrough,
        );
        self.passthroughs.borrow_mut().push(Passthrough {
            attribute_fragments: Box::default(),
            text: Some(text),
            substitutions: vec![Substitution::SpecialChars],
            location,
            kind: PassthroughKind::Single,
        });
        self.pass_found_count.set(number + 1);
        placeholder
    }

    fn extract_single_passthroughs(
        &self,
        source: &'a str,
        source_start: usize,
        document_attributes: &DocumentAttributes<'a>,
    ) -> String {
        let mut output = String::with_capacity(source.len());
        let mut copied_until = 0;
        let mut search_from = 0;

        while let Some(relative_start) = source[search_from..].find('+') {
            let start = search_from + relative_start;
            let previous = if start == 0 {
                self.full_input[..source_start.saturating_sub(1)]
                    .chars()
                    .next_back()
            } else {
                source[..start].chars().next_back()
            };
            if !constrained_passthrough_start(previous) {
                search_from = start + 1;
                continue;
            }

            let Some((end, held)) = constrained_passthrough_end(source, start, false) else {
                search_from = start + 1;
                continue;
            };

            self.append_unprotected_text(
                &mut output,
                &source[copied_until..start],
                source_start + copied_until,
                document_attributes,
            );

            let held: Vec<_> = held
                .into_iter()
                .map(|range| range.start - start..range.end - start)
                .collect();
            output.push_str(&self.take_single_passthrough(
                &source[start..=end],
                source_start + start,
                &held,
                document_attributes,
            ));

            copied_until = end + 1;
            search_from = copied_until;
        }

        self.append_unprotected_text(
            &mut output,
            &source[copied_until..],
            source_start + copied_until,
            document_attributes,
        );
        output
    }

    fn append_unprotected_text(
        &self,
        output: &mut String,
        source: &'a str,
        source_start: usize,
        document_attributes: &DocumentAttributes<'a>,
    ) {
        if !self.attributes_enabled.get() {
            output.push_str(source);
            return;
        }

        let mut copied_until = 0;
        let mut search_from = 0;
        while let Some(relative_start) = source[search_from..].find('{') {
            let start = search_from + relative_start;
            let name_len =
                reference_name_len(&source[start + 1..], document_attributes.reference_mode());
            let end = start + name_len + 2;
            if name_len == 0 || source.as_bytes().get(end - 1) != Some(&b'}') {
                search_from = start + 1;
                continue;
            }
            let name = &source[start + 1..end - 1];

            output.push_str(&source[copied_until..start]);
            let location = self.location_from_offsets(source_start + start, source_start + end);
            output.push_str(&self.expand_attribute_reference(name, location, document_attributes));
            copied_until = end;
            search_from = end;
        }
        output.push_str(&source[copied_until..]);
    }

    /// The next value of counter `name` for the reference at `at` (document.rb:567-578).
    /// The value the counter reference at `local` takes: the offset in this state's input
    /// its source map records, which the origin chain carries to the preprocessed buffer.
    /// None where it takes no value ([`super::counters::untaken`]).
    fn take_counter(&self, local: usize, body: &super::counters::CounterBody<'_>, document_attributes: &DocumentAttributes<'a>) -> Option<String> {
        let placed = if self.positioned.get() {
            self.counters.origin.to_buffer(local)
        } else {
            Err(super::state::Unplaced::Lost)
        };
        match placed {
            Ok(at) => Some(super::counters::take_reference(&self.counters.counters, at, super::counters::Reading::Text, body, document_attributes)),
            Err(why) => {
                super::counters::untaken(why);
                None
            }
        }
    }

    fn expand_attribute_reference(
        &self,
        attribute_name: &str,
        location: Location,
        document_attributes: &DocumentAttributes<'a>,
    ) -> String {
        if !self.attributes_enabled.get() {
            return format!("{{{attribute_name}}}");
        }

        // A counter sets its attribute (document.rb:576), unless the attribute is locked.
        let counted = self.counters.counters.borrow().value(attribute_name).map(str::to_string);
        if let Some(value) = counted
            && !document_attributes.is_locked(attribute_name)
        {
            self.source_map.borrow_mut().add_replacement(
                location.absolute_start,
                location.absolute_end,
                value.len(),
                ProcessedKind::Attribute,
            );
            return value;
        }

        // Built-in replacement values bypass inline parsing so `+` and `*` stay literal.
        // Explicit overrides follow the ordinary attribute substitution order.
        // https://docs.asciidoctor.org/asciidoc/latest/attributes/character-replacement-ref/
        let is_builtin_replacement = matches!(
            attribute_name,
            "lt" | "gt"
                | "amp"
                | "plus"
                | "pp"
                | "cpp"
                | "asterisk"
                | "backtick"
                | "caret"
                | "tilde"
                | "vbar"
                | "startsb"
                | "endsb"
                | "backslash"
                | "two-colons"
                | "two-semicolons"
                | "apos"
                | "quot"
        ) && !document_attributes.is_explicit(attribute_name);

        let Some(resolved) = document_attributes.get(attribute_name) else {
            return format!("{{{attribute_name}}}");
        };

        if (is_builtin_replacement || !resolved.inline_fragments().is_empty())
            && let Some(value) = resolved.as_str()
        {
            let absolute_start = location.absolute_start;
            let absolute_end = location.absolute_end;
            self.passthroughs.borrow_mut().push(Passthrough {
                attribute_fragments: resolved.inline_fragments().into(),
                text: Some(self.arena.alloc_str(value.as_ref())),
                substitutions: Vec::new(),
                location,
                kind: PassthroughKind::AttributeRef,
            });
            let placeholder = format!(
                "\u{FFFD}\u{FFFD}\u{FFFD}{}\u{FFFD}\u{FFFD}\u{FFFD}",
                self.pass_found_count.get()
            );
            self.source_map.borrow_mut().add_replacement(
                absolute_start,
                absolute_end,
                placeholder.len(),
                ProcessedKind::ReferencePassthrough,
            );
            self.pass_found_count.set(self.pass_found_count.get() + 1);
            return placeholder;
        }

        let mut value = String::new();
        let _ = resolved.write_text(&mut value);
        let raw = resolved.text_fragments();
        let kind = if document_attributes.is_document_value(attribute_name) {
            ProcessedKind::DocumentAttribute(raw.into())
        } else if raw.is_empty() {
            ProcessedKind::Attribute
        } else {
            ProcessedKind::RawAttribute(raw.into())
        };
        self.source_map.borrow_mut().add_replacement(
            location.absolute_start,
            location.absolute_end,
            value.len(),
            kind,
        );
        value
    }

    fn location_from_offsets(&self, absolute_start: usize, absolute_end: usize) -> Location {
        Location {
            absolute_start,
            absolute_end,
            start: self
                .line_map
                .offset_to_position(absolute_start, self.full_input),
            end: self
                .line_map
                .offset_to_position(absolute_end, self.full_input),
        }
    }

    /// Calculate location for a matched construct.
    ///
    /// Advances the offset by `content.len() + padding` and returns a Location
    /// spanning from the current position to the new position.
    fn calculate_location(&self, start: Position, content: &str, padding: usize) -> Location {
        let absolute_start = self.get_offset();
        self.advance(content);
        self.advance_by(padding);
        Location {
            absolute_start,
            absolute_end: self.get_offset(),
            start,
            end: self.get_position(),
        }
    }
}

#[derive(Debug)]
pub(crate) struct ProcessedContent<'a> {
    pub(crate) text: Cow<'a, str>,
    pub(crate) passthroughs: Vec<Passthrough<'a>>,
    /// The placeholder number of the first of `passthroughs`.
    pub(super) first_passthrough: usize,
    pub(super) source_map: SourceMap,
    pub(super) attribute_substitutions: crate::model::substitution::SubstitutionPlan,
}

impl<'a> ProcessedContent<'a> {
    /// Each passthrough with the number its placeholder in `text` carries.
    pub(super) fn numbered_passthroughs(&self) -> impl Iterator<Item = (usize, &Passthrough<'a>)> {
        (self.first_passthrough..).zip(&self.passthroughs)
    }
}

#[derive(Debug, Clone)]
pub(super) struct Replacement {
    pub(in crate::grammar) absolute_start: usize,
    pub(in crate::grammar) absolute_end: usize,
    pub(in crate::grammar) byte_len: usize,
    pub(in crate::grammar) kind: ProcessedKind,
}

#[derive(Debug, Clone, Default)]
pub(super) struct SourceMap {
    pub(in crate::grammar) replacements: Vec<Replacement>,
    origin: Option<Box<SourceMapOrigin>>,
}

#[derive(Debug, Clone)]
struct SourceMapOrigin {
    map: SourceMap,
    offset: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ProcessedKind {
    Attribute,
    // Declaration values have a character-escaping stage before body expansion.
    DocumentAttribute(Box<[crate::model::AttributeTextFragment]>),
    RawAttribute(Box<[crate::model::AttributeTextFragment]>),
    Escape,
    /// Removed leading whitespace maps to the first retained byte.
    Indentation,
    Passthrough,
    /// An attribute reference whose value is held back as a passthrough.
    ReferencePassthrough,
}

impl ProcessedKind {
    pub(super) const fn is_attribute(&self) -> bool {
        matches!(
            self,
            Self::Attribute | Self::DocumentAttribute(_) | Self::RawAttribute(_)
        )
    }
}

/// The delimiter width of a code span `monospace_pattern` matched: the double-backtick branch's
/// text begins and ends with ``` `` ```; a single-backtick span may begin with a backtick of
/// its content (`` ``` `` holds one backtick), and never has both ends doubled, or the
/// double-backtick branch, tried first, would have matched it.
fn code_delimiter_width(code: &str) -> usize {
    if code.len() >= 4 && code.starts_with("``") && code.ends_with("``") { 2 } else { 1 }
}

/// Convert usize to i32, logging on overflow.
fn to_signed(value: usize, context: &str) -> Result<i32, Error> {
    i32::try_from(value).map_err(|e| {
        tracing::error!(value, context, error = %e, "position overflow");
        e.into()
    })
}

/// Convert i32 back to usize, logging on underflow.
fn to_unsigned(value: i32, context: &str) -> Result<usize, Error> {
    usize::try_from(value).map_err(|e| {
        tracing::error!(value, context, error = %e, "negative position");
        e.into()
    })
}

impl SourceMap {
    /// Map through an earlier transformation after applying this map.
    pub(super) fn with_origin(mut self, map: Self, offset: usize) -> Self {
        self.origin = Some(Box::new(SourceMapOrigin { map, offset }));
        self
    }

    /// Record a substitution.
    /// - `absolute_start`: where in the original text the replaced span begins
    /// - `absolute_end`: where in the original text the replaced span ends
    /// - `replacement_length`: the byte length of the inserted replacement
    pub(super) fn add_replacement(
        &mut self,
        absolute_start: usize,
        absolute_end: usize,
        replacement_length: usize,
        kind: ProcessedKind,
    ) {
        self.replacements.push(Replacement {
            absolute_start,
            absolute_end,
            byte_len: replacement_length,
            kind,
        });
    }

    /// Map a position in the processed text back to the original source.
    pub(super) fn map_position(&self, pos: usize) -> Result<usize, Error> {
        self.map_position_with_bias(pos, false)
    }

    /// Map a token start past empty attributes, retaining nonempty reference spans.
    pub(super) fn map_token_position(&self, pos: usize) -> Result<usize, Error> {
        let mut mapped = self.map_local_position(pos, false)?;
        for replacement in &self.replacements {
            if replacement.absolute_start > mapped {
                break;
            }
            if replacement.absolute_start == mapped
                && replacement.byte_len == 0
                && replacement.kind.is_attribute()
            {
                mapped = replacement.absolute_end;
            }
        }
        if let Some(origin) = &self.origin {
            origin.map.map_token_position(mapped + origin.offset)
        } else {
            Ok(mapped)
        }
    }

    /// Map an inclusive end position in the processed text back to the original source.
    pub(super) fn map_end_position(&self, pos: usize) -> Result<usize, Error> {
        self.map_position_with_bias(pos, true)
    }

    /// Find processed-text offsets where attributes expanded to an empty string.
    pub(super) fn empty_attribute_offsets(&self, original_start: usize) -> Vec<usize> {
        // Track the same point in the original and processed coordinate spaces.
        let mut original_cursor = original_start;
        let mut processed_cursor = 0;
        let mut offsets = Vec::new();

        for replacement in &self.replacements {
            // Ignore replacements before the processed substring.
            if replacement.absolute_start < original_cursor {
                continue;
            }

            // Unchanged source bytes have the same length in both texts.
            processed_cursor += replacement.absolute_start - original_cursor;
            if replacement.kind.is_attribute() && replacement.byte_len == 0 {
                // A removed attribute occupies this zero-width processed position.
                offsets.push(processed_cursor);
            }
            // Resume after the replacement in each coordinate space.
            processed_cursor += replacement.byte_len;
            original_cursor = replacement.absolute_end;
        }

        offsets
    }

    /// Visit, in source coordinates and through every earlier transformation,
    /// where an attribute reference or removed indentation begins and ends.
    pub(super) fn for_each_piece_boundary(&self, visit: &mut dyn FnMut(usize)) -> Result<(), Error> {
        for replacement in &self.replacements {
            if replacement.kind.is_attribute() || replacement.kind == ProcessedKind::Indentation {
                for at in [replacement.absolute_start, replacement.absolute_end] {
                    visit(match &self.origin {
                        Some(origin) => origin.map.map_token_position(at + origin.offset)?,
                        None => at,
                    });
                }
            }
        }
        match &self.origin {
            Some(origin) => origin.map.for_each_piece_boundary(visit),
            None => Ok(()),
        }
    }

    /// Visit, in source coordinates and through every earlier transformation, the start and
    /// end of each attribute or counter reference this map substituted.
    pub(super) fn for_each_reference(&self, visit: &mut dyn FnMut(usize, usize)) -> Result<(), Error> {
        let place = |at: usize| match &self.origin {
            Some(origin) => origin.map.map_token_position(at + origin.offset),
            None => Ok(at),
        };
        for replacement in &self.replacements {
            if replacement.kind.is_attribute() || replacement.kind == ProcessedKind::ReferencePassthrough {
                visit(place(replacement.absolute_start)?, place(replacement.absolute_end)?);
            }
        }
        match &self.origin {
            Some(origin) => origin.map.for_each_reference(visit),
            None => Ok(()),
        }
    }

    /// Return attribute-produced spans so nested parsing preserves substitution order.
    pub(super) fn attribute_value_ranges(&self, original_start: usize) -> Vec<Range<usize>> {
        let mut original_cursor = original_start;
        let mut processed_cursor = 0;
        let mut ranges = Vec::new();

        for replacement in &self.replacements {
            if replacement.absolute_start < original_cursor {
                continue;
            }

            processed_cursor += replacement.absolute_start - original_cursor;
            if replacement.kind.is_attribute() && replacement.byte_len != 0 {
                ranges.push(processed_cursor..processed_cursor + replacement.byte_len);
            }
            processed_cursor += replacement.byte_len;
            original_cursor = replacement.absolute_end;
        }

        ranges
    }

    pub(super) fn document_attribute_ranges(&self, original_start: usize) -> Vec<Range<usize>> {
        let mut original_cursor = original_start;
        let mut processed_cursor = 0;
        let mut ranges = Vec::new();
        for replacement in &self.replacements {
            if replacement.absolute_start < original_cursor {
                continue;
            }
            processed_cursor += replacement.absolute_start - original_cursor;
            if matches!(replacement.kind, ProcessedKind::DocumentAttribute(_)) {
                ranges.push(processed_cursor..processed_cursor + replacement.byte_len);
            }
            processed_cursor += replacement.byte_len;
            original_cursor = replacement.absolute_end;
        }
        ranges
    }

    pub(super) fn prepared_attribute_ranges(
        &self,
        original_start: usize,
    ) -> Vec<crate::model::AttributeTextFragment> {
        let mut original_cursor = original_start;
        let mut processed_cursor = 0;
        let mut ranges = Vec::new();
        for replacement in &self.replacements {
            if replacement.absolute_start < original_cursor {
                continue;
            }
            processed_cursor += replacement.absolute_start - original_cursor;
            if let ProcessedKind::RawAttribute(raw) | ProcessedKind::DocumentAttribute(raw) =
                &replacement.kind
            {
                ranges.extend(
                    raw.iter()
                        .map(|fragment| crate::model::AttributeTextFragment {
                            range: fragment.range.start + processed_cursor
                                ..fragment.range.end + processed_cursor,
                            special_chars: fragment.special_chars,
                        }),
                );
            }
            processed_cursor += replacement.byte_len;
            original_cursor = replacement.absolute_end;
        }
        ranges
    }

    /// Where `pos` stands in the original text; `None` inside text a reference substituted.
    pub(super) fn place(&self, pos: usize) -> Result<Option<usize>, Error> {
        let signed_pos = to_signed(pos, "pos")?;
        let mut adjustment: i32 = 0;
        for rep in &self.replacements {
            let rep_processed_start = to_signed(rep.absolute_start, "rep.absolute_start")? + adjustment;
            let replacement_length = to_signed(rep.byte_len, "rep.byte_len")?;
            if signed_pos < rep_processed_start {
                break;
            }
            if signed_pos < rep_processed_start + replacement_length
                && (rep.kind.is_attribute() || rep.kind == ProcessedKind::ReferencePassthrough)
            {
                return Ok(None);
            }
            adjustment += replacement_length - to_signed(rep.absolute_end - rep.absolute_start, "rep.span")?;
        }
        let mapped = self.map_local_position(pos, false)?;
        match &self.origin {
            Some(origin) => origin.map.place(mapped + origin.offset),
            None => Ok(Some(mapped)),
        }
    }

    fn map_position_with_bias(&self, pos: usize, end_bias: bool) -> Result<usize, Error> {
        let mapped = self.map_local_position(pos, end_bias)?;
        if let Some(origin) = &self.origin {
            origin
                .map
                .map_position_with_bias(mapped + origin.offset, end_bias)
        } else {
            Ok(mapped)
        }
    }

    fn map_local_position(&self, pos: usize, end_bias: bool) -> Result<usize, Error> {
        let signed_pos = to_signed(pos, "pos")?;

        // The adjustment is the total number of bytes removed or added during preprocessing.
        let mut adjustment: i32 = 0;

        for rep in &self.replacements {
            let rep_start = to_signed(rep.absolute_start, "rep.absolute_start")?;
            let rep_end = to_signed(rep.absolute_end, "rep.absolute_end")?;
            let replacement_length = to_signed(rep.byte_len, "rep.byte_len")?;
            let rep_processed_start = rep_start + adjustment;
            let rep_processed_end = rep_processed_start + replacement_length;

            // Position is before this replacement - done adjusting
            if signed_pos < rep_processed_start
                || (signed_pos == rep_processed_start
                    && !end_bias
                    && rep.kind != ProcessedKind::Indentation)
            {
                break;
            }

            // Position is within this replacement
            if signed_pos < rep_processed_end {
                if end_bias {
                    return Ok(rep.absolute_end.saturating_sub(1));
                }
                return match rep.kind {
                    ProcessedKind::Attribute
                    | ProcessedKind::DocumentAttribute(_)
                    | ProcessedKind::RawAttribute(_) => {
                        // All inserted characters map to the left-most original position
                        Ok(rep.absolute_start)
                    }
                    ProcessedKind::Escape | ProcessedKind::Indentation => Ok(rep.absolute_start),
                    ProcessedKind::Passthrough | ProcessedKind::ReferencePassthrough => {
                        let mapped_pos = signed_pos - adjustment;
                        if mapped_pos >= rep_end {
                            // The marker can be longer than the original passthrough.
                            Ok(rep.absolute_end - 1)
                        } else {
                            to_unsigned(mapped_pos, "within_passthrough")
                        }
                    }
                };
            }

            // Position is past this replacement - accumulate adjustment
            adjustment += replacement_length - (rep_end - rep_start);
        }

        // Not within any replacement - apply total adjustment
        to_unsigned(signed_pos - adjustment, "final_position")
    }
}

#[cfg(test)]
#[allow(
    clippy::panic,
    clippy::indexing_slicing,
    clippy::expect_used,
    clippy::unwrap_used
)]
mod tests;
