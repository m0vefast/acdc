use super::{CompletionOwner as O, CompletionPart as P, CompletionPlace, completion_place};
use crate::Options;

const CURSOR: char = '█';

fn at(marked: &str) -> Option<CompletionPlace> {
    let cursor = marked.find(CURSOR).expect("cursor mark");
    let text = marked.replacen(CURSOR, "", 1);
    completion_place(&text, cursor, &Options::default())
}

fn place(marked: &str) -> (O, P, String, Vec<String>) {
    let cursor = marked.find(CURSOR).expect("cursor mark");
    let text = marked.replacen(CURSOR, "", 1);
    let p = at(marked).unwrap_or_else(|| panic!("no place for {marked:?}"));
    assert_eq!(p.written.end, cursor, "{marked:?}: written {:?} does not end at the cursor", p.written);
    (p.owner, p.part, text[p.written].to_string(), p.used)
}

fn s(v: &[&str]) -> Vec<String> {
    v.iter().map(|x| (*x).to_string()).collect()
}

fn mac(name: &str) -> O {
    O::Macro(name.to_string())
}

fn entry(index: usize, name: Option<&str>) -> P {
    P::Entry { index, name: name.map(str::to_string) }
}

#[test]
fn a_finished_block_image_answers_each_part() {
    assert_eq!(place("image::a.p█ng[]"), (mac("image::"), P::Target, "a.p".into(), s(&[])));
    assert_eq!(place("image::a.png[Alt,█]"), (mac("image::"), entry(2, None), String::new(), s(&[])));
    assert_eq!(place("image::a.png[width=200,fl█]"), (mac("image::"), entry(2, None), "fl".into(), s(&["width"])));
    assert_eq!(place("image::a.png[width=200,align=ce█]"), (mac("image::"), entry(2, Some("align")), "ce".into(), s(&["width"])));
}

#[test]
fn an_empty_target_or_list_is_still_the_macro() {
    assert_eq!(place("image::█[]"), (mac("image::"), P::Target, String::new(), s(&[])));
    assert_eq!(place("See image:█[] here."), (mac("image:"), P::Target, String::new(), s(&[])));
    assert_eq!(place("video::█[]"), (mac("video::"), P::Target, String::new(), s(&[])));
    assert_eq!(place("include::█[]"), (O::Include, P::Target, String::new(), s(&[])));
    assert_eq!(place("See <<█>>."), (O::XrefShorthand, P::Target, String::new(), s(&[])));
    assert_eq!(place("See xref:█[]."), (mac("xref:"), P::Target, String::new(), s(&[])));
    assert_eq!(place(":experimental:\n\nHit kbd:[█]."), (mac("kbd:"), entry(1, None), String::new(), s(&[])));
    assert_eq!(place("A claim.footnote:[█]"), (mac("footnote:"), entry(1, None), String::new(), s(&[])));
    assert_eq!(place("The stem:[█] value."), (mac("stem:"), entry(1, None), String::new(), s(&[])));
}

#[test]
fn a_half_typed_line_is_read_as_if_closed() {
    assert_eq!(place("image::a.png[wid█"), (mac("image::"), entry(1, None), "wid".into(), s(&[])));
    assert_eq!(place("image::a.png[中文,wid█"), (mac("image::"), entry(2, None), "wid".into(), s(&[])));
    assert_eq!(place("image::a.pn█"), (mac("image::"), P::Target, "a.pn".into(), s(&[])));
    assert_eq!(place("image:a.png[] and image:b.png[w█"), (mac("image:"), entry(1, None), "w".into(), s(&[])));
    assert_eq!(place("See <<intro█"), (O::XrefShorthand, P::Target, "intro".into(), s(&[])));
    assert_eq!(place("include::part.adoc[le█"), (O::Include, entry(1, None), "le".into(), s(&[])));
    assert_eq!(place("[source,py█\n----\nx = 1\n----"), (O::BlockAttributes("listing".into()), entry(2, None), "py".into(), s(&[])));
}

#[test]
fn a_block_attribute_line_belongs_to_the_block_below() {
    assert_eq!(place("[█]\n====\nBody.\n===="), (O::BlockAttributes("example".into()), P::Style, String::new(), s(&[])));
    assert_eq!(place("[NO█]\n====\nBody.\n===="), (O::BlockAttributes("example".into()), P::Style, "NO".into(), s(&[])));
    assert_eq!(place("[sq█]\n* one\n* two"), (O::BlockAttributes("ulist".into()), P::Style, "sq".into(), s(&[])));
    assert_eq!(place("[frame=█]\n|===\n|a\n|==="), (O::BlockAttributes("table".into()), entry(1, Some("frame")), String::new(), s(&[])));
    assert_eq!(place("[█]\n++++\nx^2\n++++"), (O::BlockAttributes("pass".into()), P::Style, String::new(), s(&[])));
}

#[test]
fn a_title_line_belongs_to_the_block_below() {
    assert_eq!(place(".█\nimage::a.png[]"), (O::BlockTitle("image".into()), P::Title, String::new(), s(&[])));
    assert_eq!(place(".█\n|===\n|a\n|==="), (O::BlockTitle("table".into()), P::Title, String::new(), s(&[])));
}

#[test]
fn an_admonition_label_being_typed_is_its_style() {
    assert_eq!(place("TI█: Body."), (O::AdmonitionLabel, P::Style, "TI".into(), s(&[])));
}

