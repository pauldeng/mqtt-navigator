//! Scheduled publish ("Every"): the rules of the jobs. No gpui types here, so tests can run it.
//!
//! A job is a copy of a message and an interval. [`JobList`] holds the jobs and the publishes that
//! are in flight. The window gives it the time and the results (`ui/schedule.rs`).
//!
//! The rules (docs/plans/2026-11-27-clear-and-scheduled-publish.md, section 4.4):
//! - Due times are fixed to the start: `start + k * interval`. A late wake-up sends once, and
//!   only if it is at most [`GRACE`] late. It never sends a burst.
//! - A job has at most one publish in flight. All jobs together have at most
//!   [`MAX_IN_FLIGHT`], and at most [`qos1_cap`] of them use QoS 1.
//! - A result moves a publish from "in flight" to sent, rejected or skipped, exactly once. A
//!   connection change makes every publish in flight "unknown" (the broker may have it).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use navigator_core::Qos;
use navigator_core::net::{Outgoing, PublishResult};

use crate::composer::Draft;

/// The fastest job: 10 messages a second (the worst timer of the three systems, plan 4.7).
pub const MIN_INTERVAL: Duration = Duration::from_millis(100);
pub const MAX_INTERVAL: Duration = Duration::from_secs(24 * 3600);
pub const MAX_JOBS: usize = 16;
/// Scheduled publishes in flight, all jobs together. The command queue of the net thread has 64.
pub const MAX_IN_FLIGHT: usize = 16;
pub const MAX_STOP_AFTER: u32 = 1_000_000;
/// A due time that is later than this is skipped, not sent.
pub const GRACE: Duration = Duration::from_secs(2);
/// The scheduler wakes at most once in this time (20 wake-ups a second).
pub const WAKE_GAP: Duration = Duration::from_millis(50);
/// One wait is at most this long, so a timer under a dropped task ends soon.
pub const MAX_WAIT: Duration = Duration::from_secs(60);
/// The broker rejects this many publishes with no accepted publish between them: the job stops.
const REJECTS_TO_STOP: u32 = 3;
/// The most results that can still arrive for publishes that were in flight at a disconnect.
const MAX_UNKNOWN: usize = 256;
/// Largest encoded message (payload and properties) of one job, its draft text, and all jobs.
pub const MAX_MESSAGE_BYTES: usize = 256 * 1024;
pub const MAX_DRAFT_BYTES: usize = 512 * 1024;
pub const MAX_TOTAL_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unit {
    Ms,
    S,
    Min,
    H,
}

impl Unit {
    pub const ALL: [Unit; 4] = [Unit::Ms, Unit::S, Unit::Min, Unit::H];

    pub fn label(self) -> &'static str {
        match self {
            Unit::Ms => "ms",
            Unit::S => "s",
            Unit::Min => "min",
            Unit::H => "h",
        }
    }

    fn millis(self) -> u64 {
        match self {
            Unit::Ms => 1,
            Unit::S => 1000,
            Unit::Min => 60_000,
            Unit::H => 3_600_000,
        }
    }
}

/// The interval of the Schedule dialog. `Err` is the text for the user.
pub fn parse_interval(text: &str, unit: Unit) -> Result<Duration, &'static str> {
    let n: u64 = text.trim().parse().map_err(|_| "Type a whole number.")?;
    let ms = n.checked_mul(unit.millis()).ok_or("The maximum is 24 h.")?;
    let d = Duration::from_millis(ms);
    if d < MIN_INTERVAL {
        Err("The minimum is 100 ms (10 messages a second).")
    } else if d > MAX_INTERVAL {
        Err("The maximum is 24 h.")
    } else {
        Ok(d)
    }
}

/// "Stop after": empty means never.
pub fn parse_stop_after(text: &str) -> Result<Option<u32>, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    match text.parse::<u32>() {
        Ok(n) if (1..=MAX_STOP_AFTER).contains(&n) => Ok(Some(n)),
        _ => Err("Use a number from 1 to 1000000, or leave it empty."),
    }
}

/// The value and the unit of `d` in the largest unit that shows it exactly.
pub fn split_interval(d: Duration) -> (u64, Unit) {
    let ms = d.as_millis() as u64;
    let unit = Unit::ALL
        .into_iter()
        .rev()
        .find(|u| ms.is_multiple_of(u.millis()))
        .unwrap_or(Unit::Ms);
    (ms / unit.millis(), unit)
}

/// The interval as text: "100 ms", "5 s", "2 min", "1 h".
pub fn interval_text(d: Duration) -> String {
    let (n, unit) = split_interval(d);
    format!("{n} {}", unit.label())
}

/// The first time of the grid `start + k * interval` that is after `after`.
pub fn next_due(start: Instant, interval: Duration, after: Instant) -> Instant {
    let step = interval.as_nanos().max(1);
    let k = after.saturating_duration_since(start).as_nanos() / step + 1;
    start + Duration::from_nanos((step * k).min(u128::from(u64::MAX)) as u64)
}

/// A due time is sent only if it is at most [`GRACE`] late.
pub fn is_fresh(due: Instant, now: Instant) -> bool {
    now.saturating_duration_since(due) <= GRACE
}

/// How many QoS 1 publishes of the jobs can be in flight: at most half of the broker window, at
/// most 4, at least 1. `receive_max` is the Receive Maximum of the broker.
pub fn qos1_cap(receive_max: u16) -> usize {
    usize::from(receive_max / 2).clamp(1, 4)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    /// Only the user pauses a job.
    Paused,
    /// Not connected. The job goes on at the next connection.
    Waiting,
    /// A failure. The text is the reason.
    Stopped(String),
    /// The stop condition was met.
    Finished,
}

