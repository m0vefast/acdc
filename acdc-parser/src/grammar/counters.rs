//! Document counters, as Asciidoctor 2.0.26 keeps them: `{counter:name[:seed]}` and
//! `{counter2:name[:seed]}` (`Substitutors#sub_attributes`, substitutors.rb:228-232) advance
//! `Document#counter` (document.rb:567-578), whose next value is `Helpers.nextval`
//! (helpers.rb:303-311). One registry serves a document and every document nested in it
//! (document.rb:568, `@parent_document.counter`).

//!
//! Asciidoctor takes a reference's value in one of two passes. Some sites substitute while
//! parsing; after parsing, `restore_attributes` resets the attributes to the header's
//! (document.rb:541, :843), and conversion counts again from there. [`phase`] is the one
//! answer to which pass a reference belongs to.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

/// Where a counter reference stands, as far as when Asciidoctor takes its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum CounterContext {
    HeaderEntry,
    DocumentTitle,
    BodyEntry,
    BlockAttributeList,
    BlockMacroTarget,
    Reftext,
    SectionTitle { own_id: bool, sectids: bool },
    DiscreteTitle { own_id: bool, sectids: bool },
    BlockTitle { own_id: bool },
    #[default]
    Content,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Header,
    Parse,
    Convert,
}

/// When Asciidoctor 2.0.26 takes the value of a reference in `context`.
fn phase(context: CounterContext) -> Phase {
    match context {
        // parser.rb:1825, :1853 (header entries). The title line's `doctitle` (parser.rb:153-156)
        // is drawn once in this pass by `ParserState::derive_doctitle_attribute`.
        CounterContext::HeaderEntry => Phase::Header,
        // The title itself is substituted when it is converted (document.rb `doctitle`), ahead of
        // the body in a standalone page.
        CounterContext::DocumentTitle => Phase::Convert,
        // document.rb:1102-1107; parser.rb:611, :644, :665, :2059; :616, :655;
        // :1158, :1176-1184, :2052. Include targets and ifeval expressions (reader.rb:1038,
        // :1365) count in the preprocessor, which holds no counters yet (D348 ifeval row).
        CounterContext::BodyEntry
        | CounterContext::BlockAttributeList
        | CounterContext::BlockMacroTarget
        | CounterContext::Reftext => Phase::Parse,
        // parser.rb:1647-1649 and :717: a generated id converts the title; an own id converts
        // a title holding a reference.
        CounterContext::SectionTitle { own_id, sectids } | CounterContext::DiscreteTitle { own_id, sectids } => {
            if own_id || sectids { Phase::Parse } else { Phase::Convert }
        }
        // parser.rb:935-939.
        CounterContext::BlockTitle { own_id } => {
            if own_id { Phase::Parse } else { Phase::Convert }
        }
        CounterContext::Content => Phase::Convert,
    }
}

/// Which reading of a reference takes a value: the text it stands in, or the `doctitle`
/// attribute Asciidoctor derives from the document title before converting the title
/// (parser.rb:157-160), which takes the title's counters once more.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Reading {
    Text,
    DoctitleAttribute,
    /// A preprocessor directive (`ifeval`), keyed by its offset in the source it was read from.
    Directive,
}

/// `text`, an `ifeval` expression at offset `at` of its source, with its counter references
/// drawn once, in the parse pass (DECISIONS 402: before the parse, not in document order
/// among the parse pass's other references, as Asciidoctor's lazy reader takes them).
pub(crate) fn draw_directive(counters: &Rc<RefCell<Counters>>, text: &str, at: usize, attributes: &crate::DocumentAttributes<'_>) -> Option<String> {
    let _scope = CounterScope::enter(counters, CounterContext::BodyEntry);
    draw_references(counters, &super::state::InputOrigin::Buffer, text, at, attributes, Reading::Directive)
}

