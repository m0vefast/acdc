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
/// Asciidoctor does not extract either: it has no rank.
pub(crate) fn macro_rank(token: &str) -> Option<u8> {
    let colon = token.find(':')?;
    let name = &token[..colon];
    if token[colon..].starts_with("://") && !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphabetic()) {
        return Some(5);
    }
    Some(match name {
        "stem" | "latexmath" | "asciimath" => 0,
        "kbd" | "btn" => 1,
        "menu" => 2,
        "image" | "icon" => 3,
        "indexterm" | "indexterm2" => 4,
        "link" | "mailto" => 6,
        "anchor" => 8,
        "xref" => 9,
        "footnote" | "footnoteref" => 10,
        _ => return None,
    })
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
/// says.
pub(super) fn unescaped_bracket_end(input: &str, start: usize, nesting: Nesting) -> Option<usize> {
    let bytes = input.as_bytes();
    let mut depth = 0usize;
    for index in start..bytes.len() {
        match bytes[index] {
            b'[' if opens_macro(&input[start..index], nesting) => depth += 1,
            b']' if index > start && bytes[index - 1] != b'\\' => {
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

/// Whether the text before a `[` ends in the name and target of a macro that `nesting` lets
/// keep its brackets.
fn opens_macro(head: &str, nesting: Nesting) -> bool {
    let Nesting::Except(outer) = nesting else {
        return false;
    };
    let token_start = head
        .char_indices()
        .rev()
        .find(|&(_, c)| c.is_whitespace() || c == '[' || c == ']')
        .map_or(0, |(index, c)| index + c.len_utf8());
    let token = &head[token_start..];
    // The macro name starts the token or follows a non-alphanumeric byte (`x(link:…`).
    token.match_indices(':').any(|(colon, _)| {
        let name_start = token[..colon]
            .char_indices()
            .rev()
            .find(|&(_, c)| !c.is_ascii_alphanumeric())
            .map_or(0, |(index, c)| index + c.len_utf8());
        macro_rank(&token[name_start..]).is_some_and(|rank| rank != outer)
    })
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
