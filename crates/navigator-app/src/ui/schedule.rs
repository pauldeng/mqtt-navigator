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
use crate::schedule::{self, JobList, Skip, State, Unit};
use navigator_core::net::Outgoing;

/// One wake-up publishes for at most this long (plan 4.4, "Frame budget").
const TICK_BUDGET: Duration = Duration::from_millis(1);
/// The Scheduled rows redraw for the counts at most this often.
const SECTION_REDRAW: Duration = Duration::from_secs(1);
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

    fn sched_rearm_later(&self, cx: &mut Context<Self>) {
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            this.update(cx, |v, cx| v.sched_after(cx)).ok();
        });
    }

    /// The task woke up: every job that is due publishes. One anchor, one redraw.
    fn sched_wake(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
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
        interval: Duration,
        stop_after: Option<u32>,
        once: bool,
        cx: &mut Context<Self>,
    ) -> Result<u64, String> {
        if self.profile.is_none() {
            return Err("Choose a connection first.".into());
        }
        let out = self.sched_check(&draft)?;
        let live = self.sched_live();
        let id = self
            .sched
            .jobs
            .add(draft, out, interval, stop_after, live, Instant::now())?;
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
        interval: Duration,
        stop_after: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        self.sched
            .jobs
            .change(id, interval, stop_after, Instant::now());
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
            interval: Duration::from_secs(5),
            stop_after: None,
        };
        self.open_schedule_form(form, window, cx);
    }

    /// "Change schedule…": the interval and the stop condition of a job.
    fn sched_open_change(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(j) = self.sched.jobs.get(id) else {
            return;
        };
        let form = Form {
            edit: Some(id),
            draft: j.draft.clone(),
            interval: j.interval,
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
        let first = std::cell::Cell::new(true);
        window.open_dialog(cx, move |d, window, cx| {
            if first.replace(false) {
                dialog.update(cx, |s, cx| s.value.update(cx, |i, cx| i.focus(window, cx)));
            }
            let ok = dialog.clone();
            d.title(if editing {
                "Change schedule"
            } else {
                "Schedule"
            })
            .on_ok(move |_, window, cx| ok.update(cx, |s, cx| s.submit(window, cx)))
            .child(dialog.clone())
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
        let next = (j.state == State::Running).then(|| self.clock_text(j.next));
        let line = schedule::job_line(j, next.as_deref());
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
        let menu = div()
            .id(("job-menu-wrap", id as usize))
            .flex_none()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                Button::new(("job-menu", id as usize))
                    .ghost()
                    .xsmall()
                    .icon(IconName::Ellipsis)
                    .tab_stop(true)
                    .tooltip("Job actions")
                    .dropdown_menu(move |menu, _, _| {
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
                            .item(item("Change schedule…", |v, id, w, cx| {
                                v.sched_open_change(id, w, cx)
                            }))
                            .separator()
                            .item(item("Remove", |v, id, _, cx| v.sched_remove(id, cx)))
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

/// What the dialog starts from.
struct Form {
    /// The job that "Change schedule…" edits. `None`: a new job.
    edit: Option<u64>,
    draft: Draft,
    interval: Duration,
    stop_after: Option<u32>,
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

struct ScheduleDialog {
    nav: WeakEntity<Navigator>,
    edit: Option<u64>,
    summary: String,
    value: Entity<InputState>,
    unit: Entity<SelectState<Vec<UnitItem>>>,
    stop: Entity<InputState>,
    once: bool,
    /// A new job (not a change of a schedule).
    is_new: bool,
    has_profile: bool,
    /// The error of Start (the message does not pass the checks).
    error: Option<String>,
    /// Start or Save worked. Enter can come twice (the field and the dialog): the second one
    /// does nothing.
    done: bool,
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
        let mut subs =
            vec![
                cx.subscribe(&unit_select, |d, _, _: &SelectEvent<Vec<UnitItem>>, cx| {
                    d.error = None;
                    cx.notify();
                }),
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
        // Start schedules the live draft: a Beautify that ends while the dialog is open changes
        // the size in the header.
        if form.edit.is_none() {
            subs.push(cx.observe(&comp, |d, comp, cx| {
                d.summary = message_summary(&comp.read(cx).read_draft(cx));
                cx.notify();
            }));
        }
        Self {
            nav,
            edit: form.edit,
            summary: message_summary(&form.draft),
            value,
            unit: unit_select,
            stop,
            once: form.edit.is_none(),
            is_new: form.edit.is_none(),
            has_profile,
            error: None,
            done: false,
            _subs: subs,
        }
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

    /// Start or Save. Returns true when the dialog can close.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.done {
            return true;
        }
        let (Ok(interval), Ok(stop)) = (self.interval(cx), self.stop_after(cx)) else {
            cx.notify();
            return false;
        };
        if self.is_new && !self.has_profile {
            return false;
        }
        // "Publish once now" is off when the connection is gone: `sched_start` checks it again.
        let result = match self.edit {
            Some(id) => self
                .nav
                .update(cx, |v, cx| v.sched_change(id, interval, stop, cx))
                .map_err(|e| e.to_string()),
            None => {
                let once = self.once;
                // The copy is taken now (a Beautify that ran since the dialog opened counts).
                self.nav
                    .update(cx, |v, cx| {
                        let draft = v.comp.read(cx).read_draft(cx);
                        v.sched_start(draft, interval, stop, once, cx)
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
}

impl Render for ScheduleDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let interval = self.interval(cx);
        let stop = self.stop_after(cx);
        let label = |t: &'static str| div().text_xs().text_color(muted).child(t);
        let problem = |t: String| div().text_xs().text_color(theme.danger).child(t);
        let weak = cx.entity().downgrade();
        let summary = self.summary.clone();
        let live = self.nav.upgrade().is_some_and(|n| n.read(cx).sched_live());
        let can_once = self.is_new && live;
        let valid = interval.is_ok() && stop.is_ok() && (self.has_profile || !self.is_new);
        v_flex()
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
            .child(
                v_flex()
                    .gap_1()
                    .child(label("Publish every"))
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().child(Input::new(&self.value).small()))
                            .child(div().w(ui(96.)).child(
                                Select::new(&self.unit).small().accessibility_label("Unit"),
                            )),
                    )
                    .children(interval.err().map(|e| problem(e.to_string())))
                    .children(
                        interval
                            .ok()
                            .filter(|d| *d < Duration::from_secs(1))
                            .map(|_| {
                                div()
                                    .text_xs()
                                    .text_color(muted)
                                    .child("Fast schedule: the message list fills quickly.")
                            }),
                    ),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(label("Stop after"))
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
                        .checked(self.once && can_once)
                        .label("Publish once now")
                        .disabled(!can_once)
                        .on_change(move |on: &bool, _, cx| {
                            let on = *on;
                            weak.update(cx, |d, cx| {
                                d.once = on;
                                cx.notify();
                            })
                            .ok();
                        }),
                )
            })
            .children(
                (!self.has_profile && self.is_new)
                    .then(|| problem("Choose a connection first.".to_string())),
            )
            .children(self.error.clone().map(problem))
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
                            .label(if self.is_new { "Start" } else { "Save" })
                            .disabled(!valid)
                            .on_click(cx.listener(|d, _, window, cx| {
                                d.submit(window, cx);
                            })),
                    ),
            )
    }
}
