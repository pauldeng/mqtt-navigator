# Fresh topics and tree sort: P1 verification

Plan: [2026-12-02-topic-freshness-and-tree-sort.md](2026-12-02-topic-freshness-and-tree-sort.md), section 4 (P1: fresh topics).

## Gates (all run on the branch `feat/fresh-topics-sort`)

- `cargo fmt --all --check`: pass.
- `cargo clippy --workspace --all-targets --all-features -- -D warnings`: pass.
- `cargo test --workspace`: pass (navigator-app 245, navigator-core lib 187, all other targets pass).
- `cargo test -p navigator-app --features broker-tests gui_round_trip`: 49 of 49 pass, 3 runs, real Mosquitto on port 18830.
- `cargo test -p navigator-app fresh_colours -- --nocapture`: pass. 8 presets × 2 modes × 3 row colours (normal and hover, selected, selected without focus). Each colour has 4.5:1 or more on its surface and an OKLab distance of 0.15 or more from the ordinary text.

## Colour

- The fresh colour keeps the OKLCH hue of the theme `green`, clamped to 135°–150° (true green). An olive `green` (Solarized, Everforest, Mellifluous, Flexoki light) moves to true green.
- The chroma is the gamut maximum at each lightness, up to max(chroma of `green`, 0.15).
- The colour is measured after rounding to 8-bit sRGB, on the quantized surface. The search target is 4.6:1, so the painted pixels reach 4.5:1 (the first screenshots measured 4.49:1 on Solarized).
- An unselected row has one fresh colour that meets both rules on the normal and the hover background, so the hover changes only the background. The derivation of the 3 colours takes 0.70 ms for the slowest preset (release build). It runs once for each theme, in the first Tree frame after a theme change.
- The test requires a chroma of 0.10 or more. One known exception: Mellifluous Light, selected with the list focus (#0c2000, chroma 0.064). No green with a visible chroma meets 4.5:1 and the distance rule on that selection colour.

## Visual check (Xvfb, debug build, real Mosquitto)

- Default dark and light: a message on `a/b/c` makes `freshvis`, `a`, `b` and `c` green; `d` and `x` stay in the ordinary colour. The name, the chevron and the message count are green; the topic count stays muted.
- A selected fresh row (focused and not focused) is readable.
- After 20 s with no message, all rows show the ordinary colour.
- Catppuccin and Tokyo Night, light and dark: the green stands out; an empty topic level (`e//z`) shows the cue in its chevron and its count.
- A recording of 10 s under traffic (4 topics, 2 messages each second, default dark): the rows keep their places; only the colour and the counts change; topics with no message stay in the ordinary colour.
- Solarized and Everforest, light and dark: the first derivation gave a dark olive that looked like the ordinary text in the light themes. The hue clamp fixed it. The green now stands out in all four.

## Idle

- The GUI test waits for the notify of the fade timer itself, then checks that no task is left and that the view gets no notify for 1.5 s after the last fade. Scrolling the last fresh row out of view drops the task before its deadline. Off and the Messages view drop the task at once.
- Manual, 60 s, connected, no traffic, after the last fade: counted the voluntary context switches of each thread in `/proc/<pid>/task/*/status`.
- The main thread has about 63 context switches each second under Xvfb. This is the known GPUI X11 refresh loop (about 64 each second, recorded 2026-11-25), not this change. The net and blocking threads stay almost idle.

## Not done

- The painted pixels are not read by an automatic test (the harness gives element bounds only). The GUI test checks the shared colour function and the timer; the screenshots check the pixels.
- The Clear test of the queue tick uses a real wait of 900 ms.
- The cancel of the fade task on a hidden window has no automatic test.
- A menu item with an icon has no accessible checked state in gpui-component 0.12.0 (only `checked` sets it).