#[test]
fn attributes_and_directives() {
    assert_eq!(place(":product: Glyph\n\nThe {pro█"), (O::AttributeReference, P::AttributeName, "pro".into(), s(&[])));
    assert_eq!(place("= Doc\n:toc█\n\nText."), (O::AttributeEntry, P::AttributeName, "toc".into(), s(&[])));
    assert_eq!(place("= Doc\n:toc: █\n\nText."), (O::AttributeEntry, P::AttributeValue("toc".into()), String::new(), s(&[])));
    assert_eq!(place("ifdef::env-gi█"), (O::Conditional, P::AttributeName, "env-gi".into(), s(&[])));
    assert_eq!(place("ifndef::backend-html5,█[]\nText.\nendif::[]"), (O::Conditional, P::AttributeName, String::new(), s(&[])));
}

#[test]
fn the_closer_is_what_the_line_lacked_and_never_a_stand_in() {
    let closer = |marked: &str| at(marked).map(|p| p.closer);
    assert_eq!(closer("image::a.png█"), Some("[]".to_string()));
    assert_eq!(closer("See <<intro█"), Some(">>".to_string()));
    assert_eq!(closer("See <<█"), Some(">>".to_string()));
    assert_eq!(closer("image::a.png[wid█"), Some("]".to_string()));
    assert_eq!(closer("See image:pic.png█ here."), Some("[]".to_string()));
    assert_eq!(closer("image::a.p█ng[]"), Some(String::new()));
    assert_eq!(closer("image::█[]"), Some(String::new()));
    assert_eq!(closer("See <<intro█>> again."), Some(String::new()));
    // The reference fills its paragraph: the same span, and the reference is the owner.
    assert_eq!(closer("<<guide.adoc#█"), Some(">>".to_string()));
    assert_eq!(closer("link:part.adoc█"), Some("[]".to_string()));
}

#[test]
fn a_spelled_target_is_still_the_target() {
    for (line, target, closer) in [
        ("See xref:my%20manual.adoc█", "my%20manual.adoc", "[]"),
        ("See xref:a%3C%3Cb.adoc█", "a%3C%3Cb.adoc", "[]"),
        ("See image:%E5%AE%89%E8%A3%85%20%E6%8C%87%E5%8D%97.png█", "%E5%AE%89%E8%A3%85%20%E6%8C%87%E5%8D%97.png", "[]"),
        ("See <<other.adoc#intro█", "other.adoc#intro", ">>"),
        ("See link:part.adoc█", "part.adoc", "[]"),
        ("See xref:a<<b.adoc█", "a<<b.adoc", "[]"),
    ] {
        let cursor = line.find(CURSOR).unwrap();
        let text = line.replacen(CURSOR, "", 1);
        let p = completion_place(&text, cursor, &Options::default()).unwrap_or_else(|| panic!("no place for {line:?}"));
        assert_eq!((p.part, &text[p.written], p.closer.as_str()), (P::Target, target, closer), "{line:?}");
    }
}

#[test]
fn an_include_target_typed_before_other_text_on_its_line() {
    assert_eq!(place("include::pa█ [x]"), (O::Include, P::Target, "pa".into(), s(&[])));
    assert_eq!(at("include::pa█ [x]").map(|p| p.closer), Some("[]".to_string()));
    assert_eq!(at("See image:pic█ and image:b.png[]").map(|p| p.closer), Some("[]".to_string()));
}

#[test]
fn a_formula_block_answers_its_content_lines() {
    let (owner, part, written, _) = place("[stem]\n++++\nx + \\fr█\n++++");
    assert!(matches!(owner, O::BlockContent(_)), "{owner:?}");
    assert_eq!((part, written.as_str()), (P::Content, "x + \\fr"));
    let p = at("[latexmath]\n++++\na\n++++█").map(|p| p.part);
    assert_ne!(p, Some(P::Content), "a delimiter line is no content");
}

#[test]
fn nothing_is_answered_where_no_syntax_takes_the_cursor() {
    assert!(at("plain text█").is_none());
    assert!(at("Text [with brackets█] here.").is_none());
    assert!(at("----\nimage::a.png[█]\n----").is_none());
    assert!(at("// image::a.png[█]").is_none());
    assert!(at("Note: an ordinary█ sentence.").is_none());
}

// A place is an answer about the text before the cursor: whatever the document and wherever
// the cursor stands, the answer comes back, and what it names as written is a range of the
// text that ends at the cursor and starts at or before it. Every cursor position (on a char
// boundary) of every parser fixture, with both entries.
#[test]
fn every_cursor_of_every_fixture_gets_a_place_inside_the_text_before_it() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/tests");
    let mut docs: Vec<(String, String)> = std::fs::read_dir(&dir)
        .expect("the parser fixtures")
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "adoc"))
        .filter_map(|p| std::fs::read_to_string(&p).ok().map(|t| (p.display().to_string(), t)))
        .collect();
    docs.sort();
    assert!(docs.len() >= 500, "the parser fixtures hold {} documents", docs.len());
    let options = Options::default();
    let (mut cases, mut bad) = (0usize, Vec::new());
    for (name, text) in &docs {
        for cursor in (0..=text.len()).filter(|&c| text.is_char_boundary(c)) {
            for (entry, ask) in [
                ("completion_place", completion_place as fn(&str, usize, &Options<'_>) -> Option<CompletionPlace>),
                ("completion_place_as_written", super::completion_place_as_written),
            ] {
                cases += 1;
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| ask(text, cursor, &options))) {
                    Err(_) => bad.push(format!("{name} @{cursor} {entry}: panicked")),
                    Ok(Some(p)) if !(p.written.start <= p.written.end && p.written.end == cursor) => {
                        bad.push(format!("{name} @{cursor} {entry}: written {:?}", p.written));
                    }
                    Ok(_) => {}
                }
            }
        }
    }
    assert!(bad.is_empty(), "{} of {cases} places were not about the text before the cursor, e.g.:\n{}", bad.len(), bad[..bad.len().min(20)].join("\n"));
}
