//! Selecting text by touch where the app draws the selection's handles itself
//! ([`Runtime::set_phone_touch`](crate::Runtime::set_phone_touch)), as Android's text views do.
//! A finger held still on [`El::selectable`](crate::El::selectable) text or in a text field for
//! the long-press time (`Runtime::set_long_press_timeout`) selects the word under it instead of
//! pressing what it landed on, and moving it then extends the selection by words. The time is
//! counted from the touch on the host's clock by the hold timer in `touch.rs`, and is heard at
//! the finger's next event when no frame came in between. A finger that leaves the slop before
//! then pans or drags and never selects. Held still on anything else, it opens that element's
//! context menu (`El::on_secondary_press`), as a right-click does; with no menu there the press
//! stays, and lifting still clicks.
//!
//! With a selection made, a finger that lands on one of its ends -- where a view draws the
//! handles, under the first line box's start and the last's end
//! ([`Cx::selection_rects`](crate::Cx::selection_rects)) -- moves that end and leaves the other
//! where it is. The end moves through the runtime's one handle path (`selection/touch_ui.rs`,
//! the same a host with native handles drives), so it stops short of the other end and scrolls
//! its viewport at the edges. Copying is the view's: a toolbar of
//! [`El::keeps_text_selection`](crate::El::keeps_text_selection) controls over those boxes.
use super::touch_machine::Mode;
use super::*;
#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
use crate::runtime::selection::touch_ui::Handle;

/// How far (points) a handle reaches for a finger: Android's text views take one anywhere in a
/// target at least 48 dp square hanging from the point (`Editor.HandleView`, its `mMinSize`),
/// across the handle as drawn and the finger's width below it. A finger on the handle covers
/// it, so where the finger is reported lands as often under the drawn handle as on it, and
/// one that missed the handle would be a press on what is below: a sideways drag from there is
/// the page's swipe (a phone's drawer) or a pan, not the handle the person put their finger on.
/// The reach is that target -- half of this either side of the point, this far below it --
/// and a quarter of it above, over the end of the line it hangs from.
#[doc(hidden)] pub const HANDLE_REACH: f32 = 48.0;

/// What a long press selects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HoldTarget {
    /// The word under the finger in this text field.
    Field(usize),
    /// The word under the finger in this selectable text.
    Text(usize),
}

/// What a finger's long press does where it rests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum Hold {
    /// A secondary click there: the menu of what is under the finger.
    Menu,
    /// It selects the word under it, and its moves extend the selection.
    Select(HoldTarget),
    /// Nothing: the press stays, and lifting still clicks.
    Nothing,
}

impl RuntimeCore {
    /// `Runtime::set_long_press_timeout`: never under a tenth of a second or over five.
    #[doc(hidden)] pub fn set_long_press_timeout(&mut self, secs: f64) {
        self.set_touch_long_press(if secs.is_finite() { secs.clamp(0.1, 5.0) } else { 0.0 });
    }

    /// What the long press of the finger down now does. Without `Runtime::set_phone_touch` it is
    /// always the secondary click a browser's long press is.
    #[doc(hidden)] pub fn touch_hold_action(&self) -> Hold {
        if !self.phone_touch() { return Hold::Menu; }
        let Some(f) = self.pointer.touch.single() else { return Hold::Menu };
        // A bare window-drag region's long press is the window menu.
        if f.mode == Mode::WindowDragPending { return Hold::Menu; }
        let (x, y) = f.origin;
        if let Some(j) = self.touch_field_at(x, y) { return Hold::Select(HoldTarget::Field(j)); }
        if let Some(i) = self.selectable_at(x, y) {
            // A link's press stays a link's: lifting opens it.
            return if self.link_at(i, x, y).is_some() { Hold::Nothing } else { Hold::Select(HoldTarget::Text(i)) };
        }
        if self.hold_opens_menu(x, y) { Hold::Menu } else { Hold::Nothing }
    }

    /// The text field a finger at (x, y) is in, if a press there is the field's (its own box, or
    /// the padding of the `role("textbox")` wrapper around it) and it can be edited or read.
    fn touch_field_at(&self, x: f32, y: f32) -> Option<usize> {
        let j = self.primary_target(x, y).and_then(|t| self.textbox_input(t))?;
        let n = &self.tree.node(j);
        (!n.inert() && !self.node_disabled(j) && n.input.as_deref().is_some_and(|inp| inp.access.is_some())).then_some(j)
    }

    /// Whether what is under (x, y) asked for a menu of its own: an element's
    /// `El::on_secondary_press`, a link's `on_link_secondary`, or an `El::image_menu`.
    fn hold_opens_menu(&self, x: f32, y: f32) -> bool {
        let Some(i) = self.secondary_target_for(x, y, false).and_then(|path| self.live(path)) else { return false };
        self.tree.node(i).handlers.on_secondary_press.is_some()
            || matches!(self.secondary_link_kind_at(i, x, y), Some(capture::SecondaryLink::Explicit(_)))
            || (!self.node_disabled(i) && self.has_image_menu(i))
    }

}

