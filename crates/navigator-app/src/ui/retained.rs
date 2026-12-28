//! Delete the retained messages below a topic: the header "Message actions" menu, the question,
//! the paced batch and its status bar item (docs/plans/2026-12-26-clear-retained-below.md).

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};

use gpui_kit::component::button::ButtonVariant;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::notification::{Notification, NotificationType};
use navigator_core::net::PublishResult;

use super::*;
use crate::composer::Draft;

/// The least time between two new counts in the status bar.
const SHOW_EVERY: Duration = Duration::from_millis(250);
/// Most topics that the question lists.
const LISTED: usize = 5;

/// One running delete. It ends when nothing waits and nothing is in flight, or with the
/// connection.
pub(super) struct ClearBatch {
    todo: VecDeque<String>,
    /// The op ids of the deletes with no result yet.
    in_flight: HashSet<u64>,
    done: usize,
    failed: usize,
    /// Results with no answer (a timeout or the end of the connection): the broker may have
    /// deleted these.
    unknown: usize,
    first_error: Option<String>,
    total: usize,
    /// MQTT 3.1.1: an acknowledgement does not show that the broker deleted the message.
    ack_only: bool,
    /// `(generation, attempt)` of the connection at the start.
    wave: (u64, u64),
    cancelled: bool,
    /// The count in the status bar, and when it changed.
    shown: usize,
    shown_at: Instant,
}

/// Why `send` did not send a delete.
enum SendFail {
    /// A queue is full. A later try can pass.
    Full,
    /// The net thread stopped.
    Closed,
    /// This topic cannot be sent.
    Invalid(String),
}

/// How a batch ended.
#[derive(Debug, PartialEq, Eq)]
enum End {
    /// Nothing waits and nothing is in flight.
    Done,
    /// The app could not send. The text says why.
    Stopped(&'static str),
    ConnectionEnded,
}

impl ClearBatch {
    fn new(topics: Vec<String>, wave: (u64, u64), ack_only: bool) -> Self {
        Self {
            total: topics.len(),
            todo: topics.into(),
            in_flight: HashSet::new(),
            done: 0,
            failed: 0,
            unknown: 0,
            first_error: None,
            ack_only,
            wave,
            cancelled: false,
            shown: 0,
            shown_at: Instant::now(),
        }
    }

    /// Sends until `cap` deletes are in flight. `live` is the `(generation, attempt)` of the
    /// connection now, if it is up. `send` gives the op id. `None`: the batch goes on.
    fn refill(
        &mut self,
        live: Option<(u64, u64)>,
        cap: usize,
        mut send: impl FnMut(&str) -> Result<u64, SendFail>,
    ) -> Option<End> {
        // An unknown result ends the connection, also before the status shows it.
        if live != Some(self.wave) || self.unknown > 0 {
            return Some(End::ConnectionEnded);
        }
        while self.in_flight.len() < cap
            && let Some(topic) = self.todo.pop_front()
        {
            match send(&topic) {
                Ok(op_id) => {
                    self.in_flight.insert(op_id);
                }
                Err(SendFail::Invalid(why)) => self.fail(why),
                Err(SendFail::Full) => {
                    self.todo.push_front(topic);
                    // No result will come to start the next refill.
                    if self.in_flight.is_empty() {
                        return Some(End::Stopped(send_error_text(SendError::Full)));
                    }
                    break;
                }
                Err(SendFail::Closed) => {
                    return Some(End::Stopped(send_error_text(SendError::Closed)));
                }
            }
        }
        (self.todo.is_empty() && self.in_flight.is_empty()).then_some(End::Done)
    }

    fn fail(&mut self, why: String) {
        self.failed += 1;
        self.first_error.get_or_insert(why);
    }

    fn on_result(&mut self, op_id: u64, result: &PublishResult) {
        if !self.in_flight.remove(&op_id) {
            return;
        }
        match result {
            PublishResult::Sent | PublishResult::Acknowledged => self.done += 1,
            // A timeout also ends the session.
            PublishResult::TimedOut | PublishResult::LostOnDisconnect => self.unknown += 1,
            other => self.fail(status_text(&status_from_result(other.clone()))),
        }
    }

    fn count(&mut self) {
        self.shown = self.done + self.failed;
        self.shown_at = Instant::now();
    }

    /// Stops sending. The deletes in flight finish.
    fn cancel(&mut self) {
        self.todo.clear();
        self.cancelled = true;
        self.count();
    }

