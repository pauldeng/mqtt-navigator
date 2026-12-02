# Plan: fresh topics and tree sort

Status: final (2026-12-02), approved by the owner on the condition "if Codex finds only minor issues, fix them and start". Codex round 1 (11 findings) went into draft 2, round 2 (12 findings) and the owner answers into draft 3, round 3 (12 findings) into draft 4, and round 4 (12 findings, triaged) and the owner request "the app must not flicker" into draft 5, and round 5 (8 findings) and the owner question about stale timers into draft 6, the owner answers to draft 6 into draft 7, round 6 (6 findings) into draft 8, round 7 (7 findings) into draft 9, round 8 (6 findings) into draft 10, round 9 (6 findings) into draft 11, round 10 (5 findings) into draft 12, and round 11 (5 minor findings) into this final version. Drafts 9 and 10 add one rule for a class of findings: the **published view**, which changes only in render (section 2.2). The main change in draft 4: a recency step is **one synchronous walk** in one frame, as the filter rebuild is today. Nothing changes during the walk, so the walk needs no stable view, no parked job and no mid-walk anchor. 

Owner request (2026-12-02):

- Colour the topic names in the Tree view. There are 2 colours: fresh, or the default colour.
- A topic that got a message in the last X seconds shows in the fresh colour (for example green). After X seconds with no message, it goes back to the default theme colour.
- X is set in a menu. The default is 20 s, the least is 1 s and the most is 120 s.
- The time check does not have to be exact. Use the way that costs the least CPU and memory.
- The fresh colour must stand out in all themes, light and dark, and be easy to understand.
- The Tree view gets a sort: recent update (newest first or oldest first), topic name (A to Z or Z to A), or no sort (a new topic goes to the bottom, or to the top). The default was "new topic at the bottom"; the owner changed it to **"new topic at the top"** (answer of 2026-12-02, below).
- Use the sort algorithm with the best complexity.

Owner answers (2026-12-02):

- A fixed list of values is enough, and it includes **Off**.
- The recency sorts reorder in steps. The step is a menu option: **Instant**, 1 s, **2 s** (default), 3 s, 5 s.
- The message count of a fresh row also uses the fresh colour.
- All three phases go in one PR and one release.
- Draft 6 answers: **Instant** means at most one reorder in each 250 ms (accepted). One synchronous walk for each step, with the same cost ceiling as the filter rebuild today, measured in P3 (accepted). The default sort is **New topics at the top**.
- A message on `level1/level2/level3` makes `level1`, `level1/level2` and `level1/level2/level3` fresh: the topic and its parent levels only. Siblings and the topics below it do not change. Example: a message on `a/b/c` makes `a`, `a/b` and `a/b/c` fresh; `a/b/d` and `a/b/c/e` stay in the default colour.

## 1. Facts from the code (main 0544778)

- `TopicStore` (`navigator-core/src/store.rs`) keeps the nodes in an arena. `Node.children` is a `BTreeMap<Box<str>, NodeId>` (byte order of the name). A `NodeId` carries a generation, so a removed slot never names a new topic.
- `rows()` gives the visible rows, depth first. Insert, expand, collapse and the removal of an idle topic splice `rows` with a binary search on the display order (`row_place`). A tree filter marks the rows dirty, and `rows()` rebuilds them in one walk on the UI thread (this is so today).
- `Node.touch` is the receive sequence of the last message on the exact topic. The ingest path walks all ancestors of each message (`subtree_msgs += 1`).
- Pause: until the snapshot is complete, `rows()` shows live rows. The snapshot builder (`work`) walks the children by name, keeps at most 10 000 rows, and copies the counts and previews when it visits a node. A filter change or an expansion starts a new snapshot.
- Clear (`take_messages`) makes a new store with a new epoch and keeps the pause. Clear reads the net sequence boundary before it replaces the store.
- `render_tree` draws rows with `uniform_list`, which also calls the row callback to measure a row. `UniformListDecoration` gets the real laid-out range, after the rows are built.
- The Tree has no scroll anchor. GPUI stores a pending `scroll_to` request as a row index.
- `Incoming.received_at` is a `SystemTime`. The net thread queues each message in `Ingest::queue`.
- Themes: 8 presets, light and dark. In Default Light, `success` on white is about 2.3:1 and `green` about 3.3:1. Everforest uses the same colour for `green` and `list_active_border`. `docs/ui-design.md` requires 4.5:1 for normal text.
- `UiState` defaults a missing field. A wrong field type fails the whole file; `clamped_mib` is the pattern that clamps a number field instead.
- A profile switch calls `clear_messages(false)`, which uses `take()` and **ends** the pause. Only Clear (`take_messages`) keeps it.
- `splice_toggle` (expand) walks `BTreeMap::values()` in name order.
- GPUI has no timer that can be cancelled. `timer()` gives a delayed runnable to the platform timer (the timer thread on Linux, a global dispatch queue on macOS, the thread pool on Windows). A drop of the awaiting task cancels the task on the UI thread. The platform timer still runs once on its background thread: it sends to a receiver that is gone. **The UI thread does not wake at the deadline.** The drop itself queues one small foreground runnable that frees the task. It is a separate dispatch (a window message on Windows, an idle callback on Linux), queued at the time of the cancel, which is always during a draw or an input. This cost is accepted. The cancelled timer causes no foreground dispatch at its deadline.
- AGENTS.md: no idle wake-ups; at most 4 ms of UI work in a frame; the store budget counts memory.

