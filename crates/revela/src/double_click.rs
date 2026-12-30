//! Double clicks timed here instead of by the gesture's own count: a control that takes the
//! first press for itself (a slider jumping to the click) makes the gesture start counting
//! again, so its "second press" never comes. The second press is then claimed, so the widget's
//! own handling of it does not follow.

use std::cell::Cell;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk4 as gtk;

/// True when a press at (x, y) completes a double click begun by `last`.
fn completes(
    last: Option<(Instant, f64, f64)>,
    now: Instant,
    x: f64,
    y: f64,
    time: Duration,
    distance: f64,
) -> bool {
    last.is_some_and(|(t, lx, ly)| {
        now.duration_since(t) <= time && (x - lx).abs() <= distance && (y - ly).abs() <= distance
    })
}

/// Calls `f` with the place of each double click on `widget`, using the system's double
/// click time and distance.
pub fn on_double_click(widget: &impl IsA<gtk::Widget>, f: impl Fn(f64, f64) + 'static) {
    let click = gtk::GestureClick::new();
    click.set_propagation_phase(gtk::PropagationPhase::Capture);
    let last = Cell::new(None);
    click.connect_pressed(move |g, _, x, y| {
        let (ms, px) = gtk::Settings::default().map_or((400, 5), |s| {
            (s.gtk_double_click_time(), s.gtk_double_click_distance())
        });
        let now = Instant::now();
        if completes(
            last.take(),
            now,
            x,
            y,
            Duration::from_millis(ms.max(0) as u64),
            px as f64,
        ) {
            // The second press is ours alone: otherwise the widget handles it next and undoes
            // the double click (a slider jumps back to the click, a curve adds the point again).
            g.set_state(gtk::EventSequenceState::Claimed);
            f(x, y);
        } else {
            last.set(Some((now, x, y)));
        }
    });
    widget.add_controller(click);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_presses_close_in_time_and_place_make_a_double_click() {
        let t = Instant::now();
        let (time, dist) = (Duration::from_millis(400), 5.0);
        assert!(completes(
            Some((t, 10.0, 10.0)),
            t + Duration::from_millis(300),
            12.0,
            9.0,
            time,
            dist
        ));
        assert!(!completes(
            Some((t, 10.0, 10.0)),
            t + Duration::from_millis(500),
            10.0,
            10.0,
            time,
            dist
        ));
        assert!(!completes(
            Some((t, 10.0, 10.0)),
            t + Duration::from_millis(100),
            30.0,
            10.0,
            time,
            dist
        ));
        assert!(!completes(None, t, 10.0, 10.0, time, dist));
    }
}
