use acdc_parser::{Options, parse};

/// A code span's delimiter is the one its match used: a single backtick span may begin with a
/// backtick of its content (`` ``` `` is the span holding one backtick), and its content may end
/// in a character of several bytes. The parse never panics on either (proptest seed
/// `"```({"`, proptest-regressions/proptests/invariants.txt).
#[test]
fn a_code_span_is_cut_at_the_delimiter_its_match_used() {
    let cases: &[&str] = &[
        "```({",
        "a ```b",
        "x ``é` y",
        "x `é` y",
        "x ``é`` y",
        "x ```` y",
        ":a: 1\n\nx ``{a}` y",
        ":a: 1\n\nx ``é{a}` y",
    ];
    let mut failed = Vec::new();
    for source in cases {
        if std::panic::catch_unwind(|| parse(source, &Options::default()).map(|_| ())).is_err() {
            failed.push(format!("{source:?}: panicked"));
        }
    }
    assert!(failed.is_empty(), "{} of {} cases:\n{}", failed.len(), cases.len(), failed.join("\n"));
}
