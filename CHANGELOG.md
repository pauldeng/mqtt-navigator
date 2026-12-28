# Changelog

All notable changes to this project are in this file. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/). The project follows [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.2.17] - 2026-12-29

### Added

- The colour theme **Joe**, light and dark: warm neutral surfaces with one orange accent. Choose it in Settings > Theme, or with "Theme: Joe" in the command palette.
- Import from MQTT Explorer: the **Import** menu of the connection sheet reads the connections of MQTT Explorer. Passwords and certificate files are not imported.
- The composer underlines the place of a JSON error. The message shows on pointer hover.
- **Delete retained below…** deletes all known retained messages below the selected topic, with a confirmation, progress and **Cancel** in the status bar. It is in the new header menu **⋯ Message actions** and in the command palette ("Broker: Delete retained below…").

### Changed

- **Clear** now means this app only, and **Delete** means the broker. The trash button in the header is now the **⋯ Message actions** menu with **Clear local messages…**. **Clear retained…** is now **Delete retained message…**.
- The **Import…** button of the connection sheet is now the **Import** menu.
- The JSON warning under the payload has normal text and a warning icon, so it is easy to read in a light theme.
- gpui-kit 1.2. A menu opens with its checked item highlighted, and the arrow keys start there. Home and End go to the first and the last item. A typed letter highlights an item.
- The Switch connection question has a danger button. Cancel keeps the focus, so Enter cancels, as in the other questions.
- The CI tier of the tests is smaller. Slow, layout and most fault-injection tests moved to the local tier, and several window tests are merged. New window tests connect with TLS and with a password, and check Follow and a wrong subscription filter. The Linux CI job runs clippy once, with all features.

### Security

- zbus 5.19.1 and 6.9.0 (RUSTSEC-2026-0724, Linux D-Bus). A message with an unknown header field no longer cuts the app off from D-Bus.

## [0.2.16] - 2026-12-23

### Added

- An About dialog (Settings > About MQTT Navigator…, or "Help: About…" in the command palette). It shows the version, links, the licences, the system, the graphics adapter and the display scale. It replaces the renderer and version lines of the settings menu.
- The Tree shows **R** after the name of a topic with a retained message at the broker.
- A **Retained** filter: the toggle after the filter field, or "Show retained only" in the command palette. The Tree shows only topics with a retained message. The Messages view shows only messages with the retain flag.
- The composer says that Publish clears the retained message when the payload is empty and **Retain** is on.

### Changed

- gpui-kit 1.1. In a question (for example Clear or Discard changes), Enter now does what the focused button does. The focus starts on **Cancel**, so Enter cancels. To confirm, press Tab and then Enter.
- **Windows and Linux:** Ctrl+Insert, Shift+Insert and Shift+Delete copy, paste and cut in the text fields.
- Dependency updates: OpenSSL 4.1, ntex 4.13, tokio 1.55, jiff 1.1, croner 5.1, ureq 3.6 and others.

### Fixed

- **Windows:** after a self-update, Settings > Apps > Installed apps showed the old version. The app now writes the running version there at each start. It does this only for the install that it runs from.
- A screen reader keeps the controls of the subscriptions, the scheduled jobs, the details pane and the composer.

## [0.2.15] - 2026-12-18

### Changed

- Dependency updates: ntex 4.12, ntex-tls 4.12, tokio 1.54.2, windows-sys 0.101, minisign-verify 0.3.2 and others. The updater tests use minisign 0.11 to make Ed25519 keys. The release key also uses Ed25519.

### Fixed

- **Pause** now freezes the details pane (Value, time, History) and the counts, previews and "Recently updated" order of the topic tree. Before, they kept changing while the view was paused, also after you expanded a topic.

## [0.2.14] - 2026-12-15

### Added

- Broker statistics (Mosquitto): **Broker: Show statistics** in the command palette, and a link in the **Details** popover, subscribe to `$SYS/#` if needed and show a summary of the broker values (version, uptime, clients, subscriptions, retained messages, message and data rates, drops, heap) in the details pane.

