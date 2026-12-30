use acdc_parser::{
    Options, SourcePositions,
    ast::{LocationRef, StructuralRef},
    parse,
};

type Error = Box<dyn std::error::Error>;

/// The byte offset of a one-based line and character column in `source`.
fn byte_at(source: &str, line: u32, column: u32) -> Option<usize> {
    let start = source.split_inclusive('\n').take(line as usize - 1).map(str::len).sum::<usize>();
    let rest = source.get(start..)?;
    rest.char_indices().nth(column as usize - 1).map(|(i, _)| start + i).or(Some(start + rest.len()))
}

/// Every place whose absolute offsets, read back into the source (`SourcePositions::input_byte`),
/// do not name the bytes its line and column name.
fn misplaced(source: &str) -> Result<Vec<String>, Error> {
    let parsed = parse(source, &Options::default())?;
    let positions = SourcePositions::new(source);
    let mut out = Vec::new();
    let mut check = |what: &str, l: LocationRef<'_>| {
        for (edge, pos, abs) in [("start", l.start(), l.absolute_start()), ("end", l.end(), l.absolute_end())] {
            if pos.include_chain().is_some() {
                continue;
            }
            let want = byte_at(source, pos.line(), pos.column());
            let got = positions.input_byte(abs);
            if got.is_none() || want != got {
                out.push(format!("{what} {edge} L{}C{}: absolute {abs} reads back to {got:?}, the source puts it at {want:?}", pos.line(), pos.column()));
            }
        }
    };
    for node in parsed.document().descendants() {
        match node {
            StructuralRef::Block(b) => check("block", b.location()),
            StructuralRef::ListItem(i) => check("list item", i.location()),
            StructuralRef::TableCell(c) => check("cell", c.location()),
            _ => {}
        }
    }
    Ok(out)
}

/// Asciidoctor's reader drops the blanks and `\r` at a line's end (`Reader#prepare_lines`);
/// acdc's absolute offsets count that text, and `SourcePositions::input_byte` reads them back
/// into the source: a line written with blanks or a CRLF after it moves nothing that follows.
#[test]
fn a_line_with_trailing_blanks_moves_no_place_after_it() -> Result<(), Error> {
    let kinds: &[(&str, fn(&str) -> String)] = &[
        ("|", |t| format!("|===\n|a |b{t}\n|c |d\n|===\n")),
        ("| one per line", |t| format!("[cols=\"1,1\"]\n|===\n|a{t}\n|b{t}\n\n|c\n|d\n|===\n")),
        ("a|", |t| format!("[cols=\"2*\"]\n|===\n|a a|b{t}\n|c |d\n|===\n")),
        ("a| one per line", |t| format!("[cols=\"1,1\"]\n|===\na|a{t}\n|b\n|===\n")),
        ("l|", |t| format!("[cols=\"2*\"]\n|===\n|a l|b{t}\n|c |d\n|===\n")),
        ("l| one per line", |t| format!("[cols=\"1,1\"]\n|===\nl|a{t}\n|b\n|===\n")),
        (".2+|", |t| format!("[cols=\"2*\"]\n|===\n|a .2+|b{t}\n|c\n|===\n")),
        (".2+| one per line", |t| format!("[cols=\"1,1\"]\n|===\n.2+|a{t}\n|b\n|c\n|===\n")),
        ("CSV", |t| format!("[format=csv]\n|===\na,b{t}\nc,d\n|===\n")),
        ("DSV", |t| format!("[format=dsv]\n|===\na:b{t}\nc:d\n|===\n")),
        ("no table: a paragraph", |t| format!("one{t}\ntwo{t}\n")),
        ("no table: a list item", |t| format!("* one{t}\n* two{t}\n")),
        ("no table: a listing", |t| format!("----\none{t}\n----\n")),
        ("no table: a heading", |t| format!("== H{t}\n\ntext\n")),
    ];
    let trails = [("none", ""), ("1 blank", " "), ("3 blanks", "   "), ("a tab", "\t"), ("CR", "\r"), ("blank then CR", " \r")];
    let mut failed = Vec::new();
    let mut cases = 0;
    for (kind, table) in kinds {
        for (trail, t) in trails {
            cases += 1;
            let source = format!("= T\n\n{}\npara\n\n== S\n\nend\n", table(t));
            let wrong = misplaced(&source)?;
            if !wrong.is_empty() {
                failed.push(format!("{kind} / {trail}: {source:?}\n  {}", wrong.join("\n  ")));
            }
        }
    }
    assert!(failed.is_empty(), "{} of {cases} cases:\n{}", failed.len(), failed.join("\n"));
    Ok(())
}