    /// The type and the text of the one notification at the end.
    fn report(&self, end: &End) -> (NotificationType, String) {
        let (done, total) = (self.done, self.total);
        let count = |n: usize, what: &str| {
            let s = if n == 1 { "" } else { "s" };
            format!("{n} {what}{s}")
        };
        let requests = count(total, "delete request");
        let deleted = if self.ack_only {
            format!("The broker acknowledged {done} of {requests}.")
        } else {
            format!("Deleted {done} of {}.", count(total, "retained message"))
        };
        let cancelled = if self.cancelled { " Cancelled." } else { "" };
        let error = |text: String| (NotificationType::Error, text);
        let lost = self.unknown > 0 || (*end == End::ConnectionEnded && !self.in_flight.is_empty());
        match end {
            _ if lost => error(format!(
                "The broker acknowledged {done} of {requests}. The connection ended. Other \
                 requests may have succeeded."
            )),
            End::ConnectionEnded => error(format!("{deleted} The connection ended.")),
            End::Stopped(why) => error(format!("{deleted} {why}")),
            End::Done if self.failed > 0 => error(format!(
                "{deleted} {} failed: {}.{cancelled}",
                self.failed,
                self.first_error
                    .as_deref()
                    .unwrap_or_default()
                    .trim_end_matches('.'),
            )),
            End::Done if done < total => (NotificationType::Info, format!("{deleted}{cancelled}")),
            End::Done => (
                NotificationType::Success,
                if self.ack_only {
                    format!("The broker acknowledged {}.", count(done, "delete request"))
                } else {
                    format!("Deleted {}.", count(done, "retained message"))
                },
            ),
        }
    }
}

/// `s` with its middle replaced by `…` if it has more than `max` characters.
fn middle(s: &str, max: usize) -> String {
    let n = s.chars().count();
    if n <= max {
        return s.to_owned();
    }
    let head = (max - 1) / 2;
    let start: String = s.chars().take(head).collect();
    let end: String = s.chars().skip(n - (max - 1 - head)).collect();
    format!("{start}…{end}")
}

impl Navigator {
    /// The selected topic and its node, if it has topics below in the live tree.
    pub(super) fn delete_below_target(&self) -> Option<(String, NodeId)> {
        let (topic, id) = self.selected_topic()?;
        let id = id?;
        self.store.has_live_children(id).then_some((topic, id))
    }

    /// The "⋯" button of the header, with its menu.
    pub(super) fn render_message_actions(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let weak = cx.entity().downgrade();
        let focus = self.actions_focus.clone();
        let (can_clear, connected) = (self.can_clear(), self.connected());
        let running = self.clear_batch.is_some();
        let below = self.delete_below_target().map(|(topic, _)| topic);
        Button::new("message-actions")
            .track_focus(&self.actions_focus)
            .debug_selector(|| "message-actions".into())
            .small()
            .ghost()
            .icon(IconName::Ellipsis)
            .tab_stop(true)
            .tooltip("Message actions")
            .accessibility_label("Message actions")
            .dropdown_menu(move |menu, _, _| {
                let nav = weak.clone();
                let mut menu = menu.action_context(focus.clone()).item(
                    PopupMenuItem::new("Clear local messages…")
                        .disabled(!can_clear)
                        .on_click(move |_, window, cx| {
                            // The menu closes first and gives the focus to its button. The
                            // dialog then gives it back there.
                            nav.update(cx, |_, cx| {
                                cx.defer_in(window, |v, w, cx| v.confirm_clear_messages(w, cx));
                            })
                            .ok();
                        }),
                );
                if !connected {
                    return menu;
                }
                menu = menu.separator().label("Broker");
                let Some(topic) = below.clone() else {
                    return menu.label("Select a parent topic");
                };
                if running {
                    return menu.item(PopupMenuItem::new("Delete in progress").disabled(true));
                }
                let label = format!(
                    "Delete retained below \"{}\"…",
                    middle(&display_safe(&topic), 36)
                );
                let nav = weak.clone();
                menu.item(
                    PopupMenuItem::new(label)
                        .danger()
                        .on_click(move |_, window, cx| {
                            let topic = topic.clone();
                            nav.update(cx, |_, cx| {
                                cx.defer_in(window, move |v, w, cx| {
                                    if v.delete_below_target().is_some_and(|(t, _)| t == topic) {
                                        v.confirm_delete_below(w, cx);
                                    }
                                });
                            })
                            .ok();
                        }),
                )
            })
    }

