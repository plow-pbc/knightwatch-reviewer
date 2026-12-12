//! knightwatch: runs a knightwatch review of a GitHub pull request on the
//! developer's own machine, and answers APPROVED or NOT APPROVED.

pub mod accept;
pub mod branch;
pub mod child;
pub mod complexity;
pub mod formats;
pub mod git;
pub mod github;
pub mod guidance;
pub mod kitchen;
pub mod merge;
pub mod models;
pub mod plan;
pub mod pr;
pub mod prompts;
mod report;
pub mod review;
pub mod rounds;
pub mod siblings;
pub mod size;
pub mod stage;
pub mod status;
pub mod storage;
pub mod target;
pub mod update;
pub mod worktree;

/// Exit codes: approved or merged; not approved; anything else.
pub const EXIT_APPROVED: i32 = 0;
pub const EXIT_NOT_APPROVED: i32 = 1;
pub const EXIT_OTHER: i32 = 2;

/// Prints a command's JSON result on stdout and returns the exit code its
/// `verdict` implies.
pub fn print_result(result: &serde_json::Value) -> i32 {
    println!("{result}");
    match result["verdict"].as_str() {
        Some("APPROVED") => EXIT_APPROVED,
        _ => EXIT_NOT_APPROVED,
    }
}

/// Prints one line on stderr and returns the exit code for "anything else".
pub fn print_error(message: &str) -> i32 {
    eprintln!("knightwatch: {}", message.replace('\n', " "));
    EXIT_OTHER
}
