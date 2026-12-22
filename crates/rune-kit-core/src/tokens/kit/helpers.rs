//! [`Kit`]'s paint helpers: hover and press overlays, focus rings, disabled dimming,
//! elevation, and colours as painted over a backdrop.

use super::*;

impl Kit {
    /// The default 12/24-hour clock cycle for time controls built with this kit
    /// ([`TimeField`](crate::TimeField), [`DateTimeField`](crate::DateTimeField),
    /// [`TimeWheel`](crate::TimeWheel)) when they do not set an explicit `.hour_cycle(...)`.
    ///
    /// Follows [`rune::Cx::system_hour_cycle`] automatically when obtained through
    /// [`KitCx::kit`](crate::KitCx::kit), or defaults to [`HourCycle::H24`](crate::HourCycle::H24)
    /// on a standalone [`Kit::neutral`].
    #[inline]
    pub fn hour_cycle(&self) -> crate::HourCycle {
        self.metrics.hour_cycle.unwrap_or_default()
    }

    /// Returns a copy of this kit whose default clock cycle for time controls is `cycle`.
    pub fn with_hour_cycle(&self, cycle: crate::HourCycle) -> Kit {
        let mut k = self.clone();
        k.metrics.hour_cycle = Some(cycle);
        k
    }

    /// Whether controls built with this kit expand their hit targets to at least 44 pt for coarse
    /// touch input.
    ///
    /// Follows [`rune::Cx::touch_controls`] automatically when obtained through
    /// [`KitCx::kit`](crate::KitCx::kit), or defaults to `false` on a standalone [`Kit::neutral`].
    #[inline]
    pub fn touch_controls(&self) -> bool {
        self.metrics.touch_controls.unwrap_or(false)
    }

    /// Returns a copy of this kit with touch-sized control targets explicitly enabled or disabled.
    pub fn with_touch_controls(&self, touch: bool) -> Kit {
        let mut k = self.clone();
        k.metrics.touch_controls = Some(touch);
        k
    }

    /// Clamps `points` up to [`TOUCH_TARGET_MIN`](crate::tokens::metrics::TOUCH_TARGET_MIN) when
    /// [`Self::touch_controls`] is active, leaving `points` unchanged otherwise.
    #[inline]
    pub(crate) fn touch_floor(&self, points: f32) -> f32 {
        if self.touch_controls() { points.max(crate::tokens::metrics::TOUCH_TARGET_MIN) } else { points }
    }

    /// Whether form controls whose built-in default width is 280 pt
    /// ([`TextInput`](crate::TextInput), [`TextArea`](crate::TextArea),
    /// [`Select`](crate::Select) with [`SelectAppearance::Field`](crate::SelectAppearance::Field),
    /// and [`Combobox`](crate::Combobox)) fill their parent width when no explicit `.width(...)`
    /// is set on the control.
    ///
    /// Off (`false`) by default so standalone fields keep their 280 pt width. Use
    /// [`Self::with_fill_fields`] to enable it for a form or app-wide.
    #[inline]
    pub fn fill_fields(&self) -> bool {
        self.metrics.fill_fields
    }

    /// Returns a copy of this kit whose 280 pt-default form controls
    /// ([`TextInput`](crate::TextInput), [`TextArea`](crate::TextArea),
    /// [`Select`](crate::Select) with [`SelectAppearance::Field`](crate::SelectAppearance::Field),
    /// and [`Combobox`](crate::Combobox)) default to filling their parent's width when `fill` is
    /// `true`.
    ///
    /// An explicit per-control `.width(...)` still overrides this default, while
    /// [`SelectAppearance::Inline`](crate::SelectAppearance::Inline) and compact typed fields
    /// ([`NumberField`](crate::NumberField), [`DateField`](crate::DateField),
    /// [`TimeField`](crate::TimeField), [`DateTimeField`](crate::DateTimeField)) keep their own
    /// default sizing.
    pub fn with_fill_fields(&self, fill: bool) -> Kit {
        let mut k = self.clone();
        k.metrics.fill_fields = fill;
        k
    }

    /// Resolves `role` to its override in [`Kit::roles`] when set, or its default [`Palette`]
    /// token in [`Kit::c`] otherwise.
    pub fn role_color(&self, role: TextRole) -> Color {
        self.roles.resolve(role, &self.c)
    }

