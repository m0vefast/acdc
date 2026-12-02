//! Document counters, as Asciidoctor 2.0.26 keeps them: `{counter:name[:seed]}` and
//! `{counter2:name[:seed]}` (`Substitutors#sub_attributes`, substitutors.rb:228-232) advance
//! `Document#counter` (document.rb:567-578), whose next value is `Helpers.nextval`
//! (helpers.rb:303-311). One registry serves a document and every document nested in it
//! (document.rb:568, `@parent_document.counter`).

use std::collections::HashMap;

#[derive(Debug, Default)]
pub(crate) struct Counters {
    /// The value each reference took, by its source offset: a reference parsed again
    /// (backtracking, a second preprocessing pass) takes the same value.
    taken: HashMap<usize, String>,
    /// Each counter's value since its last change, by a counter or an attribute entry.
    current: HashMap<String, String>,
}

impl Counters {
    /// The value the reference at `at` takes; `attribute` is the attribute's current value
    /// (document.rb:569: the counter's own value first, then the attribute's).
    pub(crate) fn take(&mut self, at: usize, name: &str, seed: Option<&str>, attribute: Option<&str>) -> String {
        if let Some(value) = self.taken.get(&at) {
            return value.clone();
        }
        let current = self.current.get(name).map(String::as_str).or(attribute);
        let next = match current.filter(|value| !value.is_empty()) {
            Some(value) => nextval(value),
            None => seed.map_or_else(|| "1".to_string(), str::to_string),
        };
        self.current.insert(name.to_string(), next.clone());
        self.taken.insert(at, next.clone());
        next
    }

    /// What `{name}` reads after a counter set it; None where no counter did. A locked
    /// attribute keeps its own value (document.rb:576): its reader does not ask here.
    pub(crate) fn value(&self, name: &str) -> Option<&str> {
        self.current.get(name).map(String::as_str)
    }

    /// An attribute entry sets (`Some`) or unsets (`None`) a counted attribute: the next
    /// counter goes on from what the entry left.
    pub(crate) fn assigned(&mut self, name: &str, value: Option<&str>) {
        if !self.current.contains_key(name) {
            return;
        }
        match value {
            Some(value) => {
                self.current.insert(name.to_string(), value.to_string());
            }
            None => {
                self.current.remove(name);
            }
        }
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
        assert_eq!(c.take(0, "n", None, None), "1");
        assert_eq!(c.take(10, "n", None, None), "2");
        assert_eq!(c.take(20, "x", Some("a"), None), "a");
        assert_eq!(c.take(30, "x", Some("a"), None), "b");
        assert_eq!(c.take(40, "y", Some("5"), None), "5");
        assert_eq!(c.value("n"), Some("2"));
    }

    #[test]
    fn a_reference_parsed_again_takes_its_value_again() {
        let mut c = Counters::default();
        assert_eq!(c.take(0, "n", None, None), "1");
        assert_eq!(c.take(0, "n", None, None), "1");
        assert_eq!(c.take(5, "n", None, None), "2");
    }

    #[test]
    fn an_attribute_value_is_where_a_counter_goes_on() {
        let mut c = Counters::default();
        assert_eq!(c.take(0, "n", Some("9"), Some("4")), "5");
        c.assigned("n", Some("10"));
        assert_eq!(c.take(5, "n", None, Some("10")), "11");
        c.assigned("n", None);
        assert_eq!(c.take(9, "n", None, None), "1");
        // An empty value counts as none (document.rb:569 `nil_or_empty?`).
        assert_eq!(c.take(12, "e", Some("3"), Some("")), "3");
    }

    #[test]
    fn a_locked_attribute_is_where_its_counter_starts_then_the_counter_goes_on() {
        let mut c = Counters::default();
        assert_eq!(c.take(0, "n", None, Some("7")), "8");
        assert_eq!(c.take(5, "n", None, Some("7")), "9");
    }
}