#[derive(Debug, Default)]
pub(crate) struct Counters {
    /// The value each reference took, by its offset in the preprocessed buffer and its
    /// reading: a reference parsed again (backtracking, a second preprocessing pass) takes
    /// the same value.
    taken: HashMap<(usize, Reading), String>,
    /// Counter values set while reading the header: both passes start from them
    /// (`@header_attributes`, document.rb:843).
    header: HashMap<String, String>,
    /// What each pass changed since: a counter's value, or an entry's (`None`: unset).
    parse: HashMap<String, Option<String>>,
    convert: HashMap<String, Option<String>>,
    /// `@counters`: one table for both passes, read for a locked attribute (document.rb:569).
    counters: HashMap<String, String>,
    context: CounterContext,
    /// Where each attribute or counter reference the parse substituted stands.
    pub(super) references: super::state::ReferenceSpans,
}

impl Counters {
    /// The value the reference at buffer offset `at` takes (`None`: a reference evaluated
    /// once, by the preprocessor). `attribute` is the attribute's value where the reference
    /// stands; `locked`, whether the caller locked it (document.rb:569-576).
    pub(crate) fn take(&mut self, at: Option<(usize, Reading)>, name: &str, seed: Option<&str>, attribute: Option<&str>, locked: bool) -> String {
        if let Some(value) = at.and_then(|at| self.taken.get(&at)) {
            return value.clone();
        }
        let phase = phase(self.context);
        let current = if locked {
            self.counters.get(name).map(String::as_str).or(attribute)
        } else {
            self.read(phase, name).unwrap_or(attribute)
        };
        let next = match current.filter(|value| !value.is_empty()) {
            Some(value) => nextval(value),
            None => seed.map_or_else(|| "1".to_string(), str::to_string),
        };
        self.counters.insert(name.to_string(), next.clone());
        if !locked {
            self.write(phase, name, Some(next.clone()));
        }
        if let Some(at) = at {
            self.taken.insert(at, next.clone());
        }
        next
    }

    /// The buffer offsets of the counter references this parse took.
    pub(crate) fn taken_at(&self) -> std::collections::HashSet<usize> {
        self.taken.keys().map(|&(at, _)| at).collect()
    }

    /// What `{name}` reads where a counter set it; None where no counter did. A locked
    /// attribute keeps its own value (document.rb:576): its reader does not ask here.
    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.read(phase(self.context), name).flatten()
    }

    /// An attribute entry sets (`Some`) or unsets (`None`) a counted attribute: the next
    /// counter goes on from what the entry left. A body entry acts in both passes: it is
    /// set while parsing and played back while converting (abstract_block.rb `convert`).
    pub(crate) fn assigned(&mut self, name: &str, value: Option<&str>, in_header: bool) {
        if !(self.header.contains_key(name) || self.parse.contains_key(name) || self.convert.contains_key(name)) {
            return;
        }
        if in_header {
            match value {
                Some(value) => self.header.insert(name.to_string(), value.to_string()),
                None => self.header.remove(name),
            };
        } else {
            self.parse.insert(name.to_string(), value.map(str::to_string));
            self.convert.insert(name.to_string(), value.map(str::to_string));
        }
    }

    /// `None`: this pass knows nothing of `name`; `Some(None)`: an entry unset it.
    fn read(&self, phase: Phase, name: &str) -> Option<Option<&str>> {
        let pass = match phase {
            Phase::Header => None,
            Phase::Parse => self.parse.get(name),
            Phase::Convert => self.convert.get(name),
        };
        match pass {
            Some(value) => Some(value.as_deref()),
            None => self.header.get(name).map(|value| Some(value.as_str())),
        }
    }

    fn write(&mut self, phase: Phase, name: &str, value: Option<String>) {
        match phase {
            Phase::Header => {
                if let Some(value) = value {
                    self.header.insert(name.to_string(), value);
                }
            }
            Phase::Parse => {
                self.parse.insert(name.to_string(), value);
            }
            Phase::Convert => {
                self.convert.insert(name.to_string(), value);
            }
        }
    }
}

/// The body of a counter reference, between its braces.
#[derive(Debug, Clone, Copy)]
pub(crate) struct CounterBody<'t> {
    /// Its length in bytes.
    pub(crate) len: usize,
    /// `counter` draws its value; `counter2` advances it and draws nothing.
    pub(crate) drawn: bool,
    pub(crate) name: &'t str,
    pub(crate) seed: Option<&'t str>,
}

