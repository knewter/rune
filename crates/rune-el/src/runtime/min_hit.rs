//! Whether anything on this thread ever asked for a grown hit box: `El::min_hit` notes it here,
//! below the runtime that looks for the boxes.
#![forbid(unsafe_code)]
use std::cell::Cell;

rune_core::tls::thread_local! {
    /// Set by `set_min_hit` or `El::min_hit`: until then no pointer event looks for a grown box.
    static MIN_HIT_USED: Cell<bool> = const { Cell::new(false) };
}

/// An element or the thread asked for a grown box: pointer events look for them from now on.
#[doc(hidden)]
pub fn note_min_hit_used() {
    MIN_HIT_USED.set(true);
}

/// Whether [`note_min_hit_used`] ran on this thread.
#[inline]
#[doc(hidden)]
pub fn min_hit_used() -> bool {
    MIN_HIT_USED.get()
}
