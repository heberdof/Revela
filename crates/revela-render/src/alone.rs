//! One connection to the card made or closed at a time, in the whole program. NVIDIA's driver (seen with 620.85.02) may
//! never come back when several are at the same moment: a thread of its own spins, and all the others wait for it. Nothing
//! is held while a picture is drawn.

use std::ops::Deref;
use std::sync::{Mutex, MutexGuard, PoisonError};

static ALONE: Mutex<()> = Mutex::new(());

/// Held while a connection is made. What is [`Alone`] must not be let go under it: that waits for it too.
pub fn alone() -> MutexGuard<'static, ()> {
    ALONE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the card takes back only while no other connection is made or closed.
pub(crate) struct Alone<T>(Option<T>);

impl<T> From<T> for Alone<T> {
    fn from(it: T) -> Self {
        Alone(Some(it))
    }
}

impl<T> Deref for Alone<T> {
    type Target = T;
    fn deref(&self) -> &T {
        self.0.as_ref().expect("there until it is dropped")
    }
}

impl<T> Drop for Alone<T> {
    fn drop(&mut self) {
        let _alone = alone();
        self.0.take();
    }
}
