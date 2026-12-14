//! Message logs in the `Navigator` (step C3: no controls yet) and the one shutdown path.
//!
//! The rules live in the profile (`Profile::logs`). The writer thread (`crate::logwriter`) owns
//! the files. The UI sends it `Open` and `Stop` and reads its snapshot after a wake-up.

use std::time::Duration;

use navigator_core::logrule::{LogRule, LogSpec, MAX_LOGS};
use navigator_core::net::Net;
use uuid::Uuid;

use super::*;
use crate::logwriter::{Config, LogStat, LogState, LogWriter, OpenReq, STOPPED_TEXT};
use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::notification::Notification;

/// The seal and the settings save each get this long at quit.
pub(super) const SHUTDOWN_WAIT: Duration = Duration::from_secs(1);

/// The log writer of the app, started with the net thread.
pub(super) fn start_writer(
    net: &mut Net,
    tz: TimeZone,
    protected: Vec<std::path::PathBuf>,
    window: &mut Window,
    cx: &mut Context<Navigator>,
) -> LogWriter {
    let rx = net
        .log_rx
        .take()
        .expect("the net thread has a log queue until the writer takes it");
    let (writer, mut wake) = LogWriter::start(
        net.log_feed(),
        rx,
        Config {
            tz,
            protected,
            wrap: None,
        },
    );
    // One wake-up for each change of the snapshot. No timer, no polling.
    cx.spawn_in(window, async move |this, cx| {
        while wake.recv().await.is_some() {
            let alive = cx.update(|window, cx| {
                this.update(cx, |v, cx| {
                    v.log_snap = v.logs.snapshot();
                    // The queue level and the drops come from the queue, also when the writer is
                    // stuck. The drops count from the start of the current connection.
                    let (drops, full) = v.logs.queue_state();
                    v.log_snap.drops = drops.saturating_sub(v.log_drops_base);
                    v.log_snap.nearly_full = full;
                    if v.log_snap.dead {
                        v.logs.set_feed(false);
                    }
                    for text in v.log_reports(cx) {
                        v.notify(Notification::warning(text), window, cx);
                    }
                    cx.notify();
                })
            });
            if alive.is_err() {
                break;
            }
        }
    })
    .detach();
    writer
}

/// The Quit action: the one shutdown path of the window (the log writer and the settings).
/// gpui-kit wraps the `Navigator` in its `Root`. The action runs while its window is in use, so
/// the work is deferred until the window is free. No window: quit at once.
pub(crate) fn quit_app(cx: &mut App) {
    cx.defer(|cx| {
        let mut sent = false;
        for window in cx.windows() {
            let Some(root) = window.downcast::<gpui_kit::base::Root>() else {
                continue;
            };
            let nav = root
                .read(cx)
                .ok()
                .and_then(|r| r.view().clone().downcast::<Navigator>().ok());
            if let Some(nav) = nav {
                nav.update(cx, |v, cx| v.begin_quit(cx));
                sent = true;
            }
        }
        if !sent {
            cx.quit();
        }
    });
}

fn spec_mut(rules: &mut [LogRule], id: Uuid) -> Option<&mut LogSpec> {
    rules.iter_mut().find_map(|r| match r {
        LogRule::Valid(s) if s.id == id => Some(s),
        _ => None,
    })
}

/// An open that the writer has not answered yet.
pub(super) struct LogPending {
    /// Subscribe to the filter when the log is open.
    subscribe: bool,
}

impl Navigator {
    /// Opens the logs of the profile that are on, for the connect `generation`. It turns the
    /// feed on before the connect goes out, so the first message of the session is in the file.
    pub(super) fn start_logs(&mut self, rules: &[LogRule], generation: u64) {
        let mut any = false;
        for spec in rules.iter().filter_map(LogRule::spec).filter(|s| s.on) {
            any = true;
            self.open_log(spec, generation, false);
        }
        if !any {
            self.logs.set_feed(false);
        }
    }

    /// Numbers a new attempt of a rule (it is turned on, by the user or by a connect).
    fn new_attempt(&mut self, id: Uuid) -> u64 {
        self.log_ticket += 1;
        self.log_attempt.insert(id, self.log_ticket);
        self.log_ticket
    }

    /// Asks the writer to open a log. The writer appends to the file, or creates it (the dialog
    /// asked the user about an existing file).
    fn open_log(&mut self, spec: &LogSpec, generation: u64, subscribe: bool) {
        let ticket = self.new_attempt(spec.id);
        let req = OpenReq {
            id: spec.id,
            generation,
            path: spec.path.clone(),
            filter: spec.filter.clone(),
            fields: spec.fields,
            ticket,
        };
        match self.logs.open(req) {
            Ok(()) => {
                self.log_pending.insert(spec.id, LogPending { subscribe });
            }
            Err(why) => tracing::warn!(why, "A log did not start"),
        }
    }