/// The counter reference body (`counter[2]:name[:seed]`) at `text[at..]`, as
/// substitutors.rb:228-232 reads it; a `\` before the closing brace escapes the
/// reference (rx.rb:153 `(\\)?\}`), so it ends the body.
pub(crate) fn body_at(text: &str, at: usize) -> Option<CounterBody<'_>> {
    let rest = text.get(at..)?;
    let (drawn, after) = match rest.strip_prefix("counter2:") {
        Some(after) => (false, after),
        None => (true, rest.strip_prefix("counter:")?),
    };
    let ends = |s: &str, stop_at_colon: bool| {
        s.char_indices()
            .find(|&(i, c)| c == '}' || c == '\n' || (stop_at_colon && c == ':') || (c == '\\' && s[i + 1..].starts_with('}')))
            .map_or(s.len(), |(i, _)| i)
    };
    let name_len = ends(after, true);
    if name_len == 0 {
        return None;
    }
    let name = &after[..name_len];
    let (seed, seed_len) = match after[name_len..].strip_prefix(':') {
        Some(seed_text) => {
            let len = ends(seed_text, false);
            (Some(&seed_text[..len]), len + 1)
        }
        None => (None, 0),
    };
    Some(CounterBody { len: rest.len() - after.len() + name_len + seed_len, drawn, name, seed })
}

/// The value the reference `body` at buffer offset `at` takes, read against the attributes
/// where it stands.
pub(crate) fn take_reference(counters: &RefCell<Counters>, at: usize, reading: Reading, body: &CounterBody<'_>, attributes: &crate::DocumentAttributes<'_>) -> String {
    let attribute = attributes.get(body.name).map(|resolved| {
        let mut text = String::new();
        let _ = resolved.write_text(&mut text);
        text
    });
    let locked = attributes.is_locked(body.name);
    counters.borrow_mut().take(Some((at, reading)), body.name, body.seed, attribute.as_deref(), locked)
}

/// `text` with its counter references drawn, `text` starting at offset `start` of an input
/// whose origin is `origin`; None where it holds none. An escaped reference (`\{` or `\}`)
/// is left to the expander that removes the escape.
pub(crate) fn draw_references(
    counters: &RefCell<Counters>,
    origin: &super::state::InputOrigin,
    text: &str,
    start: usize,
    attributes: &crate::DocumentAttributes<'_>,
    reading: Reading,
) -> Option<String> {
    let mut drawn = String::new();
    let mut written = 0;
    let mut from = 0;
    while let Some(open) = text[from..].find('{').map(|i| from + i) {
        from = open + 1;
        let Some(body) = body_at(text, open + 1) else { continue };
        let close = open + 1 + body.len;
        if !text[close..].starts_with('}') || text[..open].ends_with('\\') {
            continue;
        }
        let at = match origin.to_buffer(start + open) {
            Ok(at) => at,
            Err(why) => {
                untaken(why);
                continue;
            }
        };
        let value = take_reference(counters, at, reading, &body, attributes);
        drawn.push_str(&text[written..open]);
        if body.drawn {
            drawn.push_str(&value);
        }
        written = close + 1;
        from = written;
    }
    (written > 0).then(|| {
        drawn.push_str(&text[written..]);
        drawn
    })
}

