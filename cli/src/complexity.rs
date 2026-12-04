//! The complexity budget, ported from `lib/complexity.py` without its GitHub
//! label and comment marker: the PR body's expected net LOC, or intent's
//! smaller estimate, against the PR's actual net LOC.

use crate::plan::put;
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::LazyLock;

const ANY_FIELD: &str = "Goal|Outside users today|Minimal solution for that user count|Complexity added|Requested by|Size";
const MAX_SCOPE_TEXT: usize = 500;
static COMMENT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)<!--.*?-->").unwrap());
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[~≈]?\s*([+\-−]?)\s*(\d[\d,]*)").unwrap());

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Author,
    Model,
}

/// The budget as computed; later reviews of the PR reuse it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Budget {
    pub expected: i64,
    pub source: Source,
    pub model_expected: i64,
    pub sketch: String,
    pub actual: i64,
    pub over: bool,
    /// The fleet's header line, staged as `complexity.md`.
    pub note: String,
}

/// A `**field:**` (or `**field**:`) lead-in at the start of a line or bullet.
fn lead_in(field: &str) -> Regex {
    Regex::new(&format!(
        r"^[ \t]*(?:[-*][ \t]+)?\*\*(?:{field})(?::\*\*|\*\*:)"
    ))
    .unwrap()
}

fn clean(text: &str) -> Option<String> {
    let t = COMMENT
        .replace_all(text, "")
        .replace("**", "")
        .trim()
        .to_string();
    (!t.is_empty()).then_some(t)
}

/// A field's text: after its lead-in up to the next field, heading or blank
/// line, else under `## field` up to the next H2.
fn section(body: &str, field: &str) -> Option<String> {
    let lines: Vec<&str> = body.split('\n').collect();
    let (me, any) = (lead_in(&regex::escape(field)), lead_in(ANY_FIELD));
    let found = lines
        .iter()
        .enumerate()
        .find_map(|(i, l)| me.find(l).map(|m| (i, m.end())));
    if let Some((i, end)) = found {
        let mut text = lines[i][end..].to_string();
        for l in &lines[i + 1..] {
            if any.is_match(l) || l.starts_with('#') || l.trim_matches([' ', '\t']).is_empty() {
                break;
            }
            text = format!("{text}\n{l}");
        }
        if let Some(t) = clean(&text) {
            return Some(t);
        }
    }
    let h2 = Regex::new(&format!(r"^##[ \t]+{}[ \t]*$", regex::escape(field))).unwrap();
    let i = lines.iter().position(|l| h2.is_match(l))?;
    let next = Regex::new(r"^##[ \t]").unwrap();
    let rest: Vec<&str> = lines[i + 1..]
        .iter()
        .take_while(|l| !next.is_match(l))
        .copied()
        .collect();
    clean(&rest.join("\n"))
}

/// The signed integer after `label` in the Size field.
fn number_after(size: Option<&str>, label: &str) -> Option<i64> {
    let re = Regex::new(&format!(r"(?im)\b{label}[ \t]*(.*)$")).unwrap();
    let rest = re.captures(size?)?.get(1)?.as_str().trim().to_string();
    let n = NUMBER.captures(&rest)?;
    let value: i64 = n[2].replace(',', "").parse().ok()?;
    Some(if matches!(&n[1], "-" | "−") {
        -value
    } else {
        value
    })
}

/// Largest net LOC within budget, `expected + 0.4·|expected| + 50`, floored.
pub fn limit(expected: i64) -> i64 {
    (5 * expected + 2 * expected.abs() + 250).div_euclid(5)
}

/// The budget for `actual` net LOC: the body's expected figure or intent's
/// estimate, whichever is smaller.
pub fn assess(body: &str, actual: i64, model_expected: i64, sketch: &str) -> Budget {
    measure(body, actual, model_expected, sketch, None)
}

/// Reuse the expected size and sketch while measuring this round's actual size.
pub fn reassess(body: &str, actual: i64, frozen: &Budget) -> Budget {
    measure(
        body,
        actual,
        frozen.model_expected,
        &frozen.sketch,
        Some(frozen),
    )
}

