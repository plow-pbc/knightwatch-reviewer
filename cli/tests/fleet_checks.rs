//! `accept`'s critic check, each step's reasoning effort and the playbook's
//! models against the fleet's own `lib/pipeline.py`, run with python3.

use knightwatch::formats::check_critic;
use knightwatch::plan::effort;
use std::path::PathBuf;
use std::process::Command;

fn python(script: &str, args: &[&str]) -> String {
    let checkout = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf();
    let out = Command::new("python3")
        .args(["-I", "-c"])
        .arg(format!(
            "import sys; sys.path.insert(0, sys.argv[1] + '/lib'); import pipeline; {script}"
        ))
        .arg(&checkout)
        .args(args)
        .output()
        .expect("python3 runs the fleet's pipeline");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn critic_checks_agree_with_the_fleet() {
    let spec = "### Probe 1\nq\n\n### Probe 2\nq\n";
    let one = "### Probe 1\n**Answer:** no\n**Evidence:** e\n";
    let two = "### Probe 2\n**Answer:** yes\n**Evidence:** e\n";
    let h2 = "## Critic counter-arguments\n\n";
    let cases: Vec<(&str, String)> = vec![
        (spec, format!("{h2}{one}{two}")),
        (spec, format!("{h2}{one}")),
        (spec, format!("{one}{two}")),
        (spec, format!("{h2}{one}{two}{one}")),
        (spec, format!("{h2}{one}{two}### Probe 9\n### Probe 9\n")),
        (spec, format!("{h2}{one}### Probe 2\n**Answer:** yes\n")),
        (spec, format!("{h2}{one}```\n{two}```\n")),
        (spec, format!("{h2}{one}{two}```\n### Probe 1\n```\n")),
        ("No probes.\n", "No probes.\n".into()),
        ("No probes.\n", format!("{h2}{one}")),
        (
            "```\n### Probe 1\n```\nNo probes.\n",
            " No probes. \n".into(),
        ),
        ("### Probe 1\n### Probe 1\n", format!("{h2}{one}")),
    ];
    for (spec, critic) in &cases {
        let fleet = python(
            "r = pipeline._validate_critic_output(sys.argv[2], sys.argv[3]); print('ok' if r is None else 'err')",
            &[spec, critic],
        );
        let ours = if check_critic(spec, critic).is_ok() {
            "ok"
        } else {
            "err"
        };
        assert_eq!(ours, fleet.trim(), "spec {spec:?} critic {critic:?}");
    }
}

#[test]
fn effort_agrees_with_the_fleet() {
    let sizes = ["0", "120", "499", "500", "5000"];
    let fleet = python(
        "print(' '.join(pipeline._reasoning_effort(int(n)) for n in sys.argv[2:]))",
        &sizes,
    );
    let ours: Vec<&str> = sizes
        .iter()
        .map(|n| effort("security", n.parse().unwrap()))
        .collect();
    assert_eq!(fleet.trim(), ours.join(" "));
    assert_eq!(effort("critic-security", 120), "medium");
    assert_eq!(effort("dead-code-search", 5000), "medium");
    assert_eq!(effort("aggregator", 120), "xhigh");
}

#[test]
fn the_playbook_names_the_models_the_fleet_pins() {
    let playbook = knightwatch::plan::playbook();
    let model = python("print(pipeline.MODEL)", &[]);
    let model = model.trim();
    assert!(
        playbook.contains(&format!("`MODEL` is `{model}` for every step")),
        "the playbook doesn't name {model}"
    );
    let pins = python("print(pipeline.model_for('security'))", &[]);
    let security = pins.trim();
    assert!(
        playbook.contains(&format!("`security`, which runs on `{security}`")),
        "the playbook doesn't run security on {security}"
    );
}