#[cfg(test)]
thread_local! {
    /// References whose place was lost, since the thread started.
    pub(crate) static LOST: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A reference that takes no value is drawn as written. In text already substituted that
/// is Asciidoctor's reading; a lost place is a parser fault, reported.
pub(crate) fn untaken(why: super::state::Unplaced) {
    if why == super::state::Unplaced::Lost {
        tracing::warn!("a counter reference lost its place in the source; drawn as written");
        #[cfg(test)]
        LOST.with(|lost| lost.set(lost.get() + 1));
    }
}

/// Sets the context counter references are read in until dropped, on every exit path.
pub(crate) struct CounterScope {
    counters: Rc<RefCell<Counters>>,
    outer: CounterContext,
}

impl CounterScope {
    pub(crate) fn enter(counters: &Rc<RefCell<Counters>>, context: CounterContext) -> Self {
        let outer = std::mem::replace(&mut counters.borrow_mut().context, context);
        Self { counters: Rc::clone(counters), outer }
    }
}

impl Drop for CounterScope {
    fn drop(&mut self) {
        // Every borrow of the registry ends inside the call that took it, before an
        // enclosing scope drops, unwinding included.
        self.counters.borrow_mut().context = self.outer;
    }
}

/// `Helpers.nextval`: an integer counts up; any other value takes Ruby's `String#succ`.
fn nextval(current: &str) -> String {
    match current.parse::<i64>() {
        Ok(value) if value.to_string() == current => (value + 1).to_string(),
        _ => succ(current),
    }
}

/// Ruby's `String#succ`: the rightmost alphanumeric counts up, carrying left over
/// alphanumerics (`az` → `ba`, `zz` → `aaa`, `a9` → `b0`); with none, the last character.
fn succ(s: &str) -> String {
    let mut chars: Vec<char> = s.chars().collect();
    if chars.is_empty() {
        return String::new();
    }
    let Some(mut i) = chars.iter().rposition(char::is_ascii_alphanumeric) else {
        let last = chars.len() - 1;
        chars[last] = char::from_u32(chars[last] as u32 + 1).unwrap_or(chars[last]);
        return chars.into_iter().collect();
    };
    loop {
        let (next, carry, first) = match chars[i] {
            'z' => ('a', true, 'a'),
            'Z' => ('A', true, 'A'),
            '9' => ('0', true, '1'),
            c => (char::from_u32(c as u32 + 1).unwrap_or(c), false, c),
        };
        chars[i] = next;
        if !carry {
            break;
        }
        match chars[..i].iter().rposition(char::is_ascii_alphanumeric) {
            Some(left) => i = left,
            None => {
                chars.insert(i, first);
                break;
            }
        }
    }
    chars.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn succ_follows_ruby() {
        for (from, to) in [("a", "b"), ("z", "aa"), ("az", "ba"), ("zz", "aaa"), ("Zz", "AAa"), ("a9", "b0"), ("9", "10"), ("009", "010"), ("1.9", "2.0"), ("-9", "-10"), ("*", "+")] {
            assert_eq!(succ(from), to, "{from}");
        }
    }

    #[test]
    fn nextval_counts_integers_and_succs_the_rest() {
        assert_eq!(nextval("1"), "2");
        assert_eq!(nextval("41"), "42");
        assert_eq!(nextval("007"), "008");
        assert_eq!(nextval("a"), "b");
    }

    #[test]
    fn a_counter_starts_at_one_or_its_seed_and_goes_on() {
        let mut c = Counters::default();
        assert_eq!(c.take(Some((0, Reading::Text)),"n", None, None, false), "1");
        assert_eq!(c.take(Some((10, Reading::Text)),"n", None, None, false), "2");
        assert_eq!(c.take(Some((20, Reading::Text)),"x", Some("a"), None, false), "a");
        assert_eq!(c.take(Some((30, Reading::Text)),"x", Some("a"), None, false), "b");
        assert_eq!(c.take(Some((40, Reading::Text)),"y", Some("5"), None, false), "5");
        assert_eq!(c.value("n"), Some("2"));
    }

    #[test]
    fn a_reference_parsed_again_takes_its_value_again() {
        let mut c = Counters::default();
        assert_eq!(c.take(Some((0, Reading::Text)),"n", None, None, false), "1");
        assert_eq!(c.take(Some((0, Reading::Text)),"n", None, None, false), "1");
        assert_eq!(c.take(Some((5, Reading::Text)),"n", None, None, false), "2");
    }

    #[test]
    fn an_attribute_value_is_where_a_counter_goes_on() {
        let mut c = Counters::default();
        assert_eq!(c.take(Some((0, Reading::Text)),"n", Some("9"), Some("4"), false), "5");
        c.assigned("n", Some("10"), false);
        assert_eq!(c.take(Some((5, Reading::Text)),"n", None, Some("10"), false), "11");
        c.assigned("n", None, false);
        assert_eq!(c.take(Some((9, Reading::Text)),"n", None, None, false), "1");
        // An empty value counts as none (document.rb:569 `nil_or_empty?`).
        assert_eq!(c.take(Some((12, Reading::Text)),"e", Some("3"), Some(""), false), "3");
    }

    #[test]
    fn a_locked_attribute_is_where_its_counter_starts_then_the_counter_goes_on() {
        let mut c = Counters::default();
        assert_eq!(c.take(Some((0, Reading::Text)),"n", None, Some("7"), true), "8");
        assert_eq!(c.take(Some((5, Reading::Text)),"n", None, Some("7"), true), "9");
    }

    fn in_context(c: &Rc<RefCell<Counters>>, context: CounterContext, at: usize) -> String {
        let _scope = CounterScope::enter(c, context);
        c.borrow_mut().take(Some((at, Reading::Text)),"n", None, None, false)
    }

    #[test]
    fn conversion_counts_again_from_the_header_values() {
        let c = Rc::new(RefCell::new(Counters::default()));
        assert_eq!(in_context(&c, CounterContext::HeaderEntry, 0), "1");
        assert_eq!(in_context(&c, CounterContext::SectionTitle { own_id: false, sectids: true }, 5), "2");
        assert_eq!(in_context(&c, CounterContext::Content, 9), "2");
        assert_eq!(in_context(&c, CounterContext::BlockTitle { own_id: true }, 12), "3");
        assert_eq!(in_context(&c, CounterContext::BlockTitle { own_id: false }, 15), "3");
        assert_eq!(in_context(&c, CounterContext::SectionTitle { own_id: false, sectids: false }, 18), "4");
    }

    #[test]
    fn a_locked_attribute_counts_on_across_both_passes() {
        let c = Rc::new(RefCell::new(Counters::default()));
        let take = |context, at| {
            let _scope = CounterScope::enter(&c, context);
            c.borrow_mut().take(Some((at, Reading::Text)),"n", None, Some("7"), true)
        };
        assert_eq!(take(CounterContext::Reftext, 0), "8");
        assert_eq!(take(CounterContext::Content, 5), "9");
    }

    #[test]
    fn a_body_entry_acts_in_both_passes() {
        let c = Rc::new(RefCell::new(Counters::default()));
        assert_eq!(in_context(&c, CounterContext::Reftext, 0), "1");
        assert_eq!(in_context(&c, CounterContext::Content, 5), "1");
        c.borrow_mut().assigned("n", Some("10"), false);
        assert_eq!(in_context(&c, CounterContext::Reftext, 9), "11");
        assert_eq!(in_context(&c, CounterContext::Content, 12), "11");
    }

    #[test]
    fn no_counter_reference_loses_its_place_in_any_fixture() {
        let files = crate::fixture_sweep::every_fixture();
        let mut lost = Vec::new();
        for (file, source, options) in &files {
            let before = LOST.with(std::cell::Cell::get);
            let _ = crate::parse(source, options);
            if LOST.with(std::cell::Cell::get) != before {
                lost.push(file.display().to_string());
            }
        }
        assert!(lost.is_empty(), "{} of {} fixtures lost a counter reference's place: {lost:#?}", lost.len(), files.len());
    }

    fn fails_inside_a_title(c: &Rc<RefCell<Counters>>) -> Result<(), ()> {
        let _scope = CounterScope::enter(c, CounterContext::BlockTitle { own_id: true });
        c.borrow_mut().take(Some((0, Reading::Text)),"n", None, None, false);
        Err(())?;
        Ok(())
    }

    #[test]
    fn a_scope_left_early_or_by_a_panic_restores_the_context() {
        let c = Rc::new(RefCell::new(Counters::default()));
        assert!(fails_inside_a_title(&c).is_err());
        assert_eq!(in_context(&c, CounterContext::Content, 5), "1");
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _scope = CounterScope::enter(&c, CounterContext::Reftext);
            panic!("inside a reftext");
        }));
        assert!(unwound.is_err());
        assert_eq!(c.borrow().context, CounterContext::Content);
        assert_eq!(in_context(&c, CounterContext::Content, 9), "2");
    }
}
