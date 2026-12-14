# Message logging to files: design and plan

Status: draft 11 (only 3 MQTT 5 properties, owner decision 2026-12-15). Before: draft 10, after Codex review rounds 1 to 9 (round 9: no P1; its one P2 is applied). Codex round 10 stopped at its usage limit before a verdict; its one early note (Edit and append consent) is applied. The net thread has only an on/off switch; the writer owns the filters and all log state; every writer command takes effect at an exact queue position. Date: 2026-12-14.

## 1. Goal

The user can write received messages to text files on disk, for later analysis.

Owner requirements:

- Log messages of several topic filters. One file for each filter. A filter can be a leaf topic, a parent topic or a wildcard.
- Add the filters one by one. Each one has its own file. The dialog fills in a recommended folder and file name.
- Use a structured, standard format for data analysis. One record on each line.
- Each record has the receive time in milliseconds, the topic and the payload (minified when it is JSON). The user can turn on more fields and turn off the default fields.
- File writes must not slow the UI.
- At most 5 logs run at the same time.
- The UI is clear, calm and follows gpui-kit practice.

Owner decisions (2026-12-14):

- A valid JSON payload goes into the record as a JSON value, not as a string.
- A running log continues after a reconnect.
- Choose the simpler design for logs that no subscription covers (section 4.3).

Non-goals: rotation, compression, CSV output, a log viewer, replay (section 10).

Prerequisite: the fix "a click on a parent topic opens the details pane" (branch `fix/parent-topic-details`). The Details ⋯ entry point (section 5.1) needs it.

## 2. Research summary

Clean room: these tools are references for ideas only (AGENTS.md). We copy no code or text.

| Tool | How it records | What we learn |
|---|---|---|
| mosquitto_sub | `-F` format with `%j` (a JSON object for each message). `%I` has no fractional seconds. `%J` fails on payloads that are not JSON | One JSON object for each line. Milliseconds. Handle payloads that are not JSON |
| HiveMQ MQTT CLI | `sub -of file` appends. `--base64` for payloads | Append, never overwrite. Base64 for binary |
| MQTTX CLI | `--file-write` appends one message for each line | The same |
| MQTTX desktop, MQTT Explorer, MQTT.fx | No continuous file log, only manual exports. A fork of MQTT Explorer added one | Users ask for this feature |
| mqtt-spy | "Message audit" for each connection: one XML element for each line, epoch ms, Base64 for binary | One record for each line. XML is not an analysis format |
| Node-RED file node | The user builds the format. "Overwrite" keeps only the last message and surprises users | Always append. No overwrite option |
| Telegraf file output | JSON output, rotation by size or time | Rotation is useful later |

The standard line format for analysis is **JSON Lines** (NDJSON): one JSON object on each line, UTF-8, no raw line breaks in a record. `jq`, pandas (`read_json(lines=True)`), DuckDB (`read_json`), Spark and `tail -f` read it. CSV is a poor fit: payloads contain commas, line breaks, nested JSON and binary data.

## 3. Record format

File extension `.jsonl`. UTF-8. One record on each line, ended by `\n`. Keys always come in the order of the table.

Default record:

```json
{"ts":"2026-12-14T21:47:38.123+12:00","topic":"plant/line1/temp","payload":{"t":21.5,"unit":"C"}}
```

| Key | Default | Value |
|---|---|---|
| `ts` | on | Receive time in the **local time of the PC**: RFC 3339 with exactly 3 fraction digits and the UTC offset (`+12:00`). The time part is the same value that the UI shows for this message (owner requirement). The offset makes the value exact for analysis tools: pandas `pd.to_datetime(..., utc=True)` and DuckDB `TIMESTAMPTZ` convert it to one moment. The net thread takes the time when the message arrives (`Incoming.received_at`). MQTT has no send time |
| `topic` | on | The topic of the message (not the filter) |
| `payload` | on | See 3.1. It can be any JSON value: object, array, number, string, `true`, `false`, `null` |
| `payload_encoding` | with `payload`, only on Base64 records | `"base64"` |
| `qos` | off | `0` or `1`, as received |
| `retain` | off | The retain flag of the received PUBLISH. `true` for a retained message that the broker sends on subscribe. With MQTT 5 Retain As Published, a live message can also have it |
| `size` | off | Payload length in bytes |
| `props` | off | The three most used MQTT 5 properties (owner decision, 2026-12-15): `{"content_type": …, "response_topic": …, "user": [["name","value"], …]}`. `user` keeps the order and duplicates. Each key is present, `null` when the message does not have it. `props` is `null` for MQTT 3.1.1. Correlation data and message expiry are not logged (later work) |

