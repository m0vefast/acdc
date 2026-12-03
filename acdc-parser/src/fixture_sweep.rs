//! Every `.adoc` fixture in the parser and the converters, for whole-corpus invariants.

use std::path::{Path, PathBuf};

use crate::model::{Block, section::HeadingId};

fn adoc_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            adoc_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "adoc") {
            out.push(path);
        }
    }
}

/// Each fixture's path and source, with the options it is parsed under.
pub(crate) fn every_fixture() -> Vec<(PathBuf, String, crate::Options<'static>)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    adoc_files(&root.join("fixtures"), &mut files);
    adoc_files(&root.join("../converters"), &mut files);
    files.sort();
    assert!(files.len() > 100, "found {} fixtures", files.len());
    files
        .into_iter()
        .filter_map(|file| {
            let source = std::fs::read_to_string(&file).ok()?;
            let options = crate::Options::builder()
                .with_safe_mode(crate::SafeMode::Unsafe)
                .with_base_dir(file.parent().unwrap_or(root))
                .build()
                .unwrap_or_default();
            Some((file, source, options))
        })
        .collect()
}

#[derive(Default)]
struct Headings {
    seen: usize,
    unassigned: usize,
}

impl<'a> crate::grammar::reference_walk::ReferenceVisitor<'a> for Headings {
    type Error = std::convert::Infallible;

    fn section(
        &mut self,
        section: &mut crate::model::Section<'a>,
        _record_toc: bool,
    ) -> Result<(), Self::Error> {
        self.seen += 1;
        self.unassigned += usize::from(matches!(section.id, HeadingId::Unassigned));
        Ok(())
    }

    fn discrete_heading(
        &mut self,
        heading: &mut crate::model::DiscreteHeading<'a>,
    ) -> Result<(), Self::Error> {
        self.seen += 1;
        self.unassigned += usize::from(matches!(heading.id, HeadingId::Unassigned));
        Ok(())
    }
}

fn serialized_headings(value: &serde_json::Value) -> usize {
    match value {
        serde_json::Value::Object(map) => {
            let own = usize::from(matches!(
                map.get("name").and_then(serde_json::Value::as_str),
                Some("section" | "heading")
            ));
            own + map.values().map(serialized_headings).sum::<usize>()
        }
        serde_json::Value::Array(items) => items.iter().map(serialized_headings).sum(),
        _ => 0,
    }
}

// Every delimiter in every fixture followed by a character of more than one byte: the parser
// never steps one byte past a delimiter into the middle of a character.
#[test]
fn a_multibyte_character_after_any_delimiter_parses_without_a_panic() {
    const DELIMITERS: &[char] = &['[', ']', '{', '}', '<', '>', ':', '*', '_', '#', '`', '+', '^', '~', '|', '\\', '.', ','];
    let mut panicked = Vec::new();
    let mut parses = 0;
    for (file, source, options) in every_fixture() {
        for &delimiter in DELIMITERS {
            if !source.contains(delimiter) {
                continue;
            }
            let mutated = source.replace(delimiter, &format!("{delimiter}é"));
            parses += 1;
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let _ = crate::parse(&mutated, &options);
            }));
            if outcome.is_err() {
                panicked.push(format!("{} after {delimiter:?}", file.display()));
            }
        }
    }
    assert!(parses > 1000, "only {parses} documents parsed");
    assert!(panicked.is_empty(), "{} of {parses} documents panicked: {panicked:#?}", panicked.len());
}

// A parsed heading's id is decided (assigned, or omitted under `:sectids!:`), never left
// for a reader to generate. The serialized tree counts headings by a walk of its own, so a
// heading the id pass never reaches shows up as a count mismatch.
#[test]
fn every_parsed_heading_has_its_id_decided() {
    let mut wrong = Vec::new();
    for (file, source, options) in every_fixture() {
        let Ok(parsed) = crate::parse(&source, &options) else { continue };
        let mut blocks: Vec<Block<'_>> = parsed.document_storage().blocks.clone();
        let mut headings = Headings::default();
        crate::grammar::reference_walk::blocks(&mut headings, &mut blocks, true)
            .unwrap_or_else(|never| match never {});
        let serialized = serde_json::to_value(parsed.document_storage())
            .map(|value| serialized_headings(&value))
            .unwrap_or_default();
        if headings.unassigned > 0 || headings.seen != serialized {
            wrong.push(format!(
                "{}: {} unassigned, {} walked, {} serialized",
                file.display(),
                headings.unassigned,
                headings.seen,
                serialized
            ));
        }
    }
    assert!(wrong.is_empty(), "{} fixtures: {wrong:#?}", wrong.len());
}