### Fixed

- A `$SYS/#` row no longer causes the hint "Remove # to receive only your filters?".
- On Windows, a full disk quota stops a log with "The disk is full.", as on Linux and macOS.

## [0.2.13] - 2026-12-15

### Added

- Message logs: write the messages of a topic filter to a JSON Lines file (up to 5 logs for each connection). Start a log from a subscription, the details pane or the command palette. The **Logs** button in the status bar shows them.

### Changed

- The app uses gpui-kit 1.0.0 on the official GPUI 0.3.0.
- A multi-line paste into a one-line field (topic, filter, connection fields) puts a space at each line break. A pasted "a/b⏎c" becomes the topic "a/b c".
- The app refuses topics, filters, Will topics and response topics that have characters which Unicode 17 or 18 added. The Unicode tables are 16.0, the version that GPUI uses.
- Accessibility: tabs report their position and count. The **Settings**, **Clear** and connection buttons have names. The items of a Select have names.
- The JSON indent guides in the details pane draw correctly (upstream fix in gpui-kit 1.0).

### Fixed

- In a wide window, a click on a topic with subtopics opens the details pane.

## [0.2.12] - 2026-12-12

### Added

- The Message tab of the details pane colours JSON (syntax highlighting, as in the composer). Only the output of the JSON decoder gets colours. Invalid JSON, a payload over the size limit and the other decoders get no colours.

### Changed

- The app uses gpui-kit 0.13.0 (gpui-pre 0.3.16). Nothing changes for the user. If the window cannot open, the app prints the error and ends, as before.
- Tests and CI have two tiers. CI runs the essential, fast tests with Mosquitto only. The local tier (`-- --include-ignored`, all brokers) runs weekly and on request. The load test runs on each push to main and weekly. New window tests click through the connection sheet, the view switch, the filter, the details pane and the composer.

### Fixed

- The updater log shows a failed rename of the new or the previous copy as a failure. Before, the log said that the copy was in place.

## [0.2.11] - 2026-12-03

### Added

- **Fresh topics** in the Tree view. A topic that got a message in the last X seconds shows its name, its message count and its chevron in a green colour. A parent level is fresh when a message came to a topic below it. After X seconds with no message, the row goes back to the normal colour. Set X in the settings menu (**Fresh topics**: Off, 1, 2, 5, 10, 20, 30, 60 or 120 s) or in the command palette. The default is 20 s. The colour changes only: the layout does not move. The app derives the green for each theme and each row state (unselected, selected with the list focus, selected without it). Each green has a contrast of 4.5:1 on its row and differs from the text colour of the row. A paused tree keeps the colours of the paused counts, and they still fade. The app uses one timer for the fade, only while a fresh row is on screen.

- **Sort** button in the Tree toolbar, after the filter (the **Sort topics** menu and the command palette: "Sort topics: …"). The choices are **New topics at the top**, **New topics at the bottom**, **Name A to Z** and **Name Z to A**. The sort applies at every level. A check mark shows the current choice. The app saves it, and **Clear** keeps it. While **Pause** is on, a choice waits for **Resume**. The menu shows it as checked, with "(at Resume)".
- **Recently updated first** and **Recently updated last** in the **Sort** menu. A message moves its topic and each parent level to the front of its siblings. The rows change in steps, not at each message, so the tree stays calm. Counts, previews and colours still update at once. A new topic shows at the next step. The **Reorder** submenu of the **Sort** menu sets the time between two steps: **Instant** (at most 4 steps a second), 1, 2 (default), 3 or 5 s. It shows only for the two recency sorts. The command palette has the same choices ("Reorder: …"). The app saves the choice. There is no step while you work with the tree: a mouse button is down on the tree or its scroll bar, less than 1 s has passed since your last key, click or scroll, or the details sheet of a narrow window is open. A step that waited runs when the hold ends. A step does not run while **Pause** is on, in the Messages view or in a hidden window. The app starts one timer for a step that waits, and stops it when the step has run. With no traffic there is no timer.
- The Tree keeps the top visible topic in place when a new topic comes in above it, so the rows do not jump. At the top of the list, a new topic shows at the top.

