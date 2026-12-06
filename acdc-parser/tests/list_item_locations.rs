use acdc_parser::{Options, ast::StructuralRef, parse};

type Error = Box<dyn std::error::Error>;

/// Each list item's marker and checklist box as written, read through their locations.
fn items(source: &str) -> Result<Vec<(String, Option<String>)>, Error> {
    let parsed = parse(source, &Options::default())?;
    let text = |l: acdc_parser::ast::LocationRef<'_>| source[l.absolute_start()..=l.absolute_end()].to_string();
    parsed
        .document()
        .descendants()
        .filter_map(|node| match node {
            StructuralRef::ListItem(item) => Some(item),
            _ => None,
        })
        .map(|item| Ok((item.marker_location().map(text).ok_or("an item without its marker's place")?, item.checkbox_location().map(text))))
        .collect()
}

/// Asciidoctor reads one box, at the start of an item's text (`Parser.parse_list_item`):
/// a `[x]` anywhere else is text and has no box location.
#[test]
fn an_items_marker_and_box_are_where_they_are_written() -> Result<(), Error> {
    let cases: &[(&str, &[(&str, Option<&str>)])] = &[
        ("* [x] done\n* [ ] open\n", &[("*", Some("[x]")), ("*", Some("[ ]"))]),
        ("* [*] star\n", &[("*", Some("[*]"))]),
        ("* see <<sec,the [x] part>>\n", &[("*", None)]),
        ("* [x] see <<sec,the [x] part>>\n", &[("*", Some("[x]"))]),
        ("- plain [x] inside\n", &[("-", None)]),
        ("* [x] parent\n** [ ] child\n", &[("*", Some("[x]")), ("**", Some("[ ]"))]),
        (". one\n. two\n", &[(".", None), (".", None)]),
        ("1. one\n", &[("1.", None)]),
        ("  * [ ] indented\n", &[("*", Some("[ ]"))]),
        ("====\n* [x] in an example\n** [ ] nested\n====\n", &[("*", Some("[x]")), ("**", Some("[ ]"))]),
        ("|===\na|* [x] in a cell\n|===\n", &[("*", Some("[x]"))]),
        (". one\n+\n* [ ] attached\n", &[(".", None), ("*", Some("[ ]"))]),
    ];
    let mut failed = Vec::new();
    for (source, want) in cases {
        let got = items(source)?;
        let want: Vec<(String, Option<String>)> = want.iter().map(|(m, b)| ((*m).to_string(), b.map(str::to_string))).collect();
        if got != want {
            failed.push(format!("{source:?}: got {got:?}, want {want:?}"));
        }
    }
    assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
    Ok(())
}
