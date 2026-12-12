//! `knightwatch update` and install.sh against a fake GitHub.

use knightwatch::update;
use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Mutex;

/// One test at a time: a child another thread forks holds a copy of the
/// lock file's descriptor, and with it the lock, until the child execs.
static SERIAL: Mutex<()> = Mutex::new(());

const API: &str = "https://api.github.com/repos/plow-pbc/knightwatch-reviewer/releases/latest";
const DOWNLOAD: &str =
    "https://github.com/plow-pbc/knightwatch-reviewer/releases/download/v0.1.0-5";
const NEW: &str = "#!/bin/sh\necho 'knightwatch 0.1.0 (5)'\n";
/// Not the sha256 of NEW.
const WRONG_SUM: &str = "87b1e0dfd9a3cf3d5a4f1a3ab1ca2bb7f80d1e8c6c6d3e1e3f1d0d8c2b3a4f5e";

/// Release v0.1.0-5 whose SHA256SUMS lists `sum`; the URLs fetched.
struct Github {
    sum: String,
    fetched: RefCell<Vec<String>>,
}

impl Github {
    fn new(sum: &str) -> Github {
        Github {
            sum: sum.into(),
            fetched: RefCell::default(),
        }
    }

    fn get(&self, url: &str, to: Option<&Path>) -> Result<String, String> {
        self.fetched.borrow_mut().push(url.into());
        match url.strip_prefix(DOWNLOAD) {
            _ if url == API => Ok(r#"{"tag_name":"v0.1.0-5"}"#.into()),
            Some("/SHA256SUMS") => Ok(format!("{}  knightwatch-darwin-arm64\n", self.sum)),
            Some("/knightwatch-darwin-arm64") => {
                fs::write(to.unwrap(), NEW).unwrap();
                Ok(String::new())
            }
            _ => Err(format!("no {url}")),
        }
    }
}

fn sha256(text: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("f"), text).unwrap();
    let out = Command::new("shasum")
        .args(["-a", "256", "f"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    String::from_utf8(out.stdout).unwrap()[..64].to_string()
}

/// A home and an installed `knightwatch` holding "old".
fn installed() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("bin/knightwatch");
    fs::create_dir(exe.parent().unwrap()).unwrap();
    fs::write(&exe, "old").unwrap();
    (dir, exe)
}

fn run(
    dir: &Path,
    exe: &Path,
    build: Option<u32>,
    force: bool,
    gh: &Github,
) -> Result<String, String> {
    update::run(dir, exe, build, force, &|url, to| gh.get(url, to))
}

/// Nothing but the executable is left beside it.
fn only_exe(exe: &Path) {
    let names: Vec<_> = fs::read_dir(exe.parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["knightwatch"]);
}

#[test]
fn an_older_build_installs_the_latest_release_after_checking_its_hash() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, exe) = installed();
    let gh = Github::new(&sha256(NEW));
    let said = run(dir.path(), &exe, Some(4), false, &gh).unwrap();
    assert_eq!(said, format!("updated {} to 0.1.0 (5)", exe.display()));
    assert_eq!(fs::read_to_string(&exe).unwrap(), NEW);
    assert_eq!(
        fs::metadata(&exe).unwrap().permissions().mode() & 0o777,
        0o755
    );
    only_exe(&exe);
    // A local build updates only when forced.
    fs::write(&exe, "old").unwrap();
    let said = run(dir.path(), &exe, None, false, &gh).unwrap();
    assert!(said.contains("this is a local build"), "{said}");
    assert_eq!(fs::read_to_string(&exe).unwrap(), "old");
    run(dir.path(), &exe, None, true, &gh).unwrap();
    assert_eq!(fs::read_to_string(&exe).unwrap(), NEW);
}

#[test]
fn the_current_build_is_already_current() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, exe) = installed();
    let gh = Github::new(&sha256(NEW));
    let said = run(dir.path(), &exe, Some(5), false, &gh).unwrap();
    assert_eq!(said, "already current at 0.1.0 (5)");
    assert_eq!(gh.fetched.borrow()[..], [API]);
    assert_eq!(fs::read_to_string(&exe).unwrap(), "old");
}

#[test]
fn a_bad_checksum_keeps_the_old_binary() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, exe) = installed();
    let gh = Github::new(WRONG_SUM);
    let e = run(dir.path(), &exe, Some(4), false, &gh).unwrap_err();
    assert!(
        e.contains(&format!("not {WRONG_SUM} as its SHA256SUMS says; kept")),
        "{e}"
    );
    assert_eq!(fs::read_to_string(&exe).unwrap(), "old");
    only_exe(&exe);
}

#[test]
fn a_running_review_skips_the_update() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, exe) = installed();
    let gh = Github::new(&sha256(NEW));
    let review = update::hold_for_review(dir.path()).unwrap();
    let said = run(dir.path(), &exe, Some(4), true, &gh).unwrap();
    assert_eq!(said, "a review is running; update skipped");
    assert!(gh.fetched.borrow().is_empty());
    assert_eq!(fs::read_to_string(&exe).unwrap(), "old");
    // Reviews share the lock.
    update::hold_for_review(dir.path()).unwrap();
    drop(review);
    run(dir.path(), &exe, Some(4), false, &gh).unwrap();
    assert_eq!(fs::read_to_string(&exe).unwrap(), NEW);
}

/// install.sh with a `curl` serving `sum` as the binary's SHA256SUMS line.
fn install(sum: &str) -> (tempfile::TempDir, std::process::Output) {
    let dir = tempfile::tempdir().unwrap();
    let (bin, home) = (dir.path().join("bin"), dir.path().join("home"));
    fs::create_dir(&bin).unwrap();
    let curl = bin.join("curl");
    let latest = "https://github.com/plow-pbc/knightwatch-reviewer/releases/latest/download";
    fs::write(
        &curl,
        format!(
            "#!/bin/sh\ncase \"$2\" in\n  {latest}/SHA256SUMS) echo '{sum}  knightwatch-darwin-arm64' ;;\n  {latest}/knightwatch-darwin-arm64) printf %s \"$NEW\" > \"$4\" ;;\n  *) exit 22 ;;\nesac\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&curl, fs::Permissions::from_mode(0o755)).unwrap();
    let out = Command::new("sh")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/install.sh"))
        .env("HOME", &home)
        .env("NEW", NEW)
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .output()
        .unwrap();
    (dir, out)
}

#[test]
fn install_sh_installs_only_a_binary_matching_its_checksum() {
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let (dir, out) = install(&sha256(NEW));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout),
        "knightwatch 0.1.0 (5)\n"
    );
    let exe = dir.path().join("home/.local/bin/knightwatch");
    assert_eq!(fs::read_to_string(&exe).unwrap(), NEW);
    only_exe(&exe);
    let (dir, out) = install(WRONG_SUM);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("nothing installed"));
    assert_eq!(
        fs::read_dir(dir.path().join("home/.local/bin"))
            .unwrap()
            .count(),
        0
    );
}
