//! Scheduled publish in the window: the scheduler task, the Schedule dialog, the Scheduled
//! section of the left pane and the status bar button. The rules are in `crate::schedule`.
//!
//! One task runs only while a job is Running. It sleeps until the earliest due time (at most 60 s
//! at a time), publishes all due jobs in one update, and sleeps again. A change (start, pause,
//! remove, connection) drops the task and starts a new one, so an idle app has none.

use gpui_kit::component::IndexPath;
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::searchable_list::SearchableListItem;
use gpui_kit::component::tooltip::Tooltip;

use super::*;
use crate::composer::Draft;
use crate::cron::{self, Field, Fields, Occurrence};
use crate::schedule::{self, CronSpec, JobList, Schedule, Skip, State, Unit};
use jiff::Timestamp;
use navigator_core::net::Outgoing;

/// One wake-up publishes for at most this long (plan 4.4, "Frame budget").
const TICK_BUDGET: Duration = Duration::from_millis(1);
/// The Scheduled rows redraw for the counts at most this often.
const SECTION_REDRAW: Duration = Duration::from_secs(1);
/// The preview of the Cron builder waits this long after the last edit.
const PREVIEW_DEBOUNCE: Duration = Duration::from_millis(300);
/// Height of the header of the Scheduled section (design pixels).
const SCHED_HEADER_H: f32 = 28.;
/// The Scheduled section takes at most this part of the pane height.
const SCHED_MAX_PART: f32 = 0.4;
/// The title bar and the status bar (design pixels): the left pane is the window without them.
const CHROME_H: f32 = 64.;

/// The jobs, their one task and the redraw state.
pub(super) struct Sched {
    pub(super) jobs: JobList,
    /// The `(generation, attempt)` of the connection that the jobs run on. `None`: no publish.
    wave: Option<(u64, u64)>,
    /// The generation that the user disconnected. A `Connected` status of it (a handshake that
    /// ended after the click) does not start the jobs.
    blocked_gen: Option<u64>,
    /// The one scheduler task. `None` when no job is Running.
    pub(super) task: Option<Task<()>>,
    /// Holds off App Nap on macOS while a job runs.
    nap: Option<ActivityGuard>,
    pub(super) last_ui: Option<Instant>,
    /// A timer waits to redraw the section for the counts of the last second.
    pub(super) poke_due: bool,
    /// A result changed a job: the task starts again at the end of the event batch.
    rearm_pending: bool,
    seen_rev: u64,
    /// The Scheduled section (the status bar button moves the focus here).
    pub(super) focus: FocusHandle,
}

impl Sched {
    pub(super) fn new(cx: &mut App) -> Self {
        Self {
            jobs: JobList::new(),
            wave: None,
            blocked_gen: None,
            task: None,
            nap: None,
            last_ui: None,
            poke_due: false,
            rearm_pending: false,
            seen_rev: 0,
            focus: cx.focus_handle(),
        }
    }
}

/// The Scheduled section of the left pane, as a cached view: a flood of messages redraws the main
/// view each frame, and this section changes at most once a second.
pub(super) struct ScheduledList {
    pub(super) app: WeakEntity<Navigator>,
}

impl Render for ScheduledList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match self.app.upgrade() {
            Some(app) => app.update(cx, |v, cx| v.render_scheduled(window, cx)),
            None => div().into_any_element(),
        }
    }
}

impl Navigator {
    // -----------------------------------------------------------------------------------------
    // Connection and scheduler task
    // -----------------------------------------------------------------------------------------

    /// The live status says Connected, with the attempt that the jobs know.
    fn sched_live(&self) -> bool {
        let s = self.net.status.borrow();
        s.state == ConnState::Connected && self.sched.wave == Some((s.generation, s.attempt))
    }

    /// The QoS 1 limit of the jobs: at most half of the broker window (see `schedule::qos1_cap`).
    fn sched_qos1_cap(&self) -> usize {
        let window = match self.details.current(&self.status) {
            Some(d) => d.v5.as_ref().map_or(16, |v| v.receive_max),
            None if self.conn_protocol == Protocol::V311 => 16,
            // MQTT 5: the CONNACK facts have not come yet.
            None => 1,
        };
        schedule::qos1_cap(window)
    }

    /// The connection status changed. A new attempt or the loss of the connection ends the
    /// publishes in flight (they become unknown). A new `Connected` attempt checks every job
    /// again against the limits of that connection.
    pub(super) fn sched_connection(&mut self, cx: &mut Context<Self>) {
        let wave = (self.status.state == ConnState::Connected
            && self.sched.blocked_gen != Some(self.status.generation))
        .then_some((self.status.generation, self.status.attempt));
        if wave == self.sched.wave {
            // A user disconnect blocked the jobs before this status: stop a task that has no job.
            if self.sched.task.is_some() && self.sched.jobs.next_wake().is_none() {
                self.sched_after(cx);
            }
            return;
        }
        self.sched.wave = wave;
        self.sched_clock(cx);
        self.sched
            .jobs
            .connection_changed(wave.is_some(), Instant::now());
        if wave.is_some() {
            self.sched_check_jobs(None);
        }
        self.sched_after(cx);
    }

    /// A user action ends the connection: no publish goes out from now on, before the status
    /// comes.
    pub(super) fn sched_block(&mut self, cx: &mut Context<Self>) {
        self.sched.blocked_gen = Some(self.gate.generation());
        if self.sched.wave.take().is_some() {
            self.sched.jobs.connection_changed(false, Instant::now());
        }
        self.sched_after(cx);
    }

    /// The message of `draft` for a job, checked with the live connection and the limits of a
    /// job. `Err` is the text for the user.
    fn sched_check(&self, draft: &Draft) -> Result<Outgoing, String> {
        if draft.size() > schedule::MAX_DRAFT_BYTES {
            return Err("The message is too large to schedule (the text is over 512 KiB).".into());
        }
        let out = self.checked_outgoing(draft, 0)?;
        if navigator_core::publish::encoded_size(&out) > schedule::MAX_MESSAGE_BYTES {
            return Err("The message is too large to schedule (the limit is 256 KiB).".into());
        }
        Ok(out)
    }

    /// Checks the jobs again with the live connection (the protocol and the broker limit): all
    /// of them, or only `one`. A job that fails stops with the reason. MQTT 3.1.1 drops the
    /// properties. Finished and Stopped jobs stay as they are: Resume checks them.
    fn sched_check_jobs(&mut self, one: Option<u64>) {
        let checked: Vec<(u64, Result<Outgoing, String>)> = self
            .sched
            .jobs
            .list
            .iter()
            .filter(|j| matches!(j.state, State::Running | State::Waiting | State::Paused))
            .filter(|j| one.is_none_or(|id| id == j.id))
            .map(|j| (j.id, self.sched_check(&j.draft)))
            .collect();
        for (id, result) in checked {
            match result.and_then(|out| self.sched.jobs.set_out(id, out)) {
                Ok(()) => {}
                Err(why) => self.sched.jobs.stop(id, why),
            }
        }
    }

    /// After a change of the jobs: the task starts again, and the window draws.
    fn sched_after(&mut self, cx: &mut Context<Self>) {
        self.sched_rearm(cx);
        cx.notify();
    }

