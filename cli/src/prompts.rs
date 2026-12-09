//! The fleet's `prompts/`, built into the binary, and each step's full
//! prompt assembled as `lib/pipeline.py`'s `build_prompt` assembles it.

use std::sync::LazyLock;

macro_rules! prompt_files {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../../prompts/", $name)))),*]
    };
}

const FILES: &[(&str, &str)] = prompt_files!(
    "policy.md",
    "common-header.md",
    "critic.md",
    "aggregator.md",
    "voice.md",
    "probe-schema.md",
    "standalone/intent.md",
    "standalone/dead-code-search.md",
    "standalone/momentum.md",
    "specialists/security.md",
    "specialists/data-integrity.md",
    "specialists/architecture-refined.md",
    "specialists/contract-drift.md",
    "specialists/shape.md",
    "specialists/copy.md",
    "specialists/tests.md",
    "specialists/consumers.md",
);

/// The specialists in run order, each with its floor: it runs only when the
/// reviewed diff has at least that many changed lines. `lib/pipeline.py`
/// reads the same `prompts/specialists.json`.
pub fn specialists() -> &'static [(String, u64)] {
    static ROSTER: LazyLock<Vec<(String, u64)>> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../prompts/specialists.json")).unwrap()
    });
    &ROSTER
}

pub fn is_specialist(name: &str) -> bool {
    specialists().iter().any(|(s, _)| s == name)
}

const VOICE_MARKER: &str = "<!-- INSERT_VOICE_HERE -->";

/// A file from `prompts/`, such as `probe-schema.md`.
pub fn file(name: &str) -> Option<&'static str> {
    FILES
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, text)| *text)
}

/// Every step that has a prompt, by the fleet's agent names.
pub fn steps() -> Vec<String> {
    let mut v: Vec<String> = ["intent", "dead-code-search", "momentum"]
        .map(String::from)
        .to_vec();
    v.extend(specialists().iter().map(|(s, _)| s.clone()));
    v.extend(specialists().iter().map(|(s, _)| format!("critic-{s}")));
    v.push("aggregator".into());
    v
}

/// What fills a prompt's placeholders.
#[derive(Debug, Clone)]
pub struct Facts {
    /// `owner/repo#N`, or for a branch review `owner/repo@branch`.
    pub pr_id: String,
    pub pr_title: String,
    /// The PR's URL; for a branch review, the repository's.
    pub pr_url: String,
    pub pr_author: String,
    pub repo_visibility: String,
}

/// `step`'s prompt: the policy, then the step's template with its
/// placeholders filled. An unknown step, or a placeholder nothing fills, is
/// an error.
pub fn assemble(step: &str, facts: &Facts) -> Result<String, String> {
    let mut subs = vec![
        ("PR_ID", facts.pr_id.as_str()),
        ("PR_TITLE", &facts.pr_title),
        ("PR_URL", &facts.pr_url),
        ("PR_AUTHOR", &facts.pr_author),
        ("OPERATOR_NAME", "the reviewer"),
        ("REPO_VISIBILITY", &facts.repo_visibility),
    ];
    let template = if let Some(angle) = step.strip_prefix("critic-").filter(|a| is_specialist(a)) {
        subs.extend([("ANGLE", angle), ("SPECIALIST_NAME", angle)]);
        file("critic.md").unwrap().to_string()
    } else if is_specialist(step) {
        subs.push(("SPECIALIST_NAME", step));
        let body = file(&format!("specialists/{step}.md")).unwrap();
        let header = file("common-header.md").unwrap();
        // The self-heal line recovers inputs from the PR, which a branch
        // review has none of.
        let header = match crate::pr::PrUrl::parse(&facts.pr_url) {
            Ok(_) => header.to_string(),
            Err(_) => without_pr_recovery(header),
        };
        format!("{header}\n{body}")
    } else if step == "aggregator" {
        let voice = strip_leading_comment(file("voice.md").unwrap()).trim_end_matches('\n');
        file("aggregator.md")
            .unwrap()
            .replacen(VOICE_MARKER, voice, 1)
    } else if let Some(text) = file(&format!("standalone/{step}.md")) {
        subs.push(("SPECIALIST_NAME", ""));
        text.to_string()
    } else {
        return Err(format!("no prompt for step {step:?}"));
    };
    let unfilled: Vec<&str> = placeholders(&template)
        .filter(|p| !subs.iter().any(|(k, _)| k == p))
        .collect();
    if !unfilled.is_empty() {
        return Err(format!(
            "the {step} prompt has placeholders knightwatch can't fill: {unfilled:?}"
        ));
    }
    // One replace per key, in this order, as the fleet does.
    let body = subs
        .iter()
        .fold(template, |t, (k, v)| t.replace(&format!("{{{{{k}}}}}"), v));
    let policy = strip_leading_comment(file("policy.md").unwrap()).trim_end_matches('\n');
    Ok(format!("{policy}\n\n{body}"))
}

/// `header` without its line that fetches from the PR with `gh pr diff`.
fn without_pr_recovery(header: &str) -> String {
    let line = header
        .lines()
        .find(|l| l.contains("gh pr diff"))
        .expect("common-header.md recovers with gh pr diff");
    header.replacen(&format!("{line}\n\n"), "", 1)
}

/// The keys of `{{KEY}}` placeholders in `text`.
fn placeholders(text: &str) -> impl Iterator<Item = &str> {
    text.split("{{").skip(1).filter_map(|rest| {
        let key = &rest[..rest.find("}}")?];
        (!key.is_empty() && key.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')).then_some(key)
    })
}

/// `text` without a leading `<!-- … -->` maintainer comment, ended at the
/// first `-->`, as the fleet's `_strip_leading_html_comment` does.
pub fn strip_leading_comment(text: &str) -> &str {
    if !text.trim_start().starts_with("<!--") {
        return text;
    }
    let start = text.find("<!--").unwrap();
    match text[start..].find("-->") {
        Some(end) => text[start + end + 3..].trim_start_matches('\n'),
        None => text,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_comments_are_stripped() {
        assert_eq!(strip_leading_comment("  <!-- a\nb -->\n\nbody"), "body");
        assert_eq!(strip_leading_comment("body <!-- x -->"), "body <!-- x -->");
        assert_eq!(strip_leading_comment("<!-- open"), "<!-- open");
    }

    #[test]
    fn only_a_pr_review_is_told_to_recover_from_the_pr() {
        let pr = Facts {
            pr_id: "o/r#7".into(),
            pr_title: "t".into(),
            pr_url: "https://github.com/o/r/pull/7".into(),
            pr_author: "a".into(),
            repo_visibility: "private".into(),
        };
        // Only the URL differs, so the line is all that goes.
        let branch = Facts {
            pr_url: "https://github.com/o/r".into(),
            ..pr.clone()
        };
        let with = assemble("shape", &pr).unwrap();
        let without = assemble("shape", &branch).unwrap();
        let line = with
            .lines()
            .find(|l| l.starts_with("**Self-heal:** If any scratch file above"))
            .unwrap();
        assert!(line.contains("gh pr diff N --repo owner/repo"));
        assert_eq!(
            without,
            with.replace(&format!("{line}\n\n"), "")
                .replace(&pr.pr_url, &branch.pr_url)
        );
    }

    #[test]
    fn placeholders_are_found() {
        let found: Vec<&str> = placeholders("{{A_B}} {{lower}} {{}} {{C}}").collect();
        assert_eq!(found, ["A_B", "C"]);
    }
}
