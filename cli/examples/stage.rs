//! Development only: looks a PR up, adds its worktree, stages the review
//! material using any saved reviews, lists it, then removes the worktree.
//!
//!   cargo run --example stage <PR URL>

use knightwatch::pr::{self, PrUrl};
use knightwatch::stage::{SCRATCH, stage};
use knightwatch::storage::History;
use knightwatch::worktree::Worktree;
use std::path::PathBuf;

fn main() -> Result<(), String> {
    let url = PrUrl::parse(&std::env::args().nth(1).unwrap_or_default())?;
    let pr = pr::look_up(&url)?;
    let home = PathBuf::from(std::env::var("HOME").unwrap());
    let history = History::load(&home, &url)?;
    let review_id = format!("example-{}", std::process::id());
    let wt = Worktree::create(&pr, &home, &url.git_url(), &review_id)?;
    let staged = stage(&pr, &wt, &history.earlier()?, &home, &pr::gh)?;
    println!("clone     {}", wt.clone.display());
    println!("worktree  {}", wt.dir.display());
    println!("head      {}\nbase      {}", wt.head_sha, wt.base_sha);
    println!(
        "scope     {:?}\nchanged   {} lines",
        staged.scope, staged.changed_lines
    );
    println!("ci        {}", staged.ci.outcome());
    println!("skipped   {:?}", staged.skipped);
    let mut names: Vec<_> = std::fs::read_dir(wt.dir.join(SCRATCH))
        .map_err(|e| e.to_string())?
        .map(|e| e.unwrap())
        .map(|e| {
            (
                e.file_name().to_string_lossy().into_owned(),
                e.metadata().unwrap().len(),
            )
        })
        .collect();
    names.sort();
    for (name, len) in names {
        println!("  {len:>7}  {SCRATCH}/{name}");
    }
    let dir = wt.dir.clone();
    drop(wt);
    println!("removed   {}", !dir.exists());
    Ok(())
}
