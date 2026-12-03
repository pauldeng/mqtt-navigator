//! The gate and the timer of the recency step of the Tree (plan 6.1, 6.3 and 6.5).
//!
//! A step is one rebuild walk of the rows. It runs in `render_tree`, and only if `step_ok` says
//! so. The merge reserves the time of the walk with the same `step_ok`, so a reserved step is the
//! step that runs. The timer is a one-shot task. It starts from an event (`order_dirty` became
//! true, or a gate changed) and ends when it fires. With no traffic there is no timer.

use std::time::{Duration, Instant};

use super::*;

/// No step for this long after the last key, click, wheel or trackpad scroll in the tree.
pub(super) const INPUT_HOLD: Duration = Duration::from_secs(1);
/// A press that GPUI never reports as released ends its hold after this time.
pub(super) const PRESS_FALLBACK: Duration = Duration::from_secs(30);
/// The least time between two steps with "Instant" (the stability rule of plan 2.1).
pub(super) const INSTANT_GAP: Duration = Duration::from_millis(250);

/// The inputs of the step gate.
#[derive(Clone, Copy, Debug)]
pub(super) struct Gate {
    pub tree_view: bool,
    pub paused: bool,
    pub visible: bool,
    /// A mouse button is down on the tree (or on its scroll bar).
    pub press: bool,
    /// The details sheet of the narrow window is open.
    pub sheet: bool,
    /// The end of the hold after the last input.
    pub input_until: Option<Instant>,
}

impl Gate {
    /// A hold is on: the user works with the tree, so the order must not change.
    pub fn held(&self, now: Instant) -> bool {
        self.press || self.sheet || self.input_until.is_some_and(|t| now < t)
    }

    /// The Tree is on screen and live. A hold can still be on.
    pub fn shown(&self) -> bool {
        self.tree_view && !self.paused && self.visible
    }
}

/// The one gate of a step. `due` is `None` when no step ran yet.
pub(super) fn step_ok(g: &Gate, now: Instant, due: Option<Instant>) -> bool {
    g.shown() && !g.held(now) && due.is_none_or(|d| now >= d)
}

/// The time between two steps for a `reorder_ms` setting. 0 is "Instant".
pub(super) fn interval(reorder_ms: u32) -> Duration {
    if reorder_ms == 0 {
        INSTANT_GAP
    } else {
        Duration::from_millis(u64::from(reorder_ms))
    }
}

/// The time of the next step: the last one plus the interval, or the cost limit if that is longer.
pub(super) fn step_due(
    last: Option<Instant>,
    interval: Duration,
    gap: Duration,
) -> Option<Instant> {
    last.map(|t| t + interval.max(gap))
}

/// When the timer fires: at the due time, but not inside the hold after the last input.
pub(super) fn fire_at(now: Instant, due: Option<Instant>, input_until: Option<Instant>) -> Instant {
    due.unwrap_or(now).max(input_until.unwrap_or(now))
}

fn button_bit(b: MouseButton) -> u8 {
    match b {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
        _ => 8,
    }
}

/// The step state of the view.
#[derive(Default)]
pub(super) struct StepState {
    /// The render that ran the last walk (a step or another rebuild).
    last: Option<Instant>,
    /// The task of the 30 s fallback. `Some`: a button is down.
    press: Option<Task<()>>,
    /// The buttons that went down in the tree (a bit for each `MouseButton`).
    buttons: u8,
    input_until: Option<Instant>,
    /// The one timer: the time it fires and its task.
    timer: Option<(Instant, Task<()>)>,
}

impl StepState {
    /// Drops the timer and the press (a new store, or a profile switch).
    pub fn reset(&mut self) {
        self.last = None;
        self.press = None;
        self.buttons = 0;
        self.timer = None;
    }

    #[cfg(all(test, feature = "broker-tests"))]
    pub fn timer_at(&self) -> Option<Instant> {
        self.timer.as_ref().map(|t| t.0)
    }

    #[cfg(all(test, feature = "broker-tests"))]
    pub fn last(&self) -> Option<Instant> {
        self.last
    }

    #[cfg(all(test, feature = "broker-tests"))]
    pub fn drop_timer(&mut self) {
        self.timer = None;
    }

    #[cfg(all(test, feature = "broker-tests"))]
    pub fn pressed(&self) -> bool {
        self.press.is_some()
    }
}

impl Navigator {
    fn step_gate(&self) -> Gate {
        Gate {
            tree_view: self.view == View::Tree,
            paused: self.store.is_paused(),
            visible: self.visible,
            press: self.step.press.is_some(),
            sheet: self.sheet_open,
            input_until: self.step.input_until,
        }
    }

    fn step_due_at(&self) -> Option<Instant> {
        step_due(
            self.step.last,
            interval(self.settings.ui.reorder_ms),
            self.store.step_gap(),
        )
    }

    /// The gate for a step now. The allocation (`walk_bound`) and the render (`publish_step`) both
    /// call it, so a reserved step is the step that runs.
    pub(super) fn step_ok(&self) -> bool {
        step_ok(&self.step_gate(), Instant::now(), self.step_due_at())
    }

    /// A render ran `publish_step`. A walk (a step or another rebuild) starts a new interval.
    /// `walks` is the walk count of the store right before the call. Only a walk that the call
    /// ran counts. A dirty order that the call cleared needs no timer.
    pub(super) fn step_published(&mut self, walks: u64) {
        if self.store.walks() != walks {
            self.step.last = Some(Instant::now());
        }
        if !self.store.order_dirty() {
            self.step.timer = None;
        }
    }

