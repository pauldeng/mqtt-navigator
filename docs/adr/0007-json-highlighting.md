# ADR 0007: JSON highlighting in the composer (gpui-kit `tree-sitter`)

Status: accepted (2026-11-20). Owner decision: the composer gets a JSON payload mode with syntax highlighting.

## Context

- The composer has the payload modes Text, Hex and now JSON. JSON mode checks the payload and highlights valid JSON. Invalid JSON gets a warning, and Publish still sends it.
- Highlighting in the gpui-kit `Editor` needs the gpui-kit feature `tree-sitter`. AGENTS.md allowed this feature only after a size measurement and an ADR.

## Measurements (Linux x64, release profile of ADR 0004 at that time: `opt-level = "s"`, `lto = "fat"`, stripped)

| Build | Size |
|---|---|
| Without `tree-sitter` | 35 779 160 B |
| With `tree-sitter` | 36 075 384 B (+296 224 B, +0.8 %) |

The feature adds four crates: `tree-sitter`, `tree-sitter-json`, `tree-sitter-language` and `streaming-iterator`. It adds only the JSON grammar. `cargo deny check` passes. `Cargo.lock` has no `gpui-fast` crate, and wgpu stays at 30.0.2.

## Decision

- Turn on `gpui-kit = { features = ["tree-sitter"] }`. Do not turn on other grammars (`tree-sitter-languages` and the per-language features).
- The composer sets the language `json` only while the payload is valid JSON in JSON mode, and `text` otherwise. It changes the language only when the validity changes.
- The check runs in the background (`decode::json_valid`, no value is built). A result for text that changed since is dropped.

## Consequences

- The binary is 0.8 % larger.
- tree-sitter compiles C code (`cc`), also on Windows and macOS.

## Addendum 2026-12-11: the details pane

The Message tab of the details pane highlights JSON too.

- The editor gets the language `json` only when its text is the successful output of the JSON decoder: the decoder that ran is JSON, and the result has no error. A payload that is not valid JSON, a payload over the render limit (the start shows as plain text with a note), a JSON output cut at `JSON_OUT_MAX`, and all other decoders get `text`.
- `render_done` sets the language only when it changes, before the new text goes into the editor. The new text and its language come in the same frame.
- `set_highlighter` does not parse. The next update parses on the UI thread within a budget. The budget is 16 ms (`FIRST_PARSE_TIMEOUT`) until the first parse of the buffer completes. This includes a retry while the first background parse is still pending. After that, the budget is 2 ms (`SYNC_PARSE_TIMEOUT`) for each edit. A text over 256 KiB (`SYNC_PARSE_MAX_BYTES`) always parses in the background. A parse that misses its budget continues in the background. A language change on a large text therefore does not block a frame.
- The editor still grows in timed steps (`grow_step`). Each step adapts its size to a target time of 6 ms. Measurement: a debug build of a temporary GUI test, with the `grow` metrics of `MQTT_NAVIGATOR_METRICS=1`. The payloads are 1 MiB JSON in three shapes. The pretty text is 2.5, 3.7 and 6.9 MB:

| Text | Steps with highlighting | Steps without | Median step (with / without) | Longest step (with / without) |
|---|---|---|---|---|
| 2.5 MB | 119 | 96 | 5.9 ms / 5.9 ms | 15.0 ms / 13.6 ms |
| 3.7 MB | 163 | 138 | 5.9 ms / 6.0 ms | 10.6 ms / 9.3 ms |
| 6.9 MB | 243 | 206 | 6.0 ms / 6.0 ms | 14.0 ms / 10.5 ms |

- The step time stays at its target with highlighting, and it does not grow with the size of the text (first and last quarter of the 6.9 MB run: 5.96 and 6.04 ms). With highlighting, each step carries fewer bytes. The text needs 18 to 24 % more steps. The longest step can be up to 33 % longer. The highlighting has no size limit of its own. `JSON_OUT_MAX` (8 MiB) still limits the JSON output.
