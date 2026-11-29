//! The focused field's caret blinks: on for half a second, off for half a second. Typing,
//! moving the caret, changing the selection or focusing another field shows it again and
//! restarts the cycle, so the caret never hides while the user works. Each frame that
//! paints a caret asks the host for one wake at the next on or off, so an idle field draws
//! two frames a second and nothing in between.
//!
//! The caret stays on while the window hasn't said it is the key window (as headless runtimes
//! don't), under reduced motion, and after [`IDLE`] without a change, so a forgotten window
//! stops waking. A window that isn't key draws no caret at all (`paint::build`).
use std::hash::{Hash, Hasher};

/// How long the caret shows, then hides, in each cycle, in seconds of the host clock.
pub(crate) const HALF: f64 = 0.5;
/// After this long without a change the caret stays on and stops waking the host.
pub(crate) const IDLE: f64 = 60.0;

#[derive(Default)]
pub(crate) struct CaretBlink {
    /// The caret last painted: its field and edit state, hashed. None once a paint drew none.
    key: Option<u64>,
    /// When that caret last changed, on the runtime clock.
    since: f64,
    /// Whether the paint under way, or else the last one, drew a caret.
    painted: bool,
}

/// What a painted caret does this frame.
pub(crate) struct Phase {
    pub shown: bool,
    /// How long until the next on or off, in seconds of the host clock, when it still blinks.
    pub wake: Option<f64>,
}

impl CaretBlink {
    /// A paint starts. A caret the last paint didn't draw (its window wasn't key, its field lost
    /// focus, a range was selected) starts its cycle again, on, when it is next drawn.
    pub(crate) fn begin_paint(&mut self) {
        if !std::mem::take(&mut self.painted) {
            self.key = None;
        }
    }

    /// The phase at `now` of the caret painted for `field` with `edit`. `blinks` is false while
    /// the caret should hold still: the window hasn't said it is key, or motion is reduced.
    pub(crate) fn phase(&mut self, field: &str, edit: &crate::TextEdit, now: f64, blinks: bool) -> Phase {
        self.painted = true;
        let key = Some(caret_key(field, edit));
        if key != self.key {
            self.key = key;
            self.since = now;
        }
        if !blinks {
            self.since = now;
            return Phase { shown: true, wake: None };
        }
        phase_at(now - self.since)
    }
}

/// The phase `elapsed` seconds after the caret last changed.
pub(crate) fn phase_at(elapsed: f64) -> Phase {
    if elapsed >= IDLE {
        return Phase { shown: true, wake: None };
    }
    // A wake lands at its deadline give or take float error; count it as having arrived.
    let halves = ((elapsed + 1e-6) / HALF).floor();
    let next = ((halves + 1.0) * HALF).min(IDLE);
    Phase { shown: (halves as u64).is_multiple_of(2), wake: Some(next - elapsed) }
}

fn caret_key(field: &str, edit: &crate::TextEdit) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    field.hash(&mut h);
    (edit.anchor, edit.focus, edit.text.len()).hash(&mut h);
    edit.preedit().hash(&mut h);
    for (anchor, focus, _) in edit.secondary_carets() {
        (anchor, focus).hash(&mut h);
    }
    h.finish()
}

#[cfg(test)]
#[path = "caret_blink_tests.rs"]
mod tests;
