# User guide

This guide tells you how to install and use MQTT Navigator. For a short overview, read the [README](../README.md). For the design, read [ARCHITECTURE.md](../ARCHITECTURE.md).

Contents:
[Install](#install) · [First run](#first-run) · [Connections](#connections) · [Subscribe](#subscribe) · [View messages](#view-messages) · [Publish](#publish) · [Memory limit](#memory-limit) · [Themes](#themes-and-appearance) · [Updates](#updates) · [Keyboard](#keyboard-shortcuts) · [Command line](#command-line-options) · [Logs](#logs-and-diagnostics) · [Limits](#limits) · [Troubleshooting](#troubleshooting)

## Install

Download the file for your system from [GitHub Releases](https://github.com/pauldeng/mqtt-navigator/releases). Each release has a `SHA256SUMS` file. Use it to check your download.

### Windows 10 and later (x64)

1. Download `-setup.exe` (installer) or `.zip` (portable).
2. For the installer: run it. It installs for your user only. It does not need administrator rights.
3. For the portable file: unpack the zip to a folder you can write to. Start `mqtt-navigator.exe`.

The files have no Authenticode signature yet, so SmartScreen warns about an unknown publisher. Select **More info**, then **Run anyway**. Check the file against `SHA256SUMS` on the release page first.

### macOS 15 and later (Apple silicon and Intel)

1. Download the `.dmg`. One app runs on Apple silicon and on Intel.
2. Open the DMG. Drag **MQTT Navigator** to **Applications**.
3. Start the app. macOS blocks it. Open **System Settings**, then **Privacy & Security**. Scroll down to the message about MQTT Navigator. Select **Open Anyway**, then confirm.

The app has an ad-hoc signature. It has no Developer ID and is not notarized. Gatekeeper therefore blocks the first start. You must select **Open Anyway** in **Privacy & Security** one time, after the blocked start.

If macOS says the app is damaged, run this command in Terminal:

```bash
xattr -dr com.apple.quarantine "/Applications/MQTT Navigator.app"
```

Copy the app to `/Applications` before you start it. An app that runs from the disk image cannot update itself.

### Linux x64 (Ubuntu 24.04 or similar)

Your system needs Vulkan (`libvulkan1`) and a Wayland or X11 session.

- **AppImage:** run `chmod +x mqtt-navigator-*-x86_64-unknown-linux-gnu.AppImage`. Then start the file. The AppImage updates itself.
- **deb:** run `sudo apt install ./mqtt-navigator-*-x86_64-unknown-linux-gnu.deb`. The deb does not update itself. See [Updates](#updates).

**App menu and dock icon.** On first start, the AppImage and the bare program add themselves to your app menu. This lets the dock and the task bar show the icon. The app writes `~/.local/share/applications/io.github.pauldeng.mqtt-navigator.desktop` and the icons `~/.local/share/icons/hicolor/<size>/apps/io.github.pauldeng.mqtt-navigator.png` (48, 128, 256 and 512 px). The entry starts the AppImage file, or else the program itself. The app does this once, in the background. If the `.deb` is installed, the app does not add an entry. It removes the entry and the icons that it added before, because the `.deb` has its own. If you move or rename the AppImage, the next start of the moved file repairs the entry. The app never changes an entry that starts another program. The app adds no entry if the path has a `%` character, because GNOME cannot start such a path from an entry.

To remove the app from your app menu, delete the AppImage or the program. Then delete these files (use `$XDG_DATA_HOME` instead of `~/.local/share` if you set it):

```bash
rm ~/.local/share/applications/io.github.pauldeng.mqtt-navigator.desktop
rm ~/.local/share/icons/hicolor/*/apps/io.github.pauldeng.mqtt-navigator.png
```

If you start the app again, it adds the entry again. On X11 the window icon comes from the app itself. On macOS, a program that does not run from the `.app` shows a generic Dock icon.

## First run

1. Start the app. It opens with the message "Add a broker to start". The screen also has **Connect to localhost:1883 (not encrypted)** for a broker on your own computer.
2. Select **New connection…** (`Ctrl/Cmd+N`). Fill in the host. Select **Save and connect**. If you select **Save**, the connection becomes the active one and the screen shows its name and address. Then select **Connect**.
3. A new connection subscribes to `#`. Messages appear at once.
4. Select a row. In a wide window, the details pane opens and shows the payload.

To test without a broker of your own, use a public test broker. Use TLS, and do not send private data.

## Connections

The connection menu is the button at the left of the title bar. It shows the active connection: its name and its address. Select it to see all connections. A check mark shows the active one. The menu also has **Edit "name"…**, **New connection…** and **Manage connections…**. **Manage connections…** opens the sheet. The sheet lists the saved connections. **New connection** is the last row. The sheet title says "New connection" or "Edit name".

When no connection is active, the button says **Choose a connection**. When no connection exists, it says **Add a connection**.

The main screen also shows the active connection when it is not connected. It has the name, the address, **Connect** and **Edit connection…**. If a connection fails, the screen shows the reason and **Try again**. If messages are on screen, a banner above the list shows the same. A connection that you start with command line options is not saved. The menu shows "Command line: not saved" for it.

### Basic fields

| Field | Notes |
|---|---|
| Name, Host | Free text and the broker address. |
| Transport | TLS (default), WSS, TCP, WS. |
| Protocol | MQTT 3.1.1 (default for a new connection) or MQTT 5. Set it to the version that the broker supports. A connection that you saved before this setting existed uses MQTT 5. See [MQTT 3.1.1 connections](#mqtt-311-connections). |
| Port | Follows the transport: TLS 8883, WSS 443, TCP 1883, WS 80. The port changes only if it is still the default of the old transport. |
| Username, Password | Optional. |

**Save and connect** is also the connection test. If it fails, the title bar shows the cause. **Save** keeps the connection and does not connect.

### Encryption

- TLS is on by default. It checks the server certificate.
- If you select TCP or WS, the sheet shows "Not encrypted. Passwords and messages are sent in clear text." The status bar shows a "Not encrypted" tag for this connection.
- If you turn off **Verify the server certificate**, the sheet shows "Certificate verification is off." The status bar shows an "Insecure TLS" tag. Use this only for tests.

### Certificates

Under **TLS** (TLS and WSS only):

- **CA file:** a PEM file of the CA that signed the broker certificate. Without a CA file, the app trusts the CA certificates of the operating system (the Windows certificate store, the macOS keychain, or the Linux CA files; `SSL_CERT_FILE` and `SSL_CERT_DIR` also work). With a CA file, the app trusts only that file. It does not trust the system CA certificates then.
- **Client certificate:** a collapsed section. Open it to set the certificate and key (PEM files for mutual TLS). Set both or neither. For an encrypted key file, type its passphrase in **Key passphrase**. The app keeps it in the system keyring.

Select a file with the system file dialog.

### Passwords

- The app saves the password and the key passphrase in the system keyring: Windows Credential Manager, macOS Keychain, or the Linux Secret Service.
- The settings file never has a secret.
- If the system has no keyring, the app says "Password not saved: no system keyring. It is kept for this session only." (for a key passphrase: "Key passphrase not saved: …"). The app keeps the secret in memory until you quit.
- A password from the command line is also session-only.

### Advanced (collapsed)

Select **Advanced** to open this part. The chevron shows if the part is open. If a field in a collapsed section is not valid, the sheet opens that section and moves the focus to the field.

| Field | Default | Notes |
|---|---|---|
| Client ID | generated | The app makes one. Edit it here. Keep the same ID to keep a session. |
| WebSocket path | `/mqtt` | For WS and WSS. It must start with `/`. |
| Clean start | on | The broker keeps no session for you. |
| Session expiry (seconds) | 0 | Seconds the broker keeps the session after a disconnect. |
| Keep alive (seconds) | 60 | 0 to 65535. The app sends a ping each interval. It ends a connection that does not answer. This takes about 2 times the keep alive, plus timer and shutdown delays (at most 145 s at the default). With 0, the app sends no ping and cannot find a silent broker, unless an MQTT 5 broker sets its own keep alive. The sheet then shows a note under the field. See [Connection details](#connection-details). |
| Will topic, Will payload, Will QoS, Retain the will message, Will delay (seconds) | no will | The broker sends the will message when the connection ends without a DISCONNECT. An empty Will topic means no will message. |

### MQTT 3.1.1 connections

When **Protocol** is MQTT 3.1.1, the app hides the MQTT 5 features:

- The sheet shows **Clean session** instead of **Clean start**. It has no **Session expiry** and no **Will delay**. The broker keeps the session when **Clean session** is off.
- The composer has no **Properties** section. A message with MQTT 3.1.1 has no properties.
- **Edit and publish** copies the topic, the payload, the QoS and retain. **Reply** uses the Response Topic as the topic. On MQTT 3.1.1 both actions drop the properties. If the message had a property, they show "MQTT 3.1.1 does not send properties."
- The details pane shows "No properties (MQTT 3.1.1)." for a message without properties.
- A message can be at most 1 MiB. The composer shows "MQTT 3.1.1 messages can be at most 1 MiB in this app." before it sends a larger message.

If the broker does not support the version, the connection fails with a text that names the **Protocol** setting.

### Lose no messages during an outage

By default, a connection uses clean start and QoS 0 subscriptions. In this setup the broker keeps nothing for you while you are offline. To keep messages during a short outage:

1. Turn off **Clean start** (**Clean session** for MQTT 3.1.1).
2. MQTT 5 only: set **Session expiry** to the time the broker must keep the session (for example 3600). MQTT 3.1.1 has no session expiry: the broker decides.
3. Subscribe with **QoS 1**.
4. Keep the same **Client ID**.

The broker then stores QoS 1 messages while the app is offline and sends them after the reconnect. The defaults stay clean start and QoS 0, because a persistent session can fill the broker.

QoS 1 does not guarantee that the app shows each message. If the app queue or the memory limit drops a message, the app still acknowledges it. The status bar counts these drops.

### Other actions

- **Export…** saves the connection profiles as JSON. The file has no secrets.
- **Import > Import Navigator connections…** reads such a file. The app never overwrites a connection. It adds a suffix such as " (2)" to a name that exists.
- **Import > Import from MQTT Explorer…** reads the connections of MQTT Explorer. See below.
- **Delete connection…** also removes the saved password.
- If you save a connection that is active, the status bar shows "Reconnect to apply your changes." Select **Reconnect**.
- If you choose another connection while you are not connected, the app only selects it. Select **Connect** to connect. If you choose another connection while connected, the app asks first. Messages of the old connection are removed.
- The app reconnects by itself after a lost connection ("Reconnecting (3)…"). The wait grows: the base doubles from 1 s to 30 s, and the real wait is 0.8 s to 36 s. It also retries when the broker is not reachable or answers with one of these reasons: the server is not available, the server is busy, a quota is exceeded, or the connection rate is exceeded. It does not retry for a wrong user name or password, a client that is not authorized, a ban, a host name that is not found, or a certificate error.

### Import from MQTT Explorer

The app looks for the `settings.json` file of MQTT Explorer in its usual folder. If it finds the file, it shows the path and asks. **Choose file…** reads another file. If it finds no file, the file picker opens. The Microsoft Store version of MQTT Explorer uses another folder: choose the file yourself.

The import takes the name, host, port, transport, WebSocket path, certificate check, user name, client ID and subscriptions. It uses MQTT 3.1.1. A client ID that MQTT Explorer made by itself gets a new one, so the two apps do not disconnect each other.

- Passwords are not imported. Type each one again. After the import, the sheet shows the first imported connection that has a user name, if the sheet has no unsaved change.
- Certificate and key files are not imported. A notification names these connections. Add the files again.
- A QoS 2 subscription becomes QoS 1.
- A connection that is not valid is skipped, and the notification says so.

## Subscribe

The left pane lists the subscriptions.

1. Type a topic filter in the input.
2. Set the QoS with the **Q0 ▾** select at the end of the input. The default is QoS 0.
3. Press **Enter**.

Rules:

- A new connection starts with `#`. When you add a narrower filter, a hint asks "Remove # to receive only your filters?".
- An invalid filter (for example `a/#/b`) shows an error under the input. The app does not send it. A filter that is in the list shows "You are already subscribed to …".
- A row has a status dot, the filter, a **Q1** tag (only for QoS 1) and a **⋯** button. The row has no message count. The dot has the colour of the subscription. A red ✗ replaces it when the broker rejected the filter.
- A status line shows under the row only when there is something to say: "Subscribing…" (or "Waiting for connection" while you are offline), the rejection reason, or "Granted QoS 0" when the broker grants less than you asked for. If the broker refuses the filter, the row shows the reason, for example "Refused (0x80)" for MQTT 3.1.1.
- The **⋯** button (tooltip "Subscription actions") opens a menu: **Show only**, **QoS 0**, **QoS 1**, **Options…** (MQTT 5 only), **Retry** (only when the broker rejected the filter) and **Remove**. The button is in the Tab order. The same actions are in the command palette.
- A QoS change sends the subscription again, and the row shows "Subscribing…".
- If the broker rejects a filter, the status line shows the reason in red. Choose **Retry** or **Remove** in the menu. The SUBACK reasons show as:
  - "Not authorized to subscribe."
  - "The broker says the topic filter is not valid."
  - "The subscription quota is exceeded."
  - "The broker does not support shared subscriptions."
  - "The broker does not support wildcard subscriptions."
  - "The broker refused the subscription: <reason name>." (any other reason)
  - "The broker sent an empty SUBACK."
- If the broker does not answer in 10 s, see [Troubleshooting](#other-connection-problems).
- **Remove** unsubscribes. The row stays until the broker confirms. When the app is not connected, the row goes at once, and the app does not subscribe it at the next connect. If the removal fails, the row shows the cause and the menu has **Retry remove**.
- **Show only:** select a row, or choose **Show only** in its menu, to show only the messages whose topic matches its filter. Do it again to show all. This does not unsubscribe.
- The colour comes from the position of the row and repeats after 10 rows. If you remove a row, the rows below it move up and change colour. A message takes the colour of the first subscription (from the top) that matches its topic. With one subscription, the message rows show no colour edge.
- Shared subscriptions (`$share/group/filter`) work.

#### Subscription options (MQTT 5)

With MQTT 5, the **⋯** menu of a row has **Options…**. MQTT 3.1.1 has no such options, so the item is not there.

- **No Local:** the broker does not send you the messages that you publish yourself. MQTT 5 does not allow this option on a shared subscription. The app shows "No Local is not allowed on a shared subscription ($share/...)." and does not send the change.
- **Retain As Published:** the broker keeps the retain flag of a message when it forwards it. Without this option, the broker clears the flag on a live message.
- **Retained messages at subscribe:** "Always" sends the retained message each time you subscribe. "If new" sends it only if the subscription did not exist. "Never" does not send it.

Each change sends the subscription again, and the row shows "Subscribing…". Retain handling acts when the broker takes the SUBSCRIBE. To skip the retained message of a topic, set "Never" on its row. The app saves the options with the subscription. The app sends the saved options again after each reconnect. The add input has no options: add the row, then set the options.

The app saves the subscriptions in the connection.

## Connection details

The status bar has a **Details** button. While you are connected, its popover starts with **Connection details**, a list of values from the broker's CONNACK. Below that, it shows the topic count, the memory use with the budget control, and the dropped count.

- MQTT 3.1.1: "Session present" only.
- MQTT 5: "Session present", "Assigned client ID", "Keep alive", "Receive maximum", "Maximum packet size", "Maximum QoS", "Retained messages", "Wildcard subscriptions", "Shared subscriptions", "Subscription identifiers", "Topic alias maximum", "Server reference", "Response information" and "Reason string".
- These lines always show: "Session present", "Keep alive", "Receive maximum", "Maximum QoS", "Retained messages", "Wildcard subscriptions", "Shared subscriptions", "Subscription identifiers" and "Topic alias maximum". If the broker did not send one of the last seven values, its line shows the MQTT 5 default. The other lines show only when the broker sent the value. The list does not show Session Expiry Interval or user properties.
- "Keep alive" is the keep alive in use: the value of the broker (Server Keep Alive) if the broker sent one, else your value. The "Keep alive" value "off" means 0. With keep alive off, the app finds a lost connection only when an operation times out or the system reports an error.

If a broker refuses the connection or closes it with a server reference, the error text ends with "Server reference: …". The reference names another server. The app does not connect to it by itself.

## Broker statistics

Mosquitto sends statistics under `$SYS`. The app shows the main ones as a short list. Use **Broker: Show statistics** in the command palette, or the **Show broker statistics** link next to **Connection details**. Both are available only while you are connected.

- The action adds the subscription `$SYS/#` (QoS 0) if the list has no such row. The row shows in the subscription list. You can remove it, and a saved connection keeps it, like any other row. If the row exists, the action changes nothing in it. The action does not change the tree, the list, the filters, Show only or your selection.
- The details pane (or the sheet in a narrow window) shows **Broker statistics**: Version, Uptime, Clients connected, Subscriptions, Retained messages, MQTT packets in and out (for each minute), Data in and out (for each minute), Dropped publishes since start and Heap in use. A line shows only when the broker sent a value for it. A muted line under the list shows "Last received" with the arrival time of the newest value.
- A selection in the tree or the list shows that topic again. The close button closes the summary, and the focus returns to the list. **Enter** on the list then opens the selected row, not the summary. The summary also closes when the `$SYS/#` row goes away.
- Paused: "Resume to see broker statistics." Not connected: the lines stay and show the tag "Disconnected". If the `$SYS/#` subscription failed, the pane shows the reason and "Select Retry in the subscription menu."
- Only Mosquitto is supported. EMQX refuses `$SYS/#` in its default setup. HiveMQ CE sends no `$SYS` topics. For other brokers, the pane says "No broker statistics to show." The tree shows the raw `$SYS` topics, if the broker sends them.

Limits:

- While the removal of the `$SYS/#` row is pending, the action does not run. The app says "The $SYS/# subscription is being removed. Try again when it is gone." If the broker refused the removal, the row stays, and the action opens the summary.
- Mosquitto sends `version` when you subscribe and `uptime` at each `sys_interval` (10 s by default). It sends many other values only when they change. After **Clear**, or after the memory limit removed a value, some lines stay empty until the broker sends that value again. A reconnect can restore retained values if the subscription options allow it.
- A `$SYS/#` row does not trigger the "Remove #" hint: `#` does not match topics that start with `$`.

## View messages

The centre pane has two views. Switch with **Messages | Tree**, `Ctrl/Cmd+1` or `Ctrl/Cmd+2`. The app remembers your choice.

### Messages

- The header has one row: **Messages | Tree**, the filter field, the direction menu, **Pause** and **⋯** (**Message actions**).
- The newest message is at the top. The order is always by time. There is no sorting.
- Each message has two lines. Line 1 shows the topic, **R** if the message is retained, and the time. Line 2 shows a preview of the payload. QoS and size are in the details pane. If you have more than one subscription, a colour edge at the left shows the subscription.
- Sent messages show in the same list, with an arrow. A sent message shows its result only when the result is not routine: "Sending…", "Rejected: <reason>", "Timed out" or "Connection closed". "Sent" and "Acknowledged" show in the details and in the composer.
- Marker rows show "Reconnected" with the time, and "Removed (memory limit)".
- The **All ▾** menu next to the filter selects All, Received or Sent. A choice other than All shows as a tag.
- **Row height:** "1 line" or "2 lines". Use the settings menu (the gear in the title bar) or the command palette. The default is 2 lines. With 1 line, the preview follows the topic. A long payload ends with "…". A payload that is not valid UTF-8 shows as `bin` and at most its first 16 bytes in hex, for example `bin ff 00 10`.

### Tree

- The tree shows new topics at the top. Use the **Sort** button after the filter to change the order (see below). Each row shows the topic name, "N topics" when topics with messages are below it (not on a leaf), a preview of the latest payload and the number of messages of the topic and all its subtopics. The tree has no activity dot.
- **R** after the topic name shows that the broker keeps a retained message for this exact topic. A parent level has no mark for the topics below it. The mark goes when the message is cleared or expires.
- The tree is the first view. It shows the first topic level. All topics below are collapsed.
- Click a row to select it. In a wide window, the click also opens the details pane. In a narrow window, a click on a topic without subtopics opens the details sheet. For a topic with subtopics, select the topic and press Enter to open the details sheet. In a wide window, Enter opens the pane again after you close it.
- Click the arrow at the left of a topic with subtopics to expand or collapse it. You can also double-click the row. Both presses must be on the same row. When the pane is closed, a double click at the far right of the row can only open the pane. Then use the arrow or the keys.
- Use Up and Down to move. Use Left and Right to collapse and expand.
- **Sort topics:** the **Sort** button (the arrows icon) after the filter of the Tree opens a menu: **New topics at the top** (default), **New topics at the bottom**, **Name A to Z** and **Name Z to A**. A check mark shows the current choice. The sort applies at every level. The command palette has the same choices ("Sort topics: …"). The app saves the choice, and **Clear** keeps it. While **Pause** is on, a choice waits for **Resume**: the menu shows it as checked, with "(at Resume)". When a new topic comes in above the rows that you see, the visible rows stay where they are. When the list is at the top, the new topic shows at the top and the rows below move down.
- **Recently updated sorts and Reorder:** **Recently updated first** puts the topic with the newest message first, at every level. **Recently updated last** does the opposite. A message on a topic moves the topic and its parent levels. The rows move in steps. Between two steps a new topic has no row, and the order stays as it is. Counts, previews and colours still update at once. When you choose one of these sorts, the **Sort** menu shows a **Reorder** submenu: **Instant**, 1 s, **2 s** (default), 3 s and 5 s. With **Instant**, the order changes at most 4 times a second. The palette has the same choices ("Reorder: …"). The tree does not move while you work with it: a mouse button is down on the tree or on its scroll bar, less than 1 s has passed since your last key, click or scroll, or the details sheet of a narrow window is open. When the hold ends, a step that is overdue runs at once. Else it runs when its interval ends. **Pause**, the Messages view and a hidden window also stop the steps. Choose a recency sort, and the tree changes at once, also when no message comes.
- **Fresh topics:** a topic that got a message in the last X seconds shows its name, its message count and its chevron in green. A parent level is fresh when a message came to a topic below it. The topic count and the preview keep their muted colour. After X seconds with no message, the row goes back to the normal colour. A selected row and a row under the pointer also show the green. Only the colour changes. Set X in the settings menu (the gear in the title bar), **Fresh topics**, or in the command palette ("Fresh topics: …"). The choices are Off, 1, 2, 5, 10, 20 (default), 30, 60 and 120 s. A check mark shows the current choice. The app saves it. A value that you edited in the settings file shows as one more item. While **Pause** is on, the paused rows keep the colour of the frozen counts and still fade. The Messages view has no fresh colour.

### Filters

The filter field is in the centre header (`Ctrl/Cmd+F`). Its hint says what it searches: "Filter by topic or payload" in Messages, "Filter by topic" in Tree.

| Filter | Messages view | Tree view |
|---|---|---|
| Text | Topic, or text in the first 1 KiB of the payload. The match ignores case. | Topic path. The match ignores case. Matches keep their parents. |
| Show only | Messages whose topic matches that subscription | Topics that match that subscription |
| All, Received, Sent | Yes | Not shown |
| Retained (the toggle after the filter) | Messages with the retain flag | Topics with a retained message at the broker, with their parents |

Each active Show only or direction filter is a tag under the header. Its **×** button clears it. **Clear filters** in the command palette removes all filters, including the text. `Esc` in the filter field clears the text.

**To find the retained messages of a broker**, subscribe to `#` and select **Retained** in the Tree header. In a narrow pane the toggle shows **R**. The command palette has the same filter ("Show retained only"). The broker sends its retained messages when you subscribe. The app cannot show a retained message that the broker does not send: `#` does not include the `$` topics, your user must have the right to read the topic, and the Retain Handling "Never" stops them. The app does not save this filter.

### Pause and Follow

- **Follow** has no switch. It is on when the list opens, and the newest row stays in view. If you scroll away from the top or select a row, Follow turns off. The reading position then stays still, and a **Jump to newest (N)** button shows over the list. N is the number of messages that arrived since Follow turned off. Select the button to go to the top and turn Follow on. The selection stays.
- **Pause** (the pause icon) freezes the view. The details pane (Value, time and History) and the counts and previews of the tree stay as they were at Pause, also after you expand or collapse a topic. The button then shows the play icon, with the tooltip **Resume**. The app still receives messages inside the memory limit. The header shows how many are new, for example "Paused · 1 240 new". **Jump to newest** does not show while you pause. **Resume** returns to the Follow state from before the pause, unless you cleared the messages meanwhile.
- If the memory limit removed messages while you paused, a marker row says "Older messages were removed (memory limit)".
- A filter change while you pause refreshes the paused message list to the messages of that moment, and it sets the new-message counter to 0. The tree and the Value and History of a topic keep the state of the original **Pause**. This includes the order of the tree in a "Recently updated" sort.
- The app keeps the values of the pause in memory, inside the memory limit. If more messages than the History size arrive on one topic while you pause, the oldest History rows of the pause go.

### Clear and Delete

Two verbs keep two actions apart:

- **Clear** acts on this app only: the message list, the topic tree and the topic History.
- **Delete** acts on the broker: retained messages.

The **⋯** button after **Pause** (**Message actions**) has **Clear local messages…**. While you are connected, it also has the **Broker** items.

### Clear local messages

**Clear local messages…** (in **⋯**, or **Messages: Clear local…** in the command palette) removes all received and sent messages of the connection. It asks first. It removes the message list, the topic tree, the topic History, the selection and the details, the "Reconnected" markers and the dropped count on screen. A message that the app received before you chose **Clear** does not show, also when it was still in the receive queue.

These stay: the connection, the subscriptions, the filters, **Pause** (a paused view is empty at once), the composer with its Drafts and Sent, and the message rate. **Follow** turns on again.

The item is off when there is nothing to clear.

Limit: the app learns which topics have a retained message from the messages that the broker sends and from your own retained publishes. If another client clears a retained message, the broker sends the empty message without the retain flag (unless Retain As Published is on). The app then keeps the **R** mark until you clear the messages and subscribe again. **Clear** removes this knowledge with the topics. **Delete retained message…** shows for a topic again when the broker sends its retained message again. The broker keeps its retained messages. **Clear** does not change them.

### Delete retained messages

To delete the retained message of one topic, select the topic and choose **Delete retained message…** in the **⋯** menu of the details pane.

To delete the retained messages below a topic:

1. Select a parent topic, for example `site/a` in the Tree.
2. Open **⋯** (**Message actions**) and choose **Delete retained below "site/a"…**. The command palette has **Broker: Delete retained below…**. A search for "clear retained" also finds it.
3. Read the count and the first five topics. Press **Tab** and then **Enter**, or select **Delete from broker**. The delete cannot be undone.

The app sends an empty retained message at QoS 1 to each topic. The status bar shows the progress and a **Cancel** button. **Cancel** stops the sends. Requests that are on their way still finish. A delete adds no sent rows to the message list. The list can still show received copies: the broker sends each empty message back to a matching subscription. A notification shows the result.

Limits:

- The app deletes only the topics that it knows. To include more, subscribe to `site/a/#` first.
- It deletes the topics strictly below the selected topic. The selected topic keeps its retained message.
- The filter and **Pause** do not change the set. A topic that only you published to, and that no subscription matches, is not included.
- The app does not continue the delete after a reconnect.
- The app reads the list when you open the question. If a device publishes a new retained value to a listed topic, and the broker receives it before the delete of that topic, the delete removes that value too.
- MQTT 3.1.1: a broker can acknowledge a publish that your user has no permission for, and not apply it (MQTT 3.1.1, section 3.3.5). The notification then says "The broker acknowledged N delete requests.", not "Deleted". The **R** marks go also in this case. To check, subscribe to the topics again.

### Details pane

The right pane has two tabs: **Message** and **History**.

- In a window that is 1 100 px wide or more, the pane opens when you select a message or a topic. Its close button closes it. It stays closed until the next selection. To open it again, use "Details: Open" in the command palette.
- In a narrower window, a click opens the details as a sheet. If you select with the keyboard, the focus stays in the list. Press **Enter** to open the sheet for the selected row. When you close the sheet, the focus returns to the list.
- The header shows the full topic (you can select the text) and a **⋯** menu. **Edit and publish** is the one action button.
- The **⋯** menu has: **Copy topic**, **Copy payload**, **Publish to this topic**, **Reply** (only when the message has a Response Topic), **Decoder**, **Wrap**, **Expand** and **Delete retained message…**. Use **Expand** to widen the pane.
- **Message:** the full payload. Choose a **decoder** in the **⋯** menu: Auto, Text, JSON, Hex, Base64, Base64URL, Base64 → Hex, Base64URL → Hex or Number. Auto decides in this order:
  1. JSON, if the content type is `application/json` or ends with `+json`, or if the payload starts and ends like `{…}` or `[…]` (spaces around it do not count).
  2. Text, if the payload format flag says UTF-8, or if the payload is valid UTF-8.
  3. Hex, for all other payloads.

  Hex shows the bytes as pairs, like `00 ff 10`, 16 on each line. You can copy them into the composer in Hex mode. Base64 and Base64URL show the bytes as text (Base64URL has no padding). Base64 → Hex and Base64URL → Hex read the payload as Base64 text (with or without padding, spaces and line breaks ignored) and show the bytes as hex.

  Auto never picks Number, Base64 or Base64URL. For Number, set the type (int8, uint8, int16, uint16, int32, uint32, int64, uint64, float32 or float64) and the byte order (LE or BE).
- One muted line under the payload shows QoS, retained, size and arrival time.
- If a decoder cannot show the payload, the pane shows the cause and **Use Hex**.
- JSON shows pretty-printed, with syntax colours. Wrap is on. **Copy payload** copies the whole formatted text.
- **Long payloads:** the pane shows the first 256 KiB and a **Show all** button. It formats in the background. For very long text, it shows the first part and **Show more (+N KiB)**. Each press adds more.
- MQTT 5 properties show in a **Properties** section under the payload (MQTT 3.1.1 messages have none). It is collapsed. It has: content type, response topic, correlation data (hex), message expiry, payload format and user properties.
- **History:** the last 100 messages of the topic (each stored up to 64 KiB). Select a row to show it in the Message tab. The focus moves to the Message tab. The tab then shows "Earlier message from 12:03:58" and a **Show latest** button. The button returns to the selected message or to the latest value of the topic. You can also use Up and Down to move the cursor, and press Enter to show the row.
- If the memory limit removed the selected message, the pane says "Removed from the message list (memory limit)."

## Publish

The composer is closed by default. The bottom of the centre pane then shows one button, **New message** (`Ctrl/Cmd+Shift+N`).

1. Select **New message**.
2. Type the topic.
3. Type the payload.
4. Set QoS 0 or 1, and **Retain** if you need it.
5. Press **Publish** or `Ctrl/Cmd+Enter`.

The composer stays open after Publish. To close it, select **✕** at the end of the topic row, or press `Esc`. The focus moves to the message list. The draft stays. When you open the composer again, the draft is there. Closing does not put the draft in History.

The result shows below the payload and, if it is not routine, in the list row. A long result uses a maximum of three lines. A short result is: "Sending…", "Sent" (QoS 0), "Acknowledged" (QoS 1), or "Rejected: <ReasonName>", for example "Rejected: NotAuthorized". If the broker sent a reason string, the text is "Rejected: <ReasonName>: <reason string>". The app shows no hex code. A message can also end with "No acknowledgement after 10 s." or "Unknown: the connection closed before the result." (a closed connection does not show whether the broker got the message) The app checks the message before it sends it. An error then shows under the composer, for example "Connect to a broker first." When you are not connected, Publish is off. The 10 s timeout also ends the session (see [Troubleshooting](#other-connection-problems)).

- **Text, Hex or JSON:** the switch is always visible. A Hex payload sends exact bytes. Write the bytes as hex digits. Spaces are ignored.
- **Delete a retained message:** turn **Retain** on, leave the payload empty and select **Publish**. The composer then says "The payload is empty. Publish deletes the retained message from the broker."
- **JSON** sends the same bytes as Text. The composer checks the payload: valid JSON gets syntax colours. Invalid JSON shows a warning under the payload, for example "The payload is not valid JSON: … Publish still sends it as is." The editor underlines the place of the error. Put the pointer on the underline to see the message. You can still publish it. Text and JSON keep the same text when you switch between them.
- The **⋯** menu of the composer has: **Beautify JSON**, **Minify JSON**, **Convert to Base64**, **Convert to Base64URL**, **Schedule…**, **History…** and **Properties** (MQTT 5).
- **Beautify JSON** indents the JSON payload. **Minify JSON** removes all spaces and line breaks outside strings. Both keep the key order. They work up to 1 MiB, in Text and JSON mode.
- **Convert to Base64** and **Convert to Base64URL** (in the composer **⋯** menu) encode the bytes that Publish would send now. For example, Hex `48 65 6c 6c 6f` becomes `SGVsbG8=` (Base64) or `SGVsbG8` (Base64URL, no padding). The text goes in the payload box, and the mode changes to Text. The focus returns to the payload box. The old draft goes to Drafts if it is unsent and not empty (a payload that you sent stays in Sent). The two items are off when the payload has no bytes, or when the Hex text is not valid. To go back, open the old draft in **History…**. The items work up to 256 KiB of text in the payload box (spaces in Hex count).
- **Properties** (MQTT 5): a **Properties (N)** tag shows next to the topic when a property is present. Select it to open the section. The section shows only the properties that are present. Use **Add property** to add: **Payload format: UTF-8**, content type, response topic, correlation data (hex), message expiry or user property. **Send empty** keeps an empty property in the message. A property that you add stays visible while it is empty.
- **History** menu: **Drafts** (the last 5 drafts that you replaced) and **Sent** (the last 20 publishes of this session). Choose one to fill the composer. A draft leaves **Drafts** when you choose it. The app does not save History to disk. It clears History when you change the connection.
- The composer saves the old content as a draft before something replaces it. These actions replace it: a choice in History, Edit and publish, Reply, Publish to this topic, Beautify JSON, Minify JSON and the Text/Hex switch. Convert to Base64 and Convert to Base64URL also save it, but they stop and keep the text if the draft is too large. The app saves the old content only if it is unsent, it is not empty (a topic alone is empty) and it is at most 1 MiB. A larger draft is dropped, and the app says "The old draft is larger than 1 MiB. It is not kept."
- Drafts and Sent share a budget of 1 MiB. The app removes the oldest entries first.
- The command palette entry **Publish** opens the composer first when it is closed. It does not send a draft that you cannot see.

**Publish to this topic**, **Edit and publish** and **Reply** open the composer and fill it. They never send. **Delete retained message…** is different: after you confirm, it publishes an empty retained message at QoS 1.

| Action | Effect |
|---|---|
| Publish to this topic | In the details **⋯** menu. Sets the topic. Keeps the payload. |
| Edit and publish | The button in the details pane. Copies topic, exact payload bytes, QoS, retain and properties (MQTT 3.1.1: no properties). A payload that is not valid UTF-8 opens in Hex mode. Off when the full payload is not stored ("The full payload is not stored."). |
| Reply | In the details **⋯** menu. Shows only when the message has a Response Topic. Sets that topic and copies the correlation data (MQTT 3.1.1: no correlation data). The payload is empty. |
| Delete retained message… | In the details **⋯** menu. Shows only while you are connected and the topic has a retained message. After you confirm, it sends an empty retained message at QoS 1. |
| Delete retained below… | In the header **⋯** menu. Shows the topic. Shows only while you are connected and the selected topic has topics below it. After you confirm, it deletes each known retained message below the topic. |

### Publish on a schedule

**Schedule…** (in the composer **⋯** menu, or **Publish: Schedule…** in the command palette while the composer is open) repeats the message of the composer at a fixed interval (**Every**) or at times of the clock (**Cron**).

1. Fill the composer as for a normal publish.
2. Choose **Schedule…**. The focus is on **Publish every**, so you can type the interval at once.
3. Choose the **Every** tab and set **Publish every**: a number and a unit (ms, s, min or h). The least interval is 100 ms (10 messages a second). The most is 24 h. For a schedule by the clock (for example "each weekday at 09:00"), use the **Cron** tab (see below).
4. Set **Stop after** to a number of messages, or leave it empty to run until you stop the job.
5. Keep **Publish once now** on to send the first message at once. It is off while you are not connected.
6. Select **Start**.

The job keeps a copy of the message. A later change in the composer does not change the job. Each message of a job is a normal sent row in the message list, with its result.

The **Scheduled** section of the left pane lists the jobs, with the state, the counts and the next time. The status bar shows "N scheduled" while a job runs or waits. The **⋯** menu of a row has **Pause**, **Resume**, **Restart**, **Run now**, **Open in composer**, **Change schedule…** and **Remove**. **Pause all**, **Resume all** and **Remove all…** are in the command palette (**Schedule: …**).

- A job is **Running**, **Paused** (only you pause a job), **Waiting** (not connected), **Stopped** (an error, with the reason) or **Finished** (it reached **Stop after**). A job that waits for a connection never sends a message that it missed. An **Every** job counts the missed times as skipped. A job goes on at the next time after the connection returns. A reconnect does not resume a job that you paused.
- The times of an **Every** job are fixed to the start of the job: start + 1 × interval, start + 2 × interval and so on. A message that is more than 2 s late is skipped, not sent later. A job never sends a burst. (A **Cron** job follows the clock: see the rules of a Cron job below.)
- A job has one message in flight. The row counts **sent** (QoS 0: sent; QoS 1: acknowledged), **rejected** (the broker refused it), **unknown** (the broker may have it: no answer, or the connection closed) and **skipped** (not sent). A job stops when the broker rejects 3 publishes with no accepted publish between them, or when the message is not valid. Skipped ticks and local refusals do not change this count. **Stop after** counts sent, rejected and unknown messages.
- Jobs live for the session only. The app does not save them, and it sends nothing at start. Jobs belong to the connection. If you switch to another connection or delete the active one, the jobs stop and the app asks first. A reconnect to the same connection keeps them. At most 16 jobs. The encoded message of a job (payload, topic and properties) can have at most 256 KiB, and its text in the composer at most 512 KiB. All jobs together can hold at most 4 MiB.
- **Best effort.** The timer is not a real-time clock. A message can be late by one frame and by the timer of the system (about 16 ms on Windows). A late message does not move the later ones. All jobs together have at most 16 messages in flight, and at most 4 of them use QoS 1 (at most half of the broker receive window, and at least 1). A message that finds no place is skipped and counted. A QoS 1 publish of a job waits for the broker like a manual publish. If the broker does not answer for 10 s, the session ends, the jobs wait, and you connect again.
- A job sends from the UI thread. At 100 ms it sends up to 10 messages a second. 16 jobs at 100 ms send up to 160 messages a second, and the list fills quickly.

### Cron schedules

The **Cron** tab runs the job at times of the clock, in your local time zone. It is for patterns such as "every day at 09:00" or "every 15 minutes on weekdays". You do not need to know cron. Use the builder:

1. **Start from** gives common patterns. A choice fills the six fields. It never starts a job. You can change any field after that. When the fields are not one of the patterns, the list shows **Custom**.
2. The six fields set when the job runs. The job runs when **all** fields match the time (with one exception for the two day fields, below). A field with `*` matches every value. Click a field to see help for it, with examples that you can type.
3. **Next 5 times** shows the next times of the pattern in your time zone. Read this list to check what your pattern means. It is the best explanation. It is only a preview: the job works out its own times when it starts. While the dialog is open, the builder works out the list again at least every 60 s.
4. **Start** works when all fields are valid and the list for the current fields has come (a short moment after your last edit). The switch **Publish once now** is off at first for Cron.

| Field | Values | Notes |
|---|---|---|
| Second | 0 to 59 | `0` means "at the start of the minute". |
| Minute | 0 to 59 | |
| Hour | 0 to 23 | 24-hour clock. To run once at 09:00, set Second to `0`, Minute to `0` and Hour to `9`. With `*` in Minute, `9` matches every minute from 09:00 to 09:59. |
| Day of month | 1 to 31 | Also `L`, `LW` and `15W`, alone in the field (see below). `?` alone means the same as `*`. |
| Month | 1 to 12, or `JAN` to `DEC` | |
| Day of week | 0 to 7, or `SUN` to `SAT` | 0 and 7 are both Sunday. 1 is Monday, and 6 is Saturday. Also `5L` and `1#2`, alone in the field. `?` alone means the same as `*`. |

What you can type in a field:

| Form | Example | Meaning |
|---|---|---|
| `*` | `*` | Every value. |
| One value | `5`, `MON` | That value only. |
| A range | `9-17`, `MON-FRI` | From the first to the last value, both included. The first value must not be after the last. A range that ends on Sunday is `MON-SUN` (the same as `1-7`). |
| A list | `0,15,30,45`, `SAT,SUN`, `MON-WED,FRI` | Any of the items. An item can be a value, a range or a step. No empty item. |
| A step | `*/15`, `0-30/10` | Every 15th value, or every 10th value from 0 to 30. A step needs `*` or a range: `5/15` is not accepted. |

Special forms (each stands alone in its field, with no list):

- Day of month: `L` is the last day of the month. `LW` is the last weekday (Monday to Friday) of the month. `15W` is the weekday nearest to the 15th, in the same month.
- Day of week: `5L` is the last Friday of the month. `1#2` is the second Monday of the month (the number after `#` is 1 to 5). A day name works too: `FRIL` and `MON#2`.

Names (`JAN`, `MON`) can use capital or small letters. The builder refuses these forms on purpose, and the field says "Not supported here.": `5#L`, `MON-FRI#2`, `5/15`, `+MON`, `15W20`, `JANFEB` and `L,LW`.

**The two day fields use OR.** If you set both **Day of month** and **Day of week** (neither is `*` or `?`), the job runs on a day when **either** matches. Example: `0 0 9 15 * MON` runs at 09:00 on the 15th of each month **and** on every Monday. Keep one of the two as `*` for the usual meaning.

**Paste and Copy.** **Copy** puts the six fields on the clipboard as one line, when all fields are valid. **Paste** reads the text of the clipboard. Spaces, tabs and line breaks separate the fields. Six fields (`second minute hour day month weekday`) fill the six fields. Five fields (the classic cron form without seconds) fill them with second `0`. The aliases `@hourly`, `@daily`, `@weekly` (Sunday), `@monthly`, `@yearly` and `@annually` fill the fields too. A text with another number of fields (for example a 7-field pattern with a year) changes nothing and shows a note.

Examples:

| Pattern | Meaning |
|---|---|
| `*/10 * * * * *` | Every 10 seconds. |
| `0 */15 * * * *` | Every 15 minutes, at second 0. |
| `0 0 9 * * MON-FRI` | At 09:00 on Monday to Friday. |
| `0 30 8 L * *` | At 08:30 on the last day of each month. |
| `0 0 12 * * 5L` | At 12:00 on the last Friday of each month. |

Rules of a Cron job:

- A job sends a time only if it is at most 2 s late. It never sends a time twice, and it never sends a burst. If the job misses a time (the computer slept, or the connection was down), it does not send that time later. The **skipped** count of a Cron job counts the times that were due when the job woke up and that it did not send (for example after a late wake-up, or with a full limit). This count does not include every time that the job missed in an outage or in a sleep.
- The job takes its times from a calculation in the background. It checks the clock of the computer at least every 60 s. If someone sets the clock, or the computer sleeps, the job works out its times again. If the clock goes **back** before the last time that the job ran or skipped, the job sends nothing until the clock passes that time. While it waits, the row says "Waiting: the clock went back".
- In a change to or from daylight saving time, a time in the skipped hour runs once, right after the gap. A fixed time in the repeated hour (for example `0 30 2 * * *`) runs once. A step such as `0 */30 * * * *` counts real elapsed time, so it runs every 30 real minutes in both changes.
- A pattern that never matches (for example 30 February) shows "This pattern never runs (no time found in the next years)." and **Start** stays off.
- A change of the time zone of the computer shows in the times within about 10 minutes.
- A job that starts at 12:00:01 does not send the 12:00:00 time. Use **Publish once now** to send the first message at once.

## Log messages to files

A log writes the messages that match a topic filter to a text file, for later analysis. Each log has its own file. A connection can have 5 logs.

Start a log in one of these ways:

- Subscription row **⋯**, then **Log to file…** (the filter of the row).
- Details pane **⋯**, then **Log to file…** (the topic, or `topic/#` for a topic that has subtopics).
- Command palette, **Log to file…** (you type the filter).

The dialog suggests a folder and a file name. Choose the fields and select **Start logging**. Tick **Also subscribe to this filter** if the filter is not covered by a subscription.

The **Logs** button in the status bar opens the **Logs** popover. A switch for each log turns it on and off. The **⋯** menu of a log has **Open file**, **Show in folder**, **Copy path**, **Edit…** (only while the log is off) and **Remove** (the file stays on disk). **Add log…** and **Turn all off** are at the bottom. The button shows "Logs: 1 problem" when a log has an error or lost messages. A log that fails turns off, and a notification shows the reason. The button shows "Log queue nearly full" when the queue is almost full.

A log writes one JSON object on each line (JSON Lines, `.jsonl`):

```json
{"ts":"2026-12-14T21:47:38.123+12:00","topic":"plant/line1/temp","payload":{"t":21.5,"unit":"C"}}
```

| Field | Default | Value |
|---|---|---|
| `ts` | on | The receive time in the local time of the PC, with the UTC offset. It is the time that the message list shows |
| `topic` | on | The topic of the message |
| `payload` | on | A JSON payload is a JSON value. Other text is a JSON string. A payload that is not valid UTF-8 is Base64 text, and the record also has `"payload_encoding":"base64"` |
| `qos`, `retain`, `size` | off | As received. `size` is the payload length in bytes |
| `props` | off | With props on: `content_type`, `response_topic` and `user` (the user properties). On MQTT 3.1.1, `props` is `null` |

Read the file with DuckDB or pandas:

```sql
SELECT * FROM read_json('file.jsonl', format = 'newline_delimited');
```

```python
pd.read_json(path, lines=True)
```

Limits:

- A log writes one record for each message that the app receives. Two overlapping subscriptions can give two records for one message. A log does not replay older or retained messages unless you subscribe again.
- When you choose an existing file as the destination, the app asks you to tick a box before it appends. A saved log reuses its path at each Connect without a new question. A file that another program creates after the check is appended to, too.
- A manual disconnect, or a connection that ends with no more retries, stops the logs and closes their files. **Connect** starts them again. A lost connection that the app retries keeps the files open.
- Stop a log before you move or delete its file.
- If the queue is full, the app drops messages and counts them. The count shows in the popover.
- Records that are still in the queue when you force-quit the app can be lost. A quit from the macOS Dock or an OS logout is best effort.
- A payload that is JSON with a lone surrogate escape is written as a JSON string of its text.

## Memory limit

The app keeps all messages inside one memory limit. The default is 128 MiB. The settings file accepts 32 MiB to 2 GiB. The palette and the status-bar memory menu offer 64 MiB, 128 MiB, 256 MiB, 512 MiB, 1 GiB and 2 GiB. A change applies at once and the app saves it.

When the store is full:

- The app removes the oldest data in batches, down to 90% of the limit. It removes the oldest history first, then the oldest list rows, then the oldest latest values.
- Rarely updated topics leave the tree when the topic count is near its cap.
- Saving a message never blocks. Above the limit plus 25%, the app drops new messages and counts them.
- The **Details** popover of the status bar shows the use against the limit, for example "34 MiB / 128 MiB", and the limit control. A limit of 1024 or 2048 MiB shows as "1 GiB" or "2 GiB". The status bar itself shows the memory only when it is above 80% of the limit.
- The Messages list keeps 10 000 rows at most. The status bar shows "N rows removed (memory limit)" when rows leave.

## Themes and appearance

- **Appearance:** System (default), Light or Dark. System follows the operating system.
- **Theme:** Default, Catppuccin, Solarized, Everforest, Flexoki, Mellifluous, macOS Classic, Joe, Tokyo Night. Each theme has a light and a dark variant. Tokyo Night uses the Default light variant.
- Use the settings menu (the gear in the title bar), or the command palette ("Appearance: …", "Theme: …"). Appearance, Theme, **Row height**, **Memory budget** and **Fresh topics** are submenus: point to one to see its choices. The settings menu also has **Commands…** and **Reset the layout**. The last item, **About MQTT Navigator…**, opens the About dialog (also "Help: About…" in the command palette). It shows the version, links (project page, release notes, issue tracker, the two licences, third-party notices) and three system facts: the operating system, the graphics adapter name with the drawing API (DirectX 11 on Windows, Metal on macOS, Vulkan or OpenGL on Linux) and the display scale. "software" after the adapter means that the CPU draws the window, for example in a virtual machine or over remote desktop. Then drawing uses CPU time and the window can be slower. The focus starts on **Close**. Use Tab to move between the links and buttons. Press Enter to open a link, and Esc to close the dialog. **Copy diagnostics** in the dialog copies the same report as the palette command. The dialog shows no host, profile, topic or path. On macOS, the app cannot read the adapter name, so the dialog shows "Metal" only and the report shows "Unavailable (Metal)".
- The app saves the choice and applies it before the first window.
- The layout follows the font size of the theme.

The theme files keep the licences of their projects. See [THIRD-PARTY-NOTICES.md](../THIRD-PARTY-NOTICES.md).

## Updates

- The app checks for a new version once at start. It has no timer. Use **Check for updates…** in the command palette to check at any time.
- To turn off the check at start, use "Turn off the update check at start" in the command palette.
- The check resolves the address of the latest published GitHub release once. Then it reads `latest.json` from that release. The file has a minisign signature, and the app verifies it. The app also checks the SHA-256 hash and the size of the download. It rejects an older or equal version.
- When an update is ready, the title bar shows "Update 0.2.0 ready". Select it, then **Restart to update** (or **Later**). The app never restarts by itself.
- The app keeps one previous copy. If the new version never opens a window, the next start restores the old one.
- **Windows (installer), AppImage, macOS app:** the app updates itself.
- **Version 0.1.0 on Windows:** the shortcut starts `mqtt-navigator-launcher.exe`. It still works: it starts `mqtt-navigator.exe`. A reinstall with the installer removes it.
- **A development build** (started from `target/`) never updates itself.
- **deb install, or a folder you cannot write to:** the app cannot update itself. The title bar shows "Update <version> available", for example "Update 0.2.0 available". Point at it to see why. Select it to open the release page. Install the new deb yourself.
- The update check is the only network traffic other than your broker. The app sends no telemetry.

### Upgrade from 0.1.x

- Version 0.2.0 reads the connections that 0.1.x saved. A connection without a Protocol uses MQTT 5, as before. A new connection uses MQTT 3.1.1.
- The first save by 0.2.0 writes settings schema 2.
- The macOS app needs macOS 15 or later.

### Go back to version 0.1.x

Version 0.1.x does not load a schema 2 settings file. It leaves the file unchanged, uses default settings and does not save. To use 0.1.x again, move or rename `settings.json` (see [Logs and diagnostics](#logs-and-diagnostics)), or delete it after you make a backup. Version 0.1.x then starts with default settings. You lose the connections and settings that 0.2.0 saved.

## Keyboard shortcuts

`Ctrl` is `Cmd` on macOS.

| Keys | Action |
|---|---|
| `Ctrl+K` | Command palette. Most actions are also here. Subscription actions (QoS, Options…, Retry, Remove) work on the subscription in Show only. Not in the palette: add a subscription, the publish QoS and Retain, Reconnect, and the connection sheet actions (Save, Export, Import, Delete). |
| `Ctrl+F` | Focus the filter |
| `Esc` | Close the top layer (menu, popover, dialog, sheet). In the filter: clear it. Else close the area that has the focus: the composer (the draft stays) or the details pane. The focus moves to the list. |
| `Ctrl+Shift+N` | New message (opens the composer) |
| `Ctrl+1` / `Ctrl+2` | Messages view / Tree view |
| `Ctrl+Enter` | Publish (in the composer) |
| `Ctrl+N` | New connection |
| `Ctrl+Q` | Quit |
| `Tab` / `Shift+Tab` | Next / previous control. In the composer, it moves focus and does not type a tab. |
| `Up` / `Down` | Select the previous / next row in the Messages list or the tree. Click a row first. The first key press selects the top row. |
| `Left` / `Right` | In the tree only: collapse / expand the selected topic |
| `Up`, `Down`, `Enter` (History tab) | Move the cursor, and show the row in the Message tab. Click the History list first. |

In a narrow window, `Enter` in the Messages list or the tree opens the details sheet for the selected row. In a wide window, it opens the details pane again after you close it. Pause, Edit and publish, Reply and Publish to this topic have no shortcut. Use the buttons or the command palette. Pane widths change with the mouse. "Reset the layout" is in the command palette.

## Command line options

```
mqtt-navigator [--host HOST] [--port PORT] [--tcp | --ws | --wss] [--insecure]
               [--ca FILE] [--user NAME] [--password-stdin] [--mqtt 3|5]
               [--sub FILTER[:QOS]]...
```

| Option | Meaning |
|---|---|
| `--host HOST` | Broker host. |
| `--port PORT` | Port, 1 to 65535. The default follows the transport. |
| `--tcp`, `--ws`, `--wss` | Transport. The default is TLS on port 8883. `--tcp` is not encrypted. |
| `--insecure` | Do not verify the server certificate. |
| `--ca FILE` | CA file (PEM). |
| `--user NAME` | User name. |
| `--password-stdin` | Read the password from the first line of the standard input, before the window opens. The app removes the line ending. An empty line means no password. |
| `--mqtt 3`, `--mqtt 5` | MQTT version. `--mqtt 3` is MQTT 3.1.1 and is the default. |
| `--sub FILTER[:QOS]` | A subscription. QoS is 0 or 1. Repeat the option for more. |
| `-h`, `--help` | Show the usage and exit with code 2. |

With options, the app makes a session connection called "Command line". The app never saves it or its password. A wrong option prints the usage and exits with code 2.

**Windows.** `mqtt-navigator.exe` is a windowed program. In a terminal, `--help` and error messages print in that terminal. The terminal does not wait for the app: the prompt comes back at once. Use `start /wait mqtt-navigator.exe ...` in `cmd` to wait. `--password-stdin` reads a piped standard input as on other systems.

There is no `--password PASS` option. A password in an argument shows in the process list (`/proc/<pid>/cmdline`) and in the shell history. The app prints a message and exits with code 2 if you use it.

Give the password in one of two ways:

```
printf '%s\n' "$PASSWORD" | mqtt-navigator --host b.example --user u --password-stdin
```

- `--password-stdin` is the safer way. The password does not show in the process list or in the shell history.
- The environment variable `MQTT_NAVIGATOR_PASSWORD` also sets the password. It is less safe: other programs of the same user can read the environment of a process, and a shell can keep it. `--password-stdin` wins if you use both. The variable has an effect only when you give other options.

Prefer a saved connection.

The environment variable `MQTT_NAVIGATOR_LOG` sets the log level (for example `MQTT_NAVIGATOR_LOG=debug`).

## Logs and diagnostics

The log folder is:

| OS | Folder |
|---|---|
| Windows | `%LOCALAPPDATA%\mqtt-navigator\logs` |
| macOS | `~/Library/Application Support/mqtt-navigator/logs` |
| Linux | `~/.local/share/mqtt-navigator/logs` |

- The log file is `mqtt-navigator.log`. It has a size cap of 5 MiB, plus one older file (`.1`). A crash writes a crash file in the same folder.
- Logs never contain payloads, passwords or keys.
- Use **Open the log folder** in the command palette to open it.
- Use **Copy diagnostics** in the command palette to copy a short report: version, operating system, CPU architecture, graphics adapter, connection state and counters. It has no connection, host, path, topic, payload or secret. Paste it in a bug report.

The settings file is `settings.json` in the `mqtt-navigator` folder of your system configuration folder (Linux: `~/.config`, macOS: `~/Library/Application Support`, Windows: `%APPDATA%`). The app keeps a damaged file as `.bad-<time>` and starts with defaults. A file from a newer version is not loaded and stays untouched. Version 0.2.0 writes settings schema 2. Version 0.1.x cannot read a schema 2 file: it does not change the file, uses default settings and does not save. A newer version shows this text when it meets a file it cannot read: "The settings file is from a newer version of MQTT Navigator (schema N). It was not changed. Default settings are in use, and changes are not saved." The app also does not save if it cannot read the file.

## Limits

- QoS 0 and QoS 1 only. The app does not support QoS 2. If a broker sends a QoS 2 message, the session ends with "The broker sent a QoS 2 message. This app supports QoS 0 and 1."
- MQTT 3.1.1 has no message properties, no reason codes, no subscription options and no session expiry. See [MQTT 3.1.1 connections](#mqtt-311-connections).
- The app finds a lost connection in about 2 times the keep alive, plus timer and shutdown delays (keep alive 60 s: at most 145 s).
- The largest incoming packet is 1 MiB. The app closes the connection if a packet is larger. One exception: on MQTT 3.1.1 the app checks the Remaining Length, so a packet with a non-minimal length encoding can be up to 3 bytes larger.
- After a very high message rate (far above 10 000 messages per second), the app can keep more memory than at a normal rate until it exits. In a Linux test it stayed the same over repeated overloads.
- No proxy support.
- No message export from the list. Use a log to write received messages to a file (see [Log messages to files](#log-messages-to-files)). Connection profiles export without their logs.
- No accessibility support for screen readers.
- One connection at a time.
- English only.

## Troubleshooting

### TLS errors

| Message | What to do |
|---|---|
| The server certificate is not trusted. Add its CA file, or turn off verification. | Set **CA file** to the CA that signed the broker certificate. For a test only, turn off verification. |
| The server certificate is for another host name. | Use the host name that is in the certificate. |
| The server certificate expired on …. Renew it, or turn off verification. | Renew the certificate on the broker. |
| The server certificate is not valid yet. Check the clock of this computer and of the broker. | Correct the clock. |
| The broker needs a client certificate. Add your certificate and key. | Set the client certificate and key. |
| The broker closed the connection during set-up. If the broker needs a client certificate, add one to the connection. | The app retries. If it keeps failing, set the client certificate and key. Some brokers (and Windows) hide the reason when they need a client certificate. Also check the address and the port. |
| The client certificate and key do not match. | Choose the key that belongs to the certificate. |
| The client key is encrypted. Enter the key passphrase, or use a key without a passphrase. | Type the passphrase in **Key passphrase**. |
| The client key passphrase is wrong, or the key is not valid. | Correct the passphrase, or choose another key. |
| The client certificate file has no certificate. / The CA file … has no certificate. | Choose a PEM file that has a certificate. |

The app does not retry after a certificate error. Fix the cause and connect again.

### Other connection problems

- **The broker refused the connection. Check the host and the port.** The broker is off, or the host or port is wrong. The app retries with growing waits (base 1 s to 30 s, real wait 0.8 s to 36 s).
- **The broker rejected the connection: …** The broker gave a reason. For a temporary reason (the server is not available, the server is busy, a quota is exceeded, the connection rate is exceeded), the app retries with growing waits. For any other reason, for example a wrong user name or password, a client that is not authorized or a ban, the app does not retry.
- **The broker closed the connection.** The connection dropped (for example a broker restart or a network cut). The app reconnects with growing waits. Select **Cancel** to stop.
- **The broker closed the connection: …** The broker sent a DISCONNECT with a reason. For a temporary reason, the app reconnects. For any other reason, the session ends as Failed and the app does not retry. Connect again after you fix the cause.
- **The broker sent a packet that is larger than the allowed size.** The broker sent a packet above 1 MiB. The app does not retry.
- **The broker sent data that is not valid MQTT 5.** The broker broke the MQTT 5 protocol. The app does not retry. (On MQTT 3.1.1 the text says "MQTT 3.1.1".)
- **This broker does not support MQTT 5. Set Protocol to MQTT 3.1.1.** Open the connection, set **Protocol** to MQTT 3.1.1, and connect again.
- **The broker sent a reply that is not MQTT 5. If the broker supports only MQTT 3.1.1, set Protocol to MQTT 3.1.1.** Do the same.
- **This broker does not support MQTT 3.1.1. Set Protocol to MQTT 5.** Set **Protocol** to MQTT 5.
- **The broker closed the connection before it accepted it. Check the address, the TLS settings and the Protocol.** The broker closed the connection before it sent a CONNACK.
- **The broker did not answer the connection request.** The broker sent no CONNACK in 10 s. The app retries with growing waits.
- **No answer from the broker after 10 s.** A subscribe or an unsubscribe got no answer. The row shows this text (for an unsubscribe: "Cannot unsubscribe from <filter>: No answer from the broker after 10 s."). Then the session fails with "The broker did not answer for 10 s. Connect again." Connect again.
- **No acknowledgement after 10 s.** A publish got no acknowledgement. The app ends the session in the same way: "The broker did not answer for 10 s. Connect again."
- **The connection closed (the broker did not answer, or the network failed).** The broker did not answer the keep-alive ping, or the network failed. The app reconnects with growing waits.
- **The broker did not read our data for 10 s.** The broker stopped reading while the app sent data. The app reconnects.
- **The broker stopped in the middle of a packet.** A packet started and did not finish. The app reconnects.

### The broker does not allow `#`

Some brokers reject the `#` filter. The row shows a reason, for example "Not authorized to subscribe." Remove `#`. Subscribe to a narrower filter.

### The "dropped" counter is above 0

The app received more messages than it could keep. The reasons are a very high message rate, or a full queue or store. The counter is red when it is not 0.

- Subscribe to a narrower filter.
- Raise the [memory limit](#memory-limit).
- Do not pause during a long flood.

### The window does not open

The app draws with the GPU (Vulkan on Linux). On a virtual machine or a remote desktop, the GPU can be missing. Install a software renderer (for example Mesa lavapipe on Linux). Check the log folder for an error. The app was checked on Linux with the Mesa lavapipe driver. Windows (WARP), virtual machines and remote desktops are not checked.

### More help

Open an issue on GitHub. Add the output of **Copy diagnostics**. Do not add payloads or passwords. For a security problem, read [SECURITY.md](../SECURITY.md).
