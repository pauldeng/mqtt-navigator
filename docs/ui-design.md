# UI and UX design

This page is the design reference for the user interface. Read [ARCHITECTURE.md](../ARCHITECTURE.md) first.

## 1. Principles

- The app has two major features: **Subscribe** and **Publish**. The layout shows these two features first.
- Keep the UI simple and professional, in a dense developer-tool style.
- Use **gpui-kit components only**. Do not use a webview or web UI. Do not depend on `gpui-webview` or `gpui-shell`.
- Use only theme tokens from `cx.theme()`. Do not put raw colour values in components.
- Each area has one primary action: Connect or Disconnect in the title bar, Publish in the composer, Save and connect in the connection sheet. The subscribe input has no button: Enter adds the filter.
- A choice shows its selected state (a toggle group, a toggle, a selected list row). Do not swap primary and ghost buttons to show a choice.
- Follow the [gpui-kit design guides](https://gpui-kit.com/docs/design-guides.md) for sizes, copy and states.
- A shortcut has one source: the key binding. Bind `secondary-<key>` (Cmd on macOS, Ctrl on Windows and Linux). Do not bind both. A menu item takes its action (`PopupMenuItem::action`), a button tooltip uses `tooltip_with_action`, and the palette and hints use `shortcut_text`. Do not type a shortcut into a label.
- All actions work from the keyboard. The one exception is pane resizing, which uses the mouse ("Reset the layout" is in the command palette).

Sources:
- the UI/UX rule packs [jakubkrehel/skills](https://github.com/jakubkrehel/skills) (MIT) and [ui-ux-pro-max](https://github.com/nextlevelbuilder/ui-ux-pro-max-skill) (MIT), without their mobile-only rules;
- the [gpui-kit documentation](https://gpui-kit.com/docs).

## 2. What we learn from other clients

| Client | Take | Avoid |
|---|---|---|
| MQTT Explorer | Connect and the tree fills at once (default `#`). Counts and an activity marker on each topic. Per-topic history. Publish starts from the selected topic. | Subscriptions are hidden in advanced settings. A tree only, with no stream of messages, so it is hard to see "what just happened". |
| MQTTX | Add and remove subscriptions live. A colour for each subscription. Click a subscription to filter the messages. A publish composer that is always visible below the messages. All / Received / Sent filter. Payload recall with arrow keys. | The chat-bubble view: tall rows, low density, poor for many topics. The topic tree is in a separate "Beta" area. Feature sprawl (scripts, agent, viewer). |
| mqtt-spy | "Show latest on new" (follow newest). Fast keyboard stepping through messages. A bounded message store. | Tabs inside tabs, many panes, separate windows for core tasks. |

None of the three has a direct "edit and publish" or "reply" action for a received message. We add both.

## 3. Layout

```
┌──────────────────────────────────────────────────────────────────────────────┐
│ ● prod-broker ▾   Connected                              ⚙   [Disconnect]   │ TitleBar
├──────────────────┬───────────────────────────────────────────────────────────┤
│ Subscriptions    │ [Messages│Tree]  🔍 Filter by topic or payload  [All ▾] ⏸ │
│ [topic/#   ][Q0▾]│ factory/line1/temp                            12:04:01.120 │
│ ● #           ⋯  │ {"v":21.4,"u":"°C","ts":1788503522623}                     │
│ ● factory/# Q1 ⋯ │ home/garage/door                       R      12:04:01.087 │
│ ✗ secret/#    ⋯  │ "closed"                                                   │
│   Not authorized │ ↑ factory/cmd                    Rejected: NotAuthorized   │
│                  │ {"cmd":"stop"}                                             │
│                  ├────────────────────────────────────────────────────────────┤
│                  │ [New message]                                              │
├──────────────────┴────────────────────────────────────────────────────────────┤
│ mqtts://broker:8883 · 1 240 msg/s                                   Details │ StatusBar
└───────────────────────────────────────────────────────────────────────────────┘
```

In a wide window (1 100 px or more), the details pane opens on the right when you select a message or a topic.

The window has one place for each job. A control shows when it can act. Rare actions are in a `⋯` menu and in the command palette.

- **Title bar:**
  - The connection menu: a button with the state dot, the name and the host and port. It truncates the address first, then the name. Below 900 px it shows the dot and the name only. A click opens a menu with the saved connections (checked = active; a "Command line" connection shows first), then "Edit "name"…", "New connection… (Ctrl/Cmd+N)" and "Manage connections…" (the sheet, section 3.1). For a "Command line" connection, the menu shows "Command line: not saved" in place of Edit. With no active connection, the button says "Choose a connection". With no connection at all, it says "Add a connection" and opens the sheet.
  - The connection state, as a dot **and** text: "Connecting…", "Connected", "Reconnecting (3)…", "Disconnected: The broker rejected the connection: this client is not authorized.".
  - The one primary action. It is "Connect" when disconnected, "Cancel" while connecting, and "Disconnect" when connected. Its tooltip names the target. During Disconnecting it says "Disconnecting…" and is off. With no active connection, it does not show.
  - A settings menu (gear icon, tooltip "Settings"). It holds: Commands… (`Ctrl/Cmd+K`), the submenus Appearance, Theme, Row height and Memory budget, Reset the layout and, after a separator, About MQTT Navigator… (the About dialog, below). The checked items are in the submenus. The top level has no checked item and does not scroll, so it fits a small window. (A scrollable gpui-kit menu scrolls to its first checked item one frame after it opens. In a small window that looked like a flicker.)
  - The filter is in the centre header. The command palette has no button of its own.
  - If you choose a different profile while disconnected or failed, the app only selects it. You then select **Connect**. If you choose a different profile while connected, connecting or reconnecting, the app asks "Disconnect from prod and connect to test? Messages from prod are removed.". It does not change the active broker silently. While scheduled jobs exist, the app asks also when it is not connected ("Switch to test?"), and the text adds "2 scheduled jobs stop.".
  - **A new connection that you save** becomes active when the state is Disconnected or Failed, no keyring read is pending, no Connect is outstanding and no scheduled job exists. Else it is only saved.
  - **Data belongs to one profile.** Switching to another profile clears the received messages, the selection, the composer and History. A disconnect or a reconnect with the **same** profile keeps them, and the list shows a marker row "Reconnected 12:05:10".
- **Left pane, Subscribe (major feature 1):**
  - One input: type a topic filter and press Enter. A small QoS select (`Q0 ▾`) is the suffix of the input. QoS 0 is the default. The filter is added with the shown QoS.
  - An invalid filter (for example `a/#/b` or an empty filter) shows an error under the input. The app does not send it.
  - A row has a status dot (the subscription colour; a red ✗ when the broker rejected it), the filter text, a `Q1` tag only for QoS 1, and an always-visible ghost `⋯` button. A row has no message count.
  - A status line shows under the row only for a problem or a change: "Subscribing…", the rejection reason (for example "Not authorized to subscribe."), or "Granted QoS 0" when the broker grants less than you asked for.
  - The `⋯` button is a `DropdownMenu` (tooltip "Subscription actions"). It is in the Tab order. It holds: Show only (checked item), QoS 0 and QoS 1 (checked items), Options… (MQTT 5 only), Retry (when rejected) and Remove. A click on the button does not toggle Show only.
  - A QoS change sends a new SUBSCRIBE. It uses the same request tracking and send-failure handling as an options change.
  - The rows are `ListItem`s on a virtual list. Each subscription gets a colour from its row position. The colours repeat after 10 rows. A message takes the colour of the **first** subscription in the list that matches its topic.
  - **Options** (MQTT 5 only; hidden for MQTT 3.1.1): the item opens a `Dialog` with two `Switch`es (No Local, Retain As Published) and a `ToggleGroup` for Retain Handling (Always, If new, Never). A change sends a new SUBSCRIBE and the row shows "Subscribing…" again. The app refuses No Local on a shared filter (`$share/...`) with a text under the input. The options are saved with the subscription. The add input has no options: add the row, then set its options.
  - **Show only**: click a subscription, or choose Show only in its menu, to show only its messages. Do it again to show all. This changes the view only. It does not unsubscribe. Remove unsubscribes.
  - A new profile starts with the subscription `#`, so messages appear at once.
    - When you add a narrower filter while `#` exists, a hint asks "Remove # to receive only your filters?" with a **Remove #** button.
    - If the broker rejects `#`, the empty state says "The broker does not allow #. Subscribe to a narrower filter."
- **Left pane, Scheduled:**
  - A section **Scheduled (N)** shows under the subscription input only while N is 1 or more. Its height is the header and the rows, at most 40% of the pane height (the window without the title bar and the status bar). It scrolls above that. The subscriptions keep the rest.
  - The header has one ghost button: **Pause all** while a job is Running or Waiting, else **Resume all** while a job is Paused, else none.
  - A row has the subscription row look: a status dot (green: Running; grey: Paused or Waiting; red: Stopped; none: Finished), the topic, a `Q1` tag for QoS 1, a warning tag "No properties" while the connection is MQTT 3.1.1 and the message has MQTT 5 properties (the tooltip says "MQTT 3.1.1: properties are not sent."), and an always-visible ghost `⋯` button. Line 2 is the schedule and the state, for example "Every 5 s · 42 sent · next 12:04:35", "next Tue 1 Dec 09:00:00 · 42 sent · Cron 0 0 9 * * MON-FRI" (a Cron job shows its next time first, because the row is narrow; the tooltip has the full line), "Waiting: the clock went back · 42 sent", "Paused · 42 sent", "Waiting for connection · 42 sent", "Stopped: The broker rejected the message: NotAuthorized" (red) or "Finished: 100 sent". Rejected, unknown and skipped counts show when they are above 0. The tooltip shows the state and the message (QoS, retain, size and the first 200 characters of the payload).
  - The `⋯` menu holds: **Pause**, **Resume** or **Restart** (Finished: the count starts again), **Run now** (off unless connected, and for a Stopped or Finished job), **Open in composer**, **Change schedule…** and **Remove** (after a separator, in the danger colour).
  - The counts and the next times redraw at most once a second. A change of a state redraws at once.
- **Centre pane, received and sent messages:**
  - One header row: the switch "Messages | Tree", the filter input, the **Retained** toggle, the direction menu (Messages only), **Pause** (an icon button with the tooltip and name "Pause" or "Resume") and **Message actions** (a ghost **⋯** `Button` with the tooltip "Message actions" and a `DropdownMenu`).
  - **Messages is the default**, because a newest-first stream answers "what is happening now". The app remembers the last choice.
  - **Messages**:
    - Each message has two lines. Line 1: the topic, `R` only if retained, and the time (right-aligned, muted). Line 2: the payload preview in the monospace font (muted).
    - QoS and size show in the details pane. The subscription colour is a 2 px left edge, and only when there is more than one subscription.
    - The order is always chronological, newest first. There is no sorting.
    - A sent message has the arrow-up marker. It shows its result only when the result is not routine: "Sending…", "Rejected: <reason>", "Timed out" or "Connection closed". "Sent" and "Acknowledged" show in the details and in the composer result line.
    - The **direction menu** is a small `All ▾` button after the filter input. It has the checked items All, Received and Sent. A choice other than All also shows as a filter chip with a clear button.
  - **Retained**: `R` marks a retained message (Messages) and a topic with a retained message at the broker (Tree, after the name; a parent has no mark for its subtopics). The **Retained** `Toggle` after the filter input filters both views. It has a border, and a check mark when it is on. Its label is `R` in the Tree header when the centre pane is narrower than 460 px. The mark in the Tree is muted. Its tooltip says that the broker keeps a retained message, and that the value of the row is the latest message. Pause freezes the marks. One timer ends the mark of an expired message while the Tree shows.
  - **Tree**: the live topic tree. The default order is new topics at the top. The **Sort** button (Lucide `arrow-down-up`, name "Sort topics") after the filter opens a menu of 6 choices: New topics at the top, New topics at the bottom, Name A to Z, Name Z to A, Recently updated first, Recently updated last. For the two recency sorts the menu has a separator and a **Reorder** submenu: Instant, 1 s, 2 s (default), 3 s, 5 s. The check of the current value is an icon of our own (as in **Fresh topics**), and the submenu is absent for the other sorts. A recency sort changes the rows in steps, never between steps, and never while the user works with the tree (a mouse button down on the tree or its scroll bar, 1 s after a key, a click or a scroll, or the details sheet open in a narrow window). Only the current choice has a check. While paused, a choice waits for Resume and shows "(at Resume)". The Messages header wraps. The Tree header stays on one line, so the details pane that opens at the right does not move the rows: the filter shrinks to 40 px, and the "Paused · N new" text shrinks and ends with an ellipsis. Each parent row has a chevron button (not a Tab stop, with the tooltip and name "Expand" or "Collapse"): one click toggles the row. The menu returns the focus to the button on Escape. The tree keeps the top visible topic at its pixel place when a topic comes in above it (the scroll anchor). At the top of the list there is no anchor, so a new topic shows there. A leaf shows its last value inline. A branch shows muted counts. A row is **fresh** for X seconds after a message on its topic or on a topic below it (X: Off, 1, 2, 5, 10, 20, 30, 60 or 120 s; default 20 s; settings menu **Fresh topics** and the palette). The name, the message count and the chevron use the fresh colour. The topic count and the preview stay muted. Fresh changes the colour only, never the weight, the size or the width. A selected row and a hovered row show the fresh colour too. The hover style changes the background only. One fresh colour works on the normal and on the hover surface.
  - **Selection** keeps a message ID, not only a topic:
    - The selected message stays visible in the details even if the store evicts it, until you select another one. Then the details show "Removed from the message list (memory limit)."
    - When you change views, the tree selects that message's topic. The list selects that message if its row still exists. If not, the list selects nothing.
  - **Follow and Pause:**
    - Follow has no toggle. It is on when the list opens. Scrolling away from the top, or selecting a row, turns it off. Then a "Jump to newest (N)" button shows over the top of the list. N counts the messages that arrived after Follow went off.
    - "Jump to newest" scrolls to the top, keeps the selection and turns Follow on again.
    - Pause freezes the view. The details pane (Value, time, History) and the tree counts and previews stay as they were at Pause, also after an expand. Ingest continues inside the memory budget, and Resume shows the new values. The header shows "Paused · 1 240 new". "Jump to newest" does not show while paused. Resume returns to the Follow state from before the pause, unless the user cleared the messages meanwhile (Clear turns Follow on).
    - If the budget removed messages while paused, a marker row says "Older messages were removed (memory limit)".
  - **Clear and Delete:** **Clear** acts on this app only. **Delete** acts on the broker (retained messages). Use the same verb everywhere.
  - **Message actions** menu: **Clear local messages…** (off when there is nothing to clear). While connected: a separator, the label **Broker**, and then **Delete retained below "<topic>"…** (danger) if the selected topic has topics below it in the live tree, else the label **Select a parent topic**. While a delete runs, the item is off and reads **Delete in progress**. The topic is middle-truncated to about 36 characters.
  - **Clear local messages…** asks first (a danger dialog): "Clear local messages? This removes the message list, the topic tree and the topic History in this window. Subscriptions and the composer stay. The broker keeps its retained messages." The buttons are **Cancel** (it has the focus) and **Clear local**. It removes the rows, the topics, the selection and the details, the markers and the dropped count on screen. It keeps the connection, the subscriptions, the filters, Pause (the paused view is empty at once), the composer, Drafts and Sent, and the message rate. The menu item and the palette entry **Messages: Clear local…** are off when there is nothing to clear: no row, no topic and no dropped count.
  - **Delete retained below** asks first (a danger alert dialog): the title gives the count and the topic, the body says that only known topics are included, then the first 5 topics and "and N more". The buttons are **Cancel** (focus) and **Delete from broker**. Details: [plan](plans/2026-12-26-clear-retained-below.md).
  - While the delete runs, the status bar shows "Deleting retained 3200 / 12345" and a small **Cancel** button, before the message rate. After **Cancel** it shows "Cancelling" with no button. One notification gives the result. The delete adds no rows to the list.
  - **Filters** (section 3.2) show as `Tag`s only when active (Show only, direction), each with a clear button. The **Retained** toggle shows its own state, so it has no tag. The command palette and the empty state have **Clear filters**. The text filter shows in its own input.
- **Bottom of the centre pane, Publish (major feature 2):**
  - The composer is **closed** by default. Then the bottom of the centre pane shows one text button, **New message** (`Ctrl/Cmd+Shift+N`). This is the only New message button.
  - Closing keeps the editors and the draft. Opening restores them. Closing does not move the draft into History.
  - Edit and publish, Reply, Publish to this topic and a History recall open the composer too. The palette entry "Publish" opens a closed composer first. It does not send a draft that you cannot see.
  - The open composer has the topic, the payload, and one row: payload mode `Text | Hex | JSON` (always visible, because it changes the bytes that are sent), QoS `0 | 1`, Retain, a `⋯` menu and **Publish** (`Ctrl/Cmd+Enter`). JSON sends the text as is. It checks the text in the background: valid JSON gets tree-sitter highlighting ([ADR 0007](adr/0007-json-highlighting.md)), invalid JSON a warning line with a warning icon, in the normal text colour, and an underline (diagnostic, severity Warning) on one character at the place of the error. The message shows on pointer hover. The warning does not block Publish. An empty payload with Retain on shows "The payload is empty. Publish deletes the retained message from the broker." with a warning icon, in the normal text colour, on its own line above the result. It does not block Publish.
  - The `⋯` menu holds: Beautify JSON, Minify JSON, Convert to Base64, Convert to Base64URL, Schedule…, History… and Properties (MQTT 5).
  - **Schedule…** (also the palette entry "Publish: Schedule…", only while the composer is open) opens a dialog. It shows a summary of the message (topic, QoS, retain, size, properties), **Publish every** (a number and a unit select: ms, s, min, h; 5 s at first; from 100 ms to 24 h), **Stop after** N messages (empty: never) and the switch **Publish once now** (on at first for Every and off for Cron; off and disabled while not connected). A segmented tab bar **Every** | **Cron** chooses the kind. The dialog focuses **Publish every** for a new job and for an Every job. For a Cron job it focuses the **Second** field, not the **Start from** list (the app sets this focus). **Start** and **Cancel** give the focus back to the control that had it. A choice in the **⋯** menu of a job row moves the focus to the Scheduled section, and the dialog of **Change schedule…** gives it back there. The dialog is 640 px wide (`Dialog::w`), 40 px from the top (the top stays when the content grows). The body scrolls and the footer (**Cancel**, **Start**) stays. An interval under 100 ms shows "The minimum is 100 ms (10 messages a second).". An interval under 1 s shows "Fast schedule: the message list fills quickly.". **Start** (Enter) and **Cancel** (`Esc`). A message that fails the publish checks shows its error in the footer of the dialog, above the buttons, so it stays in view when the body scrolls. **Start** works while disconnected: the job waits. **Change schedule…** opens the same dialog with the values of the job and the button **Save**. A visible ✕ button at the end of the topic row closes the composer (also `Esc`). A menu item that is a state uses a checked item.
  - **One close operation** serves the Close item, `Esc` and the palette. It moves the focus to the message list, so the focus never stays on a removed control.
  - The composer stays open after Publish. The last result shows under the payload ("Acknowledged", "Rejected: …"). Show long results on a maximum of three lines.
  - A "Properties (N)" tag shows next to the topic when any property is present. The count includes present-but-empty properties ("Send empty"). A click on the tag opens the section.
  - **Properties** (MQTT 5) shows only the fields that are present, and an "Add property ▾" menu for the others: payload format (UTF-8), content type, response topic, correlation data, message expiry and user property. A field that you add stays visible while it is empty, because "present" is a state separate from the text. A History recall or a Reply opens Properties when it fills a field.
  - The maximum height of the composer is 55% of the window height. If that is less than 17.5 rem, the maximum is 17.5 rem, so that the fixed rows keep their room at a large zoom. At the end, the composer takes at most 80% of the window. The Properties fields scroll as one block inside it. The topic, the payload and the action row (mode, QoS, Retain, Publish) always stay in view, and the message list keeps the rest of the height. A centre pane narrower than 560 design pixels puts the label of a property above its field.
  - Payload mode is **Text**, **Hex** or **JSON**. A Hex payload is sent as raw bytes. JSON sends the text as is, with a validity check and highlighting. Beautify and Minify work in Text and JSON mode.
  - The **History** menu has two groups: **Drafts** (the last 5 replaced drafts) and **Sent** (the last 20 publishes of this session). Choose one to fill the composer. Nothing is saved to disk.
  - **Every** replacement of the composer content first saves the current draft to Drafts, if it has content and was not sent. This includes History recall, Edit and publish, Reply, and Publish to this topic.
  - The topic and the property texts are single-line inputs. A text with a line break shows escaped (`\n`) with the note "This topic has line breaks; they are kept.". The composer keeps the exact text until you edit that field.
  - Content type, correlation data and each user property have **Send empty**: a property that is present but empty stays present in Edit and publish and in the sent message.
  - **Beautify JSON** and **Minify JSON** work up to 1 MiB of payload and 2 MiB of result, and it saves the old draft first. The Text/Hex switch saves the old draft, too.
  - **Convert to Base64** and **Convert to Base64URL** (in the `⋯` menu and the command palette) encode the bytes that Publish would send now. They put the text in the payload box, switch to Text mode and move the focus to the payload box. They are off when the payload has no bytes or the Hex text is not valid. They work up to 256 KiB. Base64 has padding. Base64URL has none. The old draft is saved first.
  - While disconnected, Publish is disabled and the composer shows "Connect to a broker first." when it has no result to show. The result of the last publish stays on screen.
- **Right pane, details of the selected message or topic:**
  - **Wide window (1 100 px or more):** the pane opens when you select a message or a topic, with the mouse or the keyboard. Its close button closes it. It stays closed until the next selection, or until you open it from the command palette ("Details: Open").
  - **Narrow window:** a click opens the details as a right-side sheet. Keyboard selection keeps the focus in the list, and `Enter` opens the sheet for the selected row. Closing the sheet returns the focus to the list.
  - Header: the full topic as selectable text, and a `⋯` menu. There is no breadcrumb.
  - The header shows a muted "Topic" caption before the full topic.
  - Tabs: **Message** and **History**.
  - The Message tab shows the payload (pretty JSON, wrap on) and one muted line under it: QoS · retained · size · arrival time. MQTT 5 properties show in a "Properties" section under that line. It is collapsed by default.
  - **History:** choosing a row shows that message in the Message tab and moves the focus to the Message tab. The Message tab then shows "Earlier message from 12:03:58" and a **Show latest** button. The button returns to the selected message or to the latest value of the topic.
  - **Broker statistics:** the pane can show a summary of the Mosquitto `$SYS` values instead of a topic. The command palette ("Broker: Show statistics", only while connected) and the link "Show broker statistics" next to the **Connection details** heading in the Details popover start it. The header shows "Broker statistics" and the close button (no tabs, no `⋯` menu). Below it is one scrollable column of label and value rows, right-aligned, and one muted line "Last received hh:mm:ss". The header stays in view while the rows scroll. States: "No broker statistics to show.", the reason of a failed `$SYS/#` row with "Select Retry in the subscription menu.", "Resume to see broker statistics." while paused, and the tag "Disconnected" with the rows. A new selection, the close button or the removal of the `$SYS/#` row ends the summary. In a narrow window the summary uses the sheet with the same title, close and focus rules. See [the plan](plans/2026-12-15-broker-statistics.md).
  - **Edit and publish** is the one visible action button. It fills the composer. **No action sends.** The old composer content goes to Drafts, so you can get it back. After the action, focus moves to the composer payload. In a narrow window, the details sheet closes first.
    - **Edit and publish** fills topic, payload bytes, QoS, retain and properties from the message.
      - A payload that is not valid UTF-8 opens in Hex mode with the exact bytes.
      - The action is disabled when the full payload is not stored (truncated or evicted). The reason shows next to it: "The full payload is not stored."
      - The composer never takes a formatted view (pretty JSON, Hex, Base64) as the payload text.
  - The `⋯` menu holds: Copy topic, Copy payload, Publish to this topic, Reply (only with a Response Topic), Decoder, Wrap, Expand and Delete retained message… (last, after a separator, with confirmation).
    - **Publish to this topic** sets the topic only and keeps the payload. It is available for a topic and for a message. It does not need a stored payload: a branch of the tree and a topic with an evicted value work too.
    - **Reply** sets the topic to the response topic and copies the correlation data. The payload is empty, Retain is off, and the other properties are empty.
  - **Delete retained message** shows only for a topic that has a retained message. The store tracks the broker state for each topic: a retained message with a payload sets it, a retained message with an empty payload or our own acknowledged delete ends it, and the Message Expiry Interval of the retained message ends it. A message without the Retain flag changes nothing.
- **Status bar:**
  - Always: the broker URL, msg/s and the **Details** button. The Details button also shows when you are not connected.
  - While a job is Running or Waiting: a ghost button with a timer icon and "N scheduled". A click moves the focus to the Scheduled section.
  - Only when it applies: a `Tag::warning()` "Not encrypted" (TCP and WS) or "Insecure TLS" (TLS verification off); drops above 0 (red, with text); memory above 80% of the budget; "Reconnect to apply your changes" with its **Reconnect** button.
  - The **Logs** button shows only while the connection has a log. Its label is "N logging", "Logs", "Logs: N problem" or "Log queue nearly full" (a warning icon and text). It opens the **Logs** `Popover`: one row for each log (a `Switch`, the file path, a state line, a **⋯** `PopupMenu`), and the footer **Add log…** and **Turn all off**. A failed log turns off and shows a notification with the filter and the error.
  - The **Details** `Popover` shows: Connection details (only while connected, see the user guide) with the link **Show broker statistics** next to its heading, topics, memory used against the budget with the budget control, and drops.
  - While the view is paused, marker rows show the removed rows. When it is not paused, the status bar shows "N rows removed (memory limit)" while that count is above 0. This count is separate from the dropped incoming messages.
- **Panes:** the three panes (subscriptions, centre, details) are resizable. Each side pane has a least and a most width in rem, and the centre keeps at least 22.5 rem. The app saves the two side widths (`ui.pane_widths`) and clamps them when it loads them. "Expand" widens the details pane. The expanded width is not saved. "Reset the layout" restores the default widths (16.25 rem and 22.5 rem).

### 3.1 Connection sheet

- **Basic:** name, host, port, transport (TLS, WSS, TCP, WS), **Protocol**, and username / password.
- **TLS is on by default.** A new profile uses transport TLS on port 8883. The default ports are TLS 8883, WSS 443, TCP 1883 and WS 80. When you change the transport, the port changes too, but only if it is still the default of the old transport.
- To turn TLS off, select TCP or WS. The sheet then shows a warning: "Not encrypted. Passwords and messages are sent in clear text."
- **TLS** (TLS and WSS only): verify the server certificate (on), CA file, and a collapsed "Client certificate" section (certificate, key, key passphrase).
- **Advanced** (collapsed): client ID (generated; edit it here), WebSocket path, clean start (MQTT 3.1.1: clean session), session expiry (MQTT 5), keepalive, Will message (will delay: MQTT 5).
- The saved connections are `ListItem` rows. The row of the draft is selected. "New connection" is the last row.
- The sheet title names the action: "New connection" or "Edit lab". It follows the draft.
- Buttons: **Save and connect** (primary), **Save**, **Cancel**. A button that opens a dialog ends with "…" (for example "Delete connection…"). A dialog has **Cancel** and a verb ("Discard changes", "Switch connection"). Validation runs when you press a button. A validation error in a collapsed section opens that section first, then moves the focus to the field.
- There is no separate "Test connection" button. "Save and connect" is the test, a connection failure shows in the title bar, and a validation error shows in the sheet.
- **Export…** and the **Import** menu are at the left of the footer. The menu has **Import Navigator connections…** and **Import from MQTT Explorer…**.
  - MQTT Explorer: the app looks only at the known places of its `settings.json`, in the background. If it finds the file, a dialog shows the path, with **Cancel** (focus), **Choose file…** and **Import**. Else the file picker opens. Passwords and certificate files are not imported.
  - A success notification says what the user must do next. It stays until the user closes it when it names certificate files or skipped connections.
  - A sheet with no unsaved change then shows the first imported connection that has a user name, with the focus in the password field. Until the user saves a password, the field of an imported connection says "Type the password" and there is no **Remove the saved password** box. The app keeps this state only until it closes.

### 3.2 Filter scope

| Filter | Messages view | Tree view |
|---|---|---|
| Text filter (`Ctrl/Cmd+F`) | Topic, or text in the first 1 KiB of the payload. The placeholder says so. | Topic path only. Matches keep their parents visible. |
| Show only (a subscription) | Messages that match the subscription | Topics that match the subscription |
| Retained (the toggle) | Messages with the retain flag | Topics with a retained message at the broker, and their parents |
| All / Received / Sent | Yes | Not shown |

### 3.3 Long and short payloads

Payloads are often long (400 characters or more, often JSON). Some are a single number.

- **Rows have a fixed height.** The virtual list renders only visible rows, and it needs one row height. Rows do not expand in place. The details pane shows the full payload. Heights are in rem and the view reads them from `window.rem_size()` in each frame, so they follow the zoom: 30 px (1 line) and 44 px (2 lines) at the default 16 px rem.
- **Messages view, two lines (default):**
  - Line 1: topic, `R` only if retained, and the time (right-aligned, muted).
  - Line 2: the payload preview, in the monospace font, across the **full** row width. A short payload shows completely. A long payload shows its start and ends with "…".
- **Row height option:** "1 line" or "2 lines". It is in the settings menu and in the command palette. The app remembers it. With 1 line, the preview follows the topic.
- **Preview text:**
  - Line breaks and indentation collapse to one space, so JSON reads as `{"v":21.4,"u":"°C","ts":…}`.
  - Control characters show as `·`. A payload that is not valid UTF-8 shows as `bin 7b 22 76 …`.
  - Truncation never cuts a character in half (grapheme-safe).
  - The app builds the preview only for visible rows, from the first 512 bytes. There is no work for each arriving message.
- **Tree view:** one line for each row. A leaf shows a short preview of the last value. A branch shows muted counts.
- **Details pane, Message tab:**
  - The full payload. JSON is pretty-printed and has JSON highlighting (tree-sitter, [ADR 0007](adr/0007-json-highlighting.md)): only the successful output of the JSON decoder gets colours. Other decoders, a JSON error and the plain-text start of a payload over the limit get no colours. The language changes together with the new text. Lines wrap by default, and the **Wrap** toggle turns wrapping off. Long topics and tokens wrap and do not overflow.
  - **Expand** widens the details pane over the message list. **Restore** returns it to its size.
  - A payload larger than 256 KiB shows its first 256 KiB and **Show all (1.2 MiB)**. Formatting runs in the background (see ARCHITECTURE.md, "Responsive UI").
  - The editor takes a bounded chunk of the formatted text in one step, because setting and laying out text runs on the UI thread. Longer text shows its first chunk and **Show more (+N KiB)**. Each click adds the next chunk. **Copy** copies all of the formatted text, but only when the finished render belongs to the selection. While the render runs, Copy is off.
  - The details `⋯` menu and the command palette have these actions: Decoder (also Number), Number type, Number byte order, Wrap, Show all, Show more. Each one shows only when it can work.
- **Tooltip:** hovering a row shows the first 20 lines of the payload. This is only a shortcut. Selecting the row gives the same content in the details pane.

## 4. Component map

This table lists what the app uses now.

| UI part | gpui-kit component |
|---|---|
| Window and overlays | `gpui_kit::open_window` with `TitleBar::window_options()`. `Root` hosts dialogs, sheets, toasts, menus. |
| Title bar | `TitleBar` with `Button` + `dropdown_menu` and `dropdown_caret` (connection menu; rows are `PopupMenuItem::element` with `checked`), `Button` (settings menu, connect) |
| Settings menu | `Button::dropdown_menu` with a `PopupMenu`: Commands…, submenus (`PopupMenu::submenu`) Appearance, Theme, Row height and Memory budget with checked items, Reset the layout, About MQTT Navigator… |
| About dialog | `window.open_dialog`, 420 px wide (`Dialog::w`). Header: the app icon (`img`, 64 px), name, version. No description line: the dialog fits the smallest window without scrolling. Links are `Button::link()`, so they are Tab stops (the `Link` component has no keyboard support). Rows for System, Graphics and Display scale. Footer: **Copy diagnostics** and **Close**. The focus starts on Close. A focused link has a border in the foreground colour (the theme ring is under 3:1). The body has the `DialogBody` key context: Tab moves, Enter activates, Esc closes. It shows nothing private. The adapter text is read once, on the first use of About or Copy diagnostics. |
| Three panes | `h_resizable` with `resizable_panel().size(saved).size_range(..)`. The side panels are `.fixed()`. We save the widths in `on_resize`. |
| Subscriptions list | `ListItem` rows (selected state = "Show only") in a `uniform_list`; a colour dot (`div` with a theme `chart_1`…`chart_5` colour); `Tag` (QoS 1); ghost `Button` with `dropdown_menu` and a `PopupMenu` (row actions); `Input` with `InputEvent::PressEnter` and a QoS `Select` as suffix; `Dialog` with `Switch` and `ToggleGroup` for the options (MQTT 5) |
| Messages / Tree switch | `TabBar::segmented()` |
| Direction menu | `Button::dropdown_menu` with checked `PopupMenuItem`s |
| Jump to newest (N) | `Button` over the top of the list |
| Filter chips, status warnings | `Tag`, `Tag::warning()` |
| Topic tree | Our own flat rows on `uniform_list` (chevron icons from `IconName`). gpui-kit `Tree` rebuilds all entries on each change, which is too slow for 100k topics. |
| Message list | Our own rows on `uniform_list`: one fixed row height for 1-line or 2-line rows, so the scroll anchor stays exact. |
| Detail tabs (Message, History) | `TabBar::underline()`. We switch the content ourselves. History rows are `ListItem`s. The header has a `⋯` `dropdown_menu`. |
| Publish composer | `v_flex` at the bottom of the centre pane. closed: one text `Button` (New message). Open: `Input` (topic), `Editor` (payload), `TabBar::segmented()` (Text / Hex), `ToggleGroup` (QoS), `Switch` (Retain), `Button` with `dropdown_menu` (the `⋯` menu), `Tag` (Properties (N)), `Button::primary()` (Send). |
| Narrow window details | `open_sheet_at(Placement::Right, ..)` below 1 100 px |
| Decoder choice | `Select` |
| Payload view and Publish editor | `Editor`. Without the `tree-sitter` feature, the editor shows plain text. |
| MQTT 5 properties (view) | `DescriptionList` in a `Collapsible` |
| MQTT 5 properties (edit) | Only the present fields, and an "Add property" `dropdown_menu`. User properties are rows of two `Input`s and a remove `Button`. gpui-kit has no key-value editor. |
| Retain, verify TLS | `Switch` |
| Connection editor | `open_sheet_at(Placement::Right, ..)` with `v_form` and `field`; `ListItem` rows for the saved connections |
| Certificate files | GPUI `cx.prompt_for_paths(..)` (native file dialog). The path is read off the UI thread. |
| Confirm (clear local messages, delete retained, delete retained below, delete profile, switch, discard, remove all scheduled jobs) | `open_alert_dialog` and `open_dialog` |
| Schedule dialog | `open_dialog` with a segmented `TabBar`, `Input`s, `Select`s and a `Switch`; the footer is its own view |
| Messages to the user | `push_notification`. Errors stay until the user closes them. |
| Command palette | `Command` in `open_dialog` |
| Empty states | `Empty` with `EmptyHeader`, `EmptyTitle`, `EmptyDescription` and `EmptyContent` |
| Status bar | `StatusBar` with `.left()` and `.right()`; `Popover` with a ghost `Button` trigger (Details, Logs) |
| Log dialog | `open_dialog` with `Input`s (filter, folder, file name), **Browse…**, 7 `Checkbox`es and one example line. Keys follow the Schedule dialog |
| Icons | Lucide icons from `gpui_kit::assets::Assets`, and the few extra icons that the app embeds with `icon_assets!` (`main.rs`). Use one icon set only. Use icons, not text glyphs (chevrons, arrows, check marks). |

The **Cron** tab (the beginner builder), from top to bottom:

- **Start from**: a `Select` with 7 common patterns and **Custom**. A choice fills the six fields. It never starts a job. When you change a field, the select shows the preset that the fields make now, or **Custom**.
- Six labelled field inputs in one row: Second, Minute, Hour, Day of month, Month and Day of week. Each has its range under the label. They are the only editor. The row wraps at a narrow width. A field with an error has a red border and its error under it. A field takes at most 100 characters.
- Help for the field that has the focus. It stays for the last field after the focus leaves. It has one line for each form (`*`, one value, a range, a list, a step, and the special forms of that field), each with an example that is valid there. Before a field gets the focus, a hint says "Click a field to see what you can type in it.".
- A note "The job runs when the day of month OR the day of week matches." shows whenever both day fields are set (not `*` or `?`).
- **Expression**: the six fields joined by spaces (read-only). **Copy** is on only when all fields pass. **Paste** reads the clipboard text. Any white space separates the fields. A text of 5 fields sets the second to 0. The aliases `@hourly`, `@daily`, `@weekly`, `@monthly`, `@yearly` and `@annually` fill the fields. Another number of fields shows "Use 6 fields (or 5 without seconds)." and changes nothing.
- **Next 5 times** in local time, with the time zone name above them: "Mon 30 Nov 2026 09:00:00 · in 14 h 2 min". Each edit dims the list at once. **Start** and Enter stay off until the list for the current fields comes (300 ms after the last edit). A pattern with no time shows "This pattern never runs (no time found in the next years).". While the dialog is open, it works out the list again when the first time passes, and at least every 60 s. **Start** and Enter also stay off when the wall clock stepped by more than 2 s since the list came, until the next list.

Not used yet: `Spinner`, `Button::loading`, `Popover` with `TextView` (update notes), `Kbd`.

## 5. Theme

- Light and dark come from theme files. The app bundles eight theme families (JSON files in `assets/themes/`) and the gpui-kit default. "Joe" is our own theme. The other seven come from gpui-kit (notices in [THIRD-PARTY-NOTICES.md](../THIRD-PARTY-NOTICES.md)).
- A **preset** pairs one light and one dark theme:

  | Preset | Light | Dark |
  |---|---|---|
  | Default (default) | Default Light | Default Dark |
  | Catppuccin | Catppuccin Latte | Catppuccin Mocha |
  | Solarized | Solarized Light | Solarized Dark |
  | Everforest | Everforest Light | Everforest Dark |
  | Flexoki | Flexoki Light | Flexoki Dark |
  | Mellifluous | Mellifluous Light | Mellifluous Dark |
  | macOS Classic | macOS Classic Light | macOS Classic Dark |
  | Tokyo Night | Default Light | Tokyo Night |
  | Joe | Joe Light | Joe Dark |

- **Joe** has warm neutral surfaces and one orange accent. The orange is for the main button, the selection, the focus and the caret. It never shows a status: warnings are yellow, errors are a cool red and links are blue. Text on orange is near-black, because white has a contrast of only 2.5:1. Many tokens are set because their gpui-kit fallback is weak with this accent. The unit test `joe_is_readable_in_both_modes` checks the contrast.
- Setting "Appearance": **System** (default), Light, Dark. The settings menu of the title bar has two submenus, "Appearance" and "Theme". The command palette has "Appearance: …" and "Theme: …" entries. The app saves `ui.theme_mode` and `ui.theme_preset`. An unknown preset id means "default".
- The app applies the saved preset before the first window opens, so the first frame has the right colours. After each change it sets the font size, the font families and the caret blink again, because a theme change resets them.
- System mode follows the OS. Use `cx.observe_window_appearance` and `Theme::sync_system_appearance`. This is an event; there is no polling.
- The **fresh topic** colour comes from the theme `green`. The app derives it once for each theme and each of 3 row states: unselected (one colour that works on both the tree background and the hover colour over it), selected with the list focus and selected without it. GPUI can lay out text with the old hover state, so the unselected row has no separate hover colour. It starts from the OKLCH hue of the theme `green`. A hue outside 135 to 150 degrees (an olive green) moves to the nearest end of that range, so the colour is true green. It changes the lightness, and the chroma is the largest that fits in sRGB (at most 0.15 or the chroma of `green`, if that is more). It tries both directions and takes the smaller change. The result has a contrast of at least 4.5:1 on each surface of its state and an OKLab distance of at least 0.15 from the ordinary text colour of that state. A unit test checks all presets, both modes and all 3 states, and a chroma of at least 0.10 (one documented exception).
- Status colours use the semantic tokens `success`, `warning`, `danger`, `info`. Each status also has an icon or text.
- Test contrast in both themes on the real surface. Text needs 4.5:1. Icons, borders and focus rings need 3:1.
- Do not reuse a light-theme value in the dark theme.
- The check mark of a scrollable menu uses an icon, not the `checked` flag. The `checked` flag makes the menu scroll to the item one frame after it opens, and the menu jumps. The settings submenu **Fresh topics** uses the icon.

## 6. Typography and size

- UI text: the system UI font (gpui-kit default). Payloads, topics, timestamps, counts and sizes: the monospace theme font. No fonts are bundled.
- Right-align numbers. Use the monospace font for numbers, so the columns do not move.
- Use the gpui type scale: `text_sm` for body text and `text_xs` for secondary text. Do not set font sizes in pixels. Use weight 400 and 500 only.
- Layout uses rem, not pixels. The theme `font_size` is the base rem and the app zoom. The helper `ui(px) -> Rems` (`rems(px / 16.0)`) turns a design pixel at the default 16 px rem into rems. Pixels are only for hairlines (1 px borders) and the minimum window size.
- List row heights come from `window.rem_size()` in each frame, so the virtual lists follow the zoom.
- Payloads and topics are selectable and can be copied.
- Copy: sentence case for labels and section titles. A button or menu item that opens a dialog or sheet ends with "…". A confirm dialog has "Cancel" and a verb. The dialog focuses its first control, "Cancel". Enter does what the focused button does, so Enter on a new question cancels. To confirm, press Tab and then Enter. In a dialog that the app builds (Delete retained message, Schedule, Log to file, Options), Enter submits only from a text input: `dialog_body` in `ui.rs` keeps Enter from the dialog confirm of gpui-kit, and an input submits on its own `PressEnter`. On any other control Enter does what that control does. The focus rule in `Navigator::render`: when the control that has the focus is not in the frame, or is behind an open sheet, the open sheet takes it (the name field of the connection sheet, the pane of the details sheet), else the window root. Known limit: two dialogs in a row within 250 ms (for example Clear local, then Change schedule…) can give the focus back to the control of the first dialog (the restore of gpui-kit). Tab and then Esc before the next frame, right after Delete connection, can still leave the focus behind the sheet. A destructive menu item (**Remove** of a subscription or a scheduled job, **Delete retained message…**) uses the danger colour. A dialog that a `⋯` menu opens gives the focus back to the place where the menu returns it: the `⋯` button of the details pane (**Delete retained message…**), the header `⋯` button (**Clear local messages…**, **Delete retained below…**), the subscription list (**Options…**) or the Scheduled section (**Change schedule…**). Keep tooltips for icon-only buttons, and for shortcuts and disabled reasons. Rows use the default arrow cursor.

## 7. States

Every view designs these states: empty, loading, error with a recovery action, disconnected, disabled with a reason, success.

| Where | Empty-state text | Action |
|---|---|---|
| No connection exists | "Add a broker to start" | "New connection…" (primary), "Connect to localhost:1883 (not encrypted)" |
| Connections exist, none active | "Choose a connection" and "Your connections are in this menu." | "Choose a connection ▾" (a menu button with the rows of the title bar menu), "New connection…" |
| Connected, no subscriptions | "Subscribe to a topic filter to see messages." | Focus the subscribe input |
| Connecting, reconnecting | "Connecting to mqtts://broker:8883…" | "Cancel" |
| Broker rejected `#` | "The broker does not allow #. Subscribe to a narrower filter." | Focus the subscribe input |
| Subscribed, no messages yet | "No messages yet" and "Messages show here when the broker sends them." | — |
| Active, disconnected | The connection card: the name, then "mqtt://host:port · MQTT 3.1.1 · Not encrypted" | "Connect" (primary), "Edit connection…" |
| Failed | The card, then the reason | "Try again" (primary), "Edit connection…" |
| Disconnecting | "Disconnecting from lab…" | — |
| Failed, messages on screen | A banner above the list: "lab: reason" | "Try again", "Edit connection…", close (×). A new connect shows it again. |
| Filters have no match | "No messages match the filters" (Tree: "No topics match the filters") | "Clear filters" |
| No selection | "Select a topic with a message." | — |

- An error states the cause and the next step. Example: "The server certificate expired on 2026-03-01. Renew it, or turn off verification."
- A publish result is short: "Sent" (QoS 0), "Acknowledged" (QoS 1), "Rejected: NotAuthorized" (the reason name of the broker, and its reason string if it sent one).

## 8. Keyboard

Rules, in this order:

1. An open layer (menu, popover, dialog, sheet, palette) gets `Esc` first, and `Esc` closes it. In the palette, `Esc` first clears the search text.
2. The focused control keeps `Esc` when it has a use: the filter clears its text, and the payload editor keeps its keys.
3. Else `Esc` closes the area that has the focus: the composer (the draft stays) or the details pane. The focus moves to the message list.
4. App shortcuts always use a modifier key, so they do not take text input.

Key bindings are scoped to each area (`KeyBinding` with a context). There is no global close handler.

Other rules:

- `Tab` always moves focus, also in the payload editor. To indent JSON, use **Beautify JSON** in the composer.
- `Ctrl/Cmd+F` always focuses the app filter. The payload editor has no separate find.

| Keys | Action |
|---|---|
| `Ctrl/Cmd+K` | Command palette (most actions are also here) |
| `Ctrl/Cmd+F` | Focus the filter |
| `Esc` (in the filter) | Clear the filter |
| `Esc` (elsewhere) | Close the top layer (menu, popover, dialog, sheet), else the composer or the details pane |
| `Ctrl/Cmd+Shift+N` | New message (opens the composer) |
| `Ctrl/Cmd+1` / `Ctrl/Cmd+2` | Messages view / Tree view |
| `Ctrl/Cmd+Enter` (in the composer) | Publish |
| `Ctrl/Cmd+N` | New connection |
| `Ctrl/Cmd+,` | Settings (planned; not built in v1) |
| `F6` / `Shift+F6` | Next / previous pane (planned; not built in v1) |
| `Tab` / `Shift+Tab` | Next / previous control |
| `Up`, `Down` | Move the selection in the tree and the list |
| `Left`, `Right` (tree) | Collapse, expand the selected topic |
| `Enter` (in the list) | Open the details sheet (narrow window) or the details pane (wide window) for the selected row |
| `Up`, `Down`, `Enter` (in History) | Move the cursor in the rows of the History tab, show the row in the Message tab |

- Pause, Edit and publish, Reply and Publish to this topic have buttons, menu items and command palette entries. They have no shortcut, so that they cannot conflict with system or editor keys.
- Pane widths change with the mouse. The command palette has "Reset the layout".
- Tooltips and menus show the shortcuts.

## 9. Motion and live data

- Hover, selection and tab changes are instant.
- **Recency step timer:** one one-shot task. It starts when the order becomes dirty (or a gate changes), and fires at the later of the due time (last step plus the interval, at least 250 ms, at least 50 times the last walk) and the end of the 1 s input hold. A press hold or the sheet has no end time: the release or the close arms the timer again. A key, a click or a scroll does not replace the task. When it fires inside a hold, it arms one task for the end of the hold. A 30 s task ends a press that GPUI never reports as released. A hold also ends on a button release (inside or outside the tree), a window deactivation and a mouse move with no button down. No traffic, a static sort, Pause, the Messages view, a hidden window, Clear and a profile switch leave no timer.
- **Fresh colour:** the colour changes with no animation. It changes at 250 ms tick boundaries. One timer drives the fade. It starts from a draw, waits for the first visible row to expire, and stops when no visible row is fresh. It stops also for Off, the Messages view, Clear, a profile switch and a hidden window. After a system wake the app draws once.
- Planned, not built in v1: an activity marker on a topic row (a dot that fades out over 1 s, without a fade when the OS asks for reduced motion). Today the changing count is the only signal.
- Follow is on by default in the Messages view and has no toggle. Selecting a row or scrolling away from the top turns it off, and "Jump to newest (N)" shows. N is a new counter of the messages that arrived while Follow was off. All of this reacts to events. Pause stops view updates (WCAG 2.2.2).

## 10. Accessibility

Out of scope (owner decision, 2026-11-10). The app does not target screen readers, and we do no accessibility testing. Keyboard use (section 7) and readable contrast (section 4) stay, because they are part of a good professional UI.

## 11. Review checklist (each UI change)

1. All controls work from the keyboard, and the Tab order matches the visual order.
2. Focus is visible in both themes.
3. Every icon button has a tooltip. Every `⋯` button is visible and in the Tab order.
4. Contrast passes in light and dark.
5. Components use only theme tokens.
6. No status shows by colour alone.
7. Each area has one primary action, and no entry point shows twice. A control shows only when it can act. Each moved action has a menu item and a palette entry. Destructive actions ask for confirmation and are kept apart from routine actions.
8. The empty, loading, error, disabled and success states exist.
9. A truncated topic or payload has a keyboard path to the full value.
10. Numbers use the monospace font, and no text is smaller than 12 px.
11. Lists are virtualized. Live data can be paused.
12. Nothing clips at the minimum window size (960 × 600) or at 150% zoom. Below 1 100 px the details pane is a sheet.

## Mockups

[`mockups/`](../mockups/) has static HTML pictures of the layout. They are design references only. They show the layout from before [the simplification](plans/2026-11-16-ui-simplify.md). Section 3 is the current layout. The app does not use HTML.
