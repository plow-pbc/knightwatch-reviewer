use knightwatch::accept::Outcome;
use knightwatch::guidance;
use knightwatch::stage::NO_TEST_RUN;
use std::fs;

#[test]
fn accept_retries_when_the_last_nonempty_line_has_no_result() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("test-results.md");
    fs::write(&path, NO_TEST_RUN).unwrap();
    for output in [
        "Tests passed.\n",
        "RESULT: PASSED\nThis line came later.\n",
        "Tests passed.\nRESULT: SKIPPED\n",
    ] {
        let Outcome::Retry(why) = guidance::accept(scratch.path(), output).unwrap() else {
            panic!("invalid guidance output should request a retry");
        };
        assert_eq!(
            why,
            "the last non-empty line must be RESULT: PASSED or RESULT: FAILED"
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), NO_TEST_RUN);
        println!("retry: {why}");
    }
}

#[test]
fn accept_stages_passed_and_failed_guidance_as_the_test_results() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("test-results.md");
    fs::write(&path, NO_TEST_RUN).unwrap();
    for (status, body) in [("PASSED", "Tests passed."), ("FAILED", "One test failed.")] {
        let output = format!("{body}\n\nRESULT: {status}\n\n");
        assert_eq!(
            guidance::accept(scratch.path(), &output).unwrap(),
            Outcome::Ok
        );
        let expected = format!("**Result:** {status}\n\nGuided run's report:\n\n{body}\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        println!("**Result:** {status}");
    }
}
