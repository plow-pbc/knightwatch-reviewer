//! `status`: whether each PR is ready to merge, from one GitHub GraphQL call.
//! Read-only; hosted knightwatch's commit status is the approval that counts.

use crate::pr::{self, Name, PrUrl};
use crate::storage::History;
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::Path;

/// The commit status hosted knightwatch sets on the head it reviewed, and
/// the account it sets it as.
const HOSTED: &str = "knightwatch";
const HOSTED_ACCOUNT: &str = "srosro";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pr {
    title: String,
    state: String,
    is_draft: bool,
    mergeable: String,
    head_ref_oid: String,
    base_ref_name: String,
    labels: Page<Name>,
    retargets: Value,
    commits: Value,
}

/// A connection's first page; more than it holds means it was cut short.
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Page<T> {
    total_count: usize,
    nodes: Vec<T>,
}

impl<T> Page<T> {
    fn cut(&self) -> bool {
        self.total_count > self.nodes.len()
    }
}

/// A check run (`status`, `conclusion`), or a commit status (`state`).
#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct Check {
    name: String,
    status: Option<String>,
    conclusion: Option<String>,
    state: Option<String>,
    /// Its login, which the query names `name`.
    creator: Option<Name>,
    created_at: Option<String>,
}

const FIELDS: &str = "title state isDraft mergeable headRefOid baseRefName \
    retargets:timelineItems(last:1,itemTypes:[BASE_REF_CHANGED_EVENT]){nodes{...on BaseRefChangedEvent{createdAt}}} \
    labels(first:100){totalCount nodes{name}} \
    commits(last:1){nodes{commit{statusCheckRollup{contexts(first:100){totalCount \
    nodes{...on CheckRun{name status conclusion} ...on StatusContext{name:context state createdAt creator{name:login}}}}}}}}";

