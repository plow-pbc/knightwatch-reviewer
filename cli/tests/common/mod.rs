#![allow(dead_code)]

use knightwatch::complexity;
use knightwatch::formats;
use knightwatch::plan::Plan;
use knightwatch::pr::PrUrl;
use knightwatch::prompts::specialists;
use knightwatch::stage::under_floor;
use knightwatch::storage::FrozenIntent;
use knightwatch::target::{Kind, Target};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

/// Writes `text` to `path` as an executable script.
pub fn script(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

/// PR 7 of acme/widgets at `head`, fetched from `remote`.
pub fn pr(head: &str, remote: &str) -> Target {
    Target {
        owner: "acme".into(),
        repo: "widgets".into(),
        title: "Add widgets".into(),
        body: "Adds widgets.".into(),
        author: "octo".into(),
        head_sha: head.into(),
        visibility: "private".into(),
        kind: Kind::Pr {
            url: PrUrl::parse("https://github.com/acme/widgets/pull/7").unwrap(),
            remote: remote.into(),
            base_branch: "main".into(),
            linked_issues: vec![],
        },
    }
}

pub const AT: &str = "2026-12-04T09:30:00Z";
pub const INTENT: &str = "Inferred intent: Add widgets.\nMinimal fix estimate: 3 net LOC\nSmaller fix sketch: Add the missing field.\n";

/// The plan and accepted outputs the verdict and history readers use.
pub fn finished_review(
    home: &Path,
    pr: &Target,
    id: &str,
    earlier: Option<FrozenIntent>,
) -> PathBuf {
    finished_review_with_guidance(home, pr, id, earlier, None)
}

pub fn finished_review_with_guidance(
    home: &Path,
    pr: &Target,
    id: &str,
    earlier: Option<FrozenIntent>,
    guidance: Option<&str>,
) -> PathBuf {
    let dir = pr.dir(home).join(&pr.head_sha).join(id);
    let skipped = under_floor(3);
    let plan = Plan {
        review_folder: dir.clone(),
        worktree: home
            .join(".knightwatch/work")
            .join(&pr.owner)
            .join(&pr.repo)
            .join(pr.folder())
            .join(id),
        knightwatch: env!("CARGO_BIN_EXE_knightwatch").into(),
        specialists: specialists()
            .iter()
            .filter(|(s, _)| !skipped.contains(&s.as_str()))
            .map(|(s, _)| s.clone())
            .collect(),
        re_review: earlier.is_some(),
        whole_pr: true,
        frozen_intent: earlier
            .as_ref()
            .map(|saved| formats::parse_intent(&saved.intent).unwrap().line),
        guidance: guidance.map(str::to_owned),
        pr_body: pr.body.clone(),
        net_lines: 3,
        changed_lines: 3,
    };
    fs::create_dir_all(dir.join("accepted")).unwrap();
    fs::write(dir.join("plan.json"), serde_json::to_vec(&plan).unwrap()).unwrap();
    let mut steps = plan.steps();
    steps.retain(|step| !step.starts_with("critic-") || step == "critic-shape");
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
            "guidance" => "Tests passed.\n\nRESULT: PASSED\n\n",
            _ => "No issues found.\n",
        };
        fs::write(dir.join(format!("accepted/{step}.md")), output).unwrap();
    }
    let budget = match earlier {
        Some(saved) => complexity::reassess(&pr.body, 3, &saved.complexity),
        None => complexity::assess(&pr.body, 3, 3, "Add the missing field."),
    };
    fs::write(
        dir.join("complexity.json"),
        serde_json::to_vec(&budget).unwrap(),
    )
    .unwrap();
    dir
}
