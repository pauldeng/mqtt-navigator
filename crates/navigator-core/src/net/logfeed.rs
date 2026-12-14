//! The feed from the net thread to the log writer (C3). The net thread has one switch and one
//! bounded queue. It never waits: a full queue drops the entry and counts it.
//!
//! Everything but the switch lives in one mutex, so the producer, the writer and the UI always
//! see one consistent state (the admission number moves together with the entry it numbers; the
//! pressure flag is never cleared from a stale level; a drop is never missed). The lock is held
//! for a few instructions only: never across I/O, a clone of a big payload or a blocking call
//! (`try_send` does not block).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use tokio::sync::mpsc;

use super::queue_cost;
use crate::model::Incoming;

/// Entries that the log queue holds.
pub const LOG_QUEUE_ENTRIES: usize = 8192;
/// Bytes ([`queue_cost`]) that the log queue holds.
pub const LOG_QUEUE_BYTES: usize = 32 * 1024 * 1024;

/// One queued message and its admission number.
#[derive(Debug)]
pub struct LogEntry {
    /// 1, 2, 3 ... Only an accepted entry gets a number.
    pub number: u64,
    pub msg: Incoming,
}

#[derive(Debug)]
struct FeedState {
    /// The number of the last accepted entry.
    admitted: u64,
    entries: usize,
    bytes: usize,
    drops: u64,
    /// True from 80 % full until the writer takes the queue below 50 %.
    pressure: bool,
    /// True: the next drop wakes the UI (so the first one does). A read of the drops re-arms it.
    drop_wake_armed: bool,
    /// Capacity 1: a wake-up that is waiting covers the next one.
    waker: Option<mpsc::Sender<()>>,
}

