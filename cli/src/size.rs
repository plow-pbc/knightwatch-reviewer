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
    /// From `--numstat -z` output, whose paths are unquoted and whose renames
    /// give both paths as records of their own; binary files count as
    /// changed, with no lines.
    pub fn from_numstat(numstat: &str) -> Size {
        let mut size = Size::default();
        let mut records = numstat.split('\0');
        while let Some(record) = records.next() {
            let mut fields = record.splitn(3, '\t');
            let (Some(a), Some(r), Some(mut path)) = (fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if path.is_empty() {
                records.next();
                path = records.next().unwrap_or_default();
            }
            size.files += 1;
            let lines = match kind(path) {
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

    /// Every kind's lines together.
    pub fn total(&self) -> Lines {
        [self.code, self.tests, self.docs, self.other]
            .iter()
            .fold(Lines::default(), |t, l| Lines {
                added: t.added + l.added,
                removed: t.removed + l.removed,
            })
    }

    /// Additions minus deletions.
    pub fn net(&self) -> i64 {
        let t = self.total();
        t.added as i64 - t.removed as i64
    }

    /// Additions plus deletions.
    pub fn changed_lines(&self) -> u64 {
        let t = self.total();
        t.added + t.removed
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
    let numstat = git::run(dir, &["diff", "--no-ext-diff", "--numstat", "-z", range])?;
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
        // As `--numstat -z` prints them: a renamed file's two paths follow
        // its counts, and no path is quoted.
        let numstat = "40\t2\tcli/src/size.rs\0\
            25\t0\tcli/tests/size.rs\0\
            3\t1\tlib/test_pipeline.py\0\
            4\t1\tdocs/résumé.md\0\
            1\t1\tcli/Cargo.toml\0\
            90\t10\tCargo.lock\0\
            -\t-\tdocs/logo.png\0\
            2\t2\t\0cli/src/old.rs\0cli/src/new.rs\0\
            1\t0\t\0notes.txt\0cli/tests/notes.rs\0";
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