### Changed

- The default order of the Tree is **New topics at the top**. It was name A to Z. Choose **Name A to Z** in the **Sort** menu for the old order.

## [0.2.10] - 2026-12-02

### Added

- **Schedule…** in the composer **⋯** menu and the command palette (**Publish: Schedule…**): publish the message of the composer every 100 ms to 24 h, with an optional **Stop after** N messages. The **Scheduled** section of the left pane shows each job with its state, its counts and its next time. A job can pause, resume, run now, open in the composer, change its schedule and be removed. The status bar shows "N scheduled". A job waits while the connection is down. After a reconnect it goes on with the next time and does not send the times that it missed. Jobs live for the session only. A switch to another connection asks first when jobs exist.

- **Cron** schedules in the **Schedule…** dialog (a second tab next to **Every**). A pattern with a seconds field (for example `0 0 9 * * MON-FRI`) runs in the local time zone. The builder has a **Start from** list of common patterns and six labelled fields with help for the field that has the focus. It has **Copy** and **Paste** for the expression, and a list of the next 5 times. A wrong field shows its error under it. **Start** stays off until the next times for the current fields have come. A job never sends a time twice. It skips a time that is more than 2 s late. In a daylight saving time change, a time in the skipped hour runs once after the gap. A fixed time in the repeated hour runs once. A step such as `0 */30 * * * *` runs on real instants. The scheduler also checks the wall clock at least every 60 s. So a clock change or a sleep of the computer does not send old times.

### Changed

- The net events of a burst (for example the results of many scheduled publishes) are handled in batches.

- The app uses gpui-kit 0.12.0 (gpui-pre 0.3.15).
- The menu items **Remove** (subscription and scheduled job) and **Clear retained…** show in the danger colour.
- A confirm dialog puts the focus on its first button, **Cancel**. Space presses that button. In **Clear**, **Reconnect**, **Switch connection**, **Discard changes**, **Delete** and **Remove all** (scheduled jobs), press Enter to confirm. In **Clear retained…**, Enter closes the dialog. In the dialogs that the app builds (**Clear retained…**, **Schedule…** and **Options…**), Enter submits only from a text input. On a button, a switch or a tab, Enter does what that control does. (For example, Tab to **Clear retained message** and Enter clears the message, Tab to **Cancel** and Enter does not start a schedule, and Enter on **Publish once now** switches it.) The other dialogs focus their first control in the same way: in **Options**, Space changes the first switch. **History** puts the focus on **Close**, so Enter closes it. **Schedule…** puts the focus on **Publish every** (**Every**) or on the **Second** field (**Cron**). **Start** and **Cancel** give the focus back to the control that had it. A dialog that a **⋯** menu opens (**Clear retained…**, **Options…**, **Change schedule…**) gives the focus back to the **⋯** button of the details pane, to the subscription list or to the **Scheduled** section.

### Fixed

- A row in **History** shows its whole focus ring.
- The focus no longer stays on a control that is gone (for example after the last scheduled job is removed, or after **Discard changes** collapses a section of the connection sheet). It goes to the sheet that is open (the name field of the connection sheet, the pane of the details sheet), or else to the window. A Tab after a dialog closes can no longer leave the focus behind an open sheet.

## [0.2.9] - 2026-11-29

### Added

- **Clear messages**: a trash button after **Pause** and the command palette entry **Messages: Clear…**. After a confirmation, it removes all messages, the topic tree, the topic History and the dropped count on screen. The connection, the subscriptions, the filters, **Pause** and the composer stay. A message that the app received before you chose **Clear** does not show. **Clear retained…** for a topic that the broker told the app about shows again when the broker sends its retained message again.

