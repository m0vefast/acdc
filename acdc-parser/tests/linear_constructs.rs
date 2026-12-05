//! Parse time grows linearly with document size for every construct, and the
//! parse tree of each construct document is unchanged (pinned by hash).

use std::{fmt::Write as _, time::Instant};

use acdc_parser::{Options, SafeMode, parse};
use sha2::{Digest, Sha256};

type Error = Box<dyn std::error::Error>;
type Unit = fn(usize) -> String;

const HEADER: &str = "= Doc\n:toc:\n:sectnums:\n:stem: latexmath\n\n";
const SMALL: usize = 50_000;
const LARGE: usize = 500_000;
const MAX_RATIO: f64 = 15.0;
const SNAPSHOT_SIZE: usize = 8_000;
const SNAPSHOT: &str = "tests/linear_constructs.snapshot";

fn constructs() -> Vec<(&'static str, Unit)> {
    vec![
        ("ul blank between", |i| format!("* item {i}\n\n")),
        ("ul nested no blank", |i| format!("* item {i}\n** nested {i}\n")),
        ("dlist no blank", |i| format!("term {i}:: def {i}\n")),
        ("ul separate", |i| format!("Para {i}.\n\n* item {i}\n* item {i} b\n** nested {i}\n\n")),
        ("ol separate", |i| format!("Para {i}.\n\n. step {i}\n. step {i} b\n\n")),
        ("dlist separate", |i| format!("Para {i}.\n\nterm {i}:: def {i}\nterm {i} b:: def b\n\n")),
        ("ul one flat list", |i| format!("* item {i}\n")),
        ("paragraph", |i| format!("Plain paragraph {i} with *bold* and _em_ and `mono` words.\n\n")),
        ("unordered list", |i| format!("* item {i}\n* item {i} b\n** nested {i}\n\n")),
        ("ordered list", |i| format!(". step {i}\n. step {i} b\n\n")),
        ("description list", |i| format!("term {i}:: def {i}\nterm {i} b:: def b\n\n")),
        ("checklist", |i| format!("* [ ] task {i}\n* [x] done {i}\n\n")),
        ("callout list", |i| format!("[source,js]\n----\nlet a{i} = 1; // <1>\n----\n<1> callout {i}\n\n")),
        ("table", |i| format!("|===\n| a | b\n\n| {i} | x\n| y | z\n|===\n\n")),
        ("table escaped pipe", |i| format!("|===\n| a \\| {i} | b\n| c \\| d | e\n|===\n\n")),
        ("table attribute ref", |i| format!(":cell-{i}: v{i}\n\n|===\n| {{cell-{i}}} | b\n|===\n\n")),
        ("source block", |i| format!("[source,js]\n----\ncode {i}\n----\n\n")),
        ("admonition", |i| format!("[NOTE]\n====\nadmonition {i}\n====\n\nTIP: tip {i}\n\n")),
        ("nested blocks", |i| format!("====\n.Title {i}\n****\ninner {i}\n\n* li {i}\n****\n====\n\n")),
        ("quote", |i| format!("[quote, Author {i}]\n____\nquoted {i}\n____\n\n")),
        ("footnote", |i| format!("Para {i} footnote:[note {i}].\n\n")),
        ("heading + xref", |i| format!("[[s{i}]]\n== Section {i}\n\nsee <<s{i}>> and <<s0>>.\n\n")),
        ("attribute", |i| format!(":attr-{i}: v{i}\n\nuse {{attr-{i}}} here.\n\n")),
        ("image", |i| format!("image::img{i}.png[alt {i},300,float=right]\n\n")),
        ("inline math", |i| format!("let latexmath:[f_{{{i}}}(x) = x^2] hold.\n\n")),
        ("passthrough", |i| format!("++++\n<div>raw {i}</div>\n++++\n\n")),
    ]
}

fn document(unit: Unit, size: usize) -> String {
    let mut doc = String::from(HEADER);
    let mut i = 0;
    while doc.len() < size {
        doc.push_str(&unit(i));
        i += 1;
    }
    doc
}

fn options() -> Result<Options<'static>, Error> {
    Ok(Options::builder().with_safe_mode(SafeMode::Unsafe).build()?)
}

fn seconds(doc: &str, options: &Options<'_>) -> Result<f64, Error> {
    let start = Instant::now();
    let parsed = parse(doc, options)?;
    let elapsed = start.elapsed().as_secs_f64();
    drop(parsed);
    Ok(elapsed)
}

#[test]
fn parse_time_is_linear_in_document_size() -> Result<(), Error> {
    let options = options()?;
    let mut failures = Vec::new();
    for (name, unit) in constructs() {
        let small = document(unit, SMALL);
        let large = document(unit, LARGE);
        let scale = large.len() as f64 / small.len() as f64;
        let mut small_best = f64::MAX;
        for _ in 0..3 {
            small_best = small_best.min(seconds(&small, &options)?);
        }
        let bound = small_best * MAX_RATIO * scale / 10.0;
        let mut large_best = f64::MAX;
        for _ in 0..3 {
            large_best = large_best.min(seconds(&large, &options)?);
            if large_best <= bound || large_best > bound * 4.0 {
                break;
            }
        }
        let ratio = large_best / small_best * 10.0 / scale;
        println!("{name:<20} {:>8.1} ms {:>9.1} ms  ratio {ratio:5.1}", small_best * 1e3, large_best * 1e3);
        if ratio > MAX_RATIO {
            failures.push(format!("{name}: ratio {ratio:.1}"));
        }
    }
    assert!(failures.is_empty(), "superlinear constructs: {failures:?}");
    Ok(())
}

#[test]
fn parse_tree_unchanged_by_fix() -> Result<(), Error> {
    let options = options()?;
    let mut actual = String::new();
    for (name, unit) in constructs() {
        let parsed = parse(&document(unit, SNAPSHOT_SIZE), &options)?;
        let tree = serde_json::to_string(&parsed.document())?;
        let warnings = format!("{:?}", parsed.warnings());
        let hash = Sha256::digest(format!("{tree}\n{warnings}").as_bytes());
        let hex: String = hash.iter().fold(String::new(), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        });
        let _ = writeln!(actual, "{name}\t{hex}");
    }
    if std::env::var_os("LINEAR_SNAPSHOT_WRITE").is_some() {
        std::fs::write(SNAPSHOT, &actual)?;
    }
    let expected = std::fs::read_to_string(SNAPSHOT)?;
    pretty_assertions::assert_eq!(expected, actual);
    Ok(())
}
