//! A coarse clock for the "fresh topic" colour. One tick is 250 ms. All ticks count from one
//! origin for the process, so a Clear does not change their meaning.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// Length of one tick.
pub const TICK: Duration = Duration::from_millis(250);

static ORIGIN: OnceLock<Instant> = OnceLock::new();

/// The tick of `now`: `floor(elapsed / 250 ms) + 1`. 0 means "never", so the first tick is 1.
/// The result saturates (a `u32` of ticks lasts 34 years).
pub fn tick_at(origin: Instant, now: Instant) -> u32 {
    let n = now.saturating_duration_since(origin).as_millis() / TICK.as_millis();
    u32::try_from(n).map_or(u32::MAX, |n| n.saturating_add(1))
}

/// The instant at which tick `t` begins: `origin + (t - 1) * 250 ms`. Tick 0 gives the origin.
pub fn tick_start_at(origin: Instant, t: u32) -> Instant {
    origin + TICK * t.saturating_sub(1)
}

#[cfg(test)]
thread_local! {
    /// A test moves the clock of its thread with this. Real time is not needed.
    static SKEW: std::cell::Cell<Duration> = const { std::cell::Cell::new(Duration::ZERO) };
}

/// Test only: the clock of this thread runs `by` ahead of the real clock.
#[cfg(test)]
pub fn set_test_skew(by: Duration) {
    SKEW.set(by);
}

fn clock() -> Instant {
    #[cfg(test)]
    {
        Instant::now() + SKEW.get()
    }
    #[cfg(not(test))]
    {
        Instant::now()
    }
}

/// The tick of the present time.
pub fn now_tick() -> u32 {
    tick_at(*ORIGIN.get_or_init(Instant::now), clock())
}

/// The instant at which tick `t` begins, on the process clock.
pub fn tick_start(t: u32) -> Instant {
    tick_start_at(*ORIGIN.get_or_init(Instant::now), t)
}

/// The number of ticks in `secs` seconds. 0 seconds give 0 (the colour is off).
pub fn secs_to_ticks(secs: u32) -> u32 {
    secs.saturating_mul(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ticks_follow_a_controlled_clock() {
        let o = Instant::now();
        let at = |ms: u64| tick_at(o, o + Duration::from_millis(ms));
        assert_eq!(at(0), 1);
        assert_eq!(at(249), 1);
        assert_eq!(at(250), 2);
        assert_eq!(at(1000), 5);
        // The boundary is exact: the start of tick d is the first instant that is tick d.
        for d in [1u32, 2, 5, 81] {
            let s = tick_start_at(o, d);
            assert_eq!(tick_at(o, s), d);
            assert_eq!(
                tick_at(o, s - Duration::from_nanos(1)),
                d.saturating_sub(1).max(1)
            );
        }
        // An instant before the origin is tick 1, never a wrap.
        assert_eq!(tick_at(o + Duration::from_secs(1), o), 1);
        assert_eq!(secs_to_ticks(20), 80);
    }
}