## [0.2.8] - 2026-11-26

### Added

- Decoders **Base64URL**, **Base64 → Hex** and **Base64URL → Hex**. Base64URL shows the bytes as URL-safe Base64 text without padding. The two Hex decoders read the payload as Base64 or Base64URL text, with or without padding, and show the bytes as hex. White space in the text is ignored. A payload that the app stored in part is decoded in complete groups of 4 characters, and the bytes show as hex. Auto never picks them.
- The composer `⋯` menu and the command palette have **Convert to Base64** and **Convert to Base64URL**. They encode the bytes that Publish would send now, put the text in the payload box and switch to Text mode. The old draft goes to Drafts if it is unsent and not empty.

### Changed

- The details pane shows a **Topic** caption before the topic. The **Value** tab is now **Message**.
- The Hex decoder shows only the bytes as hex pairs, 16 on each line, like `00 ff 10`. The offset and ASCII columns are gone. You can copy the text into the composer in Hex mode.
- The command palette entry **Copy the value** is now **Copy payload**, the same name as in the details menu.

### Fixed

- You can remove a subscription while the app is not connected. The row goes at once, and the next connect does not subscribe it.

## [0.2.7] - 2026-11-26

### Changed

- The release build is optimized for speed, not for size (`opt-level = 3`). The UI uses 6 to 11% less CPU time for each frame under heavy traffic. The binary is about 33% larger. See ADR 0004.
- The composer and the details pane are separate views. Most new messages do not redraw them any more. With the composer open (MQTT 5, 20 user properties) under 10k messages a second, the UI CPU time for each frame fell from about 9.4 ms to 5.3 ms in our measurement (Linux, software rendering).
- The store shares the MQTT 5 properties of a message between the latest value, the history and the message list. A new message is stored faster.
- When one merge handles 256 or more messages, the message list redraws less often (about 15 times a second on Linux, not 30). This is about 7.7k messages a second (about 10k on Windows). Backlog mode does not do this. The app still merges all messages at the same pace. This lowers the UI CPU time. The last messages of a flood show about 50 ms after the last merge.

### Fixed

- The subscription field shows a clear error for a topic filter with a control character, or with an incorrect shared subscription group (`$share/...`).
- Topics, filters and property text show more invisible format characters as a visible code (for example `⟨U+0890⟩`).

## [0.2.6] - 2026-11-25

### Changed

- The app uses gpui-kit 0.11.0. The value pane of the details shows the current line only while it has the focus.
- The composer has a maximum height. In a narrow centre pane, each property row uses two lines. Only the user property rows scroll. The Name and Value captions stay in view.
- The message list and the tree take the focus with Tab. The command palette shows the shortcut of each command.
- Tab is faster in a composer with many user properties. The composer builds only the rows near the visible area.
- On Windows, the app waits less between two updates of the message list under heavy traffic (25 ms instead of 33 ms). Before, the window updated only 21 to 23 times a second. The new value is not measured on Windows yet.
- Under very heavy traffic, the tree filter shows its result sooner (before: up to 1 s).

### Fixed

- A JSON payload larger than 256 KiB showed an empty value. The value now shows the start of the payload as plain text. Show more shows more of it, up to 256 KiB.
- On a topic with fast, large messages, the value could stay at "Formatting…", and Show more and Show all were not available.
- App shortcuts (for example `Ctrl+Shift+N`) did not work right after the app started.
- The focus went back to the correct control after a menu, the connection sheet or the History dialog closed. Before, the focus could go to no control or to the wrong control.
- After a disconnect, the message list said that a sent message was not sent. The composer hid the last publish result.
- The subscriptions could show old data after a change of the connection profile.
- History and the value could show the payload of a different message with the same topic, time and size.
- The command palette could run a command that no longer applied, for example Disconnect after the broker closed the connection.
- The connection sheet works with the keyboard: arrow keys in the saved list, and Enter in a field runs Save and connect. A validation error moves the focus to its field. TCP and WS do not check the client certificate and key. A new password or passphrase cancels the removal of the saved secret.
- The message list, the tree, the subscriptions and History have scrollbars. A drag of the message list scrollbar away from the top turns off Follow.
- At a high zoom, the details open in a sheet when the three panes do not fit.
- Borders and the status bar had layout errors in the main window.
- The `url` dependency had a security advisory (RUSTSEC-2026-0592).