## 2. Phases

1. **P1: fresh topics.** Colour, setting, fade timer.
2. **P2: static sorts.** New topics at the top (default) or the bottom, name A to Z or Z to A.
3. **P3: recency sorts.** Recently updated first or last.

Each phase: a Codex review before each commit, all gates, screenshots in dark and light. All three phases go in one PR and one release (owner answer).

### 2.1 UI stability (owner request: the app must not flicker)

These rules apply to all three phases:

- **No partial frame.** Every rebuild (a step, a filter rebuild, a sort change) is synchronous. A frame never shows half-built rows or a short empty list.
- **No blank rows.** A removed topic leaves the rows in the next render (section 2.2).
- **No layout change from the colour.** Fresh changes only the colour, never the weight, the size or the width. The count text keeps its place.
- **No jump.** The top visible topic keeps its pixel position when rows are added or moved above it (section 6.4), in every sort.
- **No reorder under the user.** The recency order holds during input and while the narrow details sheet is open (section 6.1).
- **A steady pace.** The recency order changes at most once in each 250 ms, also with Instant (section 6.1). Counts and colours can change in every frame; the order cannot.
- **Calm colour.** The colour changes with no animation, at 250 ms tick boundaries. A topic with a message period close to X can change colour at that period; this is the information, and the default X of 20 s keeps it rare.
- **No colour change at a theme switch other than the new theme.** The fresh colours are computed once at theme load.
- Screenshots and a screen recording (a GIF of 10 s with traffic, in each sort) are part of the visual check.

### 2.2 The published view (one rule for the Tree)

The Tree draws only the **published view**: the rows (`Vec<NodeId>`). Clicks, keys, the anchor and Pause read only the published view. The chevron of a row (has children, open) is read from the live node when the row is drawn, as today, so a first or a last child changes it at once. Paused, the chevron comes from the snapshot entry, which copies it with the counts.

- **It changes only in render**, in a new `publish()` call that only render makes (today `rows()` rebuilds there). `rows()` becomes a read of the published rows, for the keyboard, `set_view` and the other input paths, so they never publish a pending change. No new order or membership is built in a merge allocation and kept for a later frame. So a superseded result can never publish, and eviction can never bring back a dead id.
- **In one render, at most one full pass** over the rows makes all pending changes, in this priority:
  1. a **rebuild walk** (a due recency step, a sort change, a filter result, the end of a hold): it walks the live tree and leaves out every row that is gone or hidden;
  2. else a **removal pass**, when an eviction or a filter update removed a published row: it keeps the rows that are live and visible, in their published order (so a surviving ancestor that lost its last match leaves in the same pass).
- **Direct changes.** A user action (expand, collapse) and a static-order splice change the published rows at once, between renders. Paused, an expansion waits for its new snapshot: the chevron (from the snapshot entry) and the rows change in the same publication.
- **Gates** are checked in that render: no hold for an automatic reorder, and not paused for a live view.
- **Pause** copies the published view.
- **Accepted transient:** in a recency mode, a topic that a new filter match or a new message makes visible waits for the next step (section 6.2). Until then, its parent can show a chevron with no child row below it. It corrects itself at the next step or at the end of the hold.

## 3. Sort complexity (owner request)

No phase uses a comparison sort. Each order is kept in a structure that gives the order directly:

| Order | Structure | Cost on a message | Cost on a new topic or removal | Cost of a full rebuild |
|---|---|---|---|---|
| Name A to Z, Z to A | the existing `BTreeMap` of children, walked forward or backward | 0 | O(log siblings) (existing) | O(visible rows) |
| New topics at the bottom, at the top | an **arrival list**: a doubly linked list of siblings, appended when a topic is made | 0 | O(1) | O(visible rows) |
| Recently updated first, last | a **recency list**: a doubly linked list of siblings; a message moves its topic and each parent level to the front of its sibling list (move-to-front) | O(1) for each level, in the ancestor walk that exists | O(1) | O(visible rows) |

