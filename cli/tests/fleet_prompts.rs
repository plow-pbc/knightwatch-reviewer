//! Every step's prompt against the fleet's own `build_prompt` in
//! `lib/pipeline.py`, run with python3 on the same facts.

use knightwatch::prompts::{Facts, assemble, is_specialist, steps};
use std::path::PathBuf;
use std::process::Command;

fn checkout() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn facts() -> Facts {
    Facts {
        pr_id: "acme/widgets#7".into(),
        pr_title: "Add {{PR_AUTHOR}}'s widget totals".into(),
        pr_url: "https://github.com/acme/widgets/pull/7".into(),
        pr_author: "octo-dev".into(),
        repo_visibility: "private".into(),
        has_pr: true,
    }
}

fn fleet_kind(step: &str) -> &'static str {
    match step {
        "aggregator" => "aggregator",
        s if s.starts_with("critic-") => "critic",
        s if is_specialist(s) => "specialist",
        _ => "standalone",
    }
}

fn fleet_prompt(step: &str, f: &Facts) -> String {
    let script = "import sys; sys.path.insert(0, sys.argv[1] + '/lib'); import pipeline; \
                  sys.stdout.write(pipeline.build_prompt(sys.argv[2], sys.argv[3], sys.argv[1] + '/prompts', *sys.argv[4:8]))";
    let out = Command::new("python3")
        .args(["-I", "-c", script])
        .arg(checkout())
        .args([
            fleet_kind(step),
            step,
            &f.pr_id,
            &f.pr_title,
            &f.pr_url,
            &f.pr_author,
        ])
        .env("OPERATOR_NAME", "the reviewer")
        .env("REPO_VISIBILITY", &f.repo_visibility)
        .output()
        .expect("python3 runs the fleet's build_prompt");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn every_prompt_matches_the_fleets() {
    let f = facts();
    let steps = steps();
    assert_eq!(steps.len(), 3 + 8 + 8 + 1);
    for step in &steps {
        let ours = assemble(step, &f).unwrap();
        assert!(!ours.contains("{{"), "{step} has an unfilled placeholder");
        assert_eq!(ours, fleet_prompt(step, &f), "{step}");
    }
}

#[test]
fn an_unknown_step_has_no_prompt() {
    assert!(assemble("critic-nobody", &facts()).is_err());
    assert!(assemble("summary", &facts()).is_err());
}