## [0.2.5] - 2026-11-20

### Changed

- The composer has a visible ✕ button to close it, at the end of the topic row. `Esc` also closes it.
- The composer menu has **Beautify JSON** and **Minify JSON**. They replace **Format**.
- The composer has a **JSON** payload mode next to Text and Hex. Valid JSON gets syntax colours. Invalid JSON shows a warning, and you can still publish it.
- The composer button is **Publish** (was Send).

### Fixed

- On Windows, console windows flashed open and closed when the app unpacked a downloaded update. The archive tool now runs without a window.
- The payload text of the composer had a left indent. It now starts at the same edge as the topic.

## [0.2.4] - 2026-11-20

### Changed

- The tree is the default view of a new install. An install that saved a view keeps it. A click on a topic selects it. A double click expands or collapses a topic that has subtopics. A click on such a topic does not open the details: press Enter or click Details.

### Fixed

- On Windows, the buttons in the title bar did not work: for example Connect, Disconnect and "Add a connection". Windows moved the window and took the click.

## [0.2.3] - 2026-11-19

### Added

- The settings menu shows the app version on its last line, for example "Version: 0.2.3".

### Fixed

- The update check could show "The update signature is not valid." for a few minutes after a new release. GitHub sent the manifest and its signature from two different releases. The app now resolves the address of the latest release once and reads both files from it.

### Changed

- Dependency updates, including gpui-kit 0.10.0 and ntex-mqtt 10.0.2. ntex-mqtt has no exact pin now.

### Known limitations

- Versions 0.2.2 and earlier keep the old check. For a few minutes after a new release, their update check can fail with this text. A later check works.

## [0.2.2] - 2026-11-19

### Added

- A connection menu in the title bar replaces the connection list. The menu button shows the active connection with its host and port, for example `lab-broker · localhost:18830`. The menu lists every connection with its address. A check shows the active one. The menu also has **Edit "name"…**, **New connection… (Ctrl/Cmd+N)** and **Manage connections…**.
- When a connection is active and disconnected or failed, and the message list is empty with no filter, the centre shows a card: the name, the URL, the protocol and the encryption, with **Connect** and **Edit connection…**. A failed connection also shows the reason and **Try again**.
- A failure banner above the message list when a connection fails while messages are on screen. It has **Try again**, **Edit connection…** and **×**.
- The tooltip of the **Connect** button names the connection and its URL.

### Changed

- With no active connection, the title bar button says "Add a connection" (none exists) or "Choose a connection". The **Connect** button does not show then. Before, the list said "No connections" even when connections were saved.
- When connections exist but none is active, the centre shows **Choose a connection ▾** (the same rows as the title bar menu) and **New connection…**.
- **Save** of a new connection makes it active when the state is Disconnected or Failed and no connect is pending. The app clears the data of the old connection. Before, the app saved the new connection but did not select it.
- The connection sheet title is "New connection" or "Edit name". Before, it was "Connections" for both.
- While the app disconnects, the button says "Disconnecting…" and the centre shows "Disconnecting from name…". Before, the centre showed a **Connect** button that did nothing.
- The settings menu puts Appearance, Theme, Row height and Memory budget in submenus. The top level is short.
- An IPv6 host shows in brackets, for example `[fd00::1]:1883`.
- Keyboard focus: after you choose a connection or select **Save**, the focus goes to the primary button. When the "Disconnect from … and connect to …?" question closes, the focus is on the connection menu button.