### 3.1 Payload

The writer decides in this order:

1. The bytes are not valid UTF-8: Base64 (standard alphabet, padding) and `"payload_encoding":"base64"`.
2. The text is valid JSON (`decode::json_valid`), does not start with a BOM and has no lone surrogate escape: the JSON value, minified (3.2).
3. Else: a JSON string of the text.

Step 1 runs first, so a JSON payload with invalid UTF-8 in a string becomes Base64. The file stays valid UTF-8.

A JSON payload with a lone surrogate escape (for example `"\ud800"`) is written as a JSON string of its text (step 3), not as a JSON value, so strict readers can still read the record. The user guide states this.

A user who must tell a JSON string payload (`"abc"`) from a text payload (`abc`) can turn on `size` or compare with the raw data. A `payload_kind` field is later work (section 10).

### 3.2 Minify

A copy of the JSON text without the four JSON white-space bytes (space, tab, CR, LF) outside strings. The bytes inside strings, the key order and the number text do not change. A parse into `serde_json::Value` and back is not used: it can change large numbers. Unit tests cover escapes (`\"`, `\\` runs), large numbers, deep nesting and white space at both ends.

### 3.3 Rules

- **One record for each received PUBLISH.** Overlapping subscriptions can deliver one publish two times; then the file has two records. The user guide states this.

- The user can turn off `ts`, `topic` or `payload`. At least one field stays on.
- The field set and the filter of a log can change only while the log is off. The dialog says that the next records use the new fields. A file can have records with two field sets; the user guide states this.

## 4. Behaviour

### 4.1 Log rules

A **log** is a rule: a topic filter, a file path, a field set and an on/off state.

- Rules belong to the connection. They are saved in the profile: a new `logs` field, `serde(default)`, omitted when empty. The schema version stays 2.
- A connection has at most **5** logs, and all 5 can be on. One limit is simpler to understand than "5 saved, 5 on". The UI states it.
- One log for each filter. "Log to file…" on a filter that has a log opens that log.
- A log that is on writes while the connection is connected. It continues after a reconnect, and after an app restart when the user connects again. It appends to its file.
- The connection sheet keeps the log rules when it saves. `same_connection` ignores them, so a log change does not reconnect.
- Settings load takes the `logs` value of each profile out as raw JSON text before any other parse step (so a value such as `1e400` cannot fail the whole file), then decodes each rule alone. A rule with a wrong JSON type, a bad filter, a `$share/` filter, a duplicate filter, an empty field set, or a path that is not absolute or not valid UTF-8 becomes an "invalid rule" row with its error, and stays off. At most 5 rule slots load; the app reports once "N more log rules were ignored." A `logs` value that is not a list gives one error for the profile and no rules. Load, Add and Edit use the same checks. The rest of the profile and the settings file load normally. Tests put a bad rule next to good rules and other profiles.
- The dialog refuses a Browse path that cannot be saved (not valid UTF-8).
- Command-line profiles (`--host` and others) keep logs for the session only.
- **Export of connections leaves out the logs.** They hold local paths. Import removes a `logs` field from the raw JSON before it decodes the profile, so a bad one cannot fail the import. A test checks that an export contains no local paths.

### 4.2 Files

