use acdc_parser::{
    Options,
    ast::{BlockKind, BlockRef, InlineKind, InlineRef},
    parse, parse_inline,
};

type Error = Box<dyn std::error::Error>;

#[test]
fn a_footnote_after_an_unfinished_link_label_is_label_text() -> Result<(), Error> {
    // Asciidoctor 2.0.26 ends `link:…[Unfinished ((Term)) footnote:one[Only note.]` at the
    // note's `]`: the footnote is label text and the document has no footnote.
    let parsed = acdc_parser::parse(
        include_str!("../../fixtures/tests/incomplete_links.adoc"),
        &Options::default(),
    )?;
    assert_eq!(parsed.document().footnotes().count(), 0);
    // `Reuse footnote:one[].` then names no note; Asciidoctor warns the same.
    let [warning] = parsed.warnings() else {
        return Err(format!("expected one warning: {:?}", parsed.warnings()).into());
    };
    assert!(
        matches!(&warning.kind, acdc_parser::WarningKind::ContentRecovery { message } if message == "invalid footnote reference: one"),
        "{warning:?}"
    );
    Ok(())
}

#[rstest::rstest]
fn incomplete_links_keep_targets_literal_and_source_spans(
    #[values(
        "https://example.org",
        "http://example.org",
        "ftp://example.org",
        "irc://example.org",
        "mailto:user@example.org",
        "user@example.org",
        "https://user@example.org",
        "\\https://example.org",
        "\\\\https://example.org",
        "manual.html",
        "école.html"
    )]
    target: &str,
    #[values("", "[Unfinished", "[Escaped\\]")] suffix: &str,
) -> Result<(), Error> {
    let source = format!("α link:{target}{suffix}");
    let parsed = parse_inline(&source, &Options::default())?;
    let mut text = String::new();
    for node in parsed.content().inlines() {
        let InlineKind::Plain(plain) = node.kind() else {
            return Err(format!("unexpected node for {source}: {node:?}").into());
        };
        text.push_str(plain.text());
        let location = &plain.location();
        assert_eq!(
            &source[location.absolute_start()..=location.absolute_end()],
            plain.text()
        );
        assert_eq!(
            location.start().column() as usize,
            source[..location.absolute_start()].chars().count() + 1
        );
    }
    assert_eq!(text, source);
    Ok(())
}

#[test]
fn a_url_inside_a_link_label_ends_the_label_at_its_bracket() -> Result<(), Error> {
    // Asciidoctor 2.0.26: one link to the outer target, labelled
    // `Before https://valid.example[Valid` (a URL inside does not nest).
    let source = "link:https://unfinished.example[Before https://valid.example[Valid]";
    let parsed = parse_inline(source, &Options::default())?;
    let links: Vec<_> = parsed
        .content()
        .inlines()
        .filter_map(|node| {
            if let InlineKind::Link(link) = node.kind() {
                Some(link)
            } else {
                None
            }
        })
        .collect();
    let [link] = links.as_slice() else {
        return Err(format!("expected the outer link: {:?}", parsed.content()).into());
    };
    assert_eq!(link.target().to_string(), "https://unfinished.example");
    let [InlineKind::Plain(label)] = &*link.text().inlines().map(InlineRef::kind).collect::<Vec<_>>() else {
        return Err("expected a plain label".into());
    };
    assert_eq!(label.text(), "Before https://valid.example[Valid");
    assert_eq!(
        &source[link.location().absolute_start()..=link.location().absolute_end()],
        source
    );
    Ok(())
}

#[test]
fn incomplete_links_cannot_be_completed_by_late_attributes() -> Result<(), Error> {
    for label in ["{open}Label]", "[Label{close}", "{open}Label{close}"] {
        for (subs, linked) in [("macros,attributes", false), ("attributes,macros", true)] {
            let source = format!(
                ":open: [\n:close: ]\n\n[subs=\"{subs}\"]\nlink:https://example.org{label}\n"
            );
            let parsed = parse(&source, &Options::default())?;
            let [BlockKind::Paragraph(paragraph)] = &*parsed
                .document()
                .blocks()
                .map(BlockRef::kind)
                .collect::<Vec<_>>()
            else {
                return Err("expected paragraph".into());
            };
            assert_eq!(
                paragraph.content().inlines().any(|node| matches!(
                    node.kind(),
                    InlineKind::Footnote(_)
                        | InlineKind::Icon(_)
                        | InlineKind::Image(_)
                        | InlineKind::KeyboardShortcut(_)
                        | InlineKind::Button(_)
                        | InlineKind::MenuPath(_)
                        | InlineKind::UrlMacro(_)
                        | InlineKind::Link(_)
                        | InlineKind::Mailto(_)
                        | InlineKind::Autolink(_)
                        | InlineKind::CrossReference(_)
                        | InlineKind::Passthrough(_)
                        | InlineKind::Stem(_)
                        | InlineKind::IndexTerm(_)
                )),
                linked,
                "{source}"
            );
        }
    }
    Ok(())
}