### Fixed

- In a small window, the settings menu jumped by two rows one frame after it opened (seen on Windows). The top level now has no checked item and does not scroll, so **Commands…** stays the first line.

### Known limitations

- You cannot edit the "Command line" connection (from command line arguments). The menu and the card show "Command line: not saved".

## [0.2.1] - 2026-11-18

### Added

- A settings menu (the gear in the title bar): Commands…, Appearance, Theme, Row height, Memory budget and Reset the layout.
- The last line of the settings menu shows the renderer: GPU or software, and the drawing API. "Copy diagnostics" also names the API.
- A **Details** popover in the status bar. It holds the parts that the status bar no longer shows.
- **Follow** keeps the newest message in view. It has no switch. When the list leaves the top, Follow stops and a **Jump to newest (N)** button shows.
- **New message** (`Ctrl/Cmd+Shift+N`) opens the publish composer.
- Subscriptions: each row has a menu with Show only, QoS, Options, Retry and Remove. The add field has a QoS menu. A QoS change sends a new SUBSCRIBE. The command palette has the subscription actions too, and it shows a reason when an action cannot run.
- Each active Show only or direction filter is a tag under the header, with its own **×** button.
- Empty states for a connection with no subscriptions and for a broker that rejects `#`.
- The details show the result of a sent message.
- The metrics log line counts each drop cause (net queue, store memory, topic limit, list rows) and shows the net queue length, size and age.

### Changed

- A simpler UI:
  - The title bar has the profile, the state, the settings menu and one main action. The filter moves to the centre header.
  - The status bar shows a part only when it applies.
  - A subscription row has a status dot, the filter, a Q1 tag and a menu.
  - The centre header has one row: the view switch, the filter, a direction menu and Pause.
  - A message row has the topic, R and the time on the first line, and the preview on the second line. A row shows a send result only while it is pending or when it failed. It no longer shows "Sent" or "Acknowledged".
  - The publish composer is closed at start. When open, it shows Text or Hex, QoS, Retain, a menu and Send. Properties show only when present, with an **Add property** menu. Closing the composer keeps the draft. **Send** in the command palette opens a closed composer first, so it never sends a draft that you cannot see. `Esc` closes the focused composer or details pane and moves the focus to the list.
  - In a wide window, the details open when you select a message or a topic. In a narrow window, `Enter` opens the details sheet.
  - The details header has the topic, which you can select, and a menu. **Edit and publish** is the one action button. Properties are collapsed. When you choose a History entry, the Value tab shows a note and a **Show latest** button.
  - The connection sheet moves the client ID to Advanced, and the client certificate, key and passphrase to a collapsed section.
  - The security tag is easier to read.
- Faster ingest under a large backlog: while the net queue is deep, the app merges once for each display frame, not each 33 ms. We tested it on a software renderer (22 frames/s) with 100-byte messages:
  - At 25 000 msg/s and less, the app accepted the same number of messages.
  - At 50 000 msg/s, the app accepted 24 % more messages. At 75 000 msg/s, it accepted 121 % more.
  - With a text filter at 50 000 msg/s, it accepted 9 % more.
  - With an expanded tree at 50 000 msg/s, it accepted 19 % fewer. One of the two runs gives most of this drop. We did not find its cause.
  - Under overload, messages wait in the net queue (up to about 1.5 s). Without a filter or an expanded tree, the net queue drops the excess. With a filter or an expanded tree, the store can also drop messages.
- The store does its clean-up in smaller rounds (32 items, before 256), so one round stays in the frame budget.

### Fixed