/// `{"prs": [...]}`, one row per URL in order; an error only when GitHub
/// answered for none of them.
pub fn run(raw: &[&str], home: &Path) -> Result<Value, String> {
    let urls = raw
        .iter()
        .map(|u| PrUrl::parse(u))
        .collect::<Result<Vec<_>, _>>()?;
    // Names are GitHub names, so they need no escaping in the query.
    let query: String = urls
        .iter()
        .enumerate()
        .map(|(i, u)| {
            format!(
                "p{i}:repository(owner:\"{}\",name:\"{}\"){{pullRequest(number:{}){{{FIELDS}}}}} ",
                u.owner, u.repo, u.number
            )
        })
        .collect();
    let query = format!("query={{{query}}}");
    let args = ["api", "graphql", "--hostname", "github.com", "-f", &query];
    let out = pr::gh_raw(&args, None)?;
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let data = &answer["data"];
    if !(0..urls.len()).any(|i| data.get(format!("p{i}")).is_some()) {
        return Err(if out.status.success() {
            "gh's answer wasn't what knightwatch expected".into()
        } else {
            pr::gh_failure(&args, &out)
        });
    }
    let rows = urls.iter().enumerate().map(|(i, url)| {
        let alias = format!("p{i}");
        let errors: Vec<&Value> = answer["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|e| e["path"][0] == alias.as_str())
            .collect();
        match row(&data[&alias]["pullRequest"], &errors, url, home) {
            Ok(mut row) => {
                row["url"] = json!(raw[i]);
                row["error"] = Value::Null;
                row
            }
            Err((code, message)) => json!({
                "url": raw[i], "title": null, "state": null, "head": null, "base": null,
                "labels": [], "ci": null, "hosted": null, "cli": null,
                "ready_to_merge": false, "not_ready": [],
                "error": {"code": code, "message": message},
            }),
        }
    });
    Ok(json!({"prs": rows.collect::<Vec<_>>()}))
}

/// A row without its url and error, or the error that replaces it.
fn row(
    found: &Value,
    errors: &[&Value],
    url: &PrUrl,
    home: &Path,
) -> Result<Value, (&'static str, String)> {
    let unreadable = |m: String| ("github_unreadable", m);
    if found.is_null() && errors.iter().all(|e| e["type"] == "NOT_FOUND") {
        let message = "GitHub has no such PR, or your gh login can't see it";
        return Err(("not_found", message.into()));
    }
    if !errors.is_empty() {
        let messages: Vec<&str> = errors
            .iter()
            .filter_map(|e| e["message"].as_str())
            .collect();
        return Err(unreadable(messages.join("; ")));
    }
    let unexpected = |e: serde_json::Error| unreadable(format!("unexpected answer: {e}"));
    let pr = Pr::deserialize(found).map_err(unexpected)?;
    let rollup = &pr.commits["nodes"][0]["commit"]["statusCheckRollup"]["contexts"];
    let checks = Option::<Page<Check>>::deserialize(rollup)
        .map_err(unexpected)?
        .unwrap_or_default();
    if pr.labels.cut() || checks.cut() {
        return Err(unreadable("more than 100 labels or checks".into()));
    }
    let (mut hosted, mut failing, mut pending, mut ran) = (None, vec![], vec![], 0);
    for c in &checks.nodes {
        let outcome = match (
            c.state.as_deref(),
            c.status.as_deref(),
            c.conclusion.as_deref(),
        ) {
            (Some("EXPECTED"), ..) => "PENDING",
            (Some(state), ..) => state,
            (_, Some(s), _) if s != "COMPLETED" => "PENDING",
            (_, _, Some("NEUTRAL" | "SKIPPED")) => "SUCCESS",
            (_, _, Some(o)) => o,
            (_, _, None) => "PENDING",
        };
        if c.state.is_some() && c.name == HOSTED {
            // Anyone who can push can set a status of this name, and hosted
            // doesn't review a head again after a retarget, so a status set
            // before the base last changed may be for another base.
            let ours = c.creator.as_ref().is_some_and(|c| c.name == HOSTED_ACCOUNT);
            let retargeted = pr.retargets["nodes"][0]["createdAt"].as_str();
            if ours && retargeted.is_none_or(|at| c.created_at.as_deref() > Some(at)) {
                hosted = Some(match outcome {
                    "SUCCESS" => "APPROVED",
                    "PENDING" => "PENDING",
                    _ => "NOT APPROVED",
                });
            }
            continue;
        }
        ran += 1;
        if outcome == "PENDING" {
            pending.push(&c.name);
        } else if outcome != "SUCCESS" {
            failing.push(&c.name);
        }
    }
    let ci = if !failing.is_empty() {
        "failing"
    } else if !pending.is_empty() {
        "pending"
    } else if ran > 0 {
        "passing"
    } else {
        "none"
    };
    let labels: Vec<&str> = pr.labels.nodes.iter().map(|l| l.name.as_str()).collect();
    // A CLI verdict never makes a row ready, so an unreadable one is only
    // reported, not allowed to hide GitHub's answer.
    let cli = match History::load(home, url) {
        Ok(history) => history.current_verdict(&pr.head_ref_oid, &pr.base_ref_name),
        Err(e) => {
            eprintln!("knightwatch: {}: {}", url.url(), e.replace('\n', " "));
            None
        }
    };
    let reasons = [
        ("draft", pr.is_draft),
        ("closed", pr.state == "CLOSED"),
        ("merged", pr.state == "MERGED"),
        ("ci_failing", !failing.is_empty()),
        ("ci_pending", !pending.is_empty()),
        ("hosted_not_approved", hosted != Some("APPROVED")),
        ("needs_owner_ok", labels.contains(&"needs-owner-ok")),
        ("conflict", pr.mergeable == "CONFLICTING"),
        // Merged and closed PRs are UNKNOWN too, which says nothing.
        (
            "mergeable_unknown",
            pr.state == "OPEN" && pr.mergeable == "UNKNOWN",
        ),
    ];
    let not_ready: Vec<&str> = reasons.iter().filter(|r| r.1).map(|r| r.0).collect();
    let state = match pr.state.as_str() {
        "OPEN" if pr.is_draft => "draft".into(),
        s => s.to_lowercase(),
    };
    Ok(json!({
        "title": pr.title, "state": state, "head": pr.head_ref_oid, "base": pr.base_ref_name,
        "labels": labels, "ci": {"state": ci, "failing": failing, "pending": pending},
        "hosted": hosted, "cli": cli, "ready_to_merge": not_ready.is_empty(), "not_ready": not_ready,
    }))
}
