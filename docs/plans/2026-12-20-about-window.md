# About window: plan and design

## What exists now (research)
- The Settings menu ends with two plain labels: "Renderer: GPU, Vulkan or OpenGL" and "Version: 0.2.15".
- `diagnostics.rs` already has the GPU adapter text (name, driver, software flag), the graphics API, the OS and the CPU type.
- "Copy diagnostics" and "Check for updates…" are already palette commands.
- The licence is MIT OR Apache-2.0. THIRD-PARTY-NOTICES.md covers the themes, and the release adds all crate licences with `cargo about`.

## Design: one small gpui-kit Dialog, about 420 px wide
- Header: the app icon (the existing `assets/icon/icon-128.png`, shown at 64 px, embedded with `include_bytes!` and drawn with `img()`), then "MQTT Navigator", "Version 0.2.15". There is no description line, so the dialog fits the smallest window without scrolling.
- Links (open in the browser): Project page, Release notes for this version, Report an issue.
  - Each link is a `Button::new(..).link()`, so it is a Tab stop and Enter opens it. (The gpui-kit `Link` component has no keyboard support.)
- Licence: two links, "MIT licence" and "Apache-2.0 licence" (`LICENSE-MIT` and `LICENSE-APACHE` at the tag of this version), on one row with the notices link.
- Third-party notices: a link to the release file `releases/download/v<version>/THIRD-PARTY-NOTICES.md`. Only that file has the full crate list. A development build that is not released gets a broken link (a documented limit).
- System block, label and value rows:
  - System: OS and architecture (for example "linux x86_64").
  - Graphics: adapter name, the API, and "(software)" for a software renderer. The driver text stays in Copy diagnostics. Linux shows "Vulkan or OpenGL", because the app cannot tell which one runs. macOS shows "Metal" even when gpui gives no adapter details.
  - Display scale: for example 150 % (useful in bug reports about blurry or wrong-size drawing).
- Footer buttons: "Copy diagnostics" (the existing text) and "Close".
- Nothing private shows: no host, profile, topic or path.

- The focus starts on Close, so Enter on open opens no link. Tab goes on to the links. A focused link gets a border in the foreground colour, because the theme ring has a contrast under 3:1.

## Where you open it
- Settings menu: a new item "About MQTT Navigator…" at the bottom. It replaces the Renderer and Version labels, so the menu gets shorter. `renderer_text()` goes if nothing else uses it.
- Command palette: "Help: About…".
- Keyboard: the dialog uses the `DialogBody` key context. Tab moves through the links and buttons, Enter activates, Esc closes.

## Not included (add only if you ask)
- A build date or git commit (the version tag already names the commit).
- The update state inside the dialog ("Check for updates…" already exists).
- Folder paths for the settings and logs.
- A full in-app list of crate licences (the release file has it).

## Build steps
1. One `about` render function next to `copy_diagnostics`, reusing `diagnostics.rs`. No new dependency.
2. The GPU is read once, on the first open of About or Copy diagnostics, not at start. The existing `renderer` OnceCell keeps the full adapter text, and both use it. Limit: it does not change after a graphics device change.
3. Test: one gui_round_trip test. It clicks Settings → About, checks the version, moves with Tab to a link, uses Copy diagnostics, and closes with Esc. No separate unit test: the rows reuse formatted values that have tests.
4. Screenshots in dark and light, and in the smallest window at 150 % zoom.
5. User guide, ui-design doc and CHANGELOG. Codex review, then ask you before a push.

## Review notes
- Codex round 1: CHANGES NEEDED (two P2: keyboard links, notices link). Both are applied above.
- Owner decision 2026-12-20: drop the banner. The header shows the existing app icon.