    /// Starts the scheduler task again for the new earliest due time. With no Running job no
    /// task exists. Do not call it from the task itself: `sched_rearm_later` does.
    fn sched_rearm(&mut self, cx: &mut Context<Self>) {
        self.sched_requests(cx);
        self.sched.task = None;
        if self.sched.jobs.next_wake().is_none() {
            self.sched.nap = None;
            return;
        }
        if self.sched.nap.is_none() {
            self.sched.nap = Some(
                cx.background_executor()
                    .prevent_app_nap("Scheduled publish"),
            );
        }
        self.sched.task = Some(cx.spawn(async move |this, cx| {
            loop {
                let Ok(Some(wake)) = this.update(cx, |v, _| v.sched.jobs.next_wake()) else {
                    break;
                };
                let wait = wake.saturating_duration_since(Instant::now());
                if !wait.is_zero() {
                    cx.background_executor()
                        .timer(wait.min(schedule::MAX_WAIT))
                        .await;
                    // A long wait takes several steps.
                    if Instant::now() < wake {
                        continue;
                    }
                }
                if this.update(cx, |v, cx| v.sched_wake(cx)).is_err() {
                    break;
                }
            }
        }));
    }

    /// Gives the two clocks to the jobs. A jump of the wall clock makes Cron jobs ask again: the
    /// requests start now, also when the action that called this fails later.
    fn sched_clock(&mut self, cx: &mut Context<Self>) {
        if self.sched.jobs.clock(Instant::now(), Timestamp::now()) {
            self.sched_after(cx);
        }
    }

    /// Starts the background calculations that Cron jobs wait for. The time zone is read there,
    /// never on the UI thread.
    fn sched_requests(&mut self, cx: &mut Context<Self>) {
        for q in self.sched.jobs.take_requests() {
            let (job, run, rev) = (q.job, q.run, q.rev);
            cx.spawn(async move |this, cx| {
                let times = cx
                    .background_executor()
                    .spawn(async move {
                        let tz = jiff::tz::TimeZone::system();
                        cron::occurrences(&q.cron, &tz, q.after, cron::MAX_TIMES)
                    })
                    .await;
                this.update(cx, |v, cx| v.sched_cron_result(job, run, rev, times, cx))
                    .ok();
            })
            .detach();
        }
    }

    /// The next times of a Cron job came.
    fn sched_cron_result(
        &mut self,
        job: u64,
        run: u64,
        rev: u64,
        times: Vec<Occurrence>,
        cx: &mut Context<Self>,
    ) {
        // The clocks first: a step of the wall clock since the request makes this answer old
        // (the check asks again, and the answer is dropped by its revision).
        self.sched_clock(cx);
        let (list_rev, wake) = (self.sched.jobs.rev, self.sched.jobs.next_wake());
        if !self
            .sched
            .jobs
            .cron_result(job, run, rev, times, Instant::now())
        {
            return;
        }
        if self.sched.jobs.rev != list_rev || self.sched.jobs.next_wake() != wake {
            // A new next time (or a state change): the task starts again.
            self.sched_after(cx);
        }
        // The row shows the next time: the Scheduled section draws again (at most once a second).
        self.sched_poke(false, cx);
        self.sched_requests(cx);
    }