    /// A key, a click or a scroll in the tree holds the step for 1 s. A step that waits with no
    /// timer (it was kicked, and the input came before it ran) gets one. An existing timer stays:
    /// when it fires inside the new hold, it arms one task for the end.
    pub(super) fn hold_input(&mut self, cx: &mut Context<Self>) {
        if self.view == View::Tree {
            self.step.input_until = Some(Instant::now() + INPUT_HOLD);
            if self.step.timer.is_none() {
                self.step_arm(cx);
            }
        }
    }

    /// A mouse button went down on the tree or its scroll bar. The hold lasts to the release.
    /// One task ends it after 30 s, for a release that GPUI does not report.
    pub(super) fn hold_press(&mut self, button: MouseButton, cx: &mut Context<Self>) {
        self.step.buttons |= button_bit(button);
        self.hold_input(cx);
        self.step.timer = None;
        self.step.press = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PRESS_FALLBACK).await;
            this.update(cx, |v, cx| v.hold_release(cx)).ok();
        }));
    }

    /// A button went up. Only a button that went down in the tree counts: it extends the click
    /// hold, and the press hold ends when the last such button is up.
    pub(super) fn hold_up(&mut self, button: MouseButton, cx: &mut Context<Self>) {
        let bit = button_bit(button);
        if self.step.buttons & bit == 0 {
            return;
        }
        self.step.buttons &= !bit;
        self.hold_input(cx);
        if self.step.buttons == 0 {
            self.hold_release(cx);
        }
    }

    /// The button went up (also outside the tree), the capture was lost, the window lost the
    /// focus, or the mouse moved with no button down. The input hold of the last click stays
    /// for 1 s.
    pub(super) fn hold_release(&mut self, cx: &mut Context<Self>) {
        self.step.buttons = 0;
        if self.step.press.take().is_some() {
            self.step_arm(cx);
        }
    }

    /// Computes the timer again. Call it when `order_dirty` became true, or when a gate, the
    /// interval or the sort changed. A step that is due and not gated runs at once (a kick: the
    /// merge reserves the walk, and the next render runs it). A step in the future or inside a
    /// hold gets the one timer. A press or a sheet has no end time: its end calls this again.
    pub(super) fn step_arm(&mut self, cx: &mut Context<Self>) {
        let g = self.step_gate();
        let now = Instant::now();
        if !self.store.order_dirty() || !g.shown() || g.press || g.sheet {
            self.step.timer = None;
            return;
        }
        let at = fire_at(now, self.step_due_at(), self.step.input_until);
        if at <= now {
            self.step.timer = None;
            self.kick_work();
            return;
        }
        if self.step.timer.as_ref().is_some_and(|(t, _)| *t == at) {
            return;
        }
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(at - now).await;
            this.update(cx, |v, cx| {
                v.step.timer = None;
                // Inside a new hold this arms one task for its end.
                v.step_arm(cx);
            })
            .ok();
        });
        self.step.timer = Some((at, task));
    }
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: the gpui glob import brings its own `test` macro in the parent.
    use super::{Gate, INSTANT_GAP, fire_at, interval, step_due, step_ok};
    use std::time::{Duration, Instant};

    fn open_gate() -> Gate {
        Gate {
            tree_view: true,
            paused: false,
            visible: true,
            press: false,
            sheet: false,
            input_until: None,
        }
    }

    #[test]
    fn the_gate_needs_the_tree_live_visible_and_no_hold_and_a_due_step() {
        let now = Instant::now();
        let g = open_gate();
        assert!(step_ok(&g, now, None), "no step yet: due at once");
        assert!(step_ok(&g, now, Some(now)), "due now");
        assert!(!step_ok(&g, now, Some(now + Duration::from_millis(1))));
        for closed in [
            Gate {
                tree_view: false,
                ..g
            },
            Gate { paused: true, ..g },
            Gate {
                visible: false,
                ..g
            },
            Gate { press: true, ..g },
            Gate { sheet: true, ..g },
            Gate {
                input_until: Some(now + Duration::from_millis(1)),
                ..g
            },
        ] {
            assert!(!step_ok(&closed, now, None), "{closed:?}");
        }
        // The hold after an input ends at its time.
        let g = Gate {
            input_until: Some(now),
            ..g
        };
        assert!(step_ok(&g, now, None));
    }

    #[test]
    fn the_interval_is_250_ms_for_instant_and_the_cost_limit_can_make_it_longer() {
        assert_eq!(interval(0), INSTANT_GAP);
        assert_eq!(interval(2000), Duration::from_secs(2));
        let t = Instant::now();
        assert_eq!(step_due(None, interval(0), Duration::ZERO), None);
        assert_eq!(
            step_due(Some(t), interval(0), Duration::ZERO),
            Some(t + INSTANT_GAP)
        );
        // 50 times a 10 ms walk is 500 ms: longer than the 250 ms of Instant.
        let gap = Duration::from_millis(500);
        assert_eq!(step_due(Some(t), interval(0), gap), Some(t + gap));
        assert_eq!(
            step_due(Some(t), interval(2000), gap),
            Some(t + Duration::from_secs(2))
        );
    }

    #[test]
    fn the_timer_fires_at_the_later_of_the_due_time_and_the_end_of_the_input_hold() {
        let now = Instant::now();
        let (a, b) = (now + Duration::from_secs(1), now + Duration::from_secs(2));
        assert_eq!(fire_at(now, None, None), now);
        assert_eq!(fire_at(now, Some(a), None), a);
        assert_eq!(fire_at(now, Some(a), Some(b)), b);
        assert_eq!(fire_at(now, Some(b), Some(a)), b);
        assert_eq!(fire_at(now, None, Some(a)), a);
    }
}
