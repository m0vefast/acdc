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
        return bracket_end(input, start, &syntax, |_| false);
    };
    bracket_end(input, start, &syntax, |rank| rank != outer)
        .or_else(|| bracket_end(input, start, &syntax, |rank| rank < outer))
}

fn bracket_end(input: &str, start: usize, syntax: &impl Fn(usize) -> bool, keeps: impl Fn(u8) -> bool) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depth = 0usize;
    for index in start..bytes.len() {
        match bytes[index] {
            b'[' if syntax(index) && opened_rank(&input[start..index]).is_some_and(&keeps) => depth += 1,
            b']' if index > start && bytes[index - 1] != b'\\' && syntax(index) => {
                if depth == 0 {
                    return Some(index);
                }
                depth -= 1;
            }
            _ => {}
        }
    }
    None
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