    fn sched_rearm_later(&self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            this.update(cx, |v, cx| v.sched_after(cx)).ok();
        });
    }

    /// The task woke up: every job that is due publishes. One anchor, one redraw.
    fn sched_wake(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        // A step of the wall clock (set, or asleep) makes Cron jobs ask again, before they fire.
        self.sched.jobs.clock(now, Timestamp::now());
        if !self.sched_live() {
            // The status has not come yet (or it was a race): wait for the connection.
            self.sched.wave = None;
            self.sched.jobs.connection_changed(false, now);
            self.sched_rearm_later(cx);
            return;
        }
        let rev = self.sched.jobs.rev;
        self.sched.jobs.qos1_cap = self.sched_qos1_cap();
        let mut jobs = std::mem::take(&mut self.sched.jobs);
        self.capture_anchor();
        jobs.tick(now, &mut |out| {
            // The connection can end between two jobs of one batch.
            if now.elapsed() > TICK_BUDGET || !self.sched_live() {
                return Err(Skip);
            }
            self.publish_outgoing(out.clone()).map_err(|_| Skip)
        });
        self.restore_anchor();
        self.sched.jobs = jobs;
        self.sched_requests(cx);
        // `record_sent` adds rows without a merge: the batch eviction must run.
        if self.store.has_work() {
            self.kick_work();
        }
        // The sent rows show in the list.
        cx.notify();
        self.sched_poke(self.sched.jobs.rev != rev, cx);
        if self.sched.jobs.next_wake().is_none() {
            self.sched_rearm_later(cx);
        }
    }

    /// The Scheduled section draws again: at once for a change of a row, else at most once a
    /// second (the counts and the next times). A change inside that second draws when the second
    /// ends: one timer, started by the change.
    fn sched_poke(&mut self, structural: bool, cx: &mut Context<Self>) {
        if structural {
            cx.notify();
            return;
        }
        let since = self.sched.last_ui.map_or(SECTION_REDRAW, |t| t.elapsed());
        if since >= SECTION_REDRAW {
            self.sched.last_ui = Some(Instant::now());
            self.sched_view.update(cx, |_, cx| cx.notify());
        } else if !self.sched.poke_due {
            self.sched.poke_due = true;
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SECTION_REDRAW - since).await;
                this.update(cx, |v, cx| {
                    v.sched.poke_due = false;
                    if v.sched.jobs.list.is_empty() {
                        return;
                    }
                    v.sched.last_ui = Some(Instant::now());
                    v.sched_view.update(cx, |_, cx| cx.notify());
                })
                .ok();
            })
            .detach();
        }
    }

    /// A result of the net thread, also of an older connection.
    pub(super) fn sched_result(
        &mut self,
        op_id: u64,
        result: &navigator_core::net::PublishResult,
        cx: &mut Context<Self>,
    ) {
        let rev = self.sched.jobs.rev;
        if !self.sched.jobs.on_result(op_id, result) {
            return;
        }
        if self.sched.jobs.rev != rev {
            // The batch of events ends with `sched_flush`: one new task and one redraw.
            self.sched.rearm_pending = true;
        } else {
            self.sched_poke(false, cx);
        }
    }

    /// The end of a batch of net events: the task starts again if a result changed a job.
    pub(super) fn sched_flush(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.sched.rearm_pending) {
            self.sched_rearm(cx);
        }
    }

    /// Navigator render: true when a row, the theme or the zoom changed since the last call. The
    /// section then draws again.
    pub(super) fn sched_sig_changed(&mut self, theme: &Theme) -> bool {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (
            self.sched.jobs.rev,
            self.connected(),
            self.rem.to_bits(),
            theme.theme_name(),
            self.composer_protocol() == Protocol::V311,
        )
            .hash(&mut h);
        let sig = h.finish();
        std::mem::replace(&mut self.sched.seen_rev, sig) != sig
    }

    // -----------------------------------------------------------------------------------------
    // Actions
    // -----------------------------------------------------------------------------------------

    /// Starts a job. `Err` is the text for the dialog.
    pub(super) fn sched_start(
        &mut self,
        draft: Draft,
        schedule: Schedule,
        stop_after: Option<u32>,
        once: bool,
        cx: &mut Context<Self>,
    ) -> Result<u64, String> {
        if self.profile.is_none() {
            return Err("Choose a connection first.".into());
        }
        let out = self.sched_check(&draft)?;
        let live = self.sched_live();
        self.sched_clock(cx);
        let id = self
            .sched
            .jobs
            .add(draft, out, schedule, stop_after, live, Instant::now())?;
        if once && live {
            self.sched_run(id, false, cx);
        }
        self.sched_after(cx);
        Ok(id)
    }

    /// Sends one message of a job now ("Run now", "Publish once now"). `record`: the message goes
    /// to the Sent list of the composer.
    fn sched_run(&mut self, id: u64, record: bool, cx: &mut Context<Self>) {
        if !self.sched_live() {
            return;
        }
        self.sched.jobs.qos1_cap = self.sched_qos1_cap();
        let mut jobs = std::mem::take(&mut self.sched.jobs);
        self.capture_anchor();
        let sent = jobs.run_now(id, &mut |out| {
            self.publish_outgoing(out.clone()).map_err(|_| Skip)
        });
        self.restore_anchor();
        let draft = jobs
            .get(id)
            .filter(|_| sent && record)
            .map(|j| j.draft.clone());
        self.sched.jobs = jobs;
        if self.store.has_work() {
            self.kick_work();
        }
        if let Some(d) = draft {
            self.comp.update(cx, |c, cx| c.record_sent(d, cx));
        }
    }

    fn sched_change(
        &mut self,
        id: u64,
        schedule: Schedule,
        stop_after: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        self.sched_clock(cx);
        self.sched
            .jobs
            .change(id, schedule, stop_after, Instant::now());
        self.sched_after(cx);
    }

    fn sched_pause(&mut self, id: u64, cx: &mut Context<Self>) {
        self.sched.jobs.pause(id);
        self.sched_after(cx);
    }

    /// Resume, or Restart for a Finished job. The message is checked again with the live
    /// connection.
    fn sched_resume(&mut self, id: u64, cx: &mut Context<Self>) {
        let live = self.sched_live();
        self.sched_clock(cx);
        self.sched.jobs.resume(id, live, Instant::now());
        if live {
            self.sched_check_jobs(Some(id));
        }
        self.sched_after(cx);
    }

    pub(super) fn sched_pause_all(&mut self, cx: &mut Context<Self>) {
        self.sched.jobs.pause_all();
        self.sched_after(cx);
    }

    pub(super) fn sched_resume_all(&mut self, cx: &mut Context<Self>) {
        let live = self.sched_live();
        self.sched_clock(cx);
        self.sched.jobs.resume_all(live, Instant::now());
        if live {
            self.sched_check_jobs(None);
        }
        self.sched_after(cx);
    }

    fn sched_remove(&mut self, id: u64, cx: &mut Context<Self>) {
        self.sched.jobs.remove(id);
        self.sched_after(cx);
    }

    /// The jobs belong to the profile: a switch or a delete of the active profile removes them.
    pub(super) fn sched_clear(&mut self, cx: &mut Context<Self>) {
        self.sched.jobs.remove_all();
        self.sched_after(cx);
    }

    pub(super) fn confirm_remove_all_jobs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sched.jobs.list.is_empty() {
            return;
        }
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let weak = weak.clone();
            alert
                .title("Remove all scheduled jobs?")
                .description("The jobs stop. The messages that they sent stay in the list.")
                .confirm()
                .ok_text("Remove all")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Cancel")
                .on_ok(move |_, _, cx| {
                    weak.update(cx, |v, cx| v.sched_clear(cx)).ok();
                    true
                })
        });
    }

    /// Fills the composer with the message of a job. The old draft goes to Drafts.
    fn sched_open_in_composer(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(d) = self.sched.jobs.get(id).map(|j| j.draft.clone()) else {
            return;
        };
        self.comp.update(cx, |c, cx| {
            c.open_composer(window, cx);
            c.replace_composer(d, false, window, cx);
        });
    }

    // -----------------------------------------------------------------------------------------
    // The dialog
    // -----------------------------------------------------------------------------------------

    /// "Schedule…": a new job from the composer message `draft`.
    pub(super) fn open_schedule_dialog(
        &mut self,
        draft: Draft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let form = Form {
            edit: None,
            draft,
            kind: Kind::Every,
            interval: Duration::from_secs(5),
            cron: cron::fields_of(cron::DEFAULT_EXPR),
            stop_after: None,
        };
        self.open_schedule_form(form, window, cx);
    }

    /// "Change schedule…": the interval and the stop condition of a job.
    pub(super) fn sched_open_change(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(j) = self.sched.jobs.get(id) else {
            return;
        };
        let (kind, interval, cron_fields) = match &j.schedule {
            Schedule::Every(d) => (Kind::Every, *d, cron::fields_of(cron::DEFAULT_EXPR)),
            Schedule::Cron(c) => (Kind::Cron, Duration::from_secs(5), cron::fields_of(&c.text)),
        };
        let form = Form {
            edit: Some(id),
            draft: j.draft.clone(),
            kind,
            interval,
            cron: cron_fields,
            stop_after: j.stop_after,
        };
        self.open_schedule_form(form, window, cx);
    }

    fn open_schedule_form(&mut self, form: Form, window: &mut Window, cx: &mut Context<Self>) {
        if window.has_active_dialog(cx) {
            return;
        }
        let nav = cx.entity().downgrade();
        let has_profile = self.profile.is_some();
        let editing = form.edit.is_some();
        let comp = self.comp.clone();
        let dialog = cx.new(|cx| ScheduleDialog::new(nav, comp, form, has_profile, window, cx));
        let footer = cx.new(|cx| ScheduleFooter::new(dialog.clone(), cx));
        // The dialog focuses its first control: the interval (Every). The first control of the
        // Cron tab is the "Start from" list. The first field is the better start, so a Cron job
        // takes the focus there when the dialog builds for the first time.
        let first = std::cell::Cell::new(dialog.read(cx).kind == Kind::Cron);
        window.open_dialog(cx, move |d, window, cx| {
            if first.replace(false) {
                dialog.update(cx, |s, cx| {
                    s.fields[0].update(cx, |i, cx| i.focus(window, cx))
                });
            }
            d.title(if editing {
                "Change schedule"
            } else {
                "Schedule"
            })
            .w(ui(DIALOG_W).to_pixels(window.rem_size()))
            // The top stays where it is when the content grows.
            .margin_top(ui(DIALOG_TOP).to_pixels(window.rem_size()))
            // Confirm can only come from the ✕ of the header (the body has `DialogBody`): it
            // closes the dialog and never submits. Start and the inputs call `submit` themselves.
            .on_ok(|_, _, _| true)
            .child(dialog.clone())
            .footer(footer.clone())
        });
    }

    // -----------------------------------------------------------------------------------------
    // The Scheduled section
    // -----------------------------------------------------------------------------------------

    /// The height of the Scheduled section: the rows and the header, at most a part of the
    /// window. `None`: no job, no section.
    pub(super) fn sched_height(&self, window: &Window) -> Option<Pixels> {
        let n = self.sched.jobs.list.len();
        (n > 0).then(|| {
            let wanted = self.scaled(SCHED_HEADER_H + n as f32 * SUB_ROW_H);
            let pane = f32::from(window.viewport_size().height) - self.scaled(CHROME_H);
            px(wanted.min(pane.max(0.) * SCHED_MAX_PART))
        })
    }

    /// The clock text of a time on the monotonic clock.
    fn clock_text(&self, at: Instant) -> String {
        let wall = SystemTime::now() + at.saturating_duration_since(Instant::now());
        format_time(wall, self.utc_offset, false)
    }

    fn render_scheduled(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme().clone();
        let jobs = &self.sched.jobs;
        let live = self.sched_live();
        let any_running = jobs
            .list
            .iter()
            .any(|j| matches!(j.state, State::Running | State::Waiting));
        let any_paused = jobs.any_paused();
        let rows: Vec<AnyElement> = jobs
            .list
            .iter()
            .map(|j| self.job_row(j, live, &theme, cx))
            .collect();
        let bulk = if any_running {
            Some(("sched-pause-all", "Pause all", false))
        } else if any_paused {
            Some(("sched-resume-all", "Resume all", true))
        } else {
            None
        };
        v_flex()
            .id("scheduled")
            .key_context("Scheduled")
            .track_focus(&self.sched.focus)
            .size_full()
            .border_t_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .h(ui(SCHED_HEADER_H))
                    .flex_none()
                    .px_2()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .text_xs()
                            .text_color(theme.muted_foreground)
                            .child(format!("Scheduled ({})", jobs.list.len())),
                    )
                    .children(bulk.map(|(id, label, resume)| {
                        Button::new(id)
                            .ghost()
                            .xsmall()
                            .label(label)
                            .on_click(cx.listener(move |v, _, _, cx| {
                                if resume {
                                    v.sched_resume_all(cx);
                                } else {
                                    v.sched_pause_all(cx);
                                }
                            }))
                    })),
            )
            .child(
                v_flex()
                    .id("scheduled-rows")
                    .flex_1()
                    .min_h_0()
                    .px_2()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .into_any_element()
    }

    fn job_row(
        &self,
        j: &schedule::Job,
        live: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = j.id;
        let row_id = ("job", id as usize);
        let next = (j.state == State::Running)
            .then(|| match j.schedule {
                Schedule::Every(_) => Some(self.clock_text(j.next)),
                Schedule::Cron(_) => j.cron_next_text().map(str::to_string),
            })
            .flatten();
        let waits = self.sched.jobs.waits_for_clock(j, Instant::now());
        let line = schedule::job_line(j, next.as_deref(), waits);
        let problem = matches!(j.state, State::Stopped(_));
        let dot = match j.state {
            State::Running => Some(theme.success),
            State::Paused | State::Waiting => Some(theme.muted_foreground),
            State::Stopped(_) => Some(theme.danger),
            State::Finished => None,
        };
        let v3_note = self.composer_protocol() == Protocol::V311
            && crate::composer::property_count(&j.draft) > 0;
        let tip = job_tooltip(j, &line, v3_note);
        let can_run = live && !matches!(j.state, State::Stopped(_) | State::Finished);
        let (state, weak) = (j.state.clone(), cx.entity().downgrade());
        let section = self.sched.focus.clone();
        let menu = div()
            .id(("job-menu-wrap", id as usize))
            .flex_none()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                Button::new(("job-menu", id as usize))
                    .debug_selector(move || format!("job-menu-{id}"))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Ellipsis)
                    .tab_stop(true)
                    .tooltip("Job actions")
                    .dropdown_menu(move |menu, _, _| {
                        // A closed menu gives the focus to this handle. Else no control has it.
                        let menu = menu.action_context(section.clone());
                        let item = |label: &'static str,
                                    run: fn(
                            &mut Navigator,
                            u64,
                            &mut Window,
                            &mut Context<Navigator>,
                        )| {
                            let weak = weak.clone();
                            PopupMenuItem::new(label).on_click(move |_, window, cx| {
                                weak.update(cx, |v, cx| run(v, id, window, cx)).ok();
                            })
                        };
                        let first = match state {
                            State::Running | State::Waiting => {
                                item("Pause", |v, id, _, cx| v.sched_pause(id, cx))
                            }
                            State::Paused | State::Stopped(_) => {
                                item("Resume", |v, id, _, cx| v.sched_resume(id, cx))
                            }
                            State::Finished => {
                                item("Restart", |v, id, _, cx| v.sched_resume(id, cx))
                            }
                        };
                        menu.item(first)
                            .item(
                                item("Run now", |v, id, _, cx| {
                                    v.sched_run(id, true, cx);
                                    v.sched_after(cx);
                                })
                                .disabled(!can_run),
                            )
                            .item(item("Open in composer", |v, id, w, cx| {
                                v.sched_open_in_composer(id, w, cx)
                            }))
                            .item(item("Change schedule…", |_, id, w, cx| {
                                // The menu closes first and gives the focus to the section.
                                // The dialog then gives it back to the section.
                                cx.defer_in(w, move |v, w, cx| v.sched_open_change(id, w, cx));
                            }))
                            .separator()
                            .item(item("Remove", |v, id, _, cx| v.sched_remove(id, cx)).danger())
                    }),
            );
        let first_line = h_flex()
            .w_full()
            .gap_2()
            .child(match dot {
                Some(c) => div()
                    .flex_none()
                    .size_2()
                    .rounded_full()
                    .bg(c)
                    .into_any_element(),
                None => div().flex_none().size_2().into_any_element(),
            })
            .child(
                div()
                    // The tooltip is on the text, not on the `⋯` button: it must not cover the menu.
                    .id(("job-topic", id as usize))
                    .tooltip({
                        let tip = tip.clone();
                        move |window, cx| Tooltip::new(tip.clone()).build(window, cx)
                    })
                    .flex_1()
                    .min_w_0()
                    .font_family(theme.mono_font_family.clone())
                    .text_sm()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(safe(&j.out.topic.clone().into())),
            )
            .when(j.out.qos == Qos::AtLeastOnce, |d| {
                d.child(Tag::secondary().xsmall().child("Q1"))
            })
            // MQTT 3.1.1 sends no properties: the tooltip tells it in full.
            .when(v3_note, |d| {
                let fill = theme.warning;
                let text = readable_on(fill, theme.foreground, theme.background);
                d.child(
                    Tag::custom(fill, text, fill)
                        .xsmall()
                        .child("No properties"),
                )
            })
            .child(menu);
        ListItem::new(row_id)
            .debug_selector(move || format!("job-{id}"))
            .w_full()
            .h(ui(SUB_ROW_H))
            .flex_none()
            .overflow_hidden()
            .rounded_sm()
            .px_2()
            .py_0p5()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .w_full()
                    .child(first_line)
                    .child(
                        div()
                            .id(("job-line", id as usize))
                            .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                            .w_full()
                            .text_xs()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_color(if problem {
                                theme.danger
                            } else {
                                theme.muted_foreground
                            })
                            .child(line),
                    ),
            )
            .into_any_element()
    }

    /// The status bar button: while a job is Running or Waiting. A click moves the focus to the
    /// Scheduled section.
    pub(super) fn sched_status_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let n = self.sched.jobs.active();
        (n > 0).then(|| {
            Button::new("scheduled-status")
                .debug_selector(|| "scheduled-status".into())
                .ghost()
                .xsmall()
                .icon(gpui_kit::assets::IconName::Timer)
                .label(format!("{n} scheduled"))
                .tooltip("Show the scheduled jobs")
                .on_click(cx.listener(|v, _, window, cx| v.sched.focus.focus(window, cx)))
                .into_any_element()
        })
    }
}