/// What the results say. A tick that no result has answered yet is in none of these.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    /// QoS 0: sent. QoS 1: acknowledged.
    pub sent: u64,
    /// The broker refused the message with a reason code.
    pub rejected: u64,
    /// Timed out or lost at a disconnect: the broker may have the message.
    pub unknown: u64,
    /// Not sent: the app refused it, or no tick could go out (limit, back-pressure, delay).
    pub skipped: u64,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: u64,
    /// The copy of the composer. "Open in composer" fills the composer from it.
    pub draft: Draft,
    /// The checked message that a tick sends (the `op_id` is set at each tick).
    pub out: Outgoing,
    pub interval: Duration,
    pub stop_after: Option<u32>,
    pub state: State,
    pub counts: Counts,
    /// A number that Start, Restart and Resume after Finished increase. A result changes only the
    /// counts of its own run.
    pub run: u64,
    start: Instant,
    /// The next due time. It is on the grid of `start`.
    pub next: Instant,
    rejects_in_row: u32,
    /// Bytes that the job holds (the draft and the encoded message).
    pub bytes: usize,
}

impl Job {
    /// Results that count toward "Stop after".
    fn done(&self) -> u64 {
        self.counts.sent + self.counts.rejected + self.counts.unknown
    }

    /// The due times from `next` up to `now`: they came while the connection was down.
    fn outage_ticks(&self, now: Instant) -> u64 {
        if self.next > now {
            return 0;
        }
        let step = self.interval.as_nanos().max(1);
        (now - self.next).as_nanos() as u64 / step as u64 + 1
    }

    fn is_open(&self) -> bool {
        matches!(
            self.state,
            State::Running | State::Waiting | State::Paused | State::Stopped(_)
        )
    }
}

/// A scheduled publish that has no result yet.
#[derive(Clone, Copy, Debug)]
struct Flight {
    job: u64,
    run: u64,
    qos: Qos,
    /// The connection changed: it counts as "unknown" and has no place in the limits. A late
    /// result still changes the counts, once.
    unknown: bool,
}

#[derive(Debug, Default)]
pub struct JobList {
    pub list: Vec<Job>,
    next_id: u64,
    flights: HashMap<u64, Flight>,
    /// The job that started the last wake-up: the next one starts with the job after it.
    last_start: Option<u64>,
    last_wake: Option<Instant>,
    /// The QoS 1 limit of the broker window (see [`qos1_cap`]). The window sets it.
    pub qos1_cap: usize,
    /// Changes when a row of the list must draw again (not for counts).
    pub rev: u64,
}

/// Why a tick did not go out. The job counts it as skipped.
pub struct Skip;

impl JobList {
    pub fn new() -> Self {
        Self {
            qos1_cap: 1,
            ..Self::default()
        }
    }

    pub fn get(&self, id: u64) -> Option<&Job> {
        self.list.iter().find(|j| j.id == id)
    }

    fn job_mut(&mut self, id: u64) -> Option<&mut Job> {
        self.list.iter_mut().find(|j| j.id == id)
    }

    /// Running or Waiting jobs (the status bar counts them).
    pub fn active(&self) -> usize {
        self.list
            .iter()
            .filter(|j| matches!(j.state, State::Running | State::Waiting))
            .count()
    }

    pub fn any_paused(&self) -> bool {
        self.list.iter().any(|j| j.state == State::Paused)
    }

    pub fn total_bytes(&self) -> usize {
        self.list.iter().map(|j| j.bytes).sum()
    }

    /// Adds a job that starts now. Its first tick is one interval later.
    pub fn add(
        &mut self,
        draft: Draft,
        out: Outgoing,
        interval: Duration,
        stop_after: Option<u32>,
        connected: bool,
        now: Instant,
    ) -> Result<u64, String> {
        if self.list.len() >= MAX_JOBS {
            return Err(format!("A connection can have {MAX_JOBS} scheduled jobs."));
        }
        let bytes = draft.size() + navigator_core::publish::encoded_size(&out);
        if self.total_bytes() + bytes > MAX_TOTAL_BYTES {
            return Err("The scheduled messages together are too large (4 MiB).".into());
        }
        self.next_id += 1;
        let id = self.next_id;
        self.list.push(Job {
            id,
            draft,
            out,
            interval,
            stop_after,
            state: if connected {
                State::Running
            } else {
                State::Waiting
            },
            counts: Counts::default(),
            run: 1,
            start: now,
            next: now + interval,
            rejects_in_row: 0,
            bytes,
        });
        self.rev += 1;
        Ok(id)
    }

    /// A new checked message for a job (the connection changed its protocol or its limits). `Err`
    /// is the reason: the jobs together would be too large, and the job does not change.
    pub fn set_out(&mut self, id: u64, out: Outgoing) -> Result<(), String> {
        let total = self.total_bytes();
        let Some(j) = self.job_mut(id) else {
            return Ok(());
        };
        let bytes = j.draft.size() + navigator_core::publish::encoded_size(&out);
        if total - j.bytes + bytes > MAX_TOTAL_BYTES {
            return Err("The scheduled messages together are too large (4 MiB).".into());
        }
        j.bytes = bytes;
        j.out = out;
        Ok(())
    }

    /// New interval and stop condition for a job. The grid starts again now.
    pub fn change(&mut self, id: u64, interval: Duration, stop_after: Option<u32>, now: Instant) {
        if let Some(j) = self.job_mut(id) {
            // The times of an outage that are missed so far stay counted (see `connection_changed`).
            if j.state == State::Waiting {
                j.counts.skipped += j.outage_ticks(now);
            }
            j.interval = interval;
            j.stop_after = stop_after;
            j.start = now;
            j.next = now + interval;
        }
        self.check_finish(id);
        self.rev += 1;
    }

    /// Removes a job. Its publishes in flight keep their places until a result comes.
    pub fn remove(&mut self, id: u64) {
        self.list.retain(|j| j.id != id);
        self.rev += 1;
    }

    pub fn remove_all(&mut self) {
        self.list.clear();
        self.rev += 1;
    }

    pub fn pause(&mut self, id: u64) {
        if let Some(j) = self.job_mut(id)
            && matches!(j.state, State::Running | State::Waiting)
        {
            j.state = State::Paused;
            self.rev += 1;
        }
    }

    /// Resume (Paused or Stopped) and Restart (Finished: the counts start again).
    pub fn resume(&mut self, id: u64, connected: bool, now: Instant) {
        let Some(j) = self.job_mut(id) else {
            return;
        };
        match j.state {
            State::Finished => {
                j.run += 1;
                j.counts = Counts::default();
                j.start = now;
                j.next = now + j.interval;
            }
            State::Paused | State::Stopped(_) => {
                j.next = next_due(j.start, j.interval, now);
            }
            _ => return,
        }
        j.rejects_in_row = 0;
        j.state = if connected {
            State::Running
        } else {
            State::Waiting
        };
        self.rev += 1;
    }

