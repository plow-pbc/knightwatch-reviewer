//! Sibling repos from the repo's `.knightwatch/siblings`: their committed
//! files copied under `.siblings/`, `search-roots.md`, and the sibling
//! prior-art grep for `prior-art.md` (`lib/search-roots.sh`,
//! `lib/prior-art-grep.sh`).

use regex::Regex;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

pub const SIBLINGS: &str = ".siblings";

const MAX_SYMBOLS: usize = 40;
const MAX_HITS: usize = 5;
const MAX_BYTES: usize = 24576;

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

/// Copies each listed sibling found as a git repo at `~/plow-pbc/<repo>`,
/// at its HEAD, into `<worktree>/.siblings/<owner>/<repo>/`, and returns
/// `search-roots.md`.
pub fn copy(worktree: &Path, home: &Path, listed: &str, own: &str) -> Result<String, String> {
    let root = worktree.join(SIBLINGS);
    let _ = fs::remove_dir_all(&root);
    let (mut included, mut lines) = (0, Vec::new());
    let slugs = parse(listed, own);
    for slug in &slugs {
        let repo = slug.rsplit('/').next().unwrap_or(slug);
        let src = home.join("plow-pbc").join(repo);
        let dest = root.join(slug);
        fs::create_dir_all(&dest)
            .map_err(|e| format!("couldn't create {}: {e}", dest.display()))?;
        if archive(&src, &dest) {
            included += 1;
            lines.push(format!("{slug} included {SIBLINGS}/{slug}"));
        } else {
            let _ = fs::remove_dir_all(&dest);
            lines.push(format!("{slug} missing no-checkout"));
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

/// `git archive HEAD` of `src`, unpacked into `dest`.
fn archive(src: &Path, dest: &Path) -> bool {
    let Ok(mut git) = Command::new("git")
        .current_dir(src)
        .args(["archive", "HEAD"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let tar = Command::new("tar")
        .arg("-xf")
        .arg("-")
        .arg("-C")
        .arg(dest)
        .stdin(git.stdout.take().unwrap())
        .stderr(Stdio::null())
        .status();
    git.wait().is_ok_and(|s| s.success()) && tar.is_ok_and(|s| s.success())
}

/// Identifiers defined on the diff's lines that start with `prefix` (`+` or
/// `-`), unique, in order. For `-`, the declarations git names in hunk
/// headers count too.
fn symbols(diff: &str, prefix: char) -> Vec<String> {
    let patterns = [
        r"^.*(?:^|[^A-Za-z0-9_])(?:def|class|function|func|fn|struct|type|interface|enum|const|let|var|val|proc)[[:space:]]+([A-Za-z_][A-Za-z0-9_]{3,}).*$",
        r"^[[:space:]]*([A-Za-z_][A-Za-z0-9_]{3,})[[:space:]]*\(\)[[:space:]]*\{.*$",
        r"^[[:space:]]*([A-Z][A-Z0-9_]{3,})[[:space:]]*=.*$",
        r"^.*(--[a-z][a-z0-9-]{3,}).*$",
    ]
    .map(|p| Regex::new(p).unwrap());
    let stop = [
        "self", "this", "None", "True", "False", "null", "true", "false", "return", "import",
        "from", "main", "test", "init",
    ];
    let mut lines: Vec<&str> = diff
        .lines()
        .filter(|l| l.starts_with(prefix) && !l[1..].starts_with(prefix))
        .map(|l| &l[1..])
        .collect();
    if prefix == '-' {
        let hunk = Regex::new(r"^@@[^@]*@@ (.+)$").unwrap();
        lines.extend(
            diff.lines()
                .filter_map(|l| Some(hunk.captures(l)?.get(1)?.as_str())),
        );
    }
    let mut out: Vec<String> = Vec::new();
    for line in lines {
        let found = patterns
            .iter()
            .find_map(|p| Some(p.captures(line)?[1].to_string()));
        if let Some(s) = found.filter(|s| !stop.contains(&s.as_str()) && !out.contains(s)) {
            out.push(s);
        }
    }
    out
}

/// Up to five `- owner/repo/path:line: text` hits for `symbol` as a whole
/// word under `.siblings/`; the text is left out for a public repo.
fn grep(root: &Path, symbol: &str, public: bool) -> Vec<String> {
    let mut files = Vec::new();
    walk(root, &mut files);
    files.sort();
    let mut hits = Vec::new();
    for file in files {
        let Ok(bytes) = fs::read(&file) else { continue };
        if bytes.contains(&0) {
            continue;
        }
        let rel = file
            .strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .into_owned();
        for (n, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            if hits.len() == MAX_HITS {
                return hits;
            }
            if has_word(line, symbol) {
                let text = line.trim_start();
                let hit = match public || text.is_empty() {
                    true => format!("- {rel}:{}", n + 1),
                    false => format!("- {rel}:{}: {text}", n + 1),
                };
                hits.push(hit.chars().take(200).collect());
            }
        }
    }
    hits
}

fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let (path, name) = (e.path(), e.file_name().to_string_lossy().into_owned());
        if path.is_dir() {
            if name != ".git" && name != "node_modules" {
                walk(&path, out);
            }
        } else if !name.ends_with(".lock") && name != "package-lock.json" {
            out.push(path);
        }
    }
}

/// Whether `word` occurs in `line` with no word character on either side,
/// as `grep -w` matches.
fn has_word(line: &str, word: &str) -> bool {
    let is_word = |c: Option<char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
    line.match_indices(word).any(|(at, _)| {
        !is_word(line[..at].chars().next_back()) && !is_word(line[at + word.len()..].chars().next())
    })
}

/// The sibling prior-art sections of `prior-art.md`: where siblings
/// reference symbols the diff changes or removes, then where they already
/// have symbols it adds. Empty when nothing hit.
pub fn prior_art(diff: &str, worktree: &Path, public: bool) -> String {
    let root = worktree.join(SIBLINGS);
    if !root.is_dir() {
        return String::new();
    }
    let removed = symbols(diff, '-');
    let added: Vec<String> = symbols(diff, '+')
        .into_iter()
        .filter(|s| !removed.contains(s))
        .collect();
    let mut out = String::new();
    let mut count = 0;
    for (title, syms) in [
        ("## Sibling references — changed/removed symbols", &removed),
        ("## Sibling prior art — new symbols", &added),
    ] {
        let mut body = String::new();
        for sym in syms {
            if count == MAX_SYMBOLS {
                break;
            }
            let hits = grep(&root, sym, public);
            if !hits.is_empty() {
                count += 1;
                body.push_str(&format!("### {sym}\n{}\n\n", hits.join("\n")));
            }
        }
        if !body.is_empty() {
            out.push_str(&format!("{title}\n\n{body}"));
        }
    }
    let mut end = out.len().min(MAX_BYTES);
    while !out.is_char_boundary(end) {
        end -= 1;
    }
    out.truncate(end);
    out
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
    fn symbols_are_definitions_constants_and_flags() {
        let diff = "@@ -1,2 +1,2 @@ def outer_fn(x):\n-def old_name(a):\n+def new_name(a):\n+    total = widget_total(items)\n+MAX_ITEMS = 3\n+  run --dry-run now\n+build_all() {\n+let self = 1\n++++ b/file\n";
        assert_eq!(
            symbols(diff, '+'),
            ["new_name", "MAX_ITEMS", "--dry-run", "build_all"]
        );
        assert_eq!(symbols(diff, '-'), ["old_name", "outer_fn"]);
    }

    #[test]
    fn words_match_whole() {
        assert!(has_word("x = widget_total(i)", "widget_total"));
        assert!(!has_word("x = widget_totals(i)", "widget_total"));
        assert!(has_word("use --dry-run", "--dry-run"));
    }
}
