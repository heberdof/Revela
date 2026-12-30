//! Undo and redo while a photo is open.

use crate::Edits;

#[derive(Debug, Default)]
pub struct History {
    current: Edits,
    past: Vec<Edits>,
    future: Vec<Edits>,
}

impl History {
    pub fn new(current: Edits) -> Self {
        History {
            current,
            past: vec![],
            future: vec![],
        }
    }

    pub fn current(&self) -> &Edits {
        &self.current
    }

    /// Shows `edits` without making an undo step: for each move while a slider is dragged.
    pub fn preview(&mut self, edits: Edits) {
        self.current = edits;
    }

    /// Ends a change that started from `before` (for a drag, the value before the drag
    /// began): one undo step, however many previews came in between.
    pub fn commit(&mut self, before: Edits) {
        if before != self.current {
            self.past.push(before);
            self.future.clear();
        }
    }

    /// A change in one go (a button, a typed value).
    pub fn set(&mut self, edits: Edits) {
        let before = self.current.clone();
        self.current = edits;
        self.commit(before);
    }

    pub fn undo(&mut self) -> bool {
        let Some(e) = self.past.pop() else { return false };
        self.future.push(std::mem::replace(&mut self.current, e));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(e) = self.future.pop() else { return false };
        self.past.push(std::mem::replace(&mut self.current, e));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(v: f32) -> Edits {
        Edits {
            exposure: v,
            ..Default::default()
        }
    }

    #[test]
    fn a_drag_is_one_step_and_a_new_change_drops_the_redo() {
        let mut h = History::default();
        let before = h.current().clone();
        for v in [0.1, 0.2, 0.5] {
            h.preview(ev(v));
        }
        h.commit(before);
        h.set(ev(1.0));
        assert!(h.undo());
        assert_eq!(h.current(), &ev(0.5));
        assert!(h.undo());
        assert_eq!(h.current(), &Edits::default());
        assert!(!h.undo());
        assert!(h.redo());
        assert_eq!(h.current(), &ev(0.5));
        h.set(ev(2.0));
        assert!(!h.redo(), "a new change drops what could be redone");
    }

    #[test]
    fn a_drag_back_to_where_it_started_makes_no_step() {
        let mut h = History::default();
        h.preview(ev(1.0));
        h.preview(Edits::default());
        h.commit(Edits::default());
        assert!(!h.undo());
    }
}
