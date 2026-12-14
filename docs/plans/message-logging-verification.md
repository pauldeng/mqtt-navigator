# Message logging: verification report

Design: [2026-12-14-message-logging.md](2026-12-14-message-logging.md). This report lists the checks that were run. Date: 2026-12-15.

## Gates

- `cargo fmt --all --check`: clean.
- `cargo clippy --workspace --all-targets -- -D warnings`, and with `--all-features`: clean.
- `cargo test --workspace -F navigator-core/broker-tests,navigator-app/broker-tests --locked` (Mosquitto up): app 310 passed, 2 ignored; core lib 261 passed, 5 ignored; broker_compat 8; broker_matrix 21; net_fake 34; net_mosquitto 30; the other suites passed. One run showed a failure in `broker_compat::mosquitto::persistent_session_keeps_queued_message`. It passed in two later runs. The cause is not found.
- `cargo deny check`: advisories, bans, licenses and sources ok.

## Load test (local tier, release)

Commands (release, one test name at a time, Mosquitto up, in sequence). Each variant has its own topic prefix (`load`, `load-logs5`) and its own client IDs:

```
LOAD_WARMUP_SECS=10 LOAD_SECS=30 cargo test --release -p navigator-core --features broker-tests --test load_ci -- --ignored --nocapture ten_thousand_messages_per_second_through_net_and_store --exact
LOAD_WARMUP_SECS=10 LOAD_SECS=30 cargo test --release -p navigator-core --features broker-tests --test load_ci -- --ignored --nocapture ten_thousand_messages_per_second_through_net_and_store_with_five_logs_on --exact
```

10 000 msg/s, 10 000 topics, 100-byte payloads. The "on" variant turns the feed on and drains the log queue on a thread. The thread encodes each record with `logfmt::encode_record` and writes it with one `write_all` to 5 files. All 5 filters (`#`, `load-logs5/#`, `load-logs5/+/#`, `+/#`, `+/+`) match every message. The CI and weekly workflows run only the first test (`--exact`).

| | sent | received | missing | drops (net / event / store / log) | merge p99 | merge max | RSS growth |
|---|---|---|---|---|---|---|---|
| Logs off | 400 300 | 400 300 | 0 | 0 / 0 / 0 / 0 | 1.46 ms | 1.84 ms | 0.49 MB |
| 5 logs on | 400 200 | 400 200 | 0 | 0 / 0 / 0 / 0 | 1.47 ms | 3.94 ms | 0.67 MB |

With logs on, the writer thread wrote 2 001 000 records (5 for each message). Each figure is one sample of one run. A repeat can differ; the merge max and the RSS growth are not stable enough to compare from one run each.

## Visual checks

Real window, dark and light, 1100x800 and 960x600. Images are in `/tmp/claude-1000/s/626343670752/scratchpad/mlogvis/`:

- `{dark,light}-1100x800-two-status.png`, `-two-popover.png`, `-two-dialog-new.png`, `-two-dialog-existing.png`: two logs on.
- `{dark,light}-1100x800-err-status.png`, `-err-popover.png`, and `-960x600-err-status.png`, `-960x600-err-popover.png`: a log with an error.
- `fix-{dark,light}-{free,exists}.png`: the dialog for a free file name and for an existing file.

The popover, the dialog and the status bar button were judged by hand and by the reviewer. The notification for a failed log (fix round) has no screenshot and no test of its own.

## Codex review rounds (read-only, before each commit)

- Design: rounds 1 to 9. Round 10 was cut off (usage limit) before a verdict.
- C1 and C2: rounds 1 to 3.
- C3 and C4: rounds 1 to 3, and one fix round. The fix round changed: a manual disconnect stops the logs (test: log on, Disconnect, rename the file, Connect, publish: the new file at the configured path gets the record, the renamed file does not); the folder text is used as typed; queue drops count from the start of the current connection; a log that turns off shows a notification with the filter and the error.

## Open owner checks

- Windows: build and run (file locks, long paths, Browse, Open file, Show in folder).
- macOS: build and run (Dock quit).
- By hand on any OS: Browse, Open file and Show in folder.

## Documented limits

See "Log messages to files" in [the user guide](../user-guide.md): 5 logs for each connection; a new destination that exists needs the tick box, and a saved log reuses its path without a new question; a file that another program creates after the check is appended to; stop a log before you move its file; records in the queue can be lost at a force quit; quit from the macOS Dock or an OS logout is best effort; no replay of older or retained messages unless you subscribe again; a full queue drops messages and counts them.
