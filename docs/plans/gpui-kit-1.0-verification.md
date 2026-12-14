# gpui-kit 1.0 verification report

Branch `chore/gpui-kit-1.0`. Plan: [2026-12-14-gpui-kit-1.0.md](2026-12-14-gpui-kit-1.0.md).

## Gates (C1 and C2)

| Check | Result |
|---|---|
| `cargo fmt --all --check` | ok |
| clippy, with and without `--all-features` | ok |
| `cargo deny`: advisories, bans, licenses, sources | ok |
| `cargo check --locked`, root and fuzz | ok |

## Tests

| Tier | Result |
|---|---|
| CI tier (Mosquitto) | 275 app tests (with GUI round trips) and 238 core tests passed. This was before the guard test. With it: 276 (the run of commit ab14767 after the guard test was added: 276 passed, 2 ignored). |
| Local tier (Mosquitto, EMQX, HiveMQ; AGENTS.md command with the three `--skip`) | app 278, core 242, broker_compat 24, broker_matrix 21, net_fake 54, net_fd_leak 1, net_keepalive_tasks 1, net_mosquitto 26, net_system_ca 2, navigator-update unit 10, contract 21, release_key 1, swap_compat 4, swap_protocol 14. No failures. |

## Load test

`LOAD_WARMUP_SECS=15 LOAD_SECS=60`, release build.

| Metric | Value |
|---|---|
| Sent | 750700 at 10001 msg/s |
| Received | 750700 |
| Missing, dup, net_drops, event_drops, store_drops | 0 |
| Merge slices | p99 2.13 ms, max 5.81 ms |

## Build, start and idle

| Check | main | branch |
|---|---|---|
| Release binary, Linux x86_64, `--locked` | 51,229,912 bytes | 50,330,680 bytes (-1.8 %) |
| Time to first frame, Xvfb with software EGL, 5 runs alternating, median | 237.9 ms | 232.3 ms (noise) |
| Idle, 20 s: voluntary context switches | about 65-67 per second | about 65-67 per second |

No idle metric lines on either.

## Visual check

Xvfb, main against branch, dark and light, 100 % and 150 % (`GPUI_X11_SCALE_FACTOR=1.5`). The images are pixel-identical at 3 % fuzz. Two differences: the JSON indent guides in the details pane (upstream fix), and a colour fade of a fresh topic (timing).

## Keyboard and input

- Tab and Shift+Tab through the connection sheet: ok.
- Message and History tabs with the arrow keys: ok.
- Protocol Select opens on the committed value. Escape keeps it.
- Ctrl+K palette: ok.
- Paste of "a/b⏎c" gives "a/b c" in the composer topic (`mosquitto_sub` received "a/b c") and in the subscription filter.

## JSON

- Large JSON (691 KB compact): Show all, then Show more 9 times. Highlighting works past 256 KiB. No visible freeze.
- Composer: valid, then invalid, then valid JSON: ok.
- Composer double scroll (gpui-kit #4759 focus reveal): none. Tab into a hidden middle row scrolls just far enough to show it; there is no second scroll. A guard test covers it.

## Accessibility (AT-SPI on Xvfb, branch against main)

| Item | Result |
|---|---|
| Inputs | one node each (same) |
| Masked password | hidden (same) |
| Settings, Clear and connection buttons | named now (were unnamed) |
| Connection sheet | dialog with its title (was no node) |
| Tabs | position and count (were none) |
| Select list items | named (were unnamed) |
| Not seen on either | Select expanded state; transport tabs have empty names; inputs are named by their placeholder |

## Open checks (owner)

Windows, macOS, a real X11 and Wayland session with a GPU, IME, Narrator, VoiceOver.

## Reviews

- Plan: Codex rounds 1-2, Gemini rounds 1-2 (AGREE).
- C1: Gemini AGREE.
- C2: Codex AGREE.
