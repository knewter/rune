#![forbid(unsafe_code)]
use std::cell::Cell;

rune_core::tls::thread_local! {
    #[doc(hidden)]
    pub static SCROLL_WATCH_STATE: Cell<(bool, bool, f64)> = const { Cell::new((false, false, 0.0)) };
    #[doc(hidden)]
    pub static SCROLL_WATCH_KEPT: Cell<f32> = const { Cell::new(0.0) };
}

#[doc(hidden)]
pub fn scroll_watch_state() -> (bool, bool, f64) {
    SCROLL_WATCH_STATE.get()
}

/// Inside an [`El::on_scroll_offset`](crate::El::on_scroll_offset) callback: how far, in points,
/// the vertical offset moved since the callback was last told only to hold what was on screen
/// where it was: rows above the view measured or changed (a virtual list's anchor), or a keep
/// (`El::scroll_anchor`, `Tx::keep_on_screen`). The offset's change less this is how far
/// anything else moved it (a hand, its momentum, a glide), whatever heights the rows above and
/// below the view were measured at in the same frames.
#[doc(hidden)]
pub fn scroll_watch_kept() -> f32 {
    SCROLL_WATCH_KEPT.get()
}
