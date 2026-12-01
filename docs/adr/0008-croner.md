# ADR 0008: Cron patterns with `croner`

Status: accepted (2026-12-01). Owner decision: scheduled publish has a Cron kind, with a seconds field and a builder for beginners.

## Context

- A Cron job needs a parser for cron patterns and a function for the next times. It must work in the local time zone and follow clear rules in the daylight saving time (DST) changes.
- The app already has `jiff` 1 (the local UTC offset). A second time library would be more code and more size.
- We want `L`, `W` and `#` (last day, nearest weekday, nth weekday), the aliases (`@hourly` and others) and an optional seconds field.

## Alternatives (checked 2026-11-27)

| Crate | Time library | Why not |
|---|---|---|
| `cron` 0.17 | `chrono` (required) | No `L`, `W` or `#`. The seconds field is required. A second time library. |
| `jiff-cron` 0.3 | `jiff` 0.2 | A small fork of `cron`. A repeated DST hour fires twice. It needs `jiff` 0.2, and we have `jiff` 1. |
| `cron-parser` 0.13 | `jiff` 1 | 5 fields only. |

## Decision

- Use `croner` 5.0.1 (MIT) in `navigator-app` with `default-features = false` and the features `std` and `jiff`. It uses `jiff` 1 (one `jiff` 1 in `Cargo.lock`). It does not turn on `chrono`.
- The parser uses `Seconds::Optional` and `Year::Disallowed`. The default OR rule for the two day fields stays. The default DST rule stays: a time in a skipped hour fires once after the gap, a fixed time in a repeated hour fires once, and an interval pattern (`*/30`) fires on real instants. Unit tests check this with fixed time zones.
- We put an allow-list check before `croner`. It converts month and day names to numbers, so `croner` never reads a name. `croner` 5.0.1 reads some odd tokens in silence (`JANFEB` as December, `L,LW`). The check refuses these, and `5#L`, `MON-FRI#2` and `5/15`, on purpose. So `croner` misreads nothing without a notice. We also parse each field alone, so an error shows under the right field.
- We do not use `describe()`. It can overstate a pattern. The builder shows the next 5 times instead.
- We use no scheduler crate. The one scheduler task of the app (see ARCHITECTURE.md, "Event-driven design") already sleeps until the earliest due time.
- The background executor computes the next times. `jiff` reads the system time zone from disk when its 5-minute cache ends. That must not happen on the UI thread.

## Consequences

- One new crate (`croner`). `cargo deny check` passes.
- A time zone change shows within about 10 minutes (the cache of `jiff` and our refresh every 5 minutes).
- The pure rules (fields, checks, times) are in `crates/navigator-app/src/cron.rs`. The job rules are in `schedule.rs`.
