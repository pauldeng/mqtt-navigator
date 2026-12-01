# Plan: Clear messages, repeated publish and cron publish

Status: draft 20 (2026-11-29), not yet approved by the owner. Codex reviewed drafts 9 to 11 (2026-11-29). Draft 12 simplifies the design to remove whole classes of the edge cases it found: admission of scheduled publishes moves to the net thread, Clear has one sequence boundary, and the retained state after Clear is an accepted limitation. Round 5 passed P1 (Clear). After round 7 the owner chose a **simple, best-effort** design for scheduled QoS 1 publishes (draft 16): a tick uses the existing Publish path, with no new network-layer code; the limits are documented. Drafts 17 to 19 apply Codex rounds 8 to 10. Codex passed P1 (Clear) in rounds 5 to 10. For P2 and P3 the last rounds found only narrow points, all applied in draft 19; draft 20 adds the beginner-friendly cron builder (section 4.2, owner request; Codex rounds 1 to 4 applied; remaining croner syntax details go to the P3 Codex loop); the remaining details are checked by the Codex loop of each implementation phase. Next: the owner approves, then P1. Reviewed in four read-only rounds (Gemini 4 Neon high; Codex had no credits), then changed for the owner decisions of 2026-11-27: jobs for the session only; the fastest job is set by the worst timer of the three OSes (section 4.7: 100 ms, 10 messages a second); cron has a seconds field. Owner request: "add button to clear all received messages / learn from mqttx desktop, in message publish window, you can select timed message to set message frequencies. I like to add this feature to this app and also a cron based schedule to publish message".

Writing rule: ASD-STE100. Clean-room rule: MQTTX is a reference for behaviour only.

## 1. Research

### 1.1 MQTTX Desktop (source read 2026-11-27, behaviour only)

