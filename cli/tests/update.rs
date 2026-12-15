//! `knightwatch update` against a fake GitHub.

use knightwatch::update;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

const NEW: &str = "#!/bin/sh\necho 'knightwatch 0.1.0 (5)'\n";
const NEW_SUM: &str = "6f67605597d58a8b9478a4d2222667b48b22609b6aafbefeeb36a1c529995b04";

/// Runs update on a `knightwatch` holding "old", running `build`, against
/// release v0.1.0-5 whose SHA256SUMS lists `sum`; returns what it said and
/// what the executable then holds. Each run has a folder and lock of its own.
fn update(build: Option<u32>, sum: &str) -> (Result<String, String>, String) {
    let dir = tempfile::tempdir().unwrap();
    let exe = dir.path().join("knightwatch");
    fs::write(&exe, "old").unwrap();
    let download = "https://github.com/plow-pbc/knightwatch-reviewer/releases/download/v0.1.0-5";
    let asset = update::asset_for(std::env::consts::OS, std::env::consts::ARCH);
    let get = |url: &str, to: Option<&Path>| match url.strip_prefix(download) {
        _ if url.ends_with("/releases/latest") => Ok(r#"{"tag_name":"v0.1.0-5"}"#.into()),
        Some("/SHA256SUMS") => Ok(format!("{sum}  {asset}\n{NEW_SUM}  knightwatch-other-os\n")),
        Some(path) if path == format!("/{asset}") => {
            Ok(fs::write(to.unwrap(), NEW).map(|_| String::new()).unwrap())
        }
        _ => Err(format!("no {url}")),
    };
    let said = update::run(dir.path(), &exe, build, false, &get);
    // No temporary download is left beside it.
    let names = fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name());
    assert!(
        names
            .filter(|n| n.to_string_lossy().starts_with(".knightwatch-"))
            .count()
            == 0
    );
    let mode = fs::metadata(&exe).unwrap().permissions().mode() & 0o777;
    assert!(mode == 0o755 || fs::read_to_string(&exe).unwrap() == "old");
    (said, fs::read_to_string(&exe).unwrap())
}

#[test]
fn update_replaces_only_an_older_build_with_a_verified_release() {
    let wrong = NEW_SUM.replace('6', "7");
    let asset = update::asset_for(std::env::consts::OS, std::env::consts::ARCH);
    let failed = format!("Err(\"SHA-256 verification failed for v0.1.0-5's {asset}");
    let failed = failed.as_str();
    for (build, sum, said, holds) in [
        (None, NEW_SUM, "Ok(\"this is a local build", "old"),
        (Some(4), NEW_SUM, "Ok(\"updated ", NEW),
        (Some(5), NEW_SUM, "Ok(\"already current at 0.1.0 (5)", "old"),
        (Some(4), &wrong, failed, "old"),
        (Some(4), "", failed, "old"),
    ] {
        let (got, held) = update(build, sum);
        let got = format!("{got:?}");
        assert!(
            got.starts_with(said) && held == holds,
            "{build:?} {sum:?}: {got}"
        );
    }
}

#[test]
fn reviews_share_the_update_lock_and_refuse_to_start_during_an_update() {
    let dir = tempfile::tempdir().unwrap();
    let reviews = [(), ()].map(|_| update::hold_for_review(dir.path()).unwrap());
    drop(reviews);
    let lock = fs::File::open(dir.path().join(".knightwatch/locks/update.lock")).unwrap();
    lock.lock().unwrap();
    let e = update::hold_for_review(dir.path()).unwrap_err();
    assert!(e.contains("being updated"), "{e}");
}

#[test]
fn assets_are_named_like_uname() {
    assert_eq!(
        update::asset_for("macos", "aarch64"),
        "knightwatch-darwin-arm64"
    );
    assert_eq!(
        update::asset_for("linux", "x86_64"),
        "knightwatch-linux-x86_64"
    );
}

/// Runs install.sh where `uname -sm` says `uname`, against a latest release
/// holding a Mac and a Linux binary, and `SHA256SUMS` unless `sums` is false;
/// returns its exit status and output.
fn install(uname: &str, sums: bool) -> (bool, String) {
    let dir = tempfile::tempdir().unwrap();
    let (bin, release) = (dir.path().join("bin"), dir.path().join("release"));
    fs::create_dir_all(&bin).unwrap();
    fs::create_dir_all(&release).unwrap();
    let assets = [
        (
            "knightwatch-darwin-arm64",
            "81b722be43d86fe7fc8fae37b6f2cfd88306a1a236b13fbc3b07cebbb0de3b8b",
        ),
        (
            "knightwatch-linux-x86_64",
            "25e739402d1080ace6cdc535a84b8590d366db0c80f30c30f142ad0b4b6653f2",
        ),
    ];
    for (asset, _) in assets {
        fs::write(release.join(asset), format!("#!/bin/sh\necho {asset}\n")).unwrap();
    }
    if sums {
        let lines: String = assets.iter().map(|(a, d)| format!("{d}  {a}\n")).collect();
        fs::write(release.join("SHA256SUMS"), lines).unwrap();
    }
    let (s, m) = uname.split_once(' ').unwrap();
    let fakes = [
        (
            "uname",
            format!("#!/bin/sh\n[ \"$1\" = -m ] && echo {m} || echo {s}\n"),
        ),
        (
            "curl",
            format!(
                "#!/bin/sh\nf={}/\"${{3##*/}}\"\n[ -e \"$f\" ] || exit 22\n\
                 if [ \"$4\" = -o ]; then cp \"$f\" \"$5\"; else cat \"$f\"; fi\n",
                release.display()
            ),
        ),
    ];
    for (name, script) in fakes {
        fs::write(bin.join(name), script).unwrap();
        fs::set_permissions(bin.join(name), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let out = Command::new("sh")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/install.sh"))
        .env("HOME", dir.path())
        .env("PATH", format!("{}:/usr/bin:/bin:/sbin", bin.display()))
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    (out.status.success(), said.into_owned())
}

#[test]
fn install_picks_the_asset_for_this_os_and_architecture() {
    for (uname, ok, said) in [
        ("Darwin arm64", true, "knightwatch-darwin-arm64\n"),
        ("Linux x86_64", true, "knightwatch-linux-x86_64\n"),
        ("Linux aarch64", false, "has no knightwatch-linux-aarch64"),
    ] {
        let (got_ok, got) = install(uname, true);
        assert!(got_ok == ok && got.contains(said), "{uname}: {got}");
    }
}

#[test]
fn install_reports_a_failed_checksum_download_as_one() {
    let (ok, said) = install("Linux x86_64", false);
    assert!(
        !ok && said.contains("couldn't download SHA256SUMS"),
        "{said}"
    );
}
