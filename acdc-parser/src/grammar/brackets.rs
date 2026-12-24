//! Bracket boundaries shared by inline preprocessing and parsing.

/// Which macros opened inside a macro's brackets take their own `]`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Nesting {
    /// None: the text is literal (a formula).
    Literal,
    /// Every macro of another kind than the one whose brackets these are (its
    /// `macro_rank`). Asciidoctor substitutes macros one kind at a time
    /// (`Substitutors#sub_macros`): one substituted earlier is already gone, so it keeps its
    /// brackets; one of the same kind is matched leftmost, so the outer macro ends at its
    /// `]`; one substituted later has its `]` close the outer macro and the words after it
    /// are lost, where Glyph keeps what the user wrote (user decision 2026-11-29,
    /// DECISIONS 211).
    Except(u8),
}

/// Where the macro a token opens falls in Asciidoctor 2.0.26's substitution order, inside
/// another macro's brackets: formulas are extracted before any macro
/// (`extract_passthroughs`), then `sub_macros` runs kbd/btn, menu, image/icon, index terms,
/// bare URLs (`InlineLinkRx`), link/mailto, anchors, xrefs and footnotes. A `link:` inside is
/// reached by `InlineLinkMacroRx` even with a URL target, the outer text having taken it from
/// `InlineLinkRx`. A passthrough the parser still sees came from an attribute, which
/// Asciidoctor does not extract either: it has no rank. A macro name needs no word boundary
/// before it (`Saindexterm2:[m]` is an index term), as none of those patterns has one.
pub(crate) fn macro_rank(token: &str) -> Option<u8> {
    let colon = token.find(':')?;
    name_rank(&token[..colon], token[colon..].starts_with("://"))
}

const MACRO_NAMES: [(&str, u8); 16] = [
    ("stem", 0),
    ("latexmath", 0),
    ("asciimath", 0),
    ("kbd", 1),
    ("btn", 1),
    ("menu", 2),
    ("image", 3),
    ("icon", 3),
    ("indexterm2", 4),
    ("indexterm", 4),
    ("link", 6),
    ("mailto", 6),
    ("anchor", 8),
    ("xref", 9),
    ("footnoteref", 10),
    ("footnote", 10),
];