    pub fn pause_all(&mut self) {
        let ids: Vec<u64> = self.list.iter().map(|j| j.id).collect();
        ids.into_iter().for_each(|id| self.pause(id));
    }

    /// Resumes the paused jobs. Stopped and Finished jobs stay.
    pub fn resume_all(&mut self, connected: bool, now: Instant) {
        let ids: Vec<u64> = self
            .list
            .iter()
            .filter(|j| j.state == State::Paused)
            .map(|j| j.id)
            .collect();
        ids.into_iter()
            .for_each(|id| self.resume(id, connected, now));
    }

    /// The job cannot run: a failure with its reason. Finished and Stopped jobs do not change.
    pub fn stop(&mut self, id: u64, why: String) {
        if let Some(j) = self.job_mut(id)
            && !matches!(j.state, State::Finished | State::Stopped(_))
        {
            j.state = State::Stopped(why);
            self.rev += 1;
        }
    }

    /// The connection state changed: the session ended, a new attempt is up, or the user
    /// disconnects. Every publish in flight becomes unknown. Running jobs wait, and Waiting jobs
    /// run when `connected`, with the next time after `now`. A paused job stays paused.
    pub fn connection_changed(&mut self, connected: bool, now: Instant) {
        let mut moved = Vec::new();
        for f in self.flights.values_mut().filter(|f| !f.unknown) {
            f.unknown = true;
            moved.push((f.job, f.run));
        }
        for (job, run) in moved {
            if let Some(j) = self.job_mut(job)
                && j.run == run
            {
                j.counts.unknown += 1;
            }
            self.check_finish(job);
        }
        if self.flights.len() > MAX_UNKNOWN {
            let mut ids: Vec<u64> = self.flights.keys().copied().collect();
            ids.sort_unstable();
            let extra = ids.len() - MAX_UNKNOWN;
            ids.truncate(extra);
            for id in ids {
                self.flights.remove(&id);
            }
        }
        for j in &mut self.list {
            // A row of rejections ends with the connection.
            j.rejects_in_row = 0;
            match (&j.state, connected) {
                (State::Running, false) => j.state = State::Waiting,
                // Also a Running job: the UI can see one `Connected` attempt after another.
                (State::Running | State::Waiting, true) => {
                    // The times that came while the connection was down are skipped.
                    j.counts.skipped += j.outage_ticks(now);
                    j.state = State::Running;
                    j.next = next_due(j.start, j.interval, now);
                }
                _ => {}
            }
        }
        self.rev += 1;
    }

    fn active_flights(&self) -> impl Iterator<Item = &Flight> {
        self.flights.values().filter(|f| !f.unknown)
    }

    /// Sends one tick of job `idx` if the limits allow it, else counts a skip.
    /// `send` takes the message and returns the `op_id`.
    fn dispatch(
        &mut self,
        idx: usize,
        send: &mut dyn FnMut(&Outgoing) -> Result<u64, Skip>,
    ) -> bool {
        let j = &self.list[idx];
        let (id, run, qos) = (j.id, j.run, j.out.qos);
        let busy = self.active_flights().any(|f| f.job == id && f.run == run);
        let in_flight = self.active_flights().count();
        let qos1 = self
            .active_flights()
            .filter(|f| f.qos == Qos::AtLeastOnce)
            .count();
        // Dispatch stops when the results and the publish in flight reach "Stop after".
        let full = j
            .stop_after
            .is_some_and(|n| j.done() + u64::from(busy) >= u64::from(n));
        let over = in_flight >= MAX_IN_FLIGHT || (qos == Qos::AtLeastOnce && qos1 >= self.qos1_cap);
        // A time that "Stop after" or a limit holds back is skipped.
        let sent = if full || busy || over {
            None
        } else {
            send(&self.list[idx].out).ok()
        };
        match sent {
            Some(op_id) => {
                self.flights.insert(
                    op_id,
                    Flight {
                        job: id,
                        run,
                        qos,
                        unknown: false,
                    },
                );
                true
            }
            None => {
                // A tick that did not go out (a limit, a local refusal like a full queue) is not
                // a broker result: it leaves the streak of rejections as it is.
                self.list[idx].counts.skipped += 1;
                false
            }
        }
    }

    /// The jobs that are due at `now` send one message each, in round-robin order. Call it only
    /// when the connection is live. `send` records the publish and returns its `op_id`. Returns
    /// true if a job changed.
    pub fn tick(
        &mut self,
        now: Instant,
        send: &mut dyn FnMut(&Outgoing) -> Result<u64, Skip>,
    ) -> bool {
        self.last_wake = Some(now);
        let n = self.list.len();
        let first = self
            .last_start
            .and_then(|id| self.list.iter().position(|j| j.id == id))
            .map_or(0, |p| p + 1);
        let mut changed = false;
        let mut first_id = None;
        for k in 0..n {
            let idx = (first + k) % n;
            let j = &mut self.list[idx];
            if j.state != State::Running || j.next > now {
                continue;
            }
            let due = j.next;
            j.next = next_due(j.start, j.interval, now);
            // The times between `due` and now are missed: a late wake-up sends or skips `due`
            // only.
            let step = j.interval.as_nanos().max(1);
            j.counts.skipped += ((j.next - due).as_nanos() / step).saturating_sub(1) as u64;
            changed = true;
            first_id.get_or_insert(j.id);
            if is_fresh(due, now) {
                self.dispatch(idx, send);
            } else {
                self.list[idx].counts.skipped += 1;
            }
        }
        if first_id.is_some() {
            self.last_start = first_id;
        }
        changed
    }

    /// "Run now" and "Publish once now": one message for the job, outside its grid. The same
    /// limits apply. Returns false when the job cannot run now.
    pub fn run_now(
        &mut self,
        id: u64,
        send: &mut dyn FnMut(&Outgoing) -> Result<u64, Skip>,
    ) -> bool {
        let Some(idx) = self.list.iter().position(|j| j.id == id) else {
            return false;
        };
        if matches!(self.list[idx].state, State::Stopped(_) | State::Finished) {
            return false;
        }
        self.dispatch(idx, send)
    }