- The links are `u32` arena indexes (prev and next for each list) plus a head and a tail for each parent: 16 bytes for each node for the two lists, and 16 bytes for each parent. They are fields of `Node`, so `NODE_OVERHEAD` (`size_of::<Node>()`) counts them. P1 measures the real size change of `Node`.
- Both lists are kept always, in every sort mode, so a sort change needs no preparation. A walk backward gives the reverse order.
- A full rebuild is a depth-first walk of the open nodes along one list: O(visible rows), with no sort and no scratch memory beyond the rows `Vec` (as today).
- **Memory of the views.** The second filter flag buffer is indexed by arena slot, as the first one is, so the store reserves its **capacity** against the budget before it allocates or grows it (also the overlap while a new scan replaces an old one). A paused snapshot that restarts keeps the old snapshot on screen until the new one is complete, so the store charges both (each at most 10 000 rows) and reserves the charge before the new one grows. If the budget cannot take it, maintenance makes room first, and the old snapshot stays on screen meanwhile. If maintenance cannot make room (node eviction is off while paused, for example after a lower limit), the restart ends: the old snapshot stays, the work flag clears, and the restart tries again only on a budget change, Clear or Resume.
- **Memory.** The new fields are in `Node`, so `NODE_OVERHEAD` charges them for each live node (about 28 bytes more; P1 measures it). The store also charges the size increase of `Node` (the new bytes) for each arena slot that has no live node (free slots and spare capacity), so each slot is charged once. Admission counts the growth that the next push would cause (the `Vec` doubles when full), so growth never crosses the hard ceiling. A paused store reuses free slots too (today it appends; section 5.2 changes the snapshot cutoff for this), so the arena length is at most the node cap and its capacity at most the next power of two (262 144 slots). `ponytail:` arena capacity cannot be given back (free slots sit between live ones); its charge is at most about 7 MiB, less than the smallest budget (32 MiB), so a lower budget is met by eviction of other data. The rows stay one `Vec`, as today (section 6.3).
- **Shift cost of a splice.** An insert or a removal in the rows `Vec` moves the rows after it (8 bytes each). "New topics at the top" puts each new root topic near index 0. So the store counts the rows that its splices moved in one merge batch (inserts, removals, expansion). When the count passes `rows.len()`, it marks the rows dirty and does one rebuild instead. A batch then costs at most about 2 × O(visible rows).


## 4. P1: fresh topics

### 4.1 Behaviour

- A row is **fresh** when a message arrived on its exact topic, or on a topic below it, in the last X seconds. This is the owner rule: the topic and its parent levels.
- The **name**, the **message count** (owner answer) and the **chevron** of a fresh row use the fresh colour. The topic count and the preview keep their muted colour. So an empty topic level (a name of 0 characters) still shows the cue in its chevron and its count.
- A selected fresh row keeps the selection background. Its name, count and chevron use a fresh colour made for that background (section 4.4), in the focused and the unfocused selection.
- With a tree filter, a visible parent is fresh also when the message arrived on a topic that the filter hides. The traffic is real.
- Paused: the snapshot copies the fresh tick with the counts (`SnapEntry`), so the colour agrees with the frozen counts. It still fades as time passes. While the snapshot is not complete, the rows are live (as today), and so is their colour.
- The Messages view does not change.
- **Setting:** the submenu **Fresh topics** in the settings menu: Off, 1 s, 2 s, 5 s, 10 s, **20 s** (default), 30 s, 60 s, 120 s (9 items). The command palette has the same entries. A saved value that is not in the list (for example 17) shows as one more checked item "17 s" at its place. The submenu has scrolling on, so all items stay reachable in a small window. The current value shows an explicit check icon and its accessible state, not the gpui-kit `checked` flag: the built-in scroll to a checked item runs one frame after the menu opens and makes the menu jump (section 2.1).
- `UiState.fresh_secs`: decoded through `serde_json::Value`, so a wrong type never fails the file. A number is rounded to the nearest whole second and clamped to 0..=120 (0 = Off); a positive value below 0.5 gives 1 s, not Off. A negative number, a non-number or no field gives the default 20 s. The other fields and the profiles still load (section 8 tests this).

### 4.2 Time

- **One clock origin for the process:** `static ORIGIN: OnceLock<Instant>`. All ticks count from it, in every store epoch, so Clear does not change their meaning.
- **Tick:** `floor(elapsed / 250 ms) + 1`, with `elapsed` since the origin. 0 means "never". A `u32` of 250 ms ticks lasts 34 years; the conversion saturates.
- **Boundary:** tick `t` begins at `ORIGIN + (t − 1) × 250 ms`. One pure function, `tick_start(t)`, gives this instant. The colour test and the timer use it, so they always agree.
- `Ingest::queue` (net thread) puts the receive tick in `Incoming` as a `u32` (`fresh_tick`). So a message that waited in the queue keeps its real age, also across a Clear.
- Ingest sets `fresh = max(fresh, tick)` on the topic and each parent level, in the walk that exists. 4 bytes for each node.
- **System suspend (accepted ceiling).** `Instant` does not count the time of a system suspend (Linux, macOS). A row that was fresh at the suspend stays fresh for the rest of its X seconds after the wake (at most 120 s), and its fade timer fires on time after that. The owner allows an imprecise time. A wake (`on_system_wake`, when the platform reports it) requests one redraw.
- The **removal of an idle topic** leaves the `fresh` of its parents. A parent can then stay fresh for at most X seconds after its last topic went. This is accepted: the traffic was real.

