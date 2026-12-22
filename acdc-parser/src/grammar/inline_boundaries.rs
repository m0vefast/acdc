//! Formatting boundaries shared by inline parsing and preprocessing.

/// The quote around a content: its mark (`"` and `'` for curved quotes), and whether it is
/// a constrained one.
#[derive(Clone, Copy, Debug)]
pub(super) struct OuterQuote {
    pub(super) marker: u8,
    pub(super) constrained: bool,
    /// The backslash in the content whose escaped pair the quote closes in.
    pub(super) cut: Option<usize>,
}

fn is_word_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn match_constrained_boundary(b: u8) -> bool {
    // Use source punctuation; converter escaping must not change parsing.
    !is_word_char(b) && !matches!(b, b':' | b';' | b'}')
}

/**
Check whether the character before `pos` is a valid constrained opening boundary.

At position 0, falls back to `outer_delimiter` (the byte preceding the current
inline span in the parent context). A word-character outer delimiter means the
boundary is invalid.
*/
pub(super) fn check_constrained_opening_boundary(
    pos: usize,
    input: &[u8],
    outer_delimiter: Option<u8>,
    marker: u8,
) -> bool {
    if pos == 0 {
        return outer_delimiter.is_none_or(|d| !is_word_char(d));
    }
    match input.get(pos - 1) {
        None => true,
        // A hash after an ampersand belongs to character-reference syntax.
        Some(b'&') if marker == b'#' => false,
        // Beside a quotation mark or another backtick, a backtick is that mark's.
        Some(b'"' | b'\'' | b'`') if marker == b'`' => false,
        Some(b'`') if marker == b'\'' => false,
        Some(&b) if b.is_ascii() => match_constrained_boundary(b),
        // The preceding byte belongs to a multibyte (non-ASCII) character. It is
        // Letters and numbers block a boundary; punctuation allows one.
        // This uses Rust's character properties, not Ruby's broader word class.
        Some(_) => char_ending_at(input, pos).is_none_or(|c| !c.is_alphanumeric()),
    }
}

impl super::ParserState<'_> {
    /// In Asciidoctor mode with replacements before macros, a macro's label is replaced while
    /// its delimiters still surround it (asciidoctor `apply_subs` order).
    pub(super) fn label_delimits_replacements(&self) -> bool {
        self.options.compatibility_mode == crate::CompatibilityMode::Asciidoctor
            && self
                .inline_ctx
                .substitutions
                .precedes(&crate::Substitution::Replacements, &crate::Substitution::Macros)
    }

    /// A constrained quote's opening at `pos`, judged where quotes run. In Asciidoctor mode,
    /// special characters replaced before quotes leave `<` `>` `&` as entities ending in `;`,
    /// which no constrained quote follows (asciidoctor `QuoteSubs`, `(^|[^\p{Word};:}])`).
    pub(super) fn quote_opening(&self, pos: usize, marker: u8) -> bool {
        let asciidoctor = self.options.compatibility_mode == crate::CompatibilityMode::Asciidoctor;
        // Each kind is read once: a constrained quote holds none of its own kind.
        if asciidoctor && self.outer_quote.is_some_and(|outer| outer.constrained && outer.marker == marker) {
            return false;
        }
        // The quote that ends here was read before: the next of its kind needs a character between,
        // a later kind meets its tag.
        if let Some((_, before)) = self.quote_end.filter(|&(end, _)| asciidoctor && end == pos) {
            let own = 2 * quote_order(marker) + 1;
            if before <= own {
                return before < own;
            }
        }
        if let Some(OuterQuote { marker: outer, .. }) = self.outer_quote.filter(|_| asciidoctor && pos == 0) {
            // The outer quote is a tag by then, or a curved quote's entity, which ends in `;`.
            return if quote_order(outer) <= quote_order(marker) {
                !matches!(outer, b'"' | b'\'')
            } else {
                outer != b'_' && (marker, outer) != (b'\'', b'`')
            };
        }
        let escaped = asciidoctor
            && self
                .inline_ctx
                .substitutions
                .precedes(&crate::Substitution::SpecialChars, &crate::Substitution::Quotes);
        if escaped && pos > 0 && matches!(self.input.as_bytes().get(pos - 1), Some(b'<' | b'>' | b'&')) {
            return false;
        }
        check_constrained_opening_boundary(pos, self.input.as_bytes(), self.outer_quote.map(|outer| outer.marker), marker)
    }

    /// Whether a constrained quote may close at `end` where the outer quote's content ends.
    /// Inside the content the grammar reads the next character itself.
    pub(super) fn quote_closing(&self, end: usize, marker: u8) -> bool {
        end < self.input.len()
            || self.outer_quote.is_none_or(|OuterQuote { marker: outer, .. }| {
                !is_word_char(outer)
                    || (self.options.compatibility_mode == crate::CompatibilityMode::Asciidoctor
                        && quote_order(outer) <= quote_order(marker))
            })
    }

    /// Notes where a quote ended and when its kind is read (`QUOTE_SUBS`: the double marks of a kind
    /// before its single ones).
    pub(super) fn note_quote_end(&mut self, node: &crate::InlineNode<'_>, end: usize) {
        use crate::InlineNode;
        let (marker, form) = match node {
            InlineNode::BoldText(quote) => (b'*', &quote.form),
            InlineNode::ItalicText(quote) => (b'_', &quote.form),
            InlineNode::MonospaceText(quote) => (b'`', &quote.form),
            InlineNode::HighlightText(quote) => (b'#', &quote.form),
            _ => return,
        };
        self.quote_end = Some((end, 2 * quote_order(marker) + usize::from(*form == crate::FormattingForm::Constrained)));
    }

    /// Whether an escaped attribute list before `mark_at` has had the unconstrained quote there.
    pub(super) fn escape_spent(&self, input: &str, mark_at: usize) -> bool {
        self.options.compatibility_mode == crate::CompatibilityMode::Asciidoctor
            && super::brackets::role_escaped(input, mark_at)
    }

    /// Whether the constrained quote whose content starts at `start` opens with a mark an escaped
    /// double quote left.
    pub(super) fn opens_in_escaped_pair(&self, input: &str, start: usize, marker: char) -> bool {
        let head = &input[..start - 1];
        input[start..].starts_with(marker) && (head.ends_with('\\') || self.escape_spent(input, start - 1))
            || head.strip_suffix(marker).is_some_and(|head| head.ends_with('\\'))
    }

    /// What the content of an unconstrained or curved quote meets at its edges.
    pub(super) fn inside_quote(&self, marker: u8) -> Option<OuterQuote> {
        if self.options.compatibility_mode == crate::CompatibilityMode::Asciidoctor {
            Some(OuterQuote { marker, constrained: false, cut: None })
        } else {
            self.outer_quote
        }
    }
}