- The writer opens a file in append mode. It creates a missing folder. A new file is mode 0600 on Unix (`private_fs`). An existing file keeps its mode; the user guide states this.
- The writer accepts only a regular file. It refuses a folder, a device, a FIFO or a file of the app (settings, diagnostic logs). On Unix it opens with `O_NONBLOCK` (`OpenOptionsExt::custom_flags`), so a FIFO cannot block it, then checks the type and the identity on the open handle, before it reads the last byte or writes. A refused file leaves the other logs running.
- Two logs cannot write to the same file, also through a link: the writer compares the file identity of all open files: device and inode on Unix; on Windows the 128-bit file id and volume serial number from `GetFileInformationByHandleEx(FileIdInfo)` on the open handle (`windows-sys`, already an app dependency; C3 adds its file-system feature). If the identity lookup fails, the writer refuses the file with "The app cannot identify this file." Tests check two hard links and a failed lookup. The second log fails to start with "Another log writes to this file."
- An existing file that is not empty and does not end with `\n` gets a `\n` first. An empty file gets no separator, so its first byte is `{`. So the first new record starts on its own line. A damaged last line (from a crash or a write error) stays as one bad line. DuckDB `read_json(..., ignore_errors = true)` skips it; the user guide also shows a short Python loop that skips and counts bad lines.
- The suggested file name is always a name that does not exist yet in the folder (`-2`, `-3` when needed).
- If the user chooses a file that exists, the dialog shows "The file exists." and the check box **Add the records at the end of this file** (off). Start is disabled until the user checks it. The app does not check the old content; the user guide says that the file must be a JSON Lines file for analysis tools.
- Edit uses the same rules as Add: a changed folder or file name that points to an existing file needs the same check box, and a new name is created with `create_new` on the next start.
- `Open` carries the policy, and the writer enforces it on the open: **New** uses `create_new` (if the file exists now, the writer answers "The file exists now." and the dialog asks again). **Append to approved** carries the identity that the dialog checked; the writer compares it with the open handle before it writes anything (also the separator `\n`). A saved log appends to its own path after a restart, without a new question; the user guide says to stop a log before the user moves or replaces its file.
- The writer refuses the app's own paths (settings, diagnostic logs and their rotated copies) by path before it creates anything, also when such a file does not exist yet, and by identity after it opens a file.
- Before the writer changes a file, it compares the identity of the open handle with the app's protected files (settings, diagnostic logs and their rotated copies) and with the other open logs. These checks run in the background.

### 4.3 Subscriptions (the simpler design)

A log writes only the messages that the connection receives. It adds no hidden broker subscription. The user guide describes a log as "a filter on all messages that this connection receives".

`topic::covers(sub, filter)` decides containment: each topic that matches `filter` also matches `sub`. Examples: `#` covers `a/b`; `a/+` covers `a/b`; `a/b` does not cover `a/#`; `a/+/#` does not cover `a/#`; `+/#` covers `#`. A filter that starts with `+` or `#` covers no `$` topic (MQTT 4.7.2). A shared subscription uses its inner filter.

The dialog and the switch use one decision:

The first row that applies wins:

| Subscriptions of the connection | Dialog | Row state when on |
|---|---|---|
| 1. A granted ordinary one covers the filter | Nothing extra | Counts |
| 2. Only a granted shared one covers it | Note: "A shared subscription can get only part of the messages, and no retained messages when it subscribes." | Counts and the note |
| 3. Only a pending one covers it | Nothing extra | "Waiting for subscription" |
| 4. None covers it | Note: "No active subscription covers the whole filter." and the check box **Also subscribe to this filter** (off: the user chooses it) | "No active subscription covers the whole filter." |

- The app computes coverage again when the connection state, a filter, a subscription state (pending, granted, refused, removing) or its options change, not on each frame. After `Opened`, it checks coverage and the exact row again on the current connection before it sends SUBSCRIBE.
- A local send failure of SUBSCRIBE (the command queue is full) and a broker refusal have different texts. The refusal belongs to the request id that the dialog sent.
- The row shows the counts together with any coverage note, because part coverage and a resumed session can already bring records.
- A log does not replay messages that arrived before it started, also not retained ones. Subscribing (also again) can bring retained messages, if Retain Handling allows it. The user guide states this.

- **Also subscribe to this filter** adds the filter as a normal subscription (QoS 0, default options), after the tap is on. It shows in the Subscriptions list. An active or pending identical row is used as it is. A failed identical row is tried again with its options. If the exact row is being removed, the dialog says "This subscription is being removed. Finish that in Subscriptions first." and does not subscribe. The filter in the dialog cannot start with `$share/` (the error says "Enter the topic filter without $share."), so the subscription and the log use the same filter.
- The order on start: the file opens, the tap goes on, then the app adds the subscription (4.4). So a retained message that the broker sends for the new subscription goes into the file (if the broker accepts the subscription and its Retain Handling sends retained messages).
- When the connection is down, the **Also subscribe to this filter** check box is off and disabled, with the text "Connect to add a subscription." The log can still start; it waits for the connection.
- The row state follows a SUBACK, a failure or a removed row after the start, because the app computes coverage again on each such change (above). Drawing only reads the stored result.
- The subscribe request that this dialog sent fails: the row shows the error text of that request, as the Subscriptions list shows it (a broker refusal, a time-out). The log stays on.
- A switch that turns a log on again uses the same decision. It does not add a subscription; the row shows the state.
- To turn off the log does not remove the subscription. The user guide states this.
- MQTT 5 No Local on a covering subscription: that subscription does not deliver own publishes. Another matching subscription can still deliver them. The user guide states this.

