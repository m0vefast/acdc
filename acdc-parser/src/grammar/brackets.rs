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
pub(super) fn unescaped_bracket_end(
    input: &str,
    start: usize,
    nesting: Nesting,
    syntax: impl Fn(usize) -> bool,
) -> Option<usize> {
    let Nesting::Except(outer) = nesting else {
        return bracket_end(input, start, &syntax, Reading::Literal);
    };
    // An anchor is catalogued from the raw text (`Parser.catalog_inline_anchors`,
    // `InlineAnchorScanRx`), where no macro has been substituted yet.
    bracket_end(input, start, &syntax, Reading::Kept(outer))
        .or_else(|| bracket_end(input, start, &syntax, Reading::Earlier(outer)))
        .or_else(|| (outer == ANCHOR_RANK).then(|| bracket_end(input, start, &syntax, Reading::Literal)).flatten())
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

    /// Quoted text is substituted before every macro (`sub_quotes` precedes `sub_macros`), so the
    /// attribute list of `[.role]#text#` is gone by the time a macro's brackets are matched.
    fn keeps_quotes(self) -> bool {
        !matches!(self, Self::Literal)
    }

    fn later(self, rank: u8) -> bool {
        matches!(self, Self::Kept(outer) if rank > outer)
    }
}

fn bracket_end(input: &str, start: usize, syntax: &impl Fn(usize) -> bool, reading: Reading) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depth = 0usize;
    let mut past_later = false;
    let mut index = start;
    while index < bytes.len() {
        let shorthand = anchor_shorthand_end(input, index)
            .filter(|_| reading.keeps_anchor(past_later))
            .or_else(|| xref_shorthand_end(input, index).filter(|_| reading.keeps(XREF_RANK, past_later)));
        let shorthand = shorthand.or_else(|| quote_attrlist_end(input, index).filter(|_| reading.keeps_quotes()));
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

/// Past the `]` of the attribute list of quoted text at `at` (`QUOTE_SUBS`:
/// `(?:\[([^\]]+)\])?` before constrained quoted text), when the quoted text it opens is
/// complete.
fn quote_attrlist_end(input: &str, at: usize) -> Option<usize> {
    let rest = input.get(at..)?.strip_prefix('[')?;
    let close = rest.find(']').filter(|&close| close > 0)?;
    let after = at + 1 + close + 1;
    let mut tail = input[after..].chars();
    let mark = tail.next()?;
    let body = tail.as_str();
    let word = |c: char| c.is_alphanumeric() || c == '_';
    // Only the constrained forms: an unconstrained one (`##`, `^`, `~`) matches its attribute
    // list from the macro's own `[` (`[^\]]+` spans the inner `[`), which is the quotes-before-
    // macros class, not a bracket rule.
    let quoted = match mark {
        '*' | '_' | '`' | '#' if !body.starts_with(mark) => {
            // (^|[^\w;:}])…X(\S|\S.*?\S)X(?!\w); `#` also not after `&`, `` ` `` not after `"'`
            let before = input[..at].chars().next_back();
            let opens = before.is_none_or(|c| {
                !(word(c) || matches!(c, ';' | ':' | '}') || (mark == '#' && c == '&') || (mark == '`' && matches!(c, '"' | '\'' | '`')))
            });
            opens
                && body.chars().next().is_some_and(|c| !c.is_whitespace())
                && body.match_indices(mark).any(|(end, _)| {
                    end > 0
                        && !body[..end].ends_with(char::is_whitespace)
                        && body[end + 1..].chars().next().is_none_or(|c| !(word(c) || (mark == '`' && matches!(c, '"' | '\'' | '`'))))
                })
        }
        _ => false,
    };
    quoted.then_some(after)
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
fn opened_rank(head: &str) -> Option<u8> {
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
