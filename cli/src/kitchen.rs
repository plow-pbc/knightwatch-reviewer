//! The review's own kitchen (§3.2), driven through the `kitchen` CLI.
//!
//! It is opened in the review folder, which is in no git repository, so
//! kitchen names its wiki after that folder instead of the reviewed repo's
//! `origin`: the review kitchen never sees the repo's wiki.

use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const MIN_RELEASE: u32 = 29;
const CLOSE_TRIES: u32 = 10;
const CLOSE_RETRY: std::time::Duration = std::time::Duration::from_secs(1);

/// The review kitchen's `.kitchen.json`, keeping review agents closer to
/// hosted's. The sous loses the plow and switchboard plugins, MCP servers of
/// those names, and claude.ai connectors. The Codex cooks lose those two
/// plugins (Codex has no list of denied servers, and an `mcp_servers` entry
/// naming a server the user hasn't registered stops the cook's hire), the
/// user's hooks, and the Rex skill: Codex's shared daemon may have started
/// in a Rex terminal, so a Rex session hook tells every cook about panes.
/// Kitchen already keeps Rex's variables from the sous and cooks' commands.
pub fn agent_settings(home: &Path) -> Value {
    let codex_home =
        std::env::var_os("CODEX_HOME").map_or_else(|| home.join(".codex"), PathBuf::from);
    let off = |dir: PathBuf| json!({ "path": dir.join("rex/SKILL.md"), "enabled": false });
    json!({
        "sous": { "claude": { "settings": {
            "enabledPlugins": { "plow@plow": false, "switchboard@switchboard": false },
            "deniedMcpServers": [{ "serverName": "plow" }, { "serverName": "switchboard" }],
            "disableClaudeAiConnectors": true
        } } },
        "cooks": { "codex": { "config": {
            "plugins": {
                "plow@plow": { "enabled": false },
                "switchboard@switchboard": { "enabled": false }
            },
            "features": { "hooks": false },
            "skills": { "config": [off(home.join(".agents/skills")), off(codex_home.join("skills"))] }
        } } }
    })
}

pub struct Kitchen {
    pub program: PathBuf,
    /// `$KITCHEN_HOME`, else `~/.kitchen`: where kitchen keeps locks and wikis.
    pub root: PathBuf,
}

impl Kitchen {
    pub fn from_env(home: &Path) -> Kitchen {
        Kitchen {
            program: "kitchen".into(),
            root: std::env::var_os("KITCHEN_HOME")
                .map_or_else(|| home.join(".kitchen"), PathBuf::from),
        }
    }

    /// stdout of `kitchen <args>` run in `dir`. The caller's own kitchen
    /// variables are dropped, so a review started inside a kitchen opens,
    /// tickets and closes a kitchen of its own, never the caller's.
    fn run(&self, dir: Option<&Path>, args: &[&str]) -> Result<String, String> {
        let mut cmd = Command::new(&self.program);
        cmd.args(args).stdin(Stdio::null());
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("KITCHEN_") && key != "KITCHEN_HOME" {
                cmd.env_remove(key);
            }
        }
        if let Some(dir) = dir {
            cmd.current_dir(dir);
        }
        let out = crate::child::output(&mut cmd)?.map_err(|e| {
            format!("couldn't run kitchen: {e}; install kitchen release {MIN_RELEASE} or newer")
        })?;
        if !out.status.success() {
            let text = String::from_utf8_lossy(if out.stderr.is_empty() {
                &out.stdout
            } else {
                &out.stderr
            });
            return Err(format!(
                "kitchen {} failed: {}",
                args.join(" "),
                text.trim()
            ));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }

    /// `kitchen --version` prints `kitchen 0.1.0 (29)`; the release is in
    /// the parentheses.
    pub fn check_version(&self) -> Result<(), String> {
        let out = self.run(None, &["--version"])?;
        let release = out
            .rsplit_once('(')
            .and_then(|(_, r)| r.split(')').next()?.trim().parse::<u32>().ok());
        match release {
            Some(r) if r >= MIN_RELEASE => Ok(()),
            _ => Err(format!(
                "knightwatch needs kitchen release {MIN_RELEASE} or newer, found {:?}; run kitchen update",
                out.trim()
            )),
        }
    }

