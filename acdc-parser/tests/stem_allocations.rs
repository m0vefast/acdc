use std::{hint::black_box, process::Command};

use acdc_parser::{Options, parse};
use acdc_thread_alloc::{Region, ThreadCounting};

#[global_allocator]
static GLOBAL: ThreadCounting = ThreadCounting;

#[test]
fn stem_preprocessing_allocation_budgets() -> Result<(), Box<dyn std::error::Error>> {
    // Pin time in a child process so timestamp-cache refreshes cannot enter
    // the measured region, without changing this process's environment.
    if std::env::var("SOURCE_DATE_EPOCH").as_deref() != Ok("0") {
        let status = Command::new(std::env::current_exe()?)
            .arg("--exact")
            .arg("stem_preprocessing_allocation_budgets")
            .arg("--nocapture")
            .env("SOURCE_DATE_EPOCH", "0")
            .status()?;
        assert!(status.success());
        return Ok(());
    }

    let options = Options::default();
    let prose = "Plain words with *strong* and _emphasis_. ".repeat(100);
    // Byte budgets allow small target-dependent differences in type layout.
    for (name, source, allocations, reallocations, bytes) in [
        ("prose", prose.as_str(), 822, 8, 355_880),
        // 7_768 → 7_912 bytes: the class 8-12 commits (d6896682..617c3348) (DECISIONS 564).
        ("formula", "Before stem:[x^2] after.", 23, 0, 7_912),
        (
            "protected",
            ":value: expanded\n\nBefore stem:[{value} *x* +y+ --] after {value}.",
            // 49 → 50: the document's counter registry, one per parse like the footnote tracker.
            // 50 → 52: where each substituted reference stands, its buffer ranges and the
            // document's locations (DECISIONS 474, 481); bytes set to 15_000, measured 12_431 with
            // those two tables and the section numbering (DECISIONS 482, 485).
            // 52 → 53: the class 8-12 commits (d6896682..617c3348) (DECISIONS 566).
            53,
            4,
            15_000,
        ),
    ] {
        let _ = black_box(parse(source, &options)?);
        let region = Region::new(GLOBAL);
        let parsed = parse(source, &options)?;
        let stats = region.change();
        assert!(stats.allocations <= allocations, "{name}: {stats:?}");
        assert!(stats.reallocations <= reallocations, "{name}: {stats:?}");
        assert!(stats.bytes_allocated <= bytes + 128, "{name}: {stats:?}");
        let _ = black_box(parsed);
    }
    Ok(())
}