### 4.4 Data path and performance

```
net thread                         log writer thread                                  UI thread
Ingest::queue ─► incoming queue ───────────────────────────────────────────────────► merge, store
      │
      └─ if logging is on ─► log queue (bounded) ─► match ≤ 5 filters, encode, write ─► status ─► status bar, popover
                                      ▲
                     UI ─► control channel (open, stop, connection, quit)
```

Design rule: **the net thread does not know the logs.** It has one switch. The writer owns the filters, the files and all log state. The UI talks only to the writer. So no log command goes through the net thread, and a connect, a reconnect, a disconnect or a profile switch cannot strand a log command.

**Net thread (the only change in core's net code).**

- `Net::start` also creates a `LogFeed`: an atomic on/off switch, the sender of the bounded log queue, an **admission counter** (the number of messages that the log queue accepted), an atomic queue level and one atomic drop counter. The existing callers do not change; `Net::log_feed()` gives the handle.
- In `Ingest::queue`, after the attempt-token check and before the UI queue limits: if the switch is on, the net thread clones the message (shared topic and payload, cloned properties), gives it the next admission number and calls `try_send`. It never waits. The message keeps its `generation`. (Admission numbers increase by one for each accepted entry; a rejected entry does not use a number.) So Pause, Clear and UI queue drops do not change the file log.
- When the switch is off, the cost is one atomic load.
- Bounds: 8 192 entries and 32 MiB, with the cost of `queue_cost` (topic, payload, properties). The net thread checks the budget before it clones. When the queue is full, it adds 1 to the drop counter and sends the status wake-up. So drops show also when the writer is stuck in I/O.
- The UI turns the switch on when at least one log of the active profile is on, and off when none is.

**Writer thread (owns the logs).**

**Ordering rule.** Each writer command carries a **boundary**: the admission counter that the UI reads when it sends the command. The writer keeps the admission number of the last entry that it handled. It applies a command when that number reaches the boundary: it handles all entries up to the boundary first, then applies the command (also when no new message comes after the boundary). So each command takes effect at an exact place in the message stream, also when the writer is behind. No wall clock is used.

- One "log-writer" std thread. It waits on the control channel and the log queue together (one event-driven wake-up; no polling).
- **Files belong to a connect.** Each open log has its profile and the generation of the connect that it serves. A message goes only to the logs with its own generation whose filter matches (at most 5 logs, pre-parsed `topic::Filter`). There is no "current generation" in the writer. So during a profile switch, the old logs write the old connection's backlog and the new logs take only the new connection's messages.
- **Connect:** the UI takes a new generation (`Net::new_generation()`, a new small function on the existing counter), sends `Bind { profile, generation }` (the logs of this profile that are on now serve this generation), then connects with it (`Net::connect_as(config, generation)`). `Net::connect` stays for the existing callers. If `connect_as` fails, the UI sends `Bind` back to no generation. Automatic retries keep the generation. A manual reconnect takes a new generation and sends a new `Bind` first.
- **Start:** the UI sends `Open { log, profile, generation, path, policy, filter, fields }`. The writer opens the file (4.2) and answers `Opened` or `Failed(text)`. The log gets the messages admitted after the boundary, not the earlier backlog. At connect and at app start, the UI sends the `Bind` and `Open` commands and turns the switch on before it calls `connect_as`, so the first message of a session (also a retained one or a queued message of a resumed session) goes into the file. If an `Open` must wait for a slot (a profile switch while 5 old logs still close), the connect waits for it too (asynchronously; the UI stays free). The file itself can finish opening later on the writer, because the boundary is already set.
- **Stop:** the UI sends `Stop { log }`. At the boundary, the writer finishes the write in progress, writes nothing more to that log, syncs (`sync_data`), closes the file and answers `Stopped`. The other logs do not change. The row shows "Stopping…", then "Off".
- **Profile switch:** the UI sends `Stop` for each log of the old profile and `Open` for each log of the new profile that is on, then connects (Connect above). The old logs still write the old messages that came before their `Stop` boundary. The saved on/off state of each log does not change.
- **Slots:** at most 5 logs are open in the whole app. A log holds its slot from `Open` until `Stopped` or a failure. An `Open` that finds no free slot waits in the UI until a slot frees.
- **Pending work:** the UI keeps at most one wanted state for each log (on or off, by rule id). It sends only the newest one, after the answer to the previous command. So repeated clicks or profile switches cannot fill the control channel. `Stop` and `Quit` use a second small channel that `Open` never fills. If the writer channel closes (the writer died), all waiting starts end with "The log writer stopped.", and the UI turns the switch off.
- A late `Opened` for a start that the user cancelled gets a `Stop`. It never adds a subscription.
- **Edit** is possible only when the log is off.

**Real time, no app cache** (owner requirement).

- The writer writes each record at once, with one `write_all` of the complete line (record and `\n`). There is no `BufWriter` and no flush delay. Another program (`tail -f`, a script) sees each record as soon as the writer takes the message from the queue. A crash of the app does not lose written records.
- The writer does not call `fsync` for each record. The operating system keeps written data in its page cache and writes it to the disk soon after. A power cut or an OS crash can lose the last seconds. An `fsync` for each record would limit a log to a few hundred records a second on many disks. `sync_data` runs when a log stops.
- The log queue is not a cache. It only hands messages to the writer, so the net thread and the UI never wait for the disk. When the writer keeps up, the queue is almost empty and the delay is less than a millisecond.
- When logs are on, the queue carries every received message, also messages that no log matches. The writer handles a message that matches nothing in microseconds, so this costs little. The load test checks it.
- One writer for all files is simpler. A slow file delays the others; the capacity warning then shows. The user guide states this.

**Errors.**

- An I/O error (no permission, folder removed, disk full): the writer closes that log, drops its later messages, and reports the error. The log turns off. The row and a notification show the error. Other logs continue until they get their own error.
- **Disk full** (owner requirement): the app never crashes and never blocks. A full disk can show on a write or on `sync_data`. The notification says "The disk is full. The log of plant/line1/# stopped." The row keeps "Stopped: the disk is full." until the user turns the log on again. On a failed write, the row counts that record and the dropped records as "not written". On a failed `sync_data`, the row says "The last records can be incomplete." (the app cannot know how much reached the disk). The app, the net thread and the message view are not affected. (Detect `ErrorKind::StorageFull` and ENOSPC and EDQUOT on Unix, ERROR_DISK_FULL and ERROR_HANDLE_DISK_FULL on Windows.)
- The writer has no `unwrap` or `expect` on file or data paths. Its loop runs inside `catch_unwind`. A panic turns all logs off with "The log writer stopped." The app continues. The UI turns the net switch off. The net thread never waits on the writer.
- Error and diagnostic texts never contain payloads or properties.

**Quit and update restart.**

- **Seal:** the UI turns the switch off, then reads the admission counter and sends `Quit` with that boundary. An entry that the net thread queued just after the switch turned off has a higher number, and the writer ignores it. The writer writes all entries up to the boundary, syncs and closes the files, and answers `QuitDone`. No new start begins after the seal.
- All ways to end the app use one asynchronous shutdown path: the Quit action and the palette command (today they call `quit()` directly), the close button of the gpui-kit title bar (`on_close_window`; on Linux it calls `remove_window()` directly), the native window close callback, and Restart to update. They use the same steps: the app does the seal and the settings save at the same time, **before** it asks gpui to quit, and waits for both asynchronously with a deadline of 1 s each. Records that are still in the queue at the deadline can be lost; the user guide states this.
- A quit that the system starts (for example Quit from the macOS Dock, or the OS logs out) goes directly into gpui shutdown. For these, the existing `on_app_quit` handler does the seal and lets the writer drain, if the shutdown path has not done it already. gpui gives all quit handlers 200 ms together, so this is best effort; the user guide states it. A test checks this path with records in the queue.
- For Restart to update: Then it starts the updater and quits. The updater start moves out of the quit handler, so a slow settings save cannot use up the gpui quit time. The saved on/off state of each log does not change, so the logs continue after the restart. Tests: a stuck writer, a stuck settings save, and the updater starts after the deadlines.

**Capacity warning** (owner requirement).

- The app cannot measure the maximum speed of a disk. It measures the effect: how full the log queue is.
- When the queue passes **80 %** (entries or bytes), the net thread latches a "nearly full" flag and sends a wake-up at once. A large message can be refused by the byte limit before the level reaches 80 %; then the first drop is the first warning. The UI shows it at once (it does not wait for the once-a-second refresh): the status bar button shows a warning icon and "Log queue nearly full". The popover says: "The log writer cannot keep up. Messages are dropped when the queue cannot hold them."
- The first drop also latches a flag and shows at once. The drop count stays visible after the queue empties.
- The writer reports the falling edge. The warning goes away after the queue is below 50 % for 5 s without a break (a one-shot deadline that a rise above 50 % cancels). No timer runs when the queue is below 50 %.

**Status to the UI.**

- The writer keeps one latest state for each log (records, bytes, not written, last error). The net thread keeps the drop counter and the level flags. Both are shared memory. A change sends a wake-up on a channel of capacity 1.
- The UI reads the counters after a wake-up, at most once a second, with one more read at the end of that second when a wake-up came inside it (a one-shot deadline). The two flags and errors bypass this limit. An idle log sends no wake-ups.
- Drops are counted for the whole queue, because the net thread does not know the logs, and a dropped message can be one that no log wants. So the popover shows one line above the rows: "N received messages were not checked for logging (queue full)." for the current connect. The rows show only the losses that the writer can give to one file (write errors).

**Timestamp.**

- The UI and the log use one conversion: `received_at` to the local time of the PC with the offset of the system time zone **for that instant** (`jiff`, the time zone loaded once in the background). So both show the same value, also across a daylight-saving change. The UI today uses a fixed offset from the app start; this feature changes the UI to the same conversion.
- Milliseconds are cut, not rounded, as the UI does today.
- Logs start only after the time zone is loaded.
- Tests: both sides of a daylight-saving change, including the repeated autumn hour (the offset tells the two apart), and positive, negative and zero offsets. The time part of `ts` equals the UI text.

### 4.5 Privacy

The diagnostic log rule "never log payloads" (AGENTS.md) stays. Diagnostics never contain payloads or properties. A message log is user data that the user asks for, in a file that the user chooses. ADR 0011 and AGENTS.md record this exception.

## 5. User interface

Principle: no new pane section. The log list is in one popover. Logs start where the user already works with topics.

### 5.1 Entry points

1. **Subscription row ⋯ → "Log to file…"**: the filter of the row (the inner filter for `$share/…`).
2. **Details pane ⋯ → "Log to file…"**: a leaf topic gives the topic. A topic with subtopics gives `topic/#`; the dialog says "Includes the topic itself and all its subtopics." The filter stays editable.
3. **Command palette → "Log to file…"**: an empty filter.
4. **Status bar "Logs" button → popover → "Add log…"**.

The tree has no context menu. This feature does not add one.

### 5.2 Status bar button

- It shows only when the connection has at least one log.
- Label: "2 logging" (only the logs that write now) with a success dot; "Logs" when none writes. A warning icon and the text "Logs: 1 problem" show when a log has drops or an error. The text gives the cue; the colour only adds to it.
- A click or Enter opens the Logs popover.

### 5.3 Logs popover

One row for each log (at most 5):

```
[Switch] plant/line1/#                                   ⋯
         …/MQTT Navigator/Test broker-3f9a01c2/plant-line1-all.jsonl
         12 034 records · 3.4 MB
```

- The switch turns the log on and off. Its accessible name is "Log plant/line1/#".
- Line 2: the file path, shortened in the middle. The tooltip and the ⋯ item "Copy path" give the full path (also by keyboard).
- Line 3: muted state text: counts, "Off", "Starting…", "Stopping…", "Waiting for connection", "Waiting for subscription", a warning (with a warning icon), or an error (danger colour and icon).
- ⋯ menu: Open file, Show in folder, Copy path, Edit… (only when off; else disabled with the tooltip "Turn off the log to edit it."), separator, Remove (danger; the confirmation says "The file stays on disk.").
- Footer: "Add log…" and "Turn all off". One rule decides when "Turn all off" shows, in the popover and in the palette: at least one log of the profile is on (writing, starting or waiting). It sends `Stop` for each open log, cancels each start that waits (a late `Opened` then gets a `Stop`), and saves each log as off. "Add log…" is disabled at 5 logs, with the tooltip "A connection can have 5 logs."
- The user never has to find the topic in the tree to stop a log. The status bar button is always visible while a log exists, and the command palette has "Logs: Show" (opens this popover) and "Logs: Turn all off".
- Width in rem. The height has a limit; the rows scroll. Escape closes the popover and returns the focus to the status bar button. If the last log is removed and the button goes away, the focus goes to the message list.
- The full filter is available by keyboard (the ⋯ item "Copy filter"), as is the full path ("Copy path").
- An invalid saved rule shows its error and the ⋯ items Edit… and Remove.
- Check at 960 × 600 and 150 % zoom: the status bar fits, and five rows scroll.

### 5.4 Add and Edit dialog

Title "Log to file". Width in rem (about 36 rem). The dialog follows the Schedule dialog keys exactly (`DialogBody`, `PressEnter`): Enter in a text input starts; Enter or Space on another control does that control's action (a check box changes, Browse opens the picker, Cancel closes).

| Field | Control | Default |
|---|---|---|
| Topic filter | `Input` (monospace), validated with `topic::filter_error` | From the entry point |
| Folder | `Input` with the full folder path and a **Browse…** button (the native folder picker, `prompt_for_paths` with directories, at its default location). A folder picker does not ask to overwrite a file | `<Documents>/MQTT Navigator/<connection>-<id8>` |
| File name | `Input`, validated as one portable file name (no separators, no reserved names) | `<filter slug>.jsonl` |
| Fields | 7 `Checkbox`es in two rows: Time, Topic, Payload (on); QoS, Retain, Size, MQTT 5 properties (off). The tooltip of the last one names the 3 properties | Defaults |
| Example | One muted monospace line: a fixed sample record with the chosen fields | Live |

- `<connection>`: the profile name made safe for one path part (separators, `..`, control and reserved characters and Windows names such as `CON` become `_`, at most 40 characters). `<id8>`: the first 8 hex digits of the profile id, so two connections with the same name do not share a folder. If another profile already uses the folder name, the app adds more digits (checked in the background).
- Filter slug: levels joined with `-`, `+` becomes `any`, `#` becomes `all`, unsafe characters become `_`, at most 80 characters. `plant/+/temp` → `plant-any-temp.jsonl`. If another log of this connection uses the name, add `-2`, `-3`.
- The suggested file name follows the filter until the user edits the file name.
- `<Documents>` is `dirs::document_dir()`, else the home folder.
- Path checks run in the background. Errors show under the field: a bad filter, no fields, a path that is not absolute, a folder, "Another log of this connection writes to this file.".
- The coverage note and the **Also subscribe to this filter** check box (4.3) show under the filter only when they apply.
- Footer: Cancel and **Start logging**. In Edit: **Save**.
- The MQTT 5 properties check box is disabled for an MQTT 3.1.1 connection, with a tooltip.
- After the dialog closes, the focus returns to the control that opened it.

### 5.5 Text

All text is ASD-STE100. Each control has a `debug_selector` and an accessible name.

## 6. Tests

Real broker first (AGENTS.md).

- **Empty file:** start and stop a log before any message, start it again, write: the first byte of the file is `{`.
- **Shutdown:** Quit, the palette Quit and the title bar close with accepted records still in the queue: the records are in the file.
- **Writer drain test:** queue a burst, stop the publisher, then stop the log while the writer is behind: the last accepted record is in the file. Switch from 5 open logs to a profile whose broker sends a retained message on connect: the first message is in the new file.
- **Core unit tests:** `covers` (a table: `+`, `#`, `#` that matches zero levels, empty levels, `$SYS`, `$share`); the payload order of 3.1 (invalid UTF-8 inside a JSON string, BOM, lone surrogate); minify (escapes, large numbers, deep nesting); the encoder for each field set; the filter slug and the connection folder name (separators, `..`, `CON`, collisions).
- **Fuzz:** the `topic_matches` target gets the invariant "if `covers(s, f)` and `matches(f, t)` then `matches(s, t)`". A new small target checks that minify output is valid JSON with the same `serde_json::Value` when the input is valid.
- **Core broker tests (CI tier):** with the switch on, every received message reaches the log queue with its generation, also when the UI queue is full; `connect_as` with a generation taken first; a full log queue (short bound in the test) counts drops and does not block the net thread; the 80 % flag comes before the first drop in a burst, also with the byte limit; with the switch off, nothing is queued.
- **App tests (CI tier, real broker):** the writer with 2 overlapping logs and JSON, text and binary payloads (read the files, check each record); turn off one of two overlapping logs under backlog (each file has every record accepted before its cutoff, the other log continues); a stuck writer then a drop then silence (the drop shows); a FIFO and a folder are refused and another log continues; a file error turns the log off; disk full (a test writer returns `StorageFull` after N bytes): the log turns off with the disk-full text, the other log continues, the app keeps running, no panic; a panic in the writer (test hook) turns the logs off and the app continues; an existing file without a final `\n`; settings compatibility (a profile with and without `logs`, a bad rule next to good rules, an older build's file); the update restart order with a stuck writer.
- **GUI round trips (CI tier):** from the subscription ⋯ menu, open "Log to file…" with keys, set a temp path, press Enter, publish, check the file; turn the switch off, publish, the file does not change; "Also subscribe to this filter" adds the subscription and logs the retained message; the row state for a refused subscription (a unit test of the state rule; the subscription refusal path itself has its own tests); Escape on the popover and the dialog returns the focus; "Log to file…" from the Details ⋯ of a parent topic logs the parent topic and a child; start while disconnected, then connect: the first message is in the file; a manual reconnect and a profile switch under backlog (no false "Another log writes to this file").
- **App tests:** a test writer that sleeps on each write fills the queue: the "disk too slow" warning shows above 80 % before the first drop, and goes away when the writer catches up. A record is in the file right after the writer takes it (read the file before the log stops).
- **More app tests:** Turn all off from the popover and from the palette while a log waits for its file; a profile switch under backlog where both profiles log the same filter (each file gets only its broker's messages, the old connect held open); a sixth `Open` during a switch waits for a `Stopped`; Stop and Start under backlog with a stuck writer (Stop: records admitted before the boundary are in the file, later ones not; Start: no earlier backlog; the other log continues); a file created between the dialog check and the open; disk full on `sync_data`; a partial write then disk full; the 5 s warning clear runs in the local tier, with a short CI counterpart.
- **Local tier:** 5 logs with 5 different filters that all match the test stream (`#`, `load/#`, `load/+/#`, `+/#`, `+/+`; the load publisher uses `load/t{i}`). The test checks that all 5 files get records under the 10 000 msg/s load: the core load test for drops and the net thread; a release GUI run with metrics (frame time and input delay with 5 logs on and off).
- **Visual check** in dark and light: status bar button, popover, dialog.

## 7. Plan

Each step is one commit that builds and passes its tests alone, with a read-only review before the commit.

| Step | Content |
|---|---|
| C1 | Core: `topic::covers`; `logfmt` (payload order, minify, encoder with a given time text); unit tests; fuzz invariants |
| C2 | Core: `LogFeed` (switch, bounded log queue with costs, drop counter, level flags), the feed in `Ingest::queue`, `Net::new_generation` and `Net::connect_as`. `Net::start` and `Net::connect` keep their signatures. Core broker tests |
| C3 | App: the writer thread (control channel, boundaries, files bound to a connect, filters, open policy and identity checks, real-time writes, slots and pending work, seal, errors, disk full, capacity warning, quit), the shared time conversion for the UI and the log, the status snapshot, `Profile.logs` with load validation, sheet save, `same_connection`, export without logs, `jiff` time. ADR 0011 and the AGENTS.md exception. App tests |
| C4 | App: UI (status bar button, popover, dialog, the three entry points, path suggestion, coverage states). GUI round trips. Visual check |
| C5 | Docs (user guide, ui-design.md, ARCHITECTURE.md data path, CHANGELOG). Local-tier load and GUI runs. Verification report |

## 8. Risks

- A fast flood fills the log queue: drops show in the status bar and the popover. They are counted, never hidden.
- A slow disk (network share) delays all logs; drops grow. The UI and the net thread do not slow down.
- Windows: another program can lock the file. The log turns off with the error text.
- A forced quit or a stuck disk can lose records that wait in the queue.

## 9. Decisions to confirm with the owner

- One limit of 5 logs for each connection (saved and on), not 5 on and more saved.
- Export of connections leaves out the logs.
- The field set and filter change only while the log is off.

## 10. Later work

- More MQTT 5 properties in `props` (correlation data, message expiry), if users need them.
- A low free-space warning (the queue warning and the disk-full error cover the need for now).
- Rotation by size or by day, with a kept-file count.
- Gzip of closed files.
- CSV export of a log file.
- An optional `payload_kind` field (`json`, `text`, `base64`).
- One writer thread for each file, if a slow file must not delay the others.