    /// Stops all logs of the active profile. The old logs still write the messages that came
    /// before this call. The saved on/off state does not change.
    pub(super) fn stop_logs(&mut self) {
        self.log_pending.clear();
        let rules = self.profile.iter().flat_map(|p| p.logs.iter());
        for spec in rules.filter_map(LogRule::spec) {
            if let Err(why) = self.logs.stop(spec.id) {
                tracing::warn!(why, "A log did not stop");
            }
        }
        self.logs.set_feed(false);
    }

    /// The writer answered (a wake-up). An open that worked may subscribe now. A log that failed
    /// (the open, or later the disk) is saved as off, if the failure is of its current attempt.
    /// The error stays on the row until the user turns the log on again or edits it.
    /// Returns the notices for the user: one for each log that turned off.
    pub(super) fn log_reports(&mut self, cx: &mut Context<Self>) -> Vec<String> {
        if self.log_snap.dead {
            return Vec::new();
        }
        let answered: Vec<Uuid> = self
            .log_pending
            .keys()
            .filter(|id| self.log_stat(id).is_some())
            .copied()
            .collect();
        for id in answered {
            let pending = self.log_pending.remove(&id);
            let failed = self
                .log_stat(&id)
                .is_some_and(|s| matches!(s.state, LogState::Failed(_)));
            if let (false, Some(p)) = (failed, pending) {
                self.log_opened(id, p.subscribe, cx);
            }
        }
        // A failure of an old attempt does not count (`log_stat`). A rule that is off already
        // is not touched.
        let failed: Vec<(Uuid, String)> = self
            .log_rules()
            .iter()
            .filter_map(LogRule::spec)
            .filter_map(|s| match self.log_stat(&s.id).map(|t| &t.state) {
                Some(LogState::Failed(why)) if s.on => Some((
                    s.id,
                    format!("The log of {} stopped: {why}", display_safe(&s.filter)),
                )),
                _ => None,
            })
            .collect();
        if failed.is_empty() {
            return Vec::new();
        }
        self.change_rules(|r| {
            for (id, _) in &failed {
                if let Some(s) = spec_mut(r, *id) {
                    s.on = false;
                }
            }
        });
        if !self.any_log_on() {
            self.logs.set_feed(false);
        }
        failed.into_iter().map(|(_, text)| text).collect()
    }

    /// What the writer says about a log: the answer of its current attempt. A snapshot of an
    /// older attempt does not show.
    fn log_stat(&self, id: &Uuid) -> Option<&LogStat> {
        let stat = self.log_snap.logs.get(id)?;
        self.log_attempt
            .get(id)
            .is_none_or(|t| *t == stat.ticket)
            .then_some(stat)
    }

    fn log_opened(&mut self, id: Uuid, subscribe: bool, cx: &mut Context<Self>) {
        let Some(spec) = self
            .log_rules()
            .iter()
            .filter_map(LogRule::spec)
            .find(|s| s.id == id)
        else {
            return;
        };
        let filter = spec.filter.clone();
        if subscribe && self.is_live() && self.coverage_of(&filter).offers_subscribe() {
            self.subscribe_for_log(&filter, cx);
        }
    }

    /// The user turns a log of the active profile on or off. The rule is saved (the command line
    /// profile keeps it for the session only). A live connection starts the log at once. A stop
    /// goes to the writer in any state, so no row stays at "Stopping…".
    pub(super) fn set_log_on(&mut self, id: Uuid, on: bool, cx: &mut Context<Self>) {
        let Some(spec) = self
            .log_rules()
            .iter()
            .filter_map(LogRule::spec)
            .find(|s| s.id == id)
            .cloned()
        else {
            return;
        };
        self.change_rules(|r| {
            if let Some(s) = spec_mut(r, id) {
                s.on = on;
            }
        });
        if on {
            if self.is_live() {
                self.open_log(&spec, self.gate.generation(), false);
            } else {
                self.new_attempt(id);
            }
        } else {
            self.log_pending.remove(&id);
            if let Err(why) = self.logs.stop(id) {
                tracing::warn!(why, "A log did not stop");
            }
        }
        if !self.any_log_on() {
            self.logs.set_feed(false);
        }
        cx.notify();
    }

    /// What the writer says now (for the popover of step C4 and for tests).
    #[cfg(all(test, feature = "broker-tests"))]
    pub(super) fn log_snapshot(&self) -> &crate::logwriter::Snapshot {
        &self.log_snap
    }

