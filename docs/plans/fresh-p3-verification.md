# Fresh topics and tree sort: P3 verification

Plan: [2026-12-02-topic-freshness-and-tree-sort.md](2026-12-02-topic-freshness-and-tree-sort.md), section 6 (P3: recency sorts).

P3 has two commits. 09a7ae3 has the store side: the recency lists, the step and pause in a recency sort. The next commit has the app side: the gate, the hold, the step timer and the Reorder submenu. This report is part of that commit.

## Gates (all run on the branch `feat/fresh-topics-sort`)

- `cargo fmt --all --check`: pass.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`: pass.
- `cargo test --workspace`: pass (navigator-app 263, navigator-core lib 241, all other targets pass).
- `cargo test -p navigator-app --features broker-tests gui_round_trip`: 64 of 64 pass, 3 runs in a row, real Mosquitto on ports 18830 and 18860.
- Load test, `LOAD_WARMUP_SECS=15 LOAD_SECS=60`, release, `LOAD_SORT=recent_first`: 10 002 msg/s, 0 missing, 0 duplicates, 0 drops. Merge p99 1.60 ms, max 3.76 ms. RSS growth 0.68 MB. The load test does not draw, so it runs no steps.

## Step walk time (release, unit test, the fastest of 5 runs)

| Case | Walk time |
|---|---|
| 100 020 visible rows | 0.91 ms (9 ns for each node) |
| 189 914 nodes visited (just below the 95 % mark of the 200 000 cap), sparse filter, 14 visible rows | 1.26 ms |

Both are below the 4 ms frame budget. The cost limit is 50 × the last walk time. After a walk at 100 020 rows, the gap is about 49 ms, so Instant (250 ms) is the limit in practice.

Node grows from 272 to 288 bytes (the recency links). The memory charge includes it.

## Reviews

- 09a7ae3: four Codex rounds. Round 1 had 10 findings, round 2 had 4 High and 2 Minor, round 3 had 2 High and 1 Minor, round 4 had 1 High and 1 Minor. The last High: a filter edit during the first paused snapshot under a tight budget. The first snapshot can use the memory that the replacement snapshot needs, so the replacement parks. Plan section 3 says that the store charges both snapshots and parks a restart that does not fit. So this is accepted.
- App side: three Codex rounds. Round 1 had 2 High, 3 Medium and 3 Low entries (4 issues). Round 2 had 3 Minor. Round 3 checked the last fixes and this report. All the round 1 and round 2 items are fixed. The round 3 items about more than one mouse button are accepted (below).

## Visual check (Xvfb, debug build, real Mosquitto)

- Dark and light: the Sort menu has 6 sort items. In a recency sort, it also has a seventh item, "Reorder". Its submenu has Instant, 1 s, 2 s (checked by default), 3 s and 5 s.
- I recorded 10 s without loss in "Recently updated first" at 2 s. A message went to a random topic of 12 each 0.2 s. I compared the pixels of the name column with a method that ignores the colour. The order changed 5 times, at 0.610 s, 2.593 s, 4.678 s, 6.661 s and 8.695 s (the frame times of the video): 1.98 s to 2.09 s apart. Between the reorders, only the counts and the fresh colour changed.

## Accepted ceilings

- One synchronous walk for each step (measured above).
- In a recency sort, `row_place` scans the rows linearly. Expand, collapse and a reveal use it.
- A step that an allocation reserved can publish in the draw that GPUI makes just before it dispatches a key. The key then acts on the order that this draw painted.
- While the first paused snapshot builds, an expansion changes the chevron before the child rows change. A follow-up snapshot runs after the first one installs.
- A paused filter change under a tight budget keeps the old snapshot until a budget change, a new filter edit, Clear or Resume (plan section 3).
- More than one mouse button: the Back and Forward buttons share one bit, so the release of one can end the hold of the other. On Wayland, a move after the release of one button can report no button while another button is still down, and it then ends the hold. The hold of a normal click and drag is not affected.

## Not done

- One test sends a synthetic `ScrollEvent`. Physical wheel and trackpad input is not tested.
- A real scroll-bar drag, the release on window deactivation, the 30 s fallback and a second mouse button have no automatic test.
- The P3 load test with steps is not run (a drawing window under 10 000 msg/s with idle-topic eviction). The load test has no window.
- A pointer click on the Reorder submenu is not tested. The keyboard path is tested.