    /// Gives `e` the kit's hover and press look: `c.hover` under the pointer, and `c.pressed`
    /// in its place while held, as the kit's own rows and buttons show them. `e` still needs a
    /// handler (or `.hit()`) to be hit.
    pub fn interactive(&self, e: El) -> El {
        self.interactive_with(e, self.c.hover, self.c.pressed)
    }

    /// [`Self::interactive`] with other overlays, e.g. `c.contrast_hover` and
    /// `c.contrast_pressed` on a contrast fill. `pressed` replaces `hover` while held rather
    /// than stacking on it.
    pub fn interactive_with(&self, e: El, hover: Color, pressed: Color) -> El {
        self.apply_interaction_motion(e.hover(hover).press(crate::press_over(hover, pressed)))
    }

    /// Applies [`Motion::hover`] as a token default unless `e` already carries an explicit
    /// [`El::hover_motion`].
    pub fn apply_hover_motion(&self, e: El) -> El {
        match self.motion.hover {
            Some((enter, exit)) => e.token_hover_motion(enter, exit),
            None => e,
        }
    }

    /// Applies [`Motion::press`] as a token default unless `e` already carries an explicit
    /// [`El::press_motion`].
    pub fn apply_press_motion(&self, e: El) -> El {
        match self.motion.press {
            Some((down, up)) => e.token_press_motion(down, up),
            None => e,
        }
    }

    /// Applies [`Motion::hover`] and [`Motion::press`] as token defaults where not already set on `e`.
    pub fn apply_interaction_motion(&self, e: El) -> El {
        self.apply_press_motion(self.apply_hover_motion(e))
    }

    /// Paints `base` or its forced `State::Hover`/`State::Pressed` composite (`crate::over`),
    /// and wires live hover/press overlays when `state == State::Rest && interactive`.
    pub fn surface_state(
        &self,
        e: El,
        state: crate::State,
        base: Color,
        hover: Color,
        pressed: Color,
        interactive: bool,
    ) -> El {
        let fill = match state {
            crate::State::Hover => crate::over(hover, base),
            crate::State::Pressed => crate::over(pressed, base),
            _ => base,
        };
        let e = e.fill(fill);
        if state == crate::State::Rest && interactive {
            self.interactive_with(e, hover, pressed)
        } else {
            e
        }
    }

    /// Paints `base` (or `hover` composited over `base` when `forced_hover`) and attaches a live
    /// `.hover(hover)` overlay when `live_hover` is true.
    pub fn hover_surface(
        &self,
        e: El,
        base: Color,
        hover: Color,
        forced_hover: bool,
        live_hover: bool,
    ) -> El {
        let e = e.fill(if forced_hover { crate::over(hover, base) } else { base });
        if live_hover { self.apply_hover_motion(e.hover(hover)) } else { e }
    }

    /// Transparent-base interactive state (inline triggers, segments): paints `c.hover` when
    /// `forced_hover`, `c.pressed` when `state == State::Pressed`, or wires live hover/press
    /// overlays when `live` is true.
    pub fn overlay_state(&self, e: El, state: crate::State, forced_hover: bool, live: bool) -> El {
        if forced_hover {
            e.fill(self.c.hover)
        } else if state == crate::State::Pressed {
            e.fill(self.c.pressed)
        } else if live {
            self.interactive(e)
        } else {
            e
        }
    }

    /// Attaches the kit's keyboard focus ring (`c.border_focus`) with exact `width` and `offset`.
    /// The kit's own controls pass `focus_inset` (or [`FocusRingMetrics`](crate::FocusRingMetrics),
    /// inset by default): a ring drawn inside the control's own edge, since one that stood outside
    /// it was cut off by the first parent that clips (a scroll view, a card, a sheet) and painted
    /// over by the next sibling in a tight list.
    pub fn focus_ring(&self, e: El, width: f32, offset: f32) -> El {
        e.focus_ring(width, offset, self.c.border_focus)
    }

    /// A small filled control (a switch's track, a checkbox's box, a radio's circle) in a clear
    /// frame `RING_ROOM` points wider on every side, which draws the kit's ring inside its own
    /// edge. The ring then stands apart from the control with a gap, as an outset ring would,
    /// where it reads against any fill (an on switch's track among them) and no child covers it,
    /// yet lies within the control's bounds, so nothing that clips around the control cuts it.
    /// `radius` is the control's corner radius. The ring is as wide as the theme's
    /// [`FocusRingMetrics`](crate::FocusRingMetrics) say (2 by default).
    pub(crate) fn ring_frame(&self, control: El, radius: f32, forced: bool) -> El {
        ring_frame(control, radius, self.focus_ring_metrics().width, self.c.border_focus, forced)
    }