/// The order quotes are read in (asciidoctor.rb `QUOTE_SUBS`). One read earlier meets the raw
/// marks around it, one read later the tags that replaced them.
fn quote_order(marker: u8) -> usize {
    b"*\"'`_#^~"
        .iter()
        .position(|&kind| kind == marker)
        .unwrap_or(usize::MAX)
}

/// Where the constrained quote whose content starts at `start` closes: a mark after a character
/// that is not a blank and before none of a word or of `not_after` (`(\S|\S.*?\S)`…`(?!\p{Word})`).
pub(super) fn constrained_quote_close(input: &str, start: usize, close: &str, not_after: &str) -> Option<usize> {
    let content = &input[start..];
    if content.is_empty() || content.starts_with(char::is_whitespace) {
        return None;
    }
    content
        .match_indices(close)
        .map(|(offset, _)| offset)
        .find(|&offset| offset > 0 && closes_at(content, offset, close, not_after))
        .map(|offset| start + offset)
}

pub(super) fn closes_at(content: &str, offset: usize, close: &str, not_after: &str) -> bool {
    !content[..offset].ends_with(char::is_whitespace)
        && !content[offset + close.len()..]
            .starts_with(|next: char| next.is_alphanumeric() || next == '_' || not_after.contains(next))
}

/// Decode the UTF-8 character whose final byte is at `end - 1` (i.e. the
/// character immediately preceding byte offset `end`). Returns `None` at the
/// start of input or if the bytes are not valid UTF-8.
fn char_ending_at(input: &[u8], end: usize) -> Option<char> {
    if end == 0 || end > input.len() {
        return None;
    }
    // Walk back over UTF-8 continuation bytes (0b10xx_xxxx) to the lead byte.
    let mut start = end - 1;
    while start > 0
        && input
            .get(start)
            .is_some_and(|&b| b & 0b1100_0000 == 0b1000_0000)
    {
        start -= 1;
    }
    std::str::from_utf8(input.get(start..end)?)
        .ok()?
        .chars()
        .next()
}


/// Where the unconstrained quote whose content starts at `start` closes (`XX(.+?)XX`).
///
/// A single mark after the close goes to a constrained quote the content opened and left open
/// (`**a *b***`), which is read next, over the tags that replaced the double marks. Content of a
/// constrained quote of that kind (`in_constrained`) has had that read. `closes_at_end`: whether a
/// constrained quote may close where the input ends (`quote_closing`).
pub(super) fn unconstrained_quote_close(input: &str, start: usize, mark: &str, in_constrained: bool, closes_at_end: bool) -> Option<usize> {
    let content = &input[start..];
    let first = content.chars().next()?.len_utf8();
    let end = first + content[first..].find(mark)?;
    let single = &mark[..1];
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let after = &content[end + mark.len()..];
    let not_after = if single == "`" { "\"'`" } else { "" };
    let closes = after.starts_with(single)
        && (after.len() > 1 || closes_at_end)
        && !after[1..].starts_with(|c: char| word(c) || not_after.contains(c))
        && !content[..end].ends_with(char::is_whitespace);
    let opens_after = |before: Option<char>| {
        before.is_none_or(|c| {
            !word(c) && !";:}".contains(c) && !not_after.contains(c) && (single != "#" || c != '&')
        })
    };
    // `***a**,b*`, `____a____`: the constrained quote closes later, so it holds this one.
    if !in_constrained
        && content.strip_prefix(single).is_some_and(|rest| !rest.starts_with(char::is_whitespace))
        && !closes
        && opens_after(input[..start - mark.len()].chars().next_back())
        && after.match_indices(single).any(|(offset, _)| {
            offset > 0 && (offset + 1 < after.len() || closes_at_end) && closes_at(after, offset, single, not_after)
        })
    {
        return None;
    }
    let left_open = || {
        content[..end].match_indices(single).any(|(open, _)| {
            opens_after(content[..open].chars().next_back()) && !content[open + 1..end].starts_with(char::is_whitespace)
                && open + 1 < end
                && constrained_quote_close(&content[..end], open + 1, single, not_after).is_none()
        })
    };
    Some(start + end + usize::from(!in_constrained && closes && left_open()))
}
