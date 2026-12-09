//! What a review is of: a GitHub PR, or a branch with no PR.

use crate::branch::Branch;
use crate::pr::PrUrl;
use crate::prompts::Facts;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub owner: String,
    pub repo: String,
    /// The PR's title, or the branch's name.
    pub title: String,
    /// The PR's description, or a branch review's `--description`.
    pub body: String,
    pub author: String,
    pub head_sha: String,
    /// `public`, `private` or `internal`.
    pub visibility: String,
    pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Pr {
        url: PrUrl,
        /// Where git fetches the PR from.
        remote: String,
        base_branch: String,
        /// Issues the PR closes, as `owner/repo#N`.
        linked_issues: Vec<String>,
    },
    /// Advice only: never posted, and never read by `check` or `merge`.
    Branch(Branch),
}

impl Target {
    pub fn branch(&self) -> Option<&Branch> {
        match &self.kind {
            Kind::Branch(b) => Some(b),
            Kind::Pr { .. } => None,
        }
    }

    /// `pr-<N>` or `branch-<name>`, with `/` in the name encoded so the
    /// folder stays one level.
    pub fn folder(&self) -> String {
        match &self.kind {
            Kind::Pr { url, .. } => format!("pr-{}", url.number),
            Kind::Branch(_) => format!(
                "branch-{}",
                self.title.replace('%', "%25").replace('/', "%2F")
            ),
        }
    }

    /// Where its reviews are saved.
    pub fn dir(&self, home: &Path) -> PathBuf {
        home.join(".knightwatch/repos")
            .join(&self.owner)
            .join(&self.repo)
            .join(self.folder())
    }

    /// The base as the review task names it, e.g. `origin/main`.
    pub fn base_label(&self) -> String {
        match &self.kind {
            Kind::Pr { base_branch, .. } => format!("origin/{base_branch}"),
            Kind::Branch(b) => b.base.clone(),
        }
    }

    /// The prompts' facts. A branch review is named `owner/repo@branch`,
    /// never parseable as a PR, and its URL is the repository's.
    pub fn facts(&self) -> Facts {
        let (pr_id, pr_url) = match &self.kind {
            Kind::Pr { url, .. } => (url.id(), url.url()),
            Kind::Branch(_) => (
                format!("{}/{}@{}", self.owner, self.repo, self.title),
                format!("https://github.com/{}/{}", self.owner, self.repo),
            ),
        };
        Facts {
            pr_id,
            pr_title: self.title.clone(),
            pr_url,
            pr_author: self.author.clone(),
            repo_visibility: self.visibility.clone(),
        }
    }
}
