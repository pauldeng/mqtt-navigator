//! The time plan of one merge allocation: how long the merge takes messages from the net queue,
//! and how long `TopicStore::work` runs after it. The functions here do not use gpui, so the
//! tests can run them with a real store.

use std::time::{Duration, Instant};

use navigator_core::Incoming;
use navigator_core::store::TopicStore;

/// Most merge work on the UI thread in one allocation.
const FRAME_BUDGET: Duration = Duration::from_millis(4);
/// What the merge leaves unused at the end of the allocation. One `work` round that starts before
/// its deadline can end after it, and the anchor and the counters need time too.
const HEADROOM: Duration = Duration::from_micros(750);
/// The end of the maintenance, counted from the start of the allocation.
const WORK_END: Duration = FRAME_BUDGET.saturating_sub(HEADROOM);
/// Part of the allocation that the merge leaves for maintenance while the store has work.
const WORK_RESERVE: Duration = Duration::from_millis(1);
/// Backlog mode starts when the net queue holds more than this many messages ...
const ENTER_MSGS: u64 = 1024;
/// ... or more than this many bytes.
const ENTER_BYTES: usize = 4 * 1024 * 1024;
/// Backlog mode ends when the queue holds fewer messages than this, and fewer bytes than
/// `LEAVE_BYTES`. The gap to `ENTER_*` stops a flip-flop.
const LEAVE_MSGS: u64 = 256;
const LEAVE_BYTES: usize = 1024 * 1024;
/// Ingest time in backlog mode, and when the store is above its budget (eviction is due).
const BACKLOG_INGEST: Duration = Duration::from_micros(2500);
const BACKLOG_INGEST_OVER_BUDGET: Duration = Duration::from_micros(1500);

/// Backlog mode: the net queue is deep, so the merge runs one allocation in every display frame
/// and does not wait for the coalesce time.
#[derive(Debug, Default)]
pub struct Backlog {
    on: bool,
}

impl Backlog {
    /// Updates the mode from the queue (messages and bytes) and returns it.
    pub fn update(&mut self, msgs: u64, bytes: usize) -> bool {
        if self.on {
            if msgs < LEAVE_MSGS && bytes < LEAVE_BYTES {
                self.on = false;
            }
        } else if msgs > ENTER_MSGS || bytes > ENTER_BYTES {
            self.on = true;
        }
        self.on
    }

    pub fn on(&self) -> bool {
        self.on
    }
}

/// Deadlines of one allocation, counted from its start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// The merge takes no new message after this time.
    pub ingest: Duration,
    /// `TopicStore::work` stops after this time (it always runs one round).
    pub work: Duration,
}

/// The plan of the next allocation. The merge never ingests up to the end of the allocation, so
/// a round of maintenance that starts during the ingest still ends inside `FRAME_BUDGET`.
///
/// Backlog mode ingests 2.5 ms. Above the store budget it ingests 1.5 ms, so that eviction gets
/// the rest. Outside backlog mode the merge ingests 3.25 ms, or 3 ms while the store has work.
pub fn plan(has_work: bool, backlog: bool, over_budget: bool) -> Plan {
    let ingest = match (backlog, over_budget) {
        (true, true) => BACKLOG_INGEST_OVER_BUDGET,
        (true, false) => BACKLOG_INGEST,
        (false, _) if has_work => FRAME_BUDGET - WORK_RESERVE,
        (false, _) => WORK_END,
    };
    Plan {
        ingest,
        work: WORK_END,
    }
}

/// True if a rebuild walk of this bound (see `TopicStore::walk_bound`) leaves the ingest of
/// this plan no time. The walk then gets its own frame: the merge skips this allocation and
/// waits for the next one.
pub fn walk_needs_frame(plan: Plan, bound: Duration) -> bool {
    bound >= plan.ingest
}

/// True if the next draw can run a waiting walk, so the merge reserves its time: the window is
/// visible and shows the Tree. Otherwise ingest must not wait for a draw.
///
/// A walk that got its one skip (`skipped`) is not wanted again: a draw that does not come
/// cannot hold the ingest for more than one allocation.
// ponytail: after the skip a stalled draw gets the walk in one long frame at its next render.
pub fn walk_wanted(visible: bool, tree_view: bool, skipped: bool) -> bool {
    visible && tree_view && !skipped
}

/// The plan with the time of a walk that the next render does kept free: the merge ingests and
/// works for a shorter time by `bound`. Use it only when `walk_needs_frame` is false.
pub fn reserve_walk(plan: Plan, bound: Duration) -> Plan {
    Plan {
        ingest: plan.ingest.saturating_sub(bound),
        work: plan.work.saturating_sub(bound),
    }
}