/// The rank of the macro whose name ends `head`, the text before a `:`.
fn name_rank(head: &str, url: bool) -> Option<u8> {
    if url {
        let scheme = head.rsplit(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
        return (!scheme.is_empty() && scheme.bytes().all(|b| b.is_ascii_alphabetic())).then_some(5);
    }
    MACRO_NAMES.iter().find(|(name, _)| head.ends_with(name)).map(|&(_, rank)| rank)
}

/// The rank of the macro a token opens in the text itself: a `link:` with a URL target is a
/// bare URL there (`InlineLinkRx` takes the `link:` prefix).
pub(crate) fn outer_rank(token: &str) -> Option<u8> {
    match token.strip_prefix("link:") {
        Some(target) if target.contains("://") => Some(5),
        _ => macro_rank(token),
    }
}

/// asciidoctor's `(CC_ALL*?[^\\])\]`: the first `]` after at least one byte that no backslash
/// precedes; plain brackets never nest, a macro opened inside takes its own `]` as `nesting`
/// says. When that leaves the macro unclosed (a macro inside never closes), the answer is
/// Asciidoctor's own: only the macros it substituted before this one keep their brackets.
/// `syntax` says whether the bracket at a byte was written in the document by the time macros
/// are substituted (one an attribute brings in after them is text).
pub(crate) fn unescaped_bracket_end(
    input: &str,
    start: usize,
    nesting: Nesting,
    syntax: impl Fn(usize) -> bool,
) -> Option<usize> {
    let Nesting::Except(outer) = nesting else {
        return bracket_end(input, start, &syntax, Reading::Literal, false);
    };
    // An anchor is catalogued from the raw text (`Parser.catalog_inline_anchors`,
    // `InlineAnchorScanRx`), where no macro has been substituted yet. Quoted text that would
    // leave the macro unclosed does not hold its `]`: Asciidoctor's macro closes there.
    [true, false].into_iter().find_map(|quotes| {
        bracket_end(input, start, &syntax, Reading::Kept(outer), quotes)
            .or_else(|| bracket_end(input, start, &syntax, Reading::Earlier(outer), quotes))
    })
    .or_else(|| (outer == ANCHOR_RANK).then(|| bracket_end(input, start, &syntax, Reading::Literal, false)).flatten())
}

/// Which macros inside keep their brackets.
#[derive(Clone, Copy)]
enum Reading {
    /// Every macro of another kind (DECISIONS 211). Once a macro Asciidoctor substitutes after
    /// the outer one has kept its brackets, Asciidoctor's outer macro has already ended there,
    /// so what follows reads as it would outside it: a macro of the outer kind is a macro too.
    /// `[[id]]` keeps its brackets only when Asciidoctor substitutes it first, or after such a
    /// macro: its pattern cannot reach past the outer close.
    Kept(u8),
    /// Only the macros Asciidoctor substitutes before the outer one.
    Earlier(u8),
    /// None.
    Literal,
}

impl Reading {
    fn keeps(self, rank: u8, past_later: bool) -> bool {
        match self {
            Self::Kept(outer) => rank != outer || past_later,
            Self::Earlier(outer) => rank < outer,
            Self::Literal => false,
        }
    }

    fn keeps_anchor(self, past_later: bool) -> bool {
        match self {
            Self::Kept(outer) => ANCHOR_RANK < outer || past_later,
            Self::Earlier(outer) => ANCHOR_RANK < outer,
            Self::Literal => false,
        }
    }

    fn later(self, rank: u8) -> bool {
        matches!(self, Self::Kept(outer) if rank > outer)
    }
}

/// `quotes`: complete quoted text keeps its brackets. Quoted text is substituted before every
/// macro (`sub_quotes` precedes `sub_macros`), so a `]` in it or in its attribute list is gone by
/// the time a macro's brackets are matched (DECISIONS 211).
fn bracket_end(input: &str, start: usize, syntax: &impl Fn(usize) -> bool, reading: Reading, quotes: bool) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depth = 0usize;
    let mut past_later = false;
    let mut index = start;
    while index < bytes.len() {
        let shorthand = anchor_shorthand_end(input, index)
            .filter(|_| reading.keeps_anchor(past_later))
            .or_else(|| xref_shorthand_end(input, index).filter(|_| reading.keeps(XREF_RANK, past_later)));
        let shorthand = shorthand.or_else(|| quotes.then(|| quoted_text(input, index, false)).flatten().map(|quote| quote.end));
        if let Some(after) = shorthand.filter(|_| syntax(index)) {
            past_later |= reading.later(XREF_RANK) && xref_shorthand_end(input, index).is_some();
            index = after;
            continue;
        }
        let opened = (bytes[index] == b'[' && syntax(index))
            .then(|| opened_rank(&input[start..index]))
            .flatten()
            .filter(|&rank| reading.keeps(rank, past_later));
        if let Some(rank) = opened {
            past_later |= reading.later(rank);
            depth += 1;
            index += 1;
            continue;
        }
        match bytes[index] {
            b']' if index > start && bytes[index - 1] != b'\\' && syntax(index) => {
                if depth == 0 {
                    return Some(index);
                }
                depth -= 1;
            }
            _ => {}
        }
        index += 1;
    }
    None
}

/// A complete quote in a text.
pub(super) struct QuotedText {
    /// Where its opening mark is, past its attribute list.
    pub(super) mark_at: usize,
    pub(super) mark: &'static str,
    pub(super) end: usize,
}

