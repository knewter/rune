/// One `Tx::scroll_into_view`, `Tx::scroll_center` or `Tx::scroll_center_highlight_*` request.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ScrollReveal {
    pub scope: Option<String>,
    pub key: String,
    /// Optional `TextHighlight` key resolved anywhere inside `key`'s subtree.
    pub highlight: Option<String>,
    /// Centre the target vertically rather than scroll it just into view.
    pub center: bool,
    /// Skip vertical scrolling when the target is already fully visible inside the viewport.
    pub unless_visible: bool,
    /// Glide there on the scroll spring rather than jump.
    pub animated: bool,
    /// Scroll each viewport around the target's own too, so it shows in the window: focus
    /// moved by a key, which may land in a dialog's body that scrolls inside a dialog layer
    /// that scrolls (a television's tall dialog).
    pub ancestors: bool,
}

impl ScrollReveal {
    pub fn into_view(scope: Option<String>, key: String) -> Self {
        ScrollReveal { scope, key, highlight: None, center: false, unless_visible: false, animated: false, ancestors: false }
    }

    /// [`Self::into_view`] for the element focus moved to, in every viewport around it.
    pub fn focused(path: String) -> Self {
        ScrollReveal { ancestors: true, ..Self::into_view(None, path) }
    }

    pub fn center(scope: Option<String>, key: String, animated: bool) -> Self {
        ScrollReveal { scope, key, highlight: None, center: true, unless_visible: false, animated, ancestors: false }
    }

    pub fn center_unless_visible(scope: Option<String>, key: String, animated: bool) -> Self {
        ScrollReveal { scope, key, highlight: None, center: true, unless_visible: true, animated, ancestors: false }
    }

    pub fn center_highlight(scope: Option<String>, row: String, highlight: String, animated: bool) -> Self {
        ScrollReveal { scope, key: row, highlight: Some(highlight), center: true, unless_visible: false, animated, ancestors: false }
    }

    pub fn center_highlight_unless_visible(scope: Option<String>, row: String, highlight: String, animated: bool) -> Self {
        ScrollReveal { scope, key: row, highlight: Some(highlight), center: true, unless_visible: true, animated, ancestors: false }
    }
}