### 4.3 Drawing and the fade timer

- `render_tree` takes **one** time sample (`now_tick`) at its start and shares it with the row callback and the decoration. Fresh: `fresh != 0 && now_tick < fresh + X_ticks`. The row's expiry tick is `d = fresh + X_ticks`.
- The decoration (`UniformListDecoration`) gets the laid-out range and computes `next_fade = min(d)` over the fresh rows in that range, with the same `now_tick`. The row callback for measurement does not count.
- **Timer.** The view keeps one fade task and its deadline:
  - `next_fade` different from the armed deadline (earlier or later), or nothing armed: drop the old task and spawn a new one-shot task that waits until `tick_start(next_fade)` and then calls `notify()`.
  - `next_fade` the same: keep the task.
  - Off, no fresh row in range, an empty tree, the Messages view, Clear, a profile switch, a hidden window: drop the task.
  - The draw after `notify()` arms the next deadline, if one exists.
- **Accepted ceiling:** a dropped task cancels its work on the UI thread at once. Its platform timer still runs once on the GPUI timer thread and does nothing (section 1). The UI thread wakes only for a real fade. `ponytail:` a superseded timer costs a few microseconds on the timer thread; a timer of our own that can be reset removes it, if a test ever shows that it matters.
- A hidden window drops the fade task on GPUI's visibility event (on Windows: hidden, minimised and DWM-cloaked windows). A window that GPUI still reports as visible (for example, fully covered by other windows, or an older Wayland compositor) keeps the fade wake-ups of the rows that were on screen, and none after the last fade.

### 4.4 Colour

- For each theme (at theme load), the app derives the fresh foreground for **3 row states**: unselected (one colour that meets both rules on the Tree background and on the composited hover background), selected and focused, selected and not focused. For each state, it starts from `green` and changes only the lightness until the colour meets two rules on the composited surface of that state:
  - **4.5:1** on the background;
  - **distinct from the ordinary text** of that state: an OKLab distance of at least 0.15, so fresh and old rows never look the same.
  The derivation tries both directions (darker and lighter) and takes the one that meets both rules with the smaller change. The surface luminance decides; the light or dark mode does not. (Example: on the Solarized Light selection, black reaches only 3.90:1, so only the lighter direction works.)
- This also fixes the cue in the unfocused selection of Solarized Light, where the selection foreground equals `list_active` today (1:1). The plain selection text of that theme is a separate issue and stays as it is.
- The hover style sets the background only. GPUI can lay out text with the old hover state and paint the background with the new one, so the unselected colour must work on both surfaces.
- The chevron uses the text colour of its state, so it has more than the 3:1 needed for an icon.
- A unit test runs the derivation for all 8 presets, light and dark, all 4 states, and lists the results.
- **Change in P1 (to be confirmed by the owner):** lightness alone met both rules in all 64 states, but in a real window Solarized Light and Everforest Light gave a dark olive that looked like the ordinary text (their `green` is olive). So the derivation now also:
  - clamps the OKLCH hue to 135°–150° (true green);
  - uses the gamut maximum chroma at each lightness, up to max(chroma of `green`, 0.15), with no clipping;
  - measures the colour after rounding to 8-bit sRGB, and searches for 4.6:1, so the painted pixels reach 4.5:1;
  - requires a chroma of 0.10 or more. One known exception: Mellifluous Light, selected with the list focus (a near-black green), where no visible green meets both rules.
- Screenshots: fresh and old rows in Default, Catppuccin, Everforest, Solarized and Tokyo Night, light and dark; a selected fresh row, focused and not focused, and the same row after it expires; a hovered fresh row; a fresh empty level.

## 5. P2: static sorts

### 5.1 Behaviour

