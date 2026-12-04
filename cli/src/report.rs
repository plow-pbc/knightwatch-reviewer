//! Render a finished review as a standalone HTML page, and as the PR
//! comment that carries it.

use crate::guidance::Outcome;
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

pub(crate) fn render(
    pr: &Pr,
    verdict: &str,
    reasons: &[Reason],
    pending: &[String],
    guidance: Option<(&str, Option<Outcome>)>,
    review: Option<&str>,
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
    let url = escaped(&pr.url.url());
    writeln!(
        html,
        r#"<p><a href="{url}">{url}</a><br><code>{}</code></p></header>"#,
        escaped(&pr.head_sha),
    )
    .unwrap();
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
    html.push_str("</main></body></html>\n");
    html
}

/// The PR comment: `render`'s inputs as Markdown, led by the CLI's marker.
pub(crate) fn markdown(
    pr: &Pr,
    verdict: &str,
    reasons: &[Reason],
    guidance: Option<(&str, Option<Outcome>)>,
    review: Option<&str>,
) -> String {
    let mut md = format!(
        "{}\n## knightwatch: {verdict}\n\nReviewed commit {}.\n",
        crate::github::CLI_MARKER,
        pr.head_sha
    );
    for reason in reasons {
        md += &format!("\n- {}", reason.message);
    }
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
    md + "\n\n---\n<sub>A local review by the knightwatch CLI, run with this account's gh login.</sub>\n"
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