    /// Asks before it deletes the retained messages below the selected topic.
    pub(super) fn confirm_delete_below(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((topic, id)) = self.delete_below_target() else {
            return;
        };
        let now = SystemTime::now();
        let topics = self.store.retained_below(id, now);
        let safe = display_safe(&topic).into_owned();
        let total = topics.len();
        if total == 0 {
            let note = Notification::info(format!("No known retained messages below \"{safe}\"."));
            self.notify(note, window, cx);
            return;
        }
        let noun = if total == 1 {
            "retained message"
        } else {
            "retained messages"
        };
        // The topic has its own line, so it does not wrap in the middle.
        let title = format!("Delete {total} {noun} below\n\"{safe}\"?");
        let mut body = format!(
            "The broker deletes these retained messages. Only topics known to this app are \
             included. To include more, subscribe to {safe}/# first."
        );
        if self.store.has_retained_at(id, now) {
            body.push_str(" The retained message on this topic stays.");
        }
        if !self.filter_input.read(cx).value().is_empty()
            || self.show_only.is_some()
            || self.store.is_paused()
        {
            body.push_str(" This includes topics hidden by the filter or Pause.");
        }
        let prefix = format!("{topic}/");
        let listed: Vec<SharedString> = topics
            .iter()
            .take(LISTED)
            .map(|t| {
                display_safe(t.strip_prefix(&prefix).unwrap_or(t))
                    .into_owned()
                    .into()
            })
            .collect();
        let more = total - listed.len();
        // The dialog can draw again: only "Delete from broker" takes the list.
        let topics = Rc::new(RefCell::new(Some(topics)));
        let weak = cx.entity().downgrade();
        window.open_alert_dialog(cx, move |alert, _, cx| {
            let (weak, topics) = (weak.clone(), topics.clone());
            let theme = cx.theme();
            alert
                .title(title.clone())
                .description(body.clone())
                .child(
                    v_flex()
                        .debug_selector(move || format!("delete-below-{total}"))
                        .w_full()
                        .min_w_0()
                        .text_sm()
                        .text_color(theme.muted_foreground)
                        .children(listed.iter().map(|t| {
                            div()
                                .truncate()
                                .font_family(theme.mono_font_family.clone())
                                .child(t.clone())
                        }))
                        .when(more > 0, |d| d.child(format!("and {more} more"))),
                )
                .confirm()
                .ok_text("Delete from broker")
                .ok_variant(ButtonVariant::Danger)
                .cancel_text("Cancel")
                .on_ok(move |_, window, cx| {
                    if let Some(topics) = topics.borrow_mut().take() {
                        weak.update(cx, |v, cx| v.start_delete_below(topics, window, cx))
                            .ok();
                    }
                    true
                })
        });
    }

    fn start_delete_below(
        &mut self,
        topics: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let live = self.live_wave();
        let why = match live {
            _ if self.clear_batch.is_some() => "A retained delete is running.",
            None => "Not connected.",
            Some(wave) => {
                // The sheet of a narrow window covers the status bar.
                // Not in a wide window: it would also close the broker statistics.
                if self.sheet_open {
                    self.close_details_sheet(window, cx);
                }
                let ack_only = self.conn_protocol == Protocol::V311;
                self.clear_batch = Some(ClearBatch::new(topics, wave, ack_only));
                self.batch_flush(cx);
                cx.notify();
                return;
            }
        };
        self.notify(Notification::error(why).autohide(false), window, cx);
    }

    /// `(generation, attempt)` of the connection, if it is up now. The cached status can be old.
    fn live_wave(&self) -> Option<(u64, u64)> {
        let s = self.net.status.borrow();
        (s.state == ConnState::Connected).then_some((s.generation, s.attempt))
    }

    /// Most deletes in flight: half of the broker window, at most 32.
    fn delete_cap(&self) -> usize {
        match self.details.current(&self.status) {
            Some(d) => {
                d.v5.as_ref()
                    .map_or(16, |v| usize::from(v.receive_max / 2).clamp(1, 32))
            }
            None if self.conn_protocol == Protocol::V311 => 16,
            // MQTT 5: the CONNACK facts have not come yet.
            None => 1,
        }
    }

