# ADR 0011: Message log files may hold payloads

Status: accepted (2026-12-15). Owner requirement: the user can write received messages to files for later analysis.

## Context

- AGENTS.md says "Never log payloads, passwords or keys". The diagnostic log and the crash file follow this rule. Their texts can go into a bug report.
- The message log feature writes the topic and the payload of each received message to a file. The user asks for this, and the user chooses the file.

## Decision

- A message log file is user data, not a diagnostic. It can hold payloads and MQTT 5 properties, because the user turned these fields on or left them on. It never holds a password or a key.
- The diagnostic log, the crash file, notifications, error texts and the "Copy diagnostics" text never hold a payload or a property. This did not change. An error of the log writer gives a plain text, never the data of a message.
- The writer refuses the files of the app (the settings and the diagnostic logs), so a message log cannot grow into them.
- The export of connections leaves out the log rules, because they hold local paths.
- A new file is private (mode 0600 on Unix). An existing file keeps its mode.
- The dialog checks once whether the chosen file exists, and the user must agree to add the records at its end. The writer always opens with append and create. Limit: if another program creates the file after the dialog check, the log appends to it.

## Consequences

- AGENTS.md has one exception line for this feature.
- The user guide says that a log file can hold the data of the messages.
