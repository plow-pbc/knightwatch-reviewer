//! What the PR changed, by kind of file, from `git diff --numstat`. Saved as
//! `size.json` in the review folder, since the worktree is gone by the
//! verdict.

use crate::{git, plan::put};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lines {
    pub added: u64,
    pub removed: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub files: u64,
    pub code: Lines,
    pub tests: Lines,
    pub docs: Lines,
    /// Lockfiles, config, data and generated or binary files.
    pub other: Lines,
}

impl Size {
    /// From `--numstat` output; binary files count as changed, with no lines.
    pub fn from_numstat(numstat: &str) -> Size {
        let mut size = Size::default();
        for line in numstat.lines() {
            let mut fields = line.splitn(3, '\t');
            let (Some(a), Some(r), Some(path)) = (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            size.files += 1;
            let lines = match kind(&destination(path)) {
                Kind::Tests => &mut size.tests,
                Kind::Docs => &mut size.docs,
                Kind::Other => &mut size.other,
                Kind::Code => &mut size.code,
            };
            lines.added += a.parse().unwrap_or(0);
            lines.removed += r.parse().unwrap_or(0);
        }
        size
    }

    /// Additions minus deletions.
    pub fn net(&self) -> i64 {
        [self.code, self.tests, self.docs, self.other]
            .iter()
            .map(|l| l.added as i64 - l.removed as i64)
            .sum()
    }

    /// `3 files · code +40 −2 · tests +25 −0 · docs +4 −1 · other +0 −0`.
    pub fn line(&self) -> String {
        let part = |name: &str, l: Lines| format!("{name} +{} −{}", l.added, l.removed);
        format!(
            "{} file{} · {} · {} · {} · {}",
            self.files,
            if self.files == 1 { "" } else { "s" },
            part("code", self.code),
            part("tests", self.tests),
            part("docs", self.docs),
            part("other", self.other),
        )
    }
}

/// The PR's size over `range` in `dir`.
pub fn measure(dir: &Path, range: &str) -> Result<Size, String> {
    let numstat = git::run(dir, &["diff", "--no-ext-diff", "--numstat", range])?;
    Ok(Size::from_numstat(&numstat))
}

pub fn save(folder: &Path, size: &Size) -> Result<(), String> {
    put(
        &folder.join("size.json"),
        &serde_json::to_string(size).map_err(|e| e.to_string())?,
    )
}

/// A review's size, if it saved one.
pub fn read(folder: &Path) -> Option<Size> {
    serde_json::from_str(&std::fs::read_to_string(folder.join("size.json")).ok()?).ok()
}

enum Kind {
    Code,
    Tests,
    Docs,
    Other,
}

/// A renamed file's new path: `a/{b => c}/d` is `a/c/d`, `b => c` is `c`.
fn destination(path: &str) -> String {
    match (path.find('{'), path.find(" => "), path.find('}')) {
        (Some(open), Some(arrow), Some(close)) if open < arrow && arrow < close => format!(
            "{}{}{}",
            &path[..open],
            &path[arrow + 4..close],
            &path[close + 1..]
        )
        .replace("//", "/"),
        (_, Some(arrow), _) => path[arrow + 4..].to_string(),
        _ => path.to_string(),
    }
}

fn kind(path: &str) -> Kind {
    let name = path.rsplit('/').next().unwrap_or(path);
    let ext = name.rsplit_once('.').map_or("", |(_, e)| e);
    let dirs: Vec<&str> = path.split('/').collect();
    let dirs = &dirs[..dirs.len() - 1];
    if dirs
        .iter()
        .any(|d| matches!(*d, "test" | "tests" | "__tests__" | "spec"))
        || name.starts_with("test_")
        || ["_test.", ".test.", "_spec.", ".spec."]
            .iter()
            .any(|t| name.contains(t))
    {
        Kind::Tests
    } else if matches!(ext, "md" | "txt") {
        Kind::Docs
    } else if matches!(
        ext,
        "lock"
            | "json"
            | "yaml"
            | "yml"
            | "toml"
            | "ini"
            | "cfg"
            | "sum"
            | "csv"
            | "svg"
            | "png"
            | "jpg"
            | "gif"
            | "ico"
    ) || name.contains(".min.")
        || name == "package-lock.json"
        || dirs.iter().any(|d| d.contains("generated"))
    {
        Kind::Other
    } else {
        Kind::Code
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn files_are_split_by_kind() {
        let numstat = "40\t2\tcli/src/size.rs\n\
            25\t0\tcli/tests/size.rs\n\
            3\t1\tlib/test_pipeline.py\n\
            4\t1\tcli/README.md\n\
            1\t1\tcli/Cargo.toml\n\
            90\t10\tCargo.lock\n\
            -\t-\tdocs/logo.png\n\
            2\t2\tcli/src/{old.rs => new.rs}\n\
            1\t0\tnotes.txt => cli/tests/notes.rs\n";
        let size = Size::from_numstat(numstat);
        let lines = |added, removed| Lines { added, removed };
        assert_eq!(
            size,
            Size {
                files: 9,
                code: lines(42, 4),
                tests: lines(29, 1),
                docs: lines(4, 1),
                other: lines(91, 11),
            }
        );
        assert_eq!(size.net(), 38 + 28 + 3 + 80);
        assert_eq!(
            size.line(),
            "9 files · code +42 −4 · tests +29 −1 · docs +4 −1 · other +91 −11"
        );
    }
}
