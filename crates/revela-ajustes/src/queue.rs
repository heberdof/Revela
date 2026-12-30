//! The writes that do not wait: a thread for each folder does them in the order they were asked for, so a busy disk never
//! holds the window, and one that never answers holds the writes of its own folders only. Whoever reads or writes the edits of a photo waits first for what is on its way for it
//! (see [`crate::EditsFile`]), so nothing is read half way nor written over.

use std::cell::Cell;
use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

type Work = Box<dyn FnOnce() + Send>;

thread_local! {
    /// This thread is doing the writes: what was asked for before is done, and it does not wait for what comes after.
    static ITS_OWN: Cell<bool> = const { Cell::new(false) };
}

struct Job {
    /// The edits file it is for.
    of: PathBuf,
    /// Who writes all the edits, when it does that: one still waiting before it, of the same writer and file, has nothing
    /// left to say, unless something else is to be done with the file in between. Another window's has: it is written, and has its copy, before this goes over it.
    edits: Option<u64>,
    work: Work,
}

/// The writes of one folder, while there are any.
struct Line {
    /// The folder of the edits files.
    folder: PathBuf,
    waiting: VecDeque<Job>,
    /// The edits file being written now, and since when.
    writing: Option<PathBuf>,
    since: Instant,
}

// shortcut: a thread for each folder with something to write, and one for each folder of a disk that never answers, to be
// limited when marks are given to hundreds of folders at once
static LINES: Mutex<Vec<Line>> = Mutex::new(vec![]);
/// How long one write may take before its disk is taken for one that does not answer: a disk that was asleep takes some ten
/// seconds, and 30 s is what the system itself gives a disk to answer, as it comes.
pub const LIMIT: Duration = Duration::from_secs(30);
/// What a test says of [`LIMIT`], in milliseconds; 0 is the usual.
#[cfg(any(test, feature = "probe"))]
pub(crate) static PRETENDED_LIMIT: AtomicU64 = AtomicU64::new(0);
/// How many times edits were asked to be written, by any window.
static CHANGES: AtomicU64 = AtomicU64::new(0);
static DONE: Condvar = Condvar::new();

fn lines() -> MutexGuard<'static, Vec<Line>> {
    LINES.lock().unwrap_or_else(|e| e.into_inner())
}

fn limit() -> Duration {
    #[cfg(any(test, feature = "probe"))]
    if let time @ 1.. = PRETENDED_LIMIT.load(Ordering::Relaxed) {
        return Duration::from_millis(time);
    }
    LIMIT
}

impl Line {
    /// What is left of the time its write has.
    fn left(&self) -> Duration {
        limit().saturating_sub(self.since.elapsed())
    }
}

pub(crate) fn push(of: &Path, edits: Option<u64>, work: Work) {
    let folder = of.parent().unwrap_or(of);
    let job = Job {
        of: of.into(),
        edits,
        work,
    };
    let mut lines = lines();
    if let Some(line) = lines.iter_mut().find(|l| l.folder == folder) {
        if edits.is_some() {
            // what was asked of the file after them, as a paste, reads them
            let reads = line.waiting.iter().rposition(|j| j.of == of && j.edits.is_none());
            let (mut at, after) = (0, reads.map_or(0, |at| at + 1));
            line.waiting.retain(|j| {
                at += 1;
                at <= after || !(j.edits == edits && j.of == of)
            });
        }
        line.waiting.push_back(job);
        return;
    }
    // idle: the thread lasts while there is something to write there
    lines.push(Line {
        folder: folder.into(),
        waiting: [job].into(),
        writing: None,
        since: Instant::now(),
    });
    drop(lines);
    let its = folder.to_path_buf();
    if std::thread::Builder::new()
        .name("edits".into())
        .spawn(move || run(&its))
        .is_err()
    {
        run(folder);
    }
}

fn run(folder: &Path) {
    loop {
        let job = {
            let mut lines = lines();
            let Some(at) = lines.iter().position(|l| l.folder == folder) else {
                return;
            };
            let job = lines[at].waiting.pop_front();
            if let Some(job) = &job {
                (lines[at].writing, lines[at].since) = (Some(job.of.clone()), Instant::now());
            } else {
                lines.swap_remove(at);
            }
            DONE.notify_all();
            job
        };
        let Some(job) = job else { return };
        // one that panics has said so; those who wait for it, and the ones after it, go on
        let before = ITS_OWN.replace(true);
        let _ = catch_unwind(AssertUnwindSafe(job.work));
        ITS_OWN.set(before);
    }
}

pub(crate) fn changed() {
    CHANGES.fetch_add(1, Ordering::Relaxed);
}

/// The same number twice: no edits were asked to be written in between, of any photo.
pub fn changes() -> u64 {
    CHANGES.load(Ordering::Relaxed)
}

/// Waits for the writes of one edits file.
pub(crate) fn wait_for(of: &Path) {
    if ITS_OWN.get() {
        return;
    }
    let busy = |l: &Line| l.writing.as_deref() == Some(of) || l.waiting.iter().any(|j| j.of == of);
    drop(
        DONE.wait_while(lines(), |lines| lines.iter().any(busy))
            .unwrap_or_else(|e| e.into_inner()),
    );
}

/// The same for who only reads, and no longer than a disk has to answer: each write replaces the file whole, so what is
/// there is the edits of before it.
pub(crate) fn wait_to_read(of: &Path) {
    if ITS_OWN.get() {
        return;
    }
    let mut lines = lines();
    while let Some(line) = lines
        .iter()
        .find(|l| l.writing.as_deref() == Some(of) || l.waiting.iter().any(|j| j.of == of))
    {
        let left = line.left();
        if left.is_zero() {
            return;
        }
        lines = DONE
            .wait_timeout(lines, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
}

/// Whether what is on its way for the edits file `of` waits for a disk that does not answer.
pub(crate) fn is_stuck(of: &Path) -> bool {
    let folder = of.parent().unwrap_or(of);
    lines().iter().any(|l| l.folder == folder && l.left().is_zero())
}

/// Waits for every write asked for, before the program ends; false when the ones left wait for a disk that does not
/// answer, and are left.
pub fn wait_for_writes() -> bool {
    let mut lines = lines();
    while let Some(left) = lines.iter().map(Line::left).max() {
        if left.is_zero() {
            return false;
        }
        // looked at again at the end of each write, which gives the next one its time
        lines = DONE
            .wait_timeout(lines, left)
            .unwrap_or_else(|e| e.into_inner())
            .0;
    }
    true
}