/// The tooltip of a row: the message and the state.
fn job_tooltip(j: &schedule::Job, line: &str, v3_note: bool) -> String {
    let o = &j.out;
    let mut text = line.to_string();
    // A Stopped row shows the reason only: the counts are here.
    if matches!(j.state, State::Stopped(_)) {
        text += &format!("\n{}", schedule::counts_text(&j.counts));
    }
    text += &format!(
        "\n{}",
        crate::inspector::meta_line(o.qos, o.retain, o.payload.len(), o.payload.len(), false)
    );
    let shown = match std::str::from_utf8(&o.payload) {
        Ok(t) => t.chars().take(200).collect::<String>(),
        Err(_) => navigator_core::publish::to_hex(&o.payload[..o.payload.len().min(100)]),
    };
    if !shown.is_empty() {
        text += &format!("\n{}", display_safe(&shown));
    }
    if v3_note {
        text += "\nMQTT 3.1.1: properties are not sent.";
    }
    text
}

// ---------------------------------------------------------------------------------------------
// The Schedule dialog
// ---------------------------------------------------------------------------------------------

/// The width of the dialog (design pixels). The body scrolls and the footer stays.
const DIALOG_W: f32 = 640.;
/// The distance of the dialog from the top of the window (design pixels).
const DIALOG_TOP: f32 = 40.;
/// The width of one Cron field (design pixels): six of them and the gaps fit in the dialog.
const CRON_FIELD_W: f32 = 94.;

