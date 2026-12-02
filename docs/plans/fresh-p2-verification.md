# Fresh topics and tree sort: P2 verification

Plan: [2026-12-02-topic-freshness-and-tree-sort.md](2026-12-02-topic-freshness-and-tree-sort.md), sections 2.2, 5 and 6.4 (P2: static sorts, the published view, the scroll anchor).

P2 has three commits: a84c2c6 (the store side of the 4 static orders), b3ec5c4 (the published view), 04ae627 (the Sort menu and the scroll anchor).

## Gates (all run on the branch `feat/fresh-topics-sort`, at 04ae627)

- `cargo fmt --all --check`: pass.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`: pass.
- `cargo test --workspace`: pass (navigator-app 258, navigator-core lib 213 with 1 ignored, all other targets pass).
- `cargo test -p navigator-app --features broker-tests gui_round_trip`: 59 of 59 pass, real Mosquitto on port 18830.
- Load test, `LOAD_WARMUP_SECS=15 LOAD_SECS=60`, release: 10 001 msg/s, 0 missing, 0 duplicates, 0 drops. Merge p99 1.51 ms, max 1.68 ms. RSS growth under 1 MB.

## Reviews

- b3ec5c4: one Gemini round (5 findings), then five Codex rounds (7, 6, 1, 1, 0 findings). All the findings are in the frame budget of the held walk, the removal pass and the paused snapshot.
- 04ae627: four Codex rounds (9, 9, 6, 3 minor findings). Round 2 led to a new design of the anchor: the anchor is the last painted viewport. It replaced four sample points with one record.

## Visual check (Xvfb, debug build, real Mosquitto)

- Dark and light: the Sort button is in the Tree toolbar after the filter. The tooltip reads "Sort topics: New topics at the top". The menu has 4 items, and only the current one has a check.
- Name Z to A and Name A to Z give the expected order.
- Paused: a new choice shows "(at Resume)" and the order on screen does not change. Resume applies it. The settings file holds the choice (`"tree_sort": "name_asc"`).
- At the top of the list, a new topic shows at the top, and the rows below move down.
- Scrolled down: 21 new topics came above the viewport during a lossless recording of 8 s at 10 captures each second (80 captured frames). The top visible row stayed at the same pixel position in all 80 captured frames.
- A sort change near the end of the list keeps the anchor topic where the new scroll range lets it stay. Otherwise the list stops at its end (expected clamp).

## Accepted ceilings

- Pause freezes the view at the moment of Pause. Topics that wait for a held rebuild can show in the frozen view.
- A walk that needs its own frame holds the merge at most once for each walk. With a hidden window, another view, or a draw that does not come, the merge runs normally and the walk runs as one long frame at the next draw.
- A node watermark crossed inside one allocation can give one removal pass with no reserved time. The reserve of the removal pass is capped at 1.6 ms and at half of the ingest time.
- User-action walks (a filter result, Resume) can take one long frame, as the filter rebuild did before.
- A wheel fling longer than the recorded rows (32 above the viewport plus the viewport) keeps the pixel offset.
- A filter scan that parks with an exhausted budget can give a paused snapshot with few rows.

## Not done

- A real change of the display scale has no automatic test. A test changes the font size instead.
- Some reveal paths have no GUI test: the reveal kept during a filter scan, and the reveal dropped when its topic is evicted.
- The decision to skip a merge for a walk frame and the restore of the held message are tested only as pure functions. The path through `allocate()` needs a real window.