    /// An empty retained publish with QoS 1. It adds no row to the message list.
    fn send_retained_delete(&mut self, topic: &str) -> Result<u64, SendFail> {
        let draft = Draft {
            topic: topic.to_owned(),
            qos: Qos::AtLeastOnce,
            retain: true,
            ..Draft::default()
        };
        let mut out = self
            .checked_outgoing(&draft, 0)
            .map_err(SendFail::Invalid)?;
        let op_id = self.next_op;
        out.op_id = op_id;
        self.next_op += 1;
        self.net
            .send(Command::Publish(Box::new(out)))
            .map_err(|e| match e {
                SendError::Full => SendFail::Full,
                SendError::Closed => SendFail::Closed,
            })?;
        self.store.note_retained_clear(op_id, topic);
        Ok(op_id)
    }

    /// A result of the net thread.
    pub(super) fn batch_result(&mut self, op_id: u64, result: &PublishResult) {
        if let Some(b) = &mut self.clear_batch {
            b.on_result(op_id, result);
        }
    }

    /// The start of a batch, the end of a batch of net events, or a new status: sends more, or
    /// ends the batch.
    pub(super) fn batch_flush(&mut self, cx: &mut Context<Self>) {
        let Some(mut b) = self.clear_batch.take() else {
            return;
        };
        let (live, cap) = (self.live_wave(), self.delete_cap());
        let end = b.refill(live, cap, |topic| self.send_retained_delete(topic));
        if self.store.has_work() {
            self.kick_work();
        }
        match end {
            Some(end) => self.batch_report(&b, &end, cx),
            None => {
                if b.shown_at.elapsed() >= SHOW_EVERY {
                    b.count();
                }
                self.clear_batch = Some(b);
            }
        }
    }

    /// The user ends the connection: the batch ends now.
    pub(super) fn batch_disconnect(&mut self, cx: &mut Context<Self>) {
        if let Some(b) = self.clear_batch.take() {
            self.batch_report(&b, &End::ConnectionEnded, cx);
            cx.notify();
        }
    }