/// What the dialog starts from.
struct Form {
    /// The job that "Change schedule…" edits. `None`: a new job.
    edit: Option<u64>,
    draft: Draft,
    kind: Kind,
    interval: Duration,
    cron: Fields,
    stop_after: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Every,
    Cron,
}

#[derive(Clone)]
struct UnitItem(Unit);

impl SearchableListItem for UnitItem {
    type Value = Unit;

    fn title(&self) -> SharedString {
        self.0.label().into()
    }

    fn value(&self) -> &Unit {
        &self.0
    }
}

/// An item of "Start from": a preset, or "Custom" (`None`) when the fields are not a preset.
#[derive(Clone)]
struct PresetItem(Option<usize>);

impl SearchableListItem for PresetItem {
    type Value = Option<usize>;

    fn title(&self) -> SharedString {
        self.0.map_or("Custom", |i| cron::PRESETS[i].0).into()
    }

    fn value(&self) -> &Option<usize> {
        &self.0
    }
}

/// "flood/t0 · QoS 1 · retained · 24 B · 3 properties", from the draft text (no parse).
fn message_summary(d: &Draft) -> String {
    // A Hex draft is scanned for its digits only when it is small enough to start.
    let size = if d.mode.is_text() || d.payload.len() > schedule::MAX_DRAFT_BYTES {
        d.payload.len()
    } else {
        d.payload.chars().filter(char::is_ascii_hexdigit).count() / 2
    };
    let props = crate::composer::property_count(d);
    let mut s = format!("{} · QoS {}", display_safe(&d.topic), d.qos.as_u8());
    if d.retain {
        s += " · retained";
    }
    s += &format!(" · {}", crate::inspector::size_text(size));
    match props {
        0 => {}
        1 => s += " · 1 property",
        n => s += &format!(" · {n} properties"),
    }
    s
}

/// The next times that the builder shows.
enum Preview {
    /// Nothing yet.
    None,
    Times {
        times: Vec<Occurrence>,
        zone: String,
    },
    /// The pattern has no time (also when `croner` gave up its search).
    Never,
}

struct ScheduleDialog {
    nav: WeakEntity<Navigator>,
    edit: Option<u64>,
    summary: String,
    kind: Kind,
    value: Entity<InputState>,
    unit: Entity<SelectState<Vec<UnitItem>>>,
    stop: Entity<InputState>,
    /// "Publish once now" for Every and for Cron.
    once: [bool; 2],
    /// A new job (not a change of a schedule).
    is_new: bool,
    has_profile: bool,
    /// The error of Start (the message does not pass the checks).
    error: Option<String>,
    /// Start or Save worked. Enter can come twice (the field and the dialog): the second one
    /// does nothing.
    done: bool,
    // The Cron builder.
    fields: Vec<Entity<InputState>>,
    preset: Entity<SelectState<Vec<PresetItem>>>,
    /// The field that has or had the focus: the help shows for it.
    focused: Option<usize>,
    checked: cron::Checked,
    /// The six texts that `checked` and the preview are for.
    previewed: Fields,
    /// The revision of the fields. Each edit raises it at once.
    rev: u64,
    /// The newest request for the preview. An older result is dropped.
    req: u64,
    /// The revision that the preview shows. Start needs it to be the current one.
    shown_rev: Option<u64>,
    /// The two clocks when the list came. Start needs them to agree still: a step of the wall
    /// clock since then makes the list wrong, and the next refresh (at most 60 s) makes a new one.
    shown_at: Option<(Instant, Timestamp)>,
    preview: Preview,
    debounce: Option<Task<()>>,
    refresh: Option<Task<()>>,
    /// The text of a failed Paste.
    paste_error: Option<&'static str>,
    _subs: Vec<Subscription>,
}