    /// A result of the net thread. Returns true if a job changed.
    pub fn on_result(&mut self, op_id: u64, result: &PublishResult) -> bool {
        let Some(f) = self.flights.remove(&op_id) else {
            return false;
        };
        let Some(j) = self.job_mut(f.job) else {
            return false;
        };
        if j.run != f.run {
            return false;
        }
        let c = &mut j.counts;
        let mut stop = None;
        // The streak counts broker results only, in the order they arrive: a rejection adds one,
        // an accepted publish resets it. Skips, local refusals and unknown results leave it
        // alone. A late answer of an older connection changes the counts only.
        let late = f.unknown;
        match result {
            PublishResult::Sent | PublishResult::Acknowledged => {
                c.unknown = c.unknown.saturating_sub(u64::from(f.unknown));
                c.sent += 1;
                if !late {
                    j.rejects_in_row = 0;
                }
            }
            PublishResult::Rejected(why) => {
                c.unknown = c.unknown.saturating_sub(u64::from(f.unknown));
                c.rejected += 1;
                if !late {
                    j.rejects_in_row += 1;
                }
                if j.rejects_in_row >= REJECTS_TO_STOP && !late {
                    stop = Some(format!("The broker rejected the message: {why}"));
                }
            }
            PublishResult::Refused(_) => {
                c.unknown = c.unknown.saturating_sub(u64::from(f.unknown));
                c.skipped += 1;
            }
            PublishResult::Invalid(why) => {
                c.unknown = c.unknown.saturating_sub(u64::from(f.unknown));
                c.skipped += 1;
                stop = (!late).then(|| why.clone());
            }
            // The broker may have the message. A publish that was in flight at a disconnect
            // already counts as unknown.
            PublishResult::TimedOut | PublishResult::LostOnDisconnect => {
                c.unknown += u64::from(!f.unknown);
            }
        }
        let id = f.job;
        if let Some(why) = stop {
            self.stop(id, why);
        }
        self.check_finish(id);
        true
    }

    /// Finished: the count reached "Stop after" and nothing is in flight. It wins over Stopped.
    fn check_finish(&mut self, id: u64) {
        let Some(j) = self.list.iter().find(|j| j.id == id) else {
            return;
        };
        let reached = j.stop_after.is_some_and(|n| j.done() >= u64::from(n));
        let busy = self.active_flights().any(|f| f.job == id && f.run == j.run);
        if reached && !busy && j.is_open() {
            if let Some(j) = self.job_mut(id) {
                j.state = State::Finished;
            }
            self.rev += 1;
        }
    }

    /// When the scheduler task wakes next, or `None` when no job is Running (then no task runs).
    /// It is the earliest due time, and not earlier than [`WAKE_GAP`] after the last wake-up.
    pub fn next_wake(&self) -> Option<Instant> {
        let due = self
            .list
            .iter()
            .filter(|j| j.state == State::Running)
            .map(|j| j.next)
            .min()?;
        Some(self.last_wake.map_or(due, |w| due.max(w + WAKE_GAP)))
    }
}

/// "1 scheduled job stops." for the questions of a switch and a delete.
pub fn jobs_stop_text(n: usize) -> String {
    match n {
        1 => "1 scheduled job stops.".to_string(),
        n => format!("{n} scheduled jobs stop."),
    }
}

/// The schedule and the state of a row, for example "Every 5 s · 42 sent · next 12:04:35".
/// `next` is the clock text of the next time (only a Running job shows it).
/// "42 sent · 1 rejected · 2 unknown · 3 skipped": "sent" always, the other counts above 0.
pub fn counts_text(c: &Counts) -> String {
    let mut text = format!("{} sent", c.sent);
    for (n, what) in [
        (c.rejected, "rejected"),
        (c.unknown, "unknown"),
        (c.skipped, "skipped"),
    ] {
        if n > 0 {
            text += &format!(" · {n} {what}");
        }
    }
    text
}

pub fn job_line(j: &Job, next: Option<&str>) -> String {
    let mut text = match &j.state {
        State::Stopped(why) => return format!("Stopped: {why}"),
        State::Finished => "Finished:".to_string(),
        State::Running => format!("Every {}", interval_text(j.interval)),
        State::Paused => "Paused".to_string(),
        State::Waiting => "Waiting for connection".to_string(),
    };
    text += if j.state == State::Finished {
        " "
    } else {
        " · "
    };
    text += &counts_text(&j.counts);
    if let (State::Running, Some(next)) = (&j.state, next) {
        text += &format!(" · next {next}");
    }
    text
}

#[cfg(test)]
mod tests {
    use bytes::Bytes;
    use navigator_core::MsgProps;

    use super::*;

