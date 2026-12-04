//! Child processes that Ctrl-C, SIGTERM or the review's deadline can cut
//! short: a stalled git fetch, gh or kitchen call is killed, not waited on.

use std::cell::RefCell;
use std::io::{self, Read};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

thread_local! {
    static WATCH: RefCell<Option<(Arc<AtomicBool>, Instant, Duration)>> = const { RefCell::new(None) };
}

/// While it lives, commands run on this thread fail once `stop` is set or
/// `deadline` has passed.
pub struct Watch;

impl Watch {
    pub fn new(stop: &Arc<AtomicBool>, deadline: Duration) -> Watch {
        WATCH.set(Some((stop.clone(), Instant::now() + deadline, deadline)));
        Watch
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        disarm();
    }
}

/// Lets cleanup run its commands to the end after a stop.
pub fn disarm() {
    WATCH.set(None);
}

/// `f`'s result, with no watch while it runs: for finding what must be
/// cleaned up after a stop.
pub fn unwatched<T>(f: impl FnOnce() -> T) -> T {
    let watch = WATCH.take();
    let out = f();
    WATCH.set(watch);
    out
}

/// Why the review must stop now, if it must.
pub fn check() -> Result<(), String> {
    WATCH.with_borrow(|w| match w {
        Some((stop, _, _)) if stop.load(Ordering::Relaxed) => {
            Err("interrupted; the review was stopped and nothing was saved".into())
        }
        Some((_, at, deadline)) if Instant::now() >= *at => Err(format!(
            "the review passed its {}-minute deadline; nothing was saved",
            deadline.as_secs() / 60
        )),
        _ => Ok(()),
    })
}

/// `cmd`'s output, like `Command::output`. The outer `Err` is `check`'s: the
/// child was killed and reaped.
pub fn output(cmd: &mut Command) -> Result<io::Result<Output>, String> {
    let mut child = match cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn() {
        Ok(c) => c,
        Err(e) => return Ok(Err(e)),
    };
    let read = |mut r: Box<dyn Read + Send>| {
        thread::spawn(move || {
            let mut b = Vec::new();
            let _ = r.read_to_end(&mut b);
            b
        })
    };
    let stdout = read(Box::new(child.stdout.take().unwrap()));
    let stderr = read(Box::new(child.stderr.take().unwrap()));
    // Most commands end within milliseconds: look often at first.
    let mut nap = Duration::from_millis(1);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                return Ok(Ok(Output {
                    status,
                    stdout: stdout.join().unwrap_or_default(),
                    stderr: stderr.join().unwrap_or_default(),
                }));
            }
            Ok(None) => {}
            Err(e) => return Ok(Err(e)),
        }
        if let Err(why) = check() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(why);
        }
        thread::sleep(nap);
        nap = (nap * 2).min(Duration::from_millis(100));
    }
}