- **Timed message:** an item in the "more" menu of the publish area. A dialog has one field: the frequency in whole seconds (minimum 1, no maximum, no unit choice, no count limit, no end time).
- The timer starts at the next Send. That Send publishes at once, then the same message repeats. The message is a copy taken at Send. Edits in the editor do not change it.
- One timer for each connection. A running timer shows only as a "stop" icon in the connection header. There is no countdown, no count of sends and no list.
- The timer stops on: the stop icon, a disconnect, leaving the connection page, any publish error, and a new start. Nothing is saved. A reconnect does not start it again.
- Known complaints: users could not find the menu item after it moved (#1725, #1086). Long-running publishing on the desktop is fragile; the maintainers point to the CLI (#1184).
- **No cron or schedule** in MQTTX Desktop.
- **Clear history:** an icon button in the connection header. It always asks first. It removes the messages and the topic tree of that connection.

What we do better: several jobs, each always visible with its state, count and next time; a job waits through a reconnect instead of dying; cron schedules.

### 1.2 Cron crates (checked 2026-11-27)

| Crate | Version | License | Time library | Notes |
|---|---|---|---|---|
| **croner** | 5.0.1 (2026-11-25) | MIT | `jiff` 1 (feature), chrono optional | 5 or 6 fields, `L`, `W`, `#`, `@hourly` and other aliases, names, `describe()`. Documented DST rules (Vixie/OCPS). Active. |
| cron | 0.17.0 | MIT OR Apache-2.0 | chrono (required) | No `L`/`W`/`#`, seconds field required, no describe. |
| jiff-cron | 0.3.0 | MIT OR Apache-2.0 | jiff 0.2 | Small fork of `cron`. Repeated DST hour fires twice. |
| cron-parser | 0.13.0 | BSD-3-Clause | jiff 1 | 5 fields only, no describe. |

**Choice: `croner` with `default-features = false, features = ["std", "jiff"]`,** in `navigator-app` (where `jiff` 1 already is). Check at implementation that it uses `jiff` 1.x (no second `jiff` in Cargo.lock) and no chrono. Configure the parser explicitly: an optional seconds field (5 or 6 fields; croner `Seconds::Optional`), aliases on, the classic OR rule for day-of-month and day-of-week. A scheduler crate is not necessary (section 4.4).

## 2. Goals and non-goals

Goals:
1. One action clears all received and sent rows of the current connection.
2. Publish a message again and again at a fixed interval ("Every").
3. Publish it on a cron schedule in local time ("Cron").
4. The user always sees which jobs run, what they send and when they send next. The user can pause, change and remove each job.
5. The app stays event-driven: no timer runs when no job runs. Jobs do not block input or the merge budget.

Non-goals (first release):
- Payload templates (a counter or a time stamp in the payload).
- More than 10 messages a second for one job (the minimum interval is 100 ms, section 4.7). Load generation is the job of `examples/flood.rs` and broker tools.
- Jobs that run while the app is closed, and saved jobs. Owner decision: jobs live for the session only (section 4.8).
- A marker on the sent rows of a job.

## 3. Clear all messages (phase P1)

### 3.1 Behaviour

- A ghost icon `Button` with a trash icon in the centre header, after **Pause**. Tooltip: "Clear messages". Command palette: "Messages: Clear…".
- It asks first (`open_alert_dialog`, danger button): "Clear all messages of this connection? This removes the message list, the topic tree and the topic History. Subscriptions and the composer stay." Buttons: **Clear** and **Cancel**. Enter selects Clear. (An Undo toast was rejected: it would keep up to the full memory budget a second time.)
- It removes: every list row (received and sent), the topic tree, the latest values, History, the selection and the details content, the "Reconnected" markers, the "rows removed (memory limit)" count and the dropped-message count on screen.
- It keeps: the connection and its status, the subscriptions and their state and errors, the filters (text, Show only, direction), Pause, the composer with its last publish result, Drafts and Sent, the msg/s rate, and the scheduled jobs.
- Pause: if the view is paused, it stays paused, and the paused view is empty at once. `take()` resets `paused`, and `set_paused(true)` starts a snapshot that is not finished; while it is not finished, `rows()` shows live rows, so new topics could show for a moment. P1 adds a store call that makes the new store paused with a finished empty snapshot.
- The button and the palette entry are enabled when there is something to clear: a list row, a topic, or a dropped count above 0 on screen (`stats().list_rows > 0 || stats().topics > 0 || shown drops > 0`; not `list_len()`, which a filter or Pause can make 0). A too-deep topic can count a drop with no row and no topic.
- **The boundary.** Clear removes every message that the app received before the user confirmed. That includes messages that wait in the receive queue and the one held message of the merge loop. The boundary is monotonic, not the wall clock (a clock set back must not drop new messages): the net thread gives each `Incoming` a sequence number and keeps the last number in an atomic counter on `Net`. Clear reads the counter; the merge loop drops a message with a number at or below it without storing it, and releases its queue credit (count and bytes) the same way as a stored message. The merge loop does this inside its normal time slice, so a deep queue cannot block a frame.
- The net thread also takes a new number from the same counter at each Connected transition and puts it in the `Reconnected` event (so a reconnect after Clear always has a number above the boundary, also when no message came in between). A `Reconnected` event at or below the Clear boundary adds no marker. One boundary covers messages and markers, also when the connection drops before Clear.
- The broker sends retained messages again only at the next SUBSCRIBE.

### 3.2 Implementation

- Reuse `TopicStore::take()` and drop the old store on a background thread, as `clear_data` does. For Clear on the same connection, the new store also keeps the broker-state records: `pending_retained` (our retained publishes that wait for their PUBACK) and `sent_retained`. Without them, a PUBACK for our own retained publish after Clear cannot update the retained state. (A profile switch still drops them.)
- **Accepted limitation:** the retained state that the broker told us lives on the topic nodes, and Clear removes the nodes. After Clear, **Clear retained…** shows for a topic again when the broker sends its retained message again (at the next subscribe or resubscribe). The confirmation dialog does not mention it; the user guide does. (Carrying the retained state across Clear needs ordering rules with queued retained deletes and expiry; it is not worth it for a first release.)
- `NodeId`s start again in a new store. Tree row callbacks today check only the connection generation, so a callback from before Clear could select a new topic with the same id. Each store gets an epoch number that `take()` increases; callbacks carry it and do nothing when it differs.
- Split `clear_data` (ui/profiles.rs) into `clear_messages` (store, selection, details, follow, markers, scroll) and the profile part (connection, composer, status, rate, subscription errors, input). The profile switch calls both. `clear_messages` does not touch `last_result`, `status`, `rate` or `sub_error`.
- The dropped count on screen is `store drops + net.stats.drops`. The net counter is not reset by `take()`. Keep a baseline of the net counter at Clear and show the difference.
- A sent QoS 1 row that is cleared: its later `Published` event finds no row; `set_send_status` ignores an unknown `op_id` (checked). The composer result line still shows the result.
- Icons: the registered `Assets` set has no trash or timer icon. Add the Lucide icons the gpui-kit way (`icon_assets!` or the full asset set; choose the smaller). If two asset sources are combined, look up the extra icons first, because `Assets::load` returns an error for an unknown path.
- Tests: a store or net test that the sequence boundary drops older queued messages and releases their queue credit; a test that a reconnect after Clear (with no message in between) adds its marker; a GUI test (clear while connected and receiving; only messages received after Clear show; subscriptions, Pause and filters stay; a paused view stays empty); a store test that queued messages from before the Clear time are dropped; a test that a late `Published` for a cleared row is ignored and that a retained PUBACK after Clear still updates the retained state; a test that an old tree callback does nothing after Clear; a test that the drop count on screen is 0 after Clear and that Clear is enabled when only drops show.

## 4. Scheduled publish (phases P2 and P3)

### 4.1 Concepts

- A **job** is a copy of the composer message, taken at Start: the composer `Draft` (it keeps the payload mode, for **Open in composer**) and the validated `Outgoing` made from it (topic, payload bytes, QoS, retain, MQTT 5 properties). Plus a **schedule**:
  - **Every:** an interval from 100 ms (10 messages a second) to 24 h, in ms, s, min or h. Default 5 s. An interval under 1 s shows the note "Fast schedule: the message list fills quickly.".
  - **Cron:** a 6-field expression with seconds first (second minute hour day month weekday), or a 5-field expression without seconds (it fires at second 0), or an alias (`@hourly`, `@daily`, `@weekly`, `@monthly`, `@yearly`). Local time zone. The fastest cron pattern is once a second (`* * * * * *`).
- Optional **stop condition:** after N messages (1 to 1 000 000), or never. **Run now** counts toward N.
- **Counts come from results** (rules in section 4.4).
- Edits in the composer do not change a running job (as in MQTTX).
- At most 16 jobs for each connection profile.
- **States:** Running, Paused (only by the user), Waiting (not connected), Stopped (an error, with the reason), Finished (the stop condition). A reconnect never resumes a job that the user paused.

### 4.2 Start and change

- Composer `⋯` menu: **Schedule…** (after Convert to Base64URL, before History…). Command palette: "Publish: Schedule…", only while the composer is open. The item is always enabled. There is no check before the dialog opens, because a check copies and parses the payload on the UI thread; Start does the check and shows the error in the dialog.
- The **Schedule** dialog (gpui-kit `Dialog`):
  - A segmented `TabBar`: **Every** | **Cron** (P2 has Every only).
  - Every: a number `Input` and a unit `Select` (ms, s, min, h). Values under 100 ms show the error "The minimum is 100 ms (10 messages a second).".
  - Cron (owner, 2026-11-29: "beginner friendly … explain each field and options and show next few time schedules"). From top to bottom:
    - Dialog width 640 px with a scrolling body and a fixed footer (gpui-kit `Dialog`); the field row wraps at a narrow width or a high zoom.
    - **Start from** `Select` with common patterns. A choice fills the six fields; it never starts a job. Items: Every 10 seconds (`*/10 * * * * *`), Every minute (`0 * * * * *`), Every 15 minutes (`0 */15 * * * *`), Every hour (`0 0 * * * *`), Every day at 09:00 (`0 0 9 * * *`), Weekdays at 09:00 (`0 0 9 * * MON-FRI`), First day of the month at 00:00 (`0 0 0 1 * *`). After a manual change, the `Select` shows "Custom".
    - **Six labelled field inputs** in one row: Second, Minute, Hour, Day of month, Month, Day of week. They are the only editor; one draft state holds them. Each has its allowed range under the label (0–59, 0–59, 0–23, 1–31, 1–12 or JAN–DEC, 0–7 or SUN–SAT where 0 and 7 are Sunday). A new job starts with `0 * * * * *` (every minute).
    - **Help for the focused field**, one block under the row: `*` any value, one value, a range, a list, a step, each with an example that is valid in that field (Minute: `5`, `0-29`, `0,15,30,45`, `*/15`, `0-30/10`; Hour: `9`, `9-17`, `8,12,18`, `*/2`; Month: `JAN`, `6-8`, `1,4,7,10`, `*/3`). Special values only for their field: Day of month: `L` last day, `15W` the weekday nearest the 15th; Day of week: `MON-FRI`, `5L` the last Friday, `1#2` the second Monday. When both day fields are restricted (by croner's rules: not `*` or `?`), a note says "The job runs when the day of month OR the day of week matches.".
    - **Expression** line, read-only, with the six fields joined by spaces, and two buttons: **Copy** (on only while all six fields pass the checks), and **Paste** (reads the clipboard text directly, not through an `Input`, so tabs and line breaks still separate fields; split with `split_whitespace`). A 5-field paste sets Second to `0`; an alias (case-insensitive: `@hourly`, `@daily`, `@weekly`, `@monthly`, `@yearly`, `@annually`) fills its six fields; any other count shows "Use 6 fields (or 5 without seconds)." and changes nothing.
    - **Checks.** The parser is set with `Year::Disallowed`. Before croner, a strict allow-list check per field (case-insensitive), because croner 5.0.1 silently reads some odd tokens (`JANFEB` as December, `L,LW`): the field is one non-empty token without spaces; it is a comma list with no empty item; each item is `*`, `?`, `V`, `V-V`, or a step `*/N` or `V-V/N`, where `V` is a number or, in Month and Day of week only, one exact 3-letter name (`JAN`, `MON`). A range needs start ≤ end. We convert names to numbers ourselves and give croner numbers only (`SUN` is 0, or 7 as the end of a range that starts after Sunday, so `MON-SUN` is `1-7` and `SUN-SUN` is `0-0`), so croner's own name rules never apply. Extra items are allowed only in their field and only alone in the field (no list): Day of month `L`, `LW`, `<day>W`; Day of week `<weekday>L`, `<weekday>#<1-5>`. Rarer croner forms (`5#L`, `MON-FRI#2`, `5/15`) are refused on purpose; the field says so, so nothing is misread without notice. Anything else (the weekday `+` prefix, `15W20`, `JANFEB`, `L,LW`) shows "Not supported here" under the field. Then each field is checked alone (a probe pattern with `*` in the other fields), so the croner error shows under that field in the error colour with a red border. Then the full pattern is parsed. Each pure step takes under 1 ms.
    - **Next 5 times** in local time with weekday, date, time with seconds and a relative time: "Mon 30 Nov 2026 09:00:00 · in 14 h 2 min", with the time zone name once above the list. This list is the explanation of what the pattern means; there is no generated sentence (croner `describe()` can overstate a pattern, for example it calls minutes `0-10/5` "every 5 minutes"). The times come from the background calculation of section 4.4, from now with lookback 0. Each edit raises the draft revision at once; the list dims, and **Start** and Enter are off until the result for the current revision and dialog arrives (300 ms after the last edit). Older results are dropped. When a result is applied, times already past are removed; if fewer than 5 remain, it is computed again. The list is only a preview: the job computes its own times at Start (section 4.4). A pattern with no next time, or a croner search limit (croner reports an impossible date such as 30 February this way), shows "This pattern never runs (no time found in the next years)."; Start stays off. While the dialog is open, the list is computed again when its first time passes (same revision rule), so a fast pattern never shows old times.
  - **Stop after** `[   ] messages` (empty means never).
  - **Publish once now** switch: on by default for Every, off for Cron. It is off and disabled while not connected (a job never queues).
  - A summary of the message: "flood/t0 · QoS 1 · retained · 24 B · 3 properties".
  - **Start** (primary; Enter) and **Cancel** (Esc). Start is off while an input is invalid. Start works while disconnected (the job is Waiting).
- Start converts the draft to `Outgoing` and validates it once (`to_outgoing`, `validate_outgoing` with the broker limit, the MQTT 3.1.1 size rule). An error shows in the dialog.
- **Change schedule…** on a job opens the same dialog with the job values. The message of the job does not change. To change the message, use **Open in composer**, edit, and start a new job.

### 4.3 Where jobs show

- **Left pane, under the subscriptions:** a section **Scheduled (N)** that shows only when N ≥ 1. Its height is the row count times the fixed row height, capped at 40% of the pane; it scrolls above the cap. (A cached view cannot take its height from its content, so the parent computes it.) The subscriptions keep their room at 960×600 and at 150% zoom. Its header has a ghost button: **Pause all** when a job is Running or Waiting (it pauses those); else **Resume all** when a job is Paused (it resumes those; Stopped and Finished jobs stay); else no button. The palette entries follow the same rules.
- The section redraws at most once a second for the counts and the next times (fast jobs change them 20 times a second). A state change (pause, stop, finish) redraws at once.
- A row uses the subscription row style (`ListItem`, a status dot, the topic, an always-visible ghost `⋯`).
  - Line 2: the schedule and the state, for example "Every 5 s · 42 sent · next 12:04:35", "Mon–Fri at 09:30:00 · next Mon 09:30:00", "Paused", "Waiting for connection", "Stopped: The broker rejected the message: NotAuthorized", "Finished: 100 sent". Skipped ticks add "· 3 skipped".
  - The row tooltip shows the message: QoS, retain, size and the first 200 characters of the payload (as text, or as hex when it is not UTF-8).
  - Dot: green = Running, grey = Paused or Waiting, red = Stopped, none = Finished.
  - `⋯` menu: **Pause** / **Resume** (for Finished: **Restart**, which sets the count to 0), **Run now** (enabled only while Connected, and not Stopped or Finished), **Open in composer** (fills the composer from the job `Draft`; the old draft goes to Drafts), **Change schedule…**, **Remove**.
- **Status bar:** while a job is Running or Waiting, a ghost `Button` with a timer icon and the text "2 scheduled". A click moves the focus to the Scheduled section. (Not a `Tag`: a `Tag` has no click. Not a text glyph: the design uses Lucide icons.)
- Command palette: "Schedule: Pause all", "Schedule: Resume all", "Schedule: Remove all…" (asks first).
- Each publish of a job is a normal sent row in the message list with its result. Only **Run now** goes to the composer Sent history, through the History record call that does not touch the composer draft (not `ComposerModel::sent`, which would clear an unsent draft).

### 4.4 Run rules

- **One scheduler for all jobs.** The jobs live in one `Scheduler` entity. It has one gpui task that sleeps until the earliest due time of all Running jobs, publishes every job that is due (due time ≤ now), then sleeps again. A job never fires before its due time. The task wakes at most once in 50 ms: the next sleep ends at `max(earliest due time, last wake-up + 50 ms)`. So many jobs give at most 20 wake-ups a second (jobs with different start times share wake-ups), and a job that waited for the cap fires late by less than 50 ms, never twice. With no Running job, the task ends. A change (start, pause, remove, connection state) restarts the task with the new earliest time: the scheduler drops the old gpui `Task` (this cancels its future, so it does no app work) and spawns a new one. The platform timer under a dropped task can still fire, but it runs nothing of ours. Every wait is at most 60 s long (a longer due time takes several waits), so all such timers end within 60 s of the last change. **Accepted:** several quick edits can leave several of these platform timers for up to 60 s; they run no app code. The idle check (section 7) counts app wake-ups (scheduler code that runs), not platform timer callbacks.
- **Publish path.** A new helper `publish_outgoing(&Outgoing) -> Result<u64, SendError>` takes a validated copy, sets a new `op_id`, sends the command, records the Sent row and returns the `op_id`. It keeps the `SendError` type, does not change the composer result line, and does no anchor capture or `notify` of its own. The caller does those once: the composer `publish_draft` for one publish, the scheduler once for each wake-up batch. The scheduler keeps the `op_id` of each job tick, so a `Published` result goes to its job.
- **Results in batches.** Today `spawn_events` handles one net event, then calls `notify`. At 320 results a second that is 320 redraws a second, and the 0.2.7 flood throttle covers only received messages. P2 changes the event task to pace itself like the merge loop: the first event after a quiet time is handled at once; during a burst the task waits with `coalesce_wait` (up to `COALESCE`), then handles waiting events in one update, for at most its time slice (below), with one `sync_details`, one `notify` and one `drained` signal.
- **Memory.** `record_sent` adds rows without memory eviction, and it does not clear the store flag `stuck_mem` (only `insert` does), so `has_work()` can stay false. P2 makes `record_sent` and `set_paused(false)` clear `stuck_mem` too. After each wake-up batch, the scheduler calls `kick_work()` when the store has work, so the batch eviction of the store runs also when no message comes in.
- **Best effort (owner decision, 2026-11-29).** A tick is a normal publish through `publish_outgoing` and the existing `Command::Publish` path, exactly as if the user pressed Publish. There is no new command and no new network-layer code. A slow broker behaves as it does for manual publishing today: a QoS 1 publish waits for a slot, and after the operation timeout (10 s) the session ends.
- **In flight.** Every job has at most one publish in flight: a tick that comes while the last one has no result is skipped. All scheduled publishes in flight (QoS 0 and QoS 1) are a set of `op_id`s that belongs to the scheduler, not to the jobs: removing a job does not free its entries; only a result or a connection change does. The set has at most 16 entries in total, so the net command queue (64) keeps room for the user also after jobs were removed and replaced. Inside it, QoS 1 entries are at most `min(4, max(1, receive_max / 2))`, where `receive_max` is the broker value from `ConnectionDetails` (1 until it arrives; 16 for MQTT 3.1.1). This keeps at least half of the broker window for user publishes and subscriptions; with Receive Maximum 2 the cap is 1. A QoS 1 tick over the cap is skipped. **Run now** and **Publish once now** go through the same checks (connection, counts, cap).
- **Fair order.** Due jobs dispatch in round-robin order: each wake-up starts with the job after the one that started the last wake-up. This is best effort; with a full QoS 1 cap a job can lose ticks, and the row shows them as skipped.
- **Connection check at dispatch.** Right before each publish, the scheduler reads the live status of `Net` (not a cached copy) and dispatches only when it is Connected with the same `(generation, attempt)` that the job wave started with. This keeps most ticks out of a new handshake. **Accepted race (best effort):** the net thread can start a new attempt between that read and the routing of the command; the tick then goes out on the new attempt, as a manual Publish pressed at that moment would. Every user Disconnect path (`toggle_connection` and the others that call `net.disconnect()` or `cancel_connection()`) blocks dispatch at once, before any status arrives.
- **Counts and Stop after N.** "Sent" counts Sent results (QoS 0) and Acknowledged results (QoS 1); a broker rejection counts as rejected; Timed out and Lost on disconnect count as unknown (the broker may have the message); a local refusal counts as skipped. N counts sent + rejected + unknown. Dispatch stops when that count plus the publishes in flight reaches N. When the connection changes (the state leaves Connected, the `(generation, attempt)` pair changes, or `cancel_connection()` runs), every publish still in flight becomes unknown at once: it counts toward N and frees its in-flight place, so no job waits for a result that an aborted session never sends, and a job never sends more than N. A later result for that `op_id` moves it from unknown to sent, rejected or skipped, exactly once. Each entry also records the job **run** (a number that Start, Resume after Finished and Restart increase), and a result changes only the counts of its own run; so an old PUBACK never counts toward a restarted run. The job is Finished when the count reaches N with nothing in flight. Finished is final, also when a late result later moves an unknown to skipped (for example a publish that was still in the command queue at a disconnect, and that the supervisor then refuses as not connected); the row then shows fewer than N sent. **Accepted (best effort).** Finished also wins over Stopped: if the Nth result is also the third rejection of the streak, the job is Finished (the row shows the rejections). A later result only changes the counts that the row shows.
- **Delivered rate.** Due times are fixed to the start, so the schedule does not drift. Skipped ticks (cap, one in flight, a frame budget miss, waiting) are not sent later, so the delivered rate can be lower than the schedule; the row shows the skipped count.
- **Every:** due times are fixed to the start: `start + k × interval`, on the monotonic clock. After a late wake-up, the job sends once if `now − its next due time ≤ 2 s`, else it sends nothing; then it moves to the next due time after now. It never sends a burst. On Linux and macOS the monotonic clock stops during sleep; on Windows it runs. The rule above gives the same result on all three: at most one send after a wake-up.
- **Cron:** the times come from `croner` with `jiff::ZonedDateTime::now()`. This reads the system time zone, which `jiff` caches for 5 minutes and reads from disk when the cache expires. So cron times are computed on the background executor, never on the UI thread, and never awaited by the scheduler task: each Cron job keeps one next time. A background job computes it after each fire (and at start); the scheduler does not wait for it. Each calculation carries the job generation and a revision number. A new request (after a fire, a refresh or a clock jump) clears the current next time at once, and only the result with the newest requested revision is applied; older results are dropped. The calculation returns up to 8 occurrences after `max(last handled due time, request time − lookback)`, not after the time the worker starts. The lookback is 0 for the first request after Start, Resume or Restart (so `@hourly` started at 12:00:01 does not fire 12:00:00 at once; **Publish once now** does that if wanted), and 2 s for a refresh. "Handled" means fired or skipped: a due time that was skipped (cap, one in flight, budget) is never returned again. When the result is applied, the job takes the first one that is not older than `now − 2 s`; if all 8 are older (the worker was very slow), it asks again from now. So a refresh just before a due time cannot skip it, an occurrence that was already fired is never returned, and a slow worker for a once-a-second pattern still leaves the job with a next time. A job with no next time does not fire. A pattern with no next time (for example `0 0 30 2 *`) makes the job Finished with "No more times". For a once-a-second pattern, the next time is computed one fire ahead, so it is ready in time. The next time after a fire is computed from `max(now, due time)`, so a time never fires twice. Each job keeps its last handled due time; when a background result arrives, times at or before it are dropped, so a refill that started before a fire cannot fire the same time again. When the wall clock steps back (the 2 s check), the job keeps its last handled due time and computes the next time after `max(now, last handled due time)`. So a clock that goes back never sends an occurrence again; the job is silent until the clock passes the last fired time. (Safe for publishing; the row shows "Waiting: the clock went back".) A job sends only if `now − due time ≤ 2 s`; after a longer delay (a sleeping laptop) it skips to the next time after now (the list is computed again). While a Cron job runs, the scheduler wakes at least every 60 s. At each wake-up it compares the wall clock change with the monotonic clock change; a difference of more than 2 s (the clock was set, or the laptop slept) makes it compute the next times again. The next times are also computed again every 5 minutes. With the 5-minute cache of `jiff`, a time zone change shows within about 10 minutes (accepted; a time zone change is rare and the row shows the next time).
- **DST** (croner rules): a time in a skipped hour fires once after the gap; a fixed time in a repeated hour fires once; an interval pattern (`*/30`) fires on real instants.
- **Frame budget.** All due jobs of one wake-up publish in one update and one `notify`. A wake-up has a time budget of 1 ms; due jobs that do not fit are skipped for this time and counted. Each job copy of the message is limited to 256 KiB (the encoded size of payload and properties) and its `Draft` text to 512 KiB (so a Hex draft with much white space cannot hold a large buffer); all jobs together are limited to 4 MiB, because each tick copies the message through `Net::send` (UTF-8 check) and `record_sent`. The event task handles events for at most 1 ms in one update. If events remain, it waits with the coalescing timer (`COALESCE`) and continues, the same fallback as the receive loop, so results keep coming in when the window is minimized and no frame comes. The merge loop keeps its 4 ms. The worst case is 16 jobs at 100 ms: up to 20 wake-ups a second and 160 messages a second. The flood redraw throttle of 0.2.7 does not apply to sent rows, so P2 measures this case (section 7) and keeps the publish work of one wake-up under the 4 ms budget. P2 limits each batch (the scheduler batch and the event batch) to 1 ms instead of one batch per display frame. After 1 ms, a batch starts no new publish and handles no new event; the work that follows (counting skipped ticks, the pane sync and the next timer) still runs. The worst wake-up that was measured was 0.34 ms with 16 jobs.
- **Not connected** (Disconnected, Connecting, Reconnecting, Disconnecting, Failed): a due job does not publish and does not queue. It is Waiting. At Connected it continues with the next due time after now.
- **At every Connected,** each job validates its `Outgoing` again against the protocol and the broker limit of that connection (a job started offline had no broker limit). A job that fails is Stopped with the reason. On MQTT 3.1.1 a job drops its properties, the same rule as the composer, and its row says "MQTT 3.1.1: properties are not sent".
- **Results must be typed.** Today `PublishResult::Rejected(String)` carries both a broker PUBACK reason code and local refusals ("Too many messages…", "Too many pending requests.", "Not connected."). P2 splits it in `navigator-core` into three kinds: a **broker rejection** (with the reason code); a **local refusal** that can pass (too many pending operations, session queue full, not connected); and an **invalid message** that cannot pass (the `validate_outgoing` check in `Net::send`, and the checks in `Wire::publish`: topic and response topic rules, the packet limit, the MQTT 3.1.1 size, and an encode error). The text for the user stays the same. No string matching. This is the only network-layer change: a small enum split. An invalid message stops a job at once, also for QoS 0. A local refusal is skipped and never stops a job, also a "not connected" refusal for a tick that a stale Connected status let through.
- **Back-pressure** (a tick that is refused locally is counted as skipped, not sent; it never stops a job):
  - the command queue is full (`SendError::Full`);
  - a local refusal from the net thread (the kinds above).
- **QoS 1 timeout:** the net thread ends the session after the operation timeout (10 s), as today for manual publishes; the state is Failed and the app does not retry by itself. Jobs become Waiting until the user connects. The cap on scheduled QoS 1 publishes in flight makes this unlikely, but it is not a guarantee (documented).
- **Errors that stop a job:** the message fails validation (at Start or at Connected), an invalid-message result, or the broker rejects 3 publishes with a reason code and no accepted publish between them (QoS 1 only; a QoS 0 publish has a Sent result but no broker rejection). The count follows broker results in the order they arrive. An Acknowledged result of the current run resets it. A late result never changes it. A connection change, Start, Resume and Restart reset it. Skipped ticks, local refusals and unknown results do not change it. The row shows the reason.
- **Resume and Restart** validate the message again against the live connection (or wait as Waiting when not connected). A job that still fails stays Stopped with the reason. **Run now** is disabled for a Stopped or Finished job. The check at Connected skips Finished jobs.
- **Start** needs an active profile. Without one, the dialog says "Choose a connection first." and Start is off.
- **Profile switch, or deletion of the active profile:** jobs belong to the profile. They stop and are removed.
  - A switch to another profile asks first when jobs exist, also while disconnected (today it asks only while a connection is live). While not live, the dialog title is "Switch to test?" (not "Disconnect from … and connect to …"), and the switch keeps its own connect choice: it does not connect when the user only selected the profile. The dialog adds "2 scheduled jobs stop.".
  - Saving a new connection makes it active only when no job exists (`save_selects` returns false while jobs exist), so a save never drops jobs without a question.
  - A reconnect to the **same** profile keeps the jobs and needs no new text.
  - The delete confirmation adds the same line when the profile is the active one and jobs exist. The connection sheet gets the active profile id and the job count from the navigator.
- **App quit:** jobs end.

### 4.5 Code layout

- `navigator-app/src/schedule.rs` (pure, no gpui; like `inspector.rs`): `Schedule` (`Every(Duration)` | `Cron(croner::Cron)`), parse and validate, due-time math (`next_every`, `next_cron(zoned)`), the 2 s grace rule, the description, the stop condition, and the job state machine with its counts. Unit tests: intervals, no burst after a long delay, cron parsing, the next 3 times, DST gap and repeat with fixed `jiff` time zones (`Europe/Berlin`, `Australia/Sydney`), the stop condition, and the state rules (a reconnect does not resume a paused job).
- `navigator-app/src/ui/schedule.rs`: the `Scheduler` entity (jobs and the one task), the Scheduled section (a cached view, the same pattern as `DetailsPane`), the dialog, the status bar button.
- `ui/compose.rs`: `publish_outgoing` (section 4.4), the Schedule… item.
- Dependency: `croner` in `navigator-app`. ADR 0008 records the choice and the alternatives of section 1.2.

### 4.6 Phases inside this feature

- **P2 Every:** sections 4.1 to 4.5 without Cron. No new dependency.
- **P3 Cron:** croner, the Cron tab, background next-time computation, the 60 s wall clock wake-up, DST tests, ADR 0008.

### 4.7 Timer accuracy (the worst OS sets the limit)

The app is not a real-time system. A job fires from a gpui timer, then publishes on the UI thread.

| OS | gpui timer | Resolution | Other delays |
|---|---|---|---|
| Windows | thread pool timer (`SetThreadpoolTimer`) | 15.6 ms by default (64 Hz tick). `timeBeginPeriod(1)` gives about 1 ms, but Windows 11 ignores it while the window is minimized or hidden. | — |
| macOS | `dispatch_after` on a high-priority global queue | under 1 ms | App Nap: a hidden app gets coalesced timers, late by up to seconds. gpui has `prevent_app_nap`. |
| Linux | calloop timer | under 1 ms | — |

All three also wait for the UI thread: up to one frame (about 16 ms at 60 Hz on a GPU; 48 ms frame p95 measured under Xvfb at 10k messages a second).

- **Worst case: Windows,** about 16 ms timer error plus up to one frame. At 50 ms that error can reach the whole interval under load; at 100 ms it is at most about half. So the minimum interval is **100 ms** (owner: "select the worst").
- The average rate stays exact: due times are fixed to the start, and a late tick does not move the later ones. One message can be late by the error above. The jitter is not a bug, and the user guide says so.
- macOS: while at least one job is Running, the scheduler holds `prevent_app_nap` ("Scheduled publish"; `cx.background_executor().prevent_app_nap`). It lets the guard go when no job is Running (Waiting jobs have no timer and do not keep the guard).
- Windows: the app does not call `timeBeginPeriod(1)` (it costs power, and Windows 11 ignores it for a hidden window).
- P2 measures the real jitter on Linux, and the owner measures it on Windows (a 100 ms job for 60 s: count, mean and p95 of the gap between sent rows).

### 4.8 Saving jobs: not done (owner decision)

Jobs live for the session only, as in MQTTX. No message is sent at start-up by surprise. A later step could save them with the profile and load them Paused after a restart. Payloads can hold sensitive data, so that step needs its own design.

## 5. Documentation

- `docs/ui-design.md`: the centre header (Clear button), the left pane (Scheduled section), the composer `⋯` menu (Schedule…), the status bar button, the dialogs.
- `docs/user-guide.md`: "Clear messages" and "Publish on a schedule", with the documented limits: timer jitter (section 4.7), best-effort QoS 1 (a slow broker can end the session as for manual publishing; skipped ticks are not sent later), and the retained state after Clear.
- `ARCHITECTURE.md`, "Event-driven design": one scheduler task only while a job runs; it wakes at most 20 times a second; while a Cron job runs it wakes at least every 60 s; net events are handled in batches.
- `CHANGELOG.md`, and ADR 0008 (croner) in P3.

## 6. Phases and process

Each phase: a Sonnet agent on its own branch, gates, before and after screenshots (dark and light), a Codex review loop until NO ISSUES (Gemini fallback when Codex has no credits). One PR for each phase.

1. **P1 Clear messages** (section 3).
2. **P2 Every** (section 4, without Cron).
3. **P3 Cron.**

## 7. Checks

- Idle: with no job, no scheduler task exists (the same idle numbers as before the change).
- A unit test of the tick rule: jobs never fire before their due time and never twice for one due time, with the 50 ms cap.
- One Every job at 100 ms for 60 s against Mosquitto: about 600 sent rows with results; the gap between rows: mean 100 ms, p95 reported (Linux here, Windows by the owner); UI CPU within noise of the 0.2.8 base plus the sent rows.
- 16 Every jobs at 100 ms for 60 s (QoS 0 and QoS 1): the input-to-frame latency target (p95 < 50 ms) holds; the publish work of one wake-up stays under 4 ms; no drops on the receive side.
- Idle after all jobs are removed: no scheduler wake-ups.
- 16 QoS 1 jobs at 100 ms against a broker with a slow PUBACK (fake broker, 200 ms): the scheduled QoS 1 cap holds (also against Mosquitto with Receive Maximum 2: cap 1), removing jobs with held PUBACKs and starting new ones does not raise it, extra ticks are skipped and counted, a user Publish still gets its result, no session timeout. With a PUBACK held for more than 10 s, the session ends (documented, as for manual publishing) and the jobs wait.
- Sent rows only (no subscription), large payloads, 60 s: memory stays under the budget (eviction runs).
- QoS 1 jobs against a broker that holds PUBACKs (the fake broker): no job stops; after the 10 s operation timeout the session ends (state Failed, no automatic retry) and the jobs are Waiting; they continue after a manual Connect.
- A local refusal (fill the pending limit in a unit test of the typed result): the tick is skipped, the job does not stop.
- A broker that rejects (Mosquitto ACL): the job stops after 3 rejections with no accepted publish between them, with the reason.
- Cron `*/5 * * * * *` for 60 s: 12 publishes. Cron `0 * * * * *` and the 5-field `* * * * *` for 3 minutes: one publish each minute, at second 0.
- DST unit tests with fixed time zones.
- Cron builder: each preset fills the fields; Paste of 6 fields, 5 fields, tab-separated fields and each alias (`@weekly` gives Sunday) fills six fields; a wrong count changes nothing; blank, `1,,2`, `15w20`, `JANFEB`, `L,LW`, `+MON`, `5/15`, `FRI-MON` and `5#L` show an error under the right field, and `WED`, `mon-fri`, `MON-SUN`, `L`, `15W`, `5L` and `1#2` are accepted; a table test compares the converted numeric pattern with the next times expected by hand (`SUN-SUN` and `0` give Sunday only, `MON-SUN` every day); a preview result delayed past its first time for `* * * * * *` drops the past times and is computed again; a 7-field paste (year) shows the paste error and leaves the six fields unchanged; Copy is off while a field is blank or wrong; a bad value in one field shows its error under that field only; a slow preview result that arrives after a newer edit is dropped; Start and Enter stay off while the preview is pending; the next 5 times match `croner` for fixed time zones; a never-matching pattern (`0 0 0 30 2 *`) turns Start off; with `* * * * * *` the list keeps moving while the dialog is open. Keyboard use at 960×600 and 150% zoom. Screenshots of the dialog in dark and light.
- Disconnect and reconnect: jobs wait and continue; nothing is queued while disconnected; a paused job stays paused.
- Profile switch (also while disconnected) and deletion of the active profile: jobs stop; the dialog says so. A reconnect to the same profile keeps them.
- Clear: Pause, filters and subscriptions stay; the drop count on screen is 0.

## 8. Review answers (decided)

1. Clear asks first (no Undo toast: memory budget).
2. Minimum interval 100 ms, set by the worst OS timer (owner asked to select the worst; section 4.7). Cron has a seconds field (owner). Jobs are for the session only (owner).
3. The Scheduled section is in the left pane, with a capped height.
4. No marker on the sent rows of a job in the first release.

## 9. Not in this plan

- The list time stamps use a UTC offset read once at start. After a DST change they can differ by one hour from the cron times until the app restarts. This is an existing issue; fix it separately if needed.
