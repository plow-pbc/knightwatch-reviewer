//! Sibling repos from the repo's `.knightwatch/siblings`: their committed
//! files copied under `.siblings/`, `search-roots.md`
//! (`lib/search-roots.sh`), and the fleet's own sibling prior-art grep for
//! `prior-art.md`.

use crate::git;
use std::fs;
use std::io::Write;
use std::path::{Component, Path};
use std::process::{Command, Stdio};

pub const SIBLINGS: &str = ".siblings";

/// The fleet's sibling prior-art grep, run as is with bash.
const PRIOR_ART_SH: &str = include_str!("../../lib/prior-art-grep.sh");

/// Slugs listed in a siblings file: one per line, `#` comments and
/// whitespace dropped, the PR's own repo and repeats skipped.
fn parse(text: &str, own: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for line in text.lines() {
        let slug: String = line
            .split('#')
            .next()
            .unwrap_or("")
            .split_whitespace()
            .collect();
        if !slug.is_empty() && slug != own && !out.contains(&slug) {
            out.push(slug);
        }
    }
    out
}

/// `owner/repo` and nothing else, so a sibling's copy stays under
/// `.siblings/`.
fn is_slug(slug: &str) -> bool {
    let parts: Vec<&str> = slug.split('/').collect();
    parts.len() == 2
        && parts
            .iter()
            .all(|p| !p.is_empty() && *p != "." && *p != "..")
}

/// Copies each listed sibling that is a git repo at `~/plow-pbc/<repo>`
/// into `<worktree>/.siblings/<owner>/<repo>/`, and returns
/// `search-roots.md`.
pub fn copy(worktree: &Path, home: &Path, listed: &str, own: &str) -> Result<String, String> {
    let root = worktree.join(SIBLINGS);
    let _ = fs::remove_dir_all(&root);
    let (mut included, mut lines) = (0, Vec::new());
    let slugs = parse(listed, own);
    for slug in &slugs {
        if !is_slug(slug) {
            lines.push(format!("{slug} missing no-source-path"));
            continue;
        }
        let src = home.join("plow-pbc").join(slug.split_once('/').unwrap().1);
        match git::run(&src, &["rev-parse", "HEAD"]) {
            Ok(head) => {
                copy_blobs(&src, head.trim(), &root.join(slug))?;
                included += 1;
                lines.push(format!("{slug} included {SIBLINGS}/{slug}"));
            }
            Err(_) => lines.push(format!("{slug} missing no-checkout")),
        }
    }
    let missing = slugs.len() - included;
    let header = match (included, missing) {
        (0, 0) => "# coverage: same-repo-only — no siblings in scope".to_string(),
        (_, 0) => "# coverage: full".to_string(),
        (0, _) => format!("# coverage: same-repo-only — included=0 missing={missing}"),
        _ => format!("# coverage: partial — included={included} missing={missing}"),
    };
    lines.insert(0, header);
    Ok(lines.join("\n"))
}

/// The regular files committed in `src` at `sha`, written under `dest`;
/// symlinks and submodules are skipped, as `lib/sibling-symlinks.sh` does.
fn copy_blobs(src: &Path, sha: &str, dest: &Path) -> Result<(), String> {
    let tree = git::run(src, &["ls-tree", "-r", "-z", sha])?;
    for (oid, path) in regular_files(&tree)? {
        let out = dest.join(path);
        let bytes = git::bytes(src, &["cat-file", "blob", oid])?;
        fs::create_dir_all(out.parent().unwrap())
            .and_then(|_| fs::write(&out, bytes))
            .map_err(|e| format!("couldn't write {}: {e}", out.display()))?;
    }
    Ok(())
}

/// `(oid, path)` of each regular file in `ls-tree -r -z` output. A path
/// that is absolute or has a `..` component is an error: git's plumbing can
/// build such a tree, and joining it would write outside the copy.
fn regular_files(tree: &str) -> Result<Vec<(&str, &str)>, String> {
    let mut out = Vec::new();
    for entry in tree.split('\0').filter(|e| !e.is_empty()) {
        let Some((meta, path)) = entry.split_once('\t') else {
            continue;
        };
        let fields: Vec<&str> = meta.split(' ').collect();
        let ["100644" | "100755", "blob", oid] = fields[..] else {
            continue;
        };
        if !Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            return Err(format!("unsafe tree path {path:?}"));
        }
        out.push((oid, path));
    }
    Ok(out)
}

/// The sibling prior-art sections of `prior-art.md`, from the fleet's
/// `sibling_prior_art`: where siblings use symbols the diff changes,
/// removes or adds. Empty when no sibling was copied or nothing hit.
pub fn prior_art(diff: &str, worktree: &Path, own: &str, public: bool) -> String {
    if !worktree.join(SIBLINGS).is_dir() {
        return String::new();
    }
    let script = format!("{PRIOR_ART_SH}\nsibling_prior_art \"$(cat)\" \"$1\" \"$2\"");
    let child = Command::new("bash")
        .args(["-c", &script, "prior-art"])
        .arg(worktree)
        .arg(own)
        .env("REPO_VISIBILITY", if public { "public" } else { "" })
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let Ok(mut child) = child else {
        return String::new();
    };
    let _ = child.stdin.take().unwrap().write_all(diff.as_bytes());
    let out = child
        .wait_with_output()
        .map(|o| o.stdout)
        .unwrap_or_default();
    String::from_utf8_lossy(&out)
        .trim_end_matches('\n')
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_siblings_file_parses() {
        let text = "# header\nacme/gadgets  # owns chat\n\n  acme/latch\nacme/self\nacme/gadgets\n";
        assert_eq!(parse(text, "acme/self"), ["acme/gadgets", "acme/latch"]);
    }

    #[test]
    fn only_regular_files_at_safe_paths_are_copied() {
        let tree =
            "100644 blob a1\tsrc/lib.py\x00120000 blob b2\tlink.py\x00160000 commit c3\tvendor\x00";
        assert_eq!(regular_files(tree).unwrap(), [("a1", "src/lib.py")]);
        for bad in [
            "../../../escape.txt",
            "/tmp/escape.txt",
            "a/../../escape.txt",
        ] {
            let tree = format!("100644 blob a1\tok.py\0100644 blob d4\t{bad}\0");
            assert!(regular_files(&tree).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_owner_slash_repo_is_a_slug() {
        assert!(is_slug("acme/gadgets"));
        for bad in ["/tmp/x", "../x", "acme/..", "acme", "acme/a/b", "acme/"] {
            assert!(!is_slug(bad), "{bad}");
        }
    }
}
