//! What a finger shows under [`Runtime::set_phone_touch`](crate::Runtime::set_phone_touch), as
//! Android's and UIKit's views show it. A finger never hovers: nothing takes its hover look from
//! a touch. A finger that lands on a control inside something that may take the gesture from it
//! -- a viewport that scrolls, an element that swipes (`El::on_swipe`: a drawer, a gallery), or
//! one that drags (`El::on_drag`: a sheet, a swipeable row) -- shows the control pressed only
//! once it has rested there the tap timeout ([`TAP_TIMEOUT`], or the host's own:
//! [`Runtime::set_tap_timeout`](crate::Runtime::set_tap_timeout)), as Android's
//! `ViewConfiguration.getTapTimeout()` and UIKit's `delaysContentTouches` wait to see whether the
//! touch is a tap or a scroll. A finger that leaves the slop before then shows no press at all,
//! and one the scroll or swipe takes lets the press go unclicked, as it always has. A tap that
//! lifts before the timeout still presses and flashes the press as it lets go. Where nothing
//! above can take the gesture the press shows at once. The press itself (its handlers, a drag's
//! `Phase::Down`) is never delayed: only how it looks.
use super::touch_machine::TOUCH_SLOP;
use super::*;

/// How long (seconds) a finger rests on a control inside something that may take its gesture
/// before the control shows pressed: Android's `ViewConfiguration.TAP_TIMEOUT`.
pub(super) const TAP_TIMEOUT: f64 = 0.1;

/// Whether the finger's press shows yet.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::runtime) enum PressShow {
    /// Nothing is held back: the press shows as a pointer's does.
    #[default]
    Shown,
    /// Held back until `due` on the runtime clock, the finger still resting.
    Waiting { due: f64 },
    /// The finger left the slop before the tap timeout: its press never shows.
    Never,
}

impl PressShow {
    /// When a waiting press shows, for the runtime's wake.
    #[inline]
    pub(in crate::runtime) fn deadline(self) -> Option<f64> {
        match self {
            PressShow::Waiting { due } => Some(due),
            PressShow::Shown | PressShow::Never => None,
        }
    }
}

impl RuntimeCore {
    /// `Runtime::set_tap_timeout`.
    pub(crate) fn set_tap_timeout(&mut self, secs: f64) {
        self.pointer.touch.tap_timeout = secs.is_finite().then(|| secs.clamp(0.0, 0.5));
    }

    /// The tap timeout in force.
    pub(crate) fn tap_timeout(&self) -> f64 {
        self.pointer.touch.tap_timeout.unwrap_or(TAP_TIMEOUT)
    }

    /// `Runtime::set_touch_slop`.
    pub(crate) fn set_touch_slop(&mut self, points: f32) {
        self.pointer.touch.slop = points.is_finite().then(|| points.clamp(2.0, 48.0));
    }

    /// The touch slop in force.
    pub(crate) fn touch_slop(&self) -> f32 {
        self.pointer.touch.slop.unwrap_or(TOUCH_SLOP)
    }

    /// Whether the pointer is a phone's finger (down, pinching or lifting): its hover shows
    /// nothing.
    pub(in crate::runtime) fn finger_pointer(&self) -> bool {
        self.pointer.touch.phone && self.pointer.is_touch_input()
    }

    /// Whether the finger's press is held back from showing.
    pub(in crate::runtime) fn press_held_back(&self) -> bool {
        self.pointer.touch.press_show != PressShow::Shown
    }

    /// A finger pressed at (x, y), `scroll` the viewport it caught: hold the press's look back
    /// the tap timeout when something above what it pressed may take the gesture.
    pub(super) fn hold_back_press(&mut self, x: f32, y: f32, scroll: Option<NodeId>) {
        self.pointer.touch.press_show = PressShow::Shown;
        let Some(i) = self.pointer.press.path().and_then(|path| self.live_index(path)) else { return };
        if !self.gesture_above(i, x, y, scroll) { return; }
        let after = self.tap_timeout();
        if after <= 0.0 { return; }
        // `touch_press_deadline` wakes the runtime when it is due.
        self.pointer.touch.press_show = PressShow::Waiting { due: self.now_clock() + after };
    }

    /// Whether something above node `i` may take a finger's gesture at (x, y) from it.
    fn gesture_above(&self, i: usize, x: f32, y: f32, scroll: Option<NodeId>) -> bool {
        let sideways = self.scroll_at_axis(x, y, true).and_then(|id| self.scroll.scrolls.get(&id)).is_some_and(|st| st.x.max > 0.5);
        scroll.is_some() || sideways || self.swipe_under(x, y).is_some()
            || std::iter::successors(self.tree.nodes[i].parent(), |&p| self.tree.nodes[p].parent())
                .any(|p| self.tree.nodes[p].handlers.on_drag.is_some())
    }

    /// A frame, or the finger's next event, at or after the tap timeout, the finger still
    /// resting: the press shows.
    pub(in crate::runtime) fn fire_touch_press(&mut self) {
        let PressShow::Waiting { due } = self.pointer.touch.press_show else { return };
        if self.now_clock().max(self.clock) + 1e-6 < due { return; }
        self.pointer.touch.press_show = PressShow::Shown;
    }

    /// The finger left the slop: a press still held back never shows.
    pub(super) fn press_never_shows(&mut self) {
        if matches!(self.pointer.touch.press_show, PressShow::Waiting { .. }) {
            self.pointer.touch.press_show = PressShow::Never;
        }
    }

    /// A tap lifts before its press showed: the press flashes as it lets go, so the tap is seen.
    pub(super) fn flash_held_back_press(&mut self) {
        let was = std::mem::take(&mut self.pointer.touch.press_show);
        if !matches!(was, PressShow::Waiting { .. }) || !self.pointer.press_inside() { return; }
        let Some(i) = self.pointer.press.path().and_then(|path| self.live_index(path)) else { return };
        if self.tree.nodes[i].vis.tracks_press() && self.allowed(i) {
            self.scene.set(self.tree.nodes[i].id, P_PRESS, 1.0);
        }
    }
}

#[cfg(test)]
#[path = "../touch_press_tests.rs"]
mod tests;