    /// The model and effort cook `name` of the kitchen in `dir` was hired
    /// with, as `kitchen status` shows them.
    pub fn hired_with(&self, dir: &Path, name: &str) -> Option<(Option<String>, Option<String>)> {
        let status: Value = serde_json::from_str(&self.run(Some(dir), &["status"]).ok()?).ok()?;
        let agent = status["agents"]
            .as_array()?
            .iter()
            .find(|a| a["name"] == name)?;
        let field = |k: &str| agent[k].as_str().map(String::from);
        Some((field("model"), field("effort")))
    }

    /// Opens a detached kitchen in `folder` and finds its ID.
    pub fn open(&self, folder: &Path, home: &Path) -> Result<Session<'_>, String> {
        let settings = folder.join(".kitchen.json");
        fs::write(&settings, format!("{:#}\n", agent_settings(home)))
            .map_err(|e| format!("couldn't write {}: {e}", settings.display()))?;
        let opened = self.run(Some(folder), &["open", "--detach"]);
        // A failed open can still leave a kitchen running in the folder;
        // finding it lets the session close it, even after a stop.
        let session = crate::child::unwatched(|| self.id_of(folder)).map(|id| Session {
            kitchen: self,
            id,
            folder: folder.to_path_buf(),
            wiki: opened.as_ref().ok().and_then(|out| {
                let v: Value = serde_json::from_str(out).ok()?;
                v["wiki_created"].as_str().map(PathBuf::from)
            }),
        });
        opened.and(session)
    }

    /// `kitchen open` prints a tmux socket, not the ID: `kitchen ls` has it,
    /// by folder.
    fn id_of(&self, folder: &Path) -> Result<String, String> {
        let folder = folder.canonicalize().map_err(|e| e.to_string())?;
        let ls: Value = serde_json::from_str(&self.run(None, &["ls"])?)
            .map_err(|e| format!("kitchen ls printed something unexpected: {e}"))?;
        ls["kitchens"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|k| k["cwd"].as_str().map(Path::new) == Some(folder.as_path()))
            .and_then(|k| k["id"].as_str())
            .map(String::from)
            .ok_or_else(|| format!("kitchen ls has no kitchen for {}", folder.display()))
    }
}

/// An open review kitchen. Dropping it closes the kitchen and removes what
/// kitchen leaves behind: its lock file and the review's own wiki.
pub struct Session<'a> {
    kitchen: &'a Kitchen,
    pub id: String,
    folder: PathBuf,
    /// The wiki `kitchen open` created for this review.
    wiki: Option<PathBuf>,
}

impl Session<'_> {
    /// Sent from the review folder, whose kitchen is the one ticketed, so
    /// kitchen gives it no sender: run from another kitchen's folder, the
    /// sous would answer that kitchen.
    pub fn ticket_sous(&self, text: &str) -> Result<(), String> {
        self.kitchen
            .run(
                Some(&self.folder),
                &["ticket", "sous", text, "--kitchen-id", &self.id],
            )
            .map(drop)
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        crate::child::disarm();
        // Close keeps the kitchen, answering `"deleted": false`, while an
        // agent may still be running, so it is asked again.
        for attempt in 1..=CLOSE_TRIES {
            let kept = self
                .kitchen
                .run(None, &["close", "--kitchen-id", &self.id])
                .ok()
                .and_then(|out| serde_json::from_str::<Value>(&out).ok())
                .is_some_and(|answer| answer["deleted"] == false);
            if !kept || attempt == CLOSE_TRIES {
                break;
            }
            std::thread::sleep(CLOSE_RETRY);
        }
        let lock = self
            .kitchen
            .root
            .join("locks")
            .join(format!("{}.lock", self.id));
        let _ = fs::remove_file(lock);
        let _ = match &self.wiki {
            Some(wiki) => fs::remove_dir_all(wiki),
            // A failed open printed no wiki; kitchen names a plain folder's
            // wiki like its ID, and an empty one is all it can have.
            None => fs::remove_dir(self.kitchen.root.join("wiki").join(&self.id)),
        };
    }
}
