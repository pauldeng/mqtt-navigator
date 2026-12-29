# MQTT Navigator

MQTT Navigator is a fast native desktop app to inspect MQTT traffic. It shows a live topic tree, message values and history. It supports MQTT 3.1.1 and MQTT 5. It publishes messages with MQTT 5 properties. It runs on Windows 10 or later, Ubuntu 24.04 and macOS 15 or later.

![MQTT Navigator, dark theme: the topic tree with a selected temperature topic, and its JSON value in the details pane.](assets/screenshots/main-dark.png)

![MQTT Navigator, light theme: the topic tree, and the message history of the selected topic.](assets/screenshots/main-light.png)

> Status: version 0.2.17 is released (MQTT 3.1.1 and MQTT 5). See [the changelog](CHANGELOG.md).

## Features

- **Subscribe.** Add and remove topic filters while connected. See messages in a live topic tree or in a newest-first message list.
- **MQTT 3.1.1 and MQTT 5.** Choose the Protocol in each profile (a new profile uses MQTT 3.1.1). With MQTT 5, set No Local, Retain As Published and Retain Handling for each subscription.
- **Publish.** Send messages with QoS 0 or 1, retain, and (MQTT 5) properties. See the broker acknowledgement.
- **Scheduled publish.** Repeat a message at an interval (**Every**) or at clock times (**Cron**). Jobs last for the session only.
- **Retained messages.** Show only retained topics. Delete the retained message of one topic, or all known retained messages below a topic.
- **Pause.** Freeze the view while the app continues to receive messages inside the memory limit.
- **Log to files.** Write the received messages of a topic filter to a JSON Lines file. A connection can have 5 logs.
- **Broker information.** See the values from the broker CONNACK. For Mosquitto, see a summary of the `$SYS` statistics.
- **Import.** Read the connections of MQTT Explorer, or a Navigator export file. Secrets are not imported.
- **Command palette and command line.** Press `Ctrl/Cmd+K` for most actions. Start a session connection with [command line options](docs/user-guide.md#command-line-options).
- **Themes.** System, light or dark, with nine colour themes.
- **Updates.** Signed updates from GitHub Releases. The deb package does not update itself. You can turn off the check at start.

## Key properties

- Native Rust app (gpui-kit). It starts fast and uses little CPU and memory.
- Memory has a fixed budget (default 128 MiB, up to 2 GiB). A message flood cannot make the app grow without limit.
- TLS is on by default, with certificate checks. Passwords go into the system keyring.
- No telemetry.

## Limits

- QoS 0 and QoS 1 only. The app does not support QoS 2.
- MQTT 3.1.1 has no message properties, no reason codes, no subscription options and no session expiry. A message that you publish with MQTT 3.1.1 can be at most 1 MiB.
- The incoming packet limit is 1 MiB. See [Limits](docs/user-guide.md#limits) for the MQTT 3.1.1 exception.
- One connection at a time.
- Keep alive 0 turns off the detection of a silent broker, unless an MQTT 5 broker sets its own keep alive.
- After a very high message rate, the app can keep more memory than at a normal rate until it exits. The memory stays bounded.
- The macOS app needs macOS 15 or later.
- Windows and macOS files are not signed with a trusted publisher certificate or notarized. The first start needs one extra step. See [the install steps](docs/user-guide.md#install).
- Version 0.1.x cannot read the settings of 0.2.0. See [the user guide](docs/user-guide.md#go-back-to-version-01x).

## Install

Download the installer or package for your system from [GitHub Releases](https://github.com/pauldeng/mqtt-navigator/releases). Read the [user guide](docs/user-guide.md) for the steps on Windows, macOS and Linux.

## Coming from MQTT Explorer?

1. Select **Add a connection** at the left of the title bar. If you have saved connections, open the connection menu and select **Manage connections…**.
2. Select **Import**, then **Import from MQTT Explorer…**.
3. If the app finds the MQTT Explorer file, select **Import**. To use another file, select **Choose file…**. If the app finds no file, choose it in the file picker.
4. For each connection, type the password and add the certificate files again. Select **Save**, or **Save and connect** to use the connection now.

Limits:

- Passwords and certificate files are not imported.
- A QoS 2 subscription becomes QoS 1.
- Imported connections use MQTT 3.1.1.
- A connection that is not valid is skipped.
- The Microsoft Store version of MQTT Explorer uses another folder. Choose the file yourself.

See [Import from MQTT Explorer](docs/user-guide.md#import-from-mqtt-explorer).

## Build from source

Requirements: the latest stable Rust (`rustup update stable` or `mise install`). On Linux, install the system packages in [AGENTS.md](AGENTS.md#system-packages).

```bash
cargo run --release
```

To build the installers, see [docs/release.md](docs/release.md).

## More information

- [docs/user-guide.md](docs/user-guide.md): install and use the app.
- [ARCHITECTURE.md](ARCHITECTURE.md): how the app works.
- [AGENTS.md](AGENTS.md): commands and engineering rules.
- [SECURITY.md](SECURITY.md): how to report a security problem.
- [docs/](docs/): decisions, plans and the feature checklist.

## License

Use MIT or Apache-2.0, at your option. See [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE).
