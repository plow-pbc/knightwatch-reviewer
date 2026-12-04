use knightwatch::accept::Outcome;
use knightwatch::github::{Check, CheckState, Ci, test_results};
use knightwatch::guidance;
use knightwatch::plan::PLAYBOOK;
use std::fs;

#[test]
fn guidance_requires_commands_to_run_and_checks_to_pass() {
    let prompt = guidance::prompt("Run the smoke test.");
    for (source, instructions) in [("guidance prompt", prompt.as_str()), ("playbook", PLAYBOOK)] {
        assert!(
            instructions.contains("only if every requested command ran successfully here and every requested check passed"),
            "{source} must require actual success for RESULT: PASSED"
        );
        assert!(
            instructions.contains("If a requested command cannot run here, is skipped, or fails, or a requested check does not pass, explain why and end with `RESULT: FAILED`."),
            "{source} must mark unavailable, skipped, and failed commands as RESULT: FAILED"
        );
    }
}

#[test]
fn accept_retries_when_the_last_nonempty_line_has_no_result() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("test-results.md");
    let initial = test_results(&Ci::Read(vec![]), "1234567890");
    fs::write(&path, &initial).unwrap();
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
        assert_eq!(fs::read_to_string(&path).unwrap(), initial);
        println!("retry: {why}");
    }
}

#[test]
fn accept_stages_passed_and_failed_guidance_with_the_original_ci() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("test-results.md");
    let ci = Ci::Read(vec![Check {
        name: "lint".into(),
        state: CheckState::Passed,
        detail: "success".into(),
    }]);
    let staged = test_results(&ci, "1234567890");
    let heading = "\n## Guided tests\n";
    let original_ci = staged.split_once(heading).unwrap().0;
    fs::write(&path, &staged).unwrap();
    for (status, body) in [("PASSED", "Tests passed."), ("FAILED", "One test failed.")] {
        let output = format!("{body}\n\nRESULT: {status}\n\n");
        assert_eq!(
            guidance::accept(scratch.path(), &output).unwrap(),
            Outcome::Ok
        );
        let expected = format!("{original_ci}{heading}\n**Outcome:** {status}\n\n{body}\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        println!("## Guided tests\n\n**Outcome:** {status}");
    }
}