    fn out(qos: Qos) -> Outgoing {
        Outgoing {
            op_id: 0,
            topic: "a/b".into(),
            payload: Bytes::from_static(b"x"),
            qos,
            retain: false,
            props: MsgProps::default(),
        }
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// A job set and a clock. `send` hands out op ids 1, 2, 3 ...
    struct Rig {
        jobs: JobList,
        t0: Instant,
        op: u64,
    }

    impl Rig {
        fn new() -> Self {
            let mut jobs = JobList::new();
            jobs.qos1_cap = 4;
            Self {
                jobs,
                t0: Instant::now(),
                op: 0,
            }
        }

        fn add(&mut self, interval: Duration, qos: Qos, stop: Option<u32>) -> u64 {
            self.jobs
                .add(Draft::default(), out(qos), interval, stop, true, self.t0)
                .expect("added")
        }

        /// One wake-up at `t0 + at`. Returns the op ids that went out.
        fn tick(&mut self, at: Duration) -> Vec<u64> {
            let mut sent = Vec::new();
            let op = &mut self.op;
            self.jobs.tick(self.t0 + at, &mut |_| {
                *op += 1;
                sent.push(*op);
                Ok(*op)
            });
            sent
        }

        fn counts(&self, id: u64) -> Counts {
            self.jobs.get(id).expect("job").counts
        }

        fn state(&self, id: u64) -> State {
            self.jobs.get(id).expect("job").state.clone()
        }
    }

    #[test]
    fn the_interval_has_a_floor_a_ceiling_and_a_unit() {
        assert_eq!(parse_interval("100", Unit::Ms), Ok(ms(100)));
        assert_eq!(parse_interval(" 5 ", Unit::S), Ok(Duration::from_secs(5)));
        assert_eq!(parse_interval("24", Unit::H), Ok(MAX_INTERVAL));
        assert_eq!(
            parse_interval("99", Unit::Ms),
            Err("The minimum is 100 ms (10 messages a second).")
        );
        assert!(parse_interval("0", Unit::S).is_err());
        assert_eq!(parse_interval("25", Unit::H), Err("The maximum is 24 h."));
        assert_eq!(parse_interval("", Unit::S), Err("Type a whole number."));
        assert_eq!(parse_interval("1.5", Unit::S), Err("Type a whole number."));
        assert_eq!(parse_interval("-1", Unit::S), Err("Type a whole number."));
        assert!(parse_interval("99999999999999999999", Unit::H).is_err());
        assert_eq!(interval_text(ms(100)), "100 ms");
        assert_eq!(interval_text(ms(1500)), "1500 ms");
        assert_eq!(interval_text(ms(5000)), "5 s");
        assert_eq!(interval_text(ms(120_000)), "2 min");
        assert_eq!(interval_text(ms(3_600_000)), "1 h");
        assert_eq!(split_interval(ms(120_000)), (2, Unit::Min));
    }

    #[test]
    fn stop_after_is_empty_or_a_count() {
        assert_eq!(parse_stop_after(""), Ok(None));
        assert_eq!(parse_stop_after(" 5 "), Ok(Some(5)));
        assert_eq!(parse_stop_after("1000000"), Ok(Some(1_000_000)));
        for bad in ["0", "1000001", "-1", "x", "1.5"] {
            assert!(parse_stop_after(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_qos_1_cap_keeps_half_of_the_broker_window() {
        assert_eq!(qos1_cap(1), 1);
        assert_eq!(qos1_cap(2), 1);
        assert_eq!(qos1_cap(4), 2);
        assert_eq!(qos1_cap(8), 4);
        assert_eq!(qos1_cap(65535), 4);
    }

    #[test]
    fn due_times_stay_on_the_grid_of_the_start() {
        let t0 = Instant::now();
        let i = ms(100);
        assert_eq!(next_due(t0, i, t0), t0 + ms(100));
        assert_eq!(next_due(t0, i, t0 + ms(99)), t0 + ms(100));
        assert_eq!(next_due(t0, i, t0 + ms(100)), t0 + ms(200));
        assert_eq!(next_due(t0, i, t0 + ms(1050)), t0 + ms(1100));
        assert!(is_fresh(t0, t0 + GRACE));
        assert!(!is_fresh(t0, t0 + GRACE + ms(1)));
        assert!(is_fresh(t0 + ms(5), t0));
    }

    #[test]
    fn a_job_never_fires_before_its_due_time_and_never_twice_for_one() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtMostOnce, None);
        assert!(r.tick(ms(99)).is_empty());
        assert_eq!(r.tick(ms(100)).len(), 1);
        // The result frees the place. A second wake-up for the same due time sends nothing.
        r.jobs.on_result(1, &PublishResult::Sent);
        assert!(r.tick(ms(100)).is_empty());
        assert!(r.tick(ms(199)).is_empty());
        assert_eq!(r.tick(ms(200)).len(), 1);
        assert_eq!(r.counts(id).sent, 1);
        assert_eq!(r.counts(id).skipped, 0);
    }

    #[test]
    fn a_late_wake_up_sends_once_and_a_long_delay_sends_nothing() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtMostOnce, None);
        // 1 s late: one message, no burst for the 9 missed times.
        assert_eq!(r.tick(ms(1050)).len(), 1);
        // The other 9 due times (100 ms to 900 ms) are skipped.
        assert_eq!(r.counts(id).skipped, 9);
        r.jobs.on_result(1, &PublishResult::Sent);
        assert_eq!(r.jobs.get(id).expect("job").next, r.t0 + ms(1100));
        // A sleeping laptop: more than 2 s late. Nothing goes out, the tick is skipped.
        assert!(r.tick(Duration::from_secs(60) + ms(30)).is_empty());
        // The 9 from before, the late time, and the 589 times before the new next time.
        assert_eq!(r.counts(id).skipped, 9 + 1 + 589);
        assert_eq!(
            r.jobs.get(id).expect("job").next,
            r.t0 + Duration::from_secs(60) + ms(100)
        );
    }

    #[test]
    fn the_scheduler_wakes_at_most_every_50_ms_and_only_for_running_jobs() {
        let mut r = Rig::new();
        assert_eq!(r.jobs.next_wake(), None);
        let a = r.add(ms(100), Qos::AtMostOnce, None);
        assert_eq!(r.jobs.next_wake(), Some(r.t0 + ms(100)));
        // Another job that is due 10 ms after the wake-up waits for the gap.
        r.tick(ms(100));
        r.jobs.on_result(1, &PublishResult::Sent);
        let _b = r.jobs.add(
            Draft::default(),
            out(Qos::AtMostOnce),
            ms(100),
            None,
            true,
            r.t0 + ms(10),
        );
        assert_eq!(r.jobs.next_wake(), Some(r.t0 + ms(150)));
        r.jobs.pause_all();
        assert_eq!(r.jobs.next_wake(), None);
        r.jobs.remove(a);
    }

    #[test]
    fn due_jobs_start_in_round_robin_order() {
        let mut r = Rig::new();
        let ids: Vec<u64> = (0..3)
            .map(|_| r.add(ms(100), Qos::AtMostOnce, None))
            .collect();
        let order = |r: &Rig, ops: &[u64]| -> Vec<u64> {
            ops.iter()
                .map(|op| r.jobs.flights.get(op).expect("flight").job)
                .collect()
        };
        let first = r.tick(ms(100));
        assert_eq!(order(&r, &first), ids);
        first.iter().for_each(|&op| {
            r.jobs.on_result(op, &PublishResult::Sent);
        });
        // The next wake-up starts with the job after the one that started the last.
        let second = r.tick(ms(200));
        assert_eq!(order(&r, &second), vec![ids[1], ids[2], ids[0]]);
    }

    #[test]
    fn one_publish_in_flight_for_each_job_and_16_in_all() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtMostOnce, None);
        assert_eq!(r.tick(ms(100)).len(), 1);
        // No result yet: the next tick is skipped.
        assert!(r.tick(ms(200)).is_empty());
        assert_eq!(r.counts(id).skipped, 1);
        // 20 jobs would be 20 in flight: the job list holds 16 and each has one.
        let mut r = Rig::new();
        for _ in 0..MAX_JOBS {
            r.add(ms(100), Qos::AtMostOnce, None);
        }
        assert_eq!(r.tick(ms(100)).len(), 16);
        assert!(
            r.jobs
                .add(
                    Draft::default(),
                    out(Qos::AtMostOnce),
                    ms(100),
                    None,
                    true,
                    r.t0
                )
                .is_err()
        );
        // Removing a job does not free its place: a new job cannot use it.
        let victim = r.jobs.list[0].id;
        r.jobs.remove(victim);
        let fresh = r.add(ms(100), Qos::AtMostOnce, None);
        // The wake-up at 200 ms is 100 ms late for the new job: its time 100 ms finds no place,
        // and its time 200 ms is missed.
        assert!(r.tick(ms(200)).is_empty());
        assert_eq!(r.counts(fresh).skipped, 2);
        // A result for the removed job frees it.
        assert!(!r.jobs.on_result(1, &PublishResult::Sent));
        assert_eq!(r.jobs.active_flights().count(), 15);
    }

    #[test]
    fn qos_1_publishes_in_flight_have_their_own_cap() {
        let mut r = Rig::new();
        r.jobs.qos1_cap = 2;
        let ids: Vec<u64> = (0..4)
            .map(|_| r.add(ms(100), Qos::AtLeastOnce, None))
            .collect();
        let q0 = r.add(ms(100), Qos::AtMostOnce, None);
        let sent = r.tick(ms(100));
        // Two QoS 1 and the QoS 0 job.
        assert_eq!(sent.len(), 3);
        assert_eq!(r.counts(ids[2]).skipped, 1);
        assert_eq!(r.counts(ids[3]).skipped, 1);
        assert_eq!(r.counts(q0).skipped, 0);
        // Removing the jobs does not free their places: new QoS 1 jobs find the cap full.
        for id in ids {
            r.jobs.remove(id);
        }
        let fresh = r.add(ms(100), Qos::AtLeastOnce, None);
        // The wake-up at 200 ms is 100 ms late for the new job: its time 100 ms finds no place,
        // and its time 200 ms is missed.
        assert!(r.tick(ms(200)).is_empty());
        assert_eq!(r.counts(fresh).skipped, 2);
    }

    #[test]
    fn results_count_once_and_a_late_result_moves_an_unknown() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, None);
        assert_eq!(r.tick(ms(100)), vec![1]);
        assert!(r.jobs.on_result(1, &PublishResult::Acknowledged));
        // The same result again changes nothing.
        assert!(!r.jobs.on_result(1, &PublishResult::Acknowledged));
        assert_eq!(r.counts(id).sent, 1);
        // A publish in flight at a disconnect counts as unknown at once.
        assert_eq!(r.tick(ms(200)), vec![2]);
        r.jobs.connection_changed(false, r.t0 + ms(210));
        assert_eq!(r.state(id), State::Waiting);
        assert_eq!(r.counts(id).unknown, 1);
        // The in-flight place is free: after the reconnect the job sends again.
        r.jobs.connection_changed(true, r.t0 + ms(250));
        assert_eq!(r.state(id), State::Running);
        assert_eq!(r.tick(ms(300)), vec![3]);
        // The late result of the old publish: unknown becomes sent, exactly once.
        r.jobs.on_result(2, &PublishResult::Acknowledged);
        assert_eq!((r.counts(id).unknown, r.counts(id).sent), (0, 2));
        assert!(!r.jobs.on_result(2, &PublishResult::Acknowledged));
        // A Lost result for an unknown entry stays unknown.
        r.jobs.connection_changed(false, r.t0 + ms(310));
        r.jobs.on_result(3, &PublishResult::LostOnDisconnect);
        assert_eq!(r.counts(id).unknown, 1);
        // A timeout of a publish that is still in flight counts as unknown.
        r.jobs.connection_changed(true, r.t0 + ms(320));
        assert_eq!(r.tick(ms(400)), vec![4]);
        r.jobs.on_result(4, &PublishResult::TimedOut);
        assert_eq!(r.counts(id).unknown, 2);
    }

    #[test]
    fn a_result_of_an_older_run_does_not_count() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, Some(1));
        assert_eq!(r.tick(ms(100)), vec![1]);
        r.jobs.on_result(1, &PublishResult::Acknowledged);
        assert_eq!(r.state(id), State::Finished);
        // Restart: a new run. A late result of the first run must not count.
        r.jobs.flights.insert(
            9,
            Flight {
                job: id,
                run: 1,
                qos: Qos::AtLeastOnce,
                unknown: true,
            },
        );
        r.jobs.resume(id, true, r.t0 + ms(150));
        assert_eq!(r.state(id), State::Running);
        assert_eq!(r.counts(id), Counts::default());
        assert!(!r.jobs.on_result(9, &PublishResult::Acknowledged));
        assert_eq!(r.counts(id).sent, 0);
    }

    #[test]
    fn stop_after_n_sends_exactly_n() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtMostOnce, Some(3));
        let mut total = 0;
        for k in 1..=10u64 {
            let sent = r.tick(ms(100 * k));
            total += sent.len();
            // The result comes late: the next tick is skipped while it is in flight, never sent.
            sent.iter().for_each(|&op| {
                r.jobs.on_result(op, &PublishResult::Sent);
            });
        }
        assert_eq!(total, 3);
        assert_eq!(r.state(id), State::Finished);
        assert_eq!(r.counts(id).sent, 3);
        // With results that are slow, N still holds: in flight counts toward N.
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, Some(1));
        assert_eq!(r.tick(ms(100)).len(), 1);
        assert!(r.tick(ms(200)).is_empty());
        // The time that "Stop after" holds back is skipped.
        assert_eq!(r.counts(id).skipped, 1);
        assert_eq!(r.state(id), State::Running);
        r.jobs.on_result(1, &PublishResult::Acknowledged);
        assert_eq!(r.state(id), State::Finished);
        assert!(r.tick(ms(300)).is_empty());
        // Unknown counts toward N: a disconnect with one in flight finishes a job with N = 1.
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, Some(1));
        r.tick(ms(100));
        r.jobs.connection_changed(false, r.t0 + ms(110));
        assert_eq!(r.state(id), State::Finished);
    }

    #[test]
    fn run_now_counts_toward_n_and_obeys_the_limits() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtMostOnce, Some(2));
        let mut op = 0;
        let mut send = |_: &Outgoing| {
            op += 1;
            Ok(op)
        };
        assert!(r.jobs.run_now(id, &mut send));
        // One is in flight: a second Run now is skipped.
        assert!(!r.jobs.run_now(id, &mut send));
        assert_eq!(r.counts(id).skipped, 1);
        r.jobs.on_result(1, &PublishResult::Sent);
        assert!(r.jobs.run_now(id, &mut send));
        r.jobs.on_result(2, &PublishResult::Sent);
        assert_eq!(r.state(id), State::Finished);
        assert!(!r.jobs.run_now(id, &mut send));
    }

    #[test]
    fn three_broker_rejections_in_a_row_stop_the_job_and_one_success_resets_them() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, None);
        let reject = PublishResult::Rejected("NotAuthorized".into());
        for k in 1..=2u64 {
            let op = r.tick(ms(100 * k))[0];
            r.jobs.on_result(op, &reject);
        }
        let op = r.tick(ms(300))[0];
        r.jobs.on_result(op, &PublishResult::Acknowledged);
        assert_eq!(r.state(id), State::Running);
        for k in 4..=6u64 {
            let op = r.tick(ms(100 * k))[0];
            r.jobs.on_result(op, &reject);
        }
        assert_eq!(
            r.state(id),
            State::Stopped("The broker rejected the message: NotAuthorized".into())
        );
        assert_eq!(r.counts(id).rejected, 5);
        assert!(r.tick(ms(700)).is_empty());
    }

    #[test]
    fn a_local_refusal_is_skipped_and_an_invalid_message_stops_the_job() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, None);
        for k in 1..=4u64 {
            let op = r.tick(ms(100 * k))[0];
            r.jobs
                .on_result(op, &PublishResult::Refused("Not connected.".into()));
        }
        assert_eq!(r.state(id), State::Running);
        assert_eq!(r.counts(id).skipped, 4);
        let op = r.tick(ms(500))[0];
        r.jobs
            .on_result(op, &PublishResult::Invalid("Bad topic".into()));
        assert_eq!(r.state(id), State::Stopped("Bad topic".into()));
        // QoS 0 stops at once too.
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtMostOnce, None);
        let op = r.tick(ms(100))[0];
        r.jobs
            .on_result(op, &PublishResult::Invalid("Bad topic".into()));
        assert_eq!(r.state(id), State::Stopped("Bad topic".into()));
    }

    #[test]
    fn the_rejection_streak_counts_broker_results_in_order() {
        let reject = PublishResult::Rejected("x".into());
        // Rejected, skipped (the queue is full), rejected, rejected: the skip does not count.
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, None);
        let op = r.tick(ms(100))[0];
        r.jobs.on_result(op, &reject);
        r.jobs.tick(r.t0 + ms(200), &mut |_| Err(Skip));
        assert_eq!(r.counts(id).skipped, 1);
        for k in 3..=4u64 {
            let op = r.tick(ms(100 * k))[0];
            r.jobs.on_result(op, &reject);
        }
        assert!(matches!(r.state(id), State::Stopped(_)));
        // A stale tick (a late wake-up) is skipped and does not count either.
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, None);
        let op = r.tick(ms(100))[0];
        r.jobs.on_result(op, &reject);
        assert!(r.tick(ms(5000)).is_empty());
        assert_eq!(r.state(id), State::Running);
        for k in [5100, 5200] {
            let op = r.tick(ms(k))[0];
            r.jobs.on_result(op, &reject);
        }
        assert!(matches!(r.state(id), State::Stopped(_)));
        // A refusal or a timeout between rejections does not count either.
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, None);
        for (k, result) in [
            (1, &reject),
            (2, &PublishResult::Refused("Not connected.".into())),
            (3, &reject),
            (4, &PublishResult::TimedOut),
            (5, &reject),
        ] {
            let op = r.tick(ms(100 * k))[0];
            r.jobs.on_result(op, result);
            // Only the third rejection stops the job.
            assert_eq!(matches!(r.state(id), State::Stopped(_)), k == 5);
        }
        // An acknowledged publish resets the streak.
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, None);
        for (k, result) in [
            (1, &reject),
            (2, &reject),
            (3, &PublishResult::Acknowledged),
            (4, &reject),
        ] {
            let op = r.tick(ms(100 * k))[0];
            r.jobs.on_result(op, result);
        }
        assert_eq!(r.state(id), State::Running);
    }

    #[test]
    fn a_late_result_of_an_older_connection_changes_the_counts_and_never_stops_the_job() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, None);
        let ops: Vec<u64> = (1..=4u64).flat_map(|k| r.tick(ms(100 * k))).collect();
        // Each tick waits for its result: only the first one went out.
        assert_eq!(ops, vec![1]);
        r.jobs.connection_changed(false, r.t0 + ms(450));
        r.jobs.connection_changed(true, r.t0 + ms(460));
        r.jobs.on_result(1, &PublishResult::Invalid("Bad".into()));
        assert_eq!(r.state(id), State::Running);
        assert_eq!((r.counts(id).unknown, r.counts(id).skipped), (0, 4));
        // Three late rejections do not stop it either.
        let mut ops = Vec::new();
        for k in 6..=8u64 {
            let op = r.tick(ms(100 * k))[0];
            ops.push(op);
            r.jobs.connection_changed(false, r.t0 + ms(100 * k + 10));
            r.jobs.connection_changed(true, r.t0 + ms(100 * k + 20));
        }
        for op in ops {
            r.jobs.on_result(op, &PublishResult::Rejected("x".into()));
        }
        assert_eq!(r.state(id), State::Running);
        assert_eq!(r.counts(id).rejected, 3);
        // And they are no part of a streak: two rejections on the live connection do not stop.
        for k in 10..=11u64 {
            let op = r.tick(ms(100 * k))[0];
            r.jobs.on_result(op, &PublishResult::Rejected("x".into()));
        }
        assert_eq!(r.state(id), State::Running);
    }

    #[test]
    fn finished_wins_over_stopped() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtLeastOnce, Some(3));
        let reject = PublishResult::Rejected("x".into());
        for k in 1..=3u64 {
            let op = r.tick(ms(100 * k))[0];
            r.jobs.on_result(op, &reject);
        }
        assert_eq!(r.state(id), State::Finished);
        assert_eq!(r.counts(id).rejected, 3);
    }

    #[test]
    fn a_reconnect_never_resumes_a_paused_job() {
        let mut r = Rig::new();
        let run = r.add(ms(100), Qos::AtMostOnce, None);
        let paused = r.add(ms(100), Qos::AtMostOnce, None);
        r.jobs.pause(paused);
        r.jobs.connection_changed(false, r.t0 + ms(10));
        assert_eq!(r.state(run), State::Waiting);
        assert_eq!(r.state(paused), State::Paused);
        assert!(r.tick(ms(100)).is_empty());
        r.jobs.connection_changed(true, r.t0 + ms(1000));
        assert_eq!(r.state(run), State::Running);
        assert_eq!(r.state(paused), State::Paused);
        // The job goes on with the next due time after now: no burst for the time offline.
        assert_eq!(r.jobs.get(run).expect("job").next, r.t0 + ms(1100));
        // The times of the outage (100 ms to 1000 ms) are counted as skipped.
        assert_eq!(r.counts(run).skipped, 10);
        // Resume while offline: Waiting.
        r.jobs.connection_changed(false, r.t0 + ms(1010));
        r.jobs.resume(paused, false, r.t0 + ms(1020));
        assert_eq!(r.state(paused), State::Waiting);
    }

    #[test]
    fn a_new_interval_keeps_the_ticks_missed_in_an_outage() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtMostOnce, None);
        r.jobs.connection_changed(false, r.t0 + ms(10));
        // 100 ms to 500 ms are missed when the interval changes.
        r.jobs.change(id, ms(200), None, r.t0 + ms(550));
        assert_eq!(r.counts(id).skipped, 5);
        // The new grid starts at 550 ms: 750 ms and 950 ms are missed at 1000 ms.
        r.jobs.connection_changed(true, r.t0 + ms(1000));
        assert_eq!(r.counts(id).skipped, 7);
    }

    #[test]
    fn pause_all_and_resume_all_touch_only_the_jobs_that_they_should() {
        let mut r = Rig::new();
        let a = r.add(ms(100), Qos::AtMostOnce, None);
        let b = r.add(ms(100), Qos::AtMostOnce, None);
        let c = r.add(ms(100), Qos::AtMostOnce, Some(1));
        r.jobs.stop(b, "Bad".into());
        r.tick(ms(100));
        r.jobs.on_result(2, &PublishResult::Sent);
        assert_eq!(r.state(c), State::Finished);
        r.jobs.pause_all();
        assert_eq!(r.state(a), State::Paused);
        assert!(matches!(r.state(b), State::Stopped(_)));
        assert_eq!(r.state(c), State::Finished);
        r.jobs.resume_all(true, r.t0 + ms(500));
        assert_eq!(r.state(a), State::Running);
        assert!(matches!(r.state(b), State::Stopped(_)));
        assert_eq!(r.state(c), State::Finished);
        assert_eq!(r.jobs.active(), 1);
    }

    #[test]
    fn the_late_result_list_is_bounded() {
        let mut r = Rig::new();
        let id = r.add(ms(100), Qos::AtMostOnce, None);
        for op in 1..=(MAX_UNKNOWN as u64 + 50) {
            r.jobs.flights.insert(
                op,
                Flight {
                    job: id,
                    run: 1,
                    qos: Qos::AtMostOnce,
                    unknown: false,
                },
            );
        }
        r.jobs.connection_changed(false, r.t0);
        assert_eq!(r.jobs.flights.len(), MAX_UNKNOWN);
        assert!(!r.jobs.flights.contains_key(&1));
    }

    #[test]
    fn a_row_tells_the_schedule_the_counts_and_the_state() {
        let mut r = Rig::new();
        let id = r.add(ms(5000), Qos::AtMostOnce, None);
        let line = |r: &Rig, next| job_line(r.jobs.get(id).expect("job"), next);
        assert_eq!(
            line(&r, Some("12:04:35")),
            "Every 5 s · 0 sent · next 12:04:35"
        );
        r.jobs.job_mut(id).expect("job").counts = Counts {
            sent: 42,
            rejected: 1,
            unknown: 2,
            skipped: 3,
        };
        assert_eq!(
            line(&r, Some("12:04:35")),
            "Every 5 s · 42 sent · 1 rejected · 2 unknown · 3 skipped · next 12:04:35"
        );
        r.jobs.pause(id);
        assert_eq!(
            line(&r, None),
            "Paused · 42 sent · 1 rejected · 2 unknown · 3 skipped"
        );
        r.jobs.stop(id, "Bad topic".into());
        assert_eq!(line(&r, None), "Stopped: Bad topic");
        // A Finished row keeps the other counts: three rejections can reach "Stop after 3".
        let j = r.jobs.job_mut(id).expect("job");
        j.state = State::Finished;
        j.counts = Counts {
            sent: 0,
            rejected: 3,
            ..Counts::default()
        };
        assert_eq!(line(&r, None), "Finished: 0 sent · 3 rejected");
    }
}