/// The most time that a merge reserves for a removal pass of the next draw (see
/// `TopicStore::sweep_bound`). The pass is much cheaper than a walk of the same nodes.
// ponytail: ceilings. A larger pass can overrun the frame (slice the pass if it matters). A node
// watermark that an insert crosses inside one allocation evicts rows that the merge did not
// reserve for (defer the node eviction if it matters).
const SWEEP_MAX: Duration = Duration::from_micros(1600);

/// The plan with the time of a possible removal pass kept free (at most `SWEEP_MAX`).
/// It leaves at least half of the ingest time, so no plan becomes a maintenance-only frame.
pub fn reserve_sweep(plan: Plan, bound: Duration) -> Plan {
    reserve_walk(plan, bound.min(SWEEP_MAX).min(plan.ingest / 2))
}

/// The message that starts the next allocation. `None`: the net queue or the kick channel is
/// closed and the loop must end. `Some(None)`: a kick, no message.
///
/// While `pending` (the store has work) it does not wait: it takes a message if there is one.
/// Otherwise it parks on the queue and on the kick channel. There is no timer, so an idle loop
/// never wakes.
pub async fn next_first(
    rx: &mut tokio::sync::mpsc::Receiver<Incoming>,
    kick: &mut tokio::sync::mpsc::Receiver<()>,
    pending: bool,
) -> Option<Option<Incoming>> {
    if pending {
        return Some(rx.try_recv().ok());
    }
    tokio::select! {
        m = rx.recv() => m.map(Some),
        k = kick.recv() => k.map(|()| None),
    }
}

/// The next message of an allocation: the held one first, then the queue. A held message is
/// older than every queued one.
pub fn next_message(
    held: &mut Option<Incoming>,
    rx: &mut tokio::sync::mpsc::Receiver<Incoming>,
) -> Option<Incoming> {
    held.take().or_else(|| rx.try_recv().ok())
}

/// Where the time of one allocation went.
#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    /// Messages that `pull` handled, and the time they took.
    pub messages: u32,
    pub ingest: Duration,
    /// Time of `TopicStore::work`.
    pub work: Duration,
}

