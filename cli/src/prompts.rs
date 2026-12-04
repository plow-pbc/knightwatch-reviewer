//! The fleet's `prompts/`, built into the binary, and each step's full
//! prompt assembled as `lib/pipeline.py`'s `build_prompt` assembles it.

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

pub const SPECIALISTS: [&str; 8] = [
    "security",
    "data-integrity",
    "architecture-refined",
    "contract-drift",
    "shape",
    "copy",
    "tests",
    "consumers",
];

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
    v.extend(SPECIALISTS.map(String::from));
    v.extend(SPECIALISTS.map(|s| format!("critic-{s}")));
    v.push("aggregator".into());
    v
}

/// What fills a prompt's placeholders.
#[derive(Debug, Clone)]
pub struct Facts {
    /// `owner/repo#N`.
    pub pr_id: String,
    pub pr_title: String,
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
    let template = if let Some(angle) = step
        .strip_prefix("critic-")
        .filter(|a| SPECIALISTS.contains(a))
    {
        subs.extend([("ANGLE", angle), ("SPECIALIST_NAME", angle)]);
        file("critic.md").unwrap().to_string()
    } else if SPECIALISTS.contains(&step) {
        subs.push(("SPECIALIST_NAME", step));
        let body = file(&format!("specialists/{step}.md")).unwrap();
        format!("{}\n{body}", file("common-header.md").unwrap())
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

/// The keys of `{{KEY}}` placeholders in `text`.
fn placeholders(text: &str) -> impl Iterator<Item = &str> {
    text.split("{{").skip(1).filter_map(|rest| {
        let key = &rest[..rest.find("}}")?];
        (!key.is_empty() && key.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')).then_some(key)
    })
}

/// `text` without a leading `<!-- … -->` maintainer comment. Unlike the
/// fleet, a `-->` inside a backtick code span doesn't end the comment:
/// `voice.md`'s comment quotes the voice marker, and ending there would leak
/// the rest of the maintainer note into the prompt.
fn strip_leading_comment(text: &str) -> &str {
    if !text.trim_start().starts_with("<!--") {
        return text;
    }
    let start = text.find("<!--").unwrap();
    let mut at = start + 4;
    while let Some(i) = text[at..].find("-->") {
        let end = at + i;
        let line = text[..end].rfind('\n').map_or(0, |n| n + 1).max(start);
        if text[line..end].matches('`').count().is_multiple_of(2) {
            return text[end + 3..].trim_start_matches('\n');
        }
        at = end + 3;
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leading_comments_are_stripped() {
        assert_eq!(strip_leading_comment("  <!-- a\nb -->\n\nbody"), "body");
        assert_eq!(strip_leading_comment("body <!-- x -->"), "body <!-- x -->");
        assert_eq!(strip_leading_comment("<!-- open"), "<!-- open");
        assert_eq!(
            strip_leading_comment("<!--\nsee `<!-- M -->` here\n-->\nbody"),
            "body"
        );
    }

    #[test]
    fn placeholders_are_found() {
        let found: Vec<&str> = placeholders("{{A_B}} {{lower}} {{}} {{C}}").collect();
        assert_eq!(found, ["A_B", "C"]);
    }
}