- A TLS or WSS connection with no CA file now trusts the CA certificates of the operating system. Before, a broker with a valid public certificate (for example Let's Encrypt) showed "The server certificate is not trusted." The app loads the system CA certificates once for each run. If it finds none, the error text says so.
- A CA file now replaces the system CA certificates. The app trusts only that file. Before, the user guide said that the app trusts both.

### Known limitations

- Under heavy load, a merge can take more than the 4 ms frame budget (up to about 6 ms, and once 8.8 ms). We measured this on a software renderer. We did not measure it on a GPU.
- On macOS, "Copy diagnostics" does not name the graphics adapter.

## [0.2.0] - 2026-11-15

### Added

- MQTT 3.1.1 support. The **Protocol** setting in the connection sheet selects MQTT 3.1.1 or MQTT 5. A new connection uses MQTT 3.1.1. The command line has `--mqtt 3` (default) and `--mqtt 5`.
- MQTT 3.1.1 connections show Clean session, no properties, and plain text for CONNACK return codes and SUBACK failures. A message can be at most 1 MiB.
- Plain errors when the Protocol does not match the broker.
- MQTT 5: subscription options (No Local, Retain As Published, Retain Handling) for each subscription.
- A **Connection details** button in the status bar. It shows values from the CONNACK (MQTT 5: session present, keep alive in use, the broker limits and features, and the optional texts; MQTT 3.1.1: session present). See the user guide for the list.
- A refused connection or a DISCONNECT shows the server reference in the error text. The app does not follow it.

### Changed

- New MQTT client library: `ntex-mqtt` replaces `ms-mqtt-client`. The local patch and the vendored copy are gone ([ADR 0006](docs/adr/0006-ntex-mqtt.md)).
- Settings schema is 2. A connection saved by 0.1.x has no Protocol and loads as MQTT 5. Version 0.1.x does not load a schema 2 file: it leaves the file unchanged, uses default settings and does not save.
- The app finds a connection that does not answer in about 2 times the keep alive, plus timer and shutdown delays (0.1.x: keep alive plus 10 s).
- The connection ends with new plain texts when the broker stops reading, or stops in the middle of a packet.
- The release file is 2.2% larger than 0.1.1 (35 699 608 B against 34 943 904 B on Linux).

### Fixed

- A TLS or WSS connection with no client certificate that the broker closes during set-up now says "The broker closed the connection during set-up. If the broker needs a client certificate, add one to the connection." The broker can reset the connection and drop the TLS alert (always on Windows). Before, the text said only that the broker closed the connection.

### Known limitations

- QoS 2 is not supported.
- Keep alive 0 turns off the detection of a silent broker, unless an MQTT 5 broker sets its own keep alive.
- After a very high message rate, the app can keep more memory than at a normal rate until it exits. In a Linux test it stayed the same over repeated overloads. Version 0.1.1 does the same.
- If you go back to 0.1.x, it does not load the 0.2.0 settings file. It leaves the file unchanged, uses default settings and does not save.
- The macOS app needs macOS 15 or later.

## [0.1.1] - 2026-11-12

### Changed

- One program on every platform: `mqtt-navigator` (`mqtt-navigator.exe` on Windows). The separate launcher is gone. The app applies a staged update at its own start and rolls back a version that never opens a window.
- Windows: the exe has no console window. In a terminal, `--help` and errors still print.
- A Windows install of 0.1.0 keeps `mqtt-navigator-launcher.exe` as the shortcut target. It still works: it starts `mqtt-navigator.exe`. To remove it, uninstall the app, then install the new version.
- A development build never updates itself.
- macOS: one universal app (Apple silicon and Intel) in one `.dmg`, as `…-universal-apple-darwin`.
- Windows: the exe links the C runtime statically. It does not need the Visual C++ Redistributable.

## [0.1.0] - 2026-11-12

First version.

### Added

**Connections**
- Connection profiles with TLS (default, port 8883), WSS, TCP and WS.
- TLS certificate checks on by default. Custom CA file and client certificate (mutual TLS).
- Plain-language TLS errors. A "Not encrypted" tag for TCP and WS. An "Insecure TLS" tag when verification is off.
- Passwords and key passphrases in the system keyring. A session-only fallback with a notice.
- Clean start, session expiry, keepalive and Will message.
- Automatic reconnect with backoff, and resubscribe. Subscriptions removed while offline are also removed on a resumed session.
- Profile import and export (JSON, no secrets).
- Command line options for a session connection.

**Subscribe**
- Add and remove topic filters while connected, with QoS 0 or 1.
- The broker result for each filter, with Retry and Remove.
- A colour for each subscription, and "Show only" to filter the views.

**View**
- A newest-first Messages view and a live topic tree.
- Filters: text, subscription, All / Received / Sent.
- Pause and Follow. Row height of 1 or 2 lines.
- Details with decoders (Auto, Text, JSON, Hex, Base64, Number), MQTT 5 properties and per-topic history of 100 messages.
- Background formatting of long payloads, with Show all and Show more.

**Publish**
- Always-visible composer: Text or Hex payload, QoS 0 or 1, retain, MQTT 5 properties (content type, response topic, correlation data, message expiry, payload format, user properties), JSON format.
- Drafts and Sent history. Edit and publish, Reply, Publish to this topic, Clear retained.

**Memory and speed**
- One memory limit for all stored messages: 32 MiB to 2 GiB, default 128 MiB.
- Bounded queues, a drop counter and a limit of 1 MiB for incoming packets.
- No work while the app is idle. No telemetry.

**Appearance**
- System, Light and Dark appearance. Eight theme presets.
- Command palette (`Ctrl/Cmd+K`) with most actions.
- Saved window size, pane widths and view.

**Updates and packages**
- Signed updates from GitHub Releases. One check at start, which you can turn off.
- Rollback to the previous version when a new version does not open its window.
- Windows installer and portable zip, macOS DMG (arm64 and x64), Linux AppImage and deb.
- The app icon on every platform. Windows: the exe has the icon resource. Linux X11: the window has an icon. Linux Wayland: the `.deb` has a desktop entry and icons named after the app id. The AppImage and the bare program add a user entry and icons on the first start.
- SBOM, SHA-256 sums and build attestations for each release.

**Support**
- "Open the log folder" and "Copy diagnostics" (no secrets).
- The [user guide](docs/user-guide.md).

### Known limitations

- MQTT 5.0 only. QoS 0 and 1 only.
- No proxy support, no message export, no accessibility support.
- The Windows files have no Authenticode signature. SmartScreen warns on the first start.
- The macOS app has an ad-hoc signature, not a Developer ID. It is not notarized. The first start needs right-click, then **Open**.
- A deb install does not update itself.
- CI builds and tests Windows and macOS. A person has not yet run the Windows installer, the macOS DMG, the keyring on those systems, or the update swap.
- A person has not yet checked the UI in a real window.
- The `ms-mqtt-client` library has no limit for the packet size. The app uses a local patch.
- Software rendering is only partly tested. On Linux the app starts with the Mesa lavapipe driver. Windows WARP, virtual machines and remote desktops are not tested.

[Unreleased]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.17...HEAD
[0.2.17]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.16...v0.2.17
[0.2.16]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.15...v0.2.16
[0.2.15]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.14...v0.2.15
[0.2.14]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.13...v0.2.14
[0.2.13]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.12...v0.2.13
[0.2.12]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.11...v0.2.12
[0.2.11]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.10...v0.2.11
[0.2.10]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.9...v0.2.10
[0.2.9]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.8...v0.2.9
[0.2.8]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.7...v0.2.8
[0.2.7]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.6...v0.2.7
[0.2.6]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.5...v0.2.6
[0.2.5]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.4...v0.2.5
[0.2.4]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.3...v0.2.4
[0.2.3]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.2...v0.2.3
[0.2.2]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.1...v0.2.2
[0.2.1]: https://github.com/pauldeng/mqtt-navigator/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/pauldeng/mqtt-navigator/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/pauldeng/mqtt-navigator/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/pauldeng/mqtt-navigator/releases/tag/v0.1.0
