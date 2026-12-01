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
//!
//! A job is "Every" (an interval) or "Cron" (a pattern in local time). The next times of a Cron
//! job come from a background calculation (`Request` out, `JobList::cron_result` in), so this
//! module never reads the time zone. The job keeps up to [`crate::cron::MAX_TIMES`] times. It sends
//! the first one that is due and at most [`GRACE`] late, and it never sends a time twice.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use jiff::Timestamp;
use navigator_core::Qos;
use navigator_core::net::{Outgoing, PublishResult};

use crate::composer::Draft;
use crate::cron::Occurrence;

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
/// One wait is at most this long, so a timer under a dropped task ends soon. A Running Cron job
/// also checks the wall clock this often.
pub const MAX_WAIT: Duration = Duration::from_secs(60);
/// A wall clock change this small is drift, not a step: the anchor follows it.
const ANCHOR_DRIFT: Duration = Duration::from_millis(100);
/// A Cron job asks for its times again this often (the time zone can change).
const CRON_REFRESH: Duration = Duration::from_secs(5 * 60);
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

/// A wall clock time is at most [`GRACE`] in the past (a time in the future counts).
fn within_grace(wall: Timestamp, at: Timestamp) -> bool {
    wall.duration_since(at) <= jiff::SignedDuration::from_secs(GRACE.as_secs() as i64)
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

/// The pattern of a Cron job: the fields as the user typed them, and the parsed pattern.
#[derive(Clone, Debug)]
pub struct CronSpec {
    pub text: String,
    pub cron: croner::Cron,
}

#[derive(Clone, Debug)]
pub enum Schedule {
    Every(Duration),
    Cron(Box<CronSpec>),
}

impl Schedule {
    pub fn every(&self) -> Option<Duration> {
        match self {
            Schedule::Every(d) => Some(*d),
            Schedule::Cron(_) => None,
        }
    }
}

/// What a Cron job knows about its next times. An Every job has an empty one.
#[derive(Clone, Debug)]
struct CronRun {
    /// The times to come, the first is the next one. A time at or before `last_handled` is gone.
    times: VecDeque<Occurrence>,
    /// The last time that fired or was skipped: it never comes back.
    last_handled: Option<Timestamp>,
    /// The revision of the newest request. A result of an older request is dropped.
    rev: u64,
    pending: bool,
    /// When the times were asked for in full the last time.
    refreshed: Instant,
    /// The scheduler wakes at this time to check the wall clock.
    check: Instant,
}

impl CronRun {
    fn new(now: Instant) -> Self {
        Self {
            times: VecDeque::new(),
            last_handled: None,
            rev: 0,
            pending: false,
            refreshed: now,
            check: now + MAX_WAIT,
        }
    }
}

/// A request for the next times of a Cron job. The window runs it in the background and gives
/// the answer to [`JobList::cron_result`].
#[derive(Debug)]
pub struct Request {
    pub job: u64,
    pub run: u64,
    pub rev: u64,
    pub cron: croner::Cron,
    /// The times come after this.
    pub after: Timestamp,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: u64,
    /// The copy of the composer. "Open in composer" fills the composer from it.
    pub draft: Draft,
    /// The checked message that a tick sends (the `op_id` is set at each tick).
    pub out: Outgoing,
    pub schedule: Schedule,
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
    cron: CronRun,
    /// Why a Finished job is finished, when it is not "Stop after".
    pub note: Option<&'static str>,
}

impl Job {
    /// The text of the next time of a Cron job, when it is known ("Mon 30 Nov 09:00:00").
    pub fn cron_next_text(&self) -> Option<&str> {
        self.cron.times.front().map(|o| o.short.as_str())
    }

    /// Results that count toward "Stop after".
    fn done(&self) -> u64 {
        self.counts.sent + self.counts.rejected + self.counts.unknown
    }

    /// The due times from `next` up to `now`: they came while the connection was down.
    fn outage_ticks(&self, now: Instant) -> u64 {
        let Schedule::Every(interval) = self.schedule else {
            return 0;
        };
        if self.next > now {
            return 0;
        }
        let step = interval.as_nanos().max(1);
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

#[derive(Debug)]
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
    /// A point on the monotonic clock and the wall clock at the same time. The wall clock of any
    /// `Instant` is worked out from it. The window sets it again at each wake-up ([`Self::clock`]).
    anchor: (Instant, Timestamp),
    /// Requests for the next times of Cron jobs. The window takes them ([`Self::take_requests`]).
    requests: Vec<Request>,
    next_rev: u64,
}

impl Default for JobList {
    fn default() -> Self {
        Self {
            list: Vec::new(),
            next_id: 0,
            flights: HashMap::new(),
            last_start: None,
            last_wake: None,
            qos1_cap: 0,
            rev: 0,
            anchor: (Instant::now(), Timestamp::now()),
            requests: Vec::new(),
            next_rev: 0,
        }
    }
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
        schedule: Schedule,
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
        let next = now + schedule.every().unwrap_or_default();
        self.list.push(Job {
            id,
            draft,
            out,
            schedule,
            stop_after,
            state: if connected {
                State::Running
            } else {
                State::Waiting
            },
            counts: Counts::default(),
            run: 1,
            start: now,
            next,
            rejects_in_row: 0,
            bytes,
            cron: CronRun::new(now),
            note: None,
        });
        if connected {
            self.request_cron(id, now, Duration::ZERO, true);
        }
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

    /// New schedule and stop condition for a job. An Every grid starts again now. A Cron job
    /// asks for its times again, from now.
    pub fn change(&mut self, id: u64, schedule: Schedule, stop_after: Option<u32>, now: Instant) {
        let mut ask = false;
        if let Some(j) = self.job_mut(id) {
            // The times of an outage that are missed so far stay counted (see `connection_changed`).
            if j.state == State::Waiting {
                j.counts.skipped += j.outage_ticks(now);
            }
            j.next = now + schedule.every().unwrap_or_default();
            j.schedule = schedule;
            j.stop_after = stop_after;
            j.start = now;
            // A time that was handled stays handled, also with a new pattern or a clock that
            // went back: it never comes twice.
            j.cron.times.clear();
            ask = j.state == State::Running;
        }
        // A pending answer of the old schedule is useless.
        self.next_rev += 1;
        let rev = self.next_rev;
        if let Some(j) = self.job_mut(id) {
            j.cron.rev = rev;
        }
        if ask {
            self.request_cron(id, now, Duration::ZERO, true);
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
        let every = j.schedule.every();
        match j.state {
            State::Finished => {
                j.run += 1;
                j.counts = Counts::default();
                j.start = now;
                j.next = now + every.unwrap_or_default();
                j.note = None;
            }
            State::Paused | State::Stopped(_) => {
                if let Some(interval) = every {
                    j.next = next_due(j.start, interval, now);
                }
            }
            _ => return,
        }
        j.rejects_in_row = 0;
        j.cron.times.clear();
        j.state = if connected {
            State::Running
        } else {
            State::Waiting
        };
        if connected {
            self.request_cron(id, now, Duration::ZERO, true);
        }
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
        let mut ask = Vec::new();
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
                    match j.schedule {
                        Schedule::Every(interval) => j.next = next_due(j.start, interval, now),
                        Schedule::Cron(_) => ask.push(j.id),
                    }
                }
                _ => {}
            }
        }
        for id in ask {
            self.request_cron(id, now, Duration::ZERO, true);
        }
        self.rev += 1;
    }

    /// The wall clock at `now`, worked out from the anchor.
    fn wall(&self, now: Instant) -> Timestamp {
        let (m, t) = self.anchor;
        if now >= m {
            t.checked_add(now - m)
        } else {
            t.checked_sub(m - now)
        }
        .unwrap_or(t)
    }

    /// A Running Cron job is silent because the wall clock went back: its last handled time is
    /// ahead of the clock. The row says so. (Derived at each draw: no flag to keep in step.)
    pub fn waits_for_clock(&self, j: &Job, now: Instant) -> bool {
        j.state == State::Running
            && j.schedule.every().is_none()
            && j.cron.last_handled.is_some_and(|h| h > self.wall(now))
    }

    /// The point on the monotonic clock of a wall clock time.
    fn mono_of(&self, at: Timestamp) -> Instant {
        let (m, t) = self.anchor;
        let d = at.duration_since(t);
        let span = d.unsigned_abs();
        if d.is_negative() {
            m.checked_sub(span).unwrap_or(m)
        } else {
            m + span
        }
    }

    /// The window gives the two clocks at one moment, at each wake-up. If the wall clock moved
    /// by more than [`GRACE`] against the monotonic clock (the clock was set, or the computer
    /// slept), every Running Cron job asks for its times again, from the new time. Returns true
    /// then. A step between [`ANCHOR_DRIFT`] and [`GRACE`] does not move the anchor: such steps
    /// add up against the same anchor, so two steps of 1.5 s are seen at the second one.
    pub fn clock(&mut self, now: Instant, wall: Timestamp) -> bool {
        let step = wall.duration_since(self.wall(now));
        let jump = step.unsigned_abs() > GRACE;
        // Drift (a slewed clock moves under 30 ms in a minute) moves the anchor, so that the
        // times stay exact. A larger step does not, so that steps add up until they are seen.
        if jump || step.unsigned_abs() <= ANCHOR_DRIFT {
            self.anchor = (now, wall);
        }
        if jump {
            let back = step.is_negative();
            let ids: Vec<u64> = self
                .list
                .iter()
                .filter(|j| j.state == State::Running && j.schedule.every().is_none())
                .map(|j| j.id)
                .collect();
            // A step back looks back by nothing: a time that is before the new "now" was not
            // missed, it is from the old clock. A step forward looks back by [`GRACE`].
            let lookback = if back { Duration::ZERO } else { GRACE };
            for id in ids {
                self.request_cron(id, now, lookback, true);
            }
        }
        jump
    }

    /// The requests for the next times that wait for the background calculation.
    pub fn take_requests(&mut self) -> Vec<Request> {
        std::mem::take(&mut self.requests)
    }

    /// Asks for the next times of a Cron job: up to [`crate::cron::MAX_TIMES`] after the later of its
    /// last handled time and `now - lookback`. `clear` drops the times that it has. A newer
    /// request makes the answer of an older one useless.
    fn request_cron(&mut self, id: u64, now: Instant, lookback: Duration, clear: bool) {
        let wall = self.wall(now);
        self.next_rev += 1;
        let rev = self.next_rev;
        let Some(j) = self.list.iter_mut().find(|j| j.id == id) else {
            return;
        };
        let Schedule::Cron(spec) = &j.schedule else {
            return;
        };
        let base = wall.checked_sub(lookback).unwrap_or(wall);
        let after = j.cron.last_handled.map_or(base, |h| h.max(base));
        j.cron.rev = rev;
        j.cron.pending = true;
        j.cron.refreshed = now;
        if clear {
            j.cron.times.clear();
        }
        self.requests.push(Request {
            job: id,
            run: j.run,
            rev,
            cron: spec.cron.clone(),
            after,
        });
    }

    /// The answer of the background calculation. Returns true if the job changed. An answer of
    /// an old request, or for a job that does not run, is dropped.
    pub fn cron_result(
        &mut self,
        id: u64,
        run: u64,
        rev: u64,
        times: Vec<Occurrence>,
        now: Instant,
    ) -> bool {
        let wall = self.wall(now);
        let Some(j) = self.job_mut(id) else {
            return false;
        };
        if j.run != run
            || j.cron.rev != rev
            || j.state != State::Running
            || j.schedule.every().is_some()
        {
            return false;
        }
        j.cron.pending = false;
        let none = times.is_empty();
        let last = j.cron.last_handled;
        // A time that was handled is gone. A time that is more than GRACE past (the worker was
        // slow) is gone too, and it is not counted (the row counts only the times that were
        // due and not sent).
        let keep: VecDeque<Occurrence> = times
            .into_iter()
            .filter(|o| last.is_none_or(|l| o.at > l) && within_grace(wall, o.at))
            .collect();
        if !keep.is_empty() {
            j.cron.times = keep;
            return true;
        }
        if none && j.cron.times.is_empty() {
            j.state = State::Finished;
            j.note = Some("No more times");
            self.rev += 1;
        } else if j.cron.times.is_empty() {
            // The worker was slow: all times are past. Ask again from now.
            self.request_cron(id, now, Duration::ZERO, false);
        }
        true
    }

    /// One wake-up of a Cron job: it takes the times that are due. The first one is sent if it
    /// is at most [`GRACE`] late, and the others are skipped (never a burst). Returns the id of
    /// the job if it had a time that was due.
    fn tick_cron(
        &mut self,
        idx: usize,
        now: Instant,
        send: &mut dyn FnMut(&Outgoing) -> Result<u64, Skip>,
    ) -> Option<u64> {
        let wall = self.wall(now);
        let j = &mut self.list[idx];
        let id = j.id;
        j.cron.check = now + MAX_WAIT;
        let mut due: u64 = 0;
        let mut first = None;
        while j.cron.times.front().is_some_and(|o| o.at <= wall) {
            let o = j.cron.times.pop_front()?;
            j.cron.last_handled = j.cron.last_handled.max(Some(o.at));
            first.get_or_insert(o.at);
            due += 1;
        }
        // Skipped: the due times after the first one.
        j.counts.skipped += due.saturating_sub(1);
        let fresh = first.is_some_and(|at| within_grace(wall, at));
        if now.saturating_duration_since(j.cron.refreshed) >= CRON_REFRESH {
            self.request_cron(id, now, GRACE, true);
        } else if j.cron.times.len() <= 1 && !j.cron.pending {
            // One time ahead is left: the next ones come before this one is due.
            self.request_cron(id, now, Duration::ZERO, false);
        }
        if due == 0 {
            return None;
        }
        if fresh {
            self.dispatch(idx, send);
        } else {
            self.list[idx].counts.skipped += 1;
        }
        Some(id)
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
            if j.state != State::Running {
                continue;
            }
            let Schedule::Every(interval) = j.schedule else {
                if let Some(id) = self.tick_cron(idx, now, send) {
                    changed = true;
                    first_id.get_or_insert(id);
                }
                continue;
            };
            if j.next > now {
                continue;
            }
            let due = j.next;
            j.next = next_due(j.start, interval, now);
            // The times between `due` and now are missed: a late wake-up sends or skips `due`
            // only.
            let step = interval.as_nanos().max(1);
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
            .map(|j| match j.schedule {
                Schedule::Every(_) => j.next,
                // The next time, or the wall clock check, whichever comes first.
                Schedule::Cron(_) => j
                    .cron
                    .times
                    .front()
                    .map_or(j.cron.check, |o| self.mono_of(o.at).min(j.cron.check)),
            })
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

pub fn job_line(j: &Job, next: Option<&str>, waits_for_clock: bool) -> String {
    let mut text = match &j.state {
        State::Stopped(why) => return format!("Stopped: {why}"),
        State::Finished => "Finished:".to_string(),
        State::Running => match &j.schedule {
            Schedule::Every(d) => format!("Every {}", interval_text(*d)),
            // The next time first: the row is narrow, and the pattern is in the tooltip.
            Schedule::Cron(_) if waits_for_clock => {
                return format!("Waiting: the clock went back · {}", counts_text(&j.counts));
            }
            Schedule::Cron(c) => match next {
                Some(next) => {
                    return format!("next {next} · {} · Cron {}", counts_text(&j.counts), c.text);
                }
                None => format!("Cron {}", c.text),
            },
        },
        State::Paused => "Paused".to_string(),
        State::Waiting => "Waiting for connection".to_string(),
    };
    text += if j.state == State::Finished {
        " "
    } else {
        " · "
    };
    text += &counts_text(&j.counts);
    if let (State::Finished, Some(note)) = (&j.state, j.note) {
        text += &format!(" · {note}");
    }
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
    use crate::cron;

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
                .add(
                    Draft::default(),
                    out(qos),
                    Schedule::Every(interval),
                    stop,
                    true,
                    self.t0,
                )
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
            Schedule::Every(ms(100)),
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
                    Schedule::Every(ms(100)),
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
        r.jobs
            .change(id, Schedule::Every(ms(200)), None, r.t0 + ms(550));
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
        let line = |r: &Rig, next| job_line(r.jobs.get(id).expect("job"), next, false);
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

    // ---------------------------------------------------------------------------------------
    // Cron jobs
    // ---------------------------------------------------------------------------------------

    fn stamp(s: &str) -> Timestamp {
        s.parse().expect("time")
    }

    /// A Cron job on a fixed clock: `t0` is 10:00:00.5 UTC on Monday 2026-11-30.
    struct CronRig {
        r: Rig,
        id: u64,
    }

    impl CronRig {
        fn new(expr: &str, connected: bool) -> Self {
            let mut r = Rig::new();
            r.jobs.clock(r.t0, stamp("2026-11-30T10:00:00.5Z"));
            let cron = cron::check(&cron::fields_of(expr)).cron.expect("pattern");
            let spec = Box::new(CronSpec {
                text: expr.to_string(),
                cron,
            });
            let id = r
                .jobs
                .add(
                    Draft::default(),
                    out(Qos::AtMostOnce),
                    Schedule::Cron(spec),
                    None,
                    connected,
                    r.t0,
                )
                .expect("added");
            Self { r, id }
        }

        /// The requests that wait, answered like the window does, at `t0 + at`.
        fn answer(&mut self, at: Duration) -> Vec<Request> {
            let reqs = self.r.jobs.take_requests();
            for q in &reqs {
                let got =
                    cron::occurrences(&q.cron, &jiff::tz::TimeZone::UTC, q.after, cron::MAX_TIMES);
                self.r
                    .jobs
                    .cron_result(q.job, q.run, q.rev, got, self.r.t0 + at);
            }
            reqs
        }

        fn queue(&self) -> Vec<String> {
            self.r
                .jobs
                .get(self.id)
                .expect("job")
                .cron
                .times
                .iter()
                .map(|o| o.full.clone())
                .collect()
        }

        /// A wake-up at `t0 + at`. The publishes that go out get their result at once. Returns
        /// how many went out.
        fn fire(&mut self, at: Duration) -> usize {
            let sent = self.r.tick(at);
            for op in &sent {
                self.r.jobs.on_result(*op, &PublishResult::Sent);
            }
            sent.len()
        }

        fn wall(&self, at: Duration) -> Timestamp {
            self.r.jobs.wall(self.r.t0 + at)
        }
    }

    #[test]
    fn a_cron_job_asks_from_now_and_fires_each_time_once() {
        let mut c = CronRig::new("* * * * * *", true);
        let reqs = c.answer(Duration::ZERO);
        // Lookback 0: the request starts at the start time, not before.
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].after, stamp("2026-11-30T10:00:00.5Z"));
        assert_eq!(c.queue().len(), cron::MAX_TIMES);
        assert_eq!(c.queue()[0], "Mon 30 Nov 2026 10:00:01");
        // The first time is 0.5 s away.
        assert_eq!(c.r.jobs.next_wake(), Some(c.r.t0 + ms(500)));
        assert_eq!(c.fire(ms(400)), 0, "fired before its time");
        assert_eq!(c.fire(ms(510)), 1);
        // The same time never fires twice.
        assert_eq!(c.fire(ms(520)), 0);
        assert_eq!(c.fire(ms(1510)), 1);
        assert_eq!(c.queue()[0], "Mon 30 Nov 2026 10:00:03");
        assert_eq!(c.r.counts(c.id).skipped, 0);
    }

    #[test]
    fn a_cron_job_fills_its_times_before_the_last_one_is_used() {
        let mut c = CronRig::new("* * * * * *", true);
        c.answer(Duration::ZERO);
        // Seven times are left after the first fire: no new request.
        c.fire(ms(510));
        assert!(c.r.jobs.take_requests().is_empty());
        // At one time left a request starts from the last handled time. The old times stay.
        for k in 1..7 {
            c.fire(ms(510) + Duration::from_secs(k));
        }
        let reqs = c.r.jobs.take_requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].after, stamp("2026-11-30T10:00:07.01Z"));
        assert_eq!(c.queue().len(), 1, "the times are not cleared");
        // Only one request at a time.
        c.fire(ms(510) + Duration::from_secs(7));
        assert!(c.r.jobs.take_requests().is_empty());
    }

    #[test]
    fn a_cron_time_that_is_more_than_two_seconds_late_is_skipped() {
        let mut c = CronRig::new("* * * * * *", true);
        c.answer(Duration::ZERO);
        // 10:00:02.9: the times :01 and :02 are due. :01 is 1.9 s late, so it goes out, and :02
        // is skipped (never a burst).
        assert_eq!(c.fire(ms(2400)), 1);
        assert_eq!(c.r.counts(c.id).skipped, 1);
        // A long delay (the computer slept): nothing goes out.
        let mut c = CronRig::new("* * * * * *", true);
        c.answer(Duration::ZERO);
        assert_eq!(c.fire(Duration::from_secs(5)), 0);
        assert_eq!(c.r.counts(c.id).skipped, 5);
    }

    #[test]
    fn a_result_after_a_newer_request_is_dropped() {
        let mut c = CronRig::new("* * * * * *", true);
        let old = c.r.jobs.take_requests();
        // A clock jump asks again.
        assert!(
            c.r.jobs
                .clock(c.r.t0 + ms(100), stamp("2026-11-30T10:30:00Z"))
        );
        let got = cron::occurrences(&old[0].cron, &jiff::tz::TimeZone::UTC, old[0].after, 8);
        assert!(
            !c.r.jobs
                .cron_result(old[0].job, old[0].run, old[0].rev, got, c.r.t0)
        );
        assert!(c.queue().is_empty());
        let reqs = c.answer(ms(100));
        assert_eq!(reqs.len(), 1);
        // The request looks back 2 s: 10:29:59 is 1.1 s late and still goes out.
        assert_eq!(c.queue()[0], "Mon 30 Nov 2026 10:29:59");
    }

    #[test]
    fn a_refresh_keeps_a_lookback_of_two_seconds_and_does_not_skip_a_due_time() {
        let mut c = CronRig::new("0 * * * * *", true);
        c.answer(Duration::ZERO);
        // The times were asked for 5 minutes ago: the next wake-up asks again, 1.1 s before
        // 10:05:00.
        c.r.jobs.list[0].cron.refreshed = c.r.t0.checked_sub(CRON_REFRESH).expect("time");
        let at = Duration::from_secs(298) + ms(900);
        c.r.jobs.clock(c.r.t0 + at, c.wall(at));
        c.fire(at);
        let reqs = c.r.jobs.take_requests();
        assert_eq!(reqs.len(), 1);
        // The request starts 2 s before now. The time 10:05:00 is 0.6 s away, so it is in the answer.
        assert_eq!(reqs[0].after, c.wall(at).checked_sub(GRACE).expect("time"));
        let got = cron::occurrences(&reqs[0].cron, &jiff::tz::TimeZone::UTC, reqs[0].after, 8);
        assert_eq!(got[0].full, "Mon 30 Nov 2026 10:05:00");
        // The refresh cleared the times: the job is silent until the answer comes.
        assert!(c.queue().is_empty());
        c.r.jobs
            .cron_result(reqs[0].job, reqs[0].run, reqs[0].rev, got, c.r.t0 + at);
        assert_eq!(c.fire(at + ms(700)), 1);
    }

    #[test]
    fn a_clock_that_goes_back_never_sends_a_time_again() {
        let mut c = CronRig::new("* * * * * *", true);
        c.answer(Duration::ZERO);
        c.fire(ms(510));
        c.fire(ms(1510));
        c.fire(ms(2510));
        let last = stamp("2026-11-30T10:00:03Z");
        assert_eq!(
            c.r.jobs.get(c.id).expect("job").cron.last_handled,
            Some(last)
        );
        // The wall clock goes back one hour.
        let back = stamp("2026-11-30T09:00:03.2Z");
        assert!(c.r.jobs.clock(c.r.t0 + ms(2700), back));
        let reqs = c.r.jobs.take_requests();
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            reqs[0].after, last,
            "the request starts at the last handled time"
        );
        let j = c.r.jobs.get(c.id).expect("job");
        let waits = c.r.jobs.waits_for_clock(j, c.r.t0 + ms(2700));
        assert!(waits);
        assert_eq!(
            job_line(j, Some("x"), waits),
            "Waiting: the clock went back · 3 sent"
        );
        assert!(c.queue().is_empty());
        // A slow answer with old times: they are dropped.
        let old = cron::occurrences(
            &reqs[0].cron,
            &jiff::tz::TimeZone::UTC,
            stamp("2026-11-30T09:00:00Z"),
            8,
        );
        c.r.jobs.cron_result(
            reqs[0].job,
            reqs[0].run,
            reqs[0].rev,
            old,
            c.r.t0 + ms(2700),
        );
        assert!(c.queue().is_empty(), "{:?}", c.queue());
        // The right answer starts after the last handled time (10:00:04). Nothing goes out
        // while the wall clock is one hour before it.
        c.r.jobs.take_requests();
        let rev = c.r.jobs.get(c.id).expect("job").cron.rev;
        let got = cron::occurrences(&reqs[0].cron, &jiff::tz::TimeZone::UTC, last, 8);
        c.r.jobs
            .cron_result(reqs[0].job, reqs[0].run, rev, got, c.r.t0 + ms(2700));
        assert_eq!(c.fire(ms(3700)), 0);
        assert_eq!(c.fire(ms(60_000)), 0);
    }

    #[test]
    fn a_clock_that_jumps_forward_asks_again_from_the_new_time() {
        let mut c = CronRig::new("0 0 9 * * *", true);
        c.answer(Duration::ZERO);
        // The next time is a day away: the wake-up is the check of the clock.
        assert_eq!(c.r.jobs.next_wake(), Some(c.r.t0 + MAX_WAIT));
        // The computer slept for a day: the monotonic clock moved 1 s, the wall clock a day.
        let wall = stamp("2026-12-01T10:00:01Z");
        assert!(c.r.jobs.clock(c.r.t0 + Duration::from_secs(1), wall));
        let reqs = c.r.jobs.take_requests();
        assert_eq!(reqs[0].after, wall.checked_sub(GRACE).expect("time"));
        // An ordinary wake-up is no jump.
        assert!(!c.r.jobs.clock(
            c.r.t0 + Duration::from_secs(2),
            wall.checked_add(Duration::from_secs(1)).expect("time")
        ));
        assert!(c.r.jobs.take_requests().is_empty());
    }

    #[test]
    fn a_running_cron_job_wakes_the_scheduler_at_least_every_60_seconds() {
        let mut c = CronRig::new("0 0 0 1 1 *", true);
        // Before the answer: the job has no time, and still a wake-up is due.
        assert_eq!(c.r.jobs.next_wake(), Some(c.r.t0 + MAX_WAIT));
        c.answer(Duration::ZERO);
        assert_eq!(c.r.jobs.next_wake(), Some(c.r.t0 + MAX_WAIT));
        // A wake-up moves the next check on, and sends nothing.
        assert_eq!(c.fire(MAX_WAIT), 0);
        assert_eq!(
            c.r.jobs.next_wake(),
            Some(c.r.t0 + MAX_WAIT + MAX_WAIT).map(|t| t.max(c.r.t0 + MAX_WAIT + WAKE_GAP))
        );
        // Paused: no wake-up.
        c.r.jobs.pause(c.id);
        assert_eq!(c.r.jobs.next_wake(), None);
    }

    #[test]
    fn a_cron_job_that_starts_offline_waits_and_asks_at_the_connection() {
        let mut c = CronRig::new("* * * * * *", false);
        assert_eq!(c.r.state(c.id), State::Waiting);
        assert!(c.r.jobs.take_requests().is_empty());
        assert_eq!(c.r.jobs.next_wake(), None);
        c.r.jobs.connection_changed(true, c.r.t0 + ms(100));
        let reqs = c.answer(ms(100));
        assert_eq!(reqs[0].after, stamp("2026-11-30T10:00:00.6Z"));
        assert_eq!(c.r.state(c.id), State::Running);
        // Pause and Resume ask again from now (lookback 0).
        c.r.jobs.pause(c.id);
        c.r.jobs.resume(c.id, true, c.r.t0 + ms(5100));
        let reqs = c.answer(ms(5100));
        assert_eq!(reqs[0].after, stamp("2026-11-30T10:00:05.6Z"));
        // A disconnect makes it wait, and the next connection asks again.
        c.r.jobs.connection_changed(false, c.r.t0 + ms(6000));
        assert_eq!(c.r.jobs.next_wake(), None);
        assert!(c.r.jobs.take_requests().is_empty());
    }

    #[test]
    fn a_pattern_with_no_time_finishes_the_job_and_all_stale_times_ask_again() {
        let mut c = CronRig::new("0 0 0 30 2 *", true);
        let reqs = c.r.jobs.take_requests();
        assert!(
            c.r.jobs
                .cron_result(reqs[0].job, reqs[0].run, reqs[0].rev, Vec::new(), c.r.t0)
        );
        assert_eq!(c.r.state(c.id), State::Finished);
        let line = job_line(c.r.jobs.get(c.id).expect("job"), None, false);
        assert_eq!(line, "Finished: 0 sent · No more times");
        // Restart asks again and clears the note.
        c.r.jobs.resume(c.id, true, c.r.t0);
        assert!(c.r.jobs.get(c.id).expect("job").note.is_none());
        // All times of an answer are past: the job asks again from now.
        let mut c = CronRig::new("* * * * * *", true);
        let reqs = c.r.jobs.take_requests();
        let old = cron::occurrences(
            &reqs[0].cron,
            &jiff::tz::TimeZone::UTC,
            stamp("2026-11-30T09:00:00Z"),
            8,
        );
        c.r.jobs
            .cron_result(reqs[0].job, reqs[0].run, reqs[0].rev, old, c.r.t0);
        let again = c.r.jobs.take_requests();
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].after, stamp("2026-11-30T10:00:00.5Z"));
        assert_eq!(c.r.state(c.id), State::Running);
    }

    #[test]
    fn the_row_of_a_cron_job_shows_its_pattern_and_its_next_time() {
        let mut c = CronRig::new("0 0 9 * * MON-FRI", true);
        c.answer(Duration::ZERO);
        let j = c.r.jobs.get(c.id).expect("job");
        assert_eq!(j.cron_next_text(), Some("Tue 1 Dec 09:00:00"));
        assert_eq!(
            job_line(j, j.cron_next_text(), false),
            "next Tue 1 Dec 09:00:00 · 0 sent · Cron 0 0 9 * * MON-FRI"
        );
    }

    #[test]
    fn a_changed_schedule_starts_again_and_an_every_job_asks_for_no_times() {
        let mut c = CronRig::new("* * * * * *", true);
        c.answer(Duration::ZERO);
        c.fire(ms(510));
        let cron2 = cron::check(&cron::fields_of("*/5 * * * * *"))
            .cron
            .expect("pattern");
        c.r.jobs.change(
            c.id,
            Schedule::Cron(Box::new(CronSpec {
                text: "*/5 * * * * *".into(),
                cron: cron2,
            })),
            None,
            c.r.t0 + ms(600),
        );
        let reqs = c.answer(ms(600));
        assert_eq!(reqs[0].after, stamp("2026-11-30T10:00:01.1Z"));
        assert_eq!(c.queue()[0], "Mon 30 Nov 2026 10:00:05");
        // Every: no request ever.
        let e = c.r.add(ms(100), Qos::AtMostOnce, None);
        c.fire(ms(700));
        c.r.jobs.connection_changed(true, c.r.t0 + ms(800));
        assert!(c.r.jobs.take_requests().iter().all(|q| q.job != e));
    }

    #[test]
    fn a_step_back_of_the_clock_looks_back_by_nothing() {
        // `@hourly` started at 10:00:00.5. The clock then goes back to 10:00:01 (from 10:00:04.6).
        let mut c = CronRig::new("0 0 * * * *", true);
        c.answer(Duration::ZERO);
        assert!(
            c.r.jobs
                .clock(c.r.t0 + ms(4100), stamp("2026-11-30T10:00:01Z"))
        );
        let reqs = c.r.jobs.take_requests();
        // The time 10:00:00 is before the new "now": it is from the old clock, not a missed time.
        assert_eq!(reqs[0].after, stamp("2026-11-30T10:00:01Z"));
    }

    #[test]
    fn a_change_keeps_the_handled_time_and_drops_a_pending_answer_of_the_old_schedule() {
        let mut c = CronRig::new("* * * * * *", true);
        c.answer(Duration::ZERO);
        c.fire(ms(510));
        let handled = c.r.jobs.get(c.id).expect("job").cron.last_handled;
        assert!(handled.is_some());
        // A change of "Stop after" only: the same pattern, the handled time stays.
        let same = c.r.jobs.get(c.id).expect("job").schedule.clone();
        c.r.jobs.change(c.id, same, Some(5), c.r.t0 + ms(600));
        assert_eq!(c.r.jobs.get(c.id).expect("job").cron.last_handled, handled);
        // A request is pending. The job becomes an Every job: the answer is dropped, and an empty
        // one does not finish the job.
        let old = c.r.jobs.take_requests();
        c.r.jobs
            .change(c.id, Schedule::Every(ms(200)), None, c.r.t0 + ms(700));
        assert!(
            !c.r.jobs
                .cron_result(old[0].job, old[0].run, old[0].rev, Vec::new(), c.r.t0)
        );
        assert_eq!(c.r.state(c.id), State::Running);
    }

    #[test]
    fn the_clock_back_note_shows_only_while_the_last_handled_time_is_ahead() {
        let mut c = CronRig::new("* * * * * *", true);
        c.answer(Duration::ZERO);
        c.fire(ms(510));
        c.fire(ms(1510));
        c.fire(ms(2510));
        let waits = |c: &CronRig, at: Duration| {
            c.r.jobs
                .waits_for_clock(c.r.jobs.get(c.id).expect("job"), c.r.t0 + at)
        };
        assert!(!waits(&c, ms(2600)));
        // A step back to 10:00:06 (from 10:00:10): the last handled time (:03) is behind it.
        c.r.jobs
            .clock(c.r.t0 + ms(9500), stamp("2026-11-30T10:00:06Z"));
        assert!(!waits(&c, ms(9500)));
        // A step back to 10:00:01: the clock must pass :03 first.
        c.r.jobs
            .clock(c.r.t0 + ms(12_000), stamp("2026-11-30T10:00:01Z"));
        assert!(waits(&c, ms(12_000)));
        // A step forward to 10:00:30 and the note is gone, with no flag to clear.
        c.r.jobs
            .clock(c.r.t0 + ms(13_000), stamp("2026-11-30T10:00:30Z"));
        assert!(!waits(&c, ms(13_000)));
        // A resumed job: Pause, a step back, Resume.
        c.r.jobs.pause(c.id);
        c.r.jobs
            .clock(c.r.t0 + ms(14_000), stamp("2026-11-30T10:00:01Z"));
        c.r.jobs.resume(c.id, true, c.r.t0 + ms(14_000));
        assert!(waits(&c, ms(14_000)));
    }

    #[test]
    fn small_steps_of_the_wall_clock_add_up_against_one_anchor() {
        let mut c = CronRig::new("0 0 12 * * *", true);
        c.answer(Duration::ZERO);
        // 1.5 s, then another 1.5 s: each step is under 2 s, the sum is not.
        assert!(
            !c.r.jobs
                .clock(c.r.t0 + ms(1000), stamp("2026-11-30T10:00:02.5Z"))
        );
        assert!(c.r.jobs.take_requests().is_empty());
        assert!(
            c.r.jobs
                .clock(c.r.t0 + ms(2000), stamp("2026-11-30T10:00:05Z"))
        );
        assert_eq!(c.r.jobs.take_requests().len(), 1);
    }
}
