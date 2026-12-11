//! What a review is of: a GitHub PR, or a branch with no PR.

use crate::branch::Branch;
use crate::pr::PrUrl;
use crate::prompts::Facts;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub owner: String,
    pub repo: String,
    /// The PR's title and description, or the branch's name and
    /// `--description`.
    pub title: String,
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
    pub fn pr_url(&self) -> Option<&PrUrl> {
        match &self.kind {
            Kind::Pr { url, .. } => Some(url),
            Kind::Branch(_) => None,
        }
    }

    /// A PR's base branch.
    pub fn base(&self) -> Option<&str> {
        match &self.kind {
            Kind::Pr { base_branch, .. } => Some(base_branch),
            Kind::Branch(_) => None,
        }
    }

    pub fn branch(&self) -> Option<&Branch> {
        match &self.kind {
            Kind::Branch(b) => Some(b),
            Kind::Pr { .. } => None,
        }
    }

    /// `pr-<N>`, or `branch`: a branch's name stays out of paths, which
    /// the review's shell commands use.
    pub fn folder(&self) -> String {
        match &self.kind {
            Kind::Pr { url, .. } => format!("pr-{}", url.number),
            Kind::Branch(_) => "branch".into(),
        }
    }

    /// Where its reviews are saved.
    pub fn dir(&self, home: &Path) -> PathBuf {
        match self.pr_url() {
            Some(url) => crate::storage::pr_dir(home, url),
            None => home
                .join(".knightwatch/repos")
                .join(&self.owner)
                .join(&self.repo)
                .join(self.folder()),
        }
    }

    /// The prompts' facts; a branch review's ID, `owner/repo@branch`, can't
    /// be read as a PR's.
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
            has_pr: self.pr_url().is_some(),
        }
    }
}
