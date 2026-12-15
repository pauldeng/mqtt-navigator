# Broker statistics (`$SYS`)

Status: design, draft 4. Codex agreed in round 3; its minor points are applied. Waiting for the owner's approval. Owner request 2026-12-15: take ideas 2 and 6 from the review of other MQTT tools.

- **Idea 2:** one action that subscribes to `$SYS/#`.
- **Idea 6:** a readable summary of the broker statistics.

## What we have now

- A subscription to `$SYS/#` works. The topics show under `$SYS` in the tree and in the message list.
- A `#` subscription does not get them. MQTT says that `#` and `+` do not match a topic that starts with `$`, and the core follows this.
- There is no action for it and no summary. The raw values are hard to read: `1737 seconds`, `569446.41`, and 56 topics.

## What the test brokers send (measured 2026-12-15)

- **Mosquitto 2.1.2:** 56 topics under `$SYS/broker/`, every `sys_interval` (default 10 s). Examples:
  - `version` = `mosquitto version 2.1.2`
  - `uptime` = `1737 seconds`
  - `clients/connected`, `clients/total`, `clients/maximum`
  - `subscriptions/count`
  - `retained messages/count`
  - `messages/received`, `messages/sent`
  - `load/messages/received/1min` (and `5min`, `15min`)
  - `load/messages/sent/1min`
  - `load/bytes/received/1min`
  - `load/bytes/sent/1min`
  - `publish/messages/dropped`
  - `heap/current`
- **EMQX 6.3.2:** the default ACL refuses `$SYS/#` ("All subscription requests were denied").
- **HiveMQ CE:** sends no `$SYS` topics.

So the summary has real value only for Mosquitto. Other brokers get the raw topics in the tree, as now.

## Design

### 1. "Show broker statistics" (idea 2)

One action with one name, in two places:

- **Command palette:** "Broker: Show statistics".
- **Details popover** (status bar): a link button "Show broker statistics" next to the **Connection details** heading, so a long list of connection values does not push it down.

It is available only while the app is connected. The palette or the popover closes first. Then:

1. The app looks for the exact `$SYS/#` row in the subscription list. A shared subscription does not count.
   - **No row:** it adds `$SYS/#` as a normal subscription with QoS 0. The row shows in the list, the user can remove it, and a saved profile saves it, like any other row.
   - **Pending or active row:** it adds nothing. It keeps the QoS and the options of the row.
   - **Failed row:** it adds nothing. The summary shows the reason of the row and "Select Retry in the subscription menu."
   - **Row that is being removed:** it adds nothing and does not open the summary. A notification says "The $SYS/# subscription is being removed. Try again when it is gone."
2. It opens the **broker summary** in the details pane (or in the sheet in a narrow window).

The action does not change the tree, the list, the filters, Show only or the selection.

### 2. The broker summary (idea 6)

**A subject of its own.** The details pane shows either the selected topic or the broker summary. The summary does not need a tree node, so it works before the first `$SYS` message arrives, and also when a filter or Show only hides `$SYS`.

- Header: "Broker statistics" and the close button. There are no tabs and no `⋯` menu.
- A new selection in the tree or the list shows that topic again, as now.
- Close ends the summary. The selected row stays the subject of the pane, so `Enter` on the list opens that row, not the summary. Close returns the focus to the list, as for a topic. The summary reuses the sheet title, the close button and the focus handling of the topic view.
- When the exact `$SYS/#` row goes away (a successful removal, a removal while offline, or a connection reset), the summary closes. Its values would no longer update. A failed removal shows on the row, as now.
- The `$SYS` topics keep the normal Message and History tabs. A topic can have a payload and children, so the summary does not replace a Message tab.

**Content:** one scrollable column of label and value rows. Numbers are right-aligned. A row shows only when its topic has a stored value. An empty, truncated or evicted value does not show.