- A **Sort** button in the Tree toolbar, after the filter: an icon (Lucide `arrow-down-up` through `ExtraIcons`), the accessible name "Sort topics", a tooltip with the current sort. It is part of the wrapping header.
- The menu (P2): **New topics at the top** (default), **New topics at the bottom**, **Name A to Z**, **Name Z to A**. Only the current item has a check. P3 adds 2 items. The palette has the same entries.
- The sort applies at every level.
- `UiState.tree_sort`: decoded through `serde_json::Value`. An unknown value or a wrong type gives the default for this field only; the rest of the file loads.
- **Change of the default:** today the tree is A to Z; the new default is New topics at the top. So the shift count of section 3 and the anchor of section 6.4 are on the default path, and P2 tests them there. At the top of the list, a new topic shows at the top and the rows below move down (as in a feed); scrolled down, the top visible topic stays at its place. The CHANGELOG and the user guide say so.
- **Pause and the sort choice.**
  - Paused: a sort change waits for Resume. The menu shows the waiting item checked, with "(at Resume)". The choice is saved at once, so a restart uses it.
  - Clear keeps the pause and the waiting choice.
  - Clear carries the active sort and the waiting choice into the new store epoch, and drops the step deadline of the old epoch.
  - A profile switch ends the pause (today's behaviour, section 1). The waiting choice applies then, as at Resume. The sort is an app setting, not a profile setting.
  - Resume applies the waiting choice, and the live rows rebuild in the new order (one walk).
  - `apply_settings` applies the saved sort and reorder interval at start, before the connection starts.

### 5.2 Splice

- The keys of the static orders never change after a topic is made: the name, and `born: u64` (the store receive sequence of the message that made the node; an inner level gets the sequence of the message that made it). One message makes at most one node on each level, so siblings never share `born`.
- **One ordered child iterator** (`children_in(order, parent)`) gives the siblings in the active order: forward or backward along the `BTreeMap`, the arrival list or the recency list. `splice_toggle` (expand), the rebuild, the step and the snapshot all use it. So an expanded branch has the same order as a rebuild.
- `row_place` keeps its binary search. It compares two rows at their first different level: the sibling comparison of the active sort decides; a parent always comes before its descendants, in both directions.
- A sort change sets the comparison and marks the rows dirty. `rows()` rebuilds them in its one walk, as a filter change does today, so the rows and the comparison always agree.
- **A filter change shows no empty or partial tree** (section 2.1): the scan writes new filter flags into a second flag buffer (1 byte for each node). While it runs, `rows()`, `get()` (chevrons, clicks) and any step use the published flags and rows. Each scan carries the filter revision; a new filter text starts a new scan, and only the scan of the current revision can complete. If the store cannot reserve the second flag buffer (for example, paused after a lower limit), the scan parks outside `has_work()`, the published filter stays, and the scan tries again on a budget change, Clear or Resume. Paused, the revision goes on into the snapshot job and its result: a snapshot publishes only if its revision is still the current one, and the last snapshot on screen stays until then.
- **The open flag (`T_OPEN`) is computed from the visible children only**, not from the match of the node itself. So a parent that matches on its own stays visible and loses its chevron when its last visible child is evicted. (Today's removal code stops at a matching ancestor; this plan fixes that.) At the next render after it completes, the store swaps the flags and does the rebuild walk, so the flags and the rows change together. A recency step that comes due during the scan waits for this publication. The filter edit is a user action: its result publishes also during a hold and inside the step interval, and it starts a new interval. The cost of the scan does not change.
- **Paused snapshot in a static order.** The snapshot walk follows the active list and skips topics made after the pause: `born` greater than the `born` cutoff of the pause. (Today the cutoff is the arena length, `node_limit`; this plan replaces it, because a paused store now reuses free slots.) Forward along the arrival list, the walk stops at the first such topic. Backward, it starts at the tail and skips the newer topics first. Name order skips them one by one. With a tree filter, the snapshot applies the cutoff **before** it gives a match to the ancestors: a node shows only if it matches or has a matching descendant with `born` at or below the cutoff, and its chevron comes from the same set.
- **Tests with an independent oracle:** for each of the 4 orders, explicit expected row lists (written by hand in the test) for: the root level, the reverse orders, collapsed branches, a filter change, a removal, and slot reuse. Then `spliced_rows_equal_a_full_rebuild` for random operations. The speed test measures the insert and the removal themselves, not only `rows().len()`, with 100 000 visible rows, for each order, and a batch of 1 000 new root topics in "New topics at the top" (the shift count of section 3).

## 6. P3: recency sorts

### 6.1 Behaviour

- Menu items: **Recently updated first**, **Recently updated last**. "Updated" follows the owner rule: a message on the topic or below it.
- The order changes in **steps**. The time between two steps is a setting (owner answer): a submenu **Reorder** in the Sort menu, shown only for the recency sorts, with **Instant**, 1 s, **2 s** (default), 3 s and 5 s. The palette has the same entries. Instant means a step as soon as the order changed, but at most one step in each 250 ms (section 2.1). `UiState.reorder_ms`, decoded through `serde_json::Value`: a value not in the list gives 2 s. Counts, previews and colours update at once, between steps too.
- **Hold:** no step while:
  - a mouse button is down on the tree, or the scroll bar is dragged;
  - less than 1 s passed since the last key, click, wheel or trackpad scroll in the tree;
  - the details sheet of the narrow window is open (the user reads the details of the selected row).
  The hold ends also on a button release outside the tree, a loss of mouse capture, a window deactivation, a mouse move with no button down, and, as a last resort, 30 s after the press (a one-shot timer armed by the press, for a release that GPUI does not report: pinned GPUI on Windows does not forward `WM_CAPTURECHANGED`). A pointer that only rests on the tree does not hold.
- After a step, the top visible topic stays at its place (section 6.4). If the list was at the top, it stays at the top.

### 6.2 Rows between steps

In a recency mode the rows are **not spliced**. A step rebuilds them.

- Between steps, a new topic does not get a row. It shows at the next step.
- A topic that the idle-topic eviction removes (and each parent level that goes with it) leaves the published view in the next render, with the removal pass of section 2.2 (O(visible rows), order kept). So there are no blank rows, and the empty-state check stays right. The anchor (section 6.4) is applied in the same render.
- Keyboard navigation (`step_selection`) skips an id that is gone, for safety.
- **Expand and collapse splice** the published rows, as in a static order: collapse removes the rows of the branch; expand inserts the children in their live recency order (`children_in`). The other rows keep their published order, so a pending reorder waits for the next step, also during a hold.
- **A filter change (when its scan is complete) and a sort change rebuild at once** in recency order (the same walk as a step). They are user actions, so the hold and the interval do not apply; each starts a new interval.
- **Automatic visibility changes wait for the next step:** the chunked filter scan and a new topic that matches the filter set `order_dirty`, not `rows_dirty`. So traffic never reorders the tree outside a step, and the hold applies to them.
- A move-to-front sets `order_dirty` only when the parent of the moved node is expanded (or the node is a root). A move inside a collapsed branch changes no visible row. (A parent that is expanded under a collapsed ancestor gives a walk with no change; this is rare and costs one walk.)

### 6.3 The step

- **One synchronous walk.** A step is a depth-first walk of the open nodes along the recency lists (forward for "first", backward for "last"), in one call on the UI thread: O(visible rows), no sort. It is the same kind of walk as today's filter rebuild. Nothing changes the tree during the walk, so the walk needs no stable view, no walk mark and no saved job.
- **In render.** The step is the rebuild walk of section 2.2. It runs in `rows()` during the render, as today's filter rebuild does, and refills the rows `Vec` in place (its capacity stays). The anchor and the reveal are applied in the same render (section 6.4).
- **Dirty flag.** A move-to-front sets `order_dirty` only when it really changes a link (the node was not already first among its siblings). A new topic and the removal of a visible row also set it. A step runs only when `order_dirty` is set. So repeated messages on a topic that is already first cause no step.
- **Gates:** a step runs only in a render of the Tree view, not paused, with a visible window and no hold. A gated step does not count in `has_work()`, so it does not wake the merge loop. The event that opens the gate (Tree view, Resume, visible, end of hold) runs the step at once if it is due.
- **One frame budget.** The merge does not walk. Every merge caller (the loop, the backlog frame callback) and every automatic walk (a recency step, the rebuild of the shift count in section 3) share one frame budget: when a walk is due for the next render, the merge allocation is shorter by a **bound** of the walk time: the measured time for each visited node × the live node count (a walk cannot visit more). If the bound is more than the allocation, the walk gets its own frame and the merge waits for the next one. A removal pass (section 2.2) is reserved the same way (time for each row × the published rows) when maintenance can evict published rows. If a walk becomes due after the merge spent its allocation, the walk waits for the next frame, whose merge reserves the time first. Meanwhile the published rows stay as they are.
- **The merge** keeps no view. At the end of each allocation, if `order_dirty` is set, the step timer is armed (section 6.5), or a redraw is requested for an overdue step. So the last message or the last eviction of a burst always gets its step.
- **Cost limit.** The store measures each walk. The next step is due no earlier than `50 × walk time` after the last one, also if the setting is shorter.
- **Interval from publication.** The interval (also the 250 ms of Instant) counts from the render that ran the last step. A render under a flood can be deferred; the interval still counts from the render, so two visible reorders stay at least one interval apart. Example: a 2 ms walk allows a step each 100 ms at most, so the step uses at most 2 % of the UI thread. The removal pass of section 2.2 runs in render only on a frame with no walk.
- **Accepted ceiling.** The step walk costs the same as today's filter rebuild, which also walks the tree in one call (hidden siblings too). This plan accepts the same ceiling. `ponytail:` one walk in one call; slice it if the P3 measure shows frames over budget in normal use. P3 measures the walk at 100 000 visible rows and at the 200 000-node cap with a sparse filter, and I report the numbers to the owner.

### 6.4 Tree scroll anchor (also used for P2 inserts above the viewport)

- `TreeAnchor { node: NodeId, offset_px }` is sampled **just before the rows change**, from the current scroll offset of the list (also a wheel scroll that is not laid out yet) and the rows before the change. The offset is first clamped to the bounds of the old list (GPUI adds a wheel delta at once and clamps it only in prepaint). The rows have one height, so the first visible index is `offset / row height`. A dead id is skipped; the next live row is the anchor.
- The anchor is read before the step (the step is synchronous, so it cannot change during the walk). The walk records the new index of the anchor node. The scroll offset is set from it and clamped to the new scroll bounds.
- A static splice above the anchor moves the anchor index by the number of rows that the splice added or removed above it.
- If the anchor node is gone or hidden, the list keeps its pixel offset, clamped.
- **Reveal.** A pending reveal (for example from `set_view` with a selected message, or a keyboard scroll) is kept as `(epoch, NodeId, strategy)`, not as a row index. It is resolved against the rows that are laid out: `row_place` in a static order; in a recency order, the index that the walk recorded, or one scan of the rows for a reveal made between steps (a user action, so the scan is rare). A reveal wins over the anchor.
- **Implementation notes (tested in section 8):** resolve the anchor and the reveal against the rows that `rows()` returns for layout (live or paused), after the last rebuild of the frame, and before `uniform_list` takes its scroll request. Apply the anchor after each publication that can move rows above it (a step, a rebuild, an eviction batch). When the anchor id is gone, keep the pixel position of the next live row.
- The anchor and the pending reveal are dropped when the store is replaced (Clear, profile switch): the epoch no longer matches, and ids can repeat across epochs.
- If the list was at the top (index 0, offset 0), it stays at the top.

### 6.5 Timer

- The view keeps one absolute due time, `step_due`. When `order_dirty` is first set after a step, `step_due = last_step + max(interval, cost limit)`.
- One one-shot timer is armed for `max(step_due, hold_end)`, where `hold_end` is the end of the 1 s input hold. A press or a drag hold has no end time: its release event arms the timer again.
- The timer is a task like the fade task of section 4.3: a change drops the old task. An input that extends the hold does not replace the task: when the task fires inside a hold, it arms one task for `hold_end`. When the timer fires and a step is due and not gated, the step runs through the merge kick.
- `step_due` and the timer are computed again on a change of the interval, the sort, a gate or the hold. When a gate opens and the step is overdue, the step runs at once.
- Instant uses the same timer with a 250 ms interval. A step-only kick does not start the rate sampler of the merge loop.
- A merge kick from maintenance only (eviction, filter scan, snapshot) does not arm the step timer again. Only a change of `order_dirty` from false to true arms it.
- One trailing step runs after the last change. No traffic: no timer.
- A user choice of a recency sort runs one step at once, also on a quiet tree.
- **Paused in a recency mode.** Pause takes the order of the rows that are on screen, not the live lists, so the order does not jump at Pause: a window of at most 10 000 published rows around the viewport. The existing sliced builder then copies the counts in that fixed order and skips dead ids. An expansion or a filter change while paused does one walk of the live recency lists to get the new order (after the filter scan is complete), and the builder copies the data. The order changes then, because the user changed the view.
- **No flash while paused** (section 2.1, all sorts): a restart of the snapshot keeps the last complete snapshot on screen (rows, counts, colours) until the new one is complete, and then publishes it in one step. Restart requests in one frame are joined into one (for example, the view switch that opens each parent level of a selected topic), so they give one walk.
- **Pause with the Tree not on screen** (for example, Pause in the Messages view): no rows were published, so Pause takes the order from one walk of the live recency lists (at most 10 000 rows).
- **Implementation notes (tested in section 8):** every path that restarts the snapshot today (a list-filter change, the end of a tree-filter scan) goes through one snapshot rule for the recency modes. All modes use the `born` cutoff of section 5.2. The step gate is checked again on every close path of the narrow details sheet (the close button, the composer actions, a resize to the wide layout) and on the scroll-bar `start_drag` and `end_drag` hooks.

## 7. Files

- `navigator-core/src/model.rs` (`Incoming.fresh_tick`), `net.rs` (`Ingest::queue` sets it), a small `tick` module (origin, conversion, `tick_start`).
- `navigator-core/src/store.rs`: `fresh`, `born`, the arrival and recency links, the move-to-front in the ancestor walk, `order_dirty`, `TreeSort`, the sibling comparison in `row_place`, the shift count, `children_in`, the snapshot walk in the active order, the recency step, the render-time removal pass, `SnapEntry.fresh`, `NodeView.fresh`.
- `navigator-core/src/settings.rs`: `fresh_secs`, `tree_sort`, `reorder_ms`, each decoded through `serde_json::Value`.
- `navigator-app/src/ui.rs`: the time sample, the decoration, the fade timer, the sort button, the hold, the step timer, the tree anchor, the reveal, dead-id skips in `step_selection`.
- `navigator-app/src/ingest.rs`: the step at the start of the merge allocation.
- `navigator-app/src/themes.rs`: the fresh foregrounds for the 4 states.
- `navigator-app/src/palette.rs`, `main.rs` (`ExtraIcons`).
- Docs: `docs/ui-design.md`, `docs/user-guide.md`, `CHANGELOG.md`, `ARCHITECTURE.md`.

## 8. Checks

- **P1 unit:**
  - the tick with a controlled clock: the first tick, the boundary `tick_start(d)`, a message that waited in the queue, a message across a Clear;
  - `fresh` on the topic and its parent levels only (the `a/b/c` example: `a/b/d` and `a/b/c/e` stay old); expiry for X = 1 s; the snapshot copies `fresh`;
  - the fade timer: a changed deadline replaces the task; the same deadline keeps it; a dropped task does not call `notify()`;
  - settings: an older file; a negative value, 0.4, 0.5, 17, 500, a string and an object for `fresh_secs`; in each case the profiles and the other settings load; the extra menu item for 17 s;
  - the contrast test for 8 presets × 2 modes × 4 states.
- **P1 GUI (real Mosquitto):** a topic and its parents turn fresh and go back after X (1 s); no timer with no fresh row in range, with Off, in the Messages view, with an empty tree, and after Clear (at most one empty wake-up); a selected fresh row, focused and not focused, shows the fresh colour.
- **P1 idle:** connected, no traffic, 60 s: no wake-up after the last fade.
- **P2 unit:** the oracle lists for the 4 orders; splice equals a full rebuild for random operations; the insert and removal speed for 100 000 visible rows; the shift count; an expanded branch in each of the 4 orders equals a rebuild; the arrival and recency lists after removals and slot reuse; the paused snapshot skips newer topics (the `born` cutoff), also in reused slots, in both arrival directions; the memory charge of the new fields for the arena capacity, after removals; a wrong `tree_sort` type in the file.
- **P2 GUI:** each menu item gives the oracle order; the sort survives Clear and a restart; a sort change while paused waits for Resume; at 960 × 600 and 150 % zoom, with the keyboard and with the pointer: open the Sort menu, reach and select the first and the last item of Fresh topics (also with the extra 17 s item), close each menu with Escape, and the focus goes back to where it was.
- **P3 unit:**
  - move-to-front on the topic and its parent levels; `order_dirty` stays false for a message on a topic that is already first;
  - a step gives the recency order in both directions; the step keeps the rows capacity;
  - eviction of a visible row leaves no blank row, also with no later message and during a hold; a reused slot at the same index; an automatic filter update waits for the step;
  - a gated step does not count in `has_work()`; a last message with no later traffic gets its step, at 2 s and at Instant; Instant makes at most 4 steps in a second;
  - the fade and step timers: rapid deadline changes, then Off, Clear or a hidden window: no UI-thread wake-up after the cancel;
  - the published view: Pause copies the published view; a new filter text during a scan never publishes the old result; an eviction of an only filter match removes its surviving parent in the same render (also during a hold); an eviction never brings back a dead id; a self-matching parent loses its chevron when its last child is evicted; a filter B typed while filter A's paused snapshot builds never shows A's snapshot; a press with no release ends its hold after 30 s or at the next mouse move; a topic born after Pause does not make its ancestor show in the paused filter result; a wheel up at the top, then an insert in the same frame, keeps the list at the top; a walk bound larger than the allocation gives the walk its own frame; a paused expansion changes the chevron and the rows in one publication; an automatic filter match in a recency mode shows its row and chevron together at the next step;
  - expand and collapse during a hold keep the published order of the other rows; Pause in the Messages view, then the Tree shows the topics; a wheel scroll and an insert in the same frame keep the scroll;
  - the anchor and a reveal across a step, and their drop on Clear;
  - pause in a recency mode keeps the order on screen;
  - the walk time for 100 000 visible rows (the 4 ms target) and the cost limit.
- **P3 GUI:** the order changes after the step interval with traffic (2 s, and Instant); the Reorder submenu shows only for the recency sorts and can be reached at 960 × 600 and 150 %; the order holds during a mouse press, a wheel scroll, for 1 s after a key, and while the narrow details sheet is open; after the last key, after the narrow details sheet closes (each close path) and after a resize to the wide layout, the held step runs with no more traffic; the anchor keeps the top topic; at the top it stays at the top; a new topic shows at the next step.
- **Stability (section 2.1):** a filter edit whose first match is late in the scan shows no empty tree and keeps the chevrons; an expansion while paused shows no live rows; under a flood with Instant, two visible reorders are at least 250 ms apart; a step that used the 3.25 ms leaves ingest and maintenance to the next allocation; the Fresh topics submenu does not jump after it opens; a 10 s screen recording with traffic in each sort, dark and light: no blank row, no empty flash, no jump of the top row, no order change during a hold.
- **P3 load:** 10 000 msg/s on 10 000 topics with a recency sort, at 2 s and at Instant, with the idle-topic eviction active: frame p95, worst frame, merge time (4 ms rule), step time and the time from due to publication.

## 9. Open questions for the owner

None. All questions are answered (see the owner answers at the top). Section 6.3 names one possible report: if the 100 000-row walk takes more than 4 ms.