/// The complete quoted text that starts at `at`, its attribute list included (Asciidoctor 2.0.26
/// `QUOTE_SUBS`, in its order). `escaped`: the backslash before it is the escape in question.
pub(super) fn quoted_text(input: &str, at: usize, escaped: bool) -> Option<QuotedText> {
    if !input.is_char_boundary(at) {
        return None;
    }
    let word = |c: char| c.is_alphanumeric() || c == '_';
    let before = input[..at].chars().next_back();
    let mark_at = match input.get(at..)?.strip_prefix('[') {
        // (?:\[([^\]]+)\])?
        Some(rest) => at + 1 + rest.find(']').filter(|&close| close > 0)? + 1,
        None => at,
    };
    let rest = &input[mark_at..];
    let found = |mark: &'static str, end: usize| QuotedText { mark_at, mark, end };
    let opens = |mark: &str| rest.starts_with(mark) && (escaped || (before != Some('\\') && !role_escaped(input, mark_at)));
    // \\?…XX(CC_ALL+?)XX: an escaped one is text.
    let unconstrained = |mark: &'static str| {
        opens(mark).then_some(())?;
        super::inline_boundaries::unconstrained_quote_close(input, mark_at + mark.len(), mark, escaped, true)
            .map(|end| found(mark, end + mark.len()))
    };
    // (^|[^\w;:}…])…X(\S|\S.*?\S)X(?!\w…)
    let constrained = |mark: &'static str, close: &str, not_before: &str, not_after: &str| {
        let opens = before.is_none_or(|c| !(word(c) || not_before.contains(c)));
        rest.strip_prefix(mark)
            .filter(|body| opens && !body.starts_with(char::is_whitespace))?;
        // The double marks of a kind are read first: a complete pair is no close.
        let content = mark_at + mark.len();
        let double = close.repeat(2);
        let mut from = content;
        loop {
            let at = from + input[from..].find(close)?;
            if let Some(slash) = (close.len() == 1).then(|| input[from..at].find('\\')).flatten() {
                match escaped_pair(input, from + slash, close) {
                    Some(EscapedPair::Closes(at)) => return Some(found(mark, at + 1)),
                    Some(EscapedPair::Past(end)) => from = end,
                    None => from += slash + 1,
                }
                continue;
            }
            let pair = (close.len() == 1 && input[at..].starts_with(&double) && !input[..at].ends_with('\\'))
                .then(|| super::inline_boundaries::unconstrained_quote_close(input, at + 2, &double, true, true))
                .flatten();
            if let Some(end) = pair {
                from = end + 2;
            } else if at > content && super::inline_boundaries::closes_at(&input[content..], at - content, close, not_after) {
                return Some(found(mark, at + close.len()));
            } else {
                from = at + 1;
            }
        }
    };
    // \\?…X(\S+?)X
    let tight = |mark: &'static str| {
        opens(mark).then_some(())?;
        let body = &rest[1..];
        let end = body.find(mark).filter(|&end| end > 0)?;
        (!body[..end].contains(char::is_whitespace)).then(|| found(mark, mark_at + 1 + end + 1))
    };
    unconstrained("**")
        .or_else(|| constrained("*", "*", ";:}", ""))
        .or_else(|| constrained("\"`", "`\"", ";:}", ""))
        .or_else(|| constrained("'`", "`'", ";:`}", ""))
        .or_else(|| unconstrained("``"))
        .or_else(|| constrained("`", "`", ";:\"'`}", "\"'`"))
        .or_else(|| unconstrained("__"))
        .or_else(|| constrained("_", "_", ";:}", ""))
        .or_else(|| unconstrained("##"))
        .or_else(|| constrained("#", "#", "&;:}", ""))
        .or_else(|| tight("^"))
        .or_else(|| tight("~"))
}

/// What a double quote a backslash escapes does to the constrained quote of its kind around it, read
/// next, over the text without that backslash.
pub(super) enum EscapedPair {
    /// The constrained quote closes there, inside the pair.
    Closes(usize),
    /// It goes on after the pair.
    Past(usize),
}

pub(super) fn escaped_pair(input: &str, slash: usize, mark: &str) -> Option<EscapedPair> {
    let rest = input.get(slash..)?.strip_prefix('\\')?;
    let role = match rest.strip_prefix('[') {
        Some(list) => list.find(']').filter(|&close| close > 0)? + 2,
        None => 0,
    };
    let double = mark.repeat(2);
    rest[role..].strip_prefix(&*double)?;
    let open = slash + 1 + role;
    let end = super::inline_boundaries::unconstrained_quote_close(input, open + 2, &double, true, true)? + 2;
    let blank = role == 0 && (input[..slash].ends_with(char::is_whitespace) || input[..slash].ends_with(mark));
    let not_after = if mark == "`" { "\"'`" } else { "" };
    Some(
        input[open..end]
            .match_indices(mark)
            .map(|(offset, _)| open + offset)
            .find(|&at| !(at == open && blank) && super::inline_boundaries::closes_at(input, at, mark, not_after))
            .map_or(EscapedPair::Past(end), EscapedPair::Closes),
    )
}

/// Where in the content from `start` stands the backslash of the escaped pair the constrained quote
/// closes in at `close`.
pub(super) fn cut_escape(input: &str, start: usize, close: usize, mark: &str) -> Option<usize> {
    input[start..close]
        .match_indices('\\')
        .map(|(offset, _)| offset)
        .find(|offset| matches!(escaped_pair(input, start + offset, mark), Some(EscapedPair::Closes(at)) if at == close))
}

/// Whether an attribute list that a backslash escapes ends at `mark_at`: that escape has had the
/// unconstrained quote there.
pub(super) fn role_escaped(input: &str, mark_at: usize) -> bool {
    input[..mark_at]
        .strip_suffix(']')
        .and_then(|head| head.rfind(['[', ']']).map(|open| (head, open)))
        .is_some_and(|(head, open)| head[open..].starts_with('[') && head[..open].ends_with('\\'))
}

/// What a backslash at `at` leaves of the quote after it (asciidoctor `convert_quoted_text`).
pub(super) enum EscapedQuote {
    /// The characters from here to there are text.
    Text(usize, usize),
    /// The unconstrained quote was escaped, and its kind's constrained one reads what is left.
    Constrained,
}

