//! Merge the approved head and verify GitHub's resulting PR state.

use crate::pr::{self, PrUrl};
use crate::storage;
use serde_json::{Value, json};

const HEAD_PIN: &str = "--match-head-commit";

pub fn run(url: &PrUrl, options: &[&str]) -> Result<Value, String> {
    let mut result = storage::check(url)?;
    result["merged"] = json!(false);
    if result["verdict"] != "APPROVED" {
        return Ok(result);
    }

    // gh takes the last value when a string flag is repeated.
    if options.iter().any(|option| {
        *option == HEAD_PIN || option.split_once('=').is_some_and(|(k, _)| k == HEAD_PIN)
    }) {
        return Err(format!(
            "{HEAD_PIN} is set by knightwatch to the approved commit"
        ));
    }
    if options
        .iter()
        .any(|option| *option == "--auto" || option.starts_with("--auto="))
    {
        return Err("--auto can merge a later, unreviewed commit".into());
    }
    let dir = tempfile::tempdir().map_err(|e| format!("couldn't create merge directory: {e}"))?;
    let head = result["head_sha"].as_str().unwrap();
    let pr_url = url.url();
    let mut args = vec!["pr", "merge", &pr_url, HEAD_PIN, head];
    args.extend_from_slice(options);
    let out = pr::gh_output(&args, Some(dir.path()))?;

    let state = pr::merge_state(url)?;
    if state != "MERGED" {
        let message = pr::gh_message(&out);
        let error = format!("GitHub reports PR state {state} after gh pr merge");
        return Err(if message.is_empty() {
            error
        } else {
            format!("{error}: {message}")
        });
    }
    result["merged"] = json!(true);
    Ok(result)
}