impl ScheduleDialog {
    fn new(
        nav: WeakEntity<Navigator>,
        comp: Entity<super::compose::ComposerPane>,
        form: Form,
        has_profile: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (n, unit) = schedule::split_interval(form.interval);
        let value = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("5");
            s.set_value(n.to_string(), window, cx);
            s
        });
        let stop = cx.new(|cx| {
            let mut s = InputState::new(window, cx).placeholder("Never");
            if let Some(n) = form.stop_after {
                s.set_value(n.to_string(), window, cx);
            }
            s
        });
        let at = Unit::ALL.iter().position(|u| *u == unit).unwrap_or(1);
        let unit_select = cx.new(|cx| {
            let items = Unit::ALL.map(UnitItem).to_vec();
            SelectState::new(items, Some(IndexPath::new(at)), window, cx)
        });
        let fields: Vec<Entity<InputState>> = form
            .cron
            .iter()
            .map(|text| {
                cx.new(|cx| {
                    // Also a keyboard paste stops at the limit of a field.
                    let mut s = InputState::new(window, cx)
                        .placeholder("*")
                        .validate(|t, _| t.len() <= cron::MAX_FIELD);
                    s.set_value(text.clone(), window, cx);
                    s
                })
            })
            .collect();
        let preset_ix = cron::PRESETS
            .iter()
            .position(|(_, e)| *e == cron::expression(&form.cron));
        let preset = cx.new(|cx| {
            let items: Vec<PresetItem> = (0..cron::PRESETS.len())
                .map(|i| PresetItem(Some(i)))
                .chain([PresetItem(None)])
                .collect();
            let at = preset_ix.unwrap_or(cron::PRESETS.len());
            SelectState::new(items, Some(IndexPath::new(at)), window, cx)
        });
        let mut subs = vec![
            cx.subscribe(&unit_select, |d, _, _: &SelectEvent<Vec<UnitItem>>, cx| {
                d.error = None;
                cx.notify();
            }),
            cx.subscribe_in(
                &preset,
                window,
                |d, _, ev: &SelectEvent<Vec<PresetItem>>, window, cx| {
                    if let SelectEvent::Confirm(Some(Some(i))) = ev {
                        d.set_fields(&cron::fields_of(cron::PRESETS[*i].1), window, cx);
                    }
                },
            ),
        ];
        for input in [&value, &stop] {
            subs.push(cx.subscribe_in(
                input,
                window,
                |d, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::Change => {
                        d.error = None;
                        cx.notify();
                    }
                    // Enter in a field starts the job.
                    InputEvent::PressEnter { .. } => {
                        d.submit(window, cx);
                    }
                    _ => {}
                },
            ));
        }
        for input in &fields {
            subs.push(
                cx.subscribe_in(
                    input,
                    window,
                    move |d, _, ev: &InputEvent, window, cx| match ev {
                        InputEvent::Change => d.fields_changed(window, cx),
                        InputEvent::PressEnter { .. } => {
                            d.submit(window, cx);
                        }
                        _ => {}
                    },
                ),
            );
        }
        // Start schedules the live draft: a Beautify that ends while the dialog is open changes
        // the size in the header.
        if form.edit.is_none() {
            subs.push(cx.observe(&comp, |d, comp, cx| {
                d.summary = message_summary(&comp.read(cx).read_draft(cx));
                cx.notify();
            }));
        }
        let mut dialog = Self {
            nav,
            edit: form.edit,
            summary: message_summary(&form.draft),
            kind: form.kind,
            value,
            unit: unit_select,
            stop,
            once: [form.edit.is_none(), false],
            is_new: form.edit.is_none(),
            has_profile,
            error: None,
            done: false,
            fields,
            preset,
            focused: None,
            checked: cron::check(&form.cron),
            previewed: form.cron.clone(),
            rev: 0,
            req: 0,
            shown_rev: None,
            shown_at: None,
            preview: Preview::None,
            debounce: None,
            refresh: None,
            paste_error: None,
            _subs: subs,
        };
        if dialog.kind == Kind::Cron {
            dialog.start_preview(cx);
        }
        dialog
    }

    fn interval(&self, cx: &App) -> Result<Duration, &'static str> {
        let unit = self
            .unit
            .read(cx)
            .selected_value()
            .copied()
            .unwrap_or(Unit::S);
        schedule::parse_interval(&self.value.read(cx).value(), unit)
    }

    fn stop_after(&self, cx: &App) -> Result<Option<u32>, &'static str> {
        schedule::parse_stop_after(&self.stop.read(cx).value())
    }

    fn read_fields(&self, cx: &App) -> Fields {
        std::array::from_fn(|i| self.fields[i].read(cx).value().to_string())
    }

    /// The tab changed. The Cron tab starts its preview.
    fn set_kind(&mut self, kind: Kind, cx: &mut Context<Self>) {
        if self.kind == kind {
            return;
        }
        self.kind = kind;
        self.error = None;
        if kind == Kind::Cron {
            self.start_preview(cx);
        } else {
            // No timer runs for a tab that is not shown, and an answer that is on its way is
            // dropped.
            self.rev += 1;
            self.shown_rev = None;
            self.debounce = None;
            self.refresh = None;
        }
        cx.notify();
    }

    /// Puts six texts in the fields (a preset, or a paste).
    fn set_fields(&mut self, f: &Fields, window: &mut Window, cx: &mut Context<Self>) {
        for (input, text) in self.fields.iter().zip(f) {
            input.update(cx, |i, cx| i.set_value(text.clone(), window, cx));
        }
        self.fields_changed(window, cx);
    }

    /// A field changed (typed, or set). The revision rises at once. The list of times dims, and
    /// Start is off until the answer for this revision comes.
    fn fields_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let f = self.read_fields(cx);
        self.checked = cron::check(&f);
        self.previewed = f.clone();
        self.paste_error = None;
        self.error = None;
        // "Start from" shows the preset that the fields make, or "Custom".
        let want = cron::PRESETS
            .iter()
            .position(|(_, e)| *e == cron::expression(&f));
        if self.preset.read(cx).selected_value() != Some(&want) {
            let at = IndexPath::new(want.unwrap_or(cron::PRESETS.len()));
            self.preset
                .update(cx, |s, cx| s.set_selected_index(Some(at), window, cx));
        }
        self.start_preview(cx);
        cx.notify();
    }

    /// Raises the revision and, if the pattern is fine, asks for its times after the wait.
    fn start_preview(&mut self, cx: &mut Context<Self>) {
        self.rev += 1;
        self.shown_rev = None;
        self.debounce = None;
        self.refresh = None;
        // The old times stay (dimmed) while the new ones come. "Never runs" does not.
        if !self.checked.ok() || matches!(self.preview, Preview::Never) {
            self.preview = Preview::None;
        }
        if !self.checked.ok() {
            return;
        }
        let rev = self.rev;
        self.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PREVIEW_DEBOUNCE).await;
            this.update(cx, |d, cx| d.request_preview(rev, cx)).ok();
        }));
    }

    /// The times are worked out in the background (it reads the time zone).
    fn request_preview(&mut self, rev: u64, cx: &mut Context<Self>) {
        let Some(cron) = self.checked.cron.clone().filter(|_| rev == self.rev) else {
            return;
        };
        self.req += 1;
        let req = self.req;
        cx.spawn(async move |this, cx| {
            let (times, zone, at) = cx
                .background_executor()
                .spawn(async move {
                    // The two clocks when the calculation starts: Start compares them later.
                    let at = (Instant::now(), Timestamp::now());
                    let tz = jiff::tz::TimeZone::system();
                    let times = cron::occurrences(&cron, &tz, at.1, cron::PREVIEW_TIMES);
                    (times, cron::zone_name(&tz), at)
                })
                .await;
            this.update(cx, |d, cx| {
                d.preview_result(rev, req, (times, zone, at), cx)
            })
            .ok();
        })
        .detach();
    }

    /// The answer of the background calculation. An answer for an old revision or request is
    /// dropped. Times that are past are removed, and the list is computed again if some were.
    fn preview_result(
        &mut self,
        rev: u64,
        req: u64,
        (mut times, zone, at): (Vec<Occurrence>, String, (Instant, Timestamp)),
        cx: &mut Context<Self>,
    ) {
        if rev != self.rev || req != self.req {
            return;
        }
        let (now, before) = (Timestamp::now(), times.len());
        times.retain(|o| o.at > now);
        if before > 0 && times.is_empty() {
            // The answer was so late that every time passed: ask again.
            self.request_preview(rev, cx);
            return;
        }
        if before == 0 {
            self.preview = Preview::Never;
            self.shown_rev = None;
        } else {
            let short = times.len() < before;
            self.preview = Preview::Times { times, zone };
            self.shown_rev = Some(rev);
            self.shown_at = Some(at);
            self.arm_refresh(cx);
            if short {
                // Some times passed on the way: the list is shorter than 5. Ask for more.
                self.request_preview(rev, cx);
            }
        }
        cx.notify();
    }

    /// One timer, while the dialog shows times: it ends when the first time passes (at most 60 s
    /// at a time). The list then drops the past times and is computed again.
    fn arm_refresh(&mut self, cx: &mut Context<Self>) {
        let Preview::Times { times, .. } = &self.preview else {
            return;
        };
        let Some(first) = times.first().map(|o| o.at) else {
            return;
        };
        let wait = first.duration_since(Timestamp::now()).unsigned_abs();
        let wait = wait.min(schedule::MAX_WAIT) + Duration::from_millis(20);
        let rev = self.rev;
        self.refresh = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |d, cx| d.refresh_tick(rev, cx)).ok();
        }));
    }

    fn refresh_tick(&mut self, rev: u64, cx: &mut Context<Self>) {
        if rev != self.rev {
            return;
        }
        let now = Timestamp::now();
        if let Preview::Times { times, .. } = &mut self.preview {
            times.retain(|o| o.at > now);
            if times.is_empty() {
                // Every time passed while the answer was late.
                self.preview = Preview::None;
                self.shown_rev = None;
            }
        }
        cx.notify();
        // A new list each time. It also corrects a list that a step of the clock made wrong, so
        // the list is never older than the wait (at most 60 s).
        self.request_preview(rev, cx);
        // The times that are left expire while the new answer is on its way.
        self.arm_refresh(cx);
    }

    /// The wall clock and the monotonic clock moved together since the list came (within 2 s).
    fn clock_steady(&self) -> bool {
        self.shown_at.is_some_and(|(mono, wall)| {
            let wall = Timestamp::now().duration_since(wall).as_secs_f64();
            (wall - mono.elapsed().as_secs_f64()).abs() <= 2.0
        })
    }

    /// Whether Start can work: the checks of the shown tab pass and, for Cron, the times for the
    /// current fields have come.
    fn valid(&self, cx: &App) -> bool {
        let tab = match self.kind {
            Kind::Every => self.interval(cx).is_ok(),
            // The text in the fields is the text that the list shows: a text that an input method
            // has not committed yet (no change event) is not.
            Kind::Cron => {
                self.checked.ok()
                    && self.shown_rev == Some(self.rev)
                    && self.read_fields(cx) == self.previewed
                    && self.clock_steady()
            }
        };
        tab && self.stop_after(cx).is_ok() && (self.has_profile || !self.is_new)
    }

    /// Copy puts the expression on the clipboard. It works only when all fields pass.
    fn copy(&mut self, cx: &mut Context<Self>) {
        // The live texts, checked now: an input method can hold text that sent no change event.
        let fields = self.read_fields(cx);
        if cron::check(&fields).ok() {
            cx.write_to_clipboard(ClipboardItem::new_string(cron::expression(&fields)));
        }
    }

    /// Paste reads the clipboard text and fills the fields. A text that does not fit changes
    /// nothing.
    fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = cx
            .read_from_clipboard()
            .and_then(|c| c.text())
            .unwrap_or_default();
        match cron::paste(&text) {
            Ok(f) => self.set_fields(&f, window, cx),
            Err(e) => {
                self.paste_error = Some(e);
                cx.notify();
            }
        }
    }

    /// Start or Save. Returns true when the dialog can close.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.done {
            return true;
        }
        if !self.valid(cx) {
            cx.notify();
            return false;
        }
        let Ok(stop) = self.stop_after(cx) else {
            return false;
        };
        // Start checks the fields again (it takes under 1 ms): the job runs the text that it
        // shows, whatever the preview did last.
        let fields = self.read_fields(cx);
        let schedule = match (self.kind, self.interval(cx), cron::check(&fields).cron) {
            (Kind::Every, Ok(d), _) => Schedule::Every(d),
            (Kind::Cron, _, Some(cron)) => Schedule::Cron(Box::new(CronSpec {
                text: cron::expression(&fields),
                cron,
            })),
            _ => return false,
        };
        // "Publish once now" is off when the connection is gone: `sched_start` checks it again.
        let result = match self.edit {
            Some(id) => self
                .nav
                .update(cx, |v, cx| v.sched_change(id, schedule, stop, cx))
                .map_err(|e| e.to_string()),
            None => {
                let once = self.once[self.kind as usize];
                // The copy is taken now (a Beautify that ran since the dialog opened counts).
                self.nav
                    .update(cx, |v, cx| {
                        let draft = v.comp.read(cx).read_draft(cx);
                        v.sched_start(draft, schedule, stop, once, cx)
                    })
                    .map_err(|e| e.to_string())
                    .and_then(|r| r.map(|_| ()))
            }
        };
        match result {
            Ok(()) => {
                self.done = true;
                window.close_dialog(cx);
                true
            }
            Err(e) => {
                self.error = Some(e);
                cx.notify();
                false
            }
        }
    }

    /// The Every tab.
    fn every_panel(
        &self,
        interval: &Result<Duration, &'static str>,
        cx: &mut Context<Self>,
    ) -> Div {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_1()
            .child(div().text_xs().text_color(muted).child("Publish every"))
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(Input::new(&self.value).small()))
                    .child(
                        div()
                            .w(ui(96.))
                            .child(Select::new(&self.unit).small().accessibility_label("Unit")),
                    ),
            )
            .children(
                interval
                    .as_ref()
                    .err()
                    .map(|e| div().text_xs().text_color(cx.theme().danger).child(*e)),
            )
            .children(
                interval
                    .as_ref()
                    .ok()
                    .filter(|d| **d < Duration::from_secs(1))
                    .map(|_| {
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Fast schedule: the message list fills quickly.")
                    }),
            )
    }

    /// The Cron tab: the builder.
    fn cron_panel(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let (muted, danger) = (theme.muted_foreground, theme.danger);
        let fields = self.read_fields(cx);
        let ok = self.checked.ok();
        let small = |t: String| div().text_xs().text_color(muted).child(t);
        let row = h_flex().flex_wrap().gap_2().items_start().children(
            Field::ALL.into_iter().enumerate().map(|(i, field)| {
                let err = self.checked.errors[i].clone();
                let input = div()
                    .debug_selector(move || format!("cron-field-{i}"))
                    .rounded_md()
                    .when(err.is_some(), |d| d.border_1().border_color(danger))
                    .child(Input::new(&self.fields[i]).small());
                v_flex()
                    .w(ui(CRON_FIELD_W))
                    .gap_0p5()
                    .child(div().text_xs().child(field.label()))
                    .child(small(field.range_text().to_string()))
                    .child(input)
                    .children(err.map(|e| div().text_xs().text_color(danger).child(e)))
            }),
        );
        // Help for the field that has or had the focus.
        let help = match self.focused {
            Some(i) => {
                let field = Field::ALL[i];
                v_flex()
                    .debug_selector(move || format!("cron-help-{i}"))
                    .gap_0p5()
                    .child(div().text_xs().child(format!(
                        "{}: {}",
                        field.label(),
                        field.range_text()
                    )))
                    .children(field.help().iter().map(|l| {
                        div()
                            .text_xs()
                            .font_family(theme.mono_font_family.clone())
                            .text_color(muted)
                            .child(*l)
                    }))
            }
            None => v_flex().child(small(
                "Click a field to see what you can type in it.".into(),
            )),
        };
        let expression = cron::expression(&fields);
        let expr_row = h_flex()
            .gap_2()
            .items_center()
            .child(small("Expression".into()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .debug_selector({
                        let e = expression.clone();
                        move || format!("cron-expression {e}")
                    })
                    .text_sm()
                    .font_family(theme.mono_font_family.clone())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(expression),
            )
            .child(
                Button::new("cron-copy")
                    .debug_selector(|| "cron-copy".into())
                    .small()
                    .label("Copy")
                    .disabled(!ok)
                    .on_click(cx.listener(|d, _, _, cx| d.copy(cx))),
            )
            .child(
                Button::new("cron-paste")
                    .debug_selector(|| "cron-paste".into())
                    .small()
                    .label("Paste")
                    .on_click(cx.listener(|d, _, window, cx| d.paste(window, cx))),
            );
        let current = self.shown_rev == Some(self.rev);
        let times = match &self.preview {
            _ if !ok => v_flex().child(small(
                self.checked
                    .whole
                    .clone()
                    .unwrap_or_else(|| "Fix the fields to see the next times.".into()),
            )),
            Preview::Never => v_flex().child(
                div()
                    .debug_selector(|| "cron-never".into())
                    .text_xs()
                    .text_color(danger)
                    .child("This pattern never runs (no time found in the next years)."),
            ),
            Preview::None => v_flex().child(small("Working out the next times…".into())),
            Preview::Times { times, zone } => v_flex()
                .debug_selector(move || format!("cron-times {current}"))
                .gap_0p5()
                .when(!current, |d| d.opacity(0.5))
                .child(small(format!(
                    "Next {} times, time zone {zone}",
                    times.len()
                )))
                .children(times.iter().map(|o| {
                    let left = o.at.duration_since(Timestamp::now()).as_secs();
                    div()
                        .text_sm()
                        .font_family(theme.mono_font_family.clone())
                        .child(format!("{} · {}", o.full, cron::relative(left)))
                })),
        };
        v_flex()
            .gap_3()
            .child(
                v_flex().gap_1().child(small("Start from".into())).child(
                    div().w(ui(300.)).child(
                        Select::new(&self.preset)
                            .small()
                            .accessibility_label("Start from"),
                    ),
                ),
            )
            .child(row)
            .child(help)
            .when(cron::both_days_set(&fields), |d| {
                d.child(
                    div()
                        .debug_selector(|| "cron-or-note".into())
                        .text_xs()
                        .text_color(muted)
                        .child(cron::OR_NOTE),
                )
            })
            .child(expr_row)
            .children(
                self.paste_error
                    .map(|e| div().text_xs().text_color(danger).child(e)),
            )
            .child(times)
    }
}