#[derive(Debug)]
struct Shared {
    /// The only atomic: the switch-off path of the net thread is one load.
    on: AtomicBool,
    state: Mutex<FeedState>,
    max_entries: usize,
    max_bytes: usize,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, FeedState> {
        // The critical sections cannot panic half way; a poisoned lock still holds good data.
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl FeedState {
    /// Counts a drop. True: the caller wakes the UI after it unlocks.
    fn drop_one(&mut self) -> bool {
        self.drops += 1;
        std::mem::replace(&mut self.drop_wake_armed, false)
    }
}

/// The net-thread side. Clone it to share the switch.
#[derive(Clone, Debug)]
pub struct LogFeed {
    shared: Arc<Shared>,
    tx: mpsc::Sender<LogEntry>,
}

/// The writer side. One thread reads it.
#[derive(Debug)]
pub struct LogRx {
    shared: Arc<Shared>,
    rx: mpsc::Receiver<LogEntry>,
}

impl LogFeed {
    /// Wakes the UI. Call it with the lock released.
    fn wake(&self) {
        let w = self.shared.lock().waker.clone();
        if let Some(w) = w {
            let _ = w.try_send(());
        }
    }

    /// A feed with the normal limits. The switch is off.
    pub fn new() -> (LogFeed, LogRx) {
        Self::with_limits(LOG_QUEUE_ENTRIES, LOG_QUEUE_BYTES)
    }

    pub fn with_limits(max_entries: usize, max_bytes: usize) -> (LogFeed, LogRx) {
        let (tx, rx) = mpsc::channel(max_entries.max(1));
        let shared = Arc::new(Shared {
            on: AtomicBool::new(false),
            state: Mutex::new(FeedState {
                admitted: 0,
                entries: 0,
                bytes: 0,
                drops: 0,
                pressure: false,
                drop_wake_armed: true,
                waker: None,
            }),
            max_entries,
            max_bytes,
        });
        (
            LogFeed {
                shared: shared.clone(),
                tx,
            },
            LogRx { shared, rx },
        )
    }

    pub fn set_on(&self, on: bool) {
        self.shared.on.store(on, Ordering::Release);
    }

    pub fn is_on(&self) -> bool {
        self.shared.on.load(Ordering::Acquire)
    }

    /// The number of the last accepted entry. The UI reads it as the boundary of a writer command
    /// (the same value as [`LogRx::admitted`]). An entry is readable only together with its number.
    pub fn admitted(&self) -> u64 {
        self.shared.lock().admitted
    }

    /// Runs `f` with the number of the last accepted entry while the feed lock is held, so no
    /// entry is admitted between the number and whatever `f` does with it. `f` sends the writer
    /// command with that boundary: it must not block (use `try_send`).
    pub fn at_boundary<R>(&self, f: impl FnOnce(u64) -> R) -> R {
        f(self.shared.lock().admitted)
    }

    /// Queues a copy of `msg` if the switch is on. `cost` is `queue_cost(msg)`. Never waits.
    /// Only the net thread calls it.
    pub(super) fn offer(&self, msg: &Incoming, cost: usize) {
        let s = &*self.shared;
        let msg = msg.clone();
        let (rejected, wake) = {
            let mut st = s.lock();
            if st.entries >= s.max_entries || st.bytes.saturating_add(cost) > s.max_bytes {
                (Some(msg), st.drop_one())
            } else {
                let number = st.admitted + 1;
                // Sent inside the lock: the number is published together with the entry.
                match self.tx.try_send(LogEntry { number, msg }) {
                    Err(e) => {
                        let (mpsc::error::TrySendError::Full(en)
                        | mpsc::error::TrySendError::Closed(en)) = e;
                        (Some(en.msg), st.drop_one())
                    }
                    Ok(()) => {
                        st.admitted = number;
                        st.entries += 1;
                        st.bytes += cost;
                        let up = !st.pressure && s.over(st.entries, st.bytes, 8);
                        st.pressure |= up;
                        (None, up)
                    }
                }
            }
        };
        drop(rejected);
        if wake {
            self.wake();
        }
    }

    /// Where the producer sends a wake-up when the queue is nearly full or drops its first entry
    /// since the last [`LogFeed::drops`]. Capacity 1: a wake-up that is waiting covers the next
    /// one. The producer never waits for it. A second call replaces the first.
    pub fn set_waker(&self, wake: mpsc::Sender<()>) {
        self.shared.lock().waker = Some(wake);
    }

    /// Entries that the net thread refused because the queue was full. The read re-arms the drop
    /// wake-up: the next drop wakes again.
    pub fn drops(&self) -> u64 {
        self.shared.lock().drops()
    }

    /// True from 80 % full until the writer sees the queue below 50 % (see [`LogRx::nearly_full`]).
    pub fn nearly_full(&self) -> bool {
        self.shared.lock().pressure
    }
}

impl FeedState {
    fn drops(&mut self) -> u64 {
        self.drop_wake_armed = true;
        self.drops
    }
}

impl Shared {
    /// True if the queue holds at least `tenths`/10 of a limit (8: 80 %).
    fn over(&self, entries: usize, bytes: usize, tenths: usize) -> bool {
        let (e, b, t) = (entries as u128, bytes as u128, tenths as u128);
        e * 10 >= self.max_entries as u128 * t || b * 10 >= self.max_bytes as u128 * t
    }
}

impl LogRx {
    /// Waits for the next entry. `None`: the feed is gone. Blocks the thread: call it from a
    /// std thread, not from async code.
    pub fn recv(&mut self) -> Option<LogEntry> {
        let entry = self.rx.blocking_recv()?;
        Some(self.took(entry))
    }

    /// Like [`LogRx::recv`], for a writer that waits on more than one source.
    pub async fn recv_async(&mut self) -> Option<LogEntry> {
        let entry = self.rx.recv().await?;
        Some(self.took(entry))
    }

    fn took(&self, entry: LogEntry) -> LogEntry {
        let s = &*self.shared;
        let cost = queue_cost(&entry.msg);
        let mut st = s.lock();
        st.entries -= 1;
        st.bytes -= cost;
        // Below 50 % on both limits.
        if st.pressure && !s.over(st.entries, st.bytes, 5) {
            st.pressure = false;
        }
        entry
    }

    /// Entries and bytes in the queue now.
    pub fn level(&self) -> (usize, usize) {
        let st = self.shared.lock();
        (st.entries, st.bytes)
    }

    /// The number of the last accepted entry. A command boundary.
    pub fn admitted(&self) -> u64 {
        self.shared.lock().admitted
    }

    /// Entries that the net thread refused because the queue was full. Re-arms the drop wake-up.
    pub fn drops(&self) -> u64 {
        self.shared.lock().drops()
    }

    /// True from 80 % full until the writer takes the queue below 50 %.
    pub fn nearly_full(&self) -> bool {
        self.shared.lock().pressure
    }
}

#[cfg(test)]
mod tests {
    use std::time::SystemTime;

    use bytes::Bytes;

    use super::*;
    use crate::model::{MsgProps, Qos};
    use crate::net::Protocol;

    fn msg(payload: usize) -> Incoming {
        Incoming {
            generation: 7,
            topic: Arc::from("a/b"),
            payload: Bytes::from(vec![0u8; payload]),
            qos: Qos::AtMostOnce,
            retain: false,
            props: MsgProps::default(),
            received_at: SystemTime::now(),
            protocol: Protocol::V5,
            seq: 0,
            fresh_tick: 0,
        }
    }

    fn offer(feed: &LogFeed, m: &Incoming) {
        feed.offer(m, queue_cost(m));
    }

    #[test]
    fn entry_limit_counts_drops_and_numbers_only_accepted() {
        let (feed, mut rx) = LogFeed::with_limits(3, usize::MAX / 8);
        let m = msg(1);
        for _ in 0..5 {
            offer(&feed, &m);
        }
        assert_eq!((rx.drops(), rx.admitted(), rx.level().0), (2, 3, 3));
        let numbers: Vec<u64> = (0..3).filter_map(|_| rx.recv()).map(|e| e.number).collect();
        assert_eq!(numbers, [1, 2, 3]);
        assert_eq!(rx.level(), (0, 0));
        offer(&feed, &m); // room again: the next number follows, no gap
        assert_eq!(
            rx.recv().map(|e| (e.number, e.msg.generation)),
            Some((4, 7))
        );
    }

    #[test]
    fn byte_limit_refuses_big_entries_but_not_small_ones() {
        let small = msg(1);
        let big = msg(1000);
        let (feed, rx) = LogFeed::with_limits(100, queue_cost(&small) + queue_cost(&big));
        offer(&feed, &small);
        offer(&feed, &big);
        offer(&feed, &small); // over the byte limit
        assert_eq!((rx.drops(), rx.admitted()), (1, 2));
        assert_eq!(rx.level().1, queue_cost(&small) + queue_cost(&big));
    }

    #[test]
    fn nearly_full_sets_at_80_percent_and_clears_below_50() {
        let (feed, mut rx) = LogFeed::with_limits(10, usize::MAX / 8);
        let m = msg(1);
        for _ in 0..7 {
            offer(&feed, &m);
        }
        assert!(!rx.nearly_full());
        offer(&feed, &m); // 8 of 10
        assert!(rx.nearly_full());
        for _ in 0..3 {
            rx.recv(); // 5 left: not below 50 %
        }
        assert!(rx.nearly_full());
        rx.recv(); // 4 left
        assert!(!rx.nearly_full());
    }

    #[test]
    fn nearly_full_by_bytes() {
        let m = msg(100);
        let cost = queue_cost(&m);
        let (feed, rx) = LogFeed::with_limits(1000, cost * 5);
        for _ in 0..3 {
            offer(&feed, &m);
        }
        assert!(!rx.nearly_full());
        offer(&feed, &m); // 4 of 5 costs
        assert!(rx.nearly_full());
    }

    #[test]
    fn wakes_once_on_pressure_and_once_per_read_on_drops() {
        let (feed, _rx) = LogFeed::with_limits(5, usize::MAX / 8);
        let (wake, mut woke) = mpsc::channel(1);
        feed.set_waker(wake);
        let m = msg(1);
        for _ in 0..3 {
            offer(&feed, &m);
        }
        assert!(woke.try_recv().is_err()); // 3 of 5
        offer(&feed, &m); // 4 of 5: the first crossing
        assert!(woke.try_recv().is_ok());
        offer(&feed, &m);
        assert!(woke.try_recv().is_err()); // the flag is already up
        offer(&feed, &m); // full: the first drop
        assert!(woke.try_recv().is_ok());
        offer(&feed, &m);
        assert!(woke.try_recv().is_err()); // no read yet
        assert_eq!(feed.drops(), 2); // the read re-arms
        offer(&feed, &m);
        assert!(woke.try_recv().is_ok());
        assert!(feed.nearly_full());
    }

    #[test]
    fn switch_is_off_by_default() {
        let (feed, rx) = LogFeed::new();
        assert!(!feed.is_on());
        feed.set_on(true);
        assert!(feed.is_on());
        assert_eq!((rx.admitted(), rx.drops(), rx.level()), (0, 0, (0, 0)));
    }
}