    /// Attaches the kit's keyboard focus ring and paints the matching forced outline when
    /// `forced` is true (e.g. `State::Focus`).
    pub fn focus_ring_state(&self, e: El, width: f32, offset: f32, forced: bool) -> El {
        let e = self.focus_ring(e, width, offset);
        if forced { e.outline(width, offset, self.c.border_focus) } else { e }
    }

    /// `control`, at least [`Kit::touch_target`] on each side.
    pub fn reach(&self, control: El) -> El {
        at_least(control, self.touch_target)
    }

    /// `control` drawn its own size and reached in a box at least [`Kit::touch_target`] on each
    /// side (`El::min_hit`): a compact chip a finger still finds.
    pub fn finger(&self, control: El) -> El {
        if self.touch_target > 0.0 { control.min_hit(self.touch_target) } else { control }
    }

    /// Dims a disabled control at the kit's standard 50% layer opacity when `disabled` is true.
    pub fn disabled_dim(&self, e: El, disabled: bool) -> El {
        self.disabled_dim_alpha(e, disabled, 0.5)
    }

    /// Dims a disabled control at `alpha` layer opacity when `disabled` is true.
    pub fn disabled_dim_alpha(&self, e: El, disabled: bool, alpha: f32) -> El {
        if disabled { e.layer_opacity(alpha) } else { e }
    }

    /// Paints elevation layers on `e` as box shadows, e.g. `k.elevate(e, &k.elevation.floating)`.
    pub fn elevate(&self, e: El, layers: &[Shadow]) -> El {
        crate::shadows(self, e, layers)
    }

    /// `c` at opacity `a`, as the browser blends it: unchanged in a window that blends in sRGB,
    /// re-solved over `blend_over` in one that blends in linear light (`rune::theme::for_blend`).
    pub fn alpha(&self, c: Color, a: f32) -> Color {
        let ca = c.alpha(a);
        self.blend_over.map_or(ca, |bg| rune::theme::for_blend(ca, bg))
    }

    /// The caret of a field whose text is `ink`: [`Kit::caret`] where the theme sets one.
    pub fn caret_or(&self, ink: Color) -> Color {
        self.caret.unwrap_or(ink)
    }

    /// The text selection highlight of the kit's fields. Pass it to `El::selection_color` on
    /// `El::selectable` text so its selection looks the same.
    pub fn selection(&self) -> Color {
        self.alpha(self.c.text_accent, 0.3)
    }

    /// A straight-alpha colour as painted on `backdrop`: re-solved for that surface when the
    /// window blends in linear light, unchanged when it blends in sRGB.
    pub fn on(&self, c: Color, backdrop: Color) -> Color {
        if self.blend_over.is_none() {
            return c;
        }
        rune::theme::for_blend(c, backdrop)
    }

    /// `layers` as painted (back-to-front, reversing CSS `box-shadow` front-to-back order so the
    /// first CSS shadow paints on top): rings recoloured by [`Kit::ring`] when the theme sets it.
    pub fn shadow_layers<'a>(&'a self, layers: &'a [Shadow]) -> impl Iterator<Item = Shadow> + 'a {
        let ring = self.ring.map(|f| f(&self.c));
        layers.iter().rev().map(move |s| match ring {
            Some(color) if s.blur == 0.0 => Shadow { color, ..*s },
            _ => *s,
        })
    }

    /// White at opacity `a` painted on `backdrop`.
    pub fn light_on(&self, a: f32, backdrop: Color) -> Color {
        self.on(self.c.white.alpha(a), backdrop)
    }

    /// White at opacity `a` (the `alpha-light-*` ramp).
    pub fn light(&self, a: f32) -> Color {
        self.alpha(self.c.white, a)
    }

    /// Black at opacity `a` (the `alpha-dark-*` ramp).
    pub fn dark_a(&self, a: f32) -> Color {
        self.alpha(self.c.black, a)
    }

    /// Wraps `viewport` (an [`El::scroll`](rune::El::scroll) element) with a vertical scroll bar
    /// over its right edge that follows the system "Show scroll bars" preference and rides scroll
    /// offsets through live values with zero view rebuilds per scroll frame.
    #[track_caller]
    pub fn scroll_bar(&self, viewport: El) -> El {
        crate::scroll_bar::wrap(crate::ScrollBarStyle::from_kit(self), viewport, std::panic::Location::caller())
    }
}
