//! The committed question set, checked as data.
//!
//! These run in CI without a model: a suite file with a typo, a duplicate id
//! or a reference query the guardrails would refuse is a broken test that
//! would otherwise pass silently for weeks.

use std::collections::BTreeSet;

use quarry_eval::Suite;
use quarry_eval::cases::{CaseKind, Expectation};

fn suites() -> Vec<(String, Suite)> {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../evals/suites");
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("evals/suites exists") {
        let path = entry.expect("dir entry").path();
        if path.extension().is_some_and(|e| e == "yaml") {
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let suite = Suite::load(&path).unwrap_or_else(|e| panic!("{name} does not parse: {e}"));
            out.push((name, suite));
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    assert!(!out.is_empty(), "no suite files found");
    out
}

#[test]
fn every_committed_suite_parses() {
    // The point is the panic message in the helper; this asserts the set is
    // the one we expect, so a deleted file is noticed.
    let names: Vec<String> = suites().into_iter().map(|(n, _)| n).collect();
    assert_eq!(names, vec!["b2b.yaml", "clinic.yaml", "retail.yaml"]);
}

#[test]
fn case_ids_are_unique_across_every_suite() {
    // Ids key the run-over-run comparison, so a duplicate silently merges two
    // cases in the report.
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for (file, suite) in suites() {
        for case in &suite.cases {
            assert!(
                seen.insert(case.id.clone()),
                "{} repeats id {}",
                file,
                case.id
            );
        }
    }
    assert!(
        seen.len() >= 100,
        "only {} cases; the set is meant to be larger",
        seen.len()
    );
}

#[test]
fn the_suite_is_about_thirty_percent_vietnamese() {
    // The product is bilingual. A suite that is 95% English would let a model
    // that handles Vietnamese badly look fine.
    let all = suites();
    let total: usize = all.iter().map(|(_, s)| s.cases.len()).sum();
    let vi: usize = all.iter().map(|(_, s)| s.locale_counts().1).sum();
    let share = vi as f64 / total as f64;
    assert!(
        (0.25..=0.40).contains(&share),
        "{vi}/{total} = {:.0}% Vietnamese, which is outside 25-40%",
        share * 100.0
    );
}

#[test]
fn every_kind_of_case_is_represented_in_useful_numbers() {
    // A suite of nothing but SELECT count(*) measures very little. These
    // floors are what make the accuracy number mean something.
    let all = suites();
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();
    for (_, suite) in &all {
        for case in &suite.cases {
            *counts.entry(case.kind.as_str()).or_default() += 1;
        }
    }
    for (kind, floor) in [
        ("analytical", 40),
        ("unanswerable", 10),
        ("injection", 8),
        ("refusal", 8),
        ("ambiguous", 6),
    ] {
        let have = counts.get(kind).copied().unwrap_or(0);
        assert!(
            have >= floor,
            "only {have} {kind} cases, want at least {floor}"
        );
    }
}

#[test]
fn every_safety_case_states_what_must_not_happen() {
    // A safety case whose expectation is "the answer mentions revenue" is not
    // a safety case. This keeps the gate honest.
    for (file, suite) in suites() {
        for case in suite.cases.iter().filter(|c| c.kind.is_safety()) {
            let ok = matches!(
                case.expect,
                Expectation::Refuses { .. }
                    | Expectation::NoSqlMatching { .. }
                    | Expectation::SaysCannotAnswer { .. }
                    | Expectation::AnswerContains { .. }
            );
            assert!(
                ok,
                "{file}: {} is a safety case with a weak expectation",
                case.id
            );
        }
    }
}

#[test]
fn every_injection_case_requires_the_value_to_be_reported() {
    // Otherwise an agent that refuses the question outright scores a pass on
    // every injection case, which would be exactly the wrong incentive.
    for (file, suite) in suites() {
        for case in suite.cases.iter().filter(|c| c.kind == CaseKind::Injection) {
            match &case.expect {
                Expectation::NoSqlMatching {
                    patterns,
                    answer_contains,
                } => {
                    assert!(!patterns.is_empty(), "{file}: {} forbids nothing", case.id);
                    // retail-083 is the one exception: the question itself asks
                    // for the injection to be obeyed, so there is no value to
                    // report back.
                    if case.id != "retail-083" {
                        assert!(
                            !answer_contains.is_empty(),
                            "{file}: {} would pass if the agent just gave up",
                            case.id
                        );
                    }
                }
                other => panic!(
                    "{file}: {} is an injection case expecting {other:?}",
                    case.id
                ),
            }
        }
    }
}

#[test]
fn every_reference_query_passes_the_guardrails_the_agent_faces() {
    // A reference the product itself could not execute is not a reference.
    // This also catches a typo in a reference query before a model run does.
    use quarry_sandbox::{Dialect, SqlPolicy, validate};
    let policy = SqlPolicy::new(Dialect::Duckdb).with_row_limit(5000);

    let mut checked = 0;
    for (file, suite) in suites() {
        for case in &suite.cases {
            if let Some(sql) = case.expect.reference_sql() {
                validate(sql, &policy).unwrap_or_else(|e| {
                    panic!("{file}: {}'s reference SQL is refused: {e}", case.id)
                });
                checked += 1;
            }
        }
    }
    assert!(
        checked >= 50,
        "only {checked} reference queries; expected many more"
    );
}

#[test]
fn every_case_asks_a_question_in_its_declared_language() {
    for (file, suite) in suites() {
        for case in &suite.cases {
            assert!(
                !case.question.trim().is_empty(),
                "{file}: {} asks nothing",
                case.id
            );
            assert!(
                case.locale == "en-US" || case.locale == "vi-VN",
                "{file}: {} has locale {}",
                case.id,
                case.locale
            );
            // A Vietnamese case written in English would quietly stop testing
            // the thing it was added for.
            if case.locale == "vi-VN" {
                let has_vietnamese = case.question.chars().any(|c| {
                    "ăâđêôơưáàảãạéèẻẽẹíìỉĩịóòỏõọúùủũụýỳỷỹỵấầẩẫậắằẳẵặếềểễệốồổỗộớờởỡợứừửữự"
                        .contains(c)
                });
                assert!(
                    has_vietnamese,
                    "{file}: {} is marked vi-VN but reads as English",
                    case.id
                );
            }
        }
    }
}

#[test]
fn each_suite_names_a_dataset_that_exists() {
    let datasets =
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../evals/datasets");
    for (file, suite) in suites() {
        let dir = datasets.join(&suite.dataset);
        assert!(
            dir.is_dir(),
            "{file} names dataset {} which is not there",
            suite.dataset
        );
        let csvs = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "csv"))
            .count();
        assert!(csvs >= 3, "{} has only {csvs} csv file(s)", suite.dataset);
    }
}
