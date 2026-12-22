//! A finger's swipe (`El::on_swipe`): a finger that leaves the slop sideways (over a vertical
//! viewport, twice as far across as along: `scroll/touch.rs`, `goes_across`), on nothing that
//! drags itself, in no text field and over no viewport that takes it (one with room to scroll
//! that way), is the swipe of the innermost element under it that hears one (a modal drawer's, a
//! gallery's). The
//! press it began is let go unclicked and the element hears `Phase::Down` where the finger
//! landed, `Move` as it goes and `Up` at the lift, with [`Drag::velocity`] for the fling (its
//! first component; the second is 0).
//! `touch_machine.rs` owns the finger's mode (`Mode::Swipe`); this finds the element, builds its
//! `Drag` events, and tells an element that asked ([`El::on_swipe_touch`](crate::El::on_swipe_touch))
//! when a finger lands in it and lifts without swiping.
use super::touch_machine::{TouchInput, step_touch};
use super::*;

/// What the finger down now is to the swipe it landed in.
#[derive(Default)]
#[doc(hidden)] pub enum SwipeTrack {
    /// Nothing under the finger hears it.
    #[default]
    None,
    /// The element at this path heard the finger land (`El::on_swipe_touch`), and hears it lift
    /// unless it swipes first.
    Touched(types::NodePath),
    /// The finger is the swipe of the element at `path`, pressed at `origin` and last at `pos`.
    Swiping { path: types::NodePath, origin: (f32, f32), pos: (f32, f32) },
}

impl RuntimeCore {
    /// The innermost live element with a swipe under (x, y).
    #[doc(hidden)] pub fn swipe_under(&self, x: f32, y: f32) -> Option<usize> {
        std::iter::successors(self.top_hit(x, y), |&i| self.tree.node(i).parent())
            .take_while(|&i| !self.subtree_exiting(i) && self.allowed(i))
            .find(|&i| self.tree.node(i).handlers.on_swipe.is_some())
    }

    /// Whether the held press is on a text field, whose text a sideways finger is over.
    fn press_in_field(&self) -> bool {
        self.pointer.press.path().and_then(|path| self.live_index(path)).is_some_and(|i| self.tree.node(i).input.is_some())
    }

    /// The element whose swipe a finger pressed at `origin` is, now that it left the slop by
    /// (dx, dy), holding the vertical viewport `vertical`: sideways (`goes_across`: twice as far
    /// across as along over a vertical viewport, so a diagonal there scrolls it), on nothing that
    /// drags itself, in no text field, where no sideways viewport takes it (`touch_across`: one at
    /// its end that way does not), and under an element that hears a swipe.
    #[doc(hidden)] pub fn swipe_target(&self, (x, y): (f32, f32), (dx, dy): (f32, f32), vertical: Option<NodeId>) -> Option<types::NodePath> {
        if !crate::runtime::scroll_touch::goes_across(dx, dy, vertical.is_some()) || self.press_drags() || self.press_in_field() { return None; }
        if self.touch_across((x, y), (dx, dy), vertical, false).is_some() { return None; }
        self.swipe_under(x, y).map(|i| self.tree.node(i).path.clone())
    }

    /// A finger landed at (x, y) and pressed what is there: the swipe around it that asked to
    /// hear a finger land (`El::on_swipe_touch`) hears it, unless what the finger pressed drags
    /// itself.
    #[doc(hidden)] pub fn swipe_touch_down(&mut self, x: f32, y: f32) {
        self.pointer.touch.swipe = SwipeTrack::None;
        if self.press_drags() { return; }
        let Some(i) = self.swipe_under(x, y).filter(|&i| self.tree.node(i).handlers.on_swipe_touch.is_some()) else { return };
        let path = self.tree.node(i).path.clone();
        self.frame.queue.push(Action::SwipeTouch(path.clone(), true));
        self.pointer.touch.swipe = SwipeTrack::Touched(path);
    }

    /// The finger became the swipe of the element at `path`: it hears `Phase::Down` where the
    /// finger pressed. A finger that swipes lifts as the swipe's `Up`, not as a touch that ended.
    #[doc(hidden)] pub fn begin_swipe(&mut self, path: types::NodePath, origin: (f32, f32)) {
        self.swipe_event(&path, Phase::Down, origin, origin, 0.0, false);
        self.pointer.touch.swipe = SwipeTrack::Swiping { path, origin, pos: origin };
    }

    /// Carries out `TouchEffect::Swipe`: the swipe's element hears the finger move or lift.
    #[doc(hidden)] pub fn queue_swipe(&mut self, phase: Phase, origin: (f32, f32), pos: (f32, f32), velocity: f32, cancelled: bool) {
        if !matches!(self.pointer.touch.swipe, SwipeTrack::Swiping { .. }) { return; }
        if phase == Phase::Up {
            let SwipeTrack::Swiping { path, .. } = std::mem::take(&mut self.pointer.touch.swipe) else { return };
            self.swipe_event(&path, Phase::Up, pos, origin, velocity, cancelled);
            return;
        }
        let SwipeTrack::Swiping { path, pos: last, .. } = &mut self.pointer.touch.swipe else { return };
        *last = pos;
        let path = path.clone();
        self.swipe_event(&path, phase, pos, origin, velocity, false);
    }

    /// Ends the finger's swipe without a throw (a second finger, Escape, the pointer taken away):
    /// its element hears a cancelled `Phase::Up` where the finger last was, and the finger does
    /// nothing more until it lifts. False when no swipe is held.
    #[doc(hidden)] pub fn cancel_swipe(&mut self) -> bool {
        if !matches!(self.pointer.touch.swipe, SwipeTrack::Swiping { .. }) { return false; }
        let SwipeTrack::Swiping { path, origin, pos } = std::mem::take(&mut self.pointer.touch.swipe) else { return false };
        let _ = step_touch(self.pointer.touch.state_mut(), TouchInput::CancelEdge);
        self.swipe_event(&path, Phase::Up, pos, origin, 0.0, true);
        true
    }

    /// No single finger is down any more: the element that heard one land hears it gone, unless
    /// it became the element's swipe.
    #[doc(hidden)] pub fn end_swipe_touch(&mut self) {
        if self.pointer.touch.single().is_some() { return; }
        if !matches!(self.pointer.touch.swipe, SwipeTrack::Touched(_)) { return; }
        if let SwipeTrack::Touched(path) = std::mem::take(&mut self.pointer.touch.swipe) {
            self.frame.queue.push(Action::SwipeTouch(path, false));
        }
    }

    /// Tell the swipe's element where the finger is. An element that left the tree hears nothing.
    fn swipe_event(&mut self, path: &str, phase: Phase, (x, y): (f32, f32), origin: (f32, f32), velocity: f32, cancelled: bool) {
        let Some(i) = self.live_index(path) else { return };
        let [sx, sy] = self.to_local(i, origin.0, origin.1);
        let mut d = self.down_drag(i, x, y, 1, true);
        d.phase = phase;
        d.start_x = sx;
        d.start_y = sy;
        d.dx = x - origin.0;
        d.dy = y - origin.1;
        // `Drag::velocity`: sideways only, 0 when the finger rested before lifting.
        d.velocity = [velocity, 0.0];
        d.cancelled = cancelled;
        self.frame.queue.push(Action::Swipe(self.tree.node(i).path.clone(), d));
    }
}