#[cfg(any(feature = "text-selection", any(test, feature = "test-helpers")))]
impl RuntimeCore {
    /// The long press at `origin` selects: the press it began lets go unclicked (a drag it
    /// started hears a cancelled `Phase::Up`), and the word under the finger is selected, to be
    /// extended by words as the finger moves.
    #[doc(hidden)] pub fn touch_hold_select(&mut self, target: HoldTarget, (x, y): (f32, f32)) {
        if !self.cancel_drag() { self.drop_press(); }
        self.pointer.touch.select_grab = (0.0, 0.0);
        match target {
            // As a double click selects a word in a field: it takes focus and its drag extends.
            HoldTarget::Field(j) => self.input_long_press(j, (x, y)),
            HoldTarget::Text(i) => {
                let Some(at) = self.text_index_at(i, x, y) else { return };
                let (path, content) = (self.tree.node(i).path.to_string(), self.content_of(i).to_owned());
                let origin = self.unit_in(i, at, selectable::Unit::Word);
                self.edit.selectable.presses = Default::default();
                self.select_step(selectable::phase::Event::Press { path, content, unit: selectable::Unit::Word, origin });
            }
        }
    }

    /// A finger selecting moved to (x, y): the end it holds follows the point it holds it by,
    /// in a field or in selectable text.
    #[doc(hidden)] pub fn touch_select_move(&mut self, app: &mut dyn AppDriver, x: f32, y: f32) {
        let (gx, gy) = self.pointer.touch.select_grab;
        let (x, y) = (x - gx, y - gy);
        if self.edit.handle_drag.is_active() {
            let k = self.host.zoom.k;
            self.touch_handle_drag(app, x * k, y * k);
        } else if self.edit.input_click.dragging_path().is_some() {
            self.input_drag(x, y, true);
        } else {
            self.selection_drag(x, y);
        }
    }

    /// A finger selecting lifted or was taken: the selection stays and nothing is released or
    /// clicked. A field's press ends without its click count, so a tap next places a caret.
    #[doc(hidden)] pub fn touch_select_end(&mut self) {
        self.touch_handle_release();
        self.select_step(selectable::phase::Event::Release);
        if self.edit.input_click.end_press() { self.edit.input_click.clear_last(); }
        self.pointer.touch.select_grab = (0.0, 0.0);
    }

    /// Where the selection's handles hang from, in window points: under the start of its first
    /// line box and the end of its last. None with no selection or only a caret.
    #[doc(hidden)] pub fn selection_handles(&self) -> Option<[(f32, f32); 2]> {
        let boxes = self.selection_boxes();
        let (first, last) = (boxes.first()?, boxes.last()?);
        Some([(first[0], first[1] + first[3]), (last[0] + last[2], last[1] + last[3])])
    }

    /// A finger came down at (x, y): on a handle it takes that end of the selection, which then
    /// follows the finger while the other stays. True when it did, and nothing is pressed.
    #[doc(hidden)] pub fn take_selection_handle(&mut self, x: f32, y: f32) -> bool {
        let Some(handles) = self.selection_handles() else { return false };
        // A handle scrolled out of its viewport is not drawn, and takes no finger: a touch on
        // what is drawn there (a composer under the transcript) is that control's.
        let clip = self.selection_clip();
        let shown = |(hx, hy): (f32, f32)| clip.is_none_or(|c| hx >= c[0] - 0.5 && hx <= c[2] + 0.5 && hy >= c[1] - 0.5 && hy <= c[3] + 0.5);
        // Inside a handle's target, how far the finger is from the target's middle, so of two
        // targets that overlap (a short word's) the nearer handle takes it.
        let reach = |h: (f32, f32)| {
            let inside = shown(h)
                && (x - h.0).abs() <= HANDLE_REACH / 2.0
                && y >= h.1 - HANDLE_REACH / 4.0
                && y <= h.1 + HANDLE_REACH;
            if inside { (x - h.0).hypot(y - (h.1 + HANDLE_REACH / 2.0)) } else { f32::INFINITY }
        };
        let (start, end) = (reach(handles[0]), reach(handles[1]));
        if start.min(end).is_infinite() { return false; }
        let moving_start = start < end;
        // The finger holds the handle below the line it hangs from: the end it moves is where
        // the middle of that line would be, wherever the finger is (Android's handles keep the
        // finger the same way), so it never drops to the line under the finger.
        let boxes = self.selection_boxes();
        let line = if moving_start { boxes.first() } else { boxes.last() }.map_or(0.0, |b| b[3]);
        let (hx, hy) = handles[usize::from(!moving_start)];
        let (px, py) = (hx, hy - line / 2.0);
        let k = self.host.zoom.k;
        if !self.touch_handle_grab(if moving_start { Handle::Start } else { Handle::End }, px * k, py * k) { return false; }
        self.pointer.touch.select_grab = (x - px, y - py);
        true
    }
}

/// With no text selection built in, a long press selects nothing and no handle is drawn.
#[cfg(not(any(feature = "text-selection", any(test, feature = "test-helpers"))))]
impl RuntimeCore {
    pub(crate) fn touch_hold_select(&mut self, _target: HoldTarget, _at: (f32, f32)) {
        if !self.cancel_drag() { self.drop_press(); }
    }
    pub(crate) fn touch_select_move(&mut self, _app: &mut dyn AppDriver, _x: f32, _y: f32) {}
    pub(crate) fn touch_select_end(&mut self) {}
    pub(crate) fn selection_handles(&self) -> Option<[(f32, f32); 2]> { None }
    pub(crate) fn take_selection_handle(&mut self, _x: f32, _y: f32) -> bool { false }
}