pub(super) fn escaped_quote(input: &str, at: usize, opens: impl Fn(u8) -> bool) -> Option<EscapedQuote> {
    let rest = input.get(at..)?;
    let double = rest.starts_with("\\\\");
    let start = at + if double { 2 } else { 1 };
    if !rest.starts_with('\\') {
        return None;
    }
    let Some(quote) = quoted_text(input, start, true) else {
        // asciidoctor.rb `REPLACEMENTS`: \\?`'
        return (!double && rest[1..].starts_with("`'")).then_some(EscapedQuote::Text(start, start + 2));
    };
    let unconstrained = matches!(quote.mark, "**" | "``" | "__" | "##");
    // The second backslash is the constrained quote's.
    if double && !unconstrained {
        return None;
    }
    let role = quote.mark_at > start;
    let marker = quote.mark.as_bytes()[0];
    Some(match quote.mark {
        "^" | "~" => EscapedQuote::Text(start, quote.end),
        _ if unconstrained && !double && opens(marker) => EscapedQuote::Constrained,
        _ if role => EscapedQuote::Text(start, quote.mark_at),
        // `x\**a**`: the second mark opens a constrained quote after the first.
        _ if !unconstrained || (!double && matches!(marker, b'*' | b'#')) => EscapedQuote::Text(start, start + 1),
        _ => EscapedQuote::Text(start, quote.end),
    })
}

const ANCHOR_RANK: u8 = 8;
const XREF_RANK: u8 = 9;

/// Past the `>>` of an `<<id>>` / `<<id,text>>` cross reference at `at` (`InlineXrefMacroRx`:
/// `<<([\w#/.:{].*?)>>`), substituted with the xref macro.
fn xref_shorthand_end(input: &str, at: usize) -> Option<usize> {
    let rest = input.get(at..)?.strip_prefix("<<")?;
    let first = rest.chars().next()?;
    if !(first.is_alphanumeric() || matches!(first, '_' | '#' | '/' | '.' | ':' | '{')) {
        return None;
    }
    Some(at + 2 + first.len_utf8() + rest[first.len_utf8()..].find(">>")? + 2)
}

/// Past the `]]` of an `[[id]]` / `[[id, label]]` anchor at `at` (`InlineAnchorRx`:
/// `\[\[([\p{Alpha}_:][\w:.-]*)(?:, *(.+?))? ?\]\]`), substituted with the anchor macro.
fn anchor_shorthand_end(input: &str, at: usize) -> Option<usize> {
    let rest = input.get(at..)?.strip_prefix("[[")?;
    let first = rest.chars().next()?;
    if !(first.is_alphabetic() || first == '_' || first == ':') {
        return None;
    }
    let id_len = rest
        .find(|c: char| !(c.is_alphanumeric() || matches!(c, '_' | ':' | '.' | '-')))
        .unwrap_or(rest.len());
    let tail = &rest[id_len..];
    let close = if let Some(space) = ["]]", " ]]"].iter().find(|close| tail.starts_with(**close)) {
        space.len() - 2
    } else {
        let label = tail.strip_prefix(',')?.trim_start_matches(' ');
        let end = label.get(1..)?.find("]]")? + 1;
        if label[..end].contains('\n') {
            return None;
        }
        tail.len() - label.len() + end
    };
    Some(at + 2 + id_len + close + 2)
}

/// The rank of the macro whose name and target end the text before a `[`, if any.
pub(crate) fn opened_rank(head: &str) -> Option<u8> {
    let token_start = head
        .char_indices()
        .rev()
        .find(|&(_, c)| c.is_whitespace() || c == '[' || c == ']')
        .map_or(0, |(index, c)| index + c.len_utf8());
    let token = &head[token_start..];
    token.match_indices(':').find_map(|(colon, _)| name_rank(&token[..colon], token[colon..].starts_with("://")))
}

/// Find the closing bracket after `start`, preserving nested and escaped brackets.
/// `start` is the first byte after the opening bracket. Missing closes return `None`.
pub(super) fn escaped_bracket_end(input: &str, start: usize) -> Option<usize> {
    let mut bytes = input.get(start..)?.bytes().enumerate().peekable();
    let mut depth = 0usize;
    // Document-controlled bracket depth must not consume call stack space.
    while let Some((offset, byte)) = bytes.next() {
        match byte {
            b'\\'
                if bytes
                    .peek()
                    .is_some_and(|(_, next)| matches!(next, b'[' | b']')) =>
            {
                bytes.next();
            }
            b'[' => depth += 1,
            b']' if depth == 0 => return Some(start + offset),
            b']' => depth -= 1,
            _ => {}
        }
    }
    None
}
