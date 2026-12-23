# Agent and contributor guide

## Commands

Install the tools (latest stable Rust, latest cargo-deny, cargo-llvm-cov) with [mise](https://mise.jdx.dev): `mise install`.

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets --all-features -- -D warnings
cargo test --workspace
cargo deny check
cargo run --release            # start the app
```

There are two test tiers. The CI tier is essential and fast. The local tier is comprehensive and can be slow.

Broker tests need Docker. They run in parallel. See [tests/broker/README.md](tests/broker/README.md).

```bash
# CI tier. The Linux job also runs clippy with --all-features.
# Windows and macOS run `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` only.
tests/broker/up.sh mosquitto   # the two Mosquitto services (18830-18838, 18860)
cargo test --workspace -F navigator-core/broker-tests,navigator-app/broker-tests
tests/broker/down.sh

# Local tier: also EMQX and HiveMQ CE, and every test that has #[ignore = "local tier: ..."]
tests/broker/up.sh             # all brokers
cargo test --workspace -F navigator-core/broker-tests,navigator-app/broker-tests -- --include-ignored --skip soak_with_broker_restarts --skip ten_thousand_messages_per_second_through_net_and_store --skip long_run_two_million_messages
LOAD_WARMUP_SECS=15 LOAD_SECS=60 cargo test --release -p navigator-core --features broker-tests --test load_ci -- --ignored --nocapture ten_thousand_messages_per_second_through_net_and_store --exact
tests/broker/down.sh
```

`LOAD_WARMUP_SECS` (default 60) and `LOAD_SECS` (default 300) set the load test time. CI runs the load test on each push to `main` (10 s and 30 s). The weekly workflow `local-tier.yml` runs the local tier and the load test.

Coverage (cargo-llvm-cov, with the brokers up). Use a separate target directory.

```bash
export CARGO_LLVM_COV_TARGET_DIR=$PWD/target/llvm-cov
# CI tier (only Mosquitto needed)
cargo llvm-cov --workspace -F navigator-core/broker-tests,navigator-app/broker-tests --ignore-filename-regex 'gui_round_trip|/tests/' --summary-only
# Local tier (all brokers)
cargo llvm-cov --workspace -F navigator-core/broker-tests,navigator-app/broker-tests --ignore-filename-regex 'gui_round_trip|/tests/' --summary-only -- --include-ignored --skip soak_with_broker_restarts --skip ten_thousand_messages_per_second_through_net_and_store --skip long_run_two_million_messages
```

Fuzz and soak tests run on a local machine only, not in CI. Run them before a release that changes parsing, the network or the store.

```bash
# Fuzz (nightly Rust and cargo-fuzz). A crash stops the loop with an error. The input goes to fuzz/artifacts.
(cd fuzz && for t in decode_render:60 parse_hex:20 topic_matches:20 log_minify:20 profile_import:60; do cargo +nightly fuzz run "${t%%:*}" -- -max_total_time="${t##*:}" || exit 1; done)
# Soak: 1 h at 500 msg/s with 6 broker restarts (SOAK_SECS, SOAK_RATE). The broker stops also after a failure, and the status of the test stays.
(tests/broker/up.sh mosquitto && cargo test --release -p navigator-core --features broker-tests --test soak -- --ignored --nocapture; s=$?; tests/broker/down.sh; exit $s)
```

## System packages

- Linux (Ubuntu 24.04): `sudo apt install gcc g++ clang pkg-config libfontconfig-dev libwayland-dev libxkbcommon-x11-dev libx11-xcb-dev libssl-dev libzstd-dev libvulkan1 perl make`
- Windows 10+: Visual Studio 2022 Build Tools with "Desktop development with C++", the MSVC Rust toolchain, CMake, Strawberry Perl and NASM (for vendored OpenSSL).
- macOS 15+: Xcode Command Line Tools.

## Rules

### Writing

- Write all documents, comments, UI text and commit messages in ASD-STE100: short sentences, active voice, one instruction for each sentence.
- Use progressive disclosure: README → ARCHITECTURE → `docs/`. Put details in the deepest page that needs them.

### Clean room

- mqtt-pathfinder (CC BY-ND 4.0), Argus (AGPL-3.0) and mqtt-viewer (GPL-3.0) are references for behaviour and ideas only.
- Do not copy their code, text, icons or other assets.

### Engineering

- Do the simplest thing that meets the requirement. Add no dependency without a reason in the PR.
- Use the latest release of every dependency, tool and GitHub Action. `Cargo.lock` records the exact versions. Dependabot proposes updates every week. Do each major upgrade (for example gpui-kit) in its own commit.
- Do not use `unwrap()` in production paths. Use `expect("reason")` only for real invariants.
- Use `thiserror` in `navigator-core` and `anyhow` in `navigator-app`.
- `navigator-core` must not depend on gpui. `unsafe` is forbidden in core. Each `unsafe` block in the app needs a `// SAFETY:` comment.
- QoS 2 must not be expressible. The app does not support it (a product decision; the `Qos` type has two values). A broker QoS 2 message ends the session with a plain text.
- The MQTT client is `ntex-mqtt` (ADR 0006). Use it only in `navigator-core/src/net.rs` and its submodules. Set every deadline in our code. Run the fake-broker and broker tests on each ntex update.
- Never block the net thread on the UI. Every queue has a bound.
- Be event-driven. Do not write polling loops or periodic timers that run when the app is idle. A timer must start from an event and stop when its work is done.
- Do no blocking I/O on the UI thread (files, keyring, DNS, certificates, network). Run it in the background and send the result back as an event.
  - One exception: the panic hook writes the crash file synchronously. A panic on the UI thread ends the app, and a background write would often be lost before the process exits. A contained panic (for example in the net thread) also runs the hook; that write is small, rare and not on the UI thread.
- Keep every UI-thread task within the frame budget (≤ 4 ms of merge work in each frame). Time-slice long work or move it off the UI thread.
- Never log payloads, passwords or keys. One exception: a message log file that the user starts and chooses ([ADR 0011](docs/adr/0011-message-log-files.md)) holds payloads. Diagnostics never do.

### gpui-kit

- Depend only on `gpui-kit`, with its default features and `tree-sitter` (JSON highlighting in the composer and the details pane, [ADR 0007](docs/adr/0007-json-highlighting.md)). Add no other feature. Import with `use gpui_kit::*;`.
- Build the UI from gpui-kit components. Do not use a webview or web UI (`gpui-webview`, `gpui-shell`). Follow [docs/ui-design.md](docs/ui-design.md).
- Use only theme tokens (`cx.theme()`). Do not put raw colour values in components.
- Do not invent APIs. Read the pinned source or <https://gpui-kit.com/component/{name}.md>.
- Call `gpui_kit::init(cx)` before you open a window.
- Use stable `ElementId`s from domain data (for example a topic id), not list indexes.
- Use `RenderOnce` for stateless parts and `Entity<State>` for stateful parts.

### Process

- `main` is protected. Make every change on a branch and merge it with a pull request. Do not push to `main`.
- Each phase ends with a report in `docs/plans/phase-N-verification.md` and a read-only Codex review.
- Report only checks that you actually ran.

### Tests

- Test against a real broker first (`tests/broker/`). Use the fake broker (`crates/navigator-core/tests/common/fake.rs`) only for faults that a real broker does not make. Do not write a second fake of a real broker.
- Each test uses its own topics and client IDs, so the tests run in parallel. Use the `RwLock` of the file for a test that restarts a broker.
- Tests may set short `NetLimits.timers`. Keep one test for each limit with the shipped value.
- Two tiers. A test that takes more than about 5 s alone, needs a second broker (EMQX, HiveMQ), is a performance test, injects a fault that rarely changes, checks a layout detail, or repeats a case that CI runs, is in the local tier.
  - A test with a real broker gets `#[ignore = "local tier: <reason>"]`.
  - A test with no broker gets `#[cfg_attr(feature = "broker-tests", ignore = "local tier: <reason>")]`. The Windows and macOS jobs have no broker, and they still run it.
- The Linux job keeps six short `net_fake` cases: a missing PINGRESP, a stalled write, a silent CONNACK, a disconnect during a half frame, a too large frame and a black-hole dial. The other short `net_fake` cases run in the Windows and macOS jobs and in the local tier. Run the local tier on each ntex update.
- Known gap: no window test drops the broker connection. `net_mosquitto` tests the reconnect at the net level.
- Shipped-value timer tests live in the local tier. Each one has a short `short()` counterpart that isolates the same timer (the other timers are long). The counterpart runs in CI: on Linux, or on Windows and macOS only.
- A new UI flow gets a `gui_round_trip` test that clicks (`click(cx, selector)`) and presses keys, with a real broker. It does not call methods of `Navigator`. Add a `debug_selector` to a control that has none.