impl Render for ScheduleDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The help is for the field that has the focus, and stays for the last one after it.
        if let Some(i) =
            (0..6).find(|i| self.fields[*i].read(cx).focus_handle(cx).is_focused(window))
        {
            self.focused = Some(i);
        }
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let interval = self.interval(cx);
        let stop = self.stop_after(cx);
        let problem = |t: String| div().text_xs().text_color(theme.danger).child(t);
        let weak = cx.entity().downgrade();
        let summary = self.summary.clone();
        let live = self.nav.upgrade().is_some_and(|n| n.read(cx).sched_live());
        let can_once = self.is_new && live;
        let once_ix = self.kind as usize;
        let tabs = TabBar::new("schedule-kind")
            .segmented()
            .small()
            .selected_index(once_ix)
            .on_click(cx.listener(|d, ix: &usize, _, cx| {
                d.set_kind(if *ix == 0 { Kind::Every } else { Kind::Cron }, cx);
            }))
            .child("Every")
            .child("Cron");
        v_flex()
            // Enter submits from an input only, on its `PressEnter` (see `init` in ui.rs).
            .key_context(super::DIALOG_BODY)
            .gap_3()
            .child(
                div()
                    .debug_selector({
                        let summary = summary.clone();
                        move || format!("schedule-summary {summary}")
                    })
                    .text_sm()
                    .font_family(theme.mono_font_family.clone())
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(summary),
            )
            .child(h_flex().child(div().debug_selector(|| "schedule-kind".into()).child(tabs)))
            .child(match self.kind {
                Kind::Every => self.every_panel(&interval, cx),
                Kind::Cron => self.cron_panel(cx),
            })
            .child(
                v_flex()
                    .gap_1()
                    .child(div().text_xs().text_color(muted).child("Stop after"))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(div().w(ui(120.)).child(Input::new(&self.stop).small()))
                            .child(div().text_sm().text_color(muted).child("messages")),
                    )
                    .children(stop.err().map(|e| problem(e.to_string()))),
            )
            .when(self.is_new, |d| {
                d.child(
                    Switch::new("schedule-once")
                        .checked(self.once[once_ix] && can_once)
                        .label("Publish once now")
                        .disabled(!can_once)
                        .on_change(move |on: &bool, _, cx| {
                            let on = *on;
                            weak.update(cx, |d, cx| {
                                d.once[once_ix] = on;
                                cx.notify();
                            })
                            .ok();
                        }),
                )
            })
    }
}

