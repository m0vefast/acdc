//! Find the boundaries of inline passthroughs.

use std::ops::Range;

use regex_syntax::is_word_character;

pub(super) fn constrained_passthrough_start(previous: Option<char>) -> bool {
    previous.is_none_or(|character| {
        !is_word_character(character) && !matches!(character, ';' | ':' | '\\')
    })
}

/// Where the `+++…+++`, `++…++` or `pass:…[…]` that starts at `start` ends (rx.rb
/// `InlinePassMacroRx`). An escaped closing bracket belongs to a macro's content.
pub(super) fn macro_passthrough_end(source: &str, start: usize) -> Option<usize> {
    let rest = &source[start..];
    if let Some(list) = rest.strip_prefix("pass:") {
        let named = list
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b','))
            .count();
        let names = &list[..named];
        if !names.is_empty() && names.split(',').any(str::is_empty) {
            return None;
        }
        let content = list[named..].strip_prefix('[')?;
        let mut escaped = false;
        let close = content.bytes().position(|byte| {
            let closes = byte == b']' && !escaped;
            escaped = byte == b'\\';
            closes
        })?;
        return Some(start + "pass:[]".len() + named + close);
    }
    if let Some(length) = rest
        .strip_prefix("+++")
        .and_then(|content| content.find("+++"))
        && length > 0
    {
        return Some(start + length + 6);
    }
    rest.strip_prefix("++")?
        .find("++")
        .map(|length| start + length + 4)
}

/// The closing plus of the `+…+` opening at `start`, and the passthroughs it holds: those are
/// taken out first, so none of their characters closes it (substitutors.rb
/// `extract_passthroughs`). `holds` is false in the text of an escaped passthrough, which holds none.
pub(super) fn constrained_passthrough_end(
    source: &str,
    start: usize,
    holds: bool,
) -> Option<(usize, Vec<Range<usize>>)> {
    let content_start = start + 1;
    // These content edges exclude ASCII whitespace, including VT/FF, but accept NBSP.
    let blank = |character: char| matches!(character, ' ' | '\t'..='\r');
    if blank(source[content_start..].chars().next()?) {
        return None;
    }

    let mut held = Vec::new();
    let mut position = content_start;
    // An escaped passthrough is text, its own pluses included.
    let mut escaped_until = content_start;
    while let Some(character) = source[position..].chars().next() {
        let macro_end = (holds
            && position >= escaped_until && matches!(character, '+' | 'p'))
            .then(|| macro_passthrough_end(source, position))
            .flatten();
        if let Some(end) = macro_end {
            if source[..position].ends_with('\\') {
                escaped_until = end;
            } else {
                held.push(position..end);
                position = end;
                continue;
            }
        }
        if character == '+'
            && position > content_start
            && !source[..position].ends_with(blank)
            && source[position + 1..].chars().next().is_none_or(|next| {
                !is_word_character(next)
                    || (holds && macro_passthrough_end(source, position + 1).is_some())
            })
        {
            return Some((position, held));
        }
        position += character.len_utf8();
    }
    None
}

pub(in crate::grammar) fn has_stem_substitution_list(source: &str) -> bool {
    source.contains(':')
        && ["stem:", "asciimath:", "latexmath:"]
            .into_iter()
            .any(|prefix| {
                source.split(prefix).skip(1).any(|tail| {
                    tail.split_once('[').is_some_and(|(controls, _)| {
                        !controls.is_empty()
                            && controls.bytes().all(|byte| {
                                byte.is_ascii_alphabetic()
                                    || matches!(byte, b',' | b'+' | b'-' | b'_')
                            })
                    })
                })
            })
}