| Label | Topic under `$SYS/broker/` | Format |
|---|---|---|
| Version | `version` | as is |
| Uptime | `uptime` | `2 d 3 h 4 min`; `45 s` below one minute (from `N seconds`) |
| Clients connected | `clients/connected` | number |
| Subscriptions | `subscriptions/count` | number |
| Retained messages | `retained messages/count` | number |
| MQTT packets in | `load/messages/received/1min` | `115 /min` |
| MQTT packets out | `load/messages/sent/1min` | `49 /min` |
| Data in | `load/bytes/received/1min` | `556 KiB/min` |
| Data out | `load/bytes/sent/1min` | `494 KiB/min` |
| Dropped publishes since start | `publish/messages/dropped` | number |
| Heap in use | `heap/current` | `836 KiB` (optional: Mosquitto sends it only with memory tracking) |

- A number value that does not parse does not show. The raw payload is in the normal topic view.
- One muted line under the list: "Last received 12:03:58". This is the arrival time of the newest value that shows. Other rows can be older. A clock time needs no timer.

**States:**

- **No row to show:** "No broker statistics to show." This covers no value yet, and a broker that sends no known values (EMQX, HiveMQ).
- **The row failed:** the reason of the row and "Select Retry in the subscription menu."
- **Paused:** "Resume to see broker statistics." The summary reads the current values on Resume. Pause freezes the tree and the list, and the summary does not keep a second frozen copy.
- **Disconnected:** the rows stay, with the tag "Disconnected".

**Clear and the memory budget:** Clear removes the values, as for any topic. Mosquitto sends `version` when you subscribe and `uptime` at each interval. It sends many other values only when they change. So some rows can stay empty after Clear or after the memory budget removes them. They come back when the broker sends them again. A reconnect can restore retained values if the subscription options allow it. This is a documented limit.

**Data and redraw:** the summary reads about 11 latest values from the store when the pane renders. The details pane redraws only when its input signature changes. While the summary shows, the signature includes the latest-value identity (`latest_seq`) of each of the 11 topics, the state of the `$SYS/#` row, Pause and the connection state. While paused, the summary does no lookups. Clear and a profile switch reset the summary through the existing details reset. Eviction changes `latest_seq`, so an evicted row goes away. The existing merge and subscription events update it. No new state, thread or timer.

### 3. The "Remove #" hint

The subscription list shows a hint to remove `#` when another row exists. A `$SYS/#` row must not cause it, because `#` does not cover `$SYS`. The hint ignores a row whose filter, after a `$share/<group>/` prefix, starts with `$` (`$SYS/#`, `$share/g/$SYS/#`). Other `$share/...` rows keep the present behaviour.

### What we do not do

- No new view, tab bar or pane.
- No change to the tree or the selection.
- No EMQX or HiveMQ key table. EMQX refuses `$SYS` by default, and we cannot test its keys. The tree shows them if a broker sends them.
- No charts and no history of values.
- No automatic `$SYS` subscription at connect.

## Tests

- **Unit (app):**
  - the rows from a fixed set of topic values: uptime, the units, a value that does not parse, an empty value, missing rows;
  - the states: no row to show, failed row, paused, disconnected;
  - uptime below one minute;
  - the "Remove #" hint with `#` and `$SYS/#`, and `#` and `$share/g/$SYS/#` (no hint), and with `#` and `a/b` (hint).
- **Redraw:** with the summary open, a second value of `uptime` changes the signature, and the pane shows the new value. A check of Version alone would miss this.
- **GUI round trip** (Mosquitto, the shipped `sys_interval`): run "Broker: Show statistics" from the palette. Check:
  - the `$SYS/#` row in the subscription list;
  - the "Version" row with `mosquitto version` (the broker sends `version` at subscribe, so the test needs no 10 s tick);
  - the tree selection is the same as before.

  Run it a second time from the Details popover: there is still one `$SYS/#` row, with the same request id. In a narrow window, select a message, open the summary, close the sheet: the focus is on the list, and `Enter` opens the selected message.
- **Screenshots:** the summary in dark and light, wide and narrow (960 × 600), and at 150 % zoom. The header and the close button stay visible while the rows scroll.

## Docs

- User guide: a short "Broker statistics" section under Connection details, the palette command and the two limits (a row that is being removed; rows that stay empty after Clear).
- `docs/ui-design.md`: the summary in the right-pane section.
- CHANGELOG, under Unreleased.
