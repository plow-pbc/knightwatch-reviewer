//! Render a finished review as a standalone HTML page, and as the PR
//! comment that carries it.

use crate::guidance::Outcome;
use crate::models::StepModel;
use crate::pr::Pr;
use crate::review::Reason;
use std::fmt::Write;

const PAGE_START: &str = r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Knightwatch review</title>
<style>
  :root { color-scheme: light dark; font: 1rem/1.55 system-ui, sans-serif; }
  body { max-width: 54rem; margin: auto; padding: clamp(1rem, 4vw, 3rem); }
  header { padding-bottom: 1rem; border-bottom: 1px solid GrayText; }
  h1 { font-size: clamp(2rem, 6vw, 3.5rem); line-height: 1.15; margin: 0; padding: .85em .65em; border-radius: .5rem; }
  .approved { background: #d9f4e6; color: #10482f; }
  .rejected { background: #fbe2e0; color: #741f23; }
  h2 { font-size: 1.35rem; }
  pre { overflow: auto; white-space: pre-wrap; padding: 1rem; background: color-mix(in srgb, CanvasText 8%, Canvas); border-radius: .35rem; }
  a, pre, code { overflow-wrap: anywhere; }
  th, td { border: 1px solid GrayText; padding: .3rem .6rem; }
  table { border-collapse: collapse; }
</style>
</head>
<body><main>
"#;

#[allow(clippy::too_many_arguments)]
pub(crate) fn render(
    link: Option<&str>,
    head_sha: &str,
    verdict: &str,
    reasons: &[Reason],
    pending: &[String],
    about: &[String],
    guidance: Option<(&str, Option<Outcome>)>,
    review: Option<&str>,
    models: &[(String, Option<StepModel>)],
) -> String {
    let mut html = String::from(PAGE_START);
    let class = if reasons.is_empty() {
        "approved"
    } else {
        "rejected"
    };
    writeln!(html, r#"<header><h1 class="{class}">{verdict}</h1>"#).unwrap();
    list(
        &mut html,
        "Reasons",
        reasons.iter().map(|r| r.message.as_str()),
    );
    list(
        &mut html,
        "Pending items",
        pending.iter().map(String::as_str),
    );
    let head = escaped(head_sha);
    match link.map(escaped) {
        Some(url) => writeln!(
            html,
            r#"<p><a href="{url}">{url}</a><br><code>{head}</code></p>"#
        ),
        None => writeln!(html, "<p><code>{head}</code></p>"),
    }
    .unwrap();
    for line in about {
        writeln!(html, "<p>{}</p>", escaped(&line.replace("**", ""))).unwrap();
    }
    html.push_str("</header>\n");
    if let Some((text, outcome)) = guidance {
        let status = outcome.map_or("Incomplete", Outcome::label);
        writeln!(
            html,
            r#"<section><h2>Guidance: {status}</h2><pre><code>{}</code></pre></section>"#,
            escaped(text),
        )
        .unwrap();
    }
    if let Some(review) = review {
        let mut options = comrak::Options::default();
        options.render.escape = true;
        options.extension.table = true;
        options.extension.strikethrough = true;
        html.push_str("<section><h2>Final review</h2>\n");
        html.push_str(&comrak::markdown_to_html(review, &options));
        html.push_str("</section>\n");
    }
    // A step that never ran shows a dash; one whose model wasn't found, unknown.
    html.push_str(
        "<section><h2>Steps</h2><table>\n<tr><th>Step</th><th>Model</th><th>Effort</th></tr>\n",
    );
    for (step, record) in models {
        let cell = |value: Option<&Option<String>>| match value {
            None => "—".to_string(),
            Some(v) => escaped(v.as_deref().unwrap_or("unknown")),
        };
        writeln!(
            html,
            "<tr><td>{}</td><td>{}</td><td>{}</td></tr>",
            escaped(step),
            cell(record.as_ref().map(|r| &r.model)),
            cell(record.as_ref().map(|r| &r.effort)),
        )
        .unwrap();
    }
    html.push_str("</table></section>\n");
    html.push_str("</main></body></html>\n");
    html
}

/// GitHub's limit on a comment's length, in characters.
const COMMENT_LIMIT: usize = 65536;

/// The PR comment: `render`'s inputs as Markdown, led by the CLI's marker,
/// then each other step's accepted output, collapsed. Steps that don't fit
/// GitHub's limit are left out, from the last, for a note; if even none
/// fit, only the verdict, its reasons and the note are left.
pub(crate) fn markdown(
    pr: &Pr,
    verdict: &str,
    reasons: &[Reason],
    about: &[String],
    guidance: Option<(&str, Option<Outcome>)>,
    review: Option<&str>,
    steps: &[(String, String)],
) -> String {
    let mut head = format!(
        "{}\n## knightwatch: {verdict}\n\nReviewed commit {}.\n",
        crate::github::CLI_MARKER,
        pr.head_sha
    );
    for line in about {
        head += &format!("\n{line}\n");
    }
    for reason in reasons {
        head += &format!("\n- {}", reason.message);
    }
    let mut md = head.clone();
    if let Some((text, outcome)) = guidance {
        let status = outcome.map_or("Incomplete", Outcome::label);
        md += &format!("\n\n**Guidance: {status}**\n");
        for line in text.lines() {
            md += &format!("\n> {line}");
        }
    }
    if let Some(review) = review {
        md += &format!("\n\n---\n\n{}", review.trim());
    }
    let sections: Vec<String> = steps
        .iter()
        .map(|(step, text)| {
            format!(
                "\n\n<details><summary>{step}</summary>\n\n{}\n\n</details>",
                text.trim()
            )
        })
        .collect();
    let note = "\n\nThe rest didn't fit here; each step's output is in the review's accepted/ folder on the machine that ran it.";
    let footer = "\n\n---\n<sub>A local review by the knightwatch CLI, run with this account's gh login.</sub>\n";
    for kept in (0..=sections.len()).rev() {
        let cut = if kept < sections.len() { note } else { "" };
        let body = md.clone() + &sections[..kept].concat() + cut + footer;
        if body.chars().count() <= COMMENT_LIMIT {
            return body;
        }
    }
    head + note + footer
}

fn list<'a>(html: &mut String, title: &str, items: impl Iterator<Item = &'a str>) {
    let mut items = items.peekable();
    if items.peek().is_none() {
        return;
    }
    writeln!(html, "<h2>{title}</h2><ul>").unwrap();
    for item in items {
        writeln!(html, "<li>{}</li>", escaped(item)).unwrap();
    }
    html.push_str("</ul>\n");
}

fn escaped(text: &str) -> String {
    let mut html = String::new();
    comrak::html::escape(&mut html, text).unwrap();
    html
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pr::PrUrl;

    #[test]
    fn the_comment_drops_steps_from_the_end_to_fit_github() {
        let pr = Pr {
            url: PrUrl::parse("https://github.com/acme/widgets/pull/7").unwrap(),
            title: String::new(),
            body: String::new(),
            author: String::new(),
            head_sha: "abc".into(),
            base_branch: String::new(),
            visibility: String::new(),
            linked_issues: vec![],
        };
        let comment = |size: usize, review: &str| {
            let steps: Vec<(String, String)> = ["shape", "tests", "copy"]
                .iter()
                .map(|s| (s.to_string(), "x".repeat(size)))
                .collect();
            markdown(&pr, "APPROVED", &[], &[], None, Some(review), &steps)
        };
        let note = "\n\nThe rest didn't fit here; each step's output is in the review's accepted/ folder on the machine that ran it.\n\n---\n<sub>";
        let small = comment(10, "Ready.");
        assert_eq!(small.matches("<details><summary>").count(), 3);
        assert!(!small.contains("didn't fit"));
        let big = comment(25_000, "Ready.");
        assert!(big.chars().count() <= COMMENT_LIMIT);
        assert!(
            big.contains("<summary>tests</summary>") && !big.contains("<summary>copy</summary>")
        );
        assert!(big.contains(note));
        // A final review too long on its own leaves the verdict and the note.
        let huge = comment(10, &"y".repeat(COMMENT_LIMIT));
        assert!(huge.chars().count() <= COMMENT_LIMIT);
        assert!(
            huge.contains("## knightwatch: APPROVED\n\nReviewed commit abc.\n")
                && huge.contains(note)
        );
        assert!(!huge.contains("yyy") && !huge.contains("<details>"));
    }
}
