use rpatchtrial::run_record::{EndReason, GradingOutcome, RunRecord};

#[test]
fn the_public_sample_is_a_valid_run_record() {
    let bytes = include_bytes!("../examples/run-record.sample.json");
    let record = RunRecord::from_json_bytes(bytes).expect("sample parses");
    record.validate().expect("sample satisfies every invariant");
    assert_eq!(record.schema_version, 1);
    assert_eq!(record.end_reason, EndReason::Submitted);
    assert_eq!(
        record.grading.as_ref().unwrap().outcome,
        GradingOutcome::Passed
    );
    assert!(record.cleanup.verified);
    assert!(record.candidate.is_some());
    assert!(record
        .grading
        .as_ref()
        .unwrap()
        .checks
        .iter()
        .all(|check| check.executed && check.status.is_some()));
}

#[test]
fn the_public_sample_contains_no_credentials_or_local_paths() {
    let text = std::str::from_utf8(include_bytes!("../examples/run-record.sample.json"))
        .expect("sample is UTF-8");
    for needle in [
        "Bearer ",
        "secret-token",
        "rpt-sentinel",
        "sk-",
        "D:\\Demo",
        "target\\p02",
    ] {
        assert!(!text.contains(needle), "sample contains {needle:?}");
    }
}