    fn batch_report(&mut self, b: &ClearBatch, end: &End, cx: &mut Context<Self>) {
        let (kind, text) = b.report(end);
        // A test cannot read the text of a notification.
        #[cfg(test)]
        {
            self.last_delete_report = text.clone();
        }
        let mut note = Notification::new().message(text).with_type(kind);
        // Errors stay until the user closes them.
        if matches!(kind, NotificationType::Error) {
            note = note.autohide(false);
        }
        let window = self.window_handle;
        // The event and status handlers have no window.
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, cx| window.push_notification(note, cx))
                .ok();
        });
    }

    fn batch_cancel(&mut self, cx: &mut Context<Self>) {
        if let Some(b) = &mut self.clear_batch {
            b.cancel();
            self.batch_flush(cx);
            cx.notify();
        }
    }

    /// The progress of the running delete, with Cancel.
    pub(super) fn batch_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let b = self.clear_batch.as_ref()?;
        let mono = cx.theme().mono_font_family.clone();
        Some(
            h_flex()
                .debug_selector(|| "retained-progress".into())
                .flex_shrink_0()
                .items_center()
                .gap_1()
                .child(if b.cancelled {
                    "Cancelling"
                } else {
                    "Deleting retained"
                })
                .child(
                    // The count has the width of the total: the label does not move.
                    div().font_family(mono).child(format!(
                        "{:>w$} / {}",
                        b.shown,
                        b.total,
                        w = b.total.to_string().len()
                    )),
                )
                .when(!b.cancelled, |d| {
                    d.child(
                        Button::new("retained-cancel")
                            .debug_selector(|| "retained-cancel".into())
                            .xsmall()
                            .label("Cancel")
                            .tooltip("Stop sending delete requests")
                            .on_click(cx.listener(|v, _, _, cx| v.batch_cancel(cx))),
                    )
                })
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{ClearBatch, End, NotificationType, SendFail};
    use navigator_core::net::PublishResult;

    fn batch(n: usize) -> ClearBatch {
        ClearBatch::new((0..n).map(|i| format!("t/{i}")).collect(), (1, 0), false)
    }

    /// One refill with a fake send: the op ids count up from `next`, or each send fails.
    fn refill(b: &mut ClearBatch, next: &mut u64, fail: Option<fn() -> SendFail>) -> Option<End> {
        b.refill(Some((1, 0)), 3, |_| match fail {
            Some(f) => Err(f()),
            None => {
                *next += 1;
                Ok(*next)
            }
        })
    }

    #[test]
    fn a_batch_keeps_at_most_cap_in_flight_and_ends_after_the_last_result() {
        let (mut b, mut op) = (batch(5), 0);
        assert_eq!(refill(&mut b, &mut op, None), None);
        assert_eq!((b.in_flight.len(), b.todo.len()), (3, 2));
        b.on_result(1, &PublishResult::Acknowledged);
        // A result of another publish changes nothing.
        b.on_result(99, &PublishResult::Acknowledged);
        // A full queue waits for the results in flight.
        assert_eq!(refill(&mut b, &mut op, Some(|| SendFail::Full)), None);
        assert_eq!((b.done, b.todo.len()), (1, 2));
        assert_eq!(refill(&mut b, &mut op, None), None);
        b.cancel();
        assert!(b.todo.is_empty());
        for id in 2..=3 {
            b.on_result(id, &PublishResult::Acknowledged);
            assert_eq!(refill(&mut b, &mut op, None), None);
        }
        b.on_result(4, &PublishResult::Rejected("no".into()));
        assert_eq!(refill(&mut b, &mut op, None), Some(End::Done));
        assert_eq!((op, b.done, b.failed), (4, 3, 1));
    }

    #[test]
    fn a_batch_ends_with_its_connection() {
        let (mut b, mut op) = (batch(5), 0);
        assert_eq!(refill(&mut b, &mut op, None), None);
        b.on_result(1, &PublishResult::Acknowledged);
        b.on_result(2, &PublishResult::LostOnDisconnect);
        // Another attempt, or no connection: nothing more goes out.
        for live in [Some((1, 1)), None] {
            let end = b.refill(live, 3, |_| unreachable!("no send"));
            assert_eq!(end, Some(End::ConnectionEnded));
        }
        assert_eq!(
            (b.done, b.unknown, b.failed, b.in_flight.len()),
            (1, 1, 0, 1)
        );
    }

    #[test]
    fn a_timeout_or_a_lost_result_stops_the_batch_before_the_status_changes() {
        for result in [PublishResult::TimedOut, PublishResult::LostOnDisconnect] {
            let (mut b, mut op) = (batch(5), 0);
            assert_eq!(refill(&mut b, &mut op, None), None);
            b.on_result(1, &PublishResult::Acknowledged);
            b.on_result(2, &result);
            // The same live connection: nothing more goes out.
            assert_eq!(refill(&mut b, &mut op, None), Some(End::ConnectionEnded));
            assert_eq!((op, b.failed), (3, 0));
            let (kind, text) = b.report(&End::ConnectionEnded);
            assert!(matches!(kind, NotificationType::Error));
            assert_eq!(
                text,
                "The broker acknowledged 1 of 5 delete requests. The connection ended. Other \
                 requests may have succeeded."
            );
        }
    }

    #[test]
    fn an_mqtt_3_1_1_report_says_acknowledged_and_not_deleted() {
        let report = |ack_only, ok: u64| {
            let mut b = ClearBatch::new(vec!["a".into(), "b".into()], (1, 0), ack_only);
            let mut op = 0;
            assert_eq!(refill(&mut b, &mut op, None), None);
            for id in 1..=ok {
                b.on_result(id, &PublishResult::Acknowledged);
            }
            for id in ok + 1..=2 {
                b.on_result(id, &PublishResult::Rejected("no".into()));
            }
            b.report(&End::Done).1
        };
        assert_eq!(report(false, 2), "Deleted 2 retained messages.");
        assert_eq!(
            report(true, 2),
            "The broker acknowledged 2 delete requests."
        );
        assert_eq!(
            report(true, 1),
            "The broker acknowledged 1 of 2 delete requests. 1 failed: Rejected: no."
        );
    }

    #[test]
    fn a_batch_ends_when_it_cannot_send() {
        for fail in [|| SendFail::Full, || SendFail::Closed] {
            let end = refill(&mut batch(2), &mut 0, Some(fail));
            assert!(matches!(end, Some(End::Stopped(_))), "{end:?}");
        }
        // Topics that cannot be sent count as failed, and the batch still ends.
        let mut b = batch(2);
        let end = refill(&mut b, &mut 0, Some(|| SendFail::Invalid("bad".into())));
        assert_eq!((end, b.failed), (Some(End::Done), 2));
    }
}
