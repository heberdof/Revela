//! The writes that do not wait: one thread does them in the order they were asked for, so a busy disk never holds the
//! window. Whoever reads or writes the edits of a photo waits first for what is on its way for it
//! (see [`crate::EditsFile`]), so nothing is read half way nor written over.

use std::collections::VecDeque;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard};

type Work = Box<dyn FnOnce() + Send>;

struct Job {
    /// The edits file it is for.
    of: PathBuf,
    /// It writes all the edits: one still waiting before it, of the same file, has nothing left to say.
    edits: bool,
    work: Work,
}

struct Queue {
    waiting: VecDeque<Job>,
    /// The edits file being written now.
    writing: Option<PathBuf>,
}

static QUEUE: Mutex<Queue> = Mutex::new(Queue { waiting: VecDeque::new(), writing: None });
/// How many times edits were asked to be written, by any window.
static CHANGES: AtomicU64 = AtomicU64::new(0);
static DONE: Condvar = Condvar::new();

fn queue() -> MutexGuard<'static, Queue> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn push(of: &Path, edits: bool, work: Work) {
    let mut q = queue();
    if edits {
        q.waiting.retain(|j| !(j.edits && j.of == of));
    }
    q.waiting.push_back(Job { of: of.into(), edits, work });
    if q.writing.is_some() {
        return;
    }
    // idle: the thread lasts while there is something to write
    q.writing = Some(PathBuf::new());
    drop(q);
    if std::thread::Builder::new().name("edits".into()).spawn(run).is_err() {
        run();
    }
}

fn run() {
    loop {
        let job = {
            let mut q = queue();
            let job = q.waiting.pop_front();
            q.writing = job.as_ref().map(|j| j.of.clone());
            DONE.notify_all();
            job
        };
        let Some(job) = job else { return };
        // one that panics has said so; those who wait for it, and the ones after it, go on
        let _ = catch_unwind(AssertUnwindSafe(job.work));
    }
}

pub(crate) fn changed() {
    CHANGES.fetch_add(1, Ordering::Relaxed);
}

/// The same number twice: no edits were asked to be written in between, of any photo.
pub fn changes() -> u64 {
    CHANGES.load(Ordering::Relaxed)
}

fn wait_while(busy: impl Fn(&Queue) -> bool) {
    drop(DONE.wait_while(queue(), |q| busy(q)).unwrap_or_else(|e| e.into_inner()));
}

/// Waits for the writes of one edits file.
pub(crate) fn wait_for(of: &Path) {
    wait_while(|q| q.writing.as_deref() == Some(of) || q.waiting.iter().any(|j| j.of == of));
}

/// Waits for every write asked for: before the program ends.
pub fn wait_for_writes() {
    wait_while(|q| q.writing.is_some());
}
