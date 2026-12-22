//! A quiet frame over a compositor's marked instances ([`quiet_frame_unchanged`]): an embedded
//! layer woken only by a timer presents nothing when the compositor says it would draw the same
//! ([`Compositor::redraws_same`]), and presents whenever it would not, whenever no compositor
//! answers, and whenever the instances or their marks changed.

use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

use super::quiet_frame_unchanged;
use crate::compose::{Compositor, Frame};
use crate::window::{Presented, PresentedSurface};
use crate::{Color, Cx, El, Env, ManualClock, Runtime, Tx, col, el};

const PERIOD: Duration = Duration::from_millis(250);

#[derive(Default)]
struct St {
    mark: u32,
    wide: f32,
}

fn view(s: &St, _: &mut Cx<St>) -> El {
    col().key("root").size(200.0, 120.0).child(
        el().key("effect")
            .size(s.wide, 40.0)
            .fill(Color::WHITE)
            .mark(s.mark),
    )
}

/// A shell's poll timer: wakes the layer every quarter second and changes nothing.
fn poll(_: &mut St, _: f64, tx: &mut Tx) -> bool {
    tx.wake_after(PERIOD);
    false
}

/// The compositor's answer, set by the test.
struct Answer(Rc<Cell<bool>>);

impl Compositor<St> for Answer {
    fn render(&mut self, f: &mut Frame<'_, St>) {
        f.draw_ui();
    }

    fn redraws_same(&self, _: &Runtime<St>) -> bool {
        self.0.get()
    }
}

fn config() -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 200,
        height: 120,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

/// `LayerHost`'s timer path without a surface: step, ask whether the frame is unchanged, and
/// otherwise present and record what was presented.
struct Layer {
    rt: Runtime<St>,
    compositor: Option<Answer>,
    same: Rc<Cell<bool>>,
    presented: Option<Presented>,
    config: rune_gpu::SurfaceConfiguration,
    presents: u32,
}

impl Layer {
    fn new(mark: u32, compositor: bool) -> Self {
        let mut rt = Runtime::new(
            St { mark, wide: 80.0 },
            view,
            (200.0, 120.0),
            Env::new(true, 1.0),
        );
        rt.frame
            .set_test_clock(ManualClock::new(1.0 / crate::frame::clock::RESUME_STEP));
        rt.poll = Some(poll);
        // As a layer with a compositor attached tracks them.
        rt.core_mut().track_marks = true;
        let same = Rc::new(Cell::new(true));
        let mut layer = Self {
            rt,
            compositor: compositor.then(|| Answer(Rc::clone(&same))),
            same,
            presented: None,
            config: config(),
            presents: 0,
        };
        assert!(layer.frame(false), "the first frame presents");
        layer
    }

    /// One frame; whether it presented. `quiet`: only a timer woke it.
    fn frame(&mut self, quiet: bool) -> bool {
        self.rt.frame.test_clock_mut().unwrap().step();
        let animating = self.rt.frame(crate::frame::clock::RESUME_STEP);
        let answer = self.compositor.as_ref().map(|c| c.redraws_same(&self.rt));
        if quiet
            && self.presented.as_ref().is_some_and(|p| {
                quiet_frame_unchanged(p, self.rt.core(), &self.config, animating, answer)
            })
        {
            return false;
        }
        // As `LayerHost::record_presented` records it.
        Presented::settle_with_policy(
            &mut self.presented,
            self.rt.core(),
            &self.config,
            PresentedSurface::default(),
            animating,
            None,
            true,
            false,
            false,
        );
        self.presents += 1;
        true
    }

    fn timer_wake(&mut self) -> bool {
        let due = self.rt.wake_deadline().expect("the poll timer is armed");
        let clock = self.rt.frame.test_clock_mut().unwrap();
        clock.seek(clock.now().max(due));
        self.frame(true)
    }

    /// Wakes until one presents nothing (a change may animate first); then whether two more
    /// present nothing either.
    fn settles(&mut self) -> bool {
        for _ in 0..240 {
            if !self.timer_wake() {
                return self.wakes(2) == 0;
            }
        }
        false
    }

    fn wakes(&mut self, n: u32) -> u32 {
        let before = self.presents;
        for _ in 0..n {
            self.timer_wake();
        }
        self.presents - before
    }
}

#[test]
fn a_marked_compositor_at_rest_woken_by_a_timer_presents_nothing() {
    let mut layer = Layer::new(7, true);
    assert!(
        layer.rt.core().paint.has_compositor_markers(),
        "the effect is marked"
    );
    assert!(
        Presented::is_valid(&layer.presented),
        "the first frame rests"
    );
    assert_eq!(
        layer.wakes(8),
        0,
        "a resting layer whose compositor would draw the same presents nothing on a timer"
    );
}

#[test]
fn a_marked_compositor_that_would_draw_differently_presents_on_each_wake() {
    let mut layer = Layer::new(7, true);
    layer.same.set(false);
    assert_eq!(
        layer.wakes(4),
        4,
        "each wake presents what the compositor draws anew"
    );
    // And rests again once it says it would draw the same.
    layer.same.set(true);
    assert_eq!(layer.wakes(4), 0, "and rests once it would not");
}

#[test]
fn a_marked_frame_with_no_compositor_answer_presents() {
    let mut layer = Layer::new(7, false);
    assert_eq!(
        layer.wakes(3),
        3,
        "marks with nothing to say what is drawn over them fail closed"
    );
}

#[test]
fn a_marked_compositor_that_would_draw_the_same_still_presents_changed_instances_or_marks() {
    let mut layer = Layer::new(7, true);
    assert_eq!(layer.wakes(2), 0);
    layer.rt.update(|s, _| s.wide = 120.0);
    assert!(layer.timer_wake(), "a changed instance presents");
    assert!(
        layer.settles(),
        "and the layer rests again once the change has played"
    );
    let instances = layer.rt.instances.clone();
    layer.rt.update(|s, _| s.mark = 9);
    assert!(
        layer.timer_wake(),
        "a changed mark over the same instances presents"
    );
    assert_eq!(
        bytemuck::cast_slice::<_, u8>(&layer.rt.instances),
        bytemuck::cast_slice::<_, u8>(&instances),
        "only the mark changed"
    );
    assert!(layer.settles(), "and rests after");
}

#[test]
fn an_unmarked_layer_rests_on_timer_wakes_as_before() {
    for compositor in [false, true] {
        let mut layer = Layer::new(0, compositor);
        assert!(!layer.rt.core().paint.has_compositor_markers());
        assert_eq!(layer.wakes(4), 0, "compositor {compositor}");
    }
}