/// The footer of the dialog: Cancel and Start. It stays when the body scrolls, and it follows
/// the state of the dialog.
struct ScheduleFooter {
    dialog: Entity<ScheduleDialog>,
    _sub: Subscription,
}

impl ScheduleFooter {
    fn new(dialog: Entity<ScheduleDialog>, cx: &mut Context<Self>) -> Self {
        let _sub = cx.observe(&dialog, |_, _, cx| cx.notify());
        Self { dialog, _sub }
    }
}

impl Render for ScheduleFooter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (valid, is_new, problem) = {
            let d = self.dialog.read(cx);
            // The error of Start shows here, where it stays in view when the body scrolls.
            let problem = match (&d.error, d.has_profile || !d.is_new) {
                (Some(e), _) => Some(e.clone()),
                (None, false) => Some("Choose a connection first.".to_string()),
                (None, true) => None,
            };
            (d.valid(cx), d.is_new, problem)
        };
        let dialog = self.dialog.clone();
        let danger = cx.theme().danger;
        v_flex()
            .key_context(super::DIALOG_BODY)
            .gap_2()
            .children(problem.map(|p| div().text_xs().text_color(danger).child(p)))
            .child(
                h_flex()
                    .gap_2()
                    .justify_end()
                    .child(
                        Button::new("schedule-cancel")
                            .label("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        Button::new("schedule-start")
                            .debug_selector(|| "schedule-start".into())
                            .primary()
                            .label(if is_new { "Start" } else { "Save" })
                            .disabled(!valid)
                            .on_click(move |_, window, cx| {
                                dialog.update(cx, |d, cx| d.submit(window, cx));
                            }),
                    ),
            )
    }
}