fn measure(
    body: &str,
    actual: i64,
    model_expected: i64,
    sketch: &str,
    frozen: Option<&Budget>,
) -> Budget {
    let body = body.replace("\r\n", "\n");
    let size = section(&body, "Size");
    let body_expected = number_after(
        size.as_deref(),
        r"Expected(?:[ \t]+net[ \t]+LOC[ \t]*:?|[ \t]*:)",
    );
    let claimed = number_after(size.as_deref(), r"At convergence:[ \t]*(?:actual)?");
    let (expected, source) = match (frozen, body_expected) {
        (Some(budget), _) => (budget.expected, budget.source),
        (None, Some(e)) if e < model_expected => (e, Source::Author),
        _ => (model_expected, Source::Model),
    };
    let over = actual > limit(expected);
    let mut note = format!(
        "📐 Complexity budget: expected {expected:+} net LOC{} · actual {actual:+} · budget ≤ {:+} — {}",
        if frozen.is_some() {
            " (frozen at the first review)"
        } else {
            ""
        },
        limit(expected),
        if over {
            "**over budget**"
        } else {
            "within budget"
        },
    );
    if frozen.is_some() && source == Source::Author && body_expected != Some(expected) {
        note += &match body_expected {
            None => " · ⚠️ the body's Expected was removed after the first review".to_string(),
            Some(e) => {
                format!(" · ⚠️ the body's Expected was edited to {e:+} after the first review")
            }
        };
    }
    if let Some(c) = claimed.filter(|c| *c != actual) {
        note += &format!(" · ⚠️ the body claims actual {c:+}, the diff measures {actual:+}");
    }
    if over && source == Source::Model {
        let ask = ["Requested by", "Goal", "Summary"]
            .iter()
            .find_map(|f| section(&body, f))
            .map(|a| {
                let first = a
                    .split("\n\n")
                    .next()
                    .unwrap_or_default()
                    .replace('\n', " ");
                first.chars().take(MAX_SCOPE_TEXT).collect::<String>()
            });
        note += &format!(
            " · Quoted ask: {} · Smaller fix ({model_expected:+} net LOC): {}",
            ask.as_deref()
                .unwrap_or("(no request quoted in the PR body)"),
            sketch.trim_end_matches('.')
        );
    }
    Budget {
        expected,
        source,
        model_expected,
        sketch: sketch.to_string(),
        actual,
        over,
        note,
    }
}

pub(crate) fn stage(folder: &Path, scratch: &Path, budget: &Budget) -> Result<(), String> {
    let json = serde_json::to_string_pretty(budget).map_err(|e| e.to_string())?;
    put(&folder.join("complexity.json"), &json)?;
    put(
        &scratch.join("complexity.md"),
        &format!("{}\n", budget.note),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const BODY: &str = "## Summary\nship it\n\n**Requested by:** Pat, for retries\n\n**Size:**\n- Expected net LOC: +100\n- At convergence: actual +90\n";

    #[test]
    fn the_budget_rounds_down() {
        assert_eq!(limit(100), 190);
        assert_eq!(limit(0), 50);
        assert_eq!(limit(-53), 18);
        assert_eq!(limit(-300), -130);
    }

    #[test]
    fn the_smaller_of_the_body_and_the_model_sets_it() {
        let b = assess(BODY, 90, 300, "less.");
        assert_eq!((b.expected, b.source, b.over), (100, Source::Author, false));
        assert_eq!(
            b.note,
            "📐 Complexity budget: expected +100 net LOC · actual +90 · budget ≤ +190 — within budget"
        );
        let b = assess(BODY, 200, 20, "do less.");
        assert_eq!((b.expected, b.source, b.over), (20, Source::Model, true));
        assert!(b.note.contains("**over budget**"), "{}", b.note);
        assert!(
            b.note
                .contains("the body claims actual +90, the diff measures +200")
        );
        assert!(
            b.note
                .ends_with("Quoted ask: Pat, for retries · Smaller fix (+20 net LOC): do less"),
            "{}",
            b.note
        );
        // No figure in the body: the model's.
        assert_eq!(assess("no fields", 10, 40, "s").source, Source::Model);
    }
}
