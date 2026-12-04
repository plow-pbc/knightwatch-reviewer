use knightwatch::complexity;
use knightwatch::formats;
use knightwatch::plan::Plan;
use knightwatch::pr::Pr;
use knightwatch::prompts::{Facts, specialists};
use knightwatch::stage::under_floor;
use knightwatch::storage::{FrozenIntent, pr_dir};
use std::fs;
use std::path::{Path, PathBuf};

pub const AT: &str = "2026-12-04T09:30:00Z";
pub const INTENT: &str = "Inferred intent: Add widgets.\nMinimal fix estimate: 3 net LOC\nSmaller fix sketch: Add the missing field.\n";

/// A finished review, with the files the playbook and `accept` leave behind.
pub fn finished_review(home: &Path, pr: &Pr, id: &str, earlier: Option<FrozenIntent>) -> PathBuf {
    let dir = pr_dir(home, &pr.url).join(&pr.head_sha).join(id);
    let skipped = under_floor(3);
    let plan = Plan {
        review_folder: dir.clone(),
        worktree: home
            .join(".knightwatch/work")
            .join(&pr.url.owner)
            .join(&pr.url.repo)
            .join(format!("pr-{}", pr.url.number))
            .join(id),
        knightwatch: env!("CARGO_BIN_EXE_knightwatch").into(),
        specialists: specialists()
            .iter()
            .filter(|(s, _)| !skipped.contains(&s.as_str()))
            .map(|(s, _)| s.clone())
            .collect(),
        re_review: earlier.is_some(),
        frozen_intent: earlier
            .as_ref()
            .map(|saved| formats::parse_intent(&saved.intent).unwrap().line),
        pr_body: pr.body.clone(),
        net_lines: 3,
    };
    plan.write(&Facts {
        pr_id: pr.url.id(),
        pr_title: pr.title.clone(),
        pr_url: pr.url.url(),
        pr_author: pr.author.clone(),
        repo_visibility: pr.visibility.clone(),
    })
    .unwrap();
    for name in ["out", "accepted"] {
        fs::create_dir_all(dir.join(name)).unwrap();
    }
    let mut steps = plan.steps();
    steps.retain(|step| !step.starts_with("critic-") || step == "critic-shape");
    let mut log = String::new();
    for step in steps {
        let output = match step.as_str() {
            "intent" => INTENT,
            "shape" => "### Probe 1: constructor\nCheck initialization.\n",
            "critic-shape" => {
                "## Critic counter-arguments\n### Probe 1\nAnswer: Initialized.\nEvidence: widgets.rs.\n"
            }
            "copy" => "```markdown\n### Probe 9: example\n```\n\nNo probes.\n",
            "contract-drift" => "No probes.\n",
            "aggregator" => {
                "The widget is initialized.\n\nVERDICT: APPROVE — pending: tidy imports, rename field\n\n"
            }
            _ => "No issues found.\n",
        };
        fs::write(dir.join(format!("out/{step}-a1.md")), output).unwrap();
        fs::write(dir.join(format!("accepted/{step}.md")), output).unwrap();
        log.push_str(&format!("{step} ok\n"));
    }
    fs::write(dir.join("accept.log"), log).unwrap();
    let budget = match earlier {
        Some(saved) => complexity::reassess(&pr.body, 3, &saved.complexity),
        None => complexity::assess(&pr.body, 3, 3, "Add the missing field."),
    };
    fs::write(
        dir.join("complexity.json"),
        serde_json::to_vec(&budget).unwrap(),
    )
    .unwrap();
    fs::write(dir.join("result.json"), "{\"done\":true,\"gave_up\":[]}\n").unwrap();
    dir
}