    /// The one shutdown path: the Quit action, the palette command, the title bar close, the
    /// native close and Restart to update. It seals the log writer and saves the settings at the
    /// same time, waits for each at most 1 s, starts the updater if the user asked for it, and
    /// then asks gpui to quit. A quit that the system starts goes to `on_app_quit` directly.
    pub(crate) fn begin_quit(&mut self, cx: &mut Context<Self>) {
        if self.quit_started {
            return;
        }
        self.quit_started = true;
        let wait = self.shutdown_wait(cx);
        let restart = self.update.restart.take();
        let background = cx.background_executor().clone();
        cx.spawn(async move |_, cx| {
            wait.await;
            // "Restart to update": the new process applies the update at its start. This runs
            // here, not in the quit handler, so a slow save cannot use up the quit time of gpui.
            if let Some(install) = restart {
                background
                    .spawn(async move {
                        let args = std::env::args_os().skip(1);
                        if let Err(e) = navigator_update::restart(&install, args) {
                            tracing::warn!(error = %e, "Cannot start the app again");
                        }
                    })
                    .await;
            }
            cx.update(|cx| cx.quit());
        })
        .detach();
    }

    /// Seals the writer and saves the settings. The future ends when both are done or after
    /// `SHUTDOWN_WAIT` for each.
    pub(super) fn shutdown_wait(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl Future<Output = ()> + use<> {
        // A resize that waits for its timer is saved too.
        if self.resize_save.take().is_some() {
            self.persist();
        }
        let seal = self.logs.seal();
        let flush = self.writer.as_ref().map(Writer::flush);
        let executor = cx.background_executor().clone();
        async move {
            let until = |rx: Option<tokio::sync::oneshot::Receiver<()>>| {
                let timer = executor.timer(SHUTDOWN_WAIT);
                async move {
                    if let Some(rx) = rx {
                        tokio::select! {
                            _ = rx => {}
                            () = timer => {}
                        }
                    }
                }
            };
            tokio::join!(until(seal), until(flush));
        }
    }

    /// `on_app_quit`: seals the writer if the shutdown path did not. The files are closed even
    /// when gpui gives only 200 ms.
    pub(super) fn quit_handler_seal(&mut self) -> Option<tokio::sync::oneshot::Receiver<()>> {
        if std::mem::replace(&mut self.quit_started, true) {
            None
        } else {
            self.logs.seal()
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Coverage, rows and state text
// ---------------------------------------------------------------------------------------------

/// What the subscriptions of the connection do for a log filter (design 4.3). A log writes only
/// the messages that the connection receives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Coverage {
    /// A granted ordinary subscription covers the filter.
    Covered,
    /// Only a granted shared subscription covers it.
    Shared,
    /// Only a pending one covers it.
    Pending,
    /// None covers it.
    Nothing,
}

impl Coverage {
    pub(super) fn note(self) -> Option<&'static str> {
        match self {
            Self::Shared => Some(
                "A shared subscription can get only part of the messages, and no retained messages when it subscribes.",
            ),
            Self::Nothing => Some("No active subscription covers the whole filter."),
            Self::Covered | Self::Pending => None,
        }
    }

    /// The dialog offers "Also subscribe to this filter".
    pub(super) fn offers_subscribe(self) -> bool {
        self == Self::Nothing
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Tone {
    Muted,
    Danger,
}

/// The state lines of a row: the main line and an optional note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RowState {
    pub text: String,
    pub tone: Tone,
    pub note: Option<String>,
    /// The log is open and writes (the line shows its counts).
    pub writing: bool,
}

/// The state lines of a log row. `live`: the connection is up.
pub(super) fn row_state(
    on: bool,
    stat: Option<&LogStat>,
    live: bool,
    dead: bool,
    cover: Coverage,
) -> RowState {
    let line = |text: &str, tone| RowState {
        text: text.to_string(),
        tone,
        note: None,
        writing: false,
    };
    if dead && on {
        return line(STOPPED_TEXT, Tone::Danger);
    }
    if let Some(LogStat {
        state: LogState::Failed(why),
        ..
    }) = stat
    {
        return line(why, Tone::Danger);
    }
    let writing = stat.filter(|s| s.state == LogState::Writing);
    if !on {
        return if writing.is_some() {
            line("Stopping…", Tone::Muted)
        } else {
            line("Off", Tone::Muted)
        };
    }
    let mut state = match writing {
        Some(s) => RowState {
            writing: true,
            ..line(&counts_text(s), Tone::Muted)
        },
        None if live => line("Starting…", Tone::Muted),
        None => line("Waiting for connection", Tone::Muted),
    };
    if live {
        state.note = match cover {
            Coverage::Pending => Some("Waiting for subscription".into()),
            c => c.note().map(str::to_string),
        };
    }
    state
}

fn counts_text(s: &LogStat) -> String {
    let n = s.records;
    format!(
        "{} {} · {}",
        group_digits(n),
        if n == 1 { "record" } else { "records" },
        crate::inspector::size_text(usize::try_from(s.bytes).unwrap_or(usize::MAX))
    )
}

/// The path with its middle cut when it is longer than `max` characters.
pub(super) fn shorten_path(path: &str, max: usize) -> String {
    let chars: Vec<char> = path.chars().collect();
    if chars.len() <= max {
        return path.to_string();
    }
    let (head, tail) = (max / 4, max - max / 4 - 1);
    let start: String = chars[..head].iter().collect();
    let end: String = chars[chars.len() - tail..].iter().collect();
    format!("{start}…{end}")
}

/// One row of the popover.
#[derive(Clone)]
struct LogRowData {
    key: SharedString,
    /// `None`: an invalid rule.
    id: Option<Uuid>,
    raw: Option<String>,
    filter: String,
    path: String,
    /// The switch shows on.
    on: bool,
    editable: bool,
    state: RowState,
}

impl Navigator {
    /// The rules of the active profile.
    fn log_rules(&self) -> &[LogRule] {
        self.profile.as_ref().map_or(&[], |p| p.logs.as_slice())
    }

    /// Computes the coverage of a filter again from the subscription rows (a handful of rows).
    pub(super) fn coverage_of(&self, filter: &str) -> Coverage {
        let mut best = Coverage::Nothing;
        for s in &self.subs.rows {
            if !navigator_core::topic::covers(&s.filter, filter) {
                continue;
            }
            let shared = navigator_core::topic::is_shared(&s.filter);
            match (&s.state, shared) {
                (SubState::Active(_), false) => return Coverage::Covered,
                (SubState::Active(_), true) => best = Coverage::Shared,
                (SubState::Pending, _) if best == Coverage::Nothing => best = Coverage::Pending,
                _ => {}
            }
        }
        best
    }

    fn log_row_data(&self) -> Vec<LogRowData> {
        let live = self.connected();
        let dead = self.log_snap.dead;
        self.log_rules()
            .iter()
            .enumerate()
            .map(|(i, rule)| match rule {
                LogRule::Valid(s) => {
                    let stat = self.log_stat(&s.id);
                    let state = row_state(s.on, stat, live, dead, self.coverage_of(&s.filter));
                    let writing = stat.is_some_and(|t| t.state == LogState::Writing);
                    LogRowData {
                        key: format!("{}", s.id).into(),
                        id: Some(s.id),
                        raw: None,
                        filter: s.filter.clone(),
                        path: s.path.display().to_string(),
                        on: s.on,
                        editable: !s.on && !writing,
                        state,
                    }
                }
                LogRule::Invalid { raw, error } => LogRowData {
                    key: format!("invalid-{i}").into(),
                    id: None,
                    raw: Some(raw.clone()),
                    filter: navigator_core::logrule::raw_filter(raw)
                        .unwrap_or_else(|| "Log rule".into()),
                    path: String::new(),
                    on: false,
                    editable: true,
                    state: RowState {
                        text: error.clone(),
                        tone: Tone::Danger,
                        note: None,
                        writing: false,
                    },
                },
            })
            .collect()
    }

    /// The number of logs that write now, and the number of problems. It reads the rules and the
    /// snapshot only: the rows are built when the popover is open.
    fn log_summary(&self) -> (usize, usize) {
        let (mut writing, mut bad) = (0, 0);
        for rule in self.log_rules() {
            match rule {
                LogRule::Invalid { .. } => bad += 1,
                LogRule::Valid(s) => {
                    let state = self.log_stat(&s.id).map(|t| &t.state);
                    if (self.log_snap.dead && s.on) || matches!(state, Some(LogState::Failed(_))) {
                        bad += 1;
                    } else if s.on && state == Some(&LogState::Writing) {
                        writing += 1;
                    }
                }
            }
        }
        (writing, bad + usize::from(self.log_snap.drops > 0))
    }

    // -----------------------------------------------------------------------------------------
    // Changes of the rules
    // -----------------------------------------------------------------------------------------

    /// Applies a change to the rules of the active profile and to its saved copy (a command line
    /// profile keeps them for the session only).
    fn change_rules(&mut self, f: impl Fn(&mut Vec<LogRule>)) {
        let Some(pid) = self.profile.as_ref().map(|p| p.id) else {
            return;
        };
        let session = self.session.as_ref().is_some_and(|s| s.id == pid);
        if let Some(p) = self.profile.as_mut() {
            f(&mut p.logs);
        }
        // The next connect takes the profile from the session again.
        if let Some(s) = self.session.as_mut().filter(|s| s.id == pid) {
            f(&mut s.logs);
        }
        if !session && let Some(saved) = self.settings.profiles.iter_mut().find(|p| p.id == pid) {
            f(&mut saved.logs);
            self.persist();
        }
    }

    /// Start or Save of the dialog. `Err` is the text for the dialog.
    pub(super) fn save_log(
        &mut self,
        save: super::logdialog::LogSave,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let spec = save.spec;
        spec.check()?;
        let rules = self.log_rules();
        let others = rules
            .iter()
            .filter_map(LogRule::spec)
            .filter(|s| s.id != spec.id);
        if others.clone().any(|s| s.filter == spec.filter) {
            return Err("A log of this connection has this filter already.".into());
        }
        if others.clone().any(|s| s.path == spec.path) {
            return Err("Another log of this connection writes to this file.".into());
        }
        let replaced = save.replaces.is_some();
        if save.edit {
            let off = rules
                .iter()
                .filter_map(LogRule::spec)
                .any(|s| s.id == spec.id && !s.on);
            if !off {
                return Err("Turn off the log to edit it.".into());
            }
        } else if rules.len() - usize::from(replaced) >= MAX_LOGS {
            return Err("A connection can have 5 logs.".into());
        }
        if save.subscribe
            && self
                .subs
                .get(&spec.filter)
                .is_some_and(|s| s.state.removal_accepted())
        {
            return Err(
                "This subscription is being removed. Finish that in Subscriptions first.".into(),
            );
        }
        if save.edit {
            let new = spec.clone();
            self.change_rules(move |r| {
                if let Some(s) = spec_mut(r, new.id) {
                    *s = new.clone();
                }
            });
            // The error of a failed log goes away with the edit.
            if let Err(why) = self.logs.stop(spec.id) {
                tracing::warn!(why, "A log did not stop");
            }
        } else {
            let new = spec.clone();
            let (gone, pushed) = (save.replaces.clone(), new.clone());
            self.change_rules(move |r| {
                r.retain(
                    |x| !matches!((x, &gone), (LogRule::Invalid { raw, .. }, Some(g)) if raw == g),
                );
                r.push(LogRule::Valid(pushed.clone()));
            });
            // A log that is added while the connection is down starts at the connect. The
            // subscription follows when the writer has opened the file.
            if self.is_live() {
                self.open_log(&new, self.gate.generation(), save.subscribe);
            }
        }
        cx.notify();
        Ok(())
    }

    /// "Also subscribe to this filter": a normal subscription, QoS 0, default options. An active
    /// or pending row is used as it is. A failed row is tried again.
    fn subscribe_for_log(&mut self, filter: &str, cx: &mut Context<Self>) {
        match self.subs.get(filter).map(|s| s.state.clone()) {
            Some(SubState::Failed(_)) => self.retry_sub(filter, cx),
            Some(_) => {}
            None => {
                let req = self.subs.new_req();
                match self.send_subscribe(filter, Qos::AtMostOnce, SubOptions::default(), req) {
                    Ok(()) => {
                        self.subs.push(filter, Qos::AtMostOnce);
                        if let Some(s) = self.subs.row(filter) {
                            s.req = req;
                        }
                        self.persist_subs();
                    }
                    Err(e) => self.sub_error = Some(send_error_text(e).into()),
                }
            }
        }
    }

    /// Removes a rule. A log that is on stops first. The file stays on disk.
    fn remove_log(
        &mut self,
        id: Option<Uuid>,
        raw: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = id {
            self.set_log_on(id, false, cx);
        }
        self.change_rules(move |r| {
            r.retain(|x| match (x, id, &raw) {
                (LogRule::Valid(s), Some(id), _) => s.id != id,
                (LogRule::Invalid { raw: r, .. }, None, Some(raw)) => r != raw,
                _ => true,
            });
        });
        // The status bar button goes with the last rule: the focus goes to the message list.
        if self.log_rules().is_empty() {
            self.logs_open = false;
            self.list_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn confirm_remove_log(
        &mut self,
        id: Option<Uuid>,
        raw: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, _| {
            let (weak, raw) = (weak.clone(), raw.clone());
            alert
                .title("Remove this log?")
                .description("The file stays on disk.")
                .confirm()
                .ok_text("Remove")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Cancel")
                .on_ok(move |_, window, cx| {
                    let raw = raw.clone();
                    weak.update(cx, |v, cx| v.remove_log(id, raw, window, cx))
                        .ok();
                    true
                })
        });
    }

    /// "Edit…" of a row. A valid rule opens with its own values. An invalid one opens as a new
    /// log with what can be read from it, and the save replaces the invalid rule.
    fn edit_log_dialog(
        &mut self,
        id: Option<Uuid>,
        raw: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let spec = id.and_then(|id| {
            self.log_rules()
                .iter()
                .filter_map(LogRule::spec)
                .find(|s| s.id == id)
                .cloned()
        });
        let form = match spec {
            Some(s) => super::logdialog::LogForm {
                edit: Some(s.id),
                filter: s.filter,
                fields: s.fields,
                path: Some(s.path),
                parent_hint: false,
                replaces: None,
            },
            None => {
                let filter = raw
                    .as_deref()
                    .and_then(navigator_core::logrule::raw_filter)
                    .unwrap_or_default();
                super::logdialog::LogForm {
                    replaces: raw,
                    ..super::logdialog::LogForm::new(filter)
                }
            }
        };
        self.open_log_dialog(form, window, cx);
    }

    /// "Log to file…" of the Details menu: a leaf gives its topic, a topic with subtopics gives
    /// `topic/#`.
    pub(super) fn log_selected_topic(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((topic, node)) = self.selected_topic() else {
            return;
        };
        let parent = node
            .and_then(|id| self.store.get(id))
            .is_some_and(|n| n.has_children);
        let mut form =
            super::logdialog::LogForm::new(if parent { format!("{topic}/#") } else { topic });
        form.parent_hint = parent;
        self.open_log_dialog(form, window, cx);
    }

    /// "Turn all off": every log of the profile that is on stops, and is saved as off.
    pub(super) fn turn_all_logs_off(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<Uuid> = self
            .log_rules()
            .iter()
            .filter_map(LogRule::spec)
            .filter(|s| s.on)
            .map(|s| s.id)
            .collect();
        for id in ids {
            self.set_log_on(id, false, cx);
        }
    }

    pub(super) fn any_log_on(&self) -> bool {
        self.log_rules()
            .iter()
            .filter_map(LogRule::spec)
            .any(|s| s.on)
    }

    pub(super) fn any_log(&self) -> bool {
        !self.log_rules().is_empty()
    }

    /// "Logs: Show": opens the popover.
    pub(super) fn show_logs(&mut self, cx: &mut Context<Self>) {
        if self.any_log() {
            self.logs_open = true;
            cx.notify();
        }
    }

    // -----------------------------------------------------------------------------------------
    // The status bar button and the popover
    // -----------------------------------------------------------------------------------------

    /// The status bar button, only when the connection has at least one log.
    pub(super) fn logs_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.any_log() {
            return None;
        }
        let (writing, problems) = self.log_summary();
        let rows = self.logs_open.then(|| Rc::new(self.log_row_data()));
        let (drops, full) = (self.log_snap.drops, self.log_snap.nearly_full);
        let full_rules = self.log_rules().len() >= MAX_LOGS;
        let any_on = self.any_log_on();
        let weak = cx.entity().downgrade();
        let pop_focus = self.logs_pop_focus.clone();
        let theme = cx.theme();
        let (success, warning, muted, danger, ui_font, mono) = (
            theme.success,
            theme.warning,
            theme.muted_foreground,
            theme.danger,
            theme.font_family.clone(),
            theme.mono_font_family.clone(),
        );
        let label = if full {
            "Log queue nearly full".to_string()
        } else if problems > 0 {
            format!(
                "Logs: {problems} {}",
                if problems == 1 { "problem" } else { "problems" }
            )
        } else if writing > 0 {
            format!("{writing} logging")
        } else {
            "Logs".to_string()
        };
        let warn = full || problems > 0;
        let button = Button::new("logs-button")
            .debug_selector(|| "logs-button".into())
            .track_focus(&self.logs_focus)
            .xsmall()
            .ghost()
            .tooltip("Message logs")
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .when(warn, |d| {
                        // The words keep the text colour: amber text is weak on a light theme.
                        d.child(
                            Icon::new(IconName::TriangleAlert)
                                .xsmall()
                                .text_color(warning),
                        )
                    })
                    .when(!warn && writing > 0, |d| {
                        d.child(div().flex_none().size_2().rounded_full().bg(success))
                    })
                    .child(label),
            );
        Some(
            Popover::new("status-logs")
                .anchor(gpui_kit::Anchor::BottomRight)
                .open(self.logs_open)
                .track_focus(&self.logs_pop_focus)
                .on_open_change({
                    let weak = weak.clone();
                    move |open: &bool, window, cx| {
                        let open = *open;
                        weak.update(cx, |v, cx| {
                            v.logs_open = open;
                            // Escape and a click outside both end here. The button takes the focus.
                            if !open {
                                v.logs_focus.focus(window, cx);
                            }
                            cx.notify();
                        })
                        .ok();
                    }
                })
                .trigger(button)
                .content(move |_, _, _| {
                    let weak = weak.clone();
                    let notes = [
                        full.then(|| "The log writer cannot keep up. Messages are dropped when the queue cannot hold them.".to_string()),
                        (drops > 0).then(|| format!("{} received messages were not checked for logging (queue full).", group_digits(drops))),
                    ];
                    v_flex()
                        .key_context(super::DIALOG_BODY)
                        .track_focus(&pop_focus)
                        // Escape closes the popover and gives the focus to the button.
                        .on_key_down({
                            let weak = weak.clone();
                            move |ev, window, cx| {
                                if ev.keystroke.key == "escape" {
                                    cx.stop_propagation();
                                    weak.update(cx, |v, cx| {
                                        v.logs_open = false;
                                        v.logs_focus.focus(window, cx);
                                        cx.notify();
                                    })
                                    .ok();
                                }
                            }
                        })
                        .w(ui(440.))
                        .gap_2()
                        .p_1()
                        .font_family(ui_font.clone())
                        .child(div().text_sm().child("Logs"))
                        .children(notes.into_iter().flatten().map(|t| {
                            div().text_xs().text_color(danger).child(t)
                        }))
                        .child(
                            v_flex()
                                .id("log-rows")
                                .max_h(ui(272.))
                                .overflow_y_scroll()
                                .gap_2()
                                .children(rows.iter().flat_map(|r| r.iter()).map(|r| log_row(r, &weak, [muted, warning, danger], mono.clone()))),
                        )
                        .child(
                            h_flex()
                                .gap_2()
                                .justify_end()
                                .when(any_on, |d| {
                                    let weak = weak.clone();
                                    d.child(
                                        Button::new("logs-off-all")
                                            .debug_selector(|| "logs-off-all".into())
                                            .small()
                                            .label("Turn all off")
                                            .on_click(move |_, _, cx| {
                                                weak.update(cx, |v, cx| v.turn_all_logs_off(cx)).ok();
                                            }),
                                    )
                                })
                                .child({
                                    let weak = weak.clone();
                                    Button::new("logs-add")
                                        .debug_selector(|| "logs-add".into())
                                        .small()
                                        .label("Add log…")
                                        .disabled(full_rules)
                                        .when(full_rules, |b| b.tooltip("A connection can have 5 logs."))
                                        .on_click(move |_, window, cx| {
                                            weak.update(cx, |v, cx| {
                                                v.logs_open = false;
                                                // The dialog gives the focus back to this button.
                                                v.logs_focus.focus(window, cx);
                                                cx.defer_in(window, |v, window, cx| {
                                                    v.open_log_dialog(super::logdialog::LogForm::new(""), window, cx)
                                                });
                                                cx.notify();
                                            })
                                            .ok();
                                        })
                                }),
                        )
                        .into_any_element()
                })
                .into_any_element(),
        )
    }
}

fn log_row(
    r: &LogRowData,
    weak: &WeakEntity<Navigator>,
    colours: [Hsla; 3],
    mono: SharedString,
) -> impl IntoElement + use<> {
    let [muted, _, danger] = colours;
    let key = r.key.clone();
    let filter = SharedString::from(r.filter.clone());
    let tone = |t: Tone| match t {
        Tone::Muted => muted,
        Tone::Danger => danger,
    };
    let state_colour = tone(r.state.tone);
    let note = r.state.note.clone();
    let full_path = SharedString::from(r.path.clone());
    let short = shorten_path(&r.path, 52);
    let (id, editable) = (r.id, r.editable);
    let on = r.on;
    let sw_filter = filter.clone();
    h_flex()
        .gap_2()
        .items_start()
        .w_full()
        .child(
            div()
                .debug_selector({
                    let f = filter.clone();
                    move || format!("log-switch-{f}")
                })
                .pt_0p5()
                .child(
                    Switch::new(SharedString::from(format!("log-switch-{key}")))
                        .checked(on)
                        .disabled(id.is_none())
                        .accessibility_label(format!("Log {sw_filter}"))
                        .on_change({
                            let weak = weak.clone();
                            move |on: &bool, _, cx| {
                                let (on, weak) = (*on, weak.clone());
                                if let Some(id) = id {
                                    weak.update(cx, |v, cx| v.set_log_on(id, on, cx)).ok();
                                }
                            }
                        }),
                ),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_sm()
                        .font_family(mono)
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(safe(&filter)),
                )
                .when(!r.path.is_empty(), |d| {
                    d.child(
                        div()
                            .id(SharedString::from(format!("log-path-{key}")))
                            .tooltip({
                                let tip = full_path.clone();
                                move |window, cx| {
                                    gpui_kit::component::tooltip::Tooltip::new(tip.clone())
                                        .build(window, cx)
                                }
                            })
                            .text_xs()
                            .text_color(muted)
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(short),
                    )
                })
                .child(
                    div()
                        .debug_selector({
                            let f = filter.clone();
                            move || format!("log-state-{f}")
                        })
                        .text_xs()
                        .text_color(state_colour)
                        .child(r.state.text.clone()),
                )
                .children(note.map(|n| div().text_xs().text_color(muted).child(n))),
        )
        .child(log_menu(r, weak, editable))
}

fn log_menu(
    r: &LogRowData,
    weak: &WeakEntity<Navigator>,
    editable: bool,
) -> impl IntoElement + use<> {
    let (id, raw, filter, path) = (r.id, r.raw.clone(), r.filter.clone(), r.path.clone());
    let key = r.key.clone();
    let weak = weak.clone();
    let debug = r.filter.clone();
    Button::new(SharedString::from(format!("log-menu-{key}")))
        .debug_selector(move || format!("log-menu-{debug}"))
        .ghost()
        .xsmall()
        .icon(IconName::Ellipsis)
        .tab_stop(true)
        .tooltip("Log actions")
        .dropdown_menu(move |menu, _, _| {
            let mut menu = menu;
            if id.is_some() {
                let p = path.clone();
                menu = menu.item(PopupMenuItem::new("Open file").on_click(move |_, _, cx| {
                    cx.open_with_system(std::path::Path::new(&p));
                }));
                let p = path.clone();
                menu = menu.item(
                    PopupMenuItem::new("Show in folder").on_click(move |_, _, cx| {
                        cx.reveal_path(std::path::Path::new(&p));
                    }),
                );
                let p = path.clone();
                menu = menu.item(
                    PopupMenuItem::new("Copy path").on_click(move |_, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(p.clone()));
                        window.push_notification(Notification::success("Path copied."), cx);
                    }),
                );
                let f = filter.clone();
                menu = menu.item(PopupMenuItem::new("Copy filter").on_click(
                    move |_, window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(f.clone()));
                        window.push_notification(Notification::success("Filter copied."), cx);
                    },
                ));
            }
            let w = weak.clone();
            let (edit_id, raw_edit) = (id, raw.clone());
            menu = menu.item(PopupMenuItem::new("Edit…").disabled(!editable).on_click(
                move |_, window, cx| {
                    let (w, raw_edit) = (w.clone(), raw_edit.clone());
                    // The menu closes first. The dialog then gives the focus back.
                    window.defer(cx, move |window, cx| {
                        w.update(cx, |v, cx| v.edit_log_dialog(edit_id, raw_edit, window, cx))
                            .ok();
                    });
                },
            ));
            let (w, raw) = (weak.clone(), raw.clone());
            menu.separator()
                .item(
                    PopupMenuItem::new("Remove")
                        .danger()
                        .on_click(move |_, window, cx| {
                            let (w, raw) = (w.clone(), raw.clone());
                            window.defer(cx, move |window, cx| {
                                w.update(cx, |v, cx| v.confirm_remove_log(id, raw, window, cx))
                                    .ok();
                            });
                        }),
                )
        })
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: the gpui glob import brings its own `test` macro.
    use super::{Coverage, Tone, row_state, shorten_path};
    use crate::logwriter::{LogStat, LogState};

    fn stat(state: LogState) -> LogStat {
        LogStat {
            ticket: 0,
            state,
            records: 12_034,
            bytes: 3_500_000,
        }
    }

    #[test]
    fn a_row_says_what_the_log_does() {
        let on =
            |stat: Option<LogStat>, live, cover| row_state(true, stat.as_ref(), live, false, cover);
        assert_eq!(
            on(None, false, Coverage::Covered).text,
            "Waiting for connection"
        );
        assert_eq!(on(None, true, Coverage::Covered).text, "Starting…");
        let writing = on(Some(stat(LogState::Writing)), true, Coverage::Covered);
        assert_eq!(writing.text, "12 034 records · 3.3 MiB");
        assert!(writing.writing && writing.note.is_none());
        // The counts stay, and the note comes with them.
        let none = on(Some(stat(LogState::Writing)), true, Coverage::Nothing);
        assert!(none.writing);
        assert_eq!(
            none.note.as_deref(),
            Some("No active subscription covers the whole filter.")
        );
        let pending = on(Some(stat(LogState::Writing)), true, Coverage::Pending);
        assert_eq!(pending.note.as_deref(), Some("Waiting for subscription"));
        // An error wins, in the danger tone.
        let failed = on(
            Some(stat(LogState::Failed("The disk is full.".into()))),
            true,
            Coverage::Covered,
        );
        assert_eq!(
            (failed.text.as_str(), failed.tone),
            ("The disk is full.", Tone::Danger)
        );
        // Off, and the stop that is not done.
        let off =
            |stat: Option<LogStat>| row_state(false, stat.as_ref(), true, false, Coverage::Nothing);
        assert_eq!(off(None).text, "Off");
        assert_eq!(off(Some(stat(LogState::Writing))).text, "Stopping…");
        assert!(off(None).note.is_none());
        // A dead writer.
        assert_eq!(
            row_state(true, None, true, true, Coverage::Covered).text,
            "The log writer stopped."
        );
    }

    #[test]
    fn a_long_path_loses_its_middle() {
        assert_eq!(shorten_path("/a/b.jsonl", 52), "/a/b.jsonl");
        let long = format!("/home/user/{}/plant-line1-all.jsonl", "d".repeat(80));
        let s = shorten_path(&long, 52);
        assert_eq!(s.chars().count(), 52);
        assert!(s.contains('…') && s.ends_with("plant-line1-all.jsonl"));
    }
}