/// Runs one allocation. `pull` takes one message from the queue and handles it. It returns false
/// when the queue is empty. It runs once also with an empty queue: the caller may hold a message
/// already. A plan with no ingest time (or no work time) starts no ingest (or no work), so the
/// caller keeps its message.
pub fn run(
    store: &mut TopicStore,
    start: Instant,
    plan: Plan,
    mut pull: impl FnMut(&mut TopicStore) -> bool,
) -> Timing {
    let ingest_end = start + plan.ingest;
    let mut t = Timing::default();
    store.begin_batch();
    // No ingest time: the allocation is for a reserved walk. Nothing starts.
    while !plan.ingest.is_zero() && pull(store) {
        t.messages += 1;
        if Instant::now() >= ingest_end {
            break;
        }
    }
    let work_start = Instant::now();
    t.ingest = work_start - start;
    if !plan.work.is_zero() && store.has_work() {
        store.work(start + plan.work);
        t.work = work_start.elapsed();
    }
    t
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::SystemTime;

    use bytes::Bytes;
    use navigator_core::model::{MsgProps, Qos};
    use navigator_core::net::Protocol;
    use navigator_core::store::{Limits, ListFilter, TreeFilter};

    use super::*;

    pub fn msg(topic: String, payload: Bytes) -> Incoming {
        Incoming {
            generation: 1,
            topic: Arc::from(topic),
            payload,
            qos: Qos::AtMostOnce,
            retain: false,
            props: MsgProps::default(),
            received_at: SystemTime::now(),
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        }
    }

    #[test]
    fn the_plan_keeps_headroom_for_maintenance() {
        for (work, backlog, over) in [
            (false, false, false),
            (true, false, false),
            (true, true, false),
            (true, true, true),
        ] {
            let p = plan(work, backlog, over);
            assert!(p.ingest <= p.work, "{p:?}");
            assert!(p.work + HEADROOM <= FRAME_BUDGET, "{p:?}");
        }
        assert!(plan(true, false, false).ingest < plan(false, false, false).ingest);
    }

    #[test]
    fn a_walk_that_does_not_fit_gets_its_own_frame() {
        let ms = Duration::from_micros;
        let p = plan(true, false, false);
        // A walk bound of 1.25 ms fits: the merge gets that much less.
        assert!(!walk_needs_frame(p, ms(1250)));
        let r = reserve_walk(p, ms(1250));
        assert_eq!((r.ingest, r.work), (ms(1750), ms(2000)));
        // A bound above the allocation (3.25 ms) gives the walk its own frame.
        // The bound of the ingest time (3 ms here) leaves no ingest time: its own frame.
        assert!(!walk_needs_frame(p, ms(2999)));
        assert!(walk_needs_frame(p, ms(3000)));
        assert!(walk_needs_frame(p, ms(3250)));
        // The over-budget backlog plan has less ingest time.
        assert!(walk_needs_frame(plan(true, true, true), ms(1500)));
        // The reserve never goes below zero, and ingest stays within work.
        let r = reserve_walk(p, ms(3250));
        assert_eq!((r.ingest, r.work), (ms(0), ms(0)));
    }

    #[test]
    fn a_plan_with_no_time_starts_no_ingest_and_no_work() {
        let mut store = TopicStore::new(Limits::default());
        let zero = reserve_walk(plan(true, false, false), WORK_END);
        let mut pulled = 0;
        let t = run(&mut store, Instant::now(), zero, |_| {
            pulled += 1;
            true
        });
        assert_eq!((pulled, t.messages), (0, 0), "the held message stays");
        assert!(t.work.is_zero());
        // A sweep reserve is capped, so eviction pressure never takes the whole allocation.
        for (work, backlog, over) in [
            (false, false, false),
            (true, false, false),
            (true, true, false),
            (true, true, true),
        ] {
            let p = reserve_sweep(plan(work, backlog, over), Duration::from_secs(1));
            assert!(
                !p.ingest.is_zero() && !p.work.is_zero(),
                "{work} {backlog} {over}"
            );
        }
    }

    #[test]
    fn only_a_visible_tree_reserves_a_walk() {
        assert!(walk_wanted(true, true, false));
        assert!(!walk_wanted(false, true, false) && !walk_wanted(true, false, false));
        assert!(!walk_wanted(true, true, true), "one skip for each walk");
    }

    #[test]
    fn the_backlog_budget_is_split_as_planned() {
        let ms = Duration::from_micros;
        assert_eq!(plan(false, true, false).ingest, ms(2500));
        assert_eq!(plan(true, true, false).ingest, ms(2500));
        assert_eq!(plan(true, true, true).ingest, ms(1500));
        assert_eq!(plan(true, true, true).work, ms(3250));
        // Outside the backlog the old split stays: no wait until the store is over budget.
        assert_eq!(plan(false, false, true), plan(false, false, false));
        assert_eq!(HEADROOM, ms(750));
    }

    #[test]
    fn backlog_mode_has_hysteresis() {
        let mut b = Backlog::default();
        // Not above the thresholds: off.
        assert!(!b.update(1024, 4 * 1024 * 1024));
        // One message or one byte above: on.
        assert!(b.update(1025, 0));
        // Between the thresholds it stays on.
        assert!(b.update(300, 2 * 1024 * 1024));
        assert!(
            b.update(255, 1024 * 1024),
            "bytes at the limit are not below it"
        );
        assert!(b.update(256, 0), "messages at the limit are not below it");
        // Both below: off.
        assert!(!b.update(255, 1024 * 1024 - 1));
        // Between the thresholds it stays off.
        assert!(!b.update(1000, 3 * 1024 * 1024));
        // The byte threshold alone enters.
        assert!(b.update(10, 4 * 1024 * 1024 + 1));
        // The bytes alone keep the mode on.
        assert!(b.update(0, 1024 * 1024));
        assert!(!b.update(0, 1024 * 1024 - 1));
    }

    /// Counts wake-ups of a task.
    struct Wakes(std::sync::atomic::AtomicUsize);

    impl std::task::Wake for Wakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// The held message is older than the queue. An allocation that took the queue first would
    /// store the newer value first, and the older one would replace it.
    #[test]
    fn an_allocation_takes_the_held_message_before_the_queue() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        tx.try_send(msg("a".into(), Bytes::from_static(b"new")))
            .expect("room");
        let mut held = Some(msg("a".into(), Bytes::from_static(b"old")));
        let mut s = TopicStore::new(Limits::default());
        let mut order = Vec::new();
        run(&mut s, Instant::now(), plan(false, false, false), |_| {
            let Some(m) = next_message(&mut held, &mut rx) else {
                return false;
            };
            order.push(m.payload.clone());
            true
        });
        assert_eq!(
            order,
            [Bytes::from_static(b"old"), Bytes::from_static(b"new")]
        );
        assert!(held.is_none());
    }

    /// An allocation stops at its ingest deadline, also when the queue is not empty. The plan
    /// started in the past, so the deadline is over before the first message: the first message
    /// runs, and the allocation takes no second one. No real-clock margin is needed.
    #[test]
    fn an_allocation_stops_at_its_ingest_deadline() {
        let mut s = TopicStore::new(Limits::default());
        let p = plan(false, false, false);
        assert!(!p.ingest.is_zero());
        let start = Instant::now()
            .checked_sub(p.ingest + Duration::from_secs(1))
            .expect("clock is past the plan");
        let mut pulls = 0u32;
        let t = run(&mut s, start, p, |st| {
            pulls += 1;
            st.insert(msg(format!("stop/{pulls}"), Bytes::from_static(b"x")));
            // A queue of three: a run with no stop ends here and fails, it does not hang.
            pulls < 3
        });
        assert_eq!((pulls, t.messages), (1, 1));
    }

    /// An idle loop parks on the queue: it has no timer, and only a message or a kick wakes it.
    #[test]
    fn an_idle_loop_parks_until_an_event() {
        use std::future::Future;
        use std::sync::atomic::Ordering::SeqCst;
        use std::task::{Context, Poll};

        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        let (kick_tx, mut kick) = tokio::sync::mpsc::channel(1);
        let wakes = Arc::new(Wakes(Default::default()));
        let waker = std::task::Waker::from(wakes.clone());
        let mut cx = Context::from_waker(&waker);
        let mut fut = Box::pin(next_first(&mut rx, &mut kick, false));
        for _ in 0..3 {
            assert!(fut.as_mut().poll(&mut cx).is_pending());
        }
        assert_eq!(wakes.0.load(SeqCst), 0, "nothing woke the parked loop");
        kick_tx.try_send(()).expect("room");
        assert_eq!(wakes.0.load(SeqCst), 1, "a kick wakes it once");
        assert!(matches!(
            fut.as_mut().poll(&mut cx),
            Poll::Ready(Some(None))
        ));
        drop(fut);
        let mut fut = Box::pin(next_first(&mut rx, &mut kick, false));
        assert!(fut.as_mut().poll(&mut cx).is_pending());
        tx.try_send(msg("a/b".into(), Bytes::new())).expect("room");
        assert_eq!(wakes.0.load(SeqCst), 2, "a message wakes it once");
        assert!(matches!(
            fut.as_mut().poll(&mut cx),
            Poll::Ready(Some(Some(_)))
        ));
        drop(fut);
        // With pending work it does not park: no message gives `Some(None)` at once.
        let mut fut = Box::pin(next_first(&mut rx, &mut kick, true));
        assert!(matches!(
            fut.as_mut().poll(&mut cx),
            Poll::Ready(Some(None))
        ));
        drop(fut);
        // A closed queue ends the loop.
        drop(tx);
        let mut fut = std::pin::pin!(next_first(&mut rx, &mut kick, false));
        assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Ready(None)));
    }

    /// A large tree (more than 100k nodes), a tree filter, a list filter and a store at its
    /// memory budget: no allocation ends much after its plan. The clock is real, so the margin
    /// is generous (and larger in a debug build).
    #[test]
    #[ignore = "local tier: performance test on a real clock; a busy CI machine can stop the thread"]
    fn an_allocation_ends_near_its_plan_with_a_large_tree_and_filters() {
        let limits = Limits {
            budget: 24 * 1024 * 1024,
            node_budget: 256 * 1024 * 1024,
            ..Limits::default()
        };
        let mut s = TopicStore::new(limits);
        let payload = Bytes::from(vec![b'x'; 1000]);
        for i in 0..110_000u32 {
            s.insert(msg(
                format!("site{}/line{}/dev{i}", i % 10, (i / 10) % 100),
                payload.clone(),
            ));
        }
        s.set_list_filter(ListFilter {
            text: "xx".into(),
            ..ListFilter::default()
        });
        s.set_tree_filter(TreeFilter {
            text: "dev1".into(),
            ..TreeFilter::default()
        });
        let margin = if cfg!(debug_assertions) {
            Duration::from_millis(6)
        } else {
            Duration::from_micros(750)
        };
        let mut i = 0u32;
        let mut over = Vec::new();
        let mut plans = [
            plan(false, false, false),
            plan(true, false, false),
            plan(true, true, false),
            plan(true, true, true),
        ]
        .into_iter()
        .cycle();
        for _ in 0..400 {
            let p = plans.next().expect("cycle");
            let start = Instant::now();
            run(&mut s, start, p, |st| {
                i += 1;
                st.insert(msg(
                    format!("new{}/line{}/dev{i}", i % 7, i % 13),
                    payload.clone(),
                ));
                true
            });
            over.push(start.elapsed().saturating_sub(p.work));
        }
        over.sort();
        let (p95, p99, worst) = (
            over[over.len() * 95 / 100],
            over[over.len() * 99 / 100],
            over[over.len() - 1],
        );
        println!(
            "allocation overrun past the work deadline: p95 {p95:?}, p99 {p99:?}, worst {worst:?}"
        );
        // The OS can stop the test thread (parallel tests, a shared CI VM: on macOS, stops of
        // 18 to 41 ms in up to 2 % of the samples), so only the 95th percentile has a bound. A
        // plan that ignores its deadline overruns a quarter of the samples, so it still fails.
        assert!(p95 <= margin, "p95 {p95:?}");
        assert!(i > 0);
    }
}
